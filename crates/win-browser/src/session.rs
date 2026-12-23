//! In-memory, host-only cookies for the Windows preview.

use std::cell::RefCell;
use std::time::{Duration, SystemTime};

#[derive(Clone)]
struct Cookie {
    name: String,
    value: String,
    host: String,
    path: String,
    secure: bool,
    http_only: bool,
    expires: Option<SystemTime>,
}

const MAX_COOKIES: usize = 128;
const MAX_COOKIE_BYTES: usize = 4096;

thread_local! {
    static JAR: RefCell<Vec<Cookie>> = const { RefCell::new(Vec::new()) };
}

fn path_matches(cookie_path: &str, path: &str) -> bool {
    path == cookie_path || path.strip_prefix(cookie_path).is_some_and(|rest| {
        cookie_path.ends_with('/') || rest.starts_with('/')
    })
}

fn unexpired(cookie: &Cookie, now: SystemTime) -> bool {
    cookie.expires.is_none_or(|expires| expires > now)
}

fn matching(url: &str, script_access: bool) -> Vec<String> {
    let Ok(url) = vantheor_http::parse_url(url) else {
        return Vec::new();
    };
    let path = url.path.split(['?', '#']).next().unwrap_or("/");
    let secure = url.scheme == vantheor_http::Scheme::Https;
    JAR.with(|jar| {
        let mut jar = jar.borrow_mut();
        let now = SystemTime::now();
        jar.retain(|cookie| unexpired(cookie, now));
        let mut matches: Vec<&Cookie> = jar.iter().filter(|cookie| {
            cookie.host.eq_ignore_ascii_case(url.host)
                && (!cookie.secure || secure)
                && (!script_access || !cookie.http_only)
                && path_matches(&cookie.path, path)
        }).collect();
        matches.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        matches.into_iter().map(|cookie| format!("{}={}", cookie.name, cookie.value)).collect()
    })
}

/// Cookie header for the current request.
pub fn cookie_header(url: &str) -> Option<String> {
    let cookies = matching(url, false);
    (!cookies.is_empty()).then(|| cookies.join("; "))
}

/// Cookies visible to script for the current document.
pub fn document_cookie(url: &str) -> String {
    matching(url, true).join("; ")
}

pub fn set_document_cookie(url: &str, text: &str) {
    store_cookie(url, text, true);
}

fn default_path(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(at) => &path[..at],
    }
}

fn store_cookie(url: &str, text: &str, from_script: bool) {
    if text.len() > MAX_COOKIE_BYTES {
        return;
    }
    let Ok(url) = vantheor_http::parse_url(url) else {
        return;
    };
    let mut parts = text.split(';');
    let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
        return;
    };
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty()
        || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&byte))
        || !value.bytes().all(|byte| matches!(byte, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
    {
        return;
    }
    let secure = url.scheme == vantheor_http::Scheme::Https;
    let request_path = url.path.split(['?', '#']).next().unwrap_or("/");
    let mut cookie = Cookie {
        name: name.to_string(),
        value: value.to_string(),
        host: url.host.to_ascii_lowercase(),
        path: default_path(request_path).to_string(),
        secure: false,
        http_only: false,
        expires: None,
    };
    let now = SystemTime::now();
    let mut max_age = None;
    let mut expired_by_date = false;
    for attribute in parts {
        let (key, value) = attribute.trim().split_once('=').unwrap_or((attribute.trim(), ""));
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "path" if value.starts_with('/') => cookie.path = value.to_string(),
            // Keep this preview's cookies on one host. Parent-domain sharing
            // needs public-suffix validation before it can be enabled.
            "domain" if !value.trim_start_matches('.').eq_ignore_ascii_case(url.host) => return,
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "max-age" => max_age = value.parse::<i64>().ok(),
            "expires" => expired_by_date |= value.contains("1970") || value.contains("1969"),
            _ => {}
        }
    }
    if (cookie.secure && !secure) || (cookie.http_only && from_script) {
        return;
    }
    if let Some(age) = max_age {
        cookie.expires = now.checked_add(Duration::from_secs(age.max(0) as u64));
    } else if expired_by_date {
        cookie.expires = Some(now);
    }
    JAR.with(|jar| {
        let same_cookie = |existing: &Cookie| {
            existing.name == cookie.name && existing.host == cookie.host && existing.path == cookie.path
        };
        let mut jar = jar.borrow_mut();
        jar.retain(|existing| unexpired(existing, now));
        if jar.iter().any(|existing| same_cookie(existing)
            && ((from_script && existing.http_only) || (!secure && existing.secure)))
        {
            return;
        }
        jar.retain(|existing| !same_cookie(existing));
        if unexpired(&cookie, now) && jar.len() < MAX_COOKIES {
            jar.push(cookie);
        }
    });
}

/// Stores the server's Set-Cookie response headers.
pub fn store_from_head(url: &str, head: &[u8]) {
    for line in String::from_utf8_lossy(head).lines().skip(1) {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case("set-cookie") {
                store_cookie(url, value, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_session_cookie() {
        let home = "https://example.test/project/index.html";
        store_from_head(home, b"HTTP/1.0 200 OK\r\nSet-Cookie: session=1\r\n\r\n");
        assert_eq!(document_cookie(home), "session=1");
        assert_eq!(document_cookie("https://example.test/project/another?query=1"), "session=1");
        assert_eq!(document_cookie("https://example.test/elsewhere/"), "");
        assert_eq!(document_cookie("https://another.test/project/"), "");
    }

    #[test]
    fn secure_http_only_sessions() {
        let home = "https://example.test/";
        store_from_head(home, b"HTTP/1.0 200 OK\r\nSet-Cookie: session=1; Secure; HttpOnly\r\n\r\n");
        assert_eq!(document_cookie(home), "");
        assert_eq!(cookie_header(home).as_deref(), Some("session=1"));
        set_document_cookie(home, "session=2");
        assert_eq!(cookie_header(home).as_deref(), Some("session=1"));
        assert_eq!(cookie_header("http://example.test/"), None);
    }

    #[test]
    fn session_removal() {
        let home = "https://example.test/";
        set_document_cookie(home, "session=1; Max-Age=15");
        assert_eq!(document_cookie(home), "session=1");
        set_document_cookie(home, "session=1; Max-Age=0");
        assert_eq!(document_cookie(home), "");
    }
}
