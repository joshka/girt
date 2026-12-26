#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "parses untrusted patches and mail (#103)"
)]

use super::{Error, FilePatch, Hunk, Limits, Line, Patch};

pub(super) fn parse(bytes: &[u8], limits: Limits) -> Result<Patch, Error> {
    parse_mode(bytes, limits, false)
}

pub(crate) fn parse_mail(bytes: &[u8], limits: Limits) -> Result<Patch, Error> {
    parse_mode(bytes, limits, true)
}

fn parse_mode(bytes: &[u8], limits: Limits, mail: bool) -> Result<Patch, Error> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Error::Limit("input bytes"));
    }
    let mut parser = Parser {
        lines: bytes.split_inclusive(is_lf as fn(&u8) -> bool).peekable(),
        line: 0,
        remaining_lines: limits.max_lines,
        remaining_binary: limits.max_binary_bytes,
        mail,
    };
    if mail {
        while parser
            .lines
            .peek()
            .is_some_and(|line| !line.starts_with(b"diff --git "))
        {
            parser.next();
        }
    }
    let mut files = Vec::new();
    let mut total_hunks = 0;
    while let Some(line) = parser.lines.peek().copied() {
        if mail && trim_lf(line) == b"-- " {
            break;
        }
        refuse(line, parser.line + 1)?;
        if files.len() >= limits.max_files {
            return Err(Error::Limit("files"));
        }
        let file = if line.starts_with(b"diff --git ") {
            parser.git_file(limits, &mut total_hunks)?
        } else if !mail && line.starts_with(b"--- ") {
            let mut file = empty_file(parser.line + 1);
            parser.text_file(&mut file, limits, &mut total_hunks)?;
            file
        } else {
            return Err(malformed(parser.line + 1, "expected file header"));
        };
        files.push(file);
    }
    if files.is_empty() {
        return Err(malformed(1, "no file edits"));
    }
    Ok(Patch { files })
}

fn empty_file(line: usize) -> FilePatch {
    FilePatch {
        old_path: None,
        new_path: None,
        hunks: Vec::new(),
        line,
        old_mode: None,
        new_mode: None,
        operation: super::FileOperation::Edit,
        similarity: None,
        binary: None,
    }
}

type Lines<'a> = std::iter::Peekable<std::slice::SplitInclusive<'a, u8, fn(&u8) -> bool>>;

struct Parser<'a> {
    lines: Lines<'a>,
    line: usize,
    remaining_lines: usize,
    remaining_binary: usize,
    mail: bool,
}

