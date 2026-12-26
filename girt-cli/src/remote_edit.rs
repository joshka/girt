//! `girt remote remove`, `get-url` and `set-url`.

use std::io::Write as _;
use std::process::ExitCode;

use color_eyre::eyre::{Result, WrapErr as _, bail, eyre};
use girt::config::Document;
use girt::refs::{Expected, RefEdit, Reference, Reflog};
use girt::remote::{
    ConfiguredRefspec, ConfiguredRefspecKind, Direction, Remote, RemoteConfig, RemoteKey,
    RemoteUrls,
};
use girt::{Config, Repository};

use crate::Context;
use crate::common::{display_bytes, stdout, write_line};
use crate::config::MAX_CONFIG_BYTES;

/// What `girt remote set-url` does with the URL it is given.
#[derive(Clone, Copy, Debug)]
pub enum UrlChange<'a> {
    /// Replace the URL equal to `old`, or the only URL.
    Replace {
        new: &'a str,
        old: Option<&'a str>,
    },
    Add(&'a str),
    Delete(&'a str),
}

/// Deletes the remote's tracking refs, then its configuration.
///
/// The configuration stays locked throughout and goes last, so an interrupted removal can be
/// repeated: the refspecs that identify the remaining refs are still there.
pub fn remove(name: &str, context: &Context) -> Result<ExitCode> {
    let mut edit = context
        .repository()?
        .edit_config(MAX_CONFIG_BYTES)
        .wrap_err("opening local config")?;
    // Reads the refspecs again now that nobody else can change them.
    let repository = context.repository()?;
    RemoteConfig::new(edit.document_mut())
        .remove(name.as_bytes())
        .wrap_err_with(|| format!("removing remote {name}"))?;

    let fetched = fetched_refs(&repository, name)?;
    let (tracking, kept): (Vec<_>, Vec<_>) = fetched
        .into_iter()
        .partition(|reference| reference.name.as_bytes().starts_with(b"refs/remotes/"));
    delete_refs(&repository, tracking)?;
    edit.commit()
        .wrap_err("writing local config, after deleting the remote-tracking refs")?;

    for reference in kept {
        eprintln!(
            "kept {}, which is outside refs/remotes/",
            display_bytes(reference.name.as_bytes())
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints URLs as Git would use them, after `insteadOf` and `pushInsteadOf`.
pub fn get_url(name: &str, push: bool, all: bool, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let config = repository.config();
    let remote = RemoteUrls::find(config, name.as_bytes())
        .wrap_err_with(|| format!("reading remote {name}"))?
        .ok_or_else(|| eyre!("no such remote `{name}`"))?;
    let urls = if push {
        remote.push_urls()
    } else {
        remote.urls()
    };
    if urls.is_empty() {
        bail!("remote {name} has no URL");
    }

    let explicit_push = push && !remote.configured_push_urls().is_empty();
    let shown: Vec<_> = urls
        .iter()
        .map(|url| display_url(url, push, explicit_push, config))
        .collect::<Result<_>>()?;
    let mut shown = if push && !explicit_push {
        prefer_push_rewrites(shown, urls, config)?
    } else {
        shown
    };
    if !all {
        shown.truncate(1);
    }
    let mut out = stdout();
    for url in shown {
        write_line(&mut out, &url)?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Edits the URLs in the repository's own configuration file.
pub fn set_url(
    name: &str,
    push: bool,
    change: UrlChange<'_>,
    context: &Context,
) -> Result<ExitCode> {
    let key = if push {
        RemoteKey::PushUrl
    } else {
        RemoteKey::Url
    };
    let repository = context.repository()?;
    let mut edit = repository
        .edit_config(MAX_CONFIG_BYTES)
        .wrap_err("opening local config")?;
    let document = edit.document_mut();
    let urls = local_urls(document.config(), name, push);
    let mut remotes = RemoteConfig::new(document);
    let changed = match change {
        UrlChange::Add(url) => remotes.append(name.as_bytes(), key, url.as_bytes()),
        UrlChange::Replace { new, old: None } => match urls.len() {
            0 => remotes.append(name.as_bytes(), key, new.as_bytes()),
            1 => remotes.set(name.as_bytes(), key, 0, new.as_bytes()),
            count => bail!("remote {name} has {count} URLs; name the one to replace"),
        },
        UrlChange::Replace {
            new,
            old: Some(old),
        } => remotes.set(name.as_bytes(), key, find_url(&urls, old)?, new.as_bytes()),
        UrlChange::Delete(url) => {
            let index = find_url(&urls, url)?;
            if !push && urls.len() == 1 {
                bail!("not deleting the only URL of remote {name}");
            }
            remotes.remove_value(name.as_bytes(), key, index)
        }
    };
    changed.wrap_err_with(|| format!("changing the URL of remote {name}"))?;
    edit.commit().wrap_err("writing local config")?;
    Ok(ExitCode::SUCCESS)
}

/// The refs this remote's refspecs write, except those another remote also writes.
fn fetched_refs(repository: &Repository, name: &str) -> Result<Vec<Reference>> {
    let config = repository.config();
    let removed = fetch_refspecs(config, name.as_bytes())?;
    let mut others = Vec::new();
    for other in Remote::names(config) {
        if other != name.as_bytes() {
            others.push(fetch_refspecs(config, other)?);
        }
    }
    let references = repository.references()?;
    let mut fetched = references.list().wrap_err("listing references")?;
    fetched.retain(|reference| {
        let name = reference.name.as_bytes();
        writes(&removed, name) && !others.iter().any(|other| writes(other, name))
    });
    Ok(fetched)
}

fn fetch_refspecs(config: &Config, name: &[u8]) -> Result<Vec<ConfiguredRefspec>> {
    config
        .values("remote", Some(name), "fetch")
        .map(|value| ConfiguredRefspec::parse(Direction::Fetch, value.unwrap_or_default()))
        .collect::<Result<_, _>>()
        .wrap_err_with(|| {
            format!(
                "reading the fetch refspecs of remote {}",
                display_bytes(name)
            )
        })
}

/// Whether fetching with these refspecs can update `reference`.
fn writes(refspecs: &[ConfiguredRefspec], reference: &[u8]) -> bool {
    let excluded = |source: &[u8]| {
        refspecs
            .iter()
            .filter(|refspec| refspec.kind() == ConfiguredRefspecKind::Exclusion)
            .filter_map(ConfiguredRefspec::source)
            .any(|pattern| wildcard(pattern, source).is_some())
    };
    refspecs.iter().any(|refspec| {
        let (Some(source), Some(destination)) = (refspec.source(), refspec.destination()) else {
            return false;
        };
        wildcard(destination, reference)
            .is_some_and(|matched| !excluded(&substitute(source, matched)))
    })
}

/// What `*` stands for when `pattern` matches `name`; empty when an exact pattern matches.
fn wildcard<'a>(pattern: &[u8], name: &'a [u8]) -> Option<&'a [u8]> {
    match pattern.iter().position(|byte| *byte == b'*') {
        Some(star) => name
            .strip_prefix(&pattern[..star])?
            .strip_suffix(&pattern[star + 1..]),
        None => (pattern == name).then_some(b"".as_slice()),
    }
}

fn substitute(pattern: &[u8], matched: &[u8]) -> Vec<u8> {
    match pattern.iter().position(|byte| *byte == b'*') {
        Some(star) => [&pattern[..star], matched, &pattern[star + 1..]].concat(),
        None => pattern.to_vec(),
    }
}

/// Deletes refs and their reflogs in one transaction, if none has moved since it was listed.
fn delete_refs(repository: &Repository, references: Vec<Reference>) -> Result<()> {
    let edits: Vec<_> = references
        .into_iter()
        .map(|reference| {
            let expected = Expected::Value(reference.target);
            RefEdit::new(reference.name, None, expected, Reflog::Delete)
        })
        .collect();
    repository
        .references()?
        .transaction(&edits)
        .wrap_err("deleting remote-tracking refs; the remote is still configured")?;
    Ok(())
}

/// Keeps only the URLs that `pushInsteadOf` changed, if it changed any: Git treats those as the
/// remote's push URLs.
fn prefer_push_rewrites(
    shown: Vec<Vec<u8>>,
    urls: &[Vec<u8>],
    config: &Config,
) -> Result<Vec<Vec<u8>>> {
    let mut rewritten = Vec::new();
    for (shown, url) in shown.iter().zip(urls) {
        if *shown != display_url(url, false, false, config)? {
            rewritten.push(shown.clone());
        }
    }
    Ok(if rewritten.is_empty() {
        shown
    } else {
        rewritten
    })
}

/// The library rewrites a remote's first URL, so this gives it a remote with only `url`.
fn display_url(url: &[u8], push: bool, explicit_push: bool, config: &Config) -> Result<Vec<u8>> {
    let key = if explicit_push { "pushurl" } else { "url" };
    let mut document = Document::parse(b"")?;
    document.append("remote", Some(b"remote"), key, url)?;
    let remote = RemoteUrls::find(document.config(), b"remote")?.expect("just added");
    let rewritten = if push {
        remote.push_display_url(config)?
    } else {
        remote.fetch_display_url(config)?
    };
    Ok(rewritten.expect("the remote has a URL"))
}

fn local_urls(config: &Config, name: &str, push: bool) -> Vec<Option<Vec<u8>>> {
    let key = if push { "pushurl" } else { "url" };
    config
        .values("remote", Some(name.as_bytes()), key)
        .map(|value| value.map(<[u8]>::to_vec))
        .collect()
}

fn find_url(urls: &[Option<Vec<u8>>], url: &str) -> Result<usize> {
    urls.iter()
        .position(|configured| configured.as_deref() == Some(url.as_bytes()))
        .ok_or_else(|| eyre!("no URL `{url}` in the local config"))
}
