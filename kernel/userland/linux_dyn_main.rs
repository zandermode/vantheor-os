//! Position-independent executable that the kernel's dynamic linker loads
//! together with `linux_dyn_lib.rs`.
//!
//! The program is compiled as an `ET_DYN` image whose imports are named by
//! `DT_NEEDED=libvn.so`; the kernel resolves them before it enters ring 3, so
//! the checks below run against relocated GOT slots and a real static TLS block.
//! A non-zero exit status means one of the relocation families produced a wrong
//! address, which the boot log reports as a failed `linux: dyn` line.

#![no_std]

use core::arch::{asm, global_asm};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

unsafe extern "C" {
    fn lib_add(a: u64, b: u64) -> u64;
    fn lib_bump() -> u64;
    fn lib_dispatch(index: u64) -> u64;
    fn vn_tls_read() -> u64;
    fn vn_tls_read_zero() -> u64;
    /// Assembly thunk that reaches `lib_add` through the PLT, which is what
    /// produces an `R_X86_64_JUMP_SLOT` relocation.
    fn call_add_plt(a: u64, b: u64) -> u64;
    static mut LIB_STATE: u64;
}

global_asm!(
    r#"
    .section .text.vn_plt,"ax",@progbits
    .globl call_add_plt
    call_add_plt:
        jmp lib_add@PLT
    "#
);

/// Private constants reached through a pointer table: the two entries need
/// `R_X86_64_RELATIVE` fixups because their initial values are addresses.
static IMAGE_LOW: u64 = 0x20;
static IMAGE_HIGH: u64 = 0x22;
static IMAGE_TABLE: [&u64; 2] = [&IMAGE_LOW, &IMAGE_HIGH];

fn exit(code: u64) -> ! {
    // SAFETY: `exit` terminates the compatibility process; no state survives.
    unsafe { asm!("syscall", in("rax") 60u64, in("rdi") code, options(noreturn)) }
}

fn report() {
    const LINE: &[u8] = b"VANTHEOR linux: dyn main reached its entry through the loader\n";
    // SAFETY: The buffer is a static in this image and `write` only reads it.
    unsafe {
        asm!(
            "syscall",
            in("rax") 1u64,
            in("rdi") 1u64,
            in("rsi") LINE.as_ptr(),
            in("rdx") LINE.len() as u64,
            lateout("rcx") _,
            lateout("r11") _,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    report();
    // SAFETY: Every call targets a symbol the loader resolved before entry.
    let mut sum = unsafe { call_add_plt(3, 4) };
    sum = sum.wrapping_add(unsafe { lib_add(1, 1) });
    sum = sum.wrapping_add(unsafe { lib_dispatch(0) });
    let tls = unsafe { vn_tls_read() };
    let zero = unsafe { vn_tls_read_zero() };
    let before = unsafe { LIB_STATE };
    let after = unsafe { lib_bump() };
    let image = (*IMAGE_TABLE[0]).wrapping_add(*IMAGE_TABLE[1]);
    let ok = tls == 0x1122_3344_5566_7788
        && zero == 0
        && before == 0x41
        && after == 0x42
        && image == 0x42
        && sum == 43;
    exit(if ok { 0 } else { 1 })
}
