//! Experimental cold snapshot manifest. Structural validity is not activation authority.

use avm_types::ThreadId;

use crate::read_array;
use crate::read_u32;
use crate::read_u64;
use crate::record_result;
use crate::AvmBlockError;
use crate::AvmSnapshotStateCommitment;
use crate::StateCheckpointCommitRecord;
use crate::StateCheckpointRevealRecord;

const MAGIC: &[u8; 8] = b"AVMCUT01";
const HEADER_LEN: usize = 120;
const MEMBER_LEN: usize = 316;
const INVALID: AvmBlockError = AvmBlockError::InvalidStateCheckpointRecord;

/// One file in a node-selected cut; file validation belongs to the snapshot owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvmSnapshotCutMemberV1 {
    pub thread_id: ThreadId,
    pub block_id: [u8; 32],
    pub block_seq_no: u64,
    pub block_height: u64,
    pub avm_present: bool,
    pub phase_flags: u8,
    pub config_hash: [u8; 32],
    pub routing_view_id: [u8; 32],
    pub account_state_root: [u8; 32],
    pub code_registry_root: [u8; 32],
    pub internal_event_ring_root: [u8; 32],
    pub queue_checkpoint_id: [u8; 32],
    pub snapshot_bytes: u64,
    pub snapshot_hash: [u8; 32],
}

/// Immutable structural projection, not evidence of file correctness or finality.
#[derive(Debug)]
pub struct AvmSnapshotCutManifestV1<'a> {
    bytes: &'a [u8],
    members: Vec<AvmSnapshotCutMemberV1>,
    commit: StateCheckpointCommitRecord,
}

impl AvmSnapshotCutManifestV1<'_> {
    pub fn canonical_bytes(&self) -> &[u8] {
        self.bytes
    }

    pub fn members(&self) -> &[AvmSnapshotCutMemberV1] {
        &self.members
    }

    pub fn commit_record(&self) -> StateCheckpointCommitRecord {
        self.commit
    }

    /// Bind record bytes, not file correctness, signer context or reveal finality.
    pub fn bind_checkpoint_records(
        &self,
        commit: &StateCheckpointCommitRecord,
        reveal: &StateCheckpointRevealRecord,
    ) -> Result<(), AvmBlockError> {
        let result = (|| {
            if *commit != self.commit
                || reveal.record_kind != 1
                || reveal.checkpoint_block_id != commit.checkpoint_block_id
                || reveal.checkpoint_height != commit.checkpoint_height
                || reveal.snapshot_state_commitment != commit.snapshot_state_commitment
                || reveal.snapshot_manifest_hash != commit.snapshot_manifest_hash
            {
                return Err(INVALID);
            }
            let mut encoded = Vec::with_capacity(189);
            crate::wire::encode_checkpoint_commit(commit, &mut encoded);
            if reveal.commit_hash
                != avm_canonical::hash_domain(
                    avm_canonical::HashDomain::StateCheckpointCommit,
                    &encoded,
                )
            {
                return Err(INVALID);
            }
            Ok(())
        })();
        record_result("avm-block.bind_checkpoint_records", &result);
        result
    }
}

/// Encode once into reusable scratch and derive both cold commitments from it.
pub fn encode_snapshot_cut_manifest_v1(
    checkpoint_block_id: [u8; 32],
    checkpoint_height: u64,
    config_hash: [u8; 32],
    routing_view_id: [u8; 32],
    members: &[AvmSnapshotCutMemberV1],
    max_members: u32,
    scratch: &mut Vec<u8>,
) -> Result<StateCheckpointCommitRecord, AvmBlockError> {
    let result = (|| {
        let count = u32::try_from(members.len()).map_err(|_| INVALID)?;
        let length = encoded_len(count, max_members)?;
        let mut commit =
            header(checkpoint_block_id, checkpoint_height, config_hash, routing_view_id);
        commit.snapshot_chunk_count = u64::from(count);
        commit.snapshot_total_bytes = validate_members(members, &commit)?;
        scratch.try_reserve(length.saturating_sub(scratch.len())).map_err(|_| INVALID)?;
        scratch.clear();
        scratch.extend_from_slice(MAGIC);
        scratch.extend_from_slice(&1_u32.to_le_bytes());
        scratch.extend_from_slice(&checkpoint_block_id);
        scratch.extend_from_slice(&checkpoint_height.to_le_bytes());
        scratch.extend_from_slice(&config_hash);
        scratch.extend_from_slice(&routing_view_id);
        scratch.extend_from_slice(&count.to_le_bytes());
        for member in members {
            scratch.extend_from_slice(&member.thread_id);
            scratch.extend_from_slice(&member.block_id);
            scratch.extend_from_slice(&member.block_seq_no.to_le_bytes());
            scratch.extend_from_slice(&member.block_height.to_le_bytes());
            scratch.push(u8::from(member.avm_present));
            scratch.push(member.phase_flags);
            for hash in avm_hashes(member) {
                scratch.extend_from_slice(hash);
            }
            scratch.extend_from_slice(&member.snapshot_bytes.to_le_bytes());
            scratch.extend_from_slice(&member.snapshot_hash);
        }
        fill_commitments(&mut commit, scratch);
        Ok(commit)
    })();
    record_result("avm-block.encode_snapshot_cut_manifest_v1", &result);
    result
}

