# JetBrains keymap parity with IntelliJ IDEA

This is the record of how the JetBrains base keymaps in `assets/keymaps/` follow IntelliJ IDEA's default keymaps: macOS against the `macOS` keymap scheme, Linux and Windows against the Windows keymap. It lists every shortcut that was rebound or removed to get there, what was kept on purpose, and what IDEA does with a key that Zed has no action for.

Verified on 2026-12-20 against IntelliJ IDEA 2026.1. `test_jetbrains_keymap_matches_intellij_idea` in `crates/zed/src/zed.rs` pins the result.

## Sources

- IntelliJ IDEA 2026.1, installed application. `keymaps/$default.xml` and the `<keyboard-shortcut>` elements of the plugin descriptors without a `keymap` attribute form the parent keymap, which is the Windows keymap. `keymaps/Mac OS X 10.5+.xml` holds the shortcuts of the macOS scheme; every other action inherits the parent shortcut with Control and Command swapped. This gives 441 shortcuts for macOS and 401 for Windows.
- [IntelliJ IDEA's top keyboard shortcuts](https://www.jetbrains.com/help/idea/mastering-keyboard-shortcuts.html) and [General editor settings](https://www.jetbrains.com/help/idea/settings-editor-general.html): "Use CamelHumps words" is off and "When moving by words" stops at the boundaries of the current word, unless the user changes them.
- Zed: the [keymap assets](../../assets/keymaps) and the resolver in [keymap.rs](../../crates/gpui/src/keymap.rs).
- IntelliJ IDEA's community sources, read for Complete Current Statement: [`SmartEnterProcessorWithFixers`](https://github.com/JetBrains/intellij-community/blob/master/platform/lang-impl/src/com/intellij/lang/SmartEnterProcessorWithFixers.java) and the [Rust plug-in's processor](https://github.com/intellij-rust/intellij-rust/blob/master/src/main/kotlin/org/rust/ide/typing/assist/RsSmartEnterProcessor.kt) with its tests.

## Rules for each IDEA shortcut

1. Zed has an action with the same intent: bind it.
2. Zed has no such action and the Zed default runs an unrelated action: remove the binding, so the key does nothing.
3. Zed has no such action and nothing unrelated is bound: leave the key.
4. When Zed only approximates the IDEA action, the closest Zed action is bound and the row is marked partial in the parity record.
5. Shortcuts of the legacy keymaps that IDEA still lists next to the current ones are ignored when the current one is bound: F3 is Toggle Bookmark, not Find Next; Find Next is `cmd-g`.
6. Shortcuts that IDEA does not bind keep the Zed default, except inside terminals, which keep their own keys for anything they send to the shell.
7. On macOS a keystroke is spelled the way GPUI reports the key. A shifted letter keeps the shift modifier (`cmd-shift-a`); a shifted punctuation or digit key is reported as the resulting character without shift (`cmd-_` for Shift-Command-Minus, `cmd-{` for Shift-Command-LeftBracket, `cmd-!` for Shift-Command-1, `cmd-?` for Shift-Command-Slash, `alt-cmd-~` for Option-Shift-Command-Backtick). `cmd-shift-[` never matches a key on a US keyboard. Linux reports the shifted character too; Windows reports the unshifted key with `shift`. Where the two differ, the overlay carries both spellings.

Rule 1 and rule 2 apply where the IDEA action applies. An action that IDEA offers in an editor only (Go to Declaration, Rename, Reformat) keeps its binding in editors and does nothing elsewhere. Zed-specific surfaces keep their own shortcuts: the agent panel, terminals, the onboarding and welcome screens, and list navigation in panels.

## How GPUI picks a binding

Candidates are sorted by depth, then by insertion order (defaults, then base keymap, then user keymap). A binding applies to the context it names and to everything rendered inside it: GPUI evaluates the predicate against every prefix of the context stack and uses the deepest match as the depth. A binding without context has the depth of the whole stack, so it ties with a binding whose context is the focused element and loses against a base binding added later. Consequences used below:

- A base binding on the focused context beats every default for that element and for its ancestors. It also applies inside the element's children, such as the search bar of an editor, where the child's own defaults rank higher.
- A base binding on `Workspace` loses to every default that names a deeper context. This keeps `cmd-t` in the debug panel and `cmd-4` in the run modal, and it orders the terminal's `cmd-t` in front of the workspace's.
- A base binding on an ancestor loses to a default without context. Keys with such a default (`cmd-enter`, `cmd-shift-c`, `f4`, `ctrl-shift-w`, `ctrl-q`) therefore use `unbind` or are bound on the focused element.
- `null` removes every base and default candidate for the key that ranks below it. It is used for rule 2, in the context of the default it removes, and never in the same context as a binding of the same key that must win.
- `unbind` removes one named action for one key, in every stack where it ranks above the default. It is used when the intended action can go unhandled (no debug session, no writable repository) and a default would then run.
- Sections with `null` or `unbind` need `"use_key_equivalents": true`, as the default sections have, or the default survives on other keyboard layouts. Every section of the macOS file sets it.

## Changes on macOS

Contexts: "Editor" rows apply to all editors; "full" means `Editor && mode == full`; "not agent" means `Editor && !AgentPanel`.

### Editor: rebound

| Keys | IDEA action | Zed action | Before |
|---|---|---|---|
| `cmd-shift-up`, `cmd-shift-down` | Move Statement Up / Down | `editor::MoveLineUp`, `editor::MoveLineDown` (partial: moves a line) | selected to the start or end of the file |
| `cmd-up`, `cmd-down` | Scroll Up / Down | `Editor`: `editor::LineUp`, `editor::LineDown` | moved the caret to the start or end of the file |
| `cmd-=` | Expand | `editor::UnfoldLines` (partial) | increased the buffer font size |
| `cmd-+` | Expand All | `editor::UnfoldAll` | increased the buffer font size |
| `cmd--`, `cmd-_` | Collapse, Collapse All | `editor::Fold`, `editor::FoldAll` | decreased the buffer font size, folded |
| `cmd->` | Fold Code Block | `editor::Fold` | opened code actions |
| `cmd-.` | Fold Selection | `editor::FoldSelectedRanges` | nothing |
| `cmd-alt-=`, `cmd-alt-+`, `cmd-alt--` | Expand Recursively (both), Collapse Recursively | `editor::UnfoldRecursive`, `editor::UnfoldRecursive`, `editor::FoldRecursive` | nothing |
| `cmd-f8` | Toggle Line Breakpoint | `editor::ToggleBreakpoint` | jumped to the next hunk |
| `cmd-shift-f8` | View Breakpoints | `debug_panel::ToggleFocus` (partial) | jumped to the previous hunk |
| `ctrl-shift-up`, `ctrl-shift-down` | Previous / Next Method | `editor::GoToPreviousSymbol`, `editor::GoToNextSymbol` (partial) | selected to the start or end of a paragraph |
| `cmd-shift-pageup`, `cmd-shift-pagedown` | Caret to Page Top / Bottom with Selection | `editor::SelectPageUp`, `editor::SelectPageDown` | nothing |
| `cmd-alt-up`, `cmd-alt-down`, `ctrl-alt-up`, `ctrl-alt-down` | Previous / Next Occurrence | `editor::GoToPreviousDocumentHighlight`, `editor::GoToNextDocumentHighlight` | added a caret above or below; nothing |
| `ctrl-alt-i` | Auto-Indent Lines | `editor::AutoIndent` | nothing |
| `ctrl-shift-q` | Context Info | `editor::ShowSignatureHelp` | nothing |
| `ctrl-shift-space`, `ctrl-alt-space` | Type-Matching Completion, Second Basic Completion | `editor::ShowCompletions` (partial) | word completions only; nothing |
| `ctrl-?`, `cmd-?` | Comment with Block Comment | `editor::ToggleBlockComments` | nothing |
| `alt-/`, `alt-?` | Cyclic Expand Word | `editor::ShowWordCompletions` (partial) | nothing |
| `cmd-enter` (full, outside the agent, diffs, notebooks and search bars) | Split Line | `editor::Newline` (partial: indents) | inserted a line below without splitting |
| `cmd-y`, `alt-space`, `ctrl-shift-p`, `cmd-f1`, `ctrl-j` | Quick Definition, Expression Type Info, Error Description, Quick Documentation | `editor::Hover` (partial, full for `ctrl-j`); `cmd-y` outside the agent panel and diffs | staged the file and went to the next; selected up; joined lines |
| `f3`, `alt-f3`, `cmd-f3` | Toggle Bookmark, with Mnemonic, Show All Bookmarks | `editor::ToggleBookmark`, `editor::ToggleBookmarkWithLabel`, `editor::ViewBookmarks` | nothing |
| `cmd-alt-t` | Surround With | `editor::ToggleCodeActions` (partial) | closed all other tabs |
| `cmd-shift-c` | Copy Paths | Workspace: `workspace::CopyPath`; `unbind` `collab_panel::ToggleFocus` | focused the collaboration panel |
| `cmd-alt-shift-c` | Copy Reference | `workspace::CopyRelativePath` (partial: no line number) | nothing |
| `ctrl-shift-b` | Go to Type Declaration | `editor::GoToTypeDefinition` | selected left |
| `cmd-alt-;` | Emoji and Symbols | `editor::ShowCharacterPalette` | focused the workspace sidebar |
| `ctrl-d`, `ctrl-shift-d`, `ctrl-alt-d` | Debug, Run, Debug with a chosen configuration | `debugger::Start`, `task::Spawn`, `debugger::Start` (partial: task picker); outside the agent panel | deleted a character, a subword; nothing |
| `ctrl-left`, `ctrl-right` | Select Previous / Next Tab | `Pane > Editor && mode == full`: `pane::ActivatePreviousItem`, `pane::ActivateNextItem`; inputs inside the editor keep word movement | nothing |
| `alt-shift-c` | Recent Changes | `editor::ShowLocalHistory` (partial) | nothing |
| `cmd-shift-enter` (full, outside the agent, diffs, notebooks and the rate-predictions modal) | Complete Current Statement | `editor::CompleteCurrentStatement` (partial) | started a line above |
| `ctrl-t` (full) | Refactor This | `editor::RefactorThis` (partial) | transposed characters |
| `alt-left`, `alt-right`, `alt-shift-left`, `alt-shift-right` | Previous / Next Word, with selection | Zed default: `editor::MoveToPreviousWordStart`, `MoveToNextWordEnd`, `SelectToPreviousWordStart`, `SelectToNextWordEnd` | moved and selected by subword |
| `ctrl-alt-b`, `ctrl-alt-f`, `ctrl-alt-shift-f` | Previous / Next Word, Next Word with selection | `editor::MoveToPreviousWordStart`, `MoveToNextWordEnd`, `SelectToNextWordEnd` | subword |

The subword bindings were removed instead of replaced. Upstream added them in zed-industries/zed#51540 for IDEA's "Use CamelHumps words" option, which is off by default; IDEA then stops at whole identifiers, and its default caret stops ("Jump to current word boundaries") are the ones of Zed's word actions. Zed still stops at underscores, which IDEA does not: deferred, item 8.

### Editor: does nothing

| Keys | IDEA action | Zed action removed |
|---|---|---|
| `cmd-;` | Project Structure | `editor::ToggleLineNumbers` |
| `cmd-alt-f12` | Show File Path | `editor::GoToTypeDefinitionSplit` |
| `cmd-alt-[`, `cmd-alt-]` | Move Caret to Code Block Start / End | `editor::Fold`, `editor::UnfoldLines` |
| `alt-shift-o` | Show Options Popup for In-Place Refactoring | `editor::OrganizeImports` (`ctrl-alt-o` keeps it) |
| `cmd-delete` | Safe Delete | `editor::DeleteToEndOfLine` |
| `cmd-n` (not agent) | Generate | `workspace::NewFile`; the project panel keeps `project_panel::NewFile` |
| `cmd-u` | Go to Super Method | `editor::UndoSelection` |
| `cmd-ctrl-left`, `cmd-ctrl-right`, `cmd-ctrl-up`, `ctrl-shift-left`, `ctrl-shift-right` | Accept Right / Left Side, Related Symbol, Previous / Next Editor Tab | `editor::SelectSmallerSyntaxNode`, `SelectLargerSyntaxNode`, `SelectPreviousSyntaxNode` |
| `ctrl-h` | Type Hierarchy | `editor::Backspace` |
| `ctrl-v` | VCS Operations Popup | `editor::MovePageDown` |
| `f12`, `shift-f12` | Jump to Last Tool Window, Restore Current Layout | `editor::GoToDefinition`, `editor::GoToImplementation` |
| `cmd-alt-y` (Editor unbind, Workspace null) | Synchronize | `git::ToggleStaged`, `workspace::ToggleAllDocks` |
| `cmd-alt-f` (no context) | Introduce Field | `text_finder::Toggle` |

### Workspace and panels

| Keys | Context | IDEA action | Zed action | Before |
|---|---|---|---|---|
| `cmd-t` | Workspace | Update Project | `git::Pull` (partial: no dialog); `unbind` `project_symbols::Toggle` | opened project symbols |
| `shift shift` | Workspace | Search Everywhere | `command_palette::SearchEverywhere` (partial); `tab` and `shift-tab` in it switch the category | opened the command palette |
| `cmd-9`, `cmd-4` | Workspace | Version Control window, Run window | `git_panel::ToggleFocus`, `terminal_panel::ToggleFocus` (partial); `workspace::CloseActiveDock` inside the panel | resized a pane |
| `cmd-2`, `cmd-3`, `cmd-8` | Workspace, Pane | Bookmarks, Find, Services windows | nothing | activated a pane |
| `cmd-!` | Workspace | AI Assistant window | `agent::ToggleFocus` | nothing |
| `cmd-[`, `cmd-]`, `cmd-alt-left`, `cmd-alt-right` | Workspace | Back / Forward | `pane::GoBack`, `pane::GoForward` | worked only inside an editor |
| `alt-f1` | Workspace | Select In | `pane::RevealInProjectPanel` (partial) | nothing |
| `ctrl-r` | Workspace | Run | `task::Spawn` (partial: picker each time) | opened recent projects |
| `cmd-f2` | none | Stop | `debugger::Stop`; `unbind` `editor::SelectAllMatches` | selected all matches when no session ran |
| `cmd-alt-r` | Workspace | Resume Program | `debugger::Continue`; `unbind` `task::Rerun` | reran a task when no session ran |
| `alt-f9`, `alt-cmd-9` | none | Run to Cursor, Force Run to Cursor | `debugger::RunToCursor` (partial for the second) | nothing |
| `f4` | ProjectPanel; Dock | Jump to Source | `project_panel::OpenPermanent`; `editor::ToggleFocus` (partial); `unbind` `debugger::Start` | started debugging |
| `alt-cmd-`` `, `alt-cmd-~` | none | Next / Previous Project Window | `workspace::ActivateNextWindow`, `workspace::ActivatePreviousWindow` | nothing |
| `alt-tab`, `alt-shift-tab` | `Editor && !edit_prediction` and three more exclusions; Workspace | Next / Previous Splitter | `workspace::ActivateNextPane`, `workspace::ActivatePreviousPane` | showed or accepted an edit prediction |
| `ctrl-alt-n` | ProjectPanel | New in This Directory | `project_panel::NewFile` | nothing |
| `+`, `-` | ProjectPanel | Expand / Collapse Tree Node | `project_panel::ExpandSelectedEntry`, `project_panel::CollapseSelectedEntry` | nothing |
| `cmd-b`, `cmd-alt-b`, `cmd-shift-b`, `ctrl-shift-g` | Workspace null | Go to Declaration, Implementation, Type Declaration; Unselect Occurrence | nothing outside editors | toggled the left and right dock, the outline, the git panel |
| `cmd-r` | Workspace null | Replace | `workspace::ToggleRightDock` outside editors | toggled the right dock |
| ``ctrl-` `` | Workspace null | Quick Switch Scheme | `terminal_panel::Toggle` | toggled the terminal |
| `cmd-j` | Workspace null; base binding removed | Insert Live Template | `editor::Hover`, `workspace::ToggleBottomDock` | hovered, toggled the bottom dock |
| `cmd-shift-e` | Workspace, Editor null | Recent Locations | `project_panel::ToggleFocus`, `pane::RevealInProjectPanel` | toggled the project panel |
| `cmd-shift-t` | Workspace null | Go to Test | `pane::ReopenClosedItem` | reopened a closed tab |
| `cmd-shift-n` | Workspace null; base bindings removed | New Scratch File | `file_finder::Toggle`, `workspace::NewWindow` | opened the file finder |
| `cmd-shift-h` | Workspace, Pane null | Method Hierarchy | `search::ToggleReplace`, `pane::DeploySearch` | toggled or deployed search with replace |
| `cmd-shift-m` | Workspace null | Move to Another Changelist | `diagnostics::Deploy` | opened the diagnostics |
| `cmd-f6`, `shift-f6` | Workspace unbind, no context | Change Signature, Rename | nothing outside editors; `unbind` `workspace::FocusNextPart`, `FocusPreviousPart` | moved focus to the next or previous part |
| `f6` | no-context unbind | Move | `debugger::Pause` stays; `unbind` `workspace::FocusNextPart` | moved focus when no session ran |
| `cmd-shift-r` | Workspace unbind | Replace in Files | `pane::DeploySearch`; `unbind` `task::Spawn` | ran a task when the focus was outside an editor |
| `cmd-alt-;`, `cmd-alt-j` | Workspace null | Emoji and Symbols, Surround with Live Template | `multi_workspace::FocusWorkspaceSidebar`, `ToggleWorkspaceSidebar` | toggled the workspace sidebar |
| `cmd-?` | Workspace null | Comment with Block Comment | `agent::ToggleFocus` outside editors | focused the agent panel |
| `cmd-=`, `cmd-+`, `cmd--` | no-context unbind | Expand, Expand All, Collapse | fold actions in editors; `unbind` `zed::IncreaseBufferFontSize`, `DecreaseBufferFontSize` | changed the buffer font size everywhere |
| `ctrl-0` to `ctrl-9` | Pane null | Go to Bookmark n | `pane::ActivateItem`, `pane::ActivateLastItem` | activated the n-th tab |
| `cmd-shift-k` | Editor unbind | Push | `git::Push`; `unbind` `editor::DeleteLine` | deleted the line when the project had no repository |

With a visible edit prediction, `alt-tab` keeps Zed's accept and previous-prediction bindings. In the commit editor it keeps `git::GenerateCommitMessage`.

### Kept although IDEA binds the key

- `cmd-e` opens the file finder: IDEA's Recent Files is a recency list; deferred, item 3.
- `cmd-o` opens project symbols: IDEA's Go to Class; the nearest picker.
- `cmd-shift-i` formats: IDEA binds Maven and Gradle refresh there.
- `cmd-shift-x` opens extensions: IDEA binds a code-review comment there.
- `cmd-shift-s` saves as: IDEA binds a pull request action there.
- `f5` reruns the debugger, `shift-f5` stops it, `f6` pauses it: IDEA binds Copy and Move file there and has no shortcut for rerun or pause.
- `f8`, `f9`, `shift-f8`, `shift-f9` fall through to the next diagnostic and to editing a log breakpoint when no debug session runs.
- `ctrl-space` shows completions: macOS reserves it for switching the input source; IDEA binds a changelist action.
- `cmd-ctrl-down` extends the selection by syntax node: IDEA leaves it free.
- `cmd-2` opens the history tab inside the git panel, `cmd-left` and `cmd-right` collapse and expand the project tree: Zed-specific panels.
- `cmd-`` ` is left to the system: macOS uses it to cycle the windows of an application.

### Removed from this keymap

`cmd-shift-[`, `cmd-shift-]` in `Pane`: dead spellings of `cmd-{`, `cmd-}`, which are bound and select the previous and next tab as in IDEA.

## Search Everywhere, Complete Current Statement and Refactor This

The three actions were added for these keymaps, because IDEA's shortcuts had nothing to run. They are covered by tests and were not tried by hand in a running Zed.

- **Search Everywhere** (`shift shift`) opens a picker over files, symbols and actions. Without a query it lists the recent files, and `tab` and `shift-tab` move between All, Files, Symbols and Actions, as in IDEA; they are bound in the specific overrides, so every base keymap gets them. Enter opens the chosen row without waiting for the language server, and closes the picker when no row is selected. The list stays empty while the language server has not answered. It does not search classes and text, list recent actions, or group the results by kind.
- **Complete Current Statement** (`cmd-shift-enter`; `ctrl-shift-enter` on Linux and Windows) works on the line of the caret, in Rust, Java, JavaScript, TypeScript, JSX, TSX, C, C++ and C#; in other languages the key does nothing. A statement that lacks punctuation gets it and keeps the caret right after it: `let x = foo(1` becomes `let x = foo(1);`, also while the block around it is still open, and the punctuation goes in front of a trailing comment and of a semicolon that was typed too early. A statement that is complete starts a new line below. It adds up to two missing `)`, `]` and `}`, or as many as the brackets of the line leave open, and a semicolon on a complete statement of JavaScript and TypeScript. It differs from IDEA in what it leaves out: IDEA completes the statement wherever the caret is in it, here the caret has to be on the line where it ends; the braces of `if`, `for` and function headers, the comma of a match arm, a closing quote and punctuation on an earlier line of the statement are not added; a line that is followed by a more indented one is left alone. A statement that parses is never edited, where IDEA still puts a semicolon after the last expression of a block and takes its value away. It changes nothing in a file over 1 MiB, with a selection or several cursors, in a diff, or on a line that it cannot repair.
- **Refactor This** (`ctrl-t` in an editor; `ctrl-alt-shift-t` on Linux and Windows) lists the actions of kind `refactor` that the language servers offer for the selection. A second press closes the list. When nothing is offered, Zed reports "No refactorings available" and the report hides by itself, as IDEA opens an empty popup. Rename, Change Signature and Move are not language-server refactorings and are not listed.

## Linux and Windows

Same rules against the Windows keymap of IDEA:

- Rebound: Move Statement (`ctrl-shift-up`, `ctrl-shift-down`), page selection (`ctrl-shift-pageup`, `ctrl-shift-pagedown`), fold and unfold (`ctrl-=`, `ctrl-+`, `ctrl--`, `ctrl-_`, `ctrl->`, `ctrl-.` and the Windows spellings `ctrl-shift-=`, `ctrl-shift--`, `ctrl-shift-.`), previous and next occurrence (`ctrl-alt-up`, `ctrl-alt-down`), auto-indent (`ctrl-alt-i`), completions (`ctrl-shift-space`, `ctrl-alt-space`), quick documentation, definition and type info (`ctrl-q`, `ctrl-shift-i`, `ctrl-shift-p`), find next (`ctrl-l`), matching brace (`ctrl-shift-m`, `editor::MoveToEnclosingBracket`), previous and next tab in editors (`alt-left`, `alt-right`), Surround With (`ctrl-alt-t`), Copy Paths and Copy Reference (`ctrl-shift-c`, `ctrl-alt-shift-c`), bookmarks (`f11`, `shift-f11`, `ctrl-f11`), Recent Changes (`alt-shift-c`), Update Project (`ctrl-t`), Run and Version Control windows (`alt-4`, `alt-9`), AI Assistant window (`alt-shift-1`), Run to Cursor (`alt-f9`), Branches (`ctrl-~`, `ctrl-shift-`` `), Jump to Source (`f4`), Search Everywhere (`shift shift`), Complete Current Statement (`ctrl-shift-enter`), Refactor This (`ctrl-alt-shift-t`).
- Removed: Go to Declaration, Implementation and Type Declaration outside editors; `ctrl-shift-w` closes no window; `ctrl-q` quits nothing; `ctrl-o` opens no file list; the debug inspector, FPS overlay and worktree security switch lose their keys; Type Hierarchy (`ctrl-h`), code block edges (`ctrl-[`, `ctrl-]`, both spellings of `ctrl-shift-[` and `ctrl-shift-]`), Go to Endpoint, Recent Tests, Recent Locations, Shelve, Code With Me, Insert Live Template, Quick Switch Scheme, Recent Files options, Rerun Tests as a task picker.
- Left as they are: `ctrl-n`, `alt-tab`, `alt-shift-tab` (IDEA does not bind them), word motion (Windows uses `ctrl-left`, `ctrl-right`), and every row whose Windows shortcut differs from macOS.

## What the previous JetBrains keymap loses

- `cmd-up` and `cmd-down` scroll instead of jumping to the start or end of the file.
- `cmd-=`, `cmd-+` and `cmd--` fold instead of changing the buffer font size; `ctrl->` and `ctrl-<` still do.
- `cmd-t` pulls instead of opening project symbols; `cmd-o`, `cmd-alt-o` and `cmd-shift-o` still open pickers.
- `cmd-n` no longer opens project symbols; in the project panel it still creates a file.
- `alt-left`, `alt-right` and their shift variants move by word instead of subword.
- `alt-tab` and `alt-shift-tab` switch panes when no edit prediction is shown.
- `ctrl-d`, `ctrl-shift-d` and `ctrl-alt-d` start debugging instead of deleting.
- `ctrl-0` to `ctrl-9` no longer switch tabs; `ctrl-left` and `ctrl-right` do.
- `f12` and `shift-f12` do nothing instead of going to a definition or an implementation.
- `cmd-shift-f8` opens the debug panel instead of jumping to the previous hunk.
- `cmd-b`, `cmd-alt-b` and `cmd-shift-b` no longer toggle docks outside editors.
- `cmd-shift-enter` completes the statement instead of starting a line above; `cmd-alt-enter` still does.
- `ctrl-t` lists the refactorings instead of transposing characters.
- `shift shift` opens Search Everywhere instead of the command palette; `cmd-shift-a` still does.
- Linux and Windows: `ctrl-q` no longer quits, `ctrl-shift-w` no longer closes the window, `ctrl-shift-p` and `f1` no longer open the command palette, `f11` toggles a bookmark instead of switching to full screen, `alt-left` and `alt-right` switch tabs instead of moving by subword, `ctrl-shift-enter` completes the statement instead of starting a line below (`shift-enter` still does), `ctrl-alt-shift-t` lists refactorings.

## Verifying

```sh
cargo test --locked -p gpui_platform -p zed --features gpui_platform/runtime_shaders --bin zed jetbrains
```

The test loads the default keymap and the overlay of each platform with the metadata the application gives them and compares the candidate list of each row. To check a new row, add it to the table with an empty list, read the resolved order from the failure, and keep it only when the first action is the intended one and every later action is one this record keeps. `test_search_everywhere_tab_switches_category` next to it pins `tab` and `shift-tab` in Search Everywhere on every platform.

What the three added actions do is pinned next to their code: `crates/command_palette/src/search_everywhere.rs`, `crates/editor/src/statement_completion.rs` and `crates/editor/src/code_actions.rs`.

## Deferred

IDEA shortcuts with no Zed action, in the order a developer is likely to miss them:

1. What the three added actions leave out: braces for `if`, `for` and function headers, the comma of a match arm and a closing quote in Complete Current Statement; classes, text, recent actions and results grouped by kind in Search Everywhere; Rename, Change Signature and Move and the numbers of the popup in Refactor This.
2. Extract and introduce (`cmd-alt-m`, `cmd-alt-v`, `cmd-alt-p`, `cmd-alt-f`, `cmd-alt-c`, `cmd-alt-shift-a`, `cmd-alt-shift-p`), Inline, Change Signature (`cmd-f6`, `cmd-shift-f6`), Safe Delete, Generate, Surround With templates, Unwrap (`cmd-shift-delete`).
3. Recent Files as a recency list (`cmd-e`), Recent Locations (`cmd-shift-e`), Recent Changes as a list of states (`alt-shift-c` opens the file history instead), New Scratch File (`cmd-shift-n`), Go to Test (`cmd-shift-t`), Go to Super Method (`cmd-u`), Go to Related Symbol (`ctrl-cmd-up`), Highlight Usages in File (`cmd-shift-f7`), Find Usages in File (`cmd-f7`), Show File Path (`cmd-alt-f12`), navigation history that scrolls to the edit first (`shift-cmd-backspace`).
4. Clipboard history and paste from history (`cmd-shift-v`), paste as plain text (`cmd-alt-shift-v`), column selection mode (`cmd-shift-8`), numbered bookmarks (`ctrl-shift-1` to `ctrl-shift-9`, `ctrl-0` to `ctrl-9`), bookmarks window (`cmd-2`), Find window (`cmd-3`), Services window (`cmd-8`), mnemonic bookmarks with a chooser (`alt-cmd-f3`).
5. Reformat of the selected fragment only, Reformat dialog (`cmd-alt-shift-l`), Split Line without indentation, statement instead of line movement, Surround With templates behind `cmd-alt-t`.
6. Debugger: Evaluate Expression (`alt-f8`), Quick Evaluate (`cmd-alt-f8`), Show Execution Point (`alt-f10`), View Breakpoints as a list (`cmd-shift-f8` focuses the panel), Attach to Process (`alt-shift-f5`), Force and Smart step variants, Run to Class (`ctrl-shift-r`, `ctrl-shift-f10`).
7. VCS: Operations Popup (`ctrl-v`), Commit and Push (`cmd-alt-k`), Amend (`ctrl-alt-m`), rollback of the selected lines in a diff, Accept Left and Right Side in a merge (`cmd-ctrl-left`, `cmd-ctrl-right`), Compare Previous and Next File (`ctrl-shift-left`, `ctrl-shift-right`), Synchronize (`cmd-alt-y`).
8. Tool windows and layout: Project Structure (`cmd-;`), Run and Services windows, maximize tool window (`shift-cmd-'`), jump to the last tool window (`f12`), restore layout (`shift-f12`), Type Hierarchy (`ctrl-h`), Method Hierarchy (`cmd-shift-h`), Live templates (`cmd-j`), navigation bar (`alt-home`), Hippie completion as cyclic words (`alt-/` shows the completion list), code block edges (`cmd-alt-[`, `cmd-alt-]`). Word boundaries: IDEA stops at whole identifiers including underscores; Zed's word actions stop at underscores.
9. Build and rebuild (`cmd-f9`, `cmd-shift-f9`).
10. Undo that first scrolls to the last edit when it is off screen, and only undoes on the next press.
11. Numpad shortcuts for folding and expanding to a level; GPUI cannot name numpad keys.
