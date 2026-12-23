# IDEA P0 workflows implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** make Search Everywhere, Complete Current Statement and Refactor This work as IntelliJ IDEA's do, in the JetBrains keymaps, and merge them.

**Architecture:** Search Everywhere is a second modal of the `command_palette` crate: a picker whose delegate searches three sources with the repository's fuzzy matcher and merges them as they arrive. Complete Current Statement is a pure function of the document text in `crates/editor/src/statement_completion.rs`, wrapped by an editor action. Refactor This reuses the code-actions menu with a request limited to refactoring code actions.

**Tech Stack:** Rust, GPUI (`Picker`, `VisualTestContext`), Tree-sitter, `fuzzy_nucleo`, LSP workspace symbols and code actions.

**Spec:** `docs/superpowers/specs/2026-12-20-idea-p0-workflows-design.md`

## Global constraints

- Repository rules of `AGENTS.md`: no `unwrap()` and no `let _ =` in production code, full-word names, comments only for a non-obvious reason, `./script/clippy`, `cargo fmt --all -- --check`.
- The review marker stays at the top of `README.md` until the merge.
- Scope is what the first version started; the list at the end of the spec is not built.
- Build and test commands on this machine:

```sh
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
export LK_CUSTOM_WEBRTC="$PWD/target/release/build/webrtc-sys/68525e58893ae266/out/webrtc-0001d84-4/mac-arm64-release"
cargo test --locked -p gpui_platform -p command_palette --features gpui_platform/runtime_shaders --lib <filter>
cargo test --locked -p gpui_platform -p editor --features gpui_platform/runtime_shaders --lib <filter>
cargo test --locked -p gpui_platform -p zed --features gpui_platform/runtime_shaders --bin zed <filter>
```

---

### Task 1: Bind the three shortcuts

**Files:** `assets/keymaps/macos/jetbrains.json`, `assets/keymaps/linux/jetbrains.json`, `assets/keymaps/specific-overrides{,-macos}.json`, `crates/zed/src/zed.rs`

- [x] **Step 1: Replace the first-candidate test of the first version by rows of the parity table.** `shift shift`, `cmd-shift-enter`, `ctrl-t` for macOS, `shift shift`, `ctrl-shift-enter`, `ctrl-alt-shift-t` for Linux and Windows, and the contexts whose own action must stay first: the agent thread, diffs, notebooks, the rate-predictions modal and Jupyter cells.
- [x] **Step 2: Run them against the unchanged keymaps.** `cargo test … --bin zed jetbrains` fails with `shift shift … resolved ["command_palette::Toggle"]`, `cmd-shift-enter … resolved ["editor::NewlineAbove"]`, `ctrl-t … resolved ["editor::Transpose"]`.
- [x] **Step 3: Bind them.** A row of the parity table showed that a binding on `Editor && mode == full` outranks `agent::SendImmediately`, `git::Amend` and `notebook::RunAll`, so Complete Current Statement has its own section that excludes those contexts.
- [x] **Step 4: Run again.** `test_jetbrains_keymap_matches_intellij_idea` and `test_search_everywhere_tab_switches_category` pass.
- [x] **Step 5: Shift+Tab goes back.** `shift-tab` in Search Everywhere selects the previous category; the row of `test_search_everywhere_tab_switches_category` covers it.

### Task 2: Search Everywhere

**Files:** `crates/command_palette/src/search_everywhere.rs`, `crates/command_palette/src/command_palette.rs` (module declaration and registration are in place), `crates/command_palette/Cargo.toml` (`editor` and `project` as dependencies, `futures`, `lsp` and `serde_json` as development dependencies)

- [x] **Step 1: Tests.** Replace the test module, which never compiled (its request handler named the buffer URI as the parameters), by a module on the fake file system of the project and a fake language server, as the project symbols picker tests do, with a keymap bound for the test (`shift shift`, `tab`, `shift-tab`, `down`, `enter`, `escape`):
  - `test_search_everywhere_opens_with_double_shift`
  - `test_search_everywhere_lists_recent_files_for_an_empty_query`
  - `test_search_everywhere_matches_a_query_with_spaces` — `statement completion` finds `statement_completion.rs`
  - `test_search_everywhere_finds_actions_and_symbols` — an action by its humanized and by its keymap-style name, a symbol from the fake server
  - `test_search_everywhere_switches_category_with_tab_and_shift_tab` — the category goes round, the query text does not change
  - `test_search_everywhere_switches_category_with_buttons` — the four buttons in the search bar, also while the query is empty
  - `test_search_everywhere_confirm_does_not_wait_for_symbols` — the symbol request is held, Enter confirms the row on screen, the late symbol does not navigate
  - `test_search_everywhere_keeps_selection_across_late_results` — the row selected by default and the row the user moved to
  - `test_search_everywhere_says_nothing_until_the_symbols_arrive`
  - `test_search_everywhere_keeps_the_row_chosen_before_the_list_arrives`
  - `test_search_everywhere_drops_the_symbols_of_an_earlier_query`
  - `test_search_everywhere_confirms_each_target` — a file, a symbol and an action
- [x] **Step 2: Run them.** They fail: the actions and the fields they use do not exist. The first run with the new actions fails three tests: the category order of `shift-tab` was off by one, the language server was not ready for the first request, and the selection test passed even with the selection reset, because its chosen row was the first one.
- [x] **Step 3: Implement** as the spec says: `NextSearchEverywhereCategory` and `PreviousSearchEverywhereCategory`, `Category` as state, `fuzzy_nucleo`, the files and actions of a query and its symbols kept apart and the list built from both when either arrives, selection kept by target, category buttons in `searchbar`'s extension point, the modal behind a workspace action.
- [x] **Step 4: Run them.** All pass, with the tests of the `command_palette` crate.
- [x] **Step 5: Commit.**

