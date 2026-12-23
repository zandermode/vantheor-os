//! Software TPM 2.0 profile: a SHA-256 PCR bank, PCR-sealed storage and quotes.
//!
//! The crate models the parts of a TPM 2.0 device the boot path needs without
//! requiring a physical TPM or a swtpm backend: platform configuration
//! registers that are extended with measured boot components, a sealed blob
//! whose unsealing is bound to the PCR values it was sealed against, and a
//! quote that signs the PCR digest with an Ed25519 attestation key. The storage
//! key plays the role of the TPM's primary seed: it lives inside the device,
//! never leaves it, and a blob copied to another machine cannot be unsealed.
//!
//! The crate is `no_std` so the kernel uses exactly the implementation the host
//! tests exercise.

#![cfg_attr(not(test), no_std)]

use vantheor_ed25519::{public_key, sign, verify};
use vantheor_integrity::{Digest, Sha256};

/// Number of PCRs in the SHA-256 bank (PCR 0..=7).
pub const PCR_COUNT: usize = 8;
/// Bytes in a PCR value.
pub const DIGEST_BYTES: usize = 32;
/// Bytes of the sealed secret.
pub const SECRET_BYTES: usize = 32;
/// Bytes of the sealing nonce.
pub const NONCE_BYTES: usize = 16;
/// Bytes of the attestation seed and public key.
pub const KEY_BYTES: usize = 32;
/// Bytes of an Ed25519 signature carried by a quote.
pub const SIGNATURE_BYTES: usize = 64;

const SEAL_LABEL: &[u8] = b"vantheor-tpm-seal-v1";
const TAG_LABEL: &[u8] = b"vantheor-tpm-tag-v1";
const QUOTE_LABEL: &[u8] = b"vantheor-tpm-quote-v1";

/// Why a TPM operation was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The PCR index is outside the bank.
    InvalidPcr,
    /// A sealing policy selected no PCR or one outside the bank.
    InvalidPolicy,
    /// The blob's integrity tag does not verify under the storage key.
    Integrity,
    /// The current PCR values do not satisfy the sealing policy.
    PolicyMismatch,
}

/// A bank of SHA-256 PCRs.
#[derive(Clone)]
pub struct PcrBank {
    pcrs: [Digest; PCR_COUNT],
    extended: u32,
}

impl PcrBank {
    /// Creates a bank with every PCR reset to zero.
    pub const fn new() -> Self {
        Self {
            pcrs: [[0u8; DIGEST_BYTES]; PCR_COUNT],
            extended: 0,
        }
    }

    /// Resets every PCR to zero and clears the extension counter.
    pub fn reset(&mut self) {
        self.pcrs = [[0u8; DIGEST_BYTES]; PCR_COUNT];
        self.extended = 0;
    }

    /// Extends `index` with `digest`: `PCR = SHA-256(PCR || digest)`.
    pub fn extend(&mut self, index: usize, digest: &[u8]) -> Result<(), Error> {
        if index >= PCR_COUNT {
            return Err(Error::InvalidPcr);
        }
        let mut hash = Sha256::new();
        hash.update(&self.pcrs[index]);
        hash.update(digest);
        self.pcrs[index] = hash.finish();
        self.extended = self.extended.saturating_add(1);
        Ok(())
    }

    /// Current value of one PCR.
    pub fn pcr(&self, index: usize) -> Option<Digest> {
        self.pcrs.get(index).copied()
    }

    /// Number of successful extensions since the last reset.
    pub const fn extended(&self) -> u32 {
        self.extended
    }

    /// Digest of the whole bank, what a quote signs.
    pub fn digest(&self) -> Digest {
        let mut hash = Sha256::new();
        hash.update(b"vantheor-pcr-bank-v1");
        for pcr in &self.pcrs {
            hash.update(pcr);
        }
        hash.finish()
    }

    /// True when every PCR selected by `mask` equals the recorded value.
    fn satisfies(&self, mask: u8, expected: &[Digest; PCR_COUNT]) -> bool {
        for index in 0..PCR_COUNT {
            if mask & (1 << index) != 0 && self.pcrs[index] != expected[index] {
                return false;
            }
        }
        true
    }
}

impl Default for PcrBank {
    fn default() -> Self {
        Self::new()
    }
}

/// A secret encrypted to a PCR policy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SealedBlob {
    /// Bit `i` selects PCR `i` as part of the policy.
    pub policy_mask: u8,
    /// PCR values captured when the blob was sealed.
    pub expected: [Digest; PCR_COUNT],
    pub nonce: [u8; NONCE_BYTES],
    pub ciphertext: [u8; SECRET_BYTES],
    pub tag: Digest,
}

