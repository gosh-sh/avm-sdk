//! Host tests for `avm-crowdfund-core`'s pure state machine. No SDK wire
//! format involved here -- that layer (wrong/missing/extra currency, bad
//! seq, callback replay/forgery) is exercised in
//! `tests/tests/contract_tests.rs` instead (which has no message-expiry
//! concept to test at all: every business call is internal, and
//! `InternalMessage` carries no `expire_at` field).

use avm_crowdfund_core::{Error, ReleaseState, Row, State, MAX_AMOUNT, MAX_PLEDGERS};

const CCY: u32 = 10;
const SHELL: u32 = 2;
const GOAL: u128 = 100; // must be <= MIN_PLEDGE * MAX_PLEDGERS (the init floor check)
                        // Passed as `State::new`'s own `duration` argument everywhere below
                        // (seconds from its own `block_time` argument), not an absolute
                        // deadline -- kept under this name; every existing call site keeps
                        // `block_time = 0`, so the resulting `State.deadline` is still
                        // numerically `1_000` wherever this constant was already used.
const DEADLINE: u32 = 1_000;
const GRACE: u32 = 100;
const FUEL: u128 = 1;
const MIN_PLEDGE: u128 = 1;

fn addr(tag: u8) -> [u8; 64] {
    [tag; 64]
}
/// A pledger's own 64-byte wallet `AccountAddress` bytes (rows are keyed
/// by the full `dapp_id ++ account_id`, not a 32-byte id alone -- see
/// `ROW_BYTES`'s doc comment in `core/src/lib.rs`). Every byte equal
/// to `tag` is an arbitrary, SDK-agnostic choice that still produces a
/// distinct, correctly-sortable account per distinct `tag`.
fn acct(tag: u8) -> [u8; 64] {
    [tag; 64]
}
/// Two rows whose `account_id` half is equal but `dapp_id` half differs:
/// same 32-byte tail, different 32-byte head.
fn acct_dapp(dapp_tag: u8, account_tag: u8) -> [u8; 64] {
    let mut a = [account_tag; 64];
    a[..32].fill(dapp_tag);
    a
}
/// A distinct account per `usize` index, collision-free up to `usize::MAX`
/// (unlike `acct`'s own `u8` tag, which wraps every 256 -- needed once
/// MAX_PLEDGERS exceeds 256).
fn acct_wide(i: usize) -> [u8; 64] {
    let mut a = [0x11u8; 64];
    a[56..].copy_from_slice(&(i as u64).to_le_bytes());
    a
}

fn new_state() -> State {
    State::new(CCY, GOAL, DEADLINE, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 0).unwrap()
}

// ---- init validation ----

#[test]
fn init_rejects_shell_currency() {
    assert_eq!(
        State::new(SHELL, GOAL, DEADLINE, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 0).unwrap_err(),
        Error::CurrencyCannotBeShell
    );
}
#[test]
fn init_rejects_zero_goal() {
    assert_eq!(
        State::new(CCY, 0, DEADLINE, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 0).unwrap_err(),
        Error::InvalidGoal
    );
}
#[test]
fn init_rejects_goal_over_max() {
    assert_eq!(
        State::new(CCY, MAX_AMOUNT + 1, DEADLINE, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 0)
            .unwrap_err(),
        Error::InvalidGoal
    );
}
#[test]
fn init_rejects_zero_min_pledge() {
    assert_eq!(
        State::new(CCY, GOAL, DEADLINE, GRACE, addr(0xAA), FUEL, 0, 0).unwrap_err(),
        Error::InvalidMinPledge
    );
}
#[test]
fn init_rejects_zero_fuel_reserve() {
    assert_eq!(
        State::new(CCY, GOAL, DEADLINE, GRACE, addr(0xAA), 0, MIN_PLEDGE, 0).unwrap_err(),
        Error::InvalidFuelReserve
    );
}
#[test]
fn init_rejects_zero_grace() {
    assert_eq!(
        State::new(CCY, GOAL, DEADLINE, 0, addr(0xAA), FUEL, MIN_PLEDGE, 0).unwrap_err(),
        Error::InvalidGrace
    );
}
#[test]
fn init_rejects_grace_overflowing_u32() {
    assert_eq!(
        State::new(CCY, GOAL, u32::MAX, 1, addr(0xAA), FUEL, MIN_PLEDGE, 0).unwrap_err(),
        Error::InvalidGrace
    );
}
#[test]
fn init_rejects_zero_duration_and_block_time_plus_duration_overflow() {
    // `State::new`'s third parameter is `duration` (seconds from
    // `block_time`), not an absolute deadline -- there is no "deadline
    // not in the future" case to test (a nonzero duration added to any
    // `block_time` that doesn't overflow is always in the future by
    // construction). The two failure modes tested here: `duration == 0`,
    // and `block_time + duration` itself overflowing `u32`.
    assert_eq!(
        State::new(CCY, GOAL, 0, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 100).unwrap_err(),
        Error::InvalidDeadline
    );
    assert_eq!(
        State::new(CCY, GOAL, 1, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, u32::MAX).unwrap_err(),
        Error::InvalidDeadline
    );
}
#[test]
fn init_rejects_zero_beneficiary() {
    assert_eq!(
        State::new(CCY, GOAL, DEADLINE, GRACE, [0u8; 64], FUEL, MIN_PLEDGE, 0).unwrap_err(),
        Error::InvalidArgs
    );
}
#[test]
fn init_rejects_unreachable_goal() {
    // min_pledge * MAX_PLEDGERS < goal: cannot be reached even with every
    // slot filled at the bare minimum.
    let goal = MIN_PLEDGE * (MAX_PLEDGERS as u128) + 1;
    assert_eq!(
        State::new(CCY, goal, DEADLINE, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 0).unwrap_err(),
        Error::GoalUnreachable
    );
}
#[test]
fn init_accepts_goal_exactly_at_floor() {
    let goal = MIN_PLEDGE * (MAX_PLEDGERS as u128);
    assert!(State::new(CCY, goal, DEADLINE, GRACE, addr(0xAA), FUEL, MIN_PLEDGE, 0).is_ok());
}
#[test]
fn init_succeeds_and_roundtrips() {
    let s = new_state();
    let bytes = s.encode();
    assert_eq!(State::decode(&bytes).unwrap(), s);
}

