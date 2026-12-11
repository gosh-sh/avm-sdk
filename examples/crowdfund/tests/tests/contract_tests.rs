//! Host tests for the `crowdfund` contract crate's SDK-facing dispatch.
//!
//! Deadline/grace window boundaries, cap/min_pledge/goal-reachability
//! logic, conservation and Err-atomicity are exercised directly against
//! `avm-crowdfund-core` in `core/tests/core_tests.rs` instead, where no
//! wire format is needed at all. This file covers what only exists at the
//! SDK layer: currency/fee attachment checks, seq, callback header/extra
//! validation (there is no receipt body left to validate -- a
//! success callback's own body is never inspected at all) and the
//! RELEASE callback's own `source == beneficiary` check, and dispatch
//! routing between RELEASE's and REFUND's pending_id spaces.
//!
//! PLEDGE/REFUND request/RELEASE request are
//! INTERNAL messages only (`internal_call` below), not external calls --
//! there is no `MAX_TTL`/message-expiry concept left to test, since `InternalMessage`
//! carries no `expire_at` field at all. `external()`/`call` still exist
//! only for `init` (deploy stays an external mechanism) and for the one
//! test that confirms an external caller is now rejected outright.
//!
//! The byte-level `frame`/`external`/`callback_message` helpers below are
//! a direct, faithful port of `examples/bounty-escrow/tests/tests/
//! regression.rs`'s own helpers of the same name (same canonical wire
//! format, shared across all contracts via `avm-contract-sdk`'s
//! `decode_message_input` -- not contract-specific, so not invented
//! here), extended with `extra`/`body` encoding on the callback path
//! (verified directly against `crates/avm-contract-sdk/src/input.rs`'s
//! `decode_internal_message`, since this contract's own callback checks
//! `extra`/`body` and the reference helper did not need to encode them).

use avm_contract_sdk::{
    decode_message_input, encode_message_output, AccountAddress, Contract, MessageOutput,
    StateUpdate,
};
use avm_crowdfund::ids;
use avm_crowdfund_core::State;

const CCY: u32 = 10;
const SHELL_CCY: u32 = 2;
const GOAL: u128 = 100;
/// Passed as `init`'s own `duration` argument everywhere below
/// (seconds from the deploying call's own `block_time`), not an
/// absolute deadline -- kept under this name, and every existing call
/// site keeps deploying at `block_time = 0`, so the stored absolute
/// `State.deadline` this produces is still numerically `1_000`
/// everywhere this constant is used (`0 + DEADLINE = DEADLINE`).
const DEADLINE: u32 = 1_000;
const GRACE: u32 = 100;
const FUEL_RESERVE: u128 = 1;
const MIN_PLEDGE: u128 = 1;
const CONTRACT: AccountAddress = AccountAddress { dapp_id: [0x99; 32], account_id: [0x01; 32] };
const BENEFICIARY: AccountAddress = AccountAddress { dapp_id: [0x42; 32], account_id: [0x43; 32] };
const WALLET_DAPP: [u8; 32] = [0x55; 32];

/// A pledger's own wallet `AccountAddress` -- PLEDGE/REFUND/
/// RELEASE callers are `Caller::Internal(wallet)`, and the row key is
/// this full 64-byte address, not a 32-byte pubkey.
fn pledger(id: u8) -> AccountAddress {
    AccountAddress { dapp_id: WALLET_DAPP, account_id: [id; 32] }
}
fn dest_addr(tag: u8) -> AccountAddress {
    AccountAddress { dapp_id: WALLET_DAPP, account_id: [tag; 32] }
}
fn write_address(b: &mut [u8], offset: usize, a: AccountAddress) {
    b[offset..offset + 32].copy_from_slice(&a.dapp_id);
    b[offset + 32..offset + 64].copy_from_slice(&a.account_id);
}
fn address_bytes(a: AccountAddress) -> [u8; 64] {
    let mut out = [0u8; 64];
    write_address(&mut out, 0, a);
    out
}

fn pledge_body(seq: u64, amount: u128) -> Vec<u8> {
    let mut b = Vec::with_capacity(24);
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&amount.to_le_bytes());
    b
}
fn refund_body(seq: u64, dest: AccountAddress) -> Vec<u8> {
    let mut b = Vec::with_capacity(72);
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&dest.dapp_id);
    b.extend_from_slice(&dest.account_id);
    b
}

fn envelope(init: &[u8]) -> Vec<u8> {
    let mut b = vec![0; 288];
    b[..4].copy_from_slice(b"ACDP");
    b[268..272].copy_from_slice(&(init.len() as u32).to_le_bytes());
    b.extend_from_slice(init);
    b
}

/// The third field is `duration` (seconds from the `init`
/// call's own `block_time`), not an absolute `deadline` -- same byte
/// offset, same write, only the caller-facing meaning changed.
fn init_data(
    funding_ccy: u32,
    goal: u128,
    duration: u32,
    grace: u32,
    beneficiary: AccountAddress,
    fuel_reserve: u128,
    min_pledge: u128,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(124);
    b.extend_from_slice(&funding_ccy.to_le_bytes());
    b.extend_from_slice(&goal.to_le_bytes());
    b.extend_from_slice(&duration.to_le_bytes());
    b.extend_from_slice(&grace.to_le_bytes());
    b.extend_from_slice(&address_bytes(beneficiary));
    b.extend_from_slice(&fuel_reserve.to_le_bytes());
    b.extend_from_slice(&min_pledge.to_le_bytes());
    b
}

