//! `CloneOptions::with_depth` compared with `git clone --depth`, from a `file://` URL that girt
//! reads itself and through `git upload-pack`.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/layout_git.rs"]
#[allow(dead_code)]
mod oracle;

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use girt::Repository;
use girt::clone::BranchSelection;
use girt::config::ConfigInputs;
use girt::fetch::ObjectFilter;
use girt::refs::RefName;
use girt::transport::{ChildConnection, ConnectError, ConnectRequest, Connection, Transport};
use girt::workflow::{
    self, CloneOptions, CloneOutcome, Environment, FetchOptions, TransferCallbacks, TransferError,
};
use rstest::rstest;

#[rstest]
#[case::local("file", 1, None)]
#[case::local_branch("file", 1, Some("topic"))]
#[case::upload_pack("mem", 1, None)]
#[case::upload_pack_branch("mem", 1, Some("topic"))]
#[case::upload_pack_deeper("mem", 2, None)]
#[case::upload_pack_past_the_root("mem", 9, None)]
fn shallow_clone_matches_git(
    #[case] scheme: &str,
    #[case] depth: u32,
    #[case] branch: Option<&str>,
    #[values("sha1", "sha256")] format: &str,
) {
    let fixture = Fixture::new(format);

    fixture.girt(scheme, depth, branch);
    fixture.git(depth, branch);

    let (girt, git) = (fixture.path("girt"), fixture.path("git"));
    let refs = [
        "for-each-ref",
        "--format=%(objectname) %(refname) %(symref)",
    ];
    for command in [
        &refs[..],
        &["symbolic-ref", "HEAD"],
        &["rev-list", "--all"],
        &["rev-parse", "--is-shallow-repository"],
        &["status", "--porcelain"],
        &["config", "--get-regexp", "^branch"],
    ] {
        assert_eq!(run(&girt, command), run(&git, command), "{command:?}");
    }
    let shallow = |clone: &Path| std::fs::read(clone.join(".git/shallow")).unwrap_or_default();
    assert_eq!(shallow(&girt), shallow(&git));
    run(&girt, &["fsck", "--strict"]);
}

/// A server that supports filters leaves out blobs too; a checkout then fetches its own.
#[rstest]
fn filtered_shallow_clone_matches_git(
    #[values(false, true)] checkout: bool,
    #[values(1, 2)] depth: u32,
) {
    let fixture = Fixture::new("sha1");
    let source = fixture.path("source");
    for key in ["uploadpack.allowFilter", "uploadpack.allowAnySHA1InWant"] {
        run(&source, &["config", key, "true"]);
    }

    let options = CloneOptions::default()
        .with_depth(NonZeroU32::new(depth))
        .with_filter(ObjectFilter::BlobNone)
        .with_checkout(checkout);
    let outcome = fixture.girt_with("mem", &options);
    let git_depth = format!("--depth={depth}");
    let url = fixture.url("file");
    let mut clone = vec!["clone", "-q", "--filter=blob:none", &git_depth];
    clone.extend((!checkout).then_some("--no-checkout"));
    clone.extend([url.as_str(), "git"]);
    run(fixture.root.path(), &clone);

    assert!(outcome.filter_applied);
    let (girt, git) = (fixture.path("girt"), fixture.path("git"));
    for command in [
        &["for-each-ref"][..],
        &["rev-list", "--objects", "--missing=print", "--all"],
    ] {
        assert_eq!(run(&girt, command), run(&git, command), "{command:?}");
    }
    let shallow = |clone: &Path| std::fs::read(clone.join(".git/shallow")).unwrap();
    assert_eq!(shallow(&girt), shallow(&git));
}

/// A filter excuses only objects that a partial clone recorded as promised.
#[test]
fn a_filter_does_not_hide_a_damaged_boundary() {
    let fixture = Fixture::new("sha1");
    fixture.git(1, None);
    let git = fixture.path("git");
    let blob = run(&git, &["rev-parse", "HEAD:three"]);
    let blob = blob.trim();
    let packs = git.join(".git/objects/pack");
    let pack = std::fs::read_dir(&packs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "pack")
        })
        .unwrap();
    let pack = std::fs::read(pack).unwrap();
    std::fs::remove_dir_all(&packs).unwrap();
    oracle::git(&git, &["unpack-objects", "-q"], &pack);
    std::fs::remove_file(git.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();

    let error = workflow::fetch(
        &Repository::open(&git).unwrap(),
        "origin",
        &FetchOptions::new(["refs/heads/topic:refs/remotes/origin/topic"])
            .with_depth(NonZeroU32::new(1))
            .with_filter(ObjectFilter::BlobNone),
        &Environment::default(),
        &mut UploadPack,
    )
    .unwrap_err();

    let TransferError::FetchFinish(error) = error else {
        panic!("unexpected failure: {error:?}");
    };
    assert!(error.report.references.is_empty());
    assert!(!error.report.shallow_published);
}

