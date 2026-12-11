//! NVMe controller bring-up plus namespace read/write/flush over owned DMA.
//!
//! Bring-up maps BAR0, disables the controller, installs the VANTHEOR-owned
//! admin queue pair, enables the controller with the NVM command set and 4 KiB
//! pages, then runs IDENTIFY (controller, active namespace list, every
//! namespace), SET FEATURES (number of queues) and CREATE I/O COMPLETION /
//! SUBMISSION QUEUE, so data commands have their own queue pair instead of
//! sharing the admin one.
//!
//! Every command is synchronous: the entry is written into the submission
//! queue, the tail doorbell is rung, and the completion queue is polled with
//! its phase tag before the status field and command id are checked. Data
//! transfers go through one 4 KiB PRP1 page, so a request larger than that is
//! split into whole-logical-block chunks.
//!
//! Boundaries, stated instead of implied: one I/O queue pair, polling instead
//! of interrupts, no namespace management, no metadata, no scatter/gather list
//! and no 64 KiB+ payloads. Namespaces whose logical block size is not a power
//! of two between 512 and 4096 bytes are reported and skipped.

use core::{
    fmt::Write,
    hint::spin_loop,
    ptr,
    sync::atomic::{AtomicBool, AtomicU16, Ordering, compiler_fence},
};

use vantheor_boot_protocol::PAGE_SIZE;
use vantheor_serial::SerialPort;

use super::pci::Device;
use crate::memory;

/// Submission and completion entry counts for both queue pairs.
pub const QUEUE_DEPTH: u16 = 16;
/// Largest payload one command carries; PRP1 names exactly one 4 KiB page.
pub const MAX_TRANSFER_BYTES: usize = 4096;
/// Namespaces the driver keeps resident.
pub const MAX_NAMESPACES: usize = 8;
/// First byte of the doorbell window inside BAR0.
const DOORBELL_BASE: u64 = 0x1000;
/// Register window mapped for the controller; doorbells end far before this.
const REGISTER_WINDOW: u64 = 0x4000;

const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0c;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1c;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;

/// `CC.EN`: enable the controller.
const CC_EN: u32 = 1;
/// `CSTS.RDY`: the controller finished its reset or enable sequence.
const CSTS_RDY: u32 = 1;
/// `CSTS.CFS`: the controller found a fatal configuration error.
const CSTS_CFS: u32 = 1 << 1;

const ADMIN_IDENTIFY: u8 = 0x06;
const ADMIN_SET_FEATURES: u8 = 0x09;
const ADMIN_CREATE_SQ: u8 = 0x01;
const ADMIN_CREATE_CQ: u8 = 0x05;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;
const IO_FLUSH: u8 = 0x00;

/// IDENTIFY CNS: the namespace data structure of `nsid`.
const CNS_NAMESPACE: u32 = 0x00;
/// IDENTIFY CNS: the controller data structure.
const CNS_CONTROLLER: u32 = 0x01;
/// IDENTIFY CNS: the list of active namespace ids.
const CNS_ACTIVE_NAMESPACES: u32 = 0x02;
/// SET FEATURES FID: number of queues.
const FID_QUEUE_COUNT: u32 = 0x07;

const SPIN_LIMIT: u32 = 50_000_000;

#[repr(C, align(4096))]
struct Page([u8; PAGE_SIZE as usize]);

// Queue pairs and DMA buffers are single pages so PRP1 never needs a list.
static mut ADMIN_SQ: Page = Page([0; PAGE_SIZE as usize]);
static mut ADMIN_CQ: Page = Page([0; PAGE_SIZE as usize]);
static mut IO_SQ: Page = Page([0; PAGE_SIZE as usize]);
static mut IO_CQ: Page = Page([0; PAGE_SIZE as usize]);
static mut IDENTIFY: Page = Page([0; PAGE_SIZE as usize]);
static mut DATA: Page = Page([0; PAGE_SIZE as usize]);

