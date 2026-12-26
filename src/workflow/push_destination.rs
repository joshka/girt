//! Where `git push` without arguments sends the current branch.
use super::tracking_ref;
use crate::push::PushCommand;
use crate::refs::{RefName, ReferenceError, Target};
use crate::remote::{ConfiguredRemote, ConfiguredRemoteError};
use crate::revision::default_remote;
use crate::{Config, ObjectId, Repository};

/// Where a plain `git push` would send the current branch, from [`push_destination()`].
///
/// Pass [`remote`](Self::remote) and [`command`](Self::command) to [`push`](super::push).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PushDestination {
    /// The configured remote to push to.
    pub remote: String,
    /// The current branch, such as `refs/heads/main`.
    pub branch: RefName,
    /// The reference to update on the remote. It differs from [`branch`](Self::branch) only when
    /// `push.default` is `upstream`.
    pub destination: RefName,
    /// The local reference that records the remote's value of
    /// [`destination`](Self::destination), such as `refs/remotes/origin/main`. `None` when none of
    /// the remote's fetch refspecs maps it.
    pub tracking: Option<RefName>,
    /// The value the remote is expected to have, read from [`tracking`](Self::tracking). `None`
    /// expects the reference not to exist there.
    pub expected: Option<ObjectId>,
    /// The commit at the tip of the current branch.
    pub new: ObjectId,
}

impl PushDestination {
    /// The update to push: a fast-forward from [`expected`](Self::expected) to
    /// [`new`](Self::new).
    ///
    /// The remote rejects it if the reference no longer has the expected value.
    pub fn command(&self) -> PushCommand {
        PushCommand::new(self.destination.clone(), self.expected, self.new)
    }
}

