#![forbid(unsafe_code)]

//! Canonical byte and multi-map primitives shared by AVM consensus modules.

use core::cmp::Ordering;
use std::sync::OnceLock;

mod profile;
mod sorted_account_root;
pub use sorted_account_root::SortedAccountRoot;
mod retained;
pub use retained::ranges as retained_ranges;
pub use retained::AccountMapEdit;
pub use retained::CompactMultiMapSnapshot;
pub use retained::MultiMapProof;
pub use retained::MultiMapSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagRecord<'a> {
    pub target: &'static str,
    pub function_id: &'static str,
    pub run_id: Option<&'a str>,
    pub block_id: Option<&'a str>,
    pub stage_id: Option<&'a str>,
    pub worker_id: Option<&'a str>,
    pub account_address: Option<&'a str>,
    pub message_hash: Option<&'a str>,
    pub queue_seq: Option<u64>,
    pub code_hash: Option<&'a str>,
    pub error_code: Option<&'static str>,
    pub counter_id: Option<&'static str>,
    pub counter_value: Option<u64>,
}

pub trait DiagSink: Sync {
    fn enabled(&self, target: &'static str, function_id: &'static str) -> bool;

    fn record(&self, record: &DiagRecord<'_>);
}

static DIAG_SINK: OnceLock<&'static dyn DiagSink> = OnceLock::new();

pub fn set_diag_sink(sink: &'static dyn DiagSink) -> bool {
    DIAG_SINK.set(sink).is_ok()
}

pub fn emit_diagnostic(record: DiagRecord<'_>) {
    if let Some(sink) = DIAG_SINK.get() {
        if sink.enabled(record.target, record.function_id) {
            sink.record(&record);
        }
    }
}

// Lower levels use only the error hook. The existing sink remains the
// optional success/counter observer and is installed by trace at startup.
static ERROR_DIAG_SINK: OnceLock<&'static dyn DiagSink> = OnceLock::new();

pub fn set_error_diag_sink(sink: &'static dyn DiagSink) -> bool {
    ERROR_DIAG_SINK.set(sink).is_ok()
}

pub fn emit_error_diagnostic(record: DiagRecord<'_>) {
    if let Some(sink) = ERROR_DIAG_SINK.get() {
        if sink.enabled(record.target, record.function_id) {
            sink.record(&record);
        }
    }
    emit_diagnostic(record);
}

const DIAG_TARGET: &str = "avm.canonical";
const BYTES_PARSED_COUNTER: &str = "avm.canonical.bytes_parsed";
const HASH_BYTES_COUNTER: &str = "avm.hash.blake3.bytes";
const HASH_OPERATION_COUNTER: &str = "avm.hash.operation_count";
const COMPARISON_COUNTER: &str = "avm.comparison.count";
const ALLOCATION_COUNTER: &str = "avm.memory.allocation_count";

const MULTI_MAP_EMPTY_DOMAIN: &[u8] = b"AVM_MULTI_MAP_EMPTY";
const MULTI_MAP_LEAF_DOMAIN: &[u8] = b"AVM_MULTI_MAP_LEAF";
const MULTI_MAP_BRANCH_DOMAIN: &[u8] = b"AVM_MULTI_MAP_BRANCH";
const MULTI_MAP_UNARY_BRANCH_PREIMAGE_LEN: usize = MULTI_MAP_BRANCH_DOMAIN.len()
    + 3 * core::mem::size_of::<u16>()
    + core::mem::size_of::<NodeHash>();

type NodeHash = [u8; 32];
type ChildHashes = [Option<NodeHash>; 16];

const FN_LOAD_NODE: &str = "avm-canonical.load_node";
const PARALLEL_ROOT_MIN_ENTRIES: usize = 2_048;
const PARALLEL_ROOT_MIN_ENTRIES_PER_WORKER: usize = 512;
const PARALLEL_ROOT_MAX_WORKERS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanonicalError {
    UnexpectedEof,
    IntegerOverflow,
    NonCanonicalBool,
    NonCanonicalOption,
    UnsortedKeys,
    DuplicateKey,
    WrongKeyLength,
    NonZeroReserved,
    UnknownDiscriminant,
    MissingMultiMapNode,
    InvalidMultiMapNode,
}

impl CanonicalError {
    const fn code(self) -> &'static str {
        match self {
            Self::UnexpectedEof => "UnexpectedEof",
            Self::IntegerOverflow => "IntegerOverflow",
            Self::NonCanonicalBool => "NonCanonicalBool",
            Self::NonCanonicalOption => "NonCanonicalOption",
            Self::UnsortedKeys => "UnsortedKeys",
            Self::DuplicateKey => "DuplicateKey",
            Self::WrongKeyLength => "WrongKeyLength",
            Self::NonZeroReserved => "NonZeroReserved",
            Self::UnknownDiscriminant => "UnknownDiscriminant",
            Self::MissingMultiMapNode => "MissingMultiMapNode",
            Self::InvalidMultiMapNode => "InvalidMultiMapNode",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashDomain {
    AccountId,
    UiName,
    NameContractId,
    AccountChunk,
    Abi,
    CodePackage,
    CodeSelection,
    CodeRegistryDelta,
    CodeRegistryPlan,
    Config,
    WasmtimeProfile,
    DeployOwnerAuth,
    DnsRecord,
    InternalEventRingKey,
    BmAuthToken,
    ExternalSignedPayload,
    ExternalMessageId,
    BlockBytes,
    BlockCommitment,
    ProducedInternalMessageBundle,
    EventRecord,
    EventProofNode,
    StateCheckpointCommit,
    StateCheckpointReveal,
    MultiMapEmpty,
    MultiMapLeaf,
    MultiMapBranch,
    MultiMapCompactEmptyV1,
    MultiMapCompactLeafV1,
    MultiMapCompactBranchV1,
    MultiMapCompactPathV1,
    CodeDeploySignedPayload,
    CodeDeployOwnerAuth,
}

impl HashDomain {
    const fn separator(self) -> &'static [u8] {
        match self {
            Self::AccountId => b"AVM_ACCOUNT_ID",
            Self::UiName => b"AVM_UI_NAME",
            Self::NameContractId => b"AVM_NAME_CONTRACT_ID",
            Self::AccountChunk => b"AVM_ACCOUNT_CHUNK",
            Self::Abi => b"AVM_ABI",
            Self::CodePackage => b"AVM_CODE_PACKAGE",
            Self::CodeSelection => b"AVM_CODE_SELECTION",
            Self::CodeRegistryDelta => b"AVM_CODE_REGISTRY_DELTA",
            Self::CodeRegistryPlan => b"AVM_CODE_REGISTRY_PLAN",
            Self::Config => b"AVM_CONFIG",
            Self::WasmtimeProfile => b"AVM_WASMTIME_PROFILE",
            Self::DeployOwnerAuth => b"AVM_DEPLOY_OWNER_AUTH",
            Self::DnsRecord => b"AVM_DNS_RECORD",
            Self::InternalEventRingKey => b"AVM_INTERNAL_EVENT_RING_KEY",
            Self::BmAuthToken => b"AVM_BM_AUTH_TOKEN",
            Self::ExternalSignedPayload => b"AVM_EXTERNAL_SIGNED_PAYLOAD",
            Self::ExternalMessageId => b"AVM_EXTERNAL_MESSAGE_ID",
            Self::BlockBytes => b"AVM_BLOCK_BYTES",
            Self::BlockCommitment => b"AVM_BLOCK_COMMITMENT",
            Self::ProducedInternalMessageBundle => b"AVM_PRODUCED_INTERNAL_MESSAGE_BUNDLE",
            Self::EventRecord => b"AVM_EVENT_RECORD",
            Self::EventProofNode => b"AVM_EVENT_PROOF_NODE",
            Self::StateCheckpointCommit => b"AVM_STATE_CHECKPOINT_COMMIT",
            Self::StateCheckpointReveal => b"AVM_STATE_CHECKPOINT_REVEAL",
            Self::MultiMapEmpty => MULTI_MAP_EMPTY_DOMAIN,
            Self::MultiMapLeaf => MULTI_MAP_LEAF_DOMAIN,
            Self::MultiMapBranch => MULTI_MAP_BRANCH_DOMAIN,
            Self::MultiMapCompactEmptyV1 => b"AVM_MULTI_MAP_COMPACT_EMPTY_V1",
            Self::MultiMapCompactLeafV1 => b"AVM_MULTI_MAP_COMPACT_LEAF_V1",
            Self::MultiMapCompactBranchV1 => b"AVM_MULTI_MAP_COMPACT_BRANCH_V1",
            Self::MultiMapCompactPathV1 => b"AVM_MULTI_MAP_COMPACT_PATH_V1",
            Self::CodeDeploySignedPayload => b"AVM_CODE_DEPLOY_SIGNED_PAYLOAD",
            Self::CodeDeployOwnerAuth => b"AVM_CODE_DEPLOY_OWNER_AUTH",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultiMapEntry<'a> {
    pub key: &'a [u8],
    pub value: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultiMapUpdate<'a> {
    pub key: &'a [u8],
    pub value: Option<&'a [u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiMapNodeView<'a> {
    Leaf { key: &'a [u8], value: &'a [u8] },
    Branch { depth: u16, child_bitmap: u16, child_hashes: &'a [[u8; 32]] },
    Path { start_depth: u16, end_depth: u16, packed_path: &'a [u8], child_hash: [u8; 32] },
}

pub trait MultiMapNodeSource {
    fn load_node(&self, hash: [u8; 32]) -> Option<MultiMapNodeView<'_>>;
}

pub fn checked_slice(bytes: &[u8], offset: usize, len: usize) -> Result<&[u8], CanonicalError> {
    const FUNCTION: &str = "avm-canonical.checked_slice";
    record_boundary(FUNCTION);

    let result = offset
        .checked_add(len)
        .ok_or(CanonicalError::IntegerOverflow)
        .and_then(|end| bytes.get(offset..end).ok_or(CanonicalError::UnexpectedEof));
    if result.is_ok() {
        record_counter(FUNCTION, BYTES_PARSED_COUNTER, usize_to_u64(len));
    }
    record_error_result(FUNCTION, result)
}

pub fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, CanonicalError> {
    const FUNCTION: &str = "avm-canonical.read_u16_le";
    record_boundary(FUNCTION);
    let result = checked_slice(bytes, offset, 2).and_then(|slice| {
        slice.try_into().map(u16::from_le_bytes).map_err(|_| CanonicalError::UnexpectedEof)
    });
    record_error_result(FUNCTION, result)
}

pub fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, CanonicalError> {
    const FUNCTION: &str = "avm-canonical.read_u32_le";
    record_boundary(FUNCTION);
    let result = checked_slice(bytes, offset, 4).and_then(|slice| {
        slice.try_into().map(u32::from_le_bytes).map_err(|_| CanonicalError::UnexpectedEof)
    });
    record_error_result(FUNCTION, result)
}

pub fn read_u64_le(bytes: &[u8], offset: usize) -> Result<u64, CanonicalError> {
    const FUNCTION: &str = "avm-canonical.read_u64_le";
    record_boundary(FUNCTION);
    let result = checked_slice(bytes, offset, 8).and_then(|slice| {
        slice.try_into().map(u64::from_le_bytes).map_err(|_| CanonicalError::UnexpectedEof)
    });
    record_error_result(FUNCTION, result)
}

pub fn read_u128_le(bytes: &[u8], offset: usize) -> Result<u128, CanonicalError> {
    const FUNCTION: &str = "avm-canonical.read_u128_le";
    record_boundary(FUNCTION);
    let result = checked_slice(bytes, offset, 16).and_then(|slice| {
        slice.try_into().map(u128::from_le_bytes).map_err(|_| CanonicalError::UnexpectedEof)
    });
    record_error_result(FUNCTION, result)
}

pub fn write_u16_le(out: &mut Vec<u8>, value: u16) {
    write_le(FN_WRITE_U16, out, &value.to_le_bytes());
}

pub fn write_u32_le(out: &mut Vec<u8>, value: u32) {
    write_le(FN_WRITE_U32, out, &value.to_le_bytes());
}

pub fn write_u64_le(out: &mut Vec<u8>, value: u64) {
    write_le(FN_WRITE_U64, out, &value.to_le_bytes());
}

pub fn write_u128_le(out: &mut Vec<u8>, value: u128) {
    write_le(FN_WRITE_U128, out, &value.to_le_bytes());
}

pub fn write_u16_le_at(out: &mut [u8], offset: usize, value: u16) -> Result<usize, CanonicalError> {
    write_le_at(FN_WRITE_U16_AT, out, offset, &value.to_le_bytes())
}

pub fn write_u32_le_at(out: &mut [u8], offset: usize, value: u32) -> Result<usize, CanonicalError> {
    write_le_at(FN_WRITE_U32_AT, out, offset, &value.to_le_bytes())
}

pub fn write_u64_le_at(out: &mut [u8], offset: usize, value: u64) -> Result<usize, CanonicalError> {
    write_le_at(FN_WRITE_U64_AT, out, offset, &value.to_le_bytes())
}

pub fn write_u128_le_at(
    out: &mut [u8],
    offset: usize,
    value: u128,
) -> Result<usize, CanonicalError> {
    write_le_at(FN_WRITE_U128_AT, out, offset, &value.to_le_bytes())
}

pub fn hash_domain(domain: HashDomain, payload: &[u8]) -> [u8; 32] {
    const FUNCTION: &str = "avm-canonical.hash_domain";
    record_boundary(FUNCTION);
    let separator = domain.separator();
    let mut metrics = HashMetrics::default();
    let hash = hash_slices(&[separator, payload], &mut metrics);
    record_hash_metrics(FUNCTION, metrics);
    record_counter(FUNCTION, ALLOCATION_COUNTER, 0);
    hash
}

pub fn hash_u64_le(preimage_bytes: &[u8]) -> u64 {
    const FUNCTION: &str = "avm-canonical.hash_u64_le";
    record_boundary(FUNCTION);
    let mut metrics = HashMetrics::default();
    let hash = hash_slices(&[preimage_bytes], &mut metrics);
    record_hash_metrics(FUNCTION, metrics);
    record_counter(FUNCTION, ALLOCATION_COUNTER, 0);
    u64::from_le_bytes([hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7]])
}

pub fn validate_sorted_unique<T: Ord>(keys: &[T]) -> Result<(), CanonicalError> {
    const FUNCTION: &str = "avm-canonical.validate_sorted_unique";
    record_boundary(FUNCTION);
    let mut comparisons = 0u64;
    let mut result = Ok(());
    for pair in keys.windows(2) {
        comparisons = comparisons.saturating_add(1);
        match pair[0].cmp(&pair[1]) {
            Ordering::Less => {}
            Ordering::Equal => {
                result = Err(CanonicalError::DuplicateKey);
                break;
            }
            Ordering::Greater => {
                result = Err(CanonicalError::UnsortedKeys);
                break;
            }
        }
    }
    record_counter(FUNCTION, COMPARISON_COUNTER, comparisons);
    record_counter(FUNCTION, ALLOCATION_COUNTER, 0);
    record_error_result(FUNCTION, result)
}

pub fn require_zero(bytes: &[u8]) -> Result<(), CanonicalError> {
    const FUNCTION: &str = "avm-canonical.require_zero";
    record_boundary(FUNCTION);
    let mut visited = 0usize;
    let mut result = Ok(());
    for byte in bytes {
        visited = visited.saturating_add(1);
        if *byte != 0 {
            result = Err(CanonicalError::NonZeroReserved);
            break;
        }
    }
    record_counter(FUNCTION, BYTES_PARSED_COUNTER, usize_to_u64(visited));
    record_counter(FUNCTION, ALLOCATION_COUNTER, 0);
    record_error_result(FUNCTION, result)
}

pub fn multi_map_root(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
) -> Result<[u8; 32], CanonicalError> {
    const FUNCTION: &str = "avm-canonical.multi_map_root";
    record_boundary(FUNCTION);
    let mut metrics = HashMetrics::default();
    let mut comparisons = 0;
    let result = multi_map_root_inner(entries, key_len, &mut metrics, &mut comparisons);
    record_hash_metrics(FUNCTION, metrics);
    record_counter(FUNCTION, COMPARISON_COUNTER, comparisons);
    record_error_result(FUNCTION, result)
}

pub fn multi_map_apply(
    previous_root: [u8; 32],
    node_source: &impl MultiMapNodeSource,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
) -> Result<[u8; 32], CanonicalError> {
    const FUNCTION: &str = "avm-canonical.multi_map_apply";
    record_boundary(FUNCTION);
    let mut metrics = HashMetrics::default();
    let mut comparisons = 0;
    let result = multi_map_apply_inner(
        previous_root,
        node_source,
        updates,
        key_len,
        &mut metrics,
        &mut comparisons,
    );
    record_hash_metrics(FUNCTION, metrics);
    record_counter(FUNCTION, COMPARISON_COUNTER, comparisons);
    record_error_result(FUNCTION, result)
}

pub fn compact_multi_map_root(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
) -> Result<[u8; 32], CanonicalError> {
    profiled_multi_map_root(entries, key_len, 2, "avm-canonical.compact_multi_map_root")
}

pub fn compact_multi_map_apply(
    previous_root: [u8; 32],
    node_source: &impl MultiMapNodeSource,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
) -> Result<[u8; 32], CanonicalError> {
    profiled_multi_map_apply(
        previous_root,
        node_source,
        updates,
        key_len,
        2,
        "avm-canonical.compact_multi_map_apply",
    )
}

pub fn account_map_root(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    account_state_root_profile_id: u32,
) -> Result<[u8; 32], CanonicalError> {
    profiled_multi_map_root(
        entries,
        key_len,
        account_state_root_profile_id,
        "avm-canonical.account_map_root",
    )
}

fn profiled_multi_map_root(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    account_state_root_profile_id: u32,
    function: &'static str,
) -> Result<[u8; 32], CanonicalError> {
    record_boundary(function);
    let mut metrics = HashMetrics::default();
    let mut comparisons = 0;
    let result = match account_state_root_profile_id {
        1 => multi_map_root_inner(entries, key_len, &mut metrics, &mut comparisons),
        2 => retained::compact_root(entries, key_len, &mut metrics, &mut comparisons),
        _ => Err(CanonicalError::UnknownDiscriminant),
    };
    record_hash_metrics(function, metrics);
    record_counter(function, COMPARISON_COUNTER, comparisons);
    record_error_result(function, result)
}

pub fn account_map_apply(
    previous_root: [u8; 32],
    node_source: &impl MultiMapNodeSource,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    account_state_root_profile_id: u32,
) -> Result<[u8; 32], CanonicalError> {
    profiled_multi_map_apply(
        previous_root,
        node_source,
        updates,
        key_len,
        account_state_root_profile_id,
        "avm-canonical.account_map_apply",
    )
}

fn profiled_multi_map_apply(
    previous_root: [u8; 32],
    node_source: &impl MultiMapNodeSource,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    account_state_root_profile_id: u32,
    function: &'static str,
) -> Result<[u8; 32], CanonicalError> {
    record_boundary(function);
    let mut metrics = HashMetrics::default();
    let mut comparisons = 0;
    let result = match account_state_root_profile_id {
        1 => multi_map_apply_inner(
            previous_root,
            node_source,
            updates,
            key_len,
            &mut metrics,
            &mut comparisons,
        ),
        2 => retained::source::apply(
            previous_root,
            node_source,
            updates,
            key_len,
            &mut metrics,
            &mut comparisons,
        ),
        _ => Err(CanonicalError::UnknownDiscriminant),
    };
    record_hash_metrics(function, metrics);
    record_counter(function, COMPARISON_COUNTER, comparisons);
    record_error_result(function, result)
}

const FN_WRITE_U16: &str = "avm-canonical.write_u16_le";
const FN_WRITE_U32: &str = "avm-canonical.write_u32_le";
const FN_WRITE_U64: &str = "avm-canonical.write_u64_le";
const FN_WRITE_U128: &str = "avm-canonical.write_u128_le";
const FN_WRITE_U16_AT: &str = "avm-canonical.write_u16_le_at";
const FN_WRITE_U32_AT: &str = "avm-canonical.write_u32_le_at";
const FN_WRITE_U64_AT: &str = "avm-canonical.write_u64_le_at";
const FN_WRITE_U128_AT: &str = "avm-canonical.write_u128_le_at";

fn write_le(function_id: &'static str, out: &mut Vec<u8>, bytes: &[u8]) {
    record_boundary(function_id);
    out.extend_from_slice(bytes);
}

fn write_le_at(
    function_id: &'static str,
    out: &mut [u8],
    offset: usize,
    bytes: &[u8],
) -> Result<usize, CanonicalError> {
    record_boundary(function_id);
    let result =
        offset.checked_add(bytes.len()).ok_or(CanonicalError::IntegerOverflow).and_then(|end| {
            let target = out.get_mut(offset..end).ok_or(CanonicalError::UnexpectedEof)?;
            target.copy_from_slice(bytes);
            Ok(end)
        });
    record_counter(function_id, ALLOCATION_COUNTER, 0);
    record_error_result(function_id, result)
}

fn multi_map_root_inner(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
    comparisons: &mut u64,
) -> Result<NodeHash, CanonicalError> {
    let worker_limit = rayon::current_thread_index().map_or(1, |_| rayon::current_num_threads());
    multi_map_root_inner_with_worker_limit(entries, key_len, metrics, comparisons, worker_limit)
}

fn multi_map_root_inner_with_worker_limit(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
    comparisons: &mut u64,
    worker_limit: usize,
) -> Result<NodeHash, CanonicalError> {
    multi_map_root_inner_with_worker_limit_and_observer(
        entries,
        key_len,
        metrics,
        comparisons,
        worker_limit,
        &|| (),
    )
}

fn multi_map_root_inner_with_worker_limit_and_observer<F, G>(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
    comparisons: &mut u64,
    worker_limit: usize,
    enter_partition: &F,
) -> Result<NodeHash, CanonicalError>
where
    F: Fn() -> G + Sync,
{
    let total_depth = total_depth(key_len)?;
    validate_entries(entries, key_len, comparisons)?;
    if entries.is_empty() {
        return Ok(empty_node_hash(key_len, 0, metrics));
    }

    let useful_workers = worker_limit
        .min(PARALLEL_ROOT_MAX_WORKERS)
        .min(entries.len() / PARALLEL_ROOT_MIN_ENTRIES_PER_WORKER);
    if entries.len() < PARALLEL_ROOT_MIN_ENTRIES || useful_workers < 2 {
        return build_subtree(entries, key_len, total_depth, 0, metrics);
    }

    build_parallel_root(entries, key_len, total_depth, 0, useful_workers, metrics, enter_partition)
}

enum BuildTask {
    Visit { start: usize, end: usize, depth: u16 },
    Combine { depth: u16, child_bitmap: u16, child_count: u8 },
    UnaryAncestors { key_index: usize, start_depth: u16, end_depth: u16 },
}

fn build_subtree(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    total_depth: u16,
    start_depth: u16,
    metrics: &mut HashMetrics,
) -> Result<NodeHash, CanonicalError> {
    let remaining_depth =
        total_depth.checked_sub(start_depth).ok_or(CanonicalError::InvalidMultiMapNode)?;
    let mut tasks = Vec::with_capacity(usize::from(remaining_depth) + 1);
    let mut results = Vec::new();
    tasks.push(BuildTask::Visit { start: 0, end: entries.len(), depth: start_depth });

    while let Some(task) = tasks.pop() {
        match task {
            BuildTask::Visit { start, end, mut depth } => {
                if depth == total_depth {
                    if end != start + 1 {
                        return Err(CanonicalError::DuplicateKey);
                    }
                    let entry = entries.get(start).ok_or(CanonicalError::InvalidMultiMapNode)?;
                    results.push(leaf_hash(key_len, entry.key, entry.value, metrics)?);
                    continue;
                }

                if end == start + 1 {
                    // A sorted singleton can only produce unary ancestors. Rebuild that exact
                    // canonical chain without scheduling one Visit/Combine pair per nibble.
                    let entry = entries.get(start).ok_or(CanonicalError::InvalidMultiMapNode)?;
                    let mut root = leaf_hash(key_len, entry.key, entry.value, metrics)?;
                    for branch_depth in (depth..total_depth).rev() {
                        let nibble = nibble_at(entry.key, branch_depth);
                        root = unary_branch_hash(key_len, branch_depth, nibble, root, metrics);
                    }
                    results.push(root);
                    continue;
                }

                // In a sorted range, every key shares the endpoints' common prefix.
                // Scan only its first real branch, then hash all unary ancestors.
                let first_key = entries[start].key;
                let last_key = entries[end - 1].key;
                let mut branch_depth = depth;
                while branch_depth < total_depth
                    && nibble_at(first_key, branch_depth) == nibble_at(last_key, branch_depth)
                {
                    branch_depth += 1;
                }
                if branch_depth == total_depth {
                    return Err(CanonicalError::DuplicateKey);
                }
                if branch_depth > depth {
                    tasks.push(BuildTask::UnaryAncestors {
                        key_index: start,
                        start_depth: depth,
                        end_depth: branch_depth,
                    });
                    depth = branch_depth;
                }

                let mut groups = [(0usize, 0usize); 16];
                let mut group_count = 0usize;
                let mut child_bitmap = 0u16;
                let mut group_start = start;
                while group_start < end {
                    let nibble = nibble_at(entries[group_start].key, depth);
                    let mut group_end = group_start + 1;
                    while group_end < end && nibble_at(entries[group_end].key, depth) == nibble {
                        group_end += 1;
                    }
                    child_bitmap |= 1u16 << nibble;
                    groups[group_count] = (group_start, group_end);
                    group_count += 1;
                    group_start = group_end;
                }

                let child_depth = depth.checked_add(1).ok_or(CanonicalError::IntegerOverflow)?;
                tasks.push(BuildTask::Combine {
                    depth,
                    child_bitmap,
                    child_count: u8::try_from(group_count)
                        .map_err(|_| CanonicalError::IntegerOverflow)?,
                });
                for &(group_start, group_end) in groups[..group_count].iter().rev() {
                    tasks.push(BuildTask::Visit {
                        start: group_start,
                        end: group_end,
                        depth: child_depth,
                    });
                }
            }
            BuildTask::Combine { depth, child_bitmap, child_count } => {
                let child_count = usize::from(child_count);
                let result_start = results
                    .len()
                    .checked_sub(child_count)
                    .ok_or(CanonicalError::InvalidMultiMapNode)?;
                let hash = branch_hash_view(
                    key_len,
                    depth,
                    child_bitmap,
                    &results[result_start..],
                    metrics,
                );
                results.truncate(result_start);
                results.push(hash);
            }
            BuildTask::UnaryAncestors { key_index, start_depth, end_depth } => {
                let root = results.last_mut().ok_or(CanonicalError::InvalidMultiMapNode)?;
                for depth in (start_depth..end_depth).rev() {
                    let nibble = nibble_at(entries[key_index].key, depth);
                    *root = unary_branch_hash(key_len, depth, nibble, *root, metrics);
                }
            }
        }
    }

    if results.len() != 1 {
        return Err(CanonicalError::InvalidMultiMapNode);
    }
    results.pop().ok_or(CanonicalError::InvalidMultiMapNode)
}

fn build_parallel_root<F, G>(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    total_depth: u16,
    start_depth: u16,
    worker_limit: usize,
    metrics: &mut HashMetrics,
    enter_partition: &F,
) -> Result<NodeHash, CanonicalError>
where
    F: Fn() -> G + Sync,
{
    let worker_limit = worker_limit.min(entries.len() / PARALLEL_ROOT_MIN_ENTRIES_PER_WORKER);
    if entries.len() < PARALLEL_ROOT_MIN_ENTRIES || worker_limit < 2 {
        let _partition_guard = enter_partition();
        return build_subtree(entries, key_len, total_depth, start_depth, metrics);
    }

    let first_key = entries[0].key;
    let last_key = entries[entries.len() - 1].key;
    let mut split_depth = start_depth;
    while split_depth < total_depth
        && nibble_at(first_key, split_depth) == nibble_at(last_key, split_depth)
    {
        split_depth += 1;
    }
    if split_depth == total_depth {
        return build_subtree(entries, key_len, total_depth, start_depth, metrics);
    }

    let mut groups = [(0usize, 0usize); 16];
    let mut group_count = 0usize;
    let mut start = 0usize;
    while start < entries.len() {
        let nibble = nibble_at(entries[start].key, split_depth);
        let mut end = start + 1;
        while end < entries.len() && nibble_at(entries[end].key, split_depth) == nibble {
            end += 1;
        }
        groups[group_count] = (start, end);
        group_count += 1;
        start = end;
    }

    let worker_count = worker_limit.min(group_count);
    let child_depth = split_depth.checked_add(1).ok_or(CanonicalError::IntegerOverflow)?;
    let mut ordered_results = (0..worker_count).map(|_| Vec::new()).collect::<Vec<_>>();
    rayon::scope_fifo(|scope| {
        for (worker_index, result_slot) in ordered_results.iter_mut().enumerate() {
            let group_chunk = &groups[worker_index * group_count / worker_count
                ..(worker_index + 1) * group_count / worker_count];
            // Child budgets sum to the parent budget. A budget above one only
            // occurs when this chunk has one coarse subtree, and strictly shrinks.
            let worker_budget = worker_limit / worker_count
                + usize::from(worker_index < worker_limit % worker_count);
            scope.spawn_fifo(move |_| {
                let _partition_guard = (worker_budget == 1).then(enter_partition);
                let mut results = Vec::with_capacity(group_chunk.len());
                for &(start, end) in group_chunk {
                    let mut partition_metrics = HashMetrics::default();
                    let root = if worker_budget == 1 {
                        build_subtree(
                            &entries[start..end],
                            key_len,
                            total_depth,
                            child_depth,
                            &mut partition_metrics,
                        )
                    } else {
                        build_parallel_root(
                            &entries[start..end],
                            key_len,
                            total_depth,
                            child_depth,
                            worker_budget,
                            &mut partition_metrics,
                            enter_partition,
                        )
                    };
                    results.push((start, root, partition_metrics));
                }
                *result_slot = results;
            });
        }
    });

    let mut children: ChildHashes = [None; 16];
    for (start, result, partition_metrics) in ordered_results.into_iter().flatten() {
        metrics.merge(partition_metrics);
        let nibble = usize::from(nibble_at(entries[start].key, split_depth));
        children[nibble] = Some(result?);
    }
    let mut root = branch_hash(key_len, split_depth, &children, metrics);

    for depth in (start_depth..split_depth).rev() {
        root = unary_branch_hash(key_len, depth, nibble_at(first_key, depth), root, metrics);
    }
    Ok(root)
}

fn multi_map_apply_inner<S: MultiMapNodeSource + ?Sized>(
    previous_root: NodeHash,
    node_source: &S,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
    comparisons: &mut u64,
) -> Result<NodeHash, CanonicalError> {
    let total_depth = total_depth(key_len)?;
    validate_updates(updates, key_len, comparisons)?;

    let empty_root = empty_node_hash(key_len, 0, metrics);
    let previous = (previous_root != empty_root).then_some(previous_root);

    if updates.is_empty() {
        if let Some(hash) = previous {
            verify_root_node(hash, node_source, key_len, total_depth, metrics)?;
        }
        return Ok(previous_root);
    }

    match apply_subtree(previous, node_source, updates, key_len, total_depth, metrics)? {
        Some(hash) => Ok(hash),
        None => Ok(empty_root),
    }
}

#[derive(Clone, Copy)]
struct VerifiedBranch<'a> {
    child_bitmap: u16,
    child_hashes: &'a [NodeHash],
}

#[derive(Clone, Copy)]
enum PreloadedNode<'a> {
    Present(MultiMapNodeView<'a>),
    Missing,
}

enum ApplyTask<'a> {
    Visit {
        previous: Option<NodeHash>,
        loaded: Option<PreloadedNode<'a>>,
        start: usize,
        end: usize,
        depth: u16,
    },
    Combine {
        depth: u16,
        previous: VerifiedBranch<'a>,
        touched_nibbles: [u8; 16],
        touched_count: u8,
    },
}

fn apply_subtree<S: MultiMapNodeSource + ?Sized>(
    previous: Option<NodeHash>,
    node_source: &S,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    total_depth: u16,
    metrics: &mut HashMetrics,
) -> Result<Option<NodeHash>, CanonicalError> {
    let mut tasks = Vec::with_capacity(usize::from(total_depth) + 1);
    let mut results = Vec::new();
    tasks.push(ApplyTask::Visit { previous, loaded: None, start: 0, end: updates.len(), depth: 0 });

    while let Some(task) = tasks.pop() {
        match task {
            ApplyTask::Visit { previous, loaded, start, end, depth } => {
                if depth == total_depth {
                    if end != start + 1 {
                        return Err(CanonicalError::InvalidMultiMapNode);
                    }
                    let update = updates.get(start).ok_or(CanonicalError::InvalidMultiMapNode)?;
                    if let Some(hash) = previous {
                        verify_leaf(hash, node_source, loaded, key_len, update.key, metrics)?;
                    }
                    results.push(
                        update
                            .value
                            .map(|value| leaf_hash(key_len, update.key, value, metrics))
                            .transpose()?,
                    );
                    continue;
                }

                let mut groups = [(0usize, 0usize, 0u8); 16];
                let mut touched_nibbles = [0u8; 16];
                let mut group_count = 0usize;
                let mut group_start = start;
                while group_start < end {
                    let nibble = nibble_at(updates[group_start].key, depth);
                    let mut group_end = group_start + 1;
                    while group_end < end && nibble_at(updates[group_end].key, depth) == nibble {
                        group_end += 1;
                    }
                    groups[group_count] = (group_start, group_end, nibble);
                    touched_nibbles[group_count] = nibble;
                    group_count += 1;
                    group_start = group_end;
                }

                let (verified, loaded_children) = match previous {
                    Some(hash) => verify_branch_for_apply(
                        hash,
                        node_source,
                        loaded,
                        key_len,
                        depth,
                        &touched_nibbles[..group_count],
                        metrics,
                    )?,
                    None => (VerifiedBranch { child_bitmap: 0, child_hashes: &[] }, [None; 16]),
                };

                let child_depth = depth.checked_add(1).ok_or(CanonicalError::IntegerOverflow)?;
                tasks.push(ApplyTask::Combine {
                    depth,
                    previous: verified,
                    touched_nibbles,
                    touched_count: u8::try_from(group_count)
                        .map_err(|_| CanonicalError::IntegerOverflow)?,
                });
                for &(group_start, group_end, nibble) in groups[..group_count].iter().rev() {
                    tasks.push(ApplyTask::Visit {
                        previous: verified_child(verified, nibble)?,
                        loaded: loaded_children[usize::from(nibble)],
                        start: group_start,
                        end: group_end,
                        depth: child_depth,
                    });
                }
            }
            ApplyTask::Combine { depth, previous, touched_nibbles, touched_count } => {
                let touched_count = usize::from(touched_count);
                let result_start = results
                    .len()
                    .checked_sub(touched_count)
                    .ok_or(CanonicalError::InvalidMultiMapNode)?;
                let mut children = expand_children(previous)?;
                for index in 0..touched_count {
                    children[usize::from(touched_nibbles[index])] = results[result_start + index];
                }
                results.truncate(result_start);
                if children.iter().all(Option::is_none) {
                    results.push(None);
                } else {
                    results.push(Some(branch_hash(key_len, depth, &children, metrics)));
                }
            }
        }
    }

    if results.len() != 1 {
        return Err(CanonicalError::InvalidMultiMapNode);
    }
    results.pop().ok_or(CanonicalError::InvalidMultiMapNode)
}

fn verify_root_node(
    requested_hash: NodeHash,
    node_source: &(impl MultiMapNodeSource + ?Sized),
    key_len: u16,
    total_depth: u16,
    metrics: &mut HashMetrics,
) -> Result<(), CanonicalError> {
    if total_depth == 0 {
        verify_leaf_shape(requested_hash, node_source, None, key_len, None, metrics)
    } else {
        verify_branch_for_apply(requested_hash, node_source, None, key_len, 0, &[], metrics)
            .map(drop)
    }
}

fn verify_leaf(
    requested_hash: NodeHash,
    node_source: &(impl MultiMapNodeSource + ?Sized),
    loaded: Option<PreloadedNode<'_>>,
    key_len: u16,
    expected_key: &[u8],
    metrics: &mut HashMetrics,
) -> Result<(), CanonicalError> {
    verify_leaf_shape(requested_hash, node_source, loaded, key_len, Some(expected_key), metrics)
}

fn verify_leaf_shape(
    requested_hash: NodeHash,
    node_source: &(impl MultiMapNodeSource + ?Sized),
    loaded: Option<PreloadedNode<'_>>,
    key_len: u16,
    expected_key: Option<&[u8]>,
    metrics: &mut HashMetrics,
) -> Result<(), CanonicalError> {
    let view = match loaded {
        Some(PreloadedNode::Present(view)) => view,
        Some(PreloadedNode::Missing) => return Err(CanonicalError::MissingMultiMapNode),
        None => load_source_node(node_source, requested_hash)?,
    };
    let MultiMapNodeView::Leaf { key, value } = view else {
        return Err(CanonicalError::InvalidMultiMapNode);
    };
    if key.len() != usize::from(key_len) || expected_key.is_some_and(|expected| expected != key) {
        return Err(CanonicalError::InvalidMultiMapNode);
    }
    let actual =
        leaf_hash(key_len, key, value, metrics).map_err(|_| CanonicalError::InvalidMultiMapNode)?;
    if actual != requested_hash {
        return Err(CanonicalError::InvalidMultiMapNode);
    }
    Ok(())
}

fn verify_branch_for_apply<'source>(
    requested_hash: NodeHash,
    node_source: &'source (impl MultiMapNodeSource + ?Sized),
    loaded: Option<PreloadedNode<'source>>,
    key_len: u16,
    expected_depth: u16,
    touched_nibbles: &[u8],
    metrics: &mut HashMetrics,
) -> Result<(VerifiedBranch<'source>, [Option<PreloadedNode<'source>>; 16]), CanonicalError> {
    let total_depth = total_depth(key_len).map_err(|_| CanonicalError::InvalidMultiMapNode)?;
    let verified =
        verify_branch_shape(requested_hash, node_source, loaded, expected_depth, total_depth)?;
    let actual = branch_hash_view(
        key_len,
        expected_depth,
        verified.child_bitmap,
        verified.child_hashes,
        metrics,
    );
    if actual != requested_hash {
        return Err(CanonicalError::InvalidMultiMapNode);
    }
    let child_depth = expected_depth.checked_add(1).ok_or(CanonicalError::InvalidMultiMapNode)?;
    let mut touched_bitmap = 0u16;
    for nibble in touched_nibbles {
        touched_bitmap |= 1u16 << nibble;
    }

    let mut loaded_children = [None; 16];
    let mut empty_child = None;
    // Touched children are loaded once here and carried into traversal. Missing
    // and untouched children still require the exact-depth canonical-empty
    // digest, whose work is accumulated in `metrics` before any rejection.
    for nibble in 0..16u8 {
        let Some(child_hash) = verified_child(verified, nibble)? else {
            continue;
        };
        if touched_bitmap & (1u16 << nibble) != 0 {
            match load_source_node(node_source, child_hash) {
                Ok(view) => {
                    loaded_children[usize::from(nibble)] = Some(PreloadedNode::Present(view));
                }
                Err(CanonicalError::MissingMultiMapNode) => {
                    let expected_empty =
                        cached_empty_node_hash(&mut empty_child, key_len, child_depth, metrics);
                    if child_hash == expected_empty {
                        return Err(CanonicalError::InvalidMultiMapNode);
                    }
                    loaded_children[usize::from(nibble)] = Some(PreloadedNode::Missing);
                }
                Err(error) => return Err(error),
            }
        } else {
            let expected_empty =
                cached_empty_node_hash(&mut empty_child, key_len, child_depth, metrics);
            if child_hash == expected_empty {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
        }
    }

    Ok((verified, loaded_children))
}

fn cached_empty_node_hash(
    cached: &mut Option<NodeHash>,
    key_len: u16,
    depth: u16,
    metrics: &mut HashMetrics,
) -> NodeHash {
    match *cached {
        Some(hash) => hash,
        None => {
            let hash = empty_node_hash(key_len, depth, metrics);
            *cached = Some(hash);
            hash
        }
    }
}

fn verify_branch_shape<'source>(
    requested_hash: NodeHash,
    node_source: &'source (impl MultiMapNodeSource + ?Sized),
    loaded: Option<PreloadedNode<'source>>,
    expected_depth: u16,
    total_depth: u16,
) -> Result<VerifiedBranch<'source>, CanonicalError> {
    let view = match loaded {
        Some(PreloadedNode::Present(view)) => view,
        Some(PreloadedNode::Missing) => return Err(CanonicalError::MissingMultiMapNode),
        None => load_source_node(node_source, requested_hash)?,
    };
    let MultiMapNodeView::Branch { depth, child_bitmap, child_hashes } = view else {
        return Err(CanonicalError::InvalidMultiMapNode);
    };
    if depth != expected_depth
        || depth >= total_depth
        || child_bitmap == 0
        || child_hashes.len() != child_bitmap.count_ones() as usize
    {
        return Err(CanonicalError::InvalidMultiMapNode);
    }
    Ok(VerifiedBranch { child_bitmap, child_hashes })
}

fn load_source_node<'source>(
    node_source: &'source (impl MultiMapNodeSource + ?Sized),
    requested_hash: NodeHash,
) -> Result<MultiMapNodeView<'source>, CanonicalError> {
    record_boundary(FN_LOAD_NODE);
    let result = node_source.load_node(requested_hash).ok_or(CanonicalError::MissingMultiMapNode);
    record_error_result(FN_LOAD_NODE, result)
}

