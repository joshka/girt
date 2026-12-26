//! Independent Git CLI comparisons and public inference contracts in both formats.
#[path = "support/rewrite_git.rs"]
mod fixture;

use std::sync::atomic::AtomicBool;

use fixture::{Fixture, git, git_output, git_result};
use girt::config::{ConfigFile, ConfigInputs, ConfigScope};
use girt::rewrites::{Copies, Error, Kind, Limits, Options};
use girt::tree_diff::Entry;
use girt::{ObjectId, PackLimits, Repository};
use rstest::rstest;

#[rstest]
#[case::exact(b"a\nb\nc\nd\n", b"a\nb\nc\nd\n", Some(100))]
#[case::half(b"a\nb\nc\nd\n", b"a\nb\nx\ny\n", Some(50))]
#[case::below(b"a\nb\nc\nd\n", b"a\nx\ny\nz\n", None)]
#[case::reordered(b"a\nb\nc\nd\n", b"d\nc\nb\na\n", Some(100))]
#[case::binary(b"\0\na\nb\nc\n", b"\0\na\nb\nx\n", Some(75))]
#[case::binary_exact(b"\0binary", b"\0binary", Some(100))]
#[case::crlf(b"a\r\nb\r\n", b"a\nb\n", Some(66))]
#[case::fragment(b"a\nb", b"a\nc", Some(66))]
#[case::empty(b"", b"", None)]
fn git_similarity(
    #[values("sha1", "sha256")] format: &str,
    #[case] before: &[u8],
    #[case] after: &[u8],
    #[case] expected: Option<u8>,
) {
    let f = Fixture::new(format);
    let old = f.tree(&[("100644", f.blob(before), b"old")]);
    let new = f.tree(&[("100755", f.blob(after), b"new")]);
    let records = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default().with_track_empty(false),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(records.first().map(|r| r.similarity), expected);
    let observed = git(
        f.root.path(),
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-status",
            "-z",
            "-M50%",
            "--no-rename-empty",
            &old.to_string(),
            &new.to_string(),
        ],
        b"",
    );
    let expected_git = expected.map_or_else(
        || b"A\0new\0D\0old\0".to_vec(),
        |score| format!("R{score:03}\0old\0new\0").into_bytes(),
    );
    assert_eq!(observed, expected_git);
}

#[rstest]
#[case::copy(Copies::Modified, true)]
#[case::rename_only(Copies::Disabled, false)]
fn modified_source(
    #[values("sha1", "sha256")] format: &str,
    #[case] copies: Copies,
    #[case] detected: bool,
) {
    let f = Fixture::new(format);
    let source = f.blob(b"a\nb\nc\nd\n");
    let old = f.tree(&[("100644", source, b"source")]);
    let new = f.tree(&[
        ("100644", f.blob(b"changed\n"), b"source"),
        ("100644", f.blob(b"a\nb\nc\nx\n"), b"target"),
    ]);
    let records = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default().with_copies(copies),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(records.len(), usize::from(detected));
    assert_eq!(
        records.first().map(|r| (r.source_id, r.kind, r.similarity)),
        detected.then_some((source, Kind::Copy, 75))
    );
    assert_eq!(
        git(
            f.root.path(),
            &[
                "diff-tree",
                "-r",
                "--no-commit-id",
                "--name-status",
                "-C50%",
                &old.to_string(),
                &new.to_string()
            ],
            b""
        ),
        b"M\tsource\nC075\tsource\ttarget\n"
    );
}

#[rstest]
fn modified_postimage_reports_preimage_id(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let before = f.blob(b"foo\n");
    let after = f.blob(b"bar\n");
    let old = f.tree(&[("100644", before, b"source")]);
    let new = f.tree(&[("100644", after, b"source"), ("100644", after, b"target")]);
    let records = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default().with_copies(Copies::ModifiedPostimage),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].source_id, before);
    assert_eq!(records[0].target_id, after);
    assert_eq!(records[0].similarity, 100);
    assert_eq!(records[0].kind, Kind::Copy);
}

