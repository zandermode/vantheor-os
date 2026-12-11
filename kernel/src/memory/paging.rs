use core::{
    arch::{
        asm,
        x86_64::{__cpuid, CpuidResult},
    },
    ops::Range,
    ptr,
};

use vantheor_memory::{Frame, FrameAllocator};

const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const LOWER_CANONICAL_END: u64 = 1 << 47;
const INDEX_MASK: u64 = 0x1ff;

const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const NO_EXECUTE: u64 = 1 << 63;
/// Software bit marking a leaf whose writable mapping was withdrawn for
/// copy-on-write. Hardware ignores it; the fault handler uses it to tell a
/// shared page from a page that is read-only by design.
const COW: u64 = 1 << 9;
/// Software bit marking a leaf that maps an explicit shared-memory segment.
/// `fork` keeps such a leaf writable and shared instead of turning it into a
/// copy-on-write page, which is what makes the segment visible to both sides.
const SHARED: u64 = 1 << 10;
/// Page-size bit of a level-2 or level-1 entry: a huge mapping, never used for users.
const HUGE_PAGE: u64 = 1 << 7;

const CR0_PE: u64 = 1;
const CR0_PG: u64 = 1 << 31;
const CR0_WP: u64 = 1 << 16;
const CR4_PAE: u64 = 1 << 5;
const CR4_PGE: u64 = 1 << 7;
const CR4_LA57: u64 = 1 << 12;
const CR4_PCIDE: u64 = 1 << 17;
const CR4_PKS: u64 = 1 << 24;
const RFLAGS_IF: u64 = 1 << 9;
const EFER_MSR: u32 = 0xc000_0080;
const EFER_LMA: u64 = 1 << 10;
const EFER_NXE: u64 = 1 << 11;
const EXTENDED_FEATURES: u32 = 0x8000_0001;
const ADDRESS_SIZE: u32 = 0x8000_0008;
const CPUID_NX: u32 = 1 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Permissions {
    Code,
    ReadOnly,
    Writable,
    /// Uncached device memory such as the local APIC registers.
    Mmio,
}

impl Permissions {
    const fn bits(self) -> u64 {
        match self {
            Self::Code => PRESENT,
            Self::ReadOnly => PRESENT | NO_EXECUTE,
            Self::Writable => PRESENT | WRITABLE | NO_EXECUTE,
            Self::Mmio => PRESENT | WRITABLE | NO_EXECUTE | WRITE_THROUGH | CACHE_DISABLE,
        }
    }
}

// Compile-time W^X invariant: no permission may be both writable and executable,
// and every non-code page must carry NX.
const _: () = {
    assert!(Permissions::Code.bits() & WRITABLE == 0);
    assert!(Permissions::Code.bits() & NO_EXECUTE == 0);
    assert!(Permissions::ReadOnly.bits() & NO_EXECUTE != 0);
    assert!(Permissions::Writable.bits() & NO_EXECUTE != 0);
    assert!(Permissions::Writable.bits() & WRITABLE != 0);
    assert!(Permissions::Mmio.bits() & NO_EXECUTE != 0);
};

/// Single-CPU bootstrap tables backed by frames pinned for the kernel lifetime.
pub(super) struct Tables {
    root: u64,
    count: usize,
    address_mask: u64,
}

impl Tables {
    /// # Safety
    /// Allocator frames must be identity mapped, writable and exclusively owned by VANTHEOR.
    pub(super) unsafe fn new<const WORDS: usize>(
        frames: &mut FrameAllocator<WORDS>,
    ) -> Result<Self, &'static str> {
        let max_extended = cpuid(0x8000_0000).eax;
        let physical_bits = if max_extended >= ADDRESS_SIZE {
            cpuid(ADDRESS_SIZE).eax & 0xff
        } else {
            36 // Legacy PAE physical width when CPUID has no address-size report.
        };
        if !(32..=52).contains(&physical_bits) {
            return Err("unsupported physical address width");
        }

