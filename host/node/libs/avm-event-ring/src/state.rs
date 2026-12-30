use std::ops::Bound;

use avm_canonical::CompactMultiMapSnapshot;
use avm_canonical::MultiMapEntry;
use avm_canonical::MultiMapProof;
use avm_config::ConfigSnapshot;
use imbl::OrdMap;
use imbl::OrdSet;

use super::*;

/// A complete immutable current-state version, with no storage or finality authority.
#[derive(Clone)]
pub struct EventRingState(Arc<State>);

struct State {
    config: Arc<ConfigSnapshot>,
    tree: CompactMultiMapSnapshot,
    records: OrdMap<[u8; 32], Arc<Stored>>,
    usage: OrdMap<[u8; 64], (u32, u64)>,
    /// The ring classes of each source account, so that the rings of a
    /// deleted account are found without a scan.
    classes: OrdSet<([u8; 64], u64)>,
}

impl EventRingState {
    /// The same rings under the config of the next protocol version. The root
    /// does not depend on the config.
    #[must_use]
    pub fn with_config(&self, config: &ConfigSnapshot) -> Self {
        Self(Arc::new(State {
            config: Arc::new(config.clone()),
            tree: self.0.tree.clone(),
            records: self.0.records.clone(),
            usage: self.0.usage.clone(),
            classes: self.0.classes.clone(),
        }))
    }
}

impl fmt::Debug for EventRingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventRingState").field("root", &root(self)).finish_non_exhaustive()
    }
}

pub(super) fn root(state: &EventRingState) -> [u8; 32] {
    state.0.tree.root()
}

pub fn event_ring_state_root(state: &EventRingState) -> [u8; 32] {
    record_boundary("avm-event-ring.event_ring_state_root");
    root(state)
}

pub fn new_event_ring_state(config: &ConfigSnapshot) -> Result<EventRingState, EventRingError> {
    boundary("avm-event-ring.new_event_ring_state", || {
        check_config(config)?;
        Ok(EventRingState(Arc::new(State {
            config: Arc::new(config.clone()),
            tree: CompactMultiMapSnapshot::new(&[], RING_KEY_LEN)
                .map_err(|_| EventRingError::RootUpdateFailed)?,
            records: OrdMap::new(),
            usage: OrdMap::new(),
            classes: OrdSet::new(),
        })))
    })
}

pub fn read_event_ring_state(
    requests: &[InternalEventReadRequest],
    state: &EventRingState,
    config: &ConfigSnapshot,
) -> Result<RingReadBatch, EventRingError> {
    boundary("avm-event-ring.read_event_ring_state", || {
        state.require_config(config)?;
        read_internal_event_rings_inner(
            requests,
            |key| Ok(state.stored(key)?.map(ReadRecord::Stored)),
            &config.event_schema_profile,
            &config.config,
        )
    })
}

pub fn apply_event_ring_state(
    events: &[MaterializedInternalEvent],
    state: &EventRingState,
    config: &ConfigSnapshot,
) -> Result<EventRingUpdatePlan, EventRingError> {
    boundary("avm-event-ring.apply_event_ring_state", || {
        state.require_config(config)?;
        apply_internal_event_delta_inner(
            events,
            state,
            &config.event_schema_profile,
            &config.config,
        )
    })
}

pub fn commit_event_ring_state(
    parent: &EventRingState,
    plan: &EventRingUpdatePlan,
    config: &ConfigSnapshot,
) -> Result<EventRingState, EventRingError> {
    boundary("avm-event-ring.commit_event_ring_state", || {
        parent.require_config(config)?;
        if root(parent) != plan.previous_root {
            return Err(EventRingError::RootUpdateFailed);
        }
        commit_event_ring_inner(plan)?;
        let state = plan.retained_state.as_ref().ok_or(EventRingError::RootUpdateFailed)?;
        state.require_config(config)?;
        Ok(state.clone())
    })
}

