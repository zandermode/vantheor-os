//! Application-processor bring-up and per-CPU state.
//!
//! The bootstrap processor copies a real-mode trampoline below 1 MiB and sends
//! INIT/STARTUP IPIs to every local APIC the firmware published. Each started
//! processor installs its own per-CPU block through the GS base MSR, arms the
//! periodic timer with the period the BSP calibrated, and dispatches threads from
//! its own run queue. The BSP proves the result by reading every processor's tick
//! counter back.

use alloc::alloc::{alloc_zeroed, Layout};
use core::{
    arch::{asm, global_asm},
    fmt::Write,
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use vantheor_hw_abi::MAX_CPUS;
use vantheor_serial::SerialPort;

use crate::arch::apic;
use crate::memory;

global_asm!(include_str!("arch/ap_trampoline.S"));

/// Gate an application processor uses for its periodic tick.
///
/// Vector 0x21 belongs to the PS/2 keyboard line, so the per-processor timer
/// takes the next free device vector; 0x22 is otherwise unused by the kernel.
pub const AP_TIMER_VECTOR: u8 = 0x22;

/// Gate used to make the other processors drop a stale translation.
pub const TLB_VECTOR: u8 = 0x23;

/// Gate used to wake an idle processor whose run queue received a thread.
pub const WAKE_VECTOR: u8 = 0x24;

/// Physical page the 16-bit trampoline is copied into.
const TRAMPOLINE_ADDRESS: u64 = 0x8000;
/// Bytes of heap-backed stack per application processor.
const AP_STACK_BYTES: usize = 16 * 1024;
/// Longest wait for a shootdown acknowledgement round.
const SHOOTDOWN_TIMEOUT_MS: u32 = 50;

const IA32_GS_BASE: u32 = 0xc000_0101;

/// The per-CPU block every processor points GS at.
///
/// The layout is fixed: the tick handler reads the index straight out of
/// `gs:[0]` before it touches any static.
#[repr(C, align(64))]
pub struct CpuLocal {
    index: AtomicU64,
    apic_id: AtomicU64,
    ticks: AtomicU64,
    online: AtomicBool,
}

impl CpuLocal {
    const fn new() -> Self {
        Self {
            index: AtomicU64::new(0),
            apic_id: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            online: AtomicBool::new(false),
        }
    }
}

static CPU_LOCAL: [CpuLocal; MAX_CPUS] = [const { CpuLocal::new() }; MAX_CPUS];

/// Number of started application processors, which is the audience of an IPI.
static STARTED: AtomicUsize = AtomicUsize::new(0);
/// APIC id of the bootstrap processor, the only CPU that edits page tables.
static BSP_ID: AtomicU64 = AtomicU64::new(u64::MAX);
/// Index of the bootstrap processor inside the per-CPU block table.
static BSP_INDEX: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Page-aligned address the other processors must remove from their TLBs.
static SHOOTDOWN_ADDRESS: AtomicU64 = AtomicU64::new(0);
/// Round counter: a late acknowledgement must not satisfy a newer round.
static SHOOTDOWN_EPOCH: AtomicU64 = AtomicU64::new(0);
static SHOOTDOWN_ACKS: AtomicU64 = AtomicU64::new(0);
/// One counter every application processor increments on each of its ticks; it
/// exists to prove cross-core atomic increments do not lose updates.
static SHARED_TICKS: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    static vantheor_smp_trampoline: u8;
    static vantheor_smp_trampoline_end: u8;
    static vantheor_smp_trampoline_pm32: u8;
    static vantheor_smp_trampoline_code64: u8;
    static vantheor_smp_trampoline_gdtr16_address: u8;
    static vantheor_smp_trampoline_gdtr32_address: u8;
    static vantheor_smp_trampoline_gdtr16_base: u8;
    static vantheor_smp_trampoline_pm32_target: u8;
    static vantheor_smp_trampoline_cr3: u8;
    static vantheor_smp_trampoline_code64_target: u8;
    static vantheor_smp_trampoline_gdtr64: u8;
    static vantheor_smp_trampoline_gdtr64_base: u8;
    static vantheor_smp_trampoline_idtr64: u8;
    static vantheor_smp_trampoline_idtr64_base: u8;
    static vantheor_smp_trampoline_stack: u8;
    static vantheor_smp_trampoline_index: u8;
    static vantheor_smp_trampoline_entry: u8;
    static vantheor_smp_trampoline_gdt: u8;
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

/// Starts every application processor the firmware enumerated.
///
/// Returns how many processors were started; a single-CPU machine reports zero
/// and leaves the kernel running exactly as before.
pub fn init(serial: &mut SerialPort) -> Result<usize, &'static str> {
    let Some(madt) = crate::hw::madt() else {
        return Err("MADT is required for processor bring-up");
    };
    let ids = madt.lapic_ids();
    let bsp = apic::id();
    let bsp_index = ids
        .iter()
        .position(|id| *id == bsp)
        .ok_or("bootstrap APIC id is missing from the MADT")?;
    install_gs(bsp_index)?;
    record_local(bsp_index, bsp);
    CPU_LOCAL[bsp_index].online.store(true, Ordering::SeqCst);
    BSP_ID.store(u64::from(bsp), Ordering::SeqCst);
    BSP_INDEX.store(bsp_index, Ordering::SeqCst);

    if ids.len() <= 1 {
        let _ = writeln!(
            serial,
            "VANTHEOR smp: ap online=0 cpus=1 bsp={bsp} vector={AP_TIMER_VECTOR} gs=percpu"
        );
        return Ok(0);
    }

    let mut started = 0usize;
    for (index, id) in ids.iter().enumerate() {
        if *id == bsp {
            continue;
        }
        let stack = allocate_stack()?;
        prepare_trampoline(stack, index as u64)?;
        let vector = (TRAMPOLINE_ADDRESS >> 12) as u8;
        apic::send_init(*id)?;
        // SAFETY: The BSP owns the PIT while maskable interrupts are disabled.
        unsafe { apic::delay_us(10_000) };
        apic::send_sipi(*id, vector)?;
        // QEMU delivers the first STARTUP IPI reliably, but the architectural
        // sequence allows a second one; it is only sent if the first was lost,
        // because a late duplicate would restart the processor from scratch.
        if !wait_online(index, 2) {
            // SAFETY: Same contract as above.
            unsafe { apic::delay_us(200) };
            apic::send_sipi(*id, vector)?;
        }
        if !wait_online(index, 100) {
            return Err("application processor did not start");
        }
        started += 1;
    }

    // From here on every started processor is interruptible, so a page-table
    // change on the BSP can be broadcast and acknowledged by all of them.
    STARTED.store(started, Ordering::SeqCst);
    let interrupter = verify_shootdown()?;

    let _ = writeln!(
        serial,
        "VANTHEOR smp: ap online={started} cpus={} bsp={bsp} vector={AP_TIMER_VECTOR} gs=percpu",
        ids.len()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR smp: tlb shootdown acks={interrupter} vector={TLB_VECTOR} epoch={}",
        SHOOTDOWN_EPOCH.load(Ordering::SeqCst)
    );
    Ok(started)
}

