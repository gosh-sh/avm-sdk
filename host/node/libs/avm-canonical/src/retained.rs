use std::sync::Arc;

use rayon::prelude::*;

use super::*;

mod dirty;
mod edit;
pub mod ranges;
pub(super) mod source;

pub use edit::AccountMapEdit;

/// Immutable in-memory ownership of canonical multi-map node hashes.
/// Fields are private: only the canonical owner can seal cached node hashes.
#[derive(Clone)]
pub struct RetainedMap<const COMPACT: bool> {
    key_len: u16,
    root: Option<Arc<Node>>,
    empty_root: NodeHash,
}

pub type MultiMapSnapshot = RetainedMap<false>;
pub type CompactMultiMapSnapshot = RetainedMap<true>;

#[derive(Clone, Debug)]
pub struct MultiMapProof {
    nodes: std::collections::BTreeMap<NodeHash, ProofNode>,
}

#[derive(Clone, Debug)]
enum ProofNode {
    Leaf { key: Arc<[u8]>, value: Vec<u8> },
    Branch { depth: u16, child_bitmap: u16, child_hashes: Vec<NodeHash> },
    Path { start_depth: u16, end_depth: u16, packed_path: Vec<u8>, child_hash: NodeHash },
}

impl MultiMapNodeSource for MultiMapProof {
    fn load_node(&self, hash: NodeHash) -> Option<MultiMapNodeView<'_>> {
        Some(match self.nodes.get(&hash)? {
            ProofNode::Leaf { key, value } => MultiMapNodeView::Leaf { key, value },
            ProofNode::Branch { depth, child_bitmap, child_hashes } => MultiMapNodeView::Branch {
                depth: *depth,
                child_bitmap: *child_bitmap,
                child_hashes,
            },
            ProofNode::Path { start_depth, end_depth, packed_path, child_hash } => {
                MultiMapNodeView::Path {
                    start_depth: *start_depth,
                    end_depth: *end_depth,
                    packed_path,
                    child_hash: *child_hash,
                }
            }
        })
    }
}

impl MultiMapProof {
    pub fn node_hashes(&self) -> Vec<NodeHash> {
        record_boundary("avm-canonical.node_hashes");
        self.nodes.keys().copied().collect()
    }
}

impl RetainedMap<true> {
    /// Discloses only requested paths, binding external leaf bytes to this snapshot.
    pub fn proof<'a>(
        &self,
        keys: &[&[u8]],
        value: impl Fn(&[u8]) -> Option<&'a [u8]>,
    ) -> Result<MultiMapProof, CanonicalError> {
        self.proof_paths(keys, value, false)
    }

    /// Archive disclosure also includes sibling paths rebased by an insertion/removal.
    /// Their unchanged cores remain available through the completed parent archive.
    pub fn archive_proof<'a>(
        &self,
        keys: &[&[u8]],
        value: impl Fn(&[u8]) -> Option<&'a [u8]>,
    ) -> Result<MultiMapProof, CanonicalError> {
        self.proof_paths(keys, value, true)
    }

    fn proof_paths<'a>(
        &self,
        keys: &[&[u8]],
        value: impl Fn(&[u8]) -> Option<&'a [u8]>,
        archive_frontier: bool,
    ) -> Result<MultiMapProof, CanonicalError> {
        let function =
            if archive_frontier { "avm-canonical.archive_proof" } else { "avm-canonical.proof" };
        record_boundary(function);
        let mut metrics = HashMetrics::default();
        let result = (|| {
            let mut nodes = std::collections::BTreeMap::new();
            for key in keys {
                if key.len() != usize::from(self.key_len) {
                    return Err(CanonicalError::WrongKeyLength);
                }
                let mut current = self.root.as_deref();
                while let Some(node) = current {
                    let core_hash = node.core_hash;
                    disclose_path(node, &mut nodes);
                    if archive_frontier && !nodes.contains_key(&core_hash) {
                        if let NodeKind::Branch(children) = &node.kind {
                            for (_, child) in children {
                                disclose_path(child, &mut nodes);
                            }
                        }
                    }
                    if let std::collections::btree_map::Entry::Vacant(slot) = nodes.entry(core_hash)
                    {
                        slot.insert(match &node.kind {
                            NodeKind::Leaf => {
                                let bytes =
                                    value(&node.key).ok_or(CanonicalError::MissingMultiMapNode)?;
                                if profile::leaf::<true>(
                                    self.key_len,
                                    &node.key,
                                    bytes,
                                    &mut metrics,
                                )? != core_hash
                                {
                                    return Err(CanonicalError::InvalidMultiMapNode);
                                }
                                ProofNode::Leaf { key: node.key.clone(), value: bytes.to_vec() }
                            }
                            NodeKind::Branch(children) => ProofNode::Branch {
                                depth: node.branch_depth,
                                child_bitmap: children.iter().fold(0, |bits, (n, _)| bits | 1 << n),
                                child_hashes: children
                                    .iter()
                                    .map(|(_, child)| child.hash)
                                    .collect(),
                            },
                            NodeKind::Opaque => return Err(CanonicalError::MissingMultiMapNode),
                        });
                    }
                    if !(node.depth..node.branch_depth)
                        .all(|at| nibble_at(key, at) == nibble_at(&node.key, at))
                    {
                        break;
                    }
                    current = match &node.kind {
                        NodeKind::Branch(children) => {
                            let nibble = nibble_at(key, node.branch_depth);
                            children
                                .iter()
                                .find(|(n, _)| *n == nibble)
                                .map(|(_, child)| child.as_ref())
                        }
                        _ => None,
                    };
                }
            }
            Ok(MultiMapProof { nodes })
        })();
        record_hash_metrics(function, metrics);
        record_error_result(function, result)
    }
}