/// A later `git fetch` in either clone brings the same branch and stays shallow, also when the
/// branch was rewound.
#[rstest]
fn shallow_clone_fetches_only_its_branch(
    #[values("file", "mem")] scheme: &str,
    #[values(false, true)] rewind: bool,
) {
    let fixture = Fixture::new("sha1");
    fixture.girt(scheme, 1, None);
    fixture.git(1, None);
    let source = fixture.path("source");
    if rewind {
        run(&source, &["reset", "-q", "--hard", "main~1"]);
    }
    run(&source, &["commit", "-q", "--allow-empty", "-m", "four"]);
    run(&source, &["branch", "later"]);

    let (girt, git) = (fixture.path("girt"), fixture.path("git"));
    run(
        &girt,
        &["config", "remote.origin.url", &fixture.url("file")],
    );
    for clone in [&girt, &git] {
        run(clone, &["fetch", "-q"]);
    }

    let refs = [
        "for-each-ref",
        "--format=%(objectname) %(refname) %(symref)",
    ];
    assert_eq!(run(&girt, &refs), run(&git, &refs));
}

#[test]
fn unfetched_branches_do_not_hide_origin_head() {
    let fixture = Fixture::new("sha1");
    run(&fixture.path("source"), &["branch", "head/topic"]);

    fixture.girt("file", 1, None);
    fixture.git(1, None);

    let origin_head = ["symbolic-ref", "refs/remotes/origin/HEAD"];
    assert_eq!(
        run(&fixture.path("girt"), &origin_head),
        run(&fixture.path("git"), &origin_head)
    );
}

/// Git picks a branch at the same commit; girt keeps the detached HEAD, as in a full clone.
#[test]
fn detached_head_is_cloned_without_a_branch() {
    let fixture = Fixture::new("sha1");
    let source = fixture.path("source");
    run(&source, &["checkout", "-q", "--detach", "main~1"]);

    fixture.girt("file", 1, None);

    let clone = fixture.path("girt");
    let head = ["rev-parse", "HEAD"];
    assert_eq!(run(&clone, &head), run(&source, &head));
    assert_eq!(run(&clone, &["rev-list", "--count", "HEAD"]), "1\n");
    assert_eq!(run(&clone, &["branch", "-r"]), "");
}

#[test]
fn empty_remote_is_cloned() {
    let fixture = Fixture::new("sha1");
    let source = fixture.path("source");
    std::fs::remove_dir_all(&source).unwrap();
    run(fixture.root.path(), &["init", "-q", "source"]);

    let outcome = fixture.girt("file", 1, None);
    fixture.git(1, None);

    assert!(outcome.checkout.is_none());
    let config = ["config", "--local", "--get-regexp", "^(remote|branch)"];
    assert_eq!(
        run(&fixture.path("girt"), &config),
        run(&fixture.path("git"), &config)
    );
    assert!(!fixture.path("girt").join(".git/shallow").exists());
}

/// `source`, with three commits on `main` and a `topic` branch, tagged at each commit.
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
        run(fixture.root.path(), &init);
        let source = fixture.path("source");
        for name in ["one", "two", "three"] {
            std::fs::write(source.join(name), name).unwrap();
            run(&source, &["add", name]);
            run(&source, &["commit", "-q", "-m", name]);
            run(&source, &["tag", "-a", "-m", name, name]);
        }
        run(&source, &["tag", "tip"]);
        run(&source, &["switch", "-q", "-c", "topic", "main~1"]);
        run(&source, &["commit", "-q", "--allow-empty", "-m", "topic"]);
        run(&source, &["tag", "on-topic"]);
        run(&source, &["switch", "-q", "main"]);
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn url(&self, scheme: &str) -> String {
        let source = self.path("source");
        match scheme {
            "mem" => format!("mem::{}", source.display()),
            _ => format!("file://{}", source.display()),
        }
    }

    fn girt(&self, scheme: &str, depth: u32, branch: Option<&str>) -> CloneOutcome {
        let selection = match branch {
            Some(branch) => {
                BranchSelection::Branch(RefName::new(format!("refs/heads/{branch}")).unwrap())
            }
            None => BranchSelection::Default,
        };
        let options = CloneOptions::default()
            .with_depth(NonZeroU32::new(depth))
            .with_selection(selection);
        self.girt_with(scheme, &options)
    }

    fn girt_with(&self, scheme: &str, options: &CloneOptions) -> CloneOutcome {
        workflow::clone_with(
            &self.url(scheme),
            self.path("girt"),
            options,
            &ConfigInputs::default(),
            &Environment::default().with("GIT_ALLOW_PROTOCOL", "file:mem"),
            &mut UploadPack,
        )
        .unwrap()
    }

    fn git(&self, depth: u32, branch: Option<&str>) {
        let depth = format!("--depth={depth}");
        let branch = branch.map(|branch| format!("--branch={branch}"));
        let url = self.url("file");
        let mut clone = vec!["clone", "-q", &depth];
        clone.extend(branch.as_deref());
        clone.extend([url.as_str(), "git"]);
        run(self.root.path(), &clone);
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

fn run(directory: &Path, arguments: &[&str]) -> String {
    String::from_utf8(oracle::git(directory, arguments, b"")).unwrap()
}