/// Proves the shootdown round trip on a shared kernel page.
///
/// The trampoline page is exactly the kind of mapping the mechanism exists for:
/// all processors can cache it, only the BSP may change its attributes. Each
/// attribute change broadcasts an IPI and waits for every acknowledgement, so
/// reaching the end of both rounds means the round trip really completed.
fn verify_shootdown() -> Result<usize, &'static str> {
    memory::remap_data_page(TRAMPOLINE_ADDRESS)?;
    memory::remap_code_page(TRAMPOLINE_ADDRESS)?;
    let acks = SHOOTDOWN_ACKS.load(Ordering::SeqCst) as usize;
    if acks != STARTED.load(Ordering::SeqCst) {
        return Err("not every processor acknowledged the shootdown");
    }
    Ok(acks)
}

/// Records how often each started processor took its timer.
///
/// A zero count means the processor is running but its own timer never fired,
/// which would make the SMP claim false, so it is reported as an error.
pub fn report(serial: &mut SerialPort) -> Result<(), &'static str> {
    let bsp = apic::id();
    let mut listed = 0usize;
    let mut total = 0u64;
    let mut stalled = 0usize;
    let _ = write!(serial, "VANTHEOR smp: ap ticks=");
    for local in &CPU_LOCAL {
        if !local.online.load(Ordering::SeqCst) {
            continue;
        }
        let id = local.apic_id.load(Ordering::SeqCst) as u8;
        if id == bsp {
            continue;
        }
        let ticks = local.ticks.load(Ordering::SeqCst);
        if listed > 0 {
            let _ = write!(serial, ",");
        }
        let _ = write!(serial, "{id}:{ticks}");
        listed += 1;
        total += ticks;
        if ticks == 0 {
            stalled += 1;
        }
    }
    let _ = writeln!(serial, " total={total} stalled={stalled}");
    if listed != 0 && stalled != 0 {
        return Err("an application processor never took its timer");
    }

    // Cross-core atomic proof: every processor bumps one shared counter on each
    // tick. Because the handler bumps it before its per-CPU count, sampling the
    // per-CPU counts first makes the shared value at least their sum, and at
    // most one in-flight handler per processor ahead of it.
    let shared = SHARED_TICKS.load(Ordering::SeqCst);
    let lag = shared.saturating_sub(total);
    let _ = writeln!(
        serial,
        "VANTHEOR smp: shared={shared} per_cpu={total} lag={lag} processors={listed}"
    );
    if shared < total || lag > listed as u64 {
        return Err("cross-processor atomic counter lost updates");
    }
    Ok(())
}

