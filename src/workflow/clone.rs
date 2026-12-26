use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::InitKind;
use crate::clone::{BranchSelection, CloneHead, CloneReport, CloneRequest};
use crate::config::ConfigInputs;

/// Policy for [`clone_with`]. Defaults create a working tree and check out the remote's HEAD.
///
/// Resource limits use bounded defaults. Bare clones retain the core tracking layout (only the
/// selected branch is local), and skip checkout. See [`CloneRequest::prepare_tracking`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CloneOptions {
    /// Repository layout to create.
    pub kind: InitKind,

    /// Materialize the selected commit when creating a working tree.
    pub checkout: bool,

    /// Default branch or an explicitly selected full branch name.
    pub selection: BranchSelection,

    /// Download and validation bounds.
    pub fetch_limits: FetchLimits,

    /// Installation and reference publication bounds.
    pub update_limits: FetchUpdateLimits,

    /// Working tree and index bounds.
    pub checkout_limits: crate::checkout::Limits,

    /// Whether checkout converts files through the cloned repository's filters, and whether
    /// those may run filter programs. `None` writes raw blob bytes.
    ///
    /// The default, `Some(Commands::Run)`, converts as `git clone` does and runs the
    /// `filter.<name>.clean`, `smudge` and `process` commands configured in local, global or
    /// system configuration, chosen per path by the cloned repository's `.gitattributes`, such
    /// as Git LFS. Use `Some(Commands::Refuse)` to convert line endings without running programs.
    pub filter_commands: Option<crate::filter::Commands>,

    /// Explicit bounded child population after the superproject checkout. Default is no recursion.
    /// Child identity/environment/filter permission come from this policy, independently of the
    /// superproject options. Requires a working-tree clone with checkout enabled. Caller
    /// activation policy is honored; unlike Git's CLI, this never appends
    /// `submodule.active=.`.
    pub submodules: Option<crate::submodule::RecursionOptions>,

    /// Object filter for a partial clone, like `git clone --filter`; `None` clones every object.
    /// See [`Self::with_filter`].
    pub filter: Option<crate::fetch::ObjectFilter>,

    /// Commits of history to clone from the selected branch, like `git clone --depth`; `None`
    /// clones complete history. See [`Self::with_depth`].
    pub depth: Option<std::num::NonZeroU32>,
}

impl Default for CloneOptions {
    fn default() -> Self {
        Self {
            kind: InitKind::Worktree,
            checkout: true,
            selection: BranchSelection::Default,
            fetch_limits: FetchLimits::default(),
            update_limits: FetchUpdateLimits::default(),
            checkout_limits: crate::checkout::Limits::default(),
            filter_commands: Some(crate::filter::Commands::Run),
            submodules: None,
            filter: None,
            depth: None,
        }
    }
}

impl CloneOptions {
    /// Sets repository layout.
    #[must_use]
    pub fn with_kind(mut self, kind: InitKind) -> Self {
        self.kind = kind;
        self
    }

    /// Sets whether to materialize the selected commit.
    #[must_use]
    pub fn with_checkout(mut self, checkout: bool) -> Self {
        self.checkout = checkout;
        self
    }

    /// Sets [`Self::filter_commands`].
    #[must_use]
    pub fn with_filter_commands(
        mut self,
        filter_commands: Option<crate::filter::Commands>,
    ) -> Self {
        self.filter_commands = filter_commands;
        self
    }

    /// Selects explicit bounded submodule population after checkout, or disables recursion.
    #[must_use]
    pub fn with_submodules(
        mut self,
        submodules: Option<crate::submodule::RecursionOptions>,
    ) -> Self {
        self.submodules = submodules;
        self
    }