#[rstest]
fn skips_approximate_binary_but_keeps_exact(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let source = f.blob(b"\0\na\nb\nc\n");
    let edited = f.blob(b"\0\na\nb\nx\n");
    let old = f.tree(&[("100644", source, b"old")]);
    let edited_tree = f.tree(&[("100644", edited, b"new")]);
    let exact_tree = f.tree(&[("100644", source, b"new")]);
    let options = Options::default().with_approximate_binary(false);
    let objects = f.objects();
    let edited_records = objects
        .detect_rewrites(
            Some(old),
            Some(edited_tree),
            options,
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(edited_records.is_empty());
    let exact_records = objects
        .detect_rewrites(
            Some(old),
            Some(exact_tree),
            options,
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(exact_records.len(), 1);
    assert_eq!(exact_records[0].similarity, 100);
}

#[rstest]
fn ties_filter_after_inference(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let blob = f.blob(b"same\n");
    let old = f.tree(&[("100644", blob, b"a"), ("100644", blob, b"b")]);
    let new = f.tree(&[
        ("100644", blob, b"c"),
        ("100644", blob, b"d"),
        ("100644", blob, b"e"),
    ]);
    let objects = f.objects();
    let options = Options::default().with_copies(Copies::Modified);
    let all = objects
        .detect_rewrites(
            Some(old),
            Some(new),
            options,
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    let filtered = objects
        .detect_rewrites(
            Some(old),
            Some(new),
            options,
            Limits::default(),
            Some(&[b"e"]),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(
        all.iter().map(|r| (&r.source, r.kind)).collect::<Vec<_>>(),
        vec![
            (&b"a".to_vec(), Kind::Rename),
            (&b"b".to_vec(), Kind::Rename),
            (&b"a".to_vec(), Kind::Copy)
        ]
    );
    assert_eq!(filtered, all[2..]);
}

#[rstest]
#[case::symlink("120000", "120000", false)]
#[case::type_change("120000", "100644", false)]
#[case::executable("100644", "100755", true)]
fn modes(
    #[values("sha1", "sha256")] format: &str,
    #[case] old_mode: &str,
    #[case] new_mode: &str,
    #[case] detected: bool,
) {
    let f = Fixture::new(format);
    let blob = f.blob(b"same");
    let old = f.tree(&[(old_mode, blob, b"old")]);
    let new = f.tree(&[(new_mode, blob, b"new")]);
    let records = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default(),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(records.len(), usize::from(detected));
}

#[rstest]
fn file_directory_transition(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let blob = f.blob(b"same");
    let old = f.tree(&[("100644", blob, b"path")]);
    let subtree = f.tree(&[("100644", blob, b"child")]);
    let new = f.tree(&[("040000", subtree, b"path")]);
    let records = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default(),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(
        (&records[0].source, &records[0].target),
        (&b"path".to_vec(), &b"path/child".to_vec())
    );
}

#[rstest]
#[case::exact(b"a\nb\nc\nd\n", true)]
#[case::edited(b"a\nb\nx\ny\n", false)]
fn exact_precedes_candidate_limit(
    #[values("sha1", "sha256")] format: &str,
    #[case] target: &[u8],
    #[case] exact: bool,
) {
    let f = Fixture::new(format);
    let old = f.tree(&[("100644", f.blob(b"a\nb\nc\nd\n"), b"old")]);
    let new = f.tree(&[("100644", f.blob(target), b"new")]);
    let result = f.objects().detect_rewrites(
        Some(old),
        Some(new),
        Options::default().with_candidate_limit(0),
        Limits::default(),
        None,
        &AtomicBool::new(false),
    );
    assert_eq!(result.is_ok(), exact);
    assert_eq!(
        matches!(
            result,
            Err(Error::Candidates {
                sources: 1,
                targets: 1,
                limit: 0
            })
        ),
        !exact
    );
}

/// Git skips edited detection when remaining sources times destinations exceeds the squared
/// limit, still reporting exact renames: one source and three destinations fit a limit of 2.
#[rstest]
#[case::within_squared_limit(
    2,
    None,
    &[(&b"source"[..], &b"edited"[..], 75), (b"exact", b"moved", 100)],
    "R075\tsource\tedited\nR100\texact\tmoved\nA\tnew1\nA\tnew2\n",
    "",
)]
#[case::over_squared_limit(
    1,
    Some((1, 3)),
    &[(&b"exact"[..], &b"moved"[..], 100)],
    "A\tedited\nR100\texact\tmoved\nA\tnew1\nA\tnew2\nD\tsource\n",
    "warning: exhaustive rename detection was skipped due to too many files.\n\
     warning: you may want to set your diff.renameLimit variable to at least 3 and retry the \
     command.\n",
)]
fn candidate_limit_matches_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] limit: usize,
    #[case] skipped: Option<(usize, usize)>,
    #[case] expected: &[(&[u8], &[u8], u8)],
    #[case] git_stdout: &str,
    #[case] git_stderr: &str,
) {
    let f = Fixture::new(format);
    let exact = f.blob(b"exact\nfile\n");
    let old = f.tree(&[
        ("100644", exact, b"exact"),
        ("100644", f.blob(b"a\nb\nc\nd\n"), b"source"),
    ]);
    let new = f.tree(&[
        ("100644", exact, b"moved"),
        ("100644", f.blob(b"a\nb\nc\nx\n"), b"edited"),
        ("100644", f.blob(b"one\n"), b"new1"),
        ("100644", f.blob(b"two\n"), b"new2"),
    ]);
    let objects = f.objects();
    let options = Options::default().with_candidate_limit(limit);
    let detection = objects
        .detect_rewrites_or_exact(
            Some(old),
            Some(new),
            options,
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    let records: Vec<_> = detection
        .rewrites
        .iter()
        .map(|r| (r.source.as_slice(), r.target.as_slice(), r.similarity))
        .collect();
    assert_eq!(records, expected);
    assert_eq!(
        detection
            .inexact_skipped
            .map(|s| (s.sources, s.targets, s.limit, s.suggested_limit())),
        skipped.map(|(sources, targets)| (sources, targets, limit, 3))
    );
    let strict = objects.detect_rewrites(
        Some(old),
        Some(new),
        options,
        Limits::default(),
        None,
        &AtomicBool::new(false),
    );
    assert_eq!(
        strict.err().map(|e| e.to_string()),
        skipped.map(|(sources, targets)| format!(
            "rewrite candidates ({sources} sources, {targets} targets) exceed limit {limit}"
        ))
    );
    let observed = git_output(
        f.root.path(),
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-status",
            "-M50%",
            &format!("-l{limit}"),
            &old.to_string(),
            &new.to_string(),
        ],
        b"",
    );
    assert_eq!(String::from_utf8(observed.stdout).unwrap(), git_stdout);
    assert_eq!(String::from_utf8(observed.stderr).unwrap(), git_stderr);
}

