pub mod heap;
mod paging;

use alloc::vec::Vec;
use core::{
    arch::asm,
    fmt::Write,
    mem,
    ops::Range,
    ptr, slice,
    sync::atomic::{AtomicU64, Ordering},
};
use vantheor_boot_protocol::{BootInfo, CONVENTIONAL_MEMORY, MemoryDescriptor, PAGE_SIZE};
use vantheor_memory::{Frame, FrameAllocator};
use vantheor_serial::SerialPort;

use crate::sync::IrqLock;
pub use paging::UserPage;
use paging::{Permissions, Tables};

const LOW_MEMORY_END: u64 = 1 << 20;
const MANAGED_LIMIT: u64 = 1 << 32;
const EFI_MEMORY_RUNTIME: u64 = 1 << 63;
const FRAME_WORDS: usize = (MANAGED_LIMIT / PAGE_SIZE / u64::BITS as u64) as usize;
type BootFrames = FrameAllocator<FRAME_WORDS>;
/// Frames below [`MANAGED_LIMIT`] whose sharing is tracked for copy-on-write.
const TRACKED_FRAMES: usize = (MANAGED_LIMIT / PAGE_SIZE) as usize;

/// Start of the private user window placed in L4 slot 1 (512 GiB).
pub const USER_BASE: u64 = 0x0000_0080_0000_0000;
/// Bytes covered by the single level-1 table anchored at [`USER_BASE`].
pub(crate) const USER_WINDOW_BYTES: u64 = 2 << 20;
/// Initial user stack pointer; two writable pages sit directly below it.
pub const USER_STACK_TOP: u64 = USER_BASE + 0x2_0000;
pub const USER_STACK_PAGES: u64 = 2;
/// First address of the shared-memory window, one mebibyte into the user window.
///
/// Images and the stack live in the low 128 KiB, so every mapping placed here is
/// far from both and can be found by scanning for an absent leaf.
pub const USER_SHARED_BASE: u64 = USER_BASE + 0x10_0000;
/// End of the shared-memory window; the last 64 KiB stay unused.
pub const USER_SHARED_END: u64 = USER_BASE + 0x1f_0000;

const _: () = {
    assert!((USER_BASE >> 39) == 1);
    assert!(((USER_STACK_TOP - 1) >> 39) == 1);
    assert!(((USER_BASE >> 30) & 0x1ff) == 0);
    assert!((((USER_STACK_TOP - 1) >> 30) & 0x1ff) == 0);
    assert!(((USER_BASE >> 21) & 0x1ff) == 0);
    assert!((((USER_STACK_TOP - 1) >> 21) & 0x1ff) == 0);
};

static mut FRAMES: BootFrames = FrameAllocator::new();
/// Owners of every user-window frame. A forked child shares its parent's pages
/// read-only and bumps these counts, so teardown frees a frame only once the
/// last address space mapping it has gone away.
static mut SHARE_COUNTS: [u8; TRACKED_FRAMES] = [0; TRACKED_FRAMES];
static FRAME_LOCK: IrqLock<()> = IrqLock::new(());
static ROOT: AtomicU64 = AtomicU64::new(0);
static ADDRESS_MASK: AtomicU64 = AtomicU64::new(0);
static COW_FAULTS: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    static __vantheor_text_start: u8;
    static __vantheor_rodata_start: u8;
    static __vantheor_data_start: u8;
    static __vantheor_image_end: u8;
}

