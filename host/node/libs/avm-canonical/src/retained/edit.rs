use super::*;

/// Unpublished, ordered account edits. Each partition owns its final dirty nodes.
/// Splits share the parent; joining and sealing never retain encoded leaf inputs.
pub struct AccountMapEdit<const COMPACT: bool> {
    map: RetainedMap<COMPACT>,
    parent: NodeHash,
    lower: Option<[u8; 64]>,
    upper: Option<[u8; 64]>,
    last: Option<[u8; 64]>,
    error: Option<CanonicalError>,
    metrics: HashMetrics,
}

impl<const COMPACT: bool> Drop for AccountMapEdit<COMPACT> {
    fn drop(&mut self) {
        record_hash_metrics(RetainedMap::<COMPACT>::APPLY_FUNCTION, self.metrics);
    }
}

impl<const COMPACT: bool> RetainedMap<COMPACT> {
    pub fn join_account_ranges(
        &self,
        source: &Self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
    ) -> Result<Self, CanonicalError> {
        const FUNCTION: &str = "avm-canonical.join_account_ranges";
        record_boundary(FUNCTION);
        let mut metrics = HashMetrics::default();
        let result = (|| {
            if self.key_len != 64 || source.key_len != 64 {
                return Err(CanonicalError::WrongKeyLength);
            }
            let mut previous = None;
            for (index, (lower, upper)) in ranges.iter().enumerate() {
                if upper.is_some_and(|upper| upper <= *lower)
                    || (index != 0 && previous.is_none_or(|end| end > *lower))
                {
                    return Err(CanonicalError::UnsortedKeys);
                }
                previous = *upper;
            }
            let mut remaining = self.root.clone();
            let mut source_remaining = source.root.clone();
            let mut joined = None;
            for (lower, upper) in ranges {
                let (before, selected) = split(remaining, lower, 0);
                let (occupied, after) = match upper {
                    Some(upper) => split(selected, upper, 0),
                    None => (selected, None),
                };
                if occupied.is_some() {
                    return Err(CanonicalError::DuplicateKey);
                }
                let (_, selected) = split(source_remaining, lower, 0);
                let (selected, source_after) = match upper {
                    Some(upper) => split(selected, upper, 0),
                    None => (selected, None),
                };
                joined = join(join(joined, before, 0), selected, 0);
                remaining = after;
                source_remaining = source_after;
            }
            joined = join(joined, remaining, 0);
            if let Some(root) = &mut joined {
                dirty::finish::<_, COMPACT>(
                    root,
                    &|_| unreachable!("retained leaves already have canonical core hashes"),
                    64,
                    0,
                    worker_limit(),
                    &mut metrics,
                )?;
            }
            Ok(Self { key_len: 64, root: joined, empty_root: self.empty_root })
        })();
        record_hash_metrics(FUNCTION, metrics);
        record_error_result(FUNCTION, result)
    }

    /// Selects ordered, disjoint account-key ranges without reopening their leaves.
    /// Only split/join boundary paths are dirty; retained subtrees keep their hashes.
    pub fn retain_account_ranges(
        &self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
    ) -> Result<Self, CanonicalError> {
        let mut edit = self.edit_accounts()?;
        let mut remaining = edit.map.root.take();
        let mut retained = None;
        let mut previous = None;
        for (index, (lower, upper)) in ranges.iter().enumerate() {
            if upper.is_some_and(|upper| upper <= *lower)
                || (index != 0 && previous.is_none_or(|end| end > *lower))
            {
                return Err(CanonicalError::UnsortedKeys);
            }
            let (_, selected) = split(remaining, lower, 0);
            let (selected, rest) = match upper {
                Some(upper) => split(selected, upper, 0),
                None => (selected, None),
            };
            retained = join(retained, selected, 0);
            remaining = rest;
            previous = *upper;
        }
        edit.map.root = retained;
        edit.finish()
    }