// ---- PLEDGE ----

#[test]
fn pledge_creates_row_and_updates_total() {
    let mut s = new_state();
    s.pledge(acct(1), 500, 0).unwrap();
    assert_eq!(s.total_pledged, 500);
    assert_eq!(s.rows.len(), 1);
    assert_eq!(s.rows[0].pledged, 500);
    assert_eq!(s.rows[0].seq, 1);
}
#[test]
fn pledge_top_up_increments_seq_and_pledged() {
    let mut s = new_state();
    s.pledge(acct(1), 500, 0).unwrap();
    s.pledge(acct(1), 300, 1).unwrap();
    assert_eq!(s.total_pledged, 800);
    assert_eq!(s.rows[0].pledged, 800);
    assert_eq!(s.rows[0].seq, 2);
}
#[test]
fn pledge_rejects_zero_amount() {
    let mut s = new_state();
    assert_eq!(s.pledge(acct(1), 0, 0).unwrap_err(), Error::InvalidArgs);
}
#[test]
fn pledge_rejects_amount_over_max() {
    let mut s = new_state();
    assert_eq!(s.pledge(acct(1), MAX_AMOUNT + 1, 0).unwrap_err(), Error::InvalidArgs);
}
#[test]
fn pledge_rejects_row_exceeding_max_amount() {
    let mut s = new_state();
    s.pledge(acct(1), MAX_AMOUNT, 0).unwrap();
    assert_eq!(s.pledge(acct(1), 1, 1).unwrap_err(), Error::ExceedsMaxAmount);
}
#[test]
fn pledge_rejects_below_min_pledge() {
    let mut s = State::new(CCY, GOAL, DEADLINE, GRACE, addr(0xAA), FUEL, 100, 0).unwrap();
    assert_eq!(s.pledge(acct(1), 50, 0).unwrap_err(), Error::BelowMinPledge);
}
#[test]
fn pledge_rejects_at_exactly_deadline() {
    let mut s = new_state();
    assert_eq!(s.pledge(acct(1), 500, DEADLINE).unwrap_err(), Error::PledgeWindowClosed);
}
#[test]
fn pledge_accepts_one_second_before_deadline() {
    let mut s = new_state();
    assert!(s.pledge(acct(1), 500, DEADLINE - 1).is_ok());
}
#[test]
fn pledge_rejects_after_deadline() {
    let mut s = new_state();
    assert_eq!(s.pledge(acct(1), 500, DEADLINE + 1).unwrap_err(), Error::PledgeWindowClosed);
}
#[test]
fn pledge_rejects_too_many_pledgers() {
    let s = State::new(CCY, 1, DEADLINE, GRACE, addr(0xAA), FUEL, 1, 0).unwrap();
    let mut s = s;
    for i in 0..MAX_PLEDGERS {
        s.pledge(acct_wide(i), 1, 0).unwrap();
    }
    assert_eq!(s.pledge(acct_wide(MAX_PLEDGERS), 1, 0).unwrap_err(), Error::TooManyPledgers);
}
#[test]
fn pledge_top_up_does_not_count_against_row_cap() {
    let s = State::new(CCY, 1, DEADLINE, GRACE, addr(0xAA), FUEL, 1, 0).unwrap();
    let mut s = s;
    for i in 0..MAX_PLEDGERS {
        s.pledge(acct_wide(i), 1, 0).unwrap();
    }
    // Topping up an EXISTING row must still work once the cap is full.
    assert!(s.pledge(acct_wide(0), 1, 0).is_ok());
}
#[test]
fn pledge_err_leaves_state_byte_identical() {
    let mut s = new_state();
    s.pledge(acct(1), 500, 0).unwrap();
    let before = s.encode();
    let mut s2 = State::decode(&before).unwrap();
    assert!(s2.pledge(acct(2), 0, 0).is_err()); // zero amount
    assert_eq!(s2.encode(), before);
}

