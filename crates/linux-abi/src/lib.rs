//! Minimal, allocation-free ELF64 reader plus the Linux x86-64 ABI constants
//! VANTHEOR's compatibility subsystem understands.
//!
//! The crate deliberately contains no loader side effects: the kernel parses an
//! image here, then copies the described segments into its own user pages. It is
//! `no_std` for the kernel and still unit-testable on the host.

#![cfg_attr(not(test), no_std)]

pub const PT_LOAD: u32 = 1;
pub const PT_DYNAMIC: u32 = 2;
pub const PT_TLS: u32 = 7;
pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;
pub const ET_EXEC: u16 = 2;
pub const ET_DYN: u16 = 3;
pub const EM_X86_64: u16 = 0x3e;
pub const ELF_HEADER_BYTES: usize = 64;
pub const PROGRAM_HEADER_BYTES: usize = 56;
pub const MAX_SEGMENTS: usize = 8;
pub const PAGE_SIZE: u64 = 4096;
/// Largest segment the initial compat window can host (2 MiB).
pub const MAX_SEGMENT_BYTES: u64 = 2 << 20;

pub const SYS_READ: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_OPEN: u64 = 2;
pub const SYS_CLOSE: u64 = 3;
pub const SYS_LSEEK: u64 = 8;
pub const SYS_MMAP: u64 = 9;
pub const SYS_MUNMAP: u64 = 11;
pub const SYS_BRK: u64 = 12;
pub const SYS_RT_SIGACTION: u64 = 13;
pub const SYS_RT_SIGPROCMASK: u64 = 14;
pub const SYS_RT_SIGRETURN: u64 = 15;
pub const SYS_WRITEV: u64 = 20;
pub const SYS_SCHED_YIELD: u64 = 24;
pub const SYS_GETPID: u64 = 39;
pub const SYS_SOCKET: u64 = 41;
pub const SYS_CONNECT: u64 = 42;
pub const SYS_ACCEPT: u64 = 43;
pub const SYS_BIND: u64 = 49;
pub const SYS_LISTEN: u64 = 50;
pub const SYS_SOCKETPAIR: u64 = 53;
pub const SYS_CLONE: u64 = 56;
pub const SYS_EXIT: u64 = 60;
pub const SYS_KILL: u64 = 62;
pub const SYS_UNAME: u64 = 63;
pub const SYS_READLINK: u64 = 89;
pub const SYS_ARCH_PRCTL: u64 = 0x9e;
pub const SYS_GETTID: u64 = 186;
pub const SYS_FUTEX: u64 = 202;
pub const SYS_SET_TID_ADDRESS: u64 = 218;
pub const SYS_CLOCK_GETTIME: u64 = 228;
pub const SYS_EXIT_GROUP: u64 = 231;
pub const SYS_EPOLL_WAIT: u64 = 232;
pub const SYS_EPOLL_CTL: u64 = 233;
pub const SYS_EPOLL_CREATE1: u64 = 291;
pub const SYS_GETRANDOM: u64 = 318;

/// `AF_UNIX`: the only socket family the compatibility layer implements.
pub const AF_UNIX: u64 = 1;
/// `SOCK_STREAM`: the socket type `socketpair` accepts.
pub const SOCK_STREAM: u64 = 1;
/// `SEEK_SET` for `lseek`.
pub const SEEK_SET: u64 = 0;
/// `SIGUSR1`, the signal the smoke program installs a handler for.
pub const SIGUSR1: u64 = 10;
/// `EPOLLIN`: data is available to read.
pub const EPOLLIN: u32 = 0x001;
/// `EPOLL_CTL_ADD` for `epoll_ctl`.
pub const EPOLL_CTL_ADD: u64 = 1;
/// One `struct epoll_event` is a packed 12-byte record on x86-64.
pub const EPOLL_EVENT_BYTES: u64 = 12;

/// Auxiliary vector tags the entry stack carries.
pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
pub const AT_EXECFN: u64 = 31;
/// Upper bound on the auxv pairs the compatibility stack writes.
pub const MAX_AUXV: usize = 14;
/// Path `readlink` answers for `/proc/self/exe`.
pub const EXEC_PATH: &[u8] = b"/init";
/// Size `rt_sigaction`/`rt_sigprocmask` expect a `sigset_t` to have.
pub const SIGSET_BYTES: u64 = 8;

pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;
/// `FUTEX_PRIVATE_FLAG`: the futex is process private, which every futex this
/// compatibility layer serves is. The operation is the value without this bit.
pub const FUTEX_PRIVATE_FLAG: u64 = 128;

// `clone` flags. Only threads that share the caller's address space exist here,
// so `CLONE_VM | CLONE_THREAD` is the supported pair and the rest name which
// per-thread state the caller wants the kernel to install.
pub const CLONE_VM: u64 = 0x0000_0100;
pub const CLONE_THREAD: u64 = 0x0001_0000;
pub const CLONE_SETTLS: u64 = 0x0008_0000;
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

pub const ARCH_SET_FS: u64 = 0x1002;
pub const ARCH_GET_FS: u64 = 0x1003;

// Dynamic linking: the tags a `PT_DYNAMIC` table carries, the relocation types
// the compat loader applies, and the `Elf64_Sym` layout.
pub const DT_NULL: i64 = 0;
pub const DT_NEEDED: i64 = 1;
pub const DT_PLTRELSZ: i64 = 2;
pub const DT_HASH: i64 = 4;
pub const DT_STRTAB: i64 = 5;
pub const DT_SYMTAB: i64 = 6;
pub const DT_RELA: i64 = 7;
pub const DT_RELASZ: i64 = 8;
pub const DT_RELAENT: i64 = 9;
pub const DT_STRSZ: i64 = 10;
pub const DT_SYMENT: i64 = 11;
pub const DT_SONAME: i64 = 14;
pub const DT_PLTREL: i64 = 20;
pub const DT_JMPREL: i64 = 23;

pub const R_X86_64_NONE: u32 = 0;
pub const R_X86_64_64: u32 = 1;
pub const R_X86_64_GLOB_DAT: u32 = 6;
pub const R_X86_64_JUMP_SLOT: u32 = 7;
pub const R_X86_64_RELATIVE: u32 = 8;
pub const R_X86_64_TPOFF64: u32 = 18;

/// `Elf64_Sym` and `Elf64_Rela` are fixed-size records.
pub const SYMBOL_BYTES: u64 = 24;
pub const RELA_BYTES: u64 = 24;
/// `STT_OBJECT`/`STT_FUNC`/`STT_TLS` classify a dynamic symbol's address.
pub const STT_OBJECT: u8 = 1;
pub const STT_FUNC: u8 = 2;
pub const STT_TLS: u8 = 6;
/// `SHN_UNDEF`: the symbol is imported, not defined here.
pub const SHN_UNDEF: u16 = 0;

/// `struct iovec` on Linux x86-64: a 64-bit base pointer and a 64-bit length.
pub const IOVEC_BYTES: u64 = 16;
/// Descriptor count accepted by one `writev` call.
pub const MAX_IOVECS: u64 = 8;

/// `ENOENT`: no such file or directory.
pub const ENOENT: i64 = -2;
pub const EBADF: i64 = -9;
pub const ENOMEM: i64 = -12;
pub const EAGAIN: i64 = -11;
pub const EFAULT: i64 = -14;
pub const EINVAL: i64 = -22;
pub const ENOSYS: i64 = -38;
pub const EDEADLK: i64 = -35;
pub const ESPIPE: i64 = -29;
pub const EADDRINUSE: i64 = -98;
pub const ECONNREFUSED: i64 = -111;

pub const CLOCK_MONOTONIC: u64 = 1;
/// `struct utsname` on Linux x86-64: six 65-byte NUL-terminated fields.
pub const UTS_FIELD_BYTES: usize = 65;
pub const UTS_BYTES: usize = UTS_FIELD_BYTES * 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    TooShort,
    BadMagic,
    NotElf64,
    NotLittleEndian,
    NotExecutable,
    WrongMachine,
    BadHeader,
    NoLoadSegments,
    TooManySegments,
    SegmentOverflow,
    SegmentOutsideFile,
    SegmentMisaligned,
    SegmentTooLarge,
    EntryOutsideImage,
    NoDynamicSegment,
    BadDynamicTable,
    BadSymbolTable,
    BadRelocationTable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Segment {
    pub offset: usize,
    pub vaddr: u64,
    pub filesz: usize,
    pub memsz: usize,
    pub executable: bool,
    pub writable: bool,
}

