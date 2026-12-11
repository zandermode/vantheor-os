//! Dialect-independent command resolution for the VANTHEOR terminal.
//!
//! Users type POSIX, CMD, PowerShell, macOS or native spellings; this crate
//! maps every accepted spelling onto one canonical command word plus canonical
//! flags, so the terminal keeps a single dispatcher instead of one branch per
//! shell dialect. It is `no_std` for the kernel and unit-testable on the host.

#![cfg_attr(not(test), no_std)]

/// Canonical flags one invocation may carry.
pub const MAX_FLAGS: usize = 3;
/// Bytes available for the rebuilt canonical command line.
pub const TEXT_BYTES: usize = 48;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dialect {
    /// VANTHEOR's own spellings (Chinese names and their ASCII pinyin forms).
    Native,
    Posix,
    Cmd,
    PowerShell,
    Mac,
}

impl Dialect {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Posix => "posix",
            Self::Cmd => "cmd",
            Self::PowerShell => "powershell",
            Self::Mac => "mac",
        }
    }
}

/// One accepted spelling of a command.
#[derive(Clone, Copy)]
pub struct Entry {
    /// Spelling the user types.
    pub name: &'static str,
    pub dialect: Dialect,
    /// Command word the terminal dispatcher understands.
    pub canonical: &'static str,
    /// `(dialect spelling, canonical flag)` pairs this spelling accepts.
    pub flags: &'static [(&'static str, &'static str)],
}

