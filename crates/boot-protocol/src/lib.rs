#![no_std]

use core::ops::Range;

pub const BOOT_MAGIC: u64 = u64::from_le_bytes(*b"VANTHEOR");
pub const BOOT_VERSION: u32 = 3;
pub const PAGE_SIZE: u64 = 4096;
pub const LOADER_CODE: u32 = 1;
pub const LOADER_DATA: u32 = 2;
pub const CONVENTIONAL_MEMORY: u32 = 7;
pub const DESCRIPTOR_PREFIX_SIZE: u64 = 40;

/// Pixel layout reported by the UEFI GOP mode.
pub const PIXEL_RGBX: u32 = 0;
pub const PIXEL_BGRX: u32 = 1;

/// Linear GOP framebuffer that the loader guarantees for the kernel lifetime.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Framebuffer {
    /// Physical base address; identity mapped by the kernel after takeover.
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Pixels per scan line, including any right-side padding.
    pub stride: u32,
    /// One of [`PIXEL_RGBX`] or [`PIXEL_BGRX`].
    pub pixel_format: u32,
}

impl Framebuffer {
    pub fn valid_layout(&self) -> bool {
        self.address != 0
            && self.width >= 320
            && self.height >= 240
            && self.stride >= self.width
            && matches!(self.pixel_format, PIXEL_RGBX | PIXEL_BGRX)
            && (self.stride as u64)
                .checked_mul(self.height as u64)
                .and_then(|pixels| pixels.checked_mul(4))
                .is_some()
    }

    /// Page-aligned physical span of the visible pixels.
    pub fn byte_span(&self) -> Option<core::ops::Range<u64>> {
        if !self.valid_layout() {
            return None;
        }
        let bytes = (self.stride as u64)
            .checked_mul(self.height as u64)?
            .checked_mul(4)?;
        let start = self.address & !(PAGE_SIZE - 1);
        let end = self.address.checked_add(bytes)?;
        Some(start..end.div_ceil(PAGE_SIZE) * PAGE_SIZE)
    }
}

/// Physical addresses in this ABI are also identity-mapped at kernel entry.
#[repr(C)]
pub struct BootInfo {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    pub memory_map: MemoryMap,
    pub kernel_start: u64,
    pub kernel_end: u64,
    pub stack_start: u64,
    pub stack_size: u64,
    pub framebuffer: Framebuffer,
    /// Physical address of the ACPI RSDP taken from the UEFI configuration
    /// table, or zero when the firmware does not publish one.
    pub acpi_rsdp: u64,
    /// `BOOT_FLAG_*` bits the loader derived from the boot medium.
    pub flags: u64,
}

/// The boot medium carried `\VANTHEOR\INSTALLER`: install on boot.
pub const BOOT_FLAG_INSTALLER: u64 = 1;
/// The firmware reported `SecureBoot=1`; the loader also signs the kernel.
pub const BOOT_FLAG_SECUREBOOT: u64 = 2;

#[repr(C)]
pub struct MemoryMap {
    pub address: u64,
    pub byte_len: u64,
    pub descriptor_size: u64,
    pub descriptor_version: u32,
    pub reserved: u32,
}

const _: () = {
    assert!(core::mem::size_of::<BootInfo>() == 120);
    assert!(core::mem::size_of::<MemoryMap>() == 32);
    assert!(core::mem::size_of::<Framebuffer>() == 24);
    assert!(core::mem::offset_of!(BootInfo, memory_map) == 16);
    assert!(core::mem::offset_of!(BootInfo, kernel_start) == 48);
    assert!(core::mem::offset_of!(BootInfo, stack_size) == 72);
    assert!(core::mem::offset_of!(BootInfo, framebuffer) == 80);
    assert!(core::mem::offset_of!(BootInfo, acpi_rsdp) == 104);
    assert!(core::mem::offset_of!(BootInfo, flags) == 112);
};

impl BootInfo {
    pub fn is_current(&self) -> bool {
        self.magic == BOOT_MAGIC
            && self.version == BOOT_VERSION
            && self.size as usize == core::mem::size_of::<Self>()
    }
}

impl MemoryMap {
    /// Checks the descriptor framing. Mapping and ownership come from the loader.
    pub fn valid_layout(&self) -> bool {
        self.address != 0
            && self.address % 8 == 0
            && self.byte_len <= isize::MAX as u64
            && self.address.checked_add(self.byte_len).is_some()
            && self.descriptor_version == 1
            && self.reserved == 0
            && self.descriptor_size >= DESCRIPTOR_PREFIX_SIZE
            && self.descriptor_size % 8 == 0
            && self.byte_len >= self.descriptor_size
            && self.byte_len % self.descriptor_size == 0
    }

