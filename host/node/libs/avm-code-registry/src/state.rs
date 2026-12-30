use std::fmt;

use avm_canonical::CompactMultiMapSnapshot;
use imbl::OrdMap;

use super::*;

/// One immutable, complete RAM version. It does not archive or decide finality.
#[derive(Clone)]
pub struct CodeRegistryState(Arc<RegistryState>);

struct RegistryState {
    config_hash: [u8; 32],
    tree: CompactMultiMapSnapshot,
    records: OrdMap<[u8; 33], Arc<Vec<u8>>>,
}

impl CodeRegistryState {
    /// Whether this version holds a record under `key`.
    pub fn contains(&self, key: RegistryKey) -> bool {
        self.0.records.contains_key(&encode_registry_key(key))
    }

    /// The same tree and records under the config of the next protocol
    /// version. The root does not depend on the config.
    #[must_use]
    pub fn with_config_hash(&self, config_hash: [u8; 32]) -> Self {
        Self(Arc::new(RegistryState {
            config_hash,
            tree: self.0.tree.clone(),
            records: self.0.records.clone(),
        }))
    }
}

impl fmt::Debug for CodeRegistryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeRegistryState")
            .field("config_hash", &self.0.config_hash)
            .field("root", &self.0.tree.root())
            .finish_non_exhaustive()
    }
}

impl PartialEq for CodeRegistryState {
    fn eq(&self, other: &Self) -> bool {
        self.0.config_hash == other.0.config_hash && self.0.tree.root() == other.0.tree.root()
    }
}

impl Eq for CodeRegistryState {}

impl CodeRegistryState {
    /// Disclose the complete retained version for a finalized checkpoint.
    pub fn checkpoint_proof(
        &self,
        root: [u8; 32],
        config_hash: [u8; 32],
        max_nodes: usize,
    ) -> Result<avm_canonical::MultiMapProof, CodeRegistryError> {
        const FUNCTION: &str = "avm-code-registry.checkpoint_proof";
        record_boundary(FUNCTION, None);
        let result = (|| {
            if self.0.config_hash != config_hash {
                return Err(CodeRegistryError::CorruptRegistry);
            }
            if self.0.tree.root() != root {
                return Err(CodeRegistryError::RootMismatch);
            }
            if self.0.records.len() > max_nodes {
                return Err(CodeRegistryError::StorageError);
            }
            let keys = self.0.records.keys().map(|key| key.as_slice()).collect::<Vec<_>>();
            self.0
                .tree
                .proof(&keys, |key| {
                    let key: &[u8; 33] = key.try_into().ok()?;
                    self.0.records.get(key).map(|value| value.as_slice())
                })
                .map_err(|_| CodeRegistryError::CorruptRegistry)
        })();
        record_result(FUNCTION, &result, None);
        result
    }
}

/// Cold recovery projection of complete, owner-verified Library metadata.
/// Includes every committed selection and blob, including zero-live entries.
pub fn code_registry_state_code_refs(
    state: &CodeRegistryState,
) -> Result<(Vec<SelectedCodeId>, Vec<CodeHash>), CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.code_registry_state_code_refs";
    record_boundary(FUNCTION, None);
    let result = (|| {
        let mut selections = Vec::new();
        let mut hashes = Vec::new();
        for (key, _) in &state.0.records {
            if key[0] == SELECTION_MAP_ID {
                selections.push(read_array::<32>(key, 1)?);
            } else if key[0] == BLOB_USAGE_MAP_ID {
                hashes.push(read_array::<32>(key, 1)?);
            }
        }
        Ok((selections, hashes))
    })();
    record_result(FUNCTION, &result, None);
    result
}

pub fn new_code_registry_state(
    config_hash: [u8; 32],
) -> Result<CodeRegistryState, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.new_code_registry_state";
    record_boundary(FUNCTION, None);
    let result = CompactMultiMapSnapshot::new(&[], CODE_REGISTRY_KEY_LEN)
        .map(|tree| {
            CodeRegistryState(Arc::new(RegistryState { config_hash, tree, records: OrdMap::new() }))
        })
        .map_err(|_| CodeRegistryError::CorruptRegistry);
    record_result(FUNCTION, &result, None);
    result
}

pub fn code_registry_state_root(state: &CodeRegistryState) -> [u8; 32] {
    record_boundary("avm-code-registry.code_registry_state_root", None);
    state.0.tree.root()
}

