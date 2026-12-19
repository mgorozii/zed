# JetBrains keymap parity with IntelliJ IDEA: design

## Goal

A developer who uses IntelliJ IDEA on macOS with default settings (keymap scheme `macOS`, "Use CamelHumps words" off) sets `"base_keymap": "JetBrains"` in this Zed fork and works without relearning keys: every IDEA shortcut either does what IDEA does with it or does nothing. No IDEA shortcut runs an unrelated action.

Second target: on Linux and Windows, where one overlay file serves both systems, the IDEA shortcuts of the Windows keymap that exist on all systems get the same treatment.

## Scope

- `assets/keymaps/macos/jetbrains.json`: reworked against the complete default macOS keymap of IntelliJ IDEA 2026.1.
- `assets/keymaps/linux/jetbrains.json`: the rows whose IDEA shortcut is the same in the Windows keymap.
- `crates/zed/src/zed.rs`: one resolution test per platform that pins the candidate list of every changed key; the VS Code rows and the temporary dump test are removed.
- `docs/keymap-compatibility/README.md`: rewritten as the parity record for IDEA. The inventory generator and `bindings.tsv` are removed: a flattened copy of nine keymap files that goes stale with every upstream keymap change and is checked by nothing.
- `docs/src/key-bindings.md`, `docs/src/migrate/{intellij,webstorm,pycharm,rustrover}.md`: the sentence about subword navigation on macOS.

Not covered, by decision of the repository owner: VS Code parity. The changes to `assets/keymaps/{macos,linux}/vscode.json` and the editor actions for VS Code's line comments are restored from `main`. Search Everywhere, Complete Current Statement and Refactor This stay in the stacked branch.

## Reference

IDEA builds its macOS keymap at run time, so the reference was extracted from the installed application (1,481 jars):

- `keymaps/$default.xml` plus every `<keyboard-shortcut>` in plugin descriptors without a `keymap` attribute is the parent keymap, which is also the Windows keymap.
- `keymaps/Mac OS X 10.5+.xml` holds the macOS scheme's own shortcuts. An action with shortcuts there uses them as written; every other action inherits the parent shortcut with Control and Command swapped (`MacOSDefaultKeymap`).

This gives 441 shortcuts for macOS and 401 for Windows. The help page "IntelliJ IDEA's top keyboard shortcuts" agrees where both list a key.

## Rules for each IDEA shortcut

1. Zed has an action with the same intent: bind it.
2. Zed has no such action and the Zed default runs an unrelated action: remove the binding, so the key does nothing.
3. Zed has no such action and nothing unrelated is bound: leave the key.
4. When Zed only approximates the IDEA action, the closest Zed action is bound and the row is marked partial in the parity record.
5. Shortcuts of the legacy keymaps that IDEA still lists next to the current ones are ignored when the current one is bound: F3 is Toggle Bookmark, not Find Next; Find Next is `cmd-g`.
6. Shortcuts that IDEA does not bind keep the Zed default, except inside terminals, which keep their own keys for anything they send to the shell.
7. On macOS a keystroke is spelled the way GPUI reports the key. A shifted letter keeps the shift modifier (`cmd-shift-a`); a shifted punctuation or digit key is reported as the resulting character without shift (`cmd-_` for Shift-Command-Minus, `cmd-{` for Shift-Command-LeftBracket, `cmd-!` for Shift-Command-1, `cmd-?` for Shift-Command-Slash). `cmd-shift-[` never matches a key on a US keyboard.

## How GPUI picks a binding

Candidates are sorted by depth of the matched context, then by insertion order (defaults, then base keymap, then user keymap). A binding without context has the depth of the whole stack, so it ties with a binding whose context is the focused element and loses against a base binding added later. Consequences used below:

