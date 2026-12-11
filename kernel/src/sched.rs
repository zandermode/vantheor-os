//! Per-processor run queues: round-robin dispatch and thread stealing.
//!
//! Every processor owns a run queue and dispatches only threads its own queue
//! holds, so the bootstrap processor no longer stands in for the whole machine.
//! The policy — round-robin order, when an idle processor may steal, and which
//! threads may move at all — lives in `vantheor-runqueue` and is covered by host
//! tests; this module keeps the machine state of a thread (the stack pointer the
//! trap return resumes it with, and how often the timer handed it the CPU) and
//! turns a decision into the RSP the assembly must resume from.
//!
//! Threads live in a heap vector, so the table grows past any fixed slot count;
//! [`THREAD_LIMIT`] only bounds how many stacks a runaway `spawn` loop may
//! consume. A wake IPI (vector 0x24) makes a processor reconsider its queue
//! immediately instead of waiting for its next periodic tick.
//!
//! Scope: no deadlines and no thread exit beyond a thread retiring itself; a
//! thread runs until it parks itself. Priorities are static: the highest
//! priority level in a queue owns the processor and levels share it round-robin,
//! so a thread above the boot thread must retire once its work is done. The boot
//! thread and the IPC thread are pinned to the bootstrap processor because
//! device bring-up and the console ordering depend on it.
//!
//! A thread may also carry a dispatch slice. Level rotation normally happens on
//! every timer tick; with a positive slice a thread keeps the processor for that
//! many dispatches before its level rotates, and the slice restarts whenever it
//! is switched in. The self-test below proves both halves with two threads of
//! equal priority and reports how many ticks each held the CPU.

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::vec::Vec;
use core::{
    arch::asm,
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering},
};

use vantheor_hw_abi::MAX_CPUS;
use vantheor_runqueue::{Decision, Queues};
use vantheor_serial::SerialPort;

use crate::arch::trap;
use crate::sync::IrqLock;

/// Upper bound on kernel threads.
pub const THREAD_LIMIT: usize = 64;

/// Machine state of one thread.
struct Slot {
    saved_rsp: AtomicU64,
    ticks: AtomicU64,
}

impl Slot {
    const fn new() -> Self {
        Self {
            saved_rsp: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
        }
    }
}

/// Thread state and queue membership, edited only with interrupts masked.
struct Schedule {
    slots: Vec<Slot>,
    queues: Queues,
}

static SCHED: IrqLock<Schedule> = IrqLock::new(Schedule {
    slots: Vec::new(),
    queues: Queues::new(),
});

static TICKS: AtomicU64 = AtomicU64::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static WAKES_SENT: AtomicU64 = AtomicU64::new(0);
static WAKES_TAKEN: AtomicU64 = AtomicU64::new(0);

/// Priority of the lower self-test thread; the boot thread sits at zero.
pub const PRIORITY_SELFTEST_LOW: u8 = 1;
/// Priority of the upper self-test thread.
pub const PRIORITY_SELFTEST_HIGH: u8 = 2;
/// Priority of the time-slice self-test threads, above every other self-test.
pub const PRIORITY_QUANTUM: u8 = 3;

/// Timer dispatches one time-slice thread keeps the processor for.
pub const QUANTUM_TICKS: u8 = 2;
/// Switch-ins each time-slice thread needs before it retires.
const QUANTUM_TURNS: u64 = 3;
/// Threads the time-slice self-test queues at the same priority.
const QUANTUM_THREADS: usize = 2;

/// Switch-ins handed to each thread, so a self-test thread can tell how often
/// the scheduler came back to it without taking the queue lock in its spin.
static TURNS: [AtomicU64; THREAD_LIMIT] = [const { AtomicU64::new(0) }; THREAD_LIMIT];
/// Time-slice self-test bookkeeping: start order, final turn counts, and the
/// dispatch outcomes that prove a slice held and then expired.
static QUANTUM_STARTED: AtomicU64 = AtomicU64::new(0);
static QUANTUM_SEEN: [AtomicU64; QUANTUM_THREADS] =
    [const { AtomicU64::new(0) }; QUANTUM_THREADS];
