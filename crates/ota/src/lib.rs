#![no_std]

//! Signed update bundles and the generation journal behind over-the-air
//! updates and their fallback path.
//!
//! A [`Bundle`] names a generation and the files it replaces, each with the
//! SHA-256 the applied bytes must have. The signature covers the canonical
//! encoding, so a bundle cannot be edited after signing. The [`Updater`]
//! records the last confirmed generation (the floor), the staged generation and
//! the number of unconfirmed boots; [`Updater::begin_boot`] either counts an
//! attempt, or decides that the staged generation has used up
//! [`MAX_ATTEMPTS`] and must fall back to the floor. That decision is what the
//! recovery path acts on.
//!
//! Scope: policy and bookkeeping only. Nothing here reads the clock, allocates
//! or touches a disk; the caller writes the files, stages the boot slot and
//! persists [`Updater::journal`] itself. Verification is a hook, and an
//! unconfigured updater trusts no bundle.

use vantheor_integrity::sha256;

/// Upper bound on files one bundle may replace.
pub const MAX_ENTRIES: usize = 6;
/// Capacity of the canonical bundle encoding.
pub const MAX_ENCODED: usize = 320;
/// Bytes of a detached signature.
pub const SIGNATURE_BYTES: usize = 64;
/// Unconfirmed boots a staged generation gets before it falls back.
pub const MAX_ATTEMPTS: u8 = 2;
/// Bytes of the journal record.
pub const JOURNAL_BYTES: usize = 20;
/// Generation value that means "none".
pub const NO_GENERATION: u32 = u32::MAX;
/// Separator between encoded fields; `0xFF` is never valid UTF-8.
const FIELD: u8 = 0xff;

/// One file a bundle replaces.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub path: &'static str,
    /// SHA-256 of the bytes the applied file must contain.
    pub digest: [u8; 32],
    pub bytes: u32,
}

/// A signed update: keeps the file list and its target generation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bundle {
    generation: u32,
    entries: [Option<Entry>; MAX_ENTRIES],
    count: usize,
}

impl Bundle {
    pub const fn new(generation: u32) -> Self {
        Self {
            generation,
            entries: [None; MAX_ENTRIES],
            count: 0,
        }
    }

    /// Appends one file. An empty path can never be applied and is refused.
    pub fn push(&mut self, entry: Entry) -> Result<(), Error> {
        if entry.path.is_empty() {
            return Err(Error::EmptyPath);
        }
        if self.count == MAX_ENTRIES {
            return Err(Error::TooManyEntries);
        }
        self.entries[self.count] = Some(entry);
        self.count += 1;
        Ok(())
    }

    pub const fn generation(&self) -> u32 {
        self.generation
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Files in declaration order.
    pub fn entries(&self) -> impl Iterator<Item = Entry> + '_ {
        self.entries[..self.count].iter().flatten().copied()
    }

    /// Canonical bytes the signature covers: generation, entry count, then each
    /// path, digest and size, with [`FIELD`] terminating every path.
    pub fn encode(&self, out: &mut [u8; MAX_ENCODED]) -> usize {
        let mut len = 0;
        let mut push = |bytes: &[u8]| {
            let take = bytes.len().min(MAX_ENCODED - len);
            out[len..len + take].copy_from_slice(&bytes[..take]);
            len += take;
        };
        push(&self.generation.to_le_bytes());
        push(&[self.count as u8]);
        for entry in self.entries() {
            push(entry.path.as_bytes());
            push(&[FIELD]);
            push(&entry.digest);
            push(&entry.bytes.to_le_bytes());
        }
        len
    }
}

/// Why an update was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// More than [`MAX_ENTRIES`] files were declared.
    TooManyEntries,
    /// A bundle entry had an empty path.
    EmptyPath,
    /// No verifier is configured, or the signature field is all zeroes.
    Unsigned,
    /// The verifier rejected the signature.
    BadSignature,
    /// The bundle is not newer than the confirmed generation.
    AntiRollback,
    /// Another generation is already staged and has not been confirmed.
    InFlight,
    /// There is no staged generation to confirm or roll back.
    NoPending,
}

