#![cfg_attr(not(test), no_std)]

//! Crash-safe on-disk layout for VANTHEOR FS and the A/B boot-slot state machine.
//!
//! The format keeps a small, fixed file table in two redundant metadata blocks.
//! A commit writes the entire newer block and flushes the device, so a power
//! loss either keeps the previous block intact or publishes the new one.
//! File payloads live in fixed per-slot regions and carry a CRC-32, which makes
//! a torn payload write detectable instead of silently corrupt.
//!
//! Version 3 stores the absolute path of every file (`/apps/worker`,
//! `/home/note`, `/boot/state`) instead of a flat name, so the volume carries a
//! real directory hierarchy, and each table slot has room for an Ed25519
//! signature over the path plus the SHA-512 digest of the payload. Signatures
//! let the kernel trust installed programs even though the volume is mutable:
//! a byte changed on disk can keep its CRC intact and still fail verification.
//!
//! Only `core` and the dependency-free [`vantheor_ed25519`] crate are used, so
//! the same code runs in the kernel and in host tests. All hardware access is
//! expressed through [`BlockDevice`].

use core::ops::Range;

pub const SECTOR: usize = 512;
pub const METADATA_BLOCKS: u64 = 2;
pub const MAX_FILES: usize = 32;
/// Slot indexes an allocation may choose from.
///
/// The format itself does not partition its table: a caller that wants the
/// volume split into regions (system state first, user data after) passes the
/// slot range for the region, and the allocator only ever looks there.
pub type Slots = Range<usize>;
/// Longest absolute path stored in one table slot.
pub const MAX_PATH: usize = 64;
pub const PATH_BYTES: usize = MAX_PATH;
pub const SIGNATURE_BYTES: usize = 64;
pub const PUBLIC_KEY_BYTES: usize = 32;
pub const FILE_SECTORS: u64 = 32;
pub const MAX_FILE_BYTES: usize = SECTOR * FILE_SECTORS as usize;

const HEADER_BYTES: usize = 32;
const ENTRY_BYTES: usize = 256;
/// A metadata block must hold the header plus every 256-byte slot.
pub const SECTORS_PER_BLOCK: usize = 17;
pub const METADATA_BYTES: usize = SECTOR * SECTORS_PER_BLOCK;
pub const DATA_START: u64 = METADATA_BLOCKS * SECTORS_PER_BLOCK as u64;
pub const MIN_SECTORS: u64 = DATA_START + MAX_FILES as u64 * FILE_SECTORS;
pub const MAGIC: [u8; 8] = *b"VTHRFS01";
/// On-disk layout version. Version 2 widened each file slot from 8 to 32
/// sectors so installed executables fit alongside plain text files. Version 3
/// replaced flat names with paths and added the per-file signature.
pub const VERSION: u32 = 3;
pub const NO_SLOT: u8 = 0xff;
pub const MAX_TRIES: u8 = 2;

const CRC_OFFSET: usize = 28;
// Byte offsets inside one 256-byte table slot.
const PATH_OFFSET: usize = 0;
const PATH_LEN_OFFSET: usize = MAX_PATH;
const FLAGS_OFFSET: usize = MAX_PATH + 1;
const LEN_OFFSET: usize = MAX_PATH + 4;
const CRC32_OFFSET: usize = MAX_PATH + 8;
const LBA_OFFSET: usize = MAX_PATH + 16;
const SIGNATURE_OFFSET: usize = MAX_PATH + 24;
const FLAG_USED: u8 = 1 << 0;
const FLAG_SIGNED: u8 = 1 << 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Neither metadata block contains a valid VANTHEOR FS image.
    Unformatted,
    /// The block device rejected a transfer.
    Io,
    /// A checksum or a structural invariant failed.
    Corrupt,
    /// No free file slot is left.
    NoSpace,
    /// The path is not absolute, not canonical, or longer than [`MAX_PATH`].
    NameTooLong,
    /// The payload does not fit into [`MAX_FILE_BYTES`].
    FileTooLarge,
    /// The caller-provided read buffer is smaller than the stored file.
    BufferTooSmall,
    /// The name is not present in the file table.
    NotFound,
    /// The file carries no signature, so it cannot be trusted as installed code.
    Unsigned,
    /// The stored signature does not match the path and payload on disk.
    BadSignature,
}

/// Sector-oriented block device used by the on-disk format.
pub trait BlockDevice {
    /// Total addressable 512-byte sectors.
    fn sectors(&self) -> u64;
    /// Reads whole sectors starting at `lba` into `out`.
    fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<(), Error>;
    /// Writes whole sectors starting at `lba` from `data`.
    fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), Error>;
    /// Flushes device write caches.
    fn flush(&mut self) -> Result<(), Error>;
}

/// Table-free CRC-32 (IEEE 802.3, reflected polynomial 0xedb88320).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// One file-table entry. Payload storage is implied by the entry index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub used: bool,
    /// True when [`Entry::signature`] holds a signature over path and payload.
    pub signed: bool,
    pub path: [u8; PATH_BYTES],
    pub path_len: usize,
    pub len: usize,
    pub crc32: u32,
    pub signature: [u8; SIGNATURE_BYTES],
}

