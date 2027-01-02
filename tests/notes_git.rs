//! Independently generated notes, compared against an isolated Git executable.
#[path = "support/history_git.rs"]
#[allow(dead_code)]
mod oracle;
use girt::notes::{Notes, Operation};
use girt::{ObjectFormat, ObjectId, Repository, Signature};
use rstest::rstest;

fn signature() -> Signature {
    Signature {
        name: b"Pack Author".to_vec(),
        email: b"pack@example.com".to_vec(),
        seconds: 1_700_000_000,
        offset: girt::ZoneOffset::UTC,
    }
}
fn id(bytes: &[u8]) -> ObjectId {
    std::str::from_utf8(bytes).unwrap().trim().parse().unwrap()
}

#[test]
fn notes_commits_match_git() {
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let root = tempfile::tempdir().unwrap();
        oracle::git(
            root.path(),
            &[
                "init",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
            ],
            b"",
        );
        let a = id(&oracle::git(
            root.path(),
            &["hash-object", "-w", "--stdin"],
            b"a",
        ));
        let b = id(&oracle::git(
            root.path(),
            &["hash-object", "-w", "--stdin"],
            b"b",
        ));
        let repo = Repository::open(root.path()).unwrap();
        let mut notes = Notes::new(format);
        let mut parent = None;
        for operation in [
            Operation::Add,
            Operation::Append,
            Operation::Copy,
            Operation::Remove,
        ] {
            let a_text = a.to_string();
            let b_text = b.to_string();
            let args = match operation {
                Operation::Add => {
                    notes.add(a, b"hello\n").unwrap();
                    vec!["notes", "add", "-m", "hello", &a_text]
                }
                Operation::Append => {
                    notes.append(a, b"more\n").unwrap();
                    vec!["notes", "append", "-m", "more", &a_text]
                }
                Operation::Copy => {
                    notes.copy(a, b).unwrap();
                    vec!["notes", "copy", &a_text, &b_text]
                }
                Operation::Remove => {
                    notes.remove(a).unwrap();
                    vec!["notes", "remove", &a_text]
                }
                _ => unreachable!(),
            };
            let prepared = notes
                .prepare(parent, signature(), signature(), operation)
                .unwrap();
            oracle::git(root.path(), &args, b"");
            let expected = id(&oracle::git(
                root.path(),
                &["rev-parse", "refs/notes/commits"],
                b"",
            ));
            assert_eq!(prepared.commit().id(), expected, "{operation:?} {format}");
            let expected_tree = id(&oracle::git(
                root.path(),
                &["rev-parse", "refs/notes/commits^{tree}"],
                b"",
            ));
            assert_eq!(prepared.tree().id(), expected_tree);
            assert_eq!(prepared.store(&repo.loose_objects()).unwrap(), expected);
            let loaded = Notes::read(&repo.objects().unwrap(), expected).unwrap();
            assert_eq!(
                loaded.iter().collect::<Vec<_>>(),
                notes.iter().collect::<Vec<_>>()
            );
            parent = Some(expected);
        }
    }
}

#[test]
fn arbitrary_fanout_depths_are_readable() {
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let root = tempfile::tempdir().unwrap();
        let repo =
            Repository::init(format, root.path().join("repo"), girt::InitKind::Bare).unwrap();
        let loose = repo.loose_objects();
        let object = loose.write_blob(b"annotated").unwrap();
        let blob = loose.write_blob(b"reviewed\n").unwrap();
        let hex = object.to_string();
        for depth in [0, 1, 2, 3, hex.len() / 2 - 1] {
            let mut tree = girt::Tree::new(
                format,
                vec![girt::TreeEntry {
                    mode: girt::EntryMode::Blob,
                    name: hex.as_bytes()[depth * 2..].to_vec(),
                    id: blob,
                }],
            )
            .unwrap();
            loose.write_tree(&tree).unwrap();
            for i in (0..depth).rev() {
                tree = girt::Tree::new(
                    format,
                    vec![girt::TreeEntry {
                        mode: girt::EntryMode::Tree,
                        name: hex.as_bytes()[i * 2..i * 2 + 2].to_vec(),
                        id: tree.id(),
                    }],
                )
                .unwrap();
                loose.write_tree(&tree).unwrap();
            }
            let commit = girt::Commit::builder(tree.id(), signature(), b"notes\n")
                .build()
                .unwrap();
            loose.write_commit(&commit).unwrap();
            let notes = Notes::read(&repo.objects().unwrap(), commit.id()).unwrap();
            assert_eq!(notes.get(object), Some(b"reviewed\n".as_slice()));
            oracle::git(
                repo.git_dir(),
                &["update-ref", "refs/notes/commits", &commit.id().to_string()],
                b"",
            );
            assert_eq!(
                oracle::git(repo.git_dir(), &["notes", "show", &object.to_string()], b""),
                b"reviewed\n"
            );
        }
    }
}

