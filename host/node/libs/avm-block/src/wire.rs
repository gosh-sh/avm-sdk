//! Dependency-closed canonical AVM block wire primitives.
//!
//! These routines deliberately operate on byte-local data. They neither
//! manufacture owner-module state plans nor resolve topology-owned thread
//! slots. Public block assembly and parsing can use them once those declared
//! inputs are available at the module boundary.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Range;

use avm_canonical::hash_domain;
use avm_canonical::HashDomain;
use avm_config::AvmExecutionConfig;
use avm_config::ConfigSnapshot;
use avm_event_capnp_codec::parse_ring_record_frame;
use avm_event_ring::EventRingUpdatePlan;
use avm_event_ring::InternalEventRingKey;
pub(super) use avm_event_ring::RingRecordUpdate as InternalEventRingUpdateView;
use avm_event_ring::RingRecordWrite;
use avm_external_ingress::parse_bm_auth_token;
use avm_external_ingress::BmPaidIngressDelta;
use avm_message_codec::deploy_message_targets;
use avm_message_codec::internal_message_destination_and_deploy;
use avm_message_codec::message_hash;
use avm_message_codec::parse_message_view;
use avm_message_codec::MessageView;
use avm_state_index::encode_state_commitment;
use avm_state_index::AccountInfoOp;
use avm_state_index::AvmStateCommitment;
use avm_state_index::StateUpdatePlan;
use avm_types::AccountAddress;
use avm_types::ThreadId;
use rayon::iter::IndexedParallelIterator;
use rayon::iter::IntoParallelRefIterator;
use rayon::iter::ParallelIterator;
use rayon::slice::ParallelSlice;

use super::AccountBodyDelta;
use super::AccountBodyDeltaPayload;
use super::AccountBodyDeltaRepresentation;
use super::AccountCreationAuthorization;
use super::AccountUpdate;
use super::AvmBlockCommitment;
use super::AvmBlockError;
use super::AvmBlockHeader;
use super::AvmSnapshotStateCommitment;
use super::CodeDeployRecord;
use super::ConsumedIncomingMessageRangePayload;
use super::EconomicsDeltaRecord;
use super::ExternalIngressSubsection;
use super::MessageQueueDelta;
use super::ProducedInternalMessageBundle;
use super::ProducedInternalMessageBundleView;
use super::SameBlockLocalMessagePayload;
use super::SectionDirectoryEntry;
use super::SectionKind;
use super::StateCheckpointCommitRecord;
use super::StateCheckpointRecord;
use super::StateCheckpointRevealRecord;
use super::CODE_DEPLOY_ACCOUNT_FLAGS;
use super::UNATTRIBUTED_EXTERNAL;

const BLOCK_MAGIC: &[u8; 4] = b"AVMB";
const BLOCK_VERSION: u16 = 1;
const BLOCK_HEADER_LEN: usize = 336;
const BLOCK_COMMITMENT_INPUT_LEN: usize = 328;
const BLOCK_BYTE_ROOT_RANGE: Range<usize> = 264..296;
const SECTION_DIRECTORY_ENTRY_LEN: usize = 56;
const SECTION_KIND_COUNT: usize = 12;
// Pinned BLAKE3's x86_64 guidance puts the Rayon crossover at 128 KiB.
const PARALLEL_BLAKE3_MIN_LEN: usize = 128 * 1024;
// Inline validation was faster at this size on the registered full-image block.
const SERIAL_CANDIDATE_ROOT_MAX_LEN: usize = 210_920;
const CODE_DEPLOY_SECTION_HEADER_LEN: usize = 4;
const CODE_DEPLOY_RECORD_LEN: usize = 156;

const ACCOUNT_DAPP_GROUP_LEN: usize = 40;
const ACCOUNT_UPDATE_LEN: usize = 46;
const ACCOUNT_BODY_DELTA_LEN: usize = 82;
const ACCOUNT_MANIFEST_HEADER_LEN: usize = 16;
const ACCOUNT_CHUNK_HASH_LEN: usize = 32;
const CHANGED_CHUNK_COUNT_LEN: usize = 4;
/// `ImageRanges` payload: `new_image_len u32 LE` before its `ChunkRangeSet`.
const IMAGE_RANGES_LEN_LEN: usize = 4;
const CHANGED_CHUNK_RECORD_LEN: usize = 48;
const CONSUMED_MESSAGE_RANGE_LEN: usize = 68;
const CONSUMED_MESSAGE_RECORD_LEN: usize = 12;
const SAME_BLOCK_MESSAGE_PAYLOAD_HEADER_LEN: usize = 4;
const SAME_BLOCK_MESSAGE_RECORD_LEN: usize = 120;
const PRODUCED_BUNDLE_DIRECTORY_PREFIX_LEN: usize = 36;
const PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN: usize = 54;
const THREAD_ID_LEN: usize = std::mem::size_of::<ThreadId>();
const PRODUCED_BUNDLE_SOURCE_THREAD_OFFSET: usize = 2;
const PRODUCED_BUNDLE_SOURCE_BLOCK_OFFSET: usize =
    PRODUCED_BUNDLE_SOURCE_THREAD_OFFSET + THREAD_ID_LEN;
const PRODUCED_BUNDLE_MESSAGE_COUNT_OFFSET: usize = PRODUCED_BUNDLE_SOURCE_BLOCK_OFFSET + 32;
const PRODUCED_BUNDLE_HEADER_LEN: usize = PRODUCED_BUNDLE_MESSAGE_COUNT_OFFSET + 4;

const _: [(); 34] = [(); THREAD_ID_LEN];

const RING_UPDATE_LEN: usize = 80;
const ECONOMICS_RECORD_LEN: usize = 120;
const BM_PAID_INGRESS_RECORD_LEN: usize = 40;
const CHECKPOINT_SECTION_HEADER_LEN: usize = 8;
const CHECKPOINT_COMMIT_LEN: usize = 189;
const CHECKPOINT_REVEAL_LEN: usize = 169;

#[derive(Clone, Debug)]
pub(super) struct WireBlockPart<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) header: AvmBlockHeader,
    pub(super) section_directory: Vec<SectionDirectoryEntry>,
    sections: Vec<WireSection<'a>>,
    pub(super) commitment: AvmBlockCommitment,
}

#[derive(Clone, Copy, Debug)]
struct WireSection<'a> {
    entry: SectionDirectoryEntry,
    bytes: &'a [u8],
}

#[derive(Clone, Debug)]
pub(super) struct EncodedWireSection<'a> {
    pub(super) kind: SectionKind,
    pub(super) item_count: u32,
    pub(super) bytes: EncodedWireBytes<'a>,
}