/// Top-level `MessageInput` envelope. `source: None` => `Caller::External(actor)`;
/// `Some(addr)` => `Caller::Internal(addr)`.
fn frame(
    message: &[u8],
    state: &[u8],
    actor: [u8; 32],
    source: Option<AccountAddress>,
    destination: AccountAddress,
    time: u32,
) -> Vec<u8> {
    let mut b = Vec::from(*b"ACMI");
    b.extend_from_slice(&1u64.to_le_bytes());
    b.extend_from_slice(&time.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(&[0x12; 32]);
    b.push(u8::from(source.is_none()));
    b.extend_from_slice(&[0; 7]);
    if let Some(a) = source {
        b.extend_from_slice(&a.dapp_id);
        b.extend_from_slice(&a.account_id);
        b.extend_from_slice(&[0; 32]);
    } else {
        b.extend_from_slice(&[0; 64]);
        b.extend_from_slice(&actor);
    }
    b.extend_from_slice(&destination.dapp_id);
    b.extend_from_slice(&destination.account_id);
    b.extend_from_slice(&[0x44; 32]);
    b.extend_from_slice(&[0; 8]);
    b.extend_from_slice(&0u16.to_le_bytes()); // MessageInput.extra: unused by this contract
    b.extend_from_slice(&(state.len() as u32).to_le_bytes());
    b.extend_from_slice(state);
    b.extend_from_slice(&(message.len() as u32).to_le_bytes());
    b.extend_from_slice(message);
    b.extend_from_slice(&4u32.to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b
}

/// EXTERNAL_HEADER_LEN=192 canonical external-message encoding. Only used
/// for `init` (deploy) and for `external_caller_rejected_for_pledge` --
/// every other business method moved to `internal_call` below.
#[allow(clippy::too_many_arguments)]
fn external(
    body: &[u8],
    actor: [u8; 32],
    method: u64,
    extra: &[(u32, u128)],
    destination: AccountAddress,
    deploy: bool,
    nonce: u64,
    created_at: u32,
    expire_at: u32,
) -> Vec<u8> {
    let mut b = vec![0; 192];
    b[0] = 1;
    b[1] = if deploy { 3 } else { 1 };
    b[2..4].copy_from_slice(&(extra.len() as u16).to_le_bytes());
    b[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    b[8..16].copy_from_slice(&method.to_le_bytes());
    b[16..32].copy_from_slice(&10_000u128.to_le_bytes());
    b[32..40].copy_from_slice(&nonce.to_le_bytes());
    b[40..44].copy_from_slice(&created_at.to_le_bytes());
    b[44..48].copy_from_slice(&expire_at.to_le_bytes());
    write_address(&mut b, 48, destination);
    b[112..144].copy_from_slice(&actor);
    b[144..146].copy_from_slice(&64u16.to_le_bytes());
    for (id, n) in extra {
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&n.to_le_bytes());
    }
    b.extend_from_slice(body);
    b.extend_from_slice(&[0; 64]);
    b
}

/// INTERNAL_HEADER_LEN=176 canonical internal-message encoding for an
/// ordinary (non-callback) business call: `INTERNAL_FLAG_CALLBACK` left
/// at 0, no callback suffix -- `extra`/`body` follow the header directly,
/// same relative position as in a callback message once its own suffix
/// is skipped (see `callback_message` below).
fn internal_message(
    source: AccountAddress,
    method: u64,
    extra: &[(u32, u128)],
    body: &[u8],
) -> Vec<u8> {
    let mut b = vec![0; 176];
    b[2..4].copy_from_slice(&(extra.len() as u16).to_le_bytes());
    b[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    b[8..16].copy_from_slice(&method.to_le_bytes());
    write_address(&mut b, 48, source);
    write_address(&mut b, 112, CONTRACT);
    for (id, n) in extra {
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&n.to_le_bytes());
    }
    b.extend_from_slice(body);
    b
}

/// Drives PLEDGE/REFUND-request/RELEASE-request as an ordinary internal
/// message from `wallet` (these are internal-only).
fn internal_call(
    state: &[u8],
    wallet: AccountAddress,
    method: u64,
    body: &[u8],
    extra: &[(u32, u128)],
    time: u32,
) -> MessageOutput {
    let message = internal_message(wallet, method, extra, body);
    let b = frame(&message, state, [0; 32], Some(wallet), CONTRACT, time);
    let out = avm_crowdfund::Crowdfund::process_message(decode_message_input(&b).unwrap());
    encode_message_output(&out).expect("every returned effect set must be canonical");
    out
}

/// INTERNAL_HEADER_LEN=176 canonical internal-message encoding, with a
/// callback extension (`cause_msg_hash[32] + cause_address[64] + status[4]`)
/// followed by `extra_count` currency entries and a `body_len`-byte body --
/// both are read by `decode_internal_message` AFTER the callback header,
/// same relative order as a plain (non-callback) internal message.
#[allow(clippy::too_many_arguments)]
fn callback_message(
    source: AccountAddress,
    cause_address: AccountAddress,
    pending_id: u64,
    status: u32,
    extra: &[(u32, u128)],
    body: &[u8],
) -> Vec<u8> {
    let mut b = vec![0; 176];
    b[1] = 1; // INTERNAL_FLAG_CALLBACK
    b[2..4].copy_from_slice(&(extra.len() as u16).to_le_bytes());
    b[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    b[8..16].copy_from_slice(&pending_id.to_le_bytes());
    b[32..40].copy_from_slice(&5u64.to_le_bytes());
    b[40..44].copy_from_slice(&20u32.to_le_bytes());
    write_address(&mut b, 48, source);
    write_address(&mut b, 112, CONTRACT);
    b.extend_from_slice(&[0x77; 32]); // cause_msg_hash, nonzero
    b.extend_from_slice(&cause_address.dapp_id);
    b.extend_from_slice(&cause_address.account_id);
    b.extend_from_slice(&status.to_le_bytes());
    for (id, n) in extra {
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&n.to_le_bytes());
    }
    b.extend_from_slice(body);
    b
}

fn callback(
    state: &[u8],
    source: AccountAddress,
    cause_address: AccountAddress,
    pending_id: u64,
    status: u32,
    extra: &[(u32, u128)],
    body: &[u8],
) -> MessageOutput {
    let msg = callback_message(source, cause_address, pending_id, status, extra, body);
    let b = frame(&msg, state, [0; 32], Some(source), CONTRACT, DEADLINE);
    let out = avm_crowdfund::Crowdfund::process_message(decode_message_input(&b).unwrap());
    encode_message_output(&out).unwrap();
    out
}

fn state_from(out: &MessageOutput) -> Vec<u8> {
    assert_eq!(out.status_code, 0, "expected success, got failure status");
    let Some(StateUpdate::FullReplace(b)) = &out.state_update else { panic!("missing state") };
    b.clone()
}
fn failure(out: &MessageOutput, code: u32) {
    assert_eq!(out.status_code, code);
    assert!(out.state_update.is_none());
    assert!(
        out.outbound_intents.is_empty() && out.callback_intents.is_empty(),
        "a rejected call must not emit effects"
    );
}

const DEPLOYER: [u8; 32] = [0xD0; 32];

/// `duration` is seconds from `block_time` (this call's own
/// deploy time), not an absolute deadline. Every pre-existing call site
/// below keeps deploying at `block_time = 0`, so `duration` and the old
/// absolute `DEADLINE`/`GOAL`-window constants stay numerically
/// identical to before -- only `init_at` deploys
/// at a nonzero `block_time`.
fn init_at(
    funding_ccy: u32,
    goal: u128,
    duration: u32,
    grace: u32,
    fuel_reserve: u128,
    min_pledge: u128,
    block_time: u32,
) -> MessageOutput {
    let message = external(
        &envelope(&init_data(
            funding_ccy,
            goal,
            duration,
            grace,
            BENEFICIARY,
            fuel_reserve,
            min_pledge,
        )),
        DEPLOYER,
        0,
        &[],
        CONTRACT,
        true,
        1,
        0,
        0,
    );
    let b = frame(&message, &[], DEPLOYER, None, CONTRACT, block_time);
    let out = avm_crowdfund::Crowdfund::init(decode_message_input(&b).unwrap());
    if out.status_code == 0 {
        encode_message_output(&out).unwrap();
    }
    out
}
fn init(
    funding_ccy: u32,
    goal: u128,
    duration: u32,
    grace: u32,
    fuel_reserve: u128,
    min_pledge: u128,
) -> MessageOutput {
    init_at(funding_ccy, goal, duration, grace, fuel_reserve, min_pledge, 0)
}
fn deployed() -> Vec<u8> {
    state_from(&init(CCY, GOAL, DEADLINE, GRACE, FUEL_RESERVE, MIN_PLEDGE))
}

// ---------------------------------------------------------------------
// init
// ---------------------------------------------------------------------

#[test]
fn init_success_decodes_to_empty_state() {
    let b = deployed();
    let s = State::decode(&b).unwrap();
    assert_eq!(s.funding_currency_id, CCY);
    assert_eq!(s.goal, GOAL);
    assert_eq!(s.deadline, DEADLINE);
    assert_eq!(s.grace, GRACE);
    assert!(s.rows.is_empty());
}
#[test]
fn init_rejects_shell_funding_currency() {
    failure(
        &init(SHELL_CCY, GOAL, DEADLINE, GRACE, FUEL_RESERVE, MIN_PLEDGE),
        ids::CURRENCY_CANNOT_BE_SHELL,
    );
}
#[test]
fn init_rejects_unreachable_goal() {
    let unreachable_goal = MIN_PLEDGE * (avm_crowdfund_core::MAX_PLEDGERS as u128) + 1;
    failure(
        &init(CCY, unreachable_goal, DEADLINE, GRACE, FUEL_RESERVE, MIN_PLEDGE),
        ids::GOAL_UNREACHABLE,
    );
}
#[test]
fn init_rejects_wrong_init_data_length() {
    let message = external(&envelope(&[1, 2, 3]), DEPLOYER, 0, &[], CONTRACT, true, 1, 0, 0);
    let b = frame(&message, &[], DEPLOYER, None, CONTRACT, 0);
    let out = avm_crowdfund::Crowdfund::init(decode_message_input(&b).unwrap());
    failure(&out, ids::INVALID_ARGS);
}
#[test]
fn init_rejects_attached_currency() {
    let message = external(
        &envelope(&init_data(CCY, GOAL, DEADLINE, GRACE, BENEFICIARY, FUEL_RESERVE, MIN_PLEDGE)),
        DEPLOYER,
        0,
        &[(CCY, 1)],
        CONTRACT,
        true,
        1,
        0,
        0,
    );
    let b = frame(&message, &[], DEPLOYER, None, CONTRACT, 0);
    let out = avm_crowdfund::Crowdfund::init(decode_message_input(&b).unwrap());
    failure(&out, ids::UNSOLICITED_CURRENCY);
}

// ---------------------------------------------------------------------
// Relative duration
// ---------------------------------------------------------------------

#[test]
fn init_at_two_different_block_times_both_succeed_with_deadlines_shifted_by_the_difference() {
    // The SAME init_data bytes (DEADLINE used here as
    // `duration`, unchanged), deployed at two different block times,
    // are both accepted, and the two resulting absolute deadlines
    // differ by exactly the block-time difference.
    let bytes = init_data(CCY, GOAL, DEADLINE, GRACE, BENEFICIARY, FUEL_RESERVE, MIN_PLEDGE);
    let early_time = 0u32;
    let late_time = 500_000u32;
    let early =
        state_from(&init_at(CCY, GOAL, DEADLINE, GRACE, FUEL_RESERVE, MIN_PLEDGE, early_time));
    let late =
        state_from(&init_at(CCY, GOAL, DEADLINE, GRACE, FUEL_RESERVE, MIN_PLEDGE, late_time));
    let early_deadline = State::decode(&early).unwrap().deadline;
    let late_deadline = State::decode(&late).unwrap().deadline;
    assert_eq!(late_deadline - early_deadline, late_time - early_time);
    assert_eq!(early_deadline, early_time + DEADLINE);
    assert_eq!(late_deadline, late_time + DEADLINE);
    // `init_data` itself never reads a clock: rebuilding it is byte-
    // identical regardless of which block_time init is later called at.
    assert_eq!(init_data(CCY, GOAL, DEADLINE, GRACE, BENEFICIARY, FUEL_RESERVE, MIN_PLEDGE), bytes);
}

#[test]
fn init_data_bytes_carry_no_time_dependent_field() {
    // The init_data bytes' own duration field
    // decodes to the same value no matter what -- there is no hidden
    // clock baked into the bytes themselves (mirrors examples/
    // vesting-streams/tests/test_relative_schedule.py's own
    // `test_address_init_preimage_contains_only_schedule_offsets`,
    // which rebuilds its own constructor bytes under two wildly
    // different `BASE_TIME` values and asserts byte-for-byte equality).
    let bytes = init_data(CCY, GOAL, DEADLINE, GRACE, BENEFICIARY, FUEL_RESERVE, MIN_PLEDGE);
    let decoded_duration = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
    assert_eq!(decoded_duration, DEADLINE);
    let bytes_again = init_data(CCY, GOAL, DEADLINE, GRACE, BENEFICIARY, FUEL_RESERVE, MIN_PLEDGE);
    assert_eq!(bytes, bytes_again);
    assert_eq!(u32::from_le_bytes(bytes_again[20..24].try_into().unwrap()), decoded_duration);
    // Not coincidentally equal to a plausible absolute block_time,
    // proving this is a genuine small duration, not a disguised
    // timestamp.
    assert_ne!(decoded_duration, 500_000u32);
}

#[test]
fn init_rejects_zero_duration_and_block_time_plus_duration_overflow() {
    // At the SDK layer: `duration = 0` and an overflowing
    // `block_time + duration` are both rejected with the existing
    // `INVALID_DEADLINE` code. `grace = 0` and `deadline + grace`
    // overflow are already covered at the core layer
    // (core/tests/core_tests.rs's own `init_rejects_zero_grace` /
    // `init_rejects_grace_overflowing_u32`).
    failure(&init_at(CCY, GOAL, 0, GRACE, FUEL_RESERVE, MIN_PLEDGE, 0), ids::INVALID_DEADLINE);
    failure(
        &init_at(CCY, GOAL, 1, GRACE, FUEL_RESERVE, MIN_PLEDGE, u32::MAX),
        ids::INVALID_DEADLINE,
    );
}

// ---------------------------------------------------------------------
// PLEDGE
// ---------------------------------------------------------------------

#[test]
fn pledge_success() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(0, 50), &[(CCY, 50)], 0);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.total_pledged, 50);
}
#[test]
fn pledge_rejects_wrong_currency() {
    let state = deployed();
    let out =
        internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(0, 50), &[(SHELL_CCY, 50)], 0);
    failure(&out, ids::WRONG_CURRENCY);
}
#[test]
fn pledge_rejects_missing_currency() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(0, 50), &[], 0);
    failure(&out, ids::WRONG_CURRENCY);
}
#[test]
fn pledge_rejects_extra_currency() {
    let state = deployed();
    // `extra` must be sorted by currency_id in the canonical wire format.
    let out = internal_call(
        &state,
        pledger(1),
        ids::PLEDGE,
        &pledge_body(0, 50),
        &[(SHELL_CCY, 1), (CCY, 50)],
        0,
    );
    failure(&out, ids::WRONG_CURRENCY);
}
#[test]
fn pledge_rejects_amount_mismatch_with_body() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(0, 50), &[(CCY, 49)], 0);
    failure(&out, ids::WRONG_CURRENCY);
}
#[test]
fn pledge_rejects_bad_seq() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(1, 50), &[(CCY, 50)], 0);
    failure(&out, ids::SEQ_MISMATCH);
}
#[test]
fn pledge_seq_advances_after_success() {
    let state = deployed();
    let state = state_from(&internal_call(
        &state,
        pledger(1),
        ids::PLEDGE,
        &pledge_body(0, 50),
        &[(CCY, 50)],
        0,
    ));
    // Same seq (0) replayed must now mismatch.
    let out = internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(0, 50), &[(CCY, 50)], 0);
    failure(&out, ids::SEQ_MISMATCH);
    // The correct next seq (1) succeeds.
    let out = internal_call(&state, pledger(1), ids::PLEDGE, &pledge_body(1, 50), &[(CCY, 50)], 0);
    assert_eq!(out.status_code, 0);
}