/// Git changes the layout at the 91st note here, and back when 40 remain.
#[test]
fn layout_changes_with_the_collection_like_git() {
    let (_root, repo) = repository(ObjectFormat::Sha1);
    let objects = numbered_objects(&repo, 0..100);
    let mut tip = None;
    let mut layouts = Vec::new();

    for object in &objects {
        let mut notes = read(&repo, tip);
        notes.add(*object, b"n\n").unwrap();
        tip = Some(store(&repo, &notes, tip, Operation::Add));
        oracle::git(
            repo.git_dir(),
            &["notes", "add", "-m", "n", &object.to_string()],
            b"",
        );
        assert_eq!(tip, Some(git_tip(&repo)));
        layouts.push(has_directories(&repo));
    }
    for object in &objects[..70] {
        let mut notes = read(&repo, tip);
        notes.remove(*object).unwrap();
        tip = Some(store(&repo, &notes, tip, Operation::Remove));
        oracle::git(
            repo.git_dir(),
            &["notes", "remove", &object.to_string()],
            b"",
        );
        assert_eq!(tip, Some(git_tip(&repo)));
        layouts.push(has_directories(&repo));
    }

    let changes = layouts.windows(2).filter(|pair| pair[0] != pair[1]);
    assert_eq!(changes.count(), 2);
}

#[rstest]
fn edits_of_a_git_collection_match_git(
    #[values(ObjectFormat::Sha1, ObjectFormat::Sha256)] format: ObjectFormat,
    #[values(50, 200, 5000)] count: usize,
) {
    let (_root, repo) = repository(format);
    let objects = numbered_objects(&repo, 0..count + 2);
    git_notes(&repo, &objects[..count]);
    let (first, second) = (objects[count], objects[count + 1]);
    let tip = git_tip(&repo);
    let mut notes = read(&repo, Some(tip));

    notes.add(first, b"added\n").unwrap();
    let added = store(&repo, &notes, Some(tip), Operation::Add);
    notes.append(first, b"more\n").unwrap();
    let appended = store(&repo, &notes, Some(added), Operation::Append);
    notes.copy(first, second).unwrap();
    let copied = store(&repo, &notes, Some(appended), Operation::Copy);
    notes.remove(objects[0]).unwrap();
    let removed = store(&repo, &notes, Some(copied), Operation::Remove);

    let directory = repo.git_dir();
    let (first, second) = (first.to_string(), second.to_string());
    oracle::git(directory, &["notes", "add", "-m", "added", &first], b"");
    assert_eq!(git_tip(&repo), added);
    oracle::git(directory, &["notes", "append", "-m", "more", &first], b"");
    assert_eq!(git_tip(&repo), appended);
    oracle::git(directory, &["notes", "copy", &first, &second], b"");
    assert_eq!(git_tip(&repo), copied);
    oracle::git(
        directory,
        &["notes", "remove", &objects[0].to_string()],
        b"",
    );
    assert_eq!(git_tip(&repo), removed);
}

/// Every directory here holds one note. Git joins them again only when the edited note was alone
/// under its first digit.
#[rstest]
#[case::alone(1, false)]
#[case::beside_another(0, true)]
fn sparse_directories_are_kept_like_git(#[case] edited: usize, #[case] kept: bool) {
    let (_root, repo) = repository(ObjectFormat::Sha1);
    let candidates = numbered_objects(&repo, 0..600);
    let mut objects = Vec::new();
    for digit in "0123456789abcdef".chars() {
        let mut matching = candidates
            .iter()
            .filter(|id| id.to_string().starts_with(digit));
        objects.push(*matching.next().unwrap());
    }
    let first = objects[0].to_string();
    let beside = candidates
        .iter()
        .find(|id| id.to_string().starts_with('0') && id.to_string()[..2] != first[..2]);
    objects.push(*beside.unwrap());
    let tip = directory_of(&repo, &objects, 2);
    let object = objects[edited];

    let mut notes = read(&repo, Some(tip));
    notes.append(object, b"more\n").unwrap();
    let appended = store(&repo, &notes, Some(tip), Operation::Append);
    oracle::git(
        repo.git_dir(),
        &["notes", "append", "-m", "more", &object.to_string()],
        b"",
    );

    assert_eq!(git_tip(&repo), appended);
    assert_eq!(has_directories(&repo), kept);
}