/// Timer interrupt entry for an application processor.
pub fn on_ap_timer() {
    // The shared counter is bumped first so a reader that samples the per-CPU
    // counts first can never observe more shared ticks than handler entries.
    SHARED_TICKS.fetch_add(1, Ordering::Relaxed);
    let index = current_index();
    if let Some(local) = CPU_LOCAL.get(index) {
        local.ticks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Translation shootdown entry for an application processor.
pub fn on_tlb_ipi() {
    let epoch = SHOOTDOWN_EPOCH.load(Ordering::SeqCst);
    let address = SHOOTDOWN_ADDRESS.load(Ordering::SeqCst);
    if address & 0xfff == 0 {
        // SAFETY: The address is page aligned and belongs to a mapping this
        // processor may have cached; dropping it is always sound.
        unsafe {
            asm!("invlpg [{address}]", address = in(reg) address,
                options(nostack, preserves_flags));
        }
    }
    // An acknowledgement for an older round must not satisfy the current one.
    if SHOOTDOWN_EPOCH.load(Ordering::SeqCst) == epoch {
        SHOOTDOWN_ACKS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Makes every other processor drop its translation for `address`.
///
/// Only the bootstrap processor edits the shared kernel tables, so only it
/// broadcasts; an application processor returns immediately after its local
/// flush. Returns the number of acknowledgements and fails if the round did not
/// complete inside [`SHOOTDOWN_TIMEOUT_MS`], which is what a stale translation
/// would look like.
pub fn shootdown(address: u64) -> Result<usize, &'static str> {
    let targets = STARTED.load(Ordering::SeqCst);
    let bsp = BSP_ID.load(Ordering::SeqCst);
    if targets == 0 || bsp == u64::MAX || u64::from(apic::id()) != bsp {
        return Ok(0);
    }
    let page = address & !0xfff;
    SHOOTDOWN_ADDRESS.store(page, Ordering::SeqCst);
    SHOOTDOWN_EPOCH.fetch_add(1, Ordering::SeqCst);
    SHOOTDOWN_ACKS.store(0, Ordering::SeqCst);
    let mut sent = 0usize;
    for local in &CPU_LOCAL {
        if !local.online.load(Ordering::SeqCst) {
            continue;
        }
        let id = local.apic_id.load(Ordering::SeqCst) as u8;
        if u64::from(id) == bsp {
            continue;
        }
        apic::send_ipi(id, TLB_VECTOR)?;
        sent += 1;
    }
    for _ in 0..SHOOTDOWN_TIMEOUT_MS {
        if SHOOTDOWN_ACKS.load(Ordering::SeqCst) as usize >= sent {
            return Ok(sent);
        }
        // SAFETY: The BSP owns the PIT and holds the caller's table lock, which
        // keeps maskable interrupts off during the wait.
        unsafe { apic::delay_us(1_000) };
    }
    Err("translation shootdown was not acknowledged")
}

/// Index of the per-CPU block this processor installed in GS.
pub fn current_index() -> usize {
    let index: u64;
    // SAFETY: Every processor installs its block before it enables interrupts.
    unsafe {
        asm!("mov {index}, qword ptr gs:[0]", index = out(reg) index,
            options(nomem, nostack, preserves_flags));
    }
    usize::try_from(index).unwrap_or(0)
}

/// Index of the bootstrap processor.
pub fn bsp_index() -> usize {
    let index = BSP_INDEX.load(Ordering::SeqCst);
    if index == usize::MAX { 0 } else { index }
}

/// Whether `index` names a processor that finished bring-up.
pub fn is_online(index: usize) -> bool {
    CPU_LOCAL
        .get(index)
        .is_some_and(|local| local.online.load(Ordering::SeqCst))
}

/// Processors that are online, including the bootstrap processor.
pub fn online_count() -> usize {
    CPU_LOCAL
        .iter()
        .filter(|local| local.online.load(Ordering::SeqCst))
        .count()
}

/// Index of the first online application processor, if there is one.
pub fn first_ap() -> Option<usize> {
    let bsp = bsp_index();
    (0..MAX_CPUS).find(|index| *index != bsp && is_online(*index))
}

/// Wakes `index` so it reconsiders its run queue before its next tick.
///
/// The target is typically parked in `hlt`; the fixed-delivery IPI is what makes
/// a thread placed on its queue start immediately instead of one period later.
pub fn wake(index: usize) -> Result<(), &'static str> {
    let local = CPU_LOCAL
        .get(index)
        .ok_or("processor index is out of range")?;
    if !local.online.load(Ordering::SeqCst) {
        return Err("processor is not online");
    }
    let id = local.apic_id.load(Ordering::SeqCst) as u8;
    apic::send_ipi(id, WAKE_VECTOR)
}

/// Restores the per-CPU GS base on the bootstrap processor.
///
/// An S3 resume brings the CPU up from reset, which clears the MSR even though
/// the per-CPU block itself survives in kernel memory. The dispatch path reads
/// the processor index from `gs:[0]`, so the base has to be reinstalled before
/// the first timer interrupt after a resume.
pub fn reinstall_gs() -> Result<(), &'static str> {
    let index = bsp_index();
    if !is_online(index) {
        return Err("no per-CPU block to restore");
    }
    install_gs(index)
}

fn record_local(index: usize, apic_id: u8) {
    CPU_LOCAL[index].index.store(index as u64, Ordering::SeqCst);
    CPU_LOCAL[index]
        .apic_id
        .store(u64::from(apic_id), Ordering::SeqCst);
}

fn install_gs(index: usize) -> Result<(), &'static str> {
    if index >= MAX_CPUS {
        return Err("per-CPU index is out of range");
    }
    let base = &CPU_LOCAL[index] as *const CpuLocal as u64;
    // SAFETY: Ring 0 may write the GS base MSR, and the block is static.
    unsafe {
        asm!("wrmsr", in("ecx") IA32_GS_BASE, in("eax") base as u32,
            in("edx") (base >> 32) as u32, options(nostack, preserves_flags));
    }
    Ok(())
}

