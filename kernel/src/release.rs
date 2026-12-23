//! Boot-time release integrity verification anchored in a post-quantum chain.
//!
//! The build script signs a manifest that lists the SHA-256 of every embedded
//! payload and of every installed volume file. The signing key is certified:
//! a pinned LMS root key (RFC 8554) issues a certificate that binds the release
//! signer's Ed25519 key and its own LMS key, and the manifest carries both
//! halves of a hybrid signature. Before any compatibility program runs the
//! kernel walks that chain, then recomputes every digest from the bytes it
//! actually holds and refuses to continue on any mismatch.
//!
//! Order matters: certificate signatures are checked first, then the hybrid
//! manifest signature, then the digests. Nothing is accepted from a key that
//! no certificate in the chain vouches for.

use core::fmt::Write;

use vantheor_ed25519::verify as verify_ed25519;
use vantheor_integrity::{Digest, decode_hex, encode_hex, hex_eq, sha256};
use vantheor_pqsign::{certificate, verify as verify_lms};
use vantheor_serial::SerialPort;

use crate::sync::SERIAL_LOCK;

/// Signed manifest (`name=hex\n` per artifact) produced at build time.
const MANIFEST: &[u8] = include_bytes!(env!("VANTHEOR_RELEASE_MANIFEST"));
/// Ed25519 signature over `MANIFEST` bytes.
const SIGNATURE: [u8; 64] = *include_bytes!(env!("VANTHEOR_RELEASE_SIGNATURE"));
/// LMS signature over the same bytes, by the key in the signer certificate.
const PQ_SIGNATURE: [u8; vantheor_pqsign::SIGNATURE_BYTES] =
    *include_bytes!(env!("VANTHEOR_RELEASE_PQ_SIGNATURE"));
/// Trust anchor: the LMS root public key the kernel is built against.
const ROOT_PUBLIC: [u8; vantheor_pqsign::PUBLIC_KEY_BYTES] =
    *include_bytes!(env!("VANTHEOR_RELEASE_ROOT_PUBKEY"));
/// Self-signed root certificate; it must verify under `ROOT_PUBLIC`.
const ROOT_CERTIFICATE: &[u8] = include_bytes!(env!("VANTHEOR_RELEASE_ROOT_CERT"));
/// Signer certificate issued by the root; it carries the release keys.
const SIGNER_CERTIFICATE: &[u8] = include_bytes!(env!("VANTHEOR_RELEASE_SIGNER_CERT"));
/// Where the build took its key material from: `production` or `development`.
const KEY_SOURCE: &str = env!("VANTHEOR_KEY_SOURCE");
/// Root-signed list of revoked signer key ids (`keyid=<hex>` per line).
const REVOCATIONS: &[u8] = include_bytes!(env!("VANTHEOR_REVOCATIONS"));
const REVOCATIONS_PQ: [u8; vantheor_pqsign::SIGNATURE_BYTES] =
    *include_bytes!(env!("VANTHEOR_REVOCATIONS_PQ"));
/// Self-test list naming this build's signer, so the matcher is exercised.
const REVOCATIONS_TEST: &[u8] = include_bytes!(env!("VANTHEOR_REVOCATIONS_TEST"));
const REVOCATIONS_TEST_PQ: [u8; vantheor_pqsign::SIGNATURE_BYTES] =
    *include_bytes!(env!("VANTHEOR_REVOCATIONS_TEST_PQ"));

/// Writes the first eight bytes of `bytes` as lowercase hex.
fn write_prefix(serial: &mut SerialPort, bytes: &[u8]) -> Result<(), &'static str> {
    for byte in &bytes[..8] {
        write!(serial, "{byte:02x}").map_err(|_| "release: serial write failed")?;
    }
    Ok(())
}

/// Finds the recorded digest for `name` in the signed manifest.
fn expected_digest<'a>(manifest: &'a [u8], name: &str) -> Option<&'a [u8]> {
    for line in manifest.split(|&byte| byte == b'\n') {
        if let Some(equals) = line.iter().position(|&byte| byte == b'=') {
            if &line[..equals] == name.as_bytes() {
                return Some(&line[equals + 1..]);
            }
        }
    }
    None
}

