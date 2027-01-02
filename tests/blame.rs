//! Independently generated histories, observed through the installed Git executable.
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use girt::blame::{Error, Limits, Options};
use girt::{ObjectId, Repo, Repository};
use rstest::rstest;

fn git(path: &Path, args: &[&str]) -> String {
    git_at(path, args, 1700000000)
}
fn git_at(path: &Path, args: &[&str], seconds: i64) -> String {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let output = command
        .current_dir(path)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", path.join("absent"))
        .env("GIT_AUTHOR_DATE", format!("@{seconds} +0000"))
        .env("GIT_COMMITTER_DATE", format!("@{seconds} +0000"))
        .env("GIT_AUTHOR_NAME", "Author")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "Author")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
fn commit(path: &Path, content: &[u8], name: &str) {
    std::fs::write(path.join(name), content).unwrap();
    git(path, &["add", "-A"]);
    git(
        path,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "change"],
    );
}
fn fixture(format: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    git(
        directory.path(),
        &[
            "init",
            "-q",
            "--initial-branch=main",
            &format!("--object-format={format}"),
        ],
    );
    commit(directory.path(), b"alpha\nbeta\ngamma\ndelta\n", "old");
    directory
}
fn actual(handle: &Repo, path: &str) -> Vec<(String, usize, String)> {
    handle
        .blame("HEAD", path.as_bytes())
        .unwrap()
        .into_iter()
        .flat_map(|h| {
            (0..h.line_count).map(move |offset| {
                (
                    h.commit.to_string(),
                    h.original_start + offset,
                    String::from_utf8(h.original_path.clone()).unwrap(),
                )
            })
        })
        .collect()
}
fn oracle(path: &Path, file: &str) -> Vec<(String, usize, String)> {
    let output = git(path, &["blame", "--line-porcelain", "HEAD", "--", file]);
    let mut result = Vec::new();
    let mut origin = (String::new(), 0, String::new());
    for line in output.lines() {
        if line.starts_with('\t') {
            result.push(origin.clone());
        } else if let Some(path) = line.strip_prefix("filename ") {
            origin.2 = path.to_owned();
        } else {
            let fields: Vec<_> = line.split(' ').collect();
            if fields.len() >= 3
                && fields[0].len() >= 40
                && fields[0].bytes().all(|b| b.is_ascii_hexdigit())
            {
                origin.0 = fields[0].to_owned();
                origin.1 = fields[1].parse().unwrap();
            }
        }
    }
    result
}
#[rstest]
#[case::sha1("sha1")]
#[case::sha256("sha256")]
fn edited_rename_and_unterminated_lines_match_git(#[case] format: &str) {
    let dir = fixture(format);
    git(dir.path(), &["mv", "old", "new"]);
    commit(dir.path(), b"alpha\ninserted\nbeta\ngamma\ndelta\n", "new");
    commit(dir.path(), b"alpha\ninserted\nbeta\nDELTA", "new");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "new"), oracle(dir.path(), "new"));
}

/// Original repeated block: Git's default attributes the inserted header/body before the
/// earlier block; --no-indent-heuristic attributes the later identical pair instead.
#[rstest]
fn repetitive_code_uses_default_indent_heuristic(#[values("sha1", "sha256")] format: &str) {
    let dir = fixture(format);
    commit(dir.path(), b"head\n\nhead\n  body\n}\n}\n\n\n}\n", "code");
    commit(
        dir.path(),
        b"head\n\nhead\n  body\nhead\n  body\n}\n}\n\n\n}\n",
        "code",
    );
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "code"), oracle(dir.path(), "code"));
}