fn allocate_stack() -> Result<u64, &'static str> {
    let layout =
        Layout::from_size_align(AP_STACK_BYTES, 16).map_err(|_| "invalid AP stack layout")?;
    // SAFETY: The layout is non-zero in size; the block is leaked for the
    // lifetime of the processor that runs on it.
    let pointer = unsafe { alloc_zeroed(layout) };
    if pointer.is_null() {
        return Err("no heap left for an application-processor stack");
    }
    // The SysV entry convention expects RSP % 16 == 8 at a function entry.
    Ok(pointer as u64 + AP_STACK_BYTES as u64 - 8)
}

fn prepare_trampoline(stack: u64, index: u64) -> Result<(), &'static str> {
    memory::map_low_page(TRAMPOLINE_ADDRESS)?;
    // A processor started earlier turned the page into code; take writes back
    // before this processor's copy is laid down.
    memory::remap_data_page(TRAMPOLINE_ADDRESS)?;

    let (gdtr, idtr) = read_descriptor_pointers()?;
    if gdtr.base == 0 || idtr.base == 0 {
        return Err("descriptor tables are not installed");
    }
    // Each processor loads its own GDT copy: the task register marks the TSS
    // descriptor busy, so a shared GDT would make the second `ltr` fault.
    let gdt = prepare_gdt(gdtr)?;
    let root = memory::kernel_root();
    if root == 0 {
        return Err("page tables are not active");
    }

    let destination = TRAMPOLINE_ADDRESS;
    let (base, end) = (
        &raw const vantheor_smp_trampoline as u64,
        &raw const vantheor_smp_trampoline_end as u64,
    );
    let length = usize::try_from(end - base).map_err(|_| "trampoline size overflow")?;
    if length > 4096 {
        return Err("trampoline does not fit in one page");
    }
    // SAFETY: The page is mapped writable, the source lives in kernel rodata,
    // and the two ranges do not overlap.
    unsafe {
        ptr::copy_nonoverlapping(base as *const u8, destination as *mut u8, length);
    }

    // The temporary GDT pointer is a 16-bit limit followed by a 32-bit base, so
    // the structure starts two bytes before its base field.
    // SAFETY: The symbol names a slot inside the copied page and is only used to
    // compute an address.
    let gdtr16 = destination + unsafe { offset_of(&vantheor_smp_trampoline_gdtr16_base) } - 2;
    // SAFETY: Every field is an unaligned immediate or data slot inside the
    // freshly written page.
    unsafe {
        patch::<u16>(
            destination,
            &vantheor_smp_trampoline_gdtr16_address,
            gdtr16 as u16,
        );
        patch::<u32>(
            destination,
            &vantheor_smp_trampoline_gdtr32_address,
            gdtr16 as u32,
        );
        patch::<u32>(
            destination,
            &vantheor_smp_trampoline_gdtr16_base,
            (destination + offset_of(&vantheor_smp_trampoline_gdt)) as u32,
        );
        patch::<u32>(
            destination,
            &vantheor_smp_trampoline_pm32_target,
            (destination + offset_of(&vantheor_smp_trampoline_pm32)) as u32,
        );
        patch::<u32>(
            destination,
            &vantheor_smp_trampoline_cr3,
            root as u32,
        );
        patch::<u32>(
            destination,
            &vantheor_smp_trampoline_code64_target,
            (destination + offset_of(&vantheor_smp_trampoline_code64)) as u32,
        );
        patch::<u16>(
            destination,
            &vantheor_smp_trampoline_gdtr64,
            gdtr.limit,
        );
        patch::<u64>(
            destination,
            &vantheor_smp_trampoline_gdtr64_base,
            gdt,
        );
        patch::<u16>(
            destination,
            &vantheor_smp_trampoline_idtr64,
            idtr.limit,
        );
        patch::<u64>(
            destination,
            &vantheor_smp_trampoline_idtr64_base,
            idtr.base,
        );
        patch::<u64>(
            destination,
            &vantheor_smp_trampoline_stack,
            stack,
        );
        patch::<u64>(
            destination,
            &vantheor_smp_trampoline_index,
            index,
        );
        patch::<u64>(
            destination,
            &vantheor_smp_trampoline_entry,
            vantheor_smp_ap_entry as *const () as u64,
        );
    }
    memory::remap_code_page(TRAMPOLINE_ADDRESS)?;
    Ok(())
}

