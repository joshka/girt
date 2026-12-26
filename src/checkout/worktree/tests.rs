use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::atomic::Ordering;

use rstest::rstest;

use super::*;
use crate::{InitKind, Tree, TreeEntry};

struct Fixture {
    _temp: tempfile::TempDir,
    repo: Repository,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = Repository::init(
            crate::ObjectFormat::Sha1,
            temp.path().join("repo"),
            InitKind::Worktree,
        )
        .unwrap();
        Self { _temp: temp, repo }
    }
    fn root(&self) -> &Path {
        self.repo.worktree().unwrap()
    }
    fn tree(&self, name: &[u8], mode: EntryMode, bytes: &[u8]) -> ObjectId {
        let store = self.repo.loose_objects();
        let id = store.write_blob(bytes).unwrap();
        self.entry_tree(name, mode, id)
    }
    fn entry_tree(&self, path: &[u8], mode: EntryMode, id: ObjectId) -> ObjectId {
        let store = self.repo.loose_objects();
        let (first, rest) = path
            .iter()
            .position(|b| *b == b'/')
            .map_or((path, None), |n| (&path[..n], Some(&path[n + 1..])));
        let (mode, id) = match rest {
            Some(rest) => (EntryMode::Tree, self.entry_tree(rest, mode, id)),
            None => (mode, id),
        };
        store
            .write_tree(
                &Tree::new(
                    crate::ObjectFormat::Sha1,
                    vec![TreeEntry {
                        name: first.to_vec(),
                        mode,
                        id,
                    }],
                )
                .unwrap(),
            )
            .unwrap()
    }
    fn checkout(&self, old: Option<ObjectId>, new: Option<ObjectId>) -> Result<Report, Failure> {
        self.repo
            .checkout_tree_with(old, new, Limits::default(), &AtomicBool::new(false))
    }
    fn initial(&self, name: &[u8], mode: EntryMode, bytes: &[u8]) -> ObjectId {
        let tree = self.tree(name, mode, bytes);
        self.checkout(None, Some(tree)).unwrap();
        tree
    }
    fn index_bytes(&self) -> Vec<u8> {
        fs::read(self.repo.git_dir().join("index")).unwrap()
    }
}

#[rstest]
#[case::regular(EntryMode::Blob, EntryMode::Blob, b"new")]
#[case::executable(EntryMode::Blob, EntryMode::Executable, b"new")]
#[case::link(EntryMode::Blob, EntryMode::Symlink, b"destination")]
#[case::link_to_file(EntryMode::Symlink, EntryMode::Blob, b"new")]
#[case::changed_link(EntryMode::Symlink, EntryMode::Symlink, b"new")]
fn updates_raw_content_and_modes(
    #[case] old_mode: EntryMode,
    #[case] mode: EntryMode,
    #[case] bytes: &[u8],
) {
    let f = Fixture::new();
    let old = f.initial(b"file", old_mode, b"old");
    let target = f.tree(b"file", mode, bytes);
    let report = f.checkout(Some(old), Some(target)).unwrap();
    assert!(report.index_published);
    assert_eq!(
        report.applied,
        vec![op(b"file", Action::Remove), op(b"file", Action::Install)]
    );
    let status = f
        .repo
        .raw_status_with(
            crate::status::Baseline::Tree(Some(target)),
            crate::status::Untracked::Omit,
            &crate::pathspec::Pathspec::all(),
            crate::status::Limits::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(status.unstaged.is_empty());
    assert!(status.staged.is_empty());
}

#[rstest]
#[case::file_to_directory(b"a", b"a/b")]
#[case::directory_to_file(b"a/b", b"a")]
#[case::nested_directory_to_file(b"a/b/c", b"a")]
fn tracked_file_directory_transitions(#[case] old_path: &[u8], #[case] new_path: &[u8]) {
    let f = Fixture::new();
    let old = f.initial(old_path, EntryMode::Blob, b"old");
    let new = f.tree(new_path, EntryMode::Blob, b"new");
    f.checkout(Some(old), Some(new)).unwrap();
    assert_eq!(
        fs::read(f.root().join(OsStr::from_bytes(new_path))).unwrap(),
        b"new"
    );
}

#[test]
fn deletes_only_tracked_content_and_retains_unrelated_files() {
    let f = Fixture::new();
    let old = f.initial(b"dir/file", EntryMode::Blob, b"old");
    fs::write(f.root().join("dir/keep"), b"user").unwrap();
    f.checkout(Some(old), None).unwrap();
    assert_eq!(fs::read(f.root().join("dir/keep")).unwrap(), b"user");
    assert!(!f.root().join("dir/file").exists());
    assert!(
        f.repo
            .read_index(Default::default())
            .unwrap()
            .unwrap()
            .entries()
            .is_empty()
    );
}

#[rstest]
#[case::content(false)]
#[case::assume_valid(true)]
fn refuses_dirty_files_before_any_mutation(#[case] assume: bool) {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let mut edit = f.repo.edit_index(Default::default()).unwrap();
    let mut entries = edit.index().entries().to_vec();
    entries[0].assume_valid = assume;
    edit.replace_entries(entries).unwrap();
    edit.commit().unwrap();
    let index = f.index_bytes();
    fs::write(f.root().join("file"), b"user").unwrap();
    let error = f.checkout(Some(old), None).unwrap_err();
    assert_eq!(error.report.stage, Stage::Preparation);
    assert!(error.report.applied.is_empty());
    assert_eq!(f.index_bytes(), index);
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"user");
}

#[rstest]
#[case::staged(index::Stage::Normal)]
#[case::conflict(index::Stage::Ours)]
fn preserves_staged_changes_and_conflicts(#[case] stage: index::Stage) {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let mut edit = f.repo.edit_index(Default::default()).unwrap();
    let mut entries = edit.index().entries().to_vec();
    entries[0].id = f.repo.loose_objects().write_blob(b"staged").unwrap();
    entries[0].stage = stage;
    edit.replace_entries(entries).unwrap();
    edit.commit().unwrap();
    let index = f.index_bytes();
    let error = f.checkout(Some(old), None).unwrap_err();
    assert!(error.report.applied.is_empty());
    assert_eq!(f.index_bytes(), index);
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"old");
}

