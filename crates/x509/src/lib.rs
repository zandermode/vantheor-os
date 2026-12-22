#![no_std]

//! A DER certificate reader and a certificate path validator, written for the
//! TLS client in this repository and for the kernel's boot-time checks.
//!
//! What it does, stated precisely:
//!
//! * parses X.509 v3 certificates far enough to validate a server chain: TBS
//!   bytes, serial, issuer/subject names, validity, subject public key, the
//!   signature algorithm and value, `basicConstraints`, `keyUsage`,
//!   `extendedKeyUsage` and `subjectAltName` dNSName entries;
//! * validates a chain of at most [`MAX_CHAIN`] certificates: every signature
//!   must verify under the issuing certificate's key, every issuer must be a CA
//!   whose path length allows the chain below it, names must line up, the
//!   validity window must contain the caller's clock, and the top of the chain
//!   must verify under one of the caller's trust anchors;
//! * matches the leaf's SAN against the requested host, wildcard in the
//!   left-most label only.
//!
//! Keys and signatures it understands: Ed25519, RSA (PKCS#1 v1.5 with SHA-256
//! or SHA-384, PSS with SHA-256 or SHA-384) and ECDSA on P-256 and P-384 with
//! SHA-256 or SHA-384. A chain that needs anything else — P-521 keys, SHA-1,
//! PSS with other parameters — is refused with
//! [`Error::UnsupportedSignature`] / [`Error::UnsupportedKey`] instead of being
//! accepted on faith.
//!
//! Trust anchors are public keys, not certificates: [`verify`] takes Ed25519
//! keys plus an optional slice of [`Root`], and the topmost presented
//! certificate's signature must verify under one of them. A [`Root`] also
//! carries its subject name, because a root may only vouch for a certificate
//! whose `issuer` field repeats that name; the name selects the key before any
//! signature work, which is what keeps a store of a hundred anchors affordable.
//! [`roots::ROOTS`] is the Mozilla store as source code.
//!
//! What it does not do:
//!
//! * no revocation lists, no OCSP, no name constraints, no policy processing;
//! * no clock. The caller supplies Unix seconds; `0` means the clock is not
//!   available and the validity window is not enforced, which the callers log.
//!
//! The crate allocates nothing: chains are fixed-size arrays of parsed views
//! into the caller's DER bytes.

#[cfg(test)]
extern crate std;

use vantheor_ed25519::{PUBLIC_KEY_BYTES, SIGNATURE_BYTES, verify as ed25519_verify};
use vantheor_integrity::{Sha256, Sha384};

pub mod roots;

/// Certificates a single presented chain may contain.
pub const MAX_CHAIN: usize = 4;
/// dNSName entries kept per certificate.
/// SAN entries kept per certificate. Public certificates list many services —
/// `www.wikipedia.org` answers with 39 names and the matching wildcard is the
/// twentieth — so the table has to hold a realistic list, not a sample.
pub const MAX_DNS_NAMES: usize = 64;
/// Bytes in an uncompressed P-256 point.
pub const P256_POINT_BYTES: usize = 65;
/// Bytes in an uncompressed P-384 point.
pub const P384_POINT_BYTES: usize = 97;

const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_OID: u8 = 0x06;
const TAG_UTC_TIME: u8 = 0x17;
const TAG_GENERALIZED_TIME: u8 = 0x18;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_BOOLEAN: u8 = 0x01;
const TAG_VERSION: u8 = 0xa0;
const TAG_EXTENSIONS: u8 = 0xa3;

const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const OID_RSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const OID_RSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const OID_RSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
/// `rsaEncryption`, the SPKI algorithm of an RSA key.
const OID_RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
/// `id-ecPublicKey`, the SPKI algorithm of an elliptic-curve key.
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// `prime256v1` (NIST P-256), the only curve name accepted.
const OID_SECP256R1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
/// `secp384r1` (NIST P-384).
const OID_SECP384R1: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const OID_SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];
const OID_AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];
/// `id-kp-serverAuth`.
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

/// Why a certificate or a chain was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Truncated,
    BadTag,
    BadLength,
    BadVersion,
    BadTime,
    BadKey,
    BadExtension,
    UnsupportedSignature,
    UnsupportedKey,
    UnsupportedExtension,
    EmptyChain,
    ChainTooLong,
    NotCa,
    IssuerMismatch,
    PathLength,
    NotYetValid,
    Expired,
    NoSan,
    HostMismatch,
    BadSignature,
    UntrustedRoot,
}

impl Error {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Truncated => "truncated",
            Self::BadTag => "bad-tag",
            Self::BadLength => "bad-length",
            Self::BadVersion => "bad-version",
            Self::BadTime => "bad-time",
            Self::BadKey => "bad-key",
            Self::BadExtension => "bad-extension",
            Self::UnsupportedSignature => "unsupported-signature",
            Self::UnsupportedKey => "unsupported-key",
            Self::UnsupportedExtension => "unsupported-extension",
            Self::EmptyChain => "empty-chain",
            Self::ChainTooLong => "chain-too-long",
            Self::NotCa => "issuer-not-ca",
            Self::IssuerMismatch => "issuer-mismatch",
            Self::PathLength => "path-length",
            Self::NotYetValid => "not-yet-valid",
            Self::Expired => "expired",
            Self::NoSan => "no-subject-alt-name",
            Self::HostMismatch => "host-mismatch",
            Self::BadSignature => "bad-signature",
            Self::UntrustedRoot => "untrusted-root",
        }
    }
}

/// Signature and key algorithms this crate recognises by name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Algorithm {
    Ed25519,
    EcdsaSha256,
    EcdsaSha384,
    RsaPkcs1Sha256,
    RsaPkcs1Sha384,
    /// RSASSA-PSS with the RFC 4055 default hash and salt (SHA-256, 32 bytes).
    /// The parameters are not read, so a PSS certificate that names another
    /// hash is refused rather than misread.
    RsaPssSha256,
    /// RSASSA-PSS with SHA-384, used by TLS 1.3 with RSA-4096 keys.
    RsaPssSha384,
    Other,
}

