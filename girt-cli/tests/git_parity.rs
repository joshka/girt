//! `girt --git <command>` must print exactly what the equivalent `git` command prints.
//!
//! Each case runs both tools in the same scratch repository, with Git isolated from the
//! machine's configuration, and compares stdout byte for byte.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

#[path = "../../tests/support/git_version.rs"]
mod git_version;
use git_version::git_at_least;

/// A girt command and the Git command whose output it reproduces.
struct Case {
    girt: &'static [&'static str],
    git: &'static [&'static str],
    stdin: Option<&'static str>,
}

const fn case(girt: &'static [&'static str], git: &'static [&'static str]) -> Case {
    Case {
        girt,
        git,
        stdin: None,
    }
}

const CASES: &[Case] = &[
    case(&["object", "show", "HEAD"], &["cat-file", "-p", "HEAD"]),
    case(&["object", "show", "v1"], &["cat-file", "-p", "v1"]),
    case(
        &["object", "info", "--kind", "v1"],
        &["cat-file", "-t", "v1"],
    ),
    case(
        &["object", "info", "--size", "HEAD"],
        &["cat-file", "-s", "HEAD"],
    ),
    case(&["object", "hash", "a.txt"], &["hash-object", "a.txt"]),
    case(
        &["-C", "dir", "object", "hash", "c.txt"],
        &["-C", "dir", "hash-object", "c.txt"],
    ),
    Case {
        girt: &["object", "batch"],
        git: &["cat-file", "--batch"],
        stdin: Some("HEAD\nv1\nmain\n0000000000000000000000000000000000000001\n"),
    },
    Case {
        girt: &["object", "batch", "--check"],
        git: &["cat-file", "--batch-check"],
        stdin: Some("HEAD\nv1\n"),
    },
    case(
        &["object", "list"],
        &["cat-file", "--batch-all-objects", "--batch-check"],
    ),
    case(&["tree", "list", "HEAD"], &["ls-tree", "HEAD"]),
    case(
        &["tree", "list", "--recursive", "HEAD"],
        &["ls-tree", "-r", "HEAD"],
    ),
    case(
        &["tree", "list", "--recursive", "--name-only", "HEAD"],
        &["ls-tree", "-r", "--name-only", "HEAD"],
    ),
    case(
        &["diff", "first", "main"],
        &["diff-tree", "-r", "--name-status", "first", "main"],
    ),
    case(
        &["diff", "--renames", "first", "main"],
        &["diff-tree", "-r", "-M", "--name-status", "first", "main"],
    ),
    case(
        &["diff", "--patch", "first", "main"],
        &["diff", "--no-renames", "first", "main"],
    ),
    case(
        &["diff", "--stat", "first", "main"],
        &["diff", "--no-renames", "--stat", "first", "main"],
    ),
    case(
        &["diff", "--stat", "--renames", "first", "main", "--", "dir"],
        &["diff", "-M", "--stat", "first", "main", "--", "dir"],
    ),
    case(
        &["diff", "--numstat", "--renames", "first", "main"],
        &["diff", "-M", "--numstat", "first", "main"],
    ),
    case(
        &["diff", "--shortstat", "first", "main"],
        &["diff", "--no-renames", "--shortstat", "first", "main"],
    ),
    case(
        &["diff", "--shortstat", "main", "main"],
        &["diff", "--shortstat", "main", "main"],
    ),
    case(
        &["diff", "--name-only", "--renames", "first", "main"],
        &["diff", "-M", "--name-only", "first", "main"],
    ),
    case(&["index", "list"], &["ls-files"]),
    case(&["index", "list", "--stage"], &["ls-files", "-s"]),
    case(&["index", "write-tree"], &["write-tree"]),
    case(&["history", "describe"], &["describe"]),
    case(
        &["history", "describe", "--tags", "first"],
        &["describe", "--tags", "first"],
    ),
    case(
        &["history", "describe", "--long", "--abbrev=12"],
        &["describe", "--long", "--abbrev=12"],
    ),
    case(
        &["history", "describe", "--all", "first"],
        &["describe", "--all", "first"],
    ),
    case(&["status", "--untracked"], &["status", "--porcelain"]),
    case(&["status"], &["status", "--porcelain", "-uno"]),
    case(
        &["ignore", "check", "debug.log", "a.txt"],
        &["check-ignore", "-v", "debug.log", "a.txt"],
    ),
    case(&["ref", "list"], &["for-each-ref"]),
    case(
        &["ref", "list", "refs/tags"],
        &["for-each-ref", "refs/tags"],
    ),
    case(&["ref", "show", "v1"], &["rev-parse", "v1"]),
    case(&["ref", "log", "main"], &["reflog", "show", "main"]),
    case(&["log"], &["log"]),
    case(
        &["log", "--oneline", "--limit", "1"],
        &["log", "--oneline", "-n", "1"],
    ),
    case(
        &["history", "count", "main"],
        &["rev-list", "--count", "main"],
    ),
    case(
        &["history", "count", "first..main"],
        &["rev-list", "--count", "first..main"],
    ),
    case(
        &["history", "count", "main", "^v1~1"],
        &["rev-list", "--count", "main", "^v1~1"],
    ),
    case(&["log", "first..HEAD"], &["log", "first..HEAD"]),
    case(&["log", "HEAD...first"], &["log", "HEAD...first"]),
    case(
        &["object", "id", "v1^{}"],
        &["rev-parse", "--verify", "v1^{}"],
    ),
    case(&["object", "id", "@~1"], &["rev-parse", "--verify", "@~1"]),
    case(
        &["object", "id", "first:dir/b.txt"],
        &["rev-parse", "--verify", "first:dir/b.txt"],
    ),
    case(&["tree", "list", "HEAD~0:dir"], &["ls-tree", "HEAD~0:dir"]),
    case(
        &["object", "show", "main:dir/c.txt"],
        &["cat-file", "-p", "main:dir/c.txt"],
    ),
    case(
        &["history", "merge-base", "first", "main"],
        &["merge-base", "first", "main"],
    ),
    case(
        &["history", "contains", "first", "main"],
        &["merge-base", "--is-ancestor", "first", "main"],
    ),
    case(
        &["history", "contains", "main", "first"],
        &["merge-base", "--is-ancestor", "main", "first"],
    ),
    case(&["remote", "list", "--urls"], &["remote", "-v"]),
    case(&["remote", "heads", "."], &["ls-remote", "."]),
];

