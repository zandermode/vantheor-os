//! Backend that turns Yaoyan bytecode into x86-64 machine code.
//!
//! The backend consumes the very [`Program`] the interpreter runs, so a program
//! is parsed and compiled once and can then be executed either by [`crate::Vm`]
//! or as native instructions. It covers the integer core of the language plus
//! the machine layer (`读内存`/`写内存`, `读端口`/`写端口`, `开中断`/`关中断`,
//! `装中断表`, `停机`).
//!
//! # Two lowerings
//!
//! A program that only ever computes with integers becomes self-contained
//! instructions. A program that mentions text, lists, records, errors or `未定`
//! gets a *value image*: every value operation is lowered to a call through the
//! runtime table from [`crate::runtime`], whose address [`Image::bind_runtime`]
//! patches in at load time on the same pattern as [`Image::bind_globals`].
//! String literals then come from the constant table the same binder points at,
//! and `空`/`未定` come from the table's fixed fields. Integer words are bare
//! `i64` in both lowerings, so the two agree on what an integer is.
//!
//! Emitted code touches only volatile registers (`rax`, `rcx`, `rdx`, `rsi`,
//! `rdi`, `r8`–`r11`) plus `rbp`, so it can be called from System V and Win64
//! code and from a boot loader without a register-saving prologue. Every
//! function keeps its locals at `[rbp - 8 * (slot + 1)]`; a caller pushes
//! arguments in source order, so parameter `i` of an `n`-parameter task arrives
//! at `[rbp + 16 + 8 * (n - 1 - i)]`. Module globals live at a base address
//! patched in by [`Image::bind_globals`]. Value images also reserve two scratch
//! words below the locals: one holds the record under construction, the other
//! the operand stack pointer across an aligned runtime call.
//!
//! In an integer image division follows the CPU: dividing by zero raises `#DE`,
//! exactly as hardware does. In a value image division goes through the runtime,
//! so it reports `除零` and unwinds to the nearest `试` block the way the
//! interpreter does.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::bytecode::{self, Program};
use crate::format::{opcode_name, operand_len};
use crate::runtime::{self, SLOT_ADD, SLOT_AND, SLOT_ARG, SLOT_BINARY, SLOT_BUFFER_TEXT,
    SLOT_BYTE_AT, SLOT_CHAR, SLOT_COMPARE, SLOT_EQ, SLOT_ERROR_IS, SLOT_ERROR_NEW,
    SLOT_ERROR_TEXT, SLOT_FIELD_ADD, SLOT_FIELD_GET, SLOT_FIELD_SET, SLOT_IS_NUMBER, SLOT_LEN,
    SLOT_LIST_GET, SLOT_LIST_JOIN, SLOT_LIST_NEW, SLOT_LIST_PUSH, SLOT_LIST_SET, SLOT_NE,
    SLOT_OR, SLOT_OUT, SLOT_PARSE_INT, SLOT_POP_HANDLER, SLOT_READ_FILE, SLOT_RECORD_NEW,
    SLOT_SET_HANDLER, SLOT_SLICE, SLOT_TICKS, SLOT_TO_TEXT, SLOT_TRIM, SLOT_UNARY};

/// Why a program cannot be turned into machine code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineError {
    /// Human-readable Chinese description.
    pub message: String,
}

impl MachineError {
    fn new(message: String) -> Self {
        Self { message }
    }
}

impl fmt::Display for MachineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl core::error::Error for MachineError {}

/// A flat x86-64 image: instructions, the entry offset and the global count.
#[derive(Clone, Debug, Default)]
pub struct Image {
    code: Vec<u8>,
    entry: usize,
    globals: usize,
    globals_sites: Vec<usize>,
    constants: Vec<String>,
    runtime_sites: Vec<usize>,
    runtime: bool,
}

impl Image {
    /// Machine code bytes.
    pub fn code(&self) -> &[u8] {
        &self.code
    }

    /// Offset of the entry function inside [`Image::code`].
    pub fn entry(&self) -> usize {
        self.entry
    }

    /// Number of 8-byte module globals the code expects.
    pub fn globals(&self) -> usize {
        self.globals
    }

    /// String constants the code reads through the runtime constant table.
    pub fn constants(&self) -> &[String] {
        &self.constants
    }

    /// Whether the code calls [`crate::runtime`] and therefore needs a bound
    /// value runtime before it can run.
    pub fn needs_runtime(&self) -> bool {
        self.runtime
    }

    /// Number of runtime call sites, for boot reporting.
    pub fn runtime_calls(&self) -> usize {
        self.runtime_sites.len()
    }

    /// Writes the address of the globals block into every global access.
    ///
    /// The code is position independent apart from this one value, which the
    /// caller knows only after the final memory layout is fixed.
    pub fn bind_globals(&mut self, base: u64) {
        for site in &self.globals_sites {
            self.code[*site..*site + 8].copy_from_slice(&base.to_le_bytes());
        }
    }

