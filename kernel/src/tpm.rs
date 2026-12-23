//! Measured boot and PCR-sealed secrets backed by the software TPM profile.
//!
//! The release verification already proved every payload came from the signed
//! manifest; this module extends the SHA-256 PCR bank with the digests it
//! checked, so the measurement is bound to the exact bytes that booted. A boot
//! secret is then sealed to PCR 0..=5 and unsealed in place, and two negative
//! probes prove the seal is real: extending a measured PCR makes unsealing fail
//! with a policy mismatch, and editing the blob makes it fail with an integrity
//! error. Finally an attestation quote signs the bank state and is verified
//! against the matching public key.

use core::fmt::Write;

use vantheor_boot_protocol::BOOT_FLAG_SECUREBOOT;
use vantheor_integrity::sha256;
use vantheor_serial::SerialPort;
use vantheor_tpm::{Error, PcrBank, SealedBlob, Tpm, attestation_public, quote, verify_quote};

use crate::audit;
use crate::release;
use crate::sync::IrqLock;

/// PCRs 0..=5 measure the manifest and the five embedded payloads.
const MEASURED_MASK: u8 = 0b0011_1111;
/// PCR 7 carries the firmware Secure Boot state, like the TCG PC Client profile.
const SECURE_BOOT_PCR: usize = 7;
const SECRET_BYTES: usize = 32;
const NONCE_BYTES: usize = 16;

/// Summary of the boot measurement, read by the interactive `tpm` command.
#[derive(Clone, Copy)]
pub struct Status {
    pub digest: [u8; 32],
    pub extended: u32,
    pub secureboot: bool,
    pub sealed: bool,
    pub quote_ok: bool,
}

/// Serialized sealed blob: version, mask, 8 PCR values, nonce, ciphertext, tag.
const BLOB_BYTES: usize = 1 + 1 + 32 * 8 + 16 + 32 + 32;

fn encode_blob(blob: &SealedBlob, out: &mut [u8; BLOB_BYTES]) {
    out[0] = 1;
    out[1] = blob.policy_mask;
    let mut offset = 2;
    for pcr in &blob.expected {
        out[offset..offset + 32].copy_from_slice(pcr);
        offset += 32;
    }
    out[offset..offset + 16].copy_from_slice(&blob.nonce);
    offset += 16;
    out[offset..offset + 32].copy_from_slice(&blob.ciphertext);
    offset += 32;
    out[offset..offset + 32].copy_from_slice(&blob.tag);
}

fn decode_blob(bytes: &[u8; BLOB_BYTES]) -> Option<SealedBlob> {
    if bytes[0] != 1 {
        return None;
    }
    let mut expected = [[0u8; 32]; 8];
    let mut offset = 2;
    for pcr in &mut expected {
        pcr.copy_from_slice(&bytes[offset..offset + 32]);
        offset += 32;
    }
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&bytes[offset..offset + 16]);
    offset += 16;
    let mut ciphertext = [0u8; 32];
    ciphertext.copy_from_slice(&bytes[offset..offset + 32]);
    offset += 32;
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&bytes[offset..offset + 32]);
    Some(SealedBlob {
        policy_mask: bytes[1],
        expected,
        nonce,
        ciphertext,
        tag,
    })
}

static STATUS: IrqLock<Option<Status>> = IrqLock::new(None);

/// Last measurement summary, if the TPM phase ran.
pub fn status() -> Option<Status> {
    *STATUS.lock()
}

fn write_digest(serial: &mut SerialPort, digest: &[u8]) -> Result<(), &'static str> {
    for byte in digest {
        write!(serial, "{byte:02x}").map_err(|_| "tpm: serial write failed")?;
    }
    Ok(())
}