    pub fn edit_accounts(&self) -> Result<AccountMapEdit<COMPACT>, CanonicalError> {
        if self.key_len != 64 {
            return Err(CanonicalError::WrongKeyLength);
        }
        record_boundary(Self::APPLY_FUNCTION);
        Ok(AccountMapEdit {
            map: self.clone(),
            parent: self.root(),
            lower: None,
            upper: None,
            last: None,
            error: None,
            metrics: HashMetrics::default(),
        })
    }
}

impl<const COMPACT: bool> AccountMapEdit<COMPACT> {
    /// None preserves the leaf; Some(None) deletes it. Unchanged inputs still
    /// participate in the sole ordered-input check.
    pub fn push(
        &mut self,
        key: [u8; 64],
        change: Option<Option<&[u8]>>,
    ) -> Result<(), CanonicalError> {
        let order = if self.last.is_none()
            && (self.lower.is_some_and(|lower| key < lower)
                || self.upper.is_some_and(|upper| key >= upper))
        {
            Some(CanonicalError::UnsortedKeys)
        } else {
            self.last.and_then(|last| match last.cmp(&key) {
                std::cmp::Ordering::Less => None,
                std::cmp::Ordering::Equal => Some(CanonicalError::DuplicateKey),
                std::cmp::Ordering::Greater => Some(CanonicalError::UnsortedKeys),
            })
        };
        self.last = Some(key);
        if let Some(error) = order {
            self.error.get_or_insert(error);
            return Err(error);
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        let Some(value) = change else { return Ok(()) };
        let hash = value
            .map(|value| profile::leaf::<COMPACT>(64, &key, value, &mut self.metrics))
            .transpose()
            .inspect_err(|error| {
                self.error = Some(*error);
            })?;
        edit(&mut self.map.root, &key, hash, 0);
        Ok(())
    }

    pub fn split_off(&mut self, key: [u8; 64]) -> Result<Self, CanonicalError> {
        if self.last.is_some()
            || self.lower.is_some_and(|lower| key < lower)
            || self.upper.is_some_and(|upper| key > upper)
        {
            return Err(CanonicalError::UnsortedKeys);
        }
        let (left, right) = split(self.map.root.take(), &key, 0);
        self.map.root = left;
        let upper = self.upper.replace(key);
        Ok(Self {
            map: RetainedMap { key_len: 64, root: right, empty_root: self.map.empty_root },
            parent: self.parent,
            lower: Some(key),
            upper,
            last: None,
            error: None,
            metrics: HashMetrics::default(),
        })
    }

    pub fn append(&mut self, mut right: Self) -> Result<(), CanonicalError> {
        if self.parent != right.parent || self.upper != right.lower || self.upper.is_none() {
            self.error = Some(CanonicalError::InvalidMultiMapNode);
            return Err(CanonicalError::InvalidMultiMapNode);
        }
        if self.last.is_some_and(|last| self.upper.is_some_and(|upper| last >= upper))
            || right.last.is_some_and(|last| right.upper.is_some_and(|upper| last >= upper))
        {
            self.error = Some(CanonicalError::UnsortedKeys);
            return Err(CanonicalError::UnsortedKeys);
        }
        self.error = self.error.or(right.error);
        self.metrics.merge(std::mem::take(&mut right.metrics));
        self.map.root = join(self.map.root.take(), right.map.root.take(), 0);
        self.upper = right.upper;
        self.last = right.last.or(self.last);
        Ok(())
    }

    pub fn finish(mut self) -> Result<RetainedMap<COMPACT>, CanonicalError> {
        let result = (|| {
            if let Some(error) = self.error {
                return Err(error);
            }
            if self.lower.is_some() || self.upper.is_some() {
                return Err(CanonicalError::InvalidMultiMapNode);
            }
            if let Some(root) = &mut self.map.root {
                dirty::finish::<_, COMPACT>(
                    root,
                    &|_| unreachable!("streamed leaves already have their canonical core hash"),
                    64,
                    0,
                    worker_limit(),
                    &mut self.metrics,
                )?;
            }
            Ok(())
        })();
        record_error_result(RetainedMap::<COMPACT>::APPLY_FUNCTION, result)?;
        Ok(RetainedMap {
            key_len: self.map.key_len,
            root: self.map.root.take(),
            empty_root: self.map.empty_root,
        })
    }
}

fn leaf(key: &[u8; 64], hash: NodeHash) -> Arc<Node> {
    leaf_with_key(Arc::from(key.as_slice()), hash)
}

fn leaf_with_key(key: Arc<[u8]>, hash: NodeHash) -> Arc<Node> {
    let mut node = dirty::pending(None, key, 128, NodeKind::Leaf, None, 1, 128);
    Arc::get_mut(&mut node).unwrap().core_hash = hash;
    node
}

fn branch(children: Vec<(u8, Arc<Node>)>, branch_depth: u16, depth: u16) -> Option<Arc<Node>> {
    match children.len() {
        0 => None,
        1 => children.into_iter().next().map(|(_, child)| child),
        _ => Some(dirty::pending(
            None,
            children[0].1.key.clone(),
            branch_depth,
            NodeKind::Branch(children),
            None,
            PARALLEL_ROOT_MIN_ENTRIES,
            depth,
        )),
    }
}

// Account keys have exactly 128 nibbles, bounding all recursive edit/split/join
// paths independently of account count or adversarial common prefixes.
fn edit(root: &mut Option<Arc<Node>>, key: &[u8; 64], hash: Option<NodeHash>, depth: u16) -> bool {
    let Some(node) = root.as_mut() else {
        *root = hash.map(|hash| leaf(key, hash));
        return hash.is_some();
    };
    let (changed, removed) = edit_node(node, key, hash, depth);
    if removed {
        *root = None;
    }
    changed
}

fn edit_node(
    node: &mut Arc<Node>,
    key: &[u8; 64],
    hash: Option<NodeHash>,
    depth: u16,
) -> (bool, bool) {
    let common = common_depth(&node.key, key, depth, node.branch_depth);
    if common < node.branch_depth {
        let Some(hash) = hash else { return (false, false) };
        let old = node.clone();
        let a = (nibble_at(&old.key, common), old);
        let b = (nibble_at(key, common), leaf(key, hash));
        *node = branch(if a.0 < b.0 { vec![a, b] } else { vec![b, a] }, common, depth).unwrap();
        return (true, false);
    }
    if matches!(node.kind, NodeKind::Leaf) {
        if hash == Some(node.core_hash) {
            return (false, false);
        }
        if let Some(hash) = hash {
            *node = leaf_with_key(node.key.clone(), hash);
        }
        return (true, hash.is_none());
    }
    let NodeKind::Branch(children) = &node.kind else { unreachable!("sealed account tree") };
    let nibble = nibble_at(key, node.branch_depth);
    let position = children.binary_search_by_key(&nibble, |(n, _)| *n);
    if position.is_err() && hash.is_none() {
        return (false, false);
    }
    if node.dirty.is_none() {
        *node = dirty::pending(
            Some(node),
            node.key.clone(),
            node.branch_depth,
            node.kind.clone(),
            None,
            1,
            depth,
        );
    }
    let owned = Arc::get_mut(node).expect("one editor owns each dirty node");
    let NodeKind::Branch(children) = &mut owned.kind else { unreachable!() };
    let previous_leaves = position.ok().map_or(0, |position| children[position].1.leaves);
    let (changed, next_leaves) = match position {
        Ok(position) => {
            let (changed, removed) =
                edit_node(&mut children[position].1, key, hash, owned.branch_depth + 1);
            let next_leaves = if removed { 0 } else { children[position].1.leaves };
            if removed {
                children.remove(position);
            }
            (changed, next_leaves)
        }
        Err(position) => {
            children.insert(position, (nibble, leaf(key, hash.unwrap())));
            (true, 1)
        }
    };
    owned.leaves = owned.leaves - previous_leaves + next_leaves;
    let removed = children.is_empty();
    if children.len() == 1 {
        *node = children.remove(0).1;
    } else if !removed {
        if !Arc::ptr_eq(&owned.key, &children[0].1.key) {
            owned.key = children[0].1.key.clone();
        }
        owned.dirty.as_mut().unwrap().changes += usize::from(changed);
    }
    (changed, removed)
}

use super::ranges::split;
use super::ranges::RangeNode;
#[cfg(test)]
use super::ranges::SPLIT_VISITS;

impl RangeNode for Node {
    fn key(&self) -> &[u8] {
        &self.key
    }

