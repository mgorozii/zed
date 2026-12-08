//! Persistent local file history for local text buffers.
//!
//! Each revision is an immutable UTF-8 snapshot, published only after the
//! contents have been written and synced. History is independent of Git.

use futures::channel::oneshot;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{SystemTime, UNIX_EPOCH},
};

pub struct LocalHistory {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// Unix nanoseconds, incremented if necessary to preserve revision order.
    pub timestamp_nanos: u128,
    path: PathBuf,
}

impl Revision {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> io::Result<Vec<u8>> {
        fs::read(&self.path)
    }
}

impl LocalHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn default_location() -> Self {
        Self::new(paths::data_dir().join("local-history-v1"))
    }

    /// The absolute source path is hashed to avoid filesystem name limits,
    /// path traversal and collisions between projects with identical file names.
    pub fn directory_for(&self, path: &Path) -> PathBuf {
        let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
        self.root.join(format!("{digest:x}"))
    }

    pub fn revisions(&self, path: &Path) -> io::Result<Vec<Revision>> {
        let entries = match fs::read_dir(self.directory_for(path)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut revisions = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(timestamp) = name.to_str().and_then(|name| name.strip_suffix(".snapshot")) else {
                continue;
            };
            let Ok(timestamp_nanos) = timestamp.parse::<u128>() else {
                continue;
            };
            revisions.push(Revision { timestamp_nanos, path: entry.path() });
        }
        revisions.sort_unstable_by_key(|revision| revision.timestamp_nanos);
        Ok(revisions)
    }

    pub fn record(&self, path: &Path, contents: &[u8], timestamp_nanos: u128) -> io::Result<()> {
        if !path.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "history requires an absolute path"));
        }
        // Opening a history snapshot in Zed must not recursively record it.
        if path.starts_with(&self.root) {
            return Ok(());
        }
        let directory = self.directory_for(path);
        fs::create_dir_all(&directory)?;
        // Keep a human-readable source path alongside the snapshots for recovery.
        let source_path = directory.join("source-path");
        if !source_path.exists() {
            let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
            temporary.write_all(path.to_string_lossy().as_bytes())?;
            temporary.as_file().sync_all()?;
            if let Err(error) = temporary.persist_noclobber(&source_path) {
                if error.error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error.error);
                }
            }
        }

        loop {
            let revisions = self.revisions(path)?;
            let mut timestamp = timestamp_nanos;
            if let Some(previous) = revisions.last() {
                if previous.read()? == contents {
                    return Ok(());
                }
                timestamp = timestamp.max(previous.timestamp_nanos.checked_add(1).ok_or_else(|| {
                    io::Error::other("local history timestamp overflow")
                })?);
            }

            let destination = directory.join(format!("{timestamp:039}.snapshot"));
            let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
            temporary.write_all(contents)?;
            temporary.as_file().sync_all()?;
            match temporary.persist_noclobber(&destination) {
                Ok(_) => {
                    // On Unix, also persist the directory entry.
                    #[cfg(unix)]
                    fs::File::open(&directory)?.sync_all()?;
                    return Ok(());
                }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.error),
            }
        }
    }
}

struct PendingRevision {
    path: PathBuf,
    snapshot: text::BufferSnapshot,
    timestamp_nanos: u128,
}

enum HistoryCommand {
    Record(PendingRevision),
    Flush(oneshot::Sender<io::Result<()>>),
}

/// One FIFO writer per local buffer store. Disk I/O and text materialization
/// happen on the worker, never on the editor's UI thread.
#[derive(Clone)]
pub(crate) struct HistoryWriter {
    sender: mpsc::Sender<HistoryCommand>,
}

impl HistoryWriter {
    pub(crate) fn new(history: LocalHistory) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<HistoryCommand>();
        std::thread::Builder::new()
            .name("local-history".into())
            .spawn(move || {
                let mut failure = None;
                while let Ok(command) = receiver.recv() {
                    match command {
                        HistoryCommand::Record(revision) => {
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
                        HistoryCommand::Flush(done) => {
                            let _ = done.send(failure.take().map_or(Ok(()), Err));
                        }
                    }
                }
            })?;
        Ok(Self { sender })
    }

    pub(crate) fn record(&self, path: PathBuf, snapshot: text::BufferSnapshot) {
        let timestamp_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        if self
            .sender
            .send(HistoryCommand::Record(PendingRevision {
                path,
                snapshot,
                timestamp_nanos,
            }))
            .is_err()
        {
            log::error!("Local history worker has stopped");
        }
    }

