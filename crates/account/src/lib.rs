#![no_std]

//! User accounts, password hashing, lockout policy and MFA challenges.
//!
//! A fixed-size table holds named accounts. Each account stores a salted
//! SHA-256 password digest produced by an iterated chain, the groups it belongs
//! to, a failure counter with a lockout deadline, and an optional MFA secret.
//! Authentication is a state machine: a password check either opens a session
//! directly or hands back a [`Stage::Challenge`], which only the one-time code
//! path can turn into a session.
//!
//! Scope: policy and bookkeeping only. This crate does not read the clock, does
//! not generate entropy and does not persist anything; the caller supplies the
//! current tick, the per-account salt and the MFA secret, and is responsible for
//! storing them. Names are `&'static str` because the table never allocates.

use vantheor_integrity::{Digest, sha256};

/// Upper bound on registered accounts.
pub const MAX_USERS: usize = 8;
/// Upper bound on groups per account.
pub const MAX_GROUPS: usize = 4;
/// Bytes of per-account salt supplied by the caller.
pub const SALT_BYTES: usize = 8;
/// Bytes of MFA secret supplied by the caller.
pub const SECRET_BYTES: usize = 8;
/// Shortest accepted password.
pub const MIN_PASSWORD: usize = 8;
/// Longest accepted password.
pub const MAX_PASSWORD: usize = 64;
/// Consecutive password failures that lock an account.
pub const MAX_FAILURES: u8 = 3;
/// Ticks an account stays locked after [`MAX_FAILURES`] failures.
pub const LOCKOUT_TICKS: u64 = 100;
/// Ticks a pending MFA challenge stays answerable: one minute at 100 Hz, enough
/// for a person to read a code from a separate device and type it.
pub const CHALLENGE_TICKS: u64 = 60 * 100;
/// Ticks per MFA step: thirty seconds, the usual TOTP period.
pub const MFA_STEP_TICKS: u64 = 30 * 100;
/// Rounds of SHA-256 applied on top of the salted digest.
const HASH_ROUNDS: u32 = 512;
/// Modulus of the six-digit code space.
const CODE_SPACE: u32 = 1_000_000;

/// Why an account operation was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// [`MAX_USERS`] slots are already taken.
    TableFull,
    /// The name is empty and could never be matched.
    EmptyName,
    /// Another account already owns the name.
    DuplicateName,
    /// More than [`MAX_GROUPS`] names were supplied.
    TooManyGroups,
    /// The password violates [`check_password`]; the reason is the payload.
    WeakPassword(&'static str),
    /// No account has that name.
    UnknownUser,
    /// The password does not match.
    BadPassword,
    /// The account is locked out until the reported tick.
    Locked,
    /// No MFA challenge is pending, or the pending account has no secret.
    NotChallenged,
    /// The pending challenge outlived [`CHALLENGE_TICKS`].
    ChallengeExpired,
    /// The code matches no accepted step.
    BadCode,
    /// The code belongs to a step that was already used.
    ReplayedCode,
    /// Switching accounts needs a live session to switch from.
    NoSession,
    /// A switch named the account that is already logged in.
    SameUser,
}

/// Outcome of a password check.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// The password was enough; a session is open.
    Authenticated,
    /// The account has an MFA secret; answer with [`Users::verify`].
    Challenge,
}

/// Lifecycle state of one account at a point in time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Usable.
    Active,
    /// Locked until the given tick because of repeated failures.
    Locked { until: u64 },
}

impl State {
    /// Stable spelling used by boot logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Locked { .. } => "locked",
        }
    }
}

/// The account that is currently logged in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Session {
    user: usize,
    since: u64,
}

impl Session {
    /// Account index, which is also its registration order.
    pub const fn user(self) -> usize {
        self.user
    }
    /// Tick the session was opened at.
    pub const fn since(self) -> u64 {
        self.since
    }
}

