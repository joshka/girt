//! Application transports: a `mem::<path>` scheme served by `git upload-pack` through
//! `ChildConnection`, compared with `git ls-remote` on the same repository.
#[allow(dead_code)]
#[path = "support/pack_git.rs"]
mod pack_git;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use girt::Repository;
use girt::fetch::{FetchError, FetchLimits, FetchWorkflowError};
use girt::transport::{
    ChildConnection, ConnectError, ConnectRequest, Connection, Transport, TransportControl,
};
use girt::workflow::{Environment, FetchOptions, TransferCallbacks, TransferError};
use pack_git::{Fixture, git};
use rstest::rstest;

// Runs the requested Git service on the path after `mem::`, with isolated configuration.
struct GitService;

impl Transport for GitService {
    fn connect(&self, request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        spawn(service_command(request))
    }
}

// `GitService`, with the service's packet trace written to a file.
struct TracedService(PathBuf);

impl Transport for TracedService {
    fn connect(&self, request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        let mut command = service_command(request);
        command.env("GIT_TRACE_PACKET", &self.0);
        spawn(command)
    }
}

fn service_command(request: &ConnectRequest<'_>) -> Command {
    assert_eq!(request.scheme(), b"mem");
    let path = String::from_utf8(request.address().to_vec()).unwrap();
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    if let Some(protocol) = request.protocol().git_protocol() {
        command.env("GIT_PROTOCOL", protocol);
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/nonexistent/girt-test-config")
        .args([request.service().name().trim_start_matches("git-"), &path]);
    command
}

fn spawn(mut command: Command) -> Result<Box<dyn Connection>, ConnectError> {
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // A v2 service reports the session girt closes after listing as a hang-up.
        .stderr(Stdio::null())
        .spawn()
        .map_err(ConnectError::new)?;
    Ok(Box::new(ChildConnection::new(child)))
}

struct Refusing;

impl Transport for Refusing {
    fn connect(&self, _request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        Err(ConnectError::new("vault is sealed"))
    }
}

struct Registered(Option<Arc<dyn Transport>>);

impl TransferCallbacks for Registered {
    fn transport(&self, scheme: &[u8]) -> Option<Arc<dyn Transport>> {
        (scheme == b"mem").then(|| self.0.clone()).flatten()
    }
}

// A repository whose `origin` is `mem::<fixture>`, with `extra` configuration.
fn local(fixture: &Fixture, extra: &[(&str, &str)]) -> (tempfile::TempDir, Repository) {
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "--quiet", "."], b"");
    let url = format!("mem::{}", fixture.root.path().display());
    git(directory.path(), &["remote", "add", "origin", &url], b"");
    for (name, value) in extra {
        git(directory.path(), &["config", name, value], b"");
    }
    let repository = Repository::open(directory.path()).unwrap();
    (directory, repository)
}

#[rstest]
#[case::v0("0")]
#[case::v2("2")]
fn remote_refs_match_git_ls_remote(#[case] version: &str) {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(
        &fixture,
        &[
            ("protocol.mem.allow", "always"),
            ("protocol.version", version),
        ],
    );
    let mut callbacks = Registered(Some(Arc::new(GitService)));
    let listing = girt::workflow::remote_refs(
        &repository,
        "origin",
        &Environment::default(),
        &mut callbacks,
    )
    .unwrap();
    let mut girt_lines: Vec<String> = listing
        .advertisement
        .refs
        .iter()
        .map(|reference| {
            let suffix = match reference.kind {
                girt::fetch::AdvertisementKind::PeeledHint => "^{}",
                _ => "",
            };
            format!(
                "{}\t{}{suffix}",
                reference.id,
                String::from_utf8_lossy(reference.name.as_bytes())
            )
        })
        .collect();
    let git_output = git(fixture.root.path(), &["ls-remote", "."], b"");
    let mut git_lines: Vec<String> = String::from_utf8(git_output)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    girt_lines.sort();
    git_lines.sort();
    assert_eq!(girt_lines, git_lines);
    let expected = if version == "2" {
        girt::fetch::ProtocolVersion::V2
    } else {
        girt::fetch::ProtocolVersion::V0
    };
    assert_eq!(listing.version, expected);
}

#[test]
fn unregistered_scheme_is_unsupported() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let result = girt::workflow::remote_refs(
        &repository,
        "origin",
        &Environment::default(),
        &mut Registered(None),
    );
    assert!(matches!(
        result,
        Err(TransferError::UnsupportedTransport(_))
    ));
}

#[test]
fn protocol_policy_still_applies() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[]);
    let result = girt::workflow::remote_refs(
        &repository,
        "origin",
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    );
    assert!(
        matches!(result, Err(TransferError::Configuration(_))),
        "{result:?}"
    );
}

#[test]
fn connect_failure_is_reported() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let result = girt::workflow::remote_refs(
        &repository,
        "origin",
        &Environment::default(),
        &mut Registered(Some(Arc::new(Refusing))),
    );
    let error = result.unwrap_err();
    assert!(matches!(error, TransferError::Transport(_)), "{error:?}");
    assert!(
        std::error::Error::source(&error)
            .is_some_and(|source| source.to_string().contains("vault is sealed"))
    );
}

fn refs(directory: &std::path::Path, prefix: &str) -> String {
    String::from_utf8(git(
        directory,
        &["for-each-ref", "--format=%(objectname) %(refname)", prefix],
        b"",
    ))
    .unwrap()
}

#[rstest]
#[case::v0("0")]
#[case::v2("2")]
fn fetch_matches_git_fetch(#[case] version: &str) {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (directory, repository) = local(
        &fixture,
        &[
            ("protocol.mem.allow", "always"),
            ("protocol.version", version),
        ],
    );
    girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"]),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();

    let expected = tempfile::tempdir().unwrap();
    git(expected.path(), &["init", "--quiet", "."], b"");
    let source = fixture.root.path().to_str().unwrap();
    git(
        expected.path(),
        &[
            "fetch",
            "--quiet",
            source,
            "refs/heads/*:refs/remotes/origin/*",
        ],
        b"",
    );
    assert_eq!(
        refs(directory.path(), "refs/remotes/origin"),
        refs(expected.path(), "refs/remotes/origin")
    );
    git(directory.path(), &["fsck", "--strict"], b"");
}