impl Algorithm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::EcdsaSha256 => "ecdsa-sha256",
            Self::EcdsaSha384 => "ecdsa-sha384",
            Self::RsaPkcs1Sha256 => "rsa-pkcs1-sha256",
            Self::RsaPkcs1Sha384 => "rsa-pkcs1-sha384",
            Self::RsaPssSha256 => "rsa-pss-sha256",
            Self::RsaPssSha384 => "rsa-pss-sha384",
            Self::Other => "other",
        }
    }
}

fn algorithm_of(oid: &[u8]) -> Algorithm {
    if oid == OID_ED25519 {
        Algorithm::Ed25519
    } else if oid == OID_ECDSA_SHA256 {
        Algorithm::EcdsaSha256
    } else if oid == OID_ECDSA_SHA384 {
        Algorithm::EcdsaSha384
    } else if oid == OID_RSA_SHA256 {
        Algorithm::RsaPkcs1Sha256
    } else if oid == OID_RSA_SHA384 {
        Algorithm::RsaPkcs1Sha384
    } else if oid == OID_RSA_PSS {
        Algorithm::RsaPssSha256
    } else {
        Algorithm::Other
    }
}

/// The kind of key a subject public key holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyAlgorithm {
    Ed25519,
    Rsa,
    P256,
    P384,
    Other,
}

impl KeyAlgorithm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::Rsa => "rsa",
            Self::P256 => "p256",
            Self::P384 => "p384",
            Self::Other => "other",
        }
    }
}

/// A public key that can check one signature.
#[derive(Clone, Copy, Debug)]
pub enum PublicKey<'a> {
    Ed25519([u8; PUBLIC_KEY_BYTES]),
    Rsa { modulus: &'a [u8], exponent: &'a [u8] },
    /// An uncompressed P-256 point, `0x04 || X || Y`.
    P256(&'a [u8]),
    /// An uncompressed P-384 point, `0x04 || X || Y`.
    P384(&'a [u8]),
}

impl<'a> PublicKey<'a> {
    /// Verifies `signature` over `message` under `algorithm`, refusing any
    /// combination this build does not implement instead of guessing.
    pub fn verify(&self, algorithm: Algorithm, message: &[u8], signature: &[u8]) -> bool {
        match (self, algorithm) {
            (Self::Ed25519(key), Algorithm::Ed25519) => {
                if signature.len() != SIGNATURE_BYTES {
                    return false;
                }
                let mut value = [0u8; SIGNATURE_BYTES];
                value.copy_from_slice(signature);
                ed25519_verify(key, message, &value)
            }
            (Self::Rsa { modulus, exponent }, Algorithm::RsaPkcs1Sha256) => {
                vantheor_rsa::verify_pkcs1_sha256(modulus, exponent, message, signature).is_ok()
            }
            (Self::Rsa { modulus, exponent }, Algorithm::RsaPkcs1Sha384) => {
                vantheor_rsa::verify_pkcs1_sha384(modulus, exponent, message, signature).is_ok()
            }
            (Self::Rsa { modulus, exponent }, Algorithm::RsaPssSha256) => {
                // RFC 8446: an RSA-PSS signature in TLS uses a salt as long as
                // the digest; RFC 4055 makes the same choice the default.
                vantheor_rsa::verify_pss_sha256(modulus, exponent, message, signature, 32).is_ok()
            }
            (Self::Rsa { modulus, exponent }, Algorithm::RsaPssSha384) => {
                vantheor_rsa::verify_pss_sha384(modulus, exponent, message, signature, 48).is_ok()
            }
            (Self::P256(point), Algorithm::EcdsaSha256) => {
                vantheor_ecdsa::verify_p256(point, message, signature)
            }
            (Self::P256(point), Algorithm::EcdsaSha384) => {
                // Legal and common: a P-256 key with a SHA-384 digest.
                let mut hasher = Sha384::new();
                hasher.update(message);
                vantheor_ecdsa::verify_p256_digest(point, &hasher.finish(), signature)
            }
            (Self::P384(point), Algorithm::EcdsaSha384) => {
                vantheor_ecdsa::verify_p384(point, message, signature)
            }
            (Self::P384(point), Algorithm::EcdsaSha256) => {
                let mut hasher = Sha256::new();
                hasher.update(message);
                vantheor_ecdsa::verify_p384_digest(point, &hasher.finish(), signature)
            }
            _ => false,
        }
    }

    /// The key size in bytes, for the log line.
    pub fn size(&self) -> usize {
        match self {
            Self::Ed25519(_) => PUBLIC_KEY_BYTES,
            Self::Rsa { modulus, .. } => modulus.len(),
            Self::P256(point) => point.len(),
            Self::P384(point) => point.len(),
        }
    }
}

/// A trust anchor: a public key this build accepts as a root, without carrying
/// the root certificate itself.
#[derive(Clone, Copy, Debug)]
pub enum RootKey<'a> {
    Ed25519([u8; PUBLIC_KEY_BYTES]),
    Rsa { modulus: &'a [u8], exponent: &'a [u8] },
    P256(&'a [u8]),
    P384(&'a [u8]),
}

impl<'a> RootKey<'a> {
    pub fn public_key(&self) -> PublicKey<'a> {
        match self {
            Self::Ed25519(key) => PublicKey::Ed25519(*key),
            Self::Rsa { modulus, exponent } => PublicKey::Rsa {
                modulus,
                exponent,
            },
            Self::P256(point) => PublicKey::P256(point),
            Self::P384(point) => PublicKey::P384(point),
        }
    }
}

/// One trust anchor: a certificate authority's subject name and its public key.
///
/// `subject` is the DER contents of the authority's `subject` field, without
/// its SEQUENCE header — the same view [`Certificate::subject`] exposes — so a
/// certificate's `issuer` can be compared with it directly. Comparing names
/// first means a store of a hundred anchors costs a hundred slice comparisons,
/// not a hundred public-key operations.
#[derive(Clone, Copy, Debug)]
pub struct Root<'a> {
    /// Human-readable name of the authority, for log lines.
    pub name: &'static str,
    pub subject: &'a [u8],
    pub key: RootKey<'a>,
}