#[derive(Clone, Copy)]
struct Entry {
    name: &'static str,
    salt: [u8; SALT_BYTES],
    digest: Digest,
    groups: [Option<&'static str>; MAX_GROUPS],
    group_count: usize,
    failures: u8,
    locked_until: u64,
    secret: Option<[u8; SECRET_BYTES]>,
    challenge_start: Option<u64>,
    /// Highest MFA step accepted so far, so a code cannot be replayed.
    last_step: Option<u64>,
}

impl Entry {
    const EMPTY: Self = Self {
        name: "",
        salt: [0; SALT_BYTES],
        digest: [0; 32],
        groups: [None; MAX_GROUPS],
        group_count: 0,
        failures: 0,
        locked_until: 0,
        secret: None,
        challenge_start: None,
        last_step: None,
    };
}

/// Account table plus the active session and challenge.
pub struct Users {
    entries: [Entry; MAX_USERS],
    count: usize,
    session: Option<Session>,
    /// Account waiting for its one-time code.
    pending: Option<usize>,
    logins: u32,
    denials: u32,
    lockouts: u32,
    policy: u32,
    challenges: u32,
    mfa: u32,
}

impl Default for Users {
    fn default() -> Self {
        Self::new()
    }
}

impl Users {
    /// Empty table with nobody logged in.
    pub const fn new() -> Self {
        Self {
            entries: [Entry::EMPTY; MAX_USERS],
            count: 0,
            session: None,
            pending: None,
            logins: 0,
            denials: 0,
            lockouts: 0,
            policy: 0,
            challenges: 0,
            mfa: 0,
        }
    }

