//! Value runtime for Yaoyan machine code.
//!
//! [`crate::machine`] lowers the integer core of a program to bare x86-64 and
//! leaves every operation that touches text, lists, records, errors or `未定` to
//! the runtime described here. This module defines both halves of that
//! contract: the value encoding the generated code carries in a 64-bit word and
//! the function table the loader binds with [`crate::machine::Image::bind_runtime`].
//!
//! # Value words
//!
//! * An integer is a bare `i64` in the word: `零` is `0`, `负一` is `-1`.
//! * Every other value is `OBJECT_TAG | index`, where `index` addresses an entry
//!   of the runtime's handle table. The tag occupies the top 16 bits, so an
//!   object word is `0x7FFE_0000_0000_0000 + index` and is recognized by
//!   `word >> 48 == 0x7FFE`. Negative integers keep the top 16 bits set to
//!   `0xFFFF` and stay integers. The only integers that collide with the tag are
//!   positives in the last `2^48` of the positive range; decoding an object word
//!   whose index is outside the table falls back to an integer, so such a value
//!   still behaves like the number it is.
//!
//! The handle table is a `Vec<Value>`: objects never move, because a word stores
//! an index, not an address. Text, lists, records and errors are the very same
//! [`Value`] variants the bytecode VM uses, so `言`, `转文`, equality, list
//! mutation and record sharing all behave exactly as they do in the interpreter.
//!
//! # Function table
//!
//! [`RuntimeAbi`] is a `#[repr(C)]` block whose address is written into every
//! call site by `Image::bind_runtime`:
//!
//! ```text
//! +0   *mut Runtime   the instance the shims act on
//! +8   *const u64     the constant table: one value word per string constant
//! +16  u64            the word for `空`
//! +24  u64            the word for `未定`
//! +32  function pointers, `SLOT_*` order
//! ```
//!
//! Each shim is `extern "C" fn(*mut RuntimeAbi, u64, u64, u64, u64) -> u64`, so
//! generated code passes the table in `rdi` and up to four value words in
//! `rsi`, `rdx`, `rcx`, `r8`; the result arrives in `rax`.
//!
//! Runtime failures (a wrong type, an index out of range, division by zero)
//! unwind exactly like the interpreter: the innermost `设护` entry remembers the
//! catching frame's `rbp`, `rsp`, catch address and local slot, so the shim
//! stores the error value in that slot and jumps there. Without a handler the
//! failure is recorded in [`Runtime::failure`] and the call answers `空`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::bytecode;
use crate::vm::{RecordValue, Value};

/// Top 16 bits of an object word.
pub const OBJECT_TAG: u64 = 0x7FFE_0000_0000_0000;
/// Low 48 bits address the handle table.
const OBJECT_INDEX_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Where the function pointer array starts inside [`RuntimeAbi`].
pub const FUNCTIONS_OFFSET: usize = 32;