        let address_mask = ((1u64 << physical_bits) - 1) & !PAGE_MASK;
        // SAFETY: The caller provides writable, identity-mapped allocator frames.
        let root = unsafe { allocate_table(frames, address_mask) }?;
        Ok(Self {
            root,
            count: 1,
            address_mask,
        })
    }

    /// Installs pages in an inactive root. A partially installed range after an
    /// error remains inactive and usable for diagnostic walks.
    ///
    /// # Safety
    /// Backing frames must remain mapped as in `new`. Call only before `activate`.
    pub(super) unsafe fn map_identity<const WORDS: usize>(
        &mut self,
        frames: &mut FrameAllocator<WORDS>,
        range: Range<u64>,
        permissions: Permissions,
    ) -> Result<(), &'static str> {
        if range.start > range.end
            || (range.start | range.end) & PAGE_MASK != 0
            || range.end > self.identity_limit()
        {
            return Err("invalid 4 KiB identity-mapping range");
        }

        for address in range.step_by(PAGE_SIZE as usize) {
            let [l4, l3, l2, l1] = indices(address);
            let mut table = self.root;
            for index in [l4, l3, l2] {
                // SAFETY: The root is pinned and each verified intermediate entry names a live table.
                table = unsafe { self.next_or_create(table, index, frames) }?;
            }

            // SAFETY: The final table is mapped, and the 9-bit index is in bounds.
            let leaf = unsafe { entry_pointer(table, l1) };
            let desired = address | permissions.bits();
            // SAFETY: The inactive table backing memory remains writable and valid.
            let old = unsafe { ptr::read_volatile(leaf) };
            if old == 0 {
                // SAFETY: The bootstrap caller exclusively controls the inactive table.
                unsafe { ptr::write_volatile(leaf, desired) };
            } else if old & !(ACCESSED | DIRTY) != desired {
                return Err("conflicting 4 KiB identity mapping");
            }
        }
        Ok(())
    }

    /// Replaces the permissions of an existing identity leaf.
    ///
    /// # Safety
    /// All table frames must still be valid at their identity addresses, and no
    /// other CPU may be using the page while its permissions change.
    pub(super) unsafe fn reprotect(
        &mut self,
        address: u64,
        permissions: Permissions,
    ) -> Result<(), &'static str> {
        if address & PAGE_MASK != 0 || address >= self.identity_limit() {
            return Err("invalid page-aligned identity address");
        }
        let [l4, l3, l2, l1] = indices(address);
        let mut table = self.root;
        for index in [l4, l3, l2] {
            // SAFETY: The table was built by this module and remains identity mapped.
            let entry = unsafe { ptr::read_volatile(entry_pointer(table, index)) };
            table = self.branch_address(entry)?;
        }
        // SAFETY: The final table is pinned and `l1` names one valid entry.
        let leaf = unsafe { entry_pointer(table, l1) };
        // SAFETY: The leaf belongs to the active identity map.
        let old = unsafe { ptr::read_volatile(leaf) };
        if old & PRESENT == 0 || old & self.address_mask != address & self.address_mask {
            return Err("page has no identity mapping to reprotect");
        }
        // SAFETY: Only the attribute bits change; the frame stays the same.
        unsafe {
            ptr::write_volatile(
                leaf,
                (old & self.address_mask) | permissions.bits(),
            )
        };
        Ok(())
    }

    /// # Safety
    /// All table frames must still be valid at their identity addresses.
    pub(super) unsafe fn mapping(&self, address: u64) -> Option<Permissions> {
        if address >= self.identity_limit() {
            return None;
        }
        let [l4, l3, l2, l1] = indices(address);
        let mut table = self.root;
        for index in [l4, l3, l2] {
            // SAFETY: The table was constructed here and remains identity mapped.
            let entry = unsafe { ptr::read_volatile(entry_pointer(table, index)) };
            table = self.branch_address(entry).ok()?;
        }
        // SAFETY: The last table is pinned and l1 designates a single valid entry.
        let leaf = unsafe { ptr::read_volatile(entry_pointer(table, l1)) };
        let physical = address & !PAGE_MASK;
        [
            Permissions::Code,
            Permissions::ReadOnly,
            Permissions::Writable,
            Permissions::Mmio,
        ]
        .into_iter()
        .find(|permission| leaf & !(ACCESSED | DIRTY) == physical | permission.bits())
    }

    /// Views the already active tables so pages can be added after activation.
    ///
    /// # Safety
    /// `root` and `address_mask` must describe the active VANTHEOR address space.
    pub(super) unsafe fn from_active(root: u64, address_mask: u64) -> Self {
        Self {
            root,
            count: 0,
            address_mask,
        }
    }

    pub(super) fn address_mask(&self) -> u64 {
        self.address_mask
    }

    /// # Safety
    /// Ring 0 must have interrupts masked. The new tables must preserve the live
    /// code, stack, descriptor tables, and all data needed after switching CR3.
    pub(super) unsafe fn activate(&self) -> Result<(), &'static str> {
        let max_extended = cpuid(0x8000_0000).eax;
        if max_extended < EXTENDED_FEATURES {
            return Err("NX hardware support is required");
        }
        if cpuid(EXTENDED_FEATURES).edx & CPUID_NX == 0 {
            return Err("NX hardware support is required");
        }

        let cr0: u64;
        let cr4: u64;
        let flags: u64;
        // SAFETY: The caller runs with privilege to read the paging controls.
        unsafe {
            asm!(
                "mov {cr0}, cr0", "mov {cr4}, cr4", "pushfq", "pop {flags}",
                cr0 = out(reg) cr0, cr4 = out(reg) cr4, flags = out(reg) flags,
                options(preserves_flags),
            );
        }
        // SAFETY: EFER is available in long mode, and the caller runs in ring 0.
        let efer = unsafe { read_efer() };
        if (cr0 & (CR0_PE | CR0_PG)) != (CR0_PE | CR0_PG)
            || cr4 & CR4_PAE == 0
            || cr4 & (CR4_LA57 | CR4_PCIDE | CR4_PKS) != 0
            || efer & EFER_LMA == 0
            || flags & RFLAGS_IF != 0
        {
            return Err("unsupported inherited paging control state");
        }

        if efer & EFER_NXE == 0 {
            // SAFETY: NX support was confirmed. Preserve the other EFER flags.
            unsafe { write_efer(efer | EFER_NXE) };
        }

        // Disable PGE across the switch so inherited global translations do not
        // bypass VANTHEOR's leaf permissions or the deliberately absent guard pages.
        let active_root: u64;
        let active_cr0: u64;
        // SAFETY: All surviving execution state is mapped in the finished tables.
        // The memory clobber keeps the table writes ordered before CR3 activation.
        unsafe {
            asm!(
                "mov cr4, {cr4_without_globals}",
                "mov cr3, {root}",
                "mov cr0, {protected_cr0}",
                "mov cr4, {original_cr4}",
                "mov {active_root}, cr3",
                "mov {active_cr0}, cr0",
                cr4_without_globals = in(reg) cr4 & !CR4_PGE,
                root = in(reg) self.root,
                protected_cr0 = in(reg) cr0 | CR0_WP,
                original_cr4 = in(reg) cr4,
                active_root = lateout(reg) active_root,
                active_cr0 = lateout(reg) active_cr0,
                options(nostack, preserves_flags),
            );
        }
        // SAFETY: EFER remains available after changing the page-table root.
        if active_root != self.root
            || active_cr0 & CR0_WP == 0
            || unsafe { read_efer() } & EFER_NXE == 0
        {
            return Err("CR3, write-protect, or NX readback failed");
        }
        Ok(())
    }

    pub(super) fn root_address(&self) -> u64 {
        self.root
    }

    pub(super) fn table_count(&self) -> usize {
        self.count
    }

    fn identity_limit(&self) -> u64 {
        (self.address_mask + PAGE_SIZE).min(LOWER_CANONICAL_END)
    }

    fn branch_address(&self, entry: u64) -> Result<u64, &'static str> {
        let address = entry & self.address_mask;
        if entry & !(self.address_mask | ACCESSED) != (PRESENT | WRITABLE) || address == 0 {
            return Err("invalid intermediate page-table entry");
        }
        Ok(address)
    }

    unsafe fn next_or_create<const WORDS: usize>(
        &mut self,
        table: u64,
        index: usize,
        frames: &mut FrameAllocator<WORDS>,
    ) -> Result<u64, &'static str> {
        // SAFETY: The caller provides a pinned table and a valid entry index.
        let entry = unsafe { entry_pointer(table, index) };
        // SAFETY: The entry is valid for a single volatile u64 read.
        let old = unsafe { ptr::read_volatile(entry) };
        if old != 0 {
            return self.branch_address(old);
        }

        // SAFETY: Frame allocator storage remains identity mapped throughout the build.
        let child = unsafe { allocate_table(frames, self.address_mask) }?;
        // SAFETY: The table is inactive and the newly zeroed frame remains pinned.
        unsafe { ptr::write_volatile(entry, child | PRESENT | WRITABLE) };
        self.count += 1;
        Ok(child)
    }
}

