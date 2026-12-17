use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Pending {
    pub(super) original: Option<Arc<Node>>,
    ordinal: Option<usize>,
    pub(super) changes: usize,
}

pub(super) fn pending(
    previous: Option<&Arc<Node>>,
    key: Arc<[u8]>,
    branch_depth: u16,
    kind: NodeKind,
    ordinal: Option<usize>,
    changes: usize,
    depth: u16,
) -> Arc<Node> {
    let leaves = match &kind {
        NodeKind::Leaf => 1,
        NodeKind::Branch(children) => children.iter().map(|(_, child)| child.leaves).sum(),
        NodeKind::Opaque => 0,
    };
    Arc::new(Node {
        depth,
        hash: [0; 32],
        key,
        branch_depth,
        kind,
        core_hash: [0; 32],
        path_hashes: Vec::new(),
        leaves,
        dirty: Some(Pending { original: previous.cloned(), ordinal, changes }),
    })
}

pub(super) fn finish<'a, F, const COMPACT: bool>(
    node: &mut Arc<Node>,
    get: &F,
    key_len: u16,
    depth: u16,
    workers: usize,
    metrics: &mut HashMetrics,
) -> Result<(), CanonicalError>
where
    F: Fn(usize) -> MultiMapUpdate<'a> + Sync,
{
    let Some(dirty) = &node.dirty else {
        if node.depth != depth {
            *node = rebase::<COMPACT>(node, key_len, depth, metrics);
        }
        return Ok(());
    };
    if let Some(ordinal) = dirty.ordinal {
        let value = get(ordinal).value.ok_or(CanonicalError::InvalidMultiMapNode)?;
        let hash = profile::leaf::<COMPACT>(key_len, &node.key, value, metrics)?;
        if let Some(original) = &dirty.original {
            if original.core_hash == hash {
                *node = rebase::<COMPACT>(original, key_len, depth, metrics);
                return Ok(());
            }
        }
        seal_in_place::<COMPACT>(Arc::get_mut(node).unwrap(), hash, key_len, depth, metrics);
        return Ok(());
    }
    if matches!(node.kind, NodeKind::Leaf) {
        let hash = node.core_hash;
        seal_in_place::<COMPACT>(Arc::get_mut(node).unwrap(), hash, key_len, depth, metrics);
        return Ok(());
    }
    let changes = dirty.changes;
    let branch_depth = node.branch_depth;
    let NodeKind::Branch(children) = &mut Arc::get_mut(node).unwrap().kind else { unreachable!() };
    let finalize = |(_, child): &mut (u8, Arc<Node>), workers| {
        let mut work = HashMetrics::default();
        finish::<_, COMPACT>(child, get, key_len, branch_depth + 1, workers, &mut work)?;
        Ok::<_, CanonicalError>(work)
    };
    if changes >= PARALLEL_ROOT_MIN_ENTRIES && workers > 1 {
        let work = children.par_iter_mut().map(|child| finalize(child, workers)).try_reduce(
            HashMetrics::default,
            |mut total, work| {
                total.merge(work);
                Ok(total)
            },
        )?;
        metrics.merge(work);
    } else {
        for child in children.iter_mut() {
            metrics.merge(finalize(child, 1)?);
        }
    }
    finish_branch::<COMPACT>(node, key_len, depth, metrics)
}

fn finish_branch<const COMPACT: bool>(
    node: &mut Arc<Node>,
    key_len: u16,
    depth: u16,
    metrics: &mut HashMetrics,
) -> Result<(), CanonicalError> {
    let branch_depth = node.branch_depth;
    let owned = Arc::get_mut(node).unwrap();
    let NodeKind::Branch(children) = &owned.kind else { unreachable!() };
    if let Some(original) = &owned.dirty.as_ref().unwrap().original {
        if let NodeKind::Branch(old) = &original.kind {
            if original.branch_depth == branch_depth
                && old.len() == children.len()
                && old.iter().zip(children).all(|((a, x), (b, y))| a == b && Arc::ptr_eq(x, y))
            {
                let original = original.clone();
                *node = rebase::<COMPACT>(&original, key_len, depth, metrics);
                return Ok(());
            }
        }
    }
    let mut hashes = [None; 16];
    for (nibble, child) in children {
        hashes[usize::from(*nibble)] = Some(child.hash);
    }
    let hash = profile::branch::<COMPACT>(key_len, branch_depth, &hashes, metrics);
    seal_in_place::<COMPACT>(owned, hash, key_len, depth, metrics);
    Ok(())
}

