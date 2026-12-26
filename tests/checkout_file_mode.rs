//! `core.fileMode` in checkout, compared with the Git executable on original fixtures.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "support/layout_git.rs"]
mod oracle;

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use girt::config::{Config, ConfigInputs};
use girt::filter::Commands;
use girt::reset::{ResetMode, ResetOptions};
use girt::{ObjectId, Repository, Signature};
use rstest::rstest;

/// Each edit is made to `script`, a regular file in `base`. `target` changes its content,
/// `executable` only its mode, and `beside` another file.
#[rstest]
#[case::mode_only("false", Edit::Mode, "target", true)]
#[case::mode_only_to_mode_change("false", Edit::Mode, "executable", true)]
#[case::mode_only_beside_the_change("false", Edit::Mode, "beside", true)]
#[case::content("false", Edit::Content, "target", false)]
#[case::content_and_mode("false", Edit::ContentAndMode, "target", false)]
#[case::symlink("false", Edit::Symlink, "target", false)]
#[case::trusted_mode("true", Edit::Mode, "target", false)]
fn local_edits_match_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] file_mode: &str,
    #[case] edit: Edit,
    #[case] to: &str,
    #[case] succeeds: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let (expected, configured, filtered) = (
        directory.path().join("git"),
        directory.path().join("configured"),
        directory.path().join("filtered"),
    );
    for root in [&expected, &configured, &filtered] {
        repository(root, format);
        git(root, &["config", "core.fileMode", file_mode]);
        edit.apply(&root.join("script"));
    }

    let git_result = oracle::attempt(&expected, &["checkout", "-q", to], b"");
    let configured_result = Repository::open(&configured)
        .unwrap()
        .checkout_tree_configured(Some(tree(&configured, "base")), Some(tree(&configured, to)));
    let filtered_result = checkout_filtered(&filtered, to);

    assert_eq!(git_result.status.success(), succeeds);
    assert_eq!(configured_result.is_ok(), succeeds);
    assert_eq!(filtered_result, succeeds);
    assert_eq!(state(&configured), state(&expected));
    assert_eq!(state(&filtered), state(&expected));
}

#[test]
fn unset_file_mode_trusts_the_executable_bit() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    repository(&root, "sha1");
    git(&root, &["config", "--unset", "core.fileMode"]);
    Edit::Mode.apply(&root.join("script"));

    let git_result = oracle::attempt(&root, &["checkout", "-q", "target"], b"");
    let result = Repository::open(&root)
        .unwrap()
        .checkout_tree_configured(Some(tree(&root, "base")), Some(tree(&root, "target")));

    assert!(!git_result.status.success());
    assert!(result.unwrap_err().report.applied.is_empty());
}

/// A setting from another configuration layer overrides the repository's own.
#[test]
fn command_layer_overrides_the_repository_setting() {
    let directory = tempfile::tempdir().unwrap();
    let (expected, actual) = (directory.path().join("git"), directory.path().join("girt"));
    for root in [&expected, &actual] {
        repository(root, "sha1");
        git(root, &["config", "core.fileMode", "true"]);
        Edit::Mode.apply(&root.join("script"));
    }

    git(
        &expected,
        &["-c", "core.fileMode=false", "checkout", "-q", "target"],
    );
    let inputs = ConfigInputs::default()
        .with_command(Some(Config::parse(b"[core]\nfileMode=false\n").unwrap()));
    Repository::open_with_config(&actual, &inputs)
        .unwrap()
        .checkout_tree_configured(Some(tree(&actual, "base")), Some(tree(&actual, "target")))
        .unwrap();

    assert_eq!(state(&actual), state(&expected));
}

#[test]
fn raw_checkout_still_compares_the_executable_bit() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    repository(&root, "sha1");
    git(&root, &["config", "core.fileMode", "false"]);
    Edit::Mode.apply(&root.join("script"));

    let failure = Repository::open(&root)
        .unwrap()
        .checkout_tree(Some(tree(&root, "base")), Some(tree(&root, "target")))
        .unwrap_err();

    assert!(failure.report.applied.is_empty());
}

