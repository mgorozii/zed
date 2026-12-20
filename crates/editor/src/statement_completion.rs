//! Completes the statement on the line of the caret the way IntelliJ IDEA does: one that lacks
//! punctuation gets it and keeps the caret right after it, one that is complete starts a new
//! line below. The syntax tree decides what is missing, so nothing is invented: a line that
//! does not parse with the punctuation is left alone.
use super::*;
use language::{InputEdit, ToTreeSitterPoint};

const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024;
const CLOSERS: [&str; 3] = [")", "]", "}"];
const STATEMENT_KINDS: &[&str] = &[
    "let_declaration",
    "lexical_declaration",
    "variable_declaration",
    "local_variable_declaration",
    "local_declaration_statement",
    "field_declaration",
    "declaration",
    "expression_statement",
    "macro_invocation",
    "return_statement",
    "throw_statement",
    "break_statement",
    "continue_statement",
    "import_statement",
    "export_statement",
    "use_declaration",
];

/// What the line of the caret needs. `NewLine` when nothing has to be inserted.
enum Completion {
    NewLine,
    Edit(Range<usize>, String),
}

/// The offset of the comment that ends the line, if the line has one.
fn trailing_comment(line: &str) -> Option<usize> {
    let mut in_string = false;
    let mut previous = ' ';
    let mut characters = line.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if character == '"' && previous != '\\' {
            in_string = !in_string;
        } else if character == '/' && !in_string {
            if previous == '/' {
                return Some(index - 1);
            }
            if characters.peek().is_some_and(|(_, next)| *next == '*') {
                let rest = &line[index + 2..];
                if rest
                    .find("*/")
                    .is_none_or(|end| rest[end + 2..].trim().is_empty())
                {
                    return Some(index);
                }
            }
        }
        previous = character;
    }
    None
}

fn is_statement(kind: &str) -> bool {
    STATEMENT_KINDS.contains(&kind)
}