// ---- RELEASE ----

fn funded_state() -> State {
    let mut s = new_state();
    s.pledge(acct(1), GOAL, 0).unwrap();
    s
}

#[test]
fn release_rejects_before_deadline() {
    let mut s = funded_state();
    assert_eq!(s.release(DEADLINE - 1).unwrap_err(), Error::ReleaseNotYetOpen);
}
#[test]
fn release_accepts_exactly_at_deadline() {
    let mut s = funded_state();
    assert!(s.release(DEADLINE).is_ok());
}
#[test]
fn release_accepts_one_before_window_close() {
    let mut s = funded_state();
    assert!(s.release(DEADLINE + GRACE - 1).is_ok());
}
#[test]
fn release_rejects_at_exactly_deadline_plus_grace() {
    let mut s = funded_state();
    assert_eq!(s.release(DEADLINE + GRACE).unwrap_err(), Error::ReleaseWindowClosed);
}
#[test]
fn release_rejects_goal_not_met() {
    let mut s = new_state();
    s.pledge(acct(1), GOAL - 1, 0).unwrap();
    assert_eq!(s.release(DEADLINE).unwrap_err(), Error::GoalNotMet);
}
#[test]
fn release_pays_entire_total_pledged_not_just_goal() {
    let mut s = new_state();
    s.pledge(acct(1), GOAL + 500, 0).unwrap();
    let pending = s.release(DEADLINE).unwrap();
    assert_eq!(pending.amount, GOAL + 500);
}
#[test]
fn release_does_not_touch_total_pledged_or_rows() {
    let mut s = funded_state();
    let total_before = s.total_pledged;
    let row_before = s.rows.clone();
    s.release(DEADLINE).unwrap();
    assert_eq!(s.total_pledged, total_before);
    assert_eq!(s.rows, row_before);
}
#[test]
fn double_release_rejected_while_pending() {
    let mut s = funded_state();
    s.release(DEADLINE).unwrap();
    assert_eq!(s.release(DEADLINE).unwrap_err(), Error::ReleaseNotIdle);
}
#[test]
fn double_release_rejected_after_success() {
    let mut s = funded_state();
    s.release(DEADLINE).unwrap();
    s.release_success().unwrap();
    assert_eq!(s.release(DEADLINE).unwrap_err(), Error::ReleaseNotIdle);
}
#[test]
fn release_success_is_terminal_and_does_not_alter_rows() {
    let mut s = funded_state();
    let row_before = s.rows.clone();
    let total_before = s.total_pledged;
    s.release(DEADLINE).unwrap();
    s.release_success().unwrap();
    assert_eq!(s.release_state, ReleaseState::Released);
    assert_eq!(s.rows, row_before);
    assert_eq!(s.total_pledged, total_before);
}
#[test]
fn release_failure_restores_to_idle_and_is_retriable() {
    let mut s = funded_state();
    let total_before = s.total_pledged;
    s.release(DEADLINE).unwrap();
    s.release_failure().unwrap();
    assert_eq!(s.release_state, ReleaseState::Idle);
    assert_eq!(s.total_pledged, total_before);
    assert!(s.release(DEADLINE + 1).is_ok()); // retriable within window
}
#[test]
fn release_success_without_pending_rejected() {
    let mut s = funded_state();
    assert_eq!(s.release_success().unwrap_err(), Error::NoPendingPayout);
}
#[test]
fn release_failure_without_pending_rejected() {
    let mut s = funded_state();
    assert_eq!(s.release_failure().unwrap_err(), Error::NoPendingPayout);
}

