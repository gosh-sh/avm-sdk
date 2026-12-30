#![forbid(unsafe_code)]

//! Minimal deterministic in-memory state for canonical AVM internal-event rings.

use core::cmp::Ordering;
use core::fmt;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;

use avm_canonical::compact_multi_map_apply;
use avm_canonical::hash_domain;
use avm_canonical::HashDomain;
use avm_canonical::MultiMapNodeSource;
use avm_canonical::MultiMapNodeView;
use avm_canonical::MultiMapUpdate;
use avm_config::AvmExecutionConfig;
use avm_config::EventSchemaProfile;
use avm_event_binary_codec::build_internal_event_results;
use avm_event_binary_codec::DecodedReadableEvent;
use avm_event_binary_codec::EventBinaryError;
use avm_event_binary_codec::EventFieldView;
use avm_event_binary_codec::EventIntentView;
use avm_event_binary_codec::EventKind;
use avm_event_binary_codec::EventValueView;
use avm_event_binary_codec::InternalEventReadResultView;
use avm_event_binary_codec::OwnedEventField;
use avm_event_binary_codec::OwnedEventValue;
use avm_event_capnp_codec::build_capnp_event;
use avm_event_capnp_codec::decode_capnp_event;
use avm_event_capnp_codec::decode_ring_events;
use avm_event_capnp_codec::encode_ring_record;
use avm_event_capnp_codec::CapnpEventBytes;
use avm_event_capnp_codec::EventEnvelope;
use avm_event_capnp_codec::RingRecordBytes;
use avm_types::AccountAddress;
use avm_types::DiagRecord;

const DIAG_TARGET: &str = "avm.event_ring";
const READ_FUNCTION: &str = "avm-event-ring.read_internal_event_rings";
const READ_BY_HOLDER_FUNCTION: &str = "avm-event-ring.read_internal_event_rings_by_holder";
const APPLY_FUNCTION: &str = "avm-event-ring.apply_internal_event_delta";
const COMMIT_FUNCTION: &str = "avm-event-ring.commit_event_ring";
const RING_MAGIC: &[u8; 4] = b"AIER";
const RING_HEADER_LEN: usize = 8;
const RING_EVENT_LEN_SIZE: usize = 4;
const RING_KEY_LEN: u16 = 32;

mod state;
pub use state::apply_event_ring_record_delta;
pub use state::apply_event_ring_state;
pub use state::commit_event_ring_state;
pub use state::delete_account_event_rings;
pub use state::event_ring_state_root;
pub use state::new_event_ring_state;
pub use state::read_event_ring_state;
pub use state::recover_event_ring_state;
pub use state::write_event_ring;
pub use state::EventRingState;
pub use state::EventRingWritePlan;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalEventRingKey {
    pub src: AccountAddress,
    pub event_class: u64,
}

impl InternalEventRingKey {
    pub fn hash(self) -> [u8; 32] {
        let mut payload = [0_u8; 72];
        payload[..32].copy_from_slice(&self.src.dapp_id);
        payload[32..64].copy_from_slice(&self.src.account_id);
        payload[64..].copy_from_slice(&self.event_class.to_le_bytes());
        hash_domain(HashDomain::InternalEventRingKey, &payload)
    }
}

impl Ord for InternalEventRingKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.src
            .dapp_id
            .cmp(&other.src.dapp_id)
            .then_with(|| self.src.account_id.cmp(&other.src.account_id))
            .then_with(|| self.event_class.cmp(&other.event_class))
    }
}

impl PartialOrd for InternalEventRingKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalEventReadRequest {
    pub key: InternalEventRingKey,
}

pub enum EventRingSnapshot {
    Raw {
        internal_event_ring_root: [u8; 32],
        records: BTreeMap<InternalEventRingKey, RingRecordBytes>,
        ring_node_source: Arc<dyn MultiMapNodeSource + Send + Sync>,
    },
    Retained(EventRingState),
}

impl From<EventRingState> for EventRingSnapshot {
    fn from(state: EventRingState) -> Self {
        Self::Retained(state)
    }
}

impl EventRingSnapshot {
    pub fn internal_event_ring_root(&self) -> [u8; 32] {
        match self {
            Self::Raw { internal_event_ring_root, .. } => *internal_event_ring_root,
            Self::Retained(state) => state::root(state),
        }
    }

    pub fn into_raw_records(
        self,
    ) -> Result<BTreeMap<InternalEventRingKey, RingRecordBytes>, EventRingError> {
        match self {
            Self::Raw { records, .. } => Ok(records),
            Self::Retained(_) => Err(EventRingError::RootUpdateFailed),
        }
    }

    /// Split transfer: the plan from this
    /// retained snapshot to exactly its rings whose source address lies in
    /// `ranges`, with the removed ring keys for the archive.
    pub fn retain_ring_ranges(
        &self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
    ) -> Result<EventRingUpdatePlan, EventRingError> {
        state::retain_ring_ranges(self, ranges)
    }

    /// Collapse transfer: the plan from this
    /// retained snapshot to it plus the rings of the retained `source` whose
    /// source address lies in `ranges`, with the inserted ring keys and
    /// their logical keys for the archive.
    pub fn import_ring_ranges(
        &self,
        source: &Self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
    ) -> Result<EventRingUpdatePlan, EventRingError> {
        state::import_ring_ranges(self, source, ranges)
    }