// ---------------------------------------------------------------------
// Caller-model
// ---------------------------------------------------------------------

#[test]
fn external_caller_rejected_for_pledge() {
    // PLEDGE is internal-only. An external call cannot even
    // reach this far on a real network (this contract declares no
    // owner_key_offset, so the network rejects every external with
    // AccountKeyNotAllowed before any charge and before WASM --
    // docs/owner-key-and-external-calls.md:25-29); this test exercises
    // the contract's OWN defense directly, independent of that admission
    // layer.
    let state = deployed();
    let actor = [0x33u8; 32];
    let message =
        external(&pledge_body(0, 50), actor, ids::PLEDGE, &[(CCY, 50)], CONTRACT, false, 1, 0, 300);
    let b = frame(&message, &state, actor, None, CONTRACT, 0);
    let out = avm_crowdfund::Crowdfund::process_message(decode_message_input(&b).unwrap());
    failure(&out, ids::UNAUTHORIZED);
}

#[test]
fn plain_internal_message_with_pending_id_shaped_method_and_no_callback_header_rejected() {
    // method_id == 1 deliberately
    // collides with the small-integer pending_id space (next_pending_id
    // starts at 1), but INTERNAL_FLAG_CALLBACK is left at 0 and there is
    // no callback suffix -- `is_callback()` reads the runtime-set flag
    // bit, never method_id, so this must be rejected as an ordinary
    // unrecognized method, never mistaken for a callback delivery.
    let state = deployed();
    let msg = internal_message(pledger(1), 1, &[], &[]);
    let b = frame(&msg, &state, [0; 32], Some(pledger(1)), CONTRACT, 0);
    let out = avm_crowdfund::Crowdfund::process_message(decode_message_input(&b).unwrap());
    failure(&out, ids::INVALID_ARGS);
}

