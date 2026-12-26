//! Finds the parent lines that an ignored commit's lines most likely came from.
//!
//! These rules were worked out by running `git blame --ignore-rev` on generated files and comparing
//! its answers with a model, without reading its source. They have two passes over each edit:
//!
//! 1. Lines the edit added are paired with lines it removed, keeping their order. The pairing whose
//!    best candidate stands out most is fixed first, then the lines on each side of it are paired
//!    separately. Only removed lines within [`WINDOW`] of the proportional position are considered.
//! 2. A line still unpaired goes to the most similar line anywhere in the parent file, if at least
//!    [`MINIMUM_ELSEWHERE`] pairs of characters match. This finds moved and duplicated lines.
//!
//! A pair of characters that explains one line is used up in the first pass, so a parent line
//! split in two matches both halves, while a duplicated line matches only one copy.
use std::cmp::Reverse;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Error;
use crate::content_diff::ContentEdit;

/// How far from its proportional position in an edit a line can be paired.
const WINDOW: usize = 10;

/// Similarity required of a line outside the edit.
const MINIMUM_ELSEWHERE: usize = 10;

/// Similarity is worth this much, less one for each line of distance.
const SIMILARITY_WEIGHT: u64 = 1000;

/// Maps each new line inside `edits` to the old line it most likely came from.
///
/// Lines outside the edits, and lines with no candidate, are `None`.
pub(super) fn guess_origins(
    old: &[u8],
    new: &[u8],
    edits: &[ContentEdit],
    work: &mut Work<'_>,
) -> Result<Vec<Option<usize>>, Error> {
    if edits.is_empty() {
        return Ok(vec![None; lines(new).count()]);
    }

    let new_lines = character_pairs(new, work)?;
    let mut old_lines = character_pairs(old, work)?;
    let mut origins = vec![None; new_lines.len()];
    for edit in edits {
        let removed = &mut old_lines[edit.old_lines.clone()];
        let added = &new_lines[edit.new_lines.clone()];
        for (line, origin) in pair_in_order(removed, added, work)? {
            origins[edit.new_lines.start + line] = Some(edit.old_lines.start + origin);
        }

        for line in edit.new_lines.clone() {
            if origins[line].is_none() {
                origins[line] = most_similar(&old_lines, line, &new_lines[line], work)?;
            }
        }
    }
    Ok(origins)
}

/// Pairs added lines with removed lines without crossing, most distinctive first.
fn pair_in_order(
    removed: &mut [CharacterPairs],
    added: &[CharacterPairs],
    work: &mut Work<'_>,
) -> Result<Vec<(usize, usize)>, Error> {
    let mut pairs = Vec::new();
    if removed.is_empty() || added.is_empty() {
        return Ok(pairs);
    }

    let mut candidates = Vec::with_capacity(added.len());
    for (line, characters) in added.iter().enumerate() {
        let expected = proportional_position(line, added.len(), removed.len());
        candidates.push(Candidates::new(expected, characters, removed, work)?);
    }

    // The later side is pushed first: the side before a pair may use up the line both sides share.
    let mut ranges = vec![(0..removed.len(), 0..added.len())];
    while let Some((old, new)) = ranges.pop() {
        for line in new.clone() {
            candidates[line].narrow(&old, &added[line], removed, work)?;
        }
        let best = new
            .clone()
            .filter_map(|line| Some((candidates[line].best?, line)))
            .max_by_key(|&(best, line)| (best.certainty, Reverse(line)));
        let Some((best, line)) = best else {
            continue;
        };

        pairs.push((line, best.origin));
        removed[best.origin].use_up(&added[line]);
        ranges.push((best.origin..old.end, line + 1..new.end));
        ranges.push((old.start..best.origin + 1, new.start..line));
    }
    Ok(pairs)
}

/// The removed line at the same relative position as `line` has among the added lines.
fn proportional_position(line: usize, added: usize, removed: usize) -> usize {
    let position = (2 * line as u128 + 1) * removed as u128 / (2 * added as u128);
    usize::try_from(position).expect("position is below the removed line count")
}

/// Finds the most similar old line, preferring the nearest line number and then the later line.
fn most_similar(
    old_lines: &[CharacterPairs],
    line: usize,
    characters: &CharacterPairs,
    work: &mut Work<'_>,
) -> Result<Option<usize>, Error> {
    if characters.0.len() < MINIMUM_ELSEWHERE {
        return Ok(None);
    }

    let mut best = None;
    for (index, old) in old_lines.iter().enumerate() {
        let similarity = old.similarity(characters, work)?;
        if similarity >= MINIMUM_ELSEWHERE {
            best = best.max(Some((similarity, Reverse(index.abs_diff(line)), index)));
        }
    }
    Ok(best.map(|(_, _, index)| index))
}

