use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

use super::memory::Memory;
use super::{ConflictKind, TreeConflict, TreeError, TreeMerge, TreeOptions};
use crate::{EntryMode, ObjectId, Objects, TreeValue};

type Leaves = BTreeMap<Vec<u8>, TreeValue>;
type Renames = BTreeMap<Vec<u8>, Vec<u8>>;
type DirectoryMoves = BTreeMap<Vec<u8>, DirectoryMove>;

/// Where a directory went that one side emptied by renaming its files.
struct DirectoryMove {
    /// The directory that received the most files, or `None` for a tie.
    to: Option<Vec<u8>>,
    /// Whether the files directly in it went to several directories.
    split: bool,
}

/// Rename inference and traversal policy for [`Objects::merge_trees`].
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct TreeMergeOptions {
    /// Path-based merge and content bounds.
    pub trees: TreeOptions,
    /// Rename similarity and candidate policy; copy selection is always disabled.
    pub renames: crate::rewrites::Options,
    /// Bounds applied separately to each base-to-side rename comparison.
    pub rename_limits: crate::rewrites::Limits,
}

/// Rename-aware computation failed without installing any generated objects.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RenameError {
    /// Traversal, content comparison or generated tree construction failed.
    #[error("merging renamed tree entries")]
    Tree(#[from] TreeError),
    /// Existing rewrite inference could not complete.
    #[error("inferring merge renames")]
    Inference(#[from] crate::tree_diff::Error),
    /// Candidate limits skipped inexact inference; a deletion/addition approximation is refused.
    #[error("merge rename candidate search was incomplete")]
    Incomplete,
    /// Path alignment would overwrite another entry; this layout requires explicit resolution.
    #[error("rename destination collides with another path")]
    DestinationCollision(Vec<u8>),
    /// The other side moved this directory's files to several directories. Either none received
    /// the most, so an added file has no destination, or a directory was moved into this one.
    #[error("directory rename has several destinations")]
    DirectoryAmbiguous(Vec<u8>),
    /// Non-root empty trees cannot be preserved by this leaf-based normalization.
    #[error("rename normalization does not support stored empty subdirectories")]
    EmptyDirectory(Vec<u8>),
    /// In a partial clone, blobs the merge would read are not stored. Every missing rename
    /// candidate is listed together with the blobs of paths changed on both sides, before any
    /// content is merged. Content that only rename alignment pairs up is listed by a later
    /// attempt once the candidates are stored. Fetch them, for example with
    /// [`workflow::fetch_needed`](crate::workflow::fetch_needed), and merge again.
    #[error("merge needs objects the repository does not store")]
    MissingObjects(#[source] crate::MissingObjectsError),
}

impl RenameError {
    /// Lifts missing objects out of the wrapped error, so callers match one variant.
    fn lift(self) -> Self {
        match self {
            Self::Tree(TreeError::MissingObjects(missing))
            | Self::Inference(crate::tree_diff::Error::Rewrites(
                crate::rewrites::Error::MissingObjects(missing),
            )) => Self::MissingObjects(missing),
            error => error,
        }
    }
}

impl Objects {
    /// Merges three trees with rename inference and default bounds, without writing objects.
    ///
    /// See [`Self::merge_trees_with`] for conflict and unsupported-layout contracts.
    ///
    /// # Errors
    ///
    /// Returns [`RenameError`] on incomplete inference, unsupported alignment or tree failures.
    ///
    /// ```
    /// use girt::{InitKind, ObjectFormat, Repository, Tree};
    /// let temporary = tempfile::tempdir()?;
    /// let repo = Repository::init(
    ///     ObjectFormat::Sha1,
    ///     temporary.path().join("repo"),
    ///     InitKind::Bare,
    /// )?;
    /// let empty = repo
    ///     .loose_objects()
    ///     .write_tree(&Tree::new(ObjectFormat::Sha1, vec![])?)?;
    /// let result = repo.objects()?.merge_trees(empty, empty, empty)?;
    /// assert!(result.is_clean());
    /// assert_eq!(result.tree.id(), empty);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn merge_trees(
        &self,
        base: ObjectId,
        ours: ObjectId,
        theirs: ObjectId,
    ) -> Result<TreeMerge, RenameError> {
        self.merge_trees_with(
            base,
            ours,
            theirs,
            TreeMergeOptions::default(),
            &AtomicBool::new(false),
        )
    }

    /// Aligns renamed paths, then merges content and modes entirely in memory.
    ///
    /// Base-to-side inference uses the existing rewrite detector. One-sided renames carry an
    /// opposite-side modification to the destination. Distinct rename destinations and
    /// rename/delete remain structured conflicts with original entries. When one side moved all
    /// files out of a directory, files the other side added directly in it follow to where most of
    /// them went and report directory-rename conflicts, matching Git's default conservative
    /// directory-addition policy.
    ///
    /// Destination collisions, additions to a directory whose files went to several places
    /// equally, skipped inexact inference and stored empty subdirectories are explicit errors
    /// rather than deletion/addition approximations.
    /// Input normalization trees and clean merged blobs stay in [`TreeMerge`]; install generated
    /// objects before publishing its root. No attributes, configuration or submodules are opened.
    /// Each traversal/comparison has its own bounds. Cancellation discards the entire result.
    ///
    /// # Errors
    ///
    /// Returns [`RenameError`] for inference, layout, object-read, content or traversal failures.
    pub fn merge_trees_with(
        &self,
        base: ObjectId,
        ours: ObjectId,
        theirs: ObjectId,
        options: TreeMergeOptions,
        cancel: &AtomicBool,
    ) -> Result<TreeMerge, RenameError> {
        merge_with_memory(
            self,
            [base, ours, theirs],
            options,
            cancel,
            &mut Memory::default(),
        )
    }
}

pub(super) fn merge_with_memory(
    objects: &Objects,
    roots: [ObjectId; 3],
    options: TreeMergeOptions,
    cancel: &AtomicBool,
    memory: &mut Memory,
) -> Result<TreeMerge, RenameError> {
    merge_with_memory_and_driver(objects, roots, options, cancel, memory, None)
}

pub(super) fn merge_with_memory_and_driver<'a, 'd>(
    objects: &'a Objects,
    roots: [ObjectId; 3],
    options: TreeMergeOptions,
    cancel: &'a AtomicBool,
    memory: &'a mut Memory,
    driver: Option<&'a mut (dyn super::TreeDriver + 'd)>,
) -> Result<TreeMerge, RenameError> {
    let [base, ours, theirs] = roots;
    let left = infer(objects, base, ours, options, cancel, memory).map_err(RenameError::lift);
    let right = infer(objects, base, theirs, options, cancel, memory).map_err(RenameError::lift);
    let (left, right) = match (left, right) {
        (Ok(left), Ok(right)) => (left, right),
        (Err(RenameError::MissingObjects(left)), Err(RenameError::MissingObjects(right))) => {
            return Err(missing(
                objects,
                roots,
                options,
                cancel,
                memory,
                [left, right],
            ));
        }
        (Err(RenameError::MissingObjects(one)), Ok(_))
        | (Ok(_), Err(RenameError::MissingObjects(one))) => {
            return Err(missing(objects, roots, options, cancel, memory, [one]));
        }
        (Err(error), _) | (_, Err(error)) => return Err(error),
    };
    let mut reader = FlatReader::new(objects, options, cancel, memory);

    let mut b = reader.read(base, &[], 0)?;
    let mut o = reader.read(ours, &[], 0)?;
    let mut t = reader.read(theirs, &[], 0)?;
    let original = b.clone();
    let left_dirs = directory_moves(&left, &o);
    let right_dirs = directory_moves(&right, &t);
    let mut conflicts = Vec::new();
    let sources: BTreeSet<_> = left.keys().chain(right.keys()).cloned().collect();
    for source in sources {
        let base_value = b.get(&source).copied();
        match (left.get(&source), right.get(&source)) {
            (Some(a), Some(c)) if a != c => {
                conflicts.push(TreeConflict {
                    path: source.clone(),
                    kind: ConflictKind::RenameRename,
                    base: base_value,
                    ours: o.get(a).copied(),
                    theirs: t.get(c).copied(),
                    content: None,
                    rename_source: Some(source.clone()),
                    stage_paths: Some([source.clone(), a.clone(), c.clone()]),
                });
                b.remove(&source);
            }
            (Some(target), Some(_)) => {
                if b.contains_key(target) {
                    return Err(RenameError::DestinationCollision(target.clone()));
                }
                if let Some(value) = b.remove(&source) {
                    b.insert(target.clone(), value);
                }
            }
            (Some(target), _) => align(
                &source,
                target,
                &mut b,
                &mut o,
                &mut t,
                true,
                &mut conflicts,
            )?,
            (_, Some(target)) => align(
                &source,
                target,
                &mut b,
                &mut t,
                &mut o,
                false,
                &mut conflicts,
            )?,
            _ => {}
        }
    }
    for (moves, opposite) in [(&left_dirs, &right_dirs), (&right_dirs, &left_dirs)] {
        refuse_moves_into_split_directories(moves, opposite)?;
    }
    relocate_additions(
        &original,
        &left_dirs,
        &right_dirs,
        &mut t,
        false,
        &mut conflicts,
    )?;
    relocate_additions(
        &original,
        &right_dirs,
        &left_dirs,
        &mut o,
        true,
        &mut conflicts,
    )?;
    let roots = [
        memory.build(objects, b)?,
        memory.build(objects, o)?,
        memory.build(objects, t)?,
    ];
    let mut result = super::tree::merge_prepared_with_driver(
        objects,
        roots,
        options.trees,
        cancel,
        memory,
        driver,
    )
    .map_err(|error| RenameError::from(error).lift())?;
    for conflict in &mut result.conflicts {
        if let Some((source, _)) = left
            .iter()
            .chain(right.iter())
            .find(|(_, target)| **target == conflict.path)
        {
            conflict.rename_source = Some(source.clone());
        }
    }
    result.conflicts.extend(conflicts);
    result.conflicts.sort_by(|a, b| a.path.cmp(&b.path));
    let mut trees: Vec<_> = memory
        .order
        .iter()
        .map(|id| memory.trees[id].clone())
        .collect();
    trees.append(&mut result.trees);
    result.trees = trees;
    if cancel.load(Ordering::Relaxed) {
        return Err(TreeError::Cancelled.into());
    }
    Ok(result)
}

