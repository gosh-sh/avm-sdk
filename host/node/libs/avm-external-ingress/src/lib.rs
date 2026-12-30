#![forbid(unsafe_code)]

//! Consensus validation for AVM external ingress.
//!
//! Validates signed external messages, with or without a BM attribution
//! token, against one block-local batch state preloaded from the selected
//! snapshot: nonce floors by the queue's external nonce owner
//! ([`ExternalIngressBatchState::from_nonce_records`]) and BM licenses through
//! [`BmLicenseStoragePort`] ([`preload_bm_licenses`]).

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Arc;

use avm_canonical::hash_domain;
use avm_canonical::HashDomain;
use avm_config::AvmExecutionConfig;
use avm_message_codec::ExternalMessageView;
use avm_message_codec::MessageView;
use avm_message_codec::ParsedMessage;
use avm_types::emit_diagnostic;
use avm_types::AccountAddress;
use avm_types::DiagRecord;
use avm_types::MessageHash;
use ed25519_dalek::Signature;
use ed25519_dalek::VerifyingKey;

mod epoch;

pub use epoch::aggregate_bm_epoch;
pub use epoch::BmEpochAggregationError;
pub use epoch::BmEpochBlock;
pub use epoch::BmEpochSummary;

pub type BmTokenId = [u8; 16];
pub type BmTokenHash = [u8; 32];
pub type BmLicenseKey = [u8; 32];
pub type ExternalNonceKey = [u8; 96];

/// Canonical `BmAuthToken` length: bm_id, token_id, valid_from, valid_until,
/// flags and the ed25519 signature.
pub const BM_AUTH_TOKEN_LEN: usize = 32 + 16 + 4 + 4 + 4 + 64;
const BM_AUTH_TOKEN_UNSIGNED_LEN: usize = BM_AUTH_TOKEN_LEN - 64;

const DIAG_TARGET: &str = "avm.external_ingress";
const VALIDATE_EXTERNAL_MESSAGE: &str = "avm-external-ingress.validate_external_message";
const RECORD_PAID_SUCCESS: &str = "avm-external-ingress.record_paid_success";
const FINALIZE_BM_DELTAS: &str = "avm-external-ingress.finalize_bm_deltas";
const READ_BM_LICENSE_RECORDS: &str = "avm-external-ingress.read_bm_license_records";
const EXTERNAL_SIGNED_PAYLOAD_DOMAIN: &[u8] = b"AVM_EXTERNAL_SIGNED_PAYLOAD";
const CODE_DEPLOY_SIGNED_PAYLOAD_DOMAIN: &[u8] = b"AVM_CODE_DEPLOY_SIGNED_PAYLOAD";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalIngressAuth {
    pub message_id: MessageHash,
    pub bm_id: [u8; 32],
    pub token_id: BmTokenId,
    pub user_auth: UserAuthContext,
    pub nonce_delta: ExternalNonceDelta,
}

impl ExternalIngressAuth {
    /// False for unattributed ingress, which carries a zero BM id and token id:
    /// no token, or an invalid one under a policy that allows unattributed ingress.
    pub fn is_attributed(&self) -> bool {
        self.bm_id != [0; 32] || self.token_id != [0; 16]
    }
}

/// An external that passed the ingress check: the buffer the message already
/// lives in (shared, not copied), the check's result and the two header fields
/// that queue import places it by. The external id and signature are checked
/// once, at ingress, and never again: queue import
/// trusts this record and parses, copies and hashes nothing. Its fields are
/// private and only [`validate_external_ingress_record`] creates one, so a
/// record that the ingress check did not produce cannot be imported.
///
/// ```compile_fail
/// use avm_external_ingress::ExternalIngressRecord;
/// fn forge(bytes: std::sync::Arc<[u8]>, auth: avm_external_ingress::ExternalIngressAuth) {
///     let _ = ExternalIngressRecord { bytes, auth, destination: unimplemented!(), expire_at: 0 };
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalIngressRecord {
    bytes: Arc<[u8]>,
    auth: ExternalIngressAuth,
    destination: AccountAddress,
    expire_at: u32,
}

impl ExternalIngressRecord {
    /// The canonical external bytes that the ingress check read.
    pub fn bytes(&self) -> &Arc<[u8]> {
        &self.bytes
    }

    /// The result of the ingress check of [`Self::bytes`].
    pub fn auth(&self) -> &ExternalIngressAuth {
        &self.auth
    }

    /// The destination that the checked message names.
    pub fn destination(&self) -> AccountAddress {
        self.destination
    }

    /// The `expire_at` that the checked message names.
    pub fn expire_at(&self) -> u32 {
        self.expire_at
    }

