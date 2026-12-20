# IntelliJ IDEA P0 workflows: design

Three workflows that a developer uses many times a day in IntelliJ IDEA, so that the JetBrains keymaps of this fork can stand in for it: Search Everywhere (double Shift), Complete Current Statement (`cmd-shift-enter`, `ctrl-shift-enter`) and Refactor This (`ctrl-t`, `ctrl-alt-shift-t`). A first version was written without being compiled. This design is the result of reviewing it against IDEA's behavior and against the GPUI code it relies on.

## What IDEA does

- Search Everywhere opens with double Shift and lists the recent files while the query is empty. A query searches files, symbols and actions. `Tab` and `shift-tab` switch to the next and the previous tab (`SearchEverywhere.NextTab` and `SearchEverywhere.PrevTab` in the platform keymap); the tabs are All, Classes, Files, Symbols, Actions. The All tab groups the results by kind.
- Complete Current Statement: "most of the time it will simply add a semi-colon to the end of the code", it adds the braces of `for` and `if` blocks, and "even if the IDE doesn't need to add any more code to finish your statement, it's useful to use this shortcut to put the cursor where you next need it". Its processor (`SmartEnterProcessorWithFixers`, and the Rust plug-in's `RsSmartEnterProcessor`) works in two ways: a statement that it had to fix keeps the caret at its end, and a statement that needed nothing runs Start New Line. Its tests read `f(` → `f();/*caret*/`, `foo(bar(1);` → `foo(bar(1));` and `type Foo = i32;` → a new line below.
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

`editor::CompleteCurrentStatement`, bound in full editors only, on the line of the newest cursor. It follows IDEA's processor: a statement that it has to fix keeps the caret at its end, and a statement that needs nothing runs Start New Line, which is `editor::NewlineBelow` (Shift+Enter) in the JetBrains keymaps.

1. The code of the line ends before a trailing comment and before a semicolon that does not directly follow it. The comment is found in the text, because the tree does not hold together around an error; a wrong guess only makes every candidate fail.
2. The statement is the outermost node of the tree that ends at the end of the code and is a statement: a macro call inside a `let` is a statement of its own in the tree. It may start on an earlier line, so the last line of a call with several lines is completed too.
3. The statement is complete when it and everything between it and the statement around it parse without errors. A block that is still open around it (the usual state while writing, since Zed does not close braces) and an error anywhere else do not count. A complete statement gets a semicolon in front of the comment in JavaScript and TypeScript; otherwise the action starts a new line below.
4. Otherwise each candidate is tried in front of the comment and of the semicolon: closers with a semicolon (`;`, `);`, `];`, `};`, `));`, …, up to two closers), and first the closers that the brackets of the line leave open, however many. A candidate wins when the statement then parses without errors, starts before the end of the line's code (a candidate must not close the block around the statement and leave the semicolon on its own), and nothing that does not parse follows it, except the missing end of a block around it. Each candidate is parsed incrementally from the previous tree. The caret lands right after what was inserted, in one undo transaction.
5. A line followed by a more indented line is not repaired: the statement goes on there and ends on one of the following lines.
6. In Rust an expression statement that is the last one of its block gets its closers but no semicolon, which would take the value of the block away. IDEA adds one. This is the one deliberate difference.

Statements are `let_declaration`, `lexical_declaration`, `variable_declaration`, `local_variable_declaration`, `local_declaration_statement`, `field_declaration`, `declaration`, `expression_statement`, `macro_invocation`, `return_statement`, `throw_statement`, `break_statement`, `continue_statement`, `import_statement`, `export_statement` and `use_declaration`, for Rust, Java, JavaScript, TypeScript, JSX, TSX, C, C++ and C#. The kinds of Java, C++ and C# come from the grammars' node lists; they are not exercised by the tests, whose grammars are Rust, TypeScript and C.

The action changes nothing when the language is not in that list, the buffer is not a plain project file (a diff, a selection, several cursors, an injected language), the file is larger than 1 MiB, the line is longer than 1 KiB, or the statement cannot be repaired (a value still missing, an unterminated string, a later statement that does not parse). On a blank line, on a comment and on a line that ends with `{` or `}` it starts a new line, as IDEA does. It does not open the braces of `if` and `for`, close a string, or add the comma of a match arm.

A line that no candidate repairs costs the most: the file is parsed once and then once more per candidate, 18 at most. Measured in a release build with 17 parses, that takes 14 ms in a file of 64 KiB, 50 ms in one function of 256 KiB and 270 ms in one function of 1 MiB; a file of many small functions of 1 MiB takes 106 ms.

## Refactor This

`editor::RefactorThis` asks the language servers of the file for the code actions of kind `refactor` for the newest selection. The project leaves out the actions of other kinds, as it does for every request with a filter, so only a command and a disabled action have to be left out here; the rest is shown in the existing code-actions menu at the cursor. A second press closes the menu, and every press cancels the request of the previous one, so that its late answer cannot open a menu. It uses `hide_context_menu`, so that a completions menu it replaces is cleaned up like by any other handler.

An answer that arrives after the selection, the buffer or the focus changed, or after another menu opened, is dropped. When the answer is still current and offers nothing, the workspace shows the toast "No refactorings available": IDEA opens its popup in that case too, and silence would read as an unbound key. Rename, Change Signature and Move are not LSP code actions and are not listed.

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
- **A newline after the inserted punctuation**, as the first version had: IDEA leaves the caret after the semicolon, and a new line is one Enter away. Dropped.
- **A candidate accepted only when the whole file parses**: Zed does not close braces, so the block is still open while its lines are written and nothing would be accepted there. The statement has to parse; the missing end of the block around it is tolerated.
- **The `MISSING` nodes of the tree as the list of what to add**: tree-sitter turns `let x = foo(1` into one error node that has no call in it, so the nodes name nothing. Candidates are tried and checked by parsing instead.
- **A semicolon on every Rust statement, as IDEA does**: on the last expression of a block it turns a function that returns a value into one that returns `()`. The expression keeps its value.
- **The kind of each code action checked again in Refactor This**: the project filters every answer by the kinds of the request. Dropped.
- **Falling back to a new line above** when Complete Current Statement cannot act: inside an unfinished call that would insert a line where nobody expects one. Dropped; the key does nothing instead.

## Tests

- `crates/zed/src/zed.rs`: rows of `test_jetbrains_keymap_matches_intellij_idea` for the three shortcuts, for the contexts that must keep their own actions, and for `tab` in Search Everywhere on every platform.
- `crates/command_palette/src/search_everywhere.rs`: the picker with a project of fake files and a fake language server: recent files for an empty query, a query with spaces, categories switched by Tab, Shift+Tab and the buttons, Enter while the symbol request is pending, the selection kept across a late merge, a stale response ignored, and each kind of target confirmed.
- `crates/editor/src/statement_completion.rs`: Rust, TypeScript and C. The punctuation and where it goes (in front of a comment and of a semicolon, after a statement of several lines, in a block that is still open), the lines that start a new line (complete statements, blank lines, comments, brackets), the block result kept, the lines that change nothing, the limits (a file over 64 KiB, a file over 1 MiB, a long line, multibyte text before the caret), and through the editor the caret, undo and a selection.
- `crates/editor/src/code_actions.rs`: the kind of the request, a disabled refactoring left out, the menu and applying an edit, the toggle, a stale answer ignored after the selection moved and after the buffer changed, and the report when nothing is offered.

## Later

Braces for `if` and `for` in Complete Current Statement; more languages; Refactor This with Rename, Change Signature and Move and the numbers of the popup; Search Everywhere with classes and text, match highlighting, recent actions, and results grouped by kind.
