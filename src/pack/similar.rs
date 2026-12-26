//! Delta bases for whole entries that a consolidated pack copies from smaller packs.
//!
//! A pack from one fetch stores an object whole when its natural base, usually the previous
//! version at the same path, is in another pack. Copying alone would keep it whole for good. This
//! search looks for that base in the source packs already copied, and offers a delta when it is
//! smaller than the stored entry.
//!
//! The search only ever saves space. Whatever it cannot read or improve stays a raw copy, so it
//! adds no failure other than cancellation.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::compression::{DeltaOptions, DeltaStats, instructions};
use super::file::FilePack;
use super::reader::{Cost, entry_header};
use super::reuse::{MAX_DISTANCE_BYTES, Packed};
use super::write::{PackWriteError, compressed, entry_header_code};
use crate::{ObjectId, ObjectKind, ReadLimits};

/// Whole entries searched before the writer copies them. Bounds the deltas held in memory.
const BATCH: usize = 256;

/// Bases one source pack offers for each path. Git writes the newest versions first, so these are
/// the closest in history and the cheapest to read.
const BASES_PER_PACK: usize = 4;

/// An object's kind and a hash of the path that first named it. Versions of one path share a key.
/// A key only chooses which bases to try; it is never written.
pub(crate) type PathKey = (ObjectKind, u32);

#[derive(Clone, Copy)]
pub(crate) struct SimilarSearch<'a> {
    pub key: &'a dyn Fn(ObjectId) -> Option<PathKey>,
    pub options: DeltaOptions,
    pub max_threads: usize,
    /// Size of the largest object among the packed entries.
    pub largest_object: u64,
}

impl SimilarSearch<'_> {
    /// Whether every packed object can be read back when stored whole.
    ///
    /// A new delta can push a copied delta above it past the read limits, and that one is then
    /// written whole. Compression may not shrink it, so without this guarantee the pack could hold
    /// an object that was readable only as a delta.
    pub(super) fn has_whole_fallback(&self, limits: ReadLimits) -> bool {
        // Zlib adds less than 1/1024 plus a few bytes to data it cannot compress.
        let stored = self
            .largest_object
            .saturating_add(self.largest_object / 1024 + 64);
        stored <= limits.max_input_bytes as u64
    }
}

/// A delta that replaces one whole entry.
pub(super) struct Similar {
    /// Output offset of the base entry.
    pub base_offset: u64,
    /// What reading the base and this delta program costs.
    pub cost: Cost,
    /// Size of the delta program before compression.
    pub length: usize,
    /// The compressed delta program.
    pub data: Vec<u8>,
}

/// Bases written so far and the deltas found for the entries about to be written.
pub(super) struct Finder<'a> {
    search: SimilarSearch<'a>,
    packs: &'a [&'a FilePack],
    read: (ReadLimits, &'a AtomicBool),
    /// Paths with an entry outside the first source pack; no other path can need a base.
    wanted: HashSet<PathKey>,
    bases: HashMap<PathKey, Vec<Base>>,
    /// Entries of the current source pack, offered only once that pack is finished: its own
    /// writer already searched them against each other.
    current: Vec<(PathKey, Base)>,
    current_pack: Option<usize>,
    found: HashMap<usize, Similar>,
    searched_to: usize,
}

/// An entry already written to the output.
#[derive(Clone, Copy)]
struct Base {
    pack: usize,
    position: usize,
    length: usize,
    offset: u64,
    /// What reading it from the output costs.
    cost: Cost,
}

/// A whole entry to find a base for.
struct Target {
    position: usize,
    stored: usize,
    base: Base,
}

impl<'a> Finder<'a> {
    pub(super) fn new(
        search: SimilarSearch<'a>,
        packs: &'a [&'a FilePack],
        order: &[(usize, usize, Packed)],
        read: (ReadLimits, &'a AtomicBool),
    ) -> Self {
        let first = order.first().map(|&(pack, _, _)| pack);
        let wanted = order
            .iter()
            .filter(|&&(pack, _, _)| Some(pack) != first)
            .filter_map(|(_, _, item)| (search.key)(item.id))
            .filter(|(kind, _)| matches!(kind, ObjectKind::Blob | ObjectKind::Tree))
            .collect();
        Self {
            search,
            packs,
            read,
            wanted,
            bases: HashMap::new(),
            current: Vec::new(),
            current_pack: None,
            found: HashMap::new(),
            searched_to: 0,
        }
    }

    /// The delta for `order[index]`, searching the next batch when `index` starts one.
    pub(super) fn take(
        &mut self,
        order: &[(usize, usize, Packed)],
        index: usize,
        stats: &mut DeltaStats,
    ) -> Result<Option<Similar>, PackWriteError> {
        let (pack, _, item) = order[index];
        if self.current_pack != Some(pack) {
            self.offer_current();
            self.current_pack = Some(pack);
        }
        if index >= self.searched_to && !self.bases.is_empty() {
            let targets = self.next_targets(order, index);
            self.search(pack, &targets, stats)?;
        }
        Ok(self.found.remove(&item.position))
    }

    /// Records a written entry as a possible base for later source packs.
    pub(super) fn wrote(&mut self, item: Packed, length: usize, offset: u64, cost: Cost) {
        let Some(key) = (self.search.key)(item.id).filter(|key| self.wanted.contains(key)) else {
            return;
        };
        if cost.depth < self.search.options.max_depth && self.searches(length) {
            let base = Base {
                pack: item.pack,
                position: item.position,
                length,
                offset,
                cost,
            };
            self.current.push((key, base));
        }
    }

