//! PCI configuration-space access and bus enumeration (mechanism #1).

use core::arch::asm;

use vantheor_hw_abi::msi;

/// Upper bound on devices retained for driver probing.
pub const MAX_DEVICES: usize = 32;
/// Highest PCI bus scanned; firmware places all test-VM devices below this.
const MAX_BUS: u8 = 15;
/// Upper bound on capability structures walked in one chain.
const MAX_CAPABILITIES: u8 = 16;
/// Status-register bit announcing a capability chain.
const STATUS_CAPABILITY_LIST: u32 = 1 << 4;
/// Command-register bit that stops a function from asserting INTx.
const COMMAND_INTERRUPT_DISABLE: u32 = 1 << 10;

#[derive(Clone, Copy)]
pub struct Device {
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub vendor: u16,
    pub device: u16,
    /// Base class, subclass and programming interface, packed as `base<<16|sub<<8|prog`.
    pub class: u32,
    pub header: u8,
    pub bars: [u32; 6],
}

impl Device {
    pub const fn empty() -> Self {
        Self {
            bus: 0,
            slot: 0,
            function: 0,
            vendor: 0xffff,
            device: 0xffff,
            class: 0,
            header: 0,
            bars: [0; 6],
        }
    }

    pub fn base_class(&self) -> u8 {
        (self.class >> 16) as u8
    }

    /// Reads one aligned configuration dword from this function.
    pub fn config_read32(&self, offset: u8) -> u32 {
        config_read32(self.bus, self.slot, self.function, offset)
    }

    /// Writes one aligned configuration dword of this function.
    ///
    /// # Safety
    /// The caller must own the register at `offset`: a stray write can disable
    /// the function or redirect its decoders.
    pub unsafe fn config_write32(&self, offset: u8, value: u32) {
        // SAFETY: The caller guarantees exclusive ownership of the register.
        unsafe { config_write32(self.bus, self.slot, self.function, offset, value) };
    }

    pub fn subclass(&self) -> u8 {
        (self.class >> 8) as u8
    }

    /// Memory BAR base for a type-0 header, or `None` for I/O/empty bases.
    pub fn memory_bar(&self, index: usize) -> Option<u64> {
        let value = *self.bars.get(index)?;
        if value == 0 || value & 1 != 0 {
            return None;
        }
        let base = u64::from(value & 0xffff_fff0);
        match (value >> 1) & 3 {
            0 => Some(base),
            // A 64-bit memory BAR stores its upper half in the next slot.
            2 => {
                let upper = u64::from(*self.bars.get(index + 1)?);
                Some(base | upper << 32)
            }
            _ => None,
        }
    }

    /// Size in bytes of the memory BAR at `index`, measured with the standard
    /// write-all-ones probe and capped at 1 MiB.
    pub fn memory_bar_size(&self, index: usize) -> Option<u64> {
        let value = *self.bars.get(index)?;
        if value == 0 || value & 1 != 0 {
            return None;
        }
        let offset = 0x10 + index as u8 * 4;
        let original = config_read32(self.bus, self.slot, self.function, offset);
        let original_upper = if (value >> 1) & 3 == 2 {
            Some(config_read32(
                self.bus,
                self.slot,
                self.function,
                offset + 4,
            ))
        } else {
            None
        };
        // SAFETY: Config mechanism #1 is available, and the original value is
        // restored before this function returns.
        unsafe {
            config_write32(self.bus, self.slot, self.function, offset, 0xffff_ffff);
        }
        let mask = config_read32(self.bus, self.slot, self.function, offset);
        let upper_mask = original_upper
            .map(|_| config_read32(self.bus, self.slot, self.function, offset + 4))
            .unwrap_or(0);
        // SAFETY: Restoring the BAR the firmware programmed leaves the device as it was.
        unsafe {
            config_write32(self.bus, self.slot, self.function, offset, original);
            if let Some(upper) = original_upper {
                config_write32(self.bus, self.slot, self.function, offset + 4, upper);
            }
        }
        let decoded = mask & 0xffff_fff0;
        if decoded == 0 || decoded == 0xffff_fff0 || upper_mask != 0xffff_ffff {
            return None;
        }
        let size = u64::from(!decoded).wrapping_add(1) & 0xffff_ffff;
        (0x1000..=1 << 20).contains(&size).then_some(size)
    }

    /// Finds one capability structure by id and returns its configuration offset.
    pub fn capability(&self, id: u8) -> Option<u8> {
        let status = self.config_read32(0x04) >> 16;
        if status & STATUS_CAPABILITY_LIST == 0 {
            return None;
        }
        let mut pointer = (self.config_read32(0x34) & 0xff) as u8 & 0xfc;
        for _ in 0..MAX_CAPABILITIES {
            // A chain entry below 0x40 would alias the standard header, which no
            // conforming function does; treating it as the end also keeps a
            // malicious or corrupt pointer from walking the whole header.
            if pointer < 0x40 {
                return None;
            }
            let word = self.config_read32(pointer);
            if (word & 0xff) as u8 == id {
                return Some(pointer);
            }
            pointer = ((word >> 8) & 0xff) as u8 & 0xfc;
        }
        None
    }

