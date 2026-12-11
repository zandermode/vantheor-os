#![no_std]

//! Package catalogue, dependency resolution, install/upgrade/rollback and
//! signed-manifest verification.
//!
//! The catalogue is a fixed-size table of manifests; the installed set is a
//! second table of the same size, each slot remembering the version it replaced
//! so an upgrade can be rolled back. Every mutating operation first computes a
//! plan (a topological order over the dependency graph), then commits it, so a
//! rejected plan leaves the installed set untouched.
//!
//! Signature checking is a hook: [`Repo::set_verifier`] installs the caller's
//! routine, which sees the canonical encoding of the manifest and the detached
//! signature. The crate ships no key and no verifier of its own, so an
//! unconfigured repository refuses every manifest instead of trusting one.
//! Nothing here reads the clock or allocates; names are `&'static str`.

use core::fmt;

/// Upper bound on catalogue and installed-table entries.
pub const MAX_PACKAGES: usize = 12;
/// Upper bound on direct dependencies of one package.
pub const MAX_DEPS: usize = 4;
/// Bytes of a detached signature.
pub const SIGNATURE_BYTES: usize = 64;
/// Capacity of the canonical manifest encoding.
pub const MAX_ENCODED: usize = 256;
/// Separator between encoded fields; `0xFF` is never valid UTF-8.
const FIELD: u8 = 0xff;

/// Semantic version, compared by field.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl Version {
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses `major.minor.patch`; other spellings are refused.
    pub fn parse(text: &str) -> Option<Self> {
        let mut fields = [0u16; 3];
        let mut count = 0;
        for part in text.split('.') {
            if count == fields.len() {
                return None;
            }
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            fields[count] = part.parse().ok()?;
            count += 1;
        }
        if count != fields.len() {
            return None;
        }
        Some(Self::new(fields[0], fields[1], fields[2]))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// One declared dependency: a name and the lowest acceptable version.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dep {
    pub name: &'static str,
    pub min: Version,
}

/// One catalogue entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Manifest {
    pub name: &'static str,
    pub version: Version,
    pub bytes: u32,
    deps: [Option<Dep>; MAX_DEPS],
    dep_count: usize,
}

impl Manifest {
    pub const fn new(name: &'static str, version: Version, bytes: u32) -> Self {
        Self {
            name,
            version,
            bytes,
            deps: [None; MAX_DEPS],
            dep_count: 0,
        }
    }

    /// Attaches `deps`, refusing more than [`MAX_DEPS`] and self-references.
    pub fn with_deps(mut self, deps: &[Dep]) -> Result<Self, Error> {
        if deps.len() > MAX_DEPS {
            return Err(Error::TooManyDeps);
        }
        for (slot, dep) in deps.iter().enumerate() {
            if dep.name.is_empty() {
                return Err(Error::EmptyName);
            }
            if dep.name == self.name {
                return Err(Error::SelfDependency);
            }
            self.deps[slot] = Some(*dep);
        }
        self.dep_count = deps.len();
        Ok(self)
    }

    pub const fn dep_count(&self) -> usize {
        self.dep_count
    }

    /// Dependencies in declaration order.
    pub fn deps(&self) -> impl Iterator<Item = Dep> + '_ {
        self.deps[..self.dep_count].iter().flatten().copied()
    }

    /// Canonical bytes the signature covers: name, version, size and the
    /// ordered dependency list. [`FIELD`] terminates every variable-length
    /// field, so `a` + `b` cannot encode like `ab` + empty.
    pub fn encode(&self, out: &mut [u8; MAX_ENCODED]) -> usize {
        let mut len = 0;
        let mut push = |bytes: &[u8]| {
            let take = bytes.len().min(MAX_ENCODED - len);
            out[len..len + take].copy_from_slice(&bytes[..take]);
            len += take;
        };
        push(self.name.as_bytes());
        push(&[FIELD]);
        push(&self.version.major.to_le_bytes());
        push(&self.version.minor.to_le_bytes());
        push(&self.version.patch.to_le_bytes());
        push(&self.bytes.to_le_bytes());
        push(&[self.dep_count as u8]);
        for dep in self.deps() {
            push(dep.name.as_bytes());
            push(&[FIELD]);
            push(&dep.min.major.to_le_bytes());
            push(&dep.min.minor.to_le_bytes());
            push(&dep.min.patch.to_le_bytes());
        }
        len
    }
}