#[rstest]
#[case::leaf(b"file", "file")]
#[case::ancestor(b"file/child", "file")]
fn refuses_untracked_obstructions(#[case] path: &[u8], #[case] obstruction: &str) {
    let f = Fixture::new();
    let target = f.tree(path, EntryMode::Blob, b"new");
    fs::write(f.root().join(obstruction), b"user").unwrap();
    let failure = f.checkout(None, Some(target)).unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join(obstruction)).unwrap(), b"user");
    assert!(!f.repo.git_dir().join("index").exists());
}

// An untracked file is an obstruction only where the volume stores both names as one.
#[test]
fn untracked_case_alias_obstructs_only_where_case_folds() {
    let f = Fixture::new();
    let target = f.tree(b"FILE", EntryMode::Blob, b"new");
    fs::write(f.root().join("file"), b"user").unwrap();
    let result = f.checkout(None, Some(target));
    let policy = NamePolicy::from_config(&f.repo).unwrap();
    if policy.key(b"FILE") == policy.key(b"file") {
        let failure = result.unwrap_err();
        assert!(failure.report.applied.is_empty());
        assert!(!f.repo.git_dir().join("index").exists());
    } else {
        result.unwrap();
        assert_eq!(fs::read(f.root().join("FILE")).unwrap(), b"new");
    }
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"user");
}

#[rstest]
#[case::file(false)]
#[case::empty_directory(true)]
fn directory_transition_refuses_unknown_contents(#[case] directory: bool) {
    let f = Fixture::new();
    let old = f.initial(b"dir/file", EntryMode::Blob, b"old");
    let target = f.tree(b"dir", EntryMode::Blob, b"new");
    create_obstruction(&f.root().join("dir/user"), directory);
    let failure = f.checkout(Some(old), Some(target)).unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join("dir/file")).unwrap(), b"old");
    assert!(f.root().join("dir/user").exists());
}
fn create_obstruction(path: &Path, directory: bool) {
    if directory {
        fs::create_dir(path).unwrap();
    } else {
        fs::write(path, b"user").unwrap();
    }
}

#[rstest]
#[case::metadata_alias(b".GIT/config", EntryMode::Blob)]
#[case::short_name(b"git~1/config", EntryMode::Blob)]
#[case::trailing_dot(b".git./config", EntryMode::Blob)]
#[case::stream(b".git::$INDEX_ALLOCATION/config", EntryMode::Blob)]
fn rejects_unsupported_tree_paths_before_mutation(#[case] path: &[u8], #[case] mode: EntryMode) {
    let f = Fixture::new();
    let head = fs::read(f.repo.git_dir().join("HEAD")).unwrap();
    let tree = f.tree(path, mode, b"bad");
    let error = f.checkout(None, Some(tree)).unwrap_err();
    assert!(error.report.applied.is_empty());
    assert_eq!(fs::read(f.repo.git_dir().join("HEAD")).unwrap(), head);
    assert!(!f.repo.git_dir().join("index.lock").exists());
}

#[test]
fn rejects_nested_repository() {
    let f = Fixture::new();
    let nested = Repository::init(
        crate::ObjectFormat::Sha1,
        f.root().join("nested"),
        InitKind::Worktree,
    )
    .unwrap();
    let target = f.tree(b"nested/file", EntryMode::Blob, b"new");
    let head = fs::read(nested.git_dir().join("HEAD")).unwrap();
    assert!(f.checkout(None, Some(target)).is_err());
    assert_eq!(fs::read(nested.git_dir().join("HEAD")).unwrap(), head);
    assert!(!f.root().join("nested/file").exists());
}