// ---- REFUND ----

#[test]
fn refund_rejects_before_deadline() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    assert_eq!(s.refund(acct(1), DEADLINE - 1).unwrap_err(), Error::RefundNotYetOpen);
}
#[test]
fn refund_accepts_at_deadline_when_goal_not_met() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    assert!(s.refund(acct(1), DEADLINE).is_ok());
}
#[test]
fn refund_blocked_within_grace_when_goal_met() {
    let mut s = funded_state();
    assert_eq!(s.refund(acct(1), DEADLINE).unwrap_err(), Error::RefundBlockedGrace);
    assert_eq!(s.refund(acct(1), DEADLINE + GRACE - 1).unwrap_err(), Error::RefundBlockedGrace);
}
#[test]
fn refund_opens_after_grace_even_if_goal_met() {
    let mut s = funded_state();
    assert!(s.refund(acct(1), DEADLINE + GRACE).is_ok());
}
#[test]
fn refund_rejects_no_pledge() {
    let mut s = new_state();
    assert_eq!(s.refund(acct(1), DEADLINE).unwrap_err(), Error::RowNotFound);
}
#[test]
fn refund_rejects_while_release_pending() {
    let mut s = funded_state();
    s.release(DEADLINE).unwrap();
    assert_eq!(s.refund(acct(1), DEADLINE + GRACE).unwrap_err(), Error::ReleaseNotIdle);
}
#[test]
fn refund_rejects_after_release_settled() {
    let mut s = funded_state();
    s.release(DEADLINE).unwrap();
    s.release_success().unwrap();
    assert_eq!(s.refund(acct(1), DEADLINE + GRACE).unwrap_err(), Error::ReleaseNotIdle);
}
#[test]
fn refund_moves_pledge_into_pending_and_decrements_total() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    let pending = s.refund(acct(1), DEADLINE).unwrap();
    assert_eq!(pending.amount, 50);
    assert_eq!(s.total_pledged, 0);
    assert_eq!(s.rows[0].pledged, 0);
    assert!(s.rows[0].pending.is_some());
}
#[test]
fn double_refund_rejected_while_pending() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    s.refund(acct(1), DEADLINE).unwrap();
    assert_eq!(s.refund(acct(1), DEADLINE).unwrap_err(), Error::PendingAlreadyInFlight);
}
#[test]
fn refund_success_always_deletes_row() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    s.refund(acct(1), DEADLINE).unwrap();
    s.refund_success(acct(1)).unwrap();
    assert!(s.rows.is_empty());
}
#[test]
fn refund_failure_restores_exactly() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    s.refund(acct(1), DEADLINE).unwrap();
    s.refund_failure(acct(1)).unwrap();
    assert_eq!(s.total_pledged, 50);
    assert_eq!(s.rows[0].pledged, 50);
    assert!(s.rows[0].pending.is_none());
}
#[test]
fn refund_after_failure_is_retriable() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    s.refund(acct(1), DEADLINE).unwrap();
    s.refund_failure(acct(1)).unwrap();
    assert!(s.refund(acct(1), DEADLINE + 1).is_ok());
}

// ---- callback fast paths (differential against the owned-State methods) ----

