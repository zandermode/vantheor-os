//! A minimal post-quantum certificate that binds an Ed25519 key to an LMS key.
//!
//! This is deliberately not X.509: there is no ASN.1, no DER, no transport
//! handshake, and no TLS stack behind it. It is the smallest structure that
//! carries what the platform needs, a fixed 1434-byte record:
//!
//! ```text
//! offset  size  field
//!      0     4  magic "VNCF"
//!      4     1  format version
//!      5     1  suite (1 = hybrid Ed25519 + LMS_SHA256_M32_H5)
//!      6     4  serial number, big endian
//!     10    16  subject name, zero padded ASCII
//!     26    32  subject Ed25519 public key
//!     58    32  issuer key id (SHA-256 of the issuer LMS public key)
//!     90    52  subject LMS public key
//!    142  1292  issuer LMS signature over bytes 0..142
//! ```
//!
//! Only the issuer signature is post-quantum, and the chain is what makes the
//! Ed25519 half trustworthy in a post-quantum world: the boot path walks
//! `pinned root LMS key -> root certificate -> signer certificate` and only then
//! uses the certified Ed25519 key. A certificate that names a different issuer,
//! a different subject key, or a different serial fails outright, because the
//! whole prefix is signed.

use vantheor_integrity::Digest;

use crate::{HASH_BYTES, PublicKey, SIGNATURE_BYTES, verify as verify_lms};

pub const MAGIC: [u8; 4] = *b"VNCF";
pub const VERSION: u8 = 1;
/// Hybrid suite: Ed25519 for cheap per-file checks, LMS for the trust anchor.
pub const SUITE_HYBRID: u8 = 1;
pub const NAME_BYTES: usize = 16;
pub const KEY_BYTES: usize = 32;

pub const VERSION_OFFSET: usize = 4;
pub const SUITE_OFFSET: usize = 5;
pub const SERIAL_OFFSET: usize = 6;
pub const NAME_OFFSET: usize = 10;
pub const KEY_OFFSET: usize = NAME_OFFSET + NAME_BYTES;
pub const ISSUER_OFFSET: usize = KEY_OFFSET + KEY_BYTES;
pub const SUBJECT_OFFSET: usize = ISSUER_OFFSET + HASH_BYTES;
/// Bytes covered by the issuer signature.
pub const SIGNED_BYTES: usize = SUBJECT_OFFSET + PublicKey::LENGTH;
/// Total record length.
pub const LENGTH: usize = SIGNED_BYTES + SIGNATURE_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateError {
    /// The record is not exactly [`LENGTH`] bytes long.
    Length,
    /// The record does not start with [`MAGIC`].
    Magic,
    /// The format version is not [`VERSION`].
    Version,
    /// The suite identifier is not supported.
    UnsupportedSuite,
    /// The subject LMS public key is malformed.
    SubjectKey,
    /// The issuer key id does not match the key that is checking the record.
    Issuer,
    /// The issuer signature does not verify.
    Signature,
}

/// Certificate contents that a verifier acts on.
#[derive(Clone, Copy)]
pub struct Subject {
    pub serial: u32,
    pub suite: u8,
    pub name: [u8; NAME_BYTES],
    /// Certified Ed25519 public key.
    pub key: [u8; KEY_BYTES],
    /// Key id of the certificate issuer.
    pub issuer: Digest,
    /// Certified LMS public key.
    pub public_key: PublicKey,
}

