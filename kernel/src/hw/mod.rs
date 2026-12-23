//! PCI, storage, and firmware table discovery.
//!
//! The bootstrap CPU enumerates the PCI bus (configuration mechanism #1),
//! probes an AHCI controller for an ATA identity, and walks the ACPI tables
//! published through the UEFI configuration table.

pub mod ac97;
pub mod acpi;
pub mod ahci;
pub mod e1000;
pub mod hda;
pub mod inventory;
pub mod ioapic;
pub mod nvme;
pub mod pci;
pub mod power;
pub mod rdrand;
pub mod resume;
pub mod rtc;
pub mod virtio_gpu;
pub mod xhci;

use core::fmt::Write;

use vantheor_hw_abi::Madt;
use vantheor_serial::SerialPort;

use crate::input;
use crate::sync::IrqLock;

static CONTROLLER: IrqLock<Option<ahci::Controller>> = IrqLock::new(None);
static NVME: IrqLock<Option<nvme::Controller>> = IrqLock::new(None);
static MADT: IrqLock<Option<Madt>> = IrqLock::new(None);
static FADT: IrqLock<Option<acpi::Fadt>> = IrqLock::new(None);
static S5: IrqLock<Option<u8>> = IrqLock::new(None);
static S3: IrqLock<Option<u8>> = IrqLock::new(None);

/// Returns the probed AHCI controller, if the firmware exposed one.
pub fn controller() -> Option<ahci::Controller> {
    *CONTROLLER.lock()
}

/// Returns the probed NVMe controller, if the platform exposes one.
pub fn nvme_controller() -> Option<nvme::Controller> {
    *NVME.lock()
}

/// Returns the decoded MADT, if the firmware published one.
pub fn madt() -> Option<Madt> {
    *MADT.lock()
}

/// Routes IRQ1 and IRQ12 through the I/O APIC and silences the legacy PIC.
///
/// # Safety
/// Call once on the BSP after the local APIC is initialised.
pub unsafe fn init_interrupts(serial: &mut SerialPort) -> Result<(), &'static str> {
    let Some(madt) = madt() else {
        return Err("MADT is required for interrupt routing");
    };
    ioapic::mask_legacy_pic();
    let (master, slave) = ioapic::legacy_pic_mask();
    // SAFETY: The BSP owns interrupt routing during boot.
    let chip = unsafe { ioapic::IoApic::init(&madt)? };
    // Firmware may have left entries live for lines the IDT does not handle, so
    // silence every entry before installing the two routes this kernel wants.
    chip.mask_all();
    let keyboard = chip.route_isa(&madt, 1, input::KEYBOARD_VECTOR)?;
    let mouse = chip.route_isa(&madt, 12, input::MOUSE_VECTOR)?;
    // The NIC raises a PCI INTx line, so its route is derived from the
    // interrupt line the firmware programmed into configuration space.
    match e1000::route_interrupt(&chip, &madt) {
        Ok(Some(route)) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: irq route line={} pin={} gsi={} vector={}",
                route.line,
                route.pin,
                route.gsi,
                e1000::NET_VECTOR
            );
        }
        Ok(None) => {}
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR net: irq unavailable reason={error}");
        }
    }
    // Port-change interrupts tell the kernel when a SATA drive appears or
    // leaves, so a hotplug is noticed without polling every port each tick.
    match ahci::route_interrupt(&chip, &madt) {
        Ok(Some(route)) => {
            if route.msi {
                // The firmware left the interrupt line unassigned, so the
                // controller delivers one message per completion instead.
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: ahci irq mode=msi line={} pin={} vector={} address={:#012x} data={:#06x} ports={} status=ready",
                    route.line,
                    route.pin,
                    ahci::AHCI_VECTOR,
                    route.msi_address,
                    route.msi_data,
                    route.ports
                );
            } else {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: ahci irq line={} pin={} gsi={} vector={} ports={} status=ready",
                    route.line,
                    route.pin,
                    route.gsi,
                    ahci::AHCI_VECTOR,
                    route.ports
                );
            }
        }
        Ok(None) => {}
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR hw: ahci irq unavailable reason={error}");
        }
    }
    // The SCI shares the I/O APIC with the PS/2 lines: FADT names it as a global
    // system interrupt, and the MADT override tells us it is level-triggered and
    // active-low, which is exactly what a shared PCI/ISA line needs.
    if let Some(fadt) = *FADT.lock() {
        match u8::try_from(fadt.sci_interrupt) {
            Ok(irq) => match chip.route_isa(&madt, irq, power::SCI_VECTOR) {
                Ok(gsi) => {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR power: sci gsi={gsi} vector={}",
                        power::SCI_VECTOR
                    );
                    // SAFETY: The SCI gate and route are installed and the BSP
                    // exclusively owns the PM1 blocks.
                    if let Err(error) =
                        unsafe { power::init(serial, &fadt, *S5.lock(), *S3.lock()) }
                    {
                        let _ = writeln!(serial, "VANTHEOR power: unavailable reason={error}");
                    }
                }
                Err(error) => {
                    let _ = writeln!(serial, "VANTHEOR power: sci route failed reason={error}");
                }
            },
            Err(_) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR power: sci {} is outside the ISA range",
                    fadt.sci_interrupt
                );
            }
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR hw: ioapic id={} entries={} cpus={} pic={:#04x},{:#04x} key={}:{} mouse={}:{}",
        madt.ioapic.map_or(0, |entry| entry.id),
        chip.max_entry(),
        madt.cpus,
        master,
        slave,
        keyboard,
        input::KEYBOARD_VECTOR,
        mouse,
        input::MOUSE_VECTOR
    );
    // Every enabled local APIC entry firmware published, plus the one this CPU
    // is actually running on. AP bring-up will consume exactly this list.
    let _ = write!(
        serial,
        "VANTHEOR smp: cpus={} bsp={} apic_ids=",
        madt.cpus,
        crate::arch::apic::id()
    );
    for (index, id) in madt.lapic_ids().iter().enumerate() {
        if index > 0 {
            let _ = write!(serial, ",");
        }
        let _ = write!(serial, "{id}");
    }
    let _ = writeln!(serial);
    Ok(())
}