- A base binding on the focused context beats every default for that element and for its ancestors.
- A base binding on an ancestor loses to a default without context, so keys that have such a default (`cmd-=`, `cmd-+`, `cmd--`, `cmd-up`, `cmd-down`, `cmd-enter`, `cmd-shift-c`, `f4`) are bound on the focused context.
- A base binding on `Workspace` loses to every default that names a deeper context. This orders a fallback behind an existing binding: `cmd-g` resolves to `search::SelectNextMatch` (default, `Pane`) and only then to the document highlight action added here.
- `null` removes every base and default candidate for the key that ranks below it, in every stack that contains its context. It is used for rule 2 and placed in the context of the default it removes.
- `unbind` removes one named action for one key. It is used when the intended action can go unhandled (no debug session, read-only project) and a default would then run: `cmd-f2`, `cmd-alt-r`, `cmd-shift-c`, `cmd-shift-k`, `f4`.
- Sections with `null` or `unbind` set `"use_key_equivalents": true`, as the default sections do, or the default survives on non-QWERTY layouts.

## Changes on macOS

Contexts: "Editor" rows apply to all editors; "full" means `Editor && mode == full`; "not agent" means `Editor && !AgentPanel`, so the agent panel keeps its own shortcuts for message editors.

### Editor: rebound

| Keys | IDEA action | Zed action | Before |
|---|---|---|---|
| `cmd-shift-up`, `cmd-shift-down` | Move Statement Up / Down | `editor::MoveLineUp`, `editor::MoveLineDown` (partial: moves a line) | selected to the start or end of the file |
| `cmd-up`, `cmd-down` | Scroll Up / Down | `editor::LineUp`, `editor::LineDown` | moved the caret to the start or end of the file |
| `cmd-=` | Expand | `editor::UnfoldLines` (partial) | increased the buffer font size |
| `cmd-+` | Expand All | `editor::UnfoldAll` | increased the buffer font size |
| `cmd-_`, `cmd--` | Collapse All, Collapse | `editor::FoldAll`, `editor::Fold` | decreased the buffer font size, folded |
| `cmd->` | Collapse Code Block | `editor::Fold` | nothing |
| `cmd-.` | Fold Selection | `editor::FoldSelectedRanges` | opened code actions |
| `cmd-f8` | Toggle Line Breakpoint | `editor::ToggleBreakpoint` | jumped to the next hunk |
| `ctrl-shift-up`, `ctrl-shift-down` | Previous / Next Method | `editor::GoToPreviousSymbol`, `editor::GoToNextSymbol` (partial) | selected to the start or end of a paragraph |
| `cmd-shift-pageup`, `cmd-shift-pagedown` | Caret to Page Top / Bottom with Selection | `editor::SelectPageUp`, `editor::SelectPageDown` | nothing |
| `cmd-alt-up`, `cmd-alt-down`, `ctrl-alt-up`, `ctrl-alt-down` | Previous / Next Occurrence | `editor::GoToPreviousDocumentHighlight`, `editor::GoToNextDocumentHighlight` | added a caret above or below; nothing |
| `ctrl-alt-i` | Auto-Indent Lines | `editor::AutoIndent` | nothing |
| `ctrl-shift-q` | Context Info | `editor::ShowSignatureHelp` | nothing |
| `ctrl-shift-space`, `ctrl-alt-space` | Type-Matching Completion, Second Basic Completion | `editor::ShowCompletions` (partial) | word completions only; nothing |
| `cmd-enter` (full) | Split Line | `editor::Newline` (partial: indents) | inserted a line below without splitting |
| `cmd-y`, `alt-space`, `ctrl-shift-p`, `cmd-f1`, `ctrl-j` | Quick Definition, Expression Type Info, Error Description, Quick Documentation | `editor::Hover` (partial, full for `ctrl-j`) | staged the file and went to the next; selected up; joined lines |
| `f3`, `alt-f3`, `cmd-f3` | Toggle Bookmark, with Mnemonic, Show All Bookmarks | `editor::ToggleBookmark`, `editor::ToggleBookmarkWithLabel`, `editor::ViewBookmarks` | nothing |
| `cmd-alt-t` | Surround With | `editor::ToggleCodeActions` (partial) | closed all other tabs |
| `cmd-g`, `cmd-shift-g` (bar closed; bound on `Workspace`) | Find Next / Previous | `editor::GoToNextDocumentHighlight`, `editor::GoToPreviousDocumentHighlight` | nothing |
| `cmd-shift-c` | Copy Paths | `workspace::CopyPath`, on `Editor` and on `Workspace` | focused the collaboration panel |
| `cmd-alt-shift-c` (Editor) | Copy Reference | `workspace::CopyRelativePath` (partial: no line number) | nothing |
| `ctrl-shift-b` | Go to Type Declaration | `editor::GoToTypeDefinition` | selected left |
| `cmd-?` | Comment with Block Comment | `editor::ToggleBlockComments` | nothing |
| `cmd-alt-;` | Emoji and Symbols | `editor::ShowCharacterPalette` | focused the workspace sidebar |
| `ctrl-d`, `cmd-alt-d` | Debug, Debug with Options | `debugger::Start` (partial: task picker) | deleted a character, a subword |
| `alt-left`, `alt-right`, `alt-shift-left`, `alt-shift-right`, `ctrl-alt-b`, `ctrl-alt-f` | Previous / Next Word, with selection | Zed default: `editor::MoveToPreviousWordStart`, `MoveToNextWordEnd`, `SelectToPreviousWordStart`, `SelectToNextWordEnd` | moved and selected by subword |