/// Why a plain push has no single destination.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PushDestinationError {
    /// HEAD does not name a branch. Push an explicit commit and destination instead.
    #[error("HEAD is detached, so there is no current branch to push")]
    DetachedHead,
    /// The current branch has no commit to push.
    #[error("{} has no commits to push", lossy(.0.as_bytes()))]
    Unborn(RefName),
    /// No configuration selects a remote, and there is neither a single remote nor `origin`.
    #[error("no push remote is configured")]
    NoRemote,
    /// The selected remote has no `remote.<name>` configuration. Git also accepts a URL, a path or
    /// `.` here; girt does not.
    #[error("push remote {} is not a configured remote", lossy(.name))]
    RemoteNotConfigured {
        /// The configured value.
        name: Vec<u8>,
    },
    /// `push.default` needs an upstream branch, but `branch.<name>.remote` or
    /// `branch.<name>.merge` is not set.
    #[error("{} has no upstream branch", lossy(.branch.as_bytes()))]
    NoUpstream {
        /// The current branch.
        branch: RefName,
    },
    /// `branch.<name>.merge` has more than one value.
    #[error("{} has more than one upstream branch", lossy(.branch.as_bytes()))]
    MultipleUpstreams {
        /// The current branch.
        branch: RefName,
    },
    /// `push.default` is `simple`, and the upstream branch has a different name.
    #[error("{} has an upstream with a different name, {}", lossy(.branch.as_bytes()), lossy(.upstream))]
    UpstreamNameDiffers {
        /// The current branch.
        branch: RefName,
        /// The value of `branch.<name>.merge`.
        upstream: Vec<u8>,
    },
    /// `push.default` is `upstream`, and the push remote is not the upstream branch's remote.
    #[error("push remote {remote} is not the remote {} pulls from", lossy(.branch.as_bytes()))]
    NotUpstreamRemote {
        /// The current branch.
        branch: RefName,
        /// The push remote.
        remote: String,
    },
    /// `branch.<name>.merge` is not a valid full reference name.
    #[error("invalid upstream reference {}", lossy(.0))]
    InvalidUpstream(Vec<u8>),
    /// `push.default` is `nothing`, which requires an explicit refspec.
    #[error("push.default is `nothing`")]
    Disabled,
    /// `push.default` is not one of Git's values, which are case-sensitive.
    #[error("invalid push.default {}", lossy(.0))]
    InvalidDefault(Vec<u8>),
    /// The configuration pushes a set of references rather than the current branch:
    /// `push.default=matching`, `remote.<name>.push` or `remote.<name>.mirror`.
    #[error("{setting} selects several references to push")]
    Several {
        /// The setting responsible.
        setting: &'static str,
    },
    /// The push remote's own configuration is invalid.
    #[error(transparent)]
    Remote(#[from] ConfiguredRemoteError),
    /// HEAD, the current branch or the tracking reference could not be read.
    #[error(transparent)]
    References(#[from] ReferenceError),
}

/// Finds where `git push` without arguments would send the current branch.
///
/// The remote is the first of `branch.<name>.pushRemote`, `remote.pushDefault`,
/// `branch.<name>.remote`, the only configured remote, and `origin`. `push.default` then chooses
/// the reference to update:
///
/// - `simple`, the default, uses the branch's own name. When pushing to the remote the branch pulls
///   from, its upstream must be set and have that name too.
/// - `current` uses the branch's own name.
/// - `upstream`, or its old name `tracking`, uses the upstream branch, which must be on the push
///   remote.
///
/// `git push` sends the branch whatever the remote's reference holds, as long as the update is a
/// fast-forward. The returned command also requires the value last seen by a fetch or push, like
/// `git push --force-with-lease` without the force, so a stale tracking reference is reported as a
/// rejection. When no fetch refspec records the destination, the push can only create it.
///
/// Reading the destination contacts no remote and changes nothing. `push.autoSetupRemote` is not
/// interpreted: a push that needs an upstream fails without one, and no upstream is recorded.
///
/// # Errors
///
/// Returns [`PushDestinationError`] when Git would refuse to push, and for configurations girt
/// does not support: a push remote that is a URL or path, and settings that push several
/// references.
///
/// # Examples
///
/// ```
/// use girt::Repository;
/// use girt::refs::{Expected, RefName, Target};
/// use girt::workflow::{self, Environment, NoCallbacks, PushOptions};
///
/// // `local` has a commit on `main`, and `origin` has none on `topic` (setup hidden).
/// # let (directory, upstream, local, main, person) = include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/remote.rs"));
/// # let environment = Environment::default();
/// # let options = workflow::FetchOptions::new(["+refs/heads/*:refs/remotes/origin/*"]);
/// # workflow::fetch(&local, "origin", &options, &environment, &mut NoCallbacks)?;
/// # let topic = RefName::new("refs/heads/topic")?;
/// # local.references()?.update_without_reflog(&topic, Target::Direct(main), Expected::Absent)?;
/// # std::fs::write(local.git_dir().join("HEAD"), "ref: refs/heads/topic\n")?;
/// # let mut config = std::fs::read_to_string(local.git_dir().join("config"))?;
/// # config.push_str("[push]\n\tdefault = current\n");
/// # std::fs::write(local.git_dir().join("config"), config)?;
/// # let local = Repository::open(directory.path().join("local"))?;
/// // The current branch is `topic`, and `push.default` is `current`.
/// let push = workflow::push_destination(&local)?;
/// assert_eq!(push.remote, "origin");
/// assert_eq!(push.destination.as_bytes(), b"refs/heads/topic");
/// assert_eq!(push.expected, None);
///
/// let options = PushOptions::default().with_identity(person);
/// let commands = vec![push.command()];
/// let report = workflow::push(
///     &local, &push.remote, commands, &options, &environment, &mut NoCallbacks,
/// )?;
/// assert!(report.all_succeeded());
///
/// // The push updated the tracking reference, so the next one expects the pushed commit.
/// assert_eq!(workflow::push_destination(&local)?.expected, Some(main));
/// # let _ = upstream;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn push_destination(repository: &Repository) -> Result<PushDestination, PushDestinationError> {
    let references = repository.references()?;
    let branch = match references.read(&RefName::HEAD)? {
        Some(Target::Symbolic(name)) if name.is_branch() => name,
        _ => return Err(PushDestinationError::DetachedHead),
    };
    let config = repository.config();
    let remote_name = push_remote(config, &branch)?;
    let destination = destination(config, &branch, &remote_name)?;
    let new = references
        .resolve(&branch)?
        .id
        .ok_or_else(|| PushDestinationError::Unborn(branch.clone()))?;
    let tracking = ConfiguredRemote::find(config, remote_name.as_bytes())?
        .and_then(|remote| tracking_ref(remote.fetch_refspecs(), destination.as_bytes()));
    let expected = match &tracking {
        Some(tracking) => references.resolve(tracking)?.id,
        None => None,
    };
    Ok(PushDestination {
        remote: remote_name,
        branch,
        destination,
        tracking,
        expected,
        new,
    })
}

