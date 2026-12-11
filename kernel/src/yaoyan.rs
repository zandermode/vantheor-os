//! Yaoyan integration for the kernel.
//!
//! This module plugs the self-defined Yaoyan language into the running system:
//! [`VfsLoader`] resolves `取 「路径」 之 书 为 别名 。` during compilation from the
//! ramfs, [`KernelHost`] implements the system-call boundary (`out`/`ticks`),
//! and [`Session`] is the line editor plus REPL the terminal drives once the
//! user types `yaoyan`. Nothing here emulates another language; the compiler
//! and VM live in the `vantheor-yaoyan` crate.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use vantheor_yaoyan::{
    CompileError, Host, Loader, RunOutcome, Vm, compile, compile_source, decode, encode,
    number_text,
};

/// The REPL sample the `：样例` command loads without typing a path.
const SAMPLE_SOURCE: &str = "/apps/记录.爻文";
/// Where `：保存` writes when no path is given.
const SAMPLE_SAVE: &str = "/apps/记录输出.爻文";

/// Loads Yaoyan module sources from the kernel ramfs.
struct VfsLoader;

impl Loader for VfsLoader {
    fn load(&mut self, path: &str) -> Result<String, String> {
        read_source(path)
    }
}

/// Module paths may be written with or without a leading slash.
fn normalise(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn read_source(path: &str) -> Result<String, String> {
    let full = normalise(path);
    let bytes = full.as_bytes();
    crate::fs::with(|filesystem| match filesystem.read(bytes) {
        Ok(data) => core::str::from_utf8(data)
            .map(String::from)
            .map_err(|_| format!("{full} is not a text file")),
        Err(_) => Err(format!("cannot read {full}")),
    })
}

fn write_source(path: &str, source: &str) -> Result<usize, String> {
    let full = normalise(path);
    let bytes = full.as_bytes();
    let data = source.as_bytes();
    crate::fs::with(|filesystem| {
        if !filesystem.exists(bytes) {
            filesystem
                .create_file(bytes)
                .map_err(|_| format!("cannot create {full}"))?;
        }
        filesystem
            .write(bytes, data)
            .map_err(|_| format!("cannot write {full}"))?;
        Ok(data.len())
    })
}

/// [`Host`] implementation that records `say` output and reads the live tick
/// counter through the scheduler, i.e. the real `SYS_OUT`/`SYS_TICKS` calls.
struct KernelHost {
    lines: Vec<String>,
}

impl Host for KernelHost {
    fn out(&mut self, line: &str) -> Result<(), String> {
        self.lines.push(String::from(line));
        Ok(())
    }

    fn ticks(&mut self) -> u64 {
        crate::sched::timer_ticks()
    }

    fn read(&mut self, path: &str) -> Result<String, String> {
        read_source(path)
    }

    fn peek(&mut self, address: u64, width: u8) -> Result<i64, String> {
        // The kernel maps physical memory and device registers identity, so the
        // address a Yaoyan program names is the address the CPU uses; reading an
        // unmapped address faults exactly as native code would.
        unsafe {
            Ok(match width {
                1 => core::ptr::read_volatile(address as *const u8) as i64,
                2 => core::ptr::read_volatile(address as *const u16) as i64,
                4 => core::ptr::read_volatile(address as *const u32) as i64,
                _ => core::ptr::read_volatile(address as *const u64) as i64,
            })
        }
    }

    fn poke(&mut self, address: u64, value: i64, width: u8) -> Result<(), String> {
        unsafe {
            match width {
                1 => core::ptr::write_volatile(address as *mut u8, value as u8),
                2 => core::ptr::write_volatile(address as *mut u16, value as u16),
                4 => core::ptr::write_volatile(address as *mut u32, value as u32),
                _ => core::ptr::write_volatile(address as *mut u64, value as u64),
            }
        }
        Ok(())
    }

    fn port_in(&mut self, port: u16, width: u8) -> Result<i64, String> {
        unsafe {
            Ok(match width {
                1 => {
                    let value: u8;
                    core::arch::asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack));
                    value as i64
                }
                2 => {
                    let value: u16;
                    core::arch::asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack));
                    value as i64
                }
                _ => {
                    let value: u32;
                    core::arch::asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack));
                    value as i64
                }
            })
        }
    }

    fn port_out(&mut self, port: u16, value: i64, width: u8) -> Result<(), String> {
        unsafe {
            match width {
                1 => core::arch::asm!(
                    "out dx, al",
                    in("dx") port,
                    in("al") value as u8,
                    options(nomem, nostack)
                ),
                2 => core::arch::asm!(
                    "out dx, ax",
                    in("dx") port,
                    in("ax") value as u16,
                    options(nomem, nostack)
                ),
                _ => core::arch::asm!(
                    "out dx, eax",
                    in("dx") port,
                    in("eax") value as u32,
                    options(nomem, nostack)
                ),
            }
        }
        Ok(())
    }

    fn set_interrupts(&mut self, enabled: bool) -> Result<(), String> {
        unsafe {
            if enabled {
                core::arch::asm!("sti", options(nomem, nostack));
            } else {
                core::arch::asm!("cli", options(nomem, nostack));
            }
        }
        Ok(())
    }

    fn load_idt(&mut self, descriptor: u64) -> Result<(), String> {
        // `lidt` reads a 10-byte descriptor: 16-bit limit, 64-bit base.
        unsafe {
            core::arch::asm!("lidt [{}]", in(reg) descriptor, options(nomem, nostack));
        }
        Ok(())
    }

    fn halt(&mut self) -> Result<(), String> {
        unsafe {
            core::arch::asm!("hlt", options(nomem, nostack));
        }
        Ok(())
    }
}