/// The outermost statement that ends at `end`: an expression of a declaration, such as a
/// macro call, is a statement of its own in the tree.
fn statement_ending_at(root: language::Node<'_>, end: usize) -> Option<language::Node<'_>> {
    let mut node = root.descendant_for_byte_range(end.checked_sub(1)?, end)?;
    if node.end_byte() > end {
        return None;
    }
    let mut statement = None;
    while node.start_byte() < end {
        if is_statement(node.kind()) {
            statement = Some(node);
        }
        let Some(parent) = node.parent() else {
            break;
        };
        if parent.end_byte() != end {
            break;
        }
        node = parent;
    }
    statement
}

/// Whether the node and everything up to the statement around it parse without errors.
fn is_complete(mut node: language::Node<'_>) -> bool {
    loop {
        if node.has_error() {
            return false;
        }
        if is_statement(node.kind()) {
            return true;
        }
        let Some(parent) = node.parent() else {
            return true;
        };
        node = parent;
    }
}

/// Whether a statement or other text that does not parse follows, which means that the
/// statement goes on after the line and must not be closed on it. The missing end of a block
/// around the statement does not count: a block is usually still open while its lines are
/// written.
fn error_follows(statement: language::Node<'_>, end: usize) -> bool {
    let mut node = statement;
    while let Some(parent) = node.parent() {
        let mut sibling = node.next_sibling();
        while let Some(next) = sibling {
            if next.start_byte() >= end && next.end_byte() > next.start_byte() && next.has_error() {
                return true;
            }
            sibling = next.next_sibling();
        }
        node = parent;
    }
    false
}

/// Whether an expression statement is the last one of its block, where Rust needs no
/// semicolon after it.
fn is_block_tail(mut node: language::Node<'_>) -> bool {
    loop {
        let Some(parent) = node.parent() else {
            return false;
        };
        let mut sibling = node.next_sibling();
        while let Some(next) = sibling {
            if next.is_named() && !next.is_extra() {
                return false;
            }
            sibling = next.next_sibling();
        }
        if parent.is_error() || parent.kind() == "block" {
            return true;
        }
        node = parent;
    }
}

/// The closers to try in front of the semicolon, the ones that the brackets of the line leave
/// open first. The parse of each candidate decides, so the count only has to be a guess.
fn closers(line: &str) -> Vec<String> {
    let mut open = String::new();
    for character in line.chars() {
        match character {
            '(' | '[' | '{' => open.push(character),
            ')' | ']' | '}' => {
                open.pop();
            }
            _ => {}
        }
    }
    let asked: String = open
        .chars()
        .rev()
        .map(|opener| match opener {
            '(' => ")",
            '[' => "]",
            _ => "}",
        })
        .collect();
    let mut candidates = Vec::new();
    if !asked.is_empty() {
        candidates.push(asked.clone());
    }
    for first in std::iter::once("").chain(CLOSERS) {
        for second in std::iter::once("").chain(CLOSERS) {
            let candidate = format!("{first}{second}");
            if candidate != asked || asked.is_empty() {
                candidates.push(candidate);
            }
        }
    }
    candidates
}

fn statement_completion(language: &Language, text: &str, caret: usize) -> Option<Completion> {
    if text.len() > MAX_DOCUMENT_BYTES || !text.is_char_boundary(caret) {
        return None;
    }
    let semicolon_optional = match language.lsp_id().as_str() {
        "rust" | "java" | "c" | "cpp" | "csharp" => false,
        "javascript" | "javascriptreact" | "typescript" | "typescriptreact" => true,
        _ => return None,
    };
    let grammar = language.grammar()?.parseable_language().ok()?;
    let line_start = text[..caret].rfind('\n').map_or(0, |index| index + 1);
    let line_end = text[caret..]
        .find('\n')
        .map_or(text.len(), |index| caret + index);
    if line_end - line_start > MAX_LINE_BYTES {
        return None;
    }
    let end = line_start + text[line_start..line_end].trim_end().len();
    if end == line_start {
        return Some(Completion::NewLine);
    }

    language::with_parser(|parser| {
        parser.set_language(&grammar).ok()?;
        let mut tree = parser.parse(text.as_bytes(), None)?;
        let root = tree.root_node();
        // The punctuation goes after the code, in front of a comment and of a semicolon that
        // does not directly follow the code. A candidate that puts it wrong does not parse,
        // so the comment can be found without the tree, which is unreliable around an error.
        let semicolon = usize::from(text[..end].ends_with(';'));
        let comment = trailing_comment(&text[line_start..line_end]).map(|index| line_start + index);
        let code_end = comment.unwrap_or(end - semicolon);
        let close_end = line_start + text[line_start..code_end].trim_end().len();
        let statement = statement_ending_at(root, end);
        let complete = match statement {
            Some(statement) => is_complete(statement),
            None => {
                let mut node = root.descendant_for_byte_range(end - 1, end)?;
                while let Some(parent) = node.parent() {
                    if parent.end_byte() != end {
                        break;
                    }
                    node = parent;
                }
                is_complete(node)
            }
        };
        if complete {
            return Some(
                if semicolon_optional && statement.is_some() && !text[..end].ends_with(';') {
                    Completion::Edit(close_end..close_end, ";".into())
                } else {
                    Completion::NewLine
                },
            );
        }

        let line = &text[line_start..close_end];
        let new_line_when_unrepaired = line.trim().is_empty() || text[..end].ends_with(['{', '}']);
        let replaced_end = if comment.is_some() { close_end } else { end };
        if continues_on_following_lines(text, line_end, line.len() - line.trim_start().len()) {
            return new_line_when_unrepaired.then_some(Completion::NewLine);
        }
        let position = language::Point::new(
            u32::try_from(text[..line_start].matches('\n').count()).ok()?,
            u32::try_from(close_end - line_start).ok()?,
        );
        let mut replaced = replaced_end - close_end;
        for closers in closers(line) {
            let suffix = format!("{closers};");
            let mut candidate = String::with_capacity(text.len() + suffix.len());
            candidate.push_str(&text[..close_end]);
            candidate.push_str(&suffix);
            candidate.push_str(&text[replaced_end..]);
            // Each candidate replaces the previous one.
            let point = |length: usize| {
                language::Point::new(position.row, position.column + length as u32).to_ts_point()
            };
            tree.edit(&InputEdit {
                start_byte: close_end,
                old_end_byte: close_end + replaced,
                new_end_byte: close_end + suffix.len(),
                start_position: position.to_ts_point(),
                old_end_position: point(replaced),
                new_end_position: point(suffix.len()),
            });
            replaced = suffix.len();
            tree = parser.parse(candidate.as_bytes(), Some(&tree))?;
            let root = tree.root_node();
            let new_end = close_end + suffix.len();
            // The statement has to be the one on the line: a candidate must not close the block
            // around it and leave the semicolon on its own.
            let Some(completed) = statement_ending_at(root, new_end)
                .filter(|node| node.start_byte() < close_end && is_complete(*node))
            else {
                continue;
            };
            if error_follows(completed, new_end) {
                continue;
            }
            // A Rust expression that ends its block returns its value: a semicolon would
            // take the value away.
            let keeps_value = completed.kind() == "expression_statement"
                && completed
                    .named_child(0)
                    .is_none_or(|child| child.kind() != "macro_invocation");
            let keep_semicolon = !keeps_value
                || language.lsp_id() != "rust"
                || semicolon == 1
                || !is_block_tail(completed);
            let inserted = if keep_semicolon { suffix } else { closers };
            return Some(if inserted.is_empty() {
                Completion::NewLine
            } else {
                Completion::Edit(close_end..replaced_end, inserted)
            });
        }
        new_line_when_unrepaired.then_some(Completion::NewLine)
    })
}

/// Whether a line after the caret's line is indented deeper than that line, which means that
/// the statement goes on there and ends on one of the following lines.
fn continues_on_following_lines(text: &str, line_end: usize, indent: usize) -> bool {
    text[line_end..]
        .lines()
        .skip(1)
        .filter_map(|line| {
            let content = line.trim_end();
            (!content.trim().is_empty()).then(|| content.len() - content.trim_start().len())
        })
        .next()
        .is_some_and(|next_indent| next_indent > indent)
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
        if buffer.len() > MAX_DOCUMENT_BYTES {
            return;
        }
        let Some(language) = buffer.language() else {
            return;
        };
        let selections = self
            .selections
            .all::<MultiBufferOffset>(&self.display_snapshot(cx));
        let [selection] = selections.as_slice() else {
            return;
        };
        if !selection.is_empty() {
            return;
        }
        // The decision is based on the text and the grammar of the plain document, so diffs
        // and injected languages are left alone.
        if self
            .selections
            .newest_anchor()
            .head()
            .diff_base_anchor()
            .is_some()
        {
            return;
        }
        let caret = selection.head().0;
        if buffer
            .language_at(caret)
            .is_some_and(|active| active.id() != language.id())
        {
            return;
        }
        let Some(completion) = statement_completion(language, &buffer.text(), caret) else {
            return;
        };
        match completion {
            Completion::NewLine => {
                drop(snapshot);
                self.newline_below(&NewlineBelow, window, cx);
            }
            Completion::Edit(range, replacement) => {
                let caret = snapshot.anchor_after(MultiBufferOffset(range.end));
                let range = MultiBufferOffset(range.start)..MultiBufferOffset(range.end);
                drop(snapshot);
                self.transact(window, cx, |editor, window, cx| {
                    editor.edit([(range, replacement)], cx);
                    editor.change_selections(Default::default(), window, cx, |selections| {
                        selections.select_ranges([caret..caret]);
                    });
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor_tests::init_test, test::editor_test_context::EditorTestContext};
    use gpui::TestAppContext;
    use language::{LanguageConfig, rust_lang};

    #[derive(Debug, PartialEq)]
    enum Outcome {
        NewLine,
        Text(String),
        Nothing,
    }

    fn complete(marked: &str, language: &Language) -> Outcome {
        let caret = marked.find('ˇ').unwrap();
        let text = marked.replace('ˇ', "");
        match statement_completion(language, &text, caret) {
            Some(Completion::NewLine) => Outcome::NewLine,
            Some(Completion::Edit(range, replacement)) => {
                let caret = range.start + replacement.len();
                let mut text = text;
                text.replace_range(range, &replacement);
                text.insert(caret, 'ˇ');
                Outcome::Text(text)
            }
            None => Outcome::Nothing,
        }
    }

    fn rust(marked: &str) -> Outcome {
        complete(marked, &rust_lang())
    }

    #[test]
    fn test_complete_statement_adds_missing_punctuation() {
        for (marked, expected) in [
            (
                "fn main() {\n    let x = 42ˇ\n}",
                "fn main() {\n    let x = 42;ˇ\n}",
            ),
            (
                "fn main() {\n    let x = foo(1ˇ\n}",
                "fn main() {\n    let x = foo(1);ˇ\n}",
            ),
            (
                "fn main() {\n    let xˇ = [1, 2\n}",
                "fn main() {\n    let x = [1, 2];ˇ\n}",
            ),
            (
                "fn main() {\n    println!(\"{}\", xˇ\n}",
                "fn main() {\n    println!(\"{}\", x);ˇ\n}",
            ),
            (
                "fn main() {\n    foo(bar(baz(1ˇ\n}",
                "fn main() {\n    foo(bar(baz(1)))ˇ\n}",
            ),
            (
                "fn main() {\n    foo(1ˇ\n    bar();\n}",
                "fn main() {\n    foo(1);ˇ\n    bar();\n}",
            ),
            (
                "fn main() {\n    foo(1); bar(2ˇ\n    baz();\n}",
                "fn main() {\n    foo(1); bar(2);ˇ\n    baz();\n}",
            ),
            // A statement that starts on an earlier line is completed where it ends.
            (
                "fn main() {\n    let x = foo(\n        1\n    )ˇ\n}",
                "fn main() {\n    let x = foo(\n        1\n    );ˇ\n}",
            ),
            (
                "fn main() {\n    let x = vec![\n        1\n    ]ˇ\n}",
                "fn main() {\n    let x = vec![\n        1\n    ];ˇ\n}",
            ),
            // The block is usually still open while its lines are written.
            (
                "fn main() {\n    let x = foo(1ˇ",
                "fn main() {\n    let x = foo(1);ˇ",
            ),
        ] {
            assert_eq!(
                rust(marked),
                Outcome::Text(expected.to_owned()),
                "{marked:?}"
            );
        }
    }

    #[test]
    fn test_complete_statement_puts_punctuation_in_front_of_comments_and_semicolons() {
        for (marked, expected) in [
            (
                "fn main() {\n    foo(bar(1);ˇ\n}",
                "fn main() {\n    foo(bar(1));ˇ\n}",
            ),
            (
                "fn main() {\n    foo(1  ;ˇ\n}",
                "fn main() {\n    foo(1);ˇ\n}",
            ),
            (
                "fn main() {\n    foo(1 // noteˇ\n    bar();\n}",
                "fn main() {\n    foo(1);ˇ // note\n    bar();\n}",
            ),
            (
                "fn main() {\n    let x = foo(1 /* note */ˇ\n}",
                "fn main() {\n    let x = foo(1);ˇ /* note */\n}",
            ),
        ] {
            assert_eq!(
                rust(marked),
                Outcome::Text(expected.to_owned()),
                "{marked:?}"
            );
        }
    }

    #[test]
    fn test_complete_statement_starts_a_new_line_when_nothing_is_missing() {
        for marked in [
            "fn main() {\n    let x = 42;ˇ\n}",
            "fn main() {\n    let x = 42; // doneˇ\n}",
            "fn main() {\n    let x = foo(\n        1\n    ˇ);\n}",
            "fn main() {\n    foo(\n        bar(1,ˇ\n        2)\n    );\n}",
            "fn main() {ˇ\n}",
            "fn main() {\n    if x == 1 {ˇ\n        foo();\n    }\n}",
            "fn main() {\n    foo();\n}ˇ",
            "fn main() {\n    ˇ\n}",
            "fn main() {\n    // noteˇ\n}",
            // A Rust expression that ends its block is a statement without a semicolon.
            "fn value() -> i32 {\n    42ˇ\n}",
            // The block is usually still open while its lines are written.
            "fn main() {\n    let x = 42;ˇ",
            "fn main() {\n    if x == 1 {ˇ",
            "fn value() -> i32 {\n    compute(x)ˇ",
            "fn main() {\n    // noteˇ",
            "fn main() {\n    foo();\n}ˇ\n",
        ] {
            assert_eq!(rust(marked), Outcome::NewLine, "{marked:?}");
        }
    }

    #[test]
    fn test_complete_statement_keeps_rust_block_results() {
        for (marked, expected) in [
            (
                "fn value() -> i32 {\n    compute(xˇ\n}",
                "fn value() -> i32 {\n    compute(x)ˇ\n}",
            ),
            (
                "fn main() {\n    if x == 1 {\n        foo(1ˇ\n    }\n}",
                "fn main() {\n    if x == 1 {\n        foo(1)ˇ\n    }\n}",
            ),
        ] {
            assert_eq!(
                rust(marked),
                Outcome::Text(expected.to_owned()),
                "{marked:?}"
            );
        }
    }

    #[test]
    fn test_complete_statement_leaves_what_it_cannot_finish_alone() {
        for marked in [
            "fn main() {\n    let x = ˇ\n}",
            "fn main() {\n    let x = \"unterminatedˇ\n}",
            "fn main() {\n    foo(1 abcˇ\n}",
            "fn main() {\n    foo(ˇ\n        1\n}",
            "fn main() {\n    let x = foo(\n        1ˇ\n    )\n}",
            // A later statement that does not parse leaves it open whether this one goes on.
            "fn f() {\n    foo(1ˇ\n    let y = bar(2\n}",
        ] {
            assert_eq!(rust(marked), Outcome::Nothing, "{marked:?}");
        }
    }

    #[test]
    fn test_complete_statement_typescript() {
        let typescript = Language::new(
            LanguageConfig {
                name: "TypeScript".into(),
                ..Default::default()
            },
            Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        );
        for (marked, expected) in [
            ("const x = foo(1ˇ\n", "const x = foo(1);ˇ\n"),
            ("const x = [1, 2ˇ\n", "const x = [1, 2];ˇ\n"),
            // These grammars accept a statement without a semicolon, and it is added anyway.
            ("const x = 42ˇ\n", "const x = 42;ˇ\n"),
            ("import x from 'y'ˇ\n", "import x from 'y';ˇ\n"),
            (
                "function f() {\n  return xˇ\n}\n",
                "function f() {\n  return x;ˇ\n}\n",
            ),
            ("const x = 42 // noteˇ\n", "const x = 42;ˇ // note\n"),
        ] {
            assert_eq!(
                complete(marked, &typescript),
                Outcome::Text(expected.to_owned()),
                "{marked:?}"
            );
        }
        assert_eq!(complete("foo();ˇ\n", &typescript), Outcome::NewLine);
        assert_eq!(
            complete("if (x) foo()ˇ\n", &typescript),
            Outcome::Text("if (x) foo();ˇ\n".to_owned())
        );
    }

    #[test]
    fn test_complete_statement_c_and_unsupported_language() {
        let c = Language::new(
            LanguageConfig {
                name: "C".into(),
                ..Default::default()
            },
            Some(tree_sitter_c::LANGUAGE.into()),
        );
        for (marked, expected) in [
            (
                "int main(void) {\n    int x = foo(1ˇ\n}\n",
                "int main(void) {\n    int x = foo(1);ˇ\n}\n",
            ),
            (
                "int main(void) {\n    int x = 42ˇ\n",
                "int main(void) {\n    int x = 42;ˇ\n",
            ),
            (
                "int main(void) {\n    return xˇ\n",
                "int main(void) {\n    return x;ˇ\n",
            ),
        ] {
            assert_eq!(
                complete(marked, &c),
                Outcome::Text(expected.to_owned()),
                "{marked:?}"
            );
        }
        // In C a lone semicolon is a declaration: the block must not be closed to get one.
        assert_eq!(
            complete("int main(void) {\n    int x = ˇ\n", &c),
            Outcome::Nothing
        );
        assert_eq!(complete("int x = 42;ˇ\n", &c), Outcome::NewLine);
        assert_eq!(complete("helloˇ", &language::PLAIN_TEXT), Outcome::Nothing);
    }

    #[test]
    fn test_complete_statement_limits() {
        let language = rust_lang();
        let mut large = String::from("fn main() {\n    let x = foo(1");
        let caret = large.len();
        for index in 0..5_000 {
            large.push_str(&format!("\n    let y{index} = bar({index});"));
        }
        large.push_str("\n}\n");
        assert!(large.len() > 64 * 1024);
        let (before_caret, after_caret) = large.split_at(caret);
        assert_eq!(
            complete(&format!("{before_caret}ˇ{after_caret}"), &language),
            Outcome::Text(format!("{before_caret});ˇ{after_caret}")),
        );

        let oversized = format!("fn f() {{}}\n{}ˇ", "x".repeat(MAX_DOCUMENT_BYTES));
        assert_eq!(complete(&oversized, &language), Outcome::Nothing);

        let long_line = format!("fn main() {{\n    let x = foo(1{}ˇ\n}}\n", " ".repeat(1024));
        assert_eq!(complete(&long_line, &language), Outcome::Nothing);

        // Offsets are bytes, and the lines before the caret may hold multibyte characters.
        let comment = "é".repeat(500);
        assert_eq!(
            complete(
                &format!("fn main() {{\n    // {comment}\n    let x = foo(1ˇ\n}}\n"),
                &language
            ),
            Outcome::Text(format!(
                "fn main() {{\n    // {comment}\n    let x = foo(1);ˇ\n}}\n"
            )),
        );
    }

    #[gpui::test]
    async fn test_complete_statement_editor(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(rust_lang()), cx));

        cx.set_state("fn main() {\n    let x = 42ˇ\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    let x = 42;ˇ\n}");
        cx.dispatch_action(Undo);
        cx.assert_editor_state("fn main() {\n    let x = 42ˇ\n}");

        cx.set_state("fn main() {\n    let x = 42;ˇ\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    let x = 42;\n    ˇ\n}");

        cx.set_state("fn main() {\n    «let x = 42ˇ»\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    «let x = 42ˇ»\n}");
    }
}
