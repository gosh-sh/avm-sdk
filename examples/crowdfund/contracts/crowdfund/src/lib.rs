#![forbid(unsafe_code)]

//! `crowdfund` contract: the SDK-facing layer over `avm-crowdfund-core`.
//! Core knows nothing about `OutboundIntent`/`Caller`/currencies; this
//! crate is the only place that imports an SDK type, per `docs/SPEC.md`.
//!
//! PLEDGE/REFUND request/RELEASE request are INTERNAL messages only --
//! `Caller::Internal(wallet)`, `CanonicalMessage::Internal`, never a
//! callback. An external call cannot reach any of them anyway: this
//! contract declares no `owner_key_offset`, so the network rejects every
//! external call with `AccountKeyNotAllowed` before any charge and
//! before WASM (`docs/owner-key-and-external-calls.md:25-27`).
//! `MAX_TTL`/`check_ttl`/`BAD_EXPIRY` are removed entirely:
//! `InternalMessage` has no `expire_at` field at all
//! (`crates/avm-contract-sdk/src/input.rs:179-207`), so there is nothing
//! left for an expiry check to read once every business call is internal.
//!
//! The payout method id is `ids::WALLET_RECEIVE` -- literally the SDK
//! wallet's own receive selector (`examples/wallet/avm-contract.
//! toml`'s "wallet.receive"), not a crowdfund-specific name, so any
//! deployed `examples/wallet` is a valid payout destination, not only
//! `contracts/payee`. The payout body is always empty; there is no
//! receipt to echo. A callback is a success iff `status_code == 0`
//! and every `extra` entry is SHELL -- the body is never inspected,
//! on success or failure, by either settlement branch.

pub mod ids;

use avm_contract_sdk::{
    encode_event_fields, AccountAddress, CallbackIntent, Caller, CanonicalMessage, Contract,
    CurrencyAmount, EventField, EventIntent, EventKind, EventValue, MessageInput, MessageOutput,
    OutboundIntent, StateOutputMode, StateUpdate,
};
use avm_crowdfund_core as core_crate;
use core_crate::{Error as CoreError, State};

/// `fuel-and-fees.md:16`: SHELL is extra currency `currency_id = 2`.
/// Mirrors `examples/bounty-escrow/contracts/escrow/src/lib.rs:13`'s own
/// `SHELL_CURRENCY_ID` constant.
pub const SHELL_CURRENCY_ID: u32 = 2;

const INIT_DATA_BYTES: usize = 4 + 16 + 4 + 4 + 64 + 16 + 16; // 124
const PLEDGE_BODY_BYTES: usize = 8 + 16; // expected_seq, amount
const REFUND_BODY_BYTES: usize = 8 + 64; // expected_seq, destination

pub struct Crowdfund;

impl Contract for Crowdfund {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        initialize(input).unwrap_or_else(MessageOutput::failure)
    }
    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        process(input).unwrap_or_else(MessageOutput::failure)
    }
}

fn core_err_to_status(e: CoreError) -> u32 {
    match e {
        CoreError::Overflow | CoreError::Underflow | CoreError::DecodeError => ids::INVALID_STATE,
        CoreError::InvalidArgs => ids::INVALID_ARGS,
        CoreError::RowNotFound => ids::ROW_NOT_FOUND,
        CoreError::PendingAlreadyInFlight => ids::PENDING_IN_FLIGHT,
        CoreError::NoPendingPayout => ids::NO_PENDING_PAYOUT,
        CoreError::BelowMinPledge => ids::BELOW_MIN_PLEDGE,
        CoreError::ExceedsMaxAmount => ids::EXCEEDS_MAX_AMOUNT,
        CoreError::PledgeWindowClosed => ids::PLEDGE_WINDOW_CLOSED,
        CoreError::TooManyPledgers => ids::TOO_MANY_PLEDGERS,
        CoreError::InvalidMinPledge => ids::INVALID_MIN_PLEDGE,
        CoreError::InvalidFuelReserve => ids::INVALID_FUEL_RESERVE,
        CoreError::InvalidGoal => ids::INVALID_GOAL,
        CoreError::InvalidGrace => ids::INVALID_GRACE,
        CoreError::InvalidDeadline => ids::INVALID_DEADLINE,
        CoreError::GoalUnreachable => ids::GOAL_UNREACHABLE,
        CoreError::CurrencyCannotBeShell => ids::CURRENCY_CANNOT_BE_SHELL,
        CoreError::ReleaseNotIdle => ids::RELEASE_NOT_IDLE,
        CoreError::ReleaseNotYetOpen => ids::RELEASE_NOT_YET_OPEN,
        CoreError::ReleaseWindowClosed => ids::RELEASE_WINDOW_CLOSED,
        CoreError::GoalNotMet => ids::GOAL_NOT_MET,
        CoreError::RefundNotYetOpen => ids::REFUND_NOT_YET_OPEN,
        CoreError::RefundBlockedGrace => ids::REFUND_BLOCKED_GRACE,
        CoreError::NoPledge => ids::NO_PLEDGE,
    }
}

