//! Native VANTHEOR user program: forks, reaps the child, reports the status.
//!
//! Built and installed like the other native programs. It exercises the real
//! `fork` and `wait` syscalls: the kernel copies this address space, schedules
//! parent and child independently, and hands the child's exit status back to
//! the parent through a blocking `wait`.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_FORK: u64 = 5;
const SYS_WAIT: u64 = 6;
const CHILD_STATUS: u64 = 5;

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
    write(b"VANTHEOR proc: fork test begin\n");
    // SAFETY: fork only asks the kernel for a copy of this address space.
    let child = unsafe { call(SYS_FORK, 0, 0, 0) };
    if child == u64::MAX {
        write(b"VANTHEOR proc: fork failed\n");
        exit(9);
    }
    if child == 0 {
        // Child branch: its own copy of the code and stack, child pid in the
        // kernel, zero returned here.
        write(b"VANTHEOR proc: fork child running\n");
        exit(CHILD_STATUS);
    }

    write(b"VANTHEOR proc: fork parent waiting\n");
    // SAFETY: wait blocks on the child this process just forked.
    let status = unsafe { call(SYS_WAIT, child, 0, 0) };
    if status == CHILD_STATUS {
        write(b"VANTHEOR proc: fork parent reaped child\n");
        exit(0);
    }
    write(b"VANTHEOR proc: fork parent saw wrong status\n");
    exit(4)
}