static ADMIN_TAIL: AtomicU16 = AtomicU16::new(0);
static ADMIN_HEAD: AtomicU16 = AtomicU16::new(0);
static ADMIN_PHASE: AtomicU16 = AtomicU16::new(1);
static IO_TAIL: AtomicU16 = AtomicU16::new(0);
static IO_HEAD: AtomicU16 = AtomicU16::new(0);
static IO_PHASE: AtomicU16 = AtomicU16::new(1);
/// Next command identifier handed to either queue.
static CID: AtomicU16 = AtomicU16::new(0);
/// Guards the shared rings against re-entrant callers.
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

fn acquire() -> Result<BusyGuard, &'static str> {
    if BUSY.swap(true, Ordering::Acquire) {
        return Err("NVMe controller already has a command in flight");
    }
    Ok(BusyGuard)
}

/// One addressable namespace of the controller.
#[derive(Clone, Copy)]
pub struct Namespace {
    pub nsid: u32,
    /// Capacity in 512-byte sectors, the unit the on-disk format uses.
    pub sectors: u64,
    /// Logical block size the controller reports.
    pub lba_bytes: u32,
}

impl Namespace {
    const EMPTY: Namespace = Namespace {
        nsid: 0,
        sectors: 0,
        lba_bytes: 512,
    };
}

#[derive(Clone, Copy)]
pub struct Controller {
    pub bar: u64,
    pub namespaces: [Namespace; MAX_NAMESPACES],
    pub count: usize,
}

