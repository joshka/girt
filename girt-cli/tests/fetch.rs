//! `girt fetch` options leave the same refs and shallow boundaries as `git fetch`.
#![cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

// Every case starts after `old` was deleted, `main` advanced and `topic` was rewritten upstream.
#[rstest]
#[case::prune(&["--prune", "origin"])]
#[case::prune_by_default_remote(&["-p"])]
#[case::prune_within_a_refspec(&["--prune", "origin", "+refs/heads/o*:refs/remotes/origin/o*"])]
#[case::prune_outside_a_refspec(&["--prune", "origin", "+refs/heads/t*:refs/remotes/origin/t*"])]
#[case::one_branch(&["origin", "main"])]
#[case::one_branch_by_full_name(&["origin", "refs/heads/main"])]
#[case::two_branches(&["origin", "main", "topic"])]
#[case::explicit_destination(&["origin", "main:refs/remotes/copy/main"])]
#[case::a_tag(&["origin", "refs/tags/v1:refs/tags/v1"])]
#[case::everything_but_topic(&["origin", "refs/heads/*:refs/remotes/origin/*", "^refs/heads/topic"])]
#[case::forced_refspec(&["origin", "+topic:refs/remotes/origin/topic"])]
#[case::forced_by_option(&["--force", "origin", "topic:refs/remotes/origin/topic"])]
#[case::depth(&["--depth", "1", "origin", "main"])]
fn refs_match_git(#[case] args: &[&str]) {
    let fixture = Fixture::new();
    fixture.change_upstream();

    let girt = fixture.girt(&[&["--no-tags"], args].concat());
    let git = fixture.git("theirs", &[&["fetch", "-q", "--no-tags"], args].concat());

    assert!(girt.status.success(), "{girt:?}");
    assert!(git.status.success(), "{git:?}");
    assert_eq!(fixture.state("ours"), fixture.state("theirs"));
}

// `v1` is on `main` and `side` on a commit no branch reaches.
#[rstest]
#[case::followed("", &["origin"])]
#[case::a_branch_name_follows_none("", &["origin", "main"])]
#[case::a_destination_follows("", &["origin", "main:refs/remotes/copy/main"])]
#[case::none("", &["--no-tags", "origin"])]
#[case::all("", &["--tags", "origin"])]
#[case::all_with_a_branch("", &["--tags", "origin", "main"])]
#[case::all_with_a_depth("", &["--tags", "--depth", "1", "origin"])]
#[case::last_option_wins("", &["--tags", "--no-tags", "origin"])]
#[case::configured_none("--no-tags", &["origin"])]
#[case::configured_all("--tags", &["origin", "main"])]
#[case::option_over_configuration("--no-tags", &["--tags", "origin"])]
#[case::no_tags_over_configuration("--tags", &["--no-tags", "origin"])]
fn tags_match_git(#[case] configured: &str, #[case] args: &[&str]) {
    let fixture = Fixture::new();
    fixture.change_upstream();
    fixture.success("upstream", &["tag", "-a", "-m", "v2", "v2"]);
    fixture.success("upstream", &["switch", "-q", "--orphan", "side"]);
    fixture.success("upstream", &["commit", "-q", "--allow-empty", "-m", "side"]);
    fixture.success("upstream", &["tag", "side"]);
    fixture.success("upstream", &["switch", "-q", "main"]);
    fixture.success("upstream", &["branch", "-q", "-D", "side"]);
    if !configured.is_empty() {
        for repository in ["ours", "theirs"] {
            fixture.git(repository, &["config", "remote.origin.tagOpt", configured]);
        }
    }

    let girt = fixture.girt(args);
    let git = fixture.git("theirs", &[&["fetch", "-q"], args].concat());

    assert!(girt.status.success(), "{girt:?}");
    assert!(git.status.success(), "{git:?}");
    assert_eq!(fixture.state("ours"), fixture.state("theirs"));
}

#[test]
fn all_tags_need_no_configured_refspec() {
    let fixture = Fixture::new();
    for repository in ["ours", "theirs"] {
        fixture.success(
            repository,
            &["config", "--unset-all", "remote.origin.fetch"],
        );
    }

    let girt = fixture.girt(&["--tags", "origin"]);
    let git = fixture.git("theirs", &["fetch", "-q", "--tags", "origin"]);

    assert!(girt.status.success(), "{girt:?}");
    assert!(git.status.success(), "{git:?}");
    assert_eq!(fixture.state("ours"), fixture.state("theirs"));
}

#[test]
fn a_rewritten_branch_is_refused_without_force() {
    let fixture = Fixture::new();
    fixture.change_upstream();
    let args = ["origin", "topic:refs/remotes/origin/topic"];
    let before = fixture.state("ours");

    let girt = fixture.girt(&args);
    let git = fixture.git("theirs", &[&["fetch", "-q"][..], &args].concat());

    assert!(!girt.status.success(), "{girt:?}");
    assert!(!git.status.success(), "{git:?}");
    assert_eq!(fixture.state("ours"), before);
}

/// The configured refspec for `topic` has no `+`, so Git keeps `origin/topic` and fails. girt fails
/// too, but updates nothing.
#[test]
fn a_forced_refspec_does_not_force_the_configured_one() {
    let fixture = Fixture::new();
    fixture.change_upstream();
    for repository in ["ours", "theirs"] {
        let refspec = "refs/heads/topic:refs/remotes/origin/topic";
        fixture.git(repository, &["config", "remote.origin.fetch", refspec]);
    }
    let before = fixture.state("ours");

    let girt = fixture.girt(&["origin", "+topic:refs/remotes/copy/topic"]);
    let git = fixture.git(
        "theirs",
        &["fetch", "-q", "origin", "+topic:refs/remotes/copy/topic"],
    );

    assert!(!girt.status.success(), "{girt:?}");
    assert!(!git.status.success(), "{git:?}");
    assert_eq!(fixture.state("ours"), before);
    let kept = before.lines().find(|line| line.contains("origin/topic"));
    assert!(fixture.state("theirs").contains(kept.unwrap()));
}

