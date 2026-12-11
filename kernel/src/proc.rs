//! Vantheor native process table.
//!
//! Each process owns a private page-table root built from a real ELF file that
//! was read out of the data volume, a saved ring-3 trap frame and an exit
//! status. The boot thread enters a process by switching CR3 and issuing
//! `iretq`; a yield, a timer tick in ring 3 or an exit saves the frame back and
//! returns to the session loop through the kernel resume frame. That is what
//! makes several user programs coexist instead of one scripted demo: the
//! scheduler is the real thing, the programs are separate executables loaded
//! from disk, and their exit statuses are reaped by the kernel.
//!
//! The table also implements the lifecycle a real system needs: `fork` shares
//! the caller's address space copy-on-write, `wait` parks a parent until a child
//! exits, `exec` replaces the image in place, and every reaped process returns
//! the frames its address space still owns to the physical allocator.
//!
//! Processes talk to each other through kernel pipes: `pipe` hands back two
//! descriptors, `open_pipe` attaches to a named pipe a second program already
//! created, `read` and `write` move bytes through a ring buffer, and a process
//! that finds the pipe empty (or full) leaves the ready queue until the other
//! end changes state. `select` waits on a whole descriptor mask at once, so one
//! process can watch several pipes without polling. The transfer itself completes
//! on the next dispatch, when the waiting process's page table is active again.
//!
//! Beyond copy-on-write `fork`, processes can share memory explicitly:
//! `shm_create` allocates a kernel-owned segment, `shm_map` places it in the
//! shared window of the caller's address space, and `fork` keeps those leaves
//! writable in both address spaces instead of turning them copy-on-write.
//!
//! The table itself lives on the heap: slots are appended as processes appear,
//! so the number of live processes is bounded by [`PROC_LIMIT`] rather than by a
//! compile-time array.

use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use vantheor_linux_abi as abi;
use vantheor_serial::SerialPort;

use crate::arch::trap;
use crate::sync::IrqLock;
use crate::{memory, user};

/// Upper bound on live processes.
///
/// The table is a heap vector that grows on demand, so there is no compile-time
/// slot count any more. This constant only bounds how many address spaces a
/// runaway `fork` loop may hold at once, and every boot prints it.
pub const PROC_LIMIT: usize = 256;
pub const MAX_NAME: usize = 16;
/// Highest scheduling weight a process may request; larger numbers run first.
pub const MAX_NICE: u8 = 9;
/// Weight a process starts with when nobody asked for another one.
const DEFAULT_NICE: u8 = 0;
/// Directory programs are installed into on the data volume.
const PROGRAM_DIR: &[u8] = b"/apps/";
const FRAME_BYTES: usize = 176;
const MAX_PAGES: usize = 64;
const NONE: usize = usize::MAX;
/// Largest executable accepted for a spawn; the volume caps files at 16 KiB, so
/// this only guards against a caller passing a larger in-memory image.
const MAX_IMAGE: usize = 16 * 1024;

/// Bytes one pipe syscall moves in either direction.
const MAX_TRANSFER: usize = 512;
/// Pipe slots the kernel owns, and the capacity of each ring buffer.
///
/// The table is a heap vector, so the number of live pipes follows demand up to
/// [`PIPE_LIMIT`]; each ring buffer is a separate heap block.
const PIPE_LIMIT: usize = 64;
const PIPE_BYTES: usize = 4096;
/// Longest name the kernel keeps for a named pipe.
const PIPE_NAME: usize = 32;
/// Shared-memory segments the kernel owns, and the pages one segment may hold.
const SHM_LIMIT: usize = 16;
const SHM_MAX_PAGES: usize = 16;
/// Descriptors a process may hold. `0` is stdin, `1` is the console.
const MAX_FDS: usize = 8;
const STDOUT: u64 = 1;
const FD_UNUSED: u8 = 0;
const FD_CONSOLE: u8 = 1;
const FD_PIPE_READ: u8 = 2;
const FD_PIPE_WRITE: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Free,
    Ready,
    Running,
    Blocked,
    Exited,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            State::Free => "free",
            State::Ready => "ready",
            State::Running => "run",
            State::Blocked => "sleep",
            State::Exited => "exit",
        }
    }
}

/// Why a process left the ready queue.
///
/// Every blocking syscall records its own reason, so a pipe wake-up cannot
/// mistake a parked parent or a sleeping process for a pipe reader.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    None,
    /// Blocked in `wait`; a zero pid means any child.
    Child(u32),
    /// Blocked in `sleep` until `wake_at`.
    Sleep,
    /// Blocked on one pipe endpoint.
    Pipe { pipe: u8, write: bool },
    /// Blocked in `select` on a descriptor mask until `wake_at`.
    Select { mask: u64, wake_at: u64 },
}

/// One open file descriptor.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Fd {
    kind: u8,
    pipe: u8,
}

impl Fd {
    const EMPTY: Self = Self {
        kind: FD_UNUSED,
        pipe: 0,
    };
    const CONSOLE: Self = Self {
        kind: FD_CONSOLE,
        pipe: 0,
    };
}

/// Descriptors a freshly started program begins with.
const INITIAL_FDS: [Fd; MAX_FDS] = [
    Fd::EMPTY,
    Fd::CONSOLE,
    Fd::EMPTY,
    Fd::EMPTY,
    Fd::EMPTY,
    Fd::EMPTY,
    Fd::EMPTY,
    Fd::EMPTY,
];

/// One pipe: a ring buffer plus the number of open endpoints.
///
/// The kernel owns the buffer, so bytes survive a scheduling round trip; a
/// reader that finds it empty blocks, and EOF is reported once the last writer
/// closes its handle. A pipe may carry a name: the kernel keeps that name in its
/// own namespace, so a second program can attach to the same pipe by name
/// without any file on the data volume.
struct Pipe {
    buffer: Vec<u8>,
    head: u16,
    count: u16,
    readers: u8,
    writers: u8,
    open: bool,
    name: [u8; PIPE_NAME],
    name_len: usize,
}

impl Pipe {
    /// A closed slot without a buffer; [`Pipe::allocate`] gives it one.
    const EMPTY: Self = Self {
        buffer: Vec::new(),
        head: 0,
        count: 0,
        readers: 0,
        writers: 0,
        open: false,
        name: [0; PIPE_NAME],
        name_len: 0,
    };

    /// Builds an open, empty pipe with a fresh ring buffer.
    fn allocate(name: &[u8], readers: u8, writers: u8) -> Self {
        let mut buffer = Vec::with_capacity(PIPE_BYTES);
        buffer.resize(PIPE_BYTES, 0);
        let mut stored = [0u8; PIPE_NAME];
        let length = name.len().min(PIPE_NAME);
        stored[..length].copy_from_slice(&name[..length]);
        Self {
            buffer,
            head: 0,
            count: 0,
            readers,
            writers,
            open: true,
            name: stored,
            name_len: length,
        }
    }

    /// Releases the endpoints, the name and the buffer of a closed pipe.
    fn release(&mut self) {
        *self = Self::EMPTY;
    }

    /// True when this pipe carries the same name as `name`.
    fn named(&self, name: &[u8]) -> bool {
        self.open && self.name_len == name.len() && &self.name[..self.name_len] == name
    }

