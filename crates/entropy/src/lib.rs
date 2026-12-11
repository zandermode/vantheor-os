#![no_std]

//! A SHA-256 counter-mode deterministic random bit generator.
//!
//! The pool absorbs platform samples (RDRAND words, cycle-counter jitter, the
//! CMOS clock, a stack address) and then produces arbitrary-length output:
//! every 32-byte block is `SHA-256(key || counter)`, and the key is re-derived
//! after each `fill`, so a compromised output does not reveal earlier ones.
//!
//! Boundaries, stated instead of implied:
//!
//! * this is a SHA-256 counter-mode construction, **not** NIST SP 800-90A
//!   Hash_DRBG and not certified; it does not claim prediction resistance
//!   against an attacker who knows the pool key;
//! * the kernel samples at boot only. There is no per-request reseeding and no
//!   entropy accounting beyond counting what was absorbed;
//! * `fill` on an unseeded pool still produces bytes, and [`Pool::seeded`]
//!   reports that fact instead of pretending the output was random.

use vantheor_integrity::Sha256;

/// Bytes an output block is derived from.
pub const BLOCK: usize = 32;

/// Absorbing and generating state.
pub struct Pool {
    key: [u8; BLOCK],
    counter: u64,
    seeded: bool,
    absorbed: u32,
}

impl Pool {
    pub const fn new() -> Self {
        Self {
            key: [0u8; BLOCK],
            counter: 0,
            seeded: false,
            absorbed: 0,
        }
    }

    /// Mixes `bytes` (tagged by `label`) into the pool key.
    ///
    /// Absorbing twice with the same bytes still changes the key, because the
    /// previous key and the counter are part of the hash input.
    pub fn absorb(&mut self, label: &[u8], bytes: &[u8]) {
        let mut hasher = Sha256::new();
        hasher.update(&self.key);
        hasher.update(label);
        hasher.update(bytes);
        hasher.update(&self.counter.to_le_bytes());
        self.key = hasher.finish();
        self.counter = self.counter.wrapping_add(1);
        self.absorbed = self.absorbed.saturating_add(1);
        self.seeded = true;
    }

    /// Fills `out` with generator output and rekeys the pool.
    pub fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(BLOCK) {
            let mut hasher = Sha256::new();
            hasher.update(&self.key);
            hasher.update(b"vantheor drbg output");
            hasher.update(&self.counter.to_le_bytes());
            let block = hasher.finish();
            chunk.copy_from_slice(&block[..chunk.len()]);
            self.counter = self.counter.wrapping_add(1);
        }
        let mut hasher = Sha256::new();
        hasher.update(&self.key);
        hasher.update(b"vantheor drbg rekey");
        hasher.update(&self.counter.to_le_bytes());
        self.key = hasher.finish();
        self.counter = self.counter.wrapping_add(1);
    }

    /// Whether any entropy has been absorbed.
    pub fn seeded(&self) -> bool {
        self.seeded
    }

    /// Samples absorbed so far, for the boot log.
    pub fn absorbed(&self) -> u32 {
        self.absorbed
    }

    /// Four bytes of `SHA-256(key)`, for a health log line.
    ///
    /// One-way, so the line proves the pool is seeded without leaking key bits.
    pub fn fingerprint(&self) -> [u8; 4] {
        let mut hasher = Sha256::new();
        hasher.update(&self.key);
        hasher.update(b"vantheor drbg fingerprint");
        let digest = hasher.finish();
        [digest[0], digest[1], digest[2], digest[3]]
    }
}

impl Default for Pool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn seeded(tag: &[u8]) -> Pool {
        let mut pool = Pool::new();
        pool.absorb(b"test", tag);
        pool
    }

    #[test]
    fn same_seed_gives_the_same_stream() {
        let mut first = seeded(b"alpha");
        let mut second = seeded(b"alpha");
        let mut a = [0u8; 64];
        let mut b = [0u8; 64];
        first.fill(&mut a);
        second.fill(&mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn different_seed_gives_a_different_stream() {
        let mut first = seeded(b"alpha");
        let mut second = seeded(b"beta");
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        first.fill(&mut a);
        second.fill(&mut b);
        assert_ne!(a, b);
    }

    #[test]
    fn consecutive_fills_differ() {
        let mut pool = seeded(b"alpha");
        let mut first = [0u8; 32];
        let mut second = [0u8; 32];
        pool.fill(&mut first);
        pool.fill(&mut second);
        assert_ne!(first, second);
    }

    #[test]
    fn absorbing_again_changes_the_stream() {
        let mut pool = seeded(b"alpha");
        let mut before = [0u8; 32];
        pool.fill(&mut before);
        pool.absorb(b"more", b"jitter");
        let mut after = [0u8; 32];
        pool.fill(&mut after);
        assert_ne!(before, after);
        assert_eq!(pool.absorbed(), 2);
    }

    #[test]
    fn output_length_may_be_short_or_unaligned() {
        let mut pool = seeded(b"alpha");
        let mut small = [0u8; 3];
        let mut odd = [0u8; 45];
        pool.fill(&mut small);
        pool.fill(&mut odd);
        assert!(small.iter().any(|byte| *byte != 0));
        assert!(odd.iter().any(|byte| *byte != 0));
    }

    #[test]
    fn unseeded_pool_says_so() {
        let mut pool = Pool::new();
        let mut out = [0u8; 32];
        pool.fill(&mut out);
        assert!(!pool.seeded());
        assert_eq!(pool.absorbed(), 0);
        assert!(out.iter().any(|byte| *byte != 0));
    }

    #[test]
    fn rekeying_changes_the_fingerprint() {
        let mut pool = seeded(b"alpha");
        let before = pool.fingerprint();
        let mut out = [0u8; 32];
        pool.fill(&mut out);
        assert_ne!(before, pool.fingerprint());
    }

    #[test]
    fn blocks_within_one_fill_are_distinct() {
        let mut pool = seeded(b"alpha");
        let mut out = [0u8; 128];
        pool.fill(&mut out);
        let blocks: Vec<&[u8]> = out.chunks(32).collect();
        for (index, left) in blocks.iter().enumerate() {
            for right in &blocks[index + 1..] {
                assert_ne!(*left, *right);
            }
        }
    }
}
