//! Pure firmware and device-table decoding shared by the kernel and host tests.
//!
//! Only `core` is used so the crate builds for `x86_64-unknown-none` and for the
//! host test target. Hardware access (port I/O, MMIO) stays in the kernel.

#![cfg_attr(not(test), no_std)]

pub mod msi;

/// ACPI RSDP signature, including the trailing space.
pub const RSDP_SIGNATURE: [u8; 8] = *b"RSD PTR ";
/// Minimum size of an ACPI 1.0 RSDP.
pub const RSDP_V1_BYTES: usize = 20;
/// Minimum size of an ACPI 2.0+ RSDP, which adds the XSDT pointer.
pub const RSDP_V2_BYTES: usize = 36;
/// Bytes in an ATA IDENTIFY DEVICE response.
pub const IDENTIFY_BYTES: usize = 512;
/// Common ACPI table header size.
pub const HEADER_BYTES: usize = 36;
/// Bytes before the first MADT entry: the common header plus the local APIC
/// address and the platform interrupt-model flags.
pub const MADT_ENTRIES_OFFSET: usize = HEADER_BYTES + 8;
/// Multiple APIC Description Table signature.
pub const MADT_SIGNATURE: [u8; 4] = *b"APIC";
/// Upper bound accepted for any ACPI table.
pub const MAX_TABLE_BYTES: usize = 64 * 1024;
/// Interrupt source overrides kept by [`Madt`].
pub const MAX_OVERRIDES: usize = 8;
/// Enabled processor local APIC entries kept by [`Madt`].
pub const MAX_CPUS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    TooShort,
    BadSignature,
    BadChecksum,
    /// The table is the right size but one entry descriptor is malformed.
    BadEntry,
}

/// Decoded ACPI Root System Description Pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rsdp {
    pub revision: u8,
    pub oem_id: [u8; 6],
    pub rsdt_address: u32,
    pub xsdt_address: u64,
}

impl Rsdp {
    /// True when the firmware supplied a 64-bit XSDT pointer.
    pub fn uses_xsdt(&self) -> bool {
        self.revision >= 2 && self.xsdt_address != 0
    }

    /// Address of the table root: XSDT when present, RSDT otherwise.
    pub fn table_address(&self) -> u64 {
        if self.uses_xsdt() {
            self.xsdt_address
        } else {
            u64::from(self.rsdt_address)
        }
    }
}

/// Wrapping byte sum; a valid ACPI table sums to zero.
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))
}

/// Validates and decodes an RSDP image captured from firmware memory.
pub fn parse_rsdp(bytes: &[u8]) -> Result<Rsdp, Error> {
    if bytes.len() < RSDP_V1_BYTES {
        return Err(Error::TooShort);
    }
    if bytes[..8] != RSDP_SIGNATURE {
        return Err(Error::BadSignature);
    }
    if checksum(&bytes[..RSDP_V1_BYTES]) != 0 {
        return Err(Error::BadChecksum);
    }
    let revision = bytes[15];
    let mut oem_id = [0u8; 6];
    oem_id.copy_from_slice(&bytes[9..15]);
    let rsdt_address = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let mut xsdt_address = 0u64;
    if revision >= 2 {
        if bytes.len() < RSDP_V2_BYTES {
            return Err(Error::TooShort);
        }
        let length = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
        if length < RSDP_V2_BYTES || length > bytes.len() {
            return Err(Error::TooShort);
        }
        if checksum(&bytes[..length]) != 0 {
            return Err(Error::BadChecksum);
        }
        xsdt_address = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);
    }
    Ok(Rsdp {
        revision,
        oem_id,
        rsdt_address,
        xsdt_address,
    })
}

/// One I/O APIC described by the MADT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoApic {
    pub id: u8,
    pub address: u32,
    pub gsi_base: u32,
}

/// One ISA interrupt remapping entry from the MADT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceOverride {
    pub bus: u8,
    /// ISA interrupt line the firmware actually wires the device to.
    pub source: u8,
    pub gsi: u32,
    /// MPS INTI flags: bits 0-1 polarity, bits 2-3 trigger mode.
    pub flags: u16,
}

impl SourceOverride {
    /// True when the line is wired active-low (MPS polarity 11b).
    pub fn active_low(&self) -> bool {
        self.flags & 0b11 == 0b11
    }

    /// True when the line is level-triggered (MPS trigger mode 11b).
    pub fn level_triggered(&self) -> bool {
        (self.flags >> 2) & 0b11 == 0b11
    }
}

/// Decoded Multiple APIC Description Table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Madt {
    /// Enabled processor local APIC entries.
    pub cpus: u16,
    /// APIC identifiers of those entries, in table order.
    pub lapics: [u8; MAX_CPUS],
    pub lapic_count: usize,
    /// First I/O APIC, which is where the BSP routes legacy IRQs.
    pub ioapic: Option<IoApic>,
    pub overrides: [SourceOverride; MAX_OVERRIDES],
    pub override_count: usize,
}

