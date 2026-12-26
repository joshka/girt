//! Staging working files, compared with `git add` on independently generated repositories.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::AtomicBool;

use girt::config::ConfigInputs;
use girt::filter::{Commands, CrlfWarning};
use girt::index::StorageError;
use girt::pathspec::{Context, Pathspec};
use girt::status::{Error, Limits, StageError, StageRefusal, StageReport};
use girt::workflow::Environment;
use girt::{Commit, Repository, Signature};
use rstest::rstest;

#[rstest]
#[case::new_file("new.txt")]
#[case::changed_file("changed.txt")]
#[case::deleted_file("deleted.txt")]
#[case::made_executable("script")]
#[case::symlink("link")]
#[case::replaced_by_symlink("kept.txt")]
#[case::empty_file("empty")]
#[case::directory("dir")]
#[case::whole_repository(".")]
#[case::wildcard("*.txt")]
#[case::tracked_but_ignored("tracked.log")]
fn stages_what_git_adds(#[case] spec: &str, #[values("sha1", "sha256")] format: &str) {
    let pair = Pair::new(format);
    pair.each(|root| {
        for name in [
            "changed.txt",
            "deleted.txt",
            "script",
            "kept.txt",
            "dir/inside",
            "dir/gone",
            "tracked.log",
        ] {
            write(root, name, name);
        }
        git(root, &["add", "."]);
        write(root, ".gitignore", "*.log\n");

        write(root, "new.txt", "new\n");
        write(root, "empty", "");
        write(root, "changed.txt", "changed\n");
        write(root, "dir/inside", "changed\n");
        write(root, "dir/new/deep", "deep\n");
        write(root, "dir/skipped.log", "ignored\n");
        write(root, "tracked.log", "changed\n");
        fs::remove_file(root.join("deleted.txt")).unwrap();
        fs::remove_file(root.join("dir/gone")).unwrap();
        fs::remove_file(root.join("kept.txt")).unwrap();
        fs::set_permissions(root.join("script"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("nowhere", root.join("link")).unwrap();
        symlink("script", root.join("kept.txt")).unwrap();
    });

    git(&pair.git, &["add", spec]);
    let report = stage(&pair.girt, &[spec]).unwrap();

    assert!(report.written);
    assert_eq!(report.refused, []);
    pair.assert_same_index();
}

#[test]
fn reports_staged_and_removed_paths() {
    let pair = Pair::new("sha1");
    write(&pair.girt, "gone", "gone\n");
    git(&pair.girt, &["add", "."]);
    fs::remove_file(pair.girt.join("gone")).unwrap();
    write(&pair.girt, "b", "b\n");
    write(&pair.girt, "a", "a\n");

    let report = stage(&pair.girt, &["."]).unwrap();

    let staged: Vec<_> = report.staged.iter().map(|file| &file.path[..]).collect();
    assert_eq!(staged, [b"a", b"b"]);
    assert_eq!(report.removed, [b"gone"]);
}

#[test]
fn file_replaced_by_a_directory() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, "a", "file\n");
        write(root, "a-b", "sorts between a and a/x\n");
        git(root, &["add", "."]);
        fs::remove_file(root.join("a")).unwrap();
        write(root, "a/x", "x\n");
    });

    git(&pair.git, &["add", "a/x"]);
    let report = stage(&pair.girt, &["a/x"]).unwrap();

    assert_eq!(report.removed, [b"a"]);
    pair.assert_same_index();
}

#[test]
fn directory_replaced_by_a_file() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, "d/x", "x\n");
        write(root, "d/y/z", "z\n");
        git(root, &["add", "."]);
        fs::remove_dir_all(root.join("d")).unwrap();
        write(root, "d", "file\n");
    });

    git(&pair.git, &["add", "d"]);
    let report = stage(&pair.girt, &["d"]).unwrap();

    assert_eq!(report.removed, [&b"d/x"[..], b"d/y/z"]);
    pair.assert_same_index();
}

