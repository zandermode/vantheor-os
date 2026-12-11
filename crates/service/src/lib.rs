#![no_std]

//! Dependency-ordered service supervisor for VANTHEOR.
//!
//! A service declares a name, a start priority, whether it starts automatically,
//! and the names of the services it needs. [`Manager::start_all`] then starts the
//! automatic services in dependency order: a service runs only after every
//! dependency is `Running`, services that become ready together go in priority
//! order (registration order on ties), a refused dependency leaves its dependents
//! `Blocked` instead of pretending they started, and a dependency cycle is
//! reported as a failure rather than started in an arbitrary order.
//!
//! Scope: this crate owns ordering and bookkeeping only. It spawns no threads and
//! owns no address spaces; the caller's hook decides what starting a service
//! actually does, and a hook returning `Err` is what marks a service `Failed`.

/// Upper bound on registered services; registration beyond this is refused.
pub const MAX_SERVICES: usize = 16;
/// Upper bound on dependencies per service.
pub const MAX_DEPENDENCIES: usize = 4;

/// Lifecycle state of one registered service.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Registered but not started yet: automatic start still pending, or the
    /// service only starts when something asks for it.
    Registered,
    /// The start hook returned `Ok`.
    Running,
    /// The start hook returned `Err`.
    Failed,
    /// A dependency failed or was blocked, or the dependency chain never
    /// resolved (a cycle).
    Blocked,
}

impl State {
    /// Stable spelling used by boot logs and status reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }
}

/// Why a registration was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// [`MAX_SERVICES`] slots are already taken.
    TableFull,
    /// The name is empty and could never be matched by a dependency.
    EmptyName,
    /// Another service already owns the name.
    Duplicate,
    /// More than [`MAX_DEPENDENCIES`] names were supplied.
    TooManyDependencies,
}

/// Service counts after a start pass.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Counts {
    /// Every registered service, whatever its state.
    pub registered: usize,
    /// Services whose start hook returned `Ok`.
    pub running: usize,
    /// Services whose start hook returned `Err`, or whose dependencies were
    /// missing.
    pub failed: usize,
    /// Services kept from starting because a dependency did not run.
    pub blocked: usize,
}

#[derive(Clone, Copy)]
struct Entry {
    name: &'static str,
    priority: u8,
    autostart: bool,
    dependencies: [Option<&'static str>; MAX_DEPENDENCIES],
    dependency_count: usize,
    state: State,
    starts: u32,
    reason: Option<&'static str>,
}

impl Entry {
    const EMPTY: Self = Self {
        name: "",
        priority: 0,
        autostart: false,
        dependencies: [None; MAX_DEPENDENCIES],
        dependency_count: 0,
        state: State::Registered,
        starts: 0,
        reason: None,
    };
}

/// Fixed-size service table plus the start policy.
pub struct Manager {
    entries: [Entry; MAX_SERVICES],
    count: usize,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

impl Manager {
    pub const fn new() -> Self {
        Self {
            entries: [Entry::EMPTY; MAX_SERVICES],
            count: 0,
        }
    }

    /// Number of registered services.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Registers one service and returns its index, which is also its start
    /// order among equal priorities.
    ///
    /// Dependencies are stored by name rather than by index so a service may be
    /// declared before the service it needs; resolution happens during
    /// [`Self::start_all`], where an unresolvable name fails the dependent.
    pub fn register(
        &mut self,
        name: &'static str,
        priority: u8,
        autostart: bool,
        dependencies: &[&'static str],
    ) -> Result<usize, Error> {
        if name.is_empty() {
            return Err(Error::EmptyName);
        }
        if self.index_of(name).is_some() {
            return Err(Error::Duplicate);
        }
        if dependencies.len() > MAX_DEPENDENCIES {
            return Err(Error::TooManyDependencies);
        }
        if self.count == MAX_SERVICES {
            return Err(Error::TableFull);
        }
        let mut entry = Entry::EMPTY;
        entry.name = name;
        entry.priority = priority;
        entry.autostart = autostart;
        entry.dependency_count = dependencies.len();
        for (slot, dependency) in dependencies.iter().enumerate() {
            entry.dependencies[slot] = Some(*dependency);
        }
        let id = self.count;
        self.entries[id] = entry;
        self.count += 1;
        Ok(id)
    }

    /// Index of a registered service by name.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.entries[..self.count]
            .iter()
            .position(|entry| entry.name == name)
    }

    /// Name of the service registered at `id`.
    pub fn name(&self, id: usize) -> Option<&'static str> {
        self.entries[..self.count].get(id).map(|entry| entry.name)
    }

    /// Current state of the service registered at `id`.
    pub fn state(&self, id: usize) -> Option<State> {
        self.entries[..self.count].get(id).map(|entry| entry.state)
    }

    /// Why the service stopped, when it did.
    pub fn reason(&self, id: usize) -> Option<&'static str> {
        self.entries[..self.count].get(id).and_then(|entry| entry.reason)
    }

