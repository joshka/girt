//! `Repository::add_worktree` compared with `git worktree add`.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use girt::refs::RefName;
use girt::{AddWorktreeError, CreateWorktreeError, ObjectId, Repository, Signature, WorktreeHead};
use rstest::rstest;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[rstest]
#[case::branch("topic")]
#[case::detached("v1")]
fn a_checked_out_worktree_matches_git(
    #[values("sha1", "sha256")] object_format: &str,
    #[values("files", "reftable")] ref_format: &str,
    #[case] revision: &str,
) {
    let fixture = Fixture::with_formats(object_format, ref_format);
    let head = if revision == "topic" {
        branch("topic")
    } else {
        WorktreeHead::Detached(fixture.id("v1^{commit}"))
    };

    let repository = fixture.repository();
    let linked = repository
        .add_worktree(fixture.path("ours"), &head, &committer())
        .unwrap();
    let tree = fixture.id(&format!("{revision}^{{tree}}"));
    linked.checkout_tree(None, Some(tree)).unwrap();

    let head_name = |path: &str| fixture.git(path, &["rev-parse", "--symbolic-full-name", "HEAD"]);
    let ours_head = head_name("ours");
    let ours_id = fixture.git("ours", &["rev-parse", "HEAD"]);
    let ours_log = fixture.git(
        "ours",
        &["reflog", "show", "--format=%H %gn %ge %gs", "HEAD"],
    );
    assert_eq!(fixture.git("ours", &["status", "--porcelain"]), "");
    fixture.git("main", &["fsck", "--strict"]);
    // Git allows one worktree per branch, so make room for its own.
    fixture.git("main", &["worktree", "remove", "../ours"]);
    fixture.git("main", &["worktree", "add", "-q", "../theirs", revision]);
    assert_eq!(ours_head, head_name("theirs"));
    assert_eq!(ours_id, fixture.git("theirs", &["rev-parse", "HEAD"]));
    // Git adds a second entry for the reset that writes the files.
    let theirs_log = fixture.git(
        "theirs",
        &["reflog", "show", "--format=%H %gn %ge %gs", "HEAD"],
    );
    assert_eq!(ours_log.lines().last(), theirs_log.lines().last());
    assert_eq!(ours_log.lines().count(), 1);
}

#[test]
fn no_reflog_when_logging_is_off() {
    let fixture = Fixture::new();
    fixture.git("main", &["config", "core.logAllRefUpdates", "false"]);

    fixture.add("ours", &branch("topic")).unwrap();

    assert!(!fixture.path("main/.git/worktrees/ours/logs").exists());
}

/// A bare repository logs nothing by default, but its worktrees do.
#[test]
fn a_bare_repositorys_worktree_has_a_reflog() {
    let fixture = Fixture::new();
    fixture.git(".", &["clone", "-q", "--bare", "main", "bare"]);
    let bare = Repository::open(fixture.path("bare")).unwrap();

    bare.add_worktree(fixture.path("ours"), &branch("topic"), &committer())
        .unwrap();

    assert!(fixture.path("bare/worktrees/ours/logs/HEAD").exists());
}

#[rstest]
#[case::absolute("false")]
#[case::relative("true")]
fn links_and_names_match_git(#[case] relative: &str) {
    let fixture = Fixture::new();
    fixture.git("main", &["config", "worktree.useRelativePaths", relative]);
    if relative == "true" {
        fixture.git("main", &["config", "core.repositoryFormatVersion", "1"]);
        fixture.git("main", &["config", "extensions.relativeWorktrees", "true"]);
    }
    fs::create_dir(fixture.path("a")).unwrap();
    fs::create_dir(fixture.path("b")).unwrap();
    let detached = WorktreeHead::Detached(fixture.id("main"));

    fixture.git("main", &["worktree", "add", "-q", "--detach", "../a/same"]);
    let added = fixture.add("b/same", &detached).unwrap();

    assert_eq!(added.git_dir().file_name().unwrap(), "same1");
    let links = |checkout: &str, name: &str| {
        let gitfile = fs::read_to_string(fixture.path(checkout).join(".git")).unwrap();
        let registration = fixture.path("main/.git/worktrees").join(name);
        let backlink = fs::read_to_string(registration.join("gitdir")).unwrap();
        [gitfile, backlink]
    };
    let ours = links("b/same", "same1");
    let theirs = links("a/same", "same");
    assert_eq!(
        ours.map(|link| link.replace("same1", "same").replace("/b/", "/a/")),
        theirs
    );
}

