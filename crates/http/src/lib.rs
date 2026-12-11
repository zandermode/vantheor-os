#![no_std]

//! HTTP/1.x request building and response head parsing for one blocking GET.
//!
//! The browser needs exactly one thing from the network: the body a server
//! sends in answer to `GET <path> HTTP/1.0`. [`parse_url`] splits an address
//! into host, port and request path; [`build_get`] writes the request bytes
//! into the caller's buffer; [`parse_head`] reads the status line and the
//! headers until the blank line that ends them, and [`body_len`] decides how
//! many of the received bytes belong to the body.
//!
//! Scope: plain `http://` only, one request per connection, no redirects, no
//! cookies, no authentication, no chunked transfer (a chunked response is
//! refused instead of being decoded incorrectly) and no decompression. The
//! caller owns the transport, the timeout and the body buffer, so every
//! function here is a pure function over borrowed memory and allocates nothing.

/// Why a URL, request or response was rejected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The address does not start with `http://`.
    Scheme,
    /// The authority was empty.
    EmptyHost,
    /// The authority carried user information, an IPv6 literal or a character
    /// that does not belong in a host name.
    BadHost,
    /// The port was not a decimal number below 65536.
    BadPort,
    /// The caller's buffer cannot hold the request.
    BufferTooSmall,
    /// No blank line ended the response head.
    Truncated,
    /// The status line was not `HTTP/<digit>.<digit> <code> ...`.
    StatusLine,
    /// A header line had no colon.
    Header,
    /// The response used a transfer coding this client does not implement.
    UnsupportedTransfer,
}

impl Error {
    /// Stable spelling for the boot log and shell replies.
    pub fn as_str(&self) -> &'static str {
        match self {
            Error::Scheme => "unsupported-scheme",
            Error::EmptyHost => "empty-host",
            Error::BadHost => "bad-host",
            Error::BadPort => "bad-port",
            Error::BufferTooSmall => "buffer-too-small",
            Error::Truncated => "truncated-head",
            Error::StatusLine => "bad-status-line",
            Error::Header => "bad-header",
            Error::UnsupportedTransfer => "unsupported-transfer",
        }
    }
}

/// One parsed `http://` address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Url<'a> {
    /// Host name or dotted-quad address, without the port.
    pub host: &'a str,
    /// Port, defaulting to 80.
    pub port: u16,
    /// Request path, defaulting to `/`.
    pub path: &'a str,
}

/// Splits `text` into host, port and path.
///
/// A trailing slash is not required (`http://host` requests `/`), the scheme is
/// matched case-insensitively, and an omitted port becomes 80. User information
/// and IPv6 literals are rejected rather than guessed at: the caller would have
/// to resolve them differently from a `Host:` header.
pub fn parse_url(text: &str) -> Result<Url<'_>, Error> {
    let text = text.trim();
    let rest = match text.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("http://") => &text[7..],
        _ => return Err(Error::Scheme),
    };
    if rest.is_empty() {
        return Err(Error::EmptyHost);
    }
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    if authority.contains('@') || authority.starts_with('[') {
        return Err(Error::BadHost);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, parse_port(port)?),
        None => (authority, 80),
    };
    if host.is_empty() {
        return Err(Error::EmptyHost);
    }
    let valid = host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-');
    if !valid {
        return Err(Error::BadHost);
    }
    Ok(Url { host, port, path })
}

fn parse_port(text: &str) -> Result<u16, Error> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::BadPort);
    }
    match text.parse::<u32>() {
        Ok(value) if value <= u32::from(u16::MAX) => Ok(value as u16),
        _ => Err(Error::BadPort),
    }
}

/// Reads a dotted quad, rejecting lengths and values outside the IPv4 range.
///
/// The kernel uses this to decide whether it can send a request without a name
/// lookup; a host name returns `None` instead of being misread as an address.
pub fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
    let mut octets = [0u8; 4];
    let mut parts = text.split('.');
    for octet in octets.iter_mut() {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let value = part.parse::<u16>().ok()?;
        if value > 255 {
            return None;
        }
        *octet = value as u8;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(octets)
}

/// Writes `GET <path> HTTP/1.0` and the headers this client sends.
///
/// `Connection: close` tells the server to end the transfer with a FIN, which
/// is how the kernel learns the body is complete when no `Content-Length` was
/// announced. The port is only added to `Host:` when it is not the default.
pub fn build_get(url: &Url<'_>, out: &mut [u8]) -> Result<usize, Error> {
    let mut len = 0usize;
    push(out, &mut len, b"GET ")?;
    push(out, &mut len, url.path.as_bytes())?;
    push(out, &mut len, b" HTTP/1.0\r\nHost: ")?;
    push(out, &mut len, url.host.as_bytes())?;
    if url.port != 80 {
        push(out, &mut len, b":")?;
        let mut digits = [0u8; 5];
        let mut count = 0usize;
        let mut value = url.port;
        loop {
            digits[count] = b'0' + (value % 10) as u8;
            count += 1;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        while count > 0 {
            count -= 1;
            push(out, &mut len, &digits[count..count + 1])?;
        }
    }
    push(out, &mut len, b"\r\nConnection: close\r\nUser-Agent: Vantheor/1.0\r\n\r\n")?;
    Ok(len)
}

fn push(out: &mut [u8], len: &mut usize, bytes: &[u8]) -> Result<(), Error> {
    if *len + bytes.len() > out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[*len..*len + bytes.len()].copy_from_slice(bytes);
    *len += bytes.len();
    Ok(())
}

/// The part of a response that precedes the body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Head {
    /// Three-digit status code.
    pub status: u16,
    /// Offset of the first body byte in the response buffer.
    pub body_start: usize,
    /// Announced body length, when the server sent one.
    pub content_length: Option<usize>,
}

