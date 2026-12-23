//! One picker for project files, language server symbols and the actions that are available now.
use fuzzy_nucleo::{
    MaxResults, PathMatchOptions, StringMatch, StringMatchCandidate, StringMatchOptions,
    match_strings, match_strings_async,
};
use gpui::{
    Action, AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ParentElement, Render, SharedString, Styled, Task, TaskExt, WeakEntity, Window, actions,
};
use picker::{Picker, PickerDelegate};
use project::{Candidates, PathMatchCandidateSet, Project, ProjectPath, WorktreeId};
use std::sync::Arc;
use ui::{
    Button, ButtonStyle, Color, Label, LabelSize, ListItem, ListItemSpacing, TintColor, prelude::*,
};

use super::{humanize_action_name, normalize_action_query};
use command_palette_hooks::CommandPaletteFilter;
use editor::{Bias, Editor, SelectionEffects, scroll::Autoscroll};
use project::{Symbol, lsp_store::SymbolLocation};
use util::ResultExt;
use workspace::{ModalView, Workspace};

actions!(
    command_palette,
    [
        /// Searches files, symbols and the available actions in one picker.
        SearchEverywhere,
        /// Moves Search Everywhere to the next category.
        NextSearchEverywhereCategory,
        /// Moves Search Everywhere to the previous category.
        PreviousSearchEverywhereCategory,
    ]
);

const MAX_RESULTS: usize = 60;

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
enum Category {
    #[default]
    All,
    Files,
    Symbols,
    Actions,
}

impl Category {
    const ALL: [Self; 4] = [Self::All, Self::Files, Self::Symbols, Self::Actions];

    fn includes(self, other: Self) -> bool {
        self == Self::All || self == other
    }

    fn next(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::All, false) => Self::Files,
            (Self::Files, false) => Self::Symbols,
            (Self::Symbols, false) => Self::Actions,
            (Self::Actions, false) => Self::All,
            (Self::All, true) => Self::Actions,
            (Self::Files, true) => Self::All,
            (Self::Symbols, true) => Self::Files,
            (Self::Actions, true) => Self::Symbols,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Files => "Files",
            Self::Symbols => "Symbols",
            Self::Actions => "Actions",
        }
    }
}

fn string_options() -> StringMatchOptions<'static> {
    StringMatchOptions {
        max_results: MaxResults::limit::<MAX_RESULTS>(),
        ..Default::default()
    }
}

enum Target {
    File(ProjectPath),
    Symbol(Symbol),
    Action(Box<dyn Action>),
}

impl Target {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(first), Self::File(second)) => first == second,
            (Self::Symbol(first), Self::Symbol(second)) => {
                first.name == second.name
                    && first.path == second.path
                    && first.range == second.range
            }
            (Self::Action(first), Self::Action(second)) => first.name() == second.name(),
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
    score: f64,
    target: Target,
}