    pub(crate) async fn flush(&self) -> io::Result<()> {
        let (done, completion) = oneshot::channel();
        self.sender
            .send(HistoryCommand::Flush(done))
            .map_err(|_| io::Error::other("local history worker has stopped"))?;
        completion
            .await
            .map_err(|_| io::Error::other("local history worker has stopped"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("C:\\project").join(name)
        } else {
            PathBuf::from("/project").join(name)
        }
    }

    fn contents(history: &LocalHistory, path: &Path) -> Vec<Vec<u8>> {
        history.revisions(path).unwrap().iter().map(|revision| revision.read().unwrap()).collect()
    }

    #[test]
    fn records_initial_and_unsaved_states_and_survives_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = file("main.rs");
        {
            let history = LocalHistory::new(directory.path().to_owned());
            history.record(&path, b"initial", 10).unwrap();
            history.record(&path, b"unsaved edit", 20).unwrap();
            history.record(&path, b"another unsaved edit", 30).unwrap();
        }
        let history = LocalHistory::new(directory.path().to_owned());
        assert_eq!(contents(&history, &path), vec![b"initial".to_vec(), b"unsaved edit".to_vec(), b"another unsaved edit".to_vec()]);
        assert_eq!(history.revisions(&path).unwrap().iter().map(|revision| revision.timestamp_nanos).collect::<Vec<_>>(), vec![10, 20, 30]);
    }

