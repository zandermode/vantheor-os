//! Scripted shell session that exercises the VFS, memory, scheduler and audit
//! services.
//!
//! The VMware harness attaches COM1 as an output-only file, so this phase
//! replays a fixed command script and prints the same response format the
//! future interactive loop will use. Every response is derived from live kernel
//! state, so the script doubles as an end-to-end service check.

use core::fmt::Write;

use vantheor_serial::SerialPort;
use vantheor_vfs::{Entry, MAX_NAME};

use crate::audit;
use crate::fs;
use crate::memory;
use crate::sched;

/// Number of commands replayed by [`run`].
pub const COMMAND_COUNT: usize = 10;

pub fn run(serial: &mut SerialPort) -> Result<usize, &'static str> {
    let _ = writeln!(serial, "VANTHEOR shell: ready");

    let _ = writeln!(serial, "VANTHEOR shell$ help");
    let _ = writeln!(
        serial,
        "VANTHEOR shell: commands help pwd ls cat echo free uptime ps audit uname"
    );

    let _ = writeln!(serial, "VANTHEOR shell$ pwd");
    let _ = writeln!(serial, "VANTHEOR shell: /");

    let _ = writeln!(serial, "VANTHEOR shell$ ls /");
    list_root(serial)?;

    let _ = writeln!(serial, "VANTHEOR shell$ cat /etc/motd");
    print_file(serial, b"/etc/motd")?;

    let _ = writeln!(serial, "VANTHEOR shell$ echo hello vantheor");
    let _ = writeln!(serial, "VANTHEOR shell: hello vantheor");

    let _ = writeln!(serial, "VANTHEOR shell$ free");
    let (arenas, capacity, free_bytes) = memory::heap::stats();
    let _ = writeln!(
        serial,
        "VANTHEOR shell: heap used={} free={free_bytes} arenas={arenas} frames_free={}",
        capacity - free_bytes,
        memory::free_frame_count()
    );

    let _ = writeln!(serial, "VANTHEOR shell$ uptime");
    let _ = writeln!(
        serial,
        "VANTHEOR shell: ticks={} switches={}",
        sched::timer_ticks(),
        sched::switches()
    );

    let _ = writeln!(serial, "VANTHEOR shell$ ps");
    let _ = writeln!(
        serial,
        "VANTHEOR shell: threads={} thread0_ticks={} thread1_ticks={}",
        sched::threads(),
        sched::thread_ticks(0),
        sched::thread_ticks(1)
    );

    let _ = writeln!(serial, "VANTHEOR shell$ audit");
    let _ = writeln!(
        serial,
        "VANTHEOR shell: events={} failures={} overwrites={}",
        audit::events(),
        audit::failures(),
        audit::overwrites()
    );

    let _ = writeln!(serial, "VANTHEOR shell$ uname");
    let _ = writeln!(serial, "VANTHEOR shell: VANTHEOR 0.8 x86_64");

    let _ = writeln!(serial, "VANTHEOR shell: done commands={COMMAND_COUNT}");
    Ok(COMMAND_COUNT)
}

fn list_root(serial: &mut SerialPort) -> Result<(), &'static str> {
    let mut entries = [Entry {
        name: [0; MAX_NAME],
        name_len: 0,
        is_dir: false,
        len: 0,
    }; 8];
    let count = fs::with(|filesystem| filesystem.list(b"/", &mut entries))
        .map_err(|_| "ls: cannot list /")?;
    let _ = write!(serial, "VANTHEOR shell:");
    for entry in &entries[..count] {
        let name = core::str::from_utf8(&entry.name[..entry.name_len]).unwrap_or("?");
        if entry.is_dir {
            let _ = write!(serial, " {name}/");
        } else {
            let _ = write!(serial, " {name}");
        }
    }
    let _ = writeln!(serial);
    Ok(())
}

fn print_file(serial: &mut SerialPort, path: &[u8]) -> Result<(), &'static str> {
    fs::with(|filesystem| {
        let bytes = filesystem.read(path).map_err(|_| "cat: missing file")?;
        let text = core::str::from_utf8(bytes).map_err(|_| "cat: file is not UTF-8")?;
        let _ = writeln!(serial, "VANTHEOR shell: {text}");
        Ok(())
    })
}