    fn readable(&self) -> bool {
        self.count > 0 || self.writers == 0
    }

    fn writable(&self) -> bool {
        (self.count as usize) < PIPE_BYTES || self.readers == 0
    }
}

/// Result of a pipe transfer that may have to park the caller.
enum Outcome {
    Done(u64),
    Blocked,
    Failed,
}

/// One shared-memory segment: the frames it owns and its identifier.
///
/// The frames outlive every mapping, so a segment can be attached by a second
/// process (or a forked child) and keeps its contents until `shm_close` drops
/// the segment's own references.
struct Segment {
    open: bool,
    id: u32,
    frames: Vec<u64>,
}

impl Segment {
    const EMPTY: Self = Self {
        open: false,
        id: 0,
        frames: Vec::new(),
    };
}

/// One complete trap frame, aligned so the syscall stub may rebuild it in place.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct FrameBytes([u8; FRAME_BYTES]);

impl FrameBytes {
    const ZERO: Self = Self([0; FRAME_BYTES]);

    /// Builds the frame that drops the CPU into ring 3 at `entry`.
    fn user_entry(entry: u64) -> Self {
        let mut frame = Self::ZERO;
        trap::user_entry_frame(
            frame.0.as_mut_ptr() as *mut trap::TrapFrame,
            entry,
            memory::USER_STACK_TOP,
        );
        frame
    }
}

#[derive(Clone, Copy)]
pub struct Process {
    pub pid: u32,
    pub state: State,
    pub root: u64,
    pub exit: u64,
    frame: FrameBytes,
    name: [u8; MAX_NAME],
    name_len: usize,
    started: bool,
    /// Scheduler tick after which a sleeping process becomes ready again.
    wake_at: u64,
    /// Parent pid, or zero when the kernel started the process.
    ppid: u32,
    /// Reason this process is parked.
    wait: Wait,
    /// Pipe endpoint whose transfer completes on the next dispatch.
    pending: Option<(u8, bool)>,
    /// Open descriptors, indexed by descriptor number.
    fds: [Fd; MAX_FDS],
    /// Address space replaced by `exec`, released after the quantum ends.
    retired: u64,
    /// Scheduling weight: a process with a larger value is dispatched first.
    nice: u8,
}

impl Process {
    const EMPTY: Self = Self {
        pid: 0,
        state: State::Free,
        root: 0,
        exit: 0,
        frame: FrameBytes::ZERO,
        name: [0; MAX_NAME],
        name_len: 0,
        started: false,
        wake_at: 0,
        ppid: 0,
        wait: Wait::None,
        pending: None,
        fds: [Fd::EMPTY; MAX_FDS],
        retired: 0,
        nice: DEFAULT_NICE,
    };
}

/// Heap-backed process table.
///
/// A slot is appended the first time the table needs one, so the number of live
/// processes grows with demand instead of being fixed at compile time.
struct Table {
    entries: Vec<Process>,
}

impl Table {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Returns a free slot, appending one while the table is below its cap.
    fn reserve(&mut self) -> Option<usize> {
        if let Some(index) = self
            .entries
            .iter()
            .position(|process| process.state == State::Free)
        {
            return Some(index);
        }
        if self.entries.len() >= PROC_LIMIT {
            return None;
        }
        self.entries.push(Process::EMPTY);
        Some(self.entries.len() - 1)
    }
}

impl core::ops::Deref for Table {
    type Target = [Process];

    fn deref(&self) -> &[Process] {
        &self.entries
    }
}

impl core::ops::DerefMut for Table {
    fn deref_mut(&mut self) -> &mut [Process] {
        &mut self.entries
    }
}

static TABLE: IrqLock<Table> = IrqLock::new(Table::new());
/// Open pipes, grown on demand from the kernel heap up to [`PIPE_LIMIT`].
static PIPES: IrqLock<Vec<Pipe>> = IrqLock::new(Vec::new());
/// One entry per shared-memory segment, up to [`SHM_LIMIT`].
static SEGMENTS: IrqLock<Vec<Segment>> = IrqLock::new(Vec::new());
static NEXT_SHM: AtomicU32 = AtomicU32::new(1);
/// Frame handed to `iretq`; only the scheduler writes it, on the BSP.
static STAGING: IrqLock<FrameBytes> = IrqLock::new(FrameBytes::ZERO);
static LOAD_BUFFER: IrqLock<[u8; MAX_IMAGE]> = IrqLock::new([0; MAX_IMAGE]);
/// Roots whose owning process is gone but whose frames are still mapped by CR3.
static PENDING: IrqLock<Vec<(u64, u32, &'static str)>> = IrqLock::new(Vec::new());

static NEXT_PID: AtomicU32 = AtomicU32::new(1);
static CURRENT: AtomicUsize = AtomicUsize::new(NONE);
/// Pid of the process on the CPU, readable without the table lock so the page
/// fault handler can name the faulting process.
static CURRENT_PID: AtomicU32 = AtomicU32::new(0);
static CURSOR: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static SPWANS: AtomicU64 = AtomicU64::new(0);
static EXITS: AtomicU64 = AtomicU64::new(0);
static PIPE_TRANSFERS: AtomicU64 = AtomicU64::new(0);

/// Pid running on the CPU, or zero in kernel context. Lock-free on purpose: a
/// supervisor copy-on-write fault can occur while the process table is locked.
pub fn current_pid() -> u32 {
    CURRENT_PID.load(Ordering::SeqCst)
}

/// Number of pipe transfers the kernel has completed.
pub fn pipe_transfers() -> u64 {
    PIPE_TRANSFERS.load(Ordering::SeqCst)
}

/// True once any process has been spawned; the timer then preempts ring 3.
pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

pub fn spawned() -> u64 {
    SPWANS.load(Ordering::SeqCst)
}

pub fn exits() -> u64 {
    EXITS.load(Ordering::SeqCst)
}

pub fn switches() -> u64 {
    SWITCHES.load(Ordering::SeqCst)
}

/// Queues an address space for teardown once the CPU runs on the kernel root.
///
/// The queue is a heap vector: the number of roots waiting for teardown follows
/// the number of processes, so no fixed batch size can drop one.
fn defer_release(root: u64, pid: u32, reason: &'static str) {
    if root == 0 {
        return;
    }
    PENDING.lock().push((root, pid, reason));
}

/// Releases every queued address space and reports the frame accounting.
fn release_pending(serial: &mut SerialPort) {
    let pending = {
        let mut queue = PENDING.lock();
        core::mem::take(&mut *queue)
    };
    for (root, pid, reason) in pending {
        match memory::destroy_user_space(root) {
            Ok(frames) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR proc: reclaim pid={pid} frames={frames} free={} reason={reason}",
                    memory::free_frame_count()
                );
            }
            Err(error) => {
                let _ = writeln!(serial, "VANTHEOR proc: reclaim pid={pid} failed: {error}");
            }
        }
    }
}

/// Returns the pipe index behind descriptor `fd` when it has the given kind.
fn fd_pipe(table: &[Process], slot: usize, fd: u64, kind: u8) -> Option<u8> {
    if fd >= MAX_FDS as u64 || slot == NONE {
        return None;
    }
    let handle = table[slot].fds[fd as usize];
    (handle.kind == kind).then_some(handle.pipe)
}