static QUANTUM_KEEPS: AtomicU64 = AtomicU64::new(0);
static QUANTUM_ROTATIONS: AtomicU64 = AtomicU64::new(0);
static QUANTUM_BASE_KEEPS: AtomicU64 = AtomicU64::new(0);
static QUANTUM_BASE_ROTATIONS: AtomicU64 = AtomicU64::new(0);

/// Order in which the self-test threads first ran: a shared counter hands out
/// 1, 2, ... so the report can prove the higher priority went first.
static PRIORITY_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static PRIORITY_HIGH_AT: AtomicU64 = AtomicU64::new(0);
static PRIORITY_LOW_AT: AtomicU64 = AtomicU64::new(0);
static PRIORITY_RAN: AtomicU64 = AtomicU64::new(0);

#[repr(align(16))]
struct PriorityStack([u8; 8 * 1024]);

/// Registers the boot thread on the bootstrap processor's run queue.
pub fn init_boot() -> Result<(), &'static str> {
    let cpu = crate::smp::bsp_index();
    let mut sched = SCHED.lock();
    let Schedule { slots, queues } = &mut *sched;
    let index = queues
        .allocate(cpu, false)
        .map_err(|_| "cannot register the boot thread")?;
    if index == slots.len() {
        slots.push(Slot::new());
    }
    queues
        .set_current(cpu, Some(index))
        .map_err(|_| "cannot mark the boot thread current")?;
    Ok(())
}

/// Creates a thread on the calling processor's queue that never moves.
pub fn spawn(
    entry: extern "C" fn() -> !,
    stack: &'static mut [u8],
) -> Result<usize, &'static str> {
    spawn_thread(entry, stack, None, false, 0, 0)
}

/// Creates a thread on the calling processor's queue that may be stolen.
pub fn spawn_shared(
    entry: extern "C" fn() -> !,
    stack: &'static mut [u8],
) -> Result<usize, &'static str> {
    spawn_thread(entry, stack, None, true, 0, 0)
}

/// Creates a migratable thread directly on `cpu`'s queue and wakes it.
pub fn spawn_on(
    entry: extern "C" fn() -> !,
    stack: &'static mut [u8],
    cpu: usize,
) -> Result<usize, &'static str> {
    spawn_thread(entry, stack, Some(cpu), true, 0, 0)
}

fn spawn_thread(
    entry: extern "C" fn() -> !,
    stack: &'static mut [u8],
    target: Option<usize>,
    migratable: bool,
    priority: u8,
    quantum: u8,
) -> Result<usize, &'static str> {
    let top = stack.as_mut_ptr() as u64 + stack.len() as u64;
    let saved = trap::thread_entry_rsp(top, entry)?;
    let here = crate::smp::current_index();
    let cpu = target.unwrap_or(here);
    if !crate::smp::is_online(cpu) {
        return Err("target processor is not online");
    }
    let index = {
        let mut sched = SCHED.lock();
        let Schedule { slots, queues } = &mut *sched;
        let index = queues
            .allocate_with_quantum(cpu, migratable, priority, quantum)
            .map_err(|_| "kernel thread limit reached")?;
        if index == slots.len() {
            slots.push(Slot::new());
        }
        slots[index].saved_rsp.store(saved, Ordering::SeqCst);
        index
    };
    if cpu != here {
        // The target may be parked in `hlt`; the IPI is what makes the new
        // thread start now instead of at its next periodic tick.
        crate::smp::wake(cpu)?;
        WAKES_SENT.fetch_add(1, Ordering::SeqCst);
    }
    Ok(index)
}

/// Timer interrupt entry on the bootstrap processor.
pub(crate) fn on_timer(frame: *mut trap::TrapFrame) -> u64 {
    TICKS.fetch_add(1, Ordering::SeqCst);
    let cpu = crate::smp::current_index();
    // Once user processes exist they own preemption on the bootstrap processor;
    // kernel threads keep running only as the session's own thread.
    if cpu == crate::smp::bsp_index() && crate::proc::active() {
        return crate::proc::preempt(frame);
    }
    dispatch(cpu, frame)
}

