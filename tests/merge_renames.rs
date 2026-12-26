//! Original rename histories; only Git's executable is an oracle.
#[path = "support/rewrite_git.rs"]
mod fixture;
#[path = "support/merge_git.rs"]
mod oracle;

use fixture::{Fixture, id};
use girt::merge::{ConflictKind, RenameError};
use girt::{ObjectId, Tree};
use rstest::rstest;

fn oracle(f: &Fixture, base: ObjectId, ours: ObjectId, theirs: ObjectId) -> std::process::Output {
    let b = oracle::commit(f.root.path(), base, None);
    let o = oracle::commit(f.root.path(), ours, Some(b));
    let t = oracle::commit(f.root.path(), theirs, Some(b));
    oracle::merge_tree(f.root.path(), &o.to_string(), &t.to_string())
}

fn oracle_tree(output: &std::process::Output) -> ObjectId {
    id(output.stdout.split(|b| *b == b'\n').next().unwrap())
}

#[rstest]
fn carries_opposite_modification_to_exact_rename(#[values("sha1", "sha256")] format: &str) {
    let f = Fixture::new(format);
    let b = f.blob(b"one\ntwo\nthree\n");
    let t = f.blob(b"one\nTWO\nthree\n");
    let base = f.tree(&[("100644", b, b"old")]);
    let ours = f.tree(&[("100644", b, b"new")]);
    let theirs = f.tree(&[("100644", t, b"old")]);
    let result = f.objects().merge_trees(base, ours, theirs).unwrap();
    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(0));
    assert!(result.is_clean());
    assert_eq!(result.tree.id(), oracle_tree(&expected));
}

#[test]
fn similarity_rename_keeps_both_content_edits() {
    let f = Fixture::new("sha1");
    let b = f.blob(b"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n");
    let o = f.blob(b"ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n");
    let t = f.blob(b"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nTEN\n");
    let base = f.tree(&[("100644", b, b"old")]);
    let ours = f.tree(&[("100644", o, b"new")]);
    let theirs = f.tree(&[("100644", t, b"old")]);
    let result = f.objects().merge_trees(base, ours, theirs).unwrap();
    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(0));
    assert!(result.is_clean());
    assert_eq!(result.tree.id(), oracle_tree(&expected));
}

#[test]
fn rename_rename_keeps_distinct_stage_paths() {
    let f = Fixture::new("sha1");
    let b = f.blob(b"payload\n");
    let base = f.tree(&[("100644", b, b"old")]);
    let ours = f.tree(&[("100644", b, b"left")]);
    let theirs = f.tree(&[("100644", b, b"right")]);
    let result = f.objects().merge_trees(base, ours, theirs).unwrap();
    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(1));
    assert_eq!(result.conflicts[0].kind, ConflictKind::RenameRename);
    let stages = result.conflicts[0].index_entries().unwrap();
    let mut rows: Vec<_> = stages
        .iter()
        .map(|e| {
            format!(
                "100644 {} {}\t{}",
                e.id,
                e.stage as u8,
                std::str::from_utf8(&e.path).unwrap()
            )
            .into_bytes()
        })
        .collect();
    rows.sort();
    let mut expected_rows: Vec<_> = expected
        .stdout
        .split(|b| *b == b'\n')
        .skip(1)
        .take_while(|line| !line.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    expected_rows.sort();
    assert_eq!(rows, expected_rows);
}

#[test]
fn rename_delete_retains_base_and_renamed_side() {
    let f = Fixture::new("sha1");
    let b = f.blob(b"payload\n");
    let base = f.tree(&[("100644", b, b"old")]);
    let ours = f.tree(&[("100644", b, b"new")]);
    let theirs = f.tree(&[]);
    let result = f.objects().merge_trees(base, ours, theirs).unwrap();
    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(1));
    assert_eq!(result.conflicts[0].kind, ConflictKind::RenameDelete);
    assert_eq!(result.conflicts[0].index_entries().unwrap().len(), 2);
    assert_eq!(result.tree.id(), oracle_tree(&expected));
}

#[test]
fn directory_rename_relocates_and_reports_opposite_addition() {
    let f = Fixture::new("sha1");
    let b = f.blob(b"payload\n");
    let added = f.blob(b"added\n");
    let old = f.tree(&[("100644", b, b"file")]);
    let changed = f.tree(&[("100644", b, b"file"), ("100644", added, b"add")]);
    let base = f.tree(&[("040000", old, b"old")]);
    let ours = f.tree(&[("040000", old, b"new")]);
    let theirs = f.tree(&[("040000", changed, b"old")]);
    let result = f.objects().merge_trees(base, ours, theirs).unwrap();
    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(1));
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].kind, ConflictKind::DirectoryRename);
    assert_eq!(result.conflicts[0].path, b"new/add");
    assert_eq!(result.tree.id(), oracle_tree(&expected));
}