/// Take over physical frame ownership and replace the firmware's page tables.
///
/// # Safety
/// The BSP must call this once, after validating the boot ABI and installing
/// its own descriptor tables. No other CPU may be running VANTHEOR code yet.
pub unsafe fn init(boot: &BootInfo, serial: &mut SerialPort) -> Result<(), &'static str> {
    let code =
        (&raw const __vantheor_text_start as u64)..(&raw const __vantheor_rodata_start as u64);
    let rodata = code.end..(&raw const __vantheor_data_start as u64);
    let data = rodata.end..(&raw const __vantheor_image_end as u64);
    if code.start != boot.kernel_start || data.end != boot.kernel_end {
        return Err("linker and bootloader kernel ranges disagree");
    }

    let ist = crate::arch::guard_pages();
    let mut data_guards = ist;
    data_guards.sort_unstable();
    let stack_end = boot.stack_start + boot.stack_size;
    let stack = (boot.stack_start + PAGE_SIZE)..stack_end;
    let rsp: u64;
    let rip: u64;
    // SAFETY: These instructions read the current stack and instruction addresses.
    unsafe {
        asm!("mov {rsp}, rsp", "lea {rip}, [rip]", rsp = out(reg) rsp, rip = out(reg) rip,
             options(nomem, nostack, preserves_flags));
    }
    if !stack.contains(&rsp) {
        return Err("current stack pointer would be outside the new stack mapping");
    }

    let info_addr = (boot as *const BootInfo) as u64;
    let info_span = page_span(info_addr, mem::size_of::<BootInfo>() as u64)?;
    let map = &boot.memory_map;
    let map_span = page_span(map.address, map.byte_len)?;
    // SAFETY: The checked boot ABI retains the map and describes its initialized length.
    let bytes = unsafe { slice::from_raw_parts(map.address as *const u8, map.byte_len as usize) };
    let descriptors = map
        .descriptors(bytes)
        .ok_or("unreadable physical memory map")?;
    validate_physical_map(descriptors.clone())?;

    // SAFETY: init exclusively owns the static frame pool until it returns.
    let frame_pool = &raw mut FRAMES;
    let frames = unsafe { &mut *frame_pool };
    for span in descriptors.clone().filter_map(usable_span) {
        register_usable(frames, span, code.start..data.end)?;
    }
    if frames.usable_count() == 0 {
        return Err("physical map contains no managed conventional memory");
    }

    // SAFETY: The firmware still identity maps conventional memory, and we have
    // exclusive ownership of frames taken from it after ExitBootServices.
    let mut tables = unsafe { Tables::new(frames)? };
    // SAFETY: We only create mappings in the new inactive address space. The
    // running code, data, stack, and boot metadata are all mapped at the same VA.
    unsafe {
        for span in descriptors.filter_map(usable_span) {
            tables.map_identity(frames, span, Permissions::Writable)?;
        }
        tables.map_identity(frames, code.clone(), Permissions::Code)?;
        tables.map_identity(frames, rodata.clone(), Permissions::ReadOnly)?;
        let mut cursor = data.start;
        for guard in data_guards {
            if guard < cursor || guard >= data.end || guard % PAGE_SIZE != 0 {
                return Err("IST guard is outside writable kernel pages");
            }
            if cursor < guard {
                tables.map_identity(frames, cursor..guard, Permissions::Writable)?;
            }
            cursor = guard + PAGE_SIZE;
        }
        if cursor < data.end {
            tables.map_identity(frames, cursor..data.end, Permissions::Writable)?;
        }
        tables.map_identity(frames, stack, Permissions::Writable)?;
        tables.map_identity(frames, info_span, Permissions::ReadOnly)?;
        tables.map_identity(frames, map_span, Permissions::ReadOnly)?;
        if let Some(span) = boot.framebuffer.byte_span() {
            // The GOP scanout buffer is MMIO: writable, uncached, non-executable.
            tables.map_identity(frames, span, Permissions::Mmio)?;
        }

        for (address, permissions) in [
            (code.start, Permissions::Code),
            (rip, Permissions::Code),
            (rodata.start, Permissions::ReadOnly),
            (data.start, Permissions::Writable),
            (rsp, Permissions::Writable),
            (info_addr, Permissions::ReadOnly),
            (map.address, Permissions::ReadOnly),
            (tables.root_address(), Permissions::Writable),
        ] {
            if tables.mapping(address) != Some(permissions) {
                return Err("critical mapping failed pre-switch validation");
            }
        }
        for guard in ist.into_iter().chain([boot.stack_start]) {
            if tables.mapping(guard).is_some()
                || tables.mapping(guard + PAGE_SIZE) != Some(Permissions::Writable)
            {
                return Err("stack guard mapping failed pre-switch validation");
            }
        }
        tables.activate()?;
        probe_frames(frames, &tables)?;
    }
    ROOT.store(tables.root_address(), Ordering::SeqCst);
    ADDRESS_MASK.store(tables.address_mask(), Ordering::SeqCst);

    let _ = writeln!(
        serial,
        "VANTHEOR kernel: own CR3={:#018x} tables={}",
        tables.root_address(),
        tables.table_count()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: frames verified usable={} free={}",
        frames.usable_count(),
        frames.free_count()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: page permissions verified guards=4 ist2_guard={:#018x}",
        ist[1]
    );
    Ok(())
}