/// The removed lines one added line can be paired with.
struct Candidates {
    /// Proportional position of the added line among the removed lines.
    expected: usize,
    /// Similarities to the removed lines from `first`.
    similarities: Vec<usize>,
    first: usize,
    best: Option<Best>,
}

#[derive(Clone, Copy)]
struct Best {
    /// Rises with the similarity and with the lead over the next candidate.
    certainty: u64,
    origin: usize,
}

impl Candidates {
    fn new(
        expected: usize,
        characters: &CharacterPairs,
        removed: &[CharacterPairs],
        work: &mut Work<'_>,
    ) -> Result<Self, Error> {
        let first = expected.saturating_sub(WINDOW);
        let last = (expected + WINDOW).min(removed.len() - 1);
        let mut candidates = Self {
            expected,
            similarities: Vec::with_capacity(last - first + 1),
            first,
            best: None,
        };
        for old in &removed[first..=last] {
            candidates
                .similarities
                .push(old.similarity(characters, work)?);
        }
        candidates.best = candidates.find_best(&(0..removed.len()));
        Ok(candidates)
    }

    /// Limits candidates to `old`.
    ///
    /// Only the outermost lines of `old` were shared with another range, so only their characters
    /// can have been used up since the last call.
    fn narrow(
        &mut self,
        old: &Range<usize>,
        characters: &CharacterPairs,
        removed: &[CharacterPairs],
        work: &mut Work<'_>,
    ) -> Result<(), Error> {
        let window = self.first..self.first + self.similarities.len();
        let inside = old.start < window.start && window.end < old.end;
        if inside {
            return Ok(());
        }

        for edge in [old.start, old.end - 1] {
            if window.contains(&edge) {
                self.similarities[edge - self.first] =
                    removed[edge].similarity(characters, work)?;
            }
        }
        self.best = self.find_best(old);
        Ok(())
    }

    fn find_best(&self, old: &Range<usize>) -> Option<Best> {
        let mut best = (0, 0);
        let mut second = 0;
        for (index, similarity) in self.similarities.iter().enumerate() {
            let origin = self.first + index;
            if !old.contains(&origin) {
                continue;
            }
            let distance = origin.abs_diff(self.expected) as u64;
            let score = *similarity as u64 * (SIMILARITY_WEIGHT - distance);
            if score > best.0 {
                second = best.0;
                best = (score, origin);
            } else {
                second = second.max(score);
            }
        }

        let (score, origin) = best;
        (score > 0).then_some(Best {
            certainty: 2 * score - second,
            origin,
        })
    }
}

/// The adjacent character pairs of a line, sorted, with one entry per occurrence.
///
/// ASCII case is ignored. Spaces, tabs and carriage returns separate words, and the first and last
/// character of each word also pair with the word boundary.
struct CharacterPairs(Vec<[u8; 2]>);

/// Fingerprints every line of a file.
fn character_pairs(content: &[u8], work: &mut Work<'_>) -> Result<Vec<CharacterPairs>, Error> {
    lines(content)
        .map(|line| {
            work.spend(line.len() + 1)?;
            Ok(CharacterPairs::new(line))
        })
        .collect()
}

impl CharacterPairs {
    fn new(line: &[u8]) -> Self {
        let mut pairs = Vec::with_capacity(line.len() + 1);
        for word in line.split(|byte| matches!(byte, b' ' | b'\t' | b'\r')) {
            let mut previous = 0;
            for byte in word {
                let byte = byte.to_ascii_lowercase();
                pairs.push([previous, byte]);
                previous = byte;
            }
            if !word.is_empty() {
                pairs.push([previous, 0]);
            }
        }
        pairs.sort_unstable();
        Self(pairs)
    }

    /// Counts the pairs both lines contain.
    fn similarity(&self, other: &Self, work: &mut Work<'_>) -> Result<usize, Error> {
        work.spend(self.0.len() + other.0.len() + 1)?;
        let mut others = other.0.iter().peekable();
        let shared = self.0.iter().filter(|pair| {
            while others.next_if(|other| other < pair).is_some() {}
            others.next_if_eq(pair).is_some()
        });
        Ok(shared.count())
    }

