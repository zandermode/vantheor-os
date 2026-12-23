//! Builds the compatibility smoke programs embedded into the kernel.
//!
//! * Linux: a static ELF64 image linked for `x86_64-unknown-none`.
//! * Windows: a real PE32+ console image. No import library exists in this
//!   toolchain, so `userland/windows_smoke.rs` emits its own import directory
//!   and this script fills in the RVA fields plus `DataDirectory[1]` after
//!   linking. The kernel then resolves the imports and patches the IAT.
//!
//! The kernel embeds both images with `include_bytes!(env!("..."))`, so the
//! loaders always consume real toolchain output.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use vantheor_ed25519::{public_key, sign};
use vantheor_fs::sign_payload;
use vantheor_integrity::{decode_hex, encode_hex, sha256};
use vantheor_pqsign::{Signer, certificate};

const PE_BASE: u64 = 0x0000_0080_0000_0000;
/// Checked-in development key; see the file header for the rotation warning.
const DEV_SEED: &str = "tools/keys/dev_ed25519.seed";
/// Development seed of the post-quantum root that issues the signer certificate.
const DEV_ROOT_SEED: &str = "tools/keys/dev_root_lms.seed";
/// Development seed of the TLS certificate authority the test peer signs with.
const DEV_TLS_CA_SEED: &str = "tools/keys/dev_tls_ca.seed";
/// Production seeds written by `tools/keys/new_release.py`. They are absent from
/// a fresh checkout, which is what makes the development fallback observable.
const PRODUCTION_SEED: &str = "tools/keys/release/release_ed25519.seed";
const PRODUCTION_ROOT_SEED: &str = "tools/keys/release/release_root_lms.seed";
/// Checked-in public halves of the production seeds, re-derived on every build.
const PRODUCTION_PUBLIC: &str = "tools/keys/release/release_ed25519.pub";
const PRODUCTION_ROOT_PUBLIC: &str = "tools/keys/release/release_root_lms.pub";
/// Public half of the release signer certificate's Ed25519 key, printed at boot.
const ROOT_CERTIFICATE_SERIAL: u32 = 1;
const SIGNER_CERTIFICATE_SERIAL: u32 = 2;

/// Sample programs installed into the volume, as `(volume path, source file)`.
const SAMPLES: [(&str, &str); 4] = [
    ("/apps/数学库.爻文", "userland/samples/mathx.yao"),
    ("/apps/演示.爻文", "userland/samples/demo.yao"),
    ("/apps/记录.爻文", "userland/samples/repl.yao"),
    ("/apps/读入.爻文", "userland/samples/io.yao"),
];

/// Driver versions the release signature covers, as `(name, version)`.
///
/// This list is the allow list the kernel's driver registry checks before a
/// device is handed over: it must name every entry in
/// `kernel/src/drivers/mod.rs` that is meant to activate. `nvme-unsigned` is
/// deliberately absent so the rejection path has a permanent test case.
const SIGNED_DRIVERS: [(&str, u16); 11] = [
    ("ahci", 1),
    ("nvme", 1),
    ("e1000", 1),
    ("xhci", 1),
    ("virtio-gpu", 1),
    ("ac97", 1),
    ("hda", 1),
    ("usb-hid", 1),
    ("smbus", 2),
    ("smbus", 1),
    ("pci-ata-legacy", 1),
];

/// Native programs installed into the volume, as `(volume path, build name)`.
const PROGRAMS: [(&str, &str); 8] = [
    ("/apps/worker", "native_worker"),
    ("/apps/echo", "native_echo"),
    ("/apps/fork", "native_fork"),
    ("/apps/exec", "native_exec"),
    ("/apps/pipe", "native_pipe"),
    ("/apps/many", "native_many"),
    ("/apps/select", "native_select"),
    ("/apps/shm", "native_shm"),
];

/// The Windows smoke program is compiled for the GNU target because the
/// bundled development toolchain ships that target's `core`; the resulting
/// object is still COFF and is linked by rust-lld into a PE32+ image.
const WINDOWS_TARGET: &str = "x86_64-pc-windows-gnu";
const IMPORT_SECTION: &[u8; 8] = b".nvaidat";
const IMPORT_DESCRIPTOR_BYTES: u32 = 20;
/// Offsets inside the hand-written `.nvaidat` section (see windows_smoke.rs).
/// The ILT and IAT each hold one terminator beyond the imports, and the DLL
/// name follows the IAT. Individual name entries are located by scanning the
/// section, so adding an import does not move any hand-maintained constant.
const ILT_OFFSET: u32 = 0x30;
/// Imports the compatibility shim DLL exports, in stub-id order.
const IMPORT_NAMES: [&str; 23] = [
    "WriteFile",
    "GetTickCount",
    "ExitProcess",
    "GetVersion",
    "LoadLibraryA",
    "GetProcAddress",
    "RegOpenKeyExA",
    "RegQueryValueExA",
    "RegSetValueExA",
    "RegCloseKey",
    "CreateWindowExA",
    "ShowWindow",
    "BeginPaint",
    "TextOutA",
    "EndPaint",
    "DestroyWindow",
    "RegisterClassExA",
    "PostMessageA",
    "PeekMessageA",
    "GetMessageA",
    "TranslateMessage",
    "DispatchMessageA",
    "DefWindowProcA",
];
const SHIM_DLL_NAME: &[u8] = b"VANTHEORC.dll\0";
/// `DT_SONAME` of the shared object the dynamic executable depends on.
const LIBRARY_NAME: &str = "libvn.so";

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let rustc = env::var("RUSTC").expect("rustc path");
    let linux = build_linux(&manifest, &rustc);
    let _external = build_linux_external(&manifest, &rustc);
    let (dyn_main, dyn_lib) = build_linux_dynamic(&manifest, &rustc);
    let windows = build_windows(&manifest, &rustc);
    let programs = build_native(&manifest, &rustc);
    build_toolchain(&manifest);
    let package = emit_package(&manifest);
    let payloads = collect_payloads(&manifest, &programs);
    let keys = release_keys(manifest.parent().expect("repository root above kernel"));
    emit_release_manifest(
        &manifest,
        &linux,
        &dyn_main,
        &dyn_lib,
        &windows,
        &package,
        &payloads,
        &keys.seed,
        &keys.root,
        keys.source,
    );
    emit_volume_signatures(&keys, &payloads);
    emit_tls_anchor(
        &manifest
            .parent()
            .expect("repository root above kernel")
            .join(DEV_TLS_CA_SEED),
    );
    emit_browser_assets();
}