    /// Number of registered accounts.
    pub const fn len(&self) -> usize {
        self.count
    }

    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Registers an account and returns its index.
    ///
    /// `salt` and `groups` come from the caller: this crate owns no clock and no
    /// entropy source, and the group list is what [`Self::in_group`] answers on.
    pub fn add(
        &mut self,
        name: &'static str,
        password: &str,
        salt: [u8; SALT_BYTES],
        groups: &[&'static str],
    ) -> Result<usize, Error> {
        if name.is_empty() {
            return Err(Error::EmptyName);
        }
        if self.index_of(name).is_some() {
            return Err(Error::DuplicateName);
        }
        if groups.len() > MAX_GROUPS || groups.iter().any(|group| group.is_empty()) {
            return Err(Error::TooManyGroups);
        }
        if self.count == MAX_USERS {
            return Err(Error::TableFull);
        }
        if let Err(reason) = check_password(name, password) {
            self.policy += 1;
            return Err(Error::WeakPassword(reason));
        }
        let mut entry = Entry::EMPTY;
        entry.name = name;
        entry.salt = salt;
        entry.digest = derive(&salt, password);
        for (slot, group) in groups.iter().enumerate() {
            entry.groups[slot] = Some(*group);
        }
        entry.group_count = groups.len();
        self.entries[self.count] = entry;
        self.count += 1;
        Ok(self.count - 1)
    }

    /// Turns on TOTP-style one-time codes for an account.
    pub fn enrol_mfa(
        &mut self,
        name: &str,
        secret: [u8; SECRET_BYTES],
    ) -> Result<(), Error> {
        let Some(index) = self.index_of(name) else {
            return Err(Error::UnknownUser);
        };
        self.entries[index].secret = Some(secret);
        self.entries[index].last_step = None;
        Ok(())
    }

    /// Checks a password and either opens a session or starts an MFA challenge.
    pub fn login(&mut self, name: &str, password: &str, now: u64) -> Result<Stage, Error> {
        self.authenticate(name, password, now)
    }

    /// Answers the pending MFA challenge with a six-digit code.
    pub fn verify(&mut self, code: u32, now: u64) -> Result<(), Error> {
        let Some(index) = self.pending else {
            self.denials += 1;
            return Err(Error::NotChallenged);
        };
        let Some(start) = self.entries[index].challenge_start else {
            self.pending = None;
            self.denials += 1;
            return Err(Error::NotChallenged);
        };
        if now > start.saturating_add(CHALLENGE_TICKS) {
            self.pending = None;
            self.entries[index].challenge_start = None;
            self.denials += 1;
            return Err(Error::ChallengeExpired);
        }
        let Some(secret) = self.entries[index].secret else {
            self.pending = None;
            self.entries[index].challenge_start = None;
            self.denials += 1;
            return Err(Error::NotChallenged);
        };
        // The previous step is accepted so a code entered just before the step
        // boundary still works; the replay check below keeps it single-use.
        let step = now / MFA_STEP_TICKS;
        let mut matched = None;
        for candidate in [step.saturating_sub(1), step] {
            if totp(&secret, candidate) == code {
                matched = Some(candidate);
            }
        }
        let Some(step) = matched else {
            self.denials += 1;
            return Err(Error::BadCode);
        };
        if matches!(self.entries[index].last_step, Some(last) if step <= last) {
            self.denials += 1;
            return Err(Error::ReplayedCode);
        }
        self.entries[index].last_step = Some(step);
        self.entries[index].challenge_start = None;
        self.pending = None;
        self.mfa += 1;
        self.open(index, now);
        Ok(())
    }

    /// Closes the session and any pending challenge; reports whether one was
    /// open.
    pub fn logout(&mut self) -> bool {
        let had = self.session.take().is_some();
        self.pending = None;
        had
    }

    /// Re-authenticates as another account.
    ///
    /// The current session is dropped before the new credentials are checked, so
    /// a failed switch leaves nobody logged in instead of keeping the old user
    /// alive behind a rejected request.
    pub fn switch(&mut self, name: &str, password: &str, now: u64) -> Result<Stage, Error> {
        let Some(session) = self.session else {
            self.denials += 1;
            return Err(Error::NoSession);
        };
        if self.entries[session.user].name == name {
            self.denials += 1;
            return Err(Error::SameUser);
        }
        self.session = None;
        self.pending = None;
        self.authenticate(name, password, now)
    }

    /// Replaces an account's password after proving the current one.
    pub fn set_password(&mut self, name: &str, current: &str, new: &str) -> Result<(), Error> {
        let Some(index) = self.index_of(name) else {
            self.denials += 1;
            return Err(Error::UnknownUser);
        };
        if !matches_password(&self.entries[index], current) {
            self.denials += 1;
            return Err(Error::BadPassword);
        }
        if let Err(reason) = check_password(name, new) {
            self.policy += 1;
            return Err(Error::WeakPassword(reason));
        }
        let salt = self.entries[index].salt;
        self.entries[index].digest = derive(&salt, new);
        Ok(())
    }

    /// Clears the failure counter and the lockout deadline.
    pub fn unlock(&mut self, name: &str) -> Result<(), Error> {
        let Some(index) = self.index_of(name) else {
            return Err(Error::UnknownUser);
        };
        self.entries[index].failures = 0;
        self.entries[index].locked_until = 0;
        Ok(())
    }

    /// State of an account at tick `now`.
    pub fn state(&self, name: &str, now: u64) -> Option<State> {
        let index = self.index_of(name)?;
        let entry = &self.entries[index];
        if entry.locked_until > now {
            Some(State::Locked {
                until: entry.locked_until,
            })
        } else {
            Some(State::Active)
        }
    }

    /// Consecutive failures recorded for an account.
    pub fn failures(&self, name: &str) -> Option<u8> {
        Some(self.entries[self.index_of(name)?].failures)
    }

    /// Whether an account is a member of `group`.
    pub fn in_group(&self, name: &str, group: &str) -> bool {
        let Some(index) = self.index_of(name) else {
            return false;
        };
        let entry = &self.entries[index];
        entry.groups[..entry.group_count]
            .iter()
            .flatten()
            .any(|member| *member == group)
    }

    /// Whether the logged-in account is a member of `group`.
    pub fn authorize(&self, group: &str) -> bool {
        let Some(session) = self.session else {
            return false;
        };
        self.in_group(self.entries[session.user].name, group)
    }

    /// The open session, if any.
    pub const fn session(&self) -> Option<Session> {
        self.session
    }

    /// Name of the logged-in account, if any.
    pub fn session_user(&self) -> Option<&'static str> {
        let session = self.session?;
        Some(self.entries[session.user].name)
    }