/// A parsed image borrowing the original ELF bytes.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub entry: u64,
    /// File offset of the program header table.
    pub phoff: usize,
    /// Size of one program header entry.
    pub phentsize: u16,
    /// Number of program header entries.
    pub phnum: u16,
    bytes: &'a [u8],
    segments: [Segment; MAX_SEGMENTS],
    count: usize,
}

impl<'a> Image<'a> {
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.count]
    }

    /// Address of the program header table once the image is loaded.
    ///
    /// `AT_PHDR` has to name the table in memory, so the file offset is mapped
    /// through the segment that covers it; a table outside every `PT_LOAD`
    /// answers zero, which tells the program the headers are unreachable.
    pub fn phdr_address(&self) -> u64 {
        self.segments()
            .iter()
            .find(|segment| {
                self.phoff >= segment.offset && self.phoff < segment.offset + segment.filesz
            })
            .map(|segment| segment.vaddr + (self.phoff - segment.offset) as u64)
            .unwrap_or(0)
    }

    /// Whole ELF image; segment file ranges index into it.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// File bytes backing one segment (`filesz` long, possibly empty for BSS).
    pub fn segment_data(&self, segment: &Segment) -> &'a [u8] {
        &self.bytes[segment.offset..segment.offset + segment.filesz]
    }
}

/// The `PT_TLS` template a module carries: initialised bytes followed by zeroed
/// per-thread bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TlsTemplate {
    /// Address of the template inside the module's load image.
    pub vaddr: u64,
    /// Bytes copied from the file (`.tdata`).
    pub filesz: u64,
    /// Bytes one thread owns, including the zeroed tail (`.tbss`).
    pub memsz: u64,
    /// Required alignment of the thread block base.
    pub align: u64,
}

/// One entry of `.rela.dyn` or `.rela.plt`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Relocation {
    /// Module-relative address receiving the result.
    pub offset: u64,
    /// `R_X86_64_*` type.
    pub kind: u32,
    /// Index into the module's dynamic symbol table.
    pub symbol: u32,
    /// Addend stored in the record.
    pub addend: i64,
}

/// One dynamic symbol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Symbol<'a> {
    pub name: &'a [u8],
    pub value: u64,
    pub size: u64,
    pub kind: u8,
    pub bind: u8,
    pub shndx: u16,
}

/// An `ET_DYN` image plus the dynamic tables a loader needs: dependencies, the
/// symbol table, relocation tables and the thread-local template.
///
/// The record keeps file offsets rather than pointers, so the kernel parses the
/// module once and then relocates its own copy while it builds user pages.
#[derive(Clone, Copy)]
pub struct Dynamic<'a> {
    pub image: Image<'a>,
    /// Entry offset relative to the module base (`ET_DYN`).
    pub entry: u64,
    /// First `DT_NEEDED` name, if the module depends on another.
    pub needed: Option<&'a [u8]>,
    /// `DT_SONAME`: the name other modules use to depend on this one.
    pub soname: Option<&'a [u8]>,
    /// `PT_TLS` template.
    pub tls: Option<TlsTemplate>,
    /// Count of dynamic symbols, taken from the `DT_HASH` chain length.
    symbols: usize,
    symtab: u64,
    strtab: u64,
    strsz: u64,
    revocations: (u64, u64),
    jmprels: (u64, u64),
    bytes: &'a [u8],
}

impl<'a> Dynamic<'a> {
    /// Dynamic symbol count, including the reserved index zero.
    pub fn symbol_count(&self) -> usize {
        self.symbols
    }

    /// Maps a module-relative virtual address to its file offset.
    pub fn file_offset(&self, vaddr: u64) -> Option<usize> {
        self.image.segments().iter().find_map(|segment| {
            let start = segment.vaddr;
            let end = segment.vaddr + segment.filesz as u64;
            if vaddr >= start && vaddr < end {
                Some(segment.offset + (vaddr - start) as usize)
            } else {
                None
            }
        })
    }

