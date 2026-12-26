//! State formats observed through independently generated Git operations.
use std::sync::atomic::AtomicBool;

use girt::replay::Options;
use girt::{ObjectId, Repository};

#[path = "support/replay_git.rs"]
mod support;
use support::{Fixture, conflict_destination, git, git_extra, head, success, writer};

fn sequencer(repo: &Repository) -> girt::sequencer::State {
    girt::sequencer::State::read(
        repo.git_dir(),
        repo.object_format(),
        girt::sequencer::Limits::default(),
    )
    .unwrap()
    .unwrap()
}

/// Git 2.98 writes this file when a pick stops; older versions do not.
#[test]
fn a_skip_removes_merge_labels() {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    let onto = conflict_destination(&fixture);
    let source = fixture.source.to_string();
    assert!(!git(root, &["cherry-pick", &source]).status.success());
    let labels = root.join(".git/MERGE_LABELS");
    std::fs::write(&labels, "48fa9e8\nHEAD\nside\n").unwrap();
    let repo = Repository::open(root).unwrap();
    let recovery = sequencer(&repo)
        .prepare(girt::sequencer::Action::Skip, onto)
        .unwrap();
    success(
        root,
        &["restore", "--source=HEAD", "--staged", "--worktree", "."],
    );

    recovery.publish_metadata(&repo).unwrap();

    assert!(!labels.exists());
}