fn verified_child(
    branch: VerifiedBranch<'_>,
    nibble: u8,
) -> Result<Option<NodeHash>, CanonicalError> {
    let bit = 1u16 << nibble;
    if branch.child_bitmap & bit == 0 {
        return Ok(None);
    }
    let lower_bits = bit.wrapping_sub(1);
    let index = usize::try_from((branch.child_bitmap & lower_bits).count_ones())
        .map_err(|_| CanonicalError::IntegerOverflow)?;
    branch.child_hashes.get(index).copied().map(Some).ok_or(CanonicalError::InvalidMultiMapNode)
}

fn expand_children(branch: VerifiedBranch<'_>) -> Result<ChildHashes, CanonicalError> {
    let mut children: ChildHashes = [None; 16];
    let mut hash_index = 0;
    for (nibble, child) in children.iter_mut().enumerate() {
        if branch.child_bitmap & (1u16 << nibble) != 0 {
            *child = Some(
                branch
                    .child_hashes
                    .get(hash_index)
                    .copied()
                    .ok_or(CanonicalError::InvalidMultiMapNode)?,
            );
            hash_index += 1;
        }
    }
    Ok(children)
}

fn validate_entries(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    comparisons: &mut u64,
) -> Result<(), CanonicalError> {
    for entry in entries {
        *comparisons = comparisons.saturating_add(1);
        if entry.key.len() != usize::from(key_len) {
            return Err(CanonicalError::WrongKeyLength);
        }
    }
    for pair in entries.windows(2) {
        *comparisons = comparisons.saturating_add(1);
        match pair[0].key.cmp(pair[1].key) {
            Ordering::Less => {}
            Ordering::Equal => return Err(CanonicalError::DuplicateKey),
            Ordering::Greater => return Err(CanonicalError::UnsortedKeys),
        }
    }
    for entry in entries {
        u32::try_from(entry.value.len()).map_err(|_| CanonicalError::IntegerOverflow)?;
    }
    Ok(())
}

