#!/usr/bin/env python3
"""Builds Secure Boot test media: code-signing certificate, signed loader and key ESPs.

The loader enrolls `KEK.AUT`/`DB.AUT`/`PK.AUT` from `\\VANTHEOR\\` while the
firmware is in Setup Mode (FAT 8.3 limits the extension to three characters).
Each `.AUT` file is the full
`EFI_VARIABLE_AUTHENTICATION_2` descriptor plus the `EFI_SIGNATURE_LIST` payload
that `SetVariable` expects for a time-based authenticated variable. KEK and db
only need the descriptor header in Setup Mode; OVMF's secure build additionally
requires PK to carry a self-signed PKCS#7 over
`(VariableName, VendorGuid, Attributes, TimeStamp, Payload)`.

Loader signing uses the Windows Authenticode tooling
(`New-SelfSignedCertificate` + `Set-AuthenticodeSignature`), which embeds a
SHA-256 PKCS#7 signature in the PE certificate table that OVMF verifies against
the enrolled `db` certificate. The host reports `UnknownError` only because the
self-signed root is not in the Windows trust store; the certificate table is
still embedded and OVMF trusts the same DER certificate through `db`.
"""

import argparse
import struct
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
from image import write_image  # noqa: E402

BUILD = ROOT / "build"

# EFI_TIME 2026-12-22 00:00:00 with zero padding/timezone fields.
EFI_TIME = struct.pack("<HBBBBBBIhBB", 2026, 12, 22, 0, 0, 0, 0, 0, 0, 0, 0)
PKCS7_GUID = struct.pack("<IHH8s", 0x4aaf_d29d, 0x68df, 0x49ee,
                         bytes([0x8a, 0xa9, 0x34, 0x7d, 0x37, 0x56, 0x65, 0xa7]))
X509_GUID = struct.pack("<IHH8s", 0xa5c0_59a1, 0x94e4, 0x4aa7,
                        bytes([0x87, 0xb5, 0xab, 0x15, 0x5c, 0x2b, 0xf0, 0x72]))
GLOBAL_GUID = struct.pack("<IHH8s", 0x8be4_df61, 0x93ca, 0x11d2,
                          bytes([0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c]))
ENROLL_ATTRIBUTES = 0x27  # NV | BS | RT | TIME_BASED_AUTHENTICATED_WRITE_ACCESS
PFX_PASSWORD = "vantheor"


def signature_list(cert: bytes) -> bytes:
    signature_size = 16 + len(cert)
    return (X509_GUID + struct.pack("<III", 28 + signature_size, 0, signature_size)
            + bytes(16) + cert)


def auth_blob(payload: bytes, pkcs7: bytes | None = None) -> bytes:
    cert_data = pkcs7 or b""
    header = EFI_TIME + struct.pack("<IHH", 24 + len(cert_data), 0x0200, 0x0EF1) + PKCS7_GUID
    return header + cert_data + payload


def powershell(script: str) -> str:
    result = subprocess.run(
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
        capture_output=True, text=True,
    )
    if result.returncode != 0:
        raise RuntimeError(f"powershell failed: {result.stdout}\n{result.stderr}")
    return result.stdout