/// Takes one reference to every pipe endpoint a forked child inherits.
fn inherit_handles(fds: &[Fd; MAX_FDS]) {
    let mut pipes = PIPES.lock();
    for handle in fds {
        let Some(entry) = pipes.get_mut(handle.pipe as usize) else {
            continue;
        };
        match handle.kind {
            FD_PIPE_READ => entry.readers = entry.readers.saturating_add(1),
            FD_PIPE_WRITE => entry.writers = entry.writers.saturating_add(1),
            _ => {}
        }
    }
}

/// Drops one endpoint reference and wakes whoever the change unblocks.
fn close_handle(table: &mut [Process], handle: Fd) {
    if handle.kind != FD_PIPE_READ && handle.kind != FD_PIPE_WRITE {
        return;
    }
    let (readable, writable) = {
        let mut pipes = PIPES.lock();
        let Some(entry) = pipes.get_mut(handle.pipe as usize) else {
            return;
        };
        if !entry.open {
            return;
        }
        if handle.kind == FD_PIPE_READ {
            entry.readers = entry.readers.saturating_sub(1);
        } else {
            entry.writers = entry.writers.saturating_sub(1);
        }
        let (readable, writable) = (entry.readable(), entry.writable());
        if entry.readers == 0 && entry.writers == 0 {
            // The name disappears with the pipe, so a later `open` creates a
            // fresh one instead of attaching to a closed endpoint.
            entry.release();
        }
        (readable, writable)
    };
    wake_pipe(table, handle.pipe, readable, writable);
}

/// Promotes every process the pipe state just unblocked.
///
/// A blocked `select` re-evaluates its whole mask here, because closing one
/// endpoint can make a completely different descriptor ready.
fn wake_pipe(table: &mut [Process], pipe: u8, readable: bool, writable: bool) {
    for index in 0..table.len() {
        if table[index].state != State::Blocked {
            continue;
        }
        match table[index].wait {
            Wait::Pipe { pipe: endpoint, write } => {
                if endpoint == pipe && ((write && writable) || (!write && readable)) {
                    table[index].state = State::Ready;
                    table[index].wait = Wait::None;
                }
            }
            Wait::Select { mask, .. } => {
                let ready = select_mask(table, index, mask);
                if ready != 0 {
                    table[index].state = State::Ready;
                    table[index].wait = Wait::None;
                    store_result(&mut table[index], ready);
                    let pid = table[index].pid;
                    let mut serial = unsafe { SerialPort::com1() };
                    let _ = writeln!(
                        serial,
                        "VANTHEOR proc: select resume pid={pid} mask={mask:#x} ready={ready:#x} source=pipe"
                    );
                }
            }
            _ => {}
        }
    }
}

/// Returns a pipe slot index, reusing a released one or appending a new one.
fn reserve_pipe(pipes: &mut Vec<Pipe>) -> Option<usize> {
    if let Some(index) = pipes.iter().position(|pipe| !pipe.open) {
        return Some(index);
    }
    if pipes.len() >= PIPE_LIMIT {
        return None;
    }
    pipes.push(Pipe::EMPTY);
    Some(pipes.len() - 1)
}

/// Descriptor bits in `mask` that can be read without blocking.
///
/// Only read endpoints of pipes are selectable; a descriptor whose pipe was
/// released counts as ready so a program can never park on a dead handle.
fn select_mask(table: &[Process], slot: usize, mask: u64) -> u64 {
    if slot >= table.len() {
        return 0;
    }
    let mut ready = 0u64;
    let pipes = PIPES.lock();
    for fd in 0..MAX_FDS {
        if mask & (1 << fd) == 0 {
            continue;
        }
        let handle = table[slot].fds[fd];
        if handle.kind != FD_PIPE_READ {
            continue;
        }
        let Some(entry) = pipes.get(handle.pipe as usize) else {
            continue;
        };
        if !entry.open || entry.readable() {
            ready |= 1 << fd;
        }
    }
    ready
}

/// Writes a syscall result into a parked process's saved frame.
fn store_result(process: &mut Process, value: u64) {
    let pointer = process.frame.0.as_mut_ptr() as *mut trap::TrapFrame;
    // SAFETY: Every process frame is an aligned, complete trap frame.
    unsafe { trap::set_syscall_result(&mut *pointer, value) };
}

/// Fails one syscall by returning `u64::MAX` to the caller.
fn fail(frame: *mut trap::TrapFrame) -> u64 {
    // SAFETY: The stub owns this live frame.
    unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
    frame as u64
}

/// Moves bytes from a user buffer into a pipe, or reports that it is full.
fn pipe_write(table: &mut [Process], slot: usize, pipe: u8, buffer: u64, length: u64) -> Outcome {
    let mut bytes = [0u8; MAX_TRANSFER];
    let length = match user::read_user_buffer(buffer, length.min(MAX_TRANSFER as u64), &mut bytes) {
        Ok(length) => length,
        Err(_) => return Outcome::Failed,
    };
    let (outcome, readable, writable) = {
        let mut pipes = PIPES.lock();
        let entry = &mut pipes[pipe as usize];
        if !entry.open || entry.readers == 0 {
            (Outcome::Failed, false, false)
        } else if entry.count as usize == PIPE_BYTES {
            (Outcome::Blocked, entry.readable(), entry.writable())
        } else {
            let space = PIPE_BYTES - entry.count as usize;
            let take = length.min(space);
            let mut tail = (entry.head as usize + entry.count as usize) % PIPE_BYTES;
            for byte in &bytes[..take] {
                entry.buffer[tail] = *byte;
                tail = (tail + 1) % PIPE_BYTES;
            }
            entry.count += take as u16;
            (Outcome::Done(take as u64), entry.readable(), entry.writable())
        }
    };
    wake_pipe(table, pipe, readable, writable);
    if let Outcome::Done(written) = outcome {
        PIPE_TRANSFERS.fetch_add(1, Ordering::SeqCst);
        let mut serial = unsafe { SerialPort::com1() };
        let _ = writeln!(
            serial,
            "VANTHEOR proc: pipe write pid={} pipe={pipe} bytes={written}",
            table[slot].pid
        );
    }
    outcome
}

/// Moves bytes from a pipe into a user buffer, or reports that it is empty.
///
/// A read that finds the buffer empty and a writer still attached blocks; once
/// the last writer closes, the same call returns zero bytes, which is EOF.
fn pipe_read(table: &mut [Process], slot: usize, pipe: u8, buffer: u64, length: u64) -> Outcome {
    let limit = length.min(MAX_TRANSFER as u64);
    if user::user_range(buffer, limit, MAX_TRANSFER).is_err() {
        return Outcome::Failed;
    }
    let mut chunk = [0u8; MAX_TRANSFER];
    let mut outcome = Outcome::Blocked;
    let (readable, writable);
    {
        let mut pipes = PIPES.lock();
        let entry = &mut pipes[pipe as usize];
        if !entry.open {
            outcome = Outcome::Failed;
        } else if entry.count > 0 || entry.writers == 0 {
            let take = (limit as usize).min(entry.count as usize);
            for index in 0..take {
                chunk[index] = entry.buffer[(entry.head as usize + index) % PIPE_BYTES];
            }
            entry.head = ((entry.head as usize + take) % PIPE_BYTES) as u16;
            entry.count -= take as u16;
            outcome = Outcome::Done(take as u64);
        }
        readable = entry.open && entry.readable();
        writable = entry.open && entry.writable();
    }
    if let Outcome::Done(taken) = outcome {
        if taken > 0 && user::write_user_buffer(buffer, &chunk[..taken as usize]).is_err() {
            return Outcome::Failed;
        }
        PIPE_TRANSFERS.fetch_add(1, Ordering::SeqCst);
        let mut serial = unsafe { SerialPort::com1() };
        if taken == 0 {
            let _ = writeln!(
                serial,
                "VANTHEOR proc: pipe eof pid={} pipe={pipe}",
                table[slot].pid
            );
        } else {
            let _ = writeln!(
                serial,
                "VANTHEOR proc: pipe read pid={} pipe={pipe} bytes={taken}",
                table[slot].pid
            );
        }
    }
    wake_pipe(table, pipe, readable, writable);
    outcome
}

