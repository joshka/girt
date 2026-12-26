use std::sync::atomic::AtomicBool;

use super::{Error, Limits};
use crate::ignore::WorktreeRules;
use crate::pathspec::Pathspec;
use crate::{ObjectId, Repository, filter, index};

/// What [`Repository::stage_with`] changed in the index, and what it left alone.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct StageReport {
    /// Paths whose working content is now staged, in path order.
    pub staged: Vec<StagedPath>,
    /// Paths no longer in the index because no file is there any more, in path order.
    pub removed: Vec<Vec<u8>>,
    /// Selected paths that were not staged, in path order. Their index entries are unchanged, and
    /// the other selected paths were staged.
    pub refused: Vec<RefusedPath>,
    /// Whether a new index was published; `false` when no path was staged or removed.
    pub written: bool,
}

/// A path staged by [`Repository::stage_with`].
#[derive(Debug)]
#[non_exhaustive]
pub struct StagedPath {
    /// Repository-relative path bytes.
    pub path: Vec<u8>,
    /// The mode recorded in the index.
    pub mode: index::Mode,
    /// The stored blob.
    pub id: ObjectId,
    /// Set under [`SafeCrlf::Warn`](filter::SafeCrlf::Warn) when checking the blob out again
    /// would change the file's line endings.
    pub warning: Option<filter::CrlfWarning>,
    /// An optional filter driver that failed. As in Git, the content was stored without it.
    pub skipped: Option<filter::DriverError>,
}

/// A selected path that [`Repository::stage_with`] did not stage.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RefusedPath {
    /// Repository-relative path bytes.
    pub path: Vec<u8>,
    /// Why the path was not staged.
    pub reason: StageRefusal,
}

/// Why [`Repository::stage_with`] did not stage a selected path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum StageRefusal {
    /// The pathspec names the path, but ignore rules exclude it.
    Ignored,
    /// The path is, or is inside, an untracked nested repository.
    NestedRepository,
    /// The index records a submodule at the path, above it or below it, and staging would have to
    /// change that entry. Submodules that still have their recorded commit checked out are not
    /// refused.
    Submodule,
    /// The path is a FIFO, socket or device.
    SpecialFile,
}

impl std::fmt::Display for StageRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Ignored => "ignored by an ignore rule",
            Self::NestedRepository => "in a nested repository",
            Self::Submodule => "staging submodule changes is not supported",
            Self::SpecialFile => "not a regular file or symbolic link",
        })
    }
}