/// Entry point reached in long mode on every application processor.
#[unsafe(no_mangle)]
extern "C" fn vantheor_smp_ap_entry(index: u64) -> ! {
    let slot = usize::try_from(index).unwrap_or(usize::MAX);
    if slot < MAX_CPUS {
        // The GS block must be installed before the tick handler can read it.
        let _ = install_gs(slot);
        let apic_id = apic::id();
        record_local(slot, apic_id);
        // SAFETY: This processor owns its local APIC registers and runs with
        // maskable interrupts still disabled. A failure leaves the tick at zero,
        // which the BSP reports as an error instead of a silent SMP claim.
        let _ = unsafe { apic::init_ap(AP_TIMER_VECTOR) };
    }
    // SAFETY: The IDT, GDT, page tables, and this processor's stack are live.
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
    // Reporting online only after `sti` is what lets the BSP treat an online
    // processor as one that can receive (and acknowledge) an IPI.
    if slot < MAX_CPUS {
        CPU_LOCAL[slot].online.store(true, Ordering::SeqCst);
    }
    loop {
        // SAFETY: Idle between interrupts. The timer and the wake IPI both return
        // a run-queue thread's stack pointer, so this loop is only resumed while
        // nothing is ready on this processor.
        unsafe {
            asm!("hlt", options(nomem, nostack));
        }
    }
}

