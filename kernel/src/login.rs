//! Lock screen: the desktop stops accepting input until a password and the
//! one-time code are accepted.
//!
//! The account table here is separate from the boot self-test's table: that one
//! deliberately fails logins, locks an account and logs out, and the lock screen
//! must not inherit any of it. `lock` from the shell, an idle period, or the API
//! put the screen up; while it is up the compositor draws the overlay and the
//! session routes every key here instead of to the windows.
//!
//! Development boundary: after a correct password the current one-time code is
//! printed on the serial console, because the test harness has no separate
//! authenticator. A production build would deliver the code out of band; that
//! print is the only reason MFA can be answered from the console here.

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

use vantheor_account::{Stage, Users, totp};
use vantheor_serial::SerialPort;

use crate::sync::IrqLock;

const PASSWORD_MAX: usize = 32;
const CODE_DIGITS: u8 = 6;
/// Idle limit in 100 Hz scheduler ticks: one minute by default.
const IDLE_DEFAULT: u64 = 60 * 100;
/// The account the lock screen authenticates.
const USER: &str = "admin";
/// Development password, the same one the boot account probe uses.
const PASSWORD: &str = "Adm1n-Pass";

/// Prompt shown for each stage.
pub const STAGE_PASSWORD: u8 = 0;
pub const STAGE_CODE: u8 = 1;

struct Login {
    users: Users,
    secret: [u8; 8],
    locked: AtomicBool,
    stage: u8,
    password: [u8; PASSWORD_MAX],
    password_len: usize,
    code: u32,
    digits: u8,
    failures: u8,
    /// The account is locked out until reboot: attempts are refused.
    locked_out: bool,
    /// Last message code, mapped to text by [`message`].
    message: u8,
    idle_limit: u64,
    idle: u64,
    last_tick: u64,
}

/// Message codes, so the state keeps no strings and the compositor can map them.
pub const MESSAGE_NONE: u8 = 0;
pub const MESSAGE_WRONG: u8 = 1;
pub const MESSAGE_LOCKED: u8 = 2;
pub const MESSAGE_CODE_SENT: u8 = 3;
pub const MESSAGE_CODE_BAD: u8 = 4;

static LOGIN: IrqLock<Login> = IrqLock::new(Login {
    users: Users::new(),
    secret: [0; 8],
    locked: AtomicBool::new(false),
    stage: STAGE_PASSWORD,
    password: [0; PASSWORD_MAX],
    password_len: 0,
    code: 0,
    digits: 0,
    failures: 0,
    locked_out: false,
    message: MESSAGE_NONE,
    idle_limit: IDLE_DEFAULT,
    idle: 0,
    last_tick: 0,
});

/// Provisions the lock-screen account. Called once, after entropy is available.
pub fn init() {
    let mut salt = [0u8; 8];
    crate::entropy::fill(&mut salt);
    let mut secret = [0u8; 8];
    crate::entropy::fill(&mut secret);
    let mut users = Users::new();
    let _ = users.add(USER, PASSWORD, salt, &["admin"]);
    let _ = users.enrol_mfa(USER, secret);
    let mut login = LOGIN.lock();
    login.users = users;
    login.secret = secret;
    login.last_tick = crate::sched::timer_ticks();
}

pub fn locked() -> bool {
    LOGIN.lock().locked.load(Ordering::SeqCst)
}

/// Puts the lock screen up. Safe to call when already locked.
pub fn lock(reason: &str) {
    {
        let mut login = LOGIN.lock();
        login.locked.store(true, Ordering::SeqCst);
        login.stage = STAGE_PASSWORD;
        login.password_len = 0;
        login.digits = 0;
        login.code = 0;
        login.message = MESSAGE_NONE;
        login.idle = 0;
        login.last_tick = crate::sched::timer_ticks();
    }
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR session: locked reason={reason}");
}