/// Parses the status line and every header up to the blank line.
///
/// A response without the blank line is reported as [`Error::Truncated`], so a
/// caller that stopped reading early can never mistake a partial head for a
/// body. Header names are matched case-insensitively and values are trimmed.
pub fn parse_head(bytes: &[u8]) -> Result<Head, Error> {
    let end = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or(Error::Truncated)?
        + 4;
    let head = &bytes[..end];
    let mut lines = head.split(|byte| *byte == b'\n');
    let status_line = trim(trim_cr(lines.next().ok_or(Error::StatusLine)?));
    let mut parts = status_line.split(|byte| *byte == b' ');
    let version = parts.next().ok_or(Error::StatusLine)?;
    if version.len() != 8
        || !version.starts_with(b"HTTP/")
        || version[6] != b'.'
        || !version[5].is_ascii_digit()
        || !version[7].is_ascii_digit()
    {
        return Err(Error::StatusLine);
    }
    let code = parts.next().ok_or(Error::StatusLine)?;
    if code.len() != 3 || !code.iter().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::StatusLine);
    }
    let status = u16::from(code[0] - b'0') * 100
        + u16::from(code[1] - b'0') * 10
        + u16::from(code[2] - b'0');
    let mut content_length = None;
    for line in lines {
        let line = trim(trim_cr(line));
        if line.is_empty() {
            continue;
        }
        let colon = line.iter().position(|byte| *byte == b':').ok_or(Error::Header)?;
        let name = trim(&line[..colon]);
        let value = trim(&line[colon + 1..]);
        if name.eq_ignore_ascii_case(b"content-length") {
            let text = core::str::from_utf8(value).map_err(|_| Error::Header)?;
            content_length = Some(text.parse::<usize>().map_err(|_| Error::Header)?);
        } else if name.eq_ignore_ascii_case(b"transfer-encoding")
            && value.windows(7).any(|word| word.eq_ignore_ascii_case(b"chunked"))
        {
            return Err(Error::UnsupportedTransfer);
        }
    }
    Ok(Head {
        status,
        body_start: end,
        content_length,
    })
}

/// Bytes of `total` that belong to the body.
///
/// With a `Content-Length` the count is clamped to it, so a server that keeps
/// the connection open cannot be read past its own announcement. Without one
/// everything after the head counts, which is complete only once the peer
/// closed the connection.
pub fn body_len(head: &Head, total: usize) -> usize {
    let available = total.saturating_sub(head.body_start);
    match head.content_length {
        Some(length) => available.min(length),
        None => available,
    }
}

fn trim_cr(line: &[u8]) -> &[u8] {
    match line.split_last() {
        Some((b'\r', rest)) => rest,
        _ => line,
    }
}