#[test]
fn girt_matches_git() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);

    let mut failures = Vec::new();
    for case in CASES {
        let girt = run(
            Command::new(env!("CARGO_BIN_EXE_girt"))
                .arg("--git")
                .args(case.girt),
            scratch.path(),
            &repository,
            case.stdin,
        );
        let git = run(
            Command::new("git").args(case.git),
            scratch.path(),
            &repository,
            case.stdin,
        );
        if girt.stdout != git.stdout || girt.status.code() != git.status.code() {
            failures.push(format!(
                "girt --git {}\n--- girt ({:?}, stderr: {})\n{}--- git {} ({:?})\n{}",
                case.girt.join(" "),
                girt.status.code(),
                String::from_utf8_lossy(&girt.stderr).trim(),
                String::from_utf8_lossy(&girt.stdout),
                case.git.join(" "),
                git.status.code(),
                String::from_utf8_lossy(&git.stdout),
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Lists and counts a store mixing packs, loose objects, a loose copy of a packed object and
/// an alternate, as Git does.
#[test]
fn object_listing_matches_git_across_packs_and_alternates() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let git = |args: &[&str], stdin: Option<&str>| {
        let output = run(
            Command::new("git").args(args),
            scratch.path(),
            &repository,
            stdin,
        );
        assert!(output.status.success(), "git {args:?}");
        output.stdout
    };
    // Pack the first commit's objects, keep the second's loose and re-add one packed blob.
    git(&["repack", "--quiet", "-d"], None);
    fs::write(repository.join("loose.txt"), "loose only\n").unwrap();
    let loose = String::from_utf8(git(&["hash-object", "-w", "loose.txt"], None)).unwrap();
    let packed = git(&["rev-parse", "first:dir/b.txt"], None);
    let packed = String::from_utf8(packed).unwrap();
    let data = git(&["cat-file", "blob", packed.trim()], None);
    let objects = repository.join(".git/objects");
    // A loose copy of a packed object, written by Git under its own name.
    fs::write(repository.join("copy.txt"), &data).unwrap();
    git(&["hash-object", "-w", "copy.txt"], None);

    let borrowed = scratch.path().join("borrowed.git");
    let init = run(
        Command::new("git").args(["init", "--quiet", "--bare", borrowed.to_str().unwrap()]),
        scratch.path(),
        scratch.path(),
        None,
    );
    assert!(init.status.success());
    let borrowed_git = |args: &[&str]| {
        run(
            Command::new("git").args(args),
            scratch.path(),
            &borrowed,
            None,
        )
    };
    fs::write(borrowed.join("only.txt"), "borrowed only\n").unwrap();
    assert!(
        borrowed_git(&["hash-object", "-w", "only.txt"])
            .status
            .success()
    );
    fs::write(
        objects.join("info/alternates"),
        format!("{}\n", borrowed.join("objects").display()),
    )
    .unwrap();

    let compare = |girt_args: &[&str], git_args: &[&str]| {
        let girt = run(
            Command::new(env!("CARGO_BIN_EXE_girt"))
                .arg("--git")
                .args(girt_args),
            scratch.path(),
            &repository,
            None,
        );
        let expected = String::from_utf8(git(git_args, None)).unwrap();
        // girt does not report garbage files.
        let expected: String = expected
            .lines()
            .filter(|line| !line.starts_with("garbage:") && !line.starts_with("size-garbage:"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(
            String::from_utf8(girt.stdout).unwrap(),
            expected,
            "girt --git {girt_args:?}: {}",
            String::from_utf8_lossy(&girt.stderr)
        );
    };
    compare(
        &["object", "list"],
        &["cat-file", "--batch-all-objects", "--batch-check"],
    );
    // After listing, which Git refuses for them: object-named directories and symlinks are garbage
    // to Git, not loose objects.
    fs::create_dir_all(objects.join("ef/0000000000000000000000000000000000000a")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        "missing",
        objects.join("ef/0000000000000000000000000000000000000b"),
    )
    .unwrap();

    compare(&["object", "count"], &["count-objects", "-v"]);

    let packed_only = run(
        Command::new(env!("CARGO_BIN_EXE_girt")).args(["object", "list", "--packed"]),
        scratch.path(),
        &repository,
        None,
    );
    let listed = String::from_utf8(packed_only.stdout).unwrap();
    assert!(listed.contains(packed.trim()));
    assert!(!listed.contains(loose.trim()));
}

/// Builds a small repository: two commits with an edit, a rename, an ignored file and an
/// annotated tag, plus uncommitted and untracked changes.
fn fixture(home: &Path, repository: &Path) {
    let git = |args: &[&str]| {
        let output = run(Command::new("git").args(args), home, repository, None);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    fs::create_dir_all(repository.join("dir")).unwrap();
    git(&["init", "--quiet", "--initial-branch=main"]);
    fs::write(
        repository.join("a.txt"),
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
    )
    .unwrap();
    fs::write(
        repository.join("dir/b.txt"),
        "alpha\nbeta\ngamma\ndelta\nepsilon\n",
    )
    .unwrap();
    fs::write(repository.join("gone.txt"), "removed later\n").unwrap();
    fs::write(repository.join(".gitignore"), "*.log\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "First commit"]);
    git(&["tag", "first"]);

    fs::write(
        repository.join("a.txt"),
        "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\neight",
    )
    .unwrap();
    fs::rename(repository.join("dir/b.txt"), repository.join("dir/c.txt")).unwrap();
    fs::write(
        repository.join("dir/c.txt"),
        "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\n",
    )
    .unwrap();
    fs::remove_file(repository.join("gone.txt")).unwrap();
    git(&["add", "--all"]);
    git(&["commit", "--quiet", "-m", "Second commit\n\nWith a body."]);
    git(&["tag", "--annotate", "v1", "-m", "Version one"]);
    git(&["remote", "add", "origin", "https://example.com/repo.git"]);

    fs::write(repository.join("a.txt"), "changed in the worktree\n").unwrap();
    fs::write(repository.join("new.txt"), "untracked\n").unwrap();
    fs::write(repository.join("debug.log"), "ignored\n").unwrap();
}

/// Runs a command in `repository` with Git configuration isolated to `home`.
fn run(command: &mut Command, home: &Path, repository: &Path, stdin: Option<&str>) -> Output {
    use std::io::Write;
    use std::process::Stdio;

    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(repository)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05+01:00")
        .env("GIT_COMMITTER_NAME", "Ada Lovelace")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05+01:00")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn");
    let input = stdin.unwrap_or_default().as_bytes().to_vec();
    let mut pipe = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || pipe.write_all(&input));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    output
}

/// The options add to the configured lists, and an empty argument discards those before it.
#[test]
fn blame_ignores_revisions_from_options_and_configuration() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fs::create_dir(&repository).unwrap();
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        let output = run(command.args(args), scratch.path(), &repository, None);
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    fs::write(repository.join("code"), "int x=1;\n").unwrap();
    git(&["add", "code"]);
    git(&["commit", "--quiet", "-m", "written"]);
    let written = git(&["rev-parse", "HEAD"]);
    fs::write(repository.join("code"), "int x = 1;\n").unwrap();
    git(&["commit", "--quiet", "-a", "-m", "reformatted"]);
    let reformatted = git(&["rev-parse", "HEAD"]);
    fs::write(repository.join("list"), &reformatted).unwrap();
    let blame = |options: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_girt"));
        let command = command.arg("blame").args(options).arg("code");
        run(command, scratch.path(), &repository, None)
    };
    let blamed = |options: &[&str]| {
        let output = blame(options);
        assert!(output.status.success(), "{options:?}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        text.split(' ').next().unwrap().to_owned()
    };

    assert_eq!(blamed(&[]), reformatted);
    assert_eq!(blamed(&["--ignore-rev", "HEAD"]), written);
    assert_eq!(blamed(&["--ignore-revs-file", "list"]), written);
    git(&["config", "blame.ignoreRevsFile", "list"]);
    assert_eq!(blamed(&[]), written);
    assert_eq!(blamed(&["--ignore-revs-file", ""]), reformatted);
    git(&["config", "blame.ignoreRevsFile", "missing"]);
    assert!(!blame(&[]).status.success());
    assert_eq!(blamed(&["--ignore-revs-file", ""]), reformatted);
    let reset_then_list = ["--ignore-revs-file", "", "--ignore-revs-file", "list"];
    assert_eq!(blamed(&reset_then_list), written);
}

/// `--renames` and `--copies` use `diff.renameLimit`, and like `git diff -M` and `-C` override
/// `diff.renames`. Only `-C` pairs `copied` with the file it came from.
#[test]
fn diff_rename_configuration_matches_git() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fs::create_dir(&repository).unwrap();
    let git = |args: &[&str]| {
        let output = run(
            Command::new("git").args(args),
            scratch.path(),
            &repository,
            None,
        );
        assert!(output.status.success(), "git {args:?}: {output:?}");
        output.stdout
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    let lines = |n: u8| -> String { (0..20).map(|line| format!("{n} {line}\n")).collect() };
    for n in 0..3 {
        fs::write(repository.join(format!("old{n}")), lines(n)).unwrap();
    }
    fs::write(repository.join("kept"), lines(9)).unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "first"]);
    for n in 0..3 {
        fs::remove_file(repository.join(format!("old{n}"))).unwrap();
        fs::write(repository.join(format!("new{n}")), lines(n) + "edited\n").unwrap();
    }
    fs::write(repository.join("kept"), lines(9) + "edited\n").unwrap();
    fs::write(repository.join("copied"), lines(9)).unwrap();
    git(&["add", "--all"]);
    git(&["commit", "--quiet", "-m", "second"]);

    for (name, value, renames) in [
        ("diff.renameLimit", "1", 0),
        ("diff.renameLimit", "4", 3),
        ("diff.renameLimit", "0", 3),
        ("diff.renames", "false", 3),
        ("diff.renames", "copies", 3),
    ] {
        git(&["config", name, value]);
        for (theirs, ours, copies) in [("-M", "--renames", 0), ("-C", "--copies", 1)] {
            let case = format!("{name}={value} {ours}");
            let expected = git(&["diff", theirs, "--name-status", "HEAD~1", "HEAD"]);
            let mut command = Command::new(env!("CARGO_BIN_EXE_girt"));
            command.args(["--git", "diff", ours, "HEAD~1", "HEAD"]);
            let actual = run(&mut command, scratch.path(), &repository, None);
            assert!(actual.status.success(), "{case}: {actual:?}");
            let text = String::from_utf8(expected).unwrap();
            assert_eq!(String::from_utf8(actual.stdout).unwrap(), text, "{case}");
            assert_eq!(text.matches("R0").count(), renames, "{case}");
            assert_eq!(text.matches("C100").count(), copies, "{case}");
            let warned = String::from_utf8_lossy(&actual.stderr).contains("detection skipped");
            assert_eq!(warned, renames == 0, "{case}");
        }
        git(&["config", "--unset", name]);
    }
}

#[test]
fn abbreviation_config_and_short_revisions_match_git() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let output = run(
        Command::new("git").args(["rev-parse", "HEAD"]),
        scratch.path(),
        &repository,
        None,
    );
    let id = String::from_utf8(output.stdout).unwrap();
    let short = &id[..5];
    let cases: &[(&[&str], &[&str])] = &[
        (
            &["log", "--oneline", "--limit", "1"],
            &["log", "--oneline", "-1"],
        ),
        (&["ref", "log", "main"], &["reflog", "show", "main"]),
        (
            &["diff", "--patch", "first", "main"],
            &["diff", "--no-renames", "first", "main"],
        ),
        (&["worktree", "list"], &["worktree", "list"]),
        (&["object", "show", short], &["cat-file", "-p", short]),
    ];
    for value in ["auto", "4", "9", "40", "64", "7k", "false", "no", "off", ""] {
        assert!(
            run(
                Command::new("git").args(["config", "core.abbrev", value]),
                scratch.path(),
                &repository,
                None
            )
            .status
            .success()
        );
        for (girt_args, git_args) in cases {
            let actual = run(
                Command::new(env!("CARGO_BIN_EXE_girt"))
                    .arg("--git")
                    .args(*girt_args),
                scratch.path(),
                &repository,
                None,
            );
            let expected = run(
                Command::new("git").args(*git_args),
                scratch.path(),
                &repository,
                None,
            );
            assert!(
                actual.status.success(),
                "{value} {girt_args:?}: {}",
                String::from_utf8_lossy(&actual.stderr)
            );
            assert_eq!(actual.stdout, expected.stdout, "{value} {girt_args:?}");
        }
    }
    for value in ["0", "3", "true", "-1", "garbage"] {
        assert!(
            run(
                Command::new("git").args(["config", "core.abbrev", value]),
                scratch.path(),
                &repository,
                None
            )
            .status
            .success()
        );
        let actual = run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(["--git", "log", "--oneline"]),
            scratch.path(),
            &repository,
            None,
        );
        assert!(!actual.status.success(), "accepted {value}");
    }
}

