//! Native VANTHEOR application model driven entirely by kernel events.
//!
//! Each application owns fixed-size state and talks to the real VFS and
//! scheduler services. The compositor only reads snapshots of this state, so
//! there is no web view or emulated desktop shell anywhere in the pipeline.

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

use alloc::format;
use alloc::string::String;
use vantheor_editor as editor;
use vantheor_integrity::{hex_eq, sha256};
use vantheor_shellcmd::{Problem, resolve};
use vantheor_vfs::{Entry, MAX_NAME, MAX_PATH};

use crate::audit;
use crate::fs;
use crate::hw::power;
use crate::input::{self, Event};
use crate::memory;
use crate::sched;
use crate::proc;
use crate::sync::IrqLock;
use crate::yaoyan;
use crate::wm::{self, Kind};
use vantheor_ime::{Action, Composer, Key};
use vantheor_serial::SerialPort;

pub const TERMINAL_LINES: usize = 10;
pub const LINE_CAPACITY: usize = 64;
pub const MAX_ENTRIES: usize = 8;
/// Source rows the editor window shows at once.
pub const EDITOR_ROWS: usize = 8;
/// Program output rows the editor keeps under the status bar.
pub const EDITOR_OUTPUT_ROWS: usize = 2;
/// Sample the editor loads when it is opened from the dock.
pub const EDITOR_SAMPLE: &str = "/apps/演示.爻文";
/// Suffix that routes a file from the file browser into the editor.
pub const YAOYAN_SUFFIX: &str = ".爻文";
/// Number of previously executed commands the terminal can recall.
pub const HISTORY_CAPACITY: usize = 8;
pub const ACCENTS: [u32; 4] = [0x2f81f7, 0x7ee787, 0xbc8cff, 0xf0a35e];

const EMPTY_ENTRY: Entry = Entry {
    name: [0; MAX_NAME],
    name_len: 0,
    is_dir: false,
    len: 0,
};

const COMMANDS: [&str; 10] = [
    "help",
    "pwd",
    "ls",
    "cat /etc/motd",
    "echo hello vantheor",
    "free",
    "uptime",
    "ps",
    "audit",
    "uname",
];

const INSTALL_PAYLOAD: &[u8] = include_bytes!(env!("VANTHEOR_PACKAGE_NAP"));

const INSTALL_PATH: &[u8] = b"/apps/hello.nap";

/// The embedded native package, exposed so the boot-time release check covers
/// the same bytes the installer writes.
pub(crate) fn package_payload() -> &'static [u8] {
    INSTALL_PAYLOAD
}

#[derive(Clone, Copy)]
pub struct Line {
    bytes: [u8; LINE_CAPACITY],
    len: usize,
}

impl Line {
    pub const fn new() -> Self {
        Self {
            bytes: [0; LINE_CAPACITY],
            len: 0,
        }
    }

    pub fn set(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let len = bytes.len().min(LINE_CAPACITY);
        self.bytes[..len].copy_from_slice(&bytes[..len]);
        self.len = len;
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    /// Inserts one byte at `index`, keeping the tail. Returns false when the
    /// line is full so callers can leave the cursor in place.
    fn insert_at(&mut self, index: usize, byte: u8) -> bool {
        if self.len == LINE_CAPACITY {
            return false;
        }
        let index = index.min(self.len);
        self.bytes.copy_within(index..self.len, index + 1);
        self.bytes[index] = byte;
        self.len += 1;
        true
    }

    /// Removes the byte at `index`, shifting the tail left.
    fn remove_at(&mut self, index: usize) -> bool {
        if index >= self.len {
            return false;
        }
        self.bytes.copy_within(index + 1..self.len, index);
        self.len -= 1;
        true
    }
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let bytes = text.as_bytes();
        let room = LINE_CAPACITY - self.len;
        let len = bytes.len().min(room);
        self.bytes[self.len..self.len + len].copy_from_slice(&bytes[..len]);
        self.len += len;
        Ok(())
    }
}

struct Terminal {
    lines: [Line; TERMINAL_LINES],
    count: usize,
    input: Line,
    /// Byte offset into `input` where the next character is inserted.
    input_cursor: usize,
    commands: usize,
    history: [Line; HISTORY_CAPACITY],
    history_count: usize,
    /// `history_count` means "editing a fresh line"; smaller values point at a
    /// recalled command, matching the arrow-key behaviour of a real shell.
    history_cursor: usize,
    recalls: usize,
    clears: usize,
    cursor_moves: usize,
    deletes: usize,
    /// Most recent response, kept so the boot session can prove the edited
    /// command really executed with the bytes the user assembled.
    last_reply: Line,
    /// Active Yaoyan editor/REPL, or `None` while the shell prompt is live.
    yaoyan: Option<yaoyan::Session>,
    /// Number of Yaoyan programs executed from the terminal session.
    yaoyan_runs: usize,
    /// Last line a Yaoyan program printed, used by the boot self-check.
    yaoyan_last: Line,
    /// Most recent executed command, so the live session can report it.
    last_command: Line,
    /// Path the editor should open, queued by `edit <path>` so the terminal can
    /// hand it over without locking the application state it already holds.
    edit_request: Option<Line>,
}

impl Terminal {
    const fn new() -> Self {
        Self {
            lines: [Line::new(); TERMINAL_LINES],
            count: 0,
            input: Line::new(),
            input_cursor: 0,
            commands: 0,
            history: [Line::new(); HISTORY_CAPACITY],
            history_count: 0,
            history_cursor: 0,
            recalls: 0,
            clears: 0,
            cursor_moves: 0,
            deletes: 0,
            last_reply: Line::new(),
            yaoyan: None,
            yaoyan_runs: 0,
            yaoyan_last: Line::new(),
            last_command: Line::new(),
            edit_request: None,
        }
    }

    fn push(&mut self, text: &str) {
        if self.count == TERMINAL_LINES {
            for index in 1..TERMINAL_LINES {
                self.lines[index - 1] = self.lines[index];
            }
            self.count -= 1;
        }
        self.lines[self.count].set(text);
        self.count += 1;
    }

    /// Stores a non-empty command, dropping an immediate duplicate so pressing
    /// Up then Enter does not fill the ring with copies of itself.
    fn remember(&mut self, command: &str) {
        if command.is_empty() {
            return;
        }
        if self.history_count > 0 && self.history[self.history_count - 1].as_str() == command {
            self.history_cursor = self.history_count;
            return;
        }
        let mut line = Line::new();
        line.set(command);
        if self.history_count == HISTORY_CAPACITY {
            for index in 1..HISTORY_CAPACITY {
                self.history[index - 1] = self.history[index];
            }
            self.history[HISTORY_CAPACITY - 1] = line;
        } else {
            self.history[self.history_count] = line;
            self.history_count += 1;
        }
        self.history_cursor = self.history_count;
    }

    fn history_up(&mut self) {
        if self.history_cursor == 0 {
            return;
        }
        self.history_cursor -= 1;
        self.input = self.history[self.history_cursor];
        self.input_cursor = self.input.len;
        self.recalls += 1;
    }

    fn history_down(&mut self) {
        if self.history_cursor >= self.history_count {
            return;
        }
        self.history_cursor += 1;
        if self.history_cursor == self.history_count {
            self.input.clear();
        } else {
            self.input = self.history[self.history_cursor];
        }
        self.input_cursor = self.input.len;
        self.recalls += 1;
    }

    /// Esc abandons the current line and returns the recall cursor to the draft.
    fn escape(&mut self) {
        self.input.clear();
        self.input_cursor = 0;
        self.history_cursor = self.history_count;
        self.clears += 1;
    }

    fn move_cursor(&mut self, delta: i32) {
        let next = (self.input_cursor as i32 + delta).clamp(0, self.input.len as i32);
        self.input_cursor = next as usize;
        self.cursor_moves += 1;
    }

    fn home(&mut self) {
        self.input_cursor = 0;
        self.cursor_moves += 1;
    }

    fn end(&mut self) {
        self.input_cursor = self.input.len;
        self.cursor_moves += 1;
    }

    fn delete(&mut self) {
        if self.input.remove_at(self.input_cursor) {
            self.deletes += 1;
        }
    }

    fn feed(&mut self, byte: u8) {
        match byte {
            b'\n' => self.execute(),
            0x08 => {
                if self.input_cursor > 0 && self.input.remove_at(self.input_cursor - 1) {
                    self.input_cursor -= 1;
                    self.deletes += 1;
                }
                self.history_cursor = self.history_count;
            }
            _ => {
                if self.input.insert_at(self.input_cursor, byte) {
                    self.input_cursor += 1;
                }
                self.history_cursor = self.history_count;
            }
        }
    }

