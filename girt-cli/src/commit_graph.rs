//! Commit-graph writing and checking: `girt commit-graph ...`.

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use color_eyre::eyre::{Result, WrapErr as _};
use girt::commit_graph::{CommitGraph, GraphWriteMode};
use girt::{HistoryLimits, ObjectId, ObjectKind, Objects, PeelLimits, Repository};

use crate::Context;
use crate::common::{display_bytes, resolve_ref, stdout};

/// Commit-graph writing and verification.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Index every commit reachable from a reference, to speed up history queries.
    ///
    /// Prints `<checksum> <commits written> <layers>`. Commits that only a detached `HEAD` or a
    /// reflog reaches are left out, as with `git commit-graph write --reachable`. Don't prune
    /// objects while this runs. With --git, prints nothing on success.
    Write {
        /// Add a layer holding only the new commits, instead of rewriting the whole file.
        ///
        /// Prints `up to date` and writes nothing when every commit is already indexed.
        #[arg(long)]
        split: bool,
    },
    /// Check the commit-graph's checksums, and its records against the stored commits.
    ///
    /// Prints `ok`, or `none` when the repository has no commit-graph. With --git, prints nothing
    /// on success.
    Verify,
}

pub fn run(command: Command, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let report = match command {
        Command::Write { split } => write(&repository, split, context.git)?,
        Command::Verify => Some(verify(&repository)?.to_owned()),
    };
    if let Some(report) = report.filter(|_| !context.git) {
        writeln!(stdout(), "{report}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes a graph, or explains on stderr why this repository gets none.
///
/// Git exits 0 for both, and says why only when `core.commitGraph` is off, so `git` hides the
/// other warnings.
fn write(repository: &Repository, split: bool, git: bool) -> Result<Option<String>> {
    let enabled = repository.config().boolean("core", None, "commitGraph")?;
    if enabled == Some(false) {
        eprintln!("warning: no commit-graph written: core.commitGraph is false");
        return Ok(None);
    }
    if !repository.shallow_roots().is_empty() {
        if !git {
            eprintln!("warning: no commit-graph written: the repository is shallow");
        }
        return Ok(None);
    }
    let roots = roots(repository, git)?;
    if roots.is_empty() {
        if !git {
            eprintln!("warning: no commit-graph written: no reference reaches a commit");
        }
        return Ok(None);
    }
    if split && indexed(repository, &roots)? {
        return Ok(Some("up to date".to_owned()));
    }
    let mode = if split {
        GraphWriteMode::Incremental
    } else {
        GraphWriteMode::Full
    };
    let report = repository
        .write_commit_graph_with(&roots, mode, HistoryLimits::trusted())
        .wrap_err("writing the commit-graph")?;
    Ok(Some(format!(
        "{} {} {}",
        report.checksum, report.commits_written, report.layers
    )))
}

/// The distinct commits that references point to, directly or through tags.
///
/// A reference to a missing object is left out with a warning, so that one broken reference
/// doesn't cost the repository its graph.
fn roots(repository: &Repository, git: bool) -> Result<Vec<ObjectId>> {
    let references = repository.references().wrap_err("opening references")?;
    let objects = repository.objects()?;
    let mut roots = Vec::new();
    for reference in references.list().wrap_err("listing references")? {
        let Some(id) = resolve_ref(&references, &reference.name)? else {
            continue;
        };
        match objects.peel(id, PeelLimits::default(), &AtomicBool::new(false)) {
            Ok(peeled) if peeled.kind == ObjectKind::Commit => roots.push(peeled.target),
            Ok(_) => {}
            Err(_) if git => {}
            Err(error) => {
                let name = display_bytes(reference.name.as_bytes());
                eprintln!("warning: leaving out {name}: {error}");
            }
        }
    }
    roots.sort_unstable();
    roots.dedup();
    Ok(roots)
}

/// Whether the current graph covers `roots`, and so everything they reach.
fn indexed(repository: &Repository, roots: &[ObjectId]) -> Result<bool> {
    let graph = open(repository)?;
    Ok(graph.is_some_and(|graph| roots.iter().all(|&root| graph.get(root).is_some())))
}

/// Checks the graph against commit objects read without its help.
fn verify(repository: &Repository) -> Result<&'static str> {
    let Some(graph) = open(repository)? else {
        return Ok("none");
    };
    let objects: Objects = repository.objects()?.without_commit_graph();
    graph
        .verify(&objects)
        .wrap_err("verifying the commit-graph")?;
    Ok("ok")
}

/// Loads the graph with its checksums checked, whatever `core.commitGraph` says.
fn open(repository: &Repository) -> Result<Option<CommitGraph>> {
    CommitGraph::open(repository.object_dir(), repository.object_format())
        .wrap_err("reading the commit-graph")
}