impl SearchResult {
    fn clone_result(&self) -> Self {
        Self {
            title: self.title.clone(),
            detail: self.detail.clone(),
            score: self.score,
            target: self.target.clone_target(),
        }
    }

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
        let picker_actions = [
            SearchEverywhere.name(),
            NextSearchEverywhereCategory.name(),
            PreviousSearchEverywhereCategory.name(),
        ];
        let filter = CommandPaletteFilter::try_global(cx);
        let actions = window
            .available_actions(cx)
            .into_iter()
            .filter(|action| {
                !filter.is_some_and(|filter| filter.is_hidden(&**action))
                    && !picker_actions.contains(&action.name())
            })
            .map(|action| (humanize_action_name(action.name()), action))
            .collect::<Vec<_>>();
        let project = workspace.project().clone();
        let workspace_handle = cx.weak_entity();
        let recent = workspace
            .recent_navigation_history(Some(MAX_RESULTS), cx)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        workspace.toggle_modal(window, cx, move |window, cx| {
            // An action is searched by its humanized name and by its full name.
            let action_candidates = actions
                .iter()
                .enumerate()
                .flat_map(|(index, (name, action))| {
                    [
                        StringMatchCandidate::new(index * 2, name.clone()),
                        StringMatchCandidate::new(index * 2 + 1, action.name()),
                    ]
                })
                .collect();
            let delegate = SearchDelegate {
                modal: cx.entity().downgrade(),
                workspace: workspace_handle,
                project,
                actions,
                action_candidates,
                recent,
                previous_focus,
                results: Vec::new(),
                listed: Vec::new(),
                symbols: Vec::new(),
                category: Category::default(),
                selected: 0,
                symbol_search: None,
                symbols_pending: false,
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

    fn select_adjacent_category(
        &mut self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            let category = picker.delegate.category.next(backwards);
            select_category(picker, category, window, cx);
        });
    }

    fn select_next_category(
        &mut self,
        _: &NextSearchEverywhereCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_adjacent_category(false, window, cx);
    }

    fn select_previous_category(
        &mut self,
        _: &PreviousSearchEverywhereCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_adjacent_category(true, window, cx);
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
            .on_action(cx.listener(Self::select_next_category))
            .on_action(cx.listener(Self::select_previous_category))
            .child(self.picker.clone())
    }
}

struct SearchDelegate {
    modal: WeakEntity<SearchEverywhereModal>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    actions: Vec<(String, Box<dyn Action>)>,
    action_candidates: Vec<StringMatchCandidate>,
    recent: Vec<ProjectPath>,
    previous_focus: FocusHandle,
    results: Vec<SearchResult>,
    category: Category,
    selected: usize,
    /// The files and actions of the query, and its symbols once the language server has
    /// answered. The list is built again whenever one of them arrives.
    listed: Vec<SearchResult>,
    symbols: Vec<SearchResult>,
    symbol_search: Option<Task<()>>,
    /// The language server is still answering, so an empty list is not the final one.
    symbols_pending: bool,
}

fn select_category(
    picker: &mut Picker<SearchDelegate>,
    category: Category,
    window: &mut Window,
    cx: &mut Context<Picker<SearchDelegate>>,
) {
    if picker.delegate.category == category {
        return;
    }
    picker.delegate.category = category;
    picker.refresh(window, cx);
}

impl SearchDelegate {
    /// Builds the list from the files, actions and symbols found so far. It runs whenever a
    /// part of them arrives, so the selected target stays selected when the new list has it.
    fn combine(&mut self) {
        let kept_target = self
            .results
            .get(self.selected)
            .map(|result| result.target.clone_target());
        self.results.clear();
        for result in self
            .listed
            .iter()
            .chain(self.symbols.iter())
            .map(SearchResult::clone_result)
        {
            let count = self
                .results
                .iter()
                .filter(|existing| existing.category() == result.category())
                .count();
            if count == MAX_RESULTS
                || self
                    .results
                    .iter()
                    .any(|existing| existing.target.same_target(&result.target))
            {
                continue;
            }
            self.results.push(result);
        }
        self.results.sort_by(|first, second| {
            second
                .score
                .total_cmp(&first.score)
                .then_with(|| first.category().cmp(&second.category()))
                .then_with(|| first.title.cmp(&second.title))
                .then_with(|| first.detail.cmp(&second.detail))
        });
        self.selected = kept_target
            .and_then(|target| {
                self.results
                    .iter()
                    .position(|result| result.target.same_target(&target))
            })
            .unwrap_or(0);
    }

