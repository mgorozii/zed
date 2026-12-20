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
  - `test_search_everywhere_ignores_stale_results`
  - `test_search_everywhere_confirms_each_target` — a file, a symbol and an action
- [x] **Step 2: Run them.** They fail: the actions and the fields they use do not exist. The first run with the new actions fails three tests: the category order of `shift-tab` was off by one, the language server was not ready for the first request, and the selection test passed even with the selection reset, because its chosen row was the first one.
- [x] **Step 3: Implement** as the spec says: `NextSearchEverywhereCategory` and `PreviousSearchEverywhereCategory`, `Category` as state, `fuzzy_nucleo`, actions and files merged together, symbols merged later behind the generation guard, selection kept by target, category buttons in `searchbar_trailer`, `no_matches_text` per category. The old list stays on screen until the new one arrives, so that no "No matches" flashes while the user types.
- [x] **Step 4: Run them.** All ten pass. With the generation guard or the kept selection removed, `test_search_everywhere_ignores_stale_results` and `test_search_everywhere_keeps_selection_across_late_results` fail.
- [x] **Step 5: Commit.**

### Task 3: Complete Current Statement

**Files:** `crates/editor/src/statement_completion.rs`, `crates/editor/src/editor.rs`, `crates/editor/src/element.rs`, `crates/editor/src/actions.rs`

- [ ] **Step 1: Tests** for what the first version left out: a macro invocation (`println!`), a statement that starts on an earlier line and ends on the caret's line (with and without the missing semicolon, with the caret on the closing line), a trailing line comment, a file over 64 KiB, and the kinds that statements have in C# and Java.
- [ ] **Step 2: Run them.** They fail.
- [ ] **Step 3: Implement:** find the comment with the tree, take the statement that ends at the end of the line, parse each candidate incrementally from the previous tree, limit 1 MiB, indent from the statement's first line, check the buffer size before copying its text.
- [ ] **Step 4: Run them.** All pass, with the existing Rust, TypeScript and undo tests.
- [ ] **Step 5: Commit.**

### Task 4: Refactor This

**Files:** `crates/editor/src/code_actions.rs`, `crates/editor/src/code_actions.rs` (tests)

- [ ] **Step 1: Fix the test** of the first version (same request-handler mistake) and add `test_refactor_this_toggles_and_ignores_a_stale_response`, `test_refactor_this_reports_when_nothing_is_offered`.
- [ ] **Step 2: Run them.** The toast test fails.
- [ ] **Step 3: Implement:** `hide_context_menu` instead of taking the menu, and the toast when a current response offers nothing.
- [ ] **Step 4: Run them.** All pass.
- [ ] **Step 5: Commit.**

### Task 5: Record, review, merge

- [ ] `cargo fmt --all -- --check`, `./script/clippy -p gpui_platform -p command_palette -p editor -p zed --features gpui_platform/runtime_shaders`, the three test commands without a filter.
- [ ] Update `docs/keymap-compatibility/README.md`: the new rows, the three workflows and their limits, the deferred list.
- [ ] Update the pull request (title, body with the evidence, release notes), mark it ready, remove the review marker, merge.
- [ ] `cargo clean` in the worktree, close the plan files of the earlier pull requests, update the notes.
