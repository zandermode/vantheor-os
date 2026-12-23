//! Persistent interactive session.
//!
//! Once the boot self-tests have finished, the kernel no longer halts: it waits
//! for interrupts, drains the input queue into the application state, repaints
//! the desktop and runs whatever the focused terminal submits. This is the loop
//! that turns the boot demo into a system a person can actually use.

use core::{arch::asm, fmt::Write};

use vantheor_serial::SerialPort;

use crate::{apps, audit, gfx, input, wm};

/// Runs the session forever.
///
/// The feature `qemu-test-exit` keeps the headless regression honest: it stops
/// the machine through the debug-exit port instead of spinning, so the harness
/// still gets a deterministic termination.
pub fn run(serial: &mut SerialPort) -> ! {
    let (keys, mouse) = (input::key_irqs(), input::mouse_irqs());
    // A received frame must now arrive through the interrupt handler, not the
    // polled ring: the ping below is answered only if the handler drains it.
    crate::hw::e1000::irq_selftest(serial);
    // The SATA port line is routed as well: one read proves the completion
    // interrupt reaches the handler rather than only the polling loop.
    crate::hw::ahci::irq_selftest(serial);
    // The GPU must prove its MSI-X message reaches the IDT before the session
    // reports ready, so the log pairs the vector with the delivered count.
    crate::hw::virtio_gpu::msix_selftest(serial);
    let _ = writeln!(
        serial,
        "VANTHEOR session: ready keyboard_irqs={keys} mouse_irqs={mouse} pic_masked={}",
        input::irq_enabled() as u8
    );
    audit::record(
        audit::Kind::Boot,
        "session",
        "interactive",
        audit::Status::Ok,
    );

    #[cfg(feature = "qemu-test-exit")]
    {
        let _ = writeln!(serial, "VANTHEOR kernel: halt");
        // SAFETY: The test VM explicitly installs an isa-debug-exit device at 0xf4.
        unsafe {
            asm!("out dx, eax", in("dx") 0xf4u16, in("eax") 0x10u32,
                options(nomem, nostack, preserves_flags));
        }
        crate::halt()
    }

    #[cfg(not(feature = "qemu-test-exit"))]
    loop_forever(serial)
}

/// Re-enters the interactive loop after an S3 resume.
///
/// The descriptor tables, the APIC timer and the interrupt routes are already
/// rebuilt by the resume path; only the loop bookkeeping starts over.
pub fn resume(serial: &mut SerialPort) -> ! {
    loop_forever(serial)
}

fn loop_forever(serial: &mut SerialPort) -> ! {
    let mut events = 0u64;
    let mut commands = apps::terminal_progress().0;
    let mut frames = 0u64;
    let mut dropped_reported = 0u64;
    loop {
        // USB HID reports arrive on a polled event ring, so they are collected
        // before the loop decides whether it can sleep. A report pushes the same
        // key and pointer events the PS/2 interrupts do.
        crate::hw::xhci::poll(serial);
        // Queued frames are parsed here, in thread context: the TCP listener
        // acknowledges, receives and closes real connections.
        crate::hw::e1000::service(serial);
        if input::pending() == 0 {
            // `sti` shadows interrupts for exactly one instruction, so the
            // following `hlt` cannot miss a byte that arrives in between.
            // SAFETY: The session thread owns no lock here and the APIC timer
            // and i8042 lines are already routed.
            unsafe {
                asm!("sti", "hlt", "cli", options(nomem, nostack));
            }
        }
        // `batch` describes this drained queue, not the session total: rendering
        // on a cumulative count would repaint the whole screen on every pass
        // through the loop, so the idle 100 Hz timer tick would rewrite the
        // scanout buffer a hundred times a second and the scene would tear and
        // shake instead of sitting still.
        let batch = match apps::pump() {
            Ok(batch) => batch,
            Err(error) => fatal(serial, error),
        };
        events += batch.events as u64;
        // The idle clock is driven by the same 100 Hz tick the scheduler uses;
        // the lock screen paints once when the timeout fires.
        let timed_out = crate::login::tick(crate::sched::timer_ticks());
        // Hover fades advance on the same 100 Hz clock and only invalidate their
        // own rectangles, so they repaint locally instead of composing a frame.
        let hover_animating = wm::hover_tick(wm::hover_now_ms());
        // Window geometry changed by this batch, in already-grown rectangles.
        // Taking it every pass keeps a stale rectangle from being repainted
        // after the next full frame.
        let damage = wm::take_damage();
        if batch.scene || timed_out {
            if let Err(error) = gfx::render() {
                fatal(serial, error);
            }
            frames += 1;
        } else if batch.pointer || hover_animating {
            // A mouse report changed nothing but the sprite (and, at most, the
            // window it drags or the page under it). Repainting exactly those
            // pixels keeps the rest of the scene stable instead of tearing it.
            if let Some(area) = damage {
                if let Err(error) = gfx::repaint(area) {
                    fatal(serial, error);
                }
            }
            if let Err(error) = gfx::repaint_pointer() {
                fatal(serial, error);
            }
        }
        // User processes run between input batches: one dispatch returns after
        // an exit, a yield or a timer preemption, then the loop updates the
        // desktop before choosing the next process. The batch is bounded so a
        // yielding program cannot starve the input queue.
        // Sleeping processes become ready once their wake tick passes; the
        // timer interrupt is what wakes this loop from its own idle halt.
        crate::proc::wake();
        for _ in 0..crate::proc::PROC_LIMIT {
            if !crate::proc::runnable() {
                break;
            }
            if let Err(error) = crate::proc::dispatch(serial) {
                fatal(serial, error);
            }
        }
        let (count, last) = apps::terminal_progress();
        if count != commands {
            commands = count;
            let reply = apps::terminal_reply();
            let (x, y) = input::pointer();
            let _ = writeln!(
                serial,
                "VANTHEOR session: command=\"{}\" reply=\"{}\" commands={count} events={events} frames={frames} key_irqs={} mouse_irqs={} pointer={x},{y} theme={}",
                last.as_str(),
                reply.as_str(),
                input::key_irqs(),
                input::mouse_irqs(),
                gfx::theme_name()
            );
            audit::record(
                audit::Kind::Boot,
                "shell",
                "interactive-command",
                audit::Status::Ok,
            );
        }
        let dropped = input::dropped_events();
        if dropped > dropped_reported {
            dropped_reported = dropped;
            let _ = writeln!(
                serial,
                "VANTHEOR session: dropped_events={dropped} events={events}"
            );
        }
        // The terminal defers the S3 transition until its state lock is free;
        // after a wake this loop needs that lock again, so the order matters.
        if apps::take_suspend() {
            crate::hw::power::suspend(serial);
        }
    }
}

fn fatal(serial: &mut SerialPort, error: &str) -> ! {
    let _ = writeln!(serial, "VANTHEOR kernel: error: {error}");
    audit::record(
        audit::Kind::Fault,
        "session",
        "interactive",
        audit::Status::Failed,
    );
    audit::dump(serial);
    crate::halt()
}
