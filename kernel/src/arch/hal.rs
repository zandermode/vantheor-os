//! x86-64 implementation of the architecture boundary.
//!
//! Every method delegates to the code that already owns the hardware detail, so
//! the boundary adds a name and a place for a second port rather than a second
//! implementation. Only x86-64 exists: the kernel image, the paging code, the
//! interrupt controllers and the boot protocol are all x86-64 specific, and the
//! regression suite has no AArch64 or RISC-V machine to boot.

use core::arch::asm;
use core::fmt::Write;

use vantheor_hal::{Platform, Target};
use vantheor_serial::SerialPort;

/// The platform object for this kernel image.
pub struct X86_64;

pub static PLATFORM: X86_64 = X86_64;

impl Platform for X86_64 {
    fn target(&self) -> Target {
        Target::X86_64
    }

    fn page_size(&self) -> usize {
        4096
    }

    fn cpu_id(&self) -> u32 {
        u32::from(crate::arch::apic::id())
    }

    fn ticks(&self) -> u64 {
        crate::sched::timer_ticks()
    }

    fn port_io(&self) -> bool {
        true
    }

    fn interrupts_enabled(&self) -> bool {
        // SAFETY: Reading RFLAGS has no side effects and no memory operands.
        let flags: u64;
        unsafe { asm!("pushfq; pop {}", out(reg) flags, options(nomem, preserves_flags)) };
        flags & (1 << 9) != 0
    }
}

/// Reports the platform the boundary resolved, so the boot log proves the
/// interface is wired to the running machine instead of only declared.
pub fn report(serial: &mut SerialPort) {
    let platform = &PLATFORM;
    let _ = writeln!(
        serial,
        "VANTHEOR arch: hal target={} page={} cpu={} ticks={} ports={} interrupts={}",
        platform.target().name(),
        platform.page_size(),
        platform.cpu_id(),
        platform.ticks(),
        if platform.port_io() { "io" } else { "none" },
        if platform.interrupts_enabled() { "on" } else { "off" }
    );
}