/// Counts idle time while the desktop is unlocked and locks it at the limit.
/// Returns true when this call raised the lock screen.
pub fn tick(now: u64) -> bool {
    let mut login = LOGIN.lock();
    let elapsed = now.saturating_sub(login.last_tick);
    login.last_tick = now;
    if login.locked.load(Ordering::SeqCst) {
        // A code stage nobody answers falls back to the password field. Without
        // this the screen stayed on "enter the code" forever, because the only
        // way to reach the password stage was a fresh lock.
        if login.stage == STAGE_CODE {
            login.idle = login.idle.saturating_add(elapsed);
            if login.idle >= login.idle_limit {
                login.stage = STAGE_PASSWORD;
                login.password_len = 0;
                login.digits = 0;
                login.code = 0;
                login.message = MESSAGE_NONE;
                login.idle = 0;
                return true;
            }
        }
        return false;
    }
    login.idle = login.idle.saturating_add(elapsed);
    if login.idle < login.idle_limit {
        return false;
    }
    login.locked.store(true, Ordering::SeqCst);
    login.stage = STAGE_PASSWORD;
    login.password_len = 0;
    login.digits = 0;
    login.message = MESSAGE_NONE;
    drop(login);
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR session: locked reason=idle");
    true
}

/// Resets the idle counter; every input event counts as activity.
pub fn activity() {
    let mut login = LOGIN.lock();
    login.idle = 0;
    login.last_tick = crate::sched::timer_ticks();
}

/// Sets the idle limit in seconds (`0` disables the timeout).
pub fn set_timeout(seconds: u64) {
    let mut login = LOGIN.lock();
    login.idle_limit = seconds.saturating_mul(100);
    login.idle = 0;
}

pub fn timeout_seconds() -> u64 {
    LOGIN.lock().idle_limit / 100
}

/// Feeds one scancode to the lock screen. Only letters, digits, dash and Enter
/// matter; other keys are ignored so a stray modifier cannot unlock a stage.
pub fn key(scancode: u8, shift: bool) {
    let mut login = LOGIN.lock();
    if !login.locked.load(Ordering::SeqCst) {
        return;
    }
    match scancode {
        // Escape leaves the code stage. A challenge that was mistyped, or whose
        // thirty-second window closed while the user was reading the console,
        // must not strand the screen: the password field comes back and the next
        // accepted password prints a fresh code.
        0x01 => {
            if login.stage == STAGE_CODE {
                login.stage = STAGE_PASSWORD;
                login.password_len = 0;
                login.digits = 0;
                login.code = 0;
                login.message = MESSAGE_NONE;
            }
        }
        0x0e => {
            if login.stage == STAGE_PASSWORD {
                login.password_len = login.password_len.saturating_sub(1);
            } else {
                login.digits = login.digits.saturating_sub(1);
                login.code /= 10;
            }
        }
        0x1c => {
            if login.stage == STAGE_PASSWORD {
                submit_password(&mut login);
            } else {
                submit_code(&mut login);
            }
        }
        code => {
            if let Some(ch) = crate::input::char_for(code, shift) {
                if login.stage == STAGE_PASSWORD {
                    let accept = ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_';
                    if accept && login.password_len < PASSWORD_MAX {
                        let index = login.password_len;
                        login.password[index] = ch;
                        login.password_len += 1;
                    }
                } else if ch.is_ascii_digit() && login.digits < CODE_DIGITS {
                    login.code = login.code * 10 + u32::from(ch - b'0');
                    login.digits += 1;
                }
            }
        }
    }
}

fn submit_password(login: &mut Login) {
    if login.locked_out {
        login.message = MESSAGE_LOCKED;
        return;
    }
    let text = core::str::from_utf8(&login.password[..login.password_len]).unwrap_or("");
    let now = crate::sched::timer_ticks();
    let result = login.users.login(USER, text, now);
    login.password_len = 0;
    match result {
        Ok(Stage::Challenge) => {
            login.stage = STAGE_CODE;
            login.digits = 0;
            login.code = 0;
            login.message = MESSAGE_CODE_SENT;
            let step = now / vantheor_account::MFA_STEP_TICKS;
            let code = totp(&login.secret, step);
            let _guard = crate::sync::SERIAL_LOCK.lock();
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR login: challenge user={USER} step={step} code={code:06}"
            );
        }
        Ok(_) => unlock(login),
        Err(vantheor_account::Error::Locked) => {
            login.locked_out = true;
            login.message = MESSAGE_LOCKED;
            let failures = login.failures.max(vantheor_account::MAX_FAILURES as u8);
            log_outcome("lockout", failures);
        }
        Err(_) => {
            login.failures = login.failures.saturating_add(1);
            login.message = MESSAGE_WRONG;
            let failures = login.failures;
            // The account crate locks the account on the policy limit; report
            // it here so the screen and the log agree without waiting a turn.
            let locked_out = login.users.failures(USER).unwrap_or(0)
                >= vantheor_account::MAX_FAILURES;
            login.locked_out = locked_out;
            log_outcome("deny", failures);
            if locked_out {
                log_outcome("lockout", failures);
            }
        }
    }
}

