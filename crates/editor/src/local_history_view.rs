//! Native window for browsing and recovering persistent local history.

use crate::{
    Editor, EditorEvent, MultiBufferOffset, RowHighlightOptions,
    display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId},
};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, PathPromptOptions, PromptLevel, Render,
    TaskExt as _, TitlebarOptions, Window, WindowOptions, div, prelude::*, uniform_list,
};
use language::{Buffer, Capability};
use project::{
    Project, ProjectPath,
    local_history::{
        HistoryHunk, HistoryLabel, HistoryWriter, LocalHistory, TimelineEntry, history_hunks,
        history_patch, read_live_file, restore_fragment, save_history_patch,
        validate_recovery_target,
    },
};
use std::{ops::Range, path::PathBuf, sync::Arc};
use ui::{Button, Label, prelude::*};

pub fn open(scope: PathBuf, project: Entity<Project>, cx: &mut App) {
    // The editor always supplies a file, including an unsaved or deleted file.
    open_paths(vec![(scope, true)], project, cx);
}

pub fn open_paths(paths: Vec<(PathBuf, bool)>, project: Entity<Project>, cx: &mut App) {
    if !project.read(cx).is_local() || paths.is_empty() {
        return;
    }
    let file_scope = paths.len() == 1 && paths[0].1;
    let scopes = paths.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    let Some(scope) = scopes[0]
        .ancestors()
        .find(|ancestor| {
            ancestor.is_absolute() && scopes.iter().all(|path| path.starts_with(ancestor))
        })
        .map(|path| path.to_owned())
    else {
        // Different Windows volumes have no common ancestor. Open one window
        // per selection rather than silently dropping any of them.
        for scope in scopes {
            let is_file = project
                .read(cx)
                .find_worktree(&scope, cx)
                .and_then(|(worktree, path)| {
                    worktree
                        .read(cx)
                        .entry_for_path(&path)
                        .map(|entry| entry.is_file())
                })
                .unwrap_or(true);
            open_paths(vec![(scope, is_file)], project.clone(), cx);
        }
        return;
    };
    let history = LocalHistory::default_location();
    let writer = HistoryWriter::shared().ok();
    cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Local History".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        },
        move |window, cx| {
            cx.new(|cx| {
                let mut view = HistoryView::new(
                    scope, scopes, file_scope, history, writer, project, window, cx,
                );
                view.refresh(window, cx);
                view
            })
        },
    )
    .detach_and_log_err(cx);
}

#[derive(Clone, Copy)]
enum TimelineRow {
    Revision(usize),
    Label(usize),
}

struct HistoryDiffHighlight;

struct Preview {
    entry: TimelineEntry,
    target: PathBuf,
    historical: String,
    current: String,
    historical_bytes: Option<Vec<u8>>,
    comparison_bytes: Option<Vec<u8>>,
    disk: Option<Vec<u8>>,
    hunks: Vec<HistoryHunk>,
}

struct PreparedFile {
    source: PathBuf,
    worktree_root: PathBuf,
    buffer: Entity<Buffer>,
    version: clock::Global,
    current: String,
    disk: Option<Vec<u8>>,
    historical: String,
}

struct PreparedRemoval {
    source: PathBuf,
    worktree_root: PathBuf,
    project_path: ProjectPath,
    disk: Vec<u8>,
    buffer: Option<(Entity<Buffer>, clock::Global)>,
}

struct HistoryView {
    pub(crate) history: LocalHistory,
    writer: Option<HistoryWriter>,
    scope: PathBuf,
    scopes: Vec<PathBuf>,
    file_scope: bool,
    project: Entity<Project>,
    entries: Vec<TimelineEntry>,
    selected: Option<usize>,
    labels: Vec<HistoryLabel>,
    rows: Vec<TimelineRow>,
    selected_label: Option<u128>,
    compare_to: Option<TimelineEntry>,
    search_input: Entity<Editor>,
    label_input: Entity<Editor>,
    retention_input: Entity<Editor>,
    patch_base: Option<u128>,
    preview: Option<Preview>,
    old_editor: Entity<Editor>,
    current_editor: Entity<Editor>,
    diff_editor: Entity<Editor>,
    old_blocks: Vec<CustomBlockId>,
    current_blocks: Vec<CustomBlockId>,
    show_diff: bool,
    status: String,
    /// A message that waits for the next load to finish before it is shown.
    notice: Option<String>,
    busy: bool,
}

async fn flush_history(writer: Option<HistoryWriter>) -> std::io::Result<()> {
    match writer {
        Some(writer) => writer.flush().await,
        None => Ok(()),
    }
}

async fn put_history_label(
    writer: Option<HistoryWriter>,
    scope: PathBuf,
    name: String,
) -> std::io::Result<HistoryLabel> {
    writer
        .ok_or_else(|| std::io::Error::other("Local History is unavailable"))?
        .label(scope, name)
        .await
}

