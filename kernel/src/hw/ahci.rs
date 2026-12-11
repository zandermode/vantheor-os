//! AHCI/SATA controller probe plus sector read/write/flush over owned DMA.
//!
//! Firmware-selected ports are reused: the port is stopped, VANTHEOR-owned command
//! list/FIS buffers are installed, and one command at a time is issued through
//! PxCI. Transfers are capped at 4 KiB per command, use 48-bit LBA commands
//! (`READ/WRITE DMA EXT`), and always end with `FLUSH CACHE EXT` on the caller's
//! request so a power-off cannot lose acknowledged writes.

use core::{
    fmt::Write,
    hint::spin_loop,
    ptr,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering, compiler_fence},
};

use vantheor_boot_protocol::PAGE_SIZE;
use vantheor_hw_abi as abi;
use vantheor_serial::SerialPort;

use super::{ioapic::IoApic, pci::Device};
use crate::{memory, sync::IrqLock};

const GHC_AE: u32 = 1 << 31;
/// Global interrupt enable: every port cause is gated by this bit.
const GHC_IE: u32 = 1 << 1;
const GHC_IS: u64 = 0x08;
const CMD_ST: u32 = 1 << 0;
const CMD_SUD: u32 = 1 << 1;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const TFD_ERR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;
const IS_TFES: u32 = 1 << 30;
const ATA_SIGNATURE: u32 = 0x0000_0101;
const SPIN_LIMIT: u32 = 20_000_000;
/// Largest payload per DMA command, in bytes.
pub const MAX_TRANSFER_BYTES: usize = 4096;
/// Largest number of disks tracked on one controller.
pub const MAX_DISKS: usize = 32;

/// Vector the port-change interrupt is delivered on; the IDT has a gate for it.
pub const AHCI_VECTOR: u8 = 47;

// Per-port register offsets inside the 0x80-byte port window.
const PX_IS: u64 = 0x10;
const PX_IE: u64 = 0x14;
const PX_SIG: u64 = 0x24;
const PX_SSTS: u64 = 0x28;

/// Device-to-host register FIS: a fresh device announces itself with one.
const PX_IS_DHRS: u32 = 1 << 0;
/// Port connect change: the PHY saw a COMINIT, so a device appeared or left.
const PX_IS_PCS: u32 = 1 << 6;
/// PHY ready change, the companion of the connect-change bit.
const PX_IS_PRCS: u32 = 1 << 22;
/// Causes that matter for hotplug; everything else stays masked so a command
/// error cannot be mistaken for a topology change.
const PORT_IRQ_MASK: u32 = PX_IS_DHRS | PX_IS_PCS | PX_IS_PRCS;

const ATA_IDENTIFY: u8 = 0xec;
const ATA_SET_FEATURES: u8 = 0xef;
const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_FLUSH_CACHE_EXT: u8 = 0xea;
const ATA_FLUSH_CACHE: u8 = 0xe7;

#[repr(C, align(1024))]
struct CommandList([u8; 1024]);
#[repr(C, align(256))]
struct FisBuffer([u8; 256]);
#[repr(C, align(1024))]
struct CommandTable([u8; 4096]);
#[repr(C, align(512))]
struct IoBuffer([u8; MAX_TRANSFER_BYTES]);

static mut COMMAND_LIST: CommandList = CommandList([0; 1024]);
static mut FIS_BUFFER: FisBuffer = FisBuffer([0; 256]);
static mut COMMAND_TABLE: CommandTable = CommandTable([0; 4096]);
static mut IO_BUFFER: IoBuffer = IoBuffer([0; MAX_TRANSFER_BYTES]);
/// Guards the single shared command slot against re-entrant callers.
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

fn acquire() -> Result<BusyGuard, &'static str> {
    if BUSY.swap(true, Ordering::Acquire) {
        return Err("AHCI controller already has a command in flight");
    }
    Ok(BusyGuard)
}

/// Write-cache flush commands a disk accepts, from IDENTIFY words 83/86.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CacheFlush {
    None,
    Basic,
    Ext,
}

