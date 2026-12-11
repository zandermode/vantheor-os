#![no_std]

//! Capability tokens for IPC endpoints.
//!
//! A [`Table`] owns a fixed set of slots. [`Table::grant`] returns a
//! [`Capability`] token that names one slot and the generation it held, so a
//! token is only usable while that exact slot generation is live: revoking a
//! capability bumps the generation, and the same number can never be handed out
//! twice. [`Table::check`] is the only way to turn a token into an endpoint, and
//! it refuses a token whose slot was revoked, whose generation is stale, or
//! whose rights do not cover the request.
//!
//! Scope: rights bookkeeping inside one process. Tokens are plain integers, not
//! unforgeable kernel references, and the table does not decide who is allowed to
//! grant; the caller owns that policy and the transport that carries a token.

/// Slots a table holds.
pub const MAX_CAPABILITIES: usize = 16;
/// Right to read from the endpoint.
pub const READ: u8 = 1 << 0;
/// Right to write to the endpoint.
pub const WRITE: u8 = 1 << 1;
/// Right to derive a narrower capability.
pub const GRANT: u8 = 1 << 2;
/// Every right this crate defines.
pub const ALL: u8 = READ | WRITE | GRANT;

/// A token naming one live slot generation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Capability {
    slot: usize,
    generation: u32,
    endpoint: u16,
    rights: u8,
}

impl Capability {
    /// Endpoint the token refers to.
    pub const fn endpoint(&self) -> u16 {
        self.endpoint
    }

    /// Rights the token carries.
    pub const fn rights(&self) -> u8 {
        self.rights
    }
}

/// Why a grant, derivation or check was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No free slot is left.
    Exhausted,
    /// The token asks for rights outside [`ALL`], or for none at all.
    BadRights,
    /// The slot never held a capability.
    Unknown,
    /// The slot was revoked, or now holds a later generation.
    Revoked,
    /// The token does not carry every requested right.
    Denied,
    /// A derived capability asked for rights the source does not carry.
    Escalation,
    /// The source token belongs to another endpoint.
    EndpointMismatch,
}

#[derive(Clone, Copy)]
struct Slot {
    used: bool,
    generation: u32,
    endpoint: u16,
    rights: u8,
}

impl Slot {
    const EMPTY: Self = Self {
        used: false,
        generation: 0,
        endpoint: 0,
        rights: 0,
    };
}

/// Fixed table of capability slots.
pub struct Table {
    slots: [Slot; MAX_CAPABILITIES],
    grants: usize,
    denials: usize,
}

