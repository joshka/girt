//! The commits blame looks past, as configured or listed in a file.
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{Error, Repo};
use crate::source_files::{FileError, os_path, read_optional};
use crate::{ObjectId, ObjectKind, PeelLimits, ReadLimits};

/// Largest accepted list, in bytes.
const MAX_BYTES: usize = 16 << 20;

impl Repo {
    /// Reads the commits `blame.ignoreRevsFile` lists, which [`Self::blame`] looks past.
    ///
    /// Every configured file is read with [`Self::read_ignored_revisions`]. An empty value discards
    /// the files before it, which are then not read. Git documents that reset, and Git 2.98 does
    /// it, but Git 2.56 ignores an empty value in configuration. A leading `~/` expands to `HOME`,
    /// other relative paths start at the working tree root, and a file marked `:(optional)` may be
    /// missing. Unlike Git, `~user/` is refused. Without the setting the result is empty.
    ///
    /// # Errors
    ///
    /// Returns [`Error::IgnoredRevisionsPath`] for a value that is not a usable path, and the
    /// errors of [`Self::read_ignored_revisions`].
    pub fn configured_ignored_revisions(&self) -> crate::Result<HashSet<ObjectId>> {
        let mut files = Vec::new();
        let config = self.repository().config();
        for value in config.values("blame", None, "ignorerevsfile") {
            let value = value.ok_or(Error::IgnoredRevisionsPath { value: Vec::new() })?;
            if value.is_empty() {
                files.clear();
                continue;
            }

            let (value, optional) = match value.strip_prefix(b":(optional)") {
                Some(value) => (value, true),
                None => (value, false),
            };
            files.push((self.configured_path(value)?, optional));
        }

        let mut ignored = HashSet::new();
        for (path, optional) in files {
            // Only a missing file is optional: Git fails for one it cannot look up.
            let missing = |error: io::Error| error.kind() == io::ErrorKind::NotFound;
            if optional && std::fs::metadata(&path).is_err_and(missing) {
                continue;
            }
            ignored.extend(self.read_ignored_revisions(&path)?);
        }
        Ok(ignored)
    }

    /// Reads a list of commits to ignore, as `git blame --ignore-revs-file` does.
    ///
    /// Each line holds one unabbreviated object ID. Blank lines, surrounding whitespace and text
    /// after `#` are skipped. Tags stand for the commits they point to, and IDs of absent objects
    /// are kept, although they match nothing. Pass the result to
    /// [`blame::Options::with_ignored`](crate::blame::Options::with_ignored).
    ///
    /// # Errors
    ///
    /// Returns [`Error::IgnoredRevisionsFile`] when the file is missing, unreadable or larger than
    /// 16 MiB, [`Error::IgnoredRevision`] for a line that is not an ID, and object read errors.
    pub fn read_ignored_revisions(
        &self,
        path: impl AsRef<Path>,
    ) -> crate::Result<HashSet<ObjectId>> {
        let path = path.as_ref();
        let format = self.repository().object_format();
        let objects = self.reader.snapshot()?;
        let mut ignored = HashSet::new();
        for (index, line) in read(path)?.split(|&byte| byte == b'\n').enumerate() {
            let id = line.split(|&byte| byte == b'#').next().unwrap_or_default();
            let id = id.trim_ascii();
            if id.is_empty() {
                continue;
            }

            let id = std::str::from_utf8(id).ok();
            let id = id.and_then(|id| ObjectId::from_hex(format, id).ok());
            let id = id.ok_or_else(|| Error::IgnoredRevision {
                path: path.to_owned(),
                line: index + 1,
            })?;
            ignored.insert(match objects.header(id, ReadLimits::default())? {
                Some(header) if header.kind() == ObjectKind::Tag => {
                    let cancel = AtomicBool::new(false);
                    objects.peel(id, PeelLimits::default(), &cancel)?.target
                }
                _ => id,
            });
        }
        Ok(ignored)
    }

    fn configured_path(&self, value: &[u8]) -> Result<PathBuf, Error> {
        let unusable = || Error::IgnoredRevisionsPath {
            value: value.to_vec(),
        };
        if let Some(rest) = value.strip_prefix(b"~/") {
            let home = self.environment.get("HOME").ok_or_else(unusable)?;
            return Ok(Path::new(home).join(os_path(rest).ok_or_else(unusable)?));
        }
        if value.starts_with(b"~") {
            return Err(unusable());
        }

        let path = os_path(value).ok_or_else(unusable)?;
        Ok(match self.repository().worktree() {
            Some(root) => root.join(path),
            None => path,
        })
    }
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    let source = match read_optional(path, MAX_BYTES) {
        Ok(Some(bytes)) => return Ok(bytes),
        Ok(None) => io::ErrorKind::NotFound.into(),
        Err(FileError::Io { source, .. }) => source,
        Err(FileError::TooLarge { .. }) => io::ErrorKind::FileTooLarge.into(),
        Err(FileError::NotFile) => io::Error::new(io::ErrorKind::InvalidInput, "not a file"),
    };
    Err(Error::IgnoredRevisionsFile {
        path: path.to_owned(),
        source,
    })
}