/// Check the complete fixed-width framing before allocating member projections.
pub fn parse_snapshot_cut_manifest_v1(
    bytes: &[u8],
    max_members: u32,
) -> Result<AvmSnapshotCutManifestV1<'_>, AvmBlockError> {
    let result = (|| {
        if bytes.get(..8) != Some(MAGIC.as_slice()) || read_u32(bytes, 8, INVALID)? != 1 {
            return Err(INVALID);
        }
        let count = read_u32(bytes, 116, INVALID)?;
        if encoded_len(count, max_members)? != bytes.len() {
            return Err(INVALID);
        }
        let mut commit = header(
            read_array(bytes, 12, INVALID)?,
            read_u64(bytes, 44, INVALID)?,
            read_array(bytes, 52, INVALID)?,
            read_array(bytes, 84, INVALID)?,
        );
        let mut members = Vec::new();
        members
            .try_reserve_exact(usize::try_from(count).map_err(|_| INVALID)?)
            .map_err(|_| INVALID)?;
        for raw in bytes[HEADER_LEN..].as_chunks::<MEMBER_LEN>().0.iter() {
            let avm_present = match raw[82] {
                0 => false,
                1 => true,
                _ => return Err(INVALID),
            };
            members.push(AvmSnapshotCutMemberV1 {
                thread_id: read_array(raw, 0, INVALID)?,
                block_id: read_array(raw, 34, INVALID)?,
                block_seq_no: read_u64(raw, 66, INVALID)?,
                block_height: read_u64(raw, 74, INVALID)?,
                avm_present,
                phase_flags: raw[83],
                config_hash: read_array(raw, 84, INVALID)?,
                routing_view_id: read_array(raw, 116, INVALID)?,
                account_state_root: read_array(raw, 148, INVALID)?,
                code_registry_root: read_array(raw, 180, INVALID)?,
                internal_event_ring_root: read_array(raw, 212, INVALID)?,
                queue_checkpoint_id: read_array(raw, 244, INVALID)?,
                snapshot_bytes: read_u64(raw, 276, INVALID)?,
                snapshot_hash: read_array(raw, 284, INVALID)?,
            });
        }
        commit.snapshot_chunk_count = u64::from(count);
        commit.snapshot_total_bytes = validate_members(&members, &commit)?;
        fill_commitments(&mut commit, bytes);
        Ok(AvmSnapshotCutManifestV1 { bytes, members, commit })
    })();
    record_result("avm-block.parse_snapshot_cut_manifest_v1", &result);
    result
}

fn header(
    checkpoint_block_id: [u8; 32],
    checkpoint_height: u64,
    config_hash: [u8; 32],
    routing_view_id: [u8; 32],
) -> StateCheckpointCommitRecord {
    StateCheckpointCommitRecord {
        record_kind: 0,
        checkpoint_block_id,
        checkpoint_height,
        snapshot_state_commitment: AvmSnapshotStateCommitment([0; 32]),
        snapshot_manifest_hash: [0; 32],
        state_format_version: 1,
        snapshot_total_bytes: 0,
        snapshot_chunk_count: 0,
        config_hash,
        routing_view_id,
    }
}

fn encoded_len(count: u32, max_members: u32) -> Result<usize, AvmBlockError> {
    if count == 0 || count > max_members {
        return Err(INVALID);
    }
    usize::try_from(count)
        .ok()
        .and_then(|count| count.checked_mul(MEMBER_LEN))
        .and_then(|length| HEADER_LEN.checked_add(length))
        .ok_or(INVALID)
}

fn avm_hashes(member: &AvmSnapshotCutMemberV1) -> [&[u8; 32]; 6] {
    [
        &member.config_hash,
        &member.routing_view_id,
        &member.account_state_root,
        &member.code_registry_root,
        &member.internal_event_ring_root,
        &member.queue_checkpoint_id,
    ]
}

fn validate_members(
    members: &[AvmSnapshotCutMemberV1],
    header: &StateCheckpointCommitRecord,
) -> Result<u64, AvmBlockError> {
    let mut previous_thread = None;
    let mut anchor_found = false;
    let mut total_bytes = 0_u64;
    for member in members {
        if previous_thread.is_some_and(|previous| previous >= member.thread_id)
            || member.phase_flags & !3 != 0
            || !member.avm_present && avm_hashes(member).iter().any(|hash| **hash != [0; 32])
        {
            return Err(INVALID);
        }
        previous_thread = Some(member.thread_id);
        total_bytes = total_bytes.checked_add(member.snapshot_bytes).ok_or(INVALID)?;
        if member.block_id == header.checkpoint_block_id {
            if anchor_found
                || !member.avm_present
                || member.block_height != header.checkpoint_height
                || member.config_hash != header.config_hash
                || member.routing_view_id != header.routing_view_id
            {
                return Err(INVALID);
            }
            anchor_found = true;
        }
    }
    if !anchor_found {
        return Err(INVALID);
    }
    Ok(total_bytes)
}

fn fill_commitments(commit: &mut StateCheckpointCommitRecord, bytes: &[u8]) {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"AVM_SNAPSHOT_MANIFEST_V1");
    hasher.update(bytes);
    commit.snapshot_manifest_hash = *hasher.finalize().as_bytes();
    hasher.reset();
    hasher.update(b"AVM_SNAPSHOT_STATE_V1");
    hasher.update(bytes);
    commit.snapshot_state_commitment = AvmSnapshotStateCommitment(*hasher.finalize().as_bytes());
}

#[cfg(test)]
#[path = "snapshot_cut_tests.rs"]
mod tests;