    fn execute(&mut self) {
        // Copy the input line so the borrow ends before mutating `self`.
        let input = self.input;
        let command = input.as_str();
        self.last_command.set(command);

        // When a Yaoyan session is active every line belongs to it, not the shell.
        if let Some(mut session) = self.yaoyan.take() {
            let mut echo = Line::new();
            let _ = write!(echo, "yaoyan> {command}");
            self.push(echo.as_str());
            let reply = session.submit(command);
            if reply.ran {
                self.yaoyan_runs += 1;
            }
            if let Some(output) = reply.last.as_deref() {
                self.yaoyan_last.set(output);
            }
            for line in &reply.lines {
                self.push(line.as_str());
            }
            if !reply.leave {
                self.yaoyan = Some(session);
            }
            self.remember(command);
            self.input.clear();
            self.input_cursor = 0;
            self.history_cursor = self.history_count;
            self.commands += 1;
            return;
        }

        let mut echo = Line::new();
        let _ = write!(echo, "$ {command}");
        self.push(echo.as_str());

        // Pipelines and redirection bypass the single-command table: the line is
        // split into stages, each stage is canonicalised, and the output is
        // either displayed or written to a file.
        if command.contains('|') || command.contains('>') {
            self.run_pipeline(command);
            return;
        }

        // Every dialect resolves to one canonical command word, so the
        // dispatcher below stays a single table-free match. A substitution is
        // written to the serial port so an operator can audit what actually ran.
        let mut canonical = Line::new();
        let mut problem = None;
        match resolve(command) {
            Ok(invocation) => {
                canonical.set(invocation.text());
                if invocation.name != invocation.canonical {
                    let _guard = crate::sync::SERIAL_LOCK.lock();
                    let mut serial = unsafe { vantheor_serial::SerialPort::com1() };
                    let _ = writeln!(
                        serial,
                        "VANTHEOR cli: {} {}->{}",
                        invocation.dialect.name(),
                        invocation.name,
                        invocation.canonical
                    );
                }
            }
            Err(Problem::Empty | Problem::Unknown) => canonical.set(command),
            Err(Problem::UnsupportedFlag) => problem = Some("FLAG NOT IMPLEMENTED"),
            Err(Problem::TooLong) => problem = Some("COMMAND TOO LONG"),
        }
        let command = canonical.as_str();

        let mut response = Line::new();
        if let Some(text) = problem {
            response.set(text);
        } else {
            match command {
            "" => {}
            "yaoyan" => {
                self.yaoyan = Some(yaoyan::Session::new());
                response.set("Yaoyan REPL :HELP :RUN :SAVE :QUIT");
            }
            _ if command.starts_with("yaoyan edit ") => {
                let path = &command[9..];
                match yaoyan::Session::open(path) {
                    Ok(session) => {
                        self.yaoyan = Some(session);
                        response.set("Yaoyan EDITOR LOADED");
                    }
                    Err(_) => response.set("Yaoyan EDITOR FAILED"),
                }
            }
            "help" => response.set("HELP :LIE :DU :CUN :ZHUANG :ZHEN :SHI :MING"),
            _ if command.starts_with("edit ") => {
                let mut request = Line::new();
                request.set(&command[5..]);
                self.edit_request = Some(request);
                response.set("OPENING EDITOR");
            }
            "pwd" => response.set("/"),
            "ls" => list_root(false, &mut response),
            "ls -l" => list_root(true, &mut response),
            "clear" => {
                for line in &mut self.lines {
                    line.clear();
                }
                self.count = 0;
            }
            "cat /etc/motd" => read_file(b"/etc/motd", &mut response),
            _ if command.starts_with("save ") => save_command(&command[5..], &mut response),
            _ if command.starts_with("cat ") => cat_command(&command[4..], &mut response),
            _ if command.starts_with("cp ") => copy_command(&command[3..], &mut response, false),
            _ if command.starts_with("mv ") => copy_command(&command[3..], &mut response, true),
            _ if command.starts_with("rm ") => remove_command(&command[3..], &mut response),
            "clock" => match crate::hw::rtc::now_hms() {
                Some((hour, minute, second)) => {
                    let _ = write!(
                        response,
                        "CLOCK UTC={hour:02}:{minute:02}:{second:02} SOURCE=CMOS"
                    );
                }
                None => response.set("CLOCK SOURCE=NONE"),
            },
            "battery" => {
                // Presence comes from the DSDT scan; without an AML interpreter
                // the charge level stays unknown instead of being invented.
                let present = crate::hw::power::battery_present();
                let _ = write!(
                    response,
                    "BATTERY {} SOURCE={} PERCENT=UNKNOWN",
                    if present { "PRESENT" } else { "ABSENT" },
                    crate::hw::power::source_name()
                );
            }
            "uname" => response.set("VANTHEOR 0.8 X86_64"),
            "lock" => {
                // Lock immediately; the response is written before the overlay
                // is drawn, so the shell reports what happened.
                response.set("LOCKED");
                crate::login::lock("command");
            }
            _ if command == "login" || command.starts_with("login ") => {
                // `login timeout N` sets the idle limit in seconds, `login` alone
                // reports it. A zero limit disables the automatic lock.
                let rest = command.strip_prefix("login").unwrap_or("").trim();
                if let Some(value) = rest.strip_prefix("timeout ") {
                    match value.trim().parse::<u64>() {
                        Ok(seconds) => {
                            crate::login::set_timeout(seconds);
                            let _ = write!(response, "LOGIN TIMEOUT {seconds}");
                        }
                        Err(_) => response.set("LOGIN BAD TIMEOUT"),
                    }
                } else {
                    let _ = write!(
                        response,
                        "LOGIN TIMEOUT {} USER {}",
                        crate::login::timeout_seconds(),
                        crate::login::user()
                    );
                }
            }
            "theme" => {
                // The compositor reads the palette on every frame, so the next
                // repaint after this command already shows the other scheme.
                let light = crate::gfx::toggle_theme();
                crate::settings::persist("theme");
                response.set(if light { "THEME LIGHT" } else { "THEME DARK" });
            }
            "accent" => {
                // The accent cycle is the same one the Settings window uses; the
                // choice is written back so the next boot starts with it.
                let colour = crate::apps::cycle_accent();
                crate::settings::persist("accent");
                let _ = write!(response, "ACCENT {colour:#08X}");
            }
            "free" => {
                let (_, capacity, free_bytes) = memory::heap::stats();
                let _ = write!(
                    response,
                    "HEAP USED={} FREE={free_bytes} FRAMES={}",
                    capacity - free_bytes,
                    memory::free_frame_count()
                );
            }
            "uptime" => {
                let _ = write!(
                    response,
                    "TICKS={} SWITCHES={}",
                    sched::timer_ticks(),
                    sched::switches()
                );
            }
            "ps" => proc::summary(&mut response),
            _ if command.starts_with("run ") => run_command(&command[4..], &mut response),
            "nice" => {
                // Queue the same program twice, the low weight first: the start
                // lines must still name the high-weight copy first, which is what
                // makes process priority observable from outside the kernel.
                let low = proc::spawn_with_nice(
                    "nice-low",
                    include_bytes!(env!("NATIVE_ECHO_ELF")),
                    0,
                );
                let high = proc::spawn_with_nice(
                    "nice-high",
                    include_bytes!(env!("NATIVE_ECHO_ELF")),
                    3,
                );
                match (low, high) {
                    (Ok(low), Ok(high)) => {
                        let _ = write!(response, "NICE LOW={low} HIGH={high}");
                    }
                    _ => response.set("NICE FAILED"),
                }
            }
            "toolchain" => {
                // The C demo is compiled at build time by the in-repo toolchain
                // and runs through the normal scheduler, so its output is the
                // end-to-end evidence for the compiler, assembler and linker.
                let mut serial = unsafe { SerialPort::com1() };
                match crate::toolchain::queue(&mut serial) {
                    Ok(pid) => {
                        let _ = write!(response, "TOOLCHAIN QUEUED PID={pid}");
                    }
                    Err(error) => {
                        let _ = write!(response, "TOOLCHAIN FAILED {error}");
                    }
                }
            }
            "install" => install_command(false, &mut response),
            "install repair" => install_command(true, &mut response),
            "storage" => crate::storage::summary(&mut response),
            "spill" => spill_command(&mut response),
            "rescan" => {
                // Ports are re-read on demand: a hotplugged SATA drive shows up
                // here, is re-identified and is read once before it is reported.
                let mut serial = unsafe { SerialPort::com1() };
                match crate::hw::ahci::rescan(&mut serial) {
                    Ok(report) => {
                        let _ = write!(
                            response,
                            "RESCAN PORTS={} ATTACHED={} CHANGES={}",
                            report.ports, report.attached, report.changes
                        );
                    }
                    Err(error) => {
                        let _ = write!(response, "RESCAN FAILED {error}");
                    }
                }
            }
            _ if command == "bookmark" || command.starts_with("bookmark ") => {
                let argument = command
                    .strip_prefix("bookmark ")
                    .unwrap_or("list")
                    .trim();
                if argument == "list" {
                    let count = crate::browser::bookmarks_count();
                    {
                        let _guard = crate::sync::SERIAL_LOCK.lock();
                        let mut serial = unsafe { SerialPort::com1() };
                        for index in 0..count {
                            if let Some(url) = crate::browser::bookmark_at(index) {
                                let _ = writeln!(
                                    serial,
                                    "VANTHEOR bookmark: index={} url={}",
                                    index + 1,
                                    url.as_str()
                                );
                            }
                        }
                    }
                    let _ = write!(response, "BOOKMARKS {count}");
                } else if let Some(url) = argument.strip_prefix("add ") {
                    match crate::browser::bookmark_add(url) {
                        Ok(count) => {
                            {
                                let _guard = crate::sync::SERIAL_LOCK.lock();
                                let mut serial = unsafe { SerialPort::com1() };
                                let _ = writeln!(
                                    serial,
                                    "VANTHEOR bookmark: saved count={count} url={}",
                                    url.trim()
                                );
                            }
                            let _ = write!(response, "BOOKMARK ADDED {count}");
                        }
                        Err(error) => {
                            let _ = write!(response, "BOOKMARK FAILED {error}");
                        }
                    }
                } else if let Some(index) = argument.strip_prefix("remove ") {
                    match index.trim().parse::<usize>() {
                        Ok(index) => match crate::browser::bookmark_remove(index) {
                            Ok(count) => {
                                let _ = write!(response, "BOOKMARK REMOVED {count}");
                            }
                            Err(error) => {
                                let _ = write!(response, "BOOKMARK FAILED {error}");
                            }
                        },
                        Err(_) => response.set("BOOKMARK BAD INDEX"),
                    }
                } else {
                    response.set("BOOKMARK USAGE add URL | remove N | list");
                }
            }
            _ if command == "browse" || command.starts_with("browse ") => {
                let argument = command.strip_prefix("browse ").unwrap_or("about:home").trim();
                match argument {
                    "up" | "down" => {
                        let offset = crate::browser::page_scroll(if argument == "down" { 1 } else { -1 });
                        let _ = write!(response, "BROWSE SCROLL={offset}");
                    }
                    "back" | "forward" => {
                        let moved = if argument == "back" {
                            crate::browser::back()
                        } else {
                            crate::browser::forward()
                        };
                        match moved {
                            Some(info) => report_browser(&mut response, info),
                            None => response.set("BROWSE NO HISTORY"),
                        }
                    }
                    _ if argument.starts_with("click ") => {
                        // The same hit test and navigation the pointer uses, with
                        // page-space coordinates. A host test can take the link
                        // rectangle from the boot log and click its centre.
                        let mut parts = argument["click ".len()..].split_whitespace();
                        let point = parts
                            .next()
                            .and_then(|x| x.parse::<i32>().ok())
                            .zip(parts.next().and_then(|y| y.parse::<i32>().ok()));
                        match point {
                            Some((x, y)) => {
                                // A click on a field also takes the keyboard, so
                                // the caller can type into the field it just
                                // focused; a click on a link leaves the focus
                                // where the shell left it.
                                if let Some(index) = crate::browser::focus_at(x, y) {
                                    let _ = crate::wm::open(crate::wm::Kind::Browser);
                                    let _ = write!(response, "BROWSE CLICK INPUT={index}");
                                } else {
                                    match crate::browser::click(x, y) {
                                        Some(info) => {
                                            {
                                                let _guard = crate::sync::SERIAL_LOCK.lock();
                                                let mut serial = unsafe { SerialPort::com1() };
                                                let _ = writeln!(
                                                    serial,
                                                    "VANTHEOR browser: click page={} nodes={} \
                                                     lines={} links={}",
                                                    info.url.as_str(), info.nodes, info.lines, info.links
                                                );
                                                let _ = write!(
                                                    response,
                                                    "BROWSE CLICK PAGE={} NODES={} LINES={} LINKS={}",
                                                    info.url.as_str(), info.nodes, info.lines, info.links
                                                );
                                            }
                                            // A click through the page renames the
                                            // window just like a command does. This
                                            // takes the serial lock itself, so it
                                            // stays outside the block above: the
                                            // lock is not re-entrant.
                                            sync_browser_title();
                                        }
                                        None => response.set("BROWSE CLICK NONE"),
                                    }
                                }
                            }
                            None => response.set("BROWSE CLICK NEEDS TWO COORDINATES"),
                        }
                    }
                    _ => match crate::wm::open(crate::wm::Kind::Browser) {
                        Ok(id) => {
                            // Lay the page out at the width the window will draw
                            // at, so the reported link rectangles are the ones a
                            // click is actually tested against.
                            if let Some(window) = crate::wm::window(id) {
                                crate::browser::set_width(window.width - 30);
                            }
                            match crate::browser::open_url(argument) {
                                Ok(info) => report_browser(&mut response, info),
                                Err(error) => {
                                    let _ = write!(response, "BROWSE FAILED {error}");
                                }
                            }
                        }
                        Err(error) => {
                            let _ = write!(response, "BROWSE FAILED {error}");
                        }
                    },
                }
            }
            _ if command == "update" || command.starts_with("update ") => {
                let url = command.strip_prefix("update ").unwrap_or("").trim();
                if url.is_empty() {
                    response.set("USAGE UPDATE URL");
                } else {
                    match crate::ota::network_update(url) {
                        Ok(report) => {
                            let _ = write!(
                                response,
                                "UPDATE OK GENERATION={} FILES={} BYTES={}",
                                report.generation, report.files, report.bytes
                            );
                        }
                        Err(error) => {
                            let _ = write!(response, "UPDATE FAILED {error}");
                        }
                    }
                }
            }
            "hw dump" => {
                if let Err(error) = crate::hw::inventory::dump(&mut response) {
                    let _ = write!(response, "HW DUMP FAILED {error}");
                }
            }
            "tpm" => match crate::tpm::status() {
                Some(status) => {
                    let _ = write!(
                        response,
                        "TPM PCR=8 EXTENDED={} SEALED={} QUOTE={} SECUREBOOT={} DIGEST=",
                        status.extended,
                        status.sealed as u8,
                        status.quote_ok as u8,
                        status.secureboot as u8
                    );
                    for byte in &status.digest {
                        let _ = write!(response, "{byte:02x}");
                    }
                }
                None => response.set("TPM UNAVAILABLE"),
            },
            "audit save" => {
                // The signed snapshot and its rotation copy land on the data
                // volume; the next boot verifies them before recording events.
                let mut serial = unsafe { SerialPort::com1() };
                let saved = crate::persist::audit_persist(&mut serial, "command");
                response.set(if saved { "AUDIT SAVED" } else { "AUDIT SKIPPED" });
            }
            "audit" => {
                let _ = write!(
                    response,
                    "EVENTS={} FAILURES={} OVERWRITES={}",
                    audit::events(),
                    audit::failures(),
                    audit::overwrites()
                );
            }
            "reboot" => {
                response.set("REBOOT ACPI");
                // SAFETY: The PM1 blocks and reset register are owned by this CPU.
                let mut serial = unsafe { SerialPort::com1() };
                // The session is the last code that runs, so the ledger is saved
                // here instead of waiting for an explicit `audit save`; the next
                // boot is what verifies the file.
                crate::persist::audit_persist(&mut serial, "reboot");
                power::reboot(&mut serial);
            }
            "shutdown" => {
                response.set("SHUTDOWN S5");
                // SAFETY: The PM1 control block is owned by this CPU.
                let mut serial = unsafe { SerialPort::com1() };
                // Same reason as `reboot`: a graceful power-off is a session exit,
                // so the audit ring is signed and written before the S5 write.
                crate::persist::audit_persist(&mut serial, "shutdown");
                power::power_off(&mut serial);
            }
            "suspend" => {
                response.set("SUSPEND S3");
                // The terminal runs under the application lock, and an S3 wake
                // returns to code that needs that lock again, so the transition
                // is deferred to the session loop after the lock is released.
                SUSPEND.store(true, Ordering::SeqCst);
            }
            _ if command == "socket" || command.starts_with("socket ") => {
                // The socket table is driven entirely by these commands: they
                // open descriptors, complete real handshakes and move bytes, so
                // the host test can script a connection from the terminal.
                crate::socket::command(
                    command.strip_prefix("socket").unwrap_or("").trim(),
                    &mut response,
                );
            }
            _ if command.starts_with("echo ") => response.set(&command[5..]),
            _ => response.set("UNKNOWN COMMAND"),
            }
        }
        self.last_reply = response;
        if response.len > 0 {
            self.push(response.as_str());
        }
        self.remember(input.as_str());
        self.input.clear();
        self.input_cursor = 0;
        self.history_cursor = self.history_count;
        self.commands += 1;
    }

