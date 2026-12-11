//! Blocking BSD-style socket API over the e1000 TCP stack.
//!
//! A descriptor table of fixed size owns the connections: `open` allocates a
//! slot, `bind`/`listen` describe a passive endpoint, `accept` completes a real
//! SYN/SYN-ACK/ACK handshake, `connect` performs the active one, and `send`/
//! `recv` move bytes over the established stream. The API is deliberately
//! blocking because the shell calls it from the session thread, which is also
//! the thread that drains the receive ring.
//!
//! Frames for a descriptor can arrive in two places: the ring, when the socket
//! call is polling it, and the session queue, when the receive interrupt drained
//! the ring first. [`deliver`] is fed by `e1000::service`; the blocking paths
//! drain the same queue through `e1000` before they report a timeout, so no
//! segment is lost to the wrong consumer.

use core::fmt::Write;

use vantheor_serial::SerialPort;

use crate::hw::e1000::{self, StreamTcp};
use crate::sync::IrqLock;

/// Descriptor slots the table holds.
pub const MAX_SOCKETS: usize = 8;
/// Frames one descriptor can have waiting without the session loop running.
const INBOX_DEPTH: usize = 4;
/// Largest frame the inbox keeps; matches the driver's receive limit.
const INBOX_FRAME: usize = 1600;
/// Bytes a single `recv` command reports.
const RECV_BYTES: usize = 256;
/// First local port an active socket binds to.
const EPHEMERAL_BASE: u16 = 40_100;

const STATE_FREE: u8 = 0;
const STATE_OPEN: u8 = 1;
const STATE_BOUND: u8 = 2;
const STATE_LISTEN: u8 = 3;
const STATE_CONNECTED: u8 = 4;

/// One queued frame, already parsed far enough to route it.
#[derive(Clone, Copy)]
struct InboxEntry {
    length: u16,
    destination_port: u16,
    source: [u8; 4],
    source_port: u16,
    data: [u8; INBOX_FRAME],
}

const INBOX_EMPTY: InboxEntry = InboxEntry {
    length: 0,
    destination_port: 0,
    source: [0; 4],
    source_port: 0,
    data: [0; INBOX_FRAME],
};

struct Table {
    states: [u8; MAX_SOCKETS],
    ports: [u16; MAX_SOCKETS],
    streams: [Option<StreamTcp>; MAX_SOCKETS],
    inbox: [InboxEntry; INBOX_DEPTH],
    inbox_len: usize,
    dropped: u64,
    opens: u64,
    accepts: u64,
    connects: u64,
    sends: u64,
    recvs: u64,
    closes: u64,
}

const TABLE_EMPTY: Table = Table {
    states: [STATE_FREE; MAX_SOCKETS],
    ports: [0; MAX_SOCKETS],
    streams: [const { None }; MAX_SOCKETS],
    inbox: [INBOX_EMPTY; INBOX_DEPTH],
    inbox_len: 0,
    dropped: 0,
    opens: 0,
    accepts: 0,
    connects: 0,
    sends: 0,
    recvs: 0,
    closes: 0,
};

static TABLE: IrqLock<Table> = IrqLock::new(TABLE_EMPTY);

/// Copy of the frame [`take_frame`] hands out, valid until the next call.
static mut SCRATCH: [u8; INBOX_FRAME] = [0; INBOX_FRAME];

/// Writes one evidence line on COM1, shared with every other kernel writer.
fn log(arguments: core::fmt::Arguments<'_>) {
    let _guard = crate::sync::SERIAL_LOCK.lock();
    // SAFETY: The lock serializes the port between kernel threads.
    let mut serial = unsafe { SerialPort::com1() };
    let _ = serial.write_fmt(arguments);
}

/// True while any descriptor needs frames, so the session loop keeps draining.
pub(crate) fn active() -> bool {
    let table = TABLE.lock();
    table.states.iter().any(|state| *state != STATE_FREE)
}

/// True when `port` belongs to a listening or connected descriptor.
pub(crate) fn owns(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let table = TABLE.lock();
    (0..MAX_SOCKETS).any(|index| {
        table.ports[index] == port
            && matches!(table.states[index], STATE_LISTEN | STATE_CONNECTED)
    })
}

