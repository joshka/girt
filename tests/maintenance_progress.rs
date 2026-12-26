//! What a retention policy's observer sees while Git-generated repositories are maintained.
#![cfg(unix)]
#[path = "support/maintenance_git.rs"]
mod maintenance_git;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use girt::Repository;
use girt::retention::{
    MaintenanceCause, MaintenanceFailure, MaintenanceIsolation, MaintenanceProgress,
    MaintenanceReport, PackConsolidation, ReflogExpiryPolicy, RepackError, RepackLimits,
    RetentionPolicy, RetireCause,
};
use maintenance_git::git;
use rstest::rstest;

/// Two commits of one file each: two commits, two trees and two blobs.
const KEPT: u64 = 6;

#[rstest]
fn collection_reports_each_phase_in_order(#[values("files", "reftable")] refs: &str) {
    let root = repository(refs);
    let (policy, events) = recorded(everything_old());

    let report = collect(root.path(), &policy, &AtomicBool::new(false)).unwrap();

    assert_eq!(report.pruned.unwrap().deleted.len(), 1);
    let events = events.lock().unwrap();
    let scan = events
        .iter()
        .position(|event| !matches!(event, MaintenanceProgress::Scanning { .. }))
        .unwrap();
    let reflogs = report.expired.unwrap().changed.len() as u64;
    assert_eq!(reflogs, 1);
    let mut expected = vec![MaintenanceProgress::ExpiringReflogs { reflogs: (1, 1) }];
    expected.extend((0..=KEPT).map(|done| MaintenanceProgress::Packing {
        objects: (done, KEPT),
    }));
    expected.extend([0, KEPT].map(|done| MaintenanceProgress::Checking {
        objects: (done, KEPT),
    }));
    expected.extend([1, 2].map(|done| MaintenanceProgress::RetiringPacks { packs: (done, 2) }));
    expected.push(MaintenanceProgress::Pruning { objects: 1 });
    assert_eq!(events[scan..], expected);
}

#[test]
fn scanning_counts_every_reachable_object() {
    let root = repository("files");
    let (policy, events) = recorded(RetentionPolicy::default().with_recent_cutoff(cutoff()));

    let plan = Repository::open(root.path())
        .unwrap()
        .plan_retention(&policy, &AtomicBool::new(false));

    assert!(plan.is_complete());
    assert_eq!(plan.reachable.len() as u64, KEPT);
    let expected: Vec<_> = (1..=KEPT)
        .map(|objects| MaintenanceProgress::Scanning { objects })
        .collect();
    assert_eq!(events.lock().unwrap()[..KEPT as usize], expected);
}

/// Workers check runs of objects at the same time, and the counts must still rise.
#[rstest]
fn checking_counts_rise_to_the_total(#[values(1, 8)] threads: usize) {
    let root = many_files(3000);
    let policy = RetentionPolicy::default()
        .with_pack_consolidation(PackConsolidation::Always)
        .with_max_threads(threads);
    let (policy, events) = recorded(policy);

    collect(root.path(), &policy, &AtomicBool::new(false)).unwrap();

    let total = 3000 + 2;
    let events = events.lock().unwrap();
    let checked: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            MaintenanceProgress::Checking { objects } => Some(*objects),
            _ => None,
        })
        .collect();
    assert_eq!(checked.len(), 4);
    assert!(checked.is_sorted());
    assert_eq!(checked.first(), Some(&(0, total)));
    assert_eq!(checked.last(), Some(&(total, total)));
}

#[test]
fn an_observer_can_cancel_while_the_new_pack_is_written() {
    let root = repository("files");
    let before = pack_files(root.path());
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    let policy = everything_old().with_progress(move |event| {
        if matches!(event, MaintenanceProgress::Packing { .. }) {
            stop.store(true, Ordering::Relaxed);
        }
    });

    let failure = collect(root.path(), &policy, &cancel).unwrap_err();

    assert!(cancel.load(Ordering::Relaxed));
    let MaintenanceCause::Retire(retire) = failure.cause else {
        panic!("{:?}", failure.cause);
    };
    let RetireCause::Repack(cause) = retire.cause else {
        panic!("{:?}", retire.cause);
    };
    assert!(matches!(*cause, RepackError::Cancelled), "{cause:?}");
    assert!(failure.report.pruned.is_none());
    assert_eq!(pack_files(root.path()), before);
}