    /// Runs a line with `|` or `>` through the pipeline module and appends its
    /// result to the transcript. The serial line is what a host test asserts.
    fn run_pipeline(&mut self, command: &str) {
        let mut response = Line::new();
        match crate::pipeline::run(command) {
            Ok(result) => {
                {
                    let _guard = crate::sync::SERIAL_LOCK.lock();
                    let mut serial = unsafe { SerialPort::com1() };
                    let target = result.redirect.as_deref().unwrap_or("-");
                    let _ = writeln!(
                        serial,
                        "VANTHEOR shell: pipeline stages={} bytes={} redirect={} append={} \
                         status=ok",
                        result.stages, result.bytes, target, result.append as usize
                    );
                }
                for line in result.output.lines() {
                    self.push(line);
                }
                match result.redirect {
                    Some(path) => {
                        let _ = write!(
                            response,
                            "REDIRECT {path} BYTES={} DISK={}",
                            result.bytes,
                            if result.changed { "YES" } else { "NO" }
                        );
                    }
                    None => {
                        let text = result.output.trim_end();
                        if text.is_empty() {
                            response.set("PIPELINE NO OUTPUT");
                        } else {
                            response.set(text);
                        }
                    }
                }
            }
            Err(error) => response.set(error),
        }
        self.last_reply = response;
        if response.len > 0 {
            self.push(response.as_str());
        }
        self.remember(command);
        self.input.clear();
        self.input_cursor = 0;
        self.history_cursor = self.history_count;
        self.commands += 1;
    }
}

/// Installs the shipped signed payload onto the data volume and reports the
/// verified count plus the manifest digest the installer stamped on the disk.
fn install_command(repair: bool, line: &mut Line) {
    match crate::install::run(repair) {
        Ok(report) => {
            let _ = write!(
                line,
                "INSTALL {}/{} SHA={:.16}",
                report.verified,
                report.files,
                report.digest_text()
            );
        }
        Err(_) => line.set("INSTALL FAILED"),
    }
}

/// `spill` writes one system-attributed artifact, so the region policy either
/// charges it to the system region or borrows a data-region slot for it.
fn spill_command(line: &mut Line) {
    match crate::storage::spill() {
        Ok(spill) => {
            let pool = if spill.borrowed > 0 { "DATA" } else { "SYS" };
            let _ = write!(
                line,
                "SPILL SLOT={} POOL={pool} BORROW={}",
                spill.slot, spill.borrowed
            );
        }
        Err(error) => line.set(error),
    }
}

fn list_root(long: bool, line: &mut Line) {    let mut entries = [EMPTY_ENTRY; MAX_ENTRIES];
    let count = fs::with(|filesystem| filesystem.list(b"/", &mut entries)).unwrap_or(0);
    for entry in &entries[..count] {
        let name = core::str::from_utf8(&entry.name[..entry.name_len]).unwrap_or("?");
        if entry.is_dir {
            let _ = write!(line, "{name}/ ");
        } else if long {
            let _ = write!(line, "{name}:{} ", entry.len);
        } else {
            let _ = write!(line, "{name} ");
        }
    }
}

fn read_file(path: &[u8], line: &mut Line) {
    fs::with(|filesystem| {
        let bytes = filesystem.read(path).unwrap_or(b"?");
        match core::str::from_utf8(bytes) {
            Ok(text) => line.set(text),
            Err(_) => line.set("BINARY FILE"),
        }
    });
}

/// `run name` starts a native program installed on the data volume.
fn run_command(argument: &str, line: &mut Line) {
    if argument.is_empty() {
        line.set("USAGE RUN NAME");
        return;
    }
    match proc::spawn_from_volume(argument) {
        Ok(pid) => {
            let _ = write!(line, "STARTED PID={pid} NAME={argument}");
        }
        Err(error) => line.set(error),
    }
}

/// `save name text` writes `/home/name` and mirrors it to the data volume.
fn save_command(rest: &str, line: &mut Line) {
    let Some((name, text)) = rest.split_once(' ') else {
        line.set("USAGE SAVE NAME TEXT");
        return;
    };
    if name.is_empty() || name.len() > 16 {
        line.set("USAGE SAVE NAME TEXT");
        return;
    }
    let mut buffer = [0u8; 32];
    buffer[..6].copy_from_slice(b"/home/");
    buffer[6..6 + name.len()].copy_from_slice(name.as_bytes());
    let Ok(path) = core::str::from_utf8(&buffer[..6 + name.len()]) else {
        line.set("USAGE SAVE NAME TEXT");
        return;
    };
    match fs::write_persistent(path, text.as_bytes()) {
        Ok(true) => {
            let _ = write!(line, "SAVED {path} BYTES={} DISK=YES", text.len());
        }
        Ok(false) => {
            let _ = write!(line, "SAVED {path} BYTES={} DISK=NO", text.len());
        }
        Err(error) => line.set(error),
    }
}

/// `cat path` prints a file; a bare name is looked up under `/home`.
fn cat_command(argument: &str, line: &mut Line) {
    let mut buffer = [0u8; 40];
    let path: &str = if argument.starts_with('/') {
        argument
    } else {
        if argument.len() + 6 > buffer.len() {
            line.set("USAGE CAT PATH");
            return;
        }
        buffer[..6].copy_from_slice(b"/home/");
        buffer[6..6 + argument.len()].copy_from_slice(argument.as_bytes());
        core::str::from_utf8(&buffer[..6 + argument.len()]).unwrap_or("/")
    };
    let mut content = [0u8; 64];
    match fs::read_path(path, &mut content) {
        Ok(size) => match core::str::from_utf8(&content[..size]) {
            Ok(text) => line.set(text),
            Err(_) => line.set("BINARY FILE"),
        },
        Err(error) => line.set(error),
    }
}

/// Bare names live under `/home`, matching the `cat`/`save` convention.
fn home_path(argument: &str) -> String {
    let argument = argument.trim();
    if argument.starts_with('/') {
        String::from(argument)
    } else {
        format!("/home/{argument}")
    }
}

/// `cp src dst` and `mv src dst`: the bytes travel through the VFS, and `mv`
/// removes the source only after the destination was written.
fn copy_command(rest: &str, line: &mut Line, mov: bool) {
    let mut parts = rest.split_whitespace();
    let (Some(source), Some(target), None) = (parts.next(), parts.next(), parts.next()) else {
        line.set(if mov { "USAGE MV SRC DST" } else { "USAGE CP SRC DST" });
        return;
    };
    let source = home_path(source);
    let target = home_path(target);
    let data = fs::with(|filesystem| {
        filesystem
            .read(source.as_bytes())
            .ok()
            .map(|bytes| bytes.to_vec())
    });
    let Some(data) = data else {
        line.set("COPY SOURCE MISSING");
        return;
    };
    match fs::write_persistent(&target, &data) {
        Ok(disk) => {
            if mov {
                let _ = fs::remove_persistent(&source);
            }
            {
                let _guard = crate::sync::SERIAL_LOCK.lock();
                let mut serial = unsafe { SerialPort::com1() };
                let _ = writeln!(
                    serial,
                    "VANTHEOR files: {} from={} to={} bytes={}",
                    if mov { "move" } else { "copy" },
                    source,
                    target,
                    data.len()
                );
            }
            let _ = write!(
                line,
                "{} {} {} BYTES={} DISK={}",
                if mov { "MOVED" } else { "COPIED" },
                source,
                target,
                data.len(),
                if disk { "YES" } else { "NO" }
            );
        }
        Err(error) => line.set(error),
    }
}

/// `rm path` deletes the file from the working tree and the data volume.
fn remove_command(argument: &str, line: &mut Line) {
    if argument.trim().is_empty() {
        line.set("USAGE RM PATH");
        return;
    }
    let path = home_path(argument);
    match fs::remove_persistent(&path) {
        Ok(disk) => {
            {
                let _guard = crate::sync::SERIAL_LOCK.lock();
                let mut serial = unsafe { SerialPort::com1() };
                let _ = writeln!(
                    serial,
                    "VANTHEOR files: delete path={} disk={}",
                    path,
                    disk as usize
                );
            }
            let _ = write!(line, "REMOVED {path} DISK={}", if disk { "YES" } else { "NO" });
        }
        Err(error) => line.set(error),
    }
}

struct FilesApp {
    entries: [Entry; MAX_ENTRIES],
    count: usize,
    selected: usize,
    preview: Line,
    opened: bool,
}

impl FilesApp {
    const fn new() -> Self {
        Self {
            entries: [EMPTY_ENTRY; MAX_ENTRIES],
            count: 0,
            selected: 0,
            preview: Line::new(),
            opened: false,
        }
    }

    fn refresh(&mut self) {
        self.count = fs::with(|filesystem| filesystem.list(b"/", &mut self.entries)).unwrap_or(0);
        if self.selected >= self.count {
            self.selected = self.count.saturating_sub(1);
        }
    }

    fn index_of(&self, name: &[u8]) -> Option<usize> {
        self.entries[..self.count]
            .iter()
            .position(|entry| &entry.name[..entry.name_len] == name)
    }

    fn select(&mut self, index: usize) {
        if index < self.count {
            self.selected = index;
        }
    }

    /// Path of the selected file, used to route Yaoyan sources to the editor.
    fn selected_path(&self) -> Option<String> {
        let entry = self.entries[..self.count].get(self.selected)?;
        if entry.is_dir {
            return None;
        }
        let name = core::str::from_utf8(&entry.name[..entry.name_len]).ok()?;
        Some(format!("/{name}"))
    }

    fn move_selection(&mut self, delta: i32) {
        if self.count == 0 {
            return;
        }
        let next = self.selected as i32 + delta;
        self.selected = next.clamp(0, self.count as i32 - 1) as usize;
    }

    fn open(&mut self) -> bool {
        let Some(entry) = self.entries.get(self.selected).copied() else {
            return false;
        };
        if entry.is_dir {
            return false;
        }
        let mut path = [0u8; MAX_PATH];
        path[0] = b'/';
        path[1..1 + entry.name_len].copy_from_slice(&entry.name[..entry.name_len]);
        let path = &path[..1 + entry.name_len];
        let opened = fs::with(|filesystem| {
            let bytes = filesystem.read(path).ok()?;
            match core::str::from_utf8(bytes) {
                Ok(text) => {
                    self.preview.set(text);
                    Some(true)
                }
                Err(_) => {
                    self.preview.set("BINARY FILE");
                    Some(true)
                }
            }
        });
        self.opened = opened.unwrap_or(false);
        self.opened
    }

    /// Duplicates the selected file into `/home/<name>.copy`, so the original
    /// stays untouched and the copy is visible from the shell. Returns the
    /// number of bytes copied.
    fn copy_selected(&mut self) -> Option<usize> {
        let path = self.selected_path()?;
        let name = path.trim_start_matches('/');
        if name.is_empty() || name.contains('/') || name.len() > 16 {
            return None;
        }
        let target = format!("/home/{name}.copy");
        let data = fs::with(|filesystem| {
            filesystem
                .read(path.as_bytes())
                .ok()
                .map(|bytes| bytes.to_vec())
        })?;
        fs::write_persistent(&target, &data).ok()?;
        {
            let _guard = crate::sync::SERIAL_LOCK.lock();
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR files: copy from={} to={} bytes={}",
                path,
                target,
                data.len()
            );
        }
        Some(data.len())
    }

    /// Deletes the selected file from the working tree and the data volume.
    fn delete_selected(&mut self) -> bool {
        let Some(path) = self.selected_path() else {
            return false;
        };
        let Ok(disk) = fs::remove_persistent(&path) else {
            return false;
        };
        {
            let _guard = crate::sync::SERIAL_LOCK.lock();
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR files: delete path={} disk={}",
                path,
                disk as usize
            );
        }
        self.refresh();
        true
    }
}

struct MonitorApp {
    lines: [Line; 5],
    count: usize,
}

impl MonitorApp {
    const fn new() -> Self {
        Self {
            lines: [Line::new(); 5],
            count: 0,
        }
    }

    fn refresh(&mut self, windows: usize) {
        self.lines[0].set("VANTHEOR MONITOR 0.8");
        for line in &mut self.lines[1..] {
            line.clear();
        }
        let _ = write!(self.lines[1], "THREADS {}", sched::threads());
        let _ = write!(self.lines[2], "TICKS {}", sched::timer_ticks());
        let _ = write!(self.lines[3], "SCHED SWITCHES {}", sched::switches());
        let _ = write!(
            self.lines[4],
            "WINDOWS {} FREE FRAMES {}",
            windows,
            memory::free_frame_count()
        );
        self.count = 5;
    }
}

