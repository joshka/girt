//! Real Git over disposable loopback OpenSSH; Python 3, sshd, ssh-keygen and Git required.
#![cfg(all(feature = "ssh", any(target_os = "macos", target_os = "linux")))]
#[path = "support/pack_git.rs"]
mod pack_git;
#[path = "support/ssh_configuration.rs"]
mod ssh_configuration;
#[path = "support/ssh_diagnostics.rs"]
mod ssh_diagnostics;
#[path = "support/ssh_git.rs"]
mod ssh_git;
#[path = "support/ssh_openssh.rs"]
mod ssh_openssh;
#[path = "support/ssh_transfer_observers.rs"]
mod ssh_transfer_observers;
#[path = "support/stand_in.rs"]
mod stand_in;

use std::ffi::OsString;
use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use girt::fetch::{self, Advertisement, FetchError, FetchLimits, KnownHistory};
use girt::push::{self, ForcePolicy, PreparedPush, PushCommand, PushError, PushLimits, Status};
use girt::refs::RefName;
use girt::remote::{ProtocolEnvironment, Remote};
use girt::transport::ssh::{SshEnvironment, SshError, SshRemote};
use girt::transport::{RequestedProtocol, TransportControl};
use girt::{Config, ObjectId, PackCompression, PackLimits, ReadLimits, Repository};
use pack_git::{Fixture, git};
use rstest::rstest;
use ssh_git::Server;

impl Server {
    fn with_encrypted_key(repository: &std::path::Path, fault: &str) -> Self {
        Self::start(repository, fault, true)
    }
}

