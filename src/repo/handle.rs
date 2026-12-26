use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::reader::ObjectView;
use crate::config::ConfigInputs;
use crate::refs::{Dereference, Expected, RefEdit, RefName, Reflog, Target};
use crate::workflow::{self, Environment, FetchOptions, NoCallbacks, PushOptions};
use crate::{Commit, LooseObjects, ObjectId, ObjectKind, Repository, Signature};

/// An owning convenience interface for trusted local repositories.
///
/// Construct with [`Self::discover`] for Git-default configuration and process environment, or
/// [`Self::new`] for an explicitly configured repository. Objects load lazily with default limits.
/// Use [`Repository`] for explicit limits, cancellation, and untrusted input; [`Self::repository`]
/// exposes that interface for operations needing more control. Shared reads use immutable object
/// snapshots and a synchronized lazy cache. This type is `Send + Sync`; `Log` owns its reader
/// state and can outlive the handle. See the [module contract](super).
///
/// # Filter programs
///
/// [`Self::clone`], [`Self::status`] and [`Self::switch`] convert files as `git` does, and that
/// includes running filter programs: the `filter.<name>.clean`, `smudge` and `process` commands
/// configured in local, global or system configuration, chosen for each path by the repository's
/// `.gitattributes`. Git LFS installs one of these. To convert line endings and `ident` without
/// running any program, opt out; a path that needs a program then fails with an error. For a
/// clone, pass [`CloneOptions::with_filter_commands`](workflow::CloneOptions::with_filter_commands)
/// to [`workflow::clone_with`] instead:
///
/// ```no_run
/// use girt::Repo;
/// use girt::filter::Commands;
///
/// let repo = Repo::discover(".")?.with_filter_commands(Commands::Refuse);
/// let report = repo.status()?;
/// # Ok::<(), girt::Error>(())
/// ```
#[derive(Debug)]
pub struct Repo {
    pub(super) reader: Arc<ObjectView>,
    loose: LooseObjects,
    pub(super) environment: Environment,
    filter_commands: crate::filter::Commands,
    hooks: crate::hooks::Policy,
}

/// A convenience-policy refusal or a switch that failed after checkout.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The supplied byte path contains invalid components.
    #[error("invalid repository-relative path {path:?}")]
    InvalidPath {
        /// Original path bytes.
        path: Vec<u8>,
    },
    /// A component was absent from a tree.
    #[error("path {path:?} is absent from tree {tree}")]
    PathAbsent {
        /// Original path bytes.
        path: Vec<u8>,

        /// Tree missing the component.
        tree: ObjectId,
    },
    /// A path component has the wrong mode for this lookup.
    #[error("path {path:?} requires {wanted:?}, found {found:?}")]
    PathKind {
        /// Original path bytes.
        path: Vec<u8>,

        /// Required kind at this component.
        wanted: ObjectKind,

        /// Actual entry kind.
        found: ObjectKind,
    },
    /// The requested remote has no configuration record.
    #[error("remote {name:?} is not configured")]
    RemoteNotConfigured {
        /// Requested remote name.
        name: String,
    },
    /// A URL-only remote has no fetch mapping; HEAD-only fetching is outside this prototype.
    #[error("remote {name:?} has no fetch refspecs; use workflow::fetch with explicit options")]
    NoFetchRefspecs {
        /// Requested remote name.
        name: String,
    },
    /// Recognized operation metadata requires explicit continuation or abort.
    #[error("finish or abort the current repository operation first")]
    OperationInProgress,
    /// A commit cannot be ordered without a committer date.
    #[error("commit {id} has no committer date")]
    MissingCommitter {
        /// Commit being walked.
        id: ObjectId,
    },
    /// Files and index have changed; HEAD publication failed. Inspect both reports before recovery.
    #[error("checkout completed but HEAD publication failed")]
    SwitchHead {
        /// Completed checkout effects.
        checkout: Box<crate::checkout::Report>,

        /// Reference and reflog publication effects.
        #[source]
        source: Box<crate::refs::TransactionError>,
    },
    /// The file's diff driver configures `textconv`, which Git runs before blaming and girt does
    /// not. Blame through [`crate::Objects::blame_with`] to attribute the stored bytes.
    #[error("diff driver {driver:?} of {path:?} configures textconv, which girt does not run")]
    Textconv {
        /// Original path bytes.
        path: Vec<u8>,
        /// Driver name from the `diff` attribute.
        driver: Vec<u8>,
    },
    /// `post-checkout` could not run or failed after the checkout and HEAD update completed.
    ///
    /// As with `git checkout`, the switch is not undone; the error carries its effects.
    #[error("post-checkout hook failed after switching")]
    PostCheckout {
        /// Completed checkout effects.
        checkout: Box<crate::checkout::Report>,
        /// The hook failure.
        #[source]
        source: Box<crate::Error>,
    },
    /// The commit hooks left an empty message; Git aborts such commits too.
    #[error("aborting commit due to empty commit message")]
    EmptyMessage,
    /// A `blame.ignoreRevsFile` value has no path, or needs `~user` expansion or an unset `HOME`.
    #[error("cannot use {value:?} as the path of an ignored revisions file")]
    IgnoredRevisionsPath {
        /// Configured value; empty when the setting has none.
        value: Vec<u8>,
    },
    /// A list of ignored revisions could not be read. Git also refuses to blame without it.
    #[error("reading ignored revisions from {}", path.display())]
    IgnoredRevisionsFile {
        /// File named by `blame.ignoreRevsFile` or the caller.
        path: PathBuf,
        /// Why it could not be read.
        #[source]
        source: std::io::Error,
    },
    /// A line in a list of ignored revisions is not an unabbreviated object ID.
    #[error("{}:{line} is not a full object ID", path.display())]
    IgnoredRevision {
        /// The list.
        path: PathBuf,
        /// One-based line number.
        line: usize,
    },
}