#[test]
fn worktree_columns_align_when_one_id_needs_more_digits() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let linked = scratch.path().join("linked");
    assert!(
        run(
            Command::new("git")
                .args(["worktree", "add", "--detach"])
                .arg(&linked)
                .arg("first"),
            scratch.path(),
            &repository,
            None
        )
        .status
        .success()
    );
    let output = run(
        Command::new("git").args(["rev-parse", "HEAD"]),
        scratch.path(),
        &repository,
        None,
    );
    let head = String::from_utf8(output.stdout).unwrap();
    let repo = girt::Repository::open(&repository).unwrap();
    let prefix = girt::ObjectIdPrefix::from_hex(repo.object_format(), &head[..4]).unwrap();
    let bytes = (0u32..2_000_000)
        .find(|i| {
            prefix.matches(girt::ObjectId::for_blob(
                repo.object_format(),
                &i.to_le_bytes(),
            ))
        })
        .unwrap()
        .to_le_bytes();
    repo.loose_objects().write_blob(&bytes).unwrap();
    assert!(
        run(
            Command::new("git").args(["config", "core.abbrev", "4"]),
            scratch.path(),
            &repository,
            None
        )
        .status
        .success()
    );
    let actual = run(
        Command::new(env!("CARGO_BIN_EXE_girt")).args(["--git", "worktree", "list"]),
        scratch.path(),
        &repository,
        None,
    );
    let expected = run(
        Command::new("git").args(["worktree", "list"]),
        scratch.path(),
        &repository,
        None,
    );
    assert!(
        actual.status.success(),
        "{}",
        String::from_utf8_lossy(&actual.stderr)
    );
    assert_eq!(
        String::from_utf8(actual.stdout).unwrap(),
        String::from_utf8(expected.stdout).unwrap()
    );
}

