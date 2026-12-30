use avm_types::FlushResult;

use super::*;

/// Immutable archive handoff. Only validated update plans can create it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodeRegistryWritePlan {
    previous_root: [u8; 32],
    config_hash: [u8; 32],
    delta_digest: [u8; 32],
    plan_digest: [u8; 32],
    root_after: [u8; 32],
    registry_updates: Vec<RegistryLeafUpdate>,
    code_blob_writes: Vec<CodeBlobWrite>,
    abi_blob_writes: Vec<AbiBlobWrite>,
    pub(super) retained_state: Option<CodeRegistryState>,
}

impl CodeRegistryWritePlan {
    pub fn previous_root(&self) -> [u8; 32] {
        self.previous_root
    }

    pub fn config_hash(&self) -> [u8; 32] {
        self.config_hash
    }

    pub fn delta_digest(&self) -> [u8; 32] {
        self.delta_digest
    }

    pub fn plan_digest(&self) -> [u8; 32] {
        self.plan_digest
    }

    pub fn root_after(&self) -> [u8; 32] {
        self.root_after
    }

    /// Each rooted write: its key, expected value and next value; a `None`
    /// next value removes the record.
    pub fn rooted_writes(
        &self,
    ) -> impl ExactSizeIterator<Item = (RegistryKey, Option<&[u8]>, Option<&[u8]>)> {
        self.registry_updates.iter().map(|update| {
            (
                update.key,
                update.expected_value.as_deref(),
                update.next_value.as_deref().map(Vec::as_slice),
            )
        })
    }

    pub fn code_writes(&self) -> impl ExactSizeIterator<Item = (CodeHash, &[u8])> {
        self.code_blob_writes.iter().map(|write| (write.code_hash, write.wasm_bytes.as_slice()))
    }

    pub fn abi_writes(&self) -> impl ExactSizeIterator<Item = ([u8; 32], &[u8])> {
        self.abi_blob_writes.iter().map(|write| (write.abi_hash, write.abi_bytes.as_slice()))
    }

    /// Archive only: disclose changed paths of the already computed RAM version.
    pub fn archive_proof(&self) -> Result<avm_canonical::MultiMapProof, CodeRegistryError> {
        let state = self.retained_state.as_ref().ok_or(CodeRegistryError::MissingRecord)?;
        state::archive_proof(state, self.registry_updates.iter().map(|update| update.key))
    }
}

pub trait CodeRegistryStoragePort {
    fn read_code_registry(
        &self,
        request: &CodeRegistryReadRequest<'_>,
    ) -> Result<CodeRegistryStorageBatch<'_>, CodeRegistryError>;

    fn read_code_blobs(
        &self,
        request: &CodeBlobReadRequest<'_>,
    ) -> Result<CodeBlobReadBatch<'_>, CodeRegistryError>;

    fn flush_code_registry(
        &self,
        plan: &CodeRegistryWritePlan,
    ) -> Result<FlushResult, CodeRegistryError>;
}

pub fn write_code_registry(
    plan: &CodeRegistryUpdatePlan<'_>,
) -> Result<CodeRegistryWritePlan, CodeRegistryError> {
    const FUNCTION: &str = "avm-code-registry.write_code_registry";
    record_boundary(FUNCTION, None);
    let result = commit_code_registry_inner(plan).map(|root_after| CodeRegistryWritePlan {
        previous_root: plan.previous_root,
        config_hash: plan.config_hash,
        delta_digest: plan.delta_digest,
        plan_digest: plan.plan_digest,
        root_after,
        registry_updates: plan.registry_updates.clone(),
        code_blob_writes: plan.code_blob_writes.clone(),
        abi_blob_writes: plan.abi_blob_writes.clone(),
        retained_state: plan.retained_state.clone(),
    });
    record_result(FUNCTION, &result, None);
    result
}