#[rstest]
#[case::after_plan("prepared")]
#[case::at_mutation("before delete")]
fn changed_file_is_preserved_at_mutation_boundaries(#[case] checkpoint: &str) {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let index = f.index_bytes();
    let result = run(
        &f.repo,
        Some(old),
        None,
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == checkpoint {
                fs::write(f.root().join("file"), b"user").unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(result.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"user");
    assert_eq!(f.index_bytes(), index);
}

#[rstest]
#[case::symlink(true)]
#[case::directory(false)]
fn substituted_ancestor_never_receives_writes(#[case] link: bool) {
    let f = Fixture::new();
    let old = f.initial(b"dir/file", EntryMode::Blob, b"old");
    let target = f.tree(b"dir/file", EntryMode::Blob, b"new");
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("file"), b"outside").unwrap();
    let failure = run(
        &f.repo,
        Some(old),
        Some(target),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "before delete" {
                fs::rename(f.root().join("dir"), f.root().join("saved")).unwrap();
                substitute(&f.root().join("dir"), outside.path(), link);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join("saved/file")).unwrap(), b"old");
    assert_eq!(fs::read(outside.path().join("file")).unwrap(), b"outside");
}
fn substitute(path: &Path, outside: &Path, link: bool) {
    if link {
        symlink(outside, path).unwrap();
    } else {
        fs::create_dir(path).unwrap();
    }
}

#[test]
fn destination_symlink_substitution_does_not_follow_or_overwrite() {
    let f = Fixture::new();
    let tree = f.tree(b"file", EntryMode::Blob, b"new");
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::write(outside.path(), b"user").unwrap();
    let error = run(
        &f.repo,
        None,
        Some(tree),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "before create" {
                symlink(outside.path(), f.root().join("file")).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.report.applied.is_empty());
    assert_eq!(fs::read(outside.path()).unwrap(), b"user");
    assert!(
        fs::symlink_metadata(f.root().join("file"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 2);
}

#[rstest]
#[case::before("prepared", 0)]
#[case::during("after operation", 1)]
#[case::publication("before publication", 2)]
fn cancellation_reports_prior_namespace_changes(#[case] checkpoint: &str, #[case] count: usize) {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let index = f.index_bytes();
    let cancel = AtomicBool::new(false);
    let error = run(
        &f.repo,
        Some(old),
        Some(new),
        Limits::default(),
        &cancel,
        &mut |event, _| {
            if event == checkpoint {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(*error.cause, Error::Cancelled));
    assert_eq!(error.report.applied.len(), count);
    assert_eq!(f.index_bytes(), index);
    assert!(!f.repo.git_dir().join("index.lock").exists());
}

#[rstest]
#[case::write("before write", 1)]
#[case::install("before create", 1)]
#[case::delete("before delete", 0)]
#[case::index("before publication", 2)]
fn injected_io_failures_report_residual_changes(#[case] checkpoint: &str, #[case] count: usize) {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let index = f.index_bytes();
    let error = run(
        &f.repo,
        Some(old),
        Some(new),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, path| {
            if event == checkpoint {
                return Err(io(path, std::io::Error::other("injected failure")));
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.report.applied.len(), count);
    assert!(!error.report.index_published);
    assert_eq!(f.index_bytes(), index);
    assert!(error.cleanup.is_empty());
    assert!(!f.repo.git_dir().join("index.lock").exists());
}

#[test]
fn foreign_index_lock_is_preserved() {
    let f = Fixture::new();
    let target = f.tree(b"file", EntryMode::Blob, b"new");
    fs::write(f.repo.git_dir().join("index.lock"), b"foreign").unwrap();
    let error = f.checkout(None, Some(target)).unwrap_err();
    assert!(matches!(
        *error.cause,
        Error::Index(index::StorageError::Locked(_))
    ));
    assert_eq!(
        fs::read(f.repo.git_dir().join("index.lock")).unwrap(),
        b"foreign"
    );
    assert!(!f.root().join("file").exists());
}

#[test]
fn final_verification_refuses_changed_target_without_publishing() {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let error = run(
        &f.repo,
        None,
        Some(new),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "before publication" {
                fs::write(f.root().join("file"), b"user").unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.report.applied.len(), 1);
    assert_eq!(error.report.stage, Stage::Publication);
    assert!(!f.repo.git_dir().join("index").exists());
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"user");
}

#[test]
fn mode_only_dirty_change_is_not_overwritten() {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    fs::set_permissions(f.root().join("file"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(f.checkout(Some(old), None).is_err());
    assert_eq!(
        fs::metadata(f.root().join("file"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}

// A leaf whose content could not be written is not applied; failed removal is reported.
#[test]
fn incomplete_install_with_failed_cleanup_is_reported() {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let error = run(
        &f.repo,
        None,
        Some(new),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, path| match event {
            "before write" => Err(io(path, std::io::Error::other("write failure"))),
            "before cleanup" => Err(io(path, std::io::Error::other("cleanup failure"))),
            _ => Ok(()),
        },
    )
    .unwrap_err();
    assert!(error.report.applied.is_empty());
    assert_eq!(error.cleanup.len(), 1);
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"");
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 2);
    assert!(!f.repo.git_dir().join("index").exists());
}

#[rstest]
#[case::leaf(b"file", Action::Install)]
#[case::directory(b"dir/file", Action::CreateDirectory)]
fn failures_after_namespace_success_still_report_operation(
    #[case] path: &[u8],
    #[case] action: Action,
) {
    let f = Fixture::new();
    let target = f.tree(path, EntryMode::Blob, b"new");
    let error = run(
        &f.repo,
        None,
        Some(target),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, path| {
            if event == "after namespace" {
                return Err(io(path, std::io::Error::other("post-mutation failure")));
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.report.applied.len(), 1);
    assert_eq!(error.report.applied[0].action, action);
    assert!(!f.repo.git_dir().join("index").exists());
}

#[test]
fn noncooperating_index_change_prevents_publication_after_worktree_update() {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let foreign = index::Index::empty(crate::ObjectFormat::Sha1)
        .encode(Default::default())
        .unwrap();
    let error = run(
        &f.repo,
        Some(old),
        Some(new),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "before publication" {
                fs::write(f.repo.git_dir().join("index"), &foreign).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(
        *error.cause,
        Error::Index(index::StorageError::Changed(_))
    ));
    assert_eq!(error.report.stage, Stage::Publication);
    assert_eq!(error.report.applied.len(), 2);
    assert_eq!(f.index_bytes(), foreign);
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"new");
}

#[test]
fn index_lock_cleanup_failure_is_visible_without_recursive_cleanup() {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let error = run(
        &f.repo,
        None,
        Some(new),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "prepared" {
                fs::remove_file(f.repo.git_dir().join("index.lock")).unwrap();
                fs::create_dir(f.repo.git_dir().join("index.lock")).unwrap();
                fs::write(f.repo.git_dir().join("index.lock/foreign"), b"keep").unwrap();
                return Err(Error::Cancelled);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.cleanup.len(), 1);
    assert_eq!(
        fs::read(f.repo.git_dir().join("index.lock/foreign")).unwrap(),
        b"keep"
    );
    assert!(!f.root().join("file").exists());
}

#[rstest]
#[case::objects(Limits { max_object_bytes: 2, ..Limits::default() })]
#[case::file(Limits { max_file_bytes: 2, ..Limits::default() })]
#[case::paths(Limits { max_path_bytes: 3, ..Limits::default() })]
#[case::depth(Limits { max_depth: 0, ..Limits::default() })]
#[case::directory(Limits { max_directory_entries: 0, ..Limits::default() })]
#[case::tree(Limits { trees: crate::TreeCompareLimits { max_entries: 0, ..crate::TreeCompareLimits::default() }, ..Limits::default() })]
#[case::index(Limits { index: index::Limits { max_entries: 0, ..index::Limits::default() }, ..Limits::default() })]
fn exhausted_preparation_limits_preserve_worktree(#[case] limits: Limits) {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let failure = f
        .repo
        .checkout_tree_with(None, Some(new), limits, &AtomicBool::new(false))
        .unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert!(!f.root().join("file").exists());
    assert!(!f.repo.git_dir().join("index.lock").exists());
}

#[test]
fn exhausted_worktree_budget_does_not_remove_files() {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let limits = Limits {
        max_worktree_bytes: 2,
        ..Limits::default()
    };
    let failure = f
        .repo
        .checkout_tree_with(Some(old), None, limits, &AtomicBool::new(false))
        .unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"old");
}

#[rstest]
#[case::empty(b"")]
#[case::nul(b"foo\0bar")]
fn unsupported_symlink_payload_is_rejected_before_mutation(#[case] bytes: &[u8]) {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Symlink, bytes);
    let failure = f.checkout(None, Some(new)).unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert!(!f.root().join("file").exists());
}

#[test]
fn missing_blob_is_rejected_before_mutation() {
    let f = Fixture::new();
    let tree = f.entry_tree(
        b"file",
        EntryMode::Blob,
        ObjectId::for_blob(crate::ObjectFormat::Sha1, b"missing"),
    );
    let failure = f.checkout(None, Some(tree)).unwrap_err();
    assert!(matches!(*failure.cause, Error::InvalidBlob(_)));
    assert!(failure.report.applied.is_empty());
}

#[test]
fn wrong_kind_blob_is_rejected_before_mutation() {
    let f = Fixture::new();
    let child = f.tree(b"child", EntryMode::Blob, b"hello");
    let tree = f.entry_tree(b"file", EntryMode::Blob, child);
    let failure = f.checkout(None, Some(tree)).unwrap_err();
    assert!(matches!(*failure.cause, Error::InvalidBlob(_)));
    assert!(failure.report.applied.is_empty());
}

#[test]
fn corrupted_blob_is_rejected_before_mutation() {
    let f = Fixture::new();
    let tree = f.tree(b"file", EntryMode::Blob, b"hello");
    let id = ObjectId::for_blob(crate::ObjectFormat::Sha1, b"hello").to_string();
    fs::write(
        f.repo.object_dir().join(&id[..2]).join(&id[2..]),
        b"corrupt",
    )
    .unwrap();
    let failure = f.checkout(None, Some(tree)).unwrap_err();
    assert!(matches!(*failure.cause, Error::Object(_)));
    assert!(failure.report.applied.is_empty());
}

fn colliding_tree(f: &Fixture) -> ObjectId {
    let store = f.repo.loose_objects();
    let upper = store.write_blob(b"upper").unwrap();
    let lower = store.write_blob(b"lower").unwrap();
    let entry = |name: &[u8], id| TreeEntry {
        name: name.to_vec(),
        mode: EntryMode::Blob,
        id,
    };
    store
        .write_tree(
            &Tree::new(
                crate::ObjectFormat::Sha1,
                vec![entry(b"FILE", upper), entry(b"file", lower)],
            )
            .unwrap(),
        )
        .unwrap()
}

// Volumes that compare names as bytes keep both files; folding volumes keep Git's choice, the
// last path in index order, and report the set.
#[test]
fn colliding_tree_paths_follow_the_volume_name_policy() {
    let f = Fixture::new();
    let tree = colliding_tree(&f);
    let report = f.checkout(None, Some(tree)).unwrap();
    let names: BTreeSet<_> = fs::read_dir(f.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != ".git")
        .collect();
    let policy = NamePolicy::from_config(&f.repo).unwrap();
    if policy.key(b"FILE") != policy.key(b"file") {
        assert!(report.collisions.is_empty());
        assert_eq!(names.len(), 2);
        assert_eq!(fs::read(f.root().join("FILE")).unwrap(), b"upper");
    } else {
        assert_eq!(
            report.collisions,
            [Collision {
                written: b"file".to_vec(),
                shadowed: vec![b"FILE".to_vec()],
            }]
        );
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["file"]);
    }
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"lower");
    let index = index::Index::parse(
        crate::ObjectFormat::Sha1,
        &f.index_bytes(),
        index::Limits::default(),
    )
    .unwrap();
    assert_eq!(index.entries().len(), 2);
}

// `core.ignoreCase=true` folds case even on a volume that compares bytes, so a stale or copied
// config can never let two files that collide on disk both be written.
#[test]
fn configured_case_folding_applies_on_any_volume() {
    let f = Fixture::new();
    let config = f.repo.git_dir().join("config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("[core]\n\tignorecase = true\n");
    fs::write(&config, text).unwrap();
    let f = Fixture {
        repo: Repository::open(f.root()).unwrap(),
        ..f
    };
    let report = f.checkout(None, Some(colliding_tree(&f))).unwrap();
    assert_eq!(report.collisions.len(), 1);
    assert!(f.root().join("file").exists());
    assert!(
        !fs::read_dir(f.root())
            .unwrap()
            .any(|entry| entry.unwrap().file_name() == "FILE")
    );
}

// Git reads core.precomposeUnicode only on macOS; a Linux volume stores both spellings.
#[cfg(target_os = "linux")]
#[test]
fn precompose_setting_does_not_merge_spellings_on_linux() {
    let f = Fixture::new();
    let config = f.repo.git_dir().join("config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("[core]\n\tprecomposeunicode = true\n");
    fs::write(&config, text).unwrap();
    let f = Fixture {
        repo: Repository::open(f.root()).unwrap(),
        ..f
    };
    let store = f.repo.loose_objects();
    let id = store.write_blob(b"x").unwrap();
    let entry = |name: &str| TreeEntry {
        name: name.as_bytes().to_vec(),
        mode: EntryMode::Blob,
        id,
    };
    let tree = store
        .write_tree(
            &Tree::new(
                crate::ObjectFormat::Sha1,
                vec![entry("cafe\u{301}"), entry("caf\u{e9}")],
            )
            .unwrap(),
        )
        .unwrap();
    let report = f.checkout(None, Some(tree)).unwrap();
    assert!(report.collisions.is_empty());
    assert!(f.root().join("caf\u{e9}").exists());
    assert!(f.root().join("cafe\u{301}").exists());
}

#[test]
fn file_and_directory_sharing_a_name_are_refused_before_mutation() {
    let f = Fixture::new();
    let store = f.repo.loose_objects();
    let id = store.write_blob(b"x").unwrap();
    let file = TreeEntry {
        name: b"A".to_vec(),
        mode: EntryMode::Blob,
        id,
    };
    let directory = TreeEntry {
        name: b"a".to_vec(),
        mode: EntryMode::Tree,
        id: f.entry_tree(b"inner", EntryMode::Blob, id),
    };
    let tree = store
        .write_tree(&Tree::new(crate::ObjectFormat::Sha1, vec![file, directory]).unwrap())
        .unwrap();
    let result = f.checkout(None, Some(tree));
    let policy = NamePolicy::from_config(&f.repo).unwrap();
    if policy.key(b"A") != policy.key(b"a") {
        result.unwrap();
    } else {
        assert!(result.unwrap_err().report.applied.is_empty());
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 1);
    }
}

#[test]
fn existing_symlink_ancestor_does_not_escape_worktree() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), f.root().join("dir")).unwrap();
    let tree = f.tree(b"dir/file", EntryMode::Blob, b"new");
    let failure = f.checkout(None, Some(tree)).unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert!(!outside.path().join("file").exists());
}

#[test]
fn bare_nested_repository_is_not_entered() {
    let f = Fixture::new();
    Repository::init(
        crate::ObjectFormat::Sha1,
        f.root().join("nested"),
        InitKind::Bare,
    )
    .unwrap();
    let tree = f.tree(b"nested/file", EntryMode::Blob, b"new");
    let failure = f.checkout(None, Some(tree)).unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert!(!f.root().join("nested/file").exists());
}

#[test]
fn root_substitution_before_mutation_is_detected() {
    let f = Fixture::new();
    let tree = f.tree(b"file", EntryMode::Blob, b"new");
    let saved = f.root().with_file_name("saved");
    let failure = run(
        &f.repo,
        None,
        Some(tree),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "prepared" {
                fs::rename(f.root(), &saved).unwrap();
                fs::create_dir(f.root()).unwrap();
                fs::write(f.root().join("keep"), b"user").unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert!(!saved.join("file").exists());
    assert_eq!(fs::read(f.root().join("keep")).unwrap(), b"user");
    assert_eq!(failure.cleanup.len(), 1); // The moved metadata lock is deliberately not chased.
}

// A root moved after mutation started must not lose tracked files to later operations.
#[test]
fn root_substitution_during_mutation_is_detected() {
    let f = Fixture::new();
    let old = f.initial(b"file", EntryMode::Blob, b"old");
    let saved = f.root().with_file_name("saved");
    let failure = run(
        &f.repo,
        Some(old),
        None,
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "before delete" {
                fs::rename(f.root(), &saved).unwrap();
                fs::create_dir(f.root()).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(saved.join("file")).unwrap(), b"old");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_preserves_non_utf8_filename_bytes() {
    let f = Fixture::new();
    let tree = f.tree(b"\xff", EntryMode::Blob, b"raw");
    f.checkout(None, Some(tree)).unwrap();
    assert_eq!(
        fs::read(f.root().join(OsStr::from_bytes(b"\xff"))).unwrap(),
        b"raw"
    );
}

#[test]
fn writes_composed_and_decomposed_names() {
    for name in ["caf\u{e9}", "cafe\u{301}"] {
        let f = Fixture::new();
        let tree = f.tree(name.as_bytes(), EntryMode::Blob, b"raw");
        f.checkout(None, Some(tree)).unwrap();
        let listed: Vec<_> = fs::read_dir(f.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name != ".git")
            .collect();
        assert_eq!(listed, [OsStr::new(name)]);
    }
}

// Cleanup of an incomplete leaf never deletes an entry that replaced it.
#[test]
fn replaced_incomplete_leaf_is_not_deleted_by_cleanup() {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let error = run(
        &f.repo,
        None,
        Some(new),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, path| {
            match event {
                "before write" => return Err(io(path, std::io::Error::other("write failure"))),
                "before cleanup" => {
                    // Rename rather than remove so the filesystem cannot reuse the inode.
                    fs::rename(f.root().join("file"), f.root().join("file.old")).unwrap();
                    fs::write(f.root().join("file"), b"foreign").unwrap();
                }
                _ => (),
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.report.applied.is_empty());
    assert_eq!(error.cleanup.len(), 1);
    assert_eq!(fs::read(f.root().join("file")).unwrap(), b"foreign");
    assert!(!error.report.index_published);
}

#[test]
fn target_verification_budget_is_checked_before_installation() {
    let f = Fixture::new();
    let new = f.tree(b"file", EntryMode::Blob, b"new");
    let limits = Limits {
        max_worktree_bytes: 2,
        ..Limits::default()
    };
    let failure = f
        .repo
        .checkout_tree_with(None, Some(new), limits, &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(failure.report.stage, Stage::Preparation);
    assert!(!f.root().join("file").exists());
}

fn append_extension(repo: &Repository, signature: &[u8; 4]) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    let mut bytes = fs::read(repo.git_dir().join("index")).unwrap();
    bytes.truncate(bytes.len() - 20);
    bytes.extend_from_slice(signature);
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(&Sha1::digest(&bytes));
    fs::write(repo.git_dir().join("index"), &bytes).unwrap();
    bytes
}

#[test]
fn unsupported_optional_extension_is_preserved_and_refused() {
    let f = Fixture::new();
    let tree = f.initial(b"file", EntryMode::Blob, b"old");
    let before = append_extension(&f.repo, b"REUC");
    let failure = f.checkout(Some(tree), Some(tree)).unwrap_err();
    assert!(failure.report.applied.is_empty());
    assert_eq!(f.index_bytes(), before);
}

#[test]
fn unchanged_checkout_discards_unverified_tree_cache() {
    let f = Fixture::new();
    let tree = f.initial(b"file", EntryMode::Blob, b"old");
    append_extension(&f.repo, b"TREE");
    f.checkout(Some(tree), Some(tree)).unwrap();
    assert!(
        f.repo
            .read_index(Default::default())
            .unwrap()
            .unwrap()
            .extensions()
            .is_empty()
    );
}

impl Fixture {
    // Original multi-path trees use one payload so namespace policy, not content conversion,
    // determines these scenarios. Recursive grouping constructs independent tree objects.
    fn paths(&self, paths: &[&str]) -> ObjectId {
        let store = self.repo.loose_objects();
        let blob = store.write_blob(b"fixture\n").unwrap();
        let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for path in paths {
            let (first, rest) = path.split_once('/').unwrap_or((path, ""));
            children.entry(first).or_default().push(rest);
        }
        let entries = children
            .into_iter()
            .map(|(name, suffixes)| {
                let (mode, id) = if suffixes == [""] {
                    (EntryMode::Blob, blob)
                } else {
                    (EntryMode::Tree, self.paths(&suffixes))
                };
                TreeEntry {
                    name: name.as_bytes().to_vec(),
                    mode,
                    id,
                }
            })
            .collect();
        store
            .write_tree(&Tree::new(crate::ObjectFormat::Sha1, entries).unwrap())
            .unwrap()
    }

    fn seed_paths(&self, paths: &[&str], files: &[&str], directories: &[&str]) -> Option<ObjectId> {
        let old = if paths.is_empty() {
            None
        } else {
            Some(self.paths(paths))
        };
        if old.is_some() {
            self.checkout(None, old).unwrap();
        }
        for path in files {
            let path = self.root().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"retained\n").unwrap();
        }
        for path in directories {
            fs::create_dir_all(self.root().join(path)).unwrap();
        }
        old
    }
}

// Capture all worktree names/types/bytes without following links. Repository metadata is
// independently checked by the tests; access times are deliberately outside this snapshot.
fn namespace_snapshot(root: &Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn visit(root: &Path, relative: &Path, output: &mut BTreeMap<std::path::PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(root.join(relative)).unwrap() {
            let entry = entry.unwrap();
            if relative.as_os_str().is_empty() && entry.file_name() == ".git" {
                continue;
            }
            let path = relative.join(entry.file_name());
            let metadata = fs::symlink_metadata(entry.path()).unwrap();
            let bytes = if metadata.is_dir() {
                visit(root, &path, output);
                b"directory".to_vec()
            } else if metadata.is_symlink() {
                let mut bytes = b"symlink:".to_vec();
                bytes
                    .extend_from_slice(fs::read_link(entry.path()).unwrap().as_os_str().as_bytes());
                bytes
            } else {
                let mut bytes = b"file:".to_vec();
                bytes.extend(fs::read(entry.path()).unwrap());
                bytes
            };
            output.insert(path, bytes);
        }
    }
    let mut output = BTreeMap::new();
    visit(root, Path::new(""), &mut output);
    output
}

#[rstest]
#[case::initial(&[], &[], &[], &["d/HEAD", "d/objects", "d/refs", "d/z"])]
#[case::final_verification_only(&[], &[], &[], &["d/HEAD", "d/objects", "d/refs"])]
#[case::tracked(&["existing"], &[], &[], &["d/HEAD", "d/objects", "d/refs", "d/z"])]
#[case::leaf_to_directory(&["d"], &[], &[], &["d/HEAD", "d/objects", "d/refs"])]
#[case::retained_files(&["existing"], &["d/HEAD", "d/objects"], &[], &["d/refs", "d/z"])]
#[case::retained_tracked(&["existing", "d/HEAD"], &["d/objects"], &[], &["d/HEAD", "d/refs"])]
#[case::retained_directory(&["existing"], &["d/HEAD"], &["d/objects"], &["d/refs"])]
#[case::emptied_directory_retained(&["existing", "d/objects/old"], &["d/HEAD"], &[], &["d/refs"])]
#[case::marker_directory_to_file(&["existing", "d/objects/old"], &["d/HEAD"], &[], &["d/objects", "d/refs"])]
#[case::planned_directories(&["existing"], &[], &[], &["d/HEAD", "d/objects/child", "d/refs/child"])]
#[case::planned_aliases(&[], &[], &[], &["d/head", "d/OBJECTS", "d/Refs"])]
#[case::retained_alias(&["existing"], &["d/head"], &[], &["d/objects", "d/refs"])]
fn refuses_planned_markers_without_mutation(
    #[case] baseline: &[&str],
    #[case] retained_files: &[&str],
    #[case] retained_directories: &[&str],
    #[case] target: &[&str],
) {
    let f = Fixture::new();
    let old = f.seed_paths(baseline, retained_files, retained_directories);
    let target = f.paths(target);
    let before = namespace_snapshot(f.root());
    let index = fs::read(f.repo.git_dir().join("index")).ok();
    let head = fs::read(f.repo.git_dir().join("HEAD")).unwrap();
    let failure = f.checkout(old, Some(target)).unwrap_err();
    assert_eq!(failure.report.stage, Stage::Preparation);
    assert!(failure.report.applied.is_empty());
    assert!(failure.cleanup.is_empty());
    assert!(!failure.report.index_published);
    assert_eq!(namespace_snapshot(f.root()), before);
    assert_eq!(fs::read(f.repo.git_dir().join("index")).ok(), index);
    assert_eq!(fs::read(f.repo.git_dir().join("HEAD")).unwrap(), head);
    assert!(!f.repo.git_dir().join("index.lock").exists());
}

#[test]
fn retained_dangling_symlink_counts_as_a_marker() {
    let f = Fixture::new();
    let old = f.seed_paths(&["existing"], &["d/objects"], &[]);
    symlink("missing", f.root().join("d/HEAD")).unwrap();
    let target = f.paths(&["d/refs"]);
    let before = namespace_snapshot(f.root());
    let index = f.index_bytes();
    let failure = f.checkout(old, Some(target)).unwrap_err();
    assert_eq!(failure.report.stage, Stage::Preparation);
    assert!(failure.report.applied.is_empty());
    assert_eq!(namespace_snapshot(f.root()), before);
    assert_eq!(f.index_bytes(), index);
}

#[test]
fn removing_a_marker_before_adding_another_is_supported() {
    let f = Fixture::new();
    let old = f.seed_paths(&["d/HEAD"], &["d/objects"], &[]);
    let target = f.paths(&["d/refs"]);
    f.checkout(old, Some(target)).unwrap();
    assert!(!f.root().join("d/HEAD").exists());
    assert_eq!(fs::read(f.root().join("d/objects")).unwrap(), b"retained\n");
    assert_eq!(fs::read(f.root().join("d/refs")).unwrap(), b"fixture\n");
}

#[test]
fn projection_checks_intermediate_states_not_only_the_final_tree() {
    let f = Fixture::new();
    let old = f.seed_paths(&["d/HEAD"], &["d/objects"], &[]);
    let target = f.paths(&["d/refs"]);
    let mut edit = f.repo.edit_index(Default::default()).unwrap();
    let cancel = AtomicBool::new(false);
    let mut plan = Plan::prepare(
        &f.repo,
        f.root(),
        [old, Some(target)],
        FileModes::LITERAL,
        &mut edit,
        None,
        super::Local::Refuse,
        None,
        Limits::default(),
        &cancel,
    )
    .unwrap();
    // Reordering the actual two-operation plan would create a transient triple even though its
    // final namespace is acceptable. The projection must remain correct if scheduling changes.
    assert_eq!(
        plan.operations,
        vec![
            op(b"d/HEAD", Action::Remove),
            op(b"d/refs", Action::Install)
        ]
    );
    plan.operations.swap(0, 1);
    assert!(matches!(
        plan.check_planned_markers(&cancel),
        Err(Error::Refused { .. })
    ));
    assert_eq!(fs::read(f.root().join("d/HEAD")).unwrap(), b"fixture\n");
    assert!(!f.root().join("d/refs").exists());
    edit.abort().unwrap();
}

#[test]
fn ordinary_worktree_root_is_not_a_nested_repository() {
    let f = Fixture::new();
    let target = f.paths(&["HEAD", "objects", "refs", "z"]);
    let head = fs::read(f.repo.git_dir().join("HEAD")).unwrap();
    f.checkout(None, Some(target)).unwrap();
    assert_eq!(fs::read(f.root().join("z")).unwrap(), b"fixture\n");
    assert_eq!(fs::read(f.repo.git_dir().join("HEAD")).unwrap(), head);
}

#[test]
fn live_marker_guard_remains_active_after_preflight() {
    let f = Fixture::new();
    fs::create_dir(f.root().join("d")).unwrap();
    let target = f.paths(&["d/z"]);
    let failure = run(
        &f.repo,
        None,
        Some(target),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "prepared" {
                fs::write(f.root().join("d/.git"), b"foreign marker").unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(failure.report.stage, Stage::Worktree);
    assert!(failure.report.applied.is_empty());
    assert_eq!(
        fs::read(f.root().join("d/.git")).unwrap(),
        b"foreign marker"
    );
    assert!(!f.root().join("d/z").exists());
}

#[rstest]
#[case::descendant(b"a/b", b"a", true)]
#[case::same_leaf(b"a", b"a", false)]
#[case::neighbor(b"ab/c", b"a", false)]
#[case::earlier_neighbor(b"a-other/c", b"a", false)]
#[case::nested_prefix(b"a/b/c", b"a/b", true)]
fn descendant_lookup_respects_component_boundaries(
    #[case] target: &[u8],
    #[case] path: &[u8],
    #[case] expected: bool,
) {
    let leaves = BTreeMap::from([(
        target.to_vec(),
        TreeValue {
            id: ObjectId::for_blob(crate::ObjectFormat::Sha1, b""),
            mode: EntryMode::Blob,
        },
    )]);
    assert_eq!(has_descendant(&leaves, path), expected);
}

fn deletion_heavy_paths() -> (Vec<String>, Vec<String>) {
    let old = (0..96)
        .flat_map(|n| [format!("dir-{n:03}/old"), format!("dir-{n:03}/keep")])
        .collect();
    let target = (0..96).map(|n| format!("dir-{n:03}/keep")).collect();
    (old, target)
}

#[test]
fn deletion_heavy_checkout_verifies_absence_across_small_directories() {
    let f = Fixture::new();
    let (old, target) = deletion_heavy_paths();
    let old = f.seed_paths(
        &old.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
        &[],
    );
    let target = f.paths(&target.iter().map(String::as_str).collect::<Vec<_>>());
    let report = f.checkout(old, Some(target)).unwrap();
    assert_eq!(report.applied.len(), 96);
    assert!(!f.root().join("dir-000/old").exists());
    assert!(!f.root().join("dir-095/old").exists());
    assert_eq!(
        fs::read(f.root().join("dir-095/keep")).unwrap(),
        b"fixture\n"
    );
    assert_eq!(
        f.repo
            .read_index(Default::default())
            .unwrap()
            .unwrap()
            .entries()
            .len(),
        96
    );
}

#[test]
fn cancellation_in_removed_path_verification_preserves_the_old_index() {
    let f = Fixture::new();
    let (old, target) = deletion_heavy_paths();
    let old = f.seed_paths(
        &old.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
        &[],
    );
    let target = f.paths(&target.iter().map(String::as_str).collect::<Vec<_>>());
    let index = f.index_bytes();
    let cancel = AtomicBool::new(false);
    let mut visited = 0;
    let failure = run(
        &f.repo,
        old,
        Some(target),
        Limits::default(),
        &cancel,
        &mut |event, _| {
            if event == "verify expected" {
                visited += 1;
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(*failure.cause, Error::Cancelled));
    assert_eq!(visited, 1);
    assert_eq!(failure.report.stage, Stage::Publication);
    assert_eq!(failure.report.applied.len(), 96);
    assert_eq!(f.index_bytes(), index);
    assert!(!f.root().join("dir-095/old").exists());
    assert!(!f.repo.git_dir().join("index.lock").exists());
}

#[test]
fn gitlink_commits_need_not_exist_here() {
    let f = Fixture::new();
    let id: ObjectId = "1111111111111111111111111111111111111111".parse().unwrap();
    let tree = f.entry_tree(b"sub", EntryMode::Gitlink, id);

    let report = f.checkout(None, Some(tree)).unwrap();

    assert_eq!(report.applied, [op(b"sub", Action::CreateDirectory)]);
    let index = f.repo.read_index(Default::default()).unwrap().unwrap();
    assert_eq!(index.entries()[0].mode, index::Mode::Gitlink);
    assert_eq!(index.entries()[0].id, id);

    let report = f.checkout(Some(tree), None).unwrap();

    assert_eq!(report.applied, [op(b"sub", Action::RemoveDirectory)]);
    assert!(!f.root().join("sub").exists());
}

#[rstest]
#[case::file(false)]
#[case::symlink(true)]
fn added_gitlink_refuses_obstructions_without_mutation(#[case] link: bool) {
    let f = Fixture::new();
    let target = f.tree(b"sub", EntryMode::Gitlink, b"external identity");
    if link {
        symlink("elsewhere", f.root().join("sub")).unwrap();
    } else {
        fs::write(f.root().join("sub"), b"keep").unwrap();
    }

    let failure = f.checkout(None, Some(target)).unwrap_err();

    assert!(failure.report.applied.is_empty());
    assert!(!failure.report.index_published);
    assert!(!f.repo.git_dir().join("index").exists());
}

#[test]
fn directory_with_a_submodule_can_become_a_file_only_when_the_submodule_is_empty() {
    let f = Fixture::new();
    let old = f.tree(b"a/sub", EntryMode::Gitlink, b"external identity");
    let new = f.tree(b"a", EntryMode::Blob, b"new");
    f.checkout(None, Some(old)).unwrap();
    fs::write(f.root().join("a/sub/user"), b"keep").unwrap();

    let failure = f.checkout(Some(old), Some(new)).unwrap_err();

    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join("a/sub/user")).unwrap(), b"keep");

    fs::remove_file(f.root().join("a/sub/user")).unwrap();
    f.checkout(Some(old), Some(new)).unwrap();

    assert_eq!(fs::read(f.root().join("a")).unwrap(), b"new");
}

#[test]
fn hard_reset_keeps_a_populated_submodule_and_its_parent_directory() {
    let f = Fixture::new();
    let old = f.tree(b"a/sub", EntryMode::Gitlink, b"external identity");
    f.checkout(None, Some(old)).unwrap();
    fs::write(f.root().join("a/sub/user"), b"keep").unwrap();

    let limits = Limits::default();
    let report =
        run_discarding(&f.repo, None, None, None, limits, &AtomicBool::new(false)).unwrap();

    assert!(report.applied.is_empty());
    assert!(report.index_published);
    assert_eq!(fs::read(f.root().join("a/sub/user")).unwrap(), b"keep");
}

/// `kept` holds 3000 raw bytes, which its attributes would write as 2000. A hard reset leaves it as
/// it is, so its raw size counts against the limit.
#[test]
fn hard_reset_counts_the_raw_size_of_kept_files_before_writing() {
    let f = Fixture::new();
    let store = f.repo.loose_objects();
    let tree = |changed: &[u8]| {
        let entry = |name: &[u8], bytes: &[u8]| TreeEntry {
            name: name.to_vec(),
            mode: EntryMode::Blob,
            id: store.write_blob(bytes).unwrap(),
        };
        let entries = vec![
            entry(b".gitattributes", b"kept working-tree-encoding=UTF-16LE\n"),
            entry(b"changed", changed),
            entry(b"kept", "\u{65e5}".repeat(1000).as_bytes()),
        ];
        store
            .write_tree(&Tree::new(crate::ObjectFormat::Sha1, entries).unwrap())
            .unwrap()
    };
    let old = tree(b"old");
    let new = tree(&[b'n'; 1500]);
    f.checkout(None, Some(old)).unwrap();
    let index = f.index_bytes();
    let mut filters = f
        .repo
        .filters_for_checkout(&Default::default(), new, crate::filter::Commands::Refuse)
        .unwrap();

    let failure = run_discarding(
        &f.repo,
        Some(new),
        Some(&mut filters),
        None,
        Limits::default().with_max_worktree_bytes(4000),
        &AtomicBool::new(false),
    )
    .unwrap_err();

    assert!(
        matches!(*failure.cause, Error::Limit("target verification bytes")),
        "{failure:?}"
    );
    assert!(failure.report.applied.is_empty());
    assert_eq!(fs::read(f.root().join("changed")).unwrap(), b"old");
    assert_eq!(f.index_bytes(), index);
}

/// A submodule filled between preparation and removal is not removed.
#[test]
fn removed_gitlink_directory_must_still_be_empty() {
    let f = Fixture::new();
    let old = f.tree(b"sub", EntryMode::Gitlink, b"external identity");
    f.checkout(None, Some(old)).unwrap();
    let index = f.index_bytes();

    let failure = run(
        &f.repo,
        Some(old),
        None,
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "prepared" {
                fs::write(f.root().join("sub/user"), b"keep").unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();

    assert!(failure.report.applied.is_empty());
    assert_eq!(f.index_bytes(), index);
    assert_eq!(fs::read(f.root().join("sub/user")).unwrap(), b"keep");
}

#[test]
fn gitlink_directory_is_rechecked_before_index_publication() {
    let f = Fixture::new();
    let target = f.tree(b"sub", EntryMode::Gitlink, b"external identity");

    let failure = run(
        &f.repo,
        None,
        Some(target),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "before publication" {
                fs::rename(f.root().join("sub"), f.root().join("moved")).unwrap();
                fs::create_dir(f.root().join("sub")).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();

    assert_eq!(
        failure.report.applied,
        [op(b"sub", Action::CreateDirectory)]
    );
    assert!(!failure.report.index_published);
    assert!(!f.repo.git_dir().join("index").exists());
}

#[rstest]
#[case::missing(false)]
#[case::symlink(true)]
fn created_gitlink_directory_must_stay_a_directory(#[case] link: bool) {
    let f = Fixture::new();
    let target = f.tree(b"sub", EntryMode::Gitlink, b"external identity");

    let failure = run(
        &f.repo,
        None,
        Some(target),
        Limits::default(),
        &AtomicBool::new(false),
        &mut |event, _| {
            if event == "after namespace" {
                fs::remove_dir(f.root().join("sub")).unwrap();
                if link {
                    symlink("elsewhere", f.root().join("sub")).unwrap();
                }
            }
            Ok(())
        },
    )
    .unwrap_err();

    assert!(!failure.report.index_published);
    assert!(!f.repo.git_dir().join("index").exists());
}

#[test]
fn interrupted_case_rename_reports_that_only_the_old_name_was_removed() {
    let f = Fixture::new();
    let old = f.initial(b"README", EntryMode::Blob, b"text");
    let target = f.tree(b"readme", EntryMode::Blob, b"text");
    let index = f.index_bytes();
    let cancel = AtomicBool::new(false);

    let failure = run(
        &f.repo,
        Some(old),
        Some(target),
        Limits::default(),
        &cancel,
        &mut |event, _| {
            if event == "after operation" {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        },
    )
    .unwrap_err();

    assert_eq!(failure.report.applied, [op(b"README", Action::Remove)]);
    assert!(!failure.report.index_published);
    assert_eq!(f.index_bytes(), index);
    assert!(!f.root().join("README").exists());
}

#[test]
fn case_rename_reports_each_spelling() {
    let f = Fixture::new();
    let old = f.initial(b"Docs/a", EntryMode::Blob, b"text");
    let target = f.tree(b"docs/a", EntryMode::Blob, b"text");
    let folds = NamePolicy::from_config(&f.repo).unwrap().key(b"D") == b"d";

    let report = f.checkout(Some(old), Some(target)).unwrap();

    let mut expected = vec![op(b"Docs/a", Action::Remove)];
    // Checkout keeps emptied directories unless their name is needed.
    if folds {
        expected.push(op(b"Docs", Action::RemoveDirectory));
    }
    expected.push(op(b"docs", Action::CreateDirectory));
    expected.push(op(b"docs/a", Action::Install));
    assert_eq!(report.applied, expected);
}