fn disclose_path(node: &Node, nodes: &mut std::collections::BTreeMap<NodeHash, ProofNode>) {
    if node.depth == node.branch_depth {
        return;
    }
    nodes.entry(node.hash).or_insert_with(|| {
        let mut packed =
            Vec::with_capacity(usize::from((node.branch_depth - node.depth).div_ceil(2)));
        let mut at = node.depth;
        while at < node.branch_depth {
            let high = nibble_at(&node.key, at);
            at += 1;
            let low = if at < node.branch_depth { nibble_at(&node.key, at) } else { 0 };
            at += 1;
            packed.push(high << 4 | low);
        }
        ProofNode::Path {
            start_depth: node.depth,
            end_depth: node.branch_depth,
            packed_path: packed,
            child_hash: node.core_hash,
        }
    });
}

impl<const COMPACT: bool> std::fmt::Debug for RetainedMap<COMPACT> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct(if COMPACT { "CompactMultiMapSnapshot" } else { "MultiMapSnapshot" })
            .field("key_len", &self.key_len)
            .field("root", &self.root())
            .finish()
    }
}

impl<const COMPACT: bool> PartialEq for RetainedMap<COMPACT> {
    fn eq(&self, other: &Self) -> bool {
        self.key_len == other.key_len && self.root() == other.root()
    }
}

impl<const COMPACT: bool> Eq for RetainedMap<COMPACT> {}

