use std::borrow::Cow;
use std::convert::Infallible;
use std::sync::atomic::AtomicBool;

use super::{ConflictStyle, ContentHunk, ContentMerge, MarkerOptions};
use crate::content_diff::{self, BinaryMode, ContentDiff, ContentEdit, DiffError, DiffLimits};

impl ContentMerge {
    /// Renders resolved bytes and conflict markers without changing the stored result.
    ///
    /// Binary conflicts emit ours verbatim. Text conflict payloads receive a terminating LF
    /// when needed to put the following marker on its own line. Resolved bytes remain exact.
    /// Labels are emitted verbatim, preceded by a space when nonempty.
    ///
    /// The marked blocks are those of `git merge-file`, and need not correspond to
    /// [`Self::hunks`]. The merge style takes lines that both sides have out of a conflict, which
    /// can split it, but keeps conflicts together when the lines between them are three or fewer or
    /// have no ASCII letter or digit. A conflict whose sides together exceed the default
    /// [`DiffLimits`] is not split. Zdiff3 only moves common complete boundary lines outside the
    /// markers. Diff3 retains full region payloads.
    ///
    /// ```
    /// use girt::merge::{MarkerOptions, content};
    ///
    /// let ours = b"A\n1\n2\n3\n4\nB\n";
    /// let theirs = b"C\n1\n2\n3\n4\nD\n";
    /// let merged = content(b"old\n", ours, theirs)?;
    ///
    /// assert_eq!(merged.hunks().len(), 1);
    /// assert_eq!(
    ///     merged.render(&MarkerOptions::default()),
    ///     b"<<<<<<< ours\nA\n=======\nC\n>>>>>>> theirs\n1\n2\n3\n4\n\
    ///       <<<<<<< ours\nB\n=======\nD\n>>>>>>> theirs\n"
    /// );
    /// # Ok::<(), girt::merge::Error>(())
    /// ```
    pub fn render(&self, options: &MarkerOptions) -> Vec<u8> {
        render(&self.rendered_pieces(options.style), options)
    }

    /// [`Self::render`], or `None` when the output would be longer than `limit` bytes.
    pub(super) fn render_within(&self, options: &MarkerOptions, limit: usize) -> Option<Vec<u8>> {
        let pieces = self.rendered_pieces(options.style);
        let fits = rendered_len(&pieces, options).is_some_and(|length| length <= limit);
        fits.then(|| render(&pieces, options))
    }

    /// [`Self::pieces`] without failing: a conflict too large to compare is not split.
    fn rendered_pieces(&self, style: ConflictStyle) -> Vec<Piece<'_>> {
        let never = AtomicBool::new(false);
        let Ok(pieces) = self.pieces(style, |ours, theirs| {
            let edits = differences(ours, theirs, DiffLimits::default(), &never)
                .unwrap_or_else(|_| vec![between_boundaries(ours, theirs)]);
            Ok::<_, Infallible>(edits)
        });
        pieces
    }

    /// The text to write in order, with the conflicts `style` marks. `differences` compares the
    /// two sides of a conflict for the merge style.
    fn pieces<E>(
        &self,
        style: ConflictStyle,
        differences: impl Fn(&[u8], &[u8]) -> Result<Vec<Ranges>, E>,
    ) -> Result<Vec<Piece<'_>>, E> {
        let mut pieces = Vec::new();
        for (index, hunk) in self.hunks.iter().enumerate() {
            match hunk {
                ContentHunk::Resolved(bytes) if self.one_sided.binary_search(&index).is_ok() => {
                    pieces.push(Piece::OneSided(bytes));
                }
                ContentHunk::Resolved(bytes) => push_common(&mut pieces, bytes),
                ContentHunk::Conflict { ours, .. } if self.binary => {
                    push_common(&mut pieces, ours);
                }
                ContentHunk::Conflict { base, ours, theirs } => {
                    let edits = match style {
                        ConflictStyle::Merge => differences(ours, theirs)?,
                        ConflictStyle::Diff3 => vec![[0..ours.len(), 0..theirs.len()]],
                        ConflictStyle::Zdiff3 => vec![between_boundaries(ours, theirs)],
                    };
                    push_conflicts(&mut pieces, base, ours, theirs, &edits);
                }
            }
        }

        Ok(match style {
            ConflictStyle::Merge => join_close_conflicts(pieces),
            ConflictStyle::Diff3 | ConflictStyle::Zdiff3 => pieces,
        })
    }

    /// Resolves each conflict in the merge style's blocks to our lines followed by theirs.
    pub(super) fn into_union(
        self,
        limits: DiffLimits,
        cancel: &AtomicBool,
    ) -> Result<Self, DiffError> {
        let pieces = self.pieces(ConflictStyle::Merge, |ours, theirs| {
            differences(ours, theirs, limits, cancel)
        })?;
        let mut bytes = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Common(text) => bytes.extend_from_slice(&text),
                Piece::OneSided(text) => bytes.extend_from_slice(text),
                Piece::Conflict { ours, theirs, .. } => {
                    bytes.extend_from_slice(&ours);
                    if !ours.is_empty() && !ours.ends_with(b"\n") && !theirs.is_empty() {
                        bytes.push(b'\n');
                    }
                    bytes.extend_from_slice(&theirs);
                }
            }
        }
        Ok(Self::resolved(bytes))
    }
}

