//! `<script>` extraction for hosts that execute JavaScript.
//!
//! The layout parser deliberately skips script bodies, so this module scans the
//! same HTML source a second time and hands the host every executable script in
//! document order, together with the byte range of the whole element so the
//! host can splice `document.write` output back into the page before layout.
//!
//! Capacity is fixed and allocation-free, matching the rest of the crate:
//! [`MAX_SCRIPTS`] scripts, [`MAX_SCRIPT_TEXT`] bytes of inline source and
//! [`MAX_SCRIPT_SRC`] bytes of external URLs. Anything beyond a limit sets
//! [`Scripts::truncated`] so the host can refuse to run a partial program.

/// Largest number of script elements remembered.
pub const MAX_SCRIPTS: usize = 16;
/// Bytes of inline script source kept across all scripts.
pub const MAX_SCRIPT_TEXT: usize = 32768;
/// Bytes of external `src` URLs kept across all scripts.
pub const MAX_SCRIPT_SRC: usize = 512;

#[derive(Clone, Copy)]
pub struct Script {
    /// Byte range of the whole `<script ...>...</script>` element.
    pub element_start: u32,
    pub element_end: u32,
    /// Inline body range inside [`Scripts::text`].
    pub text_start: u16,
    pub text_end: u16,
    /// External URL range inside [`Scripts::srcs`], empty when inline.
    pub src_start: u16,
    pub src_end: u16,
    /// False for `type="module"` and non-JavaScript types.
    pub executable: bool,
}

pub struct Scripts {
    text: [u8; MAX_SCRIPT_TEXT],
    text_len: usize,
    srcs: [u8; MAX_SCRIPT_SRC],
    srcs_len: usize,
    scripts: [Script; MAX_SCRIPTS],
    count: usize,
    truncated: bool,
}