fn validate_updates(
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    comparisons: &mut u64,
) -> Result<(), CanonicalError> {
    for update in updates {
        *comparisons = comparisons.saturating_add(1);
        if update.key.len() != usize::from(key_len) {
            return Err(CanonicalError::WrongKeyLength);
        }
    }
    for pair in updates.windows(2) {
        *comparisons = comparisons.saturating_add(1);
        match pair[0].key.cmp(pair[1].key) {
            Ordering::Less => {}
            Ordering::Equal => return Err(CanonicalError::DuplicateKey),
            Ordering::Greater => return Err(CanonicalError::UnsortedKeys),
        }
    }
    for update in updates {
        if let Some(value) = update.value {
            u32::try_from(value.len()).map_err(|_| CanonicalError::IntegerOverflow)?;
        }
    }
    Ok(())
}

fn total_depth(key_len: u16) -> Result<u16, CanonicalError> {
    key_len.checked_mul(2).ok_or(CanonicalError::IntegerOverflow)
}

fn nibble_at(key: &[u8], depth: u16) -> u8 {
    #[cfg(test)]
    parallel_root_tests::record_nibble_read();
    let byte = key[usize::from(depth / 2)];
    if depth & 1 == 0 {
        byte >> 4
    } else {
        byte & 0x0f
    }
}

