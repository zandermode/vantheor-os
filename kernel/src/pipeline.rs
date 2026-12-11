//! Shell pipelines and output redirection: `a | b`, `> file` and `>> file`.
//!
//! The terminal runs one canonical command per line; this module adds the two
//! operators a daily session needs. Every stage goes through the same dialect
//! table as a plain command, so `type` and `dir` also work inside a pipeline.
//!
//! Boundaries, stated instead of implied: there is no quoting, no escape
//! character, no variable expansion, no subshell, no stderr redirection and no
//! `2>&1`, so a pattern that contains `|` or `>` cannot be expressed. One
//! pipeline carries at most [`PIPE_BYTES`] and fails instead of truncating.
//! Redirect targets are resolved the same way `cat` resolves them: an absolute
//! path is used as written, a bare name lives under `/home`.

use alloc::format;
use alloc::string::{String, ToString};

use vantheor_shellcmd::resolve;
use vantheor_vfs::{Entry, MAX_NAME};

use crate::fs;

/// Bytes a pipeline may carry between stages and into a redirected file.
pub const PIPE_BYTES: usize = 1024;
/// Root entries `ls` reports inside a pipeline.
const MAX_ENTRIES: usize = 16;

const EMPTY_ENTRY: Entry = Entry {
    name: [0; MAX_NAME],
    name_len: 0,
    is_dir: false,
    len: 0,
};

/// Result of one pipeline, ready for the terminal to display.
pub struct Outcome {
    /// Final stage output, empty when the pipeline redirected to a file.
    pub output: String,
    /// Absolute path the output was written to, when there was a redirect.
    pub redirect: Option<String>,
    /// True for `>>`, which appends instead of replacing.
    pub append: bool,
    /// Number of stages that ran.
    pub stages: usize,
    /// Bytes of the final output or of the file written.
    pub bytes: usize,
    /// Whether a redirect reached the data volume (as opposed to memory only).
    pub changed: bool,
}

/// Runs a line that contains `|` or `>` and reports what happened.
pub fn run(command: &str) -> Result<Outcome, &'static str> {
    let (body, target, append) = split_redirect(command);
    let redirect = match target {
        Some(target) => {
            if target.is_empty() {
                return Err("pipeline: missing redirect target");
            }
            Some(resolve_path(target))
        }
        None => None,
    };
    let mut stages = 0usize;
    let mut data = String::new();
    for (index, stage) in body.split('|').enumerate() {
        let stage = stage.trim();
        if stage.is_empty() {
            return Err("pipeline: empty stage");
        }
        let canonical = canonical(stage);
        let next = execute(&canonical, if index == 0 { "" } else { data.as_str() })?;
        if next.len() > PIPE_BYTES {
            return Err("pipeline: output too large");
        }
        data = next;
        stages += 1;
    }
    match redirect {
        Some(path) => {
            let mut payload = if append {
                read_text(&path).unwrap_or_default()
            } else {
                String::new()
            };
            payload.push_str(&data);
            if payload.len() > PIPE_BYTES {
                return Err("pipeline: redirect too large");
            }
            let changed = fs::write_persistent(&path, payload.as_bytes())
                .map_err(|_| "pipeline: cannot write redirect")?;
            Ok(Outcome {
                output: String::new(),
                redirect: Some(path),
                append,
                stages,
                bytes: payload.len(),
                changed,
            })
        }
        None => {
            let bytes = data.len();
            Ok(Outcome {
                output: data,
                redirect: None,
                append: false,
                stages,
                bytes,
                changed: false,
            })
        }
    }
}

/// Splits `command` into the pipeline body and an optional redirect target.
fn split_redirect(command: &str) -> (&str, Option<&str>, bool) {
    if let Some(index) = command.find(">>") {
        (command[..index].trim(), Some(command[index + 2..].trim()), true)
    } else if let Some(index) = command.find('>') {
        (
            command[..index].trim(),
            Some(command[index + 1..].trim()),
            false,
        )
    } else {
        (command, None, false)
    }
}

/// Maps a typed stage spelling to the canonical command the table uses.
fn canonical(stage: &str) -> String {
    match resolve(stage) {
        Ok(invocation) => invocation.text().to_string(),
        Err(_) => stage.to_string(),
    }
}

/// Runs one stage with the previous stage's output as its standard input.
fn execute(text: &str, input: &str) -> Result<String, &'static str> {
    let name = text.split_whitespace().next().unwrap_or("");
    let rest = text[name.len()..].trim();
    match name {
        "echo" => Ok(format!("{rest}\n")),
        "cat" => {
            if rest.is_empty() {
                Ok(input.to_string())
            } else {
                read_text(&resolve_path(rest))
            }
        }
        "grep" => {
            if rest.is_empty() {
                return Err("pipeline: grep needs a pattern");
            }
            let mut out = String::new();
            for line in input.lines() {
                if line.contains(rest) {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            Ok(out)
        }
        "wc" => Ok(format!(
            "LINES={} WORDS={} BYTES={}\n",
            input.lines().count(),
            input.split_whitespace().count(),
            input.len()
        )),
        "ls" => Ok(list_root()),
        "pwd" => Ok("/\n".to_string()),
        _ => Err("pipeline: unsupported stage"),
    }
}

/// Root listing with one entry per line, the input `grep` and `wc` consume.
fn list_root() -> String {
    let mut entries = [EMPTY_ENTRY; MAX_ENTRIES];
    let count = fs::with(|filesystem| filesystem.list(b"/", &mut entries)).unwrap_or(0);
    let mut out = String::new();
    for entry in &entries[..count] {
        let Ok(name) = core::str::from_utf8(&entry.name[..entry.name_len]) else {
            continue;
        };
        out.push_str(if entry.is_dir { "d " } else { "- " });
        out.push_str(name);
        out.push('\n');
    }
    out
}

/// Reads a UTF-8 file into memory; the cap is the pipeline limit.
fn read_text(path: &str) -> Result<String, &'static str> {
    let mut buffer = [0u8; PIPE_BYTES];
    let size = fs::read_path(path, &mut buffer).map_err(|_| "pipeline: cannot read file")?;
    let text = core::str::from_utf8(&buffer[..size]).map_err(|_| "pipeline: binary file")?;
    Ok(text.to_string())
}

/// Absolute path for a bare name, matching the `cat`/`save` convention.
fn resolve_path(argument: &str) -> String {
    if argument.starts_with('/') {
        argument.to_string()
    } else {
        format!("/home/{argument}")
    }
}
