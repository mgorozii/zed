# IntelliJ IDEA P0 workflows: design

Three workflows that a developer uses many times a day in IntelliJ IDEA, so that the JetBrains keymaps of this fork can stand in for it: Search Everywhere (double Shift), Complete Current Statement (`cmd-shift-enter`, `ctrl-shift-enter`) and Refactor This (`ctrl-t`, `ctrl-alt-shift-t`). A first version was written without being compiled. This design is the result of reviewing it against IDEA's behavior and against the GPUI code it relies on.

## What IDEA does

- Search Everywhere opens with double Shift and lists the recent files while the query is empty. A query searches files, symbols and actions. `Tab` and `shift-tab` switch to the next and the previous tab (`SearchEverywhere.NextTab` and `SearchEverywhere.PrevTab` in the platform keymap); the tabs are All, Classes, Files, Symbols, Actions. The All tab groups the results by kind.
- Complete Current Statement: "most of the time it will simply add a semi-colon to the end of the code", it adds the braces of `for` and `if` blocks, and "even if the IDE doesn't need to add any more code to finish your statement, it's useful to use this shortcut to put the cursor where you next need it".
- Refactor This lists the refactorings that apply at the caret or selection. The popup opens also when there is nothing to offer.
- A lone Shift produces a keystroke only when no other key was pressed while Shift was held, so typing two capital letters cannot open Search Everywhere. GPUI requires the second Shift within a second.

## Search Everywhere

`command_palette::SearchEverywhere` toggles `SearchEverywhereModal` in the `command_palette` crate, next to the picker for actions. The JetBrains keymaps bind it to `shift shift` in the workspace; every base keymap reaches it through the command palette.

- **Categories.** All, Files, Symbols and Actions, kept as state of the picker delegate. `command_palette::CycleSearchEverywhereCategory` (`backwards: bool`) moves to the next or previous category and searches again with the same query. Tab and Shift+Tab are bound in the specific overrides, which apply to every base keymap, because the context `SearchEverywhere > Picker > Editor` exists only inside this picker. Four buttons in the search bar switch directly; the active one is highlighted. The buttons live in the search bar because the picker draws its header only while there are results.
- **Empty query.** The recent files of the workspace, most recent first, whatever the category.
- **Matching.** The repository's fuzzy matcher, as the command palette and the file finder use it: `fuzzy_nucleo::match_strings_async` for the humanized and the raw name of every available action (with the command palette's query normalization) and for the names of the symbols, `fuzzy_nucleo::match_fixed_path_set` for the files of the visible worktrees. Results are ordered by score across the three sources, at most 60 per kind. Nucleo accepts a query with spaces for a `snake_case` name, which the first version's hand-written matcher did not.
- **Results over time.** Actions and files are merged together when both are ready, so that the first list is already in its final order. Symbols follow when the language server answers. Every merge keeps the selection on the same target, so that a late result cannot replace the row the user is looking at. Enter therefore does not wait for the language server.
- **Confirm.** Enter restores the previous focus, dismisses the modal, and opens the file, reveals the symbol or dispatches the action. `cmd-enter` does the same in the adjacent pane. Enter with no selected row only dismisses.
- **Rows.** Title, the path or worktree name as detail, and the kind. The worktree name appears only when several worktrees are open.
- **No results.** "No matching files", "No matching symbols", "No matching actions" or "No matches", according to the category; for an empty query in Symbols or Actions, "Type to search".

## Complete Current Statement

`editor::CompleteCurrentStatement`, bound in full editors only, on the line of the newest cursor:

1. A trailing line comment is found with the syntax tree and kept: the punctuation goes in front of it.
2. The statement is the node of the syntax tree that ends at the end of the line and is a statement. It may start on an earlier line, so that the last line of a chain or of a call with several arguments is completed too.
3. If the file parses without errors and the statement is complete, nothing is inserted. Otherwise each suffix of a fixed list (`;`, `);`, `];`, `};`, `));`, …) is tried; the first one with which the whole file parses without errors and the range is exactly one statement wins. Each candidate is parsed incrementally from the previous tree.
4. The suffix replaces the end of the statement, and a newline with the indentation of the statement's first line follows. The cursor lands there, in one undo transaction.

