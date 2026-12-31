#![forbid(unsafe_code)]

//! Pure byte-level state machine for the crowdfund example, as specified in
//! `docs/SPEC.md`. No SDK dependency: this crate knows nothing about
//! `OutboundIntent`/`CallbackIntent`/`Caller` or any other platform type --
//! it only knows the byte-level state and the transitions (`PLEDGE`,
//! `RELEASE`, `REFUND`, and their success/failure settlements).
//! `contracts/crowdfund/` is the only place that imports an SDK type.

/// `MAX_AMOUNT = 2^64` (see docs/SPEC.md's "Init parameters"). Additive
/// only -- every method here only ever adds or subtracts a `u128`
/// amount, never multiplies one, so there is no accumulator headroom to
/// reserve against.
pub const MAX_AMOUNT: u128 = 1 << 64;
/// SHELL is the platform's fee/rent currency (`fuel-and-fees.md:16`).
pub const SHELL_CURRENCY_ID: u32 = 2;
/// Row-table cap. A row is keyed by the full 64-byte
/// `AccountAddress`, not a 32-byte account id alone (see
/// `docs/SPEC.md`'s own "Why the full address" for why an id alone is
/// unsafe to use as a row key). 500 is a round, conservative choice
/// under the compile-time capacity bound asserted right below it,
/// measured directly against the real deployment build (replay and
/// stand figures in `docs/SPEC.md`'s own capacity tables).
pub const MAX_PLEDGERS: usize = 500;

pub const HEADER_BYTES: usize = 4 + 16 + 4 + 4 + 64 + 16 + 16 + 16 + 4 + 8 + 1 + 8; // 161
/// `account(64) + pledged(16) + seq(8) + pending_tag(1) + pending_id(8) +
/// pending_amount(16)`. `account` is the pledger's full 64-byte
/// `AccountAddress` (`dapp_id` then `account_id`), not a 32-byte id alone
/// -- see docs/SPEC.md's "Identity" and `docs/runtime-limits.md:172`:
/// `dapp_id` is absent from the account-id preimage, so two different
/// DApps can produce the same account id, and a 32-byte key would let
/// one silently alias the other's row.
pub const ROW_BYTES: usize = 64 + 16 + 8 + 1 + 8 + 16; // 113

/// Compile-time capacity bound: the real canonical account image, measured
/// directly on the local stand (`inspect`'s own `canonical_byte_length`,
/// cross-checked across N=0, 1, 2, 499 and 500), is
/// `161 + ROW_BYTES*N + 59 + 20` once the account holds any non-SHELL
/// currency balance (which crowdfund always does once pledged): a fixed
/// 59-byte base overhead plus exactly 20 more bytes for the one non-SHELL
/// currency (SHELL itself never adds to that +20). `79 = 59 + 20` is that
/// combined fixed overhead at `N >= 1`; see docs/SPEC.md's "Capacity and
/// fuel". The stand selects `FullReplace` only when this image is at most
/// 65536 bytes (`docs/runtime-limits.md:77-80`).
const _: () = assert!(
    HEADER_BYTES + ROW_BYTES * MAX_PLEDGERS + 79 <= 65536,
    "MAX_PLEDGERS no longer fits the FullReplace account-image bound"
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Overflow,
    Underflow,
    InvalidArgs,
    RowNotFound,
    PendingAlreadyInFlight,
    NoPendingPayout,
    BelowMinPledge,
    ExceedsMaxAmount,
    PledgeWindowClosed,
    TooManyPledgers,
    InvalidMinPledge,
    InvalidFuelReserve,
    InvalidGoal,
    InvalidGrace,
    InvalidDeadline,
    GoalUnreachable,
    CurrencyCannotBeShell,
    ReleaseNotIdle,
    ReleaseNotYetOpen,
    ReleaseWindowClosed,
    GoalNotMet,
    RefundNotYetOpen,
    RefundBlockedGrace,
    NoPledge,
    DecodeError,
}

