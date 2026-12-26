//! Line origins across commit history, including inferred file renames.
//!
//! [`Objects::blame`](crate::Objects::blame) returns ordered [`Hunk`] values covering the requested
//! file. Lines pass to an identical parent file first, otherwise through unchanged spans to the
//! first matching parent in stored parent order; unmatched lines belong to the current commit.
//! Renames use the default rewrite similarity policy. Repeated lines can have different
//! shortest-edit alignment from Git ([issue 440](https://github.com/joshka/girt/issues/440)). Copy/move detection,
//! textconv and incremental output are unsupported; attributes do not otherwise change blame, and
//! [`Repo::blame`](crate::Repo::blame) refuses a textconv driver. A NUL-containing requested file
//! is refused; older versions remain raw line inputs. Reached shallow boundaries are refused for
//! attributed lines. Empty files return no ranges.
//!
//! # Ignored commits
//!
//! [`Options::ignored`] looks past commits such as bulk reformatting. Each line an ignored commit
//! changed goes to the most similar line its parent had in that place, otherwise to a similar line
//! elsewhere in the parent's file, and [`Hunk::reassigned`] marks the guess. A line with no
//! candidate stays on the ignored commit, marked [`Hunk::unblamable`]. The choice of line follows
//! `git blame --ignore-rev`. [`Repo::blame`](crate::Repo::blame) ignores the commits listed by
//! `blame.ignoreRevsFile`.
//!
//! # Example
//!
//! ```no_run
//! let repo = girt::Repository::open("repo")?;
//! let git = girt::Repo::new(repo);
//! for hunk in git.blame("HEAD", b"src/lib.rs")? {
//!     println!(
//!         "{}:{} ({})",
//!         hunk.commit, hunk.original_start, hunk.line_count
//!     );
//! }
//! # Ok::<(), girt::Error>(())
//! ```
mod ignored;
mod types;
mod walk;

pub use types::{Error, Hunk, Limits, Options};
pub(crate) use walk::valid_path;