/// Staging failed. The index is unchanged; blobs already written remain as unreferenced objects.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StageError {
    /// Locking the index, or comparing or reading the working tree, failed. This includes
    /// cancellation, exhausted limits, files that changed while they were read and unsupported
    /// repositories.
    #[error(transparent)]
    Status(#[from] Error),
    /// A pathspec matched no tracked path and no file in the working tree.
    #[error("pathspec {:?} did not match any files", String::from_utf8_lossy(.pattern))]
    NoMatch {
        /// The spec's pattern, relative to the repository root.
        pattern: Vec<u8>,
    },
    /// Reading the ignore rules for a named path failed.
    #[error(transparent)]
    Ignore(#[from] crate::ignore::LoadError),
    /// Converting a file to its stored form failed, for example under `core.safecrlf=true`.
    #[error("converting {:?} for staging", String::from_utf8_lossy(.path))]
    Filter {
        /// Repository-relative path bytes.
        path: Vec<u8>,
        /// The conversion failure, boxed to keep this error small.
        #[source]
        source: Box<filter::Error>,
    },
    /// Looking up or writing the blob for a file failed.
    #[error("storing {:?}", String::from_utf8_lossy(.path))]
    Store {
        /// Repository-relative path bytes.
        path: Vec<u8>,
        /// Object storage failure.
        #[source]
        source: Box<crate::ObjectReadError>,
    },
    /// The new entries could not be represented under the index limits or extensions.
    #[error("updating index entries")]
    Entries(#[from] index::Error),
}

impl From<index::StorageError> for StageError {
    fn from(error: index::StorageError) -> Self {
        Self::Status(error.into())
    }
}

impl Repository {
    /// Stages the working files `paths` selects, as `git add <pathspec>` does, with default
    /// limits.
    ///
    /// Equivalent to `self.stage_with(paths, ignore, filters, Limits::default(), &never)` with a
    /// flag that is never set.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::stage_with`] except cancellation.
    pub fn stage(
        &self,
        paths: &Pathspec,
        ignore: &WorktreeRules,
        filters: &mut filter::Pipeline,
    ) -> Result<StageReport, StageError> {
        self.stage_with(
            paths,
            ignore,
            filters,
            Limits::default(),
            &AtomicBool::new(false),
        )
    }

    /// Stages the working files `paths` selects, as `git add <pathspec>` does.
    ///
    /// The index lock is held from before the working tree is read until the new index is
    /// published. Every selected path that differs from the index is then handled by what is
    /// there now:
    ///
    /// - A new or changed regular file or symlink is read, converted by `filters` as
    ///   [`Pipeline::to_repository`](filter::Pipeline::to_repository) does, stored as a blob and
    ///   recorded with its stat data. `core.fileMode=false` keeps the entry's executable bit, and
    ///   `core.symlinks=false` keeps a symlink entry whose file holds the target as text.
    /// - A tracked path with no file, including one replaced by a directory, is removed.
    /// - A conflicted path is resolved: its stages are replaced by the working file, or removed
    ///   with it. Unlike Git, girt keeps no resolve-undo record of the replaced stages.
    /// - An intent-to-add entry becomes an ordinary one.
    ///
    /// Untracked files that `ignore` excludes are skipped. Staging `dir/file` where the index has
    /// a file `dir` replaces that file, and the reverse, as in Git. Every other entry keeps its
    /// identity, flags and stat data. As in Git, assume-unchanged and skip-worktree entries are
    /// left alone, but girt does so without a warning when `paths` names one.
    ///
    /// Some selected paths are not staged and are listed in [`StageReport::refused`], while the
    /// rest are: a named path that is ignored, nested repositories, submodules whose commit
    /// changed, and special files. Git would record a nested repository or a submodule's new
    /// commit instead. Check the list before treating the operation as complete.
    ///
    /// Blobs are written before the index, so a failure leaves the index unchanged and at most
    /// some unreferenced blobs behind. Callers must prevent concurrent object pruning until those
    /// blobs are referenced. When nothing is staged or removed, the index is not written.
    ///
    /// Supported on Linux and macOS. `limits` bound the comparison as in
    /// [`Self::status_with_filters`], and [`Limits::max_worktree_bytes`] separately bounds the
    /// bytes read again for staging. Cancellation is checked throughout, last just before the
    /// index is published.
    ///
    /// # Errors
    ///
    /// Returns [`StageError::NoMatch`] when a spec selects nothing: no tracked path, no untracked
    /// file, and for a spec without wildcards, no existing path. Returns [`StageError::Status`]
    /// for a held index lock, a file that changes while it is read, an exhausted limit,
    /// cancellation, split and sparse indexes, `attr:` pathspec magic and the errors of
    /// [`Self::status_with_filters`]. Nothing is staged on error.
    ///
    /// # Examples
    ///
    /// Stage a file and commit the resulting tree:
    ///
    /// ```
    /// use girt::filter::Commands;
    /// use girt::pathspec::{Context, Pathspec};
    /// use girt::workflow::Environment;
    /// use girt::{Commit, InitKind, ObjectFormat, Repository, Signature};
    ///
    /// # if cfg!(not(any(target_os = "linux", target_os = "macos"))) { return Ok(()); }
    /// let directory = tempfile::tempdir()?;
    /// let repo = Repository::init(
    ///     ObjectFormat::Sha1,
    ///     directory.path().join("r"),
    ///     InitKind::Worktree,
    /// )?;
    /// std::fs::write(repo.worktree().unwrap().join("hello.txt"), b"hello\n")?;
    ///
    /// let environment = Environment::default().with("GIT_CONFIG_NOSYSTEM", "1");
    /// let rules = repo.ignore_rules(&environment)?;
    /// let mut filters = repo.filters(&environment, Commands::Refuse)?;
    /// let paths = Pathspec::parse(["hello.txt"], &Context::new())?;
    /// let report = repo.stage(&paths, &rules, &mut filters)?;
    /// assert_eq!(report.staged[0].path, b"hello.txt");
    /// assert!(report.refused.is_empty());
    ///
    /// let index = repo.read_index(Default::default())?.unwrap();
    /// let tree = index.write_tree(&repo)?;
    /// let author = Signature {
    ///     name: b"Ada".to_vec(),
    ///     email: b"ada@example.com".to_vec(),
    ///     seconds: 0,
    ///     offset: girt::ZoneOffset::UTC,
    /// };
    /// let commit = Commit::builder(tree, author, b"Say hello\n").build()?;
    /// let id = repo.loose_objects().write_commit(&commit)?;
    ///
    /// // `git add hello.txt && git commit` makes the same commit.
    /// assert_eq!(id.to_string(), "c26d54651bb37ea7605aa5420e35c109f02ddf57");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn stage_with(
        &self,
        paths: &Pathspec,
        ignore: &WorktreeRules,
        filters: &mut filter::Pipeline,
        limits: Limits,
        cancel: &AtomicBool,
    ) -> Result<StageReport, StageError> {
        super::types::check(cancel)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return supported::stage(self, paths, ignore, filters, limits, cancel, &mut |_| {});
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (paths, ignore, filters, limits);
            Err(StageError::Status(Error::Unsupported {
                path: vec![],
                reason: "descriptor-relative worktree traversal requires macOS/Linux",
            }))
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod supported {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use rustix::fd::OwnedFd;
    use rustix::fs::{FileType, Mode as OpenMode, Stat, openat};
    use rustix::io::Errno;

    use super::{RefusedPath, StageError, StageRefusal, StageReport, StagedPath};
    use crate::ignore::{InputKind, WorktreeRules};
    use crate::index::{Entry, Mode, Stage};
    use crate::pathspec::Pathspec;
    use crate::status::locked::{LockedIndex, worktree_root};
    use crate::status::types::{charge, check};
    use crate::status::worktree::{
        Listing, Observation, directory_flags, index_stat, open_root, optional_stat,
    };
    use crate::status::{Error, Limits, UntrackedFiles, UntrackedKind};
    use crate::{ObjectId, Objects, Repository, filter};

    /// `before_read` runs once a file has been inspected and before it is read, so tests can
    /// change it or cancel there.
    pub(super) fn stage(
        repo: &Repository,
        paths: &Pathspec,
        ignore: &WorktreeRules,
        filters: &mut filter::Pipeline,
        limits: Limits,
        cancel: &AtomicBool,
        before_read: &mut dyn FnMut(&[u8]),
    ) -> Result<StageReport, StageError> {
        if paths.uses_attributes() {
            return Err(StageError::Status(Error::Unsupported {
                path: vec![],
                reason: "attr: pathspec magic in staging",
            }));
        }
        let root = worktree_root(repo)?;
        let names = crate::status::workflow::supported::git_names(repo)?;
        let locked = LockedIndex::acquire(repo, limits.index, "staging into a split index")?;
        let listing = Listing::Ignoring {
            rules: Box::new(ignore.base().clone()),
            files: UntrackedFiles::All,
            names,
            environment: Box::new(ignore.environment().clone()),
            monitor: None,
            capture: None,
            excludes: None,
        };
        let (observed, objects) =
            locked.scan(repo, root, listing, paths, Some(filters), limits, cancel)?;

        let entries = locked.edit.index().entries();
        let worktree = Worktree::open(root)?;
        let listed_repositories = observed
            .listed
            .iter()
            .filter(|listed| listed.kind == UntrackedKind::Repository)
            .map(|listed| &listed.path);
        let repositories = observed
            .boundaries
            .iter()
            .chain(listed_repositories)
            .map(Vec::as_slice)
            .collect();
        let selection = Selection {
            repo,
            entries,
            worktree: &worktree,
            observed: &observed,
            repositories,
        };
        let mut refused = selection.refuse_named(paths, ignore)?;
        selection.refuse_submodules(paths, limits, &mut refused)?;

        let mut reader = Reader {
            repo,
            objects: &objects,
            filters,
            policy: ModePolicy::configured(repo)?,
            max_file_bytes: limits.max_file_bytes,
            remaining: limits.max_worktree_bytes,
        };
        let mut staged = BTreeMap::new();
        let mut removed = BTreeSet::new();
        for path in selection.candidates(paths) {
            check(cancel)?;
            if let Some(reason) = selection.refusal(&path) {
                refused.insert(path, reason);
                continue;
            }
            let found = worktree.find(&path)?;
            let kind = found.as_ref().map(Found::kind);
            match (found, kind) {
                (Some(found), Some(FileType::RegularFile | FileType::Symlink)) => {
                    before_read(&path);
                    let stages = stages(entries, &path);
                    let file = reader.store(&path, &found, stages, cancel)?;
                    // A directory above the file may have been replaced since it was found.
                    if !worktree
                        .find(&path)?
                        .is_some_and(|now| now.is_same_file(&found))
                    {
                        return Err(Error::Changed(path).into());
                    }
                    staged.insert(path, file);
                }
                // Files inside the directory are candidates of their own.
                (None, _) | (_, Some(FileType::Directory)) => {
                    // An untracked file that has gone since the scan leaves nothing to record.
                    if !stages(entries, &path).is_empty() {
                        removed.insert(path);
                    }
                }
                _ => {
                    refused.insert(path, StageRefusal::SpecialFile);
                }
            }
        }

        let mut report = StageReport {
            refused: refused
                .into_iter()
                .map(|(path, reason)| RefusedPath { path, reason })
                .collect(),
            ..StageReport::default()
        };
        if !staged.is_empty() || !removed.is_empty() {
            check(cancel)?;
            publish(locked, &staged, &mut removed)?;
            report.written = true;
        }
        report.staged = staged.into_values().map(|(file, _)| file).collect();
        report.removed = removed.into_iter().collect();
        Ok(report)
    }

    /// Decides which selected paths staging considers and which it refuses.
    struct Selection<'a> {
        repo: &'a Repository,
        entries: &'a [Entry],
        worktree: &'a Worktree,
        observed: &'a Observation,
        /// Repository boundaries the scan stopped at.
        repositories: BTreeSet<&'a [u8]>,
    }

    impl Selection<'_> {
        /// Refuses paths named by a spec that selects no tracked path or listed file, because
        /// they are ignored or inside a nested repository. A spec that names nothing at all is an
        /// error.
        fn refuse_named(
            &self,
            paths: &Pathspec,
            ignore: &WorktreeRules,
        ) -> Result<BTreeMap<Vec<u8>, StageRefusal>, StageError> {
            let mut refused = BTreeMap::new();
            let mut ignore = ignore.clone();
            let tracked = self.entries.iter().map(|entry| &entry.path[..]);
            let listed = self.observed.listed.iter().map(|listed| &listed.path[..]);
            for spec in paths.unmatched(tracked.chain(listed)) {
                let no_match = || StageError::NoMatch {
                    pattern: spec.pattern.to_vec(),
                };
                if !spec.literal {
                    return Err(no_match());
                }
                let path = spec.pattern.strip_suffix(b"/").unwrap_or(spec.pattern);
                if ancestors(path).any(|directory| self.is_gitlink(directory)) {
                    refused.insert(path.to_vec(), StageRefusal::Submodule);
                    continue;
                }
                let found = self.worktree.find(path)?.ok_or_else(no_match)?;
                let directory = found.kind() == FileType::Directory;
                if !directory && path != spec.pattern {
                    return Err(no_match());
                }

                let kind = if directory {
                    InputKind::Directory
                } else {
                    InputKind::File
                };
                if self.in_nested_repository(path) {
                    refused.insert(path.to_vec(), StageRefusal::NestedRepository);
                } else if ignore.check(path, kind)?.is_some_and(|rule| rule.ignored) {
                    refused.insert(path.to_vec(), StageRefusal::Ignored);
                } else if !matches!(
                    found.kind(),
                    FileType::Directory | FileType::RegularFile | FileType::Symlink
                ) {
                    refused.insert(path.to_vec(), StageRefusal::SpecialFile);
                }
            }
            Ok(refused)
        }

        /// Refuses submodules that `git add` would update: a different commit is checked out, the
        /// directory is gone, or the entry is conflicted.
        fn refuse_submodules(
            &self,
            paths: &Pathspec,
            limits: Limits,
            refused: &mut BTreeMap<Vec<u8>, StageRefusal>,
        ) -> Result<(), StageError> {
            let submodules = |error| Error::Submodules(Box::new(error));
            let ignored =
                crate::submodule::ignored_gitlinks(self.repo, self.entries, limits, paths)
                    .map_err(submodules)?;
            for entry in self.entries {
                if entry.mode != Mode::Gitlink
                    || entry.assume_valid
                    || entry.skip_worktree
                    || ignored.contains(&entry.path)
                    || !paths.matches_unchecked(&entry.path)
                {
                    continue;
                }
                let unchanged = entry.stage == Stage::Normal
                    && self
                        .worktree
                        .find(&entry.path)?
                        .is_some_and(|found| found.kind() == FileType::Directory)
                    && crate::submodule::checkout_head(self.repo, &entry.path)
                        .map_err(submodules)?
                        .is_none_or(|head| head == entry.id);
                if !unchanged {
                    refused.insert(entry.path.clone(), StageRefusal::Submodule);
                }
            }
            Ok(())
        }

        /// Selected paths that differ from the index, are conflicted or are untracked.
        fn candidates(&self, paths: &Pathspec) -> BTreeSet<Vec<u8>> {
            let changed = self.observed.changes.iter().map(|change| &change.path);
            let conflicted = self
                .entries
                .iter()
                .filter(|entry| entry.stage != Stage::Normal)
                .map(|entry| &entry.path);
            let untracked = self.observed.listed.iter().map(|listed| &listed.path);
            changed
                .chain(conflicted)
                .chain(untracked)
                .filter(|path| paths.matches_unchecked(path))
                .cloned()
                .collect()
        }

        /// Why a candidate cannot be staged, before looking at the file itself.
        fn refusal(&self, path: &[u8]) -> Option<StageRefusal> {
            if self.is_gitlink(path)
                || ancestors(path).any(|directory| self.is_gitlink(directory))
                || below(self.entries, path)
                    .iter()
                    .any(|entry| entry.mode == Mode::Gitlink)
            {
                Some(StageRefusal::Submodule)
            } else if self.in_nested_repository(path) {
                Some(StageRefusal::NestedRepository)
            } else {
                None
            }
        }

        fn is_gitlink(&self, path: &[u8]) -> bool {
            stages(self.entries, path)
                .iter()
                .any(|entry| entry.mode == Mode::Gitlink)
        }

        /// Whether `path` is, or is inside, a repository boundary the scan stopped at.
        fn in_nested_repository(&self, path: &[u8]) -> bool {
            self.repositories.contains(path)
                || ancestors(path).any(|directory| self.repositories.contains(directory))
        }
    }

    /// Reads working files and stores their blobs.
    struct Reader<'a> {
        repo: &'a Repository,
        objects: &'a Objects,
        filters: &'a mut filter::Pipeline,
        policy: ModePolicy,
        max_file_bytes: usize,
        remaining: usize,
    }

    impl Reader<'_> {
        /// Stores the blob for the file `found` at `path`, whose current index entries are
        /// `stages`, and returns its new entry.
        fn store(
            &mut self,
            path: &[u8],
            found: &Found,
            stages: &[Entry],
            cancel: &AtomicBool,
        ) -> Result<(StagedPath, Entry), StageError> {
            let max = self.max_file_bytes.min(self.remaining);
            let bytes = crate::checkout::read_leaf(&found.parent, path, &found.stat, max, cancel)
                .map_err(|error| read_error(path, error))?;
            charge(&mut self.remaining, bytes.len(), "worktree bytes")?;

            // For a conflict, Git consults "our" side where it would consult the staged entry.
            let current = stages
                .iter()
                .find(|entry| matches!(entry.stage, Stage::Normal | Stage::Ours));
            let mode = self.policy.mode(found, current.or(stages.first()));
            let (content, warning, skipped) = if found.kind() == FileType::Symlink {
                (bytes, None, None)
            } else {
                let staged = current.map_or(filter::Staged::Absent, |entry| {
                    filter::Staged::Object(self.objects, entry.id)
                });
                let converted =
                    self.filters
                        .to_repository(path, &bytes, staged)
                        .map_err(|source| StageError::Filter {
                            path: path.to_vec(),
                            source: Box::new(source),
                        })?;
                (
                    converted.bytes.into_owned(),
                    converted.warning,
                    converted.skipped,
                )
            };

            let id = self.write_blob(path, &content)?;
            let entry = Entry::new(path.to_vec(), mode, id).with_stat(index_stat(&found.stat));
            let staged = StagedPath {
                path: path.to_vec(),
                mode,
                id,
                warning,
                skipped,
            };
            Ok((staged, entry))
        }

        fn write_blob(&self, path: &[u8], content: &[u8]) -> Result<ObjectId, StageError> {
            let store = |source| StageError::Store {
                path: path.to_vec(),
                source: Box::new(source),
            };
            let id = ObjectId::for_blob(self.repo.object_format(), content);
            if !self.objects.contains(id).map_err(store)? {
                self.repo
                    .loose_objects()
                    .write_blob(content)
                    .map_err(|error| store(error.into()))?;
            }
            Ok(id)
        }
    }

    /// How a working file's type and permissions become an index mode.
    struct ModePolicy {
        file_mode: bool,
        symlinks: bool,
    }

    impl ModePolicy {
        fn configured(repo: &Repository) -> Result<Self, Error> {
            // The scan has already refused values that are not booleans.
            let setting = |name| {
                repo.config()
                    .boolean("core", None, name)
                    .map(|value| value.unwrap_or(true))
                    .map_err(|_| Error::Unsupported {
                        path: vec![],
                        reason: "invalid core.fileMode or core.symlinks boolean",
                    })
            };
            Ok(Self {
                file_mode: setting("filemode")?,
                symlinks: setting("symlinks")?,
            })
        }

        fn mode(&self, found: &Found, current: Option<&Entry>) -> Mode {
            let current = current.map(|entry| entry.mode);
            let placeholder = !self.symlinks && current == Some(Mode::Symlink);
            if found.kind() == FileType::Symlink || placeholder {
                Mode::Symlink
            } else if self.file_mode {
                if found.stat.st_mode & 0o100 != 0 {
                    Mode::Executable
                } else {
                    Mode::Regular
                }
            } else if current == Some(Mode::Executable) {
                Mode::Executable
            } else {
                Mode::Regular
            }
        }
    }

    /// The working tree, held open so that every lookup starts at the same directory.
    struct Worktree {
        root: OwnedFd,
    }

    impl Worktree {
        fn open(root: &Path) -> Result<Self, Error> {
            Ok(Self {
                root: open_root(root)?,
            })
        }

        /// What is at `path`, without following a symlink there or above it. `None` when nothing
        /// is, including when an ancestor is not a directory.
        fn find(&self, path: &[u8]) -> Result<Option<Found>, Error> {
            let io = |source: Errno| Error::Io {
                path: path.to_vec(),
                source: source.into(),
            };
            let (directory, name) = match path.iter().rposition(|byte| *byte == b'/') {
                Some(slash) => (&path[..slash], &path[slash + 1..]),
                None => (&b""[..], path),
            };
            let mut parent = rustix::io::dup(&self.root).map_err(io)?;
            for component in directory
                .split(|byte| *byte == b'/')
                .filter(|component| !component.is_empty())
            {
                let component = OsStr::from_bytes(component);
                parent = match openat(&parent, component, directory_flags(), OpenMode::empty()) {
                    Ok(child) => child,
                    Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
                    Err(error) => return Err(io(error)),
                };
            }
            let stat = optional_stat(&parent, name, path)?;
            Ok(stat.map(|stat| Found { parent, stat }))
        }
    }

    /// A path that exists in the working tree.
    struct Found {
        /// The directory containing it.
        parent: OwnedFd,
        stat: Stat,
    }

    impl Found {
        fn kind(&self) -> FileType {
            FileType::from_raw_mode(self.stat.st_mode)
        }

        fn is_same_file(&self, other: &Self) -> bool {
            (self.stat.st_dev, self.stat.st_ino) == (other.stat.st_dev, other.stat.st_ino)
        }
    }

    /// Replaces the entries of the staged and removed paths and publishes the index. Entries
    /// displaced because a file and a directory cannot share a name are added to `removed`.
    fn publish(
        locked: LockedIndex,
        staged: &BTreeMap<Vec<u8>, (StagedPath, Entry)>,
        removed: &mut BTreeSet<Vec<u8>>,
    ) -> Result<(), StageError> {
        let LockedIndex {
            mut edit, started, ..
        } = locked;
        let directories: BTreeSet<&[u8]> = staged.keys().flat_map(|path| ancestors(path)).collect();
        let mut entries = Vec::with_capacity(edit.index().entries().len() + staged.len());
        for entry in edit.index().entries() {
            if staged.contains_key(&entry.path) || removed.contains(&entry.path) {
                continue;
            }
            let displaced = directories.contains(&entry.path[..])
                || ancestors(&entry.path).any(|directory| staged.contains_key(directory));
            if displaced {
                removed.insert(entry.path.clone());
            } else {
                entries.push(entry.clone());
            }
        }
        entries.extend(staged.values().map(|(_, entry)| entry.clone()));
        edit.replace_entries(entries)?;

        let verified: Vec<_> = edit
            .index()
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(position, entry)| {
                let (_, new) = staged.get(&entry.path)?;
                Some((position, new.stat))
            })
            .collect();
        edit.commit_verified_stat(&verified, started)?;
        Ok(())
    }

    /// The index entries at exactly `path`: one, or a conflict's stages.
    fn stages<'a>(entries: &'a [Entry], path: &[u8]) -> &'a [Entry] {
        let start = entries.partition_point(|entry| entry.path[..] < *path);
        let count = entries[start..].partition_point(|entry| entry.path == path);
        &entries[start..start + count]
    }

    /// The index entries inside the directory `path`.
    fn below<'a>(entries: &'a [Entry], path: &[u8]) -> &'a [Entry] {
        let directory = [path, b"/"].concat();
        let start = entries.partition_point(|entry| entry.path < directory);
        let count = entries[start..].partition_point(|entry| entry.path.starts_with(&directory));
        &entries[start..start + count]
    }

    /// The directories above `path`, outermost first.
    fn ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
        path.iter()
            .enumerate()
            .filter(|(_, byte)| **byte == b'/')
            .map(|(end, _)| &path[..end])
    }

    /// Reports a failed guarded read as status reports one.
    fn read_error(path: &[u8], error: crate::checkout::Error) -> Error {
        use crate::checkout::Error as Read;
        match error {
            Read::Cancelled => Error::Cancelled,
            Read::Limit(limit) => Error::Limit(limit),
            // The file was replaced by a symlink after it was inspected.
            Read::Io { path, source }
                if source.raw_os_error() == Some(Errno::LOOP.raw_os_error()) =>
            {
                Error::Changed(path)
            }
            Read::Io { path, source } => Error::Io { path, source },
            Read::Verification(error) => *error,
            _ => Error::Changed(path.to_vec()),
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{StageError, StageReport, supported};
    use crate::filter::Commands;
    use crate::pathspec::{Context, Pathspec};
    use crate::status::{Error, Limits};
    use crate::workflow::Environment;
    use crate::{InitKind, ObjectFormat, Repository};

    #[test]
    fn a_file_changed_before_its_read_stages_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let repo = repository(directory.path());
        let file = directory.path().join("r/b");

        let error = stage(&repo, &AtomicBool::new(false), &mut |path| {
            if path == b"b" {
                fs::write(&file, "longer than before\n").unwrap();
            }
        })
        .unwrap_err();

        assert!(
            matches!(&error, StageError::Status(Error::Changed(path)) if path == b"b"),
            "{error:?}"
        );
        assert_nothing_staged(&repo);
    }

    #[test]
    fn a_file_replaced_by_a_symlink_before_its_read_stages_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let repo = repository(directory.path());
        let file = directory.path().join("r/b");

        let error = stage(&repo, &AtomicBool::new(false), &mut |path| {
            if path == b"b" {
                fs::remove_file(&file).unwrap();
                std::os::unix::fs::symlink("a", &file).unwrap();
            }
        })
        .unwrap_err();

        assert!(
            matches!(&error, StageError::Status(Error::Changed(path)) if path == b"b"),
            "{error:?}"
        );
        assert_nothing_staged(&repo);
    }

    #[test]
    fn a_directory_replaced_before_a_read_stages_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let repo = repository(directory.path());
        let root = directory.path().join("r");
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/file"), "old\n").unwrap();

        let error = stage(&repo, &AtomicBool::new(false), &mut |path| {
            if path == b"dir/file" {
                fs::rename(root.join("dir"), root.join("moved")).unwrap();
                fs::create_dir(root.join("dir")).unwrap();
                fs::write(root.join("dir/file"), "new\n").unwrap();
            }
        })
        .unwrap_err();

        assert!(
            matches!(&error, StageError::Status(Error::Changed(path)) if path == b"dir/file"),
            "{error:?}"
        );
        assert_nothing_staged(&repo);
    }

    #[test]
    fn an_untracked_file_that_disappears_is_not_reported_as_removed() {
        let directory = tempfile::tempdir().unwrap();
        let repo = repository(directory.path());
        let root = directory.path().join("r");

        let report = stage(&repo, &AtomicBool::new(false), &mut |path| {
            if path == b"a" {
                fs::remove_file(root.join("b")).unwrap();
            }
        })
        .unwrap();

        assert_eq!(report.staged.len(), 1);
        assert_eq!(report.removed, Vec::<Vec<u8>>::new());
    }

    #[test]
    fn cancelling_after_inspection_stages_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let repo = repository(directory.path());
        let cancel = AtomicBool::new(false);

        let error = stage(&repo, &cancel, &mut |path| {
            if path == b"b" {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap_err();

        assert!(
            matches!(error, StageError::Status(Error::Cancelled)),
            "{error:?}"
        );
        assert_nothing_staged(&repo);
    }

    /// A repository with two untracked files, `a` and `b`, and no index.
    fn repository(directory: &Path) -> Repository {
        let root = directory.join("r");
        let repo = Repository::init(ObjectFormat::Sha1, &root, InitKind::Worktree).unwrap();
        fs::write(root.join("a"), "a\n").unwrap();
        fs::write(root.join("b"), "b\n").unwrap();
        repo
    }

    /// Stages everything, running `before_read` before each file is read.
    fn stage(
        repo: &Repository,
        cancel: &AtomicBool,
        before_read: &mut dyn FnMut(&[u8]),
    ) -> Result<StageReport, StageError> {
        let environment = Environment::default().with("GIT_CONFIG_NOSYSTEM", "1");
        let rules = repo.ignore_rules(&environment).unwrap();
        let mut filters = repo.filters(&environment, Commands::Refuse).unwrap();
        let paths = Pathspec::parse(["."], &Context::new()).unwrap();
        supported::stage(
            repo,
            &paths,
            &rules,
            &mut filters,
            Limits::default(),
            cancel,
            before_read,
        )
    }

    fn assert_nothing_staged(repo: &Repository) {
        assert!(repo.read_index(Default::default()).unwrap().is_none());
        assert!(!repo.git_dir().join("index.lock").exists());
    }
}
