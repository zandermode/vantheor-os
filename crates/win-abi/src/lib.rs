//! Minimal, allocation-free PE32+ reader plus the Win32 constants VANTHEOR's
//! Windows compatibility subsystem understands.
//!
//! This crate only parses metadata: the kernel copies section bytes into its own
//! user pages, resolves the import table, and patches the IAT. It is `no_std`
//! for the kernel and unit-testable on the host.

#![cfg_attr(not(test), no_std)]

pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
pub const PE32_PLUS_MAGIC: u16 = 0x20b;
pub const DOS_HEADER_BYTES: usize = 0x40;
pub const COFF_HEADER_BYTES: usize = 20;
pub const OPTIONAL_HEADER_BYTES: usize = 240;
pub const SECTION_HEADER_BYTES: usize = 40;
pub const IMPORT_DESCRIPTOR_BYTES: usize = 20;
pub const PAGE_SIZE: u64 = 4096;
pub const MAX_SECTIONS: usize = 16;
pub const MAX_IMPORTS: usize = 32;
/// Largest image the compat window can host (2 MiB, one user window).
pub const MAX_IMAGE_BYTES: u64 = 2 << 20;
pub const IMAGE_DIRECTORY_ENTRY_IMPORT: usize = 1;
pub const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;

pub const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
pub const SCN_MEM_READ: u32 = 0x4000_0000;
pub const SCN_MEM_WRITE: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    TooShort,
    BadDosMagic,
    BadSignature,
    WrongMachine,
    NotPe32Plus,
    BadOptionalHeader,
    BadSectionTable,
    TooManySections,
    NoSections,
    SectionOutsideFile,
    SectionMisaligned,
    ImageTooLarge,
    EntryOutsideImage,
    BadImportDirectory,
    TooManyImports,
    BadImportName,
    ImportOutsideImage,
}

#[derive(Clone, Copy)]
pub struct Section {
    pub name: [u8; 8],
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

impl Section {
    pub fn name(&self) -> &str {
        let end = self
            .name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..end]).unwrap_or("?")
    }

    pub fn executable(&self) -> bool {
        self.characteristics & SCN_MEM_EXECUTE != 0
    }

    pub fn writable(&self) -> bool {
        self.characteristics & SCN_MEM_WRITE != 0
    }

    /// Bytes kept in memory: at least the raw data, rounded up to `FileAlignment`.
    pub fn memory_size(&self) -> u64 {
        let raw = self.raw_size as u64;
        let virtual_size = self.virtual_size as u64;
        if virtual_size > raw {
            virtual_size
        } else {
            raw
        }
    }
}

/// A parsed PE32+ image borrowing the original file bytes.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub image_base: u64,
    pub entry_rva: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub section_alignment: u32,
    pub file_alignment: u32,
    import_rva: u32,
    import_size: u32,
    bytes: &'a [u8],
    sections: [Section; MAX_SECTIONS],
    count: usize,
}

impl<'a> Image<'a> {
    pub fn sections(&self) -> &[Section] {
        &self.sections[..self.count]
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    pub fn entry_address(&self) -> u64 {
        self.image_base.wrapping_add(self.entry_rva as u64)
    }

    pub fn has_imports(&self) -> bool {
        self.import_rva != 0
    }

    /// Converts an RVA to a file offset. Header RVAs resolve inside the file header.
    pub fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        if rva < self.size_of_headers && (rva as usize) < self.bytes.len() {
            return Some(rva as usize);
        }
        for section in self.sections() {
            let start = section.virtual_address;
            let span = section.memory_size() as u32;
            if rva >= start && rva - start < span {
                let delta = (rva - start) as u64;
                if delta >= section.raw_size as u64 {
                    return None;
                }
                let offset = section.raw_offset as u64 + delta;
                if offset < self.bytes.len() as u64 {
                    return Some(offset as usize);
                }
                return None;
            }
        }
        None
    }

