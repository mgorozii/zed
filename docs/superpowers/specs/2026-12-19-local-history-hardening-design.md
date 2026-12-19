# Local History: hardening for daily use

Date: 2026-12-19 · PR: mgorozii/zed#1 (`feature/local-history-tdd`) · Status: accepted in the autonomous flow (the user delegates review gates to subagent consultation and merge to the agent once the feature works and is covered by tests). Reviewed by the IDEA power user and Rust staff engineer personas; their findings are folded in.

## Purpose

Make the Local History started in PR #1 trustworthy for daily use as the replacement of IntelliJ IDEA's Local History, then merge it into the fork's `main`. No new parity features; those come in later iterations.

## Evidence

IDEA reference (official documentation):

- [Local History](https://www.jetbrains.com/help/idea/local-history.html): a dialog with the revision list on the left and a diff against the current file on the right; Revert and "Revert Selected and Later Changes"; a chevron puts one fragment back; deleted files are restored from the parent folder with "Revert Selection"; history for a file, folder, project or selection; manual labels and automatic ones for tests, deploys and commits; Create Patch; content search; retention defaults to 5 working days and 0 disables it; storage has a maximum size.
- [Recent files and changes](https://www.jetbrains.com/help/idea/2026.3/recent-files-and-changes.html): the Recent Changes list (`Alt+Shift+C`) lives in the Local History tool window.
- [Plugin documentation](https://plugins.jetbrains.com/docs/intellij/local-history.html): changes are grouped into change sets, external changes are grouped separately, excluded directories are not tracked.

Developer feedback (anecdotal): the feature is relied on for recovery and is called the most used IDE feature ([HN 26187881](https://news.ycombinator.com/item?id=26187881)); complaints concern short retention, history wiped with caches, poor discoverability, freezes when large trees change ([IJPL-197675](https://youtrack.jetbrains.com/issue/IJPL-197675)) and lost labels ([IJPL-163462](https://youtrack.jetbrains.com/issue/IJPL-163462)). VS Code's Timeline records per save with a 256 KB file cap, 50 entries per file and a 10 s merge window ([v1.66 release notes](https://code.visualstudio.com/updates/v1_66)). Zed users ask for the feature ([discussion 24004](https://github.com/zed-industries/zed/discussions/24004), [issue 12195](https://github.com/zed-industries/zed/issues/12195)); upstream maintainers answer "not planned".

Three read-only reviews of the PR (IDEA power user, Rust staff engineer, UX designer). Every finding below was checked against the code before it was adopted:

1. Capture is unbounded: no file-size cap, every project open enqueues every non-ignored file, each edit writes a full snapshot, retention is unlimited by default.
2. Backlog hurts: editor revisions queue behind baseline observations, the history window waits for the whole backlog, and the quit flush is bounded by GPUI's 200 ms shutdown timeout and drops the rest.
3. One bad item disables the feature: a non-UTF-8 path makes labels fail until the next flush, one corrupt label or move file fails every listing, one odd path aborts folder recovery.
4. The window cannot be driven: no focus or key handling, UTC timestamps with nanoseconds, refresh resets the retention field and the selection, the outcome of a recovery is invisible or stale.
5. Destructive flows: the point-in-time confirmation defaults to the answer that also moves files to the Trash; a deleted file cannot be restored from its `(deleted)` row; restoring a missing file records a bogus empty revision.
6. Nothing tests `restore`, `restore_scope` or the capture hooks, and the view hardcodes the default store location.
7. Core-crate footprint: `Buffer::set_revision_observer` repeats what `BufferEvent`s already deliver to `BufferStore`; `language::local_history_patch` wraps `diffy`.
8. Repository rules: `cargo fmt` fails, one clippy lint, three `let _ =` and one `expect` in production code, the README review marker is missing, documents still say the tests were never run.

## Scope

In: capture bounds and scheduling, failure isolation, testability seams, capture hooks through buffer events, recovery fixes, the usability fixes listed in D7, tests for all of it, documents and PR hygiene.

Out (later iterations): Recent Changes, automatic labels for tests and commits, a settings section, Put Label from menus or a Local History submenu, history for a selection, "revert selected and later changes", time-based merging of keystrokes, change-set grouping, window reuse, automatic refresh, capture of git-ignored files, remote projects.

## Decisions

### D1 Capture is bounded and never waits for the baseline

- `MAX_RECORDED_FILE_BYTES` is 1 MiB. Automatic capture (editor revisions and disk observations) skips larger files before their text is materialized or read. Explicit checkpoints taken before a recovery are never skipped, so the pre-restore state of a large file is still saved.
- The writer has two classes of commands. Foreground: editor revisions, labels, moves, deletion observations and flush replies, served in arrival order. Baseline: content observations of files on disk. A content observation is parked when it is received and served only when no foreground command is queued. Parked observations are dropped when the app quits; the next project open requests them again. A deletion must never be parked: the next open emits nothing for a file that is already gone, and without the marker a folder recovery would bring the file back.
- Under backlog the writer drops a revision for a path when a newer revision for the same path is already queued before the next flush or label. Parked observations for the same path are kept once.
- `flush()` waits for foreground commands only.
- A creation observation whose content equals the previous revision is a duplicate and is not written a second time.
- Default retention is 30 days (was unlimited). `unlimited` and `0` keep their meaning.

Why these numbers: 1 MiB covers source files and excludes lock files, bundles and build output. A large file edited in Zed would cost a full compressed snapshot per keystroke, a large file changed outside Zed one snapshot per change. 30 days bounds growth for one developer while rarely removing something still wanted; IDEA's 5 working days are shorter because its retention counts only days with changes, which this store does not model yet.

### D2 Quit

The `on_app_quit` flush stays and is the only drain. On macOS AppKit ends the process inside `Application::run`, so nothing after it can wait. Foreground priority and coalescing keep what is pending at quit down to editor revisions. A record costs well under a millisecond on the owner's machine after D9, so the 200 ms budget covers several hundred pending revisions. A bulk edit followed by quitting within a few seconds can still lose intermediate revisions; the saved final state is recorded at the next project open.

### D3 Failure isolation

- A failure that belongs to one path (non-UTF-8 path, unreadable or non-regular file) is logged and does not affect labels. Only store-level failures do.
- `labels()` and `moves_locked()` log and skip a corrupt entry instead of failing the whole listing.
- A corrupt revision no longer stops capture for its file. Duplicates are detected by the checksum in the file name, so a corrupt revision fails when it is read, exported or restored.
- A history bucket whose `source-path` is missing, unreadable or inconsistent is logged and skipped by listings and pruning.

### D4 Capture hooks use buffer events; `language` gets no Local History API

Remove `Buffer::set_revision_observer` and `language::local_history_patch`. `BufferStore` records once in `add_buffer` and on `BufferEvent::{Edited, Saved, Reloaded, FileHandleChanged}`, before the existing event match, because its `Reloaded` arm returns early when there is no downstream client. The filter is the one used today: a buffer without a base buffer, a local non-private file whose disk state is not deleted or historic. `project` calls `diffy` directly. Accepted change: two edits inside one update produce one revision instead of two; undo, redo and save still do.

### D5 Testability seams

- `HistoryView` holds a `LocalHistory` root and an optional `HistoryWriter`. Nothing in the view resolves the default location.
- `BufferStore` receives its history from the caller: production uses the shared writer, `Project::test` uses none, and `Project::test_with_local_history` injects a temporary root. No test can reach the user's real store.
- `Project::test_with_local_history` builds the project on the real filesystem with a temporary worktree, because recovery reads and writes through `std::fs`.

### D6 Recovery

- Deleted file: selecting a `(deleted)` revision previews the last recorded contents before it. "Restore deleted file" recreates the file. Restoring a file that is missing on disk checkpoints its absence, never empty content.
- Folder recovery prepares each file independently. A path that cannot be prepared is kept and reported in the confirmation and the status. A store-level failure still aborts before anything is written.
- Prompts: the title names the scope and the local time, the safe answer comes first (it is the default for Enter), and the files that would go to the Trash are listed (up to 15 names). A single-fragment restore asks nothing, like IDEA's chevron: it is one undoable transaction and the current contents are checkpointed first. Whole-file and point-in-time restores keep their prompt.
- The point-in-time button is hidden for a single file, where it duplicates "Restore selected file".
- Known cost: folder recovery opens a buffer for each file it restores.

### D7 Window usability

- Revision times are local and short, in the platform's own format: "Today at …", "Yesterday at …", then date and time, through `time_format::TimestampFormat::EnhancedAbsolute`.
- Rows are one line, `time · path relative to the scope · marker`, truncated with an ellipsis.
- Keyboard: the revision list has focus when the window opens; up and down move the selection and load the preview, PageUp and PageDown jump to its ends; Enter in the search field runs the search; Enter in the name field puts the label; Esc closes the window. Keys use the global `menu::` actions, so no keymap file changes. A selection change is not blocked by a preview that is still loading; the stale result is discarded.
- When the file is above the cap, the timeline says that new revisions are not recorded, whether or not older revisions exist.
- Refresh keeps the retention text and selects the previously selected revision when it is still listed.
- Status: "Restored `<file>` to `<time>`; previous contents saved as a revision" after a restore; folder recovery reloads the list on success; kept files are counted.
- Empty states: "No history for this file yet" or "No revision contains `<query>`". Failures use the error color.
- Retention: Apply asks "Keep `<n>` days? This deletes `<m>` revisions older than `<date>`"; the prompt for `0` says it turns Local History off for all projects.
- Names: "Export snapshot to folder…" and "Restore to this point in time…".

### D8 Repository rules

`cargo fmt` is applied to the changed files, the clippy lint in the test code is fixed, the writer is initialised with `get_or_init` and replies to cancelled callers are logged with `.log_err()`. `crates/project/LOCAL_HISTORY.md` and the PR description describe the behaviour after this change, including the limits above, and no longer say that tests were never run.

### D9 Records are synced with a plain `fsync`

`File::sync_all` on macOS also flushes the drive's cache (`F_FULLFSYNC`), at about 10 ms per call; a revision made two such calls for the clock and two for the snapshot. Measured on the owner's machine, a record took about 30 ms: the first open of a tree of ten thousand files meant about five minutes of continuous cache flushes, and only a handful of revisions fit into the quit budget. The store now calls `fsync` through `rustix`. Revisions survive an application crash, a kernel panic and a restart. A power loss can lose the revisions of the last few seconds; a revision damaged that way is rejected by its checksum.

## Testing

Storage (`crates/project/src/local_history.rs`): files above the cap are not captured from the editor or from disk; a revision is dropped only when a newer one for the same path is queued before the next flush, never across a flush; a content observation is parked and does not delay a flush; a deletion is not parked; a creation equal to the previous revision is written once; default retention; a per-path failure does not break a label; a corrupt label, a corrupt move entry and a bucket with a bad `source-path` are skipped; `count_before`.

Capture hooks (`crates/project/src/buffer_store.rs` with `Project::test_with_local_history`): the initial state, an edit, a save, a reload, an undo and a redo of a local buffer are recorded; a renamed file is recorded under its new path; private buffers are not; a worktree scan records the disk state and a deletion.

Window (`crates/editor/src/local_history_view.rs`, real temporary directory): restore a file, a fragment and a deleted file; folder recovery with cancel, with "contents only" and with a path that must be kept; the missing file leaves no empty revision; the cap note; time labels (tests assert "Today" and "Yesterday", the platform formatter decides the rest); prompt contents and button order; refresh keeps the selection and the retention text; the selection moves while a preview is loading.

Every change follows red, green, refactor.

## Verification

On this machine add `-p gpui_platform --features gpui_platform/runtime_shaders` (no full Xcode).

- `cargo fmt --all -- --check`
- `cargo test --locked -p gpui_platform -p project -p language -p editor --features gpui_platform/runtime_shaders --lib`
- `./script/clippy -p gpui_platform -p project -p language -p editor -p project_panel --features gpui_platform/runtime_shaders`
- One launch of the debug app with `--user-data-dir` pointing at a temporary directory: open the history window for a file, restore a revision, restore a deleted file, recover a folder, quit and reopen to find the revisions.
- Fork CI: `.github/workflows/local_history_tests.yml` runs the new tests.

## Risks and trade-offs

- Foreground priority means a history window opened during a first scan can miss disk observations that are still parked. Editor revisions are never affected, and the current file is always read live.
- Dropping superseded revisions loses intermediate states only when the writer is already behind. At quit, more pending revisions than fit in 200 ms are lost (D2).
- Event-based capture records one revision per update, not per `edit` call.
- A file above 1 MiB gets no new revisions. The window says so.
- The 30-day default prunes an existing store on the first launch without asking. No store exists on the owner's machine yet.
- A power loss can lose the revisions of the last few seconds (D9).
- Folder recovery opens one buffer per restored file, so language servers see one `didOpen` per file.

## Deferred, with the reason

- Creation markers: a file that becomes visible after scan settings change is recorded as created, and a point-in-time recovery may then offer it for the Trash. The confirmation lists those files and defaults to the safe answer; a reliable "created" signal needs worktree support.
- Checkpoints written through the writer queue: today they take the store lock directly, which can abort a restore with "File changed during checkpoint". Safe, rare.
- Writing recovered files without opening a buffer for each.
- Stamp of a disk observation is its enqueue time; revision kinds (typed, saved, external) are not stored; per-file "last N days with changes" retention; moving retention into settings.

## Amendments after the review of 2026-12-19

Three reviewers (Rust staff engineer, IDEA user, UX designer) read the finished branch. What changed:

- A revision does not contain a UTF-8 byte order mark. Zed keeps it apart from a buffer's text; with the mark recorded, restoring a scanned state wrote a doubled mark and a restore from the project panel refused a file that has one.
- An edit of a file is written after the parked disk state of that file, so the newest revision is never the text that was on disk before the edit.
- A revision that cannot be recorded for one path (a name that is not UTF-8) no longer fails the next label and flush.
- Retention counts the labels it deletes, and keeps the contents before a deletion marker so a deleted file stays restorable.
- A `(deleted)` revision of a file that exists again is restored like any revision, with the regular confirmation.
- Enter on a label in a file window restores that file and never offers to move it to the Trash. The window shows the point-in-time button for a selected label.
- Tab and Shift-Tab move between the list and the three fields instead of moving the selection. Esc does not close the window while a restore runs.
- A search skips a revision that cannot be read. Exporting a point with nothing recorded is an error.
- A point-in-time confirmation says "Up to N files"; with nothing to restore its first button is Cancel.
- Window texts use "label" for a named point and "revision" for a recorded state.
