//! Compares the destination of a plain push with `git push --dry-run --porcelain`.
#![cfg(unix)]
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use girt::push::{RejectionOrigin, Status};
use girt::refs::RefName;
use girt::workflow::{Environment, PushDestination, PushDestinationError, push_destination};
use girt::{ObjectId, Repo, Repository};
use rstest::rstest;

#[rstest]
#[case::simple_with_its_upstream(&[("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/main")])]
#[case::simple_spelled_out(&[("push.default", "simple"), ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/main")])]
#[case::simple_to_another_remote(&[("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/other"), ("remote.pushDefault", "fork")])]
#[case::simple_to_push_default_without_upstream(&[("remote.pushDefault", "fork")])]
#[case::push_remote_before_push_default(&[("push.default", "current"), ("branch.main.pushRemote", "fork"), ("remote.pushDefault", "origin")])]
#[case::push_default_before_branch_remote(&[("push.default", "current"), ("remote.pushDefault", "fork"), ("branch.main.remote", "origin")])]
#[case::last_push_remote(&[("push.default", "current"), ("branch.main.pushRemote", "origin"), ("branch.main.pushRemote", "fork")])]
#[case::last_branch_remote(&[("push.default", "current"), ("branch.main.remote", "origin"), ("branch.main.remote", "fork")])]
#[case::current_uses_origin(&[("push.default", "current")])]
#[case::current_ignores_the_upstream_name(&[("push.default", "current"), ("branch.main.remote", "fork"), ("branch.main.merge", "refs/heads/other")])]
#[case::last_push_default_value(&[("push.default", "nothing"), ("push.default", "current")])]
#[case::upstream(&[("push.default", "upstream"), ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/other")])]
#[case::tracking(&[("push.default", "tracking"), ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/other")])]
#[case::upstream_that_is_a_tag(&[("push.default", "upstream"), ("branch.main.remote", "origin"), ("branch.main.merge", "refs/tags/t")])]
#[case::mirror_turned_off(&[("push.default", "current"), ("remote.origin.mirror", "false")])]
fn destination_matches_git(#[case] config: &[(&str, &str)]) {
    let fixture = Fixture::new();
    fixture.configure(config);

    let destination = fixture.destination().unwrap();

    assert_eq!(fixture.describe(&destination), fixture.git_destination());
}

