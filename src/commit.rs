//! Commit snapshots, ordered parent edges, identities, and messages.
//!
//! A [`Commit`] names a root tree and ordered parents, plus author, committer, headers, and
//! message. A root commit has no parents; a merge has multiple parents. Parent order is meaningful.
//! Times are metadata, not a reliable ordering of ancestry. Use [`crate::history`] for graph
//! queries and [`crate::refs`] to make a stored commit reachable by name.
//!
//! # Read graph records without normalizing the payload
//!
//! ```
//! use girt::{Commit, ObjectFormat, Tree};
//!
//! let tree = Tree::new(ObjectFormat::Sha1, vec![])?;
//! let payload = format!("tree {}\n\nImported snapshot\n", tree.id());
//! let commit = Commit::parse(ObjectFormat::Sha1, payload.as_bytes())?;
//!
//! assert_eq!(commit.tree(), tree.id());
//! assert!(commit.parents().is_empty());
//! assert_eq!(commit.message(), b"Imported snapshot\n");
//! assert_eq!(commit.encode(), payload.as_bytes());
//!
//! // Graph records are readable even when construction fields are absent.
//! assert!(commit.author()?.is_none());
//! assert!(commit.to_fields().is_err());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`CommitPayload`] offers borrowed access to graph records and headers; [`Commit`] owns its
//! bytes. [`IdentityRef`] separates identity text from date interpretation. To create a new commit,
//! supply [`CommitFields`] with [`Signature`] values to [`Commit::new`], then store it with
//! [`crate::LooseObjects::write_commit`]. Construction does not resolve parents or the tree.
//!
//! # Preserve imported data and diagnose errors
//!
//! Parsing preserves accepted bytes and the original ID, including unknown headers, non-UTF-8 text,
//! and unusual date spelling. [`Commit::validate`] applies construction rules without changing
//! bytes; [`Commit::to_fields`] requests editable fields and can fail on missing people or invalid
//! dates. Rebuilding those fields emits canonical spelling and can change identity even after
//! validation. Signatures embedded in headers are opaque; parsing does not verify them
//! cryptographically.
//!
//! [`CommitError`] reports unreadable graph records, invalid construction fields, or mixed object
//! formats. Report stored-data errors with the object ID; correct newly supplied fields before
//! writing. Use bounded [`crate::Objects::read`] before parsing untrusted bytes. Parsing allocates
//! in proportion to the payload and does not validate the referenced graph.

#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "parses untrusted repository or network input (#103)"
)]
mod builder;
pub use builder::{CommitBuilder, SignError};
pub(crate) mod date;
mod identity;
mod payload;
mod signature;
pub use identity::{IdentityDate, IdentityRef};
pub use payload::{CommitHeaderRef, CommitPayload};

use crate::ObjectId;

/// An owned SHA-1 or SHA-256 commit describing a tree, ordered parents, people, and a message.
///
/// [`Self::parse`] retains the original payload as well as decoded graph records. [`Self::encode`]
/// and [`Self::id`] therefore preserve every accepted byte, including hexadecimal case, date
/// spelling, negative-zero offsets, unknown headers, and message bytes. No UTF-8 conversion is
/// performed on names, email addresses, header values, or messages. Fields are immutable after
/// construction.
///
/// [`Self::new`] validates caller-supplied fields and emits canonical framing. [`Self::validate`]
/// checks the same field rules on a parsed object without modifying it. Reconstructing parsed
/// fields with `new` can change identity even when validation succeeds: representation details such
/// as date spelling belong to the original payload, not the decoded fields.
///
/// Reading requires a leading tree record followed by contiguous parent records, with exact
/// format-width hexadecimal IDs and LF terminators. Later physical author/committer records are
/// interpreted independently; the last occurrence wins, and continuations do not extend people.
/// Missing people, malformed dates, opaque legacy lines, and absent message separators remain
/// readable. A trailing parent prefix shorter than a complete format-width record is opaque
/// metadata, matching Git traversal. Later tree/parent records do not replace graph records. Use
/// [`Self::author`] and [`Self::committer`] for explicit absence and interpretation errors, or
/// [`Self::to_fields`] to request editable construction fields with both people and dates.
///
/// This is not full `git fsck` validation. References (including zero and duplicate parent IDs) are
/// not resolved, messages are unrestricted, and extra headers are opaque even when named `gpgsig`
/// or `mergetag`. No signature verification, history traversal, refs, or storage discovery occurs.
/// Memory grows with the payload and decoded fields; bound untrusted input before parsing, or use
/// [`crate::LooseObjects::read_commit`] with a payload limit.
///
/// ```
/// use girt::{Commit, CommitFields, Signature, Tree};
///
/// let person = Signature {
///     name: b"A. Writer".to_vec(),
///     email: b"writer@example.com".to_vec(),
///     seconds: 1_700_000_000,
///     offset_minutes: -420,
/// };
/// let commit = Commit::new(CommitFields {
///     tree: Tree::new(girt::ObjectFormat::Sha1, vec![])?.id(),
///     parents: vec![],
///     author: person.clone(),
///     committer: person,
///     extra_headers: vec![],
///     message: b"Initial snapshot\n".to_vec(),
/// })?;
///
/// let parsed = Commit::parse(girt::ObjectFormat::Sha1, commit.as_bytes())?;
/// assert_eq!(parsed.to_fields()?.message, b"Initial snapshot\n");
/// assert_eq!(parsed.id(), commit.id());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Commit {
    tree: ObjectId,
    parents: Vec<ObjectId>,
    payload: Vec<u8>,
    /// Offset of the blank line ending the headers, or the payload length if there is none.
    header_end: usize,
}

impl Commit {
    /// Starts canonical construction with the author as the default committer.
    pub fn builder(tree: ObjectId, author: Signature, message: impl AsRef<[u8]>) -> CommitBuilder {
        CommitBuilder::new(tree, author, message)
    }