#[derive(Clone, Copy, Default)]
struct HashMetrics {
    bytes: u64,
    operations: u64,
}

impl HashMetrics {
    fn merge(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.operations = self.operations.saturating_add(other.operations);
    }
}

fn hash_slices(parts: &[&[u8]], metrics: &mut HashMetrics) -> NodeHash {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(part);
        metrics.bytes = metrics.bytes.saturating_add(usize_to_u64(part.len()));
    }
    metrics.operations = metrics.operations.saturating_add(1);
    *hasher.finalize().as_bytes()
}

fn empty_node_hash(key_len: u16, depth: u16, metrics: &mut HashMetrics) -> NodeHash {
    hash_slices(&[MULTI_MAP_EMPTY_DOMAIN, &key_len.to_le_bytes(), &depth.to_le_bytes()], metrics)
}

fn leaf_hash(
    key_len: u16,
    key: &[u8],
    value: &[u8],
    metrics: &mut HashMetrics,
) -> Result<NodeHash, CanonicalError> {
    leaf_hash_in_domain(MULTI_MAP_LEAF_DOMAIN, key_len, key, value, metrics)
}

fn leaf_hash_in_domain(
    domain: &[u8],
    key_len: u16,
    key: &[u8],
    value: &[u8],
    metrics: &mut HashMetrics,
) -> Result<NodeHash, CanonicalError> {
    let value_len = u32::try_from(value.len()).map_err(|_| CanonicalError::IntegerOverflow)?;
    #[cfg(test)]
    let _hash_guard = parallel_root_tests::observe_leaf_hash();
    Ok(hash_slices(
        &[domain, &key_len.to_le_bytes(), key, &value_len.to_le_bytes(), value],
        metrics,
    ))
}