impl Madt {
    /// APIC identifiers of the enabled processors, in table order.
    pub fn lapic_ids(&self) -> &[u8] {
        &self.lapics[..self.lapic_count]
    }
    /// Global system interrupt that carries legacy ISA `irq`.
    ///
    /// Firmware normally wires ISA IRQ0 to GSI 2 (the 8254 timer sits there and
    /// the RTC takes GSI 8), so an identity mapping is wrong on every PC.
    pub fn isa_gsi(&self, irq: u8) -> u32 {
        self.override_for(irq)
            .map_or(u32::from(irq), |entry| entry.gsi)
    }

    /// Override entry that rewires `irq`, if the firmware published one.
    pub fn override_for(&self, irq: u8) -> Option<&SourceOverride> {
        self.overrides[..self.override_count]
            .iter()
            .find(|entry| entry.bus == 0 && entry.source == irq)
    }
}

/// Validates and decodes an MADT image captured from firmware memory.
pub fn parse_madt(bytes: &[u8]) -> Result<Madt, Error> {
    if bytes.len() < HEADER_BYTES {
        return Err(Error::TooShort);
    }
    if bytes[..4] != MADT_SIGNATURE {
        return Err(Error::BadSignature);
    }
    let length = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if length < MADT_ENTRIES_OFFSET || length > bytes.len() || length > MAX_TABLE_BYTES {
        return Err(Error::TooShort);
    }
    if checksum(&bytes[..length]) != 0 {
        return Err(Error::BadChecksum);
    }

    let mut madt = Madt {
        cpus: 0,
        lapics: [0; MAX_CPUS],
        lapic_count: 0,
        ioapic: None,
        overrides: [SourceOverride {
            bus: 0,
            source: 0,
            gsi: 0,
            flags: 0,
        }; MAX_OVERRIDES],
        override_count: 0,
    };
    let mut offset = MADT_ENTRIES_OFFSET;
    while offset + 2 <= length {
        let kind = bytes[offset];
        let entry_length = bytes[offset + 1] as usize;
        if entry_length == 0 {
            // Firmware sometimes leaves zero padding after the last entry.
            break;
        }
        if entry_length < 2 || offset + entry_length > length {
            return Err(Error::BadEntry);
        }
        let entry = &bytes[offset..offset + entry_length];
        match (kind, entry_length) {
            // Processor Local APIC: ACPI ID, APIC ID, flags.
            (0, len) if len >= 8 && entry[4] & 1 != 0 => {
                madt.cpus = madt.cpus.saturating_add(1);
                if madt.lapic_count < MAX_CPUS {
                    madt.lapics[madt.lapic_count] = entry[3];
                    madt.lapic_count += 1;
                }
            }
            // I/O APIC: ID, reserved, 32-bit address, 32-bit GSI base.
            (1, len) if len >= 12 && madt.ioapic.is_none() => {
                madt.ioapic = Some(IoApic {
                    id: entry[2],
                    address: u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]),
                    gsi_base: u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]),
                });
            }
            // Interrupt Source Override: bus, source, GSI, flags.
            (2, len) if len >= 10 && madt.override_count < MAX_OVERRIDES => {
                madt.overrides[madt.override_count] = SourceOverride {
                    bus: entry[2],
                    source: entry[3],
                    gsi: u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]),
                    flags: u16::from_le_bytes([entry[8], entry[9]]),
                };
                madt.override_count += 1;
            }
            _ => {}
        }
        offset += entry_length;
    }
    Ok(madt)
}

fn identify_word(data: &[u8], index: usize) -> Option<u16> {
    let offset = index * 2;
    let pair = data.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([pair[0], pair[1]]))
}

fn ata_text(data: &[u8], first_word: usize, word_count: usize, out: &mut [u8]) {
    for word in 0..word_count {
        let Some(value) = identify_word(data, first_word + word) else {
            return;
        };
        // ATA stores text big-endian inside each little-endian word.
        out[word * 2] = (value >> 8) as u8;
        out[word * 2 + 1] = value as u8;
    }
}

fn trim(mut text: &[u8]) -> &[u8] {
    while let [rest @ .., last] = text {
        if *last == 0 || *last == b' ' {
            text = rest;
        } else {
            break;
        }
    }
    text
}

/// Model string from words 27..47 of an IDENTIFY DEVICE response.
pub fn identify_model(data: &[u8]) -> Option<[u8; 40]> {
    if data.len() < IDENTIFY_BYTES {
        return None;
    }
    let mut raw = [0u8; 40];
    ata_text(data, 27, 20, &mut raw);
    let text = trim(&raw);
    let mut model = [0u8; 40];
    model[..text.len()].copy_from_slice(text);
    Some(model)
}

