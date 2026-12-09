//! A single picker for project files, LSP symbols and currently available actions.
use std::sync::Arc;

use command_palette_hooks::CommandPaletteFilter;
use editor::{Bias, Editor, SelectionEffects, scroll::Autoscroll};
use gpui::{
    Action, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ParentElement, Render, Task, TaskExt, WeakEntity, Window, actions,
};
use picker::{Picker, PickerDelegate};
use project::{Project, ProjectPath, Symbol, lsp_store::SymbolLocation};
use ui::{Button, Label, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt;
use workspace::{ModalView, Workspace};

use super::humanize_action_name;

actions!(
    command_palette,
    [
        /// Searches files, symbols and available actions in one picker.
        SearchEverywhere,
        /// Cycles the Search Everywhere category, retaining the query.
        CycleSearchEverywhereCategory,
    ]
);

const MAX_PER_CATEGORY: usize = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Category {
    All,
    Files,
    Symbols,
    Actions,
}

impl Category {
    fn includes(self, other: Self) -> bool {
        self == Self::All || self == other
    }

    fn with_query(self, query: &str) -> String {
        match self {
            Self::All => query.to_owned(),
            Self::Files => format!("f: {query}"),
            Self::Symbols => format!("s: {query}"),
            Self::Actions => format!("a: {query}"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Files => "File",
            Self::Symbols => "Symbol",
            Self::Actions => "Action",
        }
    }
}

fn parse_query(query: &str) -> (Category, &str) {
    let query = query.trim();
    for (prefix, category) in [
        ("f:", Category::Files),
        ("s:", Category::Symbols),
        ("a:", Category::Actions),
    ] {
        if let Some(query) = query.strip_prefix(prefix) {
            return (category, query.trim());
        }
    }
    (Category::All, query)
}

fn cycle_query(query: &str) -> String {
    let (category, query) = parse_query(query);
    match category {
        Category::All => format!("f: {query}"),
        Category::Files => format!("s: {query}"),
        Category::Symbols => format!("a: {query}"),
        Category::Actions => query.to_owned(),
    }
}

// One score scale for every source. Strong matches always precede fuzzy
// subsequences; bounded length penalties avoid favoring long paths.
fn match_score(query: &str, candidate: &str) -> Option<i32> {
    let query = query.to_lowercase();
    let candidate = candidate.to_lowercase();
    let penalty = candidate.chars().count().min(60) as i32;
    if query.is_empty() {
        return Some(0);
    }
    if query == candidate {
        return Some(400);
    }
    if candidate.starts_with(&query) {
        return Some(300 - penalty);
    }
    if candidate.contains(&query) {
        return Some(200 - penalty);
    }
    let mut chars = candidate.chars();
    for needle in query.chars() {
        chars.find(|ch| *ch == needle)?;
    }
    Some(100 - penalty)
}

fn file_score(query: &str, path: &str) -> Option<i32> {
    let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match_score(query, filename).max(match_score(query, path))
}

enum Target {
    File(ProjectPath),
    Symbol(Symbol),
    Action(Box<dyn Action>),
}

// Boxed actions use the Action trait's cloning API instead of relying on
// concrete action types.
impl Target {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => a == b,
            (Self::Symbol(a), Self::Symbol(b)) => {
                a.name == b.name && a.path == b.path && a.range == b.range
            }
            (Self::Action(a), Self::Action(b)) => a.name() == b.name(),
            _ => false,
        }
    }

    fn clone_target(&self) -> Self {
        match self {
            Self::File(path) => Self::File(path.clone()),
            Self::Symbol(symbol) => Self::Symbol(symbol.clone()),
            Self::Action(action) => Self::Action(action.boxed_clone()),
        }
    }
}

struct SearchResult {
    title: String,
    detail: String,
    score: i32,
    target: Target,
}

impl SearchResult {
    fn category(&self) -> Category {
        match &self.target {
            Target::File(_) => Category::Files,
            Target::Symbol(_) => Category::Symbols,
            Target::Action(_) => Category::Actions,
        }
    }
}

pub(super) struct SearchEverywhereModal {
    picker: Entity<Picker<SearchDelegate>>,
}