fn page_span(address: u64, size: u64) -> Result<Range<u64>, &'static str> {
    if size == 0 {
        return Err("empty retained boot allocation");
    }
    let last_byte = address
        .checked_add(size - 1)
        .ok_or("boot allocation overflow")?;
    let end = (last_byte & !(PAGE_SIZE - 1))
        .checked_add(PAGE_SIZE)
        .ok_or("boot allocation alignment overflow")?;
    Ok((address & !(PAGE_SIZE - 1))..end)
}

fn validate_physical_map(
    descriptors: impl Iterator<Item = MemoryDescriptor> + Clone,
) -> Result<(), &'static str> {
    for (index, descriptor) in descriptors.clone().enumerate() {
        let range = descriptor
            .physical_range()
            .ok_or("invalid physical memory descriptor")?;
        for previous in descriptors.clone().take(index) {
            let previous = previous
                .physical_range()
                .ok_or("invalid physical memory descriptor")?;
            if range.start < previous.end && previous.start < range.end {
                return Err("overlapping physical memory descriptors");
            }
        }
    }
    Ok(())
}

fn usable_span(descriptor: MemoryDescriptor) -> Option<Range<u64>> {
    if descriptor.kind != CONVENTIONAL_MEMORY || descriptor.attributes & EFI_MEMORY_RUNTIME != 0 {
        return None;
    }
    let original = descriptor.physical_range()?;
    let clipped = original.start.max(LOW_MEMORY_END)..original.end.min(MANAGED_LIMIT);
    (clipped.start < clipped.end).then_some(clipped)
}

/// Registers conventional memory while keeping the loaded kernel image out of
/// the allocator, so page-table or heap growth can never overwrite VANTHEOR itself.
fn register_usable(
    frames: &mut BootFrames,
    span: Range<u64>,
    kernel: Range<u64>,
) -> Result<(), &'static str> {
    if span.end <= kernel.start || span.start >= kernel.end {
        return frames.add_usable(span);
    }
    if span.start < kernel.start {
        frames.add_usable(span.start..kernel.start)?;
    }
    if kernel.end < span.end {
        frames.add_usable(kernel.end..span.end)?;
    }
    Ok(())
}

unsafe fn frames_mut() -> &'static mut BootFrames {
    // SAFETY: Callers hold FRAME_LOCK and must not alias this reference.
    unsafe { &mut *(&raw mut FRAMES) }
}

/// Allocates one owned 4 KiB physical frame after boot.
pub fn allocate_frame() -> Result<Frame, &'static str> {
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The interrupt-safe lock provides exclusive access.
    unsafe { frames_mut() }
        .allocate()
        .ok_or("out of physical memory")
}

/// Returns a frame previously obtained from [`allocate_frame`].
pub fn release_frame(frame: Frame) -> Result<(), &'static str> {
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The interrupt-safe lock provides exclusive access.
    unsafe { frames_mut() }.release(frame)
}

pub fn free_frame_count() -> usize {
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The interrupt-safe lock provides exclusive access.
    unsafe { frames_mut() }.free_count()
}

