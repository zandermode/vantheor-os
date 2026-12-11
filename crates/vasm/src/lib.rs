//! A small x86-64 assembler and static ELF64 linker written from scratch.
//!
//! The kernel is built by `rustc`, so this toolkit is not part of that path: it
//! exists so that programs written in the repository's own C subset can become
//! native ELF images without a GNU toolchain, and so that the encodings are
//! covered by tests instead of trusted.
//!
//! The subset is stated rather than implied:
//!
//! * sections `.text`, `.rodata` and `.data`, labels, `.global` and the
//!   directives `.byte`, `.quad`, `.ascii`, `.string`;
//! * 64-bit integer arithmetic, comparisons, `setcc`, `push`/`pop`, `lea`
//!   against a label, `mov` between registers, from a 32-bit immediate, to and
//!   from `[base+disp]`, `movzx` of `al` and of `[base+index]`, unconditional
//!   and conditional jumps, `call`, `ret` and `int`;
//! * no floating point, no SSE, no segment prefixes, and no relocations other
//!   than a 32-bit PC-relative reference and an absolute 64-bit pointer.
//!
//! Linking places `.text` at [`TEXT_BASE`] with read+execute, `.rodata` with
//! read-only and `.data` with read+write, each on its own page, and writes the
//! three `PT_LOAD` entries the kernel's loader understands.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Address `.text` is linked at; the kernel maps user images here
/// (`memory::USER_BASE`, the base of the 2 MiB user window).
pub const TEXT_BASE: u64 = 0x0000_0080_0000_0000;
const PAGE: u64 = 4096;

/// A parse or link failure with the source line that caused it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub message: &'static str,
}

impl Error {
    const fn new(line: usize, message: &'static str) -> Self {
        Self { line, message }
    }

    /// Renders the failure the way `kernel/build.rs` reports it.
    pub fn text(&self) -> String {
        format!("line {}: {}", self.line, self.message)
    }
}

impl core::fmt::Debug for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(&self.text())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Text,
    Rodata,
    Data,
}

/// One pending reference that only the link step can resolve.
struct Fixup {
    name: String,
    section: Section,
    offset: usize,
    relative: bool,
}

/// One assembled module: section bytes, defined labels and pending fixups.
pub struct Program {
    text: Vec<u8>,
    rodata: Vec<u8>,
    data: Vec<u8>,
    labels: Vec<(String, Section, usize)>,
    globals: Vec<String>,
    fixups: Vec<Fixup>,
}

impl Program {
    /// Bytes emitted for `.text`.
    pub fn text_len(&self) -> usize {
        self.text.len()
    }

    /// Labels the module defines, in declaration order.
    pub fn label_count(&self) -> usize {
        self.labels.len()
    }

    /// Whether `.global` named the label.
    pub fn is_global(&self, name: &str) -> bool {
        self.globals.iter().any(|candidate| candidate == name)
    }
}

/// A linked image ready for the kernel's ELF loader.
pub struct Image {
    pub bytes: Vec<u8>,
    pub entry: u64,
    pub text: u64,
    pub rodata: u64,
    pub data: u64,
    pub text_len: usize,
    pub rodata_len: usize,
    pub data_len: usize,
}

fn register(name: &str) -> Option<u8> {
    const NAMES: [&str; 16] = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    NAMES.iter().position(|candidate| *candidate == name).map(|index| index as u8)
}

/// A 64-bit integer literal in decimal or `0x` hexadecimal.
fn immediate(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let value = match digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16).ok()?,
        None => digits.parse::<i64>().ok()?,
    };
    Some(if negative { -value } else { value })
}

/// A `[base + index + disp]` memory operand.
struct Memory {
    base: u8,
    index: Option<u8>,
    disp: i32,
}

