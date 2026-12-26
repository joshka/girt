//! Receive hooks run by a native local push, as `git-receive-pack` runs them.
//!
//! See githooks(5): `pre-receive` can reject the whole push, `update` can reject one reference,
//! `push-to-checkout` can update a checked-out branch's working tree, and
//! `post-receive`/`post-update` observe the result. Hook output is returned as progress
//! messages, which Git shows to the pushing user with a `remote:` prefix.

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::cell::Cell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::PushFailure;
use crate::refs::RefName;
use crate::transport::TransportControl;
use crate::{ObjectId, Repository};

/// The hook that updates a checked-out branch's working tree under
/// `receive.denyCurrentBranch=updateInstead`.
pub(super) const PUSH_TO_CHECKOUT: &str = "push-to-checkout";

/// One reference update as passed to hooks.
pub(super) struct HookUpdate<'a> {
    pub(super) old: ObjectId,
    pub(super) new: ObjectId,
    pub(super) name: &'a RefName,
}

/// The receive hooks of a destination repository.
pub(super) struct ReceiveHooks {
    hooks: crate::hooks::Hooks,
    git_dir: PathBuf,
    push_options: Vec<Vec<u8>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    output_remaining: Cell<usize>,
}

impl ReceiveHooks {
    /// Locates hooks in `core.hooksPath` (relative to the Git directory, where these hooks run) or
    /// the common `hooks` directory.
    pub(super) fn new(
        repository: &Repository,
        push_options: Vec<Vec<u8>>,
        output_limit: usize,
    ) -> Result<Self, PushFailure> {
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = output_limit;
        // Receive hooks run as Git's receive-pack runs them, with their own environment below.
        let hooks =
            crate::hooks::Hooks::run_in(repository, &Default::default(), repository.git_dir())
                .map_err(|_| {
                    PushFailure::Unsupported(
                        "core.hooksPath with ~ expansion in the receiving repository",
                    )
                })?;
        Ok(Self {
            hooks,
            git_dir: repository.git_dir().to_owned(),
            push_options,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            output_remaining: Cell::new(output_limit),
        })
    }

    /// Returns whether the named hook exists and is executable.
    pub(super) fn has(&self, name: &str) -> bool {
        self.path(name).is_some()
    }

    fn path(&self, name: &str) -> Option<PathBuf> {
        match self.hooks.find(name) {
            crate::hooks::Found::Executable(path) => Some(path),
            crate::hooks::Found::Absent | crate::hooks::Found::NotExecutable(_) => None,
        }
    }

    /// Runs a hook if present, returning whether it succeeded (or is absent) and its output.
    pub(super) fn run(
        &self,
        name: &str,
        arguments: &[&[u8]],
        updates: &[HookUpdate<'_>],
        control: TransportControl<'_>,
        quarantine: Option<&Path>,
        primary: &Path,
    ) -> Result<(bool, Vec<u8>), PushFailure> {
        control.check()?;
        let Some(path) = self.path(name) else {
            return Ok((true, Vec::new()));
        };
        let mut command = self.command(&path);
        command
            .args(arguments.iter().map(|argument| os_string(argument)))
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_PUSH_OPTION_COUNT", self.push_options.len().to_string());
        if let Some(directory) = quarantine {
            command
                .env("GIT_OBJECT_DIRECTORY", directory)
                .env("GIT_QUARANTINE_PATH", directory)
                .env(
                    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                    super::quarantine::quoted_path(primary),
                );
        }
        for (index, option) in self.push_options.iter().enumerate() {
            command.env(format!("GIT_PUSH_OPTION_{index}"), os_string(option));
        }
        let mut input = Vec::new();
        for update in updates {
            input.extend_from_slice(format!("{} {} ", update.old, update.new).as_bytes());
            input.extend_from_slice(update.name.as_bytes());
            input.push(b'\n');
        }
        self.execute(command, &input, control)
    }

    /// Runs a `push-to-checkout` hook if present, which takes the place of `updateInstead`'s own
    /// check and update of the working tree. It gets the pushed commit, or a null ID for a
    /// deletion.
    ///
    /// Returns whether the hook accepted the update, and its output. A hook that can't be started
    /// declines, because nothing has updated the working tree.
    ///
    /// Like Git, the hook runs in the receiving repository's Git directory, and `GIT_DIR` and
    /// `GIT_WORK_TREE` name the worktree that has the branch checked out.
    pub(super) fn push_to_checkout(
        &self,
        worktree: &Repository,
        new: ObjectId,
        control: TransportControl<'_>,
    ) -> Result<Option<(bool, Vec<u8>)>, PushFailure> {
        control.check()?;
        let Some(path) = self.path(PUSH_TO_CHECKOUT) else {
            return Ok(None);
        };
        let mut command = self.command(&path);
        command
            .arg(new.to_string())
            .env("GIT_DIR", worktree.git_dir());
        if let Some(directory) = worktree.worktree() {
            command.env("GIT_WORK_TREE", directory);
        }
        match self.execute(command, &[], control) {
            Ok(ran) => Ok(Some(ran)),
            Err(error) => {
                control.check()?;
                let message = format!("error: cannot run {PUSH_TO_CHECKOUT} hook: {error}\n");
                Ok(Some((false, message.into_bytes())))
            }
        }
    }

    /// A command for the hook at `path`, run in the Git directory outside any quarantine.
    fn command(&self, path: &Path) -> Command {
        let mut command = Command::new(path);
        command
            .current_dir(&self.git_dir)
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .env_remove("GIT_QUARANTINE_PATH");
        command
    }

    /// Runs `command`, returning whether it succeeded and its output, which counts against the
    /// output limit all hooks share.
    fn execute(
        &self,
        mut command: Command,
        input: &[u8],
        control: TransportControl<'_>,
    ) -> Result<(bool, Vec<u8>), PushFailure> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let (status, output) = crate::hooks::process::run(
                &mut command,
                input,
                control,
                self.output_remaining.get(),
            )
            .map_err(PushFailure::from)?;
            let output = (status.success(), output);
            self.output_remaining
                .set(self.output_remaining.get() - output.1.len());
            Ok(output)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (&mut command, input, control);
            Err(PushFailure::Unsupported(
                "receive hook execution on this platform",
            ))
        }
    }
}

#[cfg(unix)]
fn os_string(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_string(bytes: &[u8]) -> OsString {
    String::from_utf8_lossy(bytes).into_owned().into()
}
