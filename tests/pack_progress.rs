//! Progress reported while verifying packs and rebuilding their indexes.
#[allow(dead_code)]
#[path = "support/pack_git.rs"]
mod pack_git;

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use girt::fetch::ValidationProgress;
use girt::objects::PackVerifyProgress;
use girt::pack::{
    IndexRebuildError, IndexRebuildLimits, IndexRebuildOutcome, IndexRebuilt,
    rebuild_index_with_progress,
};
use girt::{ObjectFormat, ObjectReadError, Objects, PackLimits};
use pack_git::Fixture;
use rstest::{fixture, rstest};
use sha1::{Digest as _, Sha1};

#[rstest]
fn verification_counts_every_entry_then_completes(fixture: Fixture) {
    let total = fixture.records.len() as u64;

    let (result, events) = verify(&open(&fixture), &AtomicBool::new(false));

    result.unwrap();
    let mut expected: Vec<_> = (0..=total).map(|done| ((done, total), false)).collect();
    expected.push(((total, total), true));
    assert_eq!(events, expected);
}

#[rstest]
fn verification_counts_run_on_across_packs(fixture: Fixture) {
    let blob = pack_git::git(
        fixture.root.path(),
        &["hash-object", "-w", "--stdin"],
        b"in a second pack",
    );
    pack_git::git(
        fixture.root.path(),
        &["pack-objects", "objects/pack/pack"],
        &blob,
    );
    let total = fixture.records.len() as u64 + 1;

    let (result, events) = verify(&open(&fixture), &AtomicBool::new(false));

    result.unwrap();
    let done: Vec<_> = events.iter().map(|((done, _), _)| *done).collect();
    let expected: Vec<_> = (0..=total).chain([total]).collect();
    assert_eq!(done, expected);
    assert!(events.iter().all(|((_, all), _)| *all == total));
}

/// The pack's checksum is compared after its last entry, so the counts finish before it fails.
#[rstest]
fn finished_counts_do_not_mean_a_verified_pack(fixture: Fixture) {
    let total = fixture.records.len() as u64;
    let objects = damage_trailers(&fixture);

    let (result, events) = verify(&objects, &AtomicBool::new(false));

    assert!(matches!(
        result,
        Err(ObjectReadError::Corrupt("pack checksum"))
    ));
    assert_eq!(events.last(), Some(&((total, total), false)));
}

#[rstest]
fn verification_stops_when_the_observer_cancels(fixture: Fixture) {
    let cancel = AtomicBool::new(false);
    let mut last = PackVerifyProgress::default();

    let result = open(&fixture).verify_packs_with_progress(&cancel, |progress| {
        last = progress;
        cancel.store(progress.objects.0 == 1, Ordering::Relaxed);
    });

    assert!(matches!(result, Err(ObjectReadError::Cancelled)));
    assert_eq!(last.objects.0, 1);
    assert!(!last.complete);
}

#[test]
fn a_repository_without_packs_completes_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("r.git");
    let repo = girt::Repository::init(ObjectFormat::Sha1, path, girt::InitKind::Bare).unwrap();

    let (result, events) = verify(&repo.objects().unwrap(), &AtomicBool::new(false));

    result.unwrap();
    assert_eq!(events, [((0, 0), false), ((0, 0), true)]);
}

