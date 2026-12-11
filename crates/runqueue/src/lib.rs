#![no_std]

//! Per-processor run queues and the policy that decides what runs next.
//!
//! Every thread belongs to exactly one processor's run queue. A processor
//! dispatches only what its own queue holds; an idle processor may take a
//! waiting thread from a queue that has more than one runnable thread, which is
//! the load-balancing half of the policy. Threads flagged as pinned never move:
//! the boot thread and the IPC thread stay on the bootstrap processor because
//! device bring-up and the console are ordered.
//!
//! Scope: this crate owns scheduling decisions and the counters that prove them,
//! not execution. The caller keeps each thread's saved stack pointer, so a
//! decision of `Keep` means "resume the interrupted context as-is" and
//! `Switch(index)` means "return to the caller's stack for that thread".
//!
//! Policy: a processor always runs the highest-priority thread in its queue and
//! rotates round-robin between threads that share that priority. A higher
//! priority does not carry a timeslice: while such a thread stays runnable it
//! keeps the processor, so a kernel thread that outranks the boot thread must
//! retire itself once its work is done.
//!
//! A thread may also carry a quantum: the number of dispatches it keeps the
//! processor for before threads of its own level take over. The default is
//! zero, which is the plain round-robin above; a positive quantum makes a
//! context switch happen once per slice instead of once per timer tick, and the
//! slice restarts whenever the thread is switched in again — including after a
//! higher priority preempted it.

/// Upper bound on processors this table can describe.
pub const MAX_CPUS: usize = 64;
/// Upper bound on tracked threads.
pub const MAX_THREADS: usize = 64;
/// An idle processor steals only from a queue that holds at least this many
/// waiting threads, so a busy processor is never drained to serve a nudge.
pub const STEAL_THRESHOLD: usize = 2;
/// Dispatches a thread keeps the processor for when no quantum was requested:
/// the thread becomes runnable again on every dispatch, which is round-robin.
pub const DEFAULT_QUANTUM: u8 = 0;

const NONE: u8 = u8::MAX;

/// Why a thread could not be added or selected as current.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// [`MAX_THREADS`] slots are already taken.
    TableFull,
    /// The thread index was never handed out.
    UnknownThread,
    /// The processor index is outside [`MAX_CPUS`].
    UnknownProcessor,
}

/// Outcome of a dispatch decision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    /// Nothing else can run here: resume the interrupted context.
    Keep,
    /// Resume `thread` instead of the interrupted context.
    Switch(usize),
}

/// Run-queue table: who belongs to which processor, who is running, and the
/// counters a boot report asserts on.
pub struct Queues {
    ready: [bool; MAX_THREADS],
    running: [bool; MAX_THREADS],
    migratable: [bool; MAX_THREADS],
    priority: [u8; MAX_THREADS],
    quantum: [u8; MAX_THREADS],
    used: [u8; MAX_THREADS],
    owner: [u8; MAX_THREADS],
    count: usize,
    current: [u8; MAX_CPUS],
    cursor: [usize; MAX_CPUS],
    dispatched: [u64; MAX_CPUS],
    migrations: u64,
    steals: u64,
}

impl Default for Queues {
    fn default() -> Self {
        Self::new()
    }
}

impl Queues {
    /// Empty table: no threads, every processor idle.
    pub const fn new() -> Self {
        Self {
            ready: [false; MAX_THREADS],
            running: [false; MAX_THREADS],
            migratable: [false; MAX_THREADS],
            priority: [0; MAX_THREADS],
            quantum: [DEFAULT_QUANTUM; MAX_THREADS],
            used: [0; MAX_THREADS],
            owner: [0; MAX_THREADS],
            count: 0,
            current: [NONE; MAX_CPUS],
            cursor: [0; MAX_CPUS],
            dispatched: [0; MAX_CPUS],
            migrations: 0,
            steals: 0,
        }
    }

    /// Slots the table has handed out, including ones whose thread is gone.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Threads that exist and may be run.
    pub fn ready_count(&self) -> usize {
        self.ready[..self.count].iter().filter(|slot| **slot).count()
    }

    /// Threads that may never leave their processor.
    pub fn pinned_count(&self) -> usize {
        (0..self.count)
            .filter(|index| self.ready[*index] && !self.migratable[*index])
            .count()
    }

