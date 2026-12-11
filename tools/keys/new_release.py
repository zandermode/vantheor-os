"""Generates the production release key pair and retires the one it replaces.

`kernel/build.rs` prefers `tools/keys/release/release_ed25519.seed` plus
`release_root_lms.seed`; when either is absent it falls back to the checked-in
development seeds and prints a `cargo:warning`. This script is the supported way
to create the production pair: both seeds come from the operating system entropy
source, and the matching public halves are written next to them.

The private halves are never meant to be committed (`.gitignore` excludes
`tools/keys/release/*.seed`); the public halves are, because they are the anchor
an offline verifier pins a release against. `--rotate` moves the current pair
into `tools/keys/release/archive/<utc stamp>/` before generating a new one, so a
signing key is never overwritten in place.

Deriving the public halves here repeats the construction of
`crates/ed25519` and `crates/pqsign/src/signer.rs`. That duplication is checked,
not trusted: `kernel/build.rs` re-derives both keys from the seeds and refuses
to build when the checked-in public file disagrees, so a drift between the two
implementations breaks the build instead of producing an unverifiable image.
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import sys
import time

KEYS = Path(__file__).resolve().parent
RELEASE = KEYS / "release"
ARCHIVE = RELEASE / "archive"
SEED_BYTES = 32

# `LMOTS_SHA256_N32_W8` / `LMS_SHA256_M32_H5`, the parameter set pinned in
# `crates/pqsign/src/lib.rs`.
LMS_TYPE = 5
LMS_TREE_HEIGHT = 5
LMS_WINTERNITZ_ELEMENTS = 34
LMS_CHAIN_STEPS = 255
LMS_LEAF_TAG = b"\x82\x82"
LMS_INTERIOR_TAG = b"\x83\x83"
LMS_PUBLIC_TAG = b"\x80\x80"

ED25519_SEED = RELEASE / "release_ed25519.seed"
ED25519_PUBLIC = RELEASE / "release_ed25519.pub"
LMS_SEED = RELEASE / "release_root_lms.seed"
LMS_PUBLIC = RELEASE / "release_root_lms.pub"


def digest(*parts: bytes) -> bytes:
    state = hashlib.sha256()
    for part in parts:
        state.update(part)
    return state.digest()


def ed25519_public(seed: bytes) -> bytes:
    """Public half of an Ed25519 seed, as the raw 32-byte encoding the kernel pins."""
    try:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric import ed25519
    except ImportError as error:  # pragma: no cover - dependency is required
        raise SystemExit(
            "generating release keys needs the cryptography package: pip install cryptography"
        ) from error
    key = ed25519.Ed25519PrivateKey.from_private_bytes(seed)
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )


def lms_public(seed: bytes) -> bytes:
    """`u32str(type) || I || T[1]` for the Merkle tree derived from `seed`."""
    secret = digest(b"vantheor-lms-secret/1", seed)
    identifier = digest(b"vantheor-lms-identifier/1", seed)[:16]

    def private_element(q: int, index: int) -> bytes:
        return digest(identifier, q.to_bytes(4, "big"), index.to_bytes(2, "big"), b"\xff", secret)

    def chain(q: int, index: int, value: bytes) -> bytes:
        for step in range(LMS_CHAIN_STEPS):
            value = digest(
                identifier, q.to_bytes(4, "big"), index.to_bytes(2, "big"), bytes([step]), value
            )
        return value

    def leaf(q: int) -> bytes:
        elements = [chain(q, index, private_element(q, index))
                    for index in range(LMS_WINTERNITZ_ELEMENTS)]
        return digest(identifier, q.to_bytes(4, "big"), LMS_PUBLIC_TAG, *elements)

    leaves = 1 << LMS_TREE_HEIGHT
    nodes = {
        leaves + q: digest(identifier, (leaves + q).to_bytes(4, "big"), LMS_LEAF_TAG, leaf(q))
        for q in range(leaves)
    }
    for node in range(leaves - 1, 0, -1):
        nodes[node] = digest(
            identifier,
            node.to_bytes(4, "big"),
            LMS_INTERIOR_TAG,
            nodes[2 * node],
            nodes[2 * node + 1],
        )
    return LMS_TYPE.to_bytes(4, "big") + identifier + nodes[1]


def write_seed(path: Path, seed: bytes, header: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(header + seed.hex() + "\n", encoding="ascii")
    try:
        path.chmod(0o600)
    except OSError:  # Windows has no POSIX mode bits; the ignore rule still applies.
        pass


def write_public(path: Path, key: bytes, header: str) -> None:
    path.write_text(header + key.hex() + "\n", encoding="ascii")


def read_public(path: Path) -> bytes:
    for line in path.read_text(encoding="ascii").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            return bytes.fromhex(line)
    raise SystemExit(f"{path} has no public key line")


def archive_current() -> None:
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    target = ARCHIVE / stamp
    suffix = 1
    while target.exists():
        target = ARCHIVE / f"{stamp}-{suffix}"
        suffix += 1
    target.mkdir(parents=True)
    for path in (ED25519_SEED, LMS_SEED, ED25519_PUBLIC, LMS_PUBLIC):
        if path.exists():
            path.replace(target / path.name)
    print(f"VANTHEOR keys: archived the previous pair under {target}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate the VANTHEOR release key pair.")
    parser.add_argument(
        "--rotate",
        action="store_true",
        help="archive the current pair before generating a new one",
    )
    options = parser.parse_args()

    if any(path.exists() for path in (ED25519_SEED, LMS_SEED, ED25519_PUBLIC, LMS_PUBLIC)):
        if not options.rotate:
            raise SystemExit(
                f"{RELEASE} already holds a release key pair; pass --rotate to archive it first"
            )
        archive_current()

    ed25519_seed = os.urandom(SEED_BYTES)
    root_seed = os.urandom(SEED_BYTES)
    write_seed(
        ED25519_SEED,
        ed25519_seed,
        "# VANTHEOR production release Ed25519 seed.\n"
        "# Private key material: never commit or copy this file off the build host.\n"
        "# Rotation: run tools/keys/new_release.py --rotate, then rebuild the image\n"
        "# so the new public half is embedded and the old one is retired.\n",
    )
    write_seed(
        LMS_SEED,
        root_seed,
        "# VANTHEOR production LMS (post-quantum) root seed.\n"
        "# Private key material: it issues the release signer certificate, so it\n"
        "# signs at most one certificate per build and must be rotated together\n"
        "# with release_ed25519.seed.\n",
    )
    ed25519_key = ed25519_public(ed25519_seed)
    root_key = lms_public(root_seed)
    write_public(
        ED25519_PUBLIC,
        ed25519_key,
        "# Public half of release_ed25519.seed, checked against the seed by kernel/build.rs.\n"
        "# This is the trust anchor an offline verifier pins; it is safe to commit.\n",
    )
    write_public(
        LMS_PUBLIC,
        root_key,
        "# Public half of release_root_lms.seed: u32str(LMS_SHA256_M32_H5) || I || T[1].\n"
        "# Checked against the seed by kernel/build.rs and printed at boot as root=<prefix>.\n",
    )

    # Re-read what landed on disk: a truncated or reformatted key file must fail
    # here rather than at the next build.
    if read_public(ED25519_PUBLIC) != ed25519_key or read_public(LMS_PUBLIC) != root_key:
        raise SystemExit("a written public key does not match the seed it was derived from")
    print(
        f"VANTHEOR keys: source=production ed25519={ed25519_key[:8].hex()} "
        f"root={hashlib.sha256(root_key).digest()[:8].hex()} directory={RELEASE}",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
