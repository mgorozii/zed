# Local History

Local History tracks local file revisions independently of Git. This is an
incremental implementation of IntelliJ IDEA-style Local History.

## Open history

- In the editor, right-click and choose **Local History: Show History**,
  or invoke **editor: show local history** from the command palette.
- In the Project Panel, right-click a file, folder, nested folder, project
  root or several selected entries and choose **Local History: Show History**.
- **editor: reveal local history** opens the underlying storage directory for
  diagnostics. Compressed snapshots should be read through the history window.

The native window uses a virtualized chronological timeline of file revisions
and named labels. Select a revision to compare historical and current text,
including unsaved edits. Pin one revision and select another to compare two
historical versions of the same file. The side-by-side editors highlight
changed lines and use display-only padding blocks and synchronized scrolling.
Inline **Restore →** controls apply complete diff hunks. The historical editor
is read-only and supports arbitrary text selection and copying; the change
list also offers individual hunk copies. Unified diff remains available.

Enter a text fragment in the historical search field and choose **Search** to
find revisions containing that exact text. Search skips deleted and non-UTF-8
revisions. Enter a name and choose **Put label** to create a durable named
checkpoint after all previously queued edits. Labels may be selected as
recovery/export points independently of file revision rows.

Rename/move events are persisted separately from the path-based snapshots.
Single-file history follows recorded inbound moves (including directory
renames); an observed delete/recreate breaks the move lineage. Directory and
project history preserve the actual historical paths. External moves are linked
when Zed retains the worktree entry identity; explicit project rename operations
are also linked. Unidentified external moves are separate path histories.

## Recovery

- **Restore selected file** restores historical text through the Zed project
  buffer, including a file which has since been deleted.
- **Restore →** or **Restore fragment** applies the selected inverse diff hunk
  to the current file, preserving unrelated changes. Historical comparison mode
  disables in-place fragment recovery.
- **Recover point in time to folder…** reconstructs the recorded file tree
  at the selected revision or label timestamp into a new private directory
  under a chosen parent. It never overwrites source files and supports raw
  binary snapshots.
- **Recover point in time…** builds a scope recovery plan. Files known present
  are restored. Files with evidence of absence (a recorded deletion, or an
  observed creation after the selected timestamp) may be moved to the OS
  Trash after confirmation. Paths first discovered after the target, without
  evidence of creation, are kept. Dirty/read-only buffers cannot be trashed.
  The user can also choose content-only recovery. A preflight validates
  worktree membership, checks live bytes and buffer versions, rejects
  symlink targets/ancestors and checkpoints every affected file before
  writes. A durable **Before Local History recovery** label is created.
  This is not an atomic multi-file transaction; a write failure may stop
  partway. The error reports completed operations, and checkpoints and Trash
  remain available.

The recovery planner distinguishes creation from initial scan discovery.
A known-absent result refers to recorded observations; unknown or unscanned
paths are not deleted. In-place recovery through text buffers currently
uses their current encoding and line-ending convention. For byte-exact
recovery, including binary or non-UTF-8 snapshots, use export to a folder.

## Patch export

- **Create patch…** exports a standard Git-style unified text patch from
  the selected historical revision to the current or pinned historical
  revision. Missing final newlines and original snapshot bytes are preserved.
- Select a revision or label and use **Pin patch base**, then select a
  second point and choose **Export scope patch…** to export changes across
  selected files and directories, including creations and deletions. Scope
  patch paths are relative to the selected scope/common ancestor.
- Binary patches are not supported. Patch publication is atomic and refuses
  to overwrite an existing destination.

## Storage and retention

Snapshots live in `paths::data_dir()/local-history-v1`; on macOS, normally
`~/Library/Application Support/Zed/local-history-v1`.

- Immutable snapshots are written to a synced temporary file before atomic
  publication, with Unix directory synchronization and private root permissions.
- SHA-256 verifies the original bytes. Large compressible snapshots use
  Zstandard; independent compressed snapshots include the original length.
  Older raw and timestamp-only formats remain readable; legacy snapshots
  have no embedded checksum.
- The process-wide FIFO writer and exclusive on-disk lock serialize writes.
  A durable global logical clock is reserved before publication. A lost
  clock index is rebuilt from committed snapshot, label and move filenames.
- Consecutive equal states are deduplicated. Creation, deletion, labels and
  rename links are separately represented.
- The **Retention** field in the history window configures calendar days for
  all local projects. Empty means unlimited (the default). Zero disables
  automatic capture without deleting existing history. A positive duration
  prunes expired revisions and labels after confirmation, keeping the latest
  pre-cutoff snapshot per file as an anchor. The writer also checks expiry
  daily during activity. Explicit recovery backups remain enabled.
  Retention does not guarantee reconstructibility before the cutoff.
- Storage is unencrypted. Do not place it in shared or synced storage.

## Capture and known limits

The language buffer observer captures initial file-backed content,
intermediate edit transactions, undo/redo, save and reload. Local worktree
scan events enqueue initial and changed closed-file content, observed creation,
known deletion and identifiable moves. The scan excludes ignored, private,
external and special FIFO entries. The writer is shared across local projects.
Graceful shutdown requests a queue flush, bounded by GPUI's shutdown timeout.

Local filesystem monitoring is best-effort: a file may change again or
disappear before the worker reads it. It cannot capture changes made while
Zed is not running or a state never observed. The initial scan may omit
unloaded, ignored and hidden subtrees. There is no complete baseline for
every file at every past timestamp. Crashes, power loss and storage errors
can lose queued/uncommitted revisions. History remains personal and local.

Remaining IDEA parity gaps include automatic test/run/commit-event labels,
complete baseline/short-lived external state capture, reliable detection of
all external moves, exact crash-recoverable multi-file transactions, binary
in-place recovery, filesystem metadata and empty directories, remote and
untitled buffers, automatic action grouping, native global settings
integration and a configurable total storage budget. Retention uses calendar
days rather than IDEA's working-day policy. Multi-selection across different
Windows volumes opens separate windows. GUI alignment and keyboard
interaction require runtime UX testing.

## Validation

```sh
cargo test --locked -p project --lib local_history
cargo test --locked -p language --lib test_revision_observer_captures_intermediate_edits
cargo test --locked -p editor --lib test_local_history_diff_blocks_preserve_selectable_source_text
cargo check --locked -p editor -p project_panel
cargo fmt --all -- --check
```

The previous implementation passed the fork-specific GitHub Actions run
48178137937 (storage tests, observer test and editor/project-panel compile).
The expanded implementation adds tests for labels, content search, reversible
patches, moves and path reuse, multi-selection, PIT planning, compressed
snapshots, retention, line-based hunks and native diff display blocks. The
new workflow also runs the GPUI diff test. A successful result for the
expanded revision must be confirmed before merge. No coverage percentage or
IDEA parity claim is inferred from test count.