/// Timer interrupt entry on an application processor.
pub fn on_ap_timer(frame: *mut trap::TrapFrame) -> u64 {
    dispatch(crate::smp::current_index(), frame)
}

/// Cross-processor wake: the local queue received a thread.
pub fn on_wake(frame: *mut trap::TrapFrame) -> u64 {
    WAKES_TAKEN.fetch_add(1, Ordering::SeqCst);
    dispatch(crate::smp::current_index(), frame)
}

/// Saves the interrupted context, asks the policy for the next thread, and
/// returns the RSP the assembly resumes from.
///
/// The dispatch outcome is also recorded as slice evidence: a `Keep` while a
/// thread of the same level waits is a tick inside its quantum, and a `Switch`
/// to that level once the quantum is spent is the rotation it was meant to
/// force. Threads with the default zero quantum never enter either counter, so
/// the record stays attributable to the time-slice self-test.
fn dispatch(cpu: usize, frame: *mut trap::TrapFrame) -> u64 {
    let frame_address = frame as u64;
    let mut sched = SCHED.lock();
    let Schedule { slots, queues } = &mut *sched;
    let outgoing = queues.running_on(cpu);
    let slice = outgoing.and_then(|index| queues.quantum(index)).unwrap_or(0);
    let rival = slice > 0
        && outgoing.map_or(false, |index| {
            queues.waiting_with_priority(cpu, queues.priority(index).unwrap_or(0)) > 0
        });
    if let Some(current) = outgoing {
        if let Some(slot) = slots.get(current) {
            slot.ticks.fetch_add(1, Ordering::SeqCst);
            slot.saved_rsp.store(frame_address, Ordering::SeqCst);
        }
    }
    let decision = queues.dispatch(cpu);
    if rival {
        if let Some(index) = outgoing {
            let used = queues.quantum_used(index).unwrap_or(0);
            match decision {
                Decision::Keep if used < slice => {
                    QUANTUM_KEEPS.fetch_add(1, Ordering::SeqCst);
                }
                Decision::Switch(next)
                    if used >= slice && queues.priority(next) == queues.priority(index) =>
                {
                    QUANTUM_ROTATIONS.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    }
    match decision {
        Decision::Keep => frame_address,
        Decision::Switch(index) => {
            SWITCHES.fetch_add(1, Ordering::SeqCst);
            if let Some(turns) = TURNS.get(index) {
                turns.fetch_add(1, Ordering::SeqCst);
            }
            slots
                .get(index)
                .map_or(frame_address, |slot| slot.saved_rsp.load(Ordering::SeqCst))
        }
    }
}

/// Queues one low- and one high-priority thread on the calling processor.
///
/// They run only after preemption is enabled. Each records the order it first
/// ran in and then retires itself, so the higher priority cannot starve the boot
/// thread and the lower one still gets its turn.
pub fn priority_selftest_start() -> Result<(), &'static str> {
    let low = priority_stack()?;
    let high = priority_stack()?;
    spawn_thread(priority_low_thread, low, None, false, PRIORITY_SELFTEST_LOW, 0)?;
    spawn_thread(
        priority_high_thread,
        high,
        None,
        false,
        PRIORITY_SELFTEST_HIGH,
        0,
    )?;
    Ok(())
}

/// Queues two equal-priority threads that share a dispatch slice.
///
/// Each keeps the processor for [`QUANTUM_TICKS`] dispatches before the other
/// runs, records how many switch-ins it needed, and retires once it has had
/// [`QUANTUM_TURNS`] of them. The dispatch counters above then show both halves
/// of the slice: ticks that kept a thread, and the rotation that ended it.
pub fn quantum_selftest_start() -> Result<(), &'static str> {
    QUANTUM_BASE_KEEPS.store(QUANTUM_KEEPS.load(Ordering::SeqCst), Ordering::SeqCst);
    QUANTUM_BASE_ROTATIONS.store(QUANTUM_ROTATIONS.load(Ordering::SeqCst), Ordering::SeqCst);
    for _ in 0..QUANTUM_THREADS {
        let stack = priority_stack()?;
        spawn_thread(
            quantum_thread,
            stack,
            None,
            false,
            PRIORITY_QUANTUM,
            QUANTUM_TICKS,
        )?;
    }
    Ok(())
}

extern "C" fn quantum_thread() -> ! {
    let ordinal = QUANTUM_STARTED.fetch_add(1, Ordering::SeqCst) as usize;
    let index = match running_thread() {
        Some(index) => index,
        None => park(),
    };
    // Spin instead of yielding: the point of the test is that the timer, not the
    // thread, ends the slice and hands the CPU to its equal-priority sibling.
    while turn_count(index) < QUANTUM_TURNS {
        core::hint::spin_loop();
    }
    if let Some(slot) = QUANTUM_SEEN.get(ordinal) {
        slot.store(turn_count(index), Ordering::SeqCst);
    }
    let _ = retire_current();
    park()
}

fn running_thread() -> Option<usize> {
    let sched = SCHED.lock();
    sched.queues.running_on(crate::smp::current_index())
}

fn turn_count(index: usize) -> u64 {
    TURNS.get(index).map_or(0, |turns| turns.load(Ordering::SeqCst))
}

fn priority_stack() -> Result<&'static mut [u8], &'static str> {
    // SAFETY: `PriorityStack` is plain zeroable bytes with 16-byte alignment,
    // and the block is leaked for the lifetime of the thread that runs on it.
    let pointer = unsafe { alloc_zeroed(Layout::new::<PriorityStack>()) as *mut PriorityStack };
    if pointer.is_null() {
        return Err("cannot allocate a priority self-test stack");
    }
    // SAFETY: the allocation holds `size_of::<PriorityStack>()` bytes.
    Ok(unsafe { &mut (*pointer).0 })
}

extern "C" fn priority_high_thread() -> ! {
    let place = PRIORITY_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    PRIORITY_HIGH_AT.store(place, Ordering::SeqCst);
    PRIORITY_RAN.fetch_add(1, Ordering::SeqCst);
    // A higher-priority thread that kept running would never let the boot thread
    // resume, so it proves its point once and leaves the queue.
    let _ = retire_current();
    park()
}

extern "C" fn priority_low_thread() -> ! {
    let place = PRIORITY_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    PRIORITY_LOW_AT.store(place, Ordering::SeqCst);
    PRIORITY_RAN.fetch_add(1, Ordering::SeqCst);
    let _ = retire_current();
    park()
}

fn retire_current() -> Result<(), &'static str> {
    let cpu = crate::smp::current_index();
    let mut sched = SCHED.lock();
    let Schedule { queues, .. } = &mut *sched;
    let thread = queues
        .running_on(cpu)
        .ok_or("no thread is running on this processor")?;
    queues
        .retire(thread)
        .map_err(|_| "cannot retire the running thread")
}