struct SettingsApp {
    index: usize,
}

impl SettingsApp {
    const fn new() -> Self {
        Self { index: 0 }
    }

    fn accent(&self) -> u32 {
        ACCENTS[self.index % ACCENTS.len()]
    }

    fn cycle(&mut self) -> u32 {
        self.index = (self.index + 1) % ACCENTS.len();
        self.accent()
    }
}

struct InstallerApp {
    status: Line,
    installed: usize,
}

impl InstallerApp {
    const fn new() -> Self {
        Self {
            status: Line::new(),
            installed: 0,
        }
    }

    fn install(&mut self) -> Result<usize, &'static str> {
        let digest = sha256(INSTALL_PAYLOAD);
        if !hex_eq(&digest, env!("VANTHEOR_PACKAGE_SHA256").as_bytes()) {
            self.status.set("PACKAGE DIGEST INVALID");
            return Err("installer: package digest mismatch");
        }
        let result = fs::with(|filesystem| {
            if !filesystem.exists(b"/apps") {
                filesystem
                    .create_dir(b"/apps")
                    .map_err(|_| "installer: cannot create /apps")?;
            }
            if !filesystem.exists(INSTALL_PATH) {
                filesystem
                    .create_file(INSTALL_PATH)
                    .map_err(|_| "installer: cannot create /apps/hello.nap")?;
            }
            filesystem
                .write(INSTALL_PATH, INSTALL_PAYLOAD)
                .map_err(|_| "installer: cannot write /apps/hello.nap")?;
            let readback = filesystem
                .read(INSTALL_PATH)
                .map_err(|_| "installer: cannot read /apps/hello.nap")?;
            if readback != INSTALL_PAYLOAD {
                return Err("installer: readback mismatch");
            }
            if sha256(readback) != digest {
                return Err("installer: readback digest mismatch");
            }
            Ok(readback.len())
        })?;
        self.installed = result;
        let _ = write!(self.status, "INSTALLED {} BYTES", result);
        crate::release::record_install(&digest, result);
        Ok(result)
    }
}

/// Native Yaoyan editor.
///
/// The buffer, caret, undo ring and highlighting live in `vantheor-editor`; this
/// type owns the file it edits and connects it to the VFS, the compiler and the
/// VM. Colour spans are computed while drawing through [`editor::spans`], so the
/// editor cannot disagree with the compiler about what a keyword is.
struct EditorApp {
    buffer: editor::Buffer,
    path: Line,
    status: Line,
    output: [Line; EDITOR_OUTPUT_ROWS],
    output_count: usize,
    opened: bool,
    runs: usize,
    checks: usize,
    errors: usize,
    saves: usize,
    saved_bytes: usize,
    readback_ok: bool,
    diagnostic_line: usize,
}

impl EditorApp {
    fn new() -> Self {
        Self {
            buffer: editor::Buffer::new(),
            path: Line::new(),
            status: Line::new(),
            output: [Line::new(); EDITOR_OUTPUT_ROWS],
            output_count: 0,
            opened: false,
            runs: 0,
            checks: 0,
            errors: 0,
            saves: 0,
            saved_bytes: 0,
            readback_ok: false,
            diagnostic_line: 0,
        }
    }

    /// Loads `path` into the buffer. A missing file leaves the buffer untouched
    /// so a mistyped path cannot silently blank the program being edited.
    fn open_path(&mut self, path: &str) -> bool {
        let full = if path.starts_with('/') {
            String::from(path)
        } else {
            format!("/{path}")
        };
        let source = fs::with(|filesystem| {
            filesystem
                .read(full.as_bytes())
                .ok()
                .and_then(|bytes| core::str::from_utf8(bytes).ok())
                .map(String::from)
        });
        match source {
            Some(text) => {
                self.buffer = editor::Buffer::from_text(&text);
                self.path.set(&full);
                self.status.set("已载入");
                self.opened = true;
                self.output_count = 0;
                self.diagnostic_line = 0;
                self.buffer.set_diagnostic(None);
                self.buffer.scroll_into_view(EDITOR_ROWS);
                true
            }
            None => {
                self.status.set("无法读取文件");
                false
            }
        }
    }

    /// Dock entry point: load the shipped sample the first time only, so a
    /// reopened window keeps whatever the user was editing.
    fn open_default(&mut self) {
        if !self.opened {
            self.open_path(EDITOR_SAMPLE);
        }
    }

    /// Compiles the buffer, marking the failing line and moving the caret to it.
    fn check(&mut self) {
        self.checks += 1;
        let source = self.buffer.text();
        match yaoyan::check_source(&source) {
            Ok(()) => {
                self.buffer.set_diagnostic(None);
                self.diagnostic_line = 0;
                self.status.set("检查通过");
            }
            Err(error) => {
                self.errors += 1;
                self.diagnostic_line = error.line;
                if error.line > 0 {
                    self.buffer.jump_to_line(error.line - 1);
                }
                let line = error.line;
                self.buffer.set_diagnostic(Some(editor::Diagnostic::new(
                    error.line,
                    error.column,
                    error.message,
                )));
                self.status.set("");
                let _ = write!(self.status, "编译错误 第 {line} 行");
                self.buffer.scroll_into_view(EDITOR_ROWS);
            }
        }
    }

    /// Compiles and runs the whole buffer; output goes to the pane below the
    /// status bar, which is the same VM the shell and the boot check use.
    fn run(&mut self) {
        self.runs += 1;
        self.output_count = 0;
        let source = self.buffer.text();
        match yaoyan::run_source(&source) {
            Ok(file) => {
                self.buffer.set_diagnostic(None);
                self.diagnostic_line = 0;
                for line in &file.lines {
                    if self.output_count == EDITOR_OUTPUT_ROWS {
                        break;
                    }
                    self.output[self.output_count].set(line);
                    self.output_count += 1;
                }
                let (steps, status) = (file.outcome.steps, file.outcome.status);
                self.status.set("");
                let _ = write!(self.status, "运行完成 步数={steps} 状态={status}");
            }
            Err(message) => match yaoyan::check_source(&source) {
                Err(error) => {
                    self.errors += 1;
                    self.diagnostic_line = error.line;
                    if error.line > 0 {
                        self.buffer.jump_to_line(error.line - 1);
                    }
                    let line = error.line;
                    self.buffer.set_diagnostic(Some(editor::Diagnostic::new(
                        error.line,
                        error.column,
                        error.message,
                    )));
                    self.status.set("");
                    let _ = write!(self.status, "编译错误 第 {line} 行");
                }
                Ok(()) => {
                    self.output[self.output_count].set(&message);
                    self.output_count += 1;
                    self.status.set("运行错误");
                }
            },
        }
        self.buffer.scroll_into_view(EDITOR_ROWS);
    }

    /// Writes the buffer back through the VFS and reads it back to prove the
    /// bytes that landed are the bytes on screen.
    fn save(&mut self) {
        if !self.opened {
            self.status.set("没有文件路径");
            return;
        }
        let text = self.buffer.text();
        let path = String::from(self.path.as_str());
        match fs::write_persistent(&path, text.as_bytes()) {
            Ok(disk) => {
                self.saves += 1;
                self.saved_bytes = text.len();
                self.readback_ok = fs::with(|filesystem| {
                    filesystem
                        .read(path.as_bytes())
                        .map(|bytes| bytes == text.as_bytes())
                        .unwrap_or(false)
                });
                self.buffer.mark_saved();
                let bytes = text.len();
                self.status.set("");
                let _ = write!(self.status, "已保存 {bytes} 字节");
                if !disk {
                    let _ = write!(self.status, " 仅内存");
                }
            }
            Err(error) => self.status.set(error),
        }
    }

    fn undo(&mut self) {
        if self.buffer.undo() {
            self.status.set("已撤销");
        } else {
            self.status.set("无可撤销");
        }
        self.buffer.scroll_into_view(EDITOR_ROWS);
    }

    fn redo(&mut self) {
        if self.buffer.redo() {
            self.status.set("已重做");
        } else {
            self.status.set("无可重做");
        }
        self.buffer.scroll_into_view(EDITOR_ROWS);
    }

    fn type_byte(&mut self, byte: u8) {
        self.buffer.insert_char(char::from(byte));
        self.buffer.scroll_into_view(EDITOR_ROWS);
    }
}

/// Snapshot the compositor reads; the borrow keeps repainting allocation free.
pub struct EditorView<'a> {
    pub buffer: &'a editor::Buffer,
    pub path: &'a str,
    pub status: &'a str,
    pub output: &'a [Line],
    pub output_count: usize,
    pub diagnostic_line: usize,
}

