//! `girt push` without arguments pushes the current branch where Git's configuration says.
#![cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[test]
fn a_plain_push_uses_the_configured_remote_and_branch() {
    let fixture = Fixture::new();
    fixture.git(&["config", "push.default", "upstream"]);
    fixture.git(&["config", "branch.main.remote", "origin"]);
    fixture.git(&["config", "branch.main.merge", "refs/heads/review"]);

    let output = fixture.girt(&["push"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"ok\trefs/heads/review\n");
    let pushed = fixture.git(&["--git-dir=../origin.git", "rev-parse", "refs/heads/review"]);
    assert_eq!(pushed, fixture.git(&["rev-parse", "HEAD"]));
}

#[test]
fn a_branch_without_an_upstream_is_not_pushed() {
    let fixture = Fixture::new();

    let output = fixture.girt(&["push"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refs/heads/main has no upstream branch"),
        "{stderr}"
    );
    assert_eq!(
        fixture.git(&["--git-dir=../origin.git", "for-each-ref"]),
        ""
    );
}

#[test]
fn a_remote_without_a_refspec_is_a_usage_error() {
    let fixture = Fixture::new();

    let output = fixture.girt(&["push", "origin"]);

    assert_eq!(output.status.code(), Some(2));
}

/// A repository with one commit on `main` and an empty remote named `origin`.
struct Fixture {
    _directory: tempfile::TempDir,
    local: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let local = directory.path().join("local");
        fs::create_dir(&local).unwrap();
        let fixture = Self {
            _directory: directory,
            local,
        };
        fixture.git(&["init", "-q", "--bare", "../origin.git"]);
        fixture.git(&["init", "-q", "-b", "main", "."]);
        fixture.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        fixture.git(&["remote", "add", "origin", "../origin.git"]);
        fixture
    }

    fn girt(&self, args: &[&str]) -> Output {
        run(env!("CARGO_BIN_EXE_girt"), args, &self.local)
    }

    fn git(&self, args: &[&str]) -> String {
        let output = run("git", args, &self.local);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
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
        .output()
        .unwrap()
}