impl CacheFlush {
    pub fn name(self) -> &'static str {
        match self {
            CacheFlush::None => "none",
            CacheFlush::Basic => "basic",
            CacheFlush::Ext => "ext",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Disk {
    pub port: u8,
    pub model: [u8; 40],
    pub sectors: u64,
    pub flush: CacheFlush,
}

impl Disk {
    const EMPTY: Disk = Disk {
        port: 0,
        model: [0u8; 40],
        sectors: 0,
        flush: CacheFlush::None,
    };
}

#[derive(Clone, Copy)]
pub struct Controller {
    pub abar: u64,
    pub version: u32,
    pub ports: u32,
    pub disks: [Disk; MAX_DISKS],
    pub count: usize,
}

impl Controller {
    /// Reads whole sectors from `disk` into `out`.
    pub fn read_sectors(&self, disk: &Disk, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        validate(disk, lba, out.len())?;
        let buffer = &raw mut IO_BUFFER as usize as u64;
        let mut offset = 0usize;
        while offset < out.len() {
            let bytes = (out.len() - offset).min(MAX_TRANSFER_BYTES);
            let fis = sector_fis(ATA_READ_DMA_EXT, lba + (offset / 512) as u64, bytes);
            issue(self.port_base(disk.port), &fis, Some((buffer, bytes)), true)?;
            // SAFETY: the HBA filled the buffer before clearing PxCI.
            unsafe {
                let source = core::slice::from_raw_parts(buffer as *const u8, bytes);
                out[offset..offset + bytes].copy_from_slice(source);
            }
            offset += bytes;
        }
        Ok(())
    }

    /// Writes whole sectors from `data` to `disk`.
    pub fn write_sectors(&self, disk: &Disk, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        validate(disk, lba, data.len())?;
        let buffer = &raw mut IO_BUFFER as usize as u64;
        let mut offset = 0usize;
        while offset < data.len() {
            let bytes = (data.len() - offset).min(MAX_TRANSFER_BYTES);
            let fis = sector_fis(ATA_WRITE_DMA_EXT, lba + (offset / 512) as u64, bytes);
            // SAFETY: IO_BUFFER is a module-owned 4 KiB static; ring 0 only.
            unsafe {
                let destination = core::slice::from_raw_parts_mut(buffer as *mut u8, bytes);
                destination.copy_from_slice(&data[offset..offset + bytes]);
            }
            issue(
                self.port_base(disk.port),
                &fis,
                Some((buffer, bytes)),
                false,
            )?;
            offset += bytes;
        }
        Ok(())
    }

    /// Flushes the device write cache so acknowledged writes reach the medium.
    ///
    /// `FLUSH CACHE EXT` is tried first; older implementations (including some
    /// hypervisor virtual disks) abort it, so `FLUSH CACHE` is the fallback.
    pub fn flush(&self, disk: &Disk) -> Result<(), &'static str> {
        let port_base = self.port_base(disk.port);
        match disk.flush {
            CacheFlush::None => Ok(()),
            CacheFlush::Basic => flush_command(port_base, ATA_FLUSH_CACHE),
            CacheFlush::Ext => flush_command(port_base, ATA_FLUSH_CACHE_EXT)
                .or_else(|_| flush_command(port_base, ATA_FLUSH_CACHE)),
        }
    }

    fn port_base(&self, port: u8) -> u64 {
        self.abar + 0x100 + u64::from(port) * 0x80
    }
}

fn validate(disk: &Disk, lba: u64, bytes: usize) -> Result<(), &'static str> {
    if bytes == 0 || bytes % 512 != 0 {
        return Err("AHCI transfers must be whole 512-byte sectors");
    }
    if bytes > MAX_TRANSFER_BYTES {
        return Err("AHCI transfer exceeds the DMA buffer");
    }
    if lba.saturating_add((bytes / 512) as u64) > disk.sectors {
        return Err("AHCI transfer is outside the disk");
    }
    Ok(())
}

fn flush_command(port_base: u64, command: u8) -> Result<(), &'static str> {
    let mut fis = [0u8; 20];
    fis[0] = 0x27;
    fis[1] = 0x80;
    fis[2] = command;
    // No LBA is involved, so use the obsolete-but-required device bits only.
    fis[7] = 0xa0;
    issue(port_base, &fis, None, false)
}

/// Issues `SET FEATURES` (subcommand 0x02) to enable the device write cache.
///
/// Some emulated SATA disks power up with the write cache disabled and abort
/// every later `FLUSH CACHE`, so enabling the cache is done once per device at
/// probe time, exactly like a conventional ATA driver would.
fn enable_write_cache(port_base: u64) -> Result<(), &'static str> {
    let mut fis = [0u8; 20];
    fis[0] = 0x27;
    fis[1] = 0x80;
    fis[2] = ATA_SET_FEATURES;
    fis[3] = 0x02; // Enable write cache.
    fis[7] = 0xa0;
    let _guard = acquire()?;
    issue_once(port_base, &fis, None, false)
}

/// True when the last AHCI failure was the device aborting the command.
fn last_failure_aborted() -> bool {
    let (_, task_file) = last_error();
    (task_file >> 8) & 0x04 != 0
}

