"""One-shot TLS 1.3 server used by the TLS acceptance tests.

Two consumers drive this script: the host test of the TLS client
(`crates/tls/src/lib.rs`) and the QEMU boot check (`tools/vantheor.py`). Both
need the same peer, so the peer lives here instead of being duplicated.

The server signs a two-level chain with `cryptography`: a development root from
`tools/keys/dev_tls_ca.seed` and a `vantheor.local` leaf, both Ed25519. The
kernel embeds only the public half of the seed, so the guest validates the
signatures for real. The server binds `127.0.0.1` (an ephemeral port unless
`--port` is given), prints `PORT=<n>` and the anchor key, then serves exactly one
connection: it records the plaintext request and answers with a fixed HTTP
response. TLS 1.3 is the minimum version, so the guest's single-suite
ClientHello can only be answered with `TLS_CHACHA20_POLY1305_SHA256`.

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


def ensure_certificate(path: pathlib.Path) -> tuple[pathlib.Path, bytes]:
    """Writes the leaf, its chain and the root, and returns the key path.

    Both certificates are Ed25519 and the chain is leaf-first, which is what
    `ssl.load_cert_chain` sends on the wire. The root's public key is returned so
    the caller can print the anchor the guest validates against.
    """
    from cryptography import x509
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import ed25519
    from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

    path = pathlib.Path(path)
    key_path = path.with_suffix(".key")
    ca_path = path.with_name("tls-ca.pem")
    path.parent.mkdir(parents=True, exist_ok=True)

    ca_key = ed25519.Ed25519PrivateKey.from_private_bytes(read_seed(CA_SEED))
    ca_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "VANTHEOR Development TLS CA")])
    leaf_key = ed25519.Ed25519PrivateKey.generate()
    leaf_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, LEAF_NAME)])
    now = datetime.datetime.now(datetime.timezone.utc)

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
        .sign(ca_key, None)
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
        .sign(ca_key, None)
    )

    pem = serialization.Encoding.PEM
    path.write_bytes(leaf.public_bytes(pem) + ca.public_bytes(pem))
    ca_path.write_bytes(ca.public_bytes(pem))
    key_path.write_bytes(leaf_key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    ))
    return key_path, ca_key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw)


def serve(args: argparse.Namespace) -> int:
    certificate = pathlib.Path(args.cert)
    key_path, anchor = ensure_certificate(certificate)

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
        print(f"ANCHOR={anchor.hex()}", flush=True)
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
    args = parser.parse_args()
    try:
        return serve(args)
    except (OSError, ssl.SSLError, ValueError) as error:
        print(f"ERROR={error}", file=sys.stderr, flush=True)
        traceback.print_exc()
        return 1


if __name__ == "__main__":
    sys.exit(main())
