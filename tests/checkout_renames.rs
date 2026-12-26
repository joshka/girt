//! Renames between two spellings of one name, compared with the Git executable.
//!
//! Default macOS volumes store `README` and `readme` as one file. On Linux the same trees are
//! ordinary removals and additions, and must keep working.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "support/layout_git.rs"]
mod oracle;

use std::path::Path;

use girt::reset::{ResetMode, ResetOptions};
use girt::{ObjectId, Repository, Signature};
use rstest::rstest;

type Files = &'static [(&'static str, &'static str)];

#[rstest]
#[case::file(&[("README", "same")], &[("readme", "same")])]
#[case::file_with_content(&[("README", "old")], &[("readme", "new")])]
#[case::file_in_directory(&[("docs/README", "same")], &[("docs/readme", "same")])]
#[case::directory(&[("Docs/a", "a"), ("Docs/b", "b")], &[("docs/a", "a"), ("docs/b", "b")])]
#[case::nested_directories(&[("A/B/c", "c")], &[("a/b/c", "c")])]
#[case::inner_directory(&[("a/B/c", "c"), ("a/d", "d")], &[("a/b/c", "c"), ("a/d", "d")])]
#[case::directory_and_file(&[("Docs/README", "old")], &[("docs/readme", "new")])]
#[case::directory_losing_a_file(&[("Docs/a", "a"), ("Docs/b", "b")], &[("docs/a", "a")])]
#[case::file_to_directory(&[("foo", "file")], &[("Foo/x", "inner")])]
#[case::directory_to_file(&[("Foo/x", "inner")], &[("foo", "file")])]
fn renames_match_git(#[case] from: Files, #[case] to: Files) {
    let directory = tempfile::tempdir().unwrap();
    let (expected, actual) = (directory.path().join("git"), directory.path().join("girt"));
    for root in [&expected, &actual] {
        repository(root, from, to);
    }

    git(&expected, &["checkout", "-q", "to"]);
    let report = Repository::open(&actual)
        .unwrap()
        .checkout_tree(Some(tree(&actual, "from")), Some(tree(&actual, "to")))
        .unwrap();

    assert!(report.index_published);
    assert_eq!(state(&actual), state(&expected));
}

#[rstest]
#[case::same_content(&[("readme", "committed")])]
#[case::changed_content(&[("readme", "new")])]
fn modified_file_is_refused_as_in_git(#[case] to: Files) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    repository(&root, &[("README", "committed")], to);
    std::fs::write(root.join("README"), "edited").unwrap();
    let before = state(&root);

    let git_result = oracle::attempt(&root, &["checkout", "-q", "to"], b"");
    let failure = Repository::open(&root)
        .unwrap()
        .checkout_tree(Some(tree(&root, "from")), Some(tree(&root, "to")))
        .unwrap_err();

    assert!(!git_result.status.success());
    assert!(failure.report.applied.is_empty());
    assert_eq!(
        failure.cause.to_string(),
        "checkout refused at README: local tracked modification"
    );
    assert_eq!(state(&root), before);
}

#[test]
fn hard_reset_replaces_a_modified_file_as_git_does() {
    let directory = tempfile::tempdir().unwrap();
    let (expected, actual) = (directory.path().join("git"), directory.path().join("girt"));
    for root in [&expected, &actual] {
        repository(root, &[("Docs/README", "old")], &[("docs/readme", "new")]);
        std::fs::write(root.join("Docs/README"), "edited").unwrap();
    }
    git(&expected, &["reset", "-q", "--hard", "to"]);
    Repository::open(&actual)
        .unwrap()
        .reset(
            rev_parse(&actual, "to"),
            ResetMode::Hard,
            &ResetOptions::new(person(), "to"),
        )
        .unwrap();

    assert_eq!(state(&actual), state(&expected));
}

