# Local History Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make PR #1's Local History trustworthy for daily use (bounded capture, no lost deletions, recoverable deleted files, a window that can be driven from the keyboard, destructive paths under test) and merge it into the fork's `main`.

**Architecture:** A single worker thread owns all writes to `crates/project/src/local_history.rs`. It serves foreground commands (edits, labels, moves, deletions, flush replies) before parked disk observations. `BufferStore` feeds it from buffer events and worktree scans; `HistoryView` receives its store root and writer from the caller, so tests run against a temporary directory.

**Tech Stack:** Rust, GPUI (`TestAppContext`, `VisualTestContext`), `tempfile`, `zstd`, `sha2`, `time` + `time_format` crates.

**Spec:** `docs/superpowers/specs/2026-12-19-local-history-hardening-design.md`

## Global Constraints

- Work in `/Users/max/projects/zed-pr-check` on branch `feature/local-history-tdd`. Every cargo command starts with `export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`.
- This machine has no full Xcode: add `-p gpui_platform --features gpui_platform/runtime_shaders` to every `cargo test` and pass the same feature to `./script/clippy`.
- Repo rules (`AGENTS.md`): no `unwrap()`/`expect()`/`let _ =` on fallible operations in production code (tests may), full-word names, no comments that restate code, `./script/clippy` instead of `cargo clippy`, GPUI executor timers in tests.
- Commit style of this branch: `type(scope): imperative summary`, e.g. `fix(local-history): keep deletions out of the parked queue`. End every commit message with `Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>`.
- Run `cargo fmt --all` before every commit.
- TDD: red (test fails), green (minimal code), refactor. Never write implementation before the failing test ran.
- Shortcuts used below:
  - **STORAGE-TESTS** = `cargo test --locked -p gpui_platform -p project --features gpui_platform/runtime_shaders --lib local_history::tests`
  - **PROJECT-TESTS** = `cargo test --locked -p gpui_platform -p project --features gpui_platform/runtime_shaders --lib`
  - **VIEW-TESTS** = `cargo test --locked -p gpui_platform -p editor --features gpui_platform/runtime_shaders --lib local_history_view::tests`
- Storage tests live in `mod tests` at the bottom of `crates/project/src/local_history.rs`. Its helpers: `file(name) -> PathBuf` (an absolute fake path) and `contents(&history, &path) -> Vec<Vec<u8>>` (recorded contents in time order).

## File Map

- `crates/project/src/local_history.rs` — store (revisions, labels, moves, retention, recovery plans) and the writer thread. Changed by Tasks 1, 2, 3, 5.
- `crates/project/src/buffer_store.rs` — capture: buffer events and worktree scans. Task 4.
- `crates/project/src/project.rs` — `test_with_local_history` constructor and capture tests. Task 4.
- `crates/language/src/buffer.rs`, `crates/language/src/language.rs` — Local History API removed. Task 4.
- `crates/editor/src/local_history_view.rs` — the window. Tasks 5 to 10.
- `crates/editor/Cargo.toml`, `crates/project/Cargo.toml`, `Cargo.lock` — dependencies. Tasks 4, 8.
- `crates/project/LOCAL_HISTORY.md`, `.github/workflows/local_history_tests.yml`, PR title and body. Task 11.

---

### Task 1: Writer serves edits before disk observations and skips large files

The worker must never let typing wait behind a scan, must never park a deletion, must merge superseded revisions under backlog, and must not capture files above 1 MiB.

**Files:**
- Modify: `crates/project/src/local_history.rs` (everything from `struct PendingRevision` to the end of `impl HistoryWriter`; tests at the end of the file)

**Interfaces:**
- Produces: `pub const MAX_RECORDED_FILE_BYTES: u64`; `pub struct HistoryWriter` (now public) with `pub fn shared()`, `pub fn new(history: LocalHistory) -> io::Result<Self>`, `pub async fn flush(&self) -> io::Result<()>`, `pub async fn label(&self, scope: PathBuf, name: String) -> io::Result<HistoryLabel>`, `pub(crate) fn record(&self, path: PathBuf, snapshot: text::BufferSnapshot)`, `pub(crate) fn record_disk(&self, path: PathBuf)`, `pub(crate) fn record_disk_creation(&self, path: PathBuf)`, `pub(crate) fn record_disk_deletion(&self, path: PathBuf)`, `pub(crate) fn record_move(&self, from: PathBuf, to: PathBuf)`, `#[cfg(any(test, feature = "test-support"))] pub async fn flush_all(&self) -> io::Result<()>`.
- Removes: `record_disk(path, deleted: bool)` (the two-argument form).

- [x] **Step 1: Add two test helpers to `mod tests`**

```rust
    fn snapshot(text: &str) -> text::BufferSnapshot {
        text::Buffer::new(
            text::ReplicaId::LOCAL,
            text::BufferId::new(1).unwrap(),
            text,
        )
        .into_snapshot()
    }

    fn temporary_writer() -> (tempfile::TempDir, HistoryWriter, LocalHistory) {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let writer = HistoryWriter::new(history.clone()).unwrap();
        (directory, writer, history)
    }
```

- [x] **Step 2: Write the failing tests**

```rust
    #[test]
    fn foreground_commands_run_before_parked_observations() {
        let mut foreground = VecDeque::from([
            HistoryCommand::Record(PendingRevision {
                path: file("typed"),
                snapshot: snapshot("typed"),
                timestamp_nanos: 1,
            }),
            HistoryCommand::Flush(oneshot::channel().0),
        ]);
        let mut baseline = Baseline::default();
        baseline.park(DiskObservation {
            path: file("observed"),
            timestamp_nanos: 2,
            created: false,
        });
        assert!(matches!(
            next_command(&mut foreground, &mut baseline),
            Some(HistoryCommand::Record(_))
        ));
        assert!(matches!(
            next_command(&mut foreground, &mut baseline),
            Some(HistoryCommand::Flush(_))
        ));
        assert!(matches!(
            next_command(&mut foreground, &mut baseline),
            Some(HistoryCommand::Disk(_))
        ));
        assert!(next_command(&mut foreground, &mut baseline).is_none());
    }

    #[test]
    fn drain_waits_for_parked_observations() {
        let mut foreground =
            VecDeque::from([HistoryCommand::Drain(oneshot::channel().0)]);
        let mut baseline = Baseline::default();
        baseline.park(DiskObservation {
            path: file("observed"),
            timestamp_nanos: 2,
            created: false,
        });
        assert!(matches!(
            next_command(&mut foreground, &mut baseline),
            Some(HistoryCommand::Disk(_))
        ));
        assert!(matches!(
            next_command(&mut foreground, &mut baseline),
            Some(HistoryCommand::Drain(_))
        ));
    }

    #[test]
    fn parked_observations_of_one_path_are_kept_once() {
        let mut baseline = Baseline::default();
        for created in [false, true] {
            baseline.park(DiskObservation {
                path: file("observed"),
                timestamp_nanos: 1,
                created,
            });
        }
        assert!(baseline.pop().unwrap().created);
        assert!(baseline.is_empty());
    }

    #[test]
    fn superseded_revisions_are_dropped_up_to_the_next_barrier() {
        let revision = |path: &str, text: &str| {
            HistoryCommand::Record(PendingRevision {
                path: file(path),
                snapshot: snapshot(text),
                timestamp_nanos: 1,
            })
        };
        let mut queued = VecDeque::from([
            revision("a", "older"),
            revision("b", "other file"),
            revision("a", "newer"),
        ]);
        assert!(superseded(
            &PendingRevision {
                path: file("a"),
                snapshot: snapshot("oldest"),
                timestamp_nanos: 1,
            },
            &queued
        ));
        queued.push_front(HistoryCommand::Flush(oneshot::channel().0));
        assert!(!superseded(
            &PendingRevision {
                path: file("a"),
                snapshot: snapshot("oldest"),
                timestamp_nanos: 1,
            },
            &queued
        ));
    }

    #[test]
    fn writer_keeps_only_the_newest_queued_revision_of_a_file() {
        let (_directory, writer, history) = temporary_writer();
        let path = file("typed");
        // The worker cannot finish the first revision while the lock is held.
        let lock = history.lock().unwrap();
        for text in 0..50 {
            writer.record(path.clone(), snapshot(&text.to_string()));
        }
        drop(lock);
        futures::executor::block_on(writer.flush()).unwrap();
        let recorded = contents(&history, &path);
        assert!(recorded.len() <= 2, "{recorded:?}");
        assert_eq!(recorded.last().unwrap(), b"49");
    }

    #[test]
    fn writer_records_a_deletion_before_parked_observations() {
        // Observed files must live outside the store: the writer ignores its own root.
        let (_store, writer, history) = temporary_writer();
        let directory = tempfile::tempdir().unwrap();
        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"victim").unwrap();
        writer.record_disk(victim.clone());
        futures::executor::block_on(writer.flush_all()).unwrap();
        std::fs::remove_file(&victim).unwrap();
        // Enough parked observations to keep the worker busy after the reply.
        for index in 0..500 {
            let observed = directory.path().join(format!("observed-{index}"));
            std::fs::write(&observed, b"observed").unwrap();
            writer.record_disk(observed);
        }
        writer.record_disk_deletion(victim.clone());
        futures::executor::block_on(writer.flush()).unwrap();
        assert!(history
            .revisions(&victim)
            .unwrap()
            .last()
            .unwrap()
            .is_deleted());
        futures::executor::block_on(writer.flush_all()).unwrap();
    }

    #[test]
    fn writer_skips_editor_revisions_above_the_size_cap() {
        let (_directory, writer, history) = temporary_writer();
        let path = file("large");
        let large = "a".repeat(MAX_RECORDED_FILE_BYTES as usize + 1);
        writer.record(path.clone(), snapshot(&large));
        writer.record(path.clone(), snapshot("small"));
        futures::executor::block_on(writer.flush()).unwrap();
        assert_eq!(contents(&history, &path), vec![b"small".to_vec()]);
    }

    #[test]
    fn writer_skips_disk_observations_above_the_size_cap() {
        let (directory, writer, history) = temporary_writer();
        let path = directory.path().join("large");
        let large = vec![b'a'; MAX_RECORDED_FILE_BYTES as usize + 1];
        std::fs::write(&path, large).unwrap();
        writer.record_disk(path.clone());
        futures::executor::block_on(writer.flush_all()).unwrap();
        assert!(history.revisions(&path).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_cannot_be_recorded_does_not_break_labels() {
        use std::os::unix::ffi::OsStrExt;
        let (_directory, writer, history) = temporary_writer();
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(
            b"/project/latin-\xff",
        ));
        writer.record_disk_creation(odd);
        let label = futures::executor::block_on(writer.label(file("project"), "before refactor".into()))
            .unwrap();
        assert_eq!(label.name, "before refactor");
        assert_eq!(history.labels(&file("project")).unwrap().len(), 1);
    }
```

- [x] **Step 3: Run the tests to verify they fail**

Run: `STORAGE-TESTS`
Expected: compile errors (`HistoryCommand::Drain`, `Baseline`, `DiskObservation`, `next_command`, `superseded`, `MAX_RECORDED_FILE_BYTES`, `record_disk_deletion` do not exist).

- [x] **Step 4: Replace the writer**

In `mod tests`, extend the imports with `use std::collections::VecDeque;` after `use super::*;`. At the top of the file extend `collections::BTreeMap` to `collections::{BTreeMap, HashSet, VecDeque}` and add `#[derive(Clone)]` to `pub struct LocalHistory`, because the tests and the view clone it.

