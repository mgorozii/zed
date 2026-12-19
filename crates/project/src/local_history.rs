//! Persistent local file history for local text buffers.
//!
//! Each revision is an immutable UTF-8 snapshot, published only after the
//! contents have been written and synced. History is independent of Git.

use futures::channel::oneshot;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{OnceLock, mpsc},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub struct LocalHistory {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// Unix nanoseconds, incremented if necessary to preserve revision order.
    pub timestamp_nanos: u128,
    path: PathBuf,
    checksum: Option<String>,
    deleted: bool,
    created: bool,
    compressed: bool,
}

#[derive(Clone, Debug)]
pub struct TimelineEntry {
    pub source: PathBuf,
    pub revision: Revision,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HistoryLabel {
    pub scope: PathBuf,
    pub name: String,
    pub timestamp_nanos: u128,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HistoryMove {
    pub from: PathBuf,
    pub to: PathBuf,
    pub timestamp_nanos: u128,
}

impl HistoryLabel {}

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

#[derive(Debug)]
pub struct RecoveryPlan {
    pub restore: BTreeMap<PathBuf, Revision>,
    pub remove: Vec<PathBuf>,
    pub unknown: Vec<PathBuf>,
}

impl Revision {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_created(&self) -> bool {
        self.created
    }

    /// Compares the checksum stored in the file name, so a duplicate costs no decompression.
    fn stores(&self, digest: &str, bytes: &[u8]) -> io::Result<bool> {
        Ok(match &self.checksum {
            Some(checksum) => checksum == digest,
            None => &self.read()? == bytes,
        })
    }

    pub fn read(&self) -> io::Result<Vec<u8>> {
        if self.deleted {
            return Err(io::Error::new(io::ErrorKind::NotFound, "file was deleted"));
        }
        let bytes = if self.compressed {
            let mut file = fs::File::open(&self.path)?;
            let mut length = [0u8; 8];
            file.read_exact(&mut length)?;
            let length = u64::from_le_bytes(length);
            let limit = length
                .checked_add(1)
                .ok_or_else(|| io::Error::other("invalid compressed snapshot length"))?;
            let mut decoder = zstd::stream::read::Decoder::new(file)?.take(limit);
            let mut bytes = Vec::new();
            decoder.read_to_end(&mut bytes)?;
            if bytes.len() as u64 != length {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "compressed snapshot length mismatch",
                ));
            }
            bytes
        } else {
            fs::read(&self.path)?
        };
        if let Some(expected) = &self.checksum
            && &format!("{:x}", Sha256::digest(&bytes)) != expected
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "local history checksum mismatch",
            ));
        }
        Ok(bytes)
    }
}

