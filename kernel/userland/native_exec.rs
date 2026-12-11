//! Native VANTHEOR user program: replaces itself with an installed program.
//!
//! `exec` names a file in the `/apps` volume; the kernel loads that ELF into a
//! fresh address space for the same process and resumes ring 3 at its entry.
//! The program below only returns from the syscall when the replacement was
//! rejected, so a boot that prints `echo here and leaving` afterwards proves
//! the kernel really swapped images instead of running this code twice.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_EXEC: u64 = 7;
/// Program installed into the data volume as `/apps/echo`.
const TARGET: &[u8] = b"echo";

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[inline(always)]
unsafe fn call(number: u64, first: u64, second: u64, third: u64) -> u64 {
    let result: u64;
    // SAFETY: The syscall gate preserves the caller's registers.
    unsafe {
        asm!(
            "int 0x40",
            inlateout("rax") number => result,
            inlateout("rdi") first => _,
            inlateout("rsi") second => _,
            inlateout("rdx") third => _,
            options(nostack),
        );
    }
    result
}

fn write(bytes: &[u8]) {
    // SAFETY: `bytes` lives in this program's own read-only data.
    unsafe {
        call(SYS_WRITE, 1, bytes.as_ptr() as u64, bytes.len() as u64);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    write(b"VANTHEOR proc: exec test begin\n");
    // SAFETY: exec replaces this image; it returns only on failure.
    unsafe {
        call(SYS_EXEC, TARGET.as_ptr() as u64, TARGET.len() as u64, 0);
    }
    write(b"VANTHEOR proc: exec failed\n");
    // SAFETY: Exit never returns to this program.
    unsafe {
        call(SYS_EXIT, 8, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}