/// `pipe`: allocates a pipe and two descriptors in the caller.
///
/// The result packs the read descriptor in the low half and the write
/// descriptor in the high half, so a ring-3 program needs no extra buffer.
fn make_pipe(slot: usize, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    let mut table = TABLE.lock();
    // Descriptors 0 and 1 stay reserved for stdin and the console.
    let Some(read_fd) = (2..MAX_FDS).find(|index| table[slot].fds[*index].kind == FD_UNUSED) else {
        drop(table);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    };
    let Some(write_fd) = (read_fd + 1..MAX_FDS)
        .find(|index| table[slot].fds[*index].kind == FD_UNUSED)
    else {
        drop(table);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    };
    let index = {
        let mut pipes = PIPES.lock();
        let Some(index) = reserve_pipe(&mut pipes) else {
            drop(pipes);
            drop(table);
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            return frame as u64;
        };
        pipes[index] = Pipe::allocate(&[], 1, 1);
        index
    };
    table[slot].fds[read_fd] = Fd {
        kind: FD_PIPE_READ,
        pipe: index as u8,
    };
    table[slot].fds[write_fd] = Fd {
        kind: FD_PIPE_WRITE,
        pipe: index as u8,
    };
    let pid = table[slot].pid;
    drop(table);

    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: pipe pid={pid} read={read_fd} write={write_fd} pipe={index}"
    );
    let result = read_fd as u64 | ((write_fd as u64) << 32);
    // SAFETY: The stub owns this live frame.
    unsafe { trap::set_syscall_result(&mut *frame, result) };
    frame as u64
}

/// `open_pipe`: attaches to a named pipe, creating it on first use.
///
/// `mode` is zero for a read endpoint and one for a write endpoint, and the
/// syscall returns a single descriptor instead of the pair `pipe` returns. The
/// name lives in the kernel's own namespace: nothing is written to the data
/// volume, and the name disappears as soon as both endpoint counts reach zero.
fn open_named(
    slot: usize,
    address: u64,
    length: u64,
    mode: u64,
    frame: *mut trap::TrapFrame,
) -> u64 {
    if slot == NONE || mode > 1 || length == 0 || length > PIPE_NAME as u64 {
        return fail(frame);
    }
    let mut name = [0u8; PIPE_NAME];
    let length = match user::read_user_buffer(address, length, &mut name) {
        Ok(length) => length,
        Err(_) => return fail(frame),
    };
    let name = &name[..length];
    if name.iter().any(|byte| !(0x21..=0x7e).contains(byte)) {
        return fail(frame);
    }

    let mut table = TABLE.lock();
    // Descriptors 0 and 1 stay reserved for stdin and the console.
    let Some(fd) = (2..MAX_FDS).find(|index| table[slot].fds[*index].kind == FD_UNUSED) else {
        drop(table);
        return fail(frame);
    };
    let (index, readers, writers) = {
        let mut pipes = PIPES.lock();
        match pipes.iter().position(|pipe| pipe.named(name)) {
            Some(index) => {
                let entry = &mut pipes[index];
                if mode == 0 {
                    entry.readers = entry.readers.saturating_add(1);
                } else {
                    entry.writers = entry.writers.saturating_add(1);
                }
                (index, entry.readers, entry.writers)
            }
            None => {
                let Some(index) = reserve_pipe(&mut pipes) else {
                    drop(pipes);
                    drop(table);
                    return fail(frame);
                };
                pipes[index] = Pipe::allocate(name, u8::from(mode == 0), u8::from(mode == 1));
                (index, pipes[index].readers, pipes[index].writers)
            }
        }
    };
    table[slot].fds[fd] = Fd {
        kind: if mode == 0 {
            FD_PIPE_READ
        } else {
            FD_PIPE_WRITE
        },
        pipe: index as u8,
    };
    let pid = table[slot].pid;
    drop(table);

    let text = core::str::from_utf8(name).unwrap_or("?");
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: pipe open pid={pid} name=\"{text}\" mode={mode} fd={fd} pipe={index} readers={readers} writers={writers}"
    );
    // SAFETY: The stub owns this live frame.
    unsafe { trap::set_syscall_result(&mut *frame, fd as u64) };
    frame as u64
}

/// `select`: blocks until one of the descriptors in `mask` can be read.
///
/// The result is the subset of `mask` that is ready, or zero when `timeout`
/// scheduler ticks passed first. `timeout == 0` polls instead of parking.
fn select_fds(slot: usize, mask: u64, timeout: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE {
        return fail(frame);
    }
    let mut table = TABLE.lock();
    let ready = select_mask(&table.entries, slot, mask);
    if ready != 0 || timeout == 0 {
        let pid = table[slot].pid;
        drop(table);
        let mut serial = unsafe { SerialPort::com1() };
        let _ = writeln!(
            serial,
            "VANTHEOR proc: select pid={pid} mask={mask:#x} ready={ready:#x} waited=0"
        );
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, ready) };
        return frame as u64;
    }

    let wake_at = crate::sched::timer_ticks().saturating_add(timeout);
    park(
        &mut table.entries,
        slot,
        Wait::Select { mask, wake_at },
        None,
        frame,
    );
    let pid = table[slot].pid;
    drop(table);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: select block pid={pid} mask={mask:#x} timeout={timeout}"
    );
    user::resume_frame()
}

/// `write`: console output for descriptor 1, otherwise one pipe write.
fn write_fd(slot: usize, fd: u64, buffer: u64, length: u64, frame: *mut trap::TrapFrame) -> u64 {
    if fd == STDOUT {
        let written = user::write_user_range(fd, buffer, length);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, written) };
        return frame as u64;
    }
    if slot == NONE {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    let mut table = TABLE.lock();
    let Some(pipe) = fd_pipe(&table.entries, slot, fd, FD_PIPE_WRITE) else {
        drop(table);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    };
    match pipe_write(&mut table.entries, slot, pipe, buffer, length) {
        Outcome::Done(value) => {
            drop(table);
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, value) };
            frame as u64
        }
        Outcome::Blocked => {
            park(
                &mut table.entries,
                slot,
                Wait::Pipe { pipe, write: true },
                Some((pipe, true)),
                frame,
            );
            let pid = table[slot].pid;
            drop(table);
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR proc: pipe block pid={pid} pipe={pipe} write=1"
            );
            user::resume_frame()
        }
        Outcome::Failed => {
            drop(table);
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            frame as u64
        }
    }
}