    /// Threads waiting for `cpu`, excluding the one it is running.
    pub fn queued_on(&self, cpu: usize) -> usize {
        (0..self.count)
            .filter(|index| {
                self.ready[*index]
                    && !self.running[*index]
                    && usize::from(self.owner[*index]) == cpu
            })
            .count()
    }

    /// Thread `cpu` is executing, if any.
    pub fn running_on(&self, cpu: usize) -> Option<usize> {
        if cpu >= MAX_CPUS {
            return None;
        }
        match self.current[cpu] {
            NONE => None,
            index => Some(usize::from(index)),
        }
    }

    /// Processor that owns `thread`.
    pub fn owner(&self, thread: usize) -> Option<usize> {
        (thread < self.count).then(|| usize::from(self.owner[thread]))
    }

    /// Whether `thread` is allowed to move between processors.
    pub fn is_migratable(&self, thread: usize) -> bool {
        thread < self.count && self.migratable[thread]
    }

    /// Scheduling priority of `thread`; larger numbers run first.
    pub fn priority(&self, thread: usize) -> Option<u8> {
        (thread < self.count).then(|| self.priority[thread])
    }

    /// Dispatches `thread` keeps the processor for before its level rotates.
    pub fn quantum(&self, thread: usize) -> Option<u8> {
        (thread < self.count).then(|| self.quantum[thread])
    }

    /// Dispatches `thread` already took out of its current slice.
    pub fn quantum_used(&self, thread: usize) -> Option<u8> {
        (thread < self.count).then(|| self.used[thread])
    }

    /// Waiting threads on `cpu` at exactly `priority`.
    ///
    /// A slice only means something when a thread of the same level waits, so
    /// this count is what makes a "kept the processor" dispatch observable.
    pub fn waiting_with_priority(&self, cpu: usize, priority: u8) -> usize {
        (0..self.count)
            .filter(|index| {
                self.ready[*index]
                    && !self.running[*index]
                    && usize::from(self.owner[*index]) == cpu
                    && self.priority[*index] == priority
            })
            .count()
    }

    /// Sets the slice of `thread`; zero restores dispatch-per-tick rotation.
    pub fn set_quantum(&mut self, thread: usize, quantum: u8) -> Result<(), Error> {
        if thread >= self.count || !self.ready[thread] {
            return Err(Error::UnknownThread);
        }
        self.quantum[thread] = quantum;
        self.used[thread] = 0;
        Ok(())
    }

    /// How often `cpu` switched to a thread from its own queue.
    pub fn dispatched(&self, cpu: usize) -> u64 {
        if cpu >= MAX_CPUS {
            return 0;
        }
        self.dispatched[cpu]
    }

    /// Threads that changed processor.
    pub fn migrations(&self) -> u64 {
        self.migrations
    }

    /// Steal operations, a subset of [`Queues::migrations`].
    pub fn steals(&self) -> u64 {
        self.steals
    }

    /// Adds a thread to `cpu`'s queue at the base priority.
    pub fn allocate(&mut self, cpu: usize, migratable: bool) -> Result<usize, Error> {
        self.allocate_with_priority(cpu, migratable, 0)
    }

    /// Adds a thread to `cpu`'s queue at `priority`; larger numbers run first.
    pub fn allocate_with_priority(
        &mut self,
        cpu: usize,
        migratable: bool,
        priority: u8,
    ) -> Result<usize, Error> {
        self.allocate_with_quantum(cpu, migratable, priority, DEFAULT_QUANTUM)
    }

    /// Adds a thread to `cpu`'s queue with a priority and a dispatch slice.
    pub fn allocate_with_quantum(
        &mut self,
        cpu: usize,
        migratable: bool,
        priority: u8,
        quantum: u8,
    ) -> Result<usize, Error> {
        if cpu >= MAX_CPUS {
            return Err(Error::UnknownProcessor);
        }
        let index = match (0..self.count).find(|index| !self.ready[*index]) {
            Some(index) => index,
            None => {
                if self.count >= MAX_THREADS {
                    return Err(Error::TableFull);
                }
                self.count += 1;
                self.count - 1
            }
        };
        self.ready[index] = true;
        self.running[index] = false;
        self.migratable[index] = migratable;
        self.priority[index] = priority;
        self.quantum[index] = quantum;
        self.used[index] = 0;
        self.owner[index] = cpu as u8;
        Ok(index)
    }

