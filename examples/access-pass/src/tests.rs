use super::*;

const OWNER: [u8; 32] = [9; 32];
fn state() -> [u8; SIZE] {
    let mut s = [0; SIZE];
    s[..32].copy_from_slice(&OWNER);
    s
}
fn address(dapp: u8, account: u8) -> AccountAddress {
    AccountAddress { dapp_id: [dapp; 32], account_id: [account; 32] }
}
fn grant(s: &mut [u8], who: AccountAddress, mask: u8, time: u32, ttl: u32) -> Result<(), u32> {
    let mut data = full_address(who).to_vec();
    data.push(mask);
    data.extend(ttl.to_le_bytes());
    dispatch(s, Caller::External(OWNER), m::PASS_GRANT, &data, time)
}
fn revoke(s: &mut [u8], who: AccountAddress, generation: u64) -> Result<(), u32> {
    let mut data = full_address(who).to_vec();
    data.extend(generation.to_le_bytes());
    dispatch(s, Caller::External(OWNER), m::PASS_REVOKE, &data, 0)
}
fn attempt(caller: Caller, s: &mut [u8], generation: u64, scope: u8, time: u32) -> Result<(), u32> {
    let mut data = [1; 41];
    data[0] = scope;
    data[1..9].copy_from_slice(&generation.to_le_bytes());
    dispatch(s, caller, m::PASS_PERFORM, &data, time)
}
#[test]
fn matching_scope_applies_exactly_one_durable_effect() {
    let mut s = state();
    let who = address(1, 2);
    assert_eq!(grant(&mut s, who, 3, 10, 5), Ok(()));
    assert_eq!(attempt(Caller::Internal(who), &mut s, 1, 2, 14), Ok(()));
    assert_eq!(u64le(&s[40..48]), 1);
    assert_eq!(&s[48..80], &[1; 32]);
    assert_eq!(s[80], 2);
}
#[test]
fn expiry_is_exclusive_with_no_effect_on_rejection() {
    let mut s = state();
    let who = address(1, 2);
    grant(&mut s, who, 1, 10, 5).unwrap();
    let before = s;
    assert_eq!(attempt(Caller::Internal(who), &mut s, 1, 1, 15), Err(e::EXPIRED));
    assert_eq!(s, before);
}
#[test]
fn scope_is_constrained() {
    let mut s = state();
    let who = address(1, 2);
    grant(&mut s, who, 1, 10, 5).unwrap();
    let before = s;
    assert_eq!(attempt(Caller::Internal(who), &mut s, 1, 2, 11), Err(e::WRONG_SCOPE));
    assert_eq!(s, before);
}
#[test]
fn account_id_in_another_dapp_gets_no_pass() {
    let mut s = state();
    grant(&mut s, address(1, 2), 1, 10, 5).unwrap();
    assert_eq!(attempt(Caller::Internal(address(3, 2)), &mut s, 1, 1, 11), Err(e::NO_PASS));
}
#[test]
fn revocation_and_regrant_never_resurrect_stale_requests() {
    let mut s = state();
    let who = address(1, 2);
    grant(&mut s, who, 1, 10, 5).unwrap();
    revoke(&mut s, who, 1).unwrap();
    assert_eq!(attempt(Caller::Internal(who), &mut s, 1, 1, 11), Err(e::NO_PASS));
    grant(&mut s, who, 1, 10, 5).unwrap();
    assert_eq!(revoke(&mut s, who, 1), Err(e::STALE_GENERATION));
    assert_eq!(attempt(Caller::Internal(who), &mut s, 1, 1, 11), Err(e::STALE_GENERATION));
    assert_eq!(attempt(Caller::Internal(who), &mut s, 2, 1, 11), Ok(()));
}
#[test]
fn renew_replaces_and_reuses_slot() {
    let mut s = state();
    let who = address(1, 2);
    for _ in 0..20 {
        grant(&mut s, who, 1, 10, 5).unwrap();
    }
    assert_eq!(slots(&s).filter(|(_, s)| s[76] != 0).count(), 1);
    assert_eq!(attempt(Caller::Internal(who), &mut s, 20, 1, 11), Ok(()));
}
#[test]
fn capacity_and_expired_slot_reuse_are_bounded() {
    let mut s = state();
    for i in 1..=8 {
        grant(&mut s, address(i, 2), 1, 10, 5).unwrap();
    }
    let before = s;
    assert_eq!(grant(&mut s, address(9, 2), 1, 14, 5), Err(e::CAPACITY));
    assert_eq!(s, before);
    grant(&mut s, address(9, 2), 1, 15, 5).unwrap();
    assert_eq!(attempt(Caller::Internal(address(1, 2)), &mut s, 1, 1, 15), Err(e::NO_PASS));
    assert_eq!(attempt(Caller::Internal(address(9, 2)), &mut s, 9, 1, 15), Ok(()));
}
#[test]
fn admin_requires_external_owner_and_owner_cannot_perform_externally() {
    let mut s = state();
    let who = address(1, 2);
    assert_eq!(
        dispatch(&mut s, Caller::External([8; 32]), m::PASS_GRANT, &[], 10),
        Err(e::ADMIN_REQUIRED)
    );
    assert_eq!(
        dispatch(&mut s, Caller::Internal(who), m::PASS_REVOKE, &[], 10),
        Err(e::ADMIN_REQUIRED)
    );
    assert_eq!(attempt(Caller::External(OWNER), &mut s, 1, 1, 10), Err(e::INTERNAL_REQUIRED));
}
#[test]
fn malformed_fields_do_not_mutate() {
    let mut s = state();
    let who = address(1, 2);
    let before = s;
    for (a, m, ttl) in
        [(who, 0, 5), (who, 4, 5), (who, 1, 0), (who, 1, MAX_TTL + 1), (address(0, 2), 1, 5)]
    {
        assert_eq!(grant(&mut s, a, m, 10, ttl), Err(e::INVALID_INPUT));
    }
    assert_eq!(
        dispatch(&mut s, Caller::Internal(who), m::PASS_PERFORM, &[0; 41], 10),
        Err(e::INVALID_INPUT)
    );
    assert_eq!(s, before);
}
#[test]
fn overflow_fails_closed() {
    let mut s = state();
    let who = address(1, 2);
    assert_eq!(grant(&mut s, who, 1, u32::MAX, 1), Err(e::OVERFLOW));
    s[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(grant(&mut s, who, 1, 10, 5), Err(e::OVERFLOW));
    s[32..40].fill(0);
    grant(&mut s, who, 1, 10, 5).unwrap();
    s[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
    let before = s;
    assert_eq!(attempt(Caller::Internal(who), &mut s, 1, 1, 11), Err(e::OVERFLOW));
    assert_eq!(s, before);
}
#[test]
fn unknown_method_and_invalid_state_fail_closed() {
    let mut s = state();
    assert_eq!(dispatch(&mut s, Caller::External(OWNER), 0, &[], 10), Err(e::UNKNOWN_METHOD));
    assert_eq!(
        dispatch(&mut s[..SIZE - 1], Caller::External(OWNER), m::PASS_GRANT, &[], 10),
        Err(e::INVALID_STATE)
    );
}