/// `read`: drains one pipe endpoint, blocking while it is empty.
fn read_fd(slot: usize, fd: u64, buffer: u64, length: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    let mut table = TABLE.lock();
    let Some(pipe) = fd_pipe(&table.entries, slot, fd, FD_PIPE_READ) else {
        drop(table);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    };
    match pipe_read(&mut table.entries, slot, pipe, buffer, length) {
        Outcome::Done(value) => {
            drop(table);
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, value) };
            frame as u64
        }
        Outcome::Blocked => {
            park(
                &mut table.entries,
                slot,
                Wait::Pipe { pipe, write: false },
                Some((pipe, false)),
                frame,
            );
            let pid = table[slot].pid;
            drop(table);
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR proc: pipe block pid={pid} pipe={pipe} write=0"
            );
            user::resume_frame()
        }
        Outcome::Failed => {
            drop(table);
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            frame as u64
        }
    }
}

/// `close`: drops one descriptor, releasing the pipe once both ends are gone.
fn close_fd(slot: usize, fd: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE || fd >= MAX_FDS as u64 {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    let mut table = TABLE.lock();
    let handle = table[slot].fds[fd as usize];
    if handle.kind != FD_PIPE_READ && handle.kind != FD_PIPE_WRITE {
        drop(table);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    table[slot].fds[fd as usize] = Fd::EMPTY;
    close_handle(&mut table.entries, handle);
    let pid = table[slot].pid;
    drop(table);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: close pid={pid} fd={fd} pipe={}",
        handle.pipe
    );
    // SAFETY: The stub owns this live frame.
    unsafe { trap::set_syscall_result(&mut *frame, 0) };
    frame as u64
}

/// `shm_create`: allocates a shared-memory segment and returns its identifier.
fn shm_create(slot: usize, size: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE || size == 0 || size > (SHM_MAX_PAGES * 4096) as u64 {
        return fail(frame);
    }
    let pages = size.div_ceil(4096) as usize;
    let bytes = pages * 4096;
    let frames = match memory::create_shared_frames(pages) {
        Ok(frames) => frames,
        Err(error) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(serial, "VANTHEOR shm: create failed: {error}");
            return fail(frame);
        }
    };
    let pid = TABLE.lock()[slot].pid;
    let (id, segments) = {
        let mut segments = SEGMENTS.lock();
        let index = match segments.iter().position(|segment| !segment.open) {
            Some(index) => index,
            None => {
                if segments.len() >= SHM_LIMIT {
                    drop(segments);
                    let _ = memory::release_shared_frames(&frames);
                    return fail(frame);
                }
                segments.push(Segment::EMPTY);
                segments.len() - 1
            }
        };
        segments[index] = Segment {
            open: true,
            id: NEXT_SHM.fetch_add(1, Ordering::SeqCst),
            frames,
        };
        (segments[index].id, segments.len())
    };
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR shm: create pid={pid} id={id} pages={pages} bytes={bytes} segments={segments}"
    );
    // SAFETY: The stub owns this live frame.
    unsafe { trap::set_syscall_result(&mut *frame, u64::from(id)) };
    frame as u64
}

/// `shm_map`: maps a segment into the caller and returns its base address.
fn shm_map(slot: usize, id: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE || id > u64::from(u32::MAX) {
        return fail(frame);
    }
    let (root, pid) = {
        let table = TABLE.lock();
        (table[slot].root, table[slot].pid)
    };
    let segments = SEGMENTS.lock();
    let Some(segment) = segments
        .iter()
        .find(|segment| segment.open && u64::from(segment.id) == id)
    else {
        return fail(frame);
    };
    match memory::map_user_shared(root, &segment.frames) {
        Ok(base) => {
            let pages = segment.frames.len();
            drop(segments);
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR shm: map pid={pid} id={id} base={base:#x} pages={pages}"
            );
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, base) };
            frame as u64
        }
        Err(error) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(serial, "VANTHEOR shm: map failed: {error}");
            fail(frame)
        }
    }
}

/// `shm_unmap`: drops the shared mapping that starts at `address`.
fn shm_unmap(slot: usize, address: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE {
        return fail(frame);
    }
    let (root, pid) = {
        let table = TABLE.lock();
        (table[slot].root, table[slot].pid)
    };
    match memory::unmap_user_shared(root, address) {
        Ok(pages) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR shm: unmap pid={pid} base={address:#x} pages={pages}"
            );
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, pages) };
            frame as u64
        }
        Err(error) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(serial, "VANTHEOR shm: unmap failed: {error}");
            fail(frame)
        }
    }
}

/// `shm_close`: drops the segment itself; the frames survive while mapped.
fn shm_close(slot: usize, id: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE || id > u64::from(u32::MAX) {
        return fail(frame);
    }
    let frames = {
        let mut segments = SEGMENTS.lock();
        let Some(index) = segments
            .iter()
            .position(|segment| segment.open && u64::from(segment.id) == id)
        else {
            return fail(frame);
        };
        let frames = core::mem::take(&mut segments[index].frames);
        segments[index].open = false;
        segments[index].id = 0;
        frames
    };
    let pid = TABLE.lock()[slot].pid;
    match memory::release_shared_frames(&frames) {
        Ok(released) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR shm: close pid={pid} id={id} frames={} released={released}",
                frames.len()
            );
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, 0) };
            frame as u64
        }
        Err(error) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(serial, "VANTHEOR shm: close failed: {error}");
            fail(frame)
        }
    }
}

/// `set_nice`: changes the caller's scheduling weight and returns the old one.
///
/// The value is a weight (larger runs first), capped at [`MAX_NICE`]. The kernel
/// does not yet check who may raise it, so a process can lift itself; the boot
/// report states that boundary instead of implying a privilege model.
fn set_nice(slot: usize, wanted: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE || wanted > u64::from(MAX_NICE) {
        return fail(frame);
    }
    let mut table = TABLE.lock();
    let pid = table[slot].pid;
    let old = table[slot].nice;
    table[slot].nice = wanted as u8;
    drop(table);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: nice pid={pid} old={old} new={wanted}"
    );
    // SAFETY: The stub owns this live frame.
    unsafe { trap::set_syscall_result(&mut *frame, u64::from(old)) };
    frame as u64
}

/// Parks a process, keeping the reason and any transfer that must be retried.
fn park(
    table: &mut [Process],
    slot: usize,
    wait: Wait,
    pending: Option<(u8, bool)>,
    frame: *mut trap::TrapFrame,
) {
    store_frame(&mut table[slot], frame);
    table[slot].state = State::Blocked;
    table[slot].wait = wait;
    table[slot].pending = pending;
}

/// Spawns an installed program by reading it back from the data volume.
///
/// The executable is never part of the kernel image at run time: it was
/// installed into the volume once, and every start re-reads the installed file
/// and verifies its Ed25519 signature, so a tampered volume copy never runs.
pub fn spawn_from_volume(name: &str) -> Result<u32, &'static str> {
    if name.is_empty() || name.len() > MAX_NAME {
        return Err("program name is invalid");
    }
    let mut path = [0u8; vantheor_fs::MAX_PATH];
    path[..PROGRAM_DIR.len()].copy_from_slice(PROGRAM_DIR);
    path[PROGRAM_DIR.len()..PROGRAM_DIR.len() + name.len()].copy_from_slice(name.as_bytes());
    let path = &path[..PROGRAM_DIR.len() + name.len()];
    let mut buffer = LOAD_BUFFER.lock();
    let size = crate::persist::volume_read_verified(path, &mut buffer[..])?;
    spawn(name, &buffer[..size])
}

