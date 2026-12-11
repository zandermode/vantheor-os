//! Fixed-size audit log for boot-time security and persistence events.
//!
//! The log is a ring buffer so it never allocates and always has a bounded
//! footprint. Each entry records what happened (kind + subject + object), the
//! outcome, and the scheduler tick at the time. At the end of boot the kernel
//! prints a summary that tooling asserts on.

use core::fmt::Write;

use vantheor_integrity::sha256;
use vantheor_serial::SerialPort;

use crate::sync::IrqLock;

/// Number of retained events; older entries are overwritten in place.
pub const CAPACITY: usize = 64;
/// Upper bound on a persisted snapshot: one volume file slot holds 16 KiB.
pub const PERSIST_LIMIT: usize = 16 * 1024;

/// Identifier of the ledger record and hash-chain layout. The build script
/// signs the SHA-256 of this exact string into the release manifest, so a
/// tampered or mismatched schema is rejected before the desktop starts.
pub const SCHEMA: &str = include_str!("../audit-schema.txt");

/// High-level category of an audited event.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Kind {
    Boot,
    Memory,
    Integrity,
    Signature,
    Persistence,
    Stability,
    Fault,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Memory => "memory",
            Self::Integrity => "integrity",
            Self::Signature => "signature",
            Self::Persistence => "persist",
            Self::Stability => "stability",
            Self::Fault => "fault",
        }
    }
}

/// Outcome of an audited event. Only [`Status::Failed`] counts as a failure in
/// the boot summary; expected degradations use [`Status::Skipped`].
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Status {
    Ok,
    Skipped,
    Failed,
}

impl Status {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Event {
    kind: Kind,
    subject: &'static str,
    object: &'static str,
    status: Status,
    tick: u64,
    /// Monotonic insertion index, used to bind the ledger order.
    seq: u64,
}

struct Log {
    events: [Option<Event>; CAPACITY],
    next: usize,
    count: usize,
    failures: usize,
    overwrites: u64,
    next_seq: u64,
}

impl Log {
    const fn new() -> Self {
        Self {
            events: [None; CAPACITY],
            next: 0,
            count: 0,
            failures: 0,
            overwrites: 0,
            next_seq: 0,
        }
    }

    fn push(&mut self, mut event: Event) {
        if self.count == CAPACITY {
            // The slot about to be reused is overwritten; counting it proves
            // the ring stays bounded during long runs instead of growing.
            self.overwrites += 1;
        }
        event.seq = self.next_seq;
        self.next_seq += 1;
        self.events[self.next] = Some(event);
        self.next = (self.next + 1) % CAPACITY;
        if self.count < CAPACITY {
            self.count += 1;
        }
        if event.status == Status::Failed {
            self.failures += 1;
        }
    }
}

static LOG: IrqLock<Log> = IrqLock::new(Log::new());

/// Number of entries lost to ring wrap-around so far.
pub fn overwrites() -> u64 {
    LOG.lock().overwrites
}

/// Number of retained events (saturates at [`CAPACITY`]).
pub fn events() -> usize {
    LOG.lock().count
}

/// Number of failed events recorded since boot.
pub fn failures() -> usize {
    LOG.lock().failures
}

/// Records one audited event. Safe to call at any time after serial init.
pub fn record(kind: Kind, subject: &'static str, object: &'static str, status: Status) {
    let event = Event {
        kind,
        subject,
        object,
        status,
        tick: crate::sched::timer_ticks(),
        seq: 0,
    };
    LOG.lock().push(event);
}

/// Prints the retained events in insertion order, folds them into a rolling
/// SHA-256 chain, and reports the chain head so an offline verifier can
/// recompute it. The summary line stays last for the boot tooling.
pub fn dump(serial: &mut SerialPort) {
    let log = LOG.lock();
    let (order, total) = insertion_order(&log);
    let mut chain = [0u8; 32];
    for slot in &order[..total] {
        let Some(event) = log.events[*slot] else {
            continue;
        };
        let _ = writeln!(
            serial,
            "VANTHEOR audit: event seq={} kind={} subject={} object={} status={} tick={}",
            event.seq,
            event.kind.as_str(),
            event.subject,
            event.object,
            event.status.as_str(),
            event.tick
        );
        let mut record = [0u8; 160];
        let mut len = 0usize;
        encode_record(&event, &mut record, &mut len);
        // chain_i = sha256(chain_{i-1} || record_i)
        let mut combined = [0u8; 192];
        combined[..32].copy_from_slice(&chain);
        combined[32..32 + len].copy_from_slice(&record[..len]);
        chain = sha256(&combined[..32 + len]);
    }
    let _ = write!(serial, "VANTHEOR attest: records={} head=", total);
    for byte in chain {
        let _ = write!(serial, "{byte:02x}");
    }
    let _ = writeln!(serial);
    let _ = writeln!(
        serial,
        "VANTHEOR audit: events={} failures={} slots={}",
        log.count, log.failures, CAPACITY
    );
}

/// Serializes the retained events in the canonical ledger form.
///
/// The bytes are the same records [`dump`] folds into its hash chain, so an
/// offline implementation can rebuild the chain from the file. Authenticity is
/// carried by the volume signature the caller stores with these bytes, not by
/// the chain. Returns the number of bytes written.
pub fn snapshot(out: &mut [u8]) -> Result<usize, &'static str> {
    let log = LOG.lock();
    let (order, total) = insertion_order(&log);
    if total == 0 {
        return Err("no audit events staged");
    }
    let mut len = 0usize;
    for slot in &order[..total] {
        let Some(event) = log.events[*slot] else {
            continue;
        };
        let mut record = [0u8; 160];
        let mut record_len = 0usize;
        encode_record(&event, &mut record, &mut record_len);
        if len + record_len > out.len() {
            return Err("audit snapshot buffer too small");
        }
        out[len..len + record_len].copy_from_slice(&record[..record_len]);
        len += record_len;
    }
    Ok(len)
}

