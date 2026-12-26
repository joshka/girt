//! `girt commit`: record the staged tree as a new commit.

use std::io::Write as _;
use std::process::ExitCode;

use color_eyre::eyre::{Result, WrapErr as _, bail};
use girt::hooks::Policy;
use girt::index::Index;
use girt::message::{Cleanup, CommentPrefix, cleanup};
use girt::signing::Settings;
use girt::{ObjectId, ObjectKind, Repo, Repository};

use crate::Context;
use crate::common::stdout;

/// Record the staged tree as a new commit on the current branch, printing the commit's ID.
///
/// Takes the message from `-m`; there is no editor. The message is tidied as `commit.cleanup`
/// asks, the author and committer come from Git's configuration and environment, and the
/// repository's commit hooks run. Refuses unmerged files, a merge or other operation in progress,
/// and a tree equal to HEAD's unless `--allow-empty` is given.
///
/// Fails rather than commit differently from `git commit` when `commit.gpgSign` or a
/// non-UTF-8 `i18n.commitEncoding` is configured.
#[derive(Debug, clap::Args)]
pub struct CommitArgs {
    /// Commit message; repeat for more paragraphs.
    #[arg(short, long, required = true)]
    message: Vec<String>,
    /// Commit even when nothing is staged.
    #[arg(long)]
    allow_empty: bool,
}

pub fn commit(args: CommitArgs, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    refuse_unsupported_settings(&repository)?;
    refuse_other_index(context)?;
    let message = message(&args.message, &repository)?;
    // Read before the index, so that a commit made meanwhile is noticed rather than undone.
    let parent = repository.head().wrap_err("reading HEAD")?.id;
    let tree = staged_tree(&repository)?;
    if !args.allow_empty && tree == commit_tree(&repository, parent)? {
        bail!("nothing staged to commit; use --allow-empty to commit anyway");
    }

    let mut handle = Repo::new(repository)
        .with_environment(context.environment.clone())
        .with_hooks(Policy::Run);
    let id = handle
        .commit_onto(parent, tree, &message)
        .wrap_err("committing")?;
    // Git commits what a `pre-commit` hook stages; girt has already written the tree. The commit
    // is published, so an index that can't be read is no longer a failure.
    if staged_tree(handle.repository()).ok() != Some(tree) {
        eprintln!("warning: a hook changed the index; those changes are staged, not committed");
    }
    let mut out = stdout();
    writeln!(out, "{id}")?;
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Writes the index as nested trees; a missing index is an empty tree.
pub fn staged_tree(repository: &Repository) -> Result<ObjectId> {
    let index = repository
        .read_index(Default::default())
        .wrap_err("reading index")?;
    match index {
        Some(index) => index.write_tree(repository),
        None => Index::empty(repository.object_format()).write_tree(repository),
    }
    .wrap_err("writing the staged tree")
}

/// The commit's tree, or the empty tree when there is no commit yet.
fn commit_tree(repository: &Repository, commit: Option<ObjectId>) -> Result<ObjectId> {
    match commit {
        Some(id) => Ok(repository.objects()?.read_commit(id)?.tree()),
        None => Ok(repository
            .object_format()
            .hash_object(ObjectKind::Tree, b"")),
    }
}

/// Refuses a staged tree that Git would read from another file.
pub fn refuse_other_index(context: &Context) -> Result<()> {
    if context.environment.get("GIT_INDEX_FILE").is_some() {
        bail!("GIT_INDEX_FILE is set, and girt reads only the repository's own index");
    }
    Ok(())
}

/// Refuses settings under which Git would write a different commit.
fn refuse_unsupported_settings(repository: &Repository) -> Result<()> {
    let config = repository.config();
    if Settings::from_config(config)?.sign_commits {
        bail!("commit.gpgSign is set, and girt commit cannot sign commits");
    }
    let encoding = config.string("i18n", None, "commitencoding");
    let utf8 =
        |name: &[u8]| name.eq_ignore_ascii_case(b"utf-8") || name.eq_ignore_ascii_case(b"utf8");
    if encoding.is_some_and(|name| !utf8(name)) {
        bail!("i18n.commitEncoding is not UTF-8, and girt commit writes only UTF-8 messages");
    }
    Ok(())
}

/// Joins the `-m` paragraphs and tidies them as Git does for a message not edited by hand.
fn message(paragraphs: &[String], repository: &Repository) -> Result<Vec<u8>> {
    let mut joined = Vec::new();
    for paragraph in paragraphs {
        if !joined.is_empty() {
            joined.push(b'\n');
        }
        joined.extend_from_slice(paragraph.as_bytes());
        if !joined.is_empty() && !joined.ends_with(b"\n") {
            joined.push(b'\n');
        }
    }
    let config = repository.config();
    let comment = CommentPrefix::from_config(config)?.unwrap_or_default();
    let message = cleanup(&joined, Cleanup::for_commit(config, false)?, &comment);
    if message.is_empty() {
        bail!("the commit message is empty");
    }
    Ok(message)
}
