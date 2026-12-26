use std::num::NonZeroUsize;
use std::path::PathBuf;

use super::{Error, State};
use crate::Config;
use crate::replay::{EmptyPolicy, Options};

/// Options Git recorded for a cherry-pick or revert of several commits.
///
/// They apply to every commit still to be replayed. The commit that stopped already has them in the
/// message Git prepared, so take its message from `MERGE_MSG` rather than from its source. The
/// exception is `edit`: Git opens the editor only when it continues, so edit that message before
/// creating the commit.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct RecordedOptions {
    /// Whether to open an editor on each message, or `None` when neither was asked for.
    pub edit: Option<bool>,
    /// Add the committer's `Signed-off-by` trailer to each message.
    ///
    /// [`crate::replay`] does not add it.
    pub signoff: bool,
    /// Mainline parent, origin line and empty-commit policy, with default merge options.
    pub replay: Options,
}

impl State {
    /// The options in `sequencer/opts`, or `None` when Git recorded none.
    ///
    /// Git writes the file only for several commits. For a single one, `MERGE_MSG` shows the effect
    /// of the options, but whether an editor was asked for is not recorded.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unsupported`] for a malformed file and for an option girt does not
    /// follow: signing, merge strategies, `--no-commit`, `--ff`, `--allow-empty-message`, message
    /// cleanup and `--rerere-autoupdate`.
    pub fn recorded_options(&self) -> Result<Option<RecordedOptions>, Error> {
        const PATH: &str = "sequencer/opts";
        let unsupported = || Error::Unsupported(PathBuf::from(PATH));
        let Some(bytes) = self.file(PATH) else {
            return Ok(None);
        };
        let config = Config::parse(bytes).map_err(|_| unsupported())?;

        let mut options = RecordedOptions::default();
        let mut keep_redundant = false;
        let mut drop_redundant = false;
        for entry in config.entries() {
            if !entry.section.eq_ignore_ascii_case(b"options") || entry.subsection.is_some() {
                return Err(unsupported());
            }
            let value = entry.value.as_deref().ok_or_else(unsupported)?;
            let boolean = || crate::config::values::boolean(Some(value)).ok_or_else(unsupported);
            match entry.name.to_ascii_lowercase().as_slice() {
                b"edit" => options.edit = Some(boolean()?),
                b"signoff" => options.signoff = boolean()?,
                b"record-origin" => options.replay.record_origin = boolean()?,
                b"allow-empty" => {
                    options.replay.originally_empty = if boolean()? {
                        EmptyPolicy::Keep
                    } else {
                        EmptyPolicy::Stop
                    };
                }
                b"keep-redundant-commits" => keep_redundant = boolean()?,
                b"drop-redundant-commits" => drop_redundant = boolean()?,
                b"mainline" => {
                    let parent = crate::config::values::integer(value)
                        .and_then(|parent| i32::try_from(parent).ok())
                        .and_then(|parent| usize::try_from(parent).ok())
                        .ok_or_else(unsupported)?;
                    options.replay.mainline = NonZeroUsize::new(parent);
                }
                _ => return Err(unsupported()),
            }
        }
        options.replay.redundant = match (keep_redundant, drop_redundant) {
            (true, _) => EmptyPolicy::Keep,
            (false, true) => EmptyPolicy::Skip,
            (false, false) => EmptyPolicy::Stop,
        };
        Ok(Some(options))
    }
}
