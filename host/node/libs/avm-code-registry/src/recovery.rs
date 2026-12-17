use std::collections::BTreeSet;

use super::*;

/// Raw recovery input. Neither its root nor its content is trusted before recomputation.
pub struct CodeRegistryRecoveryStream<'a> {
    registry: CodeRegistryStorageBatch<'a>,
    code: CodeBlobs<'a>,
    abi: CodeBlobs<'a>,
}

impl<'a> From<(CodeRegistryStorageBatch<'a>, CodeBlobReadBatch<'a>, Vec<([u8; 32], Vec<u8>)>)>
    for CodeRegistryRecoveryStream<'a>
{
    fn from(
        (registry, code, abi): (
            CodeRegistryStorageBatch<'a>,
            CodeBlobReadBatch<'a>,
            Vec<([u8; 32], Vec<u8>)>,
        ),
    ) -> Self {
        Self { registry, code: code.blobs, abi: CodeBlobs::Owned(abi) }
    }
}

pub fn recompute_code_registry_snapshot<'a>(
    stream: &'a CodeRegistryRecoveryStream<'_>,
    config: &ConfigSnapshot,
) -> Result<CodeRegistrySnapshot<'a>, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.recompute_code_registry_snapshot";
    record_boundary(FUNCTION, None);
    let result = recover(stream, config);
    record_result(FUNCTION, &result, None);
    result
}

fn recover<'a>(
    stream: &'a CodeRegistryRecoveryStream<'_>,
    config: &ConfigSnapshot,
) -> Result<CodeRegistrySnapshot<'a>, CodeRegistryError> {
    let request = CodeRegistryReadRequest {
        previous_root: stream.registry.previous_root,
        config_hash: config.config_hash,
        keys: &stream.registry.requested_keys,
    };
    let mut snapshot = validate_code_registry_read_inner(&request, &stream.registry)?;
    snapshot.retained_state = Some(validate_recovery_records(&snapshot, stream, config)?);
    Ok(snapshot)
}