/// What one submitted terminal line produced.
pub struct Reply {
    /// Lines the session wants the terminal to display.
    pub lines: Vec<String>,
    /// Leave the REPL and return to the shell.
    pub leave: bool,
    /// A program ran, so the terminal can count runs.
    pub ran: bool,
    /// Last program output line, kept for boot verification.
    pub last: Option<String>,
}

/// A line editor and REPL over a single Yaoyan program buffer.
///
/// Every non-command line is appended to the buffer, and `：运行` compiles the
/// whole buffer. That gives multi-line task/branch/loop definitions while still
/// editing one line at a time with the terminal's caret keys.
pub struct Session {
    source: String,
}

impl Session {
    pub fn new() -> Self {
        Self {
            source: String::new(),
        }
    }

    /// Opens an existing Yaoyan file into the editor buffer.
    pub fn open(path: &str) -> Result<Self, String> {
        let source = read_source(path)?;
        Ok(Self { source })
    }

    /// Handles one entered line.
    pub fn submit(&mut self, line: &str) -> Reply {
        let trimmed = line.trim();
        let command = trimmed
            .strip_prefix(':')
            .or_else(|| trimmed.strip_prefix('：'));
        if let Some(command) = command {
            return self.command(command);
        }
        self.source.push_str(line);
        self.source.push('\n');
        Reply {
            lines: Vec::new(),
            leave: false,
            ran: false,
            last: None,
        }
    }