/// Callable slot indices, in the order of [`RuntimeAbi::functions`].
pub const SLOT_OUT: usize = 0;
/// `转文`.
pub const SLOT_TO_TEXT: usize = 1;
/// `新建`.
pub const SLOT_LIST_NEW: usize = 2;
/// `添入`.
pub const SLOT_LIST_PUSH: usize = 3;
/// `取出`.
pub const SLOT_LIST_GET: usize = 4;
/// `改存`.
pub const SLOT_LIST_SET: usize = 5;
/// `连串`.
pub const SLOT_LIST_JOIN: usize = 6;
/// `长度`.
pub const SLOT_LEN: usize = 7;
/// `字节`.
pub const SLOT_BYTE_AT: usize = 8;
/// `截段`.
pub const SLOT_SLICE: usize = 9;
/// `取字`.
pub const SLOT_CHAR: usize = 10;
/// `认数`.
pub const SLOT_PARSE_INT: usize = 11;
/// `是数`.
pub const SLOT_IS_NUMBER: usize = 12;
/// `缓冲转文`.
pub const SLOT_BUFFER_TEXT: usize = 13;
/// `造物`.
pub const SLOT_RECORD_NEW: usize = 14;
/// `取物`.
pub const SLOT_FIELD_GET: usize = 15;
/// `存物`.
pub const SLOT_FIELD_SET: usize = 16;
/// `造错`.
pub const SLOT_ERROR_NEW: usize = 17;
/// `是错`.
pub const SLOT_ERROR_IS: usize = 18;
/// `错因`.
pub const SLOT_ERROR_TEXT: usize = 19;
/// `加`.
pub const SLOT_ADD: usize = 20;
/// `等`.
pub const SLOT_EQ: usize = 21;
/// `不等`.
pub const SLOT_NE: usize = 22;
/// `且`.
pub const SLOT_AND: usize = 23;
/// `或`.
pub const SLOT_OR: usize = 24;
/// `小于`/`不大于`/`大于`/`不小于`, the operation in `rsi`.
pub const SLOT_COMPARE: usize = 25;
/// Integer and bitwise binary operations, the opcode in `rsi`.
pub const SLOT_BINARY: usize = 26;
/// Unary operations, the opcode in `rsi`.
pub const SLOT_UNARY: usize = 27;
/// `此刻`.
pub const SLOT_TICKS: usize = 28;
/// `读文`.
pub const SLOT_READ_FILE: usize = 29;
/// `取参`.
pub const SLOT_ARG: usize = 30;
/// Installs a `试` handler: catch address, slot index, `rbp`, `rsp`.
pub const SLOT_SET_HANDLER: usize = 31;
/// Drops the innermost handler.
pub const SLOT_POP_HANDLER: usize = 32;
/// Drops every handler installed by the returning frame.
pub const SLOT_TRIM: usize = 33;
/// Appends one field while `造物` builds a record.
pub const SLOT_FIELD_ADD: usize = 34;
/// Number of callable slots.
pub const SLOT_COUNT: usize = 35;

/// One runtime entry point.
pub type AbiFn = extern "sysv64" fn(*mut RuntimeAbi, u64, u64, u64, u64) -> u64;

/// The table generated code calls through, bound by `Image::bind_runtime`.
#[repr(C)]
pub struct RuntimeAbi {
    /// The instance every shim acts on.
    pub runtime: *mut Runtime,
    /// Constant table: one value word per string constant of the program.
    pub constants: *const u64,
    /// The word for `空`.
    pub unit: u64,
    /// The word for `未定`.
    pub unsure: u64,
    /// `SLOT_*` entry points.
    pub functions: [AbiFn; SLOT_COUNT],
}

impl RuntimeAbi {
    fn empty() -> Self {
        Self {
            runtime: core::ptr::null_mut(),
            constants: core::ptr::null(),
            unit: 0,
            unsure: 0,
            functions: FUNCTIONS,
        }
    }
}

/// A `试` handler: where to resume, which slot receives the error, and the
/// stack state of the installing frame.
#[derive(Clone, Copy)]
struct Handler {
    catch: u64,
    slot: u64,
    rbp: u64,
    rsp: u64,
}

impl Handler {
    /// Absolute address of the local slot that receives the error value.
    fn slot_address(&self) -> u64 {
        self.rbp.wrapping_sub(8 * (self.slot + 1))
    }
}

/// The value runtime behind a machine-code image.
///
/// A host creates one, hands its constants over with [`Runtime::prepare`],
/// binds [`Runtime::abi_ptr`] into the image and calls the entry task. Output
/// lines and failures are read back afterwards, which is what the host test
/// compares against the bytecode VM.
pub struct Runtime {
    objects: Vec<Value>,
    constants: Vec<u64>,
    /// Lines written by `言`, in order.
    pub lines: Vec<String>,
    /// Value `此刻` answers.
    pub ticks: u64,
    /// Files `读文` may read.
    pub files: BTreeMap<String, String>,
    /// Arguments `取参` may read.
    pub args: Vec<String>,
    handlers: Vec<Handler>,
    failure: Option<String>,
    abi: RuntimeAbi,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// Creates a runtime with the `空` and `未定` handles ready.
    pub fn new() -> Self {
        let mut runtime = Self {
            objects: Vec::new(),
            constants: Vec::new(),
            lines: Vec::new(),
            ticks: 0,
            files: BTreeMap::new(),
            args: Vec::new(),
            handlers: Vec::new(),
            failure: None,
            abi: RuntimeAbi::empty(),
        };
        let unit = runtime.word(Value::Unit);
        let unsure = runtime.word(Value::Unsure);
        runtime.abi.unit = unit;
        runtime.abi.unsure = unsure;
        runtime
    }

