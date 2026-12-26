//! `girt add`: stage working files.

use std::ffi::OsString;
use std::io::Write as _;
use std::process::ExitCode;

use color_eyre::eyre::{Result, WrapErr as _, bail};
use girt::pathspec::Pathspec;

use crate::Context;
use crate::common::{stdout, write_path};

/// Copy the current content of files into the index, for the next commit.
///
/// Takes new, changed and deleted files alike, and skips ignored ones. Content is converted as
/// `.gitattributes` and `core.autocrlf` ask, running filter programs such as Git LFS. Prints one
/// `staged` or `removed` line for each path; `--git` prints nothing, like `git add`.
///
/// Unlike Git, girt doesn't stage submodules or nested repositories. It names each selected path
/// that it left out on stderr, stages the others, and exits with status 1.
#[derive(Debug, clap::Args)]
pub struct AddArgs {
    /// Stage every change in the repository, wherever the command runs.
    #[arg(short = 'A', long, conflicts_with = "pathspecs")]
    all: bool,
    /// Files, directories or patterns to stage; `.` is the current directory.
    #[arg(required_unless_present = "all")]
    pathspecs: Vec<OsString>,
}

pub fn add(args: &AddArgs, context: &Context) -> Result<ExitCode> {
    if args.pathspecs.iter().any(|spec| spec.is_empty()) {
        bail!("an empty path selects nothing; use `.` for the current directory");
    }
    let repository = context.repository()?;
    let paths = if args.all {
        Pathspec::all()
    } else {
        context.pathspec(&repository, &args.pathspecs)?
    };
    let rules = repository
        .ignore_rules(&context.environment)
        .wrap_err("loading ignore rules")?;
    let mut filters = repository
        .filters(&context.environment, girt::filter::Commands::Run)
        .wrap_err("loading attributes")?;
    let report = repository
        .stage(&paths, &rules, &mut filters)
        .wrap_err("staging")?;

    let mut out = stdout();
    if !context.git {
        for staged in &report.staged {
            out.write_all(b"staged ")?;
            write_path(&mut out, &staged.path, true)?;
        }
        for removed in &report.removed {
            out.write_all(b"removed ")?;
            write_path(&mut out, removed, true)?;
        }
    }
    out.flush()?;

    for staged in &report.staged {
        let path = girt::display::quote_path(&staged.path);
        if let Some(warning) = &staged.warning {
            eprintln!("warning: in the working copy of {path}, {warning}");
        }
        if let Some(error) = &staged.skipped {
            eprintln!("warning: staged {path} without its filter: {error}");
        }
    }
    for refused in &report.refused {
        let path = girt::display::quote_path(&refused.path);
        eprintln!("not staged: {path}: {}", refused.reason);
    }
    Ok(if report.refused.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