/// Loads an ELF image into a fresh address space and queues it to run.
pub fn spawn(name: &str, elf: &[u8]) -> Result<u32, &'static str> {
    spawn_with_nice(name, elf, DEFAULT_NICE)
}

/// Loads an ELF image at a given scheduling weight.
///
/// `nice` is a weight, not a Unix niceness: a larger value is dispatched first,
/// so the queue drains from the most urgent process down.
pub fn spawn_with_nice(name: &str, elf: &[u8], nice: u8) -> Result<u32, &'static str> {
    let (root, entry) = build_space(elf)?;
    let frame = FrameBytes::user_entry(entry);
    let mut stored = [0u8; MAX_NAME];
    let length = name.len().min(MAX_NAME);
    stored[..length].copy_from_slice(&name.as_bytes()[..length]);

    let mut table = TABLE.lock();
    let Some(slot) = table.reserve() else {
        // The image was already mapped; return its frames instead of leaking them.
        drop(table);
        let _ = memory::destroy_user_space(root);
        return Err("process limit reached");
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::SeqCst);
    table[slot] = Process {
        pid,
        state: State::Ready,
        root,
        exit: 0,
        frame,
        name: stored,
        name_len: length,
        started: false,
        wake_at: 0,
        ppid: 0,
        wait: Wait::None,
        pending: None,
        fds: INITIAL_FDS,
        retired: 0,
        nice: nice.min(MAX_NICE),
    };
    ACTIVE.store(true, Ordering::SeqCst);
    SPWANS.fetch_add(1, Ordering::SeqCst);
    Ok(pid)
}

/// Builds a private address space from an ELF image.
fn build_space(elf: &[u8]) -> Result<(u64, u64), &'static str> {
    let image = abi::parse(elf).map_err(|_| "ELF rejected by the loader")?;
    let mut pages = [memory::UserPage {
        address: 0,
        bytes: &[],
        executable: false,
        writable: false,
    }; MAX_PAGES];
    let mut count = 0usize;
    for segment in image.segments() {
        let mut covered = 0u64;
        while covered < segment.memsz as u64 {
            if count == MAX_PAGES {
                return Err("program needs too many pages");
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
            pages[count] = memory::UserPage {
                address,
                bytes: &image.bytes()[start..start + copied as usize],
                executable: segment.executable,
                writable: segment.writable,
            };
            count += 1;
            covered += span;
        }
    }
    if count == 0 {
        return Err("program has no loadable segments");
    }
    let root = memory::create_user_image_space(
        &pages[..count],
        memory::USER_STACK_TOP,
        memory::USER_STACK_PAGES,
    )?;
    Ok((root, image.entry))
}

/// Promotes sleeping processes whose wake tick has passed.
///
/// A parked `select` is re-evaluated on every tick: a descriptor may have become
/// readable because another process wrote to its pipe between two wake-ups, and
/// its timeout must also be honoured here because no pipe event will arrive.
pub fn wake() {
    let now = crate::sched::timer_ticks();
    let mut table = TABLE.lock();
    for index in 0..table.len() {
        if table[index].state != State::Blocked {
            continue;
        }
        match table[index].wait {
            Wait::Sleep => {
                if table[index].wake_at <= now {
                    table[index].state = State::Ready;
                    table[index].wait = Wait::None;
                }
            }
            Wait::Select { mask, wake_at } => {
                let ready = select_mask(&table.entries, index, mask);
                if ready != 0 {
                    table[index].state = State::Ready;
                    table[index].wait = Wait::None;
                    store_result(&mut table[index], ready);
                    let pid = table[index].pid;
                    let mut serial = unsafe { SerialPort::com1() };
                    let _ = writeln!(
                        serial,
                        "VANTHEOR proc: select resume pid={pid} mask={mask:#x} ready={ready:#x} source=tick"
                    );
                } else if wake_at <= now {
                    table[index].state = State::Ready;
                    table[index].wait = Wait::None;
                    store_result(&mut table[index], 0);
                    let pid = table[index].pid;
                    let mut serial = unsafe { SerialPort::com1() };
                    let _ = writeln!(
                        serial,
                        "VANTHEOR proc: select timeout pid={pid} mask={mask:#x} deadline={wake_at}"
                    );
                }
            }
            _ => {}
        }
    }
}

/// True when at least one process can run now.
pub fn runnable() -> bool {
    TABLE
        .lock()
        .iter()
        .any(|process| process.state == State::Ready)
}

/// Runs the next ready process for one quantum.
pub fn dispatch(serial: &mut SerialPort) -> Result<(), &'static str> {
    let (slot, pid, root, name, first_run) = {
        let mut table = TABLE.lock();
        let count = table.len();
        let start = CURSOR.load(Ordering::SeqCst);
        // Highest weight wins; equal weights keep rotating from the cursor, so
        // the default (everything at zero) stays the previous round-robin.
        let mut chosen = None;
        let mut best = 0u8;
        for offset in 0..count {
            let index = (start + offset) % count;
            if table[index].state != State::Ready {
                continue;
            }
            if chosen.is_none() || table[index].nice > best {
                chosen = Some(index);
                best = table[index].nice;
            }
        }
        let Some(slot) = chosen else {
            return Ok(());
        };
        let first_run = !table[slot].started;
        table[slot].state = State::Running;
        table[slot].started = true;
        CURSOR.store((slot + 1) % count, Ordering::SeqCst);
        let mut name = [0u8; MAX_NAME];
        name[..table[slot].name_len].copy_from_slice(&table[slot].name[..table[slot].name_len]);
        (
            slot,
            table[slot].pid,
            table[slot].root,
            (name, table[slot].name_len),
            first_run,
        )
    };

    if first_run {
        let text = core::str::from_utf8(&name.0[..name.1]).unwrap_or("?");
        let _ = writeln!(
            serial,
            "VANTHEOR proc: start pid={pid} name={text} root={root:#x}"
        );
    }

    {
        let mut staging = STAGING.lock();
        let saved = TABLE.lock();
        staging.0.copy_from_slice(&saved[slot].frame.0);
    }
    CURRENT.store(slot, Ordering::SeqCst);
    CURRENT_PID.store(pid, Ordering::SeqCst);

    // SAFETY: The root keeps every kernel mapping, and the frame lives in kernel
    // .bss, so the switch is safe on the bootstrap CPU.
    unsafe { memory::activate_root(root) };

    // A pipe transfer that blocked this process earlier completes now, while its
    // page table is active and the user buffer it named is addressable again.
    let mut parked = false;
    let pointer = {
        let mut staging = STAGING.lock();
        let mut table = TABLE.lock();
        if let Some((pipe, write)) = table[slot].pending {
            table[slot].pending = None;
            let frame = staging.0.as_mut_ptr() as *mut trap::TrapFrame;
            // SAFETY: The dispatcher owns this complete saved frame.
            let (_, _, buffer, length) = trap::syscall_args(unsafe { &*frame });
            let outcome = if write {
                pipe_write(&mut table.entries, slot, pipe, buffer, length)
            } else {
                pipe_read(&mut table.entries, slot, pipe, buffer, length)
            };
            match outcome {
                // SAFETY: The frame is live and about to be handed to `iretq`.
                Outcome::Done(value) => unsafe { trap::set_syscall_result(&mut *frame, value) },
                // SAFETY: Same frame.
                Outcome::Failed => unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) },
                Outcome::Blocked => {
                    table[slot].state = State::Blocked;
                    table[slot].wait = Wait::Pipe { pipe, write };
                    table[slot].pending = Some((pipe, write));
                    parked = true;
                }
            }
        }
        staging.0.as_ptr() as *const trap::TrapFrame
    };
    if parked {
        // The pipe drained or filled again while this process waited to be
        // scheduled, so it keeps its saved frame and stays off the ready queue.
        // SAFETY: The kernel root was captured before the switch.
        unsafe { memory::activate_root(memory::kernel_root()) };
        CURRENT.store(NONE, Ordering::SeqCst);
        CURRENT_PID.store(0, Ordering::SeqCst);
        return Ok(());
    }
    // SAFETY: `pointer` points at a complete ring-3 frame in the active root.
    unsafe { user::enter_frame(pointer) };
    // SAFETY: The kernel root was captured before the switch.
    unsafe { memory::activate_root(memory::kernel_root()) };
    CURRENT.store(NONE, Ordering::SeqCst);
    CURRENT_PID.store(0, Ordering::SeqCst);

    // Teardown is only safe now: an exited process was still mapped by CR3 while
    // its syscall unwound. `exec` retires the previous image the same way.
    {
        let mut table = TABLE.lock();
        let retired = core::mem::take(&mut table[slot].retired);
        defer_release(retired, pid, "exec");
        if table[slot].state == State::Exited && table[slot].ppid == 0 {
            free_slot(&mut table.entries, slot, "exit");
        }
    }
    release_pending(serial);
    Ok(())
}