#[test]
fn worktree_configuration_is_copied_as_git_copies_it() {
    let fixture = Fixture::new();
    fixture.git("main", &["config", "extensions.worktreeConfig", "true"]);
    let main = fixture.path("main");
    fixture.git(
        "main",
        &[
            "config",
            "--worktree",
            "core.worktree",
            main.to_str().unwrap(),
        ],
    );
    fixture.git("main", &["config", "--worktree", "user.name", "Private"]);

    fixture.add("ours", &branch("topic")).unwrap();
    fixture.git("main", &["worktree", "add", "-q", "--detach", "../theirs"]);

    let config = |name: &str| fixture.git(name, &["config", "--worktree", "--list"]);
    assert_eq!(config("ours"), config("theirs"));
    assert_eq!(config("ours"), "user.name=Private\n");
}

/// Setup in the worktree `used`, which starts on the branch `topic`.
#[rstest]
#[case::checked_out(&[])]
#[case::rebasing_with_merge(&["rebase --merge conflict"])]
#[case::rebasing_with_apply(&["rebase --apply conflict"])]
#[case::bisecting(&["bisect start topic topic~1", "checkout -q --detach"])]
fn a_branch_in_use_elsewhere_is_refused(#[case] setup: &[&str]) {
    let fixture = Fixture::new();
    fixture.git("main", &["worktree", "add", "-q", "../used", "topic"]);
    for command in setup {
        let args: Vec<_> = command.split(' ').collect();
        // A rebase that stops at a conflict fails, which is the state wanted here.
        let _ = fixture.run("used", &args);
    }

    let error = fixture.add("ours", &branch("topic")).unwrap_err();

    assert!(
        matches!(&error, AddWorktreeError::BranchInUse { worktree, .. } if *worktree == fixture.path("used")),
        "{error:?}"
    );
    assert!(
        fixture
            .run("main", &["worktree", "add", "../theirs", "topic"])
            .is_err()
    );
    fixture.assert_nothing_added();
}

#[test]
fn the_main_worktrees_branch_is_refused_unless_it_is_bare() {
    let fixture = Fixture::new();
    let error = fixture.add("ours", &branch("main")).unwrap_err();
    assert!(
        matches!(&error, AddWorktreeError::BranchInUse { worktree, .. } if *worktree == fixture.path("main")),
        "{error:?}"
    );

    fixture.git(".", &["clone", "-q", "--bare", "main", "bare"]);
    let bare = Repository::open(fixture.path("bare")).unwrap();
    bare.add_worktree(fixture.path("ours"), &branch("main"), &committer())
        .unwrap();
    assert_eq!(fixture.git("ours", &["branch", "--show-current"]), "main\n");
}

#[test]
fn a_missing_worktree_keeps_its_destination() {
    let fixture = Fixture::new();
    fixture.git("main", &["worktree", "add", "-q", "--detach", "../ours"]);
    fs::remove_dir_all(fixture.path("ours")).unwrap();

    let error = fixture.add("ours", &branch("topic")).unwrap_err();

    assert!(
        matches!(error, AddWorktreeError::Registered(_)),
        "{error:?}"
    );
    assert!(
        fixture
            .run("main", &["worktree", "add", "../ours", "topic"])
            .is_err()
    );
    assert!(!fixture.path("ours").exists());
}

#[test]
fn a_damaged_worktree_stops_a_branch_but_not_a_detached_commit() {
    let fixture = Fixture::new();
    fixture.git("main", &["worktree", "add", "-q", "--detach", "../used"]);
    fs::write(fixture.path("main/.git/worktrees/used/HEAD"), "damage\n").unwrap();

    let error = fixture.add("ours", &branch("topic")).unwrap_err();

    assert!(
        matches!(error, AddWorktreeError::Inspect { .. }),
        "{error:?}"
    );
    assert!(!fixture.path("ours").exists());
    let detached = WorktreeHead::Detached(fixture.id("main"));
    fixture.add("ours", &detached).unwrap();
}

