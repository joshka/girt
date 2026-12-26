//! `FetchOptions::with_tag_following` creates the same tags as `git fetch`, from a local path that
//! girt reads itself and through `git upload-pack`.
#![cfg(unix)]
#[path = "support/layout_git.rs"]
#[allow(dead_code)]
mod oracle;

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use girt::Repository;
use girt::transport::{ChildConnection, ConnectError, ConnectRequest, Connection, Transport};
use girt::workflow::{
    self, Environment, FetchOptions, FetchOutcome, TransferCallbacks, TransferError,
};
use rstest::rstest;

const MAIN: &str = "+refs/heads/main:refs/remotes/origin/main";

#[rstest]
#[case::one_branch(&[MAIN])]
#[case::every_branch(&["+refs/heads/*:refs/remotes/origin/*"])]
#[case::excluded_tags(&[MAIN, "^refs/tags/*"])]
#[case::one_tag(&["refs/tags/mid:refs/tags/mid"])]
#[case::no_destination(&["refs/heads/main"])]
fn followed_tags_match_git(
    #[case] refspecs: &[&str],
    #[values("sha1", "sha256")] format: &str,
    #[values("file", "mem")] scheme: &str,
) {
    let fixture = Fixture::new(format, scheme);

    fixture.fetch_and_compare(refspecs, None);
}

/// The first fetch follows nothing, so the tags' targets are stored already, but not the tags.
#[rstest]
fn tags_on_stored_history_are_followed(#[values("file", "mem")] scheme: &str) {
    let fixture = Fixture::new("sha1", scheme);
    fixture.girt(FetchOptions::new([MAIN]));
    git(
        &fixture.path("git"),
        &["fetch", "-q", "--no-tags", "origin", MAIN],
    );

    fixture.fetch_and_compare(&[MAIN], None);
}

#[rstest]
fn existing_tags_are_kept(#[values("file", "mem")] scheme: &str) {
    let fixture = Fixture::new("sha1", scheme);
    fixture.fetch_and_compare(&[MAIN], None);
    let source = fixture.path("source");
    git(&source, &["tag", "-f", "tip", "main~1"]);
    git(&source, &["commit", "-q", "--allow-empty", "-m", "four"]);

    fixture.fetch_and_compare(&[MAIN], None);
}

/// Only tags on the commits within the depth are followed, and the boundary stays.
#[rstest]
#[case::local("file", 1)]
#[case::upload_pack("mem", 1)]
#[case::upload_pack_deeper("mem", 2)]
fn depth_limits_followed_tags(
    #[case] scheme: &str,
    #[case] depth: u32,
    #[values("sha1", "sha256")] format: &str,
) {
    let fixture = Fixture::new(format, scheme);

    fixture.fetch_and_compare(&[MAIN], NonZeroU32::new(depth));

    let shallow = |name| std::fs::read(fixture.path(name).join(".git/shallow")).unwrap();
    assert_eq!(shallow("girt"), shallow("git"));
}

/// Git reports an error for a tag that can't exist beside a local one, and creates the others.
#[test]
fn tags_that_conflict_with_local_names_are_skipped() {
    let fixture = Fixture::new("sha1", "file");
    git(&fixture.path("source"), &["tag", "release/one", "main"]);
    git(&fixture.path("source"), &["tag", "nested", "main"]);
    for name in ["girt", "git"] {
        let directory = fixture.path(name);
        git(
            &directory,
            &["commit", "-q", "--allow-empty", "-m", "local"],
        );
        git(&directory, &["tag", "release"]);
        git(&directory, &["tag", "nested/one"]);
    }

    fixture.girt(FetchOptions::new([MAIN]).with_tag_following(true));
    let output = oracle::attempt(&fixture.path("git"), &["fetch", "-q", "origin", MAIN], b"");

    assert!(!output.status.success());
    assert_eq!(fixture.refs("girt"), fixture.refs("git"));
}

/// Tags that are up to date need no second request.
#[test]
fn repeated_fetch_changes_nothing() {
    let fixture = Fixture::new("sha1", "file");
    let options = FetchOptions::new([MAIN]).with_tag_following(true);
    fixture.girt(options.clone());

    assert!(fixture.girt(options).updated.is_empty());
}

/// `mid` is on a commit the first request brings, so it takes a second one.
#[test]
fn a_failed_tag_request_reports_what_was_fetched() {
    let fixture = Fixture::new("sha1", "mem");
    let repository = Repository::open(fixture.path("girt")).unwrap();
    let options = FetchOptions::new([MAIN]).with_tag_following(true);

    let error = workflow::fetch(
        &repository,
        "origin",
        &options,
        &Environment::default(),
        &mut OneConnection::default(),
    )
    .unwrap_err();

    let TransferError::Tags { outcome, source } = error else {
        panic!("unexpected failure: {error:?}");
    };
    assert!(matches!(*source, TransferError::Transport(_)));
    let updated: Vec<_> = outcome.updated.iter().map(|r| r.name.as_bytes()).collect();
    assert_eq!(
        updated,
        [&b"refs/remotes/origin/main"[..], b"refs/tags/tip"]
    );
    fixture.fetch_and_compare(&[MAIN], None);
}

