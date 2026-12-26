# Apply patches in memory

Use `girt::apply` when an application owns file contents and needs to apply a unified diff without
opening a working tree. Parse the complete patch, select a file edit, and pass its preimage bytes:

```rust
use girt::apply::Patch;

let patch = Patch::parse(b"--- a/name\n+++ b/name\n@@ -1 +1 @@\n-old\n+new\n")?;
let applied = patch.files()[0].apply(b"old\n")?;
assert_eq!(applied.content, b"new\n");
# Ok::<(), girt::apply::Error>(())
```

`Applied` owns the complete postimage and reports each applied hunk's patch line and zero-based
preimage/postimage positions. A failure returns no partial content. The caller decides whether and
how to publish the bytes; this API reads and writes no objects, index entries or working files.

Paths remain bytes, including the original `a/` and `b/` prefixes. Quoted Git paths are decoded and
traditional tab-separated timestamps are removed. `/dev/null` becomes an absent side. Callers must
check source existence, destination absence and destination-specific path safety themselves. A
successful content application does not authorize opening a path from an untrusted patch.

`Patch::parse_with` and `FilePatch::apply_with` accept `Limits` to bound input bytes, file count,
hunk/content-line counts, postimage bytes and the search for moved hunks. The default byte bounds
are 16 MiB, with at most 100,000 content-line allocations. Parsing and matching at declared
positions take work proportional to input and output size. Searching reads at most
`max_search_bytes` of each file, 256 MiB by default. File edits remain in input order and duplicate
paths are retained for the caller to interpret.

## Supported scope

The API applies unified text replacements, insertions and deletions. It preserves CR, non-UTF-8
bytes and missing final newlines. Context and removed lines must match exactly.

When lines were added or removed above a hunk, girt searches for the hunk's old lines as `git apply`
does. The match nearest the declared postimage line wins, and the later of two equally near matches
is chosen. Compare `HunkResult::new_start` with the patch to warn about moved hunks. Set
`Limits::max_search_bytes` to zero to accept declared positions only. These rules stop a moved hunk
from landing in the wrong place:

- A hunk that starts at old line 1 must match at the start of the file.
- A hunk without trailing context must match at the end of the file.
- Hunks stay in patch order. When a nearer match lies before an earlier hunk, Git applies the hunk
  there; girt refuses the patch.
- A hunk marked `\ No newline at end of file` must match at the end of the file. Git can apply one
  elsewhere, which joins its last line to the next.
- A hunk with no context or removed lines never moves. Git's default appends such lines to the file.

A hunk that matches at its declared position is applied there even without trailing context, as with
Git's `--unidiff-zero`. By default, Git looks for such a hunk only at the end of the file.

