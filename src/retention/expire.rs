#[cfg(unix)]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(unix)]
use tempfile::NamedTempFile;

use super::{MaintenanceIsolation, ReflogSource, RetentionError, RetentionPolicy};
#[cfg(unix)]
use super::{MaintenanceProgress, RetentionPlan};
use crate::Repository;
#[cfg(unix)]
use crate::refs::ImportedRecord;
#[cfg(unix)]
use crate::refs::reftable::{ExpireStackError, RecordName, Snapshot, expire_logs};
use crate::refs::{Backend, ReferenceError};

/// Histories whose expiry rewrite was durably published.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ExpireReport {
    /// Known published histories, in source order.
    pub changed: Vec<ReflogSource>,
    /// Old unlisted reftable files whose cleanup failed after durable publication.
    pub retained_tables: Vec<PathBuf>,
}

/// Why expiry stopped.
///
/// Borrow boxed incomplete details with `as_ref()` so application diagnostics retain ownership
/// and the original source chain:
///
/// ```
/// use girt::retention::{ExpireCause, RetentionError};
/// let cause = ExpireCause::Incomplete(Box::new(RetentionError::Cancelled));
/// if let ExpireCause::Incomplete(detail) = &cause {
///     assert!(matches!(detail.as_ref(), RetentionError::Cancelled));
/// }
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ExpireCause {
    /// A pinned pack/index changed or a content read found damage before this mutation boundary.
    #[error(transparent)]
    PackChanged(Box<crate::ObjectReadError>),
    /// The caller could not exclude writers and dependent readers.
    #[error("maintenance isolation unavailable")]
    Isolation(#[source] io::Error),
    /// A bounded root or log observation was incomplete.
    /// The boxed detail keeps expiry failures compact on every supported platform.
    #[error("retention scan incomplete")]
    Incomplete(#[source] Box<RetentionError>),
    /// Stored history or the retention observation changed before publication.
    #[error("reflog generation changed")]
    Changed,
    /// The reference backend has no conditional expiry writer on this platform.
    #[error("reflog expiry is unsupported for this reference backend")]
    UnsupportedBackend,
    /// The platform has no verified directory synchronization for destructive expiry.
    #[error("durable reflog expiry is unsupported on this platform")]
    UnsupportedDurability,
    /// Cancellation was observed between publication steps.
    #[error("reflog expiry cancelled")]
    Cancelled,
    /// An artifact operation failed; inspect the partial report.
    #[error("reflog expiry I/O")]
    Io(#[source] io::Error),
    /// A conditional reftable stack publication or cleanup failed.
    #[error("reftable expiry")]
    Reference(#[source] Box<ReferenceError>),
}

/// Expiry failure with known publications and a possible uncertain replacement.
///
/// Inspect both `uncertain` (a files history) and `uncertain_stack` (a reftable list replacement).
/// A directory-sync failure can occur after a new history/list is visible. Preserve
/// `report.retained_tables` for obsolete tables left behind after durable publication. Re-read
/// actual history before relying on expired roots in any later deletion.
///
/// An isolation refusal occurs before scanning or mutation. Later failure classes can carry
/// completed effects, so inspect the report for every failure.
///
/// ```
/// use std::sync::atomic::AtomicBool;
///
/// use girt::retention::{ExpireCause, MaintenanceIsolation, RetentionPolicy};
/// use girt::{InitKind, ObjectFormat, Repository};
///
/// let directory = tempfile::tempdir()?;
/// let path = directory.path().join("r");
/// let repo = Repository::init(ObjectFormat::Sha1, path, InitKind::Bare)?;
///
/// struct Refuse;
/// impl MaintenanceIsolation for Refuse {
///     type Guard = ();
///     fn acquire(&mut self, _: &Repository) -> std::io::Result<()> {
///         Err(std::io::Error::new(
///             std::io::ErrorKind::WouldBlock,
///             "store is in use",
///         ))
///     }
/// }
///
/// let failure = repo
///     .expire_reflogs(
///         &mut Refuse,
///         &RetentionPolicy::default(),
///         &AtomicBool::new(false),
///     )
///     .unwrap_err();
///
/// assert!(matches!(failure.cause, ExpireCause::Isolation(_)));
/// assert!(failure.report.changed.is_empty());
/// assert!(failure.uncertain.is_none() && failure.uncertain_stack.is_none());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, thiserror::Error)]
#[error("reflog expiry failed")]
#[non_exhaustive]
pub struct ExpireFailure {
    /// Failure class.
    #[source]
    pub cause: ExpireCause,
    /// Histories whose replacement reported success.
    pub report: Box<ExpireReport>,
    /// History at a failed replacement boundary, if its effect is uncertain.
    pub uncertain: Option<ReflogSource>,
    /// Reftable stack whose replacement list may be visible at a failed boundary.
    pub uncertain_stack: Option<PathBuf>,
}

#[cfg(unix)]
struct PreparedLog {
    source: ReflogSource,
    path: PathBuf,
    original: Vec<u8>,
    retained: Vec<u8>,
}

#[cfg(unix)]
struct PreparedStack {
    snapshot: Snapshot,
    keys: BTreeSet<(RecordName, u64)>,
    sources: Vec<ReflogSource>,
}

impl Repository {
    /// Expires eligible reflog records under caller-owned isolation.
    ///
    /// The guard must exclude external Git and girt writers, readers depending on old history, and
    /// alternate-store dependents for the whole action. A complete bounded root observation returns
    /// an empty report without validating object history when no record predates either supplied
    /// cutoff. Otherwise a fresh complete retention plan classifies records using the policy's live
    /// and unreachable cutoffs. The operation prepares every changed files log's exact retained
    /// bytes or reftable stack's merged records, fingerprints the plan's inputs, and conditionally
    /// publishes each replacement. Files preserve the original bytes and order of retained records;
    /// empty histories remain empty files. Reftable preserves retained binary records and reference
    /// update indexes in a compacted replacement stack. Object storage is not pruned. On Unix,
    /// replacement files and containing directories are synchronized before a change is reported as
    /// durable, assuming a local filesystem that honors those calls. Other platforms refuse until
    /// the same publication contract is established. Separate later pruning acquires a fresh guard
    /// and plan; [`Self::collect_garbage`] shares the plan and advances its exact expiry outputs.
    ///
    /// Cancellation, I/O and interruption can leave a published prefix. An error from the
    /// replacement call names the uncertain history. Retry only after a fresh scan; do not reuse
    /// an older [`crate::retention::RetentionPlan`]. A directory synchronization error identifies
    /// the uncertain history or stack after replacement; callers must inspect it before relying
    /// on expired roots.
    ///
    /// # Errors
    ///
    /// Isolation refusal, unsupported backend, incomplete or changed input, cancellation and I/O
    /// return the known published prefix and any uncertain replacement.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::atomic::AtomicBool;
    ///
    /// use girt::refs::{Dereference, Expected, RefEdit, RefName, Reflog, Target};
    /// use girt::retention::{MaintenanceIsolation, ReflogExpiryPolicy, RetentionPolicy};
    /// use girt::{InitKind, ObjectFormat, Repository, Signature};
    ///
    /// # if cfg!(not(unix)) { return Ok(()); }
    /// let directory = tempfile::tempdir()?;
    /// let path = directory.path().join("r");
    /// let repo = Repository::init(ObjectFormat::Sha1, path, InitKind::Bare)?;
    ///
    /// // This private fixture has no external writer, dependent reader or alternate-store user.
    /// struct PrivateFixture;
    /// impl MaintenanceIsolation for PrivateFixture {
    ///     type Guard = ();
    ///     fn acquire(&mut self, _: &Repository) -> std::io::Result<()> {
    ///         Ok(())
    ///     }
    /// }
    ///
    /// let first = repo.loose_objects().write_blob(b"older")?;
    /// let second = repo.loose_objects().write_blob(b"newer")?;
    ///
    /// let refs = repo.references()?;
    /// let name = RefName::new("refs/tags/result")?;
    ///
    /// for (seconds, id, expected) in [
    ///     (100, first, Expected::Absent),
    ///     (200, second, Expected::Value(Target::Direct(first))),
    /// ] {
    ///     let committer = Signature {
    ///         name: b"Writer".to_vec(),
    ///         email: b"w@example.com".to_vec(),
    ///         seconds,
    ///         offset: girt::ZoneOffset::UTC,
    ///     };
    ///     refs.transaction(&[RefEdit::new(
    ///         name.clone(),
    ///         Some(Target::Direct(id)),
    ///         expected,
    ///         Reflog::Append {
    ///             committer,
    ///             message: b"advance result".to_vec(),
    ///         },
    ///     )
    ///     .with_dereference(Dereference::Stored)])?;
    /// }
    ///
    /// assert_eq!(refs.reflog(&name)?.unwrap().len(), 2);
    /// let policy =
    ///     RetentionPolicy::default().with_reflog_expiry(ReflogExpiryPolicy::ClassifiedCutoffs {
    ///         live_before: Some(150),
    ///         disconnected_before: Some(150),
    ///     });
    /// let report = repo.expire_reflogs(&mut PrivateFixture, &policy, &AtomicBool::new(false))?;
    /// assert_eq!(report.changed.len(), 1);
    ///
    /// let remaining = refs.reflog(&name)?.unwrap();
    /// assert_eq!(remaining.len(), 1);
    /// assert_eq!(remaining[0].committer.seconds, 200);
    /// assert_eq!(refs.read(&name)?, Some(Target::Direct(second)));
    /// assert_eq!(repo.loose_objects().read_blob(first, 1024)?, b"older"); // No object pruning.
    ///
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn expire_reflogs<I: MaintenanceIsolation>(
        &self,
        isolation: &mut I,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
    ) -> Result<ExpireReport, ExpireFailure> {
        let _guard = isolation
            .acquire(self)
            .map_err(|error| failed(ExpireCause::Isolation(error), ExpireReport::default()))?;
        self.expire_reflogs_exclusive(policy, cancel)
    }

    #[cfg(unix)]
    pub(super) fn expire_reflogs_exclusive(
        &self,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
    ) -> Result<ExpireReport, ExpireFailure> {
        if self.reference_backend() == Backend::Reftable {
            return self.expire_reftable_logs(policy, cancel);
        }
        self.expire_reflogs_at(
            policy,
            cancel,
            || {},
            || {},
            |temp, path| temp.persist(path).map(|_| ()).map_err(|error| error.error),
            |parent| File::open(parent).and_then(|directory| directory.sync_all()),
        )
    }

    #[cfg(unix)]
    fn expire_reftable_logs(
        &self,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
    ) -> Result<ExpireReport, ExpireFailure> {
        self.expire_reftable_logs_planned(policy, cancel, None)
    }

    #[cfg(unix)]
    fn expire_reftable_logs_planned(
        &self,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
        session: Option<&mut super::inputs::Session>,
    ) -> Result<ExpireReport, ExpireFailure> {
        let mut report = ExpireReport::default();
        check(cancel, &report)?;
        let current = Repository::open(self.git_dir()).map_err(|error| {
            failed(
                ExpireCause::Incomplete(Box::new(RetentionError::read(error))),
                report.clone(),
            )
        })?;
        if current.object_dir() != self.object_dir()
            || current.object_format() != self.object_format()
            || current.reference_backend() != Backend::Reftable
        {
            return Err(failed(ExpireCause::Changed, report));
        }
        if session.is_none() && no_expiry_possible(&current, policy, cancel)? {
            return Ok(report);
        }
        let mut owned = if session.is_none() {
            Some(
                super::inputs::Session::new(&current, policy, cancel).map_err(|reason| {
                    failed(
                        if cancel.load(Ordering::Relaxed) {
                            ExpireCause::Cancelled
                        } else {
                            ExpireCause::Incomplete(Box::new(reason))
                        },
                        report.clone(),
                    )
                })?,
            )
        } else {
            None
        };
        let session = session.or(owned.as_mut()).expect("retention session");
        let first = &session.plan;
        let prepared = prepare_reftable(first, policy, cancel)
            .map_err(|cause| failed(cause, report.clone()))?;
        let refreshed = Repository::open(self.git_dir()).map_err(|error| {
            failed(
                ExpireCause::Incomplete(Box::new(RetentionError::read(error))),
                report.clone(),
            )
        })?;
        if refreshed.object_dir() != current.object_dir()
            || refreshed.object_format() != current.object_format()
            || refreshed.reference_backend() != Backend::Reftable
            || !refreshed
                .shallow_roots()
                .iter()
                .eq(current.shallow_roots().iter())
        {
            return Err(failed(ExpireCause::Changed, report));
        }
        session
            .plan
            .check_packs_unchanged(cancel)
            .map_err(|error| failed(ExpireCause::PackChanged(Box::new(error)), report.clone()))?;
        session.validate(&refreshed, policy, cancel).map_err(|_| {
            failed(
                if cancel.load(Ordering::Relaxed) {
                    ExpireCause::Cancelled
                } else {
                    ExpireCause::Changed
                },
                report.clone(),
            )
        })?;

        let mut changes = Vec::new();
        let total = prepared
            .values()
            .map(|stack| stack.sources.len() as u64)
            .sum();
        for (directory, stack) in prepared {
            check(cancel, &report)?;
            session
                .plan
                .check_packs_unchanged(cancel)
                .map_err(|error| {
                    failed(ExpireCause::PackChanged(Box::new(error)), report.clone())
                })?;
            // Reftable expiry publishes and retires files as one stack transaction. Check at
            // its boundary; caller isolation must exclude writers throughout its internal steps.
            match expire_logs(
                &directory,
                self.object_format(),
                policy.reftable,
                &stack.snapshot,
                &stack.keys,
                cancel,
            ) {
                Ok(outcome) => {
                    policy
                        .progress
                        .report(MaintenanceProgress::ExpiringReflogs {
                            reflogs: ((report.changed.len() + stack.sources.len()) as u64, total),
                        });
                    changes.extend(outcome.published.iter().map(|(path, bytes)| {
                        (path.clone(), Some(super::inputs::digest(self, bytes)))
                    }));
                    changes.extend(outcome.removed.into_iter().map(|path| (path, None)));
                    report.changed.extend(stack.sources);
                    report
                        .retained_tables
                        .extend(outcome.retained.into_iter().map(|(path, _)| path));
                }
                Err(ExpireStackError::Changed) => {
                    return Err(failed(ExpireCause::Changed, report));
                }
                Err(ExpireStackError::Failed {
                    source,
                    publication_uncertain,
                    durable,
                }) => {
                    if durable {
                        report.changed.extend(stack.sources);
                    }
                    return Err(ExpireFailure {
                        cause: match source {
                            ReferenceError::Cancelled => ExpireCause::Cancelled,
                            other => ExpireCause::Reference(Box::new(other)),
                        },
                        report: Box::new(report),
                        uncertain: None,
                        uncertain_stack: publication_uncertain.then_some(directory),
                    });
                }
            }
        }
        check(cancel, &report)?;
        let observed = super::inputs::Inputs::observe(self, policy, cancel).map_err(|reason| {
            failed(
                if cancel.load(Ordering::Relaxed) {
                    ExpireCause::Cancelled
                } else {
                    ExpireCause::Incomplete(Box::new(reason))
                },
                report.clone(),
            )
        })?;
        session.inputs.accept(observed, &changes).map_err(|_| {
            failed(
                if cancel.load(Ordering::Relaxed) {
                    ExpireCause::Cancelled
                } else {
                    ExpireCause::Changed
                },
                report.clone(),
            )
        })?;
        Ok(report)
    }

    #[cfg(not(unix))]
    pub(super) fn expire_reflogs_exclusive(
        &self,
        _policy: &RetentionPolicy,
        cancel: &AtomicBool,
    ) -> Result<ExpireReport, ExpireFailure> {
        let report = ExpireReport::default();
        check(cancel, &report)?;
        let current = Repository::open(self.git_dir()).map_err(|error| {
            failed(
                ExpireCause::Incomplete(Box::new(RetentionError::read(error))),
                report.clone(),
            )
        })?;
        if current.object_dir() != self.object_dir()
            || current.object_format() != self.object_format()
        {
            return Err(failed(ExpireCause::Changed, report));
        }
        if current.reference_backend() != Backend::Files {
            return Err(failed(ExpireCause::UnsupportedBackend, report));
        }
        Err(failed(ExpireCause::UnsupportedDurability, report))
    }

    // Checkpoints make source changes, post-publication cancellation and rename faults repeatable.
    #[cfg(unix)]
    fn expire_reflogs_at(
        &self,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
        after_prepare: impl FnOnce(),
        after_publish: impl FnMut(),
        replace: impl FnMut(NamedTempFile, &Path) -> io::Result<()>,
        sync_directory: impl FnMut(&Path) -> io::Result<()>,
    ) -> Result<ExpireReport, ExpireFailure> {
        self.expire_reflogs_planned_at(
            policy,
            cancel,
            None,
            (after_prepare, after_publish),
            replace,
            sync_directory,
        )
    }

    #[cfg(unix)]
    pub(super) fn expire_reflogs_planned(
        &self,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
        session: &mut super::inputs::Session,
    ) -> Result<ExpireReport, ExpireFailure> {
        if self.reference_backend() == Backend::Reftable {
            return self.expire_reftable_logs_planned(policy, cancel, Some(session));
        }
        self.expire_reflogs_planned_at(
            policy,
            cancel,
            Some(session),
            (|| {}, || {}),
            |temp, path| temp.persist(path).map(|_| ()).map_err(|e| e.error),
            |parent| File::open(parent).and_then(|dir| dir.sync_all()),
        )
    }

    #[cfg(unix)]
    fn expire_reflogs_planned_at(
        &self,
        policy: &RetentionPolicy,
        cancel: &AtomicBool,
        session: Option<&mut super::inputs::Session>,
        checkpoints: (impl FnOnce(), impl FnMut()),
        mut replace: impl FnMut(NamedTempFile, &Path) -> io::Result<()>,
        mut sync_directory: impl FnMut(&Path) -> io::Result<()>,
    ) -> Result<ExpireReport, ExpireFailure> {
        let (after_prepare, mut after_publish) = checkpoints;
        let mut report = ExpireReport::default();
        check(cancel, &report)?;
        let current = Repository::open(self.git_dir()).map_err(|error| {
            failed(
                ExpireCause::Incomplete(Box::new(RetentionError::read(error))),
                report.clone(),
            )
        })?;
        if current.object_dir() != self.object_dir()
            || current.object_format() != self.object_format()
        {
            return Err(failed(ExpireCause::Changed, report));
        }
        if current.reference_backend() != Backend::Files {
            return Err(failed(ExpireCause::UnsupportedBackend, report));
        }
        if session.is_none() && no_expiry_possible(&current, policy, cancel)? {
            return Ok(report);
        }
        let mut owned = if session.is_none() {
            Some(
                super::inputs::Session::new(&current, policy, cancel).map_err(|reason| {
                    failed(
                        if cancel.load(Ordering::Relaxed) {
                            ExpireCause::Cancelled
                        } else {
                            ExpireCause::Incomplete(Box::new(reason))
                        },
                        report.clone(),
                    )
                })?,
            )
        } else {
            None
        };
        let session = session.or(owned.as_mut()).expect("retention session");
        let first = &session.plan;
        let prepared =
            prepare(first, policy, cancel).map_err(|cause| failed(cause, report.clone()))?;
        after_prepare();
        check(cancel, &report)?;
        let refreshed = Repository::open(self.git_dir()).map_err(|error| {
            failed(
                ExpireCause::Incomplete(Box::new(RetentionError::read(error))),
                report.clone(),
            )
        })?;
        if refreshed.object_dir() != current.object_dir()
            || refreshed.object_format() != current.object_format()
            || refreshed.reference_backend() != Backend::Files
            || !refreshed
                .shallow_roots()
                .iter()
                .eq(current.shallow_roots().iter())
        {
            return Err(failed(ExpireCause::Changed, report));
        }
        session
            .plan
            .check_packs_unchanged(cancel)
            .map_err(|error| failed(ExpireCause::PackChanged(Box::new(error)), report.clone()))?;
        session.validate(&refreshed, policy, cancel).map_err(|_| {
            failed(
                if cancel.load(Ordering::Relaxed) {
                    ExpireCause::Cancelled
                } else {
                    ExpireCause::Changed
                },
                report.clone(),
            )
        })?;

        for log in &prepared {
            check(cancel, &report)?;
            if read_bounded(&log.path, policy.reflog.bytes)
                .map_err(|cause| failed(cause, report.clone()))?
                != log.original
            {
                return Err(failed(ExpireCause::Changed, report));
            }
        }
        let changes: Vec<_> = prepared
            .iter()
            .map(|log| {
                (
                    log.path.clone(),
                    Some(super::inputs::digest(self, &log.retained)),
                )
            })
            .collect();
        let total = prepared.len() as u64;
        for log in prepared {
            check(cancel, &report)?;
            if read_bounded(&log.path, policy.reflog.bytes)
                .map_err(|cause| failed(cause, report.clone()))?
                != log.original
            {
                return Err(failed(ExpireCause::Changed, report));
            }
            let parent = log.path.parent().expect("reflog has parent");
            let mut temp = NamedTempFile::new_in(parent)
                .map_err(|error| failed(ExpireCause::Io(error), report.clone()))?;
            temp.write_all(&log.retained)
                .map_err(|error| failed(ExpireCause::Io(error), report.clone()))?;
            temp.as_file()
                .sync_all()
                .map_err(|error| failed(ExpireCause::Io(error), report.clone()))?;
            session
                .plan
                .check_packs_unchanged(cancel)
                .map_err(|error| {
                    failed(ExpireCause::PackChanged(Box::new(error)), report.clone())
                })?;
            replace(temp, &log.path).map_err(|error| ExpireFailure {
                cause: ExpireCause::Io(error),
                report: Box::new(report.clone()),
                uncertain: Some(log.source.clone()),
                uncertain_stack: None,
            })?;
            sync_directory(parent).map_err(|error| ExpireFailure {
                cause: ExpireCause::Io(error),
                report: Box::new(report.clone()),
                uncertain: Some(log.source.clone()),
                uncertain_stack: None,
            })?;
            report.changed.push(log.source);
            policy
                .progress
                .report(MaintenanceProgress::ExpiringReflogs {
                    reflogs: (report.changed.len() as u64, total),
                });
            after_publish();
        }
        check(cancel, &report)?;
        let observed = super::inputs::Inputs::observe(self, policy, cancel).map_err(|reason| {
            failed(
                if cancel.load(Ordering::Relaxed) {
                    ExpireCause::Cancelled
                } else {
                    ExpireCause::Incomplete(Box::new(reason))
                },
                report.clone(),
            )
        })?;
        session.inputs.accept(observed, &changes).map_err(|_| {
            failed(
                if cancel.load(Ordering::Relaxed) {
                    ExpireCause::Cancelled
                } else {
                    ExpireCause::Changed
                },
                report.clone(),
            )
        })?;
        Ok(report)
    }
}

// Root observation shares discovery, worktree routing, parsing and budgets with planning.
// Classification is unnecessary only when neither cutoff can select any observed record.
#[cfg(unix)]
fn no_expiry_possible(
    repository: &Repository,
    policy: &RetentionPolicy,
    cancel: &AtomicBool,
) -> Result<bool, ExpireFailure> {
    let plan = repository.observe_retention_roots(policy, false, cancel);
    check(cancel, &ExpireReport::default())?;
    if let super::RetentionOutcome::Incomplete(reason) = plan.outcome {
        return Err(failed(
            ExpireCause::Incomplete(Box::new(reason)),
            ExpireReport::default(),
        ));
    }
    for record in &plan.observed_logs {
        let cutoffs = match &policy.reflog_expiry {
            super::ReflogExpiryPolicy::KeepAll => [None, None],
            super::ReflogExpiryPolicy::ClassifiedCutoffs {
                live_before,
                disconnected_before,
            } => [*live_before, *disconnected_before],
            super::ReflogExpiryPolicy::Configured(expiry) => {
                let cutoffs = expiry.cutoffs(record.source.name()).map_err(|error| {
                    failed(
                        ExpireCause::Incomplete(Box::new(RetentionError::read(error))),
                        ExpireReport::default(),
                    )
                })?;
                [cutoffs.general, cutoffs.unreachable]
            }
        };
        if cutoffs
            .into_iter()
            .flatten()
            .any(|cutoff| record.seconds < cutoff)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(unix)]
fn prepare(
    plan: &RetentionPlan,
    policy: &RetentionPolicy,
    cancel: &AtomicBool,
) -> Result<Vec<PreparedLog>, ExpireCause> {
    let mut prepared = Vec::new();
    let mut total = 0u64;
    for (source, positions) in &plan.reflog_expiry_candidates {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExpireCause::Cancelled);
        }
        let repository = Repository::open(source.root())
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?;
        if repository.reference_backend() != Backend::Files {
            return Err(ExpireCause::UnsupportedBackend);
        }
        let refs = repository
            .references()
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?;
        let path = refs
            .reflog_path(source.name())
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?;
        let log = refs
            .imported_reflog(source.name(), policy.reflog, cancel)
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?
            .ok_or(ExpireCause::Changed)?;
        if !log.is_complete() {
            return Err(ExpireCause::Incomplete(Box::new(RetentionError::reflog(
                log,
            ))));
        }
        let mut original = Vec::new();
        let mut retained = Vec::new();
        for (index, record) in log.records().iter().enumerate() {
            let ImportedRecord::File { bytes, .. } = record else {
                return Err(ExpireCause::UnsupportedBackend);
            };
            original.extend_from_slice(bytes);
            if positions.binary_search(&(index + 1)).is_err() {
                retained.extend_from_slice(bytes);
            }
        }
        total = total.saturating_add(original.len() as u64);
        if total > policy.max_reflog_bytes {
            return Err(ExpireCause::Incomplete(Box::new(
                RetentionError::AggregateReflogByteLimit,
            )));
        }
        if read_bounded(&path, policy.reflog.bytes)? != original {
            return Err(ExpireCause::Changed);
        }
        prepared.push(PreparedLog {
            source: source.clone(),
            path,
            original,
            retained,
        });
    }
    Ok(prepared)
}

#[cfg(unix)]
fn prepare_reftable(
    plan: &RetentionPlan,
    policy: &RetentionPolicy,
    cancel: &AtomicBool,
) -> Result<BTreeMap<PathBuf, PreparedStack>, ExpireCause> {
    let mut stacks = BTreeMap::new();
    for (source, positions) in &plan.reflog_expiry_candidates {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExpireCause::Cancelled);
        }
        let repository = Repository::open(source.root())
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?;
        if repository.reference_backend() != Backend::Reftable {
            return Err(ExpireCause::Changed);
        }
        let log = repository
            .references()
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?
            .with_reftable_limits(policy.reftable)
            .imported_reflog(source.name(), policy.reflog, cancel)
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?
            .ok_or(ExpireCause::Changed)?;
        if !log.is_complete() {
            return Err(ExpireCause::Incomplete(Box::new(RetentionError::reflog(
                log,
            ))));
        }
        let directory = source.root().join("reftable");
        if !stacks.contains_key(&directory) {
            let snapshot = Snapshot::read(
                &directory,
                repository.object_format(),
                policy.reftable,
                cancel,
            )
            .map_err(|error| ExpireCause::Incomplete(Box::new(RetentionError::read(error))))?;
            stacks.insert(
                directory.clone(),
                PreparedStack {
                    snapshot,
                    keys: BTreeSet::new(),
                    sources: Vec::new(),
                },
            );
        }
        let stack = stacks.get_mut(&directory).expect("stack inserted above");
        stack.sources.push(source.clone());
        let name = RecordName::from(source.name().clone());
        for position in positions {
            let Some(record) = position
                .checked_sub(1)
                .and_then(|index| log.records().get(index))
            else {
                return Err(ExpireCause::Changed);
            };
            let ImportedRecord::Reftable { update_index, .. } = record else {
                return Err(ExpireCause::Changed);
            };
            if !stack.keys.insert((name.clone(), *update_index)) {
                return Err(ExpireCause::Changed);
            }
        }
    }
    Ok(stacks)
}

#[cfg(unix)]
fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, ExpireCause> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(ExpireCause::Io)?
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(ExpireCause::Io)?;
    if bytes.len() > limit {
        Err(ExpireCause::Incomplete(Box::new(
            RetentionError::ReflogByteLimit,
        )))
    } else {
        Ok(bytes)
    }
}