impl Repo {
    /// Owns `repository`, capturing the process environment for identity and transfers.
    ///
    /// No object or reference store is opened. Compose [`Repository::open_with_config`] first to
    /// choose configuration inputs explicitly; use [`Self::with_environment`] for isolated callers.
    pub fn new(repository: Repository) -> Self {
        let loose = repository.loose_objects();
        Self {
            reader: Arc::new(ObjectView::new(repository)),
            loose,
            environment: Environment::from_process(),
            filter_commands: crate::filter::Commands::Run,
            hooks: crate::hooks::Policy::Ignore,
        }
    }

    /// Discovers a repository with [`ConfigInputs::git_default`] and
    /// [`Repository::discover_with_config`].
    ///
    /// # Errors
    ///
    /// Reports configuration and discovery errors before any mutation.
    pub fn discover(path: impl AsRef<Path>) -> crate::Result<Self> {
        let environment = Environment::from_process();
        let inputs = ConfigInputs::git_default(&environment)?;
        let repository = Repository::discover_with_config(path, &inputs)?;
        Ok(Self::new(repository).with_environment(environment))
    }

    /// Clones a URL and checks out its default branch with [`workflow::clone()`].
    ///
    /// Uses Git-default configuration and the process environment. Checkout converts files and
    /// runs filter programs as `git clone` does; see [Filter programs](Self#filter-programs).
    /// For explicit options or callbacks use [`workflow::clone_with`], then construct a handle
    /// with [`Self::new`].
    ///
    /// # Errors
    ///
    /// Preserves workflow partial clone/checkout reports; see [`workflow::clone_with`].
    pub fn clone(url: &str, destination: impl AsRef<Path>) -> crate::Result<Self> {
        let outcome = workflow::clone(url, destination)?;
        let repository = outcome
            .clone
            .repository
            .ok_or_else(|| std::io::Error::other("completed clone has no repository"))?;
        Ok(Self::new(repository))
    }

    /// Chooses the environment for [`Signature`], [`Repository::ignore_rules`],
    /// [`Repository::diff_attributes`] and [`workflow`].
    /// Repository configuration is unchanged; load it with matching inputs before construction.
    #[must_use]
    pub fn with_environment(mut self, environment: Environment) -> Self {
        self.environment = environment;
        self
    }

    /// Chooses whether [`Self::status`] and [`Self::switch`] run filter programs.
    ///
    /// The default is [`Commands::Run`](crate::filter::Commands::Run), as `git` runs them; see
    /// [Filter programs](Self#filter-programs).
    #[must_use]
    pub fn with_filter_commands(mut self, commands: crate::filter::Commands) -> Self {
        self.filter_commands = commands;
        self
    }