fn merge_fixture(both: bool) -> tempfile::TempDir {
    let dir = fixture("sha1");
    git(dir.path(), &["checkout", "-qb", "side"]);
    commit(dir.path(), b"alpha\nbeta\ngamma\nSIDE\n", "old");
    git(dir.path(), &["checkout", "-q", "main"]);
    let content = if both {
        b"MAIN\nbeta\ngamma\ndelta\n".as_slice()
    } else {
        b"alpha\nbeta\ngamma\ndelta\n".as_slice()
    };
    commit(dir.path(), content, "other");
    if both {
        commit(dir.path(), content, "old");
    }
    git(
        dir.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "-q",
            "--no-ff",
            "side",
            "-m",
            "merge",
        ],
    );
    dir
}
#[rstest]
#[case::ordinary(false)]
#[case::both_parents(true)]
fn merges_attribute_edits_from_both_parents(#[case] both: bool) {
    let dir = merge_fixture(both);
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
}
#[test]
fn limits_cancellation_binary_and_shallow_are_explicit() {
    let dir = fixture("sha1");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    let objects = handle.repository().objects().unwrap();
    let id = handle.rev_parse("HEAD").unwrap();
    let mut limits = Limits::default();
    limits.max_steps = 0;
    assert!(matches!(
        objects.blame_with(id, b"old", limits, &AtomicBool::new(false)),
        Err(Error::Limit("history"))
    ));
    assert!(matches!(
        objects.blame_with(id, b"old", Limits::default(), &AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        objects.blame(id, b"../old"),
        Err(Error::InvalidPath)
    ));
    assert!(matches!(objects.blame(id, b"absent"), Err(Error::Absent)));
    commit(dir.path(), b"binary\0content", "binary");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert!(matches!(
        handle
            .blame("HEAD", b"binary")
            .unwrap_err()
            .downcast_ref::<Error>(),
        Some(Error::Binary)
    ));
    std::fs::write(dir.path().join(".git/shallow"), format!("{id}\n")).unwrap();
    let repo = Repository::open(dir.path()).unwrap();
    assert!(matches!(
        repo.objects().unwrap().blame(id, b"old"),
        Err(Error::Shallow(_))
    ));
}

#[test]
fn merge_matching_second_parent_preserves_its_origins() {
    let dir = fixture("sha1");
    git(dir.path(), &["checkout", "-qb", "side"]);
    commit(dir.path(), b"alpha\nSIDE\ngamma\ndelta\n", "old");
    git(dir.path(), &["checkout", "-q", "main"]);
    commit(dir.path(), b"MAIN\nbeta\ngamma\ndelta\n", "old");
    git(
        dir.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--no-commit",
            "-s",
            "ours",
            "side",
        ],
    );
    git(dir.path(), &["checkout", "side", "--", "old"]);
    git(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "take side"],
    );
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
}

#[rstest]
#[case::lines(Limits::default().with_max_lines(1), "lines")]
#[case::bytes(Limits::default().with_max_bytes(1), "bytes")]
fn whole_walk_limits_refuse_partial_results(#[case] limits: Limits, #[case] name: &'static str) {
    let dir = fixture("sha1");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    let id = handle.rev_parse("HEAD").unwrap();
    assert!(
        matches!(handle.repository().objects().unwrap().blame_with(id, b"old", limits, &AtomicBool::new(false)), Err(Error::Limit(found)) if found == name)
    );
}

#[test]
fn empty_file_has_no_attribution_ranges() {
    let dir = fixture("sha1");
    commit(dir.path(), b"", "empty");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert!(handle.blame("HEAD", b"empty").unwrap().is_empty());
}

#[test]
fn byte_paths_and_non_utf8_lines_are_preserved() {
    let dir = fixture("sha1");
    let repo = Repository::open(dir.path()).unwrap();
    let loose = repo.loose_objects();
    let blob = loose.write_blob(b"first\xff\nsecond\r\n").unwrap();
    let mut tree = girt::tree::TreeEditor::new(&loose);
    tree.set(b"dir/\xff", blob).unwrap();
    let tree = tree.write().unwrap();
    let signature = girt::Signature {
        name: b"Author".to_vec(),
        email: b"a@example.com".to_vec(),
        seconds: 1700000000,
        offset: girt::ZoneOffset::UTC,
    };
    let commit = girt::Commit::builder(tree, signature, b"root")
        .build()
        .unwrap();
    let id = loose.write_commit(&commit).unwrap();
    let result = repo.objects().unwrap().blame(id, b"dir/\xff").unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].original_path, b"dir/\xff");
    assert_eq!(result[0].commit, id);
    assert_eq!(
        (
            result[0].original_start,
            result[0].final_start,
            result[0].line_count
        ),
        (1, 1, 2)
    );
}

#[test]
fn merge_with_independently_identical_edits_matches_git() {
    let dir = fixture("sha1");
    git(dir.path(), &["checkout", "-qb", "side"]);
    commit(dir.path(), b"alpha\nSAME\ngamma\nSIDE\n", "old");
    git(dir.path(), &["checkout", "-q", "main"]);
    commit(dir.path(), b"alpha\nSAME\ngamma\ndelta\n", "old");
    git(
        dir.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--no-commit",
            "-s",
            "ours",
            "side",
        ],
    );
    git(dir.path(), &["checkout", "side", "--", "old"]);
    git(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "take side"],
    );
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
}

