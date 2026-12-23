//! Kernel VFS instance backed by the allocation-free VANTHEOR ramfs.
//!
//! The ramfs is the working tree. When the data disk is mounted, the volume's
//! directory tree is mirrored into it and everything written under `/home` is
//! mirrored back, so files survive a restart instead of being rebuilt at boot.
//!
//! Files under `/apps` carry an Ed25519 signature produced by the build script;
//! a volume copy is only mirrored, and only later executed, when that signature
//! still verifies. `/home` holds unsigned user data, and `/boot` keeps the
//! boot-slot state that is deliberately not part of the visible tree.

use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering};

use vantheor_serial::SerialPort;
use vantheor_vfs::RamFs;

use crate::persist;
use crate::sync::IrqLock;

static FILESYSTEM: IrqLock<RamFs> = IrqLock::new(RamFs::new());

/// Files restored from the disk volume during boot.
static VOLUME_LOADED: AtomicUsize = AtomicUsize::new(0);
/// Shipped files installed to the volume because it did not have them yet.
static VOLUME_SEEDED: AtomicUsize = AtomicUsize::new(0);
/// True when the volume was available while initialising the tree.
static VOLUME_MOUNTED: AtomicUsize = AtomicUsize::new(0);
/// Volume files that carry a signature.
static VOLUME_SIGNED: AtomicUsize = AtomicUsize::new(0);
/// Signatures that verified against the build key.
static VOLUME_VERIFIED: AtomicUsize = AtomicUsize::new(0);
/// Volume files that failed verification and were therefore not trusted.
static VOLUME_REJECTED: AtomicUsize = AtomicUsize::new(0);
/// Signed volume files whose digest matched the post-quantum signed manifest.
static VOLUME_ANCHORED: AtomicUsize = AtomicUsize::new(0);

const MAX_VOLUME_FILES: usize = vantheor_fs::MAX_FILES;
/// Volume subtree that only accepts signed content.
const SIGNED_TREE: &[u8] = b"/apps";
/// Trees mirrored between the ramfs and the volume.
const MIRRORED_TREES: [&[u8]; 2] = [b"/apps", b"/home"];

/// Sample sources shipped with the image. They are written to the volume on
/// first boot and read back from it afterwards.
const SAMPLES: [(&str, &str); 4] = [
    (
        "/apps/数学库.爻文",
        include_str!("../userland/samples/mathx.yao"),
    ),
    (
        "/apps/演示.爻文",
        include_str!("../userland/samples/demo.yao"),
    ),
    (
        "/apps/记录.爻文",
        include_str!("../userland/samples/repl.yao"),
    ),
    ("/apps/读入.爻文", include_str!("../userland/samples/io.yao")),
];

/// Native executables shipped as installation payload. They are separate
/// programs built by the kernel build script, installed into the volume once,
/// and executed by the process scheduler from the installed file.
const PROGRAMS: [(&str, &[u8]); 8] = [
    ("/apps/worker", include_bytes!(env!("NATIVE_WORKER_ELF"))),
    ("/apps/echo", include_bytes!(env!("NATIVE_ECHO_ELF"))),
    ("/apps/fork", include_bytes!(env!("NATIVE_FORK_ELF"))),
    ("/apps/exec", include_bytes!(env!("NATIVE_EXEC_ELF"))),
    ("/apps/pipe", include_bytes!(env!("NATIVE_PIPE_ELF"))),
    ("/apps/many", include_bytes!(env!("NATIVE_MANY_ELF"))),
    ("/apps/select", include_bytes!(env!("NATIVE_SELECT_ELF"))),
    ("/apps/shm", include_bytes!(env!("NATIVE_SHM_ELF"))),
];

/// True when `path` lives inside one of the mirrored trees.
fn mirrored(path: &[u8]) -> bool {
    MIRRORED_TREES
        .iter()
        .any(|tree| path.len() > tree.len() && path.starts_with(tree) && path[tree.len()] == b'/')
}

/// True when `path` may only be trusted with a valid signature.
fn needs_signature(path: &[u8]) -> bool {
    path.len() > SIGNED_TREE.len()
        && path.starts_with(SIGNED_TREE)
        && path[SIGNED_TREE.len()] == b'/'
}

/// Installs one shipped payload into the volume the first time it is missing.
fn install(path: &[u8], data: &[u8]) -> bool {
    if persist::volume_exists(path) {
        return false;
    }
    let Some(signature) = persist::signature_for(path) else {
        return false;
    };
    persist::volume_write_signed(path, data, &signature).is_ok()
}