pub const EMPTY_ENTRY: Entry = Entry {
    used: false,
    signed: false,
    path: [0u8; PATH_BYTES],
    path_len: 0,
    len: 0,
    crc32: 0,
    signature: [0u8; SIGNATURE_BYTES],
};

impl Entry {
    pub fn path(&self) -> &[u8] {
        &self.path[..self.path_len]
    }
}

/// True when `path` is an absolute, canonical volume path.
///
/// The table stores the full path, so the checks mirror the VFS rules: one
/// leading slash, no trailing slash, no empty, `.` or `..` components.
fn valid_path(path: &[u8]) -> bool {
    if path.is_empty() || path[0] != b'/' || path.len() > MAX_PATH {
        return false;
    }
    if path.len() > 1 && path[path.len() - 1] == b'/' {
        return false;
    }
    for component in path[1..].split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." || component == b".." {
            return false;
        }
    }
    true
}

/// Directory that contains `path`; `/` for a top-level file.
pub fn parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(0) | None => b"/",
        Some(index) => &path[..index],
    }
}

/// Signed message for one file: the zero-padded path followed by the SHA-512
/// digest of the payload.
///
/// Binding the path means a payload cannot be renamed or moved inside the
/// volume without invalidating its signature, and hashing the payload keeps the
/// verification buffer small enough for the kernel stack.
fn signature_message(path: &[u8], payload: &[u8]) -> [u8; MAX_PATH + 64] {
    let mut message = [0u8; MAX_PATH + 64];
    let take = path.len().min(MAX_PATH);
    message[..take].copy_from_slice(&path[..take]);
    message[MAX_PATH..].copy_from_slice(&vantheor_ed25519::sha512(payload));
    message
}

/// Signs `payload` at `path` with the Ed25519 seed used by the build script.
pub fn sign_payload(
    seed: &[u8; vantheor_ed25519::SEED_BYTES],
    path: &[u8],
    payload: &[u8],
) -> [u8; SIGNATURE_BYTES] {
    vantheor_ed25519::sign(seed, &signature_message(path, payload))
}

/// Verifies a stored signature against the path and payload read back from disk.
pub fn verify_payload(
    public_key: &[u8; PUBLIC_KEY_BYTES],
    path: &[u8],
    payload: &[u8],
    signature: &[u8; SIGNATURE_BYTES],
) -> bool {
    vantheor_ed25519::verify(public_key, &signature_message(path, payload), signature)
}

/// Decoded file table plus the metadata block that currently owns it.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub seq: u64,
    pub slot: u8,
    entries: [Entry; MAX_FILES],
}

impl Image {
    pub const fn empty() -> Self {
        Self {
            seq: 0,
            slot: 0,
            entries: [EMPTY_ENTRY; MAX_FILES],
        }
    }

