//! RDRAND sampling.
//!
//! The instruction is optional on x86-64, and executing it on a CPU that does
//! not implement it raises `#UD`, so presence is decided by CPUID before the
//! first attempt. The kernel writes what it got into the boot log (`rdrand=0`
//! means the samples came from cycle-counter jitter instead).

use core::sync::atomic::{AtomicU8, Ordering};

const UNKNOWN: u8 = 0;
const PRESENT: u8 = 1;
const ABSENT: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);

/// Whether CPUID leaf 1 reports RDRAND (ECX bit 30).
fn supported() -> bool {
    // CPUID is available on every x86-64 CPU and has no side effects.
    let leaf = core::arch::x86_64::__cpuid(1);
    leaf.ecx & (1 << 30) != 0
}

/// One hardware random word, or `None` when the instruction is not present or
/// the hardware reports that the value is invalid.
#[target_feature(enable = "rdrand")]
unsafe fn sample() -> Option<u64> {
    let mut value = 0u64;
    if core::arch::x86_64::_rdrand64_step(&mut value) == 1 {
        Some(value)
    } else {
        None
    }
}

/// Returns one word, retrying the handful of times the hardware allows a
/// "condition satisfied but no random data" result before giving up.
pub fn next_u64() -> Option<u64> {
    if !available() {
        return None;
    }
    for _ in 0..16 {
        // SAFETY: `available` proved the instruction exists.
        if let Some(value) = unsafe { sample() } {
            return Some(value);
        }
    }
    None
}

/// Whether the CPU implements RDRAND, cached after the first CPUID read.
pub fn available() -> bool {
    match STATE.load(Ordering::Relaxed) {
        PRESENT => true,
        ABSENT => false,
        _ => {
            let present = supported();
            STATE.store(if present { PRESENT } else { ABSENT }, Ordering::Relaxed);
            present
        }
    }
}
