#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "parses untrusted patches and mail (#103)"
)]

use super::{Applied, Error, FilePatch, Hunk, HunkResult, Limits, Line};

pub(super) const OUTPUT_BYTES: &str = "output bytes";

pub(super) fn apply(file: &FilePatch, preimage: &[u8], limits: Limits) -> Result<Applied, Error> {
    if preimage.len() > limits.max_input_bytes {
        return Err(Error::Limit("input bytes"));
    }
    if file.hunks.len() > limits.max_hunks {
        return Err(Error::Limit("hunks"));
    }
    if file.old_path.is_none() && !preimage.is_empty() {
        return Err(Error::Mismatch { line: file.line });
    }

    let mut result = Applied {
        content: Vec::new(),
        hunks: Vec::new(),
    };
    let mut cursor = Cursor::new(preimage, limits.max_search_bytes);
    let mut postimage_ended = false;
    let mut remaining_lines = limits.max_lines;
    for hunk in &file.hunks {
        let mismatch = || Error::Mismatch { line: hunk.line };
        if postimage_ended {
            return Err(mismatch());
        }

        let skip = cursor.locate(hunk)?.ok_or_else(mismatch)?;
        let untouched = cursor.keep_lines(skip).ok_or_else(mismatch)?;
        append(&mut result.content, untouched, limits)?;
        result.hunks.push(HunkResult {
            patch_line: hunk.line,
            old_start: cursor.old_line,
            new_start: cursor.new_line,
        });

        for line in &hunk.lines {
            remaining_lines = remaining_lines
                .checked_sub(1)
                .ok_or(Error::Limit("content lines"))?;
            if line.kind != b'+' {
                let actual = take_line(&mut cursor.remaining).ok_or_else(mismatch)?;
                if actual != line.bytes {
                    return Err(mismatch());
                }
                cursor.old_line += 1;
            }
            if line.kind != b'-' {
                if postimage_ended {
                    return Err(mismatch());
                }
                postimage_ended = !line.bytes.ends_with(b"\n");
                append(&mut result.content, &line.bytes, limits)?;
                cursor.new_line += 1;
            }
        }
    }

    if postimage_ended && !cursor.remaining.is_empty() {
        return Err(Error::Mismatch {
            line: file.hunks.last().map_or(file.line, |hunk| hunk.line),
        });
    }
    append(&mut result.content, cursor.remaining, limits)?;
    if file.new_path.is_none() && !result.content.is_empty() {
        return Err(Error::Mismatch {
            line: file.hunks.last().map_or(file.line, |hunk| hunk.line),
        });
    }
    Ok(result)
}

/// Progress through the preimage. Hunks are consumed in order, so everything before the cursor is
/// either replaced by a hunk or listed in `untouched`.
struct Cursor<'a> {
    remaining: &'a [u8],
    old_line: usize,
    new_line: usize,
    untouched: Vec<Untouched<'a>>,
    search_bytes: usize,
}