    /// Builds the constant table the image reads for `PUSH_STR`.
    pub fn prepare(&mut self, constants: &[String]) {
        self.constants.clear();
        for text in constants {
            let word = self.word(Value::Str(text.clone()));
            self.constants.push(word);
        }
    }

    /// Address of the ABI block. Call it once the runtime is in its final place
    /// and do not move the runtime afterwards.
    pub fn abi_ptr(&mut self) -> u64 {
        self.abi.runtime = self as *mut Runtime;
        self.abi.constants = self.constants.as_ptr();
        &mut self.abi as *mut RuntimeAbi as u64
    }

    /// The first failure that found no `试` handler, if any.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Number of live handles, for host reporting.
    pub fn handles(&self) -> usize {
        self.objects.len()
    }

    fn word(&mut self, value: Value) -> u64 {
        match value {
            Value::Int(number) => number as u64,
            other => {
                let index = self.objects.len() as u64;
                self.objects.push(other);
                OBJECT_TAG | (index & OBJECT_INDEX_MASK)
            }
        }
    }

    fn value(&self, word: u64) -> Value {
        if word >> 48 == OBJECT_TAG >> 48 {
            let index = (word & OBJECT_INDEX_MASK) as usize;
            if let Some(value) = self.objects.get(index) {
                return value.clone();
            }
        }
        Value::Int(word as i64)
    }

    fn unit_word(&self) -> u64 {
        self.abi.unit
    }

    /// Stores an error value in the innermost handler's slot and resumes there.
    ///
    /// Without a handler the failure is recorded and the call answers `空`, the
    /// same way a host without a `试` block sees the program stop in the VM.
    fn raise(&mut self, message: String) -> u64 {
        if let Some(handler) = self.handlers.pop() {
            let word = self.word(Value::Error(Rc::new(message)));
            unsafe {
                (handler.slot_address() as *mut u64).write(word);
            }
            unsafe {
                core::arch::asm!(
                    "mov rsp, r12",
                    "mov rbp, r13",
                    "jmp r14",
                    in("r12") handler.rsp,
                    in("r13") handler.rbp,
                    in("r14") handler.catch,
                    options(noreturn)
                );
            }
        }
        self.failure = Some(message);
        self.unit_word()
    }

    fn out(&mut self, value: u64) -> u64 {
        let line = self.value(value).as_text();
        self.lines.push(line);
        self.unit_word()
    }

    fn to_text(&mut self, value: u64) -> u64 {
        let text = self.value(value).as_text();
        self.word(Value::Str(text))
    }

    fn list_new(&mut self) -> u64 {
        self.word(Value::list())
    }

    fn list_push(&mut self, list: u64, value: u64) -> u64 {
        let list = self.value(list);
        let value = self.value(value);
        match list {
            Value::List(items) => {
                items.borrow_mut().push(value);
                self.unit_word()
            }
            other => self.raise(format!("`添入` 需要清单，实际是 {}", other.type_name())),
        }
    }

    fn list_get(&mut self, list: u64, index: u64) -> u64 {
        let list = self.value(list);
        let index = self.value(index);
        let items = match list {
            Value::List(items) => items,
            other => return self.raise(format!("取下标需要清单，实际是 {}", other.type_name())),
        };
        let position = match index {
            Value::Int(position) => position,
            other => {
                return self.raise(format!("清单下标必须是整数，实际是 {}", other.type_name()))
            }
        };
        if position < 0 {
            return self.raise(format!("清单下标 {position} 越界"));
        }
        let position = position as usize;
        let value = items.borrow().get(position).cloned();
        match value {
            Some(value) => self.word(value),
            None => self.raise(format!("清单下标 {position} 越界")),
        }
    }

