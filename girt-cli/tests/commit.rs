//! `girt commit` and `girt index write-tree` record what `git commit` and `git write-tree` do.
#![cfg(unix)]
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

#[rstest]
#[case::plain(&["-m", "Subject"], &[])]
#[case::paragraphs(&["-m", "Subject", "-m", "Body\n"], &[])]
#[case::empty_first_paragraph(&["-m", "", "-m", "Body"], &[])]
#[case::untidy(&["-m", "  \n\nSubject  \n\n\n\n# kept\nBody\t\n\n"], &[])]
#[case::non_ascii(&["-m", "Grüße"], &[])]
#[case::verbatim(&["-m", "Subject  \n\n\n"], &[("commit.cleanup", "verbatim")])]
#[case::strip(&["-m", "Subject\n; dropped\n# kept"], &[("commit.cleanup", "strip"), ("core.commentChar", ";")])]
#[case::author_from_config(&["-m", "Subject"], &[("author.name", "Configured"), ("author.email", "c@example.com")])]
fn commits_like_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] args: &[&str],
    #[case] config: &[(&str, &str)],
) {
    let pair = Pair::new(format);
    for (key, value) in config {
        pair.both(&["config", key, value]);
    }

    // The first commit is a root, and the second has a parent.
    for content in ["one\n", "two\n"] {
        pair.write("dir/file", content);
        pair.both(&["add", "."]);

        let girt = pair.girt(&[&["commit"], args].concat());
        success(&pair.git(&pair.theirs, &[&["commit", "-q"], args].concat()));

        let ours = pair.rev_parse(&pair.ours, "HEAD");
        assert_eq!(success(&girt), ours);
        assert_eq!(ours, pair.rev_parse(&pair.theirs, "HEAD"));
    }
    let reflog = |repo| success(&pair.git(repo, &["reflog", "show", "main"]));
    assert_eq!(reflog(&pair.ours), reflog(&pair.theirs));
    assert_eq!(success(&pair.git(&pair.ours, &["status", "-s"])), "");
}

#[test]
fn a_detached_head_moves_without_a_branch() {
    let pair = Pair::new("sha1");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);
    pair.both(&["commit", "-qm", "one"]);
    pair.both(&["checkout", "-q", "--detach"]);
    pair.write("file", "two\n");
    pair.both(&["add", "."]);

    success(&pair.girt(&["commit", "-m", "two"]));
    success(&pair.git(&pair.theirs, &["commit", "-qm", "two"]));

    let head = pair.rev_parse(&pair.ours, "HEAD");
    assert_eq!(head, pair.rev_parse(&pair.theirs, "HEAD"));
    assert_ne!(head, pair.rev_parse(&pair.ours, "main"));
}

#[rstest]
#[case::unborn_branch(false)]
#[case::unchanged_tree(true)]
fn nothing_staged_needs_allow_empty(#[case] committed: bool) {
    let pair = Pair::new("sha1");
    if committed {
        pair.write("file", "one\n");
        pair.both(&["add", "."]);
        pair.both(&["commit", "-qm", "one"]);
    }

    let refused = pair.girt(&["commit", "-m", "empty"]);
    let git_refused = pair.git(&pair.theirs, &["commit", "-qm", "empty"]);
    success(&pair.girt(&["commit", "-m", "empty", "--allow-empty"]));
    success(&pair.git(&pair.theirs, &["commit", "-qm", "empty", "--allow-empty"]));

    assert!(!git_refused.status.success());
    failure(&refused, "nothing staged to commit");
    assert_eq!(
        pair.rev_parse(&pair.ours, "HEAD"),
        pair.rev_parse(&pair.theirs, "HEAD")
    );
}

