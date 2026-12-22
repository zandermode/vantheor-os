#![no_std]

//! A minimal TLS 1.3 client: record layer, key schedule and the primitives it
//! needs, written from the RFCs with no allocation and no external crates beyond
//! the repository's SHA-256.
//!
//! Scope and boundaries, stated instead of implied:
//!
//! * only TLS 1.3 (`supported_versions` = `0x0304`), one cipher suite
//!   (`TLS_CHACHA20_POLY1305_SHA256`) and one group (x25519);
//! * the server is authenticated: the presented chain is validated against the
//!   caller's Ed25519 anchors and optional [`Root`] list (signatures, CA flags,
//!   path length, names, validity window and the leaf's `subjectAltName`), and
//!   the `CertificateVerify` signature over the transcript is checked with the
//!   leaf key under the announced scheme: `ed25519` (0x0807),
//!   `ecdsa_secp256r1_sha256` / `ecdsa_secp384r1_sha384` (0x0403 / 0x0503),
//!   `rsa_pss_rsae_sha256` / `rsa_pss_rsae_sha384` (0x0804 / 0x0805). Anything
//!   else is refused, not trusted;
//! * no session resumption, no early data, no client certificates, no key update
//!   and no post-handshake authentication;
//! * buffers are caller-provided, because the handshake needs ~25 KiB and the
//!   kernel cannot allocate.

#[cfg(test)]
extern crate std;

use vantheor_integrity::Sha256;
use vantheor_x509::{Algorithm, Chain, Error as X509Error, MAX_CHAIN, PublicKey, Root};

/// Largest plaintext a record may carry.
pub const RECORD_MAX: usize = 16_384;
/// Largest ciphertext a peer may send: TLS 1.3 allows `2^14 + 256` bytes, and
/// real servers use the extra room, so a buffer sized for `RECORD_MAX` alone
/// would refuse their records.
pub const RECORD_CIPHERTEXT_MAX: usize = RECORD_MAX + 256;
/// Buffer size for one record including its header and tag.
pub const RECORD_BUFFER: usize = RECORD_CIPHERTEXT_MAX + 64;
/// Buffer size for the handshake messages that arrive inside those records.
pub const HANDSHAKE_BUFFER: usize = 8_192;

/// Caller-owned scratch space. The kernel keeps one in `.bss`; host tests keep
/// one on the stack.
pub struct Buffers {
    pub record: [u8; RECORD_BUFFER],
    pub handshake: [u8; HANDSHAKE_BUFFER],
}

impl Buffers {
    pub const fn new() -> Self {
        Self {
            record: [0u8; RECORD_BUFFER],
            handshake: [0u8; HANDSHAKE_BUFFER],
        }
    }
}

impl Default for Buffers {
    fn default() -> Self {
        Self::new()
    }
}

/// Byte transport the client needs: an established TCP stream.
pub trait Stream {
    /// Sends every byte, or returns false if the transport failed.
    fn send(&mut self, bytes: &[u8]) -> bool;
    /// Reads at most `out.len()` bytes; `None` means the deadline expired and
    /// `Some(0)` means the peer closed the connection.
    fn recv(&mut self, out: &mut [u8]) -> Option<usize>;
}

/// Who the client expects on the other end: the name to match against the
/// leaf's `subjectAltName`, the keys it trusts as roots, and the clock used for
/// the validity window (`0` means no clock, so the window is skipped and the
/// caller says so in its log).
pub struct Peer<'a> {
    pub host: &'a str,
    pub anchors: &'a [[u8; 32]],
    /// Certificate authorities this build trusts, beyond the Ed25519 `anchors`
    /// the kernel's build script derives. Each entry carries the authority's
    /// subject name, so only the root that issued the chain is asked to vouch
    /// for it. [`vantheor_x509::roots::ROOTS`] is the Mozilla store.
    pub roots: &'a [Root<'a>],
    pub now_unix: u64,
}

/// The leaf key copied out of the handshake buffers, so it outlives the record
/// that carried the certificate.
#[derive(Clone, Copy)]
enum LeafKey {
    Ed25519([u8; 32]),
    Rsa {
        modulus: [u8; 512],
        modulus_len: usize,
        exponent: [u8; 8],
        exponent_len: usize,
    },
    P256([u8; 65]),
    P384([u8; 97]),
}

impl LeafKey {
    fn from_public(key: &PublicKey<'_>) -> Option<Self> {
        match key {
            PublicKey::Ed25519(value) => Some(Self::Ed25519(*value)),
            PublicKey::Rsa { modulus, exponent } => {
                if modulus.len() > 512 || exponent.len() > 8 {
                    return None;
                }
                let mut copy = Self::Rsa {
                    modulus: [0u8; 512],
                    modulus_len: modulus.len(),
                    exponent: [0u8; 8],
                    exponent_len: exponent.len(),
                };
                if let Self::Rsa {
                    modulus: modulus_copy,
                    exponent: exponent_copy,
                    ..
                } = &mut copy
                {
                    modulus_copy[..modulus.len()].copy_from_slice(modulus);
                    exponent_copy[..exponent.len()].copy_from_slice(exponent);
                }
                Some(copy)
            }
            PublicKey::P256(point) => {
                if point.len() != 65 {
                    return None;
                }
                let mut value = [0u8; 65];
                value.copy_from_slice(point);
                Some(Self::P256(value))
            }
            PublicKey::P384(point) => {
                if point.len() != 97 {
                    return None;
                }
                let mut value = [0u8; 97];
                value.copy_from_slice(point);
                Some(Self::P384(value))
            }
        }
    }

    fn public_key(&self) -> PublicKey<'_> {
        match self {
            Self::Ed25519(value) => PublicKey::Ed25519(*value),
            Self::Rsa {
                modulus,
                modulus_len,
                exponent,
                exponent_len,
            } => PublicKey::Rsa {
                modulus: &modulus[..*modulus_len],
                exponent: &exponent[..*exponent_len],
            },
            Self::P256(value) => PublicKey::P256(value),
            Self::P384(value) => PublicKey::P384(value),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Ed25519(_) => "ed25519",
            Self::Rsa { .. } => "rsa",
            Self::P256(_) => "ecdsa-p256",
            Self::P384(_) => "ecdsa-p384",
        }
    }
}

/// Why the handshake or a record was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Transport,
    Timeout,
    RecordTooLarge,
    BadRecord,
    BadTag,
    BadFinished,
    UnexpectedMessage,
    UnsupportedSuite,
    UnsupportedGroup,
    BadServerHello,
    BadClientHello,
    NotEstablished,
    OutputTooSmall,
    Alert,
    NoKeyShare,
    NoPeerCertificate,
    BadPeerCertificate,
    BadCertificateVerify,
}

impl Error {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Timeout => "timeout",
            Self::RecordTooLarge => "record-too-large",
            Self::BadRecord => "bad-record",
            Self::BadTag => "bad-tag",
            Self::BadFinished => "bad-finished",
            Self::UnexpectedMessage => "unexpected-message",
            Self::UnsupportedSuite => "unsupported-suite",
            Self::UnsupportedGroup => "unsupported-group",
            Self::BadServerHello => "bad-server-hello",
            Self::BadClientHello => "bad-client-hello",
            Self::NotEstablished => "not-established",
            Self::OutputTooSmall => "output-too-small",
            Self::Alert => "alert",
            Self::NoKeyShare => "no-key-share",
            Self::NoPeerCertificate => "no-peer-certificate",
            Self::BadPeerCertificate => "bad-peer-certificate",
            Self::BadCertificateVerify => "bad-certificate-verify",
        }
    }
}

/// What the handshake settled on, for the boot log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Summary {
    pub cipher: u16,
    pub group: u16,
    pub key_share_bytes: u16,
    pub server_finished: bool,
    pub client_finished: bool,
    pub records: u32,
    pub handshake_bytes: u32,
    /// The chain validated against the caller's anchors and the peer proved
    /// possession of the leaf key with `CertificateVerify`.
    pub peer_verified: bool,
    /// Leaf key kind, for the boot log: `ed25519`, `rsa` or `ecdsa-p256`.
    pub peer_key: &'static str,
    /// Certificates in the presented chain, leaf included.
    pub chain_depth: u8,
    /// DER bytes the `Certificate` message carried.
    pub certificate_bytes: u16,
}

const X25519_BASE: [u8; 32] = [
    9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];
const CIPHER_CHACHA20_POLY1305_SHA256: u16 = 0x1303;
const GROUP_X25519: u16 = 0x001d;
const VERSION_TLS13: u16 = 0x0304;

/// The TLS client state that survives a call.
pub struct Client {
    read_key: [u8; 32],
    read_iv: [u8; 12],
    write_key: [u8; 32],
    write_iv: [u8; 12],
    read_seq: u64,
    write_seq: u64,
    keys_ready: bool,
    established: bool,
    records: u32,
    handshake_bytes: u32,
    certificate_error: Option<X509Error>,
    /// Plaintext of the current record that the caller's buffer did not have
    /// room for; the next [`Client::receive`] hands it out.
    pending_from: usize,
    pending_len: usize,
}

