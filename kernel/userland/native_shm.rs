//! Native VANTHEOR user program: explicit shared memory across `fork`.
//!
//! The parent creates a two-page segment, maps it, fills it with a payload, and
//! forks. The child checks that it can see the parent's bytes, overwrites them,
//! and exits; the parent then reads the *same* bytes back, which only works if
//! the segment is genuinely shared instead of copy-on-write. A stack variable
//! written by the child stays private, so the ordinary `fork` copy-on-write path
//! is proven to be unchanged.
//!
//! The last step maps the same segment a second time and checks that both
//! addresses alias one set of frames, then unmaps and closes everything.

#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo, ptr, slice};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_FORK: u64 = 5;
const SYS_WAIT: u64 = 6;
const SYS_SHM_CREATE: u64 = 13;
const SYS_SHM_MAP: u64 = 14;
const SYS_SHM_UNMAP: u64 = 15;
const SYS_SHM_CLOSE: u64 = 16;

const CHILD_STATUS: u64 = 4;
const SEGMENT_BYTES: u64 = 8192;
const PARENT_PAYLOAD: &[u8] = b"VANTHEOR shm: parent payload\n";
const CHILD_PAYLOAD: &[u8] = b"VANTHEOR shm: child overwrote it\n";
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

/// Copies a payload into the shared segment.
///
/// SAFETY: `base` must be a live shared mapping at least `bytes.len()` long.
unsafe fn store(base: u64, bytes: &[u8]) {
    // SAFETY: The mapping is writable and large enough for this payload.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), base as *mut u8, bytes.len()) };
}

/// True when the shared segment still holds exactly `bytes`.
///
/// SAFETY: `base` must be a live shared mapping at least `bytes.len()` long.
unsafe fn holds(base: u64, bytes: &[u8]) -> bool {
    // SAFETY: The mapping is readable and large enough for this comparison.
    unsafe { slice::from_raw_parts(base as *const u8, bytes.len()) == bytes }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    write(b"VANTHEOR proc: shm test begin\n");
    // SAFETY: Every call below only asks the kernel for shared-memory work.
    let id = unsafe { call(SYS_SHM_CREATE, SEGMENT_BYTES, 0, 0) };
    if id == FAILED {
        write(b"VANTHEOR proc: shm create failed\n");
        exit(8);
    }
    // SAFETY: The identifier came from SYS_SHM_CREATE in this process.
    let base = unsafe { call(SYS_SHM_MAP, id, 0, 0) };
    if base == FAILED {
        write(b"VANTHEOR proc: shm map failed\n");
        exit(9);
    }
    // SAFETY: The kernel mapped at least SEGMENT_BYTES at `base`.
    unsafe { store(base, PARENT_PAYLOAD) };
    // A private stack variable, to prove `fork` still copies the stack.
    let mut marker = 1u64;

    // SAFETY: fork only asks the kernel for a copy-on-write copy of this space.
    let child = unsafe { call(SYS_FORK, 0, 0, 0) };
    if child == FAILED {
        write(b"VANTHEOR proc: shm fork failed\n");
        exit(10);
    }

    if child == 0 {
        // SAFETY: The child maps the same segment through the inherited leaf.
        unsafe {
            if !holds(base, PARENT_PAYLOAD) {
                exit(5);
            }
            store(base, CHILD_PAYLOAD);
        }
        marker = 2;
        exit(CHILD_STATUS);
    }

    // SAFETY: `child` is the pid fork returned to this process.
    let status = unsafe { call(SYS_WAIT, child, 0, 0) };
    if status != CHILD_STATUS {
        write(b"VANTHEOR proc: shm parent saw wrong status\n");
        exit(11);
    }
    // The child's write into the segment is visible here; its write to the stack
    // is not, because that page went through ordinary copy-on-write.
    // SAFETY: Both addresses are live mappings of this process.
    unsafe {
        if !holds(base, CHILD_PAYLOAD) {
            write(b"VANTHEOR proc: shm not shared\n");
            exit(12);
        }
        if marker != 1 {
            write(b"VANTHEOR proc: shm stack not private\n");
            exit(13);
        }
    }
    write(CHILD_PAYLOAD);
    write(b"VANTHEOR proc: shm shared write seen\n");

    // A second mapping of the same identifier must alias the same frames.
    // SAFETY: The segment is still open and owned by this process.
    let alias = unsafe { call(SYS_SHM_MAP, id, 0, 0) };
    if alias == FAILED || alias == base {
        write(b"VANTHEOR proc: shm second mapping wrong\n");
        exit(14);
    }
    // SAFETY: `alias` is a live shared mapping.
    unsafe {
        if !holds(alias, CHILD_PAYLOAD) {
            write(b"VANTHEOR proc: shm alias diverged\n");
            exit(15);
        }
        store(alias, PARENT_PAYLOAD);
        if !holds(base, PARENT_PAYLOAD) {
            write(b"VANTHEOR proc: shm alias not aliased\n");
            exit(16);
        }
    }
    write(b"VANTHEOR proc: shm second mapping aliased\n");

    // SAFETY: Each call releases one live mapping of this process.
    unsafe {
        call(SYS_SHM_UNMAP, alias, 0, 0);
        call(SYS_SHM_UNMAP, base, 0, 0);
        call(SYS_SHM_CLOSE, id, 0, 0);
    }
    write(b"VANTHEOR proc: shm parent done\n");
    exit(0)
}