#[test]
fn a_named_branch_the_remote_lacks_is_a_failure() {
    let fixture = Fixture::new();

    let girt = fixture.girt(&["origin", "absent"]);
    let git = fixture.git("theirs", &["fetch", "origin", "absent"]);

    assert_eq!(girt.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&girt.stderr);
    assert!(
        stderr.contains("remote has no refs/heads/absent"),
        "{stderr}"
    );
    assert!(!git.status.success());
}

#[test]
fn a_source_no_refspec_records_needs_a_destination() {
    let fixture = Fixture::new();

    let output = fixture.girt(&["origin", "refs/tags/v1"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("use <src>:<dst>"), "{stderr}");
}

#[rstest]
#[case::zero("--depth=0")]
#[case::negative("--depth=-1")]
#[case::text("--depth=x")]
fn an_invalid_depth_is_a_usage_error(#[case] depth: &str) {
    let fixture = Fixture::new();

    assert_eq!(fixture.girt(&[depth]).status.code(), Some(2));
    assert!(!fixture.git("theirs", &["fetch", depth]).status.success());
}

/// `clone --depth` tracks only the default branch. Plain paths ignore the depth, with Git's
/// warning; Git still tracks one branch there, while girt makes a full clone.
#[rstest]
#[case::file_url("file://", false)]
#[case::plain_path("", true)]
fn a_shallow_clone_matches_git(#[case] scheme: &str, #[case] ignored: bool) {
    let fixture = Fixture::new();
    let url = format!("{scheme}{}", fixture.root.join("upstream").display());

    let girt = run(
        env!("CARGO_BIN_EXE_girt"),
        &["clone", "--depth=1", &url, "girt-clone"],
        &fixture.root,
    );
    let git = run(
        "git",
        &["clone", "--depth=1", &url, "git-clone"],
        &fixture.root,
    );

    assert!(girt.status.success(), "{girt:?}");
    assert!(git.status.success(), "{git:?}");
    let warning = "warning: --depth is ignored in local clones; use file:// instead.";
    for output in [girt, git] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains(warning), ignored, "{stderr}");
    }
    let history = ["rev-list", "HEAD"];
    assert_eq!(
        fixture.success("girt-clone", &history),
        fixture.success("git-clone", &history)
    );
    if !ignored {
        assert_eq!(fixture.state("girt-clone"), fixture.state("git-clone"));
    }
}

/// An `upstream` with the branches `main`, `topic` and `old` and the tag `v1`, and two clones of
/// it without tags: girt fetches in `ours`, Git in `theirs`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Self {
            root: directory.path().to_owned(),
            _directory: directory,
        };
        for name in ["upstream", "ours", "theirs"] {
            fs::create_dir(fixture.root.join(name)).unwrap();
            fixture.success(name, &["init", "-q", "-b", "main", "--template=", "."]);
        }
        fixture.success("upstream", &["commit", "-q", "--allow-empty", "-m", "one"]);
        fixture.success("upstream", &["commit", "-q", "--allow-empty", "-m", "two"]);
        fixture.success("upstream", &["branch", "topic"]);
        fixture.success("upstream", &["branch", "old"]);
        fixture.success("upstream", &["tag", "v1"]);
        for name in ["ours", "theirs"] {
            fixture.success(name, &["remote", "add", "origin", "../upstream"]);
            fixture.success(name, &["fetch", "-q", "--no-tags"]);
        }
        fixture
    }

    fn change_upstream(&self) {
        self.success("upstream", &["branch", "-q", "-D", "old"]);
        self.success("upstream", &["branch", "-q", "-f", "topic", "main~1"]);
        self.success("upstream", &["switch", "-q", "topic"]);
        self.success(
            "upstream",
            &["commit", "-q", "--allow-empty", "-m", "topic"],
        );
        self.success("upstream", &["switch", "-q", "main"]);
        self.success(
            "upstream",
            &["commit", "-q", "--allow-empty", "-m", "three"],
        );
    }

    /// Every ref with its value, except the `origin/HEAD` only Git's fetch creates, and the
    /// shallow boundaries.
    fn state(&self, repo: &str) -> String {
        let format = "--format=%(refname) %(objectname)";
        let exclude = "--exclude=refs/remotes/origin/HEAD";
        let refs = self.success(repo, &["for-each-ref", format, exclude]);
        let shallow = fs::read_to_string(self.root.join(repo).join(".git/shallow"));
        refs + &shallow.unwrap_or_default()
    }

    fn girt(&self, args: &[&str]) -> Output {
        let args = [&["fetch"], args].concat();
        run(env!("CARGO_BIN_EXE_girt"), &args, &self.root.join("ours"))
    }

    fn success(&self, repo: &str, args: &[&str]) -> String {
        let output = self.git(repo, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn git(&self, repo: &str, args: &[&str]) -> Output {
        run("git", args, &self.root.join(repo))
    }
}

/// Runs a program with a fixed identity and none of the machine's configuration.
fn run(program: &str, args: &[&str], directory: &Path) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(directory)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Writer")
        .env("GIT_AUTHOR_EMAIL", "writer@example.com")
        .env("GIT_COMMITTER_NAME", "Writer")
        .env("GIT_COMMITTER_EMAIL", "writer@example.com")
        .env("GIT_AUTHOR_DATE", "@1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "@1700000000 +0000")
        .output()
        .unwrap()
}
