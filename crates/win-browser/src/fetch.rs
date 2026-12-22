//! One blocking navigation: connect, send, read, decode, parse, lay out.
//!
//! The request bytes, the response head and the chunked framing are all handled
//! by `vantheor-http`; HTTPS runs the same bytes through `vantheor-tls` with
//! `vantheor_x509::roots::ROOTS`, so the certificate judgement here is the
//! kernel's. Only the socket is Windows': `std::net::TcpStream` behind
//! [`crate::HostStream`]. The body is capped so a runaway response cannot grow
//! the process without bound; the parser keeps 2 KiB of text regardless.

use std::net::TcpStream;
use std::time::Duration;

use crate::{now_unix, random_bytes, HostStream, Page};

/// Bytes read from one response before the connection is dropped.
const READ_LIMIT: usize = 512 * 1024;
/// Redirects followed before the navigation is reported as a loop.
const REDIRECT_LIMIT: u32 = 4;

/// Fetches `url`, runs its scripts and lays the resulting page out.
pub fn load(url: &str, width: i32) -> Result<Page, String> {
    let (html, status, received, chunked, final_url) = fetch_document(url)?;
    let outcome = crate::scripts::execute(&html, &final_url);
    let document = vantheor_browser::Document::parse(&outcome.html);
    let layout = vantheor_browser::layout(&document, width);
    let mut note = describe(status, received, html.len(), chunked, &final_url);
    note.push_str(&crate::scripts::summary(&outcome));
    Ok(Page {
        document,
        layout: Box::new(layout),
        status: note,
    })
}

/// Fetches a script or other subresource and returns its decoded text.
pub fn fetch_text(url: &str) -> Result<(String, String), String> {
    let (text, _status, _received, _chunked, final_url) = fetch_document(url)?;
    Ok((text, final_url))
}

fn fetch_document(url: &str) -> Result<(String, u16, usize, bool, String), String> {
    let (bytes, status, final_url) = fetch_bytes(url)?;
    let head = vantheor_http::parse_head(&bytes)
        .map_err(|error| format!("响应头无法解析：{}", error.as_str()))?;
    let body = if head.chunked {
        let mut decoded = vec![0u8; READ_LIMIT];
        let length = vantheor_http::decode_chunked(&bytes[head.body_start..], &mut decoded);
        decoded.truncate(length);
        decoded
    } else {
        let length = vantheor_http::body_len(&head, bytes.len());
        bytes[head.body_start..head.body_start + length].to_vec()
    };
    let text = String::from_utf8_lossy(&body).into_owned();
    Ok((text, status, bytes.len(), head.chunked, final_url))
}

fn describe(status: u16, received: usize, body: usize, chunked: bool, url: &str) -> String {
    format!(
        "HTTP {status} · 收到 {received} 字节 · 正文 {body} 字节{} · {url}",
        if chunked { "（分块）" } else { "" }
    )
}

/// Downloads `url`, following up to [`REDIRECT_LIMIT`] redirects.
fn fetch_bytes(url: &str) -> Result<(Vec<u8>, u16, String), String> {
    let mut current = url.to_string();
    for _ in 0..=REDIRECT_LIMIT {
        let parsed = vantheor_http::parse_url(&current)
            .map_err(|error| format!("地址无法解析：{}", error.as_str()))?;
        let mut request = [0u8; 1024];
        let length = vantheor_http::build_get(&parsed, &mut request)
            .map_err(|error| format!("请求无法构造：{}", error.as_str()))?;
        let bytes = exchange(parsed.host, parsed.port, parsed.scheme, &request[..length])?;
        let head = vantheor_http::parse_head(&bytes)
            .map_err(|error| format!("响应头无法解析：{}", error.as_str()))?;
        if (300..400).contains(&head.status) {
            if let Some(location) = header(&bytes[..head.body_start], "location") {
                current = resolve(&current, &location);
                continue;
            }
        }
        return Ok((bytes, head.status, current));
    }
    Err("重定向次数过多".into())
}