    fn command(&mut self, command: &str) -> Reply {
        let mut lines = Vec::new();
        let (name, argument) = match command.split_once(' ') {
            Some((name, argument)) => (name, argument.trim()),
            None => (command, ""),
        };
        let mut reply = Reply {
            lines: Vec::new(),
            leave: false,
            ran: false,
            last: None,
        };
        match name {
            "帮助" | "8" => {
                lines.push(String::from("爻言编辑器：命令用中文书写，句子直接写进缓冲区"));
                lines.push(String::from(
                    "：列出 ：运行 ：样例 ：保存 [路径] ：载入 [路径] ：清空 ：退出 ：帮助",
                ));
                lines.push(String::from(
                    "键盘只有字母键时，可依次键入 ：1 列出、：2 运行、：3 样例、：4 保存、：5 载入、：6 清空、：7 退出、：8 帮助",
                ));
            }
            "列出" | "1" => {
                if self.source.is_empty() {
                    lines.push(String::from("（空）"));
                }
                for (index, source_line) in self.source.lines().enumerate() {
                    lines.push(format!("{:>3} {}", index + 1, source_line));
                }
            }
            "清空" | "6" => {
                self.source.clear();
                lines.push(String::from("已清空"));
            }
            "运行" | "2" => {
                let mut host = KernelHost { lines: Vec::new() };
                let mut loader = VfsLoader;
                match compile_source(&self.source, &mut loader) {
                    Ok(program) => match Vm::new(program).run(&mut host) {
                        Ok(outcome) => {
                            reply.ran = true;
                            reply.last = host.lines.last().cloned();
                            lines.extend(host.lines);
                            lines.push(format!(
                                "完成 步数={} 状态={}",
                                outcome.steps, outcome.status
                            ));
                        }
                        Err(error) => lines.push(format!("运行错误：{error}")),
                    },
                    Err(error) => lines.push(format!("编译错误：{error}")),
                }
            }
            "保存" | "4" => {
                let target = if argument.is_empty() {
                    SAMPLE_SAVE
                } else {
                    argument
                };
                match write_source(target, &self.source) {
                    Ok(bytes) => {
                        lines.push(format!("已保存 {bytes} 字节到 {}", normalise(target)));
                    }
                    Err(error) => lines.push(error),
                }
            }
            "载入" | "5" => {
                if argument.is_empty() {
                    lines.push(String::from("用法：：载入 路径"));
                } else {
                    match read_source(argument) {
                        Ok(source) => {
                            self.source = source;
                            lines.push(format!("已载入 {}", normalise(argument)));
                        }
                        Err(error) => lines.push(error),
                    }
                }
            }
            "样例" | "3" => match read_source(SAMPLE_SOURCE) {
                Ok(source) => {
                    self.source = source;
                    lines.push(format!("已载入 {}", normalise(SAMPLE_SOURCE)));
                }
                Err(error) => lines.push(error),
            },
            "退出" | "7" => {
                reply.leave = true;
                lines.push(String::from("已离开爻言"));
            }
            "" => {}
            _ => lines.push(format!("未知命令 ：{name}")),
        }
        reply.lines = lines;
        reply
    }
}

/// Compiles `source` only, reporting the positioned diagnostic when it fails.
///
/// The editor calls this for `Ctrl+K` and before every run, so a program that
/// cannot compile marks the failing line instead of only printing a message.
pub fn check_source(source: &str) -> Result<(), CompileError> {
    let mut loader = VfsLoader;
    compile_source(source, &mut loader).map(|_| ())
}

/// Compiles and runs `source`, resolving `取 「路径」 之 书 为 别名 。` imports
/// through the ramfs. Compile failures come back as positioned errors; runtime
/// failures keep the machine-level message.
pub fn run_source(source: &str) -> Result<FileRun, String> {
    let mut loader = VfsLoader;
    let program = compile_source(source, &mut loader).map_err(|error| error.to_string())?;
    let mut host = KernelHost { lines: Vec::new() };
    let outcome = Vm::new(program)
        .run(&mut host)
        .map_err(|error| error.to_string())?;
    Ok(FileRun {
        lines: host.lines,
        outcome,
    })
}

/// Result of running a Yaoyan file from the ramfs.
pub struct FileRun {
    pub lines: Vec<String>,
    pub outcome: RunOutcome,
}