Replace everything from `struct PendingRevision` down to the end of `impl HistoryWriter` with:

```rust
/// Largest file that is captured automatically. Checkpoints taken before a
/// recovery are never skipped.
pub const MAX_RECORDED_FILE_BYTES: u64 = 1024 * 1024;

struct PendingRevision {
    path: PathBuf,
    snapshot: text::BufferSnapshot,
    timestamp_nanos: u128,
}

/// A file's contents as a worktree scan saw them on disk.
struct DiskObservation {
    path: PathBuf,
    timestamp_nanos: u128,
    created: bool,
}

enum HistoryCommand {
    Record(PendingRevision),
    Disk(DiskObservation),
    Deleted(PathBuf, u128),
    Label(PathBuf, String, oneshot::Sender<io::Result<HistoryLabel>>),
    Move(PathBuf, PathBuf),
    Flush(oneshot::Sender<io::Result<()>>),
    /// Test support: replies once the parked observations are written too.
    #[cfg(any(test, feature = "test-support"))]
    Drain(oneshot::Sender<io::Result<()>>),
}

impl HistoryCommand {
    /// Its caller must see everything queued before it.
    fn is_barrier(&self) -> bool {
        match self {
            Self::Flush(_) | Self::Label(..) => true,
            #[cfg(any(test, feature = "test-support"))]
            Self::Drain(_) => true,
            _ => false,
        }
    }

    fn waits_for_baseline(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if matches!(self, Self::Drain(_)) {
            return true;
        }
        false
    }
}

/// Disk observations wait here while a foreground command is pending.
#[derive(Default)]
struct Baseline {
    parked: HashSet<PathBuf>,
    queue: VecDeque<DiskObservation>,
}

impl Baseline {
    fn park(&mut self, observation: DiskObservation) {
        if self.parked.insert(observation.path.clone()) {
            self.queue.push_back(observation);
        } else if let Some(waiting) = self
            .queue
            .iter_mut()
            .find(|waiting| waiting.path == observation.path)
        {
            *waiting = observation;
        }
    }

    fn pop(&mut self) -> Option<DiskObservation> {
        let observation = self.queue.pop_front()?;
        self.parked.remove(&observation.path);
        Some(observation)
    }

    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

fn superseded(revision: &PendingRevision, queued: &VecDeque<HistoryCommand>) -> bool {
    queued
        .iter()
        .take_while(|command| !command.is_barrier())
        .any(|command| {
            matches!(command, HistoryCommand::Record(other) if other.path == revision.path)
        })
}

/// Foreground commands never wait for parked observations. A revision that
/// arrived while the worker was busy is dropped when a newer revision of the
/// same file arrived after it, so a slow disk cannot turn typing into a backlog.
fn next_command(
    foreground: &mut VecDeque<HistoryCommand>,
    baseline: &mut Baseline,
) -> Option<HistoryCommand> {
    loop {
        match foreground.front() {
            Some(command) if command.waits_for_baseline() && !baseline.is_empty() => {
                return baseline.pop().map(HistoryCommand::Disk);
            }
            Some(_) => {
                let command = foreground.pop_front()?;
                if matches!(&command, HistoryCommand::Record(revision) if superseded(revision, foreground)) {
                    continue;
                }
                return Some(command);
            }
            None => return baseline.pop().map(HistoryCommand::Disk),
        }
    }
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// Err only when the store itself failed. A file that cannot be observed is skipped.
fn observe_disk(history: &LocalHistory, observation: &DiskObservation) -> io::Result<()> {
    let DiskObservation {
        path,
        timestamp_nanos,
        created,
    } = observation;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            log::warn!("Local History skipped {}: {error}", path.display());
            return Ok(());
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_RECORDED_FILE_BYTES {
        return Ok(());
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            log::warn!("Local History skipped {}: {error}", path.display());
            return Ok(());
        }
    };
    if *created {
        history.record_created(path, &bytes, *timestamp_nanos)
    } else {
        history.record(path, &bytes, *timestamp_nanos)
    }
}

/// The caller may have stopped waiting; that is not an error.
fn reply<T>(done: oneshot::Sender<io::Result<T>>, result: io::Result<T>) {
    if done.send(result).is_err() {
        log::debug!("Local History reply was not collected");
    }
}

fn serve(
    history: &LocalHistory,
    command: HistoryCommand,
    failure: &mut Option<io::Error>,
    last_prune: &mut Option<std::time::Instant>,
) {
    if last_prune.is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(86_400)) {
        if let Err(error) = history.prune_expired() {
            log::error!("Local history retention failed: {error}");
        }
        *last_prune = Some(std::time::Instant::now());
    }
    run_command(history, command, failure);
}

/// A failure caused by one path leaves the store usable; only a store failure is remembered.
fn report_path_failure(error: io::Error, path: &Path, failure: &mut Option<io::Error>) {
    if error.kind() == io::ErrorKind::InvalidInput {
        log::warn!("Local History skipped {}: {error}", path.display());
    } else {
        log::error!("Failed to record local history for {}: {error}", path.display());
        failure = Some(error);
    }
}

fn run_command(history: &LocalHistory, command: HistoryCommand, failure: &mut Option<io::Error>) {
    match command {
        HistoryCommand::Record(revision) => {
            // The snapshot knows its byte length, so large files are rejected
            // before their text is materialized.
            if revision.snapshot.len() as u64 > MAX_RECORDED_FILE_BYTES {
                log::info!(
                    "Local History does not track files larger than {MAX_RECORDED_FILE_BYTES} bytes: {}",
                    revision.path.display()
                );
                return;
            }
            let contents = revision.snapshot.text_with_line_endings();
            if let Err(error) = history.record(
                &revision.path,
                contents.as_bytes(),
                revision.timestamp_nanos,
            ) {
                log::error!("Failed to record local history: {error}");
                failure = Some(error);
            }
        }
        HistoryCommand::Disk(observation) => {
            if let Err(error) = observe_disk(history, &observation) {
                report_path_failure(error, &observation.path, failure);
            }
        }
        HistoryCommand::Deleted(path, timestamp) => {
            // A removed entry can also be a rename or a scan artifact.
            if !path.exists()
                && let Err(error) = history.record_deleted(&path, timestamp)
            {
                report_path_failure(error, &path, failure);
            }
        }
        HistoryCommand::Move(from, to) => {
            if let Err(error) = history.record_move_at(&from, &to, now_nanos()) {
                report_path_failure(error, &from, failure);
            }
        }
        HistoryCommand::Label(scope, name, done) => {
            let result = match &failure {
                Some(error) => Err(io::Error::other(format!(
                    "earlier history write failed: {error}"
                ))),
                None => history.put_label_at(&scope, &name, now_nanos()),
            };
            reply(done, result);
        }
        HistoryCommand::Flush(done) => {
            reply(done, failure.take().map_or(Ok(()), Err));
        }
        #[cfg(any(test, feature = "test-support"))]
        HistoryCommand::Drain(done) => {
            reply(done, failure.take().map_or(Ok(()), Err));
        }
    }
}

/// One writer per local buffer store. Disk I/O and text materialization
/// happen on the worker, never on the editor's UI thread.
#[derive(Clone)]
pub struct HistoryWriter {
    sender: mpsc::Sender<HistoryCommand>,
}

impl HistoryWriter {
    pub fn shared() -> io::Result<Self> {
        static WRITER: OnceLock<HistoryWriter> = OnceLock::new();
        if let Some(writer) = WRITER.get() {
            return Ok(writer.clone());
        }
        let writer = Self::new(LocalHistory::default_location())?;
        // Another thread may have won the race. Either handle drives the same queue.
        Ok(WRITER.get_or_init(|| writer).clone())
    }

    pub fn new(history: LocalHistory) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<HistoryCommand>();
        std::thread::Builder::new()
            .name("local-history".into())
            .spawn(move || {
                let mut failure = None;
                let mut last_prune = None::<std::time::Instant>;
                let mut foreground = VecDeque::new();
                let mut baseline = Baseline::default();
                while let Ok(command) = receiver.recv() {
                    // The command that woke the worker is never superseded: a
                    // revision is dropped only when it arrived while the worker was busy.
                    match command {
                        HistoryCommand::Disk(observation) => baseline.park(observation),
                        command => serve(&history, command, &mut failure, &mut last_prune),
                    }
                    for command in receiver.try_iter() {
                        match command {
                            HistoryCommand::Disk(observation) => baseline.park(observation),
                            other => foreground.push_back(other),
                        }
                    }
                    while let Some(command) = next_command(&mut foreground, &mut baseline) {
                        serve(&history, command, &mut failure, &mut last_prune);
                    }
                }
            })?;
        Ok(Self { sender })
    }

    fn send(&self, command: HistoryCommand) {
        if self.sender.send(command).is_err() {
            log::error!("Local history worker has stopped");
        }
    }

    pub(crate) fn record(&self, path: PathBuf, snapshot: text::BufferSnapshot) {
        self.send(HistoryCommand::Record(PendingRevision {
            path,
            snapshot,
            timestamp_nanos: now_nanos(),
        }));
    }

    pub(crate) fn record_disk(&self, path: PathBuf) {
        self.send(HistoryCommand::Disk(DiskObservation {
            path,
            timestamp_nanos: now_nanos(),
            created: false,
        }));
    }

    pub(crate) fn record_disk_creation(&self, path: PathBuf) {
        self.send(HistoryCommand::Disk(DiskObservation {
            path,
            timestamp_nanos: now_nanos(),
            created: true,
        }));
    }

    pub(crate) fn record_disk_deletion(&self, path: PathBuf) {
        self.send(HistoryCommand::Deleted(path, now_nanos()));
    }

    pub(crate) fn record_move(&self, from: PathBuf, to: PathBuf) {
        self.send(HistoryCommand::Move(from, to));
    }

    async fn roundtrip(
        &self,
        make: impl FnOnce(oneshot::Sender<io::Result<()>>) -> HistoryCommand,
    ) -> io::Result<()> {
        let (done, completion) = oneshot::channel();
        self.sender
            .send(make(done))
            .map_err(|_| io::Error::other("local history worker has stopped"))?;
        completion
            .await
            .map_err(|_| io::Error::other("local history worker has stopped"))?
    }

    /// Waits for everything queued before it, except parked disk observations.
    pub async fn flush(&self) -> io::Result<()> {
        self.roundtrip(HistoryCommand::Flush).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn flush_all(&self) -> io::Result<()> {
        self.roundtrip(HistoryCommand::Drain).await
    }

    pub async fn label(&self, scope: PathBuf, name: String) -> io::Result<HistoryLabel> {
        let (done, completion) = oneshot::channel();
        self.sender
            .send(HistoryCommand::Label(scope, name, done))
            .map_err(|_| io::Error::other("local history worker has stopped"))?;
        completion
            .await
            .map_err(|_| io::Error::other("local history worker has stopped"))?
    }
}
```

- [x] **Step 5: Update the two callers of the old two-argument `record_disk`**

In `crates/project/src/buffer_store.rs`, in `local_worktree_entries_changed`: `history.record_disk(absolute, true);` becomes `history.record_disk_deletion(absolute);` and `history.record_disk(absolute, false)` becomes `history.record_disk(absolute)`.

In the test `worker_records_closed_files_and_deletion_in_order`: `writer.record_disk(file.clone(), true);` becomes `writer.record_disk_deletion(file.clone());`, and both `writer.flush()` calls in that test become `writer.flush_all()`, because disk observations are parked now and only `flush_all` waits for them.

- [x] **Step 6: Run the tests**

