//! `girt commit-graph` writes files Git accepts and checks files Git wrote.
#[allow(dead_code)]
#[path = "../../tests/support/apply_git.rs"]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;
use support::git;
use tempfile::TempDir;

#[rstest]
fn git_accepts_what_girt_writes(#[values("sha1", "sha256")] format: &str) {
    let repo = repository(format);
    commit(repo.path(), "first");

    let written = stdout(&girt(repo.path(), &["commit-graph", "write"]));

    assert_eq!(fields(&written), ["1", "1"]);
    git(repo.path(), &["commit-graph", "verify"], b"");
    assert_eq!(
        stdout(&girt(repo.path(), &["commit-graph", "verify"])),
        "ok\n"
    );
}

#[test]
fn split_adds_a_layer_for_new_commits_only() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    girt(repo.path(), &["commit-graph", "write"]);
    commit(repo.path(), "second");
    commit(repo.path(), "third");

    let added = stdout(&girt(repo.path(), &["commit-graph", "write", "--split"]));
    let chain = fs::read(chain(repo.path())).unwrap();
    let repeated = stdout(&girt(repo.path(), &["commit-graph", "write", "--split"]));

    assert_eq!(fields(&added), ["2", "2"]);
    assert_eq!(repeated, "up to date\n");
    assert_eq!(fs::read(self::chain(repo.path())).unwrap(), chain);
    git(repo.path(), &["commit-graph", "verify"], b"");
}

#[test]
fn a_full_write_covers_an_earlier_chain() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    girt(repo.path(), &["commit-graph", "write", "--split"]);
    commit(repo.path(), "second");

    let written = stdout(&girt(repo.path(), &["commit-graph", "write"]));

    assert_eq!(fields(&written), ["2", "1"]);
    assert!(graph(repo.path()).exists());
    git(repo.path(), &["commit-graph", "verify"], b"");
}

/// Other users of a shared repository can read the files, as they can read Git's.
#[cfg(unix)]
#[test]
fn files_have_the_modes_git_gives_them() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    git(repo.path(), &["commit-graph", "write", "--reachable"], b"");
    let expected = mode(&graph(repo.path()));

    girt(repo.path(), &["commit-graph", "write"]);
    assert_eq!(mode(&graph(repo.path())), expected);

    commit(repo.path(), "second");
    girt(repo.path(), &["commit-graph", "write", "--split"]);
    let manifest = chain(repo.path());
    assert_eq!(mode(&manifest), expected);
    let layers = fs::read_dir(manifest.parent().unwrap()).unwrap();
    let modes: Vec<_> = layers.map(|entry| mode(&entry.unwrap().path())).collect();
    assert_eq!(modes, [expected; 3]);
}

#[test]
fn tags_reach_commits_and_other_objects_are_left_out() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    git(repo.path(), &["tag", "-a", "-m", "note", "v1"], b"");
    git(repo.path(), &["update-ref", "-d", "refs/heads/main"], b"");
    git(repo.path(), &["tag", "tree", "v1^{tree}"], b"");

    let written = stdout(&girt(repo.path(), &["commit-graph", "write"]));

    assert_eq!(fields(&written), ["1", "1"]);
}

/// Replacements change what a commit looks like, but the graph describes the stored commits.
#[test]
fn replaced_commits_are_indexed_as_stored() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    commit(repo.path(), "second");
    git(repo.path(), &["replace", "main", "main~1"], b"");

    let written = stdout(&girt(repo.path(), &["commit-graph", "write"]));

    assert_eq!(fields(&written), ["2", "1"]);
    assert_eq!(
        stdout(&girt(repo.path(), &["commit-graph", "verify"])),
        "ok\n"
    );
    git(
        repo.path(),
        &["--no-replace-objects", "commit-graph", "verify"],
        b"",
    );
}

/// Git writes the graph and says nothing.
#[test]
fn a_broken_reference_is_left_out_with_a_warning() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    let broken = format!("{}\n", "1".repeat(40));
    fs::write(repo.path().join("refs/heads/broken"), broken).unwrap();

    let output = girt(repo.path(), &["commit-graph", "write"]);

    assert_eq!(fields(&stdout(&output)), ["1", "1"]);
    let warning = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        warning.starts_with("warning: leaving out refs/heads/broken: "),
        "{warning}"
    );
}

/// Git also exits 0 without writing in each of these.
#[rstest]
#[case::no_commits(None, &[], "no reference reaches a commit")]
#[case::disabled(Some("first"), &["config", "core.commitGraph", "false"], "core.commitGraph is false")]
fn nothing_is_written_when_the_repository_gets_no_graph(
    #[case] message: Option<&str>,
    #[case] setup: &[&str],
    #[case] reason: &str,
) {
    let repo = repository("sha1");
    if let Some(message) = message {
        commit(repo.path(), message);
    }
    if !setup.is_empty() {
        git(repo.path(), setup, b"");
    }

    let output = girt(repo.path(), &["commit-graph", "write"]);

    assert_eq!(stdout(&output), "");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("warning: no commit-graph written: {reason}\n")
    );
    assert!(!graph(repo.path()).exists());
}