/// Combines the rename candidates each side lacks with the blobs of paths changed on both sides,
/// which the merge compares whatever renames are found, so one fetch supplies both.
fn missing<const N: usize>(
    objects: &Objects,
    roots: [ObjectId; 3],
    options: TreeMergeOptions,
    cancel: &AtomicBool,
    memory: &Memory,
    candidates: [crate::MissingObjectsError; N],
) -> RenameError {
    let both = match super::tree::missing_blobs(objects, roots, options.trees, cancel, memory) {
        Ok(both) => both,
        Err(error) => return error.into(),
    };
    let mut seen = crate::IdSet::default();
    let objects = candidates
        .into_iter()
        .flat_map(|missing| missing.objects)
        .chain(both)
        .filter(|(id, _)| seen.insert(*id))
        .collect();
    RenameError::MissingObjects(crate::MissingObjectsError::new(objects))
}

fn infer(
    objects: &Objects,
    base: ObjectId,
    side: ObjectId,
    options: TreeMergeOptions,
    cancel: &AtomicBool,
    memory: &Memory,
) -> Result<Renames, RenameError> {
    let policy = options
        .renames
        .with_copies(crate::rewrites::Copies::Disabled);
    if memory.trees.contains_key(&base) || memory.trees.contains_key(&side) {
        let mut reader = FlatReader::new(objects, options, cancel, memory);
        let old = reader.read(base, &[], 0)?;
        let new = reader.read(side, &[], 0)?;
        let names: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        let mut changes = Vec::new();
        for path in names {
            let a = old.get(path).copied();
            let b = new.get(path).copied();
            if a != b {
                if changes.len() == options.rename_limits.trees.max_changes {
                    return Err(TreeError::Limit("changes").into());
                }
                changes.push(crate::TreeChange {
                    path: path.clone(),
                    old: a,
                    new: b,
                });
            }
        }
        let detection = objects
            .detect_rewrites_with_memory(
                &changes,
                policy,
                options.rename_limits,
                None,
                cancel,
                Some(&memory.blobs),
            )
            .map_err(crate::tree_diff::Error::from)?;
        if detection.inexact_skipped.is_some() {
            return Err(RenameError::Incomplete);
        }
        return Ok(detection
            .rewrites
            .into_iter()
            .filter(|r| r.kind == crate::rewrites::Kind::Rename)
            .map(|r| (r.source, r.target))
            .collect());
    }
    let comparison = objects.diff_trees_with(
        Some(base),
        Some(side),
        policy,
        options.rename_limits,
        cancel,
    )?;
    if comparison.inexact_skipped.is_some() {
        return Err(RenameError::Incomplete);
    }
    Ok(comparison
        .entries
        .into_iter()
        .filter_map(|entry| match entry {
            crate::tree_diff::Entry::Rewrite {
                kind: crate::rewrites::Kind::Rename,
                source,
                target,
                ..
            } => Some((source, target)),
            _ => None,
        })
        .collect())
}

