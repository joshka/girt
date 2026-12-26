//! Bundle files as the source of a clone or fetch.
use std::ffi::OsString;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::TransferError;
use crate::Config;
use crate::bundle::{self, Bundle};
use crate::fetch::{FetchLimits, FetchWorkflowError, RemoteDiscovery};
use crate::refs::RefName;

/// The bundle file a local URL names, as Git finds it.
///
/// Any file that starts like a bundle is one, whatever it is called. If nothing exists at `path`,
/// `<path>.bundle` is tried.
pub(super) fn find(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        return is_bundle(path).then(|| path.to_owned());
    }
    let mut name = OsString::from(path);
    name.push(".bundle");
    let path = PathBuf::from(name);
    is_bundle(&path).then_some(path)
}

/// Reads a whole bundle, which the parsed [`Bundle`] borrows.
pub(super) fn read(path: &Path, limits: FetchLimits) -> Result<Vec<u8>, TransferError> {
    let header = bundle::Limits::default().max_header_bytes;
    let max = limits.max_pack_bytes.saturating_add(header);
    let bytes = read_start(path, max.saturating_add(1))?;
    if bytes.len() > max {
        return Err(bundle::Error::Limit("file bytes").into());
    }
    Ok(bytes)
}

/// Lists a bundle's references as a remote's.
///
/// Reads no more than the largest allowed header, however large the pack is.
pub(super) fn discover(path: &Path) -> Result<RemoteDiscovery, TransferError> {
    let bytes = read_start(path, bundle::Limits::default().max_header_bytes)?;
    let bundle = Bundle::parse(&bytes)?;
    RemoteDiscovery::from_advertisement(bundle.advertisement())
        .map_err(|error| TransferError::Fetch(Box::new(FetchWorkflowError::Transfer(error))))
}

/// The branch a clone takes the bundle's `HEAD` to be on.
///
/// A bundle doesn't record which branch `HEAD` was on. Like Git, prefers `init.defaultBranch`, or
/// `master` without it, and otherwise takes the last listed branch at that commit.
pub(super) fn default_branch(bundle: &Bundle<'_>, config: &Config) -> Option<RefName> {
    let references = bundle.references();
    let head = references
        .iter()
        .find(|reference| reference.name == RefName::HEAD)?;
    let default = config
        .value("init", None, "defaultbranch")
        .flatten()
        .unwrap_or(b"master");
    let default = [b"refs/heads/", default].concat();
    let mut last = None;
    for reference in references {
        let name = reference.name.as_bytes();
        if reference.id != head.id || !name.starts_with(b"refs/heads/") {
            continue;
        }
        if name == default {
            return Some(reference.name.clone());
        }
        last = Some(reference.name.clone());
    }
    last
}

fn read_start(path: &Path, max: usize) -> Result<Vec<u8>, TransferError> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(max as u64).read_to_end(&mut bytes))
        .map_err(TransferError::local)?;
    Ok(bytes)
}

fn is_bundle(path: &Path) -> bool {
    let mut start = [0; 16];
    path.is_file()
        && File::open(path)
            .and_then(|mut file| file.read_exact(&mut start))
            .is_ok()
        && matches!(&start, b"# v2 git bundle\n" | b"# v3 git bundle\n")
}

impl From<bundle::Error> for TransferError {
    fn from(error: bundle::Error) -> Self {
        Self::Bundle(Box::new(error))
    }
}