    pub fn used(&self) -> usize {
        self.entries.iter().filter(|entry| entry.used).count()
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.used)
    }

    /// Used slots paired with the slot index that owns their payload region.
    pub fn slots(&self) -> impl Iterator<Item = (usize, &Entry)> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.used)
    }

    pub fn find(&self, path: &[u8]) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.used && entry.path() == path)
    }

    fn find_index(&self, path: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.used && entry.path() == path)
    }

    /// Slot index that owns `path`, if the table holds it.
    pub fn entry_index(&self, path: &[u8]) -> Option<usize> {
        self.find_index(path)
    }

    /// First free slot inside `slots`, or `None` when that region is full.
    pub fn free_slot(&self, slots: Slots) -> Option<usize> {
        let start = slots.start.min(MAX_FILES);
        let end = slots.end.min(MAX_FILES);
        (start..end).find(|index| !self.entries[*index].used)
    }

    /// Free slots inside `slots`.
    pub fn free_slots(&self, slots: Slots) -> usize {
        let start = slots.start.min(MAX_FILES);
        let end = slots.end.min(MAX_FILES);
        (start..end)
            .filter(|index| !self.entries[*index].used)
            .count()
    }

    /// Inserts or replaces an unsigned `path` in the table; the caller owns
    /// payload I/O. Unsigned files are user data and cannot live under a tree
    /// the kernel only trusts when signed.
    pub fn put(&mut self, path: &[u8], len: usize, crc: u32) -> Result<usize, Error> {
        self.put_entry(path, len, crc, None, None)
    }

    /// Inserts or replaces `path` together with its Ed25519 signature.
    pub fn put_signed(
        &mut self,
        path: &[u8],
        len: usize,
        crc: u32,
        signature: &[u8; SIGNATURE_BYTES],
    ) -> Result<usize, Error> {
        self.put_entry(path, len, crc, Some(signature), None)
    }

    /// Inserts or replaces an unsigned `path`, allocating new files only from
    /// the given slot range. An existing file keeps its slot, so rewriting a
    /// file never moves it across a region boundary.
    pub fn put_in(
        &mut self,
        path: &[u8],
        len: usize,
        crc: u32,
        slots: Slots,
    ) -> Result<usize, Error> {
        self.put_entry(path, len, crc, None, Some(slots))
    }

    /// Signed variant of [`Image::put_in`].
    pub fn put_signed_in(
        &mut self,
        path: &[u8],
        len: usize,
        crc: u32,
        signature: &[u8; SIGNATURE_BYTES],
        slots: Slots,
    ) -> Result<usize, Error> {
        self.put_entry(path, len, crc, Some(signature), Some(slots))
    }

    fn put_entry(
        &mut self,
        path: &[u8],
        len: usize,
        crc: u32,
        signature: Option<&[u8; SIGNATURE_BYTES]>,
        slots: Option<Slots>,
    ) -> Result<usize, Error> {
        if !valid_path(path) {
            return Err(Error::NameTooLong);
        }
        if len > MAX_FILE_BYTES {
            return Err(Error::FileTooLarge);
        }
        let index = match self.find_index(path) {
            Some(index) => index,
            None => match slots {
                Some(range) => self.free_slot(range).ok_or(Error::NoSpace)?,
                None => self
                    .entries
                    .iter()
                    .position(|entry| !entry.used)
                    .ok_or(Error::NoSpace)?,
            },
        };
        let entry = &mut self.entries[index];
        *entry = EMPTY_ENTRY;
        entry.used = true;
        entry.path[..path.len()].copy_from_slice(path);
        entry.path_len = path.len();
        entry.len = len;
        entry.crc32 = crc;
        if let Some(signature) = signature {
            entry.signed = true;
            entry.signature = *signature;
        }
        Ok(index)
    }

    pub fn remove(&mut self, path: &[u8]) -> Result<(), Error> {
        let index = self.find_index(path).ok_or(Error::NotFound)?;
        self.entries[index] = EMPTY_ENTRY;
        Ok(())
    }

    /// Sector of the payload region owned by table entry `index`.
    pub fn data_lba(index: usize) -> u64 {
        DATA_START + index as u64 * FILE_SECTORS
    }

    pub fn encode(&self, seq: u64, out: &mut [u8; METADATA_BYTES]) {
        out.fill(0);
        out[..8].copy_from_slice(&MAGIC);
        out[8..12].copy_from_slice(&VERSION.to_le_bytes());
        out[12..20].copy_from_slice(&seq.to_le_bytes());
        out[20..24].copy_from_slice(&(self.used() as u32).to_le_bytes());
        for (index, entry) in self.entries.iter().enumerate() {
            if !entry.used {
                continue;
            }
            let offset = HEADER_BYTES + index * ENTRY_BYTES;
            let slot = &mut out[offset..offset + ENTRY_BYTES];
            slot[PATH_OFFSET..PATH_OFFSET + PATH_BYTES].copy_from_slice(&entry.path);
            slot[PATH_LEN_OFFSET] = entry.path_len as u8;
            slot[FLAGS_OFFSET] = FLAG_USED
                | if entry.signed { FLAG_SIGNED } else { 0 };
            slot[LEN_OFFSET..LEN_OFFSET + 4].copy_from_slice(&(entry.len as u32).to_le_bytes());
            slot[CRC32_OFFSET..CRC32_OFFSET + 4].copy_from_slice(&entry.crc32.to_le_bytes());
            let lba = Self::data_lba(index);
            slot[LBA_OFFSET..LBA_OFFSET + 8].copy_from_slice(&lba.to_le_bytes());
            slot[SIGNATURE_OFFSET..SIGNATURE_OFFSET + SIGNATURE_BYTES]
                .copy_from_slice(&entry.signature);
        }
        let checksum = crc32(&out[..METADATA_BYTES]);
        out[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&checksum.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < METADATA_BYTES {
            return Err(Error::Corrupt);
        }
        if bytes[..8] != MAGIC {
            return Err(Error::Unformatted);
        }
        let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if version != VERSION {
            return Err(Error::Corrupt);
        }
        let stored = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
        // The recorded checksum covers the block with its own field zeroed.
        let mut check = [0u8; METADATA_BYTES];
        check.copy_from_slice(&bytes[..METADATA_BYTES]);
        check[CRC_OFFSET..CRC_OFFSET + 4].fill(0);
        if crc32(&check) != stored {
            return Err(Error::Corrupt);
        }
        let seq = u64::from_le_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19],
        ]);
        let count = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
        if count > MAX_FILES {
            return Err(Error::Corrupt);
        }
        let mut image = Image::empty();
        image.seq = seq;
        let mut used = 0usize;
        for index in 0..MAX_FILES {
            let offset = HEADER_BYTES + index * ENTRY_BYTES;
            let slot = &bytes[offset..offset + ENTRY_BYTES];
            let flags = slot[FLAGS_OFFSET];
            if flags & FLAG_USED == 0 {
                continue;
            }
            let path_len = usize::from(slot[PATH_LEN_OFFSET]);
            if path_len == 0 || path_len > MAX_PATH {
                return Err(Error::Corrupt);
            }
            let path = &slot[PATH_OFFSET..PATH_OFFSET + path_len];
            if !valid_path(path) {
                return Err(Error::Corrupt);
            }
            let len = u32::from_le_bytes([
                slot[LEN_OFFSET],
                slot[LEN_OFFSET + 1],
                slot[LEN_OFFSET + 2],
                slot[LEN_OFFSET + 3],
            ]) as usize;
            if len > MAX_FILE_BYTES {
                return Err(Error::Corrupt);
            }
            let crc = u32::from_le_bytes([
                slot[CRC32_OFFSET],
                slot[CRC32_OFFSET + 1],
                slot[CRC32_OFFSET + 2],
                slot[CRC32_OFFSET + 3],
            ]);
            let lba = u64::from_le_bytes([
                slot[LBA_OFFSET],
                slot[LBA_OFFSET + 1],
                slot[LBA_OFFSET + 2],
                slot[LBA_OFFSET + 3],
                slot[LBA_OFFSET + 4],
                slot[LBA_OFFSET + 5],
                slot[LBA_OFFSET + 6],
                slot[LBA_OFFSET + 7],
            ]);
            if lba != Image::data_lba(index) {
                return Err(Error::Corrupt);
            }
            let entry = &mut image.entries[index];
            entry.used = true;
            entry.path[..path_len].copy_from_slice(path);
            entry.path_len = path_len;
            entry.len = len;
            entry.crc32 = crc;
            if flags & FLAG_SIGNED != 0 {
                entry.signed = true;
                entry
                    .signature
                    .copy_from_slice(&slot[SIGNATURE_OFFSET..SIGNATURE_OFFSET + SIGNATURE_BYTES]);
            }
            used += 1;
        }
        if used != count {
            return Err(Error::Corrupt);
        }
        Ok(image)
    }
}