#[rstest]
#[case::resolved_by_a_file(Some("resolved\n"))]
#[case::resolved_by_deletion(None)]
fn resolves_conflicts(#[case] content: Option<&str>) {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        conflict(root);
        match content {
            Some(content) => write(root, "file", content),
            None => fs::remove_file(root.join("file")).unwrap(),
        }
    });

    git(&pair.git, &["add", "file"]);
    stage(&pair.girt, &["file"]).unwrap();

    pair.assert_same_index();
}

#[test]
fn unselected_conflicts_and_entries_are_preserved() {
    let pair = Pair::new("sha1");
    conflict(&pair.girt);
    write(&pair.girt, "assumed", "assumed\n");
    git(&pair.girt, &["add", "assumed"]);
    git(
        &pair.girt,
        &["update-index", "--assume-unchanged", "assumed"],
    );
    write(&pair.girt, "new", "new\n");
    let before = open(&pair.girt).read_index(Default::default());
    let before = before.unwrap().unwrap();

    stage(&pair.girt, &["new"]).unwrap();

    let after = open(&pair.girt).read_index(Default::default());
    let mut after = after.unwrap().unwrap().entries().to_vec();
    after.retain(|entry| entry.path != b"new");
    // Only the size of an entry written in the same second may be cleared, to force a reread.
    let identity = |entry: &girt::index::Entry| {
        let mut entry = entry.clone();
        entry.stat.size = 0;
        entry
    };
    let after: Vec<_> = after.iter().map(identity).collect();
    let before: Vec<_> = before.entries().iter().map(identity).collect();
    assert_eq!(after, before);
}

#[test]
fn intent_to_add_becomes_staged() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, "a", "");
        git(root, &["add", "-N", "a"]);
    });

    git(&pair.git, &["add", "a"]);
    stage(&pair.girt, &["a"]).unwrap();

    pair.assert_same_index();
    assert_eq!(git(&pair.girt, &["cat-file", "-t", ":a"]), "blob\n");
}

#[rstest]
#[case::assume_unchanged("--assume-unchanged")]
#[case::skip_worktree("--skip-worktree")]
fn promised_entries_are_left_alone(#[case] flag: &str) {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, "a", "a\n");
        git(root, &["add", "a"]);
        git(root, &["update-index", flag, "a"]);
        write(root, "a", "changed\n");
    });

    // Git reports a skip-worktree entry with an exit status of 1.
    run_git(&pair.git, &["add", "."]);
    let report = stage(&pair.girt, &["."]).unwrap();

    assert!(!report.written);
    pair.assert_same_index();
}

/// `core.fileMode=false` takes the executable bit from the index, and from "our" side of a
/// conflict.
#[test]
fn untrusted_executable_bits_come_from_the_index() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        git(root, &["config", "core.fileMode", "false"]);
        let blob = store(root, "old");
        update_index(
            root,
            &format!(
                "100755 {blob} 0\texecutable\n\
                 100644 {blob} 1\tours\n100755 {blob} 2\tours\n100644 {blob} 3\tours\n\
                 100755 {blob} 1\tno-ours\n100644 {blob} 3\tno-ours\n"
            ),
        );
        for name in ["executable", "ours", "no-ours", "new"] {
            write(root, name, "changed\n");
        }
        fs::set_permissions(root.join("new"), fs::Permissions::from_mode(0o755)).unwrap();
    });

    git(&pair.git, &["add", "."]);
    stage(&pair.girt, &["."]).unwrap();

    pair.assert_same_index();
}

/// `core.symlinks=false` represents a symlink as a file holding its target.
#[test]
fn symlink_placeholders_stay_symlinks() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        git(root, &["config", "core.symlinks", "false"]);
        let blob = store(root, "old");
        update_index(root, &format!("120000 {blob} 0\tlink\n"));
        write(root, "link", "target");
    });

    git(&pair.git, &["add", "link"]);
    stage(&pair.girt, &["link"]).unwrap();

    pair.assert_same_index();
}