#[test]
fn a_shallow_repository_gets_no_graph() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    commit(repo.path(), "second");
    let tip = git(repo.path(), &["rev-parse", "main"], b"");
    fs::write(repo.path().join("shallow"), tip).unwrap();

    let output = girt(repo.path(), &["commit-graph", "write"]);

    assert_eq!(stdout(&output), "");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "warning: no commit-graph written: the repository is shallow\n"
    );
    assert!(!graph(repo.path()).exists());
}

#[test]
fn verify_reports_a_missing_graph() {
    let repo = repository("sha1");
    assert_eq!(
        stdout(&girt(repo.path(), &["commit-graph", "verify"])),
        "none\n"
    );
}

/// The checksum is checked even when `core.commitGraph` turns the graph off, as Git does.
#[rstest]
fn verify_refuses_a_damaged_graph(#[values("true", "false")] enabled: &str) {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    git(repo.path(), &["commit-graph", "write", "--reachable"], b"");
    git(repo.path(), &["config", "core.commitGraph", enabled], b"");
    let mut bytes = fs::read(graph(repo.path())).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::remove_file(graph(repo.path())).unwrap();
    fs::write(graph(repo.path()), bytes).unwrap();

    let output = girt(repo.path(), &["commit-graph", "verify"]);

    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(message.contains("reading the commit-graph"), "{message}");
}

#[test]
fn verify_refuses_a_graph_naming_a_missing_commit() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    let id = String::from_utf8(git(repo.path(), &["rev-parse", "main"], b"")).unwrap();
    git(repo.path(), &["commit-graph", "write", "--reachable"], b"");
    let (directory, file) = id.trim().split_at(2);
    fs::remove_file(repo.path().join("objects").join(directory).join(file)).unwrap();

    let output = girt(repo.path(), &["commit-graph", "verify"]);

    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(message.contains(id.trim()), "{message}");
}

/// A writer that already holds the lock keeps it, and the old graph stays.
#[test]
fn a_held_lock_is_not_stolen() {
    let repo = repository("sha1");
    commit(repo.path(), "first");
    girt(repo.path(), &["commit-graph", "write"]);
    let before = fs::read(graph(repo.path())).unwrap();
    commit(repo.path(), "second");
    let lock = graph(repo.path()).with_extension("lock");
    fs::write(&lock, "").unwrap();

    let output = girt(repo.path(), &["commit-graph", "write"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(lock.exists());
    assert_eq!(fs::read(graph(repo.path())).unwrap(), before);
}

#[test]
fn git_output_is_silent() {
    let repo = repository("sha1");
    commit(repo.path(), "first");

    let written = girt(repo.path(), &["--git", "commit-graph", "write"]);
    assert!(graph(repo.path()).exists());
    let verified = girt(repo.path(), &["--git", "commit-graph", "verify"]);

    for output in [written, verified] {
        assert_eq!(stdout(&output), "");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    }
}

/// Git says nothing about a repository without commits or a reference to a missing object.
#[test]
fn git_output_hides_warnings_git_does_not_give() {
    let repo = repository("sha1");
    let broken = format!("{}\n", "1".repeat(40));
    fs::write(repo.path().join("refs/heads/broken"), broken).unwrap();

    let output = girt(repo.path(), &["--git", "commit-graph", "write"]);

    assert_eq!(stdout(&output), "");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

fn repository(format: &str) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let format = format!("--object-format={format}");
    let args = ["init", "--bare", "--template=", "-b", "main", &format, "."];
    git(root.path(), &args, b"");
    root
}

/// Adds an empty commit to `main`.
fn commit(repo: &Path, message: &str) {
    let tree = text(git(repo, &["mktree"], b""));
    let parent = text(git(
        repo,
        &["for-each-ref", "--format=%(objectname)", "refs/heads/main"],
        b"",
    ));
    let mut args = vec!["commit-tree", &tree, "-m", message];
    if !parent.is_empty() {
        args.extend(["-p", &parent]);
    }
    let id = text(git(repo, &args, b""));
    git(repo, &["update-ref", "refs/heads/main", &id], b"");
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap().trim().to_owned()
}

fn graph(repo: &Path) -> PathBuf {
    repo.join("objects/info/commit-graph")
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn chain(repo: &Path) -> PathBuf {
    repo.join("objects/info/commit-graphs/commit-graph-chain")
}

/// The commit and layer counts that follow the checksum.
fn fields(line: &str) -> Vec<&str> {
    line.split_whitespace().skip(1).collect()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn girt(repo: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_girt"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", repo.join("absent-config"))
        .args(args)
        .output()
        .unwrap()
}