fn align(
    source: &[u8],
    target: &[u8],
    base: &mut Leaves,
    renamed: &mut Leaves,
    opposite: &mut Leaves,
    ours_renamed: bool,
    conflicts: &mut Vec<TreeConflict>,
) -> Result<(), RenameError> {
    if base.contains_key(target) {
        return Err(RenameError::DestinationCollision(target.to_vec()));
    }
    let original = base.remove(source);
    if opposite.contains_key(target) {
        return Err(RenameError::DestinationCollision(target.to_vec()));
    }
    if let Some(value) = opposite.remove(source) {
        opposite.insert(target.to_vec(), value);
    } else {
        let value = renamed.get(target).copied();
        conflicts.push(TreeConflict {
            path: target.to_vec(),
            kind: ConflictKind::RenameDelete,
            base: original,
            ours: if ours_renamed { value } else { None },
            theirs: if ours_renamed { None } else { value },
            content: None,
            rename_source: Some(source.to_vec()),
            stage_paths: None,
        });
        // Removing the base makes the candidate keep the renamed entry as an addition.
        return Ok(());
    }
    if let Some(value) = original {
        base.insert(target.to_vec(), value);
    }
    Ok(())
}

fn parent(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|b| *b == b'/')
        .map_or(&[], |slash| &path[..slash])
}