    /// Chooses whether [`Self::commit`], [`Self::switch`] and [`Self::push`] run the repository's
    /// hooks.
    ///
    /// The default, [`Policy::Ignore`](crate::hooks::Policy::Ignore), runs none: hooks are
    /// programs the repository chooses, so running them is the caller's decision. With
    /// [`Policy::Run`](crate::hooks::Policy::Run), `commit` runs `pre-commit`,
    /// `prepare-commit-msg <file> message`, `commit-msg <file>` and `post-commit` (whose
    /// failures, as in Git, are not reported once the commit is published), `switch` runs
    /// `post-checkout <old> <new> 1`, and `push` runs `pre-push`, with Git's arguments, working
    /// directory, `GIT_INDEX_FILE` and `GIT_EDITOR=:`. See [`crate::hooks`].
    #[must_use]
    pub fn with_hooks(mut self, policy: crate::hooks::Policy) -> Self {
        self.hooks = policy;
        self
    }

    /// Borrows the explicit API for operations outside this prototype's policy.
    pub fn repository(&self) -> &Repository {
        &self.reader.repository
    }

    /// Resolves supported revision syntax through [`crate::revision::Resolver::resolve`].
    /// Accepts revision text or an [`ObjectId`]; other inputs are parsed from their [`Display`].
    ///
    /// # Errors
    ///
    /// Returns parse/resolution/storage errors. Unknown revisions and missing objects trigger one
    /// object refresh and retry; corruption and resource refusals do not.
    pub fn rev_parse(&self, revision: impl Display) -> crate::Result<ObjectId> {
        self.reader.resolve(revision, None)
    }

    /// Reads a byte path below a revision's tree using [`crate::revision::Resolver::resolve_to`],
    /// [`crate::Objects::read_tree`] and [`crate::Objects::read_blob`]. Paths are literal
    /// repository-relative components; revision path syntax is not interpolated into them. The
    /// revision accepts text or an [`ObjectId`], as in [`Self::rev_parse`].
    ///
    /// # Errors
    ///
    /// Reports invalid/absent paths, wrong kinds and storage failures. Each missing object gets
    /// one refresh and retry. Gitlinks are not traversed.
    pub fn blob_at(
        &self,
        revision: impl Display,
        path: impl AsRef<[u8]>,
    ) -> crate::Result<Vec<u8>> {
        let path = path.as_ref();
        if path.is_empty()
            || path
                .split(|b| *b == b'/')
                .any(|p| p.is_empty() || p == b"." || p == b".." || p.contains(&0))
        {
            return Err(Error::InvalidPath {
                path: path.to_vec(),
            }
            .into());
        }
        let mut id = self.reader.resolve(revision, Some(ObjectKind::Tree))?;
        let mut components = path.split(|b| *b == b'/').peekable();
        while let Some(component) = components.next() {
            let tree = self.reader.read_tree(id)?;
            let entry = tree
                .entries()
                .iter()
                .find(|e| e.name == component)
                .ok_or_else(|| Error::PathAbsent {
                    path: path.to_vec(),
                    tree: id,
                })?;
            let wanted = if components.peek().is_some() {
                ObjectKind::Tree
            } else {
                ObjectKind::Blob
            };
            if entry.mode.object_kind() != wanted {
                return Err(Error::PathKind {
                    path: path.to_vec(),
                    wanted,
                    found: entry.mode.object_kind(),
                }
                .into());
            }
            id = entry.id;
        }
        self.reader.read_blob(id)
    }

