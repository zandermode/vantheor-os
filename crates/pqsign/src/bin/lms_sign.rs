//! Offline LMS half of the VANTHEOR manifest signature.
//!
//! The release host needs the post-quantum signature without running the kernel
//! build, so this helper exposes exactly what `tools/keys/offline_sign.py`
//! shells out to: derive the key pair from a 32-byte seed, sign a message, and
//! verify the result against the printed public key. It uses the same
//! `vantheor-pqsign` implementation the kernel verifies with, which keeps the
//! two halves of the hybrid suite on one code path.

use std::{env, fs, process};

use vantheor_pqsign::{verify, PublicKey, Signer, SEED_BYTES};

/// Reads the first non-comment line of a seed file as raw hex.
fn read_seed(path: &str) -> [u8; SEED_BYTES] {
    let text = fs::read_to_string(path).unwrap_or_else(|error| fail(&format!("read {path}: {error}")));
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let seed = hex_decode(line);
        if seed.len() != SEED_BYTES {
            fail(&format!("{path} does not hold a {SEED_BYTES}-byte LMS seed"));
        }
        let mut out = [0u8; SEED_BYTES];
        out.copy_from_slice(&seed);
        return out;
    }
    fail(&format!("{path} has no seed line"))
}

fn hex_decode(text: &str) -> Vec<u8> {
    if text.len() % 2 != 0 {
        fail("hex input has an odd number of digits");
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = hex_digit(bytes[index]);
        let low = hex_digit(bytes[index + 1]);
        out.push((high << 4) | low);
        index += 2;
    }
    out
}

fn hex_digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => fail(&format!("invalid hex digit {}", byte as char)),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn fail(message: &str) -> ! {
    eprintln!("VANTHEOR lms-sign: error: {message}");
    process::exit(2);
}

/// Locates `--name value` in the argument list.
fn option(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|argument| argument == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().cloned().unwrap_or_default();
    match command.as_str() {
        "sign" => {
            let seed_path = option(&args, "--seed-file").unwrap_or_else(|| fail("--seed-file is required"));
            let message_path = option(&args, "--message").unwrap_or_else(|| fail("--message is required"));
            let out_path = option(&args, "--out").unwrap_or_else(|| fail("--out is required"));
            let seed = read_seed(&seed_path);
            let message = fs::read(&message_path)
                .unwrap_or_else(|error| fail(&format!("read {message_path}: {error}")));
            let mut signer = Signer::from_seed(&seed);
            let signature = signer
                .sign(&message)
                .unwrap_or_else(|| fail("LMS key has no unused leaf left"));
            let public = signer.public_key();
            let public_bytes = public.encode();
            // Verify before publishing: a signature the shipped verifier rejects
            // must never reach a release directory.
            if !verify(&public, &message, &signature) {
                fail("produced signature does not verify");
            }
            let mut digest = String::new();
            for byte in public.key_id() {
                digest.push_str(&format!("{byte:02x}"));
            }
            fs::write(
                &out_path,
                format!(
                    "# VANTHEOR offline LMS manifest signature (LMS_SHA256_M32_H5).\n\
                     # sha256={}\n\
                     # public={}\n\
                     # keyid={}\n\
                     {}\n",
                    hex(&vantheor_integrity::sha256(&message)),
                    hex(&public_bytes),
                    digest,
                    hex(&signature),
                ),
            )
            .unwrap_or_else(|error| fail(&format!("write {out_path}: {error}")));
            println!(
                "VANTHEOR lms-sign: signed manifest={message_path} bytes={} public={} keyid={} signature={out_path}",
                message.len(),
                hex(&public_bytes[..8]),
                digest,
            );
        }
        "verify" => {
            let message_path = option(&args, "--message").unwrap_or_else(|| fail("--message is required"));
            let signature_path = option(&args, "--signature").unwrap_or_else(|| fail("--signature is required"));
            let message = fs::read(&message_path)
                .unwrap_or_else(|error| fail(&format!("read {message_path}: {error}")));
            let text = fs::read_to_string(&signature_path)
                .unwrap_or_else(|error| fail(&format!("read {signature_path}: {error}")));
            let mut public: Option<Vec<u8>> = None;
            let mut signature: Option<Vec<u8>> = None;
            for line in text.lines() {
                let line = line.trim();
                if let Some(value) = line.strip_prefix("# public=") {
                    public = Some(hex_decode(value));
                } else if let Some(value) = line.strip_prefix("# signature=") {
                    signature = Some(hex_decode(value));
                } else if !line.is_empty() && !line.starts_with('#') {
                    signature = Some(hex_decode(line));
                }
            }
            let public = public.unwrap_or_else(|| fail("signature file names no public key"));
            let signature = signature.unwrap_or_else(|| fail("signature file has no signature line"));
            let key = PublicKey::decode(&public).unwrap_or_else(|| fail("public key does not decode"));
            let ok = verify(&key, &message, &signature);
            println!(
                "VANTHEOR lms-sign: verified manifest={message_path} public={} status={}",
                hex(&public[..8]),
                if ok { "ok" } else { "invalid" },
            );
            if !ok {
                process::exit(1);
            }
        }
        _ => fail("usage: vantheor-lms-sign sign|verify --seed-file/--message/--out/--signature"),
    }
}