    /// Returns the first matching header, preserving continuation framing in its value.
    /// Names are byte-exact and case-sensitive. Use `unfolded_value()` to remove framing spaces.
    pub fn header(&self, name: impl AsRef<[u8]>) -> Option<CommitHeaderRef<'_>> {
        CommitPayload::from_bytes(&self.payload)
            .headers()
            .find(|header| header.name == name.as_ref())
    }

    /// Returns the first nonblank message paragraph, joining its lines with spaces like Git `%s`.
    /// Trailing ASCII whitespace on each line is removed. Leading whitespace and non-UTF-8 bytes
    /// remain unchanged; whitespace-only lines delimit paragraphs. No encoding conversion occurs.
    pub fn subject(&self) -> Vec<u8> {
        let lines = self.message().split(|&byte| byte == b'\n');
        let mut subject = Vec::new();
        for line in lines
            .map(<[u8]>::trim_ascii_end)
            .skip_while(|line| line.is_empty())
        {
            if line.is_empty() {
                break;
            }
            if !subject.is_empty() {
                subject.push(b' ');
            }
            subject.extend_from_slice(line);
        }
        subject
    }

    /// Validates owned fields and encodes a new commit with lowercase IDs and decimal seconds.
    ///
    /// Parent and extra-header order is preserved. Zero offset encodes as `+0000`. Every newline
    /// in an extra-header value receives one continuation space. Messages are copied unchanged;
    /// neither a final newline nor an encoding header is added.
    ///
    /// # Errors
    ///
    /// Returns the field errors described by [`Self::validate`]. No filesystem operations occur.
    /// Mixed tree/parent formats return [`CommitError::ObjectFormat`].
    ///
    /// ```
    /// use girt::{Commit, CommitFields, ObjectFormat, Signature, Tree};
    ///
    /// let person = Signature {
    ///     name: b"A. Writer".to_vec(),
    ///     email: b"a@example.com".to_vec(),
    ///     seconds: 1_700_000_000,
    ///     offset_minutes: 0,
    /// };
    /// let commit = Commit::new(CommitFields {
    ///     tree: Tree::new(ObjectFormat::Sha1, vec![])?.id(),
    ///     parents: vec![],
    ///     author: person.clone(),
    ///     committer: person,
    ///     extra_headers: vec![],
    ///     message: b"Initial snapshot\n".to_vec(),
    /// })?;
    ///
    /// assert!(commit.parents().is_empty());
    /// assert_eq!(commit.message(), b"Initial snapshot\n");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(fields: CommitFields) -> Result<Self, CommitError> {
        fields.validate()?;
        let mut payload = format!("tree {}\n", fields.tree).into_bytes();
        for parent in &fields.parents {
            payload.extend_from_slice(format!("parent {parent}\n").as_bytes());
        }
        fields.author.encode(b"author", &mut payload);
        fields.committer.encode(b"committer", &mut payload);
        for header in &fields.extra_headers {
            payload.extend_from_slice(&header.name);
            payload.push(b' ');
            for (index, line) in header.value.split(|&byte| byte == b'\n').enumerate() {
                if index != 0 {
                    payload.extend_from_slice(b"\n ");
                }
                payload.extend_from_slice(line);
            }
            payload.push(b'\n');
        }
        payload.push(b'\n');
        payload.extend_from_slice(&fields.message);
        Ok(Self {
            tree: fields.tree,
            parents: fields.parents,
            header_end: header_end(&payload),
            payload,
        })
    }

    /// Decodes graph records and retains the exact payload without requiring valid metadata.
    ///
    /// [`Self::author`], [`Self::committer`] and [`Self::to_fields`] interpret metadata separately.
    /// Canonical construction and date spelling are not prerequisites for graph traversal.
    ///
    /// # Errors
    ///
    /// Returns [`CommitError`] for a missing or unterminated leading tree/parent record, invalid
    /// or foreign-format IDs, or a payload ending immediately after those graph records.
    ///
    /// ```
    /// use girt::{Commit, CommitFields, ObjectFormat, Signature, Tree};
    ///
    /// let person = Signature {
    ///     name: b"A. Writer".to_vec(),
    ///     email: b"a@example.com".to_vec(),
    ///     seconds: 1_700_000_000,
    ///     offset_minutes: 0,
    /// };
    /// let commit = Commit::new(CommitFields {
    ///     tree: Tree::new(ObjectFormat::Sha1, vec![])?.id(),
    ///     parents: vec![],
    ///     author: person.clone(),
    ///     committer: person,
    ///     extra_headers: vec![],
    ///     message: b"Initial snapshot\n".to_vec(),
    /// })?;
    ///
    /// let parsed = Commit::parse(ObjectFormat::Sha1, commit.as_bytes())?;
    /// assert_eq!(parsed.encode(), commit.encode());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn parse(format: crate::ObjectFormat, payload: &[u8]) -> Result<Self, CommitError> {
        let (tree, parents) = Self::parse_graph(format, payload)?;
        Ok(Self {
            tree,
            parents,
            header_end: header_end(payload),
            payload: payload.to_vec(),
        })
    }

    /// Checks and decodes graph records without copying the payload retained by a storage reader.
    pub(crate) fn parse_graph(
        format: crate::ObjectFormat,
        payload: &[u8],
    ) -> Result<(ObjectId, Vec<ObjectId>), CommitError> {
        if let Some(graph) = fixed_width_graph(format, payload) {
            return Ok(graph);
        }
        // Git graph traversal consumes the leading tree and contiguous parent records only.
        let mut lines = payload.split_inclusive(|&byte| byte == b'\n').peekable();
        let first = lines.next().ok_or(CommitError::RequiredHeader)?;
        let tree = parse_id(format, required_line(first.strip_suffix(b"\n"), b"tree ")?)?;
        let mut parents = Vec::new();
        // A short trailing parent-like fragment is metadata, not an incomplete graph edge.
        let mut remaining = payload.len() - first.len();
        while let Some(line) = lines.next_if(|line| {
            remaining >= format.digest_len() * 2 + 8 && line.starts_with(b"parent ")
        }) {
            remaining -= line.len();
            parents.push(parse_id(
                format,
                required_line(line.strip_suffix(b"\n"), b"parent ")?,
            )?);
        }
        if lines.peek().is_none() {
            return Err(CommitError::RequiredHeader);
        }
        Ok((tree, parents))
    }

    /// The format of the tree and parent references.
    pub fn object_format(&self) -> crate::ObjectFormat {
        self.tree.format()
    }

    /// Root tree identity from the first physical header line.
    pub fn tree(&self) -> ObjectId {
        self.tree
    }

    /// Ordered parents from complete contiguous records immediately following the tree.
    /// A short trailing parent-like fragment is not a graph edge.
    pub fn parents(&self) -> &[ObjectId] {
        &self.parents
    }

    /// Interprets the last physical author header, independently of its date.
    ///
    /// Returns `None` for an absent header. A malformed identity returns an error; date
    /// interpretation is available separately through [`IdentityRef::date`].
    ///
    /// # Errors
    ///
    /// Returns [`CommitError::InvalidSignature`] for missing identity delimiters.
    pub fn author(&self) -> Result<Option<IdentityRef<'_>>, CommitError> {
        self.person(b"author ")
    }

    /// Interprets the last physical committer header, independently of its date.
    ///
    /// # Errors
    ///
    /// Returns [`CommitError::InvalidSignature`] for missing identity delimiters.
    pub fn committer(&self) -> Result<Option<IdentityRef<'_>>, CommitError> {
        self.person(b"committer ")
    }

    fn person(&self, prefix: &[u8]) -> Result<Option<IdentityRef<'_>>, CommitError> {
        self.header_bytes()
            .split(|&b| b == b'\n')
            .filter_map(|line| line.strip_prefix(prefix))
            .next_back()
            .map(IdentityRef::parse)
            .transpose()
    }

    fn header_bytes(&self) -> &[u8] {
        self.payload.get(..self.header_end).unwrap_or_default()
    }

    /// Borrows message bytes after the first empty line, or an empty slice if absent.
    pub fn message(&self) -> &[u8] {
        self.payload.get(self.header_end + 2..).unwrap_or_default()
    }

    /// Builds editable construction fields from the imported object.
    ///
    /// Graph access and identity inspection do not require this conversion. Repeated known
    /// headers use the decoded selection policy; reconstruction can change the object identity.
    ///
    /// # Errors
    ///
    /// Requires both people and interpretable dates. Opaque legacy header framing which cannot
    /// be represented by [`CommitHeader`] returns [`CommitError::InvalidHeader`].
    ///
    /// ```
    /// use girt::{Commit, CommitFields, ObjectFormat, Signature, Tree};
    ///
    /// let person = Signature {
    ///     name: b"A. Writer".to_vec(),
    ///     email: b"a@example.com".to_vec(),
    ///     seconds: 1_700_000_000,
    ///     offset_minutes: 0,
    /// };
    /// let commit = Commit::new(CommitFields {
    ///     tree: Tree::new(ObjectFormat::Sha1, vec![])?.id(),
    ///     parents: vec![],
    ///     author: person.clone(),
    ///     committer: person,
    ///     extra_headers: vec![],
    ///     message: b"Initial snapshot\n".to_vec(),
    /// })?;
    ///
    /// let mut fields = commit.to_fields()?;
    /// fields.message = b"Reworded snapshot\n".to_vec();
    /// let reworded = Commit::new(fields)?;
    ///
    /// assert_eq!(reworded.tree(), commit.tree());
    /// assert_ne!(reworded.id(), commit.id());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn to_fields(&self) -> Result<CommitFields, CommitError> {
        let author = self
            .author()?
            .ok_or(CommitError::RequiredHeader)?
            .signature()?;
        let committer = self
            .committer()?
            .ok_or(CommitError::RequiredHeader)?
            .signature()?;
        let mut extra_headers: Vec<CommitHeader> = Vec::new();
        let mut continue_extra = false;
        for line in self.header_bytes().split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            if let Some(value) = line.strip_prefix(b" ") {
                if let Some(header) = extra_headers.last_mut().filter(|_| continue_extra) {
                    header.value.push(b'\n');
                    header.value.extend_from_slice(value);
                }
                continue;
            }
            let (name, value) =
                crate::bytes::split_once(line, b' ').ok_or(CommitError::InvalidHeader)?;
            if matches!(name, b"tree" | b"parent" | b"author" | b"committer") {
                continue_extra = false;
                continue;
            }
            continue_extra = true;
            extra_headers.push(CommitHeader {
                name: name.to_vec(),
                value: value.to_vec(),
            });
        }
        Ok(CommitFields {
            tree: self.tree,
            parents: self.parents.clone(),
            author,
            committer,
            extra_headers,
            message: self.message().to_vec(),
        })
    }

    /// Checks construction rules without repairing or discarding the original payload.
    ///
    /// # Errors
    ///
    /// Rejects empty names/emails, NUL, CR, LF, `<` or `>` in either identity component, and
    /// leading/trailing ASCII whitespace. Seconds may span the full `i64` range; offset minutes
    /// must be in `-1439..=1439`. Extra-header names must be nonempty printable ASCII without
    /// spaces and cannot be `tree`, `parent`, `author`, or `committer`; values cannot contain
    /// NUL or CR. No email syntax, message encoding, reference existence, or signature validity
    /// is checked.
    ///
    /// ```
    /// use girt::{Commit, CommitError, ObjectFormat, Tree};
    /// let tree = Tree::new(ObjectFormat::Sha1, vec![])?;
    /// let bytes = format!("tree {}\n\nImported snapshot\n", tree.id());
    /// let parsed = Commit::parse(ObjectFormat::Sha1, bytes.as_bytes())?;
    /// assert!(matches!(
    ///     parsed.validate(),
    ///     Err(CommitError::RequiredHeader)
    /// ));
    /// assert_eq!(parsed.tree(), tree.id());
    /// assert_eq!(parsed.encode(), bytes.as_bytes()); // Failure does not rewrite or discard data.
    ///
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn validate(&self) -> Result<(), CommitError> {
        self.to_fields()?.validate()
    }

    /// Borrows the exact payload, excluding the object header and compression.
    pub fn as_bytes(&self) -> &[u8] {
        &self.payload
    }

    /// Copies the exact payload into an owned buffer, without normalization or validation.
    pub fn encode(&self) -> Vec<u8> {
        self.payload.clone()
    }

    /// Hashes the canonical commit object header and exact retained payload without copying it.
    pub fn id(&self) -> ObjectId {
        self.object_format()
            .hash_object(crate::ObjectKind::Commit, &self.payload)
    }
}

