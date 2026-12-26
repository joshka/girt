//! Which working-tree names a checkout may write, and which of them one volume treats as the same
//! file.
//!
//! Git refuses tree entries that a filesystem could resolve to the repository's own `.git`
//! directory. `.git` in any ASCII case is always refused. `core.protectNTFS` adds the spellings
//! NTFS resolves to `.git`, and `core.protectHFS` adds those HFS+ resolves to it. These rules
//! were observed from the git CLI; see `docs/compatibility.md`.
//!
//! Volume-specific checkout name equivalence lives in the platform-specific volume module.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::Repository;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod volume;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use volume::NamePolicy;

/// Which metadata-name rules apply, read from `core.protectNTFS` and `core.protectHFS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Protection {
    ntfs: bool,
    hfs: bool,
}

impl Protection {
    /// Metadata aliases forbidden by fsck on every platform.
    pub(crate) const ALL: Self = Self {
        ntfs: true,
        hfs: true,
    };

    /// Reads both options, using Git's defaults when unset: NTFS protection everywhere, HFS+
    /// protection on macOS.
    ///
    /// Returns the name of the first option whose value is not a boolean.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn from_config(repo: &Repository) -> Result<Self, &'static str> {
        let config = repo.config();
        let ntfs = config
            .boolean("core", None, "protectntfs")
            .map_err(|_| "core.protectNTFS")?;
        let hfs = config
            .boolean("core", None, "protecthfs")
            .map_err(|_| "core.protectHFS")?;
        Ok(Self {
            ntfs: ntfs.unwrap_or(true),
            hfs: hfs.unwrap_or(cfg!(target_os = "macos")),
        })
    }

    /// Whether any component of `path` is a name these rules refuse.
    #[cfg(any(test, target_os = "linux", target_os = "macos"))]
    pub(crate) fn refuses(self, path: &[u8]) -> bool {
        path.split(|byte| *byte == b'/')
            .any(|component| self.refuses_component(component))
    }

    pub(crate) fn refuses_component(self, component: &[u8]) -> bool {
        if component.eq_ignore_ascii_case(b".git") {
            return true;
        }
        if self.ntfs {
            // NTFS ignores trailing dots and spaces, and `name:stream` names a stream of `name`.
            let base = component
                .split(|byte| *byte == b':')
                .next()
                .unwrap_or(component);
            let end = base
                .iter()
                .rposition(|byte| !matches!(byte, b'.' | b' '))
                .map_or(0, |last| last + 1);
            let base = &base[..end];
            if base.eq_ignore_ascii_case(b".git") || base.eq_ignore_ascii_case(b"git~1") {
                return true;
            }
        }
        self.hfs && without_hfs_ignorables(component).eq_ignore_ascii_case(b".git")
    }
}

/// Whether a tree entry could be checked out as `.gitmodules` on any filesystem.
///
/// Unlike [`Protection::refuses_component`], this follows Git's fsck in treating a backslash as a
/// separator, and in reading an HFS+ name only up to a slash or invalid UTF-8.
pub(crate) fn is_gitmodules(name: &[u8]) -> bool {
    let after_backslashes = name
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\\')
        .map(|(position, _)| &name[position + 1..]);
    is_hfs_gitmodules(name)
        || std::iter::once(name)
            .chain(after_backslashes)
            .any(is_ntfs_gitmodules)
}

fn is_hfs_gitmodules(name: &[u8]) -> bool {
    let readable = name.utf8_chunks().next().map_or("", |chunk| chunk.valid());
    readable
        .chars()
        .take_while(|c| *c != '/')
        .filter(|c| !is_hfs_ignorable(*c))
        .map(|c| c.to_ascii_lowercase())
        .eq(".gitmodules".chars())
}

fn is_ntfs_gitmodules(name: &[u8]) -> bool {
    let long = name
        .split_at_checked(b".gitmodules".len())
        .filter(|(base, _)| base.eq_ignore_ascii_case(b".gitmodules"));
    let short = name
        .split_at_checked(8)
        .filter(|(base, _)| is_gitmodules_short_name(base));

    long.or(short).is_some_and(|(_, tail)| {
        let end = tail.iter().find(|byte| !matches!(byte, b'.' | b' '));
        matches!(end, None | Some(b':'))
    })
}

