//! S3 resume through the ACPI firmware waking vector.
//!
//! The platform restarts the CPU in real mode at the address stored in the FACS,
//! so a kernel that wants its state back must publish a real-mode trampoline
//! there before it sleeps. The trampoline leaves real mode, restores the saved
//! control registers, enters long mode with the kernel's own page tables, and
//! jumps back into Rust on a kernel stack. The reset cleared the descriptor
//! tables, the local APIC and the I/O APIC routes, so those are rebuilt before
//! the interactive session continues.
//!
//! The trampoline page is written through a writable mapping and then remapped
//! as executable code, so the page is never writable and executable at once.

use core::{
    arch::asm,
    fmt::Write,
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};

use vantheor_serial::SerialPort;

use crate::{audit, memory, session};

/// Low-memory page that carries the trampoline, its GDT and its early stack.
const TRAMPOLINE: u64 = 0x8000;
const TRAMPOLINE_BYTES: usize = 4096;
/// Real-mode far pointer published in the FACS: segment 0x0800, offset 0.
const WAKING_VECTOR: u32 = 0x0800_0000;
const GDT_OFFSET: u64 = 0x0f00;
const GDT_POINTER_OFFSET: u64 = 0x0f40;
const MODE32_OFFSET: u64 = 0x0100;
const MODE64_OFFSET: u64 = 0x0200;
/// Patch sites inside the protected-mode stub: the saved control registers.
const MODE32_CR3: usize = 16;
const MODE32_CR4: usize = 24;
const MODE32_CR0: usize = 51;
/// Patch sites inside the long-mode stub: the stack pointer and the entry point.
const MODE64_STACK: usize = 2;
const MODE64_ENTRY: usize = 12;

// Real mode entry: flat segments, a stack inside the same page, the trampoline
// GDT, then CR0.PE and a far jump into the 32-bit stub. The firmware may enter
// with CS base 0 at IP 0x8000 or with CS 0x0800 at IP 0, so every absolute
// address below is the physical one. No stack access happens after paging is
// enabled, so the read-only code mapping stays valid.
const MODE16: [u8; 33] = [
    0xfa, // cli
    0x31, 0xc0, // xor ax, ax
    0x8e, 0xd8, // mov ds, ax
    0x8e, 0xd0, // mov ss, ax
    0xbc, 0xf0, 0x8f, // mov sp, 0x8ff0
    0x0f, 0x01, 0x16, 0x40, 0x8f, // lgdt [0x8f40]
    0x0f, 0x20, 0xc0, // mov eax, cr0
    0x66, 0x83, 0xc8, 0x01, // or eax, 1
    0x0f, 0x22, 0xc0, // mov cr0, eax
    0x66, 0xea, 0x00, 0x81, 0x00, 0x00, 0x08, 0x00, // jmp 0x08:0x8100
];

// Protected mode: flat data segments, the saved CR3/CR4/CR0 immediates, PAE,
// long mode with the no-execute enable the kernel's page tables rely on, then a
// far jump through the 64-bit code descriptor.
const MODE32: [u8; 70] = [
    0x66, 0xb8, 0x10, 0x00, // mov ax, 0x10
    0x8e, 0xd8, // mov ds, ax
    0x8e, 0xc0, // mov es, ax
    0x8e, 0xd0, // mov ss, ax
    0xbc, 0xf0, 0x8f, 0x00, 0x00, // mov esp, 0x8ff0
    0xb8, 0, 0, 0, 0, // mov eax, <cr3>
    0x0f, 0x22, 0xd8, // mov cr3, eax
    0xb8, 0, 0, 0, 0, // mov eax, <cr4>
    0x0d, 0x20, 0x00, 0x00, 0x00, // or eax, 0x20
    0x0f, 0x22, 0xe0, // mov cr4, eax
    0xb9, 0x80, 0x00, 0x00, 0xc0, // mov ecx, 0xc0000080
    0x0f, 0x32, // rdmsr
    0x0d, 0x00, 0x09, 0x00, 0x00, // or eax, LME | NXE
    0x0f, 0x30, // wrmsr
    0xb8, 0, 0, 0, 0, // mov eax, <cr0>
    0x0d, 0x00, 0x00, 0x00, 0x80, // or eax, 0x80000000
    0x0f, 0x22, 0xc0, // mov cr0, eax
    0xea, 0x00, 0x82, 0x00, 0x00, 0x18, 0x00, // jmp 0x18:0x8200
];

