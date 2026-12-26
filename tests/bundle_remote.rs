//! Clones and fetches whose URL is a bundle file, compared with Git's.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use girt::Repository;
use girt::config::ConfigInputs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use girt::config::{ConfigFile, ConfigScope};
use girt::workflow::{
    self, CloneError, CloneOptions, Environment, FetchOptions, NoCallbacks, TransferError,
};
use rstest::rstest;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[rstest]
#[case::suffixed("all.bundle")]
#[case::without_the_suffix("all")]
#[case::another_name("export")]
fn a_clone_matches_git(#[values("sha1", "sha256")] format: &str, #[case] url: &str) {
    let fixture = Fixture::new(format);
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../all.bundle", "--all"],
    );
    fs::copy(fixture.path("all.bundle"), fixture.path("export")).unwrap();

    fixture.clone(url, "ours").unwrap();
    fixture.git(".", &["clone", "-q", url, "theirs"]);

    assert_eq!(fixture.refs("ours"), fixture.refs("theirs"));
    assert_eq!(
        fixture.git("ours", &["status", "--porcelain", "--branch"]),
        "## main...origin/main\n"
    );
    let origin = |clone: &str| fixture.git(clone, &["config", "remote.origin.url"]);
    assert_eq!(origin("ours"), origin("theirs"));
    fixture.git("ours", &["fsck", "--strict"]);
}

/// Every branch is at `HEAD`'s commit unless the case says otherwise.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[rstest]
#[case::last_listed("HEAD zed alpha trunk", None)]
#[case::last_listed_after_head("trunk alpha zed HEAD", None)]
#[case::master("master trunk HEAD", None)]
#[case::configured("alpha trunk zed HEAD", Some("alpha"))]
#[case::configured_branch_is_absent("alpha trunk HEAD", Some("zed"))]
#[case::configured_branch_is_elsewhere("main alpha topic HEAD", Some("topic"))]
#[case::no_branch("HEAD", None)]
#[case::no_branch_at_head("topic HEAD", None)]
fn a_clone_starts_on_the_branch_git_picks(#[case] refs: &str, #[case] default: Option<&str>) {
    let fixture = Fixture::new("sha1");
    for name in ["alpha", "master", "trunk", "zed"] {
        fixture.git("source", &["branch", name]);
    }
    let mut create = vec!["bundle", "create", "-q", "../some.bundle"];
    create.extend(refs.split(' '));
    fixture.git("source", &create);
    let config = default.map_or(String::new(), |name| {
        format!("[init]\n\tdefaultBranch = {name}\n")
    });
    let config_path = fixture.path("config");
    fs::write(&config_path, config).unwrap();

    let file = ConfigFile::new(config_path.clone(), ConfigScope::Global);
    let inputs = ConfigInputs::default().with_files(vec![file]);
    workflow::clone_with(
        "some.bundle",
        fixture.path("ours"),
        &CloneOptions::default(),
        &inputs,
        &fixture.environment(),
        &mut NoCallbacks,
    )
    .unwrap();
    let include = format!("include.path={}", config_path.display());
    fixture.git(
        ".",
        &["-c", &include, "clone", "-q", "some.bundle", "theirs"],
    );

    let head = |clone: &str| fs::read(fixture.path(clone).join(".git/HEAD")).unwrap();
    assert_eq!(head("ours"), head("theirs"));
    assert_eq!(fixture.refs("ours"), fixture.refs("theirs"));
}

/// The bundle has only the newest commit, so the fetch needs the rest from the clone.
#[rstest]
#[case::configured(&["+refs/heads/*:refs/remotes/usb/*"])]
#[case::tag(&["+refs/tags/new:refs/tags/new"])]
fn a_fetch_from_an_incremental_bundle_matches_git(
    #[values("sha1", "sha256")] format: &str,
    #[case] refspecs: &[&str],
) {
    let fixture = Fixture::new(format);
    fixture.clones_with_remote("since.bundle");
    fixture.commit("three");
    fixture.git("source", &["tag", "-a", "-m", "new", "new"]);
    fixture.git(
        "source",
        &[
            "bundle",
            "create",
            "-q",
            "../since.bundle",
            "main~1..main",
            "new",
        ],
    );

    let listed = workflow::remote_refs(
        &fixture.repository("ours"),
        "usb",
        &fixture.environment(),
        &mut NoCallbacks,
    )
    .unwrap();
    fixture.fetch(refspecs).unwrap();
    fixture.git("theirs", &[&["fetch", "-q", "usb"], refspecs].concat());

    let names: Vec<_> = listed
        .advertisement
        .refs
        .iter()
        .map(|r| r.name.as_bytes())
        .collect();
    assert_eq!(names, [&b"refs/heads/main"[..], b"refs/tags/new"]);
    assert_eq!(fixture.refs("ours"), fixture.refs("theirs"));
    fixture.git("ours", &["fsck", "--strict"]);
}

#[test]
fn a_fetch_without_the_prerequisites_changes_nothing() {
    let fixture = Fixture::new("sha1");
    fixture.clones_with_remote("since.bundle");
    fixture.commit("three");
    fixture.commit("four");
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../since.bundle", "main~1..main"],
    );
    let before = fixture.refs("ours");

    let error = fixture
        .fetch(&["+refs/heads/*:refs/remotes/usb/*"])
        .unwrap_err();

    assert!(
        matches!(&error, TransferError::Bundle(source) if matches!(**source, girt::bundle::Error::MissingPrerequisite(_))),
        "{error:?}"
    );
    assert_eq!(fixture.refs("ours"), before);
}

