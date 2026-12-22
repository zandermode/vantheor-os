"""Generate `crates/x509/src/roots.rs` from the Mozilla CA bundle.

The browser authenticates HTTPS servers against the public keys of the
certificate authorities in the Mozilla store. Keeping the store as source code
means the kernel image carries exactly the anchors it trusts, with no runtime
parsing of PEM files and no allocation.

Each anchor is emitted as its subject name (DER, exactly the bytes a child
certificate repeats in its `issuer` field) plus its public key. Only keys the
TLS client can verify with are kept: RSA up to 4096 bits, P-256, P-384 and
Ed25519. Roots on other curves (P-521) are counted and reported, not silently
dropped.

Usage: python tools/gen_roots.py [path/to/cacert.pem]
"""

import sys
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, rsa

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "crates" / "x509" / "src" / "roots.rs"


def tlv(data, at):
    """Return (tag, header_start, body_start, body_end) of the TLV at `at`."""
    start = at
    tag = data[at]
    length = data[at + 1]
    at += 2
    if length & 0x80:
        extra = length & 0x7F
        length = int.from_bytes(data[at:at + extra], "big")
        at += extra
    return tag, start, at, at + length


def certificate_subject(der):
    """The DER contents of the certificate's `subject`, header excluded."""
    tag, _, body, _ = tlv(der, 0)
    assert tag == 0x30, "certificate is not a SEQUENCE"
    tag, _, body, _ = tlv(der, body)
    assert tag == 0x30, "tbsCertificate is not a SEQUENCE"
    at = body
    tag, _, _, end = tlv(der, at)
    if tag == 0xA0:  # [0] EXPLICIT version
        tag, _, _, end = tlv(der, end)
    assert tag == 0x02, "serial is not an INTEGER"
    at = end
    # signature algorithm, issuer and validity, then the subject.
    for _ in range(3):
        tag, _, _, end = tlv(der, at)
        at = end
    tag, _, body_start, end = tlv(der, at)
    assert tag == 0x30, "subject is not a SEQUENCE"
    return der[body_start:end]


def bytes_literal(data, indent):
    """A Rust byte-slice literal, sixteen bytes per line."""
    lines = []
    for offset in range(0, len(data), 16):
        chunk = data[offset:offset + 16]
        lines.append(" " * indent + ", ".join("0x%02x" % byte for byte in chunk) + ",")
    return "&[\n" + "\n".join(lines) + "\n" + " " * (indent - 4) + "]"


def rust_string(text):
    cleaned = "".join(ch if 32 <= ord(ch) < 127 else " " for ch in text)
    return '"' + cleaned.replace("\\", "\\\\").replace('"', '\\"') + '"'


def public_key(certificate):
    """The `RootKey` literal for this certificate's key, or a reason to skip."""
    key = certificate.public_key()
    numbers = getattr(key, "public_numbers", lambda: None)()
    if isinstance(key, rsa.RSAPublicKey):
        modulus = numbers.n.to_bytes((numbers.n.bit_length() + 7) // 8, "big")
        exponent = numbers.e.to_bytes((numbers.e.bit_length() + 7) // 8, "big")
        if len(modulus) > 512:
            return None, "rsa-key-too-large"
        if len(exponent) > 8:
            return None, "rsa-exponent-too-large"
        literal = (
            "RootKey::Rsa {\n"
            "            modulus: " + bytes_literal(modulus, 16) + ",\n"
            "            exponent: " + bytes_literal(exponent, 16) + ",\n"
            "        }"
        )
        return literal, None
    if isinstance(key, ec.EllipticCurvePublicKey):
        curve = key.curve.name
        size = {"secp256r1": 32, "secp384r1": 48}.get(curve)
        if size is None:
            return None, "curve-" + curve
        point = b"\x04" + numbers.x.to_bytes(size, "big") + numbers.y.to_bytes(size, "big")
        variant = "P256" if size == 32 else "P384"
        return "RootKey::" + variant + "(" + bytes_literal(point, 16) + ")", None
    if isinstance(key, ed25519.Ed25519PublicKey):
        raw = key.public_bytes(
            encoding=serialization.Encoding.Raw,
            format=serialization.PublicFormat.Raw,
        )
        return "RootKey::Ed25519(" + bytes_literal(raw, 16) + ")", None
    return None, type(key).__name__


def main(argv):
    if len(argv) > 1:
        bundle = Path(argv[1])
    else:
        import certifi

        bundle = Path(certifi.where())
    pem = bundle.read_bytes()

    entries = []
    skipped = {}
    for block in pem.split(b"-----END CERTIFICATE-----"):
        marker = b"-----BEGIN CERTIFICATE-----"
        if marker not in block:
            continue
        body = block.split(marker, 1)[1]
        text = b"-----BEGIN CERTIFICATE-----" + body + b"-----END CERTIFICATE-----\n"
        try:
            certificate = x509.load_pem_x509_certificate(text)
        except ValueError:
            continue
        der = certificate.public_bytes(serialization.Encoding.DER)
        key, reason = public_key(certificate)
        if key is None:
            skipped[reason] = skipped.get(reason, 0) + 1
            continue
        name = certificate.subject.rfc4514_string()
        entries.append((name, certificate_subject(der), key))

    entries.sort(key=lambda entry: entry[0])
    with OUTPUT.open("w", encoding="utf-8", newline="\n") as out:
        out.write(
            "// SPDX-License-Identifier: MPL-2.0\n"
            "// @generated by `tools/gen_roots.py` from the Mozilla CA bundle;\n"
            "// regenerate instead of editing.\n"
            "//!\n"
            "//! The trust anchors HTTPS uses: each certificate authority's subject\n"
            "//! name and public key, taken from the Mozilla store as shipped in\n"
            "//! `certifi`. A root vouches only for a certificate whose `issuer` field\n"
            "//! repeats that subject byte for byte, so a chain is matched by name and\n"
            "//! one signature is checked, not every key in the store.\n"
            "//!\n"
            "//! Keys the TLS client cannot verify with are absent: P-521 roots and\n"
            "//! RSA keys above 4096 bits are skipped by the generator, which prints\n"
            "//! what it dropped.\n"
            "\n"
            "use super::{Root, RootKey};\n"
            "\n"
            "/// Every trusted certificate authority, ordered by subject name.\n"
            "pub static ROOTS: &[Root] = &[\n"
        )
        for name, subject, key in entries:
            out.write("    Root {\n")
            out.write("        name: " + rust_string(name) + ",\n")
            out.write("        subject: " + bytes_literal(subject, 12) + ",\n")
            out.write("        key: " + key + ",\n")
            out.write("    },\n")
        out.write("];\n")

    print("roots=%d written=%s" % (len(entries), OUTPUT))
    for reason, count in sorted(skipped.items()):
        print("skipped=%s count=%d" % (reason, count))


if __name__ == "__main__":
    main(sys.argv)