The subword bindings were removed instead of replaced. Upstream added them in zed-industries/zed#51540 for IDEA's "Use CamelHumps words" option, which is off by default; IDEA then stops at whole identifiers and its default caret stops ("Jump to current word boundaries") are the ones of Zed's word actions. Zed still stops at underscores, which IDEA does not: deferred, item 8.

### Editor: does nothing

| Keys | IDEA action | Zed action removed |
|---|---|---|
| `cmd-;` | Project Structure | `editor::ToggleLineNumbers` |
| `cmd-alt-f12` | Show File Path | `editor::GoToTypeDefinitionSplit` |
| `cmd-alt-[`, `cmd-alt-]` | Move Caret to Code Block Start / End | `editor::Fold`, `editor::UnfoldLines` |
| `alt-shift-o` | Show Options Popup for In-Place Refactoring | `editor::OrganizeImports` (removed; `ctrl-alt-o` keeps it) |
| `cmd-alt-c` | Introduce Constant | `search::ToggleCaseSensitive` |
| `cmd-delete` | Safe Delete | `editor::DeleteToEndOfLine` |
| `cmd-n` (not agent) | Generate | `workspace::NewFile` |
| `cmd-u` | Go to Super Method | `editor::UndoSelection` |
| `cmd-ctrl-left`, `cmd-ctrl-right`, `cmd-ctrl-up`, `ctrl-shift-left`, `ctrl-shift-right` | Accept Right / Left Side, Related Symbol, Previous / Next Editor Tab | `editor::SelectSmallerSyntaxNode`, `SelectLargerSyntaxNode`, `SelectPreviousSyntaxNode` |
| `ctrl-h` | Type Hierarchy | `editor::Backspace` |
| `ctrl-v` | VCS Operations Popup | `editor::MovePageDown` |
| `f12`, `shift-f12` | Jump to Last Tool Window, Restore Current Layout | `editor::GoToDefinition`, `editor::GoToImplementation` |
| `cmd-shift-f8` | View Breakpoints | `editor::GoToPreviousHunk` |
| `cmd-alt-y` (Editor unbind, Workspace null) | Synchronize | `git::ToggleStaged`, `workspace::ToggleAllDocks` |
| `cmd-alt-f` (no context) | Introduce Field | `text_finder::Toggle` |

### Workspace and panels