fn name(path: &[u8]) -> &[u8] {
    path.rsplit(|b| *b == b'/').next().unwrap_or(path)
}

fn has_files(side: &Leaves, directory: &[u8]) -> bool {
    let prefix = [directory, b"/"].concat();
    let next = side.range(prefix.clone()..).next();
    next.is_some_and(|(path, _)| path.starts_with(&prefix))
}

/// The directories that `side` emptied by renaming their files.
///
/// As observed with `git merge-tree`, the destination that received the most files wins, and a file
/// also counts for the parent directories while the directory names above it stay the same: moving
/// `p/n/file` to `x/n/file` counts for `p/n` and for `p`.
fn directory_moves(renames: &Renames, side: &Leaves) -> DirectoryMoves {
    let mut votes: BTreeMap<&[u8], BTreeMap<&[u8], usize>> = BTreeMap::new();
    let mut direct: BTreeMap<&[u8], BTreeSet<&[u8]>> = BTreeMap::new();
    for (source, target) in renames {
        let (mut from, mut to) = (parent(source), parent(target));
        direct.entry(from).or_default().insert(to);
        while !from.is_empty() && from != to && !has_files(side, from) {
            *votes.entry(from).or_default().entry(to).or_default() += 1;
            if name(from) != name(to) {
                break;
            }
            (from, to) = (parent(from), parent(to));
        }
    }

    votes
        .into_iter()
        .map(|(from, targets)| {
            let most = targets.values().max().copied();
            let mut winners = targets.iter().filter(|(_, count)| Some(**count) == most);
            let winner = winners.next().map(|(to, _)| to.to_vec());
            let tied = winners.next().is_some();
            let to = winner.filter(|_| !tied);
            let split = direct.get(from).is_some_and(|targets| targets.len() > 1);
            (from.to_vec(), DirectoryMove { to, split })
        })
        .collect()
}

/// Git moves the files of such a directory on to the split directory's destination, including those
/// in subdirectories, which [`relocate_additions`] does not do.
fn refuse_moves_into_split_directories(
    moves: &DirectoryMoves,
    opposite: &DirectoryMoves,
) -> Result<(), RenameError> {
    for to in moves.values().filter_map(|moved| moved.to.as_ref()) {
        if opposite.get(to).is_some_and(|moved| moved.split) {
            return Err(RenameError::DirectoryAmbiguous(to.clone()));
        }
    }
    Ok(())
}

