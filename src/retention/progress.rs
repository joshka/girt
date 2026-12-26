//! Optional progress reports from planning, repacking and garbage collection.
use std::fmt;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind};
use std::sync::Arc;
#[cfg(unix)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Work completed so far in one phase of maintenance.
///
/// Set an observer with [`RetentionPolicy::with_progress`](super::RetentionPolicy::with_progress).
/// Counts describe work, not success: a phase can finish its counts and the operation can still
/// refuse. Only the operation's own result says what was written or deleted.
///
/// One operation can run a phase more than once, such as scanning with and without reflogs, and
/// each run counts from the start. Phases with nothing to do may not be reported at all.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum MaintenanceProgress {
    /// Following references to find what must be kept.
    Scanning {
        /// Objects reached so far; the total isn't known in advance.
        objects: u64,
    },
    /// Rewriting reflogs without their expired records.
    ExpiringReflogs {
        /// Reflogs rewritten, and reflogs with records to expire, `(done, total)`.
        reflogs: (u64, u64),
    },
    /// Writing kept objects to a new pack, which isn't in place yet.
    Packing {
        /// Objects written, and objects in the new pack, `(done, total)`.
        objects: (u64, u64),
    },
    /// Decoding kept objects from their packs before any old pack is removed.
    Checking {
        /// Objects decoded, and objects to decode, `(done, total)`. Rises in steps of up to 1,024.
        objects: (u64, u64),
    },
    /// Removing old packs that the new pack replaces.
    RetiringPacks {
        /// Packs removed, and packs to remove, `(done, total)`.
        packs: (u64, u64),
    },
    /// Deleting unreachable loose objects.
    Pruning {
        /// Loose objects deleted so far.
        objects: u64,
    },
}

type Observe = dyn Fn(MaintenanceProgress) + Send + Sync;

/// The observer a policy carries, if any.
#[derive(Clone, Default)]
pub(super) struct Observer(Option<Arc<Watched<Observe>>>);

struct Watched<F: ?Sized> {
    /// Set once `observe` has panicked, after which it isn't called again.
    panicked: AtomicBool,
    observe: F,
}

// Maintenance reads nothing back from the observer, and stops calling one that panics. Without
// these, carrying one would stop a policy from crossing `catch_unwind`.
impl UnwindSafe for Observer {}
impl RefUnwindSafe for Observer {}

impl Observer {
    pub(super) fn new(observe: impl Fn(MaintenanceProgress) + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(Watched {
            panicked: AtomicBool::new(false),
            observe,
        })))
    }

    /// Calls the observer, containing a panic: unwinding out of a phase that has already deleted
    /// something would skip the cleanup and the report that must follow.
    pub(super) fn report(&self, progress: MaintenanceProgress) {
        let Some(watched) = &self.0 else {
            return;
        };
        if watched.panicked.load(Ordering::Relaxed) {
            return;
        }
        if catch_unwind(AssertUnwindSafe(|| (watched.observe)(progress))).is_err() {
            watched.panicked.store(true, Ordering::Relaxed);
        }
    }

    /// Counts objects checked by several threads, reporting them in order.
    #[cfg(unix)]
    pub(super) fn checking(&self, total: usize) -> impl Fn(usize) + Sync + '_ {
        let done = Mutex::new(0);
        let total = total as u64;
        let add = move |checked: usize| {
            if self.0.is_none() {
                return;
            }
            // Held while reporting, so that a later count can't be seen before an earlier one.
            let mut done = done.lock().unwrap_or_else(|error| error.into_inner());
            *done += checked as u64;
            self.report(MaintenanceProgress::Checking {
                objects: (*done, total),
            });
        };
        add(0);
        add
    }
}

impl fmt::Debug for Observer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(if self.0.is_some() { "Some(..)" } else { "None" })
    }
}