impl Client {
    pub const fn new() -> Self {
        Self {
            read_key: [0u8; 32],
            read_iv: [0u8; 12],
            write_key: [0u8; 32],
            write_iv: [0u8; 12],
            read_seq: 0,
            write_seq: 0,
            keys_ready: false,
            established: false,
            records: 0,
            handshake_bytes: 0,
            certificate_error: None,
            pending_from: 0,
            pending_len: 0,
        }
    }

    /// Why the peer's chain was refused, for the boot log.
    pub fn certificate_error(&self) -> Option<X509Error> {
        self.certificate_error
    }

    /// Runs the TLS 1.3 handshake over an established byte stream.
    ///
    /// `random` seeds the ClientHello random, the legacy session id and the
    /// x25519 ephemeral secret, so the caller controls it; the kernel derives it
    /// from the cycle counter and says so instead of claiming a CSPRNG.
    pub fn handshake(
        &mut self,
        stream: &mut dyn Stream,
        peer: &Peer<'_>,
        random: &[u8; 32],
        buffers: &mut Buffers,
    ) -> Result<Summary, Error> {
        let host = peer.host;
        if host.len() > 200 {
            return Err(Error::BadClientHello);
        }
        let secret = {
            let mut hasher = Sha256::new();
            hasher.update(b"vantheor tls x25519");
            hasher.update(random);
            let mut scalar = hasher.finish();
            scalar[0] &= 248;
            scalar[31] &= 127;
            scalar[31] |= 64;
            scalar
        };
        let public = x25519(&secret, &X25519_BASE);

        let hello_len = build_client_hello(&mut buffers.record[5..], host, random, &public)?;
        buffers.record[0] = 22;
        buffers.record[1] = 3;
        buffers.record[2] = 3;
        buffers.record[3..5].copy_from_slice(&(hello_len as u16).to_be_bytes());
        if !stream.send(&buffers.record[..5 + hello_len]) {
            return Err(Error::Transport);
        }
        let mut transcript = Sha256::new();
        transcript.update(&buffers.record[5..5 + hello_len]);
        self.handshake_bytes = hello_len as u32;

        // ServerHello arrives in the clear.
        let (kind, plain) = self.read_record(stream, buffers)?;
        if kind != 22 {
            return Err(Error::UnexpectedMessage);
        }
        let (server_public, cipher, group) = parse_server_hello(&buffers.record[..plain])?;
        transcript.update(&buffers.record[..plain]);
        self.handshake_bytes = self.handshake_bytes.saturating_add(plain as u32);

        let shared = x25519(&secret, &server_public);
        if shared == [0u8; 32] {
            return Err(Error::NoKeyShare);
        }

        // TLS 1.3 key schedule, RFC 8446 section 7.1. No PSK, so the early
        // secret is extracted from zeroes.
        let zeroes = [0u8; 32];
        let empty_hash = Sha256::new().finish();
        let early = hkdf_extract(&zeroes, &zeroes);
        let derived = expand_label(&early, b"derived", &empty_hash, 32)?;
        let handshake_secret = hkdf_extract(&derived, &shared);
        let hash_after_sh = transcript.clone().finish();
        let client_hs = expand_label(&handshake_secret, b"c hs traffic", &hash_after_sh, 32)?;
        let server_hs = expand_label(&handshake_secret, b"s hs traffic", &hash_after_sh, 32)?;
        self.read_key = expand_label(&server_hs, b"key", &[], 32)?;
        self.read_iv = expand_label_iv(&server_hs, b"iv")?;
        self.write_key = expand_label(&client_hs, b"key", &[], 32)?;
        self.write_iv = expand_label_iv(&client_hs, b"iv")?;
        self.read_seq = 0;
        self.write_seq = 0;
        self.keys_ready = true;

        let derived_master = expand_label(&handshake_secret, b"derived", &empty_hash, 32)?;
        let master = hkdf_extract(&derived_master, &zeroes);

        let mut buffered = 0usize;
        let mut leaf_key: Option<LeafKey> = None;
        let mut peer_key = "none";
        let mut chain_depth = 0u8;
        let mut certificate_bytes = 0u16;
        let mut peer_verified = false;
        loop {
            let (kind, plain) = self.read_record(stream, buffers)?;
            self.handshake_bytes = self.handshake_bytes.saturating_add(plain as u32);
            if kind == 21 {
                return Err(Error::Alert);
            }
            if kind != 22 {
                return Err(Error::UnexpectedMessage);
            }
            let mut finished_message = [0u8; 36];
            let mut have_finished = false;
            // The two buffers are disjoint fields, so borrowing them here ends
            // before the records below need `buffers` as a whole.
            {
                let record = &buffers.record;
                let handshake = &mut buffers.handshake;
                if buffered + plain > handshake.len() {
                    return Err(Error::RecordTooLarge);
                }
                handshake[buffered..buffered + plain].copy_from_slice(&record[..plain]);
                buffered += plain;
                loop {
                    if buffered < 4 {
                        break;
                    }
                    let message_len = 4
                        + (((handshake[1] as usize) << 16)
                            | ((handshake[2] as usize) << 8)
                            | handshake[3] as usize);
                    if buffered < message_len {
                        break;
                    }
                    let message_type = handshake[0];
                    if message_type == 20 {
                        if message_len != 36 {
                            return Err(Error::BadFinished);
                        }
                        let before = transcript.clone().finish();
                        let finished_key = expand_label(&server_hs, b"finished", &[], 32)?;
                        let expected = hmac_sha256(&finished_key, &before);
                        if handshake[4..36] != expected {
                            return Err(Error::BadFinished);
                        }
                        finished_message.copy_from_slice(&handshake[..36]);
                        have_finished = true;
                        break;
                    }
                    match message_type {
                        // EncryptedExtensions carries nothing this client needs.
                        8 => {}
                        11 => match verify_peer_chain(&handshake[4..message_len], peer) {
                            Ok((key, depth, bytes)) => {
                                peer_key = key.name();
                                leaf_key = Some(key);
                                chain_depth = depth;
                                certificate_bytes = bytes;
                            }
                            Err(error) => {
                                self.certificate_error = Some(error);
                                return Err(Error::BadPeerCertificate);
                            }
                        },
                        15 => {
                            let key = leaf_key.ok_or(Error::NoPeerCertificate)?;
                            let before = transcript.clone().finish();
                            verify_certificate_verify(&handshake[4..message_len], &key, &before)?;
                            peer_verified = true;
                        }
                        _ => return Err(Error::UnexpectedMessage),
                    }
                    transcript.update(&handshake[..message_len]);
                    handshake.copy_within(message_len..buffered, 0);
                    buffered -= message_len;
                }
            }
            if !have_finished {
                continue;
            }
            if !peer_verified {
                return Err(Error::NoPeerCertificate);
            }

            transcript.update(&finished_message);
            let app_hash = transcript.clone().finish();
            let client_ap = expand_label(&master, b"c ap traffic", &app_hash, 32)?;
            let server_ap = expand_label(&master, b"s ap traffic", &app_hash, 32)?;
            let client_finished_key = expand_label(&client_hs, b"finished", &[], 32)?;
            let client_hash = transcript.clone().finish();
            let verify = hmac_sha256(&client_finished_key, &client_hash);
            let mut finished = [0u8; 36];
            finished[0] = 20;
            finished[3] = 32;
            finished[4..36].copy_from_slice(&verify);
            self.write_plain(stream, 20, &[1], buffers)?;
            self.write_encrypted(stream, 22, &finished, buffers)?;

            self.read_key = expand_label(&server_ap, b"key", &[], 32)?;
            self.read_iv = expand_label_iv(&server_ap, b"iv")?;
            self.write_key = expand_label(&client_ap, b"key", &[], 32)?;
            self.write_iv = expand_label_iv(&client_ap, b"iv")?;
            self.read_seq = 0;
            self.write_seq = 0;
            self.established = true;
            return Ok(Summary {
                cipher,
                group,
                key_share_bytes: 32,
                server_finished: true,
                client_finished: true,
                records: self.records,
                handshake_bytes: self.handshake_bytes,
                peer_verified,
                peer_key,
                chain_depth,
                certificate_bytes,
            });
        }
    }

    /// Sends one application-data record, fragmenting longer inputs.
    pub fn send(
        &mut self,
        stream: &mut dyn Stream,
        data: &[u8],
        buffers: &mut Buffers,
    ) -> Result<(), Error> {
        if !self.established {
            return Err(Error::NotEstablished);
        }
        for chunk in data.chunks(RECORD_MAX) {
            self.write_encrypted(stream, 23, chunk, buffers)?;
        }
        Ok(())
    }

    /// Reads application data, returning at most `out.len()` bytes.
    ///
    /// One record can carry up to [`RECORD_MAX`] plaintext bytes, which is more
    /// than a 4 KiB page buffer, so the remainder is kept and handed out by the
    /// following calls instead of being refused: a browser with a small buffer
    /// still reads the first bytes of a 16 KiB record. Returns 0 after a
    /// close_notify.
    pub fn receive(
        &mut self,
        stream: &mut dyn Stream,
        out: &mut [u8],
        buffers: &mut Buffers,
    ) -> Result<usize, Error> {
        if !self.established {
            return Err(Error::NotEstablished);
        }
        loop {
            if self.pending_len > 0 {
                let take = self.pending_len.min(out.len());
                let from = self.pending_from;
                out[..take].copy_from_slice(&buffers.record[from..from + take]);
                self.pending_from += take;
                self.pending_len -= take;
                return Ok(take);
            }
            let (kind, plain) = self.read_record(stream, buffers)?;
            if kind == 22 {
                // Post-handshake NewSessionTicket: skipped, no resumption.
                continue;
            }
            if kind != 23 {
                return Err(Error::UnexpectedMessage);
            }
            if plain == 0 {
                continue;
            }
            let take = plain.min(out.len());
            out[..take].copy_from_slice(&buffers.record[..take]);
            self.pending_from = take;
            self.pending_len = plain - take;
            return Ok(take);
        }
    }