/// Writes each `(path, content)` as a regular-file tree entry.
fn blob_entries<'a>(
    f: &Fixture,
    files: &[(&'a [u8], &[u8])],
) -> Vec<(&'static str, ObjectId, &'a [u8])> {
    files
        .iter()
        .map(|&(path, content)| ("100644", f.blob(content), path))
        .collect()
}

/// Git counts files left unpaired by exact matching toward the limit: binary files always, and
/// empty files only when empty renames are detected (`track_empty`, Git's default, versus
/// `--no-rename-empty`). One edited rename plus such files at limit 1 shows which were counted.
#[rstest]
#[case::empty_targets_counted(
    &[(&b"src"[..], &b"a\nb\nc\nd\n"[..])],
    &[(&b"dst"[..], &b"a\nb\nc\nx\n"[..]), (b"e1", b""), (b"e2", b"")],
    true,
    &["--rename-empty"],
    Some((1, 3, 3)),
    "A\tdst\nA\te1\nA\te2\nD\tsrc\n",
)]
#[case::empty_sources_counted(
    &[(&b"src"[..], &b"a\nb\nc\nd\n"[..]), (b"e1", b""), (b"e2", b"")],
    &[(&b"dst"[..], &b"a\nb\nc\nx\n"[..])],
    true,
    &["--rename-empty"],
    Some((3, 1, 3)),
    "A\tdst\nD\te1\nD\te2\nD\tsrc\n",
)]
#[case::empty_not_counted(
    &[(&b"src"[..], &b"a\nb\nc\nd\n"[..]), (b"e1", b"")],
    &[(&b"dst"[..], &b"a\nb\nc\nx\n"[..]), (b"e2", b"")],
    false,
    &["--no-rename-empty"],
    None,
    "R075\tsrc\tdst\nD\te1\nA\te2\n",
)]
#[case::binary_counted(
    &[(&b"src"[..], &b"a\nb\nc\nd\n"[..])],
    &[(&b"dst"[..], &b"a\nb\nc\nx\n"[..]), (b"b1", b"bin\0one\n")],
    false,
    &["--no-rename-empty"],
    Some((1, 2, 2)),
    "A\tb1\nA\tdst\nD\tsrc\n",
)]
#[case::binary_counted_without_scorable_source(
    &[(&b"b1"[..], &b"bin\0one\n"[..]), (b"b2", b"bin\0two\n")],
    &[(&b"dst"[..], &b"a\nb\nc\nx\n"[..])],
    false,
    &["--no-rename-empty"],
    Some((2, 1, 2)),
    "D\tb1\nD\tb2\nA\tdst\n",
)]
fn candidate_counts_match_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] old: &[(&[u8], &[u8])],
    #[case] new: &[(&[u8], &[u8])],
    #[case] track_empty: bool,
    #[case] empty_flag: &[&str],
    #[case] skipped: Option<(usize, usize, usize)>,
    #[case] git_stdout: &str,
) {
    let f = Fixture::new(format);
    let old = f.tree(&blob_entries(&f, old));
    let new = f.tree(&blob_entries(&f, new));
    let detection = f
        .objects()
        .detect_rewrites_or_exact(
            Some(old),
            Some(new),
            Options::default()
                .with_candidate_limit(1)
                .with_track_empty(track_empty)
                .with_approximate_binary(false),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(
        detection
            .inexact_skipped
            .map(|s| (s.sources, s.targets, s.suggested_limit())),
        skipped
    );
    let (old, new) = (old.to_string(), new.to_string());
    let mut args = vec![
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--name-status",
        "-M50%",
        "-l1",
    ];
    args.extend_from_slice(empty_flag);
    args.extend([old.as_str(), new.as_str()]);
    let observed = git_output(f.root.path(), &args, b"");
    assert_eq!(String::from_utf8(observed.stdout).unwrap(), git_stdout);
    let stderr = String::from_utf8(observed.stderr).unwrap();
    assert_eq!(
        stderr
            .lines()
            .find(|line| line.starts_with("warning: you may want"))
            .map(str::to_owned),
        skipped.map(|(_, _, suggested)| format!(
            "warning: you may want to set your diff.renameLimit variable to at least {suggested} \
             and retry the command."
        ))
    );
}

/// Over the limit, an exact match stays a rename and the report names the remaining counts.
#[test]
fn skipped_report_keeps_exact_rename() {
    let f = Fixture::new("sha1");
    let exact = f.blob(b"same\n");
    let old = f.tree(&[
        ("100644", exact, b"old"),
        ("100644", f.blob(b"a\nb\n"), b"gone"),
    ]);
    let new = f.tree(&[
        ("100644", exact, b"new"),
        ("100644", f.blob(b"a\nc\n"), b"added"),
    ]);
    let detection = f
        .objects()
        .detect_rewrites_or_exact(
            Some(old),
            Some(new),
            Options::default().with_candidate_limit(0),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(detection.rewrites.len(), 1);
    assert_eq!(detection.rewrites[0].kind, Kind::Rename);
    assert_eq!(
        detection
            .inexact_skipped
            .map(|s| (s.sources, s.targets, s.limit)),
        Some((1, 1, 0))
    );
}

#[rstest]
fn cancelled_before_storage(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let missing = f.blob(b"not a tree");
    assert!(matches!(
        f.objects().detect_rewrites(
            Some(missing),
            None,
            Options::default(),
            Limits::default(),
            None,
            &AtomicBool::new(true)
        ),
        Err(Error::Cancelled)
    ));
}

#[rstest]
#[case::pairs(Limits::default().with_max_pairs(0), "pairs")]
#[case::work(Limits::default().with_max_work(0), "work")]
#[case::spans(Limits::default().with_max_spans(0), "spans")]
fn budgets(#[case] limits: Limits, #[case] expected: &str) {
    let f = Fixture::new("sha1");
    let old = f.tree(&[("100644", f.blob(b"a\nb\nc\n"), b"old")]);
    let new = f.tree(&[("100644", f.blob(b"a\nb\nx\n"), b"new")]);
    assert!(
        matches!(f.objects().detect_rewrites(Some(old), Some(new), Options::default(), limits, None, &AtomicBool::new(false)), Err(Error::Limit(name)) if name == expected)
    );
}

/// Git 2.56.0 pairs a moved empty file as R100 under both `diff -M` and `diff-tree -r -M`.
#[rstest]
fn empty_default_matches_git(
    #[values("sha1", "sha256")] format: &str,
    #[values("diff", "diff-tree")] command: &str,
) {
    let f = Fixture::new(format);
    let blob = f.blob(b"");
    let old = f.tree(&[("100644", blob, b"old")]);
    let new = f.tree(&[("100644", blob, b"new")]);
    let records = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default(),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].kind, Kind::Rename);
    assert_eq!(records[0].similarity, 100);
    let observed = git(
        f.root.path(),
        &[
            command,
            "-r",
            "-M",
            "--name-status",
            "-z",
            &old.to_string(),
            &new.to_string(),
        ],
        b"",
    );
    assert_eq!(observed, b"R100\0old\0new\0");
}

