//! Lazy newest-first walks with exact exclusions.
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::AtomicBool;

use super::{check_cancelled, followed_parents, read_commit};
use crate::{Commit, HistoryError, HistoryLimits, IdSet, ObjectId, Objects};

impl Objects {
    /// Walks commits reachable from `include` but not from `exclude`, newest committer date first.
    ///
    /// Uses [`HistoryLimits::default`] and never cancels; see [`Self::walk_by_date_with`].
    ///
    /// ```
    /// # use girt::{Commit, CommitFields, InitKind, ObjectFormat, Repository, Signature, Tree};
    /// # let directory = tempfile::tempdir()?;
    /// # let repo = Repository::init(ObjectFormat::Sha1, directory.path().join("r.git"), InitKind::Bare)?;
    /// # let loose = repo.loose_objects();
    /// # let tree = loose.write_tree(&Tree::new(ObjectFormat::Sha1, vec![])?)?;
    /// # let commit = |parents, seconds| -> Result<_, Box<dyn std::error::Error>> {
    /// #     let person = Signature {
    /// #         name: b"A. Writer".to_vec(), email: b"writer@example.com".to_vec(),
    /// #         seconds, offset: girt::ZoneOffset::UTC,
    /// #     };
    /// #     Ok(loose.write_commit(&Commit::new(CommitFields {
    /// #         tree, parents, author: person.clone(), committer: person,
    /// #         extra_headers: vec![], message: b"change\n".to_vec(),
    /// #     })?)?)
    /// # };
    /// // main and topic both start at `base`; the last argument is the commit time.
    /// let base = commit(vec![], 100)?;
    /// let main = commit(vec![base], 200)?;
    /// let first = commit(vec![base], 150)?;
    /// let topic = commit(vec![first], 300)?;
    /// let objects = repo.objects()?;
    ///
    /// // Like `git log -n 2 main topic`: only the commits asked for are read.
    /// let latest: Vec<_> = objects
    ///     .walk_by_date(&[main, topic], &[])?
    ///     .take(2)
    ///     .collect::<Result<_, _>>()?;
    /// assert_eq!(latest, [topic, main]);
    ///
    /// // Like `git log main..topic`.
    /// let range: Vec<_> = objects
    ///     .walk_by_date(&[topic], &[main])?
    ///     .collect::<Result<_, _>>()?;
    /// assert_eq!(range, [topic, first]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::walk_by_date_with`].
    pub fn walk_by_date(
        &self,
        include: &[ObjectId],
        exclude: &[ObjectId],
    ) -> Result<DateWalk<'_>, HistoryError> {
        static NEVER: AtomicBool = AtomicBool::new(false);
        self.walk_by_date_with(include, exclude, HistoryLimits::default(), &NEVER)
    }

    /// Starts a newest-first walk under explicit bounds.
    ///
    /// Reads the included roots to find their dates; everything else is read as the returned
    /// [`DateWalk`] advances. See that type for ordering and for how much excluded history is read.
    ///
    /// # Errors
    ///
    /// Reports a missing, malformed or non-commit included root, cancellation, or a commit bound
    /// smaller than the number of distinct roots. Problems with excluded roots and later commits
    /// are reported by the iterator.
    pub fn walk_by_date_with<'a>(
        &'a self,
        include: &[ObjectId],
        exclude: &[ObjectId],
        limits: HistoryLimits,
        cancel: &'a AtomicBool,
    ) -> Result<DateWalk<'a>, HistoryError> {
        let mut walk = DateWalk {
            objects: self,
            cancel,
            limits,
            commits: 0,
            parents: 0,
            queue: BinaryHeap::new(),
            seen: IdSet::default(),
            returned: None,
            pending: Vec::new(),
            excluded_queue: BinaryHeap::new(),
            excluded: IdSet::default(),
            finished: false,
        };
        for &id in include {
            check_cancelled(cancel, id)?;
            walk.include(id)?;
        }
        for &id in exclude {
            check_cancelled(cancel, id)?;
            walk.exclude(id)?;
        }
        Ok(walk)
    }
}

