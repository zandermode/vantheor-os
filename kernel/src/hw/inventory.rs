//! Hardware inventory dump for the compatibility matrix.
//!
//! `hw dump` formats the live probe results (CPU identity, ACPI RSDP, PCI
//! functions, AHCI/NVMe disks, network and GPU presence, display mode) as one
//! JSON document. The document is printed on the serial line and written to the
//! data volume, so `tools/hardware_probe.py` can collect evidence from QEMU or
//! from a real machine's serial log without a second boot.

use core::fmt::{self, Write};

use vantheor_serial::SerialPort;

use crate::hw;
use crate::memory;
use crate::sync::IrqLock;

const JSON_MAX: usize = 4096;

/// Filled in by `hw::init` so the dump can report the ACPI root address.
static RSDP: IrqLock<u64> = IrqLock::new(0);

pub fn note_rsdp(address: u64) {
    *RSDP.lock() = address;
}

struct Sink<'a> {
    bytes: &'a mut [u8],
    len: usize,
}

impl fmt::Write for Sink<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let bytes = text.as_bytes();
        if self.len + bytes.len() > self.bytes.len() {
            return Err(fmt::Error);
        }
        self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

#[allow(unused_unsafe, reason = "Rust 1.85 still declares __cpuid unsafe")]
fn cpuid_leaf(leaf: u32) -> core::arch::x86_64::CpuidResult {
    // SAFETY: CPUID is available on every x86_64 CPU.
    unsafe { core::arch::x86_64::__cpuid(leaf) }
}

fn cpu_vendor() -> [u8; 12] {
    let leaf = cpuid_leaf(0);
    let mut bytes = [0u8; 12];
    bytes[0..4].copy_from_slice(&leaf.ebx.to_le_bytes());
    bytes[4..8].copy_from_slice(&leaf.edx.to_le_bytes());
    bytes[8..12].copy_from_slice(&leaf.ecx.to_le_bytes());
    bytes
}

fn hypervisor() -> &'static str {
    let leaf = cpuid_leaf(1);
    if leaf.ecx & (1 << 31) == 0 {
        return "none";
    }
    let vendor = cpuid_leaf(0x4000_0000);
    let mut bytes = [0u8; 12];
    bytes[0..4].copy_from_slice(&vendor.ebx.to_le_bytes());
    bytes[4..8].copy_from_slice(&vendor.ecx.to_le_bytes());
    bytes[8..12].copy_from_slice(&vendor.edx.to_le_bytes());
    if &bytes == b"KVMKVMKVM\0\0\0" {
        "kvm"
    } else if &bytes == b"TCGTCGTCGTCG" {
        "qemu-tcg"
    } else if &bytes == b"VMwareVMware" {
        "vmware"
    } else if &bytes == b"Microsoft Hv" {
        "hyperv"
    } else {
        "other"
    }
}

static mut JSON: [u8; JSON_MAX] = [0u8; JSON_MAX];

fn write_json(sink: &mut Sink<'_>) -> Result<usize, fmt::Error> {
    let (devices, count) = hw::pci::enumerate();
    let vendor = cpu_vendor();
    let vendor_text = core::str::from_utf8(&vendor).unwrap_or("unknown");
    let cpus = hw::madt().map(|madt| madt.lapic_ids().len()).unwrap_or(0);
    let (width, height) = crate::gfx::dimensions().unwrap_or((0, 0));
    let rsdp = *RSDP.lock();
    let ahci = hw::controller();
    let nvme = hw::nvme_controller().is_some();
    let mut network = 0usize;
    let mut gpu = 0usize;
    write!(
        sink,
        "{{\"schema\":\"vantheor-hw/1\",\"hypervisor\":\"{}\",\"cpu_vendor\":\"{}\",\"cpus\":{},\"display\":\"{}x{}\",\"memory_free_frames\":{},\"acpi_rsdp\":\"{:#x}\",\"tpm\":\"software\",\"pci\":[",
        hypervisor(),
        vendor_text.trim_end_matches('\0'),
        cpus,
        width,
        height,
        memory::free_frame_count(),
        rsdp
    )?;
    for (index, device) in devices[..count].iter().enumerate() {
        if index > 0 {
            sink.write_str(",")?;
        }
        if device.base_class() == 0x02 {
            network += 1;
        }
        if device.base_class() == 0x03 && device.vendor == 0x1af4 {
            gpu += 1;
        }
        write!(
            sink,
            "{{\"bdf\":\"{:02x}:{:02x}.{}\",\"vendor\":\"{:04x}\",\"device\":\"{:04x}\",\"class\":\"{:04x}\"}}",
            device.bus,
            device.slot,
            device.function,
            device.vendor,
            device.device,
            device.class >> 8
        )?;
    }
    let (ports, disks) = match ahci {
        Some(controller) => (controller.ports, controller.count),
        None => (0, 0),
    };
    write!(
        sink,
        "],\"ahci\":{{\"present\":{},\"ports\":{ports},\"disks\":{disks}}},\"nvme\":{{\"present\":{}}},\"network\":{{\"present\":{}}},\"gpu\":{{\"present\":{}}}}}",
        ahci.is_some() as u8,
        nvme as u8,
        network > 0,
        gpu > 0
    )?;
    Ok(count)
}

/// Prints the inventory JSON, writes it to `/home/hw/inventory.json` and
/// reports the result on the terminal line.
pub fn dump(line: &mut impl fmt::Write) -> Result<(), &'static str> {
    // SAFETY: the interactive terminal is the only caller and runs on the
    // session thread, so no second borrow of JSON exists.
    let storage = unsafe { &mut *(&raw mut JSON) };
    let mut sink = Sink {
        bytes: &mut storage[..],
        len: 0,
    };
    let count = write_json(&mut sink).map_err(|_| "inventory: buffer overflow")?;
    let len = sink.len;
    let text = core::str::from_utf8(&storage[..len]).map_err(|_| "inventory: not UTF-8")?;
    {
        let _guard = crate::sync::SERIAL_LOCK.lock();
        let mut serial = unsafe { SerialPort::com1() };
        let _ = writeln!(serial, "VANTHEOR hw: inventory {text}");
    }
    let disk = crate::fs::write_persistent("/home/hw/inventory.json", text.as_bytes())?;
    {
        let _guard = crate::sync::SERIAL_LOCK.lock();
        let mut serial = unsafe { SerialPort::com1() };
        let _ = writeln!(
            serial,
            "VANTHEOR hw: dump path=/home/hw/inventory.json bytes={len} devices={count} disk={}",
            disk as u8
        );
    }
    let _ = write!(
        line,
        "HW DUMP DEVICES={count} BYTES={len} DISK={}",
        disk as u8
    );
    Ok(())
}