impl SearchEverywhereModal {
    pub(super) fn toggle(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if workspace.active_modal::<Self>(cx).is_some() {
            workspace.hide_modal(window, cx);
            return;
        }
        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }
        let Some(previous_focus) = window.focused(cx) else {
            return;
        };
        let filter = CommandPaletteFilter::try_global(cx);
        let actions = window.available_actions(cx)
            .into_iter()
            .filter(|action| {
                !filter.is_some_and(|filter| filter.is_hidden(&**action))
                    && action.name() != "command_palette::CycleSearchEverywhereCategory"
                    && action.name() != "command_palette::SearchEverywhere"
            })
            .map(|action| (humanize_action_name(action.name()), action))
            .collect::<Vec<_>>();
        let project = workspace.project().clone();
        let recent = workspace.recent_navigation_history(Some(MAX_PER_CATEGORY), cx)
            .into_iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>();
        let workspace_handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, move |window, cx| {
            let delegate = SearchDelegate {
                modal: cx.entity().downgrade(),
                workspace: workspace_handle,
                project,
                actions,
                recent,
                previous_focus,
                results: Vec::new(),
                category: Category::All,
                selected: 0,
                selection_pinned: false,
                generation: 0,
            };
            let picker = cx.new(|cx| {
                Picker::uniform_list(delegate, window, cx)
                    .initial_width(rems(38.0))
                    .reopenable(false, cx)
                    .show_scrollbar(true)
            });
            Self { picker }
        });
    }

    fn cycle_category(
        &mut self,
        _: &CycleSearchEverywhereCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            let query = cycle_query(&picker.query(cx));
            picker.set_query(&query, window, cx);
        });
    }
}

impl ModalView for SearchEverywhereModal {}
impl EventEmitter<DismissEvent> for SearchEverywhereModal {}

impl Focusable for SearchEverywhereModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for SearchEverywhereModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("SearchEverywhere")
            .on_action(cx.listener(Self::cycle_category))
            .child(self.picker.clone())
    }
}

struct SearchDelegate {
    modal: WeakEntity<SearchEverywhereModal>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    actions: Vec<(String, Box<dyn Action>)>,
    recent: Vec<ProjectPath>,
    previous_focus: FocusHandle,
    results: Vec<SearchResult>,
    category: Category,
    selected: usize,
    selection_pinned: bool,
    generation: u64,
}

impl SearchDelegate {
    fn merge(&mut self, generation: u64, results: Vec<SearchResult>) {
        if self.generation != generation {
            return;
        }
        let selected = self.selection_pinned
            .then(|| self.results.get(self.selected).map(|result| result.target.clone_target()))
            .flatten();
        self.results.extend(results);
        self.results.sort_by(|a, b| {
            b.score.cmp(&a.score)
                .then_with(|| a.category().cmp(&b.category()))
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.detail.cmp(&b.detail))
        });
        let mut counts = [0; 4];
        let mut seen: Vec<Target> = Vec::new();
        self.results.retain(|entry| {
            let count = &mut counts[entry.category() as usize];
            if *count >= MAX_PER_CATEGORY
                || seen.iter().any(|target| target.same_target(&entry.target))
            {
                return false;
            }
            *count += 1;
            seen.push(entry.target.clone_target());
            true
        });
        self.selected = selected
            .and_then(|target| self.results.iter().position(|result| result.target.same_target(&target)))
            .unwrap_or(0);
    }
}