/// Runs one request over plain TCP or TLS and reads the whole answer.
fn exchange(
    host: &str,
    port: u16,
    scheme: vantheor_http::Scheme,
    request: &[u8],
) -> Result<Vec<u8>, String> {
    let socket = TcpStream::connect((host, port))
        .map_err(|error| format!("连接 {host}:{port} 失败：{error}"))?;
    let _ = socket.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = socket.set_write_timeout(Some(Duration::from_secs(20)));
    let _ = socket.set_nodelay(true);
    let mut stream = HostStream { socket };
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];

    match scheme {
        vantheor_http::Scheme::Http => {
            if !vantheor_tls::Stream::send(&mut stream, request) {
                return Err("发送请求失败".into());
            }
            while out.len() < READ_LIMIT {
                match vantheor_tls::Stream::recv(&mut stream, &mut chunk) {
                    Some(count) => out.extend_from_slice(&chunk[..count]),
                    None => break,
                }
            }
        }
        vantheor_http::Scheme::Https => {
            let mut buffers = Box::new(vantheor_tls::Buffers::new());
            let mut client = vantheor_tls::Client::new();
            let peer = vantheor_tls::Peer {
                host,
                anchors: &[],
                roots: vantheor_x509::roots::ROOTS,
                now_unix: now_unix(),
            };
            let random = random_bytes();
            client
                .handshake(&mut stream, &peer, &random, &mut buffers)
                .map_err(|error| match client.certificate_error() {
                    Some(cause) => format!("证书校验失败：{}", cause.as_str()),
                    None => format!("TLS 握手失败：{}", error.as_str()),
                })?;
            client
                .send(&mut stream, request, &mut buffers)
                .map_err(|error| format!("发送请求失败：{}", error.as_str()))?;
            while out.len() < READ_LIMIT {
                match client.receive(&mut stream, &mut chunk, &mut buffers) {
                    Ok(0) => break,
                    Ok(count) => out.extend_from_slice(&chunk[..count]),
                    // The server ends the stream after the body, so a close is
                    // normal once the first bytes are in.
                    Err(_) if !out.is_empty() => break,
                    Err(error) => return Err(format!("读取响应失败：{}", error.as_str())),
                }
            }
        }
    }
    if out.is_empty() {
        return Err("服务器没有返回任何字节".into());
    }
    Ok(out)
}

/// The value of the first header named `name`, case-insensitively.
fn header(head: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(head);
    for line in text.split("\r\n").skip(1) {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value.trim().to_string());
        }
    }
    None
}

/// Resolves `href` against the address it was found on.
///
/// Absolute URLs and `//host/path` are taken as written, `/path` keeps the
/// current authority, anything else is joined to the current directory.
/// Fragments and non-HTTP schemes (mailto:, javascript:) resolve to the page
/// itself, because this browser does not implement them.
pub fn resolve(base: &str, href: &str) -> String {
    let href = href.trim();
    let href = href.split('#').next().unwrap_or("");
    if href.is_empty() {
        return base.to_string();
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return href.to_string();
    }
    if lower.starts_with("mailto:") || lower.starts_with("javascript:") || lower.starts_with("about:") {
        return base.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return href.to_string();
    };
    let authority = match rest.find('/') {
        Some(at) => &rest[..at],
        None => rest,
    };
    if let Some(stripped) = href.strip_prefix("//") {
        return format!("{scheme}://{stripped}");
    }
    if href.starts_with('/') {
        return format!("{scheme}://{authority}{href}");
    }
    // Join a relative reference to the base's directory, the slash after the
    // authority excluded.
    let directory = match rest.rfind('/') {
        Some(at) if at > authority.len() => &rest[authority.len() + 1..=at],
        _ => "",
    };
    format!("{scheme}://{authority}/{directory}{href}")
}