#[rstest]
#[case::simple_without_upstream(&[], |error: &PushDestinationError| matches!(error, PushDestinationError::NoUpstream { .. }))]
#[case::simple_without_merge(&[("branch.main.remote", "origin")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoUpstream { .. }))]
#[case::simple_without_branch_remote(&[("branch.main.merge", "refs/heads/main")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoUpstream { .. }))]
#[case::simple_with_another_name(&[("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/other")], |error: &PushDestinationError| matches!(error, PushDestinationError::UpstreamNameDiffers { upstream, .. } if upstream == b"refs/heads/other"))]
#[case::invalid_default_before_a_valid_one(&[("push.default", "garbage"), ("push.default", "current")], |error: &PushDestinationError| matches!(error, PushDestinationError::InvalidDefault(_)))]
#[case::invalid_mirror_before_a_valid_one(&[("push.default", "current"), ("remote.origin.mirror", "garbage"), ("remote.origin.mirror", "false")], |error: &PushDestinationError| matches!(error, PushDestinationError::Several { .. }))]
#[case::simple_with_a_short_name(&[("branch.main.remote", "origin"), ("branch.main.merge", "main")], |error: &PushDestinationError| matches!(error, PushDestinationError::UpstreamNameDiffers { .. }))]
#[case::simple_with_an_empty_name(&[("branch.main.remote", "origin"), ("branch.main.merge", "")], |error: &PushDestinationError| matches!(error, PushDestinationError::UpstreamNameDiffers { .. }))]
#[case::repeated_identical_upstream(&[("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/main"), ("branch.main.merge", "refs/heads/main")], |error: &PushDestinationError| matches!(error, PushDestinationError::MultipleUpstreams { .. }))]
#[case::upstream_repeated(&[("push.default", "upstream"), ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/main"), ("branch.main.merge", "refs/heads/other")], |error: &PushDestinationError| matches!(error, PushDestinationError::MultipleUpstreams { .. }))]
#[case::upstream_unset(&[("push.default", "upstream")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoUpstream { .. }))]
#[case::upstream_without_branch_remote(&[("push.default", "upstream"), ("branch.main.merge", "refs/heads/other")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoUpstream { .. }))]
#[case::upstream_on_another_remote(&[("push.default", "upstream"), ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/other"), ("remote.pushDefault", "fork")], |error: &PushDestinationError| matches!(error, PushDestinationError::NotUpstreamRemote { remote, .. } if remote == "fork"))]
#[case::nothing(&[("push.default", "nothing")], |error: &PushDestinationError| matches!(error, PushDestinationError::Disabled))]
#[case::wrong_case(&[("push.default", "Current")], |error: &PushDestinationError| matches!(error, PushDestinationError::InvalidDefault(value) if value == b"Current"))]
#[case::empty_default(&[("push.default", "")], |error: &PushDestinationError| matches!(error, PushDestinationError::InvalidDefault(value) if value.is_empty()))]
#[case::empty_push_remote(&[("push.default", "current"), ("branch.main.pushRemote", "")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoRemote))]
#[case::empty_push_default(&[("push.default", "current"), ("remote.pushDefault", "")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoRemote))]
#[case::empty_branch_remote(&[("push.default", "current"), ("branch.main.remote", "")], |error: &PushDestinationError| matches!(error, PushDestinationError::NoRemote))]
fn refuses_where_git_refuses(
    #[case] config: &[(&str, &str)],
    #[case] expected: fn(&PushDestinationError) -> bool,
) {
    let fixture = Fixture::new();
    fixture.configure(config);

    let error = fixture.destination().unwrap_err();

    assert!(expected(&error), "{error:?}");
    let git = fixture.git_push();
    assert!(!git.status.success(), "{git:?}");
}

#[rstest]
#[case::matching(&[("push.default", "matching")], |error: &PushDestinationError| matches!(error, PushDestinationError::Several { .. }))]
#[case::push_refspecs(&[("push.default", "current"), ("remote.origin.push", "refs/heads/main:refs/heads/x")], |error: &PushDestinationError| matches!(error, PushDestinationError::Several { .. }))]
#[case::mirror(&[("push.default", "current"), ("remote.origin.mirror", "true")], |error: &PushDestinationError| matches!(error, PushDestinationError::Several { .. }))]
#[case::path(&[("push.default", "current"), ("branch.main.remote", "../fork.git")], |error: &PushDestinationError| matches!(error, PushDestinationError::RemoteNotConfigured { name } if name == b"../fork.git"))]
#[case::this_repository(&[("push.default", "current"), ("branch.main.remote", ".")], |error: &PushDestinationError| matches!(error, PushDestinationError::RemoteNotConfigured { name } if name == b"."))]
fn refuses_what_girt_does_not_support(
    #[case] config: &[(&str, &str)],
    #[case] expected: fn(&PushDestinationError) -> bool,
) {
    let fixture = Fixture::new();
    fixture.configure(config);

    let error = fixture.destination().unwrap_err();

    assert!(expected(&error), "{error:?}");
}

/// Git looks for `other` among the remote's branches and tags.
#[test]
fn an_upstream_without_its_full_name_is_refused() {
    let fixture = Fixture::new();
    fixture.configure(&[
        ("push.default", "upstream"),
        ("branch.main.remote", "origin"),
        ("branch.main.merge", "other"),
    ]);

    let error = fixture.destination().unwrap_err();

    assert!(
        matches!(&error, PushDestinationError::InvalidUpstream(name) if name == b"other"),
        "{error:?}"
    );
}

#[test]
fn the_only_remote_is_used_whatever_its_name() {
    let fixture = Fixture::new();
    fixture.git(&["remote", "remove", "origin"]);
    fixture.configure(&[("push.default", "current")]);

    let destination = fixture.destination().unwrap();

    assert_eq!(destination.remote, "fork");
    assert_eq!(fixture.describe(&destination), fixture.git_destination());
}

