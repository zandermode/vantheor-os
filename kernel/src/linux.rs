//! Linux x86-64 compatibility subsystem.
//!
//! The subsystem loads a real ELF64 image (built by the toolchain, not a
//! hand-written blob), activates a private user address space, and serves the
//! Linux syscall ABI through the `syscall` instruction. No Linux kernel code or
//! virtual machine is involved: every request is translated into VANTHEOR services
//! (serial output, frame allocation, page-table edits, timer ticks).
//!
//! A program may also be multi-threaded: `clone` with `CLONE_VM` adds a thread
//! that shares the address space, and the compat layer multiplexes those threads
//! on the single kernel thread that runs it. A switch happens only on a syscall
//! boundary — `futex(FUTEX_WAIT)`, `sched_yield`, or a thread exit — so every
//! thread is either running in ring 3 or parked with its register frame in the
//! thread table (see `vantheor-uthread`). Threads therefore never run in
//! parallel; `futex` waits and wakes are real, but they order the same processor.

use core::{
    arch::{asm, global_asm},
    fmt::Write,
    ptr, slice,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

use vantheor_linux_abi as abi;
use vantheor_serial::SerialPort;
use vantheor_uthread::{Context, Threads};

use crate::memory;

const IMAGE: &[u8] = include_bytes!(env!("LINUX_SMOKE_ELF"));
/// External static libc binary: Rust `std` linked against musl as a static PIE.
const EXTERNAL: &[u8] = include_bytes!(env!("LINUX_EXTERNAL_ELF"));
const EXTERNAL_BASE: u64 = memory::USER_BASE + 0x4_0000;
const EXTERNAL_MAX_BYTES: usize = 512 * 1024;
const EXTERNAL_PAGES: usize = 160;
const EXTERNAL_STACK_TOP: u64 = memory::USER_BASE + 0x1f_0000;
const EXTERNAL_STACK_PAGES: u64 = 16;
static mut EXTERNAL_IMAGE: [u8; EXTERNAL_MAX_BYTES] = [0; EXTERNAL_MAX_BYTES];
static MMAP_CURSOR: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_SYSCALL: AtomicU64 = AtomicU64::new(0);
/// Position-independent executable and the shared object it names in `DT_NEEDED`.
const DYN_MAIN: &[u8] = include_bytes!(env!("LINUX_DYN_MAIN_ELF"));
const DYN_LIB: &[u8] = include_bytes!(env!("LINUX_DYN_LIB_SO"));
const MAX_WRITE_BYTES: u64 = 256;
const IMAGE_PAGES: usize = 8;
/// Timer frequency reported by the APIC calibration during Phase 2.
const TIMER_HZ: u64 = 100;

/// Start of the compat heap `brk` grows. It sits above the image and the
/// anonymous mapping window and below the user stack.
const HEAP_BASE: u64 = memory::USER_BASE + 0x10_0000;
/// Upper bound on heap growth, keeping the heap clear of the user stack.
const MAX_HEAP_BYTES: u64 = 0x8_0000;
/// `IA32_FS_BASE`; `arch_prctl(ARCH_SET_FS)` writes it and `ARCH_GET_FS` reads
/// it back, which is how a thread-local storage pointer reaches the CPU.
const IA32_FS_BASE: u32 = 0xc000_0100;

/// The embedded ELF64 smoke program, exposed for release-time verification.
pub(crate) fn image() -> &'static [u8] {
    IMAGE
}

/// The dynamically linked pair, exposed for release-time verification.
pub(crate) fn dynamic_images() -> (&'static [u8], &'static [u8]) {
    (DYN_MAIN, DYN_LIB)
}

// ---------------------------------------------------------------------------
// Dynamic linking: a kernel-side loader for one executable and one library.
// ---------------------------------------------------------------------------

/// Where the dynamic phase maps its two modules. Both bases are page aligned and
/// far enough apart that neither image can reach the other.
const DYN_MAIN_BASE: u64 = memory::USER_BASE + 0x1_0000;
const DYN_LIB_BASE: u64 = memory::USER_BASE + 0x8_0000;
/// Page holding the static TLS block; the thread pointer sits at its end.
const DYN_TLS_PAGE: u64 = memory::USER_BASE + 0x1_a000;
/// First page of the thread control block. The thread pointer names this page, so
/// `%fs:0` reads the self pointer the ABI expects there and the TLS block sits
/// directly below it.
const DYN_THREAD_POINTER: u64 = memory::USER_BASE + 0x1_b000;
/// Top of the dynamic phase's stack: two pages clear of the thread block.
const DYN_STACK_TOP: u64 = memory::USER_BASE + 0x1_e000;
/// One module's load image is copied here before relocation, so the loader never
/// writes into read-only kernel data and can bounds check every fixup.
const DYN_MODULE_BYTES: usize = 16 * 1024;
/// Upper bound on the pages the pair plus its TLS block may occupy.
const DYN_PAGES: usize = 12;
/// The value `linux_dyn_lib` publishes in `.tdata`; the boot log reports it only
/// after the loader copied it into the static TLS block.
const DYN_TLS_MAGIC: u64 = 0x1122_3344_5566_7788;

static mut DYN_MAIN_IMAGE: [u8; DYN_MODULE_BYTES] = [0; DYN_MODULE_BYTES];
static mut DYN_LIB_IMAGE: [u8; DYN_MODULE_BYTES] = [0; DYN_MODULE_BYTES];
static mut DYN_TLS_BLOCK: [u8; abi::PAGE_SIZE as usize] = [0; abi::PAGE_SIZE as usize];
/// Thread control block the thread pointer names: a self pointer at `%fs:0` and
/// the same value at `%fs:16`, matching the x86-64 `tcbhead_t` opening fields.
static mut DYN_THREAD_BLOCK: [u8; abi::PAGE_SIZE as usize] = [0; abi::PAGE_SIZE as usize];

static EXIT_STATUS: AtomicU64 = AtomicU64::new(u64::MAX);
static SYSCALL_COUNT: AtomicU64 = AtomicU64::new(0);
static MMAP_ADDRESS: AtomicU64 = AtomicU64::new(0);
/// Current program break, or zero before the first `brk` that reads it.
static HEAP_BREAK: AtomicU64 = AtomicU64::new(0);
/// Every user thread of the running program, edited with interrupts masked.
static THREADS: crate::sync::IrqLock<Threads> = crate::sync::IrqLock::new(Threads::new());
/// Slot whose register frame the processor is executing right now.
static CURRENT_THREAD: AtomicUsize = AtomicUsize::new(0);
/// Thread switches the compat layer performed at a syscall boundary.
static THREAD_SWITCHES: AtomicU64 = AtomicU64::new(0);
/// Tid words the kernel really zeroed when their thread exited.
static TID_WORDS: AtomicU64 = AtomicU64::new(0);
/// `FUTEX_WAIT` calls refused because no other thread could ever wake them.
static FUTEX_DEADLOCKS: AtomicU64 = AtomicU64::new(0);
/// Set once exit really wrote zero to the word registered by the first thread.
static CLEAR_CHILD_TID_DONE: AtomicU64 = AtomicU64::new(0);
/// Bytes returned by `getrandom`, so the boot log reports actual entropy output.
static RANDOM_BYTES: AtomicU64 = AtomicU64::new(0);
/// Auxiliary vector pairs written to the entry stack, excluding `AT_NULL`.
static AUXV_ENTRIES: AtomicU64 = AtomicU64::new(0);
/// `AT_PHDR` the entry stack advertised, so the boot log proves it is mapped.
static AUXV_PHDR: AtomicU64 = AtomicU64::new(0);
/// Bit mask of the startup signal calls that answered zero (`1` action, `2` mask).
static SIGNAL_OK: AtomicU64 = AtomicU64::new(0);
/// Pages `munmap` really cleared and returned to the frame pool.
static UNMAPPED_PAGES: AtomicU64 = AtomicU64::new(0);
/// Bytes `readlink("/proc/self/exe")` answered.
static EXEC_PATH_BYTES: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// File descriptors, /proc, Unix domain sockets, epoll and signal delivery.
// ---------------------------------------------------------------------------

/// Descriptor slots the compat layer owns; 0-2 are the standard streams.
const MAX_FDS: usize = 16;
const FD_EMPTY: u8 = 0;
const FD_STDIO: u8 = 1;
const FD_PROC: u8 = 2;
const FD_UNIX: u8 = 3;
const FD_EPOLL: u8 = 4;
const FD_SOCKET: u8 = 5;

/// States a `socket(AF_UNIX, SOCK_STREAM)` descriptor moves through.
const SOCKET_FREE: u8 = 0;
const SOCKET_BOUND: u8 = 1;
const SOCKET_LISTENING: u8 = 2;
const SOCKET_CONNECTED: u8 = 3;

/// Independent epoll instances the compatibility layer hands out.
const EPOLL_INSTANCES: usize = 4;
/// Longest pathname `bind` records, and how many endpoints can be published.
const UNIX_PATH_MAX: usize = 32;
const UNIX_LISTENERS: usize = 4;

/// Virtual files `/proc` answers, in the order `proc_index` names them.
const PROC_FILES: [(&[u8], &[u8]); 11] = [
    (
        b"/proc/cpuinfo",
        b"processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: VANTHEOR virtual CPU\ncpu MHz\t\t: 2400.000\nflags\t\t: fpu tsc msr syscall\n",
    ),
    (
        b"/proc/self/status",
        b"Name:\tinit\nState:\tR (running)\nTgid:\t1\nPid:\t1\nPPid:\t0\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nThreads:\t1\nVmSize:\t 8192 kB\n",
    ),
    (
        b"/proc/self/maps",
        b"008000000000-008000010000 r-xp 00000000 00:00 0 /init\n",
    ),
    (b"/proc/self/cmdline", b"/init\0"),
    (
        b"/proc/meminfo",
        b"MemTotal:\t  262144 kB\nMemFree:\t  131072 kB\nMemAvailable:\t  131072 kB\n",
    ),
    (
        b"/proc/version",
        b"Linux version 6.1.0-vantheor (compat@vantheor) #1 SMP\n",
    ),
    (
        b"/proc/self/stat",
        b"1 (init) R 0 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 0 0 0 0\n",
    ),
    (
        b"/proc/interrupts",
        b"           CPU0\n  0:       1234   IO-APIC   2-edge      timer\n  1:         42   IO-APIC   1-edge      i8042\n",
    ),
    (
        b"/proc/filesystems",
        b"nodev\tproc\nnodev\tdevtmpfs\n\text2\n\tvantheorfs\n",
    ),
    (
        b"/proc/mounts",
        b"/dev/vda / vantheorfs rw,relatime 0 0\nproc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\n",
    ),
    (b"/proc/uptime", b"1234.56 9876.54\n"),
];

/// Bytes one Unix-domain queue holds before `write` reports `EAGAIN`.
const UNIX_QUEUE_BYTES: usize = 256;
/// Pairs `socketpair` can hand out at once.
const UNIX_PAIRS: usize = 2;

/// A single-producer, single-consumer byte queue.
#[derive(Clone, Copy)]
struct ByteQueue {
    data: [u8; UNIX_QUEUE_BYTES],
    start: usize,
    end: usize,
}

const QUEUE_EMPTY: ByteQueue = ByteQueue {
    data: [0; UNIX_QUEUE_BYTES],
    start: 0,
    end: 0,
};

impl ByteQueue {
    fn len(&self) -> usize {
        self.end - self.start
    }

    fn push(&mut self, bytes: &[u8]) -> usize {
        let room = UNIX_QUEUE_BYTES - self.len();
        let take = bytes.len().min(room);
        for (index, byte) in bytes[..take].iter().enumerate() {
            self.data[self.end + index] = *byte;
        }
        self.end += take;
        take
    }

    fn pop(&mut self, out: &mut [u8]) -> usize {
        let take = out.len().min(self.len());
        for (index, byte) in self.data[self.start..self.start + take].iter().enumerate() {
            out[index] = *byte;
        }
        self.start += take;
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
        }
        take
    }
}

/// One `socketpair` instance: `queues[side]` holds bytes waiting for that side.
#[derive(Clone, Copy)]
struct UnixPair {
    queues: [ByteQueue; 2],
    used: bool,
}

const UNIX_PAIR_EMPTY: UnixPair = UnixPair {
    queues: [QUEUE_EMPTY; 2],
    used: false,
};

struct FdTable {
    kinds: [u8; MAX_FDS],
    proc_index: [u8; MAX_FDS],
    offsets: [u64; MAX_FDS],
    pair: [u8; MAX_FDS],
    side: [u8; MAX_FDS],
    /// `SOCKET_*` state for descriptors created by `socket`.
    state: [u8; MAX_FDS],
    /// Index into `EPOLL` for `FD_EPOLL` descriptors.
    epoll: [u8; MAX_FDS],
}

const FD_TABLE_EMPTY: FdTable = FdTable {
    kinds: [FD_EMPTY; MAX_FDS],
    proc_index: [0; MAX_FDS],
    offsets: [0; MAX_FDS],
    pair: [0; MAX_FDS],
    side: [0; MAX_FDS],
    state: [0; MAX_FDS],
    epoll: [0; MAX_FDS],
};

static FDS: crate::sync::IrqLock<FdTable> = crate::sync::IrqLock::new(FdTable {
    kinds: [
        FD_STDIO, FD_STDIO, FD_STDIO, FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY,
        FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY, FD_EMPTY,
    ],
    proc_index: [0; MAX_FDS],
    offsets: [0; MAX_FDS],
    pair: [0; MAX_FDS],
    side: [0; MAX_FDS],
    state: [0; MAX_FDS],
    epoll: [0; MAX_FDS],
});
static UNIX: crate::sync::IrqLock<[UnixPair; UNIX_PAIRS]> =
    crate::sync::IrqLock::new([UNIX_PAIR_EMPTY; UNIX_PAIRS]);

/// A pathname published by `bind`, plus the pair `connect` queued for `accept`.
#[derive(Clone, Copy)]
struct Listener {
    path: [u8; UNIX_PATH_MAX],
    /// Bytes of `path` that are meaningful.
    length: u8,
    /// Descriptor that published the name; `accept` is called on it.
    fd: u8,
    /// Pair index + 1 waiting for `accept`, or 0 when no client is queued.
    pending: u8,
    used: bool,
}

const LISTENER_EMPTY: Listener = Listener {
    path: [0; UNIX_PATH_MAX],
    length: 0,
    fd: 0,
    pending: 0,
    used: false,
};