    /// Removes `thread` from its queue for good.
    ///
    /// A thread that has finished its work retires itself instead of spinning,
    /// otherwise a higher-priority thread would keep the processor forever. The
    /// slot becomes reusable; the retired thread is never resumed.
    pub fn retire(&mut self, thread: usize) -> Result<(), Error> {
        if thread >= self.count || !self.ready[thread] {
            return Err(Error::UnknownThread);
        }
        self.ready[thread] = false;
        self.running[thread] = false;
        self.used[thread] = 0;
        let cpu = usize::from(self.owner[thread]);
        if cpu < MAX_CPUS && self.current[cpu] == thread as u8 {
            self.current[cpu] = NONE;
        }
        Ok(())
    }

    /// Marks `thread` as the one `cpu` is executing, or `None` for idle.
    pub fn set_current(&mut self, cpu: usize, thread: Option<usize>) -> Result<(), Error> {
        if cpu >= MAX_CPUS {
            return Err(Error::UnknownProcessor);
        }
        if let Some(index) = thread {
            if index >= self.count || !self.ready[index] {
                return Err(Error::UnknownThread);
            }
        }
        if let Some(previous) = self.running_on(cpu) {
            self.running[previous] = false;
        }
        match thread {
            Some(index) => {
                self.owner[index] = cpu as u8;
                self.current[cpu] = index as u8;
                self.running[index] = true;
                self.used[index] = 0;
            }
            None => self.current[cpu] = NONE,
        }
        Ok(())
    }

    /// Decides what `cpu` runs next after being preempted.
    ///
    /// The currently running thread becomes runnable again, the next runnable
    /// thread in round-robin order is chosen, and only when this processor has
    /// nothing waiting does it try to steal from a busier one.
    pub fn dispatch(&mut self, cpu: usize) -> Decision {
        if cpu >= MAX_CPUS {
            return Decision::Keep;
        }
        let current = self.running_on(cpu);
        if let Some(index) = current {
            self.running[index] = false;
            self.used[index] = self.used[index].saturating_add(1);
        }
        match self.pick(cpu, current) {
            Some(index) if Some(index) == current => {
                self.running[index] = true;
                Decision::Keep
            }
            Some(index) => self.activate(cpu, index),
            None => match self.steal(cpu) {
                Some(index) => self.activate(cpu, index),
                None => {
                    match current {
                        Some(index) => self.running[index] = true,
                        None => self.current[cpu] = NONE,
                    }
                    Decision::Keep
                }
            },
        }
    }

    /// Takes one waiting thread from the busiest other processor.
    ///
    /// A victim qualifies only when it holds at least [`STEAL_THRESHOLD`]
    /// waiting threads, and only a migratable thread of that queue is taken. A
    /// higher priority wins over a longer queue, so an idle processor first
    /// helps with the most urgent work; within one level the newest thread is
    /// preferred so whole batches of freshly spawned threads spread out before
    /// older work moves.
    pub fn steal(&mut self, cpu: usize) -> Option<usize> {
        if cpu >= MAX_CPUS {
            return None;
        }
        let mut victim: Option<(u8, usize, usize)> = None;
        for candidate in 0..MAX_CPUS {
            if candidate == cpu {
                continue;
            }
            let mut queued = 0usize;
            let mut pick = None;
            for index in 0..self.count {
                if !self.ready[index] || self.running[index] {
                    continue;
                }
                if usize::from(self.owner[index]) != candidate {
                    continue;
                }
                queued += 1;
                if !self.migratable[index] {
                    continue;
                }
                match pick {
                    None => pick = Some(index),
                    Some(chosen) if self.priority[index] >= self.priority[chosen] => {
                        pick = Some(index);
                    }
                    Some(_) => {}
                }
            }
            if queued < STEAL_THRESHOLD {
                continue;
            }
            let Some(index) = pick else {
                continue;
            };
            let priority = self.priority[index];
            let better = match victim {
                None => true,
                Some((best_priority, best_queued, _)) => {
                    priority > best_priority
                        || (priority == best_priority && queued > best_queued)
                }
            };
            if better {
                victim = Some((priority, queued, index));
            }
        }
        let (_, _, index) = victim?;
        self.owner[index] = cpu as u8;
        self.migrations += 1;
        self.steals += 1;
        Some(index)
    }

