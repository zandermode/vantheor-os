//! Over-the-air updates and the recovery fallback.
//!
//! The boot publishes a signed bundle for generation 2, refuses an unsigned and
//! a forged copy of it, refuses a bundle that would roll the generation back,
//! writes the payload files and reads them back before recording the update in
//! a journal, and then stages the inactive boot slot. The next boot sees the
//! journal, verifies the payload it finds on disk, and only then confirms the
//! generation and advances the floor. A second updater in memory runs the
//! failure path end to end: a generation that never confirms exhausts its
//! attempts and the recovery routine rewrites the last known-good payload.
//!
//! Scope: bundle policy, the journal and the payload writes. The boot medium is
//! still read-only to the kernel, so "apply" replaces files in the data region;
//! there is no image-level A/B system update and no downloader. Delta patches are
//! encoded, applied and digest-verified in memory on a synthetic pair of images
//! (`delta_demo`), but no patch is transported or written as an update yet.

use core::fmt::Write;

use vantheor_integrity::sha256;
use vantheor_ed25519::{public_key, sign, verify};
use vantheor_ota::{Boot, Bundle, Entry, Error, Updater, JOURNAL_BYTES, SIGNATURE_BYTES, MAX_ENCODED};
use vantheor_serial::SerialPort;

use crate::{audit, persist, sync::IrqLock};

/// Generation the image ships with.
const SHIPPED: u32 = 1;
/// Generation this boot can publish and confirm.
const NEXT: u32 = 2;
/// Generation the rollback demonstration stages and then abandons.
const FAILING: u32 = 3;

const VERSION_TEXT: &str = "/home/ota/version.txt";
const NOTE_TEXT: &str = "/home/ota/note.txt";
const JOURNAL_TEXT: &str = "/home/ota/journal";
const RECOVERY_VERSION_TEXT: &str = "/home/recovery/version.txt";
const RECOVERY_NOTE_TEXT: &str = "/home/recovery/note.txt";

const GEN1_VERSION: &[u8] = b"VANTHEOR OTA generation 1\n";
const GEN1_NOTE: &[u8] = b"the confirmed generation stays active\n";
const GEN2_VERSION: &[u8] = b"VANTHEOR OTA generation 2\n";
const GEN2_NOTE: &[u8] = b"applied from a signed bundle\n";

static UPDATER: IrqLock<Updater> = IrqLock::new(Updater::new(SHIPPED));
/// Release key the bundles must verify under.
static TRUST: IrqLock<[u8; 32]> = IrqLock::new([0u8; 32]);
static READBACK: IrqLock<[u8; 128]> = IrqLock::new([0u8; 128]);

/// Synthetic base image for the delta patch demonstration.
const DELTA_BASE_BYTES: usize = 3 * 1024;
/// Target image: the base with edits plus an appended block.
const DELTA_TARGET_BYTES: usize = DELTA_BASE_BYTES + 64;
/// Bytes of appended tail that the base cannot supply.
const DELTA_TAIL_BYTES: usize = 64;

static DELTA_BASE: IrqLock<[u8; DELTA_BASE_BYTES]> = IrqLock::new([0u8; DELTA_BASE_BYTES]);
static DELTA_TARGET: IrqLock<[u8; DELTA_TARGET_BYTES]> = IrqLock::new([0u8; DELTA_TARGET_BYTES]);
static DELTA_OUT: IrqLock<[u8; DELTA_TARGET_BYTES]> = IrqLock::new([0u8; DELTA_TARGET_BYTES]);
static DELTA_OPS: IrqLock<[u8; 256]> = IrqLock::new([0u8; 256]);
static DELTA_LITERALS: IrqLock<[u8; 256]> = IrqLock::new([0u8; 256]);