#[test]
fn release_fast_paths_match_owned_methods() {
    let mut owned = funded_state();
    let pending = owned.release(DEADLINE).unwrap();
    let mut fast_bytes = funded_state().encode();
    // Replay the same release on the fast-path's source bytes too.
    let mut src = State::decode(&fast_bytes).unwrap();
    src.release(DEADLINE).unwrap();
    fast_bytes = src.encode();

    let success_bytes = State::release_success_fast(&fast_bytes, pending.pending_id).unwrap();
    owned.release_success().unwrap();
    assert_eq!(success_bytes, owned.encode());
}
#[test]
fn release_failure_fast_matches_owned() {
    let mut owned = funded_state();
    let pending = owned.release(DEADLINE).unwrap();
    let mut src = funded_state();
    src.release(DEADLINE).unwrap();
    let fast_bytes = src.encode();

    let failure_bytes = State::release_failure_fast(&fast_bytes, pending.pending_id).unwrap();
    owned.release_failure().unwrap();
    assert_eq!(failure_bytes, owned.encode());
}
#[test]
fn refund_fast_paths_match_owned_methods() {
    let mut owned = new_state();
    owned.pledge(acct(1), 50, 0).unwrap();
    let pending = owned.refund(acct(1), DEADLINE).unwrap();

    let mut src = new_state();
    src.pledge(acct(1), 50, 0).unwrap();
    src.refund(acct(1), DEADLINE).unwrap();
    let fast_bytes = src.encode();

    let success_bytes = State::refund_success_fast(&fast_bytes, pending.pending_id).unwrap();
    owned.refund_success(acct(1)).unwrap();
    assert_eq!(success_bytes, owned.encode());
}
#[test]
fn refund_failure_fast_matches_owned() {
    let mut owned = new_state();
    owned.pledge(acct(1), 50, 0).unwrap();
    let pending = owned.refund(acct(1), DEADLINE).unwrap();

    let mut src = new_state();
    src.pledge(acct(1), 50, 0).unwrap();
    src.refund(acct(1), DEADLINE).unwrap();
    let fast_bytes = src.encode();

    let failure_bytes = State::refund_failure_fast(&fast_bytes, pending.pending_id).unwrap();
    owned.refund_failure(acct(1)).unwrap();
    assert_eq!(failure_bytes, owned.encode());
}
#[test]
fn callback_replay_with_stale_release_pending_id_rejected() {
    let mut s = funded_state();
    let first = s.release(DEADLINE).unwrap();
    s.release_failure().unwrap();
    let second = s.release(DEADLINE + 1).unwrap();
    assert_ne!(first.pending_id, second.pending_id);
    let bytes = s.encode();
    // The STALE id from the first (already-failed) attempt must not
    // settle the second, currently-pending one.
    assert_eq!(
        State::release_success_fast(&bytes, first.pending_id).unwrap_err(),
        Error::NoPendingPayout
    );
    // The current id does settle it.
    assert!(State::release_success_fast(&bytes, second.pending_id).is_ok());
}
#[test]
fn callback_forged_pending_id_rejected_for_both_kinds() {
    let mut s = new_state();
    s.pledge(acct(1), 50, 0).unwrap();
    s.refund(acct(1), DEADLINE).unwrap();
    let bytes = s.encode();
    assert_eq!(State::header_release_pending_id(&bytes).unwrap(), None);
    assert_eq!(State::refund_success_fast(&bytes, 999_999).unwrap_err(), Error::RowNotFound);
    assert_eq!(State::release_success_fast(&bytes, 999_999).unwrap_err(), Error::NoPendingPayout);
}

fn five_row_state() -> State {
    let mut s = new_state();
    for i in 0..5u8 {
        s.pledge(acct(i), 10, 0).unwrap();
    }
    s
}

/// Differential test (fast-path bytes vs owned-`State` methods) for a
/// REFUND callback with 5 rows, with the settling row first (index 0),
/// middle (index 2), and last (index 4) -- both outcomes (success and
/// failure) at each position. Beyond raw byte equality with the owned
/// result, every OTHER row is checked individually, so a bug that
/// happened to leave the right TOTAL byte count but moved/corrupted a
/// different row would still be caught.
#[test]
fn refund_fast_path_differential_with_five_rows_pending_first_middle_last() {
    for &pos in &[0u8, 2, 4] {
        for success in [true, false] {
            let mut owned = five_row_state();
            let pending = owned.refund(acct(pos), DEADLINE).unwrap();

            let mut src = five_row_state();
            src.refund(acct(pos), DEADLINE).unwrap();
            let fast_bytes = src.encode();

            let result_bytes = if success {
                let bytes = State::refund_success_fast(&fast_bytes, pending.pending_id).unwrap();
                owned.refund_success(acct(pos)).unwrap();
                bytes
            } else {
                let bytes = State::refund_failure_fast(&fast_bytes, pending.pending_id).unwrap();
                owned.refund_failure(acct(pos)).unwrap();
                bytes
            };
            let owned_after = owned.encode();
            assert_eq!(
                result_bytes, owned_after,
                "pos={pos} success={success}: fast path diverged from owned-State result"
            );

            let decoded_fast = State::decode(&result_bytes).unwrap();
            let decoded_owned = State::decode(&owned_after).unwrap();
            assert_eq!(decoded_fast.total_pledged, decoded_owned.total_pledged);
            assert_eq!(decoded_fast.rows.len(), decoded_owned.rows.len());
            for other in (0u8..5).filter(|&a| a != pos) {
                let fast_row = decoded_fast.rows.iter().find(|r| r.account == acct(other));
                let owned_row = decoded_owned.rows.iter().find(|r| r.account == acct(other));
                assert_eq!(
                    fast_row, owned_row,
                    "row {other} diverged for pos={pos} success={success}"
                );
            }
        }
    }
}