    /// Attributes lines through [`crate::Objects::blame`] with default limits.
    /// Resolves `revision` to a commit; paths remain literal bytes.
    ///
    /// Reads the path's diff driver from [`Repository::diff_attributes`] as `git blame` does: a
    /// driver with `diff.<driver>.textconv` is refused, since Git would blame the converted text.
    /// `binary` and `-diff` do not change blame, in Git or here.
    ///
    /// Looks past the commits in [`Self::configured_ignored_revisions`]. Use
    /// [`Self::blame_with_options`] to choose them instead.
    ///
    /// # Errors
    ///
    /// Returns revision resolution, attribute and blame errors, [`Error::Textconv`], and errors
    /// reading a configured list of ignored revisions, without mutation.
    pub fn blame(
        &self,
        revision: impl Display,
        path: impl AsRef<[u8]>,
    ) -> crate::Result<Vec<crate::blame::Hunk>> {
        self.blame_with(
            revision,
            path,
            Default::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    /// Attributes lines through [`crate::Objects::blame_with`] with explicit controls.
    ///
    /// Refuses a textconv driver and applies `blame.ignoreRevsFile` as [`Self::blame`] does.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::blame`], without partial attribution.
    pub fn blame_with(
        &self,
        revision: impl Display,
        path: impl AsRef<[u8]>,
        limits: crate::blame::Limits,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::Result<Vec<crate::blame::Hunk>> {
        let options = crate::blame::Options::default()
            .with_ignored(self.configured_ignored_revisions()?)
            .with_limits(limits);
        self.blame_with_options(revision, path, &options, cancel)
    }

    /// Attributes lines through [`crate::Objects::blame_with_options`].
    ///
    /// Looks past only the commits in `options`, not those `blame.ignoreRevsFile` lists. Add
    /// [`Self::configured_ignored_revisions`] to include them. Refuses a textconv driver as
    /// [`Self::blame`] does.
    ///
    /// # Errors
    ///
    /// Returns revision resolution, attribute and blame errors, and [`Error::Textconv`], without
    /// partial attribution.
    pub fn blame_with_options(
        &self,
        revision: impl Display,
        path: impl AsRef<[u8]>,
        options: &crate::blame::Options,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::Result<Vec<crate::blame::Hunk>> {
        let commit = self.reader.resolve(revision, Some(ObjectKind::Commit))?;
        let path = path.as_ref();
        let mut attributes = self.reader.repository.diff_attributes(&self.environment)?;
        // Blame itself reports an invalid path.
        if crate::blame::valid_path(path)
            && let Some(driver) = attributes.textconv_driver(path)?
        {
            return Err(Error::Textconv {
                path: path.to_vec(),
                driver,
            }
            .into());
        }
        Ok(self
            .reader
            .snapshot()?
            .blame_with_options(commit, path, options, cancel)?)
    }

    /// Compares HEAD, index and working files with ignore-aware collapsed untracked paths.
    ///
    /// Loads [`Repository::ignore_rules`] with the captured environment, then calls
    /// [`Repository::status`] with HEAD as baseline and
    /// [`crate::status::UntrackedFiles::Collapsed`]. Tracked files are compared after the
    /// conversions of [`Repository::filters`], through [`Repository::status_with_filters`],
    /// running filter programs unless [`Self::with_filter_commands`] refuses them. Use
    /// [`Self::repository`] and [`Repository::raw_status`] for raw bytes.
    ///
    /// # Errors
    ///
    /// Returns ignore-rule loading and status platform, storage and resource failures unchanged.
    /// No mutation occurs.
    pub fn status(&self) -> crate::Result<crate::status::Report> {
        let repository = &self.reader.repository;
        let rules = repository.ignore_rules(&self.environment)?;
        let mut filters = repository.filters(&self.environment, self.filter_commands)?;
        Ok(repository.status_with_filters(
            crate::status::Baseline::Head,
            crate::status::UntrackedFiles::Collapsed,
            &rules,
            &crate::pathspec::Pathspec::all(),
            &mut filters,
            crate::status::Limits::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )?)
    }

    /// Writes the `git diff <old> <new>` patch between two revisions' trees.
    ///
    /// Resolves both revisions to trees as [`Self::rev_parse`] does, detects renames (including
    /// empty files, as Git does) as `diff.renames` and `diff.renameLimit` configure through
    /// [`Repository::rewrite_options`] and [`crate::Objects::diff_trees_with`], loads
    /// [`Repository::diff_attributes`], then calls [`crate::Objects::write_patch_with`] with
    /// default options and limits. Attributes come from the working tree (`attr.tree` or
    /// `GIT_ATTR_SOURCE` when set, none in a bare repository), so `binary`, `-diff` and
    /// `diff=<driver>` apply as in `git diff`; a driver with textconv or an external command is
    /// refused. Abbreviation is automatic; `core.abbrev` and other `diff.*` settings
    /// are not read. Use [`crate::Objects::write_patch_with`] for context, abbreviation,
    /// binary policy, drivers or limits. Pass a buffered writer: each patch line is a separate
    /// write.
    ///
    /// # Errors
    ///
    /// Returns resolution, rename configuration, attribute, comparison and [`crate::patch::Error`]
    /// failures. Lines written before a failure remain in `out`.
    pub fn write_patch(
        &self,
        out: impl std::io::Write,
        old: impl Display,
        new: impl Display,
    ) -> crate::Result<()> {
        let old = self.reader.resolve(old, Some(ObjectKind::Tree))?;
        let new = self.reader.resolve(new, Some(ObjectKind::Tree))?;
        let objects = self.reader.snapshot()?;
        let configured = self.reader.repository.rewrite_options()?;
        let entries = if configured.enabled {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let (old, new) = (Some(old), Some(new));
            objects
                .diff_trees_with(old, new, configured.options, Default::default(), &cancel)?
                .entries
        } else {
            let changes = objects.compare_trees(Some(old), Some(new))?;
            changes
                .into_iter()
                .map(crate::tree_diff::Entry::Change)
                .collect()
        };
        let mut attributes = self.reader.repository.diff_attributes(&self.environment)?;
        Ok(objects.write_patch_with(
            out,
            &entries,
            crate::patch::Options::default(),
            Some(&mut attributes),
            crate::patch::Limits::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )?)
    }

    /// Starts an empty snapshot through [`crate::tree::TreeEditor::new`].
    /// Supply stored subtrees explicitly with `set_entry`; this does not load HEAD or stage files.
    pub fn tree_editor(&self) -> crate::tree::TreeEditor<'_> {
        crate::tree::TreeEditor::new(&self.loose)
    }

    /// Writes a commit with configured [`Signature::author`] and [`Signature::committer`], then
    /// advances resolved HEAD conditionally through [`crate::refs::References::transaction`].
    /// Uses [`Commit::builder`] and [`LooseObjects::write_commit`]. The current HEAD is the sole
    /// parent; unborn HEAD creates a root. Appends the message's first line to HEAD and each
    /// symbolic alias/branch in its chain (only HEAD when detached), even if
    /// `core.logAllRefUpdates` is disabled. This deliberate policy always keeps a reflog for
    /// convenience commits. The index and working files remain unchanged; this does not stage
    /// paths. Recognized in-progress operation metadata is refused through
    /// [`Repository::operation_state`]; merge/rebase commits need explicit orchestration.
    /// Before switching, the index/files must represent the new HEAD tree: commit an already
    /// staged index, or materialize the supplied snapshot separately.
    ///
    /// # Errors
    ///
    /// Rejects missing/wrong-kind trees, invalid identities and concurrent HEAD changes. A commit
    /// object may remain after publication failure. Reference errors retain partial effects;
    /// inspect them before retrying. Caller exclusion must cover HEAD observation through
    /// publication.
    pub fn commit(&mut self, tree: ObjectId, message: impl AsRef<[u8]>) -> crate::Result<ObjectId> {
        let refs = self.reader.repository.references()?;
        let parent = refs.resolve(&RefName::HEAD)?.id;
        self.commit_onto(parent, tree, message)
    }

    /// Commits as [`Self::commit`] does, but only while HEAD is still at `parent`, or unborn for
    /// `None`.
    ///
    /// Read HEAD before preparing `tree`, and pass it here. If another program commits meanwhile,
    /// this fails instead of publishing a tree that undoes its changes.
    ///
    /// # Errors
    ///
    /// Returns [`Self::commit`]'s errors.
    pub fn commit_onto(
        &mut self,
        parent: Option<ObjectId>,
        tree: ObjectId,
        message: impl AsRef<[u8]>,
    ) -> crate::Result<ObjectId> {
        self.require_idle()?;
        self.reader.read_tree(tree)?;
        let author = Signature::author(self.reader.repository.config(), &self.environment)?;
        let committer = Signature::committer(self.reader.repository.config(), &self.environment)?;
        let refs = self.reader.repository.references()?;
        let expected = parent.map_or(Expected::Absent, |id| Expected::Value(Target::Direct(id)));
        let message = self.run_commit_hooks(message.as_ref())?;
        let commit = Commit::builder(tree, author, &message)
            .committer(committer.clone())
            .parents(parent)
            .build()?;
        let prefix = if parent.is_some() {
            b"commit: ".as_slice()
        } else {
            b"commit (initial): ".as_slice()
        };
        let message = [prefix, first_line(commit.message())].concat();
        let id = self.loose.write_commit(&commit)?;
        let edit = RefEdit::new(
            RefName::HEAD,
            Some(Target::Direct(id)),
            expected,
            Reflog::Append { committer, message },
        );
        let edit = edit.with_dereference(Dereference::Follow);
        refs.transaction(&[edit])?;
        if self.hooks != crate::hooks::Policy::Ignore {
            // The commit is published. As in Git, `post-commit` cannot undo it, so neither its
            // exit status nor a failure to run it is reported; an error here would invite a
            // retry that commits twice.
            let cancel = std::sync::atomic::AtomicBool::new(false);
            if let Ok(hooks) = self.hook_runner() {
                let _ = hooks.run(
                    "post-commit",
                    &self.commit_invocation(),
                    self.hooks,
                    crate::transport::TransportControl::new(&cancel),
                );
            }
        }
        Ok(id)
    }

    fn hook_runner(&self) -> crate::Result<crate::hooks::Hooks> {
        Ok(crate::hooks::Hooks::new(
            &self.reader.repository,
            &self.environment,
        )?)
    }

    fn commit_invocation(&self) -> crate::hooks::Invocation {
        crate::hooks::Invocation::new()
            .with_env("GIT_INDEX_FILE", self.index_argument())
            .with_env("GIT_EDITOR", ":")
    }

    fn index_argument(&self) -> std::ffi::OsString {
        let index = self.reader.repository.git_dir().join("index");
        match self.hook_runner() {
            Ok(hooks) => hooks.argument_path(&index),
            Err(_) => index.into_os_string(),
        }
    }

    /// Runs `pre-commit`, `prepare-commit-msg` and `commit-msg`, returning the message the hooks
    /// leave in `COMMIT_EDITMSG`, or `message` unchanged when hooks are ignored.
    fn run_commit_hooks(&self, message: &[u8]) -> crate::Result<Vec<u8>> {
        use crate::hooks::{Found, Policy};
        if self.hooks == Policy::Ignore {
            return Ok(message.to_vec());
        }
        let hooks = self.hook_runner()?;
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let control = || crate::transport::TransportControl::new(&cancel);
        hooks.run_blocking(
            "pre-commit",
            &self.commit_invocation(),
            self.hooks,
            control(),
        )?;
        // Git always records the message here; `post-commit` hooks may read it.
        let path = self.reader.repository.git_dir().join("COMMIT_EDITMSG");
        std::fs::write(&path, message)?;
        let message_hooks = ["prepare-commit-msg", "commit-msg"];
        if message_hooks
            .iter()
            .all(|name| !matches!(hooks.find(name), Found::Executable(_)))
        {
            return Ok(message.to_vec());
        }
        let argument = hooks.argument_path(&path);
        let prepare = self
            .commit_invocation()
            .with_argument(argument.clone())
            .with_argument("message");
        hooks.run_blocking("prepare-commit-msg", &prepare, self.hooks, control())?;
        let check = self.commit_invocation().with_argument(argument);
        hooks.run_blocking("commit-msg", &check, self.hooks, control())?;
        let edited = std::fs::read(&path)?;
        if edited.iter().all(u8::is_ascii_whitespace) {
            return Err(Error::EmptyMessage.into());
        }
        Ok(edited)
    }

    /// Checks out an existing local branch through [`Repository::checkout_tree_with_filters`] and
    /// changes stored HEAD through [`crate::refs::References::transaction`], appending a
    /// Git-style checkout reflog on HEAD even when `core.logAllRefUpdates` is disabled.
    /// Holds prepared HEAD/reference locks across checkout. Caller must exclude all other working
    /// tree and reference writers, including activity in linked worktrees; branch occupancy is not
    /// checked. [`Repository::operation_state`] refuses recognized in-progress operations. Files
    /// are written as `git` writes them, running filter programs unless
    /// [`Self::with_filter_commands`] refuses them; see [Filter programs](Self#filter-programs).
    /// Checkout requires Linux/macOS and refuses dirty or obstructed paths. The index and files
    /// must already match HEAD: a preceding `commit(tree, message)` does not stage or check out
    /// that tree.
    ///
    /// # Errors
    ///
    /// Preparation and checkout failures preserve HEAD. Checkout failures carry partial file/index
    /// effects. [`Error::SwitchHead`] retains a completed checkout when HEAD publication fails;
    /// inspect the new index/files and reference effects before recovery. No rollback is attempted.
    pub fn switch(&mut self, branch: &str) -> crate::Result<crate::checkout::Report> {
        self.switch_with(branch, || {}, || {})
    }

    fn switch_with(
        &mut self,
        branch: &str,
        after_prepare: impl FnOnce(),
        after_checkout: impl FnOnce(),
    ) -> crate::Result<crate::checkout::Report> {
        self.require_idle()?;
        let branch_name = branch;
        let branch = RefName::branch(branch_name)?;
        let repository = &self.reader.repository;
        let refs = repository.references()?;
        let stored = refs.read(&RefName::HEAD)?;
        let from = match &stored {
            Some(Target::Symbolic(name)) => name
                .as_bytes()
                .strip_prefix(b"refs/heads/")
                .unwrap_or(name.as_bytes())
                .to_vec(),
            Some(Target::Direct(id)) => id.to_string().into_bytes(),
            None => Vec::new(),
        };
        let message = [
            b"checkout: moving from ".as_slice(),
            &from,
            b" to ",
            branch_name.as_bytes(),
        ]
        .concat();
        let committer = Signature::committer(repository.config(), &self.environment)?;
        let expected = stored.map_or(Expected::Absent, Expected::Value);
        let edit = RefEdit::new(
            RefName::HEAD,
            Some(Target::Symbolic(branch)),
            expected,
            Reflog::Append { committer, message },
        )
        .with_dereference(Dereference::Stored);
        let prepared = refs.prepare_transaction(&[edit])?;
        after_prepare();
        // Old and new symbolic chains are now locked. Read their tips under those same locks.
        let old = refs.resolve(&RefName::HEAD)?.id;
        let baseline = old
            .map(|id| self.reader.read_commit(id).map(|commit| commit.tree()))
            .transpose()?;
        let revision = format!("refs/heads/{branch_name}");
        let target = self.reader.resolve(&revision, Some(ObjectKind::Commit))?;
        let target_tree = self.reader.read_commit(target)?.tree();
        // The baseline is checked with the attributes now in the working tree, and the target is
        // written with its own, as Git reads them from the index it checks out.
        let mut current = repository.filters(&self.environment, self.filter_commands)?;
        let mut next = repository.filters_for_checkout(
            &self.environment,
            target_tree,
            self.filter_commands,
        )?;
        let checkout = repository.checkout_tree_with_filters(
            baseline,
            Some(target_tree),
            &mut current,
            &mut next,
            crate::checkout::Limits::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )?;
        after_checkout();
        if let Err(source) = prepared.publish() {
            return Err(Error::SwitchHead {
                checkout: Box::new(checkout),
                source: Box::new(source),
            }
            .into());
        }
        if self.hooks != crate::hooks::Policy::Ignore {
            let null = crate::ObjectId::null(repository.object_format());
            let invocation = crate::hooks::Invocation::new()
                .with_argument(old.unwrap_or(null).to_string())
                .with_argument(target.to_string())
                .with_argument("1");
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = self.hook_runner().and_then(|hooks| {
                Ok(hooks.run_blocking(
                    "post-checkout",
                    &invocation,
                    self.hooks,
                    crate::transport::TransportControl::new(&cancel),
                )?)
            });
            if let Err(source) = result {
                return Err(Error::PostCheckout {
                    checkout: Box::new(checkout),
                    source: source.into(),
                }
                .into());
            }
        }
        Ok(checkout)
    }

    fn require_idle(&self) -> crate::Result<()> {
        if !self
            .reader
            .repository
            .operation_state(Default::default())?
            .is_empty()
        {
            return Err(Error::OperationInProgress.into());
        }
        Ok(())
    }

    /// Fetches a configured remote using its fetch refspecs and [`workflow::fetch`].
    /// Uses the captured environment and [`NoCallbacks`]; use `workflow` for prompts or progress.
    /// Requires at least one configured fetch refspec. `remote.<name>.tagopt`, remote/fetch prune
    /// settings, automatic tag following and depth configuration are not interpreted; use explicit
    /// [`FetchOptions`] through `workflow` to choose those policies.
    ///
    /// # Errors
    ///
    /// Returns configured-remote and transfer errors, preserving partial installation/publication
    /// reports. Shallow boundaries in this handle remain unchanged; reopen after shallow changes.
    pub fn fetch(&self, remote: &str) -> crate::Result<workflow::FetchOutcome> {
        let configured = crate::remote::ConfiguredRemote::find(
            self.reader.repository.config(),
            remote.as_bytes(),
        )?
        .ok_or_else(|| Error::RemoteNotConfigured {
            name: remote.to_owned(),
        })?;
        if configured.fetch_refspecs().is_empty() {
            return Err(Error::NoFetchRefspecs {
                name: remote.to_owned(),
            }
            .into());
        }
        let options = FetchOptions::new(configured.fetch_refspecs().iter().map(|r| r.to_bytes()));
        Ok(workflow::fetch(
            &self.reader.repository,
            remote,
            &options,
            &self.environment,
            &mut NoCallbacks,
        )?)
    }

    /// Pushes the current branch where `git push` without arguments would.
    ///
    /// [`workflow::push_destination`] reads the remote and reference from the branch's
    /// configuration and `push.default`, and expects the remote to have the value of the
    /// remote-tracking reference. [`Self::push`] then sends that one fast-forward update. Check
    /// `all_succeeded()` on the returned report: a remote that has moved since the last fetch is
    /// reported there as a rejection.
    ///
    /// # Errors
    ///
    /// Returns [`workflow::PushDestinationError`] when the configuration selects no single
    /// destination, before contacting any remote, and otherwise the errors of [`Self::push`].
    pub fn push_current_branch(&self) -> crate::Result<crate::push::PushReport> {
        let destination = workflow::push_destination(&self.reader.repository)?;
        self.push(&destination.remote, vec![destination.command()])
    }

    /// Pushes explicit leased commands by remote name through [`workflow::push`].
    /// Destination/lease selection stays with the caller; push.default is not interpreted. Use
    /// [`Self::push_current_branch`] to let configuration decide.
    /// Check `all_succeeded()` on the returned report. Uses [`PushOptions`] with a configured
    /// [`Signature::committer`] for reflogs and no prompts.
    ///
    /// # Errors
    ///
    /// Preserves workflow partial/uncertain effects. Read remote state before retrying uncertainty.
    pub fn push(
        &self,
        remote: &str,
        commands: Vec<crate::push::PushCommand>,
    ) -> crate::Result<crate::push::PushReport> {
        let identity = Signature::committer(self.reader.repository.config(), &self.environment)?;
        let options = PushOptions::default()
            .with_identity(identity)
            .with_hooks(self.hooks);
        Ok(workflow::push(
            &self.reader.repository,
            remote,
            commands,
            &options,
            &self.environment,
            &mut NoCallbacks,
        )?)
    }
}

/// The message's first line that isn't blank, which is what `git commit` logs. A subject can span
/// more lines.
fn first_line(message: &[u8]) -> &[u8] {
    message
        .split(|&byte| byte == b'\n')
        .map(<[u8]>::trim_ascii_end)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::{InitKind, ObjectFormat};

    #[test]
    fn switch_locks_target_before_reading_and_retains_checkout_on_publication_failure() {
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(ObjectFormat::Sha1, dir.path(), InitKind::Worktree).unwrap();
        let environment = Environment::default()
            .with("GIT_AUTHOR_NAME", "A")
            .with("GIT_AUTHOR_EMAIL", "a@example.com")
            .with("GIT_COMMITTER_NAME", "A")
            .with("GIT_COMMITTER_EMAIL", "a@example.com");
        let mut handle = Repo::new(repository).with_environment(environment);
        let tree = handle.tree_editor().write().unwrap();
        let root = handle.commit(tree, "root").unwrap();
        handle
            .repository()
            .references()
            .unwrap()
            .transaction(&[RefEdit::create(
                RefName::branch("topic").unwrap(),
                root,
                Reflog::Preserve,
            )])
            .unwrap();
        let git_dir = handle.repository().git_dir().to_path_buf();

        let error = handle
            .switch_with(
                "topic",
                || {
                    assert!(git_dir.join("HEAD.lock").exists());
                    assert!(git_dir.join("refs/heads/topic.lock").exists());
                },
                || std::fs::remove_file(git_dir.join("HEAD.lock")).unwrap(),
            )
            .unwrap_err();

        let Error::SwitchHead {
            checkout,
            source: _,
        } = error.downcast::<Error>().unwrap()
        else {
            panic!("expected a post-checkout publication failure");
        };
        assert!(checkout.index_published);
        assert!(handle.repository().git_dir().join("index").exists());
        assert_eq!(
            handle.repository().head().unwrap().name,
            RefName::branch("main").unwrap()
        );
    }
}