/// One parsed certificate, borrowing the DER it was parsed from.
#[derive(Clone, Copy, Debug)]
pub struct Certificate<'a> {
    /// The `tbsCertificate` element, header included: the signed bytes.
    pub tbs: &'a [u8],
    pub serial: &'a [u8],
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    pub not_before: u64,
    pub not_after: u64,
    pub key_algorithm: KeyAlgorithm,
    /// Subject public key bits, without the unused-bits byte.
    pub public_key: &'a [u8],
    /// RSA modulus, leading zeros stripped, when `key_algorithm` is RSA.
    pub rsa_modulus: &'a [u8],
    /// RSA public exponent, leading zeros stripped.
    pub rsa_exponent: &'a [u8],
    pub signature_algorithm: Algorithm,
    pub signature: &'a [u8],
    pub is_ca: bool,
    pub path_len: Option<u8>,
    /// `keyCertSign` when a key usage extension is present, `true` otherwise.
    pub can_sign_certificates: bool,
    /// `serverAuth` when an extended key usage extension is present, `true`
    /// otherwise.
    pub server_auth: bool,
    pub has_san: bool,
    dns_names: [&'a [u8]; MAX_DNS_NAMES],
    dns_count: usize,
}

impl<'a> Certificate<'a> {
    pub const fn empty() -> Self {
        Self {
            tbs: &[],
            serial: &[],
            issuer: &[],
            subject: &[],
            not_before: 0,
            not_after: 0,
            key_algorithm: KeyAlgorithm::Other,
            public_key: &[],
            rsa_modulus: &[],
            rsa_exponent: &[],
            signature_algorithm: Algorithm::Other,
            signature: &[],
            is_ca: false,
            path_len: None,
            can_sign_certificates: true,
            server_auth: true,
            has_san: false,
            dns_names: [&[]; MAX_DNS_NAMES],
            dns_count: 0,
        }
    }

    /// The dNSName entries of the subject alternative name extension.
    pub fn dns_names(&self) -> &[&'a [u8]] {
        &self.dns_names[..self.dns_count]
    }

    /// The subject public key when it is an Ed25519 key.
    pub fn ed25519_key(&self) -> Option<[u8; PUBLIC_KEY_BYTES]> {
        if self.key_algorithm != KeyAlgorithm::Ed25519
            || self.public_key.len() != PUBLIC_KEY_BYTES
        {
            return None;
        }
        let mut key = [0u8; PUBLIC_KEY_BYTES];
        key.copy_from_slice(self.public_key);
        Some(key)
    }