impl Error {
    /// Stable spelling used by boot logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TooManyEntries => "too-many-entries",
            Self::EmptyPath => "empty-path",
            Self::Unsigned => "unsigned",
            Self::BadSignature => "bad-signature",
            Self::AntiRollback => "anti-rollback",
            Self::InFlight => "in-flight",
            Self::NoPending => "no-pending",
        }
    }
}

/// Decision for one boot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Boot {
    /// Nothing is staged.
    Idle,
    /// The staged generation is on trial; this is attempt number `attempt`.
    Attempt { generation: u32, attempt: u8 },
    /// The staged generation ran out of attempts and the floor is active again.
    RolledBack { generation: u32, attempts: u8 },
}

/// Checker for one detached signature.
pub type Verifier = fn(&Bundle, &[u8; SIGNATURE_BYTES]) -> bool;

/// Confirmed generation, staged generation and the attempt counter.
pub struct Updater {
    floor: u32,
    pending: Option<u32>,
    tries: u8,
    staged: u32,
    confirmed: u32,
    rollbacks: u32,
    rejections: u32,
    verifier: Option<Verifier>,
    /// Reason the last [`Updater::authorise`] refusal, reported by `stage`.
    last_error: Error,
}

impl Updater {
    /// Updater whose last confirmed generation is `floor`.
    pub const fn new(floor: u32) -> Self {
        Self {
            floor,
            pending: None,
            tries: 0,
            staged: 0,
            confirmed: 0,
            rollbacks: 0,
            rejections: 0,
            verifier: None,
            last_error: Error::Unsigned,
        }
    }

    /// Installs the caller's signature checker.
    pub fn set_verifier(&mut self, verifier: Verifier) {
        self.verifier = Some(verifier);
    }

    /// Last generation that was confirmed by a boot.
    pub const fn floor(&self) -> u32 {
        self.floor
    }

    /// Staged generation, if one is waiting for its trial boots.
    pub const fn pending(&self) -> Option<u32> {
        self.pending
    }

    /// Unconfirmed boots the staged generation already used.
    pub const fn tries(&self) -> u8 {
        self.tries
    }

    /// Verifies and records a bundle as the next generation.
    ///
    /// The generation must be newer than the floor, and only one generation can
    /// be on trial at a time: a second bundle while one is pending would make
    /// the attempt counter ambiguous.
    pub fn stage(
        &mut self,
        bundle: &Bundle,
        signature: &[u8; SIGNATURE_BYTES],
    ) -> Result<u32, Error> {
        if !self.authorise(bundle, signature) {
            self.rejections += 1;
            return Err(self.last_error);
        }
        if bundle.generation <= self.floor {
            self.rejections += 1;
            return Err(Error::AntiRollback);
        }
        if self.pending.is_some() {
            self.rejections += 1;
            return Err(Error::InFlight);
        }
        self.pending = Some(bundle.generation);
        self.tries = 0;
        self.staged += 1;
        Ok(bundle.generation)
    }

    /// Applies one boot to the staged generation.
    ///
    /// A staged generation that has already used [`MAX_ATTEMPTS`] is dropped
    /// and the floor becomes active again; the caller is expected to restore
    /// the floor payload when it sees [`Boot::RolledBack`].
    pub fn begin_boot(&mut self) -> Boot {
        let Some(generation) = self.pending else {
            return Boot::Idle;
        };
        self.tries = self.tries.saturating_add(1);
        if self.tries > MAX_ATTEMPTS {
            self.pending = None;
            self.tries = 0;
            self.rollbacks += 1;
            return Boot::RolledBack {
                generation,
                attempts: MAX_ATTEMPTS,
            };
        }
        Boot::Attempt {
            generation,
            attempt: self.tries,
        }
    }

    /// Confirms the staged generation; the floor advances to it.
    pub fn confirm(&mut self) -> Option<u32> {
        let generation = self.pending.take()?;
        self.tries = 0;
        self.floor = generation;
        self.confirmed += 1;
        Some(generation)
    }

