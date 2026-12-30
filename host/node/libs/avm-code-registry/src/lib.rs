#![forbid(unsafe_code)]

//! Registry-owned code views and the narrow initial Code Library publication path.

use core::cmp::Ordering;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;

use avm_canonical::compact_multi_map_apply;
use avm_canonical::compact_multi_map_root;
use avm_canonical::hash_domain;
use avm_canonical::HashDomain;
use avm_canonical::MultiMapEntry;
use avm_canonical::MultiMapNodeSource;
use avm_canonical::MultiMapNodeView;
use avm_canonical::MultiMapUpdate;
use avm_config::AvmExecutionConfig;
use avm_config::ConfigSnapshot;
use avm_types::emit_diagnostic;
use avm_types::AccountAddress;
use avm_types::CodeHash;
use avm_types::DiagRecord;
use avm_types::ExecutionMode;
use avm_types::PackageId;
use avm_types::SelectedCodeId;
use avm_types::ThreadId;

const CODE_REGISTRY_KEY_LEN: u16 = 33;
const DIAG_TARGET: &str = "avm.code_registry";

mod archive;
pub use archive::write_code_registry;
pub use archive::CodeRegistryStoragePort;
pub use archive::CodeRegistryWritePlan;
mod recovery;
pub use recovery::recompute_code_registry_snapshot;
pub use recovery::CodeRegistryRecoveryStream;
mod state;
pub use state::apply_code_registry_state;
pub use state::code_registry_state_code_refs;
pub use state::code_registry_state_root;
pub use state::merge_code_registry_deltas;
pub use state::new_code_registry_state;
pub use state::plan_code_registry_state_delta;
pub use state::read_code_registry_state;
pub use state::retain_code_registry_state;
pub use state::CodeRegistryState;

#[cfg(test)]
mod storage_batch_tests;

#[cfg(test)]
#[path = "../tests/support/e2e_publication_oracle.rs"]
mod state_test_oracle;

#[cfg(test)]
std::thread_local! {
    static DELTA_PARSE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

const PACKAGE_MAP_ID: u8 = 0x01;
const SELECTION_MAP_ID: u8 = 0x02;
const SELECTION_USAGE_MAP_ID: u8 = 0x03;
const BLOB_USAGE_MAP_ID: u8 = 0x04;
const ABI_MAP_ID: u8 = 0x05;
const PACKAGE_DEFAULT_STAMP_MAP_ID: u8 = 0x06;
const SELECTION_DEPRECATION_STAMP_MAP_ID: u8 = 0x07;
const PACKAGE_CREATE_STAMP_MAP_ID: u8 = 0x08;
const ABI_STAMP_MAP_ID: u8 = 0x09;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodeDescriptorView<'a> {
    pub canonical_bytes: &'a [u8],
    pub execution_mode: ExecutionMode,
    /// Whether an `AccountBatch` account accepts only free inputs of its own
    /// DApp on a local-free route, carried by the `execution_mode` byte `2`
    /// (specs/avm-vm/workload-execution-models.md "Execution modes").
    pub dapp_local: bool,
    pub state_schema_id: [u8; 32],
    pub max_batch_messages: u32,
    pub max_batch_state_bytes: u32,
    pub max_batch_input_bytes: u32,
    pub max_batch_output_bytes: u32,
    pub batch_min_fuel_fee_shells: u128,
    pub library_fee_collector: Option<AccountAddress>,
    /// Where the contract keeps its owner key in its own data: the 32 bytes
    /// `data[offset .. offset + 32]`; `None` declares no owner key (owner
    /// decision 2026-11-09, specs/avm-vm/workload-execution-models.md).
    pub owner_key_offset: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodeSelectionView<'a> {
    pub canonical_record_bytes: &'a [u8],
    pub selected_code_id: SelectedCodeId,
    pub package_id: PackageId,
    pub code_hash: CodeHash,
    pub descriptor_hash: [u8; 32],
    pub descriptor: CodeDescriptorView<'a>,
    pub is_deprecated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodePackageView<'a> {
    pub canonical_record_bytes: &'a [u8],
    pub package_id: PackageId,
    pub first_code_hash: CodeHash,
    pub owner_pubkey: Option<[u8; 32]>,
    pub default_selected_code_id: SelectedCodeId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct RegistryKey {
    pub map_id: u8,
    pub logical_key: [u8; 32],
}

/// The block that wrote a stamped value: a package record, a package default,
/// a selection deprecation flag or an ABI index (`code-library.md`,
/// `CodeRegistryStampRecord`); ordered by `block_seq_no`, then `thread_id`
/// bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct CodeRegistryStamp {
    pub block_seq_no: u32,
    pub thread_id: ThreadId,
}

/// The zero stamp, `block_seq_no` 0 and an all-zero `thread_id`: that of an
/// absent stamp entry and of the zerostate, which writes no stamp entry.
const ZERO_STAMP: CodeRegistryStamp = CodeRegistryStamp { block_seq_no: 0, thread_id: [0; 34] };

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
#[repr(u8)]
pub enum CodeRegistryOperationTag {
    PackageCreate = 0x01,
    PackageSetDefault = 0x02,
    SelectionCreate = 0x03,
    SelectionSetDeprecated = 0x04,
    SelectionUsageDelta = 0x05,
    BlobUsageDelta = 0x06,
    AbiIndexCreate = 0x07,
    CodeBlobPut = 0x08,
}

/// Producer-local, non-canonical usage operation retained beside its validated
/// deploy or upgrade plan until the block pipeline builds the one registry
/// delta encoding.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CodeRegistryOperationIntent {
    pub operation_tag: CodeRegistryOperationTag,
    pub logical_key: [u8; 32],
    pub active_delta: i64,
    pub frozen_delta: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodeRegistryReadRequest<'a> {
    pub previous_root: [u8; 32],
    pub config_hash: [u8; 32],
    pub keys: &'a [RegistryKey],
}

/// Raw proof response. An owned source keeps backend-local allocations alive;
/// a borrowed source must itself outlive this batch. Neither form is trusted
/// until validation checks the exact requested keys and disclosed node hashes.
/// A validated snapshot borrows the batch, even when its source is owned.
pub struct CodeRegistryStorageBatch<'a> {
    previous_root: [u8; 32],
    config_hash: [u8; 32],
    requested_keys: Cow<'a, [RegistryKey]>,
    returned_node_hashes: Cow<'a, [[u8; 32]]>,
    node_source: RegistryNodeSource<'a>,
    retained_state: Option<CodeRegistryState>,
}

enum RegistryNodeSource<'a> {
    Borrowed(&'a (dyn MultiMapNodeSource + Sync)),
    Owned(Box<dyn MultiMapNodeSource + Send + Sync + 'a>),
}

impl RegistryNodeSource<'_> {
    fn as_source(&self) -> &(dyn MultiMapNodeSource + Sync) {
        match self {
            Self::Borrowed(source) => *source,
            Self::Owned(source) => source.as_ref(),
        }
    }
}

impl<'a>
    From<(
        [u8; 32],
        [u8; 32],
        &'a [RegistryKey],
        &'a [[u8; 32]],
        &'a (dyn MultiMapNodeSource + Sync),
    )> for CodeRegistryStorageBatch<'a>
{
    fn from(
        (previous_root, config_hash, requested_keys, returned_node_hashes, node_source): (
            [u8; 32],
            [u8; 32],
            &'a [RegistryKey],
            &'a [[u8; 32]],
            &'a (dyn MultiMapNodeSource + Sync),
        ),
    ) -> Self {
        Self {
            previous_root,
            config_hash,
            requested_keys: Cow::Borrowed(requested_keys),
            returned_node_hashes: Cow::Borrowed(returned_node_hashes),
            node_source: RegistryNodeSource::Borrowed(node_source),
            retained_state: None,
        }
    }
}

impl<'a>
    From<(
        [u8; 32],
        [u8; 32],
        Vec<RegistryKey>,
        Vec<[u8; 32]>,
        Box<dyn MultiMapNodeSource + Send + Sync + 'a>,
    )> for CodeRegistryStorageBatch<'a>
{
    fn from(
        (previous_root, config_hash, requested_keys, returned_node_hashes, node_source): (
            [u8; 32],
            [u8; 32],
            Vec<RegistryKey>,
            Vec<[u8; 32]>,
            Box<dyn MultiMapNodeSource + Send + Sync + 'a>,
        ),
    ) -> Self {
        Self {
            previous_root,
            config_hash,
            requested_keys: Cow::Owned(requested_keys),
            returned_node_hashes: Cow::Owned(returned_node_hashes),
            node_source: RegistryNodeSource::Owned(node_source),
            retained_state: None,
        }
    }
}

pub struct CodeRegistrySnapshot<'a> {
    previous_root: [u8; 32],
    config_hash: [u8; 32],
    requested_keys: Vec<RegistryKey>,
    node_source: &'a (dyn MultiMapNodeSource + Sync),
    retained_state: Option<CodeRegistryState>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodeBlobReadRequest<'a> {
    pub code_hashes: &'a [CodeHash],
}

#[derive(Debug)]
pub struct CodeBlobReadBatch<'a> {
    blobs: CodeBlobs<'a>,
}

#[derive(Debug)]
enum CodeBlobs<'a> {
    Borrowed(&'a [(CodeHash, &'a [u8])]),
    Owned(Vec<(CodeHash, Vec<u8>)>),
}

impl<'a> From<&'a [(CodeHash, &'a [u8])]> for CodeBlobReadBatch<'a> {
    fn from(blobs: &'a [(CodeHash, &'a [u8])]) -> Self {
        Self { blobs: CodeBlobs::Borrowed(blobs) }
    }
}

impl From<Vec<(CodeHash, Vec<u8>)>> for CodeBlobReadBatch<'static> {
    fn from(blobs: Vec<(CodeHash, Vec<u8>)>) -> Self {
        Self { blobs: CodeBlobs::Owned(blobs) }
    }
}

impl CodeBlobs<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Borrowed(blobs) => blobs.len(),
            Self::Owned(blobs) => blobs.len(),
        }
    }

    fn get(&self, index: usize) -> Option<(&CodeHash, &[u8])> {
        match self {
            Self::Borrowed(blobs) => blobs.get(index).map(|(hash, bytes)| (hash, *bytes)),
            Self::Owned(blobs) => blobs.get(index).map(|(hash, bytes)| (hash, bytes.as_slice())),
        }
    }

    fn lookup(&self, code_hash: CodeHash) -> Option<&[u8]> {
        let index = match self {
            Self::Borrowed(blobs) => blobs.binary_search_by_key(&code_hash, |(hash, _)| *hash),
            Self::Owned(blobs) => blobs.binary_search_by_key(&code_hash, |(hash, _)| *hash),
        }
        .ok()?;
        self.get(index).map(|(_, bytes)| bytes)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VerifiedCodeBlobBatch<'a> {
    blobs: &'a CodeBlobs<'a>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PackageCreate {
    package_id: PackageId,
    first_code_hash: CodeHash,
    owner_pubkey: Option<[u8; 32]>,
    default_selected_code_id: SelectedCodeId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PackageSetDefault {
    package_id: PackageId,
    default_selected_code_id: SelectedCodeId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SelectionSetDeprecated {
    selected_code_id: SelectedCodeId,
    is_deprecated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SelectionCreate<'a> {
    selected_code_id: SelectedCodeId,
    package_id: PackageId,
    code_hash: CodeHash,
    descriptor_hash: [u8; 32],
    descriptor_bytes: &'a [u8],
    is_deprecated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct UsageDelta {
    logical_key: [u8; 32],
    active_delta: i64,
    frozen_delta: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AbiIndexCreate<'a> {
    selected_code_id: SelectedCodeId,
    abi_hash: [u8; 32],
    state_schema_id: [u8; 32],
    abi_bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CodeBlobPut<'a> {
    code_hash: CodeHash,
    wasm_bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CodeRegistryUpdate<'a> {
    PackageCreate(PackageCreate),
    PackageSetDefault(PackageSetDefault),
    SelectionCreate(SelectionCreate<'a>),
    SelectionSetDeprecated(SelectionSetDeprecated),
    SelectionUsageDelta(UsageDelta),
    BlobUsageDelta(UsageDelta),
    AbiIndexCreate(AbiIndexCreate<'a>),
    CodeBlobPut(CodeBlobPut<'a>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodeRegistryDelta<'a> {
    canonical_bytes: &'a [u8],
    updates: Vec<CodeRegistryUpdate<'a>>,
    delta_digest: [u8; 32],
    config_hash: [u8; 32],
    payload_sizes: CheckedPayloadSizes,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CheckedPayloadSizes {
    descriptor: usize,
    selection_record: usize,
    abi: usize,
    code: usize,
}

impl CheckedPayloadSizes {
    fn observe(&mut self, update: &CodeRegistryUpdate<'_>) {
        match update {
            CodeRegistryUpdate::SelectionCreate(selection) => {
                self.descriptor = self.descriptor.max(selection.descriptor_bytes.len());
                self.selection_record =
                    self.selection_record.max(129 + selection.descriptor_bytes.len());
            }
            CodeRegistryUpdate::AbiIndexCreate(abi) => self.abi = self.abi.max(abi.abi_bytes.len()),
            CodeRegistryUpdate::CodeBlobPut(code) => {
                self.code = self.code.max(code.wasm_bytes.len())
            }
            _ => {}
        }
    }

    fn fits(self, config: &AvmExecutionConfig) -> bool {
        let limits = &config.code_admission;
        usize::try_from(limits.max_code_descriptor_size).is_ok_and(|limit| self.descriptor <= limit)
            && usize::try_from(limits.max_code_selection_record_size)
                .is_ok_and(|limit| self.selection_record <= limit)
            && usize::try_from(limits.max_abi_bytes).is_ok_and(|limit| self.abi <= limit)
            && usize::try_from(limits.max_code_size).is_ok_and(|limit| self.code <= limit)
    }
}

/// Borrows the original checked encoding under its exact configuration binding.
/// Limits are checked directly because ConfigSnapshot fields remain public.
pub fn borrow_code_registry_delta<'a>(
    delta: &CodeRegistryDelta<'a>,
    config: &ConfigSnapshot,
) -> Result<(u32, &'a [u8]), CodeRegistryError> {
    if delta.config_hash != config.config_hash || !delta.payload_sizes.fits(&config.config) {
        return Err(CodeRegistryError::InvalidDeltaEncoding);
    }
    let count =
        u32::try_from(delta.updates.len()).map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
    Ok((count, delta.canonical_bytes))
}

impl AsRef<[u8]> for CodeRegistryDelta<'_> {
    fn as_ref(&self) -> &[u8] {
        self.canonical_bytes
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RegistryLeafUpdate {
    key: RegistryKey,
    expected_value: Option<Vec<u8>>,
    /// `None` removes the record: a merge that takes a first publication
    /// removes the ABI index of the record that it replaces.
    next_value: Option<Arc<Vec<u8>>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CodeBlobWrite {
    code_hash: CodeHash,
    wasm_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AbiBlobWrite {
    abi_hash: [u8; 32],
    abi_bytes: Vec<u8>,
}

pub struct CodeRegistryUpdatePlan<'a> {
    previous_root: [u8; 32],
    config_hash: [u8; 32],
    delta_bytes: Vec<u8>,
    pub delta_digest: [u8; 32],
    pub plan_digest: [u8; 32],
    root_after: [u8; 32],
    registry_updates: Vec<RegistryLeafUpdate>,
    code_blob_writes: Vec<CodeBlobWrite>,
    abi_blob_writes: Vec<AbiBlobWrite>,
    node_source: &'a (dyn MultiMapNodeSource + Sync),
    retained_state: Option<CodeRegistryState>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeRegistryError {
    UnknownSelection,
    CorruptRegistry,
    CodeBytesUnavailable,
    InvalidPreimage,
    RefcountUnderflow,
    RefcountOverflow,
    InvalidDeltaEncoding,
    UnsortedUpdate,
    DuplicateUpdate,
    UnexpectedRecord,
    MissingRecord,
    ContentHashMismatch,
    DeltaDigestMismatch,
    PlanDigestMismatch,
    RootMismatch,
    StorageError,
}

pub fn parse_code_registry_delta<'a>(
    bytes: &'a [u8],
    item_count: u32,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryDelta<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.parse_code_registry_delta";
    record_boundary(FUNCTION, None);
    let result = parse_code_registry_delta_inner(bytes, item_count, config);
    record_result(FUNCTION, &result, None);
    result
}

pub fn validate_code_registry_read<'a>(
    request: &CodeRegistryReadRequest<'_>,
    batch: &'a CodeRegistryStorageBatch<'_>,
) -> Result<CodeRegistrySnapshot<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.validate_code_registry_read";
    record_boundary(FUNCTION, None);
    let result = validate_code_registry_read_inner(request, batch);
    record_result(FUNCTION, &result, None);
    result
}

pub fn validate_code_blob_read<'a>(
    request: &CodeBlobReadRequest<'_>,
    batch: &'a CodeBlobReadBatch<'a>,
) -> Result<VerifiedCodeBlobBatch<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.validate_code_blob_read";
    record_boundary(FUNCTION, None);
    let result = validate_code_blob_read_inner(request, batch);
    let code_hash = request.code_hashes.first().copied();
    record_result(FUNCTION, &result, code_hash);
    result
}

pub fn required_package_ids_for_selections(
    snapshot: &CodeRegistrySnapshot<'_>,
    selected_code_ids: &[SelectedCodeId],
) -> Result<Vec<PackageId>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.required_package_ids_for_selections";
    record_boundary(FUNCTION, None);
    let result = required_package_ids_for_selections_inner(snapshot, selected_code_ids);
    record_result(FUNCTION, &result, None);
    result
}

pub fn required_default_selection_ids_for_packages(
    snapshot: &CodeRegistrySnapshot<'_>,
    package_ids: &[PackageId],
) -> Result<Vec<SelectedCodeId>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.required_default_selection_ids_for_packages";
    record_boundary(FUNCTION, None);
    let result = required_default_selection_ids_for_packages_inner(snapshot, package_ids);
    record_result(FUNCTION, &result, None);
    result
}

pub fn lookup_verified_code_blob<'a>(
    batch: &VerifiedCodeBlobBatch<'a>,
    code_hash: CodeHash,
) -> Result<&'a [u8], CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.lookup_verified_code_blob";
    record_boundary(FUNCTION, Some(code_hash));
    let result = batch.blobs.lookup(code_hash).ok_or(CodeRegistryError::CodeBytesUnavailable);
    record_result(FUNCTION, &result, Some(code_hash));
    result
}

pub fn resolve_selection<'a>(
    id: SelectedCodeId,
    snapshot: &'a CodeRegistrySnapshot<'_>,
) -> Result<CodeSelectionView<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.resolve_selection";
    record_boundary(FUNCTION, None);
    let result = resolve_selection_inner(id, snapshot);
    record_result(FUNCTION, &result, None);
    result
}

