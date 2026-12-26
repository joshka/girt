//! Original disposable repositories and Git stage oracles; no upstream test source.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/rewrite_git.rs"]
mod fixture;

use std::sync::atomic::AtomicBool;

use fixture::{Fixture, git};
use girt::filter::Commands;
use girt::merge::{MarkerOptions, PublicationError};
use girt::workflow::Environment;
use girt::{ObjectId, Repository};
use rstest::rstest;

fn working() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--template=", "."], b"");
    Fixture { root }
}

fn trees(f: &Fixture) -> [ObjectId; 3] {
    let b = f.blob(b"base\n");
    let o = f.blob(b"ours\n");
    let t = f.blob(b"theirs\n");
    [
        f.tree(&[("100644", b, b"file")]),
        f.tree(&[("100644", o, b"file")]),
        f.tree(&[("100644", t, b"file")]),
    ]
}

#[test]
fn publishes_markers_and_original_conflict_stages() {
    let f = working();
    let [base, ours, theirs] = trees(&f);
    git(
        f.root.path(),
        &["read-tree", "--reset", "-u", &ours.to_string()],
        b"",
    );
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let plan = result
        .prepare_checkout(&objects, &MarkerOptions::default())
        .unwrap();
    assert_eq!(plan.index().entries().len(), 3);
    let repo = Repository::open(f.root.path()).unwrap();
    let report = repo.checkout_merge(Some(ours), &plan).unwrap();
    assert!(report.index_published);
    assert_eq!(
        std::fs::read(f.root.path().join("file")).unwrap(),
        b"<<<<<<< ours\nours\n=======\ntheirs\n>>>>>>> theirs\n"
    );
    let stages = git(f.root.path(), &["ls-files", "-u"], b"");
    let expected: Vec<_> = plan
        .index()
        .entries()
        .iter()
        .flat_map(|entry| format!("100644 {} {}\tfile\n", entry.id, entry.stage as u8).into_bytes())
        .collect();
    assert_eq!(stages, expected);
    assert!(
        repo.read_index(Default::default())
            .unwrap()
            .unwrap()
            .tree_id()
            .is_none()
    );
}

#[test]
fn dirty_baseline_preserves_index_and_working_bytes() {
    let f = working();
    let [base, ours, theirs] = trees(&f);
    git(
        f.root.path(),
        &["read-tree", "--reset", "-u", &ours.to_string()],
        b"",
    );
    let before = std::fs::read(f.root.path().join(".git/index")).unwrap();
    std::fs::write(f.root.path().join("file"), b"uncommitted\n").unwrap();
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let plan = result
        .prepare_checkout(&objects, &MarkerOptions::default())
        .unwrap();
    let error = Repository::open(f.root.path())
        .unwrap()
        .checkout_merge(Some(ours), &plan)
        .unwrap_err();
    assert!(
        matches!(error, PublicationError::Checkout(failure) if failure.report.applied.is_empty() && !failure.report.index_published)
    );
    assert_eq!(
        std::fs::read(f.root.path().join("file")).unwrap(),
        b"uncommitted\n"
    );
    assert_eq!(
        std::fs::read(f.root.path().join(".git/index")).unwrap(),
        before
    );
}

#[test]
fn untracked_obstruction_is_preserved() {
    let f = working();
    let empty = f.tree(&[]);
    let added = f.tree(&[("100644", f.blob(b"tracked\n"), b"file")]);
    std::fs::write(f.root.path().join("file"), b"untracked\n").unwrap();
    let objects = f.objects();
    let result = objects.merge_trees(empty, empty, added).unwrap();
    let plan = result
        .prepare_checkout(&objects, &MarkerOptions::default())
        .unwrap();
    assert!(
        Repository::open(f.root.path())
            .unwrap()
            .checkout_merge(None, &plan)
            .is_err()
    );
    assert_eq!(
        std::fs::read(f.root.path().join("file")).unwrap(),
        b"untracked\n"
    );
    assert!(!f.root.path().join(".git/index").exists());
}