/// Runs `operation` with a view of the editor while the application state is
/// locked, so no buffer contents are copied for a repaint.
pub fn editor_with<R>(operation: impl FnOnce(EditorView<'_>) -> R) -> Option<R> {
    let state = STATE.lock();
    let app = state.editor.as_ref()?;
    Some(operation(EditorView {
        buffer: &app.buffer,
        path: app.path.as_str(),
        status: app.status.as_str(),
        output: &app.output,
        output_count: app.output_count,
        diagnostic_line: app.diagnostic_line,
    }))
}

struct State {
    terminal: Terminal,
    files: FilesApp,
    monitor: MonitorApp,
    settings: SettingsApp,
    installer: InstallerApp,
    /// Created by `init` because the buffer owns heap documents.
    editor: Option<EditorApp>,
    /// Moves observed since the current title-bar press. A completed gesture
    /// only replaces `drag_steps`/`drag_from`/`drag_to` when it actually moved,
    /// so later click-to-focus presses cannot erase the measured drag.
    drag_moves: usize,
    drag_steps: usize,
    drag_origin: (i32, i32),
    drag_from: (i32, i32),
    drag_to: (i32, i32),
    /// Edge-resize and scrollbar gestures, measured the same way as a move.
    resize_moves: usize,
    resize_steps: usize,
    resize_from: (i32, i32),
    resize_to: (i32, i32),
    scroll_drags: usize,
    /// Traffic light actions and dock revivals, so boot can prove each path.
    maximizes: usize,
    minimizes: usize,
    closes: usize,
    restores: usize,
    /// Pinyin composition for the terminal window. Ctrl+Space toggles it.
    ime: Composer,
    ime_active: bool,
    ime_commits: usize,
    ime_toggles: usize,
}

impl State {
    const fn new() -> Self {
        Self {
            terminal: Terminal::new(),
            files: FilesApp::new(),
            monitor: MonitorApp::new(),
            settings: SettingsApp::new(),
            installer: InstallerApp::new(),
            editor: None,
            drag_moves: 0,
            drag_steps: 0,
            drag_origin: (0, 0),
            drag_from: (0, 0),
            drag_to: (0, 0),
            resize_moves: 0,
            resize_steps: 0,
            resize_from: (0, 0),
            resize_to: (0, 0),
            scroll_drags: 0,
            maximizes: 0,
            minimizes: 0,
            closes: 0,
            restores: 0,
            ime: Composer::new(),
            ime_active: false,
            ime_commits: 0,
            ime_toggles: 0,
        }
    }

    fn cycle_accent(&mut self) -> u32 {
        let colour = self.settings.cycle();
        ACCENT_INDEX.store(self.settings.index, Ordering::Relaxed);
        colour
    }

    /// Opens whatever `edit <path>` queued once the terminal command returns.
    /// The request exists because a terminal command runs while this state is
    /// already locked, so the terminal cannot open a window itself.
    fn fulfil_edit_request(&mut self) {
        let Some(request) = self.terminal.edit_request.take() else {
            return;
        };
        let loaded = match self.editor.as_mut() {
            Some(app) => app.open_path(request.as_str()),
            None => false,
        };
        if loaded {
            let _ = wm::open(Kind::Editor);
        }
    }
}

static STATE: IrqLock<State> = IrqLock::new(State::new());
/// Set by the terminal when it submits `suspend`, consumed by the session loop.
static SUSPEND: AtomicBool = AtomicBool::new(false);

/// Resets the application state and prepares the terminal and file views.
pub fn init() {
    let windows = wm::count();
    let mut state = STATE.lock();
    state.terminal.lines = [Line::new(); TERMINAL_LINES];
    state.terminal.count = 0;
    state.terminal.input.clear();
    state.terminal.input_cursor = 0;
    state.terminal.commands = 0;
    state.terminal.history = [Line::new(); HISTORY_CAPACITY];
    state.terminal.history_count = 0;
    state.terminal.history_cursor = 0;
    state.terminal.recalls = 0;
    state.terminal.clears = 0;
    state.terminal.cursor_moves = 0;
    state.terminal.deletes = 0;
    state.terminal.last_reply = Line::new();
    state.terminal.yaoyan = None;
    state.terminal.yaoyan_runs = 0;
    state.terminal.yaoyan_last = Line::new();
    state.terminal.push("VANTHEOR SHELL 0.8");
    state.terminal.push("TYPE HELP FOR COMMANDS");
    state.files.refresh();
    state.monitor.refresh(windows);
    state.installer.status.set("READY");
    state.installer.installed = 0;
    state.editor = Some(EditorApp::new());
    state.drag_moves = 0;
    state.drag_steps = 0;
    state.drag_origin = (0, 0);
    state.drag_from = (0, 0);
    state.drag_to = (0, 0);
    state.maximizes = 0;
    state.minimizes = 0;
    state.closes = 0;
    state.restores = 0;
    state.ime.reset();
    state.ime_active = false;
    state.ime_commits = 0;
    state.ime_toggles = 0;
}

/// Zero-based accent slot, mirrored outside the state lock so a settings write
/// can read it from a path that already holds the lock.
static ACCENT_INDEX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// True while the boot self-test is driving windows and keys. Settings changes
/// made during the probe are applied to the screen but never written to disk.
static SESSION_TEST: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn selftest_active() -> bool {
    SESSION_TEST.load(Ordering::Relaxed)
}

pub fn accent() -> u32 {
    ACCENTS[ACCENT_INDEX.load(Ordering::Relaxed) % ACCENTS.len()]
}

/// Zero-based accent slot, written to the settings file.
pub fn accent_index() -> usize {
    ACCENT_INDEX.load(Ordering::Relaxed)
}

/// Restores an accent slot read back from the settings file.
pub fn set_accent_index(index: usize) {
    let mut state = STATE.lock();
    state.settings.index = index % ACCENTS.len();
    ACCENT_INDEX.store(state.settings.index, Ordering::Relaxed);
}

/// Cycles the accent from a path that already holds the state lock, so it
/// updates only the atomic the compositor reads.
pub fn cycle_accent() -> u32 {
    let index = (ACCENT_INDEX.load(Ordering::Relaxed) + 1) % ACCENTS.len();
    ACCENT_INDEX.store(index, Ordering::Relaxed);
    ACCENTS[index]
}

pub fn terminal_snapshot() -> ([Line; TERMINAL_LINES], usize, Line, usize) {
    let state = STATE.lock();
    (
        state.terminal.lines,
        state.terminal.count,
        state.terminal.input,
        state.terminal.input_cursor,
    )
}

/// What the input method wants the terminal window to show, copied out under
/// the state lock so the compositor can draw it without holding the lock.
pub struct ImeView {
    pub active: bool,
    pub composition: Line,
    pub candidates: [char; vantheor_ime::CANDIDATES],
    pub count: usize,
    pub page: usize,
    pub pages: usize,
    pub commits: usize,
}

pub fn ime_snapshot() -> ImeView {
    let state = STATE.lock();
    let mut composition = Line::new();
    composition.set(state.ime.composition());
    let mut candidates = ['\0'; vantheor_ime::CANDIDATES];
    let current = state.ime.candidates(&crate::gfx::pinyin::ENTRIES);
    let count = current.len().min(vantheor_ime::CANDIDATES);
    for (slot, codepoint) in candidates.iter_mut().zip(current.iter()) {
        *slot = char::from_u32(*codepoint).unwrap_or('\u{fffd}');
    }
    ImeView {
        active: state.ime_active,
        composition,
        candidates,
        count,
        page: state.ime.page(),
        pages: state.ime.pages(&crate::gfx::pinyin::ENTRIES),
        commits: state.ime_commits,
    }
}

/// Maps a scan code into the input method's key vocabulary.
fn ime_key(scancode: u8, shift: bool) -> Option<Key> {
    match scancode {
        0x0e => Some(Key::Backspace),
        0x39 => Some(Key::Space),
        0x1c => Some(Key::Enter),
        0x01 => Some(Key::Escape),
        0x02..=0x0a => Some(Key::Digit(scancode - 0x01)),
        _ => {
            let byte = input::char_for(scancode, shift)?;
            if byte.is_ascii_lowercase() {
                Some(Key::Letter(byte))
            } else {
                None
            }
        }
    }
}

/// Writes one input-method line to the serial port, so boot can prove that the
/// composition, the candidate page and the commit really happened.
fn ime_log(state: &State) {
    let mut serial = unsafe { SerialPort::com1() };
    if !state.ime_active {
        let _ = writeln!(
            serial,
            "VANTHEOR ime: active=0 toggles={} commits={}",
            state.ime_toggles, state.ime_commits
        );
        return;
    }
    let composition = state.ime.composition();
    let candidates = state.ime.candidates(&crate::gfx::pinyin::ENTRIES);
    let first = candidates
        .first()
        .copied()
        .and_then(char::from_u32)
        .unwrap_or('-');
    let _ = writeln!(
        serial,
        "VANTHEOR ime: active=1 text=\"{composition}\" candidates={} page={}/{} first={first} toggles={} commits={}",
        candidates.len(),
        state.ime.page() + 1,
        state.ime.pages(&crate::gfx::pinyin::ENTRIES),
        state.ime_toggles,
        state.ime_commits
    );
}

/// What one drained input batch changed on screen.
///
/// The compositor writes straight into the scanout buffer without vertical
/// sync, so repainting the whole desktop for a mouse report tears the image.
/// Classifying the batch here is what lets the session loop compose a full
/// frame only when the scene really changed.
#[derive(Clone, Copy, Default)]
pub struct Batch {
    /// Events drained in this batch.
    pub events: usize,
    /// Desktop content changed: a full frame is required.
    pub scene: bool,
    /// Only the pointer sprite moved, so the damage rectangles are enough.
    pub pointer: bool,
}

/// What a single event changed.
enum Change {
    /// Nothing visible: the lock screen ignores pointer and button reports.
    None,
    /// The pointer sprite moved; the window manager recorded any geometry it
    /// changed as damage.
    Pointer,
    /// Desktop content changed.
    Scene,
}

/// Drains every queued input event into the application state.
///
/// Interrupt handlers only enqueue events; this is the thread-context half of
/// the input path and runs once per session iteration.
pub fn pump() -> Result<Batch, &'static str> {
    let mut batch = Batch::default();
    while let Some(event) = input::pop() {
        match handle_event(event)? {
            Change::Scene => batch.scene = true,
            Change::Pointer => batch.pointer = true,
            Change::None => {}
        }
        batch.events += 1;
    }
    if batch.scene {
        // Commands can create files, so the Files window is refreshed once per
        // scene change here instead of inside the terminal (which already holds
        // the state lock while it executes a command). Pointer-only batches skip
        // the listing, which would otherwise walk the VFS per mouse report.
        STATE.lock().files.refresh();
    }
    Ok(batch)
}

/// Executed command count plus the most recent command line.
pub fn terminal_progress() -> (usize, Line) {
    let state = STATE.lock();
    (state.terminal.commands, state.terminal.last_command)
}

/// Most recent terminal response line, for live session logging.
pub fn terminal_reply() -> Line {
    STATE.lock().terminal.last_reply
}

/// Returns true once, after the terminal asked for an S3 transition.
pub fn take_suspend() -> bool {
    SUSPEND.swap(false, Ordering::SeqCst)
}

pub struct FilesView {
    pub entries: [Entry; MAX_ENTRIES],
    pub count: usize,
    pub selected: usize,
    pub preview: Line,
    pub opened: bool,
}

pub fn files_snapshot() -> FilesView {
    let state = STATE.lock();
    FilesView {
        entries: state.files.entries,
        count: state.files.count,
        selected: state.files.selected,
        preview: state.files.preview,
        opened: state.files.opened,
    }
}

pub fn monitor_snapshot() -> ([Line; 5], usize) {
    let state = STATE.lock();
    (state.monitor.lines, state.monitor.count)
}

pub struct SettingsView {
    pub lines: [Line; 5],
    pub count: usize,
    pub index: usize,
}

pub fn settings_snapshot() -> SettingsView {
    let mut lines = [Line::new(); 5];
    // The accent is read from the atomic so a change made from the terminal is
    // visible here immediately, even though this snapshot holds the state lock.
    let index = accent_index();
    lines[0].set("APPEARANCE");
    let _ = write!(lines[1], "ACCENT {} OF {}", index + 1, ACCENTS.len());
    lines[2].set("ENTER ACCENT  T THEME");
    let _ = write!(lines[3], "ACTIVE {:#08X}", accent());
    let _ = write!(lines[4], "THEME {}", crate::gfx::theme_name());
    SettingsView {
        lines,
        count: 5,
        index,
    }
}

pub struct InstallerView {
    pub status: Line,
    pub installed: usize,
}

pub fn installer_snapshot() -> InstallerView {
    let state = STATE.lock();
    InstallerView {
        status: state.installer.status,
        installed: state.installer.installed,
    }
}

/// Editor facts the boot session reports.
struct EditorStats {
    open: bool,
    lines: usize,
    runs: usize,
    checks: usize,
    errors: usize,
    diagnostic_line: usize,
    saves: usize,
    saved_bytes: usize,
    readback_ok: bool,
    output: Line,
}

impl EditorStats {
    fn empty() -> Self {
        Self {
            open: false,
            lines: 0,
            runs: 0,
            checks: 0,
            errors: 0,
            diagnostic_line: 0,
            saves: 0,
            saved_bytes: 0,
            readback_ok: false,
            output: Line::new(),
        }
    }

    fn read() -> Self {
        let state = STATE.lock();
        match state.editor.as_ref() {
            Some(app) => Self {
                open: app.opened,
                lines: app.buffer.line_count(),
                runs: app.runs,
                checks: app.checks,
                errors: app.errors,
                diagnostic_line: app.diagnostic_line,
                saves: app.saves,
                saved_bytes: app.saved_bytes,
                readback_ok: app.readback_ok,
                output: app.output[0],
            },
            None => Self::empty(),
        }
    }
}

/// Facts the boot log reports after the Yaoyan editor self-check: how many
/// characters of the shipped samples the checked-in glyph table can draw.
pub struct FontCoverage {
    pub glyphs: usize,
    pub missing: usize,
}

pub fn font_coverage() -> FontCoverage {
    let mut coverage = FontCoverage {
        glyphs: 0,
        missing: 0,
    };
    for path in [
        EDITOR_SAMPLE,
        "/apps/记录.爻文",
        "/apps/读入.爻文",
        "/apps/数学库.爻文",
        "/apps/记录输出.爻文",
    ] {
        fs::with(|filesystem| {
            let Ok(bytes) = filesystem.read(path.as_bytes()) else {
                return;
            };
            let Ok(text) = core::str::from_utf8(bytes) else {
                return;
            };
            for character in text.chars() {
                if character.is_ascii() || character.is_control() {
                    continue;
                }
                coverage.glyphs += 1;
                if !crate::gfx::supports(character) {
                    coverage.missing += 1;
                }
            }
        });
    }
    coverage
}

pub struct Session {
    pub windows: usize,
    pub commands: usize,
    pub files_opened: bool,
    pub installed: usize,
    pub accent: u32,
    pub focus_cycles: usize,
    pub reverse_cycles: usize,
    pub history_recalls: usize,
    pub esc_clears: usize,
    pub drag_moves: usize,
    pub drag_from: (i32, i32),
    pub drag_to: (i32, i32),
    pub resize_steps: usize,
    pub resize_from: (i32, i32),
    pub resize_to: (i32, i32),
    pub scroll_drags: usize,
    pub cursor_moves: usize,
    pub deletes: usize,
    pub last_reply: Line,
    pub maximize_cycles: usize,
    pub minimize_actions: usize,
    pub close_actions: usize,
    pub dock_restores: usize,
    pub controls_geometry_ok: bool,
    pub controls_hidden_ok: bool,
    pub controls_restored: usize,
    pub editor_open: bool,
    pub editor_lines: usize,
    pub editor_runs: usize,
    pub editor_checks: usize,
    pub editor_errors: usize,
    pub editor_diagnostic_line: usize,
    pub editor_saves: usize,
    pub editor_saved_bytes: usize,
    pub editor_readback_ok: bool,
    pub editor_output: Line,
    /// Bytes the file manager copied during the boot self-check.
    pub files_copy_bytes: usize,
    /// True when the file manager deleted the probe file.
    pub files_deleted: bool,
    /// True when the copy read back and the source path disappeared.
    pub files_copy_readback: bool,
    /// True when the Settings window's `T` key switched to the light scheme.
    pub theme_light: bool,
    /// True when the second `T` press restored the boot scheme.
    pub theme_dark: bool,
    /// True when the framebuffer showed the other palette and came back.
    pub theme_repaint: bool,
}