// Long mode: switch to the kernel stack and jump to `after_wake`.
const MODE64: [u8; 22] = [
    0x48, 0xbc, 0, 0, 0, 0, 0, 0, 0, 0, // mov rsp, <stack>
    0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, // mov rax, <entry>
    0xff, 0xe0, // jmp rax
];

/// GDT: null, 32-bit code, flat data, 64-bit code.
const GDT: [u64; 4] = [
    0,
    0x00cf_9a00_0000_ffff,
    0x00cf_9200_0000_ffff,
    0x00af_9a00_0000_ffff,
];

/// FACS address published by the FADT during power-management setup.
static FACS: AtomicU32 = AtomicU32::new(0);

#[repr(C, align(16))]
struct ResumeStack([u8; 16 * 1024]);

static mut RESUME_STACK: ResumeStack = ResumeStack([0; 16 * 1024]);

fn stack_top() -> u64 {
    &raw const RESUME_STACK as u64 + 16 * 1024
}

/// Records the FACS address so `prepare` can publish the waking vector.
pub fn arm(facs: u32) {
    FACS.store(facs, Ordering::Relaxed);
}

fn control_registers() -> (u64, u64, u64) {
    let cr0: u64;
    let cr3: u64;
    let cr4: u64;
    // SAFETY: Reading control registers is permitted in ring 0.
    unsafe {
        asm!("mov {cr0}, cr0", cr0 = out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {cr3}, cr3", cr3 = out(reg) cr3, options(nomem, nostack, preserves_flags));
        asm!("mov {cr4}, cr4", cr4 = out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    (cr0, cr3, cr4)
}

fn load32(address: u64) -> u32 {
    // SAFETY: The caller mapped the page as ordinary memory.
    unsafe { ptr::read_volatile(address as *const u32) }
}

fn store32(address: u64, value: u32) {
    // SAFETY: The caller mapped the page as writable memory.
    unsafe { ptr::write_volatile(address as *mut u32, value) };
}

fn store64(address: u64, value: u64) {
    // SAFETY: The caller mapped the page as writable memory.
    unsafe { ptr::write_volatile(address as *mut u64, value) };
}

fn store_bytes(address: u64, bytes: &[u8]) {
    for (offset, byte) in bytes.iter().enumerate() {
        // SAFETY: The caller mapped the page as writable memory.
        unsafe { ptr::write_volatile((address + offset as u64) as *mut u8, *byte) };
    }
}

/// Builds the trampoline and publishes it as the FACS waking vector.
///
/// Must run with the kernel page tables active, before the S3 write stops the
/// CPU.
pub fn prepare(serial: &mut SerialPort) -> Result<(), &'static str> {
    let facs = u64::from(FACS.load(Ordering::Relaxed));
    if facs == 0 {
        return Err("FADT published no FACS");
    }
    let (cr0, cr3, cr4) = control_registers();
    // 0x8000 is ordinary low memory that the kernel's map never covers, so the
    // first mapping is created here and turned into a code page below.
    memory::map_mmio_page(TRAMPOLINE)?;
    // SAFETY: The page was just mapped writable and identity addressed, and no
    // other code reads or executes it.
    unsafe {
        ptr::write_bytes(TRAMPOLINE as *mut u8, 0, TRAMPOLINE_BYTES);
    }
    store_bytes(TRAMPOLINE, &MODE16);
    store_bytes(TRAMPOLINE + MODE32_OFFSET, &MODE32);
    store_bytes(TRAMPOLINE + MODE64_OFFSET, &MODE64);
    for (index, entry) in GDT.iter().enumerate() {
        store_bytes(
            TRAMPOLINE + GDT_OFFSET + index as u64 * 8,
            &entry.to_le_bytes(),
        );
    }
    // The GDT pointer is a 16-bit limit followed by a 32-bit base address.
    store_bytes(
        TRAMPOLINE + GDT_POINTER_OFFSET,
        &((GDT.len() * 8 - 1) as u16).to_le_bytes(),
    );
    store_bytes(
        TRAMPOLINE + GDT_POINTER_OFFSET + 2,
        &((TRAMPOLINE + GDT_OFFSET) as u32).to_le_bytes(),
    );
    store32(TRAMPOLINE + MODE32_OFFSET + MODE32_CR3 as u64, cr3 as u32);
    store32(TRAMPOLINE + MODE32_OFFSET + MODE32_CR4 as u64, cr4 as u32);
    store32(TRAMPOLINE + MODE32_OFFSET + MODE32_CR0 as u64, cr0 as u32);
    store64(
        TRAMPOLINE + MODE64_OFFSET + MODE64_STACK as u64,
        stack_top(),
    );
    store64(
        TRAMPOLINE + MODE64_OFFSET + MODE64_ENTRY as u64,
        after_wake as *const () as u64,
    );
    // W^X: the page was write-only until now and is executed after this call.
    memory::remap_code_page(TRAMPOLINE)?;

    memory::map_mmio_page(facs & !0xfff)?;
    // ACPI: the legacy waking vector is a real-mode far pointer. The 64-bit
    // vector stays clear so the firmware takes the real-mode path.
    store32(facs + 12, WAKING_VECTOR);
    let length = load32(facs + 4);
    if length >= 32 {
        store64(facs + 24, 0);
    }
    let published = load32(facs + 12);
    if published != WAKING_VECTOR {
        return Err("FACS did not retain the waking vector");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR power: resume armed vector=0x0800:0x0000 facs={facs:#x} length={length} cr0={cr0:#x} cr3={cr3:#x} entry={:#x}",
        after_wake as *const () as u64
    );
    Ok(())
}

/// Long-mode entry the trampoline jumps to.
///
/// Reached with the kernel page tables active, maskable interrupts masked, and
/// the stack switched to [`RESUME_STACK`].
extern "C" fn after_wake() -> ! {
    // SAFETY: The resume path runs on the BSP with exclusive access to COM1.
    let mut serial = unsafe { SerialPort::com1() };
    serial.init();
    let (cr0, cr3, cr4) = control_registers();
    let _ = writeln!(
        serial,
        "VANTHEOR power: resumed reason=s3 vector=0x0800:0x0000 cr0={cr0:#x} cr3={cr3:#x} cr4={cr4:#x}"
    );
    // SAFETY: The CPU is in ring 0 on the resume stack with IF clear.
    if let Err(error) = unsafe { crate::arch::init(stack_top()) } {
        fatal(&mut serial, error);
    }
    let _ = writeln!(serial, "VANTHEOR power: resumed descriptors=gdt tss idt");
    // The reset also cleared the per-CPU GS base MSR, and the scheduler reads the
    // processor index from `gs:[0]` on every timer tick, so it must be restored
    // before the first interrupt can fire.
    if let Err(error) = crate::smp::reinstall_gs() {
        fatal(&mut serial, error);
    }
    let _ = writeln!(serial, "VANTHEOR power: resumed percpu=gs");
    // SAFETY: The BSP owns the local APIC; the reset cleared its registers.
    match unsafe { crate::arch::apic::init() } {
        Ok(timer) => {
            let _ = writeln!(
                serial,
                "VANTHEOR power: resumed timer hz={} base={:#018x}",
                timer.hz, timer.base
            );
        }
        Err(error) => fatal(&mut serial, error),
    }
    // SAFETY: Descriptors and the local APIC are live again, so the I/O APIC
    // routes, the PM1 blocks and the PCI interrupt line can be reprogrammed.
    match unsafe { crate::hw::init_interrupts(&mut serial) } {
        Ok(()) => {}
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR power: resumed irq unavailable reason={error}"
            );
        }
    }
    match crate::input::enable_interrupts() {
        Ok(config) => {
            let _ = writeln!(serial, "VANTHEOR power: resumed input config={config:#04x}");
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR power: resumed input unavailable reason={error}"
            );
        }
    }
    audit::record(audit::Kind::Boot, "s3", "resume", audit::Status::Ok);
    let _ = writeln!(serial, "VANTHEOR power: resumed session=interactive");
    session::resume(&mut serial)
}

fn fatal(serial: &mut SerialPort, error: &str) -> ! {
    let _ = writeln!(serial, "VANTHEOR power: resume failed reason={error}");
    audit::record(audit::Kind::Fault, "s3", "resume", audit::Status::Failed);
    audit::dump(serial);
    crate::halt()
}
