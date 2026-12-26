use super::{Copies, Options};
use crate::Repository;
use crate::config::InvalidValue;
use crate::config::values::{boolean, int};

/// Rename detection as `diff.renames` and `diff.renameLimit` configure it.
///
/// [`Repository::rewrite_options`] reads it. [`Self::enabled`] and [`Self::options`] are separate
/// because an explicit request for renames, like `git diff -M`, overrides `diff.renames` but still
/// uses the configured limit.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Configured {
    /// Whether `git diff` would detect renames without being asked to (default true).
    pub enabled: bool,
    /// The configured limit and copy policy, with [`Options::default`] for everything else.
    pub options: Options,
}

impl Repository {
    /// Reads the rename detection that `git diff` uses in this repository.
    ///
    /// | Setting | Value | Result |
    /// | --- | --- | --- |
    /// | `diff.renames` | unset or true | [`Configured::enabled`] |
    /// | | false | not enabled |
    /// | | `copies` or `copy`, in any case | enabled, with [`Copies::Modified`] |
    /// | `diff.renameLimit` | unset | the default [`Options::candidate_limit`], 1000 |
    /// | | zero or negative | no limit: `usize::MAX` |
    /// | | positive, such as `400` or `1k` | that limit |
    ///
    /// The last value in [`Self::config`] wins. Open the repository with
    /// [`ConfigInputs::git_default`](crate::config::ConfigInputs::git_default) to include the
    /// user's global configuration. Detection itself never reads configuration:
    /// [`Objects::detect_rewrites`](crate::Objects::detect_rewrites) and similar methods use the
    /// options they are given. Merges have their own settings, which this doesn't read.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidValue`] when either value is malformed, or when the limit doesn't fit the
    /// 32-bit integer Git accepts. As in Git, that includes values a later one overrides.
    ///
    /// # Examples
    ///
    /// ```
    /// use girt::{InitKind, ObjectFormat, Repository};
    ///
    /// let directory = tempfile::tempdir()?;
    /// let path = directory.path().join("r");
    /// Repository::init(ObjectFormat::Sha1, &path, InitKind::Bare)?;
    /// let config = path.join("config");
    /// let mut text = std::fs::read_to_string(&config)?;
    /// text.push_str("[diff]\nrenameLimit = 2k\n");
    /// std::fs::write(&config, text)?;
    ///
    /// let configured = Repository::open(&path)?.rewrite_options()?;
    /// assert!(configured.enabled);
    /// assert_eq!(configured.options.candidate_limit, 2048);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn rewrite_options(&self) -> Result<Configured, InvalidValue> {
        let config = self.config();
        let mut configured = Configured {
            enabled: true,
            options: Options::default(),
        };
        for value in config.values("diff", None, "renameLimit") {
            let limit = value.and_then(int);
            let limit = limit.ok_or(InvalidValue::new("diff", "renameLimit", value))?;
            configured.options.candidate_limit = match usize::try_from(limit) {
                Ok(limit) if limit > 0 => limit,
                _ => usize::MAX,
            };
        }
        for value in config.values("diff", None, "renames") {
            let copies = value.is_some_and(|value| {
                value.eq_ignore_ascii_case(b"copies") || value.eq_ignore_ascii_case(b"copy")
            });
            (configured.enabled, configured.options.copies) = if copies {
                (true, Copies::Modified)
            } else {
                let enabled = boolean(value);
                let enabled = enabled.ok_or(InvalidValue::new("diff", "renames", value))?;
                (enabled, Copies::Disabled)
            };
        }
        Ok(configured)
    }
}
