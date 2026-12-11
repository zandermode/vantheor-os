//! Probe program for the VANTHEOR Linux compatibility subsystem.
//!
//! Built by the kernel's build script into a static ELF64 image at
//! `0x0000_0080_0000_0000` and executed in ring 3 by `kernel/src/linux.rs`.
//! It exercises the Linux x86-64 syscall ABI through the `syscall` instruction
//! and exits non-zero if any answer violates the expected contract.

#![no_std]
#![no_main]

use core::{
    arch::asm,
    panic::PanicInfo,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[inline(always)]
unsafe fn syscall(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> u64 {
    let result: u64;
    // SAFETY: The kernel entry preserves every register it does not return.
    // The dispatcher is ordinary Rust code on the kernel side, so the argument
    // registers are caller-saved and must be declared as clobbered.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") nr => result,
            inlateout("rdi") a0 => _,
            inlateout("rsi") a1 => _,
            inlateout("rdx") a2 => _,
            inlateout("r10") a3 => _,
            inlateout("r8") a4 => _,
            inlateout("r9") a5 => _,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    result
}

fn write(bytes: &[u8]) -> u64 {
    // SAFETY: The byte range lives in the program's mapped pages.
    unsafe { syscall(1, 1, bytes.as_ptr() as u64, bytes.len() as u64, 0, 0, 0) }
}

fn exit(code: u64) -> ! {    // SAFETY: SYS_exit never returns to the caller.
    unsafe {
        syscall(60, code, 0, 0, 0, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

const HELLO: &[u8] = b"VANTHEOR linux: userland write via syscall\n";
const DONE: &[u8] = b"VANTHEOR linux: smoke program done\n";
const SIGNAL_MESSAGE: &[u8] = b"VANTHEOR linux: signal handler entered\n";
const PROC_STATUS: &[u8] = b"/proc/self/status\0";
const PROC_CPUINFO: &[u8] = b"/proc/cpuinfo\0";
const PROC_VERSION: &[u8] = b"/proc/version\0";
const SOCKET_PATH: &[u8] = b"/tmp/vantheor-smoke.sock";

/// Cell the signal handler writes, so the program can prove it really ran. The
/// address is the constant mmap target the program maps below, which keeps the
/// handler independent of the program's writable image data.
const SIGNAL_CELL: u64 = MMAP_ADDRESS + 0x80;

/// `SIGUSR1` handler: records the signal number and returns through the
/// kernel-provided trampoline, which turns the return into `rt_sigreturn`.
extern "C" fn sigusr1_handler(signal: u64) {
    // SAFETY: The cell names a writable word in the program's mmap page.
    unsafe { core::ptr::write_volatile(SIGNAL_CELL as *mut u64, signal) };
    write(SIGNAL_MESSAGE);
}
const MMAP_ADDRESS: u64 = 0x0000_0080_0004_0000;
/// Lowest program break the kernel may report: it sits above image and mmap.
const HEAP_FLOOR: u64 = 0x0000_0080_0010_0000;
/// `readlink` argument, NUL terminated because the kernel stops at the byte.
const PROC_SELF: &[u8] = b"/proc/self/exe\0";

/// Linux `struct iovec`, matching the two 64-bit fields `writev` consumes.
#[repr(C)]
struct IoVec {
    base: u64,
    len: u64,
}

// ---------------------------------------------------------------------------
// Threads: four workers created with raw `clone`, released by a futex wake.
// ---------------------------------------------------------------------------

/// Workers the program starts.
const WORKERS: usize = 4;
/// Increments every worker performs on one shared word.
const INCREMENTS: u64 = 1000;
/// Futex word the workers park on until the main thread releases them.
static GATE: AtomicU32 = AtomicU32::new(0);
/// Futex word the main thread parks on until every worker has finished.
static FINISHED: AtomicU32 = AtomicU32::new(0);
/// Increments each worker applies to [`COUNTER`].
static COUNTER: AtomicU64 = AtomicU64::new(0);
/// Workers that reached their gate wait.
static READY: AtomicU64 = AtomicU64::new(0);
/// Workers that came back from the gate wait.
static WOKEN: AtomicU64 = AtomicU64::new(0);
/// Per-thread tid words, so `CLONE_CHILD_CLEARTID` has something to clear.
static TID_WORDS: [AtomicU64; WORKERS] = [const { AtomicU64::new(0) }; WORKERS];

/// One page per worker stack, taken from the program's heap.
const WORKER_PAGES: u64 = WORKERS as u64;
/// One page per worker thread-local block.
const WORKER_TLS_PAGES: u64 = WORKERS as u64;
/// Offset inside the thread-local block the workers store their marker at.
const TLS_MARKER_OFFSET: u64 = 0x10;
/// Marker the worker owning slot `slot` writes through `%fs`.
const TLS_MARKER_BASE: u64 = 0x5100;
/// Heap address the thread-local blocks start at, published for the workers.
static TLS_BASE: AtomicU64 = AtomicU64::new(0);

const CLONE_VM: u64 = 0x0000_0100;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const SYS_FUTEX: u64 = 202;
const SYS_GETTID: u64 = 186;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_SCHED_YIELD: u64 = 24;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const EAGAIN: u64 = (-11i64) as u64;

/// `clone` with the register shuffling the kernel ABI expects.
///
/// `clone` takes its child-tid argument in `r10`, not in `rcx` where the C
/// calling convention puts the fourth Rust argument. The child comes back from
/// the same instruction with `rax = 0` and the stack the caller supplied, so it
/// branches into [`vtd_worker_entry`] while the parent returns the new tid.
core::arch::global_asm!(
    ".global vtd_thread_clone",
    ".type vtd_thread_clone,@function",
    // rdi=flags, rsi=stack top, rdx=parent tid word, rcx=child tid word, r8=tls.
    "vtd_thread_clone:",
    "mov r10, rcx",
    "mov eax, 56",
    "syscall",
    "test rax, rax",
    "jz 1f",
    "ret",
    "1:",
    "xor edi, edi",
    "call vtd_worker_entry",
    "ud2",
);

unsafe extern "C" {
    fn vtd_thread_clone(flags: u64, stack: u64, parent_tid: u64, child_tid: u64, tls: u64) -> u64;
}

/// First instructions a cloned thread runs, on the stack its parent mapped.
///
/// The slot is read from the thread pointer the kernel installed rather than
/// from a shared counter: that is the only way to learn, from inside the thread,
/// which slot it was created for — and reading it back proves `%fs` is per
/// thread instead of shared with the parent.
#[unsafe(no_mangle)]
pub extern "C" fn vtd_worker_entry() -> ! {
    // SAFETY: The kernel resumed this thread with a stack the program mapped and
    // the syscall ABI below is the one the whole program uses.
    unsafe {
        let mut base = 0u64;
        if syscall(0x9e, 0x1003, &mut base as *mut u64 as u64, 0, 0, 0, 0) != 0 {
            exit(0xb0);
        }
        let slot = base.wrapping_sub(TLS_BASE.load(Ordering::SeqCst)) / 4096;
        if slot as usize >= WORKERS {
            exit(0xb1);
        }
        let tid = syscall(SYS_GETTID, 0, 0, 0, 0, 0, 0);
        if tid <= 1 {
            exit(0xb2);
        }
        // Store through %fs and read it back: a shared base would still pass, so
        // the main thread also checks that each block kept its own marker.
        let marker = TLS_MARKER_BASE + slot;
        asm!("mov fs:[0x10], {value}", value = in(reg) marker,
             options(nostack, preserves_flags));
        let read_back: u64;
        asm!("mov {value}, fs:[0x10]", value = out(reg) read_back,
             options(nostack, preserves_flags));
        if read_back != marker {
            exit(0xb3);
        }
        for _ in 0..INCREMENTS {
            COUNTER.fetch_add(1, Ordering::SeqCst);
        }
        // `set_tid_address` must answer this thread's own id, not the process id.
        let word = &TID_WORDS[slot as usize] as *const AtomicU64 as u64;
        if syscall(SYS_SET_TID_ADDRESS, word, 0, 0, 0, 0, 0) != tid {
            exit(0xb4);
        }
        READY.fetch_add(1, Ordering::SeqCst);
        // Park until the gate opens; a resume whose value already changed loops.
        loop {
            let value = u64::from(GATE.load(Ordering::SeqCst));
            if value == 1 {
                break;
            }
            syscall(SYS_FUTEX, gate_address(), FUTEX_WAIT, value, 0, 0, 0);
        }
        WOKEN.fetch_add(1, Ordering::SeqCst);
        FINISHED.fetch_add(1, Ordering::SeqCst);
        // Wake the main thread so it can observe this worker's result.
        syscall(SYS_FUTEX, done_address(), FUTEX_WAKE, 1, 0, 0, 0);
    }
    exit(0)
}

fn gate_address() -> u64 {
    &GATE as *const AtomicU32 as u64
}

fn done_address() -> u64 {
    &FINISHED as *const AtomicU32 as u64
}

/// Runs the four-worker thread test, exiting with a code on any violation.
fn thread_checks() {
    // SAFETY: The stacks and thread-local blocks come from this program's own
    // heap, and the syscall ABI below is the one the rest of the program verifies.
    unsafe {
        // `brk` grows the heap by one stack page and one TLS page per worker.
        let heap = syscall(12, 0, 0, 0, 0, 0, 0);
        let total = (WORKER_PAGES + WORKER_TLS_PAGES) * 4096;
        if syscall(12, heap + total, 0, 0, 0, 0, 0) != heap + total {
            exit(0xb5);
        }
        let tls_base = heap + WORKER_PAGES * 4096;
        TLS_BASE.store(tls_base, Ordering::SeqCst);
        let flags = CLONE_VM
            | CLONE_THREAD
            | CLONE_SETTLS
            | CLONE_CHILD_SETTID
            | CLONE_CHILD_CLEARTID;
        let mut tids = [0u64; WORKERS];
        for slot in 0..WORKERS {
            let word = &TID_WORDS[slot] as *const AtomicU64 as u64;
            let tid = vtd_thread_clone(
                flags,
                heap + (slot as u64 + 1) * 4096,
                0,
                word,
                tls_base + slot as u64 * 4096,
            );
            if tid <= 1 {
                exit(0xb6);
            }
            // `CLONE_CHILD_SETTID`: the kernel published the tid before returning.
            if TID_WORDS[slot].load(Ordering::SeqCst) != tid {
                exit(0xb7);
            }
            for other in &tids[..slot] {
                if *other == tid {
                    exit(0xb8);
                }
            }
            tids[slot] = tid;
        }
        // Let every worker reach its gate wait before opening the gate, so the
        // wake below moves threads that are really parked.
        while READY.load(Ordering::SeqCst) != WORKERS as u64 {
            syscall(SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
        }
        GATE.store(1, Ordering::SeqCst);
        if syscall(SYS_FUTEX, gate_address(), FUTEX_WAKE, WORKERS as u64, 0, 0, 0)
            != WORKERS as u64
        {
            exit(0xb9);
        }
        // Park until the last worker has reported; every worker wakes this thread.
        loop {
            let done = u64::from(FINISHED.load(Ordering::SeqCst));
            if done == WORKERS as u64 {
                break;
            }
            syscall(SYS_FUTEX, done_address(), FUTEX_WAIT, done, 0, 0, 0);
        }
        if COUNTER.load(Ordering::SeqCst) != WORKERS as u64 * INCREMENTS {
            exit(0xba);
        }
        if WOKEN.load(Ordering::SeqCst) != WORKERS as u64 {
            exit(0xbb);
        }
        // Every worker wrote its own marker into its own thread-local block.
        for slot in 0..WORKERS {
            let address = tls_base + slot as u64 * 4096 + TLS_MARKER_OFFSET;
            let marker = core::ptr::read_volatile(address as *const u64);
            if marker != TLS_MARKER_BASE + slot as u64 {
                exit(0xbc);
            }
        }
        // Every worker's tid word is zero: the kernel cleared it when the thread
        // exited, so no thread was left behind.
        if TID_WORDS
            .iter()
            .any(|word| word.load(Ordering::SeqCst) != 0)
        {
            exit(0xbd);
        }
        // The syscall now reports this thread's id, and the process id is still 1.
        if syscall(SYS_GETTID, 0, 0, 0, 0, 0, 0) != 1
            || syscall(39, 0, 0, 0, 0, 0, 0) != 1
        {
            exit(0xbe);
        }
        // A stale expected value must answer `EAGAIN` instead of blocking.
        if syscall(SYS_FUTEX, done_address(), FUTEX_WAIT, 0, 0, 0, 0) != EAGAIN {
            exit(0xbf);
        }
    }
    write(b"VANTHEOR linux: threads counter=");
    write_number(COUNTER.load(Ordering::SeqCst));
    write(b" workers=");
    write_number(WOKEN.load(Ordering::SeqCst));
    write(b" futex=ok tls=ok tid=ok\n");
}

/// Writes an unsigned decimal number without an allocator.
fn write_number(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    write(&digits[start..]);
}

core::arch::global_asm!(
    ".global _start",
    ".type _start,@function",
    "_start:",
    "mov rdi, rsp",
    "and rsp, -16",
    "call linux_start",
    "ud2",
);

/// Real entry point: keeps the entry stack pointer before any Rust code touches
/// the stack, so the auxiliary vector the kernel wrote stays readable.
#[unsafe(no_mangle)]
pub extern "C" fn linux_start(stack: *const u64) -> ! {
    let failures = check_startup(stack);
    if failures != 0 {
        exit(0x90 + u64::from(failures));
    }
    start_body()
}

/// Walks `argc`/`argv`/`envp`/auxv and the startup syscall surface, returning
/// the number of contract violations it found.
fn check_startup(stack: *const u64) -> u32 {
    let mut failures = 0u32;
    let mut pagesz = 0u64;
    let mut phdr = 0u64;
    let mut phent = 0u64;
    let mut phnum = 0u64;
    let mut entry = 0u64;
    let mut secure = 1u64;
    let mut random = 0u64;
    let mut execfn = 0u64;
    // SAFETY: The kernel built this stack before entering ring 3, so every read
    // below stays inside the mapped stack pages until the `AT_NULL` pair.
    unsafe {
        let mut cursor = stack;
        let argc = *cursor;
        if argc != 1 {
            failures += 1;
        }
        cursor = cursor.add(1);
        let argv0 = *cursor;
        if argv0 == 0 || *(argv0 as *const u8) != b'/' {
            failures += 1;
        }
        cursor = cursor.add(argc as usize);
        if *cursor != 0 {
            failures += 1;
        }
        cursor = cursor.add(1);
        while *cursor != 0 {
            cursor = cursor.add(1);
        }
        cursor = cursor.add(1);
        loop {
            let key = *cursor;
            let value = *cursor.add(1);
            cursor = cursor.add(2);
            if key == 0 {
                break;
            }
            match key {
                3 => phdr = value,
                4 => phent = value,
                5 => phnum = value,
                6 => pagesz = value,
                9 => entry = value,
                23 => secure = value,
                25 => random = value,
                31 => execfn = value,
                _ => {}
            }
        }
        if pagesz != 4096 {
            failures += 1;
        }
        if phdr == 0 || *(phdr as *const u32) != 1 {
            failures += 1;
        }
        if phent != 56 || phnum == 0 {
            failures += 1;
        }
        if entry == 0 || secure != 0 {
            failures += 1;
        }
        if random == 0 {
            failures += 1;
        } else {
            let bytes = random as *const u8;
            if (0..16).all(|index| *bytes.add(index) == 0) {
                failures += 1;
            }
        }
        if execfn == 0 || *(execfn as *const u8) != b'/' {
            failures += 1;
        }
    }
    // `munmap` has to really clear the leaf: mapping the same page again only
    // succeeds when the page table lost it.
    // SAFETY: Same syscall ABI as everywhere else in this program.
    unsafe {
        let probe = MMAP_ADDRESS + 0x8000;
        if syscall(9, probe, 4096, 3, 0x32, u64::MAX, 0) != probe
            || syscall(11, probe, 4096, 0, 0, 0, 0) != 0
            || syscall(9, probe, 4096, 3, 0x32, u64::MAX, 0) != probe
        {
            failures += 1;
        }
        // rt_sigaction(SIGINT, NULL, NULL, 8) and rt_sigprocmask(SIG_BLOCK, ...).
        if syscall(13, 2, 0, 0, 8, 0, 0) != 0 || syscall(14, 0, 0, 0, 8, 0, 0) != 0 {
            failures += 1;
        }
        let mut link = [0u8; 16];
        let count = syscall(
            89,
            PROC_SELF.as_ptr() as u64,
            link.as_mut_ptr() as u64,
            16,
            0,
            0,
            0,
        );
        if count != 5 || &link[..5] != b"/init" {
            failures += 1;
        }
    }
    failures
}

fn start_body() -> ! {
    if write(HELLO) != HELLO.len() as u64 {
        exit(0x70);
    }
    // SAFETY: The remaining calls follow the same kernel-verified ABI.
    unsafe {
        if syscall(39, 0, 0, 0, 0, 0, 0) != 1 {
            exit(0x71);
        }

        let mut uts = [0u8; 390];
        if syscall(63, uts.as_mut_ptr() as u64, 0, 0, 0, 0, 0) != 0
            || !uts.starts_with(b"Vantheor")
            || !uts[65..69].eq(b"vant")
        {
            exit(0x72);
        }

        let mut clock = [0u64; 2];
        if syscall(228, 1, clock.as_mut_ptr() as u64, 0, 0, 0, 0) != 0 {
            exit(0x73);
        }

        // Anonymous private mapping at a fixed address inside the compat window.
        let mapped = syscall(9, MMAP_ADDRESS, 4096, 3, 0x32, u64::MAX, 0);
        if mapped != MMAP_ADDRESS {
            exit(0x74);
        }
        let cell = mapped as *mut u8;
        *cell = 0x5a;
        if *cell != 0x5a {
            exit(0x75);
        }

        if syscall(202, mapped, 1, 1, 0, 0, 0) != 0 {
            exit(0x76);
        }
        if syscall(202, mapped, 0, 0, 0, 0, 0) != (-11i64) as u64 {
            exit(0x77);
        }

        // arch_prctl: install FS_BASE, read the MSR back, then let the CPU apply
        // it. The %fs store and load below fail unless the base is really live.
        if syscall(0x9e, 0x1002, mapped, 0, 0, 0, 0) != 0 {
            exit(0x79);
        }
        let mut base = 0u64;
        if syscall(0x9e, 0x1003, &mut base as *mut u64 as u64, 0, 0, 0, 0) != 0
            || base != mapped
        {
            exit(0x7a);
        }
        let probe: u64 = 0x1122_3344_5566_7788;
        asm!("mov fs:[0x20], {value}", value = in(reg) probe,
             options(nostack, preserves_flags));
        let read_back: u64;
        asm!("mov {value}, fs:[0x20]", value = out(reg) read_back,
             options(nostack, preserves_flags));
        if read_back != probe {
            exit(0x7b);
        }

        // brk: the initial break is above image and mmap, growth maps real pages.
        let heap = syscall(12, 0, 0, 0, 0, 0, 0);
        if heap < HEAP_FLOOR {
            exit(0x7c);
        }
        let grown = heap + 8192;
        if syscall(12, grown, 0, 0, 0, 0, 0) != grown {
            exit(0x7d);
        }
        let tail = (grown - 1) as *mut u8;
        *tail = 0xa5;
        if *tail != 0xa5 {
            exit(0x7e);
        }
        if syscall(12, 0, 0, 0, 0, 0, 0) != grown {
            exit(0x7f);
        }

        // The kernel must zero this word when the program exits.
        let tid_word = (mapped + 0x40) as *mut u64;
        *tid_word = 1;
        if syscall(218, tid_word as u64, 0, 0, 0, 0, 0) != 1 {
            exit(0x80);
        }

        let mut random = [0u8; 16];
        if syscall(318, random.as_mut_ptr() as u64, 16, 0, 0, 0, 0) != 16 {
            exit(0x81);
        }
        if random.iter().all(|byte| *byte == 0) {
            exit(0x82);
        }

        let first = b"VANTHEOR linux: writev a";
        let second = b" and b\n";
        let vecs = [
            IoVec { base: first.as_ptr() as u64, len: first.len() as u64 },
            IoVec { base: second.as_ptr() as u64, len: second.len() as u64 },
        ];
        let total = (first.len() + second.len()) as u64;
        if syscall(20, vecs.as_ptr() as u64, vecs.len() as u64, 0, 0, 0, 0) != total {
            exit(0x83);
        }

        // /proc: the virtual status file must be openable, readable and
        // closeable through the descriptor table, and lseek must rewind it.
        let status_fd = syscall(2, PROC_STATUS.as_ptr() as u64, 0, 0, 0, 0, 0);
        if status_fd < 3 {
            exit(0x84);
        }
        let mut status = [0u8; 64];
        let status_bytes = syscall(
            0,
            status_fd,
            status.as_mut_ptr() as u64,
            status.len() as u64,
            0,
            0,
            0,
        );
        if status_bytes < 5 || &status[..5] != b"Name:" {
            exit(0x85);
        }
        if syscall(3, status_fd, 0, 0, 0, 0, 0) != 0 {
            exit(0x86);
        }
        let cpu_fd = syscall(2, PROC_CPUINFO.as_ptr() as u64, 0, 0, 0, 0, 0);
        if cpu_fd < 3 {
            exit(0x87);
        }
        let mut info = [0u8; 48];
        if syscall(0, cpu_fd, info.as_mut_ptr() as u64, info.len() as u64, 0, 0, 0) == 0
            || &info[..9] != b"processor"
        {
            exit(0x88);
        }
        if syscall(8, cpu_fd, 0, 0, 0, 0, 0) != 0 {
            exit(0x89);
        }
        if syscall(0, cpu_fd, info.as_mut_ptr() as u64, info.len() as u64, 0, 0, 0) == 0 {
            exit(0x8a);
        }
        if syscall(3, cpu_fd, 0, 0, 0, 0, 0) != 0 {
            exit(0x8b);
        }

        // Unix domain socket pair: bytes written to one end are readable from
        // the other, in both directions.
        let mut pair = [0u32; 2];
        if syscall(53, 1, 1, 0, pair.as_mut_ptr() as u64, 0, 0) != 0 {
            exit(0x8c);
        }
        let first = u64::from(pair[0]);
        let second = u64::from(pair[1]);
        let ping = b"unix-ping";
        if syscall(1, first, ping.as_ptr() as u64, ping.len() as u64, 0, 0, 0)
            != ping.len() as u64
        {
            exit(0x8d);
        }
        let mut received = [0u8; 16];
        if syscall(0, second, received.as_mut_ptr() as u64, ping.len() as u64, 0, 0, 0)
            != ping.len() as u64
            || &received[..ping.len()] != ping
        {
            exit(0x8e);
        }
        let pong = b"unix-pong";
        if syscall(1, second, pong.as_ptr() as u64, pong.len() as u64, 0, 0, 0)
            != pong.len() as u64
        {
            exit(0x8f);
        }
        if syscall(0, first, received.as_mut_ptr() as u64, pong.len() as u64, 0, 0, 0)
            != pong.len() as u64
            || &received[..pong.len()] != pong
        {
            exit(0x94);
        }

        // epoll: register the second end, queue a byte on the first end and
        // require epoll_wait to report exactly that descriptor.
        let epfd = syscall(291, 0, 0, 0, 0, 0, 0);
        if epfd < 3 {
            exit(0x95);
        }
        let mut request = [0u8; 12];
        request[..4].copy_from_slice(&1u32.to_le_bytes());
        request[4..].copy_from_slice(&0x1234_5678u64.to_le_bytes());
        if syscall(233, epfd, 1, second, request.as_ptr() as u64, 0, 0) != 0 {
            exit(0x96);
        }
        let notice = b"epoll-ready";
        if syscall(1, first, notice.as_ptr() as u64, notice.len() as u64, 0, 0, 0)
            != notice.len() as u64
        {
            exit(0x97);
        }
        let mut response = [0u8; 12];
        let ready = syscall(232, epfd, response.as_mut_ptr() as u64, 1, 20, 0, 0);
        let tag = u64::from_le_bytes(response[4..12].try_into().unwrap());
        if ready != 1 || tag != 0x1234_5678 {
            exit(0x98);
        }
        if syscall(0, second, received.as_mut_ptr() as u64, notice.len() as u64, 0, 0, 0)
            != notice.len() as u64
        {
            exit(0x99);
        }
        // A second epoll instance must exist independently of the first.
        let epfd2 = syscall(291, 0, 0, 0, 0, 0, 0);
        if epfd2 < 3 || epfd2 == epfd {
            exit(0x9e);
        }
        if syscall(3, epfd2, 0, 0, 0, 0, 0) != 0 {
            exit(0x9f);
        }

        if syscall(3, first, 0, 0, 0, 0, 0) != 0
            || syscall(3, second, 0, 0, 0, 0, 0) != 0
            || syscall(3, epfd, 0, 0, 0, 0, 0) != 0
        {
            exit(0x9a);
        }

        // Named Unix domain socket: bind publishes a pathname, connect reaches
        // it, accept returns the peer end, and a duplicate bind is refused.
        let server = syscall(41, 1, 1, 0, 0, 0, 0);
        let client = syscall(41, 1, 1, 0, 0, 0, 0);
        if server < 3 || client < 3 {
            exit(0xa0);
        }
        if syscall(
            49,
            server,
            SOCKET_PATH.as_ptr() as u64,
            SOCKET_PATH.len() as u64,
            0,
            0,
            0,
        ) != 0
        {
            exit(0xa1);
        }
        if syscall(50, server, 2, 0, 0, 0, 0) != 0 {
            exit(0xa2);
        }
        if syscall(
            42,
            client,
            SOCKET_PATH.as_ptr() as u64,
            SOCKET_PATH.len() as u64,
            0,
            0,
            0,
        ) != 0
        {
            exit(0xa3);
        }
        let peer = syscall(43, server, 0, 0, 0, 0, 0);
        if peer < 3 {
            exit(0xa4);
        }
        let named = b"named-ping";
        if syscall(1, client, named.as_ptr() as u64, named.len() as u64, 0, 0, 0)
            != named.len() as u64
        {
            exit(0xa5);
        }
        if syscall(0, peer, received.as_mut_ptr() as u64, named.len() as u64, 0, 0, 0)
            != named.len() as u64
            || &received[..named.len()] != named
        {
            exit(0xa6);
        }
        let back = b"named-pong";
        if syscall(1, peer, back.as_ptr() as u64, back.len() as u64, 0, 0, 0)
            != back.len() as u64
        {
            exit(0xa7);
        }
        if syscall(0, client, received.as_mut_ptr() as u64, back.len() as u64, 0, 0, 0)
            != back.len() as u64
            || &received[..back.len()] != back
        {
            exit(0xa8);
        }
        let duplicate = syscall(41, 1, 1, 0, 0, 0, 0);
        if duplicate < 3 {
            exit(0xa9);
        }
        if syscall(
            49,
            duplicate,
            SOCKET_PATH.as_ptr() as u64,
            SOCKET_PATH.len() as u64,
            0,
            0,
            0,
        ) != (-98i64) as u64
        {
            exit(0xaa);
        }
        if syscall(3, duplicate, 0, 0, 0, 0, 0) != 0
            || syscall(3, peer, 0, 0, 0, 0, 0) != 0
            || syscall(3, client, 0, 0, 0, 0, 0) != 0
            || syscall(3, server, 0, 0, 0, 0, 0) != 0
        {
            exit(0xab);
        }

        // `/proc/version` is one of the eleven published virtual files.
        let version_fd = syscall(2, PROC_VERSION.as_ptr() as u64, 0, 0, 0, 0, 0);
        if version_fd < 3 {
            exit(0xac);
        }
        let mut version = [0u8; 16];
        if syscall(
            0,
            version_fd,
            version.as_mut_ptr() as u64,
            version.len() as u64,
            0,
            0,
            0,
        ) == 0
            || &version[..6] != b"Linux "
        {
            exit(0xad);
        }
        if syscall(3, version_fd, 0, 0, 0, 0, 0) != 0 {
            exit(0xae);
        }

        // Signal delivery: install a handler, raise SIGUSR1 and require the
        // handler to have written its cell before kill returned.
        let cell = MMAP_ADDRESS + 0x80;
        core::ptr::write_volatile(cell as *mut u64, 0);
        let mut action = [0u64; 4];
        action[0] = sigusr1_handler as *const () as usize as u64;
        if syscall(13, 10, action.as_ptr() as u64, 0, 8, 0, 0) != 0 {
            exit(0x9b);
        }
        if syscall(62, 1, 10, 0, 0, 0, 0) != 0 {
            exit(0x9c);
        }
        if core::ptr::read_volatile(cell as *const u64) != 10 {
            exit(0x9d);
        }
    }
    thread_checks();
    if write(DONE) != DONE.len() as u64 {
        exit(0x78);
    }
    exit(0)
}