#[test]
fn converts_line_endings() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, ".gitattributes", "*.txt text\n");
        write(root, "a.txt", "one\r\ntwo\r\n");
    });

    git(&pair.git, &["add", "."]);
    let report = stage(&pair.girt, &["."]).unwrap();

    assert_eq!(report.staged[1].path, b"a.txt");
    assert_eq!(report.staged[1].warning, Some(CrlfWarning::CrlfToLf));
    pair.assert_same_index();
}

/// `core.autocrlf` leaves CRLF alone when the staged blob has it, which for a conflict is "our"
/// side.
#[test]
fn automatic_line_endings_consult_our_side_of_a_conflict() {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        git(root, &["config", "core.autocrlf", "true"]);
        let lf = store(root, "a\n");
        let crlf = store(root, "a\r\n");
        update_index(
            root,
            &format!(
                "100644 {lf} 1\tours-crlf\n100644 {crlf} 2\tours-crlf\n100644 {lf} 3\tours-crlf\n\
                 100644 {crlf} 1\tours-lf\n100644 {lf} 2\tours-lf\n100644 {crlf} 3\tours-lf\n\
                 100644 {crlf} 1\tno-ours\n100644 {crlf} 3\tno-ours\n"
            ),
        );
        for name in ["ours-crlf", "ours-lf", "no-ours"] {
            write(root, name, "a\r\nb\r\n");
        }
    });

    git(&pair.git, &["add", "."]);
    stage(&pair.girt, &["."]).unwrap();

    pair.assert_same_index();
}

#[test]
fn unsafe_line_endings_stage_nothing() {
    let pair = Pair::new("sha1");
    git(&pair.girt, &["config", "core.safecrlf", "true"]);
    write(&pair.girt, ".gitattributes", "*.txt text\n");
    write(&pair.girt, "a.txt", "one\r\ntwo\r\n");

    let error = stage(&pair.girt, &["."]).unwrap_err();

    assert!(
        matches!(&error, StageError::Filter { path, .. } if path == b"a.txt"),
        "{error:?}"
    );
    assert!(!pair.girt.join(".git/index").exists());
    assert!(!pair.girt.join(".git/index.lock").exists());
}

/// Git stages the other files too, then exits with status 1.
#[rstest]
#[case::file("x.log")]
#[case::directory("build")]
#[case::directory_with_slash("build/")]
#[case::inside_an_ignored_directory("build/out")]
fn named_ignored_paths_are_refused(#[case] ignored: &str) {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, ".gitignore", "*.log\nbuild/\n");
        write(root, "x.log", "log\n");
        write(root, "build/out", "out\n");
        write(root, "a", "a\n");
    });

    let output = run_git(&pair.git, &["add", "a", ignored]);
    assert_eq!(output.status.code(), Some(1));
    let report = stage(&pair.girt, &["a", ignored]).unwrap();

    assert_eq!(report.refused.len(), 1);
    assert_eq!(
        report.refused[0].path,
        ignored.trim_end_matches('/').as_bytes()
    );
    assert_eq!(report.refused[0].reason, StageRefusal::Ignored);
    pair.assert_same_index();
}

#[rstest]
#[case::missing("missing")]
#[case::missing_directory("missing/")]
#[case::file_as_directory("a/")]
#[case::beyond_a_symlink("link/inside")]
#[case::wildcard("*.none")]
#[case::wildcard_matching_only_ignored_files("*.log")]
fn specs_that_match_nothing_stage_nothing(#[case] spec: &str) {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        write(root, ".gitignore", "*.log\n");
        write(root, "x.log", "log\n");
        write(root, "a", "a\n");
        write(root, "dir/inside", "inside\n");
        symlink("dir", root.join("link")).unwrap();
    });

    let output = run_git(&pair.git, &["add", "a", spec]);
    assert_eq!(output.status.code(), Some(128));
    let error = stage(&pair.girt, &["a", spec]).unwrap_err();

    assert!(
        matches!(&error, StageError::NoMatch { pattern } if pattern == spec.as_bytes()),
        "{error:?}"
    );
    assert!(!pair.girt.join(".git/index").exists());
}

