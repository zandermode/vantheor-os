//! The browser's HTTP client: one blocking GET per navigation.
//!
//! The request is built and the response head parsed by `vantheor-http`, which
//! is also exercised by host tests. This module owns the network side: it hands
//! the request to the blocking TCP client in the e1000 driver — directly for
//! `http://`, and through the TLS 1.3 client for `https://` — and keeps the
//! response in a static buffer, exposing the body to the renderer as text.
//!
//! Host names are resolved synchronously through the resolver DHCP configured.
//! There are no redirects, scripts, stylesheets, images or form submissions: a
//! page is one GET and the HTML the server answered with.

use core::fmt::{self, Write};

use vantheor_serial::SerialPort;

use crate::sync::{IrqLock, SERIAL_LOCK};

/// Largest response kept for the renderer.
///
/// The HTML parser keeps at most 2 KiB of text, so the transport buffer only
/// has to be large enough for a head plus that much body; 4 KiB leaves room for
/// headers and for the error page.
pub const BODY_MAX: usize = 4096;
const URL_MAX: usize = 128;
const REQUEST_MAX: usize = 512;

struct Page {
    url: [u8; URL_MAX],
    url_len: usize,
    body: [u8; BODY_MAX],
    body_len: usize,
}

const PAGE_EMPTY: Page = Page {
    url: [0; URL_MAX],
    url_len: 0,
    body: [0; BODY_MAX],
    body_len: 0,
};

static PAGE: IrqLock<Page> = IrqLock::new(PAGE_EMPTY);

/// Scratch buffer the response is read into before it reaches [`PAGE`].
///
/// It is separate because the page lock runs with interrupts disabled: holding
/// it across a network round trip would stop the timer and the keyboard for the
/// whole request.
static mut RESPONSE: [u8; BODY_MAX] = [0; BODY_MAX];

/// Writes into a fixed buffer; a `fmt::Write` sink for the error page.
struct Sink<'a> {
    bytes: &'a mut [u8],
    len: usize,
}

impl fmt::Write for Sink<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let bytes = text.as_bytes();
        if self.len + bytes.len() > self.bytes.len() {
            return Err(fmt::Error);
        }
        self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

/// Copies `text` into `out`, never splitting a character.
fn copy_text(text: &str, out: &mut [u8]) -> usize {
    let bytes = text.as_bytes();
    let mut len = bytes.len().min(out.len());
    while !text.is_char_boundary(len) {
        len -= 1;
    }
    out[..len].copy_from_slice(&bytes[..len]);
    len
}

/// Fetches `url` and keeps the result for the browser.
///
/// `http://` is fetched in the clear and `https://` inside TLS 1.3, where the
/// certificate chain must reach a trusted authority before a byte of the body
/// is read. A host name is resolved through the resolver DHCP configured; a
/// dotted quad is used as it is. Every outcome stores a page: a successful
/// response keeps its body and a failure keeps a generated error page naming
/// the stage and the reason, so the browser always has a document to show after
/// `browse http://...` or `browse https://...`.
pub fn fetch(url: &str) {
    let parsed = match vantheor_http::parse_url(url) {
        Ok(parsed) => parsed,
        Err(error) => {
            fail(url, "request", error.as_str());
            return;
        }
    };
    let ip = match vantheor_http::parse_ipv4(parsed.host) {
        Some(ip) => ip,
        None => match crate::hw::e1000::resolve(parsed.host) {
            Ok(ip) => ip,
            Err(reason) => {
                fail(url, "dns", reason);
                return;
            }
        },
    };
    let mut request = [0u8; REQUEST_MAX];
    let request_len = match vantheor_http::build_get(&parsed, &mut request) {
        Ok(len) => len,
        Err(error) => {
            fail(url, "request", error.as_str());
            return;
        }
    };
    // SAFETY: the session thread runs one fetch at a time, so no other borrow
    // of RESPONSE exists while the request is in flight.
    let response = unsafe { &mut *(&raw mut RESPONSE) };
    let (received, peer) = match parsed.scheme {
        vantheor_http::Scheme::Http => {
            match crate::hw::e1000::http_get(ip, parsed.port, &request[..request_len], response) {
                Ok(received) => (received, None),
                Err(reason) => {
                    fail(url, "connect", reason);
                    return;
                }
            }
        }
        vantheor_http::Scheme::Https => {
            match crate::hw::e1000::https_get(
                parsed.host,
                ip,
                parsed.port,
                &request[..request_len],
                response,
            ) {
                Ok((received, summary)) => (received, Some(summary)),
                Err(failure) => {
                    fail(url, failure.stage, failure.reason);
                    return;
                }
            }
        }
    };
    let head = match vantheor_http::parse_head(&response[..received]) {
        Ok(head) => head,
        Err(error) => {
            fail(url, "response", error.as_str());
            return;
        }
    };
    let length = {
        let mut page = PAGE.lock();
        page.url_len = copy_text(url, &mut page.url[..]);
        // A chunked body arrives framed, and servers frame even an HTTP/1.0
        // response, so the framing is removed here rather than left in the page.
        let length = if head.chunked {
            vantheor_http::decode_chunked(&response[head.body_start..received], &mut page.body[..])
        } else {
            let length = vantheor_http::body_len(&head, received);
            let take = length.min(BODY_MAX);
            let start = head.body_start;
            page.body[..take].copy_from_slice(&response[start..start + take]);
            take
        };
        page.body_len = length;
        length
    };
    let _guard = SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    match peer {
        Some(summary) => {
            let _ = writeln!(
                serial,
                "VANTHEOR http: get url={url} scheme=https host={} ip={}.{}.{}.{} status={} received={received} body={length} server_auth=chain peer_verified={} peer_key={} chain_depth={}",
                parsed.host,
                ip[0],
                ip[1],
                ip[2],
                ip[3],
                head.status,
                summary.peer_verified as u8,
                summary.peer_key,
                summary.chain_depth
            );
        }
        None => {
            let _ = writeln!(
                serial,
                "VANTHEOR http: get url={url} scheme=http host={}:{} status={} received={received} body={length}",
                parsed.host, parsed.port, head.status
            );
        }
    }
}

/// Stores a generated error page and logs why the load failed.
fn fail(url: &str, stage: &str, reason: &str) {
    {
        let mut page = PAGE.lock();
        page.url_len = copy_text(url, &mut page.url[..]);
        let len = {
            let mut sink = Sink {
                bytes: &mut page.body[..],
                len: 0,
            };
            let _ = write!(
                sink,
                "<html><head><title>Network error</title></head><body>\
                 <h1>Network error</h1>\
                 <p>The browser could not load this address.</p>\
                 <p>URL: {url}</p>\
                 <p>Reason: {reason}</p>\
                 <p>Only GET requests over http:// and https:// are made. Scripts, \
                 stylesheets, images, forms and redirects are not followed.</p>\
                 </body></html>"
            );
            sink.len
        };
        page.body_len = len;
    }
    let _guard = SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR http: get url={url} status=failed stage={stage} reason={reason}"
    );
}

/// Runs `render` over the stored address and body.
///
/// Both are reported as text: an invalid body decodes to an empty page rather
/// than a panic, which keeps a malformed response from stopping the desktop.
pub fn with_page<R>(render: impl FnOnce(&str, &str) -> R) -> R {
    let page = PAGE.lock();
    let url = core::str::from_utf8(&page.url[..page.url_len]).unwrap_or("http:");
    let body = core::str::from_utf8(&page.body[..page.body_len]).unwrap_or("");
    render(url, body)
}
