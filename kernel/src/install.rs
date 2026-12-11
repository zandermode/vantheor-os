//! Installs the shipped payload into the data volume and records a verifiable
//! installation stamp.
//!
//! The boot path already seeds missing payload, but that is implicit: nothing
//! reports whether a disk is a complete installation. This module is the
//! explicit installer. It writes every shipped file through the signed write
//! path, reads each one back, verifies the Ed25519 signature of the bytes that
//! came off the disk, hashes the verified set into one manifest digest, and
//! stores that digest in `/boot/installed`. Later boots recompute the digest
//! from the installed files and compare it with the stamp, so an installed disk
//! can be checked without trusting the boot that installed it.

use core::fmt::Write;

use vantheor_integrity::{Digest, Sha256, encode_hex, sha256};
use vantheor_serial::SerialPort;

use crate::{audit, fs, persist, sync::IrqLock, sync::SERIAL_LOCK};

/// Boot record that ties a disk to the payload set installed on it.
const STAMP_PATH: &[u8] = b"/boot/installed";
/// Hybrid signature over the stamp, written next to it.
const STAMP_SIGNATURE_PATH: &[u8] = b"/boot/installed.sig";
const STAMP_PREFIX: &[u8] = b"vantheor-install-1 files=";
const STAMP_DIGEST_TAG: &[u8] = b" sha256=";
const STAMP_BYTES: usize = 160;
/// `Ed25519 || LMS` signature over the exact stamp text signed at build time.
const STAMP_SIGNATURE: &[u8] = include_bytes!(env!("VANTHEOR_INSTALL_SIGNATURE"));
const STAMP_ED25519_BYTES: usize = 64;
/// The record the build signed; the installer must reproduce it byte for byte.
const SIGNED_STAMP: &[u8] = include_bytes!(env!("VANTHEOR_INSTALL_STAMP"));

static STAMP: IrqLock<[u8; STAMP_BYTES]> = IrqLock::new([0; STAMP_BYTES]);
static STAMP_SIGNATURE_BUFFER: IrqLock<[u8; 64 + vantheor_pqsign::SIGNATURE_BYTES]> =
    IrqLock::new([0; 64 + vantheor_pqsign::SIGNATURE_BYTES]);
static PAYLOAD: IrqLock<[u8; vantheor_fs::MAX_FILE_BYTES]> =
    IrqLock::new([0; vantheor_fs::MAX_FILE_BYTES]);

/// Outcome of one installation run.
pub struct Report {
    /// Shipped files the installation covers.
    pub files: usize,
    /// Files this run had to write, zero when the disk was already complete.
    pub installed: usize,
    /// Files whose on-disk signature and contents matched the shipped bytes.
    pub verified: usize,
    pub bytes: usize,
    digest_hex: [u8; 64],
}

impl Report {
    /// Manifest digest as lowercase hex, over the verified payload set.
    pub fn digest_text(&self) -> &str {
        core::str::from_utf8(&self.digest_hex).unwrap_or("?")
    }
}

fn push_number(buffer: &mut [u8], length: &mut usize, value: usize) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    let mut rest = value;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        count += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    while count > 0 {
        count -= 1;
        if *length < buffer.len() {
            buffer[*length] = digits[count];
            *length += 1;
        }
    }
}

fn push_bytes(buffer: &mut [u8], length: &mut usize, bytes: &[u8]) {
    for byte in bytes {
        if *length < buffer.len() {
            buffer[*length] = *byte;
            *length += 1;
        }
    }
}

/// Reads every shipped payload back from the volume, checking its signature and
/// hashing it into one digest. Returns the digest, verified count and byte total.
fn verify_installed() -> Result<(Digest, usize, usize), &'static str> {
    let mut hasher = Sha256::new();
    let mut verified = 0usize;
    let mut bytes = 0usize;
    for (path, source) in fs::payload_files() {
        let size = {
            let mut buffer = PAYLOAD.lock();
            let size = persist::volume_read_verified(path.as_bytes(), &mut buffer[..])?;
            if size != source.len() || &buffer[..size] != source {
                return Err("install: readback mismatch");
            }
            hasher.update(path.as_bytes());
            hasher.update(&[0]);
            hasher.update(&sha256(&buffer[..size]));
            size
        };
        verified += 1;
        bytes += size;
    }
    Ok((hasher.finish(), verified, bytes))
}

/// Reads the digest recorded at `/boot/installed`, if the disk carries one.
fn stored_digest() -> Option<Digest> {
    let mut buffer = STAMP.lock();
    let size = persist::volume_read(STAMP_PATH, &mut buffer[..]).ok()?;
    let text = &buffer[..size];
    let start = text
        .windows(STAMP_DIGEST_TAG.len())
        .position(|window| window == STAMP_DIGEST_TAG)?
        + STAMP_DIGEST_TAG.len();
    let digest = text.get(start..start + 64)?;
    vantheor_integrity::decode_hex(digest)
}