impl Scripts {
    pub const fn empty() -> Scripts {
        Scripts {
            text: [0; MAX_SCRIPT_TEXT],
            text_len: 0,
            srcs: [0; MAX_SCRIPT_SRC],
            srcs_len: 0,
            scripts: [Script {
                element_start: 0,
                element_end: 0,
                text_start: 0,
                text_end: 0,
                src_start: 0,
                src_end: 0,
                executable: false,
            }; MAX_SCRIPTS],
            count: 0,
            truncated: false,
        }
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn script(&self, index: usize) -> Option<Script> {
        if index < self.count {
            Some(self.scripts[index])
        } else {
            None
        }
    }

    pub fn text(&self, script: &Script) -> &str {
        let slice = &self.text[script.text_start as usize..script.text_end as usize];
        core::str::from_utf8(slice).unwrap_or("")
    }

    pub fn src(&self, script: &Script) -> &str {
        let slice = &self.srcs[script.src_start as usize..script.src_end as usize];
        core::str::from_utf8(slice).unwrap_or("")
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    fn push_text(&mut self, bytes: &[u8]) -> (u16, u16) {
        let start = self.text_len;
        let space = MAX_SCRIPT_TEXT - self.text_len;
        let take = bytes.len().min(space);
        if take < bytes.len() {
            self.truncated = true;
        }
        self.text[self.text_len..self.text_len + take].copy_from_slice(&bytes[..take]);
        self.text_len += take;
        (start as u16, self.text_len as u16)
    }

    fn push_src(&mut self, bytes: &[u8]) -> (u16, u16) {
        let start = self.srcs_len;
        let space = MAX_SCRIPT_SRC - self.srcs_len;
        let take = bytes.len().min(space);
        if take < bytes.len() {
            self.truncated = true;
        }
        self.srcs[self.srcs_len..self.srcs_len + take].copy_from_slice(&bytes[..take]);
        self.srcs_len += take;
        (start as u16, self.srcs_len as u16)
    }
}

pub fn extract_scripts(html: &[u8]) -> Scripts {
    let mut scripts = Scripts::empty();
    let mut index = 0usize;
    while index < html.len() {
        let Some(relative) = find_byte(&html[index..], b'<') else {
            break;
        };
        let start = index + relative;
        if !starts_with_ignore_case(&html[start..], b"<script") {
            index = start + 1;
            continue;
        }
        let after_name = start + 7;
        if after_name < html.len() {
            let byte = html[after_name];
            if !(byte.is_ascii_whitespace() || byte == b'>' || byte == b'/') {
                index = start + 1;
                continue;
            }
        }
        // Parse attributes up to the closing '>'.
        let mut cursor = after_name;
        let mut src: Option<(usize, usize)> = None;
        let mut script_type: Option<(usize, usize)> = None;
        let mut tag_end = html.len();
        while cursor < html.len() {
            while cursor < html.len() && html[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= html.len() {
                break;
            }
            if html[cursor] == b'>' {
                tag_end = cursor + 1;
                break;
            }
            if html[cursor] == b'/' {
                cursor += 1;
                continue;
            }
            let name_start = cursor;
            while cursor < html.len()
                && !html[cursor].is_ascii_whitespace()
                && html[cursor] != b'='
                && html[cursor] != b'>'
            {
                cursor += 1;
            }
            let name = &html[name_start..cursor];
            while cursor < html.len() && html[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let mut value_range: Option<(usize, usize)> = None;
            if cursor < html.len() && html[cursor] == b'=' {
                cursor += 1;
                while cursor < html.len() && html[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if cursor < html.len() && (html[cursor] == b'"' || html[cursor] == b'\'') {
                    let quote = html[cursor];
                    cursor += 1;
                    let value_start = cursor;
                    while cursor < html.len() && html[cursor] != quote {
                        cursor += 1;
                    }
                    value_range = Some((value_start, cursor));
                    if cursor < html.len() {
                        cursor += 1;
                    }
                } else {
                    let value_start = cursor;
                    while cursor < html.len()
                        && !html[cursor].is_ascii_whitespace()
                        && html[cursor] != b'>'
                    {
                        cursor += 1;
                    }
                    value_range = Some((value_start, cursor));
                }
            }
            if let Some(range) = value_range {
                if name.eq_ignore_ascii_case(b"src") {
                    src = Some(range);
                } else if name.eq_ignore_ascii_case(b"type") {
                    script_type = Some(range);
                }
            }
        }
        if tag_end > html.len() {
            break;
        }
        let body_start = tag_end;
        let Some(close_offset) = find_ignore_case(&html[body_start..], b"</script") else {
            index = body_start;
            continue;
        };
        let body_end = body_start + close_offset;
        let close_tag_end = find_byte(&html[body_end..], b'>')
            .map(|offset| body_end + offset + 1)
            .unwrap_or(html.len());
        let executable = match script_type {
            None => true,
            Some((start, end)) => {
                let text = &html[start..end];
                let trimmed = trim_ascii(text);
                trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case(b"text/javascript")
                    || trimmed.eq_ignore_ascii_case(b"application/javascript")
                    || trimmed.eq_ignore_ascii_case(b"text/ecmascript")
                    || trimmed.eq_ignore_ascii_case(b"application/ecmascript")
            }
        };
        if scripts.count < MAX_SCRIPTS {
            let (text_start, text_end) = scripts.push_text(&html[body_start..body_end]);
            let (src_start, src_end) = match src {
                Some((start, end)) => scripts.push_src(&html[start..end]),
                None => (text_end, text_end),
            };
            scripts.scripts[scripts.count] = Script {
                element_start: start as u32,
                element_end: close_tag_end as u32,
                text_start,
                text_end,
                src_start,
                src_end,
                executable,
            };
            scripts.count += 1;
        } else {
            scripts.truncated = true;
        }
        index = close_tag_end;
    }
    scripts
}

fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|byte| *byte == needle)
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &bytes[start..end]
}

fn starts_with_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn find_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_inline_and_external_scripts() {
        let html = b"<html><head><title>t</title></head><body>\
<script>var a = 1;</script>\
<script src='app.js'></script>\
<script type=\"text/template\">skip()</script>\
<SCRIPT type=\"text/javascript\">console.log(2)</SCRIPT>\
</body></html>";
        let scripts = extract_scripts(html);
        assert_eq!(scripts.count(), 4);
        assert!(!scripts.truncated());
        let first = scripts.script(0).unwrap();
        assert!(first.executable);
        assert_eq!(scripts.text(&first), "var a = 1;");
        assert_eq!(scripts.src(&first), "");
        let second = scripts.script(1).unwrap();
        assert!(second.executable);
        assert_eq!(scripts.src(&second), "app.js");
        assert_eq!(scripts.text(&second), "");
        let third = scripts.script(2).unwrap();
        assert!(!third.executable);
        let fourth = scripts.script(3).unwrap();
        assert!(fourth.executable);
        assert_eq!(scripts.text(&fourth), "console.log(2)");
        // Element ranges point at the complete <script> element.
        let start = first.element_start as usize;
        let end = first.element_end as usize;
        assert_eq!(&html[start..end], b"<script>var a = 1;</script>");
    }

    #[test]
    fn handles_attributes_whitespace_and_uppercase() {
        let html = b"<script defer data-x=\"a>b\" src=\"x.js\" type=\"application/javascript\">run()</script>";
        let scripts = extract_scripts(html);
        assert_eq!(scripts.count(), 1);
        let script = scripts.script(0).unwrap();
        assert!(script.executable);
        assert_eq!(scripts.src(&script), "x.js");
        assert_eq!(scripts.text(&script), "run()");
    }

    #[test]
    fn refuses_module_scripts_and_marks_truncation() {
        let html = b"<script type=\"module\">import x from 'y';</script>";
        let scripts = extract_scripts(html);
        assert_eq!(scripts.count(), 1);
        assert!(!scripts.script(0).unwrap().executable);

        let mut big = [b'a'; MAX_SCRIPT_TEXT + 1024];
        let close_start = big.len() - 9;
        big[..8].copy_from_slice(b"<script>");
        big[close_start..].copy_from_slice(b"</script>");
        let scripts = extract_scripts(&big);
        assert_eq!(scripts.count(), 1);
        assert!(scripts.truncated());
    }

    #[test]
    fn ignores_non_script_tags_and_unclosed_scripts() {
        let html = b"<p>text</p><scriptx>no</scriptx><script>var x=1;";
        let scripts = extract_scripts(html);
        assert_eq!(scripts.count(), 0);
        let html = b"<p>a</p><!-- <script> --><p>b</p>";
        let scripts = extract_scripts(html);
        assert_eq!(scripts.count(), 0);
    }
}