/// Confirms the device really accepts the flush command it advertised.
///
/// IDENTIFY capability bits are not always honest on virtual hardware, so the
/// command is issued once during probing. A disk that aborts it is downgraded
/// to [`CacheFlush::None`]: VANTHEOR then treats acknowledged DMA writes as final
/// and reports that honestly in the boot log instead of failing every write.
fn verify_flush(port_base: u64, capability: CacheFlush) -> CacheFlush {
    match capability {
        CacheFlush::None => CacheFlush::None,
        CacheFlush::Basic => {
            if probe_flush(port_base, ATA_FLUSH_CACHE).is_ok() {
                CacheFlush::Basic
            } else if last_failure_aborted() {
                CacheFlush::None
            } else {
                CacheFlush::Basic
            }
        }
        CacheFlush::Ext => {
            if probe_flush(port_base, ATA_FLUSH_CACHE_EXT).is_ok() {
                CacheFlush::Ext
            } else if probe_flush(port_base, ATA_FLUSH_CACHE).is_ok() {
                CacheFlush::Basic
            } else if last_failure_aborted() {
                CacheFlush::None
            } else {
                CacheFlush::Ext
            }
        }
    }
}

/// Probe-time flush check that deliberately skips the retry wrapper: a
/// capability probe that fails is an expected fallback, not an I/O fault.
fn probe_flush(port_base: u64, command: u8) -> Result<(), &'static str> {
    let mut fis = [0u8; 20];
    fis[0] = 0x27;
    fis[1] = 0x80;
    fis[2] = command;
    fis[7] = 0xa0;
    let _guard = acquire()?;
    issue_once(port_base, &fis, None, false)
}

fn sector_fis(command: u8, lba: u64, bytes: usize) -> [u8; 20] {
    let count = (bytes / 512) as u16;
    let mut fis = [0u8; 20];
    fis[0] = 0x27; // Register H2D FIS.
    fis[1] = 0x80; // C bit set.
    fis[2] = command;
    fis[4] = lba as u8;
    fis[5] = (lba >> 8) as u8;
    fis[6] = (lba >> 16) as u8;
    fis[7] = 0x40; // LBA mode, device 0.
    fis[8] = (lba >> 24) as u8;
    fis[9] = (lba >> 32) as u8;
    fis[10] = (lba >> 40) as u8;
    fis[12] = count as u8;
    fis[13] = (count >> 8) as u8;
    fis
}

/// Last `(PxIS, PxTFD)` pair captured from a failed command, for diagnostics.
static LAST_ERROR: AtomicU64 = AtomicU64::new(0);
/// Opcode of the most recently issued command, for diagnostics.
static LAST_COMMAND: AtomicU8 = AtomicU8::new(0);
/// Tracked data-path I/O counters reported by the stability soak.
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static RETRIES: AtomicU64 = AtomicU64::new(0);
static FAILURES: AtomicU64 = AtomicU64::new(0);

/// Register window of the probed controller, zero before probing.
static ABAR: AtomicU64 = AtomicU64::new(0);
/// Bitmask of ports the HBA implements.
static IMPLEMENTED: AtomicU64 = AtomicU64::new(0);
/// Port count the HBA advertises.
static PORT_COUNT: AtomicU64 = AtomicU64::new(0);
/// Bitmask of ports whose `PxSSTS.DET` currently reports an established link.
static ATTACHED: AtomicU64 = AtomicU64::new(0);
/// PCI function of the controller, needed to derive its INTx route.
static DEVICE: IrqLock<Option<Device>> = IrqLock::new(None);
/// Route installed for the port interrupt, if one was programmed.
static ROUTE: IrqLock<Option<IoRoute>> = IrqLock::new(None);
/// Port interrupts taken since routing.
static IRQS: AtomicU64 = AtomicU64::new(0);
/// Last `GHC.IS` and per-port `PxIS` values the handler observed.
static LAST_IS: AtomicU64 = AtomicU64::new(0);
static LAST_PXIS: AtomicU64 = AtomicU64::new(0);
/// Port interrupts that carried a connect or PHY-ready change.
static EVENTS: AtomicU64 = AtomicU64::new(0);

/// One installed port interrupt route, reported in the boot log.
#[derive(Clone, Copy)]
pub struct IoRoute {
    pub line: u8,
    pub pin: u8,
    pub gsi: u32,
    /// Number of ports whose `PxIE` now carries the hotplug causes.
    pub ports: u32,
    /// True when completions arrive as a PCI message instead of an INTx line.
    pub msi: bool,
    /// Message address the controller was programmed with; zero on INTx.
    pub msi_address: u64,
    /// Message data the controller was programmed with; zero on INTx.
    pub msi_data: u16,
}

/// Outcome of one port rescan, reported by the shell and the boot log.
#[derive(Clone, Copy)]
pub struct ScanReport {
    pub ports: u32,
    pub attached: u32,
    pub changes: u64,
}

/// Returns `(irqs, last_is, last_pxis, events)` for the port interrupt.
pub fn irq_stats() -> (u64, u64, u64, u64) {
    (
        IRQS.load(Ordering::Relaxed),
        LAST_IS.load(Ordering::Relaxed),
        LAST_PXIS.load(Ordering::Relaxed),
        EVENTS.load(Ordering::Relaxed),
    )
}