/// Encodes, applies and verifies a block delta patch on a synthetic payload.
///
/// The base is a 3 KiB image; the target changes four regions and appends a
/// 64-byte block, so the patch must be mostly `COPY` instructions and the
/// rebuilt bytes must hash to the digest carried in the patch header.
fn delta_demo(serial: &mut SerialPort) -> Result<(), &'static str> {
    let mut base = DELTA_BASE.lock();
    let mut target = DELTA_TARGET.lock();
    for (index, byte) in base.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    target[..DELTA_BASE_BYTES].copy_from_slice(&base[..]);
    target[100] ^= 0xff;
    target[1500..1505].copy_from_slice(b"PATCH");
    target[2048..2056].fill(0x00);
    target[DELTA_BASE_BYTES..].fill(0x5a);

    let mut ops = DELTA_OPS.lock();
    let mut literals = DELTA_LITERALS.lock();
    let patch = vantheor_otadiff::encode(&base[..], &target[..], &mut ops[..], &mut literals[..])
        .map_err(|_| "ota: delta encode failed")?;
    let stats = vantheor_otadiff::stats(&patch);
    let mut out = DELTA_OUT.lock();
    let written =
        vantheor_otadiff::apply_verified(&base[..], &patch, &mut out[..]).map_err(|_| {
            "ota: delta patch did not rebuild the target"
        })?;
    if written != target.len() || out[..written] != target[..] {
        return Err("ota: delta output differs from the target image");
    }
    if stats.copied + stats.inserted != target.len()
        || stats.inserted > 2 * DELTA_TAIL_BYTES + 16
        || stats.copied < DELTA_BASE_BYTES - 16
    {
        return Err("ota: delta patch is not mostly copies");
    }
    if stats.ops_bytes + stats.literal_bytes >= target.len() / 8 {
        return Err("ota: delta patch is larger than expected");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR ota: delta base={DELTA_BASE_BYTES} target={} ops={} copies={} inserts={} copied={} inserted={} patch_bytes={} verified=1",
        target.len(),
        stats.copy_ops + stats.insert_ops,
        stats.copy_ops,
        stats.insert_ops,
        stats.copied,
        stats.inserted,
        stats.ops_bytes + stats.literal_bytes
    );
    audit::record(
        audit::Kind::Persistence,
        "ota",
        "delta-patch",
        audit::Status::Ok,
    );
    Ok(())
}

/// Bundle checker handed to the updater.
fn check(bundle: &Bundle, signature: &[u8; SIGNATURE_BYTES]) -> bool {
    let mut buffer = [0u8; MAX_ENCODED];
    let len = bundle.encode(&mut buffer);
    let key = *TRUST.lock();
    verify(&key, &buffer[..len], signature)
}

/// Per-boot signing key.
///
/// A kernel image carries no key store yet, so the boot draws the update key
/// from the kernel entropy pool (`crate::entropy`). The self-check is about the
/// signature path being real, and the key does not survive the boot.
fn seed() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    crate::entropy::fill(&mut bytes);
    bytes
}

/// Payload bytes for a bundle entry, or `None` for a path this image cannot
/// produce.
fn content_for(path: &str) -> Option<&'static [u8]> {
    match path {
        VERSION_TEXT => Some(GEN2_VERSION),
        NOTE_TEXT => Some(GEN2_NOTE),
        _ => None,
    }
}

fn entry(path: &'static str, bytes: &[u8]) -> Entry {
    Entry {
        path,
        digest: sha256(bytes),
        bytes: bytes.len() as u32,
    }
}

/// The generation this image can install.
fn bundle() -> Bundle {
    let mut bundle = Bundle::new(NEXT);
    // Both pushes are within `MAX_ENTRIES`, so a failure is a build mistake.
    let _ = bundle.push(entry(VERSION_TEXT, GEN2_VERSION));
    let _ = bundle.push(entry(NOTE_TEXT, GEN2_NOTE));
    bundle
}

fn signature_for(key: &[u8; 32], bundle: &Bundle) -> [u8; SIGNATURE_BYTES] {
    let mut buffer = [0u8; MAX_ENCODED];
    let len = bundle.encode(&mut buffer);
    sign(key, &buffer[..len])
}

/// Writes `bytes` to `path` and confirms the device returned the same digest.
fn write_verified(path: &str, bytes: &[u8]) -> Result<(), &'static str> {
    persist::volume_write(path.as_bytes(), bytes)?;
    let mut buffer = READBACK.lock();
    let size = persist::volume_read(path.as_bytes(), &mut buffer[..])?;
    if size != bytes.len() || sha256(&buffer[..size]) != sha256(bytes) {
        return Err("ota: payload readback mismatch");
    }
    Ok(())
}

/// Reads `path` back and compares its digest with `expected`.
fn read_matches(path: &str, expected: &[u8; 32]) -> bool {
    let mut buffer = READBACK.lock();
    match persist::volume_read(path.as_bytes(), &mut buffer[..]) {
        Ok(size) => sha256(&buffer[..size]) == *expected,
        Err(_) => false,
    }
}

/// Rewrites the last known-good payload set.
///
/// This is the recovery entry: it is only called after the updater decided a
/// generation must be abandoned, and it does not claim success unless the bytes
/// came back from the device with the expected digest.
fn restore_floor(serial: &mut SerialPort) -> Result<(usize, usize), &'static str> {
    let files = [
        (RECOVERY_VERSION_TEXT, GEN1_VERSION),
        (RECOVERY_NOTE_TEXT, GEN1_NOTE),
    ];
    let mut verified = 0;
    for (path, bytes) in files {
        write_verified(path, bytes)?;
        verified += 1;
    }
    let _ = writeln!(
        serial,
        "VANTHEOR recovery: reason=attempt-limit generation={FAILING} restored={SHIPPED} files={} verified={verified}",
        files.len()
    );
    audit::record(
        audit::Kind::Persistence,
        "recovery",
        "restore-floor",
        audit::Status::Ok,
    );
    Ok((files.len(), verified))
}