    pub fn section_data(&self, section: &Section) -> Option<&'a [u8]> {
        let start = section.raw_offset as usize;
        let end = start.checked_add(section.raw_size as usize)?;
        self.bytes.get(start..end)
    }

    /// Reads `length` bytes at `rva`, requiring the whole range inside one section.
    pub fn read_rva(&self, rva: u32, length: usize) -> Option<&'a [u8]> {
        let offset = self.rva_to_offset(rva)?;
        let end = offset.checked_add(length)?;
        self.bytes.get(offset..end)
    }

    /// True when the RVA is inside a section carrying the writable flag.
    pub fn writable_rva(&self, rva: u32) -> bool {
        self.sections().iter().any(|section| {
            section.writable()
                && rva >= section.virtual_address
                && (rva - section.virtual_address) < section.memory_size() as u32
        })
    }

    pub fn imports(&self) -> Imports<'a> {
        Imports {
            image: *self,
            descriptor: 0,
            thunk: 0,
            ilt: 0,
            iat: 0,
            dll: "",
            error: None,
        }
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset + 8)?;
    let mut value = [0u8; 8];
    value.copy_from_slice(slice);
    Some(u64::from_le_bytes(value))
}

/// Validates the PE32+ headers, section table, and import directory location.
pub fn parse(bytes: &[u8]) -> Result<Image<'_>, Error> {
    if bytes.len() < DOS_HEADER_BYTES {
        return Err(Error::TooShort);
    }
    if bytes[0..2] != *b"MZ" {
        return Err(Error::BadDosMagic);
    }
    let pe_offset = read_u32(bytes, 0x3c).ok_or(Error::BadDosMagic)? as usize;
    let coff = pe_offset.checked_add(4).ok_or(Error::BadSectionTable)?;
    let optional = coff
        .checked_add(COFF_HEADER_BYTES)
        .ok_or(Error::BadSectionTable)?;
    if bytes.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0") {
        return Err(Error::BadSignature);
    }
    if read_u16(bytes, coff).ok_or(Error::BadSignature)? != IMAGE_FILE_MACHINE_AMD64 {
        return Err(Error::WrongMachine);
    }
    let section_count = read_u16(bytes, coff + 2).ok_or(Error::BadSignature)? as usize;
    let optional_bytes = read_u16(bytes, coff + 16).ok_or(Error::BadSignature)? as usize;
    if optional_bytes != OPTIONAL_HEADER_BYTES {
        return Err(Error::BadOptionalHeader);
    }
    if section_count == 0 {
        return Err(Error::NoSections);
    }
    if section_count > MAX_SECTIONS {
        return Err(Error::TooManySections);
    }
    if read_u16(bytes, optional).ok_or(Error::BadOptionalHeader)? != PE32_PLUS_MAGIC {
        return Err(Error::NotPe32Plus);
    }
    let entry_rva = read_u32(bytes, optional + 16).ok_or(Error::BadOptionalHeader)?;
    let image_base = read_u64(bytes, optional + 24).ok_or(Error::BadOptionalHeader)?;
    let section_alignment = read_u32(bytes, optional + 32).ok_or(Error::BadOptionalHeader)?;
    let file_alignment = read_u32(bytes, optional + 36).ok_or(Error::BadOptionalHeader)?;
    let size_of_image = read_u32(bytes, optional + 56).ok_or(Error::BadOptionalHeader)?;
    let size_of_headers = read_u32(bytes, optional + 60).ok_or(Error::BadOptionalHeader)?;
    let directory_count = read_u32(bytes, optional + 108).ok_or(Error::BadOptionalHeader)? as usize;
    if section_alignment as u64 != PAGE_SIZE || file_alignment == 0 || file_alignment % 0x200 != 0 {
        return Err(Error::BadOptionalHeader);
    }
    if size_of_image as u64 > MAX_IMAGE_BYTES || size_of_headers as u64 > MAX_IMAGE_BYTES {
        return Err(Error::ImageTooLarge);
    }

    let mut import_rva = 0u32;
    let mut import_size = 0u32;
    if directory_count > IMAGE_DIRECTORY_ENTRY_IMPORT {
        let directory = optional + 112 + IMAGE_DIRECTORY_ENTRY_IMPORT * 8;
        import_rva = read_u32(bytes, directory).ok_or(Error::BadOptionalHeader)?;
        import_size = read_u32(bytes, directory + 4).ok_or(Error::BadOptionalHeader)?;
    }

    let table = optional
        .checked_add(optional_bytes)
        .ok_or(Error::BadSectionTable)?;
    let table_end = table
        .checked_add(section_count * SECTION_HEADER_BYTES)
        .ok_or(Error::BadSectionTable)?;
    if table_end > bytes.len() {
        return Err(Error::BadSectionTable);
    }

    let mut sections = [Section {
        name: [0; 8],
        virtual_address: 0,
        virtual_size: 0,
        raw_offset: 0,
        raw_size: 0,
        characteristics: 0,
    }; MAX_SECTIONS];
    for (index, section) in sections.iter_mut().enumerate().take(section_count) {
        let base = table + index * SECTION_HEADER_BYTES;
        let name_slice = bytes.get(base..base + 8).ok_or(Error::BadSectionTable)?;
        let mut name = [0u8; 8];
        name.copy_from_slice(name_slice);
        let virtual_size = read_u32(bytes, base + 8).ok_or(Error::BadSectionTable)?;
        let virtual_address = read_u32(bytes, base + 12).ok_or(Error::BadSectionTable)?;
        let raw_size = read_u32(bytes, base + 16).ok_or(Error::BadSectionTable)?;
        let raw_offset = read_u32(bytes, base + 20).ok_or(Error::BadSectionTable)?;
        let characteristics = read_u32(bytes, base + 36).ok_or(Error::BadSectionTable)?;
        if virtual_address as u64 % PAGE_SIZE != 0 {
            return Err(Error::SectionMisaligned);
        }
        let raw_end = raw_offset as u64 + raw_size as u64;
        if raw_size != 0 && raw_end > bytes.len() as u64 {
            return Err(Error::SectionOutsideFile);
        }
        let virtual_end = virtual_address as u64 + {
            let span = if virtual_size as u64 > raw_size as u64 {
                virtual_size as u64
            } else {
                raw_size as u64
            };
            span
        };
        if virtual_end > size_of_image as u64 {
            return Err(Error::ImageTooLarge);
        }
        *section = Section {
            name,
            virtual_address,
            virtual_size,
            raw_offset,
            raw_size,
            characteristics,
        };
    }

    let image = Image {
        image_base,
        entry_rva,
        size_of_image,
        size_of_headers,
        section_alignment,
        file_alignment,
        import_rva,
        import_size,
        bytes,
        sections,
        count: section_count,
    };

    if entry_rva == 0 {
        return Err(Error::EntryOutsideImage);
    }
    let entry_in_code = image
        .sections()
        .iter()
        .any(|section| section.executable() && image.contains(section, entry_rva));
    if !entry_in_code {
        return Err(Error::EntryOutsideImage);
    }
    if import_rva != 0 {
        if import_size < IMPORT_DESCRIPTOR_BYTES as u32
            || image.rva_to_offset(import_rva).is_none()
            || import_rva as u64 + import_size as u64 > size_of_image as u64
        {
            return Err(Error::BadImportDirectory);
        }
    }
    Ok(image)
}