fn write_stamp(digest: &Digest, files: usize, bytes: usize) -> Result<usize, &'static str> {
    let mut buffer = STAMP.lock();
    let mut length = 0usize;
    push_bytes(&mut buffer[..], &mut length, STAMP_PREFIX);
    push_number(&mut buffer[..], &mut length, files);
    push_bytes(&mut buffer[..], &mut length, b" bytes=");
    push_number(&mut buffer[..], &mut length, bytes);
    push_bytes(&mut buffer[..], &mut length, STAMP_DIGEST_TAG);
    push_bytes(&mut buffer[..], &mut length, &encode_hex(digest));
    push_bytes(&mut buffer[..], &mut length, b"\n");
    // The signature covers the exact build-signed record, so a stamp that
    // disagrees with it must never be written: that would be a build where the
    // installer and the signed record diverged.
    if buffer[..length] != SIGNED_STAMP[..] {
        return Err("install: stamp is not the signed record");
    }
    persist::volume_write(STAMP_PATH, &buffer[..length])?;
    persist::volume_write(STAMP_SIGNATURE_PATH, STAMP_SIGNATURE)?;
    // The record is only useful if it survived the write, so read it back.
    let mut readback = [0u8; STAMP_BYTES];
    let size = persist::volume_read(STAMP_PATH, &mut readback)?;
    if size != length || readback[..size] != buffer[..length] {
        return Err("install: stamp readback mismatch");
    }
    let mut signed = STAMP_SIGNATURE_BUFFER.lock();
    let signature_size = persist::volume_read(STAMP_SIGNATURE_PATH, &mut signed[..])?;
    if signature_size != STAMP_SIGNATURE.len() || signed[..signature_size] != STAMP_SIGNATURE[..] {
        return Err("install: stamp signature readback mismatch");
    }
    if !crate::release::verify_hybrid(
        &buffer[..length],
        &signed[..STAMP_ED25519_BYTES],
        &signed[STAMP_ED25519_BYTES..signature_size],
    ) {
        return Err("install: stamp signature rejected");
    }
    Ok(size)
}

/// Installs the shipped payload into the mounted volume and stamps the disk.
///
/// `repair` rewrites every payload even when the disk already holds it, which is
/// how a damaged installation is restored from the signed sources.
pub fn run(repair: bool) -> Result<Report, &'static str> {
    let mut report = Report {
        files: 0,
        installed: 0,
        verified: 0,
        bytes: 0,
        digest_hex: [0; 64],
    };
    if !persist::available() {
        return Err("install: no volume");
    }
    let payload = fs::payload_files();
    report.files = payload.len();
    for (path, source) in payload {
        if !repair && persist::volume_exists(path.as_bytes()) {
            continue;
        }
        let signature =
            persist::signature_for(path.as_bytes()).ok_or("install: payload is unsigned")?;
        persist::volume_write_signed(path.as_bytes(), source, &signature)?;
        report.installed += 1;
    }
    let (digest, verified, bytes) = verify_installed()?;
    report.verified = verified;
    report.bytes = bytes;
    report.digest_hex = encode_hex(&digest);
    let stamp_bytes = write_stamp(&digest, report.files, bytes)?;

    let _guard = SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR install: files={} installed={} verified={} bytes={} digest={}",
        report.files,
        report.installed,
        report.verified,
        report.bytes,
        report.digest_text()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR install: stamp path=\"/boot/installed\" bytes={stamp_bytes} digest={} match=yes",
        report.digest_text()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok"
    );
    audit::record(
        audit::Kind::Persistence,
        "install",
        if report.installed > 0 { "written" } else { "complete" },
        audit::Status::Ok,
    );
    Ok(report)
}

/// Recomputes the payload digest and compares it with the recorded stamp.
pub fn verify_stamp(serial: &mut SerialPort) {
    if !persist::available() {
        return;
    }
    if stored_digest().is_none() {
        return;
    }
    // The stamp is a record on a writable disk, so its integrity comes from the
    // hybrid signature the build wrote next to it, not from the boot that
    // stamped the disk. Verification re-walks the certificate chain.
    let verified_signature = {
        let mut stamp = STAMP.lock();
        let size = match persist::volume_read(STAMP_PATH, &mut stamp[..]) {
            Ok(size) => size,
            Err(_) => 0,
        };
        let mut signature = STAMP_SIGNATURE_BUFFER.lock();
        let signature_size = match persist::volume_read(STAMP_SIGNATURE_PATH, &mut signature[..]) {
            Ok(size) => size,
            Err(_) => 0,
        };
        signature_size > STAMP_ED25519_BYTES
            && crate::release::verify_hybrid(
                &stamp[..size],
                &signature[..STAMP_ED25519_BYTES],
                &signature[STAMP_ED25519_BYTES..signature_size],
            )
    };
    let _ = writeln!(
        serial,
        "VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify={}",
        if verified_signature { "ok" } else { "rejected" }
    );
    if !verified_signature {
        audit::record(
            audit::Kind::Signature,
            "install-stamp",
            "hybrid-ed25519-lms",
            audit::Status::Failed,
        );
        return;
    }
    audit::record(
        audit::Kind::Signature,
        "install-stamp",
        "hybrid-ed25519-lms",
        audit::Status::Ok,
    );
    match verify_installed() {
        Ok((digest, verified, _)) => {
            let text = encode_hex(&digest);
            let hex = core::str::from_utf8(&text).unwrap_or("?");
            let matches = stored_digest().is_some_and(|stored| stored == digest);
            let _ = writeln!(
                serial,
                "VANTHEOR install: verified digest={hex} files={verified} match={}",
                if matches { "yes" } else { "no" }
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR install: verify failed reason={error}"
            );
        }
    }
}