#[rstest]
#[case::empty_directory("empty")]
#[case::directory_of_ignored_files("ignored")]
#[case::whole_repository(".")]
fn specs_with_nothing_to_add_succeed(#[case] spec: &str) {
    let pair = Pair::new("sha1");
    pair.each(|root| {
        fs::write(root.join(".git/info/exclude"), "*.log\n").unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        write(root, "ignored/x.log", "log\n");
    });

    git(&pair.git, &["add", spec]);
    let report = stage(&pair.girt, &[spec]).unwrap();

    assert!(!report.written);
    assert_eq!(report.refused, []);
    assert!(!pair.girt.join(".git/index").exists());
}

#[rstest]
#[case::the_repository("nested")]
#[case::a_file_inside("nested/file")]
#[case::everything(".")]
fn nested_repositories_are_refused(#[case] spec: &str) {
    let pair = Pair::new("sha1");
    let root = &pair.girt;
    write(root, "a", "a\n");
    write(root, "nested/file", "file\n");
    git(&root.join("nested"), &["init", "-q"]);
    git(
        &root.join("nested"),
        &["commit", "-qm", "x", "--allow-empty"],
    );

    let report = stage(root, &["a", spec]).unwrap();

    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].reason, StageRefusal::NestedRepository);
    assert_eq!(git(root, &["ls-files"]), "a\n");
}

/// A tracked directory that became a repository keeps its entries, as with `git add .`.
#[test]
fn tracked_files_in_a_new_nested_repository_are_refused() {
    let pair = Pair::new("sha1");
    let root = &pair.girt;
    write(root, "dir/file", "file\n");
    git(root, &["add", "."]);
    let before = git(root, &["ls-files", "-s"]);
    git(&root.join("dir"), &["init", "-q"]);
    write(root, "dir/file", "changed\n");

    let report = stage(root, &["."]).unwrap();

    let refused: Vec<_> = report
        .refused
        .iter()
        .map(|refused| (&refused.path[..], refused.reason))
        .collect();
    assert_eq!(
        refused,
        [(&b"dir/file"[..], StageRefusal::NestedRepository),]
    );
    assert_eq!(git(root, &["ls-files", "-s"]), before);
}

#[test]
fn a_file_inside_a_submodule_is_refused() {
    let pair = Pair::new("sha1");
    let root = &pair.girt;
    write(root, "sub/file", "file\n");
    git(&root.join("sub"), &["init", "-q"]);
    git(
        &root.join("sub"),
        &["commit", "-qm", "one", "--allow-empty"],
    );
    git(root, &["add", "sub"]);

    let report = stage(root, &["sub/file"]).unwrap();

    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].path, b"sub/file");
    assert_eq!(report.refused[0].reason, StageRefusal::Submodule);
    assert!(!run_git(root, &["add", "sub/file"]).status.success());
}

#[test]
fn submodules_are_refused_only_when_they_changed() {
    let pair = Pair::new("sha1");
    let root = &pair.girt;
    let child = root.join("sub");
    write(root, "sub/file", "file\n");
    git(&child, &["init", "-q"]);
    git(&child, &["commit", "-qm", "one", "--allow-empty"]);
    git(root, &["add", "sub"]);
    let before = git(root, &["ls-files", "-s"]);

    let unchanged = stage(root, &["."]).unwrap();
    git(&child, &["commit", "-qm", "two", "--allow-empty"]);
    let moved = stage(root, &["."]).unwrap();
    fs::remove_dir_all(&child).unwrap();
    let deleted = stage(root, &["."]).unwrap();
    write(root, "sub", "a file now\n");
    let replaced = stage(root, &["."]).unwrap();

    assert_eq!(unchanged.refused, []);
    assert_eq!(moved.refused.len(), 1);
    assert_eq!(moved.refused[0].path, b"sub");
    assert_eq!(moved.refused[0].reason, StageRefusal::Submodule);
    assert_eq!(deleted.refused, moved.refused);
    assert_eq!(replaced.refused, moved.refused);
    assert_eq!(git(root, &["ls-files", "-s"]), before);
}