    fn list_set(&mut self, list: u64, index: u64, value: u64) -> u64 {
        let list = self.value(list);
        let index = self.value(index);
        let value = self.value(value);
        let items = match list {
            Value::List(items) => items,
            other => return self.raise(format!("取下标需要清单，实际是 {}", other.type_name())),
        };
        let position = match index {
            Value::Int(position) => position,
            other => {
                return self.raise(format!("清单下标必须是整数，实际是 {}", other.type_name()))
            }
        };
        if position < 0 {
            return self.raise(format!("清单下标 {position} 越界"));
        }
        let position = position as usize;
        let mut items = items.borrow_mut();
        match items.get_mut(position) {
            Some(target) => {
                *target = value;
                self.unit_word()
            }
            None => self.raise(format!("清单下标 {position} 越界")),
        }
    }

    fn list_join(&mut self, list: u64, separator: u64) -> u64 {
        let list = self.value(list);
        let separator = match self.value(separator) {
            Value::Str(separator) => separator,
            other => {
                return self.raise(format!(
                    "`连串` 的分隔符必须是文本，实际是 {}",
                    other.type_name()
                ))
            }
        };
        let items = match list {
            Value::List(items) => items,
            other => return self.raise(format!("`连串` 需要清单，实际是 {}", other.type_name())),
        };
        let items = items.borrow();
        let mut text = String::new();
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                text.push_str(&separator);
            }
            text.push_str(&item.as_text());
        }
        self.word(Value::Str(text))
    }

    fn len(&mut self, value: u64) -> u64 {
        let length = match self.value(value) {
            Value::Str(text) => text.len(),
            Value::List(items) => items.borrow().len(),
            other => return self.raise(format!("`长度` 不支持 {} 类型", other.type_name())),
        };
        length as i64 as u64
    }

    fn byte_at(&mut self, text: u64, index: u64) -> u64 {
        let text = match self.value(text) {
            Value::Str(text) => text,
            other => return self.raise(format!("`字节` 需要文本，实际是 {}", other.type_name())),
        };
        let index = match self.value(index) {
            Value::Int(index) => index,
            other => {
                return self.raise(format!("字节下标必须是整数，实际是 {}", other.type_name()))
            }
        };
        match usize::try_from(index)
            .ok()
            .and_then(|index| text.as_bytes().get(index))
        {
            Some(byte) => *byte as i64 as u64,
            None => self.raise(format!("字节下标 {index} 越界")),
        }
    }

    fn slice(&mut self, text: u64, from: u64, count: u64) -> u64 {
        let text = match self.value(text) {
            Value::Str(text) => text,
            other => return self.raise(format!("`截段` 需要文本，实际是 {}", other.type_name())),
        };
        let (from, count) = match (self.value(from), self.value(count)) {
            (Value::Int(from), Value::Int(count)) => (from, count),
            _ => return self.raise(String::from("`截段` 的边界必须是整数")),
        };
        let start = usize::try_from(from).unwrap_or(usize::MAX);
        let length = usize::try_from(count).unwrap_or(usize::MAX);
        let end = start.checked_add(length).unwrap_or(usize::MAX);
        let Some(part) = text.as_bytes().get(start..end) else {
            return self.raise(format!(
                "`截段` 范围 {from}+{count} 超过 {} 字节",
                text.len()
            ));
        };
        match core::str::from_utf8(part) {
            Ok(part) => {
                let text = String::from(part);
                self.word(Value::Str(text))
            }
            Err(_) => self.raise(String::from("`截段` 切断了文本字符")),
        }
    }

    fn char(&mut self, code: u64) -> u64 {
        let code = match self.value(code) {
            Value::Int(code) => code,
            other => {
                return self.raise(format!(
                    "`取字` 的码点必须是整数，实际是 {}",
                    other.type_name()
                ))
            }
        };
        match u32::try_from(code).ok().and_then(char::from_u32) {
            Some(point) => {
                let text = String::from(point);
                self.word(Value::Str(text))
            }
            None => self.raise(format!("`取字` 的码点 {code} 不是一个字符")),
        }
    }

    fn parse_int(&mut self, value: u64) -> u64 {
        let text = match self.value(value) {
            Value::Str(text) => text,
            other => return self.raise(format!("`认数` 需要文本，实际是 {}", other.type_name())),
        };
        match crate::numeral::parse_number(text.trim()) {
            Some(number) => number as u64,
            None => self.raise(format!("`{text}` 不是数字")),
        }
    }

    fn is_number(&mut self, value: u64) -> u64 {
        let text = match self.value(value) {
            Value::Str(text) => text,
            other => return self.raise(format!("`是数` 需要文本，实际是 {}", other.type_name())),
        };
        crate::numeral::parse_number(text.trim()).is_some() as u64
    }

    fn buffer_text(&mut self, value: u64) -> u64 {
        let items = match self.value(value) {
            Value::List(items) => items,
            other => {
                return self.raise(format!("`缓冲转文` 需要缓冲，实际是 {}", other.type_name()))
            }
        };
        let mut bytes = Vec::new();
        for item in items.borrow().iter() {
            let Value::Int(number) = item else {
                return self.raise(format!(
                    "缓冲里的字节必须是整数，实际是 {}",
                    item.type_name()
                ));
            };
            match u8::try_from(*number) {
                Ok(byte) => bytes.push(byte),
                Err(_) => {
                    return self.raise(format!("缓冲里的值 {number} 不在 0 到 255 之间"))
                }
            }
        }
        match String::from_utf8(bytes) {
            Ok(text) => self.word(Value::Str(text)),
            Err(_) => self.raise(String::from("缓冲里的字节不构成 UTF-8 文本")),
        }
    }

    fn record_new(&mut self, name: u64) -> u64 {
        let name = match self.value(name) {
            Value::Str(name) => name,
            other => {
                return self.raise(format!("造物的字段名必须是文本，实际是 {}", other.type_name()))
            }
        };
        self.word(Value::Record(Rc::new(RecordValue {
            name,
            fields: core::cell::RefCell::new(Vec::new()),
        })))
    }

    fn field_get(&mut self, record: u64, field: u64) -> u64 {
        let record = self.value(record);
        let field = match self.value(field) {
            Value::Str(field) => field,
            other => {
                return self.raise(format!("造物的字段名必须是文本，实际是 {}", other.type_name()))
            }
        };
        let record = match record {
            Value::Record(record) => record,
            other => return self.raise(format!("`之` 左边需要记录，实际是 {}", other.type_name())),
        };
        let fields = record.fields.borrow();
        match fields.iter().find(|(name, _)| *name == field) {
            Some((_, value)) => {
                let value = value.clone();
                drop(fields);
                self.word(value)
            }
            None => {
                let name = record.name.clone();
                drop(fields);
                self.raise(format!("`{name}` 没有字段 `{field}`"))
            }
        }
    }

    fn field_set(&mut self, record: u64, field: u64, value: u64) -> u64 {
        let record = self.value(record);
        let field = match self.value(field) {
            Value::Str(field) => field,
            other => {
                return self.raise(format!("造物的字段名必须是文本，实际是 {}", other.type_name()))
            }
        };
        let value = self.value(value);
        let record = match record {
            Value::Record(record) => record,
            other => return self.raise(format!("`之` 左边需要记录，实际是 {}", other.type_name())),
        };
        let mut fields = record.fields.borrow_mut();
        match fields.iter_mut().find(|(name, _)| *name == field) {
            Some(target) => {
                target.1 = value;
                self.unit_word()
            }
            None => {
                let name = record.name.clone();
                drop(fields);
                self.raise(format!("`{name}` 没有字段 `{field}`"))
            }
        }
    }

    /// Adds a field while `造物` builds the record.
    ///
    /// The compiler pushes fields in declaration order, so the generated code
    /// pops them last-first; inserting at the front restores the order the
    /// interpreter keeps, which `言` and equality both observe.
    fn field_add(&mut self, record: u64, field: u64, value: u64) -> u64 {
        let record = self.value(record);
        let field = match self.value(field) {
            Value::Str(field) => field,
            other => {
                return self.raise(format!("造物的字段名必须是文本，实际是 {}", other.type_name()))
            }
        };
        let value = self.value(value);
        match record {
            Value::Record(record) => {
                record.fields.borrow_mut().insert(0, (field, value));
                self.unit_word()
            }
            other => self.raise(format!("`之` 左边需要记录，实际是 {}", other.type_name())),
        }
    }

    fn error_new(&mut self, reason: u64) -> u64 {
        let reason = match self.value(reason) {
            Value::Str(reason) => reason,
            other => {
                return self.raise(format!("`错误` 的原因必须是文本，实际是 {}", other.type_name()))
            }
        };
        self.word(Value::Error(Rc::new(reason)))
    }

    fn error_is(&mut self, value: u64) -> u64 {
        matches!(self.value(value), Value::Error(_)) as i64 as u64
    }

    fn error_text(&mut self, value: u64) -> u64 {
        match self.value(value) {
            Value::Error(reason) => {
                let text = (*reason).clone();
                self.word(Value::Str(text))
            }
            other => self.raise(format!("`错因` 需要错误值，实际是 {}", other.type_name())),
        }
    }

    fn add(&mut self, left: u64, right: u64) -> u64 {
        match (self.value(left), self.value(right)) {
            (Value::Int(a), Value::Int(b)) => match a.checked_add(b) {
                Some(sum) => sum as u64,
                None => self.raise(String::from("整数溢出")),
            },
            (Value::Str(mut a), Value::Str(b)) => {
                a.push_str(&b);
                self.word(Value::Str(a))
            }
            (left, right) => self.raise(type_error("加", &left, &right)),
        }
    }

    fn eq(&mut self, left: u64, right: u64, equal: bool) -> u64 {
        let left = self.value(left);
        let right = self.value(right);
        if left == Value::Unsure || right == Value::Unsure {
            return self.word(Value::Unsure);
        }
        let same = left == right;
        (same == equal) as u64
    }

    fn and(&mut self, left: u64, right: u64) -> u64 {
        let left = self.value(left).known();
        let right = self.value(right).known();
        match (left, right) {
            (Some(false), _) | (_, Some(false)) => 0_u64,
            (Some(true), Some(true)) => 1_u64,
            _ => self.word(Value::Unsure),
        }
    }

    fn or(&mut self, left: u64, right: u64) -> u64 {
        let left = self.value(left).known();
        let right = self.value(right).known();
        match (left, right) {
            (Some(true), _) | (_, Some(true)) => 1_u64,
            (Some(false), Some(false)) => 0_u64,
            _ => self.word(Value::Unsure),
        }
    }

    fn compare(&mut self, op: u64, left: u64, right: u64) -> u64 {
        let left = self.value(left);
        let right = self.value(right);
        if left == Value::Unsure || right == Value::Unsure {
            return self.word(Value::Unsure);
        }
        let (a, b) = match (&left, &right) {
            (Value::Int(a), Value::Int(b)) => (*a, *b),
            _ => return self.raise(type_error("比较", &left, &right)),
        };
        let result = match op as u8 {
            bytecode::LT => a < b,
            bytecode::LE => a <= b,
            bytecode::GT => a > b,
            _ => a >= b,
        };
        result as u64
    }

    fn int_pair(&mut self, op: &str, left: u64, right: u64) -> Option<(i64, i64)> {
        let left = self.value(left);
        let right = self.value(right);
        match (&left, &right) {
            (Value::Int(a), Value::Int(b)) => Some((*a, *b)),
            _ => {
                self.raise(type_error(op, &left, &right));
                None
            }
        }
    }

    fn binary(&mut self, op: u64, left: u64, right: u64) -> u64 {
        let op = op as u8;
        let operation = match op {
            bytecode::SUB => "减",
            bytecode::MUL => "乘",
            bytecode::DIV => "除以",
            bytecode::MOD => "取余",
            bytecode::BAND | bytecode::BOR | bytecode::BXOR => "位运算",
            _ => "移位",
        };
        let Some((a, b)) = self.int_pair(operation, left, right) else {
            return self.unit_word();
        };
        let value = match op {
            bytecode::SUB => a.checked_sub(b),
            bytecode::MUL => a.checked_mul(b),
            bytecode::DIV => {
                if b == 0 {
                    return self.raise(String::from("除零"));
                }
                a.checked_div(b)
            }
            bytecode::MOD => {
                if b == 0 {
                    return self.raise(String::from("除零"));
                }
                a.checked_rem(b)
            }
            bytecode::BAND => Some(a & b),
            bytecode::BOR => Some(a | b),
            bytecode::BXOR => Some(a ^ b),
            bytecode::SHL => Some(a.wrapping_shl((b as u64 & 63) as u32)),
            _ => Some(a >> ((b as u64 & 63) as u32)),
        };
        match value {
            Some(value) => value as u64,
            None => self.raise(String::from("整数溢出")),
        }
    }

    fn unary(&mut self, op: u64, value: u64) -> u64 {
        let value = self.value(value);
        match (op as u8, &value) {
            (bytecode::NEG, Value::Int(number)) => match number.checked_neg() {
                Some(value) => value as u64,
                None => self.raise(String::from("整数溢出")),
            },
            (bytecode::NEG, other) => {
                self.raise(format!("不能对 {} 取负", other.type_name()))
            }
            (bytecode::BNOT, Value::Int(number)) => !*number as u64,
            (bytecode::BNOT, other) => {
                self.raise(format!("不能对 {} 取位非", other.type_name()))
            }
            (_, other) => match other.known() {
                None => self.word(Value::Unsure),
                Some(truth) => (!truth) as u64,
            },
        }
    }

    fn ticks(&mut self) -> u64 {
        self.ticks.min(i64::MAX as u64)
    }

    fn read_file(&mut self, path: u64) -> u64 {
        let path = match self.value(path) {
            Value::Str(path) => path,
            other => return self.raise(format!("`读文` 的路径必须是文本，实际是 {}", other.type_name())),
        };
        match self.files.get(&path).cloned() {
            Some(text) => self.word(Value::Str(text)),
            None => {
                let message = format!("宿主上没有 `{path}`");
                self.raise(format!("SYS_READ：{message}"))
            }
        }
    }

    fn arg(&mut self, index: u64) -> u64 {
        let index = match self.value(index) {
            Value::Int(index) => index,
            other => {
                return self.raise(format!(
                    "`取参` 的下标必须是整数，实际是 {}",
                    other.type_name()
                ))
            }
        };
        if index < 0 {
            return self.raise(format!("`取参` 的下标 {index} 越界"));
        }
        let text = self.args.get(index as usize).cloned().unwrap_or_default();
        self.word(Value::Str(text))
    }

    fn set_handler(&mut self, catch: u64, slot: u64, rbp: u64, rsp: u64) -> u64 {
        self.handlers.push(Handler {
            catch,
            slot,
            rbp,
            rsp,
        });
        self.unit_word()
    }

    fn pop_handler(&mut self) -> u64 {
        self.handlers.pop();
        self.unit_word()
    }

    fn trim(&mut self, rbp: u64) -> u64 {
        while let Some(handler) = self.handlers.last() {
            if handler.rbp <= rbp {
                self.handlers.pop();
            } else {
                break;
            }
        }
        self.unit_word()
    }
}