pub fn resolve_package<'a>(
    id: PackageId,
    snapshot: &'a CodeRegistrySnapshot<'_>,
) -> Result<CodePackageView<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.resolve_package";
    record_boundary(FUNCTION, None);
    let result = resolve_package_inner(id, snapshot);
    record_result(FUNCTION, &result, None);
    result
}

/// The create stamp of package `id`: the stamp of the block whose
/// publication created the package record, from its stamp entry in map `0x08`
/// (`code-library.md`, `CodeRegistryStampRecord`), or the zero stamp without
/// one. The package owner authority rule reads it (`code-library.md`
/// "Package ownership and version policy"). The snapshot must have requested
/// the key, else `MissingRecord`.
pub fn resolve_package_create_stamp(
    id: PackageId,
    snapshot: &CodeRegistrySnapshot<'_>,
) -> Result<CodeRegistryStamp, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.resolve_package_create_stamp";
    record_boundary(FUNCTION, None);
    let key = RegistryKey { map_id: PACKAGE_CREATE_STAMP_MAP_ID, logical_key: id };
    let result = requested_value(snapshot, key).and_then(read_stamp);
    record_result(FUNCTION, &result, None);
    result
}

/// Whether the Code Library commits the raw code blob `code_hash`: its
/// `CodeBlobUsageRecord` exists (`code-library.md`). The snapshot must have
/// requested that record.
pub fn is_code_blob_committed(
    code_hash: CodeHash,
    snapshot: &CodeRegistrySnapshot<'_>,
) -> Result<bool, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.is_code_blob_committed";
    record_boundary(FUNCTION, Some(code_hash));
    let key = RegistryKey { map_id: BLOB_USAGE_MAP_ID, logical_key: code_hash };
    let result = code_usage(snapshot, key).map(|count| count.is_some());
    record_result(FUNCTION, &result, Some(code_hash));
    result
}

/// The `CodeDescriptor` of a selection that a code deploy publishes, by the
/// rules that its publication applies. The three-phase code deploy validates the
/// code against it before the Code Library holds the selection
/// (`avm-contracts.md` "Three-Phase Code Deploy").
pub fn parse_code_descriptor<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<CodeDescriptorView<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.parse_code_descriptor";
    record_boundary(FUNCTION, None);
    let result = parse_descriptor(bytes, config);
    record_result(FUNCTION, &result, None);
    result
}

/// Live account count for a requested selection or blob usage record.
pub fn code_usage(
    snapshot: &CodeRegistrySnapshot<'_>,
    key: RegistryKey,
) -> Result<Option<u64>, CodeRegistryError> {
    if !matches!(key.map_id, SELECTION_USAGE_MAP_ID | BLOB_USAGE_MAP_ID) {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    requested_value(snapshot, key)?.map(|record| usage_count(key.logical_key, record)).transpose()
}

/// The plan of `delta` over `snapshot`. Unless `stamp` is the zero stamp, it
/// writes `stamp`, the stamp of the delta's block, as the stamp entry of every
/// package create, owner update and ABI index of `delta`; the stamp keys of
/// those updates must be in the snapshot.
pub fn apply_code_registry_delta<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    code_blobs: &VerifiedCodeBlobBatch<'_>,
    stamp: CodeRegistryStamp,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.apply_code_registry_delta";
    record_boundary(FUNCTION, None);
    let result = apply_code_registry_delta_inner(delta, snapshot, code_blobs, stamp, config);
    record_result(FUNCTION, &result, None);
    result
}

pub fn commit_code_registry(
    plan: &CodeRegistryUpdatePlan<'_>,
) -> Result<[u8; 32], CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.commit_code_registry";
    record_boundary(FUNCTION, None);
    let result = commit_code_registry_inner(plan);
    record_result(FUNCTION, &result, None);
    result
}

fn parse_code_registry_delta_inner<'a>(
    bytes: &'a [u8],
    item_count: u32,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryDelta<'a>, CodeRegistryError> {
    #[cfg(test)]
    DELTA_PARSE_CALLS.set(DELTA_PARSE_CALLS.get() + 1);
    validate_delta_structure(bytes, item_count, &config.config)?;
    let update_count = read_u32(bytes, 0)?;
    let capacity =
        usize::try_from(update_count).map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
    let mut updates = Vec::with_capacity(capacity);
    let mut payload_sizes = CheckedPayloadSizes::default();
    let mut offset = 4usize;
    for _ in 0..update_count {
        let (tag, logical_key, payload, next_offset) = read_update(bytes, offset)?;
        let update = parse_update(tag, logical_key, payload)?;
        payload_sizes.observe(&update);
        updates.push(update);
        offset = next_offset;
    }
    if offset != bytes.len() {
        return Err(CodeRegistryError::InvalidDeltaEncoding);
    }
    Ok(CodeRegistryDelta {
        canonical_bytes: bytes,
        updates,
        delta_digest: hash_domain(HashDomain::CodeRegistryDelta, bytes),
        config_hash: config.config_hash,
        payload_sizes,
    })
}

fn validate_delta_structure(
    bytes: &[u8],
    item_count: u32,
    config: &AvmExecutionConfig,
) -> Result<(), CodeRegistryError> {
    let update_count = read_u32(bytes, 0)?;
    if update_count != item_count {
        return Err(CodeRegistryError::InvalidDeltaEncoding);
    }

    let mut offset = 4usize;
    for _ in 0..update_count {
        let (tag, _, payload, next_offset) = read_update(bytes, offset)?;
        validate_payload(tag, payload, config)?;
        offset = next_offset;
    }
    if offset != bytes.len() {
        return Err(CodeRegistryError::InvalidDeltaEncoding);
    }

    let mut ranges: [Option<UpdateRange>; 8] = [None; 8];
    let mut previous: Option<(u8, [u8; 32])> = None;
    offset = 4;
    for _ in 0..update_count {
        let update_offset = offset;
        let (tag, logical_key, _, next_offset) = read_update(bytes, offset)?;
        let current = (tag as u8, logical_key);
        if let Some(previous) = previous {
            match previous.cmp(&current) {
                Ordering::Less => {}
                Ordering::Equal => return Err(CodeRegistryError::DuplicateUpdate),
                Ordering::Greater => return Err(CodeRegistryError::UnsortedUpdate),
            }
        }
        previous = Some(current);
        let range = &mut ranges[usize::from(tag as u8 - 1)];
        match range {
            Some(range) => range.end = next_offset,
            None => {
                *range = Some(UpdateRange { start: update_offset, end: next_offset });
            }
        }
        offset = next_offset;
    }
    validate_projected_key_uniqueness(bytes, &ranges)
}

fn validate_projected_key_uniqueness(
    bytes: &[u8],
    ranges: &[Option<UpdateRange>; 8],
) -> Result<(), CodeRegistryError> {
    validate_cross_tag_key_uniqueness(bytes, ranges[0], ranges[1])?;
    validate_cross_tag_key_uniqueness(bytes, ranges[2], ranges[3])
}

#[derive(Clone, Copy)]
struct UpdateRange {
    start: usize,
    end: usize,
}

fn validate_cross_tag_key_uniqueness(
    bytes: &[u8],
    left: Option<UpdateRange>,
    right: Option<UpdateRange>,
) -> Result<(), CodeRegistryError> {
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(());
    };
    let mut left_offset = left.start;
    let mut right_offset = right.start;
    while left_offset < left.end && right_offset < right.end {
        let (_, left_key, _, left_next) = read_update(bytes, left_offset)?;
        let (_, right_key, _, right_next) = read_update(bytes, right_offset)?;
        match left_key.cmp(&right_key) {
            Ordering::Less => left_offset = left_next,
            Ordering::Equal => return Err(CodeRegistryError::DuplicateUpdate),
            Ordering::Greater => right_offset = right_next,
        }
    }
    Ok(())
}

fn read_update(
    bytes: &[u8],
    offset: usize,
) -> Result<(CodeRegistryOperationTag, [u8; 32], &[u8], usize), CodeRegistryError> {
    let tag_byte = *bytes.get(offset).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    let tag = operation_tag(tag_byte)?;
    let key_offset = offset.checked_add(1).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    let logical_key = read_array::<32>(bytes, key_offset)?;
    let length_offset =
        key_offset.checked_add(32).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    let payload_len = usize::try_from(read_u32(bytes, length_offset)?)
        .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
    let payload_offset =
        length_offset.checked_add(4).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    let next_offset =
        payload_offset.checked_add(payload_len).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    let payload =
        bytes.get(payload_offset..next_offset).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    Ok((tag, logical_key, payload, next_offset))
}

