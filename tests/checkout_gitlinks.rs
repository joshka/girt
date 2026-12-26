//! Checkout preserves external commit links without entering child repositories.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/layout_git.rs"]
mod oracle;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix {
    use std::path::Path;

    use girt::config::ConfigInputs;
    use girt::reset::{ResetMode, ResetOptions};
    use girt::{ObjectId, Repository, Signature, submodule, workflow};
    use rstest::rstest;

    use crate::oracle;

    fn git(root: &Path, args: &[&str]) -> Vec<u8> {
        let mut all = vec!["-c", "protocol.file.allow=always"];
        all.extend_from_slice(args);
        oracle::git(root, &all, b"")
    }
    #[test]
    fn ordinary_clone_and_new_child_keep_gitlinks_as_empty_directories() {
        for format in ["sha1", "sha256"] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let leaf = root.join("leaf");
            let middle = root.join("middle");
            let top = root.join("top");
            for path in [&leaf, &middle, &top] {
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
                std::fs::write(path.join("file"), b"content\n").unwrap();
                git(path, &["add", "."]);
                git(path, &["commit", "-qm", "initial"]);
            }
            for (parent, child) in [(&middle, &leaf), (&top, &middle)] {
                git(
                    parent,
                    &[
                        "submodule",
                        "add",
                        "--name",
                        "math",
                        &format!("file://{}", child.display()),
                        "vendor/lib",
                    ],
                );
                git(parent, &["commit", "-qam", "submodule"]);
            }
            let environment = workflow::Environment::default()
                .with_current_dir(root)
                .with("GIT_ALLOW_PROTOCOL", "file");
            let outcome = workflow::clone_with(
                &format!("file://{}", middle.display()),
                root.join("copy"),
                &workflow::CloneOptions::default(),
                &ConfigInputs::default(),
                &environment,
                &mut workflow::NoCallbacks,
            )
            .unwrap();
            assert!(outcome.checkout.unwrap().index_published);
            git(
                root,
                &[
                    "clone",
                    "-q",
                    &format!("file://{}", middle.display()),
                    root.join("comparison").to_str().unwrap(),
                ],
            );
            assert_eq!(
                git(&root.join("copy"), &["ls-files", "--stage"]),
                git(&root.join("comparison"), &["ls-files", "--stage"])
            );
            assert!(
                std::fs::read_dir(root.join("copy/vendor/lib"))
                    .unwrap()
                    .next()
                    .is_none()
            );
            assert!(git(&root.join("copy"), &["status", "--porcelain"]).is_empty());

            git(
                root,
                &[
                    "clone",
                    "-q",
                    top.to_str().unwrap(),
                    root.join("parent").to_str().unwrap(),
                ],
            );
            let parent = Repository::open(root.join("parent")).unwrap();
            let modules = submodule::Modules::read(
                &parent,
                &parent.objects().unwrap(),
                submodule::Source::Worktree,
            )
            .unwrap()
            .unwrap();
            let definition = modules.get(b"math").unwrap();
            definition
                .plan_init(parent.config(), top.to_str().unwrap().as_bytes())
                .unwrap()
                .apply(&parent)
                .unwrap();
            let parent = Repository::open(root.join("parent")).unwrap();
            let index = parent.read_index(Default::default()).unwrap().unwrap();
            let recorded = index
                .entries()
                .iter()
                .find(|e| e.path == b"vendor/lib")
                .unwrap()
                .id;
            let plan = definition
                .plan_update(parent.config(), recorded, submodule::Commands::Refuse)
                .unwrap();
            let person = Signature {
                name: b"Writer".to_vec(),
                email: b"a@example.com".to_vec(),
                seconds: 1_700_000_000,
                offset: girt::ZoneOffset::UTC,
            };
            plan.populate(
                &parent,
                &submodule::UpdateOptions::new(person).with_environment(environment),
                &mut workflow::NoCallbacks,
            )
            .unwrap();
            let child = root.join("parent/vendor/lib");
            assert!(
                std::fs::read_dir(child.join("vendor/lib"))
                    .unwrap()
                    .next()
                    .is_none()
            );
            assert_eq!(
                git(&child, &["ls-files", "--stage"]),
                git(&root.join("comparison"), &["ls-files", "--stage"])
            );
            assert!(git(&root.join("parent"), &["status", "--porcelain"]).is_empty());
        }
    }

    /// `added`, `moved` and `removed` change only the gitlink; `edited` changes only a file beside
    /// it. The child's commit and content never matter to the parent.
    #[rstest]
    #[case::unchanged_empty("linked", Child::Empty, "edited")]
    #[case::unchanged_populated("linked", Child::Populated, "edited")]
    #[case::unchanged_dirty("linked", Child::Dirty, "edited")]
    #[case::moved_missing("linked", Child::Missing, "moved")]
    #[case::moved_empty("linked", Child::Empty, "moved")]
    #[case::moved_populated("linked", Child::Populated, "moved")]
    #[case::moved_dirty("linked", Child::Dirty, "moved")]
    #[case::removed_missing("linked", Child::Missing, "plain")]
    #[case::removed_empty("linked", Child::Empty, "plain")]
    #[case::removed_populated("linked", Child::Populated, "plain")]
    #[case::removed_dirty("linked", Child::Dirty, "plain")]
    #[case::added_missing("plain", Child::Missing, "linked")]
    #[case::added_empty("plain", Child::Empty, "linked")]
    #[case::added_populated("plain", Child::Populated, "linked")]
    #[case::to_file_missing("linked", Child::Missing, "file")]
    #[case::to_file_empty("linked", Child::Empty, "file")]
    #[case::to_directory_missing("linked", Child::Missing, "directory")]
    #[case::to_directory_empty("linked", Child::Empty, "directory")]
    #[case::from_file("file", Child::AsCheckedOut, "linked")]
    #[case::from_directory("directory", Child::AsCheckedOut, "linked")]
    fn gitlink_transitions_match_git(
        #[values("sha1", "sha256")] format: &str,
        #[case] from: &str,
        #[case] child: Child,
        #[case] to: &str,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let (expected, checkout, reset) = (
            directory.path().join("git"),
            directory.path().join("checkout"),
            directory.path().join("reset"),
        );
        for root in [&expected, &checkout, &reset] {
            superproject(root, format, from);
            child.create(&root.join("sub"));
        }

        git(&expected, &["checkout", "-q", to]);
        let repository = Repository::open(&checkout).unwrap();
        let report = repository
            .checkout_tree(Some(tree(&checkout, from)), Some(tree(&checkout, to)))
            .unwrap();
        // Checkout leaves HEAD alone; move it so that status compares the same commits.
        git(
            &checkout,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{to}")],
        );
        let repository = Repository::open(&reset).unwrap();
        repository
            .reset(
                commit(&reset, to),
                ResetMode::Hard,
                &ResetOptions::new(person(), to),
            )
            .unwrap();

        assert!(report.index_published);
        assert_eq!(state(&checkout), state(&expected));
        assert_eq!(state(&reset).files, state(&expected).files);
        assert_eq!(state(&reset).index, state(&expected).index);
    }

    /// Git deletes the child in the first case, uncommitted work included, and writes the
    /// superproject's files among the child's in the second.
    #[rstest]
    #[case::file("file")]
    #[case::directory("directory")]
    fn populated_child_is_never_replaced(
        #[case] to: &str,
        #[values(Child::Dirty, Child::WithoutRepository)] child: Child,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        superproject(&root, "sha1", "linked");
        child.create(&root.join("sub"));
        let before = state(&root);
        let repository = Repository::open(&root).unwrap();

        let checkout = repository
            .checkout_tree(Some(tree(&root, "linked")), Some(tree(&root, to)))
            .unwrap_err();
        let reset = repository.reset(
            commit(&root, to),
            ResetMode::Hard,
            &ResetOptions::new(person(), to),
        );

        assert!(checkout.report.applied.is_empty());
        assert!(reset.is_err());
        assert_eq!(state(&root), before);
    }

    #[test]
    fn file_replacing_a_child_is_a_local_change() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        superproject(&root, "sha1", "linked");
        std::fs::remove_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub"), "notes\n").unwrap();
        let repository = Repository::open(&root).unwrap();

        let failure = repository
            .checkout_tree(Some(tree(&root, "linked")), Some(tree(&root, "moved")))
            .unwrap_err();

        assert!(failure.report.applied.is_empty());
        assert_eq!(std::fs::read(root.join("sub")).unwrap(), b"notes\n");
    }

    /// A conflict between a file and a submodule never permits deleting the file on disk, whichever
    /// entry comes last and even when their names differ only in case.
    #[rstest]
    #[case::same_name("sub", "sub")]
    #[case::submodule_first("sub", "Sub")]
    #[case::file_first("Sub", "sub")]
    fn file_at_a_conflicted_gitlink_is_kept(
        #[case] file: &str,
        #[case] submodule: &str,
        #[values(ResetMode::Hard, ResetMode::Merge)] mode: ResetMode,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        superproject(&root, "sha1", "file");
        git(&root, &["config", "core.ignoreCase", "true"]);
        let blob = rev_parse(&root, "HEAD:sub");
        let link = "1".repeat(40);
        update_index(
            &root,
            &format!("0 {link}\tsub\n100644 {blob} 1\t{file}\n160000 {link} 2\t{submodule}\n"),
        );
        std::fs::write(root.join("sub"), "notes\n").unwrap();
        let before = state(&root);

        let result = Repository::open(&root).unwrap().reset(
            commit(&root, "plain"),
            mode,
            &ResetOptions::new(person(), "plain"),
        );

        assert!(result.is_err());
        assert_eq!(state(&root), before);
    }

    /// The staged submodule is in neither commit, so a keep reset does not otherwise look at it.
    #[rstest]
    #[case::empty(Child::Empty, true, "inner\n")]
    #[case::populated(Child::WithoutRepository, false, "notes\n")]
    fn keep_reset_uses_a_staged_gitlink_directory_only_when_empty(
        #[case] child: Child,
        #[case] succeeds: bool,
        #[case] content: &str,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        superproject(&root, "sha1", "plain");
        update_index(&root, &format!("160000 {}\tsub\n", "1".repeat(40)));
        child.create(&root.join("sub"));

        let result = Repository::open(&root).unwrap().reset(
            commit(&root, "directory"),
            ResetMode::Keep,
            &ResetOptions::new(person(), "directory"),
        );

        assert_eq!(result.is_ok(), succeeds, "{result:?}");
        assert_eq!(
            std::fs::read_to_string(root.join("sub/inner")).unwrap(),
            content
        );
    }

    #[rstest]
    #[case::keep(ResetMode::Keep, "--keep")]
    #[case::merge(ResetMode::Merge, "--merge")]
    fn selective_resets_leave_populated_children_like_git(
        #[case] mode: ResetMode,
        #[case] option: &str,
        #[values("moved", "plain")] to: &str,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let (expected, actual) = (directory.path().join("git"), directory.path().join("girt"));
        for root in [&expected, &actual] {
            superproject(root, "sha1", "linked");
            Child::Dirty.create(&root.join("sub"));
        }

        git(&expected, &["reset", "-q", option, to]);
        let repository = Repository::open(&actual).unwrap();
        repository
            .reset(commit(&actual, to), mode, &ResetOptions::new(person(), to))
            .unwrap();

        assert_eq!(state(&actual), state(&expected));
    }

    /// Applies `git update-index --index-info` lines, which can record conflict stages.
    fn update_index(root: &Path, entries: &str) {
        let input = root.join(".git/index-info");
        std::fs::write(&input, entries).unwrap();
        let status = std::process::Command::new("git")
            .current_dir(root)
            .args(["update-index", "--index-info"])
            .stdin(std::fs::File::open(&input).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Creates branches that differ in what they hold at `sub`, and checks out `branch`.
    fn superproject(root: &Path, format: &str, branch: &str) {
        std::fs::create_dir(root).unwrap();
        git(
            root,
            &[
                "init",
                "-q",
                "-b",
                "plain",
                &format!("--object-format={format}"),
            ],
        );
        std::fs::write(root.join("file"), "first\n").unwrap();
        git(root, &["add", "file"]);
        git(root, &["commit", "-qm", "plain"]);

        let digits = if format == "sha1" { 40 } else { 64 };
        let link = |digit: &str| format!("160000,{},sub", digit.repeat(digits));
        git(root, &["checkout", "-qb", "linked"]);
        git(root, &["update-index", "--add", "--cacheinfo", &link("1")]);
        git(root, &["commit", "-qm", "linked"]);
        git(root, &["checkout", "-qb", "moved"]);
        git(root, &["update-index", "--cacheinfo", &link("2")]);
        git(root, &["commit", "-qm", "moved"]);
        git(root, &["checkout", "-qb", "edited", "linked"]);
        std::fs::write(root.join("file"), "second\n").unwrap();
        git(root, &["commit", "-qam", "edited"]);

        git(root, &["checkout", "-qb", "file", "plain"]);
        std::fs::write(root.join("sub"), "file\n").unwrap();
        git(root, &["add", "sub"]);
        git(root, &["commit", "-qm", "file"]);
        git(root, &["checkout", "-qb", "directory", "plain"]);
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/inner"), "inner\n").unwrap();
        git(root, &["add", "sub"]);
        git(root, &["commit", "-qm", "directory"]);

        git(root, &["checkout", "-q", branch]);
    }

    /// What the working tree holds at the submodule's path before the operation.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Child {
        AsCheckedOut,
        Missing,
        Empty,
        Populated,
        Dirty,
        /// Files that are not in a nested repository, one of them where `directory` has a file.
        WithoutRepository,
    }

    impl Child {
        fn create(self, path: &Path) {
            if self == Self::AsCheckedOut {
                return;
            }
            let _ = std::fs::remove_dir(path);
            if self == Self::Missing {
                return;
            }
            std::fs::create_dir(path).unwrap();
            if self == Self::Empty {
                return;
            }
            if self == Self::WithoutRepository {
                std::fs::write(path.join("inner"), "notes\n").unwrap();
                return;
            }
            git(path, &["init", "-q"]);
            std::fs::write(path.join("code"), "committed\n").unwrap();
            git(path, &["add", "code"]);
            git(path, &["commit", "-qm", "child"]);
            if self == Self::Dirty {
                std::fs::write(path.join("code"), "uncommitted\n").unwrap();
                std::fs::write(path.join("notes"), "untracked\n").unwrap();
            }
        }
    }

    #[derive(Debug, PartialEq)]
    struct State {
        index: String,
        status: String,
        /// Every file and directory outside `.git`, with file contents.
        files: Vec<(String, Option<Vec<u8>>)>,
    }

    fn state(root: &Path) -> State {
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let mut files = Vec::new();
        list(root, "", &mut files);
        files.sort();
        State {
            index: text(git(root, &["ls-files", "--stage"])),
            status: text(git(root, &["status", "--porcelain"])),
            files,
        }
    }

    fn list(directory: &Path, prefix: &str, files: &mut Vec<(String, Option<Vec<u8>>)>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_str().unwrap());
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                files.push((name.clone(), None));
                list(&entry.path(), &format!("{name}/"), files);
            } else {
                files.push((name, Some(std::fs::read(entry.path()).unwrap())));
            }
        }
    }

    fn commit(root: &Path, branch: &str) -> ObjectId {
        rev_parse(root, branch)
    }

    fn tree(root: &Path, branch: &str) -> ObjectId {
        rev_parse(root, &format!("{branch}^{{tree}}"))
    }

    fn rev_parse(root: &Path, revision: &str) -> ObjectId {
        String::from_utf8(git(root, &["rev-parse", revision]))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn person() -> Signature {
        Signature {
            name: b"Writer".to_vec(),
            email: b"a@example.com".to_vec(),
            seconds: 1_700_000_000,
            offset: girt::ZoneOffset::UTC,
        }
    }
}
