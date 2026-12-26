//! `girt bundle` against `git bundle`: the same refs and prerequisites, readable both ways.
#![cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

#[rstest]
#[case::everything(&["--all"])]
#[case::one_branch(&["main"])]
#[case::head(&["HEAD"])]
#[case::full_name(&["refs/heads/main"])]
#[case::annotated_tag(&["new"])]
#[case::repeated(&["main", "topic", "main"])]
#[case::last_commit(&["main~1..main"])]
#[case::since_a_tag(&["base..main", "HEAD"])]
#[case::since_a_diverged_branch(&["topic..main"])]
#[case::symmetric(&["topic...main"])]
#[case::separate_exclusion(&["main", "^base"])]
#[case::everything_since(&["--all", "^base"])]
#[case::one_ref_left_out(&["main~1..main", "topic"])]
fn create_records_what_git_records(
    #[values("sha1", "sha256")] format: &str,
    #[case] revisions: &[&str],
) {
    let fixture = Fixture::new(format);

    success(&fixture.girt(
        "source",
        &[&["bundle", "create", "../ours"], revisions].concat(),
    ));
    fixture.git(
        "source",
        &[&["bundle", "create", "-q", "../theirs"], revisions].concat(),
    );

    let [ours, theirs] = ["ours", "theirs"].map(|file| Header::read(&fixture.path(file)));
    assert_eq!(ours, theirs);
    fixture.git("source", &["bundle", "verify", "-q", "../ours"]);
    assert_eq!(
        success(&fixture.girt("source", &["bundle", "list-heads", "../theirs"])),
        fixture.git("source", &["bundle", "list-heads", "../ours"]),
    );
}

#[rstest]
fn git_clones_a_full_bundle_and_fetches_an_incremental_one(
    #[values("sha1", "sha256")] format: &str,
) {
    let fixture = Fixture::new(format);
    success(&fixture.girt("source", &["bundle", "create", "../full", "topic"]));
    success(&fixture.girt("source", &["bundle", "create", "../since", "topic..main"]));

    fixture.git(".", &["clone", "-q", "-b", "topic", "full", "copy"]);
    fixture.git("copy", &["fetch", "-q", "../since", "main:main"]);

    fixture.git("copy", &["fsck", "--strict"]);
    assert_eq!(
        fixture.git("copy", &["rev-parse", "main"]),
        fixture.git("source", &["rev-parse", "main"])
    );
}

/// Git records no prerequisite here, leaving a tag whose commit the bundle does not mention.
#[test]
fn a_tag_of_a_commit_left_out_makes_the_commit_a_prerequisite() {
    let fixture = Fixture::new("sha1");

    success(&fixture.girt("source", &["bundle", "create", "../ours", "new", "^main"]));

    let header = Header::read(&fixture.path("ours"));
    let commit = fixture.git("source", &["rev-parse", "new^{commit}"]);
    assert_eq!(header.prerequisites, [commit.trim()]);
    fixture.git("source", &["bundle", "verify", "-q", "../ours"]);
}

#[rstest]
#[case::empty_range(&["main..main"], "nothing to bundle")]
#[case::older_than_the_exclusion(&["main..base"], "nothing to bundle")]
#[case::not_a_ref(&["main~1"], "not a ref")]
#[case::unknown(&["absent"], "no ref named absent")]
fn nothing_to_record_leaves_the_file_alone(#[case] revisions: &[&str], #[case] message: &str) {
    let fixture = Fixture::new("sha1");
    fs::write(fixture.path("ours"), "keep").unwrap();
    fs::write(fixture.path("theirs"), "keep").unwrap();

    let girt = fixture.girt(
        "source",
        &[&["bundle", "create", "../ours"], revisions].concat(),
    );
    let git = fixture.run_git(
        "source",
        &[&["bundle", "create", "../theirs"], revisions].concat(),
    );

    failure(&girt, message);
    assert!(!git.status.success());
    assert_eq!(fs::read(fixture.path("ours")).unwrap(), b"keep");
}

#[rstest]
fn verify_accepts_gits_bundles(
    #[values("sha1", "sha256")] format: &str,
    #[values("--all", "topic..main")] revisions: &str,
) {
    let fixture = Fixture::new(format);
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../theirs", revisions],
    );

    let output = success(&fixture.girt("source", &["bundle", "verify", "../theirs"]));

    assert!(output.starts_with("../theirs: ok"), "{output}");
}

#[test]
fn verify_reports_missing_prerequisites() {
    let fixture = Fixture::new("sha1");
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../theirs", "main~1..main"],
    );
    fixture.git(".", &["init", "-q", "empty"]);

    let girt = fixture.girt("empty", &["bundle", "verify", "../theirs"]);
    let git = fixture.run_git("empty", &["bundle", "verify", "../theirs"]);

    let missing = fixture.git("source", &["rev-parse", "main~1"]);
    failure(
        &girt,
        &format!("missing prerequisite commit {}", missing.trim()),
    );
    assert!(!git.status.success());
}

