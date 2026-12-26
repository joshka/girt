//! Controlled transfer uses the admitted source and advertisement without rediscovery.
use super::prefetch_plan::PrefetchPlanLimits;
use super::*;
use crate::fetch::{FetchFinishOptions, LocalAdvertisementLimits, ObjectFilter};
use crate::{InitKind, ObjectFormat, maintenance_git as oracle};

fn git(repository: &Repository, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut options = vec!["-c", "maintenance.auto=false", "-c", "gc.auto=0"];
    options.extend_from_slice(args);
    oracle::git(repository.git_dir(), &options, input)
}

fn name(value: &str) -> RefName {
    RefName::new(value).unwrap()
}

fn commit(repository: &Repository, message: &[u8]) -> ObjectId {
    let tree = git(repository, &["mktree"], b"");
    let tree = std::str::from_utf8(&tree).unwrap().trim();
    let id = git(repository, &["commit-tree", tree], message);
    std::str::from_utf8(&id).unwrap().trim().parse().unwrap()
}

struct Fixture {
    _root: tempfile::TempDir,
    source: Repository,
    destination: Repository,
    first: ObjectId,
    second: ObjectId,
}

impl Fixture {
    fn new(format: ObjectFormat) -> Self {
        let root = tempfile::tempdir().unwrap();
        let source =
            Repository::init(format, root.path().join("source.git"), InitKind::Bare).unwrap();
        let destination =
            Repository::init(format, root.path().join("destination.git"), InitKind::Bare).unwrap();
        let first = commit(&source, b"first independent tip\n");
        let second = commit(&source, b"second independent tip\n");
        source
            .references()
            .unwrap()
            .update_without_reflog(
                &name("refs/heads/main"),
                Target::Direct(first),
                Expected::Absent,
            )
            .unwrap();
        Self {
            _root: root,
            source,
            destination,
            first,
            second,
        }
    }

