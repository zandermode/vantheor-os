//! Local APIC initialization, inter-processor interrupts, and timers.

use core::{
    arch::asm,
    ptr,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

pub const TIMER_VECTOR: u8 = 0x20;

const IA32_APIC_BASE: u32 = 0x1b;
const APIC_BASE_MASK: u64 = 0x000f_ffff_ffff_f000;
const APIC_ENABLE: u64 = 1 << 11;

const REG_VERSION: u64 = 0x30;
const REG_ID: u64 = 0x20;
const REG_TASK_PRIORITY: u64 = 0x80;
const REG_EOI: u64 = 0xb0;
const REG_SPURIOUS: u64 = 0xf0;
const REG_ICR_LOW: u64 = 0x300;
const REG_ICR_HIGH: u64 = 0x310;
const REG_LVT_TIMER: u64 = 0x320;
const REG_TIMER_INIT: u64 = 0x380;
const REG_TIMER_CURRENT: u64 = 0x390;
const REG_TIMER_DIVIDE: u64 = 0x3e0;

const LVT_MASKED: u32 = 1 << 16;
const LVT_PERIODIC: u32 = 1 << 17;
const DIVIDE_BY_16: u32 = 0x3;
const SPURIOUS_VECTOR: u32 = 0xff;

const ICR_DELIVERY_PENDING: u32 = 1 << 12;
const ICR_LEVEL_ASSERT: u32 = 1 << 14;
const ICR_TRIGGER_LEVEL: u32 = 1 << 15;
const ICR_DELIVERY_INIT: u32 = 5 << 8;
const ICR_DELIVERY_STARTUP: u32 = 6 << 8;

static BASE: AtomicU64 = AtomicU64::new(0);
/// Calibrated period in APIC timer counts, kept so every CPU can arm a timer.
static PERIOD: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
pub struct TimerInfo {
    pub base: u64,
    pub hz: u64,
}

/// Enables the BSP local APIC and starts a periodic timer at roughly 100 Hz.
///
/// # Safety
/// Call once on the BSP after the kernel's own page tables are active and with
/// maskable interrupts disabled.
pub unsafe fn init() -> Result<TimerInfo, &'static str> {
    let base = unsafe { enable_local_apic()? };
    BASE.store(base, Ordering::SeqCst);

    let version = read(REG_VERSION);
    if version == u32::MAX || version & 0xff < 0x10 {
        return Err("local APIC is not present");
    }

    write(REG_TASK_PRIORITY, 0);
    write(REG_SPURIOUS, SPURIOUS_VECTOR | (1 << 8));
    write(REG_TIMER_DIVIDE, DIVIDE_BY_16);

    // Calibrate the APIC timer against the 8254 PIT over 50 ms.
    write(REG_LVT_TIMER, u32::from(TIMER_VECTOR) | LVT_MASKED);
    write(REG_TIMER_INIT, u32::MAX);
    // SAFETY: Port I/O is available to the BSP and no other user owns the PIT.
    unsafe { pit_wait(59_659) }; // 1_193_182 Hz / 20 ≈ 50 ms.
    let remaining = read(REG_TIMER_CURRENT);
    write(REG_TIMER_INIT, 0);

    let elapsed = u64::from(u32::MAX) - u64::from(remaining);
    if elapsed < 1_000 {
        return Err("local APIC timer calibration produced no progress");
    }
    let ticks_per_ms = elapsed / 50;
    if ticks_per_ms == 0 {
        return Err("local APIC timer is too slow");
    }
    let period = ticks_per_ms * 10;
    PERIOD.store(period as u32, Ordering::SeqCst);
    write(REG_LVT_TIMER, u32::from(TIMER_VECTOR) | LVT_PERIODIC);
    write(REG_TIMER_INIT, period as u32);

    Ok(TimerInfo { base, hz: 100 })
}

/// Arms the periodic timer on a newly started processor.
///
/// The count is not recalibrated here: every local APIC in the machine runs at
/// the same bus clock, so the period the BSP measured is reused. Each CPU still
/// programs its own LVT entry and initial count.
///
/// # Safety
/// Call once per application processor after it entered long mode and before it
/// enables interrupts.
pub unsafe fn init_ap(vector: u8) -> Result<u64, &'static str> {
    let base = unsafe { enable_local_apic()? };
    BASE.store(base, Ordering::SeqCst);
    let version = read(REG_VERSION);
    if version == u32::MAX || version & 0xff < 0x10 {
        return Err("local APIC is not present");
    }
    let period = PERIOD.load(Ordering::SeqCst);
    if period == 0 {
        return Err("the bootstrap timer was never calibrated");
    }
    write(REG_TASK_PRIORITY, 0);
    write(REG_SPURIOUS, SPURIOUS_VECTOR | (1 << 8));
    write(REG_TIMER_DIVIDE, DIVIDE_BY_16);
    write(REG_TIMER_INIT, 0);
    write(REG_LVT_TIMER, u32::from(vector) | LVT_PERIODIC);
    write(REG_TIMER_INIT, period);
    Ok(100)
}

/// Delivers an INIT IPI that resets `destination` to its real-mode entry state.
pub fn send_init(destination: u8) -> Result<(), &'static str> {
    send(
        destination,
        ICR_DELIVERY_INIT | ICR_LEVEL_ASSERT | ICR_TRIGGER_LEVEL,
    )
}