/// `git bundle verify` accepts it, but fetching from it fails.
#[test]
fn verify_rejects_another_object_format() {
    let fixture = Fixture::new("sha256");
    fixture.git("source", &["bundle", "create", "-q", "../theirs", "--all"]);
    fixture.git(".", &["init", "-q", "--object-format=sha1", "other"]);

    let output = fixture.girt("other", &["bundle", "verify", "../theirs"]);

    failure(&output, "different object formats");
    assert!(
        !fixture
            .run_git("other", &["fetch", "../theirs"])
            .status
            .success()
    );
}

/// `git bundle verify` reads only the header, so it accepts both of these files.
#[rstest]
#[case::changed(|bytes: &mut Vec<u8>| { let at = bytes.len() - 30; bytes[at] ^= 0xff; })]
#[case::truncated(|bytes: &mut Vec<u8>| bytes.truncate(bytes.len() - 30))]
fn verify_rejects_a_damaged_pack(#[case] damage: fn(&mut Vec<u8>)) {
    let fixture = Fixture::new("sha1");
    fixture.git("source", &["bundle", "create", "-q", "../theirs", "--all"]);
    let mut bytes = fs::read(fixture.path("theirs")).unwrap();
    damage(&mut bytes);
    fs::write(fixture.path("theirs"), bytes).unwrap();

    let output = fixture.girt("source", &["bundle", "verify", "../theirs"]);

    failure(&output, "verifying ../theirs");
}

#[rstest]
#[case::verify("verify")]
#[case::list_heads("list-heads")]
fn a_file_that_is_not_a_bundle_is_an_error(#[case] command: &str) {
    let fixture = Fixture::new("sha1");
    fs::write(fixture.path("text"), "text\n").unwrap();

    let output = fixture.girt("source", &["bundle", command, "../text"]);

    failure(&output, "malformed bundle");
}

/// The IDs in a bundle's header. Git adds a commit's subject after a prerequisite and orders them
/// differently, which readers ignore.
#[derive(Debug, Eq, PartialEq)]
struct Header {
    signature: String,
    prerequisites: Vec<String>,
    references: Vec<String>,
}

impl Header {
    fn read(file: &Path) -> Self {
        let bytes = fs::read(file).unwrap();
        let end = bytes.windows(2).position(|pair| pair == b"\n\n").unwrap();
        let text = std::str::from_utf8(&bytes[..end]).unwrap();
        let (signature, records): (Vec<_>, Vec<_>) =
            text.lines().partition(|line| line.starts_with(['#', '@']));
        let (prerequisites, references): (Vec<_>, Vec<_>) =
            records.into_iter().partition(|line| line.starts_with('-'));
        let mut prerequisites: Vec<_> = prerequisites
            .iter()
            .map(|line| line[1..].split(' ').next().unwrap().to_owned())
            .collect();
        prerequisites.sort();
        Self {
            signature: signature.join("\n"),
            prerequisites,
            references: references.into_iter().map(str::to_owned).collect(),
        }
    }
}

/// `source`: `base` is an early commit, `main` and `topic` continue from it, `new` is an annotated
/// tag of `main~1`, and `main` merges `topic`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new(format: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Self {
            root: directory.path().to_owned(),
            _directory: directory,
        };
        fs::create_dir(fixture.path("source")).unwrap();
        let format = format!("--object-format={format}");
        fixture.git(
            "source",
            &["init", "-q", "-b", "main", "--template=", &format, "."],
        );
        fixture.commit("one");
        fixture.commit("two");
        fixture.git("source", &["tag", "base"]);
        fixture.git("source", &["switch", "-qc", "topic"]);
        fixture.commit("side");
        fixture.git("source", &["switch", "-q", "main"]);
        fixture.commit("three");
        fixture.git("source", &["tag", "-a", "-m", "new", "new"]);
        fixture.git("source", &["merge", "-q", "-m", "merge", "topic"]);
        fixture
    }

    fn commit(&self, name: &str) {
        fs::write(self.path("source").join(name), name).unwrap();
        self.git("source", &["add", "."]);
        self.git("source", &["commit", "-qm", name]);
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn girt(&self, directory: &str, args: &[&str]) -> Output {
        run(env!("CARGO_BIN_EXE_girt"), args, &self.path(directory))
    }

    fn git(&self, directory: &str, args: &[&str]) -> String {
        success(&self.run_git(directory, args))
    }

    fn run_git(&self, directory: &str, args: &[&str]) -> Output {
        run("git", args, &self.path(directory))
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
