//! The program built by the repository's own toolchain.
//!
//! `kernel/build.rs` compiles `userland/toolchain_demo.c` with `crates/vacc`
//! (C subset to assembly) and `crates/vasm` (assembly to a linked ELF64 image),
//! then embeds the image here. Running it through `proc::spawn` proves the
//! output end to end: the compiler's bytes are executed by the scheduler, and
//! the text they print arrives on the serial port through `int 0x40`.

use core::fmt::Write;

use vantheor_serial::SerialPort;

/// Image produced at build time by `vacc` + `vasm`.
static PROGRAM: &[u8] = include_bytes!(env!("VANTHEOR_C_PROGRAM"));
/// Total image size, as reported by the linker.
const IMAGE_BYTES: &str = env!("VANTHEOR_C_IMAGE_BYTES");
/// Number of functions the compiler emitted.
const FUNCTIONS: &str = env!("VANTHEOR_C_FUNCTIONS");
/// Number of distinct string literals the compiler placed in `.rodata`.
const STRINGS: &str = env!("VANTHEOR_C_STRINGS");

/// Queues the compiled program and reports what the toolchain produced.
pub fn queue(serial: &mut SerialPort) -> Result<u32, &'static str> {
    let _ = writeln!(
        serial,
        "VANTHEOR toolchain: image bytes={} measured={IMAGE_BYTES} functions={FUNCTIONS} strings={STRINGS} entry=main compiler=vacc assembler=vasm linker=vld",
        PROGRAM.len()
    );
    let pid = crate::proc::spawn("c-demo", PROGRAM)?;
    let _ = writeln!(serial, "VANTHEOR toolchain: queued pid={pid} name=c-demo");
    Ok(pid)
}