/// Emits the two bitmaps the built-in browser pages display.
///
/// They are generated instead of checked in so the decoder always consumes real
/// encoder output: one binary PPM with two flat colour blocks, and one `VRL1`
/// run-length bitmap with alternating rows. The pixel colour values are the
/// contract the QEMU screenshot check asserts against.
fn emit_browser_assets() {
    const PPM_WIDTH: usize = 64;
    const PPM_HEIGHT: usize = 48;
    const PPM_LEFT: [u8; 3] = [0x1f, 0x6f, 0xeb];
    const PPM_RIGHT: [u8; 3] = [0xf2, 0xa3, 0x3c];
    const RLE_WIDTH: usize = 48;
    const RLE_HEIGHT: usize = 32;
    const RLE_EVEN: [u8; 3] = [0xd2, 0x5a, 0x8f];
    const RLE_ODD: [u8; 3] = [0x2f, 0xd0, 0xa8];

    let mut ppm = format!("P6\n{PPM_WIDTH} {PPM_HEIGHT}\n255\n").into_bytes();
    for _ in 0..PPM_HEIGHT {
        for column in 0..PPM_WIDTH {
            let color = if column < PPM_WIDTH / 2 {
                PPM_LEFT
            } else {
                PPM_RIGHT
            };
            ppm.extend_from_slice(&color);
        }
    }
    let mut rle = b"VRL1".to_vec();
    rle.extend_from_slice(&(RLE_WIDTH as u16).to_le_bytes());
    rle.extend_from_slice(&(RLE_HEIGHT as u16).to_le_bytes());
    for row in 0..RLE_HEIGHT {
        rle.push(RLE_WIDTH as u8);
        rle.extend_from_slice(if row % 2 == 0 { &RLE_EVEN } else { &RLE_ODD });
    }

    let mut text = String::new();
    text.push_str("// Generated by kernel/build.rs: bitmaps for the built-in browser pages.\n");
    for (name, bytes) in [("BROWSER_LOGO_PPM", &ppm), ("BROWSER_LOGO_RLE", &rle)] {
        text.push_str(&format!("pub static {name}: &[u8] = &["));
        for (index, byte) in bytes.iter().enumerate() {
            if index % 16 == 0 {
                text.push('\n');
            }
            text.push_str(&format!("0x{byte:02x}, "));
        }
        text.push_str("];\n");
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    fs::write(out_dir.join("browser_assets.rs"), text.as_bytes())
        .expect("write the browser bitmap assets");
}

/// Release key material plus the name of the place it came from.
struct ReleaseKeys {
    /// Ed25519 seed that signs the manifest, the payloads and the audit ledger.
    seed: [u8; 32],
    /// Seed of the LMS root that issues the release signer certificate.
    root: [u8; 32],
    /// `production` or `development`; handed to the kernel so its release line
    /// names the trust root the image was signed with.
    source: &'static str,
}

/// Prefers the production key pair and falls back to the development seeds.
///
/// The fallback is deliberately loud and observable: a build that ships without
/// the production seeds prints a `cargo:warning` and the kernel reports
/// `keys=development` on its release line, so no image can claim a trust root it
/// was not built with. When the production seeds are present, the checked-in
/// public halves must re-derive from them, which rejects a half-copied pair.
fn release_keys(repo: &Path) -> ReleaseKeys {
    let production = repo.join(PRODUCTION_SEED);
    let production_root = repo.join(PRODUCTION_ROOT_SEED);
    let development = repo.join(DEV_SEED);
    let development_root = repo.join(DEV_ROOT_SEED);
    for path in [
        &production,
        &production_root,
        &repo.join(PRODUCTION_PUBLIC),
        &repo.join(PRODUCTION_ROOT_PUBLIC),
        &development,
        &development_root,
    ] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    if production.is_file() && production_root.is_file() {
        let seed = read_dev_seed(&production);
        let root = read_dev_seed(&production_root);
        check_ed25519_public(&repo.join(PRODUCTION_PUBLIC), &seed);
        check_pq_public(&repo.join(PRODUCTION_ROOT_PUBLIC), &root);
        return ReleaseKeys {
            seed,
            root,
            source: "production",
        };
    }
    println!(
        "cargo:warning=VANTHEOR release keys: {PRODUCTION_SEED} is absent, so this build uses the checked-in development seeds; run tools/keys/new_release.py before shipping an image"
    );
    ReleaseKeys {
        seed: read_dev_seed(&development),
        root: read_dev_seed(&development_root),
        source: "development",
    }
}

/// Panics unless the checked-in Ed25519 public key is the one `seed` derives.
fn check_ed25519_public(path: &Path, seed: &[u8; 32]) {
    let recorded = read_key_file(path);
    let derived = public_key(seed);
    assert!(
        recorded == derived,
        "{} does not match {}; re-run tools/keys/new_release.py --rotate and rebuild",
        path.display(),
        PRODUCTION_SEED
    );
}

/// Panics unless the checked-in LMS public key is the one `seed` derives.
fn check_pq_public(path: &Path, seed: &[u8; 32]) {
    let recorded = read_key_file(path);
    let derived = Signer::from_seed(seed).public_key().encode();
    assert!(
        recorded == derived,
        "{} does not match {}; re-run tools/keys/new_release.py --rotate and rebuild",
        path.display(),
        PRODUCTION_ROOT_SEED
    );
}

/// Reads a hex key file, skipping its comment header.
fn read_key_file(path: &Path) -> Vec<u8> {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or_else(|| panic!("{} has no key line", path.display()));
    decode_key_hex(line).unwrap_or_else(|| panic!("{} must contain hexadecimal", path.display()))
}

/// Decodes a hex string of any even length; key files are not digest sized.
fn decode_key_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len() / 2)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok())
        .collect()
}