/// Decoded commit content, editable before passing ownership to [`Commit::new`].
///
/// This representation does not retain lexical details such as uppercase IDs or negative-zero
/// offsets. Use the original [`Commit`] to preserve an existing object's bytes and identity.
///
/// Choose fields for an intentional edit or a newly constructed snapshot. Changing fields creates
/// another object; callers must separately store it and decide which references to move. Parent
/// order and actor choice remain caller decisions.
///
/// ```
/// use girt::{Commit, CommitFields, CommitHeader, ObjectFormat, Signature, Tree};
///
/// let person = Signature::parse(b"A <a@example.com> 60 +0000")?;
/// let fields = CommitFields {
///     tree: Tree::new(ObjectFormat::Sha1, vec![])?.id(),
///     parents: vec![],
///     author: person.clone(),
///     committer: person,
///     extra_headers: vec![CommitHeader {
///         name: b"x-review".to_vec(),
///         value: b"first\ncontinued".to_vec(),
///     }],
///     message: b"Snapshot\n".to_vec(),
/// };
///
/// let original = Commit::new(fields.clone())?;
/// let mut edited = fields;
/// edited.message = b"Reworded\n".to_vec();
/// let replacement = Commit::new(edited)?;
///
/// assert_eq!(replacement.tree(), original.tree());
/// assert_ne!(replacement.id(), original.id());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitFields {
    /// Referenced root tree; existence and type are not checked.
    pub tree: ObjectId,

    /// Parent commit IDs in their original order; empty for a root commit.
    pub parents: Vec<ObjectId>,

    /// Person and time responsible for the original change.
    pub author: Signature,

    /// Person and time responsible for recording this commit.
    pub committer: Signature,

    /// Opaque additional headers in order, including repeated names and multiline values.
    pub extra_headers: Vec<CommitHeader>,

    /// Arbitrary bytes after the header/message separator, including NUL and non-UTF-8 bytes.
    pub message: Vec<u8>,
}