/// Moves files that `side` added to directories the other side moved. `side_moves` are the
/// directories `side` moved itself.
fn relocate_additions(
    base: &Leaves,
    moves: &DirectoryMoves,
    side_moves: &DirectoryMoves,
    side: &mut Leaves,
    ours: bool,
    conflicts: &mut Vec<TreeConflict>,
) -> Result<(), RenameError> {
    let additions: Vec<_> = side
        .keys()
        .filter(|path| !base.contains_key(*path))
        .cloned()
        .collect();
    for source in additions {
        // Like Git, move only files directly in the renamed directory, not in new directories
        // below it.
        let from = parent(&source);
        let Some(moved) = moves.get(from) else {
            continue;
        };
        let Some(to) = &moved.to else {
            return Err(RenameError::DirectoryAmbiguous(from.to_vec()));
        };
        // As in Git, a file does not follow to a directory that its own side moved away.
        if side_moves.contains_key(to) {
            continue;
        }
        let mut target = to.clone();
        if !target.is_empty() {
            target.push(b'/');
        }
        target.extend_from_slice(name(&source));
        if side.contains_key(&target) {
            return Err(RenameError::DestinationCollision(target));
        }
        let value = side.remove(&source);
        if let Some(value) = value {
            side.insert(target.clone(), value);
        }
        conflicts.push(TreeConflict {
            path: target,
            kind: ConflictKind::DirectoryRename,
            base: None,
            ours: if ours { value } else { None },
            theirs: if ours { None } else { value },
            content: None,
            rename_source: Some(source),
            stage_paths: None,
        });
    }
    Ok(())
}

pub(super) fn flatten(
    objects: &Objects,
    root: ObjectId,
    options: TreeMergeOptions,
    cancel: &AtomicBool,
    memory: &Memory,
) -> Result<Leaves, RenameError> {
    FlatReader::new(objects, options, cancel, memory).read(root, &[], 0)
}

struct FlatReader<'a> {
    objects: &'a Objects,
    memory: &'a Memory,
    options: TreeOptions,
    traversal: crate::TreeCompareLimits,
    reads: usize,
    bytes: usize,
    paths: usize,
    cancel: &'a AtomicBool,
    remaining: usize,
}

impl<'a> FlatReader<'a> {
    fn new(
        objects: &'a Objects,
        options: TreeMergeOptions,
        cancel: &'a AtomicBool,
        memory: &'a Memory,
    ) -> Self {
        let traversal = options.rename_limits.trees;
        Self {
            objects,
            memory,
            options: options.trees,
            traversal,
            cancel,
            remaining: options.trees.max_entries.min(traversal.max_entries),
            reads: traversal.max_trees,
            bytes: traversal.max_tree_bytes,
            paths: traversal.max_path_bytes,
        }
    }

    fn read(&mut self, id: ObjectId, path: &[u8], depth: usize) -> Result<Leaves, RenameError> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(TreeError::Cancelled.into());
        }
        if depth > self.options.max_depth.min(self.traversal.max_depth) {
            return Err(TreeError::Limit("depth").into());
        }
        self.reads = self
            .reads
            .checked_sub(1)
            .ok_or(TreeError::Limit("tree reads"))?;
        let tree = self
            .memory
            .read_tree_with(self.objects, id, self.traversal.read)?;
        self.bytes = self
            .bytes
            .checked_sub(tree.encode().len())
            .ok_or(TreeError::Limit("tree bytes"))?;
        self.remaining = self
            .remaining
            .checked_sub(tree.entries().len())
            .ok_or(TreeError::Limit("entries"))?;
        if tree.entries().is_empty() && !path.is_empty() {
            return Err(RenameError::EmptyDirectory(path.to_vec()));
        }
        let mut leaves = Leaves::new();
        for entry in tree.entries() {
            let mut child = path.to_vec();
            if !child.is_empty() {
                child.push(b'/');
            }
            let length = child
                .len()
                .checked_add(entry.name.len())
                .ok_or(TreeError::Limit("path bytes"))?;
            self.paths = self
                .paths
                .checked_sub(length)
                .ok_or(TreeError::Limit("path bytes"))?;
            child.extend_from_slice(&entry.name);
            if entry.mode == EntryMode::Tree {
                leaves.extend(self.read(entry.id, &child, depth + 1)?);
            } else {
                leaves.insert(
                    child,
                    TreeValue {
                        mode: entry.mode,
                        id: entry.id,
                    },
                );
            }
        }
        Ok(leaves)
    }
}