/// Replays a real input session: typed terminal commands, file selection and
/// dock clicks. Every step goes through the same queue the hardware will use.
pub fn session() -> Result<Session, &'static str> {
    // The boot self-test drives the same appearance controls a user would, so
    // it starts from the dark scheme and puts the persisted one back afterwards.
    // It also suppresses the settings write: probes must not overwrite the
    // choices the previous boot loaded.
    let saved_scheme = crate::gfx::theme_is_light();
    let saved_accent = accent_index();
    crate::gfx::set_theme(false);
    set_accent_index(saved_accent);
    // The desktop was drawn with the scheme loaded from disk, so repaint once in
    // the forced scheme before the self-test samples the probe pixel.
    crate::gfx::render()?;
    SESSION_TEST.store(true, Ordering::Relaxed);
    let terminal = wm::find(Kind::Terminal).ok_or("terminal window missing")?;
    // Click the middle of the title bar, clear of the traffic lights on the left.
    click(
        terminal.x + terminal.width / 2,
        terminal.y + wm::TITLE_HEIGHT / 2,
    )?;
    // Pointer dragging: grab the title bar and move in three small steps. The
    // window manager must follow the pointer and clamp to the usable area.
    drag_window(terminal.id, 24, 18)?;
    // Edge resizing: press the right edge and drag it inwards in three steps.
    // The frame must shrink by the same delta while the left edge stays put.
    resize_window(terminal.id, -40, -24)?;
    for command in COMMANDS {
        type_text(command)?;
        key(0x1c)?;
    }

    // Shell usability: recall the previous command with Up and run it again,
    // then walk the history cursor with Up/Down and abandon the line with Esc.
    key(0x48)?; // Up recalls "uname"
    key(0x1c)?; // Enter re-executes it
    key(0x48)?; // Up
    key(0x50)?; // Down returns to the empty draft
    key(0x48)?; // Up again
    key(0x01)?; // Esc clears the recalled line

    // Line editing: build "echo abc", walk the caret left three times, insert
    // an x before "abc" and Delete the a. The reply must be "xbc", proving the
    // edit happened mid-line rather than appending at the end.
    type_text("echo abc")?;
    key(0x4b)?; // Left
    key(0x4b)?; // Left
    key(0x4b)?; // Left
    type_text("x")?;
    key(0x53)?; // Delete
    key(0x1c)?; // Enter
    // Home/End: type "abc", jump home, prepend "echo ", jump to the end and
    // append "z", then run it. The reply must be "abcz".
    type_text("abc")?;
    key(0x47)?; // Home
    type_text("echo ")?;
    key(0x4f)?; // End
    type_text("z")?;
    key(0x1c)?; // Enter

    let files = wm::find(Kind::Files).ok_or("files window missing")?;
    click(files.x + files.width / 2, files.y + wm::TITLE_HEIGHT / 2)?;
    let index = {
        let state = STATE.lock();
        state
            .files
            .index_of(b"readme.txt")
            .ok_or("readme.txt missing from /")?
    };
    let row = files.y + wm::TITLE_HEIGHT + 1 + 36 + index as i32 * 26 + 6;
    click(files.x + 40, row)?;
    key(0x1c)?;

    // File manager copy and delete: a probe file is created at "/", selected by
    // name, duplicated into /home, then removed. The copy is read back so the
    // reported byte count is the number of bytes that actually landed.
    let _ = fs::write_persistent("/files-probe", b"copy me");
    let (files_copy_bytes, files_deleted) = {
        let mut state = STATE.lock();
        state.files.refresh();
        let probe = state.files.index_of(b"files-probe").unwrap_or(0);
        state.files.select(probe);
        let copied = state.files.copy_selected().unwrap_or(0);
        let deleted = state.files.delete_selected();
        (copied, deleted)
    };
    let mut copy_buffer = [0u8; 16];
    let files_copy_readback = fs::read_path("/home/files-probe.copy", &mut copy_buffer)
        .map(|size| &copy_buffer[..size] == b"copy me")
        .unwrap_or(false)
        && fs::with(|filesystem| !filesystem.exists(b"/files-probe"));
    // Remove the copy again so the self-check leaves the volume exactly as it
    // found it; the storage layout test counts data-region slots.
    let _ = fs::remove_persistent("/home/files-probe.copy");

    click_icon(2)?; // Monitor
    click_icon(3)?; // Settings
    key(0x1c)?; // Cycle the accent through the Settings window.
    // The Settings window is the second entry point to the theme: `T` must flip
    // the whole desktop and pressing it again must restore the boot scheme. A
    // dock pixel is sampled between the two presses, so this proves the frame
    // really changed rather than only the reported name.
    let (probe_x, probe_y) = {
        let dock = wm::dock_rects();
        (dock[0].x - 10, dock[0].y + 4)
    };
    let dark_before = crate::gfx::pixel(probe_x, probe_y);
    key(0x14)?;
    let theme_light = crate::gfx::theme_name() == "LIGHT";
    crate::gfx::render()?;
    let light_pixel = crate::gfx::pixel(probe_x, probe_y);
    key(0x14)?;
    let theme_dark = crate::gfx::theme_name() == "DARK";
    crate::gfx::render()?;
    let dark_after = crate::gfx::pixel(probe_x, probe_y);
    let theme_repaint = match (dark_before, light_pixel, dark_after) {
        (Some(before), Some(light), Some(after)) => light != before && after == before,
        _ => false,
    };
    click_icon(4)?; // Installer
    key(0x1c)?; // Install /apps/hello.nap.

    // Window controls: the macOS-style traffic lights must maximise and restore
    // the terminal, minimise the file browser and close settings. The screen
    // must truly hide those windows and the dock must revive them.
    // Raise the terminal through its dock icon first: later-opened windows
    // cover its title bar on smaller screens, and a real user would bring it
    // forward before reaching for its traffic lights.
    click_icon(0)?;
    let floating = wm::window(terminal.id).ok_or("terminal window missing")?;
    let (max_x, max_y) = wm::control_center(&floating, wm::Control::Maximize);
    click(max_x, max_y)?;
    let maximize_geometry_ok = match (wm::window(terminal.id), wm::work_area_geometry()) {
        (Some(window), Some(area)) => {
            wm::is_maximized(terminal.id)
                && window.x == area.x
                && window.y == area.y
                && window.width == area.width
                && window.height == area.height
        }
        _ => false,
    };
    let maximized = wm::window(terminal.id).ok_or("terminal window missing")?;
    let (max_x, max_y) = wm::control_center(&maximized, wm::Control::Maximize);
    click(max_x, max_y)?;
    let restore_geometry_ok = !wm::is_maximized(terminal.id)
        && wm::window(terminal.id)
            .map(|window| {
                window.x == floating.x
                    && window.y == floating.y
                    && window.width == floating.width
                    && window.height == floating.height
            })
            .unwrap_or(false);
    let controls_geometry_ok = maximize_geometry_ok && restore_geometry_ok;

    click(files.x + files.width / 2, files.y + wm::TITLE_HEIGHT / 2)?;
    let files_window = wm::window(files.id).ok_or("files window missing")?;
    let (min_x, min_y) = wm::control_center(&files_window, wm::Control::Minimize);
    click(min_x, min_y)?;
    let minimize_hidden = !wm::is_visible(files.id);
    click_icon(1)?; // Dock must bring the minimised Files window back.
    let minimize_restored = wm::is_visible(files.id);

    let settings = wm::find(Kind::Settings).ok_or("settings window missing")?;
    click(
        settings.x + settings.width / 2,
        settings.y + wm::TITLE_HEIGHT / 2,
    )?;
    let settings_window = wm::window(settings.id).ok_or("settings window missing")?;
    let (close_x, close_y) = wm::control_center(&settings_window, wm::Control::Close);
    click(close_x, close_y)?;
    let close_hidden = !wm::is_visible(settings.id);
    click_icon(3)?; // Dock must bring the closed Settings window back.
    let close_restored = wm::is_visible(settings.id);

    let controls_hidden_ok = minimize_hidden && close_hidden;
    let controls_restored = minimize_restored as usize + close_restored as usize;

    // Native Yaoyan editor: the dock click opens the shipped sample and focuses
    // the window, so the next keys land in the buffer. Run it, type a deliberate
    // syntax error, let the compiler mark the failing line, undo the edit and
    // save the buffer back through the VFS. Every step is a real key press.
    // This runs after the window-control checks because the editor window is
    // large enough to cover the terminal's traffic lights.
    click_icon(5)?;
    ctrl_key(0x13)?; // Ctrl+R runs the whole buffer.
    for _ in 0..EDITOR_ROWS + 2 {
        key(0x50)?; // Down to the last source line.
    }
    key(0x4f)?; // End
    key(0x1c)?; // Enter opens a new line.
    type_text("zz")?;
    ctrl_key(0x25)?; // Ctrl+K compiles and marks the failing line.
    ctrl_key(0x2c)?; // Ctrl+Z removes the second "z".
    ctrl_key(0x2c)?; // Ctrl+Z removes the first "z".
    ctrl_key(0x2c)?; // Ctrl+Z removes the inserted line.
    ctrl_key(0x1f)?; // Ctrl+S saves the buffer.
    let editor = EditorStats::read();

    // Keyboard-only navigation: pressing Tab must walk across every open
    // window, including the editor, so the desktop stays usable without a
    // pointer.
    let mut focused = [false; wm::MAX_WINDOWS];
    for _ in 0..wm::count() {
        key(0x0f)?; // Tab
        if let Some(id) = wm::focused_id() {
            if let Some(slot) = focused.get_mut(id as usize) {
                *slot = true;
            }
        }
    }
    let focus_cycles = focused.iter().filter(|seen| **seen).count();

    // Shift+Tab walks the same ring in reverse; both directions must reach
    // every window so keyboard navigation is symmetric.
    let mut reverse = [false; wm::MAX_WINDOWS];
    for _ in 0..wm::count() {
        shift_key(0x0f)?; // Shift+Tab
        if let Some(id) = wm::focused_id() {
            if let Some(slot) = reverse.get_mut(id as usize) {
                *slot = true;
            }
        }
    }
    let reverse_cycles = reverse.iter().filter(|seen| **seen).count();

    // Scrollbar drag: the home page is taller than the browser viewport, so the
    // compositor draws a thumb. Press it and drag it to the bottom of the track
    // with the same pointer events a user generates; the page scroll offset must
    // change rather than a link being followed.
    let windows_before_extra = wm::count();
    let browser_id = wm::open(Kind::Browser)?;
    crate::browser::open_url("about:home")?;
    if let Some(window) = wm::window(browser_id) {
        let page_x = window.x + crate::browser::PAGE_OFFSET_X;
        let page_y = window.y + crate::browser::PAGE_OFFSET_Y;
        let page_width = (window.width - 30).max(0);
        if let Some(bar) = crate::browser::scrollbar(page_width) {
            let track_x = page_x + bar.track.x + 1;
            push_event(Event::Pointer {
                x: track_x,
                y: page_y + bar.thumb + 2,
            })?;
            push_event(Event::Button { pressed: true })?;
            for step in 1..=3 {
                push_event(Event::Pointer {
                    x: track_x,
                    y: page_y + (bar.track.height - 2) * step / 3,
                })?;
            }
            push_event(Event::Button { pressed: false })?;
            drain()?;
        }
    }
    // Alt+Tab takes the focus ring from any window; the log proves the modifier
    // reached the manager instead of the Tab being swallowed as a plain key.
    alt_key(0x0f)?;

    // The live session keeps typing commands into the terminal, so the replay
    // ends by focusing it rather than leaving the ring wherever it stopped.
    wm::focus(terminal.id)?;

    let (
        commands,
        files_opened,
        installed,
        accent,
        history_recalls,
        esc_clears,
        cursor_moves,
        deletes,
        last_reply,
        drag_moves,
        drag_from,
        drag_to,
        resize_steps,
        resize_from,
        resize_to,
        scroll_drags,
        maximize_cycles,
        minimize_actions,
        close_actions,
        dock_restores,
    ) = {
        let state = STATE.lock();
        (
            state.terminal.commands,
            state.files.opened,
            state.installer.installed,
            state.settings.accent(),
            state.terminal.recalls,
            state.terminal.clears,
            state.terminal.cursor_moves,
            state.terminal.deletes,
            state.terminal.last_reply,
            state.drag_steps,
            state.drag_from,
            state.drag_to,
            state.resize_steps,
            state.resize_from,
            state.resize_to,
            state.scroll_drags,
            state.maximizes,
            state.minimizes,
            state.closes,
            state.restores,
        )
    };
    SESSION_TEST.store(false, Ordering::Relaxed);
    // Edge snapping runs after the measurements are read: it is a separate
    // gesture that re-grabs a window, so counting it as part of the scripted
    // drag would corrupt the numbers this report carries.
    if let Some(files) = wm::find(Kind::Files) {
        let grab = (files.x + files.width / 2, files.y + wm::TITLE_HEIGHT / 2);
        push_event(Event::Pointer {
            x: grab.0,
            y: grab.1,
        })?;
        push_event(Event::Button { pressed: true })?;
        for step in 1..=3 {
            push_event(Event::Pointer {
                x: grab.0 - grab.0 * step / 3,
                y: grab.1,
            })?;
        }
        push_event(Event::Pointer { x: 2, y: grab.1 })?;
        push_event(Event::Button { pressed: false })?;
        drain()?;
        // Put the floating rectangle back: the session continues with the boot
        // layout rather than with the tile the test produced.
        wm::toggle_maximize(files.id)?;
        wm::focus(terminal.id)?;
    }
    crate::gfx::set_theme(saved_scheme);
    set_accent_index(saved_accent);
    Ok(Session {
        windows: windows_before_extra,
        commands,
        files_opened,
        installed,
        accent,
        focus_cycles,
        reverse_cycles,
        history_recalls,
        esc_clears,
        drag_moves,
        drag_from,
        drag_to,
        resize_steps,
        resize_from,
        resize_to,
        scroll_drags,
        cursor_moves,
        deletes,
        last_reply,
        maximize_cycles,
        minimize_actions,
        close_actions,
        dock_restores,
        controls_geometry_ok,
        controls_hidden_ok,
        controls_restored,
        editor_open: editor.open,
        editor_lines: editor.lines,
        editor_runs: editor.runs,
        editor_checks: editor.checks,
        editor_errors: editor.errors,
        editor_diagnostic_line: editor.diagnostic_line,
        editor_saves: editor.saves,
        editor_saved_bytes: editor.saved_bytes,
        editor_readback_ok: editor.readback_ok,
        editor_output: editor.output,
        files_copy_bytes,
        files_deleted,
        files_copy_readback,
        theme_light,
        theme_dark,
        theme_repaint,
    })
}