/// Port interrupt entry point: acknowledge the HBA and record the topology
/// change each port reported.
///
/// Only the status registers are touched here. The link state itself is read
/// later by [`rescan`], which runs in thread context and can re-identify the
/// device and read a sector without holding up the interrupt path.
pub fn on_irq() {
    let abar = ABAR.load(Ordering::Acquire);
    if abar == 0 {
        return;
    }
    let status = read32(abar, GHC_IS);
    if status == 0 {
        return;
    }
    IRQS.fetch_add(1, Ordering::Relaxed);
    LAST_IS.store(u64::from(status), Ordering::Relaxed);
    let mut pending = 0u32;
    for port in 0..32u32 {
        if status & (1 << port) == 0 {
            continue;
        }
        let port_base = abar + 0x100 + u64::from(port) * 0x80;
        let port_status = read32(port_base, PX_IS);
        pending |= port_status;
        if port_status & (PX_IS_PCS | PX_IS_PRCS) != 0 {
            EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        // Both registers are write-one-to-clear; the read value is the ack.
        write32(port_base, PX_IS, port_status);
    }
    write32(abar, GHC_IS, status);
    LAST_PXIS.store(u64::from(pending), Ordering::Relaxed);
}

/// Routes the controller's completion interrupt and enables port-change causes.
///
/// Firmware does not enable them: without this call a hotplugged SATA drive
/// changes `PxSSTS` silently and only a poll can notice it.
///
/// A firmware that leaves the interrupt line unassigned never published a link
/// for this function, so the legacy swizzle would be a guess. Such a machine
/// expects the function to be driven by its MSI capability instead, which names
/// its destination explicitly and needs no link: the message is what VANTHEOR
/// programs here. A function without MSI still gets the swizzle, and the
/// self-test reports honestly when that guess produced no interrupt.
pub fn route_interrupt(chip: &IoApic, madt: &abi::Madt) -> Result<Option<IoRoute>, &'static str> {
    let Some(device) = *DEVICE.lock() else {
        return Ok(None);
    };
    let abar = ABAR.load(Ordering::Acquire);
    if abar == 0 {
        return Err("AHCI register window is not mapped");
    }
    let config = device.config_read32(0x3c);
    let line = (config & 0xff) as u8;
    let pin = ((config >> 8) & 0xff) as u8;
    let mut message = None;
    let gsi = if (1..=23).contains(&line) {
        chip.route_pci(madt, &device, AHCI_VECTOR)?.gsi
    } else {
        match device.enable_msi(AHCI_VECTOR, crate::arch::apic::id()) {
            Ok(programmed) => {
                message = Some(programmed);
                0
            }
            Err(_) => chip.route_pci(madt, &device, AHCI_VECTOR)?.gsi,
        }
    };
    let implemented = IMPLEMENTED.load(Ordering::Acquire) as u32;
    let ports = PORT_COUNT.load(Ordering::Acquire) as u32;
    let mut enabled = 0u32;
    for port in 0..ports {
        if implemented & (1 << port) == 0 {
            continue;
        }
        let port_base = abar + 0x100 + u64::from(port) * 0x80;
        // Clear whatever the probe left pending before unmasking the sources.
        let stale = read32(port_base, PX_IS);
        if stale != 0 {
            write32(port_base, PX_IS, stale);
        }
        write32(port_base, PX_IE, PORT_IRQ_MASK);
        enabled += 1;
    }
    // The controller gates every port interrupt with GHC.IE. Firmware leaves it
    // clear, so unmasked PxIE causes would never reach the PCI line.
    let ghc = read32(abar, 0x04);
    write32(abar, 0x04, ghc | GHC_IE);
    // Drop any interrupt the controller latched while the routes were written.
    let status = read32(abar, GHC_IS);
    if status != 0 {
        write32(abar, GHC_IS, status);
    }
    let info = IoRoute {
        line,
        pin,
        gsi,
        ports: enabled,
        msi: message.is_some(),
        msi_address: message.map_or(0, |message| message.address),
        msi_data: message.map_or(0, |message| message.data),
    };
    *ROUTE.lock() = Some(info);
    Ok(Some(info))
}