static LISTENERS: crate::sync::IrqLock<[Listener; UNIX_LISTENERS]> =
    crate::sync::IrqLock::new([LISTENER_EMPTY; UNIX_LISTENERS]);

/// One registration made through `epoll_ctl`.
#[derive(Clone, Copy)]
struct EpollEntry {
    fd: u8,
    events: u32,
    data: u64,
    used: bool,
}

const EPOLL_ENTRY_EMPTY: EpollEntry = EpollEntry {
    fd: 0,
    events: 0,
    data: 0,
    used: false,
};

struct EpollTable {
    entries: [EpollEntry; 8],
    created: bool,
}

const EPOLL_TABLE_EMPTY: EpollTable = EpollTable {
    entries: [EPOLL_ENTRY_EMPTY; 8],
    created: false,
};

static EPOLL: crate::sync::IrqLock<[EpollTable; EPOLL_INSTANCES]> =
    crate::sync::IrqLock::new([EPOLL_TABLE_EMPTY; EPOLL_INSTANCES]);

static PROC_OPENS: AtomicU64 = AtomicU64::new(0);
static PROC_BYTES: AtomicU64 = AtomicU64::new(0);
static UNIX_BYTES: AtomicU64 = AtomicU64::new(0);
static UNIX_BINDS: AtomicU64 = AtomicU64::new(0);
static UNIX_CONNECTS: AtomicU64 = AtomicU64::new(0);
static UNIX_ACCEPTS: AtomicU64 = AtomicU64::new(0);
static EPOLL_EVENTS: AtomicU64 = AtomicU64::new(0);
static SIGNAL_DELIVERED: AtomicU64 = AtomicU64::new(0);
static SIGNAL_RETURNS: AtomicU64 = AtomicU64::new(0);
static SIGNAL_PENDING: AtomicU64 = AtomicU64::new(0);
static SIGNAL_HANDLER: AtomicU64 = AtomicU64::new(0);
static SAVED_RSP: AtomicU64 = AtomicU64::new(0);
static SAVED_RIP: AtomicU64 = AtomicU64::new(0);
static SAVED_RFLAGS: AtomicU64 = AtomicU64::new(0);
static SAVED_RAX: AtomicU64 = AtomicU64::new(0);

/// Executable page holding `mov eax, 15; syscall; ud2`: the return address a
/// delivered signal handler lands on, which turns its `ret` into
/// `rt_sigreturn` and lets the kernel restore the interrupted context.
const TRAMPOLINE_ADDRESS: u64 = memory::USER_BASE + 0x1_0000;
const TRAMPOLINE_CODE: [u8; 9] = [0xb8, 0x0f, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x0f, 0x0b];

/// Register frame the syscall stub builds before calling [`vantheor_linux_dispatch`].
///
/// Besides the syscall ABI's own registers it carries the callee-saved ones,
/// because a switch resumes a different thread and the Rust handler that returns
/// to the stub has no way to hand those over: they belong to the thread that was
/// interrupted, not to the kernel stack that is about to be abandoned.
#[repr(C)]
pub struct SyscallFrame {
    /// Syscall number on entry, result on return.
    nr: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    rip: u64,
    rflags: u64,
    rsp: u64,
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
}

impl SyscallFrame {
    /// Copies the frame into the thread table's representation.
    fn context(&self) -> Context {
        Context {
            result: self.nr,
            a0: self.a0,
            a1: self.a1,
            a2: self.a2,
            a3: self.a3,
            a4: self.a4,
            a5: self.a5,
            rip: self.rip,
            rflags: self.rflags,
            rsp: self.rsp,
            rbx: self.rbx,
            rbp: self.rbp,
            r12: self.r12,
            r13: self.r13,
            r14: self.r14,
            r15: self.r15,
        }
    }

    /// Loads another thread's frame, which is how a switch resumes it.
    fn set_context(&mut self, context: Context) {
        self.nr = context.result;
        self.a0 = context.a0;
        self.a1 = context.a1;
        self.a2 = context.a2;
        self.a3 = context.a3;
        self.a4 = context.a4;
        self.a5 = context.a5;
        self.rip = context.rip;
        self.rflags = context.rflags;
        self.rsp = context.rsp;
        self.rbx = context.rbx;
        self.rbp = context.rbp;
        self.r12 = context.r12;
        self.r13 = context.r13;
        self.r14 = context.r14;
        self.r15 = context.r15;
    }
}

#[repr(C)]
struct EnterFrame {
    rip: u64,
    rsp: u64,
    rflags: u64,
}

global_asm!(
    r#"
    .section .text.vantheor_linux,"ax",@progbits

    // rdi -> EnterFrame (rip, rsp, rflags). Saves the kernel continuation and
    // drops to CPL 3 through SYSRET.
    .global vantheor_linux_enter
    vantheor_linux_enter:
        mov [rip + vantheor_linux_saved_rsp], rsp
        mov [rip + vantheor_linux_saved_rbx], rbx
        mov [rip + vantheor_linux_saved_rbp], rbp
        mov [rip + vantheor_linux_saved_r12], r12
        mov [rip + vantheor_linux_saved_r13], r13
        mov [rip + vantheor_linux_saved_r14], r14
        mov [rip + vantheor_linux_saved_r15], r15
        lea rax, [rip + vantheor_linux_kernel_stack_top]
        mov [rip + vantheor_linux_kernel_rsp], rax
        mov rcx, [rdi]
        mov r11, [rdi + 16]
        mov rsp, [rdi + 8]
        sysretq

    // IA32_LSTAR target. RAX = syscall number, args in RDI/RSI/RDX/R10/R8/R9,
    // RCX = return RIP, R11 = return RFLAGS, RSP is still the user stack.
    // The pushes are ordered so the stack layout matches `SyscallFrame`:
    // [rsp] = nr, [rsp+8..48] = a0..a5, [rsp+56] = rip, [rsp+64] = rflags,
    // [rsp+72] = user rsp, then the callee-saved registers a switch has to
    // carry, because the Rust handler cannot hand them to another thread.
    .global vantheor_linux_syscall_entry
    vantheor_linux_syscall_entry:
        mov [rip + vantheor_linux_user_rsp], rsp
        mov rsp, [rip + vantheor_linux_kernel_rsp]
        push r15
        push r14
        push r13
        push r12
        push rbp
        push rbx
        push qword ptr [rip + vantheor_linux_user_rsp]
        push r11
        push rcx
        push r9
        push r8
        push r10
        push rdx
        push rsi
        push rdi
        push rax
        mov rdi, rsp
        call vantheor_linux_dispatch
        test rax, rax
        jz 2f
        mov rax, [rsp]
        mov rdi, [rsp + 8]
        mov rsi, [rsp + 16]
        mov rdx, [rsp + 24]
        mov r10, [rsp + 32]
        mov r8, [rsp + 40]
        mov r9, [rsp + 48]
        mov rcx, [rsp + 56]
        mov r11, [rsp + 64]
        mov rbx, [rsp + 80]
        mov rbp, [rsp + 88]
        mov r12, [rsp + 96]
        mov r13, [rsp + 104]
        mov r14, [rsp + 112]
        mov r15, [rsp + 120]
        mov rsp, [rsp + 72]
        sysretq
    2:
        // The program exited: unwind to the Rust caller that entered ring 3.
        mov rsp, [rip + vantheor_linux_saved_rsp]
        mov rbx, [rip + vantheor_linux_saved_rbx]
        mov rbp, [rip + vantheor_linux_saved_rbp]
        mov r12, [rip + vantheor_linux_saved_r12]
        mov r13, [rip + vantheor_linux_saved_r13]
        mov r14, [rip + vantheor_linux_saved_r14]
        mov r15, [rip + vantheor_linux_saved_r15]
        ret

    .section .bss.vantheor_linux_stack,"aw",@nobits
    .balign 16
    vantheor_linux_kernel_stack:
        .space 16384
    .global vantheor_linux_kernel_stack_top
    vantheor_linux_kernel_stack_top:

    .section .data.vantheor_linux_state,"aw",@progbits
    .balign 8
    vantheor_linux_saved_rsp:
        .quad 0
    vantheor_linux_saved_rbx:
        .quad 0
    vantheor_linux_saved_rbp:
        .quad 0
    vantheor_linux_saved_r12:
        .quad 0
    vantheor_linux_saved_r13:
        .quad 0
    vantheor_linux_saved_r14:
        .quad 0
    vantheor_linux_saved_r15:
        .quad 0
    vantheor_linux_kernel_rsp:
        .quad 0
    vantheor_linux_user_rsp:
        .quad 0
    "#
);

unsafe extern "C" {
    fn vantheor_linux_enter(frame: *const EnterFrame);
    static vantheor_linux_syscall_entry: u8;
}

/// Loads the smoke ELF and verifies the translated syscall ABI end to end.
pub fn run() -> Result<(), &'static str> {
    EXIT_STATUS.store(u64::MAX, Ordering::SeqCst);
    SYSCALL_COUNT.store(0, Ordering::SeqCst);
    MMAP_ADDRESS.store(0, Ordering::SeqCst);
    MMAP_CURSOR.store(memory::USER_BASE + 0x4_0000, Ordering::SeqCst);
    UNKNOWN_SYSCALL.store(0, Ordering::SeqCst);
    HEAP_BREAK.store(HEAP_BASE, Ordering::SeqCst);
    CLEAR_CHILD_TID_DONE.store(0, Ordering::SeqCst);
    reset_threads();
    RANDOM_BYTES.store(0, Ordering::SeqCst);
    AUXV_ENTRIES.store(0, Ordering::SeqCst);
    AUXV_PHDR.store(0, Ordering::SeqCst);
    SIGNAL_OK.store(0, Ordering::SeqCst);
    UNMAPPED_PAGES.store(0, Ordering::SeqCst);
    EXEC_PATH_BYTES.store(0, Ordering::SeqCst);
    reset_compat_services();
    let image = abi::parse(IMAGE).map_err(|_| "linux compatibility ELF rejected")?;
    let mut pages = [memory::UserPage {
        address: 0,
        bytes: &[],
        executable: false,
        writable: false,
    }; IMAGE_PAGES + 1];
    let mut page_count = 0usize;
    for segment in image.segments() {
        let mut covered = 0u64;
        while covered < segment.memsz as u64 {
            if page_count == IMAGE_PAGES {
                return Err("linux compatibility image needs too many pages");
            }
            let start_vaddr = segment.vaddr + covered;
            let address = start_vaddr & !(abi::PAGE_SIZE - 1);
            let within = start_vaddr & (abi::PAGE_SIZE - 1);
            let span = (abi::PAGE_SIZE - within).min(segment.memsz as u64 - covered);
            let copied = if covered < segment.filesz as u64 {
                (segment.filesz as u64 - covered).min(span)
            } else {
                0
            };
            let start = segment.offset + covered as usize;
            pages[page_count] = memory::UserPage {
                address,
                bytes: &image.bytes()[start..start + copied as usize],
                executable: segment.executable,
                writable: segment.writable,
            };
            page_count += 1;
            covered += span;
        }
    }
    if page_count == IMAGE_PAGES + 1 {
        return Err("linux compatibility image needs too many pages");
    }
    pages[page_count] = memory::UserPage {
        address: TRAMPOLINE_ADDRESS,
        bytes: &TRAMPOLINE_CODE,
        executable: true,
        writable: false,
    };
    page_count += 1;

    let root = memory::create_user_image_space(
        &pages[..page_count],
        memory::USER_STACK_TOP,
        memory::USER_STACK_PAGES,
    )?;
    // SAFETY: The new root keeps every kernel mapping and adds the user pages.
    unsafe { memory::activate_root(root) };

    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR linux: ELF loaded entry={:#x} segments={} pages={}",
        image.entry,
        image.segments().len(),
        page_count
    );
    drop(serial);

    // The entry stack carries argc/argv plus the auxiliary vector programs read
    // to locate their program headers and the per-process random bytes.
    let stack = build_stack(&image)?;
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR linux: auxv entries={} phdr={:#x} stack={:#x}",
        AUXV_ENTRIES.load(Ordering::SeqCst),
        AUXV_PHDR.load(Ordering::SeqCst),
        stack
    );
    drop(serial);

    setup_syscall()?;
    let frame = EnterFrame {
        rip: image.entry,
        rsp: stack,
        rflags: 0x2,
    };
    // SAFETY: The frame points at the mapped image and stack in the active root.
    unsafe { vantheor_linux_enter(&frame) };
    // SAFETY: The program has exited, so no thread-local base may survive it.
    unsafe { write_msr(IA32_FS_BASE, 0) };
    // SAFETY: The kernel root was recorded before the switch.
    unsafe { memory::activate_root(memory::kernel_root()) };
    disable_syscall()?;

    let status = EXIT_STATUS.load(Ordering::SeqCst);
    if status == u64::MAX {
        return Err("linux compatibility program did not exit through syscall");
    }
    let syscalls = SYSCALL_COUNT.load(Ordering::SeqCst);
    let mapped = MMAP_ADDRESS.load(Ordering::SeqCst);
    let brk = HEAP_BREAK.load(Ordering::SeqCst);
    let tid_cleared = CLEAR_CHILD_TID_DONE.load(Ordering::SeqCst);
    let random = RANDOM_BYTES.load(Ordering::SeqCst);
    let signals = SIGNAL_OK.load(Ordering::SeqCst);
    let unmapped = UNMAPPED_PAGES.load(Ordering::SeqCst);
    let exec_path = EXEC_PATH_BYTES.load(Ordering::SeqCst);
    let proc_opens = PROC_OPENS.load(Ordering::SeqCst);
    let proc_bytes = PROC_BYTES.load(Ordering::SeqCst);
    let unix_bytes = UNIX_BYTES.load(Ordering::SeqCst);
    let unix_binds = UNIX_BINDS.load(Ordering::SeqCst);
    let unix_connects = UNIX_CONNECTS.load(Ordering::SeqCst);
    let unix_accepts = UNIX_ACCEPTS.load(Ordering::SeqCst);
    let epoll_events = EPOLL_EVENTS.load(Ordering::SeqCst);
    let signals_delivered = SIGNAL_DELIVERED.load(Ordering::SeqCst);
    let signals_returned = SIGNAL_RETURNS.load(Ordering::SeqCst);
    let handler = SIGNAL_HANDLER.load(Ordering::SeqCst);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR linux: startup signals={signals} munmap_pages={unmapped} exec_path={exec_path}"
    );
    let _ = writeln!(
        serial,
        "VANTHEOR linux: compat services proc_opens={proc_opens} proc_bytes={proc_bytes} proc_files={} unix_bytes={unix_bytes} unix_binds={unix_binds} unix_connects={unix_connects} unix_accepts={unix_accepts} epoll_events={epoll_events} epoll_instances={EPOLL_INSTANCES} signals delivered={signals_delivered} returns={signals_returned} handler={handler:#x}",
        PROC_FILES.len()
    );
    let _ = writeln!(
        serial,
        "VANTHEOR linux: compat verified syscalls={syscalls} exit={status} mmap={mapped:#x} brk={brk:#x} tid_cleared={tid_cleared} random={random}"
    );
    let (clones, thread_exits, futex_waits, futex_wakes, live, waiting) = {
        let threads = THREADS.lock();
        (
            threads.clones(),
            threads.exits(),
            threads.waits(),
            threads.wakes(),
            threads.live(),
            threads.waiting(),
        )
    };
    let switches = THREAD_SWITCHES.load(Ordering::SeqCst);
    let tid_words = TID_WORDS.load(Ordering::SeqCst);
    let deadlocks = FUTEX_DEADLOCKS.load(Ordering::SeqCst);
    let _ = writeln!(
        serial,
        "VANTHEOR linux: threads clones={clones} exits={thread_exits} switches={switches} tid_words={tid_words} futex_waits={futex_waits} futex_wakes={futex_wakes} futex_deadlocks={deadlocks} live={live} waiting={waiting} limit={}",
        vantheor_uthread::MAX_THREADS
    );
    drop(serial);
    if status != 0 {
        return Err("linux compatibility smoke program failed");
    }
    if mapped == 0 {
        return Err("linux compatibility mmap path was not exercised");
    }
    if brk < HEAP_BASE + abi::PAGE_SIZE {
        return Err("linux compatibility brk path did not grow the heap");
    }
    if tid_cleared != 1 {
        return Err("linux compatibility clear_child_tid was not written");
    }
    if random == 0 {
        return Err("linux compatibility getrandom returned no bytes");
    }
    if signals != 3 {
        return Err("linux compatibility startup signal calls did not answer zero");
    }
    if unmapped == 0 {
        return Err("linux compatibility munmap did not clear the probing page");
    }
    if exec_path as usize != abi::EXEC_PATH.len() {
        return Err("linux compatibility readlink did not name the executable");
    }
    if proc_opens < 2 || proc_bytes == 0 {
        return Err("linux compatibility /proc files were not read");
    }
    if unix_bytes == 0 {
        return Err("linux compatibility Unix socket pair moved no bytes");
    }
    if epoll_events == 0 {
        return Err("linux compatibility epoll reported no readable socket");
    }
    if signals_delivered == 0 || signals_returned == 0 || handler == 0 {
        return Err("linux compatibility signal handler was not delivered");
    }
    if clones < 3 {
        return Err("linux compatibility clone did not create the program's threads");
    }
    if futex_waits == 0 || futex_wakes == 0 {
        return Err("linux compatibility futex wait did not block and wake a thread");
    }
    if tid_words < clones {
        return Err("linux compatibility thread tid words were not cleared on exit");
    }
    if live != 0 || waiting != 0 {
        return Err("linux compatibility threads leaked past the program's exit");
    }
    // Second phase: the dynamic linker loads a real shared object.
    run_dynamic()
}

