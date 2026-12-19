# Local History: hardening for daily use

Date: 2026-12-19 · PR: mgorozii/zed#1 (`feature/local-history-tdd`) · Status: accepted in the autonomous flow (the user delegates review gates to subagent consultation and merge to the agent once the feature works and is covered by tests)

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

In: capture bounds and scheduling, quit drain, failure isolation, testability seams, capture hooks through buffer events, recovery fixes, the usability fixes listed in D7, tests for all of it, documents and PR hygiene.

Out (later iterations): Recent Changes, automatic labels for tests and commits, a settings section, Put Label from menus or a Local History submenu, history for a selection, "revert selected and later changes", time-based merging of keystrokes, change-set grouping, window reuse, automatic refresh, capture of git-ignored files, remote projects.

## Decisions

### D1 Capture is bounded and never waits for the baseline

- `MAX_RECORDED_FILE_BYTES` is 1 MiB. Automatic capture (editor revisions and disk observations) skips larger files. Explicit checkpoints taken before a recovery are never skipped, so the pre-restore state of a large file is still saved.
- The writer serves foreground commands (revisions, labels, moves, flush replies) before baseline disk observations. A disk observation is parked when it is received and served only when no foreground command is queued. Parked observations are dropped when the app quits; the next project open requests them again.
- Under backlog the writer drops a revision for a path when a newer revision for the same path is already queued before the next flush or label. Parked observations for the same path are kept once.
- `flush()` waits for foreground commands only.
- A file above the cap is not captured from the editor or from a disk observation.
- Default retention is 30 days (was unlimited). `unlimited` and `0` keep their meaning.

Why these numbers: 1 MiB covers source files and excludes lock files, bundles and build output, where a snapshot per keystroke costs megabytes. 30 days bounds growth for one developer while rarely removing something still wanted; IDEA's 5 working days are shorter because its retention counts only days with changes, which this store does not model yet.

### D2 Quit drains revisions

The `on_app_quit` flush stays. After `Application::run` returns, `main` also waits up to 3 seconds for the shared writer to finish its foreground queue.

### D3 Failure isolation

- A failure that belongs to one path (non-UTF-8 path, unreadable or non-regular file) is logged and does not affect labels. Only store-level failures do.
- `labels()` and `moves_locked()` log and skip a corrupt entry instead of failing the whole listing.

### D4 Capture hooks use buffer events; `language` gets no Local History API

Remove `Buffer::set_revision_observer` and `language::local_history_patch`. `BufferStore` records once in `add_buffer` and on `BufferEvent::{Edited, Saved, Reloaded, FileHandleChanged}` with the same filter as today (local, non-private file whose disk state is not deleted or historic). `project` calls `diffy` directly. Accepted change: two edits inside one update produce one revision instead of two.

### D5 Testability seams

- `HistoryView` holds a `LocalHistory` root and an optional `HistoryWriter`. Nothing in the view resolves the default location.
- `BufferStore` receives its history from the caller: production uses the shared writer, `Project::test` uses none, and `Project::test_with_local_history` injects a temporary root. No test can reach the user's real store.

### D6 Recovery

- Deleted file: selecting a `(deleted)` revision previews the last recorded contents before it. "Restore deleted file" recreates the file and checkpoints its absence.
- Folder recovery prepares each file independently. A path that cannot be prepared is kept and reported in the confirmation and the status. A store-level failure still aborts before anything is written.
- Prompts: the title names the scope and the local time, a fragment restore says which change it restores, the safe answer comes first (it is the default for Enter), and the files that would go to the Trash are listed (up to 15 names).
- The point-in-time button is hidden for a single file, where it duplicates "Restore selected file".

### D7 Window usability

- Revision times are local and short: "Today at 2:22 PM", "Yesterday at 9:10 AM", "2025-12-31 3:00AM" through `time_format::TimestampFormat::EnhancedAbsolute`.
- Rows are one line, `time · file name · marker`, truncated with an ellipsis.
- Keyboard: the revision list has focus when the window opens and moves with up and down; Enter in the search field runs the search; Enter in the name field puts the label; Esc closes the window. Keys are handled with the global `menu::` actions, so no keymap file changes.
- Refresh keeps the retention text and selects the previously selected revision when it is still listed.
- Status: "Restored `<file>` to `<time>`; previous contents saved as a revision" after a restore; folder recovery reloads the list on success; kept files are counted.
- Empty states: "No history for this file yet" or "No revision contains `<query>`". Failures use the error color.
- Retention: Apply asks "Keep `<n>` days? This deletes `<m>` revisions older than `<date>`"; the prompt for `0` says it turns Local History off for all projects.
- Names: "Export snapshot to folder…" and "Restore to this point in time…".

## Testing

Storage (`crates/project/src/local_history.rs`): files above the cap are not captured; revisions for one path are coalesced under backlog and never across a flush; parked observations do not delay a flush; default retention; a per-path failure does not break a label; a corrupt label or move entry is skipped; `count_before`.

Capture hooks (`crates/project/src/buffer_store.rs` with `Project::test_with_local_history`): the initial state, an edit, a save and a reload of a local buffer are recorded, a renamed file under its new path; private and remote buffers are not; a worktree scan records the disk state; a file above the cap is not captured.

Window (`crates/editor/src/local_history_view.rs`, real temporary directory): restore a file, restore a fragment, restore a deleted file, folder recovery with cancel, with "contents only", with a path that must be kept; time labels; prompt contents and button order; refresh keeps the selection and the retention text.

Every change follows red, green, refactor.

## Verification

On this machine add `-p gpui_platform --features gpui_platform/runtime_shaders` (no full Xcode).

- `cargo fmt --all -- --check`
- `cargo test --locked -p gpui_platform -p project -p language -p editor --features gpui_platform/runtime_shaders --lib`
- `./script/clippy -p gpui_platform -p project -p language -p editor -p project_panel --features gpui_platform/runtime_shaders`
- One launch of the debug app with `--user-data-dir` pointing at a temporary directory: open the history window for a file, restore a revision, quit while revisions are pending.
- Fork CI: `.github/workflows/local_history_tests.yml` runs the new tests.

## Risks and trade-offs

- Foreground priority means a history window opened during a first scan can miss disk observations that are still parked. Editor revisions are never affected, and the current file is always read live.
- Dropping superseded revisions loses intermediate states only when the writer is already behind.
- Event-based capture records one revision per update, not per `edit` call.
- A file above 1 MiB has no history. The empty state says so.

## Deferred, with the reason

- Creation markers: a file that becomes visible after scan settings change is recorded as created, and a point-in-time recovery may then offer it for the Trash. The confirmation now lists those files and defaults to the safe answer; a reliable "created" signal needs worktree support.
- Checkpoints written through the writer queue: today they take the store lock directly, which can abort a restore with "File changed during checkpoint". Safe, rare.
- Stamp of a disk observation is its enqueue time; revision kinds (typed, saved, external) are not stored; per-file "last N days with changes" retention; moving retention into settings.