    fn request(&self) -> FetchRequest {
        FetchRequest::prepare_controlled(
            self.destination.clone(),
            Refspecs::parse(
                Direction::Fetch,
                ["refs/heads/*:refs/prefetch/remotes/origin/*"],
            )
            .unwrap(),
            BTreeSet::new(),
            Reflog::Preserve,
            FetchPrepareLimits::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    fn assert_destination_empty(&self) {
        assert!(
            self.destination
                .references()
                .unwrap()
                .list()
                .unwrap()
                .is_empty()
        );
        if self.destination.object_format() == self.first.format() {
            assert!(
                self.destination
                    .objects()
                    .unwrap()
                    .read(self.first)
                    .unwrap()
                    .is_none()
            );
        }
        let packs = self.destination.common_dir().join("objects/pack");
        if packs.exists() {
            assert_eq!(std::fs::read_dir(packs).unwrap().count(), 0);
        }
    }
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn admitted_source_survives_ref_changes_and_unreadable_configuration(#[case] format: ObjectFormat) {
    let fixture = Fixture::new(format);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    fixture
        .source
        .references()
        .unwrap()
        .update_without_reflog(
            &name("refs/heads/main"),
            Target::Direct(fixture.second),
            Expected::Value(Target::Direct(fixture.first)),
        )
        .unwrap();
    std::fs::write(
        fixture.source.git_dir().join("config"),
        b"invalid configuration\n",
    )
    .unwrap();
    let ready = fixture
        .request()
        .receive_prefetch_controlled(
            admitted,
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(ready.received().wants(), [fixture.first]);
    assert_eq!(ready.received().object_count(), 2);
    fixture.assert_destination_empty();
    let report = FetchFinishOptions::default()
        .finish(ready, &cancel)
        .unwrap();
    assert_eq!(report.updates[0].kind, FetchUpdateKind::Create);
    assert_eq!(
        fixture
            .destination
            .references()
            .unwrap()
            .read(&name("refs/prefetch/remotes/origin/main"))
            .unwrap(),
        Some(Target::Direct(fixture.first))
    );
    assert!(
        fixture
            .destination
            .objects()
            .unwrap()
            .read(fixture.second)
            .unwrap()
            .is_none()
    );
    git(
        &fixture.destination,
        &["fsck", "--strict", "--no-dangling"],
        b"",
    );
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn known_tip_needs_no_new_pack(#[case] format: ObjectFormat) {
    let fixture = Fixture::new(format);
    let cancel = AtomicBool::new(false);
    let admit = || {
        super::super::local_native::admit_source(
            fixture.source.git_dir(),
            LocalAdvertisementLimits::default(),
            &cancel,
        )
        .unwrap()
    };
    let first = fixture
        .request()
        .receive_prefetch_controlled(
            admit(),
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap();
    FetchFinishOptions::default()
        .finish(first, &cancel)
        .unwrap();
    let known = KnownHistory::new(
        &fixture
            .destination
            .objects_controlled(crate::PackLimits::default(), Default::default(), &cancel)
            .unwrap(),
        &[fixture.first],
        FetchLimits::default(),
        &cancel,
    )
    .unwrap();
    let second = fixture
        .request()
        .receive_prefetch_controlled(
            admit(),
            &known,
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(second.updates()[0].kind, FetchUpdateKind::Unchanged);
    assert_eq!(second.received().object_count(), 0);
    assert_eq!(second.received().pack_bytes(), 0);
    let report = FetchFinishOptions::default()
        .finish(second, &cancel)
        .unwrap();
    let installed = report.installed.unwrap();
    assert_eq!(installed.objects, 0);
    assert_eq!(installed.checksum, None);
    git(
        &fixture.destination,
        &["fsck", "--strict", "--no-dangling"],
        b"",
    );
}

#[test]
fn wants_limit_refuses_before_source_payloads_or_destination_effects() {
    let fixture = Fixture::new(ObjectFormat::Sha1);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    let error = fixture
        .request()
        .receive_prefetch_controlled(
            admitted,
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default().with_max_wants(0),
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(
        error,
        FetchWorkflowError::Transfer(FetchError::Limit("wants"))
    ));
    fixture.assert_destination_empty();
}

#[test]
fn cancellation_after_admission_precedes_transfer() {
    let fixture = Fixture::new(ObjectFormat::Sha1);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    cancel.store(true, Ordering::Relaxed);
    let error = fixture
        .request()
        .receive_prefetch_controlled(
            admitted,
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(
        error,
        FetchWorkflowError::Transfer(FetchError::Cancelled)
    ));
    fixture.assert_destination_empty();
}

#[rstest::rstest]
#[case::depth(true)]
#[case::filter(false)]
fn unsupported_request_policy_has_no_effects(#[case] depth: bool) {
    let fixture = Fixture::new(ObjectFormat::Sha1);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    let request = if depth {
        fixture.request().with_depth(Some(NonZeroU32::MIN))
    } else {
        fixture.request().with_filter(ObjectFilter::BlobNone)
    };
    assert!(matches!(
        request.receive_prefetch_controlled(
            admitted,
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        ),
        Err(FetchWorkflowError::Transfer(FetchError::Unsupported(_)))
    ));
    fixture.assert_destination_empty();
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn source_format_mismatch_refuses_before_transfer(#[case] format: ObjectFormat) {
    let mut fixture = Fixture::new(format);
    let other = match format {
        ObjectFormat::Sha1 => ObjectFormat::Sha256,
        ObjectFormat::Sha256 => ObjectFormat::Sha1,
    };
    fixture.destination = Repository::init(
        other,
        fixture._root.path().join("other.git"),
        InitKind::Bare,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    assert!(matches!(fixture.request().receive_prefetch_controlled(
        admitted, &KnownHistory::default(), PrefetchPlanLimits::default(), FetchLimits::default(), &cancel,
    ), Err(FetchWorkflowError::Transfer(FetchError::FormatMismatch { remote, local }))
        if remote == format && local == other));
    fixture.assert_destination_empty();
}

#[test]
fn shallow_source_refuses_before_transfer() {
    let fixture = Fixture::new(ObjectFormat::Sha1);
    std::fs::write(
        fixture.source.git_dir().join("shallow"),
        format!("{}\n", fixture.first),
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    assert!(matches!(
        fixture.request().receive_prefetch_controlled(
            admitted,
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        ),
        Err(FetchWorkflowError::Transfer(FetchError::Unsupported(
            "shallow local source"
        )))
    ));
    fixture.assert_destination_empty();
}

#[test]
fn planning_failure_precedes_missing_source_payloads() {
    let fixture = Fixture::new(ObjectFormat::Sha1);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    let id = fixture.first.to_string();
    std::fs::remove_file(
        fixture
            .source
            .common_dir()
            .join("objects")
            .join(&id[..2])
            .join(&id[2..]),
    )
    .unwrap();
    let planning = PrefetchPlanLimits {
        max_updates: 0,
        ..PrefetchPlanLimits::default()
    };
    assert!(matches!(
        fixture.request().receive_prefetch_controlled(
            admitted,
            &KnownHistory::default(),
            planning,
            FetchLimits::default(),
            &cancel,
        ),
        Err(FetchWorkflowError::Plan(FetchPlanError::Mapping(
            MappingError::Limit("prefetch updates")
        )))
    ));
    fixture.assert_destination_empty();
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn store_backed_knowledge_uses_controlled_receive(#[case] format: ObjectFormat) {
    let fixture = Fixture::new(format);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    let known = KnownHistory::from_store_roots(
        fixture
            .destination
            .objects_controlled(crate::PackLimits::default(), Default::default(), &cancel)
            .unwrap(),
        &[],
        &cancel,
    )
    .unwrap();
    let ready = fixture
        .request()
        .receive_prefetch_controlled(
            admitted,
            &known,
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap();
    assert!(ready.received().object_count() > 0);
    fixture.assert_destination_empty();
    FetchFinishOptions::default()
        .finish(ready, &cancel)
        .unwrap();
    git(
        &fixture.destination,
        &["fsck", "--strict", "--no-dangling"],
        b"",
    );
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn store_backed_budget_failure_preserves_destination(#[case] format: ObjectFormat) {
    let fixture = Fixture::new(format);
    let cancel = AtomicBool::new(false);
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    let known = KnownHistory::from_store_roots_controlled(
        fixture
            .destination
            .objects_controlled(crate::PackLimits::default(), Default::default(), &cancel)
            .unwrap(),
        &[],
        FetchLimits::default(),
        crate::PeelLimits::default(),
        &cancel,
    )
    .unwrap();
    let result = fixture.request().receive_prefetch_controlled(
        admitted,
        &known,
        PrefetchPlanLimits::default(),
        FetchLimits::default().with_max_known_objects(0),
        &cancel,
    );
    assert!(matches!(
        result,
        Err(FetchWorkflowError::Transfer(FetchError::Limit(
            "known read attempts"
        )))
    ));
    fixture.assert_destination_empty();
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn controlled_incremental_receive_bounds_local_dependencies(#[case] format: ObjectFormat) {
    let fixture = Fixture::new(format);
    let cancel = AtomicBool::new(false);
    let admit = || {
        super::super::local_native::admit_source(
            fixture.source.git_dir(),
            LocalAdvertisementLimits::default(),
            &cancel,
        )
        .unwrap()
    };
    let initial = fixture
        .request()
        .receive_prefetch_controlled(
            admit(),
            &KnownHistory::default(),
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap();
    FetchFinishOptions::default()
        .finish(initial, &cancel)
        .unwrap();
    let known = KnownHistory::from_store_roots_controlled(
        fixture
            .destination
            .objects_controlled(crate::PackLimits::default(), Default::default(), &cancel)
            .unwrap(),
        &[fixture.first],
        FetchLimits::default(),
        crate::PeelLimits::default(),
        &cancel,
    )
    .unwrap();
    let loose = fixture.source.loose_objects();
    let blob = loose.write_blob(b"new payload").unwrap();
    let tree = loose
        .write_tree(
            &crate::Tree::new(
                format,
                vec![crate::TreeEntry {
                    mode: crate::EntryMode::Blob,
                    name: b"new".to_vec(),
                    id: blob,
                }],
            )
            .unwrap(),
        )
        .unwrap();
    let first = fixture.first.to_string();
    let tree_hex = tree.to_string();
    let output = git(
        &fixture.source,
        &["commit-tree", &tree_hex, "-p", &first],
        b"incremental\n",
    );
    let tip: ObjectId = std::str::from_utf8(&output)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    fixture
        .source
        .references()
        .unwrap()
        .update_without_reflog(
            &name("refs/heads/main"),
            Target::Direct(tip),
            Expected::Value(Target::Direct(fixture.first)),
        )
        .unwrap();
    let refused = fixture.request().receive_prefetch_controlled(
        admit(),
        &known,
        PrefetchPlanLimits::default(),
        FetchLimits::default().with_max_known_bytes(1),
        &cancel,
    );
    let summary = match &refused {
        Ok(ready) => format!("ready with {} objects", ready.received().object_count()),
        Err(error) => format!("{error:?}"),
    };
    assert!(
        matches!(
            refused,
            Err(FetchWorkflowError::Transfer(FetchError::Limit(
                "known read bytes"
            )))
        ),
        "{summary}"
    );
    assert!(
        fixture
            .destination
            .objects()
            .unwrap()
            .read(tip)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fixture
            .destination
            .references()
            .unwrap()
            .read(&name("refs/prefetch/remotes/origin/main"))
            .unwrap(),
        Some(Target::Direct(fixture.first))
    );
    let ready = fixture
        .request()
        .receive_prefetch_controlled(
            admit(),
            &known,
            PrefetchPlanLimits::default(),
            FetchLimits::default(),
            &cancel,
        )
        .unwrap();
    assert!(ready.received().dependencies().contains(&fixture.first));
    FetchFinishOptions::default()
        .finish(ready, &cancel)
        .unwrap();
    assert_eq!(
        fixture
            .destination
            .objects()
            .unwrap()
            .read(blob)
            .unwrap()
            .unwrap()
            .data(),
        b"new payload"
    );
    assert_eq!(
        fixture
            .destination
            .references()
            .unwrap()
            .read(&name("refs/prefetch/remotes/origin/main"))
            .unwrap(),
        Some(Target::Direct(tip))
    );
    git(
        &fixture.destination,
        &["fsck", "--strict", "--no-dangling"],
        b"",
    );
}

/// A valid commit with many empty DEFLATE blocks tests the receive's compressed-input admission.
fn pad_source_commit(fixture: &Fixture) -> usize {
    let object = fixture
        .source
        .objects()
        .unwrap()
        .read(fixture.first)
        .unwrap()
        .unwrap();
    let mut raw = format!("commit {}\0", object.data().len()).into_bytes();
    raw.extend_from_slice(object.data());
    let compressed = crate::zlib_fixture::padded(&raw);
    let hex = fixture.first.to_string();
    let path = fixture.source.object_dir().join(&hex[..2]).join(&hex[2..]);
    std::fs::rename(&path, fixture.source.git_dir().join("original-commit")).unwrap();
    std::fs::write(path, &compressed).unwrap();
    compressed.len()
}

#[rstest::rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn controlled_receive_caps_compressed_source_without_changing_legacy(
    #[case] format: ObjectFormat,
    #[values(1, 2)] threads: usize,
) {
    let fixture = Fixture::new(format);
    let length = pad_source_commit(&fixture);
    let cancel = AtomicBool::new(false);
    let limits = FetchLimits::default()
        .with_max_threads(threads)
        .with_known_read(crate::ReadLimits::default().with_max_input_bytes(length - 1));
    let admitted = super::super::local_native::admit_source(
        fixture.source.git_dir(),
        LocalAdvertisementLimits::default(),
        &cancel,
    )
    .unwrap();
    let result = fixture.request().receive_prefetch_controlled(
        admitted,
        &KnownHistory::default(),
        PrefetchPlanLimits::default(),
        limits,
        &cancel,
    );
    assert!(matches!(
        result,
        Err(FetchWorkflowError::Transfer(FetchError::Limit(
            "loose compressed bytes"
        )))
    ));
    fixture.assert_destination_empty();
    let legacy_request = FetchRequest::prepare(
        fixture.destination.clone(),
        Refspecs::parse(Direction::Fetch, ["refs/heads/*:refs/remotes/origin/*"]).unwrap(),
        BTreeSet::new(),
        Reflog::Preserve,
    )
    .unwrap();
    let legacy = legacy_request
        .receive_local(
            fixture.source.git_dir(),
            &KnownHistory::default(),
            limits,
            TransportControl::new(&cancel),
            crate::fetch::LocalFetchObserver::default(),
        )
        .unwrap();
    assert_eq!(legacy.received().object_count(), 2);
    fixture.assert_destination_empty();
}
