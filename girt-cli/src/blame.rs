//! Structured blame ranges, deliberately independent of Git's human display format.
use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use clap_complete::ArgValueCompleter;
use color_eyre::eyre::{Result, bail};
use girt::blame::Options;

use crate::{Context, common, complete};

/// Attribute file lines to their originating commits.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Literal repository-relative file path.
    path: String,
    /// Include the canonical author email for each range.
    #[arg(short = 'e', long)]
    email: bool,
    /// Look past this commit and blame whoever last changed the lines before it. May be repeated.
    #[arg(long, value_name = "REV", add = ArgValueCompleter::new(complete::revisions))]
    ignore_rev: Vec<String>,
    /// Look past every commit listed in this file, one full ID per line. May be repeated.
    ///
    /// Adds to the files `blame.ignoreRevsFile` names; an empty argument discards them and any
    /// earlier `--ignore-revs-file`. Unlike Git, a relative path starts at the current directory
    /// rather than the top of the working tree.
    #[arg(long, value_name = "FILE")]
    ignore_revs_file: Vec<OsString>, // `PathBuf` would refuse the empty argument.
    /// Revision to attribute.
    #[arg(default_value = "HEAD")]
    revision: String,
}

pub fn run(args: Args, context: &Context) -> Result<ExitCode> {
    if context.git {
        bail!("blame has structured range output; --git is unsupported");
    }
    let handle = girt::Repo::new(context.repository()?);
    let repository = handle.repository();
    let objects = repository.objects()?;
    let mailmap = if args.email {
        common::mailmap(context, repository, &objects)?
    } else {
        girt::mailmap::Mailmap::default()
    };
    let files = &args.ignore_revs_file;
    let reset = files.iter().rposition(|path| path.is_empty());
    let mut ignored = match reset {
        Some(_) => std::collections::HashSet::new(),
        None => handle.configured_ignored_revisions()?,
    };
    for path in &files[reset.map_or(0, |index| index + 1)..] {
        ignored.extend(handle.read_ignored_revisions(path)?);
    }
    for revision in &args.ignore_rev {
        ignored.insert(common::resolve_commit(repository, &objects, revision)?);
    }
    let options = Options::default().with_ignored(ignored);

    let mut emails = std::collections::HashMap::new();
    let mut out = common::stdout();
    // A new handle per attempt reads objects a lazy fetch installed; blame reports one missing
    // version at a time.
    let hunks = crate::lazy_fetch::retry(context, repository, || {
        let handle = girt::Repo::new(context.repository()?);
        Ok::<_, color_eyre::eyre::Report>(handle.blame_with_options(
            &args.revision,
            args.path.as_bytes(),
            &options,
            &AtomicBool::new(false),
        )?)
    })?;
    for hunk in hunks {
        if args.email {
            let email = match emails.entry(hunk.commit) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let commit = objects.read_commit(hunk.commit)?;
                    let author = commit
                        .author()?
                        .ok_or_else(|| color_eyre::eyre::eyre!("commit has no author"))?;
                    let author = mailmap.resolve_signature(author);
                    entry.insert(author.email.to_vec())
                }
            };
            write!(out, "<{}> ", common::display_bytes(email))?;
        }
        writeln!(
            out,
            "{} {} {} {} {}",
            hunk.commit,
            hunk.final_start,
            hunk.line_count,
            hunk.original_start,
            common::display_bytes(&hunk.original_path)
        )?;
    }
    Ok(ExitCode::SUCCESS)
}