/// Every shipped payload as `(path, contents)`, in the fixed order the installer
/// writes and hashes them.
pub fn payload_files() -> [(&'static str, &'static [u8]); SAMPLES.len() + PROGRAMS.len()] {
    let mut files: [(&'static str, &'static [u8]); SAMPLES.len() + PROGRAMS.len()] =
        [("", &[] as &[u8]); SAMPLES.len() + PROGRAMS.len()];
    for (slot, (path, source)) in files.iter_mut().zip(SAMPLES) {
        *slot = (path, source.as_bytes());
    }
    for (slot, (path, source)) in files[SAMPLES.len()..].iter_mut().zip(PROGRAMS) {
        *slot = (path, source);
    }
    files
}

/// Creates every missing parent directory of `path` in the working tree.
fn ensure_parents(filesystem: &mut RamFs, path: &[u8]) {
    let parent = vantheor_fs::parent(path);
    if parent == b"/" || filesystem.exists(parent) {
        return;
    }
    ensure_parents(filesystem, parent);
    let _ = filesystem.create_dir(parent);
}

/// Creates the initial directory tree and returns the node count.
pub fn init(serial: &mut SerialPort) -> Result<usize, &'static str> {
    let mut filesystem = FILESYSTEM.lock();
    filesystem
        .create_dir(b"/etc")
        .map_err(|_| "vfs: cannot create /etc")?;
    filesystem
        .create_file(b"/etc/motd")
        .map_err(|_| "vfs: cannot create /etc/motd")?;
    filesystem
        .write(b"/etc/motd", b"VANTHEOR OS ramfs working tree")
        .map_err(|_| "vfs: cannot write /etc/motd")?;
    filesystem
        .create_file(b"/readme.txt")
        .map_err(|_| "vfs: cannot create /readme.txt")?;
    filesystem
        .write(
            b"/readme.txt",
            b"ramfs working tree mirrored to the VANTHEOR FS data volume",
        )
        .map_err(|_| "vfs: cannot write /readme.txt")?;
    filesystem
        .create_dir(b"/apps")
        .map_err(|_| "vfs: cannot create /apps")?;
    filesystem
        .create_dir(b"/home")
        .map_err(|_| "vfs: cannot create /home")?;

    let mounted = persist::available();
    VOLUME_MOUNTED.store(mounted as usize, Ordering::SeqCst);
    let mut loaded = 0usize;
    let mut seeded = 0usize;
    let mut signed = 0usize;
    let mut verified = 0usize;
    let mut anchored = 0usize;
    let mut rejected = 0usize;

    if mounted {
        // Install the shipped samples and programs once, then read the volume
        // as the truth.
        for (path, source) in SAMPLES {
            if install(path.as_bytes(), source.as_bytes()) {
                seeded += 1;
            }
        }
        for (path, source) in PROGRAMS {
            if install(path.as_bytes(), source) {
                seeded += 1;
            }
        }

        let mut entries = ENTRIES.lock();
        let count = persist::volume_entries(&mut entries[..]);
        for entry in &entries[..count] {
            let path = entry.path();
            let text = core::str::from_utf8(path).unwrap_or("?");
            let _ = writeln!(
                serial,
                "VANTHEOR volume: file path=\"{text}\" bytes={} lba={} signed={}",
                entry.len,
                entry.lba,
                entry.signed as u8
            );
            if entry.signed {
                signed += 1;
            }
            if !mirrored(path) {
                continue;
            }
            let mut buffer = LOAD_BUFFER.lock();
            let read = if needs_signature(path) {
                persist::volume_read_verified(path, &mut buffer[..])
            } else {
                persist::volume_read(path, &mut buffer[..])
            };
            let size = match read {
                Ok(size) => size,
                Err(reason) => {
                    rejected += 1;
                    let _ = writeln!(
                        serial,
                        "VANTHEOR volume: rejected path=\"{text}\" reason={reason}"
                    );
                    continue;
                }
            };
            if needs_signature(path) {
                verified += 1;
            }
            if needs_signature(path) {
                // The Ed25519 signature on the volume slot is repaired by an
                // attacker who owns no key; the digest list inside the
                // post-quantum signed manifest is not, so the payload must also
                // match the digest the release certificate covers.
                let expected = crate::release::volume_digest(text);
                if expected.map_or(false, |digest| digest == vantheor_integrity::sha256(&buffer[..size])) {
                    anchored += 1;
                } else {
                    rejected += 1;
                    verified -= 1;
                    let _ = writeln!(
                        serial,
                        "VANTHEOR volume: rejected path=\"{text}\" reason=pq-digest"
                    );
                    continue;
                }
            }
            if size > vantheor_vfs::MAX_FILE_BYTES {
                // Executables stay on the volume; the working tree only mirrors
                // files small enough for the ramfs node.
                continue;
            }
            ensure_parents(&mut filesystem, path);
            let created = filesystem.read(path).is_err();
            if created && filesystem.create_file(path).is_err() {
                continue;
            }
            let _ = filesystem.write(path, &buffer[..size]);
            loaded += 1;
        }
    }

    // Anything the volume did not provide still comes from the shipped sources,
    // so a machine without a data disk keeps working with memory-only files.
    for (path, source) in SAMPLES {
        let path = path.as_bytes();
        if filesystem.read(path).is_ok() {
            continue;
        }
        filesystem
            .create_file(path)
            .map_err(|_| "vfs: cannot create app sample")?;
        filesystem
            .write(path, source.as_bytes())
            .map_err(|_| "vfs: cannot write app sample")?;
    }

    VOLUME_LOADED.store(loaded, Ordering::SeqCst);
    VOLUME_SEEDED.store(seeded, Ordering::SeqCst);
    VOLUME_SIGNED.store(signed, Ordering::SeqCst);
    VOLUME_VERIFIED.store(verified, Ordering::SeqCst);
    VOLUME_ANCHORED.store(anchored, Ordering::SeqCst);
    VOLUME_REJECTED.store(rejected, Ordering::SeqCst);
    if mounted {
        // A disk that carries an installation stamp is re-hashed against it, so
        // the record the installer wrote is checked by a later boot.
        crate::install::verify_stamp(serial);
    }
    Ok(filesystem.node_count())
}

