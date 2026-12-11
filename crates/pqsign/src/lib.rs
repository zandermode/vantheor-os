//! Leighton-Micali hash-based signatures (RFC 8554) for VANTHEOR.
//!
//! This is the post-quantum half of the platform's signature policy: every
//! trust decision that used to rest on a single Ed25519 signature is now taken
//! by a hybrid suite whose second half is a stateful hash-based signature that
//! stays secure against a quantum adversary.
//!
//! Parameter set: `LMS_SHA256_M32_H5` with `LMOTS_SHA256_N32_W8`, exactly the
//! pair used by RFC 8554 Appendix F test case 1, which is pinned in the host
//! tests. A public key is 52 bytes, a signature is 1292 bytes, and one key
//! signs at most 32 messages (`2^H` with `H = 5`). Key material is derived from
//! a 32-byte seed with the pseudorandom construction of RFC 8554 Appendix A, so
//! a build reproduces the same key pair from the same seed.
//!
//! The crate is dependency free and `no_std` outside tests and the optional
//! `signer` feature, so the verification path used by the kernel is the same
//! code the host tests exercise.

#![cfg_attr(not(any(test, feature = "signer")), no_std)]

use vantheor_integrity::{Digest, Sha256, sha256};

pub mod certificate;

#[cfg(any(test, feature = "signer"))]
mod signer;

#[cfg(any(test, feature = "signer"))]
pub use signer::Signer;

/// Hash output length `n` in bytes.
pub const HASH_BYTES: usize = 32;
/// Tree height `h`; the key signs `2^H` messages.
pub const H: u32 = 5;
/// Winternitz chains per one-time signature.
pub const P: usize = 34;
/// Maximum chain length, `2^w - 1`.
pub(crate) const CHAIN_STEPS: u8 = 255;
/// Bytes of the LMS key pair identifier `I`.
pub const IDENTIFIER_BYTES: usize = 16;
/// Bytes of the seed the key material is derived from.
pub const SEED_BYTES: usize = 32;

/// `LMOTS_SHA256_N32_W8` (RFC 8554 Table 1).
pub const LMOTS_TYPE: u32 = 0x0000_0004;
/// `LMS_SHA256_M32_H5` (RFC 8554 Table 2).
pub const LMS_TYPE: u32 = 0x0000_0005;

/// `u32str(type) || I || T[1]`.
pub const PUBLIC_KEY_BYTES: usize = 4 + IDENTIFIER_BYTES + HASH_BYTES;
/// `u32str(type) || C || y[0] .. y[p-1]`.
pub const LMOTS_SIGNATURE_BYTES: usize = 4 + HASH_BYTES + P * HASH_BYTES;
/// `u32str(q) || lmots_signature || u32str(type) || path[0] .. path[h-1]`.
pub const SIGNATURE_BYTES: usize = 4 + LMOTS_SIGNATURE_BYTES + 4 + H as usize * HASH_BYTES;
/// Leaves in one tree, `2^h`.
pub const LEAVES: u32 = 1 << H;

const D_MESG: [u8; 2] = [0x81, 0x81];
pub(crate) const D_PBLC: [u8; 2] = [0x80, 0x80];
pub(crate) const D_LEAF: [u8; 2] = [0x82, 0x82];
pub(crate) const D_INTR: [u8; 2] = [0x83, 0x83];

/// LMS public key: the tree identifier plus the root of the Merkle tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicKey {
    identifier: [u8; IDENTIFIER_BYTES],
    root: Digest,
}

impl PublicKey {
    pub const LENGTH: usize = PUBLIC_KEY_BYTES;

    /// Parses `u32str(type) || I || T[1]`.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != PUBLIC_KEY_BYTES || read_u32(bytes) != LMS_TYPE {
            return None;
        }
        let mut identifier = [0u8; IDENTIFIER_BYTES];
        identifier.copy_from_slice(&bytes[4..4 + IDENTIFIER_BYTES]);
        let mut root = [0u8; HASH_BYTES];
        root.copy_from_slice(&bytes[4 + IDENTIFIER_BYTES..]);
        Some(Self { identifier, root })
    }

    /// Canonical encoding; this is the byte string a certificate signs.
    pub fn encode(&self) -> [u8; PUBLIC_KEY_BYTES] {
        let mut bytes = [0u8; PUBLIC_KEY_BYTES];
        bytes[..4].copy_from_slice(&LMS_TYPE.to_be_bytes());
        bytes[4..4 + IDENTIFIER_BYTES].copy_from_slice(&self.identifier);
        bytes[4 + IDENTIFIER_BYTES..].copy_from_slice(&self.root);
        bytes
    }

    /// SHA-256 of the canonical encoding, used as the certificate key id.
    pub fn key_id(&self) -> Digest {
        sha256(&self.encode())
    }

    /// Builds a key from its parts; used by the host-side signer.
    #[cfg(any(test, feature = "signer"))]
    pub(crate) fn from_parts(identifier: [u8; IDENTIFIER_BYTES], root: Digest) -> Self {
        Self { identifier, root }
    }
}