Statements are `let_declaration`, `lexical_declaration`, `variable_declaration`, `local_variable_declaration`, `local_declaration_statement`, `field_declaration`, `declaration`, `expression_statement`, `macro_invocation`, `return_statement`, `throw_statement`, `break_statement`, `continue_statement`, `import_statement`, `export_statement` and `use_declaration`, for Rust, Java, JavaScript, TypeScript, JSX, TSX, C, C++ and C#. In JavaScript and TypeScript a complete statement still gets its semicolon.

The action does nothing, and changes nothing, when the language is not in that list, the buffer is not a plain project file (a diff, a selection, several cursors, an injected language), the file is larger than 1 MiB, the line is a comment or a string, the statement does not end on the line, or another syntax error anywhere in the file prevents the validation. It does not open the braces of `if` and `for`.

## Refactor This

`editor::RefactorThis` asks the language servers of the file for the code actions of kind `refactor` for the newest selection, keeps the enabled ones whose kind is `refactor` or below it, and shows them in the existing code-actions menu at the cursor. A second press closes the menu. It uses `hide_context_menu`, so that a completions menu it replaces is cleaned up like by any other handler.

A response that arrives after the selection, the buffer or the focus changed is dropped. When the response is still current and offers nothing, the workspace shows the toast "No refactorings available": IDEA opens its popup in that case too, and silence would read as an unbound key. Rename, Change Signature and Move are not LSP code actions and are not listed.

## Keymaps

| Key | macOS | Linux and Windows | Before |
|---|---|---|---|
| `shift shift` | `command_palette::SearchEverywhere` | same | the command palette |
| `cmd-shift-enter`, `ctrl-shift-enter` | `editor::CompleteCurrentStatement` | same | a new line above |
| `ctrl-t`, `ctrl-alt-shift-t` | `editor::RefactorThis` | same | transpose characters; nothing |
| `tab`, `shift-tab` in Search Everywhere | `command_palette::CycleSearchEverywhereCategory` | same | Zed's picker keys |

A base binding on the focused editor outranks every default that ends at the same editor, whatever context it names. Complete Current Statement is therefore bound with the contexts excluded that have their own `cmd-shift-enter` action in the default keymap: the agent thread, the inline assistant, diffs, the commit editor, notebooks and the rate-predictions modal, and on Linux and Windows Jupyter cells. Without them, `agent::SendImmediately`, `git::Amend` and `notebook::RunAll` would stop working. Refactor This has no such conflict.

## Alternatives

- **`f:` `s:` `a:` query prefixes** for the categories, as the first version had: not IDEA, the state hides in the text, and Tab had to rewrite the input. Dropped.
- **A hand-written score** (exact, prefix, substring, subsequence): "statement completion" did not find `statement_completion.rs`, and the ranking differed from every other picker. Dropped.
- **One task for files and symbols**, so that Enter waits for the language server: a slow server delayed Enter and the confirmed row could differ from the one on screen. Dropped.
- **Grouping by kind in All**, as IDEA does: the weakest file match would still precede the best action. Deferred; the kind label marks every row.
- **Falling back to a new line above** when Complete Current Statement cannot act: inside an unfinished call that would insert a line where nobody expects one. Dropped; the key does nothing instead.

## Tests

- `crates/zed/src/zed.rs`: rows of `test_jetbrains_keymap_matches_intellij_idea` for the three shortcuts, for the contexts that must keep their own actions, and for `tab` in Search Everywhere on every platform.
- `crates/command_palette/src/search_everywhere.rs`: the picker with a project of fake files and a fake language server: recent files for an empty query, a query with spaces, categories switched by Tab, Shift+Tab and the buttons, Enter while the symbol request is pending, the selection kept across a late merge, a stale response ignored, and each kind of target confirmed.
- `crates/editor/src/statement_completion.rs`: Rust and TypeScript statements, including multi-line ones and trailing comments, the languages and states that leave the buffer alone, and undo.
- `crates/editor/src/code_actions.rs`: the kind filter, the request, the menu, the toggle, a stale response and the toast.

## Later

Braces for `if` and `for` in Complete Current Statement; more languages; Refactor This with Rename, Change Signature and Move and the numbers of the popup; Search Everywhere with classes and text, match highlighting, recent actions, and results grouped by kind.
