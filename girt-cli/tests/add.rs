//! `girt add` leaves the index and status that `git add` leaves.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

#[rstest]
#[case::file(".", &["changed"])]
#[case::two_files(".", &["changed", "new"])]
#[case::deleted_file(".", &["dir/deleted"])]
#[case::directory(".", &["dir"])]
#[case::everything(".", &["."])]
#[case::pattern(".", &["dir/*"])]
#[case::current_directory("dir", &["."])]
#[case::outside_the_current_directory("dir", &["../changed"])]
#[case::whole_repository("dir", &["-A"])]
#[case::converted(".", &["crlf"])]
fn add_matches_git(#[case] directory: &str, #[case] args: &[&str]) {
    let fixture = Fixture::new();

    success(&fixture.girt(directory, &[&["add"], args].concat()));
    fixture.git("git", directory, &[&["add"], args].concat());

    assert_eq!(fixture.state("girt"), fixture.state("git"));
}

#[test]
fn prints_what_it_staged_unless_asked_for_gits_output() {
    let fixture = Fixture::new();
    let output = success(&fixture.girt(".", &["add", "changed", "dir/deleted"]));
    assert_eq!(output, "staged changed\nremoved dir/deleted\n");

    let output = success(&fixture.girt(".", &["--git", "add", "new"]));
    assert_eq!(output, "");
}

/// The other named file is staged, and both programs exit 1.
#[test]
fn a_named_ignored_file_is_reported() {
    let fixture = Fixture::new();

    let ours = fixture.girt(".", &["add", "new", "ignored"]);
    let theirs = fixture.run("git", "git", &["add", "new", "ignored"]);

    failure(&ours, "not staged: ignored: ignored by an ignore rule");
    assert_eq!(ours.status.code(), theirs.status.code());
    assert_eq!(fixture.state("girt"), fixture.state("git"));
}

#[rstest]
#[case::unknown(&["new", "absent"], "did not match any files")]
#[case::empty(&[""], "an empty path selects nothing")]
#[case::outside(&["/"], "")]
fn a_refused_path_stages_nothing(#[case] paths: &[&str], #[case] message: &str) {
    let fixture = Fixture::new();
    let before = fixture.state("girt");

    let ours = fixture.girt(".", &[&["add"], paths].concat());
    let theirs = fixture.run("git", "git", &[&["add"], paths].concat());

    failure(&ours, message);
    assert!(!theirs.status.success());
    assert_eq!(fixture.state("girt"), before);
}

#[test]
fn an_added_file_can_be_committed() {
    let fixture = Fixture::new();

    success(&fixture.girt(".", &["add", "."]));
    success(&fixture.girt(".", &["commit", "-m", "two"]));
    fixture.git("git", ".", &["add", "."]);
    fixture.git("git", ".", &["commit", "-qm", "two"]);

    let head = |repository: &str| fixture.git(repository, ".", &["rev-parse", "HEAD"]);
    assert_eq!(head("girt"), head("git"));
}

/// The same repository twice, as `girt` and `git`, with one committed version of `changed`,
/// `crlf` and `dir/deleted`, and later changes in the working tree.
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
        for repository in ["girt", "git"] {
            let root = fixture.root.join(repository);
            fs::create_dir_all(root.join("dir")).unwrap();
            fixture.git(repository, ".", &["init", "-q", "-b", "main"]);
            for name in ["changed", "crlf", "dir/deleted"] {
                fs::write(root.join(name), "one\n").unwrap();
            }
            fs::write(root.join(".gitignore"), "ignored\n").unwrap();
            fs::write(root.join(".gitattributes"), "crlf text eol=crlf\n").unwrap();
            fixture.git(repository, ".", &["add", "."]);
            fixture.git(repository, ".", &["commit", "-qm", "one"]);

            fs::write(root.join("changed"), "changed\n").unwrap();
            fs::write(root.join("crlf"), "one\r\ntwo\r\n").unwrap();
            fs::remove_file(root.join("dir/deleted")).unwrap();
            fs::write(root.join("dir/new"), "new\n").unwrap();
            fs::write(root.join("new"), "new\n").unwrap();
            fs::write(root.join("ignored"), "ignored\n").unwrap();
        }
        fixture
    }

    fn state(&self, repository: &str) -> [String; 2] {
        [
            self.git(repository, ".", &["ls-files", "--stage"]),
            self.git(repository, ".", &["status", "--porcelain"]),
        ]
    }

    fn girt(&self, directory: &str, args: &[&str]) -> Output {
        self.run(
            env!("CARGO_BIN_EXE_girt"),
            &format!("girt/{directory}"),
            args,
        )
    }

    fn git(&self, repository: &str, directory: &str, args: &[&str]) -> String {
        success(&self.run("git", &format!("{repository}/{directory}"), args))
    }

    /// Runs a program with a fixed identity and none of the machine's configuration.
    fn run(&self, program: &str, directory: &str, args: &[&str]) -> Output {
        Command::new(program)
            .args(args)
            .current_dir(self.root.join(directory))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", Path::new("/dev/null"))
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

fn failure(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains(message), "{stderr}");
}
