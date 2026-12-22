"""One-shot TLS 1.3 server used by the TLS acceptance tests.

Two consumers drive this script: the host test of the TLS client
(`crates/tls/src/lib.rs`) and the QEMU boot check (`tools/vantheor.py`). Both
need the same peer, so the peer lives here instead of being duplicated.

The server signs a two-level chain with `cryptography`: a development root from
`tools/keys/dev_tls_ca.seed` and a `vantheor.local` leaf, both Ed25519. The
kernel embeds only the public half of the seed, so the guest validates the
signatures for real. The server binds `127.0.0.1` (an ephemeral port unless
`--port` is given), prints `PORT=<n>`, the anchor key and the root's subject
name, then serves exactly one connection: it records the plaintext request and
answers with a fixed HTTP response. TLS 1.3 is the minimum version, so the
guest's single-suite ClientHello can only be answered with
`TLS_CHACHA20_POLY1305_SHA256`.

Exit status is 0 when the connection was served, 1 on a setup or handshake
error; the reason is printed on stderr.
"""

from __future__ import annotations

import argparse
import datetime
import pathlib
import socket
import ssl
import sys
import traceback

DEFAULT_RESPONSE = b"HTTP/1.0 200 OK\r\nContent-Length: 12\r\n\r\nVANTHEOR-TLS"

KEYS = pathlib.Path(__file__).resolve().parent / "keys"
CA_SEED = KEYS / "dev_tls_ca.seed"
LEAF_NAME = "vantheor.local"


def read_seed(path: pathlib.Path) -> bytes:
    """Returns the first non-comment line of a seed file, decoded from hex."""
    for line in path.read_text(encoding="ascii").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            return bytes.fromhex(line)
    raise ValueError(f"{path} has no seed line")


def ensure_certificate(path: pathlib.Path, key_type: str = "ed25519") -> tuple[pathlib.Path, str, str]:
    """Writes the leaf, its chain and the root, and returns the key path.

    The chain is leaf-first, which is what `ssl.load_cert_chain` sends on the
    wire. `key_type` selects the key and signature algorithm used by both the
    development CA and the leaf: `ed25519` (derived from the checked-in seed),
    `rsa` (2048-bit, PKCS#1 v1.5) or `ecdsa` (P-256, SHA-256). RSA and ECDSA
    roots are generated per run, so their public half and subject name are
    returned for the caller to print and the test to pin.
    """
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec, ed25519, rsa
    from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

    path = pathlib.Path(path)
    key_path = path.with_suffix(".key")
    ca_path = path.with_name("tls-ca.pem")
    path.parent.mkdir(parents=True, exist_ok=True)

    if key_type == "ed25519":
        ca_key = ed25519.Ed25519PrivateKey.from_private_bytes(read_seed(CA_SEED))
        leaf_key = ed25519.Ed25519PrivateKey.generate()
    elif key_type == "rsa":
        ca_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        leaf_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    elif key_type == "ecdsa":
        ca_key = ec.generate_private_key(ec.SECP256R1())
        leaf_key = ec.generate_private_key(ec.SECP256R1())
    else:
        raise ValueError(f"unsupported key type {key_type}")

    ca_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "VANTHEOR Development TLS CA")])
    leaf_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, LEAF_NAME)])
    now = datetime.datetime.now(datetime.timezone.utc)
    signature_hash = None if key_type == "ed25519" else hashes.SHA256()

    ca = (
        x509.CertificateBuilder()
        .subject_name(ca_name)
        .issuer_name(ca_name)
        .public_key(ca_key.public_key())
        .serial_number(0x5641_0001)
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(days=3650))
        .add_extension(x509.BasicConstraints(ca=True, path_length=1), critical=True)
        .add_extension(
            x509.KeyUsage(
                digital_signature=True, content_commitment=False, key_encipherment=False,
                data_encipherment=False, key_agreement=False, key_cert_sign=True,
                crl_sign=True, encipher_only=False, decipher_only=False),
            critical=True,
        )
        .sign(ca_key, signature_hash)
    )
    leaf = (
        x509.CertificateBuilder()
        .subject_name(leaf_name)
        .issuer_name(ca_name)
        .public_key(leaf_key.public_key())
        .serial_number(0x5641_0002)
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(days=1))
        .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
        .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
        .add_extension(x509.SubjectAlternativeName([x509.DNSName(LEAF_NAME)]), critical=False)
        .sign(ca_key, signature_hash)
    )

    pem = serialization.Encoding.PEM
    path.write_bytes(leaf.public_bytes(pem) + ca.public_bytes(pem))
    ca_path.write_bytes(ca.public_bytes(pem))
    key_path.write_bytes(leaf_key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    ))
    if key_type == "ed25519":
        anchor = "ANCHOR=" + ca_key.public_key().public_bytes(
            serialization.Encoding.Raw, serialization.PublicFormat.Raw).hex()
    elif key_type == "rsa":
        numbers = ca_key.public_key().public_numbers()
        anchor = f"ANCHOR-RSA={numbers.n:x}:{numbers.e:x}"
    else:
        anchor = "ANCHOR-ECDSA=" + ca_key.public_key().public_bytes(
            serialization.Encoding.X962,
            serialization.PublicFormat.UncompressedPoint).hex()
    # `Name.public_bytes()` includes the outer SEQUENCE header; a certificate
    # repeats only its contents in `issuer`, which is what the root entry holds.
    subject = ca.subject.public_bytes()
    header = 2 + (subject[1] & 0x7F) if subject[1] & 0x80 else 2
    return key_path, anchor, subject[header:].hex()


def serve(args: argparse.Namespace) -> int:
    certificate = pathlib.Path(args.cert)
    key_path, anchor, subject = ensure_certificate(certificate, args.key)

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.load_cert_chain(certfile=str(certificate), keyfile=str(key_path))

    response = args.response.encode("ascii").decode("unicode_escape").encode("latin-1")
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", args.port))
        listener.listen(1)
        listener.settimeout(args.timeout)
        print(f"PORT={listener.getsockname()[1]}", flush=True)
        print(anchor, flush=True)
        print("SUBJECT=" + subject, flush=True)
        connection, _ = listener.accept()
        with context.wrap_socket(connection, server_side=True) as tls:
            print(f"CIPHER={tls.cipher()[0]} VERSION={tls.version()}", flush=True)
            tls.settimeout(args.timeout)
            received = b""
            while b"\r\n\r\n" not in received and len(received) < 4096:
                chunk = tls.recv(1024)
                if not chunk:
                    break
                received += chunk
            print(f"REQUEST={received!r}", flush=True)
            if args.request:
                pathlib.Path(args.request).write_bytes(received)
            tls.sendall(response)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=0,
                        help="bind port; 0 asks the operating system for a free one")
    parser.add_argument("--cert", default="build/tmp/tls-cert.pem",
                        help="certificate path; the key is written next to it")
    parser.add_argument("--response", default=DEFAULT_RESPONSE.decode("ascii"),
                        help="body sent to the client; escape sequences are honoured")
    parser.add_argument("--request", default="",
                        help="optional file that receives the plaintext request")
    parser.add_argument("--timeout", type=float, default=30.0,
                        help="seconds to wait for the connection and each read")
    parser.add_argument("--key", default="ed25519", choices=("ed25519", "rsa", "ecdsa"),
                        help="key and signature algorithm of the development chain")
    args = parser.parse_args()
    try:
        return serve(args)
    except (OSError, ssl.SSLError, ValueError) as error:
        print(f"ERROR={error}", file=sys.stderr, flush=True)
        traceback.print_exc()
        return 1


if __name__ == "__main__":
    sys.exit(main())