/// Queues one frame for the descriptor that owns its destination port.
pub(crate) fn deliver(frame: &[u8]) {
    if frame.len() < 34 || frame[12] != 0x08 || frame[13] != 0x00 {
        return;
    }
    let ip = &frame[14..];
    let header = usize::from(ip[0] & 0x0f) * 4;
    if ip[0] >> 4 != 4 || header < 20 || ip.len() < header + 20 || ip[9] != 6 {
        return;
    }
    let tcp = &ip[header..];
    let destination_port = u16::from_be_bytes([tcp[2], tcp[3]]);
    if !owns(destination_port) {
        return;
    }
    let mut table = TABLE.lock();
    if table.inbox_len == INBOX_DEPTH {
        table.dropped += 1;
        return;
    }
    let index = table.inbox_len;
    let length = frame.len().min(INBOX_FRAME);
    let mut entry = INBOX_EMPTY;
    entry.length = length as u16;
    entry.destination_port = destination_port;
    entry.source = [ip[12], ip[13], ip[14], ip[15]];
    entry.source_port = u16::from_be_bytes([tcp[0], tcp[1]]);
    entry.data[..length].copy_from_slice(&frame[..length]);
    table.inbox[index] = entry;
    table.inbox_len += 1;
}

/// Removes the queued frame matching the whole four-tuple.
pub(crate) fn take_frame(
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
) -> Option<&'static [u8]> {
    let mut table = TABLE.lock();
    let mut found = None;
    for index in 0..table.inbox_len {
        let entry = &table.inbox[index];
        if entry.destination_port == local_port
            && entry.source == remote_ip
            && entry.source_port == remote_port
        {
            found = Some(index);
            break;
        }
    }
    let index = found?;
    let entry = table.inbox[index];
    for next in index..table.inbox_len - 1 {
        table.inbox[next] = table.inbox[next + 1];
    }
    table.inbox_len -= 1;
    Some(copy_out(&entry))
}

/// Removes the queued frame for a passive endpoint, whatever its peer is.
pub(crate) fn take_frame_port(port: u16) -> Option<&'static [u8]> {
    let mut table = TABLE.lock();
    let mut found = None;
    for index in 0..table.inbox_len {
        if table.inbox[index].destination_port == port {
            found = Some(index);
            break;
        }
    }
    let index = found?;
    let entry = table.inbox[index];
    for next in index..table.inbox_len - 1 {
        table.inbox[next] = table.inbox[next + 1];
    }
    table.inbox_len -= 1;
    Some(copy_out(&entry))
}

/// Copies one entry into the module scratch buffer.
fn copy_out(entry: &InboxEntry) -> &'static [u8] {
    let length = usize::from(entry.length).min(INBOX_FRAME);
    // SAFETY: The scratch buffer is module-owned; the borrow only lives until
    // the next call, exactly like the driver's receive scratch.
    unsafe {
        let scratch = (&raw mut SCRATCH) as *mut u8;
        core::ptr::copy_nonoverlapping(entry.data.as_ptr(), scratch, length);
        core::slice::from_raw_parts(scratch, length)
    }
}

/// Allocates a descriptor.
pub fn open() -> Result<u8, &'static str> {
    let mut table = TABLE.lock();
    for index in 0..MAX_SOCKETS {
        if table.states[index] == STATE_FREE {
            table.states[index] = STATE_OPEN;
            table.ports[index] = 0;
            table.streams[index] = None;
            table.opens += 1;
            return Ok(index as u8);
        }
    }
    Err("fd-exhausted")
}

fn slot(fd: u8) -> Result<usize, &'static str> {
    let index = usize::from(fd);
    if index >= MAX_SOCKETS {
        return Err("bad-fd");
    }
    Ok(index)
}

/// Records the local port a descriptor wants to answer on.
pub fn bind(fd: u8, port: u16) -> Result<(), &'static str> {
    if port == 0 {
        return Err("bad-port");
    }
    let index = slot(fd)?;
    let mut table = TABLE.lock();
    if table.states[index] != STATE_OPEN && table.states[index] != STATE_BOUND {
        return Err("bad-state");
    }
    table.ports[index] = port;
    table.states[index] = STATE_BOUND;
    Ok(())
}