fn trim(bytes: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && (bytes[start] == b' ' || bytes[start] == b'\t') {
        start += 1;
    }
    while end > start && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        end -= 1;
    }
    &bytes[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_address() {
        let url = parse_url("http://10.0.2.2:8080/index.html").expect("valid address");
        assert_eq!(url.host, "10.0.2.2");
        assert_eq!(url.port, 8080);
        assert_eq!(url.path, "/index.html");
    }

    #[test]
    fn defaults_the_port_and_the_path() {
        let url = parse_url("HTTP://Example.COM").expect("valid address");
        assert_eq!(url.host, "Example.COM");
        assert_eq!(url.port, 80);
        assert_eq!(url.path, "/");
        assert_eq!(url.path, "/");
    }

    #[test]
    fn rejects_other_schemes_and_empty_hosts() {
        assert_eq!(parse_url("https://10.0.2.2/"), Err(Error::Scheme));
        assert_eq!(parse_url("about:home"), Err(Error::Scheme));
        assert_eq!(parse_url("http://"), Err(Error::EmptyHost));
        assert_eq!(parse_url("http:///path"), Err(Error::EmptyHost));
    }

    #[test]
    fn rejects_userinfo_ipv6_and_bad_ports() {
        assert_eq!(parse_url("http://user@10.0.2.2/"), Err(Error::BadHost));
        assert_eq!(parse_url("http://[fec0::2]/"), Err(Error::BadHost));
        assert_eq!(parse_url("http://10.0.2.2:/"), Err(Error::BadPort));
        assert_eq!(parse_url("http://10.0.2.2:70000/"), Err(Error::BadPort));
        assert_eq!(parse_url("http://10.0.2.2:8o80/"), Err(Error::BadPort));
        assert_eq!(parse_url("http://10.0.2.2/a b"), Ok(Url {
            host: "10.0.2.2",
            port: 80,
            path: "/a b",
        }));
    }

    #[test]
    fn reads_dotted_quads_only() {
        assert_eq!(parse_ipv4("10.0.2.2"), Some([10, 0, 2, 2]));
        assert_eq!(parse_ipv4("255.255.255.255"), Some([255, 255, 255, 255]));
        assert_eq!(parse_ipv4("10.0.2"), None);
        assert_eq!(parse_ipv4("10.0.2.2.1"), None);
        assert_eq!(parse_ipv4("10.0.2.256"), None);
        assert_eq!(parse_ipv4("example.com"), None);
        assert_eq!(parse_ipv4("10.0.2."), None);
        assert_eq!(parse_ipv4(""), None);
    }

    #[test]
    fn builds_a_get_with_the_authority_in_the_host_header() {
        let url = parse_url("http://10.0.2.2:8080/page").expect("valid address");
        let mut buffer = [0u8; 256];
        let len = build_get(&url, &mut buffer).expect("request fits");
        assert_eq!(
            &buffer[..len],
            b"GET /page HTTP/1.0\r\nHost: 10.0.2.2:8080\r\nConnection: close\r\n\
              User-Agent: Vantheor/1.0\r\n\r\n"
        );
    }

    #[test]
    fn omits_the_default_port_from_the_host_header() {
        let url = parse_url("http://10.0.2.2/").expect("valid address");
        let mut buffer = [0u8; 256];
        let len = build_get(&url, &mut buffer).expect("request fits");
        let text = core::str::from_utf8(&buffer[..len]).expect("ASCII");
        assert!(text.contains("Host: 10.0.2.2\r\n"), "{text}");
    }

    #[test]
    fn refuses_a_request_that_does_not_fit() {
        let url = parse_url("http://10.0.2.2/").expect("valid address");
        let mut buffer = [0u8; 8];
        assert_eq!(build_get(&url, &mut buffer), Err(Error::BufferTooSmall));
    }

    #[test]
    fn parses_a_head_with_a_length() {
        let response = b"HTTP/1.0 200 OK\r\nContent-Type: text/html\r\nContent-Length: 12\r\n\r\nhello world!";
        let head = parse_head(response).expect("valid head");
        assert_eq!(head.status, 200);
        assert_eq!(head.content_length, Some(12));
        assert_eq!(&response[head.body_start..], b"hello world!");
        assert_eq!(body_len(&head, response.len()), 12);
    }

    #[test]
    fn header_names_are_case_insensitive_and_values_trimmed() {
        let response = b"HTTP/1.0 404 Not Found\r\ncontent-LENGTH:   7  \r\n\r\nmissing";
        let head = parse_head(response).expect("valid head");
        assert_eq!(head.status, 404);
        assert_eq!(head.content_length, Some(7));
        assert_eq!(body_len(&head, response.len()), 7);
    }

    #[test]
    fn a_head_without_a_blank_line_is_truncated() {
        assert_eq!(
            parse_head(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n"),
            Err(Error::Truncated)
        );
    }

    #[test]
    fn malformed_status_lines_and_headers_are_rejected() {
        assert_eq!(parse_head(b"HTTP/1.0 OK\r\n\r\n"), Err(Error::StatusLine));
        assert_eq!(parse_head(b"ICY 200 OK\r\n\r\n"), Err(Error::StatusLine));
        assert_eq!(parse_head(b"HTTP/1.0 20 OK\r\n\r\n"), Err(Error::StatusLine));
        assert_eq!(parse_head(b"HTTP/1.0 200 OK\r\nbroken\r\n\r\n"), Err(Error::Header));
        assert_eq!(
            parse_head(b"HTTP/1.0 200 OK\r\nContent-Length: two\r\n\r\n"),
            Err(Error::Header)
        );
    }

    #[test]
    fn chunked_responses_are_refused_instead_of_misread() {
        let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(parse_head(response), Err(Error::UnsupportedTransfer));
    }

    #[test]
    fn a_body_without_a_length_runs_to_the_end() {
        let response = b"HTTP/1.0 200 OK\r\n\r\nall of this";
        let head = parse_head(response).expect("valid head");
        assert_eq!(head.content_length, None);
        assert_eq!(body_len(&head, response.len()), response.len() - head.body_start);
        assert_eq!(body_len(&head, head.body_start), 0);
    }

    #[test]
    fn a_shorter_body_is_clamped_to_what_arrived() {
        let response = b"HTTP/1.0 200 OK\r\nContent-Length: 100\r\n\r\nshort";
        let head = parse_head(response).expect("valid head");
        assert_eq!(body_len(&head, response.len()), 5);
    }
}