/// Counts of the relocation families the loader applied, reported at boot.
#[derive(Clone, Copy, Default)]
struct RelocationCounts {
    relative: u64,
    glob_dat: u64,
    jump_slot: u64,
    absolute: u64,
    tpoff: u64,
}

impl RelocationCounts {
    fn total(self) -> u64 {
        self.relative + self.glob_dat + self.jump_slot + self.absolute + self.tpoff
    }

    fn merge(&mut self, other: Self) {
        self.relative += other.relative;
        self.glob_dat += other.glob_dat;
        self.jump_slot += other.jump_slot;
        self.absolute += other.absolute;
        self.tpoff += other.tpoff;
    }
}

/// One module placed in the user window, plus its slice of the static TLS block.
struct Placed<'a> {
    module: &'a abi::Dynamic<'static>,
    base: u64,
    /// Image extent in bytes, page aligned.
    size: u64,
    /// Signed distance from the thread pointer to the block's first byte.
    tls_offset: i64,
}

/// Load image buffer of module `slot` (0 = executable, 1 = shared object).
fn module_image(slot: usize) -> *mut u8 {
    if slot == 0 {
        ptr::addr_of_mut!(DYN_MAIN_IMAGE) as *mut u8
    } else {
        ptr::addr_of_mut!(DYN_LIB_IMAGE) as *mut u8
    }
}

fn align_up(value: u64, align: u64) -> u64 {
    (value + align - 1) & !(align - 1)
}