Run: `STORAGE-TESTS`
Expected: all pass, including the eight new tests. If `writer_records_a_deletion_before_parked_observations` fails with the deletion missing, `Deleted` is being parked: check the `match command` in the worker loop.

- [x] **Step 7: Run the project crate**

Run: `PROJECT-TESTS`
Expected: `test result: ok.` with 0 failed.

- [x] **Step 8: Commit**

```bash
cargo fmt --all
git add crates/project/src/local_history.rs crates/project/src/buffer_store.rs
git commit -m "fix(local-history): serve edits before disk observations and skip large files

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

### Task 2: One bad entry no longer disables the store; duplicates cost no decompression

A corrupt label or move file, a bucket with a broken index, or a creation that repeats the previous content must not break or inflate history.

**Files:**
- Modify: `crates/project/src/local_history.rs` (`impl Revision`, `record_state`, `labels`, `moves_locked`, `timeline_for_scopes`, `prune_before`, tests)

**Interfaces:**
- Produces: `fn Revision::stores(&self, digest: &str, bytes: &[u8]) -> io::Result<bool>` (private); `fn LocalHistory::tracked_sources(&self) -> io::Result<Vec<PathBuf>>` (private); `fn LocalHistory::expired_revisions(&self, source: &Path, cutoff: u128) -> io::Result<Vec<Revision>>` (private); `fn LocalHistory::read_indexed<T: Timestamped>(&self, directory: &str, extension: &str) -> io::Result<Vec<T>>` (private).

- [x] **Step 1: Write the failing tests**

```rust
    #[test]
    fn creation_equal_to_the_previous_revision_is_not_written_twice() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("new.rs");
        history.record(&path, b"let a = 1;\n", 10).unwrap();
        history.record_created(&path, b"let a = 1;\n", 20).unwrap();
        assert_eq!(contents(&history, &path), vec![b"let a = 1;\n".to_vec()]);
    }

    #[test]
    fn corrupt_label_and_move_records_are_skipped() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"A", 1).unwrap();
        history.put_label_at(&file("project"), "kept", 2).unwrap();
        history.record_move_at(&file("old"), &path, 3).unwrap();
        let zero_digest = "0".repeat(64);
        for (folder, extension) in [(".labels", "label"), (".moves", "move")] {
            fs::write(
                history
                    .root
                    .join(folder)
                    .join(format!("{:039}-{zero_digest}.{extension}", 4)),
                b"not json",
            )
            .unwrap();
        }
        assert_eq!(history.labels(&file("project")).unwrap()[0].name, "kept");
        assert_eq!(history.file_timeline(&path).unwrap().len(), 1);
    }
```

Rename the existing test `rejects_tampered_source_index_and_path_traversal` to `skips_a_tampered_source_index_and_rejects_path_traversal` and change its assertions to:

```rust
        assert!(history.timeline(&file("src")).unwrap().is_empty());
        assert_eq!(history.prune_before(2).unwrap(), 0);
        assert!(history.record(&file("src/../outside"), b"bad", 2).is_err());
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `STORAGE-TESTS`
Expected: `creation_equal_to_the_previous_revision_is_not_written_twice` fails (two revisions), `corrupt_label_and_move_records_are_skipped` fails with a checksum error, `skips_a_tampered_source_index_and_rejects_path_traversal` fails with `InvalidData`.

- [x] **Step 3: Compare duplicates by checksum**

Add to `impl Revision`:

```rust
    /// Compares the checksum stored in the file name, so a duplicate costs no decompression.
    fn stores(&self, digest: &str, bytes: &[u8]) -> io::Result<bool> {
        Ok(match &self.checksum {
            Some(checksum) => checksum == digest,
            None => &self.read()? == bytes,
        })
    }
```

In `record_state`, move the two lines that compute `bytes` and `digest` above `if let Some(previous) = revisions.last()` and turn the digest into a string:

```rust
        let bytes = contents.unwrap_or_default();
        let digest = format!("{:x}", Sha256::digest(bytes));
```

Replace the `let duplicate = match contents { ... };` expression with:

```rust
            let duplicate = match contents {
                Some(bytes) => !previous.deleted && previous.stores(&digest, bytes)?,
                None => previous.deleted,
            };
```

Delete the old `let bytes = contents.unwrap_or_default();` and `let digest = Sha256::digest(bytes);` lines further down and use the string digest in the file name: `directory.join(format!("{timestamp:039}-{digest}.{extension}{suffix}"))`.

- [x] **Step 4: Skip corrupt labels and moves**

Replace `labels` and `moves_locked` with:

```rust
    pub fn labels(&self, scope: &Path) -> io::Result<Vec<HistoryLabel>> {
        let _lock = self.lock()?;
        let mut labels = Vec::new();
        for label in self.read_indexed::<HistoryLabel>(".labels", ".label")? {
            if scope.starts_with(&label.scope) || label.scope.starts_with(scope) {
                labels.push(label);
            }
        }
        labels.sort_unstable_by_key(|label| std::cmp::Reverse(label.timestamp_nanos));
        Ok(labels)
    }
```

```rust
    fn moves_locked(&self) -> io::Result<Vec<HistoryMove>> {
        let mut moves = self.read_indexed::<HistoryMove>(".moves", ".move")?;
        moves.sort_unstable_by_key(|movement| std::cmp::Reverse(movement.timestamp_nanos));
        Ok(moves)
    }
```

Add at module level (after the `HistoryMove` definition):

```rust
trait Timestamped: serde::de::DeserializeOwned {
    fn timestamp_nanos(&self) -> u128;
}

impl Timestamped for HistoryLabel {
    fn timestamp_nanos(&self) -> u128 {
        self.timestamp_nanos
    }
}

impl Timestamped for HistoryMove {
    fn timestamp_nanos(&self) -> u128 {
        self.timestamp_nanos
    }
}
```

and to `impl LocalHistory`:

```rust
    /// Reads `<timestamp>-<digest>.<extension>` records. A corrupt or unreadable
    /// record is logged and skipped: it must not hide the valid ones.
    fn read_indexed<T: Timestamped>(
        &self,
        directory: &str,
        extension: &str,
    ) -> io::Result<Vec<T>> {
        let entries = match fs::read_dir(self.root.join(directory)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut records = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(stem) = name
                .to_str()
                .and_then(|name| name.strip_suffix(extension))
            else {
                continue;
            };
            let Some((timestamp, digest)) = stem.split_once('-') else {
                continue;
            };
            let record: io::Result<T> = (|| {
                let bytes = fs::read(entry.path())?;
                if format!("{:x}", Sha256::digest(&bytes)) != digest {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "history record checksum mismatch",
                    ));
                }
                let record = serde_json::from_slice::<T>(&bytes).map_err(io::Error::other)?;
                if timestamp.parse::<u128>().ok() != Some(record.timestamp_nanos()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "history record timestamp mismatch",
                    ));
                }
                Ok(record)
            })();
            match record {
                Ok(record) => records.push(record),
                Err(error) => {
                    log::error!("Local History skipped {}: {error}", entry.path().display());
                }
            }
        }
        Ok(records)
    }
```

- [x] **Step 4b: Recording no longer stops at a corrupt revision**

In `detects_corrupted_snapshot_before_recovery`, replace `assert!(history.record(&path, b"next", 2).is_err());` with:

```rust
        // Capture goes on; the corrupt revision is reported whenever it is read.
        history.record(&path, b"next", 2).unwrap();
        let revisions = history.revisions(&path).unwrap();
        assert!(revisions[0].read().is_err());
        assert_eq!(revisions[1].read().unwrap(), b"next");
```

A duplicate used to be detected by reading the previous snapshot, which also surfaced its corruption. A corrupt revision now fails when it is read, exported or restored, and new revisions keep being recorded.

- [x] **Step 5: Skip buckets with a broken index**

Add to `impl LocalHistory`:

```rust
    /// Every tracked source path. A bucket whose index is missing, unreadable
    /// or inconsistent is logged and skipped: one bad bucket must not hide the rest.
    fn tracked_sources(&self) -> io::Result<Vec<PathBuf>> {
        let mut sources = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let source = match fs::read_to_string(entry.path().join("source-path")) {
                Ok(source) => PathBuf::from(source),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    log::error!("Local History skipped {}: {error}", entry.path().display());
                    continue;
                }
            };
            if !source.is_absolute()
                || source
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                || self.directory_for(&source) != entry.path()
            {
                log::error!(
                    "Local History skipped a bucket with an inconsistent source index: {}",
                    entry.path().display()
                );
                continue;
            }
            sources.push(source);
        }
        Ok(sources)
    }

    /// Revisions older than the cutoff, except the latest one before it, which
    /// stays as the per-file anchor.
    fn expired_revisions(&self, source: &Path, cutoff: u128) -> io::Result<Vec<Revision>> {
        let revisions = self.revisions(source)?;
        let expired = revisions
            .iter()
            .take_while(|revision| revision.timestamp_nanos < cutoff)
            .count();
        Ok(revisions.into_iter().take(expired.saturating_sub(1)).collect())
    }
```

Replace `timeline_for_scopes` with:

```rust
    pub fn timeline_for_scopes(&self, scopes: &[PathBuf]) -> io::Result<Vec<TimelineEntry>> {
        let _lock = self.lock()?;
        let mut timeline = Vec::new();
        for source in self.tracked_sources()? {
            if scopes.iter().any(|scope| source.starts_with(scope)) {
                timeline.extend(self.revisions(&source)?.into_iter().map(|revision| {
                    TimelineEntry {
                        source: source.clone(),
                        revision,
                    }
                }));
            }
        }
        timeline.sort_unstable_by(|a, b| {
            b.revision
                .timestamp_nanos
                .cmp(&a.revision.timestamp_nanos)
                .then_with(|| a.source.cmp(&b.source))
        });
        Ok(timeline)
    }
```

In `prune_before`, replace everything from `let mut removed = 0;` down to (not including) `let directory = self.root.join(".labels");` with:

```rust
        let mut removed = 0;
        for source in self.tracked_sources()? {
            let expired = self.expired_revisions(&source, cutoff)?;
            for revision in &expired {
                fs::remove_file(revision.path())?;
                removed += 1;
            }
            if !expired.is_empty() {
                Self::sync_directory(&self.directory_for(&source))?;
            }
        }
```

The rest of `prune_before` (labels and moves) stays as it is.

- [x] **Step 6: Run the tests**

Run: `STORAGE-TESTS`
Expected: all pass.

- [x] **Step 7: Commit**

```bash
cargo fmt --all
git add crates/project/src/local_history.rs
git commit -m "fix(local-history): skip corrupt records and compare duplicates by checksum

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 2b: Records are synced with a plain `fsync`

Found while timing Task 1: `File::sync_all` on macOS costs about 10 ms per call (`F_FULLFSYNC`), so a revision took about 30 ms and the storage tests 9 seconds instead of 0.3.

**Files:**
- Modify: `crates/project/src/local_history.rs`, `crates/project/Cargo.toml`, `Cargo.lock`

- [x] **Step 1: Add the dependency**

In `crates/project/Cargo.toml`, before `[dev-dependencies]`:

```toml
[target.'cfg(unix)'.dependencies]
rustix = { workspace = true }
```

- [x] **Step 2: Sync through one helper**

In `impl LocalHistory`, above `sync_directory`:

```rust
    /// A plain `fsync`: the data reaches the drive, so it survives a crash or a
    /// restart. `File::sync_all` would also flush the drive's cache through
    /// `F_FULLFSYNC` on macOS, which costs about ten milliseconds per call.
    #[cfg(unix)]
    fn sync(file: &fs::File) -> io::Result<()> {
        Ok(rustix::fs::fsync(file)?)
    }

    #[cfg(not(unix))]
    fn sync(file: &fs::File) -> io::Result<()> {
        file.sync_all()
    }