/// Runs the failure path on a scratch updater: stage a generation, never
/// confirm it, and let the attempt counter force the fallback.
fn recovery_demo(serial: &mut SerialPort, key: &[u8; 32]) -> Result<(), &'static str> {
    let mut scratch = Updater::new(SHIPPED);
    scratch.set_verifier(check);
    let mut failing = Bundle::new(FAILING);
    let _ = failing.push(entry(VERSION_TEXT, GEN2_VERSION));
    let signature = signature_for(key, &failing);
    scratch
        .stage(&failing, &signature)
        .map_err(|_| "ota: cannot stage the failing generation")?;
    let mut outcome = Boot::Idle;
    for _ in 0..=vantheor_ota::MAX_ATTEMPTS {
        outcome = scratch.begin_boot();
    }
    let Boot::RolledBack {
        generation,
        attempts,
    } = outcome
    else {
        return Err("ota: the failing generation was not rolled back");
    };
    let _ = writeln!(
        serial,
        "VANTHEOR ota: rollback generation={generation} attempts={attempts} state=rolled-back"
    );
    let (_, verified) = restore_floor(serial)?;
    if verified != 2 {
        return Err("ota: recovery did not verify both payload files");
    }
    audit::record(
        audit::Kind::Persistence,
        "ota",
        "rollback-scratch",
        audit::Status::Ok,
    );
    Ok(())
}

/// Saves the journal and reads it back so a failed write cannot be reported as
/// a staged update.
fn save_journal(updater: &Updater) -> bool {
    let bytes = updater.journal();
    if persist::volume_write(JOURNAL_TEXT.as_bytes(), &bytes).is_err() {
        return false;
    }
    let mut buffer = READBACK.lock();
    match persist::volume_read(JOURNAL_TEXT.as_bytes(), &mut buffer[..JOURNAL_BYTES]) {
        Ok(size) => size == JOURNAL_BYTES && buffer[..size] == bytes,
        Err(_) => false,
    }
}

/// Writes every bundle entry and verifies each readback.
fn apply(serial: &mut SerialPort, bundle: &Bundle) -> Result<(usize, usize), &'static str> {
    let mut bytes: usize = 0;
    let mut files = 0;
    for entry in bundle.entries() {
        let Some(content) = content_for(entry.path) else {
            return Err("ota: bundle names a path this image cannot produce");
        };
        write_verified(entry.path, content)?;
        bytes += entry.bytes as usize;
        files += 1;
    }
    let _ = writeln!(
        serial,
        "VANTHEOR ota: apply generation={} files={files} verified={files} bytes={bytes}",
        bundle.generation()
    );
    Ok((files, bytes))
}

/// Counts the payload files that still match a bundle.
fn applied(bundle: &Bundle) -> (usize, usize) {
    let mut matching = 0;
    let mut files = 0;
    for entry in bundle.entries() {
        files += 1;
        if read_matches(entry.path, &entry.digest) {
            matching += 1;
        }
    }
    (matching, files)
}