enum FinishTask {
    Visit(Arc<Node>, u16),
    Combine {
        node: Arc<Node>,
        depth: u16,
        children: Vec<(u8, Arc<Node>)>,
        nibbles: [u8; 16],
        count: usize,
    },
}

pub(super) fn finish_with<'a, F, R, const COMPACT: bool>(
    root: Arc<Node>,
    get: &F,
    key_len: u16,
    metrics: &mut HashMetrics,
    mut resolve: R,
) -> Result<Arc<Node>, CanonicalError>
where
    F: Fn(usize) -> MultiMapUpdate<'a> + Sync,
    R: FnMut(&mut Arc<Node>, &mut HashMetrics) -> Result<(), CanonicalError>,
{
    let mut tasks = vec![FinishTask::Visit(root, 0)];
    let mut results = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            FinishTask::Visit(mut node, depth) => {
                let Some(dirty) = &node.dirty else {
                    if node.depth != depth {
                        resolve(&mut node, metrics)?;
                        node = rebase::<COMPACT>(&node, key_len, depth, metrics);
                    }
                    results.push(node);
                    continue;
                };
                if dirty.ordinal.is_some() {
                    finish::<_, COMPACT>(&mut node, get, key_len, depth, 1, metrics)?;
                    results.push(node);
                    continue;
                }
                let owned = Arc::get_mut(&mut node).ok_or(CanonicalError::InvalidMultiMapNode)?;
                let NodeKind::Branch(mut children) =
                    std::mem::replace(&mut owned.kind, NodeKind::Leaf)
                else {
                    return Err(CanonicalError::InvalidMultiMapNode);
                };
                let child_depth = owned.branch_depth + 1;
                let count = children.len();
                let mut nibbles = [0; 16];
                let mut visits: [Option<Arc<Node>>; 16] = Default::default();
                for (i, (nibble, child)) in children.drain(..).enumerate() {
                    nibbles[i] = nibble;
                    visits[i] = Some(child);
                }
                tasks.push(FinishTask::Combine { node, depth, children, nibbles, count });
                for child in visits.into_iter().rev().flatten() {
                    tasks.push(FinishTask::Visit(child, child_depth));
                }
            }
            FinishTask::Combine { mut node, depth, mut children, nibbles, count } => {
                let offset =
                    results.len().checked_sub(count).ok_or(CanonicalError::InvalidMultiMapNode)?;
                children.extend(nibbles.into_iter().zip(results.drain(offset..)));
                Arc::get_mut(&mut node).ok_or(CanonicalError::InvalidMultiMapNode)?.kind =
                    NodeKind::Branch(children);
                finish_branch::<COMPACT>(&mut node, key_len, depth, metrics)?;
                results.push(node);
            }
        }
    }
    results.pop().ok_or(CanonicalError::InvalidMultiMapNode)
}