### Task 3: Complete Current Statement

**Files:** create `crates/editor/src/statement_completion.rs`; modify `crates/editor/src/editor.rs` (`mod statement_completion;`), `crates/editor/src/actions.rs`, `crates/editor/src/element.rs`, `crates/language/src/language.rs` (`InputEdit` re-export), `docs/superpowers/specs/2026-12-20-idea-p0-workflows-design.md`.

- [x] **Step 1: Read IDEA's processor.** `SmartEnterProcessorWithFixers` and the Rust plug-in's `RsSmartEnterProcessor` (fetched from the public repositories) work in two ways: a statement that had to be fixed keeps the caret at its end (`f(` → `f();/*caret*/`), and a statement that needed nothing runs Start New Line. The first version inserted a newline after the punctuation; the design is corrected.
- [x] **Step 2: Probe tree-sitter on broken lines.** The tree of an incomplete statement is error recovery, not structure: `let x = foo(1` loses its call, a block that is still open turns the whole function into one error node, a comment is swallowed. A plan that needs `MISSING` nodes, the whole file to parse, or the comment from the tree cannot work, and Zed does not close braces, so the block is open most of the time.
- [x] **Step 3: Tests** for Rust, TypeScript and C: the punctuation and where it goes (in front of a comment and of a semicolon, after a statement of several lines, in a block that is still open), the lines that start a new line, the semicolon of IDEA on a repaired block result, the lines that change nothing, the limits, and the action through the editor.
- [x] **Step 4: Run them.** Eight of the nine fail against the first rewrite: the empty candidate was dropped from the list, a `}` closed the block of a C line to get a statement, the comment of a line was found at the wrong offset, the block result was reported for a statement in the middle of a block, and a macro call inside a `let` was taken for the statement.
- [x] **Step 5: Implement** as the spec says: the outermost statement ending on the line, complete when it and everything up to the statement around it parse, a new line when it is complete, candidates checked by parsing the statement and what follows it, the caret after the punctuation.
- [x] **Step 6: Run them.** All pass, with the 1307 tests of the editor crate. Ten mutations of the decisions each fail at least one test: the error after the statement, the more indented line, the statement owning the line, the block result, the ancestors of a complete node, the comment, the outermost statement, the JavaScript semicolon, the new line on unrepaired lines, the closers asked first.
- [x] **Step 7: Measure.** In a release build the worst case of 17 parses takes 14 ms in 64 KiB, 50 ms in one function of 256 KiB and 270 ms in one function of 1 MiB. The limit of 1 MiB stays.
- [x] **Step 8: Commit.**

### Task 4: Refactor This

**Files:** modify `crates/editor/src/code_actions.rs`, `crates/editor/src/code_context_menus.rs`, `crates/editor/src/actions.rs`, `crates/editor/src/element.rs`.

- [x] **Step 1: Fix the test** of the first version (same request-handler mistake) and add `test_refactor_this_toggles_and_ignores_a_stale_response`, `test_refactor_this_reports_when_nothing_is_offered`, with a server whose first answer waits.
- [x] **Step 2: Run them.** The toast test fails.
- [x] **Step 3: Implement:** `hide_context_menu` instead of taking the menu, the toast when a current answer offers nothing. The project already leaves out the actions of other kinds (lsp_command.rs), but not an action without a kind, a command or a disabled one: those are left out here.
- [x] **Step 4: Run them.** All pass. A stale answer ignored after the selection moved and after the buffer changed, the toggle, and a disabled refactoring left out each fail a test when the decision is removed.
- [x] **Step 5: Commit.**

### Review round

Two independent reviews of the whole change: by a developer used to IDEA's keymap and by a Rust staff engineer. Every finding was reproduced by a test before it was fixed.

- [x] **Complete Current Statement** follows IDEA's processor in both of its ways, which the first rewrite had mixed: a statement that had to be repaired keeps the caret right after the punctuation and gets the semicolon in every language (the exception for the last expression of a block is gone), and a statement that needed nothing starts a new line. The comment of a line is read from the tree first and from the text when the tree has lost it around an error, which is also the line of a statement that does not parse; TypeScript keeps the comment inside the statement. 12 tests. Of 33 mutations of the decisions, 31 fail a test; the other two are equivalent, because Rust has no complete statement of a listed kind without a semicolon, and an anchor after replaced text lands after the inserted text from either end of the range.
- [x] **Search Everywhere** keeps the files and actions of a query apart from its symbols and builds the list from both when either arrives, so an answer that comes first is no longer cleared. The selection is read when the list is replaced, not when the search starts. "No matches" waits for the language server. The generation guard is gone: the delegate owns the symbol search and drops it with every new query. 33 tests, and each of 9 mutations fails a test.
- [x] **Refactor This** leaves out an action without a kind, like a command and a disabled one, and its report hides by itself. 4 tests, and each of 11 mutations fails a test.

### Task 5: Record, review, merge

- [x] `cargo fmt --all -- --check`, `./script/clippy -p gpui_platform -p command_palette -p editor -p zed --features gpui_platform/runtime_shaders`, the three test commands without a filter: 33, 1310 and 152 tests pass, 0 failed; clippy is clean and `cargo fmt` reports only the diff of `main` in `crates/zed/src/zed.rs`.
- [x] Update `docs/keymap-compatibility/README.md`: the new rows, the three workflows and their limits, the deferred list.
- [x] Update the pull request (title, body with the evidence, release notes), mark it ready, remove the review marker, merge.
- [x] `cargo clean` in the worktree, close the plan files of the earlier pull requests, update the notes.