impl LocalHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn default_location() -> Self {
        Self::new(paths::data_dir().join("local-history-v1"))
    }

    pub async fn flush_pending() -> io::Result<()> {
        HistoryWriter::shared()?.flush().await
    }

    /// Checkpoint live contents before a user-requested rollback.
    pub fn checkpoint(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        self.record_state(path, Some(contents), timestamp, false, true)
    }

    pub fn checkpoint_absent(&self, path: &Path) -> io::Result<()> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        self.record_state(path, None, timestamp, false, true)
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
            let Some(name) = name.to_str() else { continue };
            let (name, compressed) = name
                .strip_suffix(".zst")
                .map_or((name, false), |name| (name, true));
            let (stem, deleted, created) = if let Some(stem) = name.strip_suffix(".snapshot") {
                (stem, false, false)
            } else if let Some(stem) = name.strip_suffix(".deleted") {
                (stem, true, false)
            } else if let Some(stem) = name.strip_suffix(".created") {
                (stem, false, true)
            } else {
                continue;
            };
            let (timestamp, checksum) = match stem.split_once('-') {
                Some((timestamp, checksum))
                    if checksum.len() == 64 && checksum.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    (timestamp, Some(checksum.to_owned()))
                }
                Some(_) => continue,
                None => (stem, None), // legacy v1 snapshot
            };
            let Ok(timestamp_nanos) = timestamp.parse::<u128>() else {
                continue;
            };
            revisions.push(Revision {
                timestamp_nanos,
                path: entry.path(),
                checksum,
                deleted,
                created,
                compressed,
            });
        }
        revisions.sort_unstable_by_key(|revision| revision.timestamp_nanos);
        Ok(revisions)
    }

    fn ensure_root(&self) -> io::Result<()> {
        let existed = self.root.exists();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.root)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(&self.root)?;
        if !fs::symlink_metadata(&self.root)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid history root",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
        }
        if !existed && let Some(parent) = self.root.parent() {
            Self::sync_directory(parent)?;
        }
        Ok(())
    }

    fn lock(&self) -> io::Result<fs::File> {
        self.ensure_root()?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".writer-lock"))?;
        lock.lock()?;
        Ok(lock)
    }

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

    fn sync_directory(path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        Self::sync(&fs::File::open(path)?)?;
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    /// Persist the logical clock before publishing a revision. A crash may
    /// leave a gap, but cannot reuse a committed revision's timestamp.
    /// Must be called with the store's exclusive writer lock held.
    fn reserve_timestamp(&self, requested: u128) -> io::Result<u128> {
        let clock_path = self.root.join(".clock");
        let previous = match fs::read_to_string(&clock_path) {
            Ok(value) => value.trim().parse::<u128>().ok(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let previous = if let Some(previous) = previous {
            Some(previous)
        } else {
            // Migrate old stores and rebuild the clock from immutable revisions.
            let mut last = None::<u128>;
            for bucket in fs::read_dir(&self.root)? {
                let bucket = bucket?;
                if !bucket.file_type()?.is_dir() {
                    continue;
                }
                for entry in fs::read_dir(bucket.path())? {
                    let entry = entry?;
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else {
                        continue;
                    };
                    let name = name.strip_suffix(".zst").unwrap_or(name);
                    let Some(stem) = name
                        .strip_suffix(".snapshot")
                        .or_else(|| name.strip_suffix(".deleted"))
                        .or_else(|| name.strip_suffix(".created"))
                        .or_else(|| name.strip_suffix(".label"))
                        .or_else(|| name.strip_suffix(".move"))
                    else {
                        continue;
                    };
                    let timestamp = stem
                        .split_once('-')
                        .map_or(stem, |(timestamp, _)| timestamp);
                    if let Ok(timestamp) = timestamp.parse::<u128>() {
                        last = Some(last.map_or(timestamp, |last| last.max(timestamp)));
                    }
                }
            }
            last
        };
        let timestamp = match previous {
            Some(previous) => requested.max(
                previous
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("local history clock overflow"))?,
            ),
            None => requested,
        };
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        write!(temporary, "{timestamp}")?;
        Self::sync(temporary.as_file())?;
        temporary
            .persist(&clock_path)
            .map_err(|error| error.error)?;
        Self::sync_directory(&self.root)?;
        Ok(timestamp)
    }

    pub fn record(&self, path: &Path, contents: &[u8], timestamp_nanos: u128) -> io::Result<()> {
        self.record_state(path, Some(contents), timestamp_nanos, false, false)
    }

    pub fn record_deleted(&self, path: &Path, timestamp_nanos: u128) -> io::Result<()> {
        self.record_state(path, None, timestamp_nanos, false, false)
    }

    pub fn record_created(
        &self,
        path: &Path,
        contents: &[u8],
        timestamp_nanos: u128,
    ) -> io::Result<()> {
        self.record_state(path, Some(contents), timestamp_nanos, true, false)
    }

    fn record_state(
        &self,
        path: &Path,
        contents: Option<&[u8]>,
        timestamp_nanos: u128,
        created: bool,
        force: bool,
    ) -> io::Result<()> {
        let contents = contents.map(without_byte_order_mark);
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "history requires a normalized absolute path",
            ));
        }
        if path.starts_with(&self.root) {
            return Ok(());
        }
        let source = path.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 path is unsupported")
        })?;
        let _lock = self.lock()?;
        if !force && self.retention_days()? == Some(0) {
            return Ok(());
        }
        let directory = self.directory_for(path);
        if contents.is_none() && !directory.exists() {
            return Ok(());
        }
        let new_bucket = !directory.exists();
        fs::create_dir_all(&directory)?;
        if !fs::symlink_metadata(&directory)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid history bucket",
            ));
        }
        let source_path = directory.join("source-path");
        if !source_path.exists() {
            let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
            temporary.write_all(source.as_bytes())?;
            Self::sync(temporary.as_file())?;
            temporary
                .persist_noclobber(&source_path)
                .map_err(|error| error.error)?;
            Self::sync_directory(&directory)?;
        } else if fs::read(&source_path)? != source.as_bytes() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "history source path mismatch",
            ));
        }
        if new_bucket {
            Self::sync_directory(&self.root)?;
        }

        let bytes = contents.unwrap_or_default();
        let digest = format!("{:x}", Sha256::digest(bytes));
        let revisions = self.revisions(path)?;
        let mut timestamp = timestamp_nanos;
        if let Some(previous) = revisions.last() {
            let duplicate = match contents {
                Some(bytes) => !previous.deleted && previous.stores(&digest, bytes)?,
                None => previous.deleted,
            };
            if duplicate {
                return Ok(());
            }
            timestamp = timestamp.max(
                previous
                    .timestamp_nanos
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("local history timestamp overflow"))?,
            );
        } else if contents.is_none() {
            return Ok(());
        }
        let timestamp = self.reserve_timestamp(timestamp)?;
        let extension = if created {
            "created"
        } else if contents.is_some() {
            "snapshot"
        } else {
            "deleted"
        };
        // Compress independent snapshots only when it reduces storage. The
        // original checksum remains authoritative and old raw snapshots work.
        let compressed = if bytes.len() >= 512 {
            let compressed = zstd::bulk::compress(bytes, 1)?;
            (compressed.len() + 8 < bytes.len()).then_some(compressed)
        } else {
            None
        };
        let suffix = if compressed.is_some() { ".zst" } else { "" };
        let destination = directory.join(format!("{timestamp:039}-{digest}.{extension}{suffix}"));
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
        if let Some(compressed) = compressed {
            temporary.write_all(&(bytes.len() as u64).to_le_bytes())?;
            temporary.write_all(&compressed)?;
        } else {
            temporary.write_all(bytes)?;
        }
        Self::sync(temporary.as_file())?;
        temporary
            .persist_noclobber(&destination)
            .map_err(|error| error.error)?;
        Self::sync_directory(&directory)?;
        Ok(())
    }

    /// None means unlimited retention; zero disables automatic capture
    /// without destroying existing history. Explicit recovery backups remain
    /// enabled even when automatic capture is disabled.
    pub fn retention_days(&self) -> io::Result<Option<u32>> {
        match fs::read_to_string(self.root.join(".retention")) {
            Ok(value) if value.trim() == "unlimited" => Ok(None),
            Ok(value) => value
                .trim()
                .parse::<u32>()
                .map(Some)
                .map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(Some(DEFAULT_RETENTION_DAYS))
            }
            Err(error) => Err(error),
        }
    }

    pub fn set_retention_days(&self, days: Option<u32>) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        let value = days.map_or_else(|| "unlimited".to_owned(), |days| days.to_string());
        temporary.write_all(value.as_bytes())?;
        Self::sync(temporary.as_file())?;
        temporary
            .persist(self.root.join(".retention"))
            .map_err(|error| error.error)?;
        Self::sync_directory(&self.root)
    }

    /// Keep the latest revision preceding the cutoff as a per-file anchor,
    /// so all timestamps at and after the cutoff remain reconstructible.
    pub fn prune_before(&self, cutoff: u128) -> io::Result<usize> {
        let _lock = self.lock()?;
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
        let labels = self.expired_labels(cutoff)?;
        if !labels.is_empty() {
            for label in &labels {
                fs::remove_file(label)?;
                removed += 1;
            }
            Self::sync_directory(&self.root.join(".labels"))?;
        }
        Ok(removed)
    }

    /// Label files older than the cutoff. A file with another name is not a label.
    fn expired_labels(&self, cutoff: u128) -> io::Result<Vec<PathBuf>> {
        let entries = match fs::read_dir(self.root.join(".labels")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut expired = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let expired_at = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".label"))
                .and_then(|name| name.split_once('-'))
                .and_then(|(timestamp, _)| timestamp.parse::<u128>().ok());
            if expired_at.is_some_and(|timestamp| timestamp < cutoff) {
                expired.push(entry.path());
            }
        }
        Ok(expired)
    }

    /// What `prune_before` would remove, for a confirmation: revisions and labels.
    pub fn count_before(&self, cutoff: u128) -> io::Result<(usize, usize)> {
        let _lock = self.lock()?;
        let mut expired = 0;
        for source in self.tracked_sources()? {
            expired += self.expired_revisions(&source, cutoff)?.len();
        }
        Ok((expired, self.expired_labels(cutoff)?.len()))
    }

    pub fn prune_expired(&self) -> io::Result<usize> {
        let Some(days) = self.retention_days()?.filter(|days| *days > 0) else {
            return Ok(0);
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let cutoff = now.saturating_sub(u128::from(days) * 86_400_000_000_000);
        self.prune_before(cutoff)
    }

    /// Persist a named marker in the same logical clock as file revisions.
    pub fn put_label_at(
        &self,
        scope: &Path,
        name: &str,
        timestamp: u128,
    ) -> io::Result<HistoryLabel> {
        let name = name.trim();
        if name.is_empty()
            || name.len() > 1024
            || !scope.is_absolute()
            || scope.starts_with(&self.root)
            || scope
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid history label",
            ));
        }
        let _lock = self.lock()?;
        let timestamp_nanos = self.reserve_timestamp(timestamp)?;
        let label = HistoryLabel {
            scope: scope.to_owned(),
            name: name.to_owned(),
            timestamp_nanos,
        };
        let directory = self.root.join(".labels");
        fs::create_dir_all(&directory)?;
        let bytes = serde_json::to_vec(&label).map_err(io::Error::other)?;
        let digest = Sha256::digest(&bytes);
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
        temporary.write_all(&bytes)?;
        Self::sync(temporary.as_file())?;
        temporary
            .persist_noclobber(directory.join(format!("{timestamp_nanos:039}-{digest:x}.label")))
            .map_err(|error| error.error)?;
        Self::sync_directory(&directory)?;
        Self::sync_directory(&self.root)?;
        Ok(label)
    }

    pub async fn put_label(scope: PathBuf, name: String) -> io::Result<HistoryLabel> {
        HistoryWriter::shared()?.label(scope, name).await
    }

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

    /// Record a successful project rename/move. Prefix mapping also links
    /// descendant histories when a directory is renamed.
    pub fn record_move_at(&self, from: &Path, to: &Path, timestamp: u128) -> io::Result<()> {
        if from == to {
            return Ok(());
        }
        for path in [from, to] {
            if !path.is_absolute()
                || path.starts_with(&self.root)
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid move path",
                ));
            }
        }
        let _lock = self.lock()?;
        if self.retention_days()? == Some(0) {
            return Ok(());
        }
        let timestamp_nanos = self.reserve_timestamp(timestamp)?;
        let movement = HistoryMove {
            from: from.to_owned(),
            to: to.to_owned(),
            timestamp_nanos,
        };
        let directory = self.root.join(".moves");
        fs::create_dir_all(&directory)?;
        let bytes = serde_json::to_vec(&movement).map_err(io::Error::other)?;
        let digest = Sha256::digest(&bytes);
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
        temporary.write_all(&bytes)?;
        Self::sync(temporary.as_file())?;
        temporary
            .persist_noclobber(directory.join(format!("{timestamp_nanos:039}-{digest:x}.move")))
            .map_err(|error| error.error)?;
        Self::sync_directory(&directory)?;
        Self::sync_directory(&self.root)?;
        Ok(())
    }

    fn moves_locked(&self) -> io::Result<Vec<HistoryMove>> {
        let mut moves = self.read_indexed::<HistoryMove>(".moves", ".move")?;
        moves.sort_unstable_by_key(|movement| std::cmp::Reverse(movement.timestamp_nanos));
        Ok(moves)
    }

    /// Reads `<timestamp>-<digest>.<extension>` records. A corrupt or unreadable
    /// record is logged and skipped: it must not hide the valid ones.
    fn read_indexed<T: Timestamped>(&self, directory: &str, extension: &str) -> io::Result<Vec<T>> {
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
            let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(extension)) else {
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

    /// Follow inbound moves backwards. A recorded delete/recreate after a
    /// move breaks lineage so a different file cannot inherit old content.
    /// Directory/PIT history continues to use the original historical paths.
    pub fn file_timeline(&self, path: &Path) -> io::Result<Vec<TimelineEntry>> {
        let _lock = self.lock()?;
        let moves = self.moves_locked()?;
        let mut current = path.to_owned();
        let mut upper = u128::MAX;
        let mut entries = Vec::new();
        loop {
            let revisions = self
                .revisions(&current)?
                .into_iter()
                .filter(|revision| revision.timestamp_nanos <= upper)
                .collect::<Vec<_>>();
            let last_live = revisions
                .iter()
                .rev()
                .find(|revision| !revision.is_deleted())
                .map(|revision| revision.timestamp_nanos);
            let prior_deletion = last_live.and_then(|last_live| {
                revisions
                    .iter()
                    .rev()
                    .find(|revision| revision.is_deleted() && revision.timestamp_nanos < last_live)
                    .map(|revision| revision.timestamp_nanos)
            });
            let inbound = moves.iter().find_map(|movement| {
                if movement.timestamp_nanos >= upper
                    || prior_deletion.is_some_and(|deleted| deleted > movement.timestamp_nanos)
                {
                    return None;
                }
                let suffix = current.strip_prefix(&movement.to).ok()?;
                let previous = if suffix.as_os_str().is_empty() {
                    movement.from.clone()
                } else {
                    movement.from.join(suffix)
                };
                Some((previous, movement.timestamp_nanos))
            });
            for revision in revisions {
                if inbound.is_some()
                    && prior_deletion.is_some_and(|deleted| revision.timestamp_nanos <= deleted)
                {
                    continue;
                }
                entries.push(TimelineEntry {
                    source: current.clone(),
                    revision,
                });
            }
            let Some((previous, timestamp)) = inbound else {
                break;
            };
            current = previous;
            upper = timestamp;
        }
        entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.revision.timestamp_nanos));
        Ok(entries)
    }

    pub fn search(&self, scope: &Path, query: &str) -> io::Result<Vec<TimelineEntry>> {
        let mut matches = Vec::new();
        for entry in self.timeline(scope)? {
            if entry.revision.is_deleted() {
                continue;
            }
            if query.is_empty()
                || String::from_utf8(entry.revision.read()?).is_ok_and(|text| text.contains(query))
            {
                matches.push(entry);
            }
        }
        Ok(matches)
    }

    /// Build a shareable patch for two recorded scope states.
    pub fn patch_between(&self, scope: &Path, before: u128, after: u128) -> io::Result<String> {
        self.patch_between_scopes(scope, &[scope.to_owned()], before, after)
    }

    pub fn patch_between_scopes(
        &self,
        scope: &Path,
        scopes: &[PathBuf],
        before: u128,
        after: u128,
    ) -> io::Result<String> {
        let before = self.state_at_scopes(scopes, before)?;
        let after = self.state_at_scopes(scopes, after)?;
        self.patch_states(scope, before, after)
    }

    pub fn patch_states(
        &self,
        scope: &Path,
        before: BTreeMap<PathBuf, Revision>,
        after: BTreeMap<PathBuf, Revision>,
    ) -> io::Result<String> {
        let paths = before
            .keys()
            .chain(after.keys())
            .collect::<std::collections::BTreeSet<_>>();
        let mut patch = String::new();
        for path in paths {
            let relative = path.strip_prefix(scope).map_err(io::Error::other)?;
            let relative = if relative.as_os_str().is_empty() {
                Path::new(
                    path.file_name()
                        .ok_or_else(|| io::Error::other("invalid patch filename"))?,
                )
            } else {
                relative
            };
            let name = relative
                .components()
                .map(|component| {
                    component
                        .as_os_str()
                        .to_str()
                        .ok_or_else(|| io::Error::other("non-UTF-8 patch path"))
                })
                .collect::<io::Result<Vec<_>>>()?
                .join("/");
            let old = before.get(path).map(Revision::read).transpose()?;
            let new = after.get(path).map(Revision::read).transpose()?;
            patch.push_str(&history_patch(&name, old.as_deref(), new.as_deref())?);
        }
        Ok(patch)
    }

    /// Includes the specified file or every tracked descendant of a directory.
    /// Paths are compared component-wise, so "src" never matches "src-other".
    pub fn timeline(&self, scope: &Path) -> io::Result<Vec<TimelineEntry>> {
        self.timeline_for_scopes(&[scope.to_owned()])
    }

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
    /// stays as the per-file anchor. When that anchor is a deletion, the
    /// contents before it stay too, so the file remains recoverable.
    fn expired_revisions(&self, source: &Path, cutoff: u128) -> io::Result<Vec<Revision>> {
        let revisions = self.revisions(source)?;
        let expired = revisions
            .iter()
            .take_while(|revision| revision.timestamp_nanos < cutoff)
            .count();
        let deleted = expired > 0
            && revisions
                .get(expired - 1)
                .is_some_and(|revision| revision.is_deleted());
        Ok(revisions
            .into_iter()
            .take(expired.saturating_sub(1 + usize::from(deleted)))
            .collect())
    }

    pub fn state_at(
        &self,
        scope: &Path,
        timestamp: u128,
    ) -> io::Result<BTreeMap<PathBuf, Revision>> {
        self.state_at_scopes(&[scope.to_owned()], timestamp)
    }

    pub fn state_at_scopes(
        &self,
        scopes: &[PathBuf],
        timestamp: u128,
    ) -> io::Result<BTreeMap<PathBuf, Revision>> {
        let mut states = BTreeMap::new();
        for entry in self.timeline_for_scopes(scopes)?.into_iter().rev() {
            if entry.revision.timestamp_nanos > timestamp {
                continue;
            }
            if entry.revision.deleted {
                states.remove(&entry.source);
            } else {
                states.insert(entry.source, entry.revision);
            }
        }
        Ok(states)
    }

    /// Separate known-present, known-absent and unknown paths. Initial scan
    /// observations cannot prove a path did not exist before the first snapshot.
    pub fn recovery_plan(&self, scopes: &[PathBuf], timestamp: u128) -> io::Result<RecoveryPlan> {
        let mut paths: BTreeMap<PathBuf, Vec<Revision>> = BTreeMap::new();
        for entry in self.timeline_for_scopes(scopes)?.into_iter().rev() {
            paths.entry(entry.source).or_default().push(entry.revision);
        }
        let mut plan = RecoveryPlan {
            restore: BTreeMap::new(),
            remove: Vec::new(),
            unknown: Vec::new(),
        };
        for (path, revisions) in paths {
            match revisions
                .iter()
                .rev()
                .find(|revision| revision.timestamp_nanos <= timestamp)
            {
                Some(revision) if !revision.is_deleted() => {
                    plan.restore.insert(path, revision.clone());
                }
                Some(_) => plan.remove.push(path),
                None if revisions.first().is_some_and(Revision::is_created) => {
                    plan.remove.push(path)
                }
                None => plan.unknown.push(path),
            }
        }
        Ok(plan)
    }

    /// Materialize a tracked point in time into a fresh private directory.
    /// Never overwrite live files. Failed or corrupt exports are removed.
    pub fn export_at(&self, scope: &Path, timestamp: u128, parent: &Path) -> io::Result<PathBuf> {
        self.export_scopes_at(scope, &[scope.to_owned()], timestamp, parent)
    }

    pub fn export_scopes_at(
        &self,
        scope: &Path,
        scopes: &[PathBuf],
        timestamp: u128,
        parent: &Path,
    ) -> io::Result<PathBuf> {
        let states = self.state_at_scopes(scopes, timestamp)?;
        self.export_states(scope, states, parent)
    }

    pub fn file_state_at(
        &self,
        path: &Path,
        timestamp: u128,
    ) -> io::Result<BTreeMap<PathBuf, Revision>> {
        let mut states = BTreeMap::new();
        if let Some(entry) = self
            .file_timeline(path)?
            .into_iter()
            .find(|entry| entry.revision.timestamp_nanos <= timestamp)
            && !entry.revision.is_deleted()
        {
            states.insert(path.to_owned(), entry.revision);
        }
        Ok(states)
    }

    pub fn export_states(
        &self,
        scope: &Path,
        states: BTreeMap<PathBuf, Revision>,
        parent: &Path,
    ) -> io::Result<PathBuf> {
        if states.is_empty() {
            return Err(io::Error::other(
                "Nothing was recorded at that point in time",
            ));
        }
        let temporary = tempfile::Builder::new()
            .prefix("zed-local-history-")
            .tempdir_in(parent)?;
        for (source, revision) in states {
            let mut relative = source.strip_prefix(scope).map_err(io::Error::other)?;
            if relative.as_os_str().is_empty() {
                relative = Path::new(
                    source
                        .file_name()
                        .ok_or_else(|| io::Error::other("invalid source filename"))?,
                );
            }
            if !relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid recovery path",
                ));
            }
            let destination = temporary.path().join(relative);
            fs::create_dir_all(
                destination
                    .parent()
                    .ok_or_else(|| io::Error::other("invalid recovery destination"))?,
            )?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)?;
            file.write_all(&revision.read()?)?;
            file.sync_all()?;
        }
        Ok(temporary.keep())
    }
}