fn memory(text: &str) -> Option<Memory> {
    let inner = text.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
    let mut base = None;
    let mut index = None;
    let mut disp = 0i32;
    let mut sign = 1i32;
    let mut rest = inner;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('+') {
            sign = 1;
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix('-') {
            sign = -1;
            rest = after;
            continue;
        }
        let end = rest.find(['+', '-']).unwrap_or(rest.len());
        let term = rest[..end].trim();
        rest = &rest[end..];
        if let Some(code) = register(term) {
            if base.is_none() {
                base = Some(code);
            } else if index.is_none() {
                index = Some(code);
            } else {
                return None;
            }
        } else {
            disp = disp.wrapping_add(sign.wrapping_mul(immediate(term)? as i32));
        }
        sign = 1;
    }
    Some(Memory {
        base: base?,
        index,
        disp,
    })
}

/// ModRM with `mod = 00` (register direct plus SIB).
fn modrm_direct(reg: u8, rm: u8) -> u8 {
    0xc0 | (reg << 3) | rm
}

/// ModRM with `mod = 10` (32-bit displacement) over a SIB byte.
fn modrm_disp32(reg: u8) -> u8 {
    0x80 | (reg << 3) | 4
}

fn sib(base: u8, index: Option<u8>) -> u8 {
    (index.unwrap_or(4) << 3) | base
}

fn expect(line: usize, operands: &[&str], count: usize) -> Result<(), Error> {
    if operands.len() == count {
        Ok(())
    } else {
        Err(Error::new(line, "wrong number of operands"))
    }
}

struct Builder {
    program: Program,
    section: Section,
    line: usize,
}

impl Builder {
    fn current(&mut self) -> &mut Vec<u8> {
        match self.section {
            Section::Text => &mut self.program.text,
            Section::Rodata => &mut self.program.rodata,
            Section::Data => &mut self.program.data,
        }
    }

    fn emit(&mut self, bytes: &[u8]) {
        self.current().extend_from_slice(bytes);
    }

    fn offset(&mut self) -> usize {
        self.current().len()
    }

    fn error(&self, message: &'static str) -> Error {
        Error::new(self.line, message)
    }

    fn label(&mut self, name: &str) -> Result<(), Error> {
        if self.program.labels.iter().any(|(known, _, _)| known == name) {
            return Err(self.error("duplicate label"));
        }
        let offset = self.offset();
        let section = self.section;
        self.program.labels.push((name.to_string(), section, offset));
        Ok(())
    }

    fn fixup(&mut self, name: &str, offset: usize, relative: bool) {
        self.program.fixups.push(Fixup {
            name: name.to_string(),
            section: self.section,
            offset,
            relative,
        });
    }

    fn string_bytes(&mut self, text: &str) -> Result<Vec<u8>, Error> {
        let body = text
            .trim()
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .ok_or_else(|| self.error("string literal is not terminated"))?;
        let mut out = Vec::with_capacity(body.len());
        let mut escaped = false;
        for character in body.bytes() {
            if escaped {
                out.push(match character {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'0' => 0,
                    b'\\' => b'\\',
                    b'"' => b'"',
                    _ => return Err(self.error("unknown string escape")),
                });
                escaped = false;
            } else if character == b'\\' {
                escaped = true;
            } else {
                out.push(character);
            }
        }
        if escaped {
            return Err(self.error("string escape at end of line"));
        }
        Ok(out)
    }

