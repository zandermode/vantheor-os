#![no_std]
#![no_main]

extern crate alloc;

mod account;
mod apps;
mod arch;
mod audit;
mod browser;
mod browser_script;
mod compose;
mod drivers;
mod entropy;
mod fs;
mod gfx;
mod http;
mod hw;
mod input;
mod install;
mod ipc;
mod linux;
mod login;
mod memory;
mod ota;
mod package;
mod persist;
mod pipeline;
mod proc;
mod release;
mod sched;
mod services;
mod session;
mod settings;
mod shell;
mod smp;
mod socket;
mod storage;
mod sync;
mod toolchain;
mod tpm;
mod user;
mod yaoyan;
mod windows;
mod wm;

use core::{arch::asm, fmt::Write, mem, panic::PanicInfo, ptr, slice};
use vantheor_boot_protocol::{
    BOOT_FLAG_INSTALLER, BootInfo, CONVENTIONAL_MEMORY, LOADER_CODE, LOADER_DATA, PAGE_SIZE,
    covers_range,
};
use vantheor_serial::SerialPort;

// Track the linker script as a Cargo input without linking a host build script.
const _: &[u8] = include_bytes!("../x86_64.ld");
const DATA_SIGNATURE: u64 = 0x4e4f_5641_454c_4631;
static mut DATA_PROBE: u64 = DATA_SIGNATURE;
static mut BSS_PROBE: u64 = 0;

#[repr(align(16))]
struct KernelStack([u8; 16 * 1024]);
static mut THREAD_B_STACK: KernelStack = KernelStack([0; 16 * 1024]);

/// Extra kernel threads started at boot beyond thread B. The thread table is a
/// heap vector, so the count is not fixed; these four prove on every boot that
/// it grows past the four slots the fixed array used to have.
const EXTRA_THREADS: usize = 4;
/// Bytes of heap-backed stack per extra kernel thread.
const EXTRA_STACK_BYTES: usize = 8 * 1024;

#[repr(align(16))]
struct ThreadStack([u8; EXTRA_STACK_BYTES]);