/// Loads the journal, applies one boot to it, and either confirms the staged
/// generation or stages a new one.
pub fn boot_check(serial: &mut SerialPort) -> Result<(), &'static str> {
    // The delta patch path is memory-only, so it runs even without a data disk.
    delta_demo(serial)?;
    if !persist::available() {
        let _ = writeln!(
            serial,
            "VANTHEOR ota: unavailable reason=no-volume state=memory-only"
        );
        return Ok(());
    }
    let key = seed();
    *TRUST.lock() = public_key(&key);
    let bundle = bundle();

    // The journal is the only cross-boot state of the update system.
    let mut journal = [0u8; JOURNAL_BYTES];
    let restored = match persist::volume_read(JOURNAL_TEXT.as_bytes(), &mut journal) {
        Ok(size) if size == JOURNAL_BYTES => Updater::restore(&journal[..size]),
        _ => None,
    };
    let source = if restored.is_some() {
        "volume"
    } else {
        "default"
    };
    let mut updater = UPDATER.lock();
    if let Some(loaded) = restored {
        *updater = loaded;
    }
    // The journal never carries a verifier: the key belongs to the running boot.
    updater.set_verifier(check);
    match updater.pending() {
        Some(generation) => {
            let _ = writeln!(
                serial,
                "VANTHEOR ota: journal floor={} pending={generation} tries={} source={source}",
                updater.floor(),
                updater.tries()
            );
        }
        None => {
            let _ = writeln!(
                serial,
                "VANTHEOR ota: journal floor={} pending=none tries={} source={source}",
                updater.floor(),
                updater.tries()
            );
        }
    }

    // The failure path runs every boot on its own updater, so the demonstration
    // stays deterministic no matter what the journal holds.
    recovery_demo(serial, &key)?;

    match updater.begin_boot() {
        Boot::Idle if updater.floor() >= NEXT => {
            let _ = writeln!(
                serial,
                "VANTHEOR ota: idle floor={} generation={NEXT} state=confirmed",
                updater.floor()
            );
        }
        Boot::Idle => {
            let _ = writeln!(
                serial,
                "VANTHEOR ota: boot state=idle floor={}",
                updater.floor()
            );
            // Nothing signed it, so nothing runs it.
            if updater.stage(&bundle, &[0u8; SIGNATURE_BYTES]) != Err(Error::Unsigned) {
                return Err("ota: unsigned bundle was accepted");
            }
            let _ = writeln!(
                serial,
                "VANTHEOR ota: reject reason=unsigned generation={NEXT}"
            );
            let mut forged = signature_for(&key, &bundle);
            forged[0] ^= 0x5a;
            if updater.stage(&bundle, &forged) != Err(Error::BadSignature) {
                return Err("ota: forged bundle was accepted");
            }
            let _ = writeln!(
                serial,
                "VANTHEOR ota: reject reason=bad-signature generation={NEXT}"
            );
            // A correctly signed but older generation is still a rollback.
            let mut older = Bundle::new(SHIPPED);
            let _ = older.push(entry(VERSION_TEXT, GEN1_VERSION));
            let older_signature = signature_for(&key, &older);
            if updater.stage(&older, &older_signature) != Err(Error::AntiRollback) {
                return Err("ota: generation rollback was accepted");
            }
            let _ = writeln!(
                serial,
                "VANTHEOR ota: reject generation={SHIPPED} reason=anti-rollback"
            );
            let signature = signature_for(&key, &bundle);
            let generation = updater
                .stage(&bundle, &signature)
                .map_err(|_| "ota: valid bundle was refused")?;
            apply(serial, &bundle)?;
            let slot = persist::stage_next(serial).ok_or("ota: cannot stage the boot slot")?;
            if !save_journal(&updater) {
                return Err("ota: cannot save the journal");
            }
            let _ = writeln!(
                serial,
                "VANTHEOR ota: staged generation={generation} slot={} journal=saved",
                if slot == 0 { "A" } else { "B" }
            );
            audit::record(
                audit::Kind::Persistence,
                "ota",
                "stage-generation",
                audit::Status::Ok,
            );
        }
        Boot::Attempt {
            generation,
            attempt,
        } => {
            let _ = writeln!(
                serial,
                "VANTHEOR ota: boot generation={generation} attempt={attempt} state=pending"
            );
            let (matching, files) = applied(&bundle);
            if matching != files {
                updater.rollback();
                let _ = writeln!(
                    serial,
                    "VANTHEOR ota: rollback generation={generation} reason=payload-digest"
                );
                restore_floor(serial)?;
            } else {
                updater
                    .confirm()
                    .ok_or("ota: staged generation disappeared")?;
                if !save_journal(&updater) {
                    return Err("ota: cannot save the confirmed journal");
                }
                let _ = writeln!(
                    serial,
                    "VANTHEOR ota: confirmed generation={generation} floor={} journal=saved",
                    updater.floor()
                );
                audit::record(
                    audit::Kind::Persistence,
                    "ota",
                    "confirm-generation",
                    audit::Status::Ok,
                );
            }
        }
        Boot::RolledBack {
            generation,
            attempts,
        } => {
            let _ = writeln!(
                serial,
                "VANTHEOR ota: rollback generation={generation} attempts={attempts} reason=attempts"
            );
            restore_floor(serial)?;
            if !save_journal(&updater) {
                return Err("ota: cannot save the rolled-back journal");
            }
        }
    }

    // Every number printed here is read from the updater itself.
    let _ = writeln!(
        serial,
        "VANTHEOR ota: summary floor={} pending={} staged={} confirmed={} rollbacks={} rejections={}",
        updater.floor(),
        if updater.pending().is_some() { "yes" } else { "none" },
        updater.staged(),
        updater.confirmed(),
        updater.rollbacks(),
        updater.rejections()
    );
    if updater.pending().is_some() && updater.floor() >= NEXT {
        return Err("ota: a confirmed generation is still staged");
    }
    Ok(())
}
