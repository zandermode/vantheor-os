//! Package self-check: catalogue, dependency resolution, signed manifests,
//! install, upgrade, rollback and removal.
//!
//! The boot publishes a small catalogue, then installs an application that
//! pulls two dependencies, showing the resolver's install order. It then tries
//! every refusal path the repository has: an unsigned manifest, a manifest
//! signed with the wrong key, a dependency whose minimum version cannot be met,
//! a dependency cycle, and removing a package another one still needs. Finally
//! it upgrades a package, rolls the upgrade back, and removes the top-level
//! package, leaving the dependencies installed.
//!
//! Scope: this is the package database and its policy. There is no archive
//! format, no downloader and no on-disk installation database; the manifests
//! and the payloads they describe are compiled into the image.

use core::fmt::Write;

use vantheor_ed25519::{public_key, sign, verify};
use vantheor_package::{Dep, Error, Manifest, Repo, SIGNATURE_BYTES, Version};
use vantheor_serial::SerialPort;

use crate::audit;
use crate::sync::IrqLock;

/// Catalogue entries the self-check publishes; the summary asserts on it.
const CATALOGUE: usize = 8;
/// Packages the last install/removal leaves behind.
const REMAINING: usize = 2;

static REPO: IrqLock<Repo> = IrqLock::new(Repo::new());
/// Release key the signed manifests must verify under.
static TRUST: IrqLock<[u8; 32]> = IrqLock::new([0u8; 32]);

/// Manifest checker handed to the repository.
///
/// The repository owns no key, so the kernel supplies this routine: it encodes
/// the manifest exactly as the signer did and checks the detached Ed25519
/// signature against the key installed for this boot.
fn check(manifest: &Manifest, signature: &[u8; SIGNATURE_BYTES]) -> bool {
    let mut buffer = [0u8; vantheor_package::MAX_ENCODED];
    let len = manifest.encode(&mut buffer);
    let key = *TRUST.lock();
    verify(&key, &buffer[..len], signature)
}

/// Per-boot signing key.
///
/// A kernel image carries no key store yet, so the boot draws the key from the
/// kernel entropy pool (`crate::entropy`) instead of a stored seed. The point of
/// the self-check is that the signature path is real, and the key is gone on the
/// next boot.
fn seed() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    crate::entropy::fill(&mut bytes);
    bytes
}

fn version(text: &str) -> Version {
    // All versions below are literals, so a parse failure is a build mistake.
    Version::parse(text).unwrap_or_else(|| Version::new(0, 0, 0))
}

fn dep(name: &'static str, min: &str) -> Dep {
    Dep {
        name,
        min: version(min),
    }
}

fn manifest(name: &'static str, text: &str, bytes: u32, deps: &[Dep]) -> Manifest {
    Manifest::new(name, version(text), bytes)
        .with_deps(deps)
        .unwrap_or_else(|_| Manifest::new(name, version(text), bytes))
}

/// Signs the canonical encoding of `manifest` with the boot key.
fn signature_for(key: &[u8; 32], manifest: &Manifest) -> [u8; SIGNATURE_BYTES] {
    let mut buffer = [0u8; vantheor_package::MAX_ENCODED];
    let len = manifest.encode(&mut buffer);
    sign(key, &buffer[..len])
}

/// Prints the installed names in installation order.
fn write_installed(serial: &mut SerialPort, repo: &Repo) -> Result<(), &'static str> {
    let mut first = true;
    for entry in repo.installed() {
        if !first {
            write!(serial, ",").map_err(|_| "package: serial write failed")?;
        }
        write!(serial, "{}", entry.name).map_err(|_| "package: serial write failed")?;
        first = false;
    }
    Ok(())
}