    fn require_profile(
        &self,
        schema: &EventSchemaProfile,
        config: &AvmExecutionConfig,
    ) -> Result<(), EventRingError> {
        match self {
            Self::Raw { .. } => Ok(()),
            Self::Retained(state) => state.require_profile(schema, config),
        }
    }

    /// The record of `key` for a read.
    fn read_record(
        &self,
        key: InternalEventRingKey,
    ) -> Result<Option<ReadRecord<'_>>, EventRingError> {
        match self {
            Self::Raw { .. } => Ok(verified_snapshot_record(self, key)?.map(ReadRecord::Bytes)),
            Self::Retained(state) => Ok(state.stored(key)?.map(ReadRecord::Stored)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterializedInternalEvent {
    pub key: InternalEventRingKey,
    pub event_bytes: CapnpEventBytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RingReadBatch {
    pub results: Vec<RingReadResult>,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RingReadResult {
    pub request_index: u16,
    pub request: InternalEventReadRequest,
    pub events: Vec<DecodedReadableEvent>,
}

#[derive(Clone)]
pub struct EventRingUpdatePlan {
    pub updates: Vec<RingRecordWrite>,
    pub root_after: [u8; 32],
    previous_root: [u8; 32],
    expected_updates: Vec<Arc<Stored>>,
    new_ring_keys: Arc<[InternalEventRingKey]>,
    /// The ring keys whose paths a removal (`delete_account_event_rings`,
    /// `retain_ring_ranges`) or an import (`import_ring_ranges`) changed
    /// without a record update, for the archive.
    changed_ring_keys: Arc<[[u8; 32]]>,
    ring_node_source: Arc<PlanNodeSource>,
    retained_state: Option<EventRingState>,
}

impl fmt::Debug for EventRingUpdatePlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EventRingUpdatePlan")
            .field("updates", &self.updates)
            .field("root_after", &self.root_after)
            .field("previous_root", &self.previous_root)
            .finish_non_exhaustive()
    }
}

impl PartialEq for EventRingUpdatePlan {
    fn eq(&self, other: &Self) -> bool {
        self.updates == other.updates
            && self.root_after == other.root_after
            && self.previous_root == other.previous_root
            && self.expected_updates == other.expected_updates
    }
}

impl Eq for EventRingUpdatePlan {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RingRecordWrite {
    pub key: InternalEventRingKey,
    pub record: RingRecordBytes,
}

/// A record of a retained ring state and the events that the first read of
/// it validated (`decode_bound_record`: decode, canonical Cap'n Proto
/// verification and rebuild-and-compare) under the configuration of the
/// state, which is that of every state that holds the record. Later reads of
/// the same record take these events instead of validating the same bytes
/// again, and reads that meet the record unvalidated at once wait for the one
/// that validates it. A failed validation is not
/// kept, and the events leave RAM with the record.
#[derive(Debug)]
struct Stored {
    write: RingRecordWrite,
    events: OnceLock<Vec<DecodedReadableEvent>>,
    validating: Mutex<()>,
}

impl Stored {
    fn new(write: RingRecordWrite) -> Self {
        Self { write, events: OnceLock::new(), validating: Mutex::new(()) }
    }

    fn events(
        &self,
        schema: &EventSchemaProfile,
        config: &AvmExecutionConfig,
    ) -> Result<&[DecodedReadableEvent], EventRingError> {
        if let Some(events) = self.events.get() {
            return Ok(events);
        }
        // `OnceLock::get_or_try_init` is not stable: one validation at a time,
        // and a read that waited takes the events that the other one kept.
        let _validating = self.validating.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(events) = self.events.get() {
            return Ok(events);
        }
        let (events, _) = decode_bound_record(self.write.key, &self.write.record, schema, config)?;
        Ok(self.events.get_or_init(|| events))
    }
}

impl PartialEq for Stored {
    fn eq(&self, other: &Self) -> bool {
        self.write == other.write
    }
}

/// The record of a key that a read validates: the bytes of a raw snapshot or
/// of a holder, or a record of a retained state.
enum ReadRecord<'r> {
    Bytes(&'r RingRecordBytes),
    Stored(&'r Stored),
}

#[derive(Clone, Copy, Debug)]
pub struct RingRecordUpdate<'a> {
    pub ring_key: [u8; 32],
    pub record: avm_event_capnp_codec::RingRecordFrame<'a>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RingRecordBatch {
    pub records: Vec<Option<RingRecordBytes>>,
}

pub trait EventRingStoragePort {
    fn read_ring_records(
        &self,
        root: [u8; 32],
        keys: &[InternalEventRingKey],
        config: &AvmExecutionConfig,
    ) -> Result<RingRecordBatch, EventRingError>;

    fn write_event_ring(
        &self,
        plan: &EventRingUpdatePlan,
        config: &avm_config::ConfigSnapshot,
    ) -> Result<EventRingWritePlan, EventRingError> {
        write_event_ring(plan, config)
    }

    fn flush_event_ring(
        &self,
        plan: &EventRingWritePlan,
    ) -> Result<avm_types::FlushResult, EventRingError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventRingError {
    TooManyReads,
    MalformedRingRecord,
    StorageError,
    DuplicateRingKey,
    RootUpdateFailed,
}

pub fn read_internal_event_rings(
    requests: &[InternalEventReadRequest],
    snapshot: &EventRingSnapshot,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<RingReadBatch, EventRingError> {
    record_boundary(READ_FUNCTION);
    let result = snapshot.require_profile(schema, config).and_then(|()| {
        read_internal_event_rings_inner(requests, |key| snapshot.read_record(key), schema, config)
    });
    record_result(READ_FUNCTION, &result);
    result
}

/// What the holder of a read across threads returns for a key (owner
/// decisions 2026-11-26 and 2026-11-27): a committed ring state, or the
/// record of the key that the caller read by the path of the key under the
/// committed root at which the read resolves, none for an absent key.
#[derive(Clone, Copy, Debug)]
pub enum HeldRing<'a> {
    State(&'a EventRingState),
    Record(Option<&'a RingRecordBytes>),
}

/// Reads across threads: as
/// [`read_internal_event_rings`], except that the ring of each requested key
/// comes from what `holder` returns for the key, or from `snapshot` when it
/// returns none; an error of `holder` is the error of the read.
pub fn read_internal_event_rings_by_holder<'a>(
    requests: &[InternalEventReadRequest],
    snapshot: &'a EventRingSnapshot,
    holder: impl Fn(InternalEventRingKey) -> Result<Option<HeldRing<'a>>, EventRingError>,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<RingReadBatch, EventRingError> {
    record_boundary(READ_BY_HOLDER_FUNCTION);
    let record = |key: InternalEventRingKey| match holder(key)? {
        Some(HeldRing::State(state)) => {
            state.require_profile(schema, config)?;
            Ok(state.stored(key)?.map(ReadRecord::Stored))
        }
        Some(HeldRing::Record(record)) => Ok(record.map(ReadRecord::Bytes)),
        None => snapshot.read_record(key),
    };
    let result = snapshot
        .require_profile(schema, config)
        .and_then(|()| read_internal_event_rings_inner(requests, record, schema, config));
    record_result(READ_BY_HOLDER_FUNCTION, &result);
    result
}

fn read_internal_event_rings_inner<'r>(
    requests: &[InternalEventReadRequest],
    record: impl Fn(InternalEventRingKey) -> Result<Option<ReadRecord<'r>>, EventRingError>,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<RingReadBatch, EventRingError> {
    if requests.len() > usize::from(config.limits.max_internal_event_reads)
        || u16::try_from(requests.len()).is_err()
    {
        return Err(EventRingError::TooManyReads);
    }

    let mut decoded_by_key = BTreeMap::new();
    for request in requests {
        if decoded_by_key.contains_key(&request.key) {
            continue;
        }
        let events = match record(request.key)? {
            Some(ReadRecord::Bytes(record)) => {
                Cow::Owned(decode_bound_record(request.key, record, schema, config)?.0)
            }
            Some(ReadRecord::Stored(stored)) => Cow::Borrowed(stored.events(schema, config)?),
            None => Cow::Borrowed(&[][..]),
        };
        decoded_by_key.insert(request.key, events);
    }

    let mut results = Vec::with_capacity(requests.len());
    for (request_index, request) in requests.iter().copied().enumerate() {
        let request_index =
            u16::try_from(request_index).map_err(|_| EventRingError::TooManyReads)?;
        let events = decoded_by_key.get(&request.key).ok_or(EventRingError::StorageError)?.to_vec();
        results.push(RingReadResult { request_index, request, events });
    }

    let views = results
        .iter()
        .map(|result| InternalEventReadResultView {
            request_index: result.request_index,
            events: &result.events,
        })
        .collect::<Vec<_>>();
    let bytes = build_internal_event_results(&views, config).map_err(|error| match error {
        // The records decoded above are within their own caps: only the results
        // of all reads together exceed `max_internal_event_read_result_bytes`.
        EventBinaryError::EventTooLarge => EventRingError::TooManyReads,
        _ => EventRingError::MalformedRingRecord,
    })?;
    Ok(RingReadBatch { results, bytes })
}

pub fn apply_internal_event_delta(
    events: &[MaterializedInternalEvent],
    snapshot: &EventRingSnapshot,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<EventRingUpdatePlan, EventRingError> {
    record_boundary(APPLY_FUNCTION);
    let result = snapshot
        .require_profile(schema, config)
        .and_then(|()| apply_internal_event_delta_inner(events, snapshot, schema, config));
    record_result(APPLY_FUNCTION, &result);
    result
}

fn apply_internal_event_delta_inner(
    events: &[MaterializedInternalEvent],
    snapshot: &impl RingView,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<EventRingUpdatePlan, EventRingError> {
    use rayon::prelude::*;

    let parallel = rayon::current_thread_index().is_some() && rayon::current_num_threads() > 1;
    let validate = |event: &MaterializedInternalEvent| {
        #[cfg(test)]
        tests::observe(0);
        validate_materialized_event(event, schema, config)
    };
    let mut seen_execution_events = BTreeSet::new();
    let unique = |identity: Result<([u8; 32], u32), EventRingError>| {
        if seen_execution_events.insert(identity?) {
            Ok(())
        } else {
            Err(EventRingError::MalformedRingRecord)
        }
    };
    // Report the first invalid or duplicate identity in canonical output order.
    if parallel && events.len() > 1 {
        let checked = events.par_iter().map(validate).collect::<Vec<_>>();
        checked.into_iter().try_for_each(unique)?;
    } else {
        events.iter().map(validate).try_for_each(unique)?;
    }

    let mut grouped: BTreeMap<[u8; 32], (InternalEventRingKey, Vec<&[u8]>)> = BTreeMap::new();
    for event in events {
        let ring_hash = event.key.hash();
        let entry = grouped.entry(ring_hash).or_insert_with(|| (event.key, Vec::new()));
        if entry.0 != event.key {
            return Err(EventRingError::DuplicateRingKey);
        }
        entry.1.push(&event.event_bytes);
    }

    // Each group already holds one ring in FIFO order. Only the canonical
    // merge depends on the order of the ring hashes.
    let encode = |(key, new_events): (InternalEventRingKey, Vec<&[u8]>)| {
        #[cfg(test)]
        tests::observe(1);
        // The old ring is framed, not decoded: its evicted events leave the
        // ring unread, and `encode_ring_record` verifies every retained one,
        // bound to the key through the identity of the new events after it.
        let old_event_slices = match snapshot.record(key)? {
            Some(record) => ring_event_slices(record)?,
            None => Vec::new(),
        };

        let depth = usize::from(config.limits.max_internal_event_ring_depth);
        let total = old_event_slices
            .len()
            .checked_add(new_events.len())
            .ok_or(EventRingError::MalformedRingRecord)?;
        let skip = total.saturating_sub(depth);
        let retained = old_event_slices
            .into_iter()
            .chain(new_events)
            .skip(skip)
            .map(<[u8]>::to_vec)
            .collect::<Vec<CapnpEventBytes>>();
        let record = encode_ring_record(&retained, schema, config)
            .map_err(|_| EventRingError::MalformedRingRecord)?;
        Ok(RingRecordWrite { key, record })
    };
    let updates = if parallel && grouped.len() > 1 {
        grouped
            .into_values()
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(encode)
            .collect::<Vec<_>>()
            .into_iter()
            .collect::<Result<Vec<_>, EventRingError>>()?
    } else {
        grouped.into_values().map(encode).collect::<Result<Vec<_>, EventRingError>>()?
    };
    let root_verified_keys = updates.iter().map(|update| update.key).collect();
    snapshot.prepare(updates, &root_verified_keys, config)
}

trait RingView: Sync {
    fn record(&self, key: InternalEventRingKey)
        -> Result<Option<&RingRecordBytes>, EventRingError>;
    fn prepare(
        &self,
        updates: Vec<RingRecordWrite>,
        verified: &BTreeSet<InternalEventRingKey>,
        config: &AvmExecutionConfig,
    ) -> Result<EventRingUpdatePlan, EventRingError>;
}

impl RingView for EventRingSnapshot {
    fn record(
        &self,
        key: InternalEventRingKey,
    ) -> Result<Option<&RingRecordBytes>, EventRingError> {
        match self {
            Self::Raw { .. } => verified_snapshot_record(self, key),
            Self::Retained(state) => state.record(key),
        }
    }

    fn prepare(
        &self,
        updates: Vec<RingRecordWrite>,
        verified: &BTreeSet<InternalEventRingKey>,
        config: &AvmExecutionConfig,
    ) -> Result<EventRingUpdatePlan, EventRingError> {
        let (previous_root, source) = match self {
            Self::Raw { internal_event_ring_root, ring_node_source, .. } => {
                (*internal_event_ring_root, ring_node_source.as_ref())
            }
            Self::Retained(state) => return state.prepare(updates, verified, config),
        };
        validate_touched_account_caps(self, &updates, verified, config)?;
        let (root_after, ring_node_source) =
            apply_root_updates_recording(previous_root, source, &updates)?;
        let expected_updates =
            updates.iter().cloned().map(|write| Arc::new(Stored::new(write))).collect();
        Ok(EventRingUpdatePlan {
            updates,
            root_after,
            previous_root,
            expected_updates,
            new_ring_keys: Vec::new().into(),
            changed_ring_keys: Vec::new().into(),
            ring_node_source: Arc::new(ring_node_source),
            retained_state: None,
        })
    }
}

pub fn commit_event_ring(plan: EventRingUpdatePlan) -> Result<[u8; 32], EventRingError> {
    record_boundary(COMMIT_FUNCTION);
    let result = commit_event_ring_inner(&plan);
    record_result(COMMIT_FUNCTION, &result);
    result
}

fn commit_event_ring_inner(plan: &EventRingUpdatePlan) -> Result<[u8; 32], EventRingError> {
    if !plan.updates.iter().eq(plan.expected_updates.iter().map(|stored| &stored.write)) {
        return Err(EventRingError::RootUpdateFailed);
    }
    if let Some(state) = &plan.retained_state {
        return if state::root(state) == plan.root_after {
            Ok(plan.root_after)
        } else {
            Err(EventRingError::RootUpdateFailed)
        };
    }
    require_sorted_unique(&plan.updates)?;
    let recomputed =
        apply_root_updates(plan.previous_root, plan.ring_node_source.as_ref(), &plan.updates)?;
    if recomputed != plan.root_after {
        return Err(EventRingError::RootUpdateFailed);
    }
    Ok(plan.root_after)
}

/// Checks one materialized event and returns its execution identity
/// `(tx_hash, seq)`: the bounds of a one-event ring record, one canonical
/// verification of its bytes (`decode_capnp_event`, the same checks that
/// `encode_ring_record` applies to every retained event) and its binding to
/// the ring key: an internal event of `key.src` and `key.event_class`.
fn validate_materialized_event(
    event: &MaterializedInternalEvent,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<([u8; 32], u32), EventRingError> {
    let record_len = RING_HEADER_LEN
        .checked_add(RING_EVENT_LEN_SIZE)
        .and_then(|len| len.checked_add(event.event_bytes.len()))
        .ok_or(EventRingError::MalformedRingRecord)?;
    if u32::try_from(event.event_bytes.len()).is_err()
        || u64::try_from(record_len).map_err(|_| EventRingError::MalformedRingRecord)?
            > config.limits.max_internal_event_ring_bytes_per_account
    {
        return Err(EventRingError::MalformedRingRecord);
    }
    let decoded = decode_capnp_event(&event.event_bytes, schema, config)
        .map_err(|_| EventRingError::MalformedRingRecord)?;
    if decoded.kind != EventKind::InternalEvent
        || decoded.src != event.key.src
        || decoded.event.event_class != event.key.event_class
    {
        return Err(EventRingError::MalformedRingRecord);
    }
    Ok((decoded.event.tx_hash, decoded.event.seq))
}

fn decode_bound_record<'a>(
    key: InternalEventRingKey,
    record: &'a [u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<(Vec<DecodedReadableEvent>, Vec<&'a [u8]>), EventRingError> {
    let event_bytes = ring_event_slices(record)?;
    let decoded = decode_ring_events(record, schema, config)
        .map_err(|_| EventRingError::MalformedRingRecord)?;
    if event_bytes.len() != decoded.len() {
        return Err(EventRingError::MalformedRingRecord);
    }
    for (bytes, event) in event_bytes.iter().copied().zip(&decoded) {
        require_canonical_event_binding(key, bytes, event, schema, config)?;
    }
    Ok((decoded, event_bytes))
}

fn require_canonical_event_binding(
    key: InternalEventRingKey,
    event_bytes: &[u8],
    event: &DecodedReadableEvent,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<(), EventRingError> {
    if event.event_class != key.event_class {
        return Err(EventRingError::MalformedRingRecord);
    }

    let topics = event.topics.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let parsed_fields = event.fields.iter().map(borrowed_field).collect::<Vec<_>>();
    let intent = EventIntentView {
        input_index: 0,
        event_name: &event.event_name,
        event_class: event.event_class,
        kind: EventKind::InternalEvent,
        topics,
        parsed_fields,
    };
    let envelope = EventEnvelope {
        src: key.src,
        tx_hash: event.tx_hash,
        lt: event.lt,
        time: event.time,
        seq: event.seq,
        kind: EventKind::InternalEvent,
    };
    let rebuilt = build_capnp_event(envelope, &intent, schema, config)
        .map_err(|_| EventRingError::MalformedRingRecord)?;
    if rebuilt != event_bytes {
        return Err(EventRingError::MalformedRingRecord);
    }
    Ok(())
}

fn borrowed_field(field: &OwnedEventField) -> EventFieldView<'_> {
    EventFieldView { name: &field.name, value: borrowed_value(&field.value) }
}

fn borrowed_value(value: &OwnedEventValue) -> EventValueView<'_> {
    match value {
        OwnedEventValue::Null => EventValueView::Null,
        OwnedEventValue::Bool(value) => EventValueView::Bool(*value),
        OwnedEventValue::U64(value) => EventValueView::U64(*value),
        OwnedEventValue::I64(value) => EventValueView::I64(*value),
        OwnedEventValue::U128(value) => EventValueView::U128(*value),
        OwnedEventValue::I128(value) => EventValueView::I128(*value),
        OwnedEventValue::Text(value) => EventValueView::Text(value),
        OwnedEventValue::Data(value) => EventValueView::Data(value),
        OwnedEventValue::Address(value) => EventValueView::Address(*value),
    }
}

fn ring_event_slices(record: &[u8]) -> Result<Vec<&[u8]>, EventRingError> {
    if record.len() < RING_HEADER_LEN
        || record.get(..4) != Some(RING_MAGIC.as_slice())
        || record.get(5..RING_HEADER_LEN) != Some(&[0; 3])
    {
        return Err(EventRingError::MalformedRingRecord);
    }
    let count = usize::from(record[4]);
    let minimum_len = count
        .checked_mul(RING_EVENT_LEN_SIZE)
        .and_then(|lengths| RING_HEADER_LEN.checked_add(lengths))
        .ok_or(EventRingError::MalformedRingRecord)?;
    if record.len() < minimum_len {
        return Err(EventRingError::MalformedRingRecord);
    }
    let mut events = Vec::with_capacity(count);
    let mut offset = RING_HEADER_LEN;
    for _ in 0..count {
        let length_end =
            offset.checked_add(RING_EVENT_LEN_SIZE).ok_or(EventRingError::MalformedRingRecord)?;
        let length = record
            .get(offset..length_end)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
            .and_then(|length| usize::try_from(length).ok())
            .ok_or(EventRingError::MalformedRingRecord)?;
        if length == 0 {
            return Err(EventRingError::MalformedRingRecord);
        }
        let event_end =
            length_end.checked_add(length).ok_or(EventRingError::MalformedRingRecord)?;
        events.push(record.get(length_end..event_end).ok_or(EventRingError::MalformedRingRecord)?);
        offset = event_end;
    }
    if offset != record.len() {
        return Err(EventRingError::MalformedRingRecord);
    }
    Ok(events)
}

fn verified_snapshot_record(
    snapshot: &EventRingSnapshot,
    key: InternalEventRingKey,
) -> Result<Option<&RingRecordBytes>, EventRingError> {
    let EventRingSnapshot::Raw { internal_event_ring_root, records, ring_node_source } = snapshot
    else {
        return Err(EventRingError::RootUpdateFailed);
    };
    let record = records.get(&key);
    let ring_hash = key.hash();
    let root_check = [MultiMapUpdate { key: &ring_hash, value: record.map(Vec::as_slice) }];
    let source = BorrowedNodeSource(ring_node_source.as_ref());
    let root =
        compact_multi_map_apply(*internal_event_ring_root, &source, &root_check, RING_KEY_LEN)
            .map_err(|_| EventRingError::RootUpdateFailed)?;
    if root != *internal_event_ring_root {
        return Err(EventRingError::RootUpdateFailed);
    }
    Ok(record)
}

fn require_sorted_unique(records: &[RingRecordWrite]) -> Result<(), EventRingError> {
    for pair in records.windows(2) {
        match pair[0].key.hash().cmp(&pair[1].key.hash()) {
            std::cmp::Ordering::Less => {}
            std::cmp::Ordering::Equal => return Err(EventRingError::DuplicateRingKey),
            std::cmp::Ordering::Greater => return Err(EventRingError::RootUpdateFailed),
        }
    }
    Ok(())
}

fn validate_touched_account_caps(
    snapshot: &EventRingSnapshot,
    updates: &[RingRecordWrite],
    root_verified_keys: &BTreeSet<InternalEventRingKey>,
    config: &AvmExecutionConfig,
) -> Result<(), EventRingError> {
    let EventRingSnapshot::Raw { records, .. } = snapshot else {
        return Err(EventRingError::RootUpdateFailed);
    };
    let mut touched_accounts: BTreeMap<[u8; 64], (AccountAddress, Vec<&RingRecordWrite>)> =
        BTreeMap::new();
    for update in updates {
        let address = account_address_bytes(update.key.src);
        touched_accounts
            .entry(address)
            .or_insert_with(|| (update.key.src, Vec::new()))
            .1
            .push(update);
    }

    for (_, (source, account_updates)) in touched_accounts {
        let start = InternalEventRingKey { src: source, event_class: 0 };
        let end = InternalEventRingKey { src: source, event_class: u64::MAX };
        let mut classes = BTreeMap::new();
        for (key, record) in records.range(start..=end) {
            if !root_verified_keys.contains(key) {
                verified_snapshot_record(snapshot, *key)?
                    .ok_or(EventRingError::RootUpdateFailed)?;
            }
            classes.insert(
                key.event_class,
                u64::try_from(record.len()).map_err(|_| EventRingError::MalformedRingRecord)?,
            );
            require_account_usage(&classes, config)?;
        }
        for update in account_updates {
            classes.insert(
                update.key.event_class,
                u64::try_from(update.record.len())
                    .map_err(|_| EventRingError::MalformedRingRecord)?,
            );
        }
        require_account_usage(&classes, config)?;
    }
    Ok(())
}

fn require_account_usage(
    classes: &BTreeMap<u64, u64>,
    config: &AvmExecutionConfig,
) -> Result<(), EventRingError> {
    let class_count =
        u32::try_from(classes.len()).map_err(|_| EventRingError::MalformedRingRecord)?;
    if class_count > config.limits.max_internal_event_classes_per_account {
        return Err(EventRingError::MalformedRingRecord);
    }
    let mut bytes = 0_u64;
    for record_len in classes.values() {
        bytes = bytes.checked_add(*record_len).ok_or(EventRingError::MalformedRingRecord)?;
        if bytes > config.limits.max_internal_event_ring_bytes_per_account {
            return Err(EventRingError::MalformedRingRecord);
        }
    }
    Ok(())
}

fn apply_root_updates<S: MultiMapNodeSource + ?Sized>(
    previous_root: [u8; 32],
    node_source: &S,
    writes: &[RingRecordWrite],
) -> Result<[u8; 32], EventRingError> {
    require_sorted_unique(writes)?;
    let hashes = writes.iter().map(|write| write.key.hash()).collect::<Vec<_>>();
    let updates = hashes
        .iter()
        .zip(writes)
        .map(|(key, write)| MultiMapUpdate { key, value: Some(write.record.as_slice()) })
        .collect::<Vec<_>>();
    let source = BorrowedNodeSource(node_source);
    compact_multi_map_apply(previous_root, &source, &updates, RING_KEY_LEN)
        .map_err(|_| EventRingError::RootUpdateFailed)
}

fn apply_root_updates_recording(
    previous_root: [u8; 32],
    node_source: &(dyn MultiMapNodeSource + Send + Sync),
    writes: &[RingRecordWrite],
) -> Result<([u8; 32], PlanNodeSource), EventRingError> {
    let recording =
        RecordingNodeSource { inner: node_source, nodes: RefCell::new(BTreeMap::new()) };
    let root = apply_root_updates(previous_root, &recording, writes)?;
    Ok((root, PlanNodeSource { nodes: recording.nodes.into_inner() }))
}

struct BorrowedNodeSource<'a, S: MultiMapNodeSource + ?Sized>(&'a S);

impl<S: MultiMapNodeSource + ?Sized> MultiMapNodeSource for BorrowedNodeSource<'_, S> {
    fn load_node(&self, hash: [u8; 32]) -> Option<MultiMapNodeView<'_>> {
        self.0.load_node(hash)
    }
}

#[derive(Clone)]
enum PlanNode {
    Leaf { key: Vec<u8>, value: Vec<u8> },
    Branch { depth: u16, child_bitmap: u16, child_hashes: Vec<[u8; 32]> },
    Path { start_depth: u16, end_depth: u16, packed_path: Vec<u8>, child_hash: [u8; 32] },
}

impl PlanNode {
    fn from_view(view: MultiMapNodeView<'_>) -> Option<Self> {
        match view {
            MultiMapNodeView::Leaf { key, value } => {
                Some(Self::Leaf { key: key.to_vec(), value: value.to_vec() })
            }
            MultiMapNodeView::Branch { depth, child_bitmap, child_hashes } => {
                Some(Self::Branch { depth, child_bitmap, child_hashes: child_hashes.to_vec() })
            }
            MultiMapNodeView::Path { start_depth, end_depth, packed_path, child_hash } => {
                if start_depth >= end_depth
                    || end_depth > RING_KEY_LEN * 2
                    || packed_path.len() != usize::from((end_depth - start_depth).div_ceil(2))
                {
                    return None;
                }
                Some(Self::Path {
                    start_depth,
                    end_depth,
                    packed_path: packed_path.to_vec(),
                    child_hash,
                })
            }
        }
    }

    fn view(&self) -> MultiMapNodeView<'_> {
        match self {
            Self::Path { start_depth, end_depth, packed_path, child_hash } => {
                MultiMapNodeView::Path {
                    start_depth: *start_depth,
                    end_depth: *end_depth,
                    packed_path,
                    child_hash: *child_hash,
                }
            }
            Self::Leaf { key, value } => MultiMapNodeView::Leaf { key, value },
            Self::Branch { depth, child_bitmap, child_hashes } => MultiMapNodeView::Branch {
                depth: *depth,
                child_bitmap: *child_bitmap,
                child_hashes,
            },
        }
    }
}

struct PlanNodeSource {
    nodes: BTreeMap<[u8; 32], PlanNode>,
}

impl MultiMapNodeSource for PlanNodeSource {
    fn load_node(&self, hash: [u8; 32]) -> Option<MultiMapNodeView<'_>> {
        self.nodes.get(&hash).map(PlanNode::view)
    }
}

struct RecordingNodeSource<'a> {
    inner: &'a (dyn MultiMapNodeSource + Send + Sync),
    nodes: RefCell<BTreeMap<[u8; 32], PlanNode>>,
}