fn configured_remote(
    server: &Server,
    config_name: &str,
    askpass: Option<PathBuf>,
    agent_socket: Option<PathBuf>,
) -> SshRemote {
    let text = format!(
        "[remote \"r\"]\nurl = ssh://{}@127.0.0.1:{}{}\n",
        server.user, server.port, server.repository
    );
    let config = Config::parse(text.as_bytes()).unwrap();
    let destination = Remote::find(&config, b"r")
        .unwrap()
        .unwrap()
        .fetch_destination(&config, &ProtocolEnvironment::default())
        .unwrap();
    SshRemote::configured(
        &config,
        &destination,
        SshEnvironment::default()
            .with_default_executable("/usr/bin/ssh".into())
            .with_config_file(server.root.join(config_name))
            .with_default_user(server.user.clone())
            .with_askpass(askpass)
            .with_agent_socket(agent_socket),
    )
    .unwrap()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn discovery_reports_ssh_head_without_fetching_objects(#[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 8);
    let server = Server::new(fixture.root.path(), "none");
    let remote = server.remote("config");
    let cancel = AtomicBool::new(false);
    let result = runtime()
        .block_on(fetch::discover_ssh(
            &remote,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    assert!(matches!(result.head, fetch::RemoteHead::Symbolic { .. }));
    assert_eq!(result.object_format, format);
}
fn all(a: &Advertisement) -> Vec<ObjectId> {
    a.refs
        .iter()
        .filter(|r| r.kind == girt::fetch::AdvertisementKind::Tip)
        .map(|r| r.id)
        .collect()
}
fn destination() -> (tempfile::TempDir, Repository) {
    destination_for(girt::ObjectFormat::Sha1)
}
fn destination_for(format: girt::ObjectFormat) -> (tempfile::TempDir, Repository) {
    let root = tempfile::tempdir().unwrap();
    let format = format!("--object-format={format}");
    git(
        root.path(),
        &[
            "init",
            "--bare",
            &format,
            "--template=",
            "--initial-branch=main",
            ".",
        ],
        b"",
    );
    let repo = Repository::open(root.path()).unwrap();
    (root, repo)
}

#[test]
fn real_git_sha256_ssh_fetch_installs_objects() {
    let fixture = Fixture::new(girt::ObjectFormat::Sha256, true, 8);
    let server = Server::new(fixture.root.path(), "none");
    let remote = server.remote("config");
    let cancel = AtomicBool::new(false);
    let downloaded = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let received = downloaded
        .validate(&cancel, |_| ControlFlow::Continue(()))
        .unwrap();
    let (_root, destination) = destination_for(girt::ObjectFormat::Sha256);
    received
        .install(&destination, PackLimits::default(), &cancel)
        .unwrap();
    assert!(
        destination
            .objects_with(PackLimits::default())
            .unwrap()
            .read_with(fixture.delta, ReadLimits::default())
            .unwrap()
            .is_some()
    );
}

#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn ssh_depth_fetch_reports_boundary(#[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 8);
    let server = Server::new(fixture.root.path(), "none");
    let remote = server.remote("config");
    let cancel = AtomicBool::new(false);
    let downloaded = runtime()
        .block_on(fetch::receive_ssh_with_depth(
            &remote,
            all,
            None,
            NonZeroU32::new(1),
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let received = downloaded
        .validate(&cancel, |_| ControlFlow::Continue(()))
        .unwrap();
    assert!(!received.shallow_roots().is_empty());
}

#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn ssh_workflow_publishes_depth_and_tracking_ref(#[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 8);
    let server = Server::new(fixture.root.path(), "none");
    let remote = server.remote("config");
    let (_root, destination) = destination_for(format);
    let path = destination.git_dir().to_path_buf();
    let specs = girt::remote::Refspecs::parse(
        girt::remote::Direction::Fetch,
        ["refs/heads/main:refs/remotes/origin/main"],
    )
    .unwrap();
    let request = fetch::FetchRequest::prepare(
        destination,
        specs,
        Default::default(),
        girt::refs::Reflog::Preserve,
    )
    .unwrap()
    .with_depth(NonZeroU32::new(1).unwrap());
    let cancel = AtomicBool::new(false);
    let download = runtime()
        .block_on(request.receive_ssh(
            &remote,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let report = download
        .validate(&cancel, |_| ControlFlow::Continue(()))
        .unwrap()
        .finish(fetch::FetchUpdateLimits::default(), &cancel)
        .unwrap();
    let opened = Repository::open(path).unwrap();
    assert!(report.shallow_published);
    assert_eq!(
        opened.shallow_roots().iter().collect::<Vec<_>>(),
        vec![tip(&fixture.repo, "refs/heads/main")]
    );
    assert_eq!(
        tip(&opened, "refs/remotes/origin/main"),
        tip(&fixture.repo, "refs/heads/main")
    );
}

#[rstest]
#[case::truncated_sha1(girt::ObjectFormat::Sha1, "fetch-truncate")]
#[case::truncated_sha256(girt::ObjectFormat::Sha256, "fetch-truncate")]
#[case::corrupt_sha1(girt::ObjectFormat::Sha1, "fetch-corrupt-pack")]
#[case::corrupt_sha256(girt::ObjectFormat::Sha256, "fetch-corrupt-pack")]
fn ssh_bad_pack_never_reaches_publication(#[case] format: girt::ObjectFormat, #[case] fault: &str) {
    let fixture = Fixture::new(format, true, 8);
    let server = Server::new(fixture.root.path(), fault);
    let remote = server.remote("config");
    let (_root, destination) = destination_for(format);
    let path = destination.git_dir().to_path_buf();
    let specs = girt::remote::Refspecs::parse(
        girt::remote::Direction::Fetch,
        ["refs/heads/main:refs/remotes/origin/main"],
    )
    .unwrap();
    let request = fetch::FetchRequest::prepare(
        destination,
        specs,
        Default::default(),
        girt::refs::Reflog::Preserve,
    )
    .unwrap()
    .with_depth(NonZeroU32::new(1).unwrap());
    let cancel = AtomicBool::new(false);
    let failed = match runtime().block_on(request.receive_ssh(
        &remote,
        None,
        FetchLimits::default(),
        TransportControl::new(&cancel),
    )) {
        Ok(download) => download
            .validate(&cancel, |_| ControlFlow::Continue(()))
            .is_err(),
        Err(_) => true,
    };
    assert!(failed, "{fault} must fail before a ready publication phase");
    let opened = Repository::open(path).unwrap();
    assert!(opened.shallow_roots().is_empty());
    assert!(
        opened
            .references()
            .unwrap()
            .read(&RefName::new("refs/remotes/origin/main").unwrap())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        std::fs::read_dir(opened.object_dir().join("pack"))
            .unwrap()
            .count(),
        0
    );
}
fn tip(repo: &Repository, name: &str) -> ObjectId {
    repo.references()
        .unwrap()
        .resolve_with(&RefName::new(name).unwrap(), 8)
        .unwrap()
        .id
        .unwrap()
}
fn command(name: &str, expected: Option<ObjectId>, new: ObjectId) -> PushCommand {
    PushCommand::new(RefName::new(name).unwrap(), expected, new)
        .with_force(ForcePolicy::FastForwardOnly)
}
fn prepared(f: &Fixture, commands: Vec<PushCommand>, roots: &[ObjectId]) -> PreparedPush {
    let limits = PushLimits::default().with_compression(PackCompression::Delta(Default::default()));
    PreparedPush::new(
        &f.repo.objects_with(PackLimits::default()).unwrap(),
        commands,
        roots,
        limits,
        &AtomicBool::new(false),
    )
    .unwrap()
}
fn next(f: &Fixture) -> ObjectId {
    let old = tip(&f.repo, "refs/heads/main");
    let tree = git(f.root.path(), &["rev-parse", "main^{tree}"], b"");
    let id = git(
        f.root.path(),
        &[
            "commit-tree",
            std::str::from_utf8(&tree).unwrap().trim(),
            "-p",
            &old.to_string(),
        ],
        b"SSH next\n",
    );
    let id = std::str::from_utf8(&id)
        .unwrap()
        .trim()
        .parse::<ObjectId>()
        .unwrap();
    git(
        f.root.path(),
        &["update-ref", "refs/heads/main", &id.to_string()],
        b"",
    );
    id
}
fn verify(f: &Fixture, repo: &Repository) {
    let objects = repo.objects_with(PackLimits::default()).unwrap();
    for (id, kind, data) in &f.records {
        assert_eq!(
            objects
                .read_with(*id, ReadLimits::default())
                .unwrap()
                .unwrap()
                .data(),
            data
        );
        assert_eq!(
            git(
                repo.git_dir(),
                &["cat-file", kind.as_str(), &id.to_string()],
                b""
            ),
            *data
        );
    }
    assert!(
        objects
            .read_with(f.ordinary, ReadLimits::default())
            .unwrap()
            .is_some()
    );
    assert!(
        objects
            .read_with(f.delta, ReadLimits::default())
            .unwrap()
            .is_some()
    );
    assert!(f.index_path.exists());
}

#[test]
fn real_git_full_incremental_and_known_only_fetch() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 8);
    let server = Server::new(f.root.path(), "none");
    let remote = server.remote("config");
    let cancel = AtomicBool::new(false);
    let control = TransportControl::new(&cancel);
    let limits = FetchLimits::default();
    let rt = runtime();
    let received = rt
        .block_on(fetch::receive_ssh(&remote, all, None, limits, control))
        .unwrap();
    let received = rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            received.validate(&AtomicBool::new(false), |_| ControlFlow::Continue(()))
        })
        .await
        .unwrap()
        .unwrap()
    });
    let (_root, dest) = destination();
    let installed = received
        .install(&dest, girt::PackLimits::default(), &cancel)
        .unwrap();
    let index = dest
        .object_dir()
        .join(format!("pack/pack-{}.idx", installed.checksum.unwrap()));
    let report = git(
        dest.git_dir(),
        &["verify-pack", "-v", index.to_str().unwrap()],
        b"",
    );
    assert!(
        std::str::from_utf8(&report)
            .unwrap()
            .lines()
            .any(|line| line.split_whitespace().count() == 7)
    );
    verify(&f, &dest);
    assert!(
        received
            .advertisement()
            .refs
            .iter()
            .any(|r| r.kind == girt::fetch::AdvertisementKind::PeeledHint)
    );
    let known = KnownHistory::new(
        &dest.objects_with(PackLimits::default()).unwrap(),
        received.wants(),
        limits,
        &cancel,
    )
    .unwrap();
    let known = Arc::new(known);
    let retained = Arc::downgrade(&known);
    let noop = rt
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            Some(Arc::clone(&known)),
            limits,
            control,
        ))
        .unwrap();

    let new = next(&f);
    let incremental = rt
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            Some(Arc::clone(&known)),
            limits,
            control,
        ))
        .unwrap();
    // Both downloads keep the exact history alive after its initiating owner disappears.
    drop(known);
    assert!(retained.upgrade().is_some());
    let noop = rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            noop.validate(&AtomicBool::new(false), |_| ControlFlow::Continue(()))
        })
        .await
        .unwrap()
        .unwrap()
    });
    assert_eq!(noop.pack_bytes(), 0);
    assert!(retained.upgrade().is_some());
    let incremental = rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            incremental.validate(&AtomicBool::new(false), |_| ControlFlow::Continue(()))
        })
        .await
        .unwrap()
        .unwrap()
    });
    assert!(retained.upgrade().is_none());
    // Owning the negotiation snapshot never exempts installation from checking local dependencies.
    let (_missing_root, missing) = destination();
    assert!(matches!(
        noop.install(&missing, girt::PackLimits::default(), &cancel),
        Err(FetchError::Missing(_))
    ));
    assert!(matches!(
        incremental.install(&missing, girt::PackLimits::default(), &cancel),
        Err(FetchError::Missing(_))
    ));
    assert!(
        !missing
            .object_dir()
            .join("pack")
            .read_dir()
            .unwrap()
            .next()
            .is_some()
    );
    noop.install(&dest, girt::PackLimits::default(), &cancel)
        .unwrap();
    assert_eq!(incremental.object_count(), 1);
    incremental
        .install(&dest, girt::PackLimits::default(), &cancel)
        .unwrap();
    assert!(
        dest.objects_with(PackLimits::default())
            .unwrap()
            .read_with(new, ReadLimits::default())
            .unwrap()
            .is_some()
    );
}