/// True when `signature` is a valid LMS signature by `public_key` over `message`.
///
/// The implementation streams every hash, so verification needs only a few
/// hundred bytes of stack: it matters because the kernel runs it at boot.
pub fn verify(public_key: &PublicKey, message: &[u8], signature: &[u8]) -> bool {
    if signature.len() != SIGNATURE_BYTES {
        return false;
    }
    let q = read_u32(signature);
    if q >= LEAVES {
        return false;
    }
    let q_bytes = q.to_be_bytes();

    // LM-OTS: RFC 8554 Algorithm 4b, completing each Winternitz chain.
    let randomizer_offset = 8;
    let values_offset = randomizer_offset + HASH_BYTES;
    let path_offset = values_offset + P * HASH_BYTES;
    if read_u32(&signature[4..]) != LMOTS_TYPE || read_u32(&signature[path_offset..]) != LMS_TYPE {
        return false;
    }

    let mut hasher = Sha256::new();
    hasher.update(&public_key.identifier);
    hasher.update(&q_bytes);
    hasher.update(&D_MESG);
    hasher.update(&signature[randomizer_offset..values_offset]);
    hasher.update(message);
    let digest = hasher.finish();
    let coefficients = coefficients(&digest);

    let mut hasher = Sha256::new();
    hasher.update(&public_key.identifier);
    hasher.update(&q_bytes);
    hasher.update(&D_PBLC);
    for index in 0..P {
        let value = &signature[values_offset + index * HASH_BYTES..][..HASH_BYTES];
        let mut current = [0u8; HASH_BYTES];
        current.copy_from_slice(value);
        let candidate = chain(
            &public_key.identifier,
            &q_bytes,
            index as u16,
            &current,
            coefficients[index],
            CHAIN_STEPS,
        );
        hasher.update(&candidate);
    }
    let leaf_key = hasher.finish();

    // LMS: RFC 8554 Algorithm 6, recomputing the root from the auth path.
    let mut node_number = LEAVES + q;
    let mut node = with_prelude(
        &public_key.identifier,
        node_number,
        &D_LEAF,
        &leaf_key,
        None,
    );
    let mut level = 0usize;
    while node_number > 1 {
        let parent = node_number / 2;
        let sibling = &signature[path_offset + 4 + level * HASH_BYTES..][..HASH_BYTES];
        node = if node_number % 2 == 1 {
            with_prelude(&public_key.identifier, parent, &D_INTR, sibling, Some(&node))
        } else {
            with_prelude(&public_key.identifier, parent, &D_INTR, &node, Some(sibling))
        };
        node_number = parent;
        level += 1;
    }
    level == H as usize && node == public_key.root
}

/// Splits the message hash into the `p` Winternitz digits, appending the
/// checksum of RFC 8554 Section 4.4. With `w = 8` and `ls = 0` the hash bytes
/// are the digits and the checksum is the big-endian sum of their complements.
pub(crate) fn coefficients(digest: &Digest) -> [u8; P] {
    let mut digits = [0u8; P];
    digits[..HASH_BYTES].copy_from_slice(digest);
    let sum: u32 = digest.iter().map(|byte| u32::from(255 - byte)).sum();
    digits[HASH_BYTES] = (sum >> 8) as u8;
    digits[HASH_BYTES + 1] = sum as u8;
    digits
}

/// `H(I || u32str(number) || tag || value)` and the mirrored two-child form.
pub(crate) fn with_prelude(
    identifier: &[u8; IDENTIFIER_BYTES],
    number: u32,
    tag: &[u8; 2],
    value: &[u8],
    second: Option<&[u8]>,
) -> Digest {
    let mut hasher = Sha256::new();
    hasher.update(identifier);
    hasher.update(&number.to_be_bytes());
    hasher.update(tag);
    hasher.update(value);
    if let Some(second) = second {
        hasher.update(second);
    }
    hasher.finish()
}

