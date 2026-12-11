#![no_std]

//! Architecture boundary for the VANTHEOR kernel.
//!
//! The kernel is written for x86-64 only. This crate names the surface a second
//! architecture would have to provide — page size, CPU identity, timer ticks,
//! port I/O and interrupt state — so the call sites that depend on the machine
//! are explicit instead of scattered. [`Target`] lists the ports that exist as
//! designs; only [`Target::X86_64`] has an implementation and only x86-64 boots
//! under the regression suite (no AArch64 or RISC-V machine is available).
//!
//! Scope: the interface and a deterministic stub used by host tests. There is
//! no AArch64 or RISC-V backend, no device-tree parser and no cross-architecture
//! page-table code.

/// Architecture a kernel image is built for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    X86_64,
    AArch64,
    RiscV64,
}

impl Target {
    /// Stable spelling used by boot logs and the build scripts.
    pub const fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::AArch64 => "aarch64",
            Self::RiscV64 => "riscv64",
        }
    }

    /// Whether this repository contains a working port for the target.
    pub const fn implemented(self) -> bool {
        matches!(self, Self::X86_64)
    }
}

/// The machine-dependent surface the kernel relies on.
pub trait Platform {
    fn target(&self) -> Target;
    /// Smallest page the port maps, in bytes.
    fn page_size(&self) -> usize;
    /// Identifier of the CPU that is executing, stable for the boot.
    fn cpu_id(&self) -> u32;
    /// Monotonic tick counter that advances at the port's timer frequency.
    fn ticks(&self) -> u64;
    /// Whether the port can drive I/O ports (x86-64 only).
    fn port_io(&self) -> bool;
    /// Whether maskable interrupts are currently enabled.
    fn interrupts_enabled(&self) -> bool;
}

/// Deterministic platform used by the host tests. It models what a port must
/// supply without touching hardware.
pub struct Stub {
    ticks: u64,
    interrupts: bool,
}

impl Stub {
    pub const fn new() -> Self {
        Self {
            ticks: 0,
            interrupts: false,
        }
    }

    /// Advances the modelled tick counter, as a timer interrupt would.
    pub fn advance(&mut self, ticks: u64) {
        self.ticks = self.ticks.saturating_add(ticks);
    }

    /// Models the effect of enabling or masking interrupts on the CPU.
    pub fn set_interrupts(&mut self, enabled: bool) {
        self.interrupts = enabled;
    }
}

impl Default for Stub {
    fn default() -> Self {
        Self::new()
    }
}

impl Platform for Stub {
    fn target(&self) -> Target {
        Target::X86_64
    }

    fn page_size(&self) -> usize {
        4096
    }

    fn cpu_id(&self) -> u32 {
        0
    }

    fn ticks(&self) -> u64 {
        self.ticks
    }

    fn port_io(&self) -> bool {
        true
    }

    fn interrupts_enabled(&self) -> bool {
        self.interrupts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_x86_64_has_a_port() {
        assert!(Target::X86_64.implemented());
        assert!(!Target::AArch64.implemented());
        assert!(!Target::RiscV64.implemented());
    }

    #[test]
    fn target_names_are_stable() {
        assert_eq!(Target::X86_64.name(), "x86_64");
        assert_eq!(Target::AArch64.name(), "aarch64");
        assert_eq!(Target::RiscV64.name(), "riscv64");
    }

    #[test]
    fn stub_reports_x86_64_identity() {
        let platform = Stub::new();
        assert_eq!(platform.target(), Target::X86_64);
        assert_eq!(platform.page_size(), 4096);
        assert_eq!(platform.cpu_id(), 0);
        assert!(platform.port_io());
    }

    #[test]
    fn stub_ticks_advance_and_saturate() {
        let mut platform = Stub::new();
        assert_eq!(platform.ticks(), 0);
        platform.advance(7);
        assert_eq!(platform.ticks(), 7);
        platform.advance(u64::MAX);
        assert_eq!(platform.ticks(), u64::MAX);
    }

    #[test]
    fn stub_interrupts_start_disabled() {
        let mut platform = Stub::new();
        assert!(!platform.interrupts_enabled());
        platform.set_interrupts(true);
        assert!(platform.interrupts_enabled());
    }

    #[test]
    fn stub_default_matches_new() {
        let platform = Stub::default();
        assert_eq!(platform.ticks(), 0);
        assert!(!platform.interrupts_enabled());
    }
}
