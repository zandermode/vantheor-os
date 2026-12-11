//! Shared object loaded by the kernel's dynamic linker.
//!
//! The kernel's Linux compatibility layer does not run a user-space `ld.so`: it
//! parses this module's `PT_DYNAMIC` tables, copies the load segments into a
//! writable image, applies the relocations and only then maps user pages. Every
//! relocation family the loader implements is therefore reachable from here:
//!
//! * `lib_add`/`lib_bump`/`lib_dispatch`/`LIB_STATE` are exported, so the
//!   executable imports them through `R_X86_64_GLOB_DAT` and
//!   `R_X86_64_JUMP_SLOT` entries.
//! * `LOCAL_TABLE` holds pointers to a private static, which the linker turns
//!   into `R_X86_64_RELATIVE` fixups inside this module.
//! * `.tdata`/`.tbss` plus the `@gottpoff` accessors below need
//!   `R_X86_64_TPOFF64` results that the loader computes against the thread
//!   pointer it installs in `IA32_FS_BASE`.

#![no_std]

use core::arch::global_asm;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

/// Exported data symbol the executable imports through the GOT.
#[unsafe(no_mangle)]
pub static mut LIB_STATE: u64 = 0x41;

#[unsafe(no_mangle)]
pub extern "C" fn lib_add(a: u64, b: u64) -> u64 {
    a.wrapping_add(b)
}

#[unsafe(no_mangle)]
pub extern "C" fn lib_bump() -> u64 {
    unsafe {
        LIB_STATE = LIB_STATE.wrapping_add(1);
        LIB_STATE
    }
}

/// Private static reached only through [`LOCAL_TABLE`], so the pointer stays a
/// local (relative) relocation instead of a symbol lookup.
static LOCAL_SEED: u64 = 0x22;
static LOCAL_TABLE: [&u64; 2] = [&LOCAL_SEED, &LOCAL_SEED];

/// Reads one entry of the module-private pointer table.
#[unsafe(no_mangle)]
pub extern "C" fn lib_dispatch(index: u64) -> u64 {
    let slot = LOCAL_TABLE[(index & 1) as usize];
    // SAFETY: Both table entries point at `LOCAL_SEED`.
    unsafe { core::ptr::read_volatile(slot) }
}

global_asm!(
    r#"
    // Initialised per-thread bytes; the loader copies them into the static TLS
    // block it builds and reports the value back to the boot log.
    .section .tdata,"awT",@progbits
    .balign 8
    .globl vn_tls_value
    vn_tls_value:
        .quad 0x1122334455667788

    // Zeroed per-thread bytes: the loader must leave them cleared.
    .section .tbss,"awT",@nobits
    .balign 8
    .globl vn_tls_zero
    vn_tls_zero:
        .space 16

    .section .text.vn_tls,"ax",@progbits
    // Both accessors use the general-dynamic model: the GOT slot holds a signed
    // offset that the loader fills in, and the code adds the thread pointer the
    // kernel left in FS.
    .globl vn_tls_read
    vn_tls_read:
        mov rax, qword ptr [rip + vn_tls_value@gottpoff]
        add rax, qword ptr fs:0
        mov rax, [rax]
        ret

    .globl vn_tls_read_zero
    vn_tls_read_zero:
        mov rax, qword ptr [rip + vn_tls_zero@gottpoff]
        add rax, qword ptr fs:0
        mov rax, [rax]
        ret
    "#
);
