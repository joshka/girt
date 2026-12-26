//! Revision and range resolution compared with `git rev-parse` and `git rev-list` on repositories
//! written by Git.

use std::path::Path;
use std::process::Command;

#[path = "support/git_version.rs"]
mod git_version;
#[path = "support/short_ids_git.rs"]
mod short_ids_git;

use girt::revision::{Range, Resolver, Revision, RevisionError};
use girt::{HistoryLimits, ObjectId, PackLimits, Repository};
use git_version::git_at_least;
use rstest::rstest;

fn git(directory: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", directory.join("absent-config"))
        .env("GIT_AUTHOR_NAME", "Rev Author")
        .env("GIT_AUTHOR_EMAIL", "rev@example.com")
        .env("GIT_COMMITTER_NAME", "Rev Author")
        .env("GIT_COMMITTER_EMAIL", "rev@example.com")
        .env("GIT_AUTHOR_DATE", "@1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "@1700000000 +0000")
        .args(args)
        .output()
        .expect("git is required for revision parity tests");
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

fn must(directory: &Path, args: &[&str]) -> String {
    git(directory, args).unwrap_or_else(|| panic!("git {args:?} failed"))
}

/// A history with a merge, annotated tags, nested paths, a remote-tracking upstream, a local
/// upstream and several reflog entries.
fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    must(path, &["init", "-q", "-b", "main", "."]);
    let commit = |name: &str, contents: &str| {
        std::fs::create_dir_all(path.join("dir/sub")).unwrap();
        std::fs::write(path.join("dir/sub").join(name), contents).unwrap();
        must(path, &["add", "-A"]);
        must(path, &["commit", "-q", "-m", name]);
    };
    commit("a", "one");
    commit("b", "two");
    must(path, &["tag", "-a", "-m", "release", "v1", "HEAD"]);
    must(path, &["tag", "-a", "-m", "nested", "v1-outer", "v1"]);
    must(path, &["tag", "light", "HEAD~1"]);
    must(path, &["checkout", "-q", "-b", "topic", "HEAD~1"]);
    commit("t", "topic");
    commit("u", "topic two");
    must(path, &["checkout", "-q", "main"]);
    commit("c", "three");
    must(
        path,
        &["merge", "-q", "--no-ff", "-m", "merge topic", "topic"],
    );
    commit("d", "four");
    // A remote-tracking upstream written directly, as a fetch would leave it.
    let upstream = must(path, &["rev-parse", "HEAD~2"]);
    must(path, &["update-ref", "refs/remotes/origin/main", &upstream]);
    must(
        path,
        &["remote", "add", "origin", "https://example.invalid/r.git"],
    );
    must(path, &["config", "branch.main.remote", "origin"]);
    must(path, &["config", "branch.main.merge", "refs/heads/main"]);
    must(path, &["config", "branch.topic.remote", "."]);
    must(path, &["config", "branch.topic.merge", "refs/heads/main"]);
    // A name that is both a tag and a branch: tags win.
    must(path, &["branch", "both", "HEAD~1"]);
    must(path, &["tag", "both", "topic"]);
    must(path, &["update-ref", "ORIG_HEAD", "topic"]);
    root
}

// Boxed: the error is larger on Windows, where clippy's `result_large_err` applies.
fn resolve(repository: &Repository, text: &str) -> Result<ObjectId, Box<RevisionError>> {
    let objects = repository.objects_with(PackLimits::default()).unwrap();
    let resolver = Resolver::new(repository, &objects)?;
    let revision = text.parse::<Revision>().map_err(RevisionError::from)?;
    Ok(resolver.resolve(&revision)?)
}

#[test]
fn single_revisions_match_git_rev_parse() {
    let root = fixture();
    let path = root.path();
    let repository = Repository::discover(path).unwrap();
    let head = must(path, &["rev-parse", "HEAD"]);
    for text in [
        "HEAD",
        "@",
        head.as_str(),
        "main",
        "refs/heads/main",
        "heads/main",
        "topic",
        "origin/main",
        "origin",
        "v1",
        "v1-outer",
        "tags/v1",
        "light",
        "both",
        "HEAD~",
        "HEAD~0",
        "HEAD^0",
        "HEAD~2",
        "HEAD^",
        "HEAD^^2",
        "HEAD~1^2~1",
        "@~3",
        "v1^{}",
        "v1-outer^{}",
        "v1-outer^{tag}",
        "v1^{commit}",
        "v1-outer~1",
        "v1^{tree}",
        "HEAD^{tree}",
        "HEAD^{object}",
        "HEAD:",
        "HEAD:dir",
        "HEAD:dir/sub/a",
        "HEAD:dir//sub/",
        "HEAD:dir/sub/",
        "HEAD:dir/sub/a/",
        "HEAD:/",
        "HEAD:/dir",
        "HEAD:dir/./sub",
        "v1:dir/sub/b",
        "HEAD~1^2:dir/sub/t",
        "HEAD:dir/sub/a^{blob}",
        "HEAD@{0}",
        "HEAD@{1}",
        "HEAD@{3}",
        "main@{0}",
        "main@{2}",
        "@{1}",
        "@{1}~1",
        "@{u}",
        "@{upstream}",
        "main@{U}",
        "topic@{u}",
        "@{push}",
        // Failures Git and girt must agree on.
        "missing",
        "HEAD~20",
        "HEAD^3",
        "HEAD:nope",
        "HEAD:dir/sub/a/deeper",
        "HEAD^{blob}",
        "v1^{tag}^{tree}^{tag}",
        "main@{99}",
        "both@{u}",
    ] {
        let expected = git(path, &["rev-parse", "--verify", "-q", text]);
        let actual = resolve(&repository, text);
        match (&expected, &actual) {
            (Some(expected), Ok(actual)) => {
                assert_eq!(&actual.to_string(), expected, "{text}");
            }
            (None, Err(error)) => assert!(
                !matches!(
                    **error,
                    RevisionError::Unsupported(_) | RevisionError::Parse(_)
                ),
                "{text}: {error}"
            ),
            _ => panic!("{text}: git {expected:?}, girt {actual:?}"),
        }
    }
}

#[test]
fn detached_head_reflog_matches_git() {
    let root = fixture();
    let path = root.path();
    must(path, &["checkout", "-q", "--detach", "HEAD~1"]);
    let repository = Repository::discover(path).unwrap();
    for text in ["@{1}", "@{0}", "HEAD@{2}", "@{u}"] {
        let expected = git(path, &["rev-parse", "--verify", "-q", text]);
        let actual = resolve(&repository, text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
}

#[test]
fn push_destination_defaults_to_the_only_remote() {
    let root = fixture();
    let path = root.path();
    must(path, &["config", "--unset", "branch.main.remote"]);
    must(path, &["config", "push.default", "current"]);
    let repository = Repository::discover(path).unwrap();
    let expected = git(path, &["rev-parse", "--verify", "-q", "@{push}"]);
    assert!(expected.is_some());
    let actual = resolve(&repository, "@{push}")
        .ok()
        .map(|id| id.to_string());
    assert_eq!(actual, expected);
}

#[test]
fn resolve_to_tag_keeps_annotated_tags() {
    let root = fixture();
    let repository = Repository::discover(root.path()).unwrap();
    let objects = repository.objects_with(PackLimits::default()).unwrap();
    let resolver = Resolver::new(&repository, &objects).unwrap();
    let tag = resolver
        .resolve_to(&"v1".parse().unwrap(), girt::ObjectKind::Tag)
        .unwrap();
    assert_eq!(tag.to_string(), must(root.path(), &["rev-parse", "v1"]));
    assert!(
        resolver
            .resolve_to(&"light".parse().unwrap(), girt::ObjectKind::Tag)
            .is_err()
    );
}

#[test]
fn push_destination_follows_push_default() {
    let root = fixture();
    let path = root.path();
    must(path, &["update-ref", "refs/remotes/fork/main", "topic"]);
    must(
        path,
        &["remote", "add", "fork", "https://example.invalid/f.git"],
    );
    for (key, value) in [
        ("remote.pushDefault", "fork"),
        ("push.default", "current"),
        ("push.default", "upstream"),
        ("push.default", "nothing"),
        ("push.default", "simple"),
        ("remote.pushDefault", "origin"),
        ("branch.main.merge", "refs/heads/other"),
    ] {
        must(path, &["config", key, value]);
        let repository = Repository::discover(path).unwrap();
        for text in ["@{push}", "main@{push}"] {
            let mut expected = git(path, &["rev-parse", "--verify", "-q", text]);
            // The upstream is on `origin`, so `simple` (the default) has no single destination on
            // `fork`. Git 2.98 answers with the branch of the same name there; girt doesn't.
            let simple_to_fork =
                matches!((key, value), ("remote.pushDefault", "fork") | (_, "simple"));
            if simple_to_fork && git_at_least(2, 98) {
                assert_eq!(expected.take(), Some(must(path, &["rev-parse", "topic"])));
            }
            assert_eq!(
                resolve(&repository, text).ok().map(|id| id.to_string()),
                expected,
                "{key}={value} {text}"
            );
        }
    }
}

#[test]
fn ranges_match_git_rev_list_counts() {
    let root = fixture();
    let path = root.path();
    let repository = Repository::discover(path).unwrap();
    let objects = repository.objects_with(PackLimits::default()).unwrap();
    let resolver = Resolver::new(&repository, &objects).unwrap();
    for args in [
        &["HEAD"][..],
        &["topic..main"],
        &["main..topic"],
        &["main...topic"],
        &["topic...main"],
        &["..topic"],
        &["topic.."],
        &["main", "^topic"],
        &["main", "topic", "^v1"],
        &["v1-outer..HEAD"],
    ] {
        let ranges: Vec<Range> = args.iter().map(|arg| arg.parse().unwrap()).collect();
        let selection = resolver.select(&ranges).unwrap();
        let excluded: std::collections::HashSet<_> = objects
            .walk_with(&selection.exclude, HistoryLimits::trusted())
            .unwrap()
            .into_iter()
            .collect();
        let count = objects
            .walk_with(&selection.include, HistoryLimits::trusted())
            .unwrap()
            .into_iter()
            .filter(|id| !excluded.contains(id))
            .count();
        let mut git_args = vec!["rev-list", "--count"];
        git_args.extend_from_slice(args);
        assert_eq!(count.to_string(), must(path, &git_args), "{args:?}");
    }
}

/// Parent shorthands name the commits `git rev-parse` prints, for an octopus merge, an ordinary
/// commit and a root.
#[rstest]
fn parent_shorthands_match_git_rev_parse(#[values("sha1", "sha256")] format: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    octopus(path, format);
    let repository = Repository::discover(path).unwrap();
    let objects = repository.objects().unwrap();
    let resolver = Resolver::new(&repository, &objects).unwrap();

    for text in [
        "main^@",
        "main^!",
        "main^-",
        "main^-1",
        "main^-2",
        "main^-02",
        "main^-3",
        "main~1^@",
        "main~1^!",
        "main~1^-",
        "main^2^@",
        "@^!",
        "v1^@",
        "v1^!",
        "v1^-2",
        "root^@",
        "root^!",
        // Failures Git and girt must agree on.
        "main^-4",
        "root^-",
        "missing^@",
        "missing^!",
        "main^{tree}^!",
    ] {
        let expected = git(path, &["rev-parse", text]);
        let selection = resolver.select(&[text.parse().unwrap()]).ok();
        let actual = selection.map(|selection| {
            let include = selection.include.iter().map(ToString::to_string);
            let exclude = selection.exclude.iter().map(|id| format!("^{id}"));
            include.chain(exclude).collect::<Vec<_>>()
        });
        // rev-parse prints an annotated tag where the selection holds its commit.
        let tag = must(path, &["rev-parse", "v1"]);
        let commit = must(path, &["rev-parse", "v1^{}"]);
        let expected = expected.map(|lines| {
            let lines = lines.replace(&tag, &commit);
            lines.lines().map(str::to_owned).collect::<Vec<_>>()
        });
        assert_eq!(actual, expected, "{text}");
    }
}

/// A shallow boundary has no parents to name.
#[test]
fn parent_shorthands_stop_at_shallow_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    octopus(path, "sha1");
    let boundary = must(path, &["rev-parse", "main~1"]);
    std::fs::write(path.join(".git/shallow"), format!("{boundary}\n")).unwrap();
    let repository = Repository::discover(path).unwrap();
    let objects = repository.objects().unwrap();
    let resolver = Resolver::new(&repository, &objects).unwrap();

    let only = resolver.select(&["main~1^!".parse().unwrap()]).unwrap();
    assert_eq!(only.include, [boundary.parse().unwrap()]);
    assert_eq!(only.exclude, []);
    assert!(resolver.select(&["main~1^-".parse().unwrap()]).is_err());
}

/// The parser refuses `rev^-0`, but callers can construct it.
#[test]
fn parent_zero_is_an_error() {
    let root = fixture();
    let repository = Repository::discover(root.path()).unwrap();
    let objects = repository.objects().unwrap();
    let resolver = Resolver::new(&repository, &objects).unwrap();
    let range = Range::WithoutParent {
        revision: Revision::head(),
        parent: 0,
    };

    let error = resolver.select(&[range]).err().unwrap();

    assert!(matches!(error, RevisionError::NoParent { parent: 0, .. }));
}

/// A checkout name that is not UTF-8 must not match a tag named like its lossy rendering.
#[test]
fn undecodable_previous_checkout_is_not_found() {
    let root = fixture();
    let path = root.path();
    must(path, &["tag", "bad\u{fffd}"]);
    let mut log = std::fs::read(path.join(".git/logs/HEAD")).unwrap();
    let id = must(path, &["rev-parse", "HEAD"]);
    log.extend(format!("{id} {id} A <a@example.com> 1 +0000\tcheckout: moving from ").bytes());
    log.extend(b"bad\xff to main\n");
    std::fs::write(path.join(".git/logs/HEAD"), log).unwrap();
    let repository = Repository::discover(path).unwrap();

    let error = resolve(&repository, "@{-1}").unwrap_err();

    assert!(matches!(*error, RevisionError::NotFound(_)), "{error}");
}

#[rstest]
fn previous_checkouts_match_git_rev_parse(#[values("sha1", "sha256")] format: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    octopus(path, format);
    must(path, &["branch", "gone"]);
    // A branch named like the separator in the log message, a detached commit, a branch deleted
    // since, and a branch that has moved since.
    must(path, &["branch", "to"]);
    for name in ["to", "main", "gone", "main~1", "topic", "main"] {
        must(path, &["checkout", "-q", name, "--"]);
    }
    must(path, &["branch", "-D", "gone"]);
    must(path, &["branch", "-f", "topic", "root"]);
    // A tag with a branch's name wins, as for the name itself.
    must(path, &["tag", "to", "root"]);
    let repository = Repository::discover(path).unwrap();

    for text in [
        "@{-1}",
        "@{-2}",
        "@{-3}",
        "@{-4}",
        "@{-5}",
        "@{-6}",
        "@{-01}",
        "@{-2}~0",
        "@{-1}^{tree}",
        "@{-4}:base",
        "@{-99}",
    ] {
        let expected = git(path, &["rev-parse", "--verify", "-q", text]);
        let actual = resolve(&repository, text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
    let error = resolve(&repository, "@{-99}").unwrap_err();
    assert!(
        matches!(*error, RevisionError::TooFewCheckouts { requested: 99, .. }),
        "{error}"
    );
}

#[rstest]
fn index_paths_match_git_rev_parse(#[values("sha1", "sha256")] format: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    octopus(path, format);
    let commit = |contents: &str| {
        std::fs::write(path.join("conflict"), contents).unwrap();
        must(path, &["add", "conflict"]);
        must(path, &["commit", "-q", "-m", contents]);
    };
    commit("ancestor");
    must(path, &["checkout", "-q", "-b", "theirs"]);
    commit("theirs");
    must(path, &["checkout", "-q", "main"]);
    commit("ours");
    assert!(git(path, &["merge", "-q", "theirs"]).is_none());
    // Names that look like stage syntax, some of which Windows cannot store as files.
    let blob = must(path, &["rev-parse", "main:base"]);
    for name in ["1:x", ":colon", "2", "dir/file"] {
        let entry = format!("100644,{blob},{name}");
        must(path, &["update-index", "--add", "--cacheinfo", &entry]);
    }
    let repository = Repository::discover(path).unwrap();

    for text in [
        ":base",
        ":0:base",
        ":1:base",
        ":dir/file",
        ":1:conflict",
        ":2:conflict",
        ":3:conflict",
        ":conflict",
        ":0:conflict",
        ":4:conflict",
        ":0:1:x",
        ":1:x",
        "::colon",
        ":2",
        ":0:2",
        ":dir",
        ":dir/",
        ":dir//file",
        ":base~0",
        ":nope",
    ] {
        let expected = git(path, &["rev-parse", "--verify", "-q", text]);
        let actual = resolve(&repository, text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
    let error = resolve(&repository, ":conflict").unwrap_err();
    assert!(
        matches!(*error, RevisionError::NotInIndex { .. }),
        "{error}"
    );
}

#[test]
fn index_paths_expand_sparse_directories() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    must(path, &["init", "-q", "."]);
    for name in ["kept/a", "hidden/b"] {
        std::fs::create_dir_all(path.join(name).parent().unwrap()).unwrap();
        std::fs::write(path.join(name), name).unwrap();
    }
    must(path, &["add", "."]);
    must(path, &["commit", "-q", "-m", "files"]);
    must(
        path,
        &["sparse-checkout", "set", "--cone", "--sparse-index", "kept"],
    );
    let repository = Repository::discover(path).unwrap();

    for text in [":kept/a", ":hidden/b", ":hidden", ":hidden/"] {
        let expected = git(path, &["rev-parse", "--verify", "-q", text]);
        let actual = resolve(&repository, text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
}

/// Without an index every path is absent, which is not a failure to read one.
#[test]
fn index_paths_are_absent_from_a_bare_repository() {
    let root = tempfile::tempdir().unwrap();
    must(root.path(), &["init", "-q", "--bare", "."]);
    let repository = Repository::open(root.path()).unwrap();
    let error = resolve(&repository, ":base").unwrap_err();
    assert!(
        matches!(*error, RevisionError::NotInIndex { .. }),
        "{error}"
    );
}

/// `main` is an octopus merge of `topic` and `other`; `v1` is an annotated tag of it.
fn octopus(path: &Path, format: &str) {
    let format = format!("--object-format={format}");
    must(path, &["init", "-q", "-b", "main", &format, "."]);
    let commit = |name: &str| {
        std::fs::write(path.join(name), name).unwrap();
        must(path, &["add", name]);
        must(path, &["commit", "-q", "-m", name]);
    };
    commit("base");
    must(path, &["tag", "root"]);
    for branch in ["topic", "other"] {
        must(path, &["checkout", "-q", "-b", branch, "root"]);
        commit(branch);
    }
    must(path, &["checkout", "-q", "main"]);
    commit("second");
    must(path, &["merge", "-q", "-m", "merge", "topic", "other"]);
    must(path, &["tag", "-a", "-m", "release", "v1"]);
}

#[test]
fn unsupported_forms_are_refused_explicitly() {
    let root = fixture();
    let repository = Repository::discover(root.path()).unwrap();
    let error = resolve(&repository, "ORIG_HEAD").unwrap_err();
    assert!(matches!(*error, RevisionError::Unsupported(_)), "{error}");
}

#[test]
fn abbreviated_ids_match_git_rev_parse() {
    let root = fixture();
    let path = root.path();
    let repository = Repository::discover(path).unwrap();
    let short = must(path, &["rev-parse", "--short=7", "HEAD"]);
    let tag = must(path, &["rev-parse", "--short=8", "v1"]);
    for text in [
        short.clone(),
        format!("{short}~1"),
        format!("{short}^{{tree}}"),
        format!("{short}:dir/sub/a"),
        format!("{tag}^{{}}"),
        tag.clone(),
        "0000000".to_owned(),
    ] {
        let expected = git(path, &["rev-parse", "--verify", "-q", &text]);
        let actual = resolve(&repository, &text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
}

/// Many packed blobs make the commit's four-digit prefix ambiguous; a step that needs a commit
/// selects it, as Git does. Fast-import with fixed dates makes the IDs deterministic.
#[test]
fn ambiguous_abbreviations_are_reported_or_disambiguated_by_kind() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    must(path, &["init", "-q", "--bare", "."]);
    short_ids_git::populate(path, 70_000);
    let repository = Repository::open(path).unwrap();
    let commit = must(path, &["rev-parse", "main"]);
    let prefix = &commit[..4];
    assert!(
        git(path, &["rev-parse", "--verify", "-q", prefix]).is_none(),
        "fixture must make {prefix} ambiguous"
    );
    let error = resolve(&repository, prefix).unwrap_err();
    assert!(
        matches!(
            *error,
            RevisionError::Abbreviated(girt::ResolvePrefixError::Ambiguous { .. })
        ),
        "{error}"
    );
    for text in [format!("{prefix}^{{commit}}"), format!("{prefix}:file")] {
        let expected = git(path, &["rev-parse", "--verify", "-q", &text]);
        assert!(expected.is_some(), "git disambiguates {text}");
        let actual = resolve(&repository, &text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
}

/// `git describe` output resolves to the commit its `-g<hex>` names, as `git rev-parse` reads it.
#[test]
fn describe_output_matches_git_rev_parse() {
    let root = fixture();
    let path = root.path();
    let repository = Repository::discover(path).unwrap();
    let described = must(path, &["describe", "--tags", "HEAD"]);
    let short = must(path, &["rev-parse", "--short", "HEAD~1"]);
    let full = must(path, &["rev-parse", "HEAD~1"]);
    // A branch whose name has the describe shape wins over the abbreviated ID, as in Git.
    let shaped = format!("x-1-g{short}");
    must(path, &["branch", &shaped, "HEAD~2"]);
    for text in [
        described.clone(),
        format!("{described}~1"),
        format!("{described}^{{tree}}"),
        format!("anything-0-g{short}"),
        format!("a/b-12-g{short}"),
        format!("a-b-01-g{}", &short[..4]),
        format!("a-1-g{full}"),
        shaped,
        // Failures Git and girt must agree on.
        format!("anything-g{short}"),
        format!("a-1-g{}", &short[..3]),
        format!("a-12x-g{short}"),
        format!("-1-g{short}"),
        format!("a-1-G{short}"),
        format!("a-1-g{short}-dirty"),
        "a-1-gdeadbeef".to_owned(),
        // Names that are not valid branch names.
        format!("foo?-1-g{short}"),
        format!("a[-1-g{short}"),
        format!("a\\b-1-g{short}"),
        format!("a.lock/x-1-g{short}"),
        // A full ID extended with zeros, which Git accepts.
        format!("a-1-g{full}0"),
        format!("a-1-g{full}00000"),
        format!("a-1-g{full}1"),
    ] {
        let expected = git(path, &["rev-parse", "--verify", "-q", &text]);
        let actual = resolve(&repository, &text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
}

/// An abbreviation in describe output that also prefixes a blob still names the commit, as in Git.
#[test]
fn describe_output_prefers_the_commit_for_ambiguous_ids() {
    let root = fixture();
    let path = root.path();
    let repository = Repository::discover(path).unwrap();
    let head = must(path, &["rev-parse", "HEAD"]);
    let prefix = &head[..4];
    let format = repository.object_format();
    let content = (0u64..)
        .map(|n| format!("collision {n}\n"))
        .find(|content| {
            girt::ObjectId::for_blob(format, content.as_bytes())
                .to_string()
                .starts_with(prefix)
        })
        .unwrap();
    let file = path.join("collision.txt");
    std::fs::write(&file, &content).unwrap();
    must(path, &["hash-object", "-w", file.to_str().unwrap()]);
    for text in [
        format!("x-1-g{prefix}"),
        format!("x-1-g{prefix}^{{object}}"),
        format!("x-1-g{prefix}^{{tree}}"),
        prefix.to_owned(),
    ] {
        let expected = git(path, &["rev-parse", "--verify", "-q", &text]);
        let actual = resolve(&repository, &text).ok().map(|id| id.to_string());
        assert_eq!(actual, expected, "{text}");
    }
}
