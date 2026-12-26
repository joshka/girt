//! Optional full payload-policy checks on a validated artifact, before any destination mutation.
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::ReceivedFetch;
use crate::fsck::{
    Finding, Policy, Scope, TransferError, TransferFinding, TransferLimits, TransferReport,
};
use crate::{Object, ObjectId, ObjectKind};

impl ReceivedFetch {
    /// Checks every received object against explicit fsck policy, using default bounds.
    ///
    /// Uses [`Self::check_fsck_with`] with no cancellation. Connectivity and pack identities were
    /// already validated during receive; this additionally checks payload conventions in strict
    /// mode.
    ///
    /// ```
    /// use girt::fetch::ReceivedFetch;
    /// use girt::fsck::{Policy, TransferError};
    ///
    /// fn inspect(received: &ReceivedFetch) -> Result<(), TransferError> {
    ///     let report = received.check_fsck(&Policy::default())?;
    ///     if report.has_errors() {
    ///         return Err(TransferError::Rejected(Box::new(report)));
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns artifact, decoding or limit failures; policy findings remain in the successful
    /// report.
    pub fn check_fsck(&self, policy: &Policy) -> Result<TransferReport, TransferError> {
        self.check_fsck_with(policy, TransferLimits::default(), &AtomicBool::new(false))
    }

    /// Verifies pack/index checksums, decodes every object and applies strict fsck policy.
    ///
    /// Stages a bounded private copy of the validated pack/index and reuses the ordinary pack
    /// verifier and decoder. This optional operation uses temporary disk space up to the artifact
    /// bounds and repeats decoding; disabled configured checks incur neither cost. No destination
    /// data changes. Skip lists cannot suppress storage, checksum, identity or decoding failures.
    ///
    /// # Errors
    ///
    /// Returns temporary I/O, corruption, cancellation or resource errors. A report with findings
    /// is complete; call [`TransferReport::has_errors`] before accepting it.
    pub fn check_fsck_with(
        &self,
        policy: &Policy,
        limits: TransferLimits,
        cancel: &AtomicBool,
    ) -> Result<TransferReport, TransferError> {
        let mut report = TransferReport {
            unknown_messages: policy.unknown_messages().to_vec(),
            ..Default::default()
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(TransferError::Cancelled);
        }
        if self.objects > limits.max_objects {
            return Err(TransferError::Limit("objects"));
        }
        if self.pack.is_empty() {
            return Ok(report);
        }
        if self
            .pack
            .len()
            .checked_add(self.index.len())
            .is_none_or(|bytes| bytes > limits.packs.max_bytes)
            || self.index.len() > limits.packs.max_index_bytes
        {
            return Err(TransferError::Limit("pack/index bytes"));
        }
        let directory = tempfile::tempdir()?;
        let index_path = directory.path().join("incoming.idx");
        {
            let mut pack = File::create(index_path.with_extension("pack"))?;
            self.pack.copy_to(&mut pack, cancel).map_err(Box::new)?;
            pack.flush()?;
        }
        std::fs::write(&index_path, &self.index)?;
        let mut pack_limits = limits.packs;
        let pack = crate::pack::FilePack::open(self.format, &index_path, &mut pack_limits, cancel)
            .map_err(Box::new)?;
        if pack.object_count() > limits.max_objects {
            return Err(TransferError::Limit("objects"));
        }
        pack.verify(cancel).map_err(Box::new)?;
        let mut gitmodules = BTreeSet::new();
        for position in 0..pack.object_count() {
            if cancel.load(Ordering::Relaxed) {
                return Err(TransferError::Cancelled);
            }
            let object = pack.read(position, limits.read, cancel).map_err(Box::new)?;
            let id = pack.identity_at(position);
            report.checked_objects += 1;
            charge(&mut report, &object, limits)?;
            let findings = policy.check_object_and_collect(
                id,
                object.kind(),
                object.data(),
                true,
                &mut gitmodules,
            );
            record(&mut report, id, object.kind(), findings, limits)?;
        }

        // A blob can precede the tree that names it, so check these once every tree is known.
        for id in gitmodules {
            if cancel.load(Ordering::Relaxed) {
                return Err(TransferError::Cancelled);
            }
            let Some(position) = pack.find(id).map_err(Box::new)? else {
                report.unchecked_gitmodules.push(id);
                continue;
            };
            let object = pack.read(position, limits.read, cancel).map_err(Box::new)?;
            check_gitmodules(&mut report, policy, id, &object, limits)?;
        }
        report.findings.sort_by_key(|finding| finding.id);
        Ok(report)
    }