#[rstest]
#[case::untracked("fifo", None)]
#[case::replacing_a_tracked_file("tracked", Some("tracked\n"))]
fn special_files_are_refused(#[case] name: &str, #[case] tracked: Option<&str>) {
    let pair = Pair::new("sha1");
    let root = &pair.girt;
    if let Some(content) = tracked {
        write(root, name, content);
        git(root, &["add", name]);
        fs::remove_file(root.join(name)).unwrap();
    }
    let before = git(root, &["ls-files", "-s"]);
    let made = Command::new("mkfifo").arg(root.join(name)).status();
    assert!(made.unwrap().success());

    let report = stage(root, &[name]).unwrap();

    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].path, name.as_bytes());
    assert_eq!(report.refused[0].reason, StageRefusal::SpecialFile);
    assert_eq!(git(root, &["ls-files", "-s"]), before);
}

#[test]
fn split_index_is_refused() {
    let pair = Pair::new("sha1");
    write(&pair.girt, "a", "a\n");
    git(&pair.girt, &["add", "a"]);
    git(&pair.girt, &["update-index", "--split-index"]);
    let before = fs::read(pair.girt.join(".git/index")).unwrap();

    let error = stage(&pair.girt, &["."]).unwrap_err();

    assert!(matches!(
        error,
        StageError::Status(Error::Unsupported { .. })
    ));
    assert_eq!(fs::read(pair.girt.join(".git/index")).unwrap(), before);
}

#[test]
fn held_lock_is_reported() {
    let pair = Pair::new("sha1");
    write(&pair.girt, "a", "a\n");
    fs::write(pair.girt.join(".git/index.lock"), "").unwrap();

    let error = stage(&pair.girt, &["."]).unwrap_err();

    assert!(matches!(
        error,
        StageError::Status(Error::Index(StorageError::Locked(_)))
    ));
    assert!(pair.girt.join(".git/index.lock").exists());
}

/// The bytes read for staging count against the limit on top of those the comparison read.
#[test]
fn read_limit_stages_nothing() {
    let pair = Pair::new("sha1");
    write(&pair.girt, "a", "12345");
    write(&pair.girt, "b", "12345");
    let limits = Limits::default().with_max_worktree_bytes(9);

    let error = stage_with(&pair.girt, &["."], limits, false).unwrap_err();

    assert!(matches!(
        error,
        StageError::Status(Error::Limit("file bytes"))
    ));
    assert!(!pair.girt.join(".git/index").exists());
}

#[test]
fn cancelled_before_starting() {
    let pair = Pair::new("sha1");
    write(&pair.girt, "a", "a\n");

    let error = stage_with(&pair.girt, &["."], Limits::default(), true).unwrap_err();

    assert!(matches!(error, StageError::Status(Error::Cancelled)));
    assert!(!pair.girt.join(".git/index").exists());
}

/// Staging, writing the tree and building the commit give the ID `git add` and `git commit` do.
#[rstest]
#[case::sha1("sha1")]
#[case::sha256("sha256")]
fn staged_commit_matches_git(#[case] format: &str) {
    let pair = Pair::new(format);
    pair.each(|root| {
        write(root, "a", "a\n");
        write(root, "dir/b", "b\n");
    });
    git(&pair.git, &["add", "."]);
    git(&pair.git, &["commit", "-qm", "message"]);

    stage(&pair.girt, &["."]).unwrap();
    let repo = open(&pair.girt);
    let index = repo.read_index(Default::default()).unwrap().unwrap();
    let tree = index.write_tree(&repo).unwrap();
    let author = Signature {
        name: b"Stage Fixture".to_vec(),
        email: b"stage@example.invalid".to_vec(),
        seconds: 1_700_000_000,
        offset: girt::ZoneOffset::UTC,
    };
    let commit = Commit::builder(tree, author, b"message\n").build().unwrap();
    let id = repo.loose_objects().write_commit(&commit).unwrap();

    assert_eq!(format!("{id}\n"), git(&pair.git, &["rev-parse", "HEAD"]));
}

