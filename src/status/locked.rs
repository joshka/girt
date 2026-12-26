use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use super::types::{charge, check};
use super::worktree::{self, Listing, Observation, Shared};
use super::{Error, Limits};
use crate::pathspec::Pathspec;
use crate::{Objects, Repository, index};

/// The index held under its lock while the working tree is compared with it.
///
/// Dropping it releases the lock and leaves the index as it was.
pub(super) struct LockedIndex {
    pub(super) edit: index::IndexEdit,
    /// Unix seconds when the lock was taken. A file modified in or after this second could change
    /// again without changing any stat word.
    pub(super) started: u32,
    /// The index file's modification time, the racy cutoff for trusting cached stat words, or
    /// `None` when there is no index yet.
    written: Option<u32>,
}

impl LockedIndex {
    /// Takes the index lock and reads the index. `split` is the reason given for refusing a split
    /// index.
    pub(super) fn acquire(
        repo: &Repository,
        limits: index::Limits,
        split: &'static str,
    ) -> Result<Self, Error> {
        let edit = repo.edit_index(limits)?;
        let is_split = edit
            .index()
            .extensions()
            .iter()
            .any(|extension| extension.signature() == *b"link");
        if is_split {
            edit.abort()?;
            return Err(Error::Unsupported {
                path: vec![],
                reason: split,
            });
        }

        // The lock excludes cooperating writers, so the file now holds the snapshot's bytes;
        // publication rechecks them.
        let written = if edit.original_missing() {
            None
        } else {
            let metadata =
                std::fs::symlink_metadata(repo.git_dir().join("index")).map_err(|source| {
                    Error::Io {
                        path: b"index".to_vec(),
                        source,
                    }
                })?;
            Some(metadata.mtime() as u32)
        };
        let started = edit
            .locked_at()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u32::try_from(since.as_secs()).unwrap_or(u32::MAX)
            });

        Ok(Self {
            edit,
            started,
            written,
        })
    }

    /// Compares the working tree at `root` with the locked entries. Also returns the object
    /// snapshot that `filters` consulted.
    #[expect(clippy::too_many_arguments, reason = "one scan's inputs")]
    pub(super) fn scan(
        &self,
        repo: &Repository,
        root: &Path,
        listing: Listing,
        paths: &Pathspec,
        filters: Option<&mut crate::filter::Pipeline>,
        mut limits: Limits,
        cancel: &AtomicBool,
    ) -> Result<(Observation, Objects), Error> {
        let entries = self.edit.index().entries();
        for entry in entries {
            check(cancel)?;
            worktree::validate_path(&entry.path)?;
            charge(&mut limits.max_path_bytes, entry.path.len(), "path bytes")?;
        }

        let objects = repo
            .objects_without_commit_graph(limits.packs, crate::AlternateLimits::default())
            .map_err(Error::Objects)?;
        let shared = filters.map(|pipeline| Shared {
            pipeline: Mutex::new(pipeline),
            objects: &objects,
        });
        let observed = worktree::scan(
            repo,
            root,
            entries,
            self.written,
            &[],
            None,
            listing,
            paths,
            shared.as_ref().map(|shared| shared as _),
            limits,
            cancel,
        )?;
        Ok((observed, objects))
    }
}

/// The repository's working tree root, or the reason it has none.
pub(super) fn worktree_root(repo: &Repository) -> Result<&Path, Error> {
    repo.worktree().ok_or_else(|| Error::Unsupported {
        path: vec![],
        reason: if repo.is_bare() {
            "bare repository has no working tree"
        } else {
            "worktree location is unknown"
        },
    })
}