    /// Successful authentications since boot.
    pub const fn logins(&self) -> u32 {
        self.logins
    }
    /// Refused authentication attempts since boot.
    pub const fn denials(&self) -> u32 {
        self.denials
    }
    /// Accounts locked by the failure policy since boot.
    pub const fn lockouts(&self) -> u32 {
        self.lockouts
    }
    /// Passwords rejected by [`check_password`] since boot.
    pub const fn policy_rejections(&self) -> u32 {
        self.policy
    }
    /// MFA challenges started since boot.
    pub const fn challenges(&self) -> u32 {
        self.challenges
    }
    /// MFA challenges answered correctly since boot.
    pub const fn mfa_logins(&self) -> u32 {
        self.mfa
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.entries[..self.count]
            .iter()
            .position(|entry| entry.name == name)
    }

    fn open(&mut self, index: usize, now: u64) {
        self.session = Some(Session { user: index, since: now });
        self.logins += 1;
    }

    fn authenticate(&mut self, name: &str, password: &str, now: u64) -> Result<Stage, Error> {
        let Some(index) = self.index_of(name) else {
            self.denials += 1;
            return Err(Error::UnknownUser);
        };
        if self.entries[index].locked_until > now {
            self.denials += 1;
            return Err(Error::Locked);
        }
        if !matches_password(&self.entries[index], password) {
            self.denials += 1;
            let entry = &mut self.entries[index];
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= MAX_FAILURES {
                entry.locked_until = now.saturating_add(LOCKOUT_TICKS);
                self.lockouts += 1;
                return Err(Error::Locked);
            }
            return Err(Error::BadPassword);
        }
        self.entries[index].failures = 0;
        self.entries[index].locked_until = 0;
        if self.entries[index].secret.is_some() {
            self.entries[index].challenge_start = Some(now);
            self.pending = Some(index);
            self.session = None;
            self.challenges += 1;
            return Ok(Stage::Challenge);
        }
        self.open(index, now);
        Ok(Stage::Authenticated)
    }
}

/// Password policy: length, one letter, one digit, no control or space bytes,
/// and not the account's own name.
pub fn check_password(name: &str, password: &str) -> Result<(), &'static str> {
    let bytes = password.as_bytes();
    if bytes.len() < MIN_PASSWORD {
        return Err("shorter than 8 bytes");
    }
    if bytes.len() > MAX_PASSWORD {
        return Err("longer than 64 bytes");
    }
    let mut digit = false;
    let mut letter = false;
    for &byte in bytes {
        if byte.is_ascii_control() {
            return Err("control character");
        }
        if byte == b' ' {
            return Err("space");
        }
        digit |= byte.is_ascii_digit();
        letter |= byte.is_ascii_alphabetic();
    }
    if !digit {
        return Err("no digit");
    }
    if !letter {
        return Err("no letter");
    }
    if password == name {
        return Err("equals the user name");
    }
    Ok(())
}

/// Six-digit code for `step`, derived from the account secret.
///
/// This is the provisioning half of the MFA loop: the verifier stores only the
/// secret, and the boot self-check recomputes the code the way an authenticator
/// app would.
pub fn totp(secret: &[u8; SECRET_BYTES], step: u64) -> u32 {
    let mut message = [0u8; SECRET_BYTES + 8];
    message[..SECRET_BYTES].copy_from_slice(secret);
    message[SECRET_BYTES..].copy_from_slice(&step.to_be_bytes());
    let digest = sha256(&message);
    let word = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    word % CODE_SPACE
}