#[test]
fn configured_destination_fetches_from_real_git_over_ssh() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 8);
    let server = Server::new(f.root.path(), "none");
    let remote = configured_remote(&server, "config", None, None);
    let cancel = AtomicBool::new(false);
    let received = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let received = received
        .validate(&cancel, |_| ControlFlow::Continue(()))
        .unwrap();
    assert!(
        received
            .advertisement()
            .refs
            .iter()
            .any(|r| r.name.as_bytes() == b"refs/heads/main")
    );
}

#[test]
fn configured_askpass_unlocks_encrypted_key() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 8);
    let server = Server::with_encrypted_key(f.root.path(), "none");
    let askpass = server.root.join("askpass");
    stand_in::shell(&askpass, "printf 'fixture-passphrase\\n'\n");
    let remote = configured_remote(&server, "encrypted_config", Some(askpass), None);
    let cancel = AtomicBool::new(false);
    let received = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap()
        .validate(&cancel, |_| ControlFlow::Continue(()))
        .unwrap();
    assert!(!received.wants().is_empty());
}

#[test]
fn configured_agent_uses_application_socket() {
    use std::process::{Command, Stdio};

    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 8);
    let server = Server::new(f.root.path(), "none");
    let socket = server.root.join("agent.sock");
    let mut command = Command::new("ssh-agent");
    command.args(["-D", "-a"]).arg(&socket);
    let _agent = ssh_git::fixture_process::Process::spawn(&mut command, false);
    let start = Instant::now();
    while !socket.exists() && start.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(socket.exists());
    let status = Command::new("ssh-add")
        .arg(server.root.join("client"))
        .env("SSH_AUTH_SOCK", &socket)
        .env("SSH_ASKPASS_REQUIRE", "never")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let remote = configured_remote(&server, "agent_config", None, Some(socket));
    let cancel = AtomicBool::new(false);
    let received = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap()
        .validate(&cancel, |_| ControlFlow::Continue(()))
        .unwrap();
    assert!(!received.wants().is_empty());
}

#[rstest]
#[case::cancelled(true, FetchLimits::default())]
#[case::decode_limit(false, FetchLimits::default().with_max_decode_bytes(0))]
fn failed_worker_validation_releases_negotiated_history(
    #[case] cancelled: bool,
    #[case] limits: FetchLimits,
) {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let cancel = AtomicBool::new(false);
    let known = Arc::new(
        KnownHistory::new(
            &f.repo.objects_with(PackLimits::default()).unwrap(),
            &[tip(&f.repo, "refs/heads/main")],
            limits,
            &cancel,
        )
        .unwrap(),
    );
    let retained = Arc::downgrade(&known);
    let new = next(&f);
    let server = Server::new(f.root.path(), "none");
    let remote = server.remote("config");
    let rt = runtime();
    let download = rt
        .block_on(fetch::receive_ssh(
            &remote,
            |_| vec![new],
            Some(Arc::clone(&known)),
            limits,
            TransportControl::new(&cancel),
        ))
        .unwrap();
    drop(known);
    assert!(retained.upgrade().is_some());
    let result = rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            download.validate(&AtomicBool::new(cancelled), |_| ControlFlow::Continue(()))
        })
        .await
        .unwrap()
    });
    assert!(result.is_err());
    assert!(retained.upgrade().is_none());
}

#[test]
fn discarding_download_releases_negotiated_history() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let cancel = AtomicBool::new(false);
    let limits = FetchLimits::default();
    let known = Arc::new(
        KnownHistory::new(
            &f.repo.objects_with(PackLimits::default()).unwrap(),
            &[tip(&f.repo, "refs/heads/main")],
            limits,
            &cancel,
        )
        .unwrap(),
    );
    let retained = Arc::downgrade(&known);
    let server = Server::new(f.root.path(), "none");
    let remote = server.remote("config");
    let download = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            Some(known),
            limits,
            TransportControl::new(&cancel),
        ))
        .unwrap();
    assert!(retained.upgrade().is_some());
    drop(download);
    assert!(retained.upgrade().is_none());
}

