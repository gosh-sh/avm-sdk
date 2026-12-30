#![forbid(unsafe_code)]

//! Canonical AVM block types, account-body delta construction, and zero-copy resolution.

#[cfg(test)]
extern crate self as avm_block;

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use avm_account_codec::EncodedAccountImage;
use avm_account_codec::OwnedAvmAccount;
use avm_account_codec::VerifiedAccountImage;
use avm_canonical::HashDomain;
use avm_code_registry::CodeRegistryDelta;
use avm_config::AvmExecutionConfig;
use avm_config::ConfigSnapshot;
use avm_event_ring::EventRingUpdatePlan;
use avm_external_ingress::BmPaidIngressDelta;
use avm_external_ingress::BM_AUTH_TOKEN_LEN;
use avm_state_index::AccountInfoOp;
use avm_state_index::AvmStateCommitment;
use avm_state_index::StateUpdatePlan;
use avm_types::AccountAddress;
use avm_types::AccountHash;
use avm_types::AvmAmount;
use avm_types::CurrencyId;
use avm_types::DiagRecord;
use avm_types::MessageHash;
use avm_types::ThreadId;

#[cfg(test)]
mod chunk_framing_tests;
#[cfg(test)]
mod creation_authorization_tests;
#[cfg(test)]
mod economics_section_tests;
#[cfg(test)]
mod error_order_tests;
mod snapshot_cut;
mod verified_outbounds;
#[allow(dead_code)]
mod wire;

pub use snapshot_cut::encode_snapshot_cut_manifest_v1;
pub use snapshot_cut::parse_snapshot_cut_manifest_v1;
pub use snapshot_cut::AvmSnapshotCutManifestV1;
pub use snapshot_cut::AvmSnapshotCutMemberV1;
pub use verified_outbounds::VerifiedMessageQueueDelta;
pub use verified_outbounds::VerifiedMessageQueueDeltaBuilder;

const DIAG_TARGET: &str = "avm.block";
const BUILD_ACCOUNT_BODY_DELTA_FUNCTION: &str = "avm-block.build_account_body_delta";
const RESOLVE_ACCOUNT_BODY_DELTA_FUNCTION: &str = "avm-block.resolve_account_body_delta";
const BUILD_APPLY_SEGMENT_FUNCTION: &str = "avm-block.build_apply_segment";
const BUILD_VERIFIED_EVENT_LOG_SEGMENT_FUNCTION: &str =
    "avm-block.build_apply_segment_with_verified_event_log";
const BUILD_AVM_BLOCK_PART_FUNCTION: &str = "avm-block.build_avm_block_part";
const PARSE_AVM_BLOCK_PART_FUNCTION: &str = "avm-block.parse_avm_block_part";
const VALIDATE_CANDIDATE_AVM_BLOCK_PART_FUNCTION: &str =
    "avm-block.validate_candidate_avm_block_part";
const VALIDATE_VERIFIER_AVM_BLOCK_PART_FUNCTION: &str =
    "avm-block.validate_verifier_avm_block_part";
const VERIFY_AVM_BLOCK_COMMITMENT_FUNCTION: &str = "avm-block.verify_avm_block_commitment";
const EVENT_RECORD_COMMITMENT_FUNCTION: &str = "avm-block.event_record_commitment";
const BUILD_EVENT_INCLUSION_PATH_FUNCTION: &str = "avm-block.build_event_inclusion_path";
const VERIFY_EVENT_INCLUSION_PATH_FUNCTION: &str = "avm-block.verify_event_inclusion_path";
const LOOKUP_PRODUCED_INTERNAL_MESSAGE_BUNDLE_FUNCTION: &str =
    "avm-block.lookup_produced_internal_message_bundle";

/// The flags byte of a code deploy account image: `CodeDeploy` and no `rent`
/// presence bit (addressing-and-account-state.md, `AvmAccountRecord`).
const CODE_DEPLOY_ACCOUNT_FLAGS: u8 = 0x02;
const MANIFEST_HEADER_LEN: usize = 16;
const CHUNK_HASH_LEN: usize = 32;
const CHANGED_CHUNK_RECORD_LEN: usize = 48;
const TEMPORARY_CHANGED_INDEX_LEN: usize = 4;
const BLOCK_HEADER_LEN: usize = 336;
const SECTION_DIRECTORY_ENTRY_LEN: usize = 56;
const ACCOUNT_BODY_DELTA_LEN: usize = 82;
const CHANGED_CHUNK_COUNT_LEN: usize = 4;
const CONSUMED_MESSAGE_RANGE_LEN: usize = 68;
const CONSUMED_MESSAGE_RECORD_LEN: usize = 12;
const SAME_BLOCK_MESSAGE_RECORD_LEN: usize = 120;
const ECONOMICS_RECORD_LEN: usize = 120;
const SYSTEM_MINT_REASON: u16 = 14;
const CONTRACT_BURN_REASON: u16 = 16;
const ACCOUNT_LIMIT_BURN_REASON: u16 = 17;
const BM_PAID_INGRESS_RECORD_LEN: usize = 40;

#[cfg(test)]
mod test_decode_counts {
    std::thread_local! {
        pub(crate) static ECONOMICS_RECORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(crate) static MINT_CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(crate) static DAPP_GROUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(crate) static HEADER_COMMITMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(crate) static LOCAL_DESTINATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OffsetIndependentEncodeCounts {
    account_index: usize,
    economics: usize,
    bm_paid_ingress: usize,
}

#[cfg(test)]
mod test_encode_counts {
    use std::cell::Cell;

    use super::OffsetIndependentEncodeCounts;

    std::thread_local! {
        static COUNTS: Cell<OffsetIndependentEncodeCounts> =
            const { Cell::new(OffsetIndependentEncodeCounts {
                account_index: 0,
                economics: 0,
                bm_paid_ingress: 0,
            }) };
    }

    pub(super) fn reset() {
        COUNTS.set(OffsetIndependentEncodeCounts::default());
    }

    pub(super) fn record_account_index() {
        COUNTS.with(|cell| {
            let mut counts = cell.get();
            counts.account_index += 1;
            cell.set(counts);
        });
    }

    pub(super) fn record_economics() {
        COUNTS.with(|cell| {
            let mut counts = cell.get();
            counts.economics += 1;
            cell.set(counts);
        });
    }

    pub(super) fn record_bm_paid_ingress() {
        COUNTS.with(|cell| {
            let mut counts = cell.get();
            counts.bm_paid_ingress += 1;
            cell.set(counts);
        });
    }

    pub(super) fn snapshot() -> OffsetIndependentEncodeCounts {
        COUNTS.get()
    }
}

#[cfg(test)]
mod test_full_image_hash_counts {
    use std::cell::Cell;

    std::thread_local! {
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn reset() {
        COUNT.set(0);
    }

    pub(super) fn record() {
        COUNT.set(COUNT.get() + 1);
    }

    pub(super) fn snapshot() -> usize {
        COUNT.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountBodyDelta<'a> {
    pub old_account_hash: AccountHash,
    pub new_account_hash: AccountHash,
    pub representation: AccountBodyDeltaRepresentation,
    pub payload: AccountBodyDeltaPayload<'a>,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountBodyDeltaRepresentation {
    FullImage = 0,
    ChunkDelta = 1,
    ImageRanges = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountBodyDeltaPayload<'a> {
    FullImage {
        canonical_bytes: &'a [u8],
    },
    ChunkDelta {
        manifest_bytes: &'a [u8],
        changed_chunk_count: u32,
        changed_chunks_bytes: &'a [u8],
    },
    /// The new image of one chunk as its canonical `ChunkRangeSet` over the
    /// previous image (`avm-block.md`, `ImageRanges` payload).
    ImageRanges {
        new_image_len: u32,
        ranges: &'a [u8],
    },
}

/// Owned canonical AVM block payload and its wrapper commitment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvmBlockPart {
    pub canonical_bytes: AvmBlockBytes,
    pub commitment: AvmBlockCommitment,
}

/// Owned canonical AVM block bytes constructed under the active size bound.
///
/// The payload is construction-private until canonical block builders are
/// implemented.
///
/// ```compile_fail
/// let _ = avm_block::AvmBlockBytes(Vec::new());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvmBlockBytes(Vec<u8>);

impl AsRef<[u8]> for AvmBlockBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl AvmBlockBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

/// Parsed fixed AVM block header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvmBlockHeader {
    pub config_hash: [u8; 32],
    pub routing_view_id: [u8; 32],
    pub previous_state_commitment: AvmStateCommitment,
    pub next_state_commitment: AvmStateCommitment,
    pub avm_block_byte_root: [u8; 32],
    pub event_proof_root: [u8; 32],
}

/// BLAKE3 commitment consumed by the containing block or proof wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvmBlockCommitment(pub [u8; 32]);

impl AsRef<[u8; 32]> for AvmBlockCommitment {
    fn as_ref(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Base-profile AVM block section kinds in canonical directory order.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SectionKind {
    AccountDappGroups = 0x0001,
    AccountUpdates = 0x0002,
    AccountBodyDeltas = 0x0003,
    MessageQueueDelta = 0x0004,
    ProducedInternalMessageBundles = 0x0005,
    EventLog = 0x0006,
    InternalEventRingDelta = 0x0007,
    CodeRegistryDelta = 0x0008,
    EconomicsDelta = 0x0009,
    BmPaidIngressDelta = 0x000A,
    StateCheckpointRecords = 0x000B,
    CodeDeployRecords = 0x000C,
}

/// The sole top-level locator for one canonical block section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionDirectoryEntry {
    pub section_kind: SectionKind,
    pub flags: u16,
    pub item_count: u32,
    pub offset: u64,
    pub byte_len: u64,
    pub section_byte_root: [u8; 32],
}

/// Full snapshot commitment used by checkpoint verification and activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvmSnapshotStateCommitment(pub [u8; 32]);

/// One optional checkpoint record carried by an AVM block part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateCheckpointRecord {
    Commit(StateCheckpointCommitRecord),
    Reveal(StateCheckpointRevealRecord),
}

/// Canonical checkpoint-commit record fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateCheckpointCommitRecord {
    pub record_kind: u8,
    pub checkpoint_block_id: [u8; 32],
    pub checkpoint_height: u64,
    pub snapshot_state_commitment: AvmSnapshotStateCommitment,
    pub snapshot_manifest_hash: [u8; 32],
    pub state_format_version: u32,
    pub snapshot_total_bytes: u64,
    pub snapshot_chunk_count: u64,
    pub config_hash: [u8; 32],
    pub routing_view_id: [u8; 32],
}

/// Canonical checkpoint-reveal record fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateCheckpointRevealRecord {
    pub record_kind: u8,
    pub commit_hash: [u8; 32],
    pub checkpoint_block_id: [u8; 32],
    pub checkpoint_height: u64,
    pub snapshot_state_commitment: AvmSnapshotStateCommitment,
    pub snapshot_manifest_hash: [u8; 32],
    pub outer_attestation_commitment: [u8; 32],
}

/// One record of the `CodeDeployRecords` section with its payload
/// (`avm-block.md` "Code Deploy Records"). The section encodes
/// `payload_offset` and `payload_len` from the position of `payload` in its
/// `payload_blob`; `record_kind` and `detail` keep their wire values, which
/// `avm-deploy-upgrade` interprets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeDeployRecord<'a> {
    pub record_kind: u8,
    pub detail: u8,
    pub function_count: u16,
    pub dst_account_address: AccountAddress,
    pub code_hash: [u8; 32],
    pub code_len: u32,
    pub created_at: u32,
    pub producer_id: [u8; 32],
    pub payload: &'a [u8],
}

/// Canonical block-state transition over AVM message queues.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageQueueDelta<'a> {
    pub routing_view_id: [u8; 32],
    pub consumed_ranges: Vec<ConsumedIncomingMessageRange<'a>>,
    pub same_block_local_messages: SameBlockLocalMessagePayload<'a>,
    pub produced_internal_message_bundles: Vec<ProducedInternalMessageBundle>,
    /// Present exactly when a consumed record is an external message.
    pub external_ingress: ExternalIngressSubsection,
}

/// Attribution index of an external consumed without a BM token.
pub const UNATTRIBUTED_EXTERNAL: u32 = u32::MAX;

/// External ingress evidence of a queue delta that consumes externals: the BM
/// tokens its externals were attributed to, referenced by compact index.
/// Replay nonces are derived from the consumed external
/// bytes, not carried.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalIngressSubsection {
    /// Canonical `BmAuthToken` bytes, strictly ascending, each referenced.
    pub bm_tokens: Vec<[u8; BM_AUTH_TOKEN_LEN]>,
    /// Token index per consumed external in canonical range/record order, or
    /// [`UNATTRIBUTED_EXTERNAL`].
    pub attributions: Vec<u32>,
}

const EXTERNAL_INGRESS_HEADER_LEN: usize = 8;

impl ExternalIngressSubsection {
    pub fn is_empty(&self) -> bool {
        self.bm_tokens.is_empty() && self.attributions.is_empty()
    }

    fn encoded_len(&self) -> Option<usize> {
        if self.is_empty() {
            return Some(0);
        }
        self.bm_tokens
            .len()
            .checked_mul(BM_AUTH_TOKEN_LEN)?
            .checked_add(self.attributions.len().checked_mul(4)?)?
            .checked_add(EXTERNAL_INGRESS_HEADER_LEN)
    }

