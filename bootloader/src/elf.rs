const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
const MAX_PROGRAM_HEADERS: usize = 32;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_TLS: u32 = 7;
const PF_EXECUTE: u32 = 1;
const PF_WRITE: u32 = 2;

pub const PAGE_SIZE: usize = 4096;
pub const KERNEL_BASE: u64 = 0x0200_0000;
pub const KERNEL_MAX_SPAN: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidHeader,
    InvalidProgramTable,
    UnsupportedProgramHeader,
    InvalidSegment,
    OverlappingSegments,
    InvalidEntry,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Segment {
    pub address: u64,
    pub memory_size: usize,
    pub file_offset: usize,
    pub file_size: usize,
    executable: bool,
}

impl Segment {
    fn end(self) -> u64 {
        self.address + self.memory_size as u64
    }
}

#[derive(Debug)]
pub struct LoadPlan {
    pub entry: u64,
    pub end: u64,
    segments: [Segment; MAX_PROGRAM_HEADERS],
    count: usize,
}

impl LoadPlan {
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.count]
    }
}

/// Validate all regions before allocating memory or copying any bytes.
pub fn plan(bytes: &[u8]) -> Result<LoadPlan, Error> {
    if bytes.len() < ELF_HEADER_SIZE
        || bytes[..7] != *b"\x7fELF\x02\x01\x01"
        || read_u16(bytes, 16) != 2 // ET_EXEC
        || read_u16(bytes, 18) != 62 // EM_X86_64
        || read_u32(bytes, 20) != 1
        || read_u16(bytes, 52) as usize != ELF_HEADER_SIZE
        || read_u16(bytes, 54) as usize != PROGRAM_HEADER_SIZE
    {
        return Err(Error::InvalidHeader);
    }

    let entry = read_u64(bytes, 24);
    let offset = usize::try_from(read_u64(bytes, 32)).map_err(|_| Error::InvalidProgramTable)?;
    let count = read_u16(bytes, 56) as usize;
    if offset < ELF_HEADER_SIZE || !(1..=MAX_PROGRAM_HEADERS).contains(&count) {
        return Err(Error::InvalidProgramTable);
    }
    let table_end = offset
        .checked_add(count * PROGRAM_HEADER_SIZE)
        .ok_or(Error::InvalidProgramTable)?;
    let table = bytes
        .get(offset..table_end)
        .ok_or(Error::InvalidProgramTable)?;
    let mut plan = LoadPlan {
        entry,
        end: KERNEL_BASE,
        segments: [Segment::default(); MAX_PROGRAM_HEADERS],
        count: 0,
    };
    let mut first_address = u64::MAX;
    for header in table.chunks_exact(PROGRAM_HEADER_SIZE) {
        let kind = read_u32(header, 0);
        if matches!(kind, PT_DYNAMIC | PT_INTERP | PT_TLS) {
            return Err(Error::UnsupportedProgramHeader);
        }
        if kind != PT_LOAD {
            continue;
        }

        let segment = segment(header, bytes.len())?;
        if segment.memory_size == 0 {
            continue;
        }
        if plan
            .segments()
            .iter()
            .any(|prior| segment.address < prior.end() && prior.address < segment.end())
        {
            return Err(Error::OverlappingSegments);
        }
        first_address = first_address.min(segment.address);
        plan.end = plan.end.max(segment.end());
        plan.segments[plan.count] = segment;
        plan.count += 1;
    }

    if first_address != KERNEL_BASE
        || !plan.segments().iter().any(|segment| {
            segment.executable
                && segment.address <= entry
                && entry < segment.address + segment.file_size as u64
        })
    {
        return Err(Error::InvalidEntry);
    }
    let page_mask = PAGE_SIZE as u64 - 1;
    plan.end = (plan.end + page_mask) & !page_mask;
    Ok(plan)
}

