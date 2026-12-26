# Repository Layouts and Shallow History

`Repository::open` opens one explicit location. `discover` searches physical ancestors, optionally
through an inclusive ceiling. Both are read-only and accept ordinary, bare, separate-Git-directory
and linked-worktree layouts in SHA-1 and SHA-256. Gitfiles and `.git` symlinks retain their checkout
relationship. `open_worktree` additionally verifies common-directory identity, returning
`OpenError::Unrelated` for another repository. A separate nonbare metadata directory can open
without knowing its checkout location: `worktree()` returns `None` and `is_bare()` returns `false`.
Metadata/object operations remain available; checkout/status report an unknown worktree location.
Opening through the checkout or gitfile supplies the relationship without guessing from the current
directory.

`RepositoryLocation::at_git_dir` resolves an already-selected Git directory or gitfile exactly,
without descending into `.git` or searching ancestors. It reads only filesystem structure and
`gitdir:`/`commondir` indirections. Its canonical `git_dir()` and `common_dir()` paths let callers
apply trust policy before `location.open_with_config(&inputs)` reads configuration and repository
metadata. Logical aliases remain available to conditional includes. Location does not validate HEAD,
objects, references or shallow roots, establish trust, or freeze filesystem identity. Opening uses
the stored selection; it never substitutes a nested repository. Ordinary convenience opening retains
its checkout-root behavior.

`location.read_metadata_with_config(&inputs)` returns an immutable `RepositoryMetadata` snapshot of
layout, format and resolved configuration. It shares full opening's HEAD, layout, direct format and
extension validation, including reftable HEAD reads for conditional includes. It checks object and
reference directory markers without reading object contents, the index or shallow roots. Full
opening still validates shallow roots afterward with its existing limit. Metadata loading does not
establish trust or validate every Git runtime setting, and a later full open reads a fresh snapshot.

Discovery recognizes explicit `.git` entries and bare metadata with `HEAD`, `objects` and `refs`, or
linked metadata with `HEAD` and `commondir`. A lone ordinary `HEAD` or `objects` entry and partial
bare metadata allow ancestor search. Recognized malformed candidates still return errors.
Initialization keeps its conservative collision checks before writing.

## Paths and Configuration

Common metadata owns objects, shared refs, configuration and shallow roots. A linked Git directory
owns HEAD, index, private refs and `config.worktree`. Existing refs/index APIs use these paths;
opening a checkout does not redirect shared object storage to its private directory.

Relative `commondir` and linked `gitdir` backlinks resolve against the private Git directory.
Relative forward gitfile targets resolve against the gitfile's containing directory, including a
symlinked gitfile opened through its caller-visible location. Whole layouts with relative links can
move together. Stale absolute backlinks remain observable. `create_orphan_worktree` registers an
empty linked checkout; `repair_worktree` repairs links to an identified checkout, `move_worktree`
moves a checkout with its links, and `prune_worktree` removes a retired registration only after
explicit retirement confirmation. These operations require caller coordination and can retain
partial state after failure.

`create_orphan_worktree_with_options` accepts captured private configuration, a selected index path,
index limits, shared permissions and index/reference file synchronization. It reuses the guarded
index writer, copies private configuration bytes verbatim and preserves existing wrappers' default
policies. The caller supplies effective configuration and transforms private settings before
calling; creation does not read ambient policy or run hooks. Selected synchronization uses full file
flush on macOS and `File::sync_all` elsewhere, without directory-entry or power-loss guarantees.
Non-Unix shared permission modes other than ordinary umask remain unsupported. See
[orphan policy evidence](evidence/r35-orphan-policy.md) for the observed scope and remaining gates.

For a newly published gitfile, `RepositoryLocation::prepare_worktree_repair` captures the exact
registration without opening repository storage or configuration. Keep the source gitfile, publish
it with a no-clobber hard link, then call `WorktreeRepair::repair(destination)`. Repair preserves
the captured forward and back links' absolute or relative forms independently; it does not enable
repository extensions. Captured links and canonical anchors are rechecked under the administration
lock. Unix additionally checks device/inode identity; other platforms check file kind, paths and
bytes. Caller exclusion of noncooperating administrators remains required. Failures retain recovery
metadata and report completed link replacements.

Gitfile, backlink and `commondir` path readers remove a terminal run of CR/LF bytes and preserve
interior CR/LF and literal spaces. Empty paths and NUL bytes are rejected. A path component ending
in CR/LF must have a following separator to distinguish it from the metadata terminator. Prepared
repair supports these existing paths; creation retains its separate path restrictions.

Without `extensions.worktreeConfig`, linked layouts ignore shared `core.bare` and `core.worktree`.
With it, direct common settings followed by direct private settings determine the checkout.
Includes, inherited sources and runtime config overrides affect the resolved configuration, not this
layout bootstrap. In particular, a `core.worktree` in an included private file does not override a
direct common value for checkout selection. Relative `core.worktree` resolves against the private
Git directory. These distinctions follow independent `git rev-parse` observations. Format bootstrap
continues to use only direct common configuration; `extensions.relativeWorktrees` is recognized.

