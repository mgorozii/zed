//! Native window for browsing and recovering persistent local history.

use crate::{
    Editor, EditorEvent, MultiBufferOffset, RowHighlightOptions,
    display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId},
};
use gpui::{
    App, AppContext as _, AsyncWindowContext, ClipboardItem, Context, Div, ElementId, Entity,
    FocusHandle, Focusable, Hsla, PathPromptOptions, PromptLevel, Render, ScrollStrategy, Stateful,
    TaskExt as _, TitlebarOptions, UniformListScrollHandle, Window, WindowOptions, actions, div,
    prelude::*, uniform_list,
};
use language::{Buffer, Capability};
use project::{
    Project, ProjectPath,
    local_history::{
        HistoryHunk, HistoryLabel, HistoryWriter, LocalHistory, MAX_RECORDED_FILE_BYTES, Revision,
        TimelineEntry, history_hunks, history_patch, read_live_file, restore_fragment,
        save_history_patch, validate_recovery_target,
    },
};
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
use ui::{Button, Label, prelude::*};

// Tab moves between the fields of the window instead of moving the selection.
actions!(local_history, [FocusNext, FocusPrevious]);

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

#[derive(Clone, Copy, PartialEq)]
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
    focus_handle: FocusHandle,
    timeline_scroll: UniformListScrollHandle,
    /// Counts selection loads so that a superseded one is discarded.
    selection_load: u64,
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
    status_error: bool,
    /// The retention field shows the store's value only until the user edits it.
    retention_loaded: bool,
    /// The file is too large for automatic capture.
    above_cap: bool,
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

/// Local time the way the rest of Zed shows dates: "Today at …", "Yesterday at …",
/// then date and time.
fn time_label(timestamp_nanos: u128) -> String {
    i128::try_from(timestamp_nanos)
        .ok()
        .and_then(|timestamp| time::OffsetDateTime::from_unix_timestamp_nanos(timestamp).ok())
        .map(|timestamp| {
            time_format::format_localized_timestamp(
                timestamp,
                time::OffsetDateTime::now_utc(),
                time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC),
                time_format::TimestampFormat::EnhancedAbsolute,
            )
        })
        .unwrap_or_else(|| timestamp_nanos.to_string())
}

/// `(deleted) · time · path`. The marker comes first, so a narrow list still shows it.
/// The path is left out in a window about a single file.
fn revision_label(revision: &Revision, relative: Option<&std::ffi::OsStr>) -> String {
    let marker = if revision.is_deleted() {
        "(deleted) · "
    } else if revision.is_created() {
        "(created) · "
    } else {
        ""
    };
    let time = time_label(revision.timestamp_nanos);
    match relative {
        Some(relative) => format!("{marker}{time} · {}", relative.to_string_lossy()),
        None => format!("{marker}{time}"),
    }
}

fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn empty_state_text(file_scope: bool, query: &str) -> String {
    if !query.is_empty() {
        format!("No revision contains “{query}”")
    } else if file_scope {
        "No history for this file yet".to_owned()
    } else {
        "No history recorded yet".to_owned()
    }
}

/// What a point-in-time restore would touch, decided before the user is asked.
struct RecoveryTargets {
    /// Files with the recorded contents to write back.
    files: Vec<(PathBuf, String)>,
    /// Files with recorded evidence that they did not exist at that point.
    newer: Vec<PathBuf>,
    /// Files that may or may not have existed then. They are never touched.
    unknown: usize,
    /// Targets that could not be read, each with the reason. They are not touched.
    kept: Vec<String>,
}

/// What a point-in-time restore did.
struct RecoveryOutcome {
    restored: usize,
    trashed: usize,
    /// Files that may or may not have existed then. They were not touched.
    unknown: usize,
    /// Paths that could not be prepared, each with the reason. They were not touched.
    kept: Vec<String>,
}

struct RecoveryPrompt {
    title: String,
    detail: String,
    /// The safe answer is first, so it is the one Enter picks.
    buttons: Vec<String>,
}

/// Recorded or on-disk bytes as the text Zed shows. A byte order mark belongs to the
/// file's encoding and is left out, as a buffer leaves it out.
fn text_of(bytes: Vec<u8>) -> std::io::Result<String> {
    let text = String::from_utf8(bytes).map_err(|_| {
        std::io::Error::other(
            "the state is not UTF-8 text; Export snapshot to folder… writes its bytes",
        )
    })?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(text) => text.to_owned(),
        None => text,
    })
}

/// The text a revision recorded, or `None` when it cannot be read or is not text.
fn recorded_text(revision: &Revision) -> Option<String> {
    text_of(revision.read().ok()?).ok()
}

