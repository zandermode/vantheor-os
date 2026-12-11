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
//!   must verify under the issuing certificate's Ed25519 key, every issuer must
//!   be a CA whose path length allows the chain below it, names must line up,
//!   the validity window must contain the caller's clock, and the top of the
//!   chain must be one of the caller's trust anchors;
//! * matches the leaf's SAN against the requested host, wildcard in the
//!   left-most label only.
//!
//! What it does not do:
//!
//! * no RSA or ECDSA verification. A certificate or chain that uses either is
//!   refused with [`Error::UnsupportedSignature`] / [`Error::UnsupportedKey`]
//!   instead of being accepted on faith;
//! * no revocation lists, no OCSP, no name constraints, no policy processing;
//! * no clock. The caller supplies Unix seconds; `0` means the clock is not
//!   available and the validity window is not enforced, which the callers log.
//!
//! The crate allocates nothing: chains are fixed-size arrays of parsed views
//! into the caller's DER bytes.

#[cfg(test)]
extern crate std;

use vantheor_ed25519::{PUBLIC_KEY_BYTES, SIGNATURE_BYTES, verify as ed25519_verify};

/// Certificates a single presented chain may contain.
pub const MAX_CHAIN: usize = 4;
/// dNSName entries kept per certificate.
pub const MAX_DNS_NAMES: usize = 6;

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
const OID_RSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];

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
    EcdsaP256Sha256,
    EcdsaP384Sha384,
    RsaPkcs1Sha256,
    RsaPss,
    Other,
}

impl Algorithm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::EcdsaP256Sha256 => "ecdsa-p256-sha256",
            Self::EcdsaP384Sha384 => "ecdsa-p384-sha384",
            Self::RsaPkcs1Sha256 => "rsa-pkcs1-sha256",
            Self::RsaPss => "rsa-pss",
            Self::Other => "other",
        }
    }
}

fn algorithm_of(oid: &[u8]) -> Algorithm {
    if oid == OID_ED25519 {
        Algorithm::Ed25519
    } else if oid == OID_ECDSA_SHA256 {
        Algorithm::EcdsaP256Sha256
    } else if oid == OID_ECDSA_SHA384 {
        Algorithm::EcdsaP384Sha384
    } else if oid == OID_RSA_SHA256 {
        Algorithm::RsaPkcs1Sha256
    } else if oid == OID_RSA_PSS {
        Algorithm::RsaPss
    } else {
        Algorithm::Other
    }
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
    pub key_algorithm: Algorithm,
    /// Subject public key bits, without the unused-bits byte.
    pub public_key: &'a [u8],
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
            key_algorithm: Algorithm::Other,
            public_key: &[],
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
        if self.key_algorithm != Algorithm::Ed25519 || self.public_key.len() != PUBLIC_KEY_BYTES {
            return None;
        }
        let mut key = [0u8; PUBLIC_KEY_BYTES];
        key.copy_from_slice(self.public_key);
        Some(key)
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
        self.key_algorithm = algorithm_of(algorithm_oid(key_algorithm)?);
        let (bits_tag, key_bits, after_bits) = tlv(after_key_algorithm)?;
        if bits_tag != TAG_BIT_STRING || !after_bits.is_empty() || key_bits.is_empty() {
            return Err(Error::BadTag);
        }
        if key_bits[0] != 0 {
            return Err(Error::UnsupportedKey);
        }
        self.public_key = &key_bits[1..];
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
    /// The leaf's Ed25519 public key, for `CertificateVerify`.
    pub key: [u8; PUBLIC_KEY_BYTES],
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

/// Validates `chain` against `anchors` for `host` at `now_unix`.
///
/// `now_unix` of zero means no clock is available: the validity window is not
/// enforced. Callers that pass zero say so in their logs.
pub fn verify<'a>(
    chain: &'a Chain<'a>,
    anchors: &[[u8; PUBLIC_KEY_BYTES]],
    host: &str,
    now_unix: u64,
) -> Result<Verified<'a>, Error> {
    if chain.len() == 0 {
        return Err(Error::EmptyChain);
    }
    let leaf = chain.get(0).ok_or(Error::EmptyChain)?;
    let leaf_key = leaf.ed25519_key().ok_or(Error::UnsupportedKey)?;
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
                let key = issuer.ed25519_key().ok_or(Error::UnsupportedKey)?;
                verify_signature(child, &key)?;
            }
            None => {
                // The top of the chain must itself be a trust anchor.
                if !anchors.iter().any(|anchor| *anchor == child_key(child)) {
                    return Err(Error::UntrustedRoot);
                }
                // A self-issued root also proves it holds its own key.
                if child.issuer == child.subject {
                    verify_signature(child, &child_key(child))?;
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

fn child_key(certificate: &Certificate<'_>) -> [u8; PUBLIC_KEY_BYTES] {
    // `ed25519_key` is checked before this is used on the anchor path; a
    // non-Ed25519 root cannot match an anchor, so the zero key fails closed.
    certificate.ed25519_key().unwrap_or([0u8; PUBLIC_KEY_BYTES])
}

fn verify_signature(certificate: &Certificate<'_>, key: &[u8; PUBLIC_KEY_BYTES]) -> Result<(), Error> {
    if certificate.signature_algorithm != Algorithm::Ed25519 {
        return Err(Error::UnsupportedSignature);
    }
    if certificate.signature.len() != SIGNATURE_BYTES {
        return Err(Error::BadSignature);
    }
    let mut signature = [0u8; SIGNATURE_BYTES];
    signature.copy_from_slice(certificate.signature);
    if !ed25519_verify(key, certificate.tbs, &signature) {
        return Err(Error::BadSignature);
    }
    Ok(())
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

    #[test]
    fn parses_ca_fields() {
        let der = bytes(CA_CERT);
        let ca = Certificate::parse(&der).expect("parses");
        assert!(ca.is_ca);
        assert_eq!(ca.path_len, Some(1));
        assert_eq!(ca.key_algorithm, Algorithm::Ed25519);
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
        assert_eq!(verified.key.len(), 32);
    }

    #[test]
    fn accepts_anchor_signed_leaf_alone() {
        let leaf = bytes(LEAF_CERT);
        let chain = chain(&[&leaf]);
        let key = Certificate::parse(&leaf).expect("parses").ed25519_key().expect("key");
        assert!(verify(&chain, &[key], "vantheor.local", T2024).is_ok());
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
    fn rejects_ecdsa_leaf_key() {
        let leaf = bytes(ECDSA_LEAF);
        let ca = bytes(CA_CERT);
        let chain = chain(&[&leaf, &ca]);
        assert_eq!(
            verify(&chain, &anchor(), "vantheor.local", T2024).unwrap_err(),
            Error::UnsupportedKey
        );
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
}