/// Obstructed tracked paths report `M` for a special file at the leaf and `D` for a directory at
/// the leaf or a file blocking an ancestor, as `git status --porcelain` does.
#[cfg(unix)]
#[test]
fn status_classifies_obstructions_like_git() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let repository = home.join("repo");
    fs::create_dir_all(repository.join("blocked")).unwrap();
    let git = |args: &[&str]| run(Command::new("git").args(args), home, &repository, None);
    git(&["init", "--quiet"]);
    for path in ["fifo", "directory", "blocked/file"] {
        fs::write(repository.join(path), "tracked\n").unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "Tracked"]);
    fs::remove_file(repository.join("fifo")).unwrap();
    let fifo = Command::new("mkfifo")
        .arg(repository.join("fifo"))
        .status()
        .unwrap();
    assert!(fifo.success());
    fs::remove_file(repository.join("directory")).unwrap();
    fs::create_dir(repository.join("directory")).unwrap();
    fs::write(repository.join("directory/inner"), "untracked\n").unwrap();
    fs::remove_dir_all(repository.join("blocked")).unwrap();
    fs::write(repository.join("blocked"), "file\n").unwrap();

    let expected = git(&["status", "--porcelain", "-uno"]);
    let girt = run(
        Command::new(env!("CARGO_BIN_EXE_girt")).args(["--git", "status"]),
        home,
        &repository,
        None,
    );

    assert_eq!(
        String::from_utf8_lossy(&girt.stdout),
        String::from_utf8_lossy(&expected.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&expected.stdout),
        " D blocked/file\n D directory\n M fifo\n"
    );
}