/// Why a package operation was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The catalogue has no free slot.
    CatalogueFull,
    /// An entry with that name and version already exists.
    Duplicate,
    /// A name was empty.
    EmptyName,
    /// More than [`MAX_DEPS`] dependencies were declared.
    TooManyDeps,
    /// A manifest listed itself as a dependency.
    SelfDependency,
    /// No catalogue entry has that name.
    UnknownPackage,
    /// The named package is not installed.
    NotInstalled,
    /// The named package is already installed.
    AlreadyInstalled,
    /// The catalogue has no version newer than the installed one.
    NoUpgrade,
    /// A dependency is missing from the catalogue and is not installed.
    MissingDependency,
    /// A dependency is installed, or offered, below its minimum version.
    DependencyVersion,
    /// The dependency graph contains a cycle.
    Cycle,
    /// Another installed package still depends on this one.
    InUse,
    /// The signature field is all zeroes, so nothing signed the manifest.
    Unsigned,
    /// The verifier rejected the signature.
    BadSignature,
    /// No replaced version is recorded for this package.
    NoRollback,
}

impl Error {
    /// Stable spelling used by boot logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CatalogueFull => "catalogue-full",
            Self::Duplicate => "duplicate",
            Self::EmptyName => "empty-name",
            Self::TooManyDeps => "too-many-deps",
            Self::SelfDependency => "self-dependency",
            Self::UnknownPackage => "unknown-package",
            Self::NotInstalled => "not-installed",
            Self::AlreadyInstalled => "already-installed",
            Self::NoUpgrade => "no-upgrade",
            Self::MissingDependency => "missing-dependency",
            Self::DependencyVersion => "dependency-version",
            Self::Cycle => "cycle",
            Self::InUse => "in-use",
            Self::Unsigned => "unsigned",
            Self::BadSignature => "bad-signature",
            Self::NoRollback => "no-rollback",
        }
    }
}

/// Checker for one detached signature.
pub type Verifier = fn(&Manifest, &[u8; SIGNATURE_BYTES]) -> bool;

#[derive(Clone, Copy)]
struct Slot {
    manifest: Manifest,
    /// Version this slot replaced, kept for [`Repo::rollback`].
    previous: Option<Manifest>,
}

/// Catalogue plus installed set and the verification hook.
pub struct Repo {
    catalogue: [Option<Manifest>; MAX_PACKAGES],
    catalogue_len: usize,
    installed: [Option<Slot>; MAX_PACKAGES],
    installed_len: usize,
    verifier: Option<Verifier>,
    installs: u32,
    upgrades: u32,
    removals: u32,
    rollbacks: u32,
    denials: u32,
}

impl Default for Repo {
    fn default() -> Self {
        Self::new()
    }
}

impl Repo {
    /// Empty repository with no verifier, so every manifest is refused until
    /// [`Self::set_verifier`] supplies one.
    pub const fn new() -> Self {
        Self {
            catalogue: [None; MAX_PACKAGES],
            catalogue_len: 0,
            installed: [None; MAX_PACKAGES],
            installed_len: 0,
            verifier: None,
            installs: 0,
            upgrades: 0,
            removals: 0,
            rollbacks: 0,
            denials: 0,
        }
    }

    /// Installs the caller's signature checker.
    pub fn set_verifier(&mut self, verifier: Verifier) {
        self.verifier = Some(verifier);
    }

    /// Adds a catalogue entry; a newer version of a known name is allowed.
    pub fn add(&mut self, manifest: Manifest) -> Result<(), Error> {
        if manifest.name.is_empty() {
            return Err(Error::EmptyName);
        }
        if self.catalogue[..self.catalogue_len]
            .iter()
            .flatten()
            .any(|entry| entry.name == manifest.name && entry.version == manifest.version)
        {
            return Err(Error::Duplicate);
        }
        if self.catalogue_len == MAX_PACKAGES {
            return Err(Error::CatalogueFull);
        }
        self.catalogue[self.catalogue_len] = Some(manifest);
        self.catalogue_len += 1;
        Ok(())
    }