def prepare(workdir: Path, loader: bytes, kernel: bytes) -> dict[str, Path]:
    workdir.mkdir(parents=True, exist_ok=True)
    unsigned = workdir / "BOOTX64-unsigned.efi"
    signed = workdir / "BOOTX64-signed.efi"
    certificate = workdir / "VANTHEOR-SecureBoot.cer"
    pfx = workdir / "VANTHEOR-SecureBoot.pfx"
    new_data_path = workdir / "pk-newdata.bin"
    pkcs7_path = workdir / "pk-signature.der"
    unsigned.write_bytes(loader)
    script = f"""
$ErrorActionPreference = 'Stop'
if (-not (Get-PSDrive -Name Cert -ErrorAction SilentlyContinue)) {{
  Import-Module (Join-Path $PSHOME 'Modules/Microsoft.PowerShell.Security/Microsoft.PowerShell.Security.psd1')
}}
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=VANTHEOR Secure Boot' `
  -CertStoreLocation 'Cert:\\CurrentUser\\My' -KeyExportPolicy Exportable `
  -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 -NotAfter (Get-Date).AddYears(10)
try {{
  Export-Certificate -Cert $cert -FilePath '{certificate}' -Type CERT | Out-Null
  $password = ConvertTo-SecureString -String '{PFX_PASSWORD}' -AsPlainText -Force
  Export-PfxCertificate -Cert $cert -FilePath '{pfx}' -Password $password | Out-Null
  Copy-Item -LiteralPath '{unsigned}' -Destination '{signed}' -Force
  $signed = Set-AuthenticodeSignature -FilePath '{signed}' -Certificate $cert -HashAlgorithm SHA256
  if ($null -eq $signed.SignerCertificate) {{ throw "sign failed: $($signed.StatusMessage)" }}
  $check = Get-AuthenticodeSignature -FilePath '{signed}'
  if ($null -eq $check.SignerCertificate) {{ throw "verify failed: $($check.StatusMessage)" }}
  Write-Output "$($cert.Thumbprint) $($check.Status)"
}} finally {{
  Remove-Item -LiteralPath "Cert:\\CurrentUser\\My\\$($cert.Thumbprint)" -ErrorAction SilentlyContinue
}}
"""
    powershell(script)
    cert = certificate.read_bytes()
    payload_list = signature_list(cert)
    # PKCS#7 content for PK: VariableName + VendorGuid + Attributes + TimeStamp + Payload.
    new_data_path.write_bytes(
        "PK".encode("utf-16-le") + GLOBAL_GUID
        + struct.pack("<I", ENROLL_ATTRIBUTES) + EFI_TIME + payload_list)
    sign_pk = f"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Security
$flags = [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::Exportable `
  -bor [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::UserKeySet
$cert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2(
  '{pfx}', '{PFX_PASSWORD}', $flags)
if (-not $cert.HasPrivateKey) {{ throw 'PFX has no private key' }}
$content = [System.IO.File]::ReadAllBytes('{new_data_path}')
$contentInfo = [System.Security.Cryptography.Pkcs.ContentInfo]::new($content)
$cms = [System.Security.Cryptography.Pkcs.SignedCms]::new($contentInfo, $true)
$signer = New-Object System.Security.Cryptography.Pkcs.CmsSigner($cert)
$signer.DigestAlgorithm = New-Object System.Security.Cryptography.Oid('2.16.840.1.101.3.4.2.1')
$signer.IncludeOption = [System.Security.Cryptography.X509Certificates.X509IncludeOption]::EndCertOnly
$cms.ComputeSignature($signer)
[System.IO.File]::WriteAllBytes('{pkcs7_path}', $cms.Encode())
"""
    powershell(sign_pk)
    pfx.unlink(missing_ok=True)
    pkcs7 = pkcs7_path.read_bytes()
    signed_loader = signed.read_bytes()
    enroll_image = workdir / "vantheor-enroll.img"
    signed_image = workdir / "vantheor-signed.img"
    unsigned_image = workdir / "vantheor-unsigned.img"
    # FAT 8.3 names keep three-character extensions, so the ESP files end in .AUT.
    keys = {
        "KEK.AUT": auth_blob(payload_list),
        "DB.AUT": auth_blob(payload_list),
        "PK.AUT": auth_blob(payload_list, pkcs7),
    }
    write_image(enroll_image, signed_loader, kernel, extra_files=keys)
    write_image(signed_image, signed_loader, kernel)
    write_image(unsigned_image, loader, kernel)
    return {
        "certificate": certificate,
        "signed_loader": signed,
        "unsigned_loader": unsigned,
        "enroll_image": enroll_image,
        "signed_image": signed_image,
        "unsigned_image": unsigned_image,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=BUILD / "secureboot")
    parser.add_argument("--loader", type=Path, default=BUILD / "BOOTX64.EFI")
    parser.add_argument("--kernel", type=Path, default=BUILD / "KERNEL.ELF")
    args = parser.parse_args()
    artifacts = prepare(args.out, args.loader.read_bytes(), args.kernel.read_bytes())
    for name, path in artifacts.items():
        print(f"{name}: {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