    fn encode_into(&self, bytes: &mut Vec<u8>) -> Result<(), AvmBlockError> {
        if self.is_empty() {
            return Ok(());
        }
        let count = |len: usize| {
            u32::try_from(len)
                .map(u32::to_le_bytes)
                .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)
        };
        bytes.extend_from_slice(&count(self.bm_tokens.len())?);
        bytes.extend_from_slice(&count(self.attributions.len())?);
        for token in &self.bm_tokens {
            bytes.extend_from_slice(token);
        }
        for attribution in &self.attributions {
            bytes.extend_from_slice(&attribution.to_le_bytes());
        }
        Ok(())
    }

    /// Parses the subsection at the start of `bytes`; returns it and its length.
    fn parse(bytes: &[u8]) -> Result<(Self, usize), AvmBlockError> {
        let error = AvmBlockError::InvalidMessageQueueDelta;
        let count = |offset| {
            read_u32(bytes, offset, error)
                .and_then(|count| usize::try_from(count).map_err(|_| error))
        };
        let (token_count, attribution_count) = (count(0)?, count(4)?);
        let tokens_end = token_count
            .checked_mul(BM_AUTH_TOKEN_LEN)
            .and_then(|len| len.checked_add(EXTERNAL_INGRESS_HEADER_LEN))
            .ok_or(error)?;
        let end = attribution_count
            .checked_mul(4)
            .and_then(|len| len.checked_add(tokens_end))
            .ok_or(error)?;
        if end > bytes.len() {
            return Err(error);
        }
        // Exact-size buffers: collecting through `Result` would grow them by
        // doubling.
        let mut bm_tokens = Vec::with_capacity(token_count);
        for chunk in
            bytes[EXTERNAL_INGRESS_HEADER_LEN..tokens_end].as_chunks::<BM_AUTH_TOKEN_LEN>().0.iter()
        {
            bm_tokens.push(*chunk);
        }
        let mut attributions = Vec::with_capacity(attribution_count);
        for chunk in bytes[tokens_end..end].as_chunks::<4>().0.iter() {
            attributions.push(read_u32(chunk, 0, error)?);
        }
        Ok((Self { bm_tokens, attributions }, end))
    }
}

/// One consecutive consumed-message range for an account queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumedIncomingMessageRange<'a> {
    pub account_address: AccountAddress,
    pub first_queue_seq: u64,
    pub count: u32,
    /// The pending records after the `count` consumed ones that the accepted
    /// AccountBatch units of the block selected without consuming them; `0`
    /// for every range but the last of such a destination (avm-block.md
    /// `ConsumedIncomingMessageRange`).
    pub read_tail: u32,
    pub payload: ConsumedIncomingMessageRangePayload<'a>,
}

/// Canonical consumed-message records and their shared borrowed byte blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumedIncomingMessageRangePayload<'a> {
    pub records: Vec<ConsumedIncomingMessageRecord>,
    pub message_bytes_blob: &'a [u8],
}

/// One locator into a consumed-message range shared byte blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsumedIncomingMessageRecord {
    pub message_kind: u8,
    pub flags: u8,
    pub byte_offset: u32,
    pub byte_len: u32,
}

/// Same-block messages stored once for consumption by later executions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SameBlockLocalMessagePayload<'a> {
    pub record_count: u32,
    pub records: Vec<SameBlockLocalMessageRecord>,
    pub message_bytes_blob: &'a [u8],
}

/// One same-block message locator and its producer/consumer ordering witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SameBlockLocalMessageRecord {
    pub flags: u8,
    pub reserved: [u8; 3],
    pub producer_execution_ordinal: u32,
    pub producer_output_ordinal: u32,
    pub consumer_execution_ordinal: u32,
    pub dst_account_address: AccountAddress,
    pub message_hash: MessageHash,
    pub byte_offset: u32,
    pub byte_len: u32,
}

/// Owned produced internal messages grouped for one destination thread slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducedInternalMessageBundle {
    pub dst_thread_slot: u16,
    pub source_thread_id: ThreadId,
    pub source_block_id: [u8; 32],
    pub message_count: u32,
    pub message_offsets: Vec<u32>,
    pub message_bytes_blob: Vec<u8>,
}

/// Borrowed locator over one verified produced-message bundle payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProducedInternalMessageBundleView<'a> {
    pub dst_thread_slot: u16,
    pub source_thread_id: ThreadId,
    pub source_block_id: [u8; 32],
    pub message_count: u32,
    pub bundle_hash: [u8; 32],
    pub message_offsets_bytes: &'a [u8],
    pub message_bytes_blob: &'a [u8],
}

/// One destination-thread directory entry for produced internal messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProducedInternalMessageBundleEntry {
    pub dst_thread_slot: u16,
    pub message_count: u32,
    pub payload_offset: u64,
    pub payload_len: u64,
    pub bundle_hash: [u8; 32],
}

/// Block-owned canonical economics records produced by an upstream materializer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EconomicsDelta {
    pub records: Vec<EconomicsDeltaRecord>,
}

/// One pure economics value serialized by the AVM block owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EconomicsDeltaRecord {
    pub account_address: AccountAddress,
    pub currency_id: CurrencyId,
    pub debit_amount: AvmAmount,
    pub credit_amount: AvmAmount,
    pub burn_amount: AvmAmount,
    pub reason: u16,
}

/// One final block-owned account-index transition resolved to its full address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountUpdate {
    pub address: AccountAddress,
    pub op: AccountInfoOp,
    pub flags: u8,
    pub body_delta_index: Option<u32>,
    pub last_trans_lt: u64,
}

/// Borrowed producer inputs or parsed canonical section views for one apply.
///
/// Producer values retain their owner-validated plans by reference. Parsed
/// values retain only block-owned byte views and decoded boundary locators;
/// they never manufacture private state-index or event-ring plans.
pub struct AvmApplySegment<'a> {
    source: ApplySegmentSource<'a>,
}

enum ApplySegmentSource<'a> {
    Producer(ProducerApplySegment<'a>),
    Parsed(Box<ParsedApplySegment<'a>>),
}

struct ProducerApplySegment<'a> {
    account_body_deltas: &'a [AccountBodyDelta<'a>],
    account_index_delta: &'a StateUpdatePlan,
    message_queue_delta: &'a MessageQueueDelta<'a>,
    produced_bundle_shape: wire::ProducedBundleShapeProof<'a>,
    code_registry_delta: &'a CodeRegistryDelta<'a>,
    internal_event_ring_delta: &'a EventRingUpdatePlan,
    economics_delta: &'a EconomicsDelta,
    bm_paid_ingress_delta: &'a [BmPaidIngressDelta],
    event_log_capnp: &'a [u8],
    verified_event_log: Option<&'a avm_event_capnp_codec::VerifiedEventLog>,
    verified_message_config: Option<&'a AvmExecutionConfig>,
    encoded_sections: Box<EncodedProducerSections>,
}

struct EncodedProducerSections {
    account_index: wire::EncodedAccountIndexSections,
    internal_event_ring: Vec<u8>,
    ring_config: AvmExecutionConfig,
    economics: Vec<u8>,
    bm_paid_ingress: Vec<u8>,
}

#[derive(Clone, Copy)]
enum OffsetIndependentSectionSource {
    Retained,
    #[cfg(test)]
    Reencode,
    #[cfg(test)]
    LegacyMessageSections,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountCreationAuthorization {
    DurableDeploy { queue_seq: u64 },
    LocalDeploy,
    InitExecuted,
}

struct ParsedApplySegment<'a> {
    wire_block: wire::WireBlockPart<'a>,
    account_updates: Vec<AccountUpdate>,
    account_body_deltas: Vec<AccountBodyDelta<'a>>,
    account_image_proofs:
        std::sync::OnceLock<Vec<Option<avm_account_codec::VerifiedAccountImage<'a>>>>,
    message_queue_delta: MessageQueueDelta<'a>,
    message_queue_shape_limits: wire::MessageQueueShapeLimits,
    bm_token_ids: Vec<[u8; 32]>,
    creation_authorizations: HashMap<[u8; 64], AccountCreationAuthorization>,
    event_log_capnp: &'a [u8],
    event_records: Vec<&'a [u8]>,
    internal_event_ring_updates: Vec<wire::InternalEventRingUpdateView<'a>>,
    code_registry_delta: Option<CodeRegistryDelta<'a>>,
    produced_bundle_directory: Option<wire::ProducedBundleDirectoryView<'a>>,
    economics_delta: EconomicsDelta,
    system_mint_indices: Vec<usize>,
    bm_paid_ingress_delta: Vec<BmPaidIngressDelta>,
}

impl fmt::Debug for AvmApplySegment<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = match &self.source {
            ApplySegmentSource::Producer(_) => "producer",
            ApplySegmentSource::Parsed(_) => "parsed",
        };
        formatter.debug_struct("AvmApplySegment").field("source", &source).finish_non_exhaustive()
    }
}

impl<'a> AvmApplySegment<'a> {
    pub fn account_updates(&self) -> impl Iterator<Item = AccountUpdate> + '_ {
        let (producer_updates, parsed_updates) = match &self.source {
            ApplySegmentSource::Producer(segment) => {
                (segment.account_index_delta.account_delta.as_slice(), &[][..])
            }
            ApplySegmentSource::Parsed(segment) => (&[][..], segment.account_updates.as_slice()),
        };
        producer_updates
            .iter()
            .map(|update| AccountUpdate {
                address: update.address,
                op: update.op,
                flags: 0,
                body_delta_index: update.body_delta_index,
                last_trans_lt: update.last_trans_lt,
            })
            .chain(parsed_updates.iter().copied())
    }

    pub fn account_body_deltas(&self) -> &[AccountBodyDelta<'a>] {
        match &self.source {
            ApplySegmentSource::Producer(segment) => segment.account_body_deltas,
            ApplySegmentSource::Parsed(segment) => &segment.account_body_deltas,
        }
    }

    /// Borrows the immutable image proof retained by candidate validation.
    pub fn verified_account_image(
        &self,
        body_delta_index: usize,
    ) -> Option<&avm_account_codec::VerifiedAccountImage<'a>> {
        match &self.source {
            ApplySegmentSource::Parsed(segment) => {
                segment.account_image_proofs.get()?.get(body_delta_index)?.as_ref()
            }
            ApplySegmentSource::Producer(_) => None,
        }
    }

    pub fn message_queue_delta(&self) -> &MessageQueueDelta<'a> {
        match &self.source {
            ApplySegmentSource::Producer(segment) => segment.message_queue_delta,
            ApplySegmentSource::Parsed(segment) => &segment.message_queue_delta,
        }
    }

    /// Looks up a consumed deploy or an `InitExecuted` record in the parsed
    /// block. Candidate staging decides whether the parent account needs one.
    pub fn account_creation_authorization(
        &self,
        address: AccountAddress,
    ) -> Option<AccountCreationAuthorization> {
        match &self.source {
            ApplySegmentSource::Parsed(segment) => {
                segment.creation_authorizations.get(&account_address_bytes(address)).copied()
            }
            ApplySegmentSource::Producer(_) => None,
        }
    }

    pub fn economics_delta(&self) -> &EconomicsDelta {
        match &self.source {
            ApplySegmentSource::Producer(segment) => segment.economics_delta,
            ApplySegmentSource::Parsed(segment) => &segment.economics_delta,
        }
    }

    pub fn bm_paid_ingress_delta(&self) -> &[BmPaidIngressDelta] {
        match &self.source {
            ApplySegmentSource::Producer(segment) => segment.bm_paid_ingress_delta,
            ApplySegmentSource::Parsed(segment) => &segment.bm_paid_ingress_delta,
        }
    }

    /// The BM ids in the parsed queue's canonical token-table order.
    pub fn received_bm_token_ids(&self) -> Option<&[[u8; 32]]> {
        match &self.source {
            ApplySegmentSource::Parsed(segment) => Some(&segment.bm_token_ids),
            ApplySegmentSource::Producer(_) => None,
        }
    }

    pub fn event_log_capnp(&self) -> &'a [u8] {
        match &self.source {
            ApplySegmentSource::Producer(segment) => segment.event_log_capnp,
            ApplySegmentSource::Parsed(segment) => segment.event_log_capnp,
        }
    }

    pub fn account_index_delta(&self) -> Option<&StateUpdatePlan> {
        match &self.source {
            ApplySegmentSource::Producer(segment) => Some(segment.account_index_delta),
            ApplySegmentSource::Parsed(_) => None,
        }
    }

    pub fn code_registry_delta(&self) -> Option<&CodeRegistryDelta<'a>> {
        match &self.source {
            ApplySegmentSource::Producer(segment) => Some(segment.code_registry_delta),
            ApplySegmentSource::Parsed(segment) => segment.code_registry_delta.as_ref(),
        }
    }

    pub fn internal_event_ring_delta(&self) -> Option<&EventRingUpdatePlan> {
        match &self.source {
            ApplySegmentSource::Producer(segment) => Some(segment.internal_event_ring_delta),
            ApplySegmentSource::Parsed(_) => None,
        }
    }

    pub fn internal_event_ring_records(&self) -> Option<&[avm_event_ring::RingRecordUpdate<'a>]> {
        match &self.source {
            ApplySegmentSource::Parsed(segment) => Some(&segment.internal_event_ring_updates),
            ApplySegmentSource::Producer(_) => None,
        }
    }

    pub fn event_records(&self) -> Option<&[&'a [u8]]> {
        match &self.source {
            ApplySegmentSource::Parsed(segment) => Some(&segment.event_records),
            ApplySegmentSource::Producer(_) => None,
        }
    }

    pub fn section_bytes(&self, kind: SectionKind) -> Option<&'a [u8]> {
        match &self.source {
            ApplySegmentSource::Producer(_) => None,
            ApplySegmentSource::Parsed(segment) => {
                block_section(segment.wire_block.bytes, &segment.wire_block.section_directory, kind)
                    .ok()
                    .flatten()
                    .map(|(_, bytes)| bytes)
            }
        }
    }
}