/// A raw imported zone survives the Git-style log presentation path.
#[test]
fn log_preserves_noncanonical_zone() {
    assert_log_date_parity("1700000000 +0090");
}

#[test]
fn log_substitutes_epoch_for_malformed_date() {
    assert_log_date_parity("unknown");
}

#[test]
fn log_substitutes_epoch_for_negative_seconds() {
    assert_log_date_parity("-60 +0100");
}

#[test]
fn log_substitutes_epoch_for_explicit_plus_seconds() {
    assert_log_date_parity("+5 +0000");
}

fn assert_log_date_parity(date: &str) {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let tree = run(
        Command::new("git").args(["rev-parse", "HEAD^{tree}"]),
        scratch.path(),
        &repository,
        None,
    );
    let tree = String::from_utf8(tree.stdout).unwrap();
    let raw = format!(
        "tree {}\nauthor A <a@example.com> {date}\ncommitter C <c@example.com> 1700000000 +0000\n\nm\n",
        tree.trim()
    );
    let commit = run(
        Command::new("git").args([
            "hash-object",
            "-t",
            "commit",
            "-w",
            "--literally",
            "--stdin",
        ]),
        scratch.path(),
        &repository,
        Some(&raw),
    );
    assert!(commit.status.success());
    let commit = String::from_utf8(commit.stdout).unwrap();
    let ours = run(
        Command::new(env!("CARGO_BIN_EXE_girt")).args(["--git", "log", commit.trim()]),
        scratch.path(),
        &repository,
        None,
    );
    let expected = run(
        Command::new("git").args(["log", commit.trim()]),
        scratch.path(),
        &repository,
        None,
    );
    assert!(
        ours.status.success(),
        "{}",
        String::from_utf8_lossy(&ours.stderr)
    );
    assert!(expected.status.success());
    assert_eq!(ours.stdout, expected.stdout);
}