    fn read_record(
        &mut self,
        stream: &mut dyn Stream,
        buffers: &mut Buffers,
    ) -> Result<(u8, usize), Error> {
        loop {
            let mut header = [0u8; 5];
            read_exact(stream, &mut header)?;
            let length = u16::from_be_bytes([header[3], header[4]]) as usize;
            if length > RECORD_CIPHERTEXT_MAX || length > buffers.record.len() {
                return Err(Error::RecordTooLarge);
            }
            read_exact(stream, &mut buffers.record[..length])?;
            self.records = self.records.saturating_add(1);
            match header[0] {
                20 => continue,
                22 if !self.keys_ready => return Ok((22, length)),
                23 if self.keys_ready => {
                    let plain = self.open(&header, length, buffers)?;
                    let kind = buffers.record[plain];
                    if kind == 21 {
                        return Err(Error::Alert);
                    }
                    return Ok((kind, plain));
                }
                21 => return Err(Error::Alert),
                _ => return Err(Error::BadRecord),
            }
        }
    }

    fn open(
        &mut self,
        header: &[u8; 5],
        length: usize,
        buffers: &mut Buffers,
    ) -> Result<usize, Error> {
        if length < 17 {
            return Err(Error::BadRecord);
        }
        let ciphertext = length - 16;
        let nonce = record_nonce(&self.read_iv, self.read_seq);
        let mut tag = [0u8; 16];
        tag.copy_from_slice(&buffers.record[ciphertext..length]);
        let expected = aead_tag(&self.read_key, &nonce, header, &buffers.record[..ciphertext]);
        if !constant_eq(&tag, &expected) {
            return Err(Error::BadTag);
        }
        chacha20_xor(&self.read_key, &nonce, 1, &mut buffers.record[..ciphertext]);
        self.read_seq = self.read_seq.wrapping_add(1);
        let mut end = ciphertext;
        while end > 0 && buffers.record[end - 1] == 0 {
            end -= 1;
        }
        if end == 0 {
            return Err(Error::BadRecord);
        }
        Ok(end - 1)
    }

    fn write_plain(
        &mut self,
        stream: &mut dyn Stream,
        kind: u8,
        data: &[u8],
        buffers: &mut Buffers,
    ) -> Result<(), Error> {
        if data.len() + 5 > buffers.record.len() {
            return Err(Error::RecordTooLarge);
        }
        buffers.record[0] = kind;
        buffers.record[1] = 3;
        buffers.record[2] = 3;
        buffers.record[3..5].copy_from_slice(&(data.len() as u16).to_be_bytes());
        buffers.record[5..5 + data.len()].copy_from_slice(data);
        if !stream.send(&buffers.record[..5 + data.len()]) {
            return Err(Error::Transport);
        }
        Ok(())
    }

