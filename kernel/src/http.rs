//! The browser's HTTP client: one blocking GET per navigation.
//!
//! The request is built and the response head parsed by `vantheor-http`, which
//! is also exercised by host tests. This module owns the network side: it hands
//! the request to the blocking TCP client in the e1000 driver, keeps the
//! response in a static buffer and exposes the body to the renderer as text.
//!
//! Only `http://` addresses whose host is a dotted quad are fetched. A name
//! would need a synchronous resolver, and the browser presents the reason on a
//! generated error page instead of pretending the page loaded.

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
/// Every outcome stores a page: a successful response keeps its body and a
/// failure keeps a generated error page naming the stage and the reason, so the
/// browser always has a document to show after `browse http://...`.
pub fn fetch(url: &str) {
    let parsed = match vantheor_http::parse_url(url) {
        Ok(parsed) => parsed,
        Err(error) => {
            fail(url, "request", error.as_str());
            return;
        }
    };
    let Some(ip) = vantheor_http::parse_ipv4(parsed.host) else {
        fail(url, "request", "host-is-not-an-ip-literal");
        return;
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
    let received = match crate::hw::e1000::http_get(
        ip,
        parsed.port,
        &request[..request_len],
        response,
    ) {
        Ok(received) => received,
        Err(reason) => {
            fail(url, "connect", reason);
            return;
        }
    };
    let head = match vantheor_http::parse_head(&response[..received]) {
        Ok(head) => head,
        Err(error) => {
            fail(url, "response", error.as_str());
            return;
        }
    };
    let length = vantheor_http::body_len(&head, received);
    {
        let mut page = PAGE.lock();
        page.url_len = copy_text(url, &mut page.url[..]);
        let take = length.min(BODY_MAX);
        let start = head.body_start;
        page.body[..take].copy_from_slice(&response[start..start + take]);
        page.body_len = take;
    }
    let _guard = SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR http: get url={url} host={}:{} status={} received={received} body={length}",
        parsed.host, parsed.port, head.status
    );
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
                 <p>Only http:// addresses with a numeric host are fetched. Assets, \
                 scripts, stylesheets and forms are not.</p>\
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