    /// Priority scan of `cpu`'s queue: only threads of the highest priority
    /// level are candidates, and within that level the scan rotates round-robin
    /// while preferring a thread other than the one just interrupted.
    fn pick(&mut self, cpu: usize, current: Option<usize>) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let mut level: Option<u8> = None;
        for index in 0..self.count {
            if !self.ready[index] || self.running[index] {
                continue;
            }
            if usize::from(self.owner[index]) != cpu {
                continue;
            }
            if level.is_none_or(|best| self.priority[index] > best) {
                level = Some(self.priority[index]);
            }
        }
        let level = level?;
        // A thread that still owns part of its slice keeps the processor; only
        // once the slice is spent does the rotation below take it away.
        if let Some(index) = current {
            if self.priority[index] == level
                && usize::from(self.owner[index]) == cpu
                && self.used[index] < self.quantum[index]
            {
                self.cursor[cpu] = index;
                return Some(index);
            }
        }
        let mut fallback = None;
        for step in 1..=self.count {
            let index = (self.cursor[cpu] + step) % self.count;
            if !self.ready[index] || self.running[index] {
                continue;
            }
            if usize::from(self.owner[index]) != cpu {
                continue;
            }
            if self.priority[index] != level {
                continue;
            }
            if Some(index) == current {
                fallback = Some(index);
                continue;
            }
            self.cursor[cpu] = index;
            return Some(index);
        }
        if let Some(index) = fallback {
            self.cursor[cpu] = index;
        }
        fallback
    }

    fn activate(&mut self, cpu: usize, index: usize) -> Decision {
        self.current[cpu] = index as u8;
        self.running[index] = true;
        self.used[index] = 0;
        self.dispatched[cpu] += 1;
        Decision::Switch(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table with one running thread per requested processor.
    fn booted(cpus: usize) -> Queues {
        let mut queues = Queues::new();
        for cpu in 0..cpus {
            let index = queues.allocate(cpu, false).unwrap();
            queues.set_current(cpu, Some(index)).unwrap();
        }
        queues
    }

    #[test]
    fn an_empty_table_keeps_the_processor() {
        let mut queues = Queues::new();
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.dispatched(0), 0);
        assert_eq!(queues.ready_count(), 0);
    }

    #[test]
    fn the_first_thread_switch_is_a_switch() {
        let mut queues = Queues::new();
        let first = queues.allocate(0, true).unwrap();
        assert_eq!(queues.dispatch(0), Decision::Switch(first));
        assert_eq!(queues.running_on(0), Some(first));
        assert_eq!(queues.dispatched(0), 1);
    }

    #[test]
    fn round_robin_alternates_between_ready_threads() {
        let mut queues = booted(1);
        let second = queues.allocate(0, true).unwrap();
        let third = queues.allocate(0, true).unwrap();
        // The interrupted boot thread rejoins the rotation behind the queue.
        let order = [
            queues.dispatch(0),
            queues.dispatch(0),
            queues.dispatch(0),
            queues.dispatch(0),
            queues.dispatch(0),
        ];
        assert_eq!(order, [
            Decision::Switch(second),
            Decision::Switch(third),
            Decision::Switch(0),
            Decision::Switch(second),
            Decision::Switch(third),
        ]);
    }

    #[test]
    fn the_only_thread_keeps_the_processor_without_a_switch() {
        let mut queues = booted(1);
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.dispatched(0), 0);
        assert_eq!(queues.running_on(0), Some(0));
    }

    #[test]
    fn an_idle_processor_needs_two_waiting_threads_to_steal() {
        let mut queues = booted(1);
        let only = queues.allocate(0, true).unwrap();
        assert_eq!(queues.dispatch(1), Decision::Keep);
        assert_eq!(queues.owner(only), Some(0));
        assert_eq!(queues.migrations(), 0);

        // A second waiting thread makes the queue worth stealing from.
        let second = queues.allocate(0, true).unwrap();
        assert_eq!(queues.dispatch(1), Decision::Switch(second));
        assert_eq!(queues.owner(second), Some(1));
        assert_eq!(queues.migrations(), 1);
        assert_eq!(queues.steals(), 1);
        assert_eq!(queues.queued_on(0), 1);
    }

    #[test]
    fn a_pinned_thread_never_moves() {
        let mut queues = booted(1);
        let pinned = queues.allocate(0, false).unwrap();
        assert_eq!(queues.dispatch(1), Decision::Keep);
        assert_eq!(queues.owner(pinned), Some(0));
        assert_eq!(queues.migrations(), 0);
    }

    #[test]
    fn stealing_prefers_the_newest_migratable_thread() {
        let mut queues = booted(1);
        let _older = queues.allocate(0, true).unwrap();
        let newest = queues.allocate(0, true).unwrap();
        assert_eq!(queues.dispatch(2), Decision::Switch(newest));
        assert_eq!(queues.owner(newest), Some(2));
    }

    #[test]
    fn dispatch_counts_stay_per_processor() {
        let mut queues = booted(2);
        queues.allocate(0, true).unwrap();
        queues.allocate(1, true).unwrap();
        queues.dispatch(0);
        queues.dispatch(1);
        queues.dispatch(1);
        assert_eq!(queues.dispatched(0), 1);
        assert_eq!(queues.dispatched(1), 2);
    }

    #[test]
    fn a_thread_placed_on_another_queue_runs_there() {
        let mut queues = booted(2);
        let remote = queues.allocate(1, true).unwrap();
        assert_eq!(queues.running_on(1), Some(1));
        assert_eq!(queues.dispatch(1), Decision::Switch(remote));
        assert_eq!(queues.running_on(1), Some(remote));
        // The bootstrap processor never runs a thread that is not in its queue.
        assert_eq!(queues.dispatch(0), Decision::Keep);
    }

    #[test]
    fn invalid_indices_and_an_exhausted_table_are_refused() {
        let mut queues = Queues::new();
        assert_eq!(queues.allocate(MAX_CPUS, true), Err(Error::UnknownProcessor));
        assert_eq!(queues.set_current(MAX_CPUS, None), Err(Error::UnknownProcessor));
        assert_eq!(queues.dispatch(MAX_CPUS), Decision::Keep);
        assert_eq!(queues.steal(MAX_CPUS), None);
        for _ in 0..MAX_THREADS {
            queues.allocate(0, true).unwrap();
        }
        assert_eq!(queues.allocate(0, true), Err(Error::TableFull));
        assert_eq!(queues.set_current(0, Some(MAX_THREADS)), Err(Error::UnknownThread));
        assert_eq!(queues.ready_count(), MAX_THREADS);
    }

    #[test]
    fn a_higher_priority_thread_preempts_the_round_robin() {
        let mut queues = booted(1);
        let low = queues.allocate_with_priority(0, true, 1).unwrap();
        let high = queues.allocate_with_priority(0, true, 3).unwrap();
        assert_eq!(queues.dispatch(0), Decision::Switch(high));
        // With the higher thread still runnable the lower one never gets the CPU.
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.running_on(0), Some(high));
        assert_ne!(queues.running_on(0), Some(low));
    }

    #[test]
    fn a_lower_priority_thread_runs_once_the_higher_one_retires() {
        let mut queues = booted(1);
        let low = queues.allocate_with_priority(0, true, 1).unwrap();
        let high = queues.allocate_with_priority(0, true, 5).unwrap();
        assert_eq!(queues.dispatch(0), Decision::Switch(high));
        queues.retire(high).unwrap();
        assert_eq!(queues.priority(high), Some(5));
        assert_eq!(queues.dispatch(0), Decision::Switch(low));
        assert_eq!(queues.retire(high), Err(Error::UnknownThread));
    }

    #[test]
    fn a_priority_level_shares_the_cpu_round_robin() {
        let mut queues = booted(1);
        let first = queues.allocate_with_priority(0, true, 2).unwrap();
        let second = queues.allocate_with_priority(0, true, 2).unwrap();
        let low = queues.allocate_with_priority(0, true, 1).unwrap();
        let order = [
            queues.dispatch(0),
            queues.dispatch(0),
            queues.dispatch(0),
            queues.dispatch(0),
        ];
        assert_eq!(order, [
            Decision::Switch(first),
            Decision::Switch(second),
            Decision::Switch(first),
            Decision::Switch(second),
        ]);
        assert_ne!(queues.running_on(0), Some(low));
    }

    #[test]
    fn stealing_takes_the_highest_priority_migratable_thread() {
        let mut queues = booted(1);
        let low = queues.allocate_with_priority(0, true, 1).unwrap();
        let high = queues.allocate_with_priority(0, true, 4).unwrap();
        // Both are waiting and migratable, so the queue qualifies for a steal.
        assert_eq!(queues.dispatch(1), Decision::Switch(high));
        assert_eq!(queues.owner(high), Some(1));
        assert_eq!(queues.owner(low), Some(0));
        assert_eq!(queues.steals(), 1);
    }

    #[test]
    fn retiring_frees_a_slot_for_a_new_priority() {
        let mut queues = Queues::new();
        let retired = queues.allocate_with_priority(0, true, 7).unwrap();
        queues.retire(retired).unwrap();
        assert_eq!(queues.ready_count(), 0);
        let replaced = queues.allocate_with_priority(0, true, 2).unwrap();
        assert_eq!(replaced, retired);
        assert_eq!(queues.priority(replaced), Some(2));
    }

    #[test]
    fn a_slice_holds_the_thread_until_its_quantum_is_spent() {
        let mut queues = booted(1);
        queues.set_quantum(0, 2).unwrap();
        let second = queues.allocate(0, true).unwrap();
        // Two dispatches of the same thread without a switch, then rotation.
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.quantum_used(0), Some(1));
        assert_eq!(queues.dispatch(0), Decision::Switch(second));
        assert_eq!(queues.quantum_used(second), Some(0));
    }

    #[test]
    fn a_switched_in_thread_starts_a_fresh_slice() {
        let mut queues = booted(1);
        queues.set_quantum(0, 2).unwrap();
        let second = queues.allocate_with_quantum(0, true, 0, 3).unwrap();
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.dispatch(0), Decision::Switch(second));
        // The second thread owns a three-dispatch slice of its own.
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.quantum_used(second), Some(1));
        assert_eq!(queues.dispatch(0), Decision::Keep);
        assert_eq!(queues.dispatch(0), Decision::Switch(0));
        // Returning to the boot thread restarts its slice from zero.
        assert_eq!(queues.quantum_used(0), Some(0));
        assert_eq!(queues.dispatch(0), Decision::Keep);
    }

    #[test]
    fn a_higher_priority_preemption_restarts_the_lower_slice() {
        let mut queues = booted(1);
        queues.set_quantum(0, 4).unwrap();
        let low = queues.allocate_with_quantum(0, true, 1, 4).unwrap();
        let high = queues.allocate_with_priority(0, true, 2).unwrap();
        assert_eq!(queues.dispatch(0), Decision::Switch(high));
        queues.retire(high).unwrap();
        assert_eq!(queues.dispatch(0), Decision::Switch(low));
        assert_eq!(queues.quantum_used(low), Some(0));
        assert_eq!(queues.dispatch(0), Decision::Keep);
    }

    #[test]
    fn a_zero_quantum_keeps_the_dispatch_per_tick_rotation() {
        let mut queues = booted(1);
        let second = queues.allocate_with_quantum(0, true, 0, DEFAULT_QUANTUM).unwrap();
        assert_eq!(queues.quantum(second), Some(0));
        assert_eq!(queues.dispatch(0), Decision::Switch(second));
        assert_eq!(queues.dispatch(0), Decision::Switch(0));
    }

    #[test]
    fn quantum_accessors_reject_unknown_threads() {
        let mut queues = Queues::new();
        assert_eq!(queues.quantum(0), None);
        assert_eq!(queues.quantum_used(0), None);
        assert_eq!(queues.set_quantum(0, 2), Err(Error::UnknownThread));
        let index = queues.allocate_with_quantum(0, true, 1, 5).unwrap();
        assert_eq!(queues.quantum(index), Some(5));
        assert_eq!(queues.quantum_used(index), Some(0));
        queues.retire(index).unwrap();
        assert_eq!(queues.set_quantum(index, 2), Err(Error::UnknownThread));
    }

    #[test]
    fn waiting_with_priority_counts_only_that_level() {
        let mut queues = booted(1);
        queues.allocate_with_priority(0, true, 2).unwrap();
        queues.allocate_with_priority(0, true, 2).unwrap();
        queues.allocate_with_priority(0, true, 3).unwrap();
        assert_eq!(queues.waiting_with_priority(0, 2), 2);
        assert_eq!(queues.waiting_with_priority(0, 3), 1);
        assert_eq!(queues.waiting_with_priority(0, 9), 0);
        assert_eq!(queues.waiting_with_priority(1, 2), 0);
    }
}
