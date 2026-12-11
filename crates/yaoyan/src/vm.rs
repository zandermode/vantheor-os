//! Yaoyan virtual machine for the [`bytecode`] instruction set.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;

use crate::bytecode::{self, Program};

/// Maximum instructions one program may execute.
pub const MAX_STEPS: u64 = 2_000_000;
/// Maximum nested task calls.
pub const MAX_CALL_DEPTH: usize = 128;

/// A record value: the type name it was built from and its named fields.
///
/// Fields are shared and mutable so a task can update a record its caller
/// keeps looking at, the same way lists are shared.
#[derive(Debug, PartialEq)]
pub struct RecordValue {
    /// The declared record type, `点` in `物 点 有 横 、 纵 。`.
    pub name: String,
    /// Fields in declaration order.
    pub fields: RefCell<Vec<(String, Value)>>,
}

/// A Yaoyan value: integer, text, list, record, unit or the third truth value.
///
/// Lists are shared, mutable sequences so a task can extend a buffer that its
/// caller keeps looking at. The VM is single threaded, so `Rc` is enough.
///
/// `Unsure` is written `未定` in the language: the answer that is neither `是`
/// nor `否`. It is what makes the language three-valued at the level programs
/// are written, while the machine itself remains binary.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Str(String),
    List(Rc<RefCell<Vec<Value>>>),
    Record(Rc<RecordValue>),
    /// A failure carried as a value: a task can answer one and its caller can
    /// ask `是错` before using the result.
    Error(Rc<String>),
    Unit,
    Unsure,
}

impl Value {
    /// Creates an empty list value.
    pub fn list() -> Value {
        Value::List(Rc::new(RefCell::new(Vec::new())))
    }

    /// Text form used by `言` and `转文`.
    pub fn as_text(&self) -> String {
        match self {
            Value::Int(value) => crate::numeral::number_text(*value),
            Value::Str(text) => text.clone(),
            Value::List(items) => {
                let items = items.borrow();
                let mut text = String::from("【");
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        text.push('、');
                    }
                    text.push_str(&item.as_text());
                }
                text.push('】');
                text
            }
            Value::Unit => String::from("空"),
            Value::Unsure => String::from("未定"),
            Value::Record(record) => {
                let mut text = record.name.clone();
                text.push('〔');
                for (index, (field, value)) in record.fields.borrow().iter().enumerate() {
                    if index > 0 {
                        text.push('、');
                    }
                    text.push_str(field);
                    text.push(' ');
                    text.push_str(&value.as_text());
                }
                text.push('〕');
                text
            }
            Value::Error(reason) => {
                let mut text = String::from("错误〔");
                text.push_str(reason);
                text.push('〕');
                text
            }
        }
    }

    pub(crate) fn truthy(&self) -> bool {
        match self {
            Value::Int(value) => *value != 0,
            Value::Str(text) => !text.is_empty(),
            Value::List(items) => !items.borrow().is_empty(),
            Value::Record(_) => true,
            Value::Error(_) => false,
            Value::Unit => false,
            Value::Unsure => false,
        }
    }

    /// `Some(true/false)` for a decided value, `None` for `未定`.
    pub(crate) fn known(&self) -> Option<bool> {
        match self {
            Value::Unsure => None,
            other => Some(other.truthy()),
        }
    }

    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "整数",
            Value::Str(_) => "文本",
            Value::List(_) => "清单",
            Value::Record(_) => "记录",
            Value::Error(_) => "错误",
            Value::Unit => "空",
            Value::Unsure => "未定",
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_text())
    }
}

/// Platform services behind the Yaoyan system-call ABI ([`crate::abi`]).
pub trait Host {
    /// `SYS_OUT`: write one completed line.
    fn out(&mut self, line: &str) -> Result<(), String>;
    /// `SYS_TICKS`: read the monotonic tick counter.
    fn ticks(&mut self) -> u64;
    /// `SYS_READ`: read a text file. Hosts without storage reject the call.
    fn read(&mut self, path: &str) -> Result<String, String> {
        Err(format!("宿主没有文件系统：`{path}`"))
    }
    /// `SYS_ARG`: one program argument, or an empty string when absent.
    fn arg(&mut self, index: usize) -> String {
        let _ = index;
        String::new()
    }

    /// Reads 1, 2, 4 or 8 bytes from a physical address.
    ///
    /// Only a host that owns the machine can answer: the kernel maps physical
    /// memory and exposes it here, so `读内存` reaches real devices and page
    /// tables instead of an imitation.
    fn peek(&mut self, address: u64, width: u8) -> Result<i64, String> {
        let _ = (address, width);
        Err(String::from("这个宿主没有物理内存层"))
    }

    /// Writes 1, 2, 4 or 8 bytes to a physical address.
    fn poke(&mut self, address: u64, value: i64, width: u8) -> Result<(), String> {
        let _ = (address, value, width);
        Err(String::from("这个宿主没有物理内存层"))
    }