#[test]
fn real_git_delta_push_incremental_and_empty_commands() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 8);
    let (_root, dest) = destination();
    let server = Server::new(dest.git_dir(), "none");
    let remote = server.remote("config");
    let cancel = AtomicBool::new(false);
    let control = TransportControl::new(&cancel);
    let old = tip(&f.repo, "refs/heads/main");
    let tag = tip(&f.repo, "refs/tags/packed");
    let initial = {
        let input = prepared(
            &f,
            vec![
                command("refs/heads/main", None, old),
                command("refs/tags/packed", None, tag),
            ],
            &[],
        );
        input.with_progress()
    };
    let rt = runtime();
    assert!(
        rt.block_on(push::send_ssh(&remote, &initial, control))
            .unwrap()
            .all_succeeded()
    );
    assert_eq!(tip(&dest, "refs/heads/main"), old);
    assert_eq!(tip(&dest, "refs/tags/packed"), tag);
    verify(&f, &dest);
    let new = next(&f);
    let incremental = prepared(&f, vec![command("refs/heads/main", Some(old), new)], &[old]);
    assert_eq!(incremental.object_count(), 1);
    assert!(
        rt.block_on(push::send_ssh(&remote, &incremental, control))
            .unwrap()
            .all_succeeded()
    );
    assert_eq!(tip(&dest, "refs/heads/main"), new);
    let unchanged = prepared(&f, vec![command("refs/heads/main", Some(new), new)], &[new]);
    assert_eq!(unchanged.object_count(), 0);
    assert!(
        rt.block_on(push::send_ssh(&remote, &unchanged, control))
            .unwrap()
            .all_succeeded()
    );
    let noop = prepared(&f, vec![], &[]);
    assert!(
        rt.block_on(push::send_ssh(&remote, &noop, control))
            .unwrap()
            .all_succeeded()
    );
}

#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn ssh_pushes_arbitrary_ref_and_deletes_with_lease(#[case] format: girt::ObjectFormat) {
    let source = Fixture::new(format, true, 4);
    let (_root, dest) = destination_for(format);
    let server = Server::new(dest.git_dir(), "none");
    let remote = server.remote("config");
    let cancel = AtomicBool::new(false);
    let control = TransportControl::new(&cancel);
    let id = tip(&source.repo, "refs/heads/main");
    let objects = source.repo.objects_with(PackLimits::default()).unwrap();
    let initial = PreparedPush::new(
        &objects,
        vec![command("refs/for/main", None, id)],
        &[],
        PushLimits::default(),
        &cancel,
    )
    .unwrap();
    let rt = runtime();
    assert!(
        rt.block_on(push::send_ssh(&remote, &initial, control))
            .unwrap()
            .all_succeeded()
    );
    assert_eq!(tip(&dest, "refs/for/main"), id);

    let deletion = PreparedPush::new(
        &objects,
        vec![command("refs/for/main", Some(id), ObjectId::null(format))],
        &[],
        PushLimits::default(),
        &cancel,
    )
    .unwrap();
    assert_eq!(deletion.pack_bytes(), 0);
    assert!(
        rt.block_on(push::send_ssh(&remote, &deletion, control))
            .unwrap()
            .all_succeeded()
    );
    assert_eq!(
        dest.references()
            .unwrap()
            .read(&RefName::new("refs/for/main").unwrap())
            .unwrap(),
        None
    );
}

/// A safety limit for operations that should finish. It is long because the machine may be busy.
fn deadline(cancel: &AtomicBool) -> TransportControl<'_> {
    TransportControl::new(cancel).with_deadline(Some(Instant::now() + Duration::from_secs(60)))
}

#[rstest]
#[case::unknown("unknown")]
#[case::changed("changed")]
#[case::authentication("unauthorized")]
fn rejects_untrusted_hosts_and_failed_authentication(#[case] config: &str) {
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), "none");
    let cancel = AtomicBool::new(false);
    let remote = server.remote(config);
    let error = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            deadline(&cancel),
        ))
        .unwrap_err();
    assert!(
        matches!(error, FetchError::Ssh(SshError::Exit(Some(255)))),
        "{error:?}"
    );
    assert!(!format!("{error:?} {error}").contains(server.root.to_str().unwrap()));
    assert!(!server.root.join("requests").exists());
}

#[test]
fn trust_failure_is_not_sent_for_push() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), "none");
    let prepared = prepared(
        &f,
        vec![command(
            "refs/heads/main",
            None,
            tip(&f.repo, "refs/heads/main"),
        )],
        &[],
    );
    let cancel = AtomicBool::new(false);
    let error = runtime()
        .block_on(push::send_ssh(
            &server.remote("unknown"),
            &prepared,
            deadline(&cancel),
        ))
        .unwrap_err();
    assert!(matches!(
        error,
        PushError::NotSent(girt::push::PushFailure::Ssh(SshError::Exit(Some(255))))
    ));
}

#[rstest]
#[case::spaces("space path")]
#[case::quotes("quote ' double \"")]
#[case::shell("$(touch INJECTED); & `touch INJECTED` #")]
fn literal_repository_path_round_trips(#[case] path: &str) {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join(path);
    std::fs::create_dir(&repo).unwrap();
    git(
        &repo,
        &["init", "--bare", "--template=", "--object-format=sha1", "."],
        b"",
    );
    let server = Server::new(&repo, "none");
    let cancel = AtomicBool::new(false);
    let download = runtime()
        .block_on(fetch::receive_ssh(
            &server.remote("config"),
            all,
            None,
            FetchLimits::default(),
            deadline(&cancel),
        ))
        .unwrap();
    assert_eq!(
        download
            .validate(&cancel, |_| ControlFlow::Continue(()))
            .unwrap()
            .object_count(),
        0
    );
    assert!(!root.path().join("INJECTED").exists());
}

#[test]
fn git_rejection_is_a_report_and_preserves_mixed_outcomes() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let (_root, repo) = destination();
    let hook = repo.git_dir().join("hooks/update");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    stand_in::shell(&hook, "[ \"$1\" != refs/heads/rejected ]\n");
    let server = Server::new(repo.git_dir(), "none");
    let id = tip(&f.repo, "refs/heads/main");
    let prepared = prepared(
        &f,
        vec![
            command("refs/heads/main", None, id),
            command("refs/heads/rejected", None, id),
        ],
        &[],
    );
    let cancel = AtomicBool::new(false);
    let report = runtime()
        .block_on(push::send_ssh(
            &server.remote("config"),
            &prepared,
            deadline(&cancel),
        ))
        .unwrap();
    assert_eq!(report.refs[0].status, Some(Status::Ok));
    assert!(matches!(report.refs[1].status, Some(Status::Rejected(_))));
    assert_eq!(tip(&repo, "refs/heads/main"), id);
}