/// Records one additional owner for a frame shared between address spaces.
///
/// # Safety
/// The caller must hold [`FRAME_LOCK`] and pass an address inside the tracked
/// physical range that is currently mapped into a user address space.
pub(crate) unsafe fn retain_shared_frame(address: u64) -> Result<(), &'static str> {
    let index = usize::try_from(address / PAGE_SIZE).map_err(|_| "frame address overflow")?;
    if index >= TRACKED_FRAMES || address & (PAGE_SIZE - 1) != 0 {
        return Err("frame is outside the tracked physical range");
    }
    // SAFETY: The caller serializes access through FRAME_LOCK.
    let counts = unsafe { &mut *(&raw mut SHARE_COUNTS) };
    if counts[index] == u8::MAX {
        return Err("frame reference count overflow");
    }
    counts[index] += 1;
    Ok(())
}

/// Drops one owner and reports whether the last mapping of the frame is gone.
///
/// # Safety
/// The caller must hold [`FRAME_LOCK`] and balance every retained owner.
pub(crate) unsafe fn release_shared_frame(address: u64) -> Result<bool, &'static str> {
    let index = usize::try_from(address / PAGE_SIZE).map_err(|_| "frame address overflow")?;
    if index >= TRACKED_FRAMES || address & (PAGE_SIZE - 1) != 0 {
        return Err("frame is outside the tracked physical range");
    }
    // SAFETY: The caller serializes access through FRAME_LOCK.
    let counts = unsafe { &mut *(&raw mut SHARE_COUNTS) };
    if counts[index] == 0 {
        return Err("frame reference count underflow");
    }
    counts[index] -= 1;
    Ok(counts[index] == 0)
}

/// Resolves a write fault on a shared user page, returning `true` when the
/// faulting instruction may be retried.
///
/// A `fork` maps the parent's pages into both address spaces with write access
/// removed. The first write from either side lands here: the frame is copied,
/// the copy replaces the mapping as private and writable, and the shared frame
/// loses one owner. The same path serves supervisor writes, because the kernel
/// itself writes into user buffers on behalf of a process.
pub fn copy_on_write_fault(error: u64, address: u64) -> bool {
    const PRESENT: u64 = 1;
    const WRITE: u64 = 2;

    if error & (PRESENT | WRITE) != (PRESENT | WRITE) {
        return false;
    }
    if address < USER_BASE || address >= USER_BASE + USER_WINDOW_BYTES {
        return false;
    }
    let root = current_root();
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 || address_mask == 0 {
        return false;
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes frame and table edits on the bootstrap CPU,
    // and the root came straight out of CR3.
    match unsafe { paging::copy_on_write(frames_mut(), root, address_mask, address) } {
        Ok((shared, private)) => {
            // SAFETY: The lock is held, so the allocator count is stable.
            let free = unsafe { frames_mut() }.free_count();
            let faults = COW_FAULTS.fetch_add(1, Ordering::SeqCst) + 1;
            drop(_guard);
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR memory: cow page={address:#x} shared={shared:#x} private={private:#x} free={free} faults={faults} pid={}",
                crate::proc::current_pid()
            );
            true
        }
        Err(_) => false,
    }
}

/// Identity maps one device page (uncached) into the active address space.
pub fn map_mmio_page(address: u64) -> Result<(), &'static str> {
    if address & (PAGE_SIZE - 1) != 0 {
        return Err("MMIO address is not page aligned");
    }
    let root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The root describes the active VANTHEOR tables and the lock serializes
    // table edits on this single CPU.
    let mut tables = unsafe { Tables::from_active(root, address_mask) };
    // SAFETY: The active tables stay valid while the frame lock is held.
    if unsafe { tables.mapping(address) }.is_some() {
        // Existing RAM mappings are readable, so firmware tables that share a
        // page with conventional memory need no second mapping.
        return Ok(());
    }
    // SAFETY: Adding a previously absent identity mapping is safe while the
    // kernel owns the tables; other processors only cache translations.
    unsafe {
        tables.map_identity(
            frames_mut(),
            address..address + PAGE_SIZE,
            Permissions::Mmio,
        )?;
    }
    paging::flush_page(address);
    crate::smp::shootdown(address).map_err(|_| "MMIO shootdown failed")?;
    Ok(())
}