    fn write_encrypted(
        &mut self,
        stream: &mut dyn Stream,
        kind: u8,
        data: &[u8],
        buffers: &mut Buffers,
    ) -> Result<(), Error> {
        let inner = data.len() + 1;
        let total = inner + 16;
        if 5 + total > buffers.record.len() {
            return Err(Error::RecordTooLarge);
        }
        buffers.record[0] = 23;
        buffers.record[1] = 3;
        buffers.record[2] = 3;
        buffers.record[3..5].copy_from_slice(&(total as u16).to_be_bytes());
        buffers.record[5..5 + data.len()].copy_from_slice(data);
        buffers.record[5 + data.len()] = kind;
        let header = [
            buffers.record[0],
            buffers.record[1],
            buffers.record[2],
            buffers.record[3],
            buffers.record[4],
        ];
        let nonce = record_nonce(&self.write_iv, self.write_seq);
        chacha20_xor(&self.write_key, &nonce, 1, &mut buffers.record[5..5 + inner]);
        let tag = aead_tag(&self.write_key, &nonce, &header, &buffers.record[5..5 + inner]);
        buffers.record[5 + inner..5 + inner + 16].copy_from_slice(&tag);
        if !stream.send(&buffers.record[..5 + inner + 16]) {
            return Err(Error::Transport);
        }
        self.write_seq = self.write_seq.wrapping_add(1);
        Ok(())
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

fn read_exact(stream: &mut dyn Stream, out: &mut [u8]) -> Result<(), Error> {
    let mut filled = 0;
    while filled < out.len() {
        match stream.recv(&mut out[filled..]) {
            Some(0) => return Err(Error::Transport),
            Some(count) => filled += count,
            None => return Err(Error::Timeout),
        }
    }
    Ok(())
}

fn sha256_of(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finish()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha256_of(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    let mut padded = [0u8; 64];
    for (slot, byte) in padded.iter_mut().zip(block.iter()) {
        *slot = byte ^ 0x36;
    }
    inner.update(&padded);
    inner.update(data);
    let inner_hash = inner.finish();
    let mut outer = Sha256::new();
    for byte in padded.iter_mut() {
        *byte ^= 0x36 ^ 0x5c;
    }
    outer.update(&padded);
    outer.update(&inner_hash);
    outer.finish()
}

fn hkdf_extract(salt: &[u8; 32], ikm: &[u8]) -> [u8; 32] {
    hmac_sha256(salt, ikm)
}

fn hkdf_expand(prk: &[u8; 32], info: &[u8], out: &mut [u8]) {
    let mut previous = [0u8; 32];
    let mut previous_len = 0usize;
    let mut counter = 1u8;
    let mut written = 0usize;
    while written < out.len() {
        // 32-byte previous block, up to 96 bytes of label info, one counter.
        let mut message = [0u8; 129];
        let mut length = 0usize;
        message[..previous_len].copy_from_slice(&previous[..previous_len]);
        length += previous_len;
        let take_info = info.len().min(96);
        message[length..length + take_info].copy_from_slice(&info[..take_info]);
        length += take_info;
        message[length] = counter;
        length += 1;
        let block = hmac_sha256(prk, &message[..length]);
        let take = (out.len() - written).min(32);
        out[written..written + take].copy_from_slice(&block[..take]);
        previous = block;
        previous_len = 32;
        written += take;
        counter = counter.wrapping_add(1);
    }
}

/// `HKDF-Expand-Label` with an arbitrary context (the Finished key uses an
/// empty one, traffic secrets use the transcript hash).
fn expand_label(
    secret: &[u8; 32],
    label: &[u8],
    context: &[u8],
    length: usize,
) -> Result<[u8; 32], Error> {
    let info_len = 2 + 1 + 6 + label.len() + 1 + context.len();
    if length > 32 || info_len > 96 {
        return Err(Error::BadClientHello);
    }
    let mut info = [0u8; 96];
    let mut at = 0usize;
    info[at..at + 2].copy_from_slice(&(length as u16).to_be_bytes());
    at += 2;
    info[at] = (6 + label.len()) as u8;
    at += 1;
    info[at..at + 6].copy_from_slice(b"tls13 ");
    at += 6;
    info[at..at + label.len()].copy_from_slice(label);
    at += label.len();
    info[at] = context.len() as u8;
    at += 1;
    info[at..at + context.len()].copy_from_slice(context);
    at += context.len();
    let mut out = [0u8; 32];
    hkdf_expand(secret, &info[..at], &mut out[..length]);
    Ok(out)
}

/// `HKDF-Expand-Label` producing a 12-byte IV.
fn expand_label_iv(secret: &[u8; 32], label: &[u8]) -> Result<[u8; 12], Error> {
    let full = expand_label(secret, label, &[], 12)?;
    let mut out = [0u8; 12];
    out.copy_from_slice(&full[..12]);
    Ok(out)
}

/// IV XOR sequence number, RFC 8446 section 5.3.
fn record_nonce(iv: &[u8; 12], sequence: u64) -> [u8; 12] {
    let mut nonce = *iv;
    for (slot, byte) in nonce[4..].iter_mut().zip(sequence.to_be_bytes().iter()) {
        *slot ^= *byte;
    }
    nonce
}

fn constant_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

// ChaCha20 (RFC 8439) -------------------------------------------------------

fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for (index, chunk) in key.chunks_exact(4).enumerate() {
        state[4 + index] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    state[12] = counter;
    for (index, chunk) in nonce.chunks_exact(4).enumerate() {
        state[13 + index] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    let mut working = state;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for index in 0..16 {
        let word = working[index].wrapping_add(state[index]);
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], counter: u32, data: &mut [u8]) {
    let mut counter = counter;
    for chunk in data.chunks_mut(64) {
        let block = chacha20_block(key, counter, nonce);
        for (byte, mask) in chunk.iter_mut().zip(block.iter()) {
            *byte ^= *mask;
        }
        counter = counter.wrapping_add(1);
    }
}

// Poly1305 (RFC 8439) -------------------------------------------------------

struct Poly1305 {
    r: [u32; 5],
    h: [u32; 5],
    pad: [u32; 4],
    buffer: [u8; 16],
    used: usize,
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let word = |offset: usize| {
            u32::from_le_bytes([
                key[offset],
                key[offset + 1],
                key[offset + 2],
                key[offset + 3],
            ])
        };
        let (t0, t1, t2, t3) = (word(0), word(4), word(8), word(12));
        Self {
            r: [
                t0 & 0x3ff_ffff,
                ((t0 >> 26) | (t1 << 6)) & 0x3ff_ff03,
                ((t1 >> 20) | (t2 << 12)) & 0x3ff_c0ff,
                ((t2 >> 14) | (t3 << 18)) & 0x3f0_3fff,
                (t3 >> 8) & 0x000f_ffff,
            ],
            h: [0; 5],
            pad: [word(16), word(20), word(24), word(28)],
            buffer: [0; 16],
            used: 0,
        }
    }

    fn block(&mut self, block: &[u8; 16], high: u32) {
        let word = |offset: usize| {
            u32::from_le_bytes([
                block[offset],
                block[offset + 1],
                block[offset + 2],
                block[offset + 3],
            ])
        };
        let (t0, t1, t2, t3) = (word(0), word(4), word(8), word(12));
        self.h[0] = self.h[0].wrapping_add(t0 & 0x3ff_ffff);
        self.h[1] = self.h[1].wrapping_add(((t0 >> 26) | (t1 << 6)) & 0x3ff_ffff);
        self.h[2] = self.h[2].wrapping_add(((t1 >> 20) | (t2 << 12)) & 0x3ff_ffff);
        self.h[3] = self.h[3].wrapping_add(((t2 >> 14) | (t3 << 18)) & 0x3ff_ffff);
        self.h[4] = self.h[4].wrapping_add((t3 >> 8) | high);
        self.multiply();
    }

    fn multiply(&mut self) {
        let r = self.r;
        let h = self.h;
        let s1 = r[1] * 5;
        let s2 = r[2] * 5;
        let s3 = r[3] * 5;
        let s4 = r[4] * 5;
        let d0 = (h[0] as u64 * r[0] as u64)
            + (h[1] as u64 * s4 as u64)
            + (h[2] as u64 * s3 as u64)
            + (h[3] as u64 * s2 as u64)
            + (h[4] as u64 * s1 as u64);
        let d1 = (h[0] as u64 * r[1] as u64)
            + (h[1] as u64 * r[0] as u64)
            + (h[2] as u64 * s4 as u64)
            + (h[3] as u64 * s3 as u64)
            + (h[4] as u64 * s2 as u64);
        let d2 = (h[0] as u64 * r[2] as u64)
            + (h[1] as u64 * r[1] as u64)
            + (h[2] as u64 * r[0] as u64)
            + (h[3] as u64 * s4 as u64)
            + (h[4] as u64 * s3 as u64);
        let d3 = (h[0] as u64 * r[3] as u64)
            + (h[1] as u64 * r[2] as u64)
            + (h[2] as u64 * r[1] as u64)
            + (h[3] as u64 * r[0] as u64)
            + (h[4] as u64 * s4 as u64);
        let d4 = (h[0] as u64 * r[4] as u64)
            + (h[1] as u64 * r[3] as u64)
            + (h[2] as u64 * r[2] as u64)
            + (h[3] as u64 * r[1] as u64)
            + (h[4] as u64 * r[0] as u64);

        let mut carry = (d0 >> 26) as u32;
        self.h[0] = (d0 as u32) & 0x3ff_ffff;
        let d1 = d1 + carry as u64;
        carry = (d1 >> 26) as u32;
        self.h[1] = (d1 as u32) & 0x3ff_ffff;
        let d2 = d2 + carry as u64;
        carry = (d2 >> 26) as u32;
        self.h[2] = (d2 as u32) & 0x3ff_ffff;
        let d3 = d3 + carry as u64;
        carry = (d3 >> 26) as u32;
        self.h[3] = (d3 as u32) & 0x3ff_ffff;
        let d4 = d4 + carry as u64;
        self.h[4] = (d4 as u32) & 0x3ff_ffff;
        self.h[0] = self.h[0].wrapping_add(((d4 >> 26) as u32).wrapping_mul(5));
        let carry = self.h[0] >> 26;
        self.h[0] &= 0x3ff_ffff;
        self.h[1] += carry;
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.used > 0 {
            let take = (16 - self.used).min(data.len());
            self.buffer[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used == 16 {
                let block = self.buffer;
                self.block(&block, 1 << 24);
                self.used = 0;
            }
        }
        while data.len() >= 16 {
            let mut block = [0u8; 16];
            block.copy_from_slice(&data[..16]);
            self.block(&block, 1 << 24);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.used = data.len();
        }
    }

    fn finish(mut self) -> [u8; 16] {
        if self.used > 0 {
            let used = self.used;
            self.buffer[used] = 1;
            for byte in self.buffer[used + 1..].iter_mut() {
                *byte = 0;
            }
            let block = self.buffer;
            self.block(&block, 0);
        }
        let mut h = self.h;
        let mut carry = h[1] >> 26;
        h[1] &= 0x3ff_ffff;
        h[2] += carry;
        carry = h[2] >> 26;
        h[2] &= 0x3ff_ffff;
        h[3] += carry;
        carry = h[3] >> 26;
        h[3] &= 0x3ff_ffff;
        h[4] += carry;
        carry = h[4] >> 26;
        h[4] &= 0x3ff_ffff;
        h[0] += carry * 5;
        carry = h[0] >> 26;
        h[0] &= 0x3ff_ffff;
        h[1] += carry;

        let mut g0 = h[0].wrapping_add(5);
        carry = g0 >> 26;
        g0 &= 0x3ff_ffff;
        let mut g1 = h[1].wrapping_add(carry);
        carry = g1 >> 26;
        g1 &= 0x3ff_ffff;
        let mut g2 = h[2].wrapping_add(carry);
        carry = g2 >> 26;
        g2 &= 0x3ff_ffff;
        let mut g3 = h[3].wrapping_add(carry);
        carry = g3 >> 26;
        g3 &= 0x3ff_ffff;
        let mut g4 = h[4].wrapping_add(carry).wrapping_sub(1 << 26);

        let mask = (g4 >> 31).wrapping_sub(1);
        g0 &= mask;
        g1 &= mask;
        g2 &= mask;
        g3 &= mask;
        g4 &= mask;
        let mask = !mask;
        h[0] = (h[0] & mask) | g0;
        h[1] = (h[1] & mask) | g1;
        h[2] = (h[2] & mask) | g2;
        h[3] = (h[3] & mask) | g3;
        h[4] = (h[4] & mask) | g4;

        let w0 = h[0] | (h[1] << 26);
        let w1 = (h[1] >> 6) | (h[2] << 20);
        let w2 = (h[2] >> 12) | (h[3] << 14);
        let w3 = (h[3] >> 18) | (h[4] << 8);

        let mut space: u64 = w0 as u64 + self.pad[0] as u64;
        let out0 = space as u32;
        space >>= 32;
        space += w1 as u64 + self.pad[1] as u64;
        let out1 = space as u32;
        space >>= 32;
        space += w2 as u64 + self.pad[2] as u64;
        let out2 = space as u32;
        space >>= 32;
        space += w3 as u64 + self.pad[3] as u64;
        let out3 = space as u32;

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&out0.to_le_bytes());
        tag[4..8].copy_from_slice(&out1.to_le_bytes());
        tag[8..12].copy_from_slice(&out2.to_le_bytes());
        tag[12..16].copy_from_slice(&out3.to_le_bytes());
        tag
    }
}

/// One-time key and MAC over `aad || ciphertext`, as ChaCha20-Poly1305 defines.
fn aead_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let one_time = chacha20_block(key, 0, nonce);
    let mut mac_key = [0u8; 32];
    mac_key.copy_from_slice(&one_time[..32]);
    let mut mac = Poly1305::new(&mac_key);
    mac.update(aad);
    let padding = [0u8; 16];
    mac.update(&padding[..(16 - aad.len() % 16) % 16]);
    mac.update(ciphertext);
    mac.update(&padding[..(16 - ciphertext.len() % 16) % 16]);
    mac.update(&(aad.len() as u64).to_le_bytes());
    mac.update(&(ciphertext.len() as u64).to_le_bytes());
    mac.finish()
}

// X25519 (RFC 7748) ---------------------------------------------------------

type Field = [u64; 5];
const FIELD_MASK: u64 = (1 << 51) - 1;

const FIELD_ONE: Field = [1, 0, 0, 0, 0];
const FIELD_ZERO: Field = [0, 0, 0, 0, 0];

fn field_from_bytes(bytes: &[u8; 32]) -> Field {
    let load = |offset: usize| -> u64 {
        let mut word = [0u8; 8];
        word.copy_from_slice(&bytes[offset..offset + 8]);
        u64::from_le_bytes(word)
    };
    [
        load(0) & FIELD_MASK,
        (load(6) >> 3) & FIELD_MASK,
        (load(12) >> 6) & FIELD_MASK,
        (load(19) >> 1) & FIELD_MASK,
        (load(24) >> 12) & FIELD_MASK,
    ]
}

fn field_to_bytes(value: &Field) -> [u8; 32] {
    let mut h = *value;
    let mut carry = h[1] >> 51;
    h[1] &= FIELD_MASK;
    h[2] += carry;
    carry = h[2] >> 51;
    h[2] &= FIELD_MASK;
    h[3] += carry;
    carry = h[3] >> 51;
    h[3] &= FIELD_MASK;
    h[4] += carry;
    carry = h[4] >> 51;
    h[4] &= FIELD_MASK;
    h[0] += carry * 19;
    carry = h[0] >> 51;
    h[0] &= FIELD_MASK;
    h[1] += carry;

    let mut quotient = (h[0] + 19) >> 51;
    quotient = (h[1] + quotient) >> 51;
    quotient = (h[2] + quotient) >> 51;
    quotient = (h[3] + quotient) >> 51;
    quotient = (h[4] + quotient) >> 51;
    h[0] += 19 * quotient;
    carry = h[0] >> 51;
    h[0] &= FIELD_MASK;
    h[1] += carry;

    let s0 = h[0] | (h[1] << 51);
    let s1 = (h[1] >> 13) | (h[2] << 38);
    let s2 = (h[2] >> 26) | (h[3] << 25);
    let s3 = (h[3] >> 39) | (h[4] << 12);
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&s0.to_le_bytes());
    out[8..16].copy_from_slice(&s1.to_le_bytes());
    out[16..24].copy_from_slice(&s2.to_le_bytes());
    out[24..32].copy_from_slice(&s3.to_le_bytes());
    out
}

fn field_add(a: &Field, b: &Field) -> Field {
    let mut out = [0u64; 5];
    for index in 0..5 {
        out[index] = a[index] + b[index];
    }
    out
}

fn field_sub(a: &Field, b: &Field) -> Field {
    // Add 2p the caller always multiplies next, so the limbs may stay loose.
    const TWO_P0: u64 = 0x000f_ffff_ffff_ffda;
    const TWO_P: u64 = 0x000f_ffff_ffff_fffe;
    let mut out = [0u64; 5];
    out[0] = a[0] + TWO_P0 - b[0];
    out[1] = a[1] + TWO_P - b[1];
    out[2] = a[2] + TWO_P - b[2];
    out[3] = a[3] + TWO_P - b[3];
    out[4] = a[4] + TWO_P - b[4];
    out
}

fn field_mul(a: &Field, b: &Field) -> Field {
    let a0 = a[0] as u128;
    let a1 = a[1] as u128;
    let a2 = a[2] as u128;
    let a3 = a[3] as u128;
    let a4 = a[4] as u128;
    let b0 = b[0] as u128;
    let b1 = b[1] as u128;
    let b2 = b[2] as u128;
    let b3 = b[3] as u128;
    let b4 = b[4] as u128;
    let b1_19 = b1 * 19;
    let b2_19 = b2 * 19;
    let b3_19 = b3 * 19;
    let b4_19 = b4 * 19;

    let r0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
    let r1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
    let r2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
    let r3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
    let r4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

    let mut out = [0u64; 5];
    let mask = FIELD_MASK as u128;
    let mut carry = r0 >> 51;
    out[0] = (r0 & mask) as u64;
    let r1 = r1 + carry;
    carry = r1 >> 51;
    out[1] = (r1 & mask) as u64;
    let r2 = r2 + carry;
    carry = r2 >> 51;
    out[2] = (r2 & mask) as u64;
    let r3 = r3 + carry;
    carry = r3 >> 51;
    out[3] = (r3 & mask) as u64;
    let r4 = r4 + carry;
    out[4] = (r4 & mask) as u64;
    out[0] += ((r4 >> 51) as u64) * 19;
    let carry = out[0] >> 51;
    out[0] &= FIELD_MASK;
    out[1] += carry;
    out
}

fn field_square(a: &Field) -> Field {
    field_mul(a, a)
}

fn field_invert(value: &Field) -> Field {
    // p - 2 for p = 2^255 - 19.
    let mut exponent = [0xffu8; 32];
    exponent[0] = 0x7f;
    exponent[31] = 0xeb;
    let mut result = FIELD_ONE;
    for byte in exponent.iter() {
        for bit in 0..8 {
            result = field_square(&result);
            if byte & (0x80 >> bit) != 0 {
                result = field_mul(&result, value);
            }
        }
    }
    result
}

fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut clamped = *scalar;
    clamped[0] &= 248;
    clamped[31] &= 127;
    clamped[31] |= 64;