/// Standard UTF-8 unified patch; absent files are distinct from empty files.
/// Quote paths using Git's C-style byte escaping for interoperable patches.
pub fn history_patch(
    name: &str,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> io::Result<String> {
    if name.is_empty()
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || name.contains('\\')
        || name.chars().any(|c| c.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid patch path",
        ));
    }
    if before == after {
        return Ok(String::new());
    }
    fn quoted(prefix: &str, name: &str) -> String {
        let path = format!("{prefix}/{name}");
        if path
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
        {
            return path;
        }
        let mut quoted = String::from("\"");
        for byte in path.bytes() {
            match byte {
                b'"' | b'\\' => {
                    quoted.push('\\');
                    quoted.push(byte as char);
                }
                0x20..=0x7e => quoted.push(byte as char),
                _ => quoted.push_str(&format!("\\{byte:03o}")),
            }
        }
        quoted.push('"');
        quoted
    }
    let old_text = std::str::from_utf8(before.unwrap_or_default()).map_err(io::Error::other)?;
    let new_text = std::str::from_utf8(after.unwrap_or_default()).map_err(io::Error::other)?;
    if old_text.contains('\0') || new_text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "binary patch unsupported",
        ));
    }
    let a = quoted("a", name);
    let b = quoted("b", name);
    let mut result = format!("diff --git {a} {b}\n");
    if before.is_none() {
        result.push_str("new file mode 100644\n");
    }
    if after.is_none() {
        result.push_str("deleted file mode 100644\n");
    }
    if old_text != new_text {
        let patch = diffy::create_patch(old_text, new_text).to_string();
        let hunks = patch
            .splitn(3, '\n')
            .nth(2)
            .ok_or_else(|| io::Error::other("invalid generated patch"))?;
        result.push_str(&format!(
            "--- {}\n+++ {}\n",
            if before.is_some() { &a } else { "/dev/null" },
            if after.is_some() { &b } else { "/dev/null" }
        ));
        result.push_str(hunks);
    }
    Ok(result)
}