/// Counts of the leaf mappings observed by a W^X page-table audit.
pub(super) struct WxAudit {
    pub(super) pages: u64,
    pub(super) executable: u64,
    pub(super) writable: u64,
    pub(super) violations: u64,
}

impl Tables {
    /// Walks every present leaf in the active address space and counts pages
    /// that are simultaneously writable and executable.
    ///
    /// # Safety
    /// All table frames reachable from `self.root` must still be identity mapped.
    pub(super) unsafe fn audit_wx(&self) -> WxAudit {
        let mut audit = WxAudit {
            pages: 0,
            executable: 0,
            writable: 0,
            violations: 0,
        };
        // SAFETY: Forwarded from the caller.
        unsafe { self.walk_wx(self.root, 0, &mut audit) };
        audit
    }

    unsafe fn walk_wx(&self, table: u64, depth: usize, audit: &mut WxAudit) {
        for index in 0..512 {
            // SAFETY: The table is a pinned, identity-mapped page-table frame.
            let entry = unsafe { ptr::read_volatile(entry_pointer(table, index)) };
            if entry & PRESENT == 0 {
                continue;
            }
            let executable = entry & NO_EXECUTE == 0;
            let writable = entry & WRITABLE != 0;
            // Level 1 entries and 1 GiB / 2 MiB huge pages terminate the walk.
            if depth == 3 || ((depth == 1 || depth == 2) && entry & (1 << 7) != 0) {
                audit.pages += 1;
                if executable {
                    audit.executable += 1;
                }
                if writable {
                    audit.writable += 1;
                }
                if executable && writable {
                    audit.violations += 1;
                }
                continue;
            }
            let next = entry & self.address_mask;
            if next == 0 {
                continue;
            }
            // SAFETY: A present non-leaf entry names the next live table level.
            unsafe { self.walk_wx(next, depth + 1, audit) };
        }
    }
}

/// One 4 KiB slice of an executable image destined for a user address.
#[derive(Clone, Copy)]
pub struct UserPage<'a> {
    pub address: u64,
    pub bytes: &'a [u8],
    pub executable: bool,
    pub writable: bool,
}