fn validate_payload(
    tag: CodeRegistryOperationTag,
    payload: &[u8],
    config: &AvmExecutionConfig,
) -> Result<(), CodeRegistryError> {
    match tag {
        CodeRegistryOperationTag::PackageCreate => {
            let owner_present = *payload.get(32).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            let expected_len = match owner_present {
                0 => 65,
                1 => 97,
                _ => return Err(CodeRegistryError::InvalidDeltaEncoding),
            };
            require_exact_len(payload, expected_len)
        }
        CodeRegistryOperationTag::PackageSetDefault => require_exact_len(payload, 32),
        CodeRegistryOperationTag::SelectionCreate => {
            if payload.len() < 101 {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            let descriptor_len = usize::try_from(read_u32(payload, 96)?)
                .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
            if descriptor_len
                > usize::try_from(config.code_admission.max_code_descriptor_size)
                    .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?
            {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            let expected_len = 101usize
                .checked_add(descriptor_len)
                .ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            require_exact_len(payload, expected_len)?;
            require_bool(*payload.last().ok_or(CodeRegistryError::InvalidDeltaEncoding)?)?;
            let record_len = 129usize
                .checked_add(descriptor_len)
                .ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            if record_len
                > usize::try_from(config.code_admission.max_code_selection_record_size)
                    .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?
            {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            Ok(())
        }
        CodeRegistryOperationTag::SelectionSetDeprecated => {
            require_exact_len(payload, 1)?;
            require_bool(payload[0])
        }
        CodeRegistryOperationTag::SelectionUsageDelta
        | CodeRegistryOperationTag::BlobUsageDelta => require_exact_len(payload, 16),
        CodeRegistryOperationTag::AbiIndexCreate => {
            if payload.len() < 68 {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            let abi_len = usize::try_from(read_u32(payload, 64)?)
                .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
            if abi_len
                > usize::try_from(config.code_admission.max_abi_bytes)
                    .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?
            {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            let expected_len =
                68usize.checked_add(abi_len).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            require_exact_len(payload, expected_len)
        }
        CodeRegistryOperationTag::CodeBlobPut => {
            if payload.len() < 4 {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            let code_len = usize::try_from(read_u32(payload, 0)?)
                .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
            if code_len
                > usize::try_from(config.code_admission.max_code_size)
                    .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?
            {
                return Err(CodeRegistryError::InvalidDeltaEncoding);
            }
            let expected_len =
                4usize.checked_add(code_len).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            require_exact_len(payload, expected_len)
        }
    }
}

fn parse_update<'a>(
    tag: CodeRegistryOperationTag,
    logical_key: [u8; 32],
    payload: &'a [u8],
) -> Result<CodeRegistryUpdate<'a>, CodeRegistryError> {
    match tag {
        CodeRegistryOperationTag::PackageCreate => {
            let first_code_hash = read_array::<32>(payload, 0)?;
            let owner_present = payload[32];
            let (owner_pubkey, default_offset) = if owner_present == 0 {
                (None, 33)
            } else {
                (Some(read_array::<32>(payload, 33)?), 65)
            };
            Ok(CodeRegistryUpdate::PackageCreate(PackageCreate {
                package_id: logical_key,
                first_code_hash,
                owner_pubkey,
                default_selected_code_id: read_array::<32>(payload, default_offset)?,
            }))
        }
        CodeRegistryOperationTag::PackageSetDefault => {
            Ok(CodeRegistryUpdate::PackageSetDefault(PackageSetDefault {
                package_id: logical_key,
                default_selected_code_id: read_array::<32>(payload, 0)?,
            }))
        }
        CodeRegistryOperationTag::SelectionCreate => {
            let descriptor_len = usize::try_from(read_u32(payload, 96)?)
                .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
            let descriptor_end = 100usize
                .checked_add(descriptor_len)
                .ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            let descriptor_bytes =
                payload.get(100..descriptor_end).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            Ok(CodeRegistryUpdate::SelectionCreate(SelectionCreate {
                selected_code_id: logical_key,
                package_id: read_array::<32>(payload, 0)?,
                code_hash: read_array::<32>(payload, 32)?,
                descriptor_hash: read_array::<32>(payload, 64)?,
                descriptor_bytes,
                is_deprecated: payload[descriptor_end] == 1,
            }))
        }
        CodeRegistryOperationTag::SelectionSetDeprecated => {
            Ok(CodeRegistryUpdate::SelectionSetDeprecated(SelectionSetDeprecated {
                selected_code_id: logical_key,
                is_deprecated: payload[0] == 1,
            }))
        }
        CodeRegistryOperationTag::SelectionUsageDelta => {
            Ok(CodeRegistryUpdate::SelectionUsageDelta(UsageDelta {
                logical_key,
                active_delta: read_i64(payload, 0)?,
                frozen_delta: read_i64(payload, 8)?,
            }))
        }
        CodeRegistryOperationTag::BlobUsageDelta => {
            Ok(CodeRegistryUpdate::BlobUsageDelta(UsageDelta {
                logical_key,
                active_delta: read_i64(payload, 0)?,
                frozen_delta: read_i64(payload, 8)?,
            }))
        }
        CodeRegistryOperationTag::AbiIndexCreate => {
            let abi_len = usize::try_from(read_u32(payload, 64)?)
                .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
            let abi_end =
                68usize.checked_add(abi_len).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            Ok(CodeRegistryUpdate::AbiIndexCreate(AbiIndexCreate {
                selected_code_id: logical_key,
                abi_hash: read_array::<32>(payload, 0)?,
                state_schema_id: read_array::<32>(payload, 32)?,
                abi_bytes: payload
                    .get(68..abi_end)
                    .ok_or(CodeRegistryError::InvalidDeltaEncoding)?,
            }))
        }
        CodeRegistryOperationTag::CodeBlobPut => {
            let code_len = usize::try_from(read_u32(payload, 0)?)
                .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)?;
            let code_end =
                4usize.checked_add(code_len).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
            Ok(CodeRegistryUpdate::CodeBlobPut(CodeBlobPut {
                code_hash: logical_key,
                wasm_bytes: payload
                    .get(4..code_end)
                    .ok_or(CodeRegistryError::InvalidDeltaEncoding)?,
            }))
        }
    }
}

fn validate_code_registry_read_inner<'a>(
    request: &CodeRegistryReadRequest<'_>,
    batch: &'a CodeRegistryStorageBatch<'_>,
) -> Result<CodeRegistrySnapshot<'a>, CodeRegistryError> {
    if batch.previous_root != request.previous_root || batch.config_hash != request.config_hash {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    validate_registry_keys(request.keys)?;
    if batch.requested_keys.as_ref() != request.keys {
        return Err(if batch.requested_keys.len() < request.keys.len() {
            CodeRegistryError::MissingRecord
        } else {
            CodeRegistryError::UnexpectedRecord
        });
    }

    let snapshot = CodeRegistrySnapshot {
        previous_root: request.previous_root,
        config_hash: request.config_hash,
        requested_keys: request.keys.to_vec(),
        node_source: batch.node_source.as_source(),
        retained_state: batch.retained_state.clone(),
    };
    let empty_root = empty_registry_root()?;
    if request.previous_root != empty_root {
        let mut visited_node_hashes = Vec::new();
        for key in request.keys {
            verified_registry_value_collect(&snapshot, *key, Some(&mut visited_node_hashes))?;
        }
        visited_node_hashes.sort_unstable();
        visited_node_hashes.dedup();
        if !batch.returned_node_hashes.windows(2).all(|pair| pair[0] < pair[1]) {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
        if visited_node_hashes != batch.returned_node_hashes.as_ref() {
            return Err(
                if visited_node_hashes
                    .iter()
                    .any(|hash| batch.returned_node_hashes.binary_search(hash).is_err())
                {
                    CodeRegistryError::MissingRecord
                } else {
                    CodeRegistryError::UnexpectedRecord
                },
            );
        }
    } else if !batch.returned_node_hashes.is_empty() {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    Ok(snapshot)
}

fn resolve_selection_inner<'a>(
    id: SelectedCodeId,
    snapshot: &'a CodeRegistrySnapshot<'_>,
) -> Result<CodeSelectionView<'a>, CodeRegistryError> {
    let selection_key = RegistryKey { map_id: SELECTION_MAP_ID, logical_key: id };
    if snapshot.requested_keys.binary_search(&selection_key).is_err() {
        return Err(CodeRegistryError::MissingRecord);
    }
    if snapshot.previous_root == empty_registry_root()? {
        return Err(CodeRegistryError::UnknownSelection);
    }
    let record = verified_registry_value(snapshot, selection_key)?
        .ok_or(CodeRegistryError::UnknownSelection)?;
    if record.len() < 195 || read_array::<32>(record, 0)? != id {
        return Err(CodeRegistryError::CorruptRegistry);
    }

    let package_id = read_array::<32>(record, 32)?;
    let package_key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: package_id };
    if snapshot.requested_keys.binary_search(&package_key).is_err() {
        return Err(CodeRegistryError::MissingRecord);
    }
    let package = verified_registry_value(snapshot, package_key)?
        .ok_or(CodeRegistryError::CorruptRegistry)?;
    validate_package_record(package_id, package)?;

    let code_hash = read_array::<32>(record, 64)?;
    let descriptor_hash = read_array::<32>(record, 96)?;
    let (descriptor, is_deprecated) =
        validate_selection_record_binding(id, package_id, code_hash, descriptor_hash, record)
            .map_err(|_| CodeRegistryError::CorruptRegistry)?;

    Ok(CodeSelectionView {
        canonical_record_bytes: record,
        selected_code_id: id,
        package_id,
        code_hash,
        descriptor_hash,
        descriptor,
        is_deprecated,
    })
}

fn validate_selection_record_binding<'a>(
    selected_code_id: SelectedCodeId,
    package_id: PackageId,
    code_hash: CodeHash,
    descriptor_hash: [u8; 32],
    record: &'a [u8],
) -> Result<(CodeDescriptorView<'a>, bool), CodeRegistryError> {
    let mut selection_preimage = [0_u8; 96];
    selection_preimage[..32].copy_from_slice(&package_id);
    selection_preimage[32..64].copy_from_slice(&code_hash);
    selection_preimage[64..].copy_from_slice(&descriptor_hash);
    if hash_domain(HashDomain::CodeSelection, &selection_preimage) != selected_code_id {
        return Err(CodeRegistryError::InvalidPreimage);
    }
    let deprecated = *record.last().ok_or(CodeRegistryError::CorruptRegistry)?;
    let is_deprecated = match deprecated {
        0 => false,
        1 => true,
        _ => return Err(CodeRegistryError::CorruptRegistry),
    };
    let descriptor_bytes =
        record.get(128..record.len() - 1).ok_or(CodeRegistryError::CorruptRegistry)?;
    if blake3_digest(descriptor_bytes) != descriptor_hash {
        return Err(CodeRegistryError::ContentHashMismatch);
    }
    let descriptor = parse_descriptor_canonical(descriptor_bytes)?;
    Ok((descriptor, is_deprecated))
}

fn resolve_package_inner<'a>(
    id: PackageId,
    snapshot: &'a CodeRegistrySnapshot<'_>,
) -> Result<CodePackageView<'a>, CodeRegistryError> {
    let key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: id };
    if snapshot.requested_keys.binary_search(&key).is_err() {
        return Err(CodeRegistryError::MissingRecord);
    }
    if snapshot.previous_root == empty_registry_root()? {
        return Err(CodeRegistryError::MissingRecord);
    }
    let record = verified_registry_value(snapshot, key)?.ok_or(CodeRegistryError::MissingRecord)?;
    validate_package_record(id, record)?;
    let owner_present = record[64];
    let (owner_pubkey, default_offset) = match owner_present {
        0 => (None, 65),
        1 => (Some(read_array::<32>(record, 65)?), 97),
        _ => return Err(CodeRegistryError::CorruptRegistry),
    };
    let default_selected_code_id = read_array::<32>(record, default_offset)?;
    let default_selection = resolve_selection_inner(default_selected_code_id, snapshot)?;
    if default_selection.package_id != id {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    Ok(CodePackageView {
        canonical_record_bytes: record,
        package_id: id,
        first_code_hash: read_array::<32>(record, 32)?,
        owner_pubkey,
        default_selected_code_id,
    })
}

fn validate_package_record(
    expected_package_id: PackageId,
    record: &[u8],
) -> Result<(), CodeRegistryError> {
    if read_array::<32>(record, 0)? != expected_package_id {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    let owner_present = *record.get(64).ok_or(CodeRegistryError::CorruptRegistry)?;
    let expected_len = match owner_present {
        0 => 97,
        1 => 129,
        _ => return Err(CodeRegistryError::CorruptRegistry),
    };
    require_exact_len(record, expected_len).map_err(|_| CodeRegistryError::CorruptRegistry)
}

fn verified_registry_value<'a>(
    snapshot: &'a CodeRegistrySnapshot<'_>,
    key: RegistryKey,
) -> Result<Option<&'a [u8]>, CodeRegistryError> {
    verified_registry_value_collect(snapshot, key, None)
}

fn verified_registry_value_collect<'a>(
    snapshot: &'a CodeRegistrySnapshot<'_>,
    key: RegistryKey,
    mut visited_node_hashes: Option<&mut Vec<[u8; 32]>>,
) -> Result<Option<&'a [u8]>, CodeRegistryError> {
    let encoded_key = encode_registry_key(key);
    let mut requested_hash = snapshot.previous_root;
    let mut value = None;

    let mut depth = 0;
    while depth <= CODE_REGISTRY_KEY_LEN * 2 {
        if let Some(hashes) = visited_node_hashes.as_deref_mut() {
            hashes.push(requested_hash);
        }
        let node = snapshot
            .node_source
            .load_node(requested_hash)
            .ok_or(CodeRegistryError::StorageError)?;
        match node {
            MultiMapNodeView::Path { start_depth, end_depth, packed_path, child_hash } => {
                if start_depth != depth
                    || start_depth >= end_depth
                    || end_depth > CODE_REGISTRY_KEY_LEN * 2
                    || packed_path.len() != usize::from((end_depth - start_depth).div_ceil(2))
                {
                    return Err(CodeRegistryError::CorruptRegistry);
                }
                let matches = (start_depth..end_depth).all(|at| {
                    let offset = at - start_depth;
                    let byte = packed_path[usize::from(offset / 2)];
                    let nibble = if offset & 1 == 0 { byte >> 4 } else { byte & 15 };
                    registry_key_nibble(&encoded_key, at) == nibble
                });
                requested_hash = child_hash;
                depth = end_depth;
                if !matches {
                    // The canonical owner also authenticates the core behind a
                    // divergent path when proving absence.
                    if let Some(hashes) = visited_node_hashes.as_deref_mut() {
                        hashes.push(child_hash);
                    }
                    break;
                }
            }
            MultiMapNodeView::Branch { depth: actual_depth, child_bitmap, child_hashes } => {
                if actual_depth != depth
                    || depth == CODE_REGISTRY_KEY_LEN * 2
                    || child_hashes.len() != child_bitmap.count_ones() as usize
                {
                    return Err(CodeRegistryError::CorruptRegistry);
                }
                let nibble = registry_key_nibble(&encoded_key, depth);
                let bit = 1u16 << nibble;
                if child_bitmap & bit == 0 {
                    break;
                }
                let index = (child_bitmap & bit.wrapping_sub(1)).count_ones() as usize;
                requested_hash =
                    *child_hashes.get(index).ok_or(CodeRegistryError::CorruptRegistry)?;
                depth += 1;
            }
            MultiMapNodeView::Leaf { key: actual_key, value: actual_value } => {
                if depth != CODE_REGISTRY_KEY_LEN * 2 || actual_key != encoded_key {
                    return Err(CodeRegistryError::CorruptRegistry);
                }
                value = Some(actual_value);
                break;
            }
        }
    }

    let update = MultiMapUpdate { key: &encoded_key, value };
    let source = BorrowedNodeSource(snapshot.node_source);
    let verified_root =
        compact_multi_map_apply(snapshot.previous_root, &source, &[update], CODE_REGISTRY_KEY_LEN)
            .map_err(|_| CodeRegistryError::CorruptRegistry)?;
    if verified_root != snapshot.previous_root {
        return Err(CodeRegistryError::RootMismatch);
    }
    Ok(value)
}

fn registry_key_nibble(key: &[u8; 33], depth: u16) -> u8 {
    let byte = key[usize::from(depth / 2)];
    if depth.is_multiple_of(2) {
        byte >> 4
    } else {
        byte & 0x0f
    }
}

fn validate_code_blob_read_inner<'a>(
    request: &CodeBlobReadRequest<'_>,
    batch: &'a CodeBlobReadBatch<'a>,
) -> Result<VerifiedCodeBlobBatch<'a>, CodeRegistryError> {
    validate_hashes(request.code_hashes)?;
    if batch.blobs.len() != request.code_hashes.len() {
        return Err(if batch.blobs.len() < request.code_hashes.len() {
            CodeRegistryError::MissingRecord
        } else {
            CodeRegistryError::UnexpectedRecord
        });
    }
    for (index, requested_hash) in request.code_hashes.iter().enumerate() {
        let (returned_hash, _) =
            batch.blobs.get(index).ok_or(CodeRegistryError::UnexpectedRecord)?;
        if returned_hash != requested_hash {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
    }
    for index in 0..batch.blobs.len() {
        let (returned_hash, bytes) =
            batch.blobs.get(index).ok_or(CodeRegistryError::UnexpectedRecord)?;
        if blake3_digest(bytes) != *returned_hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
    }
    Ok(VerifiedCodeBlobBatch { blobs: &batch.blobs })
}

