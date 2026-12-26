use std::path::{Path, PathBuf};

use super::Mailmap;
use crate::source_files::expand_home;
use crate::workflow::Environment;
use crate::{Objects, Repository};

/// A mailmap source could not be read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A filesystem source could not be read.
    #[error("reading mailmap {path}: {source}")]
    Io {
        /// Selected source path.
        path: PathBuf,
        /// Underlying filesystem failure.
        source: std::io::Error,
    },
    /// Configuration contains a path or revision not representable on this platform.
    #[error("mailmap configuration has unsupported encoding or path expansion")]
    Configuration,
    /// Resolving or reading a blob failed.
    #[error("reading mailmap blob: {0}")]
    Object(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl Mailmap {
    /// Loads repository sources in increasing precedence: worktree `.mailmap`, configured blob,
    /// then configured file. Bare repositories default the blob to `HEAD:.mailmap`.
    ///
    /// Relative file paths use the repository worktree, or Git directory for a bare repository.
    /// Missing files and absent blob revisions are ignored. Other read failures are reported.
    /// This method reads only the repository's captured configuration; it never reads ambient
    /// environment variables, so a `mailmap.file` that starts with `~` is refused. Use
    /// [`Self::load_with_environment`] to expand it.
    ///
    /// # Errors
    ///
    /// Reports unreadable files, corrupt objects and unsupported configuration encodings.
    pub fn load(repository: &Repository, objects: &Objects) -> Result<Self, Error> {
        Self::load_with_environment(repository, objects, &Environment::default())
    }

    /// Loads repository sources as [`Self::load`] does, expanding home directories in
    /// `mailmap.file`.
    ///
    /// A leading `~/` expands to `HOME` from `environment`, and `~name/` through
    /// [`Environment::with_user_home_lookup`]. Nothing else is taken from `environment`.
    ///
    /// # Errors
    ///
    /// Reports the errors of [`Self::load`]. A home directory `environment` does not supply is
    /// [`Error::Configuration`].
    ///
    /// # Examples
    ///
    /// ```
    /// use girt::mailmap::Mailmap;
    /// use girt::workflow::Environment;
    ///
    /// let home = tempfile::tempdir()?;
    /// std::fs::write(home.path().join(".mailmap"), "New <new@e> <old@e>\n")?;
    /// let directory = tempfile::tempdir()?;
    /// let repo = girt::Repository::init(
    ///     girt::ObjectFormat::Sha1,
    ///     directory.path(),
    ///     girt::InitKind::Worktree,
    /// )?;
    /// let mut edit = repo.edit_config(1 << 20)?;
    /// edit.document_mut()
    ///     .append("mailmap", None, "file", b"~/.mailmap")?;
    /// edit.commit()?;
    /// let repo = girt::Repository::open(directory.path())?;
    ///
    /// let environment = Environment::default().with("HOME", home.path());
    /// let mailmap = Mailmap::load_with_environment(&repo, &repo.objects()?, &environment)?;
    ///
    /// assert_eq!(mailmap.resolve(b"Old", b"old@e").name, b"New");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn load_with_environment(
        repository: &Repository,
        objects: &Objects,
        environment: &Environment,
    ) -> Result<Self, Error> {
        let file = repository
            .config()
            .string("mailmap", None, "file")
            .filter(|value| !value.is_empty())
            .map(|value| expand_home(value, environment).map_err(|_| Error::Configuration))
            .transpose()?
            .map(|file| {
                let base = repository.worktree().unwrap_or(repository.git_dir());
                base.join(file)
            });
        Self::load_sources(repository, objects, file.as_deref())
    }

    /// Loads repository sources with an explicitly resolved replacement for `mailmap.file`.
    ///
    /// The supplied path replaces only the configured file source; worktree and blob sources
    /// retain their usual precedence. A relative path resolves against the process's current
    /// directory. To expand a home directory in the configured path, use
    /// [`Self::load_with_environment`].
    ///
    /// # Errors
    ///
    /// Reports the read and blob errors documented on [`Self::load`].
    pub fn load_with_file(
        repository: &Repository,
        objects: &Objects,
        file: &Path,
    ) -> Result<Self, Error> {
        Self::load_sources(repository, objects, Some(file))
    }

    fn load_sources(
        repository: &Repository,
        objects: &Objects,
        file: Option<&Path>,
    ) -> Result<Self, Error> {
        let mut map = Self::default();
        if let Some(worktree) = repository.worktree() {
            map.read_file(&worktree.join(".mailmap"))?;
        }
        let blob = repository
            .config()
            .string("mailmap", None, "blob")
            .or_else(|| repository.is_bare().then_some(b"HEAD:.mailmap"));
        if let Some(blob) = blob.filter(|b| !b.is_empty()) {
            let text = std::str::from_utf8(blob).map_err(|_| Error::Configuration)?;
            let revision = text.parse().map_err(|e| Error::Object(Box::new(e)))?;
            let resolver = crate::revision::Resolver::new(repository, objects)
                .map_err(|e| Error::Object(Box::new(e)))?;
            match resolver.resolve(&revision) {
                Ok(id) => {
                    let bytes = objects
                        .read_blob(id)
                        .map_err(|e| Error::Object(Box::new(e)))?;
                    map.extend(&bytes);
                }
                Err(
                    crate::revision::RevisionError::NotFound(_)
                    | crate::revision::RevisionError::NoPath { .. },
                ) => {}
                Err(error) => return Err(Error::Object(Box::new(error))),
            }
        }
        if let Some(file) = file {
            map.read_file(file)?;
        }
        Ok(map)
    }

    fn read_file(&mut self, path: &Path) -> Result<(), Error> {
        match std::fs::read(path) {
            Ok(bytes) => self.extend(&bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(Error::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        }
        Ok(())
    }
}