#[test]
fn beneficiary_address_calling_pledge_is_just_another_row() {
    // crowdfund has no concept of a privileged payee
    // identity for PLEDGE -- the beneficiary's own wallet pledging is
    // ordinary pledger behavior, same as any other address.
    let state = deployed();
    let out = internal_call(&state, BENEFICIARY, ids::PLEDGE, &pledge_body(0, 50), &[(CCY, 50)], 0);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.total_pledged, 50);
    assert_eq!(s.rows.len(), 1);
    assert_eq!(s.rows[0].account, address_bytes(BENEFICIARY));
}

// ---------------------------------------------------------------------
// RELEASE
// ---------------------------------------------------------------------

fn funded() -> Vec<u8> {
    let state = deployed();
    state_from(&internal_call(
        &state,
        pledger(1),
        ids::PLEDGE,
        &pledge_body(0, GOAL),
        &[(CCY, GOAL)],
        0,
    ))
}

#[test]
fn release_success_emits_named_method_outbound_with_empty_body() {
    // The outbound method id is `ids::WALLET_RECEIVE`
    // -- the SDK wallet's own receive selector, not a crowdfund-specific
    // name -- and the body is always empty (no receipt to echo).
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    assert_eq!(out.status_code, 0);
    assert_eq!(out.outbound_intents.len(), 1);
    let ob = &out.outbound_intents[0];
    assert_eq!(ob.method_id, ids::WALLET_RECEIVE);
    assert_eq!(ob.destination, BENEFICIARY);
    assert_eq!(ob.fuel_fee_shells, FUEL_RESERVE);
    assert_eq!(ob.extra, vec![avm_contract_sdk::CurrencyAmount { currency_id: CCY, amount: GOAL }]);
    assert!(ob.body.is_empty());
}
#[test]
fn release_rejects_wrong_fee() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE + 1)],
        DEADLINE,
    );
    failure(&out, ids::WRONG_CURRENCY);
}
#[test]
fn release_rejects_nonempty_body() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[1],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    failure(&out, ids::INVALID_ARGS);
}
#[test]
fn release_callback_success_with_empty_body_and_shell_extra_settles() {
    // A success callback with an empty body and
    // SHELL-only extra settles RELEASE -- there is no receipt to echo
    // anymore, so an empty body is the ONLY well-formed body a real
    // success callback can carry. Empty `extra` (the full reserve spent,
    // nothing returned) is the genuinely new case here --
    // `release_callback_success_with_shell_extra_settles` below already
    // covers a nonzero SHELL-dust extra on success.
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, pending_id, 0, &[], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Released);
}
#[test]
fn release_callback_failure_with_exact_principal_restores_idle() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, pending_id, 31, &[(CCY, GOAL)], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Idle);
}
// The RELEASE failure branch is deliberately TOLERANT (docs/SPEC.md's
// "Delivery"): any non-zero status restores `release_state` to idle as
// long as `cause_address`/`source` and this slot's own `pending_id` match,
// no matter what the returned `extra`/`body` look like. The three tests
// below each probe a different way the returned payload could fail a
// strict check, and each confirms (a) the restore still happens and
// (b) the campaign is not stuck -- a RELEASE retry succeeds afterward.
#[test]
fn release_callback_failure_with_wrong_principal_still_restores_idle_and_retries() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, pending_id, 31, &[(CCY, GOAL - 1)], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Idle);
    let retry = internal_call(
        &state_from(&out),
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    assert_eq!(retry.status_code, 0);
}
#[test]
fn failure_callback_with_nonempty_body_is_rejected_by_the_decoder_itself() {
    // A non-zero-status callback with a non-empty body cannot reach ANY
    // contract's own code at all: `decode_internal_message` itself
    // rejects it (`crates/avm-contract-sdk/src/input.rs:668-673`:
    // `callback.status_code != 0 && !body.is_empty()` => `InvalidValue`).
    // So this specific case of RELEASE's own tolerance -- a failure with
    // a non-empty body -- cannot be exercised through the real wire
    // format; this test documents why, instead of silently dropping the
    // case.
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let msg = callback_message(BENEFICIARY, CONTRACT, pending_id, 31, &[(CCY, GOAL)], &[0xAA; 4]);
    let b = frame(&msg, &state, [0; 32], Some(BENEFICIARY), CONTRACT, DEADLINE);
    assert!(
        decode_message_input(&b).is_err(),
        "the decoder should reject this before any contract runs"
    );
}
#[test]
fn release_callback_failure_with_extra_currencies_still_restores_idle_and_retries() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(
        &state,
        BENEFICIARY,
        CONTRACT,
        pending_id,
        31,
        &[(SHELL_CCY, 5), (CCY, GOAL)],
        &[],
    );
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Idle);
    let retry = internal_call(
        &state_from(&out),
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    assert_eq!(retry.status_code, 0);
}
#[test]
fn release_callback_failure_with_garbage_payload_restores_idle() {
    // A nonzero-status RELEASE callback with a
    // garbage payload restores idle. The payload here is garbage
    // `extra` (three nonsense currency entries), not a garbage BODY --
    // the real wire format enforces `status_code != 0 => body.is_empty()`
    // (`crates/avm-contract-sdk/src/input.rs:668-673`, exercised directly
    // by `failure_callback_with_nonempty_body_is_rejected_by_the_decoder_
    // itself` below), so a nonzero-status callback literally cannot
    // carry a nonempty body through the real decoder at all; garbage
    // `extra` is the only kind of garbage payload such a callback can
    // actually carry. RELEASE's own failure branch is unconditionally
    // tolerant either way -- see docs/SPEC.md's "Delivery".
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(
        &state,
        BENEFICIARY,
        CONTRACT,
        pending_id,
        31,
        &[(SHELL_CCY, 1), (CCY, 7), (77, 999)],
        &[],
    );
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Idle);
}
#[test]
fn callback_with_stale_pending_id_rejected() {
    let state = funded();
    let out1 = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let stale_id = out1.callback_intents[0].handler_method_id;
    let state = state_from(&callback(
        &state_from(&out1),
        BENEFICIARY,
        CONTRACT,
        stale_id,
        31,
        &[(CCY, GOAL)],
        &[],
    ));
    // Retry succeeds with a NEW pending_id.
    let out2 = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE + 1,
    );
    let fresh_id = out2.callback_intents[0].handler_method_id;
    assert_ne!(stale_id, fresh_id);
    // The STALE id, replayed against the now-different pending state, is rejected.
    let out = callback(&state_from(&out2), BENEFICIARY, CONTRACT, stale_id, 0, &[], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}