    /// Removes the pairs both lines contain.
    fn use_up(&mut self, other: &Self) {
        let mut others = other.0.iter().peekable();
        self.0.retain(|pair| {
            while others.next_if(|other| *other < pair).is_some() {}
            others.next_if_eq(&pair).is_none()
        });
    }
}

/// Bounded, cancellable work: one unit per character fingerprinted, character pair visited and
/// line considered.
pub(super) struct Work<'a> {
    pub(super) remaining: usize,
    pub(super) cancel: &'a AtomicBool,
}

impl Work<'_> {
    fn spend(&mut self, count: usize) -> Result<(), Error> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        self.remaining = self
            .remaining
            .checked_sub(count)
            .ok_or(Error::Limit("line matching"))?;
        Ok(())
    }
}

/// Lines without their terminating LF.
fn lines(content: &[u8]) -> impl Iterator<Item = &[u8]> {
    content
        .split_inclusive(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\n").unwrap_or(line))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Expected origins are what `git blame --ignore-rev` printed for the same two versions.
    #[rstest]
    #[case::reindented("foo();\nbar();\n", "  foo();\n  bar();\n", &[Some(0), Some(1)])]
    #[case::split("call(first, second)\n", "call(\n  first,\n  second)\n", &[Some(0), Some(0), Some(0)])]
    #[case::joined("call(\nfirst,\nsecond)\n", "call(first, second)\n", &[Some(2)])]
    #[case::case_only("Foo Bar\n", "foo bar\n", &[Some(0)])]
    #[case::unrelated("aaaa bbbb\n", "wxyz qrst\n", &[None])]
    #[case::duplicated("foo bar\n", "foo bar1\nfoo bar2\n", &[Some(0), None])]
    #[case::merged_near_the_middle("foo bar1\nfoo bar2\nfoo bar3\n", "foo bar\n", &[Some(1)])]
    #[case::short_swap("alpha one\nbeta two\n", "beta two!\nalpha one!\n", &[None, Some(0)])]
    #[case::long_swap("abcdefghijk\n0123456789_\n", "0123456789_!\nabcdefghijk!\n", &[Some(1), Some(0)])]
    fn pairs_changed_lines_as_git_does(
        #[case] old: &str,
        #[case] new: &str,
        #[case] expected: &[Option<usize>],
    ) {
        let edits = [ContentEdit {
            old_lines: 0..old.lines().count(),
            new_lines: 0..new.lines().count(),
            old_bytes: 0..old.len(),
            new_bytes: 0..new.len(),
        }];
        let mut work = Work {
            remaining: 10_000,
            cancel: &AtomicBool::new(false),
        };

        let origins = guess_origins(old.as_bytes(), new.as_bytes(), &edits, &mut work).unwrap();

        assert_eq!(origins, expected);
    }

    /// The product of the line counts does not fit in 32 bits.
    #[test]
    fn positions_of_large_edits_do_not_overflow() {
        assert_eq!(proportional_position(49_999, 50_000, 50_000), 49_999);
        assert_eq!(
            proportional_position(999_999, 1_000_000, 1_000_000),
            999_999
        );
    }

    /// Lines without characters must be charged too, or a file of them would be free to scan.
    #[rstest]
    #[case::fingerprints("ab\n", "ac\n", 5)]
    #[case::blank_lines("\n\n\n\n", " \n", 6)]
    fn work_is_bounded(#[case] old: &str, #[case] new: &str, #[case] remaining: usize) {
        let edits = [ContentEdit {
            old_lines: 0..old.lines().count(),
            new_lines: 0..new.lines().count(),
            old_bytes: 0..old.len(),
            new_bytes: 0..new.len(),
        }];
        let mut work = Work {
            remaining,
            cancel: &AtomicBool::new(false),
        };

        let error = guess_origins(old.as_bytes(), new.as_bytes(), &edits, &mut work).unwrap_err();

        assert!(matches!(error, Error::Limit("line matching")));
    }

    #[test]
    fn cancellation_stops_before_any_comparison() {
        let edits = [ContentEdit {
            old_lines: 0..1,
            new_lines: 0..1,
            old_bytes: 0..3,
            new_bytes: 0..3,
        }];
        let mut work = Work {
            remaining: 1_000,
            cancel: &AtomicBool::new(true),
        };

        let error = guess_origins(b"ab\n", b"ac\n", &edits, &mut work).unwrap_err();

        assert!(matches!(error, Error::Cancelled));
        assert_eq!(work.remaining, 1_000);
    }
}
