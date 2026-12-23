use super::*;

/// The project leaves out the actions of other kinds, but not an action without a kind, a
/// command or a disabled one.
fn is_refactoring(action: &LspAction) -> bool {
    let LspAction::Action(action) = action else {
        return false;
    };
    action.disabled.is_none()
        && action.kind.as_ref().is_some_and(|kind| {
            let kind = kind.as_str();
            kind == "refactor" || kind.starts_with("refactor.")
        })
}

impl Editor {
    /// Lists the refactorings of the selection. IDEA opens its popup even when it has nothing
    /// to offer, so an answer without refactorings is reported instead of leaving the key silent.
    pub fn refactor_this(&mut self, _: &RefactorThis, window: &mut Window, cx: &mut Context<Self>) {
        // Cancels the request of a previous press, which must not open a menu after this one.
        self.runnables_for_selection_toggle = Task::ready(());
        if self.read_only(cx) || !matches!(self.mode, EditorMode::Full { .. }) {
            return;
        }
        let was_refactor = matches!(
            self.hide_context_menu(window, cx),
            Some(CodeContextMenu::CodeActions(menu))
                if menu.deployed_from == Some(CodeActionSource::Refactor)
        );
        if was_refactor {
            return;
        }
        let Some(project) = self.project.clone() else {
            return;
        };
        let selection = *self.selections.newest_anchor();
        if selection.head().diff_base_anchor().is_some() {
            return;
        }
        let display_snapshot = self.display_snapshot(cx);
        let adjusted = self.selections.newest_adjusted(&display_snapshot);
        let multibuffer = self.buffer.read(cx);
        let Some((buffer, start)) = multibuffer.text_anchor_for_position(adjusted.start, cx) else {
            return;
        };
        let Some((end_buffer, end)) = multibuffer.text_anchor_for_position(adjusted.end, cx) else {
            return;
        };
        if buffer != end_buffer {
            return;
        }
        let version = buffer.read(cx).version();
        self.discard_edit_prediction(EditPredictionDiscardReason::Ignored, cx);
        crate::hover_popover::hide_hover(self, cx);
        let request = project.update(cx, |project, cx| {
            project.code_actions(
                &buffer,
                start..end,
                Some(vec![CodeActionKind::REFACTOR]),
                cx,
            )
        });
        let provider: Rc<dyn CodeActionProvider> = Rc::new(project);
        self.runnables_for_selection_toggle = cx.spawn_in(window, async move |editor, cx| {
            let Some(actions) = request.await.log_err().flatten() else {
                return;
            };
            let actions = actions
                .into_iter()
                .filter(|action| is_refactoring(&action.lsp_action))
                .map(|action| AvailableCodeAction {
                    action,
                    provider: provider.clone(),
                })
                .collect::<Vec<_>>();
            editor
                .update_in(cx, |editor, window, cx| {
                    // A slow answer must not open a menu or report at a different selection,
                    // after an edit, or after focus has moved away.
                    if *editor.selections.newest_anchor() != selection
                        || buffer.read(cx).version() != version
                        || !editor.focus_handle.is_focused(window)
                        || editor.context_menu.borrow().is_some()
                    {
                        return;
                    }
                    let Some(workspace) = editor.workspace() else {
                        return;
                    };
                    if actions.is_empty() {
                        workspace.update(cx, |workspace, cx| {
                            workspace.show_toast(
                                Toast::new(
                                    NotificationId::unique::<RefactorThis>(),
                                    "No refactorings available",
                                )
                                .autohide(),
                                cx,
                            );
                        });
                        return;
                    }
                    let actions = CodeActionContents::new(
                        None,
                        Some(Rc::from(actions)),
                        Vec::new(),
                        Default::default(),
                    );
                    *editor.context_menu.borrow_mut() =
                        Some(CodeContextMenu::CodeActions(CodeActionsMenu {
                            buffer,
                            actions,
                            selected_item: 0,
                            scroll_handle: UniformListScrollHandle::default(),
                            deployed_from: Some(CodeActionSource::Refactor),
                        }));
                    cx.notify();
                })
                .log_err();
        });
    }

