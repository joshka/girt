# Conditional References and Reflogs

The files backend supports SHA-1 and SHA-256 repositories on Unix and Windows local filesystems.
`Repository::references()` provides live reads and conditional mutations. Object existence, hooks,
configuration-driven reflog policy, and crash durability belong to callers. Configured reftable
storage uses the same `References` operations with its own budgets and publication boundaries,
described in [Reftable Backend](#reftable-backend).

## Preconditions and Publication

`Expected::Absent` requires no loose or packed value. `Expected::Value` compares an exact stored
value, including a symbolic target name. `Expected::Exists` requires a value of either kind.
`Expected::AbsentOr(value)` permits creation or that exact existing value; it never authorizes
replacing a different value. `Expected::Any` deliberately omits the comparison. A resolved edit
compares the terminal value; a stored edit compares the named reference itself.

Transactions hold the packed lock, every old/new symbolic dependency lock, destination locks, and
requested log locks through publication. Preparation rechecks observations under locks. Conflicts,
cycles, depth beyond 32 hops, namespace overlaps, malformed data and predicate failures stop before
content changes. Empty parent directories can remain. Contention returns immediately; callers must
re-read before choosing any retry policy.

`transaction_files_with_options` adds caller-selected waits for files storage. Each packed or
reference lock gets a fresh `LockWait` budget: `Immediate`, `For(Duration)` or `UntilCancelled`.
`FilesTransactionOptions` defaults both policies to `Immediate`; existing transaction methods keep
that behavior. Reflog locks always fail immediately, and reftable rejects these files-only options
before effects. Configuration conversion belongs to the caller.

Waiting retries only an existing lock, using a monotonic budget and sleeps capped at 20 ms.
Cancellation is checked during waits, before acquisitions and before publication; callers using
`UntilCancelled` must provide a cancellation policy. Filesystem calls and scheduling can exceed the
budget. Earlier locks stay held while later locks wait, and native name-byte acquisition order
remains unchanged. Another writer using input order can therefore have different contention timing.
Stored chains and expected values are rechecked under locks without refreshing preconditions.
Publication starts once, runs without cancellation interruption and is never retried.

Packed deletion publishes first, removing all selected records while preserving unrelated bytes.
Refs then publish in input order, each followed by its requested log effects. Loose values shadow
packed values. Deleting a shadow removes both so the older packed value cannot reappear. Readers can
observe intermediate states; this is not a rollback transaction or a filesystem snapshot.

`TransactionError::Publish` retains every operation's `RefOutcome` and `LogOutcome`. Later
operations can already have `PackedRemoved` when an earlier loose publication fails. A published ref
can have an unattempted, failed or partially appended log. Append failures report the exact number
of record bytes written; zero bytes can still mean an empty log was created. Log-deletion failure
reports zero bytes and leaves the log under the cooperating-writer contract. Inspect the report and
current state before recovery; retrying the original batch may violate its original preconditions.

## Bound Files Transaction Preparation

Use `FilesTransactionOptions::with_limits(FilesTransactionLimits)` when composing controlled work.
The limits admit edit count, packed records, aggregate metadata input and preparation bytes before
publication. Input includes cached packed bytes, loose/symbolic discovery, locked rereads and the
existing reflog's append-tail byte. Preparation includes admitted edit payloads, copied
names/targets, reflog encoding and temporary packed replacements; repeated copies are charged
repeatedly. A conservative encoding allowance can refuse before the final representation would fill
the budget.

```rust
use girt::refs::{FilesTransactionLimits, FilesTransactionOptions};

let options = FilesTransactionOptions::GIT_DEFAULT.with_limits(
    FilesTransactionLimits::default()
        .with_max_edits(32)
        .with_max_input_bytes(8 * 1024 * 1024)
        .with_max_prepared_bytes(32 * 1024 * 1024),
);
// Pass options and your cancellation flag to transaction_files_with_options.
```

Defaults permit 10,000 edits and one million packed records, 128 MiB of metadata input and 512 MiB
of admitted/constructed preparation data. Logical data bytes exclude collection/path overhead, which
also scales with admitted edit count and chain depth. Existing options leave limits unset. Limits do
not choose reflog policy, read configuration, or change expected values. Refusals use
`TransactionError::Prepare` with `ReferenceError::Limit` or `Cancelled`; refs and logs retain their
contents, owned locks are released, and empty parent directories can remain.

Cancellation is cooperative between bounded phases and in batches during namespace scans.
Parsing/encoding one admitted file or record, and constructing one packed replacement, can finish
before the next check. Filesystem calls and lock waits retain their separate contracts. These bounds
are not a hard deadline or process-wide memory cap. Publication starts only after preparation and
its final cancellation check; the existing partial-effect report remains authoritative thereafter.

## History Policy

`Reflog::Preserve` leaves history unchanged. `Reflog::Append` creates a log or appends one record
even when the ID is unchanged. A resolved HEAD edit logs HEAD and each symbolic hop with terminal
old/new IDs. A stored HEAD edit logs only HEAD: detachment records the old branch tip, symbolic
replacement records the newly selected branch tip, and an unborn endpoint contributes the format's
zero ID. Deleting a stored symbolic ref does not delete its target. Direct branch edits do not
discover HEAD aliases automatically.

`Reflog::Delete` is valid only with ref deletion. It removes the destination log after the ref;
resolved deletion removes the terminal branch log while preserving symbolic aliases' logs. It can
remove malformed history because deletion does not interpret log contents. Append writers validate
existing history first. Git may append automatic HEAD logs without girt's log lock; ordering against
such appends is not promised. Callers must exclude independent expiry or log rewriting.

Imported records use a more tolerant grammar than new records. Empty/padded names, empty emails,
noncanonical four-digit zones such as `+0060` and `+2460`, signed timestamps, and leading timestamp
zeros are interpreted without applying construction validation. `ReflogRecord::parse` retains exact
bytes, including ID casing, padding, delimiters and the final newline; `entry()` supplies
interpreted fields. `ReflogEntry::parse` returns only interpreted values. New appends still validate
canonical identities, nonnegative seconds, offsets within 23:59 and single-line non-NUL messages.

The current reader requires exact-width IDs, complete LF records, signed `i64` seconds and a signed
four-digit zone. It rejects CR/NUL records, short zones and zone suffix text. Independent Git
observations accept some of those forms, so these are reader limits, not assertions that Git rejects
them. Ordinary reads allocate in proportion to whole ref/log files; they have no configurable
allocation budget or streaming interface. Controlled transaction preparation bounds its reference
reads and inspects only the reflog append tail; it does not add a bounded full-reflog reader.

## Platform and Cleanup

Names preserve bytes on Unix. Windows storage requires UTF-8 and rejects Win32 device names, invalid
filename characters and trailing-dot components. Case and Unicode aliases follow the filesystem.
Symlink paths are rejected. Operations require trusted directories, exclusive creation and
same-directory atomic replacement; hostile path replacement and network filesystems are outside the
contract.

Windows lock handles exclude delete sharing while held. Publication uses a separate temporary file,
so the lock remains owned through ref and log publication. Unix publication and cleanup check lock
file identity, leaving replacement locks untouched. Cleanup is best effort; cleanup errors or
process termination can leave stale locks. No global signal handler is installed. Ordinary file
creation permissions and Unix umask apply; Windows inherits directory ACLs, with no promise to
preserve an existing destination's ACL. Successful visibility does not promise fsync or crash
survival.

The executable [reference transaction example](../examples/reference_transaction.rs) demonstrates
unborn publication, retained deletion history, absent-or-same retention refs and explicit ref/log
deletion. The [reference evidence](evidence/r11.md) identifies tested revisions and platform
results.

## Reftable Backend

Configured reftable storage uses the existing `References` operations; its
[acceptance evidence](evidence/r37.md) records tested boundaries. `Repository::init_with_backend`
selects files or reftable for a new repository. Opening reads the real reftable HEAD for
branch-conditional config; `open_with_config_and_reference_limits` selects its bootstrap budgets.
`References` independently selects operation budgets with `with_reftable_limits`.

Each stack snapshot pins the listed immutable files before decoding, then owns the merged records
without retained file handles. A missing table fails one attempt; callers may explicitly reopen.
Reads across separate calls or common/private stacks are not a single global snapshot. The codec
preserves uppercase pseudorefs and arbitrary binary reflog fields. Ordinary edits retain the
`HEAD`/`refs/` namespace. Interpreted reflogs strip one final message newline and reject timestamps
above signed `i64`; the raw snapshot preserves those timestamps for compaction and other consumers.

Writers lock common/private `tables.list` files in path order, check expectations, symbolic chains,
namespace overlap and output budgets, then publish immutable tables followed by stack lists. One
stack exposes refs and logs together. A linked-worktree transaction may publish the common branch
and its log before its private HEAD log; errors retain exact per-reference and per-log outcomes.
Colocation keeps those locks while publishing the index first. `transaction_controlled` checks
cancellation during preparation and between stack publications; files-backend cancellation is
limited to the initial check.

Compaction locks the complete stack and every input table, retains live refs/logs, discards
full-stack tombstones and replaces the list. It holds the stack lock during encoding, so competing
writers fail immediately. Unlink failures are reported after successful publication. Failed list
publication can leave an unlisted immutable table; process termination can leave locks. There is no
automatic orphan collection, stale-lock stealing, log expiry, fsync or power-loss durability.

Default per-stack limits are 1,024 table handles, a 1 MiB list, 64 MiB encoded data, one million
records (including accelerators), 128 MiB aggregate decoded payload accounting, 1 MiB strings and
16,777,215-byte blocks. Container overhead, transient buffers and independently retained snapshots
are additional bounded allocations; these limits do not claim a process-wide RSS cap. Linked
worktrees may hold two independently bounded stacks. Cancellation is cooperative between bounded
table decodes, not a hard CPU or filesystem latency guarantee. Raising limits or explicit compaction
is required before a publication that would exceed its resulting-stack budget.

### Reflog Timezone Interoperability

Girt encodes reftable timezone fields as signed decimal `HHMM`, matching independently observed Git
behavior. The public `Signature::offset` and `reftable::LogValue::offset` are `ZoneOffset` values,
which hold minutes: `-420` encodes as `-700`, and a stored `530` decodes to `330` minutes. Negative
values use the same signed arithmetic. Noncanonical minute digits are interpreted arithmetically;
re-encoding normalizes them. Encoding rejects minute offsets outside `-19679..=19679`, whose
canonical `HHMM` values would exceed the signed two-byte field. Consequently, some noncanonical
fields near the signed limits decode successfully but cannot be re-encoded.

This is an interim compatibility decision: the
[published format](https://git-scm.com/docs/reftable#_log_record) describes signed minutes, but the
observed Git encoding is treated as authoritative pending clarification in the
[mailing-list follow-up](https://lore.kernel.org/git/85f7daa8-d60b-4348-ac2f-b1a68628af7b@app.fastmail.com/T/#u).
The [timezone observations](evidence/r37.md#git-2550-timezone-discrepancy) record the discrepancy
and bidirectional interoperability checks for both object formats.

Earlier girt versions wrote the specified minute encoding. The file has no discriminator and the
valid numeric ranges overlap, so those tables cannot be automatically distinguished from Git-written
tables. They now receive the Git interpretation; no migration heuristic is applied. Reassess this
decision if the format specification or Git behavior changes.