/// Git keeps the empty directory when it adds a note.
#[test]
fn empty_directories_are_never_dropped() {
    let (_root, repo) = repository(ObjectFormat::Sha1);
    let loose = repo.loose_objects();
    let empty = girt::Tree::new(ObjectFormat::Sha1, vec![]).unwrap();
    loose.write_tree(&empty).unwrap();
    let entry = girt::TreeEntry {
        mode: girt::EntryMode::Tree,
        name: b"01".to_vec(),
        id: empty.id(),
    };
    let root = girt::Tree::new(ObjectFormat::Sha1, vec![entry]).unwrap();
    loose.write_tree(&root).unwrap();
    let commit = girt::Commit::builder(root.id(), signature(), b"notes\n")
        .build()
        .unwrap();
    loose.write_commit(&commit).unwrap();
    let notes = read(&repo, Some(commit.id()));

    let prepared = notes.prepare(None, signature(), signature(), Operation::Add);

    assert!(matches!(prepared, Err(girt::notes::Error::Layout(_))));
}

/// Git lists no notes in such a tree and keeps its entries when it adds one.
#[rstest]
#[case::one_digit(1)]
#[case::three_digits(3)]
#[case::four_digits(4)]
fn directories_git_does_not_read_are_never_rewritten(#[case] digits: usize) {
    let (_root, repo) = repository(ObjectFormat::Sha1);
    let object = numbered_objects(&repo, 0..1)[0];
    let tip = directory_of(&repo, &[object], digits);
    let mut notes = read(&repo, Some(tip));
    notes.set(object, b"changed\n").unwrap();

    let prepared = notes.prepare(Some(tip), signature(), signature(), Operation::Add);

    assert!(matches!(prepared, Err(girt::notes::Error::Layout(_))));
    let listed = oracle::git(repo.git_dir(), &["notes", "list"], b"");
    assert_eq!(listed, b"");
}

#[rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn git_edits_a_large_collection_girt_wrote(#[case] format: ObjectFormat) {
    let (_root, repo) = repository(format);
    let objects = numbered_objects(&repo, 0..5000);
    let mut notes = Notes::new(format);
    for object in &objects {
        notes.add(*object, b"n\n").unwrap();
    }
    let tip = store(&repo, &notes, None, Operation::Add).to_string();
    oracle::git(
        repo.git_dir(),
        &["update-ref", "refs/notes/commits", &tip],
        b"",
    );

    oracle::git(repo.git_dir(), &["fsck", "--strict"], b"");
    let removed = objects[0].to_string();
    oracle::git(repo.git_dir(), &["notes", "remove", &removed], b"");
    let listed = oracle::git(repo.git_dir(), &["notes", "list"], b"");
    assert_eq!(listed.split(|&byte| byte == b'\n').count() - 1, 4999);
    assert_eq!(read(&repo, Some(git_tip(&repo))).iter().len(), 4999);
}

fn repository(format: ObjectFormat) -> (tempfile::TempDir, Repository) {
    let root = tempfile::tempdir().unwrap();
    let repo = Repository::init(format, root.path().join("r"), girt::InitKind::Bare).unwrap();
    (root, repo)
}

/// Blobs whose contents are the given numbers.
fn numbered_objects(repo: &Repository, numbers: std::ops::Range<usize>) -> Vec<ObjectId> {
    let blobs: String = numbers
        .clone()
        .map(|number| number.to_string())
        .map(|text| format!("blob\ndata {}\n{text}\n", text.len()))
        .collect();
    oracle::git(
        repo.git_dir(),
        &["fast-import", "--quiet"],
        blobs.as_bytes(),
    );
    numbers
        .map(|number| ObjectId::for_blob(repo.object_format(), number.to_string().as_bytes()))
        .collect()
}

/// Has Git attach the same note to every object.
fn git_notes(repo: &Repository, objects: &[ObjectId]) {
    let first = objects[0].to_string();
    oracle::git(repo.git_dir(), &["notes", "add", "-m", "n", &first], b"");
    let copies: String = objects[1..]
        .iter()
        .map(|object| format!("{first} {object}\n"))
        .collect();
    oracle::git(
        repo.git_dir(),
        &["notes", "copy", "--stdin"],
        copies.as_bytes(),
    );
}

/// Publishes one note per object, each in a directory named by its first `digits` digits.
fn directory_of(repo: &Repository, objects: &[ObjectId], digits: usize) -> ObjectId {
    let loose = repo.loose_objects();
    let format = repo.object_format();
    let blob = loose.write_blob(b"n\n").unwrap();
    let mut entries = Vec::new();
    for object in objects {
        let hex = object.to_string();
        let leaf = girt::TreeEntry {
            mode: girt::EntryMode::Blob,
            name: hex.as_bytes()[digits..].to_vec(),
            id: blob,
        };
        let tree = girt::Tree::new(format, vec![leaf]).unwrap();
        loose.write_tree(&tree).unwrap();
        entries.push(girt::TreeEntry {
            mode: girt::EntryMode::Tree,
            name: hex.as_bytes()[..digits].to_vec(),
            id: tree.id(),
        });
    }
    let root = girt::Tree::new(format, entries).unwrap();
    loose.write_tree(&root).unwrap();
    let commit = girt::Commit::builder(root.id(), signature(), b"notes\n")
        .build()
        .unwrap();
    loose.write_commit(&commit).unwrap();
    oracle::git(
        repo.git_dir(),
        &["update-ref", "refs/notes/commits", &commit.id().to_string()],
        b"",
    );
    commit.id()
}

