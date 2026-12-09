#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use editor::test::editor_lsp_test_context::EditorLspTestContext;

    #[test]
    fn test_search_everywhere_query_and_categories() {
        assert_eq!(parse_query("  render  "), (Category::All, "render"));
        assert_eq!(parse_query("f: render"), (Category::Files, "render"));
        assert_eq!(parse_query("s: Render::new"), (Category::Symbols, "Render::new"));
        assert_eq!(parse_query("a: open settings"), (Category::Actions, "open settings"));
        assert_eq!(parse_query("render::new"), (Category::All, "render::new"));
        assert_eq!(cycle_query("render"), "f: render");
        assert_eq!(cycle_query("f: render"), "s: render");
        assert_eq!(cycle_query("s: render"), "a: render");
        assert_eq!(cycle_query("a: render"), "render");
    }

    #[test]
    fn test_search_everywhere_ranking() {
        let exact = match_score("render", "Render").unwrap();
        let prefix = match_score("render", "RenderContext").unwrap();
        let substring = match_score("render", "ui/render.rs").unwrap();
        let fuzzy = match_score("render", "re_name_declarer").unwrap();
        assert!(exact > prefix && prefix > substring && substring > fuzzy);
        assert!(match_score("xyz", "render").is_none());
        assert!(match_score("файл", "Файл").is_some());
        assert!(match_score("rb", "render buffer").is_some());
    }

    #[gpui::test]
    async fn test_search_everywhere_files_symbols_actions_and_filters(cx: &mut TestAppContext) {
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        let uri = cx.buffer_lsp_url.clone();
        let _requests = cx.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(
            move |params, _, _| {
                let uri = uri.clone();
                async move {
                    assert!(!params.query.is_empty());
                    #[allow(deprecated)]
                    let symbol = lsp::SymbolInformation {
                        name: "file_symbol".into(),
                        kind: lsp::SymbolKind::FUNCTION,
                        tags: None,
                        deprecated: None,
                        location: lsp::Location::new(
                            uri,
                            lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 0)),
                        ),
                        container_name: None,
                    };
                    Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![symbol])))
                }
            },
        );

        let workspace = cx.workspace.clone();
        workspace.update_in(&mut cx.cx, |workspace, window, cx| {
            SearchEverywhereModal::toggle(workspace, window, cx);
        });
        let picker = workspace.read_with(&cx.cx, |workspace, cx| {
            workspace.active_modal::<SearchEverywhereModal>(cx).unwrap().read(cx).picker.clone()
        });
        cx.run_until_parked();
        // Empty query offers recent files and available actions, not a global LSP scan.
        picker.read_with(&cx.cx, |picker, _| {
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Files));
        });

        picker.update_in(&mut cx.cx, |picker, window, cx| picker.set_query("file", window, cx));
        cx.run_until_parked();
        picker.read_with(&cx.cx, |picker, _| {
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Files));
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Symbols));
        });

        picker.update_in(&mut cx.cx, |picker, window, cx| picker.set_query("a: file", window, cx));
        cx.run_until_parked();
        picker.read_with(&cx.cx, |picker, _| {
            assert!(!picker.delegate.results.is_empty());
            assert!(picker.delegate.results.iter().all(|entry| entry.category() == Category::Actions));
        });

        picker.update_in(&mut cx.cx, |picker, window, cx| picker.set_query("f: file.rs", window, cx));
        cx.run_until_parked();
        picker.read_with(&cx.cx, |picker, _| {
            assert!(!picker.delegate.results.is_empty());
            assert!(picker.delegate.results.iter().all(|entry| entry.category() == Category::Files));
        });
    }
}