impl<'a> Parser<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        let next = self.lines.next()?;
        self.line += 1;
        Some(next)
    }

    fn git_file(&mut self, limits: Limits, total_hunks: &mut usize) -> Result<FilePatch, Error> {
        let names = self
            .next()
            .and_then(|line| line.strip_prefix(b"diff --git "))
            .ok_or_else(|| malformed(self.line, "expected file header"))?;
        let mut file = empty_file(self.line);
        let fallback = git_paths(trim_lf(names), self.line);
        let mut index_seen = false;
        let mut index_ids = None;
        let mut operation_paths: [Option<Vec<u8>>; 2] = [None, None];
        let (mut added, mut deleted) = (false, false);
        while let Some(line) = self.lines.peek().copied() {
            if line.starts_with(b"diff --git ")
                || line.starts_with(b"--- ")
                || self.mail && trim_lf(line) == b"-- "
            {
                break;
            }
            if line.starts_with(b"GIT binary patch") {
                if trim_lf(line) != b"GIT binary patch" {
                    return Err(malformed(self.line + 1, "invalid binary marker"));
                }
                self.next();
                let (old, new) = index_ids.ok_or(Error::Unsupported {
                    line: self.line,
                    feature: "binary patch without full index identities",
                })?;
                let forward = self.binary_block()?;
                let reverse = if self.lines.peek().is_some_and(|line| {
                    line.starts_with(b"literal ") || line.starts_with(b"delta ")
                }) {
                    Some(self.binary_block()?)
                } else {
                    None
                };
                file.binary = Some(super::binary::BinaryPatch {
                    old,
                    new,
                    forward,
                    reverse,
                });
                break;
            }
            refuse(line, self.line + 1)?;
            self.next();
            let at = self.line;
            if let Some(bytes) = line.strip_prefix(b"index ") {
                if index_seen {
                    return Err(malformed(at, "duplicate index header"));
                }
                validate_index(trim_lf(bytes), at)?;
                index_ids = full_index(trim_lf(bytes));
                if let Some(mode) = trim_lf(bytes).split(|b| *b == b' ').nth(1) {
                    let mode = mode_value(mode, at)?;
                    if file.old_mode.is_none() {
                        file.old_mode = Some(mode);
                    }
                    if file.new_mode.is_none() {
                        file.new_mode = Some(mode);
                    }
                }
                index_seen = true;
            } else if let Some(bytes) = line.strip_prefix(b"old mode ") {
                set_mode(&mut file.old_mode, mode_value(trim_lf(bytes), at)?, at)?;
            } else if let Some(bytes) = line.strip_prefix(b"new mode ") {
                set_mode(&mut file.new_mode, mode_value(trim_lf(bytes), at)?, at)?;
            } else if let Some(bytes) = line.strip_prefix(b"new file mode ") {
                if added || deleted {
                    return Err(malformed(at, "conflicting file creation/deletion"));
                }
                added = true;
                set_mode(&mut file.new_mode, mode_value(trim_lf(bytes), at)?, at)?;
            } else if let Some(bytes) = line.strip_prefix(b"deleted file mode ") {
                if added || deleted {
                    return Err(malformed(at, "conflicting file creation/deletion"));
                }
                deleted = true;
                set_mode(&mut file.old_mode, mode_value(trim_lf(bytes), at)?, at)?;
            } else if line.starts_with(b"dissimilarity index ") {
                return Err(Error::Unsupported {
                    line: at,
                    feature: "dissimilarity index",
                });
            } else if let Some(bytes) = line.strip_prefix(b"similarity index ") {
                if file.similarity.is_some() {
                    return Err(malformed(at, "duplicate similarity"));
                }
                let value = trim_lf(bytes)
                    .strip_suffix(b"%")
                    .ok_or_else(|| malformed(at, "invalid similarity"))?;
                let value = number(value, at)?;
                if value > 100 {
                    return Err(malformed(at, "invalid similarity"));
                }
                file.similarity = Some(value as u8);
            } else if let Some((operation, side, bytes)) = operation_header(line) {
                if file.operation != super::FileOperation::Edit && file.operation != operation {
                    return Err(malformed(at, "conflicting rename/copy"));
                }
                file.operation = operation;
                #[expect(
                    clippy::indexing_slicing,
                    reason = "operation_header returns side 0 or 1"
                )]
                let operation_path = &mut operation_paths[side];
                if operation_path.is_some() {
                    return Err(malformed(at, "duplicate operation path"));
                }
                let raw = trim_lf(bytes);
                let name = if raw.starts_with(b"\"") {
                    quoted_path(raw, at)?
                } else {
                    raw.to_vec()
                };
                if name.is_empty() || name.contains(&0) {
                    return Err(malformed(at, "invalid operation path"));
                }
                let mut path = if side == 0 {
                    b"a/".to_vec()
                } else {
                    b"b/".to_vec()
                };
                path.extend(name);
                *operation_path = Some(path);
            } else {
                return Err(malformed(at, "unknown extended header"));
            }
        }
        if self
            .lines
            .peek()
            .is_some_and(|line| line.starts_with(b"--- "))
        {
            self.text_file(&mut file, limits, total_hunks)?;
        }
        if !file.hunks.is_empty()
            && ((added && file.old_path.is_some()) || (deleted && file.new_path.is_some()))
        {
            return Err(malformed(file.line, "file kind disagrees with text paths"));
        }
        if file.hunks.is_empty() {
            let paths = match (&operation_paths[0], &operation_paths[1]) {
                (Some(old), Some(new)) => (old.clone(), new.clone()),
                (None, None) => fallback?,
                _ => return Err(malformed(file.line, "incomplete operation paths")),
            };
            if paths.0.is_empty()
                || paths.1.is_empty()
                || paths.0.contains(&0)
                || paths.1.contains(&0)
            {
                return Err(malformed(file.line, "invalid Git path"));
            }
            file.old_path = (!added).then_some(paths.0);
            file.new_path = (!deleted).then_some(paths.1);
        }
        if file.operation != super::FileOperation::Edit {
            if added || deleted || operation_paths.iter().any(Option::is_none) {
                return Err(malformed(file.line, "incomplete or conflicting operation"));
            }
            if file.old_path != operation_paths[0] || file.new_path != operation_paths[1] {
                return Err(malformed(
                    file.line,
                    "operation paths disagree with text headers",
                ));
            }
        } else if file.similarity.is_some() {
            return Err(malformed(file.line, "similarity without rename/copy"));
        }
        if file.hunks.is_empty()
            && file.binary.is_none()
            && file.operation == super::FileOperation::Edit
            && !added
            && !deleted
            && (file.old_mode.is_none()
                || file.new_mode.is_none()
                || file.old_mode == file.new_mode)
        {
            return Err(malformed(file.line, "no file changes"));
        }
        if file.binary.is_some() && !file.hunks.is_empty() {
            return Err(malformed(file.line, "mixed binary and text content"));
        }
        if added {
            file.old_path = None;
            file.old_mode = None;
        }
        if deleted {
            file.new_path = None;
            file.new_mode = None;
        }
        if let Some(binary) = &file.binary
            && (file.old_path.is_none() != binary.old.is_null()
                || file.new_path.is_none() != binary.new.is_null())
        {
            return Err(malformed(
                file.line,
                "binary identities disagree with file kind",
            ));
        }
        Ok(file)
    }

    fn binary_block(&mut self) -> Result<super::binary::Block, Error> {
        let header = self
            .next()
            .ok_or_else(|| malformed(self.line, "missing binary block"))?;
        let at = self.line;
        let (kind, size) = if let Some(size) = trim_lf(header).strip_prefix(b"literal ") {
            (super::BinaryKind::Literal, size)
        } else if let Some(size) = trim_lf(header).strip_prefix(b"delta ") {
            (super::BinaryKind::Delta, size)
        } else {
            return Err(malformed(at, "invalid binary block header"));
        };
        let size = number(size, at)?;
        self.remaining_binary = self
            .remaining_binary
            .checked_sub(size)
            .ok_or(Error::Limit("binary decoded bytes"))?;
        let mut compressed = Vec::new();
        let mut terminated = false;
        while let Some(line) = self.next() {
            if line == b"\n" {
                terminated = true;
                break;
            }
            self.remaining_lines = self
                .remaining_lines
                .checked_sub(1)
                .ok_or(Error::Limit("content lines"))?;
            super::binary::decode_line(trim_lf(line), self.line, &mut compressed)?;
        }
        if !terminated {
            return Err(malformed(at, "missing binary block terminator"));
        }
        let bytes = super::binary::inflate(&compressed, size, at)?;
        Ok(super::binary::Block { kind, bytes })
    }

    fn text_file(
        &mut self,
        file: &mut FilePatch,
        limits: Limits,
        total_hunks: &mut usize,
    ) -> Result<(), Error> {
        let old = self
            .next()
            .and_then(|line| line.strip_prefix(b"--- "))
            .ok_or_else(|| malformed(self.line, "expected old path"))?;
        file.old_path = path(old, self.line)?;
        let new = self
            .next()
            .ok_or_else(|| malformed(self.line, "missing new path"))?;
        let new = new
            .strip_prefix(b"+++ ")
            .ok_or_else(|| malformed(self.line, "expected new path"))?;
        file.new_path = path(new, self.line)?;
        if file.old_path.is_none() && file.new_path.is_none() {
            return Err(malformed(self.line, "both paths absent"));
        }
        while self
            .lines
            .peek()
            .is_some_and(|line| line.starts_with(b"@@ "))
        {
            if *total_hunks >= limits.max_hunks {
                return Err(Error::Limit("hunks"));
            }
            file.hunks.push(self.hunk()?);
            *total_hunks += 1;
        }
        if let Some(next) = self.lines.peek() {
            refuse(next, self.line + 1)?;
        }
        if file.hunks.is_empty() {
            return Err(malformed(self.line, "missing hunks"));
        }
        Ok(())
    }

    fn hunk(&mut self) -> Result<Hunk, Error> {
        let header = self
            .next()
            .ok_or_else(|| malformed(self.line, "missing hunks"))?;
        let line = self.line;
        let (old_start, old_count, new_start, new_count) = header_ranges(header, line)?;
        let mut lines: Vec<Line> = Vec::new();
        let (mut old, mut new) = (0usize, 0usize);
        let (mut old_ended, mut new_ended) = (false, false);
        while old < old_count || new < new_count {
            let bytes = self
                .next()
                .ok_or_else(|| malformed(self.line, "truncated hunk"))?;
            let [kind @ (b' ' | b'-' | b'+'), content @ ..] = bytes else {
                return Err(malformed(self.line, "invalid hunk line"));
            };
            let kind = *kind;
            if !bytes.ends_with(b"\n") {
                return Err(malformed(self.line, "invalid hunk line"));
            }
            if (kind != b'+' && old_ended) || (kind != b'-' && new_ended) {
                return Err(malformed(
                    self.line,
                    "content follows missing final newline",
                ));
            }
            old += usize::from(kind != b'+');
            new += usize::from(kind != b'-');
            if old > old_count || new > new_count {
                return Err(malformed(self.line, "hunk count mismatch"));
            }
            self.remaining_lines = self
                .remaining_lines
                .checked_sub(1)
                .ok_or(Error::Limit("content lines"))?;
            let mut content = content.to_vec();
            if let Some(marker) = self
                .lines
                .next_if(|line| line.starts_with(b"\\ No newline"))
            {
                self.line += 1;
                if trim_lf(marker) != b"\\ No newline at end of file" {
                    return Err(malformed(self.line, "invalid newline marker"));
                }
                content.pop();
                old_ended |= kind != b'+';
                new_ended |= kind != b'-';
            }
            lines.push(Line {
                kind,
                bytes: content,
            });
        }
        Ok(Hunk {
            line,
            old_start,
            new_start,
            lines,
        })
    }
}