fn type_error(operation: &str, left: &Value, right: &Value) -> String {
    format!(
        "{operation} 不能组合 {} 与 {}",
        left.type_name(),
        right.type_name()
    )
}

const FUNCTIONS: [AbiFn; SLOT_COUNT] = [
    shim_out,
    shim_to_text,
    shim_list_new,
    shim_list_push,
    shim_list_get,
    shim_list_set,
    shim_list_join,
    shim_len,
    shim_byte_at,
    shim_slice,
    shim_char,
    shim_parse_int,
    shim_is_number,
    shim_buffer_text,
    shim_record_new,
    shim_field_get,
    shim_field_set,
    shim_error_new,
    shim_error_is,
    shim_error_text,
    shim_add,
    shim_eq,
    shim_ne,
    shim_and,
    shim_or,
    shim_compare,
    shim_binary,
    shim_unary,
    shim_ticks,
    shim_read_file,
    shim_arg,
    shim_set_handler,
    shim_pop_handler,
    shim_trim,
    shim_field_add,
];

fn runtime(abi: *mut RuntimeAbi) -> &'static mut Runtime {
    // The ABI block is created by `Runtime::abi_ptr` and lives as long as the
    // image; the runtime is single threaded, so one mutable borrow is correct.
    unsafe { &mut *(*abi).runtime }
}

