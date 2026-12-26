//! Moving a linked worktree, compared with `git worktree move` and read back by Git.
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use girt::{Repository, WorktreeAdminError, WorktreeLinkStyle};
use rstest::rstest;

#[rstest]
fn moves_a_dirty_worktree_as_git_does(
    #[values("sha1", "sha256")] format: &str,
    #[values("false", "true")] relative: &str,
) {
    let girt = Fixture::new(format, relative);
    let git = Fixture::new(format, relative);
    for fixture in [&girt, &git] {
        fs::write(fixture.path("linked/file"), "changed\n").unwrap();
        fs::write(fixture.path("linked/new"), "new\n").unwrap();
    }

    girt.repository()
        .move_worktree(girt.registration(), girt.path("sub/moved"))
        .unwrap();
    git.git("main", &["worktree", "move", "../linked", "../sub/moved"]);

    assert!(!girt.path("linked").exists());
    assert_eq!(girt.links("sub/moved"), git.links("sub/moved"));
    assert_eq!(
        girt.git("sub/moved", &["status", "--porcelain=v2", "--branch"]),
        git.git("sub/moved", &["status", "--porcelain=v2", "--branch"]),
    );
    let list = girt.git("main", &["worktree", "list", "--porcelain"]);
    assert!(list.contains("sub/moved"), "{list}");
    assert!(!list.contains("prunable"), "{list}");
}

#[rstest]
#[case::relative(
    "false",
    WorktreeLinkStyle::Relative,
    "gitdir: ../../main/.git/worktrees/linked\n"
)]
#[case::absolute(
    "true",
    WorktreeLinkStyle::Absolute,
    "gitdir: <root>/main/.git/worktrees/linked\n"
)]
fn an_explicit_link_style_overrides_configuration(
    #[case] configured_relative: &str,
    #[case] style: WorktreeLinkStyle,
    #[case] gitfile: &str,
) {
    let fixture = Fixture::new("sha1", configured_relative);

    fixture
        .repository()
        .move_worktree_with_link_style(fixture.registration(), fixture.path("sub/moved"), style)
        .unwrap();

    assert_eq!(fixture.links("sub/moved")[0], gitfile);
    fixture.git("sub/moved", &["status"]);
}

#[test]
fn a_locked_worktree_stays() {
    let fixture = Fixture::new("sha1", "false");
    fixture.git("main", &["worktree", "lock", "../linked"]);

    let error = fixture.refused("sub/moved");

    assert!(
        matches!(&error, WorktreeAdminError::Protected(path) if path.ends_with("locked")),
        "{error:?}"
    );
    assert!(!fixture.git_moves("../linked", "../sub/moved"));
}