/// `object hash --path` converts as `git hash-object --path` does: no staged-blob rule, and
/// `core.safecrlf` only when writing.
#[test]
fn hash_with_path_matches_git_hash_object() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    let git = |args: &[&str], stdin: Option<&str>| {
        run(Command::new("git").args(args), home, &repository, stdin)
    };
    let girt = |args: &[&str]| {
        run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(args),
            home,
            &repository,
            None,
        )
    };
    git(&["init", "--quiet"], None);
    git(&["config", "core.autocrlf", "true"], None);
    fs::write(repository.join(".gitattributes"), "a text=auto\n").unwrap();
    let staged = git(&["hash-object", "-w", "--stdin"], Some("x\r\n"));
    let staged = String::from_utf8(staged.stdout).unwrap();
    let info = format!("100644,{},a", staged.trim());
    git(&["update-index", "--add", "--cacheinfo", &info], None);
    fs::write(repository.join("f"), "new\r\n").unwrap();
    let expected = git(&["hash-object", "--path=a", "f"], None);
    assert_eq!(
        girt(&["object", "hash", "--path", "a", "f"]).stdout,
        expected.stdout
    );

    git(&["config", "core.autocrlf", "input"], None);
    git(&["config", "core.safecrlf", "true"], None);
    fs::write(repository.join(".gitattributes"), "a text\n").unwrap();
    let expected = git(&["hash-object", "--path=a", "f"], None);
    assert!(expected.status.success());
    assert_eq!(
        girt(&["object", "hash", "--path", "a", "f"]).stdout,
        expected.stdout
    );
    assert!(
        !git(&["hash-object", "-w", "--path=a", "f"], None)
            .status
            .success()
    );
    assert!(
        !girt(&["object", "hash", "-w", "--path", "a", "f"])
            .status
            .success()
    );
}

/// `girt status --branch` prints the header line of `git status -sb` for each upstream state.
#[test]
fn status_branch_header_matches_git() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let git = |args: &[&str]| {
        let output = run(
            Command::new("git").args(args),
            scratch.path(),
            &repository,
            None,
        );
        assert!(output.status.success(), "git {args:?}");
        output.stdout
    };
    let header = |args: &[&str]| {
        let output = run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(args),
            scratch.path(),
            &repository,
            None,
        );
        assert!(output.status.success(), "girt {args:?}");
        output
            .stdout
            .split(|&b| b == b'\n')
            .next()
            .unwrap()
            .to_vec()
    };
    let compare = |state: &str| {
        let expected = git(&["status", "-sb", "-uno"]);
        let expected = expected.split(|&b| b == b'\n').next().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&header(&["status", "--branch"])),
            String::from_utf8_lossy(expected),
            "{state}"
        );
    };
    compare("no upstream");
    git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ]);
    git(&["config", "branch.main.remote", "origin"]);
    git(&["config", "branch.main.merge", "refs/heads/main"]);
    compare("gone");
    git(&["update-ref", "refs/remotes/origin/main", "main"]);
    compare("level");
    git(&["update-ref", "refs/remotes/origin/main", "first"]);
    compare("ahead");
    git(&["commit", "--quiet", "--allow-empty", "-m", "upstream"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["reset", "--quiet", "--soft", "first"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "local"]);
    compare("diverged");
    git(&["config", "branch.main.remote", "."]);
    git(&["config", "branch.main.merge", "refs/heads/main"]);
    compare("local upstream");
    git(&["config", "branch.main.merge", "refs/tags/v1"]);
    compare("annotated tag upstream");
    git(&["checkout", "--quiet", "--orphan", "unborn"]);
    git(&["config", "branch.unborn.remote", "."]);
    git(&["config", "branch.unborn.merge", "refs/heads/main"]);
    compare("unborn with upstream");
    git(&["checkout", "--quiet", "main"]);
    git(&["checkout", "--quiet", "--detach"]);
    compare("detached");
}

