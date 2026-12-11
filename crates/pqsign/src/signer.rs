//! Host-side key generation and signing for the LMS suite.
//!
//! Only the build tooling enables this module: the kernel ships verification
//! code and never stores a private key. Building a tree costs one Winternitz
//! chain per private element per leaf, which is `2^H * p * 2^w` hashes, so the
//! tree is computed once per key and reused for every signature it makes.

use vantheor_integrity::{Digest, Sha256, sha256};

use crate::{
    CHAIN_STEPS, D_INTR, D_LEAF, D_MESG, D_PBLC, H, HASH_BYTES, IDENTIFIER_BYTES, LEAVES,
    LMOTS_TYPE, LMS_TYPE, P, PublicKey, SEED_BYTES, SIGNATURE_BYTES, chain, coefficients,
    with_prelude,
};

/// Stateful LMS key pair with the Merkle tree kept in memory.
pub struct Signer {
    identifier: [u8; IDENTIFIER_BYTES],
    secret: [u8; SEED_BYTES],
    /// Nodes `1 .. 2^H`, leaves stored at `2^H + q`.
    nodes: Vec<Digest>,
    next: u32,
}

impl Signer {
    /// Derives a key pair from `seed` and builds the tree.
    ///
    /// The deterministic derivation follows RFC 8554 Appendix A, so the same
    /// seed reproduces the same public key in a later build.
    pub fn from_seed(seed: &[u8; SEED_BYTES]) -> Self {
        let secret = derive(b"vantheor-lms-secret/1", seed);
        let identifier_hash = derive(b"vantheor-lms-identifier/1", seed);
        let mut identifier = [0u8; IDENTIFIER_BYTES];
        identifier.copy_from_slice(&identifier_hash[..IDENTIFIER_BYTES]);
        let mut signer = Self {
            identifier,
            secret,
            nodes: vec![[0u8; HASH_BYTES]; 2 * LEAVES as usize],
            next: 0,
        };
        for leaf in 0..LEAVES {
            let key = signer.leaf_key(leaf);
            signer.nodes[(LEAVES + leaf) as usize] =
                with_prelude(&signer.identifier, LEAVES + leaf, &D_LEAF, &key, None);
        }
        for node in (1..LEAVES as usize).rev() {
            let value = with_prelude(
                &signer.identifier,
                node as u32,
                &D_INTR,
                &signer.nodes[2 * node],
                Some(&signer.nodes[2 * node + 1]),
            );
            signer.nodes[node] = value;
        }
        signer
    }

    /// Public key that verifies this signer's signatures.
    pub fn public_key(&self) -> PublicKey {
        PublicKey::from_parts(self.identifier, self.nodes[1])
    }

    /// Signs `message` with the next unused leaf.
    ///
    /// Returns `None` once all `2^H` leaves are used: the key is stateful and
    /// deliberately refuses to reuse a one-time key.
    pub fn sign(&mut self, message: &[u8]) -> Option<[u8; SIGNATURE_BYTES]> {
        if self.next >= LEAVES {
            return None;
        }
        let q = self.next;
        self.next += 1;
        let q_bytes = q.to_be_bytes();

        // Deterministic randomizer: derived from the secret, the leaf, and the
        // message, so it never repeats for a different message.
        let mut hasher = Sha256::new();
        hasher.update(b"vantheor-lmots-randomizer/1");
        hasher.update(&self.secret);
        hasher.update(&q_bytes);
        hasher.update(&sha256(message));
        let randomizer = hasher.finish();

        let mut hasher = Sha256::new();
        hasher.update(&self.identifier);
        hasher.update(&q_bytes);
        hasher.update(&D_MESG);
        hasher.update(&randomizer);
        hasher.update(message);
        let digits = coefficients(&hasher.finish());

        let mut signature = [0u8; SIGNATURE_BYTES];
        signature[..4].copy_from_slice(&q_bytes);
        signature[4..8].copy_from_slice(&LMOTS_TYPE.to_be_bytes());
        signature[8..8 + HASH_BYTES].copy_from_slice(&randomizer);
        for index in 0..P {
            let start = self.private_element(&q_bytes, index as u16);
            let value = chain(
                &self.identifier,
                &q_bytes,
                index as u16,
                &start,
                0,
                digits[index],
            );
            let offset = 8 + HASH_BYTES + index * HASH_BYTES;
            signature[offset..offset + HASH_BYTES].copy_from_slice(&value);
        }
        let path_offset = 8 + HASH_BYTES + P * HASH_BYTES;
        signature[path_offset..path_offset + 4].copy_from_slice(&LMS_TYPE.to_be_bytes());
        for level in 0..H as usize {
            let sibling = ((LEAVES + q) >> level) ^ 1;
            let offset = path_offset + 4 + level * HASH_BYTES;
            signature[offset..offset + HASH_BYTES].copy_from_slice(&self.nodes[sibling as usize]);
        }
        Some(signature)
    }

    /// How many one-time keys are still unused.
    pub fn remaining(&self) -> u32 {
        LEAVES - self.next
    }

    /// LM-OTS public key `K` of leaf `q`.
    fn leaf_key(&self, q: u32) -> Digest {
        let q_bytes = q.to_be_bytes();
        let mut hasher = Sha256::new();
        hasher.update(&self.identifier);
        hasher.update(&q_bytes);
        hasher.update(&D_PBLC);
        for index in 0..P {
            let start = self.private_element(&q_bytes, index as u16);
            hasher.update(&chain(
                &self.identifier,
                &q_bytes,
                index as u16,
                &start,
                0,
                CHAIN_STEPS,
            ));
        }
        hasher.finish()
    }

    /// `x_q[i] = H(I || u32str(q) || u16str(i) || u8str(0xff) || SEED)`.
    fn private_element(&self, q_bytes: &[u8; 4], index: u16) -> Digest {
        let mut hasher = Sha256::new();
        hasher.update(&self.identifier);
        hasher.update(q_bytes);
        hasher.update(&index.to_be_bytes());
        hasher.update(&[0xff]);
        hasher.update(&self.secret);
        hasher.finish()
    }
}

/// `SHA-256(domain || seed)` with a domain tag that keeps derivations apart.
fn derive(domain: &[u8], seed: &[u8; SEED_BYTES]) -> Digest {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(seed);
    hasher.finish()
}