/// "1 file" or "3 files".
fn count(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn listed(items: &[impl std::fmt::Display]) -> String {
    let mut shown = items
        .iter()
        .take(15)
        .map(|item| item.to_string())
        .collect::<Vec<_>>();
    if items.len() > 15 {
        shown.push(format!("… and {} more", items.len() - 15));
    }
    shown.join("\n")
}

fn recovery_prompt(
    scope: &Path,
    time: &str,
    targets: usize,
    removals: &[PathBuf],
    unknown: usize,
    kept: &[String],
) -> RecoveryPrompt {
    // With nothing to restore, the safe answer is to leave everything as it is.
    let changes = targets > 0;
    let mut detail = if changes {
        format!(
            "Up to {} will be restored. Each restored file is saved as a revision first.",
            count(targets, "file", "files")
        )
    } else {
        "No file contents change.".to_owned()
    };
    if unknown > 0 {
        let verb = if unknown == 1 { "has" } else { "have" };
        detail.push_str(&format!(
            " {} {verb} no recorded history at that point and will be kept.",
            count(unknown, "path", "paths")
        ));
    }
    if !removals.is_empty() {
        detail.push_str(&format!(
            "\n\nThese files did not exist at that point:\n{}",
            listed(
                &removals
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>(),
            )
        ));
    }
    if !kept.is_empty() {
        detail.push_str(&format!(
            "\n\nThese cannot be prepared and will be kept:\n{}",
            listed(kept)
        ));
    }
    let mut buttons = vec![
        if changes {
            "Restore contents only"
        } else {
            "Cancel"
        }
        .to_owned(),
    ];
    if !removals.is_empty() {
        let verb = if changes { "Restore and move" } else { "Move" };
        buttons.push(format!(
            "{verb} {} to Trash",
            count(removals.len(), "newer file", "newer files")
        ));
    }
    if changes {
        buttons.push("Cancel".to_owned());
    }
    RecoveryPrompt {
        title: format!("Restore {} to {time}?", scope.display()),
        detail,
        buttons,
    }
}

fn recovery_status(outcome: &RecoveryOutcome) -> String {
    let mut parts = Vec::new();
    if outcome.restored == 0 && outcome.trashed == 0 {
        parts.push("Nothing to restore".to_owned());
    } else {
        let mut done = Vec::new();
        if outcome.restored > 0 {
            done.push(format!(
                "Restored {}",
                count(outcome.restored, "file", "files")
            ));
        }
        if outcome.trashed > 0 {
            done.push(format!(
                "moved {} to Trash",
                count(outcome.trashed, "newer file", "newer files")
            ));
        }
        parts.push(done.join(", "));
    }
    if outcome.unknown > 0 {
        parts.push(format!(
            "kept {} with no recorded history",
            count(outcome.unknown, "path", "paths")
        ));
    }
    if !outcome.kept.is_empty() {
        let verb = if outcome.kept.len() == 1 {
            "was"
        } else {
            "were"
        };
        parts.push(format!(
            "{} could not be prepared and {verb} kept: {}",
            count(outcome.kept.len(), "file", "files"),
            outcome.kept.join(", ")
        ));
    }
    parts.join("; ")
}

fn recovery_targets(
    history: &LocalHistory,
    scopes: &[PathBuf],
    scope: &Path,
    file_scope: bool,
    timestamp: u128,
) -> std::io::Result<RecoveryTargets> {
    let mut plan = history.recovery_plan(scopes, timestamp)?;
    if file_scope {
        plan.restore = history.file_state_at(scope, timestamp)?;
        // A window about one file never offers to move it to the Trash.
        plan.remove.clear();
    }
    let mut targets = RecoveryTargets {
        files: Vec::new(),
        newer: Vec::new(),
        unknown: plan.unknown.len(),
        kept: Vec::new(),
    };
    for source in plan.remove {
        match read_live_file(&source) {
            Ok(Some(_)) => targets.newer.push(source),
            Ok(None) => {}
            Err(error) => targets.kept.push(format!("{}: {error}", source.display())),
        }
    }
    for (source, revision) in plan.restore {
        let contents = revision
            .read()
            .and_then(text_of)
            .map_err(|error| format!("{}: {error}", source.display()));
        match contents {
            Ok(mut historical) => {
                text::LineEnding::normalize(&mut historical);
                targets.files.push((source, historical));
            }
            Err(reason) => targets.kept.push(reason),
        }
    }
    Ok(targets)
}

/// Reads a live file off the foreground thread, refusing to follow a symbolic link.
async fn read_through(
    source: &Path,
    worktree_root: &Path,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<Option<Vec<u8>>> {
    cx.background_spawn({
        let source = source.to_path_buf();
        let root = worktree_root.to_path_buf();
        async move {
            validate_recovery_target(&root, &source)?;
            read_live_file(&source)
        }
    })
    .await
    .map_err(anyhow::Error::from)
}

/// Opens a buffer for every file to restore. A file that cannot be prepared is kept
/// with the reason instead of stopping the whole restore.
async fn prepare_restores(
    project: &Entity<Project>,
    files: Vec<(PathBuf, String)>,
    kept: &mut Vec<String>,
    cx: &mut AsyncWindowContext,
) -> Vec<PreparedFile> {
    let mut prepared = Vec::new();
    for (source, historical) in files {
        let file = async {
            let (project_path, worktree_root) = recovery_path(project, &source, cx)?;
            let disk = read_through(&source, &worktree_root, cx).await?;
            let buffer = project
                .update(cx, |project, cx| project.open_buffer(project_path, cx))
                .await?;
            let (version, current, writable) = buffer.read_with(cx, |buffer, _| {
                (
                    buffer.version(),
                    buffer.text(),
                    buffer.capability() == Capability::ReadWrite,
                )
            });
            anyhow::ensure!(writable, "the file is read-only");
            let disk_matches = disk
                .as_ref()
                .and_then(|bytes| text_of(bytes.clone()).ok())
                .is_some_and(|mut disk_text| {
                    text::LineEnding::normalize(&mut disk_text);
                    disk_text == historical
                });
            // A file that already holds the recorded contents needs no checkpoint.
            let changed = current != historical || !disk_matches;
            Ok::<_, anyhow::Error>(changed.then_some(PreparedFile {
                source: source.clone(),
                worktree_root,
                buffer,
                version,
                current,
                disk,
                historical,
            }))
        }
        .await;
        match file {
            Ok(Some(file)) => prepared.push(file),
            Ok(None) => {}
            Err(error) => kept.push(format!("{}: {error}", source.display())),
        }
    }
    prepared
}

/// Prepares the files to move to the Trash. A file that cannot be prepared is kept
/// with the reason instead of stopping the whole restore.
async fn prepare_removals(
    project: &Entity<Project>,
    newer: Vec<PathBuf>,
    kept: &mut Vec<String>,
    cx: &mut AsyncWindowContext,
) -> Vec<PreparedRemoval> {
    let mut prepared = Vec::new();
    for source in newer {
        let file = async {
            let (project_path, worktree_root) = recovery_path(project, &source, cx)?;
            let disk = read_through(&source, &worktree_root, cx)
                .await?
                .ok_or_else(|| anyhow::anyhow!("the file is no longer on disk"))?;
            let buffer = project.read_with(cx, |project, cx| {
                anyhow::ensure!(
                    project
                        .entry_for_path(&project_path, cx)
                        .is_some_and(|entry| entry.is_file()),
                    "not a tracked project file"
                );
                Ok::<_, anyhow::Error>(project.get_open_buffer(&project_path, cx))
            })?;
            let buffer = match buffer {
                Some(buffer) => {
                    let version = buffer.read_with(cx, |buffer, _| {
                        // Trashing a dirty buffer can leave a conflicting editor open.
                        anyhow::ensure!(
                            !buffer.is_dirty() && buffer.capability() == Capability::ReadWrite,
                            "save or close the file first"
                        );
                        Ok::<_, anyhow::Error>(buffer.version())
                    })?;
                    Some((buffer, version))
                }
                None => None,
            };
            Ok::<_, anyhow::Error>(PreparedRemoval {
                source: source.clone(),
                worktree_root,
                project_path,
                disk,
                buffer,
            })
        }
        .await;
        match file {
            Ok(file) => prepared.push(file),
            Err(error) => kept.push(format!("{}: {error}", source.display())),
        }
    }
    prepared
}

/// Saves the current state of every file the restore is about to touch.
/// Returns false when there is nothing to touch.
async fn checkpoint_files(
    history: LocalHistory,
    prepared: &[PreparedFile],
    removals: &[PreparedRemoval],
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<bool> {
    let mut checkpoints = Vec::new();
    for file in prepared {
        let live = file.buffer.read_with(cx, |buffer, _| {
            buffer.text_snapshot().text_with_line_endings()
        });
        checkpoints.push((
            file.source.clone(),
            file.worktree_root.clone(),
            file.disk.clone(),
            Some(live),
        ));
    }
    for file in removals {
        let live = match &file.buffer {
            Some((buffer, _)) => Some(buffer.read_with(cx, |buffer, _| {
                buffer.text_snapshot().text_with_line_endings()
            })),
            None => None,
        };
        checkpoints.push((
            file.source.clone(),
            file.worktree_root.clone(),
            Some(file.disk.clone()),
            live,
        ));
    }
    if checkpoints.is_empty() {
        return Ok(false);
    }
    cx.background_spawn(async move {
        for (source, root, disk, live) in checkpoints {
            validate_recovery_target(&root, &source)?;
            if read_live_file(&source)? != disk {
                return Err(std::io::Error::other(format!(
                    "{} changed while the restore was prepared",
                    source.display()
                )));
            }
            match disk {
                Some(disk) => {
                    history.checkpoint(&source, &disk)?;
                    if let Some(live) = live {
                        history.checkpoint(&source, live.as_bytes())?;
                    }
                }
                None => {
                    // A missing file has no contents: record its absence instead.
                    if let Some(live) = live.filter(|live| !live.is_empty()) {
                        history.checkpoint(&source, live.as_bytes())?;
                    }
                    history.checkpoint_absent(&source)?;
                }
            }
        }
        Ok::<_, std::io::Error>(())
    })
    .await?;
    Ok(true)
}

/// Nothing may change between the checkpoints and the restore itself.
fn ensure_unchanged(
    prepared: &[PreparedFile],
    removals: &[PreparedRemoval],
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    for file in prepared {
        let unchanged = file.buffer.read_with(cx, |buffer, _| {
            buffer.version() == file.version
                && buffer.text() == file.current
                && buffer.capability() == Capability::ReadWrite
        });
        anyhow::ensure!(
            unchanged,
            "{} changed while the restore was prepared",
            file.source.display()
        );
    }
    for file in removals {
        if let Some((buffer, version)) = &file.buffer {
            let unchanged = buffer.read_with(cx, |buffer, _| {
                buffer.version() == *version
                    && !buffer.is_dirty()
                    && buffer.capability() == Capability::ReadWrite
            });
            anyhow::ensure!(
                unchanged,
                "{} changed while the restore was prepared",
                file.source.display()
            );
        }
    }
    Ok(())
}

/// Writes the recorded contents back and saves. Returns the number of files written.
async fn apply_restores(
    project: &Entity<Project>,
    prepared: Vec<PreparedFile>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<usize> {
    let mut restored = 0;
    for file in prepared {
        let PreparedFile {
            source,
            worktree_root,
            buffer,
            version,
            current: _,
            disk,
            historical,
        } = file;
        let written = async {
            cx.background_spawn({
                let source = source.clone();
                async move {
                    validate_recovery_target(&worktree_root, &source)?;
                    if read_live_file(&source)? != disk {
                        return Err(std::io::Error::other("the file changed on disk"));
                    }
                    Ok::<_, std::io::Error>(())
                }
            })
            .await?;
            buffer.update(cx, |buffer, cx| {
                anyhow::ensure!(
                    buffer.version() == version && buffer.capability() == Capability::ReadWrite,
                    "the file changed during the restore"
                );
                let current_path = buffer
                    .file()
                    .and_then(|file| file.as_local())
                    .map(|file| file.abs_path(cx));
                anyhow::ensure!(
                    current_path.as_ref() == Some(&source),
                    "the file was moved during the restore"
                );
                buffer.finalize_last_transaction();
                buffer.set_text(historical, cx);
                buffer.finalize_last_transaction();
                Ok::<_, anyhow::Error>(())
            })?;
            project
                .update(cx, |project, cx| project.save_buffer(buffer, cx))
                .await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        written.map_err(|error| {
            anyhow::anyhow!(
                "Restore stopped after {}: {error}. See the pre-restore label.",
                count(restored, "file", "files")
            )
        })?;
        restored += 1;
    }
    Ok(restored)
}

/// Moves the files to the Trash. Returns the number of files moved.
async fn apply_removals(
    project: &Entity<Project>,
    prepared: Vec<PreparedRemoval>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<usize> {
    let mut trashed = 0;
    for file in prepared {
        let PreparedRemoval {
            source,
            worktree_root,
            project_path,
            disk,
            buffer,
        } = file;
        let removed = async {
            cx.background_spawn({
                let source = source.clone();
                async move {
                    validate_recovery_target(&worktree_root, &source)?;
                    if read_live_file(&source)?.as_deref() != Some(disk.as_slice()) {
                        return Err(std::io::Error::other("the file changed on disk"));
                    }
                    Ok::<_, std::io::Error>(())
                }
            })
            .await?;
            if let Some((buffer, version)) = &buffer {
                let unchanged = buffer.read_with(cx, |buffer, cx| {
                    buffer.version() == *version
                        && !buffer.is_dirty()
                        && buffer
                            .file()
                            .and_then(|file| file.as_local())
                            .map(|file| file.abs_path(cx))
                            .as_ref()
                            == Some(&source)
                });
                anyhow::ensure!(
                    unchanged,
                    "the file changed before it was moved to the Trash"
                );
            }
            let trash = project
                .update(cx, |project, cx| project.trash_file(project_path, cx))
                .ok_or_else(|| anyhow::anyhow!("the file no longer exists in the project"))?;
            trash.await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        removed.map_err(|error| {
            anyhow::anyhow!(
                "Restore stopped with {} moved to the Trash: {error}. See the pre-restore label.",
                count(trashed, "file", "files")
            )
        })?;
        trashed += 1;
    }
    Ok(trashed)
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
            focus_handle: cx.focus_handle(),
            timeline_scroll: UniformListScrollHandle::new(),
            selection_load: 0,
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
                editor.set_placeholder_text("Label name", window, cx);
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
            status_error: false,
            retention_loaded: false,
            above_cap: false,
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
        // The list takes the keyboard as soon as the window opens.
        window.focus(&this.focus_handle, cx);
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

    /// One line of the timeline: the text is cut short, never wrapped.
    fn timeline_row(
        id: impl Into<ElementId>,
        text: String,
        selected: bool,
        selection: Hsla,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .h(gpui::px(28.))
            .px_2()
            .py_1()
            .cursor_pointer()
            .overflow_hidden()
            .when(selected, |this| this.bg(selection))
            .child(Label::new(text).truncate())
    }

    fn render_timeline_rows(
        &self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let selection = cx.theme().colors().element_selected;
        self.rows[range]
            .iter()
            .map(|row| match *row {
                TimelineRow::Label(index) => {
                    let label = &self.labels[index];
                    let timestamp = label.timestamp_nanos;
                    let text = format!("{} · Label: {}", time_label(timestamp), label.name);
                    Self::timeline_row(
                        ("history-label", index),
                        text,
                        self.selected_label == Some(timestamp),
                        selection,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_label(timestamp, window, cx)
                    }))
                    .into_any_element()
                }
                TimelineRow::Revision(index) => {
                    let entry = &self.entries[index];
                    let relative = (!self.file_scope)
                        .then(|| entry.source.strip_prefix(&self.scope).ok())
                        .flatten()
                        .filter(|path| !path.as_os_str().is_empty())
                        .map(|path| path.as_os_str());
                    Self::timeline_row(
                        ("revision", index),
                        revision_label(&entry.revision, relative),
                        self.selected == Some(index),
                        selection,
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select(index, window, cx)),
                    )
                    .into_any_element()
                }
            })
            .collect()
    }

    fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
        self.status_error = false;
    }

    fn set_error(&mut self, status: impl Into<String>) {
        self.status = status.into();
        self.status_error = true;
    }

    /// Selects again what was selected before the list was reloaded, or the newest revision.
    fn restore_selection(
        &mut self,
        timestamp: Option<u128>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = timestamp.and_then(|timestamp| {
            self.entries
                .iter()
                .position(|entry| entry.revision.timestamp_nanos == timestamp)
        });
        let label = timestamp.filter(|timestamp| {
            self.labels
                .iter()
                .any(|label| label.timestamp_nanos == *timestamp)
        });
        match (revision, label) {
            (Some(index), _) => self.select(index, window, cx),
            (None, Some(timestamp)) => self.select_label(timestamp, window, cx),
            (None, None) if !self.entries.is_empty() => self.select(0, window, cx),
            (None, None) => {}
        }
    }

    /// Tab moves between the list and the three fields, in the order they are shown.
    fn focus_adjacent(&self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut handles = vec![self.focus_handle.clone()];
        for editor in [&self.search_input, &self.label_input, &self.retention_input] {
            handles.push(editor.read(cx).focus_handle(cx).clone());
        }
        let current = handles
            .iter()
            .position(|handle| handle.is_focused(window))
            .unwrap_or(0) as isize;
        let next = (current + step).rem_euclid(handles.len() as isize) as usize;
        window.focus(&handles[next], cx);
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
            self.set_error("Enter a label");
            cx.notify();
            return;
        }
        let scope = self.scope.clone();
        self.busy = true;
        self.set_status("Saving label…");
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
                    Err(error) => this.set_error(format!("Could not save label: {error}")),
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
        self.scroll_to_selection();
        self.compare_to = None;
        self.preview = None;
        self.clear_diff_blocks(cx);
        for editor in [&self.old_editor, &self.current_editor, &self.diff_editor] {
            Self::set_preview_text(editor, String::new(), window, cx);
        }
        if let Some(notice) = self.notice.take() {
            self.set_status(notice);
        } else {
            self.set_status(
                "Label selected. Restore to this point in time, \
                 or export the recorded state.",
            );
        }
        cx.notify();
    }

    /// Reloads the list. What the user selected and typed is kept.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.set_status("Loading history…");
        let scope = self.scope.clone();
        let scopes = self.scopes.clone();
        let file_scope = self.file_scope;
        let query = self.search_input.read(cx).text(cx);
        let selected_timestamp = self.selected_timestamp();
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                flush_history(writer.clone()).await?;
                let history = history.clone();
                let query = query.clone();
                cx.background_spawn(async move {
                    let mut entries = if file_scope {
                        history.file_timeline(&scope)?
                    } else {
                        history.timeline_for_scopes(&scopes)?
                    };
                    if !query.is_empty() {
                        let mut filtered = Vec::new();
                        for entry in entries {
                            if recorded_text(&entry.revision)
                                .is_some_and(|text| text.contains(&query))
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
                    let above_cap = file_scope
                        && std::fs::metadata(&scope)
                            .is_ok_and(|metadata| metadata.len() > MAX_RECORDED_FILE_BYTES);
                    Ok::<_, std::io::Error>((entries, labels, history.retention_days()?, above_cap))
                })
                .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((entries, labels, retention, above_cap)) => {
                        this.above_cap = above_cap;
                        if !this.retention_loaded {
                            let text = retention.map(|days| days.to_string()).unwrap_or_default();
                            this.retention_input
                                .update(cx, |editor, cx| editor.set_text(text, window, cx));
                            this.retention_loaded = true;
                        }
                        this.entries = entries;
                        this.labels = labels;
                        this.rebuild_rows();
                        this.selected = None;
                        this.selected_label = None;
                        this.compare_to = None;
                        this.preview = None;
                        // A preview of the previous list may still be loading.
                        this.selection_load += 1;
                        // The selection's own status follows, so the count waits as a notice.
                        if !query.is_empty() && !this.entries.is_empty() {
                            this.notice = Some(format!(
                                "Found in {}",
                                count(this.entries.len(), "revision", "revisions")
                            ));
                        }
                        let recorded = this.entries.len();
                        this.set_status(if this.entries.is_empty() {
                            empty_state_text(this.file_scope, &query)
                        } else {
                            format!("{recorded} recorded revisions")
                        });
                        if this.entries.is_empty() {
                            if let Some(notice) = this.notice.take() {
                                this.set_status(notice);
                            }
                        } else {
                            this.restore_selection(selected_timestamp, window, cx);
                        }
                    }
                    Err(error) => this.set_error(format!("History could not be loaded: {error}")),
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
        // Loading a preview must not block the next selection: a superseded load is discarded.
        self.selection_load += 1;
        let load = self.selection_load;
        self.scroll_to_selection();
        self.set_status("Loading revision…");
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
                    let mut historical = text_of(historical_bytes.clone().unwrap_or_default())?;
                    let mut current = text_of(comparison_bytes.clone().unwrap_or_default())?;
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
                if this.selection_load != load {
                    return;
                }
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
                        let status = this.notice.take().unwrap_or_else(|| {
                            format!(
                                "{} changes · {}",
                                preview.hunks.len(),
                                preview.entry.source.display()
                            )
                        });
                        this.set_status(status);
                        this.preview = Some(preview);
                    }
                    Err(error) => match this.notice.take() {
                        Some(notice) => this.set_status(notice),
                        None => this.set_error(format!("Text preview unavailable: {error}")),
                    },
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The selected row's position in the list, counting labels.
    fn selected_row(&self) -> Option<usize> {
        let selected = match (self.selected, self.selected_label) {
            (Some(index), _) => TimelineRow::Revision(index),
            (None, Some(timestamp)) => TimelineRow::Label(
                self.labels
                    .iter()
                    .position(|label| label.timestamp_nanos == timestamp)?,
            ),
            (None, None) => return None,
        };
        self.rows.iter().position(|row| *row == selected)
    }

    fn scroll_to_selection(&self) {
        if let Some(row) = self.selected_row() {
            self.timeline_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn select_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.rows.get(row) {
            Some(TimelineRow::Revision(index)) => self.select(*index, window, cx),
            Some(TimelineRow::Label(index)) => {
                let timestamp = self.labels[*index].timestamp_nanos;
                self.select_label(timestamp, window, cx);
            }
            None => {}
        }
    }

    fn select_adjacent(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.rows.is_empty() {
            return;
        }
        // With nothing selected, a step down starts at the first row and a step up at the last.
        let current = match self.selected_row() {
            Some(row) => row as isize,
            None if step < 0 => self.rows.len() as isize,
            None => -1,
        };
        let last = self.rows.len() as isize - 1;
        self.select_row((current + step).clamp(0, last) as usize, window, cx);
    }

    fn select_edge(&mut self, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.rows.is_empty() {
            return;
        }
        let row = if first { 0 } else { self.rows.len() - 1 };
        self.select_row(row, window, cx);
    }

    /// Enter does what the focused field is for, and restores otherwise.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = |editor: &Entity<Editor>| editor.read(cx).focus_handle(cx).is_focused(window);
        if focused(&self.search_input) {
            self.refresh(window, cx);
        } else if focused(&self.label_input) {
            self.put_label(window, cx);
        } else if focused(&self.retention_input) {
            self.configure_retention(window, cx);
        } else if self.selected_label.is_some() {
            self.restore_scope(window, cx);
        } else {
            self.restore(None, window, cx);
        }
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
                    self.set_error("Enter a number of days, or leave empty to keep every revision");
                    cx.notify();
                    return;
                }
            }
        };
        self.busy = true;
        self.set_status("Checking what the new retention would remove…");
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let counted = history.clone();
                let detail = cx
                    .background_spawn(async move {
                        Ok::<_, std::io::Error>(match days {
                            None => "Every revision will be kept.".to_owned(),
                            Some(0) => "Local History stops recording everywhere. \
                                 Existing revisions are kept."
                                .to_owned(),
                            Some(days) => {
                                let cutoff = now_nanos()
                                    .saturating_sub(u128::from(days) * 86_400_000_000_000);
                                let (revisions, labels) = counted.count_before(cutoff)?;
                                let mut removed = Vec::new();
                                if revisions > 0 {
                                    removed.push(count(revisions, "revision", "revisions"));
                                }
                                if labels > 0 {
                                    removed.push(count(labels, "label", "labels"));
                                }
                                let date = time_label(cutoff);
                                if removed.is_empty() {
                                    format!(
                                        "Keep {days} days? \
                                         No revision or label is older than {date}."
                                    )
                                } else {
                                    format!(
                                        "Keep {days} days? This deletes {} older than {date}.",
                                        removed.join(" and ")
                                    )
                                }
                            }
                        })
                    })
                    .await?;
                let confirmation = cx
                    .prompt(
                        PromptLevel::Info,
                        "Change Local History retention for all local projects?",
                        Some(&detail),
                        &["Apply", "Cancel"],
                    )
                    .await;
                if confirmation != Ok(0) {
                    return Ok(None);
                }
                flush_history(writer).await?;
                cx.background_spawn(async move {
                    history.set_retention_days(days)?;
                    history.prune_expired()
                })
                .await
                .map(Some)
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(Some(removed)) => {
                        this.notice = Some(match days {
                            None => "Retention is now unlimited".to_owned(),
                            Some(0) => "Automatic recording is now off for all projects".to_owned(),
                            Some(days) => format!(
                                "Retention set to {days} days; \
                                 {removed} expired revisions and labels removed"
                            ),
                        });
                        this.retention_loaded = false;
                        this.refresh(window, cx);
                    }
                    Ok(None) => this.set_status("Retention change canceled"),
                    Err(error) => this.set_error(format!("Could not change retention: {error}")),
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
                match result {
                    Ok(Some(path)) => this.set_status(format!("Patch saved: {}", path.display())),
                    Ok(None) => this.set_status("Patch export canceled"),
                    Err(error) => this.set_error(format!("Patch export failed: {error}")),
                }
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
                match result {
                    Ok(Some(path)) => this.set_status(format!("Patch saved: {}", path.display())),
                    Ok(None) => this.set_status("Patch export canceled"),
                    Err(error) => this.set_error(format!("Patch export failed: {error}")),
                }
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
        self.set_status("Choose export location…");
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
                        this.set_status(format!("Snapshot exported to {}", folder.display()));
                        cx.reveal_path(&folder);
                    }
                    Ok(None) => this.set_status("Export canceled"),
                    Err(error) => this.set_error(format!("Export failed: {error}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Restores the contents recorded at the selected revision and, when asked to, moves
    /// files that did not exist then to the Trash. Every touched file is saved as a
    /// revision first; a path that cannot be prepared is kept and reported.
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
        self.set_status("Preparing restore…");
        let history = self.history.clone();
        let writer = self.writer.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                flush_history(writer.clone()).await?;
                let plan_history = history.clone();
                let plan_scope = scope.clone();
                let targets = cx
                    .background_spawn(async move {
                        recovery_targets(&plan_history, &scopes, &plan_scope, file_scope, timestamp)
                    })
                    .await?;
                let RecoveryTargets {
                    files,
                    newer,
                    unknown,
                    kept,
                } = targets;
                let mut kept = kept;
                if files.is_empty() && newer.is_empty() {
                    return Ok(Some(RecoveryOutcome {
                        restored: 0,
                        trashed: 0,
                        unknown,
                        kept,
                    }));
                }
                let prompt = recovery_prompt(
                    &scope,
                    &time_label(timestamp),
                    files.len(),
                    &newer,
                    unknown,
                    &kept,
                );
                let confirm = cx.prompt(
                    PromptLevel::Info,
                    &prompt.title,
                    Some(&prompt.detail),
                    &prompt
                        .buttons
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                );
                let answer = confirm.await.unwrap_or(usize::MAX);
                // Answer 1 moves newer files to the Trash. It is offered only when there are some.
                let remove_newer = !newer.is_empty() && answer == 1;
                if answer != 0 && !remove_newer {
                    return Ok(None);
                }
                let prepared = prepare_restores(&project, files, &mut kept, cx).await;
                let removals = if remove_newer {
                    prepare_removals(&project, newer, &mut kept, cx).await
                } else {
                    Vec::new()
                };
                if !checkpoint_files(history.clone(), &prepared, &removals, cx).await? {
                    return Ok(Some(RecoveryOutcome {
                        restored: 0,
                        trashed: 0,
                        unknown,
                        kept,
                    }));
                }
                // This named marker survives cancellation, failures and crashes
                // after the preflight, making pre-recovery states discoverable.
                put_history_label(
                    writer.clone(),
                    scope,
                    "Before Local History recovery".into(),
                )
                .await?;
                ensure_unchanged(&prepared, &removals, cx)?;
                let restored = apply_restores(&project, prepared, cx).await?;
                let trashed = apply_removals(&project, removals, cx).await?;
                flush_history(writer.clone()).await?;
                Ok::<_, anyhow::Error>(Some(RecoveryOutcome {
                    restored,
                    trashed,
                    unknown,
                    kept,
                }))
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(Some(outcome)) => {
                        this.notice = Some(recovery_status(&outcome));
                        this.refresh(window, cx);
                    }
                    Ok(None) => this.set_status("Restore canceled"),
                    Err(error) => this.set_error(format!("Restore did not complete: {error}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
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
        let restored_time = time_label(preview.entry.revision.timestamp_nanos);
        let deleted = self.restores_deleted();
        // A folder window lists several files, so it names the one it restores by its path.
        let restored_name = (!self.file_scope)
            .then(|| source.strip_prefix(&self.scope).ok())
            .flatten()
            .filter(|relative| !relative.as_os_str().is_empty())
            .map(|relative| relative.display().to_string())
            .unwrap_or_else(|| {
                source.file_name().map_or_else(
                    || source.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
            });
        let (title, detail) = if deleted {
            (
                format!("Restore deleted {restored_name}?"),
                "The file is recreated with the contents recorded \
                 before it was deleted."
                    .to_owned(),
            )
        } else {
            (
                format!("Restore {restored_name} to {restored_time}?"),
                "The current contents are saved as a revision first. \
                 Then the file is written to disk."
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
                    self.set_error(format!("Invalid recovery fragment: {error}"));
                    cx.notify();
                    return;
                }
            }
        } else {
            preview.historical.clone()
        };
        let Some((worktree, path)) = self.project.read(cx).find_worktree(&source, cx) else {
            self.set_error("File is outside the current project");
            cx.notify();
            return;
        };
        if worktree
            .read(cx)
            .entry_for_path(&path)
            .is_some_and(|entry| entry.is_external || entry.is_private)
        {
            self.set_error("Restore is disabled for external or private files");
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
        self.set_status("Saving the current file as a revision…");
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
                             the previous state is saved as a revision"
                        ));
                        this.refresh(window, cx);
                    }
                    Ok(false) => this.set_status("Restore canceled"),
                    Err(error) => this.set_error(format!("Restore did not complete: {error}")),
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

impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HistoryView {
    /// The file is gone and the selected revision holds the contents recorded before that.
    fn restores_deleted(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|preview| preview.entry.revision.is_deleted() && preview.disk.is_none())
    }

    /// The selection can be written back as a whole file.
    fn can_restore(&self) -> bool {
        !self.busy
            && self.compare_to.is_none()
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.historical_bytes.is_some())
    }

    fn copy_fragment(&mut self, index: usize, cx: &mut Context<Self>) {
        let fragment = self.preview.as_ref().and_then(|preview| {
            let hunk = preview.hunks.get(index)?;
            Some(preview.historical[hunk.historical_bytes.clone()].to_owned())
        });
        if let Some(fragment) = fragment {
            cx.write_to_clipboard(ClipboardItem::new_string(fragment));
            self.set_status("Fragment copied");
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.scopes.len() == 1 {
            format!("Local History · {}", self.scope.display())
        } else {
            format!("Local History · {} selected paths", self.scopes.len())
        };
        let has_timestamp = self.selected_timestamp().is_some();
        let point_in_time = self.busy || !has_timestamp;
        let restore = if self.restores_deleted() {
            "Restore deleted file"
        } else {
            "Restore selected file"
        };
        h_flex()
            .p_2()
            .gap_2()
            .child(div().flex_1().min_w_0().child(Label::new(title).truncate()))
            .child(
                Button::new("refresh", "Refresh")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                Button::new("export", "Export snapshot to folder…")
                    .disabled(point_in_time)
                    .on_click(cx.listener(|this, _, window, cx| this.export(window, cx))),
            )
            // For a revision of a single file, Restore selected file does the same.
            .when(!self.file_scope || self.selected_label.is_some(), |this| {
                this.child(
                    Button::new("restore-scope", "Restore to this point in time…")
                        .disabled(point_in_time)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.restore_scope(window, cx)),
                        ),
                )
            })
            .child(
                Button::new("revert", restore)
                    .disabled(!self.can_restore())
                    .on_click(cx.listener(|this, _, window, cx| this.restore(None, window, cx))),
            )
    }

    fn render_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .p_2()
            .gap_2()
            .child(div().flex_1().min_w_0().child(self.search_input.clone()))
            .child(
                Button::new("search", "Search")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(div().flex_1().min_w_0().child(self.label_input.clone()))
            .child(
                Button::new("put-label", "Put label")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.put_label(window, cx))),
            )
    }

    fn render_retention(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_timestamp = self.selected_timestamp().is_some();
        let pinned = self.patch_base.is_some();
        h_flex()
            .p_2()
            .gap_2()
            .child(Label::new("Retention (days; empty = unlimited, 0 = off)"))
            .child(div().w(gpui::px(100.)).child(self.retention_input.clone()))
            .child(
                Button::new("retention", "Apply")
                    .disabled(self.busy)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.configure_retention(window, cx)),
                    ),
            )
            .child(
                Button::new(
                    "pin-patch",
                    match self.patch_base {
                        Some(timestamp) => format!("Clear patch base ({})", time_label(timestamp)),
                        None => "Pin patch base".to_owned(),
                    },
                )
                .disabled(self.busy || (!has_timestamp && pinned))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.patch_base = if this.patch_base.is_some() {
                        None
                    } else {
                        this.selected_timestamp()
                    };
                    this.set_status(if this.patch_base.is_some() {
                        "Patch base pinned. Select a later revision, \
                         then choose Export scope patch…"
                    } else {
                        "Patch base cleared"
                    });
                    cx.notify();
                })),
            )
            .child(
                Button::new("scope-patch", "Export scope patch…")
                    .disabled(self.busy || !has_timestamp || !pinned)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.export_scope_patch(window, cx)),
                    ),
            )
    }

    fn render_timeline(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w(gpui::px(330.))
            .h_full()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .child(Label::new("Revision timeline"))
            .when(self.above_cap, |this| {
                this.child(Label::new(
                    "This file is larger than 1 MiB, so new revisions are not recorded.",
                ))
            })
            .child(
                uniform_list(
                    "history-timeline",
                    self.rows.len(),
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        this.render_timeline_rows(range, cx)
                    }),
                )
                .track_scroll(&self.timeline_scroll)
                .flex_1()
                .min_h_0(),
            )
    }

    fn render_preview_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let comparing = self.compare_to.is_some();
        let selected = self.selected;
        h_flex()
            .p_2()
            .gap_2()
            .child(
                Button::new(
                    "comparison",
                    if self.show_diff {
                        "Side by side"
                    } else {
                        "Unified diff"
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_diff = !this.show_diff;
                    cx.notify();
                })),
            )
            .child(
                Button::new(
                    "compare-historical",
                    if comparing {
                        "Compare with current"
                    } else {
                        "Pin revision for comparison"
                    },
                )
                .disabled(self.busy || selected.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.compare_selected(window, cx))),
            )
            .child(
                Button::new("export-patch", "Create patch…")
                    .disabled(self.busy || self.preview.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.export_patch(window, cx))),
            )
            .child(
                Button::new("copy-version", "Copy revision")
                    .disabled(self.preview.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let text = this
                            .preview
                            .as_ref()
                            .map(|preview| preview.historical.clone());
                        if let Some(text) = text {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            this.set_status("Revision copied");
                            cx.notify();
                        }
                    })),
            )
    }

    fn render_comparison(&self, border: Hsla) -> gpui::AnyElement {
        let current_title = if self.compare_to.is_some() {
            "Pinned historical revision"
        } else {
            "Current file"
        };
        if self.show_diff {
            div()
                .flex_1()
                .min_h_0()
                .child(self.diff_editor.clone())
                .into_any_element()
        } else {
            h_flex()
                .flex_1()
                .min_h_0()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .border_r_1()
                        .border_color(border)
                        .child(Label::new("Historical revision — select text to copy"))
                        .child(div().flex_1().min_h_0().child(self.old_editor.clone())),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(Label::new(current_title))
                        .child(div().flex_1().min_h_0().child(self.current_editor.clone())),
                )
                .into_any_element()
        }
    }

    fn render_fragments(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_restore = self.can_restore();
        div()
            .id("history-fragments")
            .max_h(gpui::px(150.))
            .overflow_y_scroll()
            .children(
                self.preview
                    .iter()
                    .flat_map(|preview| preview.hunks.iter().enumerate())
                    .map(|(index, hunk)| {
                        let lines = format!(
                            "current lines {}–{} · historical lines {}–{}",
                            hunk.current_rows.start + 1,
                            hunk.current_rows.end.max(hunk.current_rows.start + 1),
                            hunk.historical_rows.start + 1,
                            hunk.historical_rows.end.max(hunk.historical_rows.start + 1),
                        );
                        h_flex()
                            .p_1()
                            .gap_2()
                            .child(Label::new(format!("Change {} · {lines}", index + 1)))
                            .child(
                                Button::new(("restore-fragment", index), "Restore fragment")
                                    .disabled(!can_restore)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.restore(Some(index), window, cx)
                                    })),
                            )
                            .child(
                                Button::new(("copy-fragment", index), "Copy fragment").on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.copy_fragment(index, cx);
                                    }),
                                ),
                            )
                    }),
            )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let color = if self.status_error {
            theme.status().error
        } else {
            theme.colors().text
        };
        div()
            .p_2()
            .border_t_1()
            .border_color(theme.colors().border)
            .text_color(color)
            .child(Label::new(self.status.clone()))
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("LocalHistory")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.select_adjacent(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.select_adjacent(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, window, cx| {
                this.select_edge(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectLast, window, cx| {
                this.select_edge(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &FocusNext, window, cx| this.focus_adjacent(1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FocusPrevious, window, cx| {
                this.focus_adjacent(-1, window, cx)
            }))
            // A restore that is running needs the window that reports its outcome.
            .on_action(cx.listener(|this, _: &menu::Cancel, window, _| {
                if !this.busy {
                    window.remove_window()
                }
            }))
            .size_full()
            .bg(cx.theme().colors().background)
            .child(self.render_toolbar(cx))
            .child(self.render_fields(cx))
            .child(self.render_retention(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.render_timeline(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_preview_toolbar(cx))
                            .child(self.render_comparison(cx.theme().colors().border))
                            .child(self.render_fragments(cx)),
                    ),
            )
            .child(self.render_status(cx))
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
    use std::time::Duration;

    struct Harness {
        _directory: tempfile::TempDir,
        history: LocalHistory,
        writer: HistoryWriter,
        project: Entity<Project>,
        path: PathBuf,
        second: PathBuf,
    }

    /// Unit tests do not load the keymaps the app ships with.
    fn load_default_keymap(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let bindings =
                settings::KeymapFile::load_asset_cached(settings::DEFAULT_KEYMAP_PATH, cx).unwrap();
            cx.bind_keys(bindings);
        });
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
        let second = root.join("second.rs");
        std::fs::write(&second, "second now\n").unwrap();
        let (project, history, writer) =
            Project::test_with_local_history(&root, directory.path().join("history"), cx).await;
        writer.flush_all().await.unwrap();
        Harness {
            _directory: directory,
            history,
            writer,
            project,
            path,
            second,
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
        settle_while(cx, |cx| cx.update(|_, cx| view.read(cx).busy)).await;
    }

    /// Runs queued work, then waits for real file I/O on other threads until `waiting`
    /// no longer holds.
    async fn settle_while(
        cx: &mut VisualTestContext,
        waiting: impl Fn(&mut VisualTestContext) -> bool,
    ) {
        for _ in 0..200 {
            cx.executor().run_until_parked();
            if !waiting(cx) {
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

    fn retention_text(view: &Entity<HistoryView>, cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| view.read(cx).retention_input.read(cx).text(cx))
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
        let restored_time = time_label(read_view(&view, cx, |view| {
            view.preview
                .as_ref()
                .unwrap()
                .entry
                .revision
                .timestamp_nanos
        }));
        in_view(&view, cx, |view, window, cx| view.restore(None, window, cx));
        cx.executor().run_until_parked();
        assert_eq!(
            cx.pending_prompt().map(|(title, _)| title),
            Some(format!("Restore main.rs to {restored_time}?"))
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

    #[gpui::test]
    async fn test_local_history_folder_recovery_keeps_a_path_it_cannot_prepare(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        let root = harness.path.parent().unwrap().to_path_buf();
        // The history holds a file where a directory sits now.
        let odd = root.join("odd.rs");
        std::fs::create_dir(&odd).unwrap();
        harness
            .history
            .record(&harness.path, b"before\n", now_nanos())
            .unwrap();
        harness
            .history
            .record(&odd, b"odd before\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, root.clone(), false, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| view.restore_scope(window, cx));
        settle_while(cx, |cx| !cx.has_pending_prompt()).await;
        let (title, detail) = cx.pending_prompt().unwrap();
        assert!(
            title.starts_with(&format!("Restore {} to ", root.display())),
            "{title}"
        );
        assert!(title.ends_with('?'), "{title}");
        assert!(
            detail.starts_with("Up to 3 files will be restored."),
            "{detail}"
        );
        cx.simulate_prompt_answer("Restore contents only");
        settle(&view, cx).await;
        harness.writer.flush_all().await.unwrap();
        assert!(odd.is_dir());
        assert_eq!(std::fs::read_to_string(&harness.path).unwrap(), "before\n");
        let status = read_view(&view, cx, |view| view.status.clone());
        assert!(
            status.contains("; 1 file could not be prepared and was kept: ")
                && status.contains("odd.rs"),
            "{status}"
        );
    }

    #[gpui::test]
    async fn test_local_history_folder_recovery_restores_every_file(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        let root = harness.path.parent().unwrap().to_path_buf();
        harness
            .history
            .record(&harness.path, b"before\n", now_nanos())
            .unwrap();
        harness
            .history
            .record(&harness.second, b"second before\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, root.clone(), false, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| view.restore_scope(window, cx));
        settle_while(cx, |cx| !cx.has_pending_prompt()).await;
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Preparing restore…"
        );
        cx.simulate_prompt_answer("Restore contents only");
        settle(&view, cx).await;
        harness.writer.flush_all().await.unwrap();
        assert_eq!(std::fs::read_to_string(&harness.path).unwrap(), "before\n");
        assert_eq!(
            std::fs::read_to_string(&harness.second).unwrap(),
            "second before\n"
        );
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Restored 2 files"
        );
        // The state before the restore stays reachable under its own label.
        let labels = harness.history.labels(&root).unwrap();
        assert!(
            labels
                .iter()
                .any(|label| label.name == "Before Local History recovery")
        );
        assert!(recorded(&harness.history, &harness.second).contains(&"second now\n".to_owned()));
    }

    #[gpui::test]
    async fn test_local_history_folder_recovery_can_be_canceled(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        let root = harness.path.parent().unwrap().to_path_buf();
        harness
            .history
            .record(&harness.path, b"before\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, root, false, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| view.restore_scope(window, cx));
        settle_while(cx, |cx| !cx.has_pending_prompt()).await;
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        settle(&view, cx).await;
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Restore canceled"
        );
        assert_eq!(std::fs::read_to_string(&harness.path).unwrap(), "current\n");
    }

    #[test]
    fn test_recovery_prompt_offers_the_safe_answer_first() {
        let prompt = recovery_prompt(
            Path::new("/project"),
            "Today at 2:22 PM",
            3,
            &[PathBuf::from("/project/new.rs")],
            1,
            &["/project/odd: not a regular file".to_owned()],
        );
        assert_eq!(prompt.title, "Restore /project to Today at 2:22 PM?");
        assert_eq!(
            prompt.buttons,
            [
                "Restore contents only",
                "Restore and move 1 newer file to Trash",
                "Cancel"
            ]
        );
        assert_eq!(
            prompt.detail,
            "Up to 3 files will be restored. Each restored file is saved as a revision first. \
             1 path has no recorded history at that point and will be kept.\n\n\
             These files did not exist at that point:\n/project/new.rs\n\n\
             These cannot be prepared and will be kept:\n/project/odd: not a regular file"
        );

        let prompt = recovery_prompt(Path::new("/project"), "Today at 2:22 PM", 3, &[], 0, &[]);
        assert_eq!(prompt.buttons, ["Restore contents only", "Cancel"]);
        assert_eq!(
            prompt.detail,
            "Up to 3 files will be restored. Each restored file is saved as a revision first."
        );

        // With nothing to restore the safe answer is to leave everything as it is.
        let prompt = recovery_prompt(
            Path::new("/project"),
            "Today at 2:22 PM",
            0,
            &[PathBuf::from("/project/new.rs")],
            0,
            &[],
        );
        assert_eq!(prompt.buttons, ["Cancel", "Move 1 newer file to Trash"]);
        assert_eq!(
            prompt.detail,
            "No file contents change.\n\nThese files did not exist at that point:\n/project/new.rs"
        );
    }

    #[test]
    fn test_recovery_status_counts_what_was_kept() {
        let status = |restored, trashed, unknown, kept: &[&str]| {
            recovery_status(&RecoveryOutcome {
                restored,
                trashed,
                unknown,
                kept: kept.iter().map(|kept| (*kept).to_owned()).collect(),
            })
        };
        assert_eq!(status(2, 0, 0, &[]), "Restored 2 files");
        assert_eq!(
            status(1, 1, 0, &[]),
            "Restored 1 file, moved 1 newer file to Trash"
        );
        assert_eq!(
            status(0, 0, 3, &[]),
            "Nothing to restore; kept 3 paths with no recorded history"
        );
        assert_eq!(
            status(1, 0, 0, &["/project/second.rs: not a regular file"]),
            "Restored 1 file; 1 file could not be prepared and was kept: \
             /project/second.rs: not a regular file"
        );
    }

    #[test]
    fn test_local_history_time_label_is_local_and_short() {
        let now = now_nanos();
        assert!(time_label(now).starts_with("Today at "));
        assert!(time_label(now - 86_400 * 10u128.pow(9)).starts_with("Yesterday at "));
        assert!(!time_label(now).contains("+00:00"));
        assert_eq!(time_label(u128::MAX), u128::MAX.to_string());
    }

    #[test]
    fn test_local_history_row_shows_the_path_relative_to_the_scope() {
        let store = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(store.path().to_owned());
        let path = PathBuf::from(if cfg!(windows) {
            "C:\\src\\a\\mod.rs"
        } else {
            "/src/a/mod.rs"
        });
        history.record(&path, b"mod;\n", now_nanos()).unwrap();
        let revision = history.revisions(&path).unwrap().remove(0);
        let row = revision_label(&revision, Some(std::ffi::OsStr::new("a/mod.rs")));
        assert!(row.ends_with(" · a/mod.rs"), "{row}");
        let row = revision_label(&revision, None);
        assert!(!row.contains(" · "), "{row}");

        history.record_deleted(&path, now_nanos()).unwrap();
        let revision = history.revisions(&path).unwrap().pop().unwrap();
        assert!(revision.is_deleted());
        // The marker comes first, so a narrow list still shows it.
        let row = revision_label(&revision, Some(std::ffi::OsStr::new("a/mod.rs")));
        assert!(
            row.starts_with("(deleted) ") && row.ends_with(" · a/mod.rs"),
            "{row}"
        );
    }

    #[gpui::test]
    async fn test_local_history_selection_moves_while_a_preview_loads(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        harness
            .history
            .record(&harness.path, b"one\n", now_nanos())
            .unwrap();
        harness
            .history
            .record(&harness.path, b"two\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| {
            view.select(1, window, cx);
            view.select(2, window, cx);
        });
        settle(&view, cx).await;
        read_view(&view, cx, |view| {
            assert_eq!(view.selected, Some(2));
            assert_eq!(view.preview.as_ref().unwrap().historical, "current\n");
        });
    }

    #[gpui::test]
    async fn test_local_history_keyboard_moves_the_selection_and_closes(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        load_default_keymap(cx);
        harness
            .history
            .record(&harness.path, b"one\n", now_nanos())
            .unwrap();
        harness
            .history
            .record(&harness.path, b"two\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        let selected = |cx: &mut VisualTestContext| read_view(&view, cx, |view| view.selected);
        assert_eq!(selected(cx), Some(0));
        cx.simulate_keystrokes("down");
        cx.executor().run_until_parked();
        assert_eq!(selected(cx), Some(1));
        cx.simulate_keystrokes("pagedown");
        cx.executor().run_until_parked();
        assert_eq!(selected(cx), Some(2));
        cx.simulate_keystrokes("pageup");
        cx.executor().run_until_parked();
        assert_eq!(selected(cx), Some(0));
        let weak = view.downgrade();
        cx.simulate_keystrokes("escape");
        cx.executor().run_until_parked();
        drop(view);
        assert!(weak.upgrade().is_none());
    }

    #[gpui::test]
    async fn test_local_history_keyboard_reaches_a_label(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        load_default_keymap(cx);
        harness
            .history
            .record(&harness.path, b"two\n", now_nanos())
            .unwrap();
        let label = harness
            .history
            .put_label_at(&harness.path, "before refactor", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        assert_eq!(read_view(&view, cx, |view| view.rows.len()), 3);
        cx.simulate_keystrokes("up");
        cx.executor().run_until_parked();
        read_view(&view, cx, |view| {
            assert_eq!(view.selected_label, Some(label.timestamp_nanos));
            assert_eq!(view.selected_timestamp(), Some(label.timestamp_nanos));
            assert!(view.preview.is_none());
        });
        cx.simulate_keystrokes("down");
        cx.executor().run_until_parked();
        read_view(&view, cx, |view| {
            assert_eq!(view.selected_label, None);
            assert_eq!(view.selected, Some(0));
        });
    }

    #[gpui::test]
    async fn test_local_history_enter_runs_the_focused_field(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        load_default_keymap(cx);
        harness
            .history
            .record(&harness.path, b"two\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;

        in_view(&view, cx, |view, window, cx| {
            view.search_input
                .update(cx, |editor, cx| editor.set_text("two", window, cx));
            window.focus(&view.search_input.read(cx).focus_handle(cx), cx);
        });
        cx.simulate_keystrokes("enter");
        settle(&view, cx).await;
        read_view(&view, cx, |view| {
            assert_eq!(view.entries.len(), 1);
            assert_eq!(view.preview.as_ref().unwrap().historical, "two\n");
        });

        in_view(&view, cx, |view, window, cx| {
            view.label_input.update(cx, |editor, cx| {
                editor.set_text("before refactor", window, cx)
            });
            window.focus(&view.label_input.read(cx).focus_handle(cx), cx);
        });
        cx.simulate_keystrokes("enter");
        settle(&view, cx).await;
        let labels = harness.history.labels(&harness.path).unwrap();
        assert!(labels.iter().any(|label| label.name == "before refactor"));

        in_view(&view, cx, |view, window, cx| {
            window.focus(&view.focus_handle(cx), cx)
        });
        cx.simulate_keystrokes("enter");
        cx.executor().run_until_parked();
        assert!(cx.has_pending_prompt());
    }

    #[test]
    fn test_local_history_empty_state_text() {
        assert_eq!(empty_state_text(true, ""), "No history for this file yet");
        assert_eq!(empty_state_text(false, ""), "No history recorded yet");
        assert_eq!(
            empty_state_text(true, "fn main"),
            "No revision contains “fn main”"
        );
    }

    #[gpui::test]
    async fn test_local_history_reports_an_empty_history(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        let fresh = harness.path.parent().unwrap().join("fresh.rs");
        let (view, cx) = open_view(&harness, fresh, true, cx);
        settle(&view, cx).await;
        read_view(&view, cx, |view| {
            assert!(view.entries.is_empty());
            assert_eq!(view.status, "No history for this file yet");
        });
    }

    #[gpui::test]
    async fn test_local_history_reports_a_file_above_the_size_cap(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        assert!(!read_view(&view, cx, |view| view.above_cap));
        let large = harness.path.parent().unwrap().join("large.log");
        std::fs::write(&large, vec![b'x'; MAX_RECORDED_FILE_BYTES as usize + 1]).unwrap();
        let (view, cx) = open_view(&harness, large, true, cx);
        settle(&view, cx).await;
        assert!(read_view(&view, cx, |view| view.above_cap));
    }

    #[gpui::test]
    async fn test_local_history_refresh_keeps_the_selection_and_the_retention_text(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        harness
            .history
            .record(&harness.path, b"two\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        assert_eq!(retention_text(&view, cx), "30");
        in_view(&view, cx, |view, window, cx| {
            view.retention_input
                .update(cx, |editor, cx| editor.set_text("77", window, cx));
            view.select(1, window, cx);
        });
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| view.refresh(window, cx));
        settle(&view, cx).await;
        assert_eq!(retention_text(&view, cx), "77");
        read_view(&view, cx, |view| {
            assert_eq!(view.selected, Some(1));
            assert!(
                view.status.ends_with(&harness.path.display().to_string()),
                "{}",
                view.status
            );
        });
    }

    #[gpui::test]
    async fn test_local_history_retention_change_asks_before_it_deletes(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| {
            view.retention_input
                .update(cx, |editor, cx| editor.set_text("7", window, cx));
            view.configure_retention(window, cx);
        });
        settle_while(cx, |cx| !cx.has_pending_prompt()).await;
        let (title, detail) = cx.pending_prompt().unwrap();
        assert_eq!(
            title,
            "Change Local History retention for all local projects?"
        );
        assert!(
            detail.starts_with("Keep 7 days? No revision or label is older than "),
            "{detail}"
        );
        assert_eq!(harness.history.retention_days().unwrap(), Some(30));

        cx.simulate_prompt_answer("Cancel");
        settle(&view, cx).await;
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Retention change canceled"
        );
        assert_eq!(harness.history.retention_days().unwrap(), Some(30));

        in_view(&view, cx, |view, window, cx| {
            view.configure_retention(window, cx);
        });
        settle_while(cx, |cx| !cx.has_pending_prompt()).await;
        cx.simulate_prompt_answer("Apply");
        settle(&view, cx).await;
        assert_eq!(harness.history.retention_days().unwrap(), Some(7));
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Retention set to 7 days; 0 expired revisions and labels removed"
        );

        in_view(&view, cx, |view, window, cx| {
            view.retention_input
                .update(cx, |editor, cx| editor.set_text("not a number", window, cx));
            view.configure_retention(window, cx);
        });
        cx.executor().run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Enter a number of days, or leave empty to keep every revision"
        );
    }

    #[gpui::test]
    async fn test_local_history_restores_a_file_that_has_a_byte_order_mark(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        let mark = [0xef, 0xbb, 0xbf];
        std::fs::write(&harness.path, [mark.as_slice(), b"current\n"].concat()).unwrap();
        // What a worktree scan records: the bytes of the file, mark included.
        let mut scanned = mark.to_vec();
        scanned.extend_from_slice(b"before\n");
        harness
            .history
            .record(&harness.path, &scanned, now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        read_view(&view, cx, |view| {
            let preview = view.preview.as_ref().unwrap();
            assert_eq!(preview.historical, "before\n");
            assert_eq!(preview.current, "current\n");
        });
        in_view(&view, cx, |view, window, cx| view.restore(None, window, cx));
        cx.executor().run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Restore");
        settle(&view, cx).await;
        harness.writer.flush_all().await.unwrap();
        assert_eq!(
            std::fs::read(&harness.path).unwrap(),
            [mark.as_slice(), b"before\n"].concat()
        );
        assert!(
            recorded(&harness.history, &harness.path)
                .iter()
                .all(|text| !text.contains('\u{feff}'))
        );
    }

    #[gpui::test]
    async fn test_local_history_restores_a_deleted_revision_like_any_other_when_the_file_is_back(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        harness
            .history
            .record_deleted(&harness.path, now_nanos())
            .unwrap();
        std::fs::write(&harness.path, "back\n").unwrap();
        harness
            .history
            .record(&harness.path, b"back\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| view.select(1, window, cx));
        settle(&view, cx).await;
        assert!(!read_view(&view, cx, |view| view.restores_deleted()));
        in_view(&view, cx, |view, window, cx| view.restore(None, window, cx));
        cx.executor().run_until_parked();
        let (title, detail) = cx.pending_prompt().unwrap();
        assert!(title.starts_with("Restore main.rs to "), "{title}");
        assert!(
            detail.starts_with("The current contents are saved as a revision first"),
            "{detail}"
        );
    }

    #[gpui::test]
    async fn test_local_history_label_in_a_file_window_never_offers_to_trash_the_file(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        let path = harness.path.parent().unwrap().join("labelled.rs");
        let label = harness
            .history
            .put_label_at(&path, "start", now_nanos())
            .unwrap();
        harness.history.record_deleted(&path, now_nanos()).unwrap();
        std::fs::write(&path, "new\n").unwrap();
        harness
            .history
            .record_created(&path, b"new\n", now_nanos())
            .unwrap();
        let (view, cx) = open_view(&harness, path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| {
            view.select_label(label.timestamp_nanos, window, cx);
            view.confirm(window, cx);
        });
        settle(&view, cx).await;
        assert!(!cx.has_pending_prompt());
        assert_eq!(
            read_view(&view, cx, |view| view.status.clone()),
            "Nothing to restore"
        );
    }

    #[gpui::test]
    async fn test_local_history_search_skips_a_revision_that_cannot_be_read(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(cx).await;
        harness
            .history
            .record(&harness.path, b"needle\n", now_nanos())
            .unwrap();
        let damaged = harness.history.revisions(&harness.path).unwrap()[0]
            .path()
            .to_path_buf();
        std::fs::write(&damaged, b"damaged").unwrap();
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        in_view(&view, cx, |view, window, cx| {
            view.search_input
                .update(cx, |editor, cx| editor.set_text("needle", window, cx));
            view.refresh(window, cx);
        });
        settle(&view, cx).await;
        read_view(&view, cx, |view| {
            assert_eq!(view.entries.len(), 1);
            assert_eq!(view.status, "Found in 1 revision");
        });
    }

    #[gpui::test]
    async fn test_local_history_escape_waits_until_nothing_is_running(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        load_default_keymap(cx);
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        let weak = view.downgrade();
        in_view(&view, cx, |view, _, _| view.busy = true);
        cx.simulate_keystrokes("escape");
        cx.executor().run_until_parked();
        drop(view);
        assert!(weak.upgrade().is_some());
    }

    #[gpui::test]
    async fn test_local_history_tab_moves_the_focus_not_the_selection(cx: &mut TestAppContext) {
        let harness = harness(cx).await;
        load_default_keymap(cx);
        let (view, cx) = open_view(&harness, harness.path.clone(), true, cx);
        settle(&view, cx).await;
        let root_focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| view.read(cx).focus_handle.is_focused(window))
        };
        let focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let view = view.read(cx);
                [
                    view.focus_handle.is_focused(window),
                    view.search_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window),
                    view.label_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window),
                    view.retention_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window),
                ]
            })
        };
        let press = |keys: &'static str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(keys);
            cx.executor().run_until_parked();
        };
        // List, search, name, retention, then back to the list.
        for step in 1..4 {
            press("tab", cx);
            assert_eq!(
                focused(cx)[step],
                true,
                "after {step} tabs: {:?}",
                focused(cx)
            );
            assert_eq!(read_view(&view, cx, |view| view.selected), Some(0));
        }
        press("tab", cx);
        assert!(root_focused(cx));
        press("shift-tab", cx);
        assert!(focused(cx)[3]);
        press("shift-tab", cx);
        assert!(focused(cx)[2]);
    }
}