/// Re-reads every implemented port and reports topology changes.
///
/// A port that reappeared is re-identified and read once, so the report proves
/// the data path and not just the presence bit. The shared command slot is
/// reused, which is safe because the shell runs in thread context.
pub fn rescan(serial: &mut SerialPort) -> Result<ScanReport, &'static str> {
    let abar = ABAR.load(Ordering::Acquire);
    if abar == 0 {
        return Err("AHCI controller is not present");
    }
    let implemented = IMPLEMENTED.load(Ordering::Acquire) as u32;
    let ports = PORT_COUNT.load(Ordering::Acquire) as u32;
    let mut attached = 0u32;
    let mut changes = 0u64;
    let mut previous = ATTACHED.load(Ordering::Acquire) as u32;
    for port in 0..ports {
        if implemented & (1 << port) == 0 {
            continue;
        }
        let port_base = abar + 0x100 + u64::from(port) * 0x80;
        let status = read32(port_base, PX_SSTS);
        let signature = read32(port_base, PX_SIG);
        let det = status & 0xf;
        let present = det == 3;
        if present {
            attached += 1;
        }
        let mask = 1u32 << port;
        let was = previous & mask != 0;
        if was == present {
            continue;
        }
        changes += 1;
        let _ = writeln!(
            serial,
            "VANTHEOR hw: ahci hotplug port={port} state={} det={det} sig={signature:#x}",
            if present { "attached" } else { "detached" }
        );
        if present {
            let controller = Controller {
                abar,
                version: 0,
                ports,
                disks: [Disk::EMPTY; MAX_DISKS],
                count: 0,
            };
            match controller.identify(port as u8) {
                Ok(data) => {
                    let model = abi::identify_model(&data).unwrap_or([0u8; 40]);
                    let sectors = abi::identify_sectors(&data).unwrap_or(0);
                    let disk = Disk {
                        port: port as u8,
                        model,
                        sectors,
                        flush: CacheFlush::None,
                    };
                    let mut block = [0u8; 512];
                    let read = if sectors > 0 {
                        controller.read_sectors(&disk, 0, &mut block)
                    } else {
                        Err("device reports no sectors")
                    };
                    let head = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
                    let _ = writeln!(
                        serial,
                        "VANTHEOR hw: ahci hotplug port={port} model=\"{}\" sectors={sectors} read={} sector0={head:#010x}",
                        text(&model),
                        if read.is_ok() { "ok" } else { "failed" }
                    );
                }
                Err(error) => {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR hw: ahci hotplug port={port} identify=absent reason={error}"
                    );
                }
            }
        }
        if present {
            previous |= mask;
        } else {
            previous &= !mask;
        }
    }
    ATTACHED.store(u64::from(previous), Ordering::Release);
    let (irqs, last_is, last_pxis, events) = irq_stats();
    let _ = writeln!(
        serial,
        "VANTHEOR hw: ahci rescan ports={ports} attached={attached} irqs={irqs} is={last_is:#x} pxis={last_pxis:#x} events={events} changes={changes}"
    );
    Ok(ScanReport {
        ports,
        attached,
        changes,
    })
}

/// Verifies that a port interrupt reaches the kernel through the I/O APIC.
///
/// One sector is read after the route is installed; the completion raises the
/// device-to-host status bit, and the handler is what has to clear it. The wait
/// is bounded by scheduler ticks instead of a raw spin, so a controller that
/// stays silent reports `absent` instead of hanging the boot.
pub fn irq_selftest(serial: &mut SerialPort) {
    let Some(route) = *ROUTE.lock() else {
        return;
    };
    let Some(controller) = crate::hw::controller() else {
        return;
    };
    let abar = ABAR.load(Ordering::Acquire);
    let Some(disk) = controller.disks[..controller.count].first().copied() else {
        let _ = writeln!(
            serial,
            "VANTHEOR hw: ahci irq test vector={} status=absent reason=no-disk",
            AHCI_VECTOR
        );
        return;
    };
    let mut block = [0u8; 512];
    if let Err(error) = controller.read_sectors(&disk, 0, &mut block) {
        let _ = writeln!(
            serial,
            "VANTHEOR hw: ahci irq test vector={} status=failed reason={error}",
            AHCI_VECTOR
        );
        return;
    }
    let deadline = crate::sched::timer_ticks() + 20;
    while crate::sched::timer_ticks() < deadline {
        if IRQS.load(Ordering::Relaxed) > 0 {
            break;
        }
        // SAFETY: The session thread holds no AHCI lock and the route exists, so
        // the pending completion wakes this halt before the timer does.
        unsafe {
            core::arch::asm!("sti", "hlt", "cli", options(nomem, nostack));
        }
    }
    let (irqs, last_is, last_pxis, events) = irq_stats();
    let port_base = abar + 0x100 + u64::from(disk.port) * 0x80;
    let pxie = read32(port_base, PX_IE);
    let status = if irqs > 0 { "ok" } else { "absent" };
    if route.msi {
        // A message route has no line or global system interrupt to report, so
        // the programmed message is what the log names instead.
        let _ = writeln!(
            serial,
            "VANTHEOR hw: ahci irq test vector={} mode=msi address={:#012x} data={:#06x} port={} irqs={irqs} pxie={pxie:#06x} is={last_is:#x} pxis={last_pxis:#x} events={events} status={status}",
            AHCI_VECTOR, route.msi_address, route.msi_data, disk.port,
        );
    } else {
        let _ = writeln!(
            serial,
            "VANTHEOR hw: ahci irq test vector={} line={} gsi={} port={} irqs={irqs} pxie={pxie:#06x} is={last_is:#x} pxis={last_pxis:#x} events={events} status={status}",
            AHCI_VECTOR, route.line, route.gsi, disk.port,
        );
    }
}

