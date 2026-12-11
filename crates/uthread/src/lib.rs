#![no_std]

//! User threads of the Linux compatibility layer.
//!
//! The table owns what a thread *is* — its id, its register state, its thread
//! pointer, the word `CLONE_CHILD_CLEARTID` registered, and whether it may run,
//! is parked on a futex address, or is gone — and the round-robin order the
//! next runnable thread is chosen in. It does not execute anything: the caller
//! decides when a switch is safe (the compatibility layer only switches on a
//! `syscall` boundary), owns the user stacks, and performs the hardware side of
//! the switch (`IA32_FS_BASE`, `sysret`).
//!
//! A [`Context`] is exactly the register frame the compat stub rebuilt on entry,
//! so switching threads is "store the live frame, load another one". A blocked
//! thread therefore costs no kernel stack: its frame is parked in this table and
//! the kernel stack above it is scratch space from the moment it parks.
//!
//! Scope: threads that share one address space, which is what `clone` with
//! `CLONE_VM` asks for. There are no priorities, no processor affinity, no
//! signals and no timeout; `FUTEX_WAIT` without a timeout parks until a wake.
//! A thread that parks while nothing else can run is a deadlock, and the caller
//! is told so instead of being left waiting forever.

/// Threads one process may hold at once.
pub const MAX_THREADS: usize = 16;
/// Id of the first thread of a process.
pub const MAIN_TID: u64 = 1;

/// The registers a thread resumes with.
///
/// The field order and the syscall argument slots match the frame the
/// compatibility stub pushes, so a caller can copy one into the other without a
/// translation table.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Context {
    /// `rax`: the value the syscall reports when the thread resumes.
    pub result: u64,
    /// `rdi`.
    pub a0: u64,
    /// `rsi`.
    pub a1: u64,
    /// `rdx`.
    pub a2: u64,
    /// `r10`.
    pub a3: u64,
    /// `r8`.
    pub a4: u64,
    /// `r9`.
    pub a5: u64,
    /// Return address in user space.
    pub rip: u64,
    /// Returned flags register.
    pub rflags: u64,
    /// User stack pointer.
    pub rsp: u64,
    /// Callee-saved register `rbx`; a switch must carry it or the resumed thread
    /// continues with another thread's value in it.
    pub rbx: u64,
    /// Callee-saved register `rbp`.
    pub rbp: u64,
    /// Callee-saved register `r12`.
    pub r12: u64,
    /// Callee-saved register `r13`.
    pub r13: u64,
    /// Callee-saved register `r14`.
    pub r14: u64,
    /// Callee-saved register `r15`.
    pub r15: u64,
}

/// Why a thread operation was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// [`MAX_THREADS`] slots are already taken.
    Full,
    /// The index was never handed out, or the thread is already gone.
    UnknownThread,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Free,
    Runnable,
    /// Parked on a futex word at this address.
    Waiting(u64),
    Gone,
}

#[derive(Clone, Copy)]
struct Slot {
    tid: u64,
    state: State,
    context: Context,
    fs_base: u64,
    clear_tid: u64,
}

const SLOT_EMPTY: Slot = Slot {
    tid: 0,
    state: State::Free,
    context: Context {
        result: 0,
        a0: 0,
        a1: 0,
        a2: 0,
        a3: 0,
        a4: 0,
        a5: 0,
        rip: 0,
        rflags: 0,
        rsp: 0,
        rbx: 0,
        rbp: 0,
        r12: 0,
        r13: 0,
        r14: 0,
        r15: 0,
    },
    fs_base: 0,
    clear_tid: 0,
};

/// The thread table of one process.
pub struct Threads {
    slots: [Slot; MAX_THREADS],
    next_tid: u64,
    clones: u64,
    waits: u64,
    wakes: u64,
    exits: u64,
}

impl Default for Threads {
    fn default() -> Self {
        Self::new()
    }
}

impl Threads {
    /// Empty table: the process has not started yet.
    pub const fn new() -> Self {
        Self {
            slots: [SLOT_EMPTY; MAX_THREADS],
            next_tid: MAIN_TID + 1,
            clones: 0,
            waits: 0,
            wakes: 0,
            exits: 0,
        }
    }