fn seal_in_place<const COMPACT: bool>(
    node: &mut Node,
    mut hash: NodeHash,
    key_len: u16,
    depth: u16,
    metrics: &mut HashMetrics,
) {
    node.core_hash = hash;
    if COMPACT {
        node.hash = profile::path(&node.key, key_len, depth, node.branch_depth, hash, metrics);
        node.depth = depth;
        node.dirty = None;
        return;
    }
    node.path_hashes.reserve_exact(usize::from(node.branch_depth - depth));
    let mut preimage = [0u8; MULTI_MAP_UNARY_BRANCH_PREIMAGE_LEN];
    let key_at = MULTI_MAP_BRANCH_DOMAIN.len();
    let depth_at = key_at + 2;
    let bitmap_at = depth_at + 2;
    let child_at = bitmap_at + 2;
    preimage[..key_at].copy_from_slice(MULTI_MAP_BRANCH_DOMAIN);
    preimage[key_at..depth_at].copy_from_slice(&key_len.to_le_bytes());
    for at in (depth..node.branch_depth).rev() {
        preimage[depth_at..bitmap_at].copy_from_slice(&at.to_le_bytes());
        preimage[bitmap_at..child_at]
            .copy_from_slice(&(1u16 << nibble_at(&node.key, at)).to_le_bytes());
        preimage[child_at..].copy_from_slice(&hash);
        hash = *blake3::hash(&preimage).as_bytes();
        node.path_hashes.push(hash);
    }
    let steps = u64::from(node.branch_depth - depth);
    metrics.operations = metrics.operations.saturating_add(steps);
    metrics.bytes =
        metrics.bytes.saturating_add(steps * MULTI_MAP_UNARY_BRANCH_PREIMAGE_LEN as u64);
    node.depth = depth;
    node.hash = hash;
    node.dirty = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_snapshots_and_received_updates_have_no_heap_path_hash_cache() {
        fn check(node: &Node) -> usize {
            assert_eq!(node.path_hashes.capacity(), 0, "compact paths need one inline hash");
            assert!(node.dirty.is_none());
            1 + match &node.kind {
                NodeKind::Branch(children) => children.iter().map(|(_, child)| check(child)).sum(),
                _ => 0,
            }
        }

        let mut keys =
            (0..10_000u32).map(|i| *blake3::hash(&i.to_le_bytes()).as_bytes()).collect::<Vec<_>>();
        keys.sort_unstable();
        let entries =
            keys.iter().map(|key| MultiMapEntry { key, value: &[1; 80] }).collect::<Vec<_>>();
        let updates = keys
            .iter()
            .map(|key| MultiMapUpdate { key, value: Some(&[2; 80]) })
            .collect::<Vec<_>>();
        let expected =
            keys.iter().map(|key| MultiMapEntry { key, value: &[2; 80] }).collect::<Vec<_>>();
        let root = compact_multi_map_root(&expected, 32).unwrap();
        for workers in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
            pool.install(|| {
                let parent = CompactMultiMapSnapshot::new(&entries, 32).unwrap();
                let original = parent.root();
                assert!(check(parent.root.as_ref().unwrap()) >= keys.len());
                let next = parent.apply(&updates).unwrap();
                assert!(check(next.root.as_ref().unwrap()) >= keys.len());
                assert_eq!(next.root(), root);
                assert_eq!(parent.root(), original);
            });
        }
    }

    #[test]
    fn compact_dirty_sealing_preserves_node_identity_and_untouched_sibling() {
        let keys = [[0x10; 64], [0x20; 64]];
        let entries = keys.iter().map(|key| MultiMapEntry { key, value: &[1] }).collect::<Vec<_>>();
        let parent = CompactMultiMapSnapshot::new(&entries, 64).unwrap();
        let parent_hash = parent.root();
        let changes = [MultiMapUpdate { key: &keys[0], value: Some(&[2]) }];
        let get = |i: usize| changes[i];
        let mut work = HashMetrics::default();
        let mut next = update_indexed::<_, true, true>(
            parent.root.as_ref(),
            UpdateSlice { get: &get, start: 0, end: 1 },
            64,
            0,
            1,
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert_eq!(work.operations, 0);
        let address = Arc::as_ptr(&next);
        let NodeKind::Branch(old) = &parent.root.as_ref().unwrap().kind else {
            panic!("parent branch")
        };
        let NodeKind::Branch(children) = &next.kind else { panic!("pending branch") };
        let leaf_address = Arc::as_ptr(&children[0].1);
        assert!(Arc::ptr_eq(&old[1].1, &children[1].1));
        finish::<_, true>(&mut next, &get, 64, 0, 1, &mut work).unwrap();
        assert_eq!(work.operations, 3, "one changed leaf, one maximal path, one shared branch");
        assert_eq!(Arc::as_ptr(&next), address);
        let NodeKind::Branch(children) = &next.kind else { panic!("sealed branch") };
        assert_eq!(Arc::as_ptr(&children[0].1), leaf_address);
        assert!(Arc::ptr_eq(&old[1].1, &children[1].1));
        assert!(children
            .iter()
            .all(|(_, child)| child.path_hashes.is_empty() && child.dirty.is_none()));
        assert_eq!(parent.root(), parent_hash);
        let no_op = parent.apply(&[]).unwrap();
        assert!(Arc::ptr_eq(parent.root.as_ref().unwrap(), no_op.root.as_ref().unwrap()));
    }

    #[test]
    fn changes_are_in_the_private_tree_and_seal_without_rebuilding_nodes() {
        let keys = [[0x10; 64], [0x20; 64]];
        let entries = keys.iter().map(|key| MultiMapEntry { key, value: &[1] }).collect::<Vec<_>>();
        let parent = MultiMapSnapshot::new(&entries, 64).unwrap();
        let original = parent.root();
        let updates =
            keys.iter().map(|key| MultiMapUpdate { key, value: Some(&[2]) }).collect::<Vec<_>>();
        let mut installation = HashMetrics::default();
        let mut pending = update_indexed::<_, true, false>(
            parent.root.as_ref(),
            UpdateSlice { get: &|index| updates[index], start: 0, end: updates.len() },
            64,
            0,
            1,
            &mut installation,
        )
        .unwrap();
        assert_eq!(installation.operations, 0, "installation must not hash");
        assert_eq!(parent.root(), original);
        let root = pending.as_mut().unwrap();
        assert!(root.dirty.is_some());
        let NodeKind::Branch(children) = &root.kind else { panic!("branch was lost") };
        let addresses = children.iter().map(|(_, child)| Arc::as_ptr(child)).collect::<Vec<_>>();
        let root_address = Arc::as_ptr(root);
        for (ordinal, (_, child)) in children.iter().enumerate() {
            assert_eq!(child.dirty.as_ref().unwrap().ordinal, Some(ordinal));
            assert!(child.path_hashes.is_empty(), "hashing happened during installation");
        }
        let mut work = HashMetrics::default();
        finish::<_, false>(root, &|i| updates[i], 64, 0, 1, &mut work).unwrap();
        assert_eq!(work.operations, 257, "two leaves, 254 unary ancestors, one shared root");
        assert_eq!(Arc::as_ptr(root), root_address, "sealing rebuilt the root node");
        let NodeKind::Branch(children) = &root.kind else { panic!("branch was lost") };
        assert_eq!(
            children.iter().map(|(_, child)| Arc::as_ptr(child)).collect::<Vec<_>>(),
            addresses
        );
        assert!(root.dirty.is_none());
        assert!(children.iter().all(|(_, child)| child.dirty.is_none()));
        let updated = keys.iter().map(|key| MultiMapEntry { key, value: &[2] }).collect::<Vec<_>>();
        assert_eq!(root.hash, multi_map_root(&updated, 64).unwrap());
        assert_eq!(parent.root(), original);
    }

    #[test]
    fn installation_normalizes_deletion_and_insertion_before_sealing() {
        let keys = [[0x10; 64], [0x11; 64], [0x20; 64], [0x30; 64]];
        let entries =
            keys[..3].iter().map(|key| MultiMapEntry { key, value: &[1] }).collect::<Vec<_>>();
        let parent = MultiMapSnapshot::new(&entries, 64).unwrap();
        let original = parent.root();
        let updates = [
            MultiMapUpdate { key: &keys[0], value: None },
            MultiMapUpdate { key: &keys[1], value: Some(&[2]) },
            MultiMapUpdate { key: &keys[3], value: Some(&[3]) },
        ];
        let mut installation = HashMetrics::default();
        let mut pending = update_indexed::<_, true, false>(
            parent.root.as_ref(),
            UpdateSlice { get: &|i| updates[i], start: 0, end: updates.len() },
            64,
            0,
            1,
            &mut installation,
        )
        .unwrap()
        .unwrap();
        assert_eq!(installation.operations, 0);
        assert_eq!(pending.leaves, 3);
        assert_eq!(pending.key.as_ref(), &keys[1]);
        let NodeKind::Branch(children) = &pending.kind else { panic!("branch was lost") };
        assert_eq!(children.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(children.iter().all(|(_, child)| matches!(child.kind, NodeKind::Leaf)));
        let prepared = children
            .iter()
            .map(|(_, child)| (Arc::as_ptr(child), child.key.clone(), child.leaves))
            .collect::<Vec<_>>();
        let root_metadata = (pending.key.clone(), pending.leaves);
        let mut work = HashMetrics::default();
        finish::<_, false>(&mut pending, &|i| updates[i], 64, 0, 1, &mut work).unwrap();
        assert_eq!(work.operations, 257, "the unchanged sibling must not be hashed");
        assert_eq!((pending.key.clone(), pending.leaves), root_metadata);
        let NodeKind::Branch(children) = &pending.kind else { panic!("branch was lost") };
        assert_eq!(
            children
                .iter()
                .map(|(_, child)| (Arc::as_ptr(child), child.key.clone(), child.leaves))
                .collect::<Vec<_>>(),
            prepared
        );
        let expected = [
            MultiMapEntry { key: &keys[1], value: &[2] },
            MultiMapEntry { key: &keys[2], value: &[1] },
            MultiMapEntry { key: &keys[3], value: &[3] },
        ];
        assert_eq!(pending.hash, multi_map_root(&expected, 64).unwrap());
        assert_eq!(parent.root(), original);
    }
}
