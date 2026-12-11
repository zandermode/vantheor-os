//! ACPI table discovery through the firmware-published RSDP.
//!
//! Only discovery is implemented here: VANTHEOR reads the root table and the
//! Fixed ACPI Description Table and reports the SCI vector plus the PM1a event
//! and control blocks. The power driver in `hw::power` turns those addresses
//! into a live SCI route and the S5 transition.

use core::ptr;

use vantheor_boot_protocol::PAGE_SIZE;
use vantheor_hw_abi as abi;

use crate::memory;

const HEADER_BYTES: usize = 36;
const MAX_TABLE_BYTES: usize = 64 * 1024;
const CHUNK_BYTES: usize = 64;
const FADT_SIGNATURE: [u8; 4] = *b"FACP";
const DSDT_SIGNATURE: [u8; 4] = *b"DSDT";
/// AML `NameString` for `_S5`, the DSDT object that names the S5 sleep type.
const S5_NAME: [u8; 4] = *b"_S5_";
const XSDT_SIGNATURE: [u8; 4] = *b"XSDT";
const RSDT_SIGNATURE: [u8; 4] = *b"RSDT";
/// SCI interrupt vector in the Fixed ACPI Description Table.
const FADT_SCI_OFFSET: usize = 46;
/// 32-bit address of the Firmware ACPI Control Structure.
const FADT_FACS_OFFSET: usize = 36;
/// 32-bit DSDT address published by the FADT.
const FADT_DSDT_OFFSET: usize = 40;
/// 32-bit PM1a event register block address.
const FADT_PM1A_EVT_OFFSET: usize = 56;
/// 32-bit PM1a control register block address.
const FADT_PM1A_CNT_OFFSET: usize = 64;
/// `Flags` dword; bit 10 says the reset register is implemented.
const FADT_FLAGS_OFFSET: usize = 112;
/// Generic address structure naming the platform reset register.
const FADT_RESET_REG_OFFSET: usize = 116;
/// Byte the reset register consumes to reboot.
const FADT_RESET_VALUE_OFFSET: usize = 128;
/// Bytes of the FADT this kernel reads (through `RESET_VALUE`).
const FADT_FIELDS_BYTES: usize = FADT_RESET_VALUE_OFFSET + 1;
/// `Flags.RESET_REG_SUP`.
const FADT_FLAGS_RESET_SUP: u32 = 1 << 10;

/// Platform reset register decoded from the FADT.
#[derive(Clone, Copy)]
pub struct AcpiReset {
    /// True when the generic address names an I/O port instead of memory.
    pub io: bool,
    pub address: u64,
    pub value: u8,
}

#[derive(Clone, Copy)]
pub struct Fadt {
    pub sci_interrupt: u16,
    /// Address of the FACS, which carries the S3 resume vector.
    pub facs: u32,
    pub dsdt: u32,
    pub pm1a_event: u32,
    pub pm1a_control: u32,
    /// Reset register, when the firmware implements one.
    pub reset: Option<AcpiReset>,
}

pub struct Report {
    pub rsdp: u64,
    pub revision: u8,
    pub oem_id: [u8; 6],
    pub entries: u32,
    pub fadt: Option<Fadt>,
    pub madt: Option<abi::Madt>,
    /// Address of the Differentiated System Description Table, when published.
    pub dsdt: Option<u64>,
    /// Why no MADT was decoded, for the boot log.
    pub madt_note: &'static str,
    /// Signatures found in the root table, for the boot log.
    pub signatures: [([u8; 4], u64); 12],
    pub signature_count: usize,
}

/// Maps every 4 KiB page covering `address..address+length` for reading.
fn cover(address: u64, length: usize) -> Result<(), &'static str> {
    let first = address & !(PAGE_SIZE - 1);
    let span = (address - first)
        .checked_add(length as u64)
        .ok_or("ACPI range overflow")?;
    let end = first
        .checked_add((span + PAGE_SIZE - 1) & !(PAGE_SIZE - 1))
        .ok_or("ACPI range overflow")?;
    let mut page = first;
    while page < end {
        memory::map_mmio_page(page)?;
        page += PAGE_SIZE;
    }
    Ok(())
}

unsafe fn read(address: u64, out: &mut [u8]) {
    // SAFETY: The caller mapped every page of the range, and firmware physical
    // addresses are identity mapped.
    unsafe {
        ptr::copy_nonoverlapping(address as *const u8, out.as_mut_ptr(), out.len());
    }
}

