//! External static libc smoke program.
//!
//! Compiled for `x86_64-unknown-linux-musl` with the standard Rust library, so
//! the resulting ELF is a real static musl libc binary that has no relationship
//! with the kernel's hand-written syscall wrappers. It prints through musl's
//! `stdout` and grows a `Vec` through the musl allocator, exercising the
//! external C runtime startup path.

use std::io::Write;

fn main() {
    let mut values: Vec<u32> = Vec::new();
    for value in 1..=64u32 {
        values.push(value);
    }
    let sum: u32 = values.iter().sum();
    println!("VANTHEOR external musl hello sum={sum}");
    let _ = std::io::stdout().flush();
}