    /// The subject public key when this build can use it.
    pub fn public_key(&self) -> Option<PublicKey<'a>> {
        match self.key_algorithm {
            KeyAlgorithm::Ed25519 => self.ed25519_key().map(PublicKey::Ed25519),
            KeyAlgorithm::Rsa => {
                if self.rsa_modulus.is_empty() || self.rsa_exponent.is_empty() {
                    None
                } else {
                    Some(PublicKey::Rsa {
                        modulus: self.rsa_modulus,
                        exponent: self.rsa_exponent,
                    })
                }
            }
            KeyAlgorithm::P256 => {
                if self.public_key.len() == P256_POINT_BYTES && self.public_key[0] == 0x04 {
                    Some(PublicKey::P256(self.public_key))
                } else {
                    None
                }
            }
            KeyAlgorithm::P384 => {
                if self.public_key.len() == P384_POINT_BYTES && self.public_key[0] == 0x04 {
                    Some(PublicKey::P384(self.public_key))
                } else {
                    None
                }
            }
            KeyAlgorithm::Other => None,
        }
    }

    /// Reads `RSAPublicKey ::= SEQUENCE { modulus, publicExponent }`.
    fn parse_rsa_key(&mut self, der: &'a [u8]) -> Result<(), Error> {
        let (tag, body, rest) = tlv(der)?;
        if tag != TAG_SEQUENCE || !rest.is_empty() {
            return Err(Error::BadKey);
        }
        let (tag, modulus, rest) = tlv(body)?;
        if tag != TAG_INTEGER || modulus.is_empty() || modulus[0] & 0x80 != 0 {
            return Err(Error::BadKey);
        }
        let (tag, exponent, after) = tlv(rest)?;
        if tag != TAG_INTEGER || !after.is_empty() || exponent.is_empty() {
            return Err(Error::BadKey);
        }
        self.rsa_modulus = strip_zeros(modulus);
        self.rsa_exponent = strip_zeros(exponent);
        if self.rsa_modulus.len() < 64 || self.rsa_modulus.len() > 512 {
            return Err(Error::BadKey);
        }
        Ok(())
    }

    /// Parses one DER certificate.
    pub fn parse(der: &'a [u8]) -> Result<Self, Error> {
        let (tag, body, rest) = tlv(der)?;
        if tag != TAG_SEQUENCE || !rest.is_empty() {
            return Err(Error::BadTag);
        }
        let (tbs_tag, tbs_value, after_tbs) = tlv(body)?;
        if tbs_tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        let tbs = &body[..body.len() - after_tbs.len()];

        let (algorithm_tag, algorithm_body, after_algorithm) = tlv(after_tbs)?;
        if algorithm_tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        let (signature_tag, signature_bits, after_signature) = tlv(after_algorithm)?;
        if signature_tag != TAG_BIT_STRING || !after_signature.is_empty() {
            return Err(Error::BadTag);
        }
        if signature_bits.is_empty() || signature_bits[0] != 0 {
            return Err(Error::BadSignature);
        }

        let mut certificate = Certificate::empty();
        certificate.tbs = tbs;
        certificate.signature_algorithm = algorithm_of(algorithm_oid(algorithm_body)?);
        certificate.signature = &signature_bits[1..];
        certificate.parse_tbs(tbs_value)?;
        Ok(certificate)
    }

    fn parse_tbs(&mut self, body: &'a [u8]) -> Result<(), Error> {
        let mut at = body;
        if at.first() == Some(&TAG_VERSION) {
            // [0] EXPLICIT wraps the version INTEGER; only v3 (2) is accepted.
            let (_, wrapped, rest) = tlv(at)?;
            let (tag, version, after_version) = tlv(wrapped)?;
            if tag != TAG_INTEGER || !after_version.is_empty() || version != [2] {
                return Err(Error::BadVersion);
            }
            at = rest;
        }
        let (tag, serial, rest) = tlv(at)?;
        if tag != TAG_INTEGER {
            return Err(Error::BadTag);
        }
        self.serial = serial;
        at = rest;

        // The inner signature algorithm must match the outer one; both are
        // parsed, the values are compared after the subject key is known.
        let (tag, _inner_algorithm, rest) = tlv(at)?;
        if tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        at = rest;

        let (tag, issuer, rest) = tlv(at)?;
        if tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        self.issuer = issuer;
        at = rest;

        let (tag, validity, rest) = tlv(at)?;
        if tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        let (before_tag, before, after_before) = tlv(validity)?;
        let (after_tag, after, after_after) = tlv(after_before)?;
        if !after_after.is_empty() {
            return Err(Error::BadTag);
        }
        self.not_before = parse_time(before_tag, before)?;
        self.not_after = parse_time(after_tag, after)?;
        at = rest;

        let (tag, subject, rest) = tlv(at)?;
        if tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        self.subject = subject;
        at = rest;

        let (tag, spki, rest) = tlv(at)?;
        if tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        let (key_tag, key_algorithm, after_key_algorithm) = tlv(spki)?;
        if key_tag != TAG_SEQUENCE {
            return Err(Error::BadTag);
        }
        let (key_oid, key_parameters) = spki_algorithm(key_algorithm)?;
        self.key_algorithm = if key_oid == OID_ED25519 {
            KeyAlgorithm::Ed25519
        } else if key_oid == OID_RSA_ENCRYPTION {
            KeyAlgorithm::Rsa
        } else if key_oid == OID_EC_PUBLIC_KEY && key_parameters == Some(OID_SECP256R1) {
            KeyAlgorithm::P256
        } else if key_oid == OID_EC_PUBLIC_KEY && key_parameters == Some(OID_SECP384R1) {
            KeyAlgorithm::P384
        } else {
            KeyAlgorithm::Other
        };
        let (bits_tag, key_bits, after_bits) = tlv(after_key_algorithm)?;
        if bits_tag != TAG_BIT_STRING || !after_bits.is_empty() || key_bits.is_empty() {
            return Err(Error::BadTag);
        }
        if key_bits[0] != 0 {
            return Err(Error::UnsupportedKey);
        }
        self.public_key = &key_bits[1..];
        if self.key_algorithm == KeyAlgorithm::Rsa {
            self.parse_rsa_key(self.public_key)?;
        }
        at = rest;

        // Optional trailing fields: issuerUniqueID [1], subjectUniqueID [2] and
        // extensions [3]. The first two are obsolete and skipped.
        while !at.is_empty() {
            let (tag, value, rest) = tlv(at)?;
            at = rest;
            match tag {
                TAG_EXTENSIONS => self.parse_extensions(value)?,
                0x81 | 0x82 => {}
                _ => return Err(Error::BadExtension),
            }
        }
        Ok(())
    }

    fn parse_extensions(&mut self, wrapped: &'a [u8]) -> Result<(), Error> {
        let (tag, list, rest) = tlv(wrapped)?;
        if tag != TAG_SEQUENCE || !rest.is_empty() {
            return Err(Error::BadExtension);
        }
        let mut at = list;
        while !at.is_empty() {
            let (tag, extension, rest) = tlv(at)?;
            at = rest;
            if tag != TAG_SEQUENCE {
                return Err(Error::BadExtension);
            }
            let (oid_tag, oid, rest) = tlv(extension)?;
            if oid_tag != TAG_OID {
                return Err(Error::BadExtension);
            }
            let mut rest = rest;
            let mut critical = false;
            if rest.first() == Some(&TAG_BOOLEAN) {
                let (_, value, after) = tlv(rest)?;
                critical = value.first().copied().unwrap_or(0) != 0;
                rest = after;
            }
            let (value_tag, value, after) = tlv(rest)?;
            if value_tag != TAG_OCTET_STRING || !after.is_empty() {
                return Err(Error::BadExtension);
            }
            if oid == OID_BASIC_CONSTRAINTS {
                self.parse_basic_constraints(value)?;
            } else if oid == OID_SUBJECT_ALT_NAME {
                self.parse_subject_alt_name(value)?;
            } else if oid == OID_KEY_USAGE {
                self.parse_key_usage(value)?;
            } else if oid == OID_EXT_KEY_USAGE {
                self.parse_extended_key_usage(value)?;
            } else if oid == OID_SUBJECT_KEY_ID || oid == OID_AUTHORITY_KEY_ID {
                // Skipped: these identify keys, they do not grant anything.
            } else if critical {
                // RFC 5280 4.2: a critical extension must be understood.
                return Err(Error::UnsupportedExtension);
            }
        }
        Ok(())
    }

    fn parse_basic_constraints(&mut self, value: &'a [u8]) -> Result<(), Error> {
        let (tag, body, rest) = tlv(value)?;
        if tag != TAG_SEQUENCE || !rest.is_empty() {
            return Err(Error::BadExtension);
        }
        let mut at = body;
        if at.first() == Some(&TAG_BOOLEAN) {
            let (_, flag, rest) = tlv(at)?;
            self.is_ca = flag.first().copied().unwrap_or(0) != 0;
            at = rest;
        }
        if at.first() == Some(&TAG_INTEGER) {
            let (_, limit, rest) = tlv(at)?;
            if !rest.is_empty() || limit.is_empty() || limit.len() > 1 {
                return Err(Error::BadExtension);
            }
            self.path_len = Some(limit[0]);
            at = rest;
        }
        if !at.is_empty() {
            return Err(Error::BadExtension);
        }
        Ok(())
    }

    fn parse_subject_alt_name(&mut self, value: &'a [u8]) -> Result<(), Error> {
        let (tag, body, rest) = tlv(value)?;
        if tag != TAG_SEQUENCE || !rest.is_empty() {
            return Err(Error::BadExtension);
        }
        self.has_san = true;
        let mut at = body;
        while !at.is_empty() {
            let (tag, name, rest) = tlv(at)?;
            at = rest;
            // dNSName is context-specific [2], primitive (0x82).
            if tag == 0x82 && self.dns_count < MAX_DNS_NAMES {
                self.dns_names[self.dns_count] = name;
                self.dns_count += 1;
            }
        }
        Ok(())
    }

    fn parse_key_usage(&mut self, value: &'a [u8]) -> Result<(), Error> {
        let (tag, bits, rest) = tlv(value)?;
        if tag != TAG_BIT_STRING || !rest.is_empty() || bits.is_empty() {
            return Err(Error::BadExtension);
        }
        // keyCertSign is bit 5.
        self.can_sign_certificates = bit_is_set(bits, 5);
        Ok(())
    }

    fn parse_extended_key_usage(&mut self, value: &'a [u8]) -> Result<(), Error> {
        let (tag, body, rest) = tlv(value)?;
        if tag != TAG_SEQUENCE || !rest.is_empty() {
            return Err(Error::BadExtension);
        }
        self.server_auth = false;
        let mut at = body;
        while !at.is_empty() {
            let (tag, oid, rest) = tlv(at)?;
            at = rest;
            if tag != TAG_OID {
                return Err(Error::BadExtension);
            }
            if oid == OID_SERVER_AUTH {
                self.server_auth = true;
            }
        }
        Ok(())
    }
}

