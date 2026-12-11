//! Boot service supervisor: declaration, dependency order, and status.
//!
//! The services a boot consists of are declared here with the dependencies they
//! need and the priority they start at, then handed to
//! `vantheor_service::Manager`. Every start hook checks that the subsystem really
//! is serving before the manager records the service as running, so a subsystem
//! that came up only half-way is reported as failed and everything that needs it
//! as blocked, instead of being assumed healthy.
//!
//! Scope: this is the kernel's boot-time service table. There is no user-space
//! service control API, no restart supervision and no per-service permission
//! model yet; those belong to the user-mode service manager.

use core::fmt::Write;

use vantheor_serial::SerialPort;
use vantheor_service::{Manager, State};

use crate::audit;
use crate::sync::IrqLock;

/// Services the boot declares; the summary line must report exactly this many.
const DECLARED: usize = 6;

static SERVICES: IrqLock<Manager> = IrqLock::new(Manager::new());

/// Checks that the subsystem behind `name` is actually serving.
fn probe(name: &str) -> Result<(), &'static str> {
    match name {
        "memory" => {
            if crate::memory::free_frame_count() > 0 && crate::memory::heap::stats().1 > 0 {
                Ok(())
            } else {
                Err("frame pool or kernel heap empty")
            }
        }
        "ipc" => crate::ipc::ready().then_some(()).ok_or("IPC bus offline"),
        "vfs" => (crate::fs::with(|filesystem| filesystem.node_count()) > 0)
            .then_some(())
            .ok_or("vfs tree empty"),
        "sched" => (crate::sched::threads() > 0)
            .then_some(())
            .ok_or("no kernel thread scheduled"),
        "gfx" => crate::gfx::dimensions().map(|_| ()).ok_or("no scanout surface"),
        "wm" => crate::wm::window(0).map(|_| ()).ok_or("no managed window"),
        _ => Err("unknown service"),
    }
}

/// Registers the boot services, starts them in dependency order, audits each
/// outcome, and prints the summary line the boot tooling asserts on.
pub fn init(serial: &mut SerialPort) -> Result<(), &'static str> {
    let counts = {
        let mut services = SERVICES.lock();
        services
            .register("memory", 100, true, &[])
            .map_err(|_| "cannot register memory service")?;
        services
            .register("ipc", 90, true, &["memory"])
            .map_err(|_| "cannot register ipc service")?;
        services
            .register("vfs", 80, true, &["memory"])
            .map_err(|_| "cannot register vfs service")?;
        services
            .register("sched", 70, true, &["memory"])
            .map_err(|_| "cannot register sched service")?;
        services
            .register("gfx", 60, true, &["memory"])
            .map_err(|_| "cannot register gfx service")?;
        services
            .register("wm", 50, true, &["gfx"])
            .map_err(|_| "cannot register wm service")?;

        let counts = services.start_all(probe);
        // Every outcome joins the boot audit log, so the service set is part of
        // the attested record and not only of the serial line.
        for id in 0..services.len() {
            let (Some(name), Some(state)) = (services.name(id), services.state(id)) else {
                continue;
            };
            let status = match state {
                State::Running => audit::Status::Ok,
                State::Failed => audit::Status::Failed,
                State::Blocked | State::Registered => audit::Status::Skipped,
            };
            audit::record(audit::Kind::Boot, name, state.as_str(), status);
        }
        counts
    };

    let _ = writeln!(
        serial,
        "VANTHEOR services: registered={} started={} failed={} blocked={}",
        counts.registered, counts.running, counts.failed, counts.blocked
    );
    if counts.registered != DECLARED {
        return Err("service table incomplete");
    }
    if counts.failed != 0 || counts.blocked != 0 || counts.running != DECLARED {
        return Err("service start incomplete");
    }
    Ok(())
}
