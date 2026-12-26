//! `girt remote remove`, `get-url` and `set-url` leave the config and refs `git remote` leaves.
#![cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

/// Each case is extra setup in a clone whose `origin` has the branches `main` and `topic`.
#[rstest]
#[case::plain(&[])]
#[case::branch_settings(&[
    "config branch.main.description text",
    "config branch.main.rebase true",
    "config branch.topic.pushRemote origin",
    "config branch.other.remote elsewhere",
    "config remote.pushDefault origin",
])]
#[case::another_remote_writes_the_same_refs(&[
    "config remote.two.url two",
    "config remote.two.fetch +refs/heads/*:refs/remotes/origin/*",
])]
#[case::one_branch(&[
    "config --replace-all remote.origin.fetch +refs/heads/main:refs/remotes/origin/main",
    "symbolic-ref -d refs/remotes/origin/HEAD",
])]
#[case::excluded_branch(&["config --add remote.origin.fetch ^refs/heads/topic"])]
#[case::outside_remotes(&[
    "config --replace-all remote.origin.fetch +refs/heads/*:refs/heads/imported/*",
    "update-ref refs/heads/imported/main HEAD",
])]
#[case::symbolic_ref_to_a_branch(&[
    "symbolic-ref refs/remotes/origin/alias refs/heads/main",
])]
#[case::packed(&["pack-refs --all"])]
#[case::no_refspec(&["config --unset-all remote.origin.fetch"])]
fn remove_matches_git(#[values("files", "reftable")] format: &str, #[case] setup: &[&str]) {
    let fixture = Fixture::new(format);
    for command in setup {
        let args: Vec<_> = command.split(' ').collect();
        fixture.git("girt", &args);
        fixture.git("git", &args);
    }

    success(&fixture.girt(&["remote", "remove", "origin"]));
    fixture.git("git", &["remote", "remove", "origin"]);

    assert_eq!(fixture.state("girt"), fixture.state("git"));
    fixture.git("girt", &["fsck", "--strict"]);
}

#[rstest]
fn remove_deletes_reflogs(#[values("files", "reftable")] format: &str) {
    let fixture = Fixture::new(format);
    let logs = || fixture.git("girt", &["reflog", "list"]);
    assert!(logs().contains("refs/remotes/origin/"));

    success(&fixture.girt(&["remote", "remove", "origin"]));

    assert_eq!(logs(), "HEAD\nrefs/heads/main\n");
}

/// A held ref lock stops the deletion. The remote stays configured, so a second try can finish.
#[test]
fn a_failed_removal_can_be_repeated() {
    let fixture = Fixture::new("files");
    let before = fixture.state("girt");
    let lock = fixture.path("girt/.git/refs/remotes/origin/main.lock");
    fs::write(&lock, "").unwrap();

    let failed = fixture.girt(&["remote", "remove", "origin"]);

    failure(&failed, "the remote is still configured");
    assert_eq!(fixture.state("girt"), before);
    fs::remove_file(lock).unwrap();
    success(&fixture.girt(&["remote", "remove", "origin"]));
    fixture.git("git", &["remote", "remove", "origin"]);
    assert_eq!(fixture.state("girt"), fixture.state("git"));
}

#[rstest]
#[case::fetch(&[])]
#[case::push(&["--push"])]
#[case::all(&["--all"])]
#[case::all_push(&["--push", "--all"])]
fn get_url_matches_git(
    #[case] flags: &[&str],
    #[values(false, true)] push_url: bool,
    #[values("insteadOf", "pushInsteadOf")] rewrite: &str,
) {
    let fixture = Fixture::new("files");
    fixture.git("girt", &["config", "remote.origin.url", "short:one"]);
    fixture.git("girt", &["config", "--add", "remote.origin.url", "two"]);
    if push_url {
        fixture.git("girt", &["config", "remote.origin.pushurl", "short:push"]);
    }
    let key = format!("url.https://example.com/.{rewrite}");
    fixture.git("girt", &["config", &key, "short:"]);

    let args = [&["remote", "get-url"], flags, &["origin"]].concat();
    assert_eq!(success(&fixture.girt(&args)), fixture.git("girt", &args));
}