fn required_package_ids_for_selections_inner(
    snapshot: &CodeRegistrySnapshot<'_>,
    selected_code_ids: &[SelectedCodeId],
) -> Result<Vec<PackageId>, CodeRegistryError> {
    validate_hashes(selected_code_ids)?;
    if snapshot.requested_keys.iter().any(|key| key.map_id != SELECTION_MAP_ID) {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    let empty_root = empty_registry_root()?;
    let mut package_ids = Vec::with_capacity(selected_code_ids.len());
    for selected_code_id in selected_code_ids {
        let key = RegistryKey { map_id: SELECTION_MAP_ID, logical_key: *selected_code_id };
        if snapshot.requested_keys.binary_search(&key).is_err()
            || snapshot.previous_root == empty_root
        {
            return Err(CodeRegistryError::MissingRecord);
        }
        let record =
            verified_registry_value(snapshot, key)?.ok_or(CodeRegistryError::MissingRecord)?;
        if record.len() < 195 || read_array::<32>(record, 0)? != *selected_code_id {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        let package_id = read_array::<32>(record, 32)?;
        let code_hash = read_array::<32>(record, 64)?;
        let descriptor_hash = read_array::<32>(record, 96)?;
        validate_selection_record_binding(
            *selected_code_id,
            package_id,
            code_hash,
            descriptor_hash,
            record,
        )
        .map_err(|_| CodeRegistryError::CorruptRegistry)?;
        package_ids.push(package_id);
    }
    package_ids.sort_unstable();
    package_ids.dedup();
    Ok(package_ids)
}

/// The default selection ids of the requested packages that one verified
/// snapshot holds; a package that it proves absent contributes nothing
/// (`modules/avm-code-registry.md`).
fn required_default_selection_ids_for_packages_inner(
    snapshot: &CodeRegistrySnapshot<'_>,
    package_ids: &[PackageId],
) -> Result<Vec<SelectedCodeId>, CodeRegistryError> {
    validate_hashes(package_ids)?;
    let empty_root = empty_registry_root()?;
    let mut default_ids = Vec::with_capacity(package_ids.len());
    for package_id in package_ids {
        let key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: *package_id };
        if snapshot.requested_keys.binary_search(&key).is_err() {
            return Err(CodeRegistryError::MissingRecord);
        }
        if snapshot.previous_root == empty_root {
            continue;
        }
        let Some(record) = verified_registry_value(snapshot, key)? else { continue };
        validate_package_record(*package_id, record)?;
        // The default selection closes the package record (`code-library.md`).
        let default_offset =
            record.len().checked_sub(32).ok_or(CodeRegistryError::CorruptRegistry)?;
        default_ids.push(read_array::<32>(record, default_offset)?);
    }
    default_ids.sort_unstable();
    default_ids.dedup();
    Ok(default_ids)
}

fn apply_code_registry_delta_inner<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    code_blobs: &VerifiedCodeBlobBatch<'_>,
    stamp: CodeRegistryStamp,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    if delta.config_hash != config.config_hash || snapshot.config_hash != config.config_hash {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    if hash_domain(HashDomain::CodeRegistryDelta, delta.canonical_bytes) != delta.delta_digest {
        return Err(CodeRegistryError::DeltaDigestMismatch);
    }
    if !delta.updates.is_empty()
        && delta.updates.iter().all(|update| {
            matches!(
                update,
                CodeRegistryUpdate::SelectionUsageDelta(_)
                    | CodeRegistryUpdate::BlobUsageDelta(_)
                    | CodeRegistryUpdate::CodeBlobPut(_)
            )
        })
    {
        return apply_usage_delta_only(delta, snapshot, code_blobs, stamp);
    }
    if delta.updates.len() == 1 {
        match &delta.updates[0] {
            CodeRegistryUpdate::PackageSetDefault(update) => {
                return apply_package_set_default(delta, snapshot, update, stamp);
            }
            CodeRegistryUpdate::SelectionSetDeprecated(update) => {
                return apply_selection_set_deprecated(delta, snapshot, update, stamp);
            }
            _ => {}
        }
    }
    // The changes of several accounts, owner operations beside them, a new
    // package over a code blob that the parent Library already holds, or a
    // selection without ABI metadata.
    let single = is_single_publication(delta);
    let short = single && (creates_package_without_blob(delta) || creates_no_abi_index(delta));
    if config.config.legacy_balance_rules && short {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    if !delta.updates.is_empty() && (!single || short) {
        return apply_combined_delta(delta, snapshot, code_blobs, stamp, config);
    }
    if (4..=6).contains(&delta.updates.len())
        && delta
            .updates
            .iter()
            .any(|update| matches!(update, CodeRegistryUpdate::SelectionCreate(_)))
        && !delta
            .updates
            .iter()
            .any(|update| matches!(update, CodeRegistryUpdate::PackageCreate(_)))
    {
        return apply_existing_package_publication(delta, snapshot, code_blobs, stamp, config);
    }
    if delta.updates.len() != 6 {
        return Err(CodeRegistryError::UnexpectedRecord);
    }

    let mut package = None;
    let mut selection = None;
    let mut selection_usage = None;
    let mut blob_usage = None;
    let mut abi = None;
    let mut code_blob = None;
    for update in &delta.updates {
        match update {
            CodeRegistryUpdate::PackageCreate(value) => set_once(&mut package, value)?,
            CodeRegistryUpdate::SelectionCreate(value) => set_once(&mut selection, value)?,
            CodeRegistryUpdate::SelectionUsageDelta(value) => {
                set_once(&mut selection_usage, value)?;
            }
            CodeRegistryUpdate::BlobUsageDelta(value) => set_once(&mut blob_usage, value)?,
            CodeRegistryUpdate::AbiIndexCreate(value) => set_once(&mut abi, value)?,
            CodeRegistryUpdate::CodeBlobPut(value) => set_once(&mut code_blob, value)?,
            CodeRegistryUpdate::PackageSetDefault(_)
            | CodeRegistryUpdate::SelectionSetDeprecated(_) => {
                return Err(CodeRegistryError::UnexpectedRecord);
            }
        }
    }
    let package = package.ok_or(CodeRegistryError::MissingRecord)?;
    let selection = selection.ok_or(CodeRegistryError::MissingRecord)?;
    let selection_usage = selection_usage.ok_or(CodeRegistryError::MissingRecord)?;
    let blob_usage = blob_usage.ok_or(CodeRegistryError::MissingRecord)?;
    let abi = abi.ok_or(CodeRegistryError::MissingRecord)?;
    let code_blob = code_blob.ok_or(CodeRegistryError::MissingRecord)?;

    let rooted_keys = [
        RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: package.package_id },
        RegistryKey { map_id: SELECTION_MAP_ID, logical_key: selection.selected_code_id },
        RegistryKey { map_id: SELECTION_USAGE_MAP_ID, logical_key: selection.selected_code_id },
        RegistryKey { map_id: BLOB_USAGE_MAP_ID, logical_key: selection.code_hash },
        RegistryKey { map_id: ABI_MAP_ID, logical_key: selection.selected_code_id },
    ];
    for key in rooted_keys {
        require_absent(snapshot, key)?;
    }

    if hash_domain(HashDomain::CodePackage, &package.first_code_hash) != package.package_id {
        return Err(CodeRegistryError::InvalidPreimage);
    }
    let mut selection_preimage = [0u8; 96];
    selection_preimage[..32].copy_from_slice(&selection.package_id);
    selection_preimage[32..64].copy_from_slice(&selection.code_hash);
    selection_preimage[64..].copy_from_slice(&selection.descriptor_hash);
    if hash_domain(HashDomain::CodeSelection, &selection_preimage) != selection.selected_code_id {
        return Err(CodeRegistryError::InvalidPreimage);
    }
    let descriptor = parse_descriptor(selection.descriptor_bytes, &config.config)?;

    if package.default_selected_code_id != selection.selected_code_id
        || package.package_id != selection.package_id
        || package.first_code_hash != selection.code_hash
    {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    if blake3_digest(selection.descriptor_bytes) != selection.descriptor_hash {
        return Err(CodeRegistryError::ContentHashMismatch);
    }
    if abi.selected_code_id != selection.selected_code_id
        || abi.state_schema_id != descriptor.state_schema_id
    {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    if hash_domain(HashDomain::Abi, abi.abi_bytes) != abi.abi_hash {
        return Err(CodeRegistryError::ContentHashMismatch);
    }
    if code_blob.code_hash != selection.code_hash
        || blake3_digest(code_blob.wasm_bytes) != code_blob.code_hash
    {
        return Err(CodeRegistryError::ContentHashMismatch);
    }
    let verified_wasm = lookup_blob_without_diagnostics(code_blobs, code_blob.code_hash)
        .ok_or(CodeRegistryError::CodeBytesUnavailable)?;
    if verified_wasm != code_blob.wasm_bytes {
        return Err(CodeRegistryError::ContentHashMismatch);
    }

    let active_delta = publication_active_delta(selection, selection_usage, blob_usage)?;
    let live_account_count = next_usage_count(0, active_delta)?;

    let registry_updates = vec![
        RegistryLeafUpdate {
            key: rooted_keys[0],
            expected_value: None,
            next_value: Some(Arc::new(encode_package_record(package))),
        },
        RegistryLeafUpdate {
            key: rooted_keys[1],
            expected_value: None,
            next_value: Some(Arc::new(encode_selection_record(selection))),
        },
        RegistryLeafUpdate {
            key: rooted_keys[2],
            expected_value: None,
            next_value: Some(Arc::new(encode_usage_record(
                selection.selected_code_id,
                live_account_count,
            ))),
        },
        RegistryLeafUpdate {
            key: rooted_keys[3],
            expected_value: None,
            next_value: Some(Arc::new(encode_usage_record(
                selection.code_hash,
                live_account_count,
            ))),
        },
        RegistryLeafUpdate {
            key: rooted_keys[4],
            expected_value: None,
            next_value: Some(Arc::new(encode_abi_record(selection.selected_code_id, abi.abi_hash))),
        },
    ];
    build_update_plan(
        delta,
        snapshot,
        registry_updates,
        vec![CodeBlobWrite {
            code_hash: code_blob.code_hash,
            wasm_bytes: code_blob.wasm_bytes.to_vec(),
        }],
        vec![AbiBlobWrite { abi_hash: abi.abi_hash, abi_bytes: abi.abi_bytes.to_vec() }],
        stamp,
    )
}

fn apply_package_set_default<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    update: &PackageSetDefault,
    stamp: CodeRegistryStamp,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    let package = resolve_package_inner(update.package_id, snapshot)?;
    let selection = resolve_selection_inner(update.default_selected_code_id, snapshot)?;
    if selection.package_id != package.package_id {
        return Err(CodeRegistryError::CorruptRegistry);
    }

    let mut next_package = package.canonical_record_bytes.to_vec();
    let default_offset =
        next_package.len().checked_sub(32).ok_or(CodeRegistryError::CorruptRegistry)?;
    next_package[default_offset..].copy_from_slice(&update.default_selected_code_id);
    build_update_plan(
        delta,
        snapshot,
        vec![RegistryLeafUpdate {
            key: RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: update.package_id },
            expected_value: Some(package.canonical_record_bytes.to_vec()),
            next_value: Some(Arc::new(next_package)),
        }],
        Vec::new(),
        Vec::new(),
        stamp,
    )
}

fn apply_selection_set_deprecated<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    update: &SelectionSetDeprecated,
    stamp: CodeRegistryStamp,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    let selection = resolve_selection_inner(update.selected_code_id, snapshot)?;
    let mut next_selection = selection.canonical_record_bytes.to_vec();
    let deprecated = next_selection.last_mut().ok_or(CodeRegistryError::CorruptRegistry)?;
    *deprecated = u8::from(update.is_deprecated);
    build_update_plan(
        delta,
        snapshot,
        vec![RegistryLeafUpdate {
            key: RegistryKey { map_id: SELECTION_MAP_ID, logical_key: update.selected_code_id },
            expected_value: Some(selection.canonical_record_bytes.to_vec()),
            next_value: Some(Arc::new(next_selection)),
        }],
        Vec::new(),
        Vec::new(),
        stamp,
    )
}

fn apply_existing_package_publication<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    code_blobs: &VerifiedCodeBlobBatch<'_>,
    stamp: CodeRegistryStamp,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    let mut package_default = None;
    let mut selection = None;
    let mut selection_usage = None;
    let mut blob_usage = None;
    let mut abi = None;
    let mut code_blob = None;
    for update in &delta.updates {
        match update {
            CodeRegistryUpdate::PackageSetDefault(value) => {
                set_once(&mut package_default, value)?;
            }
            CodeRegistryUpdate::SelectionCreate(value) => set_once(&mut selection, value)?,
            CodeRegistryUpdate::SelectionUsageDelta(value) => {
                set_once(&mut selection_usage, value)?;
            }
            CodeRegistryUpdate::BlobUsageDelta(value) => set_once(&mut blob_usage, value)?,
            CodeRegistryUpdate::AbiIndexCreate(value) => set_once(&mut abi, value)?,
            CodeRegistryUpdate::CodeBlobPut(value) => set_once(&mut code_blob, value)?,
            CodeRegistryUpdate::PackageCreate(_)
            | CodeRegistryUpdate::SelectionSetDeprecated(_) => {
                return Err(CodeRegistryError::UnexpectedRecord);
            }
        }
    }
    let selection = selection.ok_or(CodeRegistryError::MissingRecord)?;
    let selection_usage = selection_usage.ok_or(CodeRegistryError::MissingRecord)?;
    let blob_usage = blob_usage.ok_or(CodeRegistryError::MissingRecord)?;
    let abi = abi.ok_or(CodeRegistryError::MissingRecord)?;

    let package_key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: selection.package_id };
    let selection_key =
        RegistryKey { map_id: SELECTION_MAP_ID, logical_key: selection.selected_code_id };
    let selection_usage_key =
        RegistryKey { map_id: SELECTION_USAGE_MAP_ID, logical_key: selection.selected_code_id };
    let blob_usage_key =
        RegistryKey { map_id: BLOB_USAGE_MAP_ID, logical_key: selection.code_hash };
    let abi_key = RegistryKey { map_id: ABI_MAP_ID, logical_key: selection.selected_code_id };
    let package = resolve_package_inner(selection.package_id, snapshot)?;
    for key in [selection_key, selection_usage_key, abi_key] {
        require_absent(snapshot, key)?;
    }

    let mut selection_preimage = [0_u8; 96];
    selection_preimage[..32].copy_from_slice(&selection.package_id);
    selection_preimage[32..64].copy_from_slice(&selection.code_hash);
    selection_preimage[64..].copy_from_slice(&selection.descriptor_hash);
    if hash_domain(HashDomain::CodeSelection, &selection_preimage) != selection.selected_code_id {
        return Err(CodeRegistryError::InvalidPreimage);
    }
    let existing_blob_usage = verified_registry_value(snapshot, blob_usage_key)?;
    let existing_blob_count = match existing_blob_usage {
        Some(current) => {
            if current.len() != 40 || read_array::<32>(current, 0)? != selection.code_hash {
                return Err(CodeRegistryError::CorruptRegistry);
            }
            Some(u64::from_le_bytes(read_array::<8>(current, 32)?))
        }
        None => None,
    };
    let descriptor = parse_descriptor(selection.descriptor_bytes, &config.config)?;
    if package_default.is_some_and(|default| {
        default.package_id != selection.package_id
            || default.default_selected_code_id != selection.selected_code_id
    }) || blake3_digest(selection.descriptor_bytes) != selection.descriptor_hash
        || abi.selected_code_id != selection.selected_code_id
        || abi.state_schema_id != descriptor.state_schema_id
        || hash_domain(HashDomain::Abi, abi.abi_bytes) != abi.abi_hash
    {
        return Err(CodeRegistryError::CorruptRegistry);
    }

    let mut code_blob_writes = Vec::new();
    match (existing_blob_count, code_blob) {
        (None, None) => return Err(CodeRegistryError::MissingRecord),
        (Some(count), Some(_)) if count != 0 => {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
        (_, Some(code_blob)) => {
            if code_blob.code_hash != selection.code_hash
                || blake3_digest(code_blob.wasm_bytes) != code_blob.code_hash
            {
                return Err(CodeRegistryError::ContentHashMismatch);
            }
            let verified_wasm = lookup_blob_without_diagnostics(code_blobs, code_blob.code_hash)
                .ok_or(CodeRegistryError::CodeBytesUnavailable)?;
            if verified_wasm != code_blob.wasm_bytes {
                return Err(CodeRegistryError::ContentHashMismatch);
            }
            code_blob_writes.push(CodeBlobWrite {
                code_hash: code_blob.code_hash,
                wasm_bytes: code_blob.wasm_bytes.to_vec(),
            });
        }
        (Some(_), None) => {}
    }

    let active_delta = publication_active_delta(selection, selection_usage, blob_usage)?;
    let live_account_count = next_usage_count(0, active_delta)?;
    let next_blob_count = next_usage_count(existing_blob_count.unwrap_or(0), active_delta)?;
    let blob_usage_update = match existing_blob_usage {
        Some(current) => RegistryLeafUpdate {
            key: blob_usage_key,
            expected_value: Some(current.to_vec()),
            next_value: Some(Arc::new(encode_usage_record(selection.code_hash, next_blob_count))),
        },
        None => RegistryLeafUpdate {
            key: blob_usage_key,
            expected_value: None,
            next_value: Some(Arc::new(encode_usage_record(selection.code_hash, next_blob_count))),
        },
    };

    let mut registry_updates = vec![
        RegistryLeafUpdate {
            key: selection_key,
            expected_value: None,
            next_value: Some(Arc::new(encode_selection_record(selection))),
        },
        RegistryLeafUpdate {
            key: selection_usage_key,
            expected_value: None,
            next_value: Some(Arc::new(encode_usage_record(
                selection.selected_code_id,
                live_account_count,
            ))),
        },
        blob_usage_update,
        RegistryLeafUpdate {
            key: abi_key,
            expected_value: None,
            next_value: Some(Arc::new(encode_abi_record(selection.selected_code_id, abi.abi_hash))),
        },
    ];
    if package_default.is_some() {
        let mut next_package = package.canonical_record_bytes.to_vec();
        let default_offset =
            next_package.len().checked_sub(32).ok_or(CodeRegistryError::CorruptRegistry)?;
        next_package[default_offset..].copy_from_slice(&selection.selected_code_id);
        registry_updates.push(RegistryLeafUpdate {
            key: package_key,
            expected_value: Some(package.canonical_record_bytes.to_vec()),
            next_value: Some(Arc::new(next_package)),
        });
    }
    build_update_plan(
        delta,
        snapshot,
        registry_updates,
        code_blob_writes,
        vec![AbiBlobWrite { abi_hash: abi.abi_hash, abi_bytes: abi.abi_bytes.to_vec() }],
        stamp,
    )
}