    /// Writes the address of a [`crate::runtime::RuntimeAbi`] into every call.
    ///
    /// Call it after [`crate::runtime::Runtime::prepare`] and
    /// [`crate::runtime::Runtime::abi_ptr`]; the constant table, the `空`/`未定`
    /// words and the function pointers all reach the code through this one
    /// address, so the image itself stays free of host pointers until load time.
    pub fn bind_runtime(&mut self, table: u64) {
        for site in &self.runtime_sites {
            self.code[*site..*site + 8].copy_from_slice(&table.to_le_bytes());
        }
    }
}

/// Compiles a linked program into x86-64 machine code.
pub fn compile(program: &Program) -> Result<Image, MachineError> {
    let runtime = needs_runtime(program);
    let mut generator = Generator {
        program,
        code: Vec::new(),
        offsets: Vec::new(),
        calls: Vec::new(),
        globals_sites: Vec::new(),
        runtime_sites: Vec::new(),
        handlers: Vec::new(),
        runtime,
        scratch_value: 0,
        scratch_rsp: 0,
    };
    generator.offsets.resize(program.functions.len(), None);

    // Functions are emitted in bytecode order so each one's body ends where the
    // next one begins.
    let mut order: Vec<u32> = (0..program.functions.len() as u32).collect();
    order.sort_by_key(|index| program.functions[*index as usize].entry);
    for (position, index) in order.iter().enumerate() {
        let start = program.functions[*index as usize].entry as usize;
        let end = order
            .get(position + 1)
            .map(|next| program.functions[*next as usize].entry as usize)
            .unwrap_or(program.code.len());
        generator.emit_function(*index, start, end)?;
    }

    for (site, index) in generator.calls.clone() {
        let target = generator.offsets[index as usize].ok_or_else(|| {
            MachineError::new(format!(
                "做法 `{}` 没有被生成",
                program.functions[index as usize].name
            ))
        })?;
        generator.write_relative(site, target);
    }

    let entry = generator.offsets[program.entry as usize].ok_or_else(|| {
        MachineError::new(format!(
            "入口做法 `{}` 没有被生成",
            program.functions[program.entry as usize].name
        ))
    })?;
    Ok(Image {
        code: generator.code,
        entry,
        globals: program.globals,
        globals_sites: generator.globals_sites,
        constants: program.constants.clone(),
        runtime_sites: generator.runtime_sites,
        runtime,
    })
}

/// Whether lowering this program needs the value runtime.
///
/// The integer core of the language is self-contained: with no operation that
/// can produce a text, list, record, error or `未定` value, no value word other
/// than a bare integer can exist, so the native instructions are complete on
/// their own.
fn needs_runtime(program: &Program) -> bool {
    let mut cursor = 0;
    while cursor < program.code.len() {
        let opcode = program.code[cursor];
        cursor += 1;
        match operand_len(opcode) {
            Some(length) => cursor += length,
            None => break,
        }
        if matches!(
            opcode,
            bytecode::PUSH_STR
                | bytecode::SAY
                | bytecode::TO_TEXT
                | bytecode::TICKS
                | bytecode::LIST_NEW
                | bytecode::LIST_PUSH
                | bytecode::LIST_GET
                | bytecode::LIST_SET
                | bytecode::LIST_JOIN
                | bytecode::BYTE_AT
                | bytecode::SLICE
                | bytecode::CHAR
                | bytecode::PARSE_INT
                | bytecode::LEN
                | bytecode::READ_FILE
                | bytecode::ARG
                | bytecode::PUSH_UNSURE
                | bytecode::IS_NUMBER
                | bytecode::BUFFER_TEXT
                | bytecode::RECORD_NEW
                | bytecode::FIELD_GET
                | bytecode::FIELD_SET
                | bytecode::ERROR_NEW
                | bytecode::ERROR_IS
                | bytecode::ERROR_TEXT
                | bytecode::SET_HANDLER
                | bytecode::POP_HANDLER
        ) {
            return true;
        }
    }
    false
}

struct Generator<'a> {
    program: &'a Program,
    code: Vec<u8>,
    offsets: Vec<Option<usize>>,
    calls: Vec<(usize, u32)>,
    globals_sites: Vec<usize>,
    runtime_sites: Vec<usize>,
    handlers: Vec<(usize, usize)>,
    runtime: bool,
    /// `[rbp - scratch_value]` holds the record under construction.
    scratch_value: u32,
    /// `[rbp - scratch_rsp]` holds the operand stack pointer across a call.
    scratch_rsp: u32,
}

