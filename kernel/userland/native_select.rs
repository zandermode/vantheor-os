//! Native VANTHEOR user program: one process watches two pipes with `select`.
//!
//! The parent opens an anonymous pipe and a named pipe, forks, and waits on the
//! descriptors of both read ends at once. The child writes the anonymous pipe,
//! blocks on an acknowledgement pipe, and only after the parent has consumed the
//! first message does it attach to the named pipe by name and write there. That
//! ordering is what makes the second `select` result deterministic: the named
//! endpoint cannot become readable before the first call has returned.
//!
//! The last step polls a fresh, empty pipe with a two-tick timeout, so the
//! blocking and the timeout paths of `select` are both proven.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_FORK: u64 = 5;
const SYS_WAIT: u64 = 6;
const SYS_PIPE: u64 = 8;
const SYS_READ: u64 = 9;
const SYS_CLOSE: u64 = 10;
const SYS_OPEN_PIPE: u64 = 11;
const SYS_SELECT: u64 = 12;

const CHILD_STATUS: u64 = 3;
const ANON_PAYLOAD: &[u8] = b"select payload: hello from child\n";
const NAMED_PAYLOAD: &[u8] = b"select payload: hello from named\n";
const CHANNEL: &[u8] = b"select.chan";
const BUFFER_BYTES: usize = 64;
const TIMEOUT_TICKS: u64 = 2;
const WAIT_TICKS: u64 = 200;
const MAX_DESCRIPTOR: u64 = 0xffff;
const FAILED: u64 = u64::MAX;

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

/// Creates a pipe and returns its `(read, write)` descriptor pair.
///
/// SAFETY: the caller must not use the result after closing either descriptor.
unsafe fn pipe() -> Option<(u64, u64)> {
    // SAFETY: The kernel allocates both endpoints in this process's table.
    let packed = unsafe { call(SYS_PIPE, 0, 0, 0) };
    if packed == FAILED {
        return None;
    }
    Some((packed & MAX_DESCRIPTOR, packed >> 32))
}

/// Attaches to the shared named pipe, creating it when this is the first open.
fn open_channel(mode: u64) -> u64 {
    // SAFETY: The name lives in this program's read-only data.
    unsafe {
        call(
            SYS_OPEN_PIPE,
            CHANNEL.as_ptr() as u64,
            CHANNEL.len() as u64,
            mode,
        )
    }
}

fn select(mask: u64, timeout: u64) -> u64 {
    // SAFETY: `mask` only names descriptors this process owns.
    unsafe { call(SYS_SELECT, mask, timeout, 0) }
}