/// Result of driving the terminal through a real Yaoyan editing session.
pub struct YaoyanRepl {
    pub runs: usize,
    pub output: Line,
}

/// Focuses the terminal, enters `yaoyan`, types a recursive program, runs it and
/// saves the buffer through the editor, all via the real input queue.
pub fn yaoyan_repl_demo() -> Result<YaoyanRepl, &'static str> {
    if wm::find(Kind::Terminal).is_none() {
        return Err("terminal window missing");
    }
    // Focus through the dock rather than the terminal's title bar: by this point
    // the editor window exists and may cover part of the title bar, while the
    // dock is always the top-most hit target.
    click_icon(0)?;

    type_text("yaoyan")?;
    key(0x1c)?;

    // The keyboard path is scancode based and therefore ASCII only, so Chinese
    // command words cannot be typed. The editor accepts numeric commands for
    // exactly this case: `:三` loads the sample from the ramfs, `:四` saves it
    // back without a typed path.
    const COMMANDS: [&str; 3] = [":3", ":2", ":4"];
    for line in COMMANDS {
        type_text(line)?;
        key(0x1c)?;
    }

    let (active, runs, output) = {
        let state = STATE.lock();
        (
            state.terminal.yaoyan.is_some(),
            state.terminal.yaoyan_runs,
            state.terminal.yaoyan_last,
        )
    };
    if !active {
        return Err("yaoyan session did not activate");
    }

    type_text(":7")?;
    key(0x1c)?;
    if STATE.lock().terminal.yaoyan.is_some() {
        return Err("yaoyan session did not exit");
    }

    Ok(YaoyanRepl { runs, output })
}

/// Grabs `id` by its title bar and moves the pointer in three steps, then
/// releases the button. Every step goes through the shared input queue.
fn drag_window(id: u8, dx: i32, dy: i32) -> Result<(), &'static str> {
    let window = wm::window(id).ok_or("drag target missing")?;
    let grab = (window.x + window.width / 2, window.y + wm::TITLE_HEIGHT / 2);
    push_event(Event::Pointer {
        x: grab.0,
        y: grab.1,
    })?;
    push_event(Event::Button { pressed: true })?;
    for step in 1..=3 {
        push_event(Event::Pointer {
            x: grab.0 + dx * step / 3,
            y: grab.1 + dy * step / 3,
        })?;
    }
    push_event(Event::Button { pressed: false })?;
    drain()
}

/// Grabs the right edge of `id` and moves the pointer in three steps, then
/// releases the button, exercising the window manager's resize path.
fn resize_window(id: u8, dx: i32, dy: i32) -> Result<(), &'static str> {
    let window = wm::window(id).ok_or("resize target missing")?;
    // The bottom-right corner is inside both edge bands, so one gesture moves
    // two edges and proves width and height are independent.
    let grab = (window.x + window.width - 2, window.y + window.height - 2);
    push_event(Event::Pointer {
        x: grab.0,
        y: grab.1,
    })?;
    push_event(Event::Button { pressed: true })?;
    for step in 1..=3 {
        push_event(Event::Pointer {
            x: grab.0 + dx * step / 3,
            y: grab.1 + dy * step / 3,
        })?;
    }
    push_event(Event::Button { pressed: false })?;
    drain()
}

fn push_event(event: Event) -> Result<(), &'static str> {
    if !input::push(event) {
        return Err("input queue overflow during app session");
    }
    Ok(())
}

fn click(x: i32, y: i32) -> Result<(), &'static str> {
    for event in [
        Event::Pointer { x, y },
        Event::Button { pressed: true },
        Event::Button { pressed: false },
    ] {
        if !input::push(event) {
            return Err("input queue overflow during app session");
        }
    }
    drain()
}

fn key(scancode: u8) -> Result<(), &'static str> {
    push_key(scancode, false)
}

fn shift_key(scancode: u8) -> Result<(), &'static str> {
    push_key(scancode, true)
}

fn push_key(scancode: u8, shift: bool) -> Result<(), &'static str> {
    push_key_mods(scancode, shift, false)
}

/// Presses a key with Ctrl held, used by the scripted editor session.
fn ctrl_key(scancode: u8) -> Result<(), &'static str> {
    push_key_mods(scancode, false, true)
}

/// Presses a key with Alt held, used to prove the Alt+Tab ring shortcut.
fn alt_key(scancode: u8) -> Result<(), &'static str> {
    if !input::push(Event::Key {
        scancode,
        shift: false,
        ctrl: false,
        alt: true,
    }) {
        return Err("input queue overflow during app session");
    }
    drain()
}

fn push_key_mods(scancode: u8, shift: bool, ctrl: bool) -> Result<(), &'static str> {
    if !input::push(Event::Key {
        scancode,
        shift,
        ctrl,
        alt: false,
    }) {
        return Err("input queue overflow during app session");
    }
    drain()
}

fn type_text(text: &str) -> Result<(), &'static str> {
    for byte in text.bytes() {
        let (scancode, shift) =
            input::ascii_key(byte).ok_or("no scancode for command character")?;
        push_key(scancode, shift)?;
    }
    Ok(())
}

fn click_icon(index: usize) -> Result<(), &'static str> {
    let rects = wm::dock_rects();
    let rect = rects.get(index).ok_or("dock icon index out of range")?;
    click(rect.x + rect.width / 2, rect.y + rect.height / 2)
}

fn drain() -> Result<(), &'static str> {
    while let Some(event) = input::pop() {
        handle_event(event)?;
    }
    Ok(())
}

/// Logs a browser navigation and mirrors the same numbers into the shell reply.
/// The first link rectangle is included so a host test can click the real
/// coordinates instead of guessing where the renderer put the text.
/// Points the browser window's title bar at the page's `<title>`.
fn sync_browser_title() {
    let mut buffer = [0u8; crate::wm::TITLE_MAX];
    let len = crate::browser::copy_title(&mut buffer);
    let text = core::str::from_utf8(&buffer[..len]).unwrap_or("");
    crate::wm::set_title(crate::wm::Kind::Browser, text);
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR wm: title kind=browser text=\"{text}\" bytes={len}"
    );
}

/// Records a keyboard scroll so a test can place the pointer on a link that
/// started below the fold.
fn log_browser_scroll(offset: i32) {
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR browser: scroll offset={offset}");
}

/// Writes the navigation line the boot tests parse. Shared by the shell report
/// and the keyboard path so both produce identical evidence.
fn log_browser_open(info: crate::browser::Info) {
    let rect = crate::browser::first_link_rect();
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    match rect {
        Some(rect) => {
            let _ = writeln!(
                serial,
                "VANTHEOR browser: open page={} nodes={} lines={} links={} images={} link0={},{},{},{}",
                info.url.as_str(), info.nodes, info.lines, info.links, info.images, rect.x, rect.y,
                rect.width, rect.height
            );
        }
        None => {
            let _ = writeln!(
                serial,
                "VANTHEOR browser: open page={} nodes={} lines={} links={} images={} link0=none",
                info.url.as_str(), info.nodes, info.lines, info.links, info.images
            );
        }
    }
    if let Some(input) = crate::browser::first_input() {
        let _ = writeln!(
            serial,
            "VANTHEOR browser: input index={} rect={},{},{},{} name={} action={}",
            input.ordinal,
            input.rect.x,
            input.rect.y,
            input.rect.width,
            input.rect.height,
            input.name.as_str(),
            input.action.as_str()
        );
    }
}

fn report_browser(response: &mut Line, info: crate::browser::Info) {
    sync_browser_title();
    log_browser_open(info);
    let _ = write!(
        response,
        "BROWSE PAGE={} NODES={} LINES={} LINKS={}",
        info.url.as_str(), info.nodes, info.lines, info.links
    );
}

fn handle_event(event: Event) -> Result<Change, &'static str> {
    // The lock screen owns every key while it is up: windows neither receive
    // input nor repaint their own state, and the overlay is repainted after
    // each keystroke so the masked field and the message stay current.
    //
    // Pointer and button reports are ignored on purpose. The overlay draws no
    // cursor, so re-composing the frame for every motion report used to make the
    // locked screen flicker: a report arrives a hundred times a second and each
    // one rewrote the whole scanout buffer.
    if crate::login::locked() {
        if let Event::Key {
            scancode, shift, ..
        } = event
        {
            crate::login::key(scancode, shift);
            crate::gfx::render()?;
        }
        crate::login::activity();
        return Ok(Change::None);
    }
    apply_event(event)?;
    Ok(match event {
        Event::Pointer { .. } => Change::Pointer,
        _ => Change::Scene,
    })
}