fn segment(header: &[u8], file_len: usize) -> Result<Segment, Error> {
    let flags = read_u32(header, 4);
    let file_offset = read_u64(header, 8);
    let address = read_u64(header, 16);
    let physical_address = read_u64(header, 24);
    let file_size = read_u64(header, 32);
    let memory_size = read_u64(header, 40);
    let alignment = read_u64(header, 48);

    if file_size > memory_size
        || file_offset
            .checked_add(file_size)
            .is_none_or(|end| end > file_len as u64)
        || address != physical_address
        || address < KERNEL_BASE
        || address
            .checked_add(memory_size)
            .is_none_or(|end| end > KERNEL_BASE + KERNEL_MAX_SPAN)
        || flags & (PF_EXECUTE | PF_WRITE) == (PF_EXECUTE | PF_WRITE)
        || (alignment > 1
            && (!alignment.is_power_of_two() || address % alignment != file_offset % alignment))
    {
        return Err(Error::InvalidSegment);
    }
    Ok(Segment {
        address,
        memory_size: memory_size as usize,
        file_offset: file_offset as usize,
        file_size: file_size as usize,
        executable: flags & PF_EXECUTE != 0,
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
        bytes[offset..offset + value.len()].copy_from_slice(value);
    }

    fn kernel_elf() -> [u8; 512] {
        let mut file = [0_u8; 512];
        put(&mut file, 0, b"\x7fELF\x02\x01\x01");
        put(&mut file, 16, &2_u16.to_le_bytes());
        put(&mut file, 18, &62_u16.to_le_bytes());
        put(&mut file, 20, &1_u32.to_le_bytes());
        put(&mut file, 24, &KERNEL_BASE.to_le_bytes());
        put(&mut file, 32, &(ELF_HEADER_SIZE as u64).to_le_bytes());
        put(&mut file, 52, &(ELF_HEADER_SIZE as u16).to_le_bytes());
        put(&mut file, 54, &(PROGRAM_HEADER_SIZE as u16).to_le_bytes());
        put(&mut file, 56, &2_u16.to_le_bytes());
        let segments = [
            (5_u32, KERNEL_BASE, 8_u64),
            (6, KERNEL_BASE + 0x1000, 0x100),
        ];
        for (index, (flags, address, size)) in segments.into_iter().enumerate() {
            let header = ELF_HEADER_SIZE + index * PROGRAM_HEADER_SIZE;
            put(&mut file, header, &PT_LOAD.to_le_bytes());
            put(&mut file, header + 4, &flags.to_le_bytes());
            put(
                &mut file,
                header + 8,
                &(256_u64 + index as u64 * 16).to_le_bytes(),
            );
            put(&mut file, header + 16, &address.to_le_bytes());
            put(&mut file, header + 24, &address.to_le_bytes());
            put(&mut file, header + 32, &8_u64.to_le_bytes());
            put(&mut file, header + 40, &size.to_le_bytes());
            put(&mut file, header + 48, &16_u64.to_le_bytes());
        }
        file
    }

    #[test]
    fn plans_identity_mapped_kernel_and_bss() {
        let plan = plan(&kernel_elf()).unwrap();
        assert_eq!(plan.entry, KERNEL_BASE);
        assert_eq!(plan.end, KERNEL_BASE + 0x2000);
        assert_eq!(plan.segments().len(), 2);
        assert_eq!(plan.segments()[1].memory_size, 0x100);
        assert_eq!(plan.segments()[1].file_size, 8);
    }

    #[test]
    fn rejects_truncated_headers_and_payload() {
        let file = kernel_elf();
        assert_eq!(plan(&file[..60]).unwrap_err(), Error::InvalidHeader);
        assert_eq!(plan(&file[..170]).unwrap_err(), Error::InvalidProgramTable);
        assert_eq!(plan(&file[..270]).unwrap_err(), Error::InvalidSegment);
    }

    #[test]
    fn rejects_non_executable_entry_and_interpreter() {
        let mut file = kernel_elf();
        put(&mut file, 24, &(KERNEL_BASE + 0x1000).to_le_bytes());
        assert_eq!(plan(&file).unwrap_err(), Error::InvalidEntry);
        put(
            &mut file,
            ELF_HEADER_SIZE + PROGRAM_HEADER_SIZE,
            &PT_INTERP.to_le_bytes(),
        );
        assert_eq!(plan(&file).unwrap_err(), Error::UnsupportedProgramHeader);
    }

    #[test]
    fn rejects_overlap_and_out_of_bounds_mapping() {
        let mut file = kernel_elf();
        let second = ELF_HEADER_SIZE + PROGRAM_HEADER_SIZE;
        put(&mut file, second + 16, &KERNEL_BASE.to_le_bytes());
        put(&mut file, second + 24, &KERNEL_BASE.to_le_bytes());
        assert_eq!(plan(&file).unwrap_err(), Error::OverlappingSegments);
        put(&mut file, second + 40, &u64::MAX.to_le_bytes());
        assert_eq!(plan(&file).unwrap_err(), Error::InvalidSegment);
    }
}