/// Builds an inactive user address space that shares every kernel mapping and
/// adds one executable code page plus fixed writable stack pages in L4 slot 1.
///
/// # Safety
/// `kernel_root` must be the active VANTHEOR root and every frame handed out by the
/// allocator must stay identity mapped and writable while the space is built.
pub(super) unsafe fn create_user_space<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    kernel_root: u64,
    address_mask: u64,
    code: &[u8],
) -> Result<u64, &'static str> {
    use super::{USER_BASE, USER_STACK_PAGES, USER_STACK_TOP};

    if code.is_empty() || code.len() > PAGE_SIZE as usize {
        return Err("user image must fit in one code page");
    }
    let pages = [UserPage {
        address: USER_BASE,
        bytes: code,
        executable: true,
        writable: false,
    }];
    // SAFETY: Forwarded from the caller.
    unsafe {
        create_user_image_space(
            frames,
            kernel_root,
            address_mask,
            &pages,
            USER_STACK_TOP,
            USER_STACK_PAGES,
        )
    }
}

/// Builds an inactive user address space from page-granular image slices.
///
/// All image addresses must fall inside the 2 MiB user window at `USER_BASE`;
/// the stack occupies `stack_pages` writable pages directly below `stack_top`.
///
/// # Safety
/// `kernel_root` must be the active VANTHEOR root and every frame handed out by the
/// allocator must stay identity mapped and writable while the space is built.
pub(super) unsafe fn create_user_image_space<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    kernel_root: u64,
    address_mask: u64,
    pages: &[UserPage<'_>],
    stack_top: u64,
    stack_pages: u64,
) -> Result<u64, &'static str> {
    use super::{USER_BASE, USER_WINDOW_BYTES};

    if pages.is_empty() {
        return Err("user image has no mapped pages");
    }
    if kernel_root == 0 || kernel_root & PAGE_MASK != 0 || kernel_root >= LOWER_CANONICAL_END {
        return Err("kernel page tables are not active");
    }
    let window_end = USER_BASE
        .checked_add(USER_WINDOW_BYTES)
        .ok_or("user window overflow")?;
    if stack_pages == 0
        || stack_top & PAGE_MASK != 0
        || stack_top > window_end
        || stack_top < USER_BASE + stack_pages * PAGE_SIZE
    {
        return Err("user stack is outside the user window");
    }
    for page in pages {
        if page.address & PAGE_MASK != 0
            || page.address < USER_BASE
            || page.address >= window_end
            || page.bytes.len() > PAGE_SIZE as usize
        {
            return Err("user image page is outside the user window");
        }
    }

    // SAFETY: Every table below is a fresh, zeroed, identity-mapped allocation.
    unsafe {
        let root = allocate_table(frames, address_mask)?;
        for index in 0..512 {
            let entry = ptr::read_volatile((kernel_root as *const u64).add(index));
            ptr::write_volatile((root as *mut u64).add(index), entry);
        }
        // The user branch owns L4 slot 1 exclusively; kernel maps stay below 4 GiB.
        let pdpt = allocate_table(frames, address_mask)?;
        ptr::write_volatile((root as *mut u64).add(1), pdpt | PRESENT | WRITABLE | USER);
        let pd = allocate_table(frames, address_mask)?;
        ptr::write_volatile(pdpt as *mut u64, pd | PRESENT | WRITABLE | USER);
        let pt = allocate_table(frames, address_mask)?;
        ptr::write_volatile(pd as *mut u64, pt | PRESENT | WRITABLE | USER);

        for page in pages {
            let physical = allocate_user_frame(frames, address_mask)?;
            ptr::write_bytes(physical as *mut u8, 0, PAGE_SIZE as usize);
            ptr::copy_nonoverlapping(page.bytes.as_ptr(), physical as *mut u8, page.bytes.len());
            let leaf = entry_pointer(pt, indices(page.address)[3]);
            ptr::write_volatile(
                leaf,
                physical
                    | PRESENT
                    | USER
                    | if page.writable { WRITABLE } else { 0 }
                    | if page.executable { 0 } else { NO_EXECUTE },
            );
        }

        for index in 1..=stack_pages {
            let address = stack_top - index * PAGE_SIZE;
            let physical = allocate_user_frame(frames, address_mask)?;
            ptr::write_bytes(physical as *mut u8, 0, PAGE_SIZE as usize);
            let leaf = entry_pointer(pt, indices(address)[3]);
            ptr::write_volatile(leaf, physical | PRESENT | WRITABLE | USER | NO_EXECUTE);
        }
        Ok(root)
    }
}