impl Controller {
    /// Reads whole 512-byte sectors from `namespace` into `out`.
    pub fn read(
        &self,
        namespace: &Namespace,
        lba: u64,
        out: &mut [u8],
    ) -> Result<(), &'static str> {
        validate(namespace, lba, out.len())?;
        if namespace.lba_bytes == 512 {
            let mut done = 0usize;
            while done < out.len() {
                let bytes = (out.len() - done).min(MAX_TRANSFER_BYTES);
                self.read_blocks(
                    namespace,
                    lba + (done / 512) as u64,
                    &mut out[done..done + bytes],
                )?;
                done += bytes;
            }
            return Ok(());
        }
        // A namespace with a larger logical block needs the covering block read
        // whole, then the wanted window copied out of it.
        let block = namespace.lba_bytes as usize;
        let mut window = [0u8; MAX_TRANSFER_BYTES];
        let mut done = 0usize;
        while done < out.len() {
            let offset = lba * 512 + done as u64;
            let base = offset / namespace.lba_bytes as u64;
            let inside = (offset % namespace.lba_bytes as u64) as usize;
            let take = (block - inside).min(out.len() - done);
            self.read_blocks(namespace, base, &mut window[..block])?;
            out[done..done + take].copy_from_slice(&window[inside..inside + take]);
            done += take;
        }
        Ok(())
    }

    /// Writes whole 512-byte sectors from `data` to `namespace`.
    pub fn write(&self, namespace: &Namespace, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        validate(namespace, lba, data.len())?;
        if namespace.lba_bytes == 512 {
            let mut done = 0usize;
            while done < data.len() {
                let bytes = (data.len() - done).min(MAX_TRANSFER_BYTES);
                self.write_blocks(
                    namespace,
                    lba + (done / 512) as u64,
                    &data[done..done + bytes],
                )?;
                done += bytes;
            }
            return Ok(());
        }
        let block = namespace.lba_bytes as usize;
        let mut window = [0u8; MAX_TRANSFER_BYTES];
        let mut done = 0usize;
        while done < data.len() {
            let offset = lba * 512 + done as u64;
            let base = offset / namespace.lba_bytes as u64;
            let inside = (offset % namespace.lba_bytes as u64) as usize;
            let take = (block - inside).min(data.len() - done);
            if inside != 0 || take != block {
                // Partial block: keep the bytes this write does not cover.
                self.read_blocks(namespace, base, &mut window[..block])?;
            }
            window[inside..inside + take].copy_from_slice(&data[done..done + take]);
            self.write_blocks(namespace, base, &window[..block])?;
            done += take;
        }
        Ok(())
    }

    /// Flushes the namespace write cache so acknowledged writes reach the medium.
    pub fn flush(&self, namespace: &Namespace) -> Result<(), &'static str> {
        let nsid = namespace.nsid;
        let (status, _) = self.submit_io(|cid| command(IO_FLUSH, cid, nsid, 0, 0, 0, 0))?;
        if status != 0 {
            return Err("NVMe FLUSH was rejected");
        }
        Ok(())
    }

    /// Identifies the controller and returns the fields the log quotes.
    fn identify_controller(&self) -> Result<ControllerId, &'static str> {
        self.identify(CNS_CONTROLLER, 0)?;
        let page = identify_page();
        Ok(ControllerId {
            vendor: le16(page, 0),
            subsystem: le16(page, 2),
            serial: field(page, 4, 20),
            model: field(page, 24, 40),
            firmware: field(page, 64, 8),
            namespaces: le32(page, 516),
        })
    }

    /// Runs IDENTIFY for one CNS/NSID pair and leaves the result in the page.
    fn identify(&self, cns: u32, nsid: u32) -> Result<(), &'static str> {
        let (status, _) = self
            .submit_admin(|cid| command(ADMIN_IDENTIFY, cid, nsid, identify_base(), cns, 0, 0))?;
        if status != 0 {
            return Err("NVMe IDENTIFY was rejected");
        }
        Ok(())
    }

    /// Identifies one namespace; a namespace with an unsupported block size is
    /// refused instead of being claimed with the wrong geometry.
    fn identify_namespace(&self, nsid: u32) -> Result<Namespace, &'static str> {
        self.identify(CNS_NAMESPACE, nsid)?;
        let page = identify_page();
        let blocks = le64(page, 0);
        let formats = page[25] & 0x0f;
        let current = page[26] & 0x0f;
        if current > formats {
            return Err("NVMe namespace names an absent LBA format");
        }
        // LBA format entry: metadata size in the low half, the base-2 data size
        // above it, so 0x0009_0000 is a 512-byte block with no metadata.
        let lbads = le16(page, 130 + usize::from(current) * 4);
        if !(9..=12).contains(&lbads) {
            return Err("NVMe namespace block size is unsupported");
        }
        let lba_bytes = 1u32 << lbads;
        let sectors = blocks
            .checked_mul(u64::from(lba_bytes) / 512)
            .ok_or("NVMe namespace capacity overflows")?;
        Ok(Namespace {
            nsid,
            sectors,
            lba_bytes,
        })
    }

    /// Requests two queue pairs and creates the I/O pair this driver uses.
    fn create_queues(&self) -> Result<u32, &'static str> {
        // CDW11 carries the requested count minus one in each half.
        let (status, result) = self.submit_admin(|cid| {
            command(
                ADMIN_SET_FEATURES,
                cid,
                0,
                0,
                FID_QUEUE_COUNT,
                0x0001_0001,
                0,
            )
        })?;
        if status != 0 {
            return Err("NVMe SET FEATURES (queues) was rejected");
        }
        let submission = result & 0xffff;
        let completion = result >> 16;
        if submission < 1 || completion < 1 {
            return Err("NVMe controller allocated no I/O queue pair");
        }
        let depth = u32::from(QUEUE_DEPTH - 1);
        let (status, _) = self.submit_admin(|cid| {
            // PC=1 (physically contiguous), IEN=0 (polled), IV=0.
            command(
                ADMIN_CREATE_CQ,
                cid,
                0,
                io_cq_base(),
                1 | (depth << 16),
                1,
                0,
            )
        })?;
        if status != 0 {
            return Err("NVMe CREATE I/O COMPLETION QUEUE was rejected");
        }
        let (status, _) = self.submit_admin(|cid| {
            // PC=1, QPRIO=0, CQID=1 (the completion queue created above).
            command(
                ADMIN_CREATE_SQ,
                cid,
                0,
                io_sq_base(),
                1 | (depth << 16),
                1 | (1 << 16),
                0,
            )
        })?;
        if status != 0 {
            return Err("NVMe CREATE I/O SUBMISSION QUEUE was rejected");
        }
        IO_TAIL.store(0, Ordering::Relaxed);
        IO_HEAD.store(0, Ordering::Relaxed);
        IO_PHASE.store(1, Ordering::Relaxed);
        Ok(completion + 1)
    }

    /// Issues one whole-block-aligned read of at most one page.
    fn read_blocks(
        &self,
        namespace: &Namespace,
        lba: u64,
        out: &mut [u8],
    ) -> Result<(), &'static str> {
        if out.is_empty()
            || out.len() > MAX_TRANSFER_BYTES
            || out.len() % namespace.lba_bytes as usize != 0
        {
            return Err("NVMe read is not one whole-block page");
        }
        let blocks = (out.len() / namespace.lba_bytes as usize) as u32;
        let nsid = namespace.nsid;
        let (status, _) = self.submit_io(|cid| {
            command(
                IO_READ,
                cid,
                nsid,
                data_base(),
                lba as u32,
                (lba >> 32) as u32,
                blocks - 1,
            )
        })?;
        if status != 0 {
            return Err("NVMe read was rejected");
        }
        // SAFETY: the controller wrote the page before posting the completion.
        unsafe {
            ptr::copy_nonoverlapping(data_base() as *const u8, out.as_mut_ptr(), out.len());
        }
        Ok(())
    }

    /// Issues one whole-block-aligned write of at most one page.
    fn write_blocks(
        &self,
        namespace: &Namespace,
        lba: u64,
        data: &[u8],
    ) -> Result<(), &'static str> {
        if data.is_empty()
            || data.len() > MAX_TRANSFER_BYTES
            || data.len() % namespace.lba_bytes as usize != 0
        {
            return Err("NVMe write is not one whole-block page");
        }
        let blocks = (data.len() / namespace.lba_bytes as usize) as u32;
        let nsid = namespace.nsid;
        // SAFETY: DATA is a module-owned page that no other command uses while
        // the shared slot is held.
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), data_base() as *mut u8, data.len());
        }
        let (status, _) = self.submit_io(|cid| {
            command(
                IO_WRITE,
                cid,
                nsid,
                data_base(),
                lba as u32,
                (lba >> 32) as u32,
                blocks - 1,
            )
        })?;
        if status != 0 {
            return Err("NVMe write was rejected");
        }
        Ok(())
    }

    fn submit_admin(
        &self,
        build: impl FnOnce(u16) -> [u8; 64],
    ) -> Result<(u16, u32), &'static str> {
        Rings {
            sq: admin_sq_base(),
            cq: admin_cq_base(),
            tail: &ADMIN_TAIL,
            head: &ADMIN_HEAD,
            phase: &ADMIN_PHASE,
            qid: 0,
        }
        .submit(self.bar, build)
    }

    fn submit_io(&self, build: impl FnOnce(u16) -> [u8; 64]) -> Result<(u16, u32), &'static str> {
        Rings {
            sq: io_sq_base(),
            cq: io_cq_base(),
            tail: &IO_TAIL,
            head: &IO_HEAD,
            phase: &IO_PHASE,
            qid: 1,
        }
        .submit(self.bar, build)
    }
}

