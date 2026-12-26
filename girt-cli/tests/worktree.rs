//! `girt worktree add` checks out what `git worktree add` checks out.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

/// Both commands take the same arguments, in separate copies of one repository.
#[rstest]
#[case::named_after_the_directory(&["new"])]
#[case::existing_branch_named_after_the_directory(&["topic"])]
#[case::existing_branch(&["new", "topic"])]
#[case::commit(&["new", "main~1"])]
#[case::tag(&["new", "v1"])]
#[case::full_branch_name(&["new", "refs/heads/topic"])]
#[case::detached(&["--detach", "new"])]
#[case::detached_branch(&["--detach", "new", "topic"])]
#[case::new_branch(&["-b", "made", "new"])]
#[case::new_branch_from_a_tag(&["-b", "made", "new", "v1"])]
#[case::missing_parent(&["a/b/new", "topic"])]
fn add_matches_git(#[case] args: &[&str]) {
    let fixture = Fixture::new();

    let output = success(&fixture.girt(&[&["worktree", "add"], args].concat()));
    fixture.git("git", &[&["worktree", "add", "-q"], args].concat());

    let path = args
        .iter()
        .find(|arg| arg.contains("new") || **arg == "topic")
        .unwrap();
    let state = |repository: &str| fixture.state(repository, path);
    assert_eq!(state("girt"), state("git"));
    let added = fs::canonicalize(fixture.path("girt").join(path)).unwrap();
    assert!(output.starts_with(added.to_str().unwrap()), "{output}");
}

#[rstest]
#[case::branch_in_use(&["new", "main"], "is in use by the worktree at")]
#[case::unknown(&["new", "absent"], "absent")]
#[case::existing_new_branch(&["-b", "topic", "new"], "creating the branch topic")]
#[case::invalid_branch(&["-b", "a..b", "new"], "not a valid branch name")]
#[case::existing_path(&["file", "topic"], "already exists")]
fn a_refused_add_changes_nothing(#[case] args: &[&str], #[case] message: &str) {
    let fixture = Fixture::new();
    let before = fixture.git("girt", &["for-each-ref"]);

    let ours = fixture.girt(&[&["worktree", "add"], args].concat());
    let theirs = fixture.run("git", "git", &[&["worktree", "add"], args].concat());

    let stderr = String::from_utf8_lossy(&ours.stderr);
    assert!(!ours.status.success());
    assert!(stderr.contains(message), "{stderr}");
    assert!(!theirs.status.success());
    assert_eq!(fixture.git("girt", &["for-each-ref"]), before);
    assert!(!fixture.path("girt/new").exists());
    assert!(!fixture.path("girt/.git/worktrees").exists());
}

/// Settings from the user's own configuration apply, as they do to `girt checkout`.
#[test]
fn a_failed_filter_leaves_a_worktree_that_can_be_filled() {
    let fixture = Fixture::new();
    fs::write(fixture.path("girt/.git/info/attributes"), "file filter=f\n").unwrap();
    let config = fixture.path("home/.gitconfig");
    fs::write(&config, "[filter \"f\"]\nsmudge = false\nrequired = true\n").unwrap();

    let failed = fixture.girt(&["worktree", "add", "new", "topic"]);

    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success());
    assert!(stderr.contains("the worktree is registered"), "{stderr}");
    assert!(!fixture.path("girt/new/file").exists());
    fs::write(&config, "[filter \"f\"]\nsmudge = tr a-z A-Z\n").unwrap();
    success(&fixture.run(env!("CARGO_BIN_EXE_girt"), "girt/new", &["reset", "--hard"]));
    assert_eq!(fs::read(fixture.path("girt/new/file")).unwrap(), b"TOPIC\n");
}

/// The same repository twice, as `girt` and `git`, with the branches `main` and `topic` and the
/// annotated tag `v1`.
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
        fs::create_dir(fixture.path("home")).unwrap();
        for repository in ["girt", "git"] {
            fixture.git(".", &["init", "-q", "-b", "main", repository]);
            fixture.commit(repository, "one\n");
            fixture.git(repository, &["tag", "-a", "-m", "v1", "v1"]);
            fixture.git(repository, &["switch", "-qc", "topic"]);
            fixture.commit(repository, "topic\n");
            fixture.git(repository, &["switch", "-q", "main"]);
            fixture.commit(repository, "two\n");
        }
        fixture
    }

    fn commit(&self, repository: &str, text: &str) {
        fs::write(self.path(repository).join("file"), text).unwrap();
        self.git(repository, &["add", "file"]);
        self.git(repository, &["commit", "-qm", text]);
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// Branches with their reflogs, and the new worktree's `HEAD`, status and file.
    fn state(&self, repository: &str, worktree: &str) -> [String; 5] {
        let added = format!("{repository}/{worktree}");
        [
            self.git(repository, &["for-each-ref"]),
            self.git(repository, &["log", "-g", "--branches", "--format=%gd %gs"]),
            self.git(
                &added,
                &["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"],
            ),
            self.git(&added, &["status", "--porcelain", "--ignored"]),
            fs::read_to_string(self.path(&added).join("file")).unwrap(),
        ]
    }

    fn girt(&self, args: &[&str]) -> Output {
        self.run(env!("CARGO_BIN_EXE_girt"), "girt", args)
    }

    fn git(&self, directory: &str, args: &[&str]) -> String {
        success(&self.run("git", directory, args))
    }

    /// Runs a program with a fixed identity and none of the machine's configuration.
    fn run(&self, program: &str, directory: &str, args: &[&str]) -> Output {
        Command::new(program)
            .args(args)
            .current_dir(Path::new(&self.root).join(directory))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.path("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Writer")
            .env("GIT_AUTHOR_EMAIL", "writer@example.com")
            .env("GIT_COMMITTER_NAME", "Writer")
            .env("GIT_COMMITTER_EMAIL", "writer@example.com")
            .env("GIT_AUTHOR_DATE", "@1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "@1700000000 +0000")
            .output()
            .unwrap()
    }
}

fn success(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout.clone()).unwrap()
}