/// Adds one zeroed anonymous page to a user root built by this module.
///
/// # Safety
/// `root` must be a user root whose tables remain identity mapped; callers hold
/// the frame lock so table and frame edits stay serialized.
pub(super) unsafe fn map_user_page<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    root: u64,
    address_mask: u64,
    address: u64,
) -> Result<(), &'static str> {
    use super::{USER_BASE, USER_WINDOW_BYTES};

    if root == 0 || root & PAGE_MASK != 0 || root >= LOWER_CANONICAL_END {
        return Err("user page tables are not active");
    }
    if address & PAGE_MASK != 0 || address < USER_BASE || address >= USER_BASE + USER_WINDOW_BYTES {
        return Err("anonymous mapping is outside the user window");
    }
    // SAFETY: Forwarded from the caller; the root is live and tables are mapped.
    unsafe {
        let pt = user_window(root, address_mask)?;
        let leaf = entry_pointer(pt, indices(address)[3]);
        if ptr::read_volatile(leaf) != 0 {
            return Err("anonymous mapping is already present");
        }
        let physical = allocate_user_frame(frames, address_mask)?;
        ptr::write_bytes(physical as *mut u8, 0, PAGE_SIZE as usize);
        ptr::write_volatile(leaf, physical | PRESENT | WRITABLE | USER | NO_EXECUTE);
        Ok(())
    }
}

/// Maps kernel-owned frames into the shared window of a user root.
///
/// The segment is placed at the first run of absent leaves in
/// [`USER_SHARED_BASE`..`USER_SHARED_END`], so a process can map several segments
/// and find them again through the returned base address. Every leaf is left
/// writable and marked [`SHARED`], and each physical frame gains one owner.
///
/// # Safety
/// `root` must be a user root whose tables are identity mapped, `pages` must be
/// kernel-owned frames, and the caller must serialize frame and table edits.
pub(super) unsafe fn map_shared_pages<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    root: u64,
    address_mask: u64,
    pages: &[u64],
) -> Result<u64, &'static str> {
    use super::{USER_SHARED_BASE, USER_SHARED_END};

    if root == 0 || root & PAGE_MASK != 0 || root >= LOWER_CANONICAL_END {
        return Err("user page tables are not active");
    }
    if pages.is_empty() || pages.len() as u64 * PAGE_SIZE > USER_SHARED_END - USER_SHARED_BASE {
        return Err("shared segment does not fit the shared window");
    }
    if pages
        .iter()
        .any(|physical| *physical == 0 || physical & PAGE_MASK != 0 || *physical >= LOWER_CANONICAL_END)
    {
        return Err("shared segment frame is not page aligned");
    }
    // SAFETY: Forwarded from the caller; the root is live and tables are mapped.
    unsafe {
        let pt = user_window(root, address_mask)?;
        let span = pages.len() as u64 * PAGE_SIZE;
        let mut base = USER_SHARED_BASE;
        while base + span <= USER_SHARED_END {
            let free = (0..pages.len()).all(|index| {
                let address = base + index as u64 * PAGE_SIZE;
                ptr::read_volatile(entry_pointer(pt, indices(address)[3])) == 0
            });
            if free {
                break;
            }
            base += PAGE_SIZE;
        }
        if base + span > USER_SHARED_END {
            return Err("shared window has no free range");
        }
        for (index, physical) in pages.iter().enumerate() {
            let address = base + index as u64 * PAGE_SIZE;
            super::retain_shared_frame(*physical)?;
            let leaf = entry_pointer(pt, indices(address)[3]);
            ptr::write_volatile(
                leaf,
                *physical | PRESENT | WRITABLE | USER | NO_EXECUTE | SHARED,
            );
            flush_page(address);
        }
        let _ = frames;
        Ok(base)
    }
}

/// Removes the shared segment that starts at `address`.
///
/// Every consecutive [`SHARED`] leaf above `address` is dropped in one call, so a
/// program unmaps a whole segment without tracking its page count. The frames
/// stay allocated until the segment itself is closed or the last owner goes.
///
/// # Safety
/// `root` must be a live user root, not the one in CR3, and the caller must
/// serialize frame and table edits.
pub(super) unsafe fn unmap_shared_range<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    root: u64,
    address_mask: u64,
    address: u64,
) -> Result<u64, &'static str> {
    use super::{USER_BASE, USER_WINDOW_BYTES};

    if address & PAGE_MASK != 0 || address < USER_BASE || address >= USER_BASE + USER_WINDOW_BYTES {
        return Err("shared unmap is outside the user window");
    }
    // SAFETY: Forwarded from the caller; the root is live and tables are mapped.
    unsafe {
        let pt = user_window(root, address_mask)?;
        let mut page = address;
        let mut removed = 0u64;
        while page < USER_BASE + USER_WINDOW_BYTES {
            let leaf = entry_pointer(pt, indices(page)[3]);
            let entry = ptr::read_volatile(leaf);
            if entry & (PRESENT | SHARED) != (PRESENT | SHARED) {
                break;
            }
            let physical = entry & address_mask;
            ptr::write_volatile(leaf, 0);
            flush_page(page);
            if super::release_shared_frame(physical)? {
                frames.release(Frame::from_address(physical))?;
            }
            removed += 1;
            page += PAGE_SIZE;
        }
        if removed == 0 {
            return Err("no shared mapping starts at that address");
        }
        Ok(removed)
    }
}

