use std::cell::Cell;
use std::io::Write as _;

use super::decoration::decorations;
use super::{Error, object};
use crate::config::parse_boolean;
use crate::describe::DescribeOptions;
use crate::display::DateFormat;
use crate::{Commit, IdentityRef, ObjectId, Objects, Repository};

/// Expands `$Format:<placeholders>$` in files with the `export-subst` attribute.
pub(super) struct Subst<'a> {
    pub(super) objects: &'a Objects,
    pub(super) id: ObjectId,
    pub(super) commit: &'a Commit,
    pub(super) abbrev: usize,
    pub(super) repository: &'a Repository,
    /// Whether this archive already expanded a `%(describe)`. Git expands only one.
    pub(super) described: Cell<bool>,
}

impl Subst<'_> {
    /// Replaces every `$Format:…$` in `content`; text outside them is unchanged.
    pub(super) fn expand(&self, path: &[u8], content: &[u8]) -> Result<Vec<u8>, Error> {
        const OPEN: &[u8] = b"$Format:";
        let mut out = Vec::with_capacity(content.len());
        let mut rest = content;
        while let Some(start) = find(rest, OPEN) {
            let after = rest.get(start + OPEN.len()..).unwrap_or_default();
            let Some(end) = after.iter().position(|&byte| byte == b'$') else {
                break;
            };
            out.extend_from_slice(rest.get(..start).unwrap_or_default());
            self.format(path, after.get(..end).unwrap_or_default(), &mut out)?;
            rest = after.get(end + 1..).unwrap_or_default();
        }
        out.extend_from_slice(rest);
        Ok(out)
    }

    /// Writes one pretty format, as `git log --format` would for the commit.
    fn format(&self, path: &[u8], format: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        let unsupported = |placeholder: &[u8]| Error::Placeholder {
            path: path.to_vec(),
            placeholder: String::from_utf8_lossy(placeholder).into_owned(),
        };
        let mut index = 0;
        while let Some(&byte) = format.get(index) {
            index += 1;
            if byte != b'%' {
                out.push(byte);
                continue;
            }
            let Some(&code) = format.get(index) else {
                return Err(unsupported(b"%"));
            };
            index += 1;
            match code {
                b'%' => out.push(b'%'),
                b'n' => out.push(b'\n'),
                b'H' => out.extend_from_slice(self.id.to_string().as_bytes()),
                b'h' => out.extend_from_slice(self.abbreviated(self.id)?.as_bytes()),
                b'T' => out.extend_from_slice(self.commit.tree().to_string().as_bytes()),
                b't' => out.extend_from_slice(self.abbreviated(self.commit.tree())?.as_bytes()),
                b'P' | b'p' => {
                    for (position, &parent) in self.commit.parents().iter().enumerate() {
                        if position > 0 {
                            out.push(b' ');
                        }
                        let text = if code == b'P' {
                            parent.to_string()
                        } else {
                            self.abbreviated(parent)?
                        };
                        out.extend_from_slice(text.as_bytes());
                    }
                }
                b'D' => out.extend_from_slice(&self.decorations()?),
                b'd' => {
                    let names = self.decorations()?;
                    if !names.is_empty() {
                        out.extend_from_slice(b" (");
                        out.extend_from_slice(&names);
                        out.push(b')');
                    }
                }
                b'(' if self.described.get() => out.extend_from_slice(b"%("),
                b'(' => {
                    let rest = format.get(index..).unwrap_or_default();
                    let end = rest.iter().position(|&byte| byte == b')');
                    let inside = rest.get(..end.unwrap_or(rest.len())).unwrap_or_default();
                    let describe = end
                        .and_then(|_| Describe::parse(inside))
                        .ok_or_else(|| unsupported(&[b"%(", inside].concat()))?;
                    index += inside.len() + 1;
                    self.described.set(true);
                    out.extend_from_slice(&self.describe(&describe)?);
                }
                b's' => out.extend_from_slice(&self.commit.subject()),
                b'B' => out.extend_from_slice(self.commit.message()),
                b'a' | b'c' => {
                    let Some(&field) = format.get(index) else {
                        return Err(unsupported(format.get(index - 2..).unwrap_or_default()));
                    };
                    index += 1;
                    let identity = if code == b'a' {
                        self.commit.author()
                    } else {
                        self.commit.committer()
                    }
                    .map_err(|source| Error::Commit(Box::new(source)))?;
                    let placeholder = format.get(index - 3..index).unwrap_or_default();
                    let Some(identity) = identity else {
                        return Err(unsupported(placeholder));
                    };
                    write_identity(identity, field, out)
                        .ok_or_else(|| unsupported(placeholder))?
                        .map_err(|source| Error::Commit(Box::new(source)))?;
                }
                _ => {
                    return Err(unsupported(
                        format.get(index - 2..index).unwrap_or_default(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn decorations(&self) -> Result<Vec<u8>, Error> {
        decorations(self.repository, self.objects, self.id)
    }

    /// The commit's description, or nothing when no tag matches.
    fn describe(&self, describe: &Describe) -> Result<Vec<u8>, Error> {
        let description = self
            .repository
            .describe(self.objects, self.id, &describe.options)
            .map_err(object)?;
        let Some(description) = description else {
            return Ok(Vec::new());
        };

        let abbreviated = match describe.abbrev.unwrap_or(self.abbrev) {
            0 => None,
            length => Some(self.objects.abbreviate(self.id, length).map_err(object)?),
        };
        Ok(description.format(abbreviated.as_ref(), false))
    }

    fn abbreviated(&self, id: ObjectId) -> Result<String, Error> {
        Ok(self
            .objects
            .abbreviate(id, self.abbrev)
            .map_err(|source| Error::Object(Box::new(source)))?
            .to_string())
    }
}

/// The options of one `%(describe:…)`.
struct Describe {
    options: DescribeOptions,
    /// `None` uses the repository's abbreviation length; zero prints only the tag.
    abbrev: Option<usize>,
}

impl Describe {
    /// Reads the text between the parentheses; `None` for an option girt does not support.
    fn parse(inside: &[u8]) -> Option<Self> {
        let mut result = Self {
            options: DescribeOptions::new(),
            abbrev: None,
        };
        let arguments = match inside.strip_prefix(b"describe")? {
            [] | [b':'] => return Some(result),
            [b':', arguments @ ..] => arguments,
            _ => return None,
        };

        let mut tags = false;
        for argument in arguments.split(|&byte| byte == b',') {
            let (name, value) = match argument.iter().position(|&byte| byte == b'=') {
                Some(at) => (&argument[..at], Some(&argument[at + 1..])),
                None => (argument, None),
            };
            match (name, value) {
                (b"tags", None) => tags = true,
                (b"tags", Some(value)) if !value.is_empty() => tags = parse_boolean(value)?,
                (b"match", Some(pattern)) if !pattern.is_empty() => {
                    result.options = result.options.with_match(pattern);
                }
                (b"exclude", Some(pattern)) if !pattern.is_empty() => {
                    result.options = result.options.with_exclude(pattern);
                }
                (b"abbrev", Some(digits)) if digits.iter().all(u8::is_ascii_digit) => {
                    let length: usize = std::str::from_utf8(digits).ok()?.parse().ok()?;
                    // Git raises short lengths to its minimum of four digits.
                    result.abbrev = Some(if length == 0 { 0 } else { length.max(4) });
                }
                _ => return None,
            }
        }
        if tags {
            result.options = result.options.with_lightweight_tags();
        }
        Some(result)
    }
}

/// Writes `%an`, `%ae`, `%ad`, `%ai`, `%aI` or `%at` (and the committer forms); `None` for a field
/// girt does not format.
fn write_identity(
    identity: IdentityRef<'_>,
    field: u8,
    out: &mut Vec<u8>,
) -> Option<Result<(), crate::CommitError>> {
    let date = |format| identity.format_date(format).map(|date| date.to_string());
    let result = match field {
        b'n' => {
            out.extend_from_slice(identity.name);
            Ok(())
        }
        b'e' => {
            out.extend_from_slice(identity.email);
            Ok(())
        }
        b'd' => date(DateFormat::Default).map(|date| out.extend_from_slice(date.as_bytes())),
        b'i' => date(DateFormat::Iso).map(|date| out.extend_from_slice(date.as_bytes())),
        b'I' => date(DateFormat::IsoStrict).map(|date| out.extend_from_slice(date.as_bytes())),
        b't' => identity
            .date()
            .map(|date| drop(write!(out, "{}", date.seconds))),
        _ => return None,
    };
    Some(result)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