fn branch_hash(
    key_len: u16,
    depth: u16,
    children: &ChildHashes,
    metrics: &mut HashMetrics,
) -> NodeHash {
    branch_hash_in_domain(MULTI_MAP_BRANCH_DOMAIN, key_len, depth, children, metrics)
}

fn branch_hash_in_domain(
    domain: &[u8],
    key_len: u16,
    depth: u16,
    children: &ChildHashes,
    metrics: &mut HashMetrics,
) -> NodeHash {
    let mut child_bitmap = 0u16;
    for (nibble, child) in children.iter().enumerate() {
        if child.is_some() {
            child_bitmap |= 1u16 << nibble;
        }
    }

    let mut hasher = blake3::Hasher::new();
    hash_update(&mut hasher, domain, metrics);
    hash_update(&mut hasher, &key_len.to_le_bytes(), metrics);
    hash_update(&mut hasher, &depth.to_le_bytes(), metrics);
    hash_update(&mut hasher, &child_bitmap.to_le_bytes(), metrics);
    for child_hash in children.iter().flatten() {
        hash_update(&mut hasher, child_hash, metrics);
    }
    metrics.operations = metrics.operations.saturating_add(1);
    *hasher.finalize().as_bytes()
}

fn branch_hash_view(
    key_len: u16,
    depth: u16,
    child_bitmap: u16,
    child_hashes: &[NodeHash],
    metrics: &mut HashMetrics,
) -> NodeHash {
    let mut hasher = blake3::Hasher::new();
    hash_update(&mut hasher, MULTI_MAP_BRANCH_DOMAIN, metrics);
    hash_update(&mut hasher, &key_len.to_le_bytes(), metrics);
    hash_update(&mut hasher, &depth.to_le_bytes(), metrics);
    hash_update(&mut hasher, &child_bitmap.to_le_bytes(), metrics);
    for child_hash in child_hashes {
        hash_update(&mut hasher, child_hash, metrics);
    }
    metrics.operations = metrics.operations.saturating_add(1);
    *hasher.finalize().as_bytes()
}