/// Identity maps one page below 1 MiB as writable data.
///
/// The real-mode trampoline an application processor starts from must live in
/// the first mebibyte, which the boot tables otherwise leave unmapped. The page
/// starts writable so the caller can copy the blob into it, and is switched to
/// code with [`remap_code_page`] before the STARTUP IPI is sent.
pub fn map_low_page(address: u64) -> Result<(), &'static str> {
    if address & (PAGE_SIZE - 1) != 0 || address >= LOW_MEMORY_END {
        return Err("bootstrap page must lie below 1 MiB");
    }
    let root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The root describes the active VANTHEOR tables and the lock serializes
    // table edits on this CPU.
    let mut tables = unsafe { Tables::from_active(root, address_mask) };
    // SAFETY: The active tables stay valid while the frame lock is held.
    if unsafe { tables.mapping(address) }.is_some() {
        return Ok(());
    }
    // SAFETY: Adding a previously absent identity mapping is safe while the
    // kernel owns the tables.
    unsafe {
        tables.map_identity(
            frames_mut(),
            address..address + PAGE_SIZE,
            Permissions::Writable,
        )?;
    }
    paging::flush_page(address);
    crate::smp::shootdown(address).map_err(|_| "bootstrap page shootdown failed")?;
    Ok(())
}

/// Turns an identity page back into writable data after it was executable.
///
/// Application processors are started one at a time, and each needs its own
/// patched copy of the trampoline. Rewriting that copy requires write access,
/// so the page alternates between code and data and is never both at once.
pub fn remap_data_page(address: u64) -> Result<(), &'static str> {
    if address & (PAGE_SIZE - 1) != 0 {
        return Err("data address is not page aligned");
    }
    let root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The root describes the active VANTHEOR tables and the lock serializes
    // table edits on this CPU.
    let mut tables = unsafe { Tables::from_active(root, address_mask) };
    // SAFETY: The active tables stay valid while the frame lock is held.
    unsafe { tables.reprotect(address, Permissions::Writable) }?;
    paging::flush_page(address);
    crate::smp::shootdown(address).map_err(|_| "data page shootdown failed")?;
    Ok(())
}

/// Turns an existing identity mapping into executable code.
///
/// The page must already be mapped. Only the attribute bits change, so the
/// frame stays in place and the page is never writable and executable at once.
pub fn remap_code_page(address: u64) -> Result<(), &'static str> {
    if address & (PAGE_SIZE - 1) != 0 {
        return Err("code address is not page aligned");
    }
    let root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The root describes the active VANTHEOR tables and the lock serializes
    // table edits on this single CPU.
    let mut tables = unsafe { Tables::from_active(root, address_mask) };
    // SAFETY: The active tables stay valid while the frame lock is held.
    unsafe { tables.reprotect(address, Permissions::Code) }?;
    paging::flush_page(address);
    crate::smp::shootdown(address).map_err(|_| "code page shootdown failed")?;
    Ok(())
}

/// A user address space created by [`create_user_space`].
pub struct UserSpace {
    pub root: u64,
    pub entry: u64,
    pub stack_top: u64,
}

/// Builds an inactive page-table root holding one flat user image.
pub fn create_user_space(code: &[u8]) -> Result<UserSpace, &'static str> {
    let kernel_root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if kernel_root == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes frame and table edits on the bootstrap CPU.
    let root = unsafe { paging::create_user_space(frames_mut(), kernel_root, address_mask, code)? };
    Ok(UserSpace {
        root,
        entry: USER_BASE,
        stack_top: USER_STACK_TOP,
    })
}

/// Builds an inactive user address space from page-granular ELF segments.
///
/// Every page address must lie in the fixed user window; the stack occupies
/// `stack_pages` writable pages directly below `stack_top`.
pub fn create_user_image_space(
    pages: &[UserPage<'_>],
    stack_top: u64,
    stack_pages: u64,
) -> Result<u64, &'static str> {
    let kernel_root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if kernel_root == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes frame and table edits on the bootstrap CPU.
    unsafe {
        paging::create_user_image_space(
            frames_mut(),
            kernel_root,
            address_mask,
            pages,
            stack_top,
            stack_pages,
        )
    }
}