/// A lazy history walk, newest committer date first, from [`Objects::walk_by_date`].
///
/// Each step returns the newest commit whose child (or root) has already been returned. Equal dates
/// keep discovery order: roots as supplied, then parents in stored order. This is `git rev-list`'s
/// default order. It is not topological: when dates are skewed, a parent reached through one child
/// can come before another of its children. A commit without a readable committer date sorts as
/// though committed at the Unix epoch.
///
/// A returned commit's parents are read only when the next commit is requested, so taking the first
/// few commits of a long history reads only those and their parents. [`Self::follow`] can replace
/// the parents first, for example with the result of [`Objects::simplify_commit`]. Parents beyond a
/// declared shallow boundary are not followed.
///
/// # Excluded history
///
/// No returned commit is reachable from an excluded root, however skewed the dates are; Git can
/// include a few such commits. An attached [commit-graph](crate::commit_graph) keeps that cheap: a
/// commit can only be reached from commits with a higher generation, so the walk reads excluded
/// history down to the generation of the commit it is about to return and no further. Commits the
/// graph does not cover have no known generation, so all of the excluded ones are read before the
/// first commit is returned. Without a commit-graph that is the complete excluded history.
///
/// # Bounds and failures
///
/// [`HistoryLimits`] covers the whole walk: distinct commits discovered on both sides, and parent
/// occurrences followed on either side. A missing or malformed commit, an exhausted bound or
/// cancellation is returned as an error, after which the iterator ends. Commits returned before the
/// error remain valid. Commits that were not reached are not checked.
#[derive(Debug)]
pub struct DateWalk<'a> {
    objects: &'a Objects,
    cancel: &'a AtomicBool,
    limits: HistoryLimits,
    /// Distinct commits discovered on either side.
    commits: usize,
    /// Parent occurrences followed on either side.
    parents: usize,
    queue: BinaryHeap<Queued>,
    seen: IdSet,
    returned: Option<ObjectId>,
    /// Parents of the last returned commit, not yet read.
    pending: Vec<ObjectId>,
    /// Excluded commits whose parents are not yet excluded, by generation.
    excluded_queue: BinaryHeap<(u64, ObjectId)>,
    excluded: IdSet,
    finished: bool,
}

/// A commit waiting to be returned. Fields are in comparison order; `order` is unique.
#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Queued {
    seconds: i64,
    order: Reverse<usize>,
    id: ObjectId,
    parents: Vec<ObjectId>,
}

/// The generation of commits the commit-graph does not cover.
///
/// The graph contains every ancestor of the commits it covers, so an uncovered commit is never
/// reachable from a covered one and sorts above all of them.
const UNINDEXED: u64 = u64::MAX;

impl Iterator for DateWalk<'_> {
    type Item = Result<ObjectId, HistoryError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }

        let step = self.advance().transpose();
        self.finished = !matches!(step, Some(Ok(_)));
        step
    }
}

impl std::iter::FusedIterator for DateWalk<'_> {}

