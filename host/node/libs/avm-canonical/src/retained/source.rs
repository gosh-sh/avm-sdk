use super::*;

pub(crate) fn apply(
    previous_root: NodeHash,
    source: &impl MultiMapNodeSource,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
    comparisons: &mut u64,
) -> Result<NodeHash, CanonicalError> {
    total_depth(key_len)?;
    validate_updates(updates, key_len, comparisons)?;
    let empty = profile::empty::<true>(key_len, 0, metrics);
    let previous = if previous_root == empty {
        None
    } else {
        Some(disclose(previous_root, source, updates, key_len, metrics)?)
    };
    let get = |i: usize| updates[i];
    let next = update_indexed::<_, true, true>(
        previous.as_ref(),
        UpdateSlice { get: &get, start: 0, end: updates.len() },
        key_len,
        0,
        1,
        metrics,
    )?;
    let result = if let Some(next) = next {
        dirty::finish_with::<_, _, true>(next, &get, key_len, metrics, |node, metrics| {
            if matches!(node.kind, NodeKind::Opaque) {
                *node = Arc::new(load(node.hash, node.depth, &node.key, source, key_len, metrics)?);
            }
            Ok(())
        })?
        .hash
    } else {
        empty
    };
    Ok(result)
}

fn prefix_cmp(key: &[u8], prefix: &[u8], depth: u16) -> Ordering {
    let bytes = usize::from(depth / 2);
    let order = key[..bytes].cmp(&prefix[..bytes]);
    if order != Ordering::Equal || depth & 1 == 0 {
        order
    } else {
        (key[bytes] >> 4).cmp(&(prefix[bytes] >> 4))
    }
}

fn append_nibble(prefix: &mut Vec<u8>, depth: u16, nibble: u8) {
    if depth & 1 == 0 {
        prefix.push(nibble << 4);
    } else {
        prefix[usize::from(depth / 2)] |= nibble;
    }
}

