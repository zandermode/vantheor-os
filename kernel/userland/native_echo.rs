//! Native VANTHEOR user program: one line, then a clean exit status.
//!
//! Built and installed exactly like [`native_worker`], it proves that two user
//! processes can be started from disk, scheduled independently and reaped with
//! their own exit statuses.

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

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    // SYS_SET_NICE (17): weights are inherited from whoever queued this process,
    // so the returned old value also reports what `spawn_with_nice` or `fork`
    // handed over. The reply is not printed, the kernel logs the change.
    // SAFETY: The syscall only edits this process's scheduler weight.
    unsafe {
        call(17, 1, 0, 0);
    }
    let text = b"VANTHEOR proc: echo here and leaving\n";
    // SAFETY: The text lives in this program's own read-only data.
    unsafe {
        call(1, 1, text.as_ptr() as u64, text.len() as u64);
        call(0, 3, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}