/// Every spelling VANTHEOR resolves. A command appears here only when the
/// terminal can actually carry it out.
pub static TABLE: &[Entry] = &[
    // Directory listing.
    Entry { name: "ls", dialect: Dialect::Posix, canonical: "ls", flags: &[("-l", "-l")] },
    Entry { name: "dir", dialect: Dialect::Cmd, canonical: "ls", flags: &[("/w", "-l")] },
    Entry { name: "Get-ChildItem", dialect: Dialect::PowerShell, canonical: "ls", flags: &[] },
    Entry { name: "gci", dialect: Dialect::PowerShell, canonical: "ls", flags: &[] },
    Entry { name: "列", dialect: Dialect::Native, canonical: "ls", flags: &[] },
    Entry { name: ":lie", dialect: Dialect::Native, canonical: "ls", flags: &[("-l", "-l")] },
    // File contents.
    Entry { name: "cat", dialect: Dialect::Posix, canonical: "cat", flags: &[] },
    Entry { name: "type", dialect: Dialect::Cmd, canonical: "cat", flags: &[] },
    Entry { name: "Get-Content", dialect: Dialect::PowerShell, canonical: "cat", flags: &[] },
    Entry { name: "gc", dialect: Dialect::PowerShell, canonical: "cat", flags: &[] },
    Entry { name: "读", dialect: Dialect::Native, canonical: "cat", flags: &[] },
    Entry { name: ":du", dialect: Dialect::Native, canonical: "cat", flags: &[] },
    // Working directory.
    Entry { name: "pwd", dialect: Dialect::Posix, canonical: "pwd", flags: &[] },
    Entry { name: "Get-Location", dialect: Dialect::PowerShell, canonical: "pwd", flags: &[] },
    Entry { name: "址", dialect: Dialect::Native, canonical: "pwd", flags: &[] },
    Entry { name: ":zhi", dialect: Dialect::Native, canonical: "pwd", flags: &[] },
    // Screen.
    Entry { name: "clear", dialect: Dialect::Posix, canonical: "clear", flags: &[] },
    Entry { name: "cls", dialect: Dialect::Cmd, canonical: "clear", flags: &[] },
    Entry { name: "Clear-Host", dialect: Dialect::PowerShell, canonical: "clear", flags: &[] },
    Entry { name: "清", dialect: Dialect::Native, canonical: "clear", flags: &[] },
    Entry { name: ":qing", dialect: Dialect::Native, canonical: "clear", flags: &[] },
    // Processes.
    Entry { name: "ps", dialect: Dialect::Posix, canonical: "ps", flags: &[] },
    Entry { name: "tasklist", dialect: Dialect::Cmd, canonical: "ps", flags: &[] },
    Entry { name: "Get-Process", dialect: Dialect::PowerShell, canonical: "ps", flags: &[] },
    Entry { name: "程", dialect: Dialect::Native, canonical: "ps", flags: &[] },
    Entry { name: ":cheng", dialect: Dialect::Native, canonical: "ps", flags: &[] },
    // System identity.
    Entry { name: "uname", dialect: Dialect::Posix, canonical: "uname", flags: &[] },
    Entry { name: "ver", dialect: Dialect::Cmd, canonical: "uname", flags: &[] },
    Entry { name: "sw_vers", dialect: Dialect::Mac, canonical: "uname", flags: &[] },
    Entry { name: "名", dialect: Dialect::Native, canonical: "uname", flags: &[] },
    Entry { name: ":ming", dialect: Dialect::Native, canonical: "uname", flags: &[] },
    // Time and memory.
    Entry { name: "uptime", dialect: Dialect::Posix, canonical: "uptime", flags: &[] },
    Entry { name: "时", dialect: Dialect::Native, canonical: "uptime", flags: &[] },
    Entry { name: ":shi", dialect: Dialect::Native, canonical: "uptime", flags: &[] },
    Entry { name: "free", dialect: Dialect::Posix, canonical: "free", flags: &[] },
    Entry { name: "闲", dialect: Dialect::Native, canonical: "free", flags: &[] },
    Entry { name: ":xian", dialect: Dialect::Native, canonical: "free", flags: &[] },
    // Starting a program.
    Entry { name: "open", dialect: Dialect::Mac, canonical: "run", flags: &[] },
    Entry { name: "start", dialect: Dialect::Cmd, canonical: "run", flags: &[] },
    Entry { name: "跑", dialect: Dialect::Native, canonical: "run", flags: &[] },
    Entry { name: ":pao", dialect: Dialect::Native, canonical: "run", flags: &[] },
    // Help.
    Entry { name: "help", dialect: Dialect::Posix, canonical: "help", flags: &[] },
    Entry { name: "man", dialect: Dialect::Posix, canonical: "help", flags: &[] },
    Entry { name: "?", dialect: Dialect::Cmd, canonical: "help", flags: &[] },
    Entry { name: "帮", dialect: Dialect::Native, canonical: "help", flags: &[] },
    Entry { name: ":bang", dialect: Dialect::Native, canonical: "help", flags: &[] },
    // Output.
    Entry { name: "echo", dialect: Dialect::Posix, canonical: "echo", flags: &[] },
    Entry { name: "Write-Output", dialect: Dialect::PowerShell, canonical: "echo", flags: &[] },
    // Native writers and maintenance.
    Entry { name: "save", dialect: Dialect::Native, canonical: "save", flags: &[] },
    Entry { name: "存", dialect: Dialect::Native, canonical: "save", flags: &[] },
    Entry { name: ":cun", dialect: Dialect::Native, canonical: "save", flags: &[] },
    Entry { name: "install", dialect: Dialect::Native, canonical: "install", flags: &[] },
    Entry { name: "装", dialect: Dialect::Native, canonical: "install", flags: &[] },
    Entry { name: ":zhuang", dialect: Dialect::Native, canonical: "install", flags: &[] },
    Entry { name: "audit", dialect: Dialect::Native, canonical: "audit", flags: &[] },
    Entry { name: "诊", dialect: Dialect::Native, canonical: "audit", flags: &[] },
    Entry { name: ":zhen", dialect: Dialect::Native, canonical: "audit", flags: &[] },
    // Power transitions.
    Entry { name: "reboot", dialect: Dialect::Posix, canonical: "reboot", flags: &[] },
    Entry { name: "Restart-Computer", dialect: Dialect::PowerShell, canonical: "reboot", flags: &[] },
    Entry { name: "重", dialect: Dialect::Native, canonical: "reboot", flags: &[] },
    Entry { name: ":chong", dialect: Dialect::Native, canonical: "reboot", flags: &[] },
    Entry { name: "suspend", dialect: Dialect::Posix, canonical: "suspend", flags: &[] },
    Entry { name: "眠", dialect: Dialect::Native, canonical: "suspend", flags: &[] },
    Entry { name: ":mian", dialect: Dialect::Native, canonical: "suspend", flags: &[] },
    // Colour scheme.
    Entry { name: "theme", dialect: Dialect::Native, canonical: "theme", flags: &[] },
    Entry { name: "主题", dialect: Dialect::Native, canonical: "theme", flags: &[] },
    Entry { name: ":ti", dialect: Dialect::Native, canonical: "theme", flags: &[] },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Problem {
    /// Nothing was typed, so the terminal keeps its prompt behaviour.
    Empty,
    /// No dialect knows this word.
    Unknown,
    /// A switch was used that the command does not implement.
    UnsupportedFlag,
    /// The arguments do not fit the canonical command line.
    TooLong,
}

/// A resolved command: the canonical text plus the dialect that produced it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Invocation {
    pub canonical: &'static str,
    pub dialect: Dialect,
    /// Spelling the user typed, so callers can report the substitution.
    pub name: &'static str,
    pub flags: [&'static str; MAX_FLAGS],
    pub flag_count: usize,
    text: [u8; TEXT_BYTES],
    text_len: usize,
}

impl Invocation {
    /// Canonical command line handed to the terminal dispatcher.
    pub fn text(&self) -> &str {
        core::str::from_utf8(&self.text[..self.text_len]).unwrap_or("?")
    }

    fn push_word(&mut self, word: &str) -> Result<(), Problem> {
        let separator = if self.text_len == 0 { 0 } else { 1 };
        let needed = self.text_len + separator + word.len();
        if needed > TEXT_BYTES {
            return Err(Problem::TooLong);
        }
        if separator == 1 {
            self.text[self.text_len] = b' ';
            self.text_len += 1;
        }
        self.text[self.text_len..needed].copy_from_slice(word.as_bytes());
        self.text_len = needed;
        Ok(())
    }
}

/// CMD switches are a slash plus one letter; anything longer is a path.
fn is_switch(word: &str, dialect: Dialect) -> bool {
    if word.starts_with('-') {
        return true;
    }
    dialect == Dialect::Cmd && word.starts_with('/') && word.len() <= 3
}

fn lookup(name: &str) -> Option<&'static Entry> {
    if let Some(entry) = TABLE.iter().find(|entry| entry.name == name) {
        return Some(entry);
    }
    // CMD and PowerShell are case-insensitive; POSIX and native spellings are not.
    TABLE.iter().find(|entry| {
        matches!(entry.dialect, Dialect::Cmd | Dialect::PowerShell)
            && entry.name.eq_ignore_ascii_case(name)
    })
}

