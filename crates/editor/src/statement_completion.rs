//! Completes the statement on the line of the caret the way IntelliJ IDEA does: one that lacks
//! punctuation gets it and keeps the caret right after it, one that is complete starts a new
//! line below. The syntax tree decides what is missing, so nothing is invented: a line that
//! does not parse with the punctuation is left alone.
use super::*;
use language::{InputEdit, ToTreeSitterPoint};

const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024;
const CLOSERS: [&str; 3] = [")", "]", "}"];
const COMMENT_KINDS: &[&str] = &["line_comment", "block_comment", "comment"];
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

/// The offset in `text` of the comment that ends the line, if the line has one. The tree knows
/// strings and characters exactly, but around an error it can lose the comment, so the line is
/// scanned as a last resort. A wrong answer only makes every candidate fail.
fn trailing_comment(
    text: &str,
    line_start: usize,
    line_end: usize,
    end: usize,
    root: language::Node<'_>,
) -> Option<usize> {
    root.descendant_for_byte_range(end - 1, end)
        .filter(|node| COMMENT_KINDS.contains(&node.kind()) && node.start_byte() >= line_start)
        .map(|node| node.start_byte())
        .or_else(|| comment_in_text(&text[line_start..line_end]).map(|index| line_start + index))
}

/// The offset of the comment that ends the line, found in the text alone.
fn comment_in_text(line: &str) -> Option<usize> {
    let mut in_string = false;
    let mut backslashes = 0;
    let mut characters = line.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        let escaped = backslashes % 2 == 1;
        backslashes = if character == '\\' {
            backslashes + 1
        } else {
            0
        };
        match character {
            '"' if !escaped => in_string = !in_string,
            '/' if !in_string => {
                if characters.peek().is_some_and(|(_, next)| *next == '/') {
                    return Some(index);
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
            _ => {}
        }
    }
    None
}

fn is_statement(kind: &str) -> bool {
    STATEMENT_KINDS.contains(&kind)
}

/// The outermost statement that ends at `end`: an expression of a declaration, such as a
/// macro call, is a statement of its own in the tree.
fn statement_ending_before(root: language::Node<'_>, end: usize) -> Option<language::Node<'_>> {
    let mut node = root.descendant_for_byte_range(end.checked_sub(1)?, end)?;
    let mut statement = None;
    loop {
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

/// The statement that ends at `end`, or right after the `comment` bytes that follow it on the
/// line: some grammars keep a trailing comment inside the statement.
fn statement_ending_at(
    root: language::Node<'_>,
    end: usize,
    comment: usize,
) -> Option<language::Node<'_>> {
    statement_ending_before(root, end).or_else(|| {
        (comment > 0)
            .then(|| statement_ending_before(root, end + comment))
            .flatten()
    })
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
        // does not directly follow the code.
        let comment = trailing_comment(text, line_start, line_end, end, root);
        let semicolon = usize::from(text[..end].ends_with(';'));
        let code_end = comment.unwrap_or(end - semicolon);
        let close_end = line_start + text[line_start..code_end].trim_end().len();
        if close_end == line_start {
            return Some(Completion::NewLine);
        }
        // A comment is not part of the statement, so the statement ends with the code.
        let statement_end = comment.map_or(end, |_| close_end);
        let comment_length = comment.map_or(0, |_| end - close_end);
        let statement = statement_ending_at(root, statement_end, comment_length);
        let complete = match statement {
            Some(statement) => is_complete(statement),
            None => {
                let mut node = root.descendant_for_byte_range(statement_end - 1, statement_end)?;
                while let Some(parent) = node.parent() {
                    if parent.end_byte() != statement_end {
                        break;
                    }
                    node = parent;
                }
                is_complete(node)
            }
        };
        if complete {
            return Some(
                if semicolon_optional
                    && statement.is_some()
                    && !text[..statement_end].ends_with(';')
                {
                    Completion::Edit(close_end..close_end, ";".into())
                } else {
                    Completion::NewLine
                },
            );
        }

        let line = &text[line_start..close_end];
        let new_line_when_unrepaired =
            line.trim().is_empty() || text[..statement_end].ends_with(['{', '}']);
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
            let Some(completed) = statement_ending_before(root, new_end)
                .filter(|node| node.start_byte() < close_end && is_complete(*node))
            else {
                continue;
            };
            if error_follows(completed, new_end) {
                continue;
            }
            return Some(Completion::Edit(close_end..replaced_end, suffix));
        }
        new_line_when_unrepaired.then_some(Completion::NewLine)
    })
}