/// The configured remote a plain push uses, provided it pushes only the current branch.
fn push_remote(config: &Config, branch: &RefName) -> Result<String, PushDestinationError> {
    let short = Some(short_name(branch));
    let name = config
        .string("branch", short, "pushremote")
        .or_else(|| config.string("remote", None, "pushdefault"))
        .or_else(|| config.string("branch", short, "remote"))
        .or_else(|| default_remote(config))
        .filter(|name| !name.is_empty())
        .ok_or(PushDestinationError::NoRemote)?;

    let not_configured = || PushDestinationError::RemoteNotConfigured {
        name: name.to_vec(),
    };
    if !config.subsection_names("remote").contains(&name) {
        return Err(not_configured());
    }
    let several = |setting| Err(PushDestinationError::Several { setting });
    if config.values("remote", Some(name), "push").next().is_some() {
        return several("remote.<name>.push");
    }
    // Git refuses a malformed value even when a later one replaces it.
    let mirrors: Vec<_> = config
        .values("remote", Some(name), "mirror")
        .map(crate::config::boolean)
        .collect();
    if mirrors.contains(&None) || mirrors.last() == Some(&Some(true)) {
        return several("remote.<name>.mirror");
    }
    String::from_utf8(name.to_vec()).map_err(|_| not_configured())
}

/// The reference on `remote` that `push.default` selects for `branch`.
fn destination(
    config: &Config,
    branch: &RefName,
    remote: &str,
) -> Result<RefName, PushDestinationError> {
    let short = Some(short_name(branch));
    let fetch_remote = config.string("branch", short, "remote");
    let pulls_from_remote =
        fetch_remote.or_else(|| default_remote(config)) == Some(remote.as_bytes());
    match PushDefault::configured(config)? {
        PushDefault::Current => Ok(branch.clone()),
        PushDefault::Simple if !pulls_from_remote => Ok(branch.clone()),
        PushDefault::Simple => {
            let upstream = upstream(config, branch)?;
            if upstream != branch.as_bytes() {
                return Err(PushDestinationError::UpstreamNameDiffers {
                    branch: branch.clone(),
                    upstream: upstream.to_vec(),
                });
            }
            Ok(branch.clone())
        }
        PushDefault::Upstream => {
            let upstream = upstream(config, branch)?;
            if !pulls_from_remote {
                return Err(PushDestinationError::NotUpstreamRemote {
                    branch: branch.clone(),
                    remote: remote.to_owned(),
                });
            }
            // Git looks a short name up in the remote's own references.
            RefName::new(upstream)
                .ok()
                .filter(|_| upstream.starts_with(b"refs/"))
                .ok_or_else(|| PushDestinationError::InvalidUpstream(upstream.to_vec()))
        }
    }
}

/// The value of `branch.<name>.merge`, which counts as an upstream only together with
/// `branch.<name>.remote`.
fn upstream<'c>(config: &'c Config, branch: &RefName) -> Result<&'c [u8], PushDestinationError> {
    let short = Some(short_name(branch));
    if config.values("branch", short, "merge").count() > 1 {
        return Err(PushDestinationError::MultipleUpstreams {
            branch: branch.clone(),
        });
    }
    config
        .string("branch", short, "remote")
        .and_then(|_| config.string("branch", short, "merge"))
        .ok_or_else(|| PushDestinationError::NoUpstream {
            branch: branch.clone(),
        })
}

/// The `push.default` values that push only the current branch.
#[derive(Clone, Copy)]
enum PushDefault {
    Simple,
    Current,
    Upstream,
}

impl PushDefault {
    fn configured(config: &Config) -> Result<Self, PushDestinationError> {
        // Git refuses an unknown value even when a later one replaces it.
        let mut chosen = Ok(Self::Simple);
        for value in config.values("push", None, "default") {
            chosen = match value {
                Some(b"simple") => Ok(Self::Simple),
                Some(b"current") => Ok(Self::Current),
                Some(b"upstream" | b"tracking") => Ok(Self::Upstream),
                Some(b"nothing") => Err(PushDestinationError::Disabled),
                Some(b"matching") => Err(PushDestinationError::Several {
                    setting: "push.default=matching",
                }),
                value => {
                    return Err(PushDestinationError::InvalidDefault(
                        value.unwrap_or_default().to_vec(),
                    ));
                }
            };
        }
        chosen
    }
}

/// The branch name as configuration spells it, without `refs/heads/`.
fn short_name(branch: &RefName) -> &[u8] {
    let name = branch.as_bytes();
    name.strip_prefix(b"refs/heads/").unwrap_or(name)
}

fn lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}