fn validate_recovery_records(
    snapshot: &CodeRegistrySnapshot<'_>,
    stream: &CodeRegistryRecoveryStream<'_>,
    config: &ConfigSnapshot,
) -> Result<CodeRegistryState, CodeRegistryError> {
    // A valid sparse read is insufficient for recovery. Rebuild from exactly the
    // disclosed leaves, so an omitted key cannot hide behind an opaque subtree.
    let records = snapshot
        .requested_keys
        .iter()
        .map(|key| {
            verified_registry_value(snapshot, *key)?
                .map(|value| (*key, value))
                .ok_or(CodeRegistryError::MissingRecord)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let keys = records.iter().map(|(key, _)| encode_registry_key(*key)).collect::<Vec<_>>();
    let entries = keys
        .iter()
        .zip(&records)
        .map(|(key, (_, value))| MultiMapEntry { key, value })
        .collect::<Vec<_>>();
    let tree = avm_canonical::CompactMultiMapSnapshot::new(&entries, CODE_REGISTRY_KEY_LEN)
        .map_err(|_| CodeRegistryError::CorruptRegistry)?;
    if tree.root() != snapshot.previous_root {
        return Err(CodeRegistryError::RootMismatch);
    }
    drop(entries);
    drop(keys);

    let get = |map_id, logical_key| {
        let key = RegistryKey { map_id, logical_key };
        records
            .binary_search_by_key(&key, |(key, _)| *key)
            .map(|index| records[index].1)
            .map_err(|_| CodeRegistryError::MissingRecord)
    };
    let mut selection_counts = BTreeMap::<CodeHash, u64>::new();
    let mut blob_counts = BTreeMap::new();
    let mut abi_hashes = BTreeSet::new();
    for (key, record) in &records {
        if read_array::<32>(record, 0)? != key.logical_key {
            return Err(CodeRegistryError::CorruptRegistry);
        }
        match key.map_id {
            PACKAGE_MAP_ID => {
                validate_package_record(key.logical_key, record)?;
                let first_code = read_array::<32>(record, 32)?;
                if hash_domain(HashDomain::CodePackage, &first_code) != key.logical_key {
                    return Err(CodeRegistryError::InvalidPreimage);
                }
                let default = read_array::<32>(record, record.len() - 32)?;
                if read_array::<32>(get(SELECTION_MAP_ID, default)?, 32)? != key.logical_key {
                    return Err(CodeRegistryError::CorruptRegistry);
                }
            }
            SELECTION_MAP_ID => {
                if record.len() < 195 {
                    return Err(CodeRegistryError::CorruptRegistry);
                }
                let package_id = read_array::<32>(record, 32)?;
                let code_hash = read_array::<32>(record, 64)?;
                let descriptor_hash = read_array::<32>(record, 96)?;
                let (descriptor, _) = validate_selection_record_binding(
                    key.logical_key,
                    package_id,
                    code_hash,
                    descriptor_hash,
                    record,
                )?;
                validate_descriptor_limits(&descriptor, &config.config)?;
                get(PACKAGE_MAP_ID, package_id)?;
                // A selection needs no ABI index: that of a publication that is
                // not accepted does not enter the common Library
                // (`code-library.md` "Common Library across threads").
                let usage = get(SELECTION_USAGE_MAP_ID, key.logical_key)?;
                let count = read_usage(usage)?;
                let aggregate = selection_counts.entry(code_hash).or_default();
                *aggregate =
                    aggregate.checked_add(count).ok_or(CodeRegistryError::RefcountOverflow)?;
            }
            SELECTION_USAGE_MAP_ID => {
                read_usage(record)?;
                get(SELECTION_MAP_ID, key.logical_key)?;
            }
            BLOB_USAGE_MAP_ID => {
                blob_counts.insert(key.logical_key, read_usage(record)?);
            }
            ABI_MAP_ID => {
                require_exact_len(record, 64)?;
                get(SELECTION_MAP_ID, key.logical_key)?;
                abi_hashes.insert(read_array::<32>(record, 32)?);
            }
            // A stamp entry needs the record that it stamps and a nonzero
            // `block_seq_no` (`code-library.md`, `CodeRegistryStampRecord`).
            PACKAGE_DEFAULT_STAMP_MAP_ID | PACKAGE_CREATE_STAMP_MAP_ID => {
                read_stamp(Some(record))?;
                get(PACKAGE_MAP_ID, key.logical_key)?;
            }
            SELECTION_DEPRECATION_STAMP_MAP_ID => {
                read_stamp(Some(record))?;
                get(SELECTION_MAP_ID, key.logical_key)?;
            }
            ABI_STAMP_MAP_ID => {
                read_stamp(Some(record))?;
                get(ABI_MAP_ID, key.logical_key)?;
            }
            _ => return Err(CodeRegistryError::UnexpectedRecord),
        }
    }
    if blob_counts != selection_counts {
        return Err(CodeRegistryError::CorruptRegistry);
    }
    validate_blob_order(&stream.code)?;
    validate_blob_order(&stream.abi)?;
    for (hash, count) in &blob_counts {
        if *count > 0 && stream.code.lookup(*hash).is_none() {
            return Err(CodeRegistryError::CodeBytesUnavailable);
        }
    }
    for index in 0..stream.code.len() {
        let (hash, bytes) = stream.code.get(index).ok_or(CodeRegistryError::MissingRecord)?;
        if !blob_counts.contains_key(hash) {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
        if blake3_digest(bytes) != *hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
    }
    for hash in &abi_hashes {
        if stream.abi.lookup(*hash).is_none() {
            return Err(CodeRegistryError::MissingRecord);
        }
    }
    for index in 0..stream.abi.len() {
        let (hash, bytes) = stream.abi.get(index).ok_or(CodeRegistryError::MissingRecord)?;
        if !abi_hashes.contains(hash) {
            return Err(CodeRegistryError::UnexpectedRecord);
        }
        if hash_domain(HashDomain::Abi, bytes) != *hash {
            return Err(CodeRegistryError::ContentHashMismatch);
        }
    }
    Ok(state::recovered_state(config.config_hash, tree, &records))
}

fn read_usage(bytes: &[u8]) -> Result<u64, CodeRegistryError> {
    require_exact_len(bytes, 40)?;
    Ok(u64::from_le_bytes(read_array(bytes, 32)?))
}

fn validate_blob_order(blobs: &CodeBlobs<'_>) -> Result<(), CodeRegistryError> {
    let mut previous: Option<&CodeHash> = None;
    for index in 0..blobs.len() {
        let (hash, _) = blobs.get(index).ok_or(CodeRegistryError::MissingRecord)?;
        match previous.map(|old| old.cmp(hash)) {
            Some(Ordering::Equal) => return Err(CodeRegistryError::DuplicateUpdate),
            Some(Ordering::Greater) => return Err(CodeRegistryError::UnsortedUpdate),
            _ => previous = Some(hash),
        }
    }
    Ok(())
}