/// A software TPM holding the primary storage seed.
#[derive(Clone)]
pub struct Tpm {
    storage_key: [u8; KEY_BYTES],
}

impl Tpm {
    /// Creates a TPM with the given primary storage seed.
    pub const fn new(storage_key: [u8; KEY_BYTES]) -> Self {
        Self { storage_key }
    }

    /// Derives the stream key that masks a sealed secret.
    fn stream_key(&self, mask: u8, expected: &[Digest; PCR_COUNT], nonce: &[u8; NONCE_BYTES]) -> Digest {
        let mut hash = Sha256::new();
        hash.update(&self.storage_key);
        hash.update(SEAL_LABEL);
        hash.update(&[mask]);
        for pcr in expected {
            hash.update(pcr);
        }
        hash.update(nonce);
        hash.finish()
    }

    /// Authenticates the whole blob, including its policy and nonce.
    fn tag(&self, blob: &SealedBlob) -> Digest {
        let mut hash = Sha256::new();
        hash.update(&self.storage_key);
        hash.update(TAG_LABEL);
        hash.update(&[blob.policy_mask]);
        for pcr in &blob.expected {
            hash.update(pcr);
        }
        hash.update(&blob.nonce);
        hash.update(&blob.ciphertext);
        hash.finish()
    }

    /// Seals `secret` so it can only be unsealed while the PCRs in `policy_mask`
    /// keep the values they have in `bank`.
    pub fn seal(
        &self,
        bank: &PcrBank,
        secret: &[u8; SECRET_BYTES],
        policy_mask: u8,
        nonce: &[u8; NONCE_BYTES],
    ) -> Result<SealedBlob, Error> {
        if policy_mask == 0 || u16::from(policy_mask) >> PCR_COUNT != 0 {
            return Err(Error::InvalidPolicy);
        }
        let mut expected = [[0u8; DIGEST_BYTES]; PCR_COUNT];
        for index in 0..PCR_COUNT {
            if policy_mask & (1 << index) != 0 {
                expected[index] = bank.pcrs[index];
            }
        }
        let stream = self.stream_key(policy_mask, &expected, nonce);
        let mut ciphertext = [0u8; SECRET_BYTES];
        for index in 0..SECRET_BYTES {
            ciphertext[index] = secret[index] ^ stream[index];
        }
        let mut blob = SealedBlob {
            policy_mask,
            expected,
            nonce: *nonce,
            ciphertext,
            tag: [0u8; DIGEST_BYTES],
        };
        blob.tag = self.tag(&blob);
        Ok(blob)
    }

    /// Unseals a blob, checking its integrity before its PCR policy.
    pub fn unseal(&self, bank: &PcrBank, blob: &SealedBlob) -> Result<[u8; SECRET_BYTES], Error> {
        if blob.policy_mask == 0 || u16::from(blob.policy_mask) >> PCR_COUNT != 0 {
            return Err(Error::InvalidPolicy);
        }
        if self.tag(blob) != blob.tag {
            return Err(Error::Integrity);
        }
        if !bank.satisfies(blob.policy_mask, &blob.expected) {
            return Err(Error::PolicyMismatch);
        }
        let stream = self.stream_key(blob.policy_mask, &blob.expected, &blob.nonce);
        let mut secret = [0u8; SECRET_BYTES];
        for index in 0..SECRET_BYTES {
            secret[index] = blob.ciphertext[index] ^ stream[index];
        }
        Ok(secret)
    }
}

/// Signed statement of the PCR bank state at one instant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Quote {
    pub nonce: [u8; NONCE_BYTES],
    pub digest: Digest,
    pub extended: u32,
    pub signature: [u8; SIGNATURE_BYTES],
}

fn quote_message(nonce: &[u8; NONCE_BYTES], digest: &Digest, extended: u32) -> Digest {
    let mut hash = Sha256::new();
    hash.update(QUOTE_LABEL);
    hash.update(nonce);
    hash.update(digest);
    hash.update(&extended.to_le_bytes());
    hash.finish()
}

/// Signs the bank state with an Ed25519 attestation key.
pub fn quote(bank: &PcrBank, nonce: &[u8; NONCE_BYTES], seed: &[u8; KEY_BYTES]) -> Quote {
    let digest = bank.digest();
    let message = quote_message(nonce, &digest, bank.extended());
    Quote {
        nonce: *nonce,
        digest,
        extended: bank.extended(),
        signature: sign(seed, &message),
    }
}

/// Verifies a quote against the attestation public key and expected nonce.
pub fn verify_quote(quote: &Quote, nonce: &[u8; NONCE_BYTES], public: &[u8; KEY_BYTES]) -> bool {
    if quote.nonce != *nonce {
        return false;
    }
    let message = quote_message(&quote.nonce, &quote.digest, quote.extended);
    verify(public, &message, &quote.signature)
}