    fn instruction(&mut self, mnemonic: &str, operands: &[&str]) -> Result<(), Error> {
        let line = self.line;
        match mnemonic {
            "push" | "pop" => {
                expect(line, operands, 1)?;
                let code = register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
                self.emit(&[if mnemonic == "push" { 0x50 } else { 0x58 } + code]);
            }
            "ret" => {
                expect(line, operands, 0)?;
                self.emit(&[0xc3]);
            }
            "cqo" => {
                expect(line, operands, 0)?;
                self.emit(&[0x48, 0x99]);
            }
            "int" => {
                expect(line, operands, 1)?;
                let number = immediate(operands[0]).ok_or_else(|| self.error("expected a number"))?;
                self.emit(&[0xcd, number as u8]);
            }
            "neg" | "not" => {
                expect(line, operands, 1)?;
                let code = register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
                let group = if mnemonic == "neg" { 3 } else { 2 };
                self.emit(&[0x48, 0xf7, modrm_direct(group, code)]);
            }
            "idiv" => {
                expect(line, operands, 1)?;
                let code = register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
                self.emit(&[0x48, 0xf7, modrm_direct(7, code)]);
            }
            "imul" => {
                expect(line, operands, 2)?;
                let destination =
                    register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
                let source = register(operands[1]).ok_or_else(|| self.error("expected a register"))?;
                self.emit(&[0x48, 0x0f, 0xaf, modrm_direct(destination, source)]);
            }
            "mov" => return self.mov(operands),
            "movzx" => return self.movzx(operands),
            "lea" => {
                expect(line, operands, 2)?;
                let destination =
                    register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
                let name = operands[1].trim();
                self.emit(&[0x48, 0x8d, (destination << 3) | 5, 0, 0, 0, 0]);
                let offset = self.offset() - 4;
                self.fixup(name, offset, true);
            }
            "call" | "jmp" | "je" | "jz" | "jne" | "jnz" | "jl" | "jle" | "jg" | "jge" => {
                expect(line, operands, 1)?;
                let name = operands[0].trim();
                if name.is_empty() {
                    return Err(self.error("expected a label"));
                }
                match mnemonic {
                    "call" => self.emit(&[0xe8, 0, 0, 0, 0]),
                    "jmp" => self.emit(&[0xe9, 0, 0, 0, 0]),
                    _ => {
                        let condition = match mnemonic {
                            "je" | "jz" => 4,
                            "jne" | "jnz" => 5,
                            "jl" => 12,
                            "jge" => 13,
                            "jle" => 14,
                            _ => 15,
                        };
                        self.emit(&[0x0f, 0x80 + condition, 0, 0, 0, 0]);
                    }
                }
                let offset = self.offset() - 4;
                self.fixup(name, offset, true);
            }
            "sete" | "setne" | "setl" | "setle" | "setg" | "setge" => {
                expect(line, operands, 1)?;
                if operands[0].trim() != "al" {
                    return Err(self.error("setcc only supports al"));
                }
                let condition = match mnemonic {
                    "sete" => 4,
                    "setne" => 5,
                    "setl" => 12,
                    "setge" => 13,
                    "setle" => 14,
                    _ => 15,
                };
                self.emit(&[0x0f, 0x90 + condition, 0xc0]);
            }
            "add" | "sub" | "and" | "or" | "xor" | "cmp" | "test" => {
                return self.arithmetic(mnemonic, operands)
            }
            _ => return Err(self.error("unknown instruction")),
        }
        Ok(())
    }

    fn arithmetic(&mut self, mnemonic: &str, operands: &[&str]) -> Result<(), Error> {
        expect(self.line, operands, 2)?;
        let destination = register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
        if let Some(source) = register(operands[1]) {
            let opcode = match mnemonic {
                "add" => 0x01,
                "or" => 0x09,
                "and" => 0x21,
                "sub" => 0x29,
                "xor" => 0x31,
                "cmp" => 0x39,
                _ => 0x85,
            };
            self.emit(&[0x48, opcode, modrm_direct(source, destination)]);
            return Ok(());
        }
        let value =
            immediate(operands[1]).ok_or_else(|| self.error("expected a register or number"))?;
        let group = match mnemonic {
            "add" => 0,
            "or" => 1,
            "and" => 4,
            "sub" => 5,
            "xor" => 6,
            _ => 7,
        };
        self.emit(&[0x48, 0x81, modrm_direct(group, destination)]);
        self.emit(&(value as i32).to_le_bytes());
        Ok(())
    }