#[rstest]
#[case::correct_index(false, IndexRebuildOutcome::Unchanged)]
#[case::missing_index(true, IndexRebuildOutcome::Created)]
fn rebuilding_counts_objects_and_deltas_then_completes(
    fixture: Fixture,
    #[case] remove_index: bool,
    #[case] outcome: IndexRebuildOutcome,
) {
    let total = fixture.records.len() as u64;
    if remove_index {
        fs::remove_file(&fixture.index_path).unwrap();
    }

    let index = fixture.index_path.clone();
    let mut completed_with_index = false;
    let mut events = Vec::new();
    let rebuilt = rebuild(&fixture, &AtomicBool::new(false), |progress| {
        completed_with_index = progress.complete && index.exists();
        events.push(progress);
    });

    assert_eq!(rebuilt.unwrap().outcome, outcome);
    assert!(completed_with_index);
    assert_eq!(events[0].objects, (0, total));
    let last = events.last().unwrap();
    assert_eq!(last.objects, (total, total));
    let (_, deltas) = last.deltas.unwrap();
    assert!(deltas > 0);
    // Every object, then every delta, then completion, each reported once and in order.
    let resolved = (0..=deltas)
        .chain([deltas])
        .map(|done| Some((done, deltas)));
    let steps: Vec<_> = events.iter().map(|event| event.deltas).collect();
    let decoding = vec![None; total as usize + 1];
    let expected: Vec<_> = decoding.into_iter().chain(resolved).collect();
    assert_eq!(steps, expected);
    let decoded: Vec<_> = events.iter().map(|event| event.objects.0).collect();
    assert!(decoded.starts_with(&(0..=total).collect::<Vec<_>>()));
    assert_eq!(events.iter().filter(|event| event.complete).count(), 1);
}

#[rstest]
fn a_cancelled_rebuild_never_completes(fixture: Fixture) {
    fs::remove_file(&fixture.index_path).unwrap();
    let cancel = AtomicBool::new(false);
    let mut completed = false;

    let result = rebuild(&fixture, &cancel, |progress| {
        completed |= progress.complete;
        let decoded = progress.objects.0 == progress.objects.1;
        cancel.store(decoded, Ordering::Relaxed);
    });

    assert!(matches!(result, Err(IndexRebuildError::Cancelled)));
    assert!(!completed);
    assert!(!fixture.index_path.exists());
}

/// A Git-generated pack with ordinary objects and at least one delta.
#[fixture]
fn fixture() -> Fixture {
    Fixture::new(ObjectFormat::Sha1, true, 4)
}

fn open(fixture: &Fixture) -> Objects {
    fixture.repo.objects_with(PackLimits::default()).unwrap()
}

type Counts = ((u64, u64), bool);

fn verify(objects: &Objects, cancel: &AtomicBool) -> (Result<(), ObjectReadError>, Vec<Counts>) {
    let events = RefCell::new(Vec::new());
    let result = objects.verify_packs_with_progress(cancel, |progress| {
        events
            .borrow_mut()
            .push((progress.objects, progress.complete));
    });
    (result, events.into_inner())
}

fn rebuild(
    fixture: &Fixture,
    cancel: &AtomicBool,
    observe: impl FnMut(ValidationProgress),
) -> Result<IndexRebuilt, IndexRebuildError> {
    let limits = IndexRebuildLimits::default();
    rebuild_index_with_progress(&pack(fixture), ObjectFormat::Sha1, limits, cancel, observe)
}

fn pack(fixture: &Fixture) -> PathBuf {
    fixture.index_path.with_extension("pack")
}

/// Changes the pack's checksum and the index's copy of it alike, so that opening still succeeds.
fn damage_trailers(fixture: &Fixture) -> Objects {
    let mut bytes = fs::read(pack(fixture)).unwrap();
    let mut index = fs::read(&fixture.index_path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    let copy = index.len() - ObjectFormat::Sha1.digest_len() - 1;
    index[copy] ^= 1;
    rehash(&mut index);
    fs::remove_file(pack(fixture)).unwrap();
    fs::remove_file(&fixture.index_path).unwrap();
    fs::write(pack(fixture), bytes).unwrap();
    fs::write(&fixture.index_path, index).unwrap();
    open(fixture)
}

/// Makes the index's own checksum match its changed contents.
fn rehash(index: &mut [u8]) {
    let (contents, checksum) = index.split_at_mut(index.len() - 20);
    checksum.copy_from_slice(&Sha1::digest(contents));
}