#[test]
fn callback_with_forged_pending_id_rejected() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, 999_999, 0, &[], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}
#[test]
fn release_callback_from_wrong_source_rejected() {
    // A callback that otherwise carries the right
    // pending_id/cause_address/receipt, but whose own `Caller::Internal`
    // identity is NOT `state.beneficiary`, is rejected. RELEASE always
    // pays `state.beneficiary`, so this is checked directly against it
    // (see `process_callback`'s own `source != beneficiary` check).
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let wrong_source = dest_addr(99);
    assert_ne!(wrong_source, BENEFICIARY);
    let out = callback(&state, wrong_source, CONTRACT, pending_id, 0, &[], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}

// ---------------------------------------------------------------------
// REFUND
// ---------------------------------------------------------------------

fn underfunded() -> Vec<u8> {
    let state = deployed();
    state_from(&internal_call(
        &state,
        pledger(1),
        ids::PLEDGE,
        &pledge_body(0, 50),
        &[(CCY, 50)],
        0,
    ))
}

#[test]
fn refund_success_emits_named_method_outbound_to_caller_supplied_destination() {
    let state = underfunded();
    let dest = dest_addr(7);
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    assert_eq!(out.status_code, 0);
    let ob = &out.outbound_intents[0];
    assert_eq!(ob.method_id, ids::WALLET_RECEIVE);
    assert_eq!(ob.destination, dest);
    assert_eq!(ob.extra, vec![avm_contract_sdk::CurrencyAmount { currency_id: CCY, amount: 50 }]);
    assert!(ob.body.is_empty());
}
#[test]
fn refund_rejects_wrong_fee() {
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, 0)],
        DEADLINE,
    );
    failure(&out, ids::WRONG_CURRENCY);
}
#[test]
fn refund_rejects_bad_seq() {
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(0, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    failure(&out, ids::SEQ_MISMATCH);
}
#[test]
fn refund_rejects_before_deadline() {
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        0,
    );
    failure(&out, ids::REFUND_NOT_YET_OPEN);
}
#[test]
fn refund_blocked_within_grace_when_goal_met() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    failure(&out, ids::REFUND_BLOCKED_GRACE);
}
#[test]
fn refund_opens_after_grace_even_if_goal_met() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE + GRACE,
    );
    assert_eq!(out.status_code, 0);
}
#[test]
fn refund_callback_success_with_empty_body_and_shell_extra_settles() {
    // REFUND side of the same rule -- empty
    // `extra` (nothing returned).
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, dest_addr(7), CONTRACT, pending_id, 0, &[], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert!(s.rows.is_empty());
}
#[test]
fn refund_callback_failure_restores_exactly() {
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, dest_addr(7), CONTRACT, pending_id, 31, &[(CCY, 50)], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.total_pledged, 50);
    assert_eq!(s.rows[0].pledged, 50);
}

// ---------------------------------------------------------------------
// additional callback/auth edge cases
// ---------------------------------------------------------------------

#[test]
fn callback_with_wrong_cause_address_rejected_by_the_decoder_itself() {
    // Mirrors `failure_callback_with_nonempty_body_is_rejected_by_the_
    // decoder_itself`: `decode_internal_message` itself enforces
    // `cause_address == destination` (`crates/avm-contract-sdk/src/
    // input.rs:620`), so this contract's own `header.cause_address !=
    // input.destination` check in `process_callback` can never actually
    // see a mismatch through the real wire format -- a callback with the
    // wrong cause_address is rejected one layer before the contract runs.
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let wrong_cause = AccountAddress { dapp_id: [0x77; 32], account_id: [0x78; 32] };
    let msg = callback_message(BENEFICIARY, wrong_cause, pending_id, 0, &[], &[]);
    let b = frame(&msg, &state, [0; 32], Some(BENEFICIARY), CONTRACT, DEADLINE);
    assert!(
        decode_message_input(&b).is_err(),
        "the decoder should reject a cause_address that doesn't match destination before any contract runs"
    );
}

#[test]
fn refund_callback_failure_with_wrong_principal_rejected_and_row_stays_pending() {
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, dest_addr(7), CONTRACT, pending_id, 31, &[(CCY, 49)], &[]);
    failure(&out, ids::INVALID_CALLBACK);
    // The row's own pending slot is untouched by the rejected callback --
    // decoding the SAME state the callback was rejected against still
    // shows it pending.
    let s = State::decode(&state).unwrap();
    assert_eq!(s.rows[0].pending, Some(avm_crowdfund_core::PendingOut { pending_id, amount: 50 }));
}

#[test]
fn release_callback_success_with_non_shell_extra_rejected() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, pending_id, 0, &[(CCY, 1)], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}

#[test]
fn release_callback_success_with_shell_extra_settles() {
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, pending_id, 0, &[(SHELL_CCY, 3)], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Released);
}

#[test]
fn refund_callback_with_stale_pending_id_after_failed_then_retried_refund_rejected() {
    let state = underfunded();
    let out1 = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let stale_id = out1.callback_intents[0].handler_method_id;
    let state = state_from(&out1);
    // Fail it -- restores pledged/total_pledged, clears the row's own
    // pending, but does NOT roll back the seq bump from the (successful)
    // request itself: that bump happened when the REFUND request was
    // accepted, which is unrelated to the later callback's own
    // success/failure (a REJECTED call -- unlike this one, which
    // the request itself accepted -- commits nothing at all, seq
    // included).
    let out_fail = callback(&state, dest_addr(7), CONTRACT, stale_id, 31, &[(CCY, 50)], &[]);
    let state = state_from(&out_fail);

    // Retry with the already-incremented seq -- fresh pending_id.
    let out2 = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(2, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE + 1,
    );
    let fresh_id = out2.callback_intents[0].handler_method_id;
    assert_ne!(stale_id, fresh_id);
    let state = state_from(&out2);

    // The STALE id, replayed now, no longer matches anything -- row-level
    // or pool-level.
    let out = callback(&state, dest_addr(7), CONTRACT, stale_id, 0, &[], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}

// ---------------------------------------------------------------------
// Callback extras (unused reserve / dust / unexpected
// currency). `docs/fuel-and-fees.md:144-146`: if a callback was
// requested, unused `fuel_fee_shells` reserve is returned to the
// original sender through that SAME callback as ordinary SHELL value
// (burned instead, with no callback). So a real success OR failure
// callback to crowdfund can legitimately carry SHELL in `extra`
// alongside (on failure) the returned `C` principal. See docs/SPEC.md's
// "Delivery" and "Invariants" item 7 for the rule these tests confirm.
// ---------------------------------------------------------------------

#[test]
fn refund_callback_success_with_shell_extra_settles_and_deletes_row() {
    // (a): a success callback carrying unused reserve back as SHELL is
    // ACCEPTED and settles normally -- the REFUND-side analog of
    // `release_callback_success_with_shell_extra_and_correct_receipt_
    // settles` above.
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, dest_addr(7), CONTRACT, pending_id, 0, &[(SHELL_CCY, 3)], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert!(s.rows.is_empty());
}

#[test]
fn refund_callback_failure_with_shell_dust_in_extra_restores_exactly() {
    // (b): a failure callback carrying the correct `C` principal PLUS
    // unused reserve as SHELL is accepted -- `principal_amount` only
    // inspects the entry matching the funding currency, so the extra
    // SHELL entry does not block REFUND failure's otherwise-strict
    // check, and the SHELL itself is not credited anywhere (see
    // docs/SPEC.md's "Invariants" item 7: it stays in this contract's
    // own account balance, outside the byte-level state layout).
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out =
        callback(&state, dest_addr(7), CONTRACT, pending_id, 31, &[(SHELL_CCY, 1), (CCY, 50)], &[]);
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.total_pledged, 50);
    assert_eq!(s.rows[0].pledged, 50);
}