impl PickerDelegate for SearchDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "search everywhere"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Search files, symbols and actions…".into()
    }

    fn match_count(&self) -> usize {
        self.results.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selection_pinned |= self.selected != ix;
        self.selected = ix;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.generation += 1;
        let generation = self.generation;
        let (category, query) = parse_query(&query);
        self.category = category;
        self.results.clear();
        self.selected = 0;
        self.selection_pinned = false;
        let query = query.to_owned();

        let mut immediate = Vec::new();
        if category.includes(Category::Actions) {
            for (name, action) in &self.actions {
                let score = match_score(&query, name)
                    .max(match_score(&query, action.name()));
                if let Some(score) = score {
                    immediate.push(SearchResult {
                        title: name.clone(),
                        detail: String::new(),
                        score,
                        target: Target::Action(action.boxed_clone()),
                    });
                }
            }
        }
        if category.includes(Category::Files) && query.is_empty() {
            let path_style = self.project.read(cx).path_style(cx);
            for (index, path) in self.recent.iter().enumerate() {
                immediate.push(SearchResult {
                    title: path.path.display(path_style).to_string(),
                    detail: "Recent".into(),
                    score: 100 - index as i32,
                    target: Target::File(path.clone()),
                });
            }
        }
        self.merge(generation, immediate);
        if query.is_empty() {
            return Task::ready(());
        }

        // Snapshot traversal happens on the background executor, not in the
        // UI thread. Worktree identity distinguishes duplicate relative paths.
        let file_task = if category.includes(Category::Files) {
            let worktrees = self.project.read(cx).visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).snapshot())
                .collect::<Vec<_>>();
            let recent = self.recent.clone();
            let query = query.clone();
            Some(cx.background_spawn(async move {
                let mut matches = Vec::new();
                let prune = |matches: &mut Vec<(i32, String, String, ProjectPath)>| {
                    matches.sort_by(|a, b| b.0.cmp(&a.0)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| a.3.cmp(&b.3)));
                    matches.truncate(MAX_PER_CATEGORY);
                };
                for tree in worktrees {
                    for entry in tree.files(false, 0) {
                        let label = entry.path.display(tree.path_style()).to_string();
                        if let Some(score) = file_score(&query, &label) {
                            let path = ProjectPath {
                                worktree_id: tree.id(),
                                path: entry.path.clone(),
                            };
                            // Recency breaks ties without overtaking the next
                            // match-quality tier.
                            let score = score + if recent.contains(&path) { 5 } else { 0 };
                            matches.push((score, label, tree.root_name_str().to_owned(), path));
                            if matches.len() >= MAX_PER_CATEGORY * 4 {
                                prune(&mut matches);
                            }
                        }
                    }
                }
                prune(&mut matches);
                matches
            }))
        } else {
            None
        };
        let path_style = self.project.read(cx).path_style(cx);
        let symbol_task = if category.includes(Category::Symbols) {
            Some(self.project.update(cx, |project, cx| project.symbols(&query, cx)))
        } else {
            None
        };

        cx.spawn_in(window, async move |picker, cx| {
            if let Some(file_task) = file_task {
                let results = file_task.await.into_iter().map(|(score, title, detail, path)| {
                    SearchResult { title, detail, score, target: Target::File(path) }
                }).collect();
                picker.update(cx, |picker, cx| {
                    picker.delegate.merge(generation, results);
                    cx.notify();
                }).ok();
            }
            if let Some(symbol_task) = symbol_task
                && let Some(symbols) = symbol_task.await.log_err()
            {
                let query_filter = query.rsplit_once("::").map_or(query.as_str(), |(_, suffix)| suffix);
                let mut results = Vec::new();
                for symbol in symbols {
                    if let Some(score) = match_score(query_filter, &symbol.name)
                        .max(match_score(query_filter, symbol.label.filter_text()))
                    {
                        let detail = match &symbol.path {
                            SymbolLocation::InProject(path) => {
                                // Relative path is included in the result to
                                // distinguish identically named symbols.
                                path.path.display(path_style).to_string()
                            }
                            SymbolLocation::OutsideProject { abs_path, .. } => abs_path.display().to_string(),
                        };
                        results.push(SearchResult {
                            title: symbol.name.clone(),
                            detail,
                            score,
                            target: Target::Symbol(symbol),
                        });
                    }
                }
                picker.update(cx, |picker, cx| {
                    picker.delegate.merge(generation, results);
                    cx.notify();
                }).ok();
            }
        })
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(result) = self.results.get(self.selected) else {
            return;
        };
        let target = result.target.clone_target();
        window.focus(&self.previous_focus, cx);
        self.dismissed(window, cx);
        match target {
            Target::Action(action) => window.dispatch_action(action, cx),
            Target::File(path) => {
                if let Some(task) = self.workspace.update(cx, |workspace, cx| {
                    let pane = secondary.then(|| workspace.adjacent_pane(window, cx).downgrade());
                    workspace.open_path(path, pane, true, window, cx)
                }).log_err() {
                    task.detach_and_log_err(cx);
                }
            }
            Target::Symbol(symbol) => {
                let buffer = self.project.update(cx, |project, cx| {
                    project.open_buffer_for_symbol(&symbol, cx)
                });
                let workspace = self.workspace.clone();
                cx.spawn_in(window, async move |_, cx| {
                    let buffer = buffer.await?;
                    workspace.update_in(cx, |workspace, window, cx| {
                        let position = buffer.read(cx).clip_point_utf16(symbol.range.start, Bias::Left);
                        let pane = if secondary {
                            workspace.adjacent_pane(window, cx)
                        } else {
                            workspace.active_pane().clone()
                        };
                        let editor = workspace.open_project_item::<Editor>(
                            secondary.then_some(pane), buffer, true, true, true, true, window, cx,
                        );
                        editor.update(cx, |editor, cx| {
                            let snapshot = editor.buffer().read(cx).snapshot(cx);
                            let Some(buffer_snapshot) = snapshot.as_singleton() else {
                                return;
                            };
                            let Some(anchor) = snapshot.anchor_in_buffer(buffer_snapshot.anchor_before(position)) else {
                                return;
                            };
                            editor.change_selections(
                                SelectionEffects::scroll(Autoscroll::center()).unfold(),
                                window, cx, |selections| selections.select_ranges([anchor..anchor]),
                            );
                        });
                    })?;
                    anyhow::Ok(())
                }).detach_and_log_err(cx);
            }
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.modal.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }

    fn render_header(&self, _: &mut Window, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        let picker = cx.weak_entity();
        Some(
            h_flex().p_2().gap_1()
                .child(Label::new(format!("Search · {}", self.category.label())))
                .children([
                    (Category::All, "search-all", "All"),
                    (Category::Files, "search-files", "Files"),
                    (Category::Symbols, "search-symbols", "Symbols"),
                    (Category::Actions, "search-actions", "Actions"),
                ].map(|(category, id, label)| {
                    let picker = picker.clone();
                    Button::new(id, label).on_click(move |_, window, cx| {
                        picker.update(cx, |picker, cx| {
                            let query = picker.query(cx);
                            let (_, query) = parse_query(&query);
                            picker.set_query(&category.with_query(query), window, cx);
                        }).ok();
                    })
                }))
                .into_any_element()
        )
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<ListItem> {
        let result = self.results.get(ix)?;
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(h_flex().w_full().gap_2().justify_between()
                    .child(v_flex().min_w_0()
                        .child(Label::new(result.title.clone()).truncate())
                        .child(Label::new(result.detail.clone()).size(LabelSize::Small).truncate()))
                    .child(Label::new(result.category().label()).size(LabelSize::Small)))
        )
    }
}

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
        cx.update(|cx| {
            let app_state = workspace::AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            menu::init();
            workspace::init(app_state, cx);
        });
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        cx.set_state("fn file_symbol() {\n    let x = 1;\n}ˇ");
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
                            lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 14)),
                        ),
                        container_name: None,
                    };
                    Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![symbol])))
                }
            },
        );

        let workspace = cx.workspace.clone();
        workspace.update_in(&mut *cx.cx, |workspace, window, cx| {
            SearchEverywhereModal::toggle(workspace, window, cx);
        });
        let picker = workspace.read_with(&*cx.cx, |workspace, cx| {
            workspace.active_modal::<SearchEverywhereModal>(cx).unwrap().read(cx).picker.clone()
        });
        cx.run_until_parked();
        // Empty query offers recent files and available actions, not a global LSP scan.
        picker.read_with(&*cx.cx, |picker, _| {
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Files));
        });

        picker.update_in(&mut *cx.cx, |picker, window, cx| picker.set_query("file", window, cx));
        cx.run_until_parked();
        picker.read_with(&*cx.cx, |picker, _| {
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Files));
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Symbols));
            assert!(picker.delegate.results.iter().any(|entry| entry.category() == Category::Actions));
        });

        picker.update_in(&mut *cx.cx, |picker, window, cx| picker.set_query("a: file", window, cx));
        cx.run_until_parked();
        picker.read_with(&*cx.cx, |picker, _| {
            assert!(!picker.delegate.results.is_empty());
            assert!(picker.delegate.results.iter().all(|entry| entry.category() == Category::Actions));
        });

        picker.update_in(&mut *cx.cx, |picker, window, cx| picker.set_query("f: file.rs", window, cx));
        cx.run_until_parked();
        picker.read_with(&*cx.cx, |picker, _| {
            assert!(!picker.delegate.results.is_empty());
            assert!(picker.delegate.results.iter().all(|entry| entry.category() == Category::Files));
        });

        // A superseded response must not reintroduce a result from another category.
        picker.update(&mut *cx.cx, |picker, _| {
            let generation = picker.delegate.generation;
            picker.delegate.merge(generation - 1, vec![SearchResult {
                title: "stale".into(),
                detail: String::new(),
                score: 1000,
                target: Target::Action(menu::Confirm.boxed_clone()),
            }]);
            assert!(picker.delegate.results.iter().all(|entry| entry.category() == Category::Files));
        });

        // Confirming a symbol must navigate to its actual range.
        picker.update_in(&mut *cx.cx, |picker, window, cx| picker.set_query("s: file_symbol", window, cx));
        cx.run_until_parked();
        picker.read_with(&*cx.cx, |picker, _| {
            assert_eq!(picker.delegate.results[0].category(), Category::Symbols);
        });
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        cx.assert_editor_state("fn ˇfile_symbol() {\n    let x = 1;\n}");
    }
}