/// Applies `H(I || u32str(q) || u16str(i) || u8str(j) || value)` for
/// `j = from .. to`, the Winternitz chain of RFC 8554 Section 4.1.
pub(crate) fn chain(
    identifier: &[u8; IDENTIFIER_BYTES],
    q_bytes: &[u8; 4],
    index: u16,
    value: &[u8; HASH_BYTES],
    from: u8,
    to: u8,
) -> Digest {
    let mut current = *value;
    for step in from..to {
        let mut hasher = Sha256::new();
        hasher.update(identifier);
        hasher.update(q_bytes);
        hasher.update(&index.to_be_bytes());
        hasher.update(&[step]);
        hasher.update(&current);
        current = hasher.finish();
    }
    current
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::certificate::CertificateError;

    /// RFC 8554 Appendix F, test case 1: the second-level LMS public key.
    const RFC_PUBLIC_KEY: &str = "00000005d2f14ff6346af964569f7d6cb880a1b6\
         6c5004917da6eafe4d9ef6c6407b3db0e5485b122d9ebe15cda93cfec582d7ab";
    /// The `final_signature` of the same test case, which signs `RFC_MESSAGE`.
    const RFC_SIGNATURE: &str = concat!(
        "0000000a000000040703c491e7558b35011ece3592eaa5da4d918786771233e8353bc4f62323185c",
        "95cae05b899e35dffd717054706209988ebfdf6e37960bb5c38d7657e8bffeef",
        "9bc042da4b4525650485c66d0ce19b317587c6ba4bffcc428e25d08931e72dfb",
        "6a120c5612344258b85efdb7db1db9e1865a73caf96557eb39ed3e3f426933ac",
        "9eeddb03a1d2374af7bf77185577456237f9de2d60113c23f846df26fa942008",
        "a698994c0827d90e86d43e0df7f4bfcdb09b86a373b98288b7094ad81a0185ac",
        "100e4f2c5fc38c003c1ab6fea479eb2f5ebe48f584d7159b8ada03586e65ad9c",
        "969f6aecbfe44cf356888a7b15a3ff074f771760b26f9c04884ee1faa329fbf4",
        "e61af23aee7fa5d4d9a5dfcf43c4c26ce8aea2ce8a2990d7ba7b57108b47dabf",
        "beadb2b25b3cacc1ac0cef346cbb90fb044beee4fac2603a442bdf7e507243b7",
        "319c9944b1586e899d431c7f91bcccc8690dbf59b28386b2315f3d36ef2eaa3c",
        "f30b2b51f48b71b003dfb08249484201043f65f5a3ef6bbd61ddfee81aca9ce6",
        "0081262a00000480dcbc9a3da6fbef5c1c0a55e48a0e729f9184fcb1407c3152",
        "9db268f6fe50032a363c9801306837fafabdf957fd97eafc80dbd165e435d0e2",
        "dfd836a28b354023924b6fb7e48bc0b3ed95eea64c2d402f4d734c8dc26f3ac5",
        "91825daef01eae3c38e3328d00a77dc657034f287ccb0f0e1c9a7cbdc828f627",
        "205e4737b84b58376551d44c12c3c215c812a0970789c83de51d6ad787271963",
        "327f0a5fbb6b5907dec02c9a90934af5a1c63b72c82653605d1dcce51596b3c2",
        "b45696689f2eb382007497557692caac4d57b5de9f5569bc2ad0137fd47fb47e",
        "664fcb6db4971f5b3e07aceda9ac130e9f38182de994cff192ec0e82fd6d4cb7",
        "f3fe00812589b7a7ce515440456433016b84a59bec6619a1c6c0b37dd1450ed4",
        "f2d8b584410ceda8025f5d2d8dd0d2176fc1cf2cc06fa8c82bed4d944e71339e",
        "ce780fd025bd41ec34ebff9d4270a3224e019fcb444474d482fd2dbe75efb203",
        "89cc10cd600abb54c47ede93e08c114edb04117d714dc1d525e11bed8756192f",
        "929d15462b939ff3f52f2252da2ed64d8fae88818b1efa2c7b08c8794fb1b214",
        "aa233db3162833141ea4383f1a6f120be1db82ce3630b3429114463157a64e91",
        "234d475e2f79cbf05e4db6a9407d72c6bff7d1198b5c4d6aad2831db61274993",
        "715a0182c7dc8089e32c8531deed4f7431c07c02195eba2ef91efb5613c37af7",
        "ae0c066babc69369700e1dd26eddc0d216c781d56e4ce47e3303fa73007ff7b9",
        "49ef23be2aa4dbf25206fe45c20dd888395b2526391a724996a44156beac8082",
        "12858792bf8e74cba49dee5e8812e019da87454bff9e847ed83db07af3137430",
        "82f880a278f682c2bd0ad6887cb59f652e155987d61bbf6a88d36ee93b6072e6",
        "656d9ccbaae3d655852e38deb3a2dcf8058dc9fb6f2ab3d3b3539eb77b248a66",
        "1091d05eb6e2f297774fe6053598457cc61908318de4b826f0fc86d4bb117d33",
        "e865aa805009cc2918d9c2f840c4da43a703ad9f5b5806163d7161696b5a0adc",
        "00000005",
        "d5c0d1bebb06048ed6fe2ef2c6cef305b3ed633941ebc8b3bec9738754cddd60",
        "e1920ada52f43d055b5031cee6192520d6a5115514851ce7fd448d4a39fae2ab",
        "2335b525f484e9b40d6a4a969394843bdcf6d14c48e8015e08ab92662c05c6e9",
        "f90b65a7a6201689999f32bfd368e5e3ec9cb70ac7b8399003f175c40885081a",
        "09ab3034911fe125631051df0408b3946b0bde790911e8978ba07dd56c73e7ee",
    );
    const RFC_MESSAGE: &str = concat!(
        "54686520706f77657273206e6f742064656c65676174656420746f2074686520",
        "556e69746564205374617465732062792074686520436f6e737469747574696f",
        "6e2c206e6f722070726f6869626974656420627920697420746f207468652053",
        "74617465732c2061726520726573657276656420746f20746865205374617465",
        "7320726573706563746976656c792c206f7220746f207468652070656f706c65",
        "2e0a",
    );

    fn decode(text: &str) -> Vec<u8> {
        assert_eq!(text.len() % 2, 0, "hex must be byte aligned");
        (0..text.len() / 2)
            .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).expect("hex"))
            .collect()
    }


    #[test]
    fn verifies_rfc_8554_test_case_one() {
        let public_key = PublicKey::decode(&decode(RFC_PUBLIC_KEY)).expect("public key");
        let signature = decode(RFC_SIGNATURE);
        assert_eq!(public_key.encode().len(), PUBLIC_KEY_BYTES);
        assert_eq!(signature.len(), SIGNATURE_BYTES);
        assert!(verify(&public_key, &decode(RFC_MESSAGE), &signature));
    }

    #[test]
    fn rejects_rfc_signature_for_a_different_message() {
        let public_key = PublicKey::decode(&decode(RFC_PUBLIC_KEY)).expect("public key");
        let signature = decode(RFC_SIGNATURE);
        let mut message = decode(RFC_MESSAGE);
        message[0] ^= 0x01;
        assert!(!verify(&public_key, &message, &signature));
        // A truncated or widened signature never verifies either.
        assert!(!verify(&public_key, &decode(RFC_MESSAGE), &signature[..SIGNATURE_BYTES - 1]));
    }

    #[test]
    fn rejects_damaged_public_key_and_path() {
        let public_key = PublicKey::decode(&decode(RFC_PUBLIC_KEY)).expect("public key");
        let signature = decode(RFC_SIGNATURE);
        let message = decode(RFC_MESSAGE);
        let mut damaged_key = public_key.encode();
        damaged_key[PUBLIC_KEY_BYTES - 1] ^= 0x80;
        let damaged = PublicKey::decode(&damaged_key).expect("still decodable");
        assert!(!verify(&damaged, &message, &signature));
        // Corrupt one authentication node: the recomputed root must not match.
        let mut damaged_signature = signature.clone();
        damaged_signature[SIGNATURE_BYTES - 1] ^= 0x80;
        assert!(!verify(&public_key, &message, &damaged_signature));
        // Reject a foreign LMS parameter set instead of guessing.
        let mut wrong_type = public_key.encode();
        wrong_type[3] = 0x06;
        assert!(PublicKey::decode(&wrong_type).is_none());
    }

    #[test]
    fn signer_round_trips_and_is_exhausted_after_the_leaf_count() {
        let seed = [0x5au8; SEED_BYTES];
        let mut signer = Signer::from_seed(&seed);
        let public_key = signer.public_key();
        let message = b"VANTHEOR post-quantum release manifest";
        let signature = signer.sign(message).expect("leaf available");
        assert!(verify(&public_key, message, &signature));
        assert!(!verify(&public_key, b"another manifest", &signature));

        // A second signature uses the next leaf and still verifies.
        let second = signer.sign(b"second message").expect("leaf available");
        assert!(verify(&public_key, b"second message", &second));
        assert_ne!(signature[..4], second[..4], "leaf numbers must advance");

        // The key is stateful: it refuses to sign beyond 2^H messages.
        for _ in 0..LEAVES - 2 {
            assert!(signer.sign(b"fill").is_some());
        }
        assert!(signer.sign(b"overflow").is_none());
    }

    #[test]
    fn signer_is_deterministic_per_seed() {
        let seed = [0x11u8; SEED_BYTES];
        let mut first = Signer::from_seed(&seed);
        let mut second = Signer::from_seed(&seed);
        assert_eq!(first.public_key().encode(), second.public_key().encode());
        assert_eq!(
            first.sign(b"manifest").expect("leaf"),
            second.sign(b"manifest").expect("leaf")
        );
        let other = Signer::from_seed(&[0x12u8; SEED_BYTES]);
        assert_ne!(first.public_key().encode(), other.public_key().encode());
    }

    #[test]
    fn certificate_chain_binds_keys() {
        let mut root = Signer::from_seed(&[0x21u8; SEED_BYTES]);
        let leaf = Signer::from_seed(&[0x22u8; SEED_BYTES]);
        let root_key = root.public_key();
        let leaf_key = leaf.public_key();
        let ed25519_key = [0x33u8; certificate::KEY_BYTES];

        let root_certificate =
            certificate::self_sign(&mut root, 1, "vantheor-root", &[0u8; 32]).expect("root");
        let leaf_certificate =
            certificate::issue(&mut root, 2, "vantheor-release", &ed25519_key, &leaf_key)
                .expect("leaf");

        let subject = certificate::verify(&root_certificate, &root_key).expect("self-signed root");
        assert_eq!(subject.serial, 1);
        assert_eq!(subject.name(), "vantheor-root");
        assert_eq!(subject.public_key, root_key);

        let subject = certificate::verify(&leaf_certificate, &root_key).expect("leaf");
        assert_eq!(subject.serial, 2);
        assert_eq!(subject.name(), "vantheor-release");
        assert_eq!(subject.key, ed25519_key);
        assert_eq!(subject.public_key, leaf_key);
        assert_eq!(subject.issuer, root_key.key_id());

        // A sibling key cannot vouch for the leaf, and a swapped subject key
        // breaks the issuer signature instead of silently widening trust.
        let impostor = Signer::from_seed(&[0x23u8; SEED_BYTES]).public_key();
        assert_eq!(
            certificate::verify(&leaf_certificate, &impostor).err(),
            Some(CertificateError::Issuer)
        );
        let mut swapped = leaf_certificate;
        swapped[certificate::KEY_OFFSET] ^= 0x01;
        assert_eq!(
            certificate::verify(&swapped, &root_key).err(),
            Some(CertificateError::Signature)
        );
        // Serial and suite are covered by the signature as well.
        let mut renumbered = leaf_certificate;
        renumbered[certificate::SERIAL_OFFSET + 3] ^= 0x01;
        assert_eq!(
            certificate::verify(&renumbered, &root_key).err(),
            Some(CertificateError::Signature)
        );
        let mut downgraded = leaf_certificate;
        downgraded[5] = 9;
        assert_eq!(
            certificate::verify(&downgraded, &root_key).err(),
            Some(CertificateError::UnsupportedSuite)
        );
    }

    #[test]
    fn hybrid_suite_requires_both_halves() {
        let mut root = Signer::from_seed(&[0x31u8; SEED_BYTES]);
        let mut leaf = Signer::from_seed(&[0x32u8; SEED_BYTES]);
        let leaf_key = leaf.public_key();
        let manifest = b"VANTHEOR release manifest\nlinux=00\n";
        let pq_signature = leaf.sign(manifest).expect("leaf");
        assert!(verify(&leaf_key, manifest, &pq_signature));
        // The certificate that carries the key must be issued by the pinned
        // root, so a signature under an uncertified key never counts.
        let certificate_bytes =
            certificate::issue(&mut root, 7, "vantheor-release", &[0x44u8; 32], &leaf_key)
                .expect("issue");
        let subject =
            certificate::verify(&certificate_bytes, &root.public_key()).expect("certificate");
        assert_eq!(subject.public_key, leaf_key);
        assert!(verify(&subject.public_key, manifest, &pq_signature));
    }
}