    /// Drops the staged generation without confirming it.
    pub fn rollback(&mut self) -> Option<u32> {
        let generation = self.pending.take()?;
        self.tries = 0;
        self.rollbacks += 1;
        Some(generation)
    }

    pub const fn staged(&self) -> u32 {
        self.staged
    }
    pub const fn confirmed(&self) -> u32 {
        self.confirmed
    }
    pub const fn rollbacks(&self) -> u32 {
        self.rollbacks
    }
    pub const fn rejections(&self) -> u32 {
        self.rejections
    }

    /// Journal record: floor, pending generation, tries and a checksum over
    /// them.
    pub fn journal(&self) -> [u8; JOURNAL_BYTES] {
        let mut bytes = [0u8; JOURNAL_BYTES];
        bytes[..4].copy_from_slice(&self.floor.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.pending.unwrap_or(NO_GENERATION).to_le_bytes());
        bytes[8] = self.tries;
        let checksum = sha256(&bytes[..12]);
        bytes[12..].copy_from_slice(&checksum[..8]);
        bytes
    }

    /// Rebuilds an updater from a journal record; a corrupt record is `None`
    /// so the caller keeps its default instead of trusting damaged state.
    pub fn restore(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < JOURNAL_BYTES {
            return None;
        }
        let checksum = sha256(&bytes[..12]);
        if bytes[12..JOURNAL_BYTES] != checksum[..8] {
            return None;
        }
        let floor = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let stored = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let tries = bytes[8];
        if tries > MAX_ATTEMPTS + 1 {
            return None;
        }
        Some(Self {
            floor,
            pending: if stored == NO_GENERATION {
                None
            } else {
                Some(stored)
            },
            tries,
            staged: 0,
            confirmed: 0,
            rollbacks: 0,
            rejections: 0,
            verifier: None,
            last_error: Error::Unsigned,
        })
    }

