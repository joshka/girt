//! Population/layout contracts from isolated Git executable fixtures.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/layout_git.rs"]
mod oracle;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use girt::fetch::{FetchError, FetchLimits, FetchWorkflowError};
    use girt::submodule::{self, Commands, Modules, Source, UpdateOptions};
    use girt::transport::{
        ChildConnection, ConnectError, ConnectRequest, Connection, Transport, TransportControl,
    };
    use girt::workflow::{self, Environment, NoCallbacks, TransferCallbacks, TransferError};
    use girt::{Repository, Signature};
    use rstest::rstest;

    use crate::oracle;

    fn git(path: &Path, args: &[&str]) -> String {
        let mut all = vec!["-c", "protocol.file.allow=always"];
        all.extend_from_slice(args);
        String::from_utf8(oracle::git(path, &all, b""))
            .unwrap()
            .trim()
            .to_owned()
    }
    struct Fixture {
        _directory: tempfile::TempDir,
        child: PathBuf,
        parent: PathBuf,
        comparison: PathBuf,
    }
    impl Fixture {
        fn new(format: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let child = root.join("child");
            let source = root.join("source");
            let parent = root.join("parent");
            let comparison = root.join("comparison");
            for path in [&child, &source] {
                std::fs::create_dir(path).unwrap();
                git(
                    path,
                    &[
                        "init",
                        "-q",
                        "-b",
                        "main",
                        &format!("--object-format={format}"),
                    ],
                );
            }
            std::fs::write(child.join("file"), b"one\n").unwrap();
            git(&child, &["add", "."]);
            git(&child, &["commit", "-qm", "one"]);
            git(
                &source,
                &[
                    "submodule",
                    "add",
                    "--name",
                    "math",
                    &format!("file://{}", child.display()),
                    "vendor/lib",
                ],
            );
            git(&source, &["commit", "-qam", "parent"]);
            for path in [&parent, &comparison] {
                git(
                    root,
                    &[
                        "clone",
                        "-q",
                        source.to_str().unwrap(),
                        path.to_str().unwrap(),
                    ],
                );
            }
            Self {
                _directory: directory,
                child,
                parent,
                comparison,
            }
        }
        fn populate(&self) -> Result<submodule::PopulateReport, submodule::PopulateError> {
            self.populate_with(&options(), &AtomicBool::new(false))
        }
        fn populate_with(
            &self,
            options: &UpdateOptions,
            cancel: &AtomicBool,
        ) -> Result<submodule::PopulateReport, submodule::PopulateError> {
            self.populate_calling(options, cancel, &mut NoCallbacks)
        }
        fn populate_calling(
            &self,
            options: &UpdateOptions,
            cancel: &AtomicBool,
            callbacks: &mut dyn TransferCallbacks,
        ) -> Result<submodule::PopulateReport, submodule::PopulateError> {
            let parent = Repository::open(&self.parent).unwrap();
            let modules =
                Modules::read(&parent, &parent.objects().unwrap(), Source::WorktreeOrIndex)
                    .unwrap()
                    .unwrap();
            let definition = modules.get(b"math").unwrap();
            definition
                .plan_init(parent.config(), self.parent.to_str().unwrap().as_bytes())
                .unwrap()
                .apply(&parent)
                .unwrap();
            let parent = Repository::open(&self.parent).unwrap();
            let recorded = parent
                .read_index(Default::default())
                .unwrap()
                .unwrap()
                .entries()
                .iter()
                .find(|e| e.path == b"vendor/lib")
                .unwrap()
                .id;
            let plan = definition
                .plan_update(parent.config(), recorded, Commands::Refuse)
                .unwrap();
            plan.populate_controlled(&parent, options, TransportControl::new(cancel), callbacks)
        }

        /// Records a commit in both superprojects that no reference of the child reaches.
        fn record_dangling_commit(&self) -> String {
            std::fs::write(self.child.join("file"), b"two\n").unwrap();
            git(&self.child, &["commit", "-qam", "two"]);
            let target = git(&self.child, &["rev-parse", "HEAD"]);
            git(&self.child, &["reset", "-q", "--hard", "HEAD~"]);
            self.record(&target);
            target
        }

        /// Records `target` as the submodule's commit in both parents.
        fn record(&self, target: &str) {
            for parent in [&self.parent, &self.comparison] {
                git(
                    parent,
                    &[
                        "update-index",
                        "--cacheinfo",
                        &format!("160000,{target},vendor/lib"),
                    ],
                );
            }
        }

        /// Serves the child from `git upload-pack` instead of girt's native local transfer.
        fn use_upload_pack(&self) {
            git(
                &self.parent,
                &[
                    "config",
                    "-f",
                    ".gitmodules",
                    "submodule.math.url",
                    &format!("mem::{}", self.child.display()),
                ],
            );
        }
    }

    /// `git upload-pack` on the path after `mem::`, speaking v0 or whatever the client asks for.
    #[derive(Clone, Copy)]
    struct UploadPack {
        v0: bool,
    }

    impl Transport for UploadPack {
        fn connect(
            &self,
            request: &ConnectRequest<'_>,
        ) -> Result<Box<dyn Connection>, ConnectError> {
            let mut command = Command::new("git");
            command
                .env_remove("GIT_PROTOCOL")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .arg("upload-pack")
                .arg(std::str::from_utf8(request.address()).unwrap())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            if let Some(protocol) = request.protocol().git_protocol().filter(|_| !self.v0) {
                command.env("GIT_PROTOCOL", protocol);
            }
            let child = command.spawn().map_err(ConnectError::new)?;
            Ok(Box::new(ChildConnection::new(child)))
        }
    }

    impl TransferCallbacks for UploadPack {
        fn transport(&self, scheme: &[u8]) -> Option<Arc<dyn Transport>> {
            (scheme == b"mem").then(|| Arc::new(*self) as Arc<dyn Transport>)
        }
    }

    /// Like [`UploadPack`], but only the first connection succeeds.
    #[derive(Clone, Default)]
    struct OneConnection {
        used: Arc<AtomicBool>,
    }

    impl Transport for OneConnection {
        fn connect(
            &self,
            request: &ConnectRequest<'_>,
        ) -> Result<Box<dyn Connection>, ConnectError> {
            if self.used.swap(true, Ordering::Relaxed) {
                return Err(ConnectError::new(std::io::Error::other("connection lost")));
            }
            UploadPack { v0: false }.connect(request)
        }
    }

    impl TransferCallbacks for OneConnection {
        fn transport(&self, scheme: &[u8]) -> Option<Arc<dyn Transport>> {
            (scheme == b"mem").then(|| Arc::new(self.clone()) as Arc<dyn Transport>)
        }
    }

    fn options() -> UpdateOptions {
        let person = Signature {
            name: b"Writer".to_vec(),
            email: b"a@example.com".to_vec(),
            seconds: 1_700_000_000,
            offset: girt::ZoneOffset::UTC,
        };
        UpdateOptions::new(person)
            .with_environment(Environment::default().with("GIT_ALLOW_PROTOCOL", "file:mem"))
    }

    #[test]
    fn absent_child_layout_and_detached_checkout_match_git_in_both_formats() {
        for format in ["sha1", "sha256"] {
            let fixture = Fixture::new(format);
            git(&fixture.comparison, &["submodule", "update", "--init"]);
            let report = fixture.populate().unwrap();
            assert!(report.cloned.is_some());
            assert!(report.gitfile_written);
            assert!(report.update.unwrap().head_updated);
            let child = fixture.parent.join("vendor/lib");
            assert_eq!(std::fs::read(child.join("file")).unwrap(), b"one\n");
            assert_eq!(
                git(&child, &["rev-parse", "HEAD"]),
                git(
                    &fixture.comparison.join("vendor/lib"),
                    &["rev-parse", "HEAD"]
                )
            );
            let repo = Repository::open(&child).unwrap();
            assert_eq!(
                repo.git_dir(),
                fixture
                    .parent
                    .join(".git/modules/math")
                    .canonicalize()
                    .unwrap()
            );
            assert!(repo.worktree().is_some());
            assert!(matches!(
                repo.references()
                    .unwrap()
                    .read(&girt::refs::RefName::HEAD)
                    .unwrap(),
                Some(girt::refs::Target::Direct(_))
            ));
            assert!(git(&fixture.parent, &["status", "--porcelain"]).is_empty());
            assert!(fixture.populate().unwrap().cloned.is_none());
        }
    }

    #[test]
    fn cancelled_population_does_not_clone_the_child() {
        let fixture = Fixture::new("sha1");

        let error = fixture
            .populate_with(&options(), &AtomicBool::new(true))
            .unwrap_err();

        assert!(
            matches!(&error.source, submodule::PopulateFailure::Clone(_)),
            "{error:?}"
        );
        assert!(error.report.cloned.is_none());
        assert!(!fixture.parent.join(".git/modules/math").exists());
    }

    #[test]
    fn fetch_limits_bound_the_clone_of_a_new_child() {
        let fixture = Fixture::new("sha1");
        let options = options().with_fetch_limits(FetchLimits::default().with_max_objects(1));

        let error = fixture
            .populate_with(&options, &AtomicBool::new(false))
            .unwrap_err();

        let submodule::PopulateFailure::Clone(source) = &error.source else {
            panic!("expected a clone failure, got {error:?}");
        };
        assert!(format!("{source:?}").contains("Limit("), "{source:?}");
        assert!(error.report.cloned.is_none());
    }

    #[test]
    fn fetch_limits_bound_the_fetch_into_an_existing_child() {
        let fixture = Fixture::new("sha1");
        fixture.populate().unwrap();
        std::fs::write(fixture.child.join("file"), b"two\n").unwrap();
        git(&fixture.child, &["commit", "-qam", "two"]);
        let target = git(&fixture.child, &["rev-parse", "HEAD"]);
        git(
            &fixture.parent,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{target},vendor/lib"),
            ],
        );
        let options = options().with_fetch_limits(FetchLimits::default().with_max_objects(1));

        let error = fixture
            .populate_with(&options, &AtomicBool::new(false))
            .unwrap_err();

        let submodule::PopulateFailure::Fetch(source) = &error.source else {
            panic!("expected a fetch failure, got {error:?}");
        };
        assert!(
            matches!(&**source, TransferError::Fetch(source)
                if matches!(**source, FetchWorkflowError::Transfer(FetchError::Limit(_)))),
            "{source:?}"
        );
        assert!(error.report.fetched.is_none());
    }

    #[test]
    fn fetch_limits_bound_the_fetch_by_id() {
        let fixture = Fixture::new("sha1");
        fixture.populate().unwrap();
        let child = fixture.parent.join("vendor/lib");
        let head = git(&child, &["rev-parse", "HEAD"]);
        fixture.record_dangling_commit();
        let options = options().with_fetch_limits(FetchLimits::default().with_max_objects(1));

        let error = fixture
            .populate_with(&options, &AtomicBool::new(false))
            .unwrap_err();

        let submodule::PopulateFailure::Fetch(source) = &error.source else {
            panic!("expected a fetch failure, got {error:?}");
        };
        assert!(
            matches!(&**source, TransferError::Fetch(source)
                if matches!(**source, FetchWorkflowError::Transfer(FetchError::Limit(_)))),
            "{source:?}"
        );
        assert!(error.report.fetched.is_some());
        assert!(!error.report.fetched_by_id);
        assert_eq!(git(&child, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn missing_commit_is_fetched_without_moving_the_child_branch() {
        let fixture = Fixture::new("sha1");
        fixture.populate().unwrap();
        let child = fixture.parent.join("vendor/lib");
        let branch = git(&child, &["rev-parse", "refs/heads/main"]);
        std::fs::write(fixture.child.join("file"), b"two\n").unwrap();
        git(&fixture.child, &["commit", "-qam", "two"]);
        let target = git(&fixture.child, &["rev-parse", "HEAD"]);
        git(
            &fixture.parent,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{target},vendor/lib"),
            ],
        );
        let report = fixture.populate().unwrap();
        assert!(report.fetched.is_some());
        assert_eq!(git(&child, &["rev-parse", "HEAD"]), target);
        assert_eq!(git(&child, &["rev-parse", "refs/heads/main"]), branch);
        assert_eq!(std::fs::read(child.join("file")).unwrap(), b"two\n");
    }

    #[rstest]
    #[case::new_sha1("sha1", None)]
    #[case::new_sha256("sha256", None)]
    #[case::existing_sha1("sha1", Some(&["submodule", "update", "-q", "--init"][..]))]
    #[case::existing_sha256("sha256", Some(&["submodule", "update", "-q", "--init"][..]))]
    #[case::existing_shallow(
        "sha1",
        Some(&["submodule", "update", "-q", "--init", "--depth=1"][..])
    )]
    fn dangling_recorded_commit_is_fetched_like_git(
        #[case] format: &str,
        #[case] populate: Option<&[&str]>,
        #[values(false, true)] upload_pack: bool,
    ) {
        let fixture = Fixture::new(format);
        if upload_pack {
            fixture.use_upload_pack();
        }
        let child = fixture.parent.join("vendor/lib");
        if let Some(update) = populate {
            let url = format!("file://{}", fixture.child.display());
            git(&fixture.parent, &["config", "submodule.math.url", &url]);
            for parent in [&fixture.parent, &fixture.comparison] {
                git(parent, update);
            }
            if upload_pack {
                let url = format!("mem::{}", fixture.child.display());
                git(&child, &["config", "remote.origin.url", &url]);
            }
        }
        let target = fixture.record_dangling_commit();

        let report = fixture
            .populate_calling(
                &options(),
                &AtomicBool::new(false),
                &mut UploadPack { v0: false },
            )
            .unwrap();

        assert_eq!(report.cloned.is_some(), populate.is_none());
        assert!(report.fetched_by_id);
        git(
            &fixture.comparison,
            &["submodule", "update", "-q", "--init"],
        );
        let expected = fixture.comparison.join("vendor/lib");
        let references = ["for-each-ref", "--format=%(objectname) %(refname)"];
        for command in [&["rev-parse", "HEAD"][..], &["status", "--porcelain"]] {
            assert_eq!(git(&child, command), git(&expected, command));
        }
        assert_eq!(git(&child, &["rev-parse", "HEAD"]), target);
        assert!(!git(&child, &references).contains(&target));
        assert_eq!(std::fs::read(child.join("file")).unwrap(), b"two\n");
        git(&child, &["fsck", "--strict"]);
        let packs = fixture.parent.join(".git/modules/math/objects/pack");
        assert!(std::fs::read_dir(packs).unwrap().all(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_none_or(|e| e != "promisor")
        }));
    }

    #[rstest]
    #[case::new(false)]
    #[case::existing(true)]
    fn refused_recorded_commit_can_be_populated_once_published(#[case] existing: bool) {
        let fixture = Fixture::new("sha1");
        fixture.use_upload_pack();
        let mut server = UploadPack { v0: true };
        let cancel = AtomicBool::new(false);
        if existing {
            fixture
                .populate_calling(&options(), &cancel, &mut server)
                .unwrap();
        }
        let target = fixture.record_dangling_commit();

        let error = fixture
            .populate_calling(&options(), &cancel, &mut server)
            .unwrap_err();

        assert!(
            matches!(error.source, submodule::PopulateFailure::MissingCommit(id)
                if id.to_string() == target),
            "{error:?}"
        );
        assert_eq!(error.report.cloned.is_some(), !existing);
        assert_eq!(error.report.fetched.is_some(), existing);
        assert!(error.report.update.is_none());

        git(&fixture.child, &["branch", "published", &target]);
        let report = fixture
            .populate_calling(&options(), &cancel, &mut server)
            .unwrap();

        assert!(report.fetched.is_some());
        let child = fixture.parent.join("vendor/lib");
        assert_eq!(git(&child, &["rev-parse", "HEAD"]), target);
        assert_eq!(std::fs::read(child.join("file")).unwrap(), b"two\n");
    }

    #[test]
    fn v0_server_allowing_any_id_sends_the_recorded_commit() {
        let fixture = Fixture::new("sha1");
        fixture.use_upload_pack();
        git(
            &fixture.child,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let target = fixture.record_dangling_commit();

        fixture
            .populate_calling(
                &options(),
                &AtomicBool::new(false),
                &mut UploadPack { v0: true },
            )
            .unwrap();

        let child = fixture.parent.join("vendor/lib");
        assert_eq!(git(&child, &["rev-parse", "HEAD"]), target);
    }

    #[test]
    fn nonempty_child_and_existing_modules_destination_are_never_replaced() {
        for modules_collision in [false, true] {
            let fixture = Fixture::new("sha1");
            let path = if modules_collision {
                fixture.parent.join(".git/modules/math")
            } else {
                fixture.parent.join("vendor/lib")
            };
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("sentinel"), b"keep").unwrap();
            assert!(fixture.populate().is_err());
            assert_eq!(std::fs::read(path.join("sentinel")).unwrap(), b"keep");
            assert!(!fixture.parent.join("vendor/lib/.git").exists());
        }
    }
    #[test]
    fn symlinked_checkout_or_modules_storage_is_never_followed() {
        use std::os::unix::fs::symlink;
        for storage in [false, true] {
            let fixture = Fixture::new("sha1");
            let elsewhere = fixture.child.join("untouched");
            std::fs::create_dir(&elsewhere).unwrap();
            let selected = if storage {
                fixture.parent.join(".git/modules")
            } else {
                fixture.parent.join("vendor/lib")
            };
            if selected.exists() {
                std::fs::remove_dir(&selected).unwrap();
            }
            symlink(&elsewhere, &selected).unwrap();
            assert!(fixture.populate().is_err());
            assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
        }
    }

    #[test]
    fn fetched_objects_remain_reported_when_dirty_checkout_refuses() {
        let fixture = Fixture::new("sha1");
        fixture.populate().unwrap();
        std::fs::write(fixture.parent.join("vendor/lib/file"), b"local edit\n").unwrap();
        std::fs::write(fixture.child.join("file"), b"two\n").unwrap();
        git(&fixture.child, &["commit", "-qam", "two"]);
        let target = git(&fixture.child, &["rev-parse", "HEAD"]);
        git(
            &fixture.parent,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{target},vendor/lib"),
            ],
        );
        let error = fixture.populate().unwrap_err();
        assert!(error.report.fetched.is_some());
        assert!(matches!(
            error.source,
            submodule::PopulateFailure::Update(_)
        ));
        assert_eq!(
            std::fs::read(fixture.parent.join("vendor/lib/file")).unwrap(),
            b"local edit\n"
        );
    }

    #[test]
    fn initial_checkout_uses_target_attributes_and_retains_layout_on_failure() {
        for fail in [false, true] {
            let fixture = Fixture::new("sha1");
            let attributes = if fail {
                b"file filter=required\n".as_slice()
            } else {
                b"file text eol=crlf\n".as_slice()
            };
            std::fs::write(fixture.child.join(".gitattributes"), attributes).unwrap();
            git(&fixture.child, &["add", "."]);
            git(&fixture.child, &["commit", "-qm", "attributes"]);
            let target = git(&fixture.child, &["rev-parse", "HEAD"]);
            git(
                &fixture.parent,
                &[
                    "update-index",
                    "--cacheinfo",
                    &format!("160000,{target},vendor/lib"),
                ],
            );
            if fail {
                // Exhausting the commit-read budget after clone exercises retained layout phases.
                let parent = Repository::open(&fixture.parent).unwrap();
                let modules =
                    Modules::read(&parent, &parent.objects().unwrap(), Source::WorktreeOrIndex)
                        .unwrap()
                        .unwrap();
                let definition = modules.get(b"math").unwrap();
                definition
                    .plan_init(parent.config(), b"ignored")
                    .unwrap()
                    .apply(&parent)
                    .unwrap();
                let parent = Repository::open(&fixture.parent).unwrap();
                let plan = definition
                    .plan_update(parent.config(), target.parse().unwrap(), Commands::Refuse)
                    .unwrap();
                let mut limits = girt::checkout::Limits::default();
                limits.max_object_bytes = 1;
                let options = UpdateOptions::new(Signature {
                    name: b"Writer".to_vec(),
                    email: b"a@example.com".to_vec(),
                    seconds: 1_700_000_000,
                    offset: girt::ZoneOffset::UTC,
                })
                .with_environment(Environment::default().with("GIT_ALLOW_PROTOCOL", "file"))
                .with_limits(limits);
                let error = plan
                    .populate(&parent, &options, &mut NoCallbacks)
                    .unwrap_err();
                assert!(error.report.cloned.is_some());
                assert!(error.report.worktree_configured);
                assert!(error.report.gitfile_written);
                assert!(fixture.parent.join("vendor/lib/.git").is_file());
            } else {
                fixture.populate().unwrap();
                assert_eq!(
                    std::fs::read(fixture.parent.join("vendor/lib/file")).unwrap(),
                    b"one\r\n"
                );
            }
        }
    }
    /// The recorded commit is the remote's tip, below it, or on no branch at all.
    #[rstest]
    #[case::tip(|_: &Fixture| ())]
    #[case::below_the_boundary(|fixture: &Fixture| {
        git(&fixture.child, &["commit", "-q", "--allow-empty", "-m", "newer"]);
    })]
    #[case::dangling(|fixture: &Fixture| {
        fixture.record_dangling_commit();
    })]
    fn shallow_children_are_cloned_like_git(
        #[case] change: fn(&Fixture),
        #[values("sha1", "sha256")] format: &str,
        #[values(false, true)] upload_pack: bool,
    ) {
        let fixture = Fixture::new(format);
        git(
            &fixture.child,
            &["commit", "-q", "--allow-empty", "-m", "two"],
        );
        fixture.record(&git(&fixture.child, &["rev-parse", "HEAD"]));
        change(&fixture);
        if upload_pack {
            fixture.use_upload_pack();
        }
        // Git ignores a depth for a plain path.
        let url = format!("file://{}", fixture.child.display());
        git(&fixture.comparison, &["config", "submodule.math.url", &url]);
        for parent in [&fixture.parent, &fixture.comparison] {
            let file = [
                "config",
                "-f",
                ".gitmodules",
                "submodule.math.shallow",
                "true",
            ];
            git(parent, &file);
        }

        let report = fixture
            .populate_calling(
                &options(),
                &AtomicBool::new(false),
                &mut UploadPack { v0: false },
            )
            .unwrap();

        assert!(report.cloned.is_some());
        git(
            &fixture.comparison,
            &["submodule", "update", "-q", "--init"],
        );
        let child = fixture.parent.join("vendor/lib");
        let expected = fixture.comparison.join("vendor/lib");
        let references = ["for-each-ref", "--format=%(objectname) %(refname)"];
        for command in [
            &["rev-parse", "HEAD"][..],
            &["rev-parse", "--is-shallow-repository"],
            &["rev-list", "--all", "HEAD"],
            &["status", "--porcelain"],
            &references,
        ] {
            assert_eq!(git(&child, command), git(&expected, command));
        }
        let shallow = |parent: &Path| std::fs::read(parent.join(".git/modules/math/shallow"));
        assert_eq!(
            shallow(&fixture.parent).unwrap(),
            shallow(&fixture.comparison).unwrap()
        );
        git(&child, &["fsck", "--strict"]);
    }

    #[test]
    fn a_shallow_child_without_its_tags_can_be_retried() {
        let fixture = Fixture::new("sha1");
        git(&fixture.child, &["tag", "-a", "-m", "tip", "tip"]);
        fixture.use_upload_pack();
        git(
            &fixture.parent,
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.math.shallow",
                "true",
            ],
        );
        let cancel = AtomicBool::new(false);
        let mut one_connection = OneConnection::default();

        let error = fixture
            .populate_calling(&options(), &cancel, &mut one_connection)
            .unwrap_err();

        assert!(matches!(
            error.source,
            submodule::PopulateFailure::Clone(error)
                if matches!(*error, workflow::CloneError::Tags { .. })
        ));
        assert!(error.report.gitfile_written);
        fixture
            .populate_calling(&options(), &cancel, &mut UploadPack { v0: false })
            .unwrap();
        let child = fixture.parent.join("vendor/lib");
        assert_eq!(
            git(&child, &["rev-parse", "HEAD"]),
            git(&fixture.child, &["rev-parse", "HEAD"])
        );
        assert_eq!(git(&child, &["status", "--porcelain"]), "");
        assert_eq!(
            git(&child, &["rev-parse", "refs/tags/tip"]),
            git(&fixture.child, &["rev-parse", "refs/tags/tip"])
        );
    }

    /// Git reads `submodule.<name>.shallow` only from `.gitmodules`.
    #[test]
    fn shallow_in_configuration_is_ignored_like_git() {
        let fixture = Fixture::new("sha1");
        let child = fixture.child.join("file");
        std::fs::write(child, b"two\n").unwrap();
        git(&fixture.child, &["commit", "-qam", "two"]);
        fixture.record(&git(&fixture.child, &["rev-parse", "HEAD"]));
        let url = format!("file://{}", fixture.child.display());
        git(&fixture.comparison, &["config", "submodule.math.url", &url]);
        for parent in [&fixture.parent, &fixture.comparison] {
            git(parent, &["config", "submodule.math.shallow", "true"]);
        }

        fixture.populate().unwrap();
        git(
            &fixture.comparison,
            &["submodule", "update", "-q", "--init"],
        );

        for parent in [&fixture.parent, &fixture.comparison] {
            let child = parent.join("vendor/lib");
            assert_eq!(git(&child, &["rev-list", "--count", "HEAD"]), "2");
        }
    }

    #[test]
    fn unadvertised_missing_target_is_never_replaced_with_the_remote_tip() {
        let fixture = Fixture::new("sha1");
        fixture.populate().unwrap();
        let old = git(&fixture.parent.join("vendor/lib"), &["rev-parse", "HEAD"]);
        git(
            &fixture.parent,
            &[
                "update-index",
                "--cacheinfo",
                "160000,1111111111111111111111111111111111111111,vendor/lib",
            ],
        );
        let error = fixture.populate().unwrap_err();
        assert!(matches!(
            error.source,
            submodule::PopulateFailure::MissingCommit(_)
        ));
        assert!(error.report.fetched.is_some());
        assert_eq!(
            git(&fixture.parent.join("vendor/lib"), &["rev-parse", "HEAD"]),
            old
        );
    }
}