fn park() -> ! {
    loop {
        // SAFETY: Parked until the timer hands this processor another thread.
        unsafe {
            asm!("hlt", options(nomem, nostack));
        }
    }
}

/// Prints and checks the priority self-test record.
pub fn priority_report(serial: &mut SerialPort) -> Result<(), &'static str> {
    let high_at = PRIORITY_HIGH_AT.load(Ordering::SeqCst);
    let low_at = PRIORITY_LOW_AT.load(Ordering::SeqCst);
    let ran = PRIORITY_RAN.load(Ordering::SeqCst);
    let first = if high_at != 0 && (low_at == 0 || high_at < low_at) {
        "high"
    } else {
        "low"
    };
    let _ = writeln!(
        serial,
        "VANTHEOR sched: priority high={PRIORITY_SELFTEST_HIGH} low={PRIORITY_SELFTEST_LOW} first={first} high_at={high_at} low_at={low_at} ran={ran}"
    );
    if ran < 2 || high_at == 0 || low_at == 0 {
        return Err("a priority self-test thread never ran");
    }
    if high_at >= low_at {
        return Err("the higher-priority thread did not run first");
    }
    Ok(())
}

/// Prints and checks the time-slice self-test record.
///
/// Both threads must have been switched in [`QUANTUM_TURNS`] times, at least one
/// dispatch must have kept a thread inside its slice while its sibling waited,
/// and at least one must have rotated exactly because the slice was spent.
pub fn quantum_report(serial: &mut SerialPort) -> Result<(), &'static str> {
    let first = QUANTUM_SEEN[0].load(Ordering::SeqCst);
    let second = QUANTUM_SEEN[1].load(Ordering::SeqCst);
    let keeps = QUANTUM_KEEPS
        .load(Ordering::SeqCst)
        .saturating_sub(QUANTUM_BASE_KEEPS.load(Ordering::SeqCst));
    let rotations = QUANTUM_ROTATIONS
        .load(Ordering::SeqCst)
        .saturating_sub(QUANTUM_BASE_ROTATIONS.load(Ordering::SeqCst));
    let _ = writeln!(
        serial,
        "VANTHEOR sched: quantum slice={QUANTUM_TICKS} threads={QUANTUM_THREADS} turns={first},{second} keeps={keeps} rotations={rotations}"
    );
    if first < QUANTUM_TURNS || second < QUANTUM_TURNS {
        return Err("a time-slice thread never got its turns");
    }
    if keeps == 0 {
        return Err("a thread never kept the processor inside its slice");
    }
    if rotations == 0 {
        return Err("no thread rotated after its slice expired");
    }
    Ok(())
}