impl Subject {
    /// Subject name without the zero padding.
    pub fn name(&self) -> &str {
        let len = self
            .name
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(NAME_BYTES);
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}

/// Verifies `certificate` against `issuer` and returns the certified keys.
pub fn verify(certificate: &[u8], issuer: &PublicKey) -> Result<Subject, CertificateError> {
    if certificate.len() != LENGTH {
        return Err(CertificateError::Length);
    }
    if certificate[..4] != MAGIC {
        return Err(CertificateError::Magic);
    }
    if certificate[VERSION_OFFSET] != VERSION {
        return Err(CertificateError::Version);
    }
    if certificate[SUITE_OFFSET] != SUITE_HYBRID {
        return Err(CertificateError::UnsupportedSuite);
    }
    let public_key = PublicKey::decode(&certificate[SUBJECT_OFFSET..SIGNED_BYTES])
        .ok_or(CertificateError::SubjectKey)?;
    if certificate[ISSUER_OFFSET..SUBJECT_OFFSET] != issuer.key_id() {
        return Err(CertificateError::Issuer);
    }
    if !verify_lms(issuer, &certificate[..SIGNED_BYTES], &certificate[SIGNED_BYTES..]) {
        return Err(CertificateError::Signature);
    }

    let mut subject = Subject {
        serial: u32::from_be_bytes([
            certificate[SERIAL_OFFSET],
            certificate[SERIAL_OFFSET + 1],
            certificate[SERIAL_OFFSET + 2],
            certificate[SERIAL_OFFSET + 3],
        ]),
        suite: certificate[SUITE_OFFSET],
        name: [0u8; NAME_BYTES],
        key: [0u8; KEY_BYTES],
        issuer: [0u8; HASH_BYTES],
        public_key,
    };
    subject.name.copy_from_slice(&certificate[NAME_OFFSET..KEY_OFFSET]);
    subject.key.copy_from_slice(&certificate[KEY_OFFSET..ISSUER_OFFSET]);
    subject.issuer.copy_from_slice(&certificate[ISSUER_OFFSET..SUBJECT_OFFSET]);
    Ok(subject)
}

/// Number of messages `key` would need to sign to have its own certificate.
#[cfg(any(test, feature = "signer"))]
fn build(
    serial: u32,
    name: &str,
    key: &[u8; KEY_BYTES],
    issuer: Digest,
    subject_key: &PublicKey,
) -> [u8; LENGTH] {
    let mut certificate = [0u8; LENGTH];
    certificate[..4].copy_from_slice(&MAGIC);
    certificate[VERSION_OFFSET] = VERSION;
    certificate[SUITE_OFFSET] = SUITE_HYBRID;
    certificate[SERIAL_OFFSET..SERIAL_OFFSET + 4].copy_from_slice(&serial.to_be_bytes());
    let bytes = name.as_bytes();
    let take = bytes.len().min(NAME_BYTES);
    certificate[NAME_OFFSET..NAME_OFFSET + take].copy_from_slice(&bytes[..take]);
    certificate[KEY_OFFSET..ISSUER_OFFSET].copy_from_slice(key);
    certificate[ISSUER_OFFSET..SUBJECT_OFFSET].copy_from_slice(&issuer);
    certificate[SUBJECT_OFFSET..SIGNED_BYTES].copy_from_slice(&subject_key.encode());
    certificate
}

/// Issues a certificate for another key pair.
#[cfg(any(test, feature = "signer"))]
pub fn issue(
    issuer: &mut crate::Signer,
    serial: u32,
    name: &str,
    key: &[u8; KEY_BYTES],
    subject_key: &PublicKey,
) -> Option<[u8; LENGTH]> {
    let key_id = issuer.public_key().key_id();
    let mut certificate = build(serial, name, key, key_id, subject_key);
    let signature = issuer.sign(&certificate[..SIGNED_BYTES])?;
    certificate[SIGNED_BYTES..].copy_from_slice(&signature);
    Some(certificate)
}

/// Issues a self-signed certificate for the issuer's own key pair.
#[cfg(any(test, feature = "signer"))]
pub fn self_sign(
    issuer: &mut crate::Signer,
    serial: u32,
    name: &str,
    key: &[u8; KEY_BYTES],
) -> Option<[u8; LENGTH]> {
    let subject_key = issuer.public_key();
    let key_id = subject_key.key_id();
    let mut certificate = build(serial, name, key, key_id, &subject_key);
    let signature = issuer.sign(&certificate[..SIGNED_BYTES])?;
    certificate[SIGNED_BYTES..].copy_from_slice(&signature);
    Some(certificate)
}

/// True when the record declares the supported suite and version.
pub fn compatible(certificate: &[u8]) -> bool {
    certificate.len() == LENGTH
        && certificate[..4] == MAGIC
        && certificate[VERSION_OFFSET] == VERSION
        && certificate[SUITE_OFFSET] == SUITE_HYBRID
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Signer;

    #[test]
    fn layout_is_stable() {
        assert_eq!(SIGNED_BYTES, 142);
        assert_eq!(LENGTH, 142 + 1292);
        assert_eq!(SIGNATURE_BYTES, 1292);
    }

    #[test]
    fn rejects_short_and_foreign_records() {
        let root = Signer::from_seed(&[0x41u8; 32]).public_key();
        assert_eq!(verify(&[0u8; 10], &root).err(), Some(CertificateError::Length));
        let mut record = [0u8; LENGTH];
        assert_eq!(verify(&record, &root).err(), Some(CertificateError::Magic));
        record[..4].copy_from_slice(&MAGIC);
        assert_eq!(verify(&record, &root).err(), Some(CertificateError::Version));
        record[VERSION_OFFSET] = VERSION;
        assert_eq!(
            verify(&record, &root).err(),
            Some(CertificateError::UnsupportedSuite)
        );
        let mut signer = Signer::from_seed(&[0x42u8; 32]);
        let certificate = self_sign(&mut signer, 3, "root", &[0u8; KEY_BYTES]).expect("sign");
        assert!(compatible(&certificate));
        record = certificate;
        record[0] = b'X';
        assert_eq!(verify(&record, &root).err(), Some(CertificateError::Magic));
    }

    #[test]
    fn name_is_trimmed_and_bounded() {
        let mut signer = Signer::from_seed(&[0x43u8; 32]);
        let certificate =
            self_sign(&mut signer, 4, "vantheor-root-ca-name-longer", &[1u8; KEY_BYTES])
                .expect("sign");
        let subject = verify(&certificate, &signer.public_key()).expect("verify");
        assert_eq!(subject.name(), "vantheor-root-ca");
        assert_eq!(subject.serial, 4);
        assert_eq!(subject.suite, SUITE_HYBRID);
    }
}