fn read_address(body: &[u8], offset: usize) -> AccountAddress {
    AccountAddress {
        dapp_id: body[offset..offset + 32].try_into().unwrap(),
        account_id: body[offset + 32..offset + 64].try_into().unwrap(),
    }
}

fn address_to_bytes(a: AccountAddress) -> [u8; 64] {
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&a.dapp_id);
    out[32..].copy_from_slice(&a.account_id);
    out
}

fn bytes_to_address(b: [u8; 64]) -> AccountAddress {
    AccountAddress { dapp_id: b[..32].try_into().unwrap(), account_id: b[32..].try_into().unwrap() }
}

fn initialize(input: MessageInput<'_>) -> Result<MessageOutput, u32> {
    let data = input.deploy().map_err(|_| ids::INVALID_ARGS)?.init_data();
    if data.len() != INIT_DATA_BYTES {
        return Err(ids::INVALID_ARGS);
    }
    if !input.state.is_empty() {
        return Err(ids::INVALID_STATE);
    }
    if !input.message.extra().is_empty() {
        return Err(ids::UNSOLICITED_CURRENCY);
    }
    let funding_currency_id = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let goal = u128::from_le_bytes(data[4..20].try_into().unwrap());
    // This field is `duration` (seconds from THIS call's own `block_time`,
    // read fresh below), not an absolute `deadline` -- see docs/SPEC.md's
    // "Init parameters" for the full init_data byte layout and offsets.
    let duration = u32::from_le_bytes(data[20..24].try_into().unwrap());
    let grace = u32::from_le_bytes(data[24..28].try_into().unwrap());
    let beneficiary = address_to_bytes(read_address(data, 28));
    let fuel_reserve = u128::from_le_bytes(data[92..108].try_into().unwrap());
    let min_pledge = u128::from_le_bytes(data[108..124].try_into().unwrap());
    let block_time = input.context.block_time;
    let state = State::new(
        funding_currency_id,
        goal,
        duration,
        grace,
        beneficiary,
        fuel_reserve,
        min_pledge,
        block_time,
    )
    .map_err(core_err_to_status)?;
    Ok(MessageOutput::success(StateUpdate::FullReplace(state.encode())))
}

fn expected_seq_for(state: &State, account: &[u8; 64]) -> u64 {
    state.rows.iter().find(|r| &r.account == account).map(|r| r.seq).unwrap_or(0)
}

fn check_seq(state: &State, account: &[u8; 64], expected: u64) -> Result<(), u32> {
    if expected_seq_for(state, account) != expected {
        return Err(ids::SEQ_MISMATCH);
    }
    Ok(())
}

/// Exactly `state.fuel_reserve` of SHELL and nothing else.
fn check_fee_reserve(
    state: &State,
    extra: avm_contract_sdk::CurrencyAmounts<'_>,
) -> Result<(), u32> {
    let entries: Vec<CurrencyAmount> = extra.iter().collect();
    if entries.len() != 1
        || entries[0].currency_id != SHELL_CURRENCY_ID
        || entries[0].amount != state.fuel_reserve
    {
        return Err(ids::WRONG_CURRENCY);
    }
    Ok(())
}

/// One `OutboundIntent{C: amount}` to `destination` via `ids::
/// WALLET_RECEIVE` -- the SDK wallet's own receive selector, not a
/// crowdfund-specific name -- with an always-empty body (no receipt to
/// echo), paired with a `CallbackIntent` keyed by `pending_id`. See
/// docs/SPEC.md's "Delivery".
fn payout(
    state: &State,
    destination: AccountAddress,
    amount: u128,
    pending_id: u64,
) -> (OutboundIntent, CallbackIntent) {
    let outbound = OutboundIntent {
        input_index: 0,
        destination,
        fuel_fee_shells: state.fuel_reserve,
        extra: vec![CurrencyAmount { currency_id: state.funding_currency_id, amount }],
        method_id: ids::WALLET_RECEIVE,
        body: Vec::new(),
    };
    let callback = CallbackIntent { outbound_index: 0, handler_method_id: pending_id };
    (outbound, callback)
}