#[test]
fn an_incremental_bundle_is_not_cloned() {
    let fixture = Fixture::new("sha1");
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../since.bundle", "main~1..main"],
    );

    let error = fixture.clone("since.bundle", "ours").unwrap_err();

    assert!(
        matches!(&error, CloneError::Transfer(TransferError::Bundle(_))),
        "{error:?}"
    );
    assert!(!fixture.path("ours").exists());
}

#[test]
fn a_repository_is_preferred_to_a_bundle_beside_it() {
    let fixture = Fixture::new("sha1");
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../source.bundle", "--all"],
    );
    fixture.commit("three");

    fixture.clone("source", "ours").unwrap();

    let head = |repository: &str| fixture.git(repository, &["rev-parse", "HEAD"]);
    assert_eq!(head("ours"), head("source"));
}

/// Git refuses all three as well.
#[test]
fn file_urls_other_files_and_pushes_are_refused() {
    let fixture = Fixture::new("sha1");
    fixture.clones_with_remote("all.bundle");
    fixture.git(
        "source",
        &["bundle", "create", "-q", "../all.bundle", "--all"],
    );
    fs::write(fixture.path("text"), "# v2 git bundles are not this\n").unwrap();
    let url = format!("file://{}", fixture.path("all.bundle").display());

    for (url, name) in [(url.as_str(), "from-url"), ("text", "from-text")] {
        assert!(fixture.clone(url, name).is_err());
        assert!(fixture.run(".", &["clone", url, "theirs-refused"]).is_err());
        assert!(!fixture.path(name).exists());
    }
    let repository = fixture.repository("ours");
    let main = girt::refs::RefName::branch("main").unwrap();
    let resolved = repository.references().unwrap().resolve(&main).unwrap();
    let command = girt::push::PushCommand::new(main, None, resolved.id.unwrap());
    let error = workflow::push(
        &repository,
        "usb",
        vec![command],
        &Default::default(),
        &fixture.environment(),
        &mut NoCallbacks,
    )
    .unwrap_err();
    assert!(fixture.run("theirs", &["push", "usb", "main"]).is_err());
    assert!(
        matches!(error, TransferError::UnsupportedTransport(_)),
        "{error:?}"
    );
}

/// `source` has two commits on `main`, the branch `topic` and the annotated tag `v1`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new(format: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Self {
            root: directory.path().canonicalize().unwrap(),
            _directory: directory,
        };
        let format = format!("--object-format={format}");
        fixture.git(".", &["init", "-q", "-b", "main", &format, "source"]);
        fixture.commit("one");
        fixture.git("source", &["branch", "topic"]);
        fixture.git("source", &["tag", "-a", "-m", "v1", "v1"]);
        fixture.commit("two");
        fixture
    }

    /// Clones `source` as `ours` and `theirs`, each with the remote `usb`.
    fn clones_with_remote(&self, url: &str) {
        for name in ["ours", "theirs"] {
            self.git(".", &["clone", "-q", "source", name]);
            let url = self.path(url);
            self.git(name, &["config", "remote.usb.url", url.to_str().unwrap()]);
        }
    }

    fn commit(&self, name: &str) {
        fs::write(self.path("source").join(name), name).unwrap();
        self.git("source", &["add", "."]);
        self.git("source", &["commit", "-qm", name]);
    }

    fn clone(&self, url: &str, destination: &str) -> Result<workflow::CloneOutcome, CloneError> {
        workflow::clone_with(
            url,
            self.path(destination),
            &CloneOptions::default(),
            &ConfigInputs::default(),
            &self.environment(),
            &mut NoCallbacks,
        )
    }

    fn fetch(&self, refspecs: &[&str]) -> Result<workflow::FetchOutcome, TransferError> {
        workflow::fetch(
            &self.repository("ours"),
            "usb",
            &FetchOptions::new(refspecs.iter().copied()).with_tag_following(true),
            &self.environment(),
            &mut NoCallbacks,
        )
    }

    fn environment(&self) -> Environment {
        Environment::default().with_current_dir(&self.root)
    }

    fn repository(&self, name: &str) -> Repository {
        Repository::open(self.path(name)).unwrap()
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn refs(&self, repository: &str) -> String {
        self.git(
            repository,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname) %(symref)",
            ],
        )
    }

    fn git(&self, directory: &str, args: &[&str]) -> String {
        self.run(directory, args).unwrap()
    }

    /// Runs Git with a fixed identity and none of the machine's configuration.
    fn run(&self, directory: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.path(directory))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", Path::new("/dev/null"))
            .env("GIT_AUTHOR_NAME", "Writer")
            .env("GIT_AUTHOR_EMAIL", "writer@example.com")
            .env("GIT_COMMITTER_NAME", "Writer")
            .env("GIT_COMMITTER_EMAIL", "writer@example.com")
            .env("GIT_AUTHOR_DATE", "@1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "@1700000000 +0000")
            .output()
            .unwrap();
        if output.status.success() {
            Ok(String::from_utf8(output.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }
}
