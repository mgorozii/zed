# IntelliJ IDEA compatibility

This fork adds a layer on top of Zed for developers who come from IntelliJ IDEA: keymaps that follow IDEA's defaults, Local History, and the actions that IDEA's shortcuts need. This page lists what exists, how far each area got, and what is not started.

- **done**: works as in IDEA for everything the row lists.
- **partial**: works, but differs from IDEA in the ways listed.
- **not done**: the key does nothing or Zed has no such feature.

Checked on 2026-12-24 against `main`. Shortcuts were compared with IntelliJ IDEA 2026.1 and features with the [IntelliJ IDEA 2026.3 documentation](https://www.jetbrains.com/help/idea/). Statuses come from the code, the keymaps and the tests. The features were verified by tests, not by hand in a running Zed.

The shortcuts on this page are those of the JetBrains base keymap on macOS. Select it under `Base Keymap` in the Settings Editor, or set `"base_keymap": "JetBrains"`. Linux and Windows follow the Windows keymap of IDEA.

## Features of this fork

| Pull request                                 | Feature                                                                                                      | How to get it                                                                                                               |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| [#1](https://github.com/mgorozii/zed/pull/1) | Local History: revisions of every file, folder and project, with a diff, restore, labels, patches and export | `alt-shift-c` in an editor, or **Local History: Show History** in the context menu of a file or folder in the Project Panel |
| [#3](https://github.com/mgorozii/zed/pull/3) | JetBrains keymaps that follow the default keymaps of IDEA                                                    | Base keymap `JetBrains`                                                                                                     |
| [#4](https://github.com/mgorozii/zed/pull/4) | Search Everywhere over files, symbols and actions                                                            | `shift shift`                                                                                                               |
| [#4](https://github.com/mgorozii/zed/pull/4) | Complete Current Statement                                                                                   | `cmd-shift-enter`                                                                                                           |
| [#4](https://github.com/mgorozii/zed/pull/4) | Refactor This with the refactorings of the language servers                                                  | `ctrl-t`                                                                                                                    |
| [#5](https://github.com/mgorozii/zed/pull/5) | Telemetry off by default: `telemetry.metrics` and `telemetry.diagnostics` are `false`                        | Nothing to select                                                                                                           |
| [#6](https://github.com/mgorozii/zed/pull/6) | Auto-update off by default: `auto_update` is `false`                                                         | Nothing to select                                                                                                           |

Pull request #2, an earlier attempt at the keymap, was closed without merging.

## The requested workflows

| Workflow                          | Status   | What works                                                                                                                                                                                                            | What is missing                                                                                                                             |
| --------------------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| IDEA shortcuts keep working       | partial  | Every IDEA shortcut is accounted for. On macOS 79 shortcuts were rebound or removed from Zed's defaults: 21 run an approximation of the IDEA action and 16 make the key do nothing, two of them only outside editors. | The 11 groups of the [deferred list](../keymap-compatibility/README.md#deferred), from refactorings to live templates                       |
| `shift shift` searches everywhere | partial  | Files, symbols and actions in one list; the recent files without a query; `tab` and `shift-tab` switch the category                                                                                                   | Classes, text, settings, run configurations and Git; results grouped by kind; recent actions; synonyms                                      |
| History of changes                | done     | See Local History above: 30 days of revisions, a diff against the current file, restore of a file, a fragment or a deleted file, recovery of a folder to a point in time                                              | Recent Changes as a list of change sets; labels on test runs and commits; the history of a selection; remote projects                       |
| Merge and conflict tool           | not done | Zed's own conflict markers with three buttons above each conflict: **Use _branch_**, **Use _other branch_**, **Use Both**                                                                                             | The Conflicts dialog; the three-pane merge window with Apply Non-Conflicting Changes; `cmd-ctrl-left` and `cmd-ctrl-right` to accept a side |
| From the file list to the diff    | partial  | In the Git Panel (`cmd-0`), `up` and `down` move through the changes and show each one in the diff view                                                                                                               | The same from the Project Panel (`cmd-1`); changelists; a commit dialog that lists the chunks of a file                                     |

## Compatibility by area

| IDEA area                        | Status   | In this fork                                                                                                                                                                                                | Missing                                                                                                                                                                         |
| -------------------------------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Editing                          | partial  | Multiple carets, line and selection commands, commenting, folding, reformat and organize imports on IDEA's keys                                                                                             | Reformat of a fragment, Reformat dialog, Split Line without indentation, statement movement, Surround With, Unwrap, clipboard history, column selection mode, Hippie completion |
| Navigation                       | partial  | Go to Class, File, Symbol and Line, back and forward, tabs and splits on IDEA's keys                                                                                                                        | Recent Files as a recency list, Recent Locations, Recent Changes, scratch files, Go to Test, Go to Super Method, Go to Related Symbol, navigation history                       |
| Search                           | partial  | Search and replace in a file and in the project, Find Usages, next and previous error on IDEA's keys                                                                                                        | The Find window, Find Usages in File (`cmd-f7`), Highlight Usages in File                                                                                                       |
| Completion and templates         | partial  | Code completion and parameter info from the language servers                                                                                                                                                | Live templates (`cmd-j`), postfix completion                                                                                                                                    |
| Refactoring                      | partial  | Rename (`shift-f6`), quick fixes (`alt-enter`), Refactor This                                                                                                                                               | Extract, Introduce, Inline, Change Signature, Move, Generate, Safe Delete: only what the language server offers                                                                 |
| Code insight                     | partial  | Go to definition, implementation and type definition, usages, quick documentation, incoming and outgoing calls, inlay hints                                                                                 | Type and Method Hierarchy, the navigation bar, code block edges                                                                                                                 |
| Run and debug                    | partial  | Run (`ctrl-r`), debug (`ctrl-d`), stepping and breakpoints on IDEA's keys; tasks from `.zed/tasks.json`, debug configurations from `.zed/debug.json`                                                        | Run configurations with IDEA's dialog, the Run and Services windows, Evaluate Expression and the other keys of deferred group 6                                                 |
| Version control                  | partial  | Git Panel (`cmd-0`, `cmd-9`), commit message (`cmd-k`), push (`cmd-shift-k`), pull (`cmd-t`), branches (`cmd-~`); staging by hunk, stash, blame, file history, commit graph                                 | Operations Popup, Commit and Push, the Amend key, changelists, rollback of selected lines in a diff, Compare Previous and Next File                                             |
| Merge conflicts                  | not done | Zed's buttons above each conflict, see above                                                                                                                                                                | The Conflicts dialog and the three-pane merge window                                                                                                                            |
| Project Panel                    | partial  | Git status colors; new file, rename, delete, cut, copy, paste, search in folder and Local History on IDEA's keys                                                                                            | Views (Packages, scopes), Speed Search, file colors, the diff of the selected file                                                                                              |
| Tool windows and layout          | partial  | Project Panel (`cmd-1`), Commit (`cmd-0`), Debug Panel (`cmd-5`), Terminal Panel in place of the Run window (`cmd-4`), Outline Panel (`cmd-7`), Git Panel (`cmd-9`), hide the active panel (`shift-escape`) | Bookmarks, Find and Services windows, Project Structure, maximize a tool window, restore the layout                                                                             |
| Build, project model, frameworks | not done | Diagnostics, formatting and navigation come from the language servers                                                                                                                                       | Compile and build, modules and libraries, Maven and Gradle, JVM frameworks, Database Tools, HTTP client, profiler, coverage, diagrams                                           |

## Not started

The larger features, in the order a developer is likely to miss them:

1. **Merge and conflict tool**: the Conflicts dialog and the three-pane merge window of IDEA.
2. **Diff from the Project Panel**: select a changed file and see its diff without leaving the panel.
3. **Search Everywhere**: classes, text, settings, run configurations and Git; results grouped by kind; recent actions.
4. **Recent Changes**: the list of change sets that `alt-shift-c` opens in IDEA, and labels on test runs and commits.
5. **Refactorings** beyond what the language servers offer: Extract, Introduce, Inline, Change Signature, Move, Generate, Safe Delete.
6. **Live templates** (`cmd-j`) and postfix completion.
7. **Navigation**: Recent Files, Recent Locations, scratch files, Go to Test, Go to Super Method, Go to Related Symbol.
8. **Run configurations**: the dialog, the Run window and the Services window of IDEA.
9. **Debugger keys**: Evaluate Expression, Quick Evaluate, Show Execution Point, the breakpoint list, Attach to Process, Force and Smart step.
10. **Editing aids**: clipboard history, column selection mode, numbered bookmarks, the Find window.
11. **Build and project model**: everything in the last row of the matrix.

Every IDEA shortcut without a Zed action is in the [deferred list](../keymap-compatibility/README.md#deferred) of the parity record.

## Where the details are

- [Keymap parity record](../keymap-compatibility/README.md): every shortcut that differs from Zed's defaults, per platform, and the deferred list.
- Local History: behavior and limits in [`crates/project/LOCAL_HISTORY.md`](../../crates/project/LOCAL_HISTORY.md), the design in [its spec](../superpowers/specs/2026-12-19-local-history-hardening-design.md).
- Search Everywhere, Complete Current Statement and Refactor This: the [design](../superpowers/specs/2026-12-20-idea-p0-workflows-design.md) and [their section](../keymap-compatibility/README.md#search-everywhere-complete-current-statement-and-refactor-this) of the parity record.
- Designs and plans of all pull requests: [`docs/superpowers`](../superpowers).

Update this page in the pull request that changes a status.
