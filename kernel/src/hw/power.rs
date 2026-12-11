//! ACPI power management: the SCI route, the power button, and the S5 state.
//!
//! The FADT names one interrupt (the SCI) and two I/O blocks. The SCI is routed
//! through the I/O APIC as a level-triggered line, the PM1 enable register is
//! armed for the power button, and a real button press is answered by moving the
//! machine to soft-off through PM1_CNT. Nothing here polls: the transition only
//! happens when the firmware raises the interrupt.

use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

use vantheor_serial::SerialPort;

use super::acpi::Fadt;
use super::resume;

/// Vector the SCI is delivered on; the IDT has a dedicated gate for it.
pub const SCI_VECTOR: u8 = 0x42;

// Registers relative to the PM1a event block.
const PM1_STATUS: u16 = 0x00;
const PM1_ENABLE: u16 = 0x02;
const PM1_STATUS_PWRBTN: u16 = 1 << 8;
const PM1_ENABLE_PWRBTN: u16 = 1 << 8;

// Fields in the PM1a control register.
const PM1_CONTROL_SCI_EN: u16 = 1 << 0;
const PM1_CONTROL_SLP_TYP: u16 = 0x7 << 10;
const PM1_CONTROL_SLP_EN: u16 = 1 << 13;

/// Sleep type used when the DSDT publishes no `_S5` package.
const S5_DEFAULT: u8 = 5;

static mut PM1_EVENT: u32 = 0;
static mut PM1_CONTROL: u32 = 0;
static mut PM1_S5: u8 = S5_DEFAULT;
static mut PM1_S3: u8 = 3;
/// FADT reset register, programmed only when the firmware publishes one.
static mut RESET_PORT: u16 = 0;
static mut RESET_VALUE: u8 = 0;
/// Set when the DSDT carried a `_S3` package.
static mut S3_SOURCE: bool = false;
/// Set when the DSDT declares a battery device; the panel and the `battery`
/// command report it. There is no AML interpreter, so presence is all that can
/// be answered; a charge level is not invented.
static BATTERY: AtomicBool = AtomicBool::new(false);

/// Records the battery presence the ACPI probe found.
pub fn set_battery(present: bool) {
    BATTERY.store(present, Ordering::SeqCst);
}

/// Whether the firmware declared a battery device.
pub fn battery_present() -> bool {
    BATTERY.load(Ordering::SeqCst)
}

/// Name of the power source the desktop reports next to the clock.
pub fn source_name() -> &'static str {
    if battery_present() { "battery" } else { "ac" }
}