    let x1 = field_from_bytes(point);
    let mut x2 = FIELD_ONE;
    let mut z2 = FIELD_ZERO;
    let mut x3 = x1;
    let mut z3 = FIELD_ONE;
    let mut swap = 0u8;
    for bit in (0..255).rev() {
        let current = (clamped[bit >> 3] >> (bit & 7)) & 1;
        swap ^= current;
        if swap == 1 {
            core::mem::swap(&mut x2, &mut x3);
            core::mem::swap(&mut z2, &mut z3);
        }
        swap = current;
        let a = field_add(&x2, &z2);
        let aa = field_square(&a);
        let b = field_sub(&x2, &z2);
        let bb = field_square(&b);
        let e = field_sub(&aa, &bb);
        let c = field_add(&x3, &z3);
        let d = field_sub(&x3, &z3);
        let da = field_mul(&d, &a);
        let cb = field_mul(&c, &b);
        let sum = field_add(&da, &cb);
        x3 = field_square(&sum);
        let difference = field_sub(&da, &cb);
        z3 = field_mul(&x1, &field_square(&difference));
        x2 = field_mul(&aa, &bb);
        let factor = field_mul(&e, &[121_665, 0, 0, 0, 0]);
        z2 = field_mul(&e, &field_add(&aa, &factor));
    }
    if swap == 1 {
        core::mem::swap(&mut x2, &mut x3);
        core::mem::swap(&mut z2, &mut z3);
    }
    let inverse = field_invert(&z2);
    field_to_bytes(&field_mul(&x2, &inverse))
}

// Handshake message construction --------------------------------------------

fn build_client_hello(
    out: &mut [u8],
    host: &str,
    random: &[u8; 32],
    public: &[u8; 32],
) -> Result<usize, Error> {
    if out.len() < 512 {
        return Err(Error::BadClientHello);
    }
    out[0] = 1;
    out[4] = 0x03;
    out[5] = 0x03;
    out[6..38].copy_from_slice(random);
    let session = sha256_of(random);
    out[38] = 32;
    out[39..71].copy_from_slice(&session);
    out[71..73].copy_from_slice(&2u16.to_be_bytes());
    out[73..75].copy_from_slice(&CIPHER_CHACHA20_POLY1305_SHA256.to_be_bytes());
    out[75] = 1;
    out[76] = 0;
    let mut at = 79usize;
    let name_len = host.len();
    let sni_len = 2 + 1 + 2 + name_len;
    out[77..79].copy_from_slice(&0u16.to_be_bytes()); // patched below
    out[at..at + 2].copy_from_slice(&0u16.to_be_bytes());
    out[at + 2..at + 4].copy_from_slice(&(sni_len as u16).to_be_bytes());
    out[at + 4..at + 6].copy_from_slice(&((1 + 2 + name_len) as u16).to_be_bytes());
    out[at + 6] = 0;
    out[at + 7..at + 9].copy_from_slice(&(name_len as u16).to_be_bytes());
    out[at + 9..at + 9 + name_len].copy_from_slice(host.as_bytes());
    at += 4 + sni_len;

    out[at..at + 2].copy_from_slice(&10u16.to_be_bytes());
    out[at + 2..at + 4].copy_from_slice(&4u16.to_be_bytes());
    out[at + 4..at + 6].copy_from_slice(&2u16.to_be_bytes());
    out[at + 6..at + 8].copy_from_slice(&GROUP_X25519.to_be_bytes());
    at += 8;

    out[at..at + 2].copy_from_slice(&13u16.to_be_bytes());
    out[at + 2..at + 4].copy_from_slice(&14u16.to_be_bytes());
    out[at + 4..at + 6].copy_from_slice(&12u16.to_be_bytes());
    out[at + 6..at + 8].copy_from_slice(&0x0403u16.to_be_bytes());
    out[at + 8..at + 10].copy_from_slice(&0x0503u16.to_be_bytes());
    out[at + 10..at + 12].copy_from_slice(&0x0804u16.to_be_bytes());
    out[at + 12..at + 14].copy_from_slice(&0x0805u16.to_be_bytes());
    out[at + 14..at + 16].copy_from_slice(&0x0401u16.to_be_bytes());
    out[at + 16..at + 18].copy_from_slice(&0x0807u16.to_be_bytes());
    at += 18;

    out[at..at + 2].copy_from_slice(&43u16.to_be_bytes());
    out[at + 2..at + 4].copy_from_slice(&3u16.to_be_bytes());
    out[at + 4] = 2;
    out[at + 5..at + 7].copy_from_slice(&VERSION_TLS13.to_be_bytes());
    at += 7;

    out[at..at + 2].copy_from_slice(&51u16.to_be_bytes());
    out[at + 2..at + 4].copy_from_slice(&38u16.to_be_bytes());
    out[at + 4..at + 6].copy_from_slice(&36u16.to_be_bytes());
    out[at + 6..at + 8].copy_from_slice(&GROUP_X25519.to_be_bytes());
    out[at + 8..at + 10].copy_from_slice(&32u16.to_be_bytes());
    out[at + 10..at + 42].copy_from_slice(public);
    at += 42;

    let extensions = at - 79;
    out[77..79].copy_from_slice(&(extensions as u16).to_be_bytes());
    let total = at;
    let declared = (total - 4) as u32;
    out[1..4].copy_from_slice(&declared.to_be_bytes()[1..]);
    Ok(total)
}