#[test]
fn several_remotes_without_origin_have_no_default() {
    let fixture = Fixture::new();
    fixture.git(&["remote", "add", "third", "../fork.git"]);
    fixture.git(&["remote", "remove", "origin"]);
    fixture.configure(&[("push.default", "current")]);

    let error = fixture.destination().unwrap_err();

    assert!(matches!(error, PushDestinationError::NoRemote), "{error:?}");
    assert!(!fixture.git_push().status.success());
}

#[test]
fn a_branch_name_with_a_slash_keeps_its_configuration() {
    let fixture = Fixture::new();
    fixture.git(&["switch", "-qc", "a/b"]);
    fixture.configure(&[
        ("branch.a/b.remote", "fork"),
        ("branch.a/b.merge", "refs/heads/a/b"),
    ]);

    let destination = fixture.destination().unwrap();

    assert_eq!(destination.expected, None);
    assert_eq!(fixture.describe(&destination), fixture.git_destination());
}

#[test]
fn detached_and_unborn_heads_have_nothing_to_push() {
    let fixture = Fixture::new();
    fixture.configure(&[("push.default", "current")]);
    fixture.git(&["checkout", "-q", "--detach"]);
    let detached = fixture.destination().unwrap_err();
    let git_detached = fixture.git_push();
    fixture.git(&["switch", "-q", "--orphan", "new"]);
    let unborn = fixture.destination().unwrap_err();

    assert!(matches!(detached, PushDestinationError::DetachedHead));
    assert!(!git_detached.status.success());
    assert!(
        matches!(&unborn, PushDestinationError::Unborn(name) if *name == branch("new")),
        "{unborn:?}"
    );
    assert!(!fixture.git_push().status.success());
}

#[test]
fn without_a_fetch_refspec_the_push_can_only_create() {
    let fixture = Fixture::new();
    fixture.git(&["config", "--unset-all", "remote.origin.fetch"]);
    fixture.configure(&[("push.default", "current")]);

    let destination = fixture.destination().unwrap();
    let report = fixture.repo().push_current_branch().unwrap();

    assert_eq!(destination.tracking, None);
    assert_eq!(destination.expected, None);
    assert_eq!(
        report.refs[0].rejection_origin,
        Some(RejectionOrigin::ExpectedValue)
    );
}

#[test]
fn pushing_updates_the_remote_and_its_tracking_reference() {
    let fixture = Fixture::new();
    fixture.configure(&[("push.default", "current")]);

    let report = fixture.repo().push_current_branch().unwrap();

    assert!(report.all_succeeded(), "{report:?}");
    let head = fixture.rev_parse("HEAD");
    assert_eq!(fixture.rev_parse("refs/remotes/origin/main"), head);
    assert_eq!(fixture.remote_value("origin", "refs/heads/main"), head);
    let again = fixture.repo().push_current_branch().unwrap();
    assert!(again.all_succeeded(), "{again:?}");
}

#[test]
fn a_stale_tracking_reference_rejects_the_push() {
    let fixture = Fixture::new();
    fixture.configure(&[("push.default", "current")]);
    // Someone else moves `main` on the remote to a commit this repository has not fetched as
    // `origin/main`. The update would still be a fast-forward.
    let middle = fixture.commit("middle");
    let tracking = fixture.rev_parse("refs/remotes/origin/main");
    fixture.git(&["push", "-q", "../origin.git", "main"]);
    fixture.git(&[
        "update-ref",
        "refs/remotes/origin/main",
        &tracking.to_string(),
    ]);
    fixture.commit("tip");

    let report = fixture.repo().push_current_branch().unwrap();

    assert!(
        matches!(report.refs[0].status, Some(Status::Rejected(_))),
        "{report:?}"
    );
    assert_eq!(
        report.refs[0].rejection_origin,
        Some(RejectionOrigin::ExpectedValue)
    );
    assert_eq!(fixture.remote_value("origin", "refs/heads/main"), middle);
}