#[test]
fn foreign_index_lock_is_preserved() {
    let f = working();
    let [base, ours, theirs] = trees(&f);
    git(
        f.root.path(),
        &["read-tree", "--reset", "-u", &ours.to_string()],
        b"",
    );
    std::fs::write(f.root.path().join(".git/index.lock"), b"foreign\n").unwrap();
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let plan = result
        .prepare_checkout(&objects, &MarkerOptions::default())
        .unwrap();
    assert!(
        Repository::open(f.root.path())
            .unwrap()
            .checkout_merge(Some(ours), &plan)
            .is_err()
    );
    assert_eq!(
        std::fs::read(f.root.path().join(".git/index.lock")).unwrap(),
        b"foreign\n"
    );
    assert_eq!(
        std::fs::read(f.root.path().join("file")).unwrap(),
        b"ours\n"
    );
}

#[test]
fn cancellation_prevents_object_and_worktree_publication() {
    let f = working();
    let [base, ours, theirs] = trees(&f);
    git(
        f.root.path(),
        &["read-tree", "--reset", "-u", &ours.to_string()],
        b"",
    );
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let plan = result
        .prepare_checkout(&objects, &MarkerOptions::default())
        .unwrap();
    assert!(!objects.contains(plan.tree_id()).unwrap());
    assert!(matches!(
        Repository::open(f.root.path())
            .unwrap()
            .checkout_merge_with(
                Some(ours),
                &plan,
                Default::default(),
                &AtomicBool::new(true)
            ),
        Err(PublicationError::Cancelled)
    ));
    assert!(!objects.contains(plan.tree_id()).unwrap());
    assert_eq!(
        std::fs::read(f.root.path().join("file")).unwrap(),
        b"ours\n"
    );
}

#[test]
fn edited_generated_payloads_must_match_their_claimed_identity() {
    let f = Fixture::new("sha1");
    let b = f.blob(b"a\nb\nc\n");
    let o = f.blob(b"A\nb\nc\n");
    let t = f.blob(b"a\nb\nC\n");
    let base = f.tree(&[("100644", b, b"file")]);
    let ours = f.tree(&[("100644", o, b"file")]);
    let theirs = f.tree(&[("100644", t, b"file")]);
    let objects = f.objects();
    let mut result = objects.merge_trees(base, ours, theirs).unwrap();
    result.blobs[0].1 = b"different bytes".to_vec();
    assert!(matches!(
        result.prepare_checkout(&objects, &MarkerOptions::default()),
        Err(PublicationError::ObjectIdentity)
    ));
}

#[test]
fn uncountable_marker_output_is_refused() {
    let f = working();
    let [base, ours, theirs] = trees(&f);
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let mut markers = MarkerOptions::default();
    markers.width = std::num::NonZeroUsize::MAX;
    let mut limits = girt::merge::PreparationLimits::default();
    limits.max_marker_bytes = usize::MAX;

    let prepared =
        result.prepare_checkout_with(&objects, &markers, limits, &AtomicBool::new(false));

    assert!(matches!(
        prepared,
        Err(PublicationError::Limit("marker bytes"))
    ));
}

#[test]
fn marker_output_is_bounded_before_rendering() {
    let f = working();
    let [base, ours, theirs] = trees(&f);
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let mut limits = girt::merge::PreparationLimits::default();
    limits.max_marker_bytes = 0;
    assert!(matches!(
        result.prepare_checkout_with(
            &objects,
            &MarkerOptions::default(),
            limits,
            &AtomicBool::new(false)
        ),
        Err(PublicationError::Limit("marker bytes"))
    ));
}