/// Reads the valid metadata block with the highest sequence number.
pub fn mount(device: &mut dyn BlockDevice) -> Result<Image, Error> {
    if device.sectors() < MIN_SECTORS {
        return Err(Error::Unformatted);
    }
    let mut best: Option<Image> = None;
    for slot in 0..METADATA_BLOCKS {
        let mut block = [0u8; METADATA_BYTES];
        if read_block(device, slot * SECTORS_PER_BLOCK as u64, &mut block).is_err() {
            continue;
        }
        if let Ok(mut image) = Image::decode(&block) {
            image.slot = slot as u8;
            if best.map_or(true, |current| image.seq > current.seq) {
                best = Some(image);
            }
        }
    }
    best.ok_or(Error::Unformatted)
}

/// Writes `image` to the alternate metadata block and adopts the new sequence.
pub fn commit(device: &mut dyn BlockDevice, image: &mut Image) -> Result<(), Error> {
    if device.sectors() < MIN_SECTORS {
        return Err(Error::Io);
    }
    let target = u64::from(1 - image.slot);
    let mut block = [0u8; METADATA_BYTES];
    image.encode(image.seq + 1, &mut block);
    write_block(device, target * SECTORS_PER_BLOCK as u64, &block)?;
    device.flush()?;
    image.seq += 1;
    image.slot = target as u8;
    Ok(())
}

/// Creates an empty filesystem on a blank device.
pub fn format(device: &mut dyn BlockDevice) -> Result<Image, Error> {
    if device.sectors() < MIN_SECTORS {
        return Err(Error::Io);
    }
    // A blank device is declared valid at sequence 1 so an interrupted format
    // still leaves one usable metadata block behind.
    let mut image = Image::empty();
    let mut block = [0u8; METADATA_BYTES];
    image.encode(1, &mut block);
    write_block(device, 0, &block)?;
    device.flush()?;
    image.seq = 1;
    image.slot = 0;
    commit(device, &mut image)?;
    Ok(image)
}

/// Writes a payload into the region owned by `path`, then publishes it.
pub fn store_file(
    device: &mut dyn BlockDevice,
    image: &mut Image,
    path: &[u8],
    data: &[u8],
) -> Result<(), Error> {
    store_file_in(device, image, path, data, 0..MAX_FILES)
}

/// Writes a payload, allocating a new file only from `slots`.
pub fn store_file_in(
    device: &mut dyn BlockDevice,
    image: &mut Image,
    path: &[u8],
    data: &[u8],
    slots: Slots,
) -> Result<(), Error> {
    if !valid_path(path) {
        return Err(Error::NameTooLong);
    }
    if data.len() > MAX_FILE_BYTES {
        return Err(Error::FileTooLarge);
    }
    let index = match image.entry_index(path) {
        Some(index) => index,
        None => image.put_in(path, 0, 0, slots.clone())?,
    };
    write_payload(device, index, data)?;
    // Payload first, then the metadata block: a torn payload is reported as
    // corrupt by the CRC instead of being mistaken for valid content.
    device.flush()?;
    image.put_in(path, data.len(), crc32(data), slots)?;
    commit(device, image)
}

