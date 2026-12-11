"""Signs or verifies a VANTHEOR release manifest without the build tree.

The signing host only needs this script, the manifest and the Ed25519 seed;
`kernel/build.rs` and the running kernel verify the same construction
(`crates/ed25519` over the raw manifest bytes), so a signature produced here can
be handed to the build host or checked against a shipped public key.

Usage:
    python tools/keys/offline_sign.py sign release_manifest.txt \
        --seed tools/keys/release/release_ed25519.seed --out release_manifest.sig
    python tools/keys/offline_sign.py verify release_manifest.txt release_manifest.sig \
        --public 3f5c...

The LMS (post-quantum) half lives in `crates/pqsign`; `lms-sign` and
`lms-verify` drive the `vantheor-lms-sign` helper that wraps the very same
verifier the kernel runs, so the release host never reimplements RFC 8554.
"""

from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import subprocess
import sys

try:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import ed25519
except ImportError as error:  # pragma: no cover - dependency is required
    raise SystemExit(
        "offline signing needs the cryptography package: pip install cryptography"
    ) from error

SEED_BYTES = 32


def read_seed(path: Path) -> bytes:
    for line in path.read_text(encoding="ascii").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        seed = bytes.fromhex(line)
        if len(seed) != SEED_BYTES:
            raise SystemExit(f"{path} does not hold a {SEED_BYTES}-byte Ed25519 seed")
        return seed
    raise SystemExit(f"{path} has no seed line")


def read_public(spec: str) -> bytes:
    candidate = Path(spec)
    if candidate.is_file():
        for line in candidate.read_text(encoding="ascii").splitlines():
            line = line.strip()
            if line and not line.startswith("#"):
                return bytes.fromhex(line)
        raise SystemExit(f"{candidate} has no public key line")
    key = bytes.fromhex(spec)
    if len(key) != 32:
        raise SystemExit("a public key is the raw 32-byte Ed25519 encoding")
    return key


def public_of(seed: bytes) -> bytes:
    key = ed25519.Ed25519PrivateKey.from_private_bytes(seed)
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )


def sign(manifest: Path, seed_path: Path, out: Path, expected: str | None) -> int:
    seed = read_seed(seed_path)
    public = public_of(seed)
    if expected is not None and read_public(expected) != public:
        raise SystemExit("the seed does not match the pinned public key")
    message = manifest.read_bytes()
    signature = ed25519.Ed25519PrivateKey.from_private_bytes(seed).sign(message)
    out.write_text(
        "# VANTHEOR offline release manifest signature.\n"
        f"# sha256={hashlib.sha256(message).hexdigest()}\n"
        f"# public={public.hex()}\n"
        "# pq=not-signed-here (crates/pqsign produces the LMS half)\n"
        f"{signature.hex()}\n",
        encoding="ascii",
    )
    print(
        f"VANTHEOR offline: signed manifest={manifest} bytes={len(message)} "
        f"sha256={hashlib.sha256(message).hexdigest()[:16]} public={public.hex()[:16]} "
        f"signature={out}",
        flush=True,
    )
    return 0


def verify(manifest: Path, signature_path: Path, expected: str | None) -> int:
    message = manifest.read_bytes()
    signature: bytes | None = None
    public: bytes | None = None
    for line in signature_path.read_text(encoding="ascii").splitlines():
        line = line.strip()
        if line.startswith("# public="):
            public = bytes.fromhex(line.split("=", 1)[1])
        elif line and not line.startswith("#"):
            signature = bytes.fromhex(line)
    if signature is None or len(signature) != 64:
        raise SystemExit(f"{signature_path} has no 64-byte signature line")
    if expected is not None:
        pinned = read_public(expected)
        if public is not None and public != pinned:
            raise SystemExit("the signature file names a different public key")
        public = pinned
    if public is None:
        raise SystemExit("no public key: pass --public or use a signature file that names one")
    key = ed25519.Ed25519PublicKey.from_public_bytes(public)
    key.verify(signature, message)
    print(
        f"VANTHEOR offline: verified manifest={manifest} bytes={len(message)} "
        f"public={public.hex()[:16]} status=ok",
        flush=True,
    )
    return 0


def lms_helper(spec: str | None) -> Path:
    """Locates the Rust helper that owns the LMS half of the hybrid suite."""
    if spec:
        helper = Path(spec)
        if not helper.is_file():
            raise SystemExit(f"{helper} is not an executable")
        return helper
    root = Path(__file__).resolve().parents[2]
    for name in ("vantheor-lms-sign.exe", "vantheor-lms-sign"):
        candidate = root / "target" / "release" / name
        if candidate.is_file():
            return candidate
    raise SystemExit(
        "build the helper first: cargo build --release -p vantheor-pqsign "
        "--features signer --bin vantheor-lms-sign"
    )


def lms_sign(manifest: Path, seed: Path, out: Path, helper: str | None) -> int:
    message = manifest.read_bytes()
    completed = subprocess.run(
        [str(lms_helper(helper)), "sign", "--seed-file", str(seed),
         "--message", str(manifest), "--out", str(out)],
        check=False,
    )
    if completed.returncode != 0:
        return completed.returncode
    print(
        f"VANTHEOR offline: signed lms manifest={manifest} bytes={len(message)} "
        f"sha256={hashlib.sha256(message).hexdigest()[:16]} signature={out}",
        flush=True,
    )
    return 0


def lms_verify(manifest: Path, signature: Path, helper: str | None) -> int:
    completed = subprocess.run(
        [str(lms_helper(helper)), "verify", "--message", str(manifest),
         "--signature", str(signature)],
        check=False,
    )
    return completed.returncode


def main() -> int:
    parser = argparse.ArgumentParser(description="Offline VANTHEOR manifest signer.")
    commands = parser.add_subparsers(dest="command", required=True)
    signing = commands.add_parser("sign")
    signing.add_argument("manifest", type=Path)
    signing.add_argument("--seed", type=Path, default=Path(__file__).resolve().parent
                         / "release" / "release_ed25519.seed")
    signing.add_argument("--out", type=Path, default=None)
    signing.add_argument("--public", default=None,
                         help="public key file or hex the seed must match")
    checking = commands.add_parser("verify")
    checking.add_argument("manifest", type=Path)
    checking.add_argument("signature", type=Path)
    checking.add_argument("--public", default=None)
    signing_lms = commands.add_parser("lms-sign")
    signing_lms.add_argument("manifest", type=Path)
    signing_lms.add_argument("--seed", type=Path, default=Path(__file__).resolve().parent
                             / "release" / "release_lms.seed")
    signing_lms.add_argument("--out", type=Path, default=None)
    signing_lms.add_argument("--helper", default=None)
    checking_lms = commands.add_parser("lms-verify")
    checking_lms.add_argument("manifest", type=Path)
    checking_lms.add_argument("signature", type=Path)
    checking_lms.add_argument("--helper", default=None)
    options = parser.parse_args()
    if options.command == "sign":
        out = options.out or options.manifest.with_suffix(
            options.manifest.suffix + ".sig"
        )
        return sign(options.manifest, options.seed, out, options.public)
    if options.command == "lms-sign":
        out = options.out or options.manifest.with_suffix(
            options.manifest.suffix + ".lms.sig"
        )
        return lms_sign(options.manifest, options.seed, out, options.helper)
    if options.command == "lms-verify":
        return lms_verify(options.manifest, options.signature, options.helper)
    return verify(options.manifest, options.signature, options.public)


if __name__ == "__main__":
    sys.exit(main())