fn read16(port: u16) -> u16 {
    let value: u16;
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the PM1 block.
    unsafe {
        asm!("in ax, dx", in("dx") port, out("ax") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

fn write16(port: u16, value: u16) {
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the PM1 block.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value,
            options(nomem, nostack, preserves_flags));
    }
}

fn write8(port: u16, value: u8) {
    // SAFETY: Port I/O is a privileged ring-0 instruction; the caller owns the port.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}

/// Small I/O delay through the unused diagnostic port.
fn delay() {
    write8(0x80, 0);
}

/// Arms the power button and reports the ACPI power state.
///
/// # Safety
/// Call once on the BSP after the SCI line has been routed in the I/O APIC.
pub unsafe fn init(
    serial: &mut SerialPort,
    fadt: &Fadt,
    s5: Option<u8>,
    s3: Option<u8>,
) -> Result<(), &'static str> {
    if fadt.pm1a_event == 0 || fadt.pm1a_control == 0 {
        return Err("FADT publishes no PM1a register blocks");
    }
    let event = fadt.pm1a_event as u16;
    let control = fadt.pm1a_control as u16;
    // The boot CPU owns the PM1 blocks during power-management setup.
    let pending = read16(event + PM1_STATUS);
    // PM1 status bits are write-one-to-clear, so acknowledge whatever the
    // firmware left behind before enabling the source.
    write16(event + PM1_STATUS, pending);
    let enable = read16(event + PM1_ENABLE);
    // Enabling only the power-button bit leaves every other wake source alone.
    write16(event + PM1_ENABLE, enable | PM1_ENABLE_PWRBTN);
    let armed = read16(event + PM1_ENABLE);
    if armed & PM1_ENABLE_PWRBTN == 0 {
        return Err("PM1 enable register did not retain the power-button bit");
    }
    // Until SCI_EN is set, the firmware owns ACPI events through SMI. Claiming
    // them here is what makes the power button arrive as an interrupt.
    let control_value =
        (read16(control) & !(PM1_CONTROL_SLP_TYP | PM1_CONTROL_SLP_EN)) | PM1_CONTROL_SCI_EN;
    write16(control, control_value);
    // SAFETY: The values are plain module state read only by the SCI handler.
    unsafe {
        PM1_EVENT = u32::from(event);
        PM1_CONTROL = u32::from(control);
        PM1_S5 = s5.unwrap_or(S5_DEFAULT);
        PM1_S3 = s3.unwrap_or(3);
        S3_SOURCE = s3.is_some();
    }
    // The FACS is where the platform looks for the resume vector after an S3
    // wake, so the address is kept for `prepare` at suspend time.
    resume::arm(fadt.facs);
    // SAFETY: The reset register fields are plain module state written once here.
    unsafe {
        match fadt.reset {
            Some(reset) if reset.io && reset.address <= u64::from(u16::MAX) => {
                RESET_PORT = reset.address as u16;
                RESET_VALUE = reset.value;
            }
            Some(reset) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR power: reset register space={} address={:#x} unsupported",
                    if reset.io { "io" } else { "memory" },
                    reset.address
                );
            }
            None => {}
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR power: acpi pm1a event={:#06x} control={:#06x} sci={} status={:#06x} pwrbtn=enabled s5={} source={}",
        event,
        control,
        fadt.sci_interrupt,
        pending,
        s5.unwrap_or(S5_DEFAULT),
        if s5.is_some() { "dsdt" } else { "default" }
    );
    // SAFETY: The reset register address and value came from the firmware table.
    let (reset_port, reset_value) = unsafe { (RESET_PORT, RESET_VALUE) };
    let _ = writeln!(
        serial,
        "VANTHEOR power: states s3={} s3_source={} s5={} reset={:#06x}:{:#04x}",
        s3.unwrap_or(3),
        if s3.is_some() { "dsdt" } else { "default" },
        s5.unwrap_or(S5_DEFAULT),
        reset_port,
        reset_value
    );
    Ok(())
}

/// Handles one SCI: clears the PM1 status and shuts down on a power button.
///
/// Returns true when an event was acknowledged. A level-triggered SCI keeps the
/// line asserted until the status bit is cleared, so the caller must invoke this
/// before acknowledging the interrupt in the local APIC.
pub fn on_sci() -> bool {
    // SAFETY: The PM1 block address was published by `init` on this CPU.
    let (event, control) = unsafe { (PM1_EVENT as u16, PM1_CONTROL as u16) };
    if event == 0 || control == 0 {
        return false;
    }
    let status = read16(event + PM1_STATUS);
    // SAFETY: The serial lock is not held in the trap path and this is the BSP.
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR power: sci status={status:#06x}");
    if status == 0 {
        return false;
    }
    // Write-one-to-clear: only the bits that fired are acknowledged.
    write16(event + PM1_STATUS, status);
    if status & PM1_STATUS_PWRBTN == 0 {
        return true;
    }
    let _ = writeln!(serial, "VANTHEOR power: acpi event pwrbtn");
    shutdown(&mut serial, control);
    true
}

/// Moves the machine to soft-off (S5) from thread context.
///
/// The power-button path already ends in the same write, but it runs in the SCI
/// handler where no lock may be taken. A caller that wants to finish work (for
/// example persisting the audit ledger) uses this entry point before the S5
/// transition instead.
pub fn power_off(serial: &mut SerialPort) {
    // SAFETY: The PM1 control block was published by `init` before any session
    // could start, and this runs on the BSP in thread context.
    let control = unsafe { PM1_CONTROL as u16 };
    if control == 0 {
        let _ = writeln!(serial, "VANTHEOR power: shutdown unavailable reason=no-pm1");
        return;
    }
    shutdown(serial, control);
}

/// Moves the machine to soft-off (S5) through the PM1a control register.
fn shutdown(serial: &mut SerialPort, control: u16) {
    // PM1_CNT is a 16-bit register even though the FADT publishes a 32-bit base.
    let current = read16(control);
    // The sleep type comes from the DSDT, not from a hardcoded PC convention.
    // SAFETY: The value is published by `init` before any SCI can arrive.
    let sleep_type = u16::from(unsafe { PM1_S5 } & 0x7) << 10;
    let target = (current & !PM1_CONTROL_SLP_TYP) | sleep_type | PM1_CONTROL_SLP_EN;
    let _ = writeln!(
        serial,
        "VANTHEOR power: shutdown s5 control={current:#06x} target={target:#06x}"
    );
    write16(control, target);
}

/// Resets the platform through the FADT reset register, falling back to the
/// chipset's reset control port. Either write ends in a firmware restart, so
/// nothing after the write is guaranteed to run.
pub fn reboot(serial: &mut SerialPort) {
    // SAFETY: The register and value are module state published by `init`.
    let (port, value) = unsafe { (RESET_PORT, RESET_VALUE) };
    if port != 0 {
        let _ = writeln!(
            serial,
            "VANTHEOR power: reboot source=acpi port={port:#06x} value={value:#04x}"
        );
        write8(port, value);
        // The reset register is defined to be consumed within a few cycles; the
        // delay only matters if the platform ignored it.
        for _ in 0..10_000 {
            delay();
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR power: reboot source=cf9 port=0xcf9 value=0x06"
    );
    write8(0xcf9, 0x02);
    for _ in 0..100 {
        delay();
    }
    write8(0xcf9, 0x06);
    for _ in 0..10_000 {
        delay();
    }
}

/// Enters S3. The CPU stops inside the write; a wake event makes the platform
/// restart its firmware, so this kernel does not resume its own state.
pub fn suspend(serial: &mut SerialPort) {
    // SAFETY: The PM1 block and sleep type are published by `init`.
    let (control, sleep_type) = unsafe { (PM1_CONTROL as u16, PM1_S3) };
    if control == 0 {
        let _ = writeln!(serial, "VANTHEOR power: suspend unavailable reason=no-pm1");
        return;
    }
    // A wake restarts the CPU in real mode at the FACS vector, so the resume
    // trampoline has to be armed before the sleep type is written.
    if let Err(error) = resume::prepare(serial) {
        let _ = writeln!(
            serial,
            "VANTHEOR power: suspend resume unavailable reason={error}"
        );
    }
    let current = read16(control);
    let target = (current & !(PM1_CONTROL_SLP_TYP | PM1_CONTROL_SLP_EN))
        | (u16::from(sleep_type & 0x7) << 10)
        | PM1_CONTROL_SLP_EN;
    // SAFETY: The DSDT `_S3` package is read once during probe.
    let source = if unsafe { S3_SOURCE } {
        "dsdt"
    } else {
        "default"
    };
    let _ = writeln!(
        serial,
        "VANTHEOR power: suspend s3 control={current:#06x} target={target:#06x} source={source}"
    );
    write16(control, target);
    // The platform parks the vCPU on this write; after a wake it restarts at the
    // FACS vector armed above, so no instruction after this line runs.
}