| Keys | Context | IDEA action | Zed action | Before |
|---|---|---|---|---|
| `cmd-t` | Workspace | Update Project | `git::Pull` (partial: no dialog) | opened project symbols |
| `cmd-n` | Workspace | New / Generate | binding removed; `project_panel::NewFile` in the project panel is the default | opened project symbols |
| `cmd-9` | none | Version Control window | `git_panel::ToggleFocus`; `workspace::CloseActiveDock` inside the panel | resized a pane |
| `cmd-4` | none | Run window | `terminal_panel::ToggleFocus` (partial); `workspace::CloseActiveDock` inside the terminal | resized a pane |
| `cmd-2`, `cmd-3`, `cmd-8` | Workspace, Pane | Bookmarks, Find, Services windows | nothing | activated a pane |
| `cmd-!` | none | AI Assistant window | `agent::ToggleFocus` | nothing |
| `cmd-[`, `cmd-]`, `cmd-alt-left`, `cmd-alt-right` | Workspace | Back / Forward | `pane::GoBack`, `pane::GoForward` | worked only inside an editor |
| `alt-f1` | Workspace | Select In | `pane::RevealInProjectPanel` (partial) | nothing |
| `ctrl-r` | Workspace | Run | `task::Spawn` (partial: picker each time) | opened recent projects |
| `cmd-f2` | none | Stop | `debugger::Stop`; `unbind` `editor::SelectAllMatches` | selected all matches when no session ran |
| `cmd-alt-r` | none | Resume Program | `debugger::Continue`; `unbind` `task::Rerun` | reran a task when no session ran |
| `alt-f9` | none | Run to Cursor | `debugger::RunToCursor` | nothing |
| `f4` | ProjectPanel; Dock | Jump to Source | `project_panel::OpenPermanent`; `editor::ToggleFocus` (partial); `unbind` `debugger::Start` | started debugging |
| ``cmd-` `` | none | Activate Next Window | `workspace::ActivateNextWindow` | nothing |
| `alt-tab`, `alt-shift-tab` | `Editor && !edit_prediction`; Workspace | Next / Previous Splitter | `workspace::ActivateNextPane`, `workspace::ActivatePreviousPane` | showed or accepted an edit prediction |
| `ctrl-alt-n` | ProjectPanel | New in This Directory | `project_panel::NewFile` | nothing |
| `cmd-r` | Workspace null | Replace | `workspace::ToggleRightDock` outside editors | toggled the right dock |
| ``ctrl-` `` | Workspace null | Quick Switch Scheme | `terminal_panel::Toggle` | toggled the terminal |
| `cmd-j` | Workspace null; base binding removed | Insert Live Template | `editor::Hover`, `workspace::ToggleBottomDock` | hovered, toggled the bottom dock |
| `cmd-shift-e` | Workspace, Editor null | Recent Locations | `project_panel::ToggleFocus`, `pane::RevealInProjectPanel` | toggled the project panel |
| `cmd-shift-t` | Workspace null | Go to Test | `pane::ReopenClosedItem` | reopened a closed tab |
| `cmd-shift-n` | Workspace null; base bindings removed | New Scratch File | `file_finder::Toggle`, `workspace::NewWindow` | opened the file finder |
| `cmd-shift-h` | Workspace, Pane null | Method Hierarchy | `search::ToggleReplace`, `pane::DeploySearch` | toggled or deployed search with replace |
| `cmd-shift-m` | Workspace null | Move to Another Changelist | `diagnostics::Deploy` | opened the diagnostics |
| `cmd-f6` | Workspace null | Change Signature | `workspace::FocusNextPart` | moved focus to the next part |
| `cmd-alt-;`, `cmd-alt-j` | Workspace null | Emoji and Symbols, Surround with Live Template | `multi_workspace::FocusWorkspaceSidebar`, `ToggleWorkspaceSidebar` | toggled the workspace sidebar |
| `ctrl-0` to `ctrl-9` | Pane null | Go to Bookmark n | `pane::ActivateItem`, `pane::ActivateLastItem` | activated the n-th tab |

With a visible edit prediction, `alt-tab` keeps Zed's accept and previous-prediction bindings.