    /// Reads one dynamic symbol.
    pub fn symbol(&self, index: usize) -> Option<Symbol<'a>> {
        if index >= self.symbols {
            return None;
        }
        let base = self.file_offset(self.symtab.checked_add(index as u64 * SYMBOL_BYTES)?)?;
        let name = read_u32(self.bytes, base)?;
        let info = *self.bytes.get(base + 4)?;
        let shndx = read_u16(self.bytes, base + 6)?;
        let value = read_u64(self.bytes, base + 8)?;
        let size = read_u64(self.bytes, base + 16)?;
        let name = self.string(name)?;
        Some(Symbol {
            name,
            value,
            size,
            kind: info & 0xf,
            bind: info >> 4,
            shndx,
        })
    }

    /// Reads a NUL-terminated string from the dynamic string table.
    fn string(&self, offset: u32) -> Option<&'a [u8]> {
        if u64::from(offset) >= self.strsz {
            return None;
        }
        let start = self.file_offset(self.strtab.checked_add(u64::from(offset))?)?;
        let rest = self.bytes.get(start..)?;
        let end = rest.iter().position(|byte| *byte == 0)?;
        Some(&rest[..end])
    }

    /// Finds a defined symbol by name and answers its module-relative value.
    ///
    /// Only default-visibility definitions are exported: an undefined entry
    /// names a dependency, not something this module provides.
    pub fn find_export(&self, name: &[u8]) -> Option<Symbol<'a>> {
        (1..self.symbols)
            .filter_map(|index| self.symbol(index))
            .find(|symbol| symbol.shndx != SHN_UNDEF && symbol.name == name)
    }

    /// Iterates `.rela.dyn` followed by `.rela.plt`.
    pub fn relocations(&self) -> Relocations<'a> {
        Relocations {
            module: *self,
            table: 0,
            index: 0,
        }
    }
}

/// `(vaddr, size)` pairs of `.rela.dyn` and `.rela.plt`.
fn table_bytes(module: &Dynamic<'_>, table: usize) -> (u64, u64) {
    if table == 0 {
        module.revocations
    } else {
        module.jmprels
    }
}

/// Iterator over both relocation tables of one module.
pub struct Relocations<'a> {
    module: Dynamic<'a>,
    table: usize,
    index: u64,
}

impl Iterator for Relocations<'_> {
    type Item = Relocation;

    fn next(&mut self) -> Option<Relocation> {
        loop {
            let (address, size) = table_bytes(&self.module, self.table);
            if address == 0 || self.index * RELA_BYTES >= size {
                self.table += 1;
                self.index = 0;
                if self.table > 1 {
                    return None;
                }
                continue;
            }
            let file = self.module.file_offset(address + self.index * RELA_BYTES)?;
            self.index += 1;
            let offset = read_u64(self.module.bytes, file)?;
            let info = read_u64(self.module.bytes, file + 8)?;
            let addend = read_u64(self.module.bytes, file + 16)? as i64;
            return Some(Relocation {
                offset,
                kind: info as u32,
                symbol: (info >> 32) as u32,
                addend,
            });
        }
    }
}

