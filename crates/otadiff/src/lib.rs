#![no_std]

//! Block delta patches for over-the-air payloads.
//!
//! A patch is a list of fixed-width instructions that rebuild a target buffer
//! from a base buffer plus the bytes that changed:
//!
//! ```text
//! COPY   { base offset, length }   copy a run straight out of the base image
//! INSERT { literal offset, length } copy a run out of the patch's literal blob
//! ```
//!
//! [`encode`] is a greedy block matcher: at each target position it looks for the
//! longest run shared with the base and emits `COPY` when that run is at least
//! [`BLOCK`] bytes, otherwise it accumulates bytes into `INSERT`. [`apply`]
//! rebuilds the target and [`apply_verified`] additionally checks the SHA-256
//! carried in the patch header, so a patch that does not reproduce the exact
//! target bytes is refused instead of being reported as applied.
//!
//! Scope: in-memory encoding and application of one patch. Nothing here reads or
//! writes storage, allocates, or signs the patch; the caller supplies both
//! buffers and is responsible for transporting the patch and trusting its
//! digest.

use vantheor_integrity::sha256;

/// Shortest shared run that becomes a `COPY` instead of an `INSERT`.
pub const BLOCK: usize = 8;
/// Encoded size of one instruction.
pub const OP_BYTES: usize = 7;
/// Opcode for "copy from the base image".
pub const COPY: u8 = 0;
/// Opcode for "copy from the literal blob".
pub const INSERT: u8 = 1;

/// Patch header: the digest of the buffer a correct application must produce.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    /// SHA-256 of the target bytes.
    pub digest: [u8; 32],
    /// Target length in bytes.
    pub length: usize,
}

/// A patch plus the streams it refers to.
pub struct Patch<'a> {
    pub header: Header,
    pub ops: &'a [u8],
    pub literals: &'a [u8],
}

/// Why encoding or application failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The instruction buffer cannot hold another instruction.
    OpSpace,
    /// The literal buffer cannot hold another byte.
    LiteralSpace,
    /// A run is longer than one instruction can express.
    RunTooLong,
    /// The instruction stream ends in the middle of an instruction.
    Truncated,
    /// An instruction carries an opcode this crate does not define.
    Opcode,
    /// An instruction points outside the stream it reads from.
    OutOfRange,
    /// The written byte count differs from the header.
    Length,
    /// The rebuilt bytes do not hash to the header digest.
    Digest,
}

/// Run totals for an encoded patch.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    pub copy_ops: usize,
    pub insert_ops: usize,
    pub copied: usize,
    pub inserted: usize,
    pub ops_bytes: usize,
    pub literal_bytes: usize,
}

/// Longest run of `tail` that also appears in `base`, as `(base offset, length)`.
fn find_run(base: &[u8], tail: &[u8]) -> Option<(usize, usize)> {
    if base.is_empty() || tail.is_empty() {
        return None;
    }
    let limit = tail.len().min(u16::MAX as usize);
    let first = tail[0];
    let mut best = (0usize, 0usize);
    for start in 0..base.len() {
        if base[start] != first {
            continue;
        }
        let room = (base.len() - start).min(limit);
        let mut len = 0;
        while len < room && base[start + len] == tail[len] {
            len += 1;
        }
        if len > best.1 {
            best = (start, len);
            if len == limit {
                break;
            }
        }
    }
    if best.1 == 0 { None } else { Some(best) }
}

fn write_op(ops: &mut [u8], at: usize, kind: u8, offset: usize, len: usize) -> Result<(), Error> {
    if at + OP_BYTES > ops.len() {
        return Err(Error::OpSpace);
    }
    if len == 0 || len > u16::MAX as usize || offset > u32::MAX as usize {
        return Err(Error::RunTooLong);
    }
    ops[at] = kind;
    ops[at + 1..at + 5].copy_from_slice(&(offset as u32).to_le_bytes());
    ops[at + 5..at + 7].copy_from_slice(&(len as u16).to_le_bytes());
    Ok(())
}

/// Builds a patch that turns `base` into `target` using the caller's buffers.
///
/// The returned patch borrows both buffers, so they must outlive it.
pub fn encode<'a>(
    base: &[u8],
    target: &[u8],
    ops: &'a mut [u8],
    literals: &'a mut [u8],
) -> Result<Patch<'a>, Error> {
    let mut op_at = 0;
    let mut lit_at = 0;
    let mut pos = 0;
    while pos < target.len() {
        let run = find_run(base, &target[pos..]);
        if let Some((offset, len)) = run {
            if len >= BLOCK {
                write_op(ops, op_at, COPY, offset, len)?;
                op_at += OP_BYTES;
                pos += len;
                continue;
            }
        }
        // No usable shared run here: gather bytes until the next one starts.
        let literal_start = lit_at;
        let target_start = pos;
        while pos < target.len() {
            if pos > target_start {
                if let Some((_, len)) = find_run(base, &target[pos..]) {
                    if len >= BLOCK {
                        break;
                    }
                }
            }
            if lit_at == literals.len() {
                return Err(Error::LiteralSpace);
            }
            literals[lit_at] = target[pos];
            lit_at += 1;
            pos += 1;
        }
        write_op(ops, op_at, INSERT, literal_start, pos - target_start)?;
        op_at += OP_BYTES;
    }
    Ok(Patch {
        header: Header {
            digest: sha256(target),
            length: target.len(),
        },
        ops: &ops[..op_at],
        literals: &literals[..lit_at],
    })
}