/// Publishes the catalogue and walks every package operation.
pub fn boot_check(serial: &mut SerialPort) -> Result<(), &'static str> {
    let key = seed();
    *TRUST.lock() = public_key(&key);

    let manifests = [
        manifest("base", "1.0.0", 2048, &[]),
        manifest("gfx", "1.1.0", 4096, &[dep("base", "1.0.0")]),
        manifest(
            "studio",
            "2.0.0",
            8192,
            &[dep("gfx", "1.1.0"), dep("base", "1.0.0")],
        ),
        manifest("mail", "1.0.0", 1024, &[]),
        manifest("tool", "1.0.0", 512, &[dep("base", "2.0.0")]),
        manifest("cyc-a", "1.0.0", 256, &[dep("cyc-b", "1.0.0")]),
        manifest("cyc-b", "1.0.0", 256, &[dep("cyc-a", "1.0.0")]),
    ];
    // The next release of `gfx` arrives with a catalogue refresh after the
    // application is already installed; publishing it up front would make the
    // resolver pick it instead of the version the boot then upgrades from.
    let gfx_release = manifest("gfx", "1.2.0", 4608, &[dep("base", "1.0.0")]);

    let mut repo = REPO.lock();
    repo.set_verifier(check);
    for entry in manifests {
        repo.add(entry).map_err(|_| "package: cannot publish catalogue")?;
    }
    if repo.catalogue_len() != CATALOGUE - 1 {
        return Err("package: catalogue size mismatch");
    }

    // The application is signed; its two dependencies are pulled in first and
    // land in dependency order.
    let studio = signature_for(&key, &manifests[2]);
    if repo.install("studio", &studio) != Ok(3) {
        return Err("package: studio install did not resolve its dependencies");
    }
    let _ = write!(serial, "VANTHEOR package: install name=studio count=3 order=");
    write_installed(serial, &repo)?;
    let _ = writeln!(serial);
    audit::record(
        audit::Kind::Boot,
        "package",
        "install-studio",
        audit::Status::Ok,
    );
    if repo.installed_version("base") != Some(version("1.0.0"))
        || repo.installed_version("gfx") != Some(version("1.1.0"))
    {
        return Err("package: dependency versions are wrong");
    }

    // Nothing signed `mail`: the zero signature is refused before any table
    // write.
    if repo.install("mail", &[0u8; SIGNATURE_BYTES]) != Err(Error::Unsigned) {
        return Err("package: unsigned manifest was accepted");
    }
    let _ = writeln!(serial, "VANTHEOR package: reject name=mail reason=unsigned");
    audit::record(
        audit::Kind::Boot,
        "package",
        "reject-unsigned",
        audit::Status::Ok,
    );

    // A signature over different bytes is a bad signature, not a missing one.
    let mut forged = signature_for(&key, &manifests[3]);
    forged[0] ^= 0x55;
    if repo.install("mail", &forged) != Err(Error::BadSignature) {
        return Err("package: forged manifest was accepted");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR package: reject name=mail reason=bad-signature"
    );

    // `tool` needs a newer base than the one installed, so the plan is refused.
    let tool = signature_for(&key, &manifests[4]);
    if repo.install("tool", &tool) != Err(Error::DependencyVersion) {
        return Err("package: unsatisfied minimum version was accepted");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR package: reject name=tool reason=dependency-version"
    );

    // The cycle must be caught during resolution, before anything installs.
    let cyc = signature_for(&key, &manifests[5]);
    if repo.install("cyc-a", &cyc) != Err(Error::Cycle) {
        return Err("package: dependency cycle was accepted");
    }
    let _ = writeln!(serial, "VANTHEOR package: reject name=cyc-a reason=cycle");

    // `studio` depends on `base`, so removal is refused while it is installed.
    if repo.uninstall("base") != Err(Error::InUse) {
        return Err("package: in-use package was removed");
    }
    let _ = writeln!(serial, "VANTHEOR package: reject name=base reason=in-use");
    audit::record(
        audit::Kind::Boot,
        "package",
        "reject-in-use",
        audit::Status::Ok,
    );

    // A catalogue refresh publishes a newer signed release, which the installed
    // copy is upgraded to.
    repo.add(gfx_release)
        .map_err(|_| "package: cannot publish the gfx release")?;
    if repo.catalogue_len() != CATALOGUE {
        return Err("package: catalogue refresh size mismatch");
    }
    let newer = signature_for(&key, &gfx_release);
    if repo.upgrade("gfx", &newer) != Ok(version("1.2.0")) {
        return Err("package: upgrade did not reach the catalogue version");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR package: upgrade name=gfx from=1.1.0 to=1.2.0"
    );
    audit::record(
        audit::Kind::Boot,
        "package",
        "upgrade-gfx",
        audit::Status::Ok,
    );

    // Rolling back restores the replaced manifest; a second rollback has
    // nothing left to restore.
    if repo.rollback("gfx") != Ok(version("1.1.0")) {
        return Err("package: rollback did not restore the previous version");
    }
    if repo.rollback("gfx") != Err(Error::NoRollback) {
        return Err("package: second rollback was accepted");
    }
    let _ = writeln!(serial, "VANTHEOR package: rollback name=gfx version=1.1.0");

    // Removing the top-level package frees the dependencies but does not
    // remove them: the user decides when a library goes away.
    if repo.uninstall("studio") != Ok(()) {
        return Err("package: studio removal was refused");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR package: remove name=studio installed={}",
        repo.installed_len()
    );

    let _ = writeln!(
        serial,
        "VANTHEOR package: summary installed={} installs={} upgrades={} removals={} rollbacks={} denials={}",
        repo.installed_len(),
        repo.installs(),
        repo.upgrades(),
        repo.removals(),
        repo.rollbacks(),
        repo.denials()
    );
    if repo.installed_len() != REMAINING {
        return Err("package: installed count mismatch");
    }
    if repo.is_installed("studio") {
        return Err("package: removed package is still installed");
    }
    Ok(())
}