/// Parsed borrowed AVM block part. All payload data ultimately borrows `bytes`.
pub struct VerifiedAvmBlockPart<'a> {
    pub bytes: &'a [u8],
    pub header: AvmBlockHeader,
    pub section_directory: Vec<SectionDirectoryEntry>,
    pub apply_segment: AvmApplySegment<'a>,
    pub state_checkpoint_records: Vec<StateCheckpointRecord>,
    pub code_deploy_records: Vec<CodeDeployRecord<'a>>,
    pub commitment: AvmBlockCommitment,
}

impl fmt::Debug for VerifiedAvmBlockPart<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VerifiedAvmBlockPart")
            .field("bytes", &self.bytes.len())
            .field("header", &self.header)
            .field("section_directory", &self.section_directory)
            .field("apply_segment", &self.apply_segment)
            .field("state_checkpoint_records", &self.state_checkpoint_records)
            .field("code_deploy_records", &self.code_deploy_records.len())
            .field("commitment", &self.commitment)
            .finish()
    }
}

pub struct AccountBodyDeltaHandoff {
    old_account_hash: AccountHash,
    new_account_hash: AccountHash,
    representation: AccountBodyDeltaRepresentation,
    payload: AccountBodyDeltaHandoffPayload,
}

enum AccountBodyDeltaHandoffPayload {
    FullImage,
    ChunkDelta {
        payload_bytes: Vec<u8>,
        manifest_range: Range<usize>,
        changed_chunks_range: Range<usize>,
        changed_chunk_count: u32,
    },
    /// `new_image_len` then the `ChunkRangeSet`.
    ImageRanges {
        payload_bytes: Vec<u8>,
    },
}

impl fmt::Debug for AccountBodyDeltaHandoff {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("AccountBodyDeltaHandoff").finish_non_exhaustive()
    }
}

/// Why the bytes or the contents of a block part are wrong. Every caller reads
/// an error as a verdict on the block, so refused memory is not one: a
/// reservation that fails ends the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvmBlockError {
    InvalidHeader,
    InvalidSectionDirectory,
    InvalidSectionRoot,
    InvalidEventProofRoot,
    InvalidAccountBodyDelta,
    InvalidMessageQueueDelta,
    InvalidEventLog,
    InvalidStateCheckpointRecord,
    InvalidCodeDeployRecord,
    InvalidCommitment,
}

pub fn build_account_body_delta(
    previous: Option<&VerifiedAccountImage<'_>>,
    next: &EncodedAccountImage<'_>,
    scratch: &mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<AccountBodyDeltaHandoff, AvmBlockError> {
    record_boundary(BUILD_ACCOUNT_BODY_DELTA_FUNCTION);
    let result = build_account_body_delta_inner(previous, next, scratch, config);
    record_result(BUILD_ACCOUNT_BODY_DELTA_FUNCTION, &result);
    result
}

pub fn resolve_account_body_delta<'a>(
    handoff: &'a AccountBodyDeltaHandoff,
    next_owned_account: &'a OwnedAvmAccount,
) -> Result<AccountBodyDelta<'a>, AvmBlockError> {
    record_boundary(RESOLVE_ACCOUNT_BODY_DELTA_FUNCTION);
    let result = resolve_account_body_delta_inner(handoff, next_owned_account);
    record_result(RESOLVE_ACCOUNT_BODY_DELTA_FUNCTION, &result);
    result
}

#[allow(clippy::too_many_arguments)]
pub fn build_apply_segment<'a>(
    account_body_deltas: &'a [AccountBodyDelta<'a>],
    account_index_delta: &'a StateUpdatePlan,
    message_queue_delta: &'a MessageQueueDelta<'a>,
    code_registry_delta: &'a CodeRegistryDelta<'a>,
    internal_event_ring_delta: &'a EventRingUpdatePlan,
    economics_delta: &'a EconomicsDelta,
    bm_paid_ingress_delta: &'a [BmPaidIngressDelta],
    event_log_capnp: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<AvmApplySegment<'a>, AvmBlockError> {
    record_boundary(BUILD_APPLY_SEGMENT_FUNCTION);
    let result = build_apply_segment_inner(
        account_body_deltas,
        account_index_delta,
        message_queue_delta,
        code_registry_delta,
        internal_event_ring_delta,
        economics_delta,
        bm_paid_ingress_delta,
        event_log_capnp,
        None,
        None,
        config,
    );
    record_result(BUILD_APPLY_SEGMENT_FUNCTION, &result);
    result
}

#[allow(clippy::too_many_arguments)]
pub fn build_apply_segment_with_verified_event_log<'a>(
    account_body_deltas: &'a [AccountBodyDelta<'a>],
    account_index_delta: &'a StateUpdatePlan,
    message_queue_delta: &'a MessageQueueDelta<'a>,
    code_registry_delta: &'a CodeRegistryDelta<'a>,
    internal_event_ring_delta: &'a EventRingUpdatePlan,
    economics_delta: &'a EconomicsDelta,
    bm_paid_ingress_delta: &'a [BmPaidIngressDelta],
    event_log: Option<&'a avm_event_capnp_codec::VerifiedEventLog>,
    config: &AvmExecutionConfig,
) -> Result<AvmApplySegment<'a>, AvmBlockError> {
    record_boundary(BUILD_VERIFIED_EVENT_LOG_SEGMENT_FUNCTION);
    let result = build_apply_segment_inner(
        account_body_deltas,
        account_index_delta,
        message_queue_delta,
        code_registry_delta,
        internal_event_ring_delta,
        economics_delta,
        bm_paid_ingress_delta,
        event_log.map_or(&[], avm_event_capnp_codec::VerifiedEventLog::as_bytes),
        event_log,
        None,
        config,
    );
    record_result(BUILD_VERIFIED_EVENT_LOG_SEGMENT_FUNCTION, &result);
    result
}

#[allow(clippy::too_many_arguments)]
pub fn build_apply_segment_with_verified_messages<'a>(
    account_body_deltas: &'a [AccountBodyDelta<'a>],
    account_index_delta: &'a StateUpdatePlan,
    message_queue_delta: &'a VerifiedMessageQueueDelta<'a>,
    code_registry_delta: &'a CodeRegistryDelta<'a>,
    internal_event_ring_delta: &'a EventRingUpdatePlan,
    economics_delta: &'a EconomicsDelta,
    bm_paid_ingress_delta: &'a [BmPaidIngressDelta],
    event_log: Option<&'a avm_event_capnp_codec::VerifiedEventLog>,
    config: &AvmExecutionConfig,
) -> Result<AvmApplySegment<'a>, AvmBlockError> {
    if message_queue_delta.config != config {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    record_boundary(BUILD_APPLY_SEGMENT_FUNCTION);
    let result = build_apply_segment_inner(
        account_body_deltas,
        account_index_delta,
        &message_queue_delta.delta,
        code_registry_delta,
        internal_event_ring_delta,
        economics_delta,
        bm_paid_ingress_delta,
        event_log.map_or(&[], avm_event_capnp_codec::VerifiedEventLog::as_bytes),
        event_log,
        Some(message_queue_delta.config),
        config,
    );
    record_result(BUILD_APPLY_SEGMENT_FUNCTION, &result);
    result
}

#[allow(clippy::too_many_arguments)]
fn build_apply_segment_inner<'a>(
    account_body_deltas: &'a [AccountBodyDelta<'a>],
    account_index_delta: &'a StateUpdatePlan,
    message_queue_delta: &'a MessageQueueDelta<'a>,
    code_registry_delta: &'a CodeRegistryDelta<'a>,
    internal_event_ring_delta: &'a EventRingUpdatePlan,
    economics_delta: &'a EconomicsDelta,
    bm_paid_ingress_delta: &'a [BmPaidIngressDelta],
    event_log_capnp: &'a [u8],
    verified_event_log: Option<&'a avm_event_capnp_codec::VerifiedEventLog>,
    verified_message_config: Option<&'a AvmExecutionConfig>,
    config: &AvmExecutionConfig,
) -> Result<AvmApplySegment<'a>, AvmBlockError> {
    let account_index = wire::encode_account_index_sections(
        account_index_delta,
        message_queue_delta,
        account_body_deltas,
        config,
    )?;
    let produced_bundle_shape = if verified_message_config.is_some() {
        wire::validate_message_queue_delta_with_verified_outbounds(message_queue_delta, config)?
    } else {
        wire::validate_message_queue_delta_owned_with_proof(message_queue_delta, config, false)?
    };
    let internal_event_ring =
        wire::encode_internal_event_ring_delta(internal_event_ring_delta, 0, config)?;
    let economics = encode_economics_delta(economics_delta, config.legacy_balance_rules)?;
    let bm_paid_ingress = wire::encode_bm_paid_ingress_delta(bm_paid_ingress_delta)?;
    // The event log has no byte cap of its own; the block part bounds it
    // (avm-block.md "Event Sections").
    if !event_log_capnp.is_empty() && !event_log_capnp.len().is_multiple_of(8) {
        return Err(AvmBlockError::InvalidEventLog);
    }
    Ok(AvmApplySegment {
        source: ApplySegmentSource::Producer(ProducerApplySegment {
            account_body_deltas,
            account_index_delta,
            message_queue_delta,
            produced_bundle_shape,
            code_registry_delta,
            internal_event_ring_delta,
            economics_delta,
            bm_paid_ingress_delta,
            event_log_capnp,
            verified_event_log,
            verified_message_config,
            encoded_sections: Box::new(EncodedProducerSections {
                account_index,
                internal_event_ring,
                ring_config: config.clone(),
                economics,
                bm_paid_ingress,
            }),
        }),
    })
}

pub fn build_avm_block_part(
    apply_segment: &AvmApplySegment<'_>,
    state_checkpoint_records: &[StateCheckpointRecord],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    config: &ConfigSnapshot,
) -> Result<AvmBlockPart, AvmBlockError> {
    build_avm_block_part_with_code_deploy_records(
        apply_segment,
        state_checkpoint_records,
        &[],
        previous_state_commitment,
        next_state_commitment,
        config,
    )
}