/// Moving `a`, `b` and so on out of a directory, while theirs makes one other change.
#[rstest]
#[case::unrelated_edit(
    &[("d/a", "x/a"), ("d/b", "y/b"), ("other", "other")],
    ("other", "changed\n"),
    0
)]
#[case::moved_file_edited(
    &[("d/a", "x/a"), ("d/b", "y/b")],
    ("d/a", "d/a\n1\n2\n3\n4\n5\n6\n7\n8\nmore\n"),
    0
)]
#[case::addition_in_new_subdirectory(
    &[("d/a", "x/a"), ("d/b", "y/b")],
    ("d/s/new", "new\n"),
    0
)]
#[case::addition_below_a_whole_move(
    &[("d/a", "x/a"), ("d/b", "x/b")],
    ("d/s/new", "new\n"),
    0
)]
#[case::addition_follows_the_majority(
    &[("d/a", "x/a"), ("d/b", "x/b"), ("d/c", "y/c")],
    ("d/new", "new\n"),
    1
)]
#[case::addition_follows_the_most_files_without_half(
    &[("d/a", "x/a"), ("d/b", "x/b"), ("d/c", "y/c"), ("d/e", "w/e")],
    ("d/new", "new\n"),
    1
)]
#[case::nested_files_count_for_the_parent(
    &[("p/a", "x/a"), ("p/b", "x/b"), ("p/c", "y/c"), ("p/n/d", "y/n/d"), ("p/n/e", "y/n/e")],
    ("p/new", "new\n"),
    1
)]
#[case::parent_with_only_nested_files(
    &[("p/n/a", "x/n/a"), ("p/n/b", "x/n/b")],
    ("p/new", "new\n"),
    1
)]
#[case::nested_move_to_the_root(
    &[("p/n/a", "n/a"), ("p/n/b", "n/b")],
    ("p/new", "new\n"),
    1
)]
#[case::nested_directory_moved_whole_from_a_split_parent(
    &[("p/a", "x/a"), ("p/c", "y/c"), ("p/n/b", "q/b")],
    ("p/n/new", "new\n"),
    1
)]
fn split_directories_merge_as_in_git(
    #[case] moves: &[(&str, &str)],
    #[case] (path, content): (&str, &str),
    #[case] status: i32,
    #[values("sha1", "sha256")] format: &str,
) {
    let f = Fixture::new(format);
    let payload = |source: &str| format!("{source}\n1\n2\n3\n4\n5\n6\n7\n8\n");
    let before: Vec<_> = moves
        .iter()
        .map(|(source, _)| ((*source).to_owned(), payload(source)))
        .collect();
    let after: Vec<_> = moves
        .iter()
        .map(|(source, target)| ((*target).to_owned(), payload(source)))
        .collect();
    let mut changed = before.clone();
    changed.retain(|(name, _)| name != path);
    changed.push((path.to_owned(), content.to_owned()));
    let base = layout(&f, &before);
    let ours = layout(&f, &after);
    let theirs = layout(&f, &changed);

    let result = f.objects().merge_trees(base, ours, theirs).unwrap();

    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(status));
    assert_eq!(result.is_clean(), status == 0);
    assert_eq!(result.tree.id(), oracle_tree(&expected));
}

#[rstest]
#[case::file_replaces_a_nested_directory(
    &[("p/n/a", "a\n")],
    &[("x/n/a", "a\n"), ("p/n", "file\n")],
    &[("p/n/a", "a\n"), ("p/new", "new\n")],
    0
)]
#[case::destination_moved_by_the_other_side(
    &[("p/a", "a\n"), ("x/b", "b\n")],
    &[("x/a", "a\n"), ("x/b", "b\n")],
    &[("p/a", "a\n"), ("y/b", "b\n"), ("p/new", "new\n")],
    1
)]
#[case::file_renamed_into_a_split_directory(
    &[("q/a", "a\n"), ("q/k", "k\n"), ("x/b", "b\n"), ("x/c", "c\n"), ("x/d", "d\n")],
    &[("x/a", "a\n"), ("q/k", "k\n"), ("x/b", "b\n"), ("x/c", "c\n"), ("x/d", "d\n")],
    &[("q/a", "a\n"), ("q/k", "k\n"), ("y/b", "b\n"), ("y/c", "c\n"), ("z/d", "d\n")],
    1
)]
#[case::directory_moved_into_one_that_moved_from_a_split_parent(
    &[("p/n/a", "a\n"), ("x/n/b", "b\n"), ("x/m/c", "c\n"), ("x/m/d", "d\n")],
    &[("x/n/a", "a\n"), ("x/n/b", "b\n"), ("x/m/c", "c\n"), ("x/m/d", "d\n")],
    &[("p/n/a", "a\n"), ("y/n/b", "b\n"), ("z/m/c", "c\n"), ("z/m/d", "d\n")],
    1
)]
fn directories_moved_on_both_sides_merge_as_in_git(
    #[case] base: &[(&str, &str)],
    #[case] ours: &[(&str, &str)],
    #[case] theirs: &[(&str, &str)],
    #[case] status: i32,
) {
    let f = Fixture::new("sha1");
    let [base, ours, theirs] = [base, ours, theirs].map(|files| layout(&f, &owned(files)));

    let result = f.objects().merge_trees(base, ours, theirs).unwrap();

    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(status));
    assert_eq!(result.is_clean(), status == 0);
    assert_eq!(result.tree.id(), oracle_tree(&expected));
}

