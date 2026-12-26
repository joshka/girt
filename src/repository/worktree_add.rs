//! Linked worktrees for existing branches and commits.
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use thiserror::Error;

use super::reflog_policy::ReflogScope;
use super::worktree_create::{CreateWorktreeError, destination_path, register};
use super::{OpenError, OrphanWorktreeOptions, Repository, WorktreeError, WorktreeLinkStyle};
use crate::refs::{RefName, ReflogEntry, Target};
use crate::{Config, ObjectId, ObjectKind, ReadLimits, Signature};

/// How many linked worktrees are searched for the branch, and how many names are tried.
const MAX_WORKTREES: usize = 65_536;

/// What a new worktree's `HEAD` names.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WorktreeHead {
    /// An existing branch, as a full `refs/heads/` name.
    Branch(RefName),
    /// A commit, without a branch.
    Detached(ObjectId),
}

/// A worktree was not added.
///
/// Every variant except [`Create`](Self::Create) is a refusal that changed nothing.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AddWorktreeError {
    /// Another worktree has the branch checked out, or is rebasing or bisecting it.
    #[error("branch {} is in use by the worktree at {}", lossy(.branch), .worktree.display())]
    BranchInUse {
        /// The requested branch.
        branch: RefName,
        /// Working directory, or the Git directory if the working directory isn't known.
        worktree: PathBuf,
    },
    /// The name isn't an existing branch. Create the branch first.
    #[error("{} is not an existing branch", lossy(.0))]
    MissingBranch(RefName),
    /// `HEAD` would name an object that is missing or isn't a commit.
    #[error("{0} is not a commit in this repository")]
    NotCommit(ObjectId),
    /// A registration whose working directory is missing already claims the destination.
    ///
    /// The directory may have moved. Repair or prune the registration first.
    #[error("the missing worktree {0} is registered at this destination")]
    Registered(PathBuf),
    /// The source uses a sparse checkout, whose patterns can't be carried over.
    #[error("adding a worktree from a sparse checkout is not supported")]
    SparseCheckout,
    /// An existing worktree couldn't be inspected, so the branch may be in use there.
    #[error("cannot tell which branch the worktree at {worktree} uses")]
    Inspect {
        /// Git directory of the worktree.
        worktree: PathBuf,
        /// Why its state couldn't be read.
        #[source]
        source: Box<crate::Error>,
    },
    /// The registered worktrees couldn't be listed.
    #[error(transparent)]
    Worktrees(#[from] WorktreeError),
    /// The branch, commit or configuration couldn't be read.
    #[error("reading the repository")]
    Read(#[source] Box<crate::Error>),
    /// Registration was refused or failed. The error names any registration left behind.
    #[error(transparent)]
    Create(#[from] Box<CreateWorktreeError>),
}

impl Repository {
    /// Registers a linked worktree for an existing branch or commit, like
    /// `git worktree add --no-checkout`.
    ///
    /// The new worktree has an empty index and no files. Check its commit out through the returned
    /// repository, with [`Self::checkout_tree`] or [`Self::checkout_tree_with_filters`]. If that
    /// fails, the worktree stays registered and the checkout can be repeated.
    ///
    /// The destination must not exist, and its parent directory must. Its file name becomes the
    /// registration name, with a number added if that is taken. A branch is refused if any other
    /// worktree has it checked out, is rebasing it or is bisecting it. `HEAD` gets a reflog entry
    /// by `committer` when [`core.logAllRefUpdates`](Self::logs_updates_to) asks for one.
    ///
    /// With `extensions.worktreeConfig`, the new worktree starts with this one's `config.worktree`,
    /// without `core.bare` and `core.worktree`. No hook is run. The returned repository has the
    /// repository's own configuration only; reopen it with
    /// [`Self::open_with_config`] to apply global settings to a checkout.
    ///
    /// The caller must exclude other changes to worktrees and to the branch. There is no rollback:
    /// an interrupted call can leave a registration, which
    /// [`prune_worktree`](Self::prune_worktree) removes once its working directory is absent.
    ///
    /// # Errors
    ///
    /// See [`AddWorktreeError`]. Only [`AddWorktreeError::Create`] can follow a change on disk.
    ///
    /// # Examples
    ///
    /// ```
    /// use girt::refs::{RefEdit, RefName, Reflog};
    /// use girt::{
    ///     CommitFields, InitKind, ObjectFormat, Repository, Signature, Tree, TreeEntry, WorktreeHead,
    /// };
    ///
    /// # if cfg!(not(any(target_os = "linux", target_os = "macos"))) { return Ok(()); }
    /// let directory = tempfile::tempdir()?;
    /// let main = directory.path().join("main");
    /// let repo = Repository::init(ObjectFormat::Sha1, &main, InitKind::Worktree)?;
    /// # let loose = repo.loose_objects();
    /// # let author = Signature {
    /// #     name: b"A. Writer".to_vec(),
    /// #     email: b"a@example.com".to_vec(),
    /// #     seconds: 1_700_000_000,
    /// #     offset_minutes: 0,
    /// # };
    /// # let blob = loose.write_blob(b"text\n")?;
    /// # let entry = TreeEntry { name: b"file".to_vec(), mode: girt::EntryMode::Blob, id: blob };
    /// # let tree = loose.write_tree(&Tree::new(ObjectFormat::Sha1, vec![entry])?)?;
    /// # let commit = loose.write_commit(&girt::Commit::new(CommitFields {
    /// #     tree, parents: vec![], author: author.clone(), committer: author.clone(),
    /// #     extra_headers: vec![], message: b"one\n".to_vec(),
    /// # })?)?;
    /// let topic = RefName::branch("topic")?;
    /// repo.references()?
    ///     .transaction(&[RefEdit::create(topic.clone(), commit, Reflog::Preserve)])?;
    ///
    /// let path = directory.path().join("topic");
    /// let linked = repo.add_worktree(&path, &WorktreeHead::Branch(topic), &author)?;
    /// linked.checkout_tree(None, Some(tree))?;
    ///
    /// assert_eq!(std::fs::read(path.join("file"))?, b"text\n");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn add_worktree(
        &self,
        destination: impl AsRef<Path>,
        head: &WorktreeHead,
        committer: &Signature,
    ) -> Result<Self, AddWorktreeError> {
        self.add_worktree_with_link_style(
            destination,
            head,
            committer,
            WorktreeLinkStyle::Configured,
        )
    }

    /// [`Self::add_worktree`] with a choice of absolute or relative links.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::add_worktree`].
    pub fn add_worktree_with_link_style(
        &self,
        destination: impl AsRef<Path>,
        head: &WorktreeHead,
        committer: &Signature,
        link_style: WorktreeLinkStyle,
    ) -> Result<Self, AddWorktreeError> {
        let _lock_operation = crate::locks::operation();
        let (target, commit) = self.new_head(head)?;
        if self.enabled("core", "sparsecheckout")? {
            return Err(AddWorktreeError::SparseCheckout);
        }
        self.check_registrations(destination.as_ref(), head)?;

        let private_config = if self.enabled("extensions", "worktreeconfig")? {
            self.copied_worktree_config().map_err(Box::new)?
        } else {
            None
        };
        // The new worktree has no log yet, and isn't bare even when this repository is.
        let unset = self
            .config()
            .value("core", None, "logallrefupdates")
            .is_none();
        let logged = unset || self.reflog_scope().map_err(read_error)? != ReflogScope::Existing;
        let log = logged.then(|| ReflogEntry {
            old: ObjectId::null(self.object_format()),
            new: commit,
            committer: committer.clone(),
            message: Vec::new(),
        });
        let options = OrphanWorktreeOptions::default()
            .with_link_style(link_style)
            .with_private_config(private_config);
        let references = self
            .references()
            .map_err(|error| Box::new(CreateWorktreeError::from(error)))?;
        let location = register(
            references,
            destination.as_ref(),
            &target,
            log.as_ref(),
            MAX_WORKTREES,
            options,
        )
        .map_err(Box::new)?;
        let registration = location.git_dir().to_path_buf();
        let opened = location
            .open_with_config(&crate::config::ConfigInputs::default())
            .map_err(|source| CreateWorktreeError::Open {
                registration,
                source: Box::new(source),
            })
            .map_err(Box::new)?;
        Ok(opened)
    }

    /// The stored `HEAD` and the commit it leads to.
    fn new_head(&self, head: &WorktreeHead) -> Result<(Target, ObjectId), AddWorktreeError> {
        let (target, commit) = match head {
            WorktreeHead::Detached(commit) => (Target::Direct(*commit), *commit),
            WorktreeHead::Branch(branch) => {
                let missing = || AddWorktreeError::MissingBranch(branch.clone());
                if !branch.as_bytes().starts_with(b"refs/heads/") {
                    return Err(missing());
                }
                let references = self.references().map_err(read_error)?;
                let commit = references
                    .resolve(branch)
                    .map_err(read_error)?
                    .id
                    .ok_or_else(missing)?;
                (Target::Symbolic(branch.clone()), commit)
            }
        };
        let objects = self.objects().map_err(read_error)?;
        let header = objects
            .header(commit, ReadLimits::default())
            .map_err(read_error)?;
        if header.map(|header| header.kind()) != Some(ObjectKind::Commit) {
            return Err(AddWorktreeError::NotCommit(commit));
        }
        Ok((target, commit))
    }

    /// Refuses a destination or branch that an existing worktree claims.
    fn check_registrations(
        &self,
        destination: &Path,
        head: &WorktreeHead,
    ) -> Result<(), AddWorktreeError> {
        let destination = destination_path(destination).map_err(Box::new)?;
        let linked = self.worktrees(MAX_WORKTREES, &AtomicBool::new(false))?;
        if let Some(claimed) = linked
            .iter()
            .find(|linked| linked.path.as_deref() == Some(&destination))
            && !destination.exists()
        {
            return Err(AddWorktreeError::Registered(claimed.git_dir.clone()));
        }

        let WorktreeHead::Branch(branch) = head else {
            return Ok(());
        };
        let inspect = |git_dir: &Path, source: crate::Error| AddWorktreeError::Inspect {
            worktree: git_dir.to_owned(),
            source: Box::new(source),
        };
        let main = Self::open(self.common_dir())
            .map_err(|error| inspect(self.common_dir(), error.into()))?;
        if !main.is_bare()
            && main
                .uses_branch(branch)
                .map_err(|e| inspect(&main.git_dir, e))?
        {
            return Err(AddWorktreeError::BranchInUse {
                branch: branch.clone(),
                worktree: main.worktree().unwrap_or(main.git_dir()).to_owned(),
            });
        }
        for worktree in linked {
            let used = self
                .open_retained_worktree(&worktree.git_dir)
                .map_err(crate::Error::from)
                .and_then(|repository| repository.uses_branch(branch))
                .map_err(|error| inspect(&worktree.git_dir, error))?;
            if used {
                return Err(AddWorktreeError::BranchInUse {
                    branch: branch.clone(),
                    worktree: worktree.path.unwrap_or(worktree.git_dir),
                });
            }
        }
        Ok(())
    }

    /// Whether `HEAD` names the branch, or a rebase or bisection will return to it.
    fn uses_branch(&self, branch: &RefName) -> crate::Result<bool> {
        let head = self.references()?.read(&RefName::HEAD)?;
        if head == Some(Target::Symbolic(branch.clone())) {
            return Ok(true);
        }
        for file in ["rebase-merge/head-name", "rebase-apply/head-name"] {
            if read_optional(&self.git_dir.join(file))?.trim_ascii_end() == branch.as_bytes() {
                return Ok(true);
            }
        }
        // Git records the short branch name here.
        let bisected = read_optional(&self.git_dir.join("BISECT_START"))?;
        let short = branch.as_bytes().strip_prefix(b"refs/heads/");
        Ok(short == Some(bisected.trim_ascii_end()))
    }

    fn enabled(&self, section: &str, name: &str) -> Result<bool, AddWorktreeError> {
        let value = self.config().boolean(section, None, name);
        Ok(value.map_err(read_error)?.unwrap_or(false))
    }

    /// This worktree's private configuration, without the settings that describe its location.
    fn copied_worktree_config(&self) -> Result<Option<Vec<u8>>, CreateWorktreeError> {
        let path = self.git_dir.join("config.worktree");
        if !path.exists() {
            return Ok(None);
        }
        let bytes = super::read_config(&path, crate::config::ResolveLimits::default().bytes)?;
        let invalid = |source| {
            CreateWorktreeError::from(OpenError::Config {
                path: path.clone(),
                source,
            })
        };
        let mut document = crate::config::Document::parse(&bytes).map_err(invalid)?;
        while let Some(index) = location_setting(document.config()) {
            document.remove(index).map_err(invalid)?;
        }
        Ok(Some(document.as_bytes().to_vec()))
    }
}

fn location_setting(config: &Config) -> Option<usize> {
    config.entries().iter().position(|entry| {
        entry.section.eq_ignore_ascii_case(b"core")
            && entry.subsection.is_none()
            && (entry.name.eq_ignore_ascii_case(b"bare")
                || entry.name.eq_ignore_ascii_case(b"worktree"))
    })
}

fn read_optional(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result,
    }
}

fn read_error(error: impl Into<crate::Error>) -> AddWorktreeError {
    AddWorktreeError::Read(Box::new(error.into()))
}

fn lossy(name: &RefName) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(name.as_bytes())
}