#[test]
fn reads_git_cherry_pick_sequence_and_prepares_skip() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    assert!(
        !git(
            fixture.root.path(),
            &[
                "cherry-pick",
                &fixture.source.to_string(),
                &fixture.base.to_string()
            ]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let state = sequencer(&repo);
    assert_eq!(state.kind(), girt::sequencer::Kind::CherryPick);
    assert_eq!(state.pending(), Some(fixture.source));
    assert_eq!(state.original_head(), Some(onto));
    assert_eq!(state.todo().unwrap().lines().len(), 2);
    let skip = state.prepare(girt::sequencer::Action::Skip, onto).unwrap();
    assert_eq!(skip.destination, onto);
    let remaining = girt::replay::todo::Todo::parse(
        skip.file_after("sequencer/todo").unwrap(),
        girt::replay::todo::TodoLimits::default(),
    )
    .unwrap();
    // Git drops the first line, the skipped commit, when it continues.
    assert_eq!(remaining.lines().len(), 2);
    assert!(
        matches!(&remaining.lines()[1].instruction, girt::replay::todo::Instruction::Pick(token) if fixture.base.to_string().as_bytes().starts_with(&token.id))
    );
    assert!(skip.file_after("CHERRY_PICK_HEAD").is_none());
    assert!(repo.git_dir().join("CHERRY_PICK_HEAD").exists());
}

#[rstest::rstest]
#[case::continued(true, "source\nsecond\nthird\n")]
#[case::skipped(false, "second\nthird\n")]
fn git_replays_every_commit_after_girt_finishes_the_first(
    #[case] resolve: bool,
    #[case] expected: &str,
) {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    success(root, &["checkout", &fixture.source.to_string()]);
    for name in ["second", "third"] {
        std::fs::write(root.join(name), name).unwrap();
        success(root, &["add", name]);
        success(root, &["commit", "-m", name]);
    }
    let last = head(root).to_string();
    success(root, &["checkout", &fixture.onto.to_string()]);
    let onto = conflict_destination(&fixture);
    let range = format!("{}..{last}", fixture.base);
    assert!(!git(root, &["cherry-pick", &range]).status.success());
    let repo = Repository::open(root).unwrap();
    let state = sequencer(&repo);

    let action = if resolve {
        std::fs::write(root.join("file"), b"resolved\n").unwrap();
        success(root, &["add", "file"]);
        let tree = success(root, &["write-tree"]);
        let tree = std::str::from_utf8(&tree).unwrap().trim().to_owned();
        let parent = onto.to_string();
        let new = success(root, &["commit-tree", &tree, "-p", &parent, "-m", "source"]);
        let new = std::str::from_utf8(&new).unwrap().trim().parse().unwrap();
        publish_head(&repo, onto, new, b"continue".to_vec());
        girt::sequencer::Action::Continue(new)
    } else {
        // Unlike `git reset`, this leaves the operation's state in place.
        success(root, &["read-tree", "--reset", "-u", "HEAD"]);
        girt::sequencer::Action::Skip
    };
    let recovery = state.prepare(action, onto).unwrap();
    recovery.publish_metadata(&repo).unwrap();
    success(root, &["cherry-pick", "--continue"]);

    let range = format!("{onto}..HEAD");
    let subjects = success(root, &["log", "--reverse", "--format=%s", &range]);
    assert_eq!(String::from_utf8(subjects).unwrap(), expected);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn git_continues_girt_created_single_stop() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    let repo = Repository::open(fixture.root.path()).unwrap();
    let objects = repo.objects().unwrap();
    let replay = objects
        .cherry_pick(
            fixture.source,
            onto,
            writer(),
            Options::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
    let checkout = replay
        .result
        .prepare_checkout(&objects, &girt::merge::MarkerOptions::default())
        .unwrap();
    let baseline = objects.read_commit(onto).unwrap().tree();
    repo.checkout_merge(Some(baseline), &checkout).unwrap();
    let start = girt::sequencer::Recovery::start_single(
        &repo,
        girt::sequencer::Kind::CherryPick,
        fixture.source,
        onto,
        b"source\n",
        girt::sequencer::Limits::default(),
    )
    .unwrap();
    start.publish_metadata(&repo).unwrap();
    std::fs::write(fixture.root.path().join("file"), b"resolved\n").unwrap();
    success(fixture.root.path(), &["add", "file"]);
    let output = git_extra(
        fixture.root.path(),
        &["cherry-pick", "--continue"],
        &[("GIT_EDITOR", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        repo.objects()
            .unwrap()
            .read_commit(head(fixture.root.path()))
            .unwrap()
            .subject(),
        b"source"
    );
    assert!(!repo.git_dir().join("CHERRY_PICK_HEAD").exists());
}

#[test]
fn git_executes_girt_created_rebase_metadata() {
    let fixture = Fixture::new("sha1");
    let repo = Repository::open(fixture.root.path()).unwrap();
    let todo = format!("pick {} source\n", fixture.source);
    let start = girt::sequencer::Recovery::start_rebase(
        &repo,
        fixture.source,
        fixture.onto,
        None,
        todo.as_bytes(),
        girt::sequencer::Limits::default(),
    )
    .unwrap();
    start.publish_metadata(&repo).unwrap();
    let state = sequencer(&repo);
    assert_eq!(state.kind(), girt::sequencer::Kind::Rebase);
    assert_eq!(state.original_head(), Some(fixture.source));
    let expected = repo
        .objects()
        .unwrap()
        .cherry_pick(
            fixture.source,
            fixture.onto,
            writer(),
            Options::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .commit
        .unwrap()
        .id();
    let output = git_extra(
        fixture.root.path(),
        &["rebase", "--continue"],
        &[("GIT_EDITOR", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(head(fixture.root.path()), expected);
    assert!(!repo.git_dir().join("rebase-merge").exists());
}

fn publish_head(repo: &Repository, old: ObjectId, new: ObjectId, message: Vec<u8>) {
    let edit = girt::refs::RefEdit::update(
        girt::refs::RefName::HEAD,
        old,
        new,
        girt::refs::Reflog::Append {
            committer: writer(),
            message,
        },
    );
    repo.references().unwrap().transaction(&[edit]).unwrap();
}

#[test]
fn girt_resolves_git_rebase_stop_then_git_finishes() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    success(
        fixture.root.path(),
        &["checkout", "--detach", &fixture.source.to_string()],
    );
    assert!(
        !git(
            fixture.root.path(),
            &[
                "rebase",
                "--onto",
                &onto.to_string(),
                &fixture.base.to_string()
            ]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let state = sequencer(&repo);
    assert_eq!(state.pending(), Some(fixture.source));
    std::fs::write(fixture.root.path().join("file"), b"resolved\n").unwrap();
    success(fixture.root.path(), &["add", "file"]);
    let tree: ObjectId = std::str::from_utf8(&success(fixture.root.path(), &["write-tree"]))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let source = repo.objects().unwrap().read_commit(fixture.source).unwrap();
    let commit = girt::Commit::builder(tree, source.to_fields().unwrap().author, source.message())
        .parent(onto)
        .committer(writer())
        .build()
        .unwrap();
    repo.loose_objects().write_commit(&commit).unwrap();
    let recovery = state
        .prepare(girt::sequencer::Action::Continue(commit.id()), onto)
        .unwrap();
    publish_head(&repo, onto, commit.id(), recovery.reflog_for(&commit));
    recovery.publish_metadata(&repo).unwrap();
    let output = git_extra(
        fixture.root.path(),
        &["rebase", "--continue"],
        &[("GIT_EDITOR", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(head(fixture.root.path()), commit.id());
    let reflog = success(fixture.root.path(), &["reflog", "-2", "--format=%gs"]);
    assert_eq!(reflog, git_resolved_rebase_reflog());
}

#[test]
fn metadata_rejects_changed_state_before_removing_files() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    assert!(
        !git(
            fixture.root.path(),
            &["cherry-pick", &fixture.source.to_string()]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let recovery = sequencer(&repo)
        .prepare(girt::sequencer::Action::Skip, onto)
        .unwrap();
    std::fs::write(repo.git_dir().join("MERGE_MSG"), b"edited message\n").unwrap();
    assert!(matches!(
        recovery.publish_metadata(&repo),
        Err(girt::sequencer::Error::Changed)
    ));
    assert!(repo.git_dir().join("CHERRY_PICK_HEAD").exists());
}

#[test]
fn girt_aborts_git_rebase_and_preserves_orig_head() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    success(
        fixture.root.path(),
        &["checkout", "--detach", &fixture.source.to_string()],
    );
    assert!(
        !git(
            fixture.root.path(),
            &[
                "rebase",
                "--onto",
                &onto.to_string(),
                &fixture.base.to_string()
            ]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let recovery = sequencer(&repo)
        .prepare(girt::sequencer::Action::Abort, onto)
        .unwrap();
    assert_eq!(recovery.destination, fixture.source);
    // Explicit discard of the unresolved checkout is separate from sequencer metadata.
    success(
        fixture.root.path(),
        &[
            "restore",
            "--source",
            &fixture.source.to_string(),
            "--staged",
            "--worktree",
            ".",
        ],
    );
    publish_head(&repo, onto, fixture.source, recovery.reflog_message.clone());
    recovery.publish_metadata(&repo).unwrap();
    assert_eq!(head(fixture.root.path()), fixture.source);
    assert!(!repo.git_dir().join("rebase-merge").exists());
    assert!(repo.git_dir().join("ORIG_HEAD").exists());
    assert!(success(fixture.root.path(), &["status", "--porcelain"]).is_empty());
}

/// Aborts a stopped operation as a caller would, from the plan alone.
fn abort(root: &std::path::Path) {
    let repo = Repository::open(root).unwrap();
    let current = head(root);
    let recovery = sequencer(&repo)
        .prepare(girt::sequencer::Action::Abort, current)
        .unwrap();
    // Unlike `git reset`, these leave the operation's state for `publish_metadata` to remove.
    let destination = recovery.destination.to_string();
    success(root, &["read-tree", "--reset", "-u", &destination]);
    success(root, &["update-ref", "HEAD", &destination]);
    if let Some(branch) = &recovery.restore_branch {
        let branch = std::str::from_utf8(branch.as_bytes()).unwrap();
        success(root, &["update-ref", branch, &destination]);
        success(root, &["symbolic-ref", "HEAD", branch]);
    }
    recovery.publish_metadata(&repo).unwrap();
}

/// What an abort must restore: HEAD and its branch, the index, files and operation state.
fn observed(root: &std::path::Path) -> (ObjectId, Vec<u8>, Vec<u8>, Vec<u8>, Vec<String>) {
    let state = [
        "sequencer",
        "rebase-merge",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "MERGE_MSG",
        "AUTO_MERGE",
    ];
    (
        head(root),
        git(root, &["symbolic-ref", "-q", "HEAD"]).stdout,
        success(root, &["ls-files", "--stage"]),
        success(root, &["status", "--porcelain"]),
        state
            .into_iter()
            .filter(|name| root.join(".git").join(name).exists())
            .map(str::to_owned)
            .collect(),
    )
}

#[rstest::rstest]
#[case::record_origin(&["cherry-pick", "-x"])]
#[case::signoff(&["cherry-pick", "--signoff"])]
#[case::no_commit(&["cherry-pick", "--no-commit"])]
#[case::revert(&["revert", "--no-edit"])]
fn girt_aborts_a_sequence_with_recorded_options_as_git_does(#[case] command: &[&str]) {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    success(root, &["checkout", "-b", "work"]);
    conflict_destination(&fixture);
    let (source, base) = (fixture.source.to_string(), fixture.base.to_string());
    let sequence = [command, &[source.as_str(), base.as_str()]].concat();

    assert!(!git(root, &sequence).status.success());
    success(root, &[command[0], "--abort"]);
    let expected = observed(root);
    assert!(!git(root, &sequence).status.success());
    assert!(root.join(".git/sequencer/opts").exists());
    abort(root);

    assert_eq!(observed(root), expected);
}

#[rstest::rstest]
#[case::edit("edit {first}\npick {second}\n", "rebase-merge/amend")]
#[case::squash("pick {first}\nsquash {third}\n", "rebase-merge/message-squash")]
#[case::fixup("pick {first}\nfixup {third}\n", "rebase-merge/message-fixup")]
#[case::fixup_message("pick {first}\nfixup -C {third}\n", "rebase-merge/current-fixups")]
fn girt_aborts_an_amending_rebase_stop_as_git_does(#[case] todo: &str, #[case] state: &str) {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    success(
        root,
        &["checkout", "-b", "work", &fixture.source.to_string()],
    );
    std::fs::write(root.join("file"), b"SECOND\ntwo\nthree\n").unwrap();
    success(root, &["commit", "-am", "second"]);
    let second = head(root);
    std::fs::write(root.join("file"), b"THIRD\ntwo\nthree\n").unwrap();
    success(root, &["commit", "-am", "third"]);
    let todo = todo
        .replace("{first}", &fixture.source.to_string())
        .replace("{second}", &second.to_string())
        .replace("{third}", &head(root).to_string());
    let plan = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(plan.path(), todo).unwrap();
    let editor = format!("cp '{}'", plan.path().display());
    let base = fixture.base.to_string();
    let rebase = || {
        git_extra(
            root,
            &["rebase", "--interactive", &base],
            &[("GIT_SEQUENCE_EDITOR", &editor)],
        );
        assert!(root.join(".git").join(state).exists());
    };

    rebase();
    success(root, &["rebase", "--abort"]);
    let expected = observed(root);
    rebase();
    abort(root);

    assert_eq!(observed(root), expected);
}

/// A commit after `fixture.source` that adds a file, so it also applies to other destinations.
fn next_source(fixture: &Fixture) -> ObjectId {
    let root = fixture.root.path();
    success(root, &["checkout", &fixture.source.to_string()]);
    std::fs::write(root.join("next"), b"next\n").unwrap();
    success(root, &["add", "next"]);
    success(root, &["commit", "-m", "next\n\nSee-also: something"]);
    let next = head(root);
    success(root, &["checkout", &fixture.onto.to_string()]);
    next
}

/// A commit after `fixture.source` with the change the tests resolve its conflict to.
fn redundant_source(fixture: &Fixture) -> ObjectId {
    let root = fixture.root.path();
    success(root, &["checkout", &fixture.source.to_string()]);
    std::fs::write(root.join("file"), b"resolved\n").unwrap();
    success(root, &["commit", "-am", "redundant"]);
    let redundant = head(root);
    success(root, &["checkout", &fixture.onto.to_string()]);
    redundant
}

/// A commit after `fixture.source` without changes.
fn empty_source(fixture: &Fixture) -> ObjectId {
    let root = fixture.root.path();
    success(root, &["checkout", &fixture.source.to_string()]);
    success(root, &["commit", "--allow-empty", "-m", "empty"]);
    let empty = head(root);
    success(root, &["checkout", &fixture.onto.to_string()]);
    empty
}

/// Gives the source commit an author other than the one running Git.
fn change_source_author(fixture: &mut Fixture) {
    let root = fixture.root.path();
    success(root, &["checkout", &fixture.source.to_string()]);
    success(
        root,
        &[
            "commit",
            "--amend",
            "--no-edit",
            "--author=Other <other@example.com>",
        ],
    );
    fixture.source = head(root);
    success(root, &["checkout", &fixture.onto.to_string()]);
}

/// Resolves the stopped commit and lets Git finish the sequence.
fn git_resolves_and_continues(root: &std::path::Path, command: &str) {
    std::fs::write(root.join("file"), b"resolved\n").unwrap();
    success(root, &["add", "file"]);
    git_continues(root, command);
}

/// The last two commits, whose IDs cover everything recorded in them.
fn commits(root: &std::path::Path) -> String {
    let log = success(root, &["log", "-2", "--format=raw"]);
    String::from_utf8(log).unwrap()
}

fn git_continues(root: &std::path::Path, command: &str) {
    let output = git_extra(root, &[command, "--continue"], &[("GIT_EDITOR", "true")]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[rstest::rstest]
#[case::record_origin(&["cherry-pick", "-x"])]
#[case::signoff(&["cherry-pick", "--signoff"])]
#[case::both(&["cherry-pick", "-x", "--signoff"])]
#[case::empty(&["cherry-pick", "--empty=keep"])]
#[case::revert(&["revert", "--no-edit"])]
#[case::revert_signoff(&["revert", "--no-edit", "--signoff"])]
fn a_sequence_with_recorded_options_continues_as_in_git(#[case] command: &[&str]) {
    let mut fixture = Fixture::new("sha1");
    change_source_author(&mut fixture);
    let root = fixture.root.path();
    let next = next_source(&fixture);
    let onto = conflict_destination(&fixture);
    let second = match command[0] {
        "revert" => fixture.onto,
        _ => next,
    };
    let (source, second) = (fixture.source.to_string(), second.to_string());
    let sequence = [command, &[source.as_str(), second.as_str()]].concat();

    assert!(!git(root, &sequence).status.success());
    git_resolves_and_continues(root, command[0]);
    let expected = commits(root);
    success(root, &["reset", "--hard", &onto.to_string()]);

    assert!(!git(root, &sequence).status.success());
    std::fs::write(root.join("file"), b"resolved\n").unwrap();
    success(root, &["add", "file"]);
    let repo = Repository::open(root).unwrap();
    let state = sequencer(&repo);
    let tree = success(root, &["write-tree"]);
    let objects = repo.objects().unwrap();
    // A revert is authored by whoever runs it, like the base commit here.
    let authored = match command[0] {
        "revert" => fixture.base,
        _ => fixture.source,
    };
    let authored = objects.read_commit(authored).unwrap();
    let author = authored.to_fields().unwrap().author;
    let message = girt::message::cleanup(
        state.file("MERGE_MSG").unwrap(),
        girt::message::Cleanup::Strip,
        &girt::message::CommentPrefix::default(),
    );
    let commit = girt::Commit::builder(
        std::str::from_utf8(&tree).unwrap().trim().parse().unwrap(),
        author,
        message,
    )
    .parent(onto)
    .committer(writer())
    .build()
    .unwrap();
    let new = repo.loose_objects().write_commit(&commit).unwrap();
    let recovery = state
        .prepare(girt::sequencer::Action::Continue(new), onto)
        .unwrap();
    publish_head(&repo, onto, new, recovery.reflog_for(&commit));
    recovery.publish_metadata(&repo).unwrap();
    git_continues(root, command[0]);

    assert_eq!(commits(root), expected);
}

#[rstest::rstest]
#[case::record_origin(&["-x"], next_source)]
#[case::keep_redundant(&["--empty=keep"], redundant_source)]
#[case::allow_empty(&["--allow-empty"], empty_source)]
fn recorded_options_replay_the_remaining_commits_as_git_does(
    #[case] options: &[&str],
    #[case] second: fn(&Fixture) -> ObjectId,
) {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    let next = second(&fixture);
    conflict_destination(&fixture);
    let (source, second) = (fixture.source.to_string(), next.to_string());
    let sequence = [
        &["cherry-pick"],
        options,
        &[source.as_str(), second.as_str()],
    ]
    .concat();
    assert!(!git(root, &sequence).status.success());
    let repo = Repository::open(root).unwrap();
    let recorded = sequencer(&repo).recorded_options().unwrap().unwrap();
    git_resolves_and_continues(root, "cherry-pick");
    let objects = repo.objects().unwrap();
    let expected = objects.read_commit(head(root)).unwrap();

    let replay = objects
        .cherry_pick(
            next,
            expected.to_fields().unwrap().parents[0],
            writer(),
            recorded.replay,
            &AtomicBool::new(false),
        )
        .unwrap();

    assert_eq!(replay.commit.unwrap().id(), expected.id());
}

/// Stops a sequence that recorded `-x`, then replaces the recorded options.
fn with_recorded(opts: &str) -> (Fixture, ObjectId, girt::sequencer::State) {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    let onto = conflict_destination(&fixture);
    let (source, base) = (fixture.source.to_string(), fixture.base.to_string());
    assert!(
        !git(root, &["cherry-pick", "-x", &source, &base])
            .status
            .success()
    );
    std::fs::write(root.join(".git/sequencer/opts"), opts).unwrap();
    let state = sequencer(&Repository::open(root).unwrap());
    (fixture, onto, state)
}

#[test]
fn recorded_options_use_the_last_value() {
    let (_fixture, _, state) = with_recorded(
        "[options]\n\tedit = true\n\tedit = false\n\tsignoff = true\n\tmainline = 2\n\
         \tallow-empty = true\n\tdrop-redundant-commits = true\n",
    );

    let options = state.recorded_options().unwrap().unwrap();

    assert_eq!(options.edit, Some(false));
    assert!(options.signoff);
    assert!(!options.replay.record_origin);
    assert_eq!(options.replay.mainline, std::num::NonZeroUsize::new(2));
    assert_eq!(
        options.replay.originally_empty,
        girt::replay::EmptyPolicy::Keep
    );
    assert_eq!(options.replay.redundant, girt::replay::EmptyPolicy::Skip);
}

#[rstest::rstest]
#[case::signing("[options]\n\tgpg-sign = key\n")]
#[case::strategy("[options]\n\tstrategy = ort\n")]
#[case::no_commit("[options]\n\tno-commit = true\n")]
#[case::unknown("[options]\n\tother = true\n")]
#[case::section("[other]\n\tsignoff = true\n")]
#[case::subsection("[options \"x\"]\n\tsignoff = true\n")]
#[case::implicit("[options]\n\tsignoff\n")]
#[case::not_boolean("[options]\n\tsignoff = maybe\n")]
#[case::not_integer("[options]\n\tmainline = first\n")]
#[case::negative("[options]\n\tmainline = -1\n")]
#[case::too_large("[options]\n\tmainline = 2147483648\n")]
#[case::malformed("[options\n")]
fn other_recorded_options_only_allow_an_abort(#[case] opts: &str) {
    let (_fixture, onto, state) = with_recorded(opts);

    let skip = state.prepare(girt::sequencer::Action::Skip, onto);
    let resume = state.prepare(girt::sequencer::Action::Continue(onto), onto);
    let abort = state.prepare(girt::sequencer::Action::Abort, onto);

    assert!(
        matches!(skip, Err(girt::sequencer::Error::Unsupported(path)) if path.ends_with("opts"))
    );
    assert!(
        matches!(resume, Err(girt::sequencer::Error::Unsupported(path)) if path.ends_with("opts"))
    );
    assert!(abort.is_ok());
}

#[test]
fn an_aborted_rebase_moves_its_branch_back_as_git_does() {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    let (source, base) = (fixture.source.to_string(), fixture.base.to_string());
    success(root, &["checkout", "-b", "work", &source]);
    let plan = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(plan.path(), format!("edit {source}\n")).unwrap();
    let editor = format!("cp '{}'", plan.path().display());
    let stop_with_moved_branch = || {
        let output = git_extra(
            root,
            &["rebase", "--interactive", "--no-ff", &base],
            &[("GIT_SEQUENCE_EDITOR", &editor)],
        );
        assert!(output.status.success());
        success(root, &["update-ref", "refs/heads/work", &base]);
    };

    stop_with_moved_branch();
    success(root, &["rebase", "--abort"]);
    let expected = observed(root);
    stop_with_moved_branch();
    abort(root);

    assert_eq!(expected.0, fixture.source);
    assert_eq!(observed(root), expected);
}

#[test]
fn an_abort_with_recorded_options_still_refuses_a_moved_head() {
    let fixture = Fixture::new("sha1");
    let root = fixture.root.path();
    conflict_destination(&fixture);
    let (source, base) = (fixture.source.to_string(), fixture.base.to_string());
    assert!(
        !git(root, &["cherry-pick", "-x", &source, &base])
            .status
            .success()
    );
    success(root, &["update-ref", "HEAD", &fixture.onto.to_string()]);
    let state = sequencer(&Repository::open(root).unwrap());

    let result = state.prepare(girt::sequencer::Action::Abort, fixture.onto);

    assert!(matches!(result, Err(girt::sequencer::Error::HeadChanged)));
}

#[test]
fn girt_skips_git_single_pick_after_explicit_checkout_restore() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    assert!(
        !git(
            fixture.root.path(),
            &["cherry-pick", &fixture.source.to_string()]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let recovery = sequencer(&repo)
        .prepare(girt::sequencer::Action::Skip, onto)
        .unwrap();
    success(
        fixture.root.path(),
        &["restore", "--source=HEAD", "--staged", "--worktree", "."],
    );
    recovery.publish_metadata(&repo).unwrap();
    assert_eq!(head(fixture.root.path()), onto);
    assert!(success(fixture.root.path(), &["status", "--porcelain"]).is_empty());
    assert!(!repo.git_dir().join("CHERRY_PICK_HEAD").exists());
}

#[test]
fn unknown_state_file_is_preserved_and_refused() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    assert!(
        !git(
            fixture.root.path(),
            &[
                "cherry-pick",
                &fixture.source.to_string(),
                &fixture.base.to_string()
            ]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let note = repo.git_dir().join("sequencer/unknown-state");
    std::fs::write(&note, b"retain these bytes\n").unwrap();
    assert!(matches!(
        girt::sequencer::State::read(
            repo.git_dir(),
            repo.object_format(),
            girt::sequencer::Limits::default()
        ),
        Err(girt::sequencer::Error::Unsupported(_))
    ));
    assert_eq!(std::fs::read(note).unwrap(), b"retain these bytes\n");
    assert_eq!(head(fixture.root.path()), onto);
}

#[test]
fn metadata_lock_conflict_leaves_operation_bytes_unchanged() {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    assert!(
        !git(
            fixture.root.path(),
            &["cherry-pick", &fixture.source.to_string()]
        )
        .status
        .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let state = sequencer(&repo);
    let before = state.file("CHERRY_PICK_HEAD").unwrap().to_vec();
    let recovery = state.prepare(girt::sequencer::Action::Skip, onto).unwrap();
    let lock = repo.git_dir().join("CHERRY_PICK_HEAD.lock");
    std::fs::write(&lock, b"another writer\n").unwrap();
    assert!(matches!(
        recovery.publish_metadata(&repo),
        Err(girt::sequencer::Error::Io { .. })
    ));
    assert_eq!(
        std::fs::read(repo.git_dir().join("CHERRY_PICK_HEAD")).unwrap(),
        before
    );
    assert_eq!(std::fs::read(lock).unwrap(), b"another writer\n");
}

#[cfg(unix)]
#[test]
fn state_symlink_is_refused_without_reading_its_target() {
    let fixture = Fixture::new("sha1");
    let repo = Repository::open(fixture.root.path()).unwrap();
    let outside = fixture.root.path().join("outside-state");
    std::fs::write(&outside, b"retain\n").unwrap();
    std::os::unix::fs::symlink(&outside, repo.git_dir().join("CHERRY_PICK_HEAD")).unwrap();
    assert!(matches!(
        girt::sequencer::State::read(
            repo.git_dir(),
            repo.object_format(),
            girt::sequencer::Limits::default()
        ),
        Err(girt::sequencer::Error::Unsupported(_))
    ));
    assert_eq!(std::fs::read(outside).unwrap(), b"retain\n");
}

#[rstest::rstest]
#[case::cherry_pick("cherry-pick")]
#[case::revert("revert")]
fn continuation_reflog_matches_git(#[case] command: &str) {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    assert!(
        !git(fixture.root.path(), &[command, &fixture.source.to_string()])
            .status
            .success()
    );
    let repo = Repository::open(fixture.root.path()).unwrap();
    let state = sequencer(&repo);
    std::fs::write(fixture.root.path().join("file"), b"resolved\n").unwrap();
    success(fixture.root.path(), &["add", "file"]);
    let output = git_extra(
        fixture.root.path(),
        &[command, "--continue"],
        &[("GIT_EDITOR", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let commit = repo
        .objects()
        .unwrap()
        .read_commit(head(fixture.root.path()))
        .unwrap();
    let recovery = state
        .prepare(girt::sequencer::Action::Continue(commit.id()), onto)
        .unwrap();
    let expected = success(fixture.root.path(), &["reflog", "-1", "--format=%gs"]);
    assert_eq!(
        recovery.reflog_for(&commit),
        expected.strip_suffix(b"\n").unwrap()
    );
}

#[test]
fn sequencer_kind_uses_first_parsed_instruction_after_comments() {
    let fixture = Fixture::new("sha1");
    let repo = Repository::open(fixture.root.path()).unwrap();
    let directory = repo.git_dir().join("sequencer");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("head"), format!("{}\n", fixture.onto)).unwrap();
    std::fs::write(
        directory.join("todo"),
        format!("# edited sequence\nrevert {} source\n", fixture.source),
    )
    .unwrap();
    assert_eq!(sequencer(&repo).kind(), girt::sequencer::Kind::Revert);
}

fn git_resolved_rebase_reflog() -> Vec<u8> {
    let fixture = Fixture::new("sha1");
    let onto = conflict_destination(&fixture);
    success(
        fixture.root.path(),
        &["checkout", "--detach", &fixture.source.to_string()],
    );
    assert!(
        !git(
            fixture.root.path(),
            &[
                "rebase",
                "--onto",
                &onto.to_string(),
                &fixture.base.to_string()
            ]
        )
        .status
        .success()
    );
    std::fs::write(fixture.root.path().join("file"), b"resolved\n").unwrap();
    success(fixture.root.path(), &["add", "file"]);
    let output = git_extra(
        fixture.root.path(),
        &["rebase", "--continue"],
        &[("GIT_EDITOR", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    success(fixture.root.path(), &["reflog", "-2", "--format=%gs"])
}

#[test]
fn git_and_girt_accept_noop_rebase_instructions() {
    let fixture = Fixture::new("sha1");
    let repo = Repository::open(fixture.root.path()).unwrap();
    let start = girt::sequencer::Recovery::start_rebase(
        &repo,
        fixture.source,
        fixture.onto,
        None,
        b"noop\nbreak\n",
        girt::sequencer::Limits::default(),
    )
    .unwrap();
    start.publish_metadata(&repo).unwrap();
    let output = git_extra(
        fixture.root.path(),
        &["rebase", "--continue"],
        &[("GIT_EDITOR", "true")],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state = sequencer(&repo);
    assert!(
        state
            .file("rebase-merge/done")
            .unwrap()
            .starts_with(b"noop\n")
    );
    assert!(state.todo().unwrap().lines().is_empty());
}