/// Copies the module's `PT_LOAD` segments into its loader buffer and answers the
/// page-aligned extent of the image.
fn copy_segments(module: &abi::Dynamic<'_>, buffer: *mut u8) -> Result<u64, &'static str> {
    let mut extent = 0u64;
    for segment in module.image.segments() {
        let start = segment.vaddr as usize;
        let mem_end = segment.vaddr + segment.memsz as u64;
        if start + segment.filesz > DYN_MODULE_BYTES || mem_end > DYN_MODULE_BYTES as u64 {
            return Err("dynamic module image does not fit the loader buffer");
        }
        // SAFETY: Both ranges were validated against the buffer and the file.
        unsafe {
            ptr::copy_nonoverlapping(
                module.image.bytes().as_ptr().add(segment.offset),
                buffer.add(start),
                segment.filesz,
            );
        }
        extent = extent.max(mem_end);
    }
    let pages = align_up(extent, abi::PAGE_SIZE);
    if pages == 0 {
        return Err("dynamic module maps no memory");
    }
    Ok(pages)
}

/// Assigns every module with a `PT_TLS` segment a slot in one thread block ending
/// at the thread pointer, and copies its initialised bytes into the block.
///
/// The layout follows the x86-64 variant II rules the `@gottpoff` accessors
/// expect: the thread pointer names the byte after the block, so a module's
/// offset is negative.
fn plan_tls(modules: &mut [Placed<'_>; 2]) -> Result<u64, &'static str> {
    let mut total = 0u64;
    let mut alignment = 1u64;
    for placed in modules.iter() {
        if let Some(tls) = placed.module.tls {
            if !tls.align.is_power_of_two() || tls.align > 64 {
                return Err("dynamic TLS alignment is not supported");
            }
            alignment = alignment.max(tls.align);
            total = align_up(total, tls.align) + tls.memsz;
        }
    }
    if total == 0 {
        return Ok(0);
    }
    let total = align_up(total, alignment);
    if total > abi::PAGE_SIZE / 2 {
        return Err("dynamic TLS block is larger than the loader reserves");
    }
    let block = ptr::addr_of_mut!(DYN_TLS_BLOCK) as *mut u8;
    let mut cursor = 0u64;
    for placed in modules.iter_mut() {
        let Some(tls) = placed.module.tls else {
            continue;
        };
        cursor = align_up(cursor, tls.align);
        placed.tls_offset = cursor as i64 - total as i64;
        if tls.filesz != 0 {
            let file = placed
                .module
                .file_offset(tls.vaddr)
                .ok_or("dynamic TLS template is outside the module image")?;
            let source = placed.module.image.bytes();
            let end = file + tls.filesz as usize;
            if end > source.len() {
                return Err("dynamic TLS template runs past the module file");
            }
            let start = (abi::PAGE_SIZE - total + cursor) as usize;
            // SAFETY: The block is one page and the range was bounds checked.
            unsafe {
                ptr::copy_nonoverlapping(
                    source.as_ptr().add(file),
                    block.add(start),
                    tls.filesz as usize,
                );
            }
        }
        cursor += tls.memsz;
    }
    Ok(total)
}

/// Address of a symbol exported by any loaded module.
fn module_address(modules: &[Placed<'_>; 2], name: &[u8]) -> Option<u64> {
    modules.iter().find_map(|placed| {
        placed
            .module
            .find_export(name)
            .map(|symbol| placed.base + symbol.value)
    })
}

/// Thread-pointer-relative address of a thread-local symbol exported by any
/// loaded module.
fn module_tls_address(modules: &[Placed<'_>; 2], name: &[u8]) -> Option<i64> {
    modules.iter().find_map(|placed| {
        placed.module.find_export(name).and_then(|symbol| {
            if symbol.kind == abi::STT_TLS {
                Some(placed.tls_offset + symbol.value as i64)
            } else {
                None
            }
        })
    })
}

/// Applies every relocation of one module against the module's own buffer.
///
/// Nothing is mapped yet, so a bad fixup can only corrupt the loader's copy: the
/// bounds check below turns an out-of-image `r_offset` into a boot failure
/// instead of a write into kernel data.
fn relocate(
    placed: &Placed<'_>,
    modules: &[Placed<'_>; 2],
    buffer: *mut u8,
) -> Result<RelocationCounts, &'static str> {
    let mut counts = RelocationCounts::default();
    for relocation in placed.module.relocations() {
        if relocation.kind == abi::R_X86_64_NONE {
            continue;
        }
        let offset = relocation.offset as usize;
        if offset + 8 > DYN_MODULE_BYTES {
            return Err("dynamic relocation lands outside the module image");
        }
        let value = match relocation.kind {
            abi::R_X86_64_RELATIVE => {
                counts.relative += 1;
                placed.base.wrapping_add(relocation.addend as u64)
            }
            abi::R_X86_64_GLOB_DAT | abi::R_X86_64_JUMP_SLOT | abi::R_X86_64_64 => {
                match relocation.kind {
                    abi::R_X86_64_GLOB_DAT => counts.glob_dat += 1,
                    abi::R_X86_64_JUMP_SLOT => counts.jump_slot += 1,
                    _ => counts.absolute += 1,
                }
                let symbol = placed
                    .module
                    .symbol(relocation.symbol as usize)
                    .ok_or("dynamic relocation names no symbol")?;
                let address = if symbol.shndx == abi::SHN_UNDEF {
                    module_address(modules, symbol.name)
                        .ok_or("dynamic relocation names an unresolved symbol")?
                } else {
                    placed.base + symbol.value
                };
                address.wrapping_add(relocation.addend as u64)
            }
            abi::R_X86_64_TPOFF64 => {
                counts.tpoff += 1;
                let symbol = placed
                    .module
                    .symbol(relocation.symbol as usize)
                    .ok_or("dynamic TLS relocation names no symbol")?;
                let address = if symbol.shndx == abi::SHN_UNDEF {
                    module_tls_address(modules, symbol.name)
                        .ok_or("dynamic TLS relocation names an unresolved symbol")?
                } else {
                    placed.tls_offset + symbol.value as i64
                };
                // The accessor adds FS itself, so the slot holds the signed
                // distance from the thread pointer.
                address.wrapping_add(relocation.addend) as u64
            }
            _ => return Err("dynamic relocation type is not supported"),
        };
        // SAFETY: The slot was bounds checked against the module buffer, which no
        // user page maps while relocations are applied.
        unsafe { ptr::write_unaligned(buffer.add(offset) as *mut u64, value.to_le()) };
    }
    Ok(counts)
}

/// Emits one user page per 4 KiB of a module image, with the permissions of the
/// segments that cover it (a page shared by segments keeps the union).
fn push_module_pages(
    pages: &mut [memory::UserPage<'_>; DYN_PAGES + 1],
    count: &mut usize,
    placed: &Placed<'_>,
    buffer: *mut u8,
) -> Result<(), &'static str> {
    let mut page = 0u64;
    while page < placed.size {
        let start = placed.base + page;
        let end = start + abi::PAGE_SIZE;
        let mut executable = false;
        let mut writable = false;
        let mut mapped = false;
        for segment in placed.module.image.segments() {
            let segment_start = placed.base + segment.vaddr;
            let segment_end = segment_start + segment.memsz as u64;
            if segment_start < end && segment_end > start {
                mapped = true;
                executable |= segment.executable;
                writable |= segment.writable;
            }
        }
        if mapped {
            if *count == DYN_PAGES {
                return Err("dynamic modules need too many user pages");
            }
            // SAFETY: The page lies inside the module image buffer.
            let bytes = unsafe {
                slice::from_raw_parts(buffer.add(page as usize), abi::PAGE_SIZE as usize)
            };
            pages[*count] = memory::UserPage {
                address: start,
                bytes,
                executable,
                writable,
            };
            *count += 1;
        }
        page += abi::PAGE_SIZE;
    }
    Ok(())
}

/// Loads and runs the dynamically linked pair embedded in the kernel.
///
/// This is the second half of the compatibility check: the static smoke program
/// above proves the syscall ABI, and this phase proves that a real `ET_DYN`
/// executable and a real shared object reach each other through a loader that
/// understands `DT_NEEDED`, `.dynsym`, `.rela.dyn`, `.rela.plt` and `PT_TLS`.
/// There is no user-space `ld.so`: the kernel applies the relocations before it
/// maps the pages, so a program cannot observe a half-relocated image.
pub fn run_dynamic() -> Result<(), &'static str> {
    EXIT_STATUS.store(u64::MAX, Ordering::SeqCst);
    SYSCALL_COUNT.store(0, Ordering::SeqCst);
    reset_threads();
    let main = abi::parse_dynamic(DYN_MAIN).map_err(|_| "dynamic executable rejected")?;
    let library = abi::parse_dynamic(DYN_LIB).map_err(|_| "dynamic shared object rejected")?;
    if main.entry == 0 {
        return Err("dynamic executable has no entry point");
    }
    if main.needed != library.soname {
        return Err("dynamic executable depends on a module the loader does not carry");
    }
    let main_size = copy_segments(&main, module_image(0))?;
    let lib_size = copy_segments(&library, module_image(1))?;
    if DYN_MAIN_BASE + main_size > DYN_LIB_BASE {
        return Err("dynamic executable overlaps its shared object");
    }
    let mut modules = [
        Placed {
            module: &main,
            base: DYN_MAIN_BASE,
            size: main_size,
            tls_offset: 0,
        },
        Placed {
            module: &library,
            base: DYN_LIB_BASE,
            size: lib_size,
            tls_offset: 0,
        },
    ];
    let tls_bytes = plan_tls(&mut modules)?;
    let mut counts = RelocationCounts::default();
    for (slot, placed) in modules.iter().enumerate() {
        counts.merge(relocate(placed, &modules, module_image(slot))?);
    }

    let mut pages = [memory::UserPage {
        address: 0,
        bytes: &[],
        executable: false,
        writable: false,
    }; DYN_PAGES + 1];
    let mut page_count = 0usize;
    for (slot, placed) in modules.iter().enumerate() {
        push_module_pages(&mut pages, &mut page_count, placed, module_image(slot))?;
    }
    if page_count == DYN_PAGES {
        return Err("dynamic modules need too many user pages");
    }
    // The thread block shares the page the thread pointer sits at the end of.
    // SAFETY: The block is one page of kernel memory that stays readable.
    let block = unsafe {
        slice::from_raw_parts(
            ptr::addr_of!(DYN_TLS_BLOCK) as *const u8,
            abi::PAGE_SIZE as usize,
        )
    };
    pages[page_count] = memory::UserPage {
        address: DYN_TLS_PAGE,
        bytes: block,
        executable: false,
        writable: true,
    };
    page_count += 1;
    if page_count == DYN_PAGES {
        return Err("dynamic modules need too many user pages");
    }
    // The thread control block makes `%fs:0` answer the thread pointer itself,
    // which is what the x86-64 variant II accessors read before adding the GOT
    // offset the loader wrote.
    // SAFETY: The block is one page and both slots stay inside it.
    unsafe {
        let tcb = ptr::addr_of_mut!(DYN_THREAD_BLOCK) as *mut u64;
        ptr::write_unaligned(tcb, DYN_THREAD_POINTER);
        ptr::write_unaligned(tcb.add(2), DYN_THREAD_POINTER);
    }
    // SAFETY: The block is one page of kernel memory that stays readable.
    let thread_block = unsafe {
        slice::from_raw_parts(
            ptr::addr_of!(DYN_THREAD_BLOCK) as *const u8,
            abi::PAGE_SIZE as usize,
        )
    };
    pages[page_count] = memory::UserPage {
        address: DYN_THREAD_POINTER,
        bytes: thread_block,
        executable: false,
        writable: true,
    };
    page_count += 1;

    let root = memory::create_user_image_space(
        &pages[..page_count],
        DYN_STACK_TOP,
        memory::USER_STACK_PAGES,
    )?;
    // SAFETY: The new root keeps every kernel mapping and adds the user pages.
    unsafe { memory::activate_root(root) };

    let entry = DYN_MAIN_BASE + main.entry;
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR linux: dyn loaded entry={entry:#x} modules={} pages={page_count} relocations={} relative={} glob_dat={} jump_slot={} absolute={} tpoff={} tls={tls_bytes} tls_offset={}",
        2,
        counts.total(),
        counts.relative,
        counts.glob_dat,
        counts.jump_slot,
        counts.absolute,
        counts.tpoff,
        modules[1].tls_offset
    );
    drop(serial);

    setup_syscall()?;
    // SAFETY: Ring 0 owns IA32_FS_BASE; the value names the end of the block the
    // loader filled above.
    unsafe { write_msr(IA32_FS_BASE, DYN_THREAD_POINTER) };
    let frame = EnterFrame {
        rip: entry,
        rsp: DYN_STACK_TOP,
        rflags: 0x2,
    };
    // SAFETY: Both images and the stack are mapped in the active user root.
    unsafe { vantheor_linux_enter(&frame) };
    // SAFETY: The program has exited, so no thread-local base may survive it.
    unsafe { write_msr(IA32_FS_BASE, 0) };
    // SAFETY: The kernel root was recorded before the switch.
    unsafe { memory::activate_root(memory::kernel_root()) };
    disable_syscall()?;

    let status = EXIT_STATUS.load(Ordering::SeqCst);
    let value = module_tls_address(&modules, b"vn_tls_value")
        .and_then(|address| {
            let index = abi::PAGE_SIZE as i64 + address;
            if index < 0 || index + 8 > abi::PAGE_SIZE as i64 {
                return None;
            }
            // SAFETY: The index stays inside the TLS block page.
            Some(unsafe { ptr::read_unaligned(block.as_ptr().add(index as usize) as *const u64) })
        })
        .ok_or("dynamic TLS symbol was not placed")?;
    let syscalls = SYSCALL_COUNT.load(Ordering::SeqCst);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR linux: dyn modules=2 relocations={} relative={} glob_dat={} jump_slot={} tpoff={} tls={tls_bytes} value={value:#x} syscalls={syscalls} exit={status}",
        counts.total(),
        counts.relative,
        counts.glob_dat,
        counts.jump_slot,
        counts.tpoff
    );
    drop(serial);

    if status != 0 {
        return Err("dynamically linked program failed its relocation checks");
    }
    if counts.relative == 0 || counts.glob_dat == 0 || counts.jump_slot == 0 || counts.tpoff == 0 {
        return Err("dynamic loader did not exercise every relocation family");
    }
    if tls_bytes != 0x18 {
        return Err("dynamic TLS block was not sized from PT_TLS");
    }
    if value != DYN_TLS_MAGIC {
        return Err("dynamic TLS initial bytes were not installed");
    }
    Ok(())
}

/// Loads and runs the external static libc binary embedded in the kernel.
///
/// The program is a real `x86_64-unknown-linux-musl` Rust `std` executable: an
/// `ET_DYN` static PIE whose only relocations are `R_X86_64_RELATIVE`. The
/// loader copies its segments at [`EXTERNAL_BASE`], applies the relocations,
/// maps the pages and enters musl's own `_start`, so the C runtime and its
/// allocator drive the compatibility syscalls from scratch.
pub fn run_external() -> Result<(), &'static str> {
    EXIT_STATUS.store(u64::MAX, Ordering::SeqCst);
    SYSCALL_COUNT.store(0, Ordering::SeqCst);
    MMAP_ADDRESS.store(0, Ordering::SeqCst);
    HEAP_BREAK.store(HEAP_BASE, Ordering::SeqCst);
    MMAP_CURSOR.store(memory::USER_BASE + 0xa_0000, Ordering::SeqCst);
    UNKNOWN_SYSCALL.store(0, Ordering::SeqCst);
    reset_threads();
    let module = abi::parse_dynamic(EXTERNAL).map_err(|_| "external musl ELF rejected")?;
    let base = EXTERNAL_BASE;
    // SAFETY: the session thread is the only user of the loader buffer.
    let buffer = ptr::addr_of_mut!(EXTERNAL_IMAGE) as *mut u8;
    unsafe { ptr::write_bytes(buffer, 0, EXTERNAL_MAX_BYTES) };
    let mut extent = 0u64;
    for segment in module.image.segments() {
        let start = segment.vaddr as usize;
        let mem_end = segment.vaddr + segment.memsz as u64;
        if start + segment.filesz > EXTERNAL_MAX_BYTES || mem_end > EXTERNAL_MAX_BYTES as u64 {
            return Err("external ELF does not fit the loader buffer");
        }
        // SAFETY: source and destination were bounds checked against the file
        // and the loader buffer.
        unsafe {
            ptr::copy_nonoverlapping(
                module.image.bytes().as_ptr().add(segment.offset),
                buffer.add(start),
                segment.filesz,
            );
        }
        extent = extent.max(mem_end);
    }
    let size = align_up(extent, abi::PAGE_SIZE);
    if size == 0 || size as usize > EXTERNAL_MAX_BYTES {
        return Err("external ELF maps no memory");
    }
    let mut relative = 0usize;
    for relocation in module.relocations() {
        if relocation.kind == abi::R_X86_64_NONE {
            continue;
        }
        let offset = relocation.offset as usize;
        if offset + 8 > EXTERNAL_MAX_BYTES {
            return Err("external relocation lands outside the image");
        }
        let value = match relocation.kind {
            abi::R_X86_64_RELATIVE => {
                relative += 1;
                base.wrapping_add(relocation.addend as u64)
            }
            abi::R_X86_64_64 | abi::R_X86_64_GLOB_DAT | abi::R_X86_64_JUMP_SLOT => {
                let symbol = module
                    .symbol(relocation.symbol as usize)
                    .ok_or("external relocation names no symbol")?;
                if symbol.shndx == abi::SHN_UNDEF {
                    return Err("external relocation names an unresolved symbol");
                }
                base.wrapping_add(symbol.value)
                    .wrapping_add(relocation.addend as u64)
            }
            _ => return Err("external relocation type is not supported"),
        };
        // SAFETY: the slot lies inside the loader buffer.
        unsafe { ptr::write_unaligned(buffer.add(offset) as *mut u64, value.to_le()) };
    }
    let mut pages = [memory::UserPage {
        address: 0,
        bytes: &[],
        executable: false,
        writable: false,
    }; EXTERNAL_PAGES + 1];
    let mut count = 0usize;
    let mut page = 0u64;
    while page < size {
        let start = base + page;
        let end = start + abi::PAGE_SIZE;
        let mut executable = false;
        let mut writable = false;
        let mut mapped = false;
        for segment in module.image.segments() {
            let segment_start = base + segment.vaddr;
            let segment_end = segment_start + segment.memsz as u64;
            if segment_start < end && segment_end > start {
                mapped = true;
                executable |= segment.executable;
                writable |= segment.writable;
            }
        }
        if mapped {
            if count == EXTERNAL_PAGES {
                return Err("external image needs too many user pages");
            }
            // SAFETY: the page lies inside the loader buffer.
            let bytes =
                unsafe { slice::from_raw_parts(buffer.add(page as usize), abi::PAGE_SIZE as usize) };
            pages[count] = memory::UserPage {
                address: start,
                bytes,
                executable,
                writable,
            };
            count += 1;
        }
        page += abi::PAGE_SIZE;
    }
    pages[count] = memory::UserPage {
        address: TRAMPOLINE_ADDRESS,
        bytes: &TRAMPOLINE_CODE,
        executable: true,
        writable: false,
    };
    count += 1;
    let root =
        memory::create_user_image_space(&pages[..count], EXTERNAL_STACK_TOP, EXTERNAL_STACK_PAGES)?;
    // SAFETY: the new root keeps every kernel mapping and adds the user pages.
    unsafe { memory::activate_root(root) };
    let stack = build_external_stack(&module.image, base, EXTERNAL_STACK_TOP)?;
    setup_syscall()?;
    let frame = EnterFrame {
        rip: base + module.image.entry,
        rsp: stack,
        rflags: 0x2,
    };
    // SAFETY: the image and stack are mapped in the active user root.
    unsafe { vantheor_linux_enter(&frame) };
    // SAFETY: the program has exited, so no thread-local base may survive it.
    unsafe { write_msr(IA32_FS_BASE, 0) };
    // SAFETY: the kernel root was recorded before the switch.
    unsafe { memory::activate_root(memory::kernel_root()) };
    disable_syscall()?;
    let status = EXIT_STATUS.load(Ordering::SeqCst);
    let syscalls = SYSCALL_COUNT.load(Ordering::SeqCst);
    let unknown = UNKNOWN_SYSCALL.load(Ordering::SeqCst);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR linux: external image=musl-static relocations={relative} pages={count} base={base:#x} stack={EXTERNAL_STACK_TOP:#x} syscalls={syscalls} unknown={unknown} exit={status}"
    );
    drop(serial);
    if status != 0 {
        return Err("external musl program failed");
    }
    Ok(())
}

/// Entry stack for the external static PIE: program headers live in the mapped
/// image at `base + phoff`, and the stack is placed at `top`.
fn build_external_stack(image: &abi::Image, base: u64, top: u64) -> Result<u64, &'static str> {
    let execfn = top - 16;
    // SAFETY: the stack pages are mapped writable in the active user root.
    unsafe {
        let text = execfn as *mut u8;
        for (index, byte) in abi::EXEC_PATH.iter().enumerate() {
            text.add(index).write(*byte);
        }
        text.add(abi::EXEC_PATH.len()).write(0);
    }
    let random = top - 32;
    // SAFETY: `random` names 16 writable stack bytes.
    unsafe {
        let bytes = slice::from_raw_parts_mut(random as *mut u8, 16);
        crate::entropy::fill(bytes);
    }
    let phdr = base + image.phoff as u64;
    let entries: [(u64, u64); 12] = [
        (abi::AT_PAGESZ, abi::PAGE_SIZE),
        (abi::AT_PHDR, phdr),
        (abi::AT_PHENT, u64::from(image.phentsize)),
        (abi::AT_PHNUM, u64::from(image.phnum)),
        (abi::AT_ENTRY, base + image.entry),
        (abi::AT_UID, 0),
        (abi::AT_EUID, 0),
        (abi::AT_GID, 0),
        (abi::AT_EGID, 0),
        (abi::AT_SECURE, 0),
        (abi::AT_RANDOM, random),
        (abi::AT_EXECFN, execfn),
    ];
    let mut words = [0u64; 4 + 2 * 13];
    words[0] = 1;
    words[1] = execfn;
    words[2] = 0;
    words[3] = 0;
    for (index, (key, value)) in entries.iter().enumerate() {
        words[4 + 2 * index] = *key;
        words[5 + 2 * index] = *value;
    }
    let last = 4 + 2 * entries.len();
    words[last] = abi::AT_NULL;
    words[last + 1] = 0;
    let length = last + 2;
    let stack = (random - (length as u64) * 8) & !0xf;
    // SAFETY: the words stay inside the writable stack pages above `stack`.
    unsafe {
        ptr::copy_nonoverlapping(words.as_ptr(), stack as *mut u64, length);
    }
    Ok(stack)
}

/// Builds the System V entry stack: `argc`, `argv`, a null `envp`, and the
/// auxiliary vector that names the program headers, entry point, page size,
/// secure-execution flag, random bytes and executable path.
///
/// The words sit at the top of the user stack, which the active root maps
/// writable, so the program can walk them from the `rsp` the kernel enters with.
fn build_stack(image: &abi::Image) -> Result<u64, &'static str> {
    let top = memory::USER_STACK_TOP;
    let execfn = top - 16;
    // SAFETY: The stack pages are mapped writable in the active user root.
    unsafe {
        let text = execfn as *mut u8;
        for (index, byte) in abi::EXEC_PATH.iter().enumerate() {
            text.add(index).write(*byte);
        }
        text.add(abi::EXEC_PATH.len()).write(0);
    }
    let random = top - 32;
    // A TSC-seeded xorshift keeps `AT_RANDOM` independent of `getrandom`, whose
    // counter is what proves the program's own entropy request was served.
    // `AT_RANDOM` comes from the same pool as `getrandom`; the byte counter that
    // proves the program's own request was served is kept separately.
    // SAFETY: `random` names 16 writable stack bytes.
    unsafe {
        let bytes = slice::from_raw_parts_mut(random as *mut u8, 16);
        crate::entropy::fill(bytes);
    }
    let phdr = image.phdr_address();
    let phdr = if phdr != 0 {
        phdr
    } else {
        // The image's first `PT_LOAD` starts on the page after the file headers,
        // so the loader never maps them. `AT_PHDR` still has to name readable
        // program headers, so the entry stack carries a copy of the table.
        let phdr_bytes = image.phentsize as usize * image.phnum as usize;
        if phdr_bytes == 0 || phdr_bytes > 512 {
            return Err("linux compatibility image has an unusable program header table");
        }
        let copy = top - 512;
        // SAFETY: `copy` is inside the writable stack pages; the source range is
        // the file's own header table.
        unsafe {
            ptr::copy_nonoverlapping(
                image.bytes().as_ptr().add(image.phoff),
                copy as *mut u8,
                phdr_bytes,
            );
        }
        copy
    };
    let entries: [(u64, u64); 12] = [
        (abi::AT_PAGESZ, abi::PAGE_SIZE),
        (abi::AT_PHDR, phdr),
        (abi::AT_PHENT, u64::from(image.phentsize)),
        (abi::AT_PHNUM, u64::from(image.phnum)),
        (abi::AT_ENTRY, image.entry),
        (abi::AT_UID, 0),
        (abi::AT_EUID, 0),
        (abi::AT_GID, 0),
        (abi::AT_EGID, 0),
        (abi::AT_SECURE, 0),
        (abi::AT_RANDOM, random),
        (abi::AT_EXECFN, execfn),
    ];
    let mut words = [0u64; 4 + 2 * 13];
    words[0] = 1;
    words[1] = execfn;
    words[2] = 0;
    words[3] = 0;
    for (index, (key, value)) in entries.iter().enumerate() {
        words[4 + 2 * index] = *key;
        words[5 + 2 * index] = *value;
    }
    let last = 4 + 2 * entries.len();
    words[last] = abi::AT_NULL;
    words[last + 1] = 0;
    let length = last + 2;
    let stack = (random - (length as u64) * 8) & !0xf;
    // SAFETY: The words stay inside the writable stack pages above `stack`.
    unsafe {
        ptr::copy_nonoverlapping(words.as_ptr(), stack as *mut u64, length);
    }
    AUXV_ENTRIES.store(entries.len() as u64, Ordering::SeqCst);
    AUXV_PHDR.store(phdr, Ordering::SeqCst);
    Ok(stack)
}

fn setup_syscall() -> Result<(), &'static str> {
    const EFER: u32 = 0xc000_0080;
    const STAR: u32 = 0xc000_0081;
    const LSTAR: u32 = 0xc000_0082;
    const SFMASK: u32 = 0xc000_0084;
    const SCE: u64 = 1;

    let efer = read_msr(EFER);
    // SAFETY: Ring 0 owns the MSRs; SCE only enables the SYSCALL/SYSRET pair.
    unsafe { write_msr(EFER, efer | SCE) };
    // STAR[47:32] = kernel CS (0x08), STAR[63:48] = 0x10 so SYSRET yields the
    // ring-3 selectors 0x23 (code) and 0x1b (stack).
    // SAFETY: Same as above.
    unsafe { write_msr(STAR, (0x10u64 << 48) | (0x08u64 << 32)) };
    let entry = &raw const vantheor_linux_syscall_entry as u64;
    // SAFETY: Same as above; LSTAR names the stub emitted by global_asm.
    unsafe { write_msr(LSTAR, entry) };
    // SAFETY: Clear IF and DF on entry so the handler runs with interrupts off.
    unsafe { write_msr(SFMASK, 0x600) };
    if read_msr(LSTAR) != entry || read_msr(STAR) != (0x10u64 << 48) | (0x08u64 << 32) {
        return Err("SYSCALL MSRs did not retain their values");
    }
    Ok(())
}