/// Expected SHA-256 of the installed payload at `path`, from the signed manifest.
///
/// The volume is mutable, so the file the kernel reads back at mount time is
/// only trusted when its digest still matches the value a post-quantum
/// signature covers.
pub fn volume_digest(path: &str) -> Option<Digest> {
    const PREFIX: &[u8] = b"volume:";
    for line in MANIFEST.split(|&byte| byte == b'\n') {
        if !line.starts_with(PREFIX) {
            continue;
        }
        let rest = &line[PREFIX.len()..];
        let Some(equals) = rest.iter().position(|&byte| byte == b'=') else {
            continue;
        };
        if &rest[..equals] == path.as_bytes() {
            return decode_hex(&rest[equals + 1..]);
        }
    }
    None
}

/// How many installed payload digests the manifest carries.
pub fn volume_digest_count() -> usize {
    MANIFEST
        .split(|&byte| byte == b'\n')
        .filter(|line| line.starts_with(b"volume:"))
        .count()
}

/// True when the signed manifest carries a `driver:<name>=<version>` entry.
///
/// The allow list lives inside the hybrid-signed manifest, so a driver the
/// build did not name cannot be activated even when its code is linked in.
pub fn driver_signed(name: &str, version: u16) -> bool {
    const PREFIX: &[u8] = b"driver:";
    for line in MANIFEST.split(|&byte| byte == b'\n') {
        let Some(rest) = line.strip_prefix(PREFIX) else {
            continue;
        };
        let Some(equals) = rest.iter().position(|&byte| byte == b'=') else {
            continue;
        };
        if &rest[..equals] != name.as_bytes() {
            continue;
        }
        let Ok(text) = core::str::from_utf8(&rest[equals + 1..]) else {
            continue;
        };
        if text.parse::<u16>() == Ok(version) {
            return true;
        }
    }
    false
}

/// Re-verifies the certificate chain and both signature halves over the
/// embedded manifest, without printing.
///
/// The driver registry calls this before honouring the allow list, so a build
/// with a broken signature cannot hand devices to drivers even though the full
/// release verification runs later in the boot.
pub fn manifest_hybrid_ok() -> bool {
    let Ok(signer) = certified() else {
        return false;
    };
    verify_ed25519(&signer.key, MANIFEST, &SIGNATURE)
        && verify_lms(&signer.public_key, MANIFEST, &PQ_SIGNATURE)
}

/// Walks `pinned root -> root certificate -> signer certificate`.
///
/// Other boot phases (the install stamp) re-run this instead of caching a key,
/// so a caller can never observe a key that the chain has not just endorsed.
fn certified() -> Result<certificate::Subject, &'static str> {
    let root = vantheor_pqsign::PublicKey::decode(&ROOT_PUBLIC)
        .ok_or("release: pinned root public key is malformed")?;
    let root_subject =
        certificate::verify(ROOT_CERTIFICATE, &root).map_err(|_| "release: root certificate invalid")?;
    if root_subject.public_key != root || root_subject.issuer != root.key_id() {
        return Err("release: root certificate is not self-signed by the pinned key");
    }
    let signer =
        certificate::verify(SIGNER_CERTIFICATE, &root).map_err(|_| "release: signer certificate invalid")?;
    if signer.public_key == root {
        return Err("release: signer certificate reuses the root key");
    }
    Ok(signer)
}

/// True when both halves of a hybrid signature by the certified signer verify.
///
/// `signature` is the 64-byte Ed25519 half, `pq_signature` the LMS half.
pub fn verify_hybrid(message: &[u8], signature: &[u8], pq_signature: &[u8]) -> bool {
    if signature.len() != 64 || pq_signature.len() != vantheor_pqsign::SIGNATURE_BYTES {
        return false;
    }
    let Ok(signer) = certified() else {
        return false;
    };
    let mut ed25519 = [0u8; 64];
    ed25519.copy_from_slice(signature);
    verify_ed25519(&signer.key, message, &ed25519)
        && verify_lms(&signer.public_key, message, pq_signature)
}

/// Checks a root-signed revocation list against one key id.
///
/// Returns `None` when the list itself does not verify, so a corrupt or forged
/// list fails the boot instead of silently revoking nothing.
fn revocation_state(
    root: &vantheor_pqsign::PublicKey,
    list: &[u8],
    signature: &[u8],
    key: &[u8],
) -> Option<(usize, bool)> {
    if !verify_lms(root, list, signature) {
        return None;
    }
    let text = core::str::from_utf8(list).ok()?;
    let mut entries = 0usize;
    let mut listed = false;
    for line in text.lines() {
        let Some(hex) = line.strip_prefix("keyid=") else {
            continue;
        };
        entries += 1;
        if hex.len() != key.len() * 2 {
            continue;
        }
        let mut matches = true;
        for (index, byte) in key.iter().enumerate() {
            let pair = &hex[index * 2..index * 2 + 2];
            let Ok(value) = u8::from_str_radix(pair, 16) else {
                matches = false;
                break;
            };
            if value != *byte {
                matches = false;
                break;
            }
        }
        listed |= matches;
    }
    Some((entries, listed))
}