/// Writes a payload together with a signature that the caller already holds.
///
/// The signature is verified against `public_key` *before* the bytes reach the
/// disk, so the kernel can never install a payload that would later fail
/// verification. Unsigned writes go through [`store_file`].
pub fn store_signed_file(
    device: &mut dyn BlockDevice,
    image: &mut Image,
    path: &[u8],
    data: &[u8],
    public_key: &[u8; PUBLIC_KEY_BYTES],
    signature: &[u8; SIGNATURE_BYTES],
) -> Result<(), Error> {
    store_signed_file_in(
        device,
        image,
        path,
        data,
        public_key,
        signature,
        0..MAX_FILES,
    )
}

/// Signed variant of [`store_file_in`].
pub fn store_signed_file_in(
    device: &mut dyn BlockDevice,
    image: &mut Image,
    path: &[u8],
    data: &[u8],
    public_key: &[u8; PUBLIC_KEY_BYTES],
    signature: &[u8; SIGNATURE_BYTES],
    slots: Slots,
) -> Result<(), Error> {
    if !valid_path(path) {
        return Err(Error::NameTooLong);
    }
    if data.len() > MAX_FILE_BYTES {
        return Err(Error::FileTooLarge);
    }
    if !verify_payload(public_key, path, data, signature) {
        return Err(Error::BadSignature);
    }
    let index = match image.entry_index(path) {
        Some(index) => index,
        None => image.put_signed_in(path, 0, 0, signature, slots.clone())?,
    };
    write_payload(device, index, data)?;
    device.flush()?;
    image.put_signed_in(path, data.len(), crc32(data), signature, slots)?;
    commit(device, image)
}

fn write_payload(
    device: &mut dyn BlockDevice,
    index: usize,
    data: &[u8],
) -> Result<(), Error> {
    let base = Image::data_lba(index);
    let mut chunk = [0u8; SECTOR];
    let mut written = 0usize;
    for sector in 0..FILE_SECTORS {
        chunk.fill(0);
        let remaining = data.len().saturating_sub(written);
        let take = remaining.min(SECTOR);
        chunk[..take].copy_from_slice(&data[written..written + take]);
        device.write(base + sector, &chunk)?;
        written += take;
    }
    Ok(())
}

/// Reads and CRC-checks the payload stored under `path`.
pub fn read_file(
    device: &mut dyn BlockDevice,
    image: &Image,
    path: &[u8],
    out: &mut [u8],
) -> Result<usize, Error> {
    let entry = *image.find(path).ok_or(Error::NotFound)?;
    if out.len() < entry.len {
        return Err(Error::BufferTooSmall);
    }
    let base = Image::data_lba(image.find_index(path).ok_or(Error::NotFound)?);
    let mut chunk = [0u8; SECTOR];
    let mut copied = 0usize;
    while copied < entry.len {
        device.read(base + (copied / SECTOR) as u64, &mut chunk)?;
        let take = (entry.len - copied).min(SECTOR);
        out[copied..copied + take].copy_from_slice(&chunk[..take]);
        copied += take;
    }
    if crc32(&out[..entry.len]) != entry.crc32 {
        return Err(Error::Corrupt);
    }
    Ok(entry.len)
}

/// Reads a payload and verifies the stored Ed25519 signature over it.
///
/// This is the read path for installed code: the CRC only proves the bytes are
/// not torn, while the signature proves they are the bytes the build signed.
pub fn read_signed_file(
    device: &mut dyn BlockDevice,
    image: &Image,
    path: &[u8],
    out: &mut [u8],
    public_key: &[u8; PUBLIC_KEY_BYTES],
) -> Result<usize, Error> {
    let len = read_file(device, image, path, out)?;
    let entry = image.find(path).ok_or(Error::NotFound)?;
    if !entry.signed {
        return Err(Error::Unsigned);
    }
    if !verify_payload(public_key, path, &out[..len], &entry.signature) {
        return Err(Error::BadSignature);
    }
    Ok(len)
}

/// Deletes a file and publishes the new table; the payload region is untouched.
pub fn remove_file(
    device: &mut dyn BlockDevice,
    image: &mut Image,
    path: &[u8],
) -> Result<(), Error> {
    image.remove(path)?;
    commit(device, image)
}

fn read_block(
    device: &mut dyn BlockDevice,
    lba: u64,
    out: &mut [u8; METADATA_BYTES],
) -> Result<(), Error> {
    for sector in 0..SECTORS_PER_BLOCK {
        let offset = sector * SECTOR;
        device.read(lba + sector as u64, &mut out[offset..offset + SECTOR])?;
    }
    Ok(())
}

fn write_block(
    device: &mut dyn BlockDevice,
    lba: u64,
    data: &[u8; METADATA_BYTES],
) -> Result<(), Error> {
    for sector in 0..SECTORS_PER_BLOCK {
        let offset = sector * SECTOR;
        device.write(lba + sector as u64, &data[offset..offset + SECTOR])?;
    }
    Ok(())
}

/// Which half of the A/B pair is active.
pub fn slot_name(slot: u8) -> &'static str {
    match slot {
        0 => "A",
        1 => "B",
        _ => "none",
    }
}

/// Outcome of a boot-slot state transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boot {
    Normal,
    Pending,
    Confirmed,
    RolledBack,
}

