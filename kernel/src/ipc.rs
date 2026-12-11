//! Kernel-side IPC service wrapper plus the Phase 2 cross-thread demo.
//!
//! Channels are created once during boot and shared through an interrupt-safe
//! lock. Phase 2 uses non-blocking queues; the demonstration thread posts one
//! message and the main thread polls for it while idling in `hlt`.

use core::{fmt::Write, sync::atomic::{AtomicUsize, Ordering}};

use vantheor_cap::{Table, GRANT, READ, WRITE};
use vantheor_ipc::Ipc;
use vantheor_serial::SerialPort;

use crate::sync::IrqLock;

/// Message posted by the auxiliary kernel thread.
pub const DEMO_MESSAGE: &[u8] = b"hello from thread B";

static CHANNELS: IrqLock<Ipc> = IrqLock::new(Ipc::new());
static DEMO_CHANNEL: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Creates the demonstration channel and returns its index.
pub fn init() -> Result<usize, &'static str> {
    let channel = CHANNELS
        .lock()
        .create()
        .map_err(|_| "cannot create IPC channel")?;
    DEMO_CHANNEL.store(channel, Ordering::SeqCst);
    Ok(channel)
}

fn demo_channel() -> Result<usize, &'static str> {
    let channel = DEMO_CHANNEL.load(Ordering::SeqCst);
    (channel != usize::MAX)
        .then_some(channel)
        .ok_or("IPC demo channel is not initialized")
}

/// True once [`init`] created the shared bus, i.e. the IPC service is serving.
pub fn ready() -> bool {
    DEMO_CHANNEL.load(Ordering::SeqCst) != usize::MAX
}

/// Creates a fresh channel and returns its index.
pub fn create_channel() -> Result<usize, &'static str> {
    CHANNELS
        .lock()
        .create()
        .map_err(|_| "cannot create IPC channel")
}

/// Runs `f` with exclusive access to the shared IPC bus, so callers can drive
/// protocol senders and receivers without taking a second lock.
pub fn with_channel<R>(f: impl FnOnce(&mut Ipc) -> R) -> R {
    let mut guard = CHANNELS.lock();
    f(&mut guard)
}

/// Sends one raw message from whichever thread calls it.
pub fn send_demo() -> Result<(), &'static str> {
    let channel = demo_channel()?;
    CHANNELS
        .lock()
        .send(channel, DEMO_MESSAGE)
        .map_err(|_| "IPC demo send failed")
}

/// Number of queued demonstration messages (0 when the channel is unknown).
pub fn demo_pending() -> usize {
    demo_channel()
        .ok()
        .and_then(|channel| CHANNELS.lock().pending(channel).ok())
        .unwrap_or(0)
}

/// Receives one demonstration message, copying at most `out.len()` bytes.
pub fn receive_demo(out: &mut [u8]) -> Result<usize, &'static str> {
    let channel = demo_channel()?;
    CHANNELS
        .lock()
        .try_receive(channel, out)
        .map_err(|_| "IPC demo receive failed")
}

static CAPABILITIES: IrqLock<Table> = IrqLock::new(Table::new());

/// Gates a real send and receive on a fresh channel through capability tokens.
///
/// The derived write and read tokens are the only way to obtain the endpoint,
/// a read token is refused for a write, and revoking the endpoint invalidates
/// every token minted for it, including ones derived before the revocation.
pub fn capability_selftest(serial: &mut SerialPort) -> Result<(), &'static str> {
    let channel = create_channel()? as u16;
    let mut table = CAPABILITIES.lock();
    let owner = table
        .grant(channel, READ | WRITE | GRANT)
        .map_err(|_| "ipc: cannot grant the channel capability")?;
    let reader = table
        .derive(&owner, READ)
        .map_err(|_| "ipc: cannot derive a read capability")?;
    let writer = table
        .derive(&owner, WRITE)
        .map_err(|_| "ipc: cannot derive a write capability")?;
    if table.check(&reader, WRITE).is_ok() {
        return Err("ipc: a read capability authorized a write");
    }
    let target = table
        .check(&writer, WRITE)
        .map_err(|_| "ipc: the write capability does not reach the channel")?;
    let payload = b"capability write";
    with_channel(|ipc| ipc.send(target as usize, payload))
        .map_err(|_| "ipc: the capability-gated send failed")?;
    let target = table
        .check(&reader, READ)
        .map_err(|_| "ipc: the read capability does not reach the channel")?;
    let mut received = [0u8; 64];
    let size = with_channel(|ipc| ipc.try_receive(target as usize, &mut received))
        .map_err(|_| "ipc: the capability-gated receive failed")?;
    if &received[..size] != payload {
        return Err("ipc: the capability-gated receive returned other bytes");
    }
    let revoked = table.revoke_endpoint(target);
    if table.check(&writer, WRITE).is_ok() {
        return Err("ipc: a revoked capability still authorized a write");
    }
    let live = table.live(target);
    if live != 0 || revoked != 3 || table.grants() != 3 || table.denials() != 5 {
        return Err("ipc: capability bookkeeping does not match the exercise");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR ipc: capability channel={target} message={} grants={} live={live} revoked={revoked} denied={} verified=1",
        payload.len(),
        table.grants(),
        table.denials()
    );
    Ok(())
}