/// Whether NTFS could generate `name` for `.gitmodules`: `gitmod~1` to `gitmod~4`, or a prefix of
/// its hashed form `gi7eba` with a number filling the remaining characters.
fn is_gitmodules_short_name(name: &[u8]) -> bool {
    let Some((base, number)) = crate::bytes::split_once(name, b'~') else {
        return false;
    };
    if base.eq_ignore_ascii_case(b"gitmod") {
        return matches!(number, [b'1'..=b'4']);
    }
    b"gi7eba"
        .get(..base.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(base))
        && matches!(number, [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit))
}

fn is_hfs_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
    )
}

/// `name` without the code points HFS+ ignores when comparing names.
fn without_hfs_ignorables(name: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(name) else {
        return name.to_vec();
    };
    text.chars()
        .filter(|c| !is_hfs_ignorable(*c))
        .collect::<String>()
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{Protection, is_gitmodules};
    const ALL: Protection = Protection {
        ntfs: true,
        hfs: true,
    };
    const NONE: Protection = Protection {
        ntfs: false,
        hfs: false,
    };

    #[rstest]
    #[case::exact(".git", true, true, true)]
    #[case::ascii_case("a/.GIT/b", true, true, true)]
    #[case::short_name("git~1", true, false, true)]
    #[case::short_name_case("GIT~1", true, false, true)]
    #[case::trailing_space(".git ", true, false, true)]
    #[case::trailing_dots(".git..", true, false, true)]
    #[case::stream(".git::$INDEX_ALLOCATION", true, false, true)]
    #[case::hfs_ignorable(".g\u{200c}it", true, true, false)]
    #[case::bom("\u{feff}.git", true, true, false)]
    #[case::colon("c:d", false, false, false)]
    #[case::backslash("a\\b", false, false, false)]
    #[case::device("aux", false, false, false)]
    #[case::gitignore(".gitignore", false, false, false)]
    #[case::git_dot_x(".git.x", false, false, false)]
    fn matches_git_metadata_rules(
        #[case] path: &str,
        #[case] all: bool,
        #[case] hfs_only: bool,
        #[case] ntfs_only: bool,
    ) {
        let path = path.as_bytes();
        assert_eq!(ALL.refuses(path), all);
        assert_eq!(
            Protection {
                ntfs: false,
                hfs: true
            }
            .refuses(path),
            hfs_only
        );
        assert_eq!(
            Protection {
                ntfs: true,
                hfs: false
            }
            .refuses(path),
            ntfs_only
        );
        // Only `.git` in some ASCII case is refused under every rule set.
        assert_eq!(NONE.refuses(path), all && hfs_only && ntfs_only);
    }

    #[rstest]
    #[case::exact(".gitmodules", true)]
    #[case::ascii_case(".GitModules", true)]
    #[case::trailing(".gitmodules. .", true)]
    #[case::stream(".gitmodules::$DATA", true)]
    #[case::stream_with_backslash(".gitmodules:x\\y", true)]
    #[case::extension(".gitmodules .x", false)]
    #[case::after_backslash("a\\.gitmodules", true)]
    #[case::before_backslash(".gitmodules\\a", false)]
    #[case::before_slash(".gitmodules/a", true)]
    #[case::after_slash("a/.gitmodules", false)]
    #[case::hfs_ignorable(".git\u{200c}modules\u{feff}", true)]
    #[case::hfs_after_backslash("a\\.git\u{200c}modules", false)]
    #[case::short("GITMOD~4", true)]
    #[case::short_stream("gitmod~1 .:x", true)]
    #[case::short_number("gitmod~5", false)]
    #[case::hashed("GI7EBA~9", true)]
    #[case::hashed_long_number("gi~10000", true)]
    #[case::only_number("~1000000", true)]
    #[case::hashed_leading_zero("gi7eb~01", false)]
    #[case::hashed_wrong_length("gi7eb~1", false)]
    #[case::hashed_prefix("gi7ebb~1", false)]
    #[case::prefix(".gitmodule", false)]
    #[case::no_dot("gitmodules", false)]
    fn finds_names_git_treats_as_gitmodules(#[case] name: &str, #[case] expected: bool) {
        assert_eq!(is_gitmodules(name.as_bytes()), expected);
    }

    #[test]
    fn hfs_gitmodules_name_ends_at_invalid_utf8() {
        assert!(is_gitmodules(b".gitmodules\xffabc"));
        assert!(!is_gitmodules(b".g\xffitmodules"));
    }
}