    /// A record that no ingress check produced, for the fixtures of queue
    /// and consumer tests only: the header fields come from a parse of
    /// `bytes`, or are zero when they do not parse. No production build
    /// enables this feature.
    #[cfg(feature = "test-unverified-records")]
    pub fn unverified_for_tests(
        bytes: Arc<[u8]>,
        auth: ExternalIngressAuth,
        config: &AvmExecutionConfig,
    ) -> Self {
        let (destination, expire_at) = match avm_message_codec::parse_message_view(&bytes, config) {
            Ok(MessageView::External(view)) => (view.dst_account_address(), view.expire_at()),
            _ => (AccountAddress { dapp_id: [0; 32], account_id: [0; 32] }, 0),
        };
        Self { bytes, auth, destination, expire_at }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserAuthContext {
    pub auth_identity: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedBmToken {
    pub bm_id: [u8; 32],
    pub token_id: BmTokenId,
    pub valid_until: u32,
}

/// Borrowed canonical `BmAuthToken` (specs/avm-vm/external-messages.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BmTokenView<'a> {
    pub token_hash: BmTokenHash,
    pub bm_id: [u8; 32],
    pub token_id: BmTokenId,
    pub valid_from: u32,
    pub valid_until: u32,
    pub flags: u32,
    pub signature: [u8; 64],
    pub bytes: &'a [u8],
}

impl BmTokenView<'_> {
    /// The preimage hash the BM signs: the unsigned token fields under the
    /// `AVM_BM_AUTH_TOKEN` domain.
    pub fn signature_hash(&self) -> [u8; 32] {
        hash_domain(HashDomain::BmAuthToken, &self.bytes[..BM_AUTH_TOKEN_UNSIGNED_LEN])
    }
}

/// Transport envelope: the user-signed canonical message plus an optional BM
/// token. The token is witness data; it never enters queue or account state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalIngressEnvelope<'a> {
    pub avm_external_message_bytes: &'a [u8],
    pub bm_auth_token: Option<BmTokenView<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BmTokenAuth {
    pub bm_id: [u8; 32],
    pub token_id: BmTokenId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BmLicenseRecord {
    pub bm_id: [u8; 32],
    pub signing_pubkey: [u8; 32],
    pub active: bool,
    pub valid_until: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalNonceRecord {
    pub key: ExternalNonceKey,
    pub last_accepted_nonce: u64,
    pub retain_until: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BmLicenseBatch {
    pub records: Vec<Option<BmLicenseRecord>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalNonceDelta {
    pub key: ExternalNonceKey,
    pub new_last_accepted_nonce: u64,
}

/// Count-only BM reward counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BmPaidIngressDelta {
    pub bm_id: [u8; 32],
    pub eligible_paid_success_external_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SortedCommonSectionDelta {
    pub records: Vec<BmPaidIngressDelta>,
}

#[derive(Clone, Debug, Default)]
pub struct BmTokenCache {
    pub entries: HashMap<BmTokenHash, VerifiedBmToken>,
}

#[derive(Clone, Debug)]
pub struct ExternalIngressBatchState {
    pub block_time: u32,
    pub nonce_records: HashMap<ExternalNonceKey, u64>,
    pub accepted_nonce_overlay: HashMap<ExternalNonceKey, u64>,
    pub bm_license_records: HashMap<BmLicenseKey, Option<BmLicenseRecord>>,
    pub bm_token_cache: BmTokenCache,
}

impl ExternalIngressBatchState {
    /// Preload one explicit snapshot/time. None is proven absence; an omitted
    /// key remains unavailable and still fails closed during validation.
    pub fn from_nonce_records(
        block_time: u32,
        records: impl IntoIterator<Item = (ExternalNonceKey, Option<ExternalNonceRecord>)>,
    ) -> Result<Self, ExternalIngressError> {
        let mut nonce_records = HashMap::new();
        for (key, record) in records {
            if record.is_some_and(|record| record.key != key) {
                return Err(ExternalIngressError::NonceReplay);
            }
            let floor = record
                .filter(|record| record.retain_until >= block_time)
                .map_or(0, |record| record.last_accepted_nonce);
            if nonce_records.insert(key, floor).is_some() {
                return Err(ExternalIngressError::NonceReplay);
            }
        }
        // Sized up front so per-message validation never reallocates: one
        // overlay entry per preloaded key.
        let accepted_nonce_overlay = HashMap::with_capacity(nonce_records.len());
        Ok(Self {
            block_time,
            nonce_records,
            accepted_nonce_overlay,
            bm_license_records: HashMap::new(),
            bm_token_cache: BmTokenCache::default(),
        })
    }
}

/// Branch-local bounded replay profile; equality with block time is valid.
pub fn validate_external_time(
    message: &ExternalMessageView<'_>,
    block_time: u32,
) -> Result<(), ExternalIngressError> {
    let result = validate_external_time_inner(message, block_time);
    record_simple_boundary(
        "avm-external-ingress.validate_external_time",
        result.as_ref().err().map(|error| error_code(*error)),
    );
    result
}

fn validate_external_time_inner(
    message: &ExternalMessageView<'_>,
    block_time: u32,
) -> Result<(), ExternalIngressError> {
    if message.expire_at() < message.created_at() {
        return Err(ExternalIngressError::InvalidExternalTime);
    }
    if message.expire_at() < block_time {
        return Err(ExternalIngressError::MessageExpired);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalIngressError {
    InvalidExternalTime,
    MessageExpired,
    InvalidUserSignature,
    AuthIdentityMismatch,
    InvalidBmToken,
    NonceReplay,
    BmTokenRequired,
    TokenExpiredOrRevoked,
    ReservedBitsNonZero,
    BmDeltaOverflow,
    /// An external transfers `extra` currencies; see
    /// [`ensure_external_carries_no_value`].
    ExternalValueNotAllowed,
    /// An ordinary external call not signed by the owner key of its
    /// destination; see [`ensure_signed_by_account_owner`].
    AccountKeyNotAllowed,
}

pub trait ExternalAuthVerifier {
    fn verify_user_auth(
        &self,
        message: &ExternalMessageView<'_>,
        payload_hash: [u8; 32],
    ) -> Result<UserAuthContext, ExternalIngressError>;

    /// Verifies the BM signature of a token against its state-covered license.
    /// Verifiers that only serve unattributed ingress reject every token.
    fn verify_bm_token_signature(
        &self,
        _token: &BmTokenView<'_>,
        _license: &BmLicenseRecord,
    ) -> Result<BmTokenAuth, ExternalIngressError> {
        Err(ExternalIngressError::InvalidBmToken)
    }
}

/// ed25519 verification of user messages and BM tokens.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ed25519ExternalVerifier;

impl ExternalAuthVerifier for Ed25519ExternalVerifier {
    fn verify_user_auth(
        &self,
        message: &ExternalMessageView<'_>,
        payload_hash: [u8; 32],
    ) -> Result<UserAuthContext, ExternalIngressError> {
        verify_ed25519(&message.pubkey(), &payload_hash, message.signature())
            .map_err(|()| ExternalIngressError::InvalidUserSignature)?;
        Ok(UserAuthContext { auth_identity: message.pubkey() })
    }

    fn verify_bm_token_signature(
        &self,
        token: &BmTokenView<'_>,
        license: &BmLicenseRecord,
    ) -> Result<BmTokenAuth, ExternalIngressError> {
        if token.bm_id != license.bm_id {
            return Err(ExternalIngressError::InvalidBmToken);
        }
        verify_ed25519(&license.signing_pubkey, &token.signature_hash(), &token.signature)
            .map_err(|()| ExternalIngressError::InvalidBmToken)?;
        Ok(BmTokenAuth { bm_id: token.bm_id, token_id: token.token_id })
    }
}

fn verify_ed25519(pubkey: &[u8; 32], hash: &[u8; 32], signature: &[u8]) -> Result<(), ()> {
    let key = VerifyingKey::from_bytes(pubkey).map_err(|_| ())?;
    let signature = Signature::try_from(signature).map_err(|_| ())?;
    key.verify_strict(hash, &signature).map_err(|_| ())
}

/// State-covered BM license read surface. `keys` are sorted and unique,
/// results are in key order.
pub trait BmLicenseStoragePort {
    fn read_bm_license_records(
        &self,
        keys: &[BmLicenseKey],
    ) -> Result<BmLicenseBatch, ExternalIngressError>;
}

/// Parses a canonical 124-byte `BmAuthToken`.
pub fn parse_bm_auth_token(bytes: &[u8]) -> Result<BmTokenView<'_>, ExternalIngressError> {
    if bytes.len() != BM_AUTH_TOKEN_LEN {
        return Err(ExternalIngressError::InvalidBmToken);
    }
    let u32_at = |offset: usize| {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("fixed token layout"))
    };
    let flags = u32_at(56);
    if flags != 0 {
        return Err(ExternalIngressError::ReservedBitsNonZero);
    }
    Ok(BmTokenView {
        token_hash: hash_domain(HashDomain::BmAuthToken, bytes),
        bm_id: bytes[..32].try_into().expect("fixed token layout"),
        token_id: bytes[32..48].try_into().expect("fixed token layout"),
        valid_from: u32_at(48),
        valid_until: u32_at(52),
        flags,
        signature: bytes[60..].try_into().expect("fixed token layout"),
        bytes,
    })
}

/// Unsigned canonical token prefix; its domain hash is what the BM signs.
pub fn bm_auth_token_unsigned(
    bm_id: [u8; 32],
    token_id: BmTokenId,
    valid_from: u32,
    valid_until: u32,
) -> [u8; BM_AUTH_TOKEN_UNSIGNED_LEN] {
    let mut bytes = [0; BM_AUTH_TOKEN_UNSIGNED_LEN];
    bytes[..32].copy_from_slice(&bm_id);
    bytes[32..48].copy_from_slice(&token_id);
    bytes[48..52].copy_from_slice(&valid_from.to_le_bytes());
    bytes[52..56].copy_from_slice(&valid_until.to_le_bytes());
    bytes
}

/// Hash a BM signs to issue a token with these fields.
pub fn bm_auth_token_signature_hash(unsigned: &[u8; BM_AUTH_TOKEN_UNSIGNED_LEN]) -> [u8; 32] {
    hash_domain(HashDomain::BmAuthToken, unsigned)
}

/// Canonical token bytes from the unsigned prefix and the BM signature.
pub fn encode_bm_auth_token(
    unsigned: &[u8; BM_AUTH_TOKEN_UNSIGNED_LEN],
    signature: &[u8; 64],
) -> [u8; BM_AUTH_TOKEN_LEN] {
    let mut bytes = [0; BM_AUTH_TOKEN_LEN];
    bytes[..BM_AUTH_TOKEN_UNSIGNED_LEN].copy_from_slice(unsigned);
    bytes[BM_AUTH_TOKEN_UNSIGNED_LEN..].copy_from_slice(signature);
    bytes
}

/// Adds one block's BM license view to a batch state whose nonce floors the
/// queue's external nonce owner preloaded from the same snapshot: every license
/// key is read once and the token cache starts empty.
pub fn preload_bm_licenses(
    batch_state: &mut ExternalIngressBatchState,
    license_keys: &BTreeSet<BmLicenseKey>,
    license_port: &dyn BmLicenseStoragePort,
) -> Result<(), ExternalIngressError> {
    let license_keys = license_keys.iter().copied().collect::<Vec<_>>();
    record_simple_boundary(READ_BM_LICENSE_RECORDS, None);
    let licenses = license_port.read_bm_license_records(&license_keys).inspect_err(|error| {
        record_simple_boundary(READ_BM_LICENSE_RECORDS, Some(error_code(*error)))
    })?;
    if licenses.records.len() != license_keys.len() {
        return Err(ExternalIngressError::InvalidBmToken);
    }
    // Sized up front so per-message validation never reallocates: typically
    // one token per licensed BM.
    batch_state.bm_token_cache =
        BmTokenCache { entries: HashMap::with_capacity(license_keys.len()) };
    batch_state.bm_license_records = license_keys.into_iter().zip(licenses.records).collect();
    Ok(())
}

/// Nonce key of a parsed external: destination plus declared signer.
pub fn external_message_nonce_key(message: &ExternalMessageView<'_>) -> ExternalNonceKey {
    external_nonce_key(message.dst_account_address(), message.pubkey())
}

/// License key of a BM: its protocol identity.
pub fn bm_license_key(bm_id: [u8; 32]) -> BmLicenseKey {
    bm_id
}

/// Network admission rule (message-format.md): an external
/// message has no sender account to debit, so it must not transfer value. In
/// the ECC-only format every transferred amount is an `extra` entry, so the
/// `extra` section must be empty.
///
/// Without this check the value would be created from nothing: the effect
/// materializer credits a message's `extra` to its destination
/// (`credit_message_value`), and economics counts incoming `extra` SHELL as
/// balance available to pay the external's own fee.
///
/// Every path that takes in or admits an external applies it, so producer
/// and verifier replay agree: HTTP ingress (`classify_avm_external_message`),
/// producer admission (`admit_external_candidates`, which verifier replay also
/// runs) and the developer-local stand (avm-test-harness `local_stand.rs`). A
/// receiver authenticates no consumed external (`message-queue.md`).
pub fn ensure_external_carries_no_value(
    message: &ExternalMessageView<'_>,
) -> Result<(), ExternalIngressError> {
    if message.extra_currencies().count != 0 {
        return Err(ExternalIngressError::ExternalValueNotAllowed);
    }
    Ok(())
}

/// Admission check of an ordinary external call
/// (specs/avm-vm/external-messages.md, destination owner key):
/// the call must be signed by the owner key of its destination. `owner_key` is
/// [`account_owner_key`] of the destination's record in the parent state of
/// the block, the key the contract keeps in its own data; `None` denies every
/// ordinary external call. A key the message declares for itself is not
/// authorization, so this runs before any charge, and
/// `validate_external_ingress` then verifies the signature under that key:
/// the one check of the call, which charges and credits no FUEL. A deploy is
/// not checked here.
pub fn ensure_signed_by_account_owner(
    message: &ExternalMessageView<'_>,
    owner_key: Option<[u8; 32]>,
) -> Result<(), ExternalIngressError> {
    if owner_key != Some(message.pubkey()) {
        return Err(ExternalIngressError::AccountKeyNotAllowed);
    }
    Ok(())
}

/// The owner key that a contract keeps in its own data
/// (specs/avm-vm/external-messages.md, destination owner key): the
/// 32 bytes `data[offset .. offset + 32]` at the `owner_key_offset` that the
/// `CodeDescriptor` of the account's selected code declares. `None` when no
/// offset is declared, when `data` is shorter than `offset + 32`, or when those
/// bytes are all zero. It reads only these bytes and never writes the key.
pub fn account_owner_key(owner_key_offset: Option<u32>, data: &[u8]) -> Option<[u8; 32]> {
    let start = usize::try_from(owner_key_offset?).ok()?;
    let key: [u8; 32] = data.get(start..start.checked_add(32)?)?.try_into().ok()?;
    (key != [0; 32]).then_some(key)
}

/// The key that authorizes an ordinary external call
/// (specs/avm-vm/external-messages.md, destination owner key): the key the
/// message declares when its destination is an open system minter, an account
/// that an entry of `config.system.system_minters` designates by its address
/// and `selected_code_id` and whose code declares no `owner_key_offset` (owner
/// decision 2026-11-25); [`account_owner_key`] for every other account. It
/// reads only the borrowed inputs.
pub fn external_call_key(
    message: &ExternalMessageView<'_>,
    owner_key_offset: Option<u32>,
    data: &[u8],
    selected_code_id: [u8; 32],
    config: &AvmExecutionConfig,
) -> Option<[u8; 32]> {
    if owner_key_offset.is_none() {
        let destination = message.dst_account_address();
        let address = (destination.dapp_id, destination.account_id);
        if config
            .system
            .system_minters
            .iter()
            .any(|minter| minter.address == address && minter.selected_code_id == selected_code_id)
        {
            return Some(message.pubkey());
        }
    }
    account_owner_key(owner_key_offset, data)
}

/// Validates an external carried without a BM token.
pub fn validate_external_message(
    parsed: &ParsedMessage<'_>,
    verifier: &dyn ExternalAuthVerifier,
    batch_state: &mut ExternalIngressBatchState,
    config: &AvmExecutionConfig,
) -> Result<ExternalIngressAuth, ExternalIngressError> {
    validate_external_ingress(parsed, None, verifier, batch_state, config)
}

/// Validates an external and its optional BM attribution token.
pub fn validate_external_ingress(
    parsed: &ParsedMessage<'_>,
    bm_auth_token: Option<&BmTokenView<'_>>,
    verifier: &dyn ExternalAuthVerifier,
    batch_state: &mut ExternalIngressBatchState,
    config: &AvmExecutionConfig,
) -> Result<ExternalIngressAuth, ExternalIngressError> {
    let result =
        validate_external_message_inner(parsed, bm_auth_token, verifier, batch_state, config);
    match &result {
        Ok(auth) => {
            record_boundary(Some(message_destination(&parsed.view)), Some(auth.message_id), None)
        }
        Err(error) => record_boundary(
            external_destination(&parsed.view),
            Some(parsed.message_hash),
            Some(error_code(*error)),
        ),
    }
    result
}

/// [`validate_external_ingress`] of `parsed`, the codec parse of the buffer
/// `bytes`, sealed with a shared reference to that buffer into the record that
/// queue import takes. It hashes, parses and copies nothing more: `parsed`
/// carries the id that the codec computed once at ingress. A `parsed` that
/// does not read this very buffer fails as an invalid signature before any
/// check, since no check covers that buffer.
pub fn validate_external_ingress_record(
    bytes: &Arc<[u8]>,
    parsed: &ParsedMessage<'_>,
    bm_auth_token: Option<&BmTokenView<'_>>,
    verifier: &dyn ExternalAuthVerifier,
    batch_state: &mut ExternalIngressBatchState,
    config: &AvmExecutionConfig,
) -> Result<ExternalIngressRecord, ExternalIngressError> {
    let MessageView::External(view) = parsed.view else {
        return Err(ExternalIngressError::InvalidUserSignature);
    };
    if !std::ptr::eq(view.original_canonical_bytes(), &bytes[..]) {
        return Err(ExternalIngressError::InvalidUserSignature);
    }
    validate_external_ingress(parsed, bm_auth_token, verifier, batch_state, config).map(|auth| {
        ExternalIngressRecord {
            bytes: Arc::clone(bytes),
            auth,
            destination: view.dst_account_address(),
            expire_at: view.expire_at(),
        }
    })
}

pub fn record_paid_success(
    auth: &ExternalIngressAuth,
    charged_shells: u128,
) -> Option<BmPaidIngressDelta> {
    record_simple_boundary(RECORD_PAID_SUCCESS, None);
    if charged_shells == 0 {
        return None;
    }
    record_simple_counter(RECORD_PAID_SUCCESS, "avm.external.paid_success.count", 1);
    Some(BmPaidIngressDelta { bm_id: auth.bm_id, eligible_paid_success_external_count: 1 })
}

pub fn finalize_bm_deltas(
    deltas: &[BmPaidIngressDelta],
) -> Result<SortedCommonSectionDelta, ExternalIngressError> {
    record_simple_boundary(FINALIZE_BM_DELTAS, None);
    let mut records = deltas
        .iter()
        .copied()
        .filter(|delta| delta.eligible_paid_success_external_count != 0)
        .collect::<Vec<_>>();
    records.sort_unstable_by_key(|delta| delta.bm_id);

    let mut coalesced: Vec<BmPaidIngressDelta> = Vec::with_capacity(records.len());
    for delta in records {
        if let Some(previous) = coalesced.last_mut().filter(|item| item.bm_id == delta.bm_id) {
            previous.eligible_paid_success_external_count = previous
                .eligible_paid_success_external_count
                .checked_add(delta.eligible_paid_success_external_count)
                .ok_or_else(|| {
                    record_simple_boundary(FINALIZE_BM_DELTAS, Some("BmDeltaOverflow"));
                    ExternalIngressError::BmDeltaOverflow
                })?;
        } else {
            coalesced.push(delta);
        }
    }
    record_simple_counter(
        FINALIZE_BM_DELTAS,
        "avm.external.bm_delta.coalesced_count",
        u64::try_from(coalesced.len()).unwrap_or(u64::MAX),
    );
    Ok(SortedCommonSectionDelta { records: coalesced })
}

fn validate_external_message_inner(
    parsed: &ParsedMessage<'_>,
    bm_auth_token: Option<&BmTokenView<'_>>,
    verifier: &dyn ExternalAuthVerifier,
    batch_state: &mut ExternalIngressBatchState,
    config: &AvmExecutionConfig,
) -> Result<ExternalIngressAuth, ExternalIngressError> {
    let MessageView::External(message) = parsed.view else {
        return Err(ExternalIngressError::InvalidUserSignature);
    };
    record_counter("avm.message.external.count", 1);
    validate_external_time_inner(&message, batch_state.block_time)?;

    let auth_identity = message.pubkey();
    if auth_identity == [0; 32] {
        return Err(ExternalIngressError::InvalidUserSignature);
    }

    let (payload_hash, payload_hash_bytes) = signed_payload_hash(&message, config);
    record_counter("avm.hash.bytes", payload_hash_bytes as u64);
    record_counter("avm.hash.operation.count", 1);
    record_counter("avm.memory.copied_bytes", 0);

    let key = external_nonce_key(message.dst_account_address(), auth_identity);
    let Some(parent_nonce) = batch_state.nonce_records.get(&key).copied() else {
        return Err(ExternalIngressError::NonceReplay);
    };
    let segment_nonce = batch_state.accepted_nonce_overlay.get(&key).copied().unwrap_or(0);
    if message.nonce() <= parent_nonce.max(segment_nonce) {
        return Err(ExternalIngressError::NonceReplay);
    }

    record_counter("avm.external.user_signature_check.count", 1);
    let user_auth = verifier.verify_user_auth(&message, payload_hash)?;
    if user_auth.auth_identity != auth_identity {
        return Err(ExternalIngressError::AuthIdentityMismatch);
    }

    let (bm_id, token_id) = match bm_auth_token {
        None => {
            if !config.system.allow_unattributed_external_messages {
                return Err(ExternalIngressError::BmTokenRequired);
            }
            ([0; 32], [0; 16])
        }
        Some(token) => match verify_bm_token(token, verifier, batch_state) {
            Ok(verified) => (verified.bm_id, verified.token_id),
            // An invalid token only costs the message its attribution when the
            // network accepts unattributed ingress (external-messages.md,
            // "BM token validation"); otherwise the message is rejected.
            Err(_) if config.system.allow_unattributed_external_messages => ([0; 32], [0; 16]),
            Err(error) => return Err(error),
        },
    };

    batch_state.accepted_nonce_overlay.insert(key, message.nonce());
    Ok(ExternalIngressAuth {
        message_id: parsed.message_hash,
        bm_id,
        token_id,
        user_auth,
        nonce_delta: ExternalNonceDelta { key, new_last_accepted_nonce: message.nonce() },
    })
}

fn verify_bm_token(
    token: &BmTokenView<'_>,
    verifier: &dyn ExternalAuthVerifier,
    batch_state: &mut ExternalIngressBatchState,
) -> Result<VerifiedBmToken, ExternalIngressError> {
    if token.flags != 0 {
        return Err(ExternalIngressError::ReservedBitsNonZero);
    }
    if token.token_hash != hash_domain(HashDomain::BmAuthToken, token.bytes) {
        return Err(ExternalIngressError::InvalidBmToken);
    }
    let verified = match batch_state.bm_token_cache.entries.get(&token.token_hash) {
        Some(verified) => {
            record_counter("avm.cache.bm_token_signature.hit_count", 1);
            *verified
        }
        None => {
            record_counter("avm.cache.bm_token_signature.miss_count", 1);
            let Some(license) = batch_state.bm_license_records.get(&bm_license_key(token.bm_id))
            else {
                // The key was not preloaded for this segment.
                return Err(ExternalIngressError::InvalidBmToken);
            };
            let Some(license) = license
                .filter(|license| license.active && license.valid_until >= batch_state.block_time)
            else {
                return Err(ExternalIngressError::TokenExpiredOrRevoked);
            };
            record_counter("avm.external.bm_token_signature_check.count", 1);
            let auth = verifier.verify_bm_token_signature(token, &license)?;
            let verified = VerifiedBmToken {
                bm_id: auth.bm_id,
                token_id: auth.token_id,
                valid_until: token.valid_until,
            };
            batch_state.bm_token_cache.entries.insert(token.token_hash, verified);
            verified
        }
    };
    if token.valid_from > batch_state.block_time
        || token.valid_until < batch_state.block_time
        || verified.valid_until < batch_state.block_time
    {
        return Err(ExternalIngressError::TokenExpiredOrRevoked);
    }
    Ok(verified)
}

/// The user signature preimage of message-format.md: an external code deploy
/// signs its bytes without `wasm_module_bytes` under its own domain. Returns
/// the digest and the hashed byte count.
fn signed_payload_hash(
    message: &ExternalMessageView<'_>,
    config: &AvmExecutionConfig,
) -> ([u8; 32], usize) {
    let (domain, head, tail) = match message.code_deploy_signed_parts() {
        Some((head, tail)) => (CODE_DEPLOY_SIGNED_PAYLOAD_DOMAIN, head, tail),
        None => (EXTERNAL_SIGNED_PAYLOAD_DOMAIN, message.unsigned_canonical_bytes(), &[][..]),
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(&config.system.network_id);
    hasher.update(head);
    hasher.update(tail);
    let hashed = domain.len() + config.system.network_id.len() + head.len() + tail.len();
    (*hasher.finalize().as_bytes(), hashed)
}

/// The replay key of an external: its destination and user identity.
pub fn external_nonce_key(address: AccountAddress, auth_identity: [u8; 32]) -> ExternalNonceKey {
    let mut key = [0; 96];
    key[..32].copy_from_slice(&address.dapp_id);
    key[32..64].copy_from_slice(&address.account_id);
    key[64..].copy_from_slice(&auth_identity);
    key
}

fn external_destination(view: &MessageView<'_>) -> Option<AccountAddress> {
    match view {
        MessageView::External(message) => Some(message.dst_account_address()),
        MessageView::Internal(_) => None,
    }
}

fn message_destination(view: &MessageView<'_>) -> AccountAddress {
    match view {
        MessageView::External(message) => message.dst_account_address(),
        MessageView::Internal(message) => message.dst_account_address(),
    }
}

fn record_boundary(
    account_address: Option<AccountAddress>,
    message_hash: Option<MessageHash>,
    error_code: Option<&'static str>,
) {
    avm_types::emit_diagnostic_at(
        avm_types::diagnostics::DiagnosticLevel::for_failure(error_code.is_some()),
        DIAG_TARGET,
        VALIDATE_EXTERNAL_MESSAGE,
        || DiagRecord {
            target: DIAG_TARGET,
            function_id: VALIDATE_EXTERNAL_MESSAGE,
            account_address: account_address.map(flatten_address),
            message_hash,
            error_code,
            ..empty_record()
        },
    );
}

fn record_counter(counter_id: &'static str, counter_value: u64) {
    emit_diagnostic(DIAG_TARGET, VALIDATE_EXTERNAL_MESSAGE, || DiagRecord {
        target: DIAG_TARGET,
        function_id: VALIDATE_EXTERNAL_MESSAGE,
        counter_id: Some(counter_id),
        counter_value: Some(counter_value),
        ..empty_record()
    });
}

fn record_simple_boundary(function_id: &'static str, error_code: Option<&'static str>) {
    avm_types::emit_diagnostic_at(
        avm_types::diagnostics::DiagnosticLevel::for_failure(error_code.is_some()),
        DIAG_TARGET,
        function_id,
        || DiagRecord { target: DIAG_TARGET, function_id, error_code, ..empty_record() },
    );
}

fn record_simple_counter(function_id: &'static str, counter_id: &'static str, counter_value: u64) {
    emit_diagnostic(DIAG_TARGET, function_id, || DiagRecord {
        target: DIAG_TARGET,
        function_id,
        counter_id: Some(counter_id),
        counter_value: Some(counter_value),
        ..empty_record()
    });
}

fn flatten_address(address: AccountAddress) -> [u8; 64] {
    let mut flattened = [0; 64];
    flattened[..32].copy_from_slice(&address.dapp_id);
    flattened[32..].copy_from_slice(&address.account_id);
    flattened
}

const fn empty_record() -> DiagRecord<'static> {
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

const fn error_code(error: ExternalIngressError) -> &'static str {
    match error {
        ExternalIngressError::InvalidExternalTime => "InvalidExternalTime",
        ExternalIngressError::MessageExpired => "MessageExpired",
        ExternalIngressError::InvalidUserSignature => "InvalidUserSignature",
        ExternalIngressError::AuthIdentityMismatch => "AuthIdentityMismatch",
        ExternalIngressError::InvalidBmToken => "InvalidBmToken",
        ExternalIngressError::NonceReplay => "NonceReplay",
        ExternalIngressError::BmTokenRequired => "BmTokenRequired",
        ExternalIngressError::TokenExpiredOrRevoked => "TokenExpiredOrRevoked",
        ExternalIngressError::ReservedBitsNonZero => "ReservedBitsNonZero",
        ExternalIngressError::BmDeltaOverflow => "BmDeltaOverflow",
        ExternalIngressError::ExternalValueNotAllowed => "ExternalValueNotAllowed",
        ExternalIngressError::AccountKeyNotAllowed => "AccountKeyNotAllowed",
    }
}

#[cfg(test)]
mod paid_success_tests {
    use super::*;

    fn auth(bm_id: [u8; 32]) -> ExternalIngressAuth {
        ExternalIngressAuth {
            message_id: [0x11; 32],
            bm_id,
            token_id: [0x22; 16],
            user_auth: UserAuthContext { auth_identity: [0x33; 32] },
            nonce_delta: ExternalNonceDelta { key: [0x44; 96], new_last_accepted_nonce: 7 },
        }
    }

    #[test]
    fn bm_reward_counter_is_independent_of_the_positive_charge_amount() {
        let auth = auth([0x51; 32]);
        assert_eq!(record_paid_success(&auth, 0), None);
        assert_eq!(record_paid_success(&auth, 1), record_paid_success(&auth, u128::MAX));
    }

    #[test]
    fn paid_success_suppresses_zero_and_increments_bm_reward_counter() {
        let auth = auth([0x51; 32]);
        assert_eq!(record_paid_success(&auth, 0), None);
        assert_eq!(
            record_paid_success(&auth, 19),
            Some(BmPaidIngressDelta { bm_id: auth.bm_id, eligible_paid_success_external_count: 1 })
        );
    }

    #[test]
    fn finalize_sorts_coalesces_and_omits_zero_count() {
        let first = [0x10; 32];
        let second = [0x20; 32];
        let finalized = finalize_bm_deltas(&[
            BmPaidIngressDelta { bm_id: second, eligible_paid_success_external_count: 2 },
            BmPaidIngressDelta { bm_id: first, eligible_paid_success_external_count: 1 },
            BmPaidIngressDelta { bm_id: second, eligible_paid_success_external_count: 3 },
            BmPaidIngressDelta { bm_id: [0x30; 32], eligible_paid_success_external_count: 0 },
        ])
        .expect("bounded BM deltas must finalize");

        assert_eq!(
            finalized.records,
            vec![
                BmPaidIngressDelta { bm_id: first, eligible_paid_success_external_count: 1 },
                BmPaidIngressDelta { bm_id: second, eligible_paid_success_external_count: 5 },
            ]
        );
    }

    #[test]
    fn bm_reward_counter_insertion_order_is_deterministic() {
        let first = record_paid_success(&auth([0x51; 32]), 1).unwrap();
        let second = record_paid_success(&auth([0x52; 32]), u128::MAX).unwrap();
        assert_eq!(
            finalize_bm_deltas(&[first, second, first]),
            finalize_bm_deltas(&[first, first, second])
        );
    }

    #[test]
    fn finalize_rejects_count_overflow() {
        let bm_id = [0x71; 32];
        assert_eq!(
            finalize_bm_deltas(&[
                BmPaidIngressDelta { bm_id, eligible_paid_success_external_count: u64::MAX },
                BmPaidIngressDelta { bm_id, eligible_paid_success_external_count: 1 },
            ]),
            Err(ExternalIngressError::BmDeltaOverflow)
        );
    }
}