    fn branch_depth(&self) -> u16 {
        self.branch_depth
    }

    fn children(&self) -> Option<&[(u8, Arc<Self>)]> {
        match &self.kind {
            NodeKind::Branch(children) => Some(children),
            _ => None,
        }
    }

    fn into_children(mut self) -> Vec<(u8, Arc<Self>)> {
        let NodeKind::Branch(children) = std::mem::replace(&mut self.kind, NodeKind::Leaf) else {
            unreachable!("disjoint edit ranges")
        };
        children
    }

    fn branch(children: Vec<(u8, Arc<Self>)>, branch_depth: u16, depth: u16) -> Option<Arc<Self>> {
        branch(children, branch_depth, depth)
    }
}

fn join(left: Option<Arc<Node>>, right: Option<Arc<Node>>, depth: u16) -> Option<Arc<Node>> {
    super::ranges::try_join(left, right, depth).expect("disjoint edit ranges")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn key(value: u32) -> [u8; 64] {
        let mut key = [0x37; 64];
        key[..4].copy_from_slice(&value.to_be_bytes());
        key[60..].copy_from_slice(&value.wrapping_mul(7919).to_be_bytes());
        key
    }

    fn check_independent_range_join<const COMPACT: bool>() {
        let records = (0..4096_u32).map(|i| (key(i), i.to_be_bytes())).collect::<Vec<_>>();
        let entries =
            records.iter().map(|(key, value)| MultiMapEntry { key, value }).collect::<Vec<_>>();
        let parent = RetainedMap::<COMPACT>::new(&entries, 64).unwrap();
        let ranges = [(key(512), Some(key(1024))), (key(2048), Some(key(3072)))];
        let mut source = parent.retain_account_ranges(&ranges).unwrap();
        let outside = [([0; 64], Some(key(512))), (key(1024), Some(key(2048))), (key(3072), None)];
        let mut destination = parent.retain_account_ranges(&outside).unwrap();
        source = source
            .apply(&[MultiMapUpdate { key: &key(600), value: Some(b"source update") }])
            .unwrap();
        destination = destination
            .apply(&[MultiMapUpdate { key: &key(5), value: Some(b"destination update") }])
            .unwrap();
        let source_root = source.root();
        let destination_root = destination.root();
        SPLIT_VISITS.with(|visits| visits.set(0));
        let joined = destination.join_account_ranges(&source, &ranges).unwrap();
        assert!(SPLIT_VISITS.with(|visits| visits.get()) <= 4 * ranges.len() * 129);
        let expected = parent
            .apply(&[
                MultiMapUpdate { key: &key(5), value: Some(b"destination update") },
                MultiMapUpdate { key: &key(600), value: Some(b"source update") },
            ])
            .unwrap();
        assert_eq!(joined.root(), expected.root());
        assert_eq!(joined.entry_count(), 4096);
        assert_eq!(source.root(), source_root);
        assert_eq!(destination.root(), destination_root);
        assert_eq!(destination.join_account_ranges(&source, &[]).unwrap(), destination);
        assert_eq!(
            destination.join_account_ranges(&source, &[(key(5), Some(key(6)))]),
            Err(CanonicalError::DuplicateKey)
        );
        assert_eq!(
            destination.join_account_ranges(&source, &[(key(5), Some(key(6))), (key(4), None)]),
            Err(CanonicalError::UnsortedKeys)
        );
        assert_eq!(
            destination.join_account_ranges(&source, &[(key(500), None), (key(600), None)]),
            Err(CanonicalError::UnsortedKeys)
        );
        assert_eq!(
            destination.join_account_ranges(&source, &[(key(5), Some(key(5)))]),
            Err(CanonicalError::UnsortedKeys)
        );
        let wrong_width = RetainedMap::<COMPACT>::new(&[], 32).unwrap();
        assert_eq!(
            destination.join_account_ranges(&wrong_width, &[(key(5), Some(key(4)))]),
            Err(CanonicalError::WrongKeyLength)
        );
        assert_eq!(source.root(), source_root);
        assert_eq!(destination.root(), destination_root);
    }

    #[test]
    fn independent_account_ranges_join_structurally_in_both_profiles() {
        check_independent_range_join::<false>();
        check_independent_range_join::<true>();
    }

    fn check_range_crop<const COMPACT: bool>() {
        let records = (0..4096_u32)
            .map(|i| (key(i * 2), vec![i as u8; 37 + i as usize % 251]))
            .collect::<Vec<_>>();
        let entries =
            records.iter().map(|(key, value)| MultiMapEntry { key, value }).collect::<Vec<_>>();
        let parent = RetainedMap::<COMPACT>::new(&entries, 64).unwrap();
        let parent_root = parent.root();
        let mut original_leaves = BTreeMap::new();
        leaf_addresses(parent.root.as_ref().unwrap(), false, &mut original_leaves);
        for ranges in [
            vec![],
            vec![([0; 64], None)],
            vec![(key(513), Some(key(4097)))],
            vec![([0; 64], Some(key(1000))), (key(4096), None)],
            vec![(key(11), Some(key(12))), (key(8190), Some(key(8191)))],
        ] {
            SPLIT_VISITS.with(|visits| visits.set(0));
            let selected = parent.retain_account_ranges(&ranges).unwrap();
            assert!(SPLIT_VISITS.with(|visits| visits.get()) <= 2 * ranges.len() * 129);
            let expected = entries
                .iter()
                .copied()
                .filter(|entry| {
                    ranges.iter().any(|(lo, hi)| {
                        entry.key >= lo.as_slice() && hi.is_none_or(|hi| entry.key < hi.as_slice())
                    })
                })
                .collect::<Vec<_>>();
            let expected_root = if COMPACT {
                compact_multi_map_root(&expected, 64).unwrap()
            } else {
                multi_map_root(&expected, 64).unwrap()
            };
            assert_eq!(selected.root(), expected_root);
            assert_eq!(selected.root.as_ref().map_or(0, |node| node.leaves), expected.len());
            assert_eq!(selected.entry_count(), expected.len());
            assert_eq!(parent.root(), parent_root);
            assert_eq!(parent.root.as_ref().unwrap().leaves, entries.len());
            assert_eq!(parent.entry_count(), entries.len());
            // Only leaves promoted at a range boundary may acquire a new path depth.
            let mut leaves = BTreeMap::new();
            if let Some(root) = &selected.root {
                leaf_addresses(root, false, &mut leaves);
            }
            assert_eq!(leaves.len(), expected.len());
            let rebased =
                leaves.iter().filter(|(key, ptr)| original_leaves.get(*key) != Some(*ptr));
            assert!(rebased.count() <= 2 * ranges.len());
            fn check_leaf_sources(node: &Node, parent: &Node) {
                match &node.kind {
                    NodeKind::Leaf => {
                        let mut old = parent;
                        while let NodeKind::Branch(children) = &old.kind {
                            let nibble = nibble_at(&node.key, old.branch_depth);
                            old = &children.iter().find(|(n, _)| *n == nibble).unwrap().1;
                        }
                        assert!(Arc::ptr_eq(&node.key, &old.key));
                        assert_eq!(node.core_hash, old.core_hash);
                    }
                    NodeKind::Branch(children) => {
                        for (_, child) in children {
                            check_leaf_sources(child, parent);
                        }
                    }
                    NodeKind::Opaque => panic!("account leaf expected"),
                }
            }
            if let Some(root) = &selected.root {
                check_leaf_sources(root, parent.root.as_ref().unwrap());
            }
            assert_eq!(selected.retain_account_ranges(&[([0; 64], None)]).unwrap(), selected);
            let mut fork = selected.edit_accounts().unwrap();
            fork.push(key(9000), Some(Some(b"after split"))).unwrap();
            let fork = fork.finish().unwrap();
            assert_ne!(fork.root(), selected.root());
            assert_eq!(fork.root.as_ref().unwrap().leaves, expected.len() + 1);
            assert_eq!(fork.entry_count(), expected.len() + 1);
            assert_eq!(parent.root(), parent_root);
        }
        for ranges in [
            vec![(key(8), Some(key(8)))],
            vec![(key(9), Some(key(8)))],
            vec![(key(8), None), (key(10), None)],
            vec![(key(8), Some(key(12))), (key(10), None)],
        ] {
            assert_eq!(parent.retain_account_ranges(&ranges), Err(CanonicalError::UnsortedKeys));
            assert_eq!(parent.root(), parent_root);
        }
    }

    #[test]
    fn structural_account_crop_preserves_legacy_roots_and_shared_leaves() {
        check_range_crop::<false>();
    }

    #[test]
    fn structural_account_crop_preserves_compact_roots_and_shared_leaves() {
        check_range_crop::<true>();
    }

    fn leaf_addresses(node: &Arc<Node>, dirty_only: bool, out: &mut BTreeMap<Vec<u8>, usize>) {
        match &node.kind {
            NodeKind::Leaf if !dirty_only || node.dirty.is_some() => {
                out.insert(node.key.to_vec(), Arc::as_ptr(node) as usize);
            }
            NodeKind::Branch(children) => {
                for (_, child) in children {
                    leaf_addresses(child, dirty_only, out);
                }
            }
            _ => {}
        }
    }

    fn check<const COMPACT: bool>() {
        let mut records =
            (0..1024_u32).map(|i| (key(i * 2), vec![i as u8; 37])).collect::<BTreeMap<_, _>>();
        let entries =
            records.iter().map(|(key, value)| MultiMapEntry { key, value }).collect::<Vec<_>>();
        let mut parent = RetainedMap::<COMPACT>::new(&entries, 64).unwrap();
        for pass in 0..8 {
            let changes = (0..2048_u32)
                .filter(|i| (i + pass) % 7 == 0)
                .map(|i| {
                    (key(i), (i % 3 != 0).then(|| vec![(i + pass) as u8; 19 + i as usize % 33]))
                })
                .collect::<Vec<_>>();
            let original = parent.clone();
            let old_root = original.root();
            for workers in [1, 2, 4] {
                let mut edits = vec![parent.edit_accounts().unwrap()];
                for partition in (1..workers).rev() {
                    let boundary = changes[partition * changes.len() / workers].0;
                    let right = edits[0].split_off(boundary).unwrap();
                    edits.insert(1, right);
                }
                for (partition, edit) in edits.iter_mut().enumerate() {
                    for (key, value) in &changes[partition * changes.len() / workers
                        ..(partition + 1) * changes.len() / workers]
                    {
                        edit.push(*key, Some(value.as_deref())).unwrap();
                    }
                }
                // Until final sealing, only supplied leaf values have been hashed.
                assert_eq!(
                    edits.iter().map(|edit| edit.metrics.operations).sum::<u64>(),
                    changes.iter().filter(|(_, value)| value.is_some()).count() as u64
                );
                let mut edits = edits.into_iter();
                let mut combined = edits.next().unwrap();
                for right in edits {
                    combined.append(right).unwrap();
                }
                let mut allocated = BTreeMap::new();
                if let Some(root) = &combined.map.root {
                    leaf_addresses(root, true, &mut allocated);
                }
                assert_eq!(
                    allocated.len(),
                    changes.iter().filter(|(_, value)| value.is_some()).count()
                );
                let next = combined.finish().unwrap();
                let mut sealed = BTreeMap::new();
                if let Some(root) = &next.root {
                    leaf_addresses(root, false, &mut sealed);
                }
                assert!(
                    allocated.iter().all(|(key, address)| sealed.get(key) == Some(address)),
                    "sealing must retain every newly allocated leaf, not allocate its replacement"
                );
                let mut expected = records.clone();
                for (key, value) in &changes {
                    if let Some(value) = value {
                        expected.insert(*key, value.clone());
                    } else {
                        expected.remove(key);
                    }
                }
                assert_eq!(next.root.as_ref().map_or(0, |node| node.leaves), expected.len());
                assert_eq!(original.root.as_ref().map_or(0, |node| node.leaves), records.len());
                let entries = expected
                    .iter()
                    .map(|(key, value)| MultiMapEntry { key, value })
                    .collect::<Vec<_>>();
                let expected_root = if COMPACT {
                    compact_multi_map_root(&entries, 64).unwrap()
                } else {
                    multi_map_root(&entries, 64).unwrap()
                };
                assert_eq!(next.root(), expected_root, "pass={pass} workers={workers}");
                assert_eq!(original.root(), old_root);
                if workers == 4 {
                    parent = next;
                    records = expected;
                }
            }
        }
        let mut remove = parent.edit_accounts().unwrap();
        for key in records.keys() {
            remove.push(*key, Some(None)).unwrap();
        }
        let empty = remove.finish().unwrap();
        assert_eq!(empty.root(), RetainedMap::<COMPACT>::new(&[], 64).unwrap().root());
    }

    #[test]
    fn streamed_account_edits_preserve_legacy_roots_and_forks() {
        check::<false>();
    }

    #[test]
    fn streamed_account_edits_preserve_compact_roots_and_forks() {
        check::<true>();
    }

    #[test]
    fn account_edit_rejects_unordered_unchanged_inputs_and_unjoined_ranges() {
        let parent = CompactMultiMapSnapshot::new(&[], 64).unwrap();
        let mut edit = parent.edit_accounts().unwrap();
        edit.push(key(3), None).unwrap();
        assert_eq!(edit.push(key(3), None), Err(CanonicalError::DuplicateKey));
        assert_eq!(edit.finish().unwrap_err(), CanonicalError::DuplicateKey);
        let mut edit = parent.edit_accounts().unwrap();
        edit.push(key(3), None).unwrap();
        assert_eq!(edit.push(key(2), None), Err(CanonicalError::UnsortedKeys));
        assert_eq!(edit.finish().unwrap_err(), CanonicalError::UnsortedKeys);
        let mut left = parent.edit_accounts().unwrap();
        let right = left.split_off(key(3)).unwrap();
        assert_eq!(right.finish().unwrap_err(), CanonicalError::InvalidMultiMapNode);
        assert_eq!(left.push(key(3), Some(Some(&[1]))), Err(CanonicalError::UnsortedKeys));
        assert_eq!(left.finish().unwrap_err(), CanonicalError::UnsortedKeys);
        let mut left = parent.edit_accounts().unwrap();
        let right = left.split_off(key(3)).unwrap();
        left.push(key(1), Some(Some(&[1]))).unwrap();
        left.push(key(4), Some(Some(&[2]))).unwrap();
        assert_eq!(left.append(right), Err(CanonicalError::UnsortedKeys));
        assert_eq!(left.finish().unwrap_err(), CanonicalError::UnsortedKeys);
    }
}
