//! rerere compatibility with the Git executable: resolutions recorded by one tool replay in the
//! other.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "support/rerere_git.rs"]
mod support;

use std::path::Path;
use std::time::{Duration, SystemTime};

use girt::Repository;
use girt::rerere::{self, Rerere};
use girt::workflow::Environment;
use rstest::rstest;
use support::{git, run};

/// A repository where merging `side` into `main` conflicts in `f` (and `g` when `two`).
fn conflicting(style: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    git(path, &["init", "-q", "-b", "main", "--template=", "."]);
    git(path, &["config", "merge.conflictStyle", style]);
    // Git 2.54 expires old entries in the background after a commit.
    git(path, &["config", "maintenance.auto", "false"]);
    let write = |name: &str, text: &str| std::fs::write(path.join(name), text).unwrap();

    write("f", "a\nb\nc\nd\ne\nf\ng\n");
    write("g", "1\n2\n3\n");
    git(path, &["add", "."]);
    git(path, &["commit", "-q", "-m", "base"]);
    git(path, &["checkout", "-q", "-b", "side"]);
    write("f", "a\nSIDE\nc\nd\ne\nf\nS2\n");
    write("g", "1\nTHEIRS\n3\n");
    git(path, &["commit", "-q", "-am", "side"]);
    git(path, &["checkout", "-q", "main"]);
    write("f", "a\nMAIN\nc\nd\ne\nf\nM2\n");
    write("g", "1\nOURS\n3\n");
    git(path, &["commit", "-q", "-am", "main"]);
    root
}

/// Merges `side` without Git's rerere, leaving conflict markers.
fn merge_without_rerere(path: &Path) {
    let output = run(path, &["-c", "rerere.enabled=false", "merge", "side"]);
    assert!(!output.status.success(), "merge should conflict");
}

fn read(path: &Path, name: &str) -> String {
    std::fs::read_to_string(path.join(name)).unwrap()
}

fn paths(names: &[&str]) -> Vec<Vec<u8>> {
    names.iter().map(|n| n.as_bytes().to_vec()).collect()
}

#[test]
fn girt_replays_a_resolution_git_recorded() {
    for style in ["merge", "diff3", "zdiff3"] {
        let root = conflicting(style);
        let path = root.path();
        git(path, &["config", "rerere.enabled", "true"]);

        // Git records the conflict and, on commit, the resolution.
        assert!(!run(path, &["merge", "side"]).status.success());
        std::fs::write(path.join("f"), "a\nRESOLVED\nc\nd\ne\nf\nBOTH\n").unwrap();
        std::fs::write(path.join("g"), "1\nOURS+THEIRS\n3\n").unwrap();
        git(path, &["add", "f", "g"]);
        git(path, &["commit", "-q", "--no-edit"]);
        git(path, &["reset", "-q", "--hard", "HEAD~1"]);

        merge_without_rerere(path);
        let repo = Repository::open(path).unwrap();
        assert!(rerere::is_enabled(&repo).unwrap());
        let mut rerere = Rerere::open(&repo).unwrap();
        let report = rerere.run(&paths(&["f", "g"])).unwrap();

        assert_eq!(report.replayed, paths(&["f", "g"]), "{style}");
        assert_eq!(read(path, "f"), "a\nRESOLVED\nc\nd\ne\nf\nBOTH\n");
        assert_eq!(read(path, "g"), "1\nOURS+THEIRS\n3\n");
        assert!(rerere.tracked().is_empty());
    }
}

#[test]
fn git_replays_a_resolution_girt_recorded() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    merge_without_rerere(path);

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    let report = rerere.run(&paths(&["f", "g"])).unwrap();
    assert_eq!(report.recorded_conflicts, paths(&["f", "g"]));
    assert_eq!(git(path, &["rerere", "status"]), "f\ng");
    assert_eq!(rerere.remaining().unwrap(), paths(&["f", "g"]));

    std::fs::write(path.join("f"), "a\nMINE\nc\nd\ne\nf\nTOO\n").unwrap();
    let report = rerere.run(&[]).unwrap();
    assert_eq!(report.recorded_resolutions, paths(&["f"]));
    assert_eq!(git(path, &["rerere", "status"]), "g");

    // Git sees the remaining conflict and replays girt's resolution in a fresh merge.
    git(path, &["checkout", "-q", "-f", "main"]);
    std::fs::remove_file(path.join(".git/MERGE_RR")).ok();
    let output = run(path, &["merge", "side"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Resolved 'f' using previous resolution."),
        "{stderr}"
    );
    assert_eq!(read(path, "f"), "a\nMINE\nc\nd\ne\nf\nTOO\n");
}