#[rstest]
#[case::diagnostics("diagnostics")]
#[case::normal("none")]
fn stderr_cannot_block_service_io(#[case] fault: &str) {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let server = Server::new(f.root.path(), fault);
    let cancel = AtomicBool::new(false);
    let remote = server.remote("config");
    let download = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            deadline(&cancel),
        ))
        .unwrap();
    assert!(
        download
            .validate(&cancel, |_| ControlFlow::Continue(()))
            .unwrap()
            .object_count()
            > 0
    );
}

#[test]
fn stalled_service_has_a_deadline() {
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), "before-advertisement");
    let cancel = AtomicBool::new(false);
    let error = runtime()
        .block_on(fetch::receive_ssh(
            &server.remote("config"),
            all,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel)
                .with_deadline(Some(Instant::now() + Duration::from_secs(2))),
        ))
        .unwrap_err();
    assert!(matches!(error, FetchError::Deadline), "{error:?}");
}

#[rstest]
#[case::response("after-report")]
#[case::exit("exit-stall")]
#[case::partial("partial-report")]
fn cancellation_preserves_acknowledged_statuses(#[case] fault: &str) {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), fault);
    let prepared = prepared(
        &f,
        vec![command(
            "refs/heads/main",
            None,
            tip(&f.repo, "refs/heads/main"),
        )],
        &[],
    );
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let end = Instant::now() + Duration::from_secs(60);
            while !server.root.join("report").exists() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            // Let the client consume the just-emitted status before requesting cancellation.
            std::thread::sleep(Duration::from_millis(100));
            cancel.store(true, Ordering::Relaxed);
        });
        let result = runtime().block_on(push::send_ssh(
            &server.remote("config"),
            &prepared,
            TransportControl::new(&cancel),
        ));
        let PushError::Uncertain { cause, report } = result.unwrap_err() else {
            panic!("push must be uncertain")
        };
        assert!(
            matches!(cause, girt::push::PushFailure::Cancelled),
            "{cause:?}"
        );
        assert_eq!(report.unpack, Some(Status::Ok));
        assert_eq!(report.refs[0].status, Some(Status::Ok));
    });
}

#[test]
fn nonzero_service_exit_retains_complete_report() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), "exit-failure");
    let prepared = prepared(
        &f,
        vec![command(
            "refs/heads/main",
            None,
            tip(&f.repo, "refs/heads/main"),
        )],
        &[],
    );
    let cancel = AtomicBool::new(false);
    let error = runtime()
        .block_on(push::send_ssh(
            &server.remote("config"),
            &prepared,
            deadline(&cancel),
        ))
        .unwrap_err();
    let PushError::Uncertain { cause, report } = error else {
        panic!("push must be uncertain")
    };
    assert!(matches!(
        cause,
        girt::push::PushFailure::Ssh(SshError::Exit(Some(42)))
    ));
    assert!(report.all_succeeded());
}

#[test]
fn stalled_ssh_handshake_expires_without_using_an_account() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let cancel = AtomicBool::new(false);
    let remote = girt::transport::ssh::SshRemote::new(
        "127.0.0.1",
        "fixture",
        port,
        "repo",
        std::path::Path::new("/usr/bin/ssh"),
        std::path::Path::new("/dev/null"),
    )
    .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"SSH-2.0-girt-stall-fixture\r\n").unwrap();
            let mut bytes = [0; 4096];
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            while std::io::Read::read(&mut stream, &mut bytes).unwrap_or(0) != 0 {}
        });
        let error = runtime()
            .block_on(fetch::receive_ssh(
                &remote,
                all,
                None,
                FetchLimits::default(),
                TransportControl::new(&cancel)
                    .with_deadline(Some(Instant::now() + Duration::from_millis(300))),
            ))
            .unwrap_err();
        assert!(matches!(error, FetchError::Deadline));
    });
}

#[test]
fn blocked_upload_expires_with_unknown_outcome() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--bare", "--template=", "."], b"");
    let repo = Repository::open(root.path()).unwrap();
    let mut state = 17_u64;
    let bytes: Vec<_> = (0..4_000_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    let id = repo.loose_objects().write_blob(&bytes).unwrap();
    let cancel = AtomicBool::new(false);
    let prepared = PreparedPush::new(
        &repo.objects_with(PackLimits::default()).unwrap(),
        vec![command("refs/tags/large", None, id)],
        &[],
        PushLimits::default(),
        &cancel,
    )
    .unwrap();
    let server = Server::new(root.path(), "blocked-upload");
    let error = runtime()
        .block_on(push::send_ssh(
            &server.remote("config"),
            &prepared,
            TransportControl::new(&cancel)
                .with_deadline(Some(Instant::now() + Duration::from_secs(2))),
        ))
        .unwrap_err();
    let PushError::Uncertain { cause, report } = error else {
        panic!("push must be uncertain")
    };
    assert!(matches!(cause, girt::push::PushFailure::Deadline));
    assert_eq!(report.refs[0].status, None);
}

#[test]
fn caller_config_cannot_disable_host_verification_or_batch_mode() {
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), "none");
    let path = server.root.join("unknown");
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        path,
        format!("StrictHostKeyChecking no\nBatchMode no\nUpdateHostKeys yes\n{config}"),
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let error = runtime()
        .block_on(fetch::receive_ssh(
            &server.remote("unknown"),
            all,
            None,
            FetchLimits::default(),
            deadline(&cancel),
        ))
        .unwrap_err();
    assert!(matches!(error, FetchError::Ssh(SshError::Exit(Some(255)))));
    assert_eq!(std::fs::read(server.root.join("empty_hosts")).unwrap(), b"");
}

#[test]
fn malformed_advertisement_is_rejected() {
    let (_root, repo) = destination();
    let server = Server::new(repo.git_dir(), "malformed");
    let cancel = AtomicBool::new(false);
    let error = runtime()
        .block_on(fetch::receive_ssh(
            &server.remote("config"),
            all,
            None,
            FetchLimits::default(),
            deadline(&cancel),
        ))
        .unwrap_err();
    assert!(matches!(error, FetchError::Ssh(SshError::Protocol(_))));
}