fn header_ranges(header: &[u8], line: usize) -> Result<(usize, usize, usize, usize), Error> {
    let mut fields = header.split(|b| *b == b' ');
    if fields.next() != Some(b"@@".as_slice()) {
        return Err(malformed(line, "invalid hunk header"));
    }
    let old = fields
        .next()
        .ok_or_else(|| malformed(line, "missing old range"))?;
    let new = fields
        .next()
        .ok_or_else(|| malformed(line, "missing new range"))?;
    if !fields.next().is_some_and(|field| trim_lf(field) == b"@@") {
        return Err(malformed(line, "missing hunk terminator"));
    }
    let (old_start, old_count) = range(old, b'-', line)?;
    let (new_start, new_count) = range(new, b'+', line)?;
    Ok((old_start, old_count, new_start, new_count))
}

fn range(bytes: &[u8], prefix: u8, line: usize) -> Result<(usize, usize), Error> {
    let numbers = bytes
        .strip_prefix(&[prefix])
        .ok_or_else(|| malformed(line, "invalid range prefix"))?;
    let mut parts = numbers.split(|b| *b == b',');
    let start = number(parts.next().unwrap_or_default(), line)?;
    let count = parts
        .next()
        .map(|part| number(part, line))
        .transpose()?
        .unwrap_or(1);
    if parts.next().is_some() || (start == 0 && count != 0) {
        return Err(malformed(line, "invalid range"));
    }
    Ok((if count == 0 { start } else { start - 1 }, count))
}