### Kept although IDEA binds the key

- `cmd-e` opens the file finder: IDEA's Recent Files is a recency list; deferred, item 3.
- `cmd-o` opens project symbols: IDEA's Go to Class; the nearest picker.
- `cmd-shift-i` formats: IDEA binds Maven and Gradle refresh there.
- `cmd-shift-x` opens extensions: IDEA binds a code-review comment there.
- `f5` reruns the debugger, `shift-f5` stops it, `f6` pauses it: IDEA binds Copy and Move file there and has no shortcut for rerun or pause.
- `cmd-ctrl-down` extends the selection by syntax node: IDEA leaves it free.

### Removed from this keymap

`ctrl-shift-[`, `ctrl-shift-]` in `Pane`: dead spellings of `cmd-{`, `cmd-}`, which are bound next to them.

## Linux and Windows

Same rules against the Windows keymap of IDEA, for the rows whose shortcut is the same as on macOS: Move Statement (`ctrl-shift-up`, `ctrl-shift-down`), Scroll (`ctrl-up`, `ctrl-down`), expand and collapse all (`ctrl-+`, `ctrl--`, `ctrl-shift-+`, `ctrl-shift--`), toggle breakpoint (`ctrl-f8`, bound), page selection (`ctrl-shift-pageup`, `ctrl-shift-pagedown`), previous and next occurrence (`ctrl-alt-up`, `ctrl-alt-down`), auto-indent (`ctrl-alt-i`), context info (`ctrl-shift-p`), type-matching completion (`ctrl-shift-space`), surround with (`ctrl-alt-t`), bookmarks (`f3`, `ctrl-f3`, `shift-f11`), find next and previous outside the bar (`ctrl-l`, `shift-f3`), copy paths (`ctrl-shift-c`), go to type declaration (`ctrl-shift-b`), update project (`ctrl-t`), run to cursor (`alt-f9`), run window (`alt-4`), AI Assistant window (`alt-shift-1`), new in this directory (`ctrl-alt-n`), and the rule 2 rows whose defaults exist on these systems. Each row is checked against `windows-index.txt` before it is written; rows whose IDEA shortcut differs are listed in the README backlog.

## Tests

`test_jetbrains_keymap_matches_intellij_idea` in `crates/zed/src/zed.rs`, next to the existing keymap tests. One table per platform with rows of `(keystroke, focus context, candidates in order)`. For each row the candidates returned by `base_keymap_bindings_for` with the platform's default keymap and overlay must equal the listed action names. Every action name in the tables must be registered in the test application, so a misspelled name fails instead of passing by absence.

Focus contexts, as the application builds them: `Workspace`, `Workspace > Pane`, `Workspace > Pane > Editor mode=full`, `Workspace > Pane > Editor mode=full showing_completions=true`, `Workspace > Pane > Editor mode=full > BufferSearchBar > Editor`, `Workspace > Dock > ProjectPanel`, `Workspace > Dock > GitPanel`, `Workspace > Dock > GitPanel CommitEditor > Editor`, `Workspace > Dock > Terminal`, `Workspace > Dock > DebugPanel`, `Workspace > Dock > Diagnostics`.

`test_jetbrains_keymap_has_no_dead_shift_bindings` loads `keymaps/macos/jetbrains.json` and rejects every keystroke that combines shift with a key that is neither a letter nor a named key (rule 7).

The existing tests stay: `test_jetbrains_shift_escape_closes_active_dock`, the first IDEA batch (`cmd-alt-/`, `ctrl-cmd-g`, `f1`, `cmd-s`, `cmd-{`, `cmd-}`) and the two-step chord test. The VS Code rows and `dump_jetbrains` leave.

The tests prove which actions a key resolves to. The actions themselves are covered by the tests of their crates; real keyboard events are not produced in tests.

## Documentation and pull request

