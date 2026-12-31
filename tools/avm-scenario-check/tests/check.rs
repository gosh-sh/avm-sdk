use avm_scenario_check::{Verdict, check};
use serde_json::{Value, json};

fn fixtures() -> (Value, Value) {
    (
        serde_json::from_str(include_str!("../examples/wallet-scenario.json")).unwrap(),
        serde_json::from_str(include_str!("../examples/wallet-evidence.json")).unwrap(),
    )
}
fn result(s: Value, e: Value) -> Verdict {
    check(
        &serde_json::from_value(s).unwrap(),
        &serde_json::from_value(e).unwrap(),
    )
    .verdict
}
#[test]
fn wallet_expected_passing_path() {
    let (s, e) = fixtures();
    assert_eq!(result(s, e), Verdict::Pass);
}
#[test]
fn consumed_without_callback_is_not_pass() {
    let (s, mut e) = fixtures();
    e["events"] = json!([]);
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn compares_full_callback_identity_and_window() {
    for (field, value) in [
        ("src_dapp_id", json!("9".repeat(64))),
        ("src_account", json!("9".repeat(64))),
        ("topics", json!(["9".repeat(64)])),
        ("time", json!(0)),
    ] {
        let (s, mut e) = fixtures();
        e["events"][0][field] = value;
        assert_eq!(result(s, e), Verdict::Inconclusive, "{field}");
    }
}
#[test]
fn unexpected_execution_status_fails() {
    let (s, mut e) = fixtures();
    e["events"][0]["fields"][0]["value"] = json!("3004");
    assert_eq!(result(s, e), Verdict::Fail);
}
#[test]
fn controlled_negative_status_may_pass() {
    let (mut s, mut e) = fixtures();
    s["expected_status"] = json!(3004);
    e["events"][0]["fields"][0]["value"] = json!("3004");
    assert_eq!(result(s, e), Verdict::Pass);
}
#[test]
fn refusal_and_wrong_external_are_different() {
    let (s, mut e) = fixtures();
    e["submission"]["outcome"]["status"] = json!("refused");
    assert_eq!(result(s.clone(), e.clone()), Verdict::Fail);
    e["submission"]["outcome"]["message_hash"] = json!("0".repeat(64));
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn wrong_code_or_balance_fails() {
    let (s, mut e) = fixtures();
    e["accounts"][0]["after"]["code_hash"] = json!("9".repeat(64));
    assert_eq!(result(s, e), Verdict::Fail);
    let (s, mut e) = fixtures();
    e["accounts"][0]["after"]["balances"]["2"] = json!("1");
    assert_eq!(result(s, e), Verdict::Fail);
}
#[test]
fn duplicate_callback_does_not_pass() {
    let (s, mut e) = fixtures();
    let clone = e["events"][0].clone();
    e["events"].as_array_mut().unwrap().push(clone);
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn duplicate_or_noncanonical_status_does_not_pass() {
    let (s, mut e) = fixtures();
    e["events"][0]["fields"][0]["value"] = json!("00");
    assert_eq!(result(s, e), Verdict::Inconclusive);
    let (s, mut e) = fixtures();
    let dup = e["events"][0]["fields"][0].clone();
    e["events"][0]["fields"].as_array_mut().unwrap().push(dup);
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn swapped_account_and_reversed_snapshot_do_not_pass() {
    let (s, mut e) = fixtures();
    e["accounts"][0]["after"]["account_id"] = json!("1".repeat(64));
    assert_eq!(result(s, e), Verdict::Inconclusive);
    let (s, mut e) = fixtures();
    e["accounts"][0]["before"]["last_trans_lt"] = json!(411);
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn same_logical_time_and_changed_balance_is_inconclusive() {
    let (s, mut e) = fixtures();
    e["accounts"][0]["before"]["last_trans_lt"] =
        e["accounts"][0]["after"]["last_trans_lt"].clone();
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn full_width_balances_and_absent_currency_are_exact() {
    let (mut s, mut e) = fixtures();
    let max = json!(u128::MAX.to_string());
    e["accounts"][0]["before"]["balances"]["2"] = max.clone();
    s["accounts"][0]["balances"][0]["min_before"] = max.clone();
    s["accounts"][0]["balances"][0]["max_before"] = max;
    e["accounts"][0]["after"]["balances"] = json!({});
    s["accounts"][0]["balances"][0]["min_after"] = json!("0");
    s["accounts"][0]["balances"][0]["max_after"] = json!("0");
    assert_eq!(result(s, e), Verdict::Pass);
}
#[test]
fn wrong_source_commit_does_not_pass() {
    let (s, mut e) = fixtures();
    e["source_commit"] = json!("1".repeat(40));
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn absent_account_does_not_pass() {
    let (s, mut e) = fixtures();
    e["accounts"][0]["after"] = json!({"state": "absent"});
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
#[test]
fn malformed_balance_is_not_treated_as_zero() {
    let (s, mut e) = fixtures();
    e["accounts"][0]["after"]["balances"]["2"] = json!("00");
    assert_eq!(result(s, e), Verdict::Inconclusive);
}