/// Two identical repositories: `git` stages into one and girt into the other.
struct Pair {
    _temp: tempfile::TempDir,
    git: PathBuf,
    girt: PathBuf,
}

impl Pair {
    fn new(format: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        // The scan opens the root without following links, and macOS links its temporary directory.
        let base = temp.path().canonicalize().unwrap();
        let pair = Self {
            git: base.join("git"),
            girt: base.join("girt"),
            _temp: temp,
        };
        pair.each(|root| {
            fs::create_dir(root).unwrap();
            git(root, &["init", "-q", "--object-format", format]);
        });
        pair
    }

    fn each(&self, prepare: impl Fn(&Path)) {
        prepare(&self.git);
        prepare(&self.girt);
    }

    /// Entries, flags, status and the tree must match, and Git must find every object.
    fn assert_same_index(&self) {
        for args in [&["ls-files", "-s", "-v"][..], &["status", "--porcelain"]] {
            assert_eq!(git(&self.girt, args), git(&self.git, args), "git {args:?}");
        }
        let conflicts = git(&self.git, &["ls-files", "-u"]);
        if conflicts.is_empty() {
            assert_eq!(
                git(&self.girt, &["write-tree"]),
                git(&self.git, &["write-tree"])
            );
        }
        git(&self.girt, &["fsck", "--strict"]);
    }
}

fn stage(root: &Path, specs: &[&str]) -> Result<StageReport, StageError> {
    stage_with(root, specs, Limits::default(), false)
}

fn stage_with(
    root: &Path,
    specs: &[&str],
    limits: Limits,
    cancelled: bool,
) -> Result<StageReport, StageError> {
    let repo = open(root);
    let environment = Environment::default().with("GIT_CONFIG_NOSYSTEM", "1");
    let rules = repo.ignore_rules(&environment).unwrap();
    let mut filters = repo.filters(&environment, Commands::Refuse).unwrap();
    let paths = Pathspec::parse(specs, &Context::new()).unwrap();
    repo.stage_with(
        &paths,
        &rules,
        &mut filters,
        limits,
        &AtomicBool::new(cancelled),
    )
}

fn open(root: &Path) -> Repository {
    Repository::open_with_config(root, &ConfigInputs::default()).unwrap()
}

/// Leaves `file` with all three conflict stages.
fn conflict(root: &Path) {
    let blobs = ["base", "ours", "theirs"].map(|content| store(root, content));
    let [base, ours, theirs] = blobs;
    update_index(
        root,
        &format!("100644 {base} 1\tfile\n100644 {ours} 2\tfile\n100644 {theirs} 3\tfile\n"),
    );
    write(root, "file", "<<<<<<<\n");
}

fn write(root: &Path, name: &str, content: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Stores a blob without conversion and returns its ID.
fn store(root: &Path, content: &str) -> String {
    let output = command(root, &["hash-object", "-w", "--stdin"], content);
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn update_index(root: &Path, info: &str) {
    let output = command(root, &["update-index", "--index-info"], info);
    assert!(output.status.success(), "{output:?}");
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = run_git(root, args);
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn run_git(root: &Path, args: &[&str]) -> Output {
    command(root, args, "")
}

fn command(root: &Path, args: &[&str], input: &str) -> Output {
    use std::io::Write as _;
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let mut child = command
        .current_dir(root)
        .args(["-c", "commit.gpgsign=false", "-c", "maintenance.auto=false"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Stage Fixture")
        .env("GIT_AUTHOR_EMAIL", "stage@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Stage Fixture")
        .env("GIT_COMMITTER_EMAIL", "stage@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}