// Only this verifier can turn an external disclosure into retained owner data.
// Opaque edges keep their committed hash; they cannot be rebased without disclosure.
fn load(
    hash: NodeHash,
    depth: u16,
    prefix: &[u8],
    source: &impl MultiMapNodeSource,
    key_len: u16,
    metrics: &mut HashMetrics,
) -> Result<Node, CanonicalError> {
    let end = total_depth(key_len)?;
    let mut key = prefix.to_vec();
    let mut core_depth = depth;
    let mut core_hash = hash;
    let mut view = load_source_node(source, hash)?;
    if let MultiMapNodeView::Path { start_depth, end_depth, packed_path, child_hash } = view {
        if start_depth != depth || start_depth >= end_depth || end_depth > end {
            return Err(CanonicalError::InvalidMultiMapNode);
        }
        let length = end_depth - start_depth;
        if packed_path.len() != usize::from(length.div_ceil(2))
            || (length & 1 != 0 && packed_path[packed_path.len() - 1] & 15 != 0)
        {
            return Err(CanonicalError::InvalidMultiMapNode);
        }
        if profile::path_view(key_len, depth, end_depth, packed_path, child_hash, metrics) != hash {
            return Err(CanonicalError::InvalidMultiMapNode);
        }
        if child_hash == profile::empty::<true>(key_len, end_depth, metrics) {
            return Err(CanonicalError::InvalidMultiMapNode);
        }
        for offset in 0..length {
            append_nibble(&mut key, depth + offset, nibble_at(packed_path, offset));
        }
        core_depth = end_depth;
        core_hash = child_hash;
        view = load_source_node(source, child_hash)?;
    }
    let kind = match view {
        MultiMapNodeView::Leaf { key: leaf_key, value } => {
            if core_depth != end
                || leaf_key.len() != usize::from(key_len)
                || prefix_cmp(leaf_key, &key, core_depth) != Ordering::Equal
            {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
            let actual = profile::leaf::<true>(key_len, leaf_key, value, metrics)
                .map_err(|_| CanonicalError::InvalidMultiMapNode)?;
            if actual != core_hash {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
            NodeKind::Leaf
        }
        MultiMapNodeView::Branch { depth: branch_depth, child_bitmap, child_hashes } => {
            if branch_depth != core_depth
                || branch_depth >= end
                || child_bitmap.count_ones() < 2
                || child_hashes.len() != child_bitmap.count_ones() as usize
            {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
            let hashes = expand_children(VerifiedBranch { child_bitmap, child_hashes })?;
            if profile::branch::<true>(key_len, branch_depth, &hashes, metrics) != core_hash {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
            let child_depth = branch_depth + 1;
            let empty = profile::empty::<true>(key_len, child_depth, metrics);
            if child_hashes.contains(&empty) {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
            let mut children = Vec::with_capacity(child_hashes.len());
            for (nibble, hash) in hashes.into_iter().enumerate() {
                if let Some(hash) = hash {
                    let mut child_prefix = key.clone();
                    append_nibble(&mut child_prefix, branch_depth, nibble as u8);
                    children.push((
                        nibble as u8,
                        Arc::new(Node {
                            depth: child_depth,
                            hash,
                            key: child_prefix.into(),
                            branch_depth: child_depth,
                            kind: NodeKind::Opaque,
                            core_hash: [0; 32],
                            path_hashes: Vec::new(),
                            leaves: 0,
                            dirty: None,
                        }),
                    ));
                }
            }
            NodeKind::Branch(children)
        }
        MultiMapNodeView::Path { .. } => return Err(CanonicalError::InvalidMultiMapNode),
    };
    let leaves = usize::from(matches!(kind, NodeKind::Leaf));
    Ok(Node {
        depth,
        hash,
        key: key.into(),
        branch_depth: core_depth,
        kind,
        core_hash,
        path_hashes: Vec::new(),
        leaves,
        dirty: None,
    })
}

enum Disclosure {
    Visit { hash: NodeHash, depth: u16, prefix: Arc<[u8]>, start: usize, end: usize },
    Combine { node: Node, slots: Vec<usize> },
}

fn disclose(
    root: NodeHash,
    source: &impl MultiMapNodeSource,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
) -> Result<Arc<Node>, CanonicalError> {
    let mut tasks = vec![Disclosure::Visit {
        hash: root,
        depth: 0,
        prefix: Arc::from([]),
        start: 0,
        end: updates.len(),
    }];
    let mut results = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            Disclosure::Visit { hash, depth, prefix, start, end } => {
                let node = load(hash, depth, &prefix, source, key_len, metrics)?;
                let NodeKind::Branch(children) = &node.kind else {
                    results.push(Arc::new(node));
                    continue;
                };
                let slice = &updates[start..end];
                let lo = slice
                    .partition_point(|u| prefix_cmp(u.key, &node.key, node.branch_depth).is_lt());
                let hi = slice
                    .partition_point(|u| !prefix_cmp(u.key, &node.key, node.branch_depth).is_gt());
                let mut at = start + lo;
                let mut visits = Vec::new();
                let mut slots = Vec::new();
                for (slot, (nibble, child)) in children.iter().enumerate() {
                    while at < start + hi && nibble_at(updates[at].key, node.branch_depth) < *nibble
                    {
                        at += 1;
                    }
                    let first = at;
                    while at < start + hi
                        && nibble_at(updates[at].key, node.branch_depth) == *nibble
                    {
                        at += 1;
                    }
                    if first != at {
                        slots.push(slot);
                        visits.push(Disclosure::Visit {
                            hash: child.hash,
                            depth: child.depth,
                            prefix: child.key.clone(),
                            start: first,
                            end: at,
                        });
                    }
                }
                tasks.push(Disclosure::Combine { node, slots });
                tasks.extend(visits.into_iter().rev());
            }
            Disclosure::Combine { mut node, slots } => {
                let offset = results
                    .len()
                    .checked_sub(slots.len())
                    .ok_or(CanonicalError::InvalidMultiMapNode)?;
                let NodeKind::Branch(children) = &mut node.kind else {
                    return Err(CanonicalError::InvalidMultiMapNode);
                };
                for (slot, child) in slots.into_iter().zip(results.drain(offset..)) {
                    children[slot].1 = child;
                }
                node.leaves = children.iter().map(|(_, child)| child.leaves).sum();
                results.push(Arc::new(node));
            }
        }
    }
    results.pop().ok_or(CanonicalError::InvalidMultiMapNode)
}