fn number(bytes: &[u8], line: usize) -> Result<usize, Error> {
    if bytes.is_empty() {
        return Err(malformed(line, "empty range number"));
    }
    bytes.iter().try_fold(0usize, |n, b| {
        if !b.is_ascii_digit() {
            return Err(malformed(line, "invalid range number"));
        }
        n.checked_mul(10)
            .and_then(|n| n.checked_add((b - b'0') as usize))
            .ok_or_else(|| malformed(line, "range overflow"))
    })
}

fn path(bytes: &[u8], line: usize) -> Result<Option<Vec<u8>>, Error> {
    let bytes = trim_lf(bytes);
    let path = if bytes.first() == Some(&b'"') {
        quoted_path(bytes, line)?
    } else {
        bytes
            .split(|b| *b == b'\t')
            .next()
            .unwrap_or_default()
            .to_vec()
    };
    if path.is_empty() || path.contains(&0) {
        return Err(malformed(line, "empty or NUL path"));
    }
    Ok((path != b"/dev/null").then_some(path))
}

fn quoted_path(bytes: &[u8], line: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut i = 1;
    while let Some(&b) = bytes.get(i) {
        i += 1;
        if b == b'"' {
            if bytes.get(i).is_some_and(|&b| b != b'\t') {
                return Err(malformed(line, "trailing quoted path bytes"));
            }
            return Ok(out);
        }
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let escape = *bytes
            .get(i)
            .ok_or_else(|| malformed(line, "truncated path escape"))?;
        i += 1;
        let value = match escape {
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            b'"' => b'"',
            b'\\' => b'\\',
            b'0'..=b'3' => {
                let Some(&[middle, low]) = bytes.get(i..i + 2) else {
                    return Err(malformed(line, "truncated octal escape"));
                };
                if ![middle, low].iter().all(|b| matches!(b, b'0'..=b'7')) {
                    return Err(malformed(line, "invalid octal escape"));
                }
                i += 2;
                (escape - b'0') * 64 + (middle - b'0') * 8 + (low - b'0')
            }
            _ => return Err(malformed(line, "invalid path escape")),
        };
        out.push(value);
    }
    Err(malformed(line, "unterminated quoted path"))
}