pub fn read_code_registry_state(
    state: &CodeRegistryState,
    request: &CodeRegistryReadRequest<'_>,
) -> Result<CodeRegistryStorageBatch<'static>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.read_code_registry_state";
    record_boundary(FUNCTION, None);
    let result = (|| {
        if request.config_hash != state.0.config_hash {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        if request.previous_root != state.0.tree.root() {
            return Err(CodeRegistryError::RootMismatch);
        }
        validate_registry_keys(request.keys)?;
        let keys = request.keys.iter().map(|key| encode_registry_key(*key)).collect::<Vec<_>>();
        let proof_keys = keys.iter().map(|key| key.as_slice()).collect::<Vec<_>>();
        let proof = state
            .0
            .tree
            .proof(&proof_keys, |key| {
                let key: &[u8; 33] = key.try_into().ok()?;
                state.0.records.get(key).map(|value| value.as_slice())
            })
            .map_err(|_| CodeRegistryError::CorruptRegistry)?;
        Ok(CodeRegistryStorageBatch {
            previous_root: request.previous_root,
            config_hash: request.config_hash,
            requested_keys: Cow::Owned(request.keys.to_vec()),
            returned_node_hashes: Cow::Owned(proof.node_hashes()),
            node_source: RegistryNodeSource::Owned(Box::new(proof)),
            retained_state: Some(state.clone()),
        })
    })();
    record_result(FUNCTION, &result, None);
    result
}

pub fn retain_code_registry_state(
    snapshot: &CodeRegistrySnapshot<'_>,
) -> Result<CodeRegistryState, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.retain_code_registry_state";
    record_boundary(FUNCTION, None);
    let result = snapshot.retained_state.clone().ok_or(CodeRegistryError::MissingRecord);
    record_result(FUNCTION, &result, None);
    result
}

pub fn apply_code_registry_state(
    parent: &CodeRegistryState,
    plan: &CodeRegistryWritePlan,
) -> Result<CodeRegistryState, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.apply_code_registry_state";
    record_boundary(FUNCTION, None);
    let result = (|| {
        if parent.0.config_hash != plan.config_hash() {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        if parent.0.tree.root() != plan.previous_root() {
            return Err(CodeRegistryError::RootMismatch);
        }
        // The sealed write plan already owns the tree computed during apply.
        plan.retained_state.clone().ok_or(CodeRegistryError::MissingRecord)
    })();
    record_result(FUNCTION, &result, None);
    result
}