/// Unwinding out of pruning would leave a commit-graph that names the deleted commit.
#[test]
fn a_panicking_observer_does_not_interrupt_collection() {
    let root = repository("files");
    let path = root.path();
    let tree = text(git(path, &["rev-parse", "main^{tree}"], b""));
    let commit = text(git(path, &["commit-tree", &tree, "-m", "unreachable"], b""));
    git(path, &["update-ref", "refs/heads/gone", &commit], b"");
    git(path, &["commit-graph", "write", "--reachable"], b"");
    git(path, &["update-ref", "-d", "refs/heads/gone"], b"");
    make_old(&loose(path, &commit));
    let calls = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&calls);
    let policy = everything_old().with_progress(move |event| {
        if matches!(event, MaintenanceProgress::Pruning { .. }) {
            *counted.lock().unwrap() += 1;
            // Skips the panic hook, which would print a backtrace.
            std::panic::resume_unwind(Box::new("observer failed"));
        }
    });

    let report = collect(path, &policy, &AtomicBool::new(false)).unwrap();

    assert_eq!(report.pruned.unwrap().deleted.len(), 2);
    assert_eq!(*calls.lock().unwrap(), 1);
    git(path, &["commit-graph", "verify"], b"");
    git(path, &["fsck", "--strict"], b"");
}

#[test]
fn a_policy_with_an_observer_still_crosses_threads_and_unwinding() {
    fn check<T: Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe>(_: &T) {}
    check(&RetentionPolicy::default().with_progress(|_| {}));
}

struct Exclusive;
impl MaintenanceIsolation for Exclusive {
    type Guard = ();
    fn acquire(&mut self, _: &Repository) -> std::io::Result<()> {
        Ok(())
    }
}

fn collect(
    root: &Path,
    policy: &RetentionPolicy,
    cancel: &AtomicBool,
) -> Result<MaintenanceReport, MaintenanceFailure> {
    let limits = RepackLimits::default();
    Repository::open(root)
        .unwrap()
        .collect_garbage_with(&mut Exclusive, policy, limits, cancel)
}

fn recorded(policy: RetentionPolicy) -> (RetentionPolicy, Arc<Mutex<Vec<MaintenanceProgress>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let policy = policy.with_progress(move |event| seen.lock().unwrap().push(event));
    (policy, events)
}

/// Every phase has work: packs to consolidate, records to expire and an old loose object.
fn everything_old() -> RetentionPolicy {
    let expired = Some(i128::from(u32::MAX));
    RetentionPolicy::default()
        .with_recent_cutoff(cutoff())
        .with_pack_consolidation(PackConsolidation::Always)
        .with_reflog_expiry(ReflogExpiryPolicy::ClassifiedCutoffs {
            live_before: expired,
            disconnected_before: expired,
        })
}

fn cutoff() -> std::time::SystemTime {
    UNIX_EPOCH + Duration::from_secs(1000)
}

/// `main` with a pack for each of two commits, a reflog, and one unreachable loose blob.
fn repository(refs: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let format = format!("--ref-format={refs}");
    git(path, &["init", "--bare", "--template=", &format, "."], b"");
    git(path, &["config", "core.logAllRefUpdates", "true"], b"");
    let mut parent: Option<String> = None;
    for content in ["first", "second"] {
        let blob = text(git(
            path,
            &["hash-object", "-w", "--stdin"],
            content.as_bytes(),
        ));
        let entry = format!("100644 blob {blob}\tfile\n");
        let tree = text(git(path, &["mktree"], entry.as_bytes()));
        let mut args = vec!["commit-tree", tree.as_str(), "-m", content];
        if let Some(parent) = &parent {
            args.extend(["-p", parent]);
        }
        let commit = text(git(path, &args, b""));
        git(path, &["update-ref", "refs/heads/main", &commit], b"");
        let revs = [
            "pack-objects",
            "-q",
            "--revs",
            "--incremental",
            "objects/pack/pack",
        ];
        git(path, &revs, b"refs/heads/main\n");
        git(path, &["prune-packed"], b"");
        parent = Some(commit);
    }
    let unreachable = text(git(path, &["hash-object", "-w", "--stdin"], b"unreachable"));
    make_old(&loose(path, &unreachable));
    for file in pack_files(path) {
        make_old(&file);
    }
    root
}

/// One commit of `count` files, all in one pack.
fn many_files(count: usize) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--bare", "--template=", "."], b"");
    let mut stream =
        String::from("commit refs/heads/main\ncommitter A <a@example.com> 1 +0000\ndata 0\n");
    for number in 0..count {
        let content = format!("file {number}");
        write!(
            stream,
            "M 644 inline {number}\ndata {}\n{content}\n",
            content.len()
        )
        .unwrap();
    }
    git(root.path(), &["fast-import", "--quiet"], stream.as_bytes());
    root
}

fn make_old(path: &Path) {
    let old = UNIX_EPOCH + Duration::from_secs(1);
    fs::File::open(path).unwrap().set_modified(old).unwrap();
}

fn loose(root: &Path, id: &str) -> PathBuf {
    root.join("objects").join(&id[..2]).join(&id[2..])
}

fn pack_files(root: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(root.join("objects/pack")).unwrap();
    let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    paths
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap().trim().to_owned()
}