    /// How many times the start hook ran for the service at `id`.
    pub fn starts(&self, id: usize) -> Option<u32> {
        self.entries[..self.count].get(id).map(|entry| entry.starts)
    }

    /// Counts by state; `registered` is every entry in the table.
    pub fn counts(&self) -> Counts {
        let mut counts = Counts {
            registered: self.count,
            running: 0,
            failed: 0,
            blocked: 0,
        };
        for entry in &self.entries[..self.count] {
            match entry.state {
                State::Running => counts.running += 1,
                State::Failed => counts.failed += 1,
                State::Blocked => counts.blocked += 1,
                State::Registered => {}
            }
        }
        counts
    }

    /// Starts every automatic service in dependency order and returns the final
    /// counts.
    ///
    /// `start` runs one service; returning `Err` marks it `Failed` and blocks its
    /// dependents. A service whose dependency name is not in the table fails
    /// immediately, because no ordering could ever satisfy it.
    pub fn start_all(
        &mut self,
        mut start: impl FnMut(&'static str) -> Result<(), &'static str>,
    ) -> Counts {
        for id in 0..self.count {
            if !self.entries[id].autostart {
                continue;
            }
            let missing = (0..self.entries[id].dependency_count).any(|slot| {
                let name = self.entries[id].dependencies[slot].unwrap_or("");
                self.index_of(name).is_none()
            });
            if missing {
                self.entries[id].state = State::Failed;
                self.entries[id].reason = Some("missing dependency");
            }
        }
        self.block_dependents();

        // One service at a time keeps the order deterministic: the highest
        // priority among the currently ready services always goes first.
        while let Some(id) = self.next_ready() {
            self.entries[id].starts += 1;
            let outcome = start(self.entries[id].name);
            match outcome {
                Ok(()) => {
                    self.entries[id].state = State::Running;
                    self.entries[id].reason = None;
                }
                Err(reason) => {
                    self.entries[id].state = State::Failed;
                    self.entries[id].reason = Some(reason);
                }
            }
            self.block_dependents();
        }

        // An automatic service still waiting refers to a dependency that never
        // reached `Running`: a cycle, or a dependency that never starts.
        for id in 0..self.count {
            if self.entries[id].autostart && self.entries[id].state == State::Registered {
                self.entries[id].state = State::Failed;
                self.entries[id].reason = Some("dependency cycle");
            }
        }
        self.block_dependents();
        self.counts()
    }

    fn next_ready(&self) -> Option<usize> {
        let mut best: Option<usize> = None;
        for id in 0..self.count {
            let entry = &self.entries[id];
            if !entry.autostart || entry.state != State::Registered {
                continue;
            }
            if !self.dependencies_running(id) {
                continue;
            }
            // `>=` keeps the earlier registration on a priority tie.
            match best {
                Some(current) if self.entries[current].priority >= entry.priority => {}
                _ => best = Some(id),
            }
        }
        best
    }

    fn dependencies_running(&self, id: usize) -> bool {
        let entry = &self.entries[id];
        (0..entry.dependency_count).all(|slot| {
            let name = entry.dependencies[slot].unwrap_or("");
            self.index_of(name)
                .map(|dependency| self.entries[dependency].state)
                == Some(State::Running)
        })
    }

    /// Marks every still-pending automatic service that names a failed or
    /// blocked dependency as `Blocked`, repeating until no state changes so a
    /// chain of dependents is covered in one call.
    fn block_dependents(&mut self) {
        loop {
            let mut blocked: Option<usize> = None;
            for id in 0..self.count {
                let entry = &self.entries[id];
                if !entry.autostart || entry.state != State::Registered {
                    continue;
                }
                let refuse = (0..entry.dependency_count).any(|slot| {
                    let name = entry.dependencies[slot].unwrap_or("");
                    matches!(
                        self.index_of(name)
                            .map(|dependency| self.entries[dependency].state),
                        Some(State::Failed) | Some(State::Blocked)
                    )
                });
                if refuse {
                    blocked = Some(id);
                    break;
                }
            }
            match blocked {
                Some(id) => {
                    self.entries[id].state = State::Blocked;
                    self.entries[id].reason = Some("dependency not running");
                }
                None => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Recorder {
        order: [&'static str; 8],
        len: usize,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                order: [""; 8],
                len: 0,
            }
        }

        fn record(&mut self, name: &'static str) {
            self.order[self.len] = name;
            self.len += 1;
        }
    }

    #[test]
    fn starts_dependencies_before_dependents() {
        let mut manager = Manager::new();
        // Registered out of dependency order on purpose: `vfs` comes first.
        manager.register("vfs", 90, true, &["storage"]).unwrap();
        manager.register("storage", 10, true, &[]).unwrap();
        let mut recorder = Recorder::new();
        let counts = manager.start_all(|name| {
            recorder.record(name);
            Ok(())
        });
        assert_eq!(&recorder.order[..recorder.len], &["storage", "vfs"]);
        assert_eq!(counts.registered, 2);
        assert_eq!(counts.running, 2);
        assert_eq!(counts.failed, 0);
        assert_eq!(manager.state(0), Some(State::Running));
    }

    #[test]
    fn priority_breaks_ties_between_ready_services() {
        let mut manager = Manager::new();
        manager.register("low", 10, true, &[]).unwrap();
        manager.register("high", 200, true, &[]).unwrap();
        manager.register("middle", 100, true, &[]).unwrap();
        let mut recorder = Recorder::new();
        manager.start_all(|name| {
            recorder.record(name);
            Ok(())
        });
        assert_eq!(&recorder.order[..recorder.len], &["high", "middle", "low"]);
    }

    #[test]
    fn equal_priority_keeps_registration_order() {
        let mut manager = Manager::new();
        manager.register("first", 50, true, &[]).unwrap();
        manager.register("second", 50, true, &[]).unwrap();
        let mut recorder = Recorder::new();
        manager.start_all(|name| {
            recorder.record(name);
            Ok(())
        });
        assert_eq!(&recorder.order[..recorder.len], &["first", "second"]);
    }

    #[test]
    fn refused_hook_blocks_dependents_without_starting_them() {
        let mut manager = Manager::new();
        manager.register("store", 100, true, &[]).unwrap();
        manager.register("vfs", 90, true, &["store"]).unwrap();
        manager.register("shell", 80, true, &["vfs"]).unwrap();
        let mut attempts = 0usize;
        let counts = manager.start_all(|name| {
            attempts += 1;
            if name == "store" { Err("disk missing") } else { Ok(()) }
        });
        assert_eq!(attempts, 1, "only the failing service may run its hook");
        assert_eq!(manager.state(0), Some(State::Failed));
        assert_eq!(manager.reason(0), Some("disk missing"));
        assert_eq!(manager.state(1), Some(State::Blocked));
        assert_eq!(manager.state(2), Some(State::Blocked));
        assert_eq!(counts.running, 0);
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.blocked, 2);
        assert_eq!(manager.starts(1), Some(0));
    }

    #[test]
    fn unknown_dependency_fails_the_naming_service() {
        let mut manager = Manager::new();
        manager.register("vfs", 100, true, &["nowhere"]).unwrap();
        manager.register("shell", 90, true, &["vfs"]).unwrap();
        let counts = manager.start_all(|_| Ok(()));
        assert_eq!(manager.state(0), Some(State::Failed));
        assert_eq!(manager.reason(0), Some("missing dependency"));
        assert_eq!(manager.state(1), Some(State::Blocked));
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.blocked, 1);
    }

    #[test]
    fn cycle_is_reported_instead_of_started() {
        let mut manager = Manager::new();
        manager.register("a", 10, true, &["b"]).unwrap();
        manager.register("b", 10, true, &["a"]).unwrap();
        let mut attempts = 0usize;
        let counts = manager.start_all(|_| {
            attempts += 1;
            Ok(())
        });
        assert_eq!(attempts, 0, "a cycle must never start either member");
        assert_eq!(manager.state(0), Some(State::Failed));
        assert_eq!(manager.reason(0), Some("dependency cycle"));
        assert_eq!(manager.state(1), Some(State::Failed));
        assert_eq!(counts.failed, 2);
        assert_eq!(counts.running, 0);
    }

    #[test]
    fn manual_services_stay_registered() {
        let mut manager = Manager::new();
        manager.register("auto", 100, true, &[]).unwrap();
        manager.register("manual", 50, false, &[]).unwrap();
        let counts = manager.start_all(|_| Ok(()));
        assert_eq!(manager.state(0), Some(State::Running));
        assert_eq!(manager.state(1), Some(State::Registered));
        assert_eq!(counts.registered, 2);
        assert_eq!(counts.running, 1);
    }

    #[test]
    fn rejects_duplicates_empty_names_and_overflow() {
        let mut manager = Manager::new();
        assert_eq!(manager.register("", 0, true, &[]), Err(Error::EmptyName));
        manager.register("one", 0, true, &[]).unwrap();
        assert_eq!(manager.register("one", 0, true, &[]), Err(Error::Duplicate));
        assert_eq!(
            manager.register("wide", 0, true, &["a", "b", "c", "d", "e"]),
            Err(Error::TooManyDependencies)
        );
        const FILLER: [&str; MAX_SERVICES] = [
            "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "s12",
            "s13", "s14", "s15",
        ];
        for name in &FILLER[1..MAX_SERVICES] {
            manager.register(*name, 0, true, &[]).unwrap();
        }
        assert_eq!(manager.len(), MAX_SERVICES);
        assert_eq!(manager.register("full", 0, true, &[]), Err(Error::TableFull));
    }

    #[test]
    fn status_reports_are_bounded_by_the_table() {
        let mut manager = Manager::new();
        manager.register("only", 7, true, &[]).unwrap();
        assert_eq!(manager.name(0), Some("only"));
        assert_eq!(manager.name(1), None);
        assert_eq!(manager.state(1), None);
        assert_eq!(manager.reason(1), None);
        assert_eq!(manager.starts(1), None);
        assert_eq!(State::Blocked.as_str(), "blocked");
    }
}
