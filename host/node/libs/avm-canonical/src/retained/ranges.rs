//! Experimental typed attachment to the existing retained address split/join.
//! Implementations are immutable owner-built nodes, never unverified wire data.
use std::sync::Arc;

use super::common_depth;
use super::nibble_at;
use super::CanonicalError;

/// Fixed 64-byte address nodes. Children are sorted unique nibbles at
/// `branch_depth`; a leaf has depth 128. Constructors seal the owner's summary.
pub trait RangeNode: Sized {
    fn key(&self) -> &[u8];
    fn branch_depth(&self) -> u16;
    fn children(&self) -> Option<&[(u8, Arc<Self>)]>;
    fn into_children(self) -> Vec<(u8, Arc<Self>)>;
    fn branch(children: Vec<(u8, Arc<Self>)>, branch_depth: u16, depth: u16) -> Option<Arc<Self>>;
    fn merge_equal(_left: Arc<Self>, _right: Arc<Self>) -> Result<Arc<Self>, CanonicalError> {
        Err(CanonicalError::DuplicateKey)
    }
    fn share_identical() -> bool {
        false
    }
    fn visit() {}
}

#[cfg(test)]
std::thread_local! {
    pub(super) static SPLIT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Retain both sides of one half-open boundary, visiting its path only.
pub fn split<N: RangeNode>(
    node: Option<Arc<N>>,
    key: &[u8; 64],
    depth: u16,
) -> (Option<Arc<N>>, Option<Arc<N>>) {
    #[cfg(test)]
    SPLIT_VISITS.with(|visits| visits.set(visits.get() + 1));
    N::visit();
    let Some(node) = node else { return (None, None) };
    let common = common_depth(node.key(), key, depth, node.branch_depth());
    if common < node.branch_depth() || node.children().is_none() {
        return if node.key() < key.as_slice() { (Some(node), None) } else { (None, Some(node)) };
    }
    let children = node.children().expect("sealed address branch");
    let target = nibble_at(key, node.branch_depth());
    let mut left = Vec::with_capacity(children.len());
    let mut right = Vec::with_capacity(children.len());
    for (nibble, child) in children {
        match nibble.cmp(&target) {
            std::cmp::Ordering::Less => left.push((*nibble, child.clone())),
            std::cmp::Ordering::Greater => right.push((*nibble, child.clone())),
            std::cmp::Ordering::Equal => {
                let (a, b) = split(Some(child.clone()), key, node.branch_depth() + 1);
                if let Some(a) = a {
                    left.push((*nibble, a));
                }
                if let Some(b) = b {
                    right.push((*nibble, b));
                }
            }
        }
    }
    (N::branch(left, node.branch_depth(), depth), N::branch(right, node.branch_depth(), depth))
}

/// Structural union. Disjoint subtrees never visit leaves; the typed owner
/// defines exact duplicate/conflict behavior for overlapping immutable leaves.
pub fn try_join<N: RangeNode>(
    left: Option<Arc<N>>,
    right: Option<Arc<N>>,
    depth: u16,
) -> Result<Option<Arc<N>>, CanonicalError> {
    N::visit();
    let (left, right) = match (left, right) {
        (None, right) => return Ok(right),
        (left, None) => return Ok(left),
        (Some(left), Some(right)) => (left, right),
    };
    if N::share_identical() && Arc::ptr_eq(&left, &right) {
        return Ok(Some(left));
    }
    let common =
        common_depth(left.key(), right.key(), depth, left.branch_depth().min(right.branch_depth()));
    if common == 128 {
        return N::merge_equal(left, right).map(Some);
    }
    let expand = |node: Arc<N>| {
        if node.branch_depth() == common {
            match Arc::try_unwrap(node) {
                Ok(owned) => owned.into_children(),
                Err(node) => node.children().expect("sealed address branch").to_vec(),
            }
        } else {
            vec![(nibble_at(node.key(), common), node)]
        }
    };
    let mut children = expand(left);
    for (nibble, child) in expand(right) {
        match children.binary_search_by_key(&nibble, |(n, _)| *n) {
            Ok(position) => {
                let old = children.remove(position).1;
                children.insert(
                    position,
                    (nibble, try_join(Some(old), Some(child), common + 1)?.unwrap()),
                );
            }
            Err(position) => children.insert(position, (nibble, child)),
        }
    }
    Ok(N::branch(children, common, depth))
}