fn submit_code(login: &mut Login) {
    if login.locked_out {
        login.message = MESSAGE_LOCKED;
        return;
    }
    if login.digits < CODE_DIGITS {
        login.message = MESSAGE_CODE_BAD;
        return;
    }
    let now = crate::sched::timer_ticks();
    let result = login.users.verify(login.code, now);
    login.digits = 0;
    login.code = 0;
    match result {
        Ok(()) => unlock(login),
        Err(vantheor_account::Error::Locked) => {
            login.locked_out = true;
            login.message = MESSAGE_LOCKED;
            let failures = login.failures.max(vantheor_account::MAX_FAILURES as u8);
            log_outcome("lockout", failures);
        }
        Err(_) => {
            login.message = MESSAGE_CODE_BAD;
            // Print the code for the step the retry will be checked against. The
            // challenge is only thirty seconds long, so a code read off the log
            // after that has expired — retrying must not need the password again,
            // and without this the screen had no way forward at all.
            let now = crate::sched::timer_ticks();
            let step = now / vantheor_account::MFA_STEP_TICKS;
            let code = totp(&login.secret, step);
            let _guard = crate::sync::SERIAL_LOCK.lock();
            let mut serial = unsafe { SerialPort::com1() };
            let _ = writeln!(
                serial,
                "VANTHEOR login: code-retry user={USER} step={step} code={code:06}"
            );
            drop(_guard);
            log_outcome("code-deny", 0);
        }
    }
}

fn unlock(login: &mut Login) {
    login.locked.store(false, Ordering::SeqCst);
    login.stage = STAGE_PASSWORD;
    login.message = MESSAGE_NONE;
    login.failures = 0;
    login.locked_out = false;
    login.idle = 0;
    login.last_tick = crate::sched::timer_ticks();
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR session: login ok user={USER} mfa=1"
    );
}

fn log_outcome(what: &str, failures: u8) {
    let _guard = crate::sync::SERIAL_LOCK.lock();
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR login: {what} user={USER} failures={failures} locked=1"
    );
}

pub fn stage() -> u8 {
    LOGIN.lock().stage
}

pub fn message() -> &'static str {
    match LOGIN.lock().message {
        MESSAGE_WRONG => "WRONG PASSWORD",
        MESSAGE_LOCKED => "ACCOUNT LOCKED - REBOOT TO TRY AGAIN",
        MESSAGE_CODE_SENT => "ONE-TIME CODE ON THE SERIAL CONSOLE",
        MESSAGE_CODE_BAD => "INVALID OR EXPIRED CODE - ESC FOR PASSWORD",
        _ => "",
    }
}

/// Copies the masked password into `out`, returning the number of characters.
pub fn masked(out: &mut [u8]) -> usize {
    let login = LOGIN.lock();
    let len = login.password_len.min(out.len());
    for slot in out.iter_mut().take(len) {
        *slot = b'*';
    }
    len
}

/// Copies the digits entered for the one-time code, returning their count.
pub fn code_digits(out: &mut [u8]) -> usize {
    let login = LOGIN.lock();
    let len = (login.digits as usize).min(out.len());
    let text = login.code;
    for index in 0..len {
        let divisor = 10u32.pow((len - index - 1) as u32);
        out[index] = b'0' + ((text / divisor) % 10) as u8;
    }
    len
}

pub fn user() -> &'static str {
    USER
}