    /// Programs the function's MSI capability to deliver `vector` on `destination`.
    ///
    /// The message is composed from the capability's own layout (32- or 64-bit
    /// address, optional per-vector mask), written, and read back, so the caller
    /// reports the values the function accepted instead of the ones it meant to
    /// write. INTx is disabled afterwards: a function that delivers messages must
    /// not also assert its line, which would arrive on a route nobody owns.
    pub fn enable_msi(&self, vector: u8, destination: u8) -> Result<MsiMessage, &'static str> {
        let offset = self
            .capability(msi::MSI_CAP_ID)
            .ok_or("function exposes no MSI capability")?;
        let mut raw = [0u8; msi::MSI_MAX_BYTES];
        for (index, chunk) in raw.chunks_mut(4).enumerate() {
            let word = self.config_read32(offset + index as u8 * 4);
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        let structure = msi::parse(offset, &raw).map_err(|_| "MSI capability is malformed")?;
        let address = msi::message_address(destination);
        let data = msi::message_data(vector);
        let control = msi::enabling_control(structure.control);
        let header = self.config_read32(offset);
        // SAFETY: The capability chain was walked read-only and every register
        // written here belongs to that structure; firmware leaves the function
        // to the OS once it hands over the machine.
        unsafe {
            self.config_write32(offset + 4, address as u32);
            if structure.wide_address() {
                self.config_write32(offset + 8, (address >> 32) as u32);
            }
            self.config_write32(structure.data_offset(), u32::from(data));
            if let Some(mask) = structure.mask_offset() {
                // Clear every vector mask so the one programmed vector is live.
                self.config_write32(mask, 0);
            }
            // The control register is the upper half of the capability header.
            self.config_write32(offset, (header & 0xffff) | (u32::from(control) << 16));
        }
        let readback = self.config_read32(offset);
        if (readback >> 16) as u16 & 1 == 0 {
            return Err("MSI capability did not stay enabled");
        }
        let address_low = self.config_read32(offset + 4);
        let address_high = if structure.wide_address() {
            self.config_read32(offset + 8)
        } else {
            0
        };
        let programmed = u64::from(address_low)
            | if structure.wide_address() {
                u64::from(address_high) << 32
            } else {
                0
            };
        if programmed != address {
            return Err("MSI message address did not stick");
        }
        let data_readback = self.config_read32(structure.data_offset()) as u16;
        if data_readback != data {
            return Err("MSI message data did not stick");
        }
        let command = self.config_read32(0x04) & 0xffff;
        // SAFETY: The command register is the low half of the register just read;
        // the status half is written as zero, which leaves its write-one-to-clear
        // bits untouched.
        unsafe {
            self.config_write32(0x04, command | COMMAND_INTERRUPT_DISABLE);
        }
        Ok(MsiMessage {
            offset,
            address,
            data,
            wide_address: structure.wide_address(),
        })
    }
}

/// Message a function was programmed to send, reported in the boot log.
#[derive(Clone, Copy)]
pub struct MsiMessage {
    pub offset: u8,
    pub address: u64,
    pub data: u16,
    pub wide_address: bool,
}

unsafe fn outl(port: u16, value: u32) {
    // SAFETY: Port I/O is a privileged x86 instruction executed in ring 0.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags));
    }
}

unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: Port I/O is a privileged x86 instruction executed in ring 0.
    unsafe {
        asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn config_read32(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
    let address = config_address(bus, slot, function, offset);
    // SAFETY: Configuration mechanism #1 is available on every x86_64 PC.
    unsafe {
        outl(0xcf8, address);
        inl(0xcfc)
    }
}

/// Writes one aligned configuration dword; used only for the BAR size probe.
///
/// # Safety
/// The caller must restore the original value, and the address must name a BAR.
unsafe fn config_write32(bus: u8, slot: u8, function: u8, offset: u8, value: u32) {
    let address = config_address(bus, slot, function, offset);
    // SAFETY: The caller owns the BAR for the duration of the probe.
    unsafe {
        outl(0xcf8, address);
        outl(0xcfc, value);
    }
}

fn config_address(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
    0x8000_0000u32
        | (u32::from(bus) << 16)
        | (u32::from(slot) << 11)
        | (u32::from(function) << 8)
        | (u32::from(offset) & 0xfc)
}

/// Scans bus 0..=15, keeping type-0 BARs for storage, display and bridge devices.
pub fn enumerate() -> ([Device; MAX_DEVICES], usize) {
    let mut devices = [Device::empty(); MAX_DEVICES];
    let mut count = 0usize;
    'bus: for bus in 0..=MAX_BUS {
        for slot in 0..32u8 {
            let vendor = config_read32(bus, slot, 0, 0);
            if vendor == 0xffff_ffff {
                continue;
            }
            let header = (config_read32(bus, slot, 0, 0x0c) >> 16) as u8;
            let functions = if header & 0x80 != 0 { 8 } else { 1 };
            for function in 0..functions {
                let identity = if function == 0 {
                    vendor
                } else {
                    config_read32(bus, slot, function, 0)
                };
                if identity == 0xffff_ffff {
                    continue;
                }
                if count == MAX_DEVICES {
                    break 'bus;
                }
                let class = config_read32(bus, slot, function, 0x08) >> 8;
                let header = (config_read32(bus, slot, function, 0x0c) >> 16) as u8;
                let mut bars = [0u32; 6];
                if header & 0x7f == 0 {
                    for (index, bar) in bars.iter_mut().enumerate() {
                        *bar = config_read32(bus, slot, function, 0x10 + index as u8 * 4);
                    }
                }
                devices[count] = Device {
                    bus,
                    slot,
                    function,
                    vendor: identity as u16,
                    device: (identity >> 16) as u16,
                    class,
                    header,
                    bars,
                };
                count += 1;
            }
        }
    }
    (devices, count)
}