/// Whether a line after the caret's line is indented deeper than that line, which means that
/// the statement goes on there and ends on one of the following lines.
fn continues_on_following_lines(text: &str, line_end: usize, indent: usize) -> bool {
    text[line_end..]
        .lines()
        .find_map(|line| {
            let content = line.trim_end();
            (!content.trim().is_empty()).then(|| content.len() - content.trim_start().len())
        })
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
                "fn main() {\n    foo(bar(baz(1)));ˇ\n}",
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
            // A statement that parses is left alone, also where IDEA would still add a
            // semicolon: after the last expression of a block it takes the value away.
            "fn value() -> i32 {\n    42ˇ\n}",
            "fn value() -> i32 {\n    compute(x);\n    42ˇ\n}",
            // The block is usually still open while its lines are written.
            "fn main() {\n    let x = 42;ˇ",
            "fn main() {\n    if x == 1 {ˇ",
            "fn main() {\n    // noteˇ",
            "fn main() {\n    let x = 42; // doneˇ",
            "fn main() {\n    let x = foo(1); // doneˇ",
            "fn main() {\n    let x = 42; /* done */ˇ",
            "fn main() { // noteˇ",
            // A comment is not part of the statement, so an error elsewhere does not matter.
            "fn a() {\n    let x = ;\n}\nfn b() {\n    foo(1); // noteˇ\n}",
            "fn main() {\n    foo();\n}ˇ\n",
        ] {
            assert_eq!(rust(marked), Outcome::NewLine, "{marked:?}");
        }
    }

    #[test]
    fn test_complete_statement_adds_ideas_semicolon_to_block_results() {
        // IDEA adds the semicolon to every statement that it has to fix, and a block that is
        // still open makes the parser ask for one. The value of the block is lost as in IDEA.
        for (marked, expected) in [
            (
                "fn value() -> i32 {\n    compute(xˇ\n}",
                "fn value() -> i32 {\n    compute(x);ˇ\n}",
            ),
            (
                "fn value() -> i32 {\n    compute(x)ˇ",
                "fn value() -> i32 {\n    compute(x);ˇ",
            ),
            (
                "fn main() {\n    if x == 1 {\n        foo(1ˇ\n    }\n}",
                "fn main() {\n    if x == 1 {\n        foo(1);ˇ\n    }\n}",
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
            (
                "function f() {\n  foo() // noteˇ\n}\n",
                "function f() {\n  foo();ˇ // note\n}\n",
            ),
            (
                "function f() {\n  foo(1 // noteˇ\n}\n",
                "function f() {\n  foo(1);ˇ // note\n}\n",
            ),
        ] {
            assert_eq!(
                complete(marked, &typescript),
                Outcome::Text(expected.to_owned()),
                "{marked:?}"
            );
        }
        assert_eq!(complete("foo();ˇ\n", &typescript), Outcome::NewLine);
        // The statement goes on after the line: nothing is put in the middle of it.
        assert_eq!(
            complete("const x = foo(\n  bar(1,ˇ\n  2)\n);\n", &typescript),
            Outcome::NewLine
        );
        assert_eq!(
            complete("foo(); // noteˇ\nfunction f( {\n", &typescript),
            Outcome::NewLine
        );
        assert_eq!(
            complete("const s = 'it\'s'; foo(1 // noteˇ\n", &typescript),
            Outcome::Text("const s = 'it\'s'; foo(1);ˇ // note\n".to_owned())
        );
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
        let go = Language::new(
            LanguageConfig {
                name: "Go".into(),
                ..Default::default()
            },
            Some(tree_sitter_go::LANGUAGE.into()),
        );
        // A language with a grammar that the command does not know is left alone too.
        assert_eq!(
            complete("func main() {\n\tfoo(1ˇ\n}\n", &go),
            Outcome::Nothing
        );
        assert_eq!(
            complete("func main() {\n\tfoo(1)ˇ\n}\n", &go),
            Outcome::Nothing
        );
    }

    #[test]
    fn test_closers() {
        assert_eq!(closers("foo(bar(1)")[0], ")");
        assert_eq!(closers("foo(bar(1")[0], "))");
        assert_eq!(closers("foo(1)")[0], "");
    }

    #[test]
    fn test_comment_in_text() {
        assert_eq!(
            comment_in_text("let s = \"a\\\\\"; foo(1 // note"),
            Some("let s = \"a\\\\\"; foo(1 ".len())
        );
        assert_eq!(
            comment_in_text("foo(\"a\\\" /* in the string */\") // note"),
            Some("foo(\"a\\\" /* in the string */\") ".len())
        );
        assert_eq!(comment_in_text("open(\"https://example.com/path\""), None);
        assert_eq!(
            comment_in_text("let x = 42; /* done */ "),
            Some("let x = 42; ".len())
        );
        assert_eq!(comment_in_text("let x = /* a */ 42"), None);
        assert_eq!(comment_in_text("let x = 42"), None);
    }

    #[test]
    fn test_complete_statement_finds_the_comment_behind_strings() {
        for (marked, expected) in [
            (
                "fn main() {\n    foo(bar('\"') // noteˇ\n}",
                "fn main() {\n    foo(bar('\"'));ˇ // note\n}",
            ),
            (
                "fn main() {\n    let s = \"a\\\\\"; foo(1 // noteˇ\n}",
                "fn main() {\n    let s = \"a\\\\\"; foo(1);ˇ // note\n}",
            ),
            (
                "fn main() {\n    open(\"https://example.com/path\"ˇ\n}",
                "fn main() {\n    open(\"https://example.com/path\");ˇ\n}",
            ),
            (
                "fn main() {\n    let c = '/'; foo(1 /* done */ˇ\n}",
                "fn main() {\n    let c = '/'; foo(1);ˇ /* done */\n}",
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

        let oversized = format!(
            "{}fn main() {{\n    foo(1ˇ\n}}\n",
            "// padding\n".repeat(MAX_DOCUMENT_BYTES / 11)
        );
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

        cx.set_state("fn main() {\n    foo(1  ;ˇ\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    foo(1);ˇ\n}");

        cx.set_state("fn main() {\n    let x = 42;ˇ\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    let x = 42;\n    ˇ\n}");

        cx.set_state("fn main() {\n    «let x = 42ˇ»\n}");
        cx.dispatch_action(CompleteCurrentStatement);
        cx.assert_editor_state("fn main() {\n    «let x = 42ˇ»\n}");
    }
}