- `docs/keymap-compatibility/README.md`: sources, rules, the tables above, what is kept and why, the validation commands, and the backlog keyed by IDEA action.
- Pull request title `Match the JetBrains keymap to IntelliJ IDEA defaults`. The release notes list what users of the previous JetBrains keymap lose: `cmd-up` and `cmd-down` no longer jump to the start or end of the file, `cmd-t` pulls instead of opening symbols, `cmd-n` no longer opens symbols, `ctrl-d` starts a debug session instead of deleting, `alt-tab` switches panes when no edit prediction is shown, `alt-left` and `alt-right` move by word.

## Deferred

IDEA shortcuts with no Zed action, in the order a developer is likely to miss them:

1. Search Everywhere (`shift shift`), Complete Current Statement (`cmd-shift-enter`), Refactor This (`ctrl-t`): the stacked branch.
2. Extract and introduce (`cmd-alt-m`, `cmd-alt-v`, `cmd-alt-p`, `cmd-alt-f`, `cmd-alt-c`, `cmd-alt-shift-a`, `cmd-alt-shift-p`), Inline (`cmd-alt-n`), Change Signature (`cmd-f6`, `cmd-shift-f6`), Safe Delete (`cmd-delete`), Generate (`cmd-n` in an editor), Surround With templates, Unwrap (`cmd-shift-delete`).
3. Recent Files as a recency list (`cmd-e`), Recent Locations (`cmd-shift-e`), Recent Changes (`alt-shift-c`), New Scratch File (`cmd-shift-n`), Go to Test (`cmd-shift-t`), Go to Super Method (`cmd-u`), Go to Related Symbol (`ctrl-cmd-up`), Highlight Usages in File (`cmd-shift-f7`), Find Usages in File (`cmd-f7`), Show File Path (`cmd-alt-f12`), Jump to Last Edit (`shift-f3`, legacy).
4. Clipboard history and paste from history (`cmd-shift-v`), paste as plain text (`cmd-alt-shift-v`), column selection mode (`cmd-shift-8`), carets by double Option and an arrow, numbered bookmarks (`ctrl-shift-1` to `ctrl-shift-9`, `ctrl-0` to `ctrl-9`), bookmarks window (`cmd-2`), Find window (`cmd-3`), Services window (`cmd-8`), Mnemonic bookmarks (`alt-cmd-f3`).
5. Reformat of the selected fragment only, Reformat dialog (`cmd-alt-shift-l`), Join Lines as Fill Paragraph in comments, Split Line without indentation, statement instead of line movement.
6. Debugger: Evaluate Expression (`alt-f8`), Quick Evaluate (`cmd-alt-f8`), Show Execution Point (`alt-f10`), View Breakpoints (`cmd-shift-f8`), Attach to Process (`alt-shift-f5`), Force and Smart step variants, Run to Class (`ctrl-shift-r`, `ctrl-shift-f10`).
7. VCS: Operations Popup (`ctrl-v`), Commit and Push (`cmd-alt-k`), Amend (`ctrl-alt-m`), rollback of the selected lines in a diff, Accept Left and Right Side in a merge (`cmd-ctrl-left`, `cmd-ctrl-right`), Compare Previous and Next File (`ctrl-shift-left`, `ctrl-shift-right`).
8. Tool windows and layout: Project Structure (`cmd-;`), Run and Services windows, maximize tool window (`shift-cmd-'`), jump to the last tool window (`f12`), restore layout (`shift-f12`), Type Hierarchy (`ctrl-h`), Method Hierarchy (`cmd-shift-h`), Live templates (`cmd-j`), navigation bar (`alt-home`), Hippie completion (`alt-/`), code block edges (`cmd-alt-[`, `cmd-alt-]`). Word boundaries: IDEA stops at whole identifiers including underscores; Zed's word actions stop at underscores.
9. Build and rebuild (`cmd-f9`, `cmd-shift-f9`).
10. Undo that first scrolls to the last edit when it is off screen, and only undoes on the next press.
11. Numpad shortcuts for folding and expanding to a level; GPUI cannot name numpad keys.