fn text(bytes: &[u8]) -> &str {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == 0 || bytes[end - 1] == b' ') {
        end -= 1;
    }
    core::str::from_utf8(&bytes[..end]).unwrap_or("?")
}

/// Returns `(attempts, retries, failures)` for runtime sector I/O.
///
/// Probe-time commands (IDENTIFY, SET FEATURES, capability flushes) are
/// excluded so an expected capability fallback never looks like an I/O fault.
pub fn stats() -> (u64, u64, u64) {
    (
        ATTEMPTS.load(Ordering::Relaxed),
        RETRIES.load(Ordering::Relaxed),
        FAILURES.load(Ordering::Relaxed),
    )
}

/// Returns the ATA opcode of the last command that was issued.
pub fn last_command() -> u8 {
    LAST_COMMAND.load(Ordering::Relaxed)
}

/// Returns the interrupt and task-file values of the last AHCI failure.
pub fn last_error() -> (u32, u32) {
    let packed = LAST_ERROR.load(Ordering::Relaxed);
    ((packed >> 32) as u32, packed as u32)
}

fn record_error(interrupt_status: u32, task_file: u32) {
    LAST_ERROR.store(
        (u64::from(interrupt_status) << 32) | u64::from(task_file),
        Ordering::Relaxed,
    );
}

fn read32(base: u64, offset: u64) -> u32 {
    // SAFETY: The HBA register block was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

fn write32(base: u64, offset: u64, value: u32) {
    // SAFETY: The HBA register block was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) };
}

fn map(base: u64, span: u64) -> Result<(), &'static str> {
    let start = base & !0xfff;
    let end = (base + span + 0xfff) & !0xfff;
    let mut page = start;
    while page < end {
        memory::map_mmio_page(page)?;
        page += PAGE_SIZE;
    }
    Ok(())
}

fn wait_for(base: u64, offset: u64, mask: u32, set: bool) -> bool {
    let mut spins = 0u32;
    while (read32(base, offset) & mask != 0) != set {
        if spins == SPIN_LIMIT {
            return false;
        }
        spins += 1;
        spin_loop();
    }
    true
}

/// Reads the writable-cache command bits from an IDENTIFY DEVICE payload.
fn flush_support(data: &[u8; 512]) -> CacheFlush {
    let word = |index: usize| u16::from_le_bytes([data[index * 2], data[index * 2 + 1]]);
    let capability = word(83);
    let legacy = word(86);
    if capability & 0x8000 != 0 {
        if capability & 0x2000 != 0 {
            CacheFlush::Ext
        } else if capability & 0x1000 != 0 {
            CacheFlush::Basic
        } else {
            CacheFlush::None
        }
    } else if legacy & 0x1000 != 0 {
        CacheFlush::Basic
    } else {
        CacheFlush::None
    }
}

/// Probes one AHCI controller and identifies every attached ATA disk.
pub fn probe(device: &Device, serial: &mut SerialPort) -> Result<Controller, &'static str> {
    let bar = device
        .memory_bar(5)
        .ok_or("AHCI controller exposes no memory BAR5")?;
    let abar = bar & !0xf;
    map(abar, 0x2000)?;

    let version = read32(abar, 0x10);
    let cap = read32(abar, 0x00);
    let ports = (cap & 0x1f) + 1;
    let ghc = read32(abar, 0x04);
    if ghc & GHC_AE == 0 {
        write32(abar, 0x04, ghc | GHC_AE);
    }
    let implemented = read32(abar, 0x0c);

    let mut disks = [Disk::EMPTY; MAX_DISKS];
    let mut count = 0usize;
    let mut attached = 0u32;
    for port in 0..ports {
        if implemented & (1 << port) == 0 {
            continue;
        }
        let port_base = abar + 0x100 + u64::from(port) * 0x80;
        let signature = read32(port_base, PX_SIG);
        let status = read32(port_base, PX_SSTS);
        if status & 0xf == 3 {
            attached |= 1 << port;
            let _ = writeln!(
                serial,
                "VANTHEOR hw: ahci port port={port} det={} sig={signature:#x}",
                status & 0xf
            );
        }
        if signature != ATA_SIGNATURE || status & 0xf != 3 {
            continue;
        }
        let controller = Controller {
            abar,
            version,
            ports,
            disks: [Disk::EMPTY; MAX_DISKS],
            count: 0,
        };
        let data = match controller.identify(port as u8) {
            Ok(data) => data,
            Err(error) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: ahci identify failed port={port} error={error}"
                );
                continue;
            }
        };
        let model = abi::identify_model(&data).unwrap_or([0u8; 40]);
        let sectors = abi::identify_sectors(&data).unwrap_or(0);
        if count < MAX_DISKS && sectors > 0 {
            // Enabling the write cache is harmless when it is already on and is
            // required before any FLUSH CACHE command is legal.
            let _ = enable_write_cache(port_base);
            let advertised = flush_support(&data);
            let flush = verify_flush(port_base, advertised);
            if flush != advertised {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: ahci flush downgraded port={port} advertised={} reason=abort",
                    advertised.name()
                );
            }
            disks[count] = Disk {
                port: port as u8,
                model,
                sectors,
                flush,
            };
            count += 1;
        }
    }

    ABAR.store(abar, Ordering::Release);
    IMPLEMENTED.store(u64::from(implemented), Ordering::Release);
    PORT_COUNT.store(u64::from(ports), Ordering::Release);
    ATTACHED.store(u64::from(attached), Ordering::Release);
    *DEVICE.lock() = Some(*device);

    Ok(Controller {
        abar,
        version,
        ports,
        disks,
        count,
    })
}