/// Git moves `x/n/a` on to `y/n/a`.
#[test]
fn a_directory_moved_into_a_split_directory_is_refused() {
    let f = Fixture::new("sha1");
    let base = &[
        ("p/n/a", "a\n"),
        ("x/b", "b\n"),
        ("x/c", "c\n"),
        ("x/d", "d\n"),
    ];
    let ours = &[
        ("x/n/a", "a\n"),
        ("x/b", "b\n"),
        ("x/c", "c\n"),
        ("x/d", "d\n"),
    ];
    let theirs = &[
        ("p/n/a", "a\n"),
        ("y/b", "b\n"),
        ("y/c", "c\n"),
        ("z/d", "d\n"),
    ];
    let [base, ours, theirs] = [base, ours, theirs].map(|files| layout(&f, &owned(files)));

    let result = f.objects().merge_trees(base, ours, theirs);

    assert!(matches!(result, Err(RenameError::DirectoryAmbiguous(path)) if path == b"x"));
}

fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = |(path, content): &(&str, &str)| ((*path).to_owned(), (*content).to_owned());
    files.iter().map(owned).collect()
}

/// Git keeps the file where it was added and reports a directory rename split conflict.
#[rstest]
#[case::two_ways(&["x/a", "y/b"])]
#[case::two_of_three_ways(&["x/a", "x/b", "y/c", "y/d", "w/e"])]
fn addition_to_an_evenly_split_directory_is_refused(#[case] targets: &[&str]) {
    let f = Fixture::new("sha1");
    let file = |directory: &str, target: &&str| {
        let name = target.split_once('/').unwrap().1;
        (format!("{directory}/{name}"), format!("payload {name}\n"))
    };
    let mut before: Vec<_> = targets.iter().map(|target| file("d", target)).collect();
    let after: Vec<_> = targets
        .iter()
        .map(|target| ((*target).to_owned(), file("d", target).1))
        .collect();
    let base = layout(&f, &before);
    let ours = layout(&f, &after);
    before.push(("d/new".to_owned(), "new\n".to_owned()));
    let theirs = layout(&f, &before);

    let result = f.objects().merge_trees(base, ours, theirs);

    assert!(matches!(result, Err(RenameError::DirectoryAmbiguous(path)) if path == b"d"));
    let expected = oracle(&f, base, ours, theirs);
    assert_eq!(expected.status.code(), Some(1));
}

/// Writes the tree holding `files`, given as slash-separated paths and contents.
fn layout(f: &Fixture, files: &[(String, String)]) -> ObjectId {
    let mut names = std::collections::BTreeMap::<&str, Vec<(String, String)>>::new();
    let mut entries = Vec::new();
    for (path, content) in files {
        match path.split_once('/') {
            Some((directory, rest)) => names
                .entry(directory)
                .or_default()
                .push((rest.to_owned(), content.clone())),
            None => entries.push(("100644", f.blob(content.as_bytes()), path.as_bytes())),
        }
    }
    for (directory, files) in &names {
        entries.push(("040000", layout(f, files), directory.as_bytes()));
    }
    f.tree(&entries)
}

#[test]
fn destination_collision_is_an_explicit_refusal() {
    let f = Fixture::new("sha1");
    let b = f.blob(b"base\n");
    let t = f.blob(b"theirs\n");
    let base = f.tree(&[("100644", b, b"old")]);
    let ours = f.tree(&[("100644", b, b"new")]);
    let theirs = f.tree(&[("100644", t, b"old"), ("100644", t, b"new")]);
    assert!(
        matches!(f.objects().merge_trees(base, ours, theirs), Err(RenameError::DestinationCollision(path)) if path == b"new")
    );
}

#[test]
fn empty_directory_refusal_preserves_the_input_store() {
    let f = Fixture::new("sha1");
    let empty = f.tree(&[]);
    let root = f.tree(&[("040000", empty, b"empty")]);
    assert!(
        matches!(f.objects().merge_trees(root, root, root), Err(RenameError::EmptyDirectory(path)) if path == b"empty")
    );
    assert_eq!(
        f.objects().read_tree(empty).unwrap(),
        Tree::new(girt::ObjectFormat::Sha1, vec![]).unwrap()
    );
}
