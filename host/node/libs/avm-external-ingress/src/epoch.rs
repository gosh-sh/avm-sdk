//! Deterministic BM reward count aggregation over verified block sections.
//! The reward finalizer selects the source block set for each epoch.

use std::collections::BTreeMap;

use avm_types::ThreadId;

use super::record_simple_boundary;
use super::BmPaidIngressDelta;

const AGGREGATE_BM_EPOCH: &str = "avm-external-ingress.aggregate_bm_epoch";

/// One source block selected by the epoch finalizer, with its verified deltas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BmEpochBlock<'a> {
    pub source_thread_id: ThreadId,
    pub block_seq_no: u32,
    pub block_hash: [u8; 32],
    pub deltas: &'a [BmPaidIngressDelta],
}

impl BmEpochBlock<'_> {
    fn source_key(&self) -> (&ThreadId, u32, &[u8; 32]) {
        (&self.source_thread_id, self.block_seq_no, &self.block_hash)
    }
}

/// Eligible successful external execution counts in ascending BM id order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BmEpochSummary {
    pub totals: BTreeMap<[u8; 32], u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BmEpochAggregationError {
    DuplicateSourceBlock,
    InvalidBlockDeltas,
    BmDeltaOverflow,
}

/// Reduces the complete set of verified source blocks supplied for one epoch.
/// The caller selects the epoch boundary and resolves the source blocks.
pub fn aggregate_bm_epoch(
    blocks: &[BmEpochBlock<'_>],
) -> Result<BmEpochSummary, BmEpochAggregationError> {
    let result = aggregate_verified_deltas(blocks);
    let error_code = match &result {
        Ok(_) => None,
        Err(BmEpochAggregationError::DuplicateSourceBlock) => Some("DuplicateSourceBlock"),
        Err(BmEpochAggregationError::InvalidBlockDeltas) => Some("InvalidBlockDeltas"),
        Err(BmEpochAggregationError::BmDeltaOverflow) => Some("BmDeltaOverflow"),
    };
    record_simple_boundary(AGGREGATE_BM_EPOCH, error_code);
    result
}

fn aggregate_verified_deltas(
    blocks: &[BmEpochBlock<'_>],
) -> Result<BmEpochSummary, BmEpochAggregationError> {
    let mut ordered = blocks.iter().collect::<Vec<_>>();
    ordered.sort_unstable_by(|left, right| left.source_key().cmp(&right.source_key()));
    if ordered.windows(2).any(|pair| pair[0].source_key() == pair[1].source_key()) {
        return Err(BmEpochAggregationError::DuplicateSourceBlock);
    }

    let mut summary = BmEpochSummary::default();
    for block in ordered {
        let mut previous_bm = None;
        for delta in block.deltas {
            let count = delta.eligible_paid_success_external_count;
            if count == 0 || previous_bm.is_some_and(|previous| previous >= &delta.bm_id) {
                return Err(BmEpochAggregationError::InvalidBlockDeltas);
            }

            let total = summary.totals.entry(delta.bm_id).or_default();
            *total = total.checked_add(count).ok_or(BmEpochAggregationError::BmDeltaOverflow)?;
            previous_bm = Some(&delta.bm_id);
        }
    }
    Ok(summary)
}