impl MultiMapNodeSource for RecordingNodeSource<'_> {
    fn load_node(&self, hash: [u8; 32]) -> Option<MultiMapNodeView<'_>> {
        let view = self.inner.load_node(hash)?;
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.nodes.borrow_mut().entry(hash)
        {
            if let Some(node) = PlanNode::from_view(view) {
                entry.insert(node);
            }
        }
        Some(view)
    }
}

fn account_address_bytes(address: AccountAddress) -> [u8; 64] {
    let mut bytes = [0; 64];
    bytes[..32].copy_from_slice(&address.dapp_id);
    bytes[32..].copy_from_slice(&address.account_id);
    bytes
}

fn record_boundary(function_id: &'static str) {
    emit_ring_diagnostic(function_id, None);
}

fn record_result<T>(function_id: &'static str, result: &Result<T, EventRingError>) {
    if let Err(error) = result {
        emit_ring_diagnostic(function_id, Some(error_code(*error)));
    }
}

fn emit_ring_diagnostic(function_id: &'static str, error_code: Option<&'static str>) {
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

const fn error_code(error: EventRingError) -> &'static str {
    match error {
        EventRingError::TooManyReads => "TooManyReads",
        EventRingError::MalformedRingRecord => "MalformedRingRecord",
        EventRingError::StorageError => "StorageError",
        EventRingError::DuplicateRingKey => "DuplicateRingKey",
        EventRingError::RootUpdateFailed => "RootUpdateFailed",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering as AtomicOrder;
    use std::time::Duration;
    use std::time::Instant;

    use avm_canonical::compact_multi_map_root;
    use avm_canonical::MultiMapEntry;
    use avm_config::ConfigSnapshot;

    use super::*;

    thread_local! {
        static PROBE: RefCell<Option<Arc<Probe>>> = const { RefCell::new(None) };
    }

    #[derive(Default)]
    struct Probe {
        seen: [AtomicUsize; 2],
        arrived: [AtomicUsize; 2],
    }

    pub(super) fn observe(stage: usize) {
        PROBE.with_borrow(|slot| {
            let Some(probe) = slot else { return };
            let worker = rayon::current_thread_index().unwrap();
            let mask = 1 << worker;
            if probe.seen[stage].fetch_or(mask, AtomicOrder::SeqCst) & mask != 0 {
                return;
            }
            probe.arrived[stage].fetch_add(1, AtomicOrder::SeqCst);
            let stop = Instant::now() + Duration::from_secs(2);
            while probe.arrived[stage].load(AtomicOrder::SeqCst) < 4 && Instant::now() < stop {
                std::thread::yield_now();
            }
        });
    }

    #[test]
    fn independent_events_and_rings_use_all_configured_workers() {
        let c = config();
        let parent = new_event_ring_state(&c).unwrap();
        let events =
            (0..256_u32).map(|seq| event(key((seq % 32) as u8), seq, &c)).collect::<Vec<_>>();
        let single = apply_event_ring_state(&events, &parent, &c).unwrap();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let probe = Arc::new(Probe::default());
        pool.broadcast(|_| PROBE.set(Some(Arc::clone(&probe))));
        let parallel = pool.install(|| apply_event_ring_state(&events, &parent, &c)).unwrap();
        pool.broadcast(|_| PROBE.set(None));
        assert_eq!(single.root_after, parallel.root_after);
        assert_eq!(single.updates, parallel.updates);
        let counts = probe.arrived.each_ref().map(|n| n.load(AtomicOrder::SeqCst));
        assert_eq!(counts, [4, 4], "workers validating events and building ring records");
        let mut bad = events;
        bad[3] = bad[0].clone();
        bad[5].event_bytes.clear();
        let sequential = apply_event_ring_state(&bad, &parent, &c).err().unwrap();
        let parallel = pool.install(|| apply_event_ring_state(&bad, &parent, &c)).err().unwrap();
        assert_eq!(sequential, parallel);
    }

    fn config() -> ConfigSnapshot {
        let config = avm_config::fixtures::valid_core_profile_minimal();
        let schema = avm_config::fixtures::active_event_schema_profile();
        avm_config::snapshot(config, schema.clone(), schema.schema_hash).unwrap()
    }

    fn key(id: u8) -> InternalEventRingKey {
        InternalEventRingKey {
            src: AccountAddress { dapp_id: [id; 32], account_id: [id.wrapping_add(1); 32] },
            event_class: 7,
        }
    }

    fn event(key: InternalEventRingKey, seq: u32, c: &ConfigSnapshot) -> MaterializedInternalEvent {
        let payload = seq.to_le_bytes();
        event_with_payload(key, seq, &payload, c)
    }

    fn event_with_payload(
        key: InternalEventRingKey,
        seq: u32,
        payload: &[u8],
        c: &ConfigSnapshot,
    ) -> MaterializedInternalEvent {
        let fields = [EventFieldView { name: "payload", value: EventValueView::Data(payload) }];
        let intent = EventIntentView {
            input_index: 0,
            event_name: "contract.ring",
            event_class: key.event_class,
            kind: EventKind::InternalEvent,
            topics: vec![b"topic"],
            parsed_fields: fields.to_vec(),
        };
        let envelope = EventEnvelope {
            src: key.src,
            tx_hash: [seq as u8; 32],
            lt: u64::from(seq),
            time: seq,
            seq,
            kind: EventKind::InternalEvent,
        };
        MaterializedInternalEvent {
            key,
            event_bytes: build_capnp_event(envelope, &intent, &c.event_schema_profile, &c.config)
                .unwrap(),
        }
    }

    #[test]
    fn compact_path_is_retained_but_wrong_hash_is_rejected() {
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
        let source =
            RecordingNodeSource { inner: &AccountPath, nodes: RefCell::new(BTreeMap::new()) };
        let root = [0x61; 32];
        assert!(matches!(source.load_node(root), Some(MultiMapNodeView::Path { .. })));
        assert_eq!(source.nodes.borrow().len(), 1);
        assert_eq!(
            compact_multi_map_apply(
                root,
                &source,
                &[MultiMapUpdate { key: &[0; 32], value: Some(&[1]) }],
                RING_KEY_LEN
            ),
            Err(avm_canonical::CanonicalError::InvalidMultiMapNode)
        );
        assert_eq!(source.nodes.borrow().len(), 1);
    }

    #[test]
    fn stale_private_previous_root_is_rejected_at_commit() {
        let root = compact_multi_map_root(&[] as &[MultiMapEntry<'_>], RING_KEY_LEN).unwrap();
        let mut plan = EventRingUpdatePlan {
            updates: Vec::new(),
            root_after: root,
            previous_root: root,
            expected_updates: Vec::new(),
            new_ring_keys: Vec::new().into(),
            changed_ring_keys: Vec::new().into(),
            ring_node_source: Arc::new(PlanNodeSource { nodes: BTreeMap::new() }),
            retained_state: None,
        };
        assert_eq!(commit_event_ring(plan.clone()), Ok(root));

        plan.previous_root[0] ^= 1;
        assert_eq!(commit_event_ring(plan), Err(EventRingError::RootUpdateFailed));
    }
}