/// Public half of an attestation seed.
pub fn attestation_public(seed: &[u8; KEY_BYTES]) -> [u8; KEY_BYTES] {
    public_key(seed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bank_with_measurements() -> PcrBank {
        let mut bank = PcrBank::new();
        bank.extend(0, b"loader").unwrap();
        bank.extend(1, b"kernel").unwrap();
        bank.extend(2, b"modules").unwrap();
        bank
    }

    #[test]
    fn extend_is_chained_and_counted() {
        let mut bank = PcrBank::new();
        assert_eq!(bank.extended(), 0);
        let zero = bank.pcr(0).unwrap();
        bank.extend(0, b"first").unwrap();
        let first = bank.pcr(0).unwrap();
        assert_ne!(first, zero);
        bank.extend(0, b"second").unwrap();
        let second = bank.pcr(0).unwrap();
        assert_ne!(second, first);
        // The extension is SHA-256(pcr || digest), not a replacement.
        let mut hash = Sha256::new();
        hash.update(&first);
        hash.update(b"second");
        assert_eq!(second, hash.finish());
        assert_eq!(bank.extended(), 2);
        assert!(bank.extend(PCR_COUNT, b"bad").is_err());
        assert!(bank.pcr(PCR_COUNT).is_none());
    }

    #[test]
    fn digest_covers_the_whole_bank() {
        let base = bank_with_measurements();
        let mut changed = base.clone();
        changed.extend(7, b"secureboot").unwrap();
        assert_ne!(base.digest(), changed.digest());
        assert_eq!(base.digest(), bank_with_measurements().digest());
    }

    #[test]
    fn seal_and_unseal_round_trip() {
        let bank = bank_with_measurements();
        let tpm = Tpm::new([0x11; 32]);
        let secret = [0x42; 32];
        let nonce = [0x07; 16];
        let blob = tpm.seal(&bank, &secret, 0b0000_0111, &nonce).unwrap();
        assert_ne!(blob.ciphertext, secret);
        assert_eq!(tpm.unseal(&bank, &blob).unwrap(), secret);
        // A different device seed cannot unseal the same blob.
        let other = Tpm::new([0x22; 32]);
        assert_eq!(other.unseal(&bank, &blob), Err(Error::Integrity));
    }

    #[test]
    fn unseal_rejects_a_changed_pcr() {
        let bank = bank_with_measurements();
        let tpm = Tpm::new([0x11; 32]);
        let blob = tpm.seal(&bank, &[0x99; 32], 0b0000_0111, &[0x03; 16]).unwrap();
        let mut measured = bank.clone();
        measured.extend(1, b"tampered").unwrap();
        assert_eq!(tpm.unseal(&measured, &blob), Err(Error::PolicyMismatch));
        // Extending a PCR outside the policy does not break the seal.
        measured.extend(7, b"late").unwrap();
        let mut still = bank.clone();
        still.extend(7, b"late").unwrap();
        assert_eq!(tpm.unseal(&still, &blob).unwrap(), [0x99; 32]);
    }

    #[test]
    fn unseal_rejects_a_tampered_blob() {
        let bank = bank_with_measurements();
        let tpm = Tpm::new([0x11; 32]);
        let blob = tpm.seal(&bank, &[0x55; 32], 0b0000_0001, &[0x09; 16]).unwrap();
        let mut tampered = blob;
        tampered.ciphertext[4] ^= 0x80;
        assert_eq!(tpm.unseal(&bank, &tampered), Err(Error::Integrity));
        let mut policy_swap = blob;
        policy_swap.policy_mask = 0b0000_0011;
        assert_eq!(tpm.unseal(&bank, &policy_swap), Err(Error::Integrity));
        let mut empty = blob;
        empty.policy_mask = 0;
        assert_eq!(tpm.unseal(&bank, &empty), Err(Error::InvalidPolicy));
    }

    #[test]
    fn quote_verifies_and_binds_nonce_and_key() {
        let bank = bank_with_measurements();
        let seed = [0x5a; 32];
        let public = attestation_public(&seed);
        let nonce = [0x21; 16];
        let statement = quote(&bank, &nonce, &seed);
        assert_eq!(statement.digest, bank.digest());
        assert_eq!(statement.extended, bank.extended());
        assert!(verify_quote(&statement, &nonce, &public));
        assert!(!verify_quote(&statement, &[0x22; 16], &public));
        let mut altered = statement;
        altered.digest[0] ^= 1;
        assert!(!verify_quote(&altered, &nonce, &public));
        let other = attestation_public(&[0x5b; 32]);
        assert!(!verify_quote(&statement, &nonce, &other));
    }
}