    /// Reads an I/O port (`in`).
    fn port_in(&mut self, port: u16, width: u8) -> Result<i64, String> {
        let _ = (port, width);
        Err(String::from("这个宿主没有端口层"))
    }

    /// Writes an I/O port (`out`).
    fn port_out(&mut self, port: u16, value: i64, width: u8) -> Result<(), String> {
        let _ = (port, value, width);
        Err(String::from("这个宿主没有端口层"))
    }

    /// Enables or masks maskable interrupts on the current CPU (`sti`/`cli`).
    fn set_interrupts(&mut self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Err(String::from("这个宿主没有中断层"))
    }

    /// Loads an interrupt descriptor table (`lidt`).
    fn load_idt(&mut self, descriptor: u64) -> Result<(), String> {
        let _ = descriptor;
        Err(String::from("这个宿主没有中断表"))
    }

    /// Halts the CPU until the next interrupt (`hlt`).
    fn halt(&mut self) -> Result<(), String> {
        Err(String::from("这个宿主不能停机"))
    }
}

/// A [`Host`] that records output lines, serves in-memory files and returns a
/// fixed tick value.
#[derive(Default)]
pub struct CaptureHost {
    pub lines: Vec<String>,
    pub ticks: u64,
    pub files: alloc::collections::BTreeMap<String, String>,
    pub args: Vec<String>,
}

impl CaptureHost {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Host for CaptureHost {
    fn out(&mut self, line: &str) -> Result<(), String> {
        self.lines.push(String::from(line));
        Ok(())
    }

    fn ticks(&mut self) -> u64 {
        self.ticks
    }

    fn read(&mut self, path: &str) -> Result<String, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("宿主上没有 `{path}`"))
    }

    fn arg(&mut self, index: usize) -> String {
        self.args.get(index).cloned().unwrap_or_default()
    }
}

/// A runtime failure. `steps` reports how far execution got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeError {
    pub message: String,
    pub steps: u64,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} (after {} steps)", self.message, self.steps)
    }
}

impl core::error::Error for RuntimeError {}

/// Result of a completed program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcome {
    /// Status passed to `exit`, or zero on a normal return.
    pub status: i64,
    /// Instructions executed.
    pub steps: u64,
    /// Whether the program stopped through `exit` instead of returning.
    pub exited: bool,
}

struct Frame {
    /// Caller instruction pointer; unused for the entry frame.
    ip: usize,
    slots: Vec<Value>,
    base: usize,
}

/// Where a `试` block resumes when the guarded body fails.
struct Handler {
    /// Absolute byte offset of the catch block.
    ip: usize,
    /// Number of frames that were live when the handler was installed.
    depth: usize,
    /// Operand stack height at that moment.
    stack_base: usize,
    /// Local slot that receives the error value.
    slot: usize,
}

/// What one instruction asks the run loop to do next.
enum Control {
    /// Keep executing the current function.
    Continue,
    /// The program stopped normally or through `退出`.
    Done(RunOutcome),
}

/// Executes a linked [`Program`].
pub struct Vm {
    program: Program,
    max_steps: u64,
}

impl Vm {
    pub fn new(program: Program) -> Self {
        Self {
            program,
            max_steps: MAX_STEPS,
        }
    }

    /// Raises or lowers the instruction budget, for host-side tools that run a
    /// compiler inside the VM.
    pub fn with_step_limit(program: Program, max_steps: u64) -> Self {
        Self {
            program,
            max_steps,
        }
    }

    pub fn program(&self) -> &Program {
        &self.program
    }