impl CommitFields {
    fn validate(&self) -> Result<(), CommitError> {
        for parent in &self.parents {
            parent.require_format(self.tree.format())?;
        }
        self.author.validate()?;
        self.committer.validate()?;
        for header in &self.extra_headers {
            validate_header_name(&header.name)?;
            if header.value.contains(&0) || header.value.contains(&b'\r') {
                return Err(CommitError::InvalidHeader);
            }
        }
        Ok(())
    }
}

/// A Git author, committer, or tagger identity and date, independent of text encoding.
///
/// This is identity metadata, not a cryptographic signature. Fields are unchecked until used by
/// [`Commit::new`] or [`crate::Tag::new`]; see [`Commit::validate`] for construction rules.
///
/// Use owned identities when constructing a commit or tag. Prefer [`IdentityRef`] for inspecting
/// imported text without copying or requiring a usable date. A parsed signature can still violate
/// construction rules; it is metadata about an actor, not proof of authorship.
///
/// ```
/// use girt::{Commit, CommitError, CommitFields, ObjectFormat, ObjectKind, Signature};
///
/// let author = Signature {
///     name: b"A. Writer".to_vec(),
///     email: b"a@example.com".to_vec(),
///     seconds: 1_700_000_000,
///     offset_minutes: 60,
/// };
/// let mut committer = author.clone();
/// committer.seconds += 120; // A later recording time need not change the original author.
/// let commit = Commit::new(CommitFields {
///     tree: ObjectFormat::Sha1.hash_object(ObjectKind::Tree, b""),
///     parents: vec![],
///     author: author.clone(),
///     committer,
///     extra_headers: vec![],
///     message: b"Import\n".to_vec(),
/// })?;
///
/// assert_eq!(
///     commit.author()?.map(|identity| identity.name),
///     Some(author.name.as_slice())
/// );
///
/// let recorded = commit
///     .committer()?
///     .ok_or(CommitError::RequiredHeader)?
///     .signature()?;
/// assert_eq!(recorded.seconds, author.seconds + 120);
/// # Ok::<(), girt::CommitError>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Signature {
    /// Person's name bytes, excluding framing whitespace before the opening email delimiter.
    /// Parsed names may contain a closing angle bracket; construction rejects angle brackets.
    pub name: Vec<u8>,

    /// Email bytes between the first opening and following closing angle brackets.
    /// Parsed email may contain another opening bracket; construction rejects angle brackets.
    pub email: Vec<u8>,

    /// Signed seconds since the Unix epoch, including dates before it, independent of the offset.
    pub seconds: i64,

    /// Signed minutes east of UTC. Parsing maps both `+0000` and `-0000` to zero.
    pub offset_minutes: i16,
}

impl Signature {
    /// Copies identity bytes and interprets a numeric date through [`IdentityRef::date`].
    ///
    /// The first `<` and following `>` delimit email bytes. ASCII whitespace immediately before
    /// `<` is framing; leading name whitespace and embedded angle brackets remain inspectable.
    /// ASCII whitespace between `>` and seconds is skipped. The original representation belongs
    /// to the caller; use [`CommitPayload`] to retain it independently of interpretation success.
    /// Parsing does not enforce the stricter identity rules of [`Commit::new`].
    ///
    /// # Errors
    ///
    /// Returns identity delimiter errors or date interpretation errors from [`IdentityRef`].
    /// No fallback date is invented. Use [`IdentityRef::parse`] to inspect name/email when the date
    /// is absent or malformed.
    ///
    /// ```
    /// use girt::{CommitError, Signature};
    /// assert_eq!(Signature::parse(b"A <a@example.com> -1 +0000")?.seconds, -1);
    /// assert!(matches!(
    ///     Signature::parse(b"A <a@example.com> unknown"),
    ///     Err(CommitError::InvalidDate)
    /// ));
    /// # Ok::<(), girt::CommitError>(())
    /// ```
    pub fn parse(bytes: &[u8]) -> Result<Self, CommitError> {
        IdentityRef::parse(bytes)?.signature()
    }