#[test]
fn context_changes_still_replay_and_variants_are_separate() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    merge_without_rerere(path);
    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    rerere.run(&paths(&["g"])).unwrap();
    std::fs::write(path.join("g"), "1\nPICKED\n3\n").unwrap();
    rerere.run(&[]).unwrap();

    // The same conflict with different surrounding lines replays through a three-way merge.
    git(path, &["checkout", "-q", "-f", "main"]);
    std::fs::write(path.join("g"), "0\n1\nOURS\n3\n").unwrap();
    git(path, &["commit", "-q", "-am", "context"]);
    merge_without_rerere(path);
    let mut rerere = Rerere::open(&repo).unwrap();
    let report = rerere.run(&paths(&["g"])).unwrap();
    assert_eq!(report.replayed, paths(&["g"]));
    assert_eq!(read(path, "g"), "0\n1\nPICKED\n3\n");

    // Git reads girt's files: its own `rerere diff` and `status` agree there is nothing left.
    assert_eq!(git(path, &["rerere", "status"]), "");
}

#[test]
fn auto_update_stages_replayed_files() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    git(path, &["config", "rerere.autoUpdate", "true"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    std::fs::write(path.join("g"), "1\nKEPT\n3\n").unwrap();
    git(path, &["add", "g"]);
    git(path, &["rerere"]);
    git(path, &["checkout", "-q", "-f", "main"]);
    std::fs::remove_file(path.join(".git/MERGE_RR")).ok();

    merge_without_rerere(path);
    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    let report = rerere.run(&paths(&["f", "g"])).unwrap();
    assert_eq!(report.staged, paths(&["g"]));
    let status = git(path, &["status", "--porcelain"]);
    assert!(status.contains("M  g"), "{status}");
    assert!(status.contains("UU f"), "{status}");
}

#[test]
fn forget_and_gc_follow_git() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    std::fs::write(path.join("g"), "1\nFIRST\n3\n").unwrap();
    git(path, &["rerere"]);

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    assert_eq!(rerere.forget(&paths(&["g"])).unwrap(), paths(&["g"]));
    // Git now sees `g` as unresolved again, with no recorded resolution.
    assert_eq!(git(path, &["rerere", "status"]), "f\ng");

    // Unresolved entries expire after 15 days, resolved ones after 60, as Git counts them.
    let later = SystemTime::now() + Duration::from_secs(16 * 24 * 60 * 60);
    let removed = rerere::gc(&repo, later).unwrap().removed;
    assert_eq!(removed.len(), 2);
    assert_eq!(
        std::fs::read_dir(path.join(".git/rr-cache"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn gc_expires_variants_separately() {
    let root = conflicting("merge");
    let path = root.path();
    let directory = path.join(".git/rr-cache/27d08dca9e6e45868a32cd28625ad61784a53d0e");
    std::fs::create_dir_all(&directory).unwrap();
    for name in ["preimage", "postimage", "preimage.1", "postimage.1"] {
        std::fs::write(directory.join(name), "x\n").unwrap();
    }
    let old = SystemTime::now() - Duration::from_secs(70 * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(directory.join("postimage"))
        .unwrap()
        .set_modified(old)
        .unwrap();

    let repo = Repository::open(path).unwrap();
    let removed = rerere::gc(&repo, SystemTime::now()).unwrap().removed;
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].variant, 0);
    assert!(directory.join("postimage.1").exists());
    assert!(!directory.join("postimage").exists());
}

#[test]
fn a_new_resolution_replays_onto_an_already_tracked_conflict() {
    // `f` and `g` carry the same conflict; resolving `f` lets the next run resolve `g`.
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    git(path, &["init", "-q", "-b", "main", "--template=", "."]);
    git(path, &["config", "rerere.enabled", "true"]);
    for (branch, text) in [("main", "b"), ("side", "SIDE"), ("main", "MAIN")] {
        if branch == "side" {
            git(path, &["checkout", "-q", "-b", "side"]);
        } else if text == "MAIN" {
            git(path, &["checkout", "-q", "main"]);
        }
        for name in ["f", "g"] {
            std::fs::write(path.join(name), format!("a\n{text}\nc\n")).unwrap();
        }
        git(path, &["add", "."]);
        git(path, &["commit", "-q", "-m", text]);
    }
    merge_without_rerere(path);

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    rerere.run(&paths(&["f", "g"])).unwrap();
    std::fs::write(path.join("f"), "a\nBOTH\nc\n").unwrap();
    let report = rerere.run(&paths(&["f", "g"])).unwrap();

    assert_eq!(report.recorded_resolutions, paths(&["f"]));
    assert_eq!(report.replayed, paths(&["g"]));
    assert_eq!(read(path, "g"), "a\nBOTH\nc\n");
}

#[test]
fn auto_update_stages_the_cleaned_content() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    git(path, &["config", "rerere.autoUpdate", "true"]);
    git(path, &["config", "core.autocrlf", "true"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    std::fs::write(path.join("g"), "1\r\nKEPT\r\n3\r\n").unwrap();
    git(path, &["add", "g"]);
    git(path, &["rerere"]);
    git(path, &["checkout", "-q", "-f", "main"]);

    merge_without_rerere(path);
    let repo = Repository::open(path).unwrap();
    let report = Rerere::open(&repo).unwrap().run(&paths(&["g"])).unwrap();
    assert_eq!(report.staged, paths(&["g"]));
    assert_eq!(git(path, &["show", ":g"]), "1\nKEPT\n3");
}

#[test]
fn conflicted_symlinks_are_never_followed() {
    let root = conflicting("merge");
    let path = root.path();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target");
    std::fs::write(&target, "a\n<<<<<<< x\nA\n=======\nB\n>>>>>>> y\n").unwrap();
    std::os::unix::fs::symlink(&target, path.join("link")).unwrap();

    let repo = Repository::open(path).unwrap();
    let report = Rerere::open(&repo).unwrap().run(&paths(&["link"])).unwrap();
    assert!(report.recorded_conflicts.is_empty());
    assert!(!path.join(".git/MERGE_RR").exists());
}

#[test]
fn run_on_index_finds_the_unmerged_paths() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    merge_without_rerere(path);

    let repo = Repository::open(path).unwrap();
    let report = Rerere::open(&repo).unwrap().run_on_index().unwrap();
    assert_eq!(report.recorded_conflicts, paths(&["f", "g"]));
    assert_eq!(git(path, &["rerere", "remaining"]), "f\ng");
}

#[test]
fn delete_conflicts_are_left_to_the_user() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    git(path, &["checkout", "-q", "side"]);
    git(path, &["rm", "-q", "g"]);
    git(path, &["commit", "-q", "-m", "drop g"]);
    git(path, &["checkout", "-q", "main"]);
    merge_without_rerere(path);

    let repo = Repository::open(path).unwrap();
    let report = Rerere::open(&repo).unwrap().run_on_index().unwrap();
    assert_eq!(report.recorded_conflicts, paths(&["f"]));
    assert_eq!(rerere::unhandled(&repo).unwrap(), paths(&["g"]));
    assert_eq!(git(path, &["rerere", "remaining"]), "f\ng");
}

/// Sets `attributes` in `info/attributes`, which applies before and after every checkout.
fn set_attributes(path: &Path, attributes: &str) {
    std::fs::create_dir_all(path.join(".git/info")).unwrap();
    std::fs::write(path.join(".git/info/attributes"), attributes).unwrap();
}

/// The only `rr-cache` file called `name`.
fn recorded(path: &Path, name: &str) -> String {
    let entry = std::fs::read_dir(path.join(".git/rr-cache")).unwrap();
    let entry = entry.map(|entry| entry.unwrap().path()).next().unwrap();
    std::fs::read_to_string(entry.join(name)).unwrap()
}

#[test]
fn an_unresolved_file_with_long_markers_is_not_recorded_as_resolved() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    set_attributes(path, "* conflict-marker-size=32\n");
    assert!(!run(path, &["merge", "side"]).status.success());

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    let report = rerere.run_on_index().unwrap();

    assert_eq!(report, rerere::Report::default());
    assert_eq!(rerere.remaining().unwrap(), paths(&["f", "g"]));
    assert_eq!(git(path, &["rerere", "remaining"]), "f\ng");
}

/// Git accepts any positive integer and uses seven for everything else.
#[rstest]
#[case::long("g conflict-marker-size=32", 32)]
#[case::short("g conflict-marker-size=5", 5)]
#[case::signed("g conflict-marker-size=+9", 9)]
#[case::leading_zero("g conflict-marker-size=010", 10)]
#[case::zero("g conflict-marker-size=0", 7)]
#[case::negative("g conflict-marker-size=-3", 7)]
#[case::trailing_text("g conflict-marker-size=10x", 7)]
#[case::too_large("g conflict-marker-size=99999999999", 7)]
#[case::empty("g conflict-marker-size=", 7)]
#[case::set("g conflict-marker-size", 7)]
#[case::unset("g -conflict-marker-size", 7)]
#[case::other_path("f conflict-marker-size=32", 7)]
fn conflicts_are_recorded_with_gits_marker_width(#[case] attributes: &str, #[case] width: usize) {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    set_attributes(path, attributes);
    merge_without_rerere(path);

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    rerere.run(&paths(&["g"])).unwrap();
    let girt_id = rerere.tracked()[0].id.to_string();
    let girt_preimage = recorded(path, "preimage");
    rerere.clear().unwrap();
    std::fs::write(path.join("f"), "resolved\n").unwrap();
    git(path, &["add", "f"]);
    git(path, &["rerere"]);

    let markers = |c: &str| c.repeat(width);
    let expected = format!(
        "1\n{}\nOURS\n{}\nTHEIRS\n{}\n3\n",
        markers("<"),
        markers("="),
        markers(">")
    );
    assert_eq!(girt_preimage, expected);
    assert_eq!(recorded(path, "preimage"), expected);
    let merge_rr = std::fs::read_to_string(path.join(".git/MERGE_RR")).unwrap();
    assert_eq!(merge_rr, format!("{girt_id}\tg\0"));
}

#[test]
fn girt_replays_a_resolution_git_recorded_with_long_markers() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    set_attributes(path, "* conflict-marker-size=32\n");
    assert!(!run(path, &["merge", "side"]).status.success());
    std::fs::write(path.join("g"), "1\nPICKED\n3\n").unwrap();
    git(path, &["rerere"]);
    git(path, &["reset", "-q", "--hard"]);

    merge_without_rerere(path);
    let repo = Repository::open(path).unwrap();
    let report = Rerere::open(&repo).unwrap().run(&paths(&["g"])).unwrap();

    assert_eq!(report.replayed, paths(&["g"]));
    assert_eq!(read(path, "g"), "1\nPICKED\n3\n");
}