/// Compiles and runs one Yaoyan file, resolving its imports through the ramfs.
pub fn run_path(path: &str) -> Result<FileRun, String> {
    let source = read_source(path)?;
    let full = normalise(path);
    let mut loader = VfsLoader;
    let program = compile(&full, &source, &mut loader).map_err(|error| error.to_string())?;
    let mut host = KernelHost { lines: Vec::new() };
    let outcome = Vm::new(program)
        .run(&mut host)
        .map_err(|error| error.to_string())?;
    Ok(FileRun {
        lines: host.lines,
        outcome,
    })
}

/// Facts the boot log reports after the Yaoyan self-check.
pub struct Summary {
    pub file_lines: usize,
    pub file_steps: u64,
    pub file_status: i64,
    pub container_bytes: usize,
    pub read_bytes: usize,
    pub repl_runs: usize,
    pub repl_output: String,
    pub saved_bytes: usize,
}

/// Compiles the demo, encodes it as a bytecode container, decodes that
/// container and runs the decoded image. This proves the bytes the `yaoc`
/// compiler writes are the same bytes this kernel executes.
fn container_round_trip(path: &str) -> Result<usize, String> {
    let source = read_source(path)?;
    let full = normalise(path);
    let mut loader = VfsLoader;
    let program = compile(&full, &source, &mut loader).map_err(|error| error.to_string())?;
    let bytes = encode(&program).map_err(|error| error.to_string())?;
    let decoded = decode(&bytes).map_err(|error| error.to_string())?;
    if decoded.code != program.code
        || decoded.constants != program.constants
        || decoded.globals != program.globals
        || decoded.entry != program.entry
    {
        return Err(String::from("yaoyan container round trip changed the program"));
    }
    let mut host = KernelHost { lines: Vec::new() };
    let outcome = Vm::new(decoded)
        .run(&mut host)
        .map_err(|error| error.to_string())?;
    if host.lines.len() != 1 || host.lines[0] != "总计 十二 基数 四十" {
        return Err(format!(
            "yaoyan container program printed {:?}",
            host.lines
        ));
    }
    if outcome.status != 0 {
        return Err(format!(
            "yaoyan container program exited {}",
            outcome.status
        ));
    }
    Ok(bytes.len())
}

/// Runs the shipped sample programs and a terminal REPL session, then verifies
/// both produced the expected output. Any mismatch is fatal.
pub fn boot_check() -> Result<Summary, String> {
    let file = run_path("/apps/演示.爻文")?;
    if file.lines.len() != 1 || file.lines[0] != "总计 十二 基数 四十" {
        return Err(format!("yaoyan demo program printed {:?}", file.lines));
    }
    let container_bytes = container_round_trip("/apps/演示.爻文")?;

    // `SYS_READ`/`SYS_ARG`: the program reads its own demo file through the VFS
    // and reports that the kernel supplies no arguments.
    let source_bytes = read_source("/apps/演示.爻文")?.len();
    let io = run_path("/apps/读入.爻文")?;
    let expected_read = format!("读入 {} 字节", number_text(source_bytes as i64));
    if io.lines.len() != 2 || io.lines[0] != expected_read || io.lines[1] != "无参数" {
        return Err(format!("yaoyan io program printed {:?}", io.lines));
    }

    let repl = crate::apps::yaoyan_repl_demo().map_err(String::from)?;
    if repl.runs != 1 {
        return Err(format!("yaoyan repl ran {} programs", repl.runs));
    }
    if repl.output.as_str() != "阶乘 一百二十" {
        return Err(format!("yaoyan repl output was {:?}", repl.output.as_str()));
    }

    let saved = read_source(SAMPLE_SAVE)?.len();
    if saved == 0 {
        return Err(String::from("yaoyan editor saved an empty file"));
    }

    Ok(Summary {
        file_lines: file.lines.len(),
        file_steps: file.outcome.steps,
        file_status: file.outcome.status,
        container_bytes,
        read_bytes: source_bytes,
        repl_runs: repl.runs,
        repl_output: repl.output.as_str().to_string(),
        saved_bytes: saved,
    })
}