    /// Toggles an action selection menu for the latest selection.
    /// May show LSP code actions, code lens' command, runnables and potentially more entities applicable as actions.
    /// Previous menu toggled with this method will be closed.
    pub fn toggle_code_actions(
        &mut self,
        action: &ToggleCodeActions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quick_launch = action.quick_launch;
        let mut context_menu = self.context_menu.borrow_mut();
        if let Some(CodeContextMenu::CodeActions(code_actions)) = context_menu.as_ref() {
            if code_actions.deployed_from == action.deployed_from {
                // Toggle if we're selecting the same one
                *context_menu = None;
                cx.notify();
                return;
            } else {
                // Otherwise, clear it and start a new one
                *context_menu = None;
                cx.notify();
            }
        }
        drop(context_menu);
        let snapshot = self.snapshot(window, cx);
        let deployed_from = action.deployed_from.clone();
        let action = action.clone();
        self.completion_tasks.clear();
        self.discard_edit_prediction(EditPredictionDiscardReason::Ignored, cx);

        let multibuffer_point = match &action.deployed_from {
            Some(CodeActionSource::Indicator(row)) | Some(CodeActionSource::RunMenu(row)) => {
                DisplayPoint::new(*row, 0).to_point(&snapshot)
            }
            _ => self
                .selections
                .newest::<Point>(&snapshot.display_snapshot)
                .head(),
        };
        let Some((buffer, buffer_row)) = snapshot
            .buffer_snapshot()
            .buffer_line_for_row(MultiBufferRow(multibuffer_point.row))
            .and_then(|(buffer_snapshot, range)| {
                self.buffer()
                    .read(cx)
                    .buffer(buffer_snapshot.remote_id())
                    .map(|buffer| (buffer, range.start.row))
            })
        else {
            return;
        };
        let buffer_id = buffer.read(cx).remote_id();
        let tasks = self
            .runnables
            .runnables((buffer_id, buffer_row))
            .map(|t| Arc::new(t.to_owned()));

        let project = self.project.clone();
        let runnable_task = match deployed_from {
            Some(CodeActionSource::Indicator(_)) => Task::ready(Ok(Default::default())),
            _ => {
                let mut task_context_task = Task::ready(Ok(None));
                let workspace = self.workspace().map(|w| w.downgrade());
                if let Some(tasks) = &tasks
                    && let Some(project) = project
                {
                    task_context_task =
                        Self::build_tasks_context(&project, &buffer, buffer_row, tasks, cx);
                }

                cx.spawn_in(window, {
                    let buffer = buffer.clone();
                    async move |editor, cx| {
                        let task_context = match workspace {
                            Some(ws) => task_context_task
                                .await
                                .notify_workspace_async_err(ws, cx)
                                .flatten(),
                            None => task_context_task.await.ok().flatten(),
                        };

                        let resolved_tasks =
                            tasks
                                .zip(task_context.clone())
                                .map(|(tasks, task_context)| ResolvedTasks {
                                    templates: tasks.resolve(&task_context).collect(),
                                    position: snapshot.buffer_snapshot().anchor_before(Point::new(
                                        multibuffer_point.row,
                                        tasks.column,
                                    )),
                                });
                        let debug_scenarios = editor
                            .update(cx, |editor, cx| {
                                editor.debug_scenarios(&resolved_tasks, &buffer, cx)
                            })?
                            .await;
                        anyhow::Ok((resolved_tasks, debug_scenarios, task_context))
                    }
                })
            }
        };

        let toggle_task = cx.spawn_in(window, async move |editor, cx| {
            let (resolved_tasks, debug_scenarios, task_context) = runnable_task.await?;

            let code_actions = if let Some(CodeActionSource::RunMenu(_)) = &deployed_from {
                None
            } else {
                editor.update(cx, |editor, _cx| match &editor.code_actions_for_selection {
                    CodeActionsForSelection::None => None,
                    CodeActionsForSelection::Fetching(task) => Some(task.clone()),
                    CodeActionsForSelection::Ready(action_fetch_ready) => {
                        Some(Task::ready(Some(action_fetch_ready.clone())).shared())
                    }
                })?
            };
            let code_actions = match code_actions {
                Some(code_actions) => code_actions
                    .await
                    .filter(|ActionFetchReady { location, .. }| {
                        let snapshot = location.buffer.read_with(cx, |buffer, _| buffer.snapshot());
                        let point_range = location.range.to_point(&snapshot);
                        (point_range.start.row..=point_range.end.row).contains(&buffer_row)
                    })
                    .map(|ActionFetchReady { actions, .. }| actions),
                None => None,
            };

            editor.update_in(cx, |editor, window, cx| {
                let spawn_straight_away = quick_launch
                    && resolved_tasks
                        .as_ref()
                        .is_some_and(|tasks| tasks.templates.len() == 1)
                    && code_actions
                        .as_ref()
                        .is_none_or(|actions| actions.is_empty())
                    && debug_scenarios.is_empty();

                crate::hover_popover::hide_hover(editor, cx);
                let actions = CodeActionContents::new(
                    resolved_tasks,
                    code_actions,
                    debug_scenarios,
                    task_context.unwrap_or_default(),
                );

                // Don't show the menu if there are no actions available
                if actions.is_empty() {
                    cx.notify();
                    return Task::ready(Ok(()));
                }

                *editor.context_menu.borrow_mut() =
                    Some(CodeContextMenu::CodeActions(CodeActionsMenu {
                        buffer,
                        actions,
                        selected_item: Default::default(),
                        scroll_handle: UniformListScrollHandle::default(),
                        deployed_from,
                    }));
                cx.notify();
                if spawn_straight_away
                    && let Some(task) = editor.confirm_code_action(
                        &ConfirmCodeAction { item_ix: Some(0) },
                        window,
                        cx,
                    )
                {
                    return task;
                }

                Task::ready(Ok(()))
            })
        });
        self.runnables_for_selection_toggle = cx.background_spawn(async move {
            match toggle_task.await {
                Ok(code_action_spawn) => match code_action_spawn.await {
                    Ok(()) => {}
                    Err(e) => log::error!("failed to spawn a toggled code action: {e:#}"),
                },
                Err(e) => log::error!("failed to toggle code actions: {e:#}"),
            }
        })
    }