/// Fields of the controller data structure the boot log reports.
struct ControllerId {
    vendor: u16,
    subsystem: u16,
    serial: [u8; 40],
    model: [u8; 40],
    firmware: [u8; 40],
    namespaces: u32,
}

struct Rings {
    sq: u64,
    cq: u64,
    tail: &'static AtomicU16,
    head: &'static AtomicU16,
    phase: &'static AtomicU16,
    qid: u16,
}

impl Rings {
    /// Posts one command and waits for its completion, returning
    /// `(status field, command-specific dword 0)`.
    fn submit(
        &self,
        bar: u64,
        build: impl FnOnce(u16) -> [u8; 64],
    ) -> Result<(u16, u32), &'static str> {
        let _guard = acquire()?;
        let cid = CID.fetch_add(1, Ordering::Relaxed) % QUEUE_DEPTH;
        let entry = build(cid);
        let tail = usize::from(self.tail.load(Ordering::Relaxed));
        let slot = tail % usize::from(QUEUE_DEPTH);
        // SAFETY: the submission queue is a module-owned page and this holds the
        // single shared command slot, so no other writer touches `slot`.
        unsafe {
            ptr::copy_nonoverlapping(entry.as_ptr(), (self.sq as *mut u8).add(slot * 64), 64);
        }
        compiler_fence(Ordering::SeqCst);
        let next = ((tail + 1) % usize::from(QUEUE_DEPTH)) as u16;
        self.tail.store(next, Ordering::Relaxed);
        // SAFETY: mfence orders the entry stores before the doorbell write.
        unsafe {
            core::arch::asm!("mfence", options(nostack, preserves_flags));
        }
        write32(bar, doorbell(self.qid, false), u32::from(next));

