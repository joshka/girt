use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use super::{UpdateOptions, UpdatePlan, UpdateReport};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::fetch::FetchLimits;
use crate::transport::TransportControl;
use crate::{Repository, workflow};

/// Completed population phases, also retained on failure. No phase is rolled back.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct PopulateReport {
    /// Clone completed in the parent's modules storage. Its repository snapshot predates layout
    /// edits.
    pub cloned: Option<Box<workflow::CloneOutcome>>,
    /// Fetch completed in a previously populated child.
    pub fetched: Option<workflow::FetchOutcome>,
    /// The recorded commit was fetched by ID and installed, after no branch or tag brought it.
    pub fetched_by_id: bool,
    /// Worktree location was published in the new child's config.
    pub worktree_configured: bool,
    /// The child's exclusive `.git` file was written.
    pub gitfile_written: bool,
    /// Completed filtered checkout/HEAD publication, including no-op updates.
    pub update: Option<UpdateReport>,
}

/// A failed population with all completed phases retained for caller-directed recovery.
#[derive(Debug, thiserror::Error)]
#[error("submodule population failed: {source}")]
pub struct PopulateError {
    /// Completed phases; nested failures can additionally retain partial effects.
    pub report: Box<PopulateReport>,
    /// The failed phase or refusal.
    #[source]
    pub source: PopulateFailure,
}

/// Population refusal or failed phase. Existing paths are never deleted or replaced.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PopulateFailure {
    /// Platform or update method is unsupported, or the plan became stale.
    #[error(transparent)]
    Update(#[from] super::UpdateError),
    /// A reserved path exists, has nonempty content, or traverses a symlink/alias.
    #[error("submodule destination is occupied or unsafe: {}", .0.display())]
    Occupied(PathBuf),
    /// Layout creation or metadata inspection failed; partial owned directories can remain.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Repository/config/index/object preparation failed without hiding its original type.
    #[error(transparent)]
    Prepare(Box<crate::Error>),
    /// No longer returned: a child marked `shallow` is cloned at a depth of one.
    #[error("shallow submodule cloning is not supported")]
    Shallow,
    /// The URL cannot be represented by the current string-based workflow transport API.
    #[error("submodule URL is not UTF-8")]
    UrlEncoding,
    /// Clone failed; inspect its nested partial report before recovery.
    #[error(transparent)]
    Clone(Box<workflow::CloneError>),
    /// Fetch failed; inspect any retained installation/reference effects.
    #[error(transparent)]
    Fetch(Box<workflow::TransferError>),
    /// No branch or tag brought the recorded commit, and the remote did not send it by ID.
    ///
    /// The remote either does not have the commit or refuses to send one its references don't
    /// reach, as servers speaking protocol v0 normally do. The child stays populated, so
    /// populating again after the commit is published can succeed.
    #[error("the remote did not send recorded submodule commit {0}")]
    MissingCommit(crate::ObjectId),
}