#[test]
fn other_refusals_change_nothing() {
    let fixture = Fixture::new();
    fs::write(fixture.path("occupied"), "text").unwrap();

    let error = fixture.add("occupied", &branch("topic")).unwrap_err();
    assert!(
        matches!(&error, AddWorktreeError::Create(source) if matches!(**source, CreateWorktreeError::Destination(_))),
        "{error:?}"
    );
    let error = fixture.add("absent/ours", &branch("topic")).unwrap_err();
    assert!(matches!(error, AddWorktreeError::Create(_)), "{error:?}");
    let error = fixture.add("ours", &branch("absent")).unwrap_err();
    assert!(
        matches!(error, AddWorktreeError::MissingBranch(_)),
        "{error:?}"
    );
    let tag = WorktreeHead::Branch(RefName::tag("v1").unwrap());
    let error = fixture.add("ours", &tag).unwrap_err();
    assert!(
        matches!(error, AddWorktreeError::MissingBranch(_)),
        "{error:?}"
    );
    let tree = WorktreeHead::Detached(fixture.id("main^{tree}"));
    let error = fixture.add("ours", &tree).unwrap_err();
    assert!(matches!(error, AddWorktreeError::NotCommit(_)), "{error:?}");
    fixture.git("main", &["config", "core.sparseCheckout", "true"]);
    let error = fixture.add("ours", &branch("topic")).unwrap_err();
    assert!(
        matches!(error, AddWorktreeError::SparseCheckout),
        "{error:?}"
    );
    assert_eq!(fs::read(fixture.path("occupied")).unwrap(), b"text");
    fixture.assert_nothing_added();
}

fn branch(name: &str) -> WorktreeHead {
    WorktreeHead::Branch(RefName::branch(name).unwrap())
}

fn committer() -> Signature {
    Signature {
        name: b"Writer".to_vec(),
        email: b"writer@example.com".to_vec(),
        seconds: 1_700_000_000,
        offset_minutes: 0,
    }
}

/// `main` has the branches `main`, `topic` and `conflict`, which edit the same file, and the
/// annotated tag `v1`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_formats("sha1", "files")
    }

    fn with_formats(object_format: &str, ref_format: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Self {
            root: directory.path().canonicalize().unwrap(),
            _directory: directory,
        };
        let object_format = format!("--object-format={object_format}");
        let ref_format = format!("--ref-format={ref_format}");
        fixture.git(
            ".",
            &[
                "init",
                "-q",
                "-b",
                "main",
                &object_format,
                &ref_format,
                "main",
            ],
        );
        fixture.commit("one");
        fixture.git("main", &["tag", "-a", "-m", "v1", "v1"]);
        fixture.git("main", &["switch", "-qc", "conflict"]);
        fixture.commit("conflicting");
        fixture.git("main", &["switch", "-qc", "topic", "main"]);
        fixture.commit("topic");
        fixture.git("main", &["switch", "-q", "main"]);
        fixture
    }

    fn commit(&self, text: &str) {
        fs::write(self.path("main/file"), text).unwrap();
        self.git("main", &["add", "file"]);
        self.git("main", &["commit", "-qm", text]);
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn repository(&self) -> Repository {
        Repository::open(self.path("main")).unwrap()
    }

    fn add(&self, path: &str, head: &WorktreeHead) -> Result<Repository, AddWorktreeError> {
        self.repository()
            .add_worktree(self.path(path), head, &committer())
    }

    fn id(&self, revision: &str) -> ObjectId {
        self.git("main", &["rev-parse", revision])
            .trim()
            .parse()
            .unwrap()
    }

    fn assert_nothing_added(&self) {
        assert!(!self.path("ours").exists());
        assert!(!self.path("main/.git/worktrees/ours").exists());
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