/// Resolves one typed line into the canonical command the terminal runs.
pub fn resolve(input: &str) -> Result<Invocation, Problem> {
    let mut words = input.split_ascii_whitespace();
    let Some(name) = words.next() else {
        return Err(Problem::Empty);
    };
    let entry = lookup(name).ok_or(Problem::Unknown)?;
    let mut invocation = Invocation {
        canonical: entry.canonical,
        dialect: entry.dialect,
        name: entry.name,
        flags: [""; MAX_FLAGS],
        flag_count: 0,
        text: [0; TEXT_BYTES],
        text_len: 0,
    };
    invocation.push_word(entry.canonical)?;
    for word in words {
        if is_switch(word, entry.dialect) {
            let Some((_, canonical)) = entry
                .flags
                .iter()
                .find(|(spelling, _)| spelling.eq_ignore_ascii_case(word))
            else {
                return Err(Problem::UnsupportedFlag);
            };
            if invocation.flag_count == MAX_FLAGS {
                return Err(Problem::TooLong);
            }
            invocation.flags[invocation.flag_count] = canonical;
            invocation.flag_count += 1;
            invocation.push_word(canonical)?;
        } else {
            invocation.push_word(word)?;
        }
    }
    Ok(invocation)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(input: &str) -> &'static str {
        // Tests only use inputs short enough for the canonical buffer; leaking
        // keeps the assertions readable and lives for the whole test process.
        Box::leak(resolve(input).unwrap().text().to_string().into_boxed_str())
    }

    #[test]
    fn posix_and_native_spellings_reach_the_same_command() {
        assert_eq!(text("ls"), "ls");
        assert_eq!(text(":lie"), "ls");
        assert_eq!(text("列"), "ls");
        assert_eq!(text("cat /etc/motd"), "cat /etc/motd");
        assert_eq!(text(":du /etc/motd"), "cat /etc/motd");
    }

    #[test]
    fn cmd_spellings_are_case_insensitive() {
        assert_eq!(text("dir"), "ls");
        assert_eq!(text("DIR"), "ls");
        assert_eq!(text("Type /etc/motd"), "cat /etc/motd");
        assert_eq!(text("ver"), "uname");
        assert_eq!(text("cls"), "clear");
        assert_eq!(text("tasklist"), "ps");
        assert_eq!(text("start notes"), "run notes");
    }

    #[test]
    fn powershell_and_mac_spellings_resolve() {
        assert_eq!(text("Get-ChildItem"), "ls");
        assert_eq!(text("get-content /etc/motd"), "cat /etc/motd");
        assert_eq!(text("Write-Output hi"), "echo hi");
        assert_eq!(text("sw_vers"), "uname");
        assert_eq!(text("open notes"), "run notes");
    }

    #[test]
    fn switches_translate_and_unknown_ones_are_rejected() {
        assert_eq!(text("ls -l"), "ls -l");
        assert_eq!(text("dir /w"), "ls -l");
        assert_eq!(resolve("dir /q"), Err(Problem::UnsupportedFlag));
        assert_eq!(resolve("ls -a"), Err(Problem::UnsupportedFlag));
    }

    #[test]
    fn cmd_paths_are_operands_not_switches() {
        assert_eq!(text("type /etc/motd"), "cat /etc/motd");
        assert_eq!(resolve("type /et"), Err(Problem::UnsupportedFlag));
    }

    #[test]
    fn arguments_keep_their_order_and_text() {
        assert_eq!(text("install repair"), "install repair");
        assert_eq!(text("save note hello world"), "save note hello world");
        assert_eq!(text("echo   spaced   words"), "echo spaced words");
    }

    #[test]
    fn empty_unknown_and_oversized_inputs_report_the_reason() {
        assert_eq!(resolve(""), Err(Problem::Empty));
        assert_eq!(resolve("   "), Err(Problem::Empty));
        assert_eq!(resolve("nonsense"), Err(Problem::Unknown));
        assert_eq!(resolve(&format!("echo {}", "x".repeat(64))), Err(Problem::TooLong));
    }

    #[test]
    fn native_theme_spellings_reach_the_theme_command() {
        assert_eq!(text("theme"), "theme");
        assert_eq!(text("主题"), "theme");
        assert_eq!(text(":ti"), "theme");
    }

    #[test]
    fn the_table_has_no_duplicate_spellings() {
        for (index, entry) in TABLE.iter().enumerate() {
            for other in &TABLE[index + 1..] {
                assert!(
                    !entry.name.eq_ignore_ascii_case(other.name),
                    "duplicate spelling {}",
                    entry.name
                );
            }
        }
    }
}