#[test]
fn an_intent_to_add_file_is_not_staged() {
    let pair = Pair::new("sha1");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);
    pair.both(&["commit", "-qm", "one"]);
    pair.write("new", "new\n");
    pair.both(&["add", "-N", "new"]);

    let refused = pair.girt(&["commit", "-m", "two"]);

    failure(&refused, "nothing staged to commit");
    assert!(
        !pair
            .git(&pair.theirs, &["commit", "-qm", "two"])
            .status
            .success()
    );
}

#[rstest]
#[case::commit(&["commit", "-m", "merge"], &["commit", "-m", "merge"])]
#[case::write_tree(&["index", "write-tree"], &["write-tree"])]
fn a_conflict_is_refused(#[case] girt: &[&str], #[case] git: &[&str]) {
    let pair = Pair::new("sha1");
    pair.conflict();

    let refused = pair.girt(girt);

    failure(&refused, "unmerged path");
    assert!(!pair.git(&pair.theirs, git).status.success());
}

#[test]
fn an_unfinished_merge_is_refused() {
    let pair = Pair::new("sha1");
    pair.conflict();
    pair.write("file", "resolved\n");
    pair.both(&["add", "."]);
    let before = pair.rev_parse(&pair.ours, "HEAD");

    let refused = pair.girt(&["commit", "-m", "merge"]);

    failure(&refused, "finish or abort the current repository operation");
    assert_eq!(pair.rev_parse(&pair.ours, "HEAD"), before);
}

#[rstest]
#[case::signing("commit.gpgSign", "true", "commit.gpgSign")]
#[case::encoding("i18n.commitEncoding", "latin1", "i18n.commitEncoding")]
#[case::cleanup("commit.cleanup", "bogus", "commit.cleanup")]
fn a_setting_that_changes_the_commit_is_refused(
    #[case] key: &str,
    #[case] value: &str,
    #[case] message: &str,
) {
    let pair = Pair::new("sha1");
    pair.both(&["config", key, value]);
    pair.write("file", "one\n");
    pair.both(&["add", "."]);

    let refused = pair.girt(&["commit", "-m", "one"]);

    failure(&refused, message);
    assert!(
        !pair
            .git(&pair.ours, &["rev-parse", "-q", "--verify", "HEAD"])
            .status
            .success()
    );
}

#[rstest]
#[case::commit(&["commit", "-m", "one"])]
#[case::write_tree(&["index", "write-tree"])]
fn another_index_file_is_refused(#[case] args: &[&str]) {
    let pair = Pair::new("sha1");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);

    let mut command = Command::new("env");
    command
        .args(["GIT_INDEX_FILE=other", env!("CARGO_BIN_EXE_girt")])
        .args(args);
    let refused = run(&mut command, &pair.ours);

    failure(&refused, "GIT_INDEX_FILE is set");
}

#[test]
fn a_blank_message_is_refused() {
    let pair = Pair::new("sha1");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);

    let refused = pair.girt(&["commit", "-m", " \n"]);

    failure(&refused, "message is empty");
    assert!(
        !pair
            .git(&pair.theirs, &["commit", "-qm", " \n"])
            .status
            .success()
    );
}

#[test]
fn a_failing_pre_commit_hook_stops_the_commit() {
    let pair = Pair::new("sha1");
    pair.hook("pre-commit", "exit 3");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);

    let refused = pair.girt(&["commit", "-m", "one"]);

    failure(&refused, "pre-commit");
    assert!(
        !pair
            .git(&pair.theirs, &["commit", "-qm", "one"])
            .status
            .success()
    );
}

#[test]
fn what_a_pre_commit_hook_stages_is_left_staged_with_a_warning() {
    let pair = Pair::new("sha1");
    pair.hook("pre-commit", "echo made > made; git add made");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);

    let output = pair.girt(&["commit", "-m", "one"]);

    success(&output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("a hook changed the index"), "{stderr}");
    assert_eq!(success(&pair.git(&pair.ours, &["status", "-s"])), "A  made");
}