#[rstest]
#[case::exclude(false, 0)]
#[case::include(true, 1)]
fn empty_policy(#[case] track_empty: bool, #[case] count: usize) {
    let f = Fixture::new("sha1");
    let blob = f.blob(b"");
    let old = f.tree(&[("100644", blob, b"old")]);
    let new = f.tree(&[("100644", blob, b"new")]);
    let result = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default().with_track_empty(track_empty),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(result.len(), count);
}

#[rstest]
fn exact_only_rejects_reordered_spans(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let old = f.tree(&[("100644", f.blob(b"a\nb\nc\n"), b"old")]);
    let new = f.tree(&[("100644", f.blob(b"c\nb\na\n"), b"new")]);
    assert!(
        f.objects()
            .detect_rewrites(
                Some(old),
                Some(new),
                Options::default().with_similarity(100),
                Limits::default(),
                None,
                &AtomicBool::new(false)
            )
            .unwrap()
            .is_empty()
    );
}

#[rstest]
#[case::unchanged("100644", 0)]
#[case::mode_only("100755", 1)]
fn modified_source_includes_mode_only(#[case] mode: &str, #[case] count: usize) {
    let f = Fixture::new("sha1");
    let blob = f.blob(b"same\n");
    let old = f.tree(&[("100644", blob, b"source")]);
    let new = f.tree(&[(mode, blob, b"source"), ("100644", blob, b"target")]);
    let result = f
        .objects()
        .detect_rewrites(
            Some(old),
            Some(new),
            Options::default().with_copies(Copies::Modified),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(result.len(), count);
}

#[rstest]
fn wrong_kind_is_structured(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let wrong = f.tree(&[]);
    let repo = girt::Repository::open(f.root.path()).unwrap();
    let write = |name: &[u8]| {
        let tree = girt::Tree::new(
            repo.object_format(),
            vec![girt::TreeEntry {
                name: name.to_vec(),
                mode: girt::EntryMode::Blob,
                id: wrong,
            }],
        )
        .unwrap();
        repo.loose_objects().write_tree(&tree).unwrap()
    };
    let old = write(b"old");
    let new = write(b"new");
    assert!(
        matches!(f.objects().detect_rewrites(Some(old), Some(new), Options::default(), Limits::default(), None, &AtomicBool::new(false)), Err(Error::NotBlob { id, actual: girt::ObjectKind::Tree }) if id == wrong)
    );
}

#[rstest]
fn missing_exact_blob_is_not_trusted(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let missing = girt::ObjectId::for_blob(f.objects().object_format(), b"not stored");
    let old = f.tree(&[("100644", missing, b"old")]);
    let new = f.tree(&[("100644", missing, b"new")]);
    assert!(
        matches!(f.objects().detect_rewrites(Some(old), Some(new), Options::default(), Limits::default(), None, &AtomicBool::new(false)), Err(Error::Missing(id)) if id == missing)
    );
}

#[rstest]
fn blob_budget_applies_before_exact_matches(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let blob = f.blob(b"same\n");
    let old = f.tree(&[("100644", blob, b"old")]);
    let new = f.tree(&[("100644", blob, b"new")]);
    assert!(
        matches!(f.objects().detect_rewrites(Some(old), Some(new), Options::default(), Limits::default().with_max_blob_bytes(0), None, &AtomicBool::new(false)), Err(Error::Read { id, .. }) if id == blob)
    );
}

#[rstest]
#[case::zero(0)]
#[case::too_large(101)]
fn invalid_similarity(#[case] similarity: u8) {
    let f = Fixture::new("sha1");
    assert!(
        matches!(f.objects().detect_rewrites(None, None, Options::default().with_similarity(similarity), Limits::default(), None, &AtomicBool::new(false)), Err(Error::Similarity(value)) if value == similarity)
    );
}

/// Original equal-length lines expose the stricter basename threshold and its half-percent edge.
#[rstest]
#[case::default_below(50, 149, Copies::Disabled, 1, 1, false)]
#[case::default_boundary(50, 150, Copies::Disabled, 1, 1, true)]
#[case::custom_below(75, 174, Copies::Disabled, 1, 1, false)]
#[case::custom_half_percent(75, 175, Copies::Disabled, 1, 1, true)]
#[case::lower_threshold(20, 120, Copies::Disabled, 1, 1, true)]
#[case::ambiguous_source(50, 150, Copies::Disabled, 2, 1, false)]
#[case::ambiguous_target(50, 150, Copies::Disabled, 1, 2, false)]
#[case::copies(50, 150, Copies::Modified, 1, 1, false)]
fn basename_pairing_precedes_candidate_limit(
    #[values("sha1", "sha256")] format: &str,
    #[case] minimum: u8,
    #[case] retained: usize,
    #[case] copies: Copies,
    #[case] source_count: usize,
    #[case] target_count: usize,
    #[case] paired: bool,
) {
    let f = Fixture::new(format);
    let before: String = (0..200).map(|n| format!("{n:03}\n")).collect();
    let after: String = (0..200)
        .map(|n| {
            if n < retained {
                format!("{n:03}\n")
            } else {
                format!("x{:02}\n", n % 100)
            }
        })
        .collect();
    let original = f.blob(before.as_bytes());
    let edited = f.blob(after.as_bytes());
    let source = f.tree(&[("100644", original, b"same")]);
    let old = if source_count == 1 {
        source
    } else {
        f.tree(&[("040000", source, b"a"), ("040000", source, b"b")])
    };
    let destination = f.tree(&[("100644", edited, b"same")]);
    let unrelated = f.blob(b"unrelated\n");
    let mut entries = vec![
        ("040000", destination, &b"dir"[..]),
        ("100644", unrelated, &b"new1"[..]),
        ("100644", unrelated, &b"new2"[..]),
        ("100644", unrelated, &b"new3"[..]),
    ];
    if target_count == 2 {
        entries.push(("040000", destination, b"other"));
    }
    let new = f.tree(&entries);
    let options = Options::default()
        .with_similarity(minimum)
        .with_copies(copies)
        .with_candidate_limit(1);
    let detection = f
        .objects()
        .detect_rewrites_or_exact(
            Some(old),
            Some(new),
            options,
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    let flag = format!(
        "-{}{}%",
        if copies == Copies::Disabled { "M" } else { "C" },
        minimum
    );
    let observed = git_output(
        f.root.path(),
        &[
            "diff-tree",
            "-r",
            "--name-status",
            &flag,
            "-l1",
            &old.to_string(),
            &new.to_string(),
        ],
        b"",
    );
    let score = retained / 2;
    let rename = format!("R{score:03}\tsame\tdir/same\n");
    assert_eq!(
        String::from_utf8_lossy(&observed.stdout).contains(&rename),
        paired
    );
    assert_eq!(observed.stderr.is_empty(), paired);
    assert_eq!(detection.inexact_skipped.is_none(), paired);
    if paired {
        assert_eq!(detection.rewrites.len(), 1);
        let record = &detection.rewrites[0];
        assert_eq!(
            (&record.source[..], &record.target[..], record.similarity),
            (&b"same"[..], &b"dir/same"[..], score as u8)
        );
    } else {
        assert!(detection.rewrites.is_empty());
    }
}

#[rstest]
fn basename_pairing_prefers_its_match_before_exhaustive_scoring(
    #[values("sha1", "sha256")] format: &str,
    #[values(false, true)] remaining_source: bool,
) {
    let f = Fixture::new(format);
    let original = f.blob(b"a\nb\nc\nd\n");
    let edited = f.blob(b"a\nb\nc\nx\n");
    let exact = f.blob(b"unique exact contents\n");
    let same = f.tree(&[("100644", exact, b"same")]);
    let mut old_entries = vec![
        ("100644", original, &b"same"[..]),
        ("040000", same, &b"old"[..]),
    ];
    if remaining_source {
        old_entries.push(("100644", f.blob(b"unmatched source\n"), b"remaining"));
    }
    let old = f.tree(&old_entries);
    let destination = f.tree(&[("100644", edited, b"same")]);
    let new = f.tree(&[
        ("040000", destination, b"dir"),
        ("100644", exact, b"exact"),
        ("100644", f.blob(b"a\nb\nc\nd\nz\n"), b"better"),
        ("100644", f.blob(b"unrelated one\n"), b"new1"),
        ("100644", f.blob(b"unrelated two\n"), b"new2"),
    ]);
    let observed = git_output(
        f.root.path(),
        &[
            "diff-tree",
            "-r",
            "--name-status",
            "-M",
            "-l1",
            &old.to_string(),
            &new.to_string(),
        ],
        b"",
    );
    let detection = f
        .objects()
        .detect_rewrites_or_exact(
            Some(old),
            Some(new),
            Options::default().with_candidate_limit(1),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(detection.rewrites.len(), 2);
    assert_eq!(
        (
            &detection.rewrites[0].source[..],
            &detection.rewrites[0].target[..],
            detection.rewrites[0].similarity
        ),
        (&b"same"[..], &b"dir/same"[..], 75)
    );
    assert_eq!(detection.rewrites[1].similarity, 100);
    assert!(String::from_utf8_lossy(&observed.stdout).contains("R075\tsame\tdir/same\n"));
    assert_eq!(!observed.stderr.is_empty(), remaining_source);
    assert_eq!(
        detection.inexact_skipped.map(|s| (s.sources, s.targets)),
        remaining_source.then_some((1, 3))
    );
}

#[rstest]
fn empty_basename_collisions_follow_git_rename_empty_policy(
    #[values("sha1", "sha256")] format: &str,
    #[values(false, true)] empty_source: bool,
    #[values(false, true)] track_empty: bool,
) {
    let f = Fixture::new(format);
    let empty = f.tree(&[("100644", f.blob(b""), b"same")]);
    let mut old_entries = vec![("100644", f.blob(b"a\nb\nc\nd\n"), &b"same"[..])];
    if empty_source {
        old_entries.push(("040000", empty, b"z"));
    }
    let old = f.tree(&old_entries);
    let destination = f.tree(&[("100644", f.blob(b"a\nb\nc\nx\n"), b"same")]);
    let unrelated = f.blob(b"unrelated\n");
    let mut new_entries = vec![
        ("040000", destination, &b"dir"[..]),
        ("100644", unrelated, &b"n1"[..]),
        ("100644", unrelated, &b"n2"[..]),
        ("100644", unrelated, &b"n3"[..]),
    ];
    if !empty_source {
        new_entries.push(("040000", empty, b"z"));
    }
    let new = f.tree(&new_entries);
    let observed = git_output(
        f.root.path(),
        &[
            "diff-tree",
            "-r",
            "--name-status",
            "-M",
            "-l1",
            if track_empty {
                "--rename-empty"
            } else {
                "--no-rename-empty"
            },
            &old.to_string(),
            &new.to_string(),
        ],
        b"",
    );
    let detection = f
        .objects()
        .detect_rewrites_or_exact(
            Some(old),
            Some(new),
            Options::default()
                .with_candidate_limit(1)
                .with_track_empty(track_empty),
            Limits::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
    let paired = !track_empty;
    assert_eq!(
        String::from_utf8_lossy(&observed.stdout).contains("R075\tsame\tdir/same\n"),
        paired
    );
    assert_eq!(observed.stderr.is_empty(), paired);
    assert_eq!(detection.inexact_skipped.is_none(), paired);
    assert_eq!(detection.rewrites.len(), usize::from(paired));
}

/// Two trees with one exact rename, three edited renames and a copy of a modified file.
fn configured_trees(f: &Fixture) -> (ObjectId, ObjectId) {
    let edited = |n: u8, extra: &[u8]| {
        let lines: Vec<u8> = (0..20)
            .flat_map(|line| format!("file {n} line {line}\n").into_bytes())
            .collect();
        f.blob(&[&lines, extra].concat())
    };
    let old = f.tree(&[
        ("100644", edited(0, b""), b"exact"),
        ("100644", edited(1, b""), b"old1"),
        ("100644", edited(2, b""), b"old2"),
        ("100644", edited(3, b""), b"old3"),
        ("100644", edited(4, b""), b"source"),
    ]);
    let new = f.tree(&[
        ("100644", edited(4, b""), b"copy"),
        ("100644", edited(0, b""), b"moved"),
        ("100644", edited(1, b"x\n"), b"new1"),
        ("100644", edited(2, b"x\n"), b"new2"),
        ("100644", edited(3, b"x\n"), b"new3"),
        ("100644", edited(4, b"x\n"), b"source"),
    ]);
    (old, new)
}

fn append_config(f: &Fixture, text: &str) {
    let path = f.root.path().join("config");
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{config}{text}\n")).unwrap();
}

/// What `git diff` reports with no rename options, so configuration decides.
fn git_name_status(f: &Fixture, old: ObjectId, new: ObjectId) -> String {
    let args = ["diff", "--name-status", &old.to_string(), &new.to_string()];
    String::from_utf8(git(f.root.path(), &args, b"")).unwrap()
}

/// `git diff --name-status` as printed by girt with the repository's configured detection.
fn configured_name_status(repository: &Repository, old: ObjectId, new: ObjectId) -> String {
    let configured = repository.rewrite_options().unwrap();
    let objects = repository.objects_with(PackLimits::default()).unwrap();
    let entries = if configured.enabled {
        let cancel = AtomicBool::new(false);
        objects
            .diff_trees_with(
                Some(old),
                Some(new),
                configured.options,
                Limits::default(),
                &cancel,
            )
            .unwrap()
            .entries
    } else {
        let changes = objects.compare_trees(Some(old), Some(new)).unwrap();
        changes.into_iter().map(Entry::Change).collect()
    };
    let text = |path: &[u8]| String::from_utf8(path.to_vec()).unwrap();
    entries
        .iter()
        .map(|entry| match entry {
            Entry::Change(change) => {
                format!("{}\t{}\n", change.status().letter(), text(&change.path))
            }
            Entry::Rewrite {
                kind,
                similarity,
                source,
                target,
                ..
            } => {
                let letter = if *kind == Kind::Rename { 'R' } else { 'C' };
                format!(
                    "{letter}{similarity:03}\t{}\t{}\n",
                    text(source),
                    text(target)
                )
            }
            other => panic!("unexpected entry {other:?}"),
        })
        .collect()
}

/// Exact renames survive every limit, and three edited pairs need a limit of three. The copy's
/// path is a fourth destination, so the smallest sufficient limit here is four.
#[rstest]
#[case::unset("", 1000)]
#[case::unlimited("[diff]\nrenameLimit = 0", usize::MAX)]
#[case::negative("[diff]\nrenameLimit = -1", usize::MAX)]
#[case::one("[diff]\nrenameLimit = 1", 1)]
#[case::too_small("[diff]\nrenameLimit = 3", 3)]
#[case::sufficient("[diff]\nrenameLimit = 4", 4)]
#[case::suffix("[diff]\nrenameLimit = 1k", 1024)]
#[case::hexadecimal("[diff]\nrenameLimit = 0x3", 3)]
#[case::leading_space("[diff]\nrenameLimit = \" 3\"", 3)]
#[case::last_wins("[diff]\nrenameLimit = 1\nrenameLimit = 4", 4)]
fn configured_rename_limit_matches_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] config: &str,
    #[case] limit: usize,
) {
    let f = Fixture::new(format);
    let (old, new) = configured_trees(&f);
    append_config(&f, config);
    let repository = Repository::open(f.root.path()).unwrap();
    let options = repository.rewrite_options().unwrap().options;
    assert_eq!(options.candidate_limit, limit);
    let ours = configured_name_status(&repository, old, new);
    assert!(ours.contains("R100\texact\tmoved\n"), "{ours}");
    let edited = ours.matches("R0").count();
    assert_eq!(edited, if limit < 4 { 0 } else { 3 }, "{ours}");
    assert_eq!(ours, git_name_status(&f, old, new));
}

#[rstest]
#[case::unset("", true, false)]
#[case::on("[diff]\nrenames = true", true, false)]
#[case::implicit("[diff]\nrenames", true, false)]
#[case::number("[diff]\nrenames = 2", true, false)]
#[case::off("[diff]\nrenames = false", false, false)]
#[case::empty("[diff]\nrenames =", false, false)]
#[case::copies("[diff]\nrenames = copies", true, true)]
#[case::copy("[diff]\nrenames = Copy", true, true)]
#[case::copies_then_true("[diff]\nrenames = copies\nrenames = true", true, false)]
#[case::off_then_copies("[diff]\nrenames = false\nrenames = copies", true, true)]
#[case::copies_with_limit("[diff]\nrenames = copies\nrenameLimit = 1", true, true)]
fn configured_renames_match_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] config: &str,
    #[case] enabled: bool,
    #[case] copies: bool,
) {
    let f = Fixture::new(format);
    let (old, new) = configured_trees(&f);
    append_config(&f, config);
    let repository = Repository::open(f.root.path()).unwrap();
    let configured = repository.rewrite_options().unwrap();
    assert_eq!(configured.enabled, enabled);
    assert_eq!(configured.options.copies != Copies::Disabled, copies);
    let ours = configured_name_status(&repository, old, new);
    assert_eq!(ours, git_name_status(&f, old, new));
}