fn close(fd: u64) {
    // SAFETY: Closing an owned descriptor is always allowed.
    unsafe {
        call(SYS_CLOSE, fd, 0, 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    write(b"VANTHEOR proc: select test begin\n");
    // SAFETY: Every call below only asks the kernel for pipe work.
    let (data_read, data_write) = match unsafe { pipe() } {
        Some(pair) => pair,
        None => exit(8),
    };
    let (ack_read, ack_write) = match unsafe { pipe() } {
        Some(pair) => pair,
        None => exit(9),
    };
    // The read end creates the name, the write end attaches to it: the second
    // open has to find the pipe the first one just created.
    let named_read = open_channel(0);
    if named_read == FAILED {
        write(b"VANTHEOR proc: select named open failed\n");
        exit(10);
    }
    let named_write = open_channel(1);
    if named_write == FAILED {
        write(b"VANTHEOR proc: select named attach failed\n");
        exit(11);
    }

    // SAFETY: fork only asks the kernel for a copy-on-write copy of this space.
    let child = unsafe { call(SYS_FORK, 0, 0, 0) };
    if child == FAILED {
        write(b"VANTHEOR proc: select fork failed\n");
        exit(12);
    }

    if child == 0 {
        // Child: drop the endpoints it does not use, produce the first message,
        // then wait for the parent's acknowledgement before touching the named
        // pipe, which is what keeps the two select results distinct.
        // SAFETY: Every descriptor number came from a syscall in this process.
        unsafe {
            close(data_read);
            close(ack_write);
            close(named_read);
            close(named_write);
            let written = call(
                SYS_WRITE,
                data_write,
                ANON_PAYLOAD.as_ptr() as u64,
                ANON_PAYLOAD.len() as u64,
            );
            if written != ANON_PAYLOAD.len() as u64 {
                exit(4);
            }
            let mut ack = [0u8; 1];
            let received = call(SYS_READ, ack_read, ack.as_mut_ptr() as u64, 1);
            if received != 1 {
                exit(5);
            }
        }
        let writer = open_channel(1);
        if writer == FAILED {
            exit(6);
        }
        // SAFETY: `writer` is this child's own write endpoint.
        let written = unsafe {
            call(
                SYS_WRITE,
                writer,
                NAMED_PAYLOAD.as_ptr() as u64,
                NAMED_PAYLOAD.len() as u64,
            )
        };
        if written != NAMED_PAYLOAD.len() as u64 {
            exit(7);
        }
        close(writer);
        close(data_write);
        close(ack_read);
        exit(CHILD_STATUS);
    }

    // Parent: keep `data_write` closed so the only anonymous writer is the
    // child, but keep the named write end open so an empty named pipe is a real
    // wait instead of an immediate end-of-file.
    close(data_write);
    close(ack_read);
    let mask = (1u64 << data_read) | (1u64 << named_read);
    let mut buffer = [0u8; BUFFER_BYTES];

    let ready = select(mask, WAIT_TICKS);
    if ready != (1u64 << data_read) {
        write(b"VANTHEOR proc: select first mask wrong\n");
        exit(13);
    }
    // SAFETY: `buffer` is on this process's own stack.
    let received = unsafe {
        call(
            SYS_READ,
            data_read,
            buffer.as_mut_ptr() as u64,
            BUFFER_BYTES as u64,
        )
    };
    if received != ANON_PAYLOAD.len() as u64 || &buffer[..received as usize] != ANON_PAYLOAD {
        write(b"VANTHEOR proc: select first payload wrong\n");
        exit(14);
    }
    write(&buffer[..received as usize]);
    write(b"VANTHEOR proc: select data ready\n");
    // SAFETY: The acknowledgement releases the child's second message.
    unsafe {
        call(SYS_WRITE, ack_write, b"A".as_ptr() as u64, 1);
    }

    let ready = select(mask, WAIT_TICKS);
    if ready != (1u64 << named_read) {
        write(b"VANTHEOR proc: select second mask wrong\n");
        exit(15);
    }
    // SAFETY: Same stack buffer, still owned by this process.
    let received = unsafe {
        call(
            SYS_READ,
            named_read,
            buffer.as_mut_ptr() as u64,
            BUFFER_BYTES as u64,
        )
    };
    if received != NAMED_PAYLOAD.len() as u64 || &buffer[..received as usize] != NAMED_PAYLOAD {
        write(b"VANTHEOR proc: select named payload wrong\n");
        exit(16);
    }
    write(&buffer[..received as usize]);
    write(b"VANTHEOR proc: select named ready\n");

    // Release the descriptors the timeout probe no longer needs.
    close(data_read);
    close(ack_write);
    close(named_read);
    close(named_write);

    // An empty pipe with both ends open can never be read, so the short timeout
    // has to expire and report an empty mask.
    let (idle_read, idle_write) = match unsafe { pipe() } {
        Some(pair) => pair,
        None => exit(17),
    };
    if select(1u64 << idle_read, TIMEOUT_TICKS) != 0 {
        write(b"VANTHEOR proc: select timeout masked\n");
        exit(18);
    }
    write(b"VANTHEOR proc: select timeout ok\n");
    close(idle_read);
    close(idle_write);

    // SAFETY: `child` is the pid fork returned to this process.
    let status = unsafe { call(SYS_WAIT, child, 0, 0) };
    if status != CHILD_STATUS {
        write(b"VANTHEOR proc: select parent saw wrong status\n");
        exit(19);
    }
    write(b"VANTHEOR proc: select parent done\n");
    exit(0)
}