fn disable_syscall() -> Result<(), &'static str> {
    const EFER: u32 = 0xc000_0080;
    let efer = read_msr(EFER);
    // SAFETY: Leaving SCE enabled would let stray ring-3 code use LSTAR; clear it.
    unsafe { write_msr(EFER, efer & !1) };
    Ok(())
}

fn read_msr(index: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: The caller runs in ring 0.
    unsafe {
        asm!("rdmsr", in("ecx") index, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    (u64::from(high) << 32) | u64::from(low)
}

unsafe fn write_msr(index: u32, value: u64) {
    // SAFETY: The caller runs in ring 0 and picked a valid MSR index.
    unsafe {
        asm!("wrmsr", in("ecx") index, in("eax") value as u32,
            in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
    }
}

/// Returns `Some(())` when `[address, address + length)` stays inside the compat window.
fn user_range(address: u64, length: u64, limit: u64) -> Option<()> {
    if address < memory::USER_BASE || length > limit {
        return None;
    }
    let end = address.checked_add(length)?;
    (end <= memory::USER_BASE + memory::USER_WINDOW_BYTES).then_some(())
}

/// Syscall dispatcher called by the assembly stub.
///
/// Returns `1` to resume the program with `frame.nr` as the result, or `0` when
/// the program exited and control must return to [`run`].
#[unsafe(no_mangle)]
pub extern "C" fn vantheor_linux_dispatch(frame: *mut SyscallFrame) -> u64 {
    // SAFETY: The stub passes a live frame on the compatibility kernel stack.
    let frame = unsafe { &mut *frame };
    SYSCALL_COUNT.fetch_add(1, Ordering::SeqCst);
    if frame.nr == abi::SYS_RT_SIGRETURN {
        // The trampoline issued `rt_sigreturn`: put the interrupted context back
        // so the program continues exactly where the signal found it.
        frame.rip = SAVED_RIP.load(Ordering::SeqCst);
        frame.rflags = SAVED_RFLAGS.load(Ordering::SeqCst);
        frame.rsp = SAVED_RSP.load(Ordering::SeqCst);
        frame.nr = SAVED_RAX.load(Ordering::SeqCst);
        SIGNAL_RETURNS.fetch_add(1, Ordering::SeqCst);
        return 1;
    }
    // Calls that may switch threads write the frame themselves, because the
    // thread resumed afterwards is not the one that made the call.
    match frame.nr {
        abi::SYS_CLONE => return sys_clone(frame),
        abi::SYS_FUTEX => return sys_futex(frame, frame.a0, frame.a1, frame.a2),
        abi::SYS_SCHED_YIELD => return sys_yield(frame),
        abi::SYS_GETTID => {
            frame.nr = current_tid();
            return 1;
        }
        abi::SYS_EXIT => return sys_thread_exit(frame, frame.a0),
        abi::SYS_EXIT_GROUP => return sys_exit_group(frame.a0),
        _ => {}
    }
    let result = match frame.nr {
        abi::SYS_READ => sys_read(frame.a0, frame.a1, frame.a2),
        abi::SYS_WRITE => sys_write(frame.a0, frame.a1, frame.a2),
        abi::SYS_WRITEV => sys_writev(frame.a0, frame.a1),
        abi::SYS_OPEN => sys_open(frame.a0, frame.a1),
        abi::SYS_CLOSE => sys_close(frame.a0),
        abi::SYS_LSEEK => sys_lseek(frame.a0, frame.a1, frame.a2),
        abi::SYS_GETPID => 1,
        abi::SYS_UNAME => sys_uname(frame.a0),
        abi::SYS_CLOCK_GETTIME => sys_clock(frame.a0, frame.a1),
        abi::SYS_MMAP => sys_mmap(frame.a0, frame.a1),
        abi::SYS_MUNMAP => sys_munmap(frame.a0, frame.a1),
        abi::SYS_RT_SIGACTION => sys_rt_sigaction(frame.a0, frame.a1, frame.a2, frame.a3),
        abi::SYS_RT_SIGPROCMASK => sys_rt_sigprocmask(frame.a0, frame.a1, frame.a2, frame.a3),
        abi::SYS_READLINK => sys_readlink(frame.a0, frame.a1, frame.a2),
        abi::SYS_BRK => sys_brk(frame.a0),
        abi::SYS_ARCH_PRCTL => sys_arch_prctl(frame.a0, frame.a1),
        abi::SYS_SET_TID_ADDRESS => sys_set_tid_address(frame.a0),
        abi::SYS_GETRANDOM => sys_getrandom(frame.a0, frame.a1),
        abi::SYS_SOCKETPAIR => sys_socketpair(frame.a0, frame.a1, frame.a3),
        abi::SYS_SOCKET => sys_socket(frame.a0, frame.a1, frame.a2),
        abi::SYS_BIND => sys_bind(frame.a0, frame.a1, frame.a2),
        abi::SYS_LISTEN => sys_listen(frame.a0, frame.a1),
        abi::SYS_CONNECT => sys_connect(frame.a0, frame.a1, frame.a2),
        abi::SYS_ACCEPT => sys_accept(frame.a0, frame.a1, frame.a2),
        abi::SYS_EPOLL_CREATE1 => sys_epoll_create1(frame.a0),
        abi::SYS_EPOLL_CTL => sys_epoll_ctl(frame.a0, frame.a1, frame.a2, frame.a3),
        abi::SYS_EPOLL_WAIT => sys_epoll_wait(frame.a0, frame.a1, frame.a2, frame.a3),
        abi::SYS_KILL => sys_kill(frame.a0, frame.a1),
        SYS_POLL => sys_poll(frame.a0, frame.a1, frame.a2),
        SYS_MPROTECT => sys_mprotect(frame.a0, frame.a1),
        SYS_MADVISE => 0,
        SYS_GETUID | SYS_GETEUID | SYS_GETGID | SYS_GETEGID => 0,
        SYS_SET_ROBUST_LIST | SYS_PRCTL => 0,
        SYS_SIGALTSTACK => sys_sigaltstack(frame.a0, frame.a1),
        SYS_SCHED_GETAFFINITY => sys_sched_getaffinity(frame.a0, frame.a1, frame.a2),
        _ => {
            UNKNOWN_SYSCALL.store(frame.nr, Ordering::SeqCst);
            abi::ENOSYS as u64
        }
    };
    frame.nr = result;
    deliver_pending_signal(frame);
    1
}

/// Delivers one pending signal before the syscall returns to ring 3.
///
/// The handler is entered with `rdi` = signal number and a return address that
/// names the trampoline page, so returning from the handler executes
/// `rt_sigreturn` and the saved context is restored.
fn deliver_pending_signal(frame: &mut SyscallFrame) {
    let pending = SIGNAL_PENDING.swap(0, Ordering::SeqCst);
    let handler = SIGNAL_HANDLER.load(Ordering::SeqCst);
    if pending == 0 || handler == 0 {
        return;
    }
    let signal = pending.trailing_zeros() as u64;
    SAVED_RSP.store(frame.rsp, Ordering::SeqCst);
    SAVED_RIP.store(frame.rip, Ordering::SeqCst);
    SAVED_RFLAGS.store(frame.rflags, Ordering::SeqCst);
    SAVED_RAX.store(frame.nr, Ordering::SeqCst);
    // Push the trampoline as the handler's return address, keeping the ABI's
    // 16-byte alignment rule for a function entry (rsp % 16 == 8).
    let rsp = frame.rsp.wrapping_sub(8);
    if user_range(rsp, 8, 8).is_none() {
        return;
    }
    // SAFETY: The slot was validated to be inside the writable stack window.
    unsafe { ptr::write_volatile(rsp as *mut u64, TRAMPOLINE_ADDRESS) };
    frame.rsp = rsp;
    frame.rip = handler;
    frame.a0 = signal;
    SIGNAL_DELIVERED.fetch_add(1, Ordering::SeqCst);
}

fn sys_write(fd: u64, address: u64, length: u64) -> u64 {
    if fd > 2 {
        // A descriptor above the standard streams can be a Unix socket, whose
        // bytes go into the peer's queue instead of the serial port.
        let index = fd as usize;
        if index >= MAX_FDS {
            return abi::EBADF as u64;
        }
        let (kind, pair, side) = {
            let table = FDS.lock();
            (table.kinds[index], table.pair[index], table.side[index])
        };
        if kind != FD_UNIX {
            return abi::EBADF as u64;
        }
        if user_range(address, length, MAX_WRITE_BYTES).is_none() || length == 0 {
            return abi::EFAULT as u64;
        }
        // SAFETY: The range was bounded to the mapped compat window.
        let bytes = unsafe { slice::from_raw_parts(address as *const u8, length as usize) };
        return unix_write(pair, side, bytes);
    }
    if user_range(address, length, MAX_WRITE_BYTES).is_none() || length == 0 {
        return abi::EFAULT as u64;
    }
    // SAFETY: The range was bounded to the mapped compat window.
    let bytes = unsafe { core::slice::from_raw_parts(address as *const u8, length as usize) };
    let mut serial = unsafe { SerialPort::com1() };
    match core::str::from_utf8(bytes) {
        Ok(text) => {
            let _ = serial.write_str(text);
        }
        Err(_) => {
            let _ = writeln!(serial, "VANTHEOR linux: wrote {length} non-UTF-8 bytes");
        }
    }
    length
}

/// Scatter-gather write: every iovec is validated before its bytes reach the
/// serial path, and the return value is the concatenated byte count.
fn sys_writev(address: u64, count: u64) -> u64 {
    if count == 0 || count > abi::MAX_IOVECS {
        return abi::EINVAL as u64;
    }
    if user_range(address, count * abi::IOVEC_BYTES, MAX_WRITE_BYTES).is_none() {
        return abi::EFAULT as u64;
    }
    let mut total = 0u64;
    for index in 0..count {
        // SAFETY: The whole descriptor table was validated to stay inside the
        // compat window, so both words of every entry are readable.
        let (base, length) = unsafe {
            let entry = (address + index * abi::IOVEC_BYTES) as *const u64;
            (ptr::read_volatile(entry), ptr::read_volatile(entry.add(1)))
        };
        // The per-call cap applies to the concatenation, not to each buffer.
        if user_range(base, length, MAX_WRITE_BYTES - total).is_none() {
            return abi::EFAULT as u64;
        }
        if length == 0 {
            continue;
        }
        // SAFETY: The range was bounded to the mapped compat window.
        let bytes = unsafe { slice::from_raw_parts(base as *const u8, length as usize) };
        let mut serial = unsafe { SerialPort::com1() };
        match core::str::from_utf8(bytes) {
            Ok(text) => {
                let _ = serial.write_str(text);
            }
            Err(_) => {
                let _ = writeln!(serial, "VANTHEOR linux: wrote {length} non-UTF-8 bytes");
            }
        }
        total += length;
    }
    total
}

fn sys_uname(address: u64) -> u64 {
    if user_range(address, abi::UTS_BYTES as u64, abi::UTS_BYTES as u64).is_none() {
        return abi::EFAULT as u64;
    }
    // SAFETY: The whole `struct utsname` was validated above.
    unsafe {
        let base = address as *mut u8;
        ptr::write_bytes(base, 0, abi::UTS_BYTES);
        for (index, text) in [
            b"Vantheor".as_slice(),
            b"vantheor".as_slice(),
            b"0.8.0".as_slice(),
            b"#1 VANTHEOR compatibility".as_slice(),
            b"x86_64".as_slice(),
            b"vantheor.local".as_slice(),
        ]
        .into_iter()
        .enumerate()
        {
            let length = text.len().min(abi::UTS_FIELD_BYTES - 1);
            ptr::copy_nonoverlapping(
                text.as_ptr(),
                base.add(index * abi::UTS_FIELD_BYTES),
                length,
            );
        }
    }
    0
}

fn sys_clock(clock: u64, address: u64) -> u64 {
    if clock != abi::CLOCK_MONOTONIC || user_range(address, 16, 16).is_none() {
        return abi::EFAULT as u64;
    }
    let ticks = crate::sched::timer_ticks();
    let seconds = ticks / TIMER_HZ;
    let nanoseconds = (ticks % TIMER_HZ) * (1_000_000_000 / TIMER_HZ);
    // SAFETY: The 16-byte `struct timespec` was validated above.
    unsafe {
        let words = address as *mut u64;
        ptr::write_volatile(words, seconds);
        ptr::write_volatile(words.add(1), nanoseconds);
    }
    0
}

fn sys_mmap(address: u64, length: u64) -> u64 {
    if length == 0 || length > 0x4_0000 {
        return abi::ENOMEM as u64;
    }
    let pages = length.div_ceil(abi::PAGE_SIZE);
    let target = if address == 0 {
        let cursor = MMAP_CURSOR.load(Ordering::SeqCst);
        let end = cursor.saturating_add(pages * abi::PAGE_SIZE);
        if cursor < memory::USER_BASE || end > memory::USER_BASE + memory::USER_WINDOW_BYTES {
            return abi::ENOMEM as u64;
        }
        MMAP_CURSOR.store(end, Ordering::SeqCst);
        cursor
    } else {
        address
    };
    if target & (abi::PAGE_SIZE - 1) != 0 {
        return abi::ENOMEM as u64;
    }
    let end = target.saturating_add(pages * abi::PAGE_SIZE);
    if target < memory::USER_BASE || end > memory::USER_BASE + memory::USER_WINDOW_BYTES {
        return abi::ENOMEM as u64;
    }
    let root = memory::current_root();
    let mut mapped = 0u64;
    while mapped < pages {
        if memory::map_user_anonymous(root, target + mapped * abi::PAGE_SIZE).is_err() {
            return abi::ENOMEM as u64;
        }
        mapped += 1;
    }
    MMAP_ADDRESS.store(target, Ordering::SeqCst);
    target
}

/// Syscall numbers the external musl binary uses that the smoke wrappers did
/// not need. They translate to no-ops because the compat layer maps pages
/// eagerly with final permissions.
const SYS_POLL: u64 = 7;
const SYS_MPROTECT: u64 = 10;
const SYS_MADVISE: u64 = 28;
const SYS_GETUID: u64 = 102;
const SYS_GETGID: u64 = 104;
const SYS_GETEUID: u64 = 107;
const SYS_GETEGID: u64 = 108;
const SYS_PRCTL: u64 = 157;
const SYS_SCHED_GETAFFINITY: u64 = 204;
const SYS_SIGALTSTACK: u64 = 131;
const SYS_SET_ROBUST_LIST: u64 = 273;

/// `poll`: reports no ready descriptors, which is what a zero-timeout readiness
/// probe expects when nothing is pending.
fn sys_poll(fds: u64, nfds: u64, timeout: u64) -> u64 {
    if nfds > 64 {
        return abi::EINVAL as u64;
    }
    if nfds > 0 && user_range(fds, nfds * 8, 512).is_none() {
        return abi::EFAULT as u64;
    }
    let mut index = 0u64;
    while index < nfds {
        let revents = fds + index * 8 + 6;
        // SAFETY: every pollfd was validated inside the user window.
        unsafe { ptr::write_volatile(revents as *mut u16, 0) };
        index += 1;
    }
    let _ = timeout;
    0
}

fn sys_mprotect(address: u64, length: u64) -> u64 {
    if user_range(address, length.max(1), 0x4_0000).is_none() {
        return abi::EFAULT as u64;
    }
    0
}

/// `sigaltstack`: reports no alternate signal stack and accepts a request as a
/// no-op, which is enough for runtime startup probes.
fn sys_sigaltstack(_new: u64, old: u64) -> u64 {
    if old != 0 {
        if user_range(old, 24, 64).is_none() {
            return abi::EFAULT as u64;
        }
        // SAFETY: the 24-byte stack_t was validated inside the user window.
        unsafe { ptr::write_bytes(old as *mut u8, 0, 24) };
    }
    0
}

fn sys_sched_getaffinity(pid: u64, size: u64, mask: u64) -> u64 {
    if pid != 0 {
        return abi::EINVAL as u64;
    }
    if size < 8 || user_range(mask, 8, 64).is_none() {
        return abi::EINVAL as u64;
    }
    // SAFETY: the 8-byte mask was validated inside the user window.
    unsafe { ptr::write_volatile(mask as *mut u64, 1u64) };
    8
}

/// `futex`: parks the caller on a word (`FUTEX_WAIT`) or moves parked threads
/// back to runnable (`FUTEX_WAKE`).
///
/// A wait first re-reads the word: a value that differs from the expected one
/// means the wake already happened, which is Linux's `EAGAIN` and the reason a
/// caller loops. Only a matching value parks, and the switch to the next thread
/// happens right here — the frame the stub returns through then belongs to that
/// thread, so this call does not return to its caller at all.
fn sys_futex(frame: &mut SyscallFrame, address: u64, operation: u64, argument: u64) -> u64 {
    if user_range(address, 4, 4).is_none() {
        return result(frame, abi::EFAULT as u64);
    }
    match operation & !abi::FUTEX_PRIVATE_FLAG {
        abi::FUTEX_WAIT => {
            // SAFETY: The word was validated inside the compat window.
            let observed = unsafe { ptr::read_volatile(address as *const u32) };
            if u64::from(observed) != argument {
                return result(frame, abi::EAGAIN as u64);
            }
            let current = CURRENT_THREAD.load(Ordering::SeqCst);
            let runnable = THREADS.lock().runnable_besides(current);
            if runnable == 0 {
                // Real Linux would park this thread until another one woke it,
                // and with nothing runnable that never happens. Refusing is the
                // only honest answer: the boundary is reported on the console.
                FUTEX_DEADLOCKS.fetch_add(1, Ordering::SeqCst);
                let mut serial = unsafe { SerialPort::com1() };
                let _ = writeln!(
                    serial,
                    "VANTHEOR linux: futex wait refused address={address:#x} runnable=0"
                );
                drop(serial);
                return result(frame, abi::EDEADLK as u64);
            }
            let next = {
                let mut threads = THREADS.lock();
                let _ = threads.wait(current, address);
                threads.next_runnable(current)
            };
            let Some(next) = next else {
                return result(frame, abi::EDEADLK as u64);
            };
            // The parked thread resumes as a successful wait.
            frame.nr = 0;
            if !switch_thread(frame, next) {
                return result(frame, abi::EINVAL as u64);
            }
            1
        }
        abi::FUTEX_WAKE => {
            let count = argument.min(vantheor_uthread::MAX_THREADS as u64) as usize;
            let woken = THREADS.lock().wake(address, count);
            result(frame, woken as u64)
        }
        _ => result(frame, abi::ENOSYS as u64),
    }
}

/// `clone`: adds a thread that shares the caller's address space.
///
/// The child resumes where the parent's syscall returns, with `rax = 0` and the
/// stack the caller supplied; every other register is a copy of the parent's,
/// which is what the syscall ABI promises and what a thread library relies on
/// to hand its entry point and argument to the new thread.
fn sys_clone(frame: &mut SyscallFrame) -> u64 {
    let flags = frame.a0;
    let stack = frame.a1;
    let parent_tid = frame.a2;
    let child_tid = frame.a3;
    let tls = frame.a4;
    if flags & abi::CLONE_VM == 0 || flags & abi::CLONE_THREAD == 0 {
        // Without `CLONE_VM` this is a fork: a second address space the compat
        // layer does not build. Saying so is better than a half copy.
        return result(frame, abi::EINVAL as u64);
    }
    if stack == 0
        || stack & 0xf != 0
        || stack < memory::USER_BASE + 64
        || stack > memory::USER_BASE + memory::USER_WINDOW_BYTES
    {
        return result(frame, abi::EINVAL as u64);
    }
    let mut context = frame.context();
    context.result = 0;
    context.rsp = stack;
    let current = CURRENT_THREAD.load(Ordering::SeqCst);
    let spawned = {
        let mut threads = THREADS.lock();
        let base = if flags & abi::CLONE_SETTLS != 0 {
            tls
        } else {
            threads.fs_base(current).unwrap_or(0)
        };
        threads.spawn(context, base)
    };
    let (index, tid) = match spawned {
        Ok(pair) => pair,
        // A full table is `EAGAIN`, the same answer Linux gives a thread limit.
        Err(_) => return result(frame, abi::EAGAIN as u64),
    };
    if parent_tid != 0 && flags & abi::CLONE_PARENT_SETTID != 0 {
        write_user_word(parent_tid, tid);
    }
    if child_tid != 0 {
        if flags & abi::CLONE_CHILD_SETTID != 0 {
            write_user_word(child_tid, tid);
        }
        if flags & abi::CLONE_CHILD_CLEARTID != 0 {
            let _ = THREADS.lock().subscribe_tid(index, child_tid);
        }
    }
    result(frame, tid)
}

/// `sched_yield`: gives the processor to the next runnable thread.
fn sys_yield(frame: &mut SyscallFrame) -> u64 {
    let current = CURRENT_THREAD.load(Ordering::SeqCst);
    let next = THREADS.lock().next_runnable(current);
    // The caller resumes from this call with zero whether or not it switched.
    frame.nr = 0;
    if let Some(next) = next {
        let _ = switch_thread(frame, next);
    }
    1
}

/// `exit`: retires the calling thread, and ends the program with the last one.
fn sys_thread_exit(frame: &mut SyscallFrame, status: u64) -> u64 {
    let current = CURRENT_THREAD.load(Ordering::SeqCst);
    let (cleared, next) = {
        let mut threads = THREADS.lock();
        let cleared = threads
            .take_clear_tid(current)
            .filter(|address| write_user_word(*address, 0));
        (cleared, threads.exit(current))
    };
    if cleared.is_some() {
        TID_WORDS.fetch_add(1, Ordering::SeqCst);
        if current == 0 {
            CLEAR_CHILD_TID_DONE.store(1, Ordering::SeqCst);
        }
    }
    // The program's status is the one the first thread to leave reported, so a
    // worker that finishes before the main thread cannot rewrite the result.
    let _ = EXIT_STATUS.compare_exchange(
        u64::MAX,
        status,
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
    match next {
        Some(next) => {
            frame.nr = 0;
            if switch_thread(frame, next) { 1 } else { 0 }
        }
        None => 0,
    }
}

/// `exit_group`: retires every thread and ends the program.
fn sys_exit_group(status: u64) -> u64 {
    let mut cleared = 0u64;
    {
        let mut threads = THREADS.lock();
        for index in 0..vantheor_uthread::MAX_THREADS {
            if let Some(address) = threads.take_clear_tid(index) {
                if write_user_word(address, 0) {
                    cleared += 1;
                }
            }
        }
        threads.exit_all();
    }
    TID_WORDS.fetch_add(cleared, Ordering::SeqCst);
    EXIT_STATUS.store(status, Ordering::SeqCst);
    0
}

/// Stores `value` in the compat layer's copy of `frame.nr` and keeps running.
fn result(frame: &mut SyscallFrame, value: u64) -> u64 {
    frame.nr = value;
    1
}

/// Id of the thread whose frame the processor is executing.
fn current_tid() -> u64 {
    let current = CURRENT_THREAD.load(Ordering::SeqCst);
    THREADS.lock().tid(current).unwrap_or(1)
}

/// Writes one word into the user window; answers whether the address was valid.
fn write_user_word(address: u64, value: u64) -> bool {
    if user_range(address, 8, 8).is_none() {
        return false;
    }
    // SAFETY: The 8-byte word was validated inside the compat window.
    unsafe { ptr::write_volatile(address as *mut u64, value) };
    true
}

/// Saves the live frame into the current thread and loads `target` into it.
///
/// After this returns the stub resumes `target`, not the caller: the parked
/// thread's Rust frames on the kernel stack become scratch space, and its own
/// frame comes back from the table when something switches to it again. FS_BASE
/// is a processor MSR, so the thread pointer moves with the switch.
fn switch_thread(frame: &mut SyscallFrame, target: usize) -> bool {
    let previous = CURRENT_THREAD.load(Ordering::SeqCst);
    let loaded = {
        let mut threads = THREADS.lock();
        let _ = threads.store_context(previous, frame.context());
        threads
            .context(target)
            .map(|context| (context, threads.fs_base(target).unwrap_or(0)))
    };
    let Some((context, fs_base)) = loaded else {
        return false;
    };
    frame.set_context(context);
    // SAFETY: Ring 0 owns IA32_FS_BASE, and the restored value is stored in the
    // table of whichever thread is switched back in.
    unsafe { write_msr(IA32_FS_BASE, fs_base) };
    CURRENT_THREAD.store(target, Ordering::SeqCst);
    THREAD_SWITCHES.fetch_add(1, Ordering::SeqCst);
    true
}

/// Starts a fresh thread table for a program about to run.
fn reset_threads() {
    let main = THREADS.lock().reset(Context::default());
    CURRENT_THREAD.store(main, Ordering::SeqCst);
    THREAD_SWITCHES.store(0, Ordering::SeqCst);
    TID_WORDS.store(0, Ordering::SeqCst);
    FUTEX_DEADLOCKS.store(0, Ordering::SeqCst);
}

/// `munmap`: drops anonymous pages and reports success only when the page
/// tables really lost the range, so a later `mmap` of the same address works.
fn sys_munmap(address: u64, length: u64) -> u64 {
    if address == 0 || address & (abi::PAGE_SIZE - 1) != 0 || length == 0 {
        return abi::EINVAL as u64;
    }
    let pages = (length + abi::PAGE_SIZE - 1) / abi::PAGE_SIZE;
    match memory::unmap_user_range(address, pages) {
        Ok(removed) => {
            UNMAPPED_PAGES.fetch_add(removed, Ordering::SeqCst);
            0
        }
        Err(_) => abi::EINVAL as u64,
    }
}

/// `rt_sigaction`: records the handler for `SIGUSR1` and answers the zero Linux
/// would answer for the default disposition. The mask size is still validated.
fn sys_rt_sigaction(signal: u64, action: u64, _old: u64, size: u64) -> u64 {
    if signal == 0 || signal >= 65 || size != abi::SIGSET_BYTES {
        return abi::EINVAL as u64;
    }
    if action != 0 {
        if user_range(action, 32, 32).is_none() {
            return abi::EFAULT as u64;
        }
        // SAFETY: `struct sigaction` is 32 bytes here; the handler is its first
        // word. Only SIGUSR1 is delivered, so other dispositions are recorded
        // as unsupported instead of silently pretending to install them.
        let handler = unsafe { ptr::read_volatile(action as *const u64) };
        if signal == abi::SIGUSR1 {
            SIGNAL_HANDLER.store(handler, Ordering::SeqCst);
        }
    }
    SIGNAL_OK.fetch_or(1, Ordering::SeqCst);
    0
}

/// `rt_sigprocmask`: same contract as [`sys_rt_sigaction`]; nothing is blocked
/// because no signal can be delivered.
fn sys_rt_sigprocmask(_how: u64, _set: u64, _old: u64, size: u64) -> u64 {
    if size != abi::SIGSET_BYTES {
        return abi::EINVAL as u64;
    }
    SIGNAL_OK.fetch_or(2, Ordering::SeqCst);
    0
}

/// `readlink`: `/proc/self/exe` answers the image the loader entered, which is
/// how a program locates its own path; every other link name is `ENOENT`.
fn sys_readlink(path: u64, buffer: u64, size: u64) -> u64 {
    if size == 0 || size > MAX_WRITE_BYTES || user_range(buffer, size, MAX_WRITE_BYTES).is_none() {
        return abi::EFAULT as u64;
    }
    if user_range(path, abi::EXEC_PATH.len() as u64, MAX_WRITE_BYTES).is_none() {
        return abi::EFAULT as u64;
    }
    let mut name = [0u8; 64];
    let mut length = 0usize;
    // SAFETY: The start of the path was validated; each byte is read once and a
    // missing terminator inside 64 bytes is reported as `ENOENT`.
    unsafe {
        while length < 63 {
            let byte = ptr::read_volatile((path + length as u64) as *const u8);
            if byte == 0 {
                break;
            }
            name[length] = byte;
            length += 1;
        }
    }
    if &name[..length] != b"/proc/self/exe" {
        return abi::ENOENT as u64;
    }
    let count = abi::EXEC_PATH.len().min(size as usize);
    // SAFETY: The destination range was validated for `size` bytes.
    unsafe { ptr::copy_nonoverlapping(abi::EXEC_PATH.as_ptr(), buffer as *mut u8, count) };
    EXEC_PATH_BYTES.store(count as u64, Ordering::SeqCst);
    count as u64
}

/// Moves the program break, backing each newly covered page with real memory.
///
/// Shrinking only lowers the recorded break: the pages stay mapped, which is
/// what Linux guarantees for a `brk` that a later growth can reuse.
fn sys_brk(request: u64) -> u64 {
    let current = HEAP_BREAK.load(Ordering::SeqCst);
    if request == 0 {
        return current;
    }
    if request < HEAP_BASE || request > HEAP_BASE + MAX_HEAP_BYTES {
        return current;
    }
    if request <= current {
        HEAP_BREAK.store(request, Ordering::SeqCst);
        return request;
    }
    let root = memory::current_root();
    let first = (current + abi::PAGE_SIZE - 1) & !(abi::PAGE_SIZE - 1);
    let end = (request + abi::PAGE_SIZE - 1) & !(abi::PAGE_SIZE - 1);
    let mut address = first;
    while address < end {
        if memory::map_user_anonymous(root, address).is_err() {
            return HEAP_BREAK.load(Ordering::SeqCst);
        }
        address += abi::PAGE_SIZE;
    }
    HEAP_BREAK.store(request, Ordering::SeqCst);
    request
}

/// Serves the thread-local-storage control calls. `ARCH_GET_FS` reads the MSR
/// back instead of a cached copy, so the answer proves the hardware state.
fn sys_arch_prctl(code: u64, address: u64) -> u64 {
    match code {
        abi::ARCH_SET_FS => {
            if user_range(address, 8, 8).is_none() {
                return abi::EFAULT as u64;
            }
            // SAFETY: arch_prctl is the documented ring-3 way to move FS_BASE.
            unsafe { write_msr(IA32_FS_BASE, address) };
            0
        }
        abi::ARCH_GET_FS => {
            if user_range(address, 8, 8).is_none() {
                return abi::EFAULT as u64;
            }
            let base = read_msr(IA32_FS_BASE);
            // SAFETY: The 8-byte destination was validated above.
            unsafe { ptr::write_volatile(address as *mut u64, base) };
            0
        }
        _ => abi::EINVAL as u64,
    }
}

/// Records the thread ID word that must be cleared when *this* thread exits and
/// reports the compat thread id, which is the calling thread's own id.
fn sys_set_tid_address(address: u64) -> u64 {
    if user_range(address, 8, 8).is_none() {
        return abi::EFAULT as u64;
    }
    let current = CURRENT_THREAD.load(Ordering::SeqCst);
    let mut threads = THREADS.lock();
    if threads.subscribe_tid(current, address).is_err() {
        return abi::EINVAL as u64;
    }
    threads.tid(current).unwrap_or(1)
}

/// Fills the buffer from the kernel entropy pool.
///
/// The compat layer used to run its own xorshift stream here; `getrandom` now
/// answers from the same SHA-256 generator as TLS, the account salts and the
/// per-boot signing keys. The first byte is forced non-zero when the generator
/// emits an all-zero block, so callers always observe real variation.
fn sys_getrandom(address: u64, length: u64) -> u64 {
    if length == 0 || length > MAX_WRITE_BYTES {
        return abi::EINVAL as u64;
    }
    if user_range(address, length, MAX_WRITE_BYTES).is_none() {
        return abi::EFAULT as u64;
    }
    // SAFETY: The destination range was validated above.
    let bytes = unsafe { slice::from_raw_parts_mut(address as *mut u8, length as usize) };
    crate::entropy::fill(bytes);
    if bytes.iter().all(|byte| *byte == 0) {
        bytes[0] = 0x5a;
    }
    RANDOM_BYTES.fetch_add(length, Ordering::SeqCst);
    length
}

// ---------------------------------------------------------------------------
// Descriptor table, /proc, Unix sockets, epoll and signals.
// ---------------------------------------------------------------------------

/// Restores the descriptor table and the service counters before a run.
fn reset_compat_services() {
    *FDS.lock() = FD_TABLE_EMPTY;
    {
        let mut table = FDS.lock();
        table.kinds[0] = FD_STDIO;
        table.kinds[1] = FD_STDIO;
        table.kinds[2] = FD_STDIO;
    }
    *UNIX.lock() = [UNIX_PAIR_EMPTY; UNIX_PAIRS];
    *LISTENERS.lock() = [LISTENER_EMPTY; UNIX_LISTENERS];
    *EPOLL.lock() = [EPOLL_TABLE_EMPTY; EPOLL_INSTANCES];
    PROC_OPENS.store(0, Ordering::SeqCst);
    PROC_BYTES.store(0, Ordering::SeqCst);
    UNIX_BYTES.store(0, Ordering::SeqCst);
    UNIX_BINDS.store(0, Ordering::SeqCst);
    UNIX_CONNECTS.store(0, Ordering::SeqCst);
    UNIX_ACCEPTS.store(0, Ordering::SeqCst);
    EPOLL_EVENTS.store(0, Ordering::SeqCst);
    SIGNAL_DELIVERED.store(0, Ordering::SeqCst);
    SIGNAL_RETURNS.store(0, Ordering::SeqCst);
    SIGNAL_PENDING.store(0, Ordering::SeqCst);
    SIGNAL_HANDLER.store(0, Ordering::SeqCst);
    SAVED_RSP.store(0, Ordering::SeqCst);
    SAVED_RIP.store(0, Ordering::SeqCst);
    SAVED_RFLAGS.store(0, Ordering::SeqCst);
    SAVED_RAX.store(0, Ordering::SeqCst);
}

/// Copies a NUL-terminated user path into `buffer`, returning its length.
fn user_path(address: u64, buffer: &mut [u8]) -> Option<usize> {
    user_range(address, buffer.len() as u64, buffer.len() as u64)?;
    let mut length = 0usize;
    while length < buffer.len() {
        // SAFETY: Every byte read stays inside the validated path range.
        let byte = unsafe { ptr::read_volatile((address + length as u64) as *const u8) };
        if byte == 0 {
            return Some(length);
        }
        buffer[length] = byte;
        length += 1;
    }
    None
}

/// Allocates a descriptor of the given kind; descriptors 0-2 are reserved.
fn alloc_fd(kind: u8) -> Option<u8> {
    let mut table = FDS.lock();
    for index in 3..MAX_FDS {
        if table.kinds[index] == FD_EMPTY {
            table.kinds[index] = kind;
            table.proc_index[index] = 0;
            table.offsets[index] = 0;
            table.pair[index] = 0;
            table.side[index] = 0;
            table.state[index] = SOCKET_FREE;
            table.epoll[index] = 0;
            return Some(index as u8);
        }
    }
    None
}

/// `open`: serves the virtual `/proc` files this layer publishes.
fn sys_open(path: u64, _flags: u64) -> u64 {
    let mut buffer = [0u8; 64];
    let Some(length) = user_path(path, &mut buffer) else {
        return abi::EFAULT as u64;
    };
    let name = &buffer[..length];
    let Some(index) = PROC_FILES.iter().position(|(file, _)| *file == name) else {
        return abi::ENOENT as u64;
    };
    let Some(fd) = alloc_fd(FD_PROC) else {
        return abi::ENOMEM as u64;
    };
    {
        let mut table = FDS.lock();
        table.proc_index[usize::from(fd)] = index as u8;
    }
    PROC_OPENS.fetch_add(1, Ordering::SeqCst);
    u64::from(fd)
}

/// `close`: releases a compat descriptor (the standard streams stay open).
fn sys_close(fd: u64) -> u64 {
    let index = fd as usize;
    if index >= MAX_FDS {
        return abi::EBADF as u64;
    }
    let kind = {
        let mut table = FDS.lock();
        if table.kinds[index] == FD_EMPTY {
            return abi::EBADF as u64;
        }
        let kind = table.kinds[index];
        let pair = usize::from(table.pair[index]);
        let side = usize::from(table.side[index]);
        let epoll = usize::from(table.epoll[index]);
        table.kinds[index] = FD_EMPTY;
        table.state[index] = SOCKET_FREE;
        (kind, pair, side, epoll)
    };
    match kind.0 {
        FD_UNIX => {
            if kind.1 < UNIX_PAIRS {
                let mut pairs = UNIX.lock();
                pairs[kind.1].queues[kind.2] = QUEUE_EMPTY;
                pairs[kind.1].queues[1 - kind.2] = QUEUE_EMPTY;
                pairs[kind.1].used = false;
            }
        }
        FD_SOCKET => {
            let mut listeners = LISTENERS.lock();
            if let Some(slot) = listeners
                .iter()
                .position(|listener| listener.used && usize::from(listener.fd) == index)
            {
                listeners[slot] = LISTENER_EMPTY;
            }
        }
        FD_EPOLL => {
            if kind.3 < EPOLL_INSTANCES {
                EPOLL.lock()[kind.3] = EPOLL_TABLE_EMPTY;
            }
        }
        _ => {}
    }
    0
}

/// `read`: serves `/proc` content and Unix socket bytes; stdin is at EOF.
fn sys_read(fd: u64, address: u64, length: u64) -> u64 {
    if length == 0 || length > MAX_WRITE_BYTES {
        return abi::EINVAL as u64;
    }
    if user_range(address, length, MAX_WRITE_BYTES).is_none() {
        return abi::EFAULT as u64;
    }
    let index = fd as usize;
    if index >= MAX_FDS {
        return abi::EBADF as u64;
    }
    let (kind, proc_index, offset, pair, side) = {
        let table = FDS.lock();
        (
            table.kinds[index],
            table.proc_index[index],
            table.offsets[index],
            table.pair[index],
            table.side[index],
        )
    };
    match kind {
        FD_STDIO => 0,
        FD_PROC => {
            let content = PROC_FILES[usize::from(proc_index)].1;
            let start = offset as usize;
            if start >= content.len() {
                return 0;
            }
            let take = (length as usize).min(content.len() - start);
            // SAFETY: The destination range was validated for `length` bytes.
            unsafe {
                ptr::copy_nonoverlapping(
                    content[start..start + take].as_ptr(),
                    address as *mut u8,
                    take,
                );
            }
            FDS.lock().offsets[index] = offset + take as u64;
            PROC_BYTES.fetch_add(take as u64, Ordering::SeqCst);
            take as u64
        }
        FD_UNIX => {
            let pair = usize::from(pair);
            let side = usize::from(side);
            if pair >= UNIX_PAIRS {
                return abi::EBADF as u64;
            }
            // SAFETY: The destination range was validated for `length` bytes.
            let out = unsafe { slice::from_raw_parts_mut(address as *mut u8, length as usize) };
            let mut pairs = UNIX.lock();
            let take = pairs[pair].queues[side].pop(out);
            drop(pairs);
            if take == 0 {
                return abi::EAGAIN as u64;
            }
            UNIX_BYTES.fetch_add(take as u64, Ordering::SeqCst);
            take as u64
        }
        _ => abi::EBADF as u64,
    }
}

/// `write` for a Unix socket descriptor; the standard streams keep the serial
/// path in [`sys_write`].
fn unix_write(pair: u8, side: u8, bytes: &[u8]) -> u64 {
    let pair = usize::from(pair);
    let side = usize::from(side);
    if pair >= UNIX_PAIRS {
        return abi::EBADF as u64;
    }
    let mut pairs = UNIX.lock();
    let take = pairs[pair].queues[1 - side].push(bytes);
    drop(pairs);
    if take == 0 {
        return abi::EAGAIN as u64;
    }
    UNIX_BYTES.fetch_add(take as u64, Ordering::SeqCst);
    take as u64
}

/// `lseek` on a `/proc` file.
fn sys_lseek(fd: u64, offset: u64, whence: u64) -> u64 {
    let index = fd as usize;
    if index >= MAX_FDS {
        return abi::EBADF as u64;
    }
    let (kind, proc_index, current) = {
        let table = FDS.lock();
        (
            table.kinds[index],
            table.proc_index[index],
            table.offsets[index],
        )
    };
    if kind != FD_PROC {
        return if kind == FD_EMPTY {
            abi::EBADF as u64
        } else {
            abi::ESPIPE as u64
        };
    }
    let length = PROC_FILES[usize::from(proc_index)].1.len() as u64;
    let target = match whence {
        abi::SEEK_SET => offset as i128,
        1 => current as i128 + offset as i128,
        2 => length as i128 + offset as i128,
        _ => return abi::EINVAL as u64,
    };
    if target < 0 {
        return abi::EINVAL as u64;
    }
    let target = (target as u64).min(length);
    FDS.lock().offsets[index] = target;
    target
}

/// `socketpair(AF_UNIX, SOCK_STREAM, 0, sv)`: two descriptors over byte queues.
fn sys_socketpair(domain: u64, kind: u64, descriptor_array: u64) -> u64 {
    if domain != abi::AF_UNIX || kind & 0xf != abi::SOCK_STREAM {
        return abi::EINVAL as u64;
    }
    if user_range(descriptor_array, 8, 8).is_none() {
        return abi::EFAULT as u64;
    }
    let mut pairs = UNIX.lock();
    let Some(pair) = (0..UNIX_PAIRS).find(|index| !pairs[*index].used) else {
        return abi::ENOMEM as u64;
    };
    pairs[pair] = UNIX_PAIR_EMPTY;
    pairs[pair].used = true;
    drop(pairs);
    let Some(first) = alloc_fd(FD_UNIX) else {
        return abi::ENOMEM as u64;
    };
    let Some(second) = alloc_fd(FD_UNIX) else {
        return abi::ENOMEM as u64;
    };
    {
        let mut table = FDS.lock();
        table.pair[usize::from(first)] = pair as u8;
        table.side[usize::from(first)] = 0;
        table.pair[usize::from(second)] = pair as u8;
        table.side[usize::from(second)] = 1;
    }
    // SAFETY: The two-slot array was validated above.
    unsafe {
        ptr::write_unaligned(descriptor_array as *mut u32, u32::from(first));
        ptr::write_unaligned((descriptor_array + 4) as *mut u32, u32::from(second));
    }
    0
}

/// Allocates a free Unix pair slot, or `None` when the table is full.
fn alloc_pair() -> Option<u8> {
    let mut pairs = UNIX.lock();
    let slot = pairs.iter().position(|pair| !pair.used)?;
    pairs[slot] = UNIX_PAIR_EMPTY;
    pairs[slot].used = true;
    Some(slot as u8)
}

/// `socket`: only `AF_UNIX` + `SOCK_STREAM` is served, which is what the
/// pathname-based `bind`/`connect` pair below builds on.
fn sys_socket(domain: u64, kind: u64, protocol: u64) -> u64 {
    if domain != abi::AF_UNIX || kind != abi::SOCK_STREAM || protocol != 0 {
        return abi::EINVAL as u64;
    }
    match alloc_fd(FD_SOCKET) {
        Some(fd) => u64::from(fd),
        None => abi::ENOMEM as u64,
    }
}

/// `bind`: publishes a pathname for `connect`, refusing a duplicate name.
fn sys_bind(fd: u64, address: u64, length: u64) -> u64 {
    let index = fd as usize;
    if index >= MAX_FDS || FDS.lock().kinds[index] != FD_SOCKET {
        return abi::EBADF as u64;
    }
    if length == 0 || length >= UNIX_PATH_MAX as u64 {
        return abi::EINVAL as u64;
    }
    if user_range(address, length, UNIX_PATH_MAX as u64).is_none() {
        return abi::EFAULT as u64;
    }
    let mut path = [0u8; UNIX_PATH_MAX];
    // SAFETY: The pathname was validated for `length` bytes above.
    unsafe { ptr::copy_nonoverlapping(address as *const u8, path.as_mut_ptr(), length as usize) };
    let mut listeners = LISTENERS.lock();
    if listeners.iter().any(|listener| {
        listener.used && listener.path[..usize::from(listener.length)] == path[..length as usize]
    }) {
        return abi::EADDRINUSE as u64;
    }
    let Some(slot) = listeners.iter().position(|listener| !listener.used) else {
        return abi::ENOMEM as u64;
    };
    listeners[slot] = Listener {
        path,
        length: length as u8,
        fd: fd as u8,
        pending: 0,
        used: true,
    };
    drop(listeners);
    FDS.lock().state[index] = SOCKET_BOUND;
    UNIX_BINDS.fetch_add(1, Ordering::SeqCst);
    0
}

/// `listen`: marks a bound descriptor as accepting connections.
fn sys_listen(fd: u64, backlog: u64) -> u64 {
    let index = fd as usize;
    if index >= MAX_FDS {
        return abi::EBADF as u64;
    }
    let mut table = FDS.lock();
    if table.kinds[index] != FD_SOCKET {
        return abi::EBADF as u64;
    }
    if table.state[index] != SOCKET_BOUND {
        return abi::EINVAL as u64;
    }
    if backlog == 0 || backlog > 8 {
        return abi::EINVAL as u64;
    }
    table.state[index] = SOCKET_LISTENING;
    0
}

/// `connect`: pairs the caller with the endpoint published at `path`.
fn sys_connect(fd: u64, address: u64, length: u64) -> u64 {
    let index = fd as usize;
    if index >= MAX_FDS || FDS.lock().kinds[index] != FD_SOCKET {
        return abi::EBADF as u64;
    }
    if length == 0 || length >= UNIX_PATH_MAX as u64 {
        return abi::EINVAL as u64;
    }
    if user_range(address, length, UNIX_PATH_MAX as u64).is_none() {
        return abi::EFAULT as u64;
    }
    let mut path = [0u8; UNIX_PATH_MAX];
    // SAFETY: The pathname was validated for `length` bytes above.
    unsafe { ptr::copy_nonoverlapping(address as *const u8, path.as_mut_ptr(), length as usize) };
    let mut listeners = LISTENERS.lock();
    let Some(slot) = listeners.iter().position(|listener| {
        listener.used
            && listener.length as usize == length as usize
            && listener.path[..usize::from(listener.length)] == path[..length as usize]
    }) else {
        return abi::ECONNREFUSED as u64;
    };
    if listeners[slot].pending != 0 {
        return abi::EAGAIN as u64;
    }
    let Some(pair) = alloc_pair() else {
        return abi::ENOMEM as u64;
    };
    listeners[slot].pending = pair + 1;
    drop(listeners);
    {
        let mut table = FDS.lock();
        table.kinds[index] = FD_UNIX;
        table.pair[index] = pair;
        table.side[index] = 0;
        table.state[index] = SOCKET_CONNECTED;
    }
    UNIX_CONNECTS.fetch_add(1, Ordering::SeqCst);
    0
}

/// `accept`: consumes the queued client and returns the server-side end.
fn sys_accept(fd: u64, _address: u64, _length: u64) -> u64 {
    let index = fd as usize;
    if index >= MAX_FDS {
        return abi::EBADF as u64;
    }
    let listening = {
        let table = FDS.lock();
        table.kinds[index] == FD_SOCKET && table.state[index] == SOCKET_LISTENING
    };
    if !listening {
        return abi::EINVAL as u64;
    }
    let mut listeners = LISTENERS.lock();
    let Some(slot) = listeners
        .iter()
        .position(|listener| listener.used && usize::from(listener.fd) == index)
    else {
        return abi::EINVAL as u64;
    };
    if listeners[slot].pending == 0 {
        return abi::EAGAIN as u64;
    }
    let pair = listeners[slot].pending - 1;
    listeners[slot].pending = 0;
    drop(listeners);
    let Some(accepted) = alloc_fd(FD_UNIX) else {
        return abi::ENOMEM as u64;
    };
    {
        let mut table = FDS.lock();
        table.pair[usize::from(accepted)] = pair;
        table.side[usize::from(accepted)] = 1;
        table.state[usize::from(accepted)] = SOCKET_CONNECTED;
    }
    UNIX_ACCEPTS.fetch_add(1, Ordering::SeqCst);
    u64::from(accepted)
}

/// `epoll_create1`: hands out one of [`EPOLL_INSTANCES`] independent tables.
fn sys_epoll_create1(_flags: u64) -> u64 {
    let mut instances = EPOLL.lock();
    let Some(instance) = instances.iter().position(|table| !table.created) else {
        return abi::ENOMEM as u64;
    };
    instances[instance] = EPOLL_TABLE_EMPTY;
    instances[instance].created = true;
    drop(instances);
    match alloc_fd(FD_EPOLL) {
        Some(fd) => {
            FDS.lock().epoll[usize::from(fd)] = instance as u8;
            u64::from(fd)
        }
        None => {
            EPOLL.lock()[instance].created = false;
            abi::ENOMEM as u64
        }
    }
}

/// `epoll_ctl`: adds, modifies or removes one interest entry.
fn sys_epoll_ctl(epfd: u64, operation: u64, fd: u64, event: u64) -> u64 {
    let epfd = epfd as usize;
    if epfd >= MAX_FDS || FDS.lock().kinds[epfd] != FD_EPOLL {
        return abi::EBADF as u64;
    }
    let target = fd as usize;
    if target >= MAX_FDS || FDS.lock().kinds[target] == FD_EMPTY {
        return abi::EBADF as u64;
    }
    let (events, data) = if event == 0 {
        (0u32, 0u64)
    } else {
        if user_range(event, abi::EPOLL_EVENT_BYTES, abi::EPOLL_EVENT_BYTES).is_none() {
            return abi::EFAULT as u64;
        }
        // SAFETY: The 12-byte packed record was validated above.
        unsafe {
            (
                ptr::read_unaligned(event as *const u32),
                ptr::read_unaligned((event + 4) as *const u64),
            )
        }
    };
    let mut epoll = EPOLL.lock();
    let epoll = &mut epoll[usize::from(FDS.lock().epoll[epfd])];
    let existing = epoll
        .entries
        .iter()
        .position(|entry| entry.used && usize::from(entry.fd) == target);
    match operation {
        abi::EPOLL_CTL_ADD => {
            if existing.is_some() {
                return abi::EINVAL as u64;
            }
            let Some(slot) = epoll.entries.iter().position(|entry| !entry.used) else {
                return abi::ENOMEM as u64;
            };
            epoll.entries[slot] = EpollEntry {
                fd: fd as u8,
                events,
                data,
                used: true,
            };
        }
        2 => match existing {
            Some(slot) => epoll.entries[slot].used = false,
            None => return abi::ENOENT as u64,
        },
        3 => match existing {
            Some(slot) => {
                epoll.entries[slot].events = events;
                epoll.entries[slot].data = data;
            }
            None => return abi::ENOENT as u64,
        },
        _ => return abi::EINVAL as u64,
    }
    0
}

/// True when a descriptor currently has data for `epoll_wait` to report.
fn fd_ready(fd: u8) -> bool {
    let index = usize::from(fd);
    let (kind, proc_index, offset, pair, side) = {
        let table = FDS.lock();
        (
            table.kinds[index],
            table.proc_index[index],
            table.offsets[index],
            table.pair[index],
            table.side[index],
        )
    };
    match kind {
        FD_PROC => (offset as usize) < PROC_FILES[usize::from(proc_index)].1.len(),
        FD_UNIX => {
            let pairs = UNIX.lock();
            usize::from(pair) < UNIX_PAIRS
                && pairs[usize::from(pair)].queues[usize::from(side)].len() > 0
        }
        _ => false,
    }
}

/// `epoll_wait`: reports the ready registrations, bounded by a short TSC
/// deadline because the compat syscall runs with interrupts masked and no other
/// thread can produce data while it spins.
fn sys_epoll_wait(epfd: u64, events: u64, maxevents: u64, timeout_ms: u64) -> u64 {
    let epfd = epfd as usize;
    if epfd >= MAX_FDS || FDS.lock().kinds[epfd] != FD_EPOLL {
        return abi::EBADF as u64;
    }
    if maxevents == 0 || maxevents > 8 {
        return abi::EINVAL as u64;
    }
    let capacity = maxevents * abi::EPOLL_EVENT_BYTES;
    if user_range(events, capacity, 8 * abi::EPOLL_EVENT_BYTES).is_none() {
        return abi::EFAULT as u64;
    }
    let deadline = timeout_ms.min(50).saturating_mul(3_000_000);
    let start = cycles();
    loop {
        let mut ready = 0u64;
        {
            let epoll = EPOLL.lock();
            let epoll = &epoll[usize::from(FDS.lock().epoll[epfd])];
            for entry in epoll.entries.iter().filter(|entry| entry.used) {
                if ready == maxevents {
                    break;
                }
                if !fd_ready(entry.fd) {
                    continue;
                }
                let at = events + ready * abi::EPOLL_EVENT_BYTES;
                // SAFETY: Each record stays inside the validated output array.
                unsafe {
                    ptr::write_unaligned(at as *mut u32, entry.events | abi::EPOLLIN);
                    ptr::write_unaligned((at + 4) as *mut u64, entry.data);
                }
                ready += 1;
            }
        }
        if ready > 0 {
            EPOLL_EVENTS.fetch_add(ready, Ordering::SeqCst);
            return ready;
        }
        if cycles().saturating_sub(start) >= deadline.max(3_000_000) {
            return 0;
        }
        core::hint::spin_loop();
    }
}

/// `kill`: queues a signal for this single-threaded process.
fn sys_kill(pid: u64, signal: u64) -> u64 {
    if pid != 0 && pid != 1 {
        return (-3i64) as u64; // ESRCH
    }
    if signal == 0 || signal >= 64 {
        return abi::EINVAL as u64;
    }
    SIGNAL_PENDING.fetch_or(1 << signal, Ordering::SeqCst);
    0
}

fn cycles() -> u64 {
    // SAFETY: `_rdtsc` is unconditionally available on x86_64 and has no effects.
    unsafe { core::arch::x86_64::_rdtsc() }
}