#[test]
fn index_only_callers_install_clean_generated_content_before_publication() {
    let f = working();
    let b = f.blob(b"a\nb\nc\n");
    let o = f.blob(b"A\nb\nc\n");
    let t = f.blob(b"a\nb\nC\n");
    let base = f.tree(&[("100644", b, b"file")]);
    let ours = f.tree(&[("100644", o, b"file")]);
    let theirs = f.tree(&[("100644", t, b"file")]);
    let objects = f.objects();
    let result = objects.merge_trees(base, ours, theirs).unwrap();
    let plan = result
        .prepare_checkout(&objects, &MarkerOptions::default())
        .unwrap();
    let repo = Repository::open(f.root.path()).unwrap();
    plan.install_objects(&repo.loose_objects()).unwrap();
    let mut edit = repo.edit_index(Default::default()).unwrap();
    edit.replace_index(plan.index().clone()).unwrap();
    edit.commit().unwrap();
    assert_eq!(
        repo.read_index(Default::default())
            .unwrap()
            .unwrap()
            .tree_id(),
        Some(plan.tree_id())
    );
    assert_eq!(git(f.root.path(), &["show", ":file"], b""), b"A\nb\nC\n");
    assert!(!f.root.path().join("file").exists());
}

/// Commits `ours` and `theirs` over one base, with `ours` checked out, and returns the repository.
///
/// `conflicted` conflicts, `merged` merges cleanly, only theirs has `added`, and nobody changes
/// `untouched`. Each side's `.gitattributes` is `attributes` in the order base, ours, theirs.
fn converting(attributes: [&str; 3]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let run = |args: &[&str]| git(path, args, b"");
    let write = |name: &str, text: &str| std::fs::write(path.join(name), text).unwrap();
    run(&["init", "-q", "-b", "main", "--template=", "."]);
    run(&["config", "user.name", "Merge Author"]);
    run(&["config", "user.email", "merge@example.com"]);
    run(&["config", "core.attributesFile", "absent"]);
    run(&["config", "filter.upper.smudge", "tr a-z A-Z"]);
    run(&["config", "filter.upper.clean", "tr A-Z a-z"]);

    write(".gitattributes", attributes[0]);
    write("conflicted", "$Id$\nold\nend\n");
    write("merged", "$Id$\none\ntwo\nthree\nfour\n");
    write("untouched", "same\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "base"]);

    run(&["checkout", "-q", "-b", "theirs"]);
    write(".gitattributes", attributes[2]);
    write("conflicted", "$Id$\nthose\nend\n");
    write("merged", "$Id$\none\ntwo\nthree\nFOUR\n");
    write("added", "new\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "theirs"]);

    run(&["checkout", "-q", "main"]);
    write(".gitattributes", attributes[1]);
    write("conflicted", "$Id$\nthese\nend\n");
    write("merged", "$Id$\nONE\ntwo\nthree\nfour\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "ours"]);

    // Write every file as the committed attributes convert it.
    run(&["rm", "-q", "-r", "--cached", "."]);
    run(&["reset", "-q", "--hard"]);
    root
}

fn commit(root: &std::path::Path, name: &str) -> ObjectId {
    let id = git(root, &["rev-parse", name], b"");
    String::from_utf8(id).unwrap().trim().parse().unwrap()
}

/// Merges `theirs` into the checked out commit through girt, with Git's marker labels.
fn publish_with_filters(
    root: &std::path::Path,
    commands: Commands,
    limits: girt::checkout::Limits,
) -> Result<girt::checkout::Report, PublicationError> {
    let repo = Repository::open(root).unwrap();
    let objects = repo.objects().unwrap();
    let ours = commit(root, "HEAD");
    let merged = objects.merge_commits(ours, commit(root, "theirs")).unwrap();
    let mut markers = MarkerOptions::default();
    markers.ours = b"HEAD".to_vec();
    let plan = merged.result.prepare_checkout(&objects, &markers).unwrap();
    plan.install_objects(&repo.loose_objects()).unwrap();

    let environment = Environment::default().with("GIT_ATTR_NOSYSTEM", "1");
    let mut baseline = repo.filters(&environment, commands).unwrap();
    let mut target = repo
        .filters_for_checkout(&environment, plan.tree_id(), commands)
        .unwrap();
    repo.checkout_merge_with_filters(
        Some(objects.read_commit(ours).unwrap().tree()),
        &plan,
        &mut baseline,
        &mut target,
        limits,
        &AtomicBool::new(false),
    )
}

fn working_files(root: &std::path::Path) -> Vec<(&'static str, String)> {
    [
        ".gitattributes",
        "added",
        "conflicted",
        "merged",
        "untouched",
    ]
    .into_iter()
    .map(|name| (name, std::fs::read_to_string(root.join(name)).unwrap()))
    .collect()
}

const CRLF: &str = "* text eol=crlf\n";
const UPPER: &str = "* filter=upper\n.gitattributes -filter\n";

#[rstest]
#[case::eol([CRLF, CRLF, CRLF])]
#[case::ident(["* ident\n", "* ident\n", "* ident\n"])]
#[case::filter([UPPER, UPPER, UPPER])]
#[case::theirs_adds_eol(["# none\n", "# none\n", CRLF])]
#[case::ours_adds_eol(["# none\n", CRLF, "# none\n"])]
#[case::theirs_removes_eol([CRLF, CRLF, "# none\n"])]
#[case::conflicted_attributes([
    "# none\n",
    "conflicted text eol=crlf\n",
    "merged text eol=crlf\nadded text eol=crlf\n",
])]
fn merged_files_are_converted_as_git_merge_does(#[case] attributes: [&str; 3]) {
    let theirs = converting(attributes);
    let ours = converting(attributes);

    let merge = std::process::Command::new("git")
        .current_dir(theirs.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", theirs.path().join("absent"))
        .args(["merge", "-q", "theirs"])
        .output()
        .unwrap();
    assert_eq!(merge.status.code(), Some(1), "{merge:?}");
    let report = publish_with_filters(ours.path(), Commands::Run, Default::default()).unwrap();

    assert!(report.index_published);
    assert_eq!(working_files(ours.path()), working_files(theirs.path()));
    assert_eq!(
        git(ours.path(), &["ls-files", "--stage"], b""),
        git(theirs.path(), &["ls-files", "--stage"], b"")
    );
}

#[test]
fn a_refused_filter_command_leaves_the_checkout_unchanged() {
    let root = converting(["# none\n", "# none\n", UPPER]);
    let files = |root: &std::path::Path| {
        ["conflicted", "merged", "untouched", ".git/index"]
            .map(|name| std::fs::read(root.join(name)).unwrap())
    };
    let before = files(root.path());

    let error =
        publish_with_filters(root.path(), Commands::Refuse, Default::default()).unwrap_err();

    assert!(
        matches!(&error, PublicationError::Checkout(failure) if failure.report.applied.is_empty()),
        "{error:?}"
    );
    assert_eq!(files(root.path()), before);
    assert!(!root.path().join("added").exists());
}

#[test]
fn a_file_the_merge_keeps_is_not_filtered() {
    let root = converting(["# none\n", "# none\n", "untouched filter=upper\n"]);

    publish_with_filters(root.path(), Commands::Refuse, Default::default()).unwrap();

    assert_eq!(
        std::fs::read_to_string(root.path().join("untouched")).unwrap(),
        "same\n"
    );
}

/// The merged files hold 98 bytes, because `untouched` keeps its CRLF ending.
#[test]
fn the_size_limit_counts_kept_files_as_they_are_on_disk() {
    let root = converting([CRLF, CRLF, "# none\n"]);
    let mut limits = girt::checkout::Limits::default();
    limits.max_worktree_bytes = 97;

    let error = publish_with_filters(root.path(), Commands::Run, limits).unwrap_err();
    limits.max_worktree_bytes = 98;
    let report = publish_with_filters(root.path(), Commands::Run, limits).unwrap();

    assert!(
        matches!(&error, PublicationError::Checkout(failure) if failure.report.applied.is_empty()),
        "{error:?}"
    );
    assert!(report.index_published);
}