fn derive(salt: &[u8; SALT_BYTES], password: &str) -> Digest {
    let bytes = password.as_bytes();
    let mut buffer = [0u8; SALT_BYTES + MAX_PASSWORD];
    buffer[..SALT_BYTES].copy_from_slice(salt);
    let take = bytes.len().min(MAX_PASSWORD);
    buffer[SALT_BYTES..SALT_BYTES + take].copy_from_slice(&bytes[..take]);
    let mut digest = sha256(&buffer[..SALT_BYTES + take]);
    for _ in 0..HASH_ROUNDS {
        let mut chain = [0u8; 32 + SALT_BYTES];
        chain[..32].copy_from_slice(&digest);
        chain[32..].copy_from_slice(salt);
        digest = sha256(&chain);
    }
    digest
}

fn matches_password(entry: &Entry, password: &str) -> bool {
    derive(&entry.salt, password) == entry.digest
}

#[cfg(test)]
mod tests {
    use super::*;

    const SALT: [u8; SALT_BYTES] = *b"vantheor";
    const SECRET: [u8; SECRET_BYTES] = *b"otp-key!";

    fn table() -> Users {
        let mut users = Users::new();
        users
            .add("admin", "Adm1n-Pass", SALT, &["admin", "audit"])
            .unwrap();
        users
            .add("guest", "Guest-2024", [7u8; SALT_BYTES], &["users"])
            .unwrap();
        users
    }

    #[test]
    fn registers_and_logs_in_without_mfa() {
        let mut users = table();
        assert_eq!(users.len(), 2);
        assert_eq!(users.login("guest", "Guest-2024", 10), Ok(Stage::Authenticated));
        let session = users.session().unwrap();
        assert_eq!(session.user(), 1);
        assert_eq!(session.since(), 10);
        assert_eq!(users.session_user(), Some("guest"));
        assert_eq!(users.logins(), 1);
        assert_eq!(users.denials(), 0);
    }

    #[test]
    fn wrong_password_counts_and_clears_on_success() {
        let mut users = table();
        assert_eq!(users.login("guest", "Guest-2025", 1), Err(Error::BadPassword));
        assert_eq!(users.failures("guest"), Some(1));
        assert_eq!(users.session(), None);
        assert_eq!(users.login("guest", "Guest-2024", 2), Ok(Stage::Authenticated));
        assert_eq!(users.failures("guest"), Some(0));
        assert_eq!(users.denials(), 1);
    }

    #[test]
    fn third_failure_locks_and_expiry_allows_login() {
        let mut users = table();
        assert_eq!(users.login("guest", "nope-0000", 1), Err(Error::BadPassword));
        assert_eq!(users.login("guest", "nope-0000", 2), Err(Error::BadPassword));
        assert_eq!(users.login("guest", "nope-0000", 3), Err(Error::Locked));
        assert_eq!(users.failures("guest"), Some(3));
        assert_eq!(users.lockouts(), 1);
        assert_eq!(
            users.state("guest", 3),
            Some(State::Locked { until: 3 + LOCKOUT_TICKS })
        );
        // Even the right password is refused until the lockout deadline.
        assert_eq!(users.login("guest", "Guest-2024", 50), Err(Error::Locked));
        let deadline = 3 + LOCKOUT_TICKS;
        assert_eq!(users.login("guest", "Guest-2024", deadline), Ok(Stage::Authenticated));
        assert_eq!(users.failures("guest"), Some(0));
        assert_eq!(users.state("guest", deadline), Some(State::Active));
        assert_eq!(State::Locked { until: 1 }.as_str(), "locked");
        assert_eq!(State::Active.as_str(), "active");
    }

    #[test]
    fn unlock_clears_the_lockout_early() {
        let mut users = table();
        for tick in 0..MAX_FAILURES as u64 {
            users.login("guest", "bad-pass1", tick).unwrap_err();
        }
        assert_eq!(users.login("guest", "Guest-2024", 5), Err(Error::Locked));
        users.unlock("guest").unwrap();
        assert_eq!(users.login("guest", "Guest-2024", 5), Ok(Stage::Authenticated));
    }