#[test]
fn release_callback_success_with_unexpected_currency_rejected() {
    // (c): the SHELL-only rule on success is not "`C` specifically is
    // rejected" (already shown by `release_callback_success_with_non_
    // shell_extra_rejected` above, using `CCY`) -- a third currency that
    // is neither `C` nor SHELL fails the exact same check. 77 is an
    // arbitrary id distinct from both `CCY`(10) and `SHELL_CCY`(2).
    const UNEXPECTED_CCY: u32 = 77;
    let state = funded();
    let out = internal_call(
        &state,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, BENEFICIARY, CONTRACT, pending_id, 0, &[(UNEXPECTED_CCY, 1)], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}

#[test]
fn refund_callback_success_with_unexpected_currency_rejected() {
    // (c), REFUND side: same SHELL-only rule as RELEASE's success
    // branch, previously untested for REFUND at all.
    const UNEXPECTED_CCY: u32 = 77;
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(&state, dest_addr(7), CONTRACT, pending_id, 0, &[(UNEXPECTED_CCY, 1)], &[]);
    failure(&out, ids::INVALID_CALLBACK);
}

#[test]
fn refund_callback_failure_with_unexpected_currency_ignored_as_dust() {
    // (c): REFUND failure's strictness is scoped to the ONE entry
    // matching the funding currency `C` -- an entirely unexpected third
    // currency (neither `C` nor SHELL) alongside the correct `C`
    // principal does not block acceptance; like SHELL dust, it is
    // simply left unaccounted (docs/SPEC.md's "Invariants" item 7).
    const UNEXPECTED_CCY: u32 = 77;
    let state = underfunded();
    let out = internal_call(
        &state,
        pledger(1),
        ids::REFUND,
        &refund_body(1, dest_addr(7)),
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    );
    let pending_id = out.callback_intents[0].handler_method_id;
    let state = state_from(&out);
    let out = callback(
        &state,
        dest_addr(7),
        CONTRACT,
        pending_id,
        31,
        &[(CCY, 50), (UNEXPECTED_CCY, 1)],
        &[],
    );
    let s = State::decode(&state_from(&out)).unwrap();
    assert_eq!(s.total_pledged, 50);
    assert_eq!(s.rows[0].pledged, 50);
}

// ---------------------------------------------------------------------
// FUND_FEES
// ---------------------------------------------------------------------

/// `input.required_state_output_mode` (docs/runtime-limits.md:77-80) is
/// chosen by the RUNTIME per call, from the previous canonical account
/// image's own size -- not a free per-contract choice (status 43,
/// `VM_ABI_OUTPUT_MISSING`, confirmed directly on the real stand when
/// this branch ignored it). This file's own `frame()` always encodes
/// `required_state_output_mode = FullReplace`, so every native test
/// below sees `FullReplace`, never `DataPatchList` -- both are valid
/// no-ops; this checks whichever one the contract actually returned is
/// a GENUINE no-op (unchanged bytes, or zero patches), not a specific
/// syntax.
fn fund_fees_no_op(out: &MessageOutput, original_state: &[u8]) {
    assert_eq!(out.status_code, 0);
    match &out.state_update {
        Some(StateUpdate::DataPatchList(patches)) => {
            assert!(patches.is_empty(), "fund_fees must patch nothing: {patches:?}")
        }
        Some(StateUpdate::FullReplace(bytes)) => {
            assert_eq!(bytes, original_state, "fund_fees must not change any state byte")
        }
        None => panic!("fund_fees must succeed with a state update, got None"),
    }
}

#[test]
fn fund_fees_accept() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1000)], 0);
    fund_fees_no_op(&out, &state);
    assert_eq!(out.event_intents.len(), 1);
    assert_eq!(out.event_intents[0].event_class, ids::EVENT_FEES_ADDED);
    assert_eq!(out.event_intents[0].event_name, "crowdfund.fees_added");
}

#[test]
fn fund_fees_rejects_empty_extra() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[], 0);
    failure(&out, ids::WRONG_CURRENCY);
}

#[test]
fn fund_fees_rejects_wrong_currency() {
    // Same code (and same explicit "a pledge-currency attempt rejected"
    // requirement): a non-SHELL extra, using this file's own pledge
    // currency constant, must be rejected exactly like any other wrong
    // currency -- fund_fees is SHELL-only, never the funding currency.
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(CCY, 1000)], 0);
    failure(&out, ids::WRONG_CURRENCY);
}

#[test]
fn fund_fees_rejects_zero_amount() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 0)], 0);
    failure(&out, ids::WRONG_CURRENCY);
}

#[test]
fn fund_fees_rejects_two_extra_entries() {
    // `extra.len() != 1` is checked alongside currency/amount in one
    // combined condition (matching PLEDGE's own idiom, lib.rs's
    // `extra.len() != 1 || ...`): SHELL plus a second currency must
    // still be rejected, not silently accepted on the SHELL entry alone.
    let state = deployed();
    let out =
        internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1000), (CCY, 1)], 0);
    failure(&out, ids::WRONG_CURRENCY);
}

#[test]
fn fund_fees_rejects_nonempty_body() {
    let state = deployed();
    let out = internal_call(&state, pledger(1), ids::FUND_FEES, &[1], &[(SHELL_CCY, 1000)], 0);
    failure(&out, ids::INVALID_ARGS);
}

#[test]
fn fund_fees_rejects_external_caller() {
    // `require_internal_business_caller`'s policy, not
    // something fund_fees adds: every business method here is internal-
    // only. Mirrors `external_caller_rejected_for_pledge` exactly.
    let state = deployed();
    let actor = [0x33u8; 32];
    let message =
        external(&[], actor, ids::FUND_FEES, &[(SHELL_CCY, 1000)], CONTRACT, false, 1, 0, 300);
    let b = frame(&message, &state, actor, None, CONTRACT, 0);
    let out = avm_crowdfund::Crowdfund::process_message(decode_message_input(&b).unwrap());
    failure(&out, ids::UNAUTHORIZED);
}

#[test]
fn fund_fees_id_used_as_a_callback_pending_id_is_not_treated_as_fund_fees() {
    // A callback's own `method_id` field is read as a `pending_id`
    // correlation value (process_callback, lib.rs:372), an entirely
    // different dispatch path from process()'s named-method match --
    // routing is decided by the runtime-set INTERNAL_FLAG_CALLBACK bit
    // alone (checked before any method lookup at all), never by
    // whether the id happens to equal ids::FUND_FEES. `ids::FUND_FEES`
    // can never coincide with a real pending_id (next_pending_id starts
    // at 1 and increments by small integers), so this must fail, not
    // silently succeed as a no-op fund_fees call.
    let state = deployed();
    let out = callback(&state, pledger(1), CONTRACT, ids::FUND_FEES, 0, &[(SHELL_CCY, 1000)], &[]);
    assert_ne!(out.status_code, 0, "a callback must never be treated as a fund_fees call");
}

#[test]
fn fund_fees_state_hash_unchanged() {
    // The literal invariant: encode the state before and after, bytes
    // must be identical -- not just "assumed from DataPatchList being
    // empty" but checked directly against the SAME state bytes a real
    // caller would see via `inspect`.
    let state = funded();
    let out = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1000)], 0);
    fund_fees_no_op(&out, &state);
    // DataPatchList(Vec::new()) means "no change" by construction; this
    // double-checks the SOURCE state itself was never touched to build
    // the response (unlike FullReplace, which re-encodes a (possibly
    // mutated) copy) -- confirm by decoding `state` again and comparing
    // to the pre-call encoding.
    let before = State::decode(&state).unwrap();
    assert_eq!(
        before.encode(),
        state,
        "test fixture's own state must already be in canonical form"
    );
}