    fn action_results(&self, matches: impl IntoIterator<Item = StringMatch>) -> Vec<SearchResult> {
        matches
            .into_iter()
            .filter_map(|string_match| {
                let (name, action) = self.actions.get(string_match.candidate_id / 2)?;
                Some(SearchResult {
                    title: name.clone(),
                    detail: String::new(),
                    score: string_match.score,
                    target: Target::Action(action.boxed_clone()),
                })
            })
            .collect()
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

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<SharedString> {
        // "No matching symbols" would be wrong while the language server is still answering.
        if self.symbols_pending {
            return None;
        }
        Some(
            match self.category {
                Category::All => "No matches",
                Category::Files => "No matching files",
                Category::Symbols => "No matching symbols",
                Category::Actions => "No matching actions",
            }
            .into(),
        )
    }

    fn match_count(&self) -> usize {
        self.results.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.symbol_search = None;
        self.symbols.clear();
        self.symbols_pending = self.category.includes(Category::Symbols);
        let query = query.trim().to_owned();

        if query.is_empty() {
            let path_style = self.project.read(cx).path_style(cx);
            self.listed = self
                .recent
                .iter()
                .map(|path| SearchResult {
                    title: path.path.display(path_style).to_string(),
                    detail: "Recent".into(),
                    score: 0.,
                    target: Target::File(path.clone()),
                })
                .collect();
            self.combine();
            return Task::ready(());
        }

        // Actions and files arrive together, so that the first list is already in its final
        // order: Enter right after typing must open the row that was on screen.
        let action_matches = self.category.includes(Category::Actions).then(|| {
            let candidates = self.action_candidates.clone();
            let query = normalize_action_query(&query);
            let executor = cx.background_executor().clone();
            cx.background_spawn(async move {
                match_strings_async(&candidates, &query, string_options(), executor).await
            })
        });
        let file_matches = self.category.includes(Category::Files).then(|| {
            let project = self.project.read(cx);
            let mut worktrees = project.visible_worktrees(cx);
            let include_root_name = worktrees.next().is_some() && worktrees.next().is_some();
            let candidate_sets = project
                .visible_worktrees(cx)
                .map(|worktree| PathMatchCandidateSet {
                    snapshot: worktree.read(cx).snapshot(),
                    include_ignored: false,
                    include_root_name,
                    candidates: Candidates::Files,
                })
                .collect::<Vec<_>>();
            let query = query.clone();
            let executor = cx.background_executor().clone();
            cx.background_spawn(async move {
                fuzzy_nucleo::match_path_sets(
                    &candidate_sets,
                    &query,
                    &None,
                    PathMatchOptions {
                        max_results: MaxResults::limit::<MAX_RESULTS>(),
                        ..Default::default()
                    },
                    executor,
                )
                .await
            })
        });
        let path_style = self.project.read(cx).path_style(cx);
        let update = cx.spawn_in(window, async move |picker, cx| {
            let action_matches = match action_matches {
                Some(matches) => matches.await,
                None => Vec::new(),
            };
            let file_results = match file_matches {
                Some(matches) => matches
                    .await
                    .into_iter()
                    .map(|path_match| SearchResult {
                        title: path_match.path.display(path_style).to_string(),
                        detail: if path_match.path_prefix.is_empty() {
                            String::new()
                        } else {
                            path_match.path_prefix.display(path_style).to_string()
                        },
                        score: path_match.score,
                        target: Target::File(ProjectPath {
                            worktree_id: WorktreeId::from_usize(path_match.worktree_id),
                            path: path_match.path.clone(),
                        }),
                    })
                    .collect::<Vec<_>>(),
                None => Vec::new(),
            };
            picker
                .update(cx, |picker, _| {
                    let delegate = &mut picker.delegate;
                    let action_results = delegate.action_results(action_matches);
                    delegate.listed = action_results.into_iter().chain(file_results).collect();
                    delegate.combine();
                })
                .log_err();
        });

        // Symbols join the list when the language server answers. The picker does not wait for
        // them, because a slow server would hold Enter.
        if self.category.includes(Category::Symbols) {
            let symbols = self
                .project
                .update(cx, |project, cx| project.symbols(&query, cx));
            // A language server narrows a path like `Foo::bar` by its container itself, and a
            // symbol label holds only the name, so the labels are filtered by the last segment.
            let name = query
                .rsplit_once("::")
                .map_or(query.as_str(), |(_, suffix)| suffix)
                .to_owned();
            let path_style = self.project.read(cx).path_style(cx);
            self.symbol_search = Some(cx.spawn_in(window, async move |picker, cx| {
                // A failed request is a query without symbols.
                let symbols = symbols.await.log_err().unwrap_or_default();
                let candidates = symbols
                    .iter()
                    .enumerate()
                    .map(|(index, symbol)| {
                        StringMatchCandidate::new(index, symbol.label.filter_text())
                    })
                    .collect::<Vec<_>>();
                let matches = cx
                    .background_spawn(
                        async move { match_strings(&candidates, &name, string_options()) },
                    )
                    .await;
                let results = matches.into_iter().filter_map(|string_match| {
                    let symbol = symbols.get(string_match.candidate_id)?;
                    let detail = match &symbol.path {
                        SymbolLocation::InProject(path) => {
                            path.path.display(path_style).to_string()
                        }
                        SymbolLocation::OutsideProject { abs_path, .. } => {
                            abs_path.display().to_string()
                        }
                    };
                    Some(SearchResult {
                        title: symbol.name.clone(),
                        detail,
                        score: string_match.score,
                        target: Target::Symbol(symbol.clone()),
                    })
                });
                picker
                    .update(cx, |picker, cx| {
                        let delegate = &mut picker.delegate;
                        delegate.symbols = results.collect();
                        delegate.symbols_pending = false;
                        delegate.combine();
                        cx.notify();
                    })
                    .log_err();
            }));
        }
        update
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let target = self
            .results
            .get(self.selected)
            .map(|result| result.target.clone_target());
        window.focus(&self.previous_focus, cx);
        self.dismissed(window, cx);
        match target {
            Some(Target::Action(action)) => window.dispatch_action(action, cx),
            Some(Target::File(path)) => {
                if let Ok(task) = self.workspace.update(cx, |workspace, cx| {
                    let pane = secondary.then(|| workspace.adjacent_pane(window, cx).downgrade());
                    workspace.open_path(path, pane, true, window, cx)
                }) {
                    task.detach_and_log_err(cx);
                }
            }
            Some(Target::Symbol(symbol)) => {
                let buffer = self.project.update(cx, |project, cx| {
                    project.open_buffer_for_symbol(&symbol, cx)
                });
                let workspace = self.workspace.clone();
                cx.spawn_in(window, async move |_, cx| {
                    let buffer = buffer.await?;
                    workspace.update_in(cx, |workspace, window, cx| {
                        let position = buffer
                            .read(cx)
                            .clip_point_utf16(symbol.range.start, Bias::Left);
                        let pane = if secondary {
                            workspace.adjacent_pane(window, cx)
                        } else {
                            workspace.active_pane().clone()
                        };
                        let editor = workspace.open_project_item::<Editor>(
                            secondary.then_some(pane),
                            buffer,
                            true,
                            true,
                            true,
                            true,
                            window,
                            cx,
                        );
                        editor.update(cx, |editor, cx| {
                            let snapshot = editor.buffer().read(cx).snapshot(cx);
                            let Some(buffer_snapshot) = snapshot.as_singleton() else {
                                return;
                            };
                            let Some(anchor) =
                                snapshot.anchor_in_buffer(buffer_snapshot.anchor_before(position))
                            else {
                                return;
                            };
                            editor.change_selections(
                                SelectionEffects::scroll(Autoscroll::center()).unfold(),
                                window,
                                cx,
                                |selections| selections.select_ranges([anchor..anchor]),
                            );
                        });
                    })?;
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
            }
            None => {}
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(modal) = self.modal.upgrade() {
            modal.update(cx, |_, cx| cx.emit(DismissEvent));
        }
    }

    fn searchbar_trailer(
        &self,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        // The picker draws its header only with results, and the category must stay visible.
        Some(
            h_flex()
                .gap_1()
                .children(
                    Category::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, category)| {
                            div()
                                .debug_selector(move || category.label().to_string())
                                .child(
                                    Button::new(
                                        ("search-everywhere-category", index),
                                        category.label(),
                                    )
                                    .label_size(LabelSize::Small)
                                    .toggle_state(self.category == category)
                                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                                    .on_click(cx.listener(
                                        move |picker, _, window, cx| {
                                            select_category(picker, category, window, cx)
                                        },
                                    )),
                                )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<ListItem> {
        let result = self.results.get(index)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    v_flex()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .justify_between()
                                .child(Label::new(result.title.clone()).truncate())
                                .child(
                                    Label::new(result.category().label())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                        )
                        // Rows of a uniform list need the same height, so the detail stays
                        // also when it is empty.
                        .child(
                            Label::new(result.detail.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor::Editor;
    use futures::{StreamExt, channel::mpsc::UnboundedReceiver};
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use language::{FakeLspAdapter, rust_lang};
    use project::{FakeFs, ProjectPath};
    use serde_json::json;
    use settings::KeymapFile;
    use std::{cell::Cell, path::Path, rc::Rc, time::Duration};
    use workspace::MultiWorkspace;

    const TEST_KEYMAP: &str = r#"[
        {
            "bindings": {
                "enter": "menu::Confirm",
                "escape": "menu::Cancel",
                "down": "menu::SelectNext",
                "tab": "menu::SelectNext",
                "shift-tab": "menu::SelectPrevious",
                "shift shift": "command_palette::SearchEverywhere"
            }
        },
        {
            "context": "SearchEverywhere > Picker > Editor",
            "bindings": {
                "tab": "command_palette::NextSearchEverywhereCategory",
                "shift-tab": "command_palette::PreviousSearchEverywhereCategory"
            }
        }
    ]"#;

    /// A project with three empty Rust files and a language server for them.
    async fn init(
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, UnboundedReceiver<lsp::FakeLanguageServer>) {
        cx.update(|cx| {
            let app_state = workspace::AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            menu::init();
            workspace::init(app_state, cx);
            crate::init(cx);
            cx.bind_keys(KeymapFile::load_panic_on_failure(TEST_KEYMAP, cx));
        });

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/root"),
            json!({
                "dir": {
                    "statement_completion.rs": "",
                    "file.rs": "",
                    "other.rs": ""
                }
            }),
        )
        .await;
        let project = Project::test(fs, [Path::new("/root")], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(rust_lang());
        let fake_servers = language_registry.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                capabilities: lsp::ServerCapabilities {
                    workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        (project, fake_servers)
    }

    /// Opens `dir/file.rs`, which starts its language server and puts the file in the recent
    /// history.
    async fn open_file(
        cx: &mut VisualTestContext,
        project: &Entity<Project>,
        workspace: &Entity<Workspace>,
    ) {
        cx.read(|cx| workspace.read(cx).worktree_scans_complete(cx))
            .await;
        let file = cx.read(|cx| {
            let worktree = project.read(cx).visible_worktrees(cx).next().unwrap();
            let worktree = worktree.read(cx);
            let path = worktree
                .snapshot()
                .files(false, 0)
                .find(|entry| entry.path.as_unix_str().ends_with("file.rs"))
                .unwrap()
                .path
                .clone();
            ProjectPath {
                worktree_id: worktree.id(),
                path,
            }
        });
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path(file, None, true, window, cx)
            })
            .await
            .unwrap();
    }

    /// A workspace on the project of `init`, with `dir/file.rs` open in it.
    async fn setup(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Project>,
        UnboundedReceiver<lsp::FakeLanguageServer>,
        &mut VisualTestContext,
        Entity<Workspace>,
    ) {
        let (project, fake_servers) = init(cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |workspace, _| workspace.workspace().clone());
        open_file(cx, &project, &workspace).await;
        (project, fake_servers, cx, workspace)
    }

    /// Answers `workspace/symbol` with symbols named like the query, all in `dir/other.rs`.
    /// An answer waits for its `delay` on the clock of the test executor.
    #[allow(deprecated)]
    async fn serve_symbols(
        cx: &mut VisualTestContext,
        fake_servers: &mut UnboundedReceiver<lsp::FakeLanguageServer>,
        delay: impl Fn(&str) -> Duration + Send + 'static,
    ) {
        let server = fake_servers
            .next()
            .await
            .expect("the language server of the open file");
        server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |params, cx| {
            let symbols = ["backspace_all", "statement", "file_symbol"]
                .into_iter()
                .filter(|name| name.contains(&params.query))
                .map(|name| lsp::SymbolInformation {
                    name: name.into(),
                    kind: lsp::SymbolKind::FUNCTION,
                    tags: None,
                    deprecated: None,
                    container_name: None,
                    location: lsp::Location::new(
                        lsp::Uri::from_file_path("/root/dir/other.rs").unwrap(),
                        lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 14)),
                    ),
                })
                .collect::<Vec<_>>();
            let delay = delay(&params.query);
            let timer = cx.background_executor().timer(delay);
            async move {
                timer.await;
                Ok(Some(lsp::WorkspaceSymbolResponse::Flat(symbols)))
            }
        });
        cx.run_until_parked();
    }

    fn open(
        cx: &mut VisualTestContext,
        workspace: &Entity<Workspace>,
    ) -> Entity<Picker<SearchDelegate>> {
        workspace.update_in(cx, |workspace, window, cx| {
            SearchEverywhereModal::toggle(workspace, window, cx)
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<SearchEverywhereModal>(cx)
                .unwrap()
                .read(cx)
                .picker
                .clone()
        })
    }

    fn titles(picker: &Entity<Picker<SearchDelegate>>, cx: &VisualTestContext) -> Vec<String> {
        picker.read_with(cx, |picker, _| {
            picker
                .delegate
                .results
                .iter()
                .map(|entry| entry.title.clone())
                .collect()
        })
    }

    fn kinds(picker: &Entity<Picker<SearchDelegate>>, cx: &VisualTestContext) -> Vec<Category> {
        picker.read_with(cx, |picker, _| {
            picker
                .delegate
                .results
                .iter()
                .map(|entry| entry.category())
                .collect()
        })
    }

    fn set_query(picker: &Entity<Picker<SearchDelegate>>, query: &str, cx: &mut VisualTestContext) {
        picker.update_in(cx, |picker, window, cx| picker.set_query(query, window, cx));
        cx.run_until_parked();
    }

    fn select_row(
        picker: &Entity<Picker<SearchDelegate>>,
        title: &str,
        cx: &mut VisualTestContext,
    ) {
        let found = titles(picker, cx);
        let index = found
            .iter()
            .position(|entry_title| entry_title == title)
            .unwrap_or_else(|| panic!("no row titled {title:?} in {found:?}"));
        picker.update_in(cx, |picker, window, cx| {
            picker.set_selected_index(index, None, true, window, cx)
        });
    }

    fn selected_title(picker: &Entity<Picker<SearchDelegate>>, cx: &VisualTestContext) -> String {
        picker.read_with(cx, |picker, _| {
            picker.delegate.results[picker.delegate.selected]
                .title
                .clone()
        })
    }

    fn empty_text(
        picker: &Entity<Picker<SearchDelegate>>,
        cx: &mut VisualTestContext,
    ) -> Option<String> {
        picker
            .update_in(cx, |picker, window, cx| {
                picker.delegate.no_matches_text(window, cx)
            })
            .map(|text| text.to_string())
    }

    /// Counts how often the picker asks to be drawn again from now on.
    fn count_redraws(
        picker: &Entity<Picker<SearchDelegate>>,
        cx: &mut VisualTestContext,
    ) -> Rc<Cell<usize>> {
        let count = Rc::new(Cell::new(0));
        let counted = count.clone();
        cx.update(|_, cx| cx.observe(picker, move |_, _| counted.set(counted.get() + 1)))
            .detach();
        count
    }

    /// The project-relative path of the open file.
    fn active_file(cx: &VisualTestContext, workspace: &Entity<Workspace>) -> Option<String> {
        workspace.read_with(cx, |workspace, cx| {
            let editor = workspace.active_item_as::<Editor>(cx)?;
            let buffer = editor.read(cx).active_buffer(cx)?;
            let file = buffer.read(cx).file()?;
            Some(file.path().as_unix_str().to_string())
        })
    }

    fn modal_is_open(cx: &VisualTestContext, workspace: &Entity<Workspace>) -> bool {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<SearchEverywhereModal>(cx)
                .is_some()
        })
    }

    #[gpui::test]
    async fn test_search_everywhere_opens_with_double_shift(cx: &mut TestAppContext) {
        let (_project, _fake_servers, cx, workspace) = setup(cx).await;

        cx.simulate_keystrokes("shift shift");
        cx.run_until_parked();

        assert!(modal_is_open(cx, &workspace));
    }

    #[gpui::test]
    async fn test_search_everywhere_lists_recent_files_for_an_empty_query(cx: &mut TestAppContext) {
        let (_project, _fake_servers, cx, workspace) = setup(cx).await;
        let picker = open(cx, &workspace);

        assert_eq!(titles(&picker, cx), ["dir/file.rs"]);
    }

    #[gpui::test]
    async fn test_search_everywhere_matches_a_query_with_spaces(cx: &mut TestAppContext) {
        let (_project, _fake_servers, cx, workspace) = setup(cx).await;
        let picker = open(cx, &workspace);

        set_query(&picker, "statement completion", cx);

        assert_eq!(titles(&picker, cx), ["dir/statement_completion.rs"]);
    }

    #[gpui::test]
    async fn test_search_everywhere_finds_actions_and_symbols(cx: &mut TestAppContext) {
        let (_project, mut fake_servers, cx, workspace) = setup(cx).await;
        serve_symbols(cx, &mut fake_servers, |_| Duration::ZERO).await;
        let picker = open(cx, &workspace);

        set_query(&picker, "backspace", cx);
        let found = titles(&picker, cx);
        assert!(found.contains(&"editor: backspace".to_string()));
        assert!(found.contains(&"backspace_all".to_string()));

        // The keymap-style name of an action finds it as well.
        set_query(&picker, "editor::Backspace", cx);
        assert_eq!(
            titles(&picker, cx).first().map(String::as_str),
            Some("editor: backspace")
        );
    }

    #[gpui::test]
    async fn test_search_everywhere_switches_category_with_tab_and_shift_tab(
        cx: &mut TestAppContext,
    ) {
        let (_project, _fake_servers, cx, workspace) = setup(cx).await;
        let picker = open(cx, &workspace);
        set_query(&picker, "statement", cx);
        let all = kinds(&picker, cx);
        assert!(all.contains(&Category::Files) && all.contains(&Category::Actions));

        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        picker.read_with(cx, |picker, cx| {
            assert_eq!(picker.query(cx), "statement");
            assert_eq!(picker.delegate.category, Category::Files);
        });
        let files = kinds(&picker, cx);
        assert!(!files.is_empty());
        assert!(files.iter().all(|category| *category == Category::Files));

        // Nothing answers the language server here, so the symbols stay empty.
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.category, Category::Symbols)
        });
        assert!(kinds(&picker, cx).is_empty());

        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.category, Category::Actions)
        });
        let actions = kinds(&picker, cx);
        assert!(!actions.is_empty());
        assert!(
            actions
                .iter()
                .all(|category| *category == Category::Actions)
        );

        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.category, Category::Symbols)
        });

        cx.simulate_keystrokes("shift-tab shift-tab");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.category, Category::All)
        });
        assert_eq!(kinds(&picker, cx), all);
    }

    #[gpui::test]
    async fn test_search_everywhere_switches_category_with_buttons(cx: &mut TestAppContext) {
        let (_project, _fake_servers, cx, workspace) = setup(cx).await;
        let picker = open(cx, &workspace);

        for category in Category::ALL {
            let button = cx
                .debug_bounds(category.label())
                .expect("the category buttons are rendered");
            cx.simulate_click(button.center(), Modifiers::default());
            cx.run_until_parked();
            assert!(modal_is_open(cx, &workspace));
            picker.read_with(cx, |picker, _| {
                assert_eq!(picker.delegate.category, category);
            });
        }
    }

    #[gpui::test]
    async fn test_search_everywhere_confirm_does_not_wait_for_symbols(cx: &mut TestAppContext) {
        let (_project, mut fake_servers, cx, workspace) = setup(cx).await;
        serve_symbols(cx, &mut fake_servers, |_| Duration::from_secs(1)).await;
        let picker = open(cx, &workspace);

        set_query(&picker, "file", cx);
        select_row(&picker, "dir/file.rs", cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert!(!modal_is_open(cx, &workspace));
        assert_eq!(active_file(cx, &workspace).as_deref(), Some("dir/file.rs"));

        // The symbol lies in another file: once it arrives, it must not navigate to it.
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(active_file(cx, &workspace).as_deref(), Some("dir/file.rs"));
    }

    #[gpui::test]
    async fn test_search_everywhere_keeps_selection_across_late_results(cx: &mut TestAppContext) {
        let (_project, mut fake_servers, cx, workspace) = setup(cx).await;
        serve_symbols(cx, &mut fake_servers, |_| Duration::from_secs(1)).await;
        let picker = open(cx, &workspace);

        set_query(&picker, "statement", cx);
        assert!(!kinds(&picker, cx).contains(&Category::Symbols));
        let default_selection = selected_title(&picker, cx);
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(kinds(&picker, cx).contains(&Category::Symbols));
        assert_eq!(selected_title(&picker, cx), default_selection);

        set_query(&picker, "statement", cx);
        assert!(!kinds(&picker, cx).contains(&Category::Symbols));
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let chosen = selected_title(&picker, cx);
        assert_ne!(chosen, default_selection);
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(kinds(&picker, cx).contains(&Category::Symbols));
        assert_eq!(selected_title(&picker, cx), chosen);
    }

    #[gpui::test]
    async fn test_search_everywhere_says_nothing_until_the_symbols_arrive(cx: &mut TestAppContext) {
        let (_project, mut fake_servers, cx, workspace) = setup(cx).await;
        serve_symbols(cx, &mut fake_servers, |_| Duration::from_secs(1)).await;
        let picker = open(cx, &workspace);

        // Nothing matches, and the language server has not answered yet.
        set_query(&picker, "zzz", cx);
        assert_eq!(empty_text(&picker, cx), None);
        let redraws = count_redraws(&picker, cx);
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(empty_text(&picker, cx).as_deref(), Some("No matches"));
        // The text only shows because the picker asks to be drawn again.
        assert!(redraws.get() > 0);
    }

    #[gpui::test]
    async fn test_search_everywhere_keeps_the_row_chosen_before_the_list_arrives(
        cx: &mut TestAppContext,
    ) {
        let (_project, _fake_servers, cx, workspace) = setup(cx).await;
        let picker = open(cx, &workspace);
        set_query(&picker, "statement", cx);
        let chosen = titles(&picker, cx)[1].clone();

        // The old list is still on screen when the row is chosen.
        picker.update_in(cx, |picker, window, cx| {
            picker.set_query("statement", window, cx)
        });
        picker.update_in(cx, |picker, window, cx| {
            picker.set_selected_index(1, None, true, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(selected_title(&picker, cx), chosen);
    }

    #[gpui::test]
    async fn test_search_everywhere_drops_the_symbols_of_an_earlier_query(cx: &mut TestAppContext) {
        let (_project, mut fake_servers, cx, workspace) = setup(cx).await;
        // The answer to the query before the last one is the slower one.
        serve_symbols(cx, &mut fake_servers, |query| {
            Duration::from_secs(if query == "file" { 2 } else { 1 })
        })
        .await;
        let picker = open(cx, &workspace);

        set_query(&picker, "file", cx);
        set_query(&picker, "statement", cx);
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let found = titles(&picker, cx);
        assert!(found.contains(&"statement".to_string()));
        assert!(!found.contains(&"file_symbol".to_string()));

        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let found = titles(&picker, cx);
        assert!(found.contains(&"statement".to_string()));
        assert!(!found.contains(&"file_symbol".to_string()));
    }

    #[gpui::test]
    async fn test_search_everywhere_confirms_each_target(cx: &mut TestAppContext) {
        let (_project, mut fake_servers, cx, workspace) = setup(cx).await;
        serve_symbols(cx, &mut fake_servers, |_| Duration::ZERO).await;

        let picker = open(cx, &workspace);
        set_query(&picker, "statement completion", cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            active_file(cx, &workspace).as_deref(),
            Some("dir/statement_completion.rs")
        );

        // A symbol opens the file that holds it.
        let picker = open(cx, &workspace);
        set_query(&picker, "file_symbol", cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(active_file(cx, &workspace).as_deref(), Some("dir/other.rs"));

        let picker = open(cx, &workspace);
        set_query(&picker, "toggle left dock", cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.left_dock().read(cx).is_open());
        });
    }
}