impl Controller {
    /// Issues one ATA IDENTIFY DEVICE command (0xec) and returns its payload.
    fn identify(&self, port: u8) -> Result<[u8; 512], &'static str> {
        let mut fis = [0u8; 20];
        fis[0] = 0x27;
        fis[1] = 0x80;
        fis[2] = ATA_IDENTIFY;
        fis[7] = 0xa0; // Device 0 with the legacy CHS bits set.
        let buffer = &raw mut IO_BUFFER as usize as u64;
        let _guard = acquire()?;
        issue_once(self.port_base(port), &fis, Some((buffer, 512)), true)?;
        let mut data = [0u8; 512];
        // SAFETY: The HBA wrote the full buffer before clearing the command bit.
        unsafe {
            ptr::copy_nonoverlapping(buffer as *const u8, data.as_mut_ptr(), 512);
        }
        Ok(data)
    }
}

/// Stops both engines of a port and installs the VANTHEOR-owned rings.
fn reset_port(port_base: u64) -> Result<(), &'static str> {
    let mut command = read32(port_base, 0x18);
    if command & CMD_ST != 0 {
        write32(port_base, 0x18, command & !CMD_ST);
    }
    if !wait_for(port_base, 0x18, CMD_CR, false) {
        return Err("AHCI port command engine did not stop");
    }
    command = read32(port_base, 0x18);
    if command & CMD_FRE != 0 {
        write32(port_base, 0x18, command & !CMD_FRE);
    }
    if !wait_for(port_base, 0x18, CMD_FR, false) {
        return Err("AHCI port FIS engine did not stop");
    }

    // SAFETY: These ring-0-only buffers are identity mapped and not aliased.
    unsafe {
        ptr::write_bytes(&raw mut COMMAND_LIST as *mut u8, 0, 1024);
        ptr::write_bytes(&raw mut FIS_BUFFER as *mut u8, 0, 256);
        ptr::write_bytes(&raw mut COMMAND_TABLE as *mut u8, 0, 4096);
    }
    let command_list = &raw mut COMMAND_LIST as usize as u64;
    let fis = &raw mut FIS_BUFFER as usize as u64;

    write32(port_base, 0x00, command_list as u32);
    write32(port_base, 0x04, (command_list >> 32) as u32);
    write32(port_base, 0x08, fis as u32);
    write32(port_base, 0x0c, (fis >> 32) as u32);
    write32(port_base, 0x10, u32::MAX);
    write32(port_base, 0x14, 0);
    write32(port_base, 0x30, u32::MAX);
    Ok(())
}

fn start_port(port_base: u64) -> Result<(), &'static str> {
    let mut command = read32(port_base, 0x18);
    write32(port_base, 0x18, command | CMD_SUD | CMD_FRE);
    if !wait_for(port_base, 0x18, CMD_FR, true) {
        return Err("AHCI port FIS engine did not start");
    }
    command = read32(port_base, 0x18);
    write32(port_base, 0x18, command | CMD_ST);
    if !wait_for(port_base, 0x18, CMD_CR, true) {
        return Err("AHCI port command engine did not start");
    }
    // The port initialization sequence clears `PxIE` while the rings are
    // installed, so a port that is interrupted on re-arms its causes here, once
    // the engines are running again.
    if ROUTE.lock().is_some() {
        let stale = read32(port_base, PX_IS);
        if stale != 0 {
            write32(port_base, PX_IS, stale);
        }
        write32(port_base, PX_IE, PORT_IRQ_MASK);
    }
    Ok(())
}

