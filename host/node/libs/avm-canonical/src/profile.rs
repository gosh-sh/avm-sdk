use super::*;

pub(super) fn empty<const COMPACT: bool>(
    key_len: u16,
    depth: u16,
    metrics: &mut HashMetrics,
) -> NodeHash {
    let domain =
        if COMPACT { HashDomain::MultiMapCompactEmptyV1 } else { HashDomain::MultiMapEmpty };
    hash_slices(&[domain.separator(), &key_len.to_le_bytes(), &depth.to_le_bytes()], metrics)
}

pub(super) fn leaf<const COMPACT: bool>(
    key_len: u16,
    key: &[u8],
    value: &[u8],
    metrics: &mut HashMetrics,
) -> Result<NodeHash, CanonicalError> {
    let domain = if COMPACT { HashDomain::MultiMapCompactLeafV1 } else { HashDomain::MultiMapLeaf };
    leaf_hash_in_domain(domain.separator(), key_len, key, value, metrics)
}

pub(super) fn branch<const COMPACT: bool>(
    key_len: u16,
    depth: u16,
    children: &ChildHashes,
    metrics: &mut HashMetrics,
) -> NodeHash {
    let domain =
        if COMPACT { HashDomain::MultiMapCompactBranchV1 } else { HashDomain::MultiMapBranch };
    branch_hash_in_domain(domain.separator(), key_len, depth, children, metrics)
}

pub(super) fn path_view(
    key_len: u16,
    start: u16,
    end: u16,
    packed: &[u8],
    child: NodeHash,
    metrics: &mut HashMetrics,
) -> NodeHash {
    hash_slices(
        &[
            HashDomain::MultiMapCompactPathV1.separator(),
            &key_len.to_le_bytes(),
            &start.to_le_bytes(),
            &end.to_le_bytes(),
            packed,
            &child,
        ],
        metrics,
    )
}

pub(super) fn path(
    key: &[u8],
    key_len: u16,
    start: u16,
    end: u16,
    child: NodeHash,
    metrics: &mut HashMetrics,
) -> NodeHash {
    if start == end {
        return child;
    }
    let mut hasher = blake3::Hasher::new();
    hash_update(&mut hasher, HashDomain::MultiMapCompactPathV1.separator(), metrics);
    hash_update(&mut hasher, &key_len.to_le_bytes(), metrics);
    hash_update(&mut hasher, &start.to_le_bytes(), metrics);
    hash_update(&mut hasher, &end.to_le_bytes(), metrics);
    let mut at = start;
    let mut packed = [0u8; 64];
    while at < end {
        let mut len = 0;
        while at < end && len < packed.len() {
            let hi = nibble_at(key, at);
            at += 1;
            let lo = if at < end {
                let lo = nibble_at(key, at);
                at += 1;
                lo
            } else {
                0
            };
            packed[len] = hi << 4 | lo;
            len += 1;
        }
        hash_update(&mut hasher, &packed[..len], metrics);
    }
    hash_update(&mut hasher, &child, metrics);
    metrics.operations = metrics.operations.saturating_add(1);
    *hasher.finalize().as_bytes()
}