    pub fn confirm_code_action(
        &mut self,
        action: &ConfirmCodeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        if self.read_only(cx) {
            return None;
        }

        let actions_menu =
            if let CodeContextMenu::CodeActions(menu) = self.hide_context_menu(window, cx)? {
                menu
            } else {
                return None;
            };

        let action_ix = action.item_ix.unwrap_or(actions_menu.selected_item);
        let action = actions_menu.actions.get(action_ix)?;
        let title = action.label();
        let runnable_task_key =
            self.runnable_task_key_for_source(&actions_menu.deployed_from, window, cx);
        let buffer = actions_menu.buffer;
        let workspace = self.workspace()?;

        match action {
            CodeActionsItem::Task(task_source_kind, resolved_task) => {
                if let Some((buffer_id, buffer_row)) = runnable_task_key {
                    self.set_runnable_task_status(
                        buffer_id,
                        buffer_row,
                        RunnableTaskStatus::Running,
                        cx,
                    );
                }
                let editor = cx.weak_entity();
                workspace.update(cx, |workspace, cx| {
                    if let Some((buffer_id, buffer_row)) = runnable_task_key {
                        workspace.schedule_resolved_task_with_completion(
                            task_source_kind,
                            resolved_task,
                            false,
                            move |result, cx| {
                                editor
                                    .update(cx, |editor, cx| {
                                        editor.set_runnable_task_status(
                                            buffer_id,
                                            buffer_row,
                                            RunnableTaskStatus::from(result),
                                            cx,
                                        );
                                    })
                                    .ok();
                            },
                            window,
                            cx,
                        );
                    } else {
                        workspace.schedule_resolved_task(
                            task_source_kind,
                            resolved_task,
                            false,
                            window,
                            cx,
                        );
                    }

                    Some(Task::ready(Ok(())))
                })
            }
            CodeActionsItem::CodeAction { action, provider } => {
                if code_lens::try_handle_client_command(&action, self, &workspace, window, cx) {
                    return Some(Task::ready(Ok(())));
                }

                let apply_code_action =
                    provider.apply_code_action(buffer, action, true, window, cx);
                let workspace = workspace.downgrade();
                Some(cx.spawn_in(window, async move |editor, cx| {
                    let project_transaction = apply_code_action.await?;
                    Self::open_project_transaction(
                        &editor,
                        workspace,
                        project_transaction,
                        title,
                        cx,
                    )
                    .await
                }))
            }
            CodeActionsItem::DebugScenario(scenario) => {
                let context = actions_menu.actions.context.into();

                workspace.update(cx, |workspace, cx| {
                    dap::send_telemetry(&scenario, TelemetrySpawnLocation::Gutter, cx);
                    workspace.start_debug_session(
                        scenario,
                        context,
                        Some(buffer),
                        None,
                        window,
                        cx,
                    );
                });
                Some(Task::ready(Ok(())))
            }
        }
    }