/// Marks a bound descriptor as a passive endpoint.
pub fn listen(fd: u8) -> Result<u16, &'static str> {
    let index = slot(fd)?;
    let mut table = TABLE.lock();
    if table.states[index] != STATE_BOUND {
        return Err("bad-state");
    }
    table.states[index] = STATE_LISTEN;
    Ok(table.ports[index])
}

/// Blocks until a peer completes the handshake, then returns a new descriptor.
pub fn accept(fd: u8) -> Result<u8, &'static str> {
    let index = slot(fd)?;
    let port = {
        let table = TABLE.lock();
        if table.states[index] != STATE_LISTEN {
            return Err("bad-state");
        }
        table.ports[index]
    };
    let stream = e1000::socket_accept(port)?;
    let peer = stream.peer();
    let accepted = open()?;
    let new_index = usize::from(accepted);
    {
        let mut table = TABLE.lock();
        table.states[new_index] = STATE_CONNECTED;
        table.ports[new_index] = port;
        table.streams[new_index] = Some(stream);
        table.accepts += 1;
    }
    log(format_args!(
        "VANTHEOR socket: op=accept fd={accepted} listener={fd} port={port} peer={}.{}.{}.{}:{} status=ok\n",
        peer.0[0], peer.0[1], peer.0[2], peer.0[3], peer.1
    ));
    Ok(accepted)
}

/// Performs the active open and stores the stream in `fd`.
pub fn connect(fd: u8, ip: [u8; 4], port: u16) -> Result<u16, &'static str> {
    let index = slot(fd)?;
    {
        let table = TABLE.lock();
        if table.states[index] != STATE_OPEN && table.states[index] != STATE_BOUND {
            return Err("bad-state");
        }
    }
    let local_port = EPHEMERAL_BASE
        .wrapping_add((crate::sched::timer_ticks() as u16 & 0x1ff) * MAX_SOCKETS as u16)
        .wrapping_add(fd as u16);
    let stream = e1000::socket_connect(ip, port, local_port)?;
    {
        let mut table = TABLE.lock();
        table.states[index] = STATE_CONNECTED;
        table.ports[index] = local_port;
        table.streams[index] = Some(stream);
        table.connects += 1;
    }
    log(format_args!(
        "VANTHEOR socket: op=connect fd={fd} local={local_port} peer={}.{}.{}.{}:{port} status=ok\n",
        ip[0], ip[1], ip[2], ip[3]
    ));
    Ok(local_port)
}

/// Sends `bytes` on a connected descriptor.
pub fn send(fd: u8, bytes: &[u8]) -> Result<usize, &'static str> {
    if bytes.is_empty() {
        return Err("empty");
    }
    let index = slot(fd)?;
    let mut stream = {
        let mut table = TABLE.lock();
        if table.states[index] != STATE_CONNECTED {
            return Err("bad-state");
        }
        table.streams[index].take().ok_or("no-stream")?
    };
    let result = stream.send_bytes(bytes);
    let mut table = TABLE.lock();
    table.streams[index] = Some(stream);
    if result.is_ok() {
        table.sends += 1;
    }
    result
}

/// Receives up to `out.len()` bytes from a connected descriptor.
pub fn recv(fd: u8, out: &mut [u8]) -> Result<usize, &'static str> {
    let index = slot(fd)?;
    let mut stream = {
        let mut table = TABLE.lock();
        if table.states[index] != STATE_CONNECTED {
            return Err("bad-state");
        }
        table.streams[index].take().ok_or("no-stream")?
    };
    let result = stream.recv_bytes(out);
    let mut table = TABLE.lock();
    table.streams[index] = Some(stream);
    if result.is_ok() {
        table.recvs += 1;
    }
    result
}

/// Sends the FIN and frees the descriptor.
pub fn close(fd: u8) -> Result<(), &'static str> {
    let index = slot(fd)?;
    let totals = {
        let mut table = TABLE.lock();
        if table.states[index] == STATE_FREE {
            return Err("bad-fd");
        }
        let mut totals = (0usize, 0usize);
        if let Some(mut stream) = table.streams[index].take() {
            totals = stream.totals();
            let _ = stream.shutdown();
        }
        table.states[index] = STATE_FREE;
        table.ports[index] = 0;
        table.closes += 1;
        totals
    };
    log(format_args!(
        "VANTHEOR socket: op=close fd={fd} sent={} received={} status=ok\n",
        totals.0, totals.1
    ));
    Ok(())
}

