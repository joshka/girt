//! `girt worktree add`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use clap_complete::ArgValueCompleter;
use color_eyre::eyre::{OptionExt as _, Result, WrapErr as _};
use girt::refs::{RefEdit, RefName};
use girt::{ObjectId, Repository, Signature, WorktreeHead};

use crate::common::{display_bytes, resolve_commit, resolve_ref};
use crate::worktree::FilterArgs;
use crate::{Context, complete};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Create this branch and check it out.
    #[arg(short = 'b', value_name = "NEW_BRANCH", conflicts_with = "detach")]
    branch: Option<String>,
    /// Check out the commit without a branch.
    #[arg(short, long)]
    detach: bool,
    /// Directory to create. Missing parent directories are created too.
    path: PathBuf,
    /// Branch to check out, or the commit to start from (default: `HEAD`).
    ///
    /// Anything but a branch name is checked out detached unless `-b` is given. With neither, the
    /// branch is named after the directory, and is created from `HEAD` if it doesn't exist.
    #[arg(add = ArgValueCompleter::new(complete::revisions))]
    revision: Option<String>,
    #[command(flatten)]
    filters: FilterArgs,
}

pub fn run(args: &Args, repository: &Repository, context: &Context) -> Result<ExitCode> {
    let committer = Signature::committer(repository.config(), &context.environment).wrap_err(
        "building reflog committer: set user.name/user.email or GIT_COMMITTER_NAME/EMAIL",
    )?;
    let source = Source::find(args, repository)?;
    if let Some(parent) = args.path.parent() {
        std::fs::create_dir_all(parent)
            .wrap_err_with(|| format!("creating {}", parent.display()))?;
    }
    if let Source::NewBranch { name, commit, from } = &source {
        create_branch(repository, name, *commit, from, &committer)?;
    }

    let add = || repository.add_worktree(&args.path, &source.head(), &committer);
    let linked = match (&source, add()) {
        (_, Ok(linked)) => linked,
        (Source::NewBranch { name, .. }, Err(error)) => {
            return Err(error).wrap_err_with(|| {
                format!("adding a worktree; the new branch {} remains", short(name))
            });
        }
        (_, Err(error)) => return Err(error).wrap_err("adding a worktree"),
    };
    let root = linked
        .worktree()
        .ok_or_eyre("the new worktree has no path")?;
    // The branch may have moved since it was resolved, so follow what was registered.
    let commit = resolve_ref(&linked.references()?, &RefName::HEAD)?
        .ok_or_eyre("the new worktree has no commit")?;
    check_out(root, commit, &args.filters, context).wrap_err_with(|| {
        format!(
            "checking out files; the worktree is registered, and `girt -C {} reset --hard` retries",
            root.display()
        )
    })?;

    let branch = match source.head() {
        WorktreeHead::Branch(name) => format!("[{}]", short(&name)),
        _ => "(detached HEAD)".to_owned(),
    };
    println!("{} {} {branch}", root.display(), commit);
    Ok(ExitCode::SUCCESS)
}

/// The history a new worktree starts from.
enum Source {
    Branch(RefName),
    NewBranch {
        name: RefName,
        commit: ObjectId,
        /// The revision as typed, for the reflog.
        from: String,
    },
    Detached(ObjectId),
}

impl Source {
    fn find(args: &Args, repository: &Repository) -> Result<Self> {
        let references = repository.references().wrap_err("opening references")?;
        let existing = |name: &str| -> Result<Option<Self>> {
            let Ok(name) = RefName::branch(name) else {
                return Ok(None);
            };
            let commit = resolve_ref(&references, &name)?;
            Ok(commit.map(|_| Self::Branch(name)))
        };
        let start = args.revision.as_deref().unwrap_or("HEAD");
        let new = |name: &str| -> Result<Self> {
            Ok(Self::NewBranch {
                name: RefName::branch(name)
                    .wrap_err_with(|| format!("`{name}` is not a valid branch name"))?,
                commit: commit(repository, start)?,
                from: start.to_owned(),
            })
        };

        if let Some(name) = &args.branch {
            return new(name);
        }
        if args.detach {
            return Ok(Self::Detached(commit(repository, start)?));
        }
        match &args.revision {
            Some(revision) => match existing(revision)? {
                Some(branch) => Ok(branch),
                None => Ok(Self::Detached(commit(repository, revision)?)),
            },
            None => {
                let name = args
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_eyre("the path doesn't end in a usable branch name; pass -b")?;
                match existing(name)? {
                    Some(branch) => Ok(branch),
                    None => new(name),
                }
            }
        }
    }

    fn head(&self) -> WorktreeHead {
        match self {
            Self::Branch(name) | Self::NewBranch { name, .. } => WorktreeHead::Branch(name.clone()),
            Self::Detached(commit) => WorktreeHead::Detached(*commit),
        }
    }
}

fn commit(repository: &Repository, revision: &str) -> Result<ObjectId> {
    let objects = repository.objects()?;
    resolve_commit(repository, &objects, revision)
}

fn create_branch(
    repository: &Repository,
    name: &RefName,
    commit: ObjectId,
    from: &str,
    committer: &Signature,
) -> Result<()> {
    let message = format!("branch: Created from {from}");
    let reflog = repository
        .reflog_for(name, committer.clone(), message)
        .wrap_err("reading core.logAllRefUpdates")?;
    repository
        .references()?
        .transaction(&[RefEdit::create(name.clone(), commit, reflog)])
        .wrap_err_with(|| format!("creating the branch {}", short(name)))?;
    Ok(())
}

/// Writes the commit's files into the empty worktree, as `girt checkout` writes them.
fn check_out(root: &Path, commit: ObjectId, filters: &FilterArgs, context: &Context) -> Result<()> {
    let linked = Repository::open_with_config(root, &context.config_inputs()?)?;
    let tree = linked.objects()?.read_commit(commit)?.tree();
    let mut progress = crate::progress::Progress::new(context.progress);
    let cancel = AtomicBool::new(false);
    crate::lazy_fetch::retry(context, &linked, || -> Result<_> {
        let Some(commands) = filters.commands() else {
            return Ok(linked.checkout_tree_with_progress(
                None,
                Some(tree),
                Default::default(),
                &cancel,
                |done, total| progress.update("Updating files", done, Some(total)),
            )?);
        };
        let mut empty = linked.filters(&context.environment, commands)?;
        let mut target = linked.filters_for_checkout(&context.environment, tree, commands)?;
        Ok(linked.checkout_tree_with_filters(
            None,
            Some(tree),
            &mut empty,
            &mut target,
            Default::default(),
            &cancel,
        )?)
    })?;
    progress.finish();
    Ok(())
}

fn short(branch: &RefName) -> String {
    let name = branch.as_bytes();
    display_bytes(name.strip_prefix(b"refs/heads/").unwrap_or(name)).into_owned()
}