/// Verifies the certificate chain, the hybrid manifest signature, and every
/// embedded ELF64, PE32+ and package digest.
pub fn verify(serial: &mut SerialPort) -> Result<(), &'static str> {
    let root = vantheor_pqsign::PublicKey::decode(&ROOT_PUBLIC)
        .ok_or("release: pinned root public key is malformed")?;

    // 1. The pinned root must have signed its own certificate.
    let root_subject = certificate::verify(ROOT_CERTIFICATE, &root)
        .map_err(|_| "release: root certificate invalid")?;
    if root_subject.public_key != root || root_subject.issuer != root.key_id() {
        return Err("release: root certificate is not self-signed by the pinned key");
    }
    write!(
        serial,
        "VANTHEOR release: certificate root serial={} name={} pq=lms-sha256-m32-h5 verify=ok root=",
        root_subject.serial,
        root_subject.name()
    )
    .map_err(|_| "release: serial write failed")?;
    write_prefix(serial, &root.key_id())?;
    writeln!(serial).map_err(|_| "release: serial write failed")?;

    // 2. The same root must have issued the release signer certificate.
    let signer = certificate::verify(SIGNER_CERTIFICATE, &root)
        .map_err(|_| "release: signer certificate invalid")?;
    write!(
        serial,
        "VANTHEOR release: certificate leaf serial={} name={} issuer=",
        signer.serial,
        signer.name()
    )
    .map_err(|_| "release: serial write failed")?;
    write_prefix(serial, &signer.issuer)?;
    write!(serial, " ed25519=").map_err(|_| "release: serial write failed")?;
    write_prefix(serial, &signer.key)?;
    write!(serial, " pq=").map_err(|_| "release: serial write failed")?;
    write_prefix(serial, &signer.public_key.key_id())?;
    writeln!(serial, " verify=ok").map_err(|_| "release: serial write failed")?;

    // 3. The root-signed revocation list must verify, must not name the signer,
    //    and the self-test list naming this signer must be detected as a
    //    revocation. That exercises signature verification, parsing and the
    //    match itself without ever shipping a list that rejects the build.
    let signer_id = signer.public_key.key_id();
    let Some((revoked_entries, signer_revoked)) =
        revocation_state(&root, REVOCATIONS, &REVOCATIONS_PQ, &signer_id)
    else {
        return Err("release: revocation list signature invalid");
    };
    if signer_revoked {
        return Err("release: release signer key is revoked");
    }
    let Some((_, self_test_revoked)) =
        revocation_state(&root, REVOCATIONS_TEST, &REVOCATIONS_TEST_PQ, &signer_id)
    else {
        return Err("release: revocation self-test list signature invalid");
    };
    if !self_test_revoked {
        return Err("release: revocation self-test did not reject a revoked key");
    }
    writeln!(
        serial,
        "VANTHEOR release: revocation entries={revoked_entries} verify=ok self_test=rejected"
    )
    .map_err(|_| "release: serial write failed")?;

    // 4. Both halves of the hybrid signature over the manifest must verify, and
    //    the LMS half must come from the certified key, not from the root.
    if signer.public_key == root {
        return Err("release: signer certificate reuses the root key");
    }
    if !verify_ed25519(&signer.key, MANIFEST, &SIGNATURE) {
        return Err("release: manifest ed25519 signature invalid");
    }
    if !verify_lms(&signer.public_key, MANIFEST, &PQ_SIGNATURE) {
        return Err("release: manifest post-quantum signature invalid");
    }
    write!(
        serial,
        "VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer="
    )
    .map_err(|_| "release: serial write failed")?;
    write_prefix(serial, &signer.key)?;
    write!(serial, " root=").map_err(|_| "release: serial write failed")?;
    write_prefix(serial, &signer.issuer)?;
    writeln!(
        serial,
        " manifest={} bytes volume_digests={} keys={KEY_SOURCE}",
        MANIFEST.len(),
        volume_digest_count()
    )
    .map_err(|_| "release: serial write failed")?;

    // Bind the attestation ledger schema into the same signature so a build
    // that signs records with a different layout cannot silently boot.
    let expected = expected_digest(MANIFEST, "ledger")
        .ok_or("release: manifest lacks a ledger schema entry")?;
    let schema_digest = sha256(crate::audit::SCHEMA.as_bytes());
    if !hex_eq(&schema_digest, expected) {
        return Err("release: ledger schema digest mismatch");
    }
    let encoded = encode_hex(&schema_digest);
    let text = core::str::from_utf8(&encoded).unwrap_or("?");
    writeln!(
        serial,
        "VANTHEOR release: ledger schema={} sha256={text}",
        crate::audit::SCHEMA
    )
    .map_err(|_| "release: serial write failed")?;

    verify_artifact(
        serial,
        "linux",
        crate::linux::image(),
        "release: linux image digest mismatch",
    )?;
    // The dynamic pair is embedded too, so the same signature covers the modules
    // the loader relocates.
    let (dynamic_main, dynamic_library) = crate::linux::dynamic_images();
    verify_artifact(
        serial,
        "dyn",
        dynamic_main,
        "release: dynamic executable digest mismatch",
    )?;
    verify_artifact(
        serial,
        "dynlib",
        dynamic_library,
        "release: shared object digest mismatch",
    )?;
    verify_artifact(
        serial,
        "windows",
        crate::windows::image(),
        "release: windows image digest mismatch",
    )?;
    verify_artifact(
        serial,
        "package",
        crate::apps::package_payload(),
        "release: package digest mismatch",
    )
}