        let mut spins = 0u32;
        loop {
            let position = usize::from(self.head.load(Ordering::Relaxed));
            // SAFETY: the completion queue is a module-owned page the controller
            // writes; reading a dword is the only access needed.
            let word = unsafe { ptr::read_volatile((self.cq as *const u32).add(position * 4 + 3)) };
            // DW3 carries the command id in its low half and the status field
            // above it: bit 16 is the phase tag, bits 31:17 the status code.
            let cid_field = (word & 0xffff) as u16;
            let phase = ((word >> 16) & 1) as u16;
            let status = ((word >> 17) & 0x7fff) as u16;
            if phase == self.phase.load(Ordering::Relaxed) {
                if cid_field != cid {
                    return Err("NVMe completion carried an unexpected command id");
                }
                // SAFETY: the completion entry is valid until the head advances.
                let result =
                    unsafe { ptr::read_volatile((self.cq as *const u32).add(position * 4)) };
                let next = ((position + 1) % usize::from(QUEUE_DEPTH)) as u16;
                self.head.store(next, Ordering::Relaxed);
                compiler_fence(Ordering::SeqCst);
                write32(bar, doorbell(self.qid, true), u32::from(next));
                if next == 0 {
                    let phase = self.phase.load(Ordering::Relaxed);
                    self.phase.store(phase ^ 1, Ordering::Relaxed);
                }
                return Ok((status, result));
            }
            if spins == SPIN_LIMIT {
                return Err("NVMe completion timed out");
            }
            spins += 1;
            spin_loop();
        }
    }
}

fn validate(namespace: &Namespace, lba: u64, bytes: usize) -> Result<(), &'static str> {
    if bytes == 0 || bytes % 512 != 0 {
        return Err("NVMe transfers must be whole 512-byte sectors");
    }
    if lba.saturating_add((bytes / 512) as u64) > namespace.sectors {
        return Err("NVMe transfer is outside the namespace");
    }
    Ok(())
}

/// Builds one 64-byte submission entry.
fn command(
    opcode: u8,
    cid: u16,
    nsid: u32,
    prp1: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
) -> [u8; 64] {
    let mut entry = [0u8; 64];
    entry[0] = opcode;
    entry[2..4].copy_from_slice(&cid.to_le_bytes());
    entry[4..8].copy_from_slice(&nsid.to_le_bytes());
    entry[24..32].copy_from_slice(&prp1.to_le_bytes());
    entry[40..44].copy_from_slice(&cdw10.to_le_bytes());
    entry[44..48].copy_from_slice(&cdw11.to_le_bytes());
    entry[48..52].copy_from_slice(&cdw12.to_le_bytes());
    entry
}

fn doorbell(qid: u16, completion: bool) -> u64 {
    DOORBELL_BASE + (u64::from(qid) * 2 + completion as u64) * 4
}