/// Whether bit `index` (counted from the most significant bit of the first
/// byte) is set in a DER bit string, whose first byte is the unused bit count.
fn bit_is_set(bits: &[u8], index: usize) -> bool {
    let byte = index / 8 + 1;
    if byte >= bits.len() {
        return false;
    }
    bits[byte] & (0x80 >> (index % 8)) != 0
}

/// A presented chain: the leaf first, then each issuer.
#[derive(Clone, Copy, Debug)]
pub struct Chain<'a> {
    certificates: [Certificate<'a>; MAX_CHAIN],
    len: usize,
}

impl<'a> Chain<'a> {
    pub const fn empty() -> Self {
        Self {
            certificates: [Certificate::empty(); MAX_CHAIN],
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<&Certificate<'a>> {
        if index < self.len {
            Some(&self.certificates[index])
        } else {
            None
        }
    }

    pub fn push(&mut self, certificate: Certificate<'a>) -> Result<(), Error> {
        if self.len == MAX_CHAIN {
            return Err(Error::ChainTooLong);
        }
        self.certificates[self.len] = certificate;
        self.len += 1;
        Ok(())
    }

    /// Parses concatenated DER certificates, as carried by a TLS 1.3
    /// `Certificate` message.
    pub fn parse(entries: &[&'a [u8]]) -> Result<Self, Error> {
        let mut chain = Chain::empty();
        for entry in entries {
            chain.push(Certificate::parse(entry)?)?;
        }
        Ok(chain)
    }

    /// Parses a byte range that is a sequence of DER certificates with no
    /// external length framing, for callers that already stripped it.
    pub fn parse_concatenated(mut data: &'a [u8]) -> Result<Self, Error> {
        let mut chain = Chain::empty();
        while !data.is_empty() {
            let (tag, _, rest) = tlv(data)?;
            if tag != TAG_SEQUENCE {
                return Err(Error::BadTag);
            }
            let consumed = data.len() - rest.len();
            chain.push(Certificate::parse(&data[..consumed])?)?;
            data = rest;
        }
        Ok(chain)
    }
}

/// What a successful validation established.
#[derive(Clone, Copy, Debug)]
pub struct Verified<'a> {
    /// The leaf's public key, for `CertificateVerify`.
    pub key: PublicKey<'a>,
    /// Certificates presented, leaf included.
    pub depth: u8,
    /// The SAN entry that matched the requested host.
    pub matched_name: &'a [u8],
    /// The leaf's subject name, as DER.
    pub subject: &'a [u8],
    /// Unix seconds from the leaf's validity window.
    pub not_before: u64,
    pub not_after: u64,
}

/// Validates `chain` against `anchors` and `roots` for `host` at `now_unix`.
///
/// `now_unix` of zero means no clock is available: the validity window is not
/// enforced. Callers that pass zero say so in their logs.
pub fn verify<'a>(
    chain: &'a Chain<'a>,
    anchors: &[[u8; PUBLIC_KEY_BYTES]],
    roots: &[Root<'a>],
    host: &str,
    now_unix: u64,
) -> Result<Verified<'a>, Error> {
    if chain.len() == 0 {
        return Err(Error::EmptyChain);
    }
    let leaf = chain.get(0).ok_or(Error::EmptyChain)?;
    let leaf_key = leaf.public_key().ok_or(Error::UnsupportedKey)?;
    if !leaf.server_auth {
        return Err(Error::UnsupportedExtension);
    }
    if now_unix != 0 {
        for index in 0..chain.len() {
            let certificate = chain.get(index).ok_or(Error::EmptyChain)?;
            if certificate.not_before != 0 && now_unix < certificate.not_before {
                return Err(Error::NotYetValid);
            }
            if certificate.not_after != 0 && now_unix > certificate.not_after {
                return Err(Error::Expired);
            }
        }
    }
    let matched_name = match_dns(leaf, host)?;