impl DateWalk<'_> {
    /// Continues from the commit just returned through `parents` instead of its own parents.
    ///
    /// Call it before requesting the next commit. An empty slice stops at this commit; other queued
    /// commits are still returned. It has no effect after a shallow boundary, whose stored parents
    /// are not part of the history.
    ///
    /// ```
    /// # use girt::{Commit, CommitFields, InitKind, ObjectFormat, Repository, Signature, Tree};
    /// # let directory = tempfile::tempdir()?;
    /// # let repo = Repository::init(ObjectFormat::Sha1, directory.path().join("r.git"), InitKind::Bare)?;
    /// # let loose = repo.loose_objects();
    /// # let tree = loose.write_tree(&Tree::new(ObjectFormat::Sha1, vec![])?)?;
    /// # let person = Signature {
    /// #     name: b"A. Writer".to_vec(), email: b"writer@example.com".to_vec(),
    /// #     seconds: 1_700_000_000, offset: girt::ZoneOffset::UTC,
    /// # };
    /// # let commit = |parents, message: &[u8]| loose.write_commit(&Commit::new(CommitFields {
    /// #     tree, parents, author: person.clone(), committer: person.clone(),
    /// #     extra_headers: vec![], message: message.to_vec(),
    /// # })?);
    /// let base = commit(vec![], b"base\n")?;
    /// let side = commit(vec![base], b"side\n")?;
    /// let merge = commit(vec![base, side], b"merge\n")?;
    /// let objects = repo.objects()?;
    ///
    /// // Like `git log --first-parent`.
    /// let mut walk = objects.walk_by_date(&[merge], &[])?;
    /// let mut shown = Vec::new();
    /// while let Some(id) = walk.next().transpose()? {
    ///     let commit = objects.read_commit(id)?;
    ///     walk.follow(&commit.parents()[..commit.parents().len().min(1)]);
    ///     shown.push(id);
    /// }
    /// assert_eq!(shown, [merge, base]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn follow(&mut self, parents: &[ObjectId]) {
        let shallow = self.objects.shallow_roots();
        if self.returned.is_some_and(|id| !shallow.contains(id)) {
            self.pending = parents.to_vec();
        }
    }

    fn advance(&mut self) -> Result<Option<ObjectId>, HistoryError> {
        for parent in std::mem::take(&mut self.pending) {
            check_cancelled(self.cancel, parent)?;
            self.charge_parent()?;
            self.include(parent)?;
        }

        while let Some(Queued { id, parents, .. }) = self.queue.pop() {
            check_cancelled(self.cancel, id)?;
            if !self.is_excluded(id)? {
                self.returned = Some(id);
                self.pending = parents;
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Queues a commit by date the first time it is seen.
    fn include(&mut self, id: ObjectId) -> Result<(), HistoryError> {
        if self.seen.contains(&id) {
            return Ok(());
        }
        self.charge_commit(id)?;
        self.seen.insert(id);

        let (seconds, parents) = self.read(id)?;
        self.queue.push(Queued {
            seconds,
            order: Reverse(self.seen.len()),
            id,
            parents,
        });
        Ok(())
    }

    /// Marks a commit as excluded and queues it by generation the first time it is seen.
    fn exclude(&mut self, id: ObjectId) -> Result<(), HistoryError> {
        if self.excluded.contains(&id) {
            return Ok(());
        }
        self.charge_commit(id)?;
        self.excluded.insert(id);
        self.excluded_queue.push((self.generation(id), id));
        Ok(())
    }

    /// Reads excluded history until it either reaches `id` or can no longer do so.
    ///
    /// Every commit on a path from an excluded root to `id` has a higher generation than `id`, so
    /// the answer is known once no such commit is queued. Uncovered commits have no order among
    /// themselves and are always read.
    fn is_excluded(&mut self, id: ObjectId) -> Result<bool, HistoryError> {
        let generation = self.generation(id);
        while !self.excluded.contains(&id) {
            let next = match self.excluded_queue.peek() {
                Some(&(next, id)) if next > generation || next == UNINDEXED => id,
                _ => return Ok(false),
            };
            self.excluded_queue.pop();

            check_cancelled(self.cancel, next)?;
            let (_, parents) = self.read(next)?;
            for parent in parents {
                self.charge_parent()?;
                self.exclude(parent)?;
            }
        }
        Ok(true)
    }

    fn generation(&self, id: ObjectId) -> u64 {
        let graph = self.objects.commit_graph.as_ref();
        graph
            .and_then(|graph| graph.generation(id))
            .unwrap_or(UNINDEXED)
    }

    /// Returns a commit's date and the parents history follows, from the commit-graph if possible.
    fn read(&self, id: ObjectId) -> Result<(i64, Vec<ObjectId>), HistoryError> {
        let graph = self.objects.commit_graph.as_ref();
        let (seconds, parents) = match graph.and_then(|graph| graph.get(id)) {
            Some(record) => (record.commit_time.cast_signed(), record.parents),
            None => {
                let commit = read_commit(self.objects, id, self.limits.read, self.cancel)?;
                let parents = followed_parents(self.objects, id, &commit).to_vec();
                (committer_seconds(&commit), parents)
            }
        };
        if self.objects.shallow_roots().contains(id) {
            return Ok((seconds, Vec::new()));
        }
        Ok((seconds, parents))
    }

    fn charge_commit(&mut self, id: ObjectId) -> Result<(), HistoryError> {
        if self.seen.contains(&id) || self.excluded.contains(&id) {
            return Ok(());
        }
        if self.commits == self.limits.max_commits {
            return Err(HistoryError::Limit("commits"));
        }
        self.commits += 1;
        Ok(())
    }

    fn charge_parent(&mut self) -> Result<(), HistoryError> {
        if self.parents == self.limits.max_parents {
            return Err(HistoryError::Limit("parent occurrences"));
        }
        self.parents += 1;
        Ok(())
    }
}

/// Git sorts a commit without a readable committer date as zero, which puts it last.
fn committer_seconds(commit: &Commit) -> i64 {
    commit
        .committer()
        .ok()
        .flatten()
        .and_then(|committer| committer.date().ok())
        .map_or(0, |date| date.seconds)
}