#[derive(Clone, Debug)]
pub(super) enum EncodedWireBytes<'a> {
    Encoded(Cow<'a, [u8]>),
    MessageQueue(super::MessageQueueSectionPlan<'a>),
    ProducedBundles(ProducedBundleSectionPlan<'a>),
}

impl<'a> From<Vec<u8>> for EncodedWireBytes<'a> {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Encoded(bytes.into())
    }
}
impl<'a> From<&'a [u8]> for EncodedWireBytes<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self::Encoded(bytes.into())
    }
}
impl EncodedWireBytes<'_> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Encoded(bytes) => bytes.len(),
            Self::MessageQueue(plan) => plan.encoded_len,
            Self::ProducedBundles(plan) => plan.encoded_len,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn append_to(&self, bytes: &mut Vec<u8>) -> Result<Option<&[u8]>, AvmBlockError> {
        match self {
            Self::Encoded(source) => {
                bytes.extend_from_slice(source);
                Ok(Some(source.as_ref()))
            }
            Self::MessageQueue(plan) => {
                super::append_message_queue_delta_section(plan, bytes)?;
                Ok(None)
            }
            Self::ProducedBundles(plan) => {
                append_produced_bundle_section(plan, bytes)?;
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod candidate_root_tests;
#[cfg(test)]
pub(super) mod direct_section_tests;

pub(super) fn parse_wire_block<'a>(
    bytes: &'a [u8],
    config: &ConfigSnapshot,
) -> Result<WireBlockPart<'a>, AvmBlockError> {
    if bytes.len() < BLOCK_HEADER_LEN
        || bytes.get(..4) != Some(BLOCK_MAGIC)
        || read_u16(bytes, 4, AvmBlockError::InvalidHeader)? != BLOCK_VERSION
        || read_u16(bytes, 6, AvmBlockError::InvalidHeader)? != 0
        || read_array::<32>(bytes, 8, AvmBlockError::InvalidHeader)? != config.config_hash
        || bytes.get(330..336) != Some(&[0; 6])
    {
        return Err(AvmBlockError::InvalidHeader);
    }

    let header = AvmBlockHeader {
        config_hash: read_array(bytes, 8, AvmBlockError::InvalidHeader)?,
        routing_view_id: read_array(bytes, 40, AvmBlockError::InvalidHeader)?,
        previous_state_commitment: parse_state_commitment(bytes, 72)?,
        next_state_commitment: parse_state_commitment(bytes, 168)?,
        avm_block_byte_root: read_array(bytes, 264, AvmBlockError::InvalidHeader)?,
        event_proof_root: read_array(bytes, 296, AvmBlockError::InvalidHeader)?,
    };
    let section_count = usize::from(read_u16(bytes, 328, AvmBlockError::InvalidHeader)?);
    if section_count > SECTION_KIND_COUNT {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    let directory_len = section_count
        .checked_mul(SECTION_DIRECTORY_ENTRY_LEN)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let directory_end = BLOCK_HEADER_LEN
        .checked_add(directory_len)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    if directory_end > bytes.len() {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }

    let mut section_directory = Vec::with_capacity(section_count);
    let mut sections = Vec::with_capacity(section_count);
    let mut previous_kind = None;
    let mut expected_section_offset = directory_end;
    for index in 0..section_count {
        let entry_offset = BLOCK_HEADER_LEN
            .checked_add(
                index
                    .checked_mul(SECTION_DIRECTORY_ENTRY_LEN)
                    .ok_or(AvmBlockError::InvalidSectionDirectory)?,
            )
            .ok_or(AvmBlockError::InvalidSectionDirectory)?;
        let kind = parse_section_kind(read_u16(
            bytes,
            entry_offset,
            AvmBlockError::InvalidSectionDirectory,
        )?)?;
        let flags = read_u16(bytes, entry_offset + 2, AvmBlockError::InvalidSectionDirectory)?;
        let item_count = read_u32(bytes, entry_offset + 4, AvmBlockError::InvalidSectionDirectory)?;
        let offset = read_u64(bytes, entry_offset + 8, AvmBlockError::InvalidSectionDirectory)?;
        let byte_len = read_u64(bytes, entry_offset + 16, AvmBlockError::InvalidSectionDirectory)?;
        let section_byte_root =
            read_array(bytes, entry_offset + 24, AvmBlockError::InvalidSectionDirectory)?;
        let start = usize::try_from(offset).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
        let len = usize::try_from(byte_len).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
        let end = start.checked_add(len).ok_or(AvmBlockError::InvalidSectionDirectory)?;
        if flags != 0
            || item_count == 0
            || len == 0
            || previous_kind.is_some_and(|previous| previous >= kind)
            || start != expected_section_offset
            || end > bytes.len()
        {
            return Err(AvmBlockError::InvalidSectionDirectory);
        }
        let entry = SectionDirectoryEntry {
            section_kind: kind,
            flags,
            item_count,
            offset,
            byte_len,
            section_byte_root,
        };
        let section_bytes = bytes.get(start..end).ok_or(AvmBlockError::InvalidSectionDirectory)?;
        section_directory.push(entry);
        sections.push(WireSection { entry, bytes: section_bytes });
        previous_kind = Some(kind);
        expected_section_offset = end;
    }
    if expected_section_offset != bytes.len() {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }

    Ok(WireBlockPart {
        bytes,
        header,
        section_directory,
        sections,
        commitment: compute_block_commitment(bytes)?,
    })
}

pub(super) struct WireAssemblyOptions {
    pub(super) relocate_retained_ring: bool,
    pub(super) diagnostic: bool,
}

#[cfg(test)]
pub(super) fn assemble_wire_block(
    routing_view_id: [u8; 32],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    event_proof_root: [u8; 32],
    sections: &[EncodedWireSection<'_>],
    config: &ConfigSnapshot,
    relocate_retained_ring: bool,
) -> Result<(Vec<u8>, AvmBlockCommitment), AvmBlockError> {
    assemble_wire_block_with_diagnostics(
        routing_view_id,
        previous_state_commitment,
        next_state_commitment,
        event_proof_root,
        sections,
        config,
        WireAssemblyOptions { relocate_retained_ring, diagnostic: false },
    )
}

pub(super) fn assemble_wire_block_with_diagnostics(
    routing_view_id: [u8; 32],
    previous_state_commitment: AvmStateCommitment,
    next_state_commitment: AvmStateCommitment,
    event_proof_root: [u8; 32],
    sections: &[EncodedWireSection<'_>],
    config: &ConfigSnapshot,
    options: WireAssemblyOptions,
) -> Result<(Vec<u8>, AvmBlockCommitment), AvmBlockError> {
    let WireAssemblyOptions { relocate_retained_ring, diagnostic } = options;
    let assembly_clock = diagnostic.then(std::time::Instant::now);
    if sections.windows(2).any(|pair| pair[0].kind >= pair[1].kind)
        || sections.iter().any(|section| section.item_count == 0 || section.bytes.is_empty())
    {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    let section_count =
        u16::try_from(sections.len()).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let directory_len = sections
        .len()
        .checked_mul(SECTION_DIRECTORY_ENTRY_LEN)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let first_section_offset = BLOCK_HEADER_LEN
        .checked_add(directory_len)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let payload_len = sections.iter().try_fold(0usize, |length, section| {
        length.checked_add(section.bytes.len()).ok_or(AvmBlockError::InvalidSectionDirectory)
    })?;
    let total_len =
        first_section_offset.checked_add(payload_len).ok_or(AvmBlockError::InvalidHeader)?;

    let mut bytes = Vec::with_capacity(total_len);
    bytes.extend_from_slice(BLOCK_MAGIC);
    bytes.extend_from_slice(&BLOCK_VERSION.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&config.config_hash);
    bytes.extend_from_slice(&routing_view_id);
    bytes.extend_from_slice(&encode_state_commitment(&previous_state_commitment));
    bytes.extend_from_slice(&encode_state_commitment(&next_state_commitment));
    bytes.extend_from_slice(&[0; 32]);
    bytes.extend_from_slice(&event_proof_root);
    bytes.extend_from_slice(&section_count.to_le_bytes());
    bytes.extend_from_slice(&[0; 6]);

    // Relocate retained bytes in their final buffer before hashing the section.
    bytes.resize(first_section_offset, 0);
    let header_ns = assembly_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let mut copy_relocate_ns = 0;
    let mut section_hash_ns = 0;
    for (index, section) in sections.iter().enumerate() {
        let phase_clock = diagnostic.then(std::time::Instant::now);
        let section_offset = bytes.len();
        let wire_offset =
            u64::try_from(section_offset).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
        // Prepared queue/bundle sections encode directly into this final range.
        // The historical copy/relocate diagnostic now includes that emission;
        // the outer block-build timer remains the comparable full boundary.
        let encoded_hash_source = section.bytes.append_to(&mut bytes)?;
        #[cfg(test)]
        direct_section_tests::record_write(
            section.kind,
            matches!(&section.bytes, EncodedWireBytes::Encoded(_)),
            section.bytes.len(),
        );
        let payload = &mut bytes[section_offset..];
        let section_bytes: &[u8] = if relocate_retained_ring
            && section.kind == SectionKind::InternalEventRingDelta
        {
            relocate_internal_event_ring_delta(
                payload,
                usize::try_from(section.item_count).map_err(|_| AvmBlockError::InvalidEventLog)?,
                wire_offset,
            )?;
            payload
        } else {
            // Reuse the original immutable encoding when it already exists.
            // Direct plans have only their newly emitted final-buffer range.
            encoded_hash_source.unwrap_or(payload)
        };
        copy_relocate_ns += phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
        let phase_clock = diagnostic.then(std::time::Instant::now);
        let section_root = parallel_assembly_hash(section_bytes, b"")
            .unwrap_or_else(|| *blake3::hash(section_bytes).as_bytes());
        section_hash_ns += phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
        let entry_offset = BLOCK_HEADER_LEN + index * SECTION_DIRECTORY_ENTRY_LEN;
        let entry = &mut bytes[entry_offset..entry_offset + SECTION_DIRECTORY_ENTRY_LEN];
        entry[..2].copy_from_slice(&(section.kind as u16).to_le_bytes());
        entry[4..8].copy_from_slice(&section.item_count.to_le_bytes());
        entry[8..16].copy_from_slice(&wire_offset.to_le_bytes());
        entry[16..24].copy_from_slice(
            &u64::try_from(section.bytes.len())
                .map_err(|_| AvmBlockError::InvalidSectionDirectory)?
                .to_le_bytes(),
        );
        entry[24..56].copy_from_slice(&section_root);
    }
    if bytes.len() != total_len {
        return Err(AvmBlockError::InvalidHeader);
    }
    // Assembly wrote a zero root slot and has only appended directory/payload
    // bytes since. Hash that exact preimage without a copy; received blocks
    // still use compute_block_byte_root's explicit zero-slot projection.
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let byte_root = match parallel_assembly_hash(&bytes, b"AVM_BLOCK_BYTES") {
        Some(root) => root,
        None => compute_block_byte_root(&bytes)?,
    };
    bytes[BLOCK_BYTE_ROOT_RANGE].copy_from_slice(&byte_root);
    let block_hash_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
    let phase_clock = diagnostic.then(std::time::Instant::now);
    let commitment = compute_block_commitment(&bytes)?;
    if diagnostic {
        let commitment_ns = phase_clock.map_or(0, |clock| clock.elapsed().as_nanos());
        let assembly_body_ns = assembly_clock.map_or(0, |clock| clock.elapsed().as_nanos());
        eprintln!(
            "AVM_BLOCK_ASSEMBLY_STAGES avm_block_commitment={:?} header_ns={header_ns} copy_relocate_ns={copy_relocate_ns} section_hash_ns={section_hash_ns} block_hash_ns={block_hash_ns} commitment_ns={commitment_ns} assembly_body_ns={assembly_body_ns} payload_bytes={payload_len} canonical_bytes={total_len} sections={}",
            commitment.0,
            sections.len(),
        );
    }
    Ok((bytes, commitment))
}

fn parallel_assembly_hash(bytes: &[u8], domain: &[u8]) -> Option<[u8; 32]> {
    if bytes.len() < PARALLEL_BLAKE3_MIN_LEN || !on_parallel_worker() {
        return None;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    #[cfg(test)]
    super::tests::record_parallel_assembly_hash(bytes, domain);
    hasher.update_rayon(bytes);
    Some(*hasher.finalize().as_bytes())
}

fn on_parallel_worker() -> bool {
    // Check the worker context first: current_num_threads alone can initialize
    // Rayon's global pool when called by a non-worker.
    rayon::current_thread_index().is_some() && rayon::current_num_threads() > 1
}

pub(super) fn validate_wire_roots(
    block: &WireBlockPart<'_>,
    event_records: &[&[u8]],
    config: &AvmExecutionConfig,
    allow_parallel: bool,
) -> Result<AvmBlockCommitment, AvmBlockError> {
    // `event_records` is the ordered canonical-event projection retained by
    // the event codec for this EventLog section. Validate its cheap section
    // binding before hashing any section bytes so payload-shape failures keep
    // precedence over committed-root failures.
    match block.section(SectionKind::EventLog) {
        Some((entry, _)) if usize::try_from(entry.item_count).ok() == Some(event_records.len()) => {
        }
        None if event_records.is_empty() => {}
        _ => return Err(AvmBlockError::InvalidEventLog),
    }
    let parallel =
        allow_parallel && block.bytes.len() > SERIAL_CANDIDATE_ROOT_MAX_LEN && on_parallel_worker();
    let sections = || {
        #[cfg(test)]
        candidate_root_tests::observe_root_start(block.bytes, parallel);
        let matches = |section: &WireSection<'_>| {
            let root = if parallel { parallel_assembly_hash(section.bytes, b"") } else { None }
                .unwrap_or_else(|| *blake3::hash(section.bytes).as_bytes());
            root == section.entry.section_byte_root
        };
        let valid = if parallel {
            block.sections.par_iter().all(matches)
        } else {
            block.sections.iter().all(matches)
        };
        valid.then_some(()).ok_or(AvmBlockError::InvalidSectionRoot)
    };
    let events = || {
        #[cfg(test)]
        candidate_root_tests::observe_root_start(block.bytes, parallel);
        let root = project_event_proof_root(event_records, config, parallel)?;
        (root == block.header.event_proof_root)
            .then_some(())
            .ok_or(AvmBlockError::InvalidEventProofRoot)
    };
    let block_bytes = || {
        #[cfg(test)]
        candidate_root_tests::observe_root_start(block.bytes, parallel);
        let root = project_block_byte_root(block.bytes, parallel)?;
        (root == block.header.avm_block_byte_root)
            .then_some(())
            .ok_or(AvmBlockError::InvalidSectionRoot)
    };
    if parallel {
        // All three projections read the same immutable bytes. Consume their
        // results in the serial validation order regardless of completion.
        let (sections, (events, block_bytes)) =
            rayon::join(sections, || rayon::join(events, block_bytes));
        sections?;
        events?;
        block_bytes?;
    } else {
        sections()?;
        events()?;
        block_bytes()?;
    }
    Ok(block.commitment)
}

/// Verifies the content of every event of a log, on the workers of the caller's
/// pool if it has more than one. Each failure is `InvalidEventLog`.
pub(super) fn verify_event_records(
    event_records: &[&[u8]],
    config: &ConfigSnapshot,
) -> Result<(), AvmBlockError> {
    let verify = |event: &&[u8]| {
        avm_event_capnp_codec::verify_capnp_event(
            event,
            &config.event_schema_profile,
            &config.config,
        )
        .map(drop)
        .map_err(|_| AvmBlockError::InvalidEventLog)
    };
    if !on_parallel_worker() {
        return event_records.iter().try_for_each(verify);
    }
    let context = avm_types::diagnostics::capture_context();
    event_records.par_iter().try_for_each(|event| context.run(|| verify(event)))
}

pub(super) fn compute_event_proof_root(
    event_records: &[&[u8]],
    config: &AvmExecutionConfig,
) -> Result<[u8; 32], AvmBlockError> {
    project_event_proof_root(event_records, config, on_parallel_worker())
}

fn project_event_proof_root(
    event_records: &[&[u8]],
    config: &AvmExecutionConfig,
    parallel: bool,
) -> Result<[u8; 32], AvmBlockError> {
    let mut commitments = Vec::with_capacity(event_records.len());
    u32::try_from(event_records.len().saturating_sub(1))
        .map_err(|_| AvmBlockError::InvalidEventProofRoot)?;
    if parallel {
        event_records
            .par_iter()
            .enumerate()
            .with_min_len(32)
            .map(|(index, event)| hash_event_record(index as u32, event))
            .collect_into_vec(&mut commitments);
    } else {
        commitments.extend(
            event_records
                .iter()
                .enumerate()
                .map(|(index, event)| hash_event_record(index as u32, event)),
        );
    }
    compute_event_proof_root_from_commitments(&commitments, config, parallel)
}

fn compute_event_proof_root_from_commitments(
    commitments: &[[u8; 32]],
    config: &AvmExecutionConfig,
    parallel: bool,
) -> Result<[u8; 32], AvmBlockError> {
    let zero_child = hash_domain(HashDomain::EventProofNode, b"");
    if commitments.is_empty() {
        return Ok(zero_child);
    }
    let arity = usize::from(config.system.event_proof_tree_arity);
    if arity < 2 {
        return Err(AvmBlockError::InvalidEventProofRoot);
    }
    if commitments.len() == 1 {
        return commitments.first().copied().ok_or(AvmBlockError::InvalidEventProofRoot);
    }

    let mut current = Vec::new();
    let mut next = Vec::new();
    let mut level = commitments;
    let hash_node = |children: &[[u8; 32]]| {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"AVM_EVENT_PROOF_NODE");
        hasher.update(children.as_flattened());
        for _ in children.len()..arity {
            hasher.update(&zero_child);
        }
        *hasher.finalize().as_bytes()
    };
    while level.len() > 1 {
        let next_len = level.len().div_ceil(arity);
        next.clear();
        next.reserve_exact(next_len);
        if parallel {
            level.par_chunks(arity).with_min_len(32).map(hash_node).collect_into_vec(&mut next);
        } else {
            next.extend(level.chunks(arity).map(hash_node));
        }
        std::mem::swap(&mut current, &mut next);
        level = &current;
    }
    current.first().copied().ok_or(AvmBlockError::InvalidEventProofRoot)
}

/// Siblings of `event_index` level by level, built with the padding and level
/// hashing of `compute_event_proof_root_from_commitments`.
pub(super) fn build_event_inclusion_path(
    commitments: &[[u8; 32]],
    event_index: u32,
    config: &AvmExecutionConfig,
) -> Result<Vec<[u8; 32]>, AvmBlockError> {
    let arity = usize::from(config.system.event_proof_tree_arity);
    let mut position =
        usize::try_from(event_index).map_err(|_| AvmBlockError::InvalidEventProofRoot)?;
    if arity < 2 || position >= commitments.len() {
        return Err(AvmBlockError::InvalidEventProofRoot);
    }
    let zero_child = hash_domain(HashDomain::EventProofNode, b"");
    let mut node_bytes =
        Vec::with_capacity(arity.checked_mul(32).ok_or(AvmBlockError::InvalidEventProofRoot)?);
    let mut path = Vec::new();
    let mut level = Vec::new();
    let mut next = Vec::new();
    let mut current = commitments;
    while current.len() > 1 {
        let base = position - position % arity;
        path.reserve(arity - 1);
        for slot in base..base + arity {
            if slot != position {
                path.push(current.get(slot).copied().unwrap_or(zero_child));
            }
        }
        next.clear();
        next.reserve_exact(current.len().div_ceil(arity));
        for children in current.chunks(arity) {
            node_bytes.clear();
            for child in children {
                node_bytes.extend_from_slice(child);
            }
            for _ in children.len()..arity {
                node_bytes.extend_from_slice(&zero_child);
            }
            next.push(hash_domain(HashDomain::EventProofNode, &node_bytes));
        }
        std::mem::swap(&mut level, &mut next);
        current = &level;
        position /= arity;
    }
    Ok(path)
}

pub(super) fn verify_event_inclusion_path(
    event_index: u32,
    event_record: &[u8],
    siblings: &[[u8; 32]],
    event_proof_root: [u8; 32],
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    let arity = usize::from(config.system.event_proof_tree_arity);
    if arity < 2 || !siblings.len().is_multiple_of(arity - 1) {
        return Err(AvmBlockError::InvalidEventProofRoot);
    }
    let mut position =
        usize::try_from(event_index).map_err(|_| AvmBlockError::InvalidEventProofRoot)?;
    let mut current = hash_event_record(event_index, event_record);
    for level in siblings.chunks_exact(arity - 1) {
        let slot = position % arity;
        // Byte-equivalent to hash_domain(EventProofNode, children) without
        // copying the children into one buffer.
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"AVM_EVENT_PROOF_NODE");
        for (index, sibling) in level.iter().enumerate() {
            if index == slot {
                hasher.update(&current);
            }
            hasher.update(sibling);
        }
        if slot == arity - 1 {
            hasher.update(&current);
        }
        current = *hasher.finalize().as_bytes();
        position /= arity;
    }
    if position != 0 || current != event_proof_root {
        return Err(AvmBlockError::InvalidEventProofRoot);
    }
    Ok(())
}

impl WireBlockPart<'_> {
    pub(super) fn section(&self, kind: SectionKind) -> Option<(SectionDirectoryEntry, &[u8])> {
        self.sections
            .binary_search_by_key(&kind, |section| section.entry.section_kind)
            .ok()
            .and_then(|index| self.sections.get(index))
            .map(|section| (section.entry, section.bytes))
    }
}

fn compute_block_byte_root(bytes: &[u8]) -> Result<[u8; 32], AvmBlockError> {
    project_block_byte_root(bytes, false)
}

fn project_block_byte_root(bytes: &[u8], parallel: bool) -> Result<[u8; 32], AvmBlockError> {
    if bytes.len() < BLOCK_HEADER_LEN {
        return Err(AvmBlockError::InvalidHeader);
    }
    // `hash_domain` has no scatter/gather form. Stream the exact registered
    // BlockBytes preimage to avoid copying the full hot-path block solely to
    // zero the embedded root field.
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"AVM_BLOCK_BYTES");
    hasher.update(&bytes[..BLOCK_BYTE_ROOT_RANGE.start]);
    hasher.update(&[0; 32]);
    let tail = &bytes[BLOCK_BYTE_ROOT_RANGE.end..];
    if parallel && tail.len() >= PARALLEL_BLAKE3_MIN_LEN {
        hasher.update_rayon(tail);
    } else {
        hasher.update(tail);
    }
    Ok(*hasher.finalize().as_bytes())
}

fn compute_block_commitment(bytes: &[u8]) -> Result<AvmBlockCommitment, AvmBlockError> {
    #[cfg(test)]
    crate::test_decode_counts::HEADER_COMMITMENTS
        .set(crate::test_decode_counts::HEADER_COMMITMENTS.get() + 1);
    let input = bytes.get(..BLOCK_COMMITMENT_INPUT_LEN).ok_or(AvmBlockError::InvalidHeader)?;
    Ok(AvmBlockCommitment(hash_domain(HashDomain::BlockCommitment, input)))
}

/// The cheap header hash rejects a foreign frame before the one byte-root pass.
pub(super) fn verify_block_commitment(
    bytes: &[u8],
    commitment: AvmBlockCommitment,
) -> Result<(), AvmBlockError> {
    if bytes.len() < BLOCK_HEADER_LEN {
        return Err(AvmBlockError::InvalidHeader);
    }
    if compute_block_commitment(bytes)? != commitment {
        return Err(AvmBlockError::InvalidCommitment);
    }
    if compute_block_byte_root(bytes)? != bytes[BLOCK_BYTE_ROOT_RANGE] {
        return Err(AvmBlockError::InvalidSectionRoot);
    }
    Ok(())
}

pub(super) fn hash_event_record(index: u32, event: &[u8]) -> [u8; 32] {
    // This is byte-equivalent to hash_domain(EventRecord, index || event).
    // Streaming avoids allocating and copying every canonical event merely to
    // join the fixed index with its already-borrowed event bytes.
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"AVM_EVENT_RECORD");
    hasher.update(&index.to_le_bytes());
    hasher.update(event);
    *hasher.finalize().as_bytes()
}

pub(super) fn encode_checkpoint_records(
    records: &[StateCheckpointRecord],
) -> Result<Vec<u8>, AvmBlockError> {
    validate_checkpoint_records(records)?;
    let commit_count = records
        .iter()
        .take_while(|record| matches!(record, StateCheckpointRecord::Commit(_)))
        .count();
    let reveal_count = records
        .len()
        .checked_sub(commit_count)
        .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
    let encoded_len = CHECKPOINT_SECTION_HEADER_LEN
        .checked_add(
            commit_count
                .checked_mul(CHECKPOINT_COMMIT_LEN)
                .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?,
        )
        .and_then(|length| {
            reveal_count
                .checked_mul(CHECKPOINT_REVEAL_LEN)
                .and_then(|reveals| length.checked_add(reveals))
        })
        .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    bytes.extend_from_slice(
        &u32::try_from(commit_count)
            .map_err(|_| AvmBlockError::InvalidStateCheckpointRecord)?
            .to_le_bytes(),
    );
    bytes.extend_from_slice(
        &u32::try_from(reveal_count)
            .map_err(|_| AvmBlockError::InvalidStateCheckpointRecord)?
            .to_le_bytes(),
    );
    for record in records {
        match record {
            StateCheckpointRecord::Commit(record) => encode_checkpoint_commit(record, &mut bytes),
            StateCheckpointRecord::Reveal(record) => encode_checkpoint_reveal(record, &mut bytes),
        }
    }
    if bytes.len() != encoded_len {
        return Err(AvmBlockError::InvalidStateCheckpointRecord);
    }
    Ok(bytes)
}