#[rstest]
#[case::file("main/file")]
#[case::directory("sub")]
#[case::own_path("linked")]
fn an_existing_destination_is_refused(#[case] destination: &str) {
    let fixture = Fixture::new("sha1", "false");

    let error = fixture.refused(destination);

    assert!(
        matches!(&error, WorktreeAdminError::Protected(path) if path.ends_with(destination)),
        "{error:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_dangling_symlink_is_an_existing_destination() {
    let fixture = Fixture::new("sha1", "false");
    std::os::unix::fs::symlink("nowhere", fixture.path("link")).unwrap();

    let error = fixture.refused("link");

    assert!(
        matches!(error, WorktreeAdminError::Protected(_)),
        "{error:?}"
    );
}

#[test]
fn a_missing_parent_directory_is_refused() {
    let fixture = Fixture::new("sha1", "false");

    let error = fixture.refused("absent/moved");

    assert!(
        matches!(&error, WorktreeAdminError::Io { source, .. } if source.kind() == ErrorKind::NotFound),
        "{error:?}"
    );
    assert!(!fixture.git_moves("../linked", "../absent/moved"));
}

#[test]
fn a_destination_inside_the_worktree_is_refused() {
    let fixture = Fixture::new("sha1", "false");

    let error = fixture.refused("linked/inside");

    assert!(matches!(error, WorktreeAdminError::Io { .. }), "{error:?}");
    assert!(!fixture.git_moves("../linked", "../linked/inside"));
}

#[test]
fn a_missing_checkout_is_uncertain() {
    let fixture = Fixture::new("sha1", "false");
    fs::remove_dir_all(fixture.path("linked")).unwrap();

    let result = fixture
        .repository()
        .move_worktree(fixture.registration(), fixture.path("sub/moved"));

    assert!(
        matches!(result, Err(WorktreeAdminError::Uncertain(_))),
        "{result:?}"
    );
    assert!(!fixture.git_moves("../linked", "../sub/moved"));
}

#[test]
fn the_main_worktree_cannot_be_selected() {
    let fixture = Fixture::new("sha1", "false");

    let result = fixture
        .repository()
        .move_worktree(fixture.path("main/.git"), fixture.path("sub/moved"));

    assert!(
        matches!(result, Err(WorktreeAdminError::Uncertain(_))),
        "{result:?}"
    );
    assert!(!fixture.git_moves(".", "../sub/moved"));
}

#[test]
fn a_checkout_linked_to_another_registration_is_refused() {
    let fixture = Fixture::new("sha1", "false");
    fixture.git("main", &["worktree", "add", "-q", "../other"]);
    fs::copy(fixture.path("other/.git"), fixture.path("linked/.git")).unwrap();

    let error = fixture.refused("sub/moved");

    assert!(
        matches!(&error, WorktreeAdminError::Protected(path) if path.ends_with("linked/.git")),
        "{error:?}"
    );
}

#[test]
fn a_backlink_to_another_file_is_refused() {
    let fixture = Fixture::new("sha1", "false");
    let registration = fixture.registration();
    fixture.git("main", &["worktree", "add", "-q", "../other"]);
    let marker = fixture.path("other/marker");
    fs::write(&marker, format!("gitdir: {}\n", registration.display())).unwrap();
    fs::write(
        registration.join("gitdir"),
        format!("{}\n", marker.display()),
    )
    .unwrap();

    let error = fixture.refused("sub/moved");

    assert!(
        matches!(&error, WorktreeAdminError::Uncertain(path) if *path == marker),
        "{error:?}"
    );
    assert!(fixture.path("other").exists());
}

#[rstest]
#[case::populated(&[])]
#[case::deinitialized(&["submodule", "-q", "deinit", "-f", "module"])]
fn a_worktree_with_a_submodule_is_refused(#[case] then: &[&str]) {
    let fixture = Fixture::with_submodule();
    fixture.git("linked", &["submodule", "-q", "update", "--init"]);
    if !then.is_empty() {
        fixture.git("linked", then);
    }

    let error = fixture.refused("sub/moved");

    assert!(
        matches!(error, WorktreeAdminError::Submodules(_)),
        "{error:?}"
    );
    assert!(!fixture.git_moves("../linked", "../sub/moved"));
}

#[test]
fn a_repository_at_a_gitlink_is_refused() {
    let fixture = Fixture::with_submodule();
    fixture.git("linked", &["init", "-q", "module"]);

    let error = fixture.refused("sub/moved");

    assert!(
        matches!(&error, WorktreeAdminError::Submodules(path) if path.ends_with("linked/module")),
        "{error:?}"
    );
    assert!(!fixture.git_moves("../linked", "../sub/moved"));
}

#[test]
fn an_unpopulated_submodule_does_not_stop_the_move() {
    let fixture = Fixture::with_submodule();

    fixture
        .repository()
        .move_worktree(fixture.registration(), fixture.path("sub/moved"))
        .unwrap();

    assert_eq!(fixture.git("sub/moved", &["status", "--porcelain"]), "");
}

#[rstest]
#[case::gitfile("linked/.git.girt-repair-temp", "sub/moved/.git.girt-repair-temp", 1)]
#[case::backlink(
    "main/.git/worktrees/linked/gitdir.girt-repair-temp",
    "main/.git/worktrees/linked/gitdir.girt-repair-temp",
    2
)]
fn repair_finishes_a_move_whose_links_failed(
    #[case] obstacle: &str,
    #[case] obstacle_after_move: &str,
    #[case] already_written: usize,
    #[values("false", "true")] relative: &str,
) {
    let fixture = Fixture::new("sha1", relative);
    // A leftover temporary file stops that link from being replaced.
    fs::write(fixture.path(obstacle), "").unwrap();

    let error = fixture
        .repository()
        .move_worktree(fixture.registration(), fixture.path("sub/moved"))
        .unwrap_err();

    let WorktreeAdminError::Moved { checkout, source } = error else {
        panic!("{error:?}");
    };
    assert_eq!(checkout, fixture.path("sub/moved"));
    assert!(
        matches!(&*source, WorktreeAdminError::Io { written, .. } if written.len() == already_written),
        "{source:?}"
    );
    assert!(!fixture.path("linked").exists());

    fs::remove_file(fixture.path(obstacle_after_move)).unwrap();
    fixture
        .repository()
        .repair_worktree(fixture.registration(), &checkout)
        .unwrap();
    assert_eq!(fixture.git("sub/moved", &["status", "--porcelain"]), "");
    let list = fixture.git("main", &["worktree", "list", "--porcelain"]);
    assert!(list.contains("sub/moved"), "{list}");
}