    pub(crate) fn validate(&self) -> Result<(), CommitError> {
        for component in [&self.name, &self.email] {
            if component.is_empty()
                || component
                    .iter()
                    .any(|byte| matches!(byte, 0 | b'\r' | b'\n' | b'<' | b'>'))
                || component.first().is_some_and(u8::is_ascii_whitespace)
                || component.last().is_some_and(u8::is_ascii_whitespace)
            {
                return Err(CommitError::InvalidSignature);
            }
        }
        if !(-1439..=1439).contains(&self.offset_minutes) {
            return Err(CommitError::InvalidDate);
        }
        Ok(())
    }

    pub(crate) fn encode(&self, key: &[u8], output: &mut Vec<u8>) {
        output.extend_from_slice(key);
        output.push(b' ');
        output.extend_from_slice(&self.name);
        output.extend_from_slice(b" <");
        output.extend_from_slice(&self.email);
        let offset = self.offset_minutes.abs(); // Validated before encoding; cannot be i16::MIN.
        let sign = if self.offset_minutes < 0 { '-' } else { '+' };
        let date = format!(
            "> {} {sign}{:02}{:02}\n",
            self.seconds,
            offset / 60,
            offset % 60
        );
        output.extend_from_slice(date.as_bytes());
    }
}

/// An opaque extra commit header, including an optional multiline value.
///
/// Use extra headers for metadata that is not one of the required graph or identity records.
/// Multiline values are unfolded bytes; construction adds continuation framing. A header named
/// `gpgsig` is opaque data and is not verified by girt.
///
/// ```
/// use girt::{CommitHeader, CommitPayload};
/// let payload = CommitPayload::parse(b"x-review first\n continued\n\nbody")?;
/// let header = payload.headers().next().ok_or("header absent")?;
/// let editable = CommitHeader {
///     name: header.name.to_vec(),
///     value: header.unfolded_value(),
/// };
/// assert_eq!(editable.value, b"first\ncontinued");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitHeader {
    /// Nonempty printable ASCII key without spaces; required commit keys are reserved.
    pub name: Vec<u8>,

    /// Value bytes with exactly one framing space removed from each continuation line.
    /// Embedded LF denotes continuation; an empty final line is represented by a trailing LF.
    /// Additional spaces are content and remain unchanged. Construction rejects NUL and CR.
    pub value: Vec<u8>,
}

/// A commit lies outside the supported grammar or fails construction validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum CommitError {
    /// A parent identity differs from the commit tree's format.
    /// Use the same format for the tree and every parent.
    #[error(transparent)]
    ObjectFormat(#[from] crate::ObjectFormatError),
    /// The blank line separating headers from message is missing.
    /// Strict [`CommitPayload::parse`] requires the header/message blank line. Retain the bytes
    /// through [`CommitPayload::from_bytes`] when inspecting a legacy payload without one.
    #[error("missing commit header/message separator")]
    MissingSeparator,
    /// A required graph record or requested construction identity is absent or misplaced.
    /// Supply required graph records or construction identities; graph inspection may still be
    /// possible without author fields.
    #[error("missing or misplaced required commit header")]
    RequiredHeader,
    /// A tree or parent identity does not have the selected hexadecimal format.
    /// Check the repository format and full-width hexadecimal graph IDs.
    #[error("invalid or unsupported commit object identity")]
    InvalidObjectId,
    /// Identity framing is unreadable or name/email fails construction rules.
    /// Correct newly supplied identity components; inspect imported names through [`IdentityRef`]
    /// without rewriting them.
    #[error("invalid commit identity")]
    InvalidSignature,
    /// A date is unreadable or outside the supported seconds/offset range.
    /// Supply a representable date or retain its raw bytes through [`IdentityRef`]; do not invent a
    /// fallback timestamp.
    #[error("invalid or unsupported commit date")]
    InvalidDate,
    /// An extra header has invalid framing, a reserved key, or a disallowed value.
    /// Correct reserved names or forbidden framing bytes before constructing the replacement
    /// object.
    #[error("invalid or misplaced extra commit header")]
    InvalidHeader,
}

/// Decodes graph records that all have the canonical fixed width, without scanning for line ends.
///
/// Returns `None` for anything else, including every malformed payload, so the general parser
/// decides those cases. Whenever it returns a graph, the general parser returns the same one.
fn fixed_width_graph(
    format: crate::ObjectFormat,
    payload: &[u8],
) -> Option<(ObjectId, Vec<ObjectId>)> {
    let width = format.digest_len() * 2;
    let record = |rest: &[u8], prefix: &[u8]| {
        let id = rest.strip_prefix(prefix)?;
        if id.get(width) != Some(&b'\n') {
            return None;
        }
        parse_id(format, id.get(..width)?).ok()
    };
    let tree = record(payload, b"tree ")?;
    let mut rest = payload.get(b"tree ".len() + width + 1..)?;
    let mut parents = Vec::new();
    while rest.len() >= width + 8 && rest.starts_with(b"parent ") {
        parents.push(record(rest, b"parent ")?);
        rest = rest.get(b"parent ".len() + width + 1..)?;
    }
    (!rest.is_empty()).then_some((tree, parents))
}

fn required_line<'a>(line: Option<&'a [u8]>, prefix: &[u8]) -> Result<&'a [u8], CommitError> {
    line.and_then(|line| line.strip_prefix(prefix))
        .ok_or(CommitError::RequiredHeader)
}

/// Offset of the first `\n\n`, which ends the headers, or `payload.len()` if there is none.
fn header_end(payload: &[u8]) -> usize {
    let mut start = 0;
    while let Some(newline) = payload
        .get(start..)
        .and_then(|rest| rest.iter().position(|&byte| byte == b'\n'))
    {
        let at = start + newline;
        if payload.get(at + 1) == Some(&b'\n') {
            return at;
        }
        start = at + 1;
    }
    payload.len()
}