extern "sysv64" fn shim_out(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).out(a)
}

extern "sysv64" fn shim_to_text(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).to_text(a)
}

extern "sysv64" fn shim_list_new(abi: *mut RuntimeAbi, _a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).list_new()
}

extern "sysv64" fn shim_list_push(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).list_push(a, b)
}

extern "sysv64" fn shim_list_get(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).list_get(a, b)
}

extern "sysv64" fn shim_list_set(
    abi: *mut RuntimeAbi,
    a: u64,
    b: u64,
    c: u64,
    _d: u64,
) -> u64 {
    runtime(abi).list_set(a, b, c)
}

extern "sysv64" fn shim_list_join(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).list_join(a, b)
}

extern "sysv64" fn shim_len(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).len(a)
}

extern "sysv64" fn shim_byte_at(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).byte_at(a, b)
}

extern "sysv64" fn shim_slice(abi: *mut RuntimeAbi, a: u64, b: u64, c: u64, _d: u64) -> u64 {
    runtime(abi).slice(a, b, c)
}

extern "sysv64" fn shim_char(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).char(a)
}

extern "sysv64" fn shim_parse_int(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).parse_int(a)
}

extern "sysv64" fn shim_is_number(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).is_number(a)
}

extern "sysv64" fn shim_buffer_text(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).buffer_text(a)
}

