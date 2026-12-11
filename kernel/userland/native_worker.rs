//! Native VANTHEOR user program: prints three progress lines and yields.
//!
//! Built by the kernel build script into a static ELF64 image for the fixed
//! user window, then installed into the VANTHEOR FS data volume. The kernel
//! loads it from that file on demand, so this program is not part of any kernel
//! code path: it is a real user-space executable.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[inline(always)]
unsafe fn call(number: u64, first: u64, second: u64, third: u64) -> u64 {
    let result: u64;
    // SAFETY: The kernel's syscall gate saves the whole trap frame and returns
    // through iretq, so no callee-saved register changes behind our back.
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
        call(1, 1, bytes.as_ptr() as u64, bytes.len() as u64);
    }
}

fn yield_cpu() {
    // SAFETY: The yield syscall only asks the scheduler for another process.
    unsafe {
        call(3, 0, 0, 0);
    }
}

/// Blocks until `ticks` scheduler ticks passed, freeing the CPU meanwhile.
fn sleep(ticks: u64) {
    // SAFETY: The sleep syscall only parks this process on the ready queue.
    unsafe {
        call(4, ticks, 0, 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    write(b"VANTHEOR proc: worker step 1\n");
    sleep(300);
    write(b"VANTHEOR proc: worker step 2\n");
    yield_cpu();
    write(b"VANTHEOR proc: worker step 3\n");
    // SAFETY: Exit never returns to this program.
    unsafe {
        call(0, 7, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}