impl<const COMPACT: bool> Drop for RetainedMap<COMPACT> {
    fn drop(&mut self) {
        if let Some(root) = self.root.take() {
            drop_tree(root, worker_limit());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    depth: u16,
    hash: NodeHash,
    key: Arc<[u8]>,
    branch_depth: u16,
    kind: NodeKind,
    // Compact paths retain this one hash inline; only legacy unary ancestors
    // need the variable-length cache below.
    core_hash: NodeHash,
    path_hashes: Vec<NodeHash>,
    leaves: usize,
    dirty: Option<dirty::Pending>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NodeKind {
    Leaf,
    Branch(Vec<(u8, Arc<Node>)>),
    // An undisclosed edge in a transient external-source proof, never a snapshot.
    Opaque,
}

impl Node {
    fn take_links(&mut self, pending: &mut Vec<Arc<Node>>) {
        if let NodeKind::Branch(children) = std::mem::replace(&mut self.kind, NodeKind::Leaf) {
            pending.extend(children.into_iter().map(|(_, child)| child));
        }
        if let Some(dirty) = &mut self.dirty {
            if let Some(original) = dirty.original.take() {
                pending.push(original);
            }
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let mut pending = Vec::new();
        self.take_links(&mut pending);
        while let Some(node) = pending.pop() {
            if let Ok(mut node) = Arc::try_unwrap(node) {
                node.take_links(&mut pending);
            }
        }
    }
}

impl<const COMPACT: bool> RetainedMap<COMPACT> {
    const APPLY_FUNCTION: &'static str =
        if COMPACT { "avm-canonical.account_map_apply" } else { "avm-canonical.multi_map_apply" };
    const ROOT_FUNCTION: &'static str =
        if COMPACT { "avm-canonical.account_map_root" } else { "avm-canonical.multi_map_root" };

    pub fn new(entries: &[MultiMapEntry<'_>], key_len: u16) -> Result<Self, CanonicalError> {
        record_boundary(Self::ROOT_FUNCTION);
        let mut comparisons = 0;
        let mut metrics = HashMetrics::default();
        let result = (|| {
            total_depth(key_len)?;
            validate_entries(entries, key_len, &mut comparisons)?;
            let empty_root = profile::empty::<COMPACT>(key_len, 0, &mut metrics);
            let root = update_indexed::<_, false, COMPACT>(
                None,
                UpdateSlice {
                    get: &|index: usize| MultiMapUpdate {
                        key: entries[index].key,
                        value: Some(entries[index].value),
                    },
                    start: 0,
                    end: entries.len(),
                },
                key_len,
                0,
                worker_limit(),
                &mut metrics,
            )?;
            Ok(Self { key_len, root, empty_root })
        })();
        record_hash_metrics(Self::ROOT_FUNCTION, metrics);
        record_counter(Self::ROOT_FUNCTION, COMPARISON_COUNTER, comparisons);
        record_error_result(Self::ROOT_FUNCTION, result)
    }

    pub fn root(&self) -> NodeHash {
        self.root.as_ref().map_or(self.empty_root, |node| node.hash)
    }

    /// Cached cardinality of this immutable snapshot, including after a crop.
    pub fn entry_count(&self) -> usize {
        self.root.as_ref().map_or(0, |node| node.leaves)
    }

    pub fn apply(&self, updates: &[MultiMapUpdate<'_>]) -> Result<Self, CanonicalError> {
        self.apply_indexed(updates.len(), |index| updates[index])
    }

    /// Reads the caller's canonical leaf input directly, without a locator copy.
    pub fn apply_indexed<'a>(
        &self,
        count: usize,
        get: impl Fn(usize) -> MultiMapUpdate<'a> + Sync,
    ) -> Result<Self, CanonicalError> {
        record_boundary(Self::APPLY_FUNCTION);
        let mut metrics = HashMetrics::default();
        let mut comparisons = 0u64;
        let result = (|| {
            let mut previous_key: Option<&[u8]> = None;
            let mut order_error = None;
            let mut value_overflow = false;
            for index in 0..count {
                let update = get(index);
                comparisons = comparisons.saturating_add(1);
                if update.key.len() != usize::from(self.key_len) {
                    return Err(CanonicalError::WrongKeyLength);
                }
                if let Some(previous) = previous_key {
                    if order_error.is_none() {
                        comparisons = comparisons.saturating_add(1);
                        order_error = match previous.cmp(update.key) {
                            std::cmp::Ordering::Less => None,
                            std::cmp::Ordering::Equal => Some(CanonicalError::DuplicateKey),
                            std::cmp::Ordering::Greater => Some(CanonicalError::UnsortedKeys),
                        };
                    }
                }
                previous_key = Some(update.key);
                if let Some(value) = update.value {
                    value_overflow |= u32::try_from(value.len()).is_err();
                }
            }
            // All key widths precede order errors; value lengths follow both.
            if let Some(error) = order_error {
                return Err(error);
            }
            if value_overflow {
                return Err(CanonicalError::IntegerOverflow);
            }
            let mut pending = update_indexed::<_, true, COMPACT>(
                self.root.as_ref(),
                UpdateSlice { get: &get, start: 0, end: count },
                self.key_len,
                0,
                worker_limit(),
                &mut metrics,
            )?;
            if self.key_len > 129 {
                pending = pending
                    .map(|root| {
                        dirty::finish_with::<_, _, COMPACT>(
                            root,
                            &get,
                            self.key_len,
                            &mut metrics,
                            |_, _| Ok(()),
                        )
                    })
                    .transpose()?;
            } else if let Some(root) = &mut pending {
                dirty::finish::<_, COMPACT>(
                    root,
                    &get,
                    self.key_len,
                    0,
                    worker_limit(),
                    &mut metrics,
                )?;
            }
            let root = pending;
            Ok(Self { key_len: self.key_len, root, empty_root: self.empty_root })
        })();
        record_hash_metrics(Self::APPLY_FUNCTION, metrics);
        record_counter(Self::APPLY_FUNCTION, COMPARISON_COUNTER, comparisons);
        record_error_result(Self::APPLY_FUNCTION, result)
    }
}

fn worker_limit() -> usize {
    rayon::current_thread_index()
        .map_or(1, |_| rayon::current_num_threads())
        .min(PARALLEL_ROOT_MAX_WORKERS)
}

fn common_depth(a: &[u8], b: &[u8], mut depth: u16, end: u16) -> u16 {
    if depth == end {
        return end;
    }
    if depth < end && depth & 1 != 0 {
        if (a[usize::from(depth / 2)] ^ b[usize::from(depth / 2)]) & 15 != 0 {
            return depth;
        }
        depth += 1;
    }
    let start = usize::from(depth / 2);
    let stop = usize::from(end / 2);
    if a[start..stop] != b[start..stop] {
        let offset = a[start..stop].iter().zip(&b[start..stop]).position(|(a, b)| a != b).unwrap();
        let differing = a[start + offset] ^ b[start + offset];
        return (start + offset) as u16 * 2 + u16::from(differing < 16);
    }
    depth = end & !1;
    if depth < end && a[stop] >> 4 == b[stop] >> 4 {
        depth += 1;
    }
    depth
}

fn drop_tree(node: Arc<Node>, workers: usize) {
    drop_tree_with_observer(node, workers, &|| ());
}

fn drop_tree_with_observer<F, G>(node: Arc<Node>, workers: usize, enter: &F)
where
    F: Fn() -> G + Sync,
{
    if workers < 2 || node.leaves < PARALLEL_ROOT_MIN_ENTRIES {
        let _guard = enter();
        drop(node);
        return;
    }
    let Ok(mut node) = Arc::try_unwrap(node) else {
        return;
    };
    if let NodeKind::Branch(children) = std::mem::replace(&mut node.kind, NodeKind::Leaf) {
        let count = children.len();
        let chunk_size = count.div_ceil(workers);
        let partitions = count.div_ceil(chunk_size);
        let mut slots: [Option<Arc<Node>>; 16] = Default::default();
        for (slot, (_, child)) in slots.iter_mut().zip(children) {
            *slot = Some(child);
        }
        // Join before returning: reclamation stays inside the measured operation.
        slots[..count].par_chunks_mut(chunk_size).enumerate().for_each(|(index, chunk)| {
            let budget = workers / partitions + usize::from(index < workers % partitions);
            for slot in chunk {
                drop_tree_with_observer(slot.take().unwrap(), budget, enter);
            }
        });
    }
}

fn rebase<const COMPACT: bool>(
    node: &Arc<Node>,
    key_len: u16,
    depth: u16,
    metrics: &mut HashMetrics,
) -> Arc<Node> {
    if node.depth == depth {
        return node.clone();
    }
    if COMPACT {
        return seal::<true>(
            node.key.clone(),
            node.branch_depth,
            node.kind.clone(),
            node.core_hash,
            key_len,
            depth,
            metrics,
        );
    }
    let cached_end = usize::from(node.branch_depth - depth.max(node.depth));
    let mut hashes = node.path_hashes[..cached_end].to_vec();
    let mut hash = hashes.last().copied().unwrap_or(node.core_hash);
    for at in (depth..node.depth).rev() {
        hash = unary_branch_hash(key_len, at, nibble_at(&node.key, at), hash, metrics);
        hashes.push(hash);
    }
    Arc::new(Node {
        depth,
        hash,
        key: node.key.clone(),
        branch_depth: node.branch_depth,
        kind: node.kind.clone(),
        core_hash: node.core_hash,
        path_hashes: hashes,
        leaves: node.leaves,
        dirty: None,
    })
}

fn seal<const COMPACT: bool>(
    key: Arc<[u8]>,
    branch_depth: u16,
    kind: NodeKind,
    mut hash: NodeHash,
    key_len: u16,
    depth: u16,
    metrics: &mut HashMetrics,
) -> Arc<Node> {
    let leaves = match &kind {
        NodeKind::Leaf => 1,
        NodeKind::Branch(children) => children.iter().map(|(_, child)| child.leaves).sum(),
        NodeKind::Opaque => 0,
    };
    let core_hash = hash;
    let mut hashes =
        Vec::with_capacity(if COMPACT { 0 } else { usize::from(branch_depth - depth) });
    if COMPACT {
        hash = profile::path(&key, key_len, depth, branch_depth, hash, metrics);
    } else {
        for at in (depth..branch_depth).rev() {
            hash = unary_branch_hash(key_len, at, nibble_at(&key, at), hash, metrics);
            hashes.push(hash);
        }
    }
    Arc::new(Node {
        depth,
        hash,
        key,
        branch_depth,
        kind,
        core_hash,
        path_hashes: hashes,
        leaves,
        dirty: None,
    })
}

#[cfg(test)]
fn update(
    previous: Option<&Arc<Node>>,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    depth: u16,
    worker_limit: usize,
    metrics: &mut HashMetrics,
) -> Result<Option<Arc<Node>>, CanonicalError> {
    update_profile::<false>(previous, updates, key_len, depth, worker_limit, metrics)
}

#[cfg(test)]
fn update_profile<const COMPACT: bool>(
    previous: Option<&Arc<Node>>,
    updates: &[MultiMapUpdate<'_>],
    key_len: u16,
    depth: u16,
    worker_limit: usize,
    metrics: &mut HashMetrics,
) -> Result<Option<Arc<Node>>, CanonicalError> {
    update_indexed::<_, false, COMPACT>(
        previous,
        UpdateSlice { get: &|index| updates[index], start: 0, end: updates.len() },
        key_len,
        depth,
        worker_limit,
        metrics,
    )
}

struct UpdateSlice<'f, F> {
    get: &'f F,
    start: usize,
    end: usize,
}

impl<F> Copy for UpdateSlice<'_, F> {}
impl<F> Clone for UpdateSlice<'_, F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'f, F> UpdateSlice<'f, F> {
    fn len(&self) -> usize {
        self.end - self.start
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }

    fn slice(self, start: usize, end: usize) -> Self {
        Self { get: self.get, start: self.start + start, end: self.start + end }
    }

    fn at<'a>(&self, index: usize) -> MultiMapUpdate<'a>
    where
        F: Fn(usize) -> MultiMapUpdate<'a>,
    {
        (self.get)(self.start + index)
    }
}

enum UpdateTask<'f, F> {
    Visit {
        previous: Option<Arc<Node>>,
        updates: UpdateSlice<'f, F>,
        depth: u16,
        workers: usize,
    },
    Combine {
        previous: Option<Arc<Node>>,
        depth: u16,
        branch_depth: u16,
        changes: usize,
        nibbles: [u8; 16],
        count: usize,
    },
}

fn update_indexed<'a, F, const DEFER: bool, const COMPACT: bool>(
    previous: Option<&Arc<Node>>,
    updates: UpdateSlice<'_, F>,
    key_len: u16,
    depth: u16,
    worker_limit: usize,
    metrics: &mut HashMetrics,
) -> Result<Option<Arc<Node>>, CanonicalError>
where
    F: Fn(usize) -> MultiMapUpdate<'a> + Sync,
{
    if updates.is_empty() {
        return Ok(previous.cloned());
    }
    let end = total_depth(key_len)?;
    let mut tasks = vec![UpdateTask::Visit {
        previous: previous.cloned(),
        updates,
        depth,
        workers: worker_limit,
    }];
    let mut results: Vec<Option<Arc<Node>>> = Vec::new();
    while let Some(task) = tasks.pop() {
        let UpdateTask::Visit { previous, updates, depth, workers } = task else {
            let UpdateTask::Combine { previous, depth, branch_depth, changes, nibbles, count } =
                task
            else {
                unreachable!()
            };
            let offset =
                results.len().checked_sub(count).ok_or(CanonicalError::InvalidMultiMapNode)?;
            let mut children = Vec::with_capacity(count);
            for (nibble, child) in nibbles.into_iter().zip(results.drain(offset..)) {
                if let Some(child) = child {
                    children.push((nibble, child));
                }
            }
            results.push(combine_update::<DEFER, COMPACT>(
                previous.as_ref(),
                children,
                changes,
                key_len,
                depth,
                branch_depth,
                metrics,
            )?);
            continue;
        };
        if updates.is_empty() {
            results.push(previous);
            continue;
        }
        if previous.as_ref().is_some_and(|node| matches!(node.kind, NodeKind::Opaque)) {
            return Err(CanonicalError::InvalidMultiMapNode);
        }
        let first = updates.at(0).key;
        let mut branch_depth = if updates.len() == 1 {
            end
        } else {
            common_depth(first, updates.at(updates.len() - 1).key, depth, end)
        };
        if let Some(node) = &previous {
            branch_depth = branch_depth.min(node.branch_depth);
            if first != node.key.as_ref() {
                branch_depth = common_depth(first, &node.key, depth, branch_depth);
            }
        }
        if branch_depth == end {
            let Some(value) = updates.at(0).value else {
                results.push(None);
                continue;
            };
            let key = previous.as_ref().map_or_else(|| Arc::from(first), |node| node.key.clone());
            if DEFER {
                results.push(Some(dirty::pending(
                    previous.as_ref(),
                    key,
                    branch_depth,
                    NodeKind::Leaf,
                    Some(updates.start),
                    1,
                    depth,
                )));
                continue;
            }
            let core_hash = profile::leaf::<COMPACT>(key_len, first, value, metrics)?;
            if previous.as_ref().is_some_and(|node| node.core_hash == core_hash) {
                results.push(previous);
            } else {
                results.push(Some(seal::<COMPACT>(
                    key,
                    branch_depth,
                    NodeKind::Leaf,
                    core_hash,
                    key_len,
                    depth,
                    metrics,
                )));
            }
            continue;
        }

        let mut old: [Option<Arc<Node>>; 16] = Default::default();
        if let Some(node) = &previous {
            if node.branch_depth == branch_depth {
                let NodeKind::Branch(children) = &node.kind else {
                    return Err(CanonicalError::InvalidMultiMapNode);
                };
                for (nibble, child) in children {
                    old[usize::from(*nibble)] = Some(child.clone());
                }
            } else {
                old[usize::from(nibble_at(&node.key, branch_depth))] = Some(if DEFER {
                    node.clone()
                } else {
                    rebase::<COMPACT>(node, key_len, branch_depth + 1, metrics)
                });
            }
        }
        let mut groups: [_; 16] = std::array::from_fn(|_| (0u8, updates.slice(0, 0), None));
        let mut group_count = 0;
        let mut start = 0;
        for (nibble, child) in old.into_iter().enumerate() {
            let first = start;
            while start < updates.len()
                && usize::from(nibble_at(updates.at(start).key, branch_depth)) == nibble
            {
                start += 1;
            }
            if start != first || child.is_some() {
                groups[group_count] = (nibble as u8, updates.slice(first, start), child);
                group_count += 1;
            }
        }
        let useful_workers = workers.min(updates.len() / PARALLEL_ROOT_MIN_ENTRIES_PER_WORKER);
        if updates.len() >= PARALLEL_ROOT_MIN_ENTRIES
            && useful_workers >= 2
            && groups[..group_count].iter().filter(|(_, changes, _)| !changes.is_empty()).count()
                >= 2
        {
            // Recursive parallel forks consume the caller's budget. Serial trie depth
            // lives on the heap, including adversarial chains of actual branches.
            let budget = (useful_workers / 2).max(1);
            let child_results = groups[..group_count]
                .par_iter()
                .map(|(nibble, changes, child)| {
                    let mut work = HashMetrics::default();
                    let result = update_indexed::<_, DEFER, COMPACT>(
                        child.as_ref(),
                        *changes,
                        key_len,
                        branch_depth + 1,
                        budget,
                        &mut work,
                    );
                    (*nibble, result, work)
                })
                .collect::<Vec<_>>();
            let mut children = Vec::with_capacity(group_count);
            let mut error = None;
            for (nibble, result, work) in child_results {
                metrics.merge(work);
                match result {
                    Ok(Some(child)) => children.push((nibble, child)),
                    Ok(None) => {}
                    Err(e) => {
                        error.get_or_insert(e);
                    }
                }
            }
            if let Some(error) = error {
                return Err(error);
            }
            results.push(combine_update::<DEFER, COMPACT>(
                previous.as_ref(),
                children,
                updates.len(),
                key_len,
                depth,
                branch_depth,
                metrics,
            )?);
        } else {
            let nibbles = std::array::from_fn(|i| groups[i].0);
            tasks.push(UpdateTask::Combine {
                previous,
                depth,
                branch_depth,
                changes: updates.len(),
                nibbles,
                count: group_count,
            });
            for (_, changes, child) in groups.into_iter().take(group_count).rev() {
                tasks.push(UpdateTask::Visit {
                    previous: child,
                    updates: changes,
                    depth: branch_depth + 1,
                    workers,
                });
            }
        }
    }
    results.pop().ok_or(CanonicalError::InvalidMultiMapNode)
}

fn combine_update<const DEFER: bool, const COMPACT: bool>(
    previous: Option<&Arc<Node>>,
    mut children: Vec<(u8, Arc<Node>)>,
    changes: usize,
    key_len: u16,
    depth: u16,
    branch_depth: u16,
    metrics: &mut HashMetrics,
) -> Result<Option<Arc<Node>>, CanonicalError> {
    if children.is_empty() {
        return Ok(None);
    }
    if children.len() == 1 {
        return Ok(Some(if DEFER {
            children.pop().unwrap().1
        } else {
            rebase::<COMPACT>(&children[0].1, key_len, depth, metrics)
        }));
    }
    if let Some(node) = previous {
        if node.branch_depth == branch_depth {
            if let NodeKind::Branch(old) = &node.kind {
                if old.len() == children.len()
                    && old.iter().zip(&children).all(|((a, x), (b, y))| a == b && Arc::ptr_eq(x, y))
                {
                    return Ok(Some(node.clone()));
                }
            }
        }
    }
    if DEFER {
        return Ok(Some(dirty::pending(
            previous,
            children[0].1.key.clone(),
            branch_depth,
            NodeKind::Branch(children),
            None,
            changes,
            depth,
        )));
    }
    let mut hashes = [None; 16];
    for (nibble, child) in &children {
        hashes[usize::from(*nibble)] = Some(child.hash);
    }
    let core_hash = profile::branch::<COMPACT>(key_len, branch_depth, &hashes, metrics);
    let key = children[0].1.key.clone();
    Ok(Some(seal::<COMPACT>(
        key,
        branch_depth,
        NodeKind::Branch(children),
        core_hash,
        key_len,
        depth,
        metrics,
    )))
}

pub(super) fn compact_root(
    entries: &[MultiMapEntry<'_>],
    key_len: u16,
    metrics: &mut HashMetrics,
    comparisons: &mut u64,
) -> Result<NodeHash, CanonicalError> {
    total_depth(key_len)?;
    validate_entries(entries, key_len, comparisons)?;
    if entries.is_empty() {
        return Ok(profile::empty::<true>(key_len, 0, metrics));
    }
    let root = update_indexed::<_, false, true>(
        None,
        UpdateSlice {
            get: &|index: usize| MultiMapUpdate {
                key: entries[index].key,
                value: Some(entries[index].value),
            },
            start: 0,
            end: entries.len(),
        },
        key_len,
        0,
        worker_limit(),
        metrics,
    )?;
    let root = root.ok_or(CanonicalError::InvalidMultiMapNode)?;
    let hash = root.hash;
    drop_tree(root, worker_limit());
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn archive_frontier_covers_rebased_siblings_without_exporting_untouched_leaves() {
        let old_key = [0x11; 33];
        let mut new_key = old_key;
        new_key[1] = 0x21;
        let parent =
            CompactMultiMapSnapshot::new(&[MultiMapEntry { key: &old_key, value: &[1] }], 33)
                .unwrap();
        let old = parent.proof(&[&old_key], |_| Some(&[1][..])).unwrap();
        let next = parent.apply(&[MultiMapUpdate { key: &new_key, value: Some(&[2]) }]).unwrap();
        let lookup = |key: &[u8]| {
            if key == old_key {
                Some(&[1][..])
            } else if key == new_key {
                Some(&[2][..])
            } else {
                None
            }
        };
        let sparse = next.proof(&[&new_key], lookup).unwrap();
        let archive = next.archive_proof(&[&new_key], lookup).unwrap();
        let complete = next.proof(&[&old_key, &new_key], lookup).unwrap();
        assert!(complete
            .node_hashes()
            .iter()
            .any(|hash| old.load_node(*hash).is_none() && sparse.load_node(*hash).is_none()));
        assert!(complete
            .node_hashes()
            .iter()
            .all(|hash| old.load_node(*hash).is_some() || archive.load_node(*hash).is_some()));
        assert_eq!(
            archive.nodes.values().filter(|node| matches!(node, ProofNode::Leaf { .. })).count(),
            1
        );
        assert_eq!(
            next.root(),
            complete.nodes.keys().find(|hash| **hash == next.root()).copied().unwrap()
        );
        assert_eq!(
            parent.root(),
            old.node_hashes().into_iter().find(|hash| *hash == parent.root()).unwrap()
        );
        assert!(next.archive_proof(&[&new_key], |_| Some(&[3][..])).is_err());
    }

    #[test]
    fn common_prefix_preserves_partial_byte_boundaries() {
        let a = [0x17, 0x29, 0x46, 0xf3];
        for changed in 0..=a.len() * 8 {
            let mut b = a;
            if changed < a.len() * 8 {
                b[changed / 8] ^= 1 << (changed % 8);
            }
            for start in 0..=8 {
                for end in start..=8 {
                    let mut expected = start;
                    while expected < end && nibble_at(&a, expected) == nibble_at(&b, expected) {
                        expected += 1;
                    }
                    assert_eq!(common_depth(&a, &b, start, end), expected);
                }
            }
        }
    }

    #[test]
    fn retained_key_width_errors_match_canonical_root_precedence() {
        let wrong_length = [MultiMapEntry { key: &[1], value: &[2] }];
        for entries in [&[][..], &wrong_length[..]] {
            for width in [0x8000, u16::MAX] {
                assert_eq!(
                    MultiMapSnapshot::new(entries, width).unwrap_err(),
                    multi_map_root(entries, width).unwrap_err()
                );
            }
        }
    }

    #[test]
    fn indexed_validation_reads_each_descriptor_once_and_preserves_error_precedence() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        let cases = [
            ([&[1, 0][..], &[1, 0][..], &[2, 0][..]], CanonicalError::DuplicateKey),
            ([&[2, 0][..], &[1, 0][..], &[1, 0][..]], CanonicalError::UnsortedKeys),
            ([&[1, 0][..], &[1, 0][..], &[2][..]], CanonicalError::WrongKeyLength),
            ([&[2, 0][..], &[1, 0][..], &[2][..]], CanonicalError::WrongKeyLength),
        ];
        for (keys, expected) in cases {
            let visits = AtomicUsize::new(0);
            let get = |index: usize| {
                visits.fetch_add(1, Ordering::Relaxed);
                MultiMapUpdate { key: keys[index], value: Some(&[3]) }
            };
            let parent = MultiMapSnapshot::new(&[], 2).unwrap();
            let root = parent.root();
            assert_eq!(parent.apply_indexed(keys.len(), get).unwrap_err(), expected);
            assert_eq!(visits.load(Ordering::Relaxed), keys.len());
            assert_eq!(parent.root(), root);
            visits.store(0, Ordering::Relaxed);
            let parent = super::RetainedMap::<true>::new(&[], 2).unwrap();
            let root = parent.root();
            assert_eq!(parent.apply_indexed(keys.len(), get).unwrap_err(), expected);
            assert_eq!(visits.load(Ordering::Relaxed), keys.len());
            assert_eq!(parent.root(), root);
        }
    }

    fn check(map: &BTreeMap<Vec<u8>, Vec<u8>>, cached: &MultiMapSnapshot, key_len: u16) {
        let entries =
            map.iter().map(|(key, value)| MultiMapEntry { key, value }).collect::<Vec<_>>();
        assert_eq!(cached.root(), multi_map_root(&entries, key_len).unwrap());
    }

    #[test]
    fn retained_inserts_replaces_deletes_and_forks_match_full_root() {
        let mut map = BTreeMap::new();
        let mut cached = MultiMapSnapshot::new(&[], 2).unwrap();
        for pass in 0..16u16 {
            let changes = (0..32u16)
                .map(|i| {
                    let key = ((i * 2053 + pass * 17) % 65521).to_be_bytes().to_vec();
                    let value = (i % 5 != pass % 5).then(|| vec![pass as u8; usize::from(i % 7)]);
                    (key, value)
                })
                .collect::<BTreeMap<_, _>>();
            let updates = changes
                .iter()
                .map(|(key, value)| MultiMapUpdate { key, value: value.as_deref() })
                .collect::<Vec<_>>();
            let parent = cached.clone();
            let parent_root = parent.root();
            cached = cached.apply(&updates).unwrap();
            for (key, value) in &changes {
                if let Some(value) = value {
                    map.insert(key.clone(), value.clone());
                } else {
                    map.remove(key);
                }
            }
            check(&map, &cached, 2);
            assert_eq!(parent.root(), parent_root);
            assert_eq!(parent.apply(&updates).unwrap(), cached);
        }
        let deletes = map.keys().map(|key| MultiMapUpdate { key, value: None }).collect::<Vec<_>>();
        let empty = cached.apply(&deletes).unwrap();
        assert_eq!(empty.root(), MultiMapSnapshot::new(&[], 2).unwrap().root());
    }

    #[test]
    fn retained_unchanged_subtrees_are_shared_and_sparse_hash_work_is_bounded() {
        let keys = (0..4096u16).map(u16::to_be_bytes).collect::<Vec<_>>();
        let entries =
            keys.iter().map(|key| MultiMapEntry { key, value: &[17; 16] }).collect::<Vec<_>>();
        let cached = MultiMapSnapshot::new(&entries, 2).unwrap();
        let no_op = cached.apply(&[]).unwrap();
        assert!(Arc::ptr_eq(cached.root.as_ref().unwrap(), no_op.root.as_ref().unwrap()));
        let mut metrics = HashMetrics::default();
        let updates = [MultiMapUpdate { key: &keys[23], value: Some(&[18; 16]) }];
        let next = update(cached.root.as_ref(), &updates, 2, 0, 1, &mut metrics).unwrap();
        assert!(metrics.operations <= 5, "one leaf and its four ancestors only");
        let next = MultiMapSnapshot { key_len: 2, root: next, empty_root: cached.empty_root };
        let mut expected = entries;
        expected[23].value = &[18; 16];
        assert_eq!(next.root(), multi_map_root(&expected, 2).unwrap());
    }

    #[test]
    fn retained_insert_does_not_rehash_the_old_leafs_compressed_path() {
        let first = [0x11; 64];
        let mut second = first;
        second[1] = 0x12;
        let cached =
            MultiMapSnapshot::new(&[MultiMapEntry { key: &first, value: &[17; 16] }], 64).unwrap();
        let mut metrics = HashMetrics::default();
        let changes = [MultiMapUpdate { key: &second, value: Some(&[19; 16]) }];
        let next = update(cached.root.as_ref(), &changes, 64, 0, 1, &mut metrics).unwrap();
        assert_eq!(metrics.operations, 129, "only the new leaf and its 128 ancestors");
        let expected = [
            MultiMapEntry { key: &first, value: &[17; 16] },
            MultiMapEntry { key: &second, value: &[19; 16] },
        ];
        assert_eq!(next.unwrap().hash, multi_map_root(&expected, 64).unwrap());
    }

    #[test]
    fn retained_reclamation_joins_and_preserves_shared_snapshots() {
        let keys = (0..4096u16).map(u16::to_be_bytes).collect::<Vec<_>>();
        let entries =
            keys.iter().map(|key| MultiMapEntry { key, value: &[17; 16] }).collect::<Vec<_>>();
        let cached = MultiMapSnapshot::new(&entries, 2).unwrap();
        assert_eq!(cached.root.as_ref().unwrap().leaves, entries.len());
        let fork = cached.clone();
        let root = fork.root();
        let mut weak_nodes = Vec::new();
        fn observe(node: &Arc<Node>, output: &mut Vec<std::sync::Weak<Node>>) {
            output.push(Arc::downgrade(node));
            if let NodeKind::Branch(children) = &node.kind {
                for (_, child) in children {
                    observe(child, output);
                }
            }
        }
        observe(cached.root.as_ref().unwrap(), &mut weak_nodes);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        pool.install(|| drop(cached));
        assert_eq!(fork.root(), root);
        assert!(weak_nodes.iter().all(|node| node.upgrade().is_some()));
        pool.install(|| drop(fork));
        assert!(weak_nodes.iter().all(|node| node.upgrade().is_none()));
    }

    #[test]
    fn retained_reclamation_respects_a_budget_smaller_than_the_pool() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        struct Active<'a>(&'a AtomicUsize);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let keys = (0..4096u16).map(u16::to_be_bytes).collect::<Vec<_>>();
        let entries =
            keys.iter().map(|key| MultiMapEntry { key, value: &[17; 16] }).collect::<Vec<_>>();
        let mut cached = MultiMapSnapshot::new(&entries, 2).unwrap();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let enter = || {
            peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(5));
            Active(&active)
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        pool.install(|| drop_tree_with_observer(cached.root.take().unwrap(), 2, &enter));
        assert!(peak.load(Ordering::SeqCst) <= 2);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }
}