    pub fn descriptors<'a>(
        &self,
        bytes: &'a [u8],
    ) -> Option<impl Iterator<Item = MemoryDescriptor> + Clone + 'a> {
        if !self.valid_layout() || self.byte_len != bytes.len() as u64 {
            return None;
        }
        Some(
            bytes
                .chunks_exact(self.descriptor_size as usize)
                .map(MemoryDescriptor::decode),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryDescriptor {
    pub kind: u32,
    pub physical_start: u64,
    pub page_count: u64,
    pub attributes: u64,
}

impl MemoryDescriptor {
    fn decode(bytes: &[u8]) -> Self {
        Self {
            kind: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            physical_start: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            page_count: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            attributes: u64::from_le_bytes(bytes[32..40].try_into().unwrap()),
        }
    }

    pub fn physical_range(self) -> Option<Range<u64>> {
        if self.page_count == 0 || self.physical_start % PAGE_SIZE != 0 {
            return None;
        }
        let end = self
            .physical_start
            .checked_add(self.page_count.checked_mul(PAGE_SIZE)?)?;
        Some(self.physical_start..end)
    }
}

/// Accepts adjacent descriptors of the requested kind, even in an unsorted map.
pub fn covers_range(
    range: Range<u64>,
    kind: u32,
    descriptors: impl Iterator<Item = MemoryDescriptor> + Clone,
) -> bool {
    if range.start >= range.end {
        return false;
    }
    let mut cursor = range.start;
    while cursor < range.end {
        let next = descriptors
            .clone()
            .filter(|descriptor| descriptor.kind == kind)
            .filter_map(MemoryDescriptor::physical_range)
            .filter(|entry| entry.contains(&cursor))
            .map(|entry| entry.end)
            .max();
        match next {
            Some(end) => cursor = end,
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_firmware_stride_larger_than_the_v1_prefix() {
        let mut bytes = [0xa5; 48];
        bytes[..4].copy_from_slice(&LOADER_DATA.to_le_bytes());
        bytes[8..16].copy_from_slice(&0x1000u64.to_le_bytes());
        bytes[24..32].copy_from_slice(&2u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&8u64.to_le_bytes());
        let map = MemoryMap {
            address: 0x4000,
            byte_len: 48,
            descriptor_size: 48,
            descriptor_version: 1,
            reserved: 0,
        };
        let decoded = map.descriptors(&bytes).unwrap().next().unwrap();
        assert_eq!(decoded.kind, LOADER_DATA);
        assert_eq!(decoded.physical_range(), Some(0x1000..0x3000));
        assert_eq!(decoded.attributes, 8);
        assert!(map.descriptors(&bytes[..40]).is_none());
        assert!(
            !MemoryMap {
                descriptor_size: 0,
                ..map
            }
            .valid_layout()
        );
    }

    #[test]
    fn coverage_rejects_holes_wrong_types_and_overflows() {
        let page = |physical_start, kind| MemoryDescriptor {
            kind,
            physical_start,
            page_count: 1,
            attributes: 0,
        };
        let descriptors = [page(0x2000, LOADER_DATA), page(0x1000, LOADER_DATA)];
        assert!(covers_range(
            0x1f00..0x2100,
            LOADER_DATA,
            descriptors.into_iter()
        ));
        assert!(!covers_range(
            0x1f00..0x3100,
            LOADER_DATA,
            descriptors.into_iter()
        ));
        assert!(!covers_range(
            0x1f00..0x2100,
            LOADER_CODE,
            descriptors.into_iter()
        ));
        assert_eq!(
            page(u64::MAX & !(PAGE_SIZE - 1), LOADER_DATA).physical_range(),
            None
        );
    }

    #[test]
    fn validates_framebuffer_layout_and_span() {
        let display = Framebuffer {
            address: 0xe000_0000,
            width: 1024,
            height: 768,
            stride: 1024,
            pixel_format: PIXEL_BGRX,
        };
        assert!(display.valid_layout());
        assert_eq!(display.byte_span(), Some(0xe000_0000..0xe030_0000));
        assert!(
            !Framebuffer {
                address: 0,
                ..display
            }
            .valid_layout()
        );
        assert!(
            !Framebuffer {
                stride: 512,
                ..display
            }
            .valid_layout()
        );
        assert!(
            !Framebuffer {
                pixel_format: 3,
                ..display
            }
            .valid_layout()
        );
        let unaligned = Framebuffer {
            address: 0xe000_0800,
            ..display
        };
        assert_eq!(unaligned.byte_span().unwrap().start, 0xe000_0000);
        assert_eq!(
            Framebuffer {
                width: 100,
                ..display
            }
            .byte_span(),
            None
        );
    }
}