/// The pool-level RELEASE slot. `Idle`/`Released` carry no `pending_id`;
/// `Pending` carries the one assigned when RELEASE was requested, used by
/// the callback to reject a stale replay against a *different* pending
/// attempt (see docs/SPEC.md's "Delivery": a bare `release_state ==
/// Pending` check is not enough on its own, since a failed-then-retried
/// RELEASE can leave a *different* `pending_id` current).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReleaseState {
    Idle,
    Pending(u64),
    Released,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingOut {
    pub pending_id: u64,
    pub amount: u128,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    /// Raw `dapp_id(32) ++ account_id(32)` bytes of the pledger's own
    /// wallet `AccountAddress` -- this crate has no SDK dependency, so it
    /// cannot name `AccountAddress`; the contract layer converts at its
    /// own boundary. See `ROW_BYTES`'s own doc comment for why this is 64
    /// bytes, not 32.
    pub account: [u8; 64],
    pub pledged: u128,
    pub seq: u64,
    pub pending: Option<PendingOut>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct State {
    pub funding_currency_id: u32,
    pub goal: u128,
    pub deadline: u32,
    pub grace: u32,
    /// Raw `dapp_id(32) ++ account_id(32)` bytes -- this crate has no SDK
    /// dependency, so it cannot name `AccountAddress`; the contract layer
    /// converts at its own boundary.
    pub beneficiary: [u8; 64],
    pub fuel_reserve: u128,
    pub min_pledge: u128,
    pub total_pledged: u128,
    pub next_pending_id: u64,
    pub release_state: ReleaseState,
    /// Sorted by `account`, matching the on-chain byte layout.
    pub rows: Vec<Row>,
}

impl State {
    /// `duration` (seconds from THIS call's own `block_time`, matching
    /// `examples/bounty-escrow`'s own `origin_time` convention -- see
    /// docs/SPEC.md's "Init parameters") is the init parameter; the
    /// STORED `deadline` field is the absolute `u32` computed once here
    /// as `block_time + duration`, never recomputed or re-read from
    /// `duration` again after init (there is no stored `duration` field
    /// at all; the state layout stays fixed regardless).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        funding_currency_id: u32,
        goal: u128,
        duration: u32,
        grace: u32,
        beneficiary: [u8; 64],
        fuel_reserve: u128,
        min_pledge: u128,
        block_time: u32,
    ) -> Result<Self, Error> {
        if funding_currency_id == SHELL_CURRENCY_ID {
            return Err(Error::CurrencyCannotBeShell);
        }
        if !(1..=MAX_AMOUNT).contains(&goal) {
            return Err(Error::InvalidGoal);
        }
        if !(1..=MAX_AMOUNT).contains(&min_pledge) {
            return Err(Error::InvalidMinPledge);
        }
        if !(1..=MAX_AMOUNT).contains(&fuel_reserve) {
            return Err(Error::InvalidFuelReserve);
        }
        // `duration == 0` is rejected the same way the old `deadline <=
        // block_time` check was: a zero-second window is never a valid
        // campaign, and `block_time + 0` would otherwise silently pass
        // the overflow check right below with a deadline equal to
        // `block_time` itself.
        if duration == 0 {
            return Err(Error::InvalidDeadline);
        }
        // Checked: a deploy-chosen `duration` added to the real
        // `block_time` must not be allowed to wrap -- an init-time
        // overflow must not become a runtime-only failure (see
        // docs/SPEC.md's "Init parameters").
        let deadline = block_time.checked_add(duration).ok_or(Error::InvalidDeadline)?;
        if grace == 0 {
            return Err(Error::InvalidGrace);
        }
        // Must fit u32 now: RELEASE/REFUND compute `deadline + grace` on
        // every call, and an init-time overflow must not become a
        // runtime-only failure (see docs/SPEC.md's "Init parameters").
        deadline.checked_add(grace).ok_or(Error::InvalidGrace)?;
        if beneficiary == [0u8; 64] {
            return Err(Error::InvalidArgs);
        }
        // Deploy-time floor, not a success guarantee (see docs/SPEC.md's
        // "Init parameters"): a single pledge can exceed `min_pledge` by
        // any amount, so this only rules out a config that could not
        // reach `goal` even with every slot filled at the bare minimum.
        let cap = min_pledge.checked_mul(MAX_PLEDGERS as u128).ok_or(Error::Overflow)?;
        if cap < goal {
            return Err(Error::GoalUnreachable);
        }
        Ok(Self {
            funding_currency_id,
            goal,
            deadline,
            grace,
            beneficiary,
            fuel_reserve,
            min_pledge,
            total_pledged: 0,
            next_pending_id: 1,
            release_state: ReleaseState::Idle,
            rows: Vec::new(),
        })
    }

    fn next_pending_id_pair(&self) -> Result<(u64, u64), Error> {
        let id = self.next_pending_id;
        let advanced = self.next_pending_id.checked_add(1).ok_or(Error::Overflow)?;
        Ok((id, advanced))
    }

    fn row_index(&self, account: &[u8; 64]) -> Option<usize> {
        self.rows.binary_search_by(|r| r.account.as_slice().cmp(account.as_slice())).ok()
    }

    fn insert_row_sorted(&mut self, row: Row) {
        let pos = self
            .rows
            .binary_search_by(|r| r.account.as_slice().cmp(row.account.as_slice()))
            .unwrap_or_else(|p| p);
        self.rows.insert(pos, row);
    }

    /// `PLEDGE(account, amount)`: synchronous, no payout. No
    /// exposure/in-flight accounting is needed here: PLEDGE only runs
    /// while `block_time < deadline`, and REFUND (the only thing that
    /// ever creates a row-level pending) only runs at/after `deadline` --
    /// the windows are disjoint by construction, so no row can ever hold a
    /// pending refund while PLEDGE is reachable at all. See docs/SPEC.md's
    /// "Methods". `account` is the pledger's own 64-byte wallet
    /// `AccountAddress` bytes -- the caller's `Caller::Internal` identity,
    /// not a body-supplied value.
    pub fn pledge(
        &mut self,
        account: [u8; 64],
        amount: u128,
        block_time: u32,
    ) -> Result<(), Error> {
        if block_time >= self.deadline {
            return Err(Error::PledgeWindowClosed);
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Err(Error::InvalidArgs);
        }
        let idx = self.row_index(&account);
        let pledged_old = idx.map(|i| self.rows[i].pledged).unwrap_or(0);
        let pledged_new = pledged_old.checked_add(amount).ok_or(Error::Overflow)?;
        if pledged_new > MAX_AMOUNT {
            return Err(Error::ExceedsMaxAmount);
        }
        let total_new = self.total_pledged.checked_add(amount).ok_or(Error::Overflow)?;
        if total_new > MAX_AMOUNT {
            return Err(Error::ExceedsMaxAmount);
        }
        if pledged_new < self.min_pledge {
            return Err(Error::BelowMinPledge);
        }
        // Row cap, checked BEFORE any mutation (a rejection here must never
        // leave total_pledged or anything else partially updated).
        if idx.is_none() && self.rows.len() >= MAX_PLEDGERS {
            return Err(Error::TooManyPledgers);
        }
        let new_seq = match idx {
            Some(i) => self.rows[i].seq.checked_add(1).ok_or(Error::Overflow)?,
            None => 1,
        };
        // Every fallible step is above this line; everything below is an
        // infallible commit, so an Err anywhere above leaves `self`
        // byte-for-byte identical to before the call.
        self.total_pledged = total_new;
        match idx {
            Some(i) => {
                self.rows[i].pledged = pledged_new;
                self.rows[i].seq = new_seq;
            }
            None => self.insert_row_sorted(Row {
                account,
                pledged: pledged_new,
                seq: new_seq,
                pending: None,
            }),
        }
        Ok(())
    }

    /// `RELEASE()`: request time. See docs/SPEC.md's "Methods". The pending
    /// amount is never stored separately -- it is always `total_pledged`,
    /// which cannot change while a release is pending (PLEDGE's own window
    /// is already closed by `deadline`, and REFUND requires `release_state
    /// == idle`).
    pub fn release(&mut self, block_time: u32) -> Result<PendingOut, Error> {
        if !matches!(self.release_state, ReleaseState::Idle) {
            return Err(Error::ReleaseNotIdle);
        }
        if block_time < self.deadline {
            return Err(Error::ReleaseNotYetOpen);
        }
        let window_end = self.deadline.checked_add(self.grace).ok_or(Error::Overflow)?;
        if block_time >= window_end {
            return Err(Error::ReleaseWindowClosed);
        }
        if self.total_pledged < self.goal {
            return Err(Error::GoalNotMet);
        }
        let (pending_id, new_next) = self.next_pending_id_pair()?;
        self.next_pending_id = new_next;
        self.release_state = ReleaseState::Pending(pending_id);
        Ok(PendingOut { pending_id, amount: self.total_pledged })
    }

    /// `REFUND(account)`: request time, moves the row's own pledge into a
    /// per-row pending slot. See docs/SPEC.md's "Methods". `account` is the
    /// requester's own 64-byte wallet `AccountAddress` bytes -- the
    /// caller's `Caller::Internal` identity.
    pub fn refund(&mut self, account: [u8; 64], block_time: u32) -> Result<PendingOut, Error> {
        if !matches!(self.release_state, ReleaseState::Idle) {
            return Err(Error::ReleaseNotIdle);
        }
        if block_time < self.deadline {
            return Err(Error::RefundNotYetOpen);
        }
        let window_end = self.deadline.checked_add(self.grace).ok_or(Error::Overflow)?;
        let goal_met = self.total_pledged >= self.goal;
        if goal_met && block_time < window_end {
            return Err(Error::RefundBlockedGrace);
        }
        let idx = self.row_index(&account).ok_or(Error::RowNotFound)?;
        if self.rows[idx].pending.is_some() {
            return Err(Error::PendingAlreadyInFlight);
        }
        // Unreachable via `pledge`/`refund_success`/`refund_failure`
        // themselves -- those never leave `pledged == 0` with `pending ==
        // None` on any row -- but `decode` does not exclude a row shaped
        // that way, so this guards a `State` built directly from
        // pathological bytes/fields rather than through this crate's own
        // transitions (see `core/tests/core_tests.rs`'s
        // `refund_rejects_a_row_with_zero_pledged_and_no_pending`).
        let amount = self.rows[idx].pledged;
        if amount == 0 {
            return Err(Error::NoPledge);
        }
        let (pending_id, new_next) = self.next_pending_id_pair()?;
        let new_seq = self.rows[idx].seq.checked_add(1).ok_or(Error::Overflow)?;
        let new_total = self.total_pledged.checked_sub(amount).ok_or(Error::Underflow)?;
        // Every fallible step is above this line.
        self.next_pending_id = new_next;
        self.total_pledged = new_total;
        self.rows[idx].pledged = 0;
        self.rows[idx].pending = Some(PendingOut { pending_id, amount });
        self.rows[idx].seq = new_seq;
        Ok(PendingOut { pending_id, amount })
    }

    /// Payout success for RELEASE: terminal, alters no row (docs/SPEC.md
    /// invariant 2).
    pub fn release_success(&mut self) -> Result<u128, Error> {
        let ReleaseState::Pending(_) = self.release_state else {
            return Err(Error::NoPendingPayout);
        };
        let amount = self.total_pledged;
        self.release_state = ReleaseState::Released;
        Ok(amount)
    }

    /// Payout failure for RELEASE: trivial restore -- `total_pledged` was
    /// never touched by `release()`, so there is nothing to rebase.
    pub fn release_failure(&mut self) -> Result<(), Error> {
        let ReleaseState::Pending(_) = self.release_state else {
            return Err(Error::NoPendingPayout);
        };
        self.release_state = ReleaseState::Idle;
        Ok(())
    }

    /// Payout success for REFUND: the row is always empty afterward
    /// (`pledged` was zeroed by `refund()`), so it is always deleted.
    pub fn refund_success(&mut self, account: [u8; 64]) -> Result<PendingOut, Error> {
        let idx = self.row_index(&account).ok_or(Error::RowNotFound)?;
        let pending = self.rows[idx].pending.take().ok_or(Error::NoPendingPayout)?;
        self.rows.remove(idx);
        Ok(pending)
    }

    /// Payout failure for REFUND: exact restore -- no accumulator exists
    /// here, so no delta-rebase is needed, only adding the pending
    /// amount straight back.
    pub fn refund_failure(&mut self, account: [u8; 64]) -> Result<PendingOut, Error> {
        let idx = self.row_index(&account).ok_or(Error::RowNotFound)?;
        let pending = self.rows[idx].pending.ok_or(Error::NoPendingPayout)?;
        let restored = self.rows[idx].pledged.checked_add(pending.amount).ok_or(Error::Overflow)?;
        let new_total = self.total_pledged.checked_add(pending.amount).ok_or(Error::Overflow)?;
        self.total_pledged = new_total;
        self.rows[idx].pledged = restored;
        self.rows[idx].pending = None;
        Ok(pending)
    }

    /// Finds the account currently holding `pending_id` in a row's own
    /// pending slot, if any (does not look at the pool-level RELEASE slot --
    /// see `header_release_pending_id` for that). Test-only: the contract's
    /// own callback path uses the single-scan `find_row_pending_base`
    /// instead, which never needs a full decode.
    pub fn account_for_pending_id(&self, pending_id: u64) -> Option<[u8; 64]> {
        self.rows
            .iter()
            .find(|r| r.pending.is_some_and(|p| p.pending_id == pending_id))
            .map(|r| r.account)
    }

    // ---- raw-byte fast-path callback helpers ----
    //
    // A callback handler must touch only the relevant slot, not decode
    // every row (see docs/SPEC.md's "Capacity and fuel"). These operate
    // directly on an encoded buffer and apply exactly the same transitions
    // as the owned-`State` methods above -- differentially tested against
    // them in the contract's own test suite, not assumed correct by
    // construction.

    fn header_row_count(bytes: &[u8]) -> Result<usize, Error> {
        if bytes.len() < HEADER_BYTES {
            return Err(Error::DecodeError);
        }
        let row_count = u32::from_le_bytes(bytes[140..144].try_into().unwrap()) as usize;
        if bytes.len() != HEADER_BYTES + row_count * ROW_BYTES {
            return Err(Error::DecodeError);
        }
        Ok(row_count)
    }

    /// Header-only: `funding_currency_id`. O(1), no row touched.
    pub fn header_funding_currency_id(bytes: &[u8]) -> Result<u32, Error> {
        if bytes.len() < HEADER_BYTES {
            return Err(Error::DecodeError);
        }
        Ok(u32::from_le_bytes(bytes[0..4].try_into().unwrap()))
    }

    /// Header-only: `total_pledged`. O(1), no row touched.
    pub fn header_total_pledged(bytes: &[u8]) -> Result<u128, Error> {
        if bytes.len() < HEADER_BYTES {
            return Err(Error::DecodeError);
        }
        Ok(u128::from_le_bytes(bytes[124..140].try_into().unwrap()))
    }

    /// Header-only: `beneficiary`. O(1), no row touched -- lets the
    /// RELEASE callback path verify the callback's own source
    /// (`source == beneficiary`) without a full `decode`.
    pub fn header_beneficiary(bytes: &[u8]) -> Result<[u8; 64], Error> {
        if bytes.len() < HEADER_BYTES {
            return Err(Error::DecodeError);
        }
        Ok(bytes[28..92].try_into().unwrap())
    }

    /// Header-only: `release_state`'s own `pending_id`, if currently
    /// pending. `None` if idle or released -- a stale callback can then
    /// never match a non-pending or differently-pending slot. O(1), no
    /// row touched -- this plus the two accessors above are everything
    /// the RELEASE callback path needs, so it never performs a full
    /// `decode`.
    pub fn header_release_pending_id(bytes: &[u8]) -> Result<Option<u64>, Error> {
        if bytes.len() < HEADER_BYTES {
            return Err(Error::DecodeError);
        }
        if bytes[152] != 1 {
            return Ok(None);
        }
        Ok(Some(u64::from_le_bytes(bytes[153..161].try_into().unwrap())))
    }

    /// Header-only fast path for a RELEASE success callback: cheaper than
    /// any row-scanning method, since it touches no row at all.
    pub fn release_success_fast(bytes: &[u8], pending_id: u64) -> Result<Vec<u8>, Error> {
        if Self::header_release_pending_id(bytes)? != Some(pending_id) {
            return Err(Error::NoPendingPayout);
        }
        let mut out = bytes.to_vec();
        out[152] = 2; // released
        out[153..161].copy_from_slice(&0u64.to_le_bytes());
        Ok(out)
    }

    /// Header-only fast path for a RELEASE failure callback.
    pub fn release_failure_fast(bytes: &[u8], pending_id: u64) -> Result<Vec<u8>, Error> {
        if Self::header_release_pending_id(bytes)? != Some(pending_id) {
            return Err(Error::NoPendingPayout);
        }
        let mut out = bytes.to_vec();
        out[152] = 0; // idle
        out[153..161].copy_from_slice(&0u64.to_le_bytes());
        Ok(out)
    }

    /// Linear scan for the row whose `pending` is occupied by `pending_id`,
    /// reading only the pending-flag byte and (when set) the 8-byte id of
    /// each row probed -- a bounded, non-binary-search scan, since the
    /// row's own account can differ from the callback's own
    /// `Caller::Internal` identity (see docs/SPEC.md's "Delivery"), so a
    /// lookup keyed by account is not available here. Exposed so a caller
    /// needing more than one fact about the row (its `pending.amount` for
    /// a receipt check, then the settlement itself) can scan ONCE and
    /// reuse the returned `base`, instead of each accessor re-scanning
    /// from the start -- see `row_pending_amount_at` and the `_at` variants
    /// below.
    pub fn find_row_pending_base(bytes: &[u8], pending_id: u64) -> Result<usize, Error> {
        let row_count = Self::header_row_count(bytes)?;
        for i in 0..row_count {
            let base = HEADER_BYTES + i * ROW_BYTES;
            if bytes[base + 88] == 0 {
                continue;
            }
            let id = u64::from_le_bytes(bytes[base + 89..base + 97].try_into().unwrap());
            if id == pending_id {
                return Ok(base);
            }
        }
        Err(Error::RowNotFound)
    }

    /// O(1) given an already-found `base` (from `find_row_pending_base`):
    /// that row's own `pending.amount`.
    pub fn row_pending_amount_at(bytes: &[u8], base: usize) -> u128 {
        u128::from_le_bytes(bytes[base + 97..base + 113].try_into().unwrap())
    }

    /// REFUND success settlement at an already-found `base` -- O(1), no
    /// scan. The row is always deleted (mirrors `refund_success`).
    ///
    /// Built by concatenating `bytes[..base]` and
    /// `bytes[base+ROW_BYTES..]` into a pre-sized `Vec` -- one copy of
    /// each surviving segment, no `drain`/shift. A `Vec::drain` on a
    /// `bytes.to_vec()` clone would instead shift every byte AFTER the
    /// removed range down by `ROW_BYTES` in place, making removing row 0
    /// the MOST expensive case, not the cheapest: it would shift the
    /// entire rest of the table, while removing the last row shifts
    /// nothing. Concatenation moves every surviving byte exactly once
    /// regardless of `base`, removing that position-dependence entirely
    /// (measured directly: `refund_callback_success_first`, which
    /// deletes row 0, would otherwise be the single most expensive
    /// callback case for exactly this reason).
    pub fn refund_success_fast_at(bytes: &[u8], base: usize) -> Vec<u8> {
        let row_count = (bytes.len() - HEADER_BYTES) / ROW_BYTES;
        let mut out = Vec::with_capacity(bytes.len() - ROW_BYTES);
        out.extend_from_slice(&bytes[..base]);
        out.extend_from_slice(&bytes[base + ROW_BYTES..]);
        let new_count = (row_count - 1) as u32;
        out[140..144].copy_from_slice(&new_count.to_le_bytes());
        out
    }

    /// REFUND failure settlement at an already-found `base` -- O(1), no
    /// scan. Exact restore (mirrors `refund_failure`).
    pub fn refund_failure_fast_at(bytes: &[u8], base: usize) -> Result<Vec<u8>, Error> {
        let pledged = u128::from_le_bytes(bytes[base + 64..base + 80].try_into().unwrap());
        let amount = Self::row_pending_amount_at(bytes, base);
        let restored = pledged.checked_add(amount).ok_or(Error::Overflow)?;
        let total_pledged = Self::header_total_pledged(bytes)?;
        let new_total = total_pledged.checked_add(amount).ok_or(Error::Overflow)?;

        let mut out = bytes.to_vec();
        out[124..140].copy_from_slice(&new_total.to_le_bytes());
        out[base + 64..base + 80].copy_from_slice(&restored.to_le_bytes());
        out[base + 88] = 0;
        for b in &mut out[base + 89..base + ROW_BYTES] {
            *b = 0;
        }
        Ok(out)
    }

    /// Row-scan (one scan via `find_row_pending_base`) convenience wrapper
    /// for callers that only need the settlement, not the row's own
    /// pending amount first -- e.g. the test suite.
    pub fn refund_success_fast(bytes: &[u8], pending_id: u64) -> Result<Vec<u8>, Error> {
        let base = Self::find_row_pending_base(bytes, pending_id)?;
        Ok(Self::refund_success_fast_at(bytes, base))
    }

    /// Row-scan (one scan via `find_row_pending_base`) convenience wrapper;
    /// see `refund_success_fast`.
    pub fn refund_failure_fast(bytes: &[u8], pending_id: u64) -> Result<Vec<u8>, Error> {
        let base = Self::find_row_pending_base(bytes, pending_id)?;
        Self::refund_failure_fast_at(bytes, base)
    }

    // ---- byte-level codec, matching docs/SPEC.md's "State layout" exactly ----

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_BYTES + self.rows.len() * ROW_BYTES];
        out[0..4].copy_from_slice(&self.funding_currency_id.to_le_bytes());
        out[4..20].copy_from_slice(&self.goal.to_le_bytes());
        out[20..24].copy_from_slice(&self.deadline.to_le_bytes());
        out[24..28].copy_from_slice(&self.grace.to_le_bytes());
        out[28..92].copy_from_slice(&self.beneficiary);
        out[92..108].copy_from_slice(&self.fuel_reserve.to_le_bytes());
        out[108..124].copy_from_slice(&self.min_pledge.to_le_bytes());
        out[124..140].copy_from_slice(&self.total_pledged.to_le_bytes());
        out[140..144].copy_from_slice(&(self.rows.len() as u32).to_le_bytes());
        out[144..152].copy_from_slice(&self.next_pending_id.to_le_bytes());
        match self.release_state {
            ReleaseState::Idle => {
                out[152] = 0;
            }
            ReleaseState::Pending(id) => {
                out[152] = 1;
                out[153..161].copy_from_slice(&id.to_le_bytes());
            }
            ReleaseState::Released => {
                out[152] = 2;
            }
        }
        for (i, row) in self.rows.iter().enumerate() {
            let base = HEADER_BYTES + i * ROW_BYTES;
            out[base..base + 64].copy_from_slice(&row.account);
            out[base + 64..base + 80].copy_from_slice(&row.pledged.to_le_bytes());
            out[base + 80..base + 88].copy_from_slice(&row.seq.to_le_bytes());
            match row.pending {
                None => out[base + 88] = 0,
                Some(p) => {
                    out[base + 88] = 1;
                    out[base + 89..base + 97].copy_from_slice(&p.pending_id.to_le_bytes());
                    out[base + 97..base + 113].copy_from_slice(&p.amount.to_le_bytes());
                }
            }
        }
        out
    }

    /// Validates, beyond basic length/shape checks, that (a) accounts are
    /// strictly sorted and unique by their full 64-byte `dapp_id ++
    /// account_id` bytes (the invariant every other method relies on via
    /// `binary_search_by` -- two rows whose `account_id` half is equal but
    /// `dapp_id` half differs are distinct, correctly sorted rows, not a
    /// collision, since the comparison is over the whole 64 bytes), (b)
    /// `row_count <= MAX_PLEDGERS`, (c) every row's `pledged <=
    /// MAX_AMOUNT`, (d) any stored pending_id was genuinely handed out (`<
    /// next_pending_id`, nonzero). A state that fails any of these could
    /// not have been produced by this crate's own transitions.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < HEADER_BYTES {
            return Err(Error::DecodeError);
        }
        let funding_currency_id = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let goal = u128::from_le_bytes(bytes[4..20].try_into().unwrap());
        if !(1..=MAX_AMOUNT).contains(&goal) {
            return Err(Error::InvalidGoal);
        }
        let deadline = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        let grace = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
        if grace == 0 {
            return Err(Error::InvalidGrace);
        }
        deadline.checked_add(grace).ok_or(Error::InvalidGrace)?;
        let beneficiary: [u8; 64] = bytes[28..92].try_into().unwrap();
        let fuel_reserve = u128::from_le_bytes(bytes[92..108].try_into().unwrap());
        if !(1..=MAX_AMOUNT).contains(&fuel_reserve) {
            return Err(Error::InvalidFuelReserve);
        }
        let min_pledge = u128::from_le_bytes(bytes[108..124].try_into().unwrap());
        if !(1..=MAX_AMOUNT).contains(&min_pledge) {
            return Err(Error::InvalidMinPledge);
        }
        if funding_currency_id == SHELL_CURRENCY_ID {
            return Err(Error::CurrencyCannotBeShell);
        }
        let total_pledged = u128::from_le_bytes(bytes[124..140].try_into().unwrap());
        if total_pledged > MAX_AMOUNT {
            return Err(Error::ExceedsMaxAmount);
        }
        let row_count = u32::from_le_bytes(bytes[140..144].try_into().unwrap()) as usize;
        if row_count > MAX_PLEDGERS {
            return Err(Error::TooManyPledgers);
        }
        let next_pending_id = u64::from_le_bytes(bytes[144..152].try_into().unwrap());
        let release_state = match bytes[152] {
            0 => ReleaseState::Idle,
            1 => {
                let id = u64::from_le_bytes(bytes[153..161].try_into().unwrap());
                if id == 0 || id >= next_pending_id {
                    return Err(Error::DecodeError);
                }
                ReleaseState::Pending(id)
            }
            2 => ReleaseState::Released,
            _ => return Err(Error::DecodeError),
        };
        if bytes.len() != HEADER_BYTES + row_count * ROW_BYTES {
            return Err(Error::DecodeError);
        }
        let mut rows = Vec::with_capacity(row_count);
        for i in 0..row_count {
            let base = HEADER_BYTES + i * ROW_BYTES;
            let account: [u8; 64] = bytes[base..base + 64].try_into().unwrap();
            let pledged = u128::from_le_bytes(bytes[base + 64..base + 80].try_into().unwrap());
            if pledged > MAX_AMOUNT {
                return Err(Error::ExceedsMaxAmount);
            }
            let seq = u64::from_le_bytes(bytes[base + 80..base + 88].try_into().unwrap());
            let pending = match bytes[base + 88] {
                0 => None,
                1 => {
                    let pending_id =
                        u64::from_le_bytes(bytes[base + 89..base + 97].try_into().unwrap());
                    if pending_id == 0 || pending_id >= next_pending_id {
                        return Err(Error::DecodeError);
                    }
                    let amount =
                        u128::from_le_bytes(bytes[base + 97..base + 113].try_into().unwrap());
                    Some(PendingOut { pending_id, amount })
                }
                _ => return Err(Error::DecodeError),
            };
            if let Some(prev) = rows.last() {
                let prev: &Row = prev;
                if prev.account.as_slice() >= account.as_slice() {
                    return Err(Error::DecodeError); // not strictly sorted / duplicate
                }
            }
            rows.push(Row { account, pledged, seq, pending });
        }
        Ok(State {
            funding_currency_id,
            goal,
            deadline,
            grace,
            beneficiary,
            fuel_reserve,
            min_pledge,
            total_pledged,
            next_pending_id,
            release_state,
            rows,
        })
    }
}