/// Whether a record of this kind and detail carries a payload: `Uninit` and
/// `Duplicate` the code-elided envelope, `Failure` the full envelope except
/// for `CODE_WASMTIME_COMPILE_FAILED` (detail 12), and `Verify`, `Init`,
/// `Abort` and `Finalized` none; `None` for an unknown kind.
fn code_deploy_record_has_payload(record_kind: u8, detail: u8) -> Option<bool> {
    match record_kind {
        0 | 1 => Some(true),
        3 => Some(detail != 12),
        2 | 4 | 5 | 6 => Some(false),
        _ => None,
    }
}

/// The structure that both directions of the section require: records sorted by
/// `dst_account_address` and unique, a known `record_kind`, a payload exactly
/// where the kind carries one, and at most one `Init` record with `InitExecuted`
/// per `code_hash` (`avm-block.md` "Code Deploy Records").
fn validate_code_deploy_records(records: &[CodeDeployRecord<'_>]) -> Result<(), AvmBlockError> {
    let invalid = AvmBlockError::InvalidCodeDeployRecord;
    if records.is_empty()
        || records.windows(2).any(|pair| {
            address_bytes(pair[0].dst_account_address) >= address_bytes(pair[1].dst_account_address)
        })
    {
        return Err(invalid);
    }
    let mut init_code_hashes = BTreeSet::new();
    let mut publication_seen = false;
    for record in records {
        if matches!(record.record_kind, 2 | 3) && std::mem::replace(&mut publication_seen, true) {
            return Err(invalid);
        }
        if code_deploy_record_has_payload(record.record_kind, record.detail).ok_or(invalid)?
            == record.payload.is_empty()
        {
            return Err(invalid);
        }
        // `Init` (4) with `InitExecuted` (0): two of one code in a block would
        // publish its Code Library records twice.
        if (record.record_kind, record.detail) == (4, 0)
            && !init_code_hashes.insert(record.code_hash)
        {
            return Err(invalid);
        }
    }
    Ok(())
}

pub(super) fn encode_code_deploy_records(
    records: &[CodeDeployRecord<'_>],
) -> Result<Vec<u8>, AvmBlockError> {
    let invalid = AvmBlockError::InvalidCodeDeployRecord;
    validate_code_deploy_records(records)?;
    let payload_len = records
        .iter()
        .try_fold(0usize, |total, record| total.checked_add(record.payload.len()))
        .ok_or(invalid)?;
    let encoded_len = records
        .len()
        .checked_mul(CODE_DEPLOY_RECORD_LEN)
        .and_then(|length| length.checked_add(CODE_DEPLOY_SECTION_HEADER_LEN))
        .and_then(|length| length.checked_add(payload_len))
        .ok_or(invalid)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    bytes.extend_from_slice(&u32::try_from(records.len()).map_err(|_| invalid)?.to_le_bytes());
    let mut payload_offset = 0u64;
    for record in records {
        let payload_len = u64::try_from(record.payload.len()).map_err(|_| invalid)?;
        bytes.push(record.record_kind);
        bytes.push(record.detail);
        bytes.extend_from_slice(&record.function_count.to_le_bytes());
        bytes.extend_from_slice(&address_bytes(record.dst_account_address));
        bytes.extend_from_slice(&record.code_hash);
        bytes.extend_from_slice(&record.code_len.to_le_bytes());
        bytes.extend_from_slice(&record.created_at.to_le_bytes());
        bytes.extend_from_slice(&record.producer_id);
        bytes.extend_from_slice(&payload_offset.to_le_bytes());
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        payload_offset = payload_offset.checked_add(payload_len).ok_or(invalid)?;
    }
    for record in records {
        bytes.extend_from_slice(record.payload);
    }
    if bytes.len() != encoded_len {
        return Err(invalid);
    }
    Ok(bytes)
}

pub(super) fn parse_code_deploy_records<'a>(
    bytes: &'a [u8],
    item_count: u32,
    creation_authorizations: &mut HashMap<[u8; 64], AccountCreationAuthorization>,
) -> Result<Vec<CodeDeployRecord<'a>>, AvmBlockError> {
    let invalid = AvmBlockError::InvalidCodeDeployRecord;
    let record_count = read_u32(bytes, 0, invalid)?;
    if record_count != item_count {
        return Err(invalid);
    }
    let record_count = usize::try_from(record_count).map_err(|_| invalid)?;
    let payload_start = record_count
        .checked_mul(CODE_DEPLOY_RECORD_LEN)
        .and_then(|length| length.checked_add(CODE_DEPLOY_SECTION_HEADER_LEN))
        .ok_or(invalid)?;
    let payload_blob = bytes.get(payload_start..).ok_or(invalid)?;
    let mut records = Vec::with_capacity(record_count);
    let mut payload_end = 0usize;
    for index in 0..record_count {
        let record = &bytes[CODE_DEPLOY_SECTION_HEADER_LEN + index * CODE_DEPLOY_RECORD_LEN..]
            [..CODE_DEPLOY_RECORD_LEN];
        let payload_offset = usize::try_from(read_u64(record, 140, invalid)?).ok();
        let payload_len = usize::try_from(read_u64(record, 148, invalid)?).map_err(|_| invalid)?;
        if payload_offset != Some(payload_end) {
            return Err(invalid);
        }
        let next_end = payload_end.checked_add(payload_len).ok_or(invalid)?;
        let payload = payload_blob.get(payload_end..next_end).ok_or(invalid)?;
        payload_end = next_end;
        let record = CodeDeployRecord {
            record_kind: record[0],
            detail: record[1],
            function_count: read_u16(record, 2, invalid)?,
            dst_account_address: AccountAddress {
                dapp_id: read_array(record, 4, invalid)?,
                account_id: read_array(record, 36, invalid)?,
            },
            code_hash: read_array(record, 68, invalid)?,
            code_len: read_u32(record, 100, invalid)?,
            created_at: read_u32(record, 104, invalid)?,
            producer_id: read_array(record, 108, invalid)?,
            payload,
        };
        // InitExecuted precedes both queues and authorizes this exact address.
        if (record.record_kind, record.detail) == (4, 0) {
            creation_authorizations.insert(
                address_bytes(record.dst_account_address),
                AccountCreationAuthorization::InitExecuted,
            );
        }
        records.push(record);
    }
    if payload_end != payload_blob.len() {
        return Err(invalid);
    }
    validate_code_deploy_records(&records)?;
    Ok(records)
}