fn apply_event(event: Event) -> Result<(), &'static str> {
    crate::login::activity();
    match event {
        Event::Pointer { x, y } => {
            let (width, height) = wm::screen().ok_or("window manager not initialised")?;
            let x = x.clamp(0, width - 1);
            let y = y.clamp(0, height - 1);
            input::move_pointer(x, y);
            // Hover feedback follows the pointer only when no gesture owns it;
            // during a drag or resize the pointer is captured by the window.
            if wm::resizing().is_some() || wm::dragging().is_some() {
                wm::update_hover(-1, -1);
            } else {
                wm::update_hover(x, y);
            }
            if wm::resizing().is_some() {
                if let Some((_, width, height)) = wm::resize_to(x, y) {
                    let mut state = STATE.lock();
                    state.resize_moves += 1;
                    state.resize_to = (width, height);
                }
            } else if wm::dragging().is_some() && wm::drag_to(x, y).is_some() {
                STATE.lock().drag_moves += 1;
            }
            // A scrollbar drag maps the pointer position directly, so it is
            // checked before hover and only while the thumb is held.
            if let Some(window) = wm::find(Kind::Browser) {
                let page_y = window.y + crate::browser::PAGE_OFFSET_Y;
                if crate::browser::scrollbar_drag(y - page_y) {
                    STATE.lock().scroll_drags += 1;
                    // The page scrolled under a held thumb: the window content
                    // changed without a geometry change, so its rectangle is the
                    // damage.
                    wm::damage_window(window.id);
                }
            }
            // Hover feedback: the page highlights the link under the pointer.
            if let Some(window) = wm::find(Kind::Browser) {
                let page_x = window.x + crate::browser::PAGE_OFFSET_X;
                let page_y = window.y + crate::browser::PAGE_OFFSET_Y;
                let inside = x >= page_x
                    && y >= page_y
                    && x < window.x + window.width - 1
                    && y < window.y + window.height - 1;
                let changed = if inside {
                    crate::browser::hover(x - page_x, y - page_y)
                } else {
                    crate::browser::unhover()
                };
                // Only a changed highlight needs pixels; the plain motion does
                // not, which keeps the pointer over a page cheap.
                if changed {
                    wm::damage_window(window.id);
                }
            }
        }
        Event::Button { pressed: true } => {
            let (x, y) = input::pointer();
            if let Some(index) = wm::dock_icon_at(x, y) {
                dock_action(index)?;
                return Ok(());
            }
            // Traffic lights take priority over dragging so a press on a dot
            // never starts a title-bar drag.
            if let Some((id, control)) = wm::window_control_at(x, y) {
                let _ = wm::focus(id);
                let mut state = STATE.lock();
                match control {
                    wm::Control::Maximize => {
                        if wm::toggle_maximize(id)? {
                            state.maximizes += 1;
                        }
                    }
                    wm::Control::Minimize => {
                        wm::hide(id)?;
                        state.minimizes += 1;
                    }
                    wm::Control::Close => {
                        wm::hide(id)?;
                        state.closes += 1;
                    }
                }
                return Ok(());
            }
            if let Some(id) = wm::begin_resize(x, y) {
                if let Some(window) = wm::window(id) {
                    let mut state = STATE.lock();
                    state.resize_moves = 0;
                    state.resize_from = (window.width, window.height);
                }
                return Ok(());
            }
            if let Some(id) = wm::begin_drag(x, y) {
                if let Some(window) = wm::window(id) {
                    let mut state = STATE.lock();
                    state.drag_moves = 0;
                    state.drag_origin = (window.x, window.y);
                }
                return Ok(());
            }
            let Some(id) = wm::focus_at(x, y) else {
                return Ok(());
            };
            let Some(window) = wm::window(id) else {
                return Ok(());
            };
            if window.kind == Kind::Files {
                let body_y = window.y + wm::TITLE_HEIGHT + 1;
                let relative = y - body_y;
                if relative >= 36 && x > window.x && x < window.x + window.width {
                    let index = ((relative - 36) / 26) as usize;
                    STATE.lock().files.select(index);
                }
            }
            if window.kind == Kind::Browser {
                let page_x = window.x + crate::browser::PAGE_OFFSET_X;
                let page_y = window.y + crate::browser::PAGE_OFFSET_Y;
                let page_width = (window.width - 30).max(0);
                // The scrollbar sits just right of the page column; pressing it
                // starts a thumb drag instead of following a link.
                if crate::browser::scrollbar_press(x - page_x, y - page_y, page_width) {
                    return Ok(());
                }
                // The address bar is one row above the page area inside the
                // window body: pressing it focuses the bar; pressing a field in
                // the page focuses that field; pressing anywhere else follows
                // the link under the pointer.
                let bar_x = window.x + 9;
                let bar_y = window.y + wm::TITLE_HEIGHT + 9;
                let bar_width = (window.width - 18).max(0);
                if bar_width > 0 && x >= bar_x && y >= bar_y
                    && x < bar_x + bar_width && y < bar_y + 22
                {
                    crate::browser::focus_address();
                } else if x >= page_x
                    && y >= page_y
                    && x < window.x + window.width - 1
                    && y < window.y + window.height - 1
                {
                    if crate::browser::focus_at(x - page_x, y - page_y).is_none() {
                        if let Some(info) = crate::browser::click(x - page_x, y - page_y) {
                            {
                                let _guard = crate::sync::SERIAL_LOCK.lock();
                                let mut serial = unsafe { SerialPort::com1() };
                                let _ = writeln!(
                                    serial,
                                    "VANTHEOR browser: click page={} nodes={} lines={} links={}",
                                    info.url.as_str(), info.nodes, info.lines, info.links
                                );
                            }
                            // The window title follows the page the click opened.
                            sync_browser_title();
                        }
                    }
                }
            }
        }
        Event::Button { pressed: false } => {
            crate::browser::scrollbar_release();
            if let Some(id) = wm::end_resize() {
                if let Some(window) = wm::window(id) {
                    let mut state = STATE.lock();
                    if state.resize_moves > 0 {
                        let steps = state.resize_moves;
                        state.resize_steps = steps;
                        state.resize_to = (window.width, window.height);
                    }
                }
            }
            if let Some(id) = wm::end_drag() {
                if let Some(window) = wm::window(id) {
                    let mut state = STATE.lock();
                    // Click-to-focus presses release without moving; only a
                    // real drag should update the measured geometry.
                    if state.drag_moves > 0 {
                        let origin = state.drag_origin;
                        let steps = state.drag_moves;
                        state.drag_steps = steps;
                        state.drag_from = origin;
                        state.drag_to = (window.x, window.y);
                    }
                }
            }
        }
        Event::Key {
            scancode,
            shift,
            ctrl,
            alt,
        } => {
            // Tab is a global shortcut: it cycles window focus for keyboard
            // users, and Shift+Tab walks the same ring backwards. Alt+Tab takes
            // the same ring from any window, matching the desktop convention.
            if scancode == 0x0f {
                if shift {
                    wm::cycle_focus_back();
                } else {
                    wm::cycle_focus();
                }
                if alt {
                    let _guard = crate::sync::SERIAL_LOCK.lock();
                    let mut serial = unsafe { SerialPort::com1() };
                    let _ = writeln!(
                        serial,
                        "VANTHEOR wm: focus ring window={} alt=1",
                        wm::focused_kind().map(|kind| kind.title()).unwrap_or("none")
                    );
                }
                return Ok(());
            }
            let Some(id) = wm::focused_id() else {
                return Ok(());
            };
            let Some(window) = wm::window(id) else {
                return Ok(());
            };
            let mut state = STATE.lock();
            match window.kind {
                Kind::Terminal => {
                    // Input method: Ctrl+Space arms pinyin composition for this
                    // window and Ctrl+Space again returns to plain ASCII.
                    if ctrl && scancode == 0x39 {
                        state.ime_active = !state.ime_active;
                        state.ime.reset();
                        state.ime_toggles += 1;
                        ime_log(&state);
                        return Ok(());
                    }
                    if state.ime_active && !ctrl {
                        let action = match ime_key(scancode, shift) {
                            Some(key) => state.ime.feed(key, &crate::gfx::pinyin::ENTRIES),
                            None => Action::Pass,
                        };
                        match action {
                            Action::Pending | Action::Consumed => {
                                ime_log(&state);
                                return Ok(());
                            }
                            Action::Commit(codepoint) => {
                                if let Some(character) = char::from_u32(codepoint) {
                                    let mut utf8 = [0u8; 4];
                                    for byte in character.encode_utf8(&mut utf8).as_bytes() {
                                        state.terminal.feed(*byte);
                                    }
                                    state.ime_commits += 1;
                                    ime_log(&state);
                                }
                                return Ok(());
                            }
                            Action::Pass => {}
                        }
                    }
                    if ctrl {
                        // Ctrl+L clears the scrollback, matching a shell.
                        if scancode == 0x26 {
                            for line in &mut state.terminal.lines {
                                line.clear();
                            }
                            state.terminal.count = 0;
                        }
                    } else {
                        match scancode {
                            0x1c => state.terminal.feed(b'\n'),
                            0x48 => state.terminal.history_up(),
                            0x50 => state.terminal.history_down(),
                            0x01 => state.terminal.escape(),
                            0x4b => state.terminal.move_cursor(-1),
                            0x4d => state.terminal.move_cursor(1),
                            0x47 => state.terminal.home(),
                            0x4f => state.terminal.end(),
                            0x53 => state.terminal.delete(),
                            _ => {
                                if let Some(byte) = input::char_for(scancode, shift) {
                                    state.terminal.feed(byte);
                                }
                            }
                        }
                    }
                    state.fulfil_edit_request();
                }
                Kind::Files => match scancode {
                    0x1c => {
                        // A Yaoyan source opens in the editor instead of the
                        // read-only preview, so `.爻文` files are first class.
                        match state.files.selected_path() {
                            Some(path) if path.ends_with(YAOYAN_SUFFIX) => {
                                let loaded = match state.editor.as_mut() {
                                    Some(app) => app.open_path(&path),
                                    None => false,
                                };
                                if loaded {
                                    let _ = wm::open(Kind::Editor);
                                }
                            }
                            _ => {
                                state.files.open();
                            }
                        }
                    }
                    0x48 => state.files.move_selection(-1),
                    0x50 => state.files.move_selection(1),
                    0x2e => {
                        // `C` duplicates the selected file into /home.
                        state.files.copy_selected();
                    }
                    0x20 => {
                        // `D` deletes the selected file from the tree and volume.
                        state.files.delete_selected();
                    }
                    _ => {}
                },
                Kind::Editor => {
                    if ctrl {
                        match scancode {
                            0x13 => {
                                if let Some(app) = state.editor.as_mut() {
                                    app.run();
                                }
                            }
                            0x25 => {
                                if let Some(app) = state.editor.as_mut() {
                                    app.check();
                                }
                            }
                            0x1f => {
                                if let Some(app) = state.editor.as_mut() {
                                    app.save();
                                }
                            }
                            0x2c => {
                                if let Some(app) = state.editor.as_mut() {
                                    app.undo();
                                }
                            }
                            0x15 => {
                                if let Some(app) = state.editor.as_mut() {
                                    app.redo();
                                }
                            }
                            _ => {}
                        }
                        return Ok(());
                    }
                    let Some(app) = state.editor.as_mut() else {
                        return Ok(());
                    };
                    match scancode {
                        0x1c => app.buffer.newline(),
                        0x0e => {
                            app.buffer.backspace();
                        }
                        0x53 => {
                            app.buffer.delete();
                        }
                        0x4b => app.buffer.move_left(),
                        0x4d => app.buffer.move_right(),
                        0x48 => app.buffer.move_up(),
                        0x50 => app.buffer.move_down(),
                        0x47 => app.buffer.move_home(),
                        0x4f => app.buffer.move_end(),
                        0x49 => app.buffer.page_up(EDITOR_ROWS),
                        0x51 => app.buffer.page_down(EDITOR_ROWS),
                        _ => {
                            if let Some(byte) = input::char_for(scancode, shift) {
                                app.type_byte(byte);
                            }
                        }
                    }
                    app.buffer.scroll_into_view(EDITOR_ROWS);
                }
                Kind::Settings => {
                    if scancode == 0x1c {
                        state.cycle_accent();
                        crate::settings::persist("settings-accent");
                    } else if scancode == 0x14 {
                        // `T` is the desktop theme switch, so the appearance
                        // panel is not limited to the terminal command.
                        crate::gfx::toggle_theme();
                        crate::settings::persist("settings-theme");
                    }
                }
                Kind::Installer => {
                    if scancode == 0x1c {
                        let _ = state.installer.install();
                    }
                }
                Kind::Monitor => {}
                Kind::Browser => {
                    // Scroll keys work whether a field or the page has the
                    // keyboard, so the page can be read while editing.
                    match scancode {
                        0x49 | 0x48 => {
                            log_browser_scroll(crate::browser::page_scroll(-1));
                            return Ok(());
                        }
                        0x51 | 0x50 => {
                            log_browser_scroll(crate::browser::page_scroll(1));
                            return Ok(());
                        }
                        0x4f => {
                            log_browser_scroll(crate::browser::page_scroll(-8));
                            return Ok(());
                        }
                        0x47 => {
                            log_browser_scroll(crate::browser::page_scroll(8));
                            return Ok(());
                        }
                        _ => {}
                    }
                    if ctrl && scancode == 0x26 {
                        // Ctrl+L is the address-bar shortcut: focus it and clear
                        // it, so the next keys type a new address.
                        crate::browser::focus_address();
                        return Ok(());
                    }
                    if scancode == 0x01 {
                        crate::browser::escape();
                        return Ok(());
                    }
                    if scancode == 0x1c {
                        // Enter submits whatever has focus: the address bar
                        // navigates or a page field sends its query.
                        match crate::browser::submit() {
                            Ok(info) => log_browser_open(info),
                            Err(error) => {
                                let _guard = crate::sync::SERIAL_LOCK.lock();
                                let mut serial = unsafe { SerialPort::com1() };
                                let _ = writeln!(
                                    serial,
                                    "VANTHEOR browser: submit failed reason={error}"
                                );
                            }
                        }
                        return Ok(());
                    }
                    if scancode == 0x0e {
                        // Backspace edits the focused field and only falls back
                        // to page history when nothing is being edited.
                        if crate::browser::backspace() {
                            return Ok(());
                        }
                        if let Some(info) = crate::browser::back() {
                            log_browser_open(info);
                        }
                        return Ok(());
                    }
                    if !ctrl {
                        if let Some(byte) = input::char_for(scancode, shift) {
                            crate::browser::type_byte(byte);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn dock_action(index: usize) -> Result<(), &'static str> {
    match index {
        0 => {
            open_kind(Kind::Terminal)?;
        }
        1 => {
            open_kind(Kind::Files)?;
        }
        2 => {
            open_kind(Kind::Monitor)?;
            let windows = wm::count();
            STATE.lock().monitor.refresh(windows);
        }
        3 => {
            open_kind(Kind::Settings)?;
        }
        4 => {
            open_kind(Kind::Installer)?;
        }
        5 => {
            open_kind(Kind::Editor)?;
            if let Some(app) = STATE.lock().editor.as_mut() {
                app.open_default();
            }
        }
        6 => {
            let id = open_kind(Kind::Browser)?;
            if let Some(window) = wm::window(id) {
                crate::browser::set_width(window.width - 30);
            }
            crate::browser::open_url("about:home")?;
            sync_browser_title();
        }
        _ => {}
    }
    Ok(())
}

/// Opens an application, counting dock revivals of hidden windows so the boot
/// session can prove minimise and close are reversible.
fn open_kind(kind: Kind) -> Result<u8, &'static str> {
    if let Some(window) = wm::find(kind) {
        if !wm::is_visible(window.id) {
            STATE.lock().restores += 1;
        }
    }
    wm::open(kind)
}