/// Atomically write a patch without overwriting existing user data.
pub fn save_history_patch(destination: &Path, patch: &str) -> io::Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Patch needs a parent folder"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(patch.as_bytes())?;
    LocalHistory::sync(temporary.as_file())?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    LocalHistory::sync_directory(parent)
}

/// Check scope membership and reject symbolic links below the worktree root.
/// The caller must recheck immediately before a destructive operation.
pub fn validate_recovery_target(root: &Path, target: &Path) -> io::Result<()> {
    let relative = target.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "recovery target is outside the worktree",
        )
    })?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid recovery path",
            ));
        };
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "recovery through a symbolic link is disabled",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Read an existing regular file without treating a missing file as an empty file.
pub fn read_live_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::read(path).map(Some),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recovery target is not a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug)]
pub struct HistoryHunk {
    pub current_rows: std::ops::Range<u32>,
    pub historical_rows: std::ops::Range<u32>,
    pub current_bytes: std::ops::Range<usize>,
    pub historical_bytes: std::ops::Range<usize>,
}

/// Return line-level changes with byte ranges in both original texts.
/// No padding is inserted into the source text; UI alignment is presentation-only.
pub fn history_hunks(current: &str, historical: &str) -> Vec<HistoryHunk> {
    fn offsets(text: &str) -> Vec<usize> {
        let mut offsets = vec![0];
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            offset += line.len();
            offsets.push(offset);
        }
        offsets
    }
    let current_offsets = offsets(current);
    let historical_offsets = offsets(historical);
    language::line_diff(current, historical)
        .into_iter()
        .map(|(current_rows, historical_rows)| {
            let current_bytes = current_offsets[current_rows.start as usize]
                ..current_offsets[current_rows.end as usize];
            let historical_bytes = historical_offsets[historical_rows.start as usize]
                ..historical_offsets[historical_rows.end as usize];
            HistoryHunk {
                current_rows,
                historical_rows,
                current_bytes,
                historical_bytes,
            }
        })
        .collect()
}

