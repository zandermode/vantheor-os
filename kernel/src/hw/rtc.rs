//! CMOS real-time clock (Motorola MC146818 and compatible).
//!
//! The clock is the system's only wall-time source: it seeds the calendar shown
//! on the desktop, the timestamp written into audit snapshots and the validity
//! window the TLS client checks certificates against. It is read once at boot
//! and remembered, because reading it again from an interrupt path would race
//! with the update cycle for no gain — the kernel has no NTP client, so a
//! boot-time reading is as accurate as the platform gets.
//!
//! Boundaries, stated instead of implied: the chip is read through ports
//! `0x70`/`0x71`, so this only works where the legacy RTC is decoded (PC and
//! QEMU/VMware do); there is no century register probing, the year is taken as
//! `2000 + yy` for `yy < 70` and `1900 + yy` otherwise; no alarm, no periodic
//! interrupt and no daylight-saving handling.

use crate::sync::IrqLock;

const CMOS_ADDRESS: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

const REGISTER_SECONDS: u8 = 0x00;
const REGISTER_MINUTES: u8 = 0x02;
const REGISTER_HOURS: u8 = 0x04;
const REGISTER_DAY: u8 = 0x07;
const REGISTER_MONTH: u8 = 0x08;
const REGISTER_YEAR: u8 = 0x09;
const REGISTER_STATUS_A: u8 = 0x0a;
const REGISTER_STATUS_B: u8 = 0x0b;

/// Reading of the wall clock, kept for the lifetime of the boot.
#[derive(Clone, Copy)]
pub struct Reading {
    /// Unix seconds, UTC.
    pub unix: u64,
    /// Year, month, day, hour, minute and second as the chip reported them.
    pub fields: [u16; 6],
    /// Whether register B reported binary (1) or BCD (0) fields.
    pub binary: bool,
    /// Whether the chip runs in 24-hour (1) or 12-hour (0) mode.
    pub twenty_four_hour: bool,
}

static BOOT: IrqLock<Option<Reading>> = IrqLock::new(None);

fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("in al, dx", in("dx") port, out("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

fn outb(port: u16, value: u8) {
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}

fn read_register(register: u8) -> u8 {
    outb(CMOS_ADDRESS, register);
    inb(CMOS_DATA)
}

fn update_in_progress(status_a: u8) -> bool {
    status_a & 0x80 != 0
}

fn bcd_to_binary(value: u8) -> u8 {
    (value >> 4) * 10 + (value & 0x0f)
}

/// Reads the clock once, retrying until the chip is not mid-update and the two
/// readings agree.
///
/// Returns `None` when the fields are not a plausible date, which is how a
/// machine without a battery-backed RTC reports itself.
pub fn read() -> Option<Reading> {
    let mut previous: Option<[u8; 6]> = None;
    for _ in 0..8 {
        // Wait out an update in progress before touching the fields.
        let mut waits = 0u32;
        while update_in_progress(read_register(REGISTER_STATUS_A)) {
            waits += 1;
            if waits > 1_000_000 {
                return None;
            }
        }
        let status_b = read_register(REGISTER_STATUS_B);
        let fields = [
            read_register(REGISTER_SECONDS),
            read_register(REGISTER_MINUTES),
            read_register(REGISTER_HOURS),
            read_register(REGISTER_DAY),
            read_register(REGISTER_MONTH),
            read_register(REGISTER_YEAR),
        ];
        // A second reading that matches means the fields were not changing
        // underneath the first one.
        if previous == Some(fields) || update_in_progress(read_register(REGISTER_STATUS_A)) {
            let binary = status_b & 0x04 != 0;
            let twenty_four_hour = status_b & 0x02 != 0;
            let value = |raw: u8| if binary { raw } else { bcd_to_binary(raw) };
            let second = value(fields[0]);
            let minute = value(fields[1]);
            let raw_hour = fields[2] & 0x7f;
            let afternoon = !twenty_four_hour && fields[2] & 0x80 != 0;
            let mut hour = value(raw_hour);
            if !twenty_four_hour {
                if afternoon && hour != 12 {
                    hour += 12;
                } else if !afternoon && hour == 12 {
                    hour = 0;
                }
            }
            let day = value(fields[3]);
            let month = value(fields[4]);
            let year_raw = value(fields[5]);
            let year: u16 = if year_raw < 70 {
                2000 + year_raw as u16
            } else {
                1900 + year_raw as u16
            };
            if !(1..=12).contains(&month)
                || !(1..=31).contains(&day)
                || hour > 23
                || minute > 59
                || second > 59
            {
                return None;
            }
            let unix = unix_seconds(year, month, day, hour, minute, second);
            return Some(Reading {
                unix,
                fields: [
                    year,
                    month as u16,
                    day as u16,
                    hour as u16,
                    minute as u16,
                    second as u16,
                ],
                binary,
                twenty_four_hour,
            });
        }
        previous = Some(fields);
    }
    None
}

/// Reads the clock once and caches the result for the rest of the boot.
pub fn probe() -> Option<Reading> {
    let mut slot = BOOT.lock();
    if slot.is_none() {
        *slot = read();
    }
    *slot
}

/// Unix seconds from the boot-time reading, or `0` when no clock is present.
pub fn unix_now() -> u64 {
    probe().map(|reading| reading.unix).unwrap_or(0)
}

/// Seconds since midnight, UTC, advanced by the 100 Hz scheduler tick.
///
/// The chip is only read once, so the wall time after boot comes from the
/// periodic timer. That is the same source `unix_now`-style callers use, which
/// keeps the panel clock, the shell and the audit timestamps consistent.
fn seconds_of_day() -> Option<u32> {
    let reading = probe()?;
    let elapsed = crate::sched::timer_ticks() / 100;
    Some((reading.unix.saturating_add(elapsed) % 86_400) as u32)
}

/// Current UTC hour, minute and second, or `None` without a CMOS clock.
pub fn now_hms() -> Option<(u8, u8, u8)> {
    let seconds = seconds_of_day()?;
    Some((
        (seconds / 3_600) as u8,
        ((seconds % 3_600) / 60) as u8,
        (seconds % 60) as u8,
    ))
}

/// Current UTC hour and minute, the pair the desktop panel draws.
pub fn hour_minute() -> Option<(u8, u8)> {
    let (hour, minute, _) = now_hms()?;
    Some((hour, minute))
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: u16, month: u8, day: u8) -> i64 {
    let year = year as i64;
    let month = month as i64;
    let day = day as i64;
    let year = if month <= 2 { year - 1 } else { year };
    let era = year / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn unix_seconds(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> u64 {
    let days = days_from_civil(year, month, day).max(0);
    days as u64 * 86_400 + hour as u64 * 3_600 + minute as u64 * 60 + second as u64
}

/// Prints the clock and its provenance for the boot log.
pub fn selftest(serial: &mut vantheor_serial::SerialPort) {
    use core::fmt::Write;

    let _ = writeln!(serial, "{}", description());
}

/// The clock line the boot log and the shell both quote.
pub fn description() -> ClockSummary {
    ClockSummary { reading: probe() }
}

/// Formats the boot line, keeping the fields in one place.
pub struct ClockSummary {
    reading: Option<Reading>,
}

impl core::fmt::Display for ClockSummary {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.reading {
            Some(reading) => {
                let fields = reading.fields;
                write!(
                    formatter,
                    "VANTHEOR clock: source=cmos utc={:04}-{:02}-{:02}T{:02}:{:02}:{:02} unix={} \
                     binary={} hour24={} valid=1",
                    fields[0],
                    fields[1],
                    fields[2],
                    fields[3],
                    fields[4],
                    fields[5],
                    reading.unix,
                    reading.binary as u8,
                    reading.twenty_four_hour as u8
                )
            }
            None => write!(
                formatter,
                "VANTHEOR clock: source=none unix=0 valid=0 reason=no-plausible-date"
            ),
        }
    }
}
