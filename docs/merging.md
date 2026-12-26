# Merge content and tree entries

## Byte Content

Use `girt::merge::content` when a caller already has a common ancestor and the two replacement
payloads. It needs no repository or working tree. A clean result contains accepted bytes; an
unresolved result retains each conflicting base, ours and theirs payload independently of marker
text. This lets a sequencer or a jj adapter keep conflicts in its own representation.

```rust
use girt::merge::{content, MarkerOptions};

let result = content(b"one\ntwo\nthree\n", b"ONE\ntwo\nthree\n", b"one\ntwo\nTHREE\n")?;
assert!(result.is_clean());
assert_eq!(result.render(&MarkerOptions::default()), b"ONE\ntwo\nTHREE\n");
# Ok::<(), girt::merge::Error>(())
```

Use `content_with` to choose binary detection, favoring, comparison bounds and cancellation. Bounds
apply independently to each base-to-side comparison. Favoring ours or theirs selects only
conflicting regions; independent edits from both sides still survive. Union keeps common boundary
lines once and puts our conflicting lines before theirs. It inserts an LF between unterminated
payloads when needed. Union uses Git's default merge-style boundary refinement independently of
marker presentation; it does not reproduce `git merge-file --diff3 --union` concatenation.

`ContentMerge::hunks` exposes exact unresolved region bytes. `render` chooses merge, diff3 or zdiff3
markers, labels and width through `MarkerOptions`. Diff3 includes the complete base region, and
zdiff3 moves common side boundary lines outside its markers. The merge style marks only the lines
where the two sides differ, so one region can become several conflicts. Like Git, it keeps conflicts
together when the lines between them are three or fewer, or have no ASCII letter or digit. Marker
rendering adds an LF before a marker following an unterminated payload; it never changes retained
input bytes. Labels are emitted verbatim and should be validated when they come from untrusted
input.

Automatic binary detection recognizes NUL anywhere in the three inputs. An unresolved binary result
retains all three complete payloads and renders ours without markers. Choosing ours or theirs can
resolve it explicitly; union leaves it unresolved. Forced text permits NUL bytes in line comparison.

