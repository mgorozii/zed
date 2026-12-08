//! Persistent local file history.

use std::{io, path::{Path, PathBuf}};

pub struct LocalHistory {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub timestamp_nanos: u128,
    path: PathBuf,
}

impl Revision {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        todo!()
    }
}

impl LocalHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn revisions(&self, path: &Path) -> io::Result<Vec<Revision>> {
        todo!()
    }

    pub fn record(&self, path: &Path, contents: &[u8], timestamp_nanos: u128) -> io::Result<()> {
        todo!()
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
    fn reports_storage_failure() {
        let directory = tempfile::tempdir().unwrap();
        let invalid_root = directory.path().join("not-a-directory");
        std::fs::write(&invalid_root, b"file").unwrap();
        let history = LocalHistory::new(invalid_root);
        assert!(history.record(&file("a"), b"A", 1).is_err());
    }
}