fn wait_online(index: usize, milliseconds: u32) -> bool {
    for _ in 0..milliseconds {
        if CPU_LOCAL[index].online.load(Ordering::SeqCst) {
            return true;
        }
        // SAFETY: The BSP owns the PIT while interrupts are disabled here.
        unsafe { apic::delay_us(1_000) };
    }
    false
}

/// Copies the kernel GDT for one processor and clears the busy TSS bit.
///
/// Loading the task register marks the TSS descriptor busy in the GDT the CPU
/// used. Every processor therefore needs a private copy whose descriptor is
/// still available, and the copy must stay put: interrupt gates keep resolving
/// their code selector through it for as long as the processor runs.
fn prepare_gdt(gdtr: DescriptorPointer) -> Result<u64, &'static str> {
    let length = usize::from(gdtr.limit) + 1;
    let layout = Layout::from_size_align(1024, 16).map_err(|_| "invalid GDT layout")?;
    if gdtr.base == 0 || length < 8 || length > 1024 {
        return Err("kernel GDT cannot be copied for an application processor");
    }
    // SAFETY: The block is leaked for the lifetime of the processor.
    let pointer = unsafe { alloc_zeroed(layout) };
    if pointer.is_null() {
        return Err("no heap left for an application-processor GDT");
    }
    let attributes = usize::from(crate::arch::TSS_SELECTOR >> 3) * 8 + 5;
    if length <= attributes {
        return Err("kernel GDT has no task-state descriptor");
    }
    // SAFETY: The copy fits the allocation, and the attribute byte belongs to a
    // descriptor that `length` proves present.
    unsafe {
        ptr::copy_nonoverlapping(gdtr.base as *const u8, pointer, length);
        let value = ptr::read(pointer.add(attributes));
        // Type 0x9 is an available 64-bit TSS; 0xB is the busy form the BSP's own
        // `ltr` already wrote into the shared table.
        ptr::write(pointer.add(attributes), (value & 0xf0) | 0x09);
    }
    Ok(pointer as u64)
}

fn read_descriptor_pointers() -> Result<(DescriptorPointer, DescriptorPointer), &'static str> {    let mut gdtr = DescriptorPointer { limit: 0, base: 0 };
    let mut idtr = DescriptorPointer { limit: 0, base: 0 };
    // SAFETY: SGDT and SIDT write exactly ten bytes into the supplied buffers.
    unsafe {
        asm!(
            "sgdt [{gdtr}]",
            "sidt [{idtr}]",
            gdtr = in(reg) &mut gdtr,
            idtr = in(reg) &mut idtr,
            options(nostack, preserves_flags),
        );
    }
    Ok((gdtr, idtr))
}

fn offset_of(field: &u8) -> u64 {
    field as *const u8 as u64 - (&raw const vantheor_smp_trampoline as u64)
}

unsafe fn patch<T: Copy>(destination: u64, field: &u8, value: T) {
    // SAFETY: The caller maps the page writable and the field is a live slot.
    unsafe {
        ptr::write_unaligned((destination + offset_of(field)) as *mut T, value);
    }
}