/// Applies received canonical records without replaying emission or scanning the parent.
pub fn apply_event_ring_record_delta(
    updates: &[RingRecordUpdate<'_>],
    parent: &EventRingState,
    config: &ConfigSnapshot,
) -> Result<EventRingUpdatePlan, EventRingError> {
    boundary("avm-event-ring.apply_event_ring_record_delta", || {
        parent.require_config(config)?;
        let mut records = Vec::with_capacity(updates.len());
        let mut previous = None;
        for update in updates {
            if previous.is_some_and(|key| key >= update.ring_key) {
                return Err(EventRingError::DuplicateRingKey);
            }
            let identity = update
                .record
                .identity(&config.config)
                .map_err(|_| EventRingError::MalformedRingRecord)?;
            let key = match identity {
                Some((src, event_class)) => InternalEventRingKey { src, event_class },
                None => parent
                    .0
                    .records
                    .get(&update.ring_key)
                    .map(|stored| stored.write.key)
                    .ok_or(EventRingError::MalformedRingRecord)?,
            };
            if key.hash() != update.ring_key {
                return Err(EventRingError::MalformedRingRecord);
            }
            records.push(RingRecordWrite { key, record: update.record.as_bytes().to_vec() });
            previous = Some(update.ring_key);
        }
        parent.prepare(records, &BTreeSet::new(), &config.config)
    })
}

/// Removes every internal-event ring of each of `accounts` from the state after
/// the updates of `plan`, for a block that deletes these accounts, and returns
/// the plan of the whole block transition from the same parent (event-log.md
/// "Internal Event Ring"). The rings of an account
/// are found through its classes, without a scan.
pub fn delete_account_event_rings(
    plan: EventRingUpdatePlan,
    accounts: &[AccountAddress],
    config: &ConfigSnapshot,
) -> Result<EventRingUpdatePlan, EventRingError> {
    boundary("avm-event-ring.delete_account_event_rings", || {
        let state = plan.retained_state.as_ref().ok_or(EventRingError::RootUpdateFailed)?;
        state.require_config(config)?;
        commit_event_ring_inner(&plan)?;
        let mut usage = state.0.usage.clone();
        let mut classes = state.0.classes.clone();
        let mut removed = BTreeSet::new();
        for &account in accounts {
            let source = account_address_bytes(account);
            let rings =
                classes.range((source, 0)..=(source, u64::MAX)).copied().collect::<Vec<_>>();
            for ring in rings {
                classes.remove(&ring);
                removed.insert(InternalEventRingKey { src: account, event_class: ring.1 }.hash());
            }
            usage.remove(&source);
        }
        if removed.is_empty() {
            return Ok(plan);
        }
        let keys = removed.iter().copied().collect::<Vec<_>>();
        let tree = state
            .0
            .tree
            .apply_indexed(keys.len(), |index| MultiMapUpdate { key: &keys[index], value: None })
            .map_err(|_| EventRingError::RootUpdateFailed)?;
        let mut records = state.0.records.clone();
        for key in &keys {
            records.remove(key);
        }
        let state = EventRingState(Arc::new(State {
            config: state.0.config.clone(),
            tree,
            records,
            usage,
            classes,
        }));
        removed.extend(plan.changed_ring_keys.iter().copied());
        Ok(EventRingUpdatePlan {
            root_after: root(&state),
            changed_ring_keys: removed.into_iter().collect::<Vec<_>>().into(),
            retained_state: Some(state),
            ..plan
        })
    })
}

/// Split transfer (`avm-event-ring.md` "Split And Collapse Transfer", owner
/// decision 2026-11-14): the plan from a retained snapshot to exactly its rings
/// whose source address lies in `ranges`. The removed rings are found through
/// the classes of each source account, without an event decode.
pub(super) fn retain_ring_ranges(
    snapshot: &EventRingSnapshot,
    ranges: &[([u8; 64], Option<[u8; 64]>)],
) -> Result<EventRingUpdatePlan, EventRingError> {
    boundary("avm-event-ring.retain_ring_ranges", || {
        let EventRingSnapshot::Retained(state) = snapshot else {
            return Err(EventRingError::RootUpdateFailed);
        };
        require_ranges(ranges)?;
        // The gaps between the kept ranges.
        let mut gaps = Vec::with_capacity(ranges.len() + 1);
        let mut start = Some([0; 64]);
        for &(lower, upper) in ranges {
            if let Some(start) = start.filter(|start| *start < lower) {
                gaps.push((start, Some(lower)));
            }
            start = upper;
        }
        gaps.extend(start.map(|start| (start, None)));
        let mut usage = state.0.usage.clone();
        let mut classes = state.0.classes.clone();
        let mut removed = BTreeSet::new();
        for (lower, upper) in gaps {
            for &(source, class) in state.0.classes.range(source_range(lower, upper)) {
                classes.remove(&(source, class));
                usage.remove(&source);
                removed.insert(
                    InternalEventRingKey { src: source_address(source), event_class: class }.hash(),
                );
            }
        }
        if removed.is_empty() {
            return Ok(transfer_plan(state, state.clone(), Vec::new(), Vec::new()));
        }
        let keys = removed.into_iter().collect::<Vec<_>>();
        let tree = state
            .0
            .tree
            .apply_indexed(keys.len(), |index| MultiMapUpdate { key: &keys[index], value: None })
            .map_err(|_| EventRingError::RootUpdateFailed)?;
        let mut records = state.0.records.clone();
        for key in &keys {
            records.remove(key);
        }
        let next = EventRingState(Arc::new(State {
            config: state.0.config.clone(),
            tree,
            records,
            usage,
            classes,
        }));
        Ok(transfer_plan(state, next, keys, Vec::new()))
    })
}

/// Collapse transfer (`avm-event-ring.md` "Split And Collapse Transfer", owner
/// decision 2026-11-14): the plan from a retained snapshot to it plus the rings
/// of the retained `source` whose source address lies in `ranges`. Record bytes
/// are shared; no event is decoded.
pub(super) fn import_ring_ranges(
    snapshot: &EventRingSnapshot,
    source: &EventRingSnapshot,
    ranges: &[([u8; 64], Option<[u8; 64]>)],
) -> Result<EventRingUpdatePlan, EventRingError> {
    boundary("avm-event-ring.import_ring_ranges", || {
        let (EventRingSnapshot::Retained(state), EventRingSnapshot::Retained(source)) =
            (snapshot, source)
        else {
            return Err(EventRingError::RootUpdateFailed);
        };
        require_ranges(ranges)?;
        if state.0.config != source.0.config {
            return Err(EventRingError::RootUpdateFailed);
        }
        let mut usage = state.0.usage.clone();
        let mut classes = state.0.classes.clone();
        let mut inserted = BTreeMap::new();
        let mut new_ring_keys = Vec::new();
        for &(lower, upper) in ranges {
            for &(address, class) in source.0.classes.range(source_range(lower, upper)) {
                // An account with rings has its usage entry.
                if state.0.usage.contains_key(&address) {
                    return Err(EventRingError::DuplicateRingKey);
                }
                let key = InternalEventRingKey { src: source_address(address), event_class: class };
                let stored =
                    source.0.records.get(&key.hash()).ok_or(EventRingError::RootUpdateFailed)?;
                let account =
                    source.0.usage.get(&address).ok_or(EventRingError::RootUpdateFailed)?;
                usage.insert(address, *account);
                classes.insert((address, class));
                inserted.insert(key.hash(), Arc::clone(stored));
                new_ring_keys.push(key);
            }
        }
        if inserted.is_empty() {
            return Ok(transfer_plan(state, state.clone(), Vec::new(), Vec::new()));
        }
        let keys = inserted.keys().copied().collect::<Vec<_>>();
        let writes = inserted.values().collect::<Vec<_>>();
        let tree = state
            .0
            .tree
            .apply_indexed(keys.len(), |index| MultiMapUpdate {
                key: &keys[index],
                value: Some(writes[index].write.record.as_slice()),
            })
            .map_err(|_| EventRingError::RootUpdateFailed)?;
        let mut records = state.0.records.clone();
        for (key, stored) in &inserted {
            records.insert(*key, Arc::clone(stored));
        }
        let next = EventRingState(Arc::new(State {
            config: state.0.config.clone(),
            tree,
            records,
            usage,
            classes,
        }));
        Ok(transfer_plan(state, next, keys, new_ring_keys))
    })
}

/// Ranges are ordered and disjoint, each lower bound is below its upper bound,
/// and no interval follows an unbounded end.
fn require_ranges(ranges: &[([u8; 64], Option<[u8; 64]>)]) -> Result<(), EventRingError> {
    let mut end = Some([0; 64]);
    for &(lower, upper) in ranges {
        if end.is_none_or(|end| lower < end) || upper.is_some_and(|upper| upper <= lower) {
            return Err(EventRingError::RootUpdateFailed);
        }
        end = upper;
    }
    Ok(())
}

/// The classes of the source accounts in `[lower, upper)`.
fn source_range(
    lower: [u8; 64],
    upper: Option<[u8; 64]>,
) -> (Bound<([u8; 64], u64)>, Bound<([u8; 64], u64)>) {
    (
        Bound::Included((lower, 0)),
        upper.map_or(Bound::Unbounded, |upper| Bound::Excluded((upper, 0))),
    )
}

fn source_address(source: [u8; 64]) -> AccountAddress {
    let (dapp_id, account_id) = source.split_at(32);
    AccountAddress {
        dapp_id: dapp_id.try_into().expect("32-byte DApp id"),
        account_id: account_id.try_into().expect("32-byte account id"),
    }
}

/// The plan of a split or collapse transfer from `parent` to `state`, without
/// a record update: the record bytes stay shared.
fn transfer_plan(
    parent: &EventRingState,
    state: EventRingState,
    changed_ring_keys: Vec<[u8; 32]>,
    new_ring_keys: Vec<InternalEventRingKey>,
) -> EventRingUpdatePlan {
    EventRingUpdatePlan {
        updates: Vec::new(),
        root_after: root(&state),
        previous_root: root(parent),
        expected_updates: Vec::new(),
        new_ring_keys: new_ring_keys.into(),
        changed_ring_keys: changed_ring_keys.into(),
        ring_node_source: Arc::new(PlanNodeSource { nodes: BTreeMap::new() }),
        retained_state: Some(state),
    }
}

/// Cold recovery only; revalidates untrusted stored records against the committed root.
pub fn recover_event_ring_state(
    expected_root: [u8; 32],
    records: Vec<RingRecordWrite>,
    config: &ConfigSnapshot,
) -> Result<EventRingState, EventRingError> {
    boundary("avm-event-ring.recover_event_ring_state", || {
        check_config(config)?;
        let mut ordered = BTreeMap::new();
        let mut usage = OrdMap::new();
        let mut classes = OrdSet::new();
        for record in records {
            decode_bound_record(
                record.key,
                &record.record,
                &config.event_schema_profile,
                &config.config,
            )?;
            let hash = record.key.hash();
            add_usage(&mut usage, &record, None, &config.config)?;
            classes.insert((account_address_bytes(record.key.src), record.key.event_class));
            if ordered.insert(hash, Arc::new(Stored::new(record))).is_some() {
                return Err(EventRingError::DuplicateRingKey);
            }
        }
        let entries = ordered
            .iter()
            .map(|(key, stored)| MultiMapEntry { key, value: stored.write.record.as_slice() })
            .collect::<Vec<_>>();
        let tree = CompactMultiMapSnapshot::new(&entries, RING_KEY_LEN)
            .map_err(|_| EventRingError::RootUpdateFailed)?;
        if tree.root() != expected_root {
            return Err(EventRingError::RootUpdateFailed);
        }
        Ok(EventRingState(Arc::new(State {
            config: Arc::new(config.clone()),
            tree,
            records: ordered.into_iter().collect(),
            usage,
            classes,
        })))
    })
}

impl EventRingState {
    /// Borrows the exact retained version's records in canonical key-hash order.
    /// Used by the cold State V2 checkpoint encoder.
    pub fn checkpoint_records(
        &self,
        config: &ConfigSnapshot,
    ) -> Result<impl ExactSizeIterator<Item = &RingRecordWrite>, EventRingError> {
        boundary("avm-event-ring.checkpoint_records", || {
            self.require_config(config)?;
            Ok(self.0.records.values().map(|stored| &stored.write))
        })
    }

    /// Discloses the nodes on the paths of `keys` in the exact retained version.
    /// Used by the cold snapshot export, one group of rings at a time.
    pub fn checkpoint_proof(&self, keys: &[[u8; 32]]) -> Result<MultiMapProof, EventRingError> {
        boundary("avm-event-ring.checkpoint_proof", || {
            let keys = keys.iter().map(|key| key.as_slice()).collect::<Vec<_>>();
            self.0
                .tree
                .proof(&keys, |key| {
                    let key: &[u8; 32] = key.try_into().ok()?;
                    self.0.records.get(key).map(|stored| stored.write.record.as_slice())
                })
                .map_err(|_| EventRingError::RootUpdateFailed)
        })
    }

    pub(super) fn require_profile(
        &self,
        schema: &EventSchemaProfile,
        config: &AvmExecutionConfig,
    ) -> Result<(), EventRingError> {
        if &self.0.config.event_schema_profile != schema || &self.0.config.config != config {
            return Err(EventRingError::RootUpdateFailed);
        }
        Ok(())
    }

    fn require_config(&self, config: &ConfigSnapshot) -> Result<(), EventRingError> {
        if self.0.config.as_ref() != config {
            return Err(EventRingError::RootUpdateFailed);
        }
        Ok(())
    }

    /// The record of `key`, with the events that a read validated from it.
    pub(super) fn stored(
        &self,
        key: InternalEventRingKey,
    ) -> Result<Option<&Stored>, EventRingError> {
        match self.0.records.get(&key.hash()) {
            Some(stored) if stored.write.key != key => Err(EventRingError::DuplicateRingKey),
            Some(stored) => Ok(Some(stored)),
            None => Ok(None),
        }
    }
}

impl RingView for EventRingState {
    fn record(
        &self,
        key: InternalEventRingKey,
    ) -> Result<Option<&RingRecordBytes>, EventRingError> {
        Ok(self.stored(key)?.map(|stored| &stored.write.record))
    }

    fn prepare(
        &self,
        updates: Vec<RingRecordWrite>,
        _verified: &BTreeSet<InternalEventRingKey>,
        config: &AvmExecutionConfig,
    ) -> Result<EventRingUpdatePlan, EventRingError> {
        let mut usage = self.0.usage.clone();
        let mut classes = self.0.classes.clone();
        let mut changed_usage = BTreeMap::new();
        let mut new_ring_keys = Vec::new();
        for update in &updates {
            let address = account_address_bytes(update.key.src);
            let (count, bytes) = changed_usage.entry(address).or_insert_with(|| {
                let (count, bytes) = self.0.usage.get(&address).copied().unwrap_or_default();
                (count, i128::from(bytes))
            });
            let old = self.record(update.key)?;
            if old.is_none() {
                new_ring_keys.push(update.key);
                classes.insert((address, update.key.event_class));
            }
            *count = count
                .checked_add(u32::from(old.is_none()))
                .ok_or(EventRingError::MalformedRingRecord)?;
            *bytes = bytes
                .checked_add(
                    update.record.len() as i128 - old.map_or(0, |record| record.len() as i128),
                )
                .ok_or(EventRingError::MalformedRingRecord)?;
        }
        // Capacity is a property of the final coalesced account state, not a
        // transient prefix where one ring grows before another evicts data.
        for (address, (count, bytes)) in changed_usage {
            let bytes = u64::try_from(bytes).map_err(|_| EventRingError::MalformedRingRecord)?;
            if count > config.limits.max_internal_event_classes_per_account
                || bytes > config.limits.max_internal_event_ring_bytes_per_account
            {
                return Err(EventRingError::MalformedRingRecord);
            }
            usage.insert(address, (count, bytes));
        }
        let expected_updates =
            updates.iter().cloned().map(|write| Arc::new(Stored::new(write))).collect::<Vec<_>>();
        let state = if updates.is_empty() {
            self.clone()
        } else {
            let keys = updates.iter().map(|update| update.key.hash()).collect::<Vec<_>>();
            let tree = self
                .0
                .tree
                .apply_indexed(keys.len(), |index| MultiMapUpdate {
                    key: &keys[index],
                    value: Some(updates[index].record.as_slice()),
                })
                .map_err(|_| EventRingError::RootUpdateFailed)?;
            let mut records = self.0.records.clone();
            for (key, update) in keys.into_iter().zip(&expected_updates) {
                records.insert(key, update.clone());
            }
            Self(Arc::new(State { config: self.0.config.clone(), tree, records, usage, classes }))
        };
        Ok(EventRingUpdatePlan {
            root_after: root(&state),
            previous_root: root(self),
            updates,
            expected_updates,
            new_ring_keys: new_ring_keys.into(),
            changed_ring_keys: Vec::new().into(),
            ring_node_source: Arc::new(PlanNodeSource { nodes: BTreeMap::new() }),
            retained_state: Some(state),
        })
    }
}

fn add_usage(
    usage: &mut OrdMap<[u8; 64], (u32, u64)>,
    write: &RingRecordWrite,
    old: Option<&RingRecordBytes>,
    config: &AvmExecutionConfig,
) -> Result<(), EventRingError> {
    let address = account_address_bytes(write.key.src);
    let (count, bytes) = usage.get(&address).copied().unwrap_or_default();
    let count =
        count.checked_add(u32::from(old.is_none())).ok_or(EventRingError::MalformedRingRecord)?;
    let bytes = bytes
        .checked_sub(old.map_or(0, |record| record.len() as u64))
        .and_then(|bytes| bytes.checked_add(write.record.len() as u64))
        .ok_or(EventRingError::MalformedRingRecord)?;
    if count > config.limits.max_internal_event_classes_per_account
        || bytes > config.limits.max_internal_event_ring_bytes_per_account
    {
        return Err(EventRingError::MalformedRingRecord);
    }
    usage.insert(address, (count, bytes));
    Ok(())
}

#[derive(Clone, Debug)]
pub struct EventRingWritePlan {
    previous_root: [u8; 32],
    state: EventRingState,
    records: Vec<Arc<Stored>>,
    new_ring_keys: Arc<[InternalEventRingKey]>,
    changed_ring_keys: Arc<[[u8; 32]]>,
}

impl EventRingWritePlan {
    pub fn previous_root(&self) -> [u8; 32] {
        self.previous_root
    }

    pub fn root_after(&self) -> [u8; 32] {
        root(&self.state)
    }

    pub fn config_hash(&self) -> [u8; 32] {
        self.state.0.config.config_hash
    }

    pub fn records(&self) -> impl ExactSizeIterator<Item = &RingRecordWrite> {
        self.records.iter().map(|stored| &stored.write)
    }

    pub fn new_keys(&self) -> &[InternalEventRingKey] {
        &self.new_ring_keys
    }

    pub fn archive_proof(&self) -> Result<MultiMapProof, EventRingError> {
        boundary("avm-event-ring.archive_proof", || {
            // The changed paths include those of the removed and imported rings.
            let hashes = self
                .records
                .iter()
                .map(|stored| stored.write.key.hash())
                .chain(self.changed_ring_keys.iter().copied())
                .collect::<Vec<_>>();
            let keys = hashes.iter().map(|key| key.as_slice()).collect::<Vec<_>>();
            self.state
                .0
                .tree
                .archive_proof(&keys, |key| {
                    let key: &[u8; 32] = key.try_into().ok()?;
                    self.state.0.records.get(key).map(|stored| stored.write.record.as_slice())
                })
                .map_err(|_| EventRingError::RootUpdateFailed)
        })
    }
}

pub fn write_event_ring(
    plan: &EventRingUpdatePlan,
    config: &ConfigSnapshot,
) -> Result<EventRingWritePlan, EventRingError> {
    boundary("avm-event-ring.write_event_ring", || {
        commit_event_ring_inner(plan)?;
        let state = plan.retained_state.as_ref().ok_or(EventRingError::RootUpdateFailed)?;
        state.require_config(config)?;
        Ok(EventRingWritePlan {
            previous_root: plan.previous_root,
            state: state.clone(),
            records: plan.expected_updates.clone(),
            new_ring_keys: plan.new_ring_keys.clone(),
            changed_ring_keys: plan.changed_ring_keys.clone(),
        })
    })
}

fn check_config(config: &ConfigSnapshot) -> Result<(), EventRingError> {
    avm_config::validate_config(&config.config).map_err(|_| EventRingError::MalformedRingRecord)?;
    if avm_config::config_hash(&config.config, &config.event_schema_profile) != config.config_hash {
        return Err(EventRingError::RootUpdateFailed);
    }
    Ok(())
}

fn boundary<T>(
    function: &'static str,
    call: impl FnOnce() -> Result<T, EventRingError>,
) -> Result<T, EventRingError> {
    record_boundary(function);
    let result = call();
    record_result(function, &result);
    result
}