    /// Makes a partial clone that leaves out the objects `filter` matches, like
    /// `git clone --filter`.
    ///
    /// The clone records `origin` as a promisor remote; see [`CloneRequest::with_filter`] for the
    /// configuration and `.promisor` markers it writes. [`CloneOutcome::filter_applied`] reports
    /// whether the server applied the filter. Local paths and `file://` URLs are read directly
    /// and send every object, so the filter never applies to them. Git ignores `--filter` for a
    /// local path too, but applies it to a `file://` URL.
    ///
    /// Object reads never fetch. When a checkout is requested, [`clone_with`] therefore takes an
    /// explicit extra step before checking out: it lists the blobs the selected commit's tree
    /// needs that the clone lacks, and fetches them in one batch with [`fetch_promised`], into a
    /// second promisor pack. Git fetches the same blobs during its checkout.
    /// [`CloneOutcome::promised`] reports that fetch. Bare and no-checkout clones fetch nothing
    /// more. Afterwards every library read, including a later checkout, still treats a promised
    /// object as absent; call [`fetch_promised`] for the objects an operation needs.
    ///
    /// # Examples
    ///
    /// ```
    /// use girt::fetch::ObjectFilter;
    /// use girt::workflow::CloneOptions;
    ///
    /// // Commits and trees now; only the checked-out files' contents later.
    /// let blobless = CloneOptions::default().with_filter(ObjectFilter::BlobNone);
    /// # let _ = blobless;
    /// ```
    ///
    /// [`fetch_promised`]: super::fetch_promised
    #[must_use]
    pub fn with_filter(mut self, filter: crate::fetch::ObjectFilter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Limits history to `depth` commits from the selected branch, like `git clone --depth`.
    ///
    /// The clone and its later fetches track only that branch, as [`CloneRequest::with_depth`]
    /// describes. Tags that point into the cloned commits are then followed, which can take a
    /// second request; [`CloneOutcome::followed_tags`] lists them. `None` (the default) clones
    /// complete history.
    ///
    /// Local paths and `file://` URLs are read directly, which supports only a depth of one, from
    /// a source that isn't shallow. Git ignores a depth for a local path, and applies it to a
    /// `file://` URL.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroU32;
    ///
    /// use girt::workflow::CloneOptions;
    ///
    /// let latest_only = CloneOptions::default().with_depth(NonZeroU32::new(1));
    /// # let _ = latest_only;
    /// ```
    #[must_use]
    pub fn with_depth(mut self, depth: Option<std::num::NonZeroU32>) -> Self {
        self.depth = depth;
        self
    }

    /// Sets branch selection.
    #[must_use]
    pub fn with_selection(mut self, selection: BranchSelection) -> Self {
        self.selection = selection;
        self
    }

    /// Sets download and validation bounds.
    #[must_use]
    pub fn with_fetch_limits(mut self, fetch_limits: FetchLimits) -> Self {
        self.fetch_limits = fetch_limits;
        self
    }

    /// Sets publication bounds.
    #[must_use]
    pub fn with_update_limits(mut self, update_limits: FetchUpdateLimits) -> Self {
        self.update_limits = update_limits;
        self
    }

    /// Sets checkout bounds.
    #[must_use]
    pub fn with_checkout_limits(mut self, checkout_limits: crate::checkout::Limits) -> Self {
        self.checkout_limits = checkout_limits;
        self
    }
}

/// A completed clone and its optional checkout. HEAD is published before checkout starts.
#[derive(Debug)]
#[non_exhaustive]
pub struct CloneOutcome {
    /// Core installation, configuration and HEAD publication report, including the repository.
    pub clone: CloneReport,

    /// Completed checkout; absent for bare, no-checkout or unborn remote HEAD.
    pub checkout: Option<crate::checkout::Report>,

    /// Completed recursive child population when explicitly requested.
    pub submodules: Option<crate::submodule::RecursiveReport>,

    /// The server applied [`CloneOptions::filter`], so the clone is missing promised objects.
    /// `false` without a filter, for local sources, and when the server doesn't support filters;
    /// Git warns "filtering not recognized by server, ignoring" there.
    pub filter_applied: bool,