/// The rooted key that the merge of `update` reads and writes. A code blob
/// put has none: its bytes are content-addressed.
fn merged_registry_key(update: &CodeRegistryUpdate<'_>) -> Option<RegistryKey> {
    let (map_id, logical_key) = match update {
        CodeRegistryUpdate::PackageCreate(value) => (PACKAGE_MAP_ID, value.package_id),
        CodeRegistryUpdate::PackageSetDefault(value) => (PACKAGE_MAP_ID, value.package_id),
        CodeRegistryUpdate::SelectionCreate(value) => (SELECTION_MAP_ID, value.selected_code_id),
        CodeRegistryUpdate::SelectionSetDeprecated(value) => {
            (SELECTION_MAP_ID, value.selected_code_id)
        }
        CodeRegistryUpdate::SelectionUsageDelta(value) => {
            (SELECTION_USAGE_MAP_ID, value.logical_key)
        }
        CodeRegistryUpdate::BlobUsageDelta(value) => (BLOB_USAGE_MAP_ID, value.logical_key),
        CodeRegistryUpdate::AbiIndexCreate(value) => (ABI_MAP_ID, value.selected_code_id),
        CodeRegistryUpdate::CodeBlobPut(_) => return None,
    };
    Some(RegistryKey { map_id, logical_key })
}

/// Merges into `snapshot`, in their order and in one plan, the deltas of the
/// blocks that the building block references across threads, each with the
/// stamp of its block (`code-library.md` "Common Library across threads",
/// `modules/avm-code-registry.md` `merge_code_registry_deltas`). Every node
/// validated each delta when it applied its block, so the merge only combines
/// them with the common Library. Of two creates of one package the one with
/// the smaller stamp is the first publication and stays whole; the other is
/// not accepted, and of it only its selection and usage enter. An owner update
/// with a greater stamp than the value that it replaces wins, and of two ABI
/// indexes the one with the smaller stamp stays; a value that the merge takes
/// writes its stamp entry. A usage delta adds its active change with checked
/// arithmetic, from zero for an absent record. A code blob put writes its
/// content-addressed bytes. A merge charges no fee. It records each package
/// whose later create it did not take or replaced. The plan of one delta
/// carries its bytes and digest; the plan of several carries their bytes
/// joined in order.
fn merge_code_registry_deltas_inner<'a>(
    deltas: &[(CodeRegistryDelta<'_>, CodeRegistryStamp)],
    snapshot: &CodeRegistrySnapshot<'a>,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    // The value of every key that the merge touched, after the updates merged
    // so far; `None` is an absent record.
    let mut values = BTreeMap::<RegistryKey, Option<Vec<u8>>>::new();
    let mut code_blobs = BTreeMap::new();
    let mut abis = BTreeMap::new();
    for (delta, stamp) in deltas {
        let entry = |logical_key| Some(encode_stamp_record(logical_key, *stamp));
        // The default selections of the package creates of this delta that the
        // merge did not take.
        let mut not_taken = Vec::new();
        for update in &delta.updates {
            let Some(key) = merged_registry_key(update) else {
                if let CodeRegistryUpdate::CodeBlobPut(value) = update {
                    code_blobs.insert(value.code_hash, value.wasm_bytes);
                }
                continue;
            };
            match update {
                CodeRegistryUpdate::PackageCreate(value) => {
                    let stamp_key = RegistryKey {
                        map_id: PACKAGE_CREATE_STAMP_MAP_ID,
                        logical_key: value.package_id,
                    };
                    if let Some(old) = merged_value(&values, snapshot, key)? {
                        let held = merged_stamp(&values, snapshot, stamp_key)?;
                        if *stamp >= held {
                            // A later publication: the merge takes nothing.
                            record_later_create(value.first_code_hash, *stamp);
                            not_taken.push(value.default_selected_code_id);
                            continue;
                        }
                        // The first publication replaces the record, and the
                        // ABI index of the replaced record's default
                        // selection, which came with it, goes.
                        record_later_create(value.first_code_hash, held);
                        let at =
                            old.len().checked_sub(32).ok_or(CodeRegistryError::CorruptRegistry)?;
                        let default = read_array::<32>(&old, at)?;
                        values
                            .insert(RegistryKey { map_id: ABI_MAP_ID, logical_key: default }, None);
                        values.insert(
                            RegistryKey { map_id: ABI_STAMP_MAP_ID, logical_key: default },
                            None,
                        );
                    }
                    values.insert(key, Some(encode_package_record(value)));
                    values.insert(stamp_key, entry(value.package_id));
                }
                CodeRegistryUpdate::SelectionCreate(value) => {
                    if merged_value(&values, snapshot, key)?.is_none() {
                        values.insert(key, Some(encode_selection_record(value)));
                    }
                }
                CodeRegistryUpdate::PackageSetDefault(value) => {
                    let stamp_key = RegistryKey {
                        map_id: PACKAGE_DEFAULT_STAMP_MAP_ID,
                        logical_key: value.package_id,
                    };
                    let tail = &value.default_selected_code_id;
                    merge_owner_update(&mut values, snapshot, key, stamp_key, tail, *stamp)?;
                }
                CodeRegistryUpdate::SelectionSetDeprecated(value) => {
                    let stamp_key = RegistryKey {
                        map_id: SELECTION_DEPRECATION_STAMP_MAP_ID,
                        logical_key: value.selected_code_id,
                    };
                    let tail = &[u8::from(value.is_deprecated)];
                    merge_owner_update(&mut values, snapshot, key, stamp_key, tail, *stamp)?;
                }
                CodeRegistryUpdate::SelectionUsageDelta(value)
                | CodeRegistryUpdate::BlobUsageDelta(value) => {
                    let count = merged_value(&values, snapshot, key)?
                        .map(|record| usage_count(key.logical_key, &record))
                        .transpose()?;
                    let count = next_usage_count(count.unwrap_or(0), value.active_delta)?;
                    values.insert(key, Some(encode_usage_record(key.logical_key, count)));
                }
                CodeRegistryUpdate::AbiIndexCreate(value) => {
                    let stamp_key = RegistryKey {
                        map_id: ABI_STAMP_MAP_ID,
                        logical_key: value.selected_code_id,
                    };
                    if !not_taken.contains(&value.selected_code_id)
                        && (merged_value(&values, snapshot, key)?.is_none()
                            || *stamp < merged_stamp(&values, snapshot, stamp_key)?)
                    {
                        let record = encode_abi_record(value.selected_code_id, value.abi_hash);
                        values.insert(key, Some(record));
                        values.insert(stamp_key, entry(value.selected_code_id));
                        abis.insert(value.abi_hash, value.abi_bytes);
                    }
                }
                CodeRegistryUpdate::CodeBlobPut(_) => {}
            }
        }
    }
    let mut registry_updates = Vec::with_capacity(values.len());
    // The ABI bytes of every changed ABI index, once per ABI hash.
    let mut abi_writes = BTreeMap::new();
    for (key, next) in values {
        let previous = requested_value(snapshot, key)?;
        if previous == next.as_deref() {
            continue;
        }
        if let (ABI_MAP_ID, Some(next)) = (key.map_id, &next) {
            let abi_hash = read_array::<32>(next, 32)?;
            let abi_bytes = abis.get(&abi_hash).ok_or(CodeRegistryError::MissingRecord)?;
            abi_writes.insert(abi_hash, *abi_bytes);
        }
        registry_updates.push(RegistryLeafUpdate {
            key,
            expected_value: previous.map(<[u8]>::to_vec),
            next_value: next.map(Arc::new),
        });
    }
    let code_blob_writes = code_blobs
        .into_iter()
        .map(|(code_hash, wasm_bytes)| CodeBlobWrite { code_hash, wasm_bytes: wasm_bytes.to_vec() })
        .collect();
    let abi_blob_writes = abi_writes
        .into_iter()
        .map(|(abi_hash, abi_bytes)| AbiBlobWrite { abi_hash, abi_bytes: abi_bytes.to_vec() })
        .collect();
    let bytes;
    let joined;
    let delta = match deltas {
        [(delta, _)] => delta,
        _ => {
            bytes =
                deltas.iter().map(|(delta, _)| delta.canonical_bytes).collect::<Vec<_>>().concat();
            joined = CodeRegistryDelta {
                canonical_bytes: &bytes,
                updates: Vec::new(),
                delta_digest: hash_domain(HashDomain::CodeRegistryDelta, &bytes),
                config_hash: snapshot.config_hash,
                payload_sizes: CheckedPayloadSizes::default(),
            };
            &joined
        }
    };
    // The merge wrote the stamp entries of the values that it took: no stamp.
    let no_stamp = ZERO_STAMP;
    build_update_plan(
        delta,
        snapshot,
        registry_updates,
        code_blob_writes,
        abi_blob_writes,
        no_stamp,
    )
}

/// The value of `key` after the updates merged so far: the merged value, or
/// else the parent value in `snapshot`.
fn merged_value(
    values: &BTreeMap<RegistryKey, Option<Vec<u8>>>,
    snapshot: &CodeRegistrySnapshot<'_>,
    key: RegistryKey,
) -> Result<Option<Vec<u8>>, CodeRegistryError> {
    match values.get(&key) {
        Some(value) => Ok(value.clone()),
        None => Ok(requested_value(snapshot, key)?.map(<[u8]>::to_vec)),
    }
}

/// The stamp that the stamp entry under `key` holds after the updates merged
/// so far.
fn merged_stamp(
    values: &BTreeMap<RegistryKey, Option<Vec<u8>>>,
    snapshot: &CodeRegistrySnapshot<'_>,
    key: RegistryKey,
) -> Result<CodeRegistryStamp, CodeRegistryError> {
    read_stamp(merged_value(values, snapshot, key)?.as_deref())
}

/// Merges an owner update that writes `tail` at the end of the record under
/// `key`, which must be present: it wins over a value with a smaller stamp in
/// the stamp entry under `stamp_key` and writes `stamp` there.
fn merge_owner_update(
    values: &mut BTreeMap<RegistryKey, Option<Vec<u8>>>,
    snapshot: &CodeRegistrySnapshot<'_>,
    key: RegistryKey,
    stamp_key: RegistryKey,
    tail: &[u8],
    stamp: CodeRegistryStamp,
) -> Result<(), CodeRegistryError> {
    let mut next = merged_value(values, snapshot, key)?.ok_or(CodeRegistryError::MissingRecord)?;
    if stamp > merged_stamp(values, snapshot, stamp_key)? {
        let at = next.len().checked_sub(tail.len()).ok_or(CodeRegistryError::CorruptRegistry)?;
        next[at..].copy_from_slice(tail);
        values.insert(key, Some(next));
        values.insert(stamp_key, Some(encode_stamp_record(stamp_key.logical_key, stamp)));
    }
    Ok(())
}

/// The plan of `registry_updates` and the content writes of `delta`, with the
/// stamp entries of its stamped updates unless `stamp` is the zero stamp.
fn build_update_plan<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    mut registry_updates: Vec<RegistryLeafUpdate>,
    mut code_blob_writes: Vec<CodeBlobWrite>,
    mut abi_blob_writes: Vec<AbiBlobWrite>,
    stamp: CodeRegistryStamp,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    registry_updates.extend(stamp_entries(delta, snapshot, stamp)?);
    registry_updates.sort_unstable_by_key(|update| update.key);
    code_blob_writes.sort_unstable_by_key(|write| write.code_hash);
    abi_blob_writes.sort_unstable_by_key(|write| write.abi_hash);
    let mut plan = CodeRegistryUpdatePlan {
        previous_root: snapshot.previous_root,
        config_hash: snapshot.config_hash,
        delta_bytes: delta.canonical_bytes.to_vec(),
        delta_digest: delta.delta_digest,
        plan_digest: [0; 32],
        root_after: [0; 32],
        registry_updates,
        code_blob_writes,
        abi_blob_writes,
        node_source: snapshot.node_source,
        retained_state: None,
    };
    state::prepare_registry_state(&mut plan, snapshot.retained_state.as_ref())?;
    plan.plan_digest = compute_plan_digest(&plan)?;
    Ok(plan)
}