    fn runnable_task_key_for_source(
        &self,
        source: &Option<CodeActionSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(BufferId, BufferRow)> {
        let display_row = match source {
            Some(CodeActionSource::RunMenu(row)) => *row,
            _ => return None,
        };
        let snapshot = self.snapshot(window, cx);
        let multibuffer_row =
            MultiBufferRow(DisplayPoint::new(display_row, 0).to_point(&snapshot).row);
        let (buffer_snapshot, range) = snapshot
            .buffer_snapshot()
            .buffer_line_for_row(multibuffer_row)?;
        Some((buffer_snapshot.remote_id(), range.start.row))
    }

    pub fn code_actions_enabled_for_toolbar(&self, cx: &App) -> bool {
        !self.code_action_providers.is_empty()
            && EditorSettings::get_global(cx).toolbar.code_actions
    }

    pub fn has_available_code_actions_for_selection(&self) -> bool {
        if let CodeActionsForSelection::Ready(ready) = &self.code_actions_for_selection {
            !ready.actions.is_empty()
        } else {
            false
        }
    }

    pub fn context_menu(&self) -> &RefCell<Option<CodeContextMenu>> {
        &self.context_menu
    }

    pub(super) fn render_inline_code_actions(
        &self,
        icon_size: ui::IconSize,
        display_row: DisplayRow,
        is_active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_tooltip = !self.context_menu_visible();
        IconButton::new("inline_code_actions", ui::IconName::BoltFilled)
            .icon_size(icon_size)
            .shape(ui::IconButtonShape::Square)
            .icon_color(ui::Color::Hidden)
            .toggle_state(is_active)
            .when(show_tooltip, |this| {
                this.tooltip({
                    let focus_handle = self.focus_handle.clone();
                    move |_window, cx| {
                        Tooltip::for_action_in(
                            "Toggle Code Actions",
                            &ToggleCodeActions {
                                deployed_from: None,
                                quick_launch: false,
                            },
                            &focus_handle,
                            cx,
                        )
                    }
                })
            })
            .on_click(cx.listener(move |editor, _: &ClickEvent, window, cx| {
                window.focus(&editor.focus_handle(cx), cx);
                editor.toggle_code_actions(
                    &crate::actions::ToggleCodeActions {
                        deployed_from: Some(crate::actions::CodeActionSource::Indicator(
                            display_row,
                        )),
                        quick_launch: false,
                    },
                    window,
                    cx,
                );
            }))
            .into_any_element()
    }

    pub(super) fn refresh_code_actions_for_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.code_actions_for_selection = CodeActionsForSelection::Fetching(
            cx.spawn_in(window, async move |editor, cx| {
                cx.background_executor()
                    .timer(CODE_ACTIONS_DEBOUNCE_TIMEOUT)
                    .await;

                let (start_buffer, start, _, end, _newest_selection) = editor
                    .update(cx, |editor, cx| {
                        let newest_selection = *editor.selections.newest_anchor();
                        if newest_selection.head().diff_base_anchor().is_some() {
                            return None;
                        }
                        let display_snapshot = editor.display_snapshot(cx);
                        let newest_selection_adjusted =
                            editor.selections.newest_adjusted(&display_snapshot);
                        let buffer = editor.buffer.read(cx);

                        let (start_buffer, start) =
                            buffer.text_anchor_for_position(newest_selection_adjusted.start, cx)?;
                        let (end_buffer, end) =
                            buffer.text_anchor_for_position(newest_selection_adjusted.end, cx)?;

                        Some((start_buffer, start, end_buffer, end, newest_selection))
                    })
                    .ok()
                    .flatten()
                    .filter(|(start_buffer, _, end_buffer, _, _)| start_buffer == end_buffer)?;

                let (providers, tasks) = editor
                    .update_in(cx, |editor, window, cx| {
                        let providers = editor.code_action_providers.clone();
                        let tasks = editor
                            .code_action_providers
                            .iter()
                            .map(|provider| {
                                provider.code_actions(&start_buffer, start..end, window, cx)
                            })
                            .collect::<Vec<_>>();
                        (providers, tasks)
                    })
                    .ok()?;

                let mut actions = Vec::new();
                for (provider, provider_actions) in
                    providers.into_iter().zip(future::join_all(tasks).await)
                {
                    if let Some(provider_actions) = provider_actions.log_err() {
                        actions.extend(provider_actions.into_iter().map(|action| {
                            AvailableCodeAction {
                                action,
                                provider: provider.clone(),
                            }
                        }));
                    }
                }

                editor
                    .update(cx, |editor, cx| {
                        let new_actions = if actions.is_empty() {
                            editor.code_actions_for_selection = CodeActionsForSelection::None;
                            None
                        } else {
                            let new_actions = ActionFetchReady {
                                location: Location {
                                    buffer: start_buffer,
                                    range: start..end,
                                },
                                actions: Rc::from(actions),
                            };
                            editor.code_actions_for_selection =
                                CodeActionsForSelection::Ready(new_actions.clone());
                            Some(new_actions)
                        };
                        cx.notify();
                        new_actions
                    })
                    .ok()
                    .flatten()
            })
            .shared(),
        );
    }

