//! One blocking navigation: connect, send, read, decode, parse, lay out.
//!
//! Requests carry the session jar's cookies, form submissions switch to POST
//! with `application/x-www-form-urlencoded`, and `Set-Cookie` headers update
//! the jar for the next hop. Redirects are followed (POST turns into GET on
//! 301/302/303). HTTPS runs the same bytes through `vantheor-tls` with
//! `vantheor_x509::roots::ROOTS`, so the certificate judgement is the kernel's.
//! Only the socket is Windows': `std::net::TcpStream` behind
//! [`crate::HostStream`]. The body is capped so a runaway response cannot grow
//! the process without bound.

use std::net::TcpStream;
use std::time::Duration;

use crate::{now_unix, random_bytes, HostStream, Page};

/// Bytes read from one response before the connection is dropped.
const READ_LIMIT: usize = 512 * 1024;
/// Redirects followed before the navigation is reported as a loop.
const REDIRECT_LIMIT: u32 = 4;
/// Largest image asset fetched for one page.
const MAX_IMAGE_BYTES: usize = 512 * 1024;
/// Largest image asset kept by the cache.
const MAX_IMAGES: usize = 8;

/// A pending navigation produced by a script (`location.href = ...` or a form
/// submit) and followed by the load loop.
pub struct Pending {
    pub url: String,
    pub method: String,
    pub body: String,
}

/// Fetches `url`, runs its scripts and lays the resulting page out.
pub fn load(url: &str, width: i32) -> Result<Page, String> {
    load_pending(
        Pending {
            url: url.to_string(),
            method: "GET".to_string(),
            body: String::new(),
        },
        width,
    )
}

/// Fetches a form submission: `POST` with an urlencoded body (the response
/// may still redirect or run scripts like any other navigation).
pub fn load_post(url: &str, body: &str, width: i32) -> Result<Page, String> {
    load_pending(
        Pending {
            url: url.to_string(),
            method: "POST".to_string(),
            body: body.to_string(),
        },
        width,
    )
}

fn load_pending(mut pending: Pending, width: i32) -> Result<Page, String> {
    for _hop in 0..5 {
        let body = if pending.method == "POST" && !pending.body.is_empty() {
            Some(pending.body.as_str())
        } else {
            None
        };
        let (html, status, received, chunked, final_url) =
            fetch_document_with(&pending.url, &pending.method, body, None, None)?;
        let mut outcome = crate::scripts::run(&html, &final_url);
        if let Some(target) = outcome.navigate.clone() {
            pending = Pending {
                url: target,
                method: "GET".to_string(),
                body: String::new(),
            };
            continue;
        }
        if let Some(request) = outcome.submit.take() {
            pending = if request.method == "post" {
                Pending {
                    url: request.action,
                    method: "POST".to_string(),
                    body: request.body,
                }
            } else {
                Pending {
                    url: append_query(&request.action, &request.body),
                    method: "GET".to_string(),
                    body: String::new(),
                }
            };
            continue;
        }
        let mut assets: Vec<vantheor_browser::Asset> = Vec::new();
        let mut image_files: Vec<Option<String>> = Vec::new();
        if let Some(runtime) = &outcome.runtime {
            let mut seen: Vec<String> = Vec::new();
            for src in runtime.image_sources() {
                if assets.len() >= MAX_IMAGES {
                    break;
                }
                if seen.iter().any(|item| item == &src) {
                    continue;
                }
                seen.push(src.clone());
                let absolute = resolve(&final_url, &src);
                if let Some((data, file)) = crate::assets::load(&final_url, &absolute) {
                    let source: &'static str = Box::leak(src.into_boxed_str());
                    assets.push(vantheor_browser::Asset { source, data });
                    image_files.push(file);
                }
            }
        }
        let document = vantheor_browser::Document::parse_with_images(&outcome.html, &assets);
        let layout = vantheor_browser::layout(&document, width);
        let mut note = describe(status, received, html.len(), chunked, &final_url);
        note.push_str(&outcome.summary());
        return Ok(Page {
            document,
            layout: Box::new(layout),
            status: note,
            runtime: outcome.runtime,
            images: image_files,
        });
    }
    Err("脚本触发的跳转次数过多".into())
}