/// The commit exists by then, so its ID is still printed.
#[test]
fn an_index_that_a_post_commit_hook_breaks_is_a_warning() {
    let pair = Pair::new("sha1");
    pair.hook("post-commit", "echo broken > .git/index");
    pair.write("file", "one\n");
    pair.both(&["add", "."]);

    let output = pair.girt(&["commit", "-m", "one"]);

    assert_eq!(success(&output), pair.rev_parse(&pair.ours, "HEAD"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("a hook changed the index"), "{stderr}");
}

#[rstest]
fn write_tree_prints_gits_tree(#[values("sha1", "sha256")] format: &str) {
    let pair = Pair::new(format);
    let empty = pair.girt(&["index", "write-tree"]);
    let git_empty = pair.git(&pair.theirs, &["write-tree"]);
    pair.write("dir/file", "one\n");
    pair.write("top", "two\n");
    pair.both(&["add", "."]);

    let staged = pair.girt(&["index", "write-tree"]);

    assert_eq!(success(&empty), success(&git_empty));
    assert_eq!(
        success(&staged),
        success(&pair.git(&pair.theirs, &["write-tree"]))
    );
}

/// Two repositories prepared alike: girt commits in `ours`, Git in `theirs`.
struct Pair {
    _directory: tempfile::TempDir,
    ours: PathBuf,
    theirs: PathBuf,
}

impl Pair {
    fn new(format: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let pair = Self {
            ours: directory.path().join("ours"),
            theirs: directory.path().join("theirs"),
            _directory: directory,
        };
        fs::create_dir(&pair.ours).unwrap();
        fs::create_dir(&pair.theirs).unwrap();
        let format = format!("--object-format={format}");
        pair.both(&["init", "-q", "-b", "main", "--template=", &format, "."]);
        pair
    }

    /// Leaves both repositories in a merge with a conflict in `file`.
    fn conflict(&self) {
        self.write("file", "base\n");
        self.both(&["add", "."]);
        self.both(&["commit", "-qm", "base"]);
        self.both(&["switch", "-qc", "side"]);
        self.write("file", "side\n");
        self.both(&["commit", "-qam", "side"]);
        self.both(&["switch", "-q", "main"]);
        self.write("file", "main\n");
        self.both(&["commit", "-qam", "main"]);
        for repo in [&self.ours, &self.theirs] {
            assert!(!self.git(repo, &["merge", "-q", "side"]).status.success());
        }
    }

    fn write(&self, path: &str, content: &str) {
        for repo in [&self.ours, &self.theirs] {
            let path = repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
    }

    fn hook(&self, name: &str, script: &str) {
        for repo in [&self.ours, &self.theirs] {
            let hooks = repo.join(".git/hooks");
            fs::create_dir_all(&hooks).unwrap();
            fs::write(hooks.join(name), format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(hooks.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn both(&self, args: &[&str]) {
        success(&self.git(&self.ours, args));
        success(&self.git(&self.theirs, args));
    }

    fn girt(&self, args: &[&str]) -> Output {
        run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(args),
            &self.ours,
        )
    }

    fn git(&self, repo: &Path, args: &[&str]) -> Output {
        run(Command::new("git").args(args), repo)
    }

    fn rev_parse(&self, repo: &Path, revision: &str) -> String {
        success(&self.git(repo, &["rev-parse", revision]))
    }
}

/// Runs a command with fixed identities and dates, and none of the machine's configuration.
fn run(command: &mut Command, directory: &Path) -> Output {
    command
        .current_dir(directory)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "user.name")
        .env("GIT_CONFIG_VALUE_0", "Writer")
        .env("GIT_CONFIG_KEY_1", "user.email")
        .env("GIT_CONFIG_VALUE_1", "writer@example.com")
        .env("GIT_AUTHOR_DATE", "@1700000000 +0130")
        .env("GIT_COMMITTER_DATE", "@1700000060 -0200")
        .output()
        .unwrap()
}

/// Standard output without its final newline.
fn success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .trim_end()
        .to_owned()
}

fn failure(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains(message), "{stderr}");
}