impl Table {
    pub const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; MAX_CAPABILITIES],
            grants: 0,
            denials: 0,
        }
    }

    /// Creates a capability for `endpoint` carrying `rights`.
    pub fn grant(&mut self, endpoint: u16, rights: u8) -> Result<Capability, Error> {
        if rights == 0 || rights & !ALL != 0 {
            return Err(Error::BadRights);
        }
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.used)
            .ok_or(Error::Exhausted)?;
        let generation = self.slots[index].generation.wrapping_add(1);
        self.slots[index] = Slot {
            used: true,
            generation,
            endpoint,
            rights,
        };
        self.grants += 1;
        Ok(Capability {
            slot: index,
            generation,
            endpoint,
            rights,
        })
    }

    /// Returns the endpoint behind `token` if it carries every right in `needed`.
    pub fn check(&mut self, token: &Capability, needed: u8) -> Result<u16, Error> {
        let slot = self.slots.get(token.slot).ok_or(Error::Unknown)?;
        if slot.generation == 0 {
            // The slot never held a capability, so the token cannot be one.
            return Err(Error::Unknown);
        }
        if !slot.used || slot.generation != token.generation {
            self.denials += 1;
            return Err(Error::Revoked);
        }
        if needed != 0 && slot.rights & needed != needed {
            self.denials += 1;
            return Err(Error::Denied);
        }
        Ok(slot.endpoint)
    }

    /// Derives a capability with a subset of the source rights.
    ///
    /// The source must carry [`GRANT`], the requested rights must be a subset of
    /// the source rights, and the derived token belongs to the same endpoint.
    pub fn derive(&mut self, token: &Capability, rights: u8) -> Result<Capability, Error> {
        let endpoint = self.check(token, GRANT)?;
        if rights == 0 || rights & !ALL != 0 {
            return Err(Error::BadRights);
        }
        if rights & !token.rights != 0 {
            return Err(Error::Escalation);
        }
        if endpoint != token.endpoint {
            return Err(Error::EndpointMismatch);
        }
        self.grant(endpoint, rights)
    }

    /// Invalidates the slot `token` names.
    pub fn revoke(&mut self, token: &Capability) -> Result<(), Error> {
        let slot = self.slots.get_mut(token.slot).ok_or(Error::Unknown)?;
        if slot.generation == 0 {
            return Err(Error::Unknown);
        }
        if !slot.used || slot.generation != token.generation {
            return Err(Error::Revoked);
        }
        slot.used = false;
        // The generation stays: the next grant on this slot must not match a
        // token minted before the revocation.
        self.denials += 1;
        Ok(())
    }

    /// Invalidates every capability for `endpoint` and returns how many were
    /// live.
    pub fn revoke_endpoint(&mut self, endpoint: u16) -> usize {
        let mut revoked = 0;
        for slot in self.slots.iter_mut() {
            if slot.used && slot.endpoint == endpoint {
                slot.used = false;
                revoked += 1;
            }
        }
        self.denials += revoked;
        revoked
    }

    /// Live capabilities for `endpoint`.
    pub fn live(&self, endpoint: u16) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.used && slot.endpoint == endpoint)
            .count()
    }

    /// Successful grants since the table was created.
    pub fn grants(&self) -> usize {
        self.grants
    }

    /// Refused checks and revocations since the table was created.
    pub fn denials(&self) -> usize {
        self.denials
    }
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_then_check_returns_the_endpoint() {
        let mut table = Table::new();
        let token = table.grant(7, READ | WRITE).expect("grant");
        assert_eq!(token.endpoint(), 7);
        assert_eq!(table.check(&token, READ), Ok(7));
        assert_eq!(table.check(&token, READ | WRITE), Ok(7));
        assert_eq!(table.check(&token, 0), Ok(7));
        assert_eq!(table.live(7), 1);
        assert_eq!(table.grants(), 1);
    }

    #[test]
    fn missing_right_is_denied() {
        let mut table = Table::new();
        let token = table.grant(3, READ).expect("grant");
        assert_eq!(table.check(&token, WRITE), Err(Error::Denied));
        assert_eq!(table.denials(), 1);
    }

    #[test]
    fn rights_outside_the_mask_are_refused() {
        let mut table = Table::new();
        assert_eq!(table.grant(1, 0), Err(Error::BadRights));
        assert_eq!(table.grant(1, 0x80), Err(Error::BadRights));
        assert_eq!(table.grants(), 0);
    }

    #[test]
    fn forged_generation_is_revoked() {
        let mut table = Table::new();
        let token = table.grant(2, READ).expect("grant");
        let forged = Capability {
            generation: token.generation + 1,
            ..token
        };
        assert_eq!(table.check(&forged, READ), Err(Error::Revoked));
    }

    #[test]
    fn forged_slot_is_unknown() {
        let mut table = Table::new();
        let token = table.grant(2, READ).expect("grant");
        let forged = Capability { slot: 1, ..token };
        assert_eq!(table.check(&forged, READ), Err(Error::Unknown));
        let forged = Capability {
            slot: MAX_CAPABILITIES,
            ..token
        };
        assert_eq!(table.check(&forged, READ), Err(Error::Unknown));
    }

    #[test]
    fn revoked_token_is_rejected_even_after_the_slot_is_reused() {
        let mut table = Table::new();
        let first = table.grant(5, READ).expect("grant");
        table.revoke(&first).expect("revoke");
        assert_eq!(table.check(&first, READ), Err(Error::Revoked));
        assert_eq!(table.revoke(&first), Err(Error::Revoked));
        let second = table.grant(5, READ).expect("grant");
        assert_eq!(table.check(&second, READ), Ok(5));
        assert_eq!(table.check(&first, READ), Err(Error::Revoked));
        assert_eq!(table.live(5), 1);
    }

    #[test]
    fn derivation_narrows_rights_on_the_same_endpoint() {
        let mut table = Table::new();
        let source = table.grant(9, READ | WRITE | GRANT).expect("grant");
        let derived = table.derive(&source, READ).expect("derive");
        assert_eq!(derived.endpoint(), 9);
        assert_eq!(derived.rights(), READ);
        assert_eq!(table.check(&derived, READ), Ok(9));
        assert_eq!(table.check(&derived, WRITE), Err(Error::Denied));
        assert_eq!(table.live(9), 2);
    }

    #[test]
    fn derivation_cannot_escalate_or_skip_the_grant_right() {
        let mut table = Table::new();
        let source = table.grant(4, READ | GRANT).expect("grant");
        assert_eq!(table.derive(&source, READ | WRITE), Err(Error::Escalation));
        let plain = table.grant(4, READ).expect("grant");
        assert_eq!(table.derive(&plain, READ), Err(Error::Denied));
    }

    #[test]
    fn revoking_an_endpoint_clears_every_capability_for_it() {
        let mut table = Table::new();
        let first = table.grant(6, READ | GRANT).expect("grant");
        let second = table.derive(&first, READ).expect("derive");
        table.grant(8, READ).expect("grant");
        assert_eq!(table.live(6), 2);
        assert_eq!(table.revoke_endpoint(6), 2);
        assert_eq!(table.live(6), 0);
        assert_eq!(table.live(8), 1);
        assert_eq!(table.check(&first, READ), Err(Error::Revoked));
        assert_eq!(table.check(&second, READ), Err(Error::Revoked));
    }

    #[test]
    fn full_table_refuses_the_next_grant_and_recovers_after_a_revoke() {
        let mut table = Table::new();
        let mut tokens = [Capability {
            slot: 0,
            generation: 0,
            endpoint: 0,
            rights: 0,
        }; MAX_CAPABILITIES];
        for token in tokens.iter_mut() {
            *token = table.grant(1, READ).expect("grant");
        }
        assert_eq!(table.live(1), MAX_CAPABILITIES);
        assert_eq!(table.grant(1, READ), Err(Error::Exhausted));
        table.revoke(&tokens[3]).expect("revoke");
        let reused = table.grant(1, READ).expect("grant");
        assert_eq!(reused.slot, tokens[3].slot);
        assert_ne!(reused.generation, tokens[3].generation);
    }
}
