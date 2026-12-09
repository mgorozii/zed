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