fn refuse(line: &[u8], at: usize) -> Result<(), Error> {
    let feature = if line.starts_with(b"diff --cc ")
        || line.starts_with(b"diff --combined ")
        || line.starts_with(b"@@@")
    {
        "combined diff"
    } else if line.starts_with(b"GIT binary patch") || line.starts_with(b"Binary files ") {
        "binary patch"
    } else {
        return Ok(());
    };
    Err(Error::Unsupported { line: at, feature })
}

fn trim_lf(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

fn malformed(line: usize, reason: &'static str) -> Error {
    Error::Malformed { line, reason }
}

fn is_lf(byte: &u8) -> bool {
    *byte == b'\n'
}

fn validate_index(bytes: &[u8], line: usize) -> Result<(), Error> {
    let mut fields = bytes.split(|b| *b == b' ');
    let ids = fields.next().unwrap_or_default();
    let Some(split) = ids.windows(2).position(|pair| pair == b"..") else {
        return Err(malformed(line, "invalid index identities"));
    };
    let (old, rest) = ids.split_at(split);
    let new = rest.get(2..).unwrap_or_default();
    if old.is_empty()
        || new.is_empty()
        || old.len() > 64
        || new.len() > 64
        || !old.iter().chain(new).all(u8::is_ascii_hexdigit)
    {
        return Err(malformed(line, "invalid index identities"));
    }
    if let Some(mode) = fields.next()
        && !matches!(mode, b"100644" | b"100755" | b"120000")
    {
        return Err(Error::Unsupported {
            line,
            feature: "index mode",
        });
    }
    if fields.next().is_some() {
        return Err(malformed(line, "trailing index fields"));
    }
    Ok(())
}

fn mode_value(bytes: &[u8], line: usize) -> Result<crate::EntryMode, Error> {
    match bytes {
        b"100644" => Ok(crate::EntryMode::Blob),
        b"100755" => Ok(crate::EntryMode::Executable),
        b"120000" => Ok(crate::EntryMode::Symlink),
        _ => Err(Error::Unsupported {
            line,
            feature: "file mode",
        }),
    }
}

fn set_mode(
    slot: &mut Option<crate::EntryMode>,
    value: crate::EntryMode,
    line: usize,
) -> Result<(), Error> {
    if slot.is_some() {
        return Err(malformed(line, "duplicate mode"));
    }
    *slot = Some(value);
    Ok(())
}

fn operation_header(line: &[u8]) -> Option<(super::FileOperation, usize, &[u8])> {
    [
        (b"rename from ".as_slice(), super::FileOperation::Rename, 0),
        (b"rename to ".as_slice(), super::FileOperation::Rename, 1),
        (b"copy from ".as_slice(), super::FileOperation::Copy, 0),
        (b"copy to ".as_slice(), super::FileOperation::Copy, 1),
    ]
    .into_iter()
    .find_map(|(prefix, operation, side)| {
        line.strip_prefix(prefix)
            .map(|bytes| (operation, side, bytes))
    })
}

#[expect(
    clippy::indexing_slicing,
    reason = "positions come from searching these bytes"
)]
fn git_paths(bytes: &[u8], line: usize) -> Result<(Vec<u8>, Vec<u8>), Error> {
    if bytes.starts_with(b"\"") {
        let mut escaped = false;
        let end = bytes
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(at, byte)| {
                if escaped {
                    escaped = false;
                    None
                } else if *byte == b'\\' {
                    escaped = true;
                    None
                } else if *byte == b'"' {
                    Some(at + 1)
                } else {
                    None
                }
            })
            .ok_or_else(|| malformed(line, "unterminated Git path"))?;
        let old = quoted_path(&bytes[..end], line)?;
        let rest = bytes
            .get(end + 1..)
            .filter(|_| bytes.get(end) == Some(&b' '))
            .ok_or_else(|| malformed(line, "missing Git destination"))?;
        let new = if rest.starts_with(b"\"") {
            quoted_path(rest, line)?
        } else {
            rest.to_vec()
        };
        return Ok((old, new));
    }
    for at in bytes
        .windows(3)
        .enumerate()
        .filter_map(|(at, bytes)| (bytes == b" b/").then_some(at))
    {
        let old = &bytes[..at];
        let new = &bytes[at + 1..];
        if old.strip_prefix(b"a/") == new.strip_prefix(b"b/") {
            return Ok((old.to_vec(), new.to_vec()));
        }
    }
    Err(malformed(
        line,
        "ambiguous Git paths without authoritative file headers",
    ))
}

