//! PCI MSI capability decoding and message composition.
//!
//! A function that exposes the Message Signalled Interrupt capability is
//! programmed by storing one message address and one message data word; the
//! interrupt then reaches a local APIC directly, with no INTx line and therefore
//! no firmware interrupt-link programming involved. That is the only routing an
//! EFI-era firmware offers for a function whose configuration space still holds
//! an unassigned interrupt line.
//!
//! Only `core` is used and nothing here touches hardware, so the same decoding
//! runs on the host tests and inside the kernel.

use crate::Error;

/// Capability ID of the MSI structure.
pub const MSI_CAP_ID: u8 = 0x05;
/// Largest configuration-space span of one capability: a 64-bit address plus
/// per-vector mask and pending registers.
pub const MSI_MAX_BYTES: usize = 24;
/// Base of the local APIC message window every MSI address names.
pub const MSI_ADDRESS_BASE: u32 = 0xfee0_0000;
/// Offset of the address, data and mask registers inside the structure.
const ADDRESS_LOW: usize = 4;

/// Decoded MSI capability structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Msi {
    /// Configuration offset the structure starts at.
    pub offset: u8,
    /// Message control register (`offset + 2`), as the function currently holds it.
    pub control: u16,
    /// Message address the function currently holds.
    pub address: u64,
    /// Message data the function currently holds.
    pub data: u16,
}

impl Msi {
    /// True when the structure carries a full 64-bit message address.
    pub fn wide_address(&self) -> bool {
        self.control & 0x0080 != 0
    }

    /// True when the function can mask individual messages.
    pub fn per_vector_mask(&self) -> bool {
        self.control & 0x0100 != 0
    }

    /// True when the function already delivers messages.
    pub fn enabled(&self) -> bool {
        self.control & 0x0001 != 0
    }

    /// Configuration offset of the message data word.
    pub fn data_offset(&self) -> u8 {
        self.offset + if self.wide_address() { 12 } else { 8 }
    }

    /// Configuration offset of the per-vector mask dword, when one exists.
    pub fn mask_offset(&self) -> Option<u8> {
        let present = self.per_vector_mask();
        present.then(|| self.offset + if self.wide_address() { 16 } else { 12 })
    }
}

/// Decodes the capability structure that starts at `offset` from `cap`, whose
/// bytes are the configuration window beginning at that same offset.
pub fn parse(offset: u8, cap: &[u8]) -> Result<Msi, Error> {
    if cap.len() < ADDRESS_LOW + 4 {
        return Err(Error::TooShort);
    }
    if cap[0] != MSI_CAP_ID {
        return Err(Error::BadSignature);
    }
    let control = u16::from_le_bytes([cap[2], cap[3]]);
    let low = u32::from_le_bytes([cap[4], cap[5], cap[6], cap[7]]);
    let wide = control & 0x0080 != 0;
    let high = if wide {
        if cap.len() < 12 {
            return Err(Error::TooShort);
        }
        u32::from_le_bytes([cap[8], cap[9], cap[10], cap[11]])
    } else {
        0
    };
    let data_at = if wide { 12 } else { 8 };
    if cap.len() < data_at + 2 {
        // A truncated structure is not usable; report it instead of guessing.
        return Err(Error::TooShort);
    }
    let data = u16::from_le_bytes([cap[data_at], cap[data_at + 1]]);
    Ok(Msi {
        offset,
        control,
        address: u64::from(low) | (u64::from(high) << 32),
        data,
    })
}

/// Message address that delivers to one local APIC: the fixed window plus the
/// destination id in bits 12..20.
pub fn message_address(apic_id: u8) -> u64 {
    u64::from(MSI_ADDRESS_BASE | (u32::from(apic_id) << 12))
}

/// Message data for one vector: fixed delivery, physical destination, edge
/// triggered, so the whole word is the vector number.
pub fn message_data(vector: u8) -> u16 {
    u16::from(vector)
}

/// Message control value that enables delivery with every message routed to the
/// one address/data pair.
///
/// The "multiple message enable" field is cleared because VANTHEOR gives the
/// function a single vector; leaving it at whatever firmware wrote could make
/// the device expect more message slots than are programmed.
pub fn enabling_control(control: u16) -> u16 {
    (control & !0x000e) | 0x0001
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capability(control: u16, address: u64, data: u16) -> [u8; MSI_MAX_BYTES] {
        let mut bytes = [0u8; MSI_MAX_BYTES];
        bytes[0] = MSI_CAP_ID;
        bytes[1] = 0x60;
        bytes[2..4].copy_from_slice(&control.to_le_bytes());
        bytes[4..8].copy_from_slice(&(address as u32).to_le_bytes());
        let data_at = if control & 0x0080 != 0 { 12 } else { 8 };
        if control & 0x0080 != 0 {
            bytes[8..12].copy_from_slice(&((address >> 32) as u32).to_le_bytes());
        }
        bytes[data_at..data_at + 2].copy_from_slice(&data.to_le_bytes());
        bytes
    }

    #[test]
    fn decodes_a_wide_masked_capability() {
        let bytes = capability(0x0180, 0xfee0_3000, 0x2f);
        let msi = parse(0x48, &bytes).expect("valid capability");
        assert_eq!(msi.offset, 0x48);
        assert!(msi.wide_address());
        assert!(msi.per_vector_mask());
        assert!(!msi.enabled());
        assert_eq!(msi.address, 0xfee0_3000);
        assert_eq!(msi.data, 0x2f);
        assert_eq!(msi.data_offset(), 0x54);
        assert_eq!(msi.mask_offset(), Some(0x58));
    }

    #[test]
    fn decodes_a_narrow_capability() {
        let bytes = capability(0x0000, 0xfee0_0000, 0x21);
        let msi = parse(0x40, &bytes).expect("valid capability");
        assert!(!msi.wide_address());
        assert!(!msi.per_vector_mask());
        assert_eq!(msi.data_offset(), 0x48);
        assert_eq!(msi.mask_offset(), None);
        assert_eq!(msi.address, 0xfee0_0000);
    }

    #[test]
    fn rejects_a_foreign_or_truncated_structure() {
        let bytes = capability(0x0080, 0xfee0_0000, 0x2f);
        let mut foreign = bytes;
        foreign[0] = 0x11;
        assert_eq!(parse(0x40, &foreign), Err(Error::BadSignature));
        assert_eq!(parse(0x40, &bytes[..6]), Err(Error::TooShort));
        assert_eq!(parse(0x40, &bytes[..10]), Err(Error::TooShort));
    }

    #[test]
    fn composes_a_message_for_a_destination_and_vector() {
        assert_eq!(message_address(0), 0xfee0_0000);
        assert_eq!(message_address(3), 0xfee0_3000);
        assert_eq!(message_address(0xff), 0xfeef_f000);
        assert_eq!(message_data(47), 47);
    }

    #[test]
    fn enabling_control_keeps_capabilities_and_clears_the_message_count() {
        assert_eq!(enabling_control(0x0080), 0x0081);
        assert_eq!(enabling_control(0x0180), 0x0181);
        // A firmware-chosen message count is replaced by the single message
        // this kernel programs.
        assert_eq!(enabling_control(0x008e), 0x0081);
    }
}