impl UpdatePlan {
    /// Explicitly clones/fetches a child if necessary, then applies its recorded checkout.
    ///
    /// Unlike [`Self::apply`], this operation authorizes transport. New child metadata is cloned
    /// into `parent.common_dir()/modules/<name>`, then configured with `core.worktree` and linked
    /// by an exclusively created child `.git` file. It writes absolute paths; Git reads both
    /// absolute and relative gitfiles/worktree settings. No existing metadata is moved or removed.
    /// The checkout starts from an empty baseline for a newly created child, uses its own target
    /// attributes and explicitly permitted filters, and always detaches its HEAD.
    ///
    /// Existing populated children fetch origin's advertised heads/tags only when the recorded
    /// commit is absent, preserving their local branches. If a clone or fetch of heads/tags does
    /// not bring the recorded commit, origin is asked for it by ID; no reference is created for
    /// it, and another commit is never used instead. None performs no transport;
    /// rebase, merge and custom methods are refused. A new child marked `shallow` is cloned at a
    /// depth of one, tracking only its remote's default branch, as in Git; if its URL is a local
    /// path or `file://`, the source must not itself be shallow. Branch selection does not change a recorded-commit checkout.
    ///
    /// Configuration inherits the parent's explicitly selected non-local layers plus the child's
    /// local config. Transport receives the captured environment and automatic protocol policy
    /// (`GIT_PROTOCOL_FROM_USER=0`); file URLs therefore need explicitly authorized file transport.
    /// Clone uses bounded workflow defaults and existing-child fetch inherits [`workflow::fetch`]'s
    /// trusted limits, unless [`UpdateOptions::fetch_limits`] sets both.
    /// [`Self::populate_controlled`] adds cancellation and a deadline.
    ///
    /// The caller must exclusively own the parent index/config and child metadata/worktree paths
    /// and ancestors throughout. No-follow/exact-spelling checks refuse symlinks and path aliases,
    /// but concurrent replacement and hostile child metadata are outside this contract. Reopen
    /// handles after changes. Publication is not atomic or crash-durable across phases.
    ///
    /// # Errors
    ///
    /// Returns completed clone/fetch/layout phases in [`PopulateError::report`]; the nested source
    /// can retain additional partial effects. A failed new child can leave modules storage,
    /// directories, config, a gitfile or checkout effects. Inspect those under exclusive ownership
    /// before recovery; never delete a collided path based on this error. Existing absorbed
    /// metadata with no worktree is refused rather than adopted. Checkout requires Linux/macOS.
    ///
    /// ```no_run
    /// use girt::{Repository, Signature, submodule, workflow};
    /// # fn populate(parent: &Repository, plan: &submodule::UpdatePlan, person: Signature)
    /// # -> Result<(), Box<dyn std::error::Error>> {
    /// let options = submodule::UpdateOptions::new(person)
    ///     .with_environment(workflow::Environment::from_process());
    /// let report = plan.populate(parent, &options, &mut workflow::NoCallbacks)?;
    /// assert!(report.update.is_some());
    /// # Ok(())
    /// # }
    /// ```
    pub fn populate(
        &self,
        parent: &Repository,
        options: &UpdateOptions,
        callbacks: &mut dyn workflow::TransferCallbacks,
    ) -> Result<PopulateReport, PopulateError> {
        let cancel = AtomicBool::new(false);
        self.populate_controlled(parent, options, TransportControl::new(&cancel), callbacks)
    }

