//! Driver framework: device table, matching, lifecycle, and signed allow list.
//!
//! The registry is the single place that decides which driver owns a device.
//! A driver announces a match rule plus the resources it claims; the framework
//! rejects claims that name a BAR the device does not decode, resolves
//! competing matches by priority, records how long each probe took, and rolls
//! back to the previous version when the leading candidate is refused. A
//! driver that the hybrid-signed release manifest does not name never reaches
//! `Active`, so an unsigned binary cannot take over a device even though it is
//! linked into the kernel.
//!
//! Scope: this is the kernel-mode half of the driver stack. Firmware loading,
//! user-mode drivers and vendor SDKs are outside what a `no_std` kernel can own.

use alloc::vec::Vec;
use core::fmt::Write;

use vantheor_serial::SerialPort;

use crate::hw::pci;
use crate::release;
use crate::sync::IrqLock;

/// Upper bound on registered driver entries; registration beyond this is refused.
pub const MAX_DRIVERS: usize = 32;
/// Upper bound on devices retained for matching.
pub const MAX_DEVICES: usize = 32;

/// Bus a device was discovered on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bus {
    Pci,
    Usb,
}

/// One discoverable function, from PCI enumeration or a USB descriptor walk.
#[derive(Clone, Copy)]
pub struct Device {
    pub bus: Bus,
    /// PCI `bus<<16 | slot<<8 | function`, or the USB slot for a USB function.
    pub address: u64,
    pub vendor: u16,
    pub device: u16,
    /// Base class, subclass and programming interface packed as `base<<16|sub<<8|prog`.
    pub class: u32,
    /// PCI configuration access; `None` for a USB function.
    pub pci: Option<pci::Device>,
}

impl Device {
    fn from_pci(device: pci::Device) -> Self {
        Self {
            bus: Bus::Pci,
            address: (u64::from(device.bus) << 16)
                | (u64::from(device.slot) << 8)
                | u64::from(device.function),
            vendor: device.vendor,
            device: device.device,
            class: device.class,
            pci: Some(device),
        }
    }

    fn class_base(&self) -> u8 {
        (self.class >> 16) as u8
    }

    fn class_sub(&self) -> u8 {
        (self.class >> 8) as u8
    }

    fn class_prog(&self) -> u8 {
        self.class as u8
    }

    fn memory_bar(&self, index: usize) -> Option<u64> {
        self.pci?.memory_bar(index)
    }

    fn memory_bar_size(&self, index: usize) -> Option<u64> {
        self.pci?.memory_bar_size(index)
    }

    /// I/O BAR base of a type-0 function, or `None` when the slot is a memory BAR.
    fn io_bar(&self, index: usize) -> Option<u16> {
        let value = *self.pci?.bars.get(index)?;
        (value != 0 && value != 0xffff_ffff && value & 1 == 1).then(|| (value & !3) as u16)
    }

    fn interrupt_pin(&self) -> u8 {
        self.pci
            .map_or(0, |device| ((device.config_read32(0x3c) >> 8) & 0xff) as u8)
    }

    /// True when the function is allowed to act as a PCI bus master.
    fn bus_master(&self) -> bool {
        self.pci
            .is_some_and(|device| device.config_read32(0x04) & (1 << 2) != 0)
    }

    /// Writes `pci:00:1f.2` or `usb:1`.
    fn write_name(&self, serial: &mut SerialPort) -> core::fmt::Result {
        match self.bus {
            Bus::Pci => write!(
                serial,
                "pci:{:02x}:{:02x}.{}",
                (self.address >> 16) & 0xff,
                (self.address >> 8) & 0xff,
                self.address & 0xff
            ),
            Bus::Usb => write!(serial, "usb:{}", self.address),
        }
    }
}