/// `source`, with three commits on `main` and tags of each kind, and two empty repositories with
/// it as `origin`: `girt`, using `scheme`, and `git`.
struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new(format: &str, scheme: &str) -> Self {
        let fixture = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let init = ["init", "-q", "-b", "main", "--object-format", format];
        for name in ["source", "girt", "git"] {
            git(fixture.root.path(), &[&init[..], &[name]].concat());
        }
        let source = fixture.path("source");
        for name in ["one", "two", "three"] {
            std::fs::write(source.join(name), name).unwrap();
            git(&source, &["add", name]);
            git(&source, &["commit", "-q", "-m", name]);
        }
        git(&source, &["tag", "tip"]);
        git(&source, &["tag", "old", "main~2"]);
        git(&source, &["tag", "-a", "-m", "mid", "mid", "main~1"]);
        git(&source, &["tag", "-a", "-m", "outer", "outer", "mid"]);
        git(&source, &["tag", "tree", "main~1^{tree}"]);
        git(&source, &["tag", "-a", "-m", "blob", "blob", "main:two"]);
        git(&source, &["switch", "-q", "--orphan", "other"]);
        git(&source, &["commit", "-q", "--allow-empty", "-m", "other"]);
        git(&source, &["tag", "unrelated"]);
        git(&source, &["switch", "-q", "main"]);

        let path = source.display();
        let url = match scheme {
            "mem" => format!("mem::{path}"),
            _ => format!("file://{path}"),
        };
        let girt = fixture.path("girt");
        git(&girt, &["remote", "add", "origin", &url]);
        git(&girt, &["config", "protocol.mem.allow", "always"]);
        let url = format!("file://{path}");
        let git_repository = fixture.path("git");
        git(&git_repository, &["remote", "add", "origin", &url]);
        // Git also updates the references that configured refspecs name; girt only given ones.
        git(
            &git_repository,
            &["config", "--unset", "remote.origin.fetch"],
        );
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn fetch_and_compare(&self, refspecs: &[&str], depth: Option<NonZeroU32>) {
        let options = FetchOptions::new(refspecs)
            .with_tag_following(true)
            .with_depth(depth);
        self.girt(options);
        let depth = depth.map(|depth| format!("--depth={depth}"));
        let mut fetch = vec!["fetch", "-q"];
        fetch.extend(depth.as_deref());
        fetch.push("origin");
        fetch.extend(refspecs);
        git(&self.path("git"), &fetch);

        assert_eq!(self.refs("girt"), self.refs("git"));
        git(&self.path("girt"), &["fsck", "--strict"]);
    }

    fn girt(&self, options: FetchOptions) -> FetchOutcome {
        let repository = Repository::open(self.path("girt")).unwrap();
        workflow::fetch(
            &repository,
            "origin",
            &options,
            &Environment::default(),
            &mut UploadPack,
        )
        .unwrap()
    }

    /// Every ref with its value, except the `origin/HEAD` only Git's fetch creates.
    fn refs(&self, name: &str) -> String {
        let format = "--format=%(objectname) %(refname)";
        let exclude = "--exclude=refs/remotes/origin/HEAD";
        git(&self.path(name), &["for-each-ref", format, exclude])
    }
}

/// Serves `mem::<path>` with `git upload-pack`.
struct UploadPack;

impl TransferCallbacks for UploadPack {
    fn transport(&self, scheme: &[u8]) -> Option<Arc<dyn Transport>> {
        (scheme == b"mem").then(|| Arc::new(Self) as _)
    }
}

impl Transport for UploadPack {
    fn connect(&self, request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        let mut command = Command::new("git");
        if let Some(protocol) = request.protocol().git_protocol() {
            command.env("GIT_PROTOCOL", protocol);
        }
        let child = command
            .arg("upload-pack")
            .arg(String::from_utf8(request.address().to_vec()).unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(ConnectError::new)?;
        Ok(Box::new(ChildConnection::new(child)))
    }
}

/// Like [`UploadPack`], but only the first connection succeeds.
#[derive(Clone, Default)]
struct OneConnection {
    used: Arc<AtomicBool>,
}

impl TransferCallbacks for OneConnection {
    fn transport(&self, scheme: &[u8]) -> Option<Arc<dyn Transport>> {
        (scheme == b"mem").then(|| Arc::new(self.clone()) as _)
    }
}

impl Transport for OneConnection {
    fn connect(&self, request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        if self.used.swap(true, Ordering::Relaxed) {
            return Err(ConnectError::new(std::io::Error::other("connection lost")));
        }
        UploadPack.connect(request)
    }
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    String::from_utf8(oracle::git(directory, arguments, b"")).unwrap()
}