/// Scheduler hook for the syscall gate while a process is on the CPU.
pub(crate) fn on_syscall(frame: *mut trap::TrapFrame) -> u64 {
    let slot = CURRENT.load(Ordering::SeqCst);
    // SAFETY: The dispatcher passes a live frame owned by the syscall stub.
    let (number, first, second, third) = trap::syscall_args(unsafe { &*frame });
    match number {
        0 => {
            // SYS_EXIT: the process is gone; resume the session loop.
            finish(slot, first);
            user::resume_frame()
        }
        1 => write_fd(slot, first, second, third, frame),
        3 => {
            // SYS_YIELD: save the ring-3 frame and give the CPU to someone else.
            save(slot, frame, State::Ready);
            user::resume_frame()
        }
        4 => {
            // SYS_SLEEP: block until `first` scheduler ticks have passed.
            let wake_at = crate::sched::timer_ticks().saturating_add(first);
            if slot != NONE {
                let mut table = TABLE.lock();
                table[slot].wake_at = wake_at;
                table[slot].wait = Wait::Sleep;
                table[slot].pending = None;
            }
            save(slot, frame, State::Blocked);
            user::resume_frame()
        }
        5 => fork(slot, frame),
        6 => wait_child(slot, first, frame),
        7 => exec_image(slot, first, second, frame),
        8 => make_pipe(slot, frame),
        9 => read_fd(slot, first, second, third, frame),
        10 => close_fd(slot, first, frame),
        11 => open_named(slot, first, second, third, frame),
        12 => select_fds(slot, first, second, frame),
        13 => shm_create(slot, first, frame),
        14 => shm_map(slot, first, frame),
        15 => shm_unmap(slot, first, frame),
        16 => shm_close(slot, first, frame),
        17 => set_nice(slot, first, frame),
        _ => {
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            frame as u64
        }
    }
}

/// `fork`: copies the caller's address space and queues the child.
///
/// The child resumes at the instruction after the syscall with `rax = 0`, the
/// parent resumes with the new pid, exactly like the Unix primitive.
fn fork(slot: usize, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    let parent_root = TABLE.lock()[slot].root;
    let root = match memory::clone_user_space(parent_root) {
        Ok(root) => root,
        Err(error) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(serial, "VANTHEOR proc: fork failed: {error}");
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            return frame as u64;
        }
    };

    let mut child = FrameBytes::ZERO;
    // SAFETY: The stub owns a complete 176-byte frame for this syscall.
    child
        .0
        .copy_from_slice(unsafe { core::slice::from_raw_parts(frame as *const u8, FRAME_BYTES) });
    // SAFETY: `child` is an aligned, complete trap frame.
    unsafe { trap::set_syscall_result(&mut *(child.0.as_mut_ptr() as *mut trap::TrapFrame), 0) };

    let mut table = TABLE.lock();
    let Some(index) = table.reserve() else {
        drop(table);
        let _ = memory::destroy_user_space(root);
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::SeqCst);
    let parent_pid = table[slot].pid;
    let (name, name_len) = (table[slot].name, table[slot].name_len);
    let fds = table[slot].fds;
    // A child starts at the parent's weight, so a session that raised its own
    // priority keeps it across `fork`.
    let nice = table[slot].nice;
    table[index] = Process {
        pid,
        state: State::Ready,
        root,
        exit: 0,
        frame: child,
        name,
        name_len,
        started: false,
        wake_at: 0,
        ppid: parent_pid,
        wait: Wait::None,
        pending: None,
        fds,
        retired: 0,
        nice,
    };
    // The child holds the same endpoints as its parent, so both count against
    // the pipe until each side closes its copy.
    inherit_handles(&fds);
    drop(table);

    SPWANS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: The stub owns this live frame; the parent sees the child pid.
    unsafe { trap::set_syscall_result(&mut *frame, u64::from(pid)) };
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: fork parent={parent_pid} child={pid} root={root:#x} nice={nice} inherited=yes"
    );
    frame as u64
}

/// `wait`: reaps an exited child, or parks the parent until one exits.
fn wait_child(slot: usize, wanted: u64, frame: *mut trap::TrapFrame) -> u64 {
    if slot == NONE || wanted > u64::from(u32::MAX) {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }

    // `Some(status)` means a zombie was reaped, `None` means the parent parked.
    let reaped = {
        let mut table = TABLE.lock();
        let current = table[slot].pid;
        let zombie = table.iter().position(|process| {
            process.state == State::Exited
                && process.ppid == current
                && (wanted == 0 || u64::from(process.pid) == wanted)
        });
        match zombie {
            Some(index) => {
                let status = table[index].exit;
                free_slot(&mut table.entries, index, "wait");
                Some(status)
            }
            None => {
                let has_child = table
                    .iter()
                    .any(|process| process.ppid == current && process.state != State::Free);
                if !has_child {
                    // SAFETY: The stub owns this live frame.
                    unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
                    return frame as u64;
                }
                table[slot].wait = Wait::Child(wanted as u32);
                table[slot].pending = None;
                store_frame(&mut table[slot], frame);
                table[slot].state = State::Blocked;
                None
            }
        }
    };

    match reaped {
        Some(status) => {
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, status) };
            frame as u64
        }
        None => user::resume_frame(),
    }
}