/// Git refuses each of these values too.
#[rstest]
#[case::word("renameLimit = many", "renameLimit", Some("many"))]
#[case::fraction("renameLimit = 2.5", "renameLimit", Some("2.5"))]
#[case::empty("renameLimit =", "renameLimit", Some(""))]
#[case::implicit("renameLimit", "renameLimit", None)]
#[case::too_large("renameLimit = 99999999999", "renameLimit", Some("99999999999"))]
#[case::renames("renames = maybe", "renames", Some("maybe"))]
#[case::overridden_limit("renameLimit = many\nrenameLimit = 4", "renameLimit", Some("many"))]
#[case::overridden_renames("renames = maybe\nrenames = true", "renames", Some("maybe"))]
fn invalid_rename_configuration_is_refused(
    #[case] line: &str,
    #[case] name: &str,
    #[case] value: Option<&str>,
) {
    let f = Fixture::new("sha1");
    let (old, new) = configured_trees(&f);
    append_config(&f, &format!("[diff]\n{line}"));
    let args = ["diff", &old.to_string(), &new.to_string()];
    assert!(!git_result(f.root.path(), &args, b"").status.success());
    let repository = Repository::open(f.root.path()).unwrap();
    let error = repository.rewrite_options().unwrap_err();
    assert_eq!((error.name.as_str(), error.value.as_deref()), (name, value));
    // The low-level detector doesn't read configuration.
    f.objects().diff_trees(Some(old), Some(new)).unwrap();
}