    fn mov(&mut self, operands: &[&str]) -> Result<(), Error> {
        expect(self.line, operands, 2)?;
        let destination_text = operands[0].trim();
        let source_text = operands[1].trim();
        if let Some(destination) = register(destination_text) {
            if let Some(source) = register(source_text) {
                self.emit(&[0x48, 0x89, modrm_direct(source, destination)]);
                return Ok(());
            }
            if let Some(address) = memory(source_text) {
                return self.load(destination, &address);
            }
            let value = immediate(source_text)
                .ok_or_else(|| self.error("expected a register, number or [base+disp]"))?;
            self.emit(&[0x48, 0xc7, modrm_direct(0, destination)]);
            self.emit(&(value as i32).to_le_bytes());
            return Ok(());
        }
        let address =
            memory(destination_text).ok_or_else(|| self.error("expected a register or [base+disp]"))?;
        if address.index.is_some() {
            return Err(self.error("store only supports [base+disp]"));
        }
        let source = register(source_text).ok_or_else(|| self.error("expected a register"))?;
        self.emit(&[0x48, 0x89, modrm_disp32(source)]);
        self.emit(&[sib(address.base, None)]);
        self.emit(&address.disp.to_le_bytes());
        Ok(())
    }

    fn load(&mut self, destination: u8, address: &Memory) -> Result<(), Error> {
        match address.index {
            Some(index) => {
                if address.disp != 0 || matches!(address.base, 4 | 5) {
                    return Err(self.error("indexed load only supports [base+index]"));
                }
                self.emit(&[0x48, 0x8b, (destination << 3) | 4]);
                self.emit(&[sib(address.base, Some(index))]);
            }
            None => {
                self.emit(&[0x48, 0x8b, modrm_disp32(destination)]);
                self.emit(&[sib(address.base, None)]);
                self.emit(&address.disp.to_le_bytes());
            }
        }
        Ok(())
    }

    fn movzx(&mut self, operands: &[&str]) -> Result<(), Error> {
        expect(self.line, operands, 2)?;
        let destination = register(operands[0]).ok_or_else(|| self.error("expected a register"))?;
        let source = operands[1].trim();
        if source == "al" {
            self.emit(&[0x48, 0x0f, 0xb6, modrm_direct(destination, 0)]);
            return Ok(());
        }
        let inner = source
            .strip_prefix("byte ")
            .ok_or_else(|| self.error("movzx expects `al` or `byte [base+index]`"))?
            .trim();
        let address = memory(inner).ok_or_else(|| self.error("movzx expects a memory operand"))?;
        let index = address
            .index
            .ok_or_else(|| self.error("movzx expects [base+index]"))?;
        if address.disp != 0 || matches!(address.base, 4 | 5) {
            return Err(self.error("movzx only supports [base+index]"));
        }
        self.emit(&[0x0f, 0xb6, (destination << 3) | 4]);
        self.emit(&[sib(address.base, Some(index))]);
        Ok(())
    }

    fn directive(&mut self, text: &str) -> Result<(), Error> {
        let (name, rest) = match text.split_once(char::is_whitespace) {
            Some((name, rest)) => (name, rest.trim()),
            None => (text, ""),
        };
        match name {
            "text" => self.section = Section::Text,
            "rodata" => self.section = Section::Rodata,
            "data" => self.section = Section::Data,
            "global" => {
                if rest.is_empty() {
                    return Err(self.error(".global needs a name"));
                }
                self.program.globals.push(rest.to_string());
            }
            "byte" => {
                for part in split_operands(rest) {
                    let value = immediate(part).ok_or_else(|| self.error("expected a number"))?;
                    self.emit(&[value as u8]);
                }
            }
            "quad" => {
                for part in split_operands(rest) {
                    match immediate(part) {
                        Some(value) => self.emit(&(value as u64).to_le_bytes()),
                        None => {
                            self.emit(&[0u8; 8]);
                            let offset = self.offset() - 8;
                            self.fixup(part, offset, false);
                        }
                    }
                }
            }
            "ascii" | "string" => {
                let bytes = self.string_bytes(rest)?;
                self.emit(&bytes);
                if name == "string" {
                    self.emit(&[0]);
                }
            }
            _ => return Err(self.error("unknown directive")),
        }
        Ok(())
    }
}

fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    for (index, character) in line.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ';' | '#' if !quoted => return &line[..index],
            _ => {}
        }
    }
    line
}