pub(super) fn parse_checkpoint_records(
    bytes: &[u8],
    item_count: u32,
) -> Result<Vec<StateCheckpointRecord>, AvmBlockError> {
    if bytes.len() < CHECKPOINT_SECTION_HEADER_LEN {
        return Err(AvmBlockError::InvalidStateCheckpointRecord);
    }
    let commit_count =
        usize::try_from(read_u32(bytes, 0, AvmBlockError::InvalidStateCheckpointRecord)?)
            .map_err(|_| AvmBlockError::InvalidStateCheckpointRecord)?;
    let reveal_count =
        usize::try_from(read_u32(bytes, 4, AvmBlockError::InvalidStateCheckpointRecord)?)
            .map_err(|_| AvmBlockError::InvalidStateCheckpointRecord)?;
    let total_count = commit_count
        .checked_add(reveal_count)
        .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
    if u32::try_from(total_count).ok() != Some(item_count) {
        return Err(AvmBlockError::InvalidStateCheckpointRecord);
    }
    let commits_len = commit_count
        .checked_mul(CHECKPOINT_COMMIT_LEN)
        .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
    let reveals_len = reveal_count
        .checked_mul(CHECKPOINT_REVEAL_LEN)
        .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
    let expected_len = CHECKPOINT_SECTION_HEADER_LEN
        .checked_add(commits_len)
        .and_then(|length| length.checked_add(reveals_len))
        .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
    if expected_len != bytes.len() {
        return Err(AvmBlockError::InvalidStateCheckpointRecord);
    }

    let mut records = Vec::with_capacity(total_count);
    let mut cursor = CHECKPOINT_SECTION_HEADER_LEN;
    for _ in 0..commit_count {
        let record = bytes
            .get(cursor..cursor + CHECKPOINT_COMMIT_LEN)
            .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
        records.push(StateCheckpointRecord::Commit(StateCheckpointCommitRecord {
            record_kind: *record.first().ok_or(AvmBlockError::InvalidStateCheckpointRecord)?,
            checkpoint_block_id: read_array(
                record,
                1,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            checkpoint_height: read_u64(record, 33, AvmBlockError::InvalidStateCheckpointRecord)?,
            snapshot_state_commitment: AvmSnapshotStateCommitment(read_array(
                record,
                41,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?),
            snapshot_manifest_hash: read_array(
                record,
                73,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            state_format_version: read_u32(
                record,
                105,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            snapshot_total_bytes: read_u64(
                record,
                109,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            snapshot_chunk_count: read_u64(
                record,
                117,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            config_hash: read_array(record, 125, AvmBlockError::InvalidStateCheckpointRecord)?,
            routing_view_id: read_array(record, 157, AvmBlockError::InvalidStateCheckpointRecord)?,
        }));
        cursor += CHECKPOINT_COMMIT_LEN;
    }
    for _ in 0..reveal_count {
        let record = bytes
            .get(cursor..cursor + CHECKPOINT_REVEAL_LEN)
            .ok_or(AvmBlockError::InvalidStateCheckpointRecord)?;
        records.push(StateCheckpointRecord::Reveal(StateCheckpointRevealRecord {
            record_kind: *record.first().ok_or(AvmBlockError::InvalidStateCheckpointRecord)?,
            commit_hash: read_array(record, 1, AvmBlockError::InvalidStateCheckpointRecord)?,
            checkpoint_block_id: read_array(
                record,
                33,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            checkpoint_height: read_u64(record, 65, AvmBlockError::InvalidStateCheckpointRecord)?,
            snapshot_state_commitment: AvmSnapshotStateCommitment(read_array(
                record,
                73,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?),
            snapshot_manifest_hash: read_array(
                record,
                105,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
            outer_attestation_commitment: read_array(
                record,
                137,
                AvmBlockError::InvalidStateCheckpointRecord,
            )?,
        }));
        cursor += CHECKPOINT_REVEAL_LEN;
    }
    validate_checkpoint_records(&records)?;
    Ok(records)
}

fn validate_checkpoint_records(records: &[StateCheckpointRecord]) -> Result<(), AvmBlockError> {
    let mut previous_key = None;
    let mut commit_hashes = BTreeSet::new();
    let mut reveal_hashes = BTreeSet::new();
    let mut commits = BTreeMap::new();
    for record in records {
        let key = checkpoint_sort_key(record)?;
        if previous_key.is_some_and(|previous| previous >= key) {
            return Err(AvmBlockError::InvalidStateCheckpointRecord);
        }
        previous_key = Some(key);
        match record {
            StateCheckpointRecord::Commit(commit) => {
                if commit.record_kind != 0 {
                    return Err(AvmBlockError::InvalidStateCheckpointRecord);
                }
                let mut encoded = Vec::with_capacity(CHECKPOINT_COMMIT_LEN);
                encode_checkpoint_commit(commit, &mut encoded);
                let hash = hash_domain(HashDomain::StateCheckpointCommit, &encoded);
                if !commit_hashes.insert(hash) {
                    return Err(AvmBlockError::InvalidStateCheckpointRecord);
                }
                commits.insert(hash, *commit);
            }
            StateCheckpointRecord::Reveal(reveal) => {
                if reveal.record_kind != 1 {
                    return Err(AvmBlockError::InvalidStateCheckpointRecord);
                }
                let mut encoded = Vec::with_capacity(CHECKPOINT_REVEAL_LEN);
                encode_checkpoint_reveal(reveal, &mut encoded);
                if !reveal_hashes.insert(hash_domain(HashDomain::StateCheckpointReveal, &encoded)) {
                    return Err(AvmBlockError::InvalidStateCheckpointRecord);
                }
                if let Some(commit) = commits.get(&reveal.commit_hash) {
                    if commit.checkpoint_block_id != reveal.checkpoint_block_id
                        || commit.checkpoint_height != reveal.checkpoint_height
                        || commit.snapshot_state_commitment != reveal.snapshot_state_commitment
                        || commit.snapshot_manifest_hash != reveal.snapshot_manifest_hash
                    {
                        return Err(AvmBlockError::InvalidStateCheckpointRecord);
                    }
                }
            }
        }
    }
    Ok(())
}

fn checkpoint_sort_key(
    record: &StateCheckpointRecord,
) -> Result<(u8, u64, [u8; 32], [u8; 32]), AvmBlockError> {
    match record {
        StateCheckpointRecord::Commit(record) if record.record_kind == 0 => {
            Ok((0, record.checkpoint_height, record.checkpoint_block_id, [0; 32]))
        }
        StateCheckpointRecord::Reveal(record) if record.record_kind == 1 => {
            Ok((1, record.checkpoint_height, record.checkpoint_block_id, record.commit_hash))
        }
        _ => Err(AvmBlockError::InvalidStateCheckpointRecord),
    }
}

pub(super) fn encode_checkpoint_commit(record: &StateCheckpointCommitRecord, bytes: &mut Vec<u8>) {
    bytes.push(record.record_kind);
    bytes.extend_from_slice(&record.checkpoint_block_id);
    bytes.extend_from_slice(&record.checkpoint_height.to_le_bytes());
    bytes.extend_from_slice(&record.snapshot_state_commitment.0);
    bytes.extend_from_slice(&record.snapshot_manifest_hash);
    bytes.extend_from_slice(&record.state_format_version.to_le_bytes());
    bytes.extend_from_slice(&record.snapshot_total_bytes.to_le_bytes());
    bytes.extend_from_slice(&record.snapshot_chunk_count.to_le_bytes());
    bytes.extend_from_slice(&record.config_hash);
    bytes.extend_from_slice(&record.routing_view_id);
}

fn encode_checkpoint_reveal(record: &StateCheckpointRevealRecord, bytes: &mut Vec<u8>) {
    bytes.push(record.record_kind);
    bytes.extend_from_slice(&record.commit_hash);
    bytes.extend_from_slice(&record.checkpoint_block_id);
    bytes.extend_from_slice(&record.checkpoint_height.to_le_bytes());
    bytes.extend_from_slice(&record.snapshot_state_commitment.0);
    bytes.extend_from_slice(&record.snapshot_manifest_hash);
    bytes.extend_from_slice(&record.outer_attestation_commitment);
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AccountDappGroup {
    pub(super) dapp_id: [u8; 32],
    first_update_index: usize,
    update_count: usize,
}

#[derive(Clone, Debug)]
pub(super) struct EncodedAccountIndexSections {
    pub(super) dapp_ids: Vec<[u8; 32]>,
    pub(super) group_bytes: Vec<u8>,
    pub(super) update_bytes: Vec<u8>,
    // Index-aligned with the producer's immutably borrowed account-body deltas:
    // None proves FullImage; Some retains ChunkDelta count metadata for revalidation.
    producer_body_validation: Vec<Option<u32>>,
    validation_profile: AccountIndexValidationProfile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccountIndexValidationProfile {
    max_full_replace_account_bytes: u32,
    max_account_chunk_bytes: u32,
    max_account_chunks_per_account: u32,
    max_extra_currencies_per_account: u16,
    max_account_data_bytes: u32,
}

impl AccountIndexValidationProfile {
    fn from_config(config: &AvmExecutionConfig) -> Self {
        Self {
            max_full_replace_account_bytes: config.limits.max_full_replace_account_bytes,
            max_account_chunk_bytes: config.limits.max_account_chunk_bytes,
            max_account_chunks_per_account: config.limits.max_account_chunks_per_account,
            max_extra_currencies_per_account: config.limits.max_extra_currencies_per_account,
            max_account_data_bytes: config.limits.max_account_data_bytes,
        }
    }
}

fn validate_account_index_config(
    plan: &StateUpdatePlan,
    body_deltas: &[AccountBodyDelta<'_>],
    config: &AvmExecutionConfig,
) -> Result<Vec<Option<u32>>, AvmBlockError> {
    // `max_dirty_accounts` bounds one executor input, not this block-wide
    // collection of already-coalesced account lanes.
    if body_deltas.len() > plan.account_delta.len() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let mut producer_validation = Vec::with_capacity(body_deltas.len());
    for delta in body_deltas {
        producer_validation.push(validate_account_body_delta_encoding_shape(delta, config)?);
    }
    Ok(producer_validation)
}

pub(super) fn retained_producer_body_validation<'a>(
    sections: &'a EncodedAccountIndexSections,
    plan: &StateUpdatePlan,
    body_deltas: &[AccountBodyDelta<'_>],
    config: &AvmExecutionConfig,
) -> Result<Cow<'a, [Option<u32>]>, AvmBlockError> {
    if sections.validation_profile == AccountIndexValidationProfile::from_config(config) {
        return Ok(Cow::Borrowed(&sections.producer_body_validation));
    }
    validate_account_index_config(plan, body_deltas, config).map(Cow::Owned)
}

pub(super) fn encode_account_index_sections(
    plan: &StateUpdatePlan,
    message_queue_delta: &MessageQueueDelta<'_>,
    body_deltas: &[AccountBodyDelta<'_>],
    config: &AvmExecutionConfig,
) -> Result<EncodedAccountIndexSections, AvmBlockError> {
    #[cfg(test)]
    crate::test_encode_counts::record_account_index();

    let producer_body_validation = validate_account_index_config(plan, body_deltas, config)?;
    let mut referenced_deltas = vec![false; body_deltas.len()];
    let mut previous_address = None;
    let mut update_bytes = Vec::new();
    let update_bytes_len = plan
        .account_delta
        .len()
        .checked_mul(ACCOUNT_UPDATE_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    update_bytes.reserve_exact(update_bytes_len);
    for update in &plan.account_delta {
        let address = address_bytes(update.address);
        if update.address.dapp_id == [0; 32]
            || update.address.account_id == [0; 32]
            || previous_address.is_some_and(|previous| previous >= address)
            || update.next_info.is_some_and(|info| {
                info.address != update.address || info.last_trans_lt != update.last_trans_lt
            })
            || matches!(update.op, AccountInfoOp::Delete)
                && (update.previous_account_hash.is_none() || update.next_info.is_some())
            || !matches!(update.op, AccountInfoOp::Delete) && update.next_info.is_none()
        {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        previous_address = Some(address);

        if let Some(index) = update.body_delta_index {
            let index =
                usize::try_from(index).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
            let delta = body_deltas.get(index).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            let next_hash = update
                .next_info
                .map(|info| info.account_hash)
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            if matches!(update.op, AccountInfoOp::Delete)
                || delta.old_account_hash != update.previous_account_hash.unwrap_or([0; 32])
                || delta.new_account_hash != next_hash
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            *referenced_deltas.get_mut(index).ok_or(AvmBlockError::InvalidAccountBodyDelta)? = true;
        } else if let (Some(previous_hash), Some(next_info)) =
            (update.previous_account_hash, update.next_info)
        {
            if previous_hash != next_info.account_hash {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
        }

        update_bytes.extend_from_slice(&update.address.account_id);
        update_bytes.push(match update.op {
            AccountInfoOp::Set => 0,
            AccountInfoOp::Delete => 1,
            AccountInfoOp::Freeze => 2,
            AccountInfoOp::Unfreeze => 3,
        });
        update_bytes.push(0);
        update_bytes.extend_from_slice(&update.body_delta_index.unwrap_or(u32::MAX).to_le_bytes());
        update_bytes.extend_from_slice(&update.last_trans_lt.to_le_bytes());
    }
    if update_bytes.len() != update_bytes_len
        || referenced_deltas.iter().any(|referenced| !referenced)
    {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }

    let mut dapp_set = BTreeSet::new();
    for update in &plan.account_delta {
        dapp_set.insert(update.address.dapp_id);
    }
    for range in &message_queue_delta.consumed_ranges {
        if range.account_address.dapp_id == [0; 32] || range.account_address.account_id == [0; 32] {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        dapp_set.insert(range.account_address.dapp_id);
    }
    let dapp_ids = dapp_set.into_iter().collect::<Vec<_>>();
    let group_bytes_len = dapp_ids
        .len()
        .checked_mul(ACCOUNT_DAPP_GROUP_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let mut group_bytes = Vec::with_capacity(group_bytes_len);
    let mut update_index = 0usize;
    for dapp_id in &dapp_ids {
        let first_update_index = update_index;
        while plan
            .account_delta
            .get(update_index)
            .is_some_and(|update| update.address.dapp_id == *dapp_id)
        {
            update_index += 1;
        }
        let update_count = update_index
            .checked_sub(first_update_index)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        group_bytes.extend_from_slice(dapp_id);
        group_bytes.extend_from_slice(
            &u32::try_from(first_update_index)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
                .to_le_bytes(),
        );
        group_bytes.extend_from_slice(
            &u32::try_from(update_count)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
                .to_le_bytes(),
        );
    }
    if update_index != plan.account_delta.len() || group_bytes.len() != group_bytes_len {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(EncodedAccountIndexSections {
        dapp_ids,
        group_bytes,
        update_bytes,
        producer_body_validation,
        validation_profile: AccountIndexValidationProfile::from_config(config),
    })
}

pub(super) fn parse_account_dapp_groups(
    bytes: &[u8],
    item_count: u32,
) -> Result<Vec<AccountDappGroup>, AvmBlockError> {
    let count = usize::try_from(item_count).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    if count
        .checked_mul(ACCOUNT_DAPP_GROUP_LEN)
        .filter(|expected| *expected == bytes.len())
        .is_none()
    {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let mut groups = Vec::with_capacity(count);
    let mut previous_dapp = None;
    for record in bytes.as_chunks::<ACCOUNT_DAPP_GROUP_LEN>().0.iter() {
        #[cfg(test)]
        crate::test_decode_counts::DAPP_GROUPS
            .set(crate::test_decode_counts::DAPP_GROUPS.get() + 1);
        let dapp_id = read_array(record, 0, AvmBlockError::InvalidAccountBodyDelta)?;
        if dapp_id == [0; 32] || previous_dapp.is_some_and(|previous| previous >= dapp_id) {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        previous_dapp = Some(dapp_id);
        groups.push(AccountDappGroup {
            dapp_id,
            first_update_index: usize::try_from(read_u32(
                record,
                32,
                AvmBlockError::InvalidAccountBodyDelta,
            )?)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
            update_count: usize::try_from(read_u32(
                record,
                36,
                AvmBlockError::InvalidAccountBodyDelta,
            )?)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
        });
    }
    Ok(groups)
}

pub(super) fn parse_account_updates(
    bytes: &[u8],
    item_count: u32,
    groups: &[AccountDappGroup],
    consumed_group_indices: &BTreeSet<usize>,
    _config: &AvmExecutionConfig,
) -> Result<Vec<AccountUpdate>, AvmBlockError> {
    let count = usize::try_from(item_count).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    if count.checked_mul(ACCOUNT_UPDATE_LEN).filter(|expected| *expected == bytes.len()).is_none() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let mut covered = 0usize;
    for (index, group) in groups.iter().enumerate() {
        if group.first_update_index != covered
            || group.update_count == 0 && !consumed_group_indices.contains(&index)
        {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        covered = covered
            .checked_add(group.update_count)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    }
    if covered != count || consumed_group_indices.iter().any(|index| *index >= groups.len()) {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }

    let mut updates = Vec::with_capacity(count);
    for group in groups {
        let group_end = group
            .first_update_index
            .checked_add(group.update_count)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let records_start = group
            .first_update_index
            .checked_mul(ACCOUNT_UPDATE_LEN)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let records_end = group_end
            .checked_mul(ACCOUNT_UPDATE_LEN)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let group_bytes =
            bytes.get(records_start..records_end).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let mut previous_account = None;
        for record in group_bytes.as_chunks::<ACCOUNT_UPDATE_LEN>().0.iter() {
            let account_id = read_array(record, 0, AvmBlockError::InvalidAccountBodyDelta)?;
            let op = *record.get(32).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            let flags = *record.get(33).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            if account_id == [0; 32]
                || previous_account.is_some_and(|previous| previous >= account_id)
                || !matches!(op, 0..=3)
                || flags != 0
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            previous_account = Some(account_id);
            let encoded_index = read_u32(record, 34, AvmBlockError::InvalidAccountBodyDelta)?;
            let op = match op {
                0 => AccountInfoOp::Set,
                1 => AccountInfoOp::Delete,
                2 => AccountInfoOp::Freeze,
                3 => AccountInfoOp::Unfreeze,
                _ => return Err(AvmBlockError::InvalidAccountBodyDelta),
            };
            updates.push(AccountUpdate {
                address: AccountAddress { dapp_id: group.dapp_id, account_id },
                op,
                flags,
                body_delta_index: (encoded_index != u32::MAX).then_some(encoded_index),
                last_trans_lt: read_u64(record, 38, AvmBlockError::InvalidAccountBodyDelta)?,
            });
        }
    }
    Ok(updates)
}

pub(super) fn encode_account_body_deltas(
    deltas: &[AccountBodyDelta<'_>],
    section_offset: u64,
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, AvmBlockError> {
    let mut changed_chunk_counts = Vec::with_capacity(deltas.len());
    for delta in deltas {
        changed_chunk_counts.push(validate_account_body_delta_encoding_shape(delta, config)?);
    }
    encode_account_body_deltas_from_changed_chunk_counts(
        deltas,
        &changed_chunk_counts,
        section_offset,
    )
}

pub(super) fn encode_producer_account_body_deltas(
    deltas: &[AccountBodyDelta<'_>],
    producer_validation: &[Option<u32>],
    section_offset: u64,
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, AvmBlockError> {
    if deltas.len() != producer_validation.len() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    for (delta, validation) in deltas.iter().zip(producer_validation) {
        if validation.is_none() {
            if delta.representation != AccountBodyDeltaRepresentation::FullImage
                || !matches!(delta.payload, AccountBodyDeltaPayload::FullImage { .. })
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
        } else if validate_account_body_delta_encoding_shape(delta, config)? != *validation {
            // ChunkDelta keeps the serializer's independent validation.
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
    }
    encode_account_body_deltas_from_changed_chunk_counts(
        deltas,
        producer_validation,
        section_offset,
    )
}

fn encode_account_body_deltas_from_changed_chunk_counts(
    deltas: &[AccountBodyDelta<'_>],
    changed_chunk_counts: &[Option<u32>],
    section_offset: u64,
) -> Result<Vec<u8>, AvmBlockError> {
    if deltas.len() != changed_chunk_counts.len() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let descriptor_len = deltas
        .len()
        .checked_mul(ACCOUNT_BODY_DELTA_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let payload_len = deltas.iter().zip(changed_chunk_counts).try_fold(
        0usize,
        |length, (delta, changed_chunk_count)| {
            length
                .checked_add(account_body_delta_payload_len(delta, *changed_chunk_count)?)
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)
        },
    )?;
    let encoded_len =
        descriptor_len.checked_add(payload_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let payload_start = section_offset
        .checked_add(
            u64::try_from(descriptor_len).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
        )
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    let mut payload_offset = payload_start;
    for (delta, changed_chunk_count) in deltas.iter().zip(changed_chunk_counts) {
        let payload_len = account_body_delta_payload_len(delta, *changed_chunk_count)?;
        bytes.extend_from_slice(&delta.old_account_hash);
        bytes.extend_from_slice(&delta.new_account_hash);
        bytes.push(match delta.representation {
            AccountBodyDeltaRepresentation::FullImage => 0,
            AccountBodyDeltaRepresentation::ChunkDelta => 1,
            AccountBodyDeltaRepresentation::ImageRanges => 2,
        });
        bytes.push(0);
        bytes.extend_from_slice(&payload_offset.to_le_bytes());
        bytes.extend_from_slice(
            &u64::try_from(payload_len)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
                .to_le_bytes(),
        );
        payload_offset = payload_offset
            .checked_add(
                u64::try_from(payload_len).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
            )
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    }
    for (delta, changed_chunk_count) in deltas.iter().zip(changed_chunk_counts) {
        match delta.payload {
            AccountBodyDeltaPayload::FullImage { canonical_bytes } => {
                if changed_chunk_count.is_some() {
                    return Err(AvmBlockError::InvalidAccountBodyDelta);
                }
                bytes.extend_from_slice(canonical_bytes);
            }
            AccountBodyDeltaPayload::ChunkDelta {
                manifest_bytes, changed_chunks_bytes, ..
            } => {
                let changed_chunk_count =
                    changed_chunk_count.ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
                bytes.extend_from_slice(manifest_bytes);
                bytes.extend_from_slice(&changed_chunk_count.to_le_bytes());
                bytes.extend_from_slice(changed_chunks_bytes);
            }
            AccountBodyDeltaPayload::ImageRanges { new_image_len, ranges } => {
                if *changed_chunk_count != Some(new_image_len) {
                    return Err(AvmBlockError::InvalidAccountBodyDelta);
                }
                bytes.extend_from_slice(&new_image_len.to_le_bytes());
                bytes.extend_from_slice(ranges);
            }
        }
    }
    if bytes.len() != encoded_len {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(bytes)
}

pub(super) fn parse_account_body_deltas<'a>(
    block_bytes: &'a [u8],
    section: SectionDirectoryEntry,
    config: &AvmExecutionConfig,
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
    let descriptor_bytes = block_bytes
        .get(section_start..payload_start)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    if block_bytes.get(payload_start..section_end).is_none() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }

    let mut deltas = Vec::with_capacity(count);
    let mut expected_payload_offset = payload_start;
    let mut body_pairs = BTreeSet::new();
    for descriptor in descriptor_bytes.as_chunks::<ACCOUNT_BODY_DELTA_LEN>().0.iter() {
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
        let payload_bytes =
            block_bytes.get(offset..end).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let delta = match representation {
            AccountBodyDeltaRepresentation::FullImage => {
                let delta = AccountBodyDelta {
                    old_account_hash,
                    new_account_hash,
                    representation,
                    payload: AccountBodyDeltaPayload::FullImage { canonical_bytes: payload_bytes },
                };
                validate_account_body_delta_shape(&delta, config)?;
                delta
            }
            AccountBodyDeltaRepresentation::ImageRanges => {
                let delta = AccountBodyDelta {
                    old_account_hash,
                    new_account_hash,
                    representation,
                    payload: split_image_ranges(payload_bytes)?,
                };
                validate_account_body_delta_shape(&delta, config)?;
                delta
            }
            AccountBodyDeltaRepresentation::ChunkDelta => {
                let (manifest_bytes, changed_chunk_count, changed_chunks_bytes) =
                    parse_chunk_delta_wire_payload(
                        payload_bytes,
                        old_account_hash == [0; 32],
                        config,
                    )?;
                AccountBodyDelta {
                    old_account_hash,
                    new_account_hash,
                    representation,
                    payload: AccountBodyDeltaPayload::ChunkDelta {
                        manifest_bytes,
                        changed_chunk_count,
                        changed_chunks_bytes,
                    },
                }
            }
        };
        deltas.push(delta);
        expected_payload_offset = end;
    }
    if expected_payload_offset != section_end {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(deltas)
}

pub(super) fn validate_account_section_links(
    updates: &[AccountUpdate],
    deltas: &[AccountBodyDelta<'_>],
) -> Result<(), AvmBlockError> {
    #[cfg(test)]
    crate::tests::record_account_link_pass();
    let mut referenced = vec![false; deltas.len()];
    let mut previous_address = None;
    for update in updates {
        let address = address_bytes(update.address);
        if previous_address.is_some_and(|previous| previous >= address) {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        previous_address = Some(address);
        if matches!(update.op, AccountInfoOp::Delete) && update.body_delta_index.is_some() {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        if let Some(index) = update.body_delta_index {
            let index =
                usize::try_from(index).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
            let marker = referenced.get_mut(index).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            *marker = true;
        }
    }
    if referenced.iter().any(|referenced| !referenced) {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(())
}

pub(super) fn validate_account_body_delta_shape(
    delta: &AccountBodyDelta<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    validate_account_body_delta_encoding_shape(delta, config).map(|_| ())
}

fn validate_account_body_delta_encoding_shape(
    delta: &AccountBodyDelta<'_>,
    config: &AvmExecutionConfig,
) -> Result<Option<u32>, AvmBlockError> {
    validate_account_body_delta_encoding_shape_inner(delta, config, &mut None)
}

pub(super) fn verified_account_body_image<'a>(
    delta: &AccountBodyDelta<'a>,
    config: &AvmExecutionConfig,
) -> Result<Option<avm_account_codec::VerifiedAccountImage<'a>>, AvmBlockError> {
    let mut proof = None;
    validate_account_body_delta_encoding_shape_inner(delta, config, &mut proof)?;
    Ok(proof)
}

pub(super) fn validate_retained_account_body_image<'a>(
    delta: &AccountBodyDelta<'a>,
    mut retained: Option<avm_account_codec::VerifiedAccountImage<'a>>,
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    validate_account_body_delta_encoding_shape_inner(delta, config, &mut retained).map(|_| ())
}

fn validate_account_body_delta_encoding_shape_inner<'a>(
    delta: &AccountBodyDelta<'a>,
    config: &AvmExecutionConfig,
    proof: &mut Option<avm_account_codec::VerifiedAccountImage<'a>>,
) -> Result<Option<u32>, AvmBlockError> {
    if delta.new_account_hash == [0; 32] {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    match delta.payload {
        AccountBodyDeltaPayload::FullImage { canonical_bytes } => {
            if delta.representation != AccountBodyDeltaRepresentation::FullImage
                || canonical_bytes.is_empty()
                || u64::try_from(canonical_bytes.len()).unwrap_or(u64::MAX)
                    > maximum_account_image_len(canonical_bytes.first(), config)?
                || delta.old_account_hash == [0; 32]
                    && u64::try_from(canonical_bytes.len()).unwrap_or(u64::MAX)
                        > u64::from(config.limits.max_full_replace_account_bytes)
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            if let Some(retained) = proof {
                if retained.account_hash != delta.new_account_hash
                    || !std::ptr::eq(retained.canonical_bytes, canonical_bytes)
                {
                    return Err(AvmBlockError::InvalidAccountBodyDelta);
                }
            } else {
                #[cfg(test)]
                crate::test_full_image_hash_counts::record();
                *proof = Some(
                    avm_account_codec::verify_account_image(
                        delta.new_account_hash,
                        canonical_bytes,
                    )
                    .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
                );
            }
            Ok(None)
        }
        AccountBodyDeltaPayload::ChunkDelta {
            manifest_bytes,
            changed_chunk_count,
            changed_chunks_bytes,
        } => {
            if delta.representation != AccountBodyDeltaRepresentation::ChunkDelta {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            let manifest = parse_account_manifest(manifest_bytes, config)?;
            let require_all_chunks = delta.old_account_hash == [0; 32];
            // A creation keeps the size rule; an existing account carries a
            // `ChunkDelta` only for a new image above one chunk (a one-chunk
            // image is `ImageRanges` or `FullImage`) and only when it is
            // shorter than the full image.
            let payload_len = manifest_bytes
                .len()
                .checked_add(CHANGED_CHUNK_COUNT_LEN)
                .and_then(|len| len.checked_add(changed_chunks_bytes.len()))
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
            if require_all_chunks
                && manifest.total_len <= u64::from(config.limits.max_full_replace_account_bytes)
                || !require_all_chunks
                    && (manifest.total_len <= u64::from(config.limits.max_account_chunk_bytes)
                        || u64::try_from(payload_len).unwrap_or(u64::MAX) >= manifest.total_len)
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            validate_changed_chunks(
                manifest,
                usize::try_from(changed_chunk_count)
                    .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
                changed_chunks_bytes,
                require_all_chunks,
                config,
            )?;
            Ok(Some(changed_chunk_count))
        }
        AccountBodyDeltaPayload::ImageRanges { new_image_len, ranges } => {
            // `avm-block.md` `ImageRanges`: an existing account whose new
            // image is one chunk, carried only when shorter than the image.
            let image_len = usize::try_from(new_image_len)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
            let mut first = None;
            let set_len =
                crate::chunk_ranges::parse_chunk_ranges(ranges, image_len, |offset, bytes| {
                    first.get_or_insert((offset, bytes));
                })?;
            let header = first.filter(|(offset, bytes)| {
                *offset == 0 && bytes.len() >= crate::CHUNK_ZERO_HEADER_LEN.min(image_len)
            });
            if delta.representation != AccountBodyDeltaRepresentation::ImageRanges
                || delta.old_account_hash == [0; 32]
                || image_len == 0
                || new_image_len > config.limits.max_account_chunk_bytes
                || set_len != ranges.len()
                || IMAGE_RANGES_LEN_LEN + ranges.len() >= image_len
                || u64::from(new_image_len)
                    > maximum_account_image_len(
                        header.and_then(|(_, bytes)| bytes.first()),
                        config,
                    )?
                || header.is_none()
            {
                return Err(AvmBlockError::InvalidAccountBodyDelta);
            }
            Ok(Some(new_image_len))
        }
    }
}

/// Splits an `ImageRanges` payload into `new_image_len` and its
/// `ChunkRangeSet` (`avm-block.md`, `ImageRanges` payload).
pub(super) fn split_image_ranges(
    payload: &[u8],
) -> Result<AccountBodyDeltaPayload<'_>, AvmBlockError> {
    let (len, ranges) = payload
        .split_first_chunk::<IMAGE_RANGES_LEN_LEN>()
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    Ok(AccountBodyDeltaPayload::ImageRanges { new_image_len: u32::from_le_bytes(*len), ranges })
}

pub(super) fn validate_full_account_images(
    deltas: &[AccountBodyDelta<'_>],
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    for delta in deltas {
        let AccountBodyDeltaPayload::FullImage { canonical_bytes } = delta.payload else {
            continue;
        };
        let verified =
            avm_account_codec::verify_account_image(delta.new_account_hash, canonical_bytes)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        avm_account_codec::decode_account(&verified, config)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct AccountManifest<'a> {
    bytes: &'a [u8],
    total_len: u64,
    chunk_size: usize,
    chunk_count: usize,
}

impl AccountManifest<'_> {
    fn chunk_len(self, index: usize) -> Result<usize, AvmBlockError> {
        if index >= self.chunk_count {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        if index + 1 < self.chunk_count {
            return Ok(self.chunk_size);
        }
        let preceding =
            index.checked_mul(self.chunk_size).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        usize::try_from(self.total_len)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
            .checked_sub(preceding)
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)
    }

    fn chunk_hash(self, index: usize) -> Result<[u8; 32], AvmBlockError> {
        if index >= self.chunk_count {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        let offset = ACCOUNT_MANIFEST_HEADER_LEN
            .checked_add(
                index
                    .checked_mul(ACCOUNT_CHUNK_HASH_LEN)
                    .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
            )
            .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        read_array(self.bytes, offset, AvmBlockError::InvalidAccountBodyDelta)
    }
}

fn parse_account_manifest<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<AccountManifest<'a>, AvmBlockError> {
    let (manifest, manifest_len) = parse_account_manifest_prefix(bytes, config)?;
    if manifest_len != bytes.len() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(manifest)
}

fn parse_account_manifest_prefix<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<(AccountManifest<'a>, usize), AvmBlockError> {
    if bytes.len() < ACCOUNT_MANIFEST_HEADER_LEN {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let total_len = read_u64(bytes, 0, AvmBlockError::InvalidAccountBodyDelta)?;
    let chunk_size = usize::try_from(read_u32(bytes, 8, AvmBlockError::InvalidAccountBodyDelta)?)
        .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    let chunk_count = usize::try_from(read_u32(bytes, 12, AvmBlockError::InvalidAccountBodyDelta)?)
        .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    let expected_len = ACCOUNT_MANIFEST_HEADER_LEN
        .checked_add(
            chunk_count
                .checked_mul(ACCOUNT_CHUNK_HASH_LEN)
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)?,
        )
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let total_len_usize =
        usize::try_from(total_len).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    if total_len == 0
        || chunk_size == 0
        || chunk_size
            != usize::try_from(config.limits.max_account_chunk_bytes)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
        || chunk_count == 0
        || chunk_count
            > usize::try_from(config.limits.max_account_chunks_per_account)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
        || total_len_usize.div_ceil(chunk_size) != chunk_count
    {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let manifest_bytes = bytes.get(..expected_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    Ok((
        AccountManifest { bytes: manifest_bytes, total_len, chunk_size, chunk_count },
        expected_len,
    ))
}

fn parse_chunk_delta_wire_payload<'a>(
    payload: &'a [u8],
    require_all_chunks: bool,
    config: &AvmExecutionConfig,
) -> Result<(&'a [u8], u32, &'a [u8]), AvmBlockError> {
    let (manifest, manifest_len) = parse_account_manifest_prefix(payload, config)?;
    if require_all_chunks
        && manifest.total_len <= u64::from(config.limits.max_full_replace_account_bytes)
    {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let count_end = manifest_len
        .checked_add(CHANGED_CHUNK_COUNT_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    if payload.len() < count_end {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let changed_chunk_count =
        usize::try_from(read_u32(payload, manifest_len, AvmBlockError::InvalidAccountBodyDelta)?)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
    if changed_chunk_count > manifest.chunk_count
        || changed_chunk_count
            > usize::try_from(config.limits.max_account_chunks_per_account)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?
    {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let records_len = changed_chunk_count
        .checked_mul(CHANGED_CHUNK_RECORD_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let records_end =
        count_end.checked_add(records_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    if records_end > payload.len() {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let changed_chunks_bytes =
        payload.get(count_end..).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    validate_changed_chunks(
        manifest,
        changed_chunk_count,
        changed_chunks_bytes,
        require_all_chunks,
        config,
    )?;
    Ok((
        manifest.bytes,
        u32::try_from(changed_chunk_count).map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?,
        changed_chunks_bytes,
    ))
}

fn validate_changed_chunks(
    manifest: AccountManifest<'_>,
    changed_chunk_count: usize,
    changed_chunks_bytes: &[u8],
    require_all_chunks: bool,
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    if changed_chunk_count > manifest.chunk_count {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    let records_len = changed_chunk_count
        .checked_mul(CHANGED_CHUNK_RECORD_LEN)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    let (records, blob) = changed_chunks_bytes
        .split_at_checked(records_len)
        .ok_or(AvmBlockError::InvalidAccountBodyDelta)?;

    // Stateless framing of each `ChunkRangeSet`; the overlay on the base chunk,
    // the chunk hash and the canonical range set are checked by the apply that
    // holds the previous image (`rebuild_changed_chunk`).
    let mut previous_index = None;
    let mut expected_payload_offset = 0usize;
    let mut flags = None;
    for (position, record) in records.as_chunks::<CHANGED_CHUNK_RECORD_LEN>().0.iter().enumerate() {
        let index = usize::try_from(read_u32(record, 0, AvmBlockError::InvalidAccountBodyDelta)?)
            .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        if index >= manifest.chunk_count
            || previous_index.is_some_and(|previous| previous >= index)
            || require_all_chunks && index != position
        {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        let chunk_hash = read_array::<32>(record, 4, AvmBlockError::InvalidAccountBodyDelta)?;
        let chunk_len =
            usize::try_from(read_u32(record, 36, AvmBlockError::InvalidAccountBodyDelta)?)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        if chunk_len != manifest.chunk_len(index)? || chunk_hash != manifest.chunk_hash(index)? {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        let payload_offset =
            usize::try_from(read_u64(record, 40, AvmBlockError::InvalidAccountBodyDelta)?)
                .map_err(|_| AvmBlockError::InvalidAccountBodyDelta)?;
        if payload_offset != expected_payload_offset {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        let set = blob.get(payload_offset..).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
        let mut ranges = 0usize;
        let mut first = None;
        let mut whole = false;
        let set_len = crate::chunk_ranges::parse_chunk_ranges(set, chunk_len, |offset, bytes| {
            if ranges == 0 {
                first = Some((offset, bytes));
                whole = offset == 0 && bytes.len() == chunk_len;
            }
            ranges += 1;
        })?;
        // A changed chunk 0 starts with the image header range; an account
        // that the delta creates carries each chunk as one whole range.
        if index == 0 {
            match first {
                Some((0, bytes)) if bytes.len() >= crate::CHUNK_ZERO_HEADER_LEN.min(chunk_len) => {
                    flags = bytes.first();
                }
                _ => return Err(AvmBlockError::InvalidAccountBodyDelta),
            }
        }
        if require_all_chunks && (ranges != 1 || !whole) {
            return Err(AvmBlockError::InvalidAccountBodyDelta);
        }
        previous_index = Some(index);
        expected_payload_offset =
            payload_offset.checked_add(set_len).ok_or(AvmBlockError::InvalidAccountBodyDelta)?;
    }
    if expected_payload_offset != blob.len()
        || require_all_chunks && changed_chunk_count != manifest.chunk_count
    {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    // The flags byte that starts chunk 0 names the kind of the account; a
    // delta that leaves chunk 0 unchanged keeps the contract maximum.
    if manifest.total_len > maximum_account_image_len(flags, config)? {
        return Err(AvmBlockError::InvalidAccountBodyDelta);
    }
    Ok(())
}

fn account_body_delta_payload_len(
    delta: &AccountBodyDelta<'_>,
    changed_chunk_count: Option<u32>,
) -> Result<usize, AvmBlockError> {
    match (delta.payload, changed_chunk_count) {
        (AccountBodyDeltaPayload::FullImage { canonical_bytes }, None) => Ok(canonical_bytes.len()),
        (
            AccountBodyDeltaPayload::ChunkDelta {
                manifest_bytes,
                changed_chunk_count,
                changed_chunks_bytes,
            },
            Some(validated_count),
        ) if changed_chunk_count == validated_count => manifest_bytes
            .len()
            .checked_add(CHANGED_CHUNK_COUNT_LEN)
            .and_then(|length| length.checked_add(changed_chunks_bytes.len()))
            .ok_or(AvmBlockError::InvalidAccountBodyDelta),
        (AccountBodyDeltaPayload::ImageRanges { new_image_len, ranges }, Some(validated_len))
            if new_image_len == validated_len =>
        {
            IMAGE_RANGES_LEN_LEN
                .checked_add(ranges.len())
                .ok_or(AvmBlockError::InvalidAccountBodyDelta)
        }
        _ => Err(AvmBlockError::InvalidAccountBodyDelta),
    }
}

/// The largest account image of the kind that its flags byte names: the image
/// of a code deploy account has its own maximum, every other image the contract
/// maximum (avm-block.md, `FullImage` payload; addressing-and-account-state.md,
/// chunking rules).
fn maximum_account_image_len(
    flags: Option<&u8>,
    config: &AvmExecutionConfig,
) -> Result<u64, AvmBlockError> {
    let maximum = if flags == Some(&CODE_DEPLOY_ACCOUNT_FLAGS) {
        avm_account_codec::checked_max_image_len_for(CODE_DEPLOY_ACCOUNT_FLAGS, config)
    } else {
        avm_account_codec::checked_max_image_len(config)
    };
    maximum.ok_or(AvmBlockError::InvalidAccountBodyDelta)
}

pub(super) fn encode_internal_event_ring_delta(
    plan: &EventRingUpdatePlan,
    section_offset: u64,
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, AvmBlockError> {
    if plan.updates.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(test)]
    crate::tests::RING_SECTION_ENCODINGS.set(crate::tests::RING_SECTION_ENCODINGS.get() + 1);
    let directory_len =
        plan.updates.len().checked_mul(RING_UPDATE_LEN).ok_or(AvmBlockError::InvalidEventLog)?;
    let payload_len = plan.updates.iter().try_fold(0usize, |length, update| {
        length.checked_add(update.record.len()).ok_or(AvmBlockError::InvalidEventLog)
    })?;
    let encoded_len =
        directory_len.checked_add(payload_len).ok_or(AvmBlockError::InvalidEventLog)?;
    let payload_start = section_offset
        .checked_add(u64::try_from(directory_len).map_err(|_| AvmBlockError::InvalidEventLog)?)
        .ok_or(AvmBlockError::InvalidEventLog)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    let mut previous_key = None;
    let mut payload_offset = payload_start;
    let hash = |update: &RingRecordWrite| *blake3::hash(&update.record).as_bytes();
    let hashes: Vec<[u8; 32]> = if on_parallel_worker() {
        plan.updates.par_iter().map(hash).collect()
    } else {
        plan.updates.iter().map(hash).collect()
    };
    for (update, hash) in plan.updates.iter().zip(hashes) {
        let ring_key = update.key.hash();
        if previous_key.is_some_and(|previous| previous >= ring_key) {
            return Err(AvmBlockError::InvalidEventLog);
        }
        parse_ring_record_frame(&update.record, config)
            .map_err(|_| AvmBlockError::InvalidEventLog)?;
        bytes.extend_from_slice(&ring_key);
        bytes.extend_from_slice(&payload_offset.to_le_bytes());
        bytes.extend_from_slice(
            &u64::try_from(update.record.len())
                .map_err(|_| AvmBlockError::InvalidEventLog)?
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&hash);
        payload_offset = payload_offset
            .checked_add(
                u64::try_from(update.record.len()).map_err(|_| AvmBlockError::InvalidEventLog)?,
            )
            .ok_or(AvmBlockError::InvalidEventLog)?;
        previous_key = Some(ring_key);
    }
    for update in &plan.updates {
        bytes.extend_from_slice(&update.record);
    }
    if bytes.len() != encoded_len {
        return Err(AvmBlockError::InvalidEventLog);
    }
    Ok(bytes)
}

pub(super) fn relocate_internal_event_ring_delta(
    encoded: &mut [u8],
    count: usize,
    section_offset: u64,
) -> Result<(), AvmBlockError> {
    section_offset
        .checked_add(u64::try_from(encoded.len()).map_err(|_| AvmBlockError::InvalidEventLog)?)
        .ok_or(AvmBlockError::InvalidEventLog)?;
    let directory_len = count.checked_mul(RING_UPDATE_LEN).ok_or(AvmBlockError::InvalidEventLog)?;
    let directory = encoded.get_mut(..directory_len).ok_or(AvmBlockError::InvalidEventLog)?;
    for entry in directory.as_chunks_mut::<RING_UPDATE_LEN>().0.iter_mut() {
        let offset = read_u64(entry, 32, AvmBlockError::InvalidEventLog)?
            .checked_add(section_offset)
            .ok_or(AvmBlockError::InvalidEventLog)?;
        entry[32..40].copy_from_slice(&offset.to_le_bytes());
    }
    Ok(())
}

pub(super) fn encode_bm_paid_ingress_delta(
    records: &[BmPaidIngressDelta],
) -> Result<Vec<u8>, AvmBlockError> {
    #[cfg(test)]
    crate::test_encode_counts::record_bm_paid_ingress();

    if records.is_empty() {
        return Ok(Vec::new());
    }
    let item_count =
        u32::try_from(records.len()).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    let encoded_len = records
        .len()
        .checked_mul(BM_PAID_INGRESS_RECORD_LEN)
        .ok_or(AvmBlockError::InvalidSectionDirectory)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    for record in records {
        bytes.extend_from_slice(&record.bm_id);
        bytes.extend_from_slice(&record.eligible_paid_success_external_count.to_le_bytes());
    }
    validate_bm_paid_ingress_delta(&bytes, item_count)?;
    Ok(bytes)
}

pub(super) fn parse_internal_event_ring_delta<'a>(
    block_bytes: &'a [u8],
    section: SectionDirectoryEntry,
    config: &AvmExecutionConfig,
) -> Result<Vec<InternalEventRingUpdateView<'a>>, AvmBlockError> {
    if section.section_kind != SectionKind::InternalEventRingDelta {
        return Err(AvmBlockError::InvalidEventLog);
    }
    // The update count has no cap of its own: the directory must fit the
    // section, which fits the block part (avm-event-ring.md).
    let count = usize::try_from(section.item_count).map_err(|_| AvmBlockError::InvalidEventLog)?;
    let section_start =
        usize::try_from(section.offset).map_err(|_| AvmBlockError::InvalidEventLog)?;
    let section_len =
        usize::try_from(section.byte_len).map_err(|_| AvmBlockError::InvalidEventLog)?;
    let section_end =
        section_start.checked_add(section_len).ok_or(AvmBlockError::InvalidEventLog)?;
    let directory_len = count.checked_mul(RING_UPDATE_LEN).ok_or(AvmBlockError::InvalidEventLog)?;
    let payload_start =
        section_start.checked_add(directory_len).ok_or(AvmBlockError::InvalidEventLog)?;
    let directory =
        block_bytes.get(section_start..payload_start).ok_or(AvmBlockError::InvalidEventLog)?;
    if block_bytes.get(payload_start..section_end).is_none() {
        return Err(AvmBlockError::InvalidEventLog);
    }

    let mut updates = Vec::with_capacity(count);
    let mut hashes = Vec::with_capacity(count);
    let mut previous_key = None;
    let mut expected_payload_offset = payload_start;
    for entry in directory.as_chunks::<RING_UPDATE_LEN>().0.iter() {
        let ring_key = read_array(entry, 0, AvmBlockError::InvalidEventLog)?;
        let offset = usize::try_from(read_u64(entry, 32, AvmBlockError::InvalidEventLog)?)
            .map_err(|_| AvmBlockError::InvalidEventLog)?;
        let len = usize::try_from(read_u64(entry, 40, AvmBlockError::InvalidEventLog)?)
            .map_err(|_| AvmBlockError::InvalidEventLog)?;
        let record_hash = read_array::<32>(entry, 48, AvmBlockError::InvalidEventLog)?;
        let end = offset.checked_add(len).ok_or(AvmBlockError::InvalidEventLog)?;
        if previous_key.is_some_and(|previous| previous >= ring_key)
            || len == 0
            || u64::try_from(len).unwrap_or(u64::MAX)
                > config.limits.max_internal_event_ring_bytes_per_account
            || offset != expected_payload_offset
            || end > section_end
        {
            return Err(AvmBlockError::InvalidEventLog);
        }
        let record = block_bytes.get(offset..end).ok_or(AvmBlockError::InvalidEventLog)?;
        hashes.push(record_hash);
        let record =
            parse_ring_record_frame(record, config).map_err(|_| AvmBlockError::InvalidEventLog)?;
        updates.push(InternalEventRingUpdateView { ring_key, record });
        previous_key = Some(ring_key);
        expected_payload_offset = end;
    }
    // Each failure of this section is `InvalidEventLog`, whichever comes first.
    let matches = |(update, hash): (&InternalEventRingUpdateView<'_>, &[u8; 32])| {
        blake3::hash(update.record.as_bytes()).as_bytes() == hash
    };
    let valid = if on_parallel_worker() {
        updates.par_iter().zip(&hashes).all(matches)
    } else {
        updates.iter().zip(&hashes).all(matches)
    };
    if expected_payload_offset != section_end || !valid {
        return Err(AvmBlockError::InvalidEventLog);
    }
    Ok(updates)
}

pub(super) fn validate_internal_event_ring_records(
    updates: &[InternalEventRingUpdateView<'_>],
    config: &ConfigSnapshot,
) -> Result<(), AvmBlockError> {
    let validate = |update: &InternalEventRingUpdateView<'_>| {
        avm_event_capnp_codec::decode_ring_events(
            update.record.as_bytes(),
            &config.event_schema_profile,
            &config.config,
        )
        .map_err(|_| AvmBlockError::InvalidEventLog)?;
        if let Some((src, event_class)) =
            update.record.identity(&config.config).map_err(|_| AvmBlockError::InvalidEventLog)?
        {
            let key = InternalEventRingKey { src, event_class };
            if key.hash() != update.ring_key {
                return Err(AvmBlockError::InvalidEventLog);
            }
        }
        Ok(())
    };
    // Each failure is `InvalidEventLog`, so the order of the updates decides nothing.
    if !on_parallel_worker() {
        return updates.iter().try_for_each(validate);
    }
    let context = avm_types::diagnostics::capture_context();
    updates.par_iter().try_for_each(|update| context.run(|| validate(update)))
}

pub(super) fn validate_code_registry_delta<'a>(
    bytes: &'a [u8],
    item_count: u32,
    config: &ConfigSnapshot,
) -> Result<avm_code_registry::CodeRegistryDelta<'a>, AvmBlockError> {
    avm_code_registry::parse_code_registry_delta(bytes, item_count, config)
        .map_err(|_| AvmBlockError::InvalidSectionDirectory)
}

pub(super) fn validate_economics_delta(bytes: &[u8], item_count: u32) -> Result<(), AvmBlockError> {
    visit_economics_records(economics_records(bytes, item_count)?, false, |_| Ok(()))
}

pub(super) fn economics_records(
    bytes: &[u8],
    item_count: u32,
) -> Result<&[[u8; ECONOMICS_RECORD_LEN]], AvmBlockError> {
    let error = AvmBlockError::InvalidSectionDirectory;
    if read_u32(bytes, 0, error)? != item_count {
        return Err(error);
    }
    let (records, tail) = bytes[4..].as_chunks::<ECONOMICS_RECORD_LEN>();
    if !tail.is_empty() || usize::try_from(item_count).ok() != Some(records.len()) {
        return Err(error);
    }
    Ok(records)
}

pub(super) fn visit_economics_records(
    records: &[[u8; ECONOMICS_RECORD_LEN]],
    legacy: bool,
    mut visit: impl FnMut(EconomicsDeltaRecord) -> Result<(), AvmBlockError>,
) -> Result<(), AvmBlockError> {
    let error = AvmBlockError::InvalidSectionDirectory;
    let mut previous = None;
    for record in records {
        #[cfg(test)]
        crate::test_decode_counts::ECONOMICS_RECORDS
            .set(crate::test_decode_counts::ECONOMICS_RECORDS.get() + 1);
        let decoded = EconomicsDeltaRecord {
            account_address: super::read_account_address(record, 0, error)?,
            currency_id: read_u32(record, 64, error)?,
            debit_amount: read_u128(record, 68, error)?,
            credit_amount: read_u128(record, 84, error)?,
            burn_amount: read_u128(record, 100, error)?,
            reason: read_u16(record, 116, error)?,
        };
        let address = decoded.account_address;
        if address.dapp_id == [0; 32]
            || address.account_id == [0; 32]
            || decoded.debit_amount == 0 && decoded.credit_amount == 0 && decoded.burn_amount == 0
            || !matches!(decoded.reason, 1..=17)
            || (legacy && decoded.reason == super::ACCOUNT_LIMIT_BURN_REASON)
            || read_u16(record, 118, error)? != 0
            || (matches!(
                decoded.reason,
                super::CONTRACT_BURN_REASON | super::ACCOUNT_LIMIT_BURN_REASON
            ) && (decoded.debit_amount != 0
                || decoded.credit_amount != 0
                || decoded.burn_amount == 0))
            || previous
                .is_some_and(|previous| !economics_record_follows(&previous, &decoded, legacy))
        {
            return Err(error);
        }
        previous = Some(decoded);
        visit(decoded)?;
    }
    Ok(())
}

/// Whether `record` may follow `previous` in the economics delta: by its key,
/// or as a further record of the same key, whose every amount continues a sum
/// that `previous` holds `u128::MAX` of (`avm-block.md` "EconomicsDelta and
/// Value Conservation").
pub(super) fn economics_record_follows(
    previous: &EconomicsDeltaRecord,
    record: &EconomicsDeltaRecord,
    legacy: bool,
) -> bool {
    let key = |record: &EconomicsDeltaRecord| {
        let address = record.account_address;
        (address.dapp_id, address.account_id, record.currency_id, record.reason)
    };
    match key(previous).cmp(&key(record)) {
        Ordering::Less => true,
        Ordering::Equal => {
            !legacy
                && [
                    (previous.debit_amount, record.debit_amount),
                    (previous.credit_amount, record.credit_amount),
                    (previous.burn_amount, record.burn_amount),
                ]
                .iter()
                .all(|(previous, amount)| *previous == u128::MAX || *amount == 0)
        }
        Ordering::Greater => false,
    }
}

pub(super) fn validate_bm_paid_ingress_delta(
    bytes: &[u8],
    item_count: u32,
) -> Result<(), AvmBlockError> {
    let count = usize::try_from(item_count).map_err(|_| AvmBlockError::InvalidSectionDirectory)?;
    if count
        .checked_mul(BM_PAID_INGRESS_RECORD_LEN)
        .filter(|expected| *expected == bytes.len())
        .is_none()
    {
        return Err(AvmBlockError::InvalidSectionDirectory);
    }
    let mut previous_bm_id = None;
    for record in bytes.as_chunks::<BM_PAID_INGRESS_RECORD_LEN>().0.iter() {
        let bm_id = read_array::<32>(record, 0, AvmBlockError::InvalidSectionDirectory)?;
        let eligible_count = read_u64(record, 32, AvmBlockError::InvalidSectionDirectory)?;
        if eligible_count == 0 || previous_bm_id.is_some_and(|previous| previous >= bm_id) {
            return Err(AvmBlockError::InvalidSectionDirectory);
        }
        previous_bm_id = Some(bm_id);
    }
    Ok(())
}

/// Shape facts for one exact immutable bundle slice, not a message-body proof.
pub(super) struct ProducedBundleShapeProof<'a> {
    bundles: &'a [ProducedInternalMessageBundle],
    max_thread_slots: u16,
    total_payload_len: Option<usize>,
}

/// All limits read by queue shape validation with message-body checks disabled.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct MessageQueueShapeLimits {
    inbox_bytes: u64,
    inbox_messages: u32,
    produced_thread_slots: u16,
}

impl From<&AvmExecutionConfig> for MessageQueueShapeLimits {
    fn from(config: &AvmExecutionConfig) -> Self {
        Self {
            inbox_bytes: config.limits.max_account_inbox_bytes,
            inbox_messages: config.limits.max_account_inbox_messages,
            produced_thread_slots: config.limits.max_produced_message_thread_slots,
        }
    }
}

pub(super) fn validate_message_queue_delta_owned(
    delta: &MessageQueueDelta<'_>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
) -> Result<(), AvmBlockError> {
    validate_message_queue_delta_owned_with_proof(delta, config, validate_message_bodies)
        .map(|_| ())
}

pub(super) fn validate_message_queue_delta_owned_with_proof<'a>(
    delta: &'a MessageQueueDelta<'_>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
) -> Result<ProducedBundleShapeProof<'a>, AvmBlockError> {
    validate_message_queue_delta_owned_inner(delta, config, validate_message_bodies, true, None)
}

pub(super) fn validate_message_queue_delta_with_verified_outbounds<'a>(
    delta: &'a MessageQueueDelta<'_>,
    config: &AvmExecutionConfig,
) -> Result<ProducedBundleShapeProof<'a>, AvmBlockError> {
    validate_message_queue_delta_owned_inner(delta, config, false, false, None)
}

#[derive(Default)]
pub(super) struct ReceivedQueueEvidence {
    pub(super) bm_token_ids: Vec<[u8; 32]>,
    pub(super) creation_authorizations: HashMap<[u8; 64], AccountCreationAuthorization>,
}

/// Retains the BM ids and first-consumed deploy destinations during received queue validation.
pub(super) fn validate_received_message_queue_delta(
    delta: &MessageQueueDelta<'_>,
    config: &AvmExecutionConfig,
) -> Result<ReceivedQueueEvidence, AvmBlockError> {
    let mut evidence = ReceivedQueueEvidence::default();
    validate_message_queue_delta_owned_inner(delta, config, false, true, Some(&mut evidence))?;
    Ok(evidence)
}

fn validate_message_queue_delta_owned_inner<'a>(
    delta: &'a MessageQueueDelta<'_>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
    validate_outgoing_hashes: bool,
    mut received: Option<&mut ReceivedQueueEvidence>,
) -> Result<ProducedBundleShapeProof<'a>, AvmBlockError> {
    let limits = MessageQueueShapeLimits::from(config);
    let mut previous_range: Option<(([u8; 64], u64), u64)> = None;
    let mut current_account = None;
    let mut current_account_count = 0u64;
    let mut current_account_bytes = 0u64;
    let mut external_count = 0usize;
    for range in &delta.consumed_ranges {
        let address = address_bytes(range.account_address);
        let first_for_account = current_account != Some(address);
        if first_for_account {
            current_account = Some(address);
            current_account_count = 0;
            current_account_bytes = 0;
        }
        current_account_count = current_account_count
            .checked_add(u64::from(range.count))
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        current_account_bytes = current_account_bytes
            .checked_add(
                u64::try_from(range.payload.message_bytes_blob.len())
                    .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
            )
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let key = (address, range.first_queue_seq);
        let range_end = range
            .first_queue_seq
            .checked_add(u64::from(range.count))
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        if range.count == 0
            || usize::try_from(range.count).ok() != Some(range.payload.records.len())
            || current_account_count > u64::from(limits.inbox_messages)
            || current_account_bytes > limits.inbox_bytes
            || previous_range.is_some_and(|(previous_key, previous_end)| {
                previous_key >= key
                    || previous_key.0 == address && range.first_queue_seq < previous_end
            })
        {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        external_count +=
            validate_consumed_payload(&range.payload, config, validate_message_bodies)?;
        if let Some(evidence) = received.as_mut().filter(|_| first_for_account) {
            // Range order and contiguous locators bind this first record to
            // the lowest consumed queue sequence for this address.
            let record = range.payload.records[0];
            let bytes = &range.payload.message_bytes_blob[..record.byte_len as usize];
            if deploy_message_targets(bytes, record.message_kind == 0, range.account_address) {
                evidence.creation_authorizations.insert(
                    address,
                    AccountCreationAuthorization::DurableDeploy {
                        queue_seq: range.first_queue_seq,
                    },
                );
            }
        }
        previous_range = Some((key, range_end));
    }
    validate_external_ingress_subsection(
        delta,
        external_count,
        received.as_mut().map(|evidence| &mut evidence.bm_token_ids),
    )?;
    let mut local_deploys_end = 0;
    let local_hashes = validate_same_block_payload_inner(
        &delta.same_block_local_messages,
        config,
        validate_message_bodies,
        validate_outgoing_hashes,
        received.is_some().then_some(&mut local_deploys_end),
    )?;
    if let Some(evidence) = received.filter(|_| local_deploys_end > 0) {
        authorize_local_deploys(delta, local_deploys_end, evidence);
    }
    let total_payload_len = if validate_outgoing_hashes {
        validate_produced_bundles_for_queue_delta(
            &delta.produced_internal_message_bundles,
            &local_hashes,
            config,
            validate_message_bodies,
        )?
    } else {
        validate_produced_bundle_shapes_owned_inner(
            &delta.produced_internal_message_bundles,
            config,
            false,
            false,
        )?
        .1
    };
    Ok(ProducedBundleShapeProof {
        bundles: &delta.produced_internal_message_bundles,
        max_thread_slots: limits.produced_thread_slots,
        total_payload_len,
    })
}

/// The external ingress subsection: present exactly when
/// externals are consumed; tokens are canonical, sorted, unique and
/// referenced; every consumed external has one attribution. Replay nonces are
/// not carried: receivers derive them from the consumed external bytes. An
/// unattributed external is well formed here; whether the policy allows it,
/// or the queue disposes it as expired, needs the block time and is a
/// receiver check.
fn validate_external_ingress_subsection(
    delta: &MessageQueueDelta<'_>,
    external_count: usize,
    mut bm_ids: Option<&mut Vec<[u8; 32]>>,
) -> Result<(), AvmBlockError> {
    let error = AvmBlockError::InvalidMessageQueueDelta;
    let subsection: &ExternalIngressSubsection = &delta.external_ingress;
    if external_count == 0 {
        return if subsection.is_empty() { Ok(()) } else { Err(error) };
    }
    if subsection.attributions.len() != external_count
        || subsection.bm_tokens.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(error);
    }
    if let Some(ids) = bm_ids.as_mut() {
        ids.reserve_exact(subsection.bm_tokens.len());
    }
    for token in &subsection.bm_tokens {
        #[cfg(test)]
        crate::tests::record_queue_validation_work(0, 1, 0);
        let token = parse_bm_auth_token(token).map_err(|_| error)?;
        if let Some(ids) = bm_ids.as_mut() {
            ids.push(token.bm_id);
        }
    }
    let mut referenced = vec![false; subsection.bm_tokens.len()];
    for attribution in &subsection.attributions {
        if *attribution == UNATTRIBUTED_EXTERNAL {
            continue;
        }
        let index = usize::try_from(*attribution).map_err(|_| error)?;
        *referenced.get_mut(index).ok_or(error)? = true;
    }
    if referenced.contains(&false) {
        return Err(error);
    }
    Ok(())
}

/// Returns the number of consumed externals.
fn validate_consumed_payload(
    payload: &ConsumedIncomingMessageRangePayload<'_>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
) -> Result<usize, AvmBlockError> {
    let mut external_count = 0usize;
    let mut expected_offset = 0usize;
    for record in &payload.records {
        #[cfg(test)]
        crate::tests::record_queue_validation_work(1, 0, 0);
        let offset = usize::try_from(record.byte_offset)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let len = usize::try_from(record.byte_len)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let end = offset.checked_add(len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        if record.flags != 0
            || !matches!(record.message_kind, 0 | 1)
            || len == 0
            || offset != expected_offset
            || end > payload.message_bytes_blob.len()
        {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        external_count += usize::from(record.message_kind == 0);
        if validate_message_bodies {
            let message = payload
                .message_bytes_blob
                .get(offset..end)
                .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let view = parse_message_view(message, config)
                .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            if !matches!(
                (record.message_kind, view),
                (0, MessageView::External(_)) | (1, MessageView::Internal(_))
            ) {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            }
        }
        expected_offset = end;
    }
    if expected_offset != payload.message_bytes_blob.len() {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(external_count)
}

fn validate_same_block_payload(
    payload: &SameBlockLocalMessagePayload<'_>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
) -> Result<BTreeSet<[u8; 32]>, AvmBlockError> {
    validate_same_block_payload_inner(payload, config, validate_message_bodies, true, None)
}

/// Authorizes every local deploy that is the first input the block consumes
/// for its address. `deploys_end` is the end of the last local deploy in the
/// checked payload: no later input decides about a deploy, so a block without
/// local deploys does not collect its destinations.
fn authorize_local_deploys(
    delta: &MessageQueueDelta<'_>,
    deploys_end: usize,
    evidence: &mut ReceivedQueueEvidence,
) {
    // The local pump starts after durable execution, so all durable
    // destinations have already consumed their first input when it starts.
    let mut destinations = delta
        .consumed_ranges
        .iter()
        .map(|range| address_bytes(range.account_address))
        .collect::<HashSet<_>>();
    let payload = &delta.same_block_local_messages;
    // Consumer ordinals put local inputs in consumption order. Read the
    // destination from the message itself even when the input is ordinary.
    for record in &payload.records[..deploys_end] {
        #[cfg(test)]
        crate::test_decode_counts::LOCAL_DESTINATIONS
            .set(crate::test_decode_counts::LOCAL_DESTINATIONS.get() + 1);
        let start = record.byte_offset as usize;
        let bytes = &payload.message_bytes_blob[start..start + record.byte_len as usize];
        if let Some((destination, deploy)) = internal_message_destination_and_deploy(bytes) {
            let address = address_bytes(destination);
            if destinations.insert(address) && deploy && destination == record.dst_account_address {
                evidence
                    .creation_authorizations
                    .insert(address, AccountCreationAuthorization::LocalDeploy);
            }
        }
    }
}

/// Validates the local messages. `deploys_end` receives the end of the last
/// deploy that names the destination of its record.
fn validate_same_block_payload_inner(
    payload: &SameBlockLocalMessagePayload<'_>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
    validate_hashes: bool,
    mut deploys_end: Option<&mut usize>,
) -> Result<BTreeSet<[u8; 32]>, AvmBlockError> {
    if usize::try_from(payload.record_count).ok() != Some(payload.records.len()) {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let mut hashes = BTreeSet::new();
    let mut previous_key = None;
    let mut expected_offset = 0usize;
    for (index, record) in payload.records.iter().enumerate() {
        let key = (
            record.consumer_execution_ordinal,
            record.producer_execution_ordinal,
            record.producer_output_ordinal,
            record.message_hash,
        );
        let offset = usize::try_from(record.byte_offset)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let len = usize::try_from(record.byte_len)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let end = offset.checked_add(len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let bytes = payload
            .message_bytes_blob
            .get(offset..end)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        if record.flags != 0
            || record.reserved != [0; 3]
            || record.producer_execution_ordinal >= record.consumer_execution_ordinal
            || previous_key.is_some_and(|previous| previous >= key)
            || len == 0
            || offset != expected_offset
            || (validate_hashes && {
                #[cfg(test)]
                crate::tests::record_queue_validation_work(0, 0, 1);
                blake3::hash(bytes).as_bytes() != &record.message_hash
                    || !hashes.insert(record.message_hash)
            })
        {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        if validate_message_bodies {
            let view = parse_message_view(bytes, config)
                .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let MessageView::Internal(internal) = view else {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            };
            if internal.dst_account_address() != record.dst_account_address
                || message_hash(&MessageView::Internal(internal)) != record.message_hash
            {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            }
        }
        if let Some(end) = &mut deploys_end {
            if deploy_message_targets(bytes, false, record.dst_account_address) {
                **end = index + 1;
            }
        }
        previous_key = Some(key);
        expected_offset = end;
    }
    if expected_offset != payload.message_bytes_blob.len() {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(hashes)
}

fn validate_produced_bundles_for_queue_delta(
    bundles: &[ProducedInternalMessageBundle],
    local_hashes: &BTreeSet<[u8; 32]>,
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
) -> Result<Option<usize>, AvmBlockError> {
    let (produced_hashes, total_payload_len) =
        validate_produced_bundle_shapes_owned(bundles, config, validate_message_bodies)?;
    if !local_hashes.is_disjoint(&produced_hashes) {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(total_payload_len)
}

fn validate_produced_bundle_shapes_owned(
    bundles: &[ProducedInternalMessageBundle],
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
) -> Result<(BTreeSet<[u8; 32]>, Option<usize>), AvmBlockError> {
    validate_produced_bundle_shapes_owned_inner(bundles, config, validate_message_bodies, true)
}

fn validate_produced_bundle_shapes_owned_inner(
    bundles: &[ProducedInternalMessageBundle],
    config: &AvmExecutionConfig,
    validate_message_bodies: bool,
    validate_hashes: bool,
) -> Result<(BTreeSet<[u8; 32]>, Option<usize>), AvmBlockError> {
    #[cfg(test)]
    crate::tests::record_produced_shape_work(1, 0);
    let mut previous_slot = None;
    let mut produced_hashes = BTreeSet::new();
    let mut total_wire_len = Some(0usize);
    let limits = MessageQueueShapeLimits::from(config);
    for bundle in bundles {
        let message_count = usize::try_from(bundle.message_count)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let offset_count =
            message_count.checked_add(1).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let wire_len = PRODUCED_BUNDLE_HEADER_LEN
            .checked_add(
                offset_count.checked_mul(4).ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
            )
            .and_then(|length| length.checked_add(bundle.message_bytes_blob.len()))
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        if message_count == 0
            || bundle.dst_thread_slot >= limits.produced_thread_slots
            || previous_slot.is_some_and(|previous| previous >= bundle.dst_thread_slot)
            || bundle.message_offsets.len() != offset_count
            || bundle.message_offsets.first() != Some(&0)
            || bundle.message_offsets.last().copied()
                != u32::try_from(bundle.message_bytes_blob.len()).ok()
            || bundle.message_offsets.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        total_wire_len = total_wire_len.and_then(|total| total.checked_add(wire_len));
        if !validate_hashes {
            previous_slot = Some(bundle.dst_thread_slot);
            continue;
        }
        for offsets in bundle.message_offsets.windows(2) {
            let start =
                usize::try_from(offsets[0]).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let end =
                usize::try_from(offsets[1]).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let bytes = bundle
                .message_bytes_blob
                .get(start..end)
                .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            #[cfg(test)]
            crate::tests::record_produced_shape_work(0, 1);
            let hash = *blake3::hash(bytes).as_bytes();
            if !produced_hashes.insert(hash) {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            }
            if validate_message_bodies {
                let view = parse_message_view(bytes, config)
                    .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
                let MessageView::Internal(internal) = view else {
                    return Err(AvmBlockError::InvalidMessageQueueDelta);
                };
                if message_hash(&MessageView::Internal(internal)) != hash {
                    return Err(AvmBlockError::InvalidMessageQueueDelta);
                }
            }
        }
        previous_slot = Some(bundle.dst_thread_slot);
    }
    Ok((produced_hashes, total_wire_len))
}

pub(super) fn encode_produced_bundle_section(
    bundles: &[ProducedInternalMessageBundle],
    routing_view_id: [u8; 32],
    thread_slot_count: u16,
    section_offset: u64,
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, AvmBlockError> {
    // This section-only serializer is not the cross-placement validation
    // boundary. The enclosing queue-delta encoder must first call the owned
    // validator, which supplies the actual same-block hash set.
    let (_, total_payload_len) = validate_produced_bundle_shapes_owned(bundles, config, false)?;
    encode_produced_bundle_section_with_proof(
        &ProducedBundleShapeProof {
            bundles,
            max_thread_slots: config.limits.max_produced_message_thread_slots,
            total_payload_len,
        },
        routing_view_id,
        thread_slot_count,
        section_offset,
        config,
    )
}

#[derive(Clone, Debug)]
pub(super) struct ProducedBundleSectionPlan<'a> {
    bundles: &'a [ProducedInternalMessageBundle],
    routing_view_id: [u8; 32],
    thread_slot_count: u16,
    bitmap_len: usize,
    directory_len: usize,
    entries: Vec<(u64, u64)>,
    encoded_len: usize,
}

pub(super) fn prepare_produced_bundle_section<'a>(
    proof: &ProducedBundleShapeProof<'a>,
    routing_view_id: [u8; 32],
    thread_slot_count: u16,
    section_offset: u64,
    config: &AvmExecutionConfig,
) -> Result<ProducedBundleSectionPlan<'a>, AvmBlockError> {
    let bundles = proof.bundles;
    let total_payload_len =
        if proof.max_thread_slots == config.limits.max_produced_message_thread_slots {
            proof.total_payload_len
        } else {
            validate_produced_bundle_shapes_owned(bundles, config, false)?.1
        };
    if bundles.is_empty()
        || thread_slot_count == 0
        || thread_slot_count > config.limits.max_produced_message_thread_slots
        || bundles.iter().any(|bundle| bundle.dst_thread_slot >= thread_slot_count)
    {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let bitmap_len = usize::from(thread_slot_count).div_ceil(8);
    let directory_len = PRODUCED_BUNDLE_DIRECTORY_PREFIX_LEN
        .checked_add(bitmap_len)
        .and_then(|length| length.checked_add(4))
        .and_then(|length| {
            bundles
                .len()
                .checked_mul(PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
                .and_then(|entries| length.checked_add(entries))
        })
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let payload_start = section_offset
        .checked_add(
            u64::try_from(directory_len).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
        )
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let total_payload_len = total_payload_len.ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let section_len = directory_len
        .checked_add(total_payload_len)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let mut entries = Vec::with_capacity(bundles.len());
    let mut payload_offset = payload_start;
    let mut observed_len = directory_len;
    for bundle in bundles {
        let payload_len = PRODUCED_BUNDLE_HEADER_LEN
            .checked_add(
                bundle
                    .message_offsets
                    .len()
                    .checked_mul(4)
                    .ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
            )
            .and_then(|length| length.checked_add(bundle.message_bytes_blob.len()))
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let wire_len =
            u64::try_from(payload_len).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        entries.push((payload_offset, wire_len));
        payload_offset =
            payload_offset.checked_add(wire_len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        observed_len =
            observed_len.checked_add(payload_len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    }
    if observed_len != section_len {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(ProducedBundleSectionPlan {
        bundles,
        routing_view_id,
        thread_slot_count,
        bitmap_len,
        directory_len,
        entries,
        encoded_len: section_len,
    })
}

fn append_produced_bundle_section(
    plan: &ProducedBundleSectionPlan<'_>,
    bytes: &mut Vec<u8>,
) -> Result<(), AvmBlockError> {
    let start = bytes.len();
    bytes.extend_from_slice(&plan.routing_view_id);
    bytes.extend_from_slice(&plan.thread_slot_count.to_le_bytes());
    bytes.extend_from_slice(
        &u16::try_from(plan.bitmap_len)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?
            .to_le_bytes(),
    );
    let bitmap_start = bytes.len();
    bytes.resize(
        bitmap_start.checked_add(plan.bitmap_len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
        0,
    );
    bytes.extend_from_slice(
        &u32::try_from(plan.bundles.len())
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?
            .to_le_bytes(),
    );
    let entries_start = bytes.len();
    bytes.resize(
        start.checked_add(plan.directory_len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
        0,
    );
    for (index, (bundle, &(payload_offset, payload_len))) in
        plan.bundles.iter().zip(&plan.entries).enumerate()
    {
        let bitmap_index = bitmap_start
            .checked_add(usize::from(bundle.dst_thread_slot) / 8)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        *bytes.get_mut(bitmap_index).ok_or(AvmBlockError::InvalidMessageQueueDelta)? |=
            1 << (usize::from(bundle.dst_thread_slot) % 8);
        let payload_start_in_buffer = bytes.len();
        bytes.extend_from_slice(&bundle.dst_thread_slot.to_le_bytes());
        bytes.extend_from_slice(&bundle.source_thread_id);
        bytes.extend_from_slice(&bundle.source_block_id);
        bytes.extend_from_slice(&bundle.message_count.to_le_bytes());
        for offset in &bundle.message_offsets {
            bytes.extend_from_slice(&offset.to_le_bytes());
        }
        bytes.extend_from_slice(&bundle.message_bytes_blob);
        let bundle_hash = hash_domain(
            HashDomain::ProducedInternalMessageBundle,
            bytes.get(payload_start_in_buffer..).ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
        );
        let entry_start = entries_start
            .checked_add(
                index
                    .checked_mul(PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
                    .ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
            )
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let entry_end = entry_start
            .checked_add(PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let entry =
            bytes.get_mut(entry_start..entry_end).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        entry[0..2].copy_from_slice(&bundle.dst_thread_slot.to_le_bytes());
        entry[2..6].copy_from_slice(&bundle.message_count.to_le_bytes());
        entry[6..14].copy_from_slice(&payload_offset.to_le_bytes());
        entry[14..22].copy_from_slice(&payload_len.to_le_bytes());
        entry[22..54].copy_from_slice(&bundle_hash);
    }
    if bytes.len().checked_sub(start) != Some(plan.encoded_len) {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(())
}

pub(super) fn encode_produced_bundle_section_with_proof(
    proof: &ProducedBundleShapeProof<'_>,
    routing_view_id: [u8; 32],
    thread_slot_count: u16,
    section_offset: u64,
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, AvmBlockError> {
    let plan = prepare_produced_bundle_section(
        proof,
        routing_view_id,
        thread_slot_count,
        section_offset,
        config,
    )?;
    let mut bytes = Vec::with_capacity(plan.encoded_len);
    append_produced_bundle_section(&plan, &mut bytes)?;
    Ok(bytes)
}

#[derive(Clone)]
pub(super) struct ProducedBundleDirectoryView<'a> {
    block_bytes: &'a [u8],
    thread_slot_count: u16,
    bitmap: &'a [u8],
    entries: &'a [u8],
    payload_range: Range<usize>,
    payload_validation: std::sync::OnceLock<Result<(), AvmBlockError>>,
}

pub(super) fn parse_produced_bundle_directory<'a>(
    block_bytes: &'a [u8],
    section: SectionDirectoryEntry,
    routing_view_id: [u8; 32],
    config: &AvmExecutionConfig,
) -> Result<ProducedBundleDirectoryView<'a>, AvmBlockError> {
    if section.section_kind != SectionKind::ProducedInternalMessageBundles {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let section_start =
        usize::try_from(section.offset).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    let section_len =
        usize::try_from(section.byte_len).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    let section_end =
        section_start.checked_add(section_len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let section_bytes = block_bytes
        .get(section_start..section_end)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    if section_bytes.len() < PRODUCED_BUNDLE_DIRECTORY_PREFIX_LEN + 4
        || read_array::<32>(section_bytes, 0, AvmBlockError::InvalidMessageQueueDelta)?
            != routing_view_id
    {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let thread_slot_count = read_u16(section_bytes, 32, AvmBlockError::InvalidMessageQueueDelta)?;
    let bitmap_len =
        usize::from(read_u16(section_bytes, 34, AvmBlockError::InvalidMessageQueueDelta)?);
    if thread_slot_count == 0
        || thread_slot_count > config.limits.max_produced_message_thread_slots
        || bitmap_len != usize::from(thread_slot_count).div_ceil(8)
    {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let bitmap_start = PRODUCED_BUNDLE_DIRECTORY_PREFIX_LEN;
    let bitmap_end =
        bitmap_start.checked_add(bitmap_len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let bitmap = section_bytes
        .get(bitmap_start..bitmap_end)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    if let Some(last) = bitmap.last() {
        let used_bits = usize::from(thread_slot_count) % 8;
        if used_bits != 0 && last & !((1u8 << used_bits) - 1) != 0 {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
    }
    let present_count = usize::try_from(read_u32(
        section_bytes,
        bitmap_end,
        AvmBlockError::InvalidMessageQueueDelta,
    )?)
    .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    if u32::try_from(present_count).ok() != Some(section.item_count)
        || bitmap.iter().map(|byte| byte.count_ones()).sum::<u32>()
            != u32::try_from(present_count).unwrap_or(u32::MAX)
    {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let entries_start = bitmap_end.checked_add(4).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let entries_end = entries_start
        .checked_add(
            present_count
                .checked_mul(PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
                .ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
        )
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let entries = section_bytes
        .get(entries_start..entries_end)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let payload_start =
        section_start.checked_add(entries_end).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let mut expected_payload_offset = payload_start;
    let mut previous_slot = None;
    for entry in entries.as_chunks::<PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN>().0.iter() {
        let slot = read_u16(entry, 0, AvmBlockError::InvalidMessageQueueDelta)?;
        let message_count = read_u32(entry, 2, AvmBlockError::InvalidMessageQueueDelta)?;
        let offset = usize::try_from(read_u64(entry, 6, AvmBlockError::InvalidMessageQueueDelta)?)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let len = usize::try_from(read_u64(entry, 14, AvmBlockError::InvalidMessageQueueDelta)?)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        let end = offset.checked_add(len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        if slot >= thread_slot_count
            || previous_slot.is_some_and(|previous| previous >= slot)
            || bitmap
                .get(usize::from(slot) / 8)
                .is_none_or(|byte| byte & (1 << (usize::from(slot) % 8)) == 0)
            || message_count == 0
            || offset != expected_payload_offset
            || len == 0
            || end > section_end
        {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        previous_slot = Some(slot);
        expected_payload_offset = end;
    }
    if expected_payload_offset != section_end {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    Ok(ProducedBundleDirectoryView {
        block_bytes,
        thread_slot_count,
        bitmap,
        entries,
        payload_range: payload_start..section_end,
        payload_validation: std::sync::OnceLock::new(),
    })
}

pub(super) fn validate_produced_bundle_hashes(
    directory: &ProducedBundleDirectoryView<'_>,
) -> Result<(), AvmBlockError> {
    // All inputs are private immutable slices, and payload validation has no
    // configuration-dependent inputs. Retain its result with those exact bytes.
    *directory.payload_validation.get_or_init(|| {
        for entry in directory.entries.as_chunks::<PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN>().0.iter() {
            parse_produced_bundle_entry(directory, entry)?;
        }
        Ok(())
    })
}

pub(super) fn lookup_produced_bundle_by_slot<'a>(
    directory: &ProducedBundleDirectoryView<'a>,
    slot: u16,
) -> Result<Option<ProducedInternalMessageBundleView<'a>>, AvmBlockError> {
    if slot >= directory.thread_slot_count {
        return Ok(None);
    }
    if directory
        .bitmap
        .get(usize::from(slot) / 8)
        .is_none_or(|byte| byte & (1 << (usize::from(slot) % 8)) == 0)
    {
        return Ok(None);
    }
    let entry_count = directory.entries.len() / PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN;
    let mut left = 0usize;
    let mut right = entry_count;
    while left < right {
        let middle = left + (right - left) / 2;
        let start = middle
            .checked_mul(PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let entry = directory
            .entries
            .get(start..start + PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
            .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        let candidate = read_u16(entry, 0, AvmBlockError::InvalidMessageQueueDelta)?;
        if candidate < slot {
            left = middle + 1;
        } else {
            right = middle;
        }
    }
    let start = left
        .checked_mul(PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let Some(entry) = directory.entries.get(start..start + PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN)
    else {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    };
    if read_u16(entry, 0, AvmBlockError::InvalidMessageQueueDelta)? != slot {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    parse_produced_bundle_entry(directory, entry).map(Some)
}

pub(super) fn validate_produced_bundle_messages(
    directory: &ProducedBundleDirectoryView<'_>,
    same_block_message_hashes: &BTreeSet<[u8; 32]>,
    config: &AvmExecutionConfig,
) -> Result<(), AvmBlockError> {
    let mut produced_hashes = BTreeSet::new();
    for entry in directory.entries.as_chunks::<PRODUCED_BUNDLE_DIRECTORY_ENTRY_LEN>().0.iter() {
        let bundle = parse_produced_bundle_entry(directory, entry)?;
        let message_count = usize::try_from(bundle.message_count)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        for index in 0..message_count {
            let offset_index =
                index.checked_mul(4).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let next_offset_index =
                offset_index.checked_add(4).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let start = usize::try_from(read_u32(
                bundle.message_offsets_bytes,
                offset_index,
                AvmBlockError::InvalidMessageQueueDelta,
            )?)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let end = usize::try_from(read_u32(
                bundle.message_offsets_bytes,
                next_offset_index,
                AvmBlockError::InvalidMessageQueueDelta,
            )?)
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let bytes = bundle
                .message_bytes_blob
                .get(start..end)
                .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
            let view = parse_message_view(bytes, config)
                .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
            let MessageView::Internal(internal) = view else {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            };
            let hash = message_hash(&MessageView::Internal(internal));
            if same_block_message_hashes.contains(&hash) || !produced_hashes.insert(hash) {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            }
        }
    }
    Ok(())
}

fn parse_produced_bundle_entry<'a>(
    directory: &ProducedBundleDirectoryView<'a>,
    entry: &[u8],
) -> Result<ProducedInternalMessageBundleView<'a>, AvmBlockError> {
    let slot = read_u16(entry, 0, AvmBlockError::InvalidMessageQueueDelta)?;
    let message_count = read_u32(entry, 2, AvmBlockError::InvalidMessageQueueDelta)?;
    let bundle_hash = read_array(entry, 22, AvmBlockError::InvalidMessageQueueDelta)?;
    let payload = produced_bundle_payload(directory, entry)?;
    if payload.len() < PRODUCED_BUNDLE_HEADER_LEN
        || read_u16(payload, 0, AvmBlockError::InvalidMessageQueueDelta)? != slot
        || read_u32(
            payload,
            PRODUCED_BUNDLE_MESSAGE_COUNT_OFFSET,
            AvmBlockError::InvalidMessageQueueDelta,
        )? != message_count
    {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    let offset_count = usize::try_from(message_count)
        .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?
        .checked_add(1)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let offsets_end = PRODUCED_BUNDLE_HEADER_LEN
        .checked_add(offset_count.checked_mul(4).ok_or(AvmBlockError::InvalidMessageQueueDelta)?)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let offsets = payload
        .get(PRODUCED_BUNDLE_HEADER_LEN..offsets_end)
        .ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    let message_bytes =
        payload.get(offsets_end..).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    // `get` does not wait on the directory initializer. A standalone lookup or
    // an unsuccessful directory validation still checks the selected payload.
    if !matches!(directory.payload_validation.get(), Some(Ok(()))) {
        #[cfg(test)]
        crate::tests::record_bundle_payload_pass();
        let mut previous = None;
        for encoded in offsets.as_chunks::<4>().0.iter() {
            let offset = u32::from_le_bytes(*encoded);
            if previous.is_some_and(|previous| previous >= offset) {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            }
            previous = Some(offset);
        }
        if offsets.get(..4) != Some(&0u32.to_le_bytes())
            || previous.and_then(|offset| usize::try_from(offset).ok()) != Some(message_bytes.len())
        {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        if hash_domain(HashDomain::ProducedInternalMessageBundle, payload) != bundle_hash {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
    }
    let source_thread_id: ThreadId = read_array(
        payload,
        PRODUCED_BUNDLE_SOURCE_THREAD_OFFSET,
        AvmBlockError::InvalidMessageQueueDelta,
    )?;
    Ok(ProducedInternalMessageBundleView {
        dst_thread_slot: slot,
        source_thread_id,
        source_block_id: read_array(
            payload,
            PRODUCED_BUNDLE_SOURCE_BLOCK_OFFSET,
            AvmBlockError::InvalidMessageQueueDelta,
        )?,
        message_count,
        bundle_hash,
        message_offsets_bytes: offsets,
        message_bytes_blob: message_bytes,
    })
}

fn produced_bundle_payload<'a>(
    directory: &ProducedBundleDirectoryView<'a>,
    entry: &[u8],
) -> Result<&'a [u8], AvmBlockError> {
    let offset = usize::try_from(read_u64(entry, 6, AvmBlockError::InvalidMessageQueueDelta)?)
        .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    let len = usize::try_from(read_u64(entry, 14, AvmBlockError::InvalidMessageQueueDelta)?)
        .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
    let end = offset.checked_add(len).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
    if offset < directory.payload_range.start || end > directory.payload_range.end {
        return Err(AvmBlockError::InvalidMessageQueueDelta);
    }
    directory.block_bytes.get(offset..end).ok_or(AvmBlockError::InvalidMessageQueueDelta)
}

fn parse_state_commitment(
    bytes: &[u8],
    offset: usize,
) -> Result<AvmStateCommitment, AvmBlockError> {
    Ok(AvmStateCommitment {
        account_state_root: read_array(bytes, offset, AvmBlockError::InvalidHeader)?,
        code_registry_root: read_array(bytes, offset + 32, AvmBlockError::InvalidHeader)?,
        internal_event_ring_root: read_array(bytes, offset + 64, AvmBlockError::InvalidHeader)?,
    })
}

fn address_bytes(address: AccountAddress) -> [u8; 64] {
    let mut bytes = [0; 64];
    bytes[..32].copy_from_slice(&address.dapp_id);
    bytes[32..].copy_from_slice(&address.account_id);
    bytes
}

fn parse_section_kind(value: u16) -> Result<SectionKind, AvmBlockError> {
    match value {
        0x0001 => Ok(SectionKind::AccountDappGroups),
        0x0002 => Ok(SectionKind::AccountUpdates),
        0x0003 => Ok(SectionKind::AccountBodyDeltas),
        0x0004 => Ok(SectionKind::MessageQueueDelta),
        0x0005 => Ok(SectionKind::ProducedInternalMessageBundles),
        0x0006 => Ok(SectionKind::EventLog),
        0x0007 => Ok(SectionKind::InternalEventRingDelta),
        0x0008 => Ok(SectionKind::CodeRegistryDelta),
        0x0009 => Ok(SectionKind::EconomicsDelta),
        0x000A => Ok(SectionKind::BmPaidIngressDelta),
        0x000B => Ok(SectionKind::StateCheckpointRecords),
        0x000C => Ok(SectionKind::CodeDeployRecords),
        _ => Err(AvmBlockError::InvalidSectionDirectory),
    }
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

fn read_u16(bytes: &[u8], offset: usize, error: AvmBlockError) -> Result<u16, AvmBlockError> {
    Ok(u16::from_le_bytes(read_array(bytes, offset, error)?))
}

fn read_u32(bytes: &[u8], offset: usize, error: AvmBlockError) -> Result<u32, AvmBlockError> {
    Ok(u32::from_le_bytes(read_array(bytes, offset, error)?))
}

fn read_u64(bytes: &[u8], offset: usize, error: AvmBlockError) -> Result<u64, AvmBlockError> {
    Ok(u64::from_le_bytes(read_array(bytes, offset, error)?))
}

fn read_u128(bytes: &[u8], offset: usize, error: AvmBlockError) -> Result<u128, AvmBlockError> {
    Ok(u128::from_le_bytes(read_array(bytes, offset, error)?))
}