    #[test]
    fn skips_only_consecutive_duplicates_and_keeps_reverts() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        for (timestamp, content) in [(1, b"A"), (2, b"A"), (3, b"B"), (4, b"A")] {
            history.record(&path, content, timestamp).unwrap();
        }
        assert_eq!(contents(&history, &path), vec![b"A".to_vec(), b"B".to_vec(), b"A".to_vec()]);
    }

    #[test]
    fn separates_paths_and_preserves_exact_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("a/main.rs");
        let b = file("b/main.rs");
        history.record(&a, "кириллица\r\n".as_bytes(), 1).unwrap();
        history.record(&b, b"", 1).unwrap();
        assert_eq!(contents(&history, &a), vec!["кириллица\r\n".as_bytes().to_vec()]);
        assert_eq!(contents(&history, &b), vec![Vec::<u8>::new()]);
        assert!(history.revisions(&file("missing")).unwrap().is_empty());
    }

    #[test]
    fn preserves_order_when_clock_moves_backwards_or_timestamps_collide() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        for (timestamp, content) in [(100, b"A"), (100, b"B"), (90, b"C")] {
            history.record(&path, content, timestamp).unwrap();
        }
        assert_eq!(contents(&history, &path), vec![b"A".to_vec(), b"B".to_vec(), b"C".to_vec()]);
        assert_eq!(history.revisions(&path).unwrap().iter().map(|revision| revision.timestamp_nanos).collect::<Vec<_>>(), vec![100, 101, 102]);
    }

    #[test]
    fn ignores_incomplete_snapshot_files() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"A", 1).unwrap();
        let revision = history.revisions(&path).unwrap().pop().unwrap();
        std::fs::write(revision.path.parent().unwrap().join(".tmp-interrupted"), b"partial").unwrap();
        assert_eq!(contents(&history, &path), vec![b"A".to_vec()]);
    }

    #[test]
    fn flush_waits_for_all_queued_revisions() {
        let directory = tempfile::tempdir().unwrap();
        let writer = HistoryWriter::new(LocalHistory::new(directory.path().to_owned())).unwrap();
        let path = file("main.rs");
        for text in ["before", "after"] {
            let buffer = text::Buffer::new(
                text::ReplicaId::LOCAL,
                text::BufferId::new(1).unwrap(),
                text,
            );
            writer.record(path.clone(), buffer.into_snapshot());
        }
        futures::executor::block_on(writer.flush()).unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        assert_eq!(contents(&history, &path), vec![b"before".to_vec(), b"after".to_vec()]);
    }

    #[test]
    fn opening_history_does_not_create_recursive_snapshots() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = directory.path().join("some.snapshot");
        history.record(&path, b"snapshot", 1).unwrap();
        assert!(history.revisions(&path).unwrap().is_empty());
    }

    #[test]
    fn reports_storage_failure() {
        let directory = tempfile::tempdir().unwrap();
        let invalid_root = directory.path().join("not-a-directory");
        std::fs::write(&invalid_root, b"file").unwrap();
        let history = LocalHistory::new(invalid_root);
        assert!(history.record(&file("a"), b"A", 1).is_err());
    }
    #[test]
    fn directory_timeline_and_point_in_time_include_nested_files_only() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("src/a.rs");
        let b = file("src/nested/b.rs");
        let outside = file("src-other/c.rs");
        history.record(&a, b"a1", 10).unwrap();
        history.record(&b, b"b1", 20).unwrap();
        history.record(&outside, b"outside", 25).unwrap();
        history.record(&a, b"a2", 30).unwrap();
        history.record_deleted(&b, 40).unwrap();
        let scope = file("src");
        let timeline = history.timeline(&scope).unwrap();
        assert_eq!(timeline.iter().map(|e| e.revision.timestamp_nanos).collect::<Vec<_>>(), vec![40, 30, 20, 10]);
        let at = history.state_at(&scope, 25).unwrap();
        assert_eq!(at.len(), 2);
        assert_eq!(at[&a].read().unwrap(), b"a1");
        assert_eq!(at[&b].read().unwrap(), b"b1");
        let at = history.state_at(&scope, 40).unwrap();
        assert_eq!(at.len(), 1);
        assert_eq!(at[&a].read().unwrap(), b"a2");
        assert!(history.state_at(&scope, 9).unwrap().is_empty());
    }

    #[test]
    fn deletion_is_distinct_from_empty_and_recreation() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"", 1).unwrap();
        history.record_deleted(&path, 2).unwrap();
        history.record_deleted(&path, 3).unwrap();
        history.record(&path, b"", 4).unwrap();
        let revisions = history.revisions(&path).unwrap();
        assert_eq!(revisions.len(), 3);
        assert!(!revisions[0].is_deleted());
        assert!(revisions[1].is_deleted());
        assert!(revisions[1].read().is_err());
        assert_eq!(revisions[2].read().unwrap(), b"");
    }

    #[test]
    fn detects_corrupted_snapshot_before_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"original", 1).unwrap();
        let revision = history.revisions(&path).unwrap().pop().unwrap();
        fs::write(revision.path(), b"corrupted").unwrap();
        assert_eq!(revision.read().unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(history.record(&path, b"next", 2).is_err());
        assert!(history.export_at(&path, 1, directory.path()).is_err());
    }

    #[test]
    fn exports_point_in_time_without_mutating_sources() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().join("history"));
        let scope = directory.path().join("project");
        fs::create_dir_all(scope.join("nested")).unwrap();
        let a = scope.join("a");
        let b = scope.join("nested/b");
        fs::write(&a, b"live").unwrap();
        history.record(&a, b"old", 1).unwrap();
        history.record(&b, b"deleted now", 2).unwrap();
        history.record_deleted(&b, 3).unwrap();
        let export = history.export_at(&scope, 2, directory.path()).unwrap();
        assert_eq!(fs::read(export.join("a")).unwrap(), b"old");
        assert_eq!(fs::read(export.join("nested/b")).unwrap(), b"deleted now");
        assert_eq!(fs::read(&a).unwrap(), b"live");
        let export = history.export_at(&scope, 3, directory.path()).unwrap();
        assert!(!export.join("nested/b").exists());
    }

    #[test]
    fn concurrent_writers_preserve_every_distinct_revision() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        std::thread::scope(|scope| {
            for i in 0..12 {
                let history = &history;
                let path = &path;
                scope.spawn(move || history.record(path, &[i], 1).unwrap());
            }
        });
        let revisions = history.revisions(&path).unwrap();
        assert_eq!(revisions.len(), 12);
        let mut bytes = revisions.iter().map(|r| r.read().unwrap()[0]).collect::<Vec<_>>();
        bytes.sort();
        assert_eq!(bytes, (0..12).collect::<Vec<_>>());
    }

    #[test]
    fn legacy_snapshots_are_still_visible() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        let bucket = history.directory_for(&path);
        fs::create_dir_all(&bucket).unwrap();
        fs::write(bucket.join("source-path"), path.to_str().unwrap()).unwrap();
        fs::write(bucket.join("000000000000000000000000000000000000001.snapshot"), b"legacy").unwrap();
        assert_eq!(history.timeline(&path).unwrap()[0].revision.read().unwrap(), b"legacy");
    }

}