/// How a driver recognises its device.
#[derive(Clone, Copy)]
pub enum Matcher {
    /// An explicit `(vendor, device)` list.
    Ids(&'static [(u16, u16)]),
    /// A class triple, with optional subclass and programming interface.
    Class {
        base: u8,
        sub: Option<u8>,
        prog: Option<u8>,
    },
}

impl Matcher {
    fn matches(self, device: &Device) -> bool {
        match self {
            Matcher::Ids(ids) => ids
                .iter()
                .any(|(vendor, product)| *vendor == device.vendor && *product == device.device),
            Matcher::Class { base, sub, prog } => {
                device.class_base() == base
                    && sub.map_or(true, |value| value == device.class_sub())
                    && prog.map_or(true, |value| value == device.class_prog())
            }
        }
    }
}

/// Resources a driver claims; the registry checks them against the device.
#[derive(Clone, Copy)]
pub struct Caps {
    /// `(BAR index, minimum length)` pairs the driver needs mapped as memory.
    pub mmio: &'static [(u8, u64)],
    /// `(BAR index, minimum length)` pairs the driver needs as port I/O.
    pub io: &'static [(u8, u64)],
    pub irq: bool,
    pub dma: bool,
}

/// One registered driver version.
pub struct Spec {
    pub name: &'static str,
    pub version: u16,
    pub priority: u8,
    pub matcher: Matcher,
    pub caps: Caps,
}

/// Lifecycle state of one registry entry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Signed and known, not bound to a device.
    Registered,
    /// Bound to a device, waiting for its probe.
    Matched,
    /// Probe in flight.
    Probing,
    /// Probe finished and the driver owns the device.
    Active,
    /// Probe failed; the device is isolated with this driver.
    Failed,
    /// Capability claim refused before the device was handed over.
    Denied,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Registered => "registered",
            State::Matched => "matched",
            State::Probing => "probing",
            State::Active => "active",
            State::Failed => "failed",
            State::Denied => "denied",
        }
    }
}

struct Entry {
    spec: &'static Spec,
    device: Option<usize>,
    state: State,
    started: u64,
    cycles: u64,
    note: &'static str,
}

struct Registry {
    entries: Vec<Entry>,
    devices: Vec<Device>,
    signed: usize,
    rejected: usize,
    conflicts: usize,
    denied: usize,
    rollbacks: usize,
}

impl Registry {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            devices: Vec::new(),
            signed: 0,
            rejected: 0,
            conflicts: 0,
            denied: 0,
            rollbacks: 0,
        }
    }
}

static REGISTRY: IrqLock<Registry> = IrqLock::new(Registry::new());

const EMPTY_CAPS: Caps = Caps {
    mmio: &[],
    io: &[],
    irq: false,
    dma: false,
};

const E1000_IDS: [(u16, u16); 2] = [(0x8086, 0x100e), (0x8086, 0x100f)];
const VIRTIO_GPU_IDS: [(u16, u16); 2] = [(0x1af4, 0x1010), (0x1af4, 0x1050)];
const SMBUS_IDS: [(u16, u16); 1] = [(0x8086, 0x2930)];