#[test]
fn git_replays_a_resolution_girt_recorded_with_long_markers() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    set_attributes(path, "* conflict-marker-size=32\n");
    merge_without_rerere(path);
    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    rerere.run(&paths(&["g"])).unwrap();
    std::fs::write(path.join("g"), "1\nPICKED\n3\n").unwrap();
    rerere.run(&[]).unwrap();
    git(path, &["reset", "-q", "--hard"]);

    assert!(!run(path, &["merge", "side"]).status.success());

    assert_eq!(read(path, "g"), "1\nPICKED\n3\n");
}

#[test]
fn forget_finds_a_resolution_recorded_with_long_markers() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    set_attributes(path, "g conflict-marker-size=32\n");
    assert!(!run(path, &["merge", "side"]).status.success());
    std::fs::write(path.join("g"), "1\nWRONG\n3\n").unwrap();
    git(path, &["rerere"]);

    let repo = Repository::open(path).unwrap();
    let forgotten = Rerere::open(&repo).unwrap().forget(&paths(&["g"])).unwrap();

    assert_eq!(forgotten, paths(&["g"]));
    assert_eq!(git(path, &["rerere", "status"]), "f\ng");
}

/// Git records the unresolved file as the resolution here; girt keeps tracking the conflict.
#[test]
fn a_changed_marker_width_does_not_make_a_conflict_look_resolved() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    set_attributes(path, "* conflict-marker-size=32\n");

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    let unresolved = rerere.run_on_index().unwrap();
    let remaining = rerere.remaining().unwrap();
    std::fs::write(path.join("g"), "1\nPICKED\n3\n").unwrap();
    let resolved = rerere.run_on_index().unwrap();

    assert_eq!(unresolved, rerere::Report::default());
    assert_eq!(remaining, paths(&["f", "g"]));
    assert_eq!(resolved.recorded_resolutions, paths(&["g"]));
}