fn full_index(bytes: &[u8]) -> Option<(crate::ObjectId, crate::ObjectId)> {
    let ids = bytes.split(|byte| *byte == b' ').next()?;
    let at = ids.windows(2).position(|pair| pair == b"..")?;
    let (old, new) = ids.split_at_checked(at)?;
    let new = new.strip_prefix(b"..")?;
    let old: crate::ObjectId = std::str::from_utf8(old).ok()?.parse().ok()?;
    let new: crate::ObjectId = std::str::from_utf8(new).ok()?.parse().ok()?;
    (old.format() == new.format()).then_some((old, new))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test fixtures"
)]
mod mail_tests {
    use super::*;

    #[test]
    fn signature_shaped_deletion_is_counted_hunk_content() {
        let patch = parse_mail(b"diffstat preamble\ndiff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1,2 +1 @@\n-base\n-- \n+new\n-- \nsignature\n", Limits::default()).unwrap();
        assert_eq!(
            patch.files()[0].apply(b"base\n- \n").unwrap().content,
            b"new\n"
        );
    }

    #[test]
    fn traditional_sections_after_git_file_are_refused() {
        assert!(parse_mail(b"diff --git a/one b/one\n--- a/one\n+++ b/one\n@@ -1 +1 @@\n-old\n+new\n--- a/two\n+++ b/two\n@@ -1 +1 @@\n-old\n+new\n", Limits::default()).is_err());
    }
}
