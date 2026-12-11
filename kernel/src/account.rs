//! Account self-check: users, password hashing, lockout policy, groups and MFA.
//!
//! The boot provisions two development accounts and walks the whole state
//! machine: a wrong password, a correct password that starts an MFA challenge,
//! the one-time code that turns the challenge into a session, a group check, a
//! logout, three failures that lock an account, an administrative unlock, a
//! fail-closed account switch, and a password change that re-tests the policy.
//! Every counter in the summary line is read back from the account table, so the
//! line cannot claim a step that did not run.
//!
//! Scope: this is the kernel-side table and its boot evidence. There is no
//! on-disk account database, no login prompt on the console, and no per-user
//! file permissions yet; those depend on the user-mode session manager.

use core::fmt::Write;

use vantheor_account::{Stage, State, Users, totp};
use vantheor_serial::SerialPort;

use crate::audit;
use crate::sync::IrqLock;

/// Accounts the boot provisions; the summary line must report this many.
const PROVISIONED: usize = 2;

static USERS: IrqLock<Users> = IrqLock::new(Users::new());

/// Per-boot bytes for salts and the MFA secret.
///
/// The bytes come from the kernel entropy pool (`crate::entropy`), which is
/// seeded from RDRAND, cycle-counter jitter, the CMOS clock and the stack
/// before any device work starts. The label only separates the three draws.
fn seed(label: u8) -> [u8; 8] {
    let mut bytes = [0u8; 8];
    crate::entropy::fill(&mut bytes);
    bytes[0] ^= label;
    bytes
}