/// `girt history describe --dirty` and `--broken` append their marks when `git describe` does.
#[test]
fn describe_dirty_matches_git() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let run_both = |girt_args: &[&str], git_args: &[&str]| {
        let girt = run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(girt_args),
            scratch.path(),
            &repository,
            None,
        );
        let git = run(
            Command::new("git").args(git_args),
            scratch.path(),
            &repository,
            None,
        );
        (girt, git)
    };
    let compare = |state: &str| {
        for (girt_args, git_args) in [
            (
                &["history", "describe", "--dirty"][..],
                &["describe", "--dirty"][..],
            ),
            (
                &["history", "describe", "--dirty=.mod", "--long"][..],
                &["describe", "--dirty=.mod", "--long"][..],
            ),
            (
                &["history", "describe", "--broken"][..],
                &["describe", "--broken"][..],
            ),
        ] {
            let (girt, git) = run_both(girt_args, git_args);
            assert_eq!(
                String::from_utf8_lossy(&girt.stdout),
                String::from_utf8_lossy(&git.stdout),
                "{state} {git_args:?}: {}",
                String::from_utf8_lossy(&girt.stderr)
            );
        }
    };
    compare("clean");
    fs::write(repository.join("untracked.txt"), "untracked\n").unwrap();
    compare("untracked only");
    fs::write(repository.join("a.txt"), "modified\n").unwrap();
    compare("modified");
    let restore = run(
        Command::new("git").args(["checkout", "--", "a.txt"]),
        scratch.path(),
        &repository,
        None,
    );
    assert!(restore.status.success());
    let add = run(
        Command::new("git").args(["add", "untracked.txt"]),
        scratch.path(),
        &repository,
        None,
    );
    assert!(add.status.success());
    compare("staged");
    fs::write(repository.join(".git/index"), "junk\n").unwrap();
    let (girt, git) = run_both(
        &["history", "describe", "--broken"],
        &["describe", "--broken"],
    );
    assert_eq!(
        String::from_utf8_lossy(&girt.stdout),
        String::from_utf8_lossy(&git.stdout)
    );
    let (girt, _) = run_both(&["history", "describe", "--dirty", "HEAD"], &["describe"]);
    assert!(!girt.status.success());
}