    fn debug_scenarios(
        &mut self,
        resolved_tasks: &Option<ResolvedTasks>,
        buffer: &Entity<Buffer>,
        cx: &mut App,
    ) -> Task<Vec<task::DebugScenario>> {
        maybe!({
            let project = self.project()?;
            let dap_store = project.read(cx).dap_store();
            let mut scenarios = vec![];
            let resolved_tasks = resolved_tasks.as_ref()?;
            let buffer = buffer.read(cx);
            let language = buffer.language()?;
            let debug_adapter = LanguageSettings::for_buffer(&buffer, cx)
                .debuggers
                .first()
                .map(SharedString::from)
                .or_else(|| language.config().debuggers.first().map(SharedString::from))?;

            dap_store.update(cx, |dap_store, cx| {
                for (_, task) in &resolved_tasks.templates {
                    let maybe_scenario = dap_store.debug_scenario_for_build_task(
                        task.original_task().clone(),
                        debug_adapter.clone().into(),
                        task.display_label().to_owned().into(),
                        cx,
                    );
                    scenarios.push(maybe_scenario);
                }
            });
            Some(cx.background_spawn(async move {
                futures::future::join_all(scenarios)
                    .await
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
            }))
        })
        .unwrap_or_else(|| Task::ready(vec![]))
    }
}

pub trait CodeActionProvider {
    fn id(&self) -> Arc<str>;