/// Parses an `ET_DYN` image together with its dynamic section and `PT_TLS`.
pub fn parse_dynamic(bytes: &[u8]) -> Result<Dynamic<'_>, Error> {
    let image = parse(bytes)?;
    let program_offset = read_u64(bytes, 32).ok_or(Error::BadHeader)? as usize;
    let program_size = read_u16(bytes, 54).ok_or(Error::BadHeader)? as usize;
    let program_count = read_u16(bytes, 56).ok_or(Error::BadHeader)? as usize;
    let mut dynamic_at = None;
    let mut tls = None;
    for index in 0..program_count {
        let base = program_offset + index * program_size;
        let kind = read_u32(bytes, base).ok_or(Error::BadHeader)?;
        let offset = read_u64(bytes, base + 8).ok_or(Error::BadHeader)? as usize;
        let vaddr = read_u64(bytes, base + 16).ok_or(Error::BadHeader)?;
        let filesz = read_u64(bytes, base + 32).ok_or(Error::BadHeader)?;
        let memsz = read_u64(bytes, base + 40).ok_or(Error::BadHeader)?;
        let align = read_u64(bytes, base + 48).ok_or(Error::BadHeader)?;
        match kind {
            PT_DYNAMIC => dynamic_at = Some((offset, filesz as usize)),
            PT_TLS => {
                if memsz != 0 && filesz <= memsz {
                    tls = Some(TlsTemplate {
                        vaddr,
                        filesz,
                        memsz,
                        align: if align == 0 { 1 } else { align },
                    });
                }
            }
            _ => {}
        }
    }
    let (dynamic_offset, dynamic_size) = dynamic_at.ok_or(Error::NoDynamicSegment)?;
    let table = bytes
        .get(dynamic_offset..dynamic_offset + dynamic_size)
        .ok_or(Error::BadDynamicTable)?;
    let mut module = Dynamic {
        image,
        entry: read_u64(bytes, 24).ok_or(Error::BadHeader)?,
        needed: None,
        soname: None,
        tls,
        symbols: 0,
        symtab: 0,
        strtab: 0,
        strsz: 0,
        revocations: (0, 0),
        jmprels: (0, 0),
        bytes,
    };
    let mut hash = 0u64;
    let mut needed_offset = u32::MAX;
    let mut soname_offset = u32::MAX;
    for entry in table.chunks_exact(16) {
        let tag = u64::from_le_bytes(entry[0..8].try_into().unwrap()) as i64;
        let value = u64::from_le_bytes(entry[8..16].try_into().unwrap());
        match tag {
            DT_NULL => break,
            DT_NEEDED => needed_offset = value as u32,
            DT_SONAME => soname_offset = value as u32,
            DT_HASH => hash = value,
            DT_STRTAB => module.strtab = value,
            DT_STRSZ => module.strsz = value,
            DT_SYMTAB => module.symtab = value,
            DT_RELA => module.revocations.0 = value,
            DT_RELASZ => module.revocations.1 = value,
            DT_JMPREL => module.jmprels.0 = value,
            DT_PLTRELSZ => module.jmprels.1 = value,
            _ => {}
        }
    }
    if module.strtab == 0 || module.symtab == 0 || hash == 0 {
        return Err(Error::BadSymbolTable);
    }
    let hash_offset = module.file_offset(hash).ok_or(Error::BadSymbolTable)?;
    // `DT_HASH` opens with the bucket count and the chain count; the chain
    // length is exactly the dynamic symbol count.
    module.symbols = read_u32(bytes, hash_offset + 4).ok_or(Error::BadSymbolTable)? as usize;
    if module.symbols == 0 {
        return Err(Error::BadSymbolTable);
    }
    if needed_offset != u32::MAX {
        module.needed = Some(module.string(needed_offset).ok_or(Error::BadSymbolTable)?);
    }
    if soname_offset != u32::MAX {
        module.soname = Some(module.string(soname_offset).ok_or(Error::BadSymbolTable)?);
    }
    if module.revocations.0 != 0 && module.revocations.1 < RELA_BYTES {
        return Err(Error::BadRelocationTable);
    }
    if module.jmprels.0 != 0 && module.jmprels.1 < RELA_BYTES {
        return Err(Error::BadRelocationTable);
    }
    Ok(module)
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