/// Maps one zeroed anonymous page into an existing user root.
pub fn map_user_anonymous(root: u64, address: u64) -> Result<(), &'static str> {
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 || address_mask == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes table edits, and the root is a VANTHEOR user root.
    unsafe {
        paging::map_user_page(frames_mut(), root, address_mask, address)?;
    }
    paging::flush_page(address);
    Ok(())
}

/// Drops anonymous user pages and returns their frames to the pool.
///
/// This is the `munmap` half of the anonymous mapping API: a page that was
/// never mapped is skipped, so unmapping a hole is not an error, and every
/// released leaf flushes its TLB line before the frame is recycled.
pub fn unmap_user_range(address: u64, pages: u64) -> Result<u64, &'static str> {
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    let root = current_root();
    if root == 0 || address_mask == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes frame and table edits on the bootstrap CPU.
    unsafe { paging::unmap_user_range(frames_mut(), root, address_mask, address, pages) }
}

/// Allocates the zeroed frames a shared-memory segment owns.
///
/// Each frame starts with the segment as its only owner, so mapping it into one
/// or more address spaces adds references instead of moving ownership.
pub fn create_shared_frames(pages: usize) -> Result<Vec<u64>, &'static str> {
    if pages == 0 {
        return Err("shared segment must own at least one page");
    }
    let mut frames = Vec::with_capacity(pages);
    for _ in 0..pages {
        let frame = match allocate_frame() {
            Ok(frame) => frame,
            Err(error) => {
                let _ = release_shared_frames(&frames);
                return Err(error);
            }
        };
        let address = frame.address();
        let retained = {
            let _guard = FRAME_LOCK.lock();
            // SAFETY: The lock serializes frame ownership changes.
            unsafe {
                ptr::write_bytes(address as *mut u8, 0, PAGE_SIZE as usize);
                retain_shared_frame(address)
            }
        };
        if let Err(error) = retained {
            let _ = release_shared_frames(&frames);
            return Err(error);
        }
        frames.push(address);
    }
    Ok(frames)
}

/// Gives back the segment's own references, freeing frames nobody maps any more.
pub fn release_shared_frames(frames: &[u64]) -> Result<usize, &'static str> {
    let mut released = 0usize;
    for address in frames {
        let last = {
            let _guard = FRAME_LOCK.lock();
            // SAFETY: The segment held exactly one reference per frame.
            unsafe { release_shared_frame(*address)? }
        };
        if last {
            // SAFETY: The address came from an allocation this module handed out.
            release_frame(unsafe { Frame::from_address(*address) })?;
            released += 1;
        }
    }
    Ok(released)
}

/// Maps kernel-owned frames into the shared window of a user root.
pub fn map_user_shared(root: u64, frames: &[u64]) -> Result<u64, &'static str> {
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 || address_mask == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes table edits, and the root is a VANTHEOR user root.
    unsafe { paging::map_shared_pages(frames_mut(), root, address_mask, frames) }
}

/// Removes the shared segment that starts at `address` from a user root.
pub fn unmap_user_shared(root: u64, address: u64) -> Result<u64, &'static str> {
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 || address_mask == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes table edits, and the root is a VANTHEOR user root.
    unsafe { paging::unmap_shared_range(frames_mut(), root, address_mask, address) }
}

/// Deep-copies a user address space so a forked child owns its own memory.
///
/// The parent root stays active; the returned root shares every kernel mapping
/// and holds private copies of the user window pages and their tables.
pub fn clone_user_space(root: u64) -> Result<u64, &'static str> {
    let kernel_root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if kernel_root == 0 || address_mask == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The lock serializes frame and table edits on the bootstrap CPU.
    unsafe { paging::clone_user_root(frames_mut(), kernel_root, address_mask, root) }
}