    /// Number of catalogue entries, counting one per version.
    pub const fn catalogue_len(&self) -> usize {
        self.catalogue_len
    }

    /// Number of installed packages.
    pub const fn installed_len(&self) -> usize {
        self.installed_len
    }

    /// Manifests currently installed, in installation order.
    pub fn installed(&self) -> impl Iterator<Item = Manifest> + '_ {
        self.installed[..self.installed_len]
            .iter()
            .flatten()
            .map(|slot| slot.manifest)
    }

    /// Installed version of `name`.
    pub fn installed_version(&self, name: &str) -> Option<Version> {
        self.installed_manifest(name).map(|manifest| manifest.version)
    }

    pub fn is_installed(&self, name: &str) -> bool {
        self.installed_manifest(name).is_some()
    }

    /// Newest catalogue version of `name`.
    pub fn available_version(&self, name: &str) -> Option<Version> {
        self.find_catalogue(name)
            .map(|index| self.catalogue[index].map(|entry| entry.version))
            .flatten()
    }

    /// Installs `name` and every missing dependency.
    ///
    /// Returns how many packages this call installed. On any error nothing is
    /// committed, because resolution builds a plan before the first write.
    pub fn install(
        &mut self,
        name: &str,
        signature: &[u8; SIGNATURE_BYTES],
    ) -> Result<usize, Error> {
        let index = match self.find_catalogue(name) {
            Some(index) => index,
            None => return Err(self.deny(Error::UnknownPackage)),
        };
        if self.installed_manifest(name).is_some() {
            return Err(self.deny(Error::AlreadyInstalled));
        }
        let manifest = match self.catalogue[index] {
            Some(manifest) => manifest,
            None => return Err(self.deny(Error::UnknownPackage)),
        };
        if let Err(error) = self.authorise(&manifest, signature) {
            return Err(self.deny(error));
        }
        let (order, count) = match self.plan(index) {
            Ok(plan) => plan,
            Err(error) => return Err(self.deny(error)),
        };
        for &slot in &order[..count] {
            if let Some(manifest) = self.catalogue[slot] {
                self.push_installed(manifest, None);
                self.installs += 1;
            }
        }
        Ok(count)
    }

    /// Removes an installed package that nothing depends on.
    pub fn uninstall(&mut self, name: &str) -> Result<(), Error> {
        let index = match self.installed_index(name) {
            Some(index) => index,
            None => return Err(self.deny(Error::NotInstalled)),
        };
        let used = self.installed[..self.installed_len]
            .iter()
            .flatten()
            .enumerate()
            .any(|(slot, entry)| slot != index && entry.manifest.deps().any(|dep| dep.name == name));
        if used {
            return Err(self.deny(Error::InUse));
        }
        // Compact the table so installation order stays observable.
        for slot in index..self.installed_len - 1 {
            self.installed[slot] = self.installed[slot + 1];
        }
        self.installed_len -= 1;
        self.installed[self.installed_len] = None;
        self.removals += 1;
        Ok(())
    }

    /// Replaces an installed package with a newer signed catalogue version.
    ///
    /// The replaced manifest is kept in the slot, so [`Self::rollback`] can
    /// restore it.
    pub fn upgrade(
        &mut self,
        name: &str,
        signature: &[u8; SIGNATURE_BYTES],
    ) -> Result<Version, Error> {
        let index = match self.installed_index(name) {
            Some(index) => index,
            None => return Err(self.deny(Error::NotInstalled)),
        };
        let current = match self.installed[index] {
            Some(slot) => slot.manifest,
            None => return Err(self.deny(Error::NotInstalled)),
        };
        let catalogue = match self.find_catalogue(name) {
            Some(slot) => slot,
            None => return Err(self.deny(Error::UnknownPackage)),
        };
        let next = match self.catalogue[catalogue] {
            Some(manifest) => manifest,
            None => return Err(self.deny(Error::UnknownPackage)),
        };
        if next.version <= current.version {
            return Err(self.deny(Error::NoUpgrade));
        }
        if let Err(error) = self.authorise(&next, signature) {
            return Err(self.deny(error));
        }
        // Dependencies of the new version may not be installed yet.
        let (order, count) = match self.plan(catalogue) {
            Ok(plan) => plan,
            Err(error) => return Err(self.deny(error)),
        };
        for &slot in &order[..count] {
            if slot == catalogue {
                continue;
            }
            if let Some(manifest) = self.catalogue[slot] {
                self.push_installed(manifest, None);
                self.installs += 1;
            }
        }
        self.installed[index] = Some(Slot {
            manifest: next,
            previous: Some(current),
        });
        self.upgrades += 1;
        Ok(next.version)
    }

    /// Restores the version an upgrade replaced.
    ///
    /// Refused when another installed package already needs a newer version, so
    /// a rollback cannot leave the dependency graph unsatisfied.
    pub fn rollback(&mut self, name: &str) -> Result<Version, Error> {
        let index = match self.installed_index(name) {
            Some(index) => index,
            None => return Err(self.deny(Error::NotInstalled)),
        };
        let Some(slot) = self.installed[index] else {
            return Err(self.deny(Error::NotInstalled));
        };
        let Some(previous) = slot.previous else {
            return Err(self.deny(Error::NoRollback));
        };
        let blocked = self.installed[..self.installed_len]
            .iter()
            .flatten()
            .enumerate()
            .any(|(other, entry)| {
                other != index
                    && entry
                        .manifest
                        .deps()
                        .any(|dep| dep.name == name && previous.version < dep.min)
            });
        if blocked {
            return Err(self.deny(Error::DependencyVersion));
        }
        self.installed[index] = Some(Slot {
            manifest: previous,
            previous: None,
        });
        self.rollbacks += 1;
        Ok(previous.version)
    }

    /// Successful installs, counting each package a call added.
    pub const fn installs(&self) -> u32 {
        self.installs
    }
    pub const fn upgrades(&self) -> u32 {
        self.upgrades
    }
    pub const fn removals(&self) -> u32 {
        self.removals
    }
    pub const fn rollbacks(&self) -> u32 {
        self.rollbacks
    }
    /// Refused operations, whatever the reason.
    pub const fn denials(&self) -> u32 {
        self.denials
    }

    fn deny(&mut self, error: Error) -> Error {
        self.denials += 1;
        error
    }

    fn find_catalogue(&self, name: &str) -> Option<usize> {
        let mut best: Option<usize> = None;
        for index in 0..self.catalogue_len {
            let Some(entry) = self.catalogue[index] else {
                continue;
            };
            if entry.name != name {
                continue;
            }
            let newer = match best {
                Some(slot) => self.catalogue[slot].map_or(true, |held| held.version < entry.version),
                None => true,
            };
            if newer {
                best = Some(index);
            }
        }
        best
    }

    fn installed_index(&self, name: &str) -> Option<usize> {
        self.installed[..self.installed_len]
            .iter()
            .position(|slot| matches!(slot, Some(entry) if entry.manifest.name == name))
    }

    fn installed_manifest(&self, name: &str) -> Option<Manifest> {
        let index = self.installed_index(name)?;
        self.installed[index].map(|slot| slot.manifest)
    }

    fn push_installed(&mut self, manifest: Manifest, previous: Option<Manifest>) {
        if self.installed_len < MAX_PACKAGES {
            self.installed[self.installed_len] = Some(Slot { manifest, previous });
            self.installed_len += 1;
        }
    }

    fn authorise(
        &self,
        manifest: &Manifest,
        signature: &[u8; SIGNATURE_BYTES],
    ) -> Result<(), Error> {
        if signature.iter().all(|byte| *byte == 0) {
            return Err(Error::Unsigned);
        }
        let Some(verifier) = self.verifier else {
            return Err(Error::Unsigned);
        };
        if verifier(manifest, signature) {
            Ok(())
        } else {
            Err(Error::BadSignature)
        }
    }

    /// Builds the install plan for a catalogue entry.
    ///
    /// Dependencies come first, so committing the order never installs a
    /// package before what it needs.
    fn plan(&self, index: usize) -> Result<([usize; MAX_PACKAGES], usize), Error> {
        let mut visiting = [false; MAX_PACKAGES];
        let mut planned = [false; MAX_PACKAGES];
        let mut order = [0usize; MAX_PACKAGES];
        let mut count = 0;
        self.resolve(index, &mut visiting, &mut planned, &mut order, &mut count)?;
        Ok((order, count))
    }

    fn resolve(
        &self,
        index: usize,
        visiting: &mut [bool; MAX_PACKAGES],
        planned: &mut [bool; MAX_PACKAGES],
        order: &mut [usize; MAX_PACKAGES],
        count: &mut usize,
    ) -> Result<(), Error> {
        if planned[index] {
            return Ok(());
        }
        if visiting[index] {
            return Err(Error::Cycle);
        }
        let Some(manifest) = self.catalogue[index] else {
            return Err(Error::UnknownPackage);
        };
        visiting[index] = true;
        for dep in manifest.deps() {
            if let Some(have) = self.installed_manifest(dep.name) {
                if have.version < dep.min {
                    return Err(Error::DependencyVersion);
                }
                continue;
            }
            let target = self.find_catalogue(dep.name).ok_or(Error::MissingDependency)?;
            let offered = self.catalogue[target].ok_or(Error::MissingDependency)?;
            if offered.version < dep.min {
                return Err(Error::DependencyVersion);
            }
            self.resolve(target, visiting, planned, order, count)?;
        }
        visiting[index] = false;
        planned[index] = true;
        if *count == MAX_PACKAGES {
            return Err(Error::CatalogueFull);
        }
        order[*count] = index;
        *count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::fmt::Write as _;
    use vantheor_ed25519::{public_key, sign, verify};

    /// `no_std` test sink: `alloc` is not linked here, so Display output is
    /// captured into a fixed buffer instead of a `String`.
    #[derive(Default)]
    struct Text {
        bytes: [u8; 16],
        len: usize,
    }

    impl fmt::Write for Text {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let bytes = text.as_bytes();
            if self.len + bytes.len() > self.bytes.len() {
                return Err(fmt::Error);
            }
            self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
            Ok(())
        }
    }

    const SEED: [u8; 32] = [7u8; 32];

    fn checker(manifest: &Manifest, signature: &[u8; SIGNATURE_BYTES]) -> bool {
        let mut buffer = [0u8; MAX_ENCODED];
        let len = manifest.encode(&mut buffer);
        verify(&public_key(&SEED), &buffer[..len], signature)
    }

    fn signed(manifest: &Manifest) -> [u8; SIGNATURE_BYTES] {
        let mut buffer = [0u8; MAX_ENCODED];
        let len = manifest.encode(&mut buffer);
        sign(&SEED, &buffer[..len])
    }

    fn manifest(name: &'static str, text: &str, deps: &[Dep]) -> Manifest {
        Manifest::new(name, Version::parse(text).unwrap(), 4096)
            .with_deps(deps)
            .unwrap()
    }

    fn dep(name: &'static str, text: &str) -> Dep {
        Dep {
            name,
            min: Version::parse(text).unwrap(),
        }
    }

    fn repo() -> Repo {
        let mut repo = Repo::new();
        repo.set_verifier(checker);
        repo.add(manifest("base", "1.0.0", &[])).unwrap();
        repo.add(manifest("gfx", "1.1.0", &[dep("base", "1.0.0")]))
            .unwrap();
        repo.add(manifest(
            "studio",
            "2.0.0",
            &[dep("gfx", "1.0.0"), dep("base", "1.0.0")],
        ))
        .unwrap();
        repo
    }

    #[test]
    fn versions_parse_compare_and_print() {
        let a = Version::parse("1.10.2").unwrap();
        assert_eq!(a, Version::new(1, 10, 2));
        assert!(Version::parse("1.10.2") > Version::parse("1.9.9"));
        assert_eq!(Version::parse("1.0"), None);
        assert_eq!(Version::parse("1.0.0.1"), None);
        assert_eq!(Version::parse("1..0"), None);
        assert_eq!(Version::parse("1.0.x"), None);
        // Display is exercised through the same value the boot log formats.
        let mut text = Text::default();
        write!(&mut text, "{}", a).unwrap();
        assert_eq!(&text.bytes[..text.len], b"1.10.2");
    }

    #[test]
    fn catalogue_refuses_duplicates_and_bad_names() {
        let mut repo = Repo::new();
        assert_eq!(repo.add(manifest("", "1.0.0", &[])), Err(Error::EmptyName));
        repo.add(manifest("a", "1.0.0", &[])).unwrap();
        assert_eq!(
            repo.add(manifest("a", "1.0.0", &[])),
            Err(Error::Duplicate)
        );
        // A newer version of the same name is a separate entry.
        repo.add(manifest("a", "1.1.0", &[])).unwrap();
        assert_eq!(repo.catalogue_len(), 2);
        assert_eq!(repo.available_version("a"), Some(Version::new(1, 1, 0)));
        assert_eq!(repo.available_version("nope"), None);
        assert_eq!(
            Manifest::new("a", Version::new(1, 0, 0), 1).with_deps(&[
                dep("b", "1.0.0"),
                dep("c", "1.0.0"),
                dep("d", "1.0.0"),
                dep("e", "1.0.0"),
                dep("f", "1.0.0"),
            ]),
            Err(Error::TooManyDeps)
        );
        assert_eq!(
            Manifest::new("a", Version::new(1, 0, 0), 1).with_deps(&[dep("a", "1.0.0")]),
            Err(Error::SelfDependency)
        );
    }

    #[test]
    fn install_pulls_dependencies_first() {
        let mut repo = repo();
        let signature = signed(&repo.catalogue[repo.find_catalogue("studio").unwrap()].unwrap());
        assert_eq!(repo.install("studio", &signature), Ok(3));
        let names: [&str; 3] = {
            let mut names = [""; 3];
            for (slot, entry) in repo.installed().enumerate() {
                names[slot] = entry.name;
            }
            names
        };
        assert_eq!(names, ["base", "gfx", "studio"]);
        assert_eq!(repo.installed_len(), 3);
        assert_eq!(repo.installs(), 3);
        assert_eq!(repo.installed_version("gfx"), Some(Version::new(1, 1, 0)));
    }

    #[test]
    fn installing_twice_is_refused() {
        let mut repo = repo();
        let signature = signed(&repo.catalogue[1].unwrap());
        assert_eq!(repo.install("gfx", &signature), Ok(2));
        assert_eq!(
            repo.install("gfx", &signature),
            Err(Error::AlreadyInstalled)
        );
        assert_eq!(repo.denials(), 1);
        assert_eq!(repo.installed_len(), 2);
        assert_eq!(repo.install("ghost", &signed(&manifest("ghost", "1.0.0", &[]))), Err(Error::UnknownPackage));
    }

    #[test]
    fn unsigned_and_forged_manifests_are_refused() {
        let mut repo = repo();
        let entry = repo.catalogue[0].unwrap();
        let zeroes = [0u8; SIGNATURE_BYTES];
        assert_eq!(repo.install("base", &zeroes), Err(Error::Unsigned));
        // Signature over different bytes is a bad signature, not a missing one.
        let mut forged = signed(&manifest("base", "9.9.9", &[]));
        forged[0] ^= 0x55;
        assert_eq!(repo.install("base", &forged), Err(Error::BadSignature));
        // No verifier configured means no manifest is trusted.
        let mut bare = Repo::new();
        bare.add(entry).unwrap();
        assert_eq!(bare.install("base", &signed(&entry)), Err(Error::Unsigned));
        assert_eq!(repo.installed_len(), 0);
        assert_eq!(repo.denials(), 2);
    }

    #[test]
    fn missing_dependency_leaves_nothing_installed() {
        let mut repo = Repo::new();
        repo.set_verifier(checker);
        repo.add(manifest("app", "1.0.0", &[dep("gone", "1.0.0")]))
            .unwrap();
        let signature = signed(&repo.catalogue[0].unwrap());
        assert_eq!(repo.install("app", &signature), Err(Error::MissingDependency));
        assert_eq!(repo.installed_len(), 0);
        assert_eq!(repo.installs(), 0);
    }

    #[test]
    fn dependency_minimum_version_is_enforced() {
        let mut repo = Repo::new();
        repo.set_verifier(checker);
        repo.add(manifest("lib", "1.0.0", &[])).unwrap();
        repo.add(manifest("app", "1.0.0", &[dep("lib", "2.0.0")]))
            .unwrap();
        let signature = signed(&repo.catalogue[1].unwrap());
        assert_eq!(repo.install("app", &signature), Err(Error::DependencyVersion));
        // Installing the too-old library first does not help either.
        let lib = signed(&repo.catalogue[0].unwrap());
        assert_eq!(repo.install("lib", &lib), Ok(1));
        assert_eq!(repo.install("app", &signature), Err(Error::DependencyVersion));
        assert_eq!(repo.installed_len(), 1);
    }

    #[test]
    fn dependency_cycle_is_refused() {
        let mut repo = Repo::new();
        repo.set_verifier(checker);
        repo.add(manifest("a", "1.0.0", &[dep("b", "1.0.0")])).unwrap();
        repo.add(manifest("b", "1.0.0", &[dep("a", "1.0.0")])).unwrap();
        let signature = signed(&repo.catalogue[0].unwrap());
        assert_eq!(repo.install("a", &signature), Err(Error::Cycle));
        assert_eq!(repo.installed_len(), 0);
        assert_eq!(Error::Cycle.as_str(), "cycle");
    }

    #[test]
    fn uninstall_refuses_packages_in_use() {
        let mut repo = repo();
        let signature = signed(&repo.catalogue[2].unwrap());
        repo.install("studio", &signature).unwrap();
        assert_eq!(repo.uninstall("base"), Err(Error::InUse));
        assert_eq!(repo.uninstall("ghost"), Err(Error::NotInstalled));
        // Removing the dependent frees the dependency.
        assert_eq!(repo.uninstall("studio"), Ok(()));
        assert_eq!(repo.uninstall("base"), Err(Error::InUse));
        assert_eq!(repo.uninstall("gfx"), Ok(()));
        assert_eq!(repo.uninstall("base"), Ok(()));
        assert_eq!(repo.installed_len(), 0);
        assert_eq!(repo.removals(), 3);
        assert_eq!(repo.denials(), 3);
        assert!(!repo.is_installed("base"));
    }

    #[test]
    fn upgrade_keeps_previous_version_and_rolls_back() {
        let mut repo = repo();
        repo.install("studio", &signed(&repo.catalogue[2].unwrap()))
            .unwrap();
        repo.add(manifest("gfx", "1.2.0", &[dep("base", "1.0.0")]))
            .unwrap();
        let newer = signed(&repo.catalogue[repo.find_catalogue("gfx").unwrap()].unwrap());
        assert_eq!(
            repo.upgrade("gfx", &newer),
            Ok(Version::new(1, 2, 0))
        );
        assert_eq!(repo.installed_version("gfx"), Some(Version::new(1, 2, 0)));
        assert_eq!(repo.upgrades(), 1);
        // A second upgrade has nothing newer to move to.
        assert_eq!(repo.upgrade("gfx", &newer), Err(Error::NoUpgrade));
        assert_eq!(
            repo.rollback("gfx"),
            Ok(Version::new(1, 1, 0))
        );
        assert_eq!(repo.installed_version("gfx"), Some(Version::new(1, 1, 0)));
        assert_eq!(repo.rollbacks(), 1);
        assert_eq!(repo.rollback("gfx"), Err(Error::NoRollback));
        assert_eq!(repo.upgrade("base", &signed(&repo.catalogue[0].unwrap())), Err(Error::NoUpgrade));
        assert_eq!(repo.upgrade("ghost", &newer), Err(Error::NotInstalled));
    }

    #[test]
    fn upgrade_installs_new_dependencies_and_forged_signature_is_refused() {
        let mut repo = Repo::new();
        repo.set_verifier(checker);
        repo.add(manifest("lib", "1.0.0", &[])).unwrap();
        repo.add(manifest("app", "1.0.0", &[dep("lib", "1.0.0")]))
            .unwrap();
        let first = signed(&repo.catalogue[1].unwrap());
        assert_eq!(repo.install("app", &first), Ok(2));
        // The next release needs a package that is not installed yet.
        repo.add(manifest("extra", "1.0.0", &[])).unwrap();
        repo.add(manifest("app", "1.1.0", &[dep("extra", "1.0.0")]))
            .unwrap();
        let next = signed(&repo.catalogue[repo.find_catalogue("app").unwrap()].unwrap());
        assert_eq!(repo.upgrade("app", &next), Ok(Version::new(1, 1, 0)));
        assert_eq!(repo.installed_len(), 3);
        assert_eq!(repo.installs(), 3);
        assert!(repo.is_installed("extra"));
        // A forged signature is only exercised once a newer release exists.
        let mut forged = next;
        forged[63] ^= 1;
        assert_eq!(repo.upgrade("app", &forged), Err(Error::NoUpgrade));
        repo.add(manifest("app", "1.2.0", &[dep("extra", "1.0.0")]))
            .unwrap();
        assert_eq!(repo.upgrade("app", &forged), Err(Error::BadSignature));
        assert_eq!(repo.installed_version("app"), Some(Version::new(1, 1, 0)));
    }

    #[test]
    fn rollback_is_refused_when_a_dependent_needs_the_new_version() {
        let mut repo = Repo::new();
        repo.set_verifier(checker);
        repo.add(manifest("lib", "2.0.0", &[])).unwrap();
        let old = signed(&repo.catalogue[0].unwrap());
        assert_eq!(repo.install("lib", &old), Ok(1));
        // A newer release arrives, and a dependent is installed that requires it.
        repo.add(manifest("lib", "3.0.0", &[])).unwrap();
        repo.add(manifest("app", "1.0.0", &[dep("lib", "3.0.0")]))
            .unwrap();
        let newer = signed(&repo.catalogue[repo.find_catalogue("lib").unwrap()].unwrap());
        assert_eq!(repo.upgrade("lib", &newer), Ok(Version::new(3, 0, 0)));
        let app = signed(&repo.catalogue[2].unwrap());
        assert_eq!(repo.install("app", &app), Ok(1));
        // Dropping back to 2.0.0 would leave `app` unsatisfied, so it is refused.
        assert_eq!(repo.rollback("lib"), Err(Error::DependencyVersion));
        assert_eq!(repo.installed_version("lib"), Some(Version::new(3, 0, 0)));
        assert_eq!(repo.uninstall("app"), Ok(()));
        assert_eq!(repo.rollback("lib"), Ok(Version::new(2, 0, 0)));
    }

    #[test]
    fn encoding_binds_name_version_and_dependencies() {
        let plain = manifest("app", "1.0.0", &[]);
        let versioned = manifest("app", "1.0.1", &[]);
        let dependent = manifest("app", "1.0.0", &[dep("lib", "1.0.0")]);
        let mut a = [0u8; MAX_ENCODED];
        let mut b = [0u8; MAX_ENCODED];
        let mut c = [0u8; MAX_ENCODED];
        let len_a = plain.encode(&mut a);
        let len_b = versioned.encode(&mut b);
        let len_c = dependent.encode(&mut c);
        assert_ne!(a[..len_a], b[..len_b]);
        assert_ne!(a[..len_a], c[..len_c]);
        assert_eq!(plain.dep_count(), 0);
        assert_eq!(dependent.dep_count(), 1);
        assert_eq!(dependent.deps().next(), Some(dep("lib", "1.0.0")));
        // An encoded digest is stable, so a signer and a verifier agree.
        let mut again = [0u8; MAX_ENCODED];
        assert_eq!(plain.encode(&mut again), len_a);
        assert_eq!(a[..len_a], again[..len_a]);
    }
}
