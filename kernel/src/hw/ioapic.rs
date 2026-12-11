//! I/O APIC routing for the legacy ISA interrupts.
//!
//! The MADT names the I/O APIC window and the global system interrupt that each
//! ISA line reaches. Programming a redirection entry is what turns a physical
//! key press into vector 33 on the bootstrap processor; without it the PS/2
//! controller has nowhere to deliver its interrupt.

use core::ptr;

use vantheor_hw_abi::Madt;

use super::pci::Device;
use crate::{arch::apic, memory};

const REG_SELECT: u64 = 0x00;
const REG_WINDOW: u64 = 0x10;
const REG_VERSION: u32 = 0x01;
const REDIRECTION_BASE: u32 = 0x10;

const MASKED: u32 = 1 << 16;
const ACTIVE_LOW: u32 = 1 << 13;
const LEVEL_TRIGGERED: u32 = 1 << 15;
const PHYSICAL_DESTINATION: u64 = 0;

/// One programmed PCI INTx route.
#[derive(Clone, Copy)]
pub struct PciRoute {
    pub line: u8,
    pub pin: u8,
    pub gsi: u32,
}

/// One programmed I/O APIC.
#[derive(Clone, Copy)]
pub struct IoApic {
    base: u64,
    /// Highest redirection entry index this chip implements.
    max_entry: u32,
    /// APIC id of the bootstrap processor, the destination of every route.
    destination: u8,
}

impl IoApic {
    /// Maps the MADT window and records the chip's redirection capacity.
    ///
    /// # Safety
    /// Call once on the BSP while maskable interrupts are off and after the
    /// kernel's own page tables are active.
    pub unsafe fn init(madt: &Madt) -> Result<Self, &'static str> {
        let Some(info) = madt.ioapic else {
            return Err("MADT publishes no I/O APIC");
        };
        if info.address == 0 {
            return Err("I/O APIC base address is zero");
        }
        let base = u64::from(info.address);
        memory::map_mmio_page(base)?;
        let ioapic = Self {
            base,
            max_entry: 0,
            destination: apic::id(),
        };
        let version = ioapic.read(REG_VERSION);
        if version == u32::MAX {
            return Err("I/O APIC does not answer register reads");
        }
        let max_entry = (version >> 16) & 0xff;
        if max_entry == 0 || max_entry > 0x7f {
            return Err("I/O APIC reports an invalid entry count");
        }
        Ok(Self {
            max_entry,
            ..ioapic
        })
    }

    pub fn max_entry(&self) -> u32 {
        self.max_entry
    }

    /// Routes one legacy ISA line to `vector` on the bootstrap processor.
    pub fn route_isa(&self, madt: &Madt, irq: u8, vector: u8) -> Result<u32, &'static str> {
        let gsi = madt.isa_gsi(irq);
        let (active_low, level) = match madt.override_for(irq) {
            Some(entry) => (entry.active_low(), entry.level_triggered()),
            None => (false, false),
        };
        self.route(gsi, vector, active_low, level)?;
        Ok(gsi)
    }

    /// Routes one PCI function's INTx line to `vector`.
    ///
    /// Configuration space names the interrupt line firmware assigned and the
    /// pin the function answers on. A line in the global system interrupt range
    /// is used directly, an ISA line is translated through the MADT override,
    /// and an unprogrammed line falls back to the legacy PCI swizzle, where the
    /// function's slot and pin select one of the four link interrupts.
    pub fn route_pci(
        &self,
        madt: &Madt,
        device: &Device,
        vector: u8,
    ) -> Result<PciRoute, &'static str> {
        let config = device.config_read32(0x3c);
        let line = (config & 0xff) as u8;
        let pin = ((config >> 8) & 0xff) as u8;
        let gsi = if (16..=23).contains(&line) {
            // Firmware already programmed the link with its global system
            // interrupt; PCI INTx is level-triggered and active low.
            self.route(u32::from(line), vector, true, true)?;
            u32::from(line)
        } else if (1..=15).contains(&line) {
            self.route_isa(madt, line, vector)?;
            madt.isa_gsi(line)
        } else {
            let pin_index = if (1..=4).contains(&pin) {
                u32::from(pin - 1)
            } else {
                0
            };
            let gsi = 16 + (u32::from(device.slot) + pin_index) % 4;
            self.route(gsi, vector, true, true)?;
            gsi
        };
        Ok(PciRoute { line, pin, gsi })
    }

    /// Programs one redirection entry and confirms it reads back.
    pub fn route(
        &self,
        gsi: u32,
        vector: u8,
        active_low: bool,
        level: bool,
    ) -> Result<(), &'static str> {
        if gsi > self.max_entry {
            return Err("global system interrupt exceeds the I/O APIC entries");
        }
        if vector < 32 {
            return Err("I/O APIC vectors must not overlap CPU exceptions");
        }
        let mut low = u32::from(vector) | MASKED;
        if active_low {
            low |= ACTIVE_LOW;
        }
        if level {
            low |= LEVEL_TRIGGERED;
        }
        let high = (u64::from(self.destination) << 24) | PHYSICAL_DESTINATION;
        let entry = REDIRECTION_BASE + gsi * 2;
        self.write(entry, low);
        self.write(entry + 1, high as u32);
        // Unmask last so the line cannot fire with a half-written destination.
        self.write(entry, low & !MASKED);
        let readback = self.read(entry);
        if readback & MASKED != 0 || readback & 0xff != u32::from(vector) {
            return Err("I/O APIC redirection entry did not retain its vector");
        }
        Ok(())
    }

    /// Masks every redirection entry on this chip.
    pub fn mask_all(&self) {
        for entry in 0..=self.max_entry {
            let register = REDIRECTION_BASE + entry * 2;
            let low = self.read(register);
            self.write(register, low | MASKED);
        }
    }

    fn read(&self, register: u32) -> u32 {
        // SAFETY: `base` was mapped by `init` and every access selects a register first.
        unsafe {
            ptr::write_volatile((self.base + REG_SELECT) as *mut u32, register);
            ptr::read_volatile((self.base + REG_WINDOW) as *const u32)
        }
    }

    fn write(&self, register: u32, value: u32) {
        // SAFETY: `base` was mapped by `init`; the window holds the selected register.
        unsafe {
            ptr::write_volatile((self.base + REG_SELECT) as *mut u32, register);
            ptr::write_volatile((self.base + REG_WINDOW) as *mut u32, value);
        }
    }
}

/// Masks the legacy 8259 pair so no interrupt is delivered behind our back.
///
/// Every line the firmware left enabled on the PIC would arrive as a spurious
/// vector through the master, which the IDT does not expect once the I/O APIC
/// owns routing.
pub fn mask_legacy_pic() {
    // SAFETY: The BSP owns the legacy interrupt controllers during boot.
    unsafe {
        outb(0x21, 0xff);
        outb(0xa1, 0xff);
    }
}

/// Reports the legacy PIC mask so boot logs can prove it was silenced.
pub fn legacy_pic_mask() -> (u8, u8) {
    // SAFETY: Reading the interrupt mask registers is always permitted in ring 0.
    unsafe { (inb(0x21), inb(0xa1)) }
}

unsafe fn inb(port: u16) -> u8 {
    let value;
    // SAFETY: The caller owns the legacy port.
    unsafe {
        core::arch::asm!("in al, dx", in("dx") port, out("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller owns the legacy port.
    unsafe {
        core::arch::asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}