/// A repository value overrides the one from a broader scope.
#[rstest]
#[case::global_only("", 1)]
#[case::local_wins("[diff]\nrenameLimit = 4", 4)]
fn configured_rename_limit_follows_scopes(#[case] local: &str, #[case] limit: usize) {
    let f = Fixture::new("sha1");
    let (old, new) = configured_trees(&f);
    append_config(&f, local);
    // The path the fixture gives Git as its global configuration.
    let global = f.root.path().join("absent-config");
    std::fs::write(&global, "[diff]\nrenameLimit = 1\n").unwrap();
    let inputs =
        ConfigInputs::default().with_files(vec![ConfigFile::new(global, ConfigScope::Global)]);
    let repository = Repository::open_with_config(f.root.path(), &inputs).unwrap();
    let options = repository.rewrite_options().unwrap().options;
    assert_eq!(options.candidate_limit, limit);
    let ours = configured_name_status(&repository, old, new);
    assert_eq!(ours, git_name_status(&f, old, new));
}

/// [`girt::Repo::write_patch`] is `git diff <old> <new>`, so it follows the same settings.
#[rstest]
#[case::default("")]
#[case::limited("[diff]\nrenameLimit = 1")]
#[case::off("[diff]\nrenames = false")]
#[case::copies("[diff]\nrenames = copies")]
fn handle_patch_follows_rename_configuration(#[case] config: &str) {
    let f = Fixture::new("sha1");
    let (old, new) = configured_trees(&f);
    append_config(&f, config);
    let mut ours = Vec::new();
    girt::Repo::new(Repository::open(f.root.path()).unwrap())
        .write_patch(&mut ours, old, new)
        .unwrap();
    let args = ["diff", &old.to_string(), &new.to_string()];
    let theirs = git(f.root.path(), &args, b"");
    assert_eq!(
        String::from_utf8(ours).unwrap(),
        String::from_utf8(theirs).unwrap()
    );
}