    fn authorise(&mut self, bundle: &Bundle, signature: &[u8; SIGNATURE_BYTES]) -> bool {
        if signature.iter().all(|byte| *byte == 0) {
            self.last_error = Error::Unsigned;
            return false;
        }
        let Some(verifier) = self.verifier else {
            self.last_error = Error::Unsigned;
            return false;
        };
        if verifier(bundle, signature) {
            true
        } else {
            self.last_error = Error::BadSignature;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vantheor_ed25519::{public_key, sign, verify};

    const SEED: [u8; 32] = [9u8; 32];

    fn checker(bundle: &Bundle, signature: &[u8; SIGNATURE_BYTES]) -> bool {
        let mut buffer = [0u8; MAX_ENCODED];
        let len = bundle.encode(&mut buffer);
        verify(&public_key(&SEED), &buffer[..len], signature)
    }

    fn signed(bundle: &Bundle) -> [u8; SIGNATURE_BYTES] {
        let mut buffer = [0u8; MAX_ENCODED];
        let len = bundle.encode(&mut buffer);
        sign(&SEED, &buffer[..len])
    }

    fn entry(path: &'static str, byte: u8) -> Entry {
        Entry {
            path,
            digest: [byte; 32],
            bytes: 32,
        }
    }

    fn bundle(generation: u32) -> Bundle {
        let mut bundle = Bundle::new(generation);
        bundle.push(entry("/home/ota/a.txt", 1)).unwrap();
        bundle.push(entry("/home/ota/b.txt", 2)).unwrap();
        bundle
    }

    fn updater(floor: u32) -> Updater {
        let mut updater = Updater::new(floor);
        updater.set_verifier(checker);
        updater
    }

    #[test]
    fn bundle_encoding_binds_generation_and_files() {
        let first = bundle(2);
        let mut second = bundle(3);
        second.push(entry("/home/ota/c.txt", 3)).unwrap();
        assert_eq!(first.generation(), 3 - 1);
        assert_eq!(first.len(), 2);
        assert!(!first.is_empty());
        let mut a = [0u8; MAX_ENCODED];
        let mut b = [0u8; MAX_ENCODED];
        let len_a = first.encode(&mut a);
        let len_b = second.encode(&mut b);
        assert_ne!(a[..len_a], b[..len_b]);
        // Stability: the signer and the verifier encode the same bytes.
        let mut again = [0u8; MAX_ENCODED];
        assert_eq!(first.encode(&mut again), len_a);
        assert_eq!(a[..len_a], again[..len_a]);
        let paths: [&str; 2] = {
            let mut paths = [""; 2];
            for (slot, entry) in first.entries().enumerate() {
                paths[slot] = entry.path;
            }
            paths
        };
        assert_eq!(paths, ["/home/ota/a.txt", "/home/ota/b.txt"]);
    }

    #[test]
    fn bundles_refuse_empty_paths_and_overflow() {
        let mut bundle = Bundle::new(2);
        assert_eq!(
            bundle.push(entry("", 1)),
            Err(Error::EmptyPath)
        );
        for index in 0..MAX_ENTRIES {
            let path = ["/a", "/b", "/c", "/d", "/e", "/f"][index];
            bundle.push(entry(path, index as u8)).unwrap();
        }
        assert_eq!(
            bundle.push(entry("/g", 7)),
            Err(Error::TooManyEntries)
        );
        assert_eq!(bundle.len(), MAX_ENTRIES);
    }

    #[test]
    fn stage_requires_a_signature_from_the_configured_verifier() {
        let mut updater = updater(1);
        let bundle = bundle(2);
        assert_eq!(
            updater.stage(&bundle, &[0u8; SIGNATURE_BYTES]),
            Err(Error::Unsigned)
        );
        let mut forged = signed(&bundle);
        forged[3] ^= 0x40;
        assert_eq!(updater.stage(&bundle, &forged), Err(Error::BadSignature));
        assert_eq!(updater.rejections(), 2);
        assert_eq!(updater.pending(), None);
        // Without a verifier nothing is trusted, even with a real signature.
        let mut bare = Updater::new(1);
        assert_eq!(bare.stage(&bundle, &signed(&bundle)), Err(Error::Unsigned));
    }

    #[test]
    fn stage_refuses_generations_at_or_below_the_floor() {
        let mut updater = updater(2);
        let old = bundle(2);
        assert_eq!(
            updater.stage(&old, &signed(&old)),
            Err(Error::AntiRollback)
        );
        let older = bundle(1);
        assert_eq!(
            updater.stage(&older, &signed(&older)),
            Err(Error::AntiRollback)
        );
        assert_eq!(updater.staged(), 0);
        assert_eq!(Error::AntiRollback.as_str(), "anti-rollback");
    }

    #[test]
    fn stage_refuses_a_second_bundle_while_one_is_pending() {
        let mut updater = updater(1);
        let first = bundle(2);
        let second = bundle(3);
        assert_eq!(updater.stage(&first, &signed(&first)), Ok(2));
        assert_eq!(
            updater.stage(&second, &signed(&second)),
            Err(Error::InFlight)
        );
        assert_eq!(updater.pending(), Some(2));
    }

    #[test]
    fn begin_boot_is_idle_with_nothing_staged() {
        let mut updater = updater(1);
        assert_eq!(updater.begin_boot(), Boot::Idle);
        assert_eq!(updater.begin_boot(), Boot::Idle);
        assert_eq!(updater.tries(), 0);
    }

    #[test]
    fn attempts_end_in_a_rollback_and_the_floor_stays() {
        let mut updater = updater(1);
        let next = bundle(2);
        updater.stage(&next, &signed(&next)).unwrap();
        assert_eq!(
            updater.begin_boot(),
            Boot::Attempt {
                generation: 2,
                attempt: 1
            }
        );
        assert_eq!(
            updater.begin_boot(),
            Boot::Attempt {
                generation: 2,
                attempt: 2
            }
        );
        assert_eq!(
            updater.begin_boot(),
            Boot::RolledBack {
                generation: 2,
                attempts: MAX_ATTEMPTS
            }
        );
        assert_eq!(updater.pending(), None);
        assert_eq!(updater.floor(), 1);
        assert_eq!(updater.rollbacks(), 1);
        // After the fallback the same generation may be staged again.
        assert_eq!(updater.stage(&next, &signed(&next)), Ok(2));
    }

    #[test]
    fn confirm_advances_the_floor_and_needs_a_pending_generation() {
        let mut updater = updater(1);
        assert_eq!(updater.confirm(), None);
        let next = bundle(2);
        updater.stage(&next, &signed(&next)).unwrap();
        updater.begin_boot();
        assert_eq!(updater.confirm(), Some(2));
        assert_eq!(updater.floor(), 2);
        assert_eq!(updater.pending(), None);
        assert_eq!(updater.tries(), 0);
        assert_eq!(updater.confirmed(), 1);
        // The confirmed generation is now the floor, so re-staging it is refused.
        assert_eq!(
            updater.stage(&next, &signed(&next)),
            Err(Error::AntiRollback)
        );
    }

    #[test]
    fn explicit_rollback_drops_the_pending_generation() {
        let mut updater = updater(1);
        let next = bundle(2);
        updater.stage(&next, &signed(&next)).unwrap();
        assert_eq!(updater.rollback(), Some(2));
        assert_eq!(updater.rollback(), None);
        assert_eq!(updater.floor(), 1);
        assert_eq!(updater.rollbacks(), 1);
        assert_eq!(updater.begin_boot(), Boot::Idle);
    }

    #[test]
    fn journal_round_trips_and_corruption_is_refused() {
        let mut updater = updater(1);
        let next = bundle(2);
        updater.stage(&next, &signed(&next)).unwrap();
        updater.begin_boot();
        let journal = updater.journal();
        let restored = Updater::restore(&journal).expect("journal must restore");
        assert_eq!(restored.floor(), 1);
        assert_eq!(restored.pending(), Some(2));
        assert_eq!(restored.tries(), 1);
        // Counters are session-local; the journal only carries what a boot needs.
        assert_eq!(restored.staged(), 0);

        let mut corrupt = journal;
        corrupt[0] ^= 0x01;
        assert!(Updater::restore(&corrupt).is_none());
        assert!(Updater::restore(&journal[..JOURNAL_BYTES - 1]).is_none());

        let idle = Updater::new(4).journal();
        let restored = Updater::restore(&idle).unwrap();
        assert_eq!(restored.floor(), 4);
        assert_eq!(restored.pending(), None);
        assert_eq!(restored.tries(), 0);

        let mut impossible = idle;
        impossible[8] = MAX_ATTEMPTS + 2;
        let checksum = sha256(&impossible[..12]);
        impossible[12..].copy_from_slice(&checksum[..8]);
        assert!(Updater::restore(&impossible).is_none());
    }

    #[test]
    fn counters_track_each_decision() {
        let mut updater = updater(1);
        let two = bundle(2);
        updater.stage(&two, &signed(&two)).unwrap();
        updater.confirm().unwrap();
        let three = bundle(3);
        updater.stage(&three, &signed(&three)).unwrap();
        updater.rollback().unwrap();
        let four = bundle(4);
        updater.stage(&four, &signed(&four)).unwrap();
        updater.begin_boot();
        updater.begin_boot();
        updater.begin_boot();
        assert_eq!(updater.staged(), 3);
        assert_eq!(updater.confirmed(), 1);
        assert_eq!(updater.rollbacks(), 2);
        assert_eq!(updater.floor(), 2);
        assert_eq!(Error::NoPending.as_str(), "no-pending");
        assert_eq!(Error::InFlight.as_str(), "in-flight");
        assert_eq!(Error::Unsigned.as_str(), "unsigned");
        assert_eq!(Error::EmptyPath.as_str(), "empty-path");
        assert_eq!(Error::TooManyEntries.as_str(), "too-many-entries");
        assert_eq!(Error::BadSignature.as_str(), "bad-signature");
    }
}
