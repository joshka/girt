//! Fetches from a local path into shallow repositories, compared with `git fetch` from the same
//! path. girt reads the source itself; Git runs upload-pack.
#[path = "support/layout_git.rs"]
#[allow(dead_code)]
mod oracle;

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use girt::fetch::{
    FetchError, FetchLimits, FetchWorkflowError, KnownHistory, LocalFetchObserver,
    LocalFetchRequest, receive_local,
};
use girt::transport::TransportControl;
use girt::workflow::{self, Environment, FetchOptions, NoCallbacks, TransferError};
use girt::{ObjectId, PackLimits, Repository};
use rstest::rstest;

const REFSPEC: &str = "+refs/heads/main:refs/remotes/origin/main";

#[rstest]
#[case::unchanged(|_: &Fixture| ())]
#[case::new_commits(|fixture: &Fixture| {
    fixture.commit("four");
    fixture.commit("five");
})]
#[case::merge_of_older_history(|fixture: &Fixture| {
    // `old` leaves main below the boundary.
    git(&fixture.source(), &["switch", "-q", "-c", "old", "main~2"]);
    fixture.commit("old");
    git(&fixture.source(), &["switch", "-q", "main"]);
    git(&fixture.source(), &["merge", "-q", "-m", "merge", "old"]);
})]
fn existing_boundary_stays(#[case] change: fn(&Fixture), #[values("sha1", "sha256")] format: &str) {
    let fixture = Fixture::new(format);
    change(&fixture);

    fixture.fetch_and_compare(REFSPEC, None);
}

#[rstest]
#[case::unchanged(|_: &Fixture| ())]
#[case::new_commits(|fixture: &Fixture| {
    fixture.commit("four");
    fixture.commit("five");
})]
fn depth_one_adds_a_boundary(
    #[case] change: fn(&Fixture),
    #[values("sha1", "sha256")] format: &str,
) {
    let fixture = Fixture::new(format);
    change(&fixture);

    fixture.fetch_and_compare(REFSPEC, NonZeroU32::new(1));
}

#[test]
fn depth_one_cuts_every_requested_branch() {
    let fixture = Fixture::new("sha1");
    git(&fixture.source(), &["branch", "old", "main~1"]);
    git(
        &fixture.source(),
        &["switch", "-q", "-c", "topic", "main~2"],
    );
    fixture.commit("topic");

    fixture.fetch_and_compare("+refs/heads/*:refs/remotes/origin/*", NonZeroU32::new(1));
}

#[test]
fn a_new_boundary_counts_against_the_limit() {
    let fixture = Fixture::new("sha1");
    fixture.commit("four");
    let limits = FetchLimits::default().with_max_shallow_roots(1);

    let error = workflow::fetch(
        &Repository::open(fixture.root.path().join("girt")).unwrap(),
        "origin",
        &FetchOptions::new([REFSPEC])
            .with_depth(NonZeroU32::new(1))
            .with_fetch_limits(limits),
        &Environment::default(),
        &mut NoCallbacks,
    )
    .unwrap_err();

    let TransferError::Fetch(error) = error else {
        panic!("unexpected failure: {error:?}");
    };
    assert!(matches!(
        *error,
        FetchWorkflowError::Transfer(FetchError::Limit("shallow roots"))
    ));
}

/// Ignoring the destination's history still keeps its boundaries, here one the new history never
/// reaches.
#[test]
fn unrelated_history_is_received_without_known_objects() {
    let fixture = Fixture::new("sha1");
    git(&fixture.source(), &["switch", "-q", "--orphan", "other"]);
    fixture.commit("other");
    let tip = |name: &str| -> ObjectId {
        let id = git(&fixture.source(), &["rev-parse", name]);
        id.trim().parse().unwrap()
    };
    let (main, other) = (tip("main"), tip("other"));
    let destination = Repository::open(fixture.root.path().join("girt")).unwrap();
    let objects = destination.objects_with(PackLimits::default()).unwrap();
    let cancel = AtomicBool::new(false);
    let limits = FetchLimits::default();
    let known = KnownHistory::new(&objects, &[main], limits, &cancel)
        .unwrap()
        .only_when_all_wants_known();

    let received = receive_local(
        fixture.source(),
        |_| vec![other],
        LocalFetchRequest::new(limits).with_known(&known),
        TransportControl::new(&cancel),
        LocalFetchObserver::default(),
    )
    .unwrap();

    assert_eq!(received.shallow_roots(), [main]);
    assert_eq!(received.object_count(), 3);
}

/// `source` with three commits, and two clones of it at depth one: `girt` and `git`.
struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new(format: &str) -> Self {
        let fixture = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let init = [
            "init",
            "-q",
            "-b",
            "main",
            "--object-format",
            format,
            "source",
        ];
        git(fixture.root.path(), &init);
        for name in ["one", "two", "three"] {
            fixture.commit(name);
        }
        let url = format!("file://{}", fixture.source().display());
        for name in ["girt", "git"] {
            git(
                fixture.root.path(),
                &["clone", "-q", "--depth=1", &url, name],
            );
        }
        fixture
    }

    fn source(&self) -> PathBuf {
        self.root.path().join("source")
    }

    /// Commits a new file called `name` in the source's current branch.
    fn commit(&self, name: &str) {
        std::fs::write(self.source().join(name), name).unwrap();
        git(&self.source(), &["add", name]);
        git(&self.source(), &["commit", "-q", "-m", name]);
    }

    fn fetch_and_compare(&self, refspec: &str, depth: Option<NonZeroU32>) {
        let ours = self.root.path().join("girt");
        let theirs = self.root.path().join("git");

        workflow::fetch(
            &Repository::open(&ours).unwrap(),
            "origin",
            &FetchOptions::new([refspec]).with_depth(depth),
            &Environment::default(),
            &mut NoCallbacks,
        )
        .unwrap();
        let depth = depth.map(|depth| format!("--depth={depth}"));
        let mut fetch = vec!["fetch", "-q", "--no-tags"];
        fetch.extend(depth.as_deref());
        fetch.extend(["origin", refspec]);
        git(&theirs, &fetch);

        let boundaries = |path: &Path| {
            let file = std::fs::read_to_string(path.join(".git/shallow")).unwrap();
            let mut lines: Vec<String> = file.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(boundaries(&ours), boundaries(&theirs));
        let history = ["rev-list", "--all"];
        assert_eq!(git(&ours, &history), git(&theirs, &history));
        git(&ours, &["fsck", "--strict"]);
    }
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    String::from_utf8(oracle::git(directory, arguments, b"")).unwrap()
}