#[test]
fn a_changed_marker_width_does_not_make_a_partly_resolved_file_look_resolved() {
    let root = conflicting("merge");
    let path = root.path();
    git(path, &["config", "rerere.enabled", "true"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    set_attributes(path, "* conflict-marker-size=32\n");
    // `f` has two conflicts. Only the first is resolved.
    std::fs::write(
        path.join("f"),
        "a\nBOTH\nc\nd\ne\nf\n<<<<<<< HEAD\nM2\n=======\nS2\n>>>>>>> side\n",
    )
    .unwrap();

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    let report = rerere.run_on_index().unwrap();

    assert_eq!(report, rerere::Report::default());
    assert_eq!(rerere.remaining().unwrap(), paths(&["f", "g"]));
}

#[test]
fn a_line_as_wide_as_the_new_markers_does_not_hide_the_recorded_conflict() {
    let root = conflicting("merge");
    let path = root.path();
    let line = "<".repeat(32);
    git(path, &["config", "rerere.enabled", "true"]);
    std::fs::write(path.join("g"), format!("1\nOURS\n3\n{line}\n")).unwrap();
    git(path, &["commit", "-q", "-am", "line"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    set_attributes(path, "* conflict-marker-size=32\n");

    let repo = Repository::open(path).unwrap();
    let mut rerere = Rerere::open(&repo).unwrap();
    let report = rerere.run_on_index().unwrap();

    assert_eq!(report, rerere::Report::default());
    assert_eq!(rerere.remaining().unwrap(), paths(&["f", "g"]));
}

/// A file about conflicts sets the attribute so that its examples are not taken for conflicts.
#[test]
fn a_resolution_can_contain_markers_of_another_width() {
    let root = conflicting("merge");
    let path = root.path();
    let example = "<<<<<<<\n<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs\n";
    git(path, &["config", "rerere.enabled", "true"]);
    set_attributes(path, "* conflict-marker-size=32\n");
    std::fs::write(path.join("g"), format!("1\nOURS\n3\n{example}")).unwrap();
    git(path, &["commit", "-q", "-am", "example"]);
    assert!(!run(path, &["merge", "side"]).status.success());
    std::fs::write(path.join("g"), format!("1\nPICKED\n3\n{example}")).unwrap();

    let repo = Repository::open(path).unwrap();
    let report = Rerere::open(&repo).unwrap().run_on_index().unwrap();

    assert_eq!(report.recorded_resolutions, paths(&["g"]));
}

#[test]
fn the_environment_locates_the_users_attributes() {
    let root = conflicting("merge");
    let path = root.path();
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".config/git")).unwrap();
    std::fs::write(
        home.path().join(".config/git/attributes"),
        "* conflict-marker-size=32\n",
    )
    .unwrap();
    set_attributes(path, "* conflict-marker-size=32\n");
    merge_without_rerere(path);
    set_attributes(path, "");

    let repo = Repository::open(path).unwrap();
    let environment = [("HOME", home.path())].into_iter().collect::<Environment>();
    let mut rerere = Rerere::open(&repo).unwrap().with_environment(environment);
    let report = rerere.run_on_index().unwrap();

    assert_eq!(report.recorded_conflicts, paths(&["f", "g"]));
}