/// Delivers a STARTUP IPI that begins execution at `vector * 4096`.
pub fn send_sipi(destination: u8, vector: u8) -> Result<(), &'static str> {
    send(destination, ICR_DELIVERY_STARTUP | u32::from(vector))
}

/// Delivers a fixed delivery-mode interrupt to `destination`.
///
/// Fixed delivery is mode zero, so the vector itself is the whole command.
pub fn send_ipi(destination: u8, vector: u8) -> Result<(), &'static str> {
    send(destination, u32::from(vector))
}

fn send(destination: u8, command: u32) -> Result<(), &'static str> {
    if BASE.load(Ordering::SeqCst) == 0 {
        return Err("local APIC is not initialised");
    }
    // The high half carries the destination before the low half fires the IPI.
    write(REG_ICR_HIGH, u32::from(destination) << 24);
    write(REG_ICR_LOW, command);
    for _ in 0..1_000_000 {
        if read(REG_ICR_LOW) & ICR_DELIVERY_PENDING == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("inter-processor interrupt was not delivered")
}

pub fn eoi() {
    if BASE.load(Ordering::SeqCst) != 0 {
        write(REG_EOI, 0);
    }
}

/// APIC identifier of the processor executing this call.
pub fn id() -> u8 {
    if BASE.load(Ordering::SeqCst) == 0 {
        return 0;
    }
    (read(REG_ID) >> 24) as u8
}

/// Masks and stops the periodic timer on this CPU.
pub fn stop() {
    if BASE.load(Ordering::SeqCst) != 0 {
        write(REG_TIMER_INIT, 0);
        let lvt = read(REG_LVT_TIMER);
        write(REG_LVT_TIMER, lvt | LVT_MASKED);
    }
}

/// Re-arms the periodic timer after [`stop`] with the calibrated period.
///
/// The boot soak stops the timer to make its final report deterministic; the
/// persistent session needs the tick back because it drives process preemption
/// and sleeping wake-ups.
pub fn restart() -> Result<u64, &'static str> {
    let period = PERIOD.load(Ordering::SeqCst);
    if BASE.load(Ordering::SeqCst) == 0 || period == 0 {
        return Err("local APIC timer was never calibrated");
    }
    write(REG_TIMER_DIVIDE, DIVIDE_BY_16);
    write(REG_LVT_TIMER, u32::from(TIMER_VECTOR) | LVT_PERIODIC);
    write(REG_TIMER_INIT, period);
    Ok(100)
}

unsafe fn enable_local_apic() -> Result<u64, &'static str> {
    let mut low: u32;
    let mut high: u32;
    // SAFETY: The caller runs in ring 0 and the APIC base MSR exists on x86-64.
    unsafe {
        asm!("rdmsr", in("ecx") IA32_APIC_BASE, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    let mut value = (u64::from(high) << 32) | u64::from(low);
    if value & APIC_ENABLE == 0 {
        value |= APIC_ENABLE;
        // SAFETY: Writing back the same MSR with the enable bit is valid.
        unsafe {
            asm!("wrmsr", in("ecx") IA32_APIC_BASE, in("eax") value as u32,
                in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
        }
    }
    let base = value & APIC_BASE_MASK;
    if base == 0 {
        return Err("local APIC base address is zero");
    }
    // The page is already mapped on application processors; the call then only
    // confirms the existing translation and takes no table write.
    crate::memory::map_mmio_page(base)?;
    Ok(base)
}

fn read(offset: u64) -> u32 {
    // SAFETY: `BASE` was validated and mapped before any register access.
    unsafe { ptr::read_volatile((BASE.load(Ordering::SeqCst) + offset) as *const u32) }
}

fn write(offset: u64, value: u32) {
    // SAFETY: `BASE` was validated and mapped before any register access.
    unsafe { ptr::write_volatile((BASE.load(Ordering::SeqCst) + offset) as *mut u32, value) }
}

/// Busy-waits for at most 50 ms of PIT channel 2 ticks.
///
/// # Safety
/// The caller must own the 8254 PIT and the port 0x61 gate, as boot and AP
/// bring-up do while maskable interrupts are disabled.
pub unsafe fn pit_wait(divisor: u16) {
    // SAFETY: The caller owns the PIT and the port 0x61 gate.
    unsafe {
        let gate = inb(0x61);
        outb(0x61, (gate & 0xfc) | 0x01);
        outb(0x43, 0xb0); // Channel 2, mode 0 (terminal count), binary.
        outb(0x42, divisor as u8);
        outb(0x42, (divisor >> 8) as u8);
        while inb(0x61) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        outb(0x61, inb(0x61) & 0xfe);
    }
}

/// Busy-waits for a short interval expressed in microseconds.
///
/// # Safety
/// Same contract as [`pit_wait`]; the interval is split into chunks that fit a
/// single 16-bit PIT divisor.
pub unsafe fn delay_us(microseconds: u32) {
    let mut remaining = microseconds;
    while remaining > 0 {
        let chunk = remaining.min(50_000);
        // 1_193_182 Hz / 1_000_000 ≈ 1.193 counts per microsecond.
        let divisor = ((u64::from(chunk) * 1_193_182) / 1_000_000).min(65_535) as u16;
        if divisor != 0 {
            // SAFETY: Forwarded from the caller.
            unsafe { pit_wait(divisor) };
        }
        remaining -= chunk;
    }
}

unsafe fn inb(port: u16) -> u8 {
    let value;
    // SAFETY: The caller owns the legacy port.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller owns the legacy port.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}