/// Removes private anonymous pages from a live user root.
///
/// Unlike [`unmap_shared_range`] this accepts any present user leaf, which is
/// what `munmap` sees for pages `mmap` mapped privately; shared leaves still go
/// through the shared reference count so a segment outlives one unmapping.
///
/// # Safety
/// `root` must be a live user root and the caller must serialize frame and
/// table edits.
pub(super) unsafe fn unmap_user_range<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    root: u64,
    address_mask: u64,
    address: u64,
    pages: u64,
) -> Result<u64, &'static str> {
    use super::{USER_BASE, USER_WINDOW_BYTES};

    if pages == 0 || address & PAGE_MASK != 0 || address < USER_BASE {
        return Err("unmap is outside the user window");
    }
    let span = pages
        .checked_mul(PAGE_SIZE)
        .ok_or("unmap length overflow")?;
    let end = address
        .checked_add(span)
        .ok_or("unmap length overflow")?;
    if end > USER_BASE + USER_WINDOW_BYTES {
        return Err("unmap is outside the user window");
    }
    // SAFETY: Forwarded from the caller; the root is live and tables are mapped.
    unsafe {
        let pt = user_window(root, address_mask)?;
        let mut removed = 0u64;
        let mut page = address;
        for _ in 0..pages {
            let leaf = entry_pointer(pt, indices(page)[3]);
            let entry = ptr::read_volatile(leaf);
            if entry & PRESENT != 0 {
                let physical = entry & address_mask;
                ptr::write_volatile(leaf, 0);
                flush_page(page);
                if entry & SHARED != 0 {
                    if super::release_shared_frame(physical)? {
                        frames.release(Frame::from_address(physical))?;
                    }
                } else {
                    frames.release(Frame::from_address(physical))?;
                }
                removed += 1;
            }
            page += PAGE_SIZE;
        }
        Ok(removed)
    }
}

/// Forks a user address space: the child keeps every kernel mapping and its own
/// page tables, but shares the parent's pages read-only.
///
/// Each writable leaf loses write access in both roots and gains the [`COW`]
/// software bit, so the first write from either side is turned into a private
/// copy by [`copy_on_write`]. Pages that were already read-only are shared
/// unchanged. The physical frame reference count grows by one per shared page.
///
/// # Safety
/// Both roots must be VANTHEOR page-table roots whose frames stay identity
/// mapped, and the caller must serialize frame and table edits.
pub(super) unsafe fn clone_user_root<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    kernel_root: u64,
    address_mask: u64,
    parent_root: u64,
) -> Result<u64, &'static str> {
    if kernel_root == 0 || kernel_root & PAGE_MASK != 0 || kernel_root >= LOWER_CANONICAL_END {
        return Err("kernel page tables are not active");
    }
    if parent_root == 0 || parent_root & PAGE_MASK != 0 || parent_root >= LOWER_CANONICAL_END {
        return Err("parent address space is not valid");
    }

    // SAFETY: Every table belongs to a live VANTHEOR root, and each new frame is
    // a fresh zeroed allocation in identity-mapped RAM.
    unsafe {
        let root = allocate_table(frames, address_mask)?;
        for index in 0..512 {
            let entry = ptr::read_volatile((kernel_root as *const u64).add(index));
            ptr::write_volatile((root as *mut u64).add(index), entry);
        }
        match share_user_window(frames, address_mask, parent_root, root) {
            Ok(()) => Ok(root),
            Err(error) => {
                // The child root may hold a partial tree; releasing it also
                // drops the references already taken on shared frames.
                let _ = destroy_user_root(frames, root, address_mask);
                Err(error)
            }
        }
    }
}

/// Builds the child's user-window tables and shares every present leaf with the
/// parent, withdrawing write access from both sides.
///
/// # Safety
/// Both roots must be live VANTHEOR roots with identity-mapped tables, and the
/// caller must serialize frame and table edits.
unsafe fn share_user_window<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    address_mask: u64,
    parent_root: u64,
    root: u64,
) -> Result<(), &'static str> {
    use super::USER_BASE;

    // SAFETY: Forwarded from the caller.
    unsafe {
        let slot = indices(USER_BASE)[0];
        let parent_pdpt_entry = ptr::read_volatile((parent_root as *const u64).add(slot));
        if parent_pdpt_entry & PRESENT == 0 {
            return Err("parent has no user window");
        }
        let parent_pdpt = parent_pdpt_entry & address_mask;
        let pdpt = allocate_table(frames, address_mask)?;
        ptr::write_volatile(
            (root as *mut u64).add(slot),
            pdpt | PRESENT | WRITABLE | USER,
        );

        for pdpt_index in 0..512 {
            let parent_pd_entry = ptr::read_volatile((parent_pdpt as *const u64).add(pdpt_index));
            if parent_pd_entry & PRESENT == 0 {
                continue;
            }
            if parent_pd_entry & HUGE_PAGE != 0 {
                return Err("huge user pages cannot be forked");
            }
            let parent_pd = parent_pd_entry & address_mask;
            let pd = allocate_table(frames, address_mask)?;
            ptr::write_volatile(
                (pdpt as *mut u64).add(pdpt_index),
                pd | PRESENT | WRITABLE | USER,
            );

            for pd_index in 0..512 {
                let parent_pt_entry = ptr::read_volatile((parent_pd as *const u64).add(pd_index));
                if parent_pt_entry & PRESENT == 0 {
                    continue;
                }
                if parent_pt_entry & HUGE_PAGE != 0 {
                    return Err("huge user pages cannot be forked");
                }
                let parent_pt = parent_pt_entry & address_mask;
                let pt = allocate_table(frames, address_mask)?;
                ptr::write_volatile(
                    (pd as *mut u64).add(pd_index),
                    pt | PRESENT | WRITABLE | USER,
                );

                for pt_index in 0..512 {
                    let parent_leaf = entry_pointer(parent_pt, pt_index);
                    let leaf = ptr::read_volatile(parent_leaf);
                    if leaf & PRESENT == 0 {
                        continue;
                    }
                    let source = leaf & address_mask;
                    if source == 0 {
                        return Err("user page has no physical frame");
                    }
                    super::retain_shared_frame(source)?;
                    // Only a page that was writable becomes copy-on-write. Code
                    // and read-only data are shared as they are, so a write to
                    // them stays a fatal fault instead of minting a writable
                    // copy of an executable page. An explicit shared segment keeps
                    // its write access in both address spaces instead.
                    let shared_memory = leaf & SHARED != 0;
                    let cow = !shared_memory && leaf & (WRITABLE | COW) != 0;
                    let mut shared = (leaf & (USER | NO_EXECUTE | SHARED)) | PRESENT;
                    if shared_memory {
                        shared |= WRITABLE;
                    }
                    if cow {
                        shared |= COW;
                    }
                    ptr::write_volatile(entry_pointer(pt, pt_index), source | shared);
                    ptr::write_volatile(parent_leaf, source | shared);
                    let address = USER_BASE
                        + ((pdpt_index as u64) << 30)
                        + ((pd_index as u64) << 21)
                        + ((pt_index as u64) << 12);
                    flush_page(address);
                }
            }
        }
        Ok(())
    }
}