fn sum_physical(address: u64, length: usize) -> u8 {
    let mut sum = 0u8;
    let mut offset = 0usize;
    let mut chunk = [0u8; CHUNK_BYTES];
    while offset < length {
        let take = (length - offset).min(CHUNK_BYTES);
        // SAFETY: The caller mapped `address..address+length` before summing.
        unsafe { read(address + offset as u64, &mut chunk[..take]) };
        sum = sum.wrapping_add(abi::checksum(&chunk[..take]));
        offset += take;
    }
    sum
}

fn read_fadt(address: u64) -> Option<Fadt> {
    cover(address, HEADER_BYTES).ok()?;
    let mut header = [0u8; HEADER_BYTES];
    // SAFETY: The table header range was mapped above.
    unsafe { read(address, &mut header) };
    if header[..4] != FADT_SIGNATURE {
        return None;
    }
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length < FADT_PM1A_CNT_OFFSET + 4 || length > MAX_TABLE_BYTES {
        return None;
    }
    cover(address, length).ok()?;
    if sum_physical(address, length) != 0 {
        return None;
    }
    let mut fields = [0u8; FADT_FIELDS_BYTES];
    let available = length.min(FADT_FIELDS_BYTES);
    // SAFETY: The full FADT range was mapped above.
    unsafe { read(address, &mut fields[..available]) };
    // The reset register only exists in ACPI 2.0+ tables; older ones stop short.
    let mut reset = None;
    if available >= FADT_FIELDS_BYTES {
        let flags = u32::from_le_bytes([
            fields[FADT_FLAGS_OFFSET],
            fields[FADT_FLAGS_OFFSET + 1],
            fields[FADT_FLAGS_OFFSET + 2],
            fields[FADT_FLAGS_OFFSET + 3],
        ]);
        let space = fields[FADT_RESET_REG_OFFSET];
        let register = u64::from_le_bytes([
            fields[FADT_RESET_REG_OFFSET + 4],
            fields[FADT_RESET_REG_OFFSET + 5],
            fields[FADT_RESET_REG_OFFSET + 6],
            fields[FADT_RESET_REG_OFFSET + 7],
            fields[FADT_RESET_REG_OFFSET + 8],
            fields[FADT_RESET_REG_OFFSET + 9],
            fields[FADT_RESET_REG_OFFSET + 10],
            fields[FADT_RESET_REG_OFFSET + 11],
        ]);
        if flags & FADT_FLAGS_RESET_SUP != 0 && register != 0 {
            reset = Some(AcpiReset {
                // ACPI generic address space ids: 0 memory, 1 I/O, 2 PCI config.
                io: space == 1,
                address: register,
                value: fields[FADT_RESET_VALUE_OFFSET],
            });
        }
    }
    Some(Fadt {
        sci_interrupt: u16::from_le_bytes([fields[FADT_SCI_OFFSET], fields[FADT_SCI_OFFSET + 1]]),
        facs: u32::from_le_bytes([
            fields[FADT_FACS_OFFSET],
            fields[FADT_FACS_OFFSET + 1],
            fields[FADT_FACS_OFFSET + 2],
            fields[FADT_FACS_OFFSET + 3],
        ]),
        dsdt: u32::from_le_bytes([
            fields[FADT_DSDT_OFFSET],
            fields[FADT_DSDT_OFFSET + 1],
            fields[FADT_DSDT_OFFSET + 2],
            fields[FADT_DSDT_OFFSET + 3],
        ]),
        pm1a_event: u32::from_le_bytes([
            fields[FADT_PM1A_EVT_OFFSET],
            fields[FADT_PM1A_EVT_OFFSET + 1],
            fields[FADT_PM1A_EVT_OFFSET + 2],
            fields[FADT_PM1A_EVT_OFFSET + 3],
        ]),
        pm1a_control: u32::from_le_bytes([
            fields[FADT_PM1A_CNT_OFFSET],
            fields[FADT_PM1A_CNT_OFFSET + 1],
            fields[FADT_PM1A_CNT_OFFSET + 2],
            fields[FADT_PM1A_CNT_OFFSET + 3],
        ]),
        reset,
    })
}

/// Scratch buffer for whole-table reads. The boot stack is 128 KiB, so a 64 KiB
/// table may never be copied into a local array; this module runs on the
/// bootstrap CPU, before any other code can touch the buffer.
static mut SCRATCH: [u8; MAX_TABLE_BYTES] = [0; MAX_TABLE_BYTES];