/// Re-serializes a live runtime (after a script mutated the DOM) and rebuilds
/// the document, layout and image table without reloading the page.
pub fn render_runtime(
    runtime: &crate::scripts::Runtime,
    width: i32,
) -> (
    vantheor_browser::Document,
    Box<vantheor_browser::Layout>,
    Vec<Option<String>>,
) {
    let html = runtime.serialize();
    let mut assets: Vec<vantheor_browser::Asset> = Vec::new();
    let mut image_files: Vec<Option<String>> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for src in runtime.image_sources() {
        if assets.len() >= MAX_IMAGES {
            break;
        }
        if seen.iter().any(|item| item == &src) {
            continue;
        }
        seen.push(src.clone());
        let absolute = resolve(&runtime.base_url, &src);
        if let Some((data, file)) = crate::assets::load(&runtime.base_url, &absolute) {
            let source: &'static str = Box::leak(src.into_boxed_str());
            assets.push(vantheor_browser::Asset { source, data });
            image_files.push(file);
        }
    }
    let document = vantheor_browser::Document::parse_with_images(&html, &assets);
    let layout = Box::new(vantheor_browser::layout(&document, width));
    (document, layout, image_files)
}

fn append_query(action: &str, query: &str) -> String {
    if query.is_empty() {
        action.to_string()
    } else if action.contains('?') {
        format!("{action}&{query}")
    } else {
        format!("{action}?{query}")
    }
}

/// Fetches a script or other text subresource and returns its decoded text.
pub fn fetch_text(origin: &str, url: &str) -> Result<(String, String), String> {
    let (text, _status, _received, _chunked, final_url) =
        fetch_document_with(url, "GET", None, None, Some(origin))?;
    Ok((text, final_url))
}

/// Fetches raw bytes for an image asset, stripping the response head and any
/// chunked framing.
pub fn fetch_resource(origin: &str, url: &str) -> Result<Vec<u8>, String> {
    let (bytes, _status, _final_url) = fetch_bytes_with(url, "GET", None, None, MAX_IMAGE_BYTES, Some(origin))?;
    let head = vantheor_http::parse_head(&bytes)
        .map_err(|error| format!("响应头无法解析：{}", error.as_str()))?;
    let body = if head.chunked {
        let mut decoded = vec![0u8; MAX_IMAGE_BYTES];
        let length = vantheor_http::decode_chunked(&bytes[head.body_start..], &mut decoded);
        decoded.truncate(length);
        decoded
    } else {
        let length = vantheor_http::body_len(&head, bytes.len());
        bytes[head.body_start..head.body_start + length].to_vec()
    };
    Ok(body)
}

/// Synchronous request used by the page's `fetch()` binding: returns the
/// status code and decoded body text. Subresources and their redirects must
/// stay within the document origin.
pub fn sync_request(
    origin: &str,
    url: &str,
    method: &str,
    body: &str,
    content_type: Option<&str>,
) -> Result<(u16, String), String> {
    let body = if method == "GET" { None } else { Some(body) };
    let (text, status, _received, _chunked, _final) =
        fetch_document_with(url, method, body, content_type, Some(origin))?;
    Ok((status, text))
}

fn fetch_document_with(
    url: &str,
    method: &str,
    body: Option<&str>,
    content_type: Option<&str>,
    origin: Option<&str>,
) -> Result<(String, u16, usize, bool, String), String> {
    let (bytes, status, final_url) =
        fetch_bytes_with(url, method, body, content_type, READ_LIMIT, origin)?;
    let head = vantheor_http::parse_head(&bytes)
        .map_err(|error| format!("响应头无法解析：{}", error.as_str()))?;
    let decoded = if head.chunked {
        let mut decoded = vec![0u8; READ_LIMIT];
        let length = vantheor_http::decode_chunked(&bytes[head.body_start..], &mut decoded);
        decoded.truncate(length);
        decoded
    } else {
        let length = vantheor_http::body_len(&head, bytes.len());
        bytes[head.body_start..head.body_start + length].to_vec()
    };
    let text = String::from_utf8_lossy(&decoded).into_owned();
    Ok((text, status, bytes.len(), head.chunked, final_url))
}