/// Provisions the account table and exercises every authentication path.
pub fn boot_check(serial: &mut SerialPort) -> Result<(), &'static str> {
    let mut users = USERS.lock();
    users
        .add("admin", "Adm1n-Pass", seed(1), &["admin", "audit"])
        .map_err(|_| "cannot register admin")?;
    users
        .add("guest", "Guest-2024", seed(2), &["users"])
        .map_err(|_| "cannot register guest")?;
    let secret = seed(3);
    users
        .enrol_mfa("admin", secret)
        .map_err(|_| "cannot enrol admin MFA")?;
    // The policy runs before a slot is taken, so a rejected password must leave
    // the table at its declared size.
    if users.add("weak", "nodigits", seed(4), &[]).is_ok() {
        return Err("password policy accepted a weak secret");
    }

    // The clock the account table sees is the 100 Hz scheduler tick, so a
    // lockout is expressed in the same unit as the soak report.
    let now = crate::sched::timer_ticks();

    // A wrong password is refused and counted.
    match users.login("admin", "Wrong-Pass1", now) {
        Err(vantheor_account::Error::BadPassword) => {}
        _ => return Err("wrong password was not refused"),
    }
    if users.failures("admin") != Some(1) {
        return Err("password failure was not counted");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR account: deny user=admin reason=bad-password failures=1"
    );
    audit::record(audit::Kind::Boot, "account", "deny-bad-password", audit::Status::Ok);

    // The right password only starts the challenge: no session yet.
    if users.login("admin", "Adm1n-Pass", now) != Ok(Stage::Challenge) {
        return Err("admin login did not ask for a one-time code");
    }
    if users.session().is_some() {
        return Err("MFA challenge opened a session before the code");
    }
    let _ = writeln!(serial, "VANTHEOR account: mfa user=admin state=challenge");

    // Answer with the code the provisioning secret produces for this step.
    let step = now / vantheor_account::MFA_STEP_TICKS;
    let code = totp(&secret, step);
    if users.verify(code, now).is_err() {
        return Err("valid one-time code was refused");
    }
    let session = users.session().ok_or("MFA code did not open a session")?;
    if users.session_user() != Some("admin") {
        return Err("session belongs to the wrong account");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR account: session user=admin since={} mfa=1",
        session.since()
    );
    audit::record(audit::Kind::Boot, "account", "login-admin-mfa", audit::Status::Ok);

    // Group membership decides authorization, not the account name.
    let audit_group = users.authorize("audit");
    let user_group = users.authorize("users");
    if !audit_group || user_group {
        return Err("group authorization disagrees with the group list");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR account: group user=admin audit=1 users=0"
    );

    if !users.logout() || users.session().is_some() {
        return Err("logout left a session behind");
    }
    let _ = writeln!(serial, "VANTHEOR account: logout session=none");

    // Three failures lock the account, and even the right password is refused
    // until the lockout deadline passes.
    for _ in 0..vantheor_account::MAX_FAILURES {
        let _ = users.login("guest", "Wrong-Pass1", now);
    }
    if users.login("guest", "Guest-2024", now) != Err(vantheor_account::Error::Locked) {
        return Err("locked account accepted its password");
    }
    let until = match users.state("guest", now) {
        Some(State::Locked { until }) => until,
        _ => return Err("account state is not locked"),
    };
    let _ = writeln!(
        serial,
        "VANTHEOR account: lockout user=guest failures={} until={until}",
        users.failures("guest").unwrap_or(0)
    );
    audit::record(audit::Kind::Boot, "account", "lockout-guest", audit::Status::Ok);

    // An administrative unlock clears the counter and lets the account back in.
    users.unlock("guest").map_err(|_| "cannot unlock guest")?;
    if users.login("guest", "Guest-2024", now) != Ok(Stage::Authenticated) {
        return Err("unlocked account still refuses its password");
    }
    let _ = writeln!(serial, "VANTHEOR account: unlock user=guest session=guest");

    // Switching re-authenticates; `admin` has MFA, so the switch is a challenge
    // that only the next step's code can complete.
    if users.switch("admin", "Adm1n-Pass", now) != Ok(Stage::Challenge) {
        return Err("switch did not ask for a one-time code");
    }
    if users.session().is_some() {
        return Err("switch kept the previous session during the challenge");
    }
    let later = now + vantheor_account::MFA_STEP_TICKS;
    let later_code = totp(&secret, later / vantheor_account::MFA_STEP_TICKS);
    if users.verify(later_code, later).is_err() {
        return Err("switch one-time code was refused");
    }
    if users.session_user() != Some("admin") {
        return Err("switch did not change the logged-in account");
    }
    let _ = writeln!(serial, "VANTHEOR account: switch from=guest to=admin mfa=1");

    // A password change has to prove the current secret and pass the policy.
    if users.set_password("guest", "Wrong-Pass1", "New-Pass99")
        != Err(vantheor_account::Error::BadPassword)
    {
        return Err("password change accepted a wrong current secret");
    }
    if !matches!(
        users.set_password("guest", "Guest-2024", "weak"),
        Err(vantheor_account::Error::WeakPassword(_))
    ) {
        return Err("password change accepted a weak secret");
    }
    users
        .set_password("guest", "Guest-2024", "New-Pass99")
        .map_err(|_| "password change refused a valid secret")?;
    if users.login("guest", "Guest-2024", now) != Err(vantheor_account::Error::BadPassword) {
        return Err("old password still works after the change");
    }
    if users.login("guest", "New-Pass99", now) != Ok(Stage::Authenticated) {
        return Err("new password was refused");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR account: password user=guest policy=rejected change=ok"
    );
    users.logout();

    // Every number printed here is read from the table itself.
    let _ = writeln!(
        serial,
        "VANTHEOR account: users={} logins={} denials={} lockouts={} policy={} challenges={} mfa={} session={}",
        users.len(),
        users.logins(),
        users.denials(),
        users.lockouts(),
        users.policy_rejections(),
        users.challenges(),
        users.mfa_logins(),
        if users.session().is_some() { "open" } else { "none" }
    );
    if users.len() != PROVISIONED {
        return Err("account table size mismatch");
    }
    if users.session().is_some() {
        return Err("boot left a session open");
    }
    Ok(())
}
