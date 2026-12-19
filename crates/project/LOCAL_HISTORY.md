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
revisions. Enter a name and choose **Put label** to name a
point in time after all previously queued edits. A label is selected and
used like a revision: a folder window restores the folder to it, a file
window the file.

The revision list has focus when the window opens. Up and down move the
selection, PageUp and PageDown jump to the ends, Enter in the search field
runs the search, Enter in the name field puts the label, Enter on a revision
restores that file, and Esc closes the window. Tab and Shift-Tab move between
the list and the three fields; the other buttons take the mouse. The list
does not follow new edits by itself: choose **Refresh**. A search lists the
revisions that contain the text and says how many there are. Times are local.

Rename/move events are persisted separately from the path-based snapshots.
Single-file history follows recorded inbound moves (including directory
renames); an observed delete/recreate breaks the move lineage. Directory and
project history preserve the actual historical paths. External moves are linked
when Zed retains the worktree entry identity; explicit project rename operations
are also linked. Unidentified external moves are separate path histories.

## Recovery

- **Restore selected file** restores historical text through the Zed project
  buffer and writes the file to disk. The state before it, unsaved edits
  included, is saved as a revision first. On a `(deleted)` revision of a
  missing file it is called **Restore deleted file**: the file is recreated
  with the last contents recorded before the deletion. A deleted file that is
  no longer open is reached through the history window of the folder that
  contained it.
- **Restore →** or **Restore fragment** applies the selected inverse diff hunk
  to the current file, preserving unrelated changes. Historical comparison mode
  disables in-place fragment recovery.
- **Export snapshot to folder…** reconstructs the recorded file tree
  at the selected revision or label timestamp into a new private directory
  under a chosen parent. It never overwrites source files and supports raw
  binary snapshots. A point with nothing recorded gives an error instead of
  an empty folder.
- **Restore to this point in time…** (folders, and a selected label in a
  file window) builds a scope recovery plan. Files known present are restored
  when their contents differ. Files with evidence of absence (a
  recorded deletion, or an observed creation after the selected timestamp)
  may be moved to the OS Trash; the confirmation lists them and its default
  answer keeps them. Paths first discovered after the target, without
  evidence of creation, are kept, and so is any path that cannot be prepared;
  the status lists both. Dirty/read-only buffers cannot be trashed. A
  preflight validates worktree membership, checks live bytes and buffer
  versions, rejects symlink targets/ancestors and checkpoints every affected
  file before writes. A durable **Before Local History recovery** label is
  created. This is not an atomic multi-file transaction; a write failure may
  stop partway. The error reports completed operations, and checkpoints and
  Trash remain available. Restoring one diff fragment asks for nothing: it is
  one undoable transaction taken after a checkpoint.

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
- One writer thread per process and an exclusive on-disk lock serialize
  writes. Editor revisions, labels, moves, deletions and flush replies are
  foreground commands; observations of file contents made by worktree scans
  wait while a foreground command is queued. When the writer is behind, a
  revision is dropped if a newer revision of the same file is already queued.
  A durable global logical clock is reserved before publication. A lost
  clock index is rebuilt from committed snapshot, label and move filenames.
- A UTF-8 byte order mark is not part of a revision: a Zed buffer keeps it
  apart from the text. A restore through an open file keeps the file's mark;
  an exported snapshot or a recreated file has none.
- Automatic capture skips files larger than 1 MiB. A corrupt label, move
  record or bucket index is logged and skipped instead of disabling the
  store.
- Consecutive equal states are deduplicated. Creation, deletion, labels and
  rename links are separately represented.
- The **Retention** field in the history window configures calendar days for
  all local projects. Empty means unlimited. The default is 30 days; a
  positive value prunes after a prompt that states the cutoff date and how
  many revisions and labels it deletes. Zero disables automatic capture without deleting
  existing history. Pruning keeps the latest pre-cutoff revision per file as
  an anchor and, for a deleted file, the contents before the deletion. The writer also checks expiry daily during activity. Explicit
  recovery backups remain enabled. Retention does not guarantee
  reconstructibility before the cutoff.
- Storage is unencrypted. Do not place it in shared or synced storage.

## Capture and known limits

The buffer store records the initial content of a local file buffer and
every edit, save, reload and rename through its buffer events. Local worktree
scan events enqueue initial and changed closed-file content, observed
creation, known deletion and identifiable moves. The scan excludes ignored,
private, external and special FIFO entries. The writer is shared across local
projects. Graceful shutdown flushes the foreground queue within GPUI's
200 ms shutdown timeout: several hundred pending revisions fit; a bulk edit
followed by quitting within seconds can lose intermediate revisions, while
the saved final state is recorded at the next project open. Parked scan
observations are dropped at quit and requested again at the next open.
Deletions are never parked. Edits typed into a buffer whose file is gone from
disk are recorded again once the file is saved.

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
Windows volumes opens separate windows. Keyboard handling is covered by
GPUI tests; visual alignment has not been checked in a running app.

## Validation

```sh
cargo test --locked -p project --lib local_history
cargo test --locked -p project --lib test_local_history
cargo test --locked -p editor --lib local_history_view
cargo check --locked -p editor -p project_panel
cargo fmt --all -- --check
```

The storage tests cover ordering, deduplication, the clock, crash safety,
labels, moves, point-in-time plans, retention, corruption tolerance, the size
cap and writer scheduling. Project tests cover capture through worktree
scans and buffer events on the real filesystem. Editor tests open the window
on a temporary store and exercise file, fragment and deleted-file restores,
folder recovery, prompts, time labels, keyboard input and refresh. No test
reads or writes the user's store. Test count says nothing about IDEA parity.