    /// Blobs fetched for checkout after a filtered clone; see [`CloneOptions::with_filter`].
    /// `None` when no filter was set or no checkout ran.
    pub promised: Option<super::PromisorFetch>,

    /// Tags followed after a clone with [`CloneOptions::with_depth`]. A full clone fetches every
    /// tag with its branches, as [`CloneOutcome::clone`] reports.
    pub followed_tags: Vec<super::FetchedRef>,
}

/// Clone failure, preserving core publication and checkout effects for recovery.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CloneError {
    /// Configured fetch integrity policy refused the pack before creating the destination.
    #[error("clone integrity policy")]
    Integrity(#[source] Box<crate::fsck::TransferError>),
    /// Recursive population requires a checked-out worktree; nothing was created.
    #[error("recursive clone requires a working tree with checkout enabled")]
    SubmoduleLayout,
    /// The superproject clone/checkout completed; recursive children may have partial effects.
    #[error("superproject clone completed but submodule population failed")]
    Submodules {
        /// Completed superproject clone and checkout.
        report: Box<CloneOutcome>,
        /// Completed children and nested failure effects.
        #[source]
        source: Box<crate::submodule::RecursiveError>,
    },
    /// Checkout was requested on a platform outside Linux/macOS; nothing was created.
    #[error("clone checkout requires Linux/macOS; select no-checkout or bare mode")]
    UnsupportedCheckout,
    /// Git-default configuration inputs could not be selected; nothing was created.
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    /// Configuration could not be resolved; nothing was created.
    #[error(transparent)]
    Resolve(#[from] Box<crate::config::ResolveError>),
    /// Configuration, path or endpoint resolution failed before destination creation.
    #[error(transparent)]
    Transfer(#[from] TransferError),
    /// Invalid destination or core clone policy; nothing was created.
    #[error(transparent)]
    Prepare(#[from] crate::clone::CloneFailure),
    /// Download or validation failed; the destination is absent.
    #[error(transparent)]
    Receive(#[from] crate::clone::CloneTransferError),
    /// Core installation failed; inspect its report before removing residual files.
    #[error(transparent)]
    Finish(#[from] Box<crate::clone::CloneError>),
    /// The clone completed, but opening it or reading its selected commit failed.
    #[error("clone completed but reopening or reading the selected commit failed")]
    Read {
        /// Completed clone, with HEAD and tracking configuration already published.
        report: Box<CloneReport>,

        /// Read failure.
        #[source]
        source: crate::Error,
    },
    /// The clone completed; checkout may have changed files or published the index.
    #[error("clone completed but checkout failed; inspect the checkout report before recovery")]
    Checkout {
        /// Completed clone. HEAD remains on the selected branch/commit.
        report: Box<CloneReport>,

        /// Checkout effects and failure stage. No automatic rollback or deletion occurs.
        #[source]
        source: Box<crate::checkout::Failure>,
    },
    /// A clone with a depth completed, but fetching the tags on its commits failed. No files were
    /// checked out.
    #[error("clone completed but fetching its tags failed")]
    Tags {
        /// Completed clone, with HEAD and tracking configuration already published.
        report: Box<CloneReport>,

        /// Fetch failure.
        #[source]
        source: Box<TransferError>,
    },
    /// A filtered clone completed, but fetching the blobs its checkout needs failed. No files
    /// were checked out; packs fetched before the failure stay installed.
    #[error("clone completed but fetching the files to check out failed")]
    FetchPromised {
        /// Completed clone, with HEAD and promisor configuration already published.
        report: Box<CloneReport>,

        /// Fetch failure.
        #[source]
        source: Box<TransferError>,
    },
}

/// Clones a URL into a new working tree and checks out its default branch.
///
/// Uses [`clone_with`] with default options, Git-default configuration, the process environment
/// and [`NoCallbacks`]. Local relative sources and destinations resolve against the current
/// directory. Local path arguments become absolute without resolving symlinks; file URLs and
/// rewritten aliases retain their spelling for subsequent fetches. URL rewrites, protocol policy,
/// credentials and proxies follow [`fetch`]. Checkout runs configured filter programs as
/// `git clone` does; use [`clone_with`] and [`CloneOptions::with_filter_commands`] to refuse them.
///
/// # Errors
///
/// See [`clone_with`] for exclusive ownership, partial effects and recovery requirements.
///
/// # Examples
///
/// ```
/// # if !cfg!(any(target_os = "linux", target_os = "macos")) { return Ok(()); }
/// # let (directory, upstream, _, _, _) = include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/remote.rs"));
/// let destination = directory.path().join("copy");
/// let outcome = girt::workflow::clone(upstream.git_dir().to_str().unwrap(), &destination)?;
/// assert!(outcome.checkout.unwrap().index_published);
/// assert!(outcome.clone.repository.is_some());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn clone(url: &str, destination: impl AsRef<Path>) -> Result<CloneOutcome, CloneError> {
    let environment = Environment::from_process();
    let inputs = ConfigInputs::git_default(&environment)?;
    clone_with(
        url,
        destination,
        &CloneOptions::default(),
        &inputs,
        &environment,
        &mut NoCallbacks,
    )
}

/// Clones with explicit configuration inputs, environment, callbacks and resource policy.
///
/// Composes [`CloneRequest`],
/// [`RemoteConfig`](crate::remote::RemoteConfig) and [`Repository::checkout_tree_with`].
/// Configuration is resolved before transfer; no repository is discovered in the current directory.
/// The supplied URL is used even when inherited configuration defines `origin`. Non-local URLs are
/// stored as supplied (use a credential-free URL). Unrewritten relative local path arguments
/// become absolute with [`crate::remote::ParsedUrl::canonicalize_local`], without resolving
/// symlinks. Absolute paths retain their spelling, including native Windows verbatim prefixes.
///
/// The destination must be absent, including empty directories and dangling symlinks, and its
/// parent must exist. The caller must exclusively own the destination path, ancestors, metadata
/// and working tree throughout the call, excluding replacement, other writers and GC. This is
/// not an untrusted-path security boundary. Finish reserves the root exclusively. Objects, refs,
/// origin and branch tracking config, then HEAD are published by the core clone; checkout then
/// writes files and publishes the index. These phases are not one atomic transaction.
///
/// Checkout inherits [`crate::checkout`]'s Linux/macOS scope, native modes and refusals. With
/// default options it converts files as `git clone` does, which includes **running filter
/// programs**: the `filter.<name>.clean`, `smudge` and `process` commands in local, global or
/// system configuration, chosen for each path by the cloned repository's `.gitattributes` (Git
/// LFS installs one). When cloning content you do not trust, pass
/// [`CloneOptions::with_filter_commands`] with `Some(Commands::Refuse)` to convert without running
/// programs, or `None` to write literal blob bytes; see [`CloneOptions::filter_commands`]. Other
/// platforms refuse before transfer when checkout is requested; use [`CloneOptions::with_checkout`]
/// with `false`, or bare mode. Unborn or unavailable HEAD skips checkout; a detached remote HEAD
/// stays detached. A symbolic HEAD naming a missing branch in a nonempty remote is refused by the
/// core planner. No hardlinks or automatic rollback is provided.
/// HTTP/SSH runtime constraints match [`fetch`]. This call never stops early; [`clone_controlled`]
/// takes a cancellation flag and deadline.
/// Recursive child population is opt-in through [`CloneOptions::with_submodules`].
///
/// # Errors
///
/// Resolution/download errors leave no destination. Finish errors carry the core partial report.
/// Checkout errors preserve the completed clone and checkout failure report: HEAD may already be
/// published and files may be partially written. Inspect those reports and disk state under
/// exclusive ownership before retrying checkout or deleting a disposable destination. Never delete
/// a path merely because preparation reported a collision.
pub fn clone_with(
    url: &str,
    destination: impl AsRef<Path>,
    options: &CloneOptions,
    inputs: &ConfigInputs,
    environment: &Environment,
    callbacks: &mut dyn TransferCallbacks,
) -> Result<CloneOutcome, CloneError> {
    let cancel = AtomicBool::new(false);
    clone_controlled(
        url,
        destination,
        options,
        inputs,
        environment,
        TransportControl::new(&cancel),
        callbacks,
    )
}

/// Clones like [`clone_with`], with caller-selected cancellation and deadline.
///
/// `control` covers the whole call: the transfer, checkout, files a partial clone fetches for it,
/// and submodules. The deadline applies to transfers; checkout notices only cancellation. See
/// [Cancellation and deadlines](super#cancellation-and-deadlines) for what else can't be
/// interrupted. Resource limits come from [`CloneOptions`].
///
/// # Errors
///
/// Returns [`clone_with`]'s errors. An interruption before the destination is created is
/// [`CloneError::Transfer`] or [`CloneError::Receive`]. A later one is the error of the phase it
/// stopped, whose report says what was completed; the destination is left in place.
pub fn clone_controlled(
    url: &str,
    destination: impl AsRef<Path>,
    options: &CloneOptions,
    inputs: &ConfigInputs,
    environment: &Environment,
    control: TransportControl<'_>,
    callbacks: &mut dyn TransferCallbacks,
) -> Result<CloneOutcome, CloneError> {
    control::check(control)?;
    if options.submodules.is_some() && (!options.checkout || matches!(options.kind, InitKind::Bare))
    {
        return Err(CloneError::SubmoduleLayout);
    }
    if options.checkout
        && matches!(options.kind, InitKind::Worktree)
        && !cfg!(any(target_os = "linux", target_os = "macos"))
    {
        return Err(CloneError::UnsupportedCheckout);
    }
    let base = match environment.current_dir() {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(TransferError::local)?,
    };
    let destination = base.join(destination);
    let config = crate::Config::resolve(inputs).map_err(Box::new)?;
    let remote = super::remote_for_url(url)?;
    let (mut endpoint, resolved) = configured_endpoint(
        &config,
        &remote,
        "origin",
        Direction::Fetch,
        super::LocalPaths {
            base: &base,
            git_dir: None,
        },
        environment,
        control,
        &*callbacks,
    )?;
    let stored_url = if resolved.bytes() != url.as_bytes() || Path::new(url).is_absolute() {
        url.as_bytes().to_vec()
    } else {
        crate::remote::ParsedUrl::parse(url.as_bytes())
            .and_then(|parsed| parsed.canonicalize_local(&base))
            .map_err(TransferError::local)?
    };
    let request = || {
        CloneRequest::prepare_tracking(
            &destination,
            options.kind,
            &stored_url,
            options.selection.clone(),
            Reflog::Preserve,
        )
        .map(|request| match &options.filter {
            Some(filter) => request.with_filter(filter.clone()),
            None => request,
        })
        .map(|request| request.with_depth(options.depth))
    };
    // Check collisions before connecting, including in the HTTP retry path.
    let prepared = request()?;
    let cancel = control.cancel;
    let ready = match &mut endpoint {
        Endpoint::Bundle(path) => {
            let bytes = super::bundle::read(path, options.fetch_limits)?;
            let bundle = crate::bundle::Bundle::parse(&bytes).map_err(TransferError::from)?;
            let branch = super::bundle::default_branch(&bundle, &config);
            Ok(prepared
                .receive_bundle(
                    &bundle.with_head_branch(branch),
                    options.fetch_limits,
                    cancel,
                )
                .map_err(TransferError::from)?)
        }
        Endpoint::Custom(custom) => {
            let connection = custom.connect(crate::transport::Service::UploadPack)?;
            let mut connection = Controlled::new(connection, control);
            let download = prepared.receive_connection(
                &mut connection,
                custom.protocol,
                options.fetch_limits,
                cancel,
                |message| callbacks.remote_message(message),
            );
            // A service that fails after a good response says nothing about it, but its failure
            // explains a broken or invalid one.
            let finished = connection.finish(download.is_ok());
            let validated = download.and_then(|download| {
                download.validate_with_progress(
                    cancel,
                    |_| ControlFlow::Continue(()),
                    |event| callbacks.validation_progress(event),
                )
            });
            if let (Err(crate::clone::CloneTransferError::Transfer(cause)), Err(error)) =
                (&validated, finished)
                && super::is_stream_failure(cause)
            {
                return Err(TransferError::from(error).into());
            }
            validated
        }
        Endpoint::Local(path) => {
            let callbacks = std::cell::RefCell::new(&mut *callbacks);
            prepared.receive_local_with_progress(
                path.as_path(),
                options.fetch_limits,
                control,
                crate::fetch::LocalFetchObserver::default()
                    .with_messages(&mut |message| {
                        callbacks.borrow_mut().remote_message(message);
                        ControlFlow::Continue(())
                    })
                    .with_construction(&mut |event| callbacks.borrow_mut().fetch_progress(event))
                    .with_validation(&mut |event| {
                        callbacks.borrow_mut().validation_progress(event)
                    }),
            )
        }
        #[cfg(feature = "http")]
        Endpoint::Http(http) => {
            let runtime = runtime()?;
            let mut remote = http.remote(None)?;
            let mut download = runtime.block_on(prepared.receive_http_with_progress(
                &remote,
                options.fetch_limits,
                control,
                |message| callbacks.remote_message(message),
            ));
            http.settle_proxy(
                control,
                match &download {
                    Ok(_) => Ok(()),
                    Err(crate::clone::CloneTransferError::Transfer(error)) => {
                        Err(super::status_of(error))
                    }
                    Err(_) => Err(None),
                },
            );
            if matches!(
                &download,
                Err(crate::clone::CloneTransferError::Transfer(
                    crate::fetch::FetchError::Http(crate::transport::http::HttpError::Status(401))
                ))
            ) {
                let session = http.credentials(control, callbacks)?;
                remote = http.remote(Some(session))?;
                download = runtime.block_on(request()?.receive_http_with_progress(
                    &remote,
                    options.fetch_limits,
                    control,
                    |message| callbacks.remote_message(message),
                ));
            }
            http.connected = Some((remote, runtime));
            download.and_then(|download| {
                download.validate_with_progress(
                    cancel,
                    |_| ControlFlow::Continue(()),
                    |event| callbacks.validation_progress(event),
                )
            })
        }
        #[cfg(all(feature = "ssh", any(target_os = "macos", target_os = "linux")))]
        Endpoint::Ssh(ssh) => {
            let callbacks = std::cell::RefCell::new(&mut *callbacks);
            runtime()?
                .block_on(prepared.receive_ssh_with_progress(
                    ssh,
                    options.fetch_limits,
                    control,
                    |message| callbacks.borrow_mut().transport_message(message),
                    |message| callbacks.borrow_mut().remote_message(message),
                ))
                .and_then(|download| {
                    download.validate_with_progress(
                        cancel,
                        |_| ControlFlow::Continue(()),
                        |event| callbacks.borrow_mut().validation_progress(event),
                    )
                })
        }
    }?;
    let filter_applied = ready.received().filter_applied();
    let advertisement = options
        .depth
        .map(|_| ready.received().advertisement().clone());
    let integrity = ready
        .received()
        .enforce_fsck(&config, crate::fsck::Scope::Fetch, &base, cancel)
        .map_err(|error| CloneError::Integrity(Box::new(error)))?;
    control::check(control)?;
    let mut report = ready
        .finish(options.update_limits, cancel)
        .map_err(|error| CloneError::Finish(Box::new(error)))?;
    if let Some(fetch) = &mut report.fetch {
        fetch.integrity = integrity;
    }
    let mut followed_tags = Vec::new();
    match Repository::open_with_config(&report.destination, inputs) {
        Ok(repository) => {
            if let Some(advertisement) = advertisement {
                let fetch = FetchOptions::new([b""; 0])
                    .with_fetch_limits(options.fetch_limits)
                    .with_update_limits(options.update_limits);
                match repository.follow_tags(
                    &mut endpoint,
                    "origin",
                    &fetch,
                    &advertisement,
                    control,
                    callbacks,
                ) {
                    Ok(tags) => followed_tags = tags,
                    Err(source) => {
                        return Err(CloneError::Tags {
                            report: Box::new(report),
                            source: Box::new(source),
                        });
                    }
                }
            }
            report.repository = Some(repository);
        }
        Err(source) => {
            return Err(CloneError::Read {
                report: Box::new(report),
                source: source.into(),
            });
        }
    }
    let promised = match fetch_checkout_blobs(&report, options, environment, control, callbacks) {
        Ok(promised) => promised,
        Err(PrefetchError::Read(source)) => {
            return Err(CloneError::Read {
                report: Box::new(report),
                source,
            });
        }
        Err(PrefetchError::Fetch(source)) => {
            return Err(CloneError::FetchPromised {
                report: Box::new(report),
                source: Box::new(source),
            });
        }
    };
    let checkout = checkout(&report, options, environment, cancel, callbacks);
    match checkout {
        Ok(checkout) => {
            let mut outcome = CloneOutcome {
                clone: report,
                checkout,
                submodules: None,
                filter_applied,
                promised,
                followed_tags,
            };
            if let Some(policy) = &options.submodules {
                // An unborn remote has no checked-out index or submodules to traverse.
                if outcome.checkout.is_some() {
                    let repository = outcome
                        .clone
                        .repository
                        .as_ref()
                        .ok_or(CloneError::SubmoduleLayout)?;
                    match crate::submodule::populate_recursive_controlled(
                        repository,
                        &stored_url,
                        policy,
                        control,
                        callbacks,
                    ) {
                        Ok(report) => outcome.submodules = Some(report),
                        Err(source) => {
                            return Err(CloneError::Submodules {
                                report: Box::new(outcome),
                                source: Box::new(source),
                            });
                        }
                    }
                }
            }
            Ok(outcome)
        }
        Err(CheckoutError::Read(source)) => Err(CloneError::Read {
            report: Box::new(report),
            source,
        }),
        Err(CheckoutError::Checkout(source)) => Err(CloneError::Checkout {
            report: Box::new(report),
            source: Box::new(source),
        }),
    }
}

enum CheckoutError {
    Read(crate::Error),
    Checkout(crate::checkout::Failure),
}

enum PrefetchError {
    Read(crate::Error),
    Fetch(TransferError),
}

/// The commit a checkout of this clone would materialize, if any.
fn checkout_commit(report: &CloneReport, options: &CloneOptions) -> Option<crate::ObjectId> {
    if !options.checkout || matches!(options.kind, InitKind::Bare) {
        return None;
    }
    match report.head {
        CloneHead::Branch { id, .. } | CloneHead::Detached(id) => Some(id),
        _ => None,
    }
}

/// Fetches, in explicit batches, the trees and blobs a filtered clone's checkout reads but lacks.
///
/// Missing trees are fetched first, a level at a time, because a blob list needs them; with a
/// `blob:none` filter there are none, and the blobs go in one batch. Gitlinks name commits in
/// other repositories and are skipped.
fn fetch_checkout_blobs(
    report: &CloneReport,
    options: &CloneOptions,
    environment: &Environment,
    control: TransportControl<'_>,
    callbacks: &mut dyn TransferCallbacks,
) -> Result<Option<super::PromisorFetch>, PrefetchError> {
    if options.filter.is_none() {
        return Ok(None);
    }
    let Some(commit) = checkout_commit(report, options) else {
        return Ok(None);
    };
    let repository = report
        .repository
        .as_ref()
        .ok_or_else(|| read(std::io::Error::other("completed clone has no repository")))?;
    let mut fetched = super::PromisorFetch::default();
    fn read(error: impl Into<crate::Error>) -> PrefetchError {
        PrefetchError::Read(error.into())
    }
    let root = repository
        .objects()
        .map_err(read)?
        .read_commit(commit)
        .map_err(read)?
        .tree();
    let mut trees = vec![root];
    let mut blobs = Vec::new();
    while !trees.is_empty() {
        let objects = repository.objects().map_err(read)?;
        let mut missing = Vec::new();
        for &id in &trees {
            if !objects.contains(id).map_err(read)? {
                missing.push(id);
            }
        }
        if !missing.is_empty() {
            let report = super::fetch_promised_controlled(
                repository,
                &missing,
                options.fetch_limits,
                environment,
                control,
                callbacks,
            )
            .map_err(PrefetchError::Fetch)?;
            fetched.fetched.extend(report.fetched);
            continue;
        }
        let mut next = Vec::new();
        for id in trees.drain(..) {
            let tree = objects.read_tree(id).map_err(read)?;
            for entry in tree.entries() {
                match entry.mode {
                    crate::EntryMode::Tree => next.push(entry.id),
                    crate::EntryMode::Gitlink => {}
                    _ => {
                        if !objects.contains(entry.id).map_err(read)? {
                            blobs.push(entry.id);
                        }
                    }
                }
            }
        }
        trees = next;
    }
    if !blobs.is_empty() {
        let report = super::fetch_promised_controlled(
            repository,
            &blobs,
            options.fetch_limits,
            environment,
            control,
            callbacks,
        )
        .map_err(PrefetchError::Fetch)?;
        fetched.fetched.extend(report.fetched);
        fetched.already_present.extend(report.already_present);
    }
    Ok(Some(fetched))
}

fn checkout(
    report: &CloneReport,
    options: &CloneOptions,
    environment: &Environment,
    cancel: &AtomicBool,
    callbacks: &mut dyn TransferCallbacks,
) -> Result<Option<crate::checkout::Report>, CheckoutError> {
    if !options.checkout || matches!(options.kind, InitKind::Bare) {
        return Ok(None);
    }
    let id = match report.head {
        CloneHead::Branch { id, .. } | CloneHead::Detached(id) => id,
        _ => return Ok(None),
    };
    let tree = (|| -> crate::Result<_> {
        let repository = report
            .repository
            .as_ref()
            .ok_or_else(|| std::io::Error::other("completed clone has no repository"))?;
        let tree = repository.objects()?.read_commit(id)?.tree();
        Ok((repository, tree))
    })()
    .map_err(CheckoutError::Read)?;
    let (repository, tree) = tree;
    let Some(commands) = options.filter_commands else {
        return repository
            .checkout_tree_with_progress(
                None,
                Some(tree),
                options.checkout_limits,
                cancel,
                |done, total| callbacks.checkout_progress(done, total),
            )
            .map(Some)
            .map_err(CheckoutError::Checkout);
    };
    let pipelines = (|| -> crate::Result<_> {
        let baseline = repository.filters(environment, commands)?;
        let target = repository.filters_for_checkout(environment, tree, commands)?;
        Ok((baseline, target))
    })();
    let (mut baseline, mut target) = pipelines.map_err(CheckoutError::Read)?;
    repository
        .checkout_filtered_with_progress(
            None,
            Some(tree),
            &mut baseline,
            &mut target,
            options.checkout_limits,
            cancel,
            &mut |done, total| callbacks.checkout_progress(done, total),
        )
        .map(Some)
        .map_err(CheckoutError::Checkout)
}
