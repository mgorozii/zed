# JetBrains keymap parity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the JetBrains base keymaps follow IntelliJ IDEA's default keymaps, so that every IDEA shortcut does what IDEA does with it or nothing.

**Architecture:** Keymap assets only, plus resolution tests. `assets/keymaps/macos/jetbrains.json` and `assets/keymaps/linux/jetbrains.json` are layered over the platform defaults by GPUI's resolver; the tests load the same files with the same metadata as the application and assert the ordered candidate list of each changed key in the contexts the application builds. The design, the rules and the reasoning behind each row are in `docs/superpowers/specs/2026-12-19-jetbrains-keymap-parity-design.md`; the row tables end up in `docs/keymap-compatibility/README.md`.

**Tech Stack:** JSONC keymap assets, Rust (GPUI keymap API in `crates/zed/src/zed.rs` tests), Markdown.

## Global Constraints

- Work in the worktree `/Users/max/projects/zed-pr-check`, branch `feature/keymap-compatibility-audit`, rebased on `origin/main`. Every shell command starts with `cd /Users/max/projects/zed-pr-check`.
- Environment for every cargo command on this machine:

  ```sh
  export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
  export LK_CUSTOM_WEBRTC="$PWD/target/release/build/webrtc-sys/68525e58893ae266/out/webrtc-0001d84-4/mac-arm64-release"
  ```

- Keymap tests: `cargo test --locked -p gpui_platform -p zed --features gpui_platform/runtime_shaders --bin zed jetbrains` (about four minutes to compile; keymap files are read at run time, so editing them does not recompile).
- Lint: `./script/clippy -p gpui_platform -p zed --features gpui_platform/runtime_shaders`. Format: `cargo fmt --all`.
- No `unwrap()` outside tests, full-word names, comments only where the reason is not obvious (`AGENTS.md`).
- The README marker stays until the merge step.
- Each commit message ends with `Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>`.

---

### Task 1: Drop the VS Code parity work

**Files:**
- Restore from `origin/main`: `assets/keymaps/macos/vscode.json`, `assets/keymaps/linux/vscode.json`, `crates/editor/src/actions.rs`, `crates/editor/src/element.rs`, `crates/editor/src/input.rs`
- Modify: `crates/zed/src/zed.rs` (the VS Code rows and tests leave in Task 2)

- [x] **Step 1: Restore the files**

  ```sh
  cd /Users/max/projects/zed-pr-check
  git checkout origin/main -- assets/keymaps/macos/vscode.json assets/keymaps/linux/vscode.json crates/editor/src/actions.rs crates/editor/src/element.rs crates/editor/src/input.rs
  ```

- [x] **Step 2: Verify**

  Run: `git diff origin/main --stat -- assets/keymaps/macos/vscode.json assets/keymaps/linux/vscode.json crates/editor/src`
  Expected: no output.

- [x] **Step 3: Commit after Task 2 replaces the VS Code test rows**

  ```sh
  git commit -m "Drop the VS Code keymap parity work" -- assets/keymaps/macos/vscode.json assets/keymaps/linux/vscode.json crates/editor/src
  ```

### Task 2: Add the failing resolution tests

**Files:**
- Modify: `crates/zed/src/zed.rs`, tests module: `base_keymap_bindings_for`, `test_keymap_compatibility_daily_workflow`, `test_keymap_compatibility_comment_chords`

**Interfaces:**
- Produces: `keymap_bindings_for(&mut App) -> Vec<String>`, `assert_keymap_rows(default_keymap, base_keymap, rows, cx)`, `test_jetbrains_keymap_matches_intellij_idea`, `test_jetbrains_keymap_has_no_dead_shift_bindings`.

- [x] **Step 1: Split the helper so that it can be called with an `App`**

  Keep `base_keymap_bindings_for` as a wrapper and move its body into a new function:

  ```rust
      fn base_keymap_bindings_for(
          default_keymap: &str,
          base_keymap: &str,
          keystroke: &str,
          context_stack: &str,
          cx: &mut TestAppContext,
      ) -> Vec<String> {
          cx.update(|cx| keymap_bindings_for(default_keymap, base_keymap, keystroke, context_stack, cx))
      }

      fn keymap_bindings_for(
          default_keymap: &str,
          base_keymap: &str,
          keystroke: &str,
          context_stack: &str,
          cx: &mut App,
      ) -> Vec<String> {
          let mut bindings =
              settings::KeymapFile::load_asset_allow_partial_failure(default_keymap, cx).unwrap();
          for binding in &mut bindings {
              binding.set_meta(settings::KeybindSource::Default.meta());
          }
          let mut base_bindings =
              settings::KeymapFile::load_asset_allow_partial_failure(base_keymap, cx).unwrap();
          for binding in &mut base_bindings {
              binding.set_meta(settings::KeybindSource::Base.meta());
          }
          bindings.extend(base_bindings);

          let contexts = context_stack
              .split(" > ")
              .map(|context| gpui::KeyContext::parse(context).unwrap())
              .collect::<Vec<_>>();
          let keystrokes = keystroke
              .split_whitespace()
              .map(|key| gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap())
              .collect::<Vec<_>>();
          gpui::Keymap::new(bindings)
              .bindings_for_input(&keystrokes, &contexts)
              .0
              .iter()
              .map(|binding| binding.action().name().to_string())
              .collect()
      }
  ```