fn split_operands(text: &str) -> Vec<&str> {
    let mut operands = Vec::new();
    if text.trim().is_empty() {
        return operands;
    }
    let mut depth = 0i32;
    let mut quoted = false;
    let mut start = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '"' => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                operands.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    operands.push(text[start..].trim());
    operands
}

/// Parses one module. The input is line oriented; `;` starts a comment.
pub fn assemble(source: &str) -> Result<Program, Error> {
    let mut builder = Builder {
        program: Program {
            text: Vec::new(),
            rodata: Vec::new(),
            data: Vec::new(),
            labels: Vec::new(),
            globals: Vec::new(),
            fixups: Vec::new(),
        },
        section: Section::Text,
        line: 0,
    };
    for (index, raw) in source.lines().enumerate() {
        builder.line = index + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_suffix(':') {
            let name = name.trim();
            if name.is_empty() || name.contains(char::is_whitespace) {
                return Err(builder.error("malformed label"));
            }
            builder.label(name)?;
            continue;
        }
        if let Some(directive) = line.strip_prefix('.') {
            builder.directive(directive)?;
            continue;
        }
        let (mnemonic, rest) = match line.split_once(char::is_whitespace) {
            Some((mnemonic, rest)) => (mnemonic, rest),
            None => (line, ""),
        };
        let operands = split_operands(rest);
        builder.instruction(mnemonic, &operands)?;
    }
    Ok(builder.program)
}

fn align_up(value: u64, alignment: u64) -> u64 {
    (value + alignment - 1) & !(alignment - 1)
}

fn section_address(program: &Program, section: Section) -> u64 {
    match section {
        Section::Text => TEXT_BASE,
        Section::Rodata => align_up(TEXT_BASE + program.text.len() as u64, PAGE),
        Section::Data => {
            let rodata = align_up(TEXT_BASE + program.text.len() as u64, PAGE);
            align_up(rodata + program.rodata.len() as u64, PAGE)
        }
    }
}