/// `refund_success_fast_at` is implemented as a two-slice concatenation
/// into a pre-sized `Vec` (one copy of each surviving segment,
/// independent of where the removed row sits), not a `Vec::drain`
/// in-place shift of every row after the removed one. This test
/// exercises the success path specifically -- removing the first, a
/// middle and the last row of a 6-row state -- and checks three things
/// `refund_fast_path_differential_with_five_rows_pending_first_middle_
/// last` above doesn't: (1) byte-exact agreement with the owned-`State`
/// path, same as that test; (2) the output is exactly `ROW_BYTES`
/// shorter than the input, regardless of which row was removed; (3) the
/// bytes immediately before and immediately after the removed row's own
/// span are correctly adjacent in the output (the concatenation itself
/// didn't drop or duplicate a boundary byte at the splice point).
#[test]
fn refund_success_fast_at_removes_first_middle_last_by_concatenation() {
    use avm_crowdfund_core::ROW_BYTES;

    fn six_row_state() -> State {
        let mut s = new_state();
        for i in 0..6u8 {
            s.pledge(acct(i), 10, 0).unwrap();
        }
        s
    }

    for &pos in &[0u8, 3, 5] {
        let mut owned = six_row_state();
        let pending = owned.refund(acct(pos), DEADLINE).unwrap();
        owned.refund_success(acct(pos)).unwrap();
        let owned_after = owned.encode();

        let mut src = six_row_state();
        src.refund(acct(pos), DEADLINE).unwrap();
        let before_bytes = src.encode();
        let base = State::find_row_pending_base(&before_bytes, pending.pending_id).unwrap();

        let after_bytes = State::refund_success_fast_at(&before_bytes, base);
        assert_eq!(
            after_bytes, owned_after,
            "pos={pos}: concatenation result diverged from owned-State result"
        );
        assert_eq!(
            after_bytes.len(),
            before_bytes.len() - ROW_BYTES,
            "pos={pos}: output length must shrink by exactly one row"
        );
        // The splice point: the byte immediately before `base` in the
        // input must still immediately precede the byte that was at
        // `base + ROW_BYTES` in the input -- i.e. the two surviving
        // slices are adjacent with nothing dropped or duplicated
        // between them.
        if base > 0 {
            assert_eq!(after_bytes[base - 1], before_bytes[base - 1]);
        }
        if base < after_bytes.len() {
            assert_eq!(after_bytes[base], before_bytes[base + ROW_BYTES]);
        }
    }
}

/// Two different rows each get their own pending refund; the SECOND one
/// requested (fresher `pending_id`) is settled FIRST as a success, and
/// the FIRST one requested (stale `pending_id`) is settled SECOND as a
/// failure -- callback arrival order is independent of request order,
/// and the fast path's row lookup must key strictly off `pending_id`,
/// not request sequence.
#[test]
fn refund_callbacks_for_two_pending_rows_processed_in_reverse_order() {
    let mut owned = five_row_state();
    let first_req = owned.refund(acct(0), DEADLINE).unwrap();
    let second_req = owned.refund(acct(4), DEADLINE).unwrap();
    assert!(second_req.pending_id > first_req.pending_id);

    let mut src = five_row_state();
    src.refund(acct(0), DEADLINE).unwrap();
    src.refund(acct(4), DEADLINE).unwrap();
    let mut fast_bytes = src.encode();

    // Reverse order: settle the FRESHER id (row 4) first, as a success.
    fast_bytes = State::refund_success_fast(&fast_bytes, second_req.pending_id).unwrap();
    owned.refund_success(acct(4)).unwrap();
    assert_eq!(fast_bytes, owned.encode());

    // Then settle the STALE id (row 0), as a failure.
    fast_bytes = State::refund_failure_fast(&fast_bytes, first_req.pending_id).unwrap();
    owned.refund_failure(acct(0)).unwrap();
    assert_eq!(fast_bytes, owned.encode());

    let s = State::decode(&fast_bytes).unwrap();
    assert_eq!(s.rows.len(), 4);
    assert_eq!(s.total_pledged, 40);
    let row0 = s.rows.iter().find(|r| r.account == acct(0)).unwrap();
    assert_eq!(row0.pledged, 10);
    assert!(row0.pending.is_none());
    for untouched in [1u8, 2, 3] {
        let row = s.rows.iter().find(|r| r.account == acct(untouched)).unwrap();
        assert_eq!(row.pledged, 10);
        assert!(row.pending.is_none());
    }
}