/// Reads and validates the Multiple APIC Description Table at `address`.
fn read_madt(address: u64) -> Result<abi::Madt, &'static str> {
    cover(address, HEADER_BYTES).map_err(|_| "MADT header unreadable")?;
    let mut header = [0u8; HEADER_BYTES];
    // SAFETY: The table header range was mapped above.
    unsafe { read(address, &mut header) };
    if header[..4] != abi::MADT_SIGNATURE {
        return Err("not an APIC table");
    }
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length < abi::MADT_ENTRIES_OFFSET || length > MAX_TABLE_BYTES {
        return Err("MADT length out of range");
    }
    cover(address, length).map_err(|_| "MADT body unreadable")?;
    // SAFETY: Single-threaded boot; the scratch buffer is not aliased.
    let scratch = unsafe { &mut *(&raw mut SCRATCH) };
    // SAFETY: The full table range was mapped above and fits the buffer.
    unsafe { read(address, &mut scratch[..length]) };
    if abi::checksum(&scratch[..length]) != 0 {
        return Err("MADT checksum mismatch");
    }
    abi::parse_madt(&scratch[..length]).map_err(|error| match error {
        abi::Error::TooShort => "MADT too short",
        abi::Error::BadSignature => "MADT signature mismatch",
        abi::Error::BadChecksum => "MADT checksum mismatch",
        abi::Error::BadEntry => "MADT entry malformed",
    })
}

/// Validates the RSDP, counts root-table entries, and locates the FADT.
pub fn probe(rsdp_address: u64) -> Result<Report, &'static str> {
    if rsdp_address == 0 {
        return Err("firmware published no ACPI RSDP");
    }
    cover(rsdp_address, abi::RSDP_V2_BYTES)?;
    let mut bytes = [0u8; abi::RSDP_V2_BYTES];
    // SAFETY: The RSDP range was mapped above.
    unsafe { read(rsdp_address, &mut bytes) };
    let rsdp = abi::parse_rsdp(&bytes).map_err(|_| "invalid ACPI RSDP")?;

    let root = rsdp.table_address();
    if root == 0 {
        return Err("ACPI RSDP has no root table");
    }
    cover(root, HEADER_BYTES)?;
    let mut header = [0u8; HEADER_BYTES];
    // SAFETY: The root table header range was mapped above.
    unsafe { read(root, &mut header) };
    let signature = [header[0], header[1], header[2], header[3]];
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if signature != XSDT_SIGNATURE && signature != RSDT_SIGNATURE {
        return Err("ACPI root table is neither XSDT nor RSDT");
    }
    if length < HEADER_BYTES || length > MAX_TABLE_BYTES {
        return Err("ACPI root table length is out of range");
    }
    cover(root, length)?;
    if sum_physical(root, length) != 0 {
        return Err("ACPI root table checksum mismatch");
    }

    let entry_size = if signature == XSDT_SIGNATURE { 8 } else { 4 };
    let entries = ((length - HEADER_BYTES) / entry_size) as u32;
    let mut fadt = None;
    let mut madt = None;
    let mut dsdt = None;
    let mut madt_note = "no APIC table in the root table";
    let mut signatures = [([0u8; 4], 0u64); 12];
    let mut signature_count = 0usize;
    for index in 0..entries {
        let offset = HEADER_BYTES + index as usize * entry_size;
        let mut entry = [0u8; 8];
        // SAFETY: The root table was mapped in full above.
        unsafe { read(root + offset as u64, &mut entry[..entry_size]) };
        let address = if entry_size == 8 {
            u64::from_le_bytes(entry)
        } else {
            u64::from(u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]))
        };
        if address == 0 {
            continue;
        }
        let mut signature = [0u8; 4];
        if cover(address, 4).is_ok() {
            // SAFETY: The four-byte signature range was mapped above.
            unsafe { read(address, &mut signature) };
        }
        if signature_count < signatures.len() {
            signatures[signature_count] = (signature, address);
            signature_count += 1;
        }
        if signature == abi::MADT_SIGNATURE {
            if madt.is_none() {
                match read_madt(address) {
                    Ok(table) => madt = Some(table),
                    Err(reason) => madt_note = reason,
                }
            }
        } else if signature == DSDT_SIGNATURE {
            if dsdt.is_none() {
                dsdt = Some(address);
            }
        } else if fadt.is_none() {
            if let Some(table) = read_fadt(address) {
                fadt = Some(table);
            }
        }
    }

    Ok(Report {
        rsdp: rsdp_address,
        revision: rsdp.revision,
        oem_id: rsdp.oem_id,
        entries,
        fadt,
        madt,
        dsdt,
        madt_note,
        signatures,
        signature_count,
    })
}