    /// Enforces one configured transfer policy before installation or publication.
    ///
    /// Operation-specific false overrides `transfer.fsckObjects`; operation-specific message and
    /// skip-list settings never fall back to repository `fsck.*`. Relative skip paths use explicit
    /// `base`. Successful warning-only reports are returned for caller reporting.
    ///
    /// Only received objects are checked; see [`TransferReport::unchecked_gitmodules`].
    ///
    /// # Errors
    ///
    /// Returns configuration/decoding failures or [`TransferError::Rejected`] retaining every
    /// finding.
    pub fn enforce_fsck(
        &self,
        config: &crate::Config,
        scope: Scope,
        base: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<TransferReport>, TransferError> {
        self.enforce_fsck_with(config, scope, base, None, cancel)
    }

    /// Enforces `repository`'s configured policy, also checking `.gitmodules` blobs it already has.
    pub(crate) fn enforce_fsck_in(
        &self,
        repository: &crate::Repository,
        scope: Scope,
        cancel: &AtomicBool,
    ) -> Result<Option<TransferReport>, TransferError> {
        let base = repository.worktree().unwrap_or(repository.git_dir());
        self.enforce_fsck_with(repository.config(), scope, base, Some(repository), cancel)
    }

    fn enforce_fsck_with(
        &self,
        config: &crate::Config,
        scope: Scope,
        base: &Path,
        repository: Option<&crate::Repository>,
        cancel: &AtomicBool,
    ) -> Result<Option<TransferReport>, TransferError> {
        if !crate::fsck::transfer_enabled(config, scope).map_err(Box::new)? {
            return Ok(None);
        }
        let policy = Policy::from_config(config, scope, self.format, base, Default::default())?;
        let limits = TransferLimits::default();
        let mut report = self.check_fsck_with(&policy, limits, cancel)?;
        if let Some(repository) = repository {
            check_stored_gitmodules(&mut report, repository, &policy, limits, cancel)?;
        }
        if report.has_errors() {
            return Err(TransferError::Rejected(Box::new(report)));
        }
        Ok(Some(report))
    }
}

/// Checks blobs that a received tree newly names `.gitmodules` but that were stored earlier under
/// another name, when nothing checked their contents.
fn check_stored_gitmodules(
    report: &mut TransferReport,
    repository: &crate::Repository,
    policy: &Policy,
    limits: TransferLimits,
    cancel: &AtomicBool,
) -> Result<(), TransferError> {
    if report.unchecked_gitmodules.is_empty() {
        return Ok(());
    }
    let objects = repository
        .objects_controlled(limits.packs, Default::default(), cancel)
        .map_err(Box::new)?;
    for id in std::mem::take(&mut report.unchecked_gitmodules) {
        match objects
            .read_controlled(id, limits.read, cancel)
            .map_err(Box::new)?
        {
            Some(object) => check_gitmodules(report, policy, id, &object, limits)?,
            None => report.unchecked_gitmodules.push(id),
        }
    }
    report.findings.sort_by_key(|finding| finding.id);
    Ok(())
}

fn check_gitmodules(
    report: &mut TransferReport,
    policy: &Policy,
    id: ObjectId,
    object: &Object,
    limits: TransferLimits,
) -> Result<(), TransferError> {
    charge(report, object, limits)?;
    let findings = policy.check_gitmodules(id, object.kind(), object.data(), true);
    record(report, id, object.kind(), findings, limits)
}

fn charge(
    report: &mut TransferReport,
    object: &Object,
    limits: TransferLimits,
) -> Result<(), TransferError> {
    report.decoded_bytes = report
        .decoded_bytes
        .checked_add(object.data().len() as u64)
        .filter(|&bytes| bytes <= limits.max_bytes)
        .ok_or(TransferError::Limit("decoded bytes"))?;
    Ok(())
}

fn record(
    report: &mut TransferReport,
    id: ObjectId,
    kind: ObjectKind,
    findings: Vec<Finding>,
    limits: TransferLimits,
) -> Result<(), TransferError> {
    for finding in findings {
        if report.findings.len() >= limits.max_findings {
            return Err(TransferError::Limit("findings"));
        }
        report.findings.push(TransferFinding { id, kind, finding });
    }
    Ok(())
}