fn page_address(page: *mut Page) -> u64 {
    page as usize as u64
}

fn admin_sq_base() -> u64 {
    page_address(&raw mut ADMIN_SQ)
}

fn admin_cq_base() -> u64 {
    page_address(&raw mut ADMIN_CQ)
}

fn io_sq_base() -> u64 {
    page_address(&raw mut IO_SQ)
}

fn io_cq_base() -> u64 {
    page_address(&raw mut IO_CQ)
}

fn identify_base() -> u64 {
    page_address(&raw mut IDENTIFY)
}

fn data_base() -> u64 {
    page_address(&raw mut DATA)
}

/// The IDENTIFY page as it was left by the last IDENTIFY command.
fn identify_page() -> &'static [u8] {
    // SAFETY: IDENTIFY is a module-owned page; only the command path writes it,
    // and the caller reads it immediately after the completion is observed.
    unsafe { core::slice::from_raw_parts(identify_base() as *const u8, PAGE_SIZE as usize) }
}

fn field(page: &[u8], offset: usize, length: usize) -> [u8; 40] {
    let mut out = [0u8; 40];
    let length = length.min(out.len());
    out[..length].copy_from_slice(&page[offset..offset + length]);
    out
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn le64(bytes: &[u8], offset: usize) -> u64 {
    let mut value = [0u8; 8];
    value.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(value)
}

fn text(bytes: &[u8]) -> &str {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == 0 || bytes[end - 1] == b' ') {
        end -= 1;
    }
    core::str::from_utf8(&bytes[..end]).unwrap_or("?")
}