/// Capacity in 512-byte sectors, preferring the 48-bit fields.
pub fn identify_sectors(data: &[u8]) -> Option<u64> {
    if data.len() < IDENTIFY_BYTES {
        return None;
    }
    let lba48 = (u64::from(identify_word(data, 100)?))
        | (u64::from(identify_word(data, 101)?) << 16)
        | (u64::from(identify_word(data, 102)?) << 32)
        | (u64::from(identify_word(data, 103)?) << 48);
    if lba48 != 0 {
        return Some(lba48);
    }
    let lba28 = (u64::from(identify_word(data, 60)?)) | (u64::from(identify_word(data, 61)?) << 16);
    (lba28 != 0).then_some(lba28)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rsdp_fixture(revision: u8, xsdt: u64) -> [u8; 36] {
        let mut bytes = [0u8; 36];
        bytes[..8].copy_from_slice(&RSDP_SIGNATURE);
        bytes[9..15].copy_from_slice(b"VTHRPC");
        bytes[15] = revision;
        bytes[16..20].copy_from_slice(&0x1000u32.to_le_bytes());
        // The ACPI 1.0 checksum at offset 8 covers the first 20 bytes.
        let v1_sum = checksum(&bytes[..20]);
        bytes[8] = 0u8.wrapping_sub(v1_sum);
        if revision >= 2 {
            bytes[20..24].copy_from_slice(&36u32.to_le_bytes());
            bytes[24..32].copy_from_slice(&xsdt.to_le_bytes());
            let sum = checksum(&bytes);
            bytes[32] = 0u8.wrapping_sub(sum);
        }
        bytes
    }

    fn identify_fixture(model: &str, sectors_lba48: u64, sectors_lba28: u16) -> [u8; 512] {
        let mut data = [0u8; 512];
        let padded = format_word(model);
        for (index, chunk) in padded.chunks(2).enumerate() {
            let word = u16::from_be_bytes([chunk[0], chunk[1]]);
            let offset = (27 + index) * 2;
            data[offset..offset + 2].copy_from_slice(&word.to_le_bytes());
        }
        for index in 0..4 {
            let value = ((sectors_lba48 >> (index * 16)) & 0xffff) as u16;
            let offset = (100 + index) * 2;
            data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        let offset = 60 * 2;
        data[offset..offset + 2].copy_from_slice(&sectors_lba28.to_le_bytes());
        data
    }

    fn format_word(text: &str) -> Vec<u8> {
        let mut bytes = text.as_bytes().to_vec();
        while bytes.len() < 40 {
            bytes.push(b' ');
        }
        bytes
    }

    #[test]
    fn parses_acpi_2_rsdp_and_xsdt() {
        let bytes = rsdp_fixture(2, 0x0000_0000_1234_5000);
        let rsdp = parse_rsdp(&bytes).expect("valid RSDP");
        assert_eq!(rsdp.revision, 2);
        assert_eq!(&rsdp.oem_id, b"VTHRPC");
        assert_eq!(rsdp.xsdt_address, 0x1234_5000);
        assert!(rsdp.uses_xsdt());
        assert_eq!(rsdp.table_address(), 0x1234_5000);
    }

    #[test]
    fn acpi_1_rsdp_uses_rsdt() {
        let bytes = rsdp_fixture(0, 0);
        let rsdp = parse_rsdp(&bytes).expect("valid RSDP");
        assert!(!rsdp.uses_xsdt());
        assert_eq!(rsdp.table_address(), 0x1000);
    }

    #[test]
    fn rejects_bad_rsdp_checksum() {
        let mut bytes = rsdp_fixture(2, 0x1234_5000);
        bytes[32] ^= 0xff;
        assert_eq!(parse_rsdp(&bytes), Err(Error::BadChecksum));
    }

    #[test]
    fn rejects_short_or_misnamed_rsdp() {
        assert_eq!(parse_rsdp(&[0u8; 8]), Err(Error::TooShort));
        let mut bytes = rsdp_fixture(2, 1);
        bytes[0] = b'X';
        assert_eq!(parse_rsdp(&bytes), Err(Error::BadSignature));
    }

    #[test]
    fn decodes_identify_model_and_lba48() {
        let data = identify_fixture("VANTHEOR VDISK", 0x0000_0001_2345_6789, 0x1234);
        let model = identify_model(&data).expect("model");
        assert_eq!(trim(&model), b"VANTHEOR VDISK");
        assert_eq!(identify_sectors(&data), Some(0x1_2345_6789));
    }

    #[test]
    fn decodes_identify_lba28_fallback() {
        let data = identify_fixture("", 0, 0x4321);
        assert_eq!(identify_sectors(&data), Some(0x4321));
    }

    fn madt_fixture() -> std::vec::Vec<u8> {
        // Header + local APIC address/flags + two local APICs + one I/O APIC +
        // two source overrides.
        let mut bytes = std::vec![0u8; MADT_ENTRIES_OFFSET + 8 + 8 + 12 + 10 + 10];
        bytes[..4].copy_from_slice(&MADT_SIGNATURE);
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes[8] = 1; // revision
        bytes[36..40].copy_from_slice(&0xfee0_0000u32.to_le_bytes());
        bytes[40..44].copy_from_slice(&1u32.to_le_bytes());
        let mut offset = MADT_ENTRIES_OFFSET;
        for (acpi_id, apic_id) in [(0u8, 0u8), (1, 1)] {
            bytes[offset] = 0; // local APIC entry
            bytes[offset + 1] = 8;
            bytes[offset + 2] = acpi_id;
            bytes[offset + 3] = apic_id;
            bytes[offset + 4..offset + 8].copy_from_slice(&1u32.to_le_bytes()); // enabled
            offset += 8;
        }
        bytes[offset] = 1; // I/O APIC entry
        bytes[offset + 1] = 12;
        bytes[offset + 2] = 0; // I/O APIC id
        bytes[offset + 4..offset + 8].copy_from_slice(&0xfec0_0000u32.to_le_bytes());
        bytes[offset + 8..offset + 12].copy_from_slice(&0u32.to_le_bytes());
        offset += 12;
        for (source, gsi) in [(0u8, 2u32), (9, 9)] {
            bytes[offset] = 2; // interrupt source override
            bytes[offset + 1] = 10;
            bytes[offset + 2] = 0; // ISA bus
            bytes[offset + 3] = source;
            bytes[offset + 4..offset + 8].copy_from_slice(&gsi.to_le_bytes());
            offset += 10;
        }
        let sum = checksum(&bytes);
        bytes[9] = 0u8.wrapping_sub(sum);
        bytes
    }

    #[test]
    fn parses_madt_cpus_ioapic_and_overrides() {
        let madt = parse_madt(&madt_fixture()).expect("valid MADT");
        assert_eq!(madt.cpus, 2);
        assert_eq!(madt.lapic_ids(), [0, 1]);
        let ioapic = madt.ioapic.expect("I/O APIC entry");
        assert_eq!(ioapic.address, 0xfec0_0000);
        assert_eq!(ioapic.gsi_base, 0);
        assert_eq!(madt.override_count, 2);
        assert_eq!(madt.isa_gsi(0), 2);
        assert_eq!(madt.isa_gsi(1), 1);
        assert_eq!(madt.isa_gsi(12), 12);
        assert!(madt.override_for(0).is_some());
    }

    #[test]
    fn skips_disabled_local_apics() {
        // The second processor is present but disabled, as firmware publishes
        // it when a core is fused off; only the enabled id may be advertised.
        let mut bytes = madt_fixture();
        let second = MADT_ENTRIES_OFFSET + 8;
        bytes[second + 4..second + 8].copy_from_slice(&0u32.to_le_bytes());
        // The stored checksum byte is part of the sum, so clear it first.
        bytes[9] = 0;
        let sum = checksum(&bytes);
        bytes[9] = 0u8.wrapping_sub(sum);
        let madt = parse_madt(&bytes).expect("valid MADT");
        assert_eq!(madt.cpus, 1);
        assert_eq!(madt.lapic_ids(), [0]);
    }

    #[test]
    fn rejects_broken_madt_images() {
        assert_eq!(parse_madt(&[0u8; 16]), Err(Error::TooShort));
        let mut bad_signature = madt_fixture();
        bad_signature[0] = b'X';
        assert_eq!(parse_madt(&bad_signature), Err(Error::BadSignature));
        let mut bad_checksum = madt_fixture();
        bad_checksum[9] ^= 0xff;
        assert_eq!(parse_madt(&bad_checksum), Err(Error::BadChecksum));
        let mut truncated = madt_fixture();
        // Drop the final override entry completely: the table stays valid.
        truncated.truncate(truncated.len() - 10);
        let length = (truncated.len() as u32).to_le_bytes();
        truncated[4..8].copy_from_slice(&length);
        truncated[9] = 0;
        let sum = checksum(&truncated);
        truncated[9] = 0u8.wrapping_sub(sum);
        let madt = parse_madt(&truncated).expect("table without the last override");
        assert_eq!(madt.override_count, 1);
        // A half entry is rejected instead of being ignored.
        let mut torn = madt_fixture();
        torn.truncate(torn.len() - 4);
        let length = (torn.len() as u32).to_le_bytes();
        torn[4..8].copy_from_slice(&length);
        torn[9] = 0;
        let sum = checksum(&torn);
        torn[9] = 0u8.wrapping_sub(sum);
        assert_eq!(parse_madt(&torn), Err(Error::BadEntry));
    }
}