#[test]
fn merge_follows_rename_and_edits_from_both_parents() {
    let dir = fixture("sha1");
    git(dir.path(), &["checkout", "-qb", "side"]);
    git(dir.path(), &["mv", "old", "new"]);
    commit(dir.path(), b"alpha\nbeta\ngamma\nSIDE\n", "new");
    git(dir.path(), &["checkout", "-q", "main"]);
    commit(dir.path(), b"MAIN\nbeta\ngamma\ndelta\n", "old");
    git(
        dir.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "-q",
            "--no-ff",
            "side",
            "-m",
            "rename merge",
        ],
    );
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "new"), oracle(dir.path(), "new"));
}

#[test]
fn missing_parent_is_an_error_instead_of_a_root() {
    let dir = fixture("sha1");
    let parent = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    commit(dir.path(), b"alpha\nbeta\ngamma\nchanged\n", "old");
    std::fs::remove_file(
        dir.path()
            .join(".git/objects")
            .join(&parent[..2])
            .join(&parent[2..]),
    )
    .unwrap();
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert!(matches!(
        handle
            .blame("HEAD", b"old")
            .unwrap_err()
            .downcast_ref::<Error>(),
        Some(Error::Operation(_))
    ));
}

#[test]
fn unchanged_history_reuses_verified_blob_under_byte_budget() {
    let dir = fixture("sha1");
    git(
        dir.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "unchanged",
        ],
    );
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    let limits = Limits::default().with_max_bytes(b"alpha\nbeta\ngamma\ndelta\n".len());
    let result = handle
        .blame_with("HEAD", b"old", limits, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(
        result[0].commit.to_string(),
        git(dir.path(), &["rev-parse", "HEAD~"]).trim()
    );
    assert_eq!(result[0].line_count, 4);
}

#[test]
fn directory_replaced_by_regular_file_starts_new_history() {
    let dir = fixture("sha1");
    std::fs::create_dir(dir.path().join("d")).unwrap();
    commit(dir.path(), b"keep\n", "d/f");
    std::fs::remove_dir_all(dir.path().join("d")).unwrap();
    commit(dir.path(), b"keep\nnew file\n", "d");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "d"), oracle(dir.path(), "d"));
}

#[test]
fn text_after_nul_containing_history_matches_git() {
    let dir = fixture("sha1");
    commit(dir.path(), b"retained\nold\0value\n", "f");
    commit(dir.path(), b"retained\nnew value\n", "f");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "f"), oracle(dir.path(), "f"));
}

#[test]
fn empty_file_at_shallow_boundary_has_no_origins() {
    let dir = fixture("sha1");
    commit(dir.path(), b"", "empty");
    let id = git(dir.path(), &["rev-parse", "HEAD"]);
    std::fs::write(dir.path().join(".git/shallow"), id).unwrap();
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert!(handle.blame("HEAD", b"empty").unwrap().is_empty());
}

#[rstest]
fn symlink_replaced_by_regular_file_starts_new_history(#[values("true", "false")] symlinks: &str) {
    let dir = fixture("sha1");
    git(dir.path(), &["config", "core.symlinks", symlinks]);
    let repo = Repository::open(dir.path()).unwrap();
    let target = repo.loose_objects().write_blob(b"target\n").unwrap();
    git(
        dir.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{target},link"),
        ],
    );
    git(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "symlink"],
    );
    // Drop the index-only symlink so adding the regular file cannot retain its old mode when
    // core.symlinks=false (the usual Git for Windows setting).
    git(
        dir.path(),
        &["update-index", "--force-remove", "--", "link"],
    );
    commit(dir.path(), b"target\nnew file\n", "link");
    assert!(git(dir.path(), &["ls-tree", "HEAD", "--", "link"]).starts_with("100644 blob "));
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "link"), oracle(dir.path(), "link"));
}

#[test]
fn rename_budget_exhaustion_never_silently_creates_an_origin() {
    let dir = fixture("sha1");
    git(dir.path(), &["mv", "old", "new"]);
    commit(dir.path(), b"alpha\nbeta\ngamma\nchanged\n", "new");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    let limits =
        Limits::default().with_rewrites(girt::rewrites::Limits::default().with_max_pairs(0));
    let error = handle
        .blame_with("HEAD", b"new", limits, &AtomicBool::new(false))
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<Error>(),
            Some(Error::IncompleteRenames)
        ),
        "{error:?}"
    );
}