fn verify_artifact(
    serial: &mut SerialPort,
    name: &str,
    bytes: &[u8],
    error: &'static str,
) -> Result<(), &'static str> {
    let expected =
        expected_digest(MANIFEST, name).ok_or("release: manifest lacks an artifact entry")?;
    let digest = sha256(bytes);
    if !hex_eq(&digest, expected) {
        return Err(error);
    }
    let encoded = encode_hex(&digest);
    let text = core::str::from_utf8(&encoded).unwrap_or("?");
    writeln!(
        serial,
        "VANTHEOR release: verify {name} sha256={text} bytes={}",
        bytes.len()
    )
    .map_err(|_| "release: serial write failed")
}

/// SHA-256 of the hybrid-signed manifest, the first measured boot component.
pub fn manifest_digest() -> Digest {
    sha256(MANIFEST)
}

/// Digests of the measured boot components, in PCR order.
///
/// PCR 0..=5 cover the signed manifest and the five embedded payloads, so a
/// seal bound to those PCRs only unseals for the exact release image that
/// passed [`verify`] above.
pub fn measure_components() -> [(&'static str, Digest); 6] {
    let (dynamic_main, dynamic_library) = crate::linux::dynamic_images();
    [
        ("manifest", sha256(MANIFEST)),
        ("linux", sha256(crate::linux::image())),
        ("dyn", sha256(dynamic_main)),
        ("dynlib", sha256(dynamic_library)),
        ("windows", sha256(crate::windows::image())),
        ("package", sha256(crate::apps::package_payload())),
    ]
}

/// Ed25519 half of the certified release signer key, once the chain verifies.
pub fn signer_ed25519() -> Option<[u8; 32]> {
    certified().ok().map(|signer| signer.key)
}

/// Verifies a detached Ed25519 signature made by the certified release signer.
///
/// Network updates anchor here instead of trusting a key carried by the
/// download: the release certificate chain already vouched for this key.
pub fn verify_signer_ed25519(message: &[u8], signature: &[u8]) -> bool {
    if signature.len() != 64 {
        return false;
    }
    let Ok(signer) = certified() else {
        return false;
    };
    let mut fixed = [0u8; 64];
    fixed.copy_from_slice(signature);
    verify_ed25519(&signer.key, message, &fixed)
}

/// Records the digest that the installer verified after writing the package.
pub fn record_install(digest: &Digest, bytes: usize) {
    let _guard = SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let encoded = encode_hex(digest);
    let text = core::str::from_utf8(&encoded).unwrap_or("?");
    let _ = writeln!(
        serial,
        "VANTHEOR release: install package sha256={text} verified bytes={bytes}"
    );
}