fn read32(base: u64, offset: u64) -> u32 {
    // SAFETY: the register window was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

fn read64(base: u64, offset: u64) -> u64 {
    // SAFETY: the register window was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u64) }
}

fn write32(base: u64, offset: u64, value: u32) {
    // SAFETY: the register window was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) };
}

fn write64(base: u64, offset: u64, value: u64) {
    // SAFETY: the register window was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u64, value) };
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

fn wait(base: u64, offset: u64, mask: u32, set: bool) -> bool {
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

/// Probes one NVMe controller, identifies its namespaces and builds the I/O
/// queue pair.
pub fn init(device: &Device, serial: &mut SerialPort) -> Result<Controller, &'static str> {
    let raw = device
        .memory_bar(0)
        .ok_or("NVMe controller exposes no memory BAR0")?;
    let bar = raw & !0xfff;
    map(bar, REGISTER_WINDOW)?;
    // Memory space and bus mastering: without both the controller cannot fetch a
    // queue entry or write a completion.
    // SAFETY: the probe owns this function's configuration space until it returns.
    unsafe {
        let command = device.config_read32(0x04);
        device.config_write32(0x04, command | 0x6);
    }
    let cap = read64(bar, REG_CAP);
    let version = read32(bar, REG_VS);
    // This driver completes by polling, so every interrupt source stays masked.
    write32(bar, REG_INTMS, u32::MAX);

    let cc = read32(bar, REG_CC);
    if cc & CC_EN != 0 {
        write32(bar, REG_CC, cc & !CC_EN);
    }
    if !wait(bar, REG_CSTS, CSTS_RDY, false) {
        return Err("NVMe controller did not leave the enabled state");
    }
    let admin_sq = admin_sq_base();
    let admin_cq = admin_cq_base();
    // SAFETY: these pages are only written here and by the queue code, which
    // runs in thread context under the shared command slot.
    unsafe {
        for page in [
            admin_sq,
            admin_cq,
            io_sq_base(),
            io_cq_base(),
            identify_base(),
            data_base(),
        ] {
            ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE as usize);
        }
    }
    ADMIN_TAIL.store(0, Ordering::Relaxed);
    ADMIN_HEAD.store(0, Ordering::Relaxed);
    ADMIN_PHASE.store(1, Ordering::Relaxed);
    IO_TAIL.store(0, Ordering::Relaxed);
    IO_HEAD.store(0, Ordering::Relaxed);
    IO_PHASE.store(1, Ordering::Relaxed);
    CID.store(0, Ordering::Relaxed);

    let depth = u32::from(QUEUE_DEPTH - 1);
    write32(bar, REG_AQA, depth | (depth << 16));
    write64(bar, REG_ASQ, admin_sq);
    write64(bar, REG_ACQ, admin_cq);
    // NVM command set, 4 KiB pages, 64-byte submissions, 16-byte completions.
    write32(bar, REG_CC, CC_EN | (6 << 16) | (4 << 20));
    if !wait(bar, REG_CSTS, CSTS_RDY, true) {
        return if read32(bar, REG_CSTS) & CSTS_CFS != 0 {
            Err("NVMe controller reported a fatal configuration status")
        } else {
            Err("NVMe controller did not become ready")
        };
    }

    let mut controller = Controller {
        bar,
        namespaces: [Namespace::EMPTY; MAX_NAMESPACES],
        count: 0,
    };
    let identity = controller.identify_controller()?;
    let _ = writeln!(
        serial,
        "VANTHEOR hw: nvme bar={bar:#x} version={version:#010x} mqes={} nn={} vid={:#06x} ssvid={:#06x} serial=\"{}\" model=\"{}\" firmware=\"{}\"",
        cap & 0xffff,
        identity.namespaces,
        identity.vendor,
        identity.subsystem,
        text(&identity.serial),
        text(&identity.model),
        text(&identity.firmware)
    );

    controller.identify(CNS_ACTIVE_NAMESPACES, 0)?;
    let mut ids = [0u32; MAX_NAMESPACES];
    let mut listed = 0usize;
    {
        let page = identify_page();
        for index in 0..(PAGE_SIZE as usize / 4) {
            let nsid = le32(page, index * 4);
            if nsid == 0 {
                break;
            }
            if listed == MAX_NAMESPACES {
                break;
            }
            ids[listed] = nsid;
            listed += 1;
        }
    }
    for nsid in &ids[..listed] {
        match controller.identify_namespace(*nsid) {
            Ok(namespace) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: nvme namespace id={} sectors={} lba={} status=ok",
                    namespace.nsid, namespace.sectors, namespace.lba_bytes
                );
                if controller.count < MAX_NAMESPACES {
                    controller.namespaces[controller.count] = namespace;
                    controller.count += 1;
                }
            }
            Err(error) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: nvme namespace id={nsid} status=skipped reason={error}"
                );
            }
        }
    }
    if controller.count == 0 {
        let _ = writeln!(serial, "VANTHEOR hw: nvme namespace none");
    }
    let queues = controller.create_queues()?;
    let _ = writeln!(
        serial,
        "VANTHEOR hw: nvme queues admin={QUEUE_DEPTH} io={QUEUE_DEPTH} iopairs={queues} doorbell={DOORBELL_BASE:#x} status=ready"
    );

    // The probe reads sector zero through the I/O queue pair, so a queue that
    // would fail later fails here, in the boot log, instead of at mount time.
    if let Some(namespace) = controller.namespaces[..controller.count].first().copied() {
        let mut sector = [0u8; 512];
        match controller.read(&namespace, 0, &mut sector) {
            Ok(()) => {
                let head = u32::from_le_bytes([sector[0], sector[1], sector[2], sector[3]]);
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: nvme io nsid={} lba=0 bytes=512 sector0={head:#010x} status=ok",
                    namespace.nsid
                );
            }
            Err(error) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hw: nvme io nsid={} lba=0 status=failed reason={error}",
                    namespace.nsid
                );
            }
        }
    }
    // QEMU programs no interrupt line use here, but the capability is reported
    // so an image built for a real controller names what it did not install.
    let _ = writeln!(
        serial,
        "VANTHEOR hw: nvme irq mode=polled vector=none note=no-msi-configuration"
    );
    Ok(controller)
}