fn parse_id(format: crate::ObjectFormat, value: &[u8]) -> Result<ObjectId, CommitError> {
    if value.len() != format.digest_len() * 2 {
        return Err(CommitError::InvalidObjectId);
    }
    std::str::from_utf8(value)
        .ok()
        .and_then(|value| value.parse().ok())
        .ok_or(CommitError::InvalidObjectId)
}

fn validate_header_name(name: &[u8]) -> Result<(), CommitError> {
    if name.is_empty()
        || !name.iter().all(|byte| (b'!'..=b'~').contains(byte))
        || matches!(name, b"tree" | b"parent" | b"author" | b"committer")
    {
        return Err(CommitError::InvalidHeader);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    const PERSON: &str = "A <a@example.com> 1700000000 +0530";

    fn payload(author: &str, extra: &[u8], message: &[u8]) -> Vec<u8> {
        [
            format!("tree {TREE}\nauthor {author}\ncommitter {PERSON}\n").as_bytes(),
            extra,
            b"\n",
            message,
        ]
        .concat()
    }

    fn fields() -> CommitFields {
        Commit::parse(
            crate::ObjectFormat::Sha1,
            &payload(PERSON, b"", b"Initial\n"),
        )
        .unwrap()
        .to_fields()
        .unwrap()
        .clone()
    }

    #[test]
    fn constructs_root_with_literal_payload_and_identity() {
        let commit = Commit::new(fields()).unwrap();
        assert_eq!(commit.encode(), payload(PERSON, b"", b"Initial\n"));
        assert_eq!(commit.to_fields().unwrap().parents, []);
        assert_eq!(commit.validate(), Ok(()));
        assert_eq!(commit.to_fields().unwrap().author.offset_minutes, 330);
        assert_eq!(
            commit.id().to_string(),
            "454b0eab56d2228f210a70360ab4d915f87b79c9"
        );
    }

    #[test]
    fn preserves_ordered_merge_parents_including_duplicates() {
        let mut fields = fields();
        fields.parents = vec![
            ObjectId::Sha1([2; 20]),
            ObjectId::Sha1([1; 20]),
            ObjectId::Sha1([2; 20]),
        ];
        let commit = Commit::new(fields.clone()).unwrap();
        let expected = format!(
            "tree {TREE}\nparent {}\nparent {}\nparent {}\nauthor {PERSON}\ncommitter {PERSON}\n\nInitial\n",
            "02".repeat(20),
            "01".repeat(20),
            "02".repeat(20)
        );
        assert_eq!(commit.as_bytes(), expected.as_bytes());
        assert_eq!(
            Commit::parse(crate::ObjectFormat::Sha1, commit.as_bytes())
                .unwrap()
                .to_fields()
                .unwrap(),
            fields
        );
    }

    #[rstest]
    #[case::message(
        b"Fix\n\nauthor B <b@example.com> 1 +0000\n",
        b"Fix\n\nauthor B <b@example.com> 1 +0000\n"
    )]
    #[case::empty_message(b"", b"")]
    #[case::blank_first_line(b"\n\nbody\n", b"\n\nbody\n")]
    fn splits_headers_at_the_first_blank_line(#[case] message: &[u8], #[case] expected: &[u8]) {
        let commit =
            Commit::parse(crate::ObjectFormat::Sha1, &payload(PERSON, b"", message)).unwrap();
        assert_eq!(commit.message(), expected);
        assert_eq!(commit.author().unwrap().unwrap().email, b"a@example.com");
    }

    #[rstest]
    #[case::root(format!("tree {TREE}\nauthor {PERSON}\n"), Ok(0))]
    #[case::merge(format!("tree {TREE}\nparent {TREE}\nparent {TREE}\nauthor {PERSON}\n"), Ok(2))]
    #[case::uppercase(format!("tree {}\nparent {TREE}\nx\n", TREE.to_uppercase()), Ok(1))]
    #[case::short_parent_fragment(format!("tree {TREE}\nparent 4b82\n"), Ok(0))]
    #[case::graph_only(format!("tree {TREE}\nparent {TREE}\n"), Err(CommitError::RequiredHeader))]
    #[case::long_parent(
        format!("tree {TREE}\nparent {TREE}0\nauthor {PERSON}\n"),
        Err(CommitError::InvalidObjectId)
    )]
    #[case::crlf_tree(format!("tree {TREE}\r\nauthor {PERSON}\n"), Err(CommitError::InvalidObjectId))]
    fn decodes_graph_records_in_fast_and_general_paths(
        #[case] payload: String,
        #[case] expected: Result<usize, CommitError>,
    ) {
        let result = Commit::parse_graph(crate::ObjectFormat::Sha1, payload.as_bytes());
        assert_eq!(
            result.map(|(tree, parents)| {
                assert_eq!(tree.to_string(), TREE);
                assert!(parents.iter().all(|parent| parent.to_string() == TREE));
                parents.len()
            }),
            expected
        );
    }

    #[test]
    fn treats_a_payload_without_a_blank_line_as_all_headers() {
        let input = format!("tree {TREE}\nauthor {PERSON}\ncommitter {PERSON}\n");
        let commit = Commit::parse(crate::ObjectFormat::Sha1, input.as_bytes()).unwrap();
        assert_eq!(commit.message(), b"");
        assert!(commit.committer().unwrap().is_some());
    }

    #[rstest]
    #[case::empty(b"")]
    #[case::no_final_newline(b"message")]
    #[case::binary(b"\xff\0\r\n\nauthor fake\n")]
    fn preserves_message_bytes(#[case] message: &[u8]) {
        let input = payload(PERSON, b"", message);
        let commit = Commit::parse(crate::ObjectFormat::Sha1, &input).unwrap();
        assert_eq!(commit.to_fields().unwrap().message, message);
        assert_eq!(commit.encode(), input);
        assert_eq!(
            Commit::new(commit.to_fields().unwrap()).unwrap().encode(),
            input
        );
    }

    #[test]
    fn preserves_unknown_repeated_and_multiline_headers() {
        let extra = b"encoding ISO-8859-1\nx-other \xff\ngpgsig first\n \n  indented\n last\n \nx-other again\n";
        let input = payload(PERSON, extra, b"body");
        let commit = Commit::parse(crate::ObjectFormat::Sha1, &input).unwrap();
        assert_eq!(
            commit.to_fields().unwrap().extra_headers,
            vec![
                CommitHeader {
                    name: b"encoding".to_vec(),
                    value: b"ISO-8859-1".to_vec()
                },
                CommitHeader {
                    name: b"x-other".to_vec(),
                    value: b"\xff".to_vec()
                },
                CommitHeader {
                    name: b"gpgsig".to_vec(),
                    value: b"first\n\n indented\nlast\n".to_vec()
                },
                CommitHeader {
                    name: b"x-other".to_vec(),
                    value: b"again".to_vec()
                },
            ]
        );
        assert_eq!(commit.encode(), input);
        assert_eq!(
            Commit::new(commit.to_fields().unwrap()).unwrap().encode(),
            input
        );
    }

    #[test]
    fn retains_lexical_details_until_explicit_reconstruction() {
        let input = format!(
            "tree {}\nauthor A <a@example.com> +00042 -0000\ncommitter {PERSON}\n\n",
            TREE.to_uppercase()
        );
        let parsed = Commit::parse(crate::ObjectFormat::Sha1, input.as_bytes()).unwrap();
        assert_eq!(parsed.to_fields().unwrap().author.seconds, 42);
        assert_eq!(parsed.to_fields().unwrap().author.offset_minutes, 0);
        assert_eq!(parsed.validate(), Ok(()));
        assert_eq!(parsed.as_bytes(), input.as_bytes());
        assert_ne!(
            Commit::new(parsed.to_fields().unwrap()).unwrap().id(),
            parsed.id()
        );
    }

    #[rstest]
    #[case::empty_name(" <a@example.com> 1 +0000", CommitError::InvalidSignature)]
    #[case::empty_email("A <> 1 +0000", CommitError::InvalidSignature)]
    #[case::nul("A\0 <a@example.com> 1 +0000", CommitError::InvalidSignature)]
    #[case::cr("A\rB <a@example.com> 1 +0000", CommitError::InvalidSignature)]
    #[case::leading_space(" A <a@example.com> 1 +0000", CommitError::InvalidSignature)]
    fn preserves_readable_fields_that_fail_validation(
        #[case] author: &str,
        #[case] error: CommitError,
    ) {
        let input = payload(author, b"", b"");
        let parsed = Commit::parse(crate::ObjectFormat::Sha1, &input).unwrap();
        assert_eq!(parsed.validate(), Err(error));
        assert_eq!(Commit::new(parsed.to_fields().unwrap()), Err(error));
        assert_eq!(parsed.encode(), input);
    }

    #[rstest]
    #[case::negative_offset("A <a@example.com> 0 -1200", 0, -720)]
    #[case::max_seconds("A <a@example.com> 9223372036854775807 +2359", i64::MAX, 1439)]
    #[case::min_seconds("A <a@example.com> -9223372036854775808 -2359", i64::MIN, -1439)]
    fn parses_date_boundaries(#[case] author: &str, #[case] seconds: i64, #[case] offset: i16) {
        let parsed = Commit::parse(crate::ObjectFormat::Sha1, &payload(author, b"", b"")).unwrap();
        assert_eq!(parsed.to_fields().unwrap().author.seconds, seconds);
        assert_eq!(parsed.to_fields().unwrap().author.offset_minutes, offset);
        assert_eq!(
            Commit::new(parsed.to_fields().unwrap())
                .unwrap()
                .to_fields()
                .unwrap(),
            parsed.to_fields().unwrap()
        );
    }

    #[rstest]
    #[case::no_space(b"A<a> 1 +0000", b"A", b"a")]
    #[case::overlap(b"A <B <a> 1 +0000", b"A", b"B <a")]
    #[case::closing(b"A > B <a> 1 +0000", b"A > B", b"a")]
    #[case::whitespace(b" A \t<a>\t1 +0000", b" A", b"a")]
    fn interprets_identity_delimiters(
        #[case] bytes: &[u8],
        #[case] name: &[u8],
        #[case] email: &[u8],
    ) {
        let parsed = Signature::parse(bytes).unwrap();
        assert_eq!(parsed.name, name);
        assert_eq!(parsed.email, email);
        assert_eq!(parsed.seconds, 1);
    }

    #[rstest]
    #[case::overflow("A <a> 9223372036854775808 +0000")]
    #[case::underflow("A <a> -9223372036854775809 +0000")]
    #[case::empty_seconds("A <a>  +0000")]
    #[case::nonnumeric("A <a> now +0000")]
    #[case::no_offset("A <a> 1")]
    #[case::no_sign("A <a> 1 0000")]
    #[case::zone_letters("A <a> 1 +ab00")]
    fn rejects_unreadable_dates(#[case] author: &str) {
        assert_eq!(
            Commit::parse(crate::ObjectFormat::Sha1, &payload(author, b"", b""))
                .unwrap()
                .to_fields(),
            Err(CommitError::InvalidDate)
        );
    }

    #[rstest]
    #[case::no_email("A 1 +0000")]
    #[case::no_closing_bracket("A <a 1 +0000")]
    fn rejects_unreadable_identities(#[case] author: &str) {
        assert_eq!(
            Commit::parse(crate::ObjectFormat::Sha1, &payload(author, b"", b""))
                .unwrap()
                .to_fields(),
            Err(CommitError::InvalidSignature)
        );
    }

    #[rstest]
    #[case::empty(b"")]
    #[case::space(b"a b")]
    #[case::newline(b"a\nb")]
    #[case::non_ascii(b"\xff")]
    #[case::nul(b"a\0")]
    #[case::tree(b"tree")]
    #[case::parent(b"parent")]
    #[case::author(b"author")]
    #[case::committer(b"committer")]
    fn rejects_new_invalid_header_names(#[case] name: &[u8]) {
        let mut fields = fields();
        fields.extra_headers.push(CommitHeader {
            name: name.to_vec(),
            value: b"value".to_vec(),
        });
        assert_eq!(Commit::new(fields), Err(CommitError::InvalidHeader));
    }

    #[rstest]
    #[case::nul(b"opaque\0value")]
    #[case::cr(b"opaque\rvalue")]
    fn retains_header_values_rejected_by_construction(#[case] value: &[u8]) {
        let extra = [b"x ".as_slice(), value, b"\n"].concat();
        let input = payload(PERSON, &extra, b"");
        let parsed = Commit::parse(crate::ObjectFormat::Sha1, &input).unwrap();
        assert_eq!(parsed.encode(), input);
        assert_eq!(parsed.validate(), Err(CommitError::InvalidHeader));
    }

    #[rstest]
    #[case::empty(b"")]
    #[case::newline(b"A\nB")]
    #[case::angle(b"A<B")]
    #[case::closing_angle(b"A>B")]
    fn rejects_new_identity_components(#[case] component: &[u8]) {
        let mut author_fields = fields();
        author_fields.author.name = component.to_vec();
        let mut committer_fields = fields();
        committer_fields.committer.email = component.to_vec();
        assert_eq!(
            Commit::new(author_fields),
            Err(CommitError::InvalidSignature)
        );
        assert_eq!(
            Commit::new(committer_fields),
            Err(CommitError::InvalidSignature)
        );
    }

    #[rstest]
    #[case::positive(1440)]
    #[case::negative(-1440)]
    #[case::minimum(i16::MIN)]
    fn rejects_new_offset_out_of_range(#[case] offset: i16) {
        let mut fields = fields();
        fields.author.offset_minutes = offset;
        assert_eq!(Commit::new(fields), Err(CommitError::InvalidDate));
    }

    #[rstest]
    #[case::missing_separator(b"tree abc", CommitError::RequiredHeader)]
    #[case::missing_headers(b"\n\n", CommitError::RequiredHeader)]
    #[case::short_id(b"tree abcd\n\n", CommitError::InvalidObjectId)]
    #[case::sha256(
        b"tree aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\n",
        CommitError::InvalidObjectId
    )]
    #[case::nonhex(
        b"tree gggggggggggggggggggggggggggggggggggggggg\n\n",
        CommitError::InvalidObjectId
    )]
    #[case::bad_parent(
        b"tree aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nparent gggggggggggggggggggggggggggggggggggggggg\n\n",
        CommitError::InvalidObjectId
    )]
    #[case::reordered(
        b"author A <a> 1 +0000\ntree aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\n",
        CommitError::RequiredHeader
    )]
    fn rejects_incomplete_or_unsupported_headers(#[case] input: &[u8], #[case] error: CommitError) {
        assert_eq!(Commit::parse(crate::ObjectFormat::Sha1, input), Err(error));
    }

    #[rstest]
    #[case::orphan_continuation(b" continued\n")]
    #[case::missing_space(b"x-value\n")]
    #[case::tab_continuation(b"\tcontinued\n")]
    #[case::repeated_tree(b"tree aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")]
    #[case::misplaced_parent(b"parent aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")]
    #[case::repeated_author(b"author A <a> 1 +0000\n")]
    #[case::repeated_committer(b"committer A <a> 1 +0000\n")]
    fn retains_legacy_extra_headers(#[case] extra: &[u8]) {
        let input = payload(PERSON, extra, b"");
        let parsed = Commit::parse(crate::ObjectFormat::Sha1, &input).unwrap();
        assert_eq!(parsed.encode(), input);
        assert_eq!(parsed.parents(), []);
    }
}