    fn code_actions(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<text::Anchor>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>>;

    fn apply_code_action(
        &self,
        buffer_handle: Entity<Buffer>,
        action: CodeAction,
        push_to_history: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>>;
}

impl CodeActionProvider for Entity<Project> {
    fn id(&self) -> Arc<str> {
        "project".into()
    }

    fn code_actions(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<text::Anchor>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        self.update(cx, |project, cx| {
            let code_lens_actions = if EditorSettings::get_global(cx).code_lens.show_in_menu() {
                Some(project.code_lens_actions(buffer, range.clone(), cx))
            } else {
                None
            };
            let code_actions = project.code_actions(buffer, range, None, cx);
            cx.background_spawn(async move {
                let code_lens_actions = match code_lens_actions {
                    Some(task) => task.await.context("code lens fetch")?.unwrap_or_default(),
                    None => Vec::new(),
                };
                let code_actions = code_actions
                    .await
                    .context("code action fetch")?
                    .unwrap_or_default();
                Ok(code_lens_actions.into_iter().chain(code_actions).collect())
            })
        })
    }

    fn apply_code_action(
        &self,
        buffer_handle: Entity<Buffer>,
        action: CodeAction,
        push_to_history: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>> {
        self.update(cx, |project, cx| {
            project.apply_code_action(buffer_handle, action, push_to_history, cx)
        })
    }
}

#[cfg(test)]
mod refactor_tests {
    use super::*;
    use crate::{editor_tests::init_test, test::editor_lsp_test_context::EditorLspTestContext};
    use futures::channel::oneshot;
    use gpui::TestAppContext;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn extract_variable(uri: lsp::Uri) -> lsp::CodeActionOrCommand {
        lsp::CodeActionOrCommand::CodeAction(lsp::CodeAction {
            title: "Extract variable".into(),
            kind: Some(CodeActionKind::REFACTOR_EXTRACT),
            edit: Some(lsp::WorkspaceEdit::new(
                [(
                    uri,
                    vec![lsp::TextEdit::new(
                        lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 3)),
                        "bar".into(),
                    )],
                )]
                .into_iter()
                .collect(),
            )),
            ..Default::default()
        })
    }

    fn quick_fix(uri: lsp::Uri) -> lsp::CodeActionOrCommand {
        lsp::CodeActionOrCommand::CodeAction(lsp::CodeAction {
            title: "Quick fix".into(),
            kind: Some(CodeActionKind::QUICKFIX),
            edit: Some(lsp::WorkspaceEdit::new(
                [(
                    uri,
                    vec![lsp::TextEdit::new(
                        lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 3)),
                        "baz".into(),
                    )],
                )]
                .into_iter()
                .collect(),
            )),
            ..Default::default()
        })
    }

    fn refactor_menu_is_open(cx: &mut EditorLspTestContext) -> bool {
        cx.update_editor(|editor, _, _| {
            matches!(
                editor.context_menu.borrow().as_ref(),
                Some(CodeContextMenu::CodeActions(menu))
                    if menu.deployed_from == Some(CodeActionSource::Refactor)
            )
        })
    }

    fn report_is_shown(cx: &mut EditorLspTestContext) -> bool {
        cx.update_editor(|editor, _, cx| {
            editor.workspace().is_some_and(|workspace| {
                workspace
                    .read(cx)
                    .has_notification(&NotificationId::unique::<RefactorThis>())
            })
        })
    }

    fn rename(uri: lsp::Uri) -> lsp::CodeActionOrCommand {
        lsp::CodeActionOrCommand::CodeAction(lsp::CodeAction {
            title: "Rename".into(),
            kind: Some(CodeActionKind::REFACTOR_REWRITE),
            edit: Some(lsp::WorkspaceEdit::new(
                [(
                    uri,
                    vec![lsp::TextEdit::new(
                        lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 3)),
                        "baz".into(),
                    )],
                )]
                .into_iter()
                .collect(),
            )),
            ..Default::default()
        })
    }

    /// A server whose first answer waits until `release` is sent, so that it arrives late.
    fn slow_server(
        cx: &mut EditorLspTestContext,
        late: fn(lsp::Uri) -> Vec<lsp::CodeActionOrCommand>,
    ) -> oneshot::Sender<()> {
        let (release, released) = oneshot::channel();
        let mut released = Some(released);
        cx.set_request_handler::<lsp::request::CodeActionRequest, _, _>(move |uri, _, _| {
            let released = released.take();
            async move {
                if let Some(released) = released {
                    released.await.ok();
                }
                Ok(Some(late(uri)))
            }
        });
        release
    }

    #[test]
    fn test_refactor_this_kind_filter() {
        let action = |kind: Option<&'static str>| {
            LspAction::Action(Box::new(lsp::CodeAction {
                kind: kind.map(CodeActionKind::new),
                ..Default::default()
            }))
        };
        for kind in [
            "refactor",
            "refactor.extract",
            "refactor.inline",
            "refactor.rewrite.foo",
        ] {
            assert!(is_refactoring(&action(Some(kind))), "{kind}");
        }
        for kind in ["quickfix", "source.organizeImports", "refactoring", ""] {
            assert!(!is_refactoring(&action(Some(kind))), "{kind}");
        }
        assert!(!is_refactoring(&action(None)));
        assert!(!is_refactoring(
            &LspAction::Command(lsp::Command::default())
        ));
        assert!(!is_refactoring(&LspAction::Action(Box::new(
            lsp::CodeAction {
                kind: Some(CodeActionKind::REFACTOR),
                disabled: Some(lsp::CodeActionDisabled {
                    reason: "not here".into(),
                }),
                ..Default::default()
            }
        ))));
    }

    #[gpui::test]
    async fn test_refactor_this_requests_only_refactors_and_applies_edit(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                code_action_provider: Some(lsp::CodeActionProviderCapability::Simple(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        let requested_refactors = Arc::new(AtomicBool::new(false));
        let flag = requested_refactors.clone();
        let _requests = cx.set_request_handler::<lsp::request::CodeActionRequest, _, _>(
            move |uri, params, _| {
                let flag = flag.clone();
                async move {
                    if params
                        .context
                        .only
                        .as_ref()
                        .is_some_and(|kinds| kinds.as_slice() == [CodeActionKind::REFACTOR])
                    {
                        flag.store(true, Ordering::SeqCst);
                        assert_eq!(
                            params.range,
                            lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 3))
                        );
                    }
                    // The project keeps a disabled refactoring and an action without a
                    // kind: the menu must not.
                    let disabled = extract_variable(uri.clone());
                    let lsp::CodeActionOrCommand::CodeAction(mut disabled) = disabled else {
                        unreachable!()
                    };
                    disabled.disabled = Some(lsp::CodeActionDisabled {
                        reason: "not here".into(),
                    });
                    let unclassified = rename(uri.clone());
                    let lsp::CodeActionOrCommand::CodeAction(mut unclassified) = unclassified
                    else {
                        unreachable!()
                    };
                    unclassified.kind = None;
                    Ok(Some(vec![
                        quick_fix(uri.clone()),
                        lsp::CodeActionOrCommand::CodeAction(disabled),
                        lsp::CodeActionOrCommand::CodeAction(unclassified),
                        extract_variable(uri),
                    ]))
                }
            },
        );
        cx.set_state("«fooˇ»");
        cx.dispatch_action(RefactorThis);
        cx.run_until_parked();
        assert!(requested_refactors.load(Ordering::SeqCst));
        cx.update_editor(|editor, _, _| {
            let menu = editor.context_menu.borrow();
            let Some(CodeContextMenu::CodeActions(menu)) = menu.as_ref() else {
                panic!("expected refactor menu");
            };
            assert_eq!(menu.actions.get(0).unwrap().label(), "Extract variable");
            assert!(menu.actions.get(1).is_none());
            assert!(menu.actions.tasks().is_none());
        });
        cx.dispatch_action(ConfirmCodeAction { item_ix: Some(0) });
        cx.run_until_parked();
        assert_eq!(cx.buffer_text(), "bar");
    }

    #[gpui::test]
    async fn test_refactor_this_toggles_and_ignores_a_stale_response(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                code_action_provider: Some(lsp::CodeActionProviderCapability::Simple(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        let release = slow_server(&mut cx, |uri| {
            vec![extract_variable(uri.clone()), rename(uri)]
        });

        cx.set_state("«fooˇ»");
        cx.dispatch_action(RefactorThis);
        cx.run_until_parked();
        assert!(!refactor_menu_is_open(&mut cx));

        // The selection has moved by the time the answer arrives.
        cx.set_selections_state("«foˇ»o");
        release.send(()).ok();
        cx.run_until_parked();
        assert!(!refactor_menu_is_open(&mut cx));
        assert!(!report_is_shown(&mut cx));

        // A second press closes the menu.
        cx.dispatch_action(RefactorThis);
        cx.run_until_parked();
        assert!(refactor_menu_is_open(&mut cx));
        cx.update_editor(|editor, _, _| {
            let menu = editor.context_menu.borrow();
            let Some(CodeContextMenu::CodeActions(menu)) = menu.as_ref() else {
                panic!("expected refactor menu");
            };
            assert_eq!(menu.actions.get(0).unwrap().label(), "Extract variable");
            assert_eq!(menu.actions.get(1).unwrap().label(), "Rename");
            assert!(menu.actions.tasks().is_none());
        });
        cx.dispatch_action(RefactorThis);
        cx.run_until_parked();
        assert!(!refactor_menu_is_open(&mut cx));
    }

    #[gpui::test]
    async fn test_refactor_this_reports_when_nothing_is_offered(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                code_action_provider: Some(lsp::CodeActionProviderCapability::Simple(true)),
                ..Default::default()
            },
            cx,
        )
        .await;
        // Servers can return other kinds despite the requested filter.
        let release = slow_server(&mut cx, |uri| vec![quick_fix(uri)]);

        cx.set_state("«fooˇ»");
        cx.dispatch_action(RefactorThis);
        cx.run_until_parked();
        assert!(!report_is_shown(&mut cx));

        // The buffer has changed by the time the answer arrives.
        cx.update_buffer(|buffer, cx| buffer.edit([(0..0, "x")], None, cx));
        release.send(()).ok();
        cx.run_until_parked();
        assert!(!report_is_shown(&mut cx));

        cx.dispatch_action(RefactorThis);
        cx.run_until_parked();
        assert!(report_is_shown(&mut cx));
        assert!(!refactor_menu_is_open(&mut cx));

        // The report goes away by itself.
        cx.cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert!(!report_is_shown(&mut cx));
    }
}