    /// Clears the table and installs the process's first thread as running.
    ///
    /// The first thread has no live frame yet: its context is stored the first
    /// time it blocks, so `context` only describes where it resumes from then on.
    pub fn reset(&mut self, context: Context) -> usize {
        self.slots = [SLOT_EMPTY; MAX_THREADS];
        self.next_tid = MAIN_TID + 1;
        self.clones = 0;
        self.waits = 0;
        self.wakes = 0;
        self.exits = 0;
        self.slots[0] = Slot {
            tid: MAIN_TID,
            state: State::Runnable,
            context,
            fs_base: 0,
            clear_tid: 0,
        };
        0
    }

    /// Adds a runnable thread that shares the caller's address space.
    ///
    /// `context` is the frame the thread resumes with and `fs_base` the thread
    /// pointer `clone` installed, so a new thread starts in user space with its
    /// own `%fs` the first time the caller resumes it.
    pub fn spawn(&mut self, context: Context, fs_base: u64) -> Result<(usize, u64), Error> {
        let index = (0..MAX_THREADS)
            .find(|index| self.slots[*index].state == State::Free)
            .ok_or(Error::Full)?;
        let tid = self.next_tid;
        self.next_tid += 1;
        self.slots[index] = Slot {
            tid,
            state: State::Runnable,
            context,
            fs_base,
            clear_tid: 0,
        };
        self.clones += 1;
        Ok((index, tid))
    }

    /// Id of `index`, or `None` once the slot is unused.
    pub fn tid(&self, index: usize) -> Option<u64> {
        match self.slots.get(index)?.state {
            State::Free => None,
            _ => Some(self.slots[index].tid),
        }
    }