#[rstest]
#[case::advertisement(FetchLimits::default().with_max_advertisement_bytes(4))]
#[case::body(FetchLimits::default().with_max_wire_bytes(1024))]
fn download_respects_wire_budgets(#[case] limits: FetchLimits) {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 4);
    let server = Server::new(f.root.path(), "none");
    let cancel = AtomicBool::new(false);
    let error = runtime()
        .block_on(fetch::receive_ssh(
            &server.remote("config"),
            all,
            None,
            limits,
            deadline(&cancel),
        ))
        .unwrap_err();
    assert!(
        matches!(error, FetchError::Ssh(SshError::Limit)),
        "{error:?}"
    );
}

#[test]
fn cancellation_after_real_git_ref_commit_is_uncertain() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let (_root, repo) = destination();
    let hook = repo.git_dir().join("hooks/post-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    stand_in::shell(&hook, "touch committed\nsleep 10\n");
    let server = Server::new(repo.git_dir(), "none");
    let id = tip(&f.repo, "refs/heads/main");
    let prepared = prepared(&f, vec![command("refs/heads/main", None, id)], &[]);
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let end = Instant::now() + Duration::from_secs(60);
            while !repo.git_dir().join("committed").exists() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        let result = runtime().block_on(push::send_ssh(
            &server.remote("config"),
            &prepared,
            TransportControl::new(&cancel),
        ));
        assert!(
            matches!(
                result,
                Err(PushError::Uncertain {
                    cause: girt::push::PushFailure::Cancelled,
                    ..
                })
            ),
            "{result:?}"
        );
    });
    assert!(repo.git_dir().join("committed").exists());
    assert_eq!(tip(&repo, "refs/heads/main"), id);
}

#[test]
fn orchestration_installs_and_publishes_on_owned_worker() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 4);
    let server = Server::new(f.root.path(), "none");
    let remote = server.remote("config");
    let (_root, dest) = destination();
    let destination_path = dest.git_dir().to_path_buf();
    let specs = girt::remote::Refspecs::parse(
        girt::remote::Direction::Fetch,
        [
            "refs/heads/*:refs/remotes/origin/*",
            "refs/tags/*:refs/tags/*",
        ],
    )
    .unwrap();
    let request = fetch::FetchRequest::prepare(
        dest,
        specs,
        Default::default(),
        girt::refs::Reflog::Preserve,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let rt = runtime();
    let download = rt
        .block_on(request.receive_ssh(
            &remote,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let report = rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            download
                .validate(&AtomicBool::new(false), |_| ControlFlow::Continue(()))
                .unwrap()
                .finish(fetch::FetchUpdateLimits::default(), &AtomicBool::new(false))
                .unwrap()
        })
        .await
        .unwrap()
    });
    let destination = Repository::open(destination_path).unwrap();
    assert_eq!(report.references.len(), 2);
    assert!(report.installed.is_some());
    assert_eq!(
        tip(&destination, "refs/remotes/origin/main"),
        tip(&f.repo, "refs/heads/main")
    );
    assert_eq!(
        tip(&destination, "refs/tags/packed"),
        tip(&f.repo, "refs/tags/packed")
    );
    git(
        destination.git_dir(),
        &["fsck", "--full", "--no-reflogs"],
        b"",
    );
}

#[test]
fn orchestration_rejects_malformed_transfer_without_installation() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let server = Server::new(f.root.path(), "malformed");
    let (_root, dest) = destination();
    let path = dest.git_dir().to_path_buf();
    let specs = girt::remote::Refspecs::parse(
        girt::remote::Direction::Fetch,
        ["refs/heads/*:refs/remotes/origin/*"],
    )
    .unwrap();
    let request = fetch::FetchRequest::prepare(
        dest,
        specs,
        Default::default(),
        girt::refs::Reflog::Preserve,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let result = runtime().block_on(request.receive_ssh(
        &server.remote("config"),
        None,
        FetchLimits::default(),
        deadline(&cancel),
    ));
    assert!(matches!(
        result,
        Err(fetch::FetchWorkflowError::Transfer(_))
    ));
    let repo = Repository::open(path).unwrap();
    assert!(repo.references().unwrap().list().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(repo.object_dir().join("pack"))
            .unwrap()
            .count(),
        0
    );
}

#[rstest]
fn clone_download_finishes_on_owned_worker_without_checkout(
    #[values(girt::ObjectFormat::Sha1, girt::ObjectFormat::Sha256)] format: girt::ObjectFormat,
) {
    let f = Fixture::new(format, true, 4);
    let server = Server::new(f.root.path(), "none");
    let remote = server.remote("config");
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("clone");
    let request = girt::clone::CloneRequest::prepare_tracking(
        &path,
        girt::InitKind::Worktree,
        b"ssh://fixture/repository",
        girt::clone::BranchSelection::Default,
        girt::refs::Reflog::Preserve,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let rt = runtime();
    let download = rt
        .block_on(request.receive_ssh(
            &remote,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    assert!(!path.exists());
    let report = rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            download
                .validate(&AtomicBool::new(false), |_| ControlFlow::Continue(()))
                .unwrap()
                .finish(fetch::FetchUpdateLimits::default(), &AtomicBool::new(false))
                .unwrap()
        })
        .await
        .unwrap()
    });
    let repo = report.repository.unwrap();
    assert_eq!(repo.object_format(), format);
    assert_eq!(
        git(repo.git_dir(), &["rev-parse", "--show-object-format"], b""),
        format!("{format}\n").as_bytes()
    );
    assert_eq!(
        tip(&repo, "refs/heads/main"),
        tip(&f.repo, "refs/heads/main")
    );
    assert_eq!(
        tip(&repo, "refs/tags/packed"),
        tip(&f.repo, "refs/tags/packed")
    );
    assert!(
        girt::remote::Remote::find(repo.config(), b"origin")
            .unwrap()
            .is_some()
    );
    assert!(!repo.git_dir().join("index").exists());
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
    git(repo.git_dir(), &["fsck", "--strict", "--full"], b"");
}