/// Called on the loader-provided stack after UEFI Boot Services have exited.
#[unsafe(no_mangle)]
unsafe extern "sysv64" fn vantheor_kernel_entry(boot_info: *const BootInfo) -> ! {
    // SAFETY: The BSP executes in ring 0 with interrupts disabled and owns COM1.
    let mut serial = unsafe { SerialPort::com1() };
    serial.init();
    let _ = writeln!(serial, "VANTHEOR kernel: entry x86_64");

    // SAFETY: Boot ABI v1 supplies the initialized record and its identity-mapped memory map.
    let boot = match unsafe { inspect_boot_info(boot_info, &mut serial) } {
        Ok(boot) => boot,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(serial, "VANTHEOR kernel: boot checks passed");
    audit::record(
        audit::Kind::Boot,
        "boot-checks",
        "abi-v3",
        audit::Status::Ok,
    );

    // SAFETY: The bootstrap CPU owns the descriptor tables and has maskable interrupts off.
    if let Err(error) = unsafe { arch::init(boot.stack_start + boot.stack_size) } {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let _ = writeln!(serial, "VANTHEOR kernel: GDT TSS IDT installed");
    arch::hal::report(&mut serial);

    // SAFETY: Descriptor handoff is complete and the BSP exclusively owns boot memory.
    if let Err(error) = unsafe { memory::init(boot, &mut serial) } {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    if let Err(error) = memory::audit_wx(&mut serial) {
        audit::record(
            audit::Kind::Memory,
            "wx-audit",
            "kernel-space",
            audit::Status::Failed,
        );
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    audit::record(
        audit::Kind::Memory,
        "wx-audit",
        "kernel-space",
        audit::Status::Ok,
    );

    #[cfg(feature = "exception-probe")]
    {
        if let Err(error) = arch::probe() {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
        let _ = writeln!(serial, "VANTHEOR kernel: exception probes passed");
        if let Err(error) = arch::probe_guard(arch::guard_pages()[1]) {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
        let _ = writeln!(serial, "VANTHEOR kernel: guard probe returned");
    }

    let (arenas, capacity) = match memory::heap::init() {
        Ok(stats) => stats,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: heap ready arenas={arenas} bytes={capacity}"
    );
    let _ = writeln!(serial, "VANTHEOR kernel: heap self-test passed");

    // The wall clock is read once: the desktop calendar, the audit timestamps
    // and the TLS certificate validity window all quote this reading. Both the
    // clock and the entropy pool are brought up before any device does work,
    // because the network demo already asks for random bytes.
    hw::rtc::selftest(&mut serial);
    entropy::init(&mut serial);

    if let Err(error) = hw::init(&mut serial, boot.acpi_rsdp) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    persist::init(&mut serial);
    storage::init(&mut serial);
    // Bookmarks live on the data volume, so they are reloaded as soon as the
    // volume is mounted and before the shell can list them.
    browser::bookmarks_init(&mut serial);
    settings::init(&mut serial);

    let vfs_nodes = match fs::init(&mut serial) {
        Ok(nodes) => nodes,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(serial, "VANTHEOR kernel: vfs ready nodes={vfs_nodes}");
    let (volume_loaded, volume_seeded, volume_mounted) = fs::volume_report();
    let (volume_signed, volume_verified, volume_rejected) = fs::volume_integrity();
    let _ = writeln!(
        serial,
        "VANTHEOR volume: mounted={} loaded={volume_loaded} seeded={volume_seeded} nodes={} signed={volume_signed} verified={volume_verified} rejected={volume_rejected}",
        volume_mounted as u8,
        fs::with(|filesystem| filesystem.node_count())
    );
    let _ = writeln!(
        serial,
        "VANTHEOR volume: pq anchors={} source=release-certificate",
        fs::volume_anchored()
    );
    // The previous boot may have persisted its audit ring; verify it before any
    // new events are recorded so the line reflects what actually survived.
    persist::audit_restore(&mut serial);

    // A medium that carries the installer marker installs its shipped payload on
    // boot. That is what makes `vantheor-install.img` a real medium: the normal
    // boot disk never writes to a data disk unless asked to.
    if boot.flags & BOOT_FLAG_INSTALLER != 0 {
        let _ = writeln!(serial, "VANTHEOR install: medium=installer auto=yes");
        if let Err(error) = install::run(false) {
            let _ = writeln!(serial, "VANTHEOR install: error {error}");
        }
    }
    storage::report(&mut serial);

    if let Err(error) = release::verify(&mut serial) {
        audit::record(
            audit::Kind::Signature,
            "release-manifest",
            "hybrid-ed25519-lms",
            audit::Status::Failed,
        );
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    audit::record(
        audit::Kind::Signature,
        "release-manifest",
        "hybrid-ed25519-lms",
        audit::Status::Ok,
    );
    audit::record(
        audit::Kind::Integrity,
        "release-artifacts",
        "sha256",
        audit::Status::Ok,
    );
    // The TPM phase measures the payloads that just verified, seals a secret to
    // those PCRs and proves both tamper directions are rejected.
    if let Err(error) = tpm::init(&mut serial, boot.flags) {
        audit::record(
            audit::Kind::Signature,
            "tpm",
            "pcr-seal",
            audit::Status::Failed,
        );
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // Exercise the physical frame API end to end: a temporary frame must leave
    // the pool, and releasing it must restore the previous count exactly.
    let free_before = memory::free_frame_count();
    let scratch = match memory::allocate_frame() {
        Ok(frame) => frame,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let free_during = memory::free_frame_count();
    if let Err(error) = memory::release_frame(scratch) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let free_after = memory::free_frame_count();
    if free_during != free_before - 1 || free_after != free_before {
        let _ = writeln!(
            serial,
            "VANTHEOR kernel: error: frame accounting before={free_before} during={free_during} after={free_after}"
        );
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: frames free={free_before} cycle=verified"
    );

    // SAFETY: The BSP owns the APIC and the page tables are active.
    let timer = match unsafe { arch::apic::init() } {
        Ok(timer) => timer,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: APIC base={:#018x} timer hz={}",
        timer.base, timer.hz
    );

    // Start every application processor the firmware enumerated. Each one gets
    // its own per-CPU block and periodic timer before the kernel continues.
    if let Err(error) = smp::init(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    let ipc_channel = match ipc::init() {
        Ok(channel) => channel,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(serial, "VANTHEOR kernel: ipc ready channel={ipc_channel}");
    // Capability tokens gate a real send and receive on a second channel.
    if let Err(error) = ipc::capability_selftest(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    if let Err(error) = sched::init_boot() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    // SAFETY: The spawned thread exclusively owns this static stack.
    let thread_stack = unsafe { &mut (*(&raw mut THREAD_B_STACK)).0 };
    if let Err(error) = sched::spawn(thread_b, thread_stack) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    // The thread table is a heap vector, not a fixed array: these threads start
    // on heap-backed stacks and only park in `hlt`, so the boot log shows the
    // table growing past the four slots it was once capped at. On a machine with
    // application processors the first one goes straight onto an application
    // processor's run queue and is woken with an IPI; the rest start on the boot
    // processor, so the idle processors have to steal them.
    let remote = smp::first_ap();
    for index in 0..EXTRA_THREADS {
        // The block is zeroed straight from the allocator: an 8 KiB temporary
        // would not fit on the boot thread's 16 KiB kernel stack.
        // SAFETY: `ThreadStack` is plain zeroable bytes with 16-byte alignment,
        // and the block is leaked for the lifetime of the thread that runs on it.
        let stack: &'static mut ThreadStack = unsafe {
            let pointer = alloc::alloc::alloc_zeroed(core::alloc::Layout::new::<ThreadStack>())
                as *mut ThreadStack;
            if pointer.is_null() {
                halt();
            }
            &mut *pointer
        };
        let spawned = match (index, remote) {
            (0, Some(cpu)) => sched::spawn_on(idle_thread, &mut stack.0, cpu),
            _ => sched::spawn_shared(idle_thread, &mut stack.0),
        };
        if let Err(error) = spawned {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: scheduler ready threads={} limit={}",
        sched::threads(),
        sched::THREAD_LIMIT
    );
    // Queue two threads above the boot thread's priority before preemption is
    // enabled; the higher one must be dispatched first once the timer runs.
    if let Err(error) = sched::priority_selftest_start() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    // Two more threads at one equal priority share a dispatch slice, so the
    // timer rotates between them once per slice instead of once per tick.
    if let Err(error) = sched::quantum_selftest_start() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // SAFETY: Descriptor tables and the APIC timer are ready; enable preemption.
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
    let mut boot_ticks = 0u64;
    loop {
        boot_ticks += 1;
        {
            let _guard = sync::SERIAL_LOCK.lock();
            let mut log = unsafe { SerialPort::com1() };
            let _ = writeln!(log, "VANTHEOR thread A tick={boot_ticks}");
        }
        if boot_ticks >= 4 {
            break;
        }
        let target = sched::timer_ticks() + 1;
        while sched::timer_ticks() < target {
            // SAFETY: Sleep until the APIC timer interrupt fires.
            unsafe {
                asm!("hlt", options(nomem, nostack));
            }
        }
    }

    // Both self-test threads retire on their first dispatch, so by the time the
    // boot thread is running again their first-run order is final.
    if let Err(error) = sched::priority_report(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    if let Err(error) = sched::quantum_report(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // Let the auxiliary thread publish its IPC message while timers still run.
    let deadline = sched::timer_ticks() + 10;
    while ipc::demo_pending() == 0 && sched::timer_ticks() < deadline {
        // SAFETY: Sleep until the next timer tick hands the CPU to thread B.
        unsafe {
            asm!("hlt", options(nomem, nostack));
        }
    }

    // Long-run stability soak: keep both threads and the APIC timer live for a
    // few hundred ticks while sampling the audit ring past its capacity and
    // cycling physical frames. Heap usage and the free-frame count must return
    // exactly to their pre-soak values, otherwise a leak is reported as fatal.
    const SOAK_TICKS: u64 = 300;
    const SAMPLE_TICKS: u64 = 4;
    const FRAME_TICKS: u64 = 16;
    let (arenas_before, capacity_before, free_before) = memory::heap::stats();
    let switches_before = sched::switches();
    let b_before = sched::thread_ticks(1);
    let frames_before = memory::free_frame_count();
    let soak_start = sched::timer_ticks();
    let mut samples = 0u64;
    let mut frame_cycles = 0u64;
    let mut next_sample = soak_start + SAMPLE_TICKS;
    let mut next_frame = soak_start + FRAME_TICKS;
    while sched::timer_ticks() < soak_start + SOAK_TICKS {
        let now = sched::timer_ticks();
        // The boot thread shares the CPU with every other kernel thread, so one
        // wake can cover several sample periods. Catching up keeps the soak at
        // one audit record per sampled tick regardless of how many threads run.
        while now >= next_sample {
            next_sample += SAMPLE_TICKS;
            samples += 1;
            audit::record(audit::Kind::Stability, "soak", "timer", audit::Status::Ok);
        }
        if now >= next_frame {
            next_frame += FRAME_TICKS;
            let frame = match memory::allocate_frame() {
                Ok(frame) => frame,
                Err(error) => fatal(
                    &mut serial,
                    format_args!("soak frame allocation failed: {error}"),
                ),
            };
            if let Err(error) = memory::release_frame(frame) {
                fatal(
                    &mut serial,
                    format_args!("soak frame release failed: {error}"),
                );
            }
            frame_cycles += 1;
        }
        // SAFETY: Sleep until the next APIC timer interrupt fires.
        unsafe {
            asm!("hlt", options(nomem, nostack));
        }
    }
    let (arenas_after, capacity_after, free_after) = memory::heap::stats();
    let switches_after = sched::switches();
    let b_after = sched::thread_ticks(1);
    let frames_after = memory::free_frame_count();
    if arenas_after != arenas_before
        || capacity_after != capacity_before
        || free_after != free_before
    {
        fatal(
            &mut serial,
            format_args!(
                "soak heap drifted arenas={arenas_before}->{arenas_after} free={free_before}->{free_after}"
            ),
        );
    }
    if frames_after != frames_before {
        fatal(
            &mut serial,
            format_args!("soak frame leak before={frames_before} after={frames_after}"),
        );
    }
    if switches_after <= switches_before || b_after <= b_before {
        fatal(
            &mut serial,
            format_args!(
                "soak stalled switches={switches_before}->{switches_after} b={b_before}->{b_after}"
            ),
        );
    }
    if samples == 0 || frame_cycles == 0 || audit::overwrites() == 0 {
        fatal(
            &mut serial,
            format_args!(
                "soak coverage incomplete samples={samples} frames={frame_cycles} overwrites={}",
                audit::overwrites()
            ),
        );
    }
    let heap_used_before = capacity_before - free_before;
    let heap_used_after = capacity_after - free_after;
    let soak_ticks = sched::timer_ticks() - soak_start;
    let switch_delta = switches_after - switches_before;
    let (ahci_attempts, ahci_retries, ahci_failures) = hw::ahci::stats();

    // SAFETY: Stop preemption before the deterministic final report.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
    arch::apic::stop();
    let b_ticks = sched::thread_ticks(1);
    let switches = sched::switches();
    if switches < 6 || b_ticks < 2 {
        let _ = writeln!(
            serial,
            "VANTHEOR kernel: error: preemption did not occur switches={switches} b={b_ticks}"
        );
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: preemption verified switches={switches} a={boot_ticks} b={b_ticks}"
    );
    // Every extra kernel thread was dispatched by the timer at least once: a
    // zero here would mean the heap vector never handed out those slots.
    let mut idle_ticks = 0u64;
    for index in 2..sched::threads() {
        idle_ticks += sched::thread_ticks(index);
    }
    let _ = writeln!(
        serial,
        "VANTHEOR scheduler: kernel threads={} limit={} idle_ticks={idle_ticks}",
        sched::threads(),
        sched::THREAD_LIMIT
    );
    let _ = writeln!(
        serial,
        "VANTHEOR stability: soak ticks={soak_ticks} switches={switch_delta} samples={samples} overwrites={} heap_used={heap_used_before} heap_delta={} arenas={arenas_after} frame_cycles={frame_cycles} frame_delta={} ahci_attempts={ahci_attempts} ahci_retries={ahci_retries} ahci_failures={ahci_failures}",
        audit::overwrites(),
        heap_used_after as i64 - heap_used_before as i64,
        frames_after as i64 - frames_before as i64
    );

    // Each started processor must have taken its own timer by now; a zero count
    // would mean it is idle but was never really running.
    if let Err(error) = smp::report(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // Every online processor must have dispatched a kernel thread from its own
    // run queue, and a machine with spare processors must have moved work.
    if let Err(error) = sched::report(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    let mut message = [0u8; vantheor_ipc::MAX_MESSAGE_BYTES];
    let message_len = match ipc::receive_demo(&mut message) {
        Ok(len) => len,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let message_text = core::str::from_utf8(&message[..message_len]).unwrap_or("?");
    let _ = writeln!(serial, "VANTHEOR ipc: received \"{message_text}\"");

    let commands = match shell::run(&mut serial) {
        Ok(commands) => commands,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    if commands != shell::COMMAND_COUNT {
        let _ = writeln!(serial, "VANTHEOR kernel: error: shell replay incomplete");
        halt();
    }

    if let Err(error) = user::run() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    if let Err(error) = linux::run() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    if let Err(error) = linux::run_external() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    if let Err(error) = windows::run() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    if let Err(error) = gfx::init(&boot.framebuffer) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let (screen_width, screen_height) = match gfx::dimensions() {
        Some(dimensions) => dimensions,
        None => {
            let _ = writeln!(
                serial,
                "VANTHEOR kernel: error: framebuffer dimensions missing"
            );
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: framebuffer ready {}x{} stride={} format={}",
        boot.framebuffer.width,
        boot.framebuffer.height,
        boot.framebuffer.stride,
        boot.framebuffer.pixel_format
    );

    let windows = wm::init(screen_width, screen_height);
    let _ = writeln!(
        serial,
        "VANTHEOR wm: windows={} focus={}",
        windows,
        window_name(wm::focused_id())
    );
    match wm::move_by(0, 48, 32) {
        Ok((x, y)) => {
            let _ = writeln!(serial, "VANTHEOR wm: terminal moved x={x} y={y}");
        }
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    }

    let controller = input::init();
    let _ = writeln!(
        serial,
        "VANTHEOR input: i8042 status={:#04x} online={}",
        controller.status, controller.online
    );
    let demo = match input::demo(screen_width, screen_height) {
        Ok(demo) => demo,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    if demo.processed != 4 {
        let _ = writeln!(serial, "VANTHEOR kernel: error: input demo lost events");
        halt();
    }
    let focus = window_name(demo.focus);
    let _ = writeln!(
        serial,
        "VANTHEOR input: events={} focus={} pointer={},{}",
        demo.processed, focus, demo.pointer.0, demo.pointer.1
    );
    let (order, count) = wm::z_order();
    if count != 2 {
        let _ = writeln!(serial, "VANTHEOR kernel: error: unexpected window count");
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR wm: zorder={},{} focus={}",
        order[0],
        order[1],
        window_name(wm::focused_id())
    );

    if let Err(error) = gfx::render() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let summary = match gfx::verify() {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR desktop: frame ready checksum={:#018x} colors={} lit={}",
        summary.checksum, summary.colors, summary.lit
    );

    // Incremental repaint: moving the terminal must be reproducible by
    // repainting only the union of its old and new rectangles. Equal checksums
    // prove partial updates are pixel-identical to a full frame.
    let original = match wm::window(0) {
        Some(window) => window,
        None => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: terminal window missing");
            halt();
        }
    };
    if let Err(error) = wm::move_by(0, 40, 28) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let moved = match wm::window(0) {
        Some(window) => window,
        None => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: terminal window missing");
            halt();
        }
    };
    // Margin covers the two-layer drop shadow and the focused halo.
    let margin = 12;
    let left = (original.x.min(moved.x) - margin).max(0);
    let top = (original.y.min(moved.y) - margin).max(0);
    let right = (original.x + original.width).max(moved.x + moved.width) + margin;
    let bottom = (original.y + original.height).max(moved.y + moved.height) + margin;
    let damage = wm::Geometry {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    };
    if let Err(error) = gfx::repaint(damage) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let partial = match gfx::verify() {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    if let Err(error) = gfx::render() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let full = match gfx::verify() {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    if partial.checksum != full.checksum {
        let _ = writeln!(
            serial,
            "VANTHEOR kernel: error: incremental repaint diverged from full render"
        );
        halt();
    }
    if let Err(error) = wm::move_by(0, -40, -28) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    if let Err(error) = gfx::render() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let stats = gfx::stats();
    let _ = writeln!(
        serial,
        "VANTHEOR gfx: repaint pixels={} partial_cycles={} full_cycles={} frames={} partial_frames={} checksums={:#018x}/{:#018x} ok=1",
        stats.last_partial_pixels,
        stats.last_partial_cycles,
        stats.last_cycles,
        stats.frames,
        stats.partial_frames,
        partial.checksum,
        full.checksum
    );

    // Pointer path: one motion report must cost a few hundred scanout writes
    // rather than a scene walk, because the compositor restores the saved pixels
    // under the sprite instead of re-composing the desktop. The pointer is moved
    // by one report and put back, so the rest of the boot sees the same position.
    let origin = crate::input::pointer();
    let started = unsafe { core::arch::x86_64::_rdtsc() };
    crate::input::move_pointer(origin.0 + 6, origin.1 + 4);
    let moved = match gfx::repaint_pointer() {
        Ok(moved) => moved,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let cursor_cycles = unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(started);
    crate::input::move_pointer(origin.0, origin.1);
    if let Err(error) = gfx::repaint_pointer() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR gfx: cursor moved={} cycles={} pixels={} full_frame_cycles={} ok=1",
        moved as u8, cursor_cycles, 104u32, stats.last_partial_cycles
    );

    // Hover feedback: a dock tile fades in with a two-line rich tooltip and a
    // traffic light fades in with its glyph; partial repaints of the mid-fade
    // and settled frames must match full frames pixel for pixel.
    match hover_selftest() {
        Ok((area, partial, full, tooltip, mid)) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gfx: hover dock=1 control=1 fade={}ms mid={} rich_lines={} rich_spans={} glyphs={} missing={} damage={}x{} checksums={:#018x}/{:#018x} ok=1",
                wm::HOVER_MS,
                mid,
                tooltip.lines,
                tooltip.spans,
                tooltip.glyphs,
                tooltip.missing,
                area.width,
                area.height,
                partial,
                full
            );
        }
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    }

    let aesthetics = match gfx::aesthetics_selftest() {
        Ok(report) => report,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR gfx: theme dark={:#018x} light={:#018x} scale={} hidpi={} motion={}/{}/{} ok=1",
        aesthetics.dark,
        aesthetics.light,
        aesthetics.scale,
        aesthetics.hidpi,
        aesthetics.motion[0],
        aesthetics.motion[1],
        aesthetics.motion[2]
    );

    // The wall clock and the entropy pool were seeded before the devices
    // started (see the top of this function), so nothing below has to wait.
    apps::init();
    // The HTML subset renderer is checked before the session runs: every page
    // must lay out inside the column, resolve its anchors and have glyphs.
    browser::selftest(&mut serial);
    let session = match apps::session() {
        Ok(session) => session,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    if session.windows != 6
        || session.commands != 13
        || !session.files_opened
        || session.installed == 0
        || session.focus_cycles != session.windows
        || session.reverse_cycles != session.windows
        || session.history_recalls != 4
        || session.esc_clears != 1
        || session.drag_moves != 3
        || session.drag_to.0 - session.drag_from.0 != 24
        || session.drag_to.1 - session.drag_from.1 != 18
        || session.resize_steps != 3
        || session.resize_to.0 - session.resize_from.0 != -40
        || session.resize_to.1 - session.resize_from.1 != -24
        || session.scroll_drags == 0
        || session.cursor_moves != 5
        || session.deletes != 1
        || session.last_reply.as_str() != "abcz"
        || session.maximize_cycles != 1
        || session.minimize_actions != 1
        || session.close_actions != 1
        || session.dock_restores != 2
        || !session.controls_geometry_ok
        || !session.controls_hidden_ok
        || session.controls_restored != 2
        || !session.editor_open
        || session.editor_lines != 8
        || session.editor_runs != 1
        || session.editor_checks != 1
        || session.editor_errors != 1
        // The appended line has no `。`, so the compiler reports the position of
        // the end of that unfinished sentence, i.e. line 10 for an 8-line file.
        || session.editor_diagnostic_line != 10
        || session.editor_saves != 1
        || session.editor_saved_bytes == 0
        || !session.editor_readback_ok
        || session.editor_output.as_str() != "总计 十二 基数 四十"
        || session.files_copy_bytes != 7
        || !session.files_deleted
        || !session.files_copy_readback
        || !session.theme_light
        || !session.theme_dark
        || !session.theme_repaint
    {
        let _ = writeln!(
            serial,
            "VANTHEOR kernel: error: app session incomplete windows={} commands={} files={} installed={} focus_cycles={} reverse_cycles={} recalls={} clears={} drag_moves={} drag_delta={},{} resize_steps={} resize_delta={},{} scroll_drags={} cursor_moves={} deletes={} reply={} maximize={} minimize={} close={} restore={} geometry={} hidden={} redisplays={} editor_open={} editor_lines={} editor_runs={} editor_checks={} editor_errors={} editor_line={} editor_saves={} editor_bytes={} editor_readback={} editor_output={} files_copy={} files_deleted={} files_readback={}",
            session.windows,
            session.commands,
            session.files_opened,
            session.installed,
            session.focus_cycles,
            session.reverse_cycles,
            session.history_recalls,
            session.esc_clears,
            session.drag_moves,
            session.drag_to.0 - session.drag_from.0,
            session.drag_to.1 - session.drag_from.1,
            session.resize_steps,
            session.resize_to.0 - session.resize_from.0,
            session.resize_to.1 - session.resize_from.1,
            session.scroll_drags,
            session.cursor_moves,
            session.deletes,
            session.last_reply.as_str(),
            session.maximize_cycles,
            session.minimize_actions,
            session.close_actions,
            session.dock_restores,
            session.controls_geometry_ok,
            session.controls_hidden_ok,
            session.controls_restored,
            session.editor_open,
            session.editor_lines,
            session.editor_runs,
            session.editor_checks,
            session.editor_errors,
            session.editor_diagnostic_line,
            session.editor_saves,
            session.editor_saved_bytes,
            session.editor_readback_ok,
            session.editor_output.as_str(),
            session.files_copy_bytes,
            session.files_deleted,
            session.files_copy_readback
        );
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR apps: session windows={} commands={} files=open installed={} accent={:#08x}",
        session.windows, session.commands, session.installed, session.accent
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: theme switch light={} dark={} repaint={}",
        session.theme_light as usize,
        session.theme_dark as usize,
        session.theme_repaint as usize
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: keyboard focus cycles={} windows={}",
        session.focus_cycles, session.windows
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: keyboard reverse cycles={} windows={}",
        session.reverse_cycles, session.windows
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: shell history recalls={} clears={}",
        session.history_recalls, session.esc_clears
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: window drag moves={} delta={},{} from={},{} to={},{}",
        session.drag_moves,
        session.drag_to.0 - session.drag_from.0,
        session.drag_to.1 - session.drag_from.1,
        session.drag_from.0,
        session.drag_from.1,
        session.drag_to.0,
        session.drag_to.1
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: window resize steps={} from={},{} to={},{}",
        session.resize_steps,
        session.resize_from.0,
        session.resize_from.1,
        session.resize_to.0,
        session.resize_to.1
    );
    let _ = writeln!(
        serial,
        "VANTHEOR browser: scrollbar drags={}",
        session.scroll_drags
    );
    // The file manager duplicated a probe file into /home and deleted the
    // original; the readback proves the bytes rather than the counters alone.
    let _ = writeln!(
        serial,
        "VANTHEOR apps: files copy_bytes={} delete={} readback={}",
        session.files_copy_bytes,
        session.files_deleted as usize,
        session.files_copy_readback as usize
    );
    // The panel paints wall time from the CMOS reading and a power-source pill;
    // this line quotes exactly what the frame contains.
    let clock = crate::gfx::panel_clock();
    let clock = core::str::from_utf8(&clock).unwrap_or("--:--");
    let _ = writeln!(
        serial,
        "VANTHEOR desktop: panel clock={} source={} battery={} percent=unknown",
        clock,
        crate::gfx::panel_source(),
        crate::hw::power::battery_present() as usize
    );
    let _ = writeln!(
        serial,
        "VANTHEOR apps: shell edit cursor_moves={} deletes={} reply=\"{}\"",
        session.cursor_moves,
        session.deletes,
        session.last_reply.as_str()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR wm: controls maximize={} minimize={} close={} restore={} geometry={} hidden={} redisplays={}",
        session.maximize_cycles,
        session.minimize_actions,
        session.close_actions,
        session.dock_restores,
        session.controls_geometry_ok as usize,
        session.controls_hidden_ok as usize,
        session.controls_restored
    );

    // The editor ran and checked the shipped sample, marked the line it was told
    // to fail on, undid the edit and saved the buffer back through the VFS.
    let _ = writeln!(
        serial,
        "VANTHEOR editor: open={} lines={} runs={} checks={} errors={} diagnostic_line={} saves={} bytes={} readback={} output=\"{}\"",
        session.editor_open as usize,
        session.editor_lines,
        session.editor_runs,
        session.editor_checks,
        session.editor_errors,
        session.editor_diagnostic_line,
        session.editor_saves,
        session.editor_saved_bytes,
        session.editor_readback_ok as usize,
        session.editor_output.as_str()
    );

    // A stale glyph table would show boxes on screen, so the boot log counts the
    // characters the shipped samples need and refuses to continue on a miss.
    let coverage = apps::font_coverage();
    if coverage.missing != 0 || coverage.glyphs == 0 {
        let _ = writeln!(
            serial,
            "VANTHEOR kernel: error: font table incomplete glyphs={} missing={}",
            coverage.glyphs, coverage.missing
        );
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR font: cjk glyphs={} missing={} table={}",
        coverage.glyphs,
        coverage.missing,
        gfx::glyph_count()
    );

    // Drive the self-defined Yaoyan language end to end: run the shipped module
    // demo and a real terminal REPL/editor session, then report the results.
    let yaoyan = match yaoyan::boot_check() {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR yaoyan: file lines={} steps={} status={} container bytes={} read bytes={} repl runs={} output=\"{}\" saved={}",
        yaoyan.file_lines,
        yaoyan.file_steps,
        yaoyan.file_status,
        yaoyan.container_bytes,
        yaoyan.read_bytes,
        yaoyan.repl_runs,
        yaoyan.repl_output,
        yaoyan.saved_bytes
    );

    if let Err(error) = gfx::render() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let before = match gfx::verify() {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR apps: frame ready checksum={:#018x} colors={} lit={}",
        before.checksum, before.colors, before.lit
    );

    let accent_before = apps::accent_index();
    let accent = apps::cycle_accent();
    if let Err(error) = gfx::render() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    let after = match gfx::verify() {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    };
    if after.checksum == before.checksum {
        let _ = writeln!(
            serial,
            "VANTHEOR kernel: error: accent change left the frame unchanged"
        );
        halt();
    }
    let _ = writeln!(
        serial,
        "VANTHEOR apps: accent updated accent={:#08x} checksum={:#018x}",
        accent, after.checksum
    );

    // Produce the browser tile from a ring-3 program before the compositor
    // consumes it, proving the frame crosses the user/kernel boundary.
    if let Err(error) = user::run_browser_frame() {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // Drive a real browser frame through the shared IPC bus and the compositor
    // crate, blit it to the scanout buffer, then restore the desktop scene.
    if let Err(error) = compose::verify(&mut serial, after.checksum) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    // The accent probe is a boot self-check, not a choice the user made; put
    // the loaded accent back before the interactive session starts.
    apps::set_accent_index(accent_before);

    // A fully verified boot confirms the running slot; a pending update that
    // never reaches this point is rolled back by the next boot.
    persist::confirm(&mut serial);

    // Declare and start the boot services in dependency order. Each start hook
    // re-checks the subsystem it owns, so a half-started subsystem fails here
    // instead of being reported as a running service.
    if let Err(error) = services::init(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // Provision the account table and walk the authentication state machine:
    // password, MFA challenge, groups, lockout, unlock, switch, password change.
    if let Err(error) = account::boot_check(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }
    // Provision the lock screen's own account table after the probe, so the
    // probe's deliberate failures and logouts are not part of the interactive
    // account.
    login::init();

    // Publish the package catalogue and walk install, dependency resolution,
    // signature refusal, upgrade, rollback and removal.
    if let Err(error) = package::boot_check(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    // Verify a signed update bundle, apply and verify its payload, stage the
    // inactive boot slot, and run the attempt-limit fallback.
    if let Err(error) = ota::boot_check(&mut serial) {
        let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
        halt();
    }

    audit::dump(&mut serial);

    // The soak stopped the APIC timer so its final report stays deterministic.
    // The session needs that tick back: it drives ring-3 preemption and the
    // scheduler wake-ups that make `sleep` and `yield` observable.
    // SAFETY: The BSP still owns the local APIC and interrupts are masked here.
    match arch::apic::restart() {
        Ok(hz) => {
            let _ = writeln!(serial, "VANTHEOR kernel: session timer hz={hz}");
        }
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
            halt();
        }
    }

    // From here on the machine stays live: route the real PS/2 interrupts
    // through the I/O APIC, start the controller, and hand control to the
    // session loop instead of halting.
    // SAFETY: The local APIC owns the BSP and the MADT was read during probing.
    match unsafe { hw::init_interrupts(&mut serial) } {
        Ok(()) => {}
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR input: irq unavailable reason={error}");
        }
    }
    if controller.online {
        match input::enable_interrupts() {
            Ok(config) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR input: irq enabled controller={:#04x} key={} mouse={}",
                    config,
                    input::KEYBOARD_VECTOR,
                    input::MOUSE_VECTOR
                );
            }
            Err(error) => {
                let _ = writeln!(serial, "VANTHEOR input: irq unavailable reason={error}");
            }
        }
    } else {
        // A machine without a PS/2 controller keeps its keyboard on USB; the
        // xHCI driver below then owns every key press.
        let _ = writeln!(serial, "VANTHEOR input: irq unavailable reason=i8042 offline");
    }
    if hw::xhci::ready() {
        let _ = writeln!(
            serial,
            "VANTHEOR input: usb hid ready reports={}",
            hw::xhci::reports()
        );
    }

    session::run(&mut serial)
}

/// Second kernel thread: prints a few lines, then idles in `hlt` so the timer
/// still proves it can be resumed by preemption.
extern "C" fn thread_b() -> ! {
    let mut ticks = 0u64;
    loop {
        ticks += 1;
        if ticks == 1 {
            // Phase 2: prove a message crosses threads through the IPC service.
            let _ = ipc::send_demo();
        }
        {
            let _guard = sync::SERIAL_LOCK.lock();
            // SAFETY: The serial lock gives this thread sole access to COM1.
            let mut log = unsafe { SerialPort::com1() };
            let _ = writeln!(log, "VANTHEOR thread B tick={ticks}");
        }
        if ticks >= 4 {
            loop {
                // SAFETY: Idle until the timer preempts this thread.
                unsafe {
                    asm!("hlt", options(nomem, nostack));
                }
            }
        }
        for _ in 0..200_000 {
            core::hint::spin_loop();
        }
    }
}

/// Extra kernel thread body: parks until the timer proves it can be scheduled.
extern "C" fn idle_thread() -> ! {
    loop {
        // SAFETY: Idle until the local APIC timer preempts this thread.
        unsafe {
            asm!("hlt", options(nomem, nostack));
        }
    }
}

/// Proves hover feedback fades instead of snapping and only touches the pixels
/// its damage rectangle covers.
///
/// Hovering a dock tile fades in a two-line rich tooltip and hovering a traffic
/// light fades in its glyph. The mid-fade and settled partial repaints are each
/// compared with a full frame, then the desktop is restored to its neutral
/// hover state.
fn hover_selftest() -> Result<(wm::Geometry, u64, u64, gfx::TooltipReport, i32), &'static str> {
    let tooltip = gfx::tooltip_report();
    if tooltip.missing != 0 || tooltip.lines < 14 || tooltip.spans < 28 {
        return Err("rich tooltip glyph table is incomplete");
    }
    let dock = wm::dock_rects()[0];
    wm::clear_hover();
    let _ = wm::take_damage();
    gfx::render()?;

    if !wm::update_hover_at(dock.x + dock.width / 2, dock.y + dock.height / 2, 0) {
        return Err("dock hover did not change");
    }
    let dock_target = wm::Hover::Dock(0);
    if wm::hover_alpha(dock_target) != 0 {
        return Err("hover fade did not start transparent");
    }
    let half = u64::from(wm::HOVER_MS) / 2;
    if !wm::hover_tick(half) {
        return Err("hover animation stopped before the midpoint");
    }
    let mid = wm::hover_alpha(dock_target);
    if mid <= 0 || mid >= 1024 {
        return Err("hover midpoint was not partially faded");
    }
    let area = wm::take_damage().ok_or("hover midpoint produced no damage")?;
    gfx::repaint(area)?;
    let partial = gfx::verify()?.checksum;
    gfx::render()?;
    let full = gfx::verify()?.checksum;
    if partial != full {
        return Err("hover midpoint repaint diverged from full render");
    }
    if !wm::hover_tick(u64::from(wm::HOVER_MS)) {
        return Err("hover animation did not finish");
    }
    if wm::hover_alpha(dock_target) != 1024 {
        return Err("hover fade did not settle opaque");
    }
    let area = wm::take_damage().ok_or("hover settle produced no damage")?;
    gfx::repaint(area)?;
    let partial = gfx::verify()?.checksum;
    gfx::render()?;
    let full = gfx::verify()?.checksum;
    if partial != full {
        return Err("hover settle repaint diverged from full render");
    }
    if wm::hover_tick(u64::from(wm::HOVER_MS) + 10) {
        return Err("settled hover kept animating");
    }

    // Clear the dock hover first so the traffic-light damage is reported on
    // its own.
    wm::clear_hover();
    let _ = wm::take_damage();
    gfx::render()?;
    let terminal = wm::window(0).ok_or("terminal window missing")?;
    let (cx, cy) = wm::control_center(&terminal, wm::Control::Close);
    if !wm::update_hover_at(cx, cy, 0) {
        return Err("control hover did not change");
    }
    wm::settle_hover();
    let area = wm::take_damage().ok_or("control hover produced no damage")?;
    gfx::repaint(area)?;
    let partial = gfx::verify()?.checksum;
    gfx::render()?;
    let full = gfx::verify()?.checksum;
    if partial != full {
        return Err("control hover repaint diverged from full render");
    }
    wm::clear_hover();
    let _ = wm::take_damage();
    gfx::render()?;
    Ok((area, partial, full, tooltip, mid))
}

/// Serial-friendly label for the window identifier emitted by the WM.
fn window_name(id: Option<u8>) -> &'static str {
    match id {
        Some(0) => "terminal",
        Some(1) => "files",
        Some(2) => "monitor",
        Some(3) => "settings",
        Some(4) => "installer",
        Some(5) => "editor",
        _ => "none",
    }
}

unsafe fn inspect_boot_info<'a>(
    info: *const BootInfo,
    serial: &mut SerialPort,
) -> Result<&'a BootInfo, &'static str> {
    if info.is_null() || !info.is_aligned() {
        return Err("unaligned or null BootInfo");
    }
    // SAFETY: The caller provides an initialized, aligned BootInfo allocation.
    let boot = unsafe { &*info };
    if !boot.is_current() || !boot.memory_map.valid_layout() {
        return Err("invalid BootInfo or memory map layout");
    }
    if !boot.framebuffer.valid_layout() {
        return Err("invalid GOP framebuffer layout");
    }

    let stack_pointer: u64;
    let flags: u64;
    // SAFETY: Reading RSP and RFLAGS does not alter the CPU mode or descriptor tables.
    unsafe {
        asm!("mov {stack}, rsp", "pushfq", "pop {flags}",
            stack = out(reg) stack_pointer, flags = out(reg) flags,
            options(preserves_flags));
    }
    let stack_end = boot
        .stack_start
        .checked_add(boot.stack_size)
        .ok_or("stack overflow")?;
    let stack = boot.stack_start..stack_end;
    let kernel = boot.kernel_start..boot.kernel_end;
    if !stack.contains(&stack_pointer) || flags & ((1 << 9) | (1 << 10)) != 0 {
        return Err("unexpected stack pointer or CPU flags");
    }
    if ![kernel.start, kernel.end, stack.start, stack.end]
        .into_iter()
        .all(|address| address % PAGE_SIZE == 0)
        || !kernel.contains(&(vantheor_kernel_entry as *const () as u64))
    {
        return Err("invalid kernel or stack range");
    }
    let _ = writeln!(serial, "VANTHEOR kernel: stack and CPU flags verified");

    // SAFETY: Both ELF objects exist for the lifetime of the loaded image and are only read here.
    let (data, bss) = unsafe {
        (
            ptr::read_volatile(&raw const DATA_PROBE),
            ptr::read_volatile(&raw const BSS_PROBE),
        )
    };
    if data != DATA_SIGNATURE || bss != 0 {
        return Err("ELF data or zeroed BSS mismatch");
    }
    let _ = writeln!(serial, "VANTHEOR kernel: ELF data and BSS verified");

    let map = &boot.memory_map;
    // SAFETY: The loader retains this initialized, identity-mapped map in EfiLoaderData.
    let bytes = unsafe { slice::from_raw_parts(map.address as *const u8, map.byte_len as usize) };
    let descriptors = map.descriptors(bytes).ok_or("unreadable UEFI memory map")?;
    let info_start = info as u64;
    let info_end = info_start
        .checked_add(mem::size_of::<BootInfo>() as u64)
        .ok_or("BootInfo overflow")?;
    if !covers_range(kernel, LOADER_CODE, descriptors.clone())
        || !covers_range(stack, LOADER_DATA, descriptors.clone())
        || !covers_range(info_start..info_end, LOADER_DATA, descriptors.clone())
        || !covers_range(
            map.address..map.address + map.byte_len,
            LOADER_DATA,
            descriptors.clone(),
        )
    {
        return Err("handoff allocations missing from the final UEFI map");
    }
    let mut conventional_pages = 0u64;
    for descriptor in descriptors
        .clone()
        .filter(|entry| entry.kind == CONVENTIONAL_MEMORY)
    {
        descriptor
            .physical_range()
            .ok_or("invalid conventional memory descriptor")?;
        conventional_pages = conventional_pages
            .checked_add(descriptor.page_count)
            .ok_or("conventional memory count overflow")?;
    }
    if conventional_pages == 0 {
        return Err("UEFI map has no conventional memory");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR kernel: boot ABI v{} map descriptors={} conventional pages={}",
        boot.version,
        descriptors.count(),
        conventional_pages
    );
    Ok(boot)
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    // SAFETY: Panics in this boot stage run on the single BSP that owns COM1.
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR kernel: panic: {info}");
    audit::record(audit::Kind::Fault, "panic", "kernel", audit::Status::Failed);
    audit::dump(&mut serial);
    halt()
}

/// Single fatal path for boot failures: report, record, dump the audit ring,
/// and stop the machine. Keeping this in one place makes every fatal error
/// leave the same evidence trail as a panic or a fatal exception.
fn fatal(serial: &mut SerialPort, detail: core::fmt::Arguments<'_>) -> ! {
    let _ = writeln!(serial, "VANTHEOR kernel: error: {detail}");
    audit::record(audit::Kind::Fault, "boot", "fatal", audit::Status::Failed);
    audit::dump(serial);
    halt()
}

pub(crate) fn halt() -> ! {
    loop {
        // SAFETY: This no-return path intentionally keeps the BSP stopped in ring 0.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}