```

`sync_directory` calls `Self::sync(&fs::File::open(path)?)?`. Every `temporary.as_file().sync_all()?` in the store (clock, snapshot, source-path, retention, labels, moves, export) becomes `Self::sync(temporary.as_file())?`; in the free function `save_history_patch` it is `LocalHistory::sync(temporary.as_file())?`. The patch file itself keeps `sync_all`.

- [x] **Step 3: Run the storage tests**

Run: `STORAGE-TESTS`
Expected: all pass in about half a second (they took 9 seconds before).

- [x] **Step 4: Commit** (folded into Task 2)

---

### Task 3: Retention defaults to 30 days and can be previewed

**Files:**
- Modify: `crates/project/src/local_history.rs` (`retention_days`, new `count_before`, tests)

**Interfaces:**
- Produces: `pub const DEFAULT_RETENTION_DAYS: u32 = 30`; `pub fn LocalHistory::count_before(&self, cutoff: u128) -> io::Result<usize>`.

- [x] **Step 1: Write the failing tests**

```rust
    #[test]
    fn retention_defaults_to_thirty_days_unless_configured() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        assert_eq!(history.retention_days().unwrap(), Some(DEFAULT_RETENTION_DAYS));
        history.set_retention_days(None).unwrap();
        assert_eq!(history.retention_days().unwrap(), None);
        history.set_retention_days(Some(0)).unwrap();
        assert_eq!(history.retention_days().unwrap(), Some(0));
    }

    #[test]
    fn count_before_matches_what_prune_before_removes() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        for timestamp in [1, 2, 3] {
            history
                .record(&file("a"), format!("v{timestamp}").as_bytes(), timestamp)
                .unwrap();
        }
        history.record(&file("b"), b"late", 10).unwrap();
        assert_eq!(history.count_before(5).unwrap(), 2);
        assert_eq!(history.prune_before(5).unwrap(), 2);
        assert_eq!(history.count_before(5).unwrap(), 0);
    }
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `STORAGE-TESTS retention_defaults` and `STORAGE-TESTS count_before`
Expected: compile errors (`DEFAULT_RETENTION_DAYS`, `count_before` do not exist).

- [x] **Step 3: Implement**

Add next to `MAX_RECORDED_FILE_BYTES`:

```rust
/// Days of history kept while `.retention` does not exist yet.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;
```

In `retention_days`, change the `NotFound` arm to:

```rust
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(Some(DEFAULT_RETENTION_DAYS))
            }
```

Add to `impl LocalHistory`, right after `prune_before`:

```rust
    /// What `prune_before` would remove, for a confirmation.
    pub fn count_before(&self, cutoff: u128) -> io::Result<usize> {
        let _lock = self.lock()?;
        let mut expired = 0;
        for source in self.tracked_sources()? {
            expired += self.expired_revisions(&source, cutoff)?.len();
        }
        Ok(expired)
    }
```

- [x] **Step 4: Run the storage tests**

Run: `STORAGE-TESTS`
Expected: all pass. If an older test expected `None` from a fresh store, that expectation is wrong now: update it to `Some(DEFAULT_RETENTION_DAYS)`.

- [x] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/project/src/local_history.rs
git commit -m "feat(local-history): keep thirty days by default and count what pruning removes

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 4: Capture runs on buffer events, and no test can reach the user's store

`BufferStore` records history in `add_buffer` and on buffer events instead of through an observer installed inside `language::Buffer`. A test app context gets no writer unless a test injects one.

**Files:**
- Modify: `crates/project/src/buffer_store.rs` (`local`, `add_buffer`, `on_buffer_event`)
- Modify: `crates/project/src/project.rs` (test-support constructor and tests at the end of `mod tests`)
- Modify: `crates/project/src/local_history.rs` (test-only accessor)
- Modify: `crates/language/src/buffer.rs`, `crates/language/src/language.rs` (remove the API)
- Modify: `crates/project/Cargo.toml` (add `diffy`)

**Interfaces:**
- Consumes: `HistoryWriter::record`, `record_disk`, `record_disk_creation`, `record_disk_deletion` (Task 1).
- Produces: `pub async fn Project::test_with_local_history(root: &Path, history_root: PathBuf, cx: &mut gpui::TestAppContext) -> (Entity<Project>, LocalHistory, HistoryWriter)` under `#[cfg(any(test, feature = "test-support"))]`; `pub fn BufferStore::local_history(&self) -> Option<&HistoryWriter>` under the same attribute.

- [x] **Step 1: Write the failing capture tests**

At the end of `mod tests` in `crates/project/src/project.rs`:

```rust
    fn recorded(history: &LocalHistory, path: &Path) -> Vec<String> {
        history
            .revisions(path)
            .unwrap()
            .iter()
            .filter(|revision| !revision.is_deleted())
            .map(|revision| String::from_utf8(revision.read().unwrap()).unwrap())
            .collect()
    }

    #[gpui::test]
    async fn test_local_history_is_off_unless_a_test_injects_it(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("main.rs"), "fn main() {}\n").unwrap();
        let project = Project::example([directory.path()], &mut cx.to_async()).await;
        let captures = cx.update(|cx| {
            project
                .read(cx)
                .buffer_store()
                .read(cx)
                .local_history()
                .is_some()
        });
        assert!(!captures);
    }

    #[gpui::test]
    async fn test_local_history_records_scanned_files_and_deletions(cx: &mut gpui::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "on disk\n").unwrap();
        let (project, history, writer) =
            Project::test_with_local_history(&root, directory.path().join("history"), cx).await;
        let captures = cx.update(|cx| {
            project
                .read(cx)
                .buffer_store()
                .read(cx)
                .local_history()
                .is_some()
        });
        assert!(captures);
        writer.flush_all().await.unwrap();
        assert_eq!(recorded(&history, &path), ["on disk\n"]);

        std::fs::remove_file(&path).unwrap();
        let (worktree, relative_path) = cx
            .update(|cx| project.read(cx).find_worktree(&path, cx))
            .unwrap();
        let mut refreshed = worktree.update(cx, |worktree, _| {
            worktree
                .as_local()
                .unwrap()
                .refresh_entries_for_paths(vec![relative_path.clone()])
        });
        use postage::stream::Stream as _;
        refreshed.recv().await;
        writer.flush().await.unwrap();
        assert!(
            history
                .revisions(&path)
                .unwrap()
                .last()
                .unwrap()
                .is_deleted()
        );
    }

    #[gpui::test]
    async fn test_local_history_follows_buffer_events(cx: &mut gpui::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "initial\n").unwrap();
        let (project, history, writer) =
            Project::test_with_local_history(&root, directory.path().join("history"), cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                let (worktree, relative_path) = project.find_worktree(&path, cx).unwrap();
                project.open_path(
                    ProjectPath {
                        worktree_id: worktree.read(cx).id(),
                        path: relative_path,
                    },
                    cx,
                )
            })
            .await
            .unwrap()
            .1;
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
        writer.flush().await.unwrap();
        buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            assert!(buffer.undo(cx).is_some());
        });
        writer.flush().await.unwrap();
        buffer.update(cx, |buffer, cx| assert!(buffer.redo(cx).is_some()));
        writer.flush().await.unwrap();
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .unwrap();
        writer.flush_all().await.unwrap();
        assert_eq!(
            recorded(&history, &path),
            [
                "initial\n",
                "edited initial\n",
                "initial\n",
                "edited initial\n"
            ]
        );
    }
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `PROJECT-TESTS test_local_history`
Expected: compile errors (`test_with_local_history`, `local_history` do not exist).

- [x] **Step 3: Give `BufferStore` an injectable writer**

In `crates/project/src/buffer_store.rs`, replace the start of `local` (everything up to and including the `Self {` that builds the store) with two functions:

```rust
    /// Creates a buffer store, optionally retaining its buffers.
    /// A test app context never reaches the user's store. A test that needs
    /// history injects a writer with `set_local_history`.
    pub fn local(worktree_store: Entity<WorktreeStore>, cx: &mut Context<Self>) -> Self {
        let local_history = worktree_store
            .read(cx)
            .fs()
            .filter(|fs| !fs.is_fake())
            .filter(|_| !cx.is_test())
            .and_then(|_| HistoryWriter::shared().log_err());
        Self::local_with_history(worktree_store, local_history, cx)
    }

    fn local_with_history(
        worktree_store: Entity<WorktreeStore>,
        local_history: Option<HistoryWriter>,
        cx: &mut Context<Self>,
    ) -> Self {
        let history_quit_subscription = local_history.clone().map(|history| {
            cx.on_app_quit(move |_, _| {
                let history = history.clone();
                async move {
                    history.flush().await.log_err();
                }
            })
        });
        Self {
            state: BufferStoreState::Local(LocalBufferStore {
                local_history,
                _history_quit_subscription: history_quit_subscription,
                local_buffer_ids_by_entry_id: Default::default(),
                worktree_store: worktree_store.clone(),
                _subscription: cx.subscribe(&worktree_store, |this, _, event, cx| {
                    if let WorktreeStoreEvent::WorktreeAdded(worktree) = event {
                        let this = this.as_local_mut().unwrap();
                        this.subscribe_to_worktree(worktree, cx);
                    }
                }),
            }),
            downstream_client: None,
            opened_buffers: Default::default(),
            path_to_buffer_id: Default::default(),
            shared_buffers: Default::default(),
            pending_buffer_shares: HashMap::default(),
            next_buffer_share_id: 0,
            loading_buffers: Default::default(),
            non_searchable_buffers: Default::default(),
            worktree_store,
            project_search: Default::default(),
        }
    }
```

Add next to `record_local_history_move`:

```rust
    /// Test support: give a local store its own history writer.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_local_history(&mut self, history: Option<HistoryWriter>) {
        if let BufferStoreState::Local(local) = &mut self.state {
            local.local_history = history;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn local_history(&self) -> Option<&HistoryWriter> {
        match &self.state {
            BufferStoreState::Local(local) => local.local_history.as_ref(),
            _ => None,
        }
    }

    fn record_local_history(
        buffer: &Entity<Buffer>,
        history: &HistoryWriter,
        cx: &mut Context<Self>,
    ) {
        buffer.update(cx, |buffer, cx| {
            // Preview branches are not real edits to the underlying file.
            if buffer.base_buffer().is_some() {
                return;
            }
            let Some(file) = buffer.file() else {
                return;
            };
            if file.is_private()
                || matches!(
                    file.disk_state(),
                    DiskState::Deleted | DiskState::Historic { .. }
                )
            {
                return;
            }
            if let Some(file) = file.as_local() {
                history.record(file.abs_path(cx), buffer.text_snapshot());
            }
        });
    }
```

- [x] **Step 4: Record from `add_buffer` and from buffer events**

In `add_buffer`, replace the whole `if let BufferStoreState::Local(local) = &self.state && let Some(history) = local.local_history.clone() { buffer_entity.update(cx, move |buffer, cx| { ... }) }` block (the one that calls `set_revision_observer`) with:

```rust
        if let BufferStoreState::Local(local) = &self.state
            && let Some(history) = &local.local_history
        {
            Self::record_local_history(&buffer_entity, history, cx);
        }
```

In `on_buffer_event`, add before `match event {`:

```rust
        if matches!(
            event,
            BufferEvent::Edited { .. }
                | BufferEvent::Saved
                | BufferEvent::Reloaded
                | BufferEvent::FileHandleChanged
        ) && let BufferStoreState::Local(local) = &self.state
            && let Some(history) = &local.local_history
        {
            Self::record_local_history(&buffer, history, cx);
        }
```

Add to `impl BufferStore`:

```rust
    fn record_local_history(
        buffer: &Entity<Buffer>,
        history: &HistoryWriter,
        cx: &mut Context<Self>,
    ) {
        buffer.update(cx, |buffer, cx| {
            // Preview branches are not real edits to the underlying file.
            if buffer.base_buffer().is_some() {
                return;
            }
            let Some(file) = buffer.file() else {
                return;
            };
            if file.is_private()
                || matches!(
                    file.disk_state(),
                    DiskState::Deleted | DiskState::Historic { .. }
                )
            {
                return;
            }
            if let Some(file) = file.as_local() {
                history.record(file.abs_path(cx), buffer.text_snapshot());
            }
        });
    }
```

The order matters: the record runs before the existing `match`, because the `Reloaded` arm returns early when there is no downstream client.

- [x] **Step 5: Add the test constructor**

In `crates/project/src/project.rs`, right after `Project::example`:

```rust
    /// A project on the real filesystem whose Local History goes to
    /// `history_root`, so a test never reaches the user's store.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn test_with_local_history(
        root: &Path,
        history_root: PathBuf,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<Project>, LocalHistory, HistoryWriter) {
        use clock::FakeSystemClock;

        // The history writer runs on its own thread, which wakes test tasks.
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let fs = RealFs::new(None, cx.background_executor.clone());
        let history = LocalHistory::new(history_root);
        let writer = HistoryWriter::new(history.clone()).expect("local history writer");
        let languages = LanguageRegistry::test(cx.executor());
        let clock = Arc::new(FakeSystemClock::new());
        let http_client = http_client::FakeHttpClient::with_404_response();
        let client = cx.update(|cx| client::Client::new(clock, http_client.clone(), cx));
        let user_store = cx.new(|cx| UserStore::new(client.clone(), cx));
        let project = cx.update(|cx| {
            let project = Project::local(
                client,
                cx.new(|_| ManagedResourceStore::default()),
                user_store,
                Arc::new(languages),
                fs,
                None,
                LocalProjectFlags {
                    init_worktree_trust: false,
                    ..Default::default()
                },
                cx,
            );
            let buffer_store = project.read(cx).buffer_store().clone();
            buffer_store.update(cx, |store, _| store.set_local_history(Some(writer.clone())));
            project
        });
        let (worktree, _): (Entity<Worktree>, _) = project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(root, true, cx)
            })
            .await
            .unwrap();
        worktree
            .read_with(cx, |tree, _| tree.as_local().unwrap().scan_complete())
            .await;
        (project, history, writer)
    }