fn check(cancel: &AtomicBool, report: &ExpireReport) -> Result<(), ExpireFailure> {
    if cancel.load(Ordering::Relaxed) {
        Err(failed(ExpireCause::Cancelled, report.clone()))
    } else {
        Ok(())
    }
}

fn failed(cause: ExpireCause, report: ExpireReport) -> ExpireFailure {
    ExpireFailure {
        cause,
        report: Box::new(report),
        uncertain: None,
        uncertain_stack: None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, SystemTime};

    use super::*;

    fn git(root: &Path, args: &[&str], input: &[u8]) -> String {
        let mut child = Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("absent-config"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn fixture() -> (
        tempfile::TempDir,
        Repository,
        RetentionPolicy,
        [PathBuf; 2],
        String,
    ) {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "--bare", "--template=", "."], b"");
        let id = git(root.path(), &["hash-object", "-w", "--stdin"], b"logged");
        let path_a = root.path().join("logs/refs/heads/deleted-a");
        let path_b = root.path().join("logs/refs/heads/deleted-b");
        fs::create_dir_all(path_a.parent().unwrap()).unwrap();
        let record = format!("{} {id} A <a@b> 1700000000 +0000\told\n", "0".repeat(40));
        fs::write(&path_a, &record).unwrap();
        fs::write(&path_b, &record).unwrap();
        let repository = Repository::open(root.path()).unwrap();
        let policy = RetentionPolicy {
            recent_cutoff: Some(SystemTime::now() + Duration::from_secs(60)),
            reflog_expiry: crate::retention::ReflogExpiryPolicy::ClassifiedCutoffs {
                live_before: None,
                disconnected_before: Some(1700000001),
            },
            ..Default::default()
        };
        (root, repository, policy, [path_a, path_b], id)
    }

    #[test]
    fn changed_log_after_preparation_refuses_without_publication() {
        let (_root, repository, policy, paths, id) = fixture();
        let before = fs::read(&paths[0]).unwrap();
        let error = repository
            .expire_reflogs_at(
                &policy,
                &AtomicBool::new(false),
                || {
                    let mut file = fs::OpenOptions::new().append(true).open(&paths[0]).unwrap();
                    writeln!(file, "{id} {id} A <a@b> 1700000002 +0000\tnew").unwrap();
                },
                || {},
                |temp, path| temp.persist(path).map(|_| ()).map_err(|error| error.error),
                |parent| File::open(parent).and_then(|directory| directory.sync_all()),
            )
            .unwrap_err();
        assert!(matches!(error.cause, ExpireCause::Changed));
        assert!(error.report.changed.is_empty());
        assert!(fs::read(&paths[0]).unwrap().starts_with(&before));
        assert_eq!(fs::read(&paths[1]).unwrap(), before);
    }

    #[test]
    fn cancellation_after_first_rewrite_reports_partial_prefix() {
        let (_root, repository, policy, paths, _) = fixture();
        let cancel = AtomicBool::new(false);
        let error = repository
            .expire_reflogs_at(
                &policy,
                &cancel,
                || {},
                || cancel.store(true, Ordering::Relaxed),
                |temp, path| temp.persist(path).map(|_| ()).map_err(|error| error.error),
                |parent| File::open(parent).and_then(|directory| directory.sync_all()),
            )
            .unwrap_err();
        assert!(matches!(error.cause, ExpireCause::Cancelled));
        assert_eq!(error.report.changed.len(), 1);
        assert_eq!(fs::read(&paths[0]).unwrap(), b"");
        assert!(!fs::read(&paths[1]).unwrap().is_empty());
    }

    #[test]
    fn failed_second_rewrite_names_uncertain_log() {
        let (_root, repository, policy, paths, _) = fixture();
        let mut calls = 0;
        let error = repository
            .expire_reflogs_at(
                &policy,
                &AtomicBool::new(false),
                || {},
                || {},
                |temp, path| {
                    calls += 1;
                    if calls == 2 {
                        Err(io::ErrorKind::PermissionDenied.into())
                    } else {
                        temp.persist(path).map(|_| ()).map_err(|error| error.error)
                    }
                },
                |parent| File::open(parent).and_then(|directory| directory.sync_all()),
            )
            .unwrap_err();
        assert!(matches!(error.cause, ExpireCause::Io(_)));
        assert_eq!(error.report.changed.len(), 1);
        assert_eq!(
            error.uncertain.unwrap().name().as_bytes(),
            b"refs/heads/deleted-b"
        );
        assert_eq!(fs::read(&paths[0]).unwrap(), b"");
        assert!(!fs::read(&paths[1]).unwrap().is_empty());
    }

    #[test]
    fn directory_sync_failure_marks_published_log_uncertain() {
        let (_root, repository, policy, paths, _) = fixture();
        let error = repository
            .expire_reflogs_at(
                &policy,
                &AtomicBool::new(false),
                || {},
                || {},
                |temp, path| temp.persist(path).map(|_| ()).map_err(|error| error.error),
                |_| Err(io::ErrorKind::Other.into()),
            )
            .unwrap_err();
        assert!(matches!(error.cause, ExpireCause::Io(_)));
        assert!(error.report.changed.is_empty());
        assert_eq!(
            error.uncertain.unwrap().name().as_bytes(),
            b"refs/heads/deleted-a"
        );
        assert_eq!(fs::read(&paths[0]).unwrap(), b"");
        assert!(!fs::read(&paths[1]).unwrap().is_empty());
    }
}

#[cfg(test)]
mod error_layout_tests {
    use std::error::Error;

    use super::{ExpireCause, ExpireFailure, RetentionError};

    #[test]
    fn expiry_failure_stays_below_large_result_threshold() {
        assert!(std::mem::size_of::<ExpireFailure>() < 128);
    }

    #[test]
    fn incomplete_keeps_typed_detail_and_source() {
        let cause = ExpireCause::Incomplete(Box::new(RetentionError::read(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        ))));
        let detail = cause
            .source()
            .unwrap()
            .downcast_ref::<Box<RetentionError>>()
            .unwrap();
        assert_eq!(detail.kind(), super::super::RetentionErrorKind::Read);
        let source = detail
            .source()
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .unwrap();
        assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
    }
}