fn apply_usage_delta_only<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    code_blobs: &VerifiedCodeBlobBatch<'_>,
    stamp: CodeRegistryStamp,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    let mut selection_deltas = Vec::new();
    let mut blob_deltas = Vec::new();
    let mut code_blob = None;
    for update in &delta.updates {
        match update {
            CodeRegistryUpdate::SelectionUsageDelta(value) => selection_deltas.push(*value),
            CodeRegistryUpdate::BlobUsageDelta(value) => blob_deltas.push(*value),
            CodeRegistryUpdate::CodeBlobPut(value) => set_once(&mut code_blob, value)?,
            _ => return Err(CodeRegistryError::UnexpectedRecord),
        }
    }
    // Phase 4 of "Error Precedence" (modules/avm-code-registry.md): the
    // records of every usage. Content (5) and usage (6) follow for all.
    let mut selection_code_hashes = Vec::with_capacity(selection_deltas.len());
    for usage in &selection_deltas {
        selection_code_hashes.push(resolve_selection_inner(usage.logical_key, snapshot)?.code_hash);
    }
    let mut usage_records = Vec::with_capacity(delta.updates.len());
    for (map_id, usage) in selection_deltas
        .iter()
        .map(|usage| (SELECTION_USAGE_MAP_ID, usage))
        .chain(blob_deltas.iter().map(|usage| (BLOB_USAGE_MAP_ID, usage)))
    {
        let key = RegistryKey { map_id, logical_key: usage.logical_key };
        let current = requested_value(snapshot, key)?.ok_or(CodeRegistryError::MissingRecord)?;
        usage_records.push((key, usage, current, usage_count(usage.logical_key, current)?));
    }

    let mut code_blob_writes = Vec::new();
    if let Some(code_blob) = code_blob {
        let (.., count) = usage_records
            .iter()
            .find(|(key, ..)| {
                key.map_id == BLOB_USAGE_MAP_ID && key.logical_key == code_blob.code_hash
            })
            .ok_or(CodeRegistryError::MissingRecord)?;
        if *count != 0 {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
        code_blob_writes.push(verified_code_blob_write(code_blob, code_blobs)?);
    }

    if selection_deltas.is_empty()
        || selection_deltas
            .iter()
            .chain(&blob_deltas)
            .any(|delta| delta.active_delta == 0 && delta.frozen_delta == 0)
    {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    let mut selection_groups = BTreeMap::<CodeHash, (i64, i64)>::new();
    for (usage, code_hash) in selection_deltas.iter().zip(selection_code_hashes) {
        let aggregate = selection_groups.entry(code_hash).or_insert((0, 0));
        aggregate.0 = checked_usage_sum(aggregate.0, usage.active_delta)?;
        aggregate.1 = checked_usage_sum(aggregate.1, usage.frozen_delta)?;
    }
    let mut blob_groups = BTreeMap::new();
    for blob_delta in &blob_deltas {
        if blob_groups.insert(blob_delta.logical_key, *blob_delta).is_some() {
            return Err(CodeRegistryError::CorruptRegistry);
        }
    }
    for (code_hash, aggregate) in selection_groups {
        let blob_delta = blob_groups.remove(&code_hash);
        if aggregate == (0, 0) {
            if blob_delta.is_some() {
                return Err(CodeRegistryError::CorruptRegistry);
            }
        } else if blob_delta.map(|value| (value.active_delta, value.frozen_delta))
            != Some(aggregate)
        {
            return Err(CodeRegistryError::CorruptRegistry);
        }
    }
    if !blob_groups.is_empty() {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    if code_blob.is_some_and(|code_blob| {
        blob_deltas.iter().any(|usage| {
            usage.logical_key == code_blob.code_hash
                && (usage.active_delta <= 0 || usage.frozen_delta != 0)
        })
    }) {
        return Err(CodeRegistryError::CorruptRegistry);
    }

    let mut registry_updates = Vec::with_capacity(usage_records.len());
    for (key, usage, current, count) in usage_records {
        let next_count = next_usage_count(count, usage.active_delta)?;
        registry_updates.push(RegistryLeafUpdate {
            key,
            expected_value: Some(current.to_vec()),
            next_value: Some(Arc::new(encode_usage_record(usage.logical_key, next_count))),
        });
    }
    build_update_plan(delta, snapshot, registry_updates, code_blob_writes, Vec::new(), stamp)
}

/// The write of a put code blob whose bytes have its hash and are the verified
/// bytes of the batch.
fn verified_code_blob_write(
    put: &CodeBlobPut<'_>,
    code_blobs: &VerifiedCodeBlobBatch<'_>,
) -> Result<CodeBlobWrite, CodeRegistryError> {
    if blake3_digest(put.wasm_bytes) != put.code_hash {
        return Err(CodeRegistryError::ContentHashMismatch);
    }
    let verified_wasm = lookup_blob_without_diagnostics(code_blobs, put.code_hash)
        .ok_or(CodeRegistryError::CodeBytesUnavailable)?;
    if verified_wasm != put.wasm_bytes {
        return Err(CodeRegistryError::ContentHashMismatch);
    }
    Ok(CodeBlobWrite { code_hash: put.code_hash, wasm_bytes: put.wasm_bytes.to_vec() })
}

/// Whether `delta` publishes one selection: its one `SelectionCreate` with
/// only the package, ABI, blob and usage updates of that selection, which the
/// single-publication paths validate.
fn is_single_publication(delta: &CodeRegistryDelta<'_>) -> bool {
    let mut created = delta.updates.iter().filter_map(|update| match update {
        CodeRegistryUpdate::SelectionCreate(selection) => Some(selection),
        _ => None,
    });
    let (Some(selection), None) = (created.next(), created.next()) else {
        return false;
    };
    delta.updates.iter().all(|update| match update {
        CodeRegistryUpdate::PackageCreate(package) => package.package_id == selection.package_id,
        CodeRegistryUpdate::PackageSetDefault(package) => {
            package.package_id == selection.package_id
        }
        CodeRegistryUpdate::SelectionCreate(_) => true,
        CodeRegistryUpdate::SelectionSetDeprecated(_) => false,
        CodeRegistryUpdate::SelectionUsageDelta(usage) => {
            usage.logical_key == selection.selected_code_id
        }
        CodeRegistryUpdate::BlobUsageDelta(usage) => usage.logical_key == selection.code_hash,
        CodeRegistryUpdate::AbiIndexCreate(abi) => {
            abi.selected_code_id == selection.selected_code_id
        }
        CodeRegistryUpdate::CodeBlobPut(blob) => blob.code_hash == selection.code_hash,
    })
}

/// Whether the single publication `delta` creates its package and carries no
/// code blob: `CodeBlobPut` is for a new or unavailable content hash
/// (`code-library.md`, Code Registry Delta). It has the five other updates of
/// such a publication.
fn creates_package_without_blob(delta: &CodeRegistryDelta<'_>) -> bool {
    let has = |tag: fn(&CodeRegistryUpdate<'_>) -> bool| delta.updates.iter().any(tag);
    delta.updates.len() == 5
        && has(|update| matches!(update, CodeRegistryUpdate::PackageCreate(_)))
        && !has(|update| matches!(update, CodeRegistryUpdate::CodeBlobPut(_)))
}

/// Whether `delta` brings no ABI index: the ABI metadata of a selection is
/// optional (`avm-contracts.md` "ABI metadata").
fn creates_no_abi_index(delta: &CodeRegistryDelta<'_>) -> bool {
    !delta.updates.iter().any(|update| matches!(update, CodeRegistryUpdate::AbiIndexCreate(_)))
}

/// Applies a delta that combines the Code Library changes of several accounts
/// and owner operations (`modules/avm-code-registry.md`,
/// `apply_code_registry_delta`): each package is created with its default
/// selection, each selection over a committed or put blob and with its ABI
/// index, if any, every content operation is referenced by a selection, and
/// the usage of every selection, committed or created here, sums by code hash
/// into one blob usage update.
fn apply_combined_delta<'a>(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'a>,
    code_blobs: &VerifiedCodeBlobBatch<'_>,
    stamp: CodeRegistryStamp,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryUpdatePlan<'a>, CodeRegistryError> {
    let mut packages = BTreeMap::new();
    let mut defaults = Vec::new();
    let mut selections = BTreeMap::new();
    let mut deprecations = Vec::new();
    let mut selection_usage = Vec::new();
    let mut blob_usage = BTreeMap::new();
    let mut abis = BTreeMap::new();
    let mut puts = BTreeMap::new();
    for update in &delta.updates {
        match update {
            CodeRegistryUpdate::PackageCreate(value) => {
                packages.insert(value.package_id, value);
            }
            CodeRegistryUpdate::PackageSetDefault(value) => defaults.push(value),
            CodeRegistryUpdate::SelectionCreate(value) => {
                selections.insert(value.selected_code_id, value);
            }
            CodeRegistryUpdate::SelectionSetDeprecated(value) => deprecations.push(value),
            CodeRegistryUpdate::SelectionUsageDelta(value) => selection_usage.push(value),
            CodeRegistryUpdate::BlobUsageDelta(value) => {
                blob_usage.insert(value.logical_key, value);
            }
            CodeRegistryUpdate::AbiIndexCreate(value) => {
                abis.insert(value.selected_code_id, value);
            }
            CodeRegistryUpdate::CodeBlobPut(value) => {
                puts.insert(value.code_hash, value);
            }
        }
    }

    // Phase 4 of "Error Precedence" (modules/avm-code-registry.md): the
    // records, keys and preimages of every update. The content (5) and the
    // usage (6) of all updates follow.
    let mut registry_updates = Vec::with_capacity(delta.updates.len());
    for package in packages.values() {
        let key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: package.package_id };
        require_absent(snapshot, key)?;
        if hash_domain(HashDomain::CodePackage, &package.first_code_hash) != package.package_id {
            return Err(CodeRegistryError::InvalidPreimage);
        }
        registry_updates.push(RegistryLeafUpdate {
            key,
            expected_value: None,
            next_value: Some(Arc::new(encode_package_record(package))),
        });
    }
    let mut descriptors = Vec::with_capacity(selections.len());
    for selection in selections.values() {
        let id = selection.selected_code_id;
        let abi_map = abis.contains_key(&id).then_some(ABI_MAP_ID);
        for map_id in [SELECTION_MAP_ID, SELECTION_USAGE_MAP_ID].into_iter().chain(abi_map) {
            require_absent(snapshot, RegistryKey { map_id, logical_key: id })?;
        }
        let mut preimage = [0_u8; 96];
        preimage[..32].copy_from_slice(&selection.package_id);
        preimage[32..64].copy_from_slice(&selection.code_hash);
        preimage[64..].copy_from_slice(&selection.descriptor_hash);
        if hash_domain(HashDomain::CodeSelection, &preimage) != id {
            return Err(CodeRegistryError::InvalidPreimage);
        }
        descriptors.push(parse_descriptor(selection.descriptor_bytes, &config.config)?);
        if !packages.contains_key(&selection.package_id) {
            resolve_package_inner(selection.package_id, snapshot)?;
        }
        registry_updates.push(RegistryLeafUpdate {
            key: RegistryKey { map_id: SELECTION_MAP_ID, logical_key: id },
            expected_value: None,
            next_value: Some(Arc::new(encode_selection_record(selection))),
        });
    }
    let mut default_packages = Vec::with_capacity(defaults.len());
    for update in defaults {
        let package = resolve_package_inner(update.package_id, snapshot)?;
        let default_package = match selections.get(&update.default_selected_code_id) {
            Some(selection) => selection.package_id,
            None => resolve_selection_inner(update.default_selected_code_id, snapshot)?.package_id,
        };
        default_packages.push((package.package_id, default_package));
        let mut next_package = package.canonical_record_bytes.to_vec();
        let default_offset =
            next_package.len().checked_sub(32).ok_or(CodeRegistryError::CorruptRegistry)?;
        next_package[default_offset..].copy_from_slice(&update.default_selected_code_id);
        registry_updates.push(RegistryLeafUpdate {
            key: RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: update.package_id },
            expected_value: Some(package.canonical_record_bytes.to_vec()),
            next_value: Some(Arc::new(next_package)),
        });
    }
    for update in deprecations {
        let selection = resolve_selection_inner(update.selected_code_id, snapshot)?;
        let mut next_selection = selection.canonical_record_bytes.to_vec();
        *next_selection.last_mut().ok_or(CodeRegistryError::CorruptRegistry)? =
            u8::from(update.is_deprecated);
        registry_updates.push(RegistryLeafUpdate {
            key: RegistryKey { map_id: SELECTION_MAP_ID, logical_key: update.selected_code_id },
            expected_value: Some(selection.canonical_record_bytes.to_vec()),
            next_value: Some(Arc::new(next_selection)),
        });
    }
    let mut selection_records = Vec::with_capacity(selection_usage.len());
    for usage in selection_usage {
        let key = RegistryKey { map_id: SELECTION_USAGE_MAP_ID, logical_key: usage.logical_key };
        let (code_hash, current) = match selections.get(&usage.logical_key) {
            Some(selection) => (selection.code_hash, None),
            None => {
                let code_hash = resolve_selection_inner(usage.logical_key, snapshot)?.code_hash;
                (
                    code_hash,
                    Some(requested_value(snapshot, key)?.ok_or(CodeRegistryError::MissingRecord)?),
                )
            }
        };
        let count = current.map(|record| usage_count(usage.logical_key, record)).transpose()?;
        selection_records.push((key, usage, code_hash, current, count));
    }
    let mut blob_records = BTreeMap::new();
    for code_hash in blob_usage.keys() {
        let key = RegistryKey { map_id: BLOB_USAGE_MAP_ID, logical_key: *code_hash };
        let current = requested_value(snapshot, key)?;
        let count = current.map(|record| usage_count(*code_hash, record)).transpose()?;
        blob_records.insert(*code_hash, (key, current, count));
    }

    // Phase 5: content hashes and references between the updates.
    for package in packages.values() {
        if !selections.get(&package.default_selected_code_id).is_some_and(|selection| {
            selection.package_id == package.package_id
                && selection.code_hash == package.first_code_hash
        }) {
            return Err(CodeRegistryError::CorruptRegistry);
        }
    }
    let mut abi_contents = BTreeMap::new();
    for (selection, descriptor) in selections.values().zip(descriptors) {
        let id = selection.selected_code_id;
        if blake3_digest(selection.descriptor_bytes) != selection.descriptor_hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
        let Some(abi) = abis.get(&id) else { continue };
        if abi.state_schema_id != descriptor.state_schema_id {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        if hash_domain(HashDomain::Abi, abi.abi_bytes) != abi.abi_hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
        registry_updates.push(RegistryLeafUpdate {
            key: RegistryKey { map_id: ABI_MAP_ID, logical_key: id },
            expected_value: None,
            next_value: Some(Arc::new(encode_abi_record(id, abi.abi_hash))),
        });
        abi_contents.insert(abi.abi_hash, abi.abi_bytes);
    }
    // An ABI index is created only with its selection.
    if abis.keys().any(|id| !selections.contains_key(id)) {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    if default_packages.iter().any(|(package, default_package)| package != default_package) {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    let mut code_blob_writes = Vec::<CodeBlobWrite>::new();
    for (code_hash, (_, _, count)) in &blob_records {
        match (count, puts.remove(code_hash)) {
            (None, None) => return Err(CodeRegistryError::MissingRecord),
            (Some(count), Some(_)) if *count != 0 => {
                return Err(CodeRegistryError::UnexpectedRecord);
            }
            (_, Some(put)) => code_blob_writes.push(verified_code_blob_write(put, code_blobs)?),
            (Some(_), None) => {}
        }
    }
    // A blob put without a usage of its blob.
    if !puts.is_empty() {
        return Err(CodeRegistryError::UnexpectedRecord);
    }

    // Phase 6: usage pairs and checked counts.
    let mut groups = BTreeMap::<CodeHash, (i64, i64)>::new();
    let mut used = BTreeSet::new();
    for (key, usage, code_hash, current, count) in selection_records {
        if usage.active_delta == 0 && usage.frozen_delta == 0 {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        used.insert(usage.logical_key);
        let group = groups.entry(code_hash).or_insert((0, 0));
        group.0 = checked_usage_sum(group.0, usage.active_delta)?;
        group.1 = checked_usage_sum(group.1, usage.frozen_delta)?;
        let next_count = next_usage_count(count.unwrap_or(0), usage.active_delta)?;
        registry_updates.push(RegistryLeafUpdate {
            key,
            expected_value: current.map(<[u8]>::to_vec),
            next_value: Some(Arc::new(encode_usage_record(usage.logical_key, next_count))),
        });
    }
    if selections.keys().any(|id| !used.contains(id)) {
        return Err(CodeRegistryError::MissingRecord);
    }
    for (code_hash, aggregate) in groups {
        let blob = blob_usage.remove(&code_hash);
        if aggregate == (0, 0) {
            if blob.is_some() {
                return Err(CodeRegistryError::CorruptRegistry);
            }
            continue;
        }
        if blob.map(|blob| (blob.active_delta, blob.frozen_delta)) != Some(aggregate) {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        let (key, current, count) =
            blob_records.remove(&code_hash).ok_or(CodeRegistryError::MissingRecord)?;
        // The puts follow the key order of the blob records.
        if aggregate.0 <= 0
            && code_blob_writes.binary_search_by_key(&code_hash, |put| put.code_hash).is_ok()
        {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        registry_updates.push(RegistryLeafUpdate {
            key,
            expected_value: current.map(<[u8]>::to_vec),
            next_value: Some(Arc::new(encode_usage_record(
                code_hash,
                next_usage_count(count.unwrap_or(0), aggregate.0)?,
            ))),
        });
    }
    // A blob usage of no selection's usage.
    if !blob_usage.is_empty() {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    registry_updates.sort_unstable_by_key(|update| update.key);
    if registry_updates.windows(2).any(|pair| pair[0].key == pair[1].key) {
        return Err(CodeRegistryError::DuplicateUpdate);
    }
    let abi_blob_writes = abi_contents
        .into_iter()
        .map(|(abi_hash, abi_bytes)| AbiBlobWrite { abi_hash, abi_bytes: abi_bytes.to_vec() })
        .collect();
    build_update_plan(delta, snapshot, registry_updates, code_blob_writes, abi_blob_writes, stamp)
}

/// The value of a requested rooted key in the parent registry, if any.
fn requested_value<'a>(
    snapshot: &'a CodeRegistrySnapshot<'_>,
    key: RegistryKey,
) -> Result<Option<&'a [u8]>, CodeRegistryError> {
    if snapshot.requested_keys.binary_search(&key).is_err() {
        return Err(CodeRegistryError::MissingRecord);
    }
    if snapshot.previous_root == empty_registry_root()? {
        return Ok(None);
    }
    verified_registry_value(snapshot, key)
}

/// The live account count of the usage record of `logical_key`.
fn usage_count(logical_key: [u8; 32], record: &[u8]) -> Result<u64, CodeRegistryError> {
    if record.len() != 40 || read_array::<32>(record, 0)? != logical_key {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    Ok(u64::from_le_bytes(read_array::<8>(record, 32)?))
}

/// The active delta of the publication of one new selection: its usage pair
/// is non-zero and the usage pair of its blob equals it (`code-library.md`,
/// "Code Registry Delta").
fn publication_active_delta(
    selection: &SelectionCreate<'_>,
    selection_usage: &UsageDelta,
    blob_usage: &UsageDelta,
) -> Result<i64, CodeRegistryError> {
    let pair = (selection_usage.active_delta, selection_usage.frozen_delta);
    if selection_usage.logical_key != selection.selected_code_id
        || blob_usage.logical_key != selection.code_hash
        || pair == (0, 0)
        || (blob_usage.active_delta, blob_usage.frozen_delta) != pair
    {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    Ok(pair.0)
}

/// `count` changed by `delta`, with checked arithmetic.
fn next_usage_count(count: u64, delta: i64) -> Result<u64, CodeRegistryError> {
    if delta >= 0 {
        count.checked_add(delta.unsigned_abs()).ok_or(CodeRegistryError::RefcountOverflow)
    } else {
        count.checked_sub(delta.unsigned_abs()).ok_or(CodeRegistryError::RefcountUnderflow)
    }
}

/// `sum + delta`, with checked arithmetic.
fn checked_usage_sum(sum: i64, delta: i64) -> Result<i64, CodeRegistryError> {
    sum.checked_add(delta).ok_or(if delta.is_negative() {
        CodeRegistryError::RefcountUnderflow
    } else {
        CodeRegistryError::RefcountOverflow
    })
}

fn commit_code_registry_inner(
    plan: &CodeRegistryUpdatePlan<'_>,
) -> Result<[u8; 32], CodeRegistryError> {
    if hash_domain(HashDomain::CodeRegistryDelta, &plan.delta_bytes) != plan.delta_digest {
        return Err(CodeRegistryError::DeltaDigestMismatch);
    }
    validate_plan_order(plan)?;
    for write in &plan.code_blob_writes {
        if blake3_digest(&write.wasm_bytes) != write.code_hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
    }
    for write in &plan.abi_blob_writes {
        if hash_domain(HashDomain::Abi, &write.abi_bytes) != write.abi_hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
    }
    if compute_plan_digest(plan)? != plan.plan_digest {
        return Err(CodeRegistryError::PlanDigestMismatch);
    }
    let root_after = compute_registry_root(plan)?;
    if root_after != plan.root_after {
        return Err(CodeRegistryError::RootMismatch);
    }
    Ok(root_after)
}

fn parse_descriptor<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<CodeDescriptorView<'a>, CodeRegistryError> {
    let descriptor = parse_descriptor_canonical(bytes)?;
    validate_descriptor_limits(&descriptor, config)?;
    Ok(descriptor)
}

fn validate_descriptor_limits(
    descriptor: &CodeDescriptorView<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), CodeRegistryError> {
    if descriptor.execution_mode == ExecutionMode::AccountBatch
        && (descriptor.max_batch_state_bytes > config.limits.max_account_data_bytes
            || descriptor.max_batch_input_bytes > config.limits.max_batch_input_bytes
            || descriptor.max_batch_output_bytes > config.limits.max_batch_output_bytes
            || descriptor.batch_min_fuel_fee_shells
                > config.economics.max_batch_min_fuel_fee_shells)
    {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    Ok(())
}

fn parse_descriptor_canonical(bytes: &[u8]) -> Result<CodeDescriptorView<'_>, CodeRegistryError> {
    if bytes.len() < 66 {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    // The `execution_mode` byte also carries `dapp_local`: `2` is
    // `AccountBatch` with `dapp_local = true`, `3..=255` are invalid.
    let (execution_mode, dapp_local) = match bytes[0] {
        0 => (ExecutionMode::MessageIsolated, false),
        1 => (ExecutionMode::AccountBatch, false),
        2 => (ExecutionMode::AccountBatch, true),
        _ => return Err(CodeRegistryError::CorruptRegistry),
    };
    let state_schema_id = read_array::<32>(bytes, 1)?;
    let max_batch_messages = read_u32(bytes, 33)?;
    let max_batch_state_bytes = read_u32(bytes, 37)?;
    let max_batch_input_bytes = read_u32(bytes, 41)?;
    let max_batch_output_bytes = read_u32(bytes, 45)?;
    let batch_min_fuel_fee_shells = read_u128(bytes, 49)?;
    let collector_present = bytes[65];
    let (library_fee_collector, collector_end) = match collector_present {
        0 => (None, 66),
        1 => {
            if bytes.len() < 130 {
                return Err(CodeRegistryError::CorruptRegistry);
            }
            let collector = AccountAddress {
                dapp_id: read_array::<32>(bytes, 66)?,
                account_id: read_array::<32>(bytes, 98)?,
            };
            (Some(collector), 130)
        }
        _ => return Err(CodeRegistryError::CorruptRegistry),
    };
    // The optional trailing `owner_key_offset`: absent, or exactly four bytes.
    let owner_key_offset = match bytes.len() - collector_end {
        0 => None,
        4 => Some(read_u32(bytes, collector_end)?),
        _ => return Err(CodeRegistryError::CorruptRegistry),
    };

    match execution_mode {
        ExecutionMode::MessageIsolated => {
            if max_batch_messages != 0
                || max_batch_state_bytes != 0
                || max_batch_input_bytes != 0
                || max_batch_output_bytes != 0
                || batch_min_fuel_fee_shells != 0
                || library_fee_collector.is_some()
            {
                return Err(CodeRegistryError::CorruptRegistry);
            }
        }
        ExecutionMode::AccountBatch => {}
    }
    // The inputs of a DApp-local account are free and pay no Library fee.
    if dapp_local && (batch_min_fuel_fee_shells != 0 || library_fee_collector.is_some()) {
        return Err(CodeRegistryError::CorruptRegistry);
    }

    Ok(CodeDescriptorView {
        canonical_bytes: bytes,
        execution_mode,
        dapp_local,
        state_schema_id,
        max_batch_messages,
        max_batch_state_bytes,
        max_batch_input_bytes,
        max_batch_output_bytes,
        batch_min_fuel_fee_shells,
        library_fee_collector,
        owner_key_offset,
    })
}

fn compute_registry_root(plan: &CodeRegistryUpdatePlan<'_>) -> Result<[u8; 32], CodeRegistryError> {
    let encoded_keys = plan
        .registry_updates
        .iter()
        .map(|update| encode_registry_key(update.key))
        .collect::<Vec<_>>();
    let updates = plan
        .registry_updates
        .iter()
        .zip(&encoded_keys)
        .map(|(update, key)| MultiMapUpdate {
            key,
            value: update.next_value.as_deref().map(Vec::as_slice),
        })
        .collect::<Vec<_>>();
    let source = BorrowedNodeSource(plan.node_source);
    compact_multi_map_apply(plan.previous_root, &source, &updates, CODE_REGISTRY_KEY_LEN)
        .map_err(|_| CodeRegistryError::RootMismatch)
}

fn compute_plan_digest(plan: &CodeRegistryUpdatePlan<'_>) -> Result<[u8; 32], CodeRegistryError> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&plan.previous_root);
    bytes.extend_from_slice(&plan.config_hash);
    bytes.extend_from_slice(&plan.delta_digest);
    append_count(&mut bytes, plan.registry_updates.len())?;
    for update in &plan.registry_updates {
        bytes.extend_from_slice(&encode_registry_key(update.key));
        // A removal is flag 2 with its expected value; a write keeps flag 0 or
        // 1 and its encoding.
        match (&update.expected_value, &update.next_value) {
            (None, Some(next)) => {
                bytes.push(0);
                append_bytes(&mut bytes, next)?;
            }
            (Some(value), Some(next)) => {
                bytes.push(1);
                append_bytes(&mut bytes, value)?;
                append_bytes(&mut bytes, next)?;
            }
            (Some(value), None) => {
                bytes.push(2);
                append_bytes(&mut bytes, value)?;
            }
            (None, None) => return Err(CodeRegistryError::CorruptRegistry),
        }
    }
    append_count(&mut bytes, plan.code_blob_writes.len())?;
    for write in &plan.code_blob_writes {
        bytes.extend_from_slice(&write.code_hash);
        append_bytes(&mut bytes, &write.wasm_bytes)?;
    }
    append_count(&mut bytes, plan.abi_blob_writes.len())?;
    for write in &plan.abi_blob_writes {
        bytes.extend_from_slice(&write.abi_hash);
        append_bytes(&mut bytes, &write.abi_bytes)?;
    }
    Ok(hash_domain(HashDomain::CodeRegistryPlan, &bytes))
}

fn validate_plan_order(plan: &CodeRegistryUpdatePlan<'_>) -> Result<(), CodeRegistryError> {
    for update in &plan.registry_updates {
        if !(PACKAGE_MAP_ID..=ABI_STAMP_MAP_ID).contains(&update.key.map_id) {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
    }
    for pair in plan.registry_updates.windows(2) {
        match pair[0].key.cmp(&pair[1].key) {
            Ordering::Less => {}
            Ordering::Equal => return Err(CodeRegistryError::DuplicateUpdate),
            Ordering::Greater => return Err(CodeRegistryError::UnsortedUpdate),
        }
    }
    validate_content_order(plan.code_blob_writes.iter().map(|write| write.code_hash))?;
    validate_content_order(plan.abi_blob_writes.iter().map(|write| write.abi_hash))
}

fn validate_content_order(hashes: impl Iterator<Item = [u8; 32]>) -> Result<(), CodeRegistryError> {
    let mut previous: Option<[u8; 32]> = None;
    for hash in hashes {
        if let Some(previous) = previous {
            match previous.cmp(&hash) {
                Ordering::Less => {}
                Ordering::Equal => return Err(CodeRegistryError::DuplicateUpdate),
                Ordering::Greater => return Err(CodeRegistryError::UnsortedUpdate),
            }
        }
        previous = Some(hash);
    }
    Ok(())
}

fn validate_registry_keys(keys: &[RegistryKey]) -> Result<(), CodeRegistryError> {
    for key in keys {
        if !(PACKAGE_MAP_ID..=ABI_STAMP_MAP_ID).contains(&key.map_id) {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
    }
    for pair in keys.windows(2) {
        match pair[0].cmp(&pair[1]) {
            Ordering::Less => {}
            Ordering::Equal => return Err(CodeRegistryError::DuplicateUpdate),
            Ordering::Greater => return Err(CodeRegistryError::UnsortedUpdate),
        }
    }
    Ok(())
}

fn validate_hashes(hashes: &[CodeHash]) -> Result<(), CodeRegistryError> {
    for pair in hashes.windows(2) {
        match pair[0].cmp(&pair[1]) {
            Ordering::Less => {}
            Ordering::Equal => return Err(CodeRegistryError::DuplicateUpdate),
            Ordering::Greater => return Err(CodeRegistryError::UnsortedUpdate),
        }
    }
    Ok(())
}

fn require_absent(
    snapshot: &CodeRegistrySnapshot<'_>,
    key: RegistryKey,
) -> Result<(), CodeRegistryError> {
    if snapshot.requested_keys.binary_search(&key).is_err() {
        return Err(CodeRegistryError::MissingRecord);
    }
    if snapshot.previous_root != empty_registry_root()?
        && verified_registry_value(snapshot, key)?.is_some()
    {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    Ok(())
}

fn empty_registry_root() -> Result<[u8; 32], CodeRegistryError> {
    let entries: [MultiMapEntry<'_>; 0] = [];
    compact_multi_map_root(&entries, CODE_REGISTRY_KEY_LEN)
        .map_err(|_| CodeRegistryError::RootMismatch)
}

fn lookup_blob_without_diagnostics<'a>(
    batch: &VerifiedCodeBlobBatch<'a>,
    code_hash: CodeHash,
) -> Option<&'a [u8]> {
    batch.blobs.lookup(code_hash)
}

fn set_once<'a, T>(slot: &mut Option<&'a T>, value: &'a T) -> Result<(), CodeRegistryError> {
    if slot.replace(value).is_some() {
        return Err(CodeRegistryError::UnexpectedRecord);
    }
    Ok(())
}

fn encode_package_record(package: &PackageCreate) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(if package.owner_pubkey.is_some() { 129 } else { 97 });
    bytes.extend_from_slice(&package.package_id);
    bytes.extend_from_slice(&package.first_code_hash);
    match package.owner_pubkey {
        Some(owner) => {
            bytes.push(1);
            bytes.extend_from_slice(&owner);
        }
        None => bytes.push(0),
    }
    bytes.extend_from_slice(&package.default_selected_code_id);
    bytes
}

fn encode_selection_record(selection: &SelectionCreate<'_>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(129 + selection.descriptor_bytes.len());
    bytes.extend_from_slice(&selection.selected_code_id);
    bytes.extend_from_slice(&selection.package_id);
    bytes.extend_from_slice(&selection.code_hash);
    bytes.extend_from_slice(&selection.descriptor_hash);
    bytes.extend_from_slice(selection.descriptor_bytes);
    bytes.push(u8::from(selection.is_deprecated));
    bytes
}

fn encode_usage_record(logical_key: [u8; 32], live_account_count: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(40);
    bytes.extend_from_slice(&logical_key);
    bytes.extend_from_slice(&live_account_count.to_le_bytes());
    bytes
}

fn encode_abi_record(selected_code_id: SelectedCodeId, abi_hash: [u8; 32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&selected_code_id);
    bytes.extend_from_slice(&abi_hash);
    bytes
}

/// `CodeRegistryStampRecord` (`code-library.md`): the logical key, then the
/// stamp's `block_seq_no` (u32 LE) and `thread_id`.
fn encode_stamp_record(logical_key: [u8; 32], stamp: CodeRegistryStamp) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(70);
    bytes.extend_from_slice(&logical_key);
    bytes.extend_from_slice(&stamp.block_seq_no.to_le_bytes());
    bytes.extend_from_slice(&stamp.thread_id);
    bytes
}

/// The stamp of a stamp entry. An absent entry holds the zero stamp; an entry
/// with `block_seq_no` 0 is invalid state (`code-library.md`).
fn read_stamp(record: Option<&[u8]>) -> Result<CodeRegistryStamp, CodeRegistryError> {
    let Some(record) = record else {
        return Ok(ZERO_STAMP);
    };
    require_exact_len(record, 70)?;
    let block_seq_no = read_u32(record, 32)?;
    if block_seq_no == 0 {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    Ok(CodeRegistryStamp { block_seq_no, thread_id: read_array(record, 36)? })
}

/// The key of the stamp entry of `update`: map 0x08 for a package create,
/// 0x06 for a package default, 0x07 for a deprecation flag and 0x09 for an
/// ABI index (`code-library.md`, `CodeRegistryStampRecord`).
fn stamp_key(update: &CodeRegistryUpdate<'_>) -> Option<RegistryKey> {
    let (map_id, logical_key) = match update {
        CodeRegistryUpdate::PackageCreate(value) => (PACKAGE_CREATE_STAMP_MAP_ID, value.package_id),
        CodeRegistryUpdate::PackageSetDefault(value) => {
            (PACKAGE_DEFAULT_STAMP_MAP_ID, value.package_id)
        }
        CodeRegistryUpdate::SelectionSetDeprecated(value) => {
            (SELECTION_DEPRECATION_STAMP_MAP_ID, value.selected_code_id)
        }
        CodeRegistryUpdate::AbiIndexCreate(value) => (ABI_STAMP_MAP_ID, value.selected_code_id),
        CodeRegistryUpdate::SelectionCreate(_)
        | CodeRegistryUpdate::SelectionUsageDelta(_)
        | CodeRegistryUpdate::BlobUsageDelta(_)
        | CodeRegistryUpdate::CodeBlobPut(_) => return None,
    };
    Some(RegistryKey { map_id, logical_key })
}

/// The stamp entries that the stamped updates of `delta` write in their own
/// block: `stamp` under the stamp key of each, unless `stamp` is the zero
/// stamp of the zerostate (`modules/avm-code-registry.md`,
/// `apply_code_registry_delta`).
fn stamp_entries(
    delta: &CodeRegistryDelta<'_>,
    snapshot: &CodeRegistrySnapshot<'_>,
    stamp: CodeRegistryStamp,
) -> Result<Vec<RegistryLeafUpdate>, CodeRegistryError> {
    if stamp == ZERO_STAMP {
        return Ok(Vec::new());
    }
    delta
        .updates
        .iter()
        .filter_map(stamp_key)
        .map(|key| {
            Ok(RegistryLeafUpdate {
                key,
                expected_value: requested_value(snapshot, key)?.map(<[u8]>::to_vec),
                next_value: Some(Arc::new(encode_stamp_record(key.logical_key, stamp))),
            })
        })
        .collect()
}

fn encode_registry_key(key: RegistryKey) -> [u8; 33] {
    let mut bytes = [0u8; 33];
    bytes[0] = key.map_id;
    bytes[1..].copy_from_slice(&key.logical_key);
    bytes
}

fn operation_tag(value: u8) -> Result<CodeRegistryOperationTag, CodeRegistryError> {
    match value {
        0x01 => Ok(CodeRegistryOperationTag::PackageCreate),
        0x02 => Ok(CodeRegistryOperationTag::PackageSetDefault),
        0x03 => Ok(CodeRegistryOperationTag::SelectionCreate),
        0x04 => Ok(CodeRegistryOperationTag::SelectionSetDeprecated),
        0x05 => Ok(CodeRegistryOperationTag::SelectionUsageDelta),
        0x06 => Ok(CodeRegistryOperationTag::BlobUsageDelta),
        0x07 => Ok(CodeRegistryOperationTag::AbiIndexCreate),
        0x08 => Ok(CodeRegistryOperationTag::CodeBlobPut),
        _ => Err(CodeRegistryError::InvalidDeltaEncoding),
    }
}

fn require_exact_len(bytes: &[u8], expected: usize) -> Result<(), CodeRegistryError> {
    if bytes.len() != expected {
        return Err(CodeRegistryError::InvalidDeltaEncoding);
    }
    Ok(())
}

fn require_bool(value: u8) -> Result<(), CodeRegistryError> {
    if value > 1 {
        return Err(CodeRegistryError::InvalidDeltaEncoding);
    }
    Ok(())
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, CodeRegistryError> {
    read_array::<4>(bytes, offset).map(u32::from_le_bytes)
}

fn read_u128(bytes: &[u8], offset: usize) -> Result<u128, CodeRegistryError> {
    read_array::<16>(bytes, offset).map(u128::from_le_bytes)
}

fn read_i64(bytes: &[u8], offset: usize) -> Result<i64, CodeRegistryError> {
    read_array::<8>(bytes, offset).map(i64::from_le_bytes)
}

fn read_array<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], CodeRegistryError> {
    let end = offset.checked_add(N).ok_or(CodeRegistryError::InvalidDeltaEncoding)?;
    bytes
        .get(offset..end)
        .ok_or(CodeRegistryError::InvalidDeltaEncoding)?
        .try_into()
        .map_err(|_| CodeRegistryError::InvalidDeltaEncoding)
}

fn blake3_digest(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

fn append_count(bytes: &mut Vec<u8>, count: usize) -> Result<(), CodeRegistryError> {
    let count = u32::try_from(count).map_err(|_| CodeRegistryError::PlanDigestMismatch)?;
    bytes.extend_from_slice(&count.to_le_bytes());
    Ok(())
}

fn append_bytes(bytes: &mut Vec<u8>, value: &[u8]) -> Result<(), CodeRegistryError> {
    append_count(bytes, value.len())?;
    bytes.extend_from_slice(value);
    Ok(())
}

struct BorrowedNodeSource<'a>(&'a (dyn MultiMapNodeSource + Sync));

impl MultiMapNodeSource for BorrowedNodeSource<'_> {
    fn load_node(&self, hash: [u8; 32]) -> Option<MultiMapNodeView<'_>> {
        self.0.load_node(hash)
    }
}

fn record_boundary(function_id: &'static str, code_hash: Option<CodeHash>) {
    emit_diagnostic(DIAG_TARGET, function_id, || diagnostic(function_id, code_hash, None));
}

fn record_result<T>(
    function_id: &'static str,
    result: &Result<T, CodeRegistryError>,
    code_hash: Option<CodeHash>,
) {
    if let Err(error) = result {
        avm_types::emit_diagnostic_at(
            avm_types::diagnostics::DiagnosticLevel::Error,
            DIAG_TARGET,
            function_id,
            || diagnostic(function_id, code_hash, Some(error.code())),
        );
    }
}

/// The diagnostic record of a merge for a package whose later create, with
/// the stamp `later`, it did not take or replaced: `code_hash` is the
/// package's first code hash and the counter sample
/// `avm.code.registry.later_create_block_seq_no` the `block_seq_no` of that
/// create (`modules/avm-code-registry.md` `merge_code_registry_deltas`).
fn record_later_create(first_code_hash: CodeHash, later: CodeRegistryStamp) {
    const FUNCTION: &str = "avm-code-registry.merge_code_registry_deltas";
    avm_types::emit_diagnostic_at(
        avm_types::diagnostics::DiagnosticLevel::Warn,
        DIAG_TARGET,
        FUNCTION,
        || DiagRecord {
            counter_id: Some("avm.code.registry.later_create_block_seq_no"),
            counter_value: Some(u64::from(later.block_seq_no)),
            ..diagnostic(FUNCTION, Some(first_code_hash), None)
        },
    );
}

fn diagnostic(
    function_id: &'static str,
    code_hash: Option<CodeHash>,
    error_code: Option<&'static str>,
) -> DiagRecord<'static> {
    DiagRecord {
        target: DIAG_TARGET,
        function_id,
        run_id: None,
        block_id: None,
        stage_id: None,
        worker_id: None,
        account_address: None,
        message_hash: None,
        queue_seq: None,
        code_hash,
        error_code,
        counter_id: None,
        counter_value: None,
    }
}

impl CodeRegistryError {
    const fn code(self) -> &'static str {
        match self {
            Self::UnknownSelection => "UnknownSelection",
            Self::CorruptRegistry => "CorruptRegistry",
            Self::CodeBytesUnavailable => "CodeBytesUnavailable",
            Self::InvalidPreimage => "InvalidPreimage",
            Self::RefcountUnderflow => "RefcountUnderflow",
            Self::RefcountOverflow => "RefcountOverflow",
            Self::InvalidDeltaEncoding => "InvalidDeltaEncoding",
            Self::UnsortedUpdate => "UnsortedUpdate",
            Self::DuplicateUpdate => "DuplicateUpdate",
            Self::UnexpectedRecord => "UnexpectedRecord",
            Self::MissingRecord => "MissingRecord",
            Self::ContentHashMismatch => "ContentHashMismatch",
            Self::DeltaDigestMismatch => "DeltaDigestMismatch",
            Self::PlanDigestMismatch => "PlanDigestMismatch",
            Self::RootMismatch => "RootMismatch",
            Self::StorageError => "StorageError",
        }
    }
}

#[cfg(test)]
mod selection_binding_tests {
    use super::*;

    #[test]
    fn wrong_hash_compact_path_is_not_a_registry_proof() {
        struct AccountPath;
        impl MultiMapNodeSource for AccountPath {
            fn load_node(&self, _: [u8; 32]) -> Option<MultiMapNodeView<'_>> {
                Some(MultiMapNodeView::Path {
                    start_depth: 0,
                    end_depth: 2,
                    packed_path: &[0x10],
                    child_hash: [0x41; 32],
                })
            }
        }
        let key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: [0x51; 32] };
        let snapshot = CodeRegistrySnapshot {
            previous_root: [0x61; 32],
            config_hash: [0x71; 32],
            requested_keys: vec![key],
            node_source: &AccountPath,
            retained_state: None,
        };
        assert_eq!(
            verified_registry_value(&snapshot, key),
            Err(CodeRegistryError::CorruptRegistry)
        );
    }

    #[test]
    fn account_batch_descriptor_input_cap_is_bounded_by_the_network_cap() {
        // The network batch input cap (avm-config.md).
        let config = avm_config::network_execution_config([0; 32]);
        assert_eq!(config.limits.max_batch_input_bytes, 6_291_456);
        let mut descriptor = [0_u8; 66];
        descriptor[0] = 1;
        descriptor[41..45].copy_from_slice(&config.limits.max_batch_input_bytes.to_le_bytes());
        assert!(parse_descriptor(&descriptor, &config).is_ok());
        descriptor[41..45]
            .copy_from_slice(&(config.limits.max_batch_input_bytes + 1).to_le_bytes());
        assert!(matches!(
            parse_descriptor(&descriptor, &config),
            Err(CodeRegistryError::CorruptRegistry)
        ));
    }

    #[test]
    fn preimage_failure_precedes_invalid_descriptor_content() {
        let package_id = [0x31; 32];
        let code_hash = [0x32; 32];
        let valid_descriptor = [0_u8; 66];
        let descriptor_hash = blake3_digest(&valid_descriptor);
        let mut selection_preimage = [0_u8; 96];
        selection_preimage[..32].copy_from_slice(&package_id);
        selection_preimage[32..64].copy_from_slice(&code_hash);
        selection_preimage[64..].copy_from_slice(&descriptor_hash);
        let selected_code_id = hash_domain(HashDomain::CodeSelection, &selection_preimage);
        let mut wrong_selected_code_id = selected_code_id;
        wrong_selected_code_id[0] ^= 0x80;

        let mut record = vec![0_u8; 195];
        record[128] = 0xff;
        assert!(matches!(
            validate_selection_record_binding(
                selected_code_id,
                package_id,
                code_hash,
                descriptor_hash,
                &record,
            ),
            Err(CodeRegistryError::ContentHashMismatch)
        ));
        assert!(matches!(
            validate_selection_record_binding(
                wrong_selected_code_id,
                package_id,
                code_hash,
                descriptor_hash,
                &record,
            ),
            Err(CodeRegistryError::InvalidPreimage)
        ));
    }
}

#[cfg(test)]
mod descriptor_owner_key_offset_tests {
    use super::*;

    /// specs/avm-vm/workload-execution-models.md: `owner_key_offset` is an
    /// optional trailing u32 LE after the collector part; a descriptor without
    /// it keeps its bytes, and any other trailing length is invalid.
    #[test]
    fn owner_key_offset_is_an_optional_trailing_field() {
        let isolated = vec![0_u8; 66];
        let mut batch = vec![0_u8; 130];
        batch[0] = 1;
        batch[65] = 1;
        batch[66..].fill(0x5c);
        for base in [isolated, batch] {
            let without = parse_descriptor_canonical(&base).unwrap();
            assert_eq!(without.owner_key_offset, None);
            assert_eq!(without.canonical_bytes, base.as_slice());
            for offset in [0_u32, 104, u32::MAX] {
                let mut with = base.clone();
                with.extend_from_slice(&offset.to_le_bytes());
                let parsed = parse_descriptor_canonical(&with).unwrap();
                assert_eq!(parsed.owner_key_offset, Some(offset));
                assert_eq!(parsed.canonical_bytes, with.as_slice());
                assert_eq!(
                    CodeDescriptorView { canonical_bytes: &base, owner_key_offset: None, ..parsed },
                    without
                );
            }
            for trailing in [1_usize, 2, 3, 5, 8, 32] {
                let mut invalid = base.clone();
                invalid.resize(base.len() + trailing, 0);
                assert_eq!(
                    parse_descriptor_canonical(&invalid),
                    Err(CodeRegistryError::CorruptRegistry)
                );
            }
        }
        let mut short_collector = vec![0_u8; 66];
        short_collector[65] = 1;
        short_collector.extend_from_slice(&104_u32.to_le_bytes());
        assert_eq!(
            parse_descriptor_canonical(&short_collector),
            Err(CodeRegistryError::CorruptRegistry)
        );
    }
}

#[cfg(test)]
mod canonical_byte_projection_tests {
    use super::*;

    #[test]
    fn checked_projection_reuses_bytes_without_parse_and_binds_all_payload_limits() {
        let schema = avm_config::fixtures::active_event_schema_profile();
        let config = avm_config::snapshot(
            avm_config::fixtures::valid_core_profile_minimal(),
            schema.clone(),
            schema.schema_hash,
        )
        .unwrap();
        let mut bytes = 3_u32.to_le_bytes().to_vec();
        let mut selection = vec![0x31; 96];
        selection.extend_from_slice(&7_u32.to_le_bytes());
        selection.extend_from_slice(&[0x32; 7]);
        selection.push(0);
        let mut abi = vec![0x41; 64];
        abi.extend_from_slice(&9_u32.to_le_bytes());
        abi.extend_from_slice(&[0x42; 9]);
        let mut code = 11_u32.to_le_bytes().to_vec();
        code.extend_from_slice(&[0x51; 11]);
        for (tag, payload) in [(3_u8, selection), (7, abi), (8, code)] {
            bytes.push(tag);
            bytes.extend_from_slice(&[tag; 32]);
            bytes.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(&payload);
        }
        let delta = parse_code_registry_delta(&bytes, 3, &config).unwrap();
        let before = DELTA_PARSE_CALLS.get();
        for _ in 0..10 {
            let (count, borrowed) = borrow_code_registry_delta(&delta, &config).unwrap();
            assert_eq!(count, 3);
            assert!(std::ptr::eq(borrowed, bytes.as_slice()));
        }
        assert_eq!(DELTA_PARSE_CALLS.get(), before);
        for limit in 0..4 {
            let mut changed = config.clone();
            match limit {
                0 => changed.config.code_admission.max_code_descriptor_size = 6,
                1 => changed.config.code_admission.max_code_selection_record_size = 135,
                2 => changed.config.code_admission.max_abi_bytes = 8,
                _ => changed.config.code_admission.max_code_size = 10,
            }
            assert_eq!(changed.config_hash, config.config_hash);
            assert_eq!(
                borrow_code_registry_delta(&delta, &changed),
                Err(CodeRegistryError::InvalidDeltaEncoding)
            );
            assert_eq!(
                parse_code_registry_delta(&bytes, 3, &changed),
                Err(CodeRegistryError::InvalidDeltaEncoding)
            );
        }
        let mut stale = config.clone();
        stale.config_hash[0] ^= 1;
        assert_eq!(
            borrow_code_registry_delta(&delta, &stale),
            Err(CodeRegistryError::InvalidDeltaEncoding)
        );
    }

    #[test]
    fn parsed_delta_projects_the_exact_borrowed_canonical_bytes() {
        let config = avm_config::fixtures::valid_core_profile_minimal();
        let schema = avm_config::fixtures::active_event_schema_profile();
        let snapshot = avm_config::snapshot(config, schema.clone(), schema.schema_hash)
            .expect("the registry projection config must freeze");
        let mut bytes = Vec::with_capacity(45);
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.push(8);
        bytes.extend_from_slice(&[0xa7; 32]);
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());

        let delta = parse_code_registry_delta(&bytes, 1, &snapshot)
            .expect("the canonical registry delta must parse");
        let projected: &[u8] = delta.as_ref();
        assert_eq!(projected, bytes.as_slice());
        assert!(std::ptr::eq(projected, bytes.as_slice()));
    }
}