    /// Whether an object of this size takes part. Copy instructions address 32 bits.
    fn searches(&self, length: usize) -> bool {
        length <= self.search.options.max_object_bytes && u32::try_from(length).is_ok()
    }

    fn offer_current(&mut self) {
        let window = self.search.options.window;
        let mut offered = HashMap::<PathKey, usize>::new();
        for (key, base) in self.current.drain(..) {
            let count = offered.entry(key).or_default();
            if *count < BASES_PER_PACK {
                *count += 1;
                let bases = self.bases.entry(key).or_default();
                bases.push(base);
                if bases.len() > window {
                    bases.remove(0);
                }
            }
        }
    }

    /// Whole entries from `index` to the end of its source pack, at most [`BATCH`] of them.
    fn next_targets(&mut self, order: &[(usize, usize, Packed)], index: usize) -> Vec<Target> {
        let pack = order[index].0;
        let mut targets = Vec::new();
        self.searched_to = index;
        for &(_, _, item) in order[index..].iter().take_while(|entry| entry.0 == pack) {
            // The writer reports the cancellation.
            if targets.len() == BATCH || self.read.1.load(Ordering::Relaxed) {
                break;
            }
            self.searched_to += 1;
            targets.extend(self.target(item));
        }
        targets
    }

    fn target(&self, item: Packed) -> Option<Target> {
        let options = self.search.options;
        if options.max_candidates == 0 {
            return None;
        }
        let bases = self.bases.get(&(self.search.key)(item.id)?)?;
        let source = self.packs[item.pack];
        let entry = source.entry(item.position).ok()?;
        let header = entry_header(source, &entry.span()).ok()?;
        let length = header.length;
        // Legacy v1 indexes have no entry CRC, so the writer decodes their entries instead.
        if header.base.is_some() || entry.crc.is_none() || !self.searches(length) {
            return None;
        }
        // The closest size predicts the smallest delta well enough that trying more bases costs
        // time without a noticeably smaller pack. Among equals, the most recently copied wins.
        let base = bases
            .iter()
            .rev()
            .copied()
            .filter(|base| base.length.div_ceil(2) <= length && length.div_ceil(2) <= base.length)
            .min_by_key(|base| base.length.abs_diff(length))?;
        Some(Target {
            position: item.position,
            stored: entry.end - entry.offset,
            base,
        })
    }

    fn search(
        &mut self,
        pack: usize,
        targets: &[Target],
        stats: &mut DeltaStats,
    ) -> Result<(), PackWriteError> {
        let threads = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(self.search.max_threads)
            .min(targets.len())
            .max(1);
        let next = AtomicUsize::new(0);
        let results = Mutex::new((&mut self.found, stats, Ok(())));
        let (search, packs, read) = (self.search.options, self.packs, self.read);
        let work = || {
            while let Some(target) = targets.get(next.fetch_add(1, Ordering::Relaxed)) {
                let mut stats = DeltaStats::default();
                let delta = smaller_delta(packs, pack, target, search, read, &mut stats);
                let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
                results.1.candidates = results.1.candidates.saturating_add(stats.candidates);
                results.1.work = results.1.work.saturating_add(stats.work);
                match delta {
                    Ok(Some(similar)) => {
                        results.0.insert(target.position, similar);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        results.2 = Err(error);
                        return;
                    }
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                scope.spawn(work);
            }
            work();
        });
        results
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .2
    }
}

/// A delta for `target`, or `None` when it saves too little over the stored entry or could not be
/// read back within `limits`.
fn smaller_delta(
    packs: &[&FilePack],
    pack: usize,
    target: &Target,
    options: DeltaOptions,
    (limits, cancelled): (ReadLimits, &AtomicBool),
    stats: &mut DeltaStats,
) -> Result<Option<Similar>, PackWriteError> {
    let mut check = || {
        if cancelled.load(Ordering::Relaxed) {
            Err(PackWriteError::Io(std::io::ErrorKind::Interrupted.into()))
        } else {
            Ok(())
        }
    };
    check()?;
    let base = target.base;
    let Ok(object) = packs[pack].read(target.position, limits, cancelled) else {
        return Ok(None);
    };
    let Ok(content) = packs[base.pack].read(base.position, limits, cancelled) else {
        return Ok(None);
    };
    if content.kind() != object.kind() {
        return Ok(None);
    }

    stats.candidates += 1;
    let mut remaining = options.max_work;
    let program = instructions(content.data(), object.data(), &mut remaining, &mut check)?;
    stats.work = stats.work.saturating_add(options.max_work - remaining);
    let Some(program) = program else {
        return Ok(None);
    };

    let data = compressed(Vec::new(), &program)?;
    let size = entry_header_code(6, program.len() as u64).len() + MAX_DISTANCE_BYTES + data.len();
    if size.saturating_add(options.min_savings) >= target.stored {
        return Ok(None);
    }
    let cost = Cost::above(base.cost, true, 0, program.len());
    if program.len() > limits.max_delta_bytes
        || !Cost::above(cost, false, size, object.data().len()).fits(limits)
    {
        return Ok(None);
    }
    Ok(Some(Similar {
        base_offset: base.offset,
        cost,
        length: program.len(),
        data,
    }))
}