Content computation does not read attributes or configuration or publish index entries, working
files or commits. When a line occurs more than once, girt can match a different occurrence than Git
and so place a conflict differently. Check the
[compatibility evidence](compatibility.md#content-merging) before depending on exact marker
placement. The [API reference](https://docs.rs/girt/latest/girt/merge/) defines the byte and failure
contracts.

## Whitespace Comparison

`ContentOptions::with_whitespace` selects exact comparison, ignoring changes in whitespace amount,
ignoring all horizontal ASCII whitespace, ignoring trailing whitespace, or ignoring CR at line ends.
Comparison keys retain line and final-LF distinctions. Accepted output uses original bytes; key
normalization never rewrites a resolved payload. Binary detection still examines raw inputs.

If one side has no comparison edits, Git selects the entire other payload; when both comparisons
have no edits, it selects theirs. Otherwise unchanged context comes from ours, with substantive
replacement bytes from either side. This can discard whitespace-only changes when a whole side
compares unchanged. Favoring remains restricted to unresolved overlapping regions.

Non-exact policies reserve four work units per raw input byte before diff work, and keys use at most
two extra bytes per line. The same input/line/trace bounds and cancellation apply. Existing
repeated-line placement and internal conflict-refinement limitations remain; whitespace options do
not imply complete Git content-merge parity.

## Tree Entries

`Objects::merge_tree_entries` combines three tree snapshots by matching byte paths. It needs only an
object reader. The result owns a candidate root tree, generated blob payloads and subtree objects,
and structured conflicts. Computation writes no objects. Install the generated blobs with
`LooseObjects::write_blob` and the generated trees in their returned child-before-parent order with
`LooseObjects::write_tree` before using the candidate root identity elsewhere.

Check `TreeMerge::is_clean` before treating the candidate as resolved. At unresolved paths it keeps
our original entry, or their entry when ours was deleted. `TreeConflict` retains all original
entries and optional content hunks, so callers can choose another representation. Its
`index_entries` method creates stages 1–3 for leaf conflicts without publishing an index. It refuses
directory conflicts: those require explicit expansion and path selection first.

Directories merge recursively. Regular-file payloads and executable modes merge independently;
add/add files compare against empty content. Modify/delete, incompatible types, different symbolic
link targets and different submodule commits remain conflicts. Submodule repositories are never
opened. Default depth and entry bounds limit traversal; `merge_tree_entries_with` also accepts
content bounds and cancellation. Unchanged subtree identities are reused without validating their
descendants.

This is a path-based primitive. It does not infer renames, build virtual merge bases, select merge
drivers or create commits. Callers requiring Git rename behavior must reconcile renamed paths before
using it. The later commit/sequencer layer can reuse the same structured results while owning
history and publication policy.

## Attributes and Drivers

Look up the `merge` attribute for the path through `attributes::Attributes` or a repository's
`attributes::Lookup`, then pass that state to `merge::Driver::from_attribute`. A set attribute
selects text, an unset attribute selects binary, and a string names text, binary, union or a custom
driver. Unspecified attributes select automatic detection. `Driver::configured` also applies
`merge.default` from an explicit configuration snapshot when the attribute is unspecified.

`Driver::merge` runs built-in content computation. Text and union still detect binary input; union
does not turn binary conflicts into text. A custom driver returns `CustomRequired` with its name.
Match `Driver::Custom` to invoke your own callback or command, using caller-owned process, resource
and trust policy. Return `ContentMerge::resolved` for accepted output or `ContentMerge::conflicted`
to preserve original whole-input sides. No configured shell command is run implicitly. A named
attribute alone does not establish that a custom driver is configured. To match Git's fallback for
an undefined name, check the explicit configuration snapshot for `merge.<name>.driver` and select
`Driver::Text` when it is absent. `Driver::from_attribute` deliberately retains the name because it
has no configuration snapshot.

`MarkerOptions::from_config` interprets `merge.conflictStyle` from the supplied snapshot. Values are
case-sensitive: merge, diff3 and zdiff3 are accepted; implicit, empty and unknown values return a
typed error. Missing configuration selects merge.

Implement `TreeDriver` to route each regular-file content merge through an explicit attribute or
configuration snapshot. Pass it to `Objects::merge_trees_with_driver` or
`Objects::merge_commits_with_driver`. The callback receives the destination path after rename
alignment, original content bytes, content options and cancellation flag. The same mutable driver
serves recursive virtual bases and the final commit merge. Callback failures retain their source and
path in `TreeError::Driver`; callback process execution and side effects remain caller-owned.

## Renamed Paths

`Objects::merge_trees` infers base-to-side renames, aligns the paths and invokes the same content
and mode computation. `merge_trees_with` selects similarity/candidate policy and inference limits. A
rename on one side carries the other side's source modification to its destination. A source renamed
to two destinations or renamed on one side and deleted on the other remains a structured conflict.
`TreeConflict::rename_source` retains the original path; `stage_paths` records distinct
base/ours/theirs index paths when necessary.

When one side moves every file out of a directory, a file the other side adds directly in it follows
to the directory that received most of them. The result reports a directory-rename conflict at the
new path, leaving the caller to confirm that placement. Existing content and its original side
remain available. Git's conservative default also reports this case as a conflict. A file added in a
new directory below the old one stays where it was added, as in Git. Splitting a directory without
additions from the other side needs no decision and merges like any other renames.

The operation refuses destination collisions, additions to a directory whose files went to several
places equally, moving a directory into one that the other side split, incomplete candidate search
and stored empty subdirectories. It never substitutes a plain addition/deletion approximation for
those layouts. Normalized trees remain in memory with the other generated objects and must be
installed before publishing the candidate root. The path-based `merge_tree_entries` primitive
remains available to consumers that already own path alignment and want to preserve stored empty
subdirectories.

## Commit Tips and Virtual Bases

`Objects::merge_commits` finds every best common ancestor before merging the two tip trees. Multiple
bases are recursively merged in object-ID order through the same in-memory tree engine. Generated
base blobs are available to later content comparison and rename scoring without being installed. The
result identifies the original parents, best common ancestors and selected or synthesized base tree.

An unresolved virtual base returns `CommitError::ConflictedBase` with the structured intermediate
result. It does not select one provisional side as the ancestor. Final conflicts, by contrast,
remain an ordinary `CommitMerge::result` for the caller to resolve. Unrelated histories are rejected
by default; `CommitOptions::allow_unrelated_histories` explicitly chooses an empty base. Composition
has depth, base-set, virtual-merge and ancestry-query limits in addition to each operation's history
and tree bounds.

To create a merge commit, require a clean result, install all generated blobs and trees, then use
`Commit::builder(result.result.tree.id(), author, message).parents(result.parents)`. Set an explicit
committer on the builder when it differs from the author. `LooseObjects::write_commit` stores the
new object; updating a reference is a separate caller-owned transaction. The
[`Objects::merge_commits` example](https://github.com/joshka/girt/issues/545) describes this
boundary; the operation's Rustdoc contains a runnable object-installation and ordered-parent
example.

## Publish Conflict Files and Stages

`TreeMerge::prepare_checkout` derives an immutable `MergeCheckout` plan without writing objects or
files. It renders content conflicts into marker blobs and builds an index that retains the original
conflict entries in stages 1–3. Markers never replace those original stage IDs. Binary and
structural conflicts keep provisional working content. Directory conflicts and stored empty
subdirectories are refused. Explicit preparation limits bound traversal, index validation and
conservative marker output size before rendering.

`Repository::checkout_merge` installs generated objects, then uses the guarded checkout engine to
validate a clean baseline, write working files and publish the staged index under one index lock.
Supply the tree currently represented by the index, or `None` for an empty/absent index. A dirty,
staged or conflicted starting index is refused. Untracked obstructions, metadata paths and foreign
index locks are preserved. No temporary stage-zero index represents conflict resolution. HEAD and
references remain unchanged.

`checkout_merge` writes stored bytes. In a repository that converts files, with `text` or `eol`
attributes, `core.autocrlf`, `ident` or a filter such as Git LFS, use
`Repository::checkout_merge_with_filters`, which converts merged and conflicted files as `git merge`
does. Load its target filters from the merged tree, after installing the plan's objects, so that
attribute changes made by the merge apply. Merging still compares stored bytes; `merge.renormalize`
is tracked in [issue 647](https://github.com/joshka/girt/issues/647).

The existing checkout platform and path restrictions apply: Linux/macOS only, with gitlinks and
unsupported path layouts refused. Callers must exclude concurrent working-tree/metadata writers
throughout publication. Object installation is additive and may leave unreachable generated objects
after a later failure. Working-file changes are not rolled back. Inspect the checkout report inside
`PublicationError::Checkout` for completed operations, index publication and cleanup failures before
recovering; only success proves the staged index was published.

For an index-only workflow, first call `MergeCheckout::install_objects`, then clone
`MergeCheckout::index` and explicitly publish it with `IndexEdit::replace_index` and
`IndexEdit::commit`, applying the caller's baseline/exclusion policy. For a checkout workflow, use
`checkout_merge` so baseline validation and conflict stages share the same held index guard. Resolve
conflicts later by replacing their stages with a normal entry; merge computation itself never
declares a conflict resolved merely because marker files exist.