/// Projects a parsed block delta through the existing owner validation path,
/// with `stamp`, the stamp of the delta's block, in its stamp entries.
pub fn plan_code_registry_state_delta(
    parent: &CodeRegistryState,
    delta: &CodeRegistryDelta<'_>,
    stamp: CodeRegistryStamp,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryWritePlan, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.plan_code_registry_state_delta";
    record_boundary(FUNCTION, None);
    let result = (|| {
        if parent.0.config_hash != config.config_hash {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        borrow_code_registry_delta(delta, config)?;
        let mut keys = Vec::new();
        let mut selections = Vec::new();
        let mut packages = Vec::new();
        let mut blobs = Vec::new();
        for update in &delta.updates {
            let (map_id, logical_key) = match update {
                CodeRegistryUpdate::PackageCreate(value) => (PACKAGE_MAP_ID, value.package_id),
                CodeRegistryUpdate::PackageSetDefault(value) => {
                    packages.push(value.package_id);
                    selections.push(value.default_selected_code_id);
                    (PACKAGE_MAP_ID, value.package_id)
                }
                CodeRegistryUpdate::SelectionCreate(value) => {
                    packages.push(value.package_id);
                    keys.push(RegistryKey {
                        map_id: PACKAGE_MAP_ID,
                        logical_key: value.package_id,
                    });
                    (SELECTION_MAP_ID, value.selected_code_id)
                }
                CodeRegistryUpdate::SelectionSetDeprecated(value) => {
                    selections.push(value.selected_code_id);
                    (SELECTION_MAP_ID, value.selected_code_id)
                }
                CodeRegistryUpdate::SelectionUsageDelta(value) => {
                    selections.push(value.logical_key);
                    (SELECTION_USAGE_MAP_ID, value.logical_key)
                }
                CodeRegistryUpdate::BlobUsageDelta(value) => (BLOB_USAGE_MAP_ID, value.logical_key),
                CodeRegistryUpdate::AbiIndexCreate(value) => (ABI_MAP_ID, value.selected_code_id),
                CodeRegistryUpdate::CodeBlobPut(value) => {
                    blobs.push((value.code_hash, value.wasm_bytes));
                    continue;
                }
            };
            keys.push(RegistryKey { map_id, logical_key });
        }
        keys.extend(delta.updates.iter().filter_map(stamp_key));
        // Resolving an existing package also resolves its previous default.
        // Read only touched parent packages; never expand the full registry.
        packages.sort_unstable();
        packages.dedup();
        for package_id in packages {
            let key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: package_id };
            if let Some(record) = parent.0.records.get(&encode_registry_key(key)) {
                let offset =
                    record.len().checked_sub(32).ok_or(CodeRegistryError::CorruptRegistry)?;
                selections.push(
                    read_array::<32>(record, offset)
                        .map_err(|_| CodeRegistryError::CorruptRegistry)?,
                );
            }
        }
        selections.sort_unstable();
        selections.dedup();
        // Dependencies come only from the immutable parent, never a cache hint.
        // Missing selections remain in the request for the ordinary apply error.
        for id in selections {
            let key = RegistryKey { map_id: SELECTION_MAP_ID, logical_key: id };
            keys.push(key);
            if let Some(record) = parent.0.records.get(&encode_registry_key(key)) {
                let package_id =
                    read_array::<32>(record, 32).map_err(|_| CodeRegistryError::CorruptRegistry)?;
                keys.push(RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: package_id });
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let request = CodeRegistryReadRequest {
            previous_root: parent.0.tree.root(),
            config_hash: config.config_hash,
            keys: &keys,
        };
        let batch = read_code_registry_state(parent, &request)?;
        let snapshot = validate_code_registry_read(&request, &batch)?;
        let hashes = blobs.iter().map(|(hash, _)| *hash).collect::<Vec<_>>();
        let blob_batch = CodeBlobReadBatch::from(blobs.as_slice());
        let verified_blobs =
            validate_code_blob_read(&CodeBlobReadRequest { code_hashes: &hashes }, &blob_batch)?;
        let plan = apply_code_registry_delta(delta, &snapshot, &verified_blobs, stamp, config)?;
        write_code_registry(&plan)
    })();
    record_result(FUNCTION, &result, None);
    result
}

/// Merges into `parent`, the common Library as the building block sees it,
/// in their order and in one plan, the deltas of the blocks that the building
/// block references across threads, each with the stamp of its block
/// (`code-library.md` "Common Library across threads"). `deltas` is not
/// empty: a block that references no delta merges nothing.
pub fn merge_code_registry_deltas(
    parent: &CodeRegistryState,
    deltas: &[(CodeRegistryDelta<'_>, CodeRegistryStamp)],
    config: &ConfigSnapshot,
) -> Result<CodeRegistryWritePlan, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.merge_code_registry_deltas";
    record_boundary(FUNCTION, None);
    let result = (|| {
        if parent.0.config_hash != config.config_hash {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        for (delta, _) in deltas {
            borrow_code_registry_delta(delta, config)?;
        }
        let mut keys = Vec::new();
        for update in deltas.iter().flat_map(|(delta, _)| &delta.updates) {
            keys.extend(merged_registry_key(update));
            keys.extend(stamp_key(update));
            // A first publication removes the ABI index of the default
            // selection of the record that it replaces: a default of the
            // parent, of a create or of an owner update.
            let mut defaults = Vec::new();
            match update {
                CodeRegistryUpdate::PackageCreate(value) => {
                    let key = RegistryKey { map_id: PACKAGE_MAP_ID, logical_key: value.package_id };
                    if let Some(record) = parent.0.records.get(&encode_registry_key(key)) {
                        let at = record
                            .len()
                            .checked_sub(32)
                            .ok_or(CodeRegistryError::CorruptRegistry)?;
                        defaults.push(read_array::<32>(record, at)?);
                    }
                    defaults.push(value.default_selected_code_id);
                }
                CodeRegistryUpdate::PackageSetDefault(value) => {
                    defaults.push(value.default_selected_code_id);
                }
                _ => {}
            }
            for logical_key in defaults {
                keys.push(RegistryKey { map_id: ABI_MAP_ID, logical_key });
                keys.push(RegistryKey { map_id: ABI_STAMP_MAP_ID, logical_key });
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let request = CodeRegistryReadRequest {
            previous_root: parent.0.tree.root(),
            config_hash: config.config_hash,
            keys: &keys,
        };
        let batch = read_code_registry_state(parent, &request)?;
        let snapshot = validate_code_registry_read(&request, &batch)?;
        write_code_registry(&merge_code_registry_deltas_inner(deltas, &snapshot)?)
    })();
    record_result(FUNCTION, &result, None);
    result
}

pub(super) fn prepare_registry_state(
    plan: &mut CodeRegistryUpdatePlan<'_>,
    parent: Option<&CodeRegistryState>,
) -> Result<(), CodeRegistryError> {
    if let Some(parent) = parent {
        if plan.registry_updates.is_empty() {
            plan.root_after = parent.0.tree.root();
            plan.retained_state = Some(parent.clone());
            return Ok(());
        }
        let keys =
            plan.registry_updates.iter().map(|u| encode_registry_key(u.key)).collect::<Vec<_>>();
        let tree = parent
            .0
            .tree
            .apply_indexed(keys.len(), |index| MultiMapUpdate {
                key: &keys[index],
                value: plan.registry_updates[index].next_value.as_deref().map(Vec::as_slice),
            })
            .map_err(|_| CodeRegistryError::RootMismatch)?;
        let mut records = parent.0.records.clone();
        for (key, update) in keys.into_iter().zip(&plan.registry_updates) {
            match &update.next_value {
                Some(value) => records.insert(key, value.clone()),
                None => records.remove(&key),
            };
        }
        plan.root_after = tree.root();
        plan.retained_state = Some(CodeRegistryState(Arc::new(RegistryState {
            config_hash: parent.0.config_hash,
            tree,
            records,
        })));
    } else {
        plan.root_after = compute_registry_root(plan)?;
    }
    Ok(())
}

pub(super) fn recovered_state(
    config_hash: [u8; 32],
    tree: CompactMultiMapSnapshot,
    records: &[(RegistryKey, &[u8])],
) -> CodeRegistryState {
    CodeRegistryState(Arc::new(RegistryState {
        config_hash,
        tree,
        records: records
            .iter()
            .map(|(key, value)| (encode_registry_key(*key), Arc::new(value.to_vec())))
            .collect(),
    }))
}

pub(super) fn archive_proof(
    state: &CodeRegistryState,
    keys: impl Iterator<Item = RegistryKey>,
) -> Result<avm_canonical::MultiMapProof, CodeRegistryError> {
    let keys = keys.map(encode_registry_key).collect::<Vec<_>>();
    let borrowed = keys.iter().map(|key| key.as_slice()).collect::<Vec<_>>();
    state
        .0
        .tree
        .archive_proof(&borrowed, |key| {
            let key: &[u8; 33] = key.try_into().ok()?;
            state.0.records.get(key).map(|value| value.as_slice())
        })
        .map_err(|_| CodeRegistryError::CorruptRegistry)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::state_test_oracle as oracle;

    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    struct Work {
        canonical_calls: u64,
        hashes: u64,
        root_boundaries: u64,
    }

    std::thread_local! {
        static CAPTURE: Cell<bool> = const { Cell::new(false) };
        static WORK: Cell<Work> = const { Cell::new(Work { canonical_calls: 0, hashes: 0, root_boundaries: 0 }) };
    }

    struct CaptureSink;
    static SINK: CaptureSink = CaptureSink;

    impl avm_canonical::DiagSink for CaptureSink {
        fn enabled(&self, target: &'static str, _: &'static str) -> bool {
            target == "avm.canonical" && CAPTURE.get()
        }

        fn record(&self, record: &avm_canonical::DiagRecord<'_>) {
            WORK.set(Work {
                canonical_calls: WORK.get().canonical_calls
                    + u64::from(record.counter_id.is_none()),
                hashes: WORK.get().hashes
                    + if record.counter_id == Some("avm.hash.operation_count") {
                        record.counter_value.unwrap()
                    } else {
                        0
                    },
                ..WORK.get()
            });
        }
    }

    impl avm_types::DiagSink for CaptureSink {
        fn enabled(&self, target: &'static str, function: &'static str) -> bool {
            target == "avm.code_registry"
                && function == "avm-code-registry.code_registry_state_root"
                && CAPTURE.get()
        }

        fn record(&self, _: &avm_types::DiagRecord<'_>) {
            WORK.set(Work { root_boundaries: WORK.get().root_boundaries + 1, ..WORK.get() });
        }
    }

    fn measure<T>(f: impl FnOnce() -> T) -> (T, Work) {
        WORK.set(Work::default());
        CAPTURE.set(true);
        let result = f();
        CAPTURE.set(false);
        (result, WORK.get())
    }

    #[test]
    fn cold_code_refs_retain_a_committed_zero_live_blob() {
        let schema = avm_config::fixtures::active_event_schema_profile();
        let config = avm_config::snapshot(
            avm_config::fixtures::valid_core_profile_minimal(),
            schema.clone(),
            schema.schema_hash,
        )
        .unwrap();
        let wasm = wat::parse_str("(module)").unwrap();
        let abi = include_str!("../../avm-test-harness/tests/fixtures/e2e/deploy-upgrade-and-code-lifecycle/contract-v1.acab.hex")
            .split_whitespace().collect::<String>();
        let abi = (0..abi.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&abi[at..at + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let mut expected = oracle::publication_oracle(&wasm, &abi, config.config_hash, false);
        // Independently model the latest metadata after its only account leaves.
        for (key, value) in &mut expected.rooted_entries {
            if matches!(key[0], SELECTION_USAGE_MAP_ID | BLOB_USAGE_MAP_ID) {
                value[32..].copy_from_slice(&0_u64.to_le_bytes());
            }
        }
        let entries = expected
            .rooted_entries
            .iter()
            .map(|(key, value)| MultiMapEntry { key, value })
            .collect::<Vec<_>>();
        let tree = CompactMultiMapSnapshot::new(&entries, CODE_REGISTRY_KEY_LEN).unwrap();
        let records = expected
            .rooted_entries
            .iter()
            .map(|(key, value)| {
                (
                    RegistryKey { map_id: key[0], logical_key: key[1..].try_into().unwrap() },
                    value.as_slice(),
                )
            })
            .collect::<Vec<_>>();
        let state = recovered_state(config.config_hash, tree, &records);
        let hash = oracle::raw_hash(&wasm);
        let usage =
            expected.rooted_entries.iter().find(|(key, _)| key[0] == BLOB_USAGE_MAP_ID).unwrap();
        assert_eq!(&usage.1[32..], &0_u64.to_le_bytes(), "retired selection has no active account");
        let root = code_registry_state_root(&state);
        let refs = code_registry_state_code_refs(&state).unwrap();
        assert_eq!(refs, (vec![expected.selected_code_id], vec![hash]));
        assert_eq!(code_registry_state_code_refs(&state.clone()).unwrap(), refs);
        assert_eq!(code_registry_state_root(&state), root);
        let empty = new_code_registry_state(config.config_hash).unwrap();
        assert_eq!(code_registry_state_code_refs(&empty).unwrap(), (vec![], vec![]));
    }

    #[test]
    fn public_handoff_has_zero_tree_work_and_sparse_updates_stay_path_bounded() {
        assert!(avm_canonical::set_diag_sink(&SINK));
        assert!(avm_types::set_diag_sink(&SINK));
        let schema = avm_config::fixtures::active_event_schema_profile();
        let config = avm_config::snapshot(
            avm_config::fixtures::valid_core_profile_minimal(),
            schema.clone(),
            schema.schema_hash,
        )
        .unwrap();
        let wasm = wat::parse_bytes(include_bytes!("../../avm-test-harness/tests/fixtures/e2e/deploy-upgrade-and-code-lifecycle/contract-v1.wat")).unwrap();
        let abi = include_str!("../../avm-test-harness/tests/fixtures/e2e/deploy-upgrade-and-code-lifecycle/contract-v1.acab.hex")
            .split_whitespace().collect::<String>().as_bytes().as_chunks::<2>().0.iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect::<Vec<_>>();
        let expected = oracle::publication_oracle(&wasm, &abi, config.config_hash, false);
        let parent = new_code_registry_state(config.config_hash).unwrap();
        let keys = expected
            .requested_keys
            .iter()
            .map(|(map_id, logical_key)| RegistryKey { map_id: *map_id, logical_key: *logical_key })
            .collect::<Vec<_>>();
        let request = CodeRegistryReadRequest {
            previous_root: expected.previous_root,
            config_hash: config.config_hash,
            keys: &keys,
        };
        let batch = read_code_registry_state(&parent, &request).unwrap();
        let snapshot = validate_code_registry_read(&request, &batch).unwrap();
        let hashes = [oracle::raw_hash(&wasm)];
        let blobs = CodeBlobReadBatch::from(vec![(hashes[0], wasm.to_vec())]);
        let verified =
            validate_code_blob_read(&CodeBlobReadRequest { code_hashes: &hashes }, &blobs).unwrap();
        let delta = parse_code_registry_delta(
            &expected.delta_bytes,
            oracle::PUBLICATION_UPDATE_COUNT,
            &config,
        )
        .unwrap();
        let plan =
            apply_code_registry_delta(&delta, &snapshot, &verified, ZERO_STAMP, &config).unwrap();
        let writes = write_code_registry(&plan).unwrap();
        let (next, work) = measure(|| apply_code_registry_state(&parent, &writes).unwrap());
        assert_eq!(work, Work::default(), "handoff must do no tree/hash work");
        assert!(Arc::ptr_eq(&next.0, &writes.retained_state.as_ref().unwrap().0));
        let (root, work) = measure(|| code_registry_state_root(&next));
        assert_eq!(root, expected.expected_root);
        assert_eq!(work, Work { root_boundaries: 1, ..Work::default() });
        assert_eq!(code_registry_state_root(&next), root);
        assert_eq!(WORK.get(), work, "disabled diagnostics must not capture");
        let (_, work) = measure(|| {
            let _ = new_code_registry_state(config.config_hash).unwrap();
        });
        assert_eq!(work.root_boundaries, 0, "filter must exclude other public boundaries");
        assert!(work.canonical_calls > 0 && work.hashes > 0, "counter positive control");

        // Structural work gate, not a throughput claim or a load-bearing corpus.
        for count in [2_u32, 64, 4096] {
            let entries = (0..count)
                .map(|i| {
                    let mut id = [0; 32];
                    id[28..].copy_from_slice(&i.to_be_bytes());
                    (RegistryKey { map_id: 3, logical_key: id }, encode_usage_record(id, 1))
                })
                .collect::<Vec<_>>();
            let encoded =
                entries.iter().map(|(key, _)| encode_registry_key(*key)).collect::<Vec<_>>();
            let leaves = encoded
                .iter()
                .zip(&entries)
                .map(|(key, (_, value))| MultiMapEntry { key, value })
                .collect::<Vec<_>>();
            let tree = CompactMultiMapSnapshot::new(&leaves, CODE_REGISTRY_KEY_LEN).unwrap();
            let records =
                entries.iter().map(|(key, value)| (*key, value.as_slice())).collect::<Vec<_>>();
            let parent = recovered_state(config.config_hash, tree, &records);
            let key = entries[0].0;
            let request = CodeRegistryReadRequest {
                previous_root: parent.0.tree.root(),
                config_hash: config.config_hash,
                keys: &[key],
            };
            let batch = read_code_registry_state(&parent, &request).unwrap();
            let snapshot = validate_code_registry_read(&request, &batch).unwrap();
            let mut sparse = CodeRegistryUpdatePlan {
                previous_root: request.previous_root,
                config_hash: request.config_hash,
                delta_bytes: Vec::new(),
                delta_digest: [0; 32],
                plan_digest: [0; 32],
                root_after: [0; 32],
                registry_updates: vec![RegistryLeafUpdate {
                    key,
                    expected_value: Some(entries[0].1.clone()),
                    next_value: Some(Arc::new(encode_usage_record(key.logical_key, 2))),
                }],
                code_blob_writes: Vec::new(),
                abi_blob_writes: Vec::new(),
                node_source: snapshot.node_source,
                retained_state: None,
            };
            let (_, work) = measure(|| prepare_registry_state(&mut sparse, Some(&parent)).unwrap());
            assert_eq!(work.canonical_calls, 1);
            assert!(
                work.hashes > 0 && work.hashes <= 512,
                "one touched 33-byte path, not a full rebuild: {count} records, {work:?}"
            );
            assert!(Arc::ptr_eq(
                parent.0.records.get(&encoded[1]).unwrap(),
                sparse.retained_state.as_ref().unwrap().0.records.get(&encoded[1]).unwrap()
            ));
        }
    }

    #[test]
    fn state_delta_projection_keeps_owner_roots_digests_and_parent() {
        let schema = avm_config::fixtures::active_event_schema_profile();
        let config = avm_config::snapshot(
            avm_config::fixtures::valid_core_profile_minimal(),
            schema.clone(),
            schema.schema_hash,
        )
        .unwrap();
        let wasm = wat::parse_bytes(include_bytes!("../../avm-test-harness/tests/fixtures/e2e/deploy-upgrade-and-code-lifecycle/contract-v1.wat")).unwrap();
        let next_wasm = wat::parse_bytes(include_bytes!("../../avm-test-harness/tests/fixtures/e2e/deploy-upgrade-and-code-lifecycle/contract-v2.wat")).unwrap();
        let abi = include_str!("../../avm-test-harness/tests/fixtures/e2e/deploy-upgrade-and-code-lifecycle/contract-v1.acab.hex")
            .split_whitespace().collect::<String>().as_bytes().as_chunks::<2>().0.iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect::<Vec<_>>();
        let expected = oracle::publication_oracle(&wasm, &abi, config.config_hash, false);
        let parent = new_code_registry_state(config.config_hash).unwrap();
        let delta = parse_code_registry_delta(
            &expected.delta_bytes,
            oracle::PUBLICATION_UPDATE_COUNT,
            &config,
        )
        .unwrap();
        DELTA_PARSE_CALLS.set(0);
        let writes = plan_code_registry_state_delta(&parent, &delta, ZERO_STAMP, &config).unwrap();
        assert_eq!(DELTA_PARSE_CALLS.get(), 0, "projection must reuse the parsed delta");
        assert_eq!(writes.previous_root(), expected.previous_root);
        assert_eq!(writes.root_after(), expected.expected_root);
        assert_eq!(writes.delta_digest(), expected.delta_digest);
        assert_eq!(writes.plan_digest(), expected.plan_digest);
        assert_eq!(code_registry_state_root(&parent), expected.previous_root);
        assert_eq!(
            plan_code_registry_state_delta(&parent, &delta, ZERO_STAMP, &config).unwrap(),
            writes
        );
        let next = apply_code_registry_state(&parent, &writes).unwrap();
        let expected_second = oracle::existing_package_publication_oracle(
            &expected.rooted_entries,
            expected.package_id,
            &next_wasm,
            &abi,
            config.config_hash,
        );
        let second_delta = parse_code_registry_delta(
            &expected_second.delta_bytes,
            expected_second.update_count,
            &config,
        )
        .unwrap();
        let second =
            plan_code_registry_state_delta(&next, &second_delta, ZERO_STAMP, &config).unwrap();
        assert_eq!(second.previous_root(), expected.expected_root);
        assert_eq!(second.root_after(), expected_second.expected_root);
        assert_eq!(second.plan_digest(), expected_second.plan_digest);
        assert_eq!(code_registry_state_root(&next), expected.expected_root);
        assert!(
            plan_code_registry_state_delta(&parent, &second_delta, ZERO_STAMP, &config).is_err()
        );
        assert!(plan_code_registry_state_delta(&next, &delta, ZERO_STAMP, &config).is_err());

        let usage_delta = |selection_change: i64, blob_change: i64| {
            let mut bytes = 2_u32.to_le_bytes().to_vec();
            for (tag, key, change) in [
                (5, expected.selected_code_id, selection_change),
                (6, oracle::raw_hash(&wasm), blob_change),
            ] {
                bytes.push(tag);
                bytes.extend_from_slice(&key);
                bytes.extend_from_slice(&16_u32.to_le_bytes());
                bytes.extend_from_slice(&change.to_le_bytes());
                bytes.extend_from_slice(&0_i64.to_le_bytes());
            }
            bytes
        };
        let usage_bytes = usage_delta(1, 1);
        let usage = parse_code_registry_delta(&usage_bytes, 2, &config).unwrap();
        let usage_plan =
            plan_code_registry_state_delta(&next, &usage, ZERO_STAMP, &config).unwrap();
        let mut expected_usage = expected.rooted_entries.clone();
        for (key, value) in &mut expected_usage {
            if key[0] == 3 || key[0] == 4 {
                value[32..40].copy_from_slice(&2_u64.to_le_bytes());
            }
        }
        assert_eq!(usage_plan.root_after(), oracle::registry_state(&expected_usage).0);
        for (selection_change, blob_change, error) in [
            (1, 2, CodeRegistryError::CorruptRegistry),
            (-2, -2, CodeRegistryError::RefcountUnderflow),
        ] {
            let bytes = usage_delta(selection_change, blob_change);
            let delta = parse_code_registry_delta(&bytes, 2, &config).unwrap();
            assert_eq!(
                plan_code_registry_state_delta(&next, &delta, ZERO_STAMP, &config),
                Err(error)
            );
        }
        assert_eq!(code_registry_state_root(&next), expected.expected_root);

        let wrong_parent = new_code_registry_state([0x72; 32]).unwrap();
        assert_eq!(
            plan_code_registry_state_delta(&wrong_parent, &delta, ZERO_STAMP, &config),
            Err(CodeRegistryError::CorruptRegistry)
        );
        let mut changed_limits = config.clone();
        changed_limits.config.code_admission.max_code_size = 1;
        assert_eq!(
            plan_code_registry_state_delta(&parent, &delta, ZERO_STAMP, &changed_limits),
            Err(CodeRegistryError::InvalidDeltaEncoding)
        );
        let mut bad_content = expected.delta_bytes.clone();
        *bad_content.last_mut().unwrap() ^= 1;
        let bad_delta =
            parse_code_registry_delta(&bad_content, oracle::PUBLICATION_UPDATE_COUNT, &config)
                .unwrap();
        assert_eq!(
            plan_code_registry_state_delta(&parent, &bad_delta, ZERO_STAMP, &config),
            Err(CodeRegistryError::ContentHashMismatch)
        );
        assert_eq!(code_registry_state_root(&parent), expected.previous_root);
    }

    #[test]
    fn unchanged_records_and_retention_share_the_existing_allocations() {
        let parent = new_code_registry_state([7; 32]).unwrap();
        let records = [
            (RegistryKey { map_id: 3, logical_key: [1; 32] }, &[1_u8; 40][..]),
            (RegistryKey { map_id: 4, logical_key: [2; 32] }, &[2_u8; 40][..]),
        ];
        let keys = records.iter().map(|(key, _)| encode_registry_key(*key)).collect::<Vec<_>>();
        let entries = keys
            .iter()
            .zip(records)
            .map(|(key, (_, value))| MultiMapEntry { key, value })
            .collect::<Vec<_>>();
        let tree = CompactMultiMapSnapshot::new(&entries, CODE_REGISTRY_KEY_LEN).unwrap();
        let parent = recovered_state(parent.0.config_hash, tree, &records);
        let request = CodeRegistryReadRequest {
            previous_root: parent.0.tree.root(),
            config_hash: parent.0.config_hash,
            keys: &[records[0].0],
        };
        let batch = read_code_registry_state(&parent, &request).unwrap();
        let snapshot = validate_code_registry_read(&request, &batch).unwrap();
        let mut plan = CodeRegistryUpdatePlan {
            previous_root: request.previous_root,
            config_hash: request.config_hash,
            delta_bytes: Vec::new(),
            delta_digest: [0; 32],
            plan_digest: [0; 32],
            root_after: [0; 32],
            registry_updates: vec![RegistryLeafUpdate {
                key: records[0].0,
                expected_value: Some(records[0].1.to_vec()),
                next_value: Some(Arc::new(vec![3; 40])),
            }],
            code_blob_writes: Vec::new(),
            abi_blob_writes: Vec::new(),
            node_source: snapshot.node_source,
            retained_state: None,
        };
        prepare_registry_state(&mut plan, Some(&parent)).unwrap();
        let next = plan.retained_state.as_ref().unwrap();
        assert!(Arc::ptr_eq(
            parent.0.records.get(&keys[1]).unwrap(),
            next.0.records.get(&keys[1]).unwrap()
        ));
        assert!(Arc::ptr_eq(
            plan.registry_updates[0].next_value.as_ref().unwrap(),
            next.0.records.get(&keys[0]).unwrap()
        ));
        assert_eq!(parent.0.records.get(&keys[0]).unwrap().as_slice(), records[0].1);
        assert!(Arc::ptr_eq(&parent.0, &retain_code_registry_state(&snapshot).unwrap().0));
    }
}