impl Image<'_> {
    fn contains(&self, section: &Section, rva: u32) -> bool {
        rva >= section.virtual_address
            && ((rva - section.virtual_address) as u64) < section.memory_size()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Import<'a> {
    pub dll: &'a str,
    pub name: Option<&'a str>,
    pub ordinal: u16,
    pub iat_rva: u32,
}

/// Walks the import descriptors and their thunk arrays.
pub struct Imports<'a> {
    image: Image<'a>,
    descriptor: usize,
    thunk: usize,
    ilt: u32,
    iat: u32,
    dll: &'a str,
    error: Option<Error>,
}

impl<'a> Imports<'a> {
    pub fn error(&self) -> Option<Error> {
        self.error
    }

    fn fail(&mut self, error: Error) -> Option<Import<'a>> {
        self.error = Some(error);
        None
    }

    fn read_dll(&mut self, name_rva: u32) -> Result<&'a str, Error> {
        let mut length = 0usize;
        loop {
            let byte = *self
                .image
                .read_rva(name_rva.wrapping_add(length as u32), 1)
                .ok_or(Error::BadImportName)?
                .first()
                .ok_or(Error::BadImportName)?;
            if byte == 0 {
                break;
            }
            length += 1;
            if length > 64 {
                return Err(Error::BadImportName);
            }
        }
        let data = self
            .image
            .read_rva(name_rva, length)
            .ok_or(Error::BadImportName)?;
        core::str::from_utf8(data).map_err(|_| Error::BadImportName)
    }
}