fn read(repo: &Repository, tip: Option<ObjectId>) -> Notes {
    match tip {
        Some(tip) => Notes::read(&repo.objects().unwrap(), tip).unwrap(),
        None => Notes::new(repo.object_format()),
    }
}

fn store(
    repo: &Repository,
    notes: &Notes,
    parent: Option<ObjectId>,
    operation: Operation,
) -> ObjectId {
    notes
        .prepare(parent, signature(), signature(), operation)
        .unwrap()
        .store(&repo.loose_objects())
        .unwrap()
}

fn git_tip(repo: &Repository) -> ObjectId {
    id(&oracle::git(
        repo.git_dir(),
        &["rev-parse", "refs/notes/commits"],
        b"",
    ))
}

fn has_directories(repo: &Repository) -> bool {
    let entries = oracle::git(repo.git_dir(), &["ls-tree", "refs/notes/commits"], b"");
    entries.starts_with(b"040000 tree")
}

#[test]
fn configured_reference_selection_matches_git() {
    let root = tempfile::tempdir().unwrap();
    oracle::git(root.path(), &["init", "--bare", "--template="], b"");
    oracle::git(
        root.path(),
        &["config", "core.notesRef", "refs/notes/review"],
        b"",
    );
    let object = id(&oracle::git(
        root.path(),
        &["hash-object", "-w", "--stdin"],
        b"object",
    ));
    oracle::git(
        root.path(),
        &["notes", "add", "-m", "review", &object.to_string()],
        b"",
    );
    let config = girt::Config::parse(b"[core]\nnotesRef = refs/notes/review\n[notes]\ndisplayRef = refs/notes/team/*\ndisplayRef = refs/notes/ci\n").unwrap();
    let selection =
        girt::notes::Selection::from_config(&config, &girt::workflow::Environment::default())
            .unwrap();
    assert_eq!(selection.primary.as_bytes(), b"refs/notes/review");
    assert_eq!(
        selection.display_patterns,
        [b"refs/notes/team/*".to_vec(), b"refs/notes/ci".to_vec()]
    );
    oracle::git(
        root.path(),
        &[
            "rev-parse",
            std::str::from_utf8(selection.primary.as_bytes()).unwrap(),
        ],
        b"",
    );
    let environment = girt::workflow::Environment::default().with("GIT_NOTES_REF", "refs/notes/ci");
    assert_eq!(
        girt::notes::Selection::from_config(&config, &environment)
            .unwrap()
            .primary
            .as_bytes(),
        b"refs/notes/ci"
    );
}

#[test]
fn uppercase_import_cannot_be_silently_renamed() {
    let root = tempfile::tempdir().unwrap();
    let repo = Repository::init(
        ObjectFormat::Sha1,
        root.path().join("r"),
        girt::InitKind::Bare,
    )
    .unwrap();
    let loose = repo.loose_objects();
    let object = loose.write_blob(b"object").unwrap();
    let note = loose.write_blob(b"note\n").unwrap();
    let tree = girt::Tree::new(
        ObjectFormat::Sha1,
        vec![girt::TreeEntry {
            mode: girt::EntryMode::Blob,
            name: object.to_string().to_uppercase().into_bytes(),
            id: note,
        }],
    )
    .unwrap();
    loose.write_tree(&tree).unwrap();
    let commit = girt::Commit::builder(tree.id(), signature(), b"notes\n")
        .build()
        .unwrap();
    loose.write_commit(&commit).unwrap();
    let notes = Notes::read(&repo.objects().unwrap(), commit.id()).unwrap();
    assert_eq!(notes.get(object), Some(b"note\n".as_slice()));
    assert!(matches!(
        notes.prepare(Some(commit.id()), signature(), signature(), Operation::Add),
        Err(girt::notes::Error::Layout(_))
    ));
    let config = girt::Config::parse(b"").unwrap();
    for value in ["", "review", "refs/notes/../invalid"] {
        let environment = girt::workflow::Environment::default().with("GIT_NOTES_REF", value);
        assert!(matches!(
            girt::notes::Selection::from_config(&config, &environment),
            Err(girt::notes::Error::Reference { .. })
        ));
    }
}