/// A repository on `main`, one commit ahead of the remotes `origin` and `fork`.
///
/// Both remotes have `main`, and `origin` also has `other`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join("local")).unwrap();
        let fixture = Self {
            _directory: directory,
            root,
        };
        fixture.git(&["init", "-q", "--bare", "../origin.git"]);
        fixture.git(&["init", "-q", "--bare", "../fork.git"]);
        fixture.git(&["init", "-q", "-b", "main", "."]);
        fixture.commit("first");
        fixture.git(&["remote", "add", "origin", "../origin.git"]);
        fixture.git(&["remote", "add", "fork", "../fork.git"]);
        fixture.git(&["push", "-q", "origin", "main", "main:other"]);
        fixture.git(&["push", "-q", "fork", "main"]);
        fixture.commit("second");
        fixture
    }

    fn configure(&self, config: &[(&str, &str)]) {
        for (key, value) in config {
            self.git(&["config", "--add", key, value]);
        }
    }

    fn commit(&self, message: &str) -> ObjectId {
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.rev_parse("HEAD")
    }

    fn destination(&self) -> Result<PushDestination, PushDestinationError> {
        push_destination(&Repository::open(self.local()).unwrap())
    }

    fn repo(&self) -> Repo {
        let environment = Environment::default()
            .with("GIT_CONFIG_NOSYSTEM", "1")
            .with("GIT_COMMITTER_NAME", "Pusher")
            .with("GIT_COMMITTER_EMAIL", "pusher@example.com");
        Repo::new(Repository::open(self.local()).unwrap()).with_environment(environment)
    }

    /// The destination as Git's porcelain output describes a push: URL, `<src>:<dst>`, and
    /// whether the remote already has the reference.
    fn describe(&self, destination: &PushDestination) -> (String, String, bool) {
        assert_eq!(destination.new, self.rev_parse("HEAD"));
        if let Some(tracking) = &destination.tracking {
            let tracking = String::from_utf8(tracking.as_bytes().to_vec()).unwrap();
            let read = self.run(&["rev-parse", "-q", "--verify", &tracking]);
            assert_eq!(destination.expected, id(&read));
        }
        let name = |name: &RefName| String::from_utf8(name.as_bytes().to_vec()).unwrap();
        (
            format!("../{}.git", destination.remote),
            format!(
                "{}:{}",
                name(&destination.branch),
                name(&destination.destination)
            ),
            destination.expected.is_some(),
        )
    }

    fn git_destination(&self) -> (String, String, bool) {
        let output = self.git_push();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<_> = text.lines().collect();
        let [url, update, "Done"] = lines[..] else {
            panic!("one update expected: {text}");
        };
        let fields: Vec<_> = update.split('\t').collect();
        (
            url.strip_prefix("To ").unwrap().to_owned(),
            fields[1].to_owned(),
            fields[0] != "*",
        )
    }

    fn git_push(&self) -> Output {
        self.run(&["push", "--dry-run", "--porcelain"])
    }

    fn remote_value(&self, remote: &str, name: &str) -> ObjectId {
        let directory = format!("--git-dir=../{remote}.git");
        self.git(&[&directory, "rev-parse", name])
    }

    fn rev_parse(&self, revision: &str) -> ObjectId {
        self.git(&["rev-parse", revision])
    }

    /// Runs a Git command that must succeed and reads its output as an ID, if it is one.
    fn git(&self, args: &[&str]) -> ObjectId {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        id(&output).unwrap_or(ObjectId::null(girt::ObjectFormat::Sha1))
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Writer")
            .env("GIT_AUTHOR_EMAIL", "writer@example.com")
            .env("GIT_COMMITTER_NAME", "Writer")
            .env("GIT_COMMITTER_EMAIL", "writer@example.com")
            .current_dir(self.local())
            .args(args)
            .output()
            .unwrap()
    }

    fn local(&self) -> PathBuf {
        self.root.join("local")
    }
}

fn branch(name: &str) -> RefName {
    RefName::branch(name).unwrap()
}

fn id(output: &Output) -> Option<ObjectId> {
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}