/// Lines copied between hunks, positioned in the postimage.
struct Untouched<'a> {
    start: usize,
    end: usize,
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn new(preimage: &'a [u8], search_bytes: usize) -> Self {
        Self {
            remaining: preimage,
            old_line: 0,
            new_line: 0,
            untouched: Vec::new(),
            search_bytes,
        }
    }

    /// Lines between the cursor and the place where `hunk` applies.
    fn locate(&mut self, hunk: &Hunk) -> Result<Option<usize>, Error> {
        if let Some(skip) = self.declared(hunk) {
            return Ok(Some(skip));
        }

        // Without old lines every position matches, so only the declared one is meaningful.
        let old: Vec<&Line> = old_lines(hunk).collect();
        if old.is_empty() {
            return Ok(None);
        }

        let at_start = hunk.old_start == 0;
        let at_end = hunk.lines.last().is_some_and(|line| line.kind != b' ');
        if at_start && self.new_line != 0 {
            return Ok(None);
        }
        let Some(skip) = self.nearest(&old, hunk.new_start, at_start, at_end)? else {
            return Ok(None);
        };

        let pinned = at_start || at_end;
        if !pinned && self.earlier_is_nearer(&old, hunk.new_start, skip)? {
            return Ok(None);
        }
        Ok(Some(skip))
    }

    /// Accepts the header's position when both of its line numbers agree with earlier hunks.
    fn declared(&self, hunk: &Hunk) -> Option<usize> {
        let skip = hunk.old_start.checked_sub(self.old_line)?;
        if self.new_line.checked_add(skip)? != hunk.new_start {
            return None;
        }

        let mut rest = self.remaining;
        for _ in 0..skip {
            take_line(&mut rest)?;
        }
        old_lines(hunk)
            .all(|line| take_line(&mut rest) == Some(&line.bytes))
            .then_some(skip)
    }

    /// Finds the match nearest the declared postimage line, preferring the later of two equally
    /// near ones. A match at either pin is the only candidate.
    fn nearest(
        &mut self,
        old: &[&Line],
        new_start: usize,
        at_start: bool,
        at_end: bool,
    ) -> Result<Option<usize>, Error> {
        let mut rest = self.remaining;
        let mut nearest = None;
        for skip in 0.. {
            let position = self.new_line + skip;
            let distance = position.abs_diff(new_start);
            if nearest.is_some_and(|(_, best)| distance > best) {
                break;
            }

            if let Some(after) = self.matched(old, rest)?
                && (!at_end || after.is_empty())
            {
                nearest = Some((skip, distance));
                if position >= new_start {
                    break;
                }
            }
            if at_start || take_line(&mut rest).is_none() {
                break;
            }
        }
        Ok(nearest.map(|(skip, _)| skip))
    }

    /// Whether Git would move the hunk before an earlier one, which this in-order pass cannot do.
    fn earlier_is_nearer(
        &mut self,
        old: &[&Line],
        new_start: usize,
        skip: usize,
    ) -> Result<bool, Error> {
        let best = (self.new_line + skip).abs_diff(new_start);
        for index in (0..self.untouched.len()).rev() {
            let Some(&Untouched { start, end, bytes }) = self.untouched.get(index) else {
                break;
            };
            if end.saturating_add(best) <= new_start {
                break;
            }

            let mut rest = bytes;
            for position in start..end {
                if position.abs_diff(new_start) < best && self.matched(old, rest)?.is_some() {
                    return Ok(true);
                }
                let skipped = take_line(&mut rest).unwrap_or_default();
                self.charge(skipped.len())?;
            }
        }
        Ok(false)
    }

    /// Compares the hunk's old lines at the start of `rest` and returns what follows them.
    fn matched<'b>(
        &mut self,
        old: &[&Line],
        mut rest: &'b [u8],
    ) -> Result<Option<&'b [u8]>, Error> {
        for expected in old {
            let actual = take_line(&mut rest).unwrap_or_default();
            self.charge(actual.len().max(1))?;
            if actual != expected.bytes {
                return Ok(None);
            }
        }
        Ok(Some(rest))
    }

    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.search_bytes = self
            .search_bytes
            .checked_sub(bytes)
            .ok_or(Error::Limit("hunk search bytes"))?;
        Ok(())
    }

    /// Advances over `count` lines that no hunk changes.
    fn keep_lines(&mut self, count: usize) -> Option<&'a [u8]> {
        let before = self.remaining;
        for _ in 0..count {
            take_line(&mut self.remaining)?;
        }

        #[expect(clippy::indexing_slicing, reason = "remaining is a suffix of before")]
        let bytes = &before[..before.len() - self.remaining.len()];
        let start = self.new_line;
        self.old_line += count;
        self.new_line += count;
        // Adjacent hunks leave nothing between them, and later searches visit every entry.
        if count > 0 {
            self.untouched.push(Untouched {
                start,
                end: self.new_line,
                bytes,
            });
        }
        Some(bytes)
    }
}

fn old_lines(hunk: &Hunk) -> impl Iterator<Item = &Line> {
    hunk.lines.iter().filter(|line| line.kind != b'+')
}

fn take_line<'a>(remaining: &mut &'a [u8]) -> Option<&'a [u8]> {
    if remaining.is_empty() {
        return None;
    }
    let end = remaining
        .iter()
        .position(|b| *b == b'\n')
        .map_or(remaining.len(), |i| i + 1);
    let (line, rest) = remaining.split_at(end);
    *remaining = rest;
    Some(line)
}

fn append(output: &mut Vec<u8>, bytes: &[u8], limits: Limits) -> Result<(), Error> {
    if bytes.len() > limits.max_output_bytes.saturating_sub(output.len()) {
        return Err(Error::Limit(OUTPUT_BYTES));
    }
    output.extend_from_slice(bytes);
    Ok(())
}