impl HistoryView {
    fn new(
        scope: PathBuf,
        scopes: Vec<PathBuf>,
        file_scope: bool,
        history: LocalHistory,
        writer: Option<HistoryWriter>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = Self {
            history,
            writer,
            scope,
            scopes,
            file_scope,
            project,
            entries: Vec::new(),
            selected: None,
            labels: Vec::new(),
            rows: Vec::new(),
            selected_label: None,
            compare_to: None,
            search_input: cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Search historical content", window, cx);
                editor
            }),
            label_input: cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Name a checkpoint", window, cx);
                editor
            }),
            retention_input: cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Unlimited", window, cx);
                editor
            }),
            patch_base: None,
            preview: None,
            old_editor: Self::preview_editor(window, cx),
            current_editor: Self::preview_editor(window, cx),
            diff_editor: Self::preview_editor(window, cx),
            old_blocks: Vec::new(),
            current_blocks: Vec::new(),
            show_diff: false,
            status: String::new(),
            notice: None,
            busy: false,
        };
        cx.subscribe_in(
            &this.old_editor,
            window,
            |this, editor, event, window, cx| {
                if matches!(
                    event,
                    EditorEvent::ScrollPositionChanged { local: true, .. }
                ) && !this.show_diff
                {
                    let position = editor.update(cx, |editor, cx| editor.scroll_position(cx));
                    this.current_editor.update(cx, |editor, cx| {
                        let mut current = editor.scroll_position(cx);
                        current.y = position.y;
                        editor.set_scroll_position_internal(current, false, false, window, cx);
                    });
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &this.current_editor,
            window,
            |this, editor, event, window, cx| {
                if matches!(
                    event,
                    EditorEvent::ScrollPositionChanged { local: true, .. }
                ) && !this.show_diff
                {
                    let position = editor.update(cx, |editor, cx| editor.scroll_position(cx));
                    this.old_editor.update(cx, |editor, cx| {
                        let mut current = editor.scroll_position(cx);
                        current.y = position.y;
                        editor.set_scroll_position_internal(current, false, false, window, cx);
                    });
                }
            },
        )
        .detach();
        this
    }

    fn preview_editor(window: &mut Window, cx: &mut Context<Self>) -> Entity<Editor> {
        let buffer = cx.new(|cx| Buffer::local("", cx));
        cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer, None, window, cx);
            editor.set_read_only(true);
            editor.set_soft_wrap_mode(language::language_settings::SoftWrap::None, cx);
            editor
        })
    }

    fn set_preview_text(
        editor: &Entity<Editor>,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        editor.update(cx, |editor, cx| editor.set_text(value, window, cx));
    }

    fn clear_diff_blocks(&mut self, cx: &mut Context<Self>) {
        for (editor, blocks) in [
            (&self.old_editor, &mut self.old_blocks),
            (&self.current_editor, &mut self.current_blocks),
        ] {
            let ids = blocks.drain(..).collect();
            editor.update(cx, |editor, cx| {
                editor.remove_blocks(ids, None, cx);
                editor.clear_row_highlights::<HistoryDiffHighlight>();
            });
        }
    }

    fn show_hunks(
        &mut self,
        old_text: &str,
        current_text: &str,
        hunks: &[HistoryHunk],
        allow_restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_diff_blocks(cx);
        let view = cx.weak_entity();
        for (historical, editor, blocks) in [
            (true, &self.old_editor, &mut self.old_blocks),
            (false, &self.current_editor, &mut self.current_blocks),
        ] {
            *blocks = editor.update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let mut properties = Vec::new();
                for (index, hunk) in hunks.iter().enumerate() {
                    let (rows, bytes, other_rows, content) = if historical {
                        (
                            &hunk.historical_rows,
                            &hunk.historical_bytes,
                            &hunk.current_rows,
                            old_text,
                        )
                    } else {
                        (
                            &hunk.current_rows,
                            &hunk.current_bytes,
                            &hunk.historical_rows,
                            current_text,
                        )
                    };
                    let start = snapshot.anchor_before(MultiBufferOffset(bytes.start));
                    let end = snapshot.anchor_after(MultiBufferOffset(bytes.end));
                    if !bytes.is_empty() {
                        editor.highlight_rows::<HistoryDiffHighlight>(
                            start..end,
                            if historical {
                                |cx| cx.theme().status().deleted_background
                            } else {
                                |cx| cx.theme().status().created_background
                            },
                            RowHighlightOptions::default(),
                            cx,
                        );
                    }
                    // Use display blocks so alignment never modifies source text
                    // or introduces synthetic characters into clipboard selections.
                    let placement = |offset: usize| {
                        let anchor = snapshot.anchor_before(MultiBufferOffset(offset));
                        if offset == content.len()
                            && !content.is_empty()
                            && !content.ends_with('\n')
                        {
                            BlockPlacement::Below(anchor)
                        } else {
                            BlockPlacement::Above(anchor)
                        }
                    };
                    let weak = view.clone();
                    properties.push(BlockProperties {
                        placement: placement(bytes.start),
                        height: Some(1),
                        style: BlockStyle::Fixed,
                        priority: 0,
                        render: Arc::new(move |block_cx| {
                            let weak = weak.clone();
                            h_flex()
                                .size_full()
                                .gap_1()
                                .px_1()
                                .bg(block_cx
                                    .app
                                    .theme()
                                    .colors()
                                    .editor_highlighted_line_background)
                                .child(Label::new(format!("Change {}", index + 1)))
                                .when(historical && allow_restore, |row| {
                                    row.child(
                                        Button::new(("inline-restore", index), "Restore →")
                                            .on_click(move |_, window, cx| {
                                                weak.update(cx, |this, cx| {
                                                    this.restore(Some(index), window, cx)
                                                })
                                                .ok();
                                            }),
                                    )
                                })
                                .into_any_element()
                        }),
                    });
                    let difference = other_rows
                        .end
                        .saturating_sub(other_rows.start)
                        .saturating_sub(rows.end.saturating_sub(rows.start));
                    if difference > 0 {
                        properties.push(BlockProperties {
                            placement: placement(bytes.end),
                            height: Some(difference),
                            style: BlockStyle::Fixed,
                            priority: 1,
                            render: Arc::new(|block_cx| {
                                div()
                                    .size_full()
                                    .bg(block_cx
                                        .app
                                        .theme()
                                        .colors()
                                        .editor_highlighted_line_background)
                                    .into_any_element()
                            }),
                        });
                    }
                }
                let ids = editor.insert_blocks(properties, None, cx);
                editor.set_scroll_position_internal(gpui::point(0., 0.), false, false, window, cx);
                ids
            });
        }
    }

    fn rebuild_rows(&mut self) {
        let mut rows = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.revision.timestamp_nanos, TimelineRow::Revision(index)))
            .chain(
                self.labels
                    .iter()
                    .enumerate()
                    .map(|(index, label)| (label.timestamp_nanos, TimelineRow::Label(index))),
            )
            .collect::<Vec<_>>();
        rows.sort_unstable_by_key(|(timestamp, _)| std::cmp::Reverse(*timestamp));
        self.rows = rows.into_iter().map(|(_, row)| row).collect();
    }

    fn render_timeline_rows(
        &self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        self.rows[range]
            .iter()
            .map(|row| match *row {
                TimelineRow::Label(index) => {
                    let label = &self.labels[index];
                    let timestamp = label.timestamp_nanos;
                    div()
                        .id(("history-label", index))
                        .h(gpui::px(48.))
                        .p_1()
                        .cursor_pointer()
                        .overflow_hidden()
                        .when(self.selected_label == Some(timestamp), |this| {
                            this.bg(cx.theme().colors().element_selected)
                        })
                        .child(
                            v_flex()
                                .child(Label::new(format!("Label: {}", label.name)))
                                .child(Label::new(label.timestamp_label())),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_label(timestamp, window, cx)
                        }))
                        .into_any_element()
                }
                TimelineRow::Revision(index) => {
                    let entry = &self.entries[index];
                    let name = entry
                        .source
                        .strip_prefix(&self.scope)
                        .ok()
                        .filter(|path| !path.as_os_str().is_empty())
                        .unwrap_or(&entry.source);
                    div()
                        .id(("revision", index))
                        .h(gpui::px(48.))
                        .p_1()
                        .cursor_pointer()
                        .overflow_hidden()
                        .when(self.selected == Some(index), |this| {
                            this.bg(cx.theme().colors().element_selected)
                        })
                        .child(
                            v_flex()
                                .child(Label::new(entry.revision.timestamp_label()))
                                .child(Label::new(format!(
                                    "{}{}",
                                    name.display(),
                                    if entry.revision.is_deleted() {
                                        " (deleted)"
                                    } else if entry.revision.is_created() {
                                        " (created)"
                                    } else {
                                        ""
                                    }
                                ))),
                        )
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.select(index, window, cx)),
                        )
                        .into_any_element()
                }
            })
            .collect()
    }

    fn selected_timestamp(&self) -> Option<u128> {
        self.selected_label.or_else(|| {
            self.selected
                .and_then(|index| self.entries.get(index))
                .map(|entry| entry.revision.timestamp_nanos)
        })
    }

    fn put_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let name = self.label_input.read(cx).text(cx);
        if name.trim().is_empty() {
            self.status = "Enter a checkpoint name".into();
            cx.notify();
            return;
        }
        let scope = self.scope.clone();
        self.busy = true;
        self.status = "Saving checkpoint…".into();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = put_history_label(writer, scope, name).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        this.label_input
                            .update(cx, |editor, cx| editor.set_text("", window, cx));
                        this.refresh(window, cx);
                    }
                    Err(error) => this.status = format!("Could not save checkpoint: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn select_label(&mut self, timestamp: u128, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.selected = None;
        self.selected_label = Some(timestamp);
        self.compare_to = None;
        self.preview = None;
        self.clear_diff_blocks(cx);
        for editor in [&self.old_editor, &self.current_editor, &self.diff_editor] {
            Self::set_preview_text(editor, String::new(), window, cx);
        }
        self.status =
            "Checkpoint selected. Recover or export the recorded state at this timestamp.".into();
        cx.notify();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = "Loading history…".into();
        let scope = self.scope.clone();
        let scopes = self.scopes.clone();
        let file_scope = self.file_scope;
        let query = self.search_input.read(cx).text(cx);
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                flush_history(writer.clone()).await?;
                let history = history.clone();
                cx.background_spawn(async move {
                    let mut entries = if file_scope {
                        history.file_timeline(&scope)?
                    } else {
                        history.timeline_for_scopes(&scopes)?
                    };
                    if !query.is_empty() {
                        let mut filtered = Vec::new();
                        for entry in entries {
                            if !entry.revision.is_deleted()
                                && String::from_utf8(entry.revision.read()?)
                                    .is_ok_and(|text| text.contains(&query))
                            {
                                filtered.push(entry);
                            }
                        }
                        entries = filtered;
                    }
                    let labels = history
                        .labels(&scope)?
                        .into_iter()
                        .filter(|label| {
                            scopes.iter().any(|scope| {
                                scope.starts_with(&label.scope) || label.scope.starts_with(scope)
                            })
                        })
                        .collect();
                    Ok::<_, std::io::Error>((entries, labels, history.retention_days()?))
                })
                .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((entries, labels, retention)) => {
                        this.retention_input.update(cx, |editor, cx| {
                            editor.set_text(
                                retention.map(|days| days.to_string()).unwrap_or_default(),
                                window,
                                cx,
                            )
                        });
                        this.entries = entries;
                        this.labels = labels;
                        this.rebuild_rows();
                        this.selected = None;
                        this.selected_label = None;
                        this.compare_to = None;
                        this.preview = None;
                        this.status = format!("{} recorded revisions", this.entries.len());
                        if !this.entries.is_empty() {
                            this.select(0, window, cx);
                        } else if let Some(notice) = this.notice.take() {
                            this.status = notice;
                        }
                    }
                    Err(error) => this.status = format!("History could not be loaded: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        self.selected = Some(index);
        self.selected_label = None;
        self.preview = None;
        self.clear_diff_blocks(cx);
        self.busy = true;
        self.status = "Loading revision…".into();
        let source = if self.file_scope {
            self.scope.clone()
        } else {
            entry.source.clone()
        };
        // A deletion has no contents of its own: offer the last recorded state before it.
        let before_deletion = if entry.revision.is_deleted() {
            self.entries[index + 1..]
                .iter()
                .find(|older| older.source == entry.source && !older.revision.is_deleted())
                .map(|older| older.revision.clone())
        } else {
            None
        };
        let comparison = self
            .compare_to
            .clone()
            .filter(|other| self.file_scope || other.source == entry.source);
        if comparison.is_none() {
            self.compare_to = None;
        }
        // Prefer live text from the project, including changes not yet saved to disk.
        let open_text = self
            .project
            .read(cx)
            .find_worktree(&source, cx)
            .and_then(|(worktree, path)| {
                let path = ProjectPath {
                    worktree_id: worktree.read(cx).id(),
                    path,
                };
                self.project.read(cx).get_open_buffer(&path, cx)
            })
            .map(|buffer| {
                buffer
                    .read(cx)
                    .text_snapshot()
                    .text_with_line_endings()
                    .into_bytes()
            });
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let contents = before_deletion.as_ref().unwrap_or(&entry.revision);
                    let historical_bytes = if contents.is_deleted() {
                        None
                    } else {
                        Some(contents.read()?)
                    };
                    let disk = read_live_file(&source)?;
                    let comparison_bytes = if let Some(other) = comparison {
                        if other.revision.is_deleted() {
                            None
                        } else {
                            Some(other.revision.read()?)
                        }
                    } else {
                        open_text.or_else(|| disk.clone())
                    };
                    let mut historical =
                        String::from_utf8(historical_bytes.clone().unwrap_or_default())?;
                    let mut current =
                        String::from_utf8(comparison_bytes.clone().unwrap_or_default())?;
                    text::LineEnding::normalize(&mut historical);
                    text::LineEnding::normalize(&mut current);
                    let hunks = history_hunks(&current, &historical);
                    let diff = language::unified_diff(&historical, &current);
                    let preview = Preview {
                        entry,
                        target: source,
                        historical,
                        current,
                        historical_bytes,
                        comparison_bytes,
                        disk,
                        hunks,
                    };
                    Ok::<_, anyhow::Error>((preview, diff))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((preview, diff)) => {
                        Self::set_preview_text(
                            &this.old_editor,
                            preview.historical.clone(),
                            window,
                            cx,
                        );
                        Self::set_preview_text(
                            &this.current_editor,
                            preview.current.clone(),
                            window,
                            cx,
                        );
                        Self::set_preview_text(&this.diff_editor, diff, window, cx);
                        let allow_restore =
                            this.compare_to.is_none() && preview.historical_bytes.is_some();
                        this.show_hunks(
                            &preview.historical,
                            &preview.current,
                            &preview.hunks,
                            allow_restore,
                            window,
                            cx,
                        );
                        this.status = this.notice.take().unwrap_or_else(|| {
                            format!(
                                "{} changes · {}",
                                preview.hunks.len(),
                                preview.entry.source.display()
                            )
                        });
                        this.preview = Some(preview);
                    }
                    Err(error) => {
                        this.status = format!(
                            "Text preview unavailable: {error}. \
                             You can still export the point in time."
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn configure_retention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let value = self.retention_input.read(cx).text(cx);
        let days = if value.trim().is_empty() {
            None
        } else {
            match value.trim().parse::<u32>() {
                Ok(days) => Some(days),
                Err(_) => {
                    self.status = "Enter a nonnegative number of days, or leave empty for unlimited retention".into();
                    cx.notify();
                    return;
                }
            }
        };
        let confirmation = window.prompt(
            PromptLevel::Info,
            "Change Local History retention for all local projects?",
            Some(match days {
                None => "All available revisions will be retained indefinitely.",
                Some(0) => "Automatic capture will stop. Existing history and explicit recovery backups will be kept.",
                Some(_) => "Expired revisions and labels will be permanently pruned. One older per-file anchor is retained to reconstruct the cutoff state.",
            }),
            &["Apply", "Cancel"], cx,
        );
        self.busy = true;
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if confirmation.await != Ok(0) {
                    return Ok::<_, std::io::Error>(None);
                }
                flush_history(writer.clone()).await?;
                let history = history.clone();
                cx.background_spawn(async move {
                    history.set_retention_days(days)?;
                    history.prune_expired().map(Some)
                })
                .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(Some(_)) => this.refresh(window, cx),
                    Ok(None) => this.status = "Retention change canceled".into(),
                    Err(error) => this.status = format!("Could not change retention: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn export_scope_patch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (Some(before), Some(after)) = (self.patch_base, self.selected_timestamp()) else {
            return;
        };
        let scope = self.scope.clone();
        let scopes = self.scopes.clone();
        let file_scope = self.file_scope;
        let parent = self
            .project
            .read(cx)
            .find_worktree(&scope, cx)
            .map(|(worktree, _)| worktree.read(cx).abs_path().to_path_buf())
            .unwrap_or_else(|| scope.clone());
        let picker = cx.prompt_for_new_path(&parent, Some("local-history-scope.patch"));
        self.busy = true;
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let Some(destination) = picker.await?? else {
                    return Ok::<_, anyhow::Error>(None);
                };
                flush_history(writer.clone()).await?;
                let history = history.clone();
                cx.background_spawn(async move {
                    let patch = if file_scope {
                        history.patch_states(
                            &scope,
                            history.file_state_at(&scope, before)?,
                            history.file_state_at(&scope, after)?,
                        )?
                    } else {
                        history.patch_between_scopes(&scope, &scopes, before, after)?
                    };
                    if patch.is_empty() {
                        return Err(std::io::Error::other("No changes to export"));
                    }
                    save_history_patch(&destination, &patch)?;
                    Ok(destination)
                })
                .await
                .map(Some)
                .map_err(anyhow::Error::from)
            }
            .await;
            this.update_in(cx, |this, _, cx| {
                this.busy = false;
                this.status = match result {
                    Ok(Some(path)) => format!("Patch saved: {}", path.display()),
                    Ok(None) => "Patch export canceled".into(),
                    Err(error) => format!("Patch export failed: {error}"),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn compare_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(index) = self.selected else { return };
        if self.compare_to.is_some() {
            self.compare_to = None;
        } else {
            self.compare_to = self.entries.get(index).cloned();
        }
        self.select(index, window, cx);
    }

    fn export_patch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(preview) = &self.preview else { return };
        let source = preview.target.clone();
        let old = preview.historical_bytes.clone();
        let new = preview.comparison_bytes.clone();
        let root = self
            .project
            .read(cx)
            .find_worktree(&source, cx)
            .map(|(worktree, _)| worktree.read(cx).abs_path().to_path_buf());
        let Some(root) = root else { return };
        let Some(relative) = source.strip_prefix(&root).ok() else {
            return;
        };
        let filename = if relative.as_os_str().is_empty() {
            source
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        } else {
            relative
                .to_str()
                .map(|name| name.replace(std::path::MAIN_SEPARATOR, "/"))
        };
        let Some(filename) = filename else { return };
        let picker = cx.prompt_for_new_path(&root, Some("local-history.patch"));
        self.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let Some(destination) = picker.await?? else {
                    return Ok::<_, anyhow::Error>(None);
                };
                cx.background_spawn(async move {
                    let patch = history_patch(&filename, old.as_deref(), new.as_deref())?;
                    if patch.is_empty() {
                        return Err(std::io::Error::other("No changes to export"));
                    }
                    save_history_patch(&destination, &patch)?;
                    Ok(destination)
                })
                .await
                .map(Some)
                .map_err(anyhow::Error::from)
            }
            .await;
            this.update_in(cx, |this, _, cx| {
                this.busy = false;
                this.status = match result {
                    Ok(Some(path)) => format!("Patch saved: {}", path.display()),
                    Ok(None) => "Patch export canceled".into(),
                    Err(error) => format!("Patch export failed: {error}"),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(timestamp) = self.selected_timestamp() else {
            return;
        };
        let scope = self.scope.clone();
        let scopes = self.scopes.clone();
        let file_scope = self.file_scope;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a parent folder for a recovered copy".into()),
        });
        self.busy = true;
        self.status = "Choose export location…".into();
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let Some(parent) = picker.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok::<_, anyhow::Error>(None);
                };
                flush_history(writer.clone()).await?;
                let history = history.clone();
                let folder = cx
                    .background_spawn(async move {
                        if file_scope {
                            history.export_states(
                                &scope,
                                history.file_state_at(&scope, timestamp)?,
                                &parent,
                            )
                        } else {
                            history.export_scopes_at(&scope, &scopes, timestamp, &parent)
                        }
                    })
                    .await?;
                Ok(Some(folder))
            }
            .await;
            this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match result {
                    Ok(Some(folder)) => {
                        this.status = format!("Recovered copy: {}", folder.display());
                        cx.reveal_path(&folder);
                    }
                    Ok(None) => this.status = "Export canceled".into(),
                    Err(error) => this.status = format!("Export failed: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Restore known historical contents and optionally trash paths known
    /// absent at the selected timestamp. All affected files are checkpointed
    /// first; unknown paths are never removed.
    fn restore_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(timestamp) = self.selected_timestamp() else {
            return;
        };
        let scope = self.scope.clone();
        let scopes = self.scopes.clone();
        let file_scope = self.file_scope;
        let project = self.project.clone();
        self.busy = true;
        self.status = "Preparing recovery plan…".into();
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                flush_history(writer.clone()).await?;
                let recovery_scope = scope.clone();
                let plan_history = history.clone();
                let (targets, removals, unknown_count) = cx.background_spawn(async move {
                    let mut plan = plan_history.recovery_plan(&scopes, timestamp)?;
                    if file_scope {
                        plan.restore = plan_history.file_state_at(&scope, timestamp)?;
                        if !plan.restore.is_empty() { plan.remove.clear(); }
                    }
                    let mut removals = Vec::new();
                    for source in plan.remove {
                        if read_live_file(&source)?.is_some() { removals.push(source); }
                    }
                    let targets = plan.restore.into_iter().map(|(source, revision)| {
                        let mut historical = String::from_utf8(revision.read()?).map_err(|_| {
                            anyhow::anyhow!("{} is not UTF-8; use export to recover its bytes", source.display())
                        })?;
                        text::LineEnding::normalize(&mut historical);
                        Ok::<_, anyhow::Error>((source, historical))
                    }).collect::<anyhow::Result<Vec<_>>>()?;
                    Ok::<_, anyhow::Error>((targets, removals, plan.unknown.len()))
                }).await?;
                if targets.is_empty() && removals.is_empty() {
                    return Ok::<_, anyhow::Error>(Some((0, 0, unknown_count)));
                }
                let removal_list = removals.iter().take(15).map(|path| path.display().to_string()).collect::<Vec<_>>().join("\n");
                let detail = format!(
                    "Up to {} files will be restored; {} files have recorded evidence of absence at this point; {} paths have unknown earlier history and will be kept. All affected files are checkpointed first. A write failure may stop recovery partway.\n\nFiles eligible for Trash:\n{}{}",
                    targets.len(), removals.len(), unknown_count, removal_list,
                    if removals.len() > 15 { "\n…additional files omitted from this preview" } else { "" },
                );
                let buttons: &[&str] = if removals.is_empty() { &["Recover", "Cancel"] } else { &["Recover and move newer files to Trash", "Recover contents only", "Cancel"] };
                let confirm = cx.prompt(PromptLevel::Info, "Recover the selected point in time?", Some(&detail), buttons);
                let answer = confirm.await.unwrap_or(usize::MAX);
                let remove_newer = !removals.is_empty() && answer == 0;
                if answer != 0 && (removals.is_empty() || answer != 1) { return Ok(None); }

                let mut prepared = Vec::new();
                for (source, historical) in targets {
                    let (project_path, worktree_root) = recovery_path(&project, &source, cx)?;
                    let disk = cx.background_spawn({
                        let source = source.clone();
                        let root = worktree_root.clone();
                        async move {
                            validate_recovery_target(&root, &source)?;
                            read_live_file(&source)
                        }
                    }).await?;
                    let buffer = project.update(cx, |project, cx| project.open_buffer(project_path, cx)).await?;
                    let (version, current, writable) = buffer.read_with(cx, |buffer, _| {
                        (buffer.version(), buffer.text(), buffer.capability() == Capability::ReadWrite)
                    });
                    anyhow::ensure!(writable, "Read-only file: {}", source.display());
                    let disk_matches = disk.as_ref().and_then(|bytes| String::from_utf8(bytes.clone()).ok()).is_some_and(|mut disk_text| {
                        text::LineEnding::normalize(&mut disk_text);
                        disk_text == historical
                    });
                    if current != historical || !disk_matches {
                        prepared.push(PreparedFile { source, worktree_root, buffer, version, current, disk, historical });
                    }
                }
                let mut prepared_removals = Vec::new();
                if remove_newer {
                    for source in removals {
                        let (project_path, worktree_root) = recovery_path(&project, &source, cx)?;
                        let disk = cx.background_spawn({
                            let source = source.clone();
                            let root = worktree_root.clone();
                            async move {
                                validate_recovery_target(&root, &source)?;
                                read_live_file(&source)
                            }
                        }).await?;
                        let Some(disk) = disk else { continue; };
                        let buffer = project.read_with(cx, |project, cx| {
                            anyhow::ensure!(project.entry_for_path(&project_path, cx).is_some_and(|entry| entry.is_file()), "File is not a tracked project entry: {}", source.display());
                            Ok::<_, anyhow::Error>(project.get_open_buffer(&project_path, cx))
                        })?;
                        let buffer = buffer.map(|buffer| {
                            let version = buffer.read_with(cx, |buffer, _| {
                                // Trashing a dirty buffer can leave a conflicting editor open.
                                anyhow::ensure!(!buffer.is_dirty() && buffer.capability() == Capability::ReadWrite, "Save or close dirty/read-only files before PIT removal: {}", source.display());
                                Ok::<_, anyhow::Error>(buffer.version())
                            })?;
                            Ok::<_, anyhow::Error>((buffer, version))
                        }).transpose()?;
                        prepared_removals.push(PreparedRemoval { source, worktree_root, project_path, disk, buffer });
                    }
                }
                flush_history(writer.clone()).await?;
                let mut checkpoints = prepared.iter().map(|file| {
                    let live = file.buffer.read_with(cx, |buffer, _| buffer.text_snapshot().text_with_line_endings());
                    (file.source.clone(), file.worktree_root.clone(), file.disk.clone(), Some(live))
                }).collect::<Vec<_>>();
                checkpoints.extend(prepared_removals.iter().map(|file| {
                    let live = file.buffer.as_ref().map(|(buffer, _)| buffer.read_with(cx, |buffer, _| buffer.text_snapshot().text_with_line_endings()));
                    (file.source.clone(), file.worktree_root.clone(), Some(file.disk.clone()), live)
                }));
                if checkpoints.is_empty() { return Ok(Some((0, 0, unknown_count))); }
                let history = history.clone();
                cx.background_spawn(async move {
                    for (source, root, disk, live) in checkpoints {
                        validate_recovery_target(&root, &source)?;
                        if read_live_file(&source)? != disk {
                            return Err(std::io::Error::other(format!("{} changed during planning", source.display())));
                        }
                        if let Some(bytes) = &disk { history.checkpoint(&source, bytes)?; }
                        if let Some(live) = live { history.checkpoint(&source, live.as_bytes())?; }
                        if disk.is_none() {
                            history.checkpoint_absent(&source)?;
                        }
                    }
                    Ok(())
                }).await?;
                // This named marker survives cancellation, failures and crashes
                // after the preflight, making pre-recovery states discoverable.
                put_history_label(
                    writer.clone(),
                    recovery_scope,
                    "Before Local History recovery".into(),
                )
                .await?;
                for file in &prepared {
                    let unchanged = file.buffer.read_with(cx, |buffer, _| buffer.version() == file.version && buffer.text() == file.current && buffer.capability() == Capability::ReadWrite);
                    anyhow::ensure!(unchanged, "{} changed during planning", file.source.display());
                }
                for file in &prepared_removals {
                    if let Some((buffer, version)) = &file.buffer {
                        let unchanged = buffer.read_with(cx, |buffer, _| buffer.version() == *version && !buffer.is_dirty() && buffer.capability() == Capability::ReadWrite);
                        anyhow::ensure!(unchanged, "{} changed during planning", file.source.display());
                    }
                }
                let mut restored = 0;
                let mut trashed = 0;
                for file in prepared {
                    let result = async {
                        cx.background_spawn({
                            let source = file.source.clone();
                            let root = file.worktree_root.clone();
                            let disk = file.disk.clone();
                            async move {
                                validate_recovery_target(&root, &source)?;
                                if read_live_file(&source)? != disk {
                                    return Err(std::io::Error::other("File changed on disk"));
                                }
                                Ok(())
                            }
                        }).await?;
                        file.buffer.update(cx, |buffer, cx| {
                            anyhow::ensure!(buffer.version() == file.version && buffer.capability() == Capability::ReadWrite, "File changed during recovery");
                            let current_path = buffer.file().and_then(|file| file.as_local()).map(|file| file.abs_path(cx));
                            anyhow::ensure!(current_path.as_ref() == Some(&file.source), "File was moved during recovery");
                            buffer.finalize_last_transaction();
                            buffer.set_text(file.historical, cx);
                            buffer.finalize_last_transaction();
                            Ok::<_, anyhow::Error>(())
                        })?;
                        project.update(cx, |project, cx| project.save_buffer(file.buffer, cx)).await?;
                        Ok::<_, anyhow::Error>(())
                    }.await;
                    if let Err(error) = result {
                        return Err(anyhow::anyhow!("Recovery stopped after {restored} restored files: {error}. See the pre-recovery label."));
                    }
                    restored += 1;
                }
                for file in prepared_removals {
                    let result = async {
                        cx.background_spawn({
                            let source = file.source.clone();
                            let root = file.worktree_root.clone();
                            let disk = file.disk.clone();
                            async move {
                                validate_recovery_target(&root, &source)?;
                                if read_live_file(&source)?.as_deref() != Some(disk.as_slice()) {
                                    return Err(std::io::Error::other("File changed on disk"));
                                }
                                Ok(())
                            }
                        }).await?;
                        if let Some((buffer, version)) = file.buffer {
                            let unchanged = buffer.read_with(cx, |buffer, cx| {
                                buffer.version() == version && !buffer.is_dirty()
                                    && buffer.file().and_then(|file| file.as_local()).map(|file| file.abs_path(cx)).as_ref() == Some(&file.source)
                            });
                            anyhow::ensure!(unchanged, "File changed before Trash operation");
                        }
                        let trash = project.update(cx, |project, cx| project.trash_file(file.project_path, cx))
                            .ok_or_else(|| anyhow::anyhow!("File no longer exists in project"))?;
                        trash.await?;
                        Ok::<_, anyhow::Error>(())
                    }.await;
                    if let Err(error) = result {
                        return Err(anyhow::anyhow!("Recovery stopped after {restored} restores and {trashed} Trash operations: {error}. See the pre-recovery label."));
                    }
                    trashed += 1;
                }
                flush_history(writer.clone()).await?;
                Ok(Some((restored, trashed, unknown_count)))
            }.await;
            this.update_in(cx, |this, _, cx| {
                this.busy = false;
                this.status = match result {
                    Ok(Some((restored, trashed, unknown))) => format!("Recovered {restored} files, moved {trashed} to Trash; kept {unknown} paths with unknown history. Refresh to see new revisions."),
                    Ok(None) => "Recovery canceled".into(),
                    Err(error) => format!("Recovery did not complete: {error}"),
                };
                cx.notify();
            }).ok();
        }).detach();
        cx.notify();
    }

    /// Restore a file or one diff fragment through Zed's actual project buffer.
    /// The displayed current version is a precondition; never apply to a stale diff.
    fn restore(&mut self, fragment: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(preview) = &self.preview else {
            return;
        };
        if preview.historical_bytes.is_none() || self.compare_to.is_some() {
            return;
        }
        let source = preview.target.clone();
        let restored_name = source.file_name().map_or_else(
            || source.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let restored_time = preview.entry.revision.timestamp_label();
        let deleted = preview.entry.revision.is_deleted();
        let (title, detail) = if deleted {
            (
                format!("Restore deleted {restored_name}?"),
                "The file is written to disk with the contents recorded before it was deleted."
                    .to_owned(),
            )
        } else {
            (
                format!("Restore {restored_name} to {restored_time}?"),
                "The current contents are saved as a revision first. Then the file is written to disk."
                    .to_owned(),
            )
        };
        let expected = preview.current.clone();
        let expected_disk = preview.disk.clone();
        let replacement = if let Some(index) = fragment {
            let Some(hunk) = preview.hunks.get(index) else {
                return;
            };
            match restore_fragment(
                &expected,
                &expected,
                hunk.current_bytes.clone(),
                &preview.historical[hunk.historical_bytes.clone()],
            ) {
                Ok(text) => text,
                Err(error) => {
                    self.status = format!("Invalid recovery fragment: {error}");
                    cx.notify();
                    return;
                }
            }
        } else {
            preview.historical.clone()
        };
        let Some((worktree, path)) = self.project.read(cx).find_worktree(&source, cx) else {
            self.status = "File is outside the current project".into();
            cx.notify();
            return;
        };
        if worktree
            .read(cx)
            .entry_for_path(&path)
            .is_some_and(|entry| entry.is_external || entry.is_private)
        {
            self.status = "Recovery is disabled for external or private files".into();
            cx.notify();
            return;
        }
        let worktree_root = worktree.read(cx).abs_path().to_path_buf();
        let project_path = ProjectPath {
            worktree_id: worktree.read(cx).id(),
            path,
        };
        let project = self.project.clone();
        // A fragment replaces only the previewed lines, so it needs no confirmation.
        let confirmation = fragment.is_none().then(|| {
            window.prompt(
                PromptLevel::Info,
                &title,
                Some(&detail),
                &["Restore", "Cancel"],
                cx,
            )
        });
        self.busy = true;
        self.status = "Checkpointing current file before recovery…".into();
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if let Some(confirmation) = confirmation
                    && confirmation.await != Ok(0)
                {
                    return Ok::<_, anyhow::Error>(false);
                }
                cx.background_spawn({
                    let source = source.clone();
                    let root = worktree_root.clone();
                    async move { validate_recovery_target(&root, &source) }
                })
                .await?;
                let buffer = project
                    .update(cx, |project, cx| project.open_buffer(project_path, cx))
                    .await?;
                let (version, current, current_bytes, writable) =
                    buffer.read_with(cx, |buffer, _| {
                        (
                            buffer.version(),
                            buffer.text(),
                            buffer.text_snapshot().text_with_line_endings(),
                            buffer.capability() == Capability::ReadWrite,
                        )
                    });
                anyhow::ensure!(writable, "File is read-only");
                anyhow::ensure!(
                    current == expected,
                    "File changed since preview; refresh and try again"
                );
                flush_history(writer.clone()).await?;
                let source_for_checkpoint = source.clone();
                let history = history.clone();
                cx.background_spawn(async move {
                    let source = source_for_checkpoint;
                    validate_recovery_target(&worktree_root, &source)?;
                    // Preserve the on-disk state as well as an unsaved live buffer.
                    let disk = read_live_file(&source)?;
                    if disk != expected_disk {
                        return Err(std::io::Error::other("File changed on disk since preview"));
                    }
                    match &disk {
                        Some(bytes) => {
                            history.checkpoint(&source, bytes)?;
                            history.checkpoint(&source, current_bytes.as_bytes())?;
                        }
                        None => {
                            // A missing file has no contents: record its absence instead.
                            if !current_bytes.is_empty() {
                                history.checkpoint(&source, current_bytes.as_bytes())?;
                            }
                            history.checkpoint_absent(&source)?;
                        }
                    }
                    if read_live_file(&source)? != disk {
                        return Err(std::io::Error::other(
                            "File changed on disk during checkpoint",
                        ));
                    }
                    Ok(())
                })
                .await?;
                buffer.update(cx, |buffer, cx| {
                    anyhow::ensure!(
                        buffer.version() == version && buffer.capability() == Capability::ReadWrite,
                        "File changed during checkpoint"
                    );
                    let current_path = buffer
                        .file()
                        .and_then(|file| file.as_local())
                        .map(|file| file.abs_path(cx));
                    anyhow::ensure!(
                        current_path.as_ref() == Some(&source),
                        "File moved during checkpoint"
                    );
                    buffer.finalize_last_transaction();
                    buffer.set_text(replacement, cx);
                    buffer.finalize_last_transaction();
                    Ok::<_, anyhow::Error>(())
                })?;
                project
                    .update(cx, |project, cx| project.save_buffer(buffer, cx))
                    .await?;
                flush_history(writer.clone()).await?;
                Ok::<_, anyhow::Error>(true)
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(true) => {
                        this.notice = Some(format!(
                            "Restored {restored_name} to {restored_time}; \
                             the previous contents are saved as a revision"
                        ));
                        this.refresh(window, cx);
                    }
                    Ok(false) => this.status = "Restore canceled".into(),
                    Err(error) => this.status = format!("Recovery did not complete: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

fn recovery_path(
    project: &Entity<Project>,
    source: &std::path::Path,
    cx: &gpui::AsyncWindowContext,
) -> anyhow::Result<(ProjectPath, PathBuf)> {
    project.read_with(cx, |project, cx| {
        let (worktree, path) = project
            .find_worktree(source, cx)
            .ok_or_else(|| anyhow::anyhow!("{} is outside the project", source.display()))?;
        let worktree = worktree.read(cx);
        anyhow::ensure!(worktree.is_local(), "Remote recovery is unsupported");
        anyhow::ensure!(
            !worktree
                .entry_for_path(&path)
                .is_some_and(|entry| entry.is_external || entry.is_private || entry.is_fifo),
            "Private, external or special file: {}",
            source.display()
        );
        Ok((
            ProjectPath {
                worktree_id: worktree.id(),
                path,
            },
            worktree.abs_path().to_path_buf(),
        ))
    })
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_restore = !self.busy
            && self.compare_to.is_none()
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.historical_bytes.is_some());
        let has_timestamp = self.selected_timestamp().is_some();
        let background = cx.theme().colors().background;
        let border = cx.theme().colors().border;
        let selected = self.selected;
        v_flex()
            .size_full()
            .bg(background)
            .child(h_flex().p_2().gap_2()
                .child(Label::new(if self.scopes.len() == 1 { format!("Local History · {}", self.scope.display()) } else { format!("Local History · {} selected paths", self.scopes.len()) }))
                .child(Button::new("refresh", "Refresh").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))))
                .child(Button::new("export", "Recover point in time to folder…").disabled(self.busy || !has_timestamp).on_click(cx.listener(|this, _, window, cx| this.export(window, cx))))
                .child(Button::new("restore-scope", "Recover point in time…").disabled(self.busy || !has_timestamp).on_click(cx.listener(|this, _, window, cx| this.restore_scope(window, cx))))
                .child(Button::new("revert", "Restore selected file").disabled(!can_restore).on_click(cx.listener(|this, _, window, cx| this.restore(None, window, cx)))))
            .child(h_flex().p_2().gap_2()
                .child(div().flex_1().min_w_0().child(self.search_input.clone()))
                .child(Button::new("search", "Search").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))))
                .child(div().flex_1().min_w_0().child(self.label_input.clone()))
                .child(Button::new("put-label", "Put label").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.put_label(window, cx)))))
            .child(h_flex().p_2().gap_2()
                .child(Label::new("Retention (calendar days; 0 = off)"))
                .child(div().w(gpui::px(100.)).child(self.retention_input.clone()))
                .child(Button::new("retention", "Apply").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.configure_retention(window, cx))))
                .child(Button::new("pin-patch", if self.patch_base.is_some() { "Clear patch base" } else { "Pin patch base" })
                    .disabled(self.busy || (!has_timestamp && self.patch_base.is_none())).on_click(cx.listener(|this, _, _, cx| {
                        this.patch_base = if this.patch_base.is_some() { None } else { this.selected_timestamp() };
                        cx.notify();
                    })))
                .child(Button::new("scope-patch", "Export scope patch…").disabled(self.busy || !has_timestamp || self.patch_base.is_none()).on_click(cx.listener(|this, _, window, cx| this.export_scope_patch(window, cx)))))
            .child(h_flex().flex_1().min_h_0().overflow_hidden()
                .child(v_flex().w(gpui::px(330.)).h_full().border_r_1().border_color(border)
                    .child(Label::new("Revision timeline"))
                    .child(uniform_list("history-timeline", self.rows.len(), cx.processor(|this, range: Range<usize>, _, cx| {
                        this.render_timeline_rows(range, cx)
                    })).flex_1().min_h_0()))
                .child(v_flex().flex_1().min_w_0().h_full()
                    .child(h_flex().p_2().gap_2()
                        .child(Button::new("comparison", if self.show_diff { "Side by side" } else { "Unified diff" }).on_click(cx.listener(|this, _, _, cx| {
                            this.show_diff = !this.show_diff;
                            cx.notify();
                        })))
                        .child(Button::new("compare-historical", if self.compare_to.is_some() { "Compare with current" } else { "Pin revision for comparison" })
                            .disabled(self.busy || selected.is_none()).on_click(cx.listener(|this, _, window, cx| this.compare_selected(window, cx))))
                        .child(Button::new("export-patch", "Create patch…").disabled(self.busy || self.preview.is_none()).on_click(cx.listener(|this, _, window, cx| this.export_patch(window, cx))))
                        .child(Button::new("copy-version", "Copy revision").disabled(self.preview.is_none()).on_click(cx.listener(|this, _, _, cx| {
                            if let Some(preview) = &this.preview {
                                cx.write_to_clipboard(ClipboardItem::new_string(preview.historical.clone()));
                            }
                        }))))
                    .child(if self.show_diff {
                        div().flex_1().min_h_0().child(self.diff_editor.clone()).into_any_element()
                    } else {
                        h_flex().flex_1().min_h_0()
                            .child(v_flex().flex_1().min_w_0().h_full().border_r_1().border_color(border)
                                .child(Label::new("Historical revision — select text to copy"))
                                .child(div().flex_1().min_h_0().child(self.old_editor.clone())))
                            .child(v_flex().flex_1().min_w_0().h_full()
                                .child(Label::new(if self.compare_to.is_some() { "Pinned historical revision" } else { "Current file" }))
                                .child(div().flex_1().min_h_0().child(self.current_editor.clone())))
                            .into_any_element()
                    })
                    .child(div().id("history-fragments").max_h(gpui::px(150.)).overflow_y_scroll()
                        .children(self.preview.iter().flat_map(|preview| preview.hunks.iter().enumerate()).map(|(index, hunk)| {
                            h_flex().p_1().gap_2()
                                .child(Label::new(format!("Change {} · current lines {}–{} · historical lines {}–{}", index + 1, hunk.current_rows.start + 1, hunk.current_rows.end.max(hunk.current_rows.start + 1), hunk.historical_rows.start + 1, hunk.historical_rows.end.max(hunk.historical_rows.start + 1))))
                                .child(Button::new(("restore-fragment", index), "Restore fragment").disabled(!can_restore)
                                    .on_click(cx.listener(move |this, _, window, cx| this.restore(Some(index), window, cx))))
                                .child(Button::new(("copy-fragment", index), "Copy fragment").on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(preview) = &this.preview
                                        && let Some(hunk) = preview.hunks.get(index)
                                    {
                                        cx.write_to_clipboard(ClipboardItem::new_string(preview.historical[hunk.historical_bytes.clone()].to_owned()));
                                    }
                                })))
                        })))))
            .child(div().p_2().border_t_1().border_color(border).child(Label::new(self.status.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor_tests::init_test;

    #[gpui::test]
    async fn test_local_history_diff_blocks_preserve_selectable_source_text(
        cx: &mut gpui::TestAppContext,
    ) {
        init_test(cx, |_| {});
        let fs = project::FakeFs::new(cx.executor());
        let root = if cfg!(windows) {
            PathBuf::from("C:\\history-test")
        } else {
            PathBuf::from("/history-test")
        };
        fs.insert_tree(&root, serde_json::json!({ "file": "" }))
            .await;
        let project = Project::test(fs, [root.as_path()], cx).await;
        let path = root.join("file");
        let store = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(store.path().to_owned());
        let view = cx.add_window(|window, cx| {
            HistoryView::new(
                path.clone(),
                vec![path],
                true,
                history,
                None,
                project,
                window,
                cx,
            )
        });
        view.update(cx, |view, window, cx| {
            let old = "same\nold\nextra\nlast\n";
            let current = "same\nnew\nlast\n";
            let hunks = history_hunks(current, old);
            HistoryView::set_preview_text(&view.old_editor, old.to_owned(), window, cx);
            HistoryView::set_preview_text(&view.current_editor, current.to_owned(), window, cx);
            view.show_hunks(old, current, &hunks, true, window, cx);
            assert!(!view.old_blocks.is_empty());
            assert!(view.current_blocks.len() > view.old_blocks.len());
            assert_eq!(view.old_editor.read(cx).text(cx), old);
            assert_eq!(view.current_editor.read(cx).text(cx), current);
            assert!(
                view.old_editor
                    .read(cx)
                    .highlighted_rows::<HistoryDiffHighlight>(cx)
                    .next()
                    .is_some()
            );
            view.clear_diff_blocks(cx);
            assert!(view.old_blocks.is_empty());
            assert!(view.current_blocks.is_empty());
        })
        .unwrap();
    }

    use gpui::{TestAppContext, VisualTestContext};
    use project::{Project, local_history::HistoryWriter};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct Harness {
        _directory: tempfile::TempDir,
        history: LocalHistory,
        writer: HistoryWriter,
        project: Entity<Project>,
        path: PathBuf,
    }

    fn now_nanos() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    fn recorded(history: &LocalHistory, path: &std::path::Path) -> Vec<String> {
        history
            .revisions(path)
            .unwrap()
            .iter()
            .filter(|revision| !revision.is_deleted())
            .map(|revision| String::from_utf8(revision.read().unwrap()).unwrap())
            .collect()
    }

    async fn harness(cx: &mut TestAppContext) -> Harness {
        init_test(cx, |_| {});
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "current\n").unwrap();
        let (project, history, writer) =
            Project::test_with_local_history(&root, directory.path().join("history"), cx).await;
        writer.flush_all().await.unwrap();
        Harness {
            _directory: directory,
            history,
            writer,
            project,
            path,
        }
    }

    fn open_view<'a>(
        harness: &Harness,
        scope: PathBuf,
        file_scope: bool,
        cx: &'a mut TestAppContext,
    ) -> (Entity<HistoryView>, &'a mut VisualTestContext) {
        let history = harness.history.clone();
        let writer = harness.writer.clone();
        let project = harness.project.clone();
        let scopes = vec![scope.clone()];
        cx.add_window_view(move |window, cx| {
            let mut view = HistoryView::new(
                scope.clone(),
                scopes,
                file_scope,
                history,
                Some(writer),
                project,
                window,
                cx,
            );
            view.refresh(window, cx);
            view
        })
    }

    /// Runs queued work, then waits for real file I/O on other threads until the window is idle.
    async fn settle(view: &Entity<HistoryView>, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            cx.executor().run_until_parked();
            if !cx.update(|_, cx| view.read(cx).busy) {
                return;
            }
            cx.executor().timer(Duration::from_millis(5)).await;
        }
        panic!("Local History window stayed busy");
    }

    fn in_view<T>(
        view: &Entity<HistoryView>,
        cx: &mut VisualTestContext,
        update: impl FnOnce(&mut HistoryView, &mut Window, &mut Context<HistoryView>) -> T,
    ) -> T {
        cx.update(|window, cx| view.update(cx, |view, cx| update(view, window, cx)))
    }

    fn read_view<T>(
        view: &Entity<HistoryView>,
        cx: &mut VisualTestContext,
        read: impl FnOnce(&HistoryView) -> T,
    ) -> T {
        cx.update(|_, cx| read(view.read(cx)))
    }

    #[gpui::test]
    async fn test_local_history_restore_saves_the_file_and_the_previous_contents(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        harness
            .history
            .record(&harness.path, b"before\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| view.select(0, window, cx));
        settle(&view, cx).await;
        let restored_time_label = read_view(&view, cx, |view| {
            view.preview
                .as_ref()
                .unwrap()
                .entry
                .revision
                .timestamp_label()
        });
        in_view(&view, cx, |view, window, cx| view.restore(None, window, cx));
        cx.executor().run_until_parked();
        assert_eq!(
            cx.pending_prompt().map(|(title, _)| title),
            Some(format!("Restore main.rs to {restored_time_label}?"))
        );
        cx.simulate_prompt_answer("Restore");
        settle(&view, cx).await;
        harness.writer.flush_all().await.unwrap();
        assert_eq!(std::fs::read_to_string(&harness.path).unwrap(), "before\n");
        let recorded = recorded(&harness.history, &harness.path);
        assert_eq!(recorded.last().unwrap(), "before\n");
        assert!(recorded.contains(&"current\n".to_owned()));
        assert!(read_view(&view, cx, |view| view
            .status
            .starts_with("Restored main.rs")));
    }

    #[gpui::test]
    async fn test_local_history_restores_a_deleted_file(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        let base = now_nanos();
        harness
            .history
            .record(&harness.path, b"last saved\n", base - 30)
            .unwrap();
        harness
            .history
            .record_deleted(&harness.path, base - 20)
            .unwrap();
        std::fs::remove_file(&harness.path).unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        assert_eq!(read_view(&view, cx, |view| view.selected), Some(0));
        in_view(&view, cx, |view, window, cx| view.restore(None, window, cx));
        cx.executor().run_until_parked();
        assert!(
            matches!(cx.pending_prompt(), Some((title, _)) if title == "Restore deleted main.rs?")
        );
        cx.simulate_prompt_answer("Restore");
        settle(&view, cx).await;
        harness.writer.flush_all().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&harness.path).unwrap(),
            "last saved\n"
        );
        let recorded = recorded(&harness.history, &harness.path);
        assert_eq!(recorded.last().unwrap(), "last saved\n");
        assert!(!recorded.contains(&String::new()));
    }

    #[gpui::test]
    async fn test_local_history_fragment_restore_asks_nothing(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        harness
            .history
            .record(&harness.path, b"keep\nbefore\n", now_nanos() - 10)
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| {
            view.restore(Some(0), window, cx)
        });
        cx.executor().run_until_parked();
        assert!(!cx.has_pending_prompt());
        settle(&view, cx).await;
        harness.writer.flush_all().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&harness.path).unwrap(),
            "keep\nbefore\n"
        );
    }
}
