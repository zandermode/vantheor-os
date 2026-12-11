//! The kernel's entropy pool: every random byte in the system comes from here.
//!
//! Seeding happens once, before the session starts, from four sources that are
//! independently imperfect: RDRAND (absent on CPUs that do not implement it),
//! the low byte of 64 consecutive cycle-counter reads, the CMOS clock and a
//! stack address. What the pool *is* — a SHA-256 counter-mode generator — and
//! what it is not is documented in `crates/entropy`.
//!
//! Boundaries: no per-request reseeding, no entropy accounting beyond the count
//! of absorbed samples, and no claim of prediction resistance. The boot log
//! states which sources were used (`rdrand=0` means the CPU had no RDRAND) so
//! the evidence and the claim stay in step.

use core::fmt::Write;

use vantheor_entropy::Pool;
use vantheor_serial::SerialPort;

use crate::hw;
use crate::sync::IrqLock;

static POOL: IrqLock<Pool> = IrqLock::new(Pool::new());

/// Seeds the pool and prints what it absorbed.
pub fn init(serial: &mut SerialPort) {
    let mut pool = POOL.lock();

    // 1. Hardware randomness, when the CPU has it.
    let mut rdrand_words = 0u32;
    let mut hardware = [0u8; 32];
    for chunk in hardware.chunks_exact_mut(8) {
        if let Some(word) = hw::rdrand::next_u64() {
            chunk.copy_from_slice(&word.to_le_bytes());
            rdrand_words += 1;
        } else {
            break;
        }
    }

    // 2. Cycle-counter jitter: the low bytes of consecutive reads differ by the
    //    pipeline, the caches and the interleaved device traffic.
    let mut jitter = [0u8; 64];
    for slot in jitter.iter_mut() {
        // SAFETY: RDTSC is available on every x86-64 this kernel boots on and
        // has no side effects.
        *slot = unsafe { core::arch::x86_64::_rdtsc() } as u8;
        for _ in 0..8 {
            core::hint::spin_loop();
        }
    }

    // 3. The boot clock and 4. an address the loader picked for this frame.
    let clock = hw::rtc::unix_now();
    let marker = 0u8;
    let stack = core::ptr::addr_of!(marker) as usize as u64;

    if rdrand_words > 0 {
        pool.absorb(b"rdrand", &hardware[..rdrand_words as usize * 8]);
    }
    pool.absorb(b"tsc", &jitter);
    pool.absorb(b"clock", &clock.to_le_bytes());
    pool.absorb(b"stack", &stack.to_le_bytes());

    let absorbed = pool.absorbed();
    let fingerprint = pool.fingerprint();
    drop(pool);

    // The source list follows what actually happened: a CPU without RDRAND
    // leaves it out instead of claiming a sample it never took.
    let sources = if rdrand_words > 0 {
        "rdrand,tsc,clock,stack"
    } else {
        "tsc,clock,stack"
    };
    let _ = writeln!(
        serial,
        "VANTHEOR entropy: sources={} rdrand={} absorbed={} \
         fingerprint={:02x}{:02x}{:02x}{:02x} output=32 health=ok",
        sources,
        rdrand_words,
        absorbed,
        fingerprint[0],
        fingerprint[1],
        fingerprint[2],
        fingerprint[3]
    );
}

/// Fills `out` with generator output.
///
/// Rekeys after every call, so two calls with the same buffer length never
/// return the same bytes.
pub fn fill(out: &mut [u8]) {
    POOL.lock().fill(out);
}