/// Emits the TLS trust anchor: the public half of the development certificate
/// authority `tools/tls_server.py` signs its chain with.
///
/// Only the public key is written into the image; the seed stays in
/// `tools/keys` and is read by the test peer, which is what makes the guest's
/// validation a real signature check instead of a shared secret.
fn emit_tls_anchor(seed_path: &Path) {
    println!("cargo:rerun-if-changed={}", seed_path.display());
    let key = public_key(&read_dev_seed(seed_path));
    let mut text = String::new();
    text.push_str("// Generated by kernel/build.rs: the Ed25519 root the TLS client\n");
    text.push_str("// validates server chains against (tools/keys/dev_tls_ca.seed).\n");
    text.push_str(&format!(
        "const TLS_TRUST_ANCHORS: [[u8; {}]; 1] = [[",
        vantheor_ed25519::PUBLIC_KEY_BYTES
    ));
    for byte in key {
        text.push_str(&format!("0x{byte:02x}, "));
    }
    text.push_str("]];\n");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let path = out_dir.join("tls_trust.rs");
    fs::write(&path, text.as_bytes()).expect("write the TLS anchor table");
    println!("cargo:rustc-env=VANTHEOR_TLS_TRUST={}", path.display());
}

/// Every shipped payload as `(volume path, source file)`, in install order.
fn collect_payloads(
    manifest: &Path,
    programs: &[(&'static str, PathBuf)],
) -> Vec<(&'static str, PathBuf)> {
    let mut payloads: Vec<(&'static str, PathBuf)> = Vec::new();
    for (path, source) in SAMPLES {
        let file = manifest.join(source);
        println!("cargo:rerun-if-changed={}", file.display());
        payloads.push((path, file));
    }
    for (path, file) in programs {
        payloads.push((*path, file.clone()));
    }
    payloads
}

// The userland binaries are embedded in the kernel. Keep panic locations
// useful without recording the build machine's absolute source directory.
fn userland_rustc(manifest: &Path, rustc: &str) -> Command {
    let mut command = Command::new(rustc);
    command
        .arg("--remap-path-prefix")
        .arg(format!("{}=kernel", manifest.display()));
    command
}

/// Builds the native user programs the process scheduler loads from the volume.
///
/// These are ordinary separate executables: the kernel only ships them as
/// installation payload, installs them into the data volume on first boot, and
/// later executes the installed file.
fn build_native(manifest: &Path, rustc: &str) -> Vec<(&'static str, PathBuf)> {
    let script = manifest.join("userland/native_proc.ld");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    println!("cargo:rerun-if-changed={}", script.display());
    let mut installed = Vec::new();
    for (path, name) in PROGRAMS {
        let variable = match name {
            "native_worker" => "NATIVE_WORKER_ELF",
            "native_echo" => "NATIVE_ECHO_ELF",
            "native_fork" => "NATIVE_FORK_ELF",
            "native_exec" => "NATIVE_EXEC_ELF",
            "native_many" => "NATIVE_MANY_ELF",
            "native_select" => "NATIVE_SELECT_ELF",
            "native_shm" => "NATIVE_SHM_ELF",
            _ => "NATIVE_PIPE_ELF",
        };
        let source = manifest.join(format!("userland/{name}.rs"));
        let output = out_dir.join(format!("{name}.elf"));
        println!("cargo:rerun-if-changed={}", source.display());
        let status = userland_rustc(manifest, rustc)
            .args([
                "--edition",
                "2024",
                "--crate-name",
                name,
                "--crate-type",
                "bin",
                "--target",
                "x86_64-unknown-none",
                "-C",
                "opt-level=z",
                "-C",
                "panic=abort",
                "-C",
                "relocation-model=static",
                "-C",
                "code-model=large",
                "-C",
                "debuginfo=0",
                // Keep the installed file inside the volume's 4 KiB limit: dead
                // core code and symbol tables are dropped, not shipped.
                "-C",
                "strip=symbols",
                "-C",
                "link-arg=--gc-sections",
            ])
            .arg(format!("-Clink-arg=-T{}", script.display()))
            .arg("-o")
            .arg(&output)
            .arg(&source)
            .status()
            .expect("invoke rustc for a native user program");
        if !status.success() {
            panic!("native user program {name} failed to link");
        }
        println!("cargo:rustc-env={variable}={}", output.display());
        installed.push((path, output));
    }
    installed
}

/// Signs every shipped installation payload and hands the kernel the signature
/// table plus the public key that verifies it.
///
/// The path is part of the signed message, so the installed file cannot be
/// renamed or moved inside the volume without failing verification.
fn emit_volume_signatures(keys: &ReleaseKeys, payloads: &[(&str, PathBuf)]) {
    let seed = &keys.seed;
    let mut text = String::new();
    text.push_str("// Generated by kernel/build.rs: Ed25519 signatures over the shipped\n");
    text.push_str("// installation payload, keyed by the volume path they are installed at.\n");
    text.push_str(&format!(
        "const VOLUME_SIGNATURES: [(&str, [u8; {}]); {}] = [\n",
        vantheor_ed25519::SIGNATURE_BYTES,
        payloads.len()
    ));
    for (path, file) in payloads {
        let bytes = fs::read(file)
            .unwrap_or_else(|error| panic!("read payload {}: {error}", file.display()));
        let signature = sign_payload(seed, path.as_bytes(), &bytes);
        text.push_str(&format!("    ({path:?}, ["));
        for byte in signature {
            text.push_str(&format!("0x{byte:02x}, "));
        }
        text.push_str("]),\n");
    }
    text.push_str("];\n");
    text.push_str(&format!(
        "const VOLUME_PUBLIC_KEY: [u8; {}] = [",
        vantheor_ed25519::PUBLIC_KEY_BYTES
    ));
    for byte in public_key(seed) {
        text.push_str(&format!("0x{byte:02x}, "));
    }
    text.push_str("];\n");
    // The running kernel signs its audit snapshot with a key derived from the
    // release seed, and verification uses only that derived public half. The
    // release seed itself stays out of the image in every build, so possessing
    // an image does not let anyone re-sign a manifest. What remains embedded is
    // the audit key: an offline reader can check a volume the OS wrote, and
    // rotating the release pair retires it as well. Sealing it (TPM or an
    // external signer) is the boundary the next milestone owes.
    let audit_seed = derive(b"vantheor-audit-signer/1", seed);
    text.push_str(&format!(
        "const AUDIT_SIGNER_SEED: [u8; {}] = [",
        audit_seed.len()
    ));
    for byte in audit_seed {
        text.push_str(&format!("0x{byte:02x}, "));
    }
    text.push_str("];\n");
    text.push_str(&format!(
        "const AUDIT_PUBLIC_KEY: [u8; {}] = [",
        vantheor_ed25519::PUBLIC_KEY_BYTES
    ));
    for byte in public_key(&audit_seed) {
        text.push_str(&format!("0x{byte:02x}, "));
    }
    text.push_str("];\n");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let path = out_dir.join("volume_signatures.rs");
    fs::write(&path, text.as_bytes()).expect("write volume signature table");
    println!(
        "cargo:rustc-env=VANTHEOR_VOLUME_SIGNATURES={}",
        path.display()
    );
}

/// Compiles `userland/toolchain_demo.c` with the in-repo C compiler.
///
/// The image comes entirely from `crates/vacc` and `crates/vasm`: no system C
/// compiler, assembler or linker runs, and a link failure stops the build.
fn build_toolchain(manifest: &Path) {
    let source_path = manifest.join("userland/toolchain_demo.c");
    println!("cargo:rerun-if-changed={}", source_path.display());
    let source = fs::read_to_string(&source_path).expect("read the C demo");
    let assembly = vantheor_vacc::translate(&source)
        .unwrap_or_else(|error| panic!("the C demo did not compile: {error:?}"));
    let image = vantheor_vasm::compile(&assembly.text, "main")
        .unwrap_or_else(|error| panic!("the C demo did not link: {error:?}"));
    let output = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join("toolchain_demo.elf");
    fs::write(&output, &image.bytes).expect("write the C demo image");
    println!("cargo:rustc-env=VANTHEOR_C_PROGRAM={}", output.display());
    println!(
        "cargo:rustc-env=VANTHEOR_C_IMAGE_BYTES={}",
        image.bytes.len()
    );
    println!(
        "cargo:rustc-env=VANTHEOR_C_FUNCTIONS={}",
        assembly.functions
    );
    println!("cargo:rustc-env=VANTHEOR_C_STRINGS={}", assembly.strings);
}

fn build_linux(manifest: &Path, rustc: &str) -> PathBuf {
    let source = manifest.join("userland/linux_smoke.rs");
    let script = manifest.join("userland/linux_smoke.ld");
    let output = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join("linux_smoke.elf");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", script.display());

    let status = userland_rustc(manifest, rustc)
        .args([
            "--edition",
            "2024",
            "--crate-name",
            "vantheor_linux_smoke",
            "--crate-type",
            "bin",
            "--target",
            "x86_64-unknown-none",
            "-C",
            "opt-level=2",
            "-C",
            "panic=abort",
            "-C",
            "relocation-model=static",
            "-C",
            "code-model=large",
            "-C",
            "debuginfo=0",
        ])
        .arg(format!("-Clink-arg=-T{}", script.display()))
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("invoke rustc for the linux smoke program");
    if !status.success() {
        panic!("linux smoke program failed to link");
    }
    println!("cargo:rustc-env=LINUX_SMOKE_ELF={}", output.display());
    output
}

/// Builds a real external static libc binary: Rust's standard library linked
/// against musl for `x86_64-unknown-linux-musl`, producing an `ET_DYN` static
/// PIE with relative relocations only. The target is installed with
/// `rustup target add x86_64-unknown-linux-musl`.
fn build_linux_external(manifest: &Path, rustc: &str) -> PathBuf {
    let source = manifest.join("userland/external_hello.rs");
    let output = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join("linux_external.elf");
    println!("cargo:rerun-if-changed={}", source.display());
    let status = userland_rustc(manifest, rustc)
        .args([
            "--edition",
            "2024",
            "--crate-name",
            "vantheor_external_hello",
            "--crate-type",
            "bin",
            "--target",
            "x86_64-unknown-linux-musl",
            "-C",
            "linker-flavor=ld.lld",
            "-C",
            "linker=rust-lld",
            "-C",
            "opt-level=z",
            "-C",
            "panic=abort",
            "-C",
            "lto=fat",
            "-C",
            "codegen-units=1",
            "-C",
            "strip=symbols",
        ])
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("invoke rustc for the external musl program");
    if !status.success() {
        panic!(
            "external musl program failed to link; install the target with \
             `rustup target add x86_64-unknown-linux-musl`"
        );
    }
    println!("cargo:rustc-env=LINUX_EXTERNAL_ELF={}", output.display());
    output
}

/// Builds the shared object and the position-independent executable the kernel's
/// dynamic linker loads.
///
/// The toolchain has no `cdylib` support for `x86_64-unknown-none`, so both
/// modules are compiled to COFF-free ELF objects with rustc and then linked by
/// rust-lld: `-shared` for `libvn.so`, `-pie` for the executable that names it in
/// `DT_NEEDED`. `--hash-style=sysv` gives the loader a `DT_HASH` whose chain
/// length is the dynamic symbol count.
fn build_linux_dynamic(manifest: &Path, rustc: &str) -> (PathBuf, PathBuf) {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let lib_source = manifest.join("userland/linux_dyn_lib.rs");
    let main_source = manifest.join("userland/linux_dyn_main.rs");
    let lib_object = out_dir.join("linux_dyn_lib.o");
    let main_object = out_dir.join("linux_dyn_main.o");
    let library = out_dir.join("libvn.so");
    let executable = out_dir.join("linux_dyn_main.elf");
    for source in [&lib_source, &main_source] {
        println!("cargo:rerun-if-changed={}", source.display());
    }

    for (source, object, name) in [
        (&lib_source, &lib_object, "linux_dyn_lib"),
        (&main_source, &main_object, "linux_dyn_main"),
    ] {
        let status = userland_rustc(manifest, rustc)
            .args([
                "--edition",
                "2024",
                "--crate-name",
                name,
                "--crate-type",
                "lib",
                "--emit=obj",
                "--target",
                "x86_64-unknown-none",
                "-C",
                "opt-level=1",
                "-C",
                "panic=abort",
                "-C",
                "relocation-model=pic",
                "-C",
                "debuginfo=0",
            ])
            .arg("-o")
            .arg(object)
            .arg(source)
            .status()
            .expect("invoke rustc for a dynamic-linker module");
        if !status.success() {
            panic!("dynamic-linker module {name} failed to compile");
        }
    }

    let lld = find_rust_lld(rustc);
    let status = Command::new(&lld)
        .args(["-flavor", "gnu", "-shared", "--hash-style=sysv", "-soname"])
        .arg(LIBRARY_NAME)
        .arg("-o")
        .arg(&library)
        .arg(&lib_object)
        .status()
        .expect("invoke rust-lld for the shared object");
    if !status.success() {
        panic!("shared object failed to link");
    }
    let status = Command::new(&lld)
        .args([
            "-flavor",
            "gnu",
            "-pie",
            "--hash-style=sysv",
            "--no-dynamic-linker",
            "-e",
            "_start",
        ])
        .arg("-o")
        .arg(&executable)
        .arg(&main_object)
        .arg(&library)
        .status()
        .expect("invoke rust-lld for the dynamic executable");
    if !status.success() {
        panic!("dynamic executable failed to link");
    }

    println!(
        "cargo:rustc-env=LINUX_DYN_MAIN_ELF={}",
        executable.display()
    );
    println!("cargo:rustc-env=LINUX_DYN_LIB_SO={}", library.display());
    (executable, library)
}

fn build_windows(manifest: &Path, rustc: &str) -> PathBuf {
    let source = manifest.join("userland/windows_smoke.rs");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let object = out_dir.join("windows_smoke.obj");
    let image = out_dir.join("windows_smoke.exe");
    println!("cargo:rerun-if-changed={}", source.display());

    let status = userland_rustc(manifest, rustc)
        .args([
            "--edition",
            "2024",
            "--crate-name",
            "vantheor_windows_smoke",
            "--crate-type",
            "bin",
            "--target",
            WINDOWS_TARGET,
            "--emit=obj",
            "-C",
            "opt-level=2",
            "-C",
            "panic=abort",
            "-C",
            "debuginfo=0",
        ])
        .arg("-o")
        .arg(&object)
        .arg(&source)
        .status()
        .expect("invoke rustc for the windows smoke program");
    if !status.success() {
        panic!("windows smoke program failed to compile");
    }

    let lld = find_rust_lld(rustc);
    let status = Command::new(&lld)
        .args([
            "-flavor",
            "link",
            "/entry:start",
            "/subsystem:console",
            "/nodefaultlib",
            &format!("/base:{PE_BASE:#x}"),
            "/dynamicbase:no",
            "/fixed",
            "/include:vantheor_win_import_descriptor",
        ])
        .arg(format!("/out:{}", image.display()))
        .arg(&object)
        .status()
        .expect("invoke rust-lld for the windows smoke program");
    if !status.success() {
        panic!("windows smoke program failed to link");
    }

    let mut bytes = fs::read(&image).expect("read windows smoke image");
    patch_import_directory(&mut bytes);
    fs::write(&image, &bytes).expect("write patched windows smoke image");
    println!("cargo:rustc-env=WINDOWS_SMOKE_PE={}", image.display());
    image
}

/// Embeds the native package payload so the installer verifies the real file
/// rather than a hard-coded string.
fn emit_package(manifest: &Path) -> PathBuf {
    let package = manifest.join("userland/hello.nap");
    println!("cargo:rerun-if-changed={}", package.display());
    println!("cargo:rustc-env=VANTHEOR_PACKAGE_NAP={}", package.display());
    package
}

/// Signs a manifest listing every embedded artifact digest and every installed
/// payload digest, then wraps the signing key in a two-level certificate chain.
///
/// The manifest carries a hybrid signature: the classical Ed25519 half and the
/// post-quantum LMS half must both verify, and the LMS half is itself only
/// trusted because the pinned root signed the signer certificate that carries
/// both keys. The payload digests live inside the same signed text, so the
/// volume's contents are anchored in a post-quantum signature too.
fn emit_release_manifest(
    repo: &Path,
    linux: &Path,
    dyn_main: &Path,
    dyn_lib: &Path,
    windows: &Path,
    package: &Path,
    payloads: &[(&str, PathBuf)],
    seed: &[u8; 32],
    root_epoch: &[u8; 32],
    source: &str,
) {
    let mut text = String::new();
    let mut package_digest = String::new();
    for (name, path) in [
        ("linux", linux),
        ("dyn", dyn_main),
        ("dynlib", dyn_lib),
        ("windows", windows),
        ("package", package),
    ] {
        println!("cargo:rerun-if-changed={}", path.display());
        let digest = hex_digest(path);
        if name == "package" {
            package_digest = digest.clone();
        }
        text.push_str(name);
        text.push('=');
        text.push_str(&digest);
        text.push('\n');
    }
    let schema = fs::read(repo.join("audit-schema.txt")).expect("read ledger schema");
    let schema_digest = encode_hex(&sha256(&schema));
    text.push_str("ledger=");
    text.push_str(std::str::from_utf8(&schema_digest).expect("ledger digest hex is ASCII"));
    text.push('\n');
    println!(
        "cargo:rerun-if-changed={}",
        repo.join("audit-schema.txt").display()
    );

    // The installer app verifies the package it writes against the same digest
    // that the signed manifest records, so both derive from one build input.
    println!("cargo:rustc-env=VANTHEOR_PACKAGE_SHA256={package_digest}");

    // Installed payloads are named `volume:<path>` so the kernel can look a
    // file's expected digest up by its volume path at mount time.
    for (path, file) in payloads {
        text.push_str("volume:");
        text.push_str(path);
        text.push('=');
        text.push_str(&hex_digest(file));
        text.push('\n');
    }

    // The driver allow list is covered by the same hybrid signature as every
    // artifact digest, so editing it without the release key is detectable.
    for (name, version) in SIGNED_DRIVERS {
        text.push_str("driver:");
        text.push_str(name);
        text.push('=');
        text.push_str(&version.to_string());
        text.push('\n');
    }

    // Key epoch: a fresh LMS key pair per build, because an LMS key may sign at
    // most 2^H messages and must never sign two different messages with one
    // leaf. Deriving the epoch from the manifest keeps every build's key pair
    // distinct while staying fully deterministic.
    let epoch_seed = derive(
        b"vantheor-pq-epoch/1",
        &[root_epoch.as_slice(), text.as_bytes()].concat(),
    );
    let mut root = Signer::from_seed(&derive(b"vantheor-pq-root/1", &epoch_seed));
    let mut signer = Signer::from_seed(&derive(b"vantheor-pq-signer/1", &epoch_seed));

    let signer_key = signer.public_key();
    let ed25519_key = public_key(seed);
    let root_certificate = certificate::self_sign(
        &mut root,
        ROOT_CERTIFICATE_SERIAL,
        "vantheor-root",
        &ed25519_key,
    )
    .expect("root certificate");
    let signer_certificate = certificate::issue(
        &mut root,
        SIGNER_CERTIFICATE_SERIAL,
        "vantheor-release",
        &ed25519_key,
        &signer_key,
    )
    .expect("signer certificate");
    let root_public = root.public_key();

    let signature = sign(seed, text.as_bytes());
    let pq_signature = signer.sign(text.as_bytes()).expect("pq manifest signature");

    // Revocation lists are signed by the root, not the release signer, so a
    // compromised signer key cannot un-revoke itself. The production list is
    // empty; a second, self-test list names this build's signer so the kernel
    // proves at boot that the parser and the match really reject a revoked key.
    let revocations = String::new();
    let revocation_signature = root
        .sign(revocations.as_bytes())
        .expect("pq revocation signature");
    let mut signer_id = String::new();
    for byte in signer.public_key().key_id().iter() {
        signer_id.push_str(&format!("{byte:02x}"));
    }
    let revocations_test = format!("keyid={signer_id}\n");
    let revocation_test_signature = root
        .sign(revocations_test.as_bytes())
        .expect("pq revocation self-test signature");

    // The installer stamps the disk with one fixed record: the shipped file
    // count, the payload byte total, and a digest over every (path, payload)
    // pair. Recomputing that text here lets the stamp itself carry a hybrid
    // signature instead of relying on the boot that wrote it.
    let mut stamp_hasher = vantheor_integrity::Sha256::new();
    let mut stamp_payload_bytes = 0usize;
    for (path, file) in payloads {
        let data = fs::read(file)
            .unwrap_or_else(|error| panic!("read payload {}: {error}", file.display()));
        stamp_payload_bytes += data.len();
        stamp_hasher.update(path.as_bytes());
        stamp_hasher.update(&[0]);
        stamp_hasher.update(&sha256(&data));
    }
    let stamp_digest = encode_hex(&stamp_hasher.finish());
    let stamp = format!(
        "vantheor-install-1 files={} bytes={stamp_payload_bytes} sha256={}\n",
        payloads.len(),
        std::str::from_utf8(&stamp_digest).expect("stamp digest hex is ASCII")
    );
    let stamp_signature = sign(seed, stamp.as_bytes());
    let stamp_pq_signature = signer
        .sign(stamp.as_bytes())
        .expect("pq install stamp signature");
    let mut stamp_blob = Vec::with_capacity(stamp_signature.len() + stamp_pq_signature.len());
    stamp_blob.extend_from_slice(&stamp_signature);
    stamp_blob.extend_from_slice(&stamp_pq_signature);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let manifest_path = out_dir.join("release_manifest.txt");
    let signature_path = out_dir.join("release_manifest.sig");
    let pq_signature_path = out_dir.join("release_manifest.pq");
    let public_path = out_dir.join("release_signer.pub");
    let root_path = out_dir.join("release_root.pub");
    let root_certificate_path = out_dir.join("release_root.crt");
    let signer_certificate_path = out_dir.join("release_signer.crt");
    let install_stamp_path = out_dir.join("install_stamp.txt");
    let install_signature_path = out_dir.join("install_stamp.sig");
    let revocations_path = out_dir.join("release_revocations.txt");
    let revocations_signature_path = out_dir.join("release_revocations.pq");
    let revocations_test_path = out_dir.join("release_revocations_test.txt");
    let revocations_test_signature_path = out_dir.join("release_revocations_test.pq");
    fs::write(&manifest_path, text.as_bytes()).expect("write release manifest");
    fs::write(&signature_path, signature).expect("write release signature");
    fs::write(&pq_signature_path, pq_signature).expect("write pq release signature");
    fs::write(&public_path, ed25519_key).expect("write release public key");
    fs::write(&root_path, root_public.encode()).expect("write root public key");
    fs::write(&root_certificate_path, root_certificate).expect("write root certificate");
    fs::write(&signer_certificate_path, signer_certificate).expect("write signer certificate");
    fs::write(&install_stamp_path, stamp.as_bytes()).expect("write install stamp");
    fs::write(&install_signature_path, stamp_blob).expect("write install stamp signature");
    fs::write(&revocations_path, revocations.as_bytes()).expect("write revocation list");
    fs::write(&revocations_signature_path, revocation_signature)
        .expect("write revocation signature");
    fs::write(&revocations_test_path, revocations_test.as_bytes())
        .expect("write revocation self-test list");
    fs::write(&revocations_test_signature_path, revocation_test_signature)
        .expect("write revocation self-test signature");
    for (variable, path) in [
        ("VANTHEOR_RELEASE_MANIFEST", &manifest_path),
        ("VANTHEOR_RELEASE_SIGNATURE", &signature_path),
        ("VANTHEOR_RELEASE_PQ_SIGNATURE", &pq_signature_path),
        ("VANTHEOR_RELEASE_PUBKEY", &public_path),
        ("VANTHEOR_RELEASE_ROOT_PUBKEY", &root_path),
        ("VANTHEOR_RELEASE_ROOT_CERT", &root_certificate_path),
        ("VANTHEOR_RELEASE_SIGNER_CERT", &signer_certificate_path),
        ("VANTHEOR_INSTALL_STAMP", &install_stamp_path),
        ("VANTHEOR_INSTALL_SIGNATURE", &install_signature_path),
        ("VANTHEOR_REVOCATIONS", &revocations_path),
        ("VANTHEOR_REVOCATIONS_PQ", &revocations_signature_path),
        ("VANTHEOR_REVOCATIONS_TEST", &revocations_test_path),
        (
            "VANTHEOR_REVOCATIONS_TEST_PQ",
            &revocations_test_signature_path,
        ),
    ] {
        println!("cargo:rustc-env={variable}={}", path.display());
    }
    // The kernel prints this on its release line, so a boot log always names the
    // trust root the image was actually signed with.
    println!("cargo:rustc-env=VANTHEOR_KEY_SOURCE={source}");
}

/// `SHA-256(domain || input)`, used to separate the derived key epochs.
fn derive(domain: &[u8], input: &[u8]) -> [u8; 32] {
    let mut hasher = vantheor_integrity::Sha256::new();
    hasher.update(domain);
    hasher.update(input);
    hasher.finish()
}

/// Reads the first non-comment line of the development seed file.
fn read_dev_seed(path: &Path) -> [u8; 32] {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let seed = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or_else(|| panic!("{} has no seed line", path.display()));
    decode_hex(seed.as_bytes())
        .unwrap_or_else(|| panic!("{} must contain 64 hexadecimal characters", path.display()))
}

/// Lowercase SHA-256 of an embedded artifact.
fn hex_digest(path: &Path) -> String {
    let bytes = fs::read(path).expect("read embedded artifact");
    let digest = encode_hex(&sha256(&bytes));
    String::from_utf8(digest.to_vec()).expect("hex is ASCII")
}

fn find_rust_lld(rustc: &str) -> PathBuf {
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .expect("query rustc sysroot");
    if output.status.success() {
        let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        for candidate in [
            sysroot.join(format!("lib/rustlib/{WINDOWS_TARGET}/bin/rust-lld.exe")),
            sysroot.join("bin/rust-lld.exe"),
        ] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!("rust-lld.exe not found in the rustc sysroot");
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().expect("u16"))
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32"))
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// Fills the import descriptor RVAs and points `DataDirectory[1]` at the table.
fn patch_import_directory(bytes: &mut [u8]) {
    let pe = read_u32(bytes, 0x3c) as usize;
    let sections = read_u16(bytes, pe + 6) as usize;
    let optional_size = read_u16(bytes, pe + 20) as usize;
    let optional = pe + 24;
    let table = optional + optional_size;
    let mut found = None;
    for index in 0..sections {
        let header = table + index * 40;
        if &bytes[header..header + 8] == IMPORT_SECTION {
            found = Some((read_u32(bytes, header + 12), read_u32(bytes, header + 20)));
            break;
        }
    }
    let (section_rva, section_offset) = found.expect("windows smoke image lacks .nvaidat");
    let raw = section_offset as usize;
    let entries = IMPORT_NAMES.len() + 1;
    let iat_offset = ILT_OFFSET + (entries * 8) as u32;
    let name_offset = iat_offset + (entries * 8) as u32;
    let window_start = raw + name_offset as usize;
    let window_end = (window_start + 1024).min(bytes.len());
    let window = bytes[window_start..window_end].to_vec();
    let find = |needle: &[u8]| -> Option<usize> {
        window
            .windows(needle.len())
            .position(|candidate| candidate == needle)
            .map(|position| window_start + position - raw)
    };
    let dll_name = find(SHIM_DLL_NAME).expect("windows smoke image lacks its shim DLL name");

    // Descriptor 0: OriginalFirstThunk, stamp, chain, name, FirstThunk.
    write_u32(bytes, raw, section_rva + ILT_OFFSET);
    write_u32(bytes, raw + 12, section_rva + dll_name as u32);
    write_u32(bytes, raw + 16, section_rva + iat_offset);
    for (index, name) in IMPORT_NAMES.iter().enumerate() {
        let mut pattern = Vec::with_capacity(name.len() + 1);
        pattern.extend_from_slice(name.as_bytes());
        pattern.push(0);
        // A hint/name entry is the two-byte hint followed by the string.
        let relative = find(&pattern).expect("windows smoke image lacks an import name") - 2;
        let value = (section_rva + relative as u32) as u64;
        write_u64(bytes, raw + ILT_OFFSET as usize + index * 8, value);
        write_u64(bytes, raw + iat_offset as usize + index * 8, value);
    }
    let directory = optional + 112 + 8;
    write_u32(bytes, directory, section_rva);
    write_u32(bytes, directory + 4, IMPORT_DESCRIPTOR_BYTES);
}
