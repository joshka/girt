//! Whole-pack verification of the stores a reader pinned.
use std::sync::atomic::AtomicBool;

use super::{ObjectReadError, Objects, check_cancelled};

/// Work completed by [`Objects::verify_packs_with_progress`].
///
/// Counts never decrease. Reaching the total doesn't mean the packs are intact, because each pack's
/// checksum is compared after its last entry; only `complete` does.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct PackVerifyProgress {
    /// Pack entries read and checked, and the entries in every pack, `(done, total)`.
    pub objects: (u64, u64),
    /// True only in the last notification, after every pack passed.
    pub complete: bool,
}

impl Objects {
    /// Verifies packs as [`Self::verify_packs`] does, reporting each entry as it is checked.
    ///
    /// `observe` runs synchronously on the calling thread, first with nothing done and then once
    /// for each entry, so it must return promptly. It cannot fail; set `cancelled` to stop at the
    /// next check. Setting it in the `complete` notification has no effect.
    ///
    /// ```
    /// use std::sync::atomic::AtomicBool;
    ///
    /// # let directory = tempfile::tempdir()?;
    /// # let repository = girt::Repository::init(
    /// #     girt::ObjectFormat::Sha1,
    /// #     directory.path().join("r.git"),
    /// #     girt::InitKind::Bare,
    /// # )?;
    /// let mut verified = false;
    /// repository
    ///     .objects()?
    ///     .verify_packs_with_progress(&AtomicBool::new(false), |progress| {
    ///         let (done, total) = progress.objects;
    ///         eprint!("\rVerifying packs: {done}/{total}");
    ///         verified = progress.complete;
    ///     })?;
    /// assert!(verified);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Self::verify_packs`]'s errors, without a `complete` notification.
    pub fn verify_packs_with_progress(
        &self,
        cancelled: &AtomicBool,
        mut observe: impl FnMut(PackVerifyProgress),
    ) -> Result<(), ObjectReadError> {
        check_cancelled(cancelled)?;
        let packs = || self.stores.iter().flat_map(|store| &store.packs);
        let total = packs().map(|pack| pack.object_count() as u64).sum();
        let mut progress = PackVerifyProgress {
            objects: (0, total),
            complete: false,
        };
        observe(progress);
        for pack in packs() {
            pack.verify_observed(cancelled, || {
                progress.objects.0 += 1;
                observe(progress);
            })?;
        }
        check_cancelled(cancelled)?;
        progress.complete = true;
        observe(progress);
        Ok(())
    }
}