/// Apply one selected historical edit only if the preview still matches.
pub fn restore_fragment(
    expected: &str,
    current: &str,
    range: std::ops::Range<usize>,
    replacement: &str,
) -> io::Result<String> {
    if expected != current {
        return Err(io::Error::other("file changed since preview"));
    }
    if range.start > range.end
        || !current.is_char_boundary(range.start)
        || !current.is_char_boundary(range.end)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid fragment range",
        ));
    }
    let mut result = current.to_owned();
    result.replace_range(range, replacement);
    Ok(result)
}

/// Largest file that is captured automatically. Checkpoints taken before a
/// recovery are never skipped.
pub const MAX_RECORDED_FILE_BYTES: u64 = 1024 * 1024;

/// Days of history kept while `.retention` does not exist yet.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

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
        match self {
            #[cfg(any(test, feature = "test-support"))]
            Self::Drain(_) => true,
            _ => false,
        }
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

    fn take(&mut self, path: &Path) -> Option<DiskObservation> {
        let index = self.queue.iter().position(|waiting| waiting.path == path)?;
        self.parked.remove(path);
        self.queue.remove(index)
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

/// Foreground commands never wait for parked observations, and a revision is
/// dropped when a newer revision of the same file is already queued, so a slow
/// disk cannot turn typing into a backlog. The one exception keeps the order of
/// a file's revisions: its parked disk state is written before an edit of it.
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
                if let HistoryCommand::Record(revision) = &command
                    && let Some(observation) = baseline.take(&revision.path)
                {
                    // The disk still holds what there was before this edit.
                    foreground.push_front(command);
                    return Some(HistoryCommand::Disk(observation));
                }
                match &command {
                    HistoryCommand::Record(revision) if superseded(revision, foreground) => {
                        continue;
                    }
                    _ => return Some(command),
                }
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

/// A leading UTF-8 byte order mark belongs to a file's encoding, not to its text. Zed keeps
/// it apart from the text of a buffer, so a revision does too. Other bytes are left alone.
fn without_byte_order_mark(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_prefix([0xef, 0xbb, 0xbf].as_slice())
        .filter(|rest| std::str::from_utf8(rest).is_ok())
        .unwrap_or(bytes)
}

/// A failure caused by one path leaves the store usable; only a store failure is remembered.
fn report_path_failure(error: io::Error, path: &Path, failure: &mut Option<io::Error>) {
    if error.kind() == io::ErrorKind::InvalidInput {
        log::warn!("Local History skipped {}: {error}", path.display());
    } else {
        log::error!(
            "Failed to record local history for {}: {error}",
            path.display()
        );
        *failure = Some(error);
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

/// The caller may have stopped waiting; that is not an error.
fn reply<T>(done: oneshot::Sender<io::Result<T>>, result: io::Result<T>) {
    if done.send(result).is_err() {
        log::debug!("Local History reply was not collected");
    }
}

fn run_command(history: &LocalHistory, command: HistoryCommand, failure: &mut Option<io::Error>) {
    match command {
        HistoryCommand::Record(revision) => {
            // The snapshot knows its byte length, so large files are rejected
            // before their text is materialized.
            if revision.snapshot.len() as u64 > MAX_RECORDED_FILE_BYTES {
                log::info!(
                    "Local History does not track files larger than \
                     {MAX_RECORDED_FILE_BYTES} bytes: {}",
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
                report_path_failure(error, &revision.path, failure);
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
        history
            .revisions(path)
            .unwrap()
            .iter()
            .map(|revision| revision.read().unwrap())
            .collect()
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
        assert_eq!(
            contents(&history, &path),
            vec![
                b"initial".to_vec(),
                b"unsaved edit".to_vec(),
                b"another unsaved edit".to_vec()
            ]
        );
        assert_eq!(
            history
                .revisions(&path)
                .unwrap()
                .iter()
                .map(|revision| revision.timestamp_nanos)
                .collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
    }

    #[test]
    fn skips_only_consecutive_duplicates_and_keeps_reverts() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        for (timestamp, content) in [(1, b"A"), (2, b"A"), (3, b"B"), (4, b"A")] {
            history.record(&path, content, timestamp).unwrap();
        }
        assert_eq!(
            contents(&history, &path),
            vec![b"A".to_vec(), b"B".to_vec(), b"A".to_vec()]
        );
    }

    #[test]
    fn separates_paths_and_preserves_exact_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("a/main.rs");
        let b = file("b/main.rs");
        history.record(&a, "кириллица\r\n".as_bytes(), 1).unwrap();
        history.record(&b, b"", 1).unwrap();
        assert_eq!(
            contents(&history, &a),
            vec!["кириллица\r\n".as_bytes().to_vec()]
        );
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
        assert_eq!(
            contents(&history, &path),
            vec![b"A".to_vec(), b"B".to_vec(), b"C".to_vec()]
        );
        assert_eq!(
            history
                .revisions(&path)
                .unwrap()
                .iter()
                .map(|revision| revision.timestamp_nanos)
                .collect::<Vec<_>>(),
            vec![100, 101, 102]
        );
    }

    #[test]
    fn ignores_incomplete_snapshot_files() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"A", 1).unwrap();
        let revision = history.revisions(&path).unwrap().pop().unwrap();
        std::fs::write(
            revision.path.parent().unwrap().join(".tmp-interrupted"),
            b"partial",
        )
        .unwrap();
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
        assert_eq!(
            contents(&history, &path),
            vec![b"before".to_vec(), b"after".to_vec()]
        );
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
        assert_eq!(
            timeline
                .iter()
                .map(|e| e.revision.timestamp_nanos)
                .collect::<Vec<_>>(),
            vec![40, 30, 20, 10]
        );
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
        assert_eq!(
            revision.read().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        // Capture goes on; the corrupt revision is reported whenever it is read.
        history.record(&path, b"next", 2).unwrap();
        let revisions = history.revisions(&path).unwrap();
        assert!(revisions[0].read().is_err());
        assert_eq!(revisions[1].read().unwrap(), b"next");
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
        let mut bytes = revisions
            .iter()
            .map(|r| r.read().unwrap()[0])
            .collect::<Vec<_>>();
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
        fs::write(
            bucket.join("000000000000000000000000000000000000001.snapshot"),
            b"legacy",
        )
        .unwrap();
        assert_eq!(
            history.timeline(&path).unwrap()[0].revision.read().unwrap(),
            b"legacy"
        );
    }

    #[test]
    fn skips_a_tampered_source_index_and_rejects_path_traversal() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("src/a");
        history.record(&path, b"old", 1).unwrap();
        fs::write(
            history.directory_for(&path).join("source-path"),
            file("elsewhere").to_str().unwrap(),
        )
        .unwrap();
        assert!(history.timeline(&file("src")).unwrap().is_empty());
        assert_eq!(history.prune_before(2).unwrap(), 0);
        assert!(history.record(&file("src/../outside"), b"bad", 2).is_err());
    }

    #[test]
    fn worker_records_closed_files_and_deletion_in_order() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("history");
        let file = directory.path().join("closed");
        let writer = HistoryWriter::new(LocalHistory::new(root.clone())).unwrap();
        fs::write(&file, b"closed file").unwrap();
        writer.record_disk(file.clone());
        futures::executor::block_on(writer.flush_all()).unwrap();
        fs::remove_file(&file).unwrap();
        writer.record_disk_deletion(file.clone());
        futures::executor::block_on(writer.flush_all()).unwrap();
        let history = LocalHistory::new(root);
        let revisions = history.revisions(&file).unwrap();
        assert_eq!(revisions.len(), 2);
        assert_eq!(revisions[0].read().unwrap(), b"closed file");
        assert!(revisions[1].is_deleted());
    }

    #[test]
    fn selected_fragment_preserves_other_edits_and_rejects_stale_preview() {
        let old = "a\nold first\ncommon\nold second\nz\n";
        let current = "a\nnew first\ncommon\nnew second\nz\n";
        let edits = language::text_diff(current, old);
        assert!(edits.len() >= 2);
        let (range, replacement) = &edits[0];
        let restored = restore_fragment(current, current, range.clone(), replacement).unwrap();
        assert!(restored.contains("old first"));
        assert!(restored.contains("new second"));
        assert!(
            restore_fragment(current, "changed externally", range.clone(), replacement).is_err()
        );
        assert!(restore_fragment("é", "é", 1..2, "x").is_err());
    }

    #[test]
    fn recovery_checkpoint_preserves_live_state() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"historic", 1).unwrap();
        history.checkpoint(&path, b"unsaved").unwrap();
        let revisions = history.revisions(&path).unwrap();
        assert_eq!(revisions[0].read().unwrap(), b"historic");
        assert_eq!(revisions[1].read().unwrap(), b"unsaved");
    }

    #[test]
    fn recovery_live_read_distinguishes_missing_empty_and_directory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        assert_eq!(read_live_file(&path).unwrap(), None);
        fs::write(&path, b"").unwrap();
        assert_eq!(read_live_file(&path).unwrap(), Some(vec![]));
        assert!(read_live_file(directory.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn recovery_rejects_symbolic_link_targets() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let link = directory.path().join("link");
        fs::write(&target, b"unchanged").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_live_file(&link).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"unchanged");
    }

    #[test]
    fn monotonic_clock_is_global_across_files_and_restarts() {
        let directory = tempfile::tempdir().unwrap();
        let a = file("a");
        let b = file("b");
        {
            let history = LocalHistory::new(directory.path().to_owned());
            history.record(&a, b"A", 100).unwrap();
            history.record(&b, b"B", 90).unwrap();
        }
        let history = LocalHistory::new(directory.path().to_owned());
        history.record(&a, b"C", 80).unwrap();
        assert_eq!(
            history
                .timeline(a.parent().unwrap())
                .unwrap()
                .iter()
                .map(|entry| entry.revision.timestamp_nanos)
                .collect::<Vec<_>>(),
            vec![102, 101, 100]
        );
        let at = history.state_at(a.parent().unwrap(), 101).unwrap();
        assert_eq!(at[&a].read().unwrap(), b"A");
        assert_eq!(at[&b].read().unwrap(), b"B");
    }

    #[test]
    fn rebuilds_global_clock_if_index_is_lost() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("a");
        let b = file("b");
        history.record(&a, b"A", 100).unwrap();
        fs::remove_file(directory.path().join(".clock")).unwrap();
        history.record(&b, b"B", 1).unwrap();
        assert_eq!(history.revisions(&b).unwrap()[0].timestamp_nanos, 101);
    }

    #[test]
    fn recovery_scope_guard_rejects_escape_and_accepts_missing_descendants() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        fs::create_dir(&root).unwrap();
        assert!(validate_recovery_target(&root, &root.join("missing/nested/file")).is_ok());
        assert!(validate_recovery_target(&root, &directory.path().join("outside")).is_err());
        assert!(validate_recovery_target(&root, &root.join("../outside")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn recovery_scope_guard_rejects_symlink_ancestors() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        let outside = directory.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("alias")).unwrap();
        assert!(validate_recovery_target(&root, &root.join("alias/new")).is_err());
        assert!(!outside.join("new").exists());
    }

    #[test]
    fn named_checkpoints_are_ordered_persistent_and_scoped() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let a = file("src/a");
        let b = file("other/b");
        let history = LocalHistory::new(root.clone());
        history.record(&a, b"before", 10).unwrap();
        let label = history
            .put_label_at(&file("src"), "Before refactor", 20)
            .unwrap();
        history.record(&a, b"after", 15).unwrap();
        history
            .put_label_at(&file("other"), "Other project", 30)
            .unwrap();
        history.record(&b, b"unrelated", 31).unwrap();
        let history = LocalHistory::new(root);
        assert_eq!(history.labels(&a).unwrap(), vec![label.clone()]);
        assert_eq!(history.labels(&file("src")).unwrap(), vec![label.clone()]);
        assert_eq!(
            history
                .state_at(&file("src"), label.timestamp_nanos)
                .unwrap()[&a]
                .read()
                .unwrap(),
            b"before"
        );
        assert!(history.put_label_at(&file("src"), "   ", 40).is_err());
    }

    #[test]
    fn content_search_matches_historical_not_only_current_versions() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("src/a");
        history
            .record(&a, "fn forgotten() {}\n".as_bytes(), 10)
            .unwrap();
        history.record(&a, b"current", 20).unwrap();
        history
            .record(&file("src-other/a"), b"forgotten", 30)
            .unwrap();
        history
            .record(&file("src/binary"), &[0xff, 0x00], 40)
            .unwrap();
        history.record_deleted(&a, 50).unwrap();
        let results = history.search(&file("src"), "forgotten").unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].source, a);
        assert_eq!(results[0].revision.timestamp_nanos, 10);
    }

    #[test]
    fn comparing_two_historical_revisions_produces_reversible_patch() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a.rs");
        history.record(&path, b"before\nlast", 10).unwrap();
        history.record(&path, b"after\nlast\n", 20).unwrap();
        let revisions = history.revisions(&path).unwrap();
        let patch = history_patch(
            "a.rs",
            Some(&revisions[0].read().unwrap()),
            Some(&revisions[1].read().unwrap()),
        )
        .unwrap();
        assert!(patch.contains("--- a/a.rs"));
        assert!(patch.contains("+++ b/a.rs"));
        assert_eq!(
            language::apply_diff_patch("before\nlast", &patch).unwrap(),
            "after\nlast\n"
        );
        assert_eq!(
            language::apply_reversed_diff_patch("after\nlast\n", &patch).unwrap(),
            "before\nlast"
        );
        assert!(history_patch("../outside", Some(b"a"), Some(b"b")).is_err());
    }

    #[test]
    fn scope_patch_includes_creations_and_deletions() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("src/a");
        let b = file("src/b");
        history.record(&a, b"old\n", 1).unwrap();
        history.record_deleted(&a, 2).unwrap();
        history.record(&b, b"new\n", 3).unwrap();
        let patch = history.patch_between(&file("src"), 1, 3).unwrap();
        assert!(patch.contains("--- a/a\n+++ /dev/null"));
        assert!(patch.contains("--- /dev/null\n+++ b/b"));
        assert!(
            history
                .patch_between(&file("src"), 3, 3)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn move_lineage_survives_rename_chain_and_directory_move() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("src/a");
        let b = file("src/b");
        let c = file("lib/b");
        history.record(&a, b"initial", 1).unwrap();
        history.record_deleted(&a, 2).unwrap();
        history.record(&b, b"renamed", 3).unwrap();
        history.record_move_at(&a, &b, 4).unwrap();
        history.record_deleted(&b, 5).unwrap();
        history.record(&c, b"moved", 6).unwrap();
        history
            .record_move_at(&file("src"), &file("lib"), 7)
            .unwrap();
        let entries = history.file_timeline(&c).unwrap();
        assert_eq!(
            entries
                .iter()
                .filter(|e| !e.revision.is_deleted())
                .map(|e| e.revision.read().unwrap())
                .collect::<Vec<_>>(),
            vec![b"moved".to_vec(), b"renamed".to_vec(), b"initial".to_vec()]
        );
        assert_eq!(
            history.state_at(&file("src"), 1).unwrap()[&a]
                .read()
                .unwrap(),
            b"initial"
        );
        assert!(history.state_at(&file("src"), 7).unwrap().is_empty());
    }

    #[test]
    fn recreated_path_does_not_inherit_unrelated_move_lineage() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("a");
        let b = file("b");
        history.record(&a, b"old identity", 1).unwrap();
        history.record_deleted(&a, 2).unwrap();
        history.record(&b, b"moved", 3).unwrap();
        history.record_move_at(&a, &b, 4).unwrap();
        history.record_deleted(&b, 5).unwrap();
        history.record(&b, b"new identity", 6).unwrap();
        assert!(
            history
                .file_timeline(&b)
                .unwrap()
                .iter()
                .all(|entry| entry.source == b)
        );
    }

    #[test]
    fn multiple_scopes_exclude_unselected_siblings_and_deduplicate_overlaps() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let a = file("src/a");
        let b = file("lib/b");
        history.record(&a, b"a", 1).unwrap();
        history.record(&b, b"b", 2).unwrap();
        history
            .record(&file("src/unselected"), b"unselected", 3)
            .unwrap();
        let scopes = vec![a.clone(), b.clone(), file("lib")];
        let entries = history.timeline_for_scopes(&scopes).unwrap();
        assert_eq!(entries.len(), 2);
        let states = history.state_at_scopes(&scopes, 3).unwrap();
        assert_eq!(states.len(), 2);
        assert!(states.contains_key(&a));
        assert!(states.contains_key(&b));
    }

    #[test]
    fn pit_plan_removes_only_paths_with_evidence_of_absence() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let keep = file("src/keep");
        let later_created = file("src/created");
        let later_discovered = file("src/discovered");
        let resurrected = file("src/resurrected");
        history.record(&keep, b"old", 1).unwrap();
        history.record(&resurrected, b"old identity", 2).unwrap();
        history.record_deleted(&resurrected, 3).unwrap();
        history.record(&keep, b"changed", 5).unwrap();
        history.record_created(&later_created, b"new", 6).unwrap();
        history
            .record(&later_discovered, b"first observed", 7)
            .unwrap();
        history
            .record_created(&resurrected, b"new identity", 8)
            .unwrap();
        let plan = history.recovery_plan(&[file("src")], 4).unwrap();
        assert_eq!(plan.restore.len(), 1);
        assert_eq!(plan.restore[&keep].read().unwrap(), b"old");
        assert_eq!(plan.remove, vec![later_created, resurrected]);
        assert_eq!(plan.unknown, vec![later_discovered]);
    }

    #[test]
    fn creation_marker_is_distinct_from_first_observation_and_survives_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = file("new");
        let root = directory.path().to_owned();
        LocalHistory::new(root.clone())
            .record_created(&path, b"", 3)
            .unwrap();
        let history = LocalHistory::new(root);
        let revisions = history.revisions(&path).unwrap();
        assert!(revisions[0].is_created());
        assert_eq!(revisions[0].read().unwrap(), b"");
        assert_eq!(
            history
                .recovery_plan(std::slice::from_ref(&path), 2)
                .unwrap()
                .remove,
            vec![path.clone()]
        );
        assert!(history.recovery_plan(&[path], 3).unwrap().remove.is_empty());
    }

    #[test]
    fn large_snapshots_are_compressed_and_verified_against_original_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("large.rs");
        let bytes = "a repeated source line\n".repeat(4096).into_bytes();
        history.record(&path, &bytes, 10).unwrap();
        let revision = history.revisions(&path).unwrap().pop().unwrap();
        assert_eq!(revision.read().unwrap(), bytes);
        assert!(fs::metadata(revision.path()).unwrap().len() < bytes.len() as u64 / 2);
        fs::write(revision.path(), b"broken compressed data").unwrap();
        assert!(revision.read().is_err());
    }

    #[test]
    fn retention_preserves_anchor_at_cutoff_and_drops_expired_labels() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("a");
        history.record(&path, b"one", 1).unwrap();
        history.record(&path, b"two", 2).unwrap();
        history.put_label_at(&path, "expired", 3).unwrap();
        history.record(&path, b"three", 4).unwrap();
        history.put_label_at(&path, "keep", 6).unwrap();
        history.record(&path, b"four", 7).unwrap();
        assert_eq!(history.prune_before(5).unwrap(), 3);
        assert_eq!(
            history
                .revisions(&path)
                .unwrap()
                .iter()
                .map(|revision| revision.timestamp_nanos)
                .collect::<Vec<_>>(),
            vec![4, 7]
        );
        assert_eq!(
            history.state_at(&path, 5).unwrap()[&path].read().unwrap(),
            b"three"
        );
        assert_eq!(history.labels(&path).unwrap()[0].name, "keep");
    }

    #[test]
    fn disabling_capture_preserves_existing_history_and_explicit_recovery_backups() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let history = LocalHistory::new(root.clone());
        let path = file("a");
        history.record(&path, b"before", 1).unwrap();
        history.set_retention_days(Some(0)).unwrap();
        let history = LocalHistory::new(root);
        assert_eq!(history.retention_days().unwrap(), Some(0));
        history.record(&path, b"disabled", 2).unwrap();
        assert_eq!(contents(&history, &path), vec![b"before".to_vec()]);
        history.checkpoint(&path, b"explicit backup").unwrap();
        assert_eq!(
            history
                .revisions(&path)
                .unwrap()
                .last()
                .unwrap()
                .read()
                .unwrap(),
            b"explicit backup"
        );
        history.set_retention_days(None).unwrap();
        assert_eq!(history.retention_days().unwrap(), None);
    }

    #[test]
    fn line_hunks_restore_complete_blocks_without_touching_other_changes() {
        let historical = "α\nold first\ncommon\ncommon2\nold second\nend";
        let current = "α\nnew first\nextra\ncommon\ncommon2\nnew second\nend\n";
        let hunks = history_hunks(current, historical);
        assert!(hunks.len() >= 2);
        let first = &hunks[0];
        let result = restore_fragment(
            current,
            current,
            first.current_bytes.clone(),
            &historical[first.historical_bytes.clone()],
        )
        .unwrap();
        assert!(result.contains("old first"));
        assert!(!result.contains("extra"));
        assert!(result.contains("new second"));
        let mut complete = current.to_owned();
        for hunk in hunks.iter().rev() {
            complete.replace_range(
                hunk.current_bytes.clone(),
                &historical[hunk.historical_bytes.clone()],
            );
        }
        assert_eq!(complete, historical);
    }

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
        let mut foreground = VecDeque::from([HistoryCommand::Drain(oneshot::channel().0)]);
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
        let oldest = PendingRevision {
            path: file("a"),
            snapshot: snapshot("oldest"),
            timestamp_nanos: 1,
        };
        let mut queued = VecDeque::from([
            revision("a", "older"),
            revision("b", "other file"),
            revision("a", "newer"),
        ]);
        assert!(superseded(&oldest, &queued));
        queued.push_front(HistoryCommand::Flush(oneshot::channel().0));
        assert!(!superseded(&oldest, &queued));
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
        let (_store, writer, history) = temporary_writer();
        let directory = tempfile::tempdir().unwrap();
        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"victim").unwrap();
        writer.record_disk(victim.clone());
        futures::executor::block_on(writer.flush_all()).unwrap();
        std::fs::remove_file(&victim).unwrap();
        // Enough parked observations to keep the worker busy after the reply.
        for index in 0..200 {
            let observed = directory.path().join(format!("observed-{index}"));
            std::fs::write(&observed, b"observed").unwrap();
            writer.record_disk(observed);
        }
        writer.record_disk_deletion(victim.clone());
        futures::executor::block_on(writer.flush()).unwrap();
        assert!(
            history
                .revisions(&victim)
                .unwrap()
                .last()
                .unwrap()
                .is_deleted()
        );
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
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/project/latin-\xff"));
        writer.record_disk_creation(odd.clone());
        writer.record(odd, snapshot("typed"));
        let label =
            futures::executor::block_on(writer.label(file("project"), "before refactor".into()))
                .unwrap();
        assert_eq!(label.name, "before refactor");
        assert_eq!(history.labels(&file("project")).unwrap().len(), 1);
        futures::executor::block_on(writer.flush()).unwrap();
    }

    #[test]
    fn writer_records_the_disk_state_before_an_edit_of_the_same_file() {
        let (_store, writer, history) = temporary_writer();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("typed");
        std::fs::write(&path, b"on disk").unwrap();
        // The worker cannot finish while the lock is held.
        let lock = history.lock().unwrap();
        writer.record_disk(path.clone());
        writer.record(path.clone(), snapshot("typed"));
        drop(lock);
        futures::executor::block_on(writer.flush_all()).unwrap();
        assert_eq!(
            contents(&history, &path),
            vec![b"on disk".to_vec(), b"typed".to_vec()]
        );
    }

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

    #[test]
    fn retention_defaults_to_thirty_days_unless_configured() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        assert_eq!(
            history.retention_days().unwrap(),
            Some(DEFAULT_RETENTION_DAYS)
        );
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
        history.put_label_at(&file("a"), "expired", 2).unwrap();
        history.put_label_at(&file("a"), "kept", 8).unwrap();
        history.record(&file("b"), b"late", 10).unwrap();
        assert_eq!(history.count_before(5).unwrap(), (2, 1));
        assert_eq!(history.prune_before(5).unwrap(), 3);
        assert_eq!(history.count_before(5).unwrap(), (0, 0));
        assert_eq!(history.labels(&file("a")).unwrap()[0].name, "kept");
    }

    #[test]
    fn retention_keeps_the_contents_of_a_deleted_file() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("gone");
        history.record(&path, b"one", 1).unwrap();
        history.record(&path, b"last", 2).unwrap();
        history.record_deleted(&path, 3).unwrap();
        assert_eq!(history.count_before(10).unwrap(), (1, 0));
        assert_eq!(history.prune_before(10).unwrap(), 1);
        let revisions = history.revisions(&path).unwrap();
        assert_eq!(
            revisions
                .iter()
                .map(|revision| revision.timestamp_nanos)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(revisions[0].read().unwrap(), b"last");
        assert_eq!(
            history.file_state_at(&path, 2).unwrap()[&path]
                .read()
                .unwrap(),
            b"last"
        );
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_a_revision() {
        let directory = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let mark = [0xef, 0xbb, 0xbf];
        let path = file("text");
        let mut with_mark = mark.to_vec();
        with_mark.extend_from_slice(b"same text");
        history.record(&path, &with_mark, 1).unwrap();
        history.record(&path, b"same text", 2).unwrap();
        assert_eq!(contents(&history, &path), vec![b"same text".to_vec()]);
        // A file that is not text keeps its bytes.
        let binary = [mark.as_slice(), &[0xff, 0x00][..]].concat();
        history.record(&file("binary"), &binary, 3).unwrap();
        assert_eq!(contents(&history, &file("binary")), vec![binary]);
    }

    #[test]
    fn exporting_a_point_with_nothing_recorded_creates_no_folder() {
        let directory = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let history = LocalHistory::new(directory.path().to_owned());
        let path = file("gone");
        history.record_deleted(&path, 1).unwrap();
        let states = history.file_state_at(&path, 1).unwrap();
        let error = history
            .export_states(&path, states, parent.path())
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Nothing was recorded at that point in time"
        );
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }
}