/// PLEDGE/REFUND-request/RELEASE-request all require an internal caller.
/// Checked as one tuple match (mirroring
/// `examples/bounty-escrow/contracts/escrow/src/lib.rs:498-502`'s own
/// `process_callback` pattern) so both halves -- who is calling, and what
/// shape the message itself has -- are pinned together, not just the
/// caller. The non-callback condition is redundant with `process`'s own
/// dispatch (a callback is routed to `process_callback` before this
/// function is ever reached -- the distinguishing signal is the
/// runtime-set `INTERNAL_FLAG_CALLBACK` bit, never `method_id`), but is
/// spelled out explicitly anyway rather than relying silently on that
/// ordering.
fn require_internal_business_caller(input: &MessageInput<'_>) -> Result<AccountAddress, u32> {
    let (Caller::Internal(wallet), CanonicalMessage::Internal(message)) =
        (input.caller, input.message)
    else {
        return Err(ids::UNAUTHORIZED);
    };
    if message.is_callback() || message.callback.is_some() {
        return Err(ids::UNAUTHORIZED);
    }
    Ok(wallet)
}

fn process(input: MessageInput<'_>) -> Result<MessageOutput, u32> {
    if input.message.is_callback() {
        return process_callback(input);
    }
    let wallet = require_internal_business_caller(&input)?;
    let account = address_to_bytes(wallet);
    let method = input.message.method_id();
    let block_time = input.context.block_time;

    if method == ids::PLEDGE {
        let body = input.message.body();
        if body.len() != PLEDGE_BODY_BYTES {
            return Err(ids::INVALID_ARGS);
        }
        let expected_seq = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let amount = u128::from_le_bytes(body[8..24].try_into().unwrap());
        let mut state = State::decode(input.state).map_err(core_err_to_status)?;
        check_seq(&state, &account, expected_seq)?;
        let extra: Vec<CurrencyAmount> = input.message.extra().iter().collect();
        if extra.len() != 1
            || extra[0].currency_id != state.funding_currency_id
            || extra[0].amount != amount
        {
            return Err(ids::WRONG_CURRENCY);
        }
        state.pledge(account, amount, block_time).map_err(core_err_to_status)?;
        return Ok(MessageOutput::success(StateUpdate::FullReplace(state.encode())));
    }

    if method == ids::RELEASE {
        // No expected_seq: permissionless and state-gated by `core`'s own
        // `release()`, not caller-specific.
        if !input.message.body().is_empty() {
            return Err(ids::INVALID_ARGS);
        }
        let mut state = State::decode(input.state).map_err(core_err_to_status)?;
        check_fee_reserve(&state, input.message.extra())?;
        let pending = state.release(block_time).map_err(core_err_to_status)?;
        let (outbound, callback) =
            payout(&state, bytes_to_address(state.beneficiary), pending.amount, pending.pending_id);
        let mut output = MessageOutput::success(StateUpdate::FullReplace(state.encode()));
        output.outbound_intents.push(outbound);
        output.callback_intents.push(callback);
        return Ok(output);
    }

    if method == ids::REFUND {
        let body = input.message.body();
        if body.len() != REFUND_BODY_BYTES {
            return Err(ids::INVALID_ARGS);
        }
        let expected_seq = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let destination = read_address(body, 8);
        let mut state = State::decode(input.state).map_err(core_err_to_status)?;
        check_seq(&state, &account, expected_seq)?;
        check_fee_reserve(&state, input.message.extra())?;
        let pending = state.refund(account, block_time).map_err(core_err_to_status)?;
        let (outbound, callback) = payout(&state, destination, pending.amount, pending.pending_id);
        let mut output = MessageOutput::success(StateUpdate::FullReplace(state.encode()));
        output.outbound_intents.push(outbound);
        output.callback_intents.push(callback);
        return Ok(output);
    }

    // `crowdfund.fund_fees` -- permissionless SHELL-only top-up for the
    // campaign's own rent/fee balance. No state read, no state write (not
    // even a byte of `input.state` is inspected): this branch works
    // identically in every phase (before/after deadline, after release,
    // at zero rows), simply because it never looks at the row table or
    // any phase field at all. Modeled on examples/revenue-hub/contracts/vault/src/
    // lib.rs:51-58's own TOPUP (same empty-body-plus-SHELL-only-extra
    // shape, same "any caller" permissionlessness -- the caller-type
    // restriction to Internal/non-callback above is this contract's
    // OWN existing policy for every method, not something fund_fees
    // adds). Does NOT touch pledge accounting: the funding currency can
    // never be SHELL (core/src/lib.rs:153-155's own
    // `CurrencyCannotBeShell` guard), so a SHELL-only credit here can
    // never be mistaken for, or merged into, `total_pledged` or any
    // row's own `pledged` -- those fields are never read or written by
    // this branch, and SHELL leaves the campaign only through rent and
    // message fees, never through a withdrawal path this contract
    // exposes.
    if method == ids::FUND_FEES {
        if !input.message.body().is_empty() {
            return Err(ids::INVALID_ARGS);
        }
        let extra: Vec<CurrencyAmount> = input.message.extra().iter().collect();
        if extra.len() != 1 || extra[0].currency_id != SHELL_CURRENCY_ID || extra[0].amount == 0 {
            return Err(ids::WRONG_CURRENCY);
        }
        let amount = extra[0].amount;
        // `DataPatchList(Vec::new())` is the SDK's own cheapest true
        // no-op (crates/avm-contract-sdk/src/output.rs:35-38's
        // `StateUpdate` has exactly `FullReplace`/`DataPatchList`, no
        // dedicated "unchanged" variant) -- zero patches changes
        // nothing and, unlike `FullReplace(input.state.to_vec())`
        // (revenue-hub's own `finish()`'s approach, re-encoding its
        // whole state on every call including its own TOPUP), its own
        // output size does not grow with row count. BUT the choice is
        // not free: `input.required_state_output_mode` (docs/runtime-
        // limits.md:77-80) is picked by the RUNTIME per call, from the
        // PREVIOUS canonical account image's own size (<=65536 bytes ->
        // `FullReplace`; larger/"active" accounts -> `DataPatchList`),
        // and returning the wrong one for a given call is status 43
        // (`VM_ABI_OUTPUT_MISSING`) -- confirmed directly: a 1-row
        // (353-byte) test campaign required `FullReplace`, not
        // `DataPatchList`, and failed with exactly that status before
        // this branch respected the field.
        let mut output = MessageOutput::success(match input.required_state_output_mode {
            StateOutputMode::DataPatchList => StateUpdate::DataPatchList(Vec::new()),
            StateOutputMode::FullReplace => StateUpdate::FullReplace(input.state.to_vec()),
        });
        output.event_intents.push(EventIntent {
            input_index: 0,
            kind: EventKind::External,
            event_class: ids::EVENT_FEES_ADDED,
            event_name: "crowdfund.fees_added".into(),
            topics: vec![],
            fields_binary: encode_event_fields(&[EventField {
                name: "amount".into(),
                value: EventValue::U128(amount),
            }])
            .map_err(|_| ids::INVALID_STATE)?,
        });
        return Ok(output);
    }

    Err(ids::INVALID_ARGS)
}