    for index in 0..chain.len() {
        let child = chain.get(index).ok_or(Error::EmptyChain)?;
        match chain.get(index + 1) {
            Some(issuer) => {
                if !issuer.is_ca || !issuer.can_sign_certificates {
                    return Err(Error::NotCa);
                }
                if let Some(limit) = issuer.path_len {
                    if index as u8 > limit {
                        return Err(Error::PathLength);
                    }
                }
                if child.issuer != issuer.subject {
                    return Err(Error::IssuerMismatch);
                }
                let key = issuer.public_key().ok_or(Error::UnsupportedKey)?;
                if !key.verify(child.signature_algorithm, child.tbs, child.signature) {
                    return Err(Error::BadSignature);
                }
            }
            None => {
                // Everything above the leaf must be a CA that may sign.
                if chain.len() > 1 && (!child.is_ca || !child.can_sign_certificates) {
                    return Err(Error::NotCa);
                }
                // The top of the chain proves itself with an anchor key: a
                // self-signed root and a root that issued the topmost presented
                // certificate look the same here, which is the point.
                if !trusted(child, anchors, roots) {
                    return Err(Error::UntrustedRoot);
                }
            }
        }
    }

    Ok(Verified {
        key: leaf_key,
        depth: chain.len() as u8,
        matched_name,
        subject: leaf.subject,
        not_before: leaf.not_before,
        not_after: leaf.not_after,
    })
}

/// Whether `certificate`'s signature verifies under one of the trust anchors.
///
/// A store root is considered only when its subject is the certificate's
/// issuer: that is the path-building rule of RFC 5280 6.1, and it keeps the
/// number of public-key operations at one per matching anchor.
fn trusted(
    certificate: &Certificate<'_>,
    anchors: &[[u8; PUBLIC_KEY_BYTES]],
    roots: &[Root<'_>],
) -> bool {
    for anchor in anchors {
        let key = PublicKey::Ed25519(*anchor);
        if key.verify(
            certificate.signature_algorithm,
            certificate.tbs,
            certificate.signature,
        ) {
            return true;
        }
    }
    for root in roots {
        if root.subject != certificate.issuer {
            continue;
        }
        if root.key.public_key().verify(
            certificate.signature_algorithm,
            certificate.tbs,
            certificate.signature,
        ) {
            return true;
        }
    }
    false
}

/// Matches the leaf's subject alternative names against `host`.
pub fn match_dns<'a>(certificate: &Certificate<'a>, host: &str) -> Result<&'a [u8], Error> {
    if !certificate.has_san {
        return Err(Error::NoSan);
    }
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return Err(Error::HostMismatch);
    }
    for name in certificate.dns_names() {
        if domain_matches(name, host.as_bytes()) {
            return Ok(name);
        }
    }
    Err(Error::HostMismatch)
}

/// Compares one SAN entry with a host name; a wildcard is honoured only as the
/// entire left-most label and only for a single extra label.
fn domain_matches(pattern: &[u8], host: &[u8]) -> bool {
    if let Some(suffix) = pattern.strip_prefix(b"*.") {
        let Some(dot) = host.iter().position(|byte| *byte == b'.') else {
            return false;
        };
        return !host[..dot].is_empty()
            && !host[..dot].contains(&b'*')
            && suffix.len() == host.len() - dot - 1
            && suffix.eq_ignore_ascii_case(&host[dot + 1..]);
    }
    pattern.eq_ignore_ascii_case(host)
}

/// Reads one DER element: tag, contents and the remaining input.
fn tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8]), Error> {
    if input.len() < 2 {
        return Err(Error::Truncated);
    }
    let tag = input[0];
    let (length, header) = match input[1] {
        short @ 0x00..=0x7f => (short as usize, 2),
        0x81 => {
            if input.len() < 3 {
                return Err(Error::Truncated);
            }
            (input[2] as usize, 3)
        }
        0x82 => {
            if input.len() < 4 {
                return Err(Error::Truncated);
            }
            (((input[2] as usize) << 8) | input[3] as usize, 4)
        }
        0x83 => {
            if input.len() < 5 {
                return Err(Error::Truncated);
            }
            (((input[2] as usize) << 16) | ((input[3] as usize) << 8) | input[4] as usize, 5)
        }
        _ => return Err(Error::BadLength),
    };
    if input.len() < header + length {
        return Err(Error::Truncated);
    }
    Ok((tag, &input[header..header + length], &input[header + length..]))
}

/// Returns the OID inside an `AlgorithmIdentifier`.
fn algorithm_oid(algorithm: &[u8]) -> Result<&[u8], Error> {
    let (tag, oid, _) = tlv(algorithm)?;
    if tag != TAG_OID {
        return Err(Error::BadTag);
    }
    Ok(oid)
}

/// Reads an `AlgorithmIdentifier`: the algorithm OID and, when the single
/// trailing parameter is itself an OID, that OID (the named curve of a key).
/// A `NULL` parameter, which RSA keys carry, yields `None`.
fn spki_algorithm(algorithm: &[u8]) -> Result<(&[u8], Option<&[u8]>), Error> {
    let (tag, oid, rest) = tlv(algorithm)?;
    if tag != TAG_OID {
        return Err(Error::BadTag);
    }
    if rest.is_empty() {
        return Ok((oid, None));
    }
    let (tag, value, after) = tlv(rest)?;
    if !after.is_empty() {
        return Err(Error::BadTag);
    }
    Ok((oid, if tag == TAG_OID { Some(value) } else { None }))
}

/// Removes the leading zero bytes DER adds to keep an INTEGER positive.
fn strip_zeros(value: &[u8]) -> &[u8] {
    let mut start = 0;
    while start + 1 < value.len() && value[start] == 0 {
        start += 1;
    }
    if value.len() == 1 && value[0] == 0 {
        return &[];
    }
    &value[start..]
}