#[test]
fn clone_validation_cancellation_leaves_destination_absent() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 4);
    let server = Server::new(f.root.path(), "none");
    let remote = server.remote("config");
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("clone");
    let request = girt::clone::CloneRequest::prepare_tracking(
        &path,
        girt::InitKind::Bare,
        b"ssh://fixture/repository",
        girt::clone::BranchSelection::Default,
        girt::refs::Reflog::Preserve,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let download = runtime()
        .block_on(request.receive_ssh(
            &remote,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let result = download.validate(&AtomicBool::new(true), |_| ControlFlow::Continue(()));
    assert!(matches!(
        result,
        Err(girt::clone::CloneTransferError::Transfer(
            FetchError::Cancelled
        ))
    ));
    assert!(!path.exists());
}

#[test]
fn clone_malformed_transfer_leaves_destination_absent() {
    let f = Fixture::new(girt::ObjectFormat::Sha1, false, 2);
    let server = Server::new(f.root.path(), "malformed");
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("clone");
    let request = girt::clone::CloneRequest::prepare_tracking(
        &path,
        girt::InitKind::Bare,
        b"ssh://fixture/repository",
        girt::clone::BranchSelection::Default,
        girt::refs::Reflog::Preserve,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let result = runtime().block_on(request.receive_ssh(
        &server.remote("config"),
        FetchLimits::default(),
        deadline(&cancel),
    ));
    assert!(matches!(
        result,
        Err(girt::clone::CloneTransferError::Transfer(_))
    ));
    assert!(!path.exists());
}

#[test]
fn python_cleanup_regressions() {
    let mut command = std::process::Command::new("python3");
    command.arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/ssh/test_cleanup.py"
    ));
    let mut process = ssh_git::fixture_process::Process::spawn(&mut command, true);
    process.complete(std::time::Duration::from_secs(60));
}

fn validated(downloaded: fetch::DownloadedFetch) -> fetch::ReceivedFetch {
    downloaded
        .validate(&AtomicBool::new(false), |_| ControlFlow::Continue(()))
        .unwrap()
}

#[rstest]
#[case::v2_sha1(
    girt::ObjectFormat::Sha1,
    RequestedProtocol::V2,
    "none",
    fetch::ProtocolVersion::V2
)]
#[case::v2_sha256(
    girt::ObjectFormat::Sha256,
    RequestedProtocol::V2,
    "none",
    fetch::ProtocolVersion::V2
)]
#[case::v1(
    girt::ObjectFormat::Sha1,
    RequestedProtocol::V1,
    "none",
    fetch::ProtocolVersion::V1
)]
#[case::v0(
    girt::ObjectFormat::Sha1,
    RequestedProtocol::V0,
    "none",
    fetch::ProtocolVersion::V0
)]
#[case::v2_falls_back(
    girt::ObjectFormat::Sha256,
    RequestedProtocol::V2,
    "strip-protocol",
    fetch::ProtocolVersion::V0
)]
fn ssh_requested_protocol_discovers_and_fetches_incrementally(
    #[case] format: girt::ObjectFormat,
    #[case] requested: RequestedProtocol,
    #[case] fault: &str,
    #[case] expected: fetch::ProtocolVersion,
) {
    let f = Fixture::new(format, true, 8);
    let server = Server::new(f.root.path(), fault);
    let remote = server.remote("config").with_protocol(requested);
    let cancel = AtomicBool::new(false);
    let control = TransportControl::new(&cancel);
    let limits = FetchLimits::default();
    let rt = runtime();
    let discovered = rt
        .block_on(fetch::discover_ssh(&remote, limits, control))
        .unwrap();
    assert_eq!(discovered.version, expected);
    assert_eq!(discovered.object_format, format);
    assert!(matches!(
        discovered.head,
        fetch::RemoteHead::Symbolic { .. }
    ));

    let received = validated(
        rt.block_on(fetch::receive_ssh(&remote, all, None, limits, control))
            .unwrap(),
    );
    assert!(
        received
            .advertisement()
            .refs
            .iter()
            .any(|r| r.kind == girt::fetch::AdvertisementKind::PeeledHint)
    );
    let (_root, dest) = destination_for(format);
    received
        .install(&dest, PackLimits::default(), &cancel)
        .unwrap();
    verify(&f, &dest);

    let known = Arc::new(
        KnownHistory::new(
            &dest.objects_with(PackLimits::default()).unwrap(),
            received.wants(),
            limits,
            &cancel,
        )
        .unwrap(),
    );
    // A known-only selection ends the session without a fetch command.
    let noop = validated(
        rt.block_on(fetch::receive_ssh(
            &remote,
            all,
            Some(Arc::clone(&known)),
            limits,
            control,
        ))
        .unwrap(),
    );
    assert_eq!(noop.pack_bytes(), 0);
    let new = next(&f);
    let incremental = validated(
        rt.block_on(fetch::receive_ssh(
            &remote,
            all,
            Some(known),
            limits,
            control,
        ))
        .unwrap(),
    );
    assert_eq!(incremental.object_count(), 1);
    incremental
        .install(&dest, PackLimits::default(), &cancel)
        .unwrap();
    assert!(
        dest.objects_with(PackLimits::default())
            .unwrap()
            .read_with(new, ReadLimits::default())
            .unwrap()
            .is_some()
    );
    git(dest.git_dir(), &["fsck", "--full"], b"");
}

#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn v2_ssh_depth_fetch_reports_boundary_and_live_progress(#[case] format: girt::ObjectFormat) {
    let fixture = Fixture::new(format, true, 8);
    let server = Server::new(fixture.root.path(), "none");
    let remote = server.remote("config").with_protocol(RequestedProtocol::V2);
    let cancel = AtomicBool::new(false);
    let mut notices = Vec::new();
    let downloaded = runtime()
        .block_on(fetch::receive_ssh_with_progress(
            &remote,
            all,
            None,
            fetch::FetchOptions::default().with_depth(NonZeroU32::new(1)),
            TransportControl::new(&cancel),
            |_| {},
            |bytes| notices.push(bytes.to_vec()),
        ))
        .unwrap();
    let mut replay = Vec::new();
    let received = downloaded
        .validate(&cancel, |bytes| {
            replay.push(bytes.to_vec());
            ControlFlow::Continue(())
        })
        .unwrap();
    assert!(!received.shallow_roots().is_empty());
    assert!(!notices.is_empty(), "v2 progress is delivered live");
    assert_eq!(notices, replay);
}