/// `origin/HEAD` follows the remote's default branch whichever branch is selected.
#[rstest]
#[case::v0("0", girt::ObjectFormat::Sha1, None)]
#[case::v2("2", girt::ObjectFormat::Sha1, None)]
#[case::v2_sha256("2", girt::ObjectFormat::Sha256, None)]
#[case::v0_other_branch("0", girt::ObjectFormat::Sha1, Some("other"))]
#[case::v2_other_branch("2", girt::ObjectFormat::Sha1, Some("other"))]
fn clone_matches_git_clone(
    #[case] version: &str,
    #[case] format: girt::ObjectFormat,
    #[case] branch: Option<&str>,
) {
    let fixture = Fixture::new(format, true, 2);
    let source = fixture.root.path().to_str().unwrap();
    let mut options = girt::workflow::CloneOptions::default();
    let mut git_clone_args = vec!["clone", "--quiet", source, "git"];
    if let Some(branch) = branch {
        git(fixture.root.path(), &["branch", branch, "HEAD"], b"");
        let selected = girt::refs::RefName::new(format!("refs/heads/{branch}")).unwrap();
        options = options.with_selection(girt::clone::BranchSelection::Branch(selected));
        git_clone_args.extend(["--branch", branch]);
    }

    let clone = clone_over_mem(&fixture, version, &options);
    let scratch = tempfile::tempdir().unwrap();
    git(scratch.path(), &git_clone_args, b"");

    let girt_clone = clone.path().join("clone");
    let git_clone = scratch.path().join("git");
    assert_eq!(refs(&girt_clone, "refs"), refs(&git_clone, "refs"));
    for name in ["HEAD", "refs/remotes/origin/HEAD"] {
        assert_eq!(
            git(&girt_clone, &["symbolic-ref", name], b""),
            git(&git_clone, &["symbolic-ref", name], b"")
        );
    }
    git(&girt_clone, &["fsck", "--strict"], b"");
}

/// girt's bare layout keeps remote-tracking references, so it gets `origin/HEAD` too.
#[test]
fn bare_clone_records_the_remote_default_branch() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let options = girt::workflow::CloneOptions::default()
        .with_kind(girt::InitKind::Bare)
        .with_checkout(false);

    let clone = clone_over_mem(&fixture, "2", &options);

    assert_eq!(
        git(
            &clone.path().join("clone"),
            &["symbolic-ref", "refs/remotes/origin/HEAD"],
            b""
        ),
        b"refs/remotes/origin/main\n"
    );
}

/// Without a symbolic remote `HEAD` there is no default branch to record. Git guesses one from
/// equal commit IDs when the remote `HEAD` is detached; girt doesn't.
#[test]
fn clone_of_a_detached_remote_records_no_default_branch() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    git(
        fixture.root.path(),
        &["update-ref", "--no-deref", "HEAD", "refs/heads/main"],
        b"",
    );

    let clone = clone_over_mem(&fixture, "2", &Default::default());

    let names = refs(&clone.path().join("clone"), "refs/remotes");
    assert!(names.contains("refs/remotes/origin/main"), "{names}");
    assert!(!names.contains("origin/HEAD"), "{names}");
}

/// These branches are tracked at or below `origin/HEAD`, so the clone keeps them and records no
/// default branch.
#[rstest]
#[case::same_name("HEAD")]
#[case::below("HEAD/topic")]
#[case::other_case("head")]
fn clone_keeps_tracking_a_branch_that_occupies_the_default_name(#[case] branch: &str) {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let source = format!("refs/heads/{branch}");
    git(
        fixture.root.path(),
        &["update-ref", &source, "refs/heads/main"],
        b"",
    );

    let clone = clone_over_mem(&fixture, "2", &Default::default());

    let clone = clone.path().join("clone");
    let names = git(
        &clone,
        &[
            "for-each-ref",
            "--format=%(refname) %(symref)",
            "refs/remotes",
        ],
        b"",
    );
    let mut expected = [
        format!("refs/remotes/origin/{branch} "),
        "refs/remotes/origin/main ".to_owned(),
    ];
    expected.sort();
    assert_eq!(
        String::from_utf8(names)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        expected
    );
}

/// On a case-insensitive filesystem `origin/HEAD` would name itself.
#[test]
fn clone_of_a_default_branch_called_head_stays_readable() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    git(
        fixture.root.path(),
        &["update-ref", "refs/heads/head", "refs/heads/main"],
        b"",
    );
    git(
        fixture.root.path(),
        &["symbolic-ref", "HEAD", "refs/heads/head"],
        b"",
    );

    let clone = clone_over_mem(&fixture, "2", &Default::default());

    assert_eq!(
        git(
            &clone.path().join("clone"),
            &["rev-parse", "refs/remotes/origin/head"],
            b""
        ),
        git(fixture.root.path(), &["rev-parse", "refs/heads/main"], b"")
    );
}