    /// Populates like [`Self::populate`], with caller-selected cancellation and deadline.
    ///
    /// `control` covers the clone or fetch as [`workflow::clone_controlled`] and
    /// [`workflow::fetch_controlled`] describe. The checkout notices only cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`Self::populate`]'s errors. An interruption is the failure of the phase it stopped;
    /// completed phases remain in [`PopulateError::report`].
    pub fn populate_controlled(
        &self,
        parent: &Repository,
        options: &UpdateOptions,
        control: TransportControl<'_>,
        callbacks: &mut dyn workflow::TransferCallbacks,
    ) -> Result<PopulateReport, PopulateError> {
        let mut report = PopulateReport::default();
        if matches!(
            self.method(),
            super::UpdateMethod::BuiltIn(super::Update::None)
        ) {
            report.update = Some(UpdateReport::default());
            return Ok(report);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let result = self.populate_inner(parent, options, control, callbacks, &mut report);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result: Result<(), PopulateFailure> = {
            let _ = (parent, options, control, callbacks);
            Err(super::UpdateError::UnsupportedPlatform.into())
        };
        match result {
            Ok(()) => Ok(report),
            Err(source) => Err(PopulateError {
                report: Box::new(report),
                source,
            }),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn populate_inner(
        &self,
        parent: &Repository,
        options: &UpdateOptions,
        control: TransportControl<'_>,
        callbacks: &mut dyn workflow::TransferCallbacks,
        report: &mut PopulateReport,
    ) -> Result<(), PopulateFailure> {
        use std::io::Write;
        use std::os::unix::ffi::OsStrExt;

        use super::{Update, UpdateMethod};

        match self.method() {
            UpdateMethod::BuiltIn(Update::None) => {
                report.update = Some(UpdateReport::default());
                return Ok(());
            }
            UpdateMethod::BuiltIn(Update::Checkout) => {}
            _ => return Err(super::UpdateError::UnsupportedMethod.into()),
        }
        let fresh = parent.reopen().map_err(prepare)?;
        if !super::execute::same_layout(parent, &fresh)
            || self.expected != super::plan::update_values(fresh.config(), self.name())
        {
            return Err(super::UpdateError::Changed.into());
        }
        let parent = &fresh;
        let index = parent.read_index(options.limits.index).map_err(prepare)?;
        let mut entries = index
            .as_ref()
            .into_iter()
            .flat_map(|i| i.entries())
            .filter(|e| e.path == self.path());
        let entry = entries.next().ok_or(super::UpdateError::Changed)?;
        if entry.id != self.recorded()
            || entry.mode != crate::index::Mode::Gitlink
            || entry.stage != crate::index::Stage::Normal
            || entries.next().is_some()
        {
            return Err(super::UpdateError::Changed.into());
        }
        let worktree = parent
            .worktree()
            .ok_or(super::UpdateError::MissingCheckout)?;
        let child_path = worktree.join(std::ffi::OsStr::from_bytes(self.path()));
        if child_path
            .as_os_str()
            .as_bytes()
            .iter()
            .any(u8::is_ascii_control)
            || parent
                .common_dir()
                .as_os_str()
                .as_bytes()
                .iter()
                .any(u8::is_ascii_control)
            || (cfg!(target_os = "macos") && (!self.path().is_ascii() || !self.name().is_ascii()))
        {
            return Err(PopulateFailure::Occupied(child_path));
        }
        let populated = super::status::checkout_path(parent, self.path())
            .map_err(prepare)?
            .is_some();
        let environment = options
            .environment
            .clone()
            .with_current_dir(worktree)
            .with("GIT_PROTOCOL_FROM_USER", "0");
        if populated {
            let child = Repository::open_with_config(&child_path, parent.inherited_config())
                .map_err(prepare)?;
            if child.is_bare() || child.worktree() != Some(child_path.as_path()) {
                return Err(PopulateFailure::Occupied(child_path));
            }
            self.recorded()
                .require_format(child.object_format())
                .map_err(prepare)?;
            // Without an index nothing was ever checked out, as when an earlier population could
            // not fetch the recorded commit or a shallow child's tags.
            let initial = child
                .read_index(options.limits.index)
                .map_err(prepare)?
                .is_none();
            let environment =
                super::child_environment(&child, &environment).with_current_dir(&child_path);
            if !self.has_recorded(&child, options)? {
                let mut fetch = workflow::FetchOptions::new([
                    "+refs/heads/*:refs/remotes/origin/*",
                    "refs/tags/*:refs/tags/*",
                ]);
                if let Some(limits) = options.fetch_limits {
                    fetch = fetch.with_fetch_limits(limits);
                }
                report.fetched = Some(
                    workflow::fetch_controlled(
                        &child,
                        "origin",
                        &fetch,
                        &environment,
                        control,
                        callbacks,
                    )
                    .map_err(|e| PopulateFailure::Fetch(Box::new(e)))?,
                );
                let child = child.reopen().map_err(prepare)?;
                let limits = options.fetch_limits.unwrap_or_else(FetchLimits::trusted);
                report.fetched_by_id =
                    self.fetch_recorded(&child, options, limits, &environment, control, callbacks)?;
            } else if initial && self.shallow() {
                let refspecs = crate::remote::Remote::find(child.config(), b"origin")
                    .map_err(prepare)?
                    .map(|remote| remote.fetch_refspecs().specs().to_vec())
                    .unwrap_or_default();
                let mut fetch = workflow::FetchOptions::new(
                    refspecs.iter().map(|spec| spec.as_bytes().to_vec()),
                )
                .with_tag_following(true);
                if let Some(limits) = options.fetch_limits {
                    fetch = fetch.with_fetch_limits(limits);
                }
                report.fetched = Some(
                    workflow::fetch_controlled(
                        &child,
                        "origin",
                        &fetch,
                        &environment,
                        control,
                        callbacks,
                    )
                    .map_err(|e| PopulateFailure::Fetch(Box::new(e)))?,
                );
            }
            report.update =
                Some(self.checkout_initial(parent, options, control.cancel, initial, || {})?);
            return Ok(());
        }
        // Check both namespaces before transport or creating any repository data.
        check_empty_path(worktree, self.path())?;
        let modules = parent.common_dir().join("modules");
        check_storage(&modules, self.name())?;
        create_directories(worktree, self.path())?;
        let storage_parent = self.name().rsplitn(2, |b| *b == b'/').nth(1);
        ensure_directory(&modules)?;
        if let Some(prefix) = storage_parent {
            create_directories(&modules, prefix)?;
        }
        let destination = modules.join(std::ffi::OsStr::from_bytes(self.name()));
        let url = std::str::from_utf8(self.url()).map_err(|_| PopulateFailure::UrlEncoding)?;
        let mut clone = workflow::CloneOptions::default()
            .with_kind(crate::InitKind::Bare)
            .with_checkout(false)
            .with_depth(self.shallow().then_some(std::num::NonZeroU32::MIN));
        if let Some(limits) = options.fetch_limits {
            clone = clone.with_fetch_limits(limits);
        }
        let cloned = workflow::clone_controlled(
            url,
            &destination,
            &clone,
            parent.inherited_config(),
            &environment,
            control,
            callbacks,
        );
        // Without its tags the clone is still complete. Link it before failing, so that a retry
        // finds a populated child rather than an occupied path.
        let unfetched_tags = match cloned {
            Ok(cloned) => {
                report.cloned = Some(Box::new(cloned));
                None
            }
            Err(error @ workflow::CloneError::Tags { .. }) => Some(error),
            Err(error) => return Err(PopulateFailure::Clone(Box::new(error))),
        };
        let child = Repository::open_with_config(&destination, parent.inherited_config())
            .map_err(prepare)?;
        self.recorded()
            .require_format(child.object_format())
            .map_err(prepare)?;
        let mut edit = child.edit_config(1024 * 1024).map_err(prepare)?;
        edit.document_mut()
            .append("core", None, "bare", b"false")
            .map_err(prepare)?;
        edit.document_mut()
            .append("core", None, "worktree", child_path.as_os_str().as_bytes())
            .map_err(prepare)?;
        edit.commit().map_err(prepare)?;
        report.worktree_configured = true;
        let mut gitfile = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(child_path.join(".git"))?;
        // An opened gitfile can already be visible if writing later fails.
        report.gitfile_written = true;
        gitfile.write_all(b"gitdir: ")?;
        gitfile.write_all(destination.as_os_str().as_bytes())?;
        gitfile.write_all(b"\n")?;
        if let Some(error) = unfetched_tags {
            return Err(PopulateFailure::Clone(Box::new(error)));
        }
        // The linked child is complete before this fetch, so a retry can update it in place.
        let child = child.reopen().map_err(prepare)?;
        let environment =
            super::child_environment(&child, &environment).with_current_dir(&child_path);
        let limits = options.fetch_limits.unwrap_or_default();
        report.fetched_by_id =
            self.fetch_recorded(&child, options, limits, &environment, control, callbacks)?;
        report.update =
            Some(self.checkout_initial(parent, options, control.cancel, true, || {})?);
        Ok(())
    }

    /// Asks origin for the recorded commit by ID when its branches and tags did not bring it, and
    /// returns whether it did.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn fetch_recorded(
        &self,
        child: &Repository,
        options: &UpdateOptions,
        limits: FetchLimits,
        environment: &workflow::Environment,
        control: TransportControl<'_>,
        callbacks: &mut dyn workflow::TransferCallbacks,
    ) -> Result<bool, PopulateFailure> {
        if self.has_recorded(child, options)? {
            return Ok(false);
        }
        workflow::fetch_commit(
            child,
            "origin",
            self.recorded(),
            limits,
            environment,
            control,
            callbacks,
        )
        .map_err(|error| {
            if is_unavailable(&error, self.recorded()) {
                PopulateFailure::MissingCommit(self.recorded())
            } else {
                PopulateFailure::Fetch(Box::new(error))
            }
        })?;
        let child = child.reopen().map_err(prepare)?;
        if self.has_recorded(&child, options)? {
            Ok(true)
        } else {
            Err(PopulateFailure::MissingCommit(self.recorded()))
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn has_recorded(
        &self,
        child: &Repository,
        options: &UpdateOptions,
    ) -> Result<bool, PopulateFailure> {
        let objects = child.objects_with(options.limits.packs).map_err(prepare)?;
        match objects.read_commit_with(self.recorded(), options.limits.read) {
            Ok(_) => Ok(true),
            Err(crate::ReadCommitError::Missing(_)) => Ok(false),
            Err(error) => Err(prepare(error)),
        }
    }
}

/// Whether the remote refused `id` or does not have it. Other failures keep their own error.
///
/// A server only has words to refuse with; Git's say `not our ref`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_unavailable(error: &workflow::TransferError, id: crate::ObjectId) -> bool {
    use crate::fetch::{FetchError, FetchWorkflowError};

    let workflow::TransferError::Fetch(error) = error else {
        return false;
    };
    match &**error {
        FetchWorkflowError::Transfer(FetchError::Remote(message)) => {
            String::from_utf8_lossy(message).contains("not our ref")
        }
        FetchWorkflowError::Transfer(FetchError::Missing(missing)) => *missing == id,
        _ => false,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn prepare(error: impl Into<crate::Error>) -> PopulateFailure {
    PopulateFailure::Prepare(Box::new(error.into()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ensure_directory(path: &std::path::Path) -> Result<(), PopulateFailure> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(PopulateFailure::Occupied(path.to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(std::fs::create_dir(path)?)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_empty_path(root: &std::path::Path, path: &[u8]) -> Result<(), PopulateFailure> {
    use std::os::unix::ffi::OsStrExt;
    let mut current = root.to_owned();
    for component in path.split(|b| *b == b'/') {
        let native = std::ffi::OsStr::from_bytes(component);
        if current.exists() {
            for entry in std::fs::read_dir(&current)? {
                let name = entry?.file_name();
                if cfg!(target_os = "macos")
                    && name != native
                    && name.as_bytes().eq_ignore_ascii_case(component)
                {
                    return Err(PopulateFailure::Occupied(current.join(native)));
                }
            }
        }
        current.push(native);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(PopulateFailure::Occupied(current)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    if std::fs::read_dir(&current)?.next().is_some() {
        return Err(PopulateFailure::Occupied(current));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_storage(root: &std::path::Path, name: &[u8]) -> Result<(), PopulateFailure> {
    use std::os::unix::ffi::OsStrExt;
    // Existing storage is never adopted; prefixes must not themselves contain a repository.
    if cfg!(target_os = "macos") {
        let parent = root
            .parent()
            .ok_or_else(|| PopulateFailure::Occupied(root.to_owned()))?;
        for entry in std::fs::read_dir(parent)? {
            let name = entry?.file_name();
            if name.as_bytes() != b"modules" && name.as_bytes().eq_ignore_ascii_case(b"modules") {
                return Err(PopulateFailure::Occupied(root.to_owned()));
            }
        }
    }
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Err(PopulateFailure::Occupied(root.to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let mut current = root.to_owned();
    for component in name.split(|b| *b == b'/') {
        if current.join("HEAD").exists() || current.join("config").exists() {
            return Err(PopulateFailure::Occupied(current));
        }
        let native = std::ffi::OsStr::from_bytes(component);
        for entry in std::fs::read_dir(&current)? {
            let name = entry?.file_name();
            if cfg!(target_os = "macos")
                && name != native
                && name.as_bytes().eq_ignore_ascii_case(component)
            {
                return Err(PopulateFailure::Occupied(current.join(native)));
            }
        }
        current.push(native);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(PopulateFailure::Occupied(current)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Err(PopulateFailure::Occupied(current))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn create_directories(root: &std::path::Path, path: &[u8]) -> Result<(), PopulateFailure> {
    use std::os::unix::ffi::OsStrExt;
    let mut current = root.to_owned();
    for component in path.split(|b| *b == b'/') {
        current.push(std::ffi::OsStr::from_bytes(component));
        ensure_directory(&current)?;
    }
    Ok(())
}
