//! Release integrity primitives shared by the build tooling and the kernel.
//!
//! The crate is deliberately dependency-free so the same SHA-256 code runs in
//! the host build script (which emits the expected digests) and inside the
//! `no_std` kernel (which verifies the embedded payloads at boot). It also
//! models the A/B update slots and the rollback state machine so the policy is
//! covered by host tests even though persistent slot storage does not exist
//! yet.

#![cfg_attr(not(test), no_std)]

/// Size of a SHA-256 digest in bytes.
pub const DIGEST_BYTES: usize = 32;
/// Size of the hexadecimal encoding of a digest.
pub const HEX_BYTES: usize = DIGEST_BYTES * 2;

pub type Digest = [u8; DIGEST_BYTES];

const ROUND_CONSTANTS: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming SHA-256 state following FIPS 180-4.
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let room = 64 - self.buffer_len;
            let take = room.min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().expect("64-byte block");
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub fn finish(mut self) -> Digest {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            for byte in &mut self.buffer[self.buffer_len..] {
                *byte = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffer = [0; 64];
            self.buffer_len = 0;
        }
        for byte in &mut self.buffer[self.buffer_len..56] {
            *byte = 0;
        }
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut digest = [0u8; DIGEST_BYTES];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut schedule = [0u32; 64];
        for (index, chunk) in block.chunks_exact(4).enumerate() {
            schedule[index] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(ROUND_CONSTANTS[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256(bytes: &[u8]) -> Digest {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish()
}

/// Size of a SHA-384 digest in bytes.
pub const DIGEST384_BYTES: usize = 48;

const ROUND_CONSTANTS_384: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

/// Streaming SHA-384 state following FIPS 180-4.
///
/// SHA-384 is the SHA-512 compression function with its own initial values and
/// its output truncated to six words. Certificate chains use it for
/// `ecdsa-with-SHA384` and `sha384WithRSAEncryption`, so the TLS client needs
/// the digest even though only SHA-256 is used for signatures it creates.
#[derive(Clone)]
pub struct Sha384 {
    state: [u64; 8],
    buffer: [u8; 128],
    buffer_len: usize,
    total_len: u128,
}

impl Sha384 {
    pub const fn new() -> Self {
        Self {
            state: [
                0xcbbb9d5dc1059ed8,
                0x629a292a367cd507,
                0x9159015a3070dd17,
                0x152fecd8f70e5939,
                0x67332667ffc00b31,
                0x8eb44a8768581511,
                0xdb0c2e0d64f98fa7,
                0x47b5481dbefa4fa4,
            ],
            buffer: [0; 128],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u128);
        if self.buffer_len > 0 {
            let room = 128 - self.buffer_len;
            let take = room.min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 128 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 128 {
            let block: [u8; 128] = data[..128].try_into().expect("128-byte block");
            self.compress(&block);
            data = &data[128..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; DIGEST384_BYTES] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 112 {
            for byte in &mut self.buffer[self.buffer_len..] {
                *byte = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffer = [0; 128];
            self.buffer_len = 0;
        }
        for byte in &mut self.buffer[self.buffer_len..112] {
            *byte = 0;
        }
        self.buffer[112..128].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut digest = [0u8; DIGEST384_BYTES];
        for (index, word) in self.state.iter().take(6).enumerate() {
            digest[index * 8..index * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self, block: &[u8; 128]) {
        let mut schedule = [0u64; 80];
        for (index, chunk) in block.chunks_exact(8).enumerate() {
            schedule[index] = u64::from_be_bytes(chunk.try_into().expect("8-byte word"));
        }
        for index in 16..80 {
            let s0 = schedule[index - 15].rotate_right(1)
                ^ schedule[index - 15].rotate_right(8)
                ^ (schedule[index - 15] >> 7);
            let s1 = schedule[index - 2].rotate_right(19)
                ^ schedule[index - 2].rotate_right(61)
                ^ (schedule[index - 2] >> 6);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for index in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let choice = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(ROUND_CONSTANTS_384[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

impl Default for Sha384 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha384(bytes: &[u8]) -> [u8; DIGEST384_BYTES] {
    let mut hasher = Sha384::new();
    hasher.update(bytes);
    hasher.finish()
}

/// Encodes a digest as lowercase hexadecimal ASCII.
pub fn encode_hex(digest: &Digest) -> [u8; HEX_BYTES] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = [0u8; HEX_BYTES];
    for (index, byte) in digest.iter().enumerate() {
        text[index * 2] = DIGITS[(byte >> 4) as usize];
        text[index * 2 + 1] = DIGITS[(byte & 0x0f) as usize];
    }
    text
}

/// Decodes 64 hexadecimal ASCII characters, rejecting any other input.
pub fn decode_hex(text: &[u8]) -> Option<Digest> {
    if text.len() != HEX_BYTES {
        return None;
    }
    let mut digest = [0u8; DIGEST_BYTES];
    for index in 0..DIGEST_BYTES {
        let high = hex_value(text[index * 2])?;
        let low = hex_value(text[index * 2 + 1])?;
        digest[index] = (high << 4) | low;
    }
    Some(digest)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Compares a digest against its lowercase or uppercase hexadecimal encoding.
pub fn hex_eq(digest: &Digest, text: &[u8]) -> bool {
    decode_hex(text).is_some_and(|decoded| &decoded == digest)
}

/// Compares two dotted numeric versions (`1.2.3`). Returns `None` if either is
/// malformed. Missing trailing components are treated as zero, so `1.2` equals
/// `1.2.0`.
pub fn compare_versions(left: &str, right: &str) -> Option<i8> {
    let mut left_parts = left.split('.');
    let mut right_parts = right.split('.');
    loop {
        let left_part = left_parts.next();
        let right_part = right_parts.next();
        if left_part.is_none() && right_part.is_none() {
            return Some(0);
        }
        let left_value = match left_part {
            Some(text) => parse_component(text)?,
            None => 0,
        };
        let right_value = match right_part {
            Some(text) => parse_component(text)?,
            None => 0,
        };
        if left_value < right_value {
            return Some(-1);
        }
        if left_value > right_value {
            return Some(1);
        }
    }
}

fn parse_component(text: &str) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for byte in text.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    Some(value)
}

/// Maximum encoded version length supported by [`Version`].
pub const VERSION_MAX: usize = 32;

#[derive(Clone, Copy, Debug)]
pub struct Version {
    bytes: [u8; VERSION_MAX],
    len: usize,
}

impl Version {
    pub const fn empty() -> Self {
        Self {
            bytes: [0; VERSION_MAX],
            len: 0,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        compare_versions(text, text)?;
        let bytes = text.as_bytes();
        if bytes.len() > VERSION_MAX {
            return None;
        }
        let mut version = Self::empty();
        version.bytes[..bytes.len()].copy_from_slice(bytes);
        version.len = bytes.len();
        Some(version)
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Version {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const fn other(self) -> Self {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Slot::A => 0,
            Slot::B => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotState {
    /// The slot holds no image.
    Empty,
    /// An image was written and digest-verified but is not active yet.
    Staged,
    /// The slot is booting and still accumulating successful-boot attempts.
    Pending,
    /// The slot booted successfully and became the trusted base.
    Confirmed,
    /// The slot failed to confirm and must not be booted again.
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub struct SlotRecord {
    pub version: Version,
    pub digest: Digest,
    pub state: SlotState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    InvalidVersion,
    DowngradeRejected,
    NoStagedSlot,
    NoRollbackTarget,
}

/// Outcome of recording one boot attempt against a pending slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootOutcome {
    Continue,
    Rollback(Slot),
}

/// A/B update policy: stage into the inactive slot, activate, count boot
/// attempts, confirm on success or roll back after the attempt budget is spent.
/// Anti-downgrade rejects staging a version that is not greater than the one
/// currently running.
pub struct UpdateManager {
    slots: [SlotRecord; 2],
    active: Slot,
    attempts: u8,
    max_attempts: u8,
}

impl UpdateManager {
    pub fn new(version: &str, digest: Digest, max_attempts: u8) -> Option<Self> {
        let parsed = Version::parse(version)?;
        Some(Self {
            slots: [
                SlotRecord {
                    version: parsed,
                    digest,
                    state: SlotState::Confirmed,
                },
                SlotRecord {
                    version: Version::empty(),
                    digest: [0; DIGEST_BYTES],
                    state: SlotState::Empty,
                },
            ],
            active: Slot::A,
            attempts: 0,
            max_attempts,
        })
    }

    pub fn active(&self) -> Slot {
        self.active
    }

    pub fn active_record(&self) -> &SlotRecord {
        &self.slots[self.active.index()]
    }

    pub fn record(&self, slot: Slot) -> &SlotRecord {
        &self.slots[slot.index()]
    }

    pub fn attempts(&self) -> u8 {
        self.attempts
    }

    pub fn stage(&mut self, version: &str, digest: Digest) -> Result<Slot, UpdateError> {
        let parsed = Version::parse(version).ok_or(UpdateError::InvalidVersion)?;
        let running = self.slots[self.active.index()].version.as_str();
        match compare_versions(parsed.as_str(), running) {
            Some(order) if order > 0 => {}
            Some(_) => return Err(UpdateError::DowngradeRejected),
            None => return Err(UpdateError::InvalidVersion),
        }
        let inactive = self.active.other();
        self.slots[inactive.index()] = SlotRecord {
            version: parsed,
            digest,
            state: SlotState::Staged,
        };
        Ok(inactive)
    }

    pub fn activate_staged(&mut self) -> Result<Slot, UpdateError> {
        let inactive = self.active.other();
        if self.slots[inactive.index()].state != SlotState::Staged {
            return Err(UpdateError::NoStagedSlot);
        }
        self.slots[inactive.index()].state = SlotState::Pending;
        self.active = inactive;
        self.attempts = 0;
        Ok(inactive)
    }

    /// Records one boot of the pending slot. Exceeding the attempt budget marks
    /// the slot failed and switches back to the previous confirmed slot.
    pub fn record_boot(&mut self) -> BootOutcome {
        if self.slots[self.active.index()].state != SlotState::Pending {
            return BootOutcome::Continue;
        }
        self.attempts = self.attempts.saturating_add(1);
        if self.attempts > self.max_attempts {
            let failed = self.active;
            self.slots[failed.index()].state = SlotState::Failed;
            let previous = failed.other();
            self.active = previous;
            self.attempts = 0;
            return BootOutcome::Rollback(previous);
        }
        BootOutcome::Continue
    }

    /// Marks the currently pending slot as trusted.
    pub fn confirm(&mut self) -> Result<(), UpdateError> {
        if self.slots[self.active.index()].state != SlotState::Pending {
            return Err(UpdateError::NoStagedSlot);
        }
        self.slots[self.active.index()].state = SlotState::Confirmed;
        self.attempts = 0;
        Ok(())
    }

    /// Manually returns to the previous confirmed slot.
    pub fn rollback(&mut self) -> Result<Slot, UpdateError> {
        let previous = self.active.other();
        if self.slots[previous.index()].state != SlotState::Confirmed {
            return Err(UpdateError::NoRollbackTarget);
        }
        self.slots[self.active.index()].state = SlotState::Failed;
        self.active = previous;
        self.attempts = 0;
        Ok(previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest_of(byte: u8) -> Digest {
        [byte; DIGEST_BYTES]
    }

    fn assert_hex(digest: &Digest, expected: &[u8]) {
        let encoded = encode_hex(digest);
        assert_eq!(&encoded[..], expected);
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_hex(
            &sha256(b""),
            b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        );
        assert_hex(
            &sha256(b"abc"),
            b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        );
        assert_hex(
            &sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            b"248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        );
        assert_hex(
            &sha256(b"The quick brown fox jumps over the lazy dog"),
            b"d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592",
        );
    }

    #[test]
    fn sha384_matches_fips_vectors() {
        fn assert_hex384(digest: &[u8; DIGEST384_BYTES], expected: &str) {
            let mut text = String::new();
            for byte in digest {
                text.push_str(&std::format!("{byte:02x}"));
            }
            assert_eq!(text, expected);
        }
        assert_hex384(
            &sha384(b""),
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b",
        );
        assert_hex384(
            &sha384(b"abc"),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
        );
        assert_hex384(
            &sha384(&[b'x'; 200]),
            "34c6d696dcbb86ee441ff110160cef6c192104b72fe208884fb0188d0085516f02214a16c913be2ba620fb6e7c9a4a54",
        );
        // Streaming in odd chunks must match the one-shot digest.
        let data: [u8; 300] = core::array::from_fn(|index| (index * 7) as u8);
        let mut hasher = Sha384::new();
        for chunk in data.chunks(13) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finish(), sha384(&data));
    }

    #[test]
    fn sha256_matches_million_byte_vector() {
        let mut hasher = Sha256::new();
        let chunk = [b'a'; 1000];
        for _ in 0..1000 {
            hasher.update(&chunk);
        }
        assert_hex(
            &hasher.finish(),
            b"cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        );
    }

    #[test]
    fn streaming_matches_one_shot() {
        let data: [u8; 200] = core::array::from_fn(|index| index as u8);
        let one_shot = sha256(&data);
        let mut hasher = Sha256::new();
        for chunk in data.chunks(7) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finish(), one_shot);
    }

    #[test]
    fn hex_round_trips_and_rejects_bad_input() {
        let digest = sha256(b"vantheor");
        let encoded = encode_hex(&digest);
        assert_eq!(decode_hex(&encoded), Some(digest));
        assert!(hex_eq(&digest, &encoded));
        let mut upper = encoded;
        for byte in &mut upper {
            byte.make_ascii_uppercase();
        }
        assert!(hex_eq(&digest, &upper));
        assert_eq!(decode_hex(&encoded[..63]), None);
        assert_eq!(
            decode_hex(b"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
            None
        );
    }

    #[test]
    fn version_compare_is_numeric() {
        assert_eq!(compare_versions("0.8.0", "0.10.0"), Some(-1));
        assert_eq!(compare_versions("1.0", "1.0.0"), Some(0));
        assert_eq!(compare_versions("2.1.3", "2.1.2"), Some(1));
        assert_eq!(compare_versions("1.a", "1.0"), None);
        assert_eq!(compare_versions("", "1"), None);
    }

    #[test]
    fn slots_stage_activate_and_confirm() {
        let mut manager = UpdateManager::new("0.8.0", digest_of(0x11), 3).unwrap();
        assert_eq!(manager.active(), Slot::A);
        let staged = manager.stage("0.9.0", digest_of(0x22)).unwrap();
        assert_eq!(staged, Slot::B);
        assert_eq!(manager.record(Slot::B).state, SlotState::Staged);
        assert_eq!(manager.activate_staged().unwrap(), Slot::B);
        assert_eq!(manager.record_boot(), BootOutcome::Continue);
        manager.confirm().unwrap();
        assert_eq!(manager.active_record().state, SlotState::Confirmed);
        assert_eq!(manager.active_record().version.as_str(), "0.9.0");
        assert_eq!(manager.attempts(), 0);
    }

    #[test]
    fn slot_rolls_back_after_attempt_budget() {
        let mut manager = UpdateManager::new("0.8.0", digest_of(0x11), 2).unwrap();
        manager.stage("0.9.0", digest_of(0x22)).unwrap();
        manager.activate_staged().unwrap();
        assert_eq!(manager.record_boot(), BootOutcome::Continue);
        assert_eq!(manager.record_boot(), BootOutcome::Continue);
        assert_eq!(manager.record_boot(), BootOutcome::Rollback(Slot::A));
        assert_eq!(manager.active(), Slot::A);
        assert_eq!(manager.record(Slot::B).state, SlotState::Failed);
        assert_eq!(manager.active_record().state, SlotState::Confirmed);
    }

    #[test]
    fn manual_rollback_requires_confirmed_target() {
        let mut manager = UpdateManager::new("0.8.0", digest_of(0x11), 3).unwrap();
        assert_eq!(manager.rollback(), Err(UpdateError::NoRollbackTarget));
        manager.stage("0.9.0", digest_of(0x22)).unwrap();
        manager.activate_staged().unwrap();
        assert_eq!(manager.rollback(), Ok(Slot::A));
        assert_eq!(manager.record(Slot::B).state, SlotState::Failed);
    }

    #[test]
    fn staging_rejects_downgrade_and_equal_version() {
        let mut manager = UpdateManager::new("1.2.0", digest_of(0x11), 2).unwrap();
        assert_eq!(
            manager.stage("1.1.9", digest_of(0x22)),
            Err(UpdateError::DowngradeRejected)
        );
        assert_eq!(
            manager.stage("1.2.0", digest_of(0x22)),
            Err(UpdateError::DowngradeRejected)
        );
        assert_eq!(
            manager.stage("not-a-version", digest_of(0x22)),
            Err(UpdateError::InvalidVersion)
        );
        assert!(manager.stage("1.2.1", digest_of(0x22)).is_ok());
    }
}