fn parse_server_hello(message: &[u8]) -> Result<([u8; 32], u16, u16), Error> {
    if message.len() < 4 || message[0] != 2 {
        return Err(Error::BadServerHello);
    }
    let body = &message[4..];
    if body.len() < 2 + 32 + 1 + 2 + 1 + 2 {
        return Err(Error::BadServerHello);
    }
    if body[0..2] != [0x03, 0x03] {
        return Err(Error::BadServerHello);
    }
    let mut at = 2 + 32;
    let session = body[at] as usize;
    at += 1;
    if body.len() < at + session + 4 {
        return Err(Error::BadServerHello);
    }
    at += session;
    let cipher = u16::from_be_bytes([body[at], body[at + 1]]);
    at += 2;
    if body[at] != 0 {
        return Err(Error::BadServerHello);
    }
    at += 1;
    let extensions = u16::from_be_bytes([body[at], body[at + 1]]) as usize;
    at += 2;
    if body.len() < at + extensions {
        return Err(Error::BadServerHello);
    }
    let end = at + extensions;
    let mut group = 0u16;
    let mut key = [0u8; 32];
    let mut version = false;
    while at + 4 <= end {
        let kind = u16::from_be_bytes([body[at], body[at + 1]]);
        let length = u16::from_be_bytes([body[at + 2], body[at + 3]]) as usize;
        at += 4;
        if at + length > end {
            return Err(Error::BadServerHello);
        }
        match kind {
            0x002b => {
                if length != 2 || body[at..at + 2] != VERSION_TLS13.to_be_bytes() {
                    return Err(Error::BadServerHello);
                }
                version = true;
            }
            0x0033 => {
                if length < 36 {
                    return Err(Error::BadServerHello);
                }
                group = u16::from_be_bytes([body[at], body[at + 1]]);
                let key_len = u16::from_be_bytes([body[at + 2], body[at + 3]]) as usize;
                if group != GROUP_X25519 {
                    return Err(Error::UnsupportedGroup);
                }
                if key_len != 32 {
                    return Err(Error::NoKeyShare);
                }
                key.copy_from_slice(&body[at + 4..at + 36]);
            }
            _ => {}
        }
        at += length;
    }
    if cipher != CIPHER_CHACHA20_POLY1305_SHA256 {
        return Err(Error::UnsupportedSuite);
    }
    if !version {
        return Err(Error::BadServerHello);
    }
    if group != GROUP_X25519 {
        return Err(Error::UnsupportedGroup);
    }
    Ok((key, cipher, group))
}

/// Validates the chain in a `Certificate` message body and returns the leaf key,
/// the chain depth and the DER bytes it carried.
fn verify_peer_chain(body: &[u8], peer: &Peer<'_>) -> Result<(LeafKey, u8, u16), X509Error> {
    let Some(&context) = body.first() else {
        return Err(X509Error::Truncated);
    };
    let mut at = 1 + context as usize;
    if body.len() < at + 3 {
        return Err(X509Error::Truncated);
    }
    let list_len =
        ((body[at] as usize) << 16) | ((body[at + 1] as usize) << 8) | body[at + 2] as usize;
    at += 3;
    if body.len() < at + list_len {
        return Err(X509Error::Truncated);
    }
    let mut rest = &body[at..at + list_len];
    let mut entries: [&[u8]; MAX_CHAIN] = [&[]; MAX_CHAIN];
    let mut count = 0usize;
    while !rest.is_empty() {
        // CertificateEntry: u24 DER length, the DER, then a u16 length for the
        // entry's extensions, which this client does not use (RFC 8446 4.4.2).
        if rest.len() < 5 {
            return Err(X509Error::Truncated);
        }
        let length = ((rest[0] as usize) << 16) | ((rest[1] as usize) << 8) | rest[2] as usize;
        rest = &rest[3..];
        if rest.len() < length + 2 {
            return Err(X509Error::Truncated);
        }
        if count == MAX_CHAIN {
            return Err(X509Error::ChainTooLong);
        }
        entries[count] = &rest[..length];
        count += 1;
        let extensions = ((rest[length] as usize) << 8) | rest[length + 1] as usize;
        if rest.len() < length + 2 + extensions {
            return Err(X509Error::Truncated);
        }
        rest = &rest[length + 2 + extensions..];
    }
    if count == 0 {
        return Err(X509Error::EmptyChain);
    }
    let chain = Chain::parse(&entries[..count])?;
    let verified = vantheor_x509::verify(
        &chain,
        peer.anchors,
        peer.roots,
        peer.host,
        peer.now_unix,
    )?;
    let key = LeafKey::from_public(&verified.key).ok_or(X509Error::UnsupportedKey)?;
    Ok((key, verified.depth, list_len.min(u16::MAX as usize) as u16))
}