    #[test]
    fn password_policy_rejects_weak_secrets() {
        assert_eq!(check_password("guest", "short1A"), Err("shorter than 8 bytes"));
        assert_eq!(
            check_password("guest", "allletters"),
            Err("no digit")
        );
        assert_eq!(check_password("guest", "12345678"), Err("no letter"));
        assert_eq!(check_password("guest", "has space 1"), Err("space"));
        assert_eq!(check_password("guest", "has\ttab1"), Err("control character"));
        assert_eq!(
            check_password("guest", "guest"),
            Err("shorter than 8 bytes")
        );
        let long = "a1".repeat(40);
        assert_eq!(check_password("guest", &long), Err("longer than 64 bytes"));
        assert_eq!(check_password("guest", "Good-Pass1"), Ok(()));

        let mut users = table();
        assert_eq!(
            users.add("weak", "nodigitshere", [1; SALT_BYTES], &[]),
            Err(Error::WeakPassword("no digit"))
        );
        assert_eq!(users.policy_rejections(), 1);
        assert_eq!(users.len(), 2);
    }

    #[test]
    fn groups_gate_authorization() {
        let mut users = table();
        assert!(users.in_group("admin", "audit"));
        assert!(!users.in_group("guest", "audit"));
        assert!(!users.in_group("nobody", "audit"));
        // No session: nothing is authorized.
        assert!(!users.authorize("users"));
        users.login("guest", "Guest-2024", 0).unwrap();
        assert!(users.authorize("users"));
        assert!(!users.authorize("admin"));
        users.login("admin", "Adm1n-Pass", 1).unwrap();
        // `admin` was registered without a secret here, so the password alone
        // opens the session and the group list is what authorizes work.
        assert_eq!(users.session_user(), Some("admin"));
        assert!(users.authorize("admin"));
        assert!(users.authorize("audit"));
        assert!(!users.authorize("users"));
    }

    #[test]
    fn mfa_challenge_then_code_opens_the_session() {
        let mut users = table();
        users.enrol_mfa("admin", SECRET).unwrap();
        assert_eq!(users.login("admin", "Adm1n-Pass", 0), Ok(Stage::Challenge));
        assert_eq!(users.session(), None);
        assert_eq!(users.challenges(), 1);
        // One step later is still inside the challenge window.
        let now = MFA_STEP_TICKS;
        let code = totp(&SECRET, 1);
        assert_eq!(users.verify(code, now), Ok(()));
        assert_eq!(users.session_user(), Some("admin"));
        assert_eq!(users.mfa_logins(), 1);
        assert_eq!(users.logins(), 1);
    }

    #[test]
    fn wrong_code_keeps_the_challenge_and_bad_state_is_refused() {
        let mut users = table();
        users.enrol_mfa("admin", SECRET).unwrap();
        assert_eq!(users.verify(123456, 0), Err(Error::NotChallenged));
        users.login("admin", "Adm1n-Pass", 0).unwrap();
        let wrong = (totp(&SECRET, 0) + 1) % CODE_SPACE;
        assert_eq!(users.verify(wrong, 0), Err(Error::BadCode));
        // Still answerable with the right code afterwards.
        assert_eq!(users.verify(totp(&SECRET, 0), 0), Ok(()));
        assert_eq!(users.session_user(), Some("admin"));
        assert_eq!(users.denials(), 2);
    }

    #[test]
    fn challenge_expires_and_the_code_cannot_be_replayed() {
        let mut users = table();
        users.enrol_mfa("admin", SECRET).unwrap();
        users.login("admin", "Adm1n-Pass", 0).unwrap();
        assert_eq!(
            users.verify(totp(&SECRET, 2), CHALLENGE_TICKS + 1),
            Err(Error::ChallengeExpired)
        );
        assert_eq!(users.session(), None);
        // A fresh challenge at a later step succeeds once.
        let now = 4 * MFA_STEP_TICKS;
        users.login("admin", "Adm1n-Pass", now).unwrap();
        assert_eq!(users.verify(totp(&SECRET, 4), now), Ok(()));
        users.logout();
        users.login("admin", "Adm1n-Pass", now + 1).unwrap();
        assert_eq!(
            users.verify(totp(&SECRET, 4), now + 1),
            Err(Error::ReplayedCode)
        );
        assert_eq!(users.session(), None);
        // The next step is accepted because it is newer.
        assert_eq!(users.verify(totp(&SECRET, 5), now + MFA_STEP_TICKS), Ok(()));
    }

