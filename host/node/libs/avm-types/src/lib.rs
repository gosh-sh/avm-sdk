#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "std")]
extern crate std;

#[cfg(feature = "std")]
pub mod diagnostics;

/// Bounded, local timing observations; absent from builds without `timing`.
#[cfg(feature = "timing")]
pub mod receive_timing;

#[cfg(feature = "std")]
use std::sync::OnceLock;

#[cfg(feature = "std")]
use diagnostics::DiagnosticLevel;

pub type AccountId = [u8; 32];
pub type DappId = [u8; 32];
pub type AccountHash = [u8; 32];
pub type MessageHash = [u8; 32];
pub type CodeHash = [u8; 32];
pub type PackageId = [u8; 32];
pub type SelectedCodeId = [u8; 32];
pub type CurrencyId = u32;
pub type AvmAmount = u128;
pub type ThreadId = [u8; 34];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    MessageIsolated,
    AccountBatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionKind {
    NormalMessage,
    DeployInit,
    CodeUpgradeWithSchemaMigration,
}

/// Completion of one storage-port invocation, not a whole-block archive receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushResult {
    Durable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountAddress {
    pub dapp_id: DappId,
    pub account_id: AccountId,
}

/// The reserved DApp id of the VM: no account exists in it
/// (addressing-and-account-state.md "Reserved system address").
pub const AVM_SYSTEM_DAPP_ID: DappId = [0; 32];

/// The reserved VM address has no account, code or balance. Messages cannot
/// use it as a source or destination.
/// (addressing-and-account-state.md "Reserved system address").
pub const AVM_SYSTEM_ADDRESS: AccountAddress =
    AccountAddress { dapp_id: AVM_SYSTEM_DAPP_ID, account_id: [0; 32] };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurrencyAmount {
    pub currency_id: CurrencyId,
    pub amount: AvmAmount,
}

pub const DIAG_TARGET: &str = "avm.types";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagRecord<'a> {
    pub target: &'static str,
    pub function_id: &'static str,
    pub run_id: Option<&'a str>,
    pub block_id: Option<[u8; 32]>,
    pub stage_id: Option<&'static str>,
    pub worker_id: Option<u32>,
    pub account_address: Option<[u8; 64]>,
    pub message_hash: Option<MessageHash>,
    pub queue_seq: Option<u64>,
    pub code_hash: Option<CodeHash>,
    pub error_code: Option<&'static str>,
    pub counter_id: Option<&'static str>,
    pub counter_value: Option<u64>,
}

pub trait DiagSink: Sync {
    fn enabled(&self, target: &'static str, function_id: &'static str) -> bool;
    fn record(&self, record: &DiagRecord<'_>);
}

#[cfg(feature = "std")]
static DIAG_SINK: OnceLock<&'static dyn DiagSink> = OnceLock::new();

#[cfg(feature = "std")]
pub fn set_diag_sink(sink: &'static dyn DiagSink) -> bool {
    DIAG_SINK.set(sink).is_ok()
}

#[cfg(not(feature = "std"))]
pub fn set_diag_sink(_sink: &'static dyn DiagSink) -> bool {
    false
}

#[inline]
#[cfg(feature = "std")]
pub fn emit_diagnostic<'a>(
    target: &'static str,
    function_id: &'static str,
    build: impl FnOnce() -> DiagRecord<'a>,
) {
    emit_diagnostic_at(DiagnosticLevel::Trace, target, function_id, build);
}

#[inline]
#[cfg(feature = "std")]
pub fn emit_diagnostic_at<'a>(
    level: DiagnosticLevel,
    target: &'static str,
    function_id: &'static str,
    build: impl FnOnce() -> DiagRecord<'a>,
) {
    let capture = diagnostics::wants_record(level);
    let sink = DIAG_SINK.get().filter(|sink| sink.enabled(target, function_id));
    if capture || sink.is_some() {
        let record = build();
        if let Some(sink) = sink {
            sink.record(&record);
        }
        if capture {
            diagnostics::capture(level, &record);
        }
    }
}

#[inline]
#[cfg(not(feature = "std"))]
pub fn emit_diagnostic<'a>(
    _target: &'static str,
    _function_id: &'static str,
    _build: impl FnOnce() -> DiagRecord<'a>,
) {
}

pub fn account_address(address: AccountAddress) -> [u8; 64] {
    let out = account_address_core(address);
    record_diagnostic("avm-types.account_address", Some(out));
    out
}

fn account_address_core(address: AccountAddress) -> [u8; 64] {
    let mut out = [0u8; 64];
    out[0..32].copy_from_slice(&address.dapp_id);
    out[32..64].copy_from_slice(&address.account_id);
    out
}

pub fn compare_account_address(a: AccountAddress, b: AccountAddress) -> core::cmp::Ordering {
    let ka = account_address_core(a);
    let kb = account_address_core(b);
    let ordering = ka.cmp(&kb);
    record_diagnostic("avm-types.compare_account_address", None);
    ordering
}

pub fn is_zero_hash(bytes32: [u8; 32]) -> bool {
    let mut acc = 0u8;
    for byte in bytes32.iter() {
        acc |= byte;
    }
    let is_zero = acc == 0;
    record_diagnostic("avm-types.is_zero_hash", None);
    is_zero
}

#[inline]
#[cfg(feature = "std")]
fn record_diagnostic(function_id: &'static str, account_address: Option<[u8; 64]>) {
    emit_diagnostic(DIAG_TARGET, function_id, || DiagRecord {
        target: DIAG_TARGET,
        function_id,
        account_address,
        ..empty_diag_record()
    });
}

#[cfg(feature = "std")]
const fn empty_diag_record() -> DiagRecord<'static> {
    DiagRecord {
        target: "",
        function_id: "",
        run_id: None,
        block_id: None,
        stage_id: None,
        worker_id: None,
        account_address: None,
        message_hash: None,
        queue_seq: None,
        code_hash: None,
        error_code: None,
        counter_id: None,
        counter_value: None,
    }
}

#[inline]
#[cfg(not(feature = "std"))]
fn record_diagnostic(_function_id: &'static str, _account_address: Option<[u8; 64]>) {}