    /// Threads that still exist, whatever their state.
    pub fn live(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| matches!(slot.state, State::Runnable | State::Waiting(_)))
            .count()
    }

    /// Threads parked on a futex word.
    pub fn waiting(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| matches!(slot.state, State::Waiting(_)))
            .count()
    }

    /// Runnable threads other than `index`.
    pub fn runnable_besides(&self, index: usize) -> usize {
        self.slots
            .iter()
            .enumerate()
            .filter(|(slot, entry)| *slot != index && entry.state == State::Runnable)
            .count()
    }

    /// Next runnable thread after `index` in round-robin order.
    ///
    /// Only runnable threads are candidates, so a parked thread is skipped until
    /// a wake moves it back. `index` itself is only answered when it is the last
    /// runnable thread.
    pub fn next_runnable(&self, index: usize) -> Option<usize> {
        if index >= MAX_THREADS {
            return (0..MAX_THREADS).find(|slot| self.slots[*slot].state == State::Runnable);
        }
        (1..=MAX_THREADS)
            .map(|step| (index + step) % MAX_THREADS)
            .find(|slot| self.slots[*slot].state == State::Runnable)
    }

    /// Saved frame of `index`.
    pub fn context(&self, index: usize) -> Option<Context> {
        let slot = self.slots.get(index)?;
        match slot.state {
            State::Free => None,
            _ => Some(slot.context),
        }
    }

    /// Stores the frame a thread must resume with.
    pub fn store_context(&mut self, index: usize, context: Context) -> Result<(), Error> {
        let slot = self.slots.get_mut(index).ok_or(Error::UnknownThread)?;
        if matches!(slot.state, State::Free | State::Gone) {
            return Err(Error::UnknownThread);
        }
        slot.context = context;
        Ok(())
    }

    /// Thread pointer `index` runs with.
    pub fn fs_base(&self, index: usize) -> Option<u64> {
        let slot = self.slots.get(index)?;
        match slot.state {
            State::Free => None,
            _ => Some(slot.fs_base),
        }
    }

    /// Records the word `CLONE_CHILD_CLEARTID` or `set_tid_address` named.
    ///
    /// A thread has exactly one such word; a second registration replaces the
    /// first, which is what the syscalls promise.
    pub fn subscribe_tid(&mut self, index: usize, address: u64) -> Result<(), Error> {
        let slot = self.slots.get_mut(index).ok_or(Error::UnknownThread)?;
        if matches!(slot.state, State::Free | State::Gone) {
            return Err(Error::UnknownThread);
        }
        slot.clear_tid = address;
        Ok(())
    }

    /// Hands back the registered word and forgets it, so it is cleared once.
    pub fn take_clear_tid(&mut self, index: usize) -> Option<u64> {
        let slot = self.slots.get_mut(index)?;
        if slot.clear_tid == 0 {
            return None;
        }
        let address = slot.clear_tid;
        slot.clear_tid = 0;
        Some(address)
    }

    /// Parks `index` on the futex word at `address`.
    ///
    /// The caller already compared the word against the expected value; a parked
    /// thread stays out of the round-robin order until [`Threads::wake`] moves
    /// it back.
    pub fn wait(&mut self, index: usize, address: u64) -> Result<(), Error> {
        let slot = self.slots.get_mut(index).ok_or(Error::UnknownThread)?;
        if slot.state != State::Runnable {
            return Err(Error::UnknownThread);
        }
        slot.state = State::Waiting(address);
        self.waits += 1;
        Ok(())
    }

    /// Moves up to `count` threads parked on `address` back to runnable.
    ///
    /// Answers how many threads it moved, which is what `FUTEX_WAKE` returns.
    pub fn wake(&mut self, address: u64, count: usize) -> usize {
        let mut woken = 0usize;
        for slot in self.slots.iter_mut() {
            if woken == count {
                break;
            }
            if slot.state == State::Waiting(address) {
                slot.state = State::Runnable;
                woken += 1;
            }
        }
        self.wakes += woken as u64;
        woken
    }

    /// Retires `index` and answers the next runnable thread, if the process
    /// still has one.
    ///
    /// `None` means no thread can run any more: every other thread either exited
    /// or is parked on a futex word nobody can wake.
    pub fn exit(&mut self, index: usize) -> Option<usize> {
        let slot = self.slots.get_mut(index)?;
        if matches!(slot.state, State::Free | State::Gone) {
            return None;
        }
        slot.state = State::Gone;
        self.exits += 1;
        self.next_runnable(index)
    }

    /// Retires every live thread, which is what `exit_group` asks for.
    pub fn exit_all(&mut self) {
        for slot in self.slots.iter_mut() {
            if matches!(slot.state, State::Runnable | State::Waiting(_)) {
                slot.state = State::Gone;
                self.exits += 1;
            }
        }
    }

    /// Threads `clone` created since the last reset.
    pub fn clones(&self) -> u64 {
        self.clones
    }

    /// Futex waits that really parked a thread.
    pub fn waits(&self) -> u64 {
        self.waits
    }

    /// Threads a futex wake moved back to runnable.
    pub fn wakes(&self) -> u64 {
        self.wakes
    }

    /// Threads that exited through `exit` or `exit_group`.
    pub fn exits(&self) -> u64 {
        self.exits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(result: u64, rsp: u64) -> Context {
        Context {
            result,
            rip: 0x1000,
            rflags: 0x202,
            rsp,
            ..Context::default()
        }
    }

    #[test]
    fn reset_installs_one_runnable_thread() {
        let mut threads = Threads::new();
        assert_eq!(threads.reset(frame(0, 0x8000)), 0);
        assert_eq!(threads.tid(0), Some(MAIN_TID));
        assert_eq!(threads.live(), 1);
        assert_eq!(threads.next_runnable(0), Some(0));
        assert_eq!(threads.runnable_besides(0), 0);
    }

    #[test]
    fn spawn_hands_out_distinct_tids_and_frames() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (first, first_tid) = threads.spawn(frame(0, 0x9000), 0x4_0000).unwrap();
        let (second, second_tid) = threads.spawn(frame(0, 0xa000), 0x5_0000).unwrap();
        assert_ne!(first, second);
        assert_ne!(first_tid, second_tid);
        assert_eq!(first_tid, MAIN_TID + 1);
        assert_eq!(threads.context(second), Some(frame(0, 0xa000)));
        assert_eq!(threads.fs_base(second), Some(0x5_0000));
        assert_eq!(threads.live(), 3);
        assert_eq!(threads.clones(), 2);
    }

    #[test]
    fn an_exhausted_table_refuses_a_spawn() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        for slot in 1..MAX_THREADS {
            threads.spawn(frame(0, 0x8000 + slot as u64), 0).unwrap();
        }
        assert_eq!(threads.spawn(frame(0, 0), 0), Err(Error::Full));
        assert_eq!(threads.live(), MAX_THREADS);
    }

    #[test]
    fn a_parked_thread_leaves_the_round_robin_until_a_wake() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (sleeper, _) = threads.spawn(frame(0, 0x9000), 0).unwrap();
        assert_eq!(threads.next_runnable(0), Some(sleeper));

        threads.wait(sleeper, 0x42).unwrap();
        assert_eq!(threads.waiting(), 1);
        assert_eq!(threads.waits(), 1);
        // With the sleeper parked the first thread is the only candidate.
        assert_eq!(threads.next_runnable(0), Some(0));
        assert_eq!(threads.runnable_besides(sleeper), 1);

        assert_eq!(threads.wake(0x42, 1), 1);
        assert_eq!(threads.wakes(), 1);
        assert_eq!(threads.next_runnable(0), Some(sleeper));
        // A second wake finds nobody waiting on that word.
        assert_eq!(threads.wake(0x42, 1), 0);
        assert_eq!(threads.wakes(), 1);
    }

    #[test]
    fn a_wake_moves_only_the_threads_waiting_on_its_address() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (first, _) = threads.spawn(frame(0, 0x9000), 0).unwrap();
        let (second, _) = threads.spawn(frame(0, 0xa000), 0).unwrap();
        let (third, _) = threads.spawn(frame(0, 0xb000), 0).unwrap();
        threads.wait(first, 0x10).unwrap();
        threads.wait(second, 0x10).unwrap();
        threads.wait(third, 0x20).unwrap();

        assert_eq!(threads.wake(0x10, 8), 2);
        assert_eq!(threads.waiting(), 1);
        assert_eq!(threads.wake(0x20, 8), 1);
        assert_eq!(threads.waiting(), 0);
    }

    #[test]
    fn a_wake_respects_the_requested_count() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let mut spawned = [0usize; 3];
        for slot in 0..3 {
            spawned[slot] = threads.spawn(frame(0, 0x9000), 0).unwrap().0;
            threads.wait(spawned[slot], 0x30).unwrap();
        }
        assert_eq!(threads.wake(0x30, 2), 2);
        assert_eq!(threads.waiting(), 1);
        assert_eq!(threads.wake(0x30, 2), 1);
        assert_eq!(threads.waiting(), 0);
    }

    #[test]
    fn exit_answers_the_next_runnable_thread_and_the_last_one_ends_it() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (worker, _) = threads.spawn(frame(0, 0x9000), 0).unwrap();
        assert_eq!(threads.exit(0), Some(worker));
        assert_eq!(threads.tid(0), Some(MAIN_TID));
        assert_eq!(threads.live(), 1);
        assert_eq!(threads.exits(), 1);

        // A thread that exited keeps no frame: it can never be resumed.
        assert_eq!(threads.store_context(0, frame(0, 0)), Err(Error::UnknownThread));
        assert_eq!(threads.exit(worker), None);
        assert_eq!(threads.live(), 0);
        assert_eq!(threads.exit(worker), None);
        assert_eq!(threads.exits(), 2);
    }

    #[test]
    fn exit_skips_a_parked_thread_and_finishes_when_none_can_run() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (parked, _) = threads.spawn(frame(0, 0x9000), 0).unwrap();
        threads.wait(parked, 0x50).unwrap();
        assert_eq!(threads.exit(0), None);
        assert_eq!(threads.live(), 1);
        assert_eq!(threads.waiting(), 1);
    }

    #[test]
    fn the_registered_tid_word_is_cleared_once() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (worker, _) = threads.spawn(frame(0, 0x9000), 0).unwrap();
        threads.subscribe_tid(worker, 0x7fff_0000).unwrap();
        assert_eq!(threads.take_clear_tid(worker), Some(0x7fff_0000));
        assert_eq!(threads.take_clear_tid(worker), None);
        assert_eq!(threads.subscribe_tid(worker, 0), Ok(()));
        assert_eq!(threads.take_clear_tid(worker), None);
    }

    #[test]
    fn exit_group_retires_every_live_thread() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        let (first, _) = threads.spawn(frame(0, 0x9000), 0).unwrap();
        let (second, _) = threads.spawn(frame(0, 0xa000), 0).unwrap();
        threads.wait(second, 0x60).unwrap();
        threads.exit_all();
        assert_eq!(threads.live(), 0);
        assert_eq!(threads.exits(), 3);
        assert_eq!(threads.next_runnable(first), None);
        assert!(threads.spawn(frame(0, 0), 0).is_ok());
    }

    #[test]
    fn unknown_threads_are_refused() {
        let mut threads = Threads::new();
        threads.reset(frame(0, 0x8000));
        assert_eq!(threads.tid(MAX_THREADS), None);
        assert_eq!(threads.context(MAX_THREADS), None);
        assert_eq!(threads.fs_base(MAX_THREADS), None);
        assert_eq!(threads.wait(MAX_THREADS, 0), Err(Error::UnknownThread));
        assert_eq!(threads.subscribe_tid(MAX_THREADS, 1), Err(Error::UnknownThread));
        assert_eq!(threads.next_runnable(MAX_THREADS), Some(0));
    }
}