fn unary_branch_hash(
    key_len: u16,
    depth: u16,
    nibble: u8,
    child_hash: NodeHash,
    metrics: &mut HashMetrics,
) -> NodeHash {
    let mut preimage = [0u8; MULTI_MAP_UNARY_BRANCH_PREIMAGE_LEN];
    let key_len_offset = MULTI_MAP_BRANCH_DOMAIN.len();
    let depth_offset = key_len_offset + core::mem::size_of::<u16>();
    let bitmap_offset = depth_offset + core::mem::size_of::<u16>();
    let child_offset = bitmap_offset + core::mem::size_of::<u16>();
    preimage[..key_len_offset].copy_from_slice(MULTI_MAP_BRANCH_DOMAIN);
    preimage[key_len_offset..depth_offset].copy_from_slice(&key_len.to_le_bytes());
    preimage[depth_offset..bitmap_offset].copy_from_slice(&depth.to_le_bytes());
    preimage[bitmap_offset..child_offset].copy_from_slice(&(1u16 << nibble).to_le_bytes());
    preimage[child_offset..].copy_from_slice(&child_hash);
    metrics.bytes = metrics.bytes.saturating_add(usize_to_u64(preimage.len()));
    metrics.operations = metrics.operations.saturating_add(1);
    *blake3::hash(&preimage).as_bytes()
}