```

Add to `project.rs` next to the other `use` lines:

```rust
#[cfg(any(test, feature = "test-support"))]
use local_history::{HistoryWriter, LocalHistory};
```

`test_with_local_history` installs a `SettingsStore` and calls `cx.executor().allow_parking()`: the writer runs on its own OS thread, and the deterministic test scheduler rejects wake-ups from other threads unless parking is allowed. Tests that call `Project::example` need both too.

- [x] **Step 6: Remove the Local History API from `language`**

In `crates/language/src/buffer.rs` delete: `type RevisionObserver`, the `revision_observer` field and its `None` initializer, `set_revision_observer`, `observe_revision`, the four `self.observe_revision(cx);` calls, and the test `test_revision_observer_captures_intermediate_edits`.

In `crates/language/src/language.rs` delete `local_history_patch` with its doc comment.

In `crates/project/src/local_history.rs`, in `history_patch`, replace `language::local_history_patch(old_text, new_text)` with `diffy::create_patch(old_text, new_text).to_string()`.

In `crates/project/Cargo.toml` `[dependencies]` add `diffy.workspace = true` and run once without `--locked` so `Cargo.lock` is updated: `cargo check -p gpui_platform -p project --features gpui_platform/runtime_shaders`.

- [x] **Step 7: Run the tests**

Run: `PROJECT-TESTS`
Expected: `test result: ok.` with the three new tests passing.

The tests flush between steps on purpose: revisions queued while the writer is busy coalesce into the newest one (Task 1), so an edit, an undo and a redo issued back to back leave one revision. With a flush in between, each one is kept.

Check that the guard matters: delete `.filter(|_| !cx.is_test())`, run the first test with `HOME` pointing at an empty directory, and see `assertion failed: !captures`. Restore the guard.

Run: `cargo test --locked -p gpui_platform -p language --features gpui_platform/runtime_shaders --lib`
Expected: `test result: ok.` (one test fewer: the observer test is gone).

- [x] **Step 8: Commit**

```bash
cargo fmt --all
git add crates/project crates/language Cargo.lock
git commit -m "refactor(local-history): capture buffer events in the buffer store

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 5: The history window receives its store and writer

Nothing in `HistoryView` may resolve the default store location: tests must be able to open the window on a temporary store.

**Files:**
- Modify: `crates/editor/src/local_history_view.rs` (`open_paths`, `HistoryView`, `new`, every method that used `LocalHistory::default_location()`, `LocalHistory::flush_pending()` or `LocalHistory::put_label`; the existing test)
- Modify: `crates/project/src/local_history.rs` (remove the two static helpers)

**Interfaces:**
- Consumes: `HistoryWriter::new`, `flush`, `label`, `shared` (Task 1).
- Produces: `HistoryView::new(scope: PathBuf, scopes: Vec<PathBuf>, file_scope: bool, history: LocalHistory, writer: Option<HistoryWriter>, project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self`; free helpers `async fn flush_history(writer: Option<HistoryWriter>) -> std::io::Result<()>` and `async fn put_history_label(writer: Option<HistoryWriter>, scope: PathBuf, name: String) -> std::io::Result<HistoryLabel>`; field `history: LocalHistory` (pub(crate) so the test module can read it).

- [x] **Step 1: Write the failing test**

In `mod tests` of `local_history_view.rs`, change the constructor call of `test_local_history_diff_blocks_preserve_selectable_source_text` to pass a temporary store and no writer:

```rust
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
```

- [x] **Step 2: Run it to verify it fails**

Run: `VIEW-TESTS`
Expected: compile error (`HistoryView::new` takes 5 arguments).

- [x] **Step 3: Thread the store and writer through the view**

Imports: add `HistoryWriter` to the `project::local_history::{...}` list.

Add the two fields to `HistoryView` (first two fields):

```rust
    pub(crate) history: LocalHistory,
    writer: Option<HistoryWriter>,
```

Change the signature of `new` to the one under Interfaces and initialize the fields with `history, writer`. Make `history` a plain private field after this task's test passes only if the later tests do not need it; later tasks read `view.history`, so keep it `pub(crate)`.

In `open_paths`, before `cx.open_window(`, add:

```rust
    let history = LocalHistory::default_location();
    let writer = HistoryWriter::shared().ok();
```

move both into the window closure and pass them to `HistoryView::new`.

Add the two helpers above `impl HistoryView`:

```rust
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
```

In each of `refresh`, `put_label`, `configure_retention`, `export`, `export_scope_patch`, `restore_scope` and `restore`:

1. directly before `cx.spawn_in(window, async move |this, cx| {` add `let history = self.history.clone();` and, where the method calls `LocalHistory::flush_pending()` or `LocalHistory::put_label`, also `let writer = self.writer.clone();`;
2. replace every `LocalHistory::default_location()` inside the method with `history.clone()`;
3. replace every `LocalHistory::flush_pending().await?` with `flush_history(writer.clone()).await?`;
4. replace `LocalHistory::put_label(recovery_scope, "Before Local History recovery".into()).await?` with `put_history_label(writer, recovery_scope, "Before Local History recovery".into()).await?`.

Add `tempfile.workspace = true` to `[dev-dependencies]` of `crates/editor/Cargo.toml` and run once without `--locked`.

Where a method hands `history` to `cx.background_spawn(async move { ... })` and needs it again afterwards, clone before the spawn and move the clone in. A clone written as the first line inside the `async move` block still captures the outer value, which fails with "use of moved value".

- [x] **Step 4: Run the tests**

Run: `VIEW-TESTS` and `cargo check --locked -p gpui_platform -p editor -p project_panel --features gpui_platform/runtime_shaders`
Expected: the test passes; the check ends without errors. `grep -n 'default_location\|flush_pending\|LocalHistory::put_label' crates/editor/src/local_history_view.rs` prints nothing.

- [x] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/editor/src/local_history_view.rs crates/project/src/local_history.rs
git commit -m "refactor(local-history): give the history window its store and writer

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---
---

### Task 6: A deleted file can be restored; a missing file never leaves an empty revision

Selecting a `(deleted)` revision shows the last contents before the deletion and allows restoring them. Restoring a missing file records its absence, not empty content. A fragment restore asks nothing.

**Files:**
- Modify: `crates/editor/src/local_history_view.rs` (`HistoryView`, `Preview`, `select`, `refresh`, `restore`, tests)

**Interfaces:**
- Produces: `Preview::historical_bytes: Option<Vec<u8>>` is the single source of "this selection can be restored"; field `notice: Option<String>` on `HistoryView` (a message shown once the next load finishes).

- [x] **Step 1: Add the test harness to `mod tests`**

```rust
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
```

- [x] **Step 2: Write the failing tests**

```rust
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
```

- [x] **Step 3: Run the tests to verify they fail**

Run: `VIEW-TESTS`
Expected: the deleted-file test fails at `assert!(cx.has_pending_prompt())` because `restore` returns early for a deletion; the fragment test fails at `assert!(!cx.has_pending_prompt())` because a prompt is open; the first test fails at the file contents assertion because of the same guard.

Facts the tests rely on:

- A timeline lists the newest revision first, and revision timestamps only move forward (`reserve_timestamp` never goes back). A revision a test records after the harness ran is the newest one, whatever timestamp it asks for.
- `harness` flushes the writer before it returns, so the file on disk is recorded before a test adds its own revision.
- Opening a missing file gives a buffer whose file is `DiskState::New` and later `DiskState::Deleted`, never an error.
- Restoring runs inside the view's own task, and file I/O happens on real threads. `run_until_parked` does not wait for it, so the tests call `settle`, which waits until the window is idle.

- [x] **Step 4: Preview the contents before a deletion**

In `select`, after `let source = if self.file_scope { self.scope.clone() } else { entry.source.clone() };` add:

```rust
        // A deletion has no contents of its own: offer the last recorded state before it.
        let before_deletion = if entry.revision.is_deleted() {
            self.entries[index + 1..]
                .iter()
                .find(|older| older.source == entry.source && !older.revision.is_deleted())
                .map(|older| older.revision.clone())
        } else {
            None
        };
```

Inside the spawned task, `historical_bytes` is read from the revision before the deletion:

```rust
                let contents = before_deletion.as_ref().unwrap_or(&entry.revision);
                let historical_bytes = if contents.is_deleted() {
                    None
                } else {
                    Some(contents.read()?)
                };
```

In the completion closure, the `allow_restore` argument of `show_hunks` becomes `this.compare_to.is_none() && preview.historical_bytes.is_some()`.

In `render`, `can_restore` becomes:

```rust
        let can_restore = !self.busy
            && self.compare_to.is_none()
            && self.preview.as_ref().is_some_and(|preview| preview.historical_bytes.is_some());
```

