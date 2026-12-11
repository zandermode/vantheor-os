//! Yaoyan system-call ABI.
//!
//! Bytecode reaches the outside world only through these numbered services,
//! implemented by the [`crate::Host`] passed to the VM. The numbering is part of
//! the Yaoyan ABI: changing a value changes the contract between a compiled Yaoyan
//! image and the platform that hosts it.
//!
//! | number | name        | arguments        | result           |
//! |--------|-------------|------------------|------------------|
//! | 1      | `SYS_OUT`   | one text line    | none             |
//! | 2      | `SYS_TICKS` | none             | unsigned counter |
//! | 3      | `SYS_EXIT`  | status integer   | program ends     |
//! | 4      | `SYS_READ`  | file path        | file text        |
//! | 5      | `SYS_ARG`   | argument index   | argument text    |
//!
//! `SYS_OUT` appends one newline; callers pass a complete line. `SYS_TICKS`
//! exposes the platform's monotonic tick counter. `SYS_EXIT` stops the program
//! with the given status instead of returning from the entry function.
//! `SYS_READ` and `SYS_ARG` let a program read its own source and its command
//! line, which is what a self-hosted compiler needs.

/// Write one text line to the program console.
pub const SYS_OUT: u8 = 1;

/// Read the platform monotonic tick counter.
pub const SYS_TICKS: u8 = 2;

/// Terminate the program with a status integer.
pub const SYS_EXIT: u8 = 3;

/// Read a text file into the program.
pub const SYS_READ: u8 = 4;

/// Read one program argument.
pub const SYS_ARG: u8 = 5;

/// Highest defined system-call number.
pub const SYS_MAX: u8 = SYS_ARG;
