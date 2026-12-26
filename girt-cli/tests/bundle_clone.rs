//! `girt clone` names the directory for a bundle file as `git clone` does.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Path;
use std::process::Command;

use rstest::rstest;

#[rstest]
#[case::worktree(&["clone", "../repo.bundle"], "repo/.git/HEAD")]
#[case::without_the_suffix(&["clone", "../repo"], "repo/.git/HEAD")]
#[case::bare(&["clone", "--bare", "../repo.bundle"], "repo.git/HEAD")]
fn the_directory_drops_the_suffix(#[case] args: &[&str], #[case] head: &str) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for name in ["source", "ours", "theirs"] {
        std::fs::create_dir(root.join(name)).unwrap();
    }
    let source = root.join("source");
    run("git", &["init", "-q", "-b", "main"], &source);
    run(
        "git",
        &["commit", "-q", "--allow-empty", "-m", "one"],
        &source,
    );
    run(
        "git",
        &["bundle", "create", "-q", "../repo.bundle", "--all"],
        &source,
    );

    run(env!("CARGO_BIN_EXE_girt"), args, &root.join("ours"));
    run("git", args, &root.join("theirs"));

    let read = |clone: &str| std::fs::read(root.join(clone).join(head)).unwrap();
    assert_eq!(read("ours"), read("theirs"));
}

/// Runs a program with a fixed identity and none of the machine's configuration.
fn run(program: &str, args: &[&str], directory: &Path) {
    let output = Command::new(program)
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
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
