//! Complete a single-line statement by validating small punctuation repairs with
//! the active Tree-sitter grammar. Do not invent expressions or rewrite code.
use super::*;

const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
const MAX_LINE_BYTES: usize = 1024;

// Only candidate punctuation, never identifiers, literal values or operators.
// Prefer an explicit terminator for languages whose syntax allows it.
const SUFFIXES: &[&str] = &[
    ";", ");", "];", "};", "));", "]);", ")];", "]];", "});", ")};",
    ")", "]", "}", "))", "])", ")]", "]]",
];

fn is_statement(kind: &str) -> bool {
    matches!(
        kind,
        "let_declaration"
            | "expression_statement"
            | "lexical_declaration"
            | "variable_declaration"
            | "local_variable_declaration"
            | "declaration"
            | "return_statement"
            | "throw_statement"
            | "break_statement"
            | "continue_statement"
            | "import_statement"
            | "export_statement"
            | "use_declaration"
    )
}

// A repair is accepted only when the entire file parses and the edited range
// is exactly one recognized statement. This avoids completing a line in a
// string, comment, control-flow header or multiline argument list.
fn is_complete_statement(root: language::Node<'_>, start: usize, end: usize) -> bool {
    if root.has_error() {
        return false;
    }
    let Some(mut node) = root.descendant_for_byte_range(start, end) else {
        return false;
    };
    loop {
        if node.start_byte() == start && node.end_byte() == end && is_statement(node.kind()) {
            return true;
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        if parent.start_byte() < start || parent.end_byte() > end {
            return false;
        }
        node = parent;
    }
}

fn statement_completion(
    language: &Language,
    text: &str,
    caret: usize,
) -> Option<(Range<usize>, String)> {
    if text.len() > MAX_DOCUMENT_BYTES || !text.is_char_boundary(caret) {
        return None;
    }
    let id = language.lsp_id();
    if !matches!(
        id.as_str(),
        "rust" | "java" | "javascript" | "javascriptreact" | "typescript"
            | "typescriptreact" | "c" | "cpp" | "csharp"
    ) {
        return None;
    }
    let grammar = language.grammar()?.parseable_language().ok()?;
    let line_start = text[..caret].rfind('\n').map_or(0, |ix| ix + 1);
    let line_end = text[caret..].find('\n').map_or(text.len(), |ix| caret + ix);
    let line = &text[line_start..line_end];
    if line.len() > MAX_LINE_BYTES {
        return None;
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let indent_len = line.len() - line.trim_start().len();
    let start = line_start + indent_len;
    let end = start + trimmed.len();
    let indent = &text[line_start..start];

    let suffix = language::with_parser(|parser| {
        parser.set_language(&grammar).ok()?;
        let initial = parser.parse(text.as_bytes(), None)?;
        let already_complete = is_complete_statement(initial.root_node(), start, end);
        let explicit_semicolon = matches!(
            id.as_str(),
            "javascript" | "javascriptreact" | "typescript" | "typescriptreact"
        ) && !trimmed.ends_with(';');

        if already_complete && !explicit_semicolon {
            return Some("");
        }

        // If a valid file contains a tail expression or other unrecognized
        // construct, preserve its semantics. Repair only a malformed file or
        // an already-recognized JS/TS statement with an optional semicolon.
        if !initial.root_node().has_error() && !already_complete {
            return None;
        }

        let candidates = if already_complete { &SUFFIXES[..1] } else { SUFFIXES };
        let mut candidate = String::with_capacity(text.len() + 4);
        for &suffix in candidates {
            candidate.clear();
            candidate.push_str(&text[..end]);
            candidate.push_str(suffix);
            candidate.push_str(&text[end..]);
            let Some(tree) = parser.parse(candidate.as_bytes(), None) else {
                continue;
            };
            if is_complete_statement(tree.root_node(), start, end + suffix.len()) {
                return Some(suffix);
            }
        }
        already_complete.then_some("")
    })?;

    Some((end..line_end, format!("{suffix}\n{indent}")))
}

impl Editor {
    pub fn complete_current_statement(
        &mut self,
        _: &CompleteCurrentStatement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only(cx) || !matches!(self.mode, EditorMode::Full { .. }) {
            return;
        }
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let Some(buffer) = snapshot.as_singleton() else {
            return;
        };
        let Some(language) = buffer.language() else {
            return;
        };
        let selections = self.selections.all::<MultiBufferOffset>(&self.display_snapshot(cx));
        let [selection] = selections.as_slice() else {
            return;
        };
        if !selection.is_empty() || selection.head().0 > buffer.len() {
            return;
        }
        // Reject diff excerpts and injected languages. The plan is based on
        // the singleton document's actual text and grammar.
        if self.selections.newest_anchor().head().diff_base_anchor().is_some() {
            return;
        }
        let caret = selection.head().0;
        if buffer.language_at(caret).is_some_and(|active| active.id() != language.id()) {
            return;
        }
        let text = snapshot.text();
        let Some((range, replacement)) = statement_completion(language, &text, caret) else {
            return;
        };
        let anchor = snapshot.anchor_after(MultiBufferOffset(range.end));
        let range = MultiBufferOffset(range.start)..MultiBufferOffset(range.end);
        drop(snapshot);
        self.transact(window, cx, |editor, window, cx| {
            editor.edit([(range, replacement)], cx);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([anchor..anchor]);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor_tests::init_test, test::editor_test_context::EditorTestContext};
    use gpui::TestAppContext;
    use language::{LanguageConfig, rust_lang};

    fn complete(marked: &str, language: &Language) -> Option<String> {
        let caret = marked.find('ˇ').unwrap();
        let text = marked.replace('ˇ', "");
        let (range, replacement) = statement_completion(language, &text, caret)?;
        let mut result = text;
        let new_caret = range.start + replacement.len();
        result.replace_range(range, &replacement);
        result.insert(new_caret, 'ˇ');
        Some(result)
    }

    #[test]
    fn test_complete_statement_rust_syntax() {
        let lang = rust_lang();
        assert_eq!(
            complete("fn main() {\n    let x = 42ˇ\n}", &lang).as_deref(),
            Some("fn main() {\n    let x = 42;\n    ˇ\n}"),
        );
        assert_eq!(
            complete("fn main() {\n    let x = foo(1ˇ\n}", &lang).as_deref(),
            Some("fn main() {\n    let x = foo(1);\n    ˇ\n}"),
        );
        assert_eq!(
            complete("fn main() {\n    let xˇ = [1, 2\n}", &lang).as_deref(),
            Some("fn main() {\n    let x = [1, 2];\n    ˇ\n}"),
        );
        assert_eq!(
            complete("fn main() {\n    let x = 42;ˇ\n}", &lang).as_deref(),
            Some("fn main() {\n    let x = 42;\n    ˇ\n}"),
        );
        // Rust tail expressions are deliberately preserved.
        assert!(complete("fn value() -> i32 {\n    42ˇ\n}", &lang).is_none());
        assert!(complete("fn main() {\n    // let x = 1ˇ\n}", &lang).is_none());
        assert!(complete("fn main() {\n    let x = \"unterminatedˇ\n}", &lang).is_none());
        assert!(complete("fn main() {\n    foo(\n        1ˇ\n    );\n}", &lang).is_none());
        assert!(complete("fn main() {\n    let x = ˇ\n}", &lang).is_none());
    }

    #[test]
    fn test_complete_statement_typescript_and_unsupported_language() {
        let lang = Language::new(
            LanguageConfig { name: "TypeScript".into(), ..Default::default() },
            Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        );
        assert_eq!(
            complete("const x = foo(1ˇ", &lang).as_deref(),
            Some("const x = foo(1);\nˇ"),
        );
        assert_eq!(
            complete("const x = 42ˇ", &lang).as_deref(),
            Some("const x = 42;\nˇ"),
        );
        assert!(complete("helloˇ", &language::PLAIN_TEXT).is_none());
    }

    #[gpui::test]
    async fn test_complete_statement_editor_undo(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(rust_lang()), cx));
        cx.set_state("fn main() {\n    let x = 42ˇ\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    let x = 42;\n    ˇ\n}");
        cx.dispatch_action(Undo);
        cx.assert_editor_state("fn main() {\n    let x = 42ˇ\n}");

        cx.set_state("fn main() {\n    «let x = 42ˇ»\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    «let x = 42ˇ»\n}");
    }
}