/// The driver table. The signed manifest in `kernel/build.rs` names exactly the
/// versions below; `nvme-unsigned` is deliberately absent to prove that a
/// signed allow list, not the linker, is what grants activation.
static SPECS: [Spec; 12] = [
    Spec {
        name: "ahci",
        version: 1,
        priority: 90,
        matcher: Matcher::Class {
            base: 0x01,
            sub: Some(0x06),
            prog: None,
        },
        caps: Caps {
            mmio: &[(5, 0x2000)],
            irq: false,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "nvme",
        version: 1,
        priority: 95,
        matcher: Matcher::Class {
            base: 0x01,
            sub: Some(0x08),
            prog: None,
        },
        // BAR0 carries the controller registers and the doorbell window. The
        // driver completes by polling, so it claims no interrupt line.
        caps: Caps {
            mmio: &[(0, 0x4000)],
            irq: false,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "e1000",
        version: 1,
        priority: 80,
        matcher: Matcher::Ids(&E1000_IDS),
        caps: Caps {
            mmio: &[(0, 0x4000)],
            irq: true,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "xhci",
        version: 1,
        priority: 80,
        matcher: Matcher::Class {
            base: 0x0c,
            sub: Some(0x03),
            prog: Some(0x30),
        },
        caps: Caps {
            mmio: &[(0, 0x1000)],
            irq: false,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "virtio-gpu",
        version: 1,
        priority: 80,
        matcher: Matcher::Ids(&VIRTIO_GPU_IDS),
        caps: EMPTY_CAPS,
    },
    Spec {
        name: "ac97",
        version: 1,
        priority: 85,
        matcher: Matcher::Class {
            base: 0x04,
            sub: Some(0x01),
            prog: None,
        },
        caps: Caps {
            io: &[(0, 0x10), (1, 0x10)],
            irq: false,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "hda",
        version: 1,
        priority: 85,
        matcher: Matcher::Class {
            base: 0x04,
            sub: Some(0x03),
            prog: None,
        },
        caps: Caps {
            mmio: &[(0, 0x1000)],
            irq: false,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "usb-hid",
        version: 1,
        priority: 70,
        matcher: Matcher::Class {
            base: 0x03,
            sub: Some(0x01),
            prog: None,
        },
        caps: EMPTY_CAPS,
    },
    Spec {
        name: "smbus",
        version: 2,
        priority: 60,
        matcher: Matcher::Ids(&SMBUS_IDS),
        // Version 2 assumes a memory-mapped register window the ICH9 function
        // does not decode: the claim is refused before any register is touched.
        caps: Caps {
            mmio: &[(4, 0x10)],
            irq: false,
            dma: false,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "smbus",
        version: 1,
        priority: 50,
        matcher: Matcher::Ids(&SMBUS_IDS),
        caps: Caps {
            io: &[(4, 0x10)],
            irq: false,
            dma: false,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "pci-ata-legacy",
        version: 1,
        priority: 40,
        matcher: Matcher::Class {
            base: 0x01,
            sub: Some(0x06),
            prog: None,
        },
        caps: Caps {
            io: &[(0, 0x10)],
            irq: true,
            dma: true,
            ..EMPTY_CAPS
        },
    },
    Spec {
        name: "nvme-unsigned",
        version: 1,
        priority: 80,
        matcher: Matcher::Class {
            base: 0x01,
            sub: Some(0x08),
            prog: None,
        },
        caps: Caps {
            mmio: &[(0, 0x1000)],
            irq: true,
            dma: true,
            ..EMPTY_CAPS
        },
    },
];

fn write_caps(serial: &mut SerialPort, caps: &Caps) -> core::fmt::Result {
    let mut written = false;
    let mut separate = |serial: &mut SerialPort, text: &str| {
        if written {
            write!(serial, ",")?;
        }
        write!(serial, "{text}")?;
        written = true;
        Ok(())
    };
    if !caps.mmio.is_empty() {
        separate(serial, "mmio")?;
    }
    if !caps.io.is_empty() {
        separate(serial, "io")?;
    }
    if caps.irq {
        separate(serial, "irq")?;
    }
    if caps.dma {
        separate(serial, "dma")?;
    }
    if !written {
        write!(serial, "none")?;
    }
    Ok(())
}

/// Checks a driver's claimed resources against what the device actually decodes.
fn validate(device: &Device, caps: &Caps) -> Result<(), &'static str> {
    // BAR decoding only exists on type-0 (endpoint) headers.
    if (!caps.mmio.is_empty() || !caps.io.is_empty())
        && device.pci.is_some_and(|pci| pci.header & 0x7f != 0)
    {
        return Err("header");
    }
    for (index, length) in caps.mmio {
        let Some(base) = device.memory_bar(usize::from(*index)) else {
            return Err("mmio-bar");
        };
        if base == 0 {
            return Err("mmio-bar");
        }
        if device
            .memory_bar_size(usize::from(*index))
            .is_some_and(|size| size < *length)
        {
            return Err("mmio-length");
        }
    }
    for (index, _length) in caps.io {
        if device.io_bar(usize::from(*index)).is_none() {
            return Err("io-bar");
        }
    }
    if caps.irq && device.interrupt_pin() == 0 {
        return Err("irq-pin");
    }
    Ok(())
}

fn register(registry: &mut Registry, spec: &'static Spec, trusted: bool, serial: &mut SerialPort) {
    if !trusted || !release::driver_signed(spec.name, spec.version) {
        registry.rejected += 1;
        let _ = writeln!(
            serial,
            "VANTHEOR drivers: signature driver={} version={} verify=rejected reason=not-in-signed-manifest",
            spec.name, spec.version
        );
        return;
    }
    if registry.entries.len() == MAX_DRIVERS {
        return;
    }
    registry.signed += 1;
    registry.entries.push(Entry {
        spec,
        device: None,
        state: State::Registered,
        started: 0,
        cycles: 0,
        note: "",
    });
}

/// Binds at most one driver per device, preferring the highest priority claim.
fn select(registry: &mut Registry, device: usize, serial: &mut SerialPort) {
    let mut candidates = [0usize; MAX_DRIVERS];
    let mut count = 0usize;
    for index in 0..registry.entries.len() {
        let entry = &registry.entries[index];
        if entry.device.is_some() || entry.state != State::Registered {
            continue;
        }
        if !entry.spec.matcher.matches(&registry.devices[device]) {
            continue;
        }
        if count == candidates.len() {
            break;
        }
        candidates[count] = index;
        count += 1;
    }
    if count == 0 {
        return;
    }
    for position in 1..count {
        let mut cursor = position;
        while cursor > 0
            && registry.entries[candidates[cursor]].spec.priority
                > registry.entries[candidates[cursor - 1]].spec.priority
        {
            candidates.swap(cursor, cursor - 1);
            cursor -= 1;
        }
    }
    // Two different drivers claiming one device is a conflict; two versions of
    // the same driver are a version choice, not a conflict.
    let conflicted = (1..count).any(|slot| {
        registry.entries[candidates[slot]].spec.name
            != registry.entries[candidates[0]].spec.name
    });
    if conflicted {
        registry.conflicts += 1;
    }

    let mut chosen = None;
    for slot in 0..count {
        let index = candidates[slot];
        match validate(&registry.devices[device], &registry.entries[index].spec.caps) {
            Ok(()) => {
                chosen = Some((slot, index));
                break;
            }
            Err(field) => {
                let name = registry.entries[index].spec.name;
                let version = registry.entries[index].spec.version;
                registry.entries[index].state = State::Denied;
                registry.entries[index].note = field;
                registry.denied += 1;
                let _ = write!(
                    serial,
                    "VANTHEOR drivers: capability driver={name} version={version} field={field} result=denied device="
                );
                let _ = registry.devices[device].write_name(serial);
                let _ = writeln!(serial);
            }
        }
    }
    let Some((slot, index)) = chosen else {
        return;
    };
    let winner_name = registry.entries[index].spec.name;
    let winner_priority = registry.entries[index].spec.priority;
    if conflicted {
        let loser = (1..count)
            .map(|candidate| candidates[candidate])
            .find(|candidate| registry.entries[*candidate].spec.name != winner_name);
        if let Some(loser) = loser {
            let loser_name = registry.entries[loser].spec.name;
            let loser_priority = registry.entries[loser].spec.priority;
            let _ = write!(
                serial,
                "VANTHEOR drivers: conflict winner={winner_name} priority={winner_priority} loser={loser_name} priority={loser_priority} device="
            );
            let _ = registry.devices[device].write_name(serial);
            let _ = writeln!(serial);
        }
    }
    if slot > 0 {
        registry.rollbacks += 1;
        let previous_name = registry.entries[candidates[slot - 1]].spec.name;
        let previous_version = registry.entries[candidates[slot - 1]].spec.version;
        let winner_version = registry.entries[index].spec.version;
        let _ = write!(
            serial,
            "VANTHEOR drivers: rollback driver={previous_name} from={previous_version} to={winner_version} reason=capability device="
        );
        let _ = registry.devices[device].write_name(serial);
        let _ = writeln!(serial);
    }
    let winner = &mut registry.entries[index];
    winner.device = Some(device);
    winner.state = State::Matched;
}

/// Builds the device table, registers the signed drivers, and matches them.
pub fn start(devices: &[pci::Device], serial: &mut SerialPort) {
    let mut registry = REGISTRY.lock();
    registry.entries.clear();
    registry.devices.clear();
    registry.signed = 0;
    registry.rejected = 0;
    registry.conflicts = 0;
    registry.denied = 0;
    registry.rollbacks = 0;
    for device in devices {
        if registry.devices.len() == MAX_DEVICES {
            break;
        }
        registry.devices.push(Device::from_pci(*device));
    }
    // The allow list is only as trustworthy as the signature over it, so both
    // are checked here, before a single device is matched.
    let trusted = release::manifest_hybrid_ok();
    for spec in &SPECS {
        register(&mut registry, spec, trusted, serial);
    }
    let hybrid = if trusted { "ok" } else { "failed" };
    let _ = writeln!(
        serial,
        "VANTHEOR drivers: manifest declared={} signed={} rejected={} hybrid={hybrid}",
        SPECS.len(),
        registry.signed,
        registry.rejected
    );
    for index in 0..registry.devices.len() {
        select(&mut registry, index, serial);
    }
}

/// Reads the timestamp counter; probe cost is reported in these cycles because
/// driver probing finishes before the scheduler's timer starts counting.
fn cycles() -> u64 {
    // SAFETY: `_rdtsc` is unconditionally available on x86_64 and has no effects.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Marks the matched driver for `name` as probing and starts its timer.
pub fn begin(name: &str) {
    let mut registry = REGISTRY.lock();
    let now = cycles();
    if let Some(entry) = registry
        .entries
        .iter_mut()
        .find(|entry| entry.spec.name == name && entry.state == State::Matched)
    {
        entry.state = State::Probing;
        entry.started = now;
    }
}

/// Records a probe outcome; a failure keeps the device isolated with its driver.
pub fn finish(name: &str, result: Result<(), &'static str>) {
    let mut registry = REGISTRY.lock();
    let now = cycles();
    if let Some(entry) = registry
        .entries
        .iter_mut()
        .find(|entry| entry.spec.name == name && entry.state == State::Probing)
    {
        entry.cycles = now.saturating_sub(entry.started);
        match result {
            Ok(()) => entry.state = State::Active,
            Err(reason) => {
                entry.state = State::Failed;
                entry.note = reason;
            }
        }
    }
}

/// Adds the USB function behind an xHCI controller and activates its HID driver.
pub fn attach_usb(vendor: u16, product: u16, class: u32, slot: u8, serial: &mut SerialPort) {
    let mut registry = REGISTRY.lock();
    if registry.devices.len() == MAX_DEVICES {
        return;
    }
    registry.devices.push(Device {
        bus: Bus::Usb,
        address: u64::from(slot),
        vendor,
        device: product,
        class,
        pci: None,
    });
    let index = registry.devices.len() - 1;
    select(&mut registry, index, serial);
    // The xHCI driver already configured the boot HID interface, so the device
    // class driver is active as soon as it is bound.
    if let Some(entry) = registry
        .entries
        .iter_mut()
        .find(|entry| entry.device == Some(index) && entry.state == State::Matched)
    {
        entry.state = State::Active;
    }
}

/// The SMBus function has no register-level driver; its candidate says so.
fn stub_probe() -> Result<(), &'static str> {
    Err("smbus: controller programming unsupported")
}

/// Probes the unsupported controller, then prints every binding and a summary.
pub fn report(serial: &mut SerialPort) {
    begin("smbus");
    finish("smbus", stub_probe());
    let registry = REGISTRY.lock();
    for (index, device) in registry.devices.iter().enumerate() {
        let Some(entry) = registry
            .entries
            .iter()
            .find(|entry| entry.device == Some(index))
        else {
            continue;
        };
        if entry.state == State::Failed {
            let _ = write!(serial, "VANTHEOR drivers: fail device=");
            let _ = device.write_name(serial);
            let _ = writeln!(
                serial,
                " driver={} version={} state=failed reason={}",
                entry.spec.name, entry.spec.version, entry.note
            );
            continue;
        }
        let _ = write!(serial, "VANTHEOR drivers: match device=");
        let _ = device.write_name(serial);
        let _ = write!(
            serial,
            " driver={} version={} priority={} state={} cycles={} caps=",
            entry.spec.name,
            entry.spec.version,
            entry.spec.priority,
            entry.state.name(),
            entry.cycles
        );
        let _ = write_caps(serial, &entry.spec.caps);
        if device.bus == Bus::Pci {
            let _ = write!(serial, " bus_master={}", device.bus_master() as u8);
        }
        let _ = writeln!(serial);
    }
    let matched = registry
        .entries
        .iter()
        .filter(|entry| entry.device.is_some())
        .count();
    let active = registry
        .entries
        .iter()
        .filter(|entry| entry.state == State::Active)
        .count();
    let failed = registry
        .entries
        .iter()
        .filter(|entry| entry.state == State::Failed)
        .count();
    let _ = writeln!(
        serial,
        "VANTHEOR drivers: summary registered={} signed={} rejected={} devices={} matched={matched} active={active} failed={failed} denied={} conflicts={} rollbacks={}",
        registry.entries.len(),
        registry.signed,
        registry.rejected,
        registry.devices.len(),
        registry.denied,
        registry.conflicts,
        registry.rollbacks
    );
}