    /// Runs the entry function to completion.
    pub fn run(&mut self, host: &mut dyn Host) -> Result<RunOutcome, RuntimeError> {
        let code = &self.program.code;
        let functions = &self.program.functions;
        let entry = functions
            .get(self.program.entry as usize)
            .ok_or_else(|| RuntimeError {
                message: String::from("缺少入口函数"),
                steps: 0,
            })?;
        let mut ip = entry.entry as usize;
        let mut stack: Vec<Value> = Vec::new();
        let mut globals = vec![Value::Unit; self.program.globals];
        let mut frames = vec![Frame {
            ip: 0,
            slots: vec![Value::Unit; entry.slots as usize],
            base: 0,
        }];
        let mut steps = 0u64;
        let mut handlers: Vec<Handler> = Vec::new();

        loop {
            steps += 1;
            if steps > self.max_steps {
                return Err(self.failure(
                    format!("超过 {} 步执行上限", self.max_steps),
                    steps,
                ));
            }
            // One instruction runs inside this closure so a runtime failure can
            // be handed to the nearest installed handler instead of ending the
            // program. Failures outside any `试` block still propagate.
            let control = (|| -> Result<Control, RuntimeError> {
                let opcode = *code
                    .get(ip)
                    .ok_or_else(|| self.failure(String::from("字节码被截断"), steps))?;
                ip += 1;

                let mut pop = |steps: u64| -> Result<Value, RuntimeError> {
                    stack
                        .pop()
                        .ok_or_else(|| self.failure(String::from("操作数栈下溢"), steps))
                };

                match opcode {
                    bytecode::PUSH_INT => {
                        let value = self.read_i64(code, &mut ip, steps)?;
                        stack.push(Value::Int(value));
                    }
                    bytecode::PUSH_STR => {
                        let index = self.read_u32(code, &mut ip, steps)? as usize;
                        let text = self.program.constants.get(index).cloned().ok_or_else(|| {
                            self.failure(String::from("常量下标越界"), steps)
                        })?;
                        stack.push(Value::Str(text));
                    }
                    bytecode::PUSH_UNIT => stack.push(Value::Unit),
                    bytecode::PUSH_UNSURE => stack.push(Value::Unsure),
                    bytecode::LOAD => {
                        let slot = self.read_u32(code, &mut ip, steps)? as usize;
                        let value = frames
                            .last()
                            .and_then(|frame| frame.slots.get(slot))
                            .cloned()
                            .ok_or_else(|| {
                                self.failure(format!("局部槽 {slot} 越界"), steps)
                            })?;
                        stack.push(value);
                    }
                    bytecode::STORE => {
                        let slot = self.read_u32(code, &mut ip, steps)? as usize;
                        let value = pop(steps)?;
                        let frame = frames
                            .last_mut()
                            .ok_or_else(|| self.failure(String::from("没有活动栈帧"), steps))?;
                        let target = frame.slots.get_mut(slot).ok_or_else(|| {
                            self.failure(format!("局部槽 {slot} 越界"), steps)
                        })?;
                        *target = value;
                    }
                    bytecode::LOAD_GLOBAL => {
                        let slot = self.read_u32(code, &mut ip, steps)? as usize;
                        let value = globals.get(slot).cloned().ok_or_else(|| {
                            self.failure(format!("全局槽 {slot} 越界"), steps)
                        })?;
                        stack.push(value);
                    }
                    bytecode::STORE_GLOBAL => {
                        let slot = self.read_u32(code, &mut ip, steps)? as usize;
                        let value = pop(steps)?;
                        let target = globals.get_mut(slot).ok_or_else(|| {
                            self.failure(format!("全局槽 {slot} 越界"), steps)
                        })?;
                        *target = value;
                    }
                    bytecode::POP => {
                        pop(steps)?;
                    }
                    bytecode::ADD => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let value = match (left, right) {
                            (Value::Int(a), Value::Int(b)) => {
                                Value::Int(a.checked_add(b).ok_or_else(|| {
                                    self.failure(String::from("整数溢出"), steps)
                                })?)
                            }
                            (Value::Str(a), Value::Str(b)) => {
                                let mut text = a;
                                text.push_str(&b);
                                Value::Str(text)
                            }
                            (left, right) => {
                                return Err(self.type_error("加", &left, &right, steps));
                            }
                        };
                        stack.push(value);
                    }
                    bytecode::SUB => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let (a, b) = int_pair(&left, &right)
                            .ok_or_else(|| self.type_error("减", &left, &right, steps))?;
                        stack.push(Value::Int(a.checked_sub(b).ok_or_else(|| {
                            self.failure(String::from("整数溢出"), steps)
                        })?));
                    }
                    bytecode::MUL => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let (a, b) = int_pair(&left, &right)
                            .ok_or_else(|| self.type_error("乘", &left, &right, steps))?;
                        stack.push(Value::Int(a.checked_mul(b).ok_or_else(|| {
                            self.failure(String::from("整数溢出"), steps)
                        })?));
                    }
                    bytecode::DIV => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let (a, b) = int_pair(&left, &right)
                            .ok_or_else(|| self.type_error("除以", &left, &right, steps))?;
                        if b == 0 {
                            return Err(self.failure(String::from("除零"), steps));
                        }
                        let value = a
                            .checked_div(b)
                            .ok_or_else(|| self.failure(String::from("整数溢出"), steps))?;
                        stack.push(Value::Int(value));
                    }
                    bytecode::MOD => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let (a, b) = int_pair(&left, &right)
                            .ok_or_else(|| self.type_error("取余", &left, &right, steps))?;
                        if b == 0 {
                            return Err(self.failure(String::from("除零"), steps));
                        }
                        let value = a
                            .checked_rem(b)
                            .ok_or_else(|| self.failure(String::from("整数溢出"), steps))?;
                        stack.push(Value::Int(value));
                    }
                    bytecode::NEG => {
                        let value = pop(steps)?;
                        let Value::Int(number) = value else {
                            return Err(
                                self.failure(format!("不能对 {} 取负", value.type_name()), steps)
                            );
                        };
                        stack.push(Value::Int(number.checked_neg().ok_or_else(|| {
                            self.failure(String::from("整数溢出"), steps)
                        })?));
                    }
                    bytecode::EQ => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        // Kleene equality: an undecided side makes the answer undecided.
                        stack.push(if left == Value::Unsure || right == Value::Unsure {
                            Value::Unsure
                        } else {
                            Value::Int(if left == right { 1 } else { 0 })
                        });
                    }
                    bytecode::NE => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        stack.push(if left == Value::Unsure || right == Value::Unsure {
                            Value::Unsure
                        } else {
                            Value::Int(if left != right { 1 } else { 0 })
                        });
                    }
                    bytecode::LT | bytecode::LE | bytecode::GT | bytecode::GE => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        if left == Value::Unsure || right == Value::Unsure {
                            stack.push(Value::Unsure);
                        } else {
                            let (a, b) = int_pair(&left, &right)
                                .ok_or_else(|| self.type_error("比较", &left, &right, steps))?;
                            let result = match opcode {
                                bytecode::LT => a < b,
                                bytecode::LE => a <= b,
                                bytecode::GT => a > b,
                                _ => a >= b,
                            };
                            stack.push(Value::Int(if result { 1 } else { 0 }));
                        }
                    }
                    bytecode::NOT => {
                        let value = pop(steps)?;
                        stack.push(match value.known() {
                            None => Value::Unsure,
                            Some(truth) => Value::Int(if truth { 0 } else { 1 }),
                        });
                    }
                    bytecode::AND => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        stack.push(match (left.known(), right.known()) {
                            (Some(false), _) | (_, Some(false)) => Value::Int(0),
                            (Some(true), Some(true)) => Value::Int(1),
                            _ => Value::Unsure,
                        });
                    }
                    bytecode::OR => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        stack.push(match (left.known(), right.known()) {
                            (Some(true), _) | (_, Some(true)) => Value::Int(1),
                            (Some(false), Some(false)) => Value::Int(0),
                            _ => Value::Unsure,
                        });
                    }
                    bytecode::BAND | bytecode::BOR | bytecode::BXOR => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let (a, b) = int_pair(&left, &right)
                            .ok_or_else(|| self.type_error("位运算", &left, &right, steps))?;
                        let value = match opcode {
                            bytecode::BAND => a & b,
                            bytecode::BOR => a | b,
                            _ => a ^ b,
                        };
                        stack.push(Value::Int(value));
                    }
                    bytecode::SHL | bytecode::SHR => {
                        let right = pop(steps)?;
                        let left = pop(steps)?;
                        let (a, b) = int_pair(&left, &right)
                            .ok_or_else(|| self.type_error("移位", &left, &right, steps))?;
                        // Shift amounts wrap the way the machine word does: only the
                        // low six bits count, so `左移 六十四` changes nothing.
                        let shift = (b as u64 & 63) as u32;
                        let value = match opcode {
                            bytecode::SHL => a.wrapping_shl(shift),
                            _ => a >> shift,
                        };
                        stack.push(Value::Int(value));
                    }
                    bytecode::BNOT => {
                        let value = pop(steps)?;
                        let Value::Int(number) = value else {
                            return Err(
                                self.failure(format!("不能对 {} 取位非", value.type_name()), steps)
                            );
                        };
                        stack.push(Value::Int(!number));
                    }
                    bytecode::JUMP => {
                        ip = self.read_u32(code, &mut ip, steps)? as usize;
                    }
                    bytecode::JUMP_IF_FALSE => {
                        let target = self.read_u32(code, &mut ip, steps)? as usize;
                        if !pop(steps)?.truthy() {
                            ip = target;
                        }
                    }
                    bytecode::CALL => {
                        let index = self.read_u32(code, &mut ip, steps)? as usize;
                        let function = functions.get(index).ok_or_else(|| {
                            self.failure(format!("函数下标 {index} 越界"), steps)
                        })?;
                        let params = function.params as usize;
                        if frames.len() >= MAX_CALL_DEPTH {
                            return Err(
                                self.failure(format!("调用深度超过 {MAX_CALL_DEPTH}"), steps)
                            );
                        }
                        if stack.len() < params {
                            return Err(
                                self.failure(String::from("栈上参数不足"), steps)
                            );
                        }
                        let mut slots = vec![Value::Unit; function.slots as usize];
                        for slot in (0..params).rev() {
                            slots[slot] = stack.pop().ok_or_else(|| {
                                self.failure(String::from("操作数栈下溢"), steps)
                            })?;
                        }
                        let base = stack.len();
                        let target = function.entry as usize;
                        frames.push(Frame { ip, slots, base });
                        ip = target;
                    }
                    bytecode::RETURN => {
                        let frame = frames
                            .pop()
                            .ok_or_else(|| self.failure(String::from("没有活动栈帧"), steps))?;
                        let result = if stack.len() > frame.base {
                            stack.pop().unwrap_or(Value::Unit)
                        } else {
                            Value::Unit
                        };
                        stack.truncate(frame.base);
                        // Handlers installed by the frame that just returned are gone.
                        handlers.retain(|handler| handler.depth <= frames.len());
                        if frames.is_empty() {
                            return Ok(Control::Done(RunOutcome {
                                status: 0,
                                steps,
                                exited: false,
                            }));
                        }
                        stack.push(result);
                        ip = frame.ip;
                    }
                    bytecode::SAY => {
                        let value = pop(steps)?;
                        let line = value.as_text();
                        host.out(&line)
                            .map_err(|message| self.failure(format!("SYS_OUT：{message}"), steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::TO_TEXT => {
                        let value = pop(steps)?;
                        stack.push(Value::Str(value.as_text()));
                    }
                    bytecode::TICKS => {
                        let ticks = host.ticks();
                        stack.push(Value::Int(ticks.min(i64::MAX as u64) as i64));
                    }
                    bytecode::EXIT => {
                        let value = pop(steps)?;
                        let Value::Int(status) = value else {
                            return Err(self.failure(
                                format!("退出码必须是整数，实际是 {}", value.type_name()),
                                steps,
                            ));
                        };
                        return Ok(Control::Done(RunOutcome {
                            status,
                            steps,
                            exited: true,
                        }));
                    }
                    bytecode::HALT => {
                        return Ok(Control::Done(RunOutcome {
                            status: 0,
                            steps,
                            exited: false,
                        }));
                    }
                    bytecode::LIST_NEW => stack.push(Value::list()),
                    bytecode::LIST_PUSH => {
                        let value = pop(steps)?;
                        let list = pop(steps)?;
                        let items = match list {
                            Value::List(items) => items,
                            other => {
                                return Err(self.failure(
                                    format!("`添入` 需要清单，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        items.borrow_mut().push(value);
                        stack.push(Value::Unit);
                    }
                    bytecode::LIST_GET | bytecode::LIST_SET => {
                        let mut operands = Vec::new();
                        for _ in 0..if opcode == bytecode::LIST_GET { 2 } else { 3 } {
                            operands.push(pop(steps)?);
                        }
                        let list = operands.pop().unwrap_or(Value::Unit);
                        let index = operands.pop().unwrap_or(Value::Unit);
                        let items = match list {
                            Value::List(items) => items,
                            other => {
                                return Err(self.failure(
                                    format!("取下标需要清单，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let position = match index {
                            Value::Int(position) => position,
                            other => {
                                return Err(self.failure(
                                    format!("清单下标必须是整数，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        if position < 0 {
                            return Err(
                                self.failure(format!("清单下标 {position} 越界"), steps)
                            );
                        }
                        let position = position as usize;
                        if opcode == bytecode::LIST_GET {
                            let value = items
                                .borrow()
                                .get(position)
                                .cloned()
                                .ok_or_else(|| {
                                    self.failure(format!("清单下标 {position} 越界"), steps)
                                })?;
                            stack.push(value);
                        } else {
                            let value = operands.pop().unwrap_or(Value::Unit);
                            let mut items = items.borrow_mut();
                            let target = items.get_mut(position).ok_or_else(|| {
                                self.failure(format!("清单下标 {position} 越界"), steps)
                            })?;
                            *target = value;
                            stack.push(Value::Unit);
                        }
                    }
                    bytecode::LIST_JOIN => {
                        let separator = pop(steps)?;
                        let list = pop(steps)?;
                        let separator = match separator {
                            Value::Str(separator) => separator,
                            other => {
                                return Err(self.failure(
                                    format!("`连串` 的分隔符必须是文本，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let items = match list {
                            Value::List(items) => items,
                            other => {
                                return Err(self.failure(
                                    format!("`连串` 需要清单，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let items = items.borrow();
                        let mut text = String::new();
                        for (index, item) in items.iter().enumerate() {
                            if index > 0 {
                                text.push_str(&separator);
                            }
                            text.push_str(&item.as_text());
                        }
                        stack.push(Value::Str(text));
                    }
                    bytecode::BUFFER_TEXT => {
                        let value = pop(steps)?;
                        let items = match value {
                            Value::List(items) => items,
                            other => {
                                return Err(self.failure(
                                    format!("`缓冲转文` 需要缓冲，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let items = items.borrow();
                        let mut bytes = Vec::with_capacity(items.len());
                        for item in items.iter() {
                            let Value::Int(number) = item else {
                                return Err(self.failure(
                                    format!("缓冲里的字节必须是整数，实际是 {}", item.type_name()),
                                    steps,
                                ));
                            };
                            let byte = u8::try_from(*number).map_err(|_| {
                                self.failure(
                                    format!("缓冲里的值 {number} 不在 0 到 255 之间"),
                                    steps,
                                )
                            })?;
                            bytes.push(byte);
                        }
                        let text = String::from_utf8(bytes).map_err(|_| {
                            self.failure(String::from("缓冲里的字节不构成 UTF-8 文本"), steps)
                        })?;
                        stack.push(Value::Str(text));
                    }
                    bytecode::RECORD_NEW => {
                        let name_index = self.read_u32(code, &mut ip, steps)? as usize;
                        let count = self.read_u32(code, &mut ip, steps)? as usize;
                        let name = self
                            .program
                            .constants
                            .get(name_index)
                            .cloned()
                            .ok_or_else(|| self.failure(String::from("常量下标越界"), steps))?;
                        let mut fields = Vec::with_capacity(count);
                        for _ in 0..count {
                            let value = pop(steps)?;
                            let field = pop(steps)?;
                            let Value::Str(field) = field else {
                                return Err(self.failure(
                                    format!("造物的字段名必须是文本，实际是 {}", field.type_name()),
                                    steps,
                                ));
                            };
                            fields.push((field, value));
                        }
                        fields.reverse();
                        stack.push(Value::Record(Rc::new(RecordValue {
                            name,
                            fields: RefCell::new(fields),
                        })));
                    }
                    bytecode::FIELD_GET | bytecode::FIELD_SET => {
                        let index = self.read_u32(code, &mut ip, steps)? as usize;
                        let field = self
                            .program
                            .constants
                            .get(index)
                            .cloned()
                            .ok_or_else(|| self.failure(String::from("常量下标越界"), steps))?;
                        // `存物` has the new value on top; `取物` does not.
                        let new_value = if opcode == bytecode::FIELD_SET {
                            Some(pop(steps)?)
                        } else {
                            None
                        };
                        let record = pop(steps)?;
                        let Value::Record(record) = record else {
                            return Err(self.failure(
                                format!("`之` 左边需要记录，实际是 {}", record.type_name()),
                                steps,
                            ));
                        };
                        let mut fields = record.fields.borrow_mut();
                        let target = fields
                            .iter_mut()
                            .find(|(name, _)| *name == field)
                            .ok_or_else(|| {
                                self.failure(format!("`{}` 没有字段 `{field}`", record.name), steps)
                            })?;
                        if let Some(new_value) = new_value {
                            target.1 = new_value;
                            stack.push(Value::Unit);
                        } else {
                            stack.push(target.1.clone());
                        }
                    }
                    bytecode::ERROR_NEW => {
                        let value = pop(steps)?;
                        let Value::Str(reason) = value else {
                            return Err(self.failure(
                                format!("`错误` 的原因必须是文本，实际是 {}", value.type_name()),
                                steps,
                            ));
                        };
                        stack.push(Value::Error(Rc::new(reason)));
                    }
                    bytecode::ERROR_IS => {
                        let value = pop(steps)?;
                        stack.push(Value::Int(matches!(value, Value::Error(_)) as i64));
                    }
                    bytecode::ERROR_TEXT => {
                        let value = pop(steps)?;
                        let Value::Error(reason) = value else {
                            return Err(self.failure(
                                format!("`错因` 需要错误值，实际是 {}", value.type_name()),
                                steps,
                            ));
                        };
                        stack.push(Value::Str((*reason).clone()));
                    }
                    bytecode::SET_HANDLER => {
                        let target = self.read_u32(code, &mut ip, steps)? as usize;
                        let slot = self.read_u32(code, &mut ip, steps)? as usize;
                        handlers.push(Handler {
                            ip: target,
                            depth: frames.len(),
                            stack_base: stack.len(),
                            slot,
                        });
                    }
                    bytecode::POP_HANDLER => {
                        handlers.pop();
                    }
                    bytecode::MEM_READ => {
                        let width = pop(steps)?;
                        let address = pop(steps)?;
                        let (Some(address), Some(width)) = (int_of(&address), int_of(&width)) else {
                            return Err(self.failure(
                                format!(
                                    "读内存 需要整数地址与整数宽度，实际得到 {} 与 {}",
                                    address.type_name(),
                                    width.type_name()
                                ),
                                steps,
                            ));
                        };
                        let width = self.width(width, "读内存", true, steps)?;
                        let address = self.address(address, "读内存", steps)?;
                        let value = host
                            .peek(address, width)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Int(value));
                    }
                    bytecode::MEM_WRITE => {
                        let width = pop(steps)?;
                        let value = pop(steps)?;
                        let address = pop(steps)?;
                        let (Some(address), Some(value), Some(width)) =
                            (int_of(&address), int_of(&value), int_of(&width))
                        else {
                            return Err(self.failure(
                                format!(
                                    "写内存 需要整数地址、整数与整数宽度，实际得到 {}、{} 与 {}",
                                    address.type_name(),
                                    value.type_name(),
                                    width.type_name()
                                ),
                                steps,
                            ));
                        };
                        let width = self.width(width, "写内存", true, steps)?;
                        let address = self.address(address, "写内存", steps)?;
                        host.poke(address, value, width)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::PORT_IN => {
                        let width = pop(steps)?;
                        let port = pop(steps)?;
                        let (Some(port), Some(width)) = (int_of(&port), int_of(&width)) else {
                            return Err(self.failure(
                                format!(
                                    "读端口 需要整数端口与整数宽度，实际得到 {} 与 {}",
                                    port.type_name(),
                                    width.type_name()
                                ),
                                steps,
                            ));
                        };
                        let width = self.width(width, "读端口", false, steps)?;
                        let port = self.port(port, "读端口", steps)?;
                        let value = host
                            .port_in(port, width)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Int(value));
                    }
                    bytecode::PORT_OUT => {
                        let width = pop(steps)?;
                        let value = pop(steps)?;
                        let port = pop(steps)?;
                        let (Some(port), Some(value), Some(width)) =
                            (int_of(&port), int_of(&value), int_of(&width))
                        else {
                            return Err(self.failure(
                                format!(
                                    "写端口 需要整数端口、整数与整数宽度，实际得到 {}、{} 与 {}",
                                    port.type_name(),
                                    value.type_name(),
                                    width.type_name()
                                ),
                                steps,
                            ));
                        };
                        let width = self.width(width, "写端口", false, steps)?;
                        let port = self.port(port, "写端口", steps)?;
                        host.port_out(port, value, width)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::INT_ON => {
                        host.set_interrupts(true)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::INT_OFF => {
                        host.set_interrupts(false)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::LOAD_IDT => {
                        let descriptor = pop(steps)?;
                        let Some(descriptor) = int_of(&descriptor) else {
                            return Err(self.failure(
                                format!(
                                    "装中断表 需要整数地址，实际得到 {}",
                                    descriptor.type_name()
                                ),
                                steps,
                            ));
                        };
                        let descriptor = self.address(descriptor, "装中断表", steps)?;
                        host.load_idt(descriptor)
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::MACHINE_HALT => {
                        host.halt()
                            .map_err(|message| self.failure(message, steps))?;
                        stack.push(Value::Unit);
                    }
                    bytecode::BYTE_AT => {
                        let index = pop(steps)?;
                        let text = pop(steps)?;
                        let text = match text {
                            Value::Str(text) => text,
                            other => {
                                return Err(self.failure(
                                    format!("`字节` 需要文本，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let index = match index {
                            Value::Int(index) => index,
                            other => {
                                return Err(self.failure(
                                    format!("字节下标必须是整数，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let byte = usize::try_from(index)
                            .ok()
                            .and_then(|index| text.as_bytes().get(index))
                            .copied()
                            .ok_or_else(|| {
                                self.failure(format!("字节下标 {index} 越界"), steps)
                            })?;
                        stack.push(Value::Int(byte as i64));
                    }
                    bytecode::SLICE => {
                        let count = pop(steps)?;
                        let from = pop(steps)?;
                        let text = pop(steps)?;
                        let text = match text {
                            Value::Str(text) => text,
                            other => {
                                return Err(self.failure(
                                    format!("`截段` 需要文本，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let (from, count) = match (from, count) {
                            (Value::Int(from), Value::Int(count)) => (from, count),
                            _ => {
                                return Err(
                                    self.failure(String::from("`截段` 的边界必须是整数"), steps)
                                )
                            }
                        };
                        let start = usize::try_from(from).unwrap_or(usize::MAX);
                        let length = usize::try_from(count).unwrap_or(usize::MAX);
                        let end = start.checked_add(length).unwrap_or(usize::MAX);
                        let part = text.as_bytes().get(start..end).ok_or_else(|| {
                            self.failure(
                                format!("`截段` 范围 {from}+{count} 超过 {} 字节", text.len()),
                                steps,
                            )
                        })?;
                        let part = core::str::from_utf8(part).map_err(|_| {
                            self.failure(String::from("`截段` 切断了文本字符"), steps)
                        })?;
                        stack.push(Value::Str(String::from(part)));
                    }
                    bytecode::CHAR => {
                        let code = pop(steps)?;
                        let code = match code {
                            Value::Int(code) => code,
                            other => {
                                return Err(self.failure(
                                    format!("`取字` 的码点必须是整数，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let point = u32::try_from(code).ok().and_then(char::from_u32);
                        if point.is_none() {
                            return Err(
                                self.failure(format!("`取字` 的码点 {code} 不是一个字符"), steps)
                            );
                        }
                        stack.push(Value::Str(String::from(point.expect("checked above"))));
                    }
                    bytecode::PARSE_INT => {
                        let value = pop(steps)?;
                        let text = match value {
                            Value::Str(text) => text,
                            other => {
                                return Err(self.failure(
                                    format!("`认数` 需要文本，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let parsed = crate::numeral::parse_number(text.trim()).ok_or_else(|| {
                            self.failure(format!("`{text}` 不是数字"), steps)
                        })?;
                        stack.push(Value::Int(parsed));
                    }
                    bytecode::IS_NUMBER => {
                        let value = pop(steps)?;
                        let text = match value {
                            Value::Str(text) => text,
                            other => {
                                return Err(self.failure(
                                    format!("`是数` 需要文本，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        stack.push(Value::Int(
                            if crate::numeral::parse_number(text.trim()).is_some() {
                                1
                            } else {
                                0
                            },
                        ));
                    }
                    bytecode::LEN => {
                        let value = pop(steps)?;
                        let length = match &value {
                            Value::Str(text) => text.len(),
                            Value::List(items) => items.borrow().len(),
                            other => {
                                return Err(self.failure(
                                    format!("`长度` 不支持 {} 类型", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        stack.push(Value::Int(length.min(i64::MAX as usize) as i64));
                    }
                    bytecode::READ_FILE => {
                        let value = pop(steps)?;
                        let path = match value {
                            Value::Str(path) => path,
                            other => {
                                return Err(self.failure(
                                    format!("`读文` 的路径必须是文本，实际是 {}", other.type_name()),
                                    steps,
                                ))
                            }
                        };
                        let text = host
                            .read(&path)
                            .map_err(|message| self.failure(format!("SYS_READ：{message}"), steps))?;
                        stack.push(Value::Str(text));
                    }
                    bytecode::ARG => {
                        let value = pop(steps)?;
                        let index = match value {
                            Value::Int(index) => index,
                            other => {
                                return Err(self.failure(
                                    format!(
                                        "`取参` 的下标必须是整数，实际是 {}",
                                        other.type_name()
                                    ),
                                    steps,
                                ))
                            }
                        };
                        if index < 0 {
                            return Err(
                                self.failure(format!("`取参` 的下标 {index} 越界"), steps)
                            );
                        }
                        let text = host.arg(index as usize);
                        stack.push(Value::Str(text));
                    }
                    other => {
                        return Err(self.failure(format!("未知操作码 0x{other:02x}"), steps));
                    }
                }
                Ok(Control::Continue)
            })();

            match control {
                Ok(Control::Continue) => {}
                Ok(Control::Done(outcome)) => return Ok(outcome),
                Err(error) => {
                    let Some(handler) = handlers.pop() else {
                        return Err(error);
                    };
                    // Unwind to the state the guarded block started from and
                    // resume at its catch block with the failure as a value.
                    frames.truncate(handler.depth);
                    stack.truncate(handler.stack_base);
                    let frame = frames
                        .last_mut()
                        .ok_or_else(|| self.failure(String::from("没有活动栈帧"), steps))?;
                    let target = frame.slots.get_mut(handler.slot).ok_or_else(|| {
                        self.failure(format!("局部槽 {} 越界", handler.slot), steps)
                    })?;
                    *target = Value::Error(Rc::new(error.message));
                    ip = handler.ip;
                }
            }
        }
    }

    fn read_u32(&self, code: &[u8], ip: &mut usize, steps: u64) -> Result<u32, RuntimeError> {
        let bytes = code
            .get(*ip..*ip + 4)
            .ok_or_else(|| self.failure(String::from("操作数被截断"), steps))?;
        *ip += 4;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_i64(&self, code: &[u8], ip: &mut usize, steps: u64) -> Result<i64, RuntimeError> {
        let bytes = code
            .get(*ip..*ip + 8)
            .ok_or_else(|| self.failure(String::from("操作数被截断"), steps))?;
        *ip += 8;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn failure(&self, message: String, steps: u64) -> RuntimeError {
        RuntimeError { message, steps }
    }

    /// Validates a machine-layer width: 1, 2, 4 and, for memory, also 8.
    fn width(
        &self,
        width: i64,
        operation: &str,
        eight: bool,
        steps: u64,
    ) -> Result<u8, RuntimeError> {
        if matches!(width, 1 | 2 | 4) || (eight && width == 8) {
            return Ok(width as u8);
        }
        let allowed = if eight { "一、二、四 或 八" } else { "一、二 或 四" };
        Err(self.failure(
            format!("{operation} 的宽度只能是 {allowed}，这里是 {width}"),
            steps,
        ))
    }

    /// Machine addresses are unsigned; the language only carries integers.
    fn address(&self, address: i64, operation: &str, steps: u64) -> Result<u64, RuntimeError> {
        u64::try_from(address).map_err(|_| {
            self.failure(
                format!("{operation} 的地址不能是负数：{address}"),
                steps,
            )
        })
    }

    /// I/O ports are 16-bit.
    fn port(&self, port: i64, operation: &str, steps: u64) -> Result<u16, RuntimeError> {
        u16::try_from(port).map_err(|_| {
            self.failure(
                format!("{operation} 的端口必须在 零 到 六万五千五百三十五 之间：{port}"),
                steps,
            )
        })
    }

    fn type_error(&self, operation: &str, left: &Value, right: &Value, steps: u64) -> RuntimeError {
        self.failure(
            format!(
                "{operation} 不能组合 {} 与 {}",
                left.type_name(),
                right.type_name()
            ),
            steps,
        )
    }
}

fn int_pair(left: &Value, right: &Value) -> Option<(i64, i64)> {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => Some((*a, *b)),
        _ => None,
    }
}

fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Int(number) => Some(*number),
        _ => None,
    }
}
