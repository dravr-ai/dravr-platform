// ABOUTME: Union-find over activity indices for session merging, keeping each root's members
// ABOUTME: What a start-window or date-only pairing is checked against before two groups join
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::mem;

/// Minimal union-find over activity indices, path-halving on `find`, that
/// also keeps each root's members (what a start-window or date-only pairing
/// is checked against).
pub(super) struct DisjointSets {
    parent: Vec<usize>,
    members: Vec<Vec<usize>>,
}

impl DisjointSets {
    pub(super) fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
            members: (0..len).map(|index| vec![index]).collect(),
        }
    }

    pub(super) fn find(&mut self, mut index: usize) -> usize {
        while self.parent[index] != index {
            self.parent[index] = self.parent[self.parent[index]];
            index = self.parent[index];
        }
        index
    }

    pub(super) fn union(&mut self, a: usize, b: usize) {
        let (root_a, root_b) = (self.find(a), self.find(b));
        if root_a != root_b {
            let (root, child) = (root_a.min(root_b), root_a.max(root_b));
            self.parent[child] = root;
            let moved = mem::take(&mut self.members[child]);
            self.members[root].extend(moved);
        }
    }

    /// The members of the set `root` heads (`root` as [`Self::find`]
    /// returned it).
    pub(super) fn members_of(&self, root: usize) -> &[usize] {
        &self.members[root]
    }
}