#[rstest]
#[case::v0(RequestedProtocol::V0)]
#[case::v1(RequestedProtocol::V1)]
fn unsolicited_v2_answer_is_rejected_before_any_command(#[case] requested: RequestedProtocol) {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 8);
    let server = Server::new(f.root.path(), "force-v2");
    let remote = server.remote("config").with_protocol(requested);
    let cancel = AtomicBool::new(false);
    let control = TransportControl::new(&cancel);
    let rt = runtime();
    let discovered = rt.block_on(fetch::discover_ssh(
        &remote,
        FetchLimits::default(),
        control,
    ));
    assert!(matches!(
        discovered,
        Err(FetchError::Unsupported("protocol version"))
    ));
    let received = rt.block_on(fetch::receive_ssh(
        &remote,
        all,
        None,
        FetchLimits::default(),
        control,
    ));
    assert!(matches!(
        received,
        Err(FetchError::Unsupported("protocol version"))
    ));
    let trace = std::fs::read_to_string(server.root.join("trace")).unwrap();
    assert!(trace.contains("version 2"));
    assert!(!trace.contains("command="), "no v2 command was sent");
}

#[rstest]
#[case::default_is_v2(None, "version=2", 20)]
#[case::v0(Some("0"), "", 100)]
fn repository_workflow_fetches_with_protocol_version(
    #[case] version: Option<&str>,
    #[case] sent: &str,
    #[case] max_refs: usize,
) {
    let f = Fixture::new(girt::ObjectFormat::Sha1, true, 8);
    for number in 0..40 {
        let name = format!("refs/pull/{number}/head");
        git(
            f.root.path(),
            &["update-ref", &name, "refs/heads/main"],
            b"",
        );
    }
    let server = Server::new(f.root.path(), "none");
    let root = tempfile::tempdir().unwrap();
    git(
        root.path(),
        &[
            "init",
            "--bare",
            "--template=",
            "--initial-branch=main",
            ".",
        ],
        b"",
    );
    let url = format!(
        "ssh://{}@127.0.0.1:{}{}",
        server.user, server.port, server.repository
    );
    git(root.path(), &["remote", "add", "origin", &url], b"");
    if let Some(version) = version {
        git(root.path(), &["config", "protocol.version", version], b"");
    }
    let repo = Repository::open(root.path()).unwrap();
    let config = server.root.join("config");
    let environment: girt::workflow::Environment = [
        (OsString::from("PATH"), std::env::var_os("PATH").unwrap()),
        (
            OsString::from("GIT_SSH_COMMAND"),
            OsString::from(format!("ssh -F {}", config.display())),
        ),
    ]
    .into_iter()
    .collect();
    let mut callbacks = girt::workflow::NoCallbacks;
    let head = girt::workflow::remote_head(&repo, "origin", &environment, &mut callbacks).unwrap();
    assert!(matches!(head, fetch::RemoteHead::Symbolic { .. }));
    // A v2 server is asked only for `main`, so the listing fits although the remote has more.
    girt::workflow::fetch(
        &repo,
        "origin",
        &girt::workflow::FetchOptions::new(["refs/heads/main:refs/remotes/origin/main"])
            .with_fetch_limits(FetchLimits::default().with_max_refs(max_refs)),
        &environment,
        &mut callbacks,
    )
    .unwrap();
    assert_eq!(
        tip(&repo, "refs/remotes/origin/main"),
        tip(&f.repo, "refs/heads/main")
    );

    let inputs = girt::config::ConfigInputs::default().with_command(Some(repo.config().clone()));
    let cloned = girt::workflow::clone_with(
        &url,
        root.path().join("configured-clone"),
        &Default::default(),
        &inputs,
        &environment,
        &mut callbacks,
    )
    .unwrap();
    assert!(cloned.checkout.unwrap().index_published);
    // Discovery, fetch and clone each start one upload-pack session.
    let protocols = std::fs::read_to_string(server.root.join("protocols")).unwrap();
    assert_eq!(protocols, format!("{sent}\n{sent}\n{sent}\n"));
    git(repo.git_dir(), &["fsck", "--full"], b"");
}

/// Compare clients through the same independently generated SSH server and Git service.
#[rstest]
#[case::sha1(girt::ObjectFormat::Sha1)]
#[case::sha256(girt::ObjectFormat::Sha256)]
fn protocol_v2_fetch_agrees_with_git_client(#[case] format: girt::ObjectFormat) {
    let source = Fixture::new(format, true, 4);
    let server = Server::new(source.root.path(), "none");
    let (_oracle_root, oracle) = destination_for(format);
    let url = format!(
        "ssh://{}@127.0.0.1:{}{}",
        server.user, server.port, server.repository
    );
    let mut command = std::process::Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let ssh = format!("/usr/bin/ssh -F '{}'", server.root.join("config").display());
    let observed = command
        .current_dir(oracle.git_dir())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", oracle.git_dir().join("absent-config"))
        .env("GIT_SSH_COMMAND", ssh)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "protocol.version=2",
            "fetch",
            "--no-tags",
            &url,
            "refs/heads/main:refs/heads/main",
        ])
        .output()
        .unwrap();
    assert!(
        observed.status.success(),
        "Git SSH: {}",
        String::from_utf8_lossy(&observed.stderr)
    );
    let remote = server.remote("config").with_protocol(RequestedProtocol::V2);
    let cancel = AtomicBool::new(false);
    let received = runtime()
        .block_on(fetch::receive_ssh(
            &remote,
            all,
            None,
            FetchLimits::default(),
            TransportControl::new(&cancel),
        ))
        .unwrap();
    let received = validated(received);
    let (_root, destination) = destination_for(format);
    received
        .install(&destination, PackLimits::default(), &cancel)
        .unwrap();
    let wanted = tip(&source.repo, "refs/heads/main");
    let oracle_object = oracle.objects().unwrap().read(wanted).unwrap().unwrap();
    let actual_object = destination
        .objects()
        .unwrap()
        .read(wanted)
        .unwrap()
        .unwrap();
    assert_eq!(oracle_object.data(), actual_object.data());
    git(destination.git_dir(), &["fsck", "--full"], b"");
}
