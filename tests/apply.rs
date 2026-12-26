//! Original patches and Git CLI fixtures; no upstream implementation or test source.
#[path = "support/apply_git.rs"]
mod support;
use girt::apply::{Error, Limits, Patch};
use rstest::rstest;
use support::{git, git_output};

#[rstest]
#[case::replace(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n", b"old\n", b"new\n")]
#[case::add(b"--- /dev/null\n+++ b/f\n@@ -0,0 +1 @@\n+new\n", b"", b"new\n")]
#[case::delete(b"--- a/f\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n", b"old\n", b"")]
#[case::no_final_lf(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n\\ No newline at end of file\n+new\n\\ No newline at end of file\n", b"old", b"new")]
#[case::bytes(
    b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-\xff\r\n+\xfe\r\n",
    b"\xff\r\n",
    b"\xfe\r\n"
)]
#[case::context(
    b"--- a/f\n+++ b/f\n@@ -2,2 +2,2 @@\n same\n-old\n+new\n",
    b"before\nsame\nold\nafter\n",
    b"before\nsame\nnew\nafter\n"
)]
fn applies_exact_bytes(#[case] patch: &[u8], #[case] before: &[u8], #[case] after: &[u8]) {
    let patch = Patch::parse(patch).unwrap();

    let result = patch.files()[0].apply(before).unwrap();

    assert_eq!(result.content, after);
    assert_eq!(result.hunks.len(), 1);
    let reversed = patch.reversed().unwrap();
    assert_eq!(reversed.files()[0].apply(after).unwrap().content, before);
}

#[test]
fn preserves_quoted_paths_and_traditional_timestamps() {
    let patch = Patch::parse(
        b"--- \"a/a\\t\\377\"\n+++ b/name with spaces\t2026-01-01\n@@ -1 +1 @@\n-a\n+b\n",
    )
    .unwrap();

    assert_eq!(patch.files()[0].old_path(), Some(b"a/a\t\xff".as_slice()));
    assert_eq!(
        patch.files()[0].new_path(),
        Some(b"b/name with spaces".as_slice())
    );
}

#[rstest]
#[case::empty(b"")]
#[case::truncated(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n")]
#[case::overflow(b"--- a/f\n+++ b/f\n@@ -999999999999999999999999999999 +1 @@\n-a\n+b\n")]
#[case::wrong_count(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n-b\n")]
#[case::zero_start(b"--- a/f\n+++ b/f\n@@ -0 +1 @@\n-a\n+b\n")]
fn rejects_malformed_input(#[case] bytes: &[u8]) {
    assert!(matches!(Patch::parse(bytes), Err(Error::Malformed { .. })));
}

#[rstest]
#[case::combined(b"diff --cc f\n", "combined diff")]
#[case::binary(b"GIT binary patch\n", "binary patch")]
fn refuses_unsupported_formats(#[case] bytes: &[u8], #[case] expected: &str) {
    assert!(
        matches!(Patch::parse(bytes), Err(Error::Unsupported { feature, .. }) if feature == expected)
    );
}