extern "sysv64" fn shim_record_new(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).record_new(a)
}

extern "sysv64" fn shim_field_get(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).field_get(a, b)
}

extern "sysv64" fn shim_field_set(
    abi: *mut RuntimeAbi,
    a: u64,
    b: u64,
    c: u64,
    _d: u64,
) -> u64 {
    runtime(abi).field_set(a, b, c)
}

extern "sysv64" fn shim_error_new(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).error_new(a)
}

extern "sysv64" fn shim_error_is(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).error_is(a)
}

extern "sysv64" fn shim_error_text(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).error_text(a)
}

extern "sysv64" fn shim_add(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).add(a, b)
}

extern "sysv64" fn shim_eq(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).eq(a, b, true)
}

extern "sysv64" fn shim_ne(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).eq(a, b, false)
}

extern "sysv64" fn shim_and(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).and(a, b)
}

extern "sysv64" fn shim_or(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).or(a, b)
}

extern "sysv64" fn shim_compare(abi: *mut RuntimeAbi, a: u64, b: u64, c: u64, _d: u64) -> u64 {
    runtime(abi).compare(a, b, c)
}

extern "sysv64" fn shim_binary(abi: *mut RuntimeAbi, a: u64, b: u64, c: u64, _d: u64) -> u64 {
    runtime(abi).binary(a, b, c)
}

extern "sysv64" fn shim_unary(abi: *mut RuntimeAbi, a: u64, b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).unary(a, b)
}

extern "sysv64" fn shim_ticks(abi: *mut RuntimeAbi, _a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).ticks()
}

extern "sysv64" fn shim_read_file(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).read_file(a)
}

extern "sysv64" fn shim_arg(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).arg(a)
}

extern "sysv64" fn shim_set_handler(
    abi: *mut RuntimeAbi,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
) -> u64 {
    runtime(abi).set_handler(a, b, c, d)
}

extern "sysv64" fn shim_pop_handler(abi: *mut RuntimeAbi, _a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).pop_handler()
}

extern "sysv64" fn shim_trim(abi: *mut RuntimeAbi, a: u64, _b: u64, _c: u64, _d: u64) -> u64 {
    runtime(abi).trim(a)
}

extern "sysv64" fn shim_field_add(abi: *mut RuntimeAbi, a: u64, b: u64, c: u64, _d: u64) -> u64 {
    runtime(abi).field_add(a, b, c)
}