#[test]
fn none_never_starts_transport_and_unsupported_platform_is_explicit() {
    use girt::{InitKind, ObjectFormat, Repository, Signature, submodule, workflow};
    let directory = tempfile::tempdir().unwrap();
    let parent = Repository::init(
        ObjectFormat::Sha1,
        directory.path().join("parent"),
        InitKind::Worktree,
    )
    .unwrap();
    let modules = submodule::Modules::parse(
        b"[submodule \"math\"]\npath=lib\nurl=https://invalid.example/math\nupdate=none\n",
    )
    .unwrap();
    let definition = modules.get(b"math").unwrap();
    definition
        .plan_init(parent.config(), b"unused")
        .unwrap()
        .apply(&parent)
        .unwrap();
    let parent = Repository::open(parent.worktree().unwrap()).unwrap();
    let plan = definition
        .plan_update(
            parent.config(),
            "1111111111111111111111111111111111111111".parse().unwrap(),
            submodule::Commands::Refuse,
        )
        .unwrap();
    let options = submodule::UpdateOptions::new(Signature {
        name: b"Writer".to_vec(),
        email: b"a@example.com".to_vec(),
        seconds: 1_700_000_000,
        offset: girt::ZoneOffset::UTC,
    });
    assert!(
        plan.populate(&parent, &options, &mut workflow::NoCallbacks)
            .unwrap()
            .update
            .is_some()
    );
    assert!(!parent.common_dir().join("modules").exists());
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let mut edit = parent.edit_config(1024 * 1024).unwrap();
        edit.document_mut()
            .append("submodule", Some(b"math"), "update", b"checkout")
            .unwrap();
        edit.commit().unwrap();
        let parent = Repository::open(parent.worktree().unwrap()).unwrap();
        let plan = definition
            .plan_update(
                parent.config(),
                plan.recorded(),
                submodule::Commands::Refuse,
            )
            .unwrap();
        assert!(matches!(
            plan.populate(&parent, &options, &mut workflow::NoCallbacks)
                .unwrap_err()
                .source,
            submodule::PopulateFailure::Update(submodule::UpdateError::UnsupportedPlatform)
        ));
    }
}
