//! Two-region storage policy for the persistent volume.
//!
//! The boot medium is read-only to the kernel, so nothing under `/apps` or
//! `/home` can reach it: no write path to that device exists. The writable
//! volume is split by policy into a system region (the first [`SYSTEM_SLOTS`]
//! file slots) and a data region (the remaining slots):
//!
//! * application payload and user files are only allocated in the data region,
//!   so they can never consume system space;
//! * system state (`/boot/*`) uses the system region and, once that region is
//!   full, automatically spills into free data slots, which is reported as
//!   borrowed space;
//! * the reverse direction does not exist: the allocator's permission table
//!   refuses a data allocation in the system region, so the data region can
//!   never consume system space. That refusal is self-checked on every boot.

use core::fmt::Write;
use core::ops::Range;

use vantheor_fs as fs;
use vantheor_serial::SerialPort;

use crate::{persist, sync::IrqLock};

/// File slots owned by the system region.
pub const SYSTEM_SLOTS: usize = 4;
/// File slots owned by the data region.
pub const USER_SLOTS: usize = fs::MAX_FILES - SYSTEM_SLOTS;
pub const SYSTEM_RANGE: Range<usize> = 0..SYSTEM_SLOTS;
pub const USER_RANGE: Range<usize> = SYSTEM_SLOTS..fs::MAX_FILES;
/// Bytes of payload one slot can hold.
pub const SLOT_BYTES: u64 = fs::MAX_FILE_BYTES as u64;
/// Bytes one spill operation writes.
pub const SPILL_BYTES: usize = 8 * 1024;
/// Highest spill artifact number the demo allocator will create.
const SPILL_LIMIT: u8 = 9;

/// Which volume tree a path belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    /// Boot-slot records and other kernel-owned state.
    System,
    /// Application payload and user files.
    User,
}

/// The two regions the writable volume is split into.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Region {
    System,
    Data,
}

/// Allocation decision for one write.
#[derive(Clone)]
pub struct Plan {
    pub slots: Range<usize>,
    /// True when a system write had to take a data-region slot.
    pub borrowed: bool,
}

/// Capacity accounting for one region.
#[derive(Clone, Copy)]
pub struct RegionUsage {
    pub files: usize,
    pub used: u64,
    pub free_slots: usize,
    /// Files whose namespace does not match the region they occupy.
    pub misplaced: usize,
}

/// Snapshot of the mounted volume as the policy sees it.
#[derive(Clone, Copy)]
pub struct Usage {
    pub system: RegionUsage,
    pub data: RegionUsage,
    /// Bytes of data-region slots holding system state.
    pub borrowed: u64,
}

/// Namespace a volume path belongs to.
pub fn namespace_of(path: &[u8]) -> Namespace {
    if path == b"/boot" || path.starts_with(b"/boot/") {
        Namespace::System
    } else {
        Namespace::User
    }
}

fn range_of(region: Region) -> Range<usize> {
    match region {
        Region::System => SYSTEM_RANGE,
        Region::Data => USER_RANGE,
    }
}

fn name_of(region: Region) -> &'static str {
    match region {
        Region::System => "system",
        Region::Data => "data",
    }
}

/// Permission table: which region an allocation of `namespace` may use.
///
/// This is the only place the one-way rule lives. A system allocation may use
/// its own region and spill into the data region; a data allocation may use the
/// data region only.
pub fn allowed(namespace: Namespace, region: Region) -> bool {
    match (namespace, region) {
        (Namespace::User, Region::System) => false,
        _ => true,
    }
}

/// Regions tried, in order, for one namespace.
fn order(namespace: Namespace) -> &'static [Region] {
    match namespace {
        Namespace::System => &[Region::System, Region::Data],
        Namespace::User => &[Region::Data],
    }
}

/// Chooses the region and slots for writing `path` into `image`.
///
/// An existing file keeps its slot, so rewriting never migrates a file across
/// the region boundary.
pub fn place(image: &fs::Image, path: &[u8]) -> Result<Plan, &'static str> {
    let namespace = namespace_of(path);
    if image.entry_index(path).is_some() {
        return Ok(Plan {
            slots: range_of(order(namespace)[0]),
            borrowed: false,
        });
    }
    for region in order(namespace) {
        if !allowed(namespace, *region) {
            continue;
        }
        if image.free_slot(range_of(*region)).is_some() {
            return Ok(Plan {
                slots: range_of(*region),
                borrowed: *region != order(namespace)[0],
            });
        }
    }
    Err(match namespace {
        Namespace::System => "system-region-full data-region-full",
        Namespace::User => "data-region-full",
    })
}

/// Region a slot index belongs to.
pub fn region_of_slot(slot: usize) -> Region {
    if slot < SYSTEM_SLOTS {
        Region::System
    } else {
        Region::Data
    }
}

/// Fills `buffer` with the deterministic payload one spill artifact carries.
fn spill_payload(buffer: &mut [u8], number: u8) {
    for (index, byte) in buffer.iter_mut().enumerate() {
        *byte = (index as u8) ^ number.wrapping_mul(37);
    }
}

static SPILL_WRITE: IrqLock<[u8; SPILL_BYTES]> = IrqLock::new([0; SPILL_BYTES]);
static SPILL_VERIFY: IrqLock<[u8; SPILL_BYTES]> = IrqLock::new([0; SPILL_BYTES]);

/// One completed spill: where the bytes landed and what it cost.
pub struct Spill {
    pub path: [u8; 20],
    pub path_len: usize,
    pub slot: usize,
    pub borrowed: u64,
    pub usage: Usage,
}

impl Spill {
    pub fn path(&self) -> &[u8] {
        &self.path[..self.path_len]
    }
}

