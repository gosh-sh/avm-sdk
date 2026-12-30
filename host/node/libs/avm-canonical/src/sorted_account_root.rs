use super::*;

/// Verifies an ordered account-map stream using only the open branch path.
/// No leaf value or completed subtree is retained.
pub struct SortedAccountRoot {
    profile: u32,
    last: Option<([u8; 64], NodeHash)>,
    branches: Vec<OpenBranch>,
    metrics: HashMetrics,
}

struct OpenBranch {
    depth: u16,
    children: ChildHashes,
}

impl SortedAccountRoot {
    const KEY_LEN: u16 = 64;
    const LEAF_DEPTH: u16 = 2 * Self::KEY_LEN;

    pub fn new(profile: u32) -> Result<Self, CanonicalError> {
        if !matches!(profile, 1 | 2) {
            return Err(CanonicalError::UnknownDiscriminant);
        }
        Ok(Self { profile, last: None, branches: Vec::new(), metrics: HashMetrics::default() })
    }

    pub fn push(&mut self, key: [u8; 64], value: &[u8]) -> Result<(), CanonicalError> {
        if let Some((previous, hash)) = self.last {
            match previous.cmp(&key) {
                std::cmp::Ordering::Equal => return Err(CanonicalError::DuplicateKey),
                std::cmp::Ordering::Greater => return Err(CanonicalError::UnsortedKeys),
                std::cmp::Ordering::Less => {}
            }
            let differing_byte = previous.iter().zip(key).position(|(&a, b)| a != b).unwrap();
            let depth = 2 * differing_byte as u16
                + u16::from(previous[differing_byte] >> 4 == key[differing_byte] >> 4);
            let (start, subtree) = self.close_branches(&previous, Self::LEAF_DEPTH, hash, depth);
            if self.branches.last().is_none_or(|branch| branch.depth < depth) {
                self.branches.push(OpenBranch { depth, children: [None; 16] });
            }
            let child = self.path(&previous, depth + 1, start, subtree);
            self.branches.last_mut().expect("open branch").children
                [usize::from(nibble_at(&previous, depth))] = Some(child);
        }
        let hash = if self.profile == 2 {
            profile::leaf::<true>(Self::KEY_LEN, &key, value, &mut self.metrics)?
        } else {
            leaf_hash(Self::KEY_LEN, &key, value, &mut self.metrics)?
        };
        self.last = Some((key, hash));
        Ok(())
    }

    pub fn finish(mut self) -> Result<NodeHash, CanonicalError> {
        let Some((key, hash)) = self.last else {
            return Ok(if self.profile == 2 {
                profile::empty::<true>(Self::KEY_LEN, 0, &mut self.metrics)
            } else {
                empty_node_hash(Self::KEY_LEN, 0, &mut self.metrics)
            });
        };
        let (start, subtree) = self.close_branches(&key, Self::LEAF_DEPTH, hash, 0);
        if let Some(mut branch) = self.branches.pop() {
            branch.children[usize::from(nibble_at(&key, 0))] =
                Some(self.path(&key, 1, start, subtree));
            Ok(self.hash_branch(branch))
        } else {
            Ok(self.path(&key, 0, start, subtree))
        }
    }

    fn close_branches(
        &mut self,
        key: &[u8; 64],
        mut start: u16,
        mut subtree: NodeHash,
        keep_through: u16,
    ) -> (u16, NodeHash) {
        while self.branches.last().is_some_and(|branch| branch.depth > keep_through) {
            let mut branch = self.branches.pop().expect("open branch");
            branch.children[usize::from(nibble_at(key, branch.depth))] =
                Some(self.path(key, branch.depth + 1, start, subtree));
            start = branch.depth;
            subtree = self.hash_branch(branch);
        }
        (start, subtree)
    }

    fn hash_branch(&mut self, branch: OpenBranch) -> NodeHash {
        if self.profile == 2 {
            profile::branch::<true>(
                Self::KEY_LEN,
                branch.depth,
                &branch.children,
                &mut self.metrics,
            )
        } else {
            branch_hash(Self::KEY_LEN, branch.depth, &branch.children, &mut self.metrics)
        }
    }

    fn path(&mut self, key: &[u8; 64], start: u16, end: u16, mut hash: NodeHash) -> NodeHash {
        if self.profile == 2 {
            return profile::path(key, Self::KEY_LEN, start, end, hash, &mut self.metrics);
        }
        for depth in (start..end).rev() {
            hash = unary_branch_hash(
                Self::KEY_LEN,
                depth,
                nibble_at(key, depth),
                hash,
                &mut self.metrics,
            );
        }
        hash
    }
}

#[cfg(test)]
#[test]
fn streamed_account_root_matches_both_canonical_profiles() {
    let keys = [[0; 64], [0; 64], [1; 64], [0x10; 64], [0x11; 64], [0xfe; 64]];
    let mut keys = keys;
    keys[1][63] = 1;
    keys[2][0] = 0;
    let entries =
        keys.iter().map(|key| MultiMapEntry { key, value: &key[62..] }).collect::<Vec<_>>();
    for profile in [1, 2] {
        for count in 0..=keys.len() {
            let mut stream = SortedAccountRoot::new(profile).unwrap();
            for entry in &entries[..count] {
                stream.push(entry.key.try_into().unwrap(), entry.value).unwrap();
            }
            assert_eq!(stream.finish(), account_map_root(&entries[..count], 64, profile));
        }
        let mut stream = SortedAccountRoot::new(profile).unwrap();
        stream.push(keys[2], &[]).unwrap();
        assert_eq!(stream.push(keys[2], &[]), Err(CanonicalError::DuplicateKey));
        assert_eq!(stream.push(keys[1], &[]), Err(CanonicalError::UnsortedKeys));
    }
}