fn describe(status: u16, received: usize, body: usize, chunked: bool, url: &str) -> String {
    format!(
        "HTTP {status} · 收到 {received} 字节 · 正文 {body} 字节{} · {url}",
        if chunked { "（分块）" } else { "" }
    )
}

/// Downloads `url`, following up to [`REDIRECT_LIMIT`] redirects. POST becomes
/// GET after a 301/302/303, as browsers do after a login form redirect.
fn fetch_bytes_with(
    url: &str,
    method: &str,
    body: Option<&str>,
    content_type: Option<&str>,
    limit: usize,
    origin: Option<&str>,
) -> Result<(Vec<u8>, u16, String), String> {
    let mut current = url.to_string();
    let mut method = method.to_string();
    let mut body = body.map(|text| text.to_string());
    let mut content_type = content_type.map(|text| text.to_string());
    for _ in 0..=REDIRECT_LIMIT {
        let parsed = vantheor_http::parse_url(&current)
            .map_err(|error| format!("地址无法解析：{}", error.as_str()))?;
        if let Some(origin) = origin {
            if !same_origin(origin, &parsed) {
                return Err("只允许同源子资源请求".into());
            }
        }
        let cookie = crate::session::cookie_header(&current);
        let body_bytes = body.as_deref().unwrap_or("").as_bytes();
        let effective_type = content_type.clone().or_else(|| {
            if method == "POST" {
                Some("application/x-www-form-urlencoded".to_string())
            } else {
                None
            }
        });
        let mut request = vec![0u8; 2048 + body_bytes.len()];
        let length = vantheor_http::build_request(
            &parsed,
            &method,
            effective_type.as_deref(),
            cookie.as_deref(),
            body_bytes,
            &mut request,
        )
        .map_err(|error| format!("请求无法构造：{}", error.as_str()))?;
        let bytes = exchange(parsed.host, parsed.port, parsed.scheme, &request[..length], limit)?;
        let head = vantheor_http::parse_head(&bytes)
            .map_err(|error| format!("响应头无法解析：{}", error.as_str()))?;
        crate::session::store_from_head(&current, &bytes[..head.body_start]);
        if (300..400).contains(&head.status) {
            if let Some(location) = header(&bytes[..head.body_start], "location") {
                if head.status == 301 || head.status == 302 || head.status == 303 {
                    method = "GET".to_string();
                    body = None;
                    content_type = None;
                }
                current = resolve(&current, &location);
                continue;
            }
        }
        return Ok((bytes, head.status, current));
    }
    Err("重定向次数过多".into())
}

pub(crate) fn same_origin(origin: &str, target: &vantheor_http::Url<'_>) -> bool {
    vantheor_http::parse_url(origin).is_ok_and(|source| {
        source.scheme == target.scheme
            && source.port == target.port
            && source.host.eq_ignore_ascii_case(target.host)
    })
}

/// Runs one request over plain TCP or TLS and reads the whole answer.
fn exchange(
    host: &str,
    port: u16,
    scheme: vantheor_http::Scheme,
    request: &[u8],
    limit: usize,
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
            while out.len() < limit {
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
            while out.len() < limit {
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

#[cfg(test)]
mod tests {
    use super::same_origin;
    use vantheor_http::parse_url;

    #[test]
    fn origin_uses_scheme_host_and_port() {
        let base = "https://example.test/page";
        let same_site = parse_url("https://EXAMPLE.test:443/asset").unwrap();
        let other_port = parse_url("https://example.test:444/asset").unwrap();
        let other_scheme = parse_url("http://example.test/asset").unwrap();
        let other_host = parse_url("https://other.test/asset").unwrap();
        assert!(same_origin(base, &same_site));
        assert!(!same_origin(base, &other_port));
        assert!(!same_origin(base, &other_scheme));
        assert!(!same_origin(base, &other_host));
    }
}
