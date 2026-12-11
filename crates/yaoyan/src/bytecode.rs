//! Bytecode instruction set.
//!
//! Every instruction is a one-byte opcode followed by zero or more operands.
//! Integers are little-endian two's-complement 64-bit values, slot and jump
//! operands are little-endian 32-bit values. Jump targets are absolute byte
//! offsets in [`Program::code`]. The VM decodes this byte array directly.

/// Push an immediate 64-bit integer.
pub const PUSH_INT: u8 = 0x01;
/// Push the string constant with the given index.
pub const PUSH_STR: u8 = 0x02;
/// Push the unit value (used by statements and empty returns).
pub const PUSH_UNIT: u8 = 0x03;
/// Push a copy of a function-local slot.
pub const LOAD: u8 = 0x04;
/// Pop a value into a function-local slot.
pub const STORE: u8 = 0x05;
/// Push a copy of a module global.
pub const LOAD_GLOBAL: u8 = 0x06;
/// Pop a value into a module global.
pub const STORE_GLOBAL: u8 = 0x07;
/// Discard the top of the stack.
pub const POP: u8 = 0x08;
/// Integer addition, or string concatenation for two strings.
pub const ADD: u8 = 0x09;
/// Integer subtraction.
pub const SUB: u8 = 0x0a;
/// Integer multiplication.
pub const MUL: u8 = 0x0b;
/// Integer division; division by zero is a runtime error.
pub const DIV: u8 = 0x0c;
/// Integer remainder.
pub const MOD: u8 = 0x0d;
/// Integer negation.
pub const NEG: u8 = 0x0e;
/// Value equality.
pub const EQ: u8 = 0x0f;
/// Value inequality.
pub const NE: u8 = 0x10;
/// Integer less-than.
pub const LT: u8 = 0x11;
/// Integer less-or-equal.
pub const LE: u8 = 0x12;
/// Integer greater-than.
pub const GT: u8 = 0x13;
/// Integer greater-or-equal.
pub const GE: u8 = 0x14;
/// Logical negation of truthiness.
pub const NOT: u8 = 0x15;
/// Logical conjunction of truthiness.
pub const AND: u8 = 0x16;
/// Logical disjunction of truthiness.
pub const OR: u8 = 0x17;
/// Unconditional jump to an absolute code offset.
pub const JUMP: u8 = 0x18;
/// Pop a value and jump when it is not truthy.
pub const JUMP_IF_FALSE: u8 = 0x19;
/// Call a function; its arguments are on the stack.
pub const CALL: u8 = 0x1a;
/// Return the top of the stack from the current function.
pub const RETURN: u8 = 0x1b;
/// `SYS_OUT`: pop a value, format it and write one line.
pub const SAY: u8 = 0x1c;
/// Pop a value and push its textual form.
pub const TO_TEXT: u8 = 0x1d;
/// `SYS_TICKS`: push the platform tick counter.
pub const TICKS: u8 = 0x1e;
/// `SYS_EXIT`: pop a status and stop the program.
pub const EXIT: u8 = 0x1f;
/// Stop the program with status zero.
pub const HALT: u8 = 0x20;
/// Push a new empty list.
pub const LIST_NEW: u8 = 0x21;
/// Pop a value and append it to the list below it.
pub const LIST_PUSH: u8 = 0x22;
/// Push `list[index]`.
pub const LIST_GET: u8 = 0x23;
/// Store `value` at `list[index]`.
pub const LIST_SET: u8 = 0x24;
/// Pop a list and a separator and push the joined text.
pub const LIST_JOIN: u8 = 0x25;
/// Push the byte value at a text index.
pub const BYTE_AT: u8 = 0x26;
/// Push a byte range of a text value.
pub const SLICE: u8 = 0x27;
/// Push a one-byte text value for an ASCII code point.
pub const CHAR: u8 = 0x28;
/// Parse a decimal integer from text.
pub const PARSE_INT: u8 = 0x29;
/// Push the length of a text or a list.
pub const LEN: u8 = 0x2a;
/// `SYS_READ`: push the contents of a text file.
pub const READ_FILE: u8 = 0x2b;
/// `SYS_ARG`: push one program argument.
pub const ARG: u8 = 0x2c;
/// Push `未定`, the truth value that is neither yes nor no.
pub const PUSH_UNSURE: u8 = 0x2d;
/// Push whether a text value is written as a number.
pub const IS_NUMBER: u8 = 0x2e;
/// Bitwise and of two integers.
pub const BAND: u8 = 0x2f;
/// Bitwise or of two integers.
pub const BOR: u8 = 0x30;
/// Bitwise exclusive or of two integers.
pub const BXOR: u8 = 0x31;
/// Shift the left integer's bits left by the right integer, modulo 64.
pub const SHL: u8 = 0x32;
/// Arithmetic shift of the left integer's bits right, modulo 64.
pub const SHR: u8 = 0x33;
/// Invert every bit of an integer.
pub const BNOT: u8 = 0x34;
/// Read a list of byte values as one text; rejects values outside 0..=255 and
/// byte sequences that are not UTF-8.
pub const BUFFER_TEXT: u8 = 0x35;
/// Build a record: name constant index and field count operands; the stack
/// holds a field name and a field value for every field, in order.
pub const RECORD_NEW: u8 = 0x36;
/// Read one named field of a record; the operand is the field name constant.
pub const FIELD_GET: u8 = 0x37;
/// Write one named field of a record; the operand is the field name constant.
pub const FIELD_SET: u8 = 0x38;
/// Wrap a text reason into an error value.
pub const ERROR_NEW: u8 = 0x39;
/// Push whether a value is an error.
pub const ERROR_IS: u8 = 0x3a;
/// Push the reason of an error value.
pub const ERROR_TEXT: u8 = 0x3b;
/// Install a failure handler: a catch target and the local slot that receives
/// the error. A runtime failure jumps there instead of stopping the program.
pub const SET_HANDLER: u8 = 0x3c;
/// Drop the innermost failure handler.
pub const POP_HANDLER: u8 = 0x3d;
/// Read 1, 2, 4 or 8 bytes from a physical address: address, width.
pub const MEM_READ: u8 = 0x3e;
/// Write 1, 2, 4 or 8 bytes to a physical address: address, value, width.
pub const MEM_WRITE: u8 = 0x3f;
/// Read an I/O port of width 1, 2 or 4: port, width.
pub const PORT_IN: u8 = 0x40;
/// Write an I/O port of width 1, 2 or 4: port, value, width.
pub const PORT_OUT: u8 = 0x41;
/// Allow maskable interrupts on the current CPU.
pub const INT_ON: u8 = 0x42;
/// Mask maskable interrupts on the current CPU.
pub const INT_OFF: u8 = 0x43;
/// Load an interrupt descriptor table: the address of a 10-byte descriptor.
pub const LOAD_IDT: u8 = 0x44;
/// Halt the CPU until the next interrupt.
pub const MACHINE_HALT: u8 = 0x45;

/// One compiled function.
#[derive(Clone, Debug)]
pub struct Function {
    /// Fully qualified name, `module::name`.
    pub name: alloc::string::String,
    /// Number of parameters, also the number of leading local slots.
    pub params: u32,
    /// Total local slots, parameters included.
    pub slots: u32,
    /// Absolute byte offset of the first instruction.
    pub entry: u32,
}

/// A linked Yaoyan program: functions, bytecode, constants and global count.
#[derive(Clone, Debug, Default)]
pub struct Program {
    /// Every function reachable from [`Program::entry`].
    pub functions: alloc::vec::Vec<Function>,
    /// Encoded instruction bytes shared by all functions.
    pub code: alloc::vec::Vec<u8>,
    /// String literals referenced by `PUSH_STR`.
    pub constants: alloc::vec::Vec<alloc::string::String>,
    /// Number of module-level global slots, initialised to unit.
    pub globals: usize,
    /// Function index executed first.
    pub entry: u32,
}

impl Program {
    /// Number of encoded bytes, for boot reporting.
    pub fn byte_len(&self) -> usize {
        self.code.len()
    }
}