impl Generator<'_> {
    fn emit_function(&mut self, index: u32, start: usize, end: usize) -> Result<(), MachineError> {
        let code = self.program;
        let function = &code.functions[index as usize];
        self.offsets[index as usize] = Some(self.code.len());

        // push rbp; mov rbp, rsp
        self.bytes(&[0x55, 0x48, 0x89, 0xe5]);
        let slots = function.slots.max(function.params) as u64;
        let frame = if self.runtime { slots + 2 } else { slots };
        if frame > 0 {
            // sub rsp, frame * 8
            self.bytes(&[0x48, 0x81, 0xec]);
            self.u32((frame * 8) as u32);
        }
        self.scratch_value = signed(8 * (slots + 1));
        self.scratch_rsp = signed(8 * (slots + 2));
        self.handlers.clear();
        for slot in 0..function.params {
            let incoming = 16 + 8 * (function.params - 1 - slot);
            // mov rax, [rbp + incoming]
            self.bytes(&[0x48, 0x8b, 0x85]);
            self.u32(incoming);
            // mov [rbp - 8 * (slot + 1)], rax
            self.bytes(&[0x48, 0x89, 0x85]);
            self.u32(signed(8 * (slot as u64 + 1)));
        }

        let mut jumps: Vec<(usize, usize)> = Vec::new();
        let mut mapping: Vec<(usize, usize)> = Vec::new();
        let mut cursor = start;
        while cursor < end {
            mapping.push((cursor, self.code.len()));
            let opcode = code.code[cursor];
            cursor += 1;
            let length = operand_len(opcode).ok_or_else(|| {
                self.unsupported(function.name.as_str(), cursor - 1, opcode)
            })?;
            let operands = &code.code[cursor..cursor + length];
            cursor += length;
            self.emit_instruction(opcode, operands, &mut jumps)?;
        }
        mapping.push((end, self.code.len()));

        // A returning frame drops the handlers it installed.
        self.trim_handlers();
        // mov rsp, rbp; pop rbp; ret
        self.epilogue();

        let handlers = core::mem::take(&mut self.handlers);
        for (site, target) in jumps.into_iter().chain(handlers) {
            let code_target = mapping
                .iter()
                .find(|(bytecode_offset, _)| *bytecode_offset == target)
                .map(|(_, code_offset)| *code_offset)
                .ok_or_else(|| {
                    MachineError::new(format!(
                        "做法 `{}` 的跳转目标 {} 不在本做法内",
                        function.name, target
                    ))
                })?;
            self.write_relative(site, code_target);
        }
        Ok(())
    }

    fn unsupported(&self, function: &str, offset: usize, opcode: u8) -> MachineError {
        MachineError::new(format!(
            "做法 `{function}` 的第 {offset} 字节用了机器后端暂不支持的 `{}`",
            opcode_name(opcode).unwrap_or("未知操作码")
        ))
    }

    fn emit_instruction(
        &mut self,
        opcode: u8,
        operands: &[u8],
        jumps: &mut Vec<(usize, usize)>,
    ) -> Result<(), MachineError> {
        match opcode {
            bytecode::PUSH_INT => {
                // mov rax, imm64; push rax
                self.bytes(&[0x48, 0xb8]);
                self.bytes(operands);
                self.byte(0x50);
            }
            bytecode::PUSH_UNIT => {
                if self.runtime {
                    self.table_load(16);
                    self.byte(0x50);
                } else {
                    // xor eax, eax; push rax
                    self.bytes(&[0x31, 0xc0, 0x50]);
                }
            }
            bytecode::LOAD => {
                let slot = u32::from_le_bytes(operands.try_into().unwrap()) as u64;
                // mov rax, [rbp - 8 * (slot + 1)]; push rax
                self.bytes(&[0x48, 0x8b, 0x85]);
                self.u32(signed(8 * (slot + 1)));
                self.byte(0x50);
            }
            bytecode::STORE => {
                let slot = u32::from_le_bytes(operands.try_into().unwrap()) as u64;
                // pop rax; mov [rbp - 8 * (slot + 1)], rax
                self.byte(0x58);
                self.bytes(&[0x48, 0x89, 0x85]);
                self.u32(signed(8 * (slot + 1)));
            }
            bytecode::LOAD_GLOBAL => {
                let slot = u32::from_le_bytes(operands.try_into().unwrap());
                self.globals_base();
                // mov rax, [r11 + 8 * slot]; push rax
                self.bytes(&[0x49, 0x8b, 0x83]);
                self.u32(8 * slot);
                self.byte(0x50);
            }
            bytecode::STORE_GLOBAL => {
                let slot = u32::from_le_bytes(operands.try_into().unwrap());
                // pop rax
                self.byte(0x58);
                self.globals_base();
                // mov [r11 + 8 * slot], rax
                self.bytes(&[0x49, 0x89, 0x83]);
                self.u32(8 * slot);
            }
            bytecode::POP => {
                self.byte(0x58);
            }
            bytecode::ADD | bytecode::SUB | bytecode::MUL | bytecode::BAND | bytecode::BOR
            | bytecode::BXOR => {
                if self.runtime {
                    if opcode == bytecode::ADD {
                        self.pop_into_rdx();
                        self.pop_into_rsi();
                        self.call_slot(SLOT_ADD, true);
                    } else {
                        self.binary_call(opcode);
                    }
                    return Ok(());
                }
                // pop rax; pop rcx; <op> rcx, rax; push rcx
                self.bytes(&[0x58, 0x59]);
                match opcode {
                    bytecode::ADD => self.bytes(&[0x48, 0x01, 0xc1]),
                    bytecode::SUB => self.bytes(&[0x48, 0x29, 0xc1]),
                    bytecode::MUL => self.bytes(&[0x48, 0x0f, 0xaf, 0xc8]),
                    bytecode::BAND => self.bytes(&[0x48, 0x21, 0xc1]),
                    bytecode::BOR => self.bytes(&[0x48, 0x09, 0xc1]),
                    _ => self.bytes(&[0x48, 0x31, 0xc1]),
                }
                self.byte(0x51);
            }
            bytecode::DIV | bytecode::MOD => {
                if self.runtime {
                    self.binary_call(opcode);
                    return Ok(());
                }
                // pop r8; pop rax; cqo; idiv r8; push rax|rdx
                self.bytes(&[0x41, 0x58, 0x58, 0x48, 0x99, 0x49, 0xf7, 0xf8]);
                self.byte(if opcode == bytecode::DIV { 0x50 } else { 0x52 });
            }
            bytecode::NEG => {
                if self.runtime {
                    self.unary_call(opcode);
                    return Ok(());
                }
                // pop rax; neg rax; push rax
                self.bytes(&[0x58, 0x48, 0xf7, 0xd8, 0x50]);
            }
            bytecode::BNOT => {
                if self.runtime {
                    self.unary_call(opcode);
                    return Ok(());
                }
                // pop rax; not rax; push rax
                self.bytes(&[0x58, 0x48, 0xf7, 0xd0, 0x50]);
            }
            bytecode::SHL | bytecode::SHR => {
                if self.runtime {
                    self.binary_call(opcode);
                    return Ok(());
                }
                // pop rax (count); pop rcx (value); xchg rax, rcx; <shift> rax, cl
                self.bytes(&[0x58, 0x59, 0x48, 0x91]);
                if opcode == bytecode::SHL {
                    self.bytes(&[0x48, 0xd3, 0xe0]);
                } else {
                    self.bytes(&[0x48, 0xd3, 0xf8]);
                }
                self.byte(0x50);
            }
            bytecode::EQ | bytecode::NE | bytecode::LT | bytecode::LE | bytecode::GT
            | bytecode::GE => {
                if self.runtime {
                    match opcode {
                        bytecode::EQ => {
                            self.pop_into_rdx();
                            self.pop_into_rsi();
                            self.call_slot(SLOT_EQ, true);
                        }
                        bytecode::NE => {
                            self.pop_into_rdx();
                            self.pop_into_rsi();
                            self.call_slot(SLOT_NE, true);
                        }
                        other => {
                            let which = match other {
                                bytecode::LT => 0,
                                bytecode::LE => 1,
                                bytecode::GT => 2,
                                _ => 3,
                            };
                            self.compare_call(which);
                        }
                    }
                    return Ok(());
                }
                // pop rax; pop rcx; cmp rcx, rax; setcc al; movzx eax, al; push rax
                self.bytes(&[0x58, 0x59, 0x48, 0x39, 0xc1]);
                let condition = match opcode {
                    bytecode::EQ => 0x94,
                    bytecode::NE => 0x95,
                    bytecode::LT => 0x9c,
                    bytecode::LE => 0x9e,
                    bytecode::GT => 0x9f,
                    _ => 0x9d,
                };
                self.bytes(&[0x0f, condition, 0xc0, 0x0f, 0xb6, 0xc0, 0x50]);
            }
            bytecode::NOT => {
                if self.runtime {
                    self.unary_call(opcode);
                    return Ok(());
                }
                // pop rax; test rax, rax; sete al; movzx eax, al; push rax
                self.bytes(&[0x58, 0x48, 0x85, 0xc0, 0x0f, 0x94, 0xc0, 0x0f, 0xb6, 0xc0, 0x50]);
            }
            bytecode::AND | bytecode::OR => {
                if self.runtime {
                    self.pop_into_rdx();
                    self.pop_into_rsi();
                    self.call_slot(
                        if opcode == bytecode::AND { SLOT_AND } else { SLOT_OR },
                        true,
                    );
                    return Ok(());
                }
                // pop rax; pop rcx; test rcx,rcx; setne cl; test rax,rax;
                // setne al; <and|or> al, cl; movzx eax, al; push rax
                self.bytes(&[0x58, 0x59, 0x48, 0x85, 0xc9, 0x0f, 0x95, 0xc1]);
                self.bytes(&[0x48, 0x85, 0xc0, 0x0f, 0x95, 0xc0]);
                if opcode == bytecode::AND {
                    self.bytes(&[0x20, 0xc8]);
                } else {
                    self.bytes(&[0x08, 0xc8]);
                }
                self.bytes(&[0x0f, 0xb6, 0xc0, 0x50]);
            }
            bytecode::JUMP => {
                let target = u32::from_le_bytes(operands.try_into().unwrap()) as usize;
                let site = self.jump32();
                jumps.push((site, target));
            }
            bytecode::JUMP_IF_FALSE => {
                let target = u32::from_le_bytes(operands.try_into().unwrap()) as usize;
                // pop rax; test rax, rax; jz rel32
                self.bytes(&[0x58, 0x48, 0x85, 0xc0]);
                let site = self.jcc32(0x84);
                jumps.push((site, target));
            }
            bytecode::CALL => {
                let callee = u32::from_le_bytes(operands.try_into().unwrap());
                self.byte(0xe8);
                let site = self.code.len();
                self.u32(0);
                self.calls.push((site, callee));
                let params = self.program.functions[callee as usize].params as u64 * 8;
                if params > 0 {
                    // add rsp, params * 8
                    self.bytes(&[0x48, 0x81, 0xc4]);
                    self.u32(params as u32);
                }
                // push rax
                self.byte(0x50);
            }
            bytecode::RETURN => {
                self.trim_handlers();
                // pop rax, then restore the caller's frame and return the value.
                self.byte(0x58);
                self.epilogue();
            }
            bytecode::EXIT => {
                self.trim_handlers();
                // The exit status becomes the return value of the entry task.
                self.byte(0x58);
                self.epilogue();
            }
            bytecode::HALT => {
                self.trim_handlers();
                // xor eax, eax
                self.bytes(&[0x31, 0xc0]);
                self.epilogue();
            }
            bytecode::MEM_READ => {
                // pop rax (width); pop rcx (address)
                self.bytes(&[0x58, 0x59]);
                self.cmp_eax(1);
                let one = self.jcc32(0x84);
                self.cmp_eax(2);
                let two = self.jcc32(0x84);
                self.cmp_eax(4);
                let four = self.jcc32(0x84);
                // mov rax, [rcx]
                self.bytes(&[0x48, 0x8b, 0x01]);
                let done = self.jump32();
                let here = self.code.len();
                self.patch(one, here);
                // movzx eax, byte [rcx]
                self.bytes(&[0x0f, 0xb6, 0x01]);
                let after_one = self.jump32();
                let here = self.code.len();
                self.patch(two, here);
                // movzx eax, word [rcx]
                self.bytes(&[0x0f, 0xb7, 0x01]);
                let after_two = self.jump32();
                let here = self.code.len();
                self.patch(four, here);
                // mov eax, [rcx]
                self.bytes(&[0x8b, 0x01]);
                let end = self.code.len();
                for site in [done, after_one, after_two] {
                    self.patch(site, end);
                }
                self.byte(0x50);
            }
            bytecode::MEM_WRITE => {
                // pop rax (width); pop rdx (value); pop rcx (address)
                self.bytes(&[0x58, 0x5a, 0x59]);
                self.cmp_eax(1);
                let one = self.jcc32(0x84);
                self.cmp_eax(2);
                let two = self.jcc32(0x84);
                self.cmp_eax(4);
                let four = self.jcc32(0x84);
                // mov [rcx], rdx
                self.bytes(&[0x48, 0x89, 0x11]);
                let done = self.jump32();
                let here = self.code.len();
                self.patch(one, here);
                // mov [rcx], dl
                self.bytes(&[0x88, 0x11]);
                let after_one = self.jump32();
                let here = self.code.len();
                self.patch(two, here);
                // mov [rcx], dx
                self.bytes(&[0x66, 0x89, 0x11]);
                let after_two = self.jump32();
                let here = self.code.len();
                self.patch(four, here);
                // mov [rcx], edx
                self.bytes(&[0x89, 0x11]);
                let end = self.code.len();
                for site in [done, after_one, after_two] {
                    self.patch(site, end);
                }
                // xor eax, eax; push rax
                self.bytes(&[0x31, 0xc0, 0x50]);
            }
            bytecode::PORT_IN => {
                // pop rax (width); pop rdx (port)
                self.bytes(&[0x58, 0x5a]);
                self.cmp_eax(1);
                let one = self.jcc32(0x84);
                self.cmp_eax(2);
                let two = self.jcc32(0x84);
                // in eax, dx
                self.bytes(&[0xed]);
                let done = self.jump32();
                let here = self.code.len();
                self.patch(one, here);
                // in al, dx; movzx eax, al
                self.bytes(&[0xec, 0x0f, 0xb6, 0xc0]);
                let after_one = self.jump32();
                let here = self.code.len();
                self.patch(two, here);
                // in ax, dx; movzx eax, ax
                self.bytes(&[0x66, 0xed, 0x0f, 0xb7, 0xc0]);
                let end = self.code.len();
                for site in [done, after_one] {
                    self.patch(site, end);
                }
                self.byte(0x50);
            }
            bytecode::PORT_OUT => {
                // pop rax (width); pop r9 (value); pop rdx (port)
                self.bytes(&[0x58, 0x41, 0x59, 0x5a]);
                self.cmp_eax(1);
                let one = self.jcc32(0x84);
                self.cmp_eax(2);
                let two = self.jcc32(0x84);
                // mov eax, r9d; out dx, eax
                self.bytes(&[0x44, 0x89, 0xc8, 0xef]);
                let done = self.jump32();
                let here = self.code.len();
                self.patch(one, here);
                // mov eax, r9d; out dx, al
                self.bytes(&[0x44, 0x89, 0xc8, 0xee]);
                let after_one = self.jump32();
                let here = self.code.len();
                self.patch(two, here);
                // mov eax, r9d; out dx, ax
                self.bytes(&[0x44, 0x89, 0xc8, 0x66, 0xef]);
                let end = self.code.len();
                for site in [done, after_one] {
                    self.patch(site, end);
                }
                // xor eax, eax; push rax
                self.bytes(&[0x31, 0xc0, 0x50]);
            }
            bytecode::INT_ON | bytecode::INT_OFF => {
                self.byte(if opcode == bytecode::INT_ON { 0xfb } else { 0xfa });
                self.bytes(&[0x31, 0xc0, 0x50]);
            }
            bytecode::LOAD_IDT => {
                // pop rcx; lidt [rcx]; xor eax, eax; push rax
                self.bytes(&[0x59, 0x0f, 0x01, 0x19, 0x31, 0xc0, 0x50]);
            }
            bytecode::MACHINE_HALT => {
                // hlt; xor eax, eax; push rax
                self.bytes(&[0xf4, 0x31, 0xc0, 0x50]);
            }
            bytecode::PUSH_STR => {
                let index = u32::from_le_bytes(operands.try_into().unwrap());
                self.table_base();
                // mov r11, [r11 + 8] (the constant table); mov rax, [r11 + 8*index]
                self.bytes(&[0x4d, 0x8b, 0x5b, 0x08]);
                self.bytes(&[0x49, 0x8b, 0x83]);
                self.u32(8 * index);
                self.byte(0x50);
            }
            bytecode::PUSH_UNSURE => {
                self.table_load(24);
                self.byte(0x50);
            }
            bytecode::SAY => {
                self.pop_into_rsi();
                self.call_slot(SLOT_OUT, true);
            }
            bytecode::TO_TEXT => {
                self.pop_into_rsi();
                self.call_slot(SLOT_TO_TEXT, true);
            }
            bytecode::TICKS => {
                self.call_slot(SLOT_TICKS, true);
            }
            bytecode::LIST_NEW => {
                self.call_slot(SLOT_LIST_NEW, true);
            }
            bytecode::LIST_PUSH => {
                self.pop_into_rdx();
                self.pop_into_rsi();
                self.call_slot(SLOT_LIST_PUSH, true);
            }
            bytecode::LIST_GET => {
                self.pop_into_rdx();
                self.pop_into_rsi();
                self.call_slot(SLOT_LIST_GET, true);
            }
            bytecode::LIST_SET => {
                self.pop_into_rcx();
                self.pop_into_rdx();
                self.pop_into_rsi();
                self.call_slot(SLOT_LIST_SET, true);
            }
            bytecode::LIST_JOIN => {
                self.pop_into_rdx();
                self.pop_into_rsi();
                self.call_slot(SLOT_LIST_JOIN, true);
            }
            bytecode::LEN => {
                self.pop_into_rsi();
                self.call_slot(SLOT_LEN, true);
            }
            bytecode::BYTE_AT => {
                self.pop_into_rdx();
                self.pop_into_rsi();
                self.call_slot(SLOT_BYTE_AT, true);
            }
            bytecode::SLICE => {
                self.pop_into_rcx();
                self.pop_into_rdx();
                self.pop_into_rsi();
                self.call_slot(SLOT_SLICE, true);
            }
            bytecode::CHAR => {
                self.pop_into_rsi();
                self.call_slot(SLOT_CHAR, true);
            }
            bytecode::PARSE_INT => {
                self.pop_into_rsi();
                self.call_slot(SLOT_PARSE_INT, true);
            }
            bytecode::IS_NUMBER => {
                self.pop_into_rsi();
                self.call_slot(SLOT_IS_NUMBER, true);
            }
            bytecode::BUFFER_TEXT => {
                self.pop_into_rsi();
                self.call_slot(SLOT_BUFFER_TEXT, true);
            }
            bytecode::READ_FILE => {
                self.pop_into_rsi();
                self.call_slot(SLOT_READ_FILE, true);
            }
            bytecode::ARG => {
                self.pop_into_rsi();
                self.call_slot(SLOT_ARG, true);
            }
            bytecode::ERROR_NEW => {
                self.pop_into_rsi();
                self.call_slot(SLOT_ERROR_NEW, true);
            }
            bytecode::ERROR_IS => {
                self.pop_into_rsi();
                self.call_slot(SLOT_ERROR_IS, true);
            }
            bytecode::ERROR_TEXT => {
                self.pop_into_rsi();
                self.call_slot(SLOT_ERROR_TEXT, true);
            }
            bytecode::RECORD_NEW => {
                let name = u32::from_le_bytes(operands[0..4].try_into().unwrap());
                let count = u32::from_le_bytes(operands[4..8].try_into().unwrap());
                self.constant_into_rsi(name);
                self.invoke(SLOT_RECORD_NEW, true);
                // Keep the record in the scratch word while the pairs are popped.
                self.byte(0x58);
                self.bytes(&[0x48, 0x89, 0x85]);
                self.u32(self.scratch_value);
                for _ in 0..count {
                    self.pop_into_rcx();
                    self.pop_into_rdx();
                    self.bytes(&[0x48, 0x8b, 0xb5]);
                    self.u32(self.scratch_value);
                    self.call_slot(SLOT_FIELD_ADD, false);
                }
                self.bytes(&[0x48, 0x8b, 0x85]);
                self.u32(self.scratch_value);
                self.byte(0x50);
            }
            bytecode::FIELD_GET => {
                let index = u32::from_le_bytes(operands.try_into().unwrap());
                self.pop_into_rsi();
                self.constant_into_rdx(index);
                self.invoke(SLOT_FIELD_GET, true);
            }
            bytecode::FIELD_SET => {
                let index = u32::from_le_bytes(operands.try_into().unwrap());
                self.pop_into_rcx();
                self.pop_into_rsi();
                self.constant_into_rdx(index);
                self.invoke(SLOT_FIELD_SET, true);
            }
            bytecode::SET_HANDLER => {
                let target = u32::from_le_bytes(operands[0..4].try_into().unwrap()) as usize;
                let slot = u32::from_le_bytes(operands[4..8].try_into().unwrap());
                // lea rsi, [rip + catch] — resolved once the function is laid out.
                self.bytes(&[0x48, 0x8d, 0x35]);
                let site = self.code.len();
                self.u32(0);
                self.handlers.push((site, target));
                // mov edx, slot; mov rcx, rbp; mov r8, rsp
                self.byte(0xba);
                self.u32(slot);
                self.bytes(&[0x48, 0x89, 0xe9]);
                self.bytes(&[0x49, 0x89, 0xe0]);
                self.call_slot(SLOT_SET_HANDLER, false);
            }
            bytecode::POP_HANDLER => {
                self.call_slot(SLOT_POP_HANDLER, false);
            }
            other => {
                return Err(MachineError::new(format!(
                    "机器后端暂不支持 `{}`：它没有对应的原生指令或运行时入口",
                    opcode_name(other).unwrap_or("未知操作码")
                )));
            }
        }
        Ok(())
    }

    /// `mov r11, <globals base>`, remembered for [`Image::bind_globals`].
    fn globals_base(&mut self) {
        self.bytes(&[0x49, 0xbb]);
        self.globals_sites.push(self.code.len());
        self.u64(0);
    }

    /// `mov r11, <runtime table>`, remembered for [`Image::bind_runtime`].
    fn table_base(&mut self) {
        self.bytes(&[0x49, 0xbb]);
        self.runtime_sites.push(self.code.len());
        self.u64(0);
    }

    /// Loads a fixed table field (`空` at 16, `未定` at 24) into `rax`.
    fn table_load(&mut self, offset: u8) {
        self.table_base();
        // mov rax, [r11 + offset]
        self.bytes(&[0x49, 0x8b, 0x43, offset]);
    }

    /// Loads the value word of string constant `index` into `rdx`.
    fn constant_into_rdx(&mut self, index: u32) {
        self.constant_load(index, 0x93);
    }

    /// Loads the value word of string constant `index` into `rsi`.
    fn constant_into_rsi(&mut self, index: u32) {
        self.constant_load(index, 0xb3);
    }

    /// Reads the constant table through the runtime table and leaves the table
    /// address back in `r11`, so a following [`Generator::invoke`] can call.
    fn constant_load(&mut self, index: u32, modrm: u8) {
        self.table_base();
        // mov r9, r11; mov r11, [r11 + 8]; mov <rdx|rsi>, [r11 + 8*index];
        // mov r11, r9
        self.bytes(&[0x4d, 0x89, 0xd9]);
        self.bytes(&[0x4d, 0x8b, 0x5b, 0x08]);
        self.bytes(&[0x49, 0x8b, modrm]);
        self.u32(8 * index);
        self.bytes(&[0x4d, 0x89, 0xcb]);
    }

    /// Binds the table into `r11`, then calls slot `slot`.
    fn call_slot(&mut self, slot: usize, push: bool) {
        self.table_base();
        self.invoke(slot, push);
    }

    /// Emits the call to `slot`; `r11` must already hold the table address.
    ///
    /// The operand stack lives on the machine stack, so the pointer is saved
    /// while `rsp` is rounded down for the System V alignment the host functions
    /// expect, then restored before the result is pushed.
    fn invoke(&mut self, slot: usize, push: bool) {
        // mov rdi, r11
        self.bytes(&[0x4c, 0x89, 0xdf]);
        // mov [rbp + scratch], rsp; and rsp, -16
        self.bytes(&[0x48, 0x89, 0xa5]);
        self.u32(self.scratch_rsp);
        self.bytes(&[0x48, 0x83, 0xe4, 0xf0]);
        // call qword [r11 + FUNCTIONS_OFFSET + 8*slot]
        self.bytes(&[0x41, 0xff, 0x93]);
        self.u32((runtime::FUNCTIONS_OFFSET + slot * 8) as u32);
        // mov rsp, [rbp + scratch]
        self.bytes(&[0x48, 0x8b, 0xa5]);
        self.u32(self.scratch_rsp);
        if push {
            self.byte(0x50);
        }
    }

    /// Drops the handlers installed by this frame on the way out.
    fn trim_handlers(&mut self) {
        if !self.runtime {
            return;
        }
        // mov rsi, rbp
        self.bytes(&[0x48, 0x89, 0xee]);
        self.call_slot(SLOT_TRIM, false);
    }

    fn pop_into_rsi(&mut self) {
        self.byte(0x5e);
    }

    fn pop_into_rdx(&mut self) {
        self.byte(0x5a);
    }

    fn pop_into_rcx(&mut self) {
        self.byte(0x59);
    }

    /// `mov esi, operation`: what a binary, compare or unary shim performs.
    fn set_op(&mut self, opcode: u8) {
        self.byte(0xbe);
        self.u32(opcode as u32);
    }

    fn binary_call(&mut self, opcode: u8) {
        self.pop_into_rcx();
        self.pop_into_rdx();
        self.set_op(opcode);
        self.call_slot(SLOT_BINARY, true);
    }

    fn compare_call(&mut self, which: u8) {
        self.pop_into_rcx();
        self.pop_into_rdx();
        self.set_op(which);
        self.call_slot(SLOT_COMPARE, true);
    }

    fn unary_call(&mut self, opcode: u8) {
        self.pop_into_rdx();
        self.set_op(opcode);
        self.call_slot(SLOT_UNARY, true);
    }

    fn cmp_eax(&mut self, value: u8) {
        // cmp eax, imm8
        self.bytes(&[0x83, 0xf8, value]);
    }

    /// `mov rsp, rbp; pop rbp; ret`
    fn epilogue(&mut self) {
        self.bytes(&[0x48, 0x89, 0xec, 0x5d, 0xc3]);
    }

    fn jump32(&mut self) -> usize {
        // jmp rel32
        self.byte(0xe9);
        let site = self.code.len();
        self.u32(0);
        site
    }

    fn jcc32(&mut self, condition: u8) -> usize {
        // jcc rel32
        self.bytes(&[0x0f, condition]);
        let site = self.code.len();
        self.u32(0);
        site
    }

    fn patch(&mut self, site: usize, target: usize) {
        self.write_relative(site, target);
    }

    fn write_relative(&mut self, site: usize, target: usize) {
        let relative = target as i64 - (site as i64 + 4);
        let bytes = (relative as i32).to_le_bytes();
        self.code[site..site + 4].copy_from_slice(&bytes);
    }

    fn byte(&mut self, value: u8) {
        self.code.push(value);
    }

    fn bytes(&mut self, values: &[u8]) {
        self.code.extend_from_slice(values);
    }

    fn u32(&mut self, value: u32) {
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.code.extend_from_slice(&value.to_le_bytes());
    }
}

/// Two's-complement 32-bit displacement for a negative frame offset.
fn signed(offset: u64) -> u32 {
    (0_u32).wrapping_sub(offset as u32)
}
