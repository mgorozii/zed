# Local History

Local History tracks local file revisions independently of Git. This is an
incremental implementation of IntelliJ IDEA-style Local History.

## Open history

- In an editor, open the command palette and select **editor: show local history**.
- In the Project Panel, right-click a file, folder, nested folder, or project
  root and select **Local History: Show History**.
- The previous **editor: reveal local history** command still opens the raw
  snapshot directory for manual recovery.

The native window lists recorded revisions newest first, with paths, timestamps
and deletion markers. Select a revision to compare historical text with the
current text, including unsaved edits. Switch between side-by-side text and a
unified diff. The historical editor is read-only and supports text selection
and copying. You can also copy the entire revision or an individual edit.

## Recovery

- **Restore selected file** restores the historical text through the Zed project
  buffer, including a file which has since been deleted.
- **Restore fragment** applies only the selected inverse diff edit to the
  current buffer. Other edits are preserved.
- **Recover point in time to folder…** reconstructs the recorded file tree at
  the selected revision timestamp into a new, uniquely named private directory
  under a chosen parent. This operation never overwrites source files and
  supports raw binary snapshots. Deleted paths are omitted at timestamps
  after their recorded deletion.
- **Recover tracked files here…** restores the known historical text of all
  tracked files in the chosen scope. It explicitly keeps newer and unknown
  files. It does not claim exact in-place rollback of a complete filesystem.

In-place recovery prompts for confirmation, checks that the target belongs to
a local worktree, rejects symbolic link targets and ancestors, rejects stale
preview text and checks live disk content. Before modifying files it stores
checkpoints of the disk contents and unsaved editor text. Multi-file recovery
checks and checkpoints all affected files before any writes. A later write
failure can leave a partially recovered tree; checkpoints remain available
and the window reports the number of completed writes.

## Capture

- Initial file-backed buffer content, intermediate edits, undo/redo, save and
  reload are observed synchronously at the buffer's edit boundary.
- Local worktree scan events enqueue initial and changed closed-file content
  and known deletions. Open buffers normally use the buffer observer instead.
- Worktree capture skips ignored, external, private and FIFO entries. Private,
  historic and deleted buffer handles are excluded from buffer capture.
- The writer is shared across local projects in one application process.
  Other processes are serialized by an exclusive on-disk lock.

Filesystem monitoring is best-effort: a file may change again or disappear
before the asynchronous worker reads it. It cannot capture modifications while
Zed is not running or recover content never observed. The initial scan may not
include unloaded, ignored or hidden subtrees. There is no guarantee of a
complete baseline for every file at every past timestamp. Renames currently
appear as separate old/new path timelines.

## Storage

Snapshots are stored under `paths::data_dir()/local-history-v1`; on macOS, this
is normally `~/Library/Application Support/Zed/local-history-v1`. Existing
timestamp-only snapshots remain readable. New snapshot filenames include a
SHA-256 checksum verified when reading. A separate deletion marker distinguishes
an absent file from an empty file. The absolute path is hashed into a bucket
name and stored in a validated source index.

Writes are serialized across processes, and the global logical timestamp is
reserved durably before publishing a snapshot. A lost clock index is rebuilt
from committed revision filenames. Revision data is written to a synced
temporary file before atomic publication. On Unix, relevant directories are
also synced and the history root is restricted to the current user.
Graceful application shutdown requests a queue flush, bounded by GPUI's
shutdown timeout. A process crash, forced termination, power loss or storage
failure can still lose queued/uncommitted revisions. Storage errors are
reported in logs and by flush barriers; writes are not retried automatically.

Consecutive equal states are deduplicated. There is currently no retention
period, compression or size limit; per-edit full snapshots can consume
substantial disk space. History contains unencrypted file contents and paths.
Do not place it in shared or synced storage. To remove history, quit all Zed
processes and remove the history directory.

## Current limitations

- Local worktrees only; no remote or untitled-buffer history.
- No linked rename lineage, explicit labels, content search, configurable
  retention or automatic action grouping yet.
- Historical text is restored through the current buffer's encoding and line
  ending convention. Raw disk snapshots can be exported byte for byte, but
  non-UTF-8 snapshots cannot be displayed or restored through the text UI.
- In-place directory recovery keeps newer/unknown paths and is not an atomic
  multi-file transaction. Export reconstructs known paths without modifying
  the worktree. No preservation of file permissions, empty directories, links,
  or other filesystem metadata.
- The side-by-side view uses read-only editors; unified diff and a list of
  individual inverse edits are available, but not a synchronized visual
  hunk-aligned diff with gutter arrows.
- Legacy snapshots have no embedded checksum. No coverage percentage or
  successful build is claimed until tests actually execute.

## Tests

```sh
cargo test --locked -p project --lib local_history
cargo test --locked -p language --lib test_revision_observer_captures_intermediate_edits
cargo check --locked -p editor -p project_panel
cargo fmt --all -- --check
```

The first two commands exercise storage, edit capture, persistence across
restart, directory and nested directory scope isolation, PIT export, deletion
and recreation, corruption detection, concurrent writers, persistent global
ordering, interrupted files, queue flushing, stale recovery fragments,
checkpointing, path tampering, symbolic links and legacy compatibility.

The fork-specific `.github/workflows/local_history_tests.yml` workflow runs
the targeted tests and compiles the editor/project panel integration on Ubuntu.
The original upstream test orchestrator is restricted to the upstream owners.
Enable GitHub Actions for the fork if necessary. Tests were authored before
their corresponding implementation changes; execution and UI smoke testing
remain necessary before merging this draft.