/// Counters the status command reports.
struct Status {
    open: usize,
    inbox: usize,
    dropped: u64,
    opens: u64,
    accepts: u64,
    connects: u64,
    sends: u64,
    recvs: u64,
}

fn status() -> Status {
    let table = TABLE.lock();
    Status {
        open: table.states.iter().filter(|state| **state != STATE_FREE).count(),
        inbox: table.inbox_len,
        dropped: table.dropped,
        opens: table.opens,
        accepts: table.accepts,
        connects: table.connects,
        sends: table.sends,
        recvs: table.recvs,
    }
}

/// Parses one argument as a descriptor number.
fn parse_fd(text: &str) -> Result<u8, &'static str> {
    text.parse::<u8>().map_err(|_| "bad-fd")
}

/// Parses `a.b.c.d` into an address.
fn parse_ip(text: &str) -> Result<[u8; 4], &'static str> {
    let mut address = [0u8; 4];
    let mut parts = text.split('.');
    for octet in &mut address {
        *octet = parts
            .next()
            .and_then(|part| part.parse::<u8>().ok())
            .ok_or("bad-address")?;
    }
    if parts.next().is_some() {
        return Err("bad-address");
    }
    Ok(address)
}

/// Runs one `socket ...` terminal command.
///
/// Every operation writes a `VANTHEOR socket:` evidence line, so the host test
/// can assert the API even when the reply is too long for the 64-byte terminal
/// line.
pub fn command(spec: &str, reply: &mut dyn Write) {
    let spec = spec.trim();
    let (operation, rest) = match spec.split_once(' ') {
        Some((operation, rest)) => (operation, rest.trim()),
        None => (spec, ""),
    };
    match operation {
        "" | "status" => {
            let status = status();
            let _ = write!(
                reply,
                "SOCKET FDS={}/{} ACCEPT={} CONNECT={}",
                status.open, MAX_SOCKETS, status.accepts, status.connects
            );
            log(format_args!(
                "VANTHEOR socket: op=status fds={} inbox={} dropped={} opens={} accepts={} connects={} sends={} recvs={} status=ok\n",
                status.open, status.inbox, status.dropped, status.opens, status.accepts,
                status.connects, status.sends, status.recvs
            ));
        }
        "open" => match open() {
            Ok(fd) => {
                let _ = write!(reply, "SOCKET OPEN FD={fd}");
                log(format_args!(
                    "VANTHEOR socket: op=open fd={fd} status=ok\n"
                ));
            }
            Err(error) => {
                let _ = write!(reply, "SOCKET OPEN ERROR {error}");
                log(format_args!(
                    "VANTHEOR socket: op=open status=failed reason={error}\n"
                ));
            }
        },
        "bind" => {
            let (fd_text, port_text) = rest.split_once(' ').unwrap_or((rest, ""));
            let result = parse_fd(fd_text).and_then(|fd| {
                let port = port_text.parse::<u16>().map_err(|_| "bad-port")?;
                bind(fd, port).map(|_| (fd, port))
            });
            match result {
                Ok((fd, port)) => {
                    let _ = write!(reply, "SOCKET BIND FD={fd} PORT={port}");
                    log(format_args!(
                        "VANTHEOR socket: op=bind fd={fd} port={port} status=ok\n"
                    ));
                }
                Err(error) => {
                    let _ = write!(reply, "SOCKET BIND ERROR {error}");
                    log(format_args!(
                        "VANTHEOR socket: op=bind status=failed reason={error}\n"
                    ));
                }
            }
        }
        "listen" => {
            let result = parse_fd(rest).and_then(|fd| listen(fd).map(|port| (fd, port)));
            match result {
                Ok((fd, port)) => {
                    let _ = write!(reply, "SOCKET LISTEN FD={fd} PORT={port}");
                    log(format_args!(
                        "VANTHEOR socket: op=listen fd={fd} port={port} backlog=1 status=ok\n"
                    ));
                }
                Err(error) => {
                    let _ = write!(reply, "SOCKET LISTEN ERROR {error}");
                    log(format_args!(
                        "VANTHEOR socket: op=listen status=failed reason={error}\n"
                    ));
                }
            }
        }
        "accept" => match parse_fd(rest).and_then(accept) {
            Ok(fd) => {
                let peer = {
                    let table = TABLE.lock();
                    table.streams[usize::from(fd)]
                        .as_ref()
                        .map(|stream| stream.peer())
                        .unwrap_or(([0; 4], 0))
                };
                let _ = write!(
                    reply,
                    "SOCKET ACCEPT FD={fd} PEER={}.{}.{}.{}:{}",
                    peer.0[0], peer.0[1], peer.0[2], peer.0[3], peer.1
                );
            }
            Err(error) => {
                let _ = write!(reply, "SOCKET ACCEPT ERROR {error}");
                log(format_args!(
                    "VANTHEOR socket: op=accept status=failed reason={error}\n"
                ));
            }
        },
        "connect" => {
            let mut parts = rest.split_whitespace();
            let result = (|| {
                let fd = parse_fd(parts.next().ok_or("bad-fd")?)?;
                let ip = parse_ip(parts.next().ok_or("bad-address")?)?;
                let port = parts
                    .next()
                    .ok_or("bad-port")?
                    .parse::<u16>()
                    .map_err(|_| "bad-port")?;
                connect(fd, ip, port).map(|local| (fd, local))
            })();
            match result {
                Ok((fd, local)) => {
                    let _ = write!(reply, "SOCKET CONNECT FD={fd} LOCAL={local}");
                }
                Err(error) => {
                    let _ = write!(reply, "SOCKET CONNECT ERROR {error}");
                    log(format_args!(
                        "VANTHEOR socket: op=connect status=failed reason={error}\n"
                    ));
                }
            }
        }
        "send" => {
            let (fd_text, text) = rest.split_once(' ').unwrap_or((rest, ""));
            let result = parse_fd(fd_text).and_then(|fd| send(fd, text.as_bytes()).map(|n| (fd, n)));
            match result {
                Ok((fd, bytes)) => {
                    let _ = write!(reply, "SOCKET SEND FD={fd} BYTES={bytes}");
                    log(format_args!(
                        "VANTHEOR socket: op=send fd={fd} bytes={bytes} status=ok\n"
                    ));
                }
                Err(error) => {
                    let _ = write!(reply, "SOCKET SEND ERROR {error}");
                    log(format_args!(
                        "VANTHEOR socket: op=send status=failed reason={error}\n"
                    ));
                }
            }
        }
        "recv" => {
            let result = parse_fd(rest).and_then(|fd| {
                let mut buffer = [0u8; RECV_BYTES];
                match recv(fd, &mut buffer) {
                    Ok(bytes) => Ok((fd, bytes, buffer)),
                    Err(error) => Err(error),
                }
            });
            match result {
                Ok((fd, bytes, buffer)) => {
                    // The reply is a single 64-byte terminal line, so the text
                    // is clipped to what still fits after the fixed prefix.
                    let prefix = "SOCKET RECV FD=000 BYTES=000 TEXT=";
                    let room = crate::apps::LINE_CAPACITY.saturating_sub(prefix.len() + 2);
                    let take = bytes.min(room);
                    let text = core::str::from_utf8(&buffer[..take]).unwrap_or("?");
                    let _ = write!(reply, "SOCKET RECV FD={fd} BYTES={bytes} TEXT={text}");
                    log(format_args!(
                        "VANTHEOR socket: op=recv fd={fd} bytes={bytes} status=ok\n"
                    ));
                }
                Err(error) => {
                    let _ = write!(reply, "SOCKET RECV ERROR {error}");
                    log(format_args!(
                        "VANTHEOR socket: op=recv status=failed reason={error}\n"
                    ));
                }
            }
        }
        "close" => match parse_fd(rest).and_then(close) {
            Ok(()) => {
                // `close` writes the evidence line itself, with the byte counts.
                let _ = write!(reply, "SOCKET CLOSE FD={rest}");
            }
            Err(error) => {
                let _ = write!(reply, "SOCKET CLOSE ERROR {error}");
                log(format_args!(
                    "VANTHEOR socket: op=close status=failed reason={error}\n"
                ));
            }
        },
        _ => {
            let _ = write!(reply, "SOCKET UNKNOWN OP");
        }
    }
}