#[test]
fn fund_fees_repeated_calls_each_succeed_independently() {
    let state = funded();
    let out1 = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 500)], 0);
    fund_fees_no_op(&out1, &state);
    let out2 = internal_call(&state, pledger(2), ids::FUND_FEES, &[], &[(SHELL_CCY, 700)], 1);
    fund_fees_no_op(&out2, &state);
    let out3 = internal_call(&state, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 500)], 2);
    fund_fees_no_op(&out3, &state);
}

#[test]
fn fund_fees_works_in_every_phase() {
    // Zero rows, before deadline.
    let zero_rows = deployed();
    fund_fees_no_op(
        &internal_call(&zero_rows, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1)], 0),
        &zero_rows,
    );
    // Goal met, before deadline, release still idle.
    let goal_met = funded();
    fund_fees_no_op(
        &internal_call(&goal_met, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1)], 0),
        &goal_met,
    );
    // At/after the deadline (RELEASE/REFUND's own open window).
    fund_fees_no_op(
        &internal_call(&goal_met, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1)], DEADLINE),
        &goal_met,
    );
    // Well after deadline+grace (every window closed).
    fund_fees_no_op(
        &internal_call(
            &goal_met,
            pledger(1),
            ids::FUND_FEES,
            &[],
            &[(SHELL_CCY, 1)],
            DEADLINE + GRACE + 1000,
        ),
        &goal_met,
    );
    // After a real RELEASE settles (release_state == Released).
    let pending_state = state_from(&internal_call(
        &goal_met,
        pledger(9),
        ids::RELEASE,
        &[],
        &[(SHELL_CCY, FUEL_RESERVE)],
        DEADLINE,
    ));
    let released = state_from(&callback(&pending_state, BENEFICIARY, CONTRACT, 1, 0, &[], &[]));
    let s = State::decode(&released).unwrap();
    assert_eq!(s.release_state, avm_crowdfund_core::ReleaseState::Released);
    fund_fees_no_op(
        &internal_call(&released, pledger(1), ids::FUND_FEES, &[], &[(SHELL_CCY, 1)], DEADLINE),
        &released,
    );
}

