# JetBrains keymap parity with IntelliJ IDEA: design

## Goal

A developer who uses IntelliJ IDEA on macOS with default settings (keymap scheme `macOS`, "Use CamelHumps words" off) sets `"base_keymap": "JetBrains"` in this Zed fork and works without relearning keys: every IDEA shortcut either does what IDEA does with it or does nothing. No IDEA shortcut runs an unrelated action.

Second target: on Linux and Windows, where one overlay file serves both systems, the IDEA shortcuts of the Windows keymap get the same treatment for the keys whose spelling is the same on both systems or that the overlay already spelled for each system.

## Scope

- `assets/keymaps/macos/jetbrains.json`: reworked against the complete default macOS keymap of IntelliJ IDEA 2026.1.
- `assets/keymaps/linux/jetbrains.json`: the rows of the Windows keymap of IDEA 2026.1 that apply to both systems.
- `crates/zed/src/zed.rs`: one resolution test with a table per platform that pins the candidate order of every changed key, and one test that rejects key spellings macOS can never produce. The VS Code rows and tests are removed.
- `docs/keymap-compatibility/README.md`: rewritten as the parity record. The inventory generator and `bindings.tsv` are removed: a flattened copy of nine keymap files that goes stale with every upstream keymap change and is checked by nothing.
- `docs/src/key-bindings.md`, `docs/src/migrate/{intellij,webstorm,pycharm,rustrover}.md`: the sentence about subword navigation on macOS.

Not covered, by decision of the repository owner: VS Code parity. The changes to `assets/keymaps/{macos,linux}/vscode.json` and to the editor for VS Code's line comments are restored from `main`. Search Everywhere, Complete Current Statement and Refactor This stay in the stacked branch.

## Reference

IDEA builds its macOS keymap at run time, so the reference was extracted from the installed application (1,481 jars):

- `keymaps/$default.xml` plus every `<keyboard-shortcut>` in plugin descriptors without a `keymap` attribute is the parent keymap, which is also the Windows keymap.
- `keymaps/Mac OS X 10.5+.xml` holds the macOS scheme's own shortcuts. An action with shortcuts there uses them as written; every other action inherits the parent shortcut with Control and Command swapped (`MacosDefaultKeymap`).

This gives 441 shortcuts for macOS and 401 for Windows. The help page "IntelliJ IDEA's top keyboard shortcuts" agrees where both list a key.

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

## Changes

The tables of every rebound and removed row, the kept list and the backlog keyed by IDEA action are maintained in [the parity record](../../keymap-compatibility/README.md), next to the rules and the resolver notes repeated from this design.

## Tests

`test_jetbrains_keymap_matches_intellij_idea` in `crates/zed/src/zed.rs`. One table per platform with rows of `(keystroke, focus context, candidates in order)`. For each row the candidates returned for the platform's default keymap and overlay must equal the listed action names, and every listed name must be registered in the test application, so a misspelled name fails instead of passing by absence.

Focus contexts, as the application builds them: `Workspace`, `Workspace > Pane`, `Workspace > Pane > Editor mode=full`, the search bar inside such an editor, and the project, git, terminal and debug panels inside the dock. Rows with Zed-specific stacks (agent panel editor, commit editor, diffs, notebooks, a visible edit prediction) pin what those surfaces keep.

`test_jetbrains_keymap_has_no_dead_shift_bindings` loads `keymaps/macos/jetbrains.json` and rejects every keystroke that combines shift with a key that is neither a letter nor a named key (rule 7).

`test_jetbrains_shift_escape_closes_active_dock` stays. The tests prove which actions a key resolves to; the actions themselves are covered by the tests of their crates.

## Documentation and pull request

- `docs/keymap-compatibility/README.md`: sources, rules, the tables of every changed row, what is kept and why, the validation commands, and the backlog keyed by IDEA action.
- Pull request title `Match the JetBrains keymap to IntelliJ IDEA defaults`. The release notes list what users of the previous JetBrains keymap lose.
