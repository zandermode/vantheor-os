//! Native VANTHEOR user program: a parent and a child exchange bytes through a
//! kernel pipe.
//!
//! The sequence is the Unix one: `pipe` returns two descriptors, `fork` gives
//! the child a copy of them, each side closes the end it does not need, the
//! child writes and exits, and the parent reads the payload, sees EOF once the
//! last writer is gone, and reaps the child. Both the blocking read and the
//! copy-on-write stack are exercised, because the receive buffer lives on the
//! stack the two processes share until one of them writes to it.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_FORK: u64 = 5;
const SYS_WAIT: u64 = 6;
const SYS_SLEEP: u64 = 4;
const SYS_PIPE: u64 = 8;
const SYS_READ: u64 = 9;
const SYS_CLOSE: u64 = 10;
const CHILD_STATUS: u64 = 3;
const PAYLOAD: &[u8] = b"pipe payload: hello from child\n";
const BUFFER_BYTES: usize = 64;
const MAX_DESCRIPTOR: u64 = 0xffff;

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
    write(b"VANTHEOR proc: pipe test begin\n");
    // SAFETY: Every call below only asks the kernel for pipe work.
    let packed = unsafe { call(SYS_PIPE, 0, 0, 0) };
    if packed == u64::MAX {
        write(b"VANTHEOR proc: pipe failed\n");
        exit(8);
    }
    let read_fd = packed & MAX_DESCRIPTOR;
    let write_fd = packed >> 32;

    // SAFETY: fork only asks the kernel for a copy-on-write copy of this space.
    let child = unsafe { call(SYS_FORK, 0, 0, 0) };
    if child == u64::MAX {
        write(b"VANTHEOR proc: pipe fork failed\n");
        exit(9);
    }

    if child == 0 {
        // Child: let the parent reach its blocking read first, then write one
        // line into the pipe and close its copy so the parent sees EOF once the
        // buffer drains.
        // SAFETY: Descriptor numbers came from SYS_PIPE in this process.
        unsafe {
            call(SYS_CLOSE, read_fd, 0, 0);
            call(SYS_SLEEP, 2, 0, 0);
            let written = call(SYS_WRITE, write_fd, PAYLOAD.as_ptr() as u64, PAYLOAD.len() as u64);
            if written != PAYLOAD.len() as u64 {
                exit(4);
            }
            call(SYS_CLOSE, write_fd, 0, 0);
        }
        exit(CHILD_STATUS);
    }

    // Parent: drop its copy of the write end, then read until the pipe is
    // empty and the last writer is gone.
    let mut buffer = [0u8; BUFFER_BYTES];
    // SAFETY: `buffer` is on this process's own stack.
    let received = unsafe {
        call(SYS_CLOSE, write_fd, 0, 0);
        call(
            SYS_READ,
            read_fd,
            buffer.as_mut_ptr() as u64,
            BUFFER_BYTES as u64,
        )
    };
    if received == u64::MAX {
        write(b"VANTHEOR proc: pipe read failed\n");
        exit(5);
    }
    if received > 0 {
        write(&buffer[..received as usize]);
    }

    // SAFETY: The second read must report end-of-file, not data.
    let eof = unsafe {
        call(
            SYS_READ,
            read_fd,
            buffer.as_mut_ptr() as u64,
            BUFFER_BYTES as u64,
        )
    };
    if eof != 0 {
        write(b"VANTHEOR proc: pipe missing eof\n");
        exit(6);
    }

    // SAFETY: `child` is the pid fork returned to this process.
    let status = unsafe {
        call(SYS_CLOSE, read_fd, 0, 0);
        call(SYS_WAIT, child, 0, 0)
    };
    if status != CHILD_STATUS {
        write(b"VANTHEOR proc: pipe parent saw wrong status\n");
        exit(7);
    }
    write(b"VANTHEOR proc: pipe parent read eof\n");
    exit(0)
}