/// `NoPledge` cannot be reached via `pledge`/`refund_success`/
/// `refund_failure` themselves (see the comment on the check in
/// `refund`): none of them ever leaves a row with `pledged == 0` and
/// `pending == None`. `decode` does not exclude that row shape either,
/// though, so this constructs it directly via `State`'s and `Row`'s own
/// public fields -- a `State` built this way, not through this crate's
/// normal transitions -- to show the guard actually fires on it.
#[test]
fn refund_rejects_a_row_with_zero_pledged_and_no_pending() {
    let mut s = new_state();
    s.rows.push(Row { account: acct(1), pledged: 0, seq: 0, pending: None });
    assert_eq!(s.refund(acct(1), DEADLINE).unwrap_err(), Error::NoPledge);
}

/// Two accounts whose `account_id` half (the last 32 bytes) is IDENTICAL
/// but whose `dapp_id` half (the first 32 bytes) differs are distinct
/// rows, not the same pledger -- the row key is the full 64-byte
/// address, not the `account_id` alone. Cites `docs/runtime-limits.md:172`
/// (via `ROW_BYTES`'s own doc comment): `dapp_id` is absent from the
/// network's own account-id preimage, so two different DApps can
/// genuinely produce the same `account_id`, and a 32-byte key would
/// silently alias them.
#[test]
fn same_account_id_different_dapp_id_are_distinct_rows() {
    let mut s = new_state();
    let same_account_id_dapp_a = acct_dapp(0xAA, 0x01);
    let same_account_id_dapp_b = acct_dapp(0xBB, 0x01);
    assert_ne!(same_account_id_dapp_a, same_account_id_dapp_b);
    assert_eq!(&same_account_id_dapp_a[32..], &same_account_id_dapp_b[32..]); // same account_id
    assert_ne!(&same_account_id_dapp_a[..32], &same_account_id_dapp_b[..32]); // different dapp_id

    s.pledge(same_account_id_dapp_a, 10, 0).unwrap();
    s.pledge(same_account_id_dapp_b, 20, 0).unwrap();
    assert_eq!(s.rows.len(), 2, "same account_id under two dapp_ids must be two rows, not one");
    assert_eq!(s.total_pledged, 30);
    let row_a = s.rows.iter().find(|r| r.account == same_account_id_dapp_a).unwrap();
    let row_b = s.rows.iter().find(|r| r.account == same_account_id_dapp_b).unwrap();
    assert_eq!(row_a.pledged, 10);
    assert_eq!(row_b.pledged, 20);

    // Topping up dapp_a's row must not touch dapp_b's.
    s.pledge(same_account_id_dapp_a, 5, 1).unwrap();
    let row_a = s.rows.iter().find(|r| r.account == same_account_id_dapp_a).unwrap();
    let row_b = s.rows.iter().find(|r| r.account == same_account_id_dapp_b).unwrap();
    assert_eq!(row_a.pledged, 15);
    assert_eq!(row_b.pledged, 20);
}

// ---- conservation property (randomized) ----

/// Invariant 2: sum of every row's own `pledged` equals the header's
/// `total_pledged` field, independent of release state.
///
/// Invariant 1 (literal formula from docs/SPEC.md): once released,
/// `total_pledged` is deliberately left stale (invariant 3: terminal, not
/// zeroed), so the correction term subtracts it back out -- the true
/// held balance is then `0`, not whatever `total_pledged` still reads.
fn assert_invariants_1_and_2(
    s: &State,
    cumulative_in: u128,
    cumulative_settled_out: u128,
    label: &str,
) {
    let sum_row_pledged: u128 = s.rows.iter().map(|r| r.pledged).sum();
    assert_eq!(sum_row_pledged, s.total_pledged, "invariant 2 violated at {label}");

    let pending_refunds: u128 = s.rows.iter().filter_map(|r| r.pending).map(|p| p.amount).sum();
    let released_correction = match s.release_state {
        ReleaseState::Released => s.total_pledged,
        ReleaseState::Pending(_) | ReleaseState::Idle => 0,
    };
    assert_eq!(
        cumulative_in - cumulative_settled_out,
        s.total_pledged + pending_refunds - released_correction,
        "invariant 1 (conservation) violated at {label}"
    );
}

