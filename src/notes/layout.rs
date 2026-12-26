//! The directory layout that Git gives a notes tree.
use std::collections::BTreeSet;

use super::{Error, object_error};
use crate::{EntryMode, ObjectFormat, ObjectId, Tree, TreeEntry};

/// One note's path digits and content.
pub(super) struct Leaf {
    pub(super) hex: String,
    pub(super) blob: ObjectId,
}

/// Builds the root tree for sorted `leaves` and its subtrees, children before parents.
///
/// A directory with few notes names each by its remaining digits. Once every next digit has two
/// notes, it splits into subdirectories of two digits, as `git notes` does. A subdirectory from
/// `existing` counts as two notes, so unrelated removals rarely undo a split.
pub(super) fn build(
    format: ObjectFormat,
    leaves: &[Leaf],
    existing: &BTreeSet<String>,
) -> Result<(Tree, Vec<Tree>), Error> {
    let mut subtrees = Vec::new();
    let root = directory(format, leaves, 0, existing, &mut subtrees)?;
    Ok((root, subtrees))
}

/// Builds the tree for `leaves`, which share their first `depth` digits.
fn directory(
    format: ObjectFormat,
    leaves: &[Leaf],
    depth: usize,
    existing: &BTreeSet<String>,
    subtrees: &mut Vec<Tree>,
) -> Result<Tree, Error> {
    let mut entries = Vec::new();
    if splits(leaves, depth, existing) {
        let child = depth + 2;
        for leaves in leaves.chunk_by(|a, b| a.hex[..child] == b.hex[..child]) {
            let tree = directory(format, leaves, child, existing, subtrees)?;
            entries.push(TreeEntry {
                mode: EntryMode::Tree,
                name: leaves[0].hex.as_bytes()[depth..child].to_vec(),
                id: tree.id(),
            });
            subtrees.push(tree);
        }
    } else {
        entries.extend(leaves.iter().map(|leaf| TreeEntry {
            mode: EntryMode::Blob,
            name: leaf.hex.as_bytes()[depth..].to_vec(),
            id: leaf.blob,
        }));
    }

    Tree::new(format, entries).map_err(object_error)
}

fn splits(leaves: &[Leaf], depth: usize, existing: &BTreeSet<String>) -> bool {
    let child = depth + 2;
    if leaves.first().is_none_or(|leaf| leaf.hex.len() <= child) {
        return false;
    }
    let digits: Vec<_> = leaves
        .chunk_by(|a, b| a.hex[..=depth] == b.hex[..=depth])
        .collect();
    digits.len() == 16
        && digits
            .iter()
            .all(|leaves| leaves.len() > 1 || existing.contains(&leaves[0].hex[..child]))
}