Git `diff --git` and `index` lines provide framing and metadata. Text object IDs are syntax-checked
without asserting preimage identity; declared modes are checked during tree application, and binary
object IDs are checked against content. File paths come from `---` and `+++`. Combined diffs and
submodule modes return explicit unsupported errors. Git mode changes, new/deleted files and
rename/copy metadata (including declared similarity) are retained and applied. Matching with reduced
context, whitespace options and recount remain tracked in
[issue 874](https://github.com/joshka/girt/issues/874).

The parser requires a standalone patch: mail headers, prose and signatures must be removed first.
Empty context lines require their leading space, and missing-newline markers require the English
`\ No newline at end of file` spelling. A missing-final-newline marker always requires EOF.

## Apply to a stored tree

`Patch::apply_tree(&objects, base)` reads affected directories and blobs and returns an owned
`AppliedTree`. It strips one path component by default (`a/` and `b/`), checks and applies declared
file modes, preserves existing modes otherwise and uses regular-file mode for additions without a
mode and prunes emptied parent directories after deletions. Unrelated subtrees retain their IDs,
including stored empty directories. Git's index cannot retain empty directories, so an index round
trip can normalize those entries away.

Inspect `result.tree()` and `result.files()` before calling
`result.install_objects(&repository.loose_objects())`. Installation writes generated immutable
objects in dependency order; it changes no refs, index or working files. On storage failure, some
additive objects may remain. Publishing the resulting root also requires retaining the unchanged
objects from the source store; installing generated objects into another repository does not copy
that dependency closure.

`apply_tree_with` accepts `TreeOptions` for component stripping and a directory prefix, and
`TreeLimits` for directory reads, entries, path bytes, depth and aggregate generated bytes. It also
takes a cancellation flag. Duplicate destinations, repeated non-copy sources, differing names
without rename/copy metadata, existing addition destinations, missing sources, directory
replacements and traversal through leaves are refused. Rename cycles read original preimages; copies
retain their source. All paths remain repository-relative bytes; these checks do not authorize
filesystem publication.

Tree application refuses `.git` path components in any ASCII case. Filesystem-specific aliases still
require the publication destination's checks. Sources are read before path edits; replacing a
directory emptied by other edits in the same patch is currently refused, although Git can apply that
transition. The path-byte budget counts old and new mapped sides separately, even when equal, plus
every newly visited directory path.

## Binary patches

Git `GIT binary patch` records are decoded from base85 and zlib into literal bytes or pack-delta
instructions. `FilePatch::binary_kind()` identifies the forward encoding; a second block is retained
and its encoding can be inspected with `reverse_binary_kind()`, and `Patch::reversed` selects it for
application. Both records count against `Limits::max_binary_bytes`, an aggregate inflated-payload
bound across the whole patch. The existing output bound separately caps a reconstructed delta
result.

Binary application requires full same-format `index` identities and checks the supplied preimage and
computed postimage hashes. A new or deleted side uses Git's null identity. Tree application also
checks that the patch's hash format agrees with storage. Malformed base85, zlib framing and size
declarations fail during parsing; delta instructions and result identity are checked when applying
against a preimage. Binary diff summaries without encoded content remain unsupported.

To generate an encoded patch, pass `patch::Options::default().with_binary_patch(true)` to
`Objects::write_patch_with`. Binary files then use full object IDs and forward/reverse
`GIT binary patch` blocks, while ordinary text hunks retain their existing rendering. The default
still prints binary summary lines. `patch::Limits::binary_delta_work` bounds matching across both
blocks; zero selects literals. Exhaustion falls back to a literal block without losing content.
Compressed bytes and delta choices may differ from Git, but both tools reconstruct the same blob
identities. The writer streams output and can retain a partial patch after I/O failure or
cancellation; discard it before retrying.

The extended parser currently expects default `a/` and `b/` prefixes for rename/copy metadata;
non-default and omitted prefixes can be refused before path mapping. Dissimilarity headers from
Git's break-rewrite output are explicitly unsupported. Binary blocks require their terminating blank
line, including the final block.

## Reverse a patch

Call `patch.reversed()?` before applying to content or a stored tree to exchange the old and new
sides. Reversal consumes the parsed patch and moves its payloads without copying them. It exchanges
paths, modes, hunk coordinates and additions/removals, retaining file order and diagnostic patch
lines. Binary reversal requires the patch's second block and verifies the exchanged object IDs.

Copies follow Git's reverse-copy behavior: the exchanged destination must be absent, and the
exchanged source is retained. Reversing a copy therefore usually fails while the original source
still exists. This operation does not automatically remove the copied file. Tree application still
refuses directory-to-file transitions, including when reversing a supported file-to-directory
transition.

## Apply to the index without a working tree

Use `patch.apply_index(&objects, &index)` to compute an index-only change, corresponding to cached
patch application. Successful computation also provides a check without writing anything. The
returned `AppliedIndex` contains a complete draft, root tree and per-file/hunk results. Reverse the
patch first when applying in the other direction; `TreeOptions` supplies component stripping and a
directory prefix in the explicit `apply_index_with` form.

For publication, hold `repository.edit_index(...)`, compute against `edit.index()`, install
generated objects with `applied.install_objects(...)`, then call
`edit.replace_index(applied.into_index())` and `edit.commit()`. The existing guard owns index
locking and snapshot checks. A computation failure changes no objects or stored index; installation
can leave additive objects if a later step fails. Working files and references are never written by
this workflow.

The initial index form requires an expanded, stage-zero index with no intent-to-add placeholders. It
refuses these unsupported states even on unrelated paths; resolve conflicts, expand sparse
directories or complete placeholder entries first. Unaffected gitlinks are retained but cannot be
patched. Unaffected entries retain flags and cached stat data; touched entries get fresh metadata,
including cleared skip-worktree and assume-valid flags, as with Git cached application. Resolved
split indexes produce standalone drafts. Index extension invalidation follows the existing
`Index::replace_entries` policy.

`IndexLimits` bounds the input/draft index and the shared tree planner. All index entries and paths
are visited, and all generated directories count against the tree budget; only affected blob
contents are read. The default 16 MiB aggregate path budget can be reached before the independent
one-million-entry index limit; raise it explicitly for large repositories. Existing tree-application
restrictions also apply. Publishing in another object store requires retaining the unchanged source
objects, just as for a computed tree.

## Prepare working-file edits

On Linux and macOS, `patch.prepare_worktree(&repository, &mut filters)` computes edits against the
actual affected regular files, including dirty or untracked sources. Supply the repository's filter
pipeline with an explicit command policy. Preimages are converted to stored form before matching;
postimages are converted to working form before the plan returns. The optional index supplies staged
context for `text=auto` and is never changed. Attributes use the supplied pipeline's view
throughout.

Inspect `plan.files()` for final bytes, hunk locations and conversion warnings. `plan.verify()`
reopens the root and ancestors without following links and checks original identities and content
again. Dropping the plan writes nothing. All hunk and filter processing completes before publication
can begin. Authorized filter commands can have external effects of their own.

Paths use the existing component-stripping and directory-prefix options. Preparation checks the
volume name policy, metadata aliases, nested-repository markers and projected nested bare-repository
markers. Existing symlink leaves, symlink ancestors, special files and directory/file transitions
are refused; missing parent directories are planned without creating them. The initial form handles
regular-file text/binary, mode changes, additions/deletions, renames and copies. Guarded
working-file operations return an unsupported-platform error elsewhere.

`WorktreeLimits` bounds mapped paths, planned prefixes, directories, directory inspections and
aggregate payloads. Both original and converted bytes count. Filter conversions also have their
pipeline's driver bounds and deterministic builtin expansion; output budgets are checked after
conversion, rather than acting as a process-wide allocation quota. Cancellation is checked between
entries and I/O chunks; individual syscalls and conversions cannot be interrupted.

`core.fileMode=false` is an explicit refusal until an index/file-mode policy is supplied. Executable
mode follows the owner execute bit, matching checkout and status.

The caller must exclude other working-tree writers, root/ancestor renames and repository metadata or
mount replacement throughout use. Snapshot checks detect observed changes, but do not exclude a
writer racing a final check; hardlink/mount attacks and ABA replacements remain outside the
contract.

## Publish working-file edits

Call `plan.publish()` only while holding the caller-owned exclusion described above. Publication
preflights every original snapshot and admits a conservative bound for all publication directory
scans before the first mutation, then rechecks each affected leaf immediately before its mutation.
Missing directories and final regular-file names are created exclusively; paths are reopened through
no-follow directory descriptors. The index, references and object storage remain unchanged.
Regular-file permissions become 0644/0755; ownership, ACLs and other metadata are not preserved.
Empty directories left by deletion are retained.

Preparation is atomic with respect to files: any hunk, path or filter failure produces no edits.
Filesystem publication has an explicit partial-failure contract. It does not promise batch
atomicity, automatic rollback or crash durability when an I/O error, cancellation or snapshot change
interrupts mutation. `WorktreeFailure.report.writes` lists every confirmed removal, directory
creation and leaf creation in execution order. Replacements produce separate removal and creation
entries. A created file is listed before writing starts, with `complete == false` until its bytes
and executable mode are installed. An interrupted leaf remains, possibly empty or partial, for
inspection; it is never silently omitted from the report.

An initial snapshot-preflight failure has an empty report. On a later failure, inspect the listed
paths and actual working tree before recovery or retrying. Do not treat the patch as wholly applied
or wholly unapplied. Optional filter fallbacks and CRLF warnings are available on the prepared file
results before publication. Successful publication performs final identity/content checks of all
installed leaves.

Publication scan admission counts every planned source/destination check, creation and final check,
using original directory sizes plus all planned insertions as an upper bound. A known scan-limit
failure therefore has an empty mutation report. Large patches in wide directories can require a
higher `max_directory_entries`; the limit covers repeated scans rather than only distinct names.
Live checks retain the budget in case an excluded concurrent writer changes the directory sizes.

## Frame a patch as mail

`format_patch::Message::new(&commit, &diffstat, &patch_bytes)` borrows a commit and prepared diff
artifacts; `with_change_summary` supplies mode/rename/copy summary lines. `render` returns complete
format-patch mbox bytes before the caller writes or sends them; `render_with` selects a signature,
subject prefix, optional series position and explicit base ID. Author dates come from the commit.
The library reads no clock, environment or mail configuration.

This formatter supports UTF-8 metadata, including RFC 2047 author names and subjects, and retains
body and patch bytes. Other declared commit encodings, invalid metadata and header injection are
explicit refusals. It does not verify that the supplied summary and patch match the commit or update
references. Use the storage composition below when the commit should supply its own artifacts.
Metadata and total returned mail bytes have independent bounds, and a failure returns no artifact.
The supplied diffstat retains its own rendering limits.

## Generate a stored commit series

`Objects::format_patch(&oldest_first_ids)` reads an explicit linear selection and composes encoded
patches and matching diffstat from the same content comparison. The returned `Series` owns separate
messages; `into_mbox` joins them using Git's stdout separators. Explicitly selected empty commits
are retained. Root commits compare against an empty tree. No objects, references, index or working
files are written.

`format_patch_with` takes `SeriesOptions`, independent `SeriesLimits` and an optional mutable
`DiffAttributes` context reused for every comparison. Numbering can be automatic, always or never. A
`CoverLetter` supplies its own author/date and subject/body; composition adds the author shortlog
and an aggregate baseline-to-final diffstat when a baseline commit exists. Root-starting covers omit
aggregate statistics, matching Git. A base trailer appears once, in the cover when present or
otherwise in the first patch. Signatures and subject prefixes come from the mail options.

The selection must be contiguous and oldest-first, with no merge commits. A distant base requiring
prerequisite patch IDs is explicitly refused; the first patch's direct parent is supported. Revision
selection, mail configuration, file naming and publication remain caller-owned. Metadata is admitted
before retaining each commit, and returned mail plus separators share an aggregate byte bound.
Comparison and message bounds remain independent. Any late failure drops the entire unpublished
series, including messages already computed.

## Split a patch mailbox

`mailbox::split(&bytes)` returns complete message byte vectors, including their Unix `From`
envelopes. Initial spaces, tabs, CR and LF are discarded and CRLF line endings become LF; escaped
`>From` body lines stay escaped. Missing final newlines stay missing. A date-shaped envelope in the
body starts the next message, so senders must escape such body lines before building a mailbox.

`split_with` accepts explicit `Options`, `Limits` and cancellation. `with_keep_cr(true)` retains
CRLF, and `with_allow_bare(true)` also accepts a message without an initial envelope. Such bare
input stays one message even when its body contains envelope-shaped lines. Input bytes, message
count, individual normalized messages and total output each have independent bounds. Errors return
no partial message list and perform no filesystem operations.

This layer does not decode headers, MIME or transfer encodings, remove signatures, or extract a
standalone patch. Maildir traversal, numbered output files and publication stay caller-owned.

## Extract metadata and a patch from mail

Pass a message from `mailbox::split` to `mailinfo::parse`. The returned `Message` contains decoded
UTF-8 author/email/subject/date/Message-ID fields, log-message bytes and patch bytes. No files or
repository state are written. The patch retains its diffstat preamble and trailing signature; it
must still be prepared as a standalone patch before passing it to `apply::Patch`.

`parse_with` takes independent limits and explicit policy. `Subject::Keep` retains subject prefixes
and interior spacing (`-k`); `KeepNonPatch` retains brackets without uppercase `PATCH` (`-b`). The
default removes reply/bracket prefixes and collapses subject whitespace. An optional Message-ID
trailer is charged to the log-byte bound and added only when a patch is found. In-body author,
subject and date fields override outer metadata when a patch is found. Dates remain unfolded text
for the caller to interpret.

Plain and multipart mail supports 7bit, 8bit, binary, base64 and quoted-printable transfer
encodings. RFC 2047 Q/B headers support UTF-8/ASCII and Latin-1 metadata; declared body character
sets support UTF-8/ASCII. Leaf content stays ordered, including HTML and opaque patch attachments.
Logical part boundaries remain separate even if a decoded part has no final LF, without adding
separator bytes between returned artifacts.

MIME traversal has explicit part-count and nesting bounds and uses no recursive call stack. Outer
preambles and epilogues are skipped; nested preambles remain body content, matching Git. A closing
boundary after leaf content contributes an LF, while consecutive enclosing closures do not add more.
EOF without a closing delimiter is tolerated; unclosed nested content retains enclosing
boundary-looking lines as body text. Other character sets, encoded multipart containers and
[`message/rfc822` containers](https://github.com/joshka/girt/issues/791) are explicit refusals.

Scissors recognizes Git's structural cut-line forms, including `-- >8 --`, `-- 8< --`, `-- >% --`
and `-- %< --`. Marker-bearing text that does not qualify stays in the log message.

Input, raw headers, field count, MIME part count/depth, decoded content, log output and patch output
are independently bounded. Any metadata, decoding, cancellation or limit error returns no partial
result. Unknown outer headers still consume the header limits, and output limits include an optional
Message-ID trailer. The parser consults no environment or mail configuration.

## Inspect a stopped mail application

Take a bounded `Repository::operation_state` snapshot, then pass it to `am::State::from_operation`.
The reader recognizes Git's `rebase-apply/applying` marker and validates the positive `next`/`last`
mail range. It borrows the current numbered mail, extracted patch, final commit message and author
script without changing their bytes. An absent `rebase-apply` root returns `None`; apply-backend
rebase metadata is refused.

Extracted artifacts can be absent if preparation was interrupted. A completed range has no current
mail. These observations do not validate agreement between mail, artifacts, HEAD and the index or
constitute permission to resume or remove state. Author scripts remain untrusted opaque bytes and
are never executed. Exclude concurrent operation writers while taking the snapshot. Inspection
writes no files; Git can still continue or abort its operation afterwards.

## Stage the current mail patch

`am::apply_current` takes an unchanged operation snapshot and explicit `ApplyLimits`, then stages
its extracted Git-style patch into working files and the index. A full raw tracked-status scan must
be clean against HEAD; normalized-only cleanliness, gitlinks and unsupported working-file forms are
refused. Untracked obstructions remain untouched. Filters use a fixed attribute view with external
commands refused. Diffstat preambles and signatures are transport framing; a signature-shaped line
inside a counted hunk remains content.

The operation holds the index lock, validates both drafts and rechecks operation metadata before
installing additive objects, publishing working files and publishing the index, in that order. It
never writes HEAD or advances the mail range. After success, Git `am --continue` can create the
commit. No commit hooks or three-way fallback run here.

Exclude operation, HEAD and working-file writers throughout the call. This is not a batch
transaction or crash-durable journal. Preparation failures leave the index and working files
unchanged; additive objects can remain after installation starts. Late failures retain the exact
working-write report in `ApplyFailure`, including partial leaves or completed changes preceding an
index failure. Inspect those files and the retained am metadata before recovery. A failed call does
not authorize Git continuation, and no automatic rollback replaces independent work.

## Prepare a mail commit

`am::State::prepare_commit` constructs an unsigned `Commit` from the exact final-message bytes and
Git's author-script metadata, plus a caller-selected tree, optional parent and explicit committer.
Use a tree from the staged snapshot you intend to publish. The preparation does not check that the
tree or parent exists or agrees with the current index/HEAD; it writes no objects or repository
state and does not advance the mail range.

The author script is parsed as three fixed single-quoted assignments. Git's apostrophe and
exclamation escapes are decoded as literal bytes; no shell, substitutions or additional commands
run. Mail dates, ISO 8601 dates, Git's own date format and Unix seconds are read as `git am` reads
them, including a trailing zone comment such as `(PDT)` and a missing or wrong weekday. The date
must have a numeric offset, `GMT`, `UTC` or `Z`. Other zone names, relative dates, leap seconds and
years outside 1970 to 2099 are refused. `CommitLimits` bounds combined mail metadata and committer
identity bytes before copying. Cancellation returns no proposal.

The caller owns empty-commit policy, signing, hooks, tree/object installation, reference publication
and operation-state advancement. Preparing a commit does not authorize any of those mutations.

## Complete or abort the final mail

Read portable recovery state with `sequencer::State::read_repository`, then prepare
`Action::Continue(commit_id)`, `Skip` or `Abort`. The reader recognizes `Kind::Am`, validates the
numbered mail range and observes the original HEAD through the files or reftable backend. Continue
and skip currently require the final mail. Abort can discard a session after earlier mails were
committed; it requires a matching abort-safety checkpoint and an original destination.

Planning writes nothing. For continue, prepare and install the staged tree/commit with the am APIs;
for skip or abort, explicitly restore the required index and working files. Publish HEAD through an
expected-value reference transaction, using the plan's destination and reflog hint, then call
`Recovery::publish_metadata`. It verifies the repository, destination HEAD, original-HEAD identity
and exact file snapshot before retiring the active mail directory through the existing sequencer
rename-and-cleanup path. `ORIG_HEAD` remains intact. Reftable observation has its own configurable
budget in `sequencer::Limits`.

Exclude operation and reference writers throughout. There is no cross-file crash transaction or
automatic rollback of caller-owned checkout/reference changes. A cleanup failure reports the retired
directory path through `sequencer::Error::Partial`; active Git state is already absent, and retained
mail can be inspected there. Unknown files, symlinks, incompatible operation roots and apply-backend
rebase are refused. Broader options and unborn sessions remain tracked in
[queued-mail recovery](https://github.com/joshka/girt/issues/821).

When another numbered mail remains, use `State::prepare_next_am` with explicit mailinfo bounds and
cancellation. It prepares exactly one next message from the snapshot, retains all numbered mails,
and updates abort-safety to the proposed destination. Persisted subject retention (`-k`/`-b`),
Message-ID, scissors and quiet options are supported. Explicit scissors takes precedence over the
repository's loaded `mailinfo.scissors` configuration. Signoff, three-way/apply flags, quoted-CR
policies and output encodings remain refused, with follow-up work tracked in
[remaining am options](https://github.com/joshka/girt/issues/861). Author, email, date and subject
must all be nonempty; no missing-header or current-time fallback runs. Publish caller-owned
checkout/HEAD changes before metadata, then stage the next patch explicitly. Git can finish with
`am --continue` after staging. The publisher replaces `next` after the derived artifacts; failures
still require rereading the reported partial state.

### Recover final mail on an unborn branch

Use `sequencer::State::prepare_unborn_am` when the stopped operation still has no HEAD commit. It
requires absent original HEAD, an exactly empty abort-safety checkpoint and a symbolic unborn
branch. `UnbornAmRecovery::destination` returns `Some(root_commit)` for continue or `None` for
skip/abort. Prepare the root commit with `am::State::prepare_commit` and no parent, install it, and
conditionally create the branch through a dereferencing HEAD transaction. Skip/abort keep the branch
unborn; restore any caller-owned index/worktree state explicitly before publication.

`UnbornAmRecovery::publish_metadata` checks the captured symbolic branch as well as destination,
original-HEAD absence and exact metadata before the existing retirement path runs. Concurrent branch
creation or retargeting is refused. Queued unborn progression and abort after earlier commits remain
unsupported. The same exclusive-ownership and partial-publication rules apply.