/// Cases `git describe --dirty` does not count, and a resized file whose clean filter fails.
#[test]
fn describe_dirty_exceptions_match_git() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("repo");
    fixture(scratch.path(), &repository);
    let git = |args: &[&str]| {
        let output = run(
            Command::new("git").args(args),
            scratch.path(),
            &repository,
            None,
        );
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let compare = |state: &str| {
        for flag in ["--dirty", "--broken"] {
            let girt = run(
                Command::new(env!("CARGO_BIN_EXE_girt")).args(["history", "describe", flag]),
                scratch.path(),
                &repository,
                None,
            );
            let expected = run(
                Command::new("git").args(["describe", flag]),
                scratch.path(),
                &repository,
                None,
            );
            assert_eq!(
                String::from_utf8_lossy(&girt.stdout),
                String::from_utf8_lossy(&expected.stdout),
                "{state} {flag}: {}",
                String::from_utf8_lossy(&girt.stderr)
            );
        }
    };
    // An intent-to-add entry whose file was deleted.
    fs::write(repository.join("planned.txt"), "planned\n").unwrap();
    git(&["add", "-N", "planned.txt"]);
    fs::remove_file(repository.join("planned.txt")).unwrap();
    compare("deleted intent-to-add");
    git(&["rm", "--quiet", "--cached", "planned.txt"]);
    // A submodule whose only change is an untracked file.
    let sub = scratch.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let sub_git = |args: &[&str]| {
        let output = run(Command::new("git").args(args), scratch.path(), &sub, None);
        assert!(output.status.success(), "git {args:?}");
    };
    sub_git(&["init", "--quiet", "--initial-branch=main"]);
    fs::write(sub.join("s.txt"), "s\n").unwrap();
    sub_git(&["add", "s.txt"]);
    sub_git(&["commit", "--quiet", "-m", "sub"]);
    git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        sub.to_str().unwrap(),
        "sm",
    ]);
    git(&["commit", "--quiet", "-m", "add submodule"]);
    git(&["tag", "--annotate", "v2", "-m", "Version two"]);
    fs::write(repository.join("sm/untracked.txt"), "untracked\n").unwrap();
    compare("untracked file in submodule");
    // The same change in a submodule replaced by a repository with no commits.
    fs::remove_dir_all(repository.join("sm")).unwrap();
    git(&["init", "--quiet", "sm"]);
    fs::write(repository.join("sm/untracked.txt"), "untracked\n").unwrap();
    compare("untracked file in unborn submodule");
    // A size change with a failing required clean filter. girt and Git before 2.98 call the file
    // dirty from its size alone. Git 2.98 runs the filter, and only `--broken` survives that.
    fs::write(repository.join(".gitattributes"), "a.txt filter=probe\n").unwrap();
    git(&["add", ".gitattributes"]);
    git(&["commit", "--quiet", "-m", "filter"]);
    git(&["tag", "--annotate", "v3", "-m", "Version three"]);
    git(&["config", "filter.probe.clean", "false"]);
    git(&["config", "filter.probe.required", "true"]);
    fs::write(repository.join("a.txt"), "a much longer replacement line\n").unwrap();
    for (flag, since_2_98) in [
        ("--dirty", (Some(128), "")),
        ("--broken", (Some(0), "v3-dirty\n")),
    ] {
        let girt = run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(["history", "describe", flag]),
            scratch.path(),
            &repository,
            None,
        );
        let git = run(
            Command::new("git").args(["describe", flag]),
            scratch.path(),
            &repository,
            None,
        );
        let dirty = (Some(0), "v3-dirty\n");
        let expected = if git_at_least(2, 98) {
            since_2_98
        } else {
            dirty
        };
        let result = |output: &Output| {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            (output.status.code(), stdout)
        };
        assert_eq!(result(&git), (expected.0, expected.1.into()), "git {flag}");
        assert_eq!(result(&girt), (dirty.0, dirty.1.into()), "girt {flag}");
    }
}

/// Replace references and grafts change `log`, `history` and `object` output as they change Git's,
/// and `--no-replace-objects` restores stored history.
#[test]
fn replace_refs_and_grafts_match_git() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    let git = |args: &[&str]| {
        let output = run(Command::new("git").args(args), home, &repository, None);
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let girt = |args: &[&str]| {
        let output = run(
            Command::new(env!("CARGO_BIN_EXE_girt")).args(args),
            home,
            &repository,
            None,
        );
        assert!(
            output.status.success(),
            "girt {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    for message in ["c1", "c2", "c3"] {
        git(&["commit", "--quiet", "--allow-empty", "-m", message]);
    }
    git(&["checkout", "--quiet", "--orphan", "old"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "o1"]);
    git(&["checkout", "--quiet", "main"]);
    git(&["replace", "--graft", "main~1", "old"]);
    let c2 = git(&["--no-replace-objects", "rev-parse", "main~1"]);
    let c2 = c2.trim();

    for args in [
        &["log"][..],
        &["--no-replace-objects", "log", "--oneline"],
        &["cat-file", "-p", c2],
        &["log", "--oneline", "main~2"],
        &["cat-file", "-p", "main~2"],
    ] {
        let girt_args = match args {
            ["cat-file", _, id] => vec!["--git", "object", "show", id],
            _ => [&["--git"][..], args].concat(),
        };
        assert_eq!(girt(&girt_args), git(args), "{args:?}");
    }
    assert_eq!(girt(&["history", "count", "main"]), "3\n");
    assert_eq!(
        girt(&["history", "count", "main...old"]),
        git(&["rev-list", "--count", "main...old"])
    );
    assert_eq!(
        girt(&["--no-replace-objects", "history", "count", "main"]),
        "3\n"
    );
    assert_eq!(
        girt(&["history", "merge-base", "main", "old"]),
        git(&["merge-base", "main", "old"])
    );
    let batch = run(
        Command::new("git").args(["cat-file", "--batch-check"]),
        home,
        &repository,
        Some(&format!("{c2}\n")),
    );
    assert_eq!(girt(&["object", "info", c2]).as_bytes(), batch.stdout);

    fs::write(repository.join(".git/info/grafts"), format!("{c2}\n")).unwrap();
    let mut no_advice = Command::new("git");
    no_advice.args([
        "-c",
        "advice.graftFileDeprecated=false",
        "--no-replace-objects",
        "log",
        "--oneline",
    ]);
    let expected = run(&mut no_advice, home, &repository, None).stdout;
    assert_eq!(
        girt(&["--git", "--no-replace-objects", "log", "--oneline"]).as_bytes(),
        expected
    );
}