#[test]
fn late_failure_returns_no_partial_result() {
    let patch =
        Patch::parse(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n@@ -3 +3 @@\n-x\n+y\n").unwrap();
    let before = b"a\nmiddle\nc\n";

    assert_eq!(
        patch.files()[0].apply(before).unwrap_err(),
        Error::Mismatch { line: 6 }
    );
    assert_eq!(before, b"a\nmiddle\nc\n");
}

#[test]
fn enforces_parse_and_output_bounds() {
    let mut limits = Limits::default();
    limits.max_input_bytes = 0;
    assert_eq!(
        Patch::parse_with(b"x", limits).unwrap_err(),
        Error::Limit("input bytes")
    );

    let patch = Patch::parse(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+long\n").unwrap();
    limits = Limits::default();
    limits.max_output_bytes = 2;
    assert_eq!(
        patch.files()[0].apply_with(b"a\n", limits).unwrap_err(),
        Error::Limit("output bytes")
    );
}

#[rstest]
#[case::sha1("sha1")]
#[case::sha256("sha256")]
fn applies_git_generated_patch_to_identical_tree(#[case] format: &str) {
    let root = tempfile::tempdir().unwrap();
    git(
        root.path(),
        &[
            "init",
            "--template=",
            &format!("--object-format={format}"),
            ".",
        ],
        b"",
    );
    std::fs::write(root.path().join("f"), b"one\ntwo\nthree\n").unwrap();
    git(root.path(), &["add", "f"], b"");
    std::fs::write(root.path().join("f"), b"one\nchanged\nthree\nlast").unwrap();
    let bytes = git(
        root.path(),
        &["diff", "--no-ext-diff", "--no-textconv", "--binary"],
        b"",
    );
    let patch = Patch::parse(&bytes).unwrap();

    let applied = patch.files()[0].apply(b"one\ntwo\nthree\n").unwrap();
    git(root.path(), &["checkout", "--", "f"], b"");
    git(root.path(), &["apply", "--cached", "--check"], &bytes);
    git(root.path(), &["apply", "--cached"], &bytes);
    let expected = git(root.path(), &["write-tree"], b"");
    std::fs::write(root.path().join("f"), applied.content).unwrap();
    git(root.path(), &["add", "f"], b"");

    assert_eq!(git(root.path(), &["write-tree"], b""), expected);
}

#[rstest]
#[case::file_limit(0, 10, "files")]
#[case::hunk_limit(10, 0, "hunks")]
fn enforces_structural_bounds(
    #[case] files: usize,
    #[case] hunks: usize,
    #[case] expected: &'static str,
) {
    let mut limits = Limits::default();
    limits.max_files = files;
    limits.max_hunks = hunks;

    assert_eq!(
        Patch::parse_with(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n", limits).unwrap_err(),
        Error::Limit(expected)
    );
}

#[rstest]
#[case::incomplete_git(b"diff --git a/f b/f\n")]
#[case::orphan_index(b"index abc..def 100644\n")]
#[case::bad_id(b"diff --git a/f b/f\nindex zz..def 100644\n")]
#[case::after_eof(b"--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n-a\n+b\n\\ No newline at end of file\n+c\n")]
#[case::incomplete_rename(b"diff --git a/f b/g\nrename from f\n")]
fn rejects_invalid_framing(#[case] bytes: &[u8]) {
    assert!(matches!(Patch::parse(bytes), Err(Error::Malformed { .. })));
}

#[test]
fn round_trips_girt_rendered_patch_against_git() {
    use girt::Repository;
    use girt::tree::TreeEditor;
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--bare", "--template=", "."], b"");
    let repository = Repository::open(root.path()).unwrap();
    let loose = repository.loose_objects();
    let mut editor = TreeEditor::new(&loose);
    editor
        .set(b"f", loose.write_blob(b"before\n").unwrap())
        .unwrap();
    let before = editor.write().unwrap();
    editor
        .set(b"f", loose.write_blob(b"after\n").unwrap())
        .unwrap();
    let after = editor.write().unwrap();
    let objects = repository.objects().unwrap();
    let diff = objects.diff_trees(Some(before), Some(after)).unwrap();
    let mut bytes = Vec::new();
    objects.write_patch(&mut bytes, &diff.entries).unwrap();

    let parsed = Patch::parse(&bytes).unwrap();
    assert_eq!(
        parsed.files()[0].apply(b"before\n").unwrap().content,
        b"after\n"
    );
    git(root.path(), &["read-tree", &before.to_string()], b"");
    git(root.path(), &["apply", "--cached"], &bytes);

    assert_eq!(
        git(root.path(), &["write-tree"], b""),
        format!("{after}\n").as_bytes()
    );
}

#[test]
fn limits_content_line_allocations() {
    let mut limits = Limits::default();
    limits.max_lines = 1;

    assert_eq!(
        Patch::parse_with(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n", limits).unwrap_err(),
        Error::Limit("content lines")
    );
}

#[rstest]
#[case::remaining(
    b"a\nc\n",
    b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file\n"
)]
#[case::later_hunk(
    b"a\nc\n",
    b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file\n@@ -2 +2 @@\n-c\n+d\n"
)]
fn missing_final_newline_cannot_join_trailing_content(#[case] before: &[u8], #[case] bytes: &[u8]) {
    let patch = Patch::parse(bytes).unwrap();

    assert!(matches!(
        patch.files()[0].apply(before),
        Err(Error::Mismatch { .. })
    ));
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--template=", "."], b"");
    std::fs::write(root.path().join("f"), before).unwrap();
    assert!(
        !git_output(root.path(), &["apply", "--check"], bytes)
            .status
            .success()
    );
}