- [x] **Step 2: Replace `test_keymap_compatibility_daily_workflow` and `test_keymap_compatibility_comment_chords`**

  Delete both tests and add:

  ```rust
      /// One expected resolution of the JetBrains keymaps: the keys pressed, the context stack of
      /// the focused element, and the candidate actions in dispatch order.
      type KeymapRow = (&'static str, &'static str, &'static [&'static str]);

      /// Resolve `rows` for `base_keymap` layered over `default_keymap` and report every mismatch,
      /// including action names that no crate registers: the keymap loader drops those silently.
      fn assert_keymap_rows(
          default_keymap: &str,
          base_keymap: &str,
          rows: &[KeymapRow],
          cx: &mut TestAppContext,
      ) {
          cx.update(|cx| {
              let action_names: Vec<&'static str> = cx.all_action_names().to_vec();
              let mut failures = Vec::new();
              for (keystroke, context_stack, expected) in rows {
                  for name in expected.iter() {
                      if !action_names.contains(name) {
                          failures.push(format!(
                              "{keystroke} in {context_stack}: no action named {name}"
                          ));
                      }
                  }
                  let actual = keymap_bindings_for(
                      default_keymap,
                      base_keymap,
                      keystroke,
                      context_stack,
                      cx,
                  );
                  if actual != *expected {
                      failures.push(format!(
                          "{base_keymap}: {keystroke} in {context_stack}: expected {expected:?}, resolved {actual:?}"
                      ));
                  }
              }
              assert!(failures.is_empty(), "{}", failures.join("\n"));
          });
      }

      /// Every shortcut of IntelliJ IDEA's default keymaps resolves to the action that matches IDEA
      /// or to nothing, and no unrelated default runs when the first action propagates.
      #[gpui::test]
      fn test_jetbrains_keymap_matches_intellij_idea(cx: &mut TestAppContext) {
          init_keymap_test(cx);

          const WORKSPACE: &str = "Workspace";
          const PANE: &str = "Workspace > Pane";
          const EDITOR: &str = "Workspace > Pane > Editor mode=full";
          const COMPLETIONS: &str = "Workspace > Pane > Editor mode=full showing_completions=true";
          const SEARCH_BAR: &str = "Workspace > Pane > Editor mode=full > BufferSearchBar";
          const PROJECT_PANEL: &str = "Workspace > Dock > ProjectPanel";
          const GIT_PANEL: &str = "Workspace > Dock > GitPanel";
          const TERMINAL: &str = "Workspace > Dock > Terminal";
          const DEBUG_PANEL: &str = "Workspace > Dock > DebugPanel";
          const COMMIT_EDITOR: &str = "Workspace > Dock > GitPanel > Editor mode=auto_height";
          const DIAGNOSTICS: &str = "Workspace > Dock > Diagnostics";
          const AGENT_PANEL: &str = "Workspace > Dock > AgentPanel";
          const AGENT_EDITOR: &str = "Workspace > Dock > AgentPanel > AcpThread > Editor mode=full";
          const GIT_DIFF: &str = "Workspace > Pane > GitDiff > Editor mode=full";
          const NOTEBOOK: &str = "Workspace > Pane > NotebookEditor > Editor mode=full";
          const PREDICTION: &str = "Workspace > Pane > Editor mode=full edit_prediction=true";
          const COMMIT_INPUT: &str =
              "Workspace > Dock > GitPanel CommitEditor > Editor mode=auto_height";
          const SEARCH_INPUT: &str =
              "Workspace > Pane > Editor mode=full > BufferSearchBar > Editor mode=auto_height";
          const STASH_DIFF: &str = "Workspace > Dock > StashDiff > Editor mode=full";

          let macos_rows: &[KeymapRow] = &[
              // rows listed under "Rows" below, one tuple per key and context
          ];
          assert_keymap_rows(
              "keymaps/default-macos.json",
              "keymaps/macos/jetbrains.json",
              macos_rows,
              cx,
          );

          let linux_and_windows_rows: &[KeymapRow] = &[
              // rows that resolve the same on both systems
          ];
          for default_keymap in [
              "keymaps/default-linux.json",
              "keymaps/default-windows.json",
          ] {
              assert_keymap_rows(
                  default_keymap,
                  "keymaps/linux/jetbrains.json",
                  linux_and_windows_rows,
                  cx,
              );
          }

          let linux_rows: &[KeymapRow] = &[
              // rows that differ between the systems
          ];
          assert_keymap_rows(
              "keymaps/default-linux.json",
              "keymaps/linux/jetbrains.json",
              linux_rows,
              cx,
          );

          let windows_rows: &[KeymapRow] = &[
              // rows that differ between the systems
          ];
          assert_keymap_rows(
              "keymaps/default-windows.json",
              "keymaps/linux/jetbrains.json",
              windows_rows,
              cx,
          );
      }

      /// macOS reports a shifted digit or punctuation key as the resulting character and drops the
      /// shift modifier, so `cmd-shift-[` never matches. Shift may only modify letters and named keys.
      #[gpui::test]
      fn test_jetbrains_keymap_has_no_dead_shift_bindings(cx: &mut TestAppContext) {
          init_keymap_test(cx);

          cx.update(|cx| {
              let bindings = settings::KeymapFile::load_asset_allow_partial_failure(
                  "keymaps/macos/jetbrains.json",
                  cx,
              )
              .unwrap();
              let dead: Vec<String> = bindings
                  .iter()
                  .flat_map(|binding| binding.keystrokes())
                  .filter(|keystroke| {
                      keystroke.modifiers().shift
                          && keystroke.key().chars().count() == 1
                          && !keystroke
                              .key()
                              .chars()
                              .all(|character| character.is_ascii_alphabetic())
                  })
                  .map(|keystroke| keystroke.key().to_string())
                  .collect();
              assert!(
                  dead.is_empty(),
                  "shift combined with a key that is reported without shift: {dead:?}"
              );
          });
      }
  ```

- [x] **Step 3: Fill the tables**

  Each row is `(keys, context constant, candidates in order)`. The candidates are the list the resolver returns after Task 3 and Task 4, copied from the failure output of the test, and each list is checked before it is committed: the first action is the one the design names for the key, and every later action is one the design keeps on purpose (a default of a Zed-specific surface, or an action that cannot run because the first one never propagates). A row with no candidates is `&[]`.

  Rows for `macos_rows`. Each line lists the keys and, after ` in `, the context constants to pair them with:

  ```
      cmd-shift-up in E
      cmd-shift-down in E
      cmd-up in E,T,W
      cmd-down in E,W
      cmd-= in E,W,PP
      cmd-+ in E
      cmd-- in E
      cmd-_ in E
      cmd-> in E
      cmd-. in E
      cmd-alt-= in E
      cmd-alt-- in E
      cmd-f8 in E
      ctrl-shift-up in E
      ctrl-shift-down in E
      cmd-shift-pageup in E
      cmd-shift-pagedown in E
      cmd-alt-up in E
      cmd-alt-down in E
      ctrl-alt-up in E,T
      ctrl-alt-down in E,T
      ctrl-alt-i in E
      ctrl-shift-q in E
      ctrl-shift-space in E,T
      ctrl-alt-space in E,T
      cmd-enter in E,GP,T
      cmd-y in E,PP,GP
      alt-space in E
      cmd-f1 in E
      ctrl-shift-p in E
      ctrl-j in E
      f3 in E
      alt-f3 in E
      cmd-f3 in E
      cmd-alt-t in E,P
      cmd-shift-c, WORKSPACE,E,PP
      cmd-alt-shift-c in E
      ctrl-shift-b in E
      cmd-? in E,W
      ctrl-? in E
      cmd-alt-; in E,W
      ctrl-d in E,T
      alt-left in E,T
      alt-right in E
      alt-shift-left in E
      alt-shift-right in E
      ctrl-alt-b in E
      ctrl-alt-f in E
      ctrl-alt-shift-f in E
      ctrl-left in E,SB,P
      ctrl-right in E,SB
      alt-tab, WORKSPACE,P,E,T
      alt-shift-tab in E,P
      ctrl-shift-r in E
      ctrl-shift-d in E
      ctrl-alt-d in E
      alt-/ in E,W
      alt-? in E
      alt-shift-c in E,PP
      cmd-shift-f8 in E
      f6, WORKSPACE,E
      shift-f6, WORKSPACE,E,PP
      cmd-; in E,W
      cmd-alt-f12 in E
      cmd-alt-[ in E
      cmd-alt-] in E
      cmd-delete in E,PP
      cmd-n in E,W,PP,T
      cmd-u in E
      cmd-ctrl-left in E
      cmd-ctrl-right in E
      cmd-ctrl-up in E
      ctrl-shift-left in E
      ctrl-shift-right in E
      ctrl-h in E
      ctrl-v in E
      f12 in E
      shift-f12 in E
      cmd-shift-e in E,W
      alt-shift-o in E
      cmd-alt-f, WORKSPACE,E
      cmd-alt-y in E,W,GP
      cmd-t, WORKSPACE,E,T,DP
      cmd-9, WORKSPACE,E,GP
      cmd-4, WORKSPACE,E,T
      cmd-2, WORKSPACE,GP
      cmd-3 in W
      cmd-8 in W
      cmd-! in W
      cmd-[, WORKSPACE,E
      cmd-], WORKSPACE,E
      cmd-alt-left in P,PP
      cmd-alt-right in P,PP
      alt-f1 in W
      ctrl-r, WORKSPACE,T,DG
      cmd-f2, WORKSPACE,E
      cmd-alt-r, WORKSPACE,E,PP,T
      alt-f9 in W
      alt-cmd-9 in W
      f4, WORKSPACE,E,PP,GP,T
      alt-cmd-` in W
      alt-cmd-~ in W
      cmd-shift-k in E,W
      cmd-b in W
      cmd-alt-b in W
      cmd-shift-b in W
      ctrl-shift-g, WORKSPACE,E
      cmd-j in W
      cmd-r, WORKSPACE,E
      ctrl-` in W
      cmd-shift-t in W
      cmd-shift-n in W
      cmd-shift-h, WORKSPACE,SB
      cmd-shift-m in W
      cmd-f6 in W
      cmd-alt-j in W
      ctrl-0 in P
      ctrl-1 in P
      ctrl-9 in P
      cmd-s in E,W
      cmd-alt-/ in E
      ctrl-cmd-g in E
      f1 in E
      shift-escape in GP
      cmd-{ in P,E
      cmd-} in P,E
      shift shift in W
      cmd-alt-n in PP
      + in PP
      - in PP
      cmd-ctrl-up in E
  ```

  Context constants in the order of the comma separated lists: `W` is `WORKSPACE`, `P` is `PANE`, `E` is `EDITOR`, `EC` is `COMPLETIONS`, `SB` is `SEARCH_BAR`, `PP` is `PROJECT_PANEL`, `GP` is `GIT_PANEL`, `T` is `TERMINAL`, `DP` is `DEBUG_PANEL`, `GPE` is `COMMIT_EDITOR`, `DG` is `DIAGNOSTICS`.

  Rows that pin what Zed-specific surfaces keep, appended to `macos_rows`:

  ```rust
              ("cmd-y", AGENT_EDITOR, &["agent::AllowOnce"]),
              ("ctrl-alt-up", AGENT_EDITOR, &["agent::ScrollOutputLineUp"]),
              ("ctrl-alt-down", AGENT_EDITOR, &["agent::ScrollOutputLineDown"]),
              ("cmd-enter", AGENT_EDITOR, &["agent::ChatWithFollow"]),
              ("cmd-enter", GIT_DIFF, &["git::Commit"]),
              ("cmd-enter", NOTEBOOK, &["notebook::Run"]),
              ("cmd-enter", SEARCH_INPUT, &["menu::SecondaryConfirm", "editor::NewlineBelow"]),
              ("alt-tab", PREDICTION, &["editor::AcceptEditPrediction", "editor::NextEditPrediction", "workspace::ActivateNextPane"]),
              ("alt-tab", COMMIT_INPUT, &["git::GenerateCommitMessage"]),
              ("ctrl-left", SEARCH_INPUT, &["editor::MoveToPreviousWordStart"]),
              ("ctrl-right", SEARCH_INPUT, &["editor::MoveToNextWordEnd"]),
              ("ctrl-shift-space", STASH_DIFF, &["git::PopCurrentStash"]),
              ("cmd-n", AGENT_PANEL, &["agent::NewThread"]),
              ("cmd-shift-e", AGENT_PANEL, &["project_panel::ToggleFocus"]),
  ```

  Rows for `linux_and_windows_rows`, or for `linux_rows` and `windows_rows` when the two systems resolve them differently:

  ```
      ctrl-shift-up in E
      ctrl-shift-down in E
      ctrl-shift-pageup in E,P
      ctrl-shift-pagedown in E
      ctrl-. in E
      ctrl-= in E,W
      ctrl-+ in E
      ctrl-shift-= in E
      ctrl-- in E
      ctrl-_ in E
      ctrl-shift-- in E
      ctrl-> in E
      ctrl-shift-. in E
      ctrl-alt-up in E,T
      ctrl-alt-down in E
      ctrl-alt-i in E,W
      ctrl-alt-space in E,T
      ctrl-alt-; in E,W
      ctrl-alt-t in E,P
      ctrl-alt-shift-c in E
      ctrl-shift-i in E,W
      ctrl-shift-p in E,W
      ctrl-l in E,SB
      ctrl-shift-m in E,W
      ctrl-shift-space in E,T,GP,GPE
      ctrl-alt-left in E,P
      alt-left in E,P,W
      alt-right in E,P
      ctrl-f8 in E
      f11 in E,W
      shift-f11 in E
      ctrl-f11 in E
      alt-shift-c in E,PP
      ctrl-t in W,E,T,DP
      alt-9 in W,E,GP
      alt-4 in W,E,T
      alt-2 in W,GP
      alt-3 in W
      alt-8 in W
      alt-shift-1 in W
      ctrl-shift-` in W
      ctrl-shift-c in W,E,T
      ctrl-alt-n in W,PP
      ctrl-shift-p in W
      ctrl-j in W
      ctrl-` in W
      ctrl-shift-h in W,SB
      ctrl-shift-e in W,E
      ctrl-shift-y in W
      ctrl-b in W,E
      ctrl-alt-b in W,E
      ctrl-shift-b in W,E
      ctrl-f6 in W
      f6 in W,E
      shift-f6 in W,E
      shift-f10 in E,PP
      ctrl-q in W,E,T
      ctrl-o in W,T
      alt-shift-i in W
      ctrl-alt-shift-p in W
      ctrl-alt-shift-s in W
      f4 in W,E,PP,GP,T
      ctrl-f2 in W,E
      ctrl-[ in E
      ctrl-] in E
      ctrl-shift-[ in E
      ctrl-| in E
      shift-alt-left in E
      alt-shift-o in E
      ctrl-h in E,SB
      ctrl-u in E
      f12 in E
      ctrl-shift-; in E
      ctrl-shift-l in E,T
      ctrl-alt-shift-left in E
      alt-f9 in W
      ctrl-{ in P,E,W
      ctrl-} in P,E
      ctrl-~ in W
      alt-shift-r in W
      f1 in W
      ctrl-shift-w in E,W,T
      alt-f12 in E,T
      ctrl-shift-k in E,W
      ctrl-s in E,W
      ctrl-shift-/ in E
      ctrl-alt-shift-j in E
      shift-escape in GP
      shift shift in W
      + in PP
      - in PP
  ```

- [x] **Step 4: Run the tests against the unchanged keymaps**

  Run: `cargo test --locked -p gpui_platform -p zed --features gpui_platform/runtime_shaders --bin zed jetbrains`
  Expected: `test_jetbrains_keymap_matches_intellij_idea` and `test_jetbrains_keymap_has_no_dead_shift_bindings` fail; `test_jetbrains_shift_escape_closes_active_dock` passes.

- [x] **Step 5: Commit Tasks 1 and 2 together**

  ```sh
  git add assets/keymaps/macos/vscode.json assets/keymaps/linux/vscode.json crates/editor/src crates/zed/src/zed.rs
  git commit -m "Replace the keymap compatibility tests with IDEA resolution tables"
  ```

### Task 3: Rework the macOS keymap

**Files:**
- Modify: `assets/keymaps/macos/jetbrains.json` (the whole file)

**Interfaces:**
- Consumes: the tables of the design, sections "Changes on macOS".

- [x] **Step 1: Write the sections in this order**

  Order matters: the resolver prefers the binding that was added later when two rank equally, and a `null` hides everything of the same key that ranks below it. Every section sets `"use_key_equivalents": true`.

  1. `Workspace`: `cmd-o: null` (unchanged).
  2. No context: the tab, debugger and window keys. `cmd-{`, `cmd-}`, `cmd-0`, `shift-escape: null`, `cmd-~`, `ctrl-f2`, `cmd-f2`, `cmd-alt-f: null`, `f6` to `alt-shift-f9` (unchanged), `alt-f9` and `alt-cmd-9` to `debugger::RunToCursor`, `alt-cmd-`` ` and `alt-cmd-~` to `workspace::ActivateNextWindow` and `ActivatePreviousWindow`.
  3. `Editor && !AgentPanel`: the `null` rows of "Editor: does nothing" plus `cmd-shift-e`.
  4. `Editor`: the existing rows, with the changes of "Editor: rebound" for plain `Editor` rows, and `ctrl-?` and `alt-?` as the spellings of `ctrl-shift-/` and `alt-shift-/`; `cmd-j`, `cmd-shift-n`, the four subword rows and the font size rows other than `ctrl->` and `ctrl-<` removed.
  5. `Editor && mode == full && !AcpThread && !GitDiff && !NotebookEditor && !BufferSearchBar && !ProjectSearchBar`: `cmd-enter` to `editor::Newline`.
  6. `Editor && !StashDiff`: `ctrl-shift-space`.
  7. `Editor && !edit_prediction && !CommitEditor && !GitCommit && !AcpThread && !InlineAssistant`: `alt-tab`, `alt-shift-tab`.
  8. `Editor && !AgentPanel && !AcpThread && !AgentDiff && !editor_agent_diff`: `cmd-y`.
  9. `Editor && !AcpThread`: `ctrl-alt-up`, `ctrl-alt-down`, `ctrl-shift-r`, `ctrl-shift-d`, `ctrl-alt-d`.
  10. `Pane > Editor && mode == full`: `ctrl-left`, `ctrl-right` to `pane::ActivatePreviousItem`, `pane::ActivateNextItem`.
  11. `Editor && mode == full`: the existing rows without `cmd-j` and `cmd-shift-n`, plus `alt-shift-c` to `editor::ShowLocalHistory`.
  12. `Editor && mode == auto_height`: the existing rows plus `ctrl-left`, `ctrl-right` to `editor::MoveToPreviousWordStart`, `editor::MoveToNextWordEnd`.
  13. The search bar sections (unchanged).
  14. `Workspace`: `unbind` for `cmd-s`, `cmd-alt-r`, `cmd-t`, `cmd-shift-r`, `cmd-alt-y`; the existing bindings without `cmd-n` and `cmd-shift-n`; the bindings and `null` rows of "Workspace and panels".
  15. `Pane`: the existing rows without the `null` for `cmd-4` and `cmd-9`, plus the `null` rows of the table for `cmd-alt-t`, `cmd-shift-h` and `ctrl-0` to `ctrl-9`.
  16. `Workspace || Editor`: `unbind` `cmd-shift-k` to `editor::DeleteLine`; the existing two bindings.
  17. `Pane`: `cmd-alt-left`, `cmd-alt-right`, `alt-left`, `alt-right` (unchanged; the dead `cmd-shift-[` and `cmd-shift-]` rows are gone).
  18. `ProjectPanel`: the existing rows plus `cmd-alt-n`, `alt-shift-c`, `f4`, `+`, `-`.
  19. `Terminal`: the existing rows plus `cmd-4` to `workspace::CloseActiveDock`.
  20. `GitPanel`: `cmd-0` and `cmd-9` to `workspace::CloseActiveDock`. Then the project, debug, diagnostics and outline panel lines (unchanged).
  21. `Dock`: `f4` to `editor::ToggleFocus`.
  22. No context: `unbind` for `f4`, `cmd-f2`, `cmd-shift-c`, `cmd-alt-y`, `f6`, `shift-f6`, `cmd-=`, `cmd-+`, `cmd--`.
  23. The agent panel, escape and call hierarchy sections (unchanged).

- [x] **Step 2: Run the tests**

  Run: the command of Task 2, Step 4.
  Expected: all three tests pass. Every mismatch is either a wrong expectation (fix the row) or a wrong keymap (fix the keymap and the record in Task 5).

- [x] **Step 3: Commit**

  ```sh
  git add assets/keymaps/macos/jetbrains.json crates/zed/src/zed.rs
  git commit -m "Match the macOS JetBrains keymap to IntelliJ IDEA defaults"
  ```

### Task 4: Rework the Linux and Windows keymap

**Files:**
- Modify: `assets/keymaps/linux/jetbrains.json` (the whole file)

- [x] **Step 1: Write the sections in this order**

  1. No context: the existing rows plus `alt-f9` to `debugger::RunToCursor`.
  2. `Editor && !AgentPanel`: `null` for `ctrl-[`, `ctrl-]`, `ctrl-shift-[`, `ctrl-shift-]`, `ctrl-{`, `ctrl-}`, `ctrl-shift-\`, `ctrl-|`, `ctrl-shift-;`, `ctrl-shift-l`, `ctrl-shift-e`, `ctrl-alt-shift-left`, `ctrl-alt-shift-right`, `shift-alt-left`, `shift-alt-right`, `alt-shift-o`, `ctrl-h`, `ctrl-u`, `f12`.
  3. `Editor`: the existing rows without `ctrl->`, `ctrl-alt-n`, the four subword rows and the two commented rows; `ctrl-shift-up`, `ctrl-shift-down`, `ctrl-shift-pageup`, `ctrl-shift-pagedown`, `ctrl-.`, `ctrl-alt-i`, `ctrl-alt-space`, `ctrl-alt-;`, `ctrl-alt-t`, `ctrl-alt-shift-c`, `ctrl-shift-i`, `ctrl-shift-p`, `ctrl-l`, `ctrl-shift-m`, `f11`, `shift-f11`, `ctrl-f11`, `alt-left` and `alt-right` to `pane::ActivatePreviousItem`, `pane::ActivateNextItem`.
  4. `Editor && !AcpThread`: `ctrl-=` to `editor::UnfoldLines`, `ctrl-+` and `ctrl-shift-=` to `editor::UnfoldAll`, `ctrl--` to `editor::Fold`, `ctrl-_` and `ctrl-shift--` to `editor::FoldAll`, `ctrl->` and `ctrl-shift-.` to `editor::Fold`, `ctrl-alt-up`, `ctrl-alt-down`.
  5. `Editor && !StashDiff && !GitPanel`: `ctrl-shift-space`.
  6. `Editor && mode == full`: the existing rows without `ctrl-alt-n`, plus `alt-shift-c` to `editor::ShowLocalHistory`.
  7. The input and search bar sections (unchanged).
  8. `Workspace`: `unbind` for `ctrl-s`, `ctrl-b`, `ctrl-alt-b`, `ctrl-shift-b`, `ctrl-t`, `ctrl-shift-m`, `alt-shift-r`, `f1`, `f6`, `ctrl-f6`, `f11`, `ctrl-shift-`` `; the existing bindings without `ctrl-alt-n`, plus `ctrl-t`, `alt-9`, `alt-4`, `alt-shift-1`, `ctrl-shift-`` `, `ctrl-shift-c` and the `null` rows of the design's Linux and Windows section.
  9. `Pane`: the existing rows plus `alt-4`, `alt-9` to `terminal_panel::ToggleFocus`, `git_panel::ToggleFocus` and `null` for `ctrl-alt-t`.
  10. `Workspace || Editor`: `unbind` `ctrl-shift-k` to `editor::DeleteLine`; the existing two bindings.
  11. `Pane`, `ProjectPanel` (plus `alt-shift-c`, `f4`, `+`, `-`), `Terminal` (plus `alt-4`): as on macOS.
  12. `Editor`: `unbind` `shift-f10` to `editor::OpenContextMenu`.
  13. `GitPanel`: `alt-0` and `alt-9` to `workspace::CloseActiveDock`. Then the other panel lines, `Dock`, the agent panel, escape and call hierarchy sections.
  14. No context: `unbind` for `f4`, `ctrl-f2`, `ctrl-~`, `ctrl-q`, `ctrl-o`, `ctrl-shift-i`, `ctrl-shift-c`, `ctrl-shift-alt-c`, `alt-shift-i`, `ctrl-alt-shift-p`, `ctrl-alt-shift-s`, `ctrl-=`, `ctrl-+`, `ctrl-shift-=`, `ctrl--`, `ctrl-shift--`.

- [x] **Step 2: Run the tests**

  Expected: all tests pass, with the Linux and Windows rows split as the resolver reports.

- [x] **Step 3: Commit**

  ```sh
  git add assets/keymaps/linux/jetbrains.json crates/zed/src/zed.rs
  git commit -m "Match the Linux and Windows JetBrains keymap to IntelliJ IDEA defaults"
  ```

### Task 5: Rewrite the parity record and the documentation

**Files:**
- Modify: `docs/keymap-compatibility/README.md` (whole file)
- Delete: `docs/keymap-compatibility/generate_inventory.py`, `docs/keymap-compatibility/bindings.tsv`
- Modify: `docs/superpowers/specs/2026-12-19-jetbrains-keymap-parity-design.md` (the row tables move to the record)
- Modify: `docs/src/key-bindings.md:362`, `docs/src/migrate/intellij.md:46,106-107`, `docs/src/migrate/webstorm.md:46,106-107`, `docs/src/migrate/pycharm.md:46,106-107`, `docs/src/migrate/rustrover.md:46,118-119`

- [x] **Step 1: Write the record**

  `docs/keymap-compatibility/README.md` holds: the sources and how the IDEA keymaps were derived; the rules; the three macOS tables, the Linux and Windows lists, the kept list and the backlog of the design; and the verification commands.

- [x] **Step 2: Replace the tables in the design with a link to the record**

  In the design, the sections "Changes on macOS" and "Linux and Windows" become one paragraph that links to `../../keymap-compatibility/README.md`.

- [x] **Step 3: Delete the inventory**

  ```sh
  git rm -q docs/keymap-compatibility/generate_inventory.py docs/keymap-compatibility/bindings.tsv
  ```

- [x] **Step 4: Update the subword sentences**

  `docs/src/key-bindings.md`, the paragraph after "Subword Navigation":

  ```markdown
  On Linux and Windows, the JetBrains base keymap uses editor-local `alt-left` / `alt-right` and `shift-alt-left` / `shift-alt-right` for subword navigation. On macOS those keys move by word, as IntelliJ IDEA does unless "Use CamelHumps words" is on. If you use another base keymap and want subword navigation, add this to your `keymap.json`:
  ```

  The sentence in the four migration guides, with the product name of each guide:

  ```markdown
  In editors on Linux and Windows, the JetBrains keymap also makes `Alt+Left` / `Alt+Right` and `Shift+Alt+Left` / `Shift+Alt+Right` move and select by subword, so identifiers like `camelCase` and `snake_case` behave like IntelliJ's CamelHumps navigation. On macOS they move and select by word, as IntelliJ IDEA does by default.
  ```

  The table rows in the four guides:

  ```markdown
  | Move by word (macOS) or subword | `Alt + Left/Right`         |
  | Select by word (macOS) or subword | `Shift + Alt + Left/Right` |
  ```

  In `webstorm.md` and `pycharm.md` the two rows use `{#kb:jetbrains editor::MoveToPreviousSubwordStart}` macros; the macOS keymap no longer binds those actions, so the rows take the plain keys above.

- [x] **Step 5: Verify no stale reference remains**

  Run: `rg -n 'bindings.tsv|generate_inventory|vscode.json' docs/ crates/ assets/`
  Expected: only references that belong to the VS Code keymap itself.

- [x] **Step 6: Commit**

  ```sh
  git add -A docs
  git commit -m "Document the JetBrains keymap parity with IntelliJ IDEA"
  ```

### Task 6: Gates and pull request

- [x] **Step 1: Format**

  Run: `cargo fmt --all -- --check`
  Expected: no output.

- [x] **Step 2: Lint**

  Run: `./script/clippy -p gpui_platform -p zed --features gpui_platform/runtime_shaders`
  Expected: no warnings in `zed`.

- [x] **Step 3: Tests**

  Run: the command of Task 2, Step 4, then `cargo test --locked -p gpui_platform -p zed --features gpui_platform/runtime_shaders --bin zed keymap`.
  Expected: all pass.

- [x] **Step 4: Push and update the pull request**

  ```sh
  GIT_SSH_COMMAND='ssh -o BatchMode=yes' git push --force-with-lease git@github.com:mgorozii/zed.git feature/keymap-compatibility-audit
  ```

  Title: `Match the JetBrains keymap to IntelliJ IDEA defaults`. The body states the rules, what the previous JetBrains keymap users lose, the validation evidence, a `Release Notes:` section as the last section, and a "Suggested AGENTS.md additions" section. The body ends with `🤖 Generated with [Claude Code](https://claude.com/claude-code)`.

### Task 7: Merge

- [x] **Step 1: Tick the remaining steps of the Local History plan**

  In `docs/superpowers/plans/2026-12-19-local-history-hardening.md`, Task 12 Steps 5 and 6.

- [x] **Step 2: Remove the review marker**

  Remove the two lines `> [!IMPORTANT]` and `> Remove this line to confirm you've reviewed this PR before submitting.` from `README.md`, as the repository owner authorized for merges done by this agent.

- [x] **Step 3: Merge**

  ```sh
  gh pr merge 3 --repo mgorozii/zed --merge
  ```

- [x] **Step 4: Clean the worktree's build directory**

  `cargo clean` in `/Users/max/projects/zed-pr-check` once the stacked branch is done too, then report the size.
