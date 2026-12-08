# Local History (initial implementation)

Local History automatically records the text of local, file-backed buffers at
registration and edit boundaries (including unsaved edits, undo/redo, and
reloads). It also observes save and file-handle changes. Consecutive identical
snapshots are skipped; reverting to an earlier state after another edit creates
a new revision. History is independent of Git.

Use **editor: reveal local history** from the command palette with a file open.
The file manager reveals the directory containing its snapshots. Each
`.snapshot` file contains the corresponding UTF-8 text with the buffer's line
ending convention. Copy a snapshot's text into the editor to recover it.
The `source-path` file identifies the original absolute path. Snapshots are
stored under `paths::data_dir()/local-history-v1`; on macOS, this is normally
`~/Library/Application Support/Zed/local-history-v1`.

## Storage and privacy

Revisions are written in FIFO order per local buffer store on a background
thread, using a synced temporary file before publication. Graceful application
shutdown requests a flush, subject to GPUI's shutdown timeout. A process crash
or power failure may lose work that has not reached disk yet.

There is no automatic expiration or size cap in this initial implementation.
Each revision is a full snapshot. History may grow rapidly and contains
unencrypted local copies of file contents, potentially including credentials
and other sensitive text. Keep the directory private; do not sync it to shared
storage. To remove local history, quit Zed and delete that directory.

## Current limitations

- Local text buffers only. No binary files, remote buffers, or untitled
  buffers without a file path. External changes are captured only if a
  registered buffer reloads.
- History is keyed by absolute path. Renaming a file does not link the two
  timelines. Existing snapshots remain after deletion, but there is no
  directory/project-level timeline or deletion event capture.
- Snapshots store decoded buffer text, not the original file encoding or
  arbitrary binary bytes. There is no integrated revision diff, restore
  command, labels, retention settings, or project-wide tracking.
- Separate project windows and processes writing to the same path have
  independent queues. Cross-window ordering is not guaranteed.
- Storage errors are logged; failed writes are not retried automatically.

## Tests

```sh
cargo test -p project --lib local_history
cargo test -p language --lib test_revision_observer_captures_intermediate_edits
```

The tests cover restart/reopen persistence, intermediate edits, chronological
ordering, duplicate suppression, undo/redo, path isolation, exact stored bytes,
interrupted temporary files, write failure, FIFO flushing, and recursion
prevention. Tests were authored before their corresponding implementation;
they must be executed in a Rust/Zed development environment.