#[rstest]
#[case::down(b"n\nz\na\nb\nc\nz\n", b"n\nz\na\nX\nc\nz\n", 2)]
#[case::up(b"a\nb\nc\nz\n", b"a\nX\nc\nz\n", 0)]
#[case::nearest(b"a\nb\nc\nz\nz\nz\na\nb\nc\n", b"a\nX\nc\nz\nz\nz\na\nb\nc\n", 0)]
#[case::end_of_file(b"z\nz\nz\nz\nz\na\nb\nc\n", b"z\nz\nz\nz\nz\na\nX\nc\n", 5)]
fn moved_hunk_applies_where_git_applies_it(
    #[case] before: &[u8],
    #[case] after: &[u8],
    #[case] start: usize,
) {
    let bytes = b"--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n a\n-b\n+X\n c\n";

    let applied = Patch::parse(bytes).unwrap().files()[0]
        .apply(before)
        .unwrap();

    assert_eq!(applied.content, after);
    assert_eq!(applied.hunks[0].old_start, start);
    assert_eq!(applied.hunks[0].new_start, start);
    assert_eq!(git_apply(before, bytes), Some(after.to_vec()));
}

#[test]
fn later_of_two_equally_near_matches_wins_like_git() {
    let before = b"a\nb\nc\nz\na\nb\nc\nz\n";
    let after = b"a\nb\nc\nz\na\nX\nc\nz\n";
    let bytes = b"--- a/f\n+++ b/f\n@@ -3,3 +3,3 @@\n a\n-b\n+X\n c\n";

    let applied = Patch::parse(bytes).unwrap().files()[0]
        .apply(before)
        .unwrap();

    assert_eq!(applied.content, after);
    assert_eq!(git_apply(before, bytes), Some(after.to_vec()));
}

#[test]
fn hunk_extracted_from_a_longer_patch_is_placed_by_its_postimage_line() {
    let before = b"a\nb\nc\nz\nz\nz\na\nb\nc\nz\n";
    let after = b"a\nb\nc\nz\nz\nz\na\nX\nc\nz\n";
    let bytes = b"--- a/f\n+++ b/f\n@@ -2,3 +7,3 @@\n a\n-b\n+X\n c\n";

    let applied = Patch::parse(bytes).unwrap().files()[0]
        .apply(before)
        .unwrap();

    assert_eq!(applied.content, after);
    assert_eq!(git_apply(before, bytes), Some(after.to_vec()));
}

#[test]
fn hunks_move_independently() {
    let before = b"n\nn\nz\na\nb\nc\nz\nz\np\nq\nr\nz\n";
    let after = b"n\nn\nz\na\nX\nY\nc\nz\nz\np\nr\nz\n";
    let bytes =
        b"--- a/f\n+++ b/f\n@@ -2,3 +2,4 @@\n a\n-b\n+X\n+Y\n c\n@@ -6,3 +7,2 @@\n p\n-q\n r\n";

    let applied = Patch::parse(bytes).unwrap().files()[0]
        .apply(before)
        .unwrap();

    assert_eq!(applied.content, after);
    assert_eq!(applied.hunks[0].old_start, 3);
    assert_eq!(applied.hunks[0].new_start, 3);
    assert_eq!(applied.hunks[1].old_start, 8);
    assert_eq!(applied.hunks[1].new_start, 9);
    assert_eq!(git_apply(before, bytes), Some(after.to_vec()));
}

#[test]
fn moved_reversed_patch_matches_git() {
    let before = b"n\nz\na\nX\nc\nz\n";
    let after = b"n\nz\na\nb\nc\nz\n";
    let forward = b"--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n a\n-b\n+X\n c\n";
    let reverse = b"--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n a\n-X\n+b\n c\n";

    let patch = Patch::parse(forward).unwrap().reversed().unwrap();

    assert_eq!(patch.files()[0].apply(before).unwrap().content, after);
    assert_eq!(git_apply(before, reverse), Some(after.to_vec()));
}

/// A hunk without trailing context belongs at the end of the file.
#[test]
fn moved_hunk_without_trailing_context_applies_only_at_the_end() {
    let before = b"z\na\nb\nz\nz\nz\na\nb";
    let after = b"z\na\nb\nz\nz\nz\na\nX";
    let bytes = b"--- a/f\n+++ b/f\n@@ -3,2 +3,2 @@\n a\n-b\n\\ No newline at end of file\n+X\n\\ No newline at end of file\n";

    let applied = Patch::parse(bytes).unwrap().files()[0]
        .apply(before)
        .unwrap();

    assert_eq!(applied.content, after);
    assert_eq!(git_apply(before, bytes), Some(after.to_vec()));
}