/// A repository at `main` with a linked worktree at `linked`, and an empty directory `sub`.
struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new(format: &str, relative: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join("main")).unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        let fixture = Self {
            _directory: directory,
            root,
        };
        let format = format!("--object-format={format}");
        fixture.git(
            "main",
            &["init", "-q", "-b", "main", "--template=", &format, "."],
        );
        fixture.git("main", &["config", "worktree.useRelativePaths", relative]);
        fs::write(fixture.path("main/file"), "file\n").unwrap();
        fixture.git("main", &["add", "."]);
        fixture.git("main", &["commit", "-qm", "first"]);
        fixture.git("main", &["worktree", "add", "-q", "../linked"]);
        fixture
    }

    /// Adds a submodule at `module`, which `linked` tracks but has not populated.
    fn with_submodule() -> Self {
        let fixture = Self::new("sha1", "false");
        fs::create_dir(fixture.path("source")).unwrap();
        fixture.git("source", &["init", "-q", "."]);
        fixture.git("source", &["commit", "-q", "--allow-empty", "-m", "source"]);
        fixture.git("main", &["submodule", "-q", "add", "../source", "module"]);
        fixture.git("main", &["commit", "-qm", "submodule"]);
        fixture.git("linked", &["reset", "-q", "--hard", "main"]);
        fixture
    }

    fn repository(&self) -> Repository {
        Repository::open(self.path("main")).unwrap()
    }

    fn registration(&self) -> PathBuf {
        self.path("main/.git/worktrees/linked")
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// Moves `linked`, expecting an error, and checks that the worktree is as it was.
    fn refused(&self, destination: &str) -> WorktreeAdminError {
        let before = self.links("linked");
        let error = self
            .repository()
            .move_worktree(self.registration(), self.path(destination))
            .unwrap_err();
        assert_eq!(self.links("linked"), before);
        assert!(!self.registration().join("girt-admin.lock").exists());
        error
    }

    /// The contents of the checkout's `.git`, and of the registration's `gitdir` and `commondir`,
    /// with the fixture's directory replaced by `<root>`.
    fn links(&self, checkout: &str) -> [String; 3] {
        let read = |path: PathBuf| {
            let text = fs::read_to_string(path).unwrap();
            text.replace(self.root.to_str().unwrap(), "<root>")
        };
        [
            read(self.path(checkout).join(".git")),
            read(self.registration().join("gitdir")),
            read(self.registration().join("commondir")),
        ]
    }

    fn git_moves(&self, from: &str, to: &str) -> bool {
        self.run("main", &["worktree", "move", from, to])
            .status
            .success()
    }

    fn git(&self, directory: &str, args: &[&str]) -> String {
        let output = self.run(directory, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn run(&self, directory: &str, args: &[&str]) -> Output {
        git_command(&self.path(directory))
            .args(args)
            .output()
            .unwrap()
    }
}

fn git_command(directory: &Path) -> Command {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", directory.join("absent-config"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env("GIT_AUTHOR_NAME", "Mover")
        .env("GIT_AUTHOR_EMAIL", "mover@example.com")
        .env("GIT_COMMITTER_NAME", "Mover")
        .env("GIT_COMMITTER_EMAIL", "mover@example.com")
        .env("GIT_AUTHOR_DATE", "@1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "@1700000000 +0000");
    command
}