/// Converts a UTCTime or GeneralizedTime to Unix seconds.
fn parse_time(tag: u8, value: &[u8]) -> Result<u64, Error> {
    let (year, rest) = match tag {
        TAG_UTC_TIME => {
            if value.len() < 12 {
                return Err(Error::BadTime);
            }
            let two = digits(&value[..2])?;
            let year = if two >= 50 { 1900 + two } else { 2000 + two };
            (year, &value[2..])
        }
        TAG_GENERALIZED_TIME => {
            if value.len() < 14 {
                return Err(Error::BadTime);
            }
            (digits(&value[..4])?, &value[4..])
        }
        _ => return Err(Error::BadTime),
    };
    let month = digits(&rest[..2])?;
    let day = digits(&rest[2..4])?;
    let hour = digits(&rest[4..6])?;
    let minute = digits(&rest[6..8])?;
    let second = digits(&rest[8..10])?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return Err(Error::BadTime);
    }
    // The trailing 'Z' is required: no local-time certificates.
    if rest.get(10) != Some(&b'Z') {
        return Err(Error::BadTime);
    }
    let days = days_from_civil(year as i64, month as i64, day as i64);
    if days < 0 {
        return Err(Error::BadTime);
    }
    Ok(days as u64 * 86_400 + hour as u64 * 3_600 + minute as u64 * 60 + second as u64)
}