/// A hard reset leaves a file alone when only its untrusted executable bit differs.
#[test]
fn filtered_hard_reset_matches_git() {
    let directory = tempfile::tempdir().unwrap();
    let (expected, actual) = (directory.path().join("git"), directory.path().join("girt"));
    for root in [&expected, &actual] {
        repository(root, "sha1");
        git(root, &["config", "core.fileMode", "false"]);
        // Otherwise Git restores the mode if the file's change time has moved to another second.
        git(root, &["config", "core.trustCtime", "false"]);
        Edit::Mode.apply(&root.join("script"));
    }

    // Git rewrites a file whose cached timestamps are out of date, whatever changed. Refreshing
    // them, as `git status` does, leaves only the executable bit to compare.
    git(&expected, &["update-index", "--refresh"]);
    git(&expected, &["reset", "-q", "--hard", "beside"]);
    let repository = Repository::open(&actual).unwrap();
    let person = Signature {
        name: b"Writer".to_vec(),
        email: b"a@example.com".to_vec(),
        seconds: 1_700_000_000,
        offset_minutes: 0,
    };
    let target = tree(&actual, "beside");
    let mut filters = repository
        .filters_for_checkout(&Default::default(), target, Commands::Refuse)
        .unwrap();
    repository
        .reset_with_filters(
            rev_parse(&actual, "beside"),
            ResetMode::Hard,
            &ResetOptions::new(person, "beside"),
            &mut filters,
        )
        .unwrap();

    assert_eq!(state(&actual), state(&expected));
}

fn checkout_filtered(root: &Path, to: &str) -> bool {
    let repository = Repository::open(root).unwrap();
    let (base, target) = (tree(root, "base"), tree(root, to));
    let environment = Default::default();
    let mut from = repository.filters(&environment, Commands::Refuse).unwrap();
    let mut into = repository
        .filters_for_checkout(&environment, target, Commands::Refuse)
        .unwrap();
    repository
        .checkout_tree_with_filters(
            Some(base),
            Some(target),
            &mut from,
            &mut into,
            Default::default(),
            &AtomicBool::new(false),
        )
        .is_ok()
}

/// Creates the branches `base`, `target`, `executable` and `beside`, and checks out `base`.
fn repository(root: &Path, format: &str) {
    std::fs::create_dir(root).unwrap();
    git(
        root,
        &[
            "init",
            "-q",
            "-b",
            "base",
            &format!("--object-format={format}"),
        ],
    );
    std::fs::write(root.join("script"), "base\n").unwrap();
    std::fs::write(root.join("other"), "other\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);

    git(root, &["checkout", "-qb", "target", "base"]);
    std::fs::write(root.join("script"), "target\n").unwrap();
    git(root, &["commit", "-qam", "target"]);
    git(root, &["checkout", "-qb", "executable", "base"]);
    git(root, &["update-index", "--chmod=+x", "script"]);
    git(root, &["commit", "-qm", "executable"]);
    git(root, &["reset", "-q", "--hard"]);
    git(root, &["checkout", "-qb", "beside", "base"]);
    std::fs::write(root.join("other"), "changed\n").unwrap();
    git(root, &["commit", "-qam", "beside"]);

    git(root, &["checkout", "-q", "base"]);
}

#[derive(Clone, Copy, Debug)]
enum Edit {
    Mode,
    Content,
    ContentAndMode,
    Symlink,
}

impl Edit {
    fn apply(self, path: &Path) {
        match self {
            Self::Mode => std::fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap(),
            Self::Content => std::fs::write(path, "edited\n").unwrap(),
            Self::ContentAndMode => {
                std::fs::write(path, "edited\n").unwrap();
                std::fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
            }
            Self::Symlink => {
                std::fs::remove_file(path).unwrap();
                std::os::unix::fs::symlink("other", path).unwrap();
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct State {
    index: Vec<u8>,
    /// Each file's content, following a symlink, and permissions.
    files: Vec<(Vec<u8>, u32)>,
}

fn state(root: &Path) -> State {
    let file = |name: &str| {
        let path = root.join(name);
        let mode = path.symlink_metadata().unwrap().permissions().mode();
        (std::fs::read(&path).unwrap(), mode & 0o7777)
    };
    State {
        index: git(root, &["ls-files", "--stage"]),
        files: vec![file("script"), file("other")],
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