#[cfg(test)]
mod format_boundary_tests {
    use super::*;

    #[rstest::rstest]
    #[case::tree(ObjectId::Sha256([1; 32]), ObjectId::Sha1([1; 20]))]
    #[case::parent(ObjectId::Sha1([1; 20]), ObjectId::Sha256([1; 32]))]
    fn rejects_sha256_fields(#[case] tree: ObjectId, #[case] parent: ObjectId) {
        let payload = format!(
            "tree {}\nauthor A <a> 0 +0000\ncommitter C <c> 0 +0000\n\n",
            ObjectId::Sha1([1; 20])
        );
        let mut fields = Commit::parse(crate::ObjectFormat::Sha1, payload.as_bytes())
            .unwrap()
            .to_fields()
            .unwrap()
            .clone();
        fields.tree = tree;
        fields.parents = vec![parent];
        assert!(matches!(
            Commit::new(fields),
            Err(CommitError::ObjectFormat(_))
        ));
    }
}

#[cfg(test)]
mod dual_format_tests {
    use rstest::rstest;

    use super::*;
    use crate::ObjectFormat;

    #[rstest]
    #[case::sha1(ObjectFormat::Sha1, ObjectFormat::Sha256)]
    #[case::sha256(ObjectFormat::Sha256, ObjectFormat::Sha1)]
    fn parsing_rejects_foreign_parent(#[case] format: ObjectFormat, #[case] foreign: ObjectFormat) {
        let bytes = format!(
            "tree {}\nparent {}\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\n\n",
            ObjectId::null(format),
            ObjectId::null(foreign)
        );
        assert_eq!(
            Commit::parse(format, bytes.as_bytes()),
            Err(CommitError::InvalidObjectId)
        );
    }

    #[rstest]
    #[case::sha1(ObjectFormat::Sha1)]
    #[case::sha256(ObjectFormat::Sha256)]
    fn retains_short_parent_fragment_after_complete_parents(#[case] format: ObjectFormat) {
        let parent = ObjectId::null(format);
        let fragment = "0".repeat(format.digest_len() * 2 - 1);
        let bytes = format!("tree {parent}\nparent {parent}\nparent {fragment}\n");
        let parsed = Commit::parse(format, bytes.as_bytes()).unwrap();
        assert_eq!(parsed.parents(), &[parent]);
        assert_eq!(parsed.as_bytes(), bytes.as_bytes());
    }

    #[test]
    fn sha256_nonhex_tree_is_not_an_identity() {
        let bytes = format!(
            "tree {}\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\n\n",
            "z".repeat(64)
        );
        assert_eq!(
            Commit::parse(ObjectFormat::Sha256, bytes.as_bytes()),
            Err(CommitError::InvalidObjectId)
        );
    }
}