/// A part of the rendered file.
enum Piece<'a> {
    /// Resolved text that both sides have, so it can also be shown inside a conflict.
    Common(Cow<'a, [u8]>),
    /// Resolved text including a change that only one side made.
    OneSided(&'a [u8]),
    /// Text to put between markers.
    Conflict {
        base: &'a [u8],
        ours: Cow<'a, [u8]>,
        theirs: Cow<'a, [u8]>,
    },
}

fn render(pieces: &[Piece<'_>], options: &MarkerOptions) -> Vec<u8> {
    let mut output = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Common(bytes) => output.extend_from_slice(bytes),
            Piece::OneSided(bytes) => output.extend_from_slice(bytes),
            Piece::Conflict { base, ours, theirs } => {
                marker(&mut output, b'<', &options.ours, options);
                payload(&mut output, ours);
                if options.style != ConflictStyle::Merge {
                    marker(&mut output, b'|', &options.base, options);
                    payload(&mut output, base);
                }
                marker(&mut output, b'=', &[], options);
                payload(&mut output, theirs);
                marker(&mut output, b'>', &options.theirs, options);
            }
        }
    }
    output
}

/// The length of [`render`]'s output, or `None` when that is too long to count.
fn rendered_len(pieces: &[Piece<'_>], options: &MarkerOptions) -> Option<usize> {
    let marker = |label: &[u8]| {
        let space = usize::from(!label.is_empty());
        options.width.get().checked_add(label.len() + space + 1)
    };
    let payload = |bytes: &[u8]| {
        let newline = usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
        bytes.len() + newline
    };
    let mut total = 0usize;
    for piece in pieces {
        let length = match piece {
            Piece::Common(bytes) => bytes.len(),
            Piece::OneSided(bytes) => bytes.len(),
            Piece::Conflict { base, ours, theirs } => {
                let base = match options.style {
                    ConflictStyle::Merge => 0,
                    _ => marker(&options.base)?.checked_add(payload(base))?,
                };
                marker(&options.ours)?
                    .checked_add(payload(ours))?
                    .checked_add(base)?
                    .checked_add(marker(&[])?)?
                    .checked_add(payload(theirs))?
                    .checked_add(marker(&options.theirs)?)?
            }
        };
        total = total.checked_add(length)?;
    }
    Some(total)
}

type Ranges = [std::ops::Range<usize>; 2];

/// The parts of the two sides that differ, with common lines between them.
fn differences(
    ours: &[u8],
    theirs: &[u8],
    limits: DiffLimits,
    cancel: &AtomicBool,
) -> Result<Vec<Ranges>, DiffError> {
    let ranges = |edit: &ContentEdit| [edit.old_bytes.clone(), edit.new_bytes.clone()];
    let diff = content_diff::diff(ours, theirs, BinaryMode::Text, limits, cancel)?;
    Ok(match diff {
        ContentDiff::Text(text) if !text.edits().is_empty() => {
            text.edits().iter().map(ranges).collect()
        }
        // The sides are equal, in a conflict a caller built.
        _ => vec![between_boundaries(ours, theirs)],
    })
}

/// Everything between the complete lines that both sides start and end with.
fn between_boundaries(ours: &[u8], theirs: &[u8]) -> Ranges {
    let (prefix, suffix) = common_boundaries(ours, theirs);
    [prefix..ours.len() - suffix, prefix..theirs.len() - suffix]
}

fn common_boundaries(ours: &[u8], theirs: &[u8]) -> (usize, usize) {
    let mut prefix = 0;
    for (a, b) in ours
        .split_inclusive(|b| *b == b'\n')
        .zip(theirs.split_inclusive(|b| *b == b'\n'))
    {
        if a != b {
            break;
        }
        prefix += a.len();
    }
    let a = &ours[prefix..];
    let b = &theirs[prefix..];
    // Reverse iteration must retain the LF on its line, including unterminated final lines.
    let a: Vec<_> = a.split_inclusive(|b| *b == b'\n').collect();
    let b: Vec<_> = b.split_inclusive(|b| *b == b'\n').collect();
    let mut suffix = 0;
    for (a, b) in a.iter().rev().zip(b.iter().rev()) {
        if a != b {
            break;
        }
        suffix += a.len();
    }
    (prefix, suffix)
}

fn push_conflicts<'a>(
    pieces: &mut Vec<Piece<'a>>,
    base: &'a [u8],
    ours: &'a [u8],
    theirs: &'a [u8],
    edits: &[Ranges],
) {
    let mut cursor = 0;
    for [left, right] in edits {
        push_common(pieces, &ours[cursor..left.start]);
        pieces.push(Piece::Conflict {
            base,
            ours: Cow::Borrowed(&ours[left.clone()]),
            theirs: Cow::Borrowed(&theirs[right.clone()]),
        });
        cursor = left.end;
    }
    push_common(pieces, &ours[cursor..]);
}

