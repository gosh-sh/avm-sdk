use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub mod decimal {
    use serde::{Deserialize, Deserializer, de::Error};
    pub fn amount<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
        let s = String::deserialize(d)?;
        parse(&s).ok_or_else(|| D::Error::custom("expected canonical u128 decimal string"))
    }
    pub fn parse(s: &str) -> Option<u128> {
        let n = s.parse::<u128>().ok()?;
        (n.to_string() == s).then_some(n)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub schema: u8,
    pub source_commit: String,
    pub sdk_commit: String,
    pub message_address: String,
    pub external_hash: String,
    pub callback_address: String,
    pub cause_hash: String,
    pub earliest_time: u32,
    pub latest_time: u32,
    pub expected_status: u32,
    pub accounts: Vec<AccountRule>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRule {
    address: String,
    code_hash: String,
    #[serde(default)]
    balances: Vec<BalanceRule>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BalanceRule {
    ecc: u32,
    #[serde(deserialize_with = "decimal::amount")]
    min_before: u128,
    #[serde(deserialize_with = "decimal::amount")]
    max_before: u128,
    #[serde(deserialize_with = "decimal::amount")]
    min_after: u128,
    #[serde(deserialize_with = "decimal::amount")]
    max_after: u128,
}
#[derive(Deserialize)]
pub struct Evidence {
    pub schema: u8,
    pub network: String,
    pub source_commit: String,
    pub sdk_commit: String,
    pub submission: Option<Submission>,
    #[serde(default)]
    pub accounts: Vec<Snapshot>,
    #[serde(default)]
    pub events: Vec<Event>,
}
#[derive(Deserialize)]
pub struct Submission {
    address: String,
    outcome: Outcome,
}
#[derive(Deserialize)]
struct Outcome {
    message_hash: Option<String>,
    status: String,
}
#[derive(Deserialize)]
pub struct Snapshot {
    address: String,
    before: Option<State>,
    after: Option<State>,
}
#[derive(Deserialize)]
struct State {
    account_id: Option<String>,
    state: String,
    code_hash: Option<String>,
    last_trans_lt: Option<u64>,
    balances: Option<BTreeMap<u32, String>>,
}
#[derive(Deserialize)]
pub struct Event {
    src_dapp_id: String,
    src_account: String,
    event_name: String,
    event_class: String,
    kind: String,
    chain_order: String,
    time: u32,
    topics: Vec<String>,
    fields: Vec<Field>,
}
#[derive(Deserialize)]
struct Field {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    value: String,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}
#[derive(Serialize)]
pub struct Check {
    pub verdict: Verdict,
    pub check: &'static str,
    pub detail: String,
}
#[derive(Serialize)]
pub struct Report {
    pub schema: u8,
    pub network: &'static str,
    pub source_commit: Option<String>,
    pub sdk_commit: Option<String>,
    pub external_hash: Option<String>,
    pub cause_hash: Option<String>,
    pub callback_chain_order: Option<String>,
    pub verdict: Verdict,
    pub checks: Vec<Check>,
    pub scope: &'static str,
}
impl Default for Report {
    fn default() -> Self {
        Self {
            schema: 1,
            network: "shellnet",
            source_commit: None,
            sdk_commit: None,
            external_hash: None,
            cause_hash: None,
            callback_chain_order: None,
            verdict: Verdict::Inconclusive,
            checks: Vec::new(),
            scope: "Checks supplied evidence against independent expectations; does not verify block inclusion, build provenance, or that the external message generated the specified internal cause.",
        }
    }
}
impl Report {
    pub fn add(&mut self, verdict: Verdict, check: &'static str, detail: impl Into<String>) {
        self.checks.push(Check {
            verdict,
            check,
            detail: detail.into(),
        });
    }

    pub fn finish(mut self) -> Self {
        self.verdict = if self.checks.iter().any(|c| c.verdict == Verdict::Fail) {
            Verdict::Fail
        } else if self.checks.is_empty()
            || self
                .checks
                .iter()
                .any(|c| c.verdict == Verdict::Inconclusive)
        {
            Verdict::Inconclusive
        } else {
            Verdict::Pass
        };
        self
    }
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn address(s: &str) -> Option<(&str, &str)> {
    s.split_once(':').filter(|(d, a)| hex(d, 64) && hex(a, 64))
}
fn fields_status(event: &Event) -> Option<u32> {
    let mut fields = event.fields.iter().filter(|x| x.name == "status_code");
    let field = fields.next()?;
    if fields.next().is_some() || field.kind != "u64" {
        return None;
    }
    decimal::parse(&field.value).and_then(|n| n.try_into().ok())
}
fn snapshot_account(state: &State, account_id: &str) -> bool {
    state.account_id.as_deref() == Some(account_id)
        && state.last_trans_lt.is_some()
        && state
            .balances
            .as_ref()
            .is_some_and(|b| b.values().all(|v| decimal::parse(v).is_some()))
        && match state.state.as_str() {
            "active" | "frozen" => state.code_hash.as_deref().is_some_and(|x| hex(x, 64)),
            "no_code" => state.code_hash.is_none(),
            _ => false,
        }
}
fn balance(state: &State, ecc: u32) -> u128 {
    state
        .balances
        .as_ref()
        .and_then(|map| map.get(&ecc))
        .and_then(|s| decimal::parse(s))
        .unwrap_or(0)
}

pub fn check(scenario: &Scenario, evidence: &Evidence) -> Report {
    use Verdict::*;
    let mut r = Report::default();
    let mut known = HashSet::new();
    if scenario.schema != 1
        || !hex(&scenario.source_commit, 40)
        || !hex(&scenario.sdk_commit, 40)
        || !hex(&scenario.external_hash, 64)
        || !hex(&scenario.cause_hash, 64)
        || scenario.external_hash == scenario.cause_hash
        || address(&scenario.message_address).is_none()
        || address(&scenario.callback_address).is_none()
        || scenario.earliest_time > scenario.latest_time
        || scenario.accounts.is_empty()
        || !scenario.accounts.iter().any(|a| !a.balances.is_empty())
        || scenario.accounts.iter().any(|a| {
            let mut ids = HashSet::new();
            address(&a.address).is_none()
                || !hex(&a.code_hash, 64)
                || !known.insert(&a.address)
                || a.balances.iter().any(|b| {
                    !ids.insert(b.ecc) || b.min_before > b.max_before || b.min_after > b.max_after
                })
        })
    {
        r.add(
            Inconclusive,
            "scenario",
            "invalid version, expectation fields or ambiguous account rules",
        );
        return r.finish();
    }
    r.source_commit = Some(scenario.source_commit.clone());
    r.sdk_commit = Some(scenario.sdk_commit.clone());
    r.external_hash = Some(scenario.external_hash.clone());
    r.cause_hash = Some(scenario.cause_hash.clone());
    if evidence.schema != 1
        || evidence.network != "shellnet"
        || evidence.source_commit != scenario.source_commit
        || evidence.sdk_commit != scenario.sdk_commit
    {
        r.add(
            Inconclusive,
            "evidence_context",
            "evidence schema, network or commit labels do not match",
        );
        return r.finish();
    }
    r.add(
        Pass,
        "evidence_context",
        "evidence labels match the scenario",
    );
    match &evidence.submission {
        Some(s)
            if s.outcome.message_hash.as_deref() == Some(&scenario.external_hash)
                && s.address == scenario.message_address =>
        {
            match s.outcome.status.as_str() {
                "consumed" => r.add(
                    Pass,
                    "submission",
                    "matching external message consumed; execution success is separate",
                ),
                "refused" => r.add(Fail, "submission", "matching external message refused"),
                _ => r.add(
                    Inconclusive,
                    "submission",
                    "matching external message is not confirmed consumed",
                ),
            }
        }
        _ => r.add(
            Inconclusive,
            "submission",
            "no receipt for the expected external hash and destination",
        ),
    }
    let (dapp, account) = address(&scenario.callback_address).unwrap();
    let mut candidates = evidence.events.iter().filter(|e| {
        e.src_dapp_id == dapp
            && e.src_account == account
            && e.event_name == "wallet.callback"
            && (scenario.earliest_time..=scenario.latest_time).contains(&e.time)
            && e.topics.iter().any(|t| t == &scenario.cause_hash)
    });
    let event = candidates.next();
    if candidates.next().is_some() {
        r.add(
            Inconclusive,
            "callback",
            "multiple matching events; evidence is ambiguous",
        );
    } else {
        match event {
            Some(e)
                if e.kind == "EXTERNAL"
                    && e.event_class == "11220642207492267559"
                    && !e.chain_order.is_empty()
                    && e.chain_order.len() <= 256
                    && hex(&e.chain_order, e.chain_order.len())
                    && e.topics.len() == 1 =>
            {
                match fields_status(e) {
                    Some(status) => {
                        r.callback_chain_order = Some(e.chain_order.clone());
                        let v = if status == scenario.expected_status {
                            Pass
                        } else {
                            Fail
                        };
                        r.add(
                            v,
                            "callback",
                            format!("status {status}; expected {}", scenario.expected_status),
                        );
                    }
                    None => r.add(
                        Inconclusive,
                        "callback",
                        "malformed or duplicate status field",
                    ),
                }
            }
            Some(_) => r.add(
                Inconclusive,
                "callback",
                "matching cause has malformed event metadata",
            ),
            None => r.add(
                Inconclusive,
                "callback",
                "no matching indexed callback in the time window",
            ),
        }
    }
    for rule in &scenario.accounts {
        let mut snapshots = evidence
            .accounts
            .iter()
            .filter(|x| x.address == rule.address);
        let snap = snapshots.next();
        if snapshots.next().is_some() {
            r.add(
                Inconclusive,
                "account",
                format!("{} has duplicate snapshot entries", rule.address),
            );
            continue;
        }
        let Some(after) = snap.and_then(|x| x.after.as_ref()) else {
            r.add(
                Inconclusive,
                "account",
                format!("no post-scenario snapshot for {}", rule.address),
            );
            continue;
        };
        let (_, account_id) = address(&rule.address).unwrap();
        if after.state == "absent" || !snapshot_account(after, account_id) {
            r.add(
                Inconclusive,
                "account",
                format!("absent or malformed snapshot for {}", rule.address),
            );
            continue;
        }
        let v = if after.state == "active" && after.code_hash.as_deref() == Some(&rule.code_hash) {
            Pass
        } else {
            Fail
        };
        r.add(
            v,
            "account",
            format!(
                "active code for {}: {}",
                rule.address,
                if v == Pass { "matches" } else { "mismatch" }
            ),
        );
        if rule.balances.is_empty() {
            continue;
        }
        let Some(before) = snap.and_then(|x| x.before.as_ref()).filter(|b| {
            snapshot_account(b, account_id)
                && (b.last_trans_lt < after.last_trans_lt
                    || (b.last_trans_lt == after.last_trans_lt && b.balances == after.balances))
        }) else {
            r.add(
                Inconclusive,
                "balances",
                "before snapshot is missing, malformed or newer than after",
            );
            continue;
        };
        for b in &rule.balances {
            let start = balance(before, b.ecc);
            let end = balance(after, b.ecc);
            let v = if (b.min_before..=b.max_before).contains(&start)
                && (b.min_after..=b.max_after).contains(&end)
            {
                Pass
            } else {
                Fail
            };
            r.add(
                v,
                "balances",
                format!(
                    "{} ECC{}: {start} -> {end}; expected {}..={} -> {}..={}",
                    rule.address, b.ecc, b.min_before, b.max_before, b.min_after, b.max_after
                ),
            );
        }
    }
    r.finish()
}