#[rstest]
#[case::only_url(&["origin", "new"])]
#[case::add(&["--add", "origin", "new"])]
#[case::new_push_url(&["--push", "origin", "new"])]
#[case::add_push(&["--push", "--add", "origin", "new"])]
fn set_url_matches_git(#[case] args: &[&str]) {
    let fixture = Fixture::new("files");

    success(&fixture.girt(&[&["remote", "set-url"], args].concat()));
    fixture.git("git", &[&["remote", "set-url"], args].concat());

    assert_eq!(fixture.state("girt"), fixture.state("git"));
}

#[rstest]
#[case::replace(&["origin", "new", "a.b"], &["origin", "new", "^a\\.b$"])]
#[case::delete(&["--delete", "origin", "a.b"], &["--delete", "origin", "^a\\.b$"])]
fn set_url_selects_an_exact_url(#[case] girt: &[&str], #[case] git: &[&str]) {
    let fixture = Fixture::new("files");
    for repository in ["girt", "git"] {
        fixture.git(repository, &["config", "--add", "remote.origin.url", "aXb"]);
        fixture.git(repository, &["config", "--add", "remote.origin.url", "a.b"]);
    }

    success(&fixture.girt(&[&["remote", "set-url"], girt].concat()));
    fixture.git("git", &[&["remote", "set-url"], git].concat());

    assert_eq!(fixture.state("girt"), fixture.state("git"));
}

#[rstest]
#[case::remove(&["remove", "absent"], "removing remote absent")]
#[case::get_url(&["get-url", "absent"], "no such remote `absent`")]
#[case::set_url(&["set-url", "absent", "new"], "changing the URL of remote absent")]
#[case::ambiguous(&["set-url", "two", "new"], "remote two has 2 URLs")]
#[case::unknown_old_url(&["set-url", "two", "new", "none"], "no URL `none`")]
#[case::unknown_deleted_url(&["set-url", "--delete", "two", "none"], "no URL `none`")]
#[case::only_url(&["set-url", "--delete", "one", "a"], "not deleting the only URL")]
fn a_refused_edit_changes_nothing(#[case] args: &[&str], #[case] message: &str) {
    let fixture = Fixture::new("files");
    for repository in ["girt", "git"] {
        fixture.git(repository, &["config", "remote.one.url", "a"]);
        fixture.git(repository, &["config", "remote.two.url", "a"]);
        fixture.git(repository, &["config", "--add", "remote.two.url", "b"]);
    }
    let before = fixture.state("girt");

    let output = fixture.girt(&[&["remote"], args].concat());

    failure(&output, message);
    assert_eq!(fixture.state("girt"), before);
    assert!(!fixture.path("girt/.git/config.lock").exists());
}

/// Two identical clones, `girt` and `git`, of a repository with the branches `main` and `topic`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new(ref_format: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Self {
            root: directory.path().to_owned(),
            _directory: directory,
        };
        fixture.git(".", &["init", "-q", "-b", "main", "source"]);
        fixture.git("source", &["commit", "-q", "--allow-empty", "-m", "one"]);
        fixture.git("source", &["branch", "topic"]);
        let ref_format = format!("--ref-format={ref_format}");
        for name in ["girt", "git"] {
            fixture.git(".", &["clone", "-q", &ref_format, "source", name]);
            fixture.git(
                name,
                &[
                    "update-ref",
                    "-m",
                    "fetch",
                    "refs/remotes/origin/topic",
                    "HEAD",
                ],
            );
        }
        fixture
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// The local settings and refs. Empty config sections, which girt leaves behind, don't count.
    fn state(&self, repository: &str) -> [String; 2] {
        [
            self.git(repository, &["config", "list", "--local"]),
            self.git(
                repository,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname) %(symref)",
                ],
            ),
        ]
    }

    fn girt(&self, args: &[&str]) -> Output {
        run(env!("CARGO_BIN_EXE_girt"), args, &self.path("girt"))
    }

    fn git(&self, directory: &str, args: &[&str]) -> String {
        success(&run("git", args, &self.path(directory)))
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

fn success(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn failure(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains(message), "{stderr}");
}