#[test]
fn conservation_holds_across_randomized_sequences() {
    // Deterministic xorshift, no external crate -- `rand` is not a
    // dependency of this crate.
    let mut seed: u64 = 0x1234_5678_9abc_def1;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // Counted, not just asserted once at the end, so a change to the
    // random choices below that stopped ever leaving something unsettled
    // would make one of the two `assert!`s after the loop fail loudly,
    // instead of silently losing coverage of that branch.
    let mut trials_ending_pending_release = 0u32;
    let mut trials_ending_with_pending_refunds = 0u32;
    for trial in 0..200u32 {
        let min_pledge = 1 + (next() % 5) as u128;
        let goal = min_pledge * (MAX_PLEDGERS as u128) / 2 + 1;
        let mut s =
            State::new(CCY, goal, DEADLINE, GRACE, addr(0xAA), FUEL, min_pledge, 0).unwrap();
        let mut cumulative_in: u128 = 0;
        let mut cumulative_settled_out: u128 = 0;
        let accounts: Vec<[u8; 64]> = (0..8u8).map(acct).collect();
        for _ in 0..30 {
            let acc = accounts[(next() % 8) as usize];
            let amount = min_pledge + (next() % 50) as u128;
            if s.pledge(acc, amount, 0).is_ok() {
                cumulative_in += amount;
            }
            assert_invariants_1_and_2(
                &s,
                cumulative_in,
                cumulative_settled_out,
                &format!("trial {trial}, after a PLEDGE attempt"),
            );
        }
        let goal_met = s.total_pledged >= goal;
        if goal_met {
            if let Ok(p) = s.release(DEADLINE) {
                assert_invariants_1_and_2(
                    &s,
                    cumulative_in,
                    cumulative_settled_out,
                    &format!("trial {trial}, after the RELEASE request"),
                );
                // 0 = success, 1 = failure, 2 = leave it `Pending` --
                // nobody settles it this trial. That third branch is what
                // lets a trial end with `ReleaseState::Pending`.
                match next() % 3 {
                    0 => {
                        s.release_success().unwrap();
                        cumulative_settled_out += p.amount;
                    }
                    1 => s.release_failure().unwrap(),
                    _ => {}
                }
                assert_invariants_1_and_2(
                    &s,
                    cumulative_in,
                    cumulative_settled_out,
                    &format!("trial {trial}, after the RELEASE settlement choice"),
                );
            }
        }
        for acc in &accounts {
            if let Ok(p) = s.refund(*acc, DEADLINE + GRACE) {
                assert_invariants_1_and_2(
                    &s,
                    cumulative_in,
                    cumulative_settled_out,
                    &format!("trial {trial}, after a REFUND request"),
                );
                // Same three-way choice as RELEASE above: leaving a row's
                // own refund unsettled is what lets a trial end with
                // `pending_refunds > 0`.
                match next() % 3 {
                    0 => {
                        s.refund_success(*acc).unwrap();
                        cumulative_settled_out += p.amount;
                    }
                    1 => {
                        s.refund_failure(*acc).unwrap();
                    }
                    _ => {}
                }
                assert_invariants_1_and_2(
                    &s,
                    cumulative_in,
                    cumulative_settled_out,
                    &format!("trial {trial}, after a REFUND settlement choice"),
                );
            }
        }
        if matches!(s.release_state, ReleaseState::Pending(_)) {
            trials_ending_pending_release += 1;
        }
        if s.rows.iter().any(|r| r.pending.is_some()) {
            trials_ending_with_pending_refunds += 1;
        }
    }
    assert!(trials_ending_pending_release > 0, "no trial ended with ReleaseState::Pending");
    assert!(trials_ending_with_pending_refunds > 0, "no trial ended with a pending refund");
}

// ---- Err-atomicity property ----

#[test]
fn every_rejected_pledge_leaves_state_byte_identical() {
    let mut seed: u64 = 0xdead_beef_cafe_1234;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..100 {
        let mut s = State::new(CCY, 1_000, DEADLINE, GRACE, addr(0xAA), FUEL, 10, 0).unwrap();
        s.pledge(acct(1), 50, 0).unwrap();
        let before = s.encode();
        let mut s2 = State::decode(&before).unwrap();
        // A mix of guaranteed-rejected calls across all three methods.
        let choice = next() % 6;
        let result = match choice {
            0 => s2.pledge(acct(1), 0, 0).map(|_| ()),
            1 => s2.pledge(acct(1), MAX_AMOUNT + 1, 0).map(|_| ()),
            2 => s2.pledge(acct(2), 5, 0).map(|_| ()), // below min_pledge
            3 => s2.release(0).map(|_| ()),            // before deadline
            4 => s2.refund(acct(1), 0).map(|_| ()),    // before deadline
            _ => s2.refund(acct(9), DEADLINE).map(|_| ()), // no such row
        };
        assert!(result.is_err());
        assert_eq!(s2.encode(), before, "choice {choice} mutated state despite Err");
    }
}