fn converging_fixture(unequal: bool) -> tempfile::TempDir {
    let dir = fixture("sha1");
    git(dir.path(), &["checkout", "-qb", "side"]);
    std::fs::write(dir.path().join("old"), b"alpha\nbeta\ngamma\nSIDE\n").unwrap();
    git(dir.path(), &["add", "old"]);
    git_at(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "side"],
        1700000001,
    );
    if unequal {
        git_at(
            dir.path(),
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "longer side",
            ],
            1700000002,
        );
    }
    git(dir.path(), &["checkout", "-q", "main"]);
    std::fs::write(dir.path().join("old"), b"MAIN\nbeta\ngamma\ndelta\n").unwrap();
    git(dir.path(), &["add", "old"]);
    git_at(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "main"],
        1700000003,
    );
    git(
        dir.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--no-commit",
            "-s",
            "ours",
            "side",
        ],
    );
    std::fs::write(dir.path().join("old"), b"alpha\nbeta\ngamma\ndelta\n").unwrap();
    git(dir.path(), &["add", "old"]);
    git_at(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "merge"],
        1700000004,
    );
    dir
}
#[rstest]
#[case::equal(false, 8)]
#[case::unequal(true, 10)]
fn converging_merge_groups_share_pending_history_work(#[case] unequal: bool, #[case] steps: usize) {
    let dir = converging_fixture(unequal);
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    let result = handle
        .blame_with(
            "HEAD",
            b"old",
            Limits::default().with_max_steps(steps),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
}

#[test]
fn gitlink_replaced_by_regular_file_starts_new_history() {
    let dir = fixture("sha1");
    let target = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    git(
        dir.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{target},sub"),
        ],
    );
    git(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-qm", "gitlink"],
    );
    commit(dir.path(), b"new file\n", "sub");
    let handle = Repo::new(Repository::open(dir.path()).unwrap());
    assert_eq!(actual(&handle, "sub"), oracle(dir.path(), "sub"));
}

/// The configured list names a reformatting commit, so its lines go to the original author.
#[rstest]
#[case::sha1("sha1")]
#[case::sha256("sha256")]
fn configured_ignored_revisions_match_git(#[case] format: &str) {
    let dir = fixture(format);
    let first = head(dir.path());
    commit(dir.path(), b"ALPHA\nbeta\ngamma\ndelta\n", "old");
    let list = format!("# reformat\n\n  {}  # why\n", head(dir.path()));
    std::fs::write(dir.path().join("list"), list).unwrap();
    git(dir.path(), &["config", "blame.ignoreRevsFile", "list"]);

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
    assert_eq!(actual(&handle, "old")[0].0, first);
}

/// An annotated tag in the list stands for its commit, and an absent object matches nothing.
#[test]
fn ignored_revision_lists_accept_tags_and_absent_objects() {
    let dir = fixture("sha1");
    commit(dir.path(), b"ALPHA\nbeta\ngamma\ndelta\n", "old");
    let ignored = head(dir.path());
    git(dir.path(), &["tag", "-am", "reformat", "reformat"]);
    let tag = git(dir.path(), &["rev-parse", "reformat"]);
    let absent = "1".repeat(40);
    std::fs::write(dir.path().join("list"), format!("{tag}{absent}\n")).unwrap();
    git(dir.path(), &["config", "blame.ignoreRevsFile", "list"]);

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    let expected = [ignored, absent].map(|id| id.parse::<ObjectId>().unwrap());
    assert_eq!(
        handle.configured_ignored_revisions().unwrap(),
        expected.into()
    );
    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
}

/// An empty value discards the lists before it, as Git documents and Git 2.98 does. Git 2.56 still
/// applied them, so this does not compare with the installed Git.
#[test]
fn empty_ignored_revisions_setting_resets_the_list() {
    let dir = fixture("sha1");
    commit(dir.path(), b"ALPHA\nbeta\ngamma\ndelta\n", "old");
    let reformat = head(dir.path());
    std::fs::write(dir.path().join("list"), &reformat).unwrap();
    git(dir.path(), &["config", "blame.ignoreRevsFile", "list"]);
    git(dir.path(), &["config", "--add", "blame.ignoreRevsFile", ""]);

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    assert_eq!(actual(&handle, "old")[0].0, reformat);
}