/// `build_avm_block_part` for a block that also carries the records of the
/// three-phase code deploy, sorted by `dst_account_address`; empty records omit
/// the section (`avm-block.md` "Code Deploy Records").
pub fn build_avm_block_part_with_code_deploy_records(
    apply_segment: &AvmApplySegment<'_>,
    state_checkpoint_records: &[StateCheckpointRecord],
    code_deploy_records: &[CodeDeployRecord<'_>],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    config: &ConfigSnapshot,
) -> Result<AvmBlockPart, AvmBlockError> {
    record_boundary(BUILD_AVM_BLOCK_PART_FUNCTION);
    let result = build_avm_block_part_inner(
        apply_segment,
        state_checkpoint_records,
        code_deploy_records,
        previous_state_commitment,
        next_state_commitment,
        config,
    );
    record_result(BUILD_AVM_BLOCK_PART_FUNCTION, &result);
    result
}

fn build_avm_block_part_inner(
    apply_segment: &AvmApplySegment<'_>,
    state_checkpoint_records: &[StateCheckpointRecord],
    code_deploy_records: &[CodeDeployRecord<'_>],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    config: &ConfigSnapshot,
) -> Result<AvmBlockPart, AvmBlockError> {
    build_avm_block_part_inner_with_section_source(
        apply_segment,
        state_checkpoint_records,
        code_deploy_records,
        previous_state_commitment,
        next_state_commitment,
        config,
        OffsetIndependentSectionSource::Retained,
        std::env::var_os("AVM_BLOCK_BUILD_DIAGNOSTIC").is_some_and(|mode| mode == "1"),
    )
}

#[cfg(test)]
fn build_avm_block_part_with_reencoded_sections_for_test(
    apply_segment: &AvmApplySegment<'_>,
    state_checkpoint_records: &[StateCheckpointRecord],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    config: &ConfigSnapshot,
) -> Result<AvmBlockPart, AvmBlockError> {
    build_avm_block_part_inner_with_section_source(
        apply_segment,
        state_checkpoint_records,
        &[],
        previous_state_commitment,
        next_state_commitment,
        config,
        OffsetIndependentSectionSource::Reencode,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_avm_block_part_inner_with_section_source(
    apply_segment: &AvmApplySegment<'_>,
    state_checkpoint_records: &[StateCheckpointRecord],
    code_deploy_records: &[CodeDeployRecord<'_>],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    config: &ConfigSnapshot,
    section_source: OffsetIndependentSectionSource,
    diagnostic: bool,
) -> Result<AvmBlockPart, AvmBlockError> {
    let build_clock = diagnostic.then(std::time::Instant::now);
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let ApplySegmentSource::Producer(segment) = &apply_segment.source else {
        return Err(AvmBlockError::InvalidHeader);
    };
    if segment.account_index_delta.previous_account_state_root
        != previous_state_commitment.account_state_root
        || segment.account_index_delta.account_state_root
            != next_state_commitment.account_state_root
        || segment.account_index_delta.code_registry_root
            != next_state_commitment.code_registry_root
        || segment.account_index_delta.internal_event_ring_root
            != next_state_commitment.internal_event_ring_root
    {
        return Err(AvmBlockError::InvalidHeader);
    }

    let (code_registry_item_count, code_registry_bytes) =
        avm_code_registry::borrow_code_registry_delta(segment.code_registry_delta, config)
            .map_err(|_| AvmBlockError::InvalidSectionDirectory)?;

    if segment.verified_message_config.is_some_and(|checked| checked != &config.config) {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }

    if segment
        .verified_event_log
        .is_some_and(|log| !log.is_valid_for(&config.event_schema_profile, &config.config))
    {
        return Err(AvmBlockError::InvalidEventLog);
    }
    let prechecks_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let event_records = if segment.event_log_capnp.is_empty() {
        Vec::new()
    } else {
        let records = avm_event_capnp_codec::parse_event_log(
            segment.event_log_capnp,
            &config.event_schema_profile,
            &config.config,
        )
        .map_err(|_| AvmBlockError::InvalidEventLog)?;
        if segment.verified_event_log.is_none() {
            wire::verify_event_records(&records, config)?;
        }
        records
    };
    let event_parse_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let event_proof_root = wire::compute_event_proof_root(&event_records, &config.config)?;
    let event_hash_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    #[cfg(test)]
    let reencoded_sections;
    let encoded_sections = match section_source {
        OffsetIndependentSectionSource::Retained => &segment.encoded_sections,
        #[cfg(test)]
        OffsetIndependentSectionSource::LegacyMessageSections => &segment.encoded_sections,
        #[cfg(test)]
        OffsetIndependentSectionSource::Reencode => {
            reencoded_sections = EncodedProducerSections {
                internal_event_ring: wire::encode_internal_event_ring_delta(
                    segment.internal_event_ring_delta,
                    0,
                    &config.config,
                )?,
                ring_config: config.config.clone(),
                account_index: wire::encode_account_index_sections(
                    segment.account_index_delta,
                    segment.message_queue_delta,
                    segment.account_body_deltas,
                    &config.config,
                )?,
                economics: encode_economics_delta(
                    segment.economics_delta,
                    config.config.legacy_balance_rules,
                )?,
                bm_paid_ingress: wire::encode_bm_paid_ingress_delta(segment.bm_paid_ingress_delta)?,
            };
            &reencoded_sections
        }
    };
    let account_sections = &encoded_sections.account_index;
    let producer_body_validation = wire::retained_producer_body_validation(
        account_sections,
        segment.account_index_delta,
        segment.account_body_deltas,
        &config.config,
    )?;
    let economics_bytes = encoded_sections.economics.as_slice();
    let bm_bytes = encoded_sections.bm_paid_ingress.as_slice();
    let checkpoint_bytes = if state_checkpoint_records.is_empty() {
        Vec::new()
    } else {
        wire::encode_checkpoint_records(state_checkpoint_records)?
    };
    let code_deploy_bytes = if code_deploy_records.is_empty() {
        Vec::new()
    } else {
        wire::encode_code_deploy_records(code_deploy_records)?
    };

    let queue_present = !segment.message_queue_delta.consumed_ranges.is_empty()
        || segment.message_queue_delta.same_block_local_messages.record_count != 0;
    let produced_present =
        !segment.message_queue_delta.produced_internal_message_bundles.is_empty();
    let code_registry_item_count = usize::try_from(code_registry_item_count)
        .map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let section_count = usize::from(!account_sections.group_bytes.is_empty())
        + usize::from(!account_sections.update_bytes.is_empty())
        + usize::from(!segment.account_body_deltas.is_empty())
        + usize::from(queue_present)
        + usize::from(produced_present)
        + usize::from(!event_records.is_empty())
        + usize::from(!segment.internal_event_ring_delta.updates.is_empty())
        + usize::from(code_registry_item_count != 0)
        + usize::from(!economics_bytes.is_empty())
        + usize::from(!bm_bytes.is_empty())
        + usize::from(!checkpoint_bytes.is_empty())
        + usize::from(!code_deploy_bytes.is_empty());
    let directory_len = section_count
        .checked_mul(SECTION_DIRECTORY_ENTRY_LEN)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let mut section_offset = BLOCK_HEADER_LEN
        .checked_add(directory_len)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let mut sections = Vec::with_capacity(section_count);

    let retained_projection_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    push_borrowed_encoded_section(
        &mut sections,
        SectionKind::AccountDappGroups,
        account_sections.dapp_ids.len(),
        &account_sections.group_bytes,
        &mut section_offset,
    )?;
    push_borrowed_encoded_section(
        &mut sections,
        SectionKind::AccountUpdates,
        segment.account_index_delta.account_delta.len(),
        &account_sections.update_bytes,
        &mut section_offset,
    )?;
    if !segment.account_body_deltas.is_empty() {
        let bytes = wire::encode_producer_account_body_deltas(
            segment.account_body_deltas,
            &producer_body_validation,
            u64::try_from(section_offset).map_err(|_| AvmBlockError::InvalidSectionDirectory)?,
            &config.config,
        )?;
        push_encoded_section(
            &mut sections,
            SectionKind::AccountBodyDeltas,
            segment.account_body_deltas.len(),
            bytes,
            &mut section_offset,
        )?;
    }
    let account_sections_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    if queue_present {
        // Retain only checked metadata here. The payload is emitted once into
        // its final block range; no queue-section-sized staging Vec is needed.
        let bytes = {
            #[cfg(test)]
            if matches!(section_source, OffsetIndependentSectionSource::LegacyMessageSections) {
                wire::direct_section_tests::legacy_queue_section(
                    segment.message_queue_delta,
                    &account_sections.dapp_ids,
                    section_offset,
                )?
                .into()
            } else {
                wire::EncodedWireBytes::MessageQueue(prepare_message_queue_delta_section(
                    segment.message_queue_delta,
                    &account_sections.dapp_ids,
                    section_offset,
                )?)
            }
            #[cfg(not(test))]
            wire::EncodedWireBytes::MessageQueue(prepare_message_queue_delta_section(
                segment.message_queue_delta,
                &account_sections.dapp_ids,
                section_offset,
            )?)
        };
        let item_count = segment
            .message_queue_delta
            .consumed_ranges
            .len()
            .checked_add(
                usize::try_from(segment.message_queue_delta.same_block_local_messages.record_count)
                    .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
            )
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        push_encoded_section(
            &mut sections,
            SectionKind::MessageQueueDelta,
            item_count,
            bytes,
            &mut section_offset,
        )?;
    }
    let queue_encode_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let routing_view_id = segment.message_queue_delta.routing_view_id;
    if produced_present {
        let thread_slot_count = segment
            .message_queue_delta
            .produced_internal_message_bundles
            .last()
            .and_then(|bundle| bundle.dst_thread_slot.checked_add(1))
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let wire_offset =
            u64::try_from(section_offset).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
        let bytes = {
            #[cfg(test)]
            if matches!(section_source, OffsetIndependentSectionSource::LegacyMessageSections) {
                wire::direct_section_tests::legacy_bundle_section(
                    &segment.produced_bundle_shape,
                    routing_view_id,
                    thread_slot_count,
                    wire_offset,
                    &config.config,
                )?
                .into()
            } else {
                wire::EncodedWireBytes::ProducedBundles(wire::prepare_produced_bundle_section(
                    &segment.produced_bundle_shape,
                    routing_view_id,
                    thread_slot_count,
                    wire_offset,
                    &config.config,
                )?)
            }
            #[cfg(not(test))]
            wire::EncodedWireBytes::ProducedBundles(wire::prepare_produced_bundle_section(
                &segment.produced_bundle_shape,
                routing_view_id,
                thread_slot_count,
                wire_offset,
                &config.config,
            )?)
        };
        push_encoded_section(
            &mut sections,
            SectionKind::ProducedInternalMessageBundles,
            segment.message_queue_delta.produced_internal_message_bundles.len(),
            bytes,
            &mut section_offset,
        )?;
    }
    let bundle_encode_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    if !event_records.is_empty() {
        push_borrowed_encoded_section(
            &mut sections,
            SectionKind::EventLog,
            event_records.len(),
            segment.event_log_capnp,
            &mut section_offset,
        )?;
    }
    let relocate_retained_ring = encoded_sections.ring_config == config.config;
    if !segment.internal_event_ring_delta.updates.is_empty() {
        if relocate_retained_ring {
            push_borrowed_encoded_section(
                &mut sections,
                SectionKind::InternalEventRingDelta,
                segment.internal_event_ring_delta.updates.len(),
                &encoded_sections.internal_event_ring,
                &mut section_offset,
            )?;
        } else {
            let offset = u64::try_from(section_offset)
                .map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
            let bytes = wire::encode_internal_event_ring_delta(
                segment.internal_event_ring_delta,
                offset,
                &config.config,
            )?;
            push_encoded_section(
                &mut sections,
                SectionKind::InternalEventRingDelta,
                segment.internal_event_ring_delta.updates.len(),
                bytes,
                &mut section_offset,
            )?;
        }
    }
    if code_registry_item_count != 0 {
        push_borrowed_encoded_section(
            &mut sections,
            SectionKind::CodeRegistryDelta,
            code_registry_item_count,
            code_registry_bytes,
            &mut section_offset,
        )?;
    }
    push_borrowed_encoded_section(
        &mut sections,
        SectionKind::EconomicsDelta,
        segment.economics_delta.records.len(),
        economics_bytes,
        &mut section_offset,
    )?;
    push_borrowed_encoded_section(
        &mut sections,
        SectionKind::BmPaidIngressDelta,
        segment.bm_paid_ingress_delta.len(),
        bm_bytes,
        &mut section_offset,
    )?;
    push_encoded_section(
        &mut sections,
        SectionKind::StateCheckpointRecords,
        state_checkpoint_records.len(),
        checkpoint_bytes,
        &mut section_offset,
    )?;
    push_encoded_section(
        &mut sections,
        SectionKind::CodeDeployRecords,
        code_deploy_records.len(),
        code_deploy_bytes,
        &mut section_offset,
    )?;
    if sections.len() != section_count {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    let tail_sections_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let (bytes, commitment) = wire::assemble_wire_block_with_diagnostics(
        routing_view_id,
        previous_state_commitment,
        next_state_commitment,
        event_proof_root,
        &sections,
        config,
        wire::WireAssemblyOptions { relocate_retained_ring, diagnostic },
    )?;
    if diagnostic {
        let assembly_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
        let build_body_ns = build_clock.map_or(0, |clock| clock.elapsed().as_nanos());
        // At most twelve sections. Counts and lengths only: no payload dump,
        // second parse/hash, or per-message diagnostic work.
        let mut section_bytes = [0usize; 12];
        let mut section_items = [0u32; 12];
        for section in &sections {
            let index = section.kind as usize - 1;
            section_bytes[index] = section.bytes.len();
            section_items[index] = section.item_count;
        }
        eprintln!(
            "AVM_BLOCK_BUILD_STAGES avm_block_commitment={:?} prechecks_ns={prechecks_ns} event_parse_ns={event_parse_ns} event_hash_ns={event_hash_ns} retained_projection_ns={retained_projection_ns} account_sections_ns={account_sections_ns} queue_encode_ns={queue_encode_ns} bundle_encode_ns={bundle_encode_ns} tail_sections_ns={tail_sections_ns} assembly_ns={assembly_ns} build_body_ns={build_body_ns} section_bytes={section_bytes:?} section_items={section_items:?}",
            commitment.0,
        );
    }
    Ok(AvmBlockPart { canonical_bytes: AvmBlockBytes(bytes), commitment })
}

/// Binds received canonical bytes to the outer commitment that native hashes and
/// signatures cover: header commitment, then the embedded byte root over all
/// bytes. No configuration, section parse or semantic validation.
pub fn verify_avm_block_commitment(
    bytes: &[u8],
    commitment: AvmBlockCommitment,
) -> Result<(), AvmBlockError> {
    record_boundary(VERIFY_AVM_BLOCK_COMMITMENT_FUNCTION);
    let result = wire::verify_block_commitment(bytes, commitment);
    record_result(VERIFY_AVM_BLOCK_COMMITMENT_FUNCTION, &result);
    result
}

/// The Event Proof Tree leaf of one event record: the commitment that
/// `event_proof_root` covers (avm-block.md "Event Proof Tree").
pub fn event_record_commitment(event_index: u32, event_record: &[u8]) -> [u8; 32] {
    record_boundary(EVENT_RECORD_COMMITMENT_FUNCTION);
    wire::hash_event_record(event_index, event_record)
}

/// The inclusion path of one event from the commitments of its whole event
/// log, `arity - 1` siblings per level from the leaves up
/// (avm-block.md "Event Inclusion Path"). Proof serving, not block validation.
pub fn build_event_inclusion_path(
    event_commitments: &[[u8; 32]],
    event_index: u32,
    config: &AvmExecutionConfig,
) -> Result<Vec<[u8; 32]>, AvmBlockError> {
    record_boundary(BUILD_EVENT_INCLUSION_PATH_FUNCTION);
    let result = wire::build_event_inclusion_path(event_commitments, event_index, config);
    record_result(BUILD_EVENT_INCLUSION_PATH_FUNCTION, &result);
    result
}

/// Checks one event record against `event_proof_root` by its inclusion path;
/// it hashes no other event (avm-block.md "Event Inclusion Path").
pub fn verify_event_inclusion_path(
    event_index: u32,
    event_record: &[u8],
    siblings: &[[u8; 32]],
    event_proof_root: [u8; 32],
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    record_boundary(VERIFY_EVENT_INCLUSION_PATH_FUNCTION);
    let result = wire::verify_event_inclusion_path(
        event_index,
        event_record,
        siblings,
        event_proof_root,
        config,
    );
    record_result(VERIFY_EVENT_INCLUSION_PATH_FUNCTION, &result);
    result
}

pub fn parse_avm_block_part<'a>(
    bytes: &'a [u8],
    config: &ConfigSnapshot,
) -> Result<VerifiedAvmBlockPart<'a>, AvmBlockError> {
    record_boundary(PARSE_AVM_BLOCK_PART_FUNCTION);
    let result = parse_avm_block_part_inner(bytes, config);
    record_result(PARSE_AVM_BLOCK_PART_FUNCTION, &result);
    result
}

fn parse_avm_block_part_inner<'a>(
    bytes: &'a [u8],
    config: &ConfigSnapshot,
) -> Result<VerifiedAvmBlockPart<'a>, AvmBlockError> {
    let wire_block = wire::parse_wire_block(bytes, config)?;
    let groups = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::AccountDappGroups,
    )? {
        Some((entry, section)) => wire::parse_account_dapp_groups(section, entry.item_count)?,
        None => Vec::new(),
    };
    let ParsedQueueSection {
        delta: mut message_queue_delta,
        consumed_group_indices,
        evidence: wire::ReceivedQueueEvidence { bm_token_ids, mut creation_authorizations },
    } = match block_section(bytes, &wire_block.section_directory, SectionKind::MessageQueueDelta)? {
        Some((entry, section)) => {
            parse_message_queue_delta_section(section, entry, &groups, &config.config)?
        }
        None => ParsedQueueSection::default(),
    };
    message_queue_delta.routing_view_id = wire_block.header.routing_view_id;
    let account_updates =
        match block_section(bytes, &wire_block.section_directory, SectionKind::AccountUpdates)? {
            Some((entry, section)) => wire::parse_account_updates(
                section,
                entry.item_count,
                &groups,
                &consumed_group_indices,
                &config.config,
            )?,
            None => wire::parse_account_updates(
                &[],
                0,
                &groups,
                &consumed_group_indices,
                &config.config,
            )?,
        };
    let account_body_deltas = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::AccountBodyDeltas,
    )? {
        Some((entry, _)) => parse_account_body_deltas_structural(bytes, entry, &config.config)?,
        None => Vec::new(),
    };
    wire::validate_account_section_links(&account_updates, &account_body_deltas)?;

    let produced_bundle_directory = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::ProducedInternalMessageBundles,
    )? {
        Some((entry, _)) => Some(wire::parse_produced_bundle_directory(
            bytes,
            entry,
            wire_block.header.routing_view_id,
            &config.config,
        )?),
        None => None,
    };
    let (event_log_capnp, event_records) =
        match block_section(bytes, &wire_block.section_directory, SectionKind::EventLog)? {
            Some((entry, section)) => {
                let records = avm_event_capnp_codec::parse_event_log(
                    section,
                    &config.event_schema_profile,
                    &config.config,
                )
                .map_err(|_| AvmBlockError::InvalidEventLog)?;
                if records.is_empty() || records.len() != entry.item_count as usize {
                    return Err(AvmBlockError::InvalidEventLog);
                }
                (section, records)
            }
            None => (&[][..], Vec::new()),
        };
    let internal_event_ring_updates = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::InternalEventRingDelta,
    )? {
        Some((entry, _)) => wire::parse_internal_event_ring_delta(bytes, entry, &config.config)?,
        None => Vec::new(),
    };
    let code_registry_delta = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::CodeRegistryDelta,
    )? {
        Some((entry, section)) => {
            Some(wire::validate_code_registry_delta(section, entry.item_count, config)?)
        }
        None => None,
    };
    let (economics_delta, system_mint_indices) =
        match block_section(bytes, &wire_block.section_directory, SectionKind::EconomicsDelta)? {
            Some((entry, section)) => parse_economics_delta(
                section,
                entry.item_count,
                config.config.legacy_balance_rules,
            )?,
            None => (EconomicsDelta::default(), Vec::new()),
        };
    let bm_paid_ingress_delta =
        match block_section(bytes, &wire_block.section_directory, SectionKind::BmPaidIngressDelta)?
        {
            Some((entry, section)) => parse_bm_paid_ingress_delta(section, entry.item_count)?,
            None => Vec::new(),
        };
    let state_checkpoint_records = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::StateCheckpointRecords,
    )? {
        Some((entry, section)) => wire::parse_checkpoint_records(section, entry.item_count)?,
        None => Vec::new(),
    };
    let code_deploy_records = match block_section(
        bytes,
        &wire_block.section_directory,
        SectionKind::CodeDeployRecords,
    )? {
        Some((entry, section)) => wire::parse_code_deploy_records(
            section,
            entry.item_count,
            &mut creation_authorizations,
        )?,
        None => Vec::new(),
    };
    let header = wire_block.header;
    let section_directory = wire_block.section_directory.clone();
    let commitment = wire_block.commitment;
    Ok(VerifiedAvmBlockPart {
        bytes,
        header,
        section_directory,
        apply_segment: AvmApplySegment {
            source: ApplySegmentSource::Parsed(Box::new(ParsedApplySegment {
                wire_block,
                account_updates,
                account_body_deltas,
                account_image_proofs: std::sync::OnceLock::new(),
                message_queue_delta,
                message_queue_shape_limits: wire::MessageQueueShapeLimits::from(&config.config),
                bm_token_ids,
                creation_authorizations,
                event_log_capnp,
                event_records,
                internal_event_ring_updates,
                code_registry_delta,
                produced_bundle_directory,
                economics_delta,
                system_mint_indices,
                bm_paid_ingress_delta,
            })),
        },
        state_checkpoint_records,
        code_deploy_records,
        commitment,
    })
}