#[rstest]
#[case::start_of_file(b"z\na\nb\nc\n", b"@@ -1,3 +1,3 @@\n a\n-b\n+X\n c\n")]
#[case::end_of_file(b"z\nz\na\nb\nz\n", b"@@ -2,2 +2,2 @@\n a\n-b\n+X\n")]
#[case::changed_context(b"z\na\nb\nd\n", b"@@ -1,3 +1,3 @@\n a\n-b\n+X\n c\n")]
#[case::missing_final_newline(b"z\nz\na\nb\nc", b"@@ -2,3 +2,3 @@\n a\n-b\n+X\n c\n")]
#[case::overlap(
    b"n\nz\na\nb\nc\nd\ne\n",
    b"@@ -2,3 +2,3 @@\n a\n-b\n+X\n c\n@@ -4,3 +4,3 @@\n c\n-d\n+Y\n e\n"
)]
fn hunk_with_nowhere_to_go_is_refused_like_git(#[case] before: &[u8], #[case] hunks: &[u8]) {
    let bytes = [b"--- a/f\n+++ b/f\n", hunks].concat();
    let patch = Patch::parse(&bytes).unwrap();

    assert!(matches!(
        patch.files()[0].apply(before),
        Err(Error::Mismatch { .. })
    ));
    assert_eq!(git_apply(before, &bytes), None);
}

/// Git puts the second hunk first here. Applying it to the later copy would differ silently.
#[test]
fn hunk_git_would_move_before_an_earlier_one_is_refused() {
    let before = b"a\nb\nc\nz\nz\np\nq\nr\nz\nz\nz\nz\nz\nz\nz\nz\na\nb\nc\n";
    let after = b"a\nX\nc\nz\nz\np\nQ\nr\nz\nz\nz\nz\nz\nz\nz\nz\na\nb\nc\n";
    let bytes =
        b"--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n p\n-q\n+Q\n r\n@@ -6,3 +6,3 @@\n a\n-b\n+X\n c\n";
    let patch = Patch::parse(bytes).unwrap();

    assert_eq!(git_apply(before, bytes), Some(after.to_vec()));
    assert_eq!(
        patch.files()[0].apply(before).unwrap_err(),
        Error::Mismatch { line: 8 }
    );
}

/// Git's default would append this line to the file instead of refusing it.
#[test]
fn insertion_without_context_never_moves() {
    let patch = Patch::parse(b"--- a/f\n+++ b/f\n@@ -9,0 +10 @@\n+X\n").unwrap();

    assert_eq!(
        patch.files()[0].apply(b"a\nb\n").unwrap_err(),
        Error::Mismatch { line: 3 }
    );
}

#[rstest]
#[case::disabled(0)]
#[case::exhausted(5)]
fn hunk_search_is_bounded(#[case] bytes: usize) {
    let patch = Patch::parse(b"--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n a\n-b\n+X\n c\n").unwrap();
    let mut limits = Limits::default();
    limits.max_search_bytes = bytes;

    let declared = patch.files()[0].apply_with(b"z\na\nb\nc\n", limits);
    let moved = patch.files()[0].apply_with(b"z\nz\nz\nz\na\nb\nc\n", limits);

    assert_eq!(declared.unwrap().content, b"z\na\nX\nc\n");
    assert_eq!(moved.unwrap_err(), Error::Limit("hunk search bytes"));
}

/// Lines copied for earlier hunks count too, or many hunks could each reread them for free.
#[test]
fn hunk_search_counts_lines_before_earlier_hunks() {
    let mut before = b"z\n".repeat(100);
    before.extend_from_slice(b"a\nb\nc\nd\ne\nf\n");
    let bytes =
        b"--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n a\n-b\n+X\n c\n@@ -100,3 +100,3 @@\n d\n-e\n+Y\n f\n";
    let patch = Patch::parse(bytes).unwrap();
    let mut limits = Limits::default();
    limits.max_search_bytes = 300; // The first search needs about 200 bytes.

    let unlimited = patch.files()[0].apply(&before).unwrap();
    let limited = patch.files()[0].apply_with(&before, limits);

    assert_eq!(Some(unlimited.content), git_apply(&before, bytes));
    assert_eq!(limited.unwrap_err(), Error::Limit("hunk search bytes"));
}

/// Git agrees only with `--unidiff-zero`. Its default changes the copy at the end of the file.
#[test]
fn declared_position_wins_without_trailing_context() {
    let bytes = b"--- a/f\n+++ b/f\n@@ -2,2 +2,2 @@\n a\n-b\n+X\n";

    let applied = Patch::parse(bytes).unwrap().files()[0]
        .apply(b"z\na\nb\nz\na\nb\n")
        .unwrap();

    assert_eq!(applied.content, b"z\na\nX\nz\na\nb\n");
}

/// The file Git leaves behind, or `None` when it refuses the patch.
fn git_apply(before: &[u8], patch: &[u8]) -> Option<Vec<u8>> {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--template=", "."], b"");
    std::fs::write(root.path().join("f"), before).unwrap();

    let applied = git_output(root.path(), &["apply"], patch).status.success();
    applied.then(|| std::fs::read(root.path().join("f")).unwrap())
}