/// Writes one system-attributed artifact under `/boot`, letting the policy
/// place it. When the system region is full the write lands in a data slot and
/// the borrowed byte count is reported, which is the automatic overflow.
pub fn spill() -> Result<Spill, &'static str> {
    if !persist::available() {
        return Err("no-volume");
    }
    for number in 1..=SPILL_LIMIT {
        let mut path = [0u8; 20];
        let prefix = b"/boot/spill-";
        path[..prefix.len()].copy_from_slice(prefix);
        path[prefix.len()] = b'0' + number;
        let path_len = prefix.len() + 1;
        if persist::volume_exists(&path[..path_len]) {
            continue;
        }
        {
            let mut buffer = SPILL_WRITE.lock();
            spill_payload(&mut buffer[..], number);
            persist::volume_write_placed(&path[..path_len], &buffer[..])?;
        }
        let slot = persist::volume_slot(&path[..path_len]).ok_or("no-slot")?;
        {
            // The bytes are only claimed once they came back from the device.
            let mut readback = SPILL_VERIFY.lock();
            let size = persist::volume_read(&path[..path_len], &mut readback[..])?;
            if size != SPILL_BYTES {
                return Err("spill-readback-size");
            }
            let mut expected = SPILL_WRITE.lock();
            spill_payload(&mut expected[..], number);
            if readback[..size] != expected[..] {
                return Err("spill-readback");
            }
        }
        let usage = persist::usage().ok_or("no-volume")?;
        let borrowed = if region_of_slot(slot) == Region::Data {
            SPILL_BYTES as u64
        } else {
            0
        };
        // A spill only counts as borrowed when the system region really was
        // full; the allocator cannot place a system write in the data region
        // for any other reason.
        let borrowed = if borrowed > 0 && usage.system.free_slots == 0 {
            borrowed
        } else {
            0
        };
        let mut spill = Spill {
            path: [0u8; 20],
            path_len,
            slot,
            borrowed,
            usage,
        };
        spill.path[..path_len].copy_from_slice(&path[..path_len]);
        report_spill(&spill);
        return Ok(spill);
    }
    Err("spill-limit")
}

fn report_spill(spill: &Spill) {
    let _guard = crate::sync::SERIAL_LOCK.lock();
    // SAFETY: the serial lock proves this CPU owns COM1 for this write.
    let mut serial = unsafe { SerialPort::com1() };
    let text = core::str::from_utf8(spill.path()).unwrap_or("?");
    let _ = writeln!(
        serial,
        "VANTHEOR storage: spill path=\"{text}\" bytes={} slot={} pool={} borrowed={}{} system_free_slots={} data_free_slots={}",
        SPILL_BYTES,
        spill.slot,
        name_of(region_of_slot(spill.slot)),
        spill.borrowed,
        if spill.borrowed > 0 {
            " reason=system-region-full"
        } else {
            ""
        },
        spill.usage.system.free_slots,
        spill.usage.data.free_slots
    );
}

fn report_region(serial: &mut SerialPort, name: &str, usage: &RegionUsage) {
    let _ = writeln!(
        serial,
        "VANTHEOR storage: {name} files={} used={} free_slots={} misplaced={}",
        usage.files, usage.used, usage.free_slots, usage.misplaced
    );
}

/// Prints the region layout and the policy, and self-checks the one-way rule.
pub fn init(serial: &mut SerialPort) {
    if !persist::available() {
        let _ = writeln!(
            serial,
            "VANTHEOR storage: unavailable reason=no-volume layout=memory-only"
        );
        return;
    }
    let _ = writeln!(
        serial,
        "VANTHEOR storage: layout system_slots={SYSTEM_SLOTS} data_slots={USER_SLOTS} slot_bytes={SLOT_BYTES}"
    );
    let Some(usage) = persist::usage() else {
        let _ = writeln!(serial, "VANTHEOR storage: unavailable reason=no-usage");
        return;
    };
    report_region(serial, "system", &usage.system);
    report_region(serial, "data", &usage.data);
    let _ = writeln!(
        serial,
        "VANTHEOR storage: usage borrowed={} boot=read-only apps=data user=data",
        usage.borrowed
    );
    let _ = writeln!(
        serial,
        "VANTHEOR storage: policy system={} user={} overflow=one-way reverse={}",
        "system->data",
        "data",
        if allowed(Namespace::User, Region::System) {
            "accepted"
        } else {
            "refused"
        }
    );
    if usage.system.misplaced > 0 || usage.data.misplaced > 0 {
        // A volume written before the regions existed can still hold files in
        // the wrong region; the policy reports it instead of moving data.
        let _ = writeln!(
            serial,
            "VANTHEOR storage: layout legacy misplaced={} action=report",
            usage.system.misplaced + usage.data.misplaced
        );
    }
}

/// Prints the current usage after the payload install completed.
pub fn report(serial: &mut SerialPort) {
    let Some(usage) = persist::usage() else {
        return;
    };
    let _ = writeln!(
        serial,
        "VANTHEOR storage: ready system_used={} system_free_slots={} data_used={} data_free_slots={} borrowed={}",
        usage.system.used,
        usage.system.free_slots,
        usage.data.used,
        usage.data.free_slots,
        usage.borrowed
    );
}

/// Terminal summary of the same counters.
pub fn summary(line: &mut impl Write) {
    let Some(usage) = persist::usage() else {
        let _ = write!(line, "NO VOLUME");
        return;
    };
    let _ = write!(
        line,
        "SYS {}/{} DATA {}/{} BORROW={}",
        usage.system.files, SYSTEM_SLOTS, usage.data.files, USER_SLOTS, usage.borrowed
    );
}