/// Validates the record shape of a snapshot whose authenticity was already
/// proven by another means (the volume's Ed25519 signature), and counts its
/// records. A signature covers the bytes, not the schema, so a signed file
/// still has to be parsed before it is trusted as a ledger.
pub fn verify_records(bytes: &[u8]) -> Result<usize, &'static str> {
    let mut records = 0usize;
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some(end) = rest.iter().position(|byte| *byte == b'\n') else {
            return Err("audit snapshot has an unterminated record");
        };
        validate_record(&rest[..end])?;
        records += 1;
        rest = &rest[end + 1..];
    }
    if records == 0 {
        return Err("audit snapshot is empty");
    }
    Ok(records)
}

fn insertion_order(log: &Log) -> ([usize; CAPACITY], usize) {
    let mut order = [0usize; CAPACITY];
    let mut total = 0usize;
    if log.count < CAPACITY {
        for slot in 0..log.count {
            order[total] = slot;
            total += 1;
        }
    } else {
        // Oldest slot is the one that will be overwritten next.
        for slot in log.next..CAPACITY {
            order[total] = slot;
            total += 1;
        }
        for slot in 0..log.next {
            order[total] = slot;
            total += 1;
        }
    }
    (order, total)
}

/// Canonical record: seq|kind|subject|object|status|tick\n
fn encode_record(event: &Event, buffer: &mut [u8], len: &mut usize) {
    push_u64(buffer, len, event.seq);
    push_text(buffer, len, "|");
    push_text(buffer, len, event.kind.as_str());
    push_text(buffer, len, "|");
    push_text(buffer, len, event.subject);
    push_text(buffer, len, "|");
    push_text(buffer, len, event.object);
    push_text(buffer, len, "|");
    push_text(buffer, len, event.status.as_str());
    push_text(buffer, len, "|");
    push_u64(buffer, len, event.tick);
    push_text(buffer, len, "\n");
}

fn validate_record(line: &[u8]) -> Result<(), &'static str> {
    let mut fields = [0u8; 6];
    let mut count = 0usize;
    for index in 0..line.len() {
        if line[index] == b'|' {
            if count == fields.len() {
                return Err("audit record has too many fields");
            }
            fields[count] = index as u8;
            count += 1;
        }
    }
    if count != 5 {
        return Err("audit record has the wrong field count");
    }
    if !line[..usize::from(fields[0])].iter().all(u8::is_ascii_digit) {
        return Err("audit record has a non-numeric sequence");
    }
    let kind = &line[usize::from(fields[0]) + 1..usize::from(fields[1])];
    let status = &line[usize::from(fields[3]) + 1..usize::from(fields[4])];
    let tick = &line[usize::from(fields[4]) + 1..];
    if !tick.iter().all(u8::is_ascii_digit) {
        return Err("audit record has a non-numeric tick");
    }
    const KINDS: [&[u8]; 7] = [
        b"boot",
        b"memory",
        b"integrity",
        b"signature",
        b"persist",
        b"stability",
        b"fault",
    ];
    const STATUSES: [&[u8]; 3] = [b"ok", b"skipped", b"failed"];
    if !KINDS.contains(&kind) {
        return Err("audit record has an unknown kind");
    }
    if !STATUSES.contains(&status) {
        return Err("audit record has an unknown status");
    }
    Ok(())
}

fn push_text(buffer: &mut [u8], len: &mut usize, text: &str) {
    let bytes = text.as_bytes();
    let room = buffer.len() - *len;
    let take = bytes.len().min(room);
    buffer[*len..*len + take].copy_from_slice(&bytes[..take]);
    *len += take;
}

fn push_u64(buffer: &mut [u8], len: &mut usize, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut cursor = digits.len();
    if value == 0 {
        cursor -= 1;
        digits[cursor] = b'0';
    }
    while value > 0 {
        cursor -= 1;
        digits[cursor] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    push_text(
        buffer,
        len,
        core::str::from_utf8(&digits[cursor..]).unwrap_or("0"),
    );
}