- [x] **Step 5: Restore a missing file and ask nothing for a fragment**

In `restore`, replace the guard

```rust
        if preview.entry.revision.is_deleted() || self.compare_to.is_some() {
            return;
        }
```

with

```rust
        if preview.historical_bytes.is_none() || self.compare_to.is_some() {
            return;
        }
```

Add above the `window.prompt(` call:

```rust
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
```

Build the prompt only for a whole-file restore: `window.prompt` registers the prompt as soon as it is called, so a fragment restore must not call it.

```rust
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
```

At the top of the spawned task's `async { ... }` block replace `if confirmation.await != Ok(0) {` with:

```rust
                let confirmed = if fragment.is_some() {
                    Ok(0)
                } else {
                    confirmation.await
                };
                if confirmed != Ok(0) {
```

In the background task that writes the checkpoints, replace

```rust
                    if let Some(bytes) = &disk {
                        history.checkpoint(&source, bytes)?;
                    }
                    history.checkpoint(&source, current_bytes.as_bytes())?;
```

with

```rust
                    match &disk {
                        Some(bytes) => {
                            history.checkpoint(&source, bytes)?;
                            history.checkpoint(&source, current_bytes.as_bytes())?;
                        }
                        None => {
                            if !current_bytes.is_empty() {
                                history.checkpoint(&source, current_bytes.as_bytes())?;
                            }
                            history.checkpoint_absent(&source)?;
                        }
                    }
```

- [x] **Step 6: Say what was restored**

Add the field `notice: Option<String>` to `HistoryView`, initialized with `None`. It is a message shown once the next load finishes.

In `restore`'s completion closure:

```rust
                match result {
                    Ok(true) => {
                        this.notice = Some(format!(
                            "Restored {restored_name} to {restored_time}; the previous contents are saved as a revision"
                        ));
                        this.refresh(window, cx);
                    }
                    Ok(false) => this.status = "Restore canceled".into(),
                    Err(error) => this.status = format!("Recovery did not complete: {error}"),
                }
```

In `refresh`'s completion closure, the empty case shows the notice:

```rust
                        if !this.entries.is_empty() {
                            this.select(0, window, cx);
                        } else if let Some(notice) = this.notice.take() {
                            this.status = notice;
                        }
```

In `select`'s completion closure, replace the status assignment with:

```rust
                        this.status = this.notice.take().unwrap_or_else(|| {
                            format!(
                                "{} changes · {}",
                                preview.hunks.len(),
                                preview.entry.source.display()
                            )
                        });
```

- [x] **Step 6b: Record no empty revision for a missing file**

Opening a missing file adds a buffer that is new and empty, and `add_buffer` would record an empty revision for it. In `record_local_history` of `crates/project/src/buffer_store.rs` bind the disk state and add one more reason to skip:

```rust
            let disk_state = file.disk_state();
            if file.is_private()
                || matches!(disk_state, DiskState::Deleted | DiskState::Historic { .. })
                // A new file that is still empty has nothing to recover.
                || (disk_state == DiskState::New && buffer.text_snapshot().is_empty())
            {
                return;
            }
```

Cover it in `mod tests` of `crates/project/src/project.rs`:

```rust
    #[gpui::test]
    async fn test_local_history_records_no_empty_revision_for_a_missing_file(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "current\n").unwrap();
        let (project, history, writer) =
            Project::test_with_local_history(&root, directory.path().join("history"), cx).await;
        writer.flush_all().await.unwrap();
        std::fs::remove_file(&path).unwrap();
        project
            .update(cx, |project, cx| {
                let (worktree, relative_path) = project.find_worktree(&path, cx).unwrap();
                project.open_buffer(
                    ProjectPath {
                        worktree_id: worktree.read(cx).id(),
                        path: relative_path,
                    },
                    cx,
                )
            })
            .await
            .unwrap();
        writer.flush_all().await.unwrap();
        assert_eq!(recorded(&history, &path), ["current\n"]);
    }
```

Without the new condition the test records `["current\n", ""]`.

- [x] **Step 7: Run the tests**

Run: `VIEW-TESTS` and `PROJECT-TESTS`
Expected: the three new view tests, the new project test and the older tests pass.

- [x] **Step 7b: Keep every changed line formattable**

rustfmt gives up on a whole statement without a warning when a string literal in it cannot fit on a line, which is why parts of this file were never formatted. Check the functions this task changed with `awk 'length($0) > 100 { print FNR }' crates/editor/src/local_history_view.rs` and split long messages with a `\` at the end of the line, as the restore notice does.

- [x] **Step 8: Commit**

```bash
cargo fmt --all
git add crates/editor/src/local_history_view.rs
git commit -m "feat(local-history): restore deleted files without recording empty revisions

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 7: Folder recovery keeps what it cannot prepare and defaults to the safe answer

A folder recovery that meets one path it cannot handle restores the others and says what it kept. Its confirmation names the scope and the time, lists the files that would go to the Trash, and puts the safe answer first.

**Files:**
- Modify: `crates/editor/src/local_history_view.rs` (`restore_scope`, new `RecoveryOutcome`, `RecoveryPrompt`, `count`, `listed`, `recovery_prompt`, tests)
- Modify: `crates/project/src/local_history.rs` (`timestamp_label` becomes public until Task 8 replaces its use)

**Interfaces:**
- Produces: `struct RecoveryTargets`, `struct RecoveryOutcome { restored: usize, trashed: usize, unknown: usize, kept: Vec<String> }`, `struct RecoveryPrompt { title: String, detail: String, buttons: Vec<String> }`; `fn recovery_prompt(scope: &Path, time: &str, targets: usize, removals: &[PathBuf], unknown: usize, kept: &[String]) -> RecoveryPrompt`; `fn recovery_status(outcome: &RecoveryOutcome) -> String`; `fn count(count: usize, singular: &str, plural: &str) -> String`; `pub fn project::local_history::timestamp_label(timestamp: u128) -> String`.

- [x] **Step 1: Write the failing tests**

The harness gains a second file, `second.rs` with `second now\n`, recorded by the scan like `main.rs`. In `mod tests`:

```rust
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
        assert!(detail.starts_with("3 files will be restored."), "{detail}");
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

```rust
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
            "3 files will be restored. Each file is saved as a revision first. \
             1 path has no recorded history at that point and will be kept.\n\n\
             These files did not exist at that point:\n/project/new.rs\n\n\
             These cannot be prepared and will be kept:\n/project/odd: not a regular file"
        );

        let prompt = recovery_prompt(Path::new("/project"), "Today at 2:22 PM", 3, &[], 0, &[]);
        assert_eq!(prompt.buttons, ["Restore contents only", "Cancel"]);
        assert_eq!(
            prompt.detail,
            "3 files will be restored. Each file is saved as a revision first."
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
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `VIEW-TESTS`
Expected: the folder tests fail because no prompt appears: the recovery aborts with "Recovery did not complete". The prompt and status tests do not compile.

Facts the tests rely on:

- `restore_scope` flushes the writer before it asks, and that flush waits on the writer's own thread. `run_until_parked` does not wait for it, so the tests call `settle_while(cx, |cx| !cx.has_pending_prompt())`.
- A path that never was a regular file is never observed by the scan, so the test records its revision itself and the timeline does not depend on when the scan runs.
- Revision timestamps only move forward, so the revision a test records last is the selected one, whatever timestamp it asks for.

- [x] **Step 3: Add the helpers**

Add above `impl HistoryView`, and import `AsyncWindowContext` from `gpui` and `Path` from `std::path`:

```rust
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
    let mut detail = format!(
        "{} will be restored. Each file is saved as a revision first.",
        count(targets, "file", "files")
    );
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
    let mut buttons = vec!["Restore contents only".to_owned()];
    if !removals.is_empty() {
        buttons.push(format!(
            "Restore and move {} to Trash",
            count(removals.len(), "newer file", "newer files")
        ));
    }
    buttons.push("Cancel".to_owned());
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
        if !plan.restore.is_empty() {
            plan.remove.clear();
        }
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
            .and_then(|bytes| {
                String::from_utf8(bytes).map_err(|_| {
                    std::io::Error::other("not UTF-8 text; use export to recover its bytes")
                })
            })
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
                .and_then(|bytes| String::from_utf8(bytes.clone()).ok())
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
```

In `crates/project/src/local_history.rs` change `fn timestamp_label(timestamp: u128) -> String` to `pub fn timestamp_label(timestamp: u128) -> String`. Task 8 replaces its use.

`Entity::read_with` with an `AsyncWindowContext` returns the closure's value directly, unlike the weak handle's `Result`.

- [x] **Step 4: Rewrite `restore_scope` on top of the helpers**

Replace the whole function with:

```rust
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
        self.status = "Preparing restore…".into();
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
                    &project::local_history::timestamp_label(timestamp),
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
                    Ok(None) => this.status = "Restore canceled".into(),
                    Err(error) => this.status = format!("Restore did not complete: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
```

What changed besides the structure:

- A target that cannot be read or prepared is kept with its reason. It is listed in the confirmation when the planning found it, and in the status when the preparation did.
- The safe answer, "Restore contents only", is first. The answer that moves files to the Trash exists only when there are files to move.
- The prompt names the scope and the time, and says that each file is saved first.
- On success the list reloads and shows the outcome once the load finishes, like the single-file restore.
- A missing file records its absence instead of an empty revision, like the single-file restore.
- A file that already holds the recorded contents on disk and in the editor is not checkpointed.

- [x] **Step 5: Run the tests**

Run: `VIEW-TESTS` and `PROJECT-TESTS`
Expected: nine view tests pass, the project tests pass.

- [x] **Step 5b: Keep every changed line formattable**

`awk 'length($0) > 100 { print FNR }' crates/editor/src/local_history_view.rs` must print nothing between `recovery_targets` and the end of `restore`. Split a long message with a `\` at the end of the line.

- [x] **Step 6: Commit**

```bash
cargo fmt --all
git add crates/editor/src/local_history_view.rs crates/project/src/local_history.rs
git commit -m "fix(local-history): keep unprepared paths in folder recovery and offer the safe answer first

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 8: Revision times are local and rows fit one line

**Files:**
- Modify: `crates/editor/Cargo.toml`, `Cargo.lock` (add `time`, `time_format`)
- Modify: `crates/editor/src/local_history_view.rs` (`time_label`, `revision_label`, `render_timeline_rows`, every `timestamp_label()` call)
- Modify: `crates/project/src/local_history.rs` (remove `timestamp_label`)

**Interfaces:**
- Produces: `fn time_label(timestamp_nanos: u128) -> String`; `fn revision_label(revision: &Revision, relative: Option<&std::ffi::OsStr>) -> String`.

- [x] **Step 1: Write the failing tests**

```rust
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
        let row = revision_label(&revision, Some(std::ffi::OsStr::new("a/mod.rs")));
        assert!(row.ends_with(" · a/mod.rs (deleted)"), "{row}");
    }
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `VIEW-TESTS test_local_history_time_label test_local_history_row_shows`
Expected: compile errors (`time_label`, `revision_label` do not exist).

- [x] **Step 3: Add the dependencies and the two functions**

In `crates/editor/Cargo.toml` `[dependencies]` add:

```toml
time = { workspace = true }
time_format = { workspace = true }
```

Run once without `--locked` so `Cargo.lock` is updated: `cargo check -p gpui_platform -p editor --features gpui_platform/runtime_shaders`.

Add `Revision` to the `project::local_history::{...}` imports and add above `impl HistoryView`:

```rust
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

/// `time · path · marker`. The path is left out in a window about a single file.
fn revision_label(revision: &Revision, relative: Option<&std::ffi::OsStr>) -> String {
    let marker = if revision.is_deleted() {
        " (deleted)"
    } else if revision.is_created() {
        " (created)"
    } else {
        ""
    };
    let time = time_label(revision.timestamp_nanos);
    match relative {
        Some(relative) => format!("{time} · {}{marker}", relative.to_string_lossy()),
        None => format!("{time}{marker}"),
    }
}
```

- [x] **Step 4: Use them**

Add `Div`, `ElementId`, `Hsla` and `Stateful` to the `gpui` imports and replace `render_timeline_rows` with a row helper and two short arms. Rows are 28px high, one line, cut short rather than wrapped:

```rust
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
```

Everywhere else in the file replace `preview.entry.revision.timestamp_label()` with `time_label(preview.entry.revision.timestamp_nanos)` and `project::local_history::timestamp_label(timestamp)` with `time_label(timestamp)`.

In `crates/project/src/local_history.rs` delete `HistoryLabel::timestamp_label`, `Revision::timestamp_label` and the free `fn timestamp_label` with its doc comment.

`cx.theme().colors()` is a `ThemeColors`, not a `gpui::colors::Colors`, so the row helper takes the selection color itself.

- [x] **Step 5: Run the tests**

Run: `VIEW-TESTS` and `STORAGE-TESTS`
Expected: all pass.

- [x] **Step 6: Commit**

```bash
cargo fmt --all
git add crates/editor/Cargo.toml crates/editor/src/local_history_view.rs crates/project/src/local_history.rs Cargo.lock
git commit -m "feat(local-history): show local times and one-line revision rows

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 9: The window can be driven from the keyboard

The revision list has focus when the window opens; up and down move the selection, PageUp and PageDown jump, Enter runs the focused field's action or restores, Esc closes the window. A selection change is not blocked by a preview that is still loading.

**Files:**
- Modify: `crates/editor/src/local_history_view.rs` (`HistoryView`, `new`, `select`, `render`, new `impl Focusable`)

**Interfaces:**
- Produces: `impl Focusable for HistoryView`; fields `focus_handle: FocusHandle`, `timeline_scroll: UniformListScrollHandle`, `selection_load: u64`; methods `selected_row()`, `scroll_to_selection()`, `select_row(row, window, cx)`, `select_adjacent(step: isize, window, cx)`, `select_edge(first: bool, window, cx)`, `confirm(window, cx)`, `can_restore()`; `render` is split into one method per part of the window.

- [x] **Step 1: Write the failing tests**

```rust
    /// Unit tests do not load the keymaps the app ships with.
    fn load_default_keymap(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let bindings =
                settings::KeymapFile::load_asset_cached(settings::DEFAULT_KEYMAP_PATH, cx).unwrap();
            cx.bind_keys(bindings);
        });
    }
```

```rust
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
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `VIEW-TESTS`
Expected: the first test fails with `selected == Some(1)` (the second `select` was ignored while busy); the keyboard tests fail because nothing handles the keys.

- [x] **Step 3: Track the latest selection**

Add the fields (`focus_handle: cx.focus_handle()`, `timeline_scroll: UniformListScrollHandle::new()`, `selection_load: 0` in `new`), derive `PartialEq` for `TimelineRow`, and add:

```rust
impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
```

A new window does not focus its root view by itself. End `new` with:

```rust
        // The list takes the keyboard as soon as the window opens.
        window.focus(&this.focus_handle, cx);
        this
```

In `select`: delete `self.busy = true;` and the `this.busy = false;` line in the completion closure. The guard at the top stays, so a selection never interrupts a restore. Add a counter so that a load that was superseded is discarded:

```rust
        // Loading a preview must not block the next selection: a superseded load is discarded.
        self.selection_load += 1;
        let load = self.selection_load;
        self.scroll_to_selection();
```

before `cx.spawn_in(window, async move |this, cx| {`, and at the top of the completion closure:

```rust
                if this.selection_load != load {
                    return;
                }
```

`select_label` also calls `self.scroll_to_selection();` right after it sets `selected_label`.

Extend the `gpui` imports with `FocusHandle, Focusable, ScrollStrategy, UniformListScrollHandle`.

- [x] **Step 4: Handle the keys**

The list shows labels between revisions, so the keys walk the rows, not only the revisions. Add to `impl HistoryView` before `configure_retention`:

```rust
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
```

`confirm` also runs the retention change when that field has the focus, and a selected label row restores to that point in time.

Replace `impl Render for HistoryView` and add the render methods before it:

```rust
impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HistoryView {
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
        if let Some(preview) = &self.preview
            && let Some(hunk) = preview.hunks.get(index)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(
                preview.historical[hunk.historical_bytes.clone()].to_owned(),
            ));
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
        h_flex()
            .p_2()
            .gap_2()
            .child(Label::new(title))
            .child(
                Button::new("refresh", "Refresh")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                Button::new("export", "Recover point in time to folder…")
                    .disabled(point_in_time)
                    .on_click(cx.listener(|this, _, window, cx| this.export(window, cx))),
            )
            .child(
                Button::new("restore-scope", "Recover point in time…")
                    .disabled(point_in_time)
                    .on_click(cx.listener(|this, _, window, cx| this.restore_scope(window, cx))),
            )
            .child(
                Button::new("revert", "Restore selected file")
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
            .child(Label::new("Retention (calendar days; 0 = off)"))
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
                    if pinned {
                        "Clear patch base"
                    } else {
                        "Pin patch base"
                    },
                )
                .disabled(self.busy || (!has_timestamp && !pinned))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.patch_base = if this.patch_base.is_some() {
                        None
                    } else {
                        this.selected_timestamp()
                    };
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
                        if let Some(preview) = &this.preview {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                preview.historical.clone(),
                            ));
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
        div()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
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
            .on_action(cx.listener(|_, _: &menu::Cancel, window, _| window.remove_window()))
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
```

`menu` comes from the `menu` crate, which `editor` already depends on. The shipped keymap binds up, down, pageup, pagedown, enter and escape to these actions without a context condition, so no keymap file changes. Tab is bound the same way, so it moves through the list as in every other Zed menu.

- [x] **Step 5: Run the tests**

Run: `VIEW-TESTS`
Expected: all fifteen view tests pass.

Facts the tests rely on:

- Unit tests do not load the keymaps the app ships with. A test that simulates keystrokes calls `load_default_keymap(cx)` after `harness`.
- `Editor::single_line` does not consume Enter, so `menu::Confirm` reaches the window's root while a field has the focus.
- A test that checks that the window closed must drop its own `Entity<HistoryView>` first.

- [x] **Step 6: Commit**

```bash
cargo fmt --all
git add crates/editor/src/local_history_view.rs
git commit -m "feat(local-history): drive the history window from the keyboard

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---
### Task 10: Refresh keeps what the user typed; states, retention and names are clear

A refresh keeps the selected revision or checkpoint and the retention text the user typed. An empty history and a search without matches are named. A file above the cap is named in the timeline column. A retention change asks with the number of revisions it deletes and the date. Failures use the error color. The buttons read "Export snapshot to folder…", "Restore to this point in time…" (folders only) and "Restore selected file" or "Restore deleted file".

**Files:**
- Modify: `crates/editor/src/local_history_view.rs` (`HistoryView`, `refresh`, `select`, `configure_retention`, `render_toolbar`, `render_timeline`, `render_status`, new `empty_state_text`, `now_nanos`, tests)

**Interfaces:**
- Produces: `fn empty_state_text(file_scope: bool, query: &str) -> String`; `fn now_nanos() -> u128`; fields `status_error: bool`, `retention_loaded: bool`, `above_cap: bool`; methods `set_status(status: impl Into<String>)`, `set_error(status: impl Into<String>)`, `restore_selection(timestamp: Option<u128>, window, cx)`, `restores_deleted()`.
- Consumes: `selected_timestamp()` (Task 8), `selection_load` (Task 9), `LocalHistory::count_before(cutoff)`, `MAX_RECORDED_FILE_BYTES`, `count(amount, singular, plural)` (Task 7).

- [x] **Step 1: Write the failing tests**

```rust
    fn retention_text(view: &Entity<HistoryView>, cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| view.read(cx).retention_input.read(cx).text(cx))
    }
```

```rust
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
            detail.starts_with("Keep 7 days? This deletes 0 revisions older than "),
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
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `VIEW-TESTS`
Expected: the tests do not compile because `empty_state_text` is not defined. With only that function added, `test_local_history_refresh_keeps_the_selection_and_the_retention_text` fails on the retention text ("30") and `test_local_history_reports_an_empty_history` fails on the status "0 recorded revisions".

- [x] **Step 3: Keep the selection and the typed retention**

Add the fields to `HistoryView` and to `new` (`status_error: false`, `retention_loaded: false`, `above_cap: false`), the free functions and the status helpers:

```rust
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
```

Replace every status assignment in `impl HistoryView` by `set_status` or, for a failure, `set_error`. The test module used to define its own `now_nanos`; it now uses the free function.

`refresh` remembers the selection, loads the retention text once, reports a file above the cap and selects again what was selected:

```rust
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
```

An operation reports its outcome through `notice`. When the preview of the reloaded selection arrives, that message wins over the preview summary and over a preview error, because the path a folder recovery had to keep has no preview:

```rust
                    Err(error) => match this.notice.take() {
                        Some(notice) => this.set_status(notice),
                        None => this.set_error(format!(
                            "Text preview unavailable: {error}. \
                             You can still export the recorded state."
                        )),
                    },
                }
```

- [x] **Step 4: Retention asks with numbers and a date**

```rust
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
                                let removed = counted.count_before(cutoff)?;
                                format!(
                                    "Keep {days} days? This deletes {} older than {}.",
                                    count(removed, "revision", "revisions"),
                                    time_label(cutoff)
                                )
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
                    history.prune_expired().map(Some)
                })
                .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(Some(_)) => {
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
```

- [x] **Step 5: Render the new states**

The toolbar shows the point-in-time restore for folders only and names the restore button after what it does:

```rust
    fn restores_deleted(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|preview| preview.entry.revision.is_deleted())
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
            .child(Label::new(title))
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
            // For a single file it would do the same as restoring the selected revision.
            .when(!self.file_scope, |this| {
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
```

The timeline column names a file above the cap, and the status line uses the error color for failures:

```rust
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
}
```

- [x] **Step 6: Run the tests**

Run: `VIEW-TESTS`
Expected: 20 passed. Reverting `retention_loaded` or the remembered selection fails `test_local_history_refresh_keeps_the_selection_and_the_retention_text`.

- [x] **Step 7: Commit**

```bash
cargo fmt --all
git add crates/editor/src/local_history_view.rs
git commit -m "feat(local-history): keep user input on refresh and make states explicit

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

---

### Task 11: Documents, CI and the PR description describe the real behaviour

**Files:**
- Modify: `crates/project/LOCAL_HISTORY.md`
- Modify: `.github/workflows/local_history_tests.yml`
- Modify on GitHub: title and body of mgorozii/zed#1

- [ ] **Step 1: Update the workflow**

Replace the three steps from `Test synchronous edit capture` to `Test native history diff rendering` with:

```yaml
      - name: Test capture hooks
        run: cargo test --locked -p project --lib test_local_history
      - name: Test the history window
        run: cargo test --locked -p editor --lib local_history_view
```

- [ ] **Step 2: Rewrite the parts of `LOCAL_HISTORY.md` that changed**

In **Open history**, replace the two buttons named **Recover point in time to folder…** and **Recover point in time…** wherever they appear by **Export snapshot to folder…** and **Restore to this point in time…**, and add after the paragraph that starts "Enter a text fragment in the historical search field":

```markdown
The revision list has focus when the window opens. Up and down move the
selection, PageUp and PageDown jump to the ends, Enter in the search field
runs the search, Enter in the name field puts the label, and Esc closes the
window. Times are local.
```

In **Recovery**, replace the first bullet with:

```markdown
- **Restore selected file** restores historical text through the Zed project
  buffer. On a `(deleted)` revision it is called **Restore deleted file** and
  recreates the file with the last contents recorded before the deletion.
  The current contents are saved as a revision first; a missing file records
  its absence instead.
```

Replace the bullet that starts with `- **Recover point in time…**` with:

```markdown
- **Restore to this point in time…** (folders only) builds a scope recovery
  plan. Files known present are restored. Files with evidence of absence (a
  recorded deletion, or an observed creation after the selected timestamp)
  may be moved to the OS Trash; the confirmation lists them and its default
  answer keeps them. Paths first discovered after the target, without
  evidence of creation, are kept, and so is any path that cannot be prepared;
  the status lists both. Dirty/read-only buffers cannot be trashed. A
  preflight validates worktree membership, checks live bytes and buffer
  versions, rejects symlink targets/ancestors and checkpoints every affected
  file before writes. A durable **Before Local History recovery** label is
  created. This is not an atomic multi-file transaction; a write failure may
  stop partway. The error reports completed operations, and checkpoints and
  Trash remain available. Restoring one diff fragment asks for nothing: it is
  one undoable transaction taken after a checkpoint.
```

In **Storage and retention**, replace the bullet that starts with `- The process-wide FIFO writer` with:

```markdown
- One writer thread per process and an exclusive on-disk lock serialize
  writes. Editor revisions, labels, moves, deletions and flush replies are
  foreground commands; observations of file contents made by worktree scans
  wait while a foreground command is queued. When the writer is behind, a
  revision is dropped if a newer revision of the same file is already queued.
  A durable global logical clock is reserved before publication. A lost
  clock index is rebuilt from committed snapshot, label and move filenames.
- Automatic capture skips files larger than 1 MiB. A corrupt label, move
  record or bucket index is logged and skipped instead of disabling the
  store.
```

Replace `Empty means unlimited (the default).` with `Empty means unlimited. The default is 30 days; a positive value prunes after a prompt that states the cutoff date and the number of revisions.`

In **Capture and known limits**, replace the first paragraph with:

```markdown
The buffer store records the initial content of a local file buffer and
every edit, save, reload and rename through its buffer events. Local worktree
scan events enqueue initial and changed closed-file content, observed
creation, known deletion and identifiable moves. The scan excludes ignored,
private, external and special FIFO entries. The writer is shared across local
projects. Graceful shutdown flushes the foreground queue within GPUI's
200 ms shutdown timeout: several hundred pending revisions fit; a bulk edit
followed by quitting within seconds can lose intermediate revisions, while
the saved final state is recorded at the next project open. Parked scan
observations are dropped at quit and requested again at the next open.
Deletions are never parked.
```

Replace the sentence `GUI alignment and keyboard interaction require runtime UX testing.` with `Keyboard handling is covered by GPUI tests; visual alignment was checked in one manual launch.`

Replace the **Validation** section from the opening code fence to the end of the file with:

````markdown
```sh
cargo test --locked -p project --lib local_history
cargo test --locked -p project --lib test_local_history
cargo test --locked -p editor --lib local_history_view
cargo check --locked -p editor -p project_panel
cargo fmt --all -- --check
```

The storage tests cover ordering, deduplication, the clock, crash safety,
labels, moves, point-in-time plans, retention, corruption tolerance, the size
cap and writer scheduling. Project tests cover capture through worktree
scans and buffer events on the real filesystem. Editor tests open the window
on a temporary store and exercise file, fragment and deleted-file restores,
folder recovery, prompts, time labels, keyboard input and refresh. No test
reads or writes the user's store. Test count says nothing about IDEA parity.
````

- [ ] **Step 3: Commit**

```bash
git add crates/project/LOCAL_HISTORY.md .github/workflows/local_history_tests.yml
git commit -m "docs(local-history): describe bounded capture, recovery and validation

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"
```

- [ ] **Step 4: Update the PR** (after the push, in Task 12)

Write the body below to `/tmp/pr1-body.md`, replacing the lines in *Verification* with the results recorded in Task 12, then run `gh pr edit 1 --title "Add Local History with durable revisions, diff, labels and point-in-time recovery" --body-file /tmp/pr1-body.md`.

```markdown
## Summary

Local History for this fork, modelled on IntelliJ IDEA's: every edit, save and observed external change of a local file is kept as an immutable, compressed revision under the data directory, independent of Git. A native window shows the revision timeline with a diff against the current file and restores a file, one diff fragment, a deleted file, or a whole folder as it was at a point in time.

Design: `docs/superpowers/specs/2026-12-19-local-history-hardening-design.md`. Behaviour and limits: `crates/project/LOCAL_HISTORY.md`.

## What the hardening iteration changed

- Capture is bounded: files above 1 MiB are not tracked, retention defaults to 30 days, editor revisions are written before worktree scan observations, and superseded queued revisions are merged under backlog.
- Deletions are never delayed or dropped, so a folder recovery cannot bring back a deleted file.
- A corrupt label, move record or bucket no longer disables the store.
- A deleted file can be restored from its `(deleted)` revision; restoring a missing file records its absence instead of empty content.
- Folder recovery keeps and reports paths it cannot prepare; confirmations name the scope and time and default to the safe answer; a fragment restore asks nothing.
- The window shows local times, takes keyboard input (arrows, PageUp/PageDown, Enter, Esc), keeps the typed retention and selection on refresh, and has explicit empty and error states.
- Capture lives in `BufferStore` on buffer events; the `language` crate has no Local History API.
- The window and the buffer store take their history from the caller; no test can reach the user's store.

## Verification

(to be filled from Task 12)

## Known limits

- A bulk edit followed by quitting within seconds can lose intermediate revisions; the saved final state is recorded at the next project open.
- Files above 1 MiB have no history. The window says so.
- The 30-day default prunes an existing store on the first launch without asking.
- Folder recovery opens one buffer per restored file.
- Not in this iteration: Recent Changes, automatic labels for tests and commits, a settings section, Put Label from menus, history for a selection, revert of selected and later changes.

## Suggested AGENTS.md additions

For `crates/project/AGENTS.md` (to be created by the team if accepted): "Tests that need Local History use `Project::test_with_local_history` with a temporary root. Never construct a `HistoryWriter` on `LocalHistory::default_location()` in a test."

Release Notes:

- Added Local History: revisions of every edit and observed external change, a window with timeline and diff, restore of files, fragments, deleted files and a folder as it was at a point in time
```

---

### Task 12: Verify everything, review, merge

**Files:** none (verification), then the README marker.

- [x] **Step 1: Run every gate on the final tree**

```bash
cd /Users/max/projects/zed-pr-check
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cargo fmt --all -- --check
cargo test --locked -p gpui_platform -p project -p language -p editor -p project_panel --features gpui_platform/runtime_shaders --lib
./script/clippy -p gpui_platform -p project -p language -p editor -p project_panel --features gpui_platform/runtime_shaders
```

Expected: `cargo fmt` prints nothing; every `test result:` line has `0 failed`; the clippy script ends without an error. One lint is known from before this plan, in a storage test (`unnecessary use of `clone` to create a slice from a reference`): fix it as the compiler suggests. If the script fails in `webrtc-sys`, rerun `cargo check --release -p webrtc-sys` once and start the script again.

Record the counts per crate for the PR description.

- [ ] **Step 2: Confirm no test touched the real store**

```bash
ls "$HOME/Library/Application Support/Zed/local-history-v1" 2>&1
```

Expected: `No such file or directory` (this machine has no store yet). If it exists, list its buckets: a test reached the real location; find it with `grep -rn 'default_location' crates --include='*.rs'` and fix it before going on.

- [ ] **Step 3: Launch the real app once**

```bash
cargo build --locked -p gpui_platform -p zed --features gpui_platform/runtime_shaders
SMOKE=$(mktemp -d /tmp/zed-lh-smoke.XXXXXX)
mkdir -p "$SMOKE/project" && printf 'first\n' > "$SMOKE/project/main.rs"
target/debug/zed --user-data-dir "$SMOKE/data" "$SMOKE/project" > "$SMOKE/zed.log" 2>&1 &
ZED_PID=$!
sleep 20
find "$SMOKE/data" -maxdepth 3 -name 'source-path' | wc -l
grep -ci 'local history' "$SMOKE/zed.log"
```

Expected: at least one bucket under `$SMOKE/data` (the scan recorded `main.rs`) and no panic in the log. Try to open the window with AppleScript (`osascript -e 'tell application "System Events" to keystroke "p" using command down'`, then typing `local history` and pressing Enter, then `screencapture -x "$SMOKE/window.png"`). If macOS refuses assistive access, the window itself stays covered by the GPUI tests: say so in the report. Then `kill $ZED_PID` and check with `find "$SMOKE/data" -name '*.snapshot*' | wc -l` that revisions exist.

- [ ] **Step 4: Have the staff engineer review the final diff**

Send the diff (`git diff 9c4be0217f..HEAD --stat` and the files) to the staff engineer persona with the spec and ask for merge blockers only. Fix every blocker with a test, rerun Step 1.

- [ ] **Step 5: Push, merge, clean up**

```bash
git push origin feature/local-history-tdd
gh pr checks 1 --watch
```

When the fork CI is green, remove the two marker lines (and the blank line after them) from `README.md`, commit with `git commit -am "chore: remove review marker after merge check

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>"`, push, then:

```bash
gh pr ready 1
gh pr merge 1 --merge
```

The user authorised the merge on 2026-12-19 ("можешь сам сливать когда оно будет достойно работать и покрыто тестами"); removing the marker is part of it and the report says so.

Results of 2026-12-19:

- Step 2: neither `Zed` nor `Zed-dev` has a `local-history-v1` directory; no test reached a real store.
- Step 3: the debug app started on the temporary project, its first scan recorded both files as two buckets under `$SMOKE/data`, and the log stayed empty. macOS refused assistive access to `osascript`, and the user was working on the machine, so the window was not opened and nothing was clicked; the app was stopped with `SIGTERM`. `crates/project/LOCAL_HISTORY.md` says that visual alignment is unchecked.
- Step 4: three reviewers reported (Rust staff engineer, IDEA user, UX designer). The blocker was a UTF-8 byte order mark recorded by worktree scans: restoring such a state wrote a doubled mark and a restore from the project panel refused the file. Fixed with tests in the commits "fix(local-history): act on the review of the recovery paths" and "style(local-history): drop a redundant clone"; the spec lists the amendments.
- Step 1, final tree: `editor` 1294 passed (26 for the window), `project` 179 (54 for storage and the writer), `language` 201, `project_panel` 152, 0 failed; the clippy script and `cargo fmt --check` are clean; `cargo test -p zed --bin zed keymap` passes its 5 tests.
- Step 1, run again on the final tree: one upstream test of `language` (`test_with_parser_resets_after_cancellation`) failed once in five full runs and passed in isolation and in four more full runs; it shares the parser pool with other tests and this branch does not touch it.

- [ ] **Step 6: Record the outcome**

Update the memory file `fork-pr-readiness-2026-12.md` with the merge and move on to PR #3.