/// Completes a copy-on-write fault by giving the active address space a private
/// writable copy of the page that holds `address`.
///
/// Returns the shared frame and the private replacement, or an error when the
/// fault is not a copy-on-write fault (for example a page that is read-only by
/// design, which must stay fatal).
///
/// # Safety
/// `root` must be the root currently loaded in CR3, its tables identity mapped,
/// and the caller must serialize frame and table edits.
pub(super) unsafe fn copy_on_write<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    root: u64,
    address_mask: u64,
    address: u64,
) -> Result<(u64, u64), &'static str> {
    use super::{USER_BASE, USER_WINDOW_BYTES};

    if address < USER_BASE || address >= USER_BASE + USER_WINDOW_BYTES {
        return Err("fault address is outside the user window");
    }
    let page = address & !PAGE_MASK;
    // SAFETY: Forwarded from the caller; the root is live and tables are mapped.
    unsafe {
        let pt = user_window(root, address_mask)?;
        let leaf = entry_pointer(pt, indices(page)[3]);
        let entry = ptr::read_volatile(leaf);
        if entry & PRESENT == 0 {
            return Err("copy-on-write fault on an absent page");
        }
        if entry & COW == 0 {
            return Err("page is read-only by design");
        }
        if entry & WRITABLE != 0 {
            return Err("copy-on-write page is already writable");
        }
        // W^X stays intact: a writable private copy is never made executable.
        if entry & NO_EXECUTE == 0 {
            return Err("copy-on-write on an executable page");
        }
        let shared = entry & address_mask;
        if shared == 0 {
            return Err("user page has no physical frame");
        }
        let private = allocate_user_frame(frames, address_mask)?;
        ptr::copy_nonoverlapping(shared as *const u8, private as *mut u8, PAGE_SIZE as usize);
        let flags = (entry & (USER | NO_EXECUTE)) | PRESENT | WRITABLE;
        ptr::write_volatile(leaf, private | flags);
        flush_page(page);
        if super::release_shared_frame(shared)? {
            frames.release(Frame::from_address(shared))?;
        }
        Ok((shared, private))
    }
}

