//! Native VANTHEOR user program: eleven processes live at the same time.
//!
//! The process table used to hold eight slots. This program forks ten children
//! one after another, so the parent and all children coexist: the kernel has to
//! grow its heap-backed table instead of rejecting the eleventh process.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_FORK: u64 = 5;
const SYS_WAIT: u64 = 6;
/// Children forked before the parent starts reaping them.
const CHILDREN: u64 = 10;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[inline(always)]
unsafe fn call(number: u64, first: u64, second: u64, third: u64) -> u64 {
    let result: u64;
    // SAFETY: The syscall gate saves the whole trap frame and returns through
    // iretq, so no callee-saved register changes behind our back.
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

fn exit(status: u64) -> ! {
    // SAFETY: Exit never returns to this program.
    unsafe {
        call(SYS_EXIT, status, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    write(b"VANTHEOR proc: many begin\n");
    let mut started = 0u64;
    while started < CHILDREN {
        // SAFETY: fork only asks the kernel for a copy of this address space.
        let child = unsafe { call(SYS_FORK, 0, 0, 0) };
        if child == u64::MAX {
            write(b"VANTHEOR proc: many fork failed\n");
            exit(8);
        }
        if child == 0 {
            // Child branch: its own copy of the code and stack, zero returned
            // here and its own pid in the kernel. It leaves at once so the
            // parent has a zombie to reap for every fork it made.
            write(b"VANTHEOR proc: many child running\n");
            exit(0);
        }
        started += 1;
    }
    write(b"VANTHEOR proc: many forked all\n");
    let mut reaped = 0u64;
    while reaped < started {
        // SAFETY: a zero pid waits for any child of this process.
        let status = unsafe { call(SYS_WAIT, 0, 0, 0) };
        if status == u64::MAX {
            write(b"VANTHEOR proc: many wait failed\n");
            exit(4);
        }
        reaped += 1;
    }
    write(b"VANTHEOR proc: many reaped all\n");
    exit(0)
}