/// Persistent boot-slot metadata used to implement staged updates and rollback.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BootSlot {
    pub boots: u64,
    /// Slot this boot runs from.
    pub active: u8,
    /// Slot a staged update wants to boot next, if any.
    pub pending: Option<u8>,
    /// Consecutive unconfirmed boots of `pending`.
    pub tries: u8,
    /// Slot to return to when a pending update keeps failing.
    pub previous: u8,
    /// One-shot demo flag: stage `pending` on the next storage-ready boot.
    pub auto_stage: bool,
}

impl BootSlot {
    pub const fn initial() -> Self {
        Self {
            boots: 0,
            active: 0,
            pending: None,
            tries: 0,
            previous: 0,
            auto_stage: true,
        }
    }

    /// Applies one boot: counts it, activates a pending slot, or rolls back.
    pub fn begin(&mut self) -> Boot {
        self.boots = self.boots.saturating_add(1);
        match self.pending {
            Some(slot) => {
                self.tries = self.tries.saturating_add(1);
                if self.tries > MAX_TRIES {
                    self.active = self.previous;
                    self.pending = None;
                    self.tries = 0;
                    Boot::RolledBack
                } else {
                    self.active = slot;
                    Boot::Pending
                }
            }
            None => Boot::Normal,
        }
    }

    /// Marks the running slot healthy. A pending update is only cleared once
    /// the slot that booted *is* that pending slot, so confirming the current
    /// boot never cancels an update that is waiting for the next reboot.
    pub fn confirm(&mut self) -> Boot {
        if self.pending == Some(self.active) {
            self.pending = None;
            self.tries = 0;
            Boot::Confirmed
        } else {
            Boot::Normal
        }
    }

    /// Stages `slot` while remembering the current slot for rollback.
    pub fn stage(&mut self, slot: u8) {
        self.previous = self.active;
        self.pending = Some(slot);
        self.tries = 0;
    }