/// Releases every frame a user root owns: the pages in its user window, the
/// tables under that window, and the root table itself. Kernel mappings are
/// shared with the kernel root and are left untouched.
///
/// # Safety
/// The root must not be the one currently loaded in CR3, and it must have been
/// built by this module. The caller must serialize frame and table edits.
pub(super) unsafe fn destroy_user_root<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    root: u64,
    address_mask: u64,
) -> Result<usize, &'static str> {
    use super::USER_BASE;

    if root == 0 || root & PAGE_MASK != 0 || root >= LOWER_CANONICAL_END {
        return Err("user address space is not valid");
    }

    let mut released = 0usize;
    // SAFETY: The tables are live VANTHEOR tables and each listed frame was
    // allocated exactly once for this address space.
    unsafe {
        let slot = indices(USER_BASE)[0];
        let pdpt_entry = ptr::read_volatile((root as *const u64).add(slot));
        if pdpt_entry & PRESENT != 0 {
            let pdpt = pdpt_entry & address_mask;
            for pdpt_index in 0..512 {
                let pd_entry = ptr::read_volatile((pdpt as *const u64).add(pdpt_index));
                if pd_entry & PRESENT == 0 {
                    continue;
                }
                if pd_entry & HUGE_PAGE != 0 {
                    return Err("huge user pages cannot be released");
                }
                let pd = pd_entry & address_mask;
                for pd_index in 0..512 {
                    let pt_entry = ptr::read_volatile((pd as *const u64).add(pd_index));
                    if pt_entry & PRESENT == 0 {
                        continue;
                    }
                    if pt_entry & HUGE_PAGE != 0 {
                        return Err("huge user pages cannot be released");
                    }
                    let pt = pt_entry & address_mask;
                    for pt_index in 0..512 {
                        let leaf = ptr::read_volatile((pt as *const u64).add(pt_index));
                        if leaf & PRESENT == 0 {
                            continue;
                        }
                        let physical = leaf & address_mask;
                        if physical == 0 {
                            return Err("user page has no physical frame");
                        }
                        // A page shared by a fork is only returned once the last
                        // address space mapping it goes away.
                        if super::release_shared_frame(physical)? {
                            frames.release(Frame::from_address(physical))?;
                        }
                        released += 1;
                    }
                    frames.release(Frame::from_address(pt))?;
                    released += 1;
                }
                frames.release(Frame::from_address(pd))?;
                released += 1;
            }
            frames.release(Frame::from_address(pdpt))?;
            released += 1;
        }
        frames.release(Frame::from_address(root))?;
        released += 1;
    }
    Ok(released)
}

/// Walks the fixed user window down to its level-1 table.
///
/// # Safety
/// `root` must be a user root whose tables are identity mapped.
unsafe fn user_window(root: u64, address_mask: u64) -> Result<u64, &'static str> {
    use super::USER_BASE;

    let [l4, l3, l2, _] = indices(USER_BASE);
    // SAFETY: Each present entry names a pinned table readable at its physical address.
    unsafe {
        let pdpt = ptr::read_volatile(entry_pointer(root, l4)) & address_mask;
        if pdpt == 0 {
            return Err("user window PDPT is missing");
        }
        let pd = ptr::read_volatile(entry_pointer(pdpt, l3)) & address_mask;
        if pd == 0 {
            return Err("user window PD is missing");
        }
        let pt = ptr::read_volatile(entry_pointer(pd, l2)) & address_mask;
        if pt == 0 {
            return Err("user window PT is missing");
        }
        Ok(pt)
    }
}

unsafe fn allocate_user_frame<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    address_mask: u64,
) -> Result<u64, &'static str> {
    let frame = frames.allocate().ok_or("out of frames for user image")?;
    let address = frame.address();
    if address == 0 || address & !address_mask != 0 || address >= LOWER_CANONICAL_END {
        frames.release(frame)?;
        return Err("user frame is outside the supported physical range");
    }
    // A fresh user page starts with exactly one owner, recorded so `fork` can
    // add references and teardown can drop them one by one.
    if let Err(error) = unsafe { super::retain_shared_frame(address) } {
        frames.release(frame)?;
        return Err(error);
    }
    Ok(address)
}

pub(super) fn flush_page(address: u64) {
    // SAFETY: INVLPG is available in ring 0 and only affects the current CPU.
    unsafe {
        asm!("invlpg [{address}]", address = in(reg) address,
            options(nostack, preserves_flags));
    }
}

fn indices(address: u64) -> [usize; 4] {
    [39, 30, 21, 12].map(|shift| ((address >> shift) & INDEX_MASK) as usize)
}

#[allow(unused_unsafe, reason = "Rust 1.85 still declares __cpuid unsafe")]
fn cpuid(leaf: u32) -> CpuidResult {
    // SAFETY: VANTHEOR runs in x86-64 ring 0, where CPUID is available.
    unsafe { __cpuid(leaf) }
}

unsafe fn entry_pointer(table: u64, index: usize) -> *mut u64 {
    // SAFETY: Each caller has a page-aligned, live table and a 9-bit index.
    unsafe { (table as *mut u64).add(index) }
}

unsafe fn allocate_table<const WORDS: usize>(
    frames: &mut FrameAllocator<WORDS>,
    address_mask: u64,
) -> Result<u64, &'static str> {
    let frame = frames
        .allocate()
        .ok_or("out of physical page-table frames")?;
    let address = frame.address();
    if address == 0 || address & !address_mask != 0 || address >= LOWER_CANONICAL_END {
        frames.release(frame)?;
        return Err("invalid physical page-table frame");
    }
    // SAFETY: The frame is an exclusive allocation in identity-mapped RAM.
    unsafe { ptr::write_bytes(address as *mut u8, 0, PAGE_SIZE as usize) };
    // Dropping the handle leaves the allocation pinned in the bootstrap allocator.
    Ok(address)
}

unsafe fn read_efer() -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: The caller has ring-0 MSR access in long mode.
    unsafe {
        asm!("rdmsr", in("ecx") EFER_MSR, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    (u64::from(high) << 32) | u64::from(low)
}

unsafe fn write_efer(value: u64) {
    // SAFETY: The caller validated NX support and preserved unrelated EFER bits.
    unsafe {
        asm!("wrmsr", in("ecx") EFER_MSR, in("eax") value as u32,
            in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
    }
}
