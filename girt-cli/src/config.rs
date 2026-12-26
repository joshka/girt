//! `girt config` and `girt remote`: read and edit configuration, manage and query remotes.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use clap_complete::ArgValueCandidates;
use color_eyre::eyre::{Result, WrapErr as _, bail, eyre};
use girt::Repository;
use girt::config::Origin;
use girt::fetch::{AdvertisementKind, FetchLimits};
use girt::remote::{Remote, RemoteConfig};
use girt::transport::TransportControl;

use crate::common::{display_bytes, stdout, write_line};
use crate::remote_edit::{self, UrlChange};
use crate::transfer::environment;
use crate::{Context, complete};

/// Largest local config file `set`/`unset` will edit.
pub const MAX_CONFIG_BYTES: usize = 16 << 20;

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Print the effective (last) value of a key (≈ `git config --get`).
    ///
    /// Exits with status 1 when the key is not set.
    Get {
        /// Key as `section.name` or `section.subsection.name`.
        #[arg(add = ArgValueCandidates::new(complete::config_keys))]
        key: String,
    },
    /// List every effective entry as `key=value`, lowest precedence first (≈ `git config --list`).
    ///
    /// Section and variable names are lowercased; subsections keep their case. A valueless
    /// (implicit true) entry prints the key alone.
    List {
        /// Prefix each entry with its origin (`file:<path>` or `command line:`) and a tab.
        #[arg(long)]
        show_origin: bool,
    },
    /// Set a key in the repository's local config file, replacing its last local occurrence.
    Set {
        /// Key as `section.name` or `section.subsection.name`.
        #[arg(add = ArgValueCandidates::new(complete::config_keys))]
        key: String,
        /// New value.
        value: String,
    },
    /// Remove every occurrence of a key from the repository's local config file.
    Unset {
        /// Key as `section.name` or `section.subsection.name`.
        #[arg(add = ArgValueCandidates::new(complete::config_keys))]
        key: String,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum RemoteCommand {
    /// List configured remotes, one name per line (≈ `git remote [-v]`; `--urls` is `-v`).
    List {
        /// Also print fetch and push URLs (`<name>\t<url> (fetch|push)`).
        #[arg(short, long)]
        urls: bool,
    },
    /// Add a remote that fetches every branch into `refs/remotes/<name>/`.
    Add {
        /// Remote name.
        name: String,
        /// Fetch (and push) URL.
        url: String,
    },
    /// Remove a remote, its settings and its remote-tracking refs.
    ///
    /// Deletes the refs under `refs/remotes/` that its fetch refspecs write, with their reflogs,
    /// unless another remote writes them too. Branches lose their settings for the remote.
    Remove {
        /// Remote name.
        #[arg(add = ArgValueCandidates::new(complete::remotes))]
        name: String,
    },
    /// Print a remote's URL as fetches use it, after `insteadOf` rewriting.
    GetUrl {
        /// Print the URL that pushes use.
        #[arg(long)]
        push: bool,
        /// Print every URL, one per line.
        #[arg(long)]
        all: bool,
        /// Remote name.
        #[arg(add = ArgValueCandidates::new(complete::remotes))]
        name: String,
    },
    /// Change a remote's URLs in the repository's local config file.
    ///
    /// `set-url origin <new>` replaces the only URL. A remote with several needs the exact URL to
    /// replace as well; Git takes a regular expression there.
    SetUrl {
        /// Change the URLs that only pushes use (`pushurl`).
        #[arg(long)]
        push: bool,
        /// Add the URL after the existing ones.
        #[arg(long, conflicts_with = "delete")]
        add: bool,
        /// Delete the URL equal to this one.
        #[arg(long)]
        delete: bool,
        /// Remote name.
        #[arg(add = ArgValueCandidates::new(complete::remotes))]
        name: String,
        /// New URL, or the URL to delete.
        url: String,
        /// URL to replace.
        #[arg(conflicts_with_all = ["add", "delete"])]
        old: Option<String>,
    },
    /// Show a remote's URLs and refspecs.
    Show {
        /// Remote name.
        #[arg(add = ArgValueCandidates::new(complete::remotes))]
        name: String,
    },
    /// List the references a remote advertises as `<id>\t<ref>` (≈ `git ls-remote`).
    ///
    /// Accepts a configured remote name, a local path, a `file://` or `http(s)://` URL, or SSH
    /// (`ssh://` and `[user@]host:path`) on macOS/Linux. A URL uses the same URL rewrites,
    /// credential helpers and `http.*` settings as a configured remote.
    /// SSH uses normal OpenSSH config and configured commands; terminal prompts are unavailable.
    /// Peeled annotated tags print as
    /// `<ref>^{}` lines after their tag.
    Heads {
        /// Remote name or URL.
        #[arg(add = ArgValueCandidates::new(complete::remotes))]
        remote: String,
    },
}

pub fn run(command: Command, context: &Context) -> Result<ExitCode> {
    match command {
        Command::Get { key } => get(&key, context),
        Command::List { show_origin } => list(show_origin, context),
        Command::Set { key, value } => set(&key, &value, context),
        Command::Unset { key } => unset(&key, context),
    }
}

pub fn remote(command: RemoteCommand, context: &Context) -> Result<ExitCode> {
    match command {
        RemoteCommand::List { urls } => remote_list(urls, context),
        RemoteCommand::Add { name, url } => remote_add(&name, &url, context),
        RemoteCommand::Remove { name } => remote_edit::remove(&name, context),
        RemoteCommand::GetUrl { push, all, name } => {
            remote_edit::get_url(&name, push, all, context)
        }
        RemoteCommand::SetUrl {
            push,
            add,
            delete,
            name,
            url,
            old,
        } => {
            let change = match (add, delete) {
                (true, _) => UrlChange::Add(&url),
                (_, true) => UrlChange::Delete(&url),
                _ => UrlChange::Replace {
                    new: &url,
                    old: old.as_deref(),
                },
            };
            remote_edit::set_url(&name, push, change, context)
        }
        RemoteCommand::Show { name } => remote_show(&name, context),
        RemoteCommand::Heads { remote } => remote_heads(&remote, context),
    }
}

/// Splits `section[.subsection].name` the way Git does: subsection is everything between the
/// first and last dots.
fn split_key(key: &str) -> Result<(&str, Option<&str>, &str)> {
    let (section, rest) = key
        .split_once('.')
        .ok_or_else(|| eyre!("key `{key}` does not contain a section"))?;
    let (subsection, name) = match rest.rsplit_once('.') {
        Some((subsection, name)) => (Some(subsection), name),
        None => (None, rest),
    };
    if section.is_empty() || name.is_empty() {
        bail!("invalid key `{key}`");
    }
    Ok((section, subsection, name))
}

fn get(key: &str, context: &Context) -> Result<ExitCode> {
    let (section, subsection, name) = split_key(key)?;
    let repository = context.repository()?;
    let value = repository
        .config()
        .value(section, subsection.map(str::as_bytes), name);
    let Some(value) = value else {
        return Ok(ExitCode::from(1));
    };
    let mut out = stdout();
    // Git prints an implicit boolean as `true` under `--get`.
    write_line(&mut out, value.unwrap_or(b"true"))?;
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn list(show_origin: bool, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let base = repository.worktree().unwrap_or(repository.git_dir());
    let mut out = stdout();
    for entry in repository.config().entries() {
        if show_origin {
            write_origin(&mut out, entry.origin.as_ref(), base)?;
            out.write_all(b"\t")?;
        }
        out.write_all(&entry.section.to_ascii_lowercase())?;
        if let Some(subsection) = &entry.subsection {
            out.write_all(b".")?;
            out.write_all(subsection)?;
        }
        out.write_all(b".")?;
        out.write_all(&entry.name.to_ascii_lowercase())?;
        if let Some(value) = &entry.value {
            out.write_all(b"=")?;
            out.write_all(value)?;
        }
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Writes Git's `--show-origin` label; files inside the repository are shown relative to it.
fn write_origin(out: &mut impl Write, origin: Option<&Origin>, base: &Path) -> Result<()> {
    let Some(origin) = origin else {
        return Ok(out.write_all(b"command line:")?);
    };
    match &origin.location.path {
        Some(path) => {
            let shown = path.strip_prefix(base).unwrap_or(path);
            write!(out, "file:{}", shown.display())?;
        }
        None => out.write_all(b"command line:")?,
    }
    Ok(())
}

fn set(key: &str, value: &str, context: &Context) -> Result<ExitCode> {
    let (section, subsection, name) = split_key(key)?;
    let subsection = subsection.map(str::as_bytes);
    let repository = context.repository()?;
    let mut edit = repository
        .edit_config(MAX_CONFIG_BYTES)
        .wrap_err("opening local config")?;
    let document = edit.document_mut();
    let last = last_occurrence(document.config(), section, subsection, name);
    match last {
        Some(index) => document.set_value(index, value.as_bytes()),
        None => document.append(section, subsection, name, value.as_bytes()),
    }
    .wrap_err_with(|| format!("setting {key}"))?;
    edit.commit().wrap_err("writing local config")?;
    Ok(ExitCode::SUCCESS)
}

fn unset(key: &str, context: &Context) -> Result<ExitCode> {
    let (section, subsection, name) = split_key(key)?;
    let subsection = subsection.map(str::as_bytes);
    let repository = context.repository()?;
    let mut edit = repository
        .edit_config(MAX_CONFIG_BYTES)
        .wrap_err("opening local config")?;
    let document = edit.document_mut();
    let mut removed = false;
    // Remove from the end so earlier occurrence indexes stay valid.
    while let Some(index) = last_occurrence(document.config(), section, subsection, name) {
        document
            .remove(index)
            .wrap_err_with(|| format!("unsetting {key}"))?;
        removed = true;
    }
    if !removed {
        edit.abort().wrap_err("releasing local config")?;
        // Git exits 5 when there is nothing to unset.
        return Ok(ExitCode::from(5));
    }
    edit.commit().wrap_err("writing local config")?;
    Ok(ExitCode::SUCCESS)
}

/// Index of the last entry matching a key (section and name compared case-insensitively).
fn last_occurrence(
    config: &girt::Config,
    section: &str,
    subsection: Option<&[u8]>,
    name: &str,
) -> Option<usize> {
    config.entries().iter().rposition(|entry| {
        entry.section.eq_ignore_ascii_case(section.as_bytes())
            && entry.subsection.as_deref() == subsection
            && entry.name.eq_ignore_ascii_case(name.as_bytes())
    })
}

/// Finds a configured remote by name.
pub fn find_remote(repository: &Repository, name: &str) -> Result<Remote> {
    Remote::find(repository.config(), name.as_bytes())
        .wrap_err_with(|| format!("reading remote {name}"))?
        .ok_or_else(|| eyre!("no such remote `{name}`"))
}

/// Push URLs as Git reports them: explicit `pushurl`s, else the fetch URLs.
fn push_urls(remote: &Remote) -> &[Vec<u8>] {
    match remote.configured_push_urls() {
        [] => remote.urls(),
        urls => urls,
    }
}

fn remote_list(urls: bool, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let mut out = stdout();
    let mut names = Remote::names(repository.config());
    names.sort_unstable();
    for name in names {
        if !urls {
            write_line(&mut out, name)?;
            continue;
        }
        let remote = Remote::find(repository.config(), name)?
            .ok_or_else(|| eyre!("remote {} vanished", display_bytes(name)))?;
        for url in remote.fetch_url().into_iter() {
            write_url(&mut out, name, url, "fetch")?;
        }
        for url in push_urls(&remote) {
            write_url(&mut out, name, url, "push")?;
        }
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn write_url(out: &mut impl Write, name: &[u8], url: &[u8], kind: &str) -> Result<()> {
    out.write_all(name)?;
    out.write_all(b"\t")?;
    out.write_all(url)?;
    writeln!(out, " ({kind})")?;
    Ok(())
}

fn remote_add(name: &str, url: &str, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let mut edit = repository
        .edit_config(MAX_CONFIG_BYTES)
        .wrap_err("opening local config")?;
    let fetch = format!("+refs/heads/*:refs/remotes/{name}/*");
    RemoteConfig::new(edit.document_mut())
        .add(name.as_bytes(), url.as_bytes(), &[fetch.as_bytes()])
        .wrap_err_with(|| format!("adding remote {name}"))?;
    edit.commit().wrap_err("writing local config")?;
    Ok(ExitCode::SUCCESS)
}

fn remote_show(name: &str, context: &Context) -> Result<ExitCode> {
    if context.git {
        bail!("--git is not supported for `remote show` (git contacts the remote)");
    }
    let repository = context.repository()?;
    let remote = find_remote(&repository, name)?;
    let mut out = stdout();
    writeln!(out, "name\t{name}")?;
    for url in remote.urls() {
        writeln!(out, "url\t{}", display_bytes(url))?;
    }
    for url in push_urls(&remote) {
        writeln!(out, "pushurl\t{}", display_bytes(url))?;
    }
    for spec in remote.fetch_refspecs().specs() {
        writeln!(out, "fetch\t{}", display_bytes(spec.as_bytes()))?;
    }
    for spec in remote.push_refspecs().specs() {
        writeln!(out, "push\t{}", display_bytes(spec.as_bytes()))?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn remote_heads(target: &str, context: &Context) -> Result<ExitCode> {
    // A configured remote name wins; otherwise the argument is a URL or path.
    let repository = match context.repository() {
        Ok(repository) => Some(repository),
        Err(error) if is_no_repository(&error) => None,
        // As in Git, a repository that can't be read is not a reason to ignore its settings.
        Err(error) => return Err(error),
    };
    let configured = repository.as_ref().filter(|repository| {
        Remote::find(repository.config(), target.as_bytes())
            .ok()
            .flatten()
            .is_some()
    });
    let mut progress = crate::progress::Progress::new(context.progress);
    let discovery = match configured {
        Some(repository) => {
            girt::workflow::remote_refs(repository, target, &context.environment, &mut progress)
                .wrap_err_with(|| format!("listing {target}"))?
        }
        None => {
            let config = match &repository {
                Some(repository) => repository.config().clone(),
                None => context.user_config()?,
            };
            girt::workflow::remote_refs_at_url(
                target,
                &config,
                FetchLimits::trusted(),
                &environment(context)?,
                TransportControl::new(&AtomicBool::new(false)),
                &mut progress,
            )
            // The URL may hold a password, so it stays out of the message.
            .wrap_err("listing the given URL")?
        }
    };
    let mut out = stdout();
    for reference in &discovery.advertisement.refs {
        write!(out, "{}\t", reference.id)?;
        out.write_all(reference.name.as_bytes())?;
        if reference.kind == AdvertisementKind::PeeledHint {
            out.write_all(b"^{}")?;
        }
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn is_no_repository(error: &color_eyre::Report) -> bool {
    matches!(
        error.downcast_ref::<girt::OpenError>(),
        Some(girt::OpenError::NotFound(_))
    )
}