impl<'a> Iterator for Imports<'a> {
    type Item = Import<'a>;

    fn next(&mut self) -> Option<Import<'a>> {
        if self.error.is_some() || !self.image.has_imports() {
            return None;
        }
        loop {
            if self.thunk == 0 {
                let base = match self.image.rva_to_offset(self.image.import_rva) {
                    Some(offset) => offset + self.descriptor * IMPORT_DESCRIPTOR_BYTES,
                    None => return self.fail(Error::BadImportDirectory),
                };
                let directory_end = match self.image.rva_to_offset(self.image.import_rva) {
                    Some(offset) => offset + self.image.import_size as usize,
                    None => return self.fail(Error::BadImportDirectory),
                };
                if base + IMPORT_DESCRIPTOR_BYTES > directory_end {
                    return None;
                }
                let descriptor = match self.image.bytes.get(base..base + IMPORT_DESCRIPTOR_BYTES) {
                    Some(slice) => slice,
                    None => return self.fail(Error::BadImportDirectory),
                };
                let ilt = u32::from_le_bytes([
                    descriptor[0],
                    descriptor[1],
                    descriptor[2],
                    descriptor[3],
                ]);
                let name_rva = u32::from_le_bytes([
                    descriptor[12],
                    descriptor[13],
                    descriptor[14],
                    descriptor[15],
                ]);
                let iat = u32::from_le_bytes([
                    descriptor[16],
                    descriptor[17],
                    descriptor[18],
                    descriptor[19],
                ]);
                if ilt == 0 && iat == 0 && name_rva == 0 {
                    return None;
                }
                self.descriptor += 1;
                if name_rva == 0 || iat == 0 {
                    return self.fail(Error::BadImportName);
                }
                self.ilt = ilt;
                self.iat = iat;
                self.dll = match self.read_dll(name_rva) {
                    Ok(name) => name,
                    Err(error) => return self.fail(error),
                };
            }

            if self.thunk >= MAX_IMPORTS {
                return self.fail(Error::TooManyImports);
            }
            let thunk_rva = match self.ilt.checked_add((self.thunk as u32).wrapping_mul(8)) {
                Some(rva) => rva,
                None => return self.fail(Error::ImportOutsideImage),
            };
            let entry = match self
                .image
                .read_rva(thunk_rva, 8)
                .map(|slice| u64::from_le_bytes(slice.try_into().unwrap_or([0; 8])))
            {
                Some(value) => value,
                None => return self.fail(Error::ImportOutsideImage),
            };
            if entry == 0 {
                self.thunk = 0;
                continue;
            }
            let iat_rva = self.iat.wrapping_add((self.thunk as u32).wrapping_mul(8));
            self.thunk += 1;
            if entry & (1 << 63) != 0 {
                return Some(Import {
                    dll: self.dll,
                    name: None,
                    ordinal: (entry & 0xffff) as u16,
                    iat_rva,
                });
            }
            let hint_rva = entry as u32;
            let name = match self.read_dll(hint_rva + 2) {
                Ok(name) => name,
                Err(error) => return self.fail(error),
            };
            return Some(Import {
                dll: self.dll,
                name: Some(name),
                ordinal: 0,
                iat_rva,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    const PE_OFFSET: usize = 0x40;
    const OPTIONAL: usize = PE_OFFSET + 4 + COFF_HEADER_BYTES;
    const SECTION_TABLE: usize = OPTIONAL + OPTIONAL_HEADER_BYTES;
    const IDATA_OFFSET: usize = 0x400;
    const IDATA_RVA: u32 = 0x2000;

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x800];
        bytes[0..2].copy_from_slice(b"MZ");
        write_u32(&mut bytes, 0x3c, PE_OFFSET as u32);
        bytes[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");
        write_u16(&mut bytes, PE_OFFSET + 4, IMAGE_FILE_MACHINE_AMD64);
        write_u16(&mut bytes, PE_OFFSET + 6, 2);
        write_u16(&mut bytes, PE_OFFSET + 20, OPTIONAL_HEADER_BYTES as u16);
        write_u16(&mut bytes, OPTIONAL, PE32_PLUS_MAGIC);
        write_u32(&mut bytes, OPTIONAL + 16, 0x1000);
        write_u64(&mut bytes, OPTIONAL + 24, 0x0000_0080_0000_0000);
        write_u32(&mut bytes, OPTIONAL + 32, PAGE_SIZE as u32);
        write_u32(&mut bytes, OPTIONAL + 36, 0x200);
        write_u32(&mut bytes, OPTIONAL + 56, 0x3000);
        write_u32(&mut bytes, OPTIONAL + 60, 0x200);
        write_u16(&mut bytes, OPTIONAL + 68, IMAGE_SUBSYSTEM_WINDOWS_CUI);
        write_u32(&mut bytes, OPTIONAL + 108, 16);
        let import_directory = OPTIONAL + 112 + IMAGE_DIRECTORY_ENTRY_IMPORT * 8;
        write_u32(&mut bytes, import_directory, IDATA_RVA);
        write_u32(
            &mut bytes,
            import_directory + 4,
            IMPORT_DESCRIPTOR_BYTES as u32,
        );

        let text = SECTION_TABLE;
        bytes[text..text + 8].copy_from_slice(b".text\0\0\0");
        write_u32(&mut bytes, text + 8, 0x100);
        write_u32(&mut bytes, text + 12, 0x1000);
        write_u32(&mut bytes, text + 16, 0x200);
        write_u32(&mut bytes, text + 20, 0x200);
        write_u32(
            &mut bytes,
            text + 36,
            SCN_MEM_EXECUTE | SCN_MEM_READ | 0x0000_0020,
        );

        let idata = SECTION_TABLE + SECTION_HEADER_BYTES;
        bytes[idata..idata + 8].copy_from_slice(b".idata\0\0");
        write_u32(&mut bytes, idata + 8, 0x100);
        write_u32(&mut bytes, idata + 12, IDATA_RVA);
        write_u32(&mut bytes, idata + 16, 0x200);
        write_u32(&mut bytes, idata + 20, IDATA_OFFSET as u32);
        write_u32(
            &mut bytes,
            idata + 36,
            SCN_MEM_WRITE | SCN_MEM_READ | 0x0000_0040,
        );

        // Import descriptor: ILT=0x2030, Name=0x2070, IAT=0x2050.
        write_u32(&mut bytes, IDATA_OFFSET, 0x2030);
        write_u32(&mut bytes, IDATA_OFFSET + 12, 0x2070);
        write_u32(&mut bytes, IDATA_OFFSET + 16, 0x2050);
        // Thunks: WriteFile, ExitProcess, ordinal 5. Each name is preceded by a
        // two-byte hint at 0x2080/0x208c, so the string starts at +2.
        for (index, value) in [0x2080u64, 0x208c, 0x8000_0000_0000_0005]
            .into_iter()
            .enumerate()
        {
            write_u64(&mut bytes, IDATA_OFFSET + 0x30 + index * 8, value);
            write_u64(&mut bytes, IDATA_OFFSET + 0x50 + index * 8, value);
        }
        bytes[IDATA_OFFSET + 0x70..IDATA_OFFSET + 0x70 + 13].copy_from_slice(b"KERNEL32.dll\0");
        bytes[IDATA_OFFSET + 0x82..IDATA_OFFSET + 0x82 + 10].copy_from_slice(b"WriteFile\0");
        bytes[IDATA_OFFSET + 0x8e..IDATA_OFFSET + 0x8e + 12].copy_from_slice(b"ExitProcess\0");
        bytes
    }

    #[test]
    fn parses_headers_and_sections() {
        let bytes = fixture();
        let image = parse(&bytes).expect("fixture parses");
        assert_eq!(image.image_base, 0x0000_0080_0000_0000);
        assert_eq!(image.entry_address(), 0x0000_0080_0000_1000);
        assert_eq!(image.sections().len(), 2);
        assert_eq!(image.sections()[0].name(), ".text");
        assert!(image.sections()[0].executable());
        assert!(!image.sections()[0].writable());
        assert_eq!(image.sections()[1].name(), ".idata");
        assert!(image.sections()[1].writable());
        assert_eq!(image.rva_to_offset(0x1000), Some(0x200));
        assert_eq!(
            image.read_rva(0x2070, 12).map(|s| &s[..11]),
            Some(&b"KERNEL32.dl"[..])
        );
    }

    #[test]
    fn iterates_imports() {
        let bytes = fixture();
        let image = parse(&bytes).expect("fixture parses");
        let imports: Vec<_> = image.imports().collect();
        assert_eq!(imports.len(), 3);
        assert_eq!(imports[0].dll, "KERNEL32.dll");
        assert_eq!(imports[0].name, Some("WriteFile"));
        assert_eq!(imports[0].iat_rva, 0x2050);
        assert_eq!(imports[1].name, Some("ExitProcess"));
        assert_eq!(imports[1].iat_rva, 0x2058);
        assert_eq!(imports[2].name, None);
        assert_eq!(imports[2].ordinal, 5);
        assert_eq!(imports[2].iat_rva, 0x2060);
    }

    #[test]
    fn rejects_bad_dos_magic() {
        let mut bytes = fixture();
        bytes[0] = b'Z';
        assert_eq!(parse(&bytes).err(), Some(Error::BadDosMagic));
    }

    #[test]
    fn rejects_wrong_machine() {
        let mut bytes = fixture();
        write_u16(&mut bytes, PE_OFFSET + 4, 0x14c);
        assert_eq!(parse(&bytes).err(), Some(Error::WrongMachine));
    }

    #[test]
    fn rejects_entry_outside_code() {
        let mut bytes = fixture();
        write_u32(&mut bytes, OPTIONAL + 16, 0x2000);
        assert_eq!(parse(&bytes).err(), Some(Error::EntryOutsideImage));
    }

    #[test]
    fn rejects_missing_import_directory() {
        let mut bytes = fixture();
        write_u32(
            &mut bytes,
            OPTIONAL + 112 + IMAGE_DIRECTORY_ENTRY_IMPORT * 8,
            0x8000,
        );
        assert_eq!(parse(&bytes).err(), Some(Error::BadImportDirectory));
    }

    #[test]
    fn rejects_bad_import_name() {
        let mut bytes = fixture();
        // Point the second ILT entry at an RVA outside the .idata section.
        write_u64(&mut bytes, IDATA_OFFSET + 0x38, 0x2400);
        let image = parse(&bytes).expect("headers still parse");
        let mut imports = image.imports();
        assert_eq!(
            imports.next().map(|import| import.name),
            Some(Some("WriteFile"))
        );
        assert!(imports.next().is_none());
        assert_eq!(imports.error(), Some(Error::BadImportName));
    }
}