/// Validates the ELF64 headers and yields the loadable segment table.
pub fn parse(bytes: &[u8]) -> Result<Image<'_>, Error> {
    if bytes.len() < ELF_HEADER_BYTES {
        return Err(Error::TooShort);
    }
    if bytes[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(Error::BadMagic);
    }
    if bytes[4] != 2 {
        return Err(Error::NotElf64);
    }
    if bytes[5] != 1 {
        return Err(Error::NotLittleEndian);
    }
    if bytes[6] != 1 {
        return Err(Error::BadHeader);
    }
    let kind = read_u16(bytes, 16).ok_or(Error::BadHeader)?;
    if kind != ET_EXEC && kind != ET_DYN {
        return Err(Error::NotExecutable);
    }
    if read_u16(bytes, 18).ok_or(Error::BadHeader)? != EM_X86_64 {
        return Err(Error::WrongMachine);
    }
    let entry = read_u64(bytes, 24).ok_or(Error::BadHeader)?;
    let program_offset = read_u64(bytes, 32).ok_or(Error::BadHeader)? as usize;
    let program_size = read_u16(bytes, 54).ok_or(Error::BadHeader)? as usize;
    let program_count = read_u16(bytes, 56).ok_or(Error::BadHeader)? as usize;
    if program_size != PROGRAM_HEADER_BYTES || program_count == 0 {
        return Err(Error::BadHeader);
    }
    let table_bytes = program_count
        .checked_mul(program_size)
        .ok_or(Error::SegmentOverflow)?;
    let table_end = program_offset
        .checked_add(table_bytes)
        .ok_or(Error::SegmentOverflow)?;
    if table_end > bytes.len() {
        return Err(Error::SegmentOutsideFile);
    }

    let mut segments = [Segment {
        offset: 0,
        vaddr: 0,
        filesz: 0,
        memsz: 0,
        executable: false,
        writable: false,
    }; MAX_SEGMENTS];
    let mut count = 0usize;
    for index in 0..program_count {
        let base = program_offset + index * program_size;
        if read_u32(bytes, base).ok_or(Error::BadHeader)? != PT_LOAD {
            continue;
        }
        if count == MAX_SEGMENTS {
            return Err(Error::TooManySegments);
        }
        let flags = read_u32(bytes, base + 4).ok_or(Error::BadHeader)?;
        let offset = read_u64(bytes, base + 8).ok_or(Error::BadHeader)?;
        let vaddr = read_u64(bytes, base + 16).ok_or(Error::BadHeader)?;
        let filesz = read_u64(bytes, base + 32).ok_or(Error::BadHeader)?;
        let memsz = read_u64(bytes, base + 40).ok_or(Error::BadHeader)?;
        if memsz == 0 || filesz > memsz {
            return Err(Error::BadHeader);
        }
        let file_end = offset.checked_add(filesz).ok_or(Error::SegmentOverflow)?;
        if file_end > bytes.len() as u64 {
            return Err(Error::SegmentOutsideFile);
        }
        let end = vaddr.checked_add(memsz).ok_or(Error::SegmentOverflow)?;
        if end < vaddr {
            return Err(Error::SegmentOverflow);
        }
        if vaddr & (PAGE_SIZE - 1) != offset & (PAGE_SIZE - 1) {
            return Err(Error::SegmentMisaligned);
        }
        if memsz > MAX_SEGMENT_BYTES {
            return Err(Error::SegmentTooLarge);
        }
        segments[count] = Segment {
            offset: offset as usize,
            vaddr,
            filesz: filesz as usize,
            memsz: memsz as usize,
            executable: flags & PF_X != 0,
            writable: flags & PF_W != 0,
        };
        count += 1;
    }
    if count == 0 {
        return Err(Error::NoLoadSegments);
    }
    let entry_inside = segments[..count]
        .iter()
        .any(|segment| entry >= segment.vaddr && entry < segment.vaddr + segment.memsz as u64);
    // A shared object is an `ET_DYN` image with no entry point of its own; an
    // executable of either kind must name an address it actually maps.
    let has_entry = kind == ET_EXEC || entry != 0;
    if has_entry && !entry_inside {
        return Err(Error::EntryOutsideImage);
    }
    Ok(Image {
        entry,
        phoff: program_offset,
        phentsize: program_size as u16,
        phnum: program_count as u16,
        bytes,
        segments,
        count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(entry: u64, machine: u16, magic: [u8; 4], memsz: u64) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x1000 + 64];
        bytes[0..4].copy_from_slice(&magic);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&entry.to_le_bytes());
        bytes[32..40].copy_from_slice(&(ELF_HEADER_BYTES as u64).to_le_bytes());
        bytes[52..54].copy_from_slice(&(ELF_HEADER_BYTES as u16).to_le_bytes());
        bytes[54..56].copy_from_slice(&(PROGRAM_HEADER_BYTES as u16).to_le_bytes());
        bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
        let base = ELF_HEADER_BYTES;
        bytes[base..base + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        bytes[base + 4..base + 8].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
        bytes[base + 8..base + 16].copy_from_slice(&0x1000u64.to_le_bytes());
        bytes[base + 16..base + 24].copy_from_slice(&entry.to_le_bytes());
        bytes[base + 32..base + 40].copy_from_slice(&64u64.to_le_bytes());
        bytes[base + 40..base + 48].copy_from_slice(&memsz.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_one_load_segment() {
        let elf = image(0x80_0000_0000, EM_X86_64, [0x7f, b'E', b'L', b'F'], 128);
        let image = parse(&elf).expect("valid image");
        assert_eq!(image.entry, 0x80_0000_0000);
        assert_eq!(image.segments().len(), 1);
        let segment = image.segments()[0];
        assert!(segment.executable);
        assert!(!segment.writable);
        assert_eq!(segment.filesz, 64);
        assert_eq!(image.segment_data(&segment).len(), 64);
    }

    #[test]
    fn rejects_bad_magic() {
        let elf = image(0x80_0000_0000, EM_X86_64, [0, 0, 0, 0], 128);
        assert_eq!(parse(&elf).err(), Some(Error::BadMagic));
    }

    #[test]
    fn rejects_foreign_machine() {
        let elf = image(0x80_0000_0000, 0xb7, [0x7f, b'E', b'L', b'F'], 128);
        assert_eq!(parse(&elf).err(), Some(Error::WrongMachine));
    }

    #[test]
    fn rejects_entry_outside_image() {
        let mut elf = image(0x10_0000_0000, EM_X86_64, [0x7f, b'E', b'L', b'F'], 128);
        let base = ELF_HEADER_BYTES;
        elf[base + 16..base + 24].copy_from_slice(&0x20_0000_0000u64.to_le_bytes());
        assert_eq!(parse(&elf).err(), Some(Error::EntryOutsideImage));
    }

    #[test]
    fn rejects_truncated_file() {
        let elf = image(0x80_0000_0000, EM_X86_64, [0x7f, b'E', b'L', b'F'], 128);
        assert_eq!(parse(&elf[..100]).err(), Some(Error::SegmentOutsideFile));
    }

    /// Lays out one `ET_DYN` module: a single `PT_LOAD` covering the file, a
    /// `PT_DYNAMIC` table, a `PT_TLS` template, and the `.dynsym`/`.dynstr`/
    /// `.hash`/`.rela.dyn` tables a loader reads.
    fn dynamic_image() -> Vec<u8> {
        const SYMS: u64 = 0x100;
        const STRS: u64 = 0x148;
        const HASH: u64 = 0x160;
        const RELA: u64 = 0x168;
        const DYNAMIC: u64 = 0x198;
        const TDATA: u64 = 0x200;
        let mut bytes = vec![0u8; 0x300];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        bytes[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x110u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&(ELF_HEADER_BYTES as u64).to_le_bytes());
        bytes[52..54].copy_from_slice(&(ELF_HEADER_BYTES as u16).to_le_bytes());
        bytes[54..56].copy_from_slice(&(PROGRAM_HEADER_BYTES as u16).to_le_bytes());
        bytes[56..58].copy_from_slice(&3u16.to_le_bytes());
        let mut header = |index: usize, kind: u32, vaddr: u64, filesz: u64, memsz: u64| {
            let base = ELF_HEADER_BYTES + index * PROGRAM_HEADER_BYTES;
            bytes[base..base + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[base + 4..base + 8].copy_from_slice(&(PF_R | PF_W | PF_X).to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&vaddr.to_le_bytes());
            bytes[base + 16..base + 24].copy_from_slice(&vaddr.to_le_bytes());
            bytes[base + 32..base + 40].copy_from_slice(&filesz.to_le_bytes());
            bytes[base + 40..base + 48].copy_from_slice(&memsz.to_le_bytes());
            bytes[base + 48..base + 56].copy_from_slice(&8u64.to_le_bytes());
        };
        header(0, PT_LOAD, 0, 0x300, 0x300);
        header(1, PT_DYNAMIC, DYNAMIC, 12 * 16, 12 * 16);
        header(2, PT_TLS, TDATA, 8, 0x18);

        // Symbol 1 is the exported function, symbol 2 the undefined dependency.
        bytes[SYMS as usize + 24..SYMS as usize + 28].copy_from_slice(&1u32.to_le_bytes());
        bytes[SYMS as usize + 24 + 4] = (1 << 4) | STT_FUNC;
        bytes[SYMS as usize + 24 + 6..SYMS as usize + 24 + 8].copy_from_slice(&1u16.to_le_bytes());
        bytes[SYMS as usize + 24 + 8..SYMS as usize + 24 + 16]
            .copy_from_slice(&0x1180u64.to_le_bytes());
        bytes[SYMS as usize + 48 + 4] = (1 << 4) | STT_FUNC;
        bytes[SYMS as usize + 48 + 8..SYMS as usize + 48 + 16].copy_from_slice(&0u64.to_le_bytes());

        let names: &[u8] = b"\0lib_x\0dep\0libvn.so\0";
        bytes[STRS as usize..STRS as usize + names.len()].copy_from_slice(names);
        // `.hash`: one bucket, three chains -> three dynamic symbols.
        bytes[HASH as usize..HASH as usize + 8].copy_from_slice(&[1, 0, 0, 0, 3, 0, 0, 0]);
        // One `R_X86_64_RELATIVE` and one `R_X86_64_GLOB_DAT` against `dep`.
        bytes[RELA as usize..RELA as usize + 8].copy_from_slice(&0x210u64.to_le_bytes());
        bytes[RELA as usize + 8..RELA as usize + 16]
            .copy_from_slice(&u64::from(R_X86_64_RELATIVE).to_le_bytes());
        bytes[RELA as usize + 16..RELA as usize + 24].copy_from_slice(&0x20u64.to_le_bytes());
        bytes[RELA as usize + 24..RELA as usize + 32].copy_from_slice(&0x218u64.to_le_bytes());
        bytes[RELA as usize + 32..RELA as usize + 40]
            .copy_from_slice(&(u64::from(R_X86_64_GLOB_DAT) | (2u64 << 32)).to_le_bytes());

        let entries: [(i64, u64); 12] = [
            (DT_NEEDED, 11),
            (DT_SONAME, 11),
            (DT_HASH, HASH),
            (DT_STRTAB, STRS),
            (DT_STRSZ, names.len() as u64),
            (DT_SYMTAB, SYMS),
            (DT_SYMENT, SYMBOL_BYTES),
            (DT_RELA, RELA),
            (DT_RELASZ, 2 * RELA_BYTES),
            (DT_RELAENT, RELA_BYTES),
            (DT_JMPREL, 0),
            (DT_NULL, 0),
        ];
        for (index, (tag, value)) in entries.iter().enumerate() {
            let base = DYNAMIC as usize + index * 16;
            bytes[base..base + 8].copy_from_slice(&tag.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn parses_dynamic_tables() {
        let elf = dynamic_image();
        let module = parse_dynamic(&elf).expect("valid dynamic module");
        assert_eq!(module.entry, 0x110);
        assert_eq!(module.needed, Some(&b"libvn.so"[..]));
        assert_eq!(module.soname, Some(&b"libvn.so"[..]));
        assert_eq!(module.symbol_count(), 3);
        let exported = module.find_export(b"lib_x").expect("exported function");
        assert_eq!(exported.value, 0x1180);
        assert_eq!(exported.kind, STT_FUNC);
        assert!(module.find_export(b"dep").is_none());
        let tls = module.tls.expect("thread-local template");
        assert_eq!(
            (tls.vaddr, tls.filesz, tls.memsz, tls.align),
            (0x200, 8, 0x18, 8)
        );
        let relocations: Vec<Relocation> = module.relocations().collect();
        assert_eq!(relocations.len(), 2);
        assert_eq!(relocations[0].kind, R_X86_64_RELATIVE);
        assert_eq!(relocations[0].offset, 0x210);
        assert_eq!(relocations[0].addend, 0x20);
        assert_eq!(relocations[1].kind, R_X86_64_GLOB_DAT);
        assert_eq!(relocations[1].symbol, 2);
    }

    #[test]
    fn accepts_shared_object_without_entry() {
        let mut elf = dynamic_image();
        elf[24..32].copy_from_slice(&0u64.to_le_bytes());
        let module = parse_dynamic(&elf).expect("shared object without an entry point");
        assert_eq!(module.entry, 0);
    }

    #[test]
    fn rejects_image_without_dynamic_section() {
        let elf = image(0x80_0000_0000, EM_X86_64, [0x7f, b'E', b'L', b'F'], 128);
        assert_eq!(parse_dynamic(&elf).err(), Some(Error::NoDynamicSegment));
    }
}