/// Resolves every fixup and emits the ELF64 image.
pub fn link(program: &Program, entry: &str) -> Result<Image, Error> {
    let entry_index = program
        .labels
        .iter()
        .position(|(name, _, _)| name == entry)
        .ok_or(Error::new(0, "entry symbol is not defined"))?;
    let mut addresses = Vec::with_capacity(program.labels.len());
    for (_, section, offset) in &program.labels {
        addresses.push(section_address(program, *section) + *offset as u64);
    }
    let entry_address = addresses[entry_index];

    let mut text = program.text.clone();
    let mut rodata = program.rodata.clone();
    let mut data = program.data.clone();
    for fixup in &program.fixups {
        let index = program
            .labels
            .iter()
            .position(|(name, _, _)| *name == fixup.name)
            .ok_or(Error::new(0, "undefined label"))?;
        let target = addresses[index];
        let base = section_address(program, fixup.section);
        let slot = match fixup.section {
            Section::Text => &mut text,
            Section::Rodata => &mut rodata,
            Section::Data => &mut data,
        };
        if fixup.relative {
            let next = base + fixup.offset as u64 + 4;
            let delta = target as i64 - next as i64;
            if delta < i32::MIN as i64 || delta > i32::MAX as i64 {
                return Err(Error::new(0, "branch target is out of range"));
            }
            slot[fixup.offset..fixup.offset + 4].copy_from_slice(&(delta as i32).to_le_bytes());
        } else {
            slot[fixup.offset..fixup.offset + 8].copy_from_slice(&target.to_le_bytes());
        }
    }

    let text_offset = PAGE as usize;
    let rodata_offset = text_offset + align_up(text.len() as u64, PAGE) as usize;
    let data_offset = rodata_offset + align_up(rodata.len() as u64, PAGE) as usize;
    let mut image = alloc::vec![0u8; data_offset + data.len()];
    image[text_offset..text_offset + text.len()].copy_from_slice(&text);
    image[rodata_offset..rodata_offset + rodata.len()].copy_from_slice(&rodata);
    image[data_offset..data_offset + data.len()].copy_from_slice(&data);

    image[0..4].copy_from_slice(b"\x7fELF");
    image[4] = 2; // ELFCLASS64
    image[5] = 1; // ELFDATA2LSB
    image[6] = 1; // EV_CURRENT
    image[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    image[18..20].copy_from_slice(&0x3eu16.to_le_bytes()); // EM_X86_64
    image[20..24].copy_from_slice(&1u32.to_le_bytes());
    image[24..32].copy_from_slice(&entry_address.to_le_bytes());
    image[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    image[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    image[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize

    let text_address = TEXT_BASE;
    let rodata_address = align_up(text_address + text.len() as u64, PAGE);
    let data_address = align_up(rodata_address + rodata.len() as u64, PAGE);
    // An empty section gets no program header: the loader refuses a `PT_LOAD`
    // whose memory size is zero, so the count follows the content.
    let mut segments: Vec<(u32, usize, u64, usize)> = Vec::with_capacity(3);
    if !text.is_empty() {
        segments.push((5, text_offset, text_address, text.len()));
    }
    if !rodata.is_empty() {
        segments.push((4, rodata_offset, rodata_address, rodata.len()));
    }
    if !data.is_empty() {
        segments.push((6, data_offset, data_address, data.len()));
    }
    image[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());
    for (index, (flags, offset, address, length)) in segments.iter().enumerate() {
        let at = 64 + index * 56;
        image[at..at + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        image[at + 4..at + 8].copy_from_slice(&flags.to_le_bytes());
        image[at + 8..at + 16].copy_from_slice(&(*offset as u64).to_le_bytes());
        image[at + 16..at + 24].copy_from_slice(&address.to_le_bytes());
        image[at + 24..at + 32].copy_from_slice(&address.to_le_bytes());
        image[at + 32..at + 40].copy_from_slice(&(*length as u64).to_le_bytes());
        // `.bss` does not exist in this subset, so filesz equals memsz.
        image[at + 40..at + 48].copy_from_slice(&(*length as u64).to_le_bytes());
        image[at + 48..at + 56].copy_from_slice(&PAGE.to_le_bytes());
    }

    Ok(Image {
        bytes: image,
        entry: entry_address,
        text: text_address,
        rodata: rodata_address,
        data: data_address,
        text_len: text.len(),
        rodata_len: rodata.len(),
        data_len: data.len(),
    })
}

/// Assembles and links in one step.
pub fn compile(source: &str, entry: &str) -> Result<Image, Error> {
    let program = assemble(source)?;
    link(&program, entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        let mut text = String::new();
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        text
    }

    fn text_of(source: &str) -> Vec<u8> {
        assemble(source).unwrap().text.clone()
    }

    #[test]
    fn mov_encodes_the_documented_forms() {
        let text = text_of("mov rax, 1\nmov rbx, rax\nmov rax, rbx\n");
        assert_eq!(hex(&text), "48c7c0010000004889c34889d8");
    }

    #[test]
    fn arithmetic_and_comparison_use_rex_w() {
        let text = text_of("add rax, rcx\nsub rcx, rax\ncmp rcx, rax\n");
        assert_eq!(hex(&text), "4801c84829c14839c1");
    }

    #[test]
    fn stack_loads_and_stores_carry_a_disp32() {
        let text = text_of("mov rax, [rbp-8]\nmov [rbp-16], rsi\n");
        assert_eq!(hex(&text), "488b8425f8ffffff4889b425f0ffffff");
    }

    #[test]
    fn byte_indexing_is_a_movzx_over_a_sib() {
        let text = text_of("movzx rax, byte [rax+rcx]\n");
        assert_eq!(hex(&text), "0fb60408");
    }

    #[test]
    fn string_directive_supports_escapes() {
        let program = assemble(".rodata\n.string \"a\\nb\\0\"\n").unwrap();
        assert_eq!(&program.rodata[..], b"a\nb\0\0");
    }

    #[test]
    fn forward_labels_resolve_and_text_is_linked_at_the_base() {
        let source = ".text\n.global _start\n_start:\n    call work\n    ret\nwork:\n    ret\n";
        let image = compile(source, "_start").unwrap();
        assert_eq!(image.entry, TEXT_BASE);
        let call = &image.bytes[0x1000..0x1005];
        assert_eq!(call[0], 0xe8);
        let delta = i32::from_le_bytes([call[1], call[2], call[3], call[4]]);
        assert_eq!(delta, 1);
    }

    #[test]
    fn undefined_labels_are_refused() {
        let error = compile(".text\n_start:\n    call nowhere\n", "_start").err().unwrap();
        assert_eq!(error.message, "undefined label");
    }

    #[test]
    fn duplicate_labels_are_refused() {
        let error = assemble(".text\n_start:\n_start:\n").err().unwrap();
        assert_eq!(error.message, "duplicate label");
        assert_eq!(error.line, 3);
    }

    #[test]
    fn a_missing_entry_is_refused() {
        let error = compile(".text\n_start:\n    ret\n", "_begin").err().unwrap();
        assert_eq!(error.message, "entry symbol is not defined");
    }

    #[test]
    fn rodata_and_data_get_their_own_pages_and_hold_resolved_addresses() {
        let source = ".text\n_start:\n    lea rax, message\n    ret\n\
                      .rodata\nmessage:\n    .string \"hi\"\n.data\nglob:\n    .quad message\n";
        let image = compile(source, "_start").unwrap();
        assert_eq!(image.text, TEXT_BASE);
        assert_eq!(image.rodata, align_up(TEXT_BASE + image.text_len as u64, PAGE));
        assert_eq!(image.data, align_up(image.rodata + image.rodata_len as u64, PAGE));
        let lea = &image.bytes[0x1000..0x1007];
        assert_eq!(lea[0..3], [0x48, 0x8d, 0x05]);
        let delta = i32::from_le_bytes([lea[3], lea[4], lea[5], lea[6]]);
        assert_eq!(TEXT_BASE as i64 + 7 + delta as i64, image.rodata as i64);
        // `.data` is the tail of the file, and its `.quad` holds the address.
        let quad = &image.bytes[image.bytes.len() - 8..];
        assert_eq!(u64::from_le_bytes(quad.try_into().unwrap()), image.rodata);
    }

    #[test]
    fn elf_header_describes_the_non_empty_segments() {
        let source = ".text\n_start:\n    lea rax, text\n    ret\n\
                      .rodata\ntext:\n    .string \"hi\"\n.data\nnumber:\n    .quad 7\n";
        let image = compile(source, "_start").unwrap();
        assert_eq!(&image.bytes[0..4], b"\x7fELF");
        assert_eq!(image.bytes[4], 2);
        assert_eq!(u16::from_le_bytes([image.bytes[18], image.bytes[19]]), 0x3e);
        assert_eq!(u16::from_le_bytes([image.bytes[56], image.bytes[57]]), 3);
        for index in 0..3 {
            let at = 64 + index * 56;
            assert_eq!(u32::from_le_bytes(image.bytes[at..at + 4].try_into().unwrap()), 1);
            let offset = u64::from_le_bytes(image.bytes[at + 8..at + 16].try_into().unwrap());
            let address = u64::from_le_bytes(image.bytes[at + 16..at + 24].try_into().unwrap());
            let memsz = u64::from_le_bytes(image.bytes[at + 40..at + 48].try_into().unwrap());
            assert_eq!(offset % PAGE, address % PAGE);
            assert!(memsz > 0);
        }
        // An empty `.data` yields a single loadable segment.
        let image = compile(".text\n_start:\n    ret\n", "_start").unwrap();
        assert_eq!(u16::from_le_bytes([image.bytes[56], image.bytes[57]]), 1);
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        assert_eq!(hex(&text_of("; header\n\n.text ; section\n    ret ; done\n")), "c3");
    }

    #[test]
    fn globals_and_labels_are_counted() {
        let program = assemble(".text\n.global _start\n_start:\n    ret\nhelper:\n    ret\n").unwrap();
        assert_eq!(program.label_count(), 2);
        assert!(program.is_global("_start"));
        assert!(!program.is_global("helper"));
    }
}