/// The index spells the directory two ways and the target a third.
#[rstest]
#[case::keep(ResetMode::Keep, "--keep")]
#[case::merge(ResetMode::Merge, "--merge")]
fn reset_refuses_a_modified_file_as_git_does(#[case] mode: ResetMode, #[case] flag: &str) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    repository(
        &root,
        &[("Docs/a", "a"), ("docs/b", "b")],
        &[("DOCS/a", "new"), ("DOCS/b", "new")],
    );
    std::fs::write(root.join("docs/b"), "edited").unwrap();
    let before = state(&root);

    let git_result = oracle::attempt(&root, &["reset", "-q", flag, "to"], b"");
    Repository::open(&root)
        .unwrap()
        .reset(
            rev_parse(&root, "to"),
            mode,
            &ResetOptions::new(person(), "to"),
        )
        .unwrap_err();

    assert!(!git_result.status.success());
    assert_eq!(state(&root), before);
}

/// Git keeps the directory under its old name here, so the name on disk no longer matches the
/// index. girt refuses before changing anything.
#[cfg(target_os = "macos")]
#[test]
fn renamed_directory_with_an_untracked_file_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    repository(&root, &[("Docs/a", "a")], &[("docs/a", "a")]);
    if !root.join("docs").exists() {
        return; // This volume distinguishes case.
    }
    std::fs::write(root.join("Docs/notes"), "untracked").unwrap();
    let before = state(&root);

    let failure = Repository::open(&root)
        .unwrap()
        .checkout_tree(Some(tree(&root, "from")), Some(tree(&root, "to")))
        .unwrap_err();

    assert!(failure.report.applied.is_empty());
    assert_eq!(state(&root), before);
}

/// Git refuses this on macOS, seeing the old spelling as an untracked file in the way.
#[test]
fn normalization_rename_installs_the_new_spelling() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    repository(&root, &[("caf\u{e9}", "old")], &[("cafe\u{301}", "new")]);

    Repository::open(&root)
        .unwrap()
        .checkout_tree(Some(tree(&root, "from")), Some(tree(&root, "to")))
        .unwrap();

    assert_eq!(
        state(&root).files,
        [("cafe\u{301}".to_owned(), "new".to_owned())]
    );
}

/// Creates the branches `from` and `to` without writing files, then checks out `from`.
fn repository(root: &Path, from: Files, to: Files) {
    std::fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    for (branch, files) in [("from", from), ("to", to)] {
        let mut entries = String::new();
        for (path, content) in files {
            let blob = oracle::git(root, &["hash-object", "-w", "--stdin"], content.as_bytes());
            let blob = String::from_utf8(blob).unwrap();
            entries.push_str(&format!("100644 {}\t{path}\0", blob.trim()));
        }
        git(root, &["read-tree", "--empty"]);
        oracle::git(
            root,
            &["update-index", "-z", "--index-info"],
            entries.as_bytes(),
        );
        let tree = String::from_utf8(git(root, &["write-tree"])).unwrap();
        let commit = String::from_utf8(git(root, &["commit-tree", tree.trim(), "-m", branch]));
        git(root, &["branch", branch, commit.unwrap().trim()]);
    }
    git(root, &["read-tree", "--empty"]);
    git(root, &["checkout", "-q", "from"]);
}

#[derive(Debug, PartialEq)]
struct State {
    index: String,
    files: Vec<(String, String)>,
}

fn state(root: &Path) -> State {
    let mut files = Vec::new();
    list(root, "", &mut files);
    files.sort();
    State {
        index: String::from_utf8(git(root, &["ls-files", "--stage"])).unwrap(),
        files,
    }
}

fn list(directory: &Path, prefix: &str, files: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{prefix}{}", entry.file_name().to_str().unwrap());
        if name == ".git" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            list(&entry.path(), &format!("{name}/"), files);
        } else {
            files.push((name, std::fs::read_to_string(entry.path()).unwrap()));
        }
    }
}

fn person() -> Signature {
    Signature {
        name: b"Writer".to_vec(),
        email: b"a@example.com".to_vec(),
        seconds: 1_700_000_000,
        offset_minutes: 0,
    }
}

fn tree(root: &Path, branch: &str) -> ObjectId {
    rev_parse(root, &format!("{branch}^{{tree}}"))
}

fn rev_parse(root: &Path, revision: &str) -> ObjectId {
    String::from_utf8(git(root, &["rev-parse", revision]))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    oracle::git(root, args, b"")
}