// Clones the fixture into `clone` below the returned directory, through `GitService`.
fn clone_over_mem(
    fixture: &Fixture,
    version: &str,
    options: &girt::workflow::CloneOptions,
) -> tempfile::TempDir {
    let scratch = tempfile::tempdir().unwrap();
    let config = format!("[protocol]\nversion = {version}\n[protocol \"mem\"]\nallow = always\n");
    let inputs = girt::config::ConfigInputs::default()
        .with_command(Some(girt::Config::parse(config.as_bytes()).unwrap()));
    girt::workflow::clone_with(
        &format!("mem::{}", fixture.root.path().display()),
        scratch.path().join("clone"),
        options,
        &inputs,
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    scratch
}

// A service that fails without a listing is reported as the transport's failure.
#[cfg(unix)]
struct Failing;

#[cfg(unix)]
impl Transport for Failing {
    fn connect(&self, _request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        let child = Command::new("sh")
            .args(["-c", "exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(ConnectError::new)?;
        Ok(Box::new(ChildConnection::new(child)))
    }
}

#[cfg(unix)]
#[test]
fn failed_service_explains_missing_listing() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let result = girt::workflow::remote_refs(
        &repository,
        "origin",
        &Environment::default(),
        &mut Registered(Some(Arc::new(Failing))),
    );
    let error = result.unwrap_err();
    assert!(matches!(error, TransferError::Transport(_)), "{error:?}");
    assert!(error.to_string().contains("exit"), "{error}");
}

#[test]
fn push_publishes_like_git_push() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let scratch = tempfile::tempdir().unwrap();
    let source = fixture.root.path().to_str().unwrap();
    git(scratch.path(), &["clone", "--quiet", source, "local"], b"");
    let local = scratch.path().join("local");
    git(
        &local,
        &[
            "-c",
            "user.name=Push",
            "-c",
            "user.email=push@example.com",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "pushed",
        ],
        b"",
    );
    let pushed = String::from_utf8(git(&local, &["rev-parse", "HEAD"], b""))
        .unwrap()
        .trim()
        .to_owned();
    let url = format!("mem::{source}");
    git(&local, &["remote", "set-url", "origin", &url], b"");
    git(&local, &["config", "protocol.mem.allow", "always"], b"");
    let repository = Repository::open(&local).unwrap();
    let report = girt::workflow::push(
        &repository,
        "origin",
        vec![girt::push::PushCommand::new(
            girt::refs::RefName::new("refs/heads/pushed").unwrap(),
            None,
            pushed.parse().unwrap(),
        )],
        &girt::workflow::PushOptions::default(),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    assert!(report.all_succeeded(), "{report:?}");
    let published = git(
        fixture.root.path(),
        &["rev-parse", "refs/heads/pushed"],
        b"",
    );
    assert_eq!(String::from_utf8(published).unwrap().trim(), pushed);
    git(fixture.root.path(), &["fsck", "--strict"], b"");
}

// The service exits when girt ends the session without sending; girt's own reason stands.
#[test]
fn local_push_failure_is_not_masked_by_the_service() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let main = String::from_utf8(git(fixture.root.path(), &["rev-parse", "HEAD"], b"")).unwrap();
    // The new, empty repository does not have the object it is asked to push.
    let result = girt::workflow::push(
        &repository,
        "origin",
        vec![girt::push::PushCommand::new(
            girt::refs::RefName::new("refs/heads/copy").unwrap(),
            None,
            main.trim().parse().unwrap(),
        )],
        &girt::workflow::PushOptions::default(),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    );
    assert!(matches!(result, Err(TransferError::Push(_))), "{result:?}");
}

/// Blob IDs in `rev-list --missing=print` output, sorted.
fn missing_objects(directory: &std::path::Path) -> Vec<String> {
    let listed = git(
        directory,
        &["rev-list", "--objects", "--all", "--missing=print"],
        b"",
    );
    let mut missing: Vec<String> = String::from_utf8(listed)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix('?').map(str::to_owned))
        .collect();
    missing.sort();
    missing
}