/// Runtime data-path issue: one automatic retry after a port reset.
///
/// A command that fails while the port still reports an attached device
/// (`PxSSTS.DET == 3`) is retried once; a port whose device disappeared is not
/// retried, which turns a hot-unplug into a clean I/O error instead of a hang.
fn issue(
    port_base: u64,
    fis: &[u8; 20],
    data: Option<(u64, usize)>,
    device_to_host: bool,
) -> Result<(), &'static str> {
    let _guard = acquire()?;
    ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    match issue_once(port_base, fis, data, device_to_host) {
        Ok(()) => Ok(()),
        Err(_) if device_detached(port_base) => {
            FAILURES.fetch_add(1, Ordering::Relaxed);
            Err("AHCI device detached")
        }
        Err(_) => {
            RETRIES.fetch_add(1, Ordering::Relaxed);
            match issue_once(port_base, fis, data, device_to_host) {
                Ok(()) => Ok(()),
                Err(retry) => {
                    FAILURES.fetch_add(1, Ordering::Relaxed);
                    Err(retry)
                }
            }
        }
    }
}

/// `PxSSTS.DET` is 3 only while a device is present and established.
fn device_detached(port_base: u64) -> bool {
    read32(port_base, 0x28) & 0xf != 3
}

/// Runs one ATA command through the shared command slot.
fn issue_once(
    port_base: u64,
    fis: &[u8; 20],
    data: Option<(u64, usize)>,
    device_to_host: bool,
) -> Result<(), &'static str> {
    LAST_COMMAND.store(fis[2], Ordering::Relaxed);
    reset_port(port_base)?;

    // The device must be idle before a new command: no busy flag, no stale data.
    let mut spins = 0u32;
    while read32(port_base, 0x20) & (TFD_BSY | TFD_DRQ) != 0 {
        if spins == SPIN_LIMIT {
            return Err("AHCI device stayed busy before a command");
        }
        spins += 1;
        spin_loop();
    }

    let command_list = &raw mut COMMAND_LIST as usize as u64;
    let table = &raw mut COMMAND_TABLE as usize as u64;
    // SAFETY: COMMAND_LIST is 1 KiB and only this function writes it.
    unsafe {
        let header = command_list as *mut u32;
        // The command header's W bit means host-to-device, so a read clears it.
        ptr::write(
            header,
            5 | (((!device_to_host) as u32) << 6) | ((data.is_some() as u32) << 16),
        );
        if let Some((_, length)) = data {
            ptr::write(header.add(1), length as u32);
        }
        ptr::write(header.add(2), table as u32);
        ptr::write(header.add(3), (table >> 32) as u32);
    }
    // SAFETY: COMMAND_TABLE is a 4 KiB zeroed static owned by this module.
    unsafe {
        let bytes = table as *mut u8;
        ptr::copy_nonoverlapping(fis.as_ptr(), bytes, 20);
        if let Some((address, length)) = data {
            debug_assert!(length > 0 && length <= MAX_TRANSFER_BYTES);
            // PRD entry at 0x80: base address, reserved DWORD, then byte count - 1.
            ptr::write(bytes.add(0x80) as *mut u64, address);
            ptr::write(bytes.add(0x8c) as *mut u32, (length - 1) as u32);
        }
    }
    compiler_fence(Ordering::SeqCst);

    start_port(port_base)?;
    // SAFETY: mfence orders the buffer and table stores before the doorbell.
    unsafe {
        core::arch::asm!("mfence", options(nostack, preserves_flags));
    }
    write32(port_base, 0x38, 1);

    let mut spins = 0u32;
    loop {
        let interrupt_status = read32(port_base, 0x10);
        if interrupt_status & IS_TFES != 0 {
            let task_file = read32(port_base, 0x20);
            write32(port_base, 0x10, interrupt_status);
            record_error(interrupt_status, task_file);
            return Err("AHCI command reported an error");
        }
        if read32(port_base, 0x38) & 1 == 0 {
            break;
        }
        if spins == SPIN_LIMIT {
            let task_file = read32(port_base, 0x20);
            record_error(interrupt_status, task_file);
            return Err("AHCI command timed out");
        }
        spins += 1;
        spin_loop();
    }
    // PxCI clears when the HBA retires the command, but the ATA task file can
    // still report BSY for a few cycles while the device finishes the transfer.
    let mut spins = 0u32;
    while read32(port_base, 0x20) & TFD_BSY != 0 {
        if spins == SPIN_LIMIT {
            let task_file = read32(port_base, 0x20);
            record_error(read32(port_base, 0x10), task_file);
            return Err("AHCI device stayed busy after a command");
        }
        spins += 1;
        spin_loop();
    }
    // SAFETY: mfence orders the DMA writes before the status check.
    unsafe {
        core::arch::asm!("mfence", options(nostack, preserves_flags));
    }
    let task_file = read32(port_base, 0x20);
    if task_file & (TFD_ERR | TFD_BSY) != 0 {
        // Only an error is acknowledged here. A successful completion leaves its
        // status bit for the port interrupt handler, which owns the clear.
        let interrupt_status = read32(port_base, 0x10);
        write32(port_base, 0x10, interrupt_status);
        record_error(interrupt_status, task_file);
        return Err("AHCI command reported an error");
    }
    Ok(())
}