/// `exec`: replaces the calling process image with an installed program.
fn exec_image(slot: usize, address: u64, length: u64, frame: *mut trap::TrapFrame) -> u64 {
    let name = match user::read_program_name(address, length) {
        Ok(name) => name,
        Err(_) => {
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            return frame as u64;
        }
    };
    let Ok(text) = core::str::from_utf8(&name.0[..name.1]) else {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    };
    if slot == NONE {
        // SAFETY: The stub owns this live frame.
        unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
        return frame as u64;
    }
    match replace_image(slot, text) {
        Ok(()) => user::resume_frame(),
        Err(error) => {
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(serial, "VANTHEOR proc: exec {text} failed: {error}");
            // SAFETY: The stub owns this live frame.
            unsafe { trap::set_syscall_result(&mut *frame, u64::MAX) };
            frame as u64
        }
    }
}

/// Loads `name` from the data volume and installs it into `slot`.
///
/// The previous address space is retired, not freed: the CPU is still using it
/// while the syscall unwinds, so `dispatch` releases it afterwards.
fn replace_image(slot: usize, name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name.len() > MAX_NAME {
        return Err("program name is invalid");
    }
    let mut path = [0u8; vantheor_fs::MAX_PATH];
    path[..PROGRAM_DIR.len()].copy_from_slice(PROGRAM_DIR);
    path[PROGRAM_DIR.len()..PROGRAM_DIR.len() + name.len()].copy_from_slice(name.as_bytes());
    let path = &path[..PROGRAM_DIR.len() + name.len()];
    let mut buffer = LOAD_BUFFER.lock();
    let size = crate::persist::volume_read_verified(path, &mut buffer[..])?;
    let (root, entry) = build_space(&buffer[..size])?;

    let mut stored = [0u8; MAX_NAME];
    stored[..name.len()].copy_from_slice(name.as_bytes());
    let frame = FrameBytes::user_entry(entry);

    let (pid, previous) = {
        let mut table = TABLE.lock();
        let pid = table[slot].pid;
        let previous = table[slot].root;
        table[slot].root = root;
        table[slot].retired = previous;
        table[slot].frame = frame;
        table[slot].state = State::Ready;
        table[slot].started = true;
        table[slot].wait = Wait::None;
        table[slot].pending = None;
        table[slot].name = stored;
        table[slot].name_len = name.len();
        (pid, previous)
    };

    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: exec pid={pid} name={name} root={root:#x} previous={previous:#x}"
    );
    Ok(())
}

/// Timer hook: preempts a running process and asks for another one.
pub(crate) fn preempt(frame: *mut trap::TrapFrame) -> u64 {
    let slot = CURRENT.load(Ordering::SeqCst);
    if slot == NONE {
        return frame as u64;
    }
    // Only ring 3 frames may be swapped; a kernel frame belongs to the current
    // dispatch call and must finish on its own stack.
    // SAFETY: The dispatcher passes a live frame.
    if trap::caller_cs(unsafe { &*frame }) & 3 != 3 {
        return frame as u64;
    }
    save(slot, frame, State::Ready);
    SWITCHES.fetch_add(1, Ordering::SeqCst);
    user::resume_frame()
}

fn store_frame(process: &mut Process, frame: *mut trap::TrapFrame) {
    // SAFETY: The frame is 176 bytes by construction (see exceptions.S).
    let bytes = unsafe { core::slice::from_raw_parts(frame as *const u8, FRAME_BYTES) };
    process.frame.0.copy_from_slice(bytes);
}

fn save(slot: usize, frame: *mut trap::TrapFrame, state: State) {
    if slot == NONE {
        return;
    }
    let mut table = TABLE.lock();
    store_frame(&mut table[slot], frame);
    table[slot].state = state;
}

/// Records an exit and hands the status straight to a parent blocked in `wait`.
fn finish(slot: usize, status: u64) {
    if slot == NONE {
        return;
    }
    let (pid, reaped) = {
        let mut table = TABLE.lock();
        table[slot].state = State::Exited;
        table[slot].exit = status;
        let pid = table[slot].pid;
        let ppid = table[slot].ppid;
        let waiting_parent = table.iter().position(|process| {
            process.pid == ppid
                && process.state == State::Blocked
                && match process.wait {
                    Wait::Child(wanted) => wanted == 0 || u64::from(wanted) == u64::from(pid),
                    _ => false,
                }
        });
        match waiting_parent {
            Some(parent) => {
                // The parked `wait` returns the status directly, so the zombie
                // never has to be scheduled again.
                free_slot(&mut table.entries, slot, "exit");
                table[parent].wait = Wait::None;
                table[parent].pending = None;
                table[parent].state = State::Ready;
                let pointer = table[parent].frame.0.as_mut_ptr() as *mut trap::TrapFrame;
                // SAFETY: Every process frame is an aligned, complete trap frame.
                unsafe { trap::set_syscall_result(&mut *pointer, status) };
                (pid, true)
            }
            None => (pid, false),
        }
    };
    EXITS.fetch_add(1, Ordering::SeqCst);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR proc: exit pid={pid} status={status} reaped={} spawned={} exits={} switches={} pipes={}",
        reaped as u8,
        spawned(),
        exits(),
        switches(),
        pipe_transfers()
    );
}

/// Drops one table entry, orphans its children, closes its descriptors and
/// collects its address space.
fn free_slot(table: &mut [Process], slot: usize, reason: &'static str) {
    if table[slot].state == State::Free {
        return;
    }
    let pid = table[slot].pid;
    defer_release(table[slot].root, pid, reason);
    let fds = table[slot].fds;
    table[slot] = Process::EMPTY;
    // A process that exits without closing its endpoints still releases them,
    // which is what gives a blocked reader its EOF.
    for handle in fds {
        close_handle(table, handle);
    }
    for index in 0..table.len() {
        if table[index].ppid != pid {
            continue;
        }
        table[index].ppid = 0;
        if table[index].state == State::Exited {
            // Nobody can wait for an orphaned zombie, so it is freed here.
            free_slot(table, index, "exit");
        }
    }
}

/// Compact process list for the terminal's `ps` command.
pub fn summary(line: &mut crate::apps::Line) {
    let table = TABLE.lock();
    let mut text = [0u8; 40];
    let mut used = 0usize;
    let mut count = 0u8;
    for process in table.iter() {
        if process.state == State::Free {
            continue;
        }
        count += 1;
        if count == 1 {
            text[..6].copy_from_slice(b"PROCS ");
            used = 6;
            if count >= 10 {
                text[used] = b'0' + count / 10;
                used += 1;
            }
            text[used] = b'0' + count % 10;
            used += 1;
            text[used] = b' ';
            used += 1;
        } else {
            if used + 1 > text.len() {
                break;
            }
            text[used] = b' ';
            used += 1;
        }
        let name = &process.name[..process.name_len];
        let state = process.state.label().as_bytes();
        if used + name.len() + 1 + state.len() > text.len() {
            break;
        }
        text[used..used + name.len()].copy_from_slice(name);
        used += name.len();
        text[used] = b' ';
        used += 1;
        text[used..used + state.len()].copy_from_slice(state);
        used += state.len();
    }
    if count == 0 {
        line.set("PROCS 0");
        return;
    }
    line.set(core::str::from_utf8(&text[..used]).unwrap_or("PROCS ?"));
}