/// Loaded file count, seeded file count and whether a volume was mounted.
pub fn volume_report() -> (usize, usize, bool) {
    (
        VOLUME_LOADED.load(Ordering::SeqCst),
        VOLUME_SEEDED.load(Ordering::SeqCst),
        VOLUME_MOUNTED.load(Ordering::SeqCst) != 0,
    )
}

/// Signed, verified and rejected volume file counts.
pub fn volume_integrity() -> (usize, usize, usize) {
    (
        VOLUME_SIGNED.load(Ordering::SeqCst),
        VOLUME_VERIFIED.load(Ordering::SeqCst),
        VOLUME_REJECTED.load(Ordering::SeqCst),
    )
}

/// Installed payloads whose digest matched the post-quantum signed manifest.
pub fn volume_anchored() -> usize {
    VOLUME_ANCHORED.load(Ordering::SeqCst)
}

/// Scratch buffer for volume reads; the boot stack is too small for 4 KiB copies.
static LOAD_BUFFER: IrqLock<[u8; vantheor_fs::MAX_FILE_BYTES]> =
    IrqLock::new([0; vantheor_fs::MAX_FILE_BYTES]);

/// Volume file table, reused across the boot mirroring pass.
static ENTRIES: IrqLock<[persist::VolumeEntry; MAX_VOLUME_FILES]> =
    IrqLock::new([persist::EMPTY_VOLUME_ENTRY; MAX_VOLUME_FILES]);

/// Writes a file into the working tree and, when possible, to the disk volume.
///
/// Returns whether the bytes reached the disk. A missing volume is not an
/// error: the file still exists for this boot, and the caller reports that it
/// was memory-only instead of pretending it is durable. Content under `/apps`
/// is installed only by the signed installer, so a runtime write there stays
/// memory-only.
pub fn write_persistent(path: &str, data: &[u8]) -> Result<bool, &'static str> {
    {
        let mut filesystem = FILESYSTEM.lock();
        ensure_parents(&mut filesystem, path.as_bytes());
        if filesystem.read(path.as_bytes()).is_err() {
            filesystem
                .create_file(path.as_bytes())
                .map_err(|_| "vfs: cannot create file")?;
        }
        filesystem
            .write(path.as_bytes(), data)
            .map_err(|_| "vfs: cannot write file")?;
    }
    if !persist::available() {
        return Ok(false);
    }
    if !mirrored(path.as_bytes()) || needs_signature(path.as_bytes()) {
        return Ok(false);
    }
    persist::volume_write(path.as_bytes(), data)?;
    Ok(true)
}

/// Removes a file from the working tree and, when it was mirrored, from the
/// data volume. Returns whether the disk copy was removed too.
pub fn remove_persistent(path: &str) -> Result<bool, &'static str> {
    {
        let mut filesystem = FILESYSTEM.lock();
        filesystem
            .remove(path.as_bytes())
            .map_err(|_| "vfs: cannot remove file")?;
    }
    if !persist::available() {
        return Ok(false);
    }
    if !mirrored(path.as_bytes()) || needs_signature(path.as_bytes()) {
        return Ok(false);
    }
    persist::volume_remove(path.as_bytes())?;
    Ok(true)
}

/// Reads a file from the working tree into `out`.
pub fn read_path(path: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    let filesystem = FILESYSTEM.lock();
    let bytes = filesystem.read(path.as_bytes()).map_err(|_| "vfs: no such file")?;
    if bytes.len() > out.len() {
        return Err("vfs: buffer too small");
    }
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(bytes.len())
}

/// Runs a caller-supplied operation while holding the filesystem lock.
pub fn with<R>(operation: impl FnOnce(&mut RamFs) -> R) -> R {
    let mut filesystem = FILESYSTEM.lock();
    operation(&mut filesystem)
}