/// Prints and checks the per-processor dispatch record.
///
/// A processor that never dispatched means the machine is not really scheduling
/// on it, and on a machine with idle processors a zero migration count means the
/// balancer never moved work, so both are reported as boot errors.
pub fn report(serial: &mut SerialPort) -> Result<(), &'static str> {
    let sched = SCHED.lock();
    let cpus = crate::smp::online_count();
    let mut missing = 0usize;
    let mut first = true;
    let _ = write!(serial, "VANTHEOR sched: queues cpus={cpus} dispatched=");
    for cpu in 0..MAX_CPUS {
        if !crate::smp::is_online(cpu) {
            continue;
        }
        let count = sched.queues.dispatched(cpu);
        if first {
            first = false;
        } else {
            let _ = write!(serial, ",");
        }
        let _ = write!(serial, "{cpu}:{count}");
        if count == 0 {
            missing += 1;
        }
    }
    let (migrations, steals, pinned) = (
        sched.queues.migrations(),
        sched.queues.steals(),
        sched.queues.pinned_count(),
    );
    let _ = writeln!(
        serial,
        " migrated={migrations} steals={steals} pinned={pinned}"
    );
    let sent = WAKES_SENT.load(Ordering::SeqCst);
    let taken = WAKES_TAKEN.load(Ordering::SeqCst);
    let _ = writeln!(serial, "VANTHEOR sched: wake ipi sent={sent} received={taken}");
    drop(sched);

    if missing != 0 {
        return Err("a processor never dispatched a kernel thread");
    }
    if cpus >= 3 && migrations == 0 {
        return Err("no kernel thread migrated between processors");
    }
    if taken > sent {
        return Err("more wake IPIs were taken than sent");
    }
    if cpus >= 2 && sent == 0 {
        return Err("a processor was never woken for a new thread");
    }
    Ok(())
}

pub fn timer_ticks() -> u64 {
    TICKS.load(Ordering::SeqCst)
}

pub fn switches() -> u64 {
    SWITCHES.load(Ordering::SeqCst)
}

/// Number of threads the scheduler can run, including the boot thread.
pub fn threads() -> usize {
    SCHED.lock().queues.ready_count()
}

pub fn thread_ticks(index: usize) -> u64 {
    SCHED
        .lock()
        .slots
        .get(index)
        .map_or(0, |slot| slot.ticks.load(Ordering::SeqCst))
}
