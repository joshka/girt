//! Moves a linked worktree and updates its links, in one operation.
use std::path::{Path, PathBuf};
use std::{fs, io};

use super::worktree_admin::{Links, checked_registration, lock, read_link, resolved};
use super::{Repository, WorktreeAdminError, WorktreeLinkStyle};
use crate::index::Mode;

impl Repository {
    /// Moves a linked worktree's checkout to `destination` and updates the links, as
    /// `git worktree move` does.
    ///
    /// `registration` is the worktree's directory under `worktrees/` in the common Git directory,
    /// and keeps its name. `destination` must not exist, and its parent must. Unlike Git, girt
    /// does not move the checkout into an existing directory. Local changes move with the
    /// checkout. Reopen repositories opened at the old path.
    ///
    /// Every refusal happens before anything changes, and the checkout is renamed in one step.
    /// The links are written afterwards; [`WorktreeAdminError::Moved`] says that this failed, and
    /// [`Self::repair_worktree`] then finishes the move. A crash at that point needs the same
    /// repair, after deleting the lock and any `.girt-repair-temp` file it left: the error names
    /// each one.
    ///
    /// The registration's administration lock is held throughout. The caller must exclude Git and
    /// other programs that use the worktree or create `destination` meanwhile.
    ///
    /// # Errors
    ///
    /// - [`WorktreeAdminError::Protected`] when the worktree is locked, `destination` exists, or
    ///   the checkout belongs to another registration.
    /// - [`WorktreeAdminError::Submodules`] when the worktree contains a submodule's files or
    ///   repository, whose own links a move would break.
    /// - [`WorktreeAdminError::Uncertain`] when the checkout is missing or its links or index
    ///   cannot be read. The main worktree has no registration, so it cannot be selected.
    /// - [`WorktreeAdminError::Io`] when the rename fails. Its source has the kind
    ///   [`CrossesDevices`](io::ErrorKind::CrossesDevices) when `destination` is on another
    ///   filesystem; girt does not copy the checkout there.
    ///
    /// # Examples
    ///
    /// ```
    /// use girt::refs::RefName;
    /// use girt::{InitKind, ObjectFormat, Repository};
    ///
    /// let directory = tempfile::tempdir()?;
    /// let root = directory.path();
    /// let main = Repository::init(ObjectFormat::Sha1, root.join("main"), InitKind::Worktree)?;
    /// let topic = RefName::branch("topic")?;
    /// let linked = main.create_orphan_worktree(root.join("topic"), &topic, 1)?;
    ///
    /// main.move_worktree(linked.git_dir(), root.join("review"))?;
    ///
    /// assert!(!root.join("topic").exists());
    /// let moved = Repository::open(root.join("review"))?;
    /// assert_eq!(moved.git_dir(), linked.git_dir());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn move_worktree(
        &self,
        registration: impl AsRef<Path>,
        destination: impl AsRef<Path>,
    ) -> Result<(), WorktreeAdminError> {
        self.move_worktree_with_link_style(registration, destination, WorktreeLinkStyle::Configured)
    }

    /// Moves a linked worktree as [`Self::move_worktree`] does, with an explicit spelling for the
    /// links. The repository's configuration is not changed.
    ///
    /// # Errors
    ///
    /// Returns [`Self::move_worktree`]'s errors.
    pub fn move_worktree_with_link_style(
        &self,
        registration: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        link_style: WorktreeLinkStyle,
    ) -> Result<(), WorktreeAdminError> {
        let _lock_operation = crate::locks::operation();
        let registration = checked_registration(self.common_dir(), registration.as_ref())?;
        let _guard = lock(&registration)?;
        require_unlocked(&registration)?;
        let checkout = linked_checkout(&registration)?;
        require_no_submodules(&registration, &checkout)?;
        let destination = absent_destination(destination.as_ref())?;
        let links = Links::new(self.common_dir(), &registration, &destination, link_style)?;

        fs::rename(&checkout, &destination).map_err(|source| WorktreeAdminError::Io {
            path: destination.clone(),
            written: Vec::new(),
            source,
        })?;
        links.write().map_err(|source| WorktreeAdminError::Moved {
            checkout: destination,
            source: Box::new(source),
        })
    }
}

fn require_unlocked(registration: &Path) -> Result<(), WorktreeAdminError> {
    let locked = registration.join("locked");
    match fs::symlink_metadata(&locked) {
        Ok(_) => Err(WorktreeAdminError::Protected(locked)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(WorktreeAdminError::Uncertain(locked)),
    }
}

/// The checkout whose `.git` file and `registration` point to each other.
fn linked_checkout(registration: &Path) -> Result<PathBuf, WorktreeAdminError> {
    let backlink = registration.join("gitdir");
    let gitfile = resolved(&backlink, &read_link(&backlink, b"")?);
    let uncertain = || WorktreeAdminError::Uncertain(gitfile.clone());
    // Another name could belong to a file inside a different worktree.
    if gitfile.file_name() != Some(".git".as_ref()) {
        return Err(uncertain());
    }
    let checkout = gitfile.parent().ok_or_else(uncertain)?;
    let checkout = fs::canonicalize(checkout).map_err(|_| uncertain())?;
    let forward = resolved(&gitfile, &read_link(&gitfile, b"gitdir: ")?);
    if fs::canonicalize(forward).map_err(|_| uncertain())? != registration {
        return Err(WorktreeAdminError::Protected(gitfile));
    }
    Ok(checkout)
}

/// Refuses submodule repositories stored for this worktree, even when their files are gone, and
/// repositories checked out at a submodule's path.
fn require_no_submodules(registration: &Path, checkout: &Path) -> Result<(), WorktreeAdminError> {
    let modules = registration.join("modules");
    match fs::read_dir(&modules).map(|mut entries| entries.next().is_some()) {
        Ok(true) => return Err(WorktreeAdminError::Submodules(modules)),
        Ok(false) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(WorktreeAdminError::Uncertain(modules)),
    }

    let uncertain = || WorktreeAdminError::Uncertain(registration.join("index"));
    let index = Repository::open(checkout)
        .map_err(|_| uncertain())?
        .read_index(Default::default())
        .map_err(|_| uncertain())?;
    let Some(index) = index else {
        return Ok(());
    };
    for entry in index.entries() {
        if entry.mode != Mode::Gitlink {
            continue;
        }
        let path = crate::source_files::os_path(&entry.path).ok_or_else(uncertain)?;
        let submodule = checkout.join(path);
        if fs::symlink_metadata(submodule.join(".git")).is_ok() {
            return Err(WorktreeAdminError::Submodules(submodule));
        }
    }
    Ok(())
}

/// Resolves the directories above a destination that does not exist yet.
fn absent_destination(destination: &Path) -> Result<PathBuf, WorktreeAdminError> {
    if fs::symlink_metadata(destination).is_ok() {
        return Err(WorktreeAdminError::Protected(destination.into()));
    }
    let name = destination
        .file_name()
        .ok_or_else(|| WorktreeAdminError::Path(destination.into()))?;
    let parent = match destination.parent() {
        Some(parent) if parent != Path::new("") => parent,
        _ => Path::new("."),
    };
    let parent = fs::canonicalize(parent).map_err(|source| WorktreeAdminError::Io {
        path: parent.into(),
        written: Vec::new(),
        source,
    })?;
    Ok(parent.join(name))
}