    pub fn encode(&self) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&self.boots.to_le_bytes());
        bytes[8] = self.active;
        bytes[9] = self.pending.unwrap_or(NO_SLOT);
        bytes[10] = self.tries;
        bytes[11] = self.previous;
        bytes[12] = u8::from(self.auto_stage);
        let checksum = crc32(&bytes[..16]);
        bytes[16..20].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 20 {
            return None;
        }
        let stored = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        if crc32(&bytes[..16]) != stored {
            return None;
        }
        let boots = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let pending = match bytes[9] {
            0 => Some(0),
            1 => Some(1),
            NO_SLOT => None,
            _ => return None,
        };
        if bytes[8] > 1 || bytes[11] > 1 {
            return None;
        }
        Some(Self {
            boots,
            active: bytes[8],
            pending,
            tries: bytes[10],
            previous: bytes[11],
            auto_stage: bytes[12] != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemoryDisk {
        bytes: Vec<u8>,
    }

    impl MemoryDisk {
        fn new(sectors: u64) -> Self {
            Self {
                bytes: vec![0u8; sectors as usize * SECTOR],
            }
        }
    }

    impl BlockDevice for MemoryDisk {
        fn sectors(&self) -> u64 {
            (self.bytes.len() / SECTOR) as u64
        }

        fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<(), Error> {
            let start = (lba as usize) * SECTOR;
            let end = start + out.len();
            if out.is_empty() || out.len() % SECTOR != 0 || end > self.bytes.len() {
                return Err(Error::Io);
            }
            out.copy_from_slice(&self.bytes[start..end]);
            Ok(())
        }

        fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), Error> {
            let start = (lba as usize) * SECTOR;
            let end = start + data.len();
            if data.is_empty() || data.len() % SECTOR != 0 || end > self.bytes.len() {
                return Err(Error::Io);
            }
            self.bytes[start..end].copy_from_slice(data);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Error> {
            Ok(())
        }
    }

    fn blank() -> MemoryDisk {
        MemoryDisk::new(MIN_SECTORS + 64)
    }

    #[test]
    fn crc32_matches_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn format_mount_and_capacity_checks() {
        let mut disk = blank();
        assert_eq!(mount(&mut disk).unwrap_err(), Error::Unformatted);
        let image = format(&mut disk).unwrap();
        assert_eq!(image.seq, 2);
        assert_eq!(image.used(), 0);
        let mounted = mount(&mut disk).unwrap();
        assert_eq!(mounted.seq, 2);
        let mut small = MemoryDisk::new(MIN_SECTORS - 1);
        assert_eq!(format(&mut small).unwrap_err(), Error::Io);
    }

    #[test]
    fn files_survive_remount_and_verify_crc() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        store_file(&mut disk, &mut image, b"/boot/state", b"boots=7 slot=A").unwrap();
        store_file(&mut disk, &mut image, b"/etc/motd", b"hello vantheor fs").unwrap();
        let mounted = mount(&mut disk).unwrap();
        assert_eq!(mounted.used(), 2);
        let mut buffer = [0u8; MAX_FILE_BYTES];
        let len = read_file(&mut disk, &mounted, b"/boot/state", &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"boots=7 slot=A");
        // Flip one payload byte: the CRC must expose the torn write.
        disk.bytes[(DATA_START as usize) * SECTOR + 3] ^= 0x40;
        assert_eq!(
            read_file(&mut disk, &mounted, b"/boot/state", &mut buffer),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn newest_metadata_block_wins_and_a_torn_copy_falls_back() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        store_file(&mut disk, &mut image, b"/apps/one", b"first").unwrap();
        let slot_of_one = image.slot;
        store_file(&mut disk, &mut image, b"/home/two", b"second").unwrap();
        assert_ne!(image.slot, slot_of_one);
        assert_eq!(mount(&mut disk).unwrap().used(), 2);
        // Zero the newest metadata block: the older block still has "one".
        let start = usize::from(image.slot) * METADATA_BYTES;
        disk.bytes[start..start + METADATA_BYTES].fill(0);
        let older = mount(&mut disk).unwrap();
        assert_eq!(older.used(), 1);
        let mut buffer = [0u8; MAX_FILE_BYTES];
        assert_eq!(
            read_file(&mut disk, &older, b"/apps/one", &mut buffer).unwrap(),
            5
        );
        assert_eq!(
            read_file(&mut disk, &older, b"/home/two", &mut buffer),
            Err(Error::NotFound)
        );
    }

    #[test]
    fn overwrite_reuses_the_table_entry() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        store_file(&mut disk, &mut image, b"/home/state", b"one").unwrap();
        let seq = image.seq;
        store_file(&mut disk, &mut image, b"/home/state", b"two longer").unwrap();
        assert_eq!(image.used(), 1);
        assert!(image.seq > seq);
        let mut buffer = [0u8; MAX_FILE_BYTES];
        let len = read_file(&mut disk, &image, b"/home/state", &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"two longer");
    }

    #[test]
    fn stores_hierarchical_paths_and_derives_parents() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        store_file(&mut disk, &mut image, b"/apps/worker", b"elf").unwrap();
        store_file(&mut disk, &mut image, b"/apps/nested/tool", b"deep").unwrap();
        store_file(&mut disk, &mut image, b"/home/user/note", b"hello").unwrap();
        let mounted = mount(&mut disk).unwrap();
        let mut buffer = [0u8; MAX_FILE_BYTES];
        assert_eq!(
            read_file(&mut disk, &mounted, b"/apps/nested/tool", &mut buffer).unwrap(),
            4
        );
        assert_eq!(parent(b"/apps/worker"), b"/apps");
        assert_eq!(parent(b"/apps/nested/tool"), b"/apps/nested");
        assert_eq!(parent(b"/home"), b"/");
        // A flat name from the version 2 layout is no longer a valid path.
        assert_eq!(
            store_file(&mut disk, &mut image, b"A_worker", b"x"),
            Err(Error::NameTooLong)
        );
    }

    #[test]
    fn signatures_bind_path_and_payload() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        let seed = [7u8; 32];
        let public = vantheor_ed25519::public_key(&seed);
        let payload = b"native program bytes";
        let signature = sign_payload(&seed, b"/apps/worker", payload);
        store_signed_file(
            &mut disk,
            &mut image,
            b"/apps/worker",
            payload,
            &public,
            &signature,
        )
        .unwrap();

        let mounted = mount(&mut disk).unwrap();
        assert!(mounted.find(b"/apps/worker").unwrap().signed);
        let mut buffer = [0u8; MAX_FILE_BYTES];
        let len = read_signed_file(
            &mut disk,
            &mounted,
            b"/apps/worker",
            &mut buffer,
            &public,
        )
        .unwrap();
        assert_eq!(&buffer[..len], payload);

        // A signature made for another path must not authorize this one.
        let relocated = sign_payload(&seed, b"/apps/other", payload);
        assert_eq!(
            store_signed_file(
                &mut disk,
                &mut image,
                b"/apps/worker",
                payload,
                &public,
                &relocated
            ),
            Err(Error::BadSignature)
        );

        // Unsigned user data is readable but never trusted as installed code.
        store_file(&mut disk, &mut image, b"/home/note", b"user text").unwrap();
        let mounted = mount(&mut disk).unwrap();
        assert_eq!(
            read_signed_file(&mut disk, &mounted, b"/home/note", &mut buffer, &public),
            Err(Error::Unsigned)
        );
        assert_eq!(
            read_file(&mut disk, &mounted, b"/home/note", &mut buffer).unwrap(),
            9
        );
    }

    #[test]
    fn rejects_bad_paths_oversized_files_and_missing_entries() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        for path in [
            &b""[..],
            b"relative",
            b"/trailing/",
            b"//double",
            b"/dot/./name",
            b"/up/../name",
        ] {
            assert_eq!(
                store_file(&mut disk, &mut image, path, b"x"),
                Err(Error::NameTooLong),
                "{path:?}"
            );
        }
        let mut long = [b'a'; MAX_PATH + 1];
        long[0] = b'/';
        assert_eq!(
            store_file(&mut disk, &mut image, &long, b"x"),
            Err(Error::NameTooLong)
        );
        let oversized = [0u8; MAX_FILE_BYTES + 1];
        assert_eq!(
            store_file(&mut disk, &mut image, b"/apps/big", &oversized),
            Err(Error::FileTooLarge)
        );
        let mut buffer = [0u8; 4];
        assert_eq!(
            read_file(&mut disk, &image, b"/apps/none", &mut buffer),
            Err(Error::NotFound)
        );
        store_file(&mut disk, &mut image, b"/home/tiny", b"payload").unwrap();
        assert_eq!(
            read_file(&mut disk, &image, b"/home/tiny", &mut buffer),
            Err(Error::BufferTooSmall)
        );
    }

    #[test]
    fn capacity_is_reported_when_the_table_is_full() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        for index in 0..MAX_FILES {
            let path = [
                b'/',
                b'f',
                b'0' + (index / 10) as u8,
                b'0' + (index % 10) as u8,
            ];
            store_file(&mut disk, &mut image, &path, b"x").unwrap();
        }
        assert_eq!(
            store_file(&mut disk, &mut image, b"/extra", b"x"),
            Err(Error::NoSpace)
        );
        remove_file(&mut disk, &mut image, b"/f00").unwrap();
        store_file(&mut disk, &mut image, b"/extra", b"x").unwrap();
    }

    #[test]
    fn slot_ranges_partition_the_table() {
        let mut disk = blank();
        let mut image = format(&mut disk).unwrap();
        let system = 0..4;
        let user = 4..MAX_FILES;
        store_file_in(
            &mut disk,
            &mut image,
            b"/boot/state",
            b"state",
            system.clone(),
        )
        .unwrap();
        store_file_in(&mut disk, &mut image, b"/apps/worker", b"elf", user.clone()).unwrap();
        assert_eq!(image.entry_index(b"/boot/state"), Some(0));
        assert_eq!(image.entry_index(b"/apps/worker"), Some(4));
        for slot in 1..4 {
            let path = [b'/', b'b', b'0' + slot as u8];
            store_file_in(&mut disk, &mut image, &path, b"x", system.clone()).unwrap();
        }
        assert_eq!(image.free_slots(system.clone()), 0);
        assert_eq!(
            store_file_in(&mut disk, &mut image, b"/boot/extra", b"x", system.clone()),
            Err(Error::NoSpace)
        );
        // Rewriting keeps the existing slot even when its region is full.
        store_file_in(
            &mut disk,
            &mut image,
            b"/boot/state",
            b"state2",
            system.clone(),
        )
        .unwrap();
        assert_eq!(image.entry_index(b"/boot/state"), Some(0));
        // An exhausted range never falls back to free slots outside it.
        assert_eq!(
            store_file_in(&mut disk, &mut image, b"/home/a", b"x", 4..4),
            Err(Error::NoSpace)
        );
        assert_eq!(image.used(), 5);
    }

    #[test]
    fn boot_slot_state_machine_confirms_and_rolls_back() {
        let mut slot = BootSlot::initial();
        assert_eq!(slot.begin(), Boot::Normal);
        assert_eq!(slot.boots, 1);
        slot.stage(1);
        assert_eq!(slot.begin(), Boot::Pending);
        assert_eq!(slot.active, 1);
        assert_eq!(slot.confirm(), Boot::Confirmed);
        assert_eq!(slot.pending, None);
        assert_eq!(slot.begin(), Boot::Normal);

        slot.stage(0);
        assert_eq!(slot.begin(), Boot::Pending);
        assert_eq!(slot.begin(), Boot::Pending);
        assert_eq!(slot.begin(), Boot::RolledBack);
        assert_eq!(slot.active, 1);
        assert_eq!(slot.pending, None);
        assert_eq!(slot.confirm(), Boot::Normal);
    }

    #[test]
    fn boot_slot_encoding_round_trips_and_rejects_damage() {
        let mut slot = BootSlot::initial();
        slot.begin();
        slot.stage(1);
        let bytes = slot.encode();
        let decoded = BootSlot::decode(&bytes).unwrap();
        assert_eq!(decoded.boots, slot.boots);
        assert_eq!(decoded.pending, Some(1));
        assert!(decoded.auto_stage);
        let mut damaged = bytes;
        damaged[3] ^= 0x80;
        assert!(BootSlot::decode(&damaged).is_none());
        let mut bad_slot = bytes;
        bad_slot[9] = 7;
        let checksum = crc32(&bad_slot[..16]);
        bad_slot[16..20].copy_from_slice(&checksum.to_le_bytes());
        assert!(BootSlot::decode(&bad_slot).is_none());
    }

    #[test]
    fn image_decode_rejects_magic_and_checksum_mismatches() {
        let image = Image::empty();
        let mut block = [0u8; METADATA_BYTES];
        image.encode(3, &mut block);
        assert_eq!(Image::decode(&block).unwrap().seq, 3);
        let mut bad = block;
        bad[0] = b'X';
        assert_eq!(Image::decode(&bad).unwrap_err(), Error::Unformatted);
        bad = block;
        bad[100] ^= 0x01;
        assert_eq!(Image::decode(&bad).unwrap_err(), Error::Corrupt);
    }
}