pub fn validate_candidate_avm_block_part(
    block_part: &VerifiedAvmBlockPart<'_>,
    config: &ConfigSnapshot,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    validate_candidate_with_execution(block_part, config, true)
}

/// Validates one reference on the calling thread, including when its
/// single-flight caller owns a validation slot on a Rayon worker.
#[doc(hidden)]
pub fn validate_candidate_avm_block_part_inline(
    block_part: &VerifiedAvmBlockPart<'_>,
    config: &ConfigSnapshot,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    validate_candidate_with_execution(block_part, config, false)
}

fn validate_candidate_with_execution(
    block_part: &VerifiedAvmBlockPart<'_>,
    config: &ConfigSnapshot,
    allow_parallel: bool,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    record_boundary(VALIDATE_CANDIDATE_AVM_BLOCK_PART_FUNCTION);
    let result = validate_candidate_avm_block_part_inner(block_part, config, allow_parallel);
    record_result(VALIDATE_CANDIDATE_AVM_BLOCK_PART_FUNCTION, &result);
    result
}

fn validate_candidate_avm_block_part_inner(
    block_part: &VerifiedAvmBlockPart<'_>,
    config: &ConfigSnapshot,
    allow_parallel: bool,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    let parsed = parsed_apply_segment(&block_part.apply_segment)?;
    if block_part.bytes != parsed.wire_block.bytes
        || block_part.header != parsed.wire_block.header
        || block_part.section_directory != parsed.wire_block.section_directory
        || block_part.commitment != parsed.wire_block.commitment
        || block_part.header.config_hash != config.config_hash
    {
        return Err(AvmBlockError::InvalidCommitment);
    }
    let commitment = wire::validate_wire_roots(
        &parsed.wire_block,
        &parsed.event_records,
        &config.config,
        allow_parallel,
    )?;
    if commitment != block_part.commitment {
        return Err(AvmBlockError::InvalidCommitment);
    }
    // Parsing already checked these links; the private parsed vectors cannot change.
    if let Some(proofs) = parsed.account_image_proofs.get() {
        for (delta, proof) in parsed.account_body_deltas.iter().zip(proofs) {
            wire::validate_retained_account_body_image(delta, *proof, &config.config)?;
        }
    } else {
        let proofs = parsed
            .account_body_deltas
            .iter()
            .map(|delta| wire::verified_account_body_image(delta, &config.config))
            .collect::<Result<Vec<_>, _>>()?;
        let _ = parsed.account_image_proofs.set(proofs);
    }
    // The parser sealed the immutable queue against these actual limits and
    // bound its routing view to the checked header. ConfigSnapshot fields are
    // public, so a matching config hash alone cannot establish equal limits.
    if parsed.message_queue_delta.routing_view_id != parsed.wire_block.header.routing_view_id {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    if parsed.message_queue_shape_limits != wire::MessageQueueShapeLimits::from(&config.config) {
        wire::validate_message_queue_delta_owned(
            &parsed.message_queue_delta,
            &config.config,
            false,
        )?;
    }
    if let Some(directory) = &parsed.produced_bundle_directory {
        wire::validate_produced_bundle_hashes(directory)?;
    }
    validate_system_mint_records(parsed, config)?;
    Ok(commitment)
}

/// A `SystemMint` record is a non-zero credit alone, to an
/// `(account_address, currency_id)` that an entry of the active
/// `system_minters` designates (`avm-block.md` "EconomicsDelta and Value
/// Conservation"). Execution and verifier replay prove the entry's
/// `selected_code_id`.
fn validate_system_mint_records(
    parsed: &ParsedApplySegment<'_>,
    config: &ConfigSnapshot,
) -> Result<(), AvmBlockError> {
    let minters = &config.config.system.system_minters;
    for &index in &parsed.system_mint_indices {
        #[cfg(test)]
        test_decode_counts::MINT_CANDIDATES.set(test_decode_counts::MINT_CANDIDATES.get() + 1);
        let record = &parsed.economics_delta.records[index];
        let address = (record.account_address.dapp_id, record.account_address.account_id);
        if record.debit_amount != 0
            || record.burn_amount != 0
            || record.credit_amount == 0
            || !minters
                .iter()
                .any(|minter| minter.address == address && minter.currency_id == record.currency_id)
        {
            return Err(AvmBlockError::InvalidSectionDirectory);
        }
    }
    Ok(())
}

pub fn validate_verifier_avm_block_part(
    block_part: &VerifiedAvmBlockPart<'_>,
    config: &ConfigSnapshot,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    record_boundary(VALIDATE_VERIFIER_AVM_BLOCK_PART_FUNCTION);
    let result = validate_verifier_avm_block_part_inner(block_part, config);
    record_result(VALIDATE_VERIFIER_AVM_BLOCK_PART_FUNCTION, &result);
    result
}

fn validate_verifier_avm_block_part_inner(
    block_part: &VerifiedAvmBlockPart<'_>,
    config: &ConfigSnapshot,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    let commitment = validate_candidate_avm_block_part_inner(block_part, config, true)?;
    let parsed = parsed_apply_segment(&block_part.apply_segment)?;
    wire::validate_full_account_images(&parsed.account_body_deltas, &config.config)?;
    wire::validate_message_queue_delta_owned(&parsed.message_queue_delta, &config.config, true)?;
    let same_block_hashes = parsed
        .message_queue_delta
        .same_block_local_messages
        .records
        .iter()
        .map(|record| record.message_hash)
        .collect::<BTreeSet<_>>();
    if let Some(directory) = &parsed.produced_bundle_directory {
        wire::validate_produced_bundle_messages(directory, &same_block_hashes, &config.config)?;
    }
    wire::verify_event_records(&parsed.event_records, config)?;
    wire::validate_internal_event_ring_records(&parsed.internal_event_ring_updates, config)?;
    Ok(commitment)
}

pub fn lookup_produced_internal_message_bundle<'a>(
    block_part: &VerifiedAvmBlockPart<'a>,
    dst_thread: ThreadId,
) -> Result<Option<ProducedInternalMessageBundleView<'a>>, AvmBlockError> {
    record_boundary(LOOKUP_PRODUCED_INTERNAL_MESSAGE_BUNDLE_FUNCTION);
    let result = lookup_produced_internal_message_bundle_inner(block_part, dst_thread);
    record_result(LOOKUP_PRODUCED_INTERNAL_MESSAGE_BUNDLE_FUNCTION, &result);
    result
}

fn lookup_produced_internal_message_bundle_inner<'a>(
    block_part: &VerifiedAvmBlockPart<'a>,
    dst_thread: ThreadId,
) -> Result<Option<ProducedInternalMessageBundleView<'a>>, AvmBlockError> {
    let slot = u16::from_be_bytes(
        dst_thread
            .get(..2)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?
            .try_into()
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
    );
    lookup_produced_internal_message_bundle_by_slot_inner(block_part, slot)
}

/// Looks up one already-verified produced-message directory entry by the
/// explicit slot selected by the caller's immutable routing view.
///
/// This is the production node boundary. It reuses the parsed directory and
/// the existing selected-entry bounds, offsets, and bundle-hash validation;
/// it does not interpret `ThreadId` bytes or rebuild any block payload.
pub fn lookup_produced_internal_message_bundle_by_slot<'a>(
    block_part: &VerifiedAvmBlockPart<'a>,
    dst_thread_slot: u16,
) -> Result<Option<ProducedInternalMessageBundleView<'a>>, AvmBlockError> {
    record_boundary(LOOKUP_PRODUCED_INTERNAL_MESSAGE_BUNDLE_FUNCTION);
    let result = lookup_produced_internal_message_bundle_by_slot_inner(block_part, dst_thread_slot);
    record_result(LOOKUP_PRODUCED_INTERNAL_MESSAGE_BUNDLE_FUNCTION, &result);
    result
}

fn lookup_produced_internal_message_bundle_by_slot_inner<'a>(
    block_part: &VerifiedAvmBlockPart<'a>,
    dst_thread_slot: u16,
) -> Result<Option<ProducedInternalMessageBundleView<'a>>, AvmBlockError> {
    let parsed = parsed_apply_segment(&block_part.apply_segment)?;
    let Some(directory) = &parsed.produced_bundle_directory else {
        return Ok(None);
    };
    wire::lookup_produced_bundle_by_slot(directory, dst_thread_slot)
}