fn hash_update(hasher: &mut blake3::Hasher, bytes: &[u8], metrics: &mut HashMetrics) {
    hasher.update(bytes);
    metrics.bytes = metrics.bytes.saturating_add(usize_to_u64(bytes.len()));
}

fn record_boundary(function_id: &'static str) {
    emit_diagnostic(diag_record(function_id, None, None, None));
}

fn record_error(function_id: &'static str, error: CanonicalError) {
    emit_error_diagnostic(diag_record(function_id, Some(error.code()), None, None));
}

fn record_counter(function_id: &'static str, counter_id: &'static str, value: u64) {
    emit_diagnostic(diag_record(function_id, None, Some(counter_id), Some(value)));
}

fn record_hash_metrics(function_id: &'static str, metrics: HashMetrics) {
    record_counter(function_id, HASH_BYTES_COUNTER, metrics.bytes);
    record_counter(function_id, HASH_OPERATION_COUNTER, metrics.operations);
}

fn record_error_result<T>(
    function_id: &'static str,
    result: Result<T, CanonicalError>,
) -> Result<T, CanonicalError> {
    if let Err(error) = result {
        record_error(function_id, error);
    }
    result
}

const fn diag_record(
    function_id: &'static str,
    error_code: Option<&'static str>,
    counter_id: Option<&'static str>,
    counter_value: Option<u64>,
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
        code_hash: None,
        error_code,
        counter_id,
        counter_value,
    }
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod parallel_root_tests;