/// A blobless fetch from a server that allows filters receives commits and trees only, and
/// leaves a repository Git accepts as a partial clone of `origin`.
#[rstest]
#[case::v0_sha1("0", girt::ObjectFormat::Sha1)]
#[case::v2_sha1("2", girt::ObjectFormat::Sha1)]
#[case::v0_sha256("0", girt::ObjectFormat::Sha256)]
#[case::v2_sha256("2", girt::ObjectFormat::Sha256)]
fn blobless_fetch_leaves_a_partial_clone(
    #[case] version: &str,
    #[case] format: girt::ObjectFormat,
) {
    let fixture = Fixture::new(format, true, 3);
    git(
        fixture.root.path(),
        &["config", "uploadpack.allowFilter", "true"],
        b"",
    );
    let directory = tempfile::tempdir().unwrap();
    git(
        directory.path(),
        &["init", "--quiet", &format!("--object-format={format}"), "."],
        b"",
    );
    let url = format!("mem::{}", fixture.root.path().display());
    git(directory.path(), &["remote", "add", "origin", &url], b"");
    git(
        directory.path(),
        &["config", "protocol.mem.allow", "always"],
        b"",
    );
    git(
        directory.path(),
        &["config", "protocol.version", version],
        b"",
    );
    let repository = Repository::open(directory.path()).unwrap();

    let outcome = girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"])
            .with_filter(girt::fetch::ObjectFilter::BlobNone),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    assert!(outcome.filter_applied);

    let mut blobs: Vec<String> = fixture
        .records
        .iter()
        .filter(|(_, kind, _)| *kind == girt::ObjectKind::Blob)
        .map(|(id, _, _)| id.to_string())
        .collect();
    blobs.sort();
    assert_eq!(missing_objects(directory.path()), blobs);
    let pack = directory.path().join(".git/objects/pack");
    let promisors = std::fs::read_dir(&pack)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|extension| extension == "promisor")
        })
        .count();
    assert_eq!(promisors, 1);
    let config = |name: &str| {
        String::from_utf8(git(directory.path(), &["config", "get", name], b"")).unwrap()
    };
    assert_eq!(config("remote.origin.promisor"), "true\n");
    assert_eq!(config("remote.origin.partialclonefilter"), "blob:none\n");
    assert_eq!(config("core.repositoryformatversion"), "1\n");
    git(directory.path(), &["fsck", "--strict"], b"");

    // A later fetch without an explicit filter keeps using the configured one.
    let repository = Repository::open(directory.path()).unwrap();
    let outcome = girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/tags/*:refs/tags/*"]),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    assert!(outcome.filter_applied);
    assert_eq!(missing_objects(directory.path()), blobs);
    git(directory.path(), &["fsck", "--strict"], b"");

    // `without_filter` overrides the configured filter, like `git fetch --no-filter`.
    let outcome = girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/tags/*:refs/tags/*"]).without_filter(),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    assert!(!outcome.filter_applied);
    assert_eq!(config("remote.origin.partialclonefilter"), "blob:none\n");
}

/// A server that does not allow filters sends every object; the fetch reports that the filter
/// was not applied and installs an ordinary pack.
#[rstest]
#[case::v0("0")]
#[case::v2("2")]
fn filter_unsupported_by_server_fetches_everything(#[case] version: &str) {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (directory, repository) = local(
        &fixture,
        &[
            ("protocol.mem.allow", "always"),
            ("protocol.version", version),
        ],
    );
    let outcome = girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"])
            .with_filter(girt::fetch::ObjectFilter::BlobNone),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    assert!(!outcome.filter_applied);
    assert!(missing_objects(directory.path()).is_empty());
    let pack = directory.path().join(".git/objects/pack");
    assert!(std::fs::read_dir(&pack).unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|extension| extension != "promisor")
    }));
    git(directory.path(), &["fsck", "--strict"], b"");
}

fn promisor_packs(directory: &std::path::Path) -> usize {
    std::fs::read_dir(directory.join(".git/objects/pack"))
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|extension| extension == "promisor")
        })
        .count()
}

/// After a blobless fetch, `fetch_missing` asks `git upload-pack` for named blobs and installs
/// them in a second promisor pack that Git accepts. Protocol v2 allows such wants by default; v0
/// needs `uploadpack.allowAnySHA1InWant`.
#[rstest]
#[case::v0_sha1("0", girt::ObjectFormat::Sha1)]
#[case::v2_sha1("2", girt::ObjectFormat::Sha1)]
#[case::v0_sha256("0", girt::ObjectFormat::Sha256)]
#[case::v2_sha256("2", girt::ObjectFormat::Sha256)]
fn missing_blobs_fetch_from_upload_pack(#[case] version: &str, #[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 3);
    git(
        fixture.root.path(),
        &["config", "uploadpack.allowFilter", "true"],
        b"",
    );
    let directory = tempfile::tempdir().unwrap();
    git(
        directory.path(),
        &["init", "--quiet", &format!("--object-format={format}"), "."],
        b"",
    );
    let url = format!("mem::{}", fixture.root.path().display());
    git(directory.path(), &["remote", "add", "origin", &url], b"");
    for (name, value) in [
        ("protocol.mem.allow", "always"),
        ("protocol.version", version),
    ] {
        git(directory.path(), &["config", name, value], b"");
    }
    let repository = Repository::open(directory.path()).unwrap();
    girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"])
            .with_filter(girt::fetch::ObjectFilter::BlobNone),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    let missing = missing_objects(directory.path());
    assert!(missing.len() >= 2);
    let wanted: Vec<girt::ObjectId> = missing[..2].iter().map(|id| id.parse().unwrap()).collect();

    let repository = Repository::open(directory.path()).unwrap();
    let fetch = || {
        girt::workflow::fetch_missing(
            &repository,
            "origin",
            &wanted,
            &Environment::default(),
            &mut Registered(Some(Arc::new(GitService))),
        )
    };
    if version == "0" {
        // Git's v0 upload-pack refuses wants no reference advertises.
        assert!(matches!(fetch(), Err(TransferError::Fetch(_))));
        assert_eq!(promisor_packs(directory.path()), 1);
        git(
            fixture.root.path(),
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
            b"",
        );
    }
    let report = fetch().unwrap();
    assert_eq!(report.fetched, wanted);
    assert_eq!(promisor_packs(directory.path()), 2);
    assert_eq!(missing_objects(directory.path()), missing[2..]);

    let objects = Repository::open(directory.path())
        .unwrap()
        .objects()
        .unwrap();
    for id in &wanted {
        let expected = fixture
            .records
            .iter()
            .find(|(record, _, _)| record == id)
            .unwrap();
        assert_eq!(objects.read(*id).unwrap().unwrap().data(), expected.2);
        // Git reads the blob itself; it cannot lazily fetch over the `mem::` scheme.
        assert_eq!(
            git(
                directory.path(),
                &["cat-file", "blob", &id.to_string()],
                b""
            ),
            expected.2
        );
    }
    git(directory.path(), &["fsck", "--strict"], b"");
}

/// A remote that isn't a promisor is refused before anything is sent.
#[test]
fn missing_objects_from_a_non_promisor_are_refused() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let wanted = fixture.records[0].0;
    let result = girt::workflow::fetch_missing(
        &repository,
        "origin",
        &[wanted],
        &Environment::default(),
        &mut Registered(Some(Arc::new(Refusing))),
    );
    assert!(matches!(result, Err(TransferError::NotPromisor(name)) if name == "origin"));
}

/// A blobless clone from `git upload-pack` writes Git's promisor configuration and marker, then
/// fetches only the checked-out files' blobs in a second promisor pack before checking out. A
/// branch the checkout doesn't touch keeps its blob promised. Without checkout, nothing more is
/// fetched.
#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn blobless_clone_fetches_checkout_blobs(#[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 3);
    let root = fixture.root.path();
    git(root, &["config", "uploadpack.allowFilter", "true"], b"");
    let other = git(
        root,
        &["hash-object", "-w", "--stdin"],
        b"only on the side branch\n",
    );
    let other = String::from_utf8(other).unwrap().trim().to_owned();
    let tree = git(
        root,
        &["mktree"],
        format!("100644 blob {other}\tside\n").as_bytes(),
    );
    let tree = String::from_utf8(tree).unwrap().trim().to_owned();
    let side = git(root, &["commit-tree", &tree], b"side\n");
    let side = String::from_utf8(side).unwrap().trim().to_owned();
    git(root, &["update-ref", "refs/heads/side", &side], b"");

    let scratch = tempfile::tempdir().unwrap();
    let inputs = girt::config::ConfigInputs::default().with_command(Some(
        girt::Config::parse(b"[protocol \"mem\"]\nallow = always\n").unwrap(),
    ));
    let url = format!("mem::{}", root.display());
    let clone = |name: &str, checkout: bool| {
        girt::workflow::clone_with(
            &url,
            scratch.path().join(name),
            &girt::workflow::CloneOptions::default()
                .with_checkout(checkout)
                .with_filter(girt::fetch::ObjectFilter::BlobNone),
            &inputs,
            &Environment::default(),
            &mut Registered(Some(Arc::new(GitService))),
        )
        .unwrap()
    };

    let outcome = clone("checkout", true);
    assert!(outcome.filter_applied);
    let mut head_blobs: Vec<girt::ObjectId> = fixture
        .records
        .iter()
        .filter(|(_, kind, _)| *kind == girt::ObjectKind::Blob)
        .map(|(id, _, _)| *id)
        .collect();
    let promised = outcome.promised.unwrap();
    let mut fetched = promised.fetched.clone();
    fetched.sort();
    head_blobs.sort();
    assert_eq!(fetched, head_blobs);
    assert!(outcome.checkout.unwrap().index_published);
    let directory = scratch.path().join("checkout");
    assert_eq!(missing_objects(&directory), std::slice::from_ref(&other));
    assert_eq!(promisor_packs(&directory), 2);
    let config =
        |name: &str| String::from_utf8(git(&directory, &["config", "get", name], b"")).unwrap();
    assert_eq!(config("remote.origin.promisor"), "true\n");
    assert_eq!(config("remote.origin.partialclonefilter"), "blob:none\n");
    assert_eq!(config("core.repositoryformatversion"), "1\n");
    // Like Git's clone, the first marker lists the advertised tips.
    let markers: Vec<String> = std::fs::read_dir(directory.join(".git/objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "promisor")
        })
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    assert!(
        markers
            .iter()
            .any(|marker| marker.contains(&format!("{side} refs/heads/side\n"))),
        "{markers:?}"
    );
    assert!(git(&directory, &["status", "--porcelain"], b"").is_empty());
    git(&directory, &["fsck", "--strict"], b"");

    let outcome = clone("bare-tree", false);
    assert!(outcome.promised.is_none() && outcome.checkout.is_none());
    let directory = scratch.path().join("bare-tree");
    let mut all_blobs: Vec<String> = head_blobs.iter().map(ToString::to_string).collect();
    all_blobs.push(other);
    all_blobs.sort();
    assert_eq!(missing_objects(&directory), all_blobs);
    assert_eq!(promisor_packs(&directory), 1);
    git(&directory, &["fsck", "--strict"], b"");
}

/// The checkout prefetch walks nested trees, fetches symlink targets like file contents, and
/// skips gitlinks, which name commits in another repository.
#[cfg(unix)]
#[test]
fn blobless_clone_prefetches_nested_trees_and_symlinks() {
    let source = tempfile::tempdir().unwrap();
    let root = source.path();
    git(
        root,
        &["init", "--quiet", "--initial-branch=main", "."],
        b"",
    );
    git(root, &["config", "uploadpack.allowFilter", "true"], b"");
    std::fs::create_dir_all(root.join("dir/sub")).unwrap();
    std::fs::write(root.join("dir/sub/deep"), "deep\n").unwrap();
    std::fs::write(root.join("top"), "top\n").unwrap();
    std::os::unix::fs::symlink("dir/sub/deep", root.join("link")).unwrap();
    git(root, &["add", "."], b"");
    let gitlink = "1111111111111111111111111111111111111111";
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{gitlink},module"),
        ],
        b"",
    );
    git(
        root,
        &[
            "-c",
            "user.name=A",
            "-c",
            "user.email=a@example.com",
            "commit",
            "--quiet",
            "--no-gpg-sign",
            "-m",
            "nested",
        ],
        b"",
    );

    let scratch = tempfile::tempdir().unwrap();
    let inputs = girt::config::ConfigInputs::default().with_command(Some(
        girt::Config::parse(b"[protocol \"mem\"]\nallow = always\n").unwrap(),
    ));
    let outcome = girt::workflow::clone_with(
        &format!("mem::{}", root.display()),
        scratch.path().join("clone"),
        &girt::workflow::CloneOptions::default().with_filter(girt::fetch::ObjectFilter::BlobNone),
        &inputs,
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    let rev = |path: &str| {
        let id = git(root, &["rev-parse", &format!("HEAD:{path}")], b"");
        String::from_utf8(id).unwrap().trim().parse().unwrap()
    };
    let mut expected: Vec<girt::ObjectId> = ["dir/sub/deep", "top", "link"].map(rev).to_vec();
    expected.sort();
    let mut fetched = outcome.promised.unwrap().fetched;
    fetched.sort();
    assert_eq!(fetched, expected);
    let clone = scratch.path().join("clone");
    assert!(missing_objects(&clone).is_empty());
    assert_eq!(
        std::fs::read_link(clone.join("link")).unwrap(),
        std::path::Path::new("dir/sub/deep")
    );
    assert_eq!(
        std::fs::read(clone.join("dir/sub/deep")).unwrap(),
        b"deep\n"
    );
}

// Cancels from inside the download, when the service's first progress message arrives.
struct CancelOnMessage<'a>(&'a AtomicBool);

impl TransferCallbacks for CancelOnMessage<'_> {
    fn remote_message(&mut self, _message: &[u8]) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn transport(&self, _scheme: &[u8]) -> Option<Arc<dyn Transport>> {
        Some(Arc::new(GitService))
    }
}

// Cancels once every received object has been validated, before anything is installed.
struct CancelWhenValidated<'a>(&'a AtomicBool);

impl TransferCallbacks for CancelWhenValidated<'_> {
    fn validation_progress(&mut self, progress: girt::fetch::ValidationProgress) {
        self.0.store(progress.complete, Ordering::Relaxed);
    }

    fn transport(&self, _scheme: &[u8]) -> Option<Arc<dyn Transport>> {
        Some(Arc::new(GitService))
    }
}

fn is_cancelled(error: &TransferError) -> bool {
    matches!(error, TransferError::Fetch(error)
        if matches!(**error, FetchWorkflowError::Transfer(FetchError::Cancelled)))
}

fn is_deadline(error: &TransferError) -> bool {
    matches!(error, TransferError::Fetch(error)
        if matches!(**error, FetchWorkflowError::Transfer(FetchError::Deadline)))
}

#[test]
fn cancelled_fetch_never_connects() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let cancel = AtomicBool::new(true);

    // `Refusing` would fail with its own error if it were asked to connect.
    let error = girt::workflow::fetch_controlled(
        &repository,
        "origin",
        &FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"]),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut Registered(Some(Arc::new(Refusing))),
    )
    .unwrap_err();

    assert!(is_cancelled(&error), "{error:?}");
}

#[test]
fn expired_deadline_never_connects() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let cancel = AtomicBool::new(false);

    let error = girt::workflow::fetch_controlled(
        &repository,
        "origin",
        &FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"]),
        &Environment::default(),
        TransportControl::new(&cancel).with_deadline(Some(Instant::now())),
        &mut Registered(Some(Arc::new(Refusing))),
    )
    .unwrap_err();

    assert!(is_deadline(&error), "{error:?}");
}

#[rstest]
#[case::v0("0")]
#[case::v2("2")]
fn cancelled_listing_never_connects(#[case] version: &str) {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(
        &fixture,
        &[
            ("protocol.mem.allow", "always"),
            ("protocol.version", version),
        ],
    );
    let cancel = AtomicBool::new(true);

    let error = girt::workflow::remote_refs_controlled(
        &repository,
        "origin",
        FetchLimits::default(),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut Registered(Some(Arc::new(Refusing))),
    )
    .unwrap_err();

    assert!(is_cancelled(&error), "{error:?}");
}

/// The filter would make the remote a promisor, so this also checks that an unfinished fetch
/// leaves the configuration alone.
#[rstest]
#[case::v0_sha1("0", girt::ObjectFormat::Sha1)]
#[case::v2_sha1("2", girt::ObjectFormat::Sha1)]
#[case::v2_sha256("2", girt::ObjectFormat::Sha256)]
fn cancelling_a_download_changes_nothing(
    #[case] version: &str,
    #[case] format: girt::ObjectFormat,
) {
    let fixture = Fixture::new(format, true, 2);
    git(
        fixture.root.path(),
        &["config", "uploadpack.allowFilter", "true"],
        b"",
    );
    let directory = tempfile::tempdir().unwrap();
    git(
        directory.path(),
        &["init", "--quiet", &format!("--object-format={format}"), "."],
        b"",
    );
    let url = format!("mem::{}", fixture.root.path().display());
    git(directory.path(), &["remote", "add", "origin", &url], b"");
    git(
        directory.path(),
        &["config", "protocol.mem.allow", "always"],
        b"",
    );
    git(
        directory.path(),
        &["config", "protocol.version", version],
        b"",
    );
    let repository = Repository::open(directory.path()).unwrap();
    let config = std::fs::read(directory.path().join(".git/config")).unwrap();
    let cancel = AtomicBool::new(false);

    let error = girt::workflow::fetch_controlled(
        &repository,
        "origin",
        &FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"])
            .with_filter(girt::fetch::ObjectFilter::BlobNone),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut CancelOnMessage(&cancel),
    )
    .unwrap_err();

    assert!(is_cancelled(&error), "{error:?}");
    assert_eq!(refs(directory.path(), "refs"), "");
    assert_eq!(
        git(directory.path(), &["count-objects"], b""),
        b"0 objects, 0 kilobytes\n"
    );
    assert_eq!(
        std::fs::read(directory.path().join(".git/config")).unwrap(),
        config
    );
}

#[test]
fn cancelling_after_validation_installs_nothing() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let cancel = AtomicBool::new(false);

    let error = girt::workflow::fetch_controlled(
        &repository,
        "origin",
        &FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"]),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut CancelWhenValidated(&cancel),
    )
    .unwrap_err();

    assert!(is_cancelled(&error), "{error:?}");
    assert_eq!(refs(directory.path(), "refs"), "");
    assert_eq!(pack_files(directory.path()), 0);
}

/// The response is far larger than a pipe holds, so waiting for the service after giving up on it
/// would never return.
#[test]
fn wire_limit_stops_a_service_that_is_still_sending() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    add_incompressible_branch(fixture.root.path());
    let (directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);

    let error = girt::workflow::fetch(
        &repository,
        "origin",
        &FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"])
            .with_fetch_limits(FetchLimits::default().with_max_wire_bytes(100_000)),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap_err();

    assert!(
        matches!(&error, TransferError::Fetch(error)
            if matches!(**error, FetchWorkflowError::Transfer(FetchError::Limit("wire bytes")))),
        "{error:?}"
    );
    assert_eq!(refs(directory.path(), "refs"), "");
}

// Sends an invalid listing, then keeps writing until it is stopped.
#[cfg(unix)]
struct Babbling;

#[cfg(unix)]
impl Transport for Babbling {
    fn connect(&self, _request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        let child = Command::new("sh")
            .args(["-c", "printf 'not a packet'; exec yes"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(ConnectError::new)?;
        Ok(Box::new(ChildConnection::new(child)))
    }
}

/// The service never exits on its own, so waiting for it after the invalid listing would hang.
#[cfg(unix)]
#[test]
fn invalid_listing_stops_a_service_that_is_still_sending() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);

    let error = girt::workflow::remote_refs(
        &repository,
        "origin",
        &Environment::default(),
        &mut Registered(Some(Arc::new(Babbling))),
    )
    .unwrap_err();

    assert!(matches!(&error, TransferError::Fetch(_)), "{error:?}");
}

/// Update limits apply after installation, so the error reports the installed pack.
#[test]
fn update_limit_reports_the_installed_pack() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let limits = girt::fetch::FetchUpdateLimits::default()
        .with_verification(FetchLimits::default().with_max_known_objects(0));

    let error = girt::workflow::fetch(
        &repository,
        "origin",
        &FetchOptions::new(["refs/heads/*:refs/remotes/origin/*"]).with_update_limits(limits),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap_err();

    let TransferError::FetchFinish(error) = error else {
        panic!("expected a finishing failure, got {error:?}");
    };
    assert!(error.report.installed.is_some());
    assert_eq!(refs(directory.path(), "refs"), "");
}

// Fails its first connection and cancels during the next one.
struct FailsThenCancels {
    connected: AtomicBool,
    cancel: Arc<AtomicBool>,
}

impl Transport for FailsThenCancels {
    fn connect(&self, request: &ConnectRequest<'_>) -> Result<Box<dyn Connection>, ConnectError> {
        if !self.connected.swap(true, Ordering::Relaxed) {
            return Err(ConnectError::new("vault is sealed"));
        }
        self.cancel.store(true, Ordering::Relaxed);
        GitService.connect(request)
    }
}

/// An earlier remote's failure doesn't hide that the caller cancelled a later one.
#[test]
fn cancelling_a_later_promisor_remote_is_reported_as_cancelled() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let url = format!("mem::{}", fixture.root.path().display());
    let (_directory, repository) = local(
        &fixture,
        &[
            ("protocol.mem.allow", "always"),
            ("remote.origin.promisor", "true"),
            ("remote.second.url", &url),
            ("remote.second.promisor", "true"),
        ],
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let transport = FailsThenCancels {
        connected: AtomicBool::new(false),
        cancel: Arc::clone(&cancel),
    };

    let error = girt::workflow::fetch_promised_controlled(
        &repository,
        &[fixture.ordinary],
        FetchLimits::default(),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut Registered(Some(Arc::new(transport))),
    )
    .unwrap_err();

    assert!(is_cancelled(&error), "{error:?}");
}

#[test]
fn cancelled_promisor_fetches_never_connect() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (_directory, repository) = local(
        &fixture,
        &[
            ("protocol.mem.allow", "always"),
            ("remote.origin.promisor", "true"),
        ],
    );
    let wanted = [fixture.ordinary];
    let cancel = AtomicBool::new(true);

    let missing = girt::workflow::fetch_missing_controlled(
        &repository,
        "origin",
        &wanted,
        FetchLimits::default(),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut Registered(Some(Arc::new(Refusing))),
    )
    .unwrap_err();
    let promised = girt::workflow::fetch_promised_controlled(
        &repository,
        &wanted,
        FetchLimits::default(),
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut Registered(Some(Arc::new(Refusing))),
    )
    .unwrap_err();

    assert!(is_cancelled(&missing), "{missing:?}");
    assert!(is_cancelled(&promised), "{promised:?}");
}

#[test]
fn cancelling_a_clone_before_it_finishes_leaves_no_destination() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let scratch = tempfile::tempdir().unwrap();
    let inputs = girt::config::ConfigInputs::default().with_command(Some(
        girt::Config::parse(b"[protocol \"mem\"]\nallow = always\n").unwrap(),
    ));
    let url = format!("mem::{}", fixture.root.path().display());
    let destination = scratch.path().join("clone");
    let cancel = AtomicBool::new(false);

    let error = girt::workflow::clone_controlled(
        &url,
        &destination,
        &girt::workflow::CloneOptions::default(),
        &inputs,
        &Environment::default(),
        TransportControl::new(&cancel),
        &mut CancelWhenValidated(&cancel),
    )
    .unwrap_err();

    assert!(
        matches!(&error, girt::workflow::CloneError::Transfer(error) if is_cancelled(error)),
        "{error:?}"
    );
    assert!(!destination.exists());
}

// Adds a branch holding 1 MiB that neither zlib nor delta compression can shrink.
fn add_incompressible_branch(directory: &std::path::Path) {
    let mut state = 1_u32;
    let payload: Vec<u8> = std::iter::repeat_with(|| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    })
    .take(1 << 20)
    .collect();
    let line = |output: Vec<u8>| String::from_utf8(output).unwrap().trim().to_owned();

    let blob = line(git(directory, &["hash-object", "-w", "--stdin"], &payload));
    let entry = format!("100644 blob {blob}\tnoise\n");
    let tree = line(git(directory, &["mktree"], entry.as_bytes()));
    let commit = line(git(directory, &["commit-tree", &tree], b"noise\n"));
    git(directory, &["update-ref", "refs/heads/noise", &commit], b"");
}

fn pack_files(directory: &std::path::Path) -> usize {
    std::fs::read_dir(directory.join(".git/objects/pack"))
        .unwrap()
        .count()
}

/// Git's own fetch asks for the same prefixes for these refspecs when it isn't following tags.
#[test]
fn fetch_asks_for_the_same_prefixes_as_git() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let (directory, repository) = local(&fixture, &[("protocol.mem.allow", "always")]);
    let girt_trace = directory.path().join("girt-trace");
    let git_trace = directory.path().join("git-trace");
    let refspecs = [
        "+refs/heads/*:refs/remotes/origin/*",
        "refs/tags/p*:refs/tags/p*",
        "^refs/heads/wip/*",
    ];

    girt::workflow::fetch(
        &repository,
        "origin",
        &girt::workflow::FetchOptions::new(refspecs),
        &Environment::default(),
        &mut Registered(Some(Arc::new(TracedService(girt_trace.clone())))),
    )
    .unwrap();
    let status = Command::new("git")
        .current_dir(directory.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/nonexistent/girt-test-config")
        .env("GIT_TRACE_PACKET", &git_trace)
        .args(["fetch", "--quiet", "--no-tags"])
        .arg(fixture.root.path())
        .args(refspecs)
        .status()
        .unwrap();

    assert!(status.success());
    assert_eq!(
        requested_prefixes(&girt_trace),
        ["refs/heads/", "refs/tags/p"]
    );
    assert_eq!(
        requested_prefixes(&git_trace),
        requested_prefixes(&girt_trace)
    );
}

#[test]
fn clone_asks_only_for_head_branches_and_tags() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let scratch = tempfile::tempdir().unwrap();
    let inputs = girt::config::ConfigInputs::default().with_command(Some(
        girt::Config::parse(b"[protocol \"mem\"]\nallow = always\n").unwrap(),
    ));
    let trace = scratch.path().join("trace");

    girt::workflow::clone_with(
        &format!("mem::{}", fixture.root.path().display()),
        scratch.path().join("clone"),
        &girt::workflow::CloneOptions::default(),
        &inputs,
        &Environment::default(),
        &mut Registered(Some(Arc::new(TracedService(trace.clone())))),
    )
    .unwrap();

    assert_eq!(
        requested_prefixes(&trace),
        ["HEAD", "refs/heads/", "refs/tags/"]
    );
}

/// Like Git, a clone looks only at branches and tags, so a remote with nothing else is empty.
#[test]
fn clone_of_a_remote_with_only_pull_references_is_empty() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha1, true, 2);
    let source = fixture.root.path();
    git(source, &["update-ref", "refs/pull/1/head", "main"], b"");
    git(source, &["update-ref", "-d", "refs/heads/main"], b"");
    git(source, &["update-ref", "-d", "refs/tags/packed"], b"");
    let source_refs = refs(source, "refs");
    let scratch = tempfile::tempdir().unwrap();
    let inputs = girt::config::ConfigInputs::default().with_command(Some(
        girt::Config::parse(b"[protocol \"mem\"]\nallow = always\n").unwrap(),
    ));

    girt::workflow::clone_with(
        &format!("mem::{}", source.display()),
        scratch.path().join("girt"),
        &girt::workflow::CloneOptions::default(),
        &inputs,
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    let url = format!("file://{}", source.display());
    git(scratch.path(), &["clone", "--quiet", &url, "git"], b"");

    assert_eq!(source_refs.lines().count(), 1, "{source_refs}");
    let girt_clone = scratch.path().join("girt");
    let git_clone = scratch.path().join("git");
    assert_eq!(refs(&girt_clone, "refs"), refs(&git_clone, "refs"));
    assert_eq!(
        git(&girt_clone, &["symbolic-ref", "HEAD"], b""),
        git(&git_clone, &["symbolic-ref", "HEAD"], b"")
    );
}

/// A branch missing from a narrowed listing must mean it is gone, not that it wasn't asked for.
#[rstest]
#[case::v0_sha1("0", girt::ObjectFormat::Sha1)]
#[case::v2_sha1("2", girt::ObjectFormat::Sha1)]
#[case::v2_sha256("2", girt::ObjectFormat::Sha256)]
fn pruning_removes_the_same_refs_as_git(#[case] version: &str, #[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 2);
    let source = fixture.root.path();
    git(source, &["branch", "gone", "main"], b"");
    git(source, &["branch", "wip/kept", "main"], b"");
    git(source, &["update-ref", "refs/pull/1/head", "main"], b"");
    let scratch = tempfile::tempdir().unwrap();
    let source_path = source.to_str().unwrap();
    let clones = scratch.path();
    git(clones, &["clone", "--quiet", source_path, "git"], b"");
    git(clones, &["clone", "--quiet", source_path, "girt"], b"");
    let girt_clone = clones.join("girt");
    let url = format!("mem::{source_path}");
    git(&girt_clone, &["remote", "set-url", "origin", &url], b"");
    git(
        &girt_clone,
        &["config", "protocol.mem.allow", "always"],
        b"",
    );
    git(&girt_clone, &["config", "protocol.version", version], b"");
    git(source, &["branch", "-D", "gone", "wip/kept"], b"");
    let refspecs = ["+refs/heads/*:refs/remotes/origin/*", "^refs/heads/wip/*"];

    girt::workflow::fetch(
        &Repository::open(&girt_clone).unwrap(),
        "origin",
        &girt::workflow::FetchOptions::new(refspecs).with_prune(true),
        &Environment::default(),
        &mut Registered(Some(Arc::new(GitService))),
    )
    .unwrap();
    git(
        &clones.join("git"),
        &[
            "fetch",
            "--quiet",
            "--prune",
            "origin",
            refspecs[0],
            refspecs[1],
        ],
        b"",
    );

    assert_eq!(
        refs(&girt_clone, "refs/remotes/origin"),
        refs(&clones.join("git"), "refs/remotes/origin")
    );
    assert!(!refs(&girt_clone, "refs/remotes/origin").contains("origin/gone"));
}

// The distinct `ref-prefix` arguments the service received, sorted.
fn requested_prefixes(trace: &std::path::Path) -> Vec<String> {
    let trace = std::fs::read_to_string(trace).unwrap();
    let mut prefixes: Vec<String> = trace
        .lines()
        .filter_map(|line| line.split_once("upload-pack< ref-prefix "))
        .map(|(_, prefix)| prefix.to_owned())
        .collect();
    prefixes.sort();
    prefixes.dedup();
    prefixes
}