fn push_common<'a>(pieces: &mut Vec<Piece<'a>>, bytes: &'a [u8]) {
    match pieces.last_mut() {
        _ if bytes.is_empty() => {}
        Some(Piece::Common(previous)) => previous.to_mut().extend_from_slice(bytes),
        _ => pieces.push(Piece::Common(Cow::Borrowed(bytes))),
    }
}

/// Joins conflicts that have too little between them to be worth showing separately.
fn join_close_conflicts(pieces: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let mut joined: Vec<Piece<'_>> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        if let Piece::Conflict { ours, theirs, .. } = &piece
            && let [
                ..,
                Piece::Conflict {
                    ours: previous_ours,
                    theirs: previous_theirs,
                    ..
                },
                Piece::Common(gap),
            ] = joined.as_mut_slice()
            && is_negligible(gap)
        {
            previous_ours.to_mut().extend_from_slice(gap);
            previous_ours.to_mut().extend_from_slice(ours);
            previous_theirs.to_mut().extend_from_slice(gap);
            previous_theirs.to_mut().extend_from_slice(theirs);
            joined.pop();
        } else {
            joined.push(piece);
        }
    }
    joined
}

/// Whether Git shows the text between two conflicts as part of one conflict.
///
/// Worked out from the output of `git merge-file`, as [`ContentMerge::render`] describes.
fn is_negligible(gap: &[u8]) -> bool {
    gap.split_inclusive(|b| *b == b'\n').count() <= 3 || !gap.iter().any(u8::is_ascii_alphanumeric)
}

fn marker(output: &mut Vec<u8>, byte: u8, label: &[u8], options: &MarkerOptions) {
    output.extend(std::iter::repeat_n(byte, options.width.get()));
    if !label.is_empty() {
        output.push(b' ');
        output.extend_from_slice(label);
    }
    output.push(b'\n');
}

fn payload(output: &mut Vec<u8>, bytes: &[u8]) {
    output.extend_from_slice(bytes);
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        output.push(b'\n');
    }
}