fn parse_account_body_deltas_structural<'a>(
    block_bytes: &'a [u8],
    section: SectionDirectoryEntry,
    _config: &AvmExecutionConfig,
) -> Result<Vec<AccountBodyDelta<'a>>, AvmBlockError> {
    if section.section_kind != SectionKind::AccountBodyDeltas {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let count =
        usize::try_from(section.item_count).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    let section_start =
        usize::try_from(section.offset).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    let section_len =
        usize::try_from(section.byte_len).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    let section_end =
        section_start.checked_add(section_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let descriptor_len =
        count.checked_mul(ACCOUNT_BODY_DELTA_LEN).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let payload_start =
        section_start.checked_add(descriptor_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let descriptors = block_bytes
        .get(section_start..payload_start)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    block_bytes.get(payload_start..section_end).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;

    let mut deltas = Vec::with_capacity(count);
    let mut expected_payload_offset = payload_start;
    let mut body_pairs = BTreeSet::new();
    for descriptor in descriptors.as_chunks::<ACCOUNT_BODY_DELTA_LEN>().0.iter() {
        let old_account_hash = read_array(descriptor, 0, AvmBlockError::InvalidAccountBodyDelta)?;
        let new_account_hash = read_array(descriptor, 32, AvmBlockError::InvalidAccountBodyDelta)?;
        let representation = match descriptor.get(64) {
            Some(0) => AccountBodyDeltaRepresentation::FullImage,
            Some(1) => AccountBodyDeltaRepresentation::ChunkDelta,
            Some(2) => AccountBodyDeltaRepresentation::ImageRanges,
            _ => return Err(AvmBlockError::InvalidAccountBodyDelta),
        };
        if descriptor.get(65) != Some(&0) || new_account_hash == [0; 32] {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        let offset =
            usize::try_from(read_u64(descriptor, 66, AvmBlockError::InvalidAccountBodyDelta)?)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        let len =
            usize::try_from(read_u64(descriptor, 74, AvmBlockError::InvalidAccountBodyDelta)?)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        let end = offset.checked_add(len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        if len == 0
            || offset != expected_payload_offset
            || end > section_end
            || !body_pairs.insert((old_account_hash, new_account_hash))
        {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        let payload = block_bytes.get(offset..end).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let payload = match representation {
            AccountBodyDeltaRepresentation::FullImage => {
                AccountBodyDeltaPayload::FullImage { canonical_bytes: payload }
            }
            AccountBodyDeltaRepresentation::ImageRanges => wire::split_image_ranges(payload)?,
            AccountBodyDeltaRepresentation::ChunkDelta => {
                if payload.len() < MANIFEST_HEADER_LEN {
                    return Err(AvmBlockError::InvalidAccountBodyDelta);
                }
                let chunk_count =
                    usize::try_from(read_u32(payload, 12, AvmBlockError::InvalidAccountBodyDelta)?)
                        .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
                let manifest_len = chunk_count
                    .checked_mul(CHUNK_HASH_LEN)
                    .and_then(|len| MANIFEST_HEADER_LEN.checked_add(len))
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
                let count_end = manifest_len
                    .checked_add(CHANGED_CHUNK_COUNT_LEN)
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
                let manifest_bytes =
                    payload.get(..manifest_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
                let changed_chunk_count = usize::try_from(read_u32(
                    payload,
                    manifest_len,
                    AvmBlockError::InvalidAccountBodyDelta,
                )?)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
                let records_end = changed_chunk_count
                    .checked_mul(CHANGED_CHUNK_RECORD_LEN)
                    .and_then(|len| count_end.checked_add(len))
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
                if records_end > payload.len() {
                    return Err(AvmBlockError::InvalidAccountBodyDelta);
                }
                let changed_chunks_bytes =
                    payload.get(count_end..).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
                AccountBodyDeltaPayload::ChunkDelta {
                    manifest_bytes,
                    changed_chunk_count: u32::try_from(changed_chunk_count)
                        .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
                    changed_chunks_bytes,
                }
            }
        };
        deltas.push(AccountBodyDelta {
            old_account_hash,
            new_account_hash,
            representation,
            payload,
        });
        expected_payload_offset = end;
    }
    if expected_payload_offset != section_end {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(deltas)
}

fn parsed_apply_segment<'segment, 'bytes>(
    segment: &'segment AvmApplySegment<'bytes>,
) -> Result<&'segment ParsedApplySegment<'bytes>, AvmBlockError> {
    match &segment.source {
        ApplySegmentSource::Parsed(parsed) => Ok(parsed.as_ref()),
        ApplySegmentSource::Producer(_) => Err(AvmBlockError::InvalidHeader),
    }
}

fn block_section<'a>(
    bytes: &'a [u8],
    directory: &[SectionDirectoryEntry],
    kind: SectionKind,
) -> Result<Option<(SectionDirectoryEntry, &'a [u8])>, AvmBlockError> {
    let Ok(index) = directory.binary_search_by_key(&kind, |entry| entry.section_kind) else {
        return Ok(None);
    };
    let entry = *directory.get(index).ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let start =
        usize::try_from(entry.offset).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let len =
        usize::try_from(entry.byte_len).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let end = start.checked_add(len).ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let section = bytes.get(start..end).ok_or(AvmBlockError::InvalidSectionDirectory)?;
    Ok(Some((entry, section)))
}

fn push_encoded_section<'a>(
    sections: &mut Vec<wire::EncodedWireSection<'a>>,
    kind: SectionKind,
    item_count: usize,
    bytes: impl Into<wire::EncodedWireBytes<'a>>,
    section_offset: &mut usize,
) -> Result<(), AvmBlockError> {
    let bytes = bytes.into();
    if bytes.is_empty() {
        if item_count != 0 {
            return Err(AvmBlockError::InvalidSectionDirectory);
        }
        return Ok(());
    }
    let item_count =
        u32::try_from(item_count).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    if item_count == 0 {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    *section_offset =
        section_offset.checked_add(bytes.len()).ok_or(AvmBlockError::InvalidSectionDirectory)?;
    sections.push(wire::EncodedWireSection { kind, item_count, bytes });
    Ok(())
}

fn push_borrowed_encoded_section<'a>(
    sections: &mut Vec<wire::EncodedWireSection<'a>>,
    kind: SectionKind,
    item_count: usize,
    bytes: &'a [u8],
    section_offset: &mut usize,
) -> Result<(), AvmBlockError> {
    if bytes.is_empty() {
        if item_count != 0 {
            return Err(AvmBlockError::InvalidSectionDirectory);
        }
        return Ok(());
    }
    let item_count =
        u32::try_from(item_count).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    if item_count == 0 {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    *section_offset =
        section_offset.checked_add(bytes.len()).ok_or(AvmBlockError::InvalidSectionDirectory)?;
    sections.push(wire::EncodedWireSection { kind, item_count, bytes: bytes.into() });
    Ok(())
}

fn encode_economics_delta(delta: &EconomicsDelta, legacy: bool) -> Result<Vec<u8>, AvmBlockError> {
    #[cfg(test)]
    test_encode_counts::record_economics();

    if delta.records.is_empty() {
        return Ok(Vec::new());
    }
    let record_count =
        u32::try_from(delta.records.len()).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let encoded_len = delta
        .records
        .len()
        .checked_mul(ECONOMICS_RECORD_LEN)
        .and_then(|length| length.checked_add(4))
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    bytes.extend_from_slice(&record_count.to_le_bytes());
    let mut previous = None;
    for record in &delta.records {
        let address = account_address_bytes(record.account_address);
        if record.account_address.dapp_id == [0; 32]
            || record.account_address.account_id == [0; 32]
            || record.debit_amount == 0 && record.credit_amount == 0 && record.burn_amount == 0
            || !matches!(record.reason, 1..=17)
            || (legacy && record.reason == ACCOUNT_LIMIT_BURN_REASON)
            || (matches!(record.reason, CONTRACT_BURN_REASON | ACCOUNT_LIMIT_BURN_REASON)
                && (record.debit_amount != 0
                    || record.credit_amount != 0
                    || record.burn_amount == 0))
            || previous
                .is_some_and(|previous| !wire::economics_record_follows(previous, record, legacy))
        {
            return Err(AvmBlockError::InvalidSectionDirectory);
        }
        previous = Some(record);
        bytes.extend_from_slice(&address);
        bytes.extend_from_slice(&record.currency_id.to_le_bytes());
        bytes.extend_from_slice(&record.debit_amount.to_le_bytes());
        bytes.extend_from_slice(&record.credit_amount.to_le_bytes());
        bytes.extend_from_slice(&record.burn_amount.to_le_bytes());
        bytes.extend_from_slice(&record.reason.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
    }
    if bytes.len() != encoded_len {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    wire::validate_economics_delta(&bytes, record_count)?;
    Ok(bytes)
}

fn parse_economics_delta(
    bytes: &[u8],
    item_count: u32,
    legacy: bool,
) -> Result<(EconomicsDelta, Vec<usize>), AvmBlockError> {
    let payload = wire::economics_records(bytes, item_count)?;
    let mut records = Vec::with_capacity(payload.len());
    let mut system_mint_indices = Vec::new();
    wire::visit_economics_records(payload, legacy, |record| {
        if record.reason == SYSTEM_MINT_REASON {
            system_mint_indices.push(records.len());
        }
        records.push(record);
        Ok(())
    })?;
    Ok((EconomicsDelta { records }, system_mint_indices))
}

fn parse_bm_paid_ingress_delta(
    bytes: &[u8],
    item_count: u32,
) -> Result<Vec<BmPaidIngressDelta>, AvmBlockError> {
    wire::validate_bm_paid_ingress_delta(bytes, item_count)?;
    let count = usize::try_from(item_count).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let mut records = Vec::with_capacity(count);
    for record in bytes.as_chunks::<BM_PAID_INGRESS_RECORD_LEN>().0.iter() {
        records.push(BmPaidIngressDelta {
            bm_id: read_array(record, 0, AvmBlockError::InvalidSectionDirectory)?,
            eligible_paid_success_external_count: read_u64(
                record,
                32,
                AvmBlockError::InvalidSectionDirectory,
            )?,
        });
    }
    Ok(records)
}

#[derive(Clone, Debug)]
struct MessageQueueSectionPlan<'a> {
    delta: &'a MessageQueueDelta<'a>,
    ranges: Vec<(u32, u64, u64)>,
    encoded_len: usize,
}

fn prepare_message_queue_delta_section<'a>(
    delta: &'a MessageQueueDelta<'a>,
    dapp_ids: &[[u8; 32]],
    section_offset: usize,
) -> Result<MessageQueueSectionPlan<'a>, AvmBlockError> {
    let range_directory_len = delta
        .consumed_ranges
        .len()
        .checked_mul(CONSUMED_MESSAGE_RANGE_LEN)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let mut payloads = Vec::with_capacity(delta.consumed_ranges.len());
    let mut payload_len = 0usize;
    for range in &delta.consumed_ranges {
        let records_len = range
            .payload
            .records
            .len()
            .checked_mul(CONSUMED_MESSAGE_RECORD_LEN)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let length = records_len
            .checked_add(range.payload.message_bytes_blob.len())
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        payload_len =
            payload_len.checked_add(length).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        payloads.push((
            0u32,
            0u64,
            u64::try_from(length).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
        ));
    }
    let local = &delta.same_block_local_messages;
    let local_records_len = local
        .records
        .len()
        .checked_mul(SAME_BLOCK_MESSAGE_RECORD_LEN)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let local_len = 4usize
        .checked_add(local_records_len)
        .and_then(|length| length.checked_add(local.message_bytes_blob.len()))
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let external_ingress_len =
        delta.external_ingress.encoded_len().ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let encoded_len = range_directory_len
        .checked_add(payload_len)
        .and_then(|length| length.checked_add(external_ingress_len))
        .and_then(|length| length.checked_add(local_len))
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let mut payload_offset = section_offset
        .checked_add(range_directory_len)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    for (range, header) in delta.consumed_ranges.iter().zip(&mut payloads) {
        header.0 = u32::try_from(
            dapp_ids
                .binary_search(&range.account_address.dapp_id)
                .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
        )
        .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        header.1 =
            u64::try_from(payload_offset).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        payload_offset = payload_offset
            .checked_add(
                usize::try_from(header.2).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
            )
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    }
    Ok(MessageQueueSectionPlan { delta, ranges: payloads, encoded_len })
}

fn append_message_queue_delta_section(
    plan: &MessageQueueSectionPlan<'_>,
    bytes: &mut Vec<u8>,
) -> Result<(), AvmBlockError> {
    let start = bytes.len();
    let delta = plan.delta;
    for (range, &(dapp_group_index, payload_offset, length)) in
        delta.consumed_ranges.iter().zip(&plan.ranges)
    {
        bytes.extend_from_slice(&dapp_group_index.to_le_bytes());
        bytes.extend_from_slice(&range.account_address.account_id);
        bytes.extend_from_slice(&range.first_queue_seq.to_le_bytes());
        bytes.extend_from_slice(&range.count.to_le_bytes());
        bytes.extend_from_slice(&range.read_tail.to_le_bytes());
        bytes.extend_from_slice(&payload_offset.to_le_bytes());
        bytes.extend_from_slice(&length.to_le_bytes());
    }
    for range in &delta.consumed_ranges {
        for record in &range.payload.records {
            bytes.push(record.message_kind);
            bytes.push(record.flags);
            bytes.extend_from_slice(&[0; 2]);
            bytes.extend_from_slice(&record.byte_offset.to_le_bytes());
            bytes.extend_from_slice(&record.byte_len.to_le_bytes());
        }
        bytes.extend_from_slice(range.payload.message_bytes_blob);
    }
    delta.external_ingress.encode_into(bytes)?;
    let local = &delta.same_block_local_messages;
    bytes.extend_from_slice(&local.record_count.to_le_bytes());
    for record in &local.records {
        bytes.push(record.flags);
        bytes.extend_from_slice(&record.reserved);
        bytes.extend_from_slice(&record.producer_execution_ordinal.to_le_bytes());
        bytes.extend_from_slice(&record.producer_output_ordinal.to_le_bytes());
        bytes.extend_from_slice(&record.consumer_execution_ordinal.to_le_bytes());
        bytes.extend_from_slice(&account_address_bytes(record.dst_account_address));
        bytes.extend_from_slice(&record.message_hash);
        bytes.extend_from_slice(&record.byte_offset.to_le_bytes());
        bytes.extend_from_slice(&record.byte_len.to_le_bytes());
    }
    bytes.extend_from_slice(local.message_bytes_blob);
    if bytes.len().checked_sub(start) != Some(plan.encoded_len) {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(())
}

#[cfg(test)]
fn encode_message_queue_delta_section(
    delta: &MessageQueueDelta<'_>,
    dapp_ids: &[[u8; 32]],
    section_offset: usize,
) -> Result<Vec<u8>, AvmBlockError> {
    let plan = prepare_message_queue_delta_section(delta, dapp_ids, section_offset)?;
    let mut bytes = Vec::with_capacity(plan.encoded_len);
    append_message_queue_delta_section(&plan, &mut bytes)?;
    Ok(bytes)
}

#[derive(Default)]
struct ParsedQueueSection<'a> {
    delta: MessageQueueDelta<'a>,
    consumed_group_indices: BTreeSet<usize>,
    evidence: wire::ReceivedQueueEvidence,
}

fn parse_message_queue_delta_section<'a>(
    section: &'a [u8],
    entry: SectionDirectoryEntry,
    groups: &[wire::AccountDappGroup],
    config: &AvmExecutionConfig,
) -> Result<ParsedQueueSection<'a>, AvmBlockError> {
    if entry.section_kind != SectionKind::MessageQueueDelta
        || u64::try_from(section.len()).ok() != Some(entry.byte_len)
    {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let total_items =
        usize::try_from(entry.item_count).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    let section_start =
        usize::try_from(entry.offset).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    // The first payload follows the fixed-width range directory, fixing its only possible count.
    let nonzero_range_count = std::iter::once_with(|| {
        let first_range = section.get(..CONSUMED_MESSAGE_RANGE_LEN)?;
        let offset = usize::try_from(
            read_u64(first_range, 52, AvmBlockError::InvalidMessageQueueDelta).ok()?,
        )
        .ok()?;
        let header_len = offset.checked_sub(section_start)?;
        if header_len == 0
            || header_len % CONSUMED_MESSAGE_RANGE_LEN != 0
            || header_len > section.len()
        {
            return None;
        }
        let count = header_len / CONSUMED_MESSAGE_RANGE_LEN;
        (count <= total_items).then_some(count)
    })
    .flatten();
    for range_count in std::iter::once(0).chain(nonzero_range_count) {
        #[cfg(test)]
        tests::record_queue_parse_candidate(range_count);
        let Some(header_len) = range_count.checked_mul(CONSUMED_MESSAGE_RANGE_LEN) else {
            break;
        };
        if header_len > section.len() {
            break;
        }
        let mut headers = Vec::with_capacity(range_count);
        let mut expected_payload_offset = match section_start.checked_add(header_len) {
            Some(offset) => offset,
            None => continue,
        };
        let mut candidate_valid = true;
        for record in section[..header_len].as_chunks::<CONSUMED_MESSAGE_RANGE_LEN>().0.iter() {
            let group_index = match usize::try_from(read_u32(
                record,
                0,
                AvmBlockError::InvalidMessageQueueDelta,
            )?) {
                Ok(index) if index < groups.len() => index,
                _ => {
                    candidate_valid = false;
                    break;
                }
            };
            let offset = match usize::try_from(read_u64(
                record,
                52,
                AvmBlockError::InvalidMessageQueueDelta,
            )?) {
                Ok(offset) => offset,
                Err(_) => {
                    candidate_valid = false;
                    break;
                }
            };
            let len = match usize::try_from(read_u64(
                record,
                60,
                AvmBlockError::InvalidMessageQueueDelta,
            )?) {
                Ok(len) => len,
                Err(_) => {
                    candidate_valid = false;
                    break;
                }
            };
            let Some(end) = offset.checked_add(len) else {
                candidate_valid = false;
                break;
            };
            if len == 0 || offset != expected_payload_offset {
                candidate_valid = false;
                break;
            }
            headers.push((
                group_index,
                read_array(record, 4, AvmBlockError::InvalidMessageQueueDelta)?,
                read_u64(record, 36, AvmBlockError::InvalidMessageQueueDelta)?,
                read_u32(record, 44, AvmBlockError::InvalidMessageQueueDelta)?,
                read_u32(record, 48, AvmBlockError::InvalidMessageQueueDelta)?,
                offset,
                len,
            ));
            expected_payload_offset = end;
        }
        if !candidate_valid {
            continue;
        }
        let payloads_end = match expected_payload_offset.checked_sub(section_start) {
            Some(offset) if offset <= section.len() => offset,
            _ => continue,
        };
        let mut consumed_ranges = Vec::with_capacity(range_count);
        let mut consumed_group_indices = BTreeSet::new();
        for (group_index, account_id, first_queue_seq, count, read_tail, offset, len) in &headers {
            let relative =
                offset.checked_sub(section_start).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let payload_end =
                relative.checked_add(*len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let payload = section
                .get(relative..payload_end)
                .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let record_count =
                usize::try_from(*count).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let records_len = record_count
                .checked_mul(CONSUMED_MESSAGE_RECORD_LEN)
                .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let Some(records_bytes) = payload.get(..records_len) else {
                candidate_valid = false;
                break;
            };
            let mut records = Vec::with_capacity(record_count);
            for record in records_bytes.as_chunks::<CONSUMED_MESSAGE_RECORD_LEN>().0.iter() {
                if record.get(2..4) != Some(&[0; 2]) {
                    candidate_valid = false;
                    break;
                }
                records.push(ConsumedIncomingMessageRecord {
                    message_kind: record[0],
                    flags: record[1],
                    byte_offset: read_u32(record, 4, AvmBlockError::InvalidMessageQueueDelta)?,
                    byte_len: read_u32(record, 8, AvmBlockError::InvalidMessageQueueDelta)?,
                });
            }
            if !candidate_valid {
                break;
            }
            consumed_group_indices.insert(*group_index);
            consumed_ranges.push(ConsumedIncomingMessageRange {
                account_address: AccountAddress {
                    dapp_id: groups[*group_index].dapp_id,
                    account_id: *account_id,
                },
                first_queue_seq: *first_queue_seq,
                count: *count,
                read_tail: *read_tail,
                payload: ConsumedIncomingMessageRangePayload {
                    records,
                    message_bytes_blob: &payload[records_len..],
                },
            });
        }
        if !candidate_valid {
            continue;
        }
        let has_external = consumed_ranges
            .iter()
            .any(|range| range.payload.records.iter().any(|record| record.message_kind == 0));
        let (external_ingress, local_start) = if has_external {
            match ExternalIngressSubsection::parse(&section[payloads_end..]) {
                Ok((subsection, len)) => (subsection, payloads_end + len),
                Err(_) => continue,
            }
        } else {
            (ExternalIngressSubsection::default(), payloads_end)
        };
        let local_count =
            match read_u32(section, local_start, AvmBlockError::InvalidMessageQueueDelta).and_then(
                |count| usize::try_from(count).map_err(|_| AvmBlockError::InvalidMessageQueueDelta),
            ) {
                Ok(count) if range_count.checked_add(count) == Some(total_items) => count,
                _ => continue,
            };
        let local_records_start = match local_start.checked_add(4) {
            Some(offset) => offset,
            None => continue,
        };
        let local_records_end = match local_count
            .checked_mul(SAME_BLOCK_MESSAGE_RECORD_LEN)
            .and_then(|length| local_records_start.checked_add(length))
        {
            Some(offset) if offset <= section.len() => offset,
            _ => continue,
        };
        let mut local_records = Vec::with_capacity(local_count);
        for record in section[local_records_start..local_records_end]
            .as_chunks::<SAME_BLOCK_MESSAGE_RECORD_LEN>()
            .0
            .iter()
        {
            local_records.push(SameBlockLocalMessageRecord {
                flags: record[0],
                reserved: read_array(record, 1, AvmBlockError::InvalidMessageQueueDelta)?,
                producer_execution_ordinal: read_u32(
                    record,
                    4,
                    AvmBlockError::InvalidMessageQueueDelta,
                )?,
                producer_output_ordinal: read_u32(
                    record,
                    8,
                    AvmBlockError::InvalidMessageQueueDelta,
                )?,
                consumer_execution_ordinal: read_u32(
                    record,
                    12,
                    AvmBlockError::InvalidMessageQueueDelta,
                )?,
                dst_account_address: read_account_address(
                    record,
                    16,
                    AvmBlockError::InvalidMessageQueueDelta,
                )?,
                message_hash: read_array(record, 80, AvmBlockError::InvalidMessageQueueDelta)?,
                byte_offset: read_u32(record, 112, AvmBlockError::InvalidMessageQueueDelta)?,
                byte_len: read_u32(record, 116, AvmBlockError::InvalidMessageQueueDelta)?,
            });
        }
        let delta = MessageQueueDelta {
            routing_view_id: [0; 32],
            consumed_ranges,
            same_block_local_messages: SameBlockLocalMessagePayload {
                record_count: u32::try_from(local_count)
                    .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
                records: local_records,
                message_bytes_blob: &section[local_records_end..],
            },
            produced_internal_message_bundles: Vec::new(),
            external_ingress,
        };
        if let Ok(evidence) = wire::validate_received_message_queue_delta(&delta, config) {
            return Ok(ParsedQueueSection { delta, consumed_group_indices, evidence });
        }
    }
    Err(AvmBlockError::InvalidMessageQueueDelta)
}

fn account_address_bytes(address: AccountAddress) -> [u8; 64] {
    let mut bytes = [0; 64];
    bytes[..32].copy_from_slice(&address.dapp_id);
    bytes[32..].copy_from_slice(&address.account_id);
    bytes
}

fn read_account_address(
    bytes: &[u8],
    offset: usize,
    error: AvmBlockError,
) -> Result<AccountAddress, AvmBlockError> {
    Ok(AccountAddress {
        dapp_id: read_array(bytes, offset, error)?,
        account_id: read_array(bytes, offset.checked_add(32).ok_or(error)?, error)?,
    })
}

fn read_array<const N: usize>(
    bytes: &[u8],
    offset: usize,
    error: AvmBlockError,
) -> Result<[u8; N], AvmBlockError> {
    bytes
        .get(offset..offset.checked_add(N).ok_or(error)?)
        .ok_or(error)?
        .try_into()
        .map_err(|_| error)
}

fn read_u32(bytes: &[u8], offset: usize, error: AvmBlockError) -> Result<u32, AvmBlockError> {
    Ok(u32::from_le_bytes(read_array(bytes, offset, error)?))
}

fn read_u64(bytes: &[u8], offset: usize, error: AvmBlockError) -> Result<u64, AvmBlockError> {
    Ok(u64::from_le_bytes(read_array(bytes, offset, error)?))
}

fn build_account_body_delta_inner(
    previous: Option<&VerifiedAccountImage<'_>>,
    next: &EncodedAccountImage<'_>,
    scratch: &mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<AccountBodyDeltaHandoff, AvmBlockError> {
    let next_len = checked_account_image_len(next.canonical_bytes, config)?;
    let full_replace_limit = u64::from(config.limits.max_full_replace_account_bytes);
    // `avm-block.md` AccountBodyDeltas: a creation keeps the size rule; an
    // existing account carries a `ChunkDelta` unless its full image is no
    // longer (decided below from the built payload) or it is a code deploy
    // image over a small previous image.
    let representation = match previous {
        None if next_len <= full_replace_limit => AccountBodyDeltaRepresentation::FullImage,
        None => AccountBodyDeltaRepresentation::ChunkDelta,
        Some(previous)
            if chunk_ranges::code_deploy_full_image(
                previous.canonical_bytes.len(),
                next.canonical_bytes.first(),
                config,
            ) =>
        {
            AccountBodyDeltaRepresentation::FullImage
        }
        Some(_) if next_len <= u64::from(config.limits.max_account_chunk_bytes) => {
            AccountBodyDeltaRepresentation::ImageRanges
        }
        Some(_) => AccountBodyDeltaRepresentation::ChunkDelta,
    };
    let old_account_hash = previous.map_or([0; 32], |image| image.account_hash);

    if representation == AccountBodyDeltaRepresentation::FullImage {
        return Ok(AccountBodyDeltaHandoff {
            old_account_hash,
            new_account_hash: next.account_hash,
            representation,
            payload: AccountBodyDeltaHandoffPayload::FullImage,
        });
    }

    if let (AccountBodyDeltaRepresentation::ImageRanges, Some(previous)) =
        (representation, previous)
    {
        // `avm-block.md` `ImageRanges`: the ranges of chunk 0 over the first
        // `max_account_chunk_bytes` bytes of the previous image.
        let chunk_size = usize::try_from(config.limits.max_account_chunk_bytes)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        let previous_bytes = previous.canonical_bytes;
        let base = &previous_bytes[..previous_bytes.len().min(chunk_size)];
        scratch.clear();
        scratch.extend_from_slice(
            &u32::try_from(next_len)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
                .to_le_bytes(),
        );
        chunk_ranges::encode_chunk_ranges(0, base, next.canonical_bytes, scratch)?;
        if next_len <= usize_to_u64(scratch.len())? {
            scratch.clear();
            return Ok(AccountBodyDeltaHandoff {
                old_account_hash,
                new_account_hash: next.account_hash,
                representation: AccountBodyDeltaRepresentation::FullImage,
                payload: AccountBodyDeltaHandoffPayload::FullImage,
            });
        }
        return Ok(AccountBodyDeltaHandoff {
            old_account_hash,
            new_account_hash: next.account_hash,
            representation,
            payload: AccountBodyDeltaHandoffPayload::ImageRanges {
                payload_bytes: std::mem::take(scratch),
            },
        });
    }

    let (manifest_range, changed_chunks_range, changed_chunk_count) =
        build_chunk_delta_bytes(previous, next, scratch, config)?;
    // The payload also carries `changed_chunk_count` (4 bytes).
    if previous.is_some() && next_len <= usize_to_u64(scratch.len() + 4)? {
        scratch.clear();
        return Ok(AccountBodyDeltaHandoff {
            old_account_hash,
            new_account_hash: next.account_hash,
            representation: AccountBodyDeltaRepresentation::FullImage,
            payload: AccountBodyDeltaHandoffPayload::FullImage,
        });
    }
    let payload_bytes = std::mem::take(scratch);
    Ok(AccountBodyDeltaHandoff {
        old_account_hash,
        new_account_hash: next.account_hash,
        representation,
        payload: AccountBodyDeltaHandoffPayload::ChunkDelta {
            payload_bytes,
            manifest_range,
            changed_chunks_range,
            changed_chunk_count,
        },
    })
}

fn resolve_account_body_delta_inner<'a>(
    handoff: &'a AccountBodyDeltaHandoff,
    next_owned_account: &'a OwnedAvmAccount,
) -> Result<AccountBodyDelta<'a>, AvmBlockError> {
    let next = next_owned_account.as_encoded_image();
    if handoff.new_account_hash != next.account_hash {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }

    let payload = match (handoff.representation, &handoff.payload) {
        (AccountBodyDeltaRepresentation::FullImage, AccountBodyDeltaHandoffPayload::FullImage) => {
            AccountBodyDeltaPayload::FullImage { canonical_bytes: next.canonical_bytes }
        }
        (
            AccountBodyDeltaRepresentation::ImageRanges,
            AccountBodyDeltaHandoffPayload::ImageRanges { payload_bytes },
        ) => wire::split_image_ranges(payload_bytes)?,
        (
            AccountBodyDeltaRepresentation::ChunkDelta,
            AccountBodyDeltaHandoffPayload::ChunkDelta {
                payload_bytes,
                manifest_range,
                changed_chunks_range,
                changed_chunk_count,
            },
        ) => {
            if manifest_range.start != 0
                || manifest_range.end != changed_chunks_range.start
                || changed_chunks_range.end != payload_bytes.len()
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            let manifest_bytes = payload_bytes
                .get(manifest_range.clone())
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            let changed_chunks_bytes = payload_bytes
                .get(changed_chunks_range.clone())
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            if manifest_bytes.is_empty() {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            AccountBodyDeltaPayload::ChunkDelta {
                manifest_bytes,
                changed_chunk_count: *changed_chunk_count,
                changed_chunks_bytes,
            }
        }
        _ => return Err(AvmBlockError::InvalidAccountBodyDelta),
    };

    Ok(AccountBodyDelta {
        old_account_hash: handoff.old_account_hash,
        new_account_hash: handoff.new_account_hash,
        representation: handoff.representation,
        payload,
    })
}

fn build_chunk_delta_bytes(
    previous: Option<&VerifiedAccountImage<'_>>,
    next: &EncodedAccountImage<'_>,
    scratch: &mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<(Range<usize>, Range<usize>, u32), AvmBlockError> {
    let next_bytes = next.canonical_bytes;
    let chunk_size_u32 = config.limits.max_account_chunk_bytes;
    if chunk_size_u32 == 0 {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let chunk_size =
        usize::try_from(chunk_size_u32).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    let total_len = next_bytes.len();
    let chunk_count =
        total_len.checked_add(chunk_size - 1).ok_or(AvmBlockError::InvalidAccountBodyDelta)?
            / chunk_size;
    let chunk_count_u32 =
        u32::try_from(chunk_count).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    if chunk_count_u32 == 0 || chunk_count_u32 > config.limits.max_account_chunks_per_account {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }

    let manifest_len = MANIFEST_HEADER_LEN
        .checked_add(
            chunk_count
                .checked_mul(CHUNK_HASH_LEN)
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
        )
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let temporary_len = manifest_len
        .checked_add(
            chunk_count
                .checked_mul(TEMPORARY_CHANGED_INDEX_LEN)
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
        )
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;

    scratch.clear();
    // Equal sealed image hashes need no temporary changed-index allocation.
    // This is only a reservation hint; the chunk comparison below is unchanged.
    let reservation = if previous.is_some_and(|image| image.account_hash == next.account_hash) {
        manifest_len
    } else {
        temporary_len
    };
    reserve_to_len(scratch, reservation)?;
    scratch.extend_from_slice(&usize_to_u64(total_len)?.to_le_bytes());
    scratch.extend_from_slice(&chunk_size_u32.to_le_bytes());
    scratch.extend_from_slice(&chunk_count_u32.to_le_bytes());
    scratch.resize(manifest_len, 0);

    let previous_bytes = previous.map(|image| image.canonical_bytes);
    for chunk_index in 0..chunk_count {
        let next_range = chunk_range(chunk_index, chunk_size, total_len)?;
        let next_chunk = &next_bytes[next_range.clone()];
        let next_chunk_hash = avm_canonical::hash_domain(HashDomain::AccountChunk, next_chunk);
        let hash_start = MANIFEST_HEADER_LEN
            .checked_add(
                chunk_index
                    .checked_mul(CHUNK_HASH_LEN)
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
            )
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let hash_end =
            hash_start.checked_add(CHUNK_HASH_LEN).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        scratch[hash_start..hash_end].copy_from_slice(&next_chunk_hash);

        let changed = match previous_bytes {
            Some(bytes) if next_range.start < bytes.len() => {
                let old_end = next_range
                    .start
                    .checked_add(chunk_size)
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?
                    .min(bytes.len());
                let old_chunk = &bytes[next_range.start..old_end];
                old_chunk != next_chunk
                    && avm_canonical::hash_domain(HashDomain::AccountChunk, old_chunk)
                        != next_chunk_hash
            }
            _ => true,
        };
        if changed {
            let chunk_index_u32 =
                u32::try_from(chunk_index).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
            scratch.extend_from_slice(&chunk_index_u32.to_le_bytes());
        }
    }

    let temporary_indices_len =
        scratch.len().checked_sub(manifest_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    if temporary_indices_len % TEMPORARY_CHANGED_INDEX_LEN != 0 {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let changed_count = temporary_indices_len / TEMPORARY_CHANGED_INDEX_LEN;
    let records_len = changed_count
        .checked_mul(CHANGED_CHUNK_RECORD_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let records_end =
        manifest_len.checked_add(records_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    reserve_to_len(scratch, records_end)?;
    scratch.resize(records_end, 0);

    for position in (0..changed_count).rev() {
        let source = manifest_len
            .checked_add(
                position
                    .checked_mul(TEMPORARY_CHANGED_INDEX_LEN)
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
            )
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let destination = manifest_len
            .checked_add(
                position
                    .checked_mul(CHANGED_CHUNK_RECORD_LEN)
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
            )
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        scratch.copy_within(source..source + TEMPORARY_CHANGED_INDEX_LEN, destination);
    }

    for position in 0..changed_count {
        let record_start = manifest_len + position * CHANGED_CHUNK_RECORD_LEN;
        let mut chunk_index_bytes = [0; 4];
        chunk_index_bytes.copy_from_slice(&scratch[record_start..record_start + 4]);
        let chunk_index_u32 = u32::from_le_bytes(chunk_index_bytes);
        let chunk_index =
            usize::try_from(chunk_index_u32).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        let next_range = chunk_range(chunk_index, chunk_size, total_len)?;
        let chunk = &next_bytes[next_range];
        let chunk_len =
            u32::try_from(chunk.len()).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        let hash_start = MANIFEST_HEADER_LEN + chunk_index * CHUNK_HASH_LEN;
        let mut chunk_hash = [0; CHUNK_HASH_LEN];
        chunk_hash.copy_from_slice(&scratch[hash_start..hash_start + CHUNK_HASH_LEN]);

        let payload_offset = usize_to_u64(scratch.len() - records_end)?;
        let record = &mut scratch[record_start..record_start + CHANGED_CHUNK_RECORD_LEN];
        record[4..36].copy_from_slice(&chunk_hash);
        record[36..40].copy_from_slice(&chunk_len.to_le_bytes());
        record[40..48].copy_from_slice(&payload_offset.to_le_bytes());
        // The base chunk is the same index of the previous image, clipped to
        // its length; a chunk beyond it has an empty base.
        let base = chunk_index
            .checked_mul(chunk_size)
            .and_then(|start| {
                let bytes = previous_bytes?;
                bytes.get(start..bytes.len().min(start.checked_add(chunk_size)?))
            })
            .unwrap_or(&[]);
        chunk_ranges::encode_chunk_ranges(chunk_index, base, chunk, scratch)?;
    }

    let final_len = scratch.len();
    Ok((
        0..manifest_len,
        manifest_len..final_len,
        u32::try_from(changed_count).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
    ))
}

fn checked_account_image_len(
    image: &[u8],
    config: &AvmExecutionConfig,
) -> Result<u64, AvmBlockError> {
    let maximum_len =
        avm_account_codec::checked_max_image_len_for(image.first().copied().unwrap_or(0), config)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let image_len = usize_to_u64(image.len())?;
    if image_len > maximum_len {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(image_len)
}

fn chunk_range(
    index: usize,
    chunk_size: usize,
    total_len: usize,
) -> Result<Range<usize>, AvmBlockError> {
    let start = index.checked_mul(chunk_size).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    if start >= total_len {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let end =
        start.checked_add(chunk_size).ok_or(AvmBlockError::InvalidAccountBodyDelta)?.min(total_len);
    Ok(start..end)
}

fn reserve_to_len(bytes: &mut Vec<u8>, required_len: usize) -> Result<(), AvmBlockError> {
    let additional =
        required_len.checked_sub(bytes.len()).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    bytes.reserve_exact(additional);
    Ok(())
}

fn usize_to_u64(value: usize) -> Result<u64, AvmBlockError> {
    u64::try_from(value).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)
}

fn record_boundary(function_id: &'static str) {
    emit_block_diagnostic(function_id, None);
}

fn record_result<T>(function_id: &'static str, result: &Result<T, AvmBlockError>) {
    if let Err(error) = result {
        emit_block_diagnostic(function_id, Some(error.code()));
    }
}

fn emit_block_diagnostic(function_id: &'static str, error_code: Option<&'static str>) {
    avm_types::emit_diagnostic_at(
        avm_types::diagnostics::DiagnosticLevel::for_failure(error_code.is_some()),
        DIAG_TARGET,
        function_id,
        || DiagRecord {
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
            counter_id: None,
            counter_value: None,
        },
    );
}

impl AvmBlockError {
    const fn code(self) -> &'static str {
        match self {
            Self::InvalidHeader => "InvalidHeader",
            Self::InvalidSectionDirectory => "InvalidSectionDirectory",
            Self::InvalidSectionRoot => "InvalidSectionRoot",
            Self::InvalidEventProofRoot => "InvalidEventProofRoot",
            Self::InvalidAccountBodyDelta => "InvalidAccountBodyDelta",
            Self::InvalidMessageQueueDelta => "InvalidMessageQueueDelta",
            Self::InvalidEventLog => "InvalidEventLog",
            Self::InvalidStateCheckpointRecord => "InvalidStateCheckpointRecord",
            Self::InvalidCodeDeployRecord => "InvalidCodeDeployRecord",
            Self::InvalidCommitment => "InvalidCommitment",
        }
    }
}

mod chunk_ranges;
pub use chunk_ranges::changed_chunk_ranges;
pub use chunk_ranges::changed_chunk_zero_header;
pub use chunk_ranges::code_deploy_full_image;
pub use chunk_ranges::full_image_required;
pub use chunk_ranges::image_ranges_header;
pub use chunk_ranges::rebuild_changed_chunk;
pub use chunk_ranges::rebuild_image_ranges;
pub use chunk_ranges::ChangedChunkRanges;
pub use chunk_ranges::CHUNK_BYTE_RANGE_HEADER_LEN;
pub use chunk_ranges::CHUNK_ZERO_HEADER_LEN;

#[cfg(test)]
#[path = "../tests/support/final_block_fixture.rs"]
mod final_block_fixture;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn funded_code_deploy_image_fits_the_derived_full_image_bound() {
    let config = avm_config::fixtures::valid_core_profile_minimal();
    let record = avm_account_codec::AvmAccountRecord {
        flags: 2,
        selected_code_id: [0; 32],
        rent: Default::default(),
        extra: (0..u32::from(config.limits.max_extra_currencies_per_account))
            .map(|id| (id, 1))
            .collect(),
        data: avm_account_codec::AvmAccountData {
            data: vec![0; avm_config::max_code_deploy_account_data_bytes(&config.limits) as usize],
        },
    };
    let owner = avm_account_codec::encode_account_owned(record, &mut Vec::new(), &config).unwrap();
    let image = owner.as_encoded_image();
    assert_eq!(
        checked_account_image_len(image.canonical_bytes, &config),
        Ok(image.canonical_bytes.len() as u64)
    );
}