/// Rebuilds the target into `out` and returns the number of bytes written.
pub fn apply(base: &[u8], patch: &Patch<'_>, out: &mut [u8]) -> Result<usize, Error> {
    if out.len() < patch.header.length {
        return Err(Error::Length);
    }
    let mut written = 0;
    let mut at = 0;
    while at < patch.ops.len() {
        if at + OP_BYTES > patch.ops.len() {
            return Err(Error::Truncated);
        }
        let kind = patch.ops[at];
        let offset = u32::from_le_bytes([
            patch.ops[at + 1],
            patch.ops[at + 2],
            patch.ops[at + 3],
            patch.ops[at + 4],
        ]) as usize;
        let len = u16::from_le_bytes([patch.ops[at + 5], patch.ops[at + 6]]) as usize;
        if len == 0 {
            return Err(Error::Truncated);
        }
        let source = match kind {
            COPY => base,
            INSERT => patch.literals,
            _ => return Err(Error::Opcode),
        };
        if offset + len > source.len() {
            return Err(Error::OutOfRange);
        }
        if written + len > patch.header.length {
            return Err(Error::Length);
        }
        out[written..written + len].copy_from_slice(&source[offset..offset + len]);
        written += len;
        at += OP_BYTES;
    }
    if written != patch.header.length {
        return Err(Error::Length);
    }
    Ok(written)
}

/// Applies a patch and refuses the result unless it hashes to the header digest.
pub fn apply_verified(base: &[u8], patch: &Patch<'_>, out: &mut [u8]) -> Result<usize, Error> {
    let written = apply(base, patch, out)?;
    if sha256(&out[..written]) != patch.header.digest {
        return Err(Error::Digest);
    }
    Ok(written)
}