/// Git 2.98 does not read a list that a later empty value discards either.
#[test]
fn discarded_ignored_revisions_files_are_not_read() {
    let dir = fixture("sha1");
    commit(dir.path(), b"ALPHA\nbeta\ngamma\ndelta\n", "old");
    let reformat = head(dir.path());
    std::fs::write(dir.path().join("list"), &reformat).unwrap();
    for value in ["missing", "", "list"] {
        let args = ["config", "--add", "blame.ignoreRevsFile", value];
        git(dir.path(), &args);
    }

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    let expected = [reformat.parse::<ObjectId>().unwrap()];
    assert_eq!(
        handle.configured_ignored_revisions().unwrap(),
        expected.into()
    );
}

/// The list beside it still applies.
#[test]
fn optional_ignored_revisions_file_can_be_missing() {
    let dir = fixture("sha1");
    let first = head(dir.path());
    commit(dir.path(), b"ALPHA\nbeta\ngamma\ndelta\n", "old");
    std::fs::write(dir.path().join("list"), head(dir.path())).unwrap();
    for value in ["list", ":(optional)missing"] {
        let args = ["config", "--add", "blame.ignoreRevsFile", value];
        git(dir.path(), &args);
    }

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    assert_eq!(actual(&handle, "old"), oracle(dir.path(), "old"));
    assert_eq!(actual(&handle, "old")[0].0, first);
}

/// `:(optional)` excuses a missing file, not one that cannot be looked up.
#[cfg(unix)]
#[test]
fn optional_ignored_revisions_file_must_be_readable_if_present() {
    let dir = fixture("sha1");
    std::os::unix::fs::symlink("loop", dir.path().join("loop")).unwrap();
    let setting = ":(optional)loop";
    git(dir.path(), &["config", "blame.ignoreRevsFile", setting]);

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    let error = handle.blame("HEAD", b"old").unwrap_err();
    assert!(matches!(
        error.downcast_ref(),
        Some(girt::repo::Error::IgnoredRevisionsFile { .. })
    ));
}

/// Git refuses to blame too, rather than showing an answer that ignores the setting.
#[test]
fn missing_ignored_revisions_file_is_an_error() {
    let dir = fixture("sha1");
    git(dir.path(), &["config", "blame.ignoreRevsFile", "missing"]);

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    let error = handle.blame("HEAD", b"old").unwrap_err();
    assert!(matches!(
        error.downcast_ref(),
        Some(girt::repo::Error::IgnoredRevisionsFile { .. })
    ));
}

#[test]
fn abbreviated_ignored_revision_is_an_error() {
    let dir = fixture("sha1");
    let list = format!("# reformat\n{}\n", &head(dir.path())[..12]);
    std::fs::write(dir.path().join("list"), list).unwrap();

    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    let error = handle
        .read_ignored_revisions(dir.path().join("list"))
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref(),
        Some(girt::repo::Error::IgnoredRevision { line: 2, .. })
    ));
}

/// Explicit options replace the configured list, so a caller can opt out of it.
#[test]
fn explicit_options_do_not_read_the_configured_list() {
    let dir = fixture("sha1");
    git(dir.path(), &["config", "blame.ignoreRevsFile", "missing"]);
    let handle = Repo::new(Repository::open(dir.path()).unwrap());

    let hunks = handle
        .blame_with_options("HEAD", b"old", &Options::default(), &AtomicBool::new(false))
        .unwrap();

    assert_eq!(hunks.len(), 1);
}