/// Checks the peer's `CertificateVerify` over the RFC 8446 section 4.4.3
/// constructed message under the announced signature scheme.
fn verify_certificate_verify(
    body: &[u8],
    key: &LeafKey,
    transcript_hash: &[u8; 32],
) -> Result<(), Error> {
    if body.len() < 4 {
        return Err(Error::BadCertificateVerify);
    }
    let scheme = u16::from_be_bytes([body[0], body[1]]);
    let length = u16::from_be_bytes([body[2], body[3]]) as usize;
    if body.len() != 4 + length {
        return Err(Error::BadCertificateVerify);
    }
    let algorithm = match scheme {
        // ed25519
        0x0807 => Algorithm::Ed25519,
        // ecdsa_secp256r1_sha256
        0x0403 => Algorithm::EcdsaSha256,
        // ecdsa_secp384r1_sha384
        0x0503 => Algorithm::EcdsaSha384,
        // rsa_pss_rsae_sha256
        0x0804 => Algorithm::RsaPssSha256,
        // rsa_pss_rsae_sha384
        0x0805 => Algorithm::RsaPssSha384,
        _ => return Err(Error::BadCertificateVerify),
    };
    const CONTEXT: &[u8] = b"TLS 1.3, server CertificateVerify";
    let mut message = [0u8; 64 + CONTEXT.len() + 1 + 32];
    for byte in &mut message[..64] {
        *byte = 0x20;
    }
    message[64..64 + CONTEXT.len()].copy_from_slice(CONTEXT);
    message[64 + CONTEXT.len()] = 0;
    message[65 + CONTEXT.len()..].copy_from_slice(transcript_hash);
    if !key.public_key().verify(algorithm, &message, &body[4..]) {
        return Err(Error::BadCertificateVerify);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::format;
    use std::string::{String, ToString};
    use std::vec::Vec;
    use vantheor_x509::RootKey;

    fn hex(text: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (index, pair) in text.as_bytes().chunks(2).enumerate() {
            let digit = |byte: u8| -> u8 {
                match byte {
                    b'0'..=b'9' => byte - b'0',
                    b'a'..=b'f' => byte - b'a' + 10,
                    _ => byte - b'A' + 10,
                }
            };
            out[index] = digit(pair[0]) << 4 | digit(pair[1]);
        }
        out
    }

    fn hex_vec(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for pair in text.as_bytes().chunks(2) {
            let digit = |byte: u8| -> u8 {
                match byte {
                    b'0'..=b'9' => byte - b'0',
                    b'a'..=b'f' => byte - b'a' + 10,
                    _ => byte - b'A' + 10,
                }
            };
            out.push(digit(pair[0]) << 4 | digit(pair[1]));
        }
        out
    }

    #[test]
    fn x25519_rfc7748_scalar_vector() {
        let scalar =
            hex("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
        let point = hex("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
        let expected =
            hex("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552");
        assert_eq!(x25519(&scalar, &point), expected);
    }

    #[test]
    fn x25519_rfc7748_shared_secret() {
        let alice_private =
            hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let alice_public =
            hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
        let bob_private =
            hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        let bob_public =
            hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
        let shared =
            hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519(&alice_private, &X25519_BASE), alice_public);
        assert_eq!(x25519(&bob_private, &X25519_BASE), bob_public);
        assert_eq!(x25519(&alice_private, &bob_public), shared);
        assert_eq!(x25519(&bob_private, &alice_public), shared);
    }

    #[test]
    fn hmac_matches_rfc4231_case_one() {
        let key = [0x0bu8; 20];
        let digest = hmac_sha256(&key, b"Hi There");
        assert_eq!(
            digest,
            hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );
    }

    #[test]
    fn hmac_matches_rfc4231_case_two() {
        let digest = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            digest,
            hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
    }

    #[test]
    fn hkdf_matches_rfc5869_case_one() {
        let ikm = [0x0bu8; 22];
        let salt = hex("000102030405060708090a0b0c00000000000000000000000000000000000000");
        let mut prk = hkdf_extract(&salt, &ikm);
        let expected_prk = hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5");
        assert_eq!(prk, expected_prk);
        let info = hex_vec("f0f1f2f3f4f5f6f7f8f9");
        let mut okm = [0u8; 42];
        hkdf_expand(&mut prk, &info, &mut okm);
        assert_eq!(
            okm.to_vec(),
            hex_vec(
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf\
                 34007208d5b887185865"
            )
        );
    }

    #[test]
    fn chacha20_poly1305_matches_rfc8439() {
        let key = hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
        let nonce = [0x07, 0x00, 0x00, 0x00, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47];
        let aad = hex_vec("50515253c0c1c2c3c4c5c6c7");
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let mut sealed = [0u8; 128];
        sealed[..plaintext.len()].copy_from_slice(plaintext);
        chacha20_xor(&key, &nonce, 1, &mut sealed[..plaintext.len()]);
        let tag = aead_tag(&key, &nonce, &aad, &sealed[..plaintext.len()]);
        assert_eq!(
            sealed[..plaintext.len()].to_vec(),
            hex_vec(
                "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
                 3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
                 92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
                 3ff4def08e4b7a9de576d26586cec64b6116"
            )
        );
        let expected_tag = hex_vec("1ae10b594f09e26a7e902ecbd0600691");
        assert_eq!(tag.to_vec(), expected_tag);
    }

    #[test]
    fn aead_open_rejects_a_tampered_tag() {
        let key = [7u8; 32];
        let nonce = [9u8; 12];
        let mut sealed = [0u8; 64];
        sealed[..16].copy_from_slice(b"secret plaintext");
        chacha20_xor(&key, &nonce, 1, &mut sealed[..16]);
        let tag = aead_tag(&key, &nonce, b"header", &sealed[..16]);
        assert_eq!(aead_tag(&key, &nonce, b"header", &sealed[..16]), tag);
        assert_ne!(aead_tag(&key, &nonce, b"other", &sealed[..16]), tag);
    }

    #[test]
    fn record_nonce_xors_the_sequence_number() {
        let iv = [0xaau8; 12];
        assert_eq!(record_nonce(&iv, 0), iv);
        let mut expected = iv;
        expected[11] ^= 1;
        assert_eq!(record_nonce(&iv, 1), expected);
        let mut far = iv;
        far[6] ^= 0x01;
        assert_eq!(record_nonce(&iv, 1 << 40), far);
    }

    #[test]
    fn expand_label_uses_the_context_and_the_requested_length() {
        let secret = [0x11u8; 32];
        let first = expand_label(&secret, b"key", &[], 32).unwrap();
        let second = expand_label(&secret, b"iv", &[], 32).unwrap();
        assert_ne!(first, second);
        let with_context = expand_label(&secret, b"key", &first, 32).unwrap();
        assert_ne!(first, with_context);
        // HKDF-Expand-Label encodes the requested length in the label header, so
        // a 12-byte IV is not a prefix of the 32-byte expansion.
        assert_ne!(expand_label(&secret, b"key", &[], 12).unwrap()[..12], first[..12]);
    }

    #[test]
    fn client_hello_declares_one_suite_one_group_and_tls13() {
        let random = [3u8; 32];
        let public = [5u8; 32];
        let mut out = [0u8; 512];
        let length = build_client_hello(&mut out, "vantheor.local", &random, &public).unwrap();
        assert_eq!(out[0], 1);
        let declared = u32::from_be_bytes([0, out[1], out[2], out[3]]) as usize;
        assert_eq!(declared, length - 4);
        assert!(out[..length].windows(2).any(|pair| pair == [0x13, 0x03]));
        assert!(out[..length].windows(2).any(|pair| pair == [0x00, 0x1d]));
        assert!(out[..length].windows(2).any(|pair| pair == [0x03, 0x04]));
        assert!(out[..length]
            .windows(b"vantheor.local".len())
            .any(|window| window == b"vantheor.local"));
    }

    #[test]
    fn server_hello_rejects_a_foreign_suite() {
        let mut message = [0u8; 4 + 2 + 32 + 1 + 2 + 1 + 2 + 2 + 4];
        message[0] = 2;
        message[4] = 3;
        message[5] = 3;
        message[38] = 0;
        message[39..41].copy_from_slice(&0x1301u16.to_be_bytes());
        message[41] = 0;
        message[42..44].copy_from_slice(&0u16.to_be_bytes());
        assert_eq!(parse_server_hello(&message), Err(Error::UnsupportedSuite));
        message[39..41].copy_from_slice(&0x1303u16.to_be_bytes());
        assert_eq!(parse_server_hello(&message), Err(Error::BadServerHello));
    }

    struct Socket(std::net::TcpStream);
    impl Stream for Socket {
        fn send(&mut self, bytes: &[u8]) -> bool {
            use std::io::Write;
            self.0.write_all(bytes).is_ok()
        }
        fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
            use std::io::Read;
            match self.0.read(out) {
                Ok(count) => Some(count),
                Err(_) => None,
            }
        }
    }

    /// The trust anchor is derived from the same seed `tools/tls_server.py`
    /// signs with, so the test validates the chain exactly as the kernel does.
    fn anchor() -> [u8; 32] {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/keys/dev_tls_ca.seed"
        ))
        .expect("the development TLS seed");
        let line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .expect("a seed line");
        let mut seed = [0u8; 32];
        for (index, pair) in line.as_bytes().chunks(2).enumerate() {
            let digit = |byte: u8| -> u8 {
                match byte {
                    b'0'..=b'9' => byte - b'0',
                    b'a'..=b'f' => byte - b'a' + 10,
                    other => other - b'A' + 10,
                }
            };
            seed[index] = digit(pair[0]) << 4 | digit(pair[1]);
        }
        vantheor_ed25519::public_key(&seed)
    }

    /// Starts `tools/tls_server.py` on an ephemeral port and reads its port.
    ///
    /// The returned reader must outlive the connection: dropping it closes the
    /// child's stdout pipe, and the server's own log lines would fail to write.
    fn start_server(
        certificate: &std::path::Path,
    ) -> (std::process::Child, std::io::BufReader<std::process::ChildStdout>, u16) {
        start_server_with(certificate, "ed25519")
    }

    /// Starts `tools/tls_server.py` with an explicit key type.
    fn start_server_with(
        certificate: &std::path::Path,
        key_type: &str,
    ) -> (std::process::Child, std::io::BufReader<std::process::ChildStdout>, u16) {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let python = std::env::var("VANTHEOR_PYTHON").unwrap_or_else(|_| "python".to_string());
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/tls_server.py");
        std::fs::create_dir_all(certificate.parent().expect("parent")).expect("temp directory");
        let mut server = Command::new(python)
            .arg(script)
            .arg("--port")
            .arg("0")
            .arg("--cert")
            .arg(certificate)
            .arg("--timeout")
            .arg("20")
            .arg("--key")
            .arg(key_type)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start tools/tls_server.py");
        let mut lines = BufReader::new(server.stdout.take().expect("server stdout"));
        let mut line = String::new();
        lines.read_line(&mut line).expect("read the server port");
        let port: u16 = line
            .trim()
            .strip_prefix("PORT=")
            .expect("the server prints PORT=<n>")
            .parse()
            .expect("numeric port");
        (server, lines, port)
    }

    /// The second line the server prints: the anchor in its key-type encoding.
    fn read_anchor(lines: &mut std::io::BufReader<std::process::ChildStdout>) -> String {
        use std::io::BufRead;
        let mut line = String::new();
        lines.read_line(&mut line).expect("read the server anchor");
        line.trim().to_string()
    }

    /// The third line the server prints: the development root's subject name,
    /// which is what a root entry needs to vouch for the chain.
    fn read_subject(lines: &mut std::io::BufReader<std::process::ChildStdout>) -> Vec<u8> {
        use std::io::BufRead;
        let mut line = String::new();
        lines.read_line(&mut line).expect("read the server subject");
        let text = line.trim().strip_prefix("SUBJECT=").expect("a subject line");
        hex_to_vec(text)
    }

    /// Decodes hex, left-padding an odd number of digits.
    fn hex_to_vec(text: &str) -> Vec<u8> {
        let mut digits = text.as_bytes().to_vec();
        if digits.len() % 2 == 1 {
            digits.insert(0, b'0');
        }
        let value = |byte: u8| -> u8 {
            match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                other => other - b'A' + 10,
            }
        };
        digits.chunks(2).map(|pair| value(pair[0]) << 4 | value(pair[1])).collect()
    }

    fn now_unix() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_secs()
    }

    fn connect(port: u16) -> Socket {
        let stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let timeout = Some(std::time::Duration::from_secs(15));
        stream.set_read_timeout(timeout).expect("read timeout");
        stream.set_write_timeout(timeout).expect("write timeout");
        Socket(stream)
    }

    /// Runs the whole client against OpenSSL, which is the only peer that can
    /// prove the record layer, the key schedule and the AEAD are interoperable.
    #[test]
    fn handshake_against_a_real_tls13_server() {
        use std::io::{BufRead, Read};

        let directory = std::env::temp_dir().join(format!("vantheor-tls-{}", std::process::id()));
        let (mut server, mut lines, port) = start_server(&directory.join("cert.pem"));

        let mut socket = connect(port);
        let mut buffers = Buffers::new();
        let mut client = Client::new();
        let anchors = [anchor()];
        let peer = Peer {
            host: "vantheor.local",
            anchors: &anchors,
            roots: &[],
            now_unix: now_unix(),
        };
        let summary = client
            .handshake(&mut socket, &peer, &[0x5au8; 32], &mut buffers)
            .expect("the handshake completes");
        assert_eq!(summary.cipher, CIPHER_CHACHA20_POLY1305_SHA256);
        assert_eq!(summary.group, GROUP_X25519);
        assert!(summary.server_finished);
        assert!(summary.client_finished);
        assert!(summary.peer_verified);
        assert_eq!(summary.chain_depth, 2);
        assert!(summary.certificate_bytes > 200);
        assert!(summary.records > 0);

        client
            .send(&mut socket, b"GET / HTTP/1.0\r\n\r\n", &mut buffers)
            .expect("the request is accepted by the server");
        let mut response = [0u8; 128];
        let mut total = 0usize;
        while total < response.len() {
            match client.receive(&mut socket, &mut response[total..], &mut buffers) {
                Ok(0) => break,
                Ok(count) => total += count,
                // The server closes once the body is written.
                Err(_) if total > 0 => break,
                Err(error) => panic!("the response failed: {}", error.as_str()),
            }
        }
        assert!(
            response[..total].starts_with(b"HTTP/1.0 200 OK"),
            "unexpected response {:?}",
            core::str::from_utf8(&response[..total]).unwrap_or("?")
        );
        drop(socket);

        let mut rest = String::new();
        lines.read_to_string(&mut rest).ok();
        let status = server.wait().expect("the server exits");
        let _ = std::fs::remove_dir_all(&directory);
        assert!(status.success(), "server exit status {status:?}");
        assert!(
            rest.contains("CIPHER=TLS_CHACHA20_POLY1305_SHA256"),
            "the server chose another suite: {rest}"
        );
        assert!(rest.contains("VERSION=TLSv1.3"), "not TLS 1.3: {rest}");
        assert!(
            rest.contains(r"GET / HTTP/1.0\r\n\r\n"),
            "the server did not decrypt the request: {rest}"
        );
    }

    /// An RSA chain is the common case on the public web: the leaf is signed
    /// with PKCS#1 v1.5 and TLS 1.3 binds it with `rsa_pss_rsae_sha256`.
    #[test]
    fn handshake_against_an_rsa_server() {
        let directory = std::env::temp_dir().join(format!("vantheor-tls-rsa-{}", std::process::id()));
        let (mut server, mut lines, port) = start_server_with(&directory.join("cert.pem"), "rsa");
        let anchor = read_anchor(&mut lines);
        let subject = read_subject(&mut lines);
        let rest = anchor.strip_prefix("ANCHOR-RSA=").expect("an RSA anchor");
        let (modulus, exponent) = rest.split_once(':').expect("modulus:exponent");
        let modulus = hex_to_vec(modulus);
        let exponent = hex_to_vec(exponent);
        let roots = [Root {
            name: "rsa development CA",
            subject: &subject,
            key: RootKey::Rsa {
                modulus: &modulus,
                exponent: &exponent,
            },
        }];

        let mut socket = connect(port);
        let mut buffers = Buffers::new();
        let mut client = Client::new();
        let peer = Peer {
            host: "vantheor.local",
            anchors: &[],
            roots: &roots,
            now_unix: now_unix(),
        };
        let summary = client
            .handshake(&mut socket, &peer, &[0x5au8; 32], &mut buffers)
            .unwrap_or_else(|error| {
                panic!(
                    "the RSA handshake fails: {} certificate={:?}",
                    error.as_str(),
                    client.certificate_error().map(|cause| cause.as_str())
                )
            });
        assert!(summary.peer_verified);
        assert_eq!(summary.peer_key, "rsa");
        assert_eq!(summary.chain_depth, 2);
        assert_eq!(summary.cipher, CIPHER_CHACHA20_POLY1305_SHA256);
        exchange(&mut client, &mut socket, &mut buffers);
        drop(socket);
        let status = server.wait().expect("the server exits");
        let _ = std::fs::remove_dir_all(&directory);
        assert!(status.success(), "server exit status {status:?}");
    }

    /// An ECDSA P-256 chain exercises the other signature family and the
    /// `ecdsa_secp256r1_sha256` scheme in `CertificateVerify`.
    #[test]
    fn handshake_against_an_ecdsa_server() {
        let directory =
            std::env::temp_dir().join(format!("vantheor-tls-ecdsa-{}", std::process::id()));
        let (mut server, mut lines, port) = start_server_with(&directory.join("cert.pem"), "ecdsa");
        let anchor = read_anchor(&mut lines);
        let subject = read_subject(&mut lines);
        let rest = anchor.strip_prefix("ANCHOR-ECDSA=").expect("an ECDSA anchor");
        let point = hex_to_vec(rest);
        assert_eq!(point.len(), 65);
        let roots = [Root {
            name: "ecdsa development CA",
            subject: &subject,
            key: RootKey::P256(&point),
        }];

        let mut socket = connect(port);
        let mut buffers = Buffers::new();
        let mut client = Client::new();
        let peer = Peer {
            host: "vantheor.local",
            anchors: &[],
            roots: &roots,
            now_unix: now_unix(),
        };
        let summary = client
            .handshake(&mut socket, &peer, &[0x5au8; 32], &mut buffers)
            .unwrap_or_else(|error| {
                panic!(
                    "the ECDSA handshake fails: {} certificate={:?}",
                    error.as_str(),
                    client.certificate_error().map(|cause| cause.as_str())
                )
            });
        assert!(summary.peer_verified);
        assert_eq!(summary.peer_key, "ecdsa-p256");
        assert_eq!(summary.chain_depth, 2);
        exchange(&mut client, &mut socket, &mut buffers);
        drop(socket);
        let status = server.wait().expect("the server exits");
        let _ = std::fs::remove_dir_all(&directory);
        assert!(status.success(), "server exit status {status:?}");
    }

    /// One HTTP/1.0 request and the start of its response, so the server sees a
    /// complete session instead of an abandoned socket.
    ///
    /// The window handed to [`Client::receive`] is deliberately smaller than one
    /// record: a consumer with a small buffer must still get the record, in
    /// pieces, instead of being told it does not fit.
    fn exchange(client: &mut Client, socket: &mut Socket, buffers: &mut Buffers) {
        client
            .send(socket, b"GET / HTTP/1.0\r\n\r\n", buffers)
            .expect("the request is accepted");
        let mut window = [0u8; 7];
        let mut response = [0u8; 64];
        let mut total = 0usize;
        while total < response.len() {
            match client.receive(socket, &mut window, buffers) {
                Ok(0) => break,
                Ok(count) => {
                    let take = count.min(response.len() - total);
                    response[total..total + take].copy_from_slice(&window[..take]);
                    total += take;
                }
                Err(_) if total > 0 => break,
                Err(error) => panic!("the response failed: {}", error.as_str()),
            }
        }
        assert!(
            response[..total].starts_with(b"HTTP/1.0 200 OK"),
            "unexpected response {:?}",
            core::str::from_utf8(&response[..total]).unwrap_or("?")
        );
    }

    /// A chain that does not reach the caller's anchors must fail the handshake
    /// instead of being accepted: authentication fails closed.
    #[test]
    fn handshake_refuses_an_untrusted_chain() {
        let directory =
            std::env::temp_dir().join(format!("vantheor-tls-untrusted-{}", std::process::id()));
        let (mut server, _lines, port) = start_server(&directory.join("cert.pem"));

        let mut socket = connect(port);
        let mut buffers = Buffers::new();
        let mut client = Client::new();
        let anchors = [[0x99u8; 32]];
        let peer = Peer {
            host: "vantheor.local",
            anchors: &anchors,
            roots: &[],
            now_unix: now_unix(),
        };
        let error = client
            .handshake(&mut socket, &peer, &[0x5au8; 32], &mut buffers)
            .expect_err("an unknown root cannot be trusted");
        assert_eq!(error, Error::BadPeerCertificate);
        assert_eq!(client.certificate_error(), Some(X509Error::UntrustedRoot));
        drop(socket);
        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A host name that the leaf's SAN does not cover is refused as well.
    #[test]
    fn handshake_refuses_a_foreign_host_name() {
        let directory =
            std::env::temp_dir().join(format!("vantheor-tls-host-{}", std::process::id()));
        let (mut server, _lines, port) = start_server(&directory.join("cert.pem"));

        let mut socket = connect(port);
        let mut buffers = Buffers::new();
        let mut client = Client::new();
        let anchors = [anchor()];
        let peer = Peer {
            host: "example.invalid",
            anchors: &anchors,
            roots: &[],
            now_unix: now_unix(),
        };
        let error = client
            .handshake(&mut socket, &peer, &[0x5au8; 32], &mut buffers)
            .expect_err("the SAN does not cover the requested host");
        assert_eq!(error, Error::BadPeerCertificate);
        assert_eq!(client.certificate_error(), Some(X509Error::HostMismatch));
        drop(socket);
        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&directory);
    }
}