Existing paths are canonicalized through the filesystem, preserving native case/normalization
identity. Missing or inaccessible checkout paths remain absolute OS spellings and may contain `..`.
Unix metadata paths preserve bytes; non-Unix metadata paths require UTF-8. Rust filesystem paths
retain native Windows prefixes; no Git subprocess receives those canonical paths. Native UNC shares,
WSL path interchange and additional alias contexts remain unverified. There is no lexical Unicode
normalization, case folding, environment expansion or drive remapping.

The opener reads no ambient `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY`,
`GIT_SHALLOW_FILE`, discovery ceilings or ownership policy. Callers choose paths and supply config
inputs explicitly. External object storage and transport environment inputs use separate explicit
APIs. Applications that need repository-path environment behavior must resolve it before opening a
repository.

## Registered Worktrees

`Repository::worktrees(max_entries, cancel)` returns linked registrations in OS filename order,
excluding the main repository. Each `Worktree` retains its private `git_dir`, a backlink checkout
path when readable, and `Available`, `Missing`, `Inaccessible` or `Invalid` state. Inaccessible
entries retain an OS error; invalid entries retain their metadata error. One damaged entry does not
hide other entries. Registration symlinks are invalid, rather than followed outside the registry.

Opening a private Git directory remains possible when its checkout is missing or inaccessible. That
lets later reference administration inspect private HEAD without confusing checkout availability
with common repository validity. Opening through a checkout verifies its backlink; opening private
metadata does not require a live checkout. A malformed common directory still fails. Inventory state
describes the registered backlink, while an opened handle's `worktree()` reflects configuration
overrides. Neither is authority to prune or mutate a registration.

The entry budget is checked before collecting another registration. Cancellation is checked between
entries and inspections; individual filesystem reads cannot be interrupted. The operation acquires
no locks and can observe concurrent registration changes. Re-enumerate after repair/moves and
coordinate externally before acting on a result. Paths and object IDs are absent from the optional
`repository.worktrees` and `repository.shallow` tracing spans.

## Shallow Snapshots

Opening captures a sorted, deduplicated `ShallowRoots` set from the common `shallow` file. The IDs
carry the repository format. Empty/absent files mean no boundaries. LF, CRLF and an unterminated
last record are accepted. Each record uses the leading 40 (SHA-1) or 64 (SHA-256) hexadecimal
digits; remaining bytes are ignored, as observed with Git 2.55.0. The repository format selects the
width. Blank records and short or non-hexadecimal prefixes fail with a one-based line number.
Standalone object IDs and commit parent records still require exact widths.

Declarations do not prove object existence or kind. Missing IDs and null declarations are retained,
as Git permits, but walking one still fails if its object is missing. A blob boundary fails with
`HistoryError::NotCommit`; corrupt or malformed commits retain storage/parse causes. Duplicates have
no additional graph effect.

`Repository::objects` inherits the handle's fixed shallow set. `walk`, `is_ancestor` and
`merge_bases` read and parse each visited boundary commit, then stop its parent edges, even if those
parents exist locally. Unrelated missing ancestors remain errors. Raw object bytes and
`Commit::parents()` remain unchanged. History resource limits apply to the graph actually followed;
existing history calls are synchronous and do not take a cancellation token.

`refresh_shallow(max_bytes, cancel)` replaces only that repository handle's boundaries after a
successful read. Failure leaves its prior set unchanged. Existing object readers retain their
original boundaries. After Git deepening, refresh or reopen the repository and create a fresh object
reader to discover new packs too. A single descriptor reads either side of Git's atomic shallow-file
replacement. There is no atomic snapshot across shallow metadata, packs, refs and loose files;
exclude concurrent depth changes while constructing a mutually consistent view. In-place writers
must also be excluded. Missing objects caused by races remain structured read errors.

Default opening bounds shallow metadata at 16 MiB. Explicit reads/refreshes accept a byte budget and
cooperative cancellation, checking between 8-KiB reads and records. Configuration has its existing
budgets; HEAD, gitfile and commondir bootstrap reads retain the trusted-path allocation contract.
Canonicalization is not an ownership/security check, and opening never executes Git.

## Transport Boundary

Reading shallow stores does not enable shallow transport. `KnownHistory` and push preparation reject
shallow snapshots; fetch workflow preparation and received-pack installation reject shallow
destinations. Installation also checks the live shallow marker, including a marker created after
opening. Callers must exclude concurrent depth changes for the whole operation. Empty live markers
are conservatively refused at the destination guard. Low-level advertised shallow-server responses
remain unsupported, and clone does not request depth/deepening.

## Open with resource budgets

Use `OpenOptions::default().with_limits(OpenLimits::default()).open(path, &cancel)` for
caller-controlled opening. It reads repository-local configuration, as `Repository::open` does,
without ambient Git variables or global/system sources. `OpenLimits` separately bounds aggregate
layout/HEAD/backlink bytes, shallow metadata, configuration resolution and reftable stacks. Repeated
metadata observations consume the aggregate budget again.

Cancellation is cooperative between metadata chunks and bounded phases. Filesystem calls and a
bounded parse can finish before the next check. The caller must exclude hostile path/file-type
replacement. Failures return no handle and write nothing. Existing simple openers keep their trusted
metadata behavior. This primitive does not yet bound fetch publication or admit linked worktrees in
controlled fetch preparation; that integration is tracked in
[#896](https://github.com/joshka/girt/issues/896).