/// Two branches rewrite a file, a merge rewrites it again, and one more commit follows.
///
/// The second branch commit, the merge and the last commit are ignored. That covers lines carried
/// through several ignored commits, and merges whose lines come from either parent.
#[rstest]
fn ignored_revisions_match_git_on_generated_histories(
    #[values(1, 2, 3, 4, 5, 6, 7, 8)] seed: u64,
    #[values("sha1", "sha256")] format: &str,
) {
    let mut random = Random(seed);
    let dir = fixture(format);
    let base: Vec<String> = (0..60).map(|_| random.line()).collect();
    commit_lines(dir.path(), &base);
    git(dir.path(), &["branch", "side"]);
    let left = random.rewrite(&base);
    commit_lines(dir.path(), &left);
    git(dir.path(), &["checkout", "-q", "side"]);
    let right = random.rewrite(&base);
    commit_lines(dir.path(), &right);
    let ignored_side = head(dir.path());
    git(dir.path(), &["merge", "-q", "-s", "ours", "main"]);
    let merged = random.rewrite(&left);
    std::fs::write(dir.path().join("old"), merged.join("\n")).unwrap();
    git(
        dir.path(),
        &["commit", "-q", "-a", "--amend", "-m", "merge"],
    );
    let ignored_merge = head(dir.path());
    commit_lines(dir.path(), &random.rewrite(&merged));
    let ignored_last = head(dir.path());

    let ignored = [ignored_side, ignored_merge, ignored_last];
    let options = Options::default().with_ignored(ignored.iter().map(|id| id.parse().unwrap()));
    let objects = Repository::open(dir.path()).unwrap().objects().unwrap();
    let hunks = objects
        .blame_with_options(
            ignored[2].parse().unwrap(),
            b"old",
            &options,
            &AtomicBool::new(false),
        )
        .unwrap();
    let actual: Vec<_> = hunks
        .iter()
        .flat_map(|hunk| {
            (0..hunk.line_count).map(|offset| IgnoredOrigin {
                commit: hunk.commit.to_string(),
                line: hunk.original_start + offset,
                reassigned: hunk.reassigned,
                unblamable: hunk.unblamable,
            })
        })
        .collect();

    assert_eq!(actual, git_ignoring(dir.path(), &ignored));
}

#[derive(Debug, Default, Eq, PartialEq)]
struct IgnoredOrigin {
    commit: String,
    line: usize,
    reassigned: bool,
    unblamable: bool,
}

/// `git blame --ignore-rev` for `old`, with the marks its porcelain output adds.
fn git_ignoring(path: &Path, ignored: &[String]) -> Vec<IgnoredOrigin> {
    let mut args = vec![
        "-c",
        "blame.markIgnoredLines=true",
        "-c",
        "blame.markUnblamableLines=true",
        "blame",
        "--line-porcelain",
    ];
    for id in ignored {
        args.extend(["--ignore-rev", id]);
    }
    args.extend(["HEAD", "--", "old"]);

    let mut origins = Vec::new();
    let mut origin = IgnoredOrigin::default();
    for line in git(path, &args).lines() {
        let fields: Vec<_> = line.split(' ').collect();
        if line.starts_with('\t') {
            origins.push(std::mem::take(&mut origin));
        } else if fields[0].len() >= 40 {
            origin.commit = fields[0].to_owned();
            origin.line = fields[1].parse().unwrap();
        } else if line == "ignored" {
            origin.reassigned = true;
        } else if line == "unblamable" {
            origin.unblamable = true;
        }
    }
    origins
}

fn commit_lines(path: &Path, lines: &[String]) {
    commit(path, lines.join("\n").as_bytes(), "old");
}

fn head(path: &Path) -> String {
    git(path, &["rev-parse", "HEAD"]).trim().to_owned()
}

/// A small xorshift generator, so that failures repeat.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn word(&mut self) -> String {
        let length = 1 + self.below(8);
        (0..length)
            .map(|_| char::from(b"abcdefghijklmnop_(){};"[self.below(22)]))
            .collect()
    }

    /// Long enough that two lines are unlikely to be equal, which would allow several diffs.
    fn line(&mut self) -> String {
        let words: Vec<_> = (0..3 + self.below(5)).map(|_| self.word()).collect();
        words.join(" ")
    }

    /// Changes most lines in the ways a reformatting or refactoring commit does.
    fn rewrite(&mut self, lines: &[String]) -> Vec<String> {
        let mut result = Vec::new();
        for line in lines {
            match self.below(12) {
                0 => {}
                1..=3 => result.push(format!("  {line}")),
                4 => result.push(line.to_uppercase()),
                5 => result.push(format!("{line} {}", self.word())),
                6 => {
                    let (start, end) = line.split_once(' ').unwrap_or((line, ";"));
                    result.extend([start.to_owned(), format!("    {end}")]);
                }
                7 => {
                    let last = result.pop().unwrap_or_default();
                    result.push(format!("{last} {line}"));
                }
                8 => {
                    let place = self.below(result.len() + 1);
                    result.insert(place, format!("{line};"));
                }
                9 => result.extend([line.clone(), self.line()]),
                _ => result.push(line.clone()),
            }
        }
        result
    }
}