/// Measures the boot components, exercises sealing and quotes, and logs proof.
pub fn init(serial: &mut SerialPort, boot_flags: u64) -> Result<(), &'static str> {
    let mut bank = PcrBank::new();
    for (index, (_, digest)) in release::measure_components().iter().enumerate() {
        bank.extend(index, digest)
            .map_err(|_| "tpm: cannot extend a measured PCR")?;
    }
    let secureboot = boot_flags & BOOT_FLAG_SECUREBOOT != 0;
    let measurement: &[u8] = if secureboot {
        b"secureboot=1"
    } else {
        b"secureboot=0"
    };
    bank.extend(SECURE_BOOT_PCR, measurement)
        .map_err(|_| "tpm: cannot extend the secure boot PCR")?;

    let digest = bank.digest();
    let extended = bank.extended();
    write!(
        serial,
        "VANTHEOR tpm: pcr bank=sha256 pcrs=8 extended={extended} digest="
    )
    .map_err(|_| "tpm: serial write failed")?;
    write_digest(serial, &digest)?;
    writeln!(serial).map_err(|_| "tpm: serial write failed")?;
    let _ = writeln!(
        serial,
        "VANTHEOR tpm: secureboot enabled={} measured=pcr{SECURE_BOOT_PCR}",
        secureboot as u8
    );

    let mut storage_key = [0u8; 32];
    let volume = crate::persist::available();
    let mut loaded_seed = false;
    if volume {
        if let Ok(size) = crate::persist::volume_read(b"/home/tpm/seed", &mut storage_key) {
            if size == 32 {
                loaded_seed = true;
                let _ = writeln!(serial, "VANTHEOR tpm: nv seed=loaded");
            }
        }
        if !loaded_seed {
            crate::entropy::fill(&mut storage_key);
            crate::persist::volume_write(b"/home/tpm/seed", &storage_key)
                .map_err(|_| "tpm: cannot persist the primary seed")?;
            let _ = writeln!(serial, "VANTHEOR tpm: nv seed=created");
        }
    } else {
        crate::entropy::fill(&mut storage_key);
    }
    let tpm = Tpm::new(storage_key);
    let mut secret = [0u8; SECRET_BYTES];
    let mut nonce = [0u8; NONCE_BYTES];
    crate::entropy::fill(&mut secret);
    crate::entropy::fill(&mut nonce);
    let blob = tpm
        .seal(&bank, &secret, MEASURED_MASK, &nonce)
        .map_err(|_| "tpm: sealing failed")?;
    let unsealed = tpm
        .unseal(&bank, &blob)
        .map_err(|_| "tpm: unseal of a fresh blob failed")?;
    if unsealed != secret {
        return Err("tpm: unsealed secret differs from the sealed one");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR tpm: seal policy=0,1,2,3,4,5 bytes={SECRET_BYTES} unseal=ok match=1"
    );

    // Negative probe 1: a measured component changes, so the PCR policy fails.
    let mut tampered_bank = bank.clone();
    tampered_bank
        .extend(1, b"tampered-component")
        .map_err(|_| "tpm: cannot extend the tamper PCR")?;
    let pcr_refused = tpm.unseal(&tampered_bank, &blob) == Err(Error::PolicyMismatch);
    if !pcr_refused {
        return Err("tpm: unseal accepted a changed measured PCR");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR tpm: tamper pcr=1 unseal=rejected reason=policy-mismatch"
    );

    // Negative probe 2: the blob is edited after sealing, so the tag fails.
    let mut tampered_blob = blob;
    tampered_blob.ciphertext[0] ^= 0x01;
    let blob_refused = tpm.unseal(&bank, &tampered_blob) == Err(Error::Integrity);
    if !blob_refused {
        return Err("tpm: unseal accepted a tampered blob");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR tpm: tamper blob=1 unseal=rejected reason=integrity"
    );

    // Attestation quote: sign the bank state and verify it with the public key.
    let mut seed = [0u8; 32];
    let mut quote_nonce = [0u8; NONCE_BYTES];
    crate::entropy::fill(&mut seed);
    crate::entropy::fill(&mut quote_nonce);
    let public = attestation_public(&seed);
    let statement = quote(&bank, &quote_nonce, &seed);
    let quote_ok = verify_quote(&statement, &quote_nonce, &public)
        && !verify_quote(&statement, &[0u8; NONCE_BYTES], &public);
    if !quote_ok {
        return Err("tpm: attestation quote did not verify");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR tpm: quote nonce={NONCE_BYTES} signer=ed25519 verify=ok"
    );

    // Persistent sealed storage: the blob is written to the data volume and on
    // the next boot unsealed with the same primary seed and measured PCRs.
    if volume {
        let mut encoded = [0u8; BLOB_BYTES];
        encode_blob(&blob, &mut encoded);
        let mut existing = [0u8; BLOB_BYTES];
        let mut resumed = false;
        if let Ok(size) = crate::persist::volume_read(b"/home/tpm/sealed", &mut existing) {
            if size == BLOB_BYTES {
                if let Some(old) = decode_blob(&existing) {
                    match tpm.unseal(&bank, &old) {
                        Ok(_) => {
                            resumed = true;
                            let _ = writeln!(serial, "VANTHEOR tpm: nv sealed resume=ok");
                        }
                        Err(Error::PolicyMismatch) => {
                            let _ = writeln!(
                                serial,
                                "VANTHEOR tpm: nv sealed resume=rejected reason=policy-mismatch"
                            );
                        }
                        Err(Error::Integrity) => {
                            let _ = writeln!(
                                serial,
                                "VANTHEOR tpm: nv sealed resume=rejected reason=integrity"
                            );
                        }
                        Err(_) => {
                            let _ = writeln!(
                                serial,
                                "VANTHEOR tpm: nv sealed resume=rejected reason=invalid"
                            );
                        }
                    }
                } else {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR tpm: nv sealed resume=rejected reason=format"
                    );
                }
            } else {
                let _ = writeln!(
                    serial,
                    "VANTHEOR tpm: nv sealed resume=rejected reason=size"
                );
            }
        }
        if !resumed {
            crate::persist::volume_write(b"/home/tpm/sealed", &encoded)
                .map_err(|_| "tpm: cannot persist the sealed blob")?;
            let mut readback = [0u8; BLOB_BYTES];
            let size = crate::persist::volume_read(b"/home/tpm/sealed", &mut readback)
                .map_err(|_| "tpm: cannot read back the sealed blob")?;
            if size != BLOB_BYTES || readback != encoded {
                return Err("tpm: sealed blob readback mismatch");
            }
            let digest = sha256(&encoded);
            write!(
                serial,
                "VANTHEOR tpm: nv sealed store=ok bytes={BLOB_BYTES} digest="
            )
            .map_err(|_| "tpm: serial write failed")?;
            write_digest(serial, &digest)?;
            writeln!(serial).map_err(|_| "tpm: serial write failed")?;
        }
    }

    *STATUS.lock() = Some(Status {
        digest,
        extended,
        secureboot,
        sealed: true,
        quote_ok,
    });
    audit::record(
        audit::Kind::Signature,
        "tpm",
        "pcr-seal",
        audit::Status::Ok,
    );
    Ok(())
}