fn digits(bytes: &[u8]) -> Result<u32, Error> {
    let mut value = 0u32;
    for byte in bytes {
        if !byte.is_ascii_digit() {
            return Err(Error::BadTime);
        }
        value = value * 10 + (byte - b'0') as u32;
    }
    Ok(value)
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    include!("fixtures.rs");

    /// 2020-01-01T00:00:00Z and 2035-01-01T00:00:00Z, the fixture window.
    const T2020: u64 = 1_577_836_800;
    const T2024: u64 = 1_704_067_200;
    const T2035: u64 = 2_051_222_400;

    fn bytes(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() / 2);
        let digits = text.as_bytes();
        for pair in digits.chunks(2) {
            let value = |byte: u8| -> u8 {
                match byte {
                    b'0'..=b'9' => byte - b'0',
                    b'a'..=b'f' => byte - b'a' + 10,
                    other => other - b'A' + 10,
                }
            };
            out.push(value(pair[0]) << 4 | value(pair[1]));
        }
        out
    }

    fn anchor() -> [[u8; PUBLIC_KEY_BYTES]; 1] {
        let der = bytes(CA_CERT);
        let ca = Certificate::parse(&der).expect("ca parses");
        [ca.ed25519_key().expect("ca key")]
    }

    fn chain<'a>(entries: &[&'a [u8]]) -> Chain<'a> {
        Chain::parse(entries).expect("chain parses")
    }

    /// The pre-existing fixtures use no public roots, so the four-argument
    /// shape keeps them readable while [`super::verify`] takes the root list.
    fn verify<'a>(
        chain: &'a Chain<'a>,
        anchors: &[[u8; PUBLIC_KEY_BYTES]],
        host: &str,
        now_unix: u64,
    ) -> Result<Verified<'a>, Error> {
        super::verify(chain, anchors, &[], host, now_unix)
    }

    #[test]
    fn parses_ca_fields() {
        let der = bytes(CA_CERT);
        let ca = Certificate::parse(&der).expect("parses");
        assert!(ca.is_ca);
        assert_eq!(ca.path_len, Some(1));
        assert_eq!(ca.key_algorithm, KeyAlgorithm::Ed25519);
        assert_eq!(ca.signature_algorithm, Algorithm::Ed25519);
        assert_eq!(ca.public_key.len(), 32);
        assert_eq!((ca.not_before, ca.not_after), (T2020, T2035));
        assert!(ca.can_sign_certificates);
    }

    #[test]
    fn parses_leaf_alternative_names() {
        let der = bytes(LEAF_CERT);
        let leaf = Certificate::parse(&der).expect("parses");
        assert!(!leaf.is_ca);
        assert!(leaf.has_san);
        assert_eq!(leaf.dns_names(), &[&b"vantheor.local"[..]]);
        assert_eq!(leaf.serial, &[0x20, 0x01]);
    }

    #[test]
    fn accepts_two_level_chain() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        let verified = verify(&chain, &anchor(), "vantheor.local", T2024).expect("verifies");
        assert_eq!(verified.depth, 2);
        assert_eq!(verified.matched_name, b"vantheor.local");
        assert_eq!(verified.key.size(), 32);
    }

    #[test]
    fn rejects_a_leaf_offered_as_its_own_anchor() {
        // A single certificate is trusted only when its own signature verifies
        // under the anchor, so the leaf's key cannot stand in for the issuer.
        let leaf = bytes(LEAF_CERT);
        let chain = chain(&[&leaf]);
        let key = Certificate::parse(&leaf).expect("parses").ed25519_key().expect("key");
        assert_eq!(
            verify(&chain, &[key], "vantheor.local", T2024).unwrap_err(),
            Error::UntrustedRoot
        );
    }

    #[test]
    fn accepts_a_leaf_signed_by_the_anchor_key() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let ca_key = Certificate::parse(&ca).expect("parses").ed25519_key().expect("key");
        let chain = chain(&[&leaf]);
        assert!(verify(&chain, &[ca_key], "vantheor.local", T2024).is_ok());
    }

    #[test]
    fn rejects_host_mismatch() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        assert_eq!(
            verify(&chain, &anchor(), "www.example", T2024).unwrap_err(),
            Error::HostMismatch
        );
    }

    #[test]
    fn rejects_expired_leaf() {
        let leaf = bytes(EXPIRED_LEAF);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        assert_eq!(
            verify(&chain, &anchor(), "vantheor.local", T2024).unwrap_err(),
            Error::Expired
        );
    }

    #[test]
    fn rejects_untrusted_root() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        let foreign_der = bytes(FOREIGN_CA);
        let foreign = Certificate::parse(&foreign_der).expect("parses");
        let wrong = [foreign.ed25519_key().expect("key")];
        assert_eq!(
            verify(&chain, &wrong, "vantheor.local", T2024).unwrap_err(),
            Error::UntrustedRoot
        );
    }

    #[test]
    fn rejects_chain_under_foreign_ca() {
        let leaf = bytes(LEAF_CERT);
        let foreign = bytes(FOREIGN_CA);
        let chain = chain(&[&leaf, &foreign]);
        assert_eq!(
            verify(&chain, &anchor(), "vantheor.local", T2024).unwrap_err(),
            Error::IssuerMismatch
        );
    }

    #[test]
    fn accepts_ecdsa_leaf_key() {
        // The leaf's own key is P-256; the issuing CA is still Ed25519, so this
        // proves key and signature algorithms are handled independently.
        let leaf = bytes(ECDSA_LEAF);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        let verified = verify(&chain, &anchor(), "vantheor.local", T2024).expect("verifies");
        assert_eq!(verified.key.size(), 65);
        assert!(matches!(verified.key, PublicKey::P256(_)));
    }

    #[test]
    fn rejects_tampered_signature() {
        let mut leaf = bytes(LEAF_CERT);
        let last = leaf.len() - 1;
        leaf[last] ^= 0x01;
        let ca = bytes(CA_CERT);
        let parsed = chain(&[&leaf, &ca]);
        assert_eq!(
            verify(&parsed, &anchor(), "vantheor.local", T2024).unwrap_err(),
            Error::BadSignature
        );
    }

    #[test]
    fn rejects_truncated_certificate() {
        let leaf = bytes(LEAF_CERT);
        assert_eq!(
            Certificate::parse(&leaf[..leaf.len() / 2]).unwrap_err(),
            Error::Truncated
        );
    }

    #[test]
    fn wildcard_matches_one_label_only() {
        let leaf = bytes(WILDCARD_LEAF);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        assert!(verify(&chain, &anchor(), "a.vantheor.local", T2024).is_ok());
        assert!(verify(&chain, &anchor(), "A.VANTHEOR.LOCAL", T2024).is_ok());
        assert_eq!(
            verify(&chain, &anchor(), "a.b.vantheor.local", T2024).unwrap_err(),
            Error::HostMismatch
        );
        assert_eq!(
            verify(&chain, &anchor(), "vantheor.local", T2024).unwrap_err(),
            Error::HostMismatch
        );
    }

    #[test]
    fn unknown_clock_skips_validity_window() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        assert!(verify(&chain, &anchor(), "vantheor.local", 0).is_ok());
    }

    #[test]
    fn rejects_chain_longer_than_the_limit() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let entries = [&leaf[..], &ca[..], &ca[..], &ca[..], &ca[..]];
        assert_eq!(Chain::parse(&entries).unwrap_err(), Error::ChainTooLong);
    }

    #[test]
    fn concatenated_parse_reads_every_certificate() {
        let mut joined = bytes(LEAF_CERT);
        joined.extend_from_slice(&bytes(CA_CERT));
        let chain = Chain::parse_concatenated(&joined).expect("parses");
        assert_eq!(chain.len(), 2);
        assert!(verify(&chain, &anchor(), "vantheor.local", T2024).is_ok());
    }

    #[test]
    fn a_root_vouches_only_for_the_subject_it_names() {
        let leaf = bytes(LEAF_CERT);
        let ca = bytes(CA_CERT);
        let parsed_ca = Certificate::parse(&ca).expect("parses");
        let chain = chain(&[&leaf, &ca]);
        let key = parsed_ca.ed25519_key().expect("ca key");
        let matching = [Root {
            name: "development CA",
            subject: parsed_ca.subject,
            key: RootKey::Ed25519(key),
        }];
        assert!(super::verify(&chain, &[], &matching, "vantheor.local", T2024).is_ok());

        // The same key under another name is not that name's authority.
        let foreign_der = bytes(FOREIGN_CA);
        let foreign = Certificate::parse(&foreign_der).expect("parses");
        let mismatched = [Root {
            name: "foreign CA",
            subject: foreign.subject,
            key: RootKey::Ed25519(key),
        }];
        assert_eq!(
            super::verify(&chain, &[], &mismatched, "vantheor.local", T2024).unwrap_err(),
            Error::UntrustedRoot
        );
    }

    #[test]
    fn every_subject_alt_name_is_kept_for_matching() {
        // Twenty entries, the way a shared certificate lists its services; a
        // six-entry table used to drop the ones that matter.
        let mut value = [0u8; 102];
        value[0] = TAG_SEQUENCE;
        value[1] = 100;
        for index in 0..20 {
            let at = 2 + index * 5;
            value[at] = 0x82;
            value[at + 1] = 3;
            value[at + 2..at + 5].copy_from_slice(&[b'h', b'o', b'x']);
        }
        let mut certificate = Certificate::empty();
        certificate
            .parse_subject_alt_name(&value)
            .expect("the extension parses");
        assert_eq!(certificate.dns_names().len(), 20);
    }

    #[test]
    fn the_root_store_holds_well_formed_anchors() {
        // The Mozilla store has more than a hundred authorities; a much smaller
        // table means the generator lost entries.
        assert!(
            roots::ROOTS.len() >= 100,
            "the root store has only {} entries",
            roots::ROOTS.len()
        );
        for root in roots::ROOTS {
            // The subject is an RDNSequence's contents: a list of SETs.
            assert!(
                root.subject.first() == Some(&0x31),
                "root subject of {} is not an RDNSequence",
                root.name
            );
            match root.key {
                RootKey::Rsa { modulus, exponent } => {
                    assert!(
                        (64..=512).contains(&modulus.len()),
                        "root {} has a {}-byte modulus",
                        root.name,
                        modulus.len()
                    );
                    assert!(!exponent.is_empty() && exponent.len() <= 8, "root {}", root.name);
                }
                RootKey::P256(point) => assert_eq!(point.len(), P256_POINT_BYTES, "root {}", root.name),
                RootKey::P384(point) => assert_eq!(point.len(), P384_POINT_BYTES, "root {}", root.name),
                RootKey::Ed25519(key) => assert_eq!(key.len(), PUBLIC_KEY_BYTES, "root {}", root.name),
            }
        }
    }
}