// ---------------------------------------------------------------------
// max-state ladder case generator
// ---------------------------------------------------------------------
//
// Ignored by default; run explicitly, once per row count N:
//   GEN_N=<N> GEN_OUTPUT=<path>.jsonl GEN_CODE_HASH=<hex> \
//     cargo +1.99.1 test --test contract_tests --locked --offline \
//     -- --ignored --exact generate_max_state_cases
//
// Reuses this file's own `frame`/`internal_message`/`callback_message`
// wire-format helpers and runs the REAL native contract
// (`avm_crowdfund::Crowdfund::process_message`) for every case, so every
// expected output/status comes from actually running the contract, not
// from a hand-written expectation. `pledge()`'s own `MAX_PLEDGERS` guard
// (500, unrelated to this probe) would reject any row
// beyond it, so the N-row state is built directly via `State`'s and
// `Row`'s own public fields instead -- the same technique
// `refund_rejects_a_row_with_zero_pledged_and_no_pending` already uses to
// reach a row shape no real transition sequence can -- rather than by
// changing `MAX_PLEDGERS` itself.
//
// Writes one JSONL `--tests` file (the exact schema
// `avm-local-stand check-contract-tests` consumes, confirmed by reading a
// real captured `*.native.jsonl` file: `code_hash`/`fuel_budget`/
// `output_cap`/`entrypoint`/`input`/`result`/`vm_status`/`trap_class`/
// `fuel_used`/`output`) per invocation. `fuel_used` is written as `0`:
// a native run cannot know the real guest FUEL cost -- only the real wasm
// replay (`check-contract-tests`) can, and reporting that actual cost is
// the ladder driver's job (`scripts/capture_memory.py`), not this
// generator's.
#[test]
#[ignore]
fn generate_max_state_cases() {
    use avm_crowdfund_core::{PendingOut, ReleaseState, Row, State};
    use std::env;
    use std::fs::File;
    use std::io::Write;

    // Documented constants (docs/runtime-limits.md:29,
    // `max_message_execution_fuel = 1031871955`; docs/runtime-limits.md:
    // 84-85, the message-output envelope's own 1048576-byte cap),
    // re-confirmed directly against
    // the real deployment build via `check-contract-tests --memory-payment`:
    // the stand's own message FUEL cap and output
    // capacity, not generator-specific or version-specific to this crate.
    const FUEL_BUDGET: u64 = 1_031_871_955;
    const OUTPUT_CAP: u64 = 1_048_576;

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    /// A distinct pledger wallet `AccountAddress` per index -- rows
    /// are keyed by the full 64-byte address, not a 32-byte id.
    fn account(i: usize) -> AccountAddress {
        // `0xAA` dapp_id prefix keeps every account nonzero even at i=0 --
        // an all-zero actor is rejected as a reserved/invalid address.
        let mut account_id = [0xAAu8; 32];
        account_id[28..32].copy_from_slice(&(i as u32).to_be_bytes());
        AccountAddress { dapp_id: [0xAA; 32], account_id }
    }
    fn base_rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| Row {
                account: address_bytes(account(i)),
                pledged: 10 + (i as u128 % 5),
                seq: 1,
                pending: None,
            })
            .collect()
    }
    fn base_state(rows: Vec<Row>, goal: u128, release_state: ReleaseState) -> State {
        let total_pledged = rows.iter().map(|r| r.pledged).sum();
        State {
            funding_currency_id: CCY,
            goal,
            deadline: DEADLINE,
            grace: GRACE,
            beneficiary: address_bytes(BENEFICIARY),
            fuel_reserve: FUEL_RESERVE,
            min_pledge: MIN_PLEDGE,
            total_pledged,
            next_pending_id: 2,
            release_state,
            rows,
        }
    }
    fn build_internal(
        state: &[u8],
        wallet: AccountAddress,
        method: u64,
        body: &[u8],
        extra: &[(u32, u128)],
        time: u32,
    ) -> Vec<u8> {
        let message = internal_message(wallet, method, extra, body);
        frame(&message, state, [0; 32], Some(wallet), CONTRACT, time)
    }
    #[allow(clippy::too_many_arguments)]
    fn build_callback(
        state: &[u8],
        source: AccountAddress,
        cause: AccountAddress,
        pending_id: u64,
        status: u32,
        extra: &[(u32, u128)],
        body: &[u8],
        time: u32,
    ) -> Vec<u8> {
        let msg = callback_message(source, cause, pending_id, status, extra, body);
        frame(&msg, state, [0; 32], Some(source), CONTRACT, time)
    }

    let n: usize = env::var("GEN_N").expect("set GEN_N").parse().expect("GEN_N must be an integer");
    let output_path = env::var("GEN_OUTPUT").expect("set GEN_OUTPUT");
    let code_hash = env::var("GEN_CODE_HASH").expect("set GEN_CODE_HASH");
    let mut file = File::create(&output_path).expect("create GEN_OUTPUT");

    // Every case asserts its OWN intended outcome before being
    // written, so a case meant to succeed (all 13 of this generator's
    // cases are, `fund_fees` is the 13th) can
    // never be silently written as a rejection -- exactly what happened
    // at N>100 against the real (MAX_PLEDGERS=100) contract before this
    // fix: `State::decode`'s own row-count guard rejected every
    // request-type case with status 4012 (TooManyPledgers) before the
    // real PLEDGE/REFUND/RELEASE logic ever ran, and the generator wrote
    // that rejection down as if it were the intended successful case.
    // `Rejected` is unused by this generator's own 13 cases (all 13 are
    // meant to succeed) but kept so a future case that IS an intentional
    // rejection has somewhere to say so.
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    enum Expect {
        Success,
        Rejected,
    }

    // `vm_status` is the RUNTIME-level trap/completion status (0 = ran
    // without trapping), confirmed from a real captured `*.native.jsonl`
    // row and from `docs/runtime-limits.md`'s own status list (31/30/56/
    // 43 are all runtime-level outcomes) -- NOT this contract's own
    // logical `MessageOutput.status_code` (e.g. 4012), which lives
    // encoded inside `output` instead, and is ALSO recorded here as the
    // extra `contract_status` field -- confirmed tolerated by
    // `check-contract-tests` directly (a real run against a real wasm
    // with this extra field present still reported `"passed":true`), so
    // no side file is needed. Every case this generator builds is a
    // normal, non-trapping dispatch, so `vm_status` is always 0.
    let mut write_case = |label: &str, expect: Expect, input: Vec<u8>| {
        let out = avm_crowdfund::Crowdfund::process_message(decode_message_input(&input).unwrap());
        match expect {
            Expect::Success => {
                assert_eq!(
                    out.status_code, 0,
                    "case {label} (n={n}) was meant to succeed but was rejected with status {}",
                    out.status_code
                );
                assert!(
                    out.state_update.is_some(),
                    "case {label} (n={n}) succeeded but produced no state_update"
                );
            }
            Expect::Rejected => {
                assert_ne!(
                    out.status_code, 0,
                    "case {label} (n={n}) was meant to be an intentional rejection but succeeded"
                );
            }
        }
        let output =
            encode_message_output(&out).expect("every returned effect set must be canonical");
        let line = format!(
            "{{\"code_hash\":\"{code_hash}\",\"fuel_budget\":{FUEL_BUDGET},\"output_cap\":{OUTPUT_CAP},\
             \"entrypoint\":\"process_message\",\"input\":\"{}\",\"result\":\"ok\",\"vm_status\":0,\
             \"trap_class\":\"none\",\"fuel_used\":0,\"output\":\"{}\",\"contract_status\":{}}}\n",
            to_hex(&input),
            to_hex(&output),
            out.status_code,
        );
        file.write_all(line.as_bytes()).unwrap();
        // Also print which StateOutputMode variant this
        // case's own output used, diagnostic only (not part of the JSONL
        // the replay tool reads) -- lets this already-ignored generator
        // double as the one place that can observe, per case, whether the
        // contract's own `match input.required_state_output_mode` branch
        // (contracts/crowdfund/src/lib.rs's FUND_FEES arm, and every other
        // branch via its own `finish`/equivalent) chose FullReplace or
        // DataPatchList for a REAL N-row canonical state, without needing
        // a CLI surface the stand does not expose for internal (wallet-
        // dispatched) messages.
        let mode = match &out.state_update {
            Some(StateUpdate::FullReplace(_)) => "FullReplace",
            Some(StateUpdate::DataPatchList(_)) => "DataPatchList",
            None => "none",
        };
        println!("case {label}: n={n} status={} mode={mode}", out.status_code);
    };

    // PLEDGE, new row (account n, not yet in the N-row state). At
    // n == MAX_PLEDGERS exactly (N=500), this new row
    // would be the (MAX_PLEDGERS+1)-th, correctly rejected by `pledge()`'s
    // own row-count guard (TOO_MANY_PLEDGERS) -- a real, intended cap, not
    // the N>100-vs-old-MAX_PLEDGERS=100 generator bug the comment above
    // already fixed. `Expect::Rejected` (kept unused since that fix,
    // until now) is exactly for this: an intentional rejection the
    // generator itself must expect, not a false "succeeded" write-down.
    let rows = base_rows(n);
    let not_met = base_state(rows, 1_000_000_000, ReleaseState::Idle);
    let new_row_expect =
        if n >= avm_crowdfund_core::MAX_PLEDGERS { Expect::Rejected } else { Expect::Success };
    write_case(
        "pledge_new_row",
        new_row_expect,
        build_internal(
            &not_met.encode(),
            account(n),
            ids::PLEDGE,
            &pledge_body(0, 20),
            &[(CCY, 20)],
            0,
        ),
    );

    // PLEDGE, top-up of an existing row (account 0, seq 1).
    write_case(
        "pledge_top_up",
        Expect::Success,
        build_internal(
            &not_met.encode(),
            account(0),
            ids::PLEDGE,
            &pledge_body(1, 5),
            &[(CCY, 5)],
            0,
        ),
    );

    // fund_fees: permissionless SHELL-only top-up. Reads and writes no
    // state at all (contracts/crowdfund/src/lib.rs's own FUND_FEES
    // branch never inspects the row table or any phase field), so N
    // does not change its own logic -- included in the max-state ladder
    // anyway so its own replay/capture figures exist
    // at the same N as every other case, including the N=500 production
    // ceiling.
    write_case(
        "fund_fees",
        Expect::Success,
        build_internal(&not_met.encode(), account(n), ids::FUND_FEES, &[], &[(SHELL_CCY, 1000)], 0),
    );

    // REFUND request: post-deadline, goal not met.
    write_case(
        "refund_request",
        Expect::Success,
        build_internal(
            &not_met.encode(),
            account(0),
            ids::REFUND,
            &refund_body(1, dest_addr(7)),
            &[(SHELL_CCY, FUEL_RESERVE)],
            DEADLINE,
        ),
    );

    // RELEASE request: goal met, inside the grace window.
    let total: u128 = base_rows(n).iter().map(|r| r.pledged).sum();
    let met = base_state(base_rows(n), total, ReleaseState::Idle);
    write_case(
        "release_request",
        Expect::Success,
        build_internal(
            &met.encode(),
            pledger(9),
            ids::RELEASE,
            &[],
            &[(SHELL_CCY, FUEL_RESERVE)],
            DEADLINE,
        ),
    );

    // RELEASE callback: header-only, success and failure -- row count
    // should not matter, since this path never scans the row table.
    let release_pending = base_state(base_rows(n), total, ReleaseState::Pending(1));
    let release_pending_bytes = release_pending.encode();
    write_case(
        "release_callback_success",
        Expect::Success,
        build_callback(&release_pending_bytes, BENEFICIARY, CONTRACT, 1, 0, &[], &[], DEADLINE),
    );
    write_case(
        "release_callback_failure",
        Expect::Success,
        build_callback(
            &release_pending_bytes,
            BENEFICIARY,
            CONTRACT,
            1,
            31,
            &[(CCY, total)],
            &[],
            DEADLINE,
        ),
    );

    // REFUND callback: single bounded linear scan for the pending row --
    // first/middle/last position is exactly what should move the cost,
    // success and failure each.
    for (label, pos) in [("first", 0usize), ("middle", n / 2), ("last", n.saturating_sub(1))] {
        let mut rows = base_rows(n);
        let amount = rows[pos].pledged;
        rows[pos].pledged = 0;
        rows[pos].pending = Some(PendingOut { pending_id: 1, amount });
        let state = base_state(rows, 1_000_000_000, ReleaseState::Idle);
        let bytes = state.encode();
        write_case(
            &format!("refund_callback_success_{label}"),
            Expect::Success,
            build_callback(&bytes, dest_addr(7), CONTRACT, 1, 0, &[], &[], DEADLINE),
        );
        write_case(
            &format!("refund_callback_failure_{label}"),
            Expect::Success,
            build_callback(&bytes, dest_addr(7), CONTRACT, 1, 31, &[(CCY, amount)], &[], DEADLINE),
        );
    }
}