/// Reads one AML integer constant at `index`.
fn aml_integer(table: &[u8], index: usize) -> Option<u8> {
    Some(match *table.get(index)? {
        0x00 => 0,
        0x01 => 1,
        0x0a => *table.get(index + 1)?,
        0x0b => u16::from_le_bytes([*table.get(index + 1)?, *table.get(index + 2)?]) as u8,
        0x0c => u32::from_le_bytes([
            *table.get(index + 1)?,
            *table.get(index + 2)?,
            *table.get(index + 3)?,
            *table.get(index + 4)?,
        ]) as u8,
        _ => return None,
    })
}

/// Extracts the PM1x SLP_TYP for S5 from the DSDT's `_S5` package.
/// The sleep type is platform-defined: ACPI only says the OS must read it from
/// the DSDT instead of assuming a value. This walks the AML far enough to find
/// `Name (_S5, Package (n) { <integer>, ... })` and decodes the first element.
pub fn s5_type(address: u64) -> Option<u8> {
    sleep_type(address, S5_NAME)
}

/// Reads the SLP_TYP of a `\_Sx_` package from the DSDT.
pub fn sleep_type(address: u64, name: [u8; 4]) -> Option<u8> {
    cover(address, HEADER_BYTES).ok()?;
    let mut header = [0u8; HEADER_BYTES];
    // SAFETY: The table header range was mapped above.
    unsafe { read(address, &mut header) };
    if header[..4] != DSDT_SIGNATURE {
        return None;
    }
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length < HEADER_BYTES || length > MAX_TABLE_BYTES {
        return None;
    }
    cover(address, length).ok()?;
    // SAFETY: Single-threaded boot; the scratch buffer is not aliased.
    let scratch = unsafe { &mut *(&raw mut SCRATCH) };
    // SAFETY: The full table range was mapped above and fits the buffer.
    unsafe { read(address, &mut scratch[..length]) };
    let table = &scratch[..length];
    let start = table
        .windows(name.len())
        .position(|window| window == name)?;
    let mut index = start + name.len();
    // A NameString may carry a scope suffix before the package opcode.
    while index < length && table[index] != 0x12 {
        index += 1;
    }
    index += 1;
    // Package opcode: PkgLength first (its leading byte says how many follow),
    // then the element count, then the first element.
    let leading = *table.get(index)?;
    index += usize::from(leading >> 6) + 1;
    index += 1;
    aml_integer(table, index)
}

/// `PNP0C0A` (control-method battery) as the packed EISA identifier AML emits,
/// little-endian, which is what `EisaId ("PNP0C0A")` becomes in the byte stream.
const BATTERY_EISAID: [u8; 4] = [0x41, 0xd0, 0x0c, 0x0a];
/// The same identifier written as a plain string literal, which some firmware
/// uses for `_HID`/`_CID` instead of `EisaId`.
const BATTERY_HID: &[u8] = b"PNP0C0A";

/// Reports whether the DSDT declares an ACPI battery device.
///
/// This is a presence probe over the raw AML: it looks for the battery `_HID`
/// in both encodings and deliberately does not evaluate `_STA`, `_BIF` or
/// `_BST`, because this kernel has no AML interpreter. A platform that has a
/// battery therefore reports `present=1 percent=unknown` rather than a charge
/// level this code cannot know.
pub fn has_battery(address: u64) -> bool {
    if cover(address, HEADER_BYTES).is_err() {
        return false;
    }
    let mut header = [0u8; HEADER_BYTES];
    // SAFETY: The header range was mapped by `cover` just above.
    unsafe { read(address, &mut header) };
    if header[..4] != DSDT_SIGNATURE {
        return false;
    }
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length < HEADER_BYTES || length > MAX_TABLE_BYTES {
        return false;
    }
    if cover(address, length).is_err() {
        return false;
    }
    // SAFETY: Single-threaded boot; the scratch buffer is not aliased.
    let scratch = unsafe { &mut *(&raw mut SCRATCH) };
    // SAFETY: The full table range was mapped above and fits the buffer.
    unsafe { read(address, &mut scratch[..length]) };
    let table = &scratch[..length];
    table
        .windows(BATTERY_EISAID.len())
        .any(|window| window == BATTERY_EISAID)
        || table
            .windows(BATTERY_HID.len())
            .any(|window| window == BATTERY_HID)
}