/// Callback dispatch: `pending_id` (the callback's own `method_id`) is
/// first checked against the header-only pool-level RELEASE slot; if it
/// does not match -- idle, released, or a different in-flight id -- this
/// falls through to the row-scanning REFUND path. The two pending_id
/// spaces share one counter and never collide (docs/SPEC.md's "State
/// layout"), so a forged/stale id that matches neither errors out.
///
/// The RELEASE branch below never calls `State::decode`: `is_release`
/// and the settlement itself use only the header-only accessors
/// (`header_release_pending_id`, `header_beneficiary`) -- there is no
/// receipt check reading `header_funding_currency_id`/
/// `header_total_pledged` here, so the success branch reads nothing from
/// state at all beyond what the
/// dispatch itself already needed. The REFUND branch scans the row
/// table exactly once, via `find_row_pending_base` -- the returned
/// `base` is reused for the principal check (failure) and the
/// settlement itself, instead of each step re-scanning from the start.
/// See docs/SPEC.md's "Capacity and fuel".
///
/// `source` (the callback's own `Caller::Internal` identity) is checked
/// against `state.beneficiary` on the RELEASE branch: RELEASE always
/// pays `state.beneficiary`, a value already decodable from state, so
/// the check is free. REFUND's own payout destination is caller-chosen
/// per request and is NOT persisted anywhere in `PendingOut`/the row --
/// only `pending_id`/`amount` are -- so an equivalent
/// `source == <original REFUND destination>` check cannot be added
/// without a `core::Row`/`PendingOut` data-model change (storing an extra
/// 64-byte destination per pending refund). Accepted as an open design
/// question rather than expanding scope; see docs/SPEC.md's "Known
/// limits".
fn process_callback(input: MessageInput<'_>) -> Result<MessageOutput, u32> {
    let (Caller::Internal(source), CanonicalMessage::Internal(message)) =
        (input.caller, input.message)
    else {
        return Err(ids::INVALID_CALLBACK);
    };
    let header = message.callback.ok_or(ids::INVALID_CALLBACK)?;
    if header.cause_address != input.destination {
        return Err(ids::INVALID_CALLBACK);
    }
    let pending_id = message.method_id;
    let success = header.status_code == 0;

    let release_pending_id =
        core_crate::State::header_release_pending_id(input.state).map_err(core_err_to_status)?;

    if release_pending_id == Some(pending_id) {
        let beneficiary =
            core_crate::State::header_beneficiary(input.state).map_err(core_err_to_status)?;
        if source != bytes_to_address(beneficiary) {
            return Err(ids::INVALID_CALLBACK);
        }
        if success {
            // No receipt to echo -- a success callback's own body is
            // never inspected at all; only its `extra`
            // (SHELL-only) is checked. See docs/SPEC.md's "Delivery".
            if message.extra.iter().any(|c| c.currency_id != SHELL_CURRENCY_ID) {
                return Err(ids::INVALID_CALLBACK);
            }
            let new_bytes = core_crate::State::release_success_fast(input.state, pending_id)
                .map_err(core_err_to_status)?;
            return Ok(MessageOutput::success(StateUpdate::FullReplace(new_bytes)));
        }
        // Tolerant: any non-zero status restores `release_state` to idle,
        // regardless of the returned `extra`/`body` -- see docs/SPEC.md's
        // "Delivery". `cause_address`/`source` (both checked above) and
        // this slot's own `pending_id` match are the only checks.
        let new_bytes = core_crate::State::release_failure_fast(input.state, pending_id)
            .map_err(core_err_to_status)?;
        return Ok(MessageOutput::success(StateUpdate::FullReplace(new_bytes)));
    }

    // A miss here means a forged or already-settled `pending_id` -- not an
    // ordinary "no such row" (that's `check_seq`'s/`refund()`'s own
    // `RowNotFound`, reported as `ids::ROW_NOT_FOUND`), so it is reported
    // as `ids::INVALID_CALLBACK` instead of going through
    // `core_err_to_status`.
    let base = core_crate::State::find_row_pending_base(input.state, pending_id)
        .map_err(|_| ids::INVALID_CALLBACK)?;
    let amount = core_crate::State::row_pending_amount_at(input.state, base);
    if success {
        // Same SHELL-only rule as RELEASE's success branch above, body
        // never inspected.
        if message.extra.iter().any(|c| c.currency_id != SHELL_CURRENCY_ID) {
            return Err(ids::INVALID_CALLBACK);
        }
        let new_bytes = core_crate::State::refund_success_fast_at(input.state, base);
        return Ok(MessageOutput::success(StateUpdate::FullReplace(new_bytes)));
    }
    // Strict, unlike RELEASE's failure branch above: see docs/SPEC.md's
    // "Delivery" for why a stuck REFUND slot is a narrower, pledger-local
    // risk rather than a campaign-wide one.
    let currency =
        core_crate::State::header_funding_currency_id(input.state).map_err(core_err_to_status)?;
    if principal_amount(message.extra, currency) != amount || !message.body.is_empty() {
        return Err(ids::INVALID_CALLBACK);
    }
    let new_bytes =
        core_crate::State::refund_failure_fast_at(input.state, base).map_err(core_err_to_status)?;
    Ok(MessageOutput::success(StateUpdate::FullReplace(new_bytes)))
}

fn principal_amount(extra: avm_contract_sdk::CurrencyAmounts<'_>, currency_id: u32) -> u128 {
    extra.iter().find(|c| c.currency_id == currency_id).map(|c| c.amount).unwrap_or(0)
}

#[cfg(target_arch = "wasm32")]
avm_contract_sdk::export_message_contract!(Crowdfund);