/// Releases every frame owned by a user address space that is no longer active.
///
/// Returns the number of frames returned to the pool. The root must not be the
/// one currently loaded in CR3, which is why the scheduler tears roots down
/// only after switching back to the kernel root.
pub fn destroy_user_space(root: u64) -> Result<usize, &'static str> {
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if address_mask == 0 {
        return Err("page tables are not active");
    }
    let _guard = FRAME_LOCK.lock();
    // SAFETY: The caller guarantees the root is not in CR3.
    unsafe { paging::destroy_user_root(frames_mut(), root, address_mask) }
}

/// Returns the physical address of the page-table root currently in CR3.
pub fn current_root() -> u64 {
    let root: u64;
    // SAFETY: Reading CR3 is allowed in ring 0 and does not change translation.
    unsafe {
        asm!("mov {root}, cr3", root = out(reg) root,
             options(nomem, nostack, preserves_flags));
    }
    root & !(PAGE_SIZE - 1)
}

/// Switches CR3 to a root returned by [`create_user_space`].
///
/// # Safety
/// `root` must map all code, stacks, and data used after the switch, including
/// the kernel continuation that will run once the user program exits.
pub unsafe fn activate_root(root: u64) {
    // SAFETY: The caller guarantees the new root keeps the CPU's execution state mapped.
    unsafe {
        asm!("mov cr3, {root}", root = in(reg) root, options(nostack, preserves_flags));
    }
}

/// Returns the root that [`init`] activated for the kernel.
pub fn kernel_root() -> u64 {
    ROOT.load(Ordering::SeqCst)
}

/// Walks the active kernel address space and reports W^X compliance.
///
/// Fails if any leaf page is writable and executable at the same time, or if
/// no pages were found at all (which would mean the audit walked nothing).
pub fn audit_wx(serial: &mut SerialPort) -> Result<(), &'static str> {
    let root = ROOT.load(Ordering::SeqCst);
    let address_mask = ADDRESS_MASK.load(Ordering::SeqCst);
    if root == 0 || address_mask == 0 {
        return Err("page tables are not active");
    }
    // SAFETY: root and address_mask describe the active VANTHEOR address space.
    let tables = unsafe { Tables::from_active(root, address_mask) };
    // SAFETY: The active tables stay valid for the lifetime of the kernel.
    let audit = unsafe { tables.audit_wx() };
    let _ = writeln!(
        serial,
        "VANTHEOR security: wx audit pages={} executable={} writable={} violations={}",
        audit.pages, audit.executable, audit.writable, audit.violations
    );
    if audit.pages == 0 || audit.violations != 0 {
        return Err("page tables violate W^X");
    }
    Ok(())
}

unsafe fn probe_frames(frames: &mut BootFrames, tables: &Tables) -> Result<(), &'static str> {
    let free_count = frames.free_count();
    let first = frames
        .allocate()
        .ok_or("no physical frame left for self-test")?;
    let Some(second) = frames.allocate() else {
        frames.release(first)?;
        return Err("only one physical frame left for self-test");
    };
    let original = first.address();
    let other = second.address();
    // SAFETY: The allocated frames are unique, and the new address space maps
    // managed frames 1:1 as writable. Confirm those mappings before writing.
    let writes_ok = unsafe {
        if original == other
            || tables.mapping(original) != Some(Permissions::Writable)
            || tables.mapping(other) != Some(Permissions::Writable)
        {
            false
        } else {
            let first_word = original as *mut u64;
            let second_word = other as *mut u64;
            const FIRST: u64 = 0x4e4f_5641_5041_4745;
            const SECOND: u64 = !FIRST;
            ptr::write_volatile(first_word, FIRST);
            ptr::write_volatile(second_word, SECOND);
            let verified = ptr::read_volatile(first_word) == FIRST
                && ptr::read_volatile(second_word) == SECOND;
            ptr::write_volatile(first_word, 0);
            ptr::write_volatile(second_word, 0);
            verified
        }
    };

    frames.release(first)?;
    let recycled = frames
        .allocate()
        .ok_or("released frame could not be allocated")?;
    let reused = recycled.address() == original;
    frames.release(recycled)?;
    frames.release(second)?;
    if !writes_ok || !reused || frames.free_count() != free_count {
        return Err("physical frame writes or allocation accounting failed");
    }
    Ok(())
}