/// Trims trailing NUL/space padding from a firmware text field.
fn text(bytes: &[u8]) -> &str {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == 0 || bytes[end - 1] == b' ') {
        end -= 1;
    }
    core::str::from_utf8(&bytes[..end]).unwrap_or("?")
}

/// Reports the discovered hardware and validates the firmware ACPI tables.
pub fn init(serial: &mut SerialPort, acpi_rsdp: u64) -> Result<(), &'static str> {
    inventory::note_rsdp(acpi_rsdp);
    let (devices, count) = pci::enumerate();
    let mut storage = 0usize;
    let mut usb = 0usize;
    let mut network = 0usize;
    let mut audio = 0usize;
    let mut display = 0usize;
    let mut nvme = 0usize;
    let mut nvme_device = None;
    let mut ahci = None;
    let mut xhci_device = None;
    let mut network_device = None;
    let mut gpu_device = None;
    let mut audio_device = None;
    let mut hda_device = None;
    for device in &devices[..count] {
        match device.base_class() {
            0x01 => {
                storage += 1;
                match device.subclass() {
                    0x06 => ahci = Some(*device),
                    0x08 => {
                        nvme += 1;
                        if nvme_device.is_none() {
                            nvme_device = Some(*device);
                        }
                    }
                    _ => {}
                }
            }
            0x02 => {
                network += 1;
                // The QEMU test NIC is an 82540EM; keep the first one seen.
                if network_device.is_none()
                    && device.vendor == 0x8086
                    && matches!(device.device, 0x100e | 0x100f)
                {
                    network_device = Some(*device);
                }
            }
            0x03 => {
                display += 1;
                // QEMU's virtio-gpu is a Red Hat vendor device with the GPU
                // function id, in legacy (0x1010) or modern (0x1050) form.
                if gpu_device.is_none()
                    && device.vendor == 0x1af4
                    && matches!(device.device, 0x1010 | 0x1050)
                {
                    gpu_device = Some(*device);
                }
            }
            0x04 => {
                audio += 1;
                // Subclass 0x01 is an AC'97 codec, 0x03 is a High Definition
                // Audio controller; both are claimed, each by its own driver.
                if audio_device.is_none() && device.subclass() == 0x01 {
                    audio_device = Some(*device);
                }
                if hda_device.is_none() && device.subclass() == 0x03 {
                    hda_device = Some(*device);
                }
            }
            0x0c if device.subclass() == 0x03 => {
                usb += 1;
                if device.class & 0xff == 0x30 && xhci_device.is_none() {
                    xhci_device = Some(*device);
                }
            }
            _ => {}
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR hw: pci devices={count} storage={storage} usb={usb} network={network} audio={audio} display={display}"
    );
    // Hand the enumerated functions to the driver framework before any probe
    // touches a device: matching, capability checks and conflicts happen there.
    crate::drivers::start(&devices[..count], serial);

    match network_device {
        Some(device) => {
            crate::drivers::begin("e1000");
            match e1000::init(&device, serial) {
                Ok(()) => crate::drivers::finish("e1000", Ok(())),
                Err(error) => {
                    crate::drivers::finish("e1000", Err(error));
                    let _ = writeln!(serial, "VANTHEOR net: driver failed reason={error}");
                }
            }
        }
        None if network > 0 => {
            let _ = writeln!(
                serial,
                "VANTHEOR hw: network controllers={network} driver=absent"
            );
        }
        None => {}
    }

    if let Some(device) = gpu_device {
        crate::drivers::begin("virtio-gpu");
        match virtio_gpu::init(&device, serial) {
            Ok(()) => crate::drivers::finish("virtio-gpu", Ok(())),
            Err(error) => {
                crate::drivers::finish("virtio-gpu", Err(error));
                let _ = writeln!(serial, "VANTHEOR gpu: driver failed reason={error}");
            }
        }
    }
    match audio_device {
        Some(device) => {
            crate::drivers::begin("ac97");
            match ac97::init(&device, serial) {
                Ok(()) => crate::drivers::finish("ac97", Ok(())),
                Err(error) => {
                    crate::drivers::finish("ac97", Err(error));
                    let _ = writeln!(serial, "VANTHEOR audio: driver failed reason={error}");
                }
            }
        }
        None if audio > 0 => {
            let _ = writeln!(
                serial,
                "VANTHEOR hw: audio controllers={audio} driver=absent"
            );
        }
        None => {}
    }
    if let Some(device) = hda_device {
        crate::drivers::begin("hda");
        match hda::init(&device, serial) {
            Ok(()) => crate::drivers::finish("hda", Ok(())),
            Err(error) => {
                crate::drivers::finish("hda", Err(error));
                let _ = writeln!(serial, "VANTHEOR hda: driver failed reason={error}");
            }
        }
    }

    match ahci {
        Some(device) => {
            crate::drivers::begin("ahci");
            match ahci::probe(&device, serial) {
                Ok(controller) => {
                    crate::drivers::finish("ahci", Ok(()));
                    let _ = writeln!(
                        serial,
                        "VANTHEOR hw: ahci abar={:#x} version={:#06x} ports={} disks={}",
                        controller.abar, controller.version, controller.ports, controller.count
                    );
                    for disk in &controller.disks[..controller.count] {
                        let _ = writeln!(
                            serial,
                            "VANTHEOR hw: ahci disk port={} sectors={} model=\"{}\" flush={}",
                            disk.port,
                            disk.sectors,
                            text(&disk.model),
                            disk.flush.name()
                        );
                    }
                    if controller.count == 0 {
                        let _ = writeln!(serial, "VANTHEOR hw: ahci disk none");
                    }
                    *CONTROLLER.lock() = Some(controller);
                }
                Err(error) => {
                    crate::drivers::finish("ahci", Err(error));
                    let (interrupt, task_file) = ahci::last_error();
                    let _ = writeln!(
                        serial,
                        "VANTHEOR hw: ahci probe failed error={error} is={interrupt:#010x} tfd={task_file:#010x}"
                    );
                }
            }
        }
        None => {
            let _ = writeln!(serial, "VANTHEOR hw: ahci none");
        }
    }
    match nvme_device {
        Some(device) => {
            crate::drivers::begin("nvme");
            match nvme::init(&device, serial) {
                Ok(controller) => {
                    crate::drivers::finish("nvme", Ok(()));
                    *NVME.lock() = Some(controller);
                }
                Err(error) => {
                    crate::drivers::finish("nvme", Err(error));
                    let _ = writeln!(serial, "VANTHEOR hw: nvme probe failed error={error}");
                }
            }
        }
        None if nvme > 0 => {
            let _ = writeln!(serial, "VANTHEOR hw: nvme controllers={nvme} driver=absent");
        }
        None => {}
    }
    match xhci_device {
        Some(device) => {
            crate::drivers::begin("xhci");
            match xhci::init(&device, serial) {
                Ok(()) => {
                    crate::drivers::finish("xhci", Ok(()));
                    // A configured boot HID interface is a device of its own on
                    // the USB bus; hand it to the framework as a class device.
                    if xhci::ready() {
                        if let Some((vendor, product, class)) = xhci::attached() {
                            crate::drivers::attach_usb(
                                vendor,
                                product,
                                class,
                                xhci::slot(),
                                serial,
                            );
                        }
                    }
                }
                Err(error) => {
                    crate::drivers::finish("xhci", Err(error));
                    let _ = writeln!(serial, "VANTHEOR usb: driver failed reason={error}");
                }
            }
        }
        None if usb > 0 => {
            let _ = writeln!(
                serial,
                "VANTHEOR hw: usb controllers={usb} xhci=0 driver=absent"
            );
        }
        None => {}
    }

    let report = acpi::probe(acpi_rsdp)?;
    *MADT.lock() = report.madt;
    *FADT.lock() = report.fadt;
    *S5.lock() = report
        .fadt
        .map(|fadt| u64::from(fadt.dsdt))
        .or(report.dsdt)
        .filter(|address| *address != 0)
        .and_then(acpi::s5_type);
    *S3.lock() = report
        .fadt
        .map(|fadt| u64::from(fadt.dsdt))
        .or(report.dsdt)
        .filter(|address| *address != 0)
        .and_then(|address| acpi::sleep_type(address, *b"_S3_"));
    // Battery presence is read from the DSDT byte stream. Without an AML
    // interpreter only presence can be answered, so the charge level is
    // reported as unknown instead of guessed.
    let battery = report
        .fadt
        .map(|fadt| u64::from(fadt.dsdt))
        .or(report.dsdt)
        .filter(|address| *address != 0)
        .map(acpi::has_battery)
        .unwrap_or(false);
    power::set_battery(battery);
    let _ = writeln!(
        serial,
        "VANTHEOR power: battery present={} source={} percent=unknown",
        battery as usize,
        power::source_name()
    );
    if let Some(madt) = report.madt {
        let _ = writeln!(
            serial,
            "VANTHEOR hw: madt cpus={} ioapic={:#x} gsi_base={} overrides={}",
            madt.cpus,
            madt.ioapic.map_or(0, |entry| u64::from(entry.address)),
            madt.ioapic.map_or(0, |entry| entry.gsi_base),
            madt.override_count
        );
    }
    if report.madt.is_none() {
        // Signatures are ASCII by ACPI convention; unprintable bytes become '?'.
        let mut text = [b'?'; 128];
        let mut used = 0usize;
        for (signature, address) in report.signatures[..report.signature_count].iter() {
            let hex = *address;
            for byte in signature {
                if used < text.len() {
                    text[used] = if byte.is_ascii_graphic() { *byte } else { b'?' };
                    used += 1;
                }
            }
            if used + 14 < text.len() {
                text[used..used + 3].copy_from_slice(b" @ ");
                used += 3;
                for shift in (0..8).rev() {
                    let digit = ((hex >> (shift * 4)) & 0xf) as u8;
                    text[used] = if digit < 10 {
                        b'0' + digit
                    } else {
                        b'a' + digit - 10
                    };
                    used += 1;
                }
            }
        }
        let list = core::str::from_utf8(&text[..used]).unwrap_or("?");
        let _ = writeln!(
            serial,
            "VANTHEOR hw: madt none note={} tables={}",
            report.madt_note, list
        );
    }
    match report.fadt {
        Some(fadt) => {
            let _ = writeln!(
                serial,
                "VANTHEOR hw: acpi rsdp={:#x} revision={} oem={} entries={} fadt=yes sci={} pm1a={:#x}",
                report.rsdp,
                report.revision,
                text(&report.oem_id),
                report.entries,
                fadt.sci_interrupt,
                fadt.pm1a_control
            );
        }
        None => {
            let _ = writeln!(
                serial,
                "VANTHEOR hw: acpi rsdp={:#x} revision={} oem={} entries={} fadt=no",
                report.rsdp,
                report.revision,
                text(&report.oem_id),
                report.entries
            );
        }
    }
    crate::drivers::report(serial);
    Ok(())
}