/// Totals for an encoded patch.
pub fn stats(patch: &Patch<'_>) -> Stats {
    let mut stats = Stats {
        ops_bytes: patch.ops.len(),
        literal_bytes: patch.literals.len(),
        ..Stats::default()
    };
    let mut at = 0;
    while at + OP_BYTES <= patch.ops.len() {
        let len = u16::from_le_bytes([patch.ops[at + 5], patch.ops[at + 6]]) as usize;
        match patch.ops[at] {
            COPY => {
                stats.copy_ops += 1;
                stats.copied += len;
            }
            INSERT => {
                stats.insert_ops += 1;
                stats.inserted += len;
            }
            _ => {}
        }
        at += OP_BYTES;
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_buffers_are_one_copy() {
        let base = b"VANTHEOR OTA generation 1 payload bytes";
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(base, base, &mut ops, &mut literals).expect("encode");
        let stats = stats(&patch);
        assert_eq!(stats.copy_ops, 1);
        assert_eq!(stats.insert_ops, 0);
        assert_eq!(stats.copied, base.len());
        let mut out = [0u8; 64];
        assert_eq!(apply_verified(base, &patch, &mut out).unwrap(), base.len());
        assert_eq!(&out[..base.len()], base);
    }

    #[test]
    fn single_changed_byte_becomes_two_copies_and_one_insert() {
        let mut base = [0u8; 64];
        for (index, byte) in base.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let mut target = base;
        target[32] = 0xaa;
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(&base, &target, &mut ops, &mut literals).expect("encode");
        let stats = stats(&patch);
        assert_eq!(stats.copy_ops, 2);
        assert_eq!(stats.insert_ops, 1);
        assert_eq!(stats.inserted, 1);
        assert_eq!(stats.copied, 63);
        let mut out = [0u8; 64];
        apply_verified(&base, &patch, &mut out).expect("apply");
        assert_eq!(out, target);
    }

    #[test]
    fn inserted_prefix_and_suffix_apply_exactly() {
        let base = b"kernel image body with shared content";
        let mut target = [0u8; 96];
        let prefix = b"header: ";
        target[..prefix.len()].copy_from_slice(prefix);
        target[prefix.len()..prefix.len() + base.len()].copy_from_slice(base);
        let tail = b" footer";
        let end = prefix.len() + base.len();
        target[end..end + tail.len()].copy_from_slice(tail);
        let target = &target[..end + tail.len()];
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(base, target, &mut ops, &mut literals).expect("encode");
        let mut out = [0u8; 128];
        apply_verified(base, &patch, &mut out).expect("apply");
        assert_eq!(&out[..target.len()], target);
        assert_eq!(stats(&patch).copy_ops, 1);
    }

    #[test]
    fn empty_target_encodes_no_instructions() {
        let base = b"unchanged";
        let mut ops = [0u8; 16];
        let mut literals = [0u8; 16];
        let patch = encode(base, b"", &mut ops, &mut literals).expect("encode");
        assert!(patch.ops.is_empty());
        let mut out = [0u8; 4];
        assert_eq!(apply_verified(base, &patch, &mut out).unwrap(), 0);
    }

    #[test]
    fn image_like_edit_keeps_most_bytes_as_copies() {
        let mut base = [0u8; 4096];
        for (index, byte) in base.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        let mut target = base;
        target[100] ^= 0xff;
        target[2000..2005].copy_from_slice(b"PATCH");
        let mut ops = [0u8; 512];
        let mut literals = [0u8; 512];
        let patch = encode(&base, &target, &mut ops, &mut literals).expect("encode");
        let stats = stats(&patch);
        assert!(stats.copied + stats.inserted == target.len());
        assert!(stats.copied >= 4000, "copied={}", stats.copied);
        assert!(stats.literal_bytes <= 8, "literals={}", stats.literal_bytes);
        assert!(stats.ops_bytes + stats.literal_bytes < target.len() / 8);
        let mut out = [0u8; 4096];
        apply_verified(&base, &patch, &mut out).expect("apply");
        assert_eq!(out, target);
    }

    #[test]
    fn truncated_stream_is_refused() {
        let base = b"0123456789abcdef";
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(base, base, &mut ops, &mut literals).expect("encode");
        let broken = Patch {
            header: patch.header,
            ops: &patch.ops[..patch.ops.len() - 1],
            literals: patch.literals,
        };
        let mut out = [0u8; 32];
        assert_eq!(apply(base, &broken, &mut out), Err(Error::Truncated));
    }

    #[test]
    fn unknown_opcode_is_refused() {
        let base = b"0123456789abcdef";
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(base, base, &mut ops, &mut literals).expect("encode");
        let mut stream = [0u8; 32];
        let len = patch.ops.len();
        stream[..len].copy_from_slice(patch.ops);
        stream[0] = 9;
        let broken = Patch {
            header: patch.header,
            ops: &stream[..len],
            literals: patch.literals,
        };
        let mut out = [0u8; 32];
        assert_eq!(apply(base, &broken, &mut out), Err(Error::Opcode));
    }

    #[test]
    fn copy_past_the_base_is_refused() {
        let base = b"0123456789abcdef";
        let mut stream = [0u8; OP_BYTES];
        write_op(&mut stream, 0, COPY, 12, 16).expect("op");
        let patch = Patch {
            header: Header {
                digest: sha256(base),
                length: base.len(),
            },
            ops: &stream,
            literals: &[],
        };
        let mut out = [0u8; 32];
        assert_eq!(apply(base, &patch, &mut out), Err(Error::OutOfRange));
    }

    #[test]
    fn digest_mismatch_is_refused() {
        let base = b"base image content";
        let mut target = *b"base image content!";
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(base, &target, &mut ops, &mut literals).expect("encode");
        target[0] ^= 0x20;
        // Applying the patch still rebuilds the signed target, so a wrong digest
        // can only come from a patch that does not describe the real payload.
        let mut forged = Patch {
            header: patch.header,
            ops: patch.ops,
            literals: patch.literals,
        };
        forged.header.digest = sha256(&target);
        let mut out = [0u8; 32];
        assert_eq!(
            apply_verified(base, &forged, &mut out),
            Err(Error::Digest)
        );
    }

    #[test]
    fn short_output_buffer_is_refused() {
        let base = b"0123456789abcdef";
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 64];
        let patch = encode(base, base, &mut ops, &mut literals).expect("encode");
        let mut out = [0u8; 8];
        assert_eq!(apply(base, &patch, &mut out), Err(Error::Length));
        assert_eq!(apply_verified(base, &patch, &mut out), Err(Error::Length));
    }

    #[test]
    fn exhausted_buffers_report_which_one_ran_out() {
        let base = b"0123456789abcdef";
        let mut target = [0u8; 32];
        target[..16].copy_from_slice(base);
        target[16..].copy_from_slice(base);
        let mut ops = [0u8; OP_BYTES];
        let mut literals = [0u8; 64];
        assert_eq!(
            encode(base, &target, &mut ops, &mut literals).err(),
            Some(Error::OpSpace)
        );
        let mut target = [0u8; 40];
        for (index, byte) in target.iter_mut().enumerate() {
            *byte = 0x80 | index as u8;
        }
        let mut ops = [0u8; 64];
        let mut literals = [0u8; 4];
        assert_eq!(
            encode(base, &target, &mut ops, &mut literals).err(),
            Some(Error::LiteralSpace)
        );
    }
}