    #[test]
    fn switch_requires_a_session_and_fails_closed() {
        let mut users = table();
        assert_eq!(
            users.switch("guest", "Guest-2024", 0),
            Err(Error::NoSession)
        );
        users.login("guest", "Guest-2024", 0).unwrap();
        assert_eq!(users.switch("guest", "Guest-2024", 1), Err(Error::SameUser));
        // A bad password drops the previous session instead of keeping it.
        assert_eq!(users.switch("admin", "wrong-pass9", 1), Err(Error::BadPassword));
        assert_eq!(users.session(), None);
        users.login("guest", "Guest-2024", 2).unwrap();
        users.enrol_mfa("admin", SECRET).unwrap();
        assert_eq!(users.switch("admin", "Adm1n-Pass", 2), Ok(Stage::Challenge));
        assert_eq!(users.session(), None);
        assert_eq!(users.verify(totp(&SECRET, 0), 2), Ok(()));
        assert_eq!(users.session_user(), Some("admin"));
        // guest logged in twice; the admin switch is the third session.
        assert_eq!(users.logins(), 3);
    }

    #[test]
    fn password_change_needs_the_current_secret() {
        let mut users = table();
        assert_eq!(
            users.set_password("guest", "Guest-2023", "New-Pass99"),
            Err(Error::BadPassword)
        );
        assert_eq!(
            users.set_password("guest", "Guest-2024", "weak"),
            Err(Error::WeakPassword("shorter than 8 bytes"))
        );
        assert_eq!(users.policy_rejections(), 1);
        assert_eq!(
            users.set_password("guest", "Guest-2024", "New-Pass99"),
            Ok(())
        );
        assert_eq!(users.login("guest", "Guest-2024", 0), Err(Error::BadPassword));
        assert_eq!(users.login("guest", "New-Pass99", 1), Ok(Stage::Authenticated));
        assert!(users.logout());
        assert!(!users.logout());
    }

    #[test]
    fn rejects_empty_duplicate_and_overflowing_registrations() {
        let mut users = Users::new();
        assert_eq!(
            users.add("", "Good-Pass1", SALT, &[]),
            Err(Error::EmptyName)
        );
        users.add("one", "Good-Pass1", SALT, &[]).unwrap();
        assert_eq!(
            users.add("one", "Good-Pass1", SALT, &[]),
            Err(Error::DuplicateName)
        );
        assert_eq!(
            users.add("wide", "Good-Pass1", SALT, &["a", "b", "c", "d", "e"]),
            Err(Error::TooManyGroups)
        );
        const FILLER: [&str; MAX_USERS] = ["u0", "u1", "u2", "u3", "u4", "u5", "u6", "u7"];
        for name in &FILLER[1..MAX_USERS] {
            users.add(name, "Good-Pass1", SALT, &[]).unwrap();
        }
        assert_eq!(users.len(), MAX_USERS);
        assert_eq!(
            users.add("full", "Good-Pass1", SALT, &[]),
            Err(Error::TableFull)
        );
    }

    #[test]
    fn unknown_names_report_nothing() {
        let mut users = table();
        assert_eq!(users.state("root", 0), None);
        assert_eq!(users.failures("root"), None);
        assert_eq!(users.unlock("root"), Err(Error::UnknownUser));
        assert_eq!(users.session_user(), None);
        assert_eq!(users.session(), None);
        assert!(!users.is_empty());
        assert!(Users::new().is_empty());
    }

    #[test]
    fn totp_codes_change_per_step_and_stay_six_digits() {
        let first = totp(&SECRET, 0);
        assert!(first < CODE_SPACE);
        assert_ne!(first, totp(&SECRET, 1));
        assert_ne!(totp(&SECRET, 0), totp(b"otherkey", 0));
        assert_eq!(totp(&SECRET, 9), totp(&SECRET, 9));
    }
}
