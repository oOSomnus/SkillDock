use std::{
    collections::HashMap,
    fs::{File, Metadata},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Result;

use super::{DocumentSummary, hash_contents, regular_file_with_metadata, summarize_document};

const MAX_AGE: Duration = Duration::from_secs(5 * 60);

#[derive(Eq, PartialEq)]
struct Fingerprint {
    device: u64,
    inode: u64,
    len: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for Fingerprint {
    fn from(info: &Metadata) -> Self {
        Self {
            device: info.dev(),
            inode: info.ino(),
            len: info.len(),
            mode: info.mode(),
            modified: (info.mtime(), info.mtime_nsec()),
            changed: (info.ctime(), info.ctime_nsec()),
        }
    }
}

enum Contents {
    File(blake3::Hash),
    Document(Box<DocumentSummary>),
}

impl Contents {
    fn digest(&self) -> blake3::Hash {
        match self {
            Self::File(digest) => *digest,
            Self::Document(summary) => summary.revision,
        }
    }

    fn document(&self) -> Option<DocumentSummary> {
        match self {
            Self::File(_) => None,
            Self::Document(summary) => Some(summary.as_ref().clone()),
        }
    }
}

struct CachedFile {
    fingerprint: Fingerprint,
    contents: Contents,
    verified: Instant,
    seen: u64,
}

/// Reuses bytes from readable files between periodic snapshots. Paths, link
/// destinations, and file types are still visited and checked on each scan.
pub(crate) struct FileCache {
    entries: HashMap<PathBuf, CachedFile>,
    local_devices: HashMap<u64, bool>,
    scanned_at: Instant,
    generation: u64,
}

impl Default for FileCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            local_devices: HashMap::new(),
            scanned_at: Instant::now(),
            generation: 0,
        }
    }
}

impl FileCache {
    pub(crate) fn start_scan(&mut self, now: Instant) {
        self.scanned_at = now;
        self.generation = self.generation.wrapping_add(1);
        self.local_devices.clear();
    }

    pub(crate) fn finish_scan(&mut self) {
        self.entries
            .retain(|_, entry| entry.seen == self.generation);
    }

    pub(super) fn digest(
        &mut self,
        path: &Path,
        file: &mut File,
        metadata: &Metadata,
    ) -> Result<blake3::Hash> {
        self.inspect(
            path,
            file,
            metadata,
            |file| hash_contents(file, metadata.len()).map(Contents::File),
            |contents| Some(contents.digest()),
        )
    }

    /// A document already opened and checked during this scan can contribute
    /// its digest to the package without opening the same file a second time.
    pub(super) fn digest_seen_this_scan(
        &self,
        path: &Path,
        metadata: &Metadata,
    ) -> Option<blake3::Hash> {
        let cached = self.entries.get(path)?;
        (cached.seen == self.generation && cached.fingerprint == Fingerprint::from(metadata))
            .then(|| cached.contents.digest())
    }

    pub(super) fn document(&mut self, path: &Path) -> Result<DocumentSummary> {
        let (mut file, metadata) = regular_file_with_metadata(path)?;
        self.inspect(
            path,
            &mut file,
            &metadata,
            |file| {
                summarize_document(file, path).map(|summary| Contents::Document(Box::new(summary)))
            },
            Contents::document,
        )
    }

    fn inspect<T>(
        &mut self,
        path: &Path,
        file: &mut File,
        metadata: &Metadata,
        read: impl FnOnce(&mut File) -> Result<Contents>,
        select: impl Fn(&Contents) -> Option<T>,
    ) -> Result<T> {
        let fingerprint = Fingerprint::from(metadata);
        let cacheable = *self
            .local_devices
            .entry(fingerprint.device)
            .or_insert_with(|| supports_caching(file));
        if cacheable
            && let Some(entry) = self.entries.get_mut(path)
            && entry.fingerprint == fingerprint
            && self.scanned_at.duration_since(entry.verified) < MAX_AGE
            && let Some(value) = select(&entry.contents)
        {
            entry.seen = self.generation;
            return Ok(value);
        }

        self.entries.remove(path);
        let contents = read(file)?;
        let value = select(&contents).expect("inspection returns the requested contents");
        if cacheable
            && file
                .metadata()
                .is_ok_and(|after| Fingerprint::from(&after) == fingerprint)
        {
            self.entries.insert(
                path.to_owned(),
                CachedFile {
                    fingerprint,
                    contents,
                    verified: self.scanned_at,
                    seen: self.generation,
                },
            );
        }
        Ok(value)
    }
}

#[cfg(target_os = "linux")]
fn supports_caching(file: &File) -> bool {
    use rustix::fs::{FsWord, fstatfs};

    // linux/magic.h. Filesystems backed by a remote host or userspace may
    // report timestamps that do not reflect edits made outside this host.
    const EXT_SUPER_MAGIC: FsWord = 0xEF53;
    const XFS_SUPER_MAGIC: FsWord = 0x5846_5342;
    const BTRFS_SUPER_MAGIC: FsWord = 0x9123_683E_u32 as FsWord;
    fstatfs(file).is_ok_and(|info| {
        matches!(
            info.f_type,
            EXT_SUPER_MAGIC | XFS_SUPER_MAGIC | BTRFS_SUPER_MAGIC
        )
    })
}

#[cfg(not(target_os = "linux"))]
fn supports_caching(_file: &File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Seek};

    use super::*;

    #[test]
    fn reuses_recent_file_bytes_and_rechecks_on_expiry_or_unsupported_filesystem() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("file");
        fs::write(&path, "contents")?;
        let metadata = fs::metadata(&path)?;
        let mut cache = FileCache::default();
        let now = Instant::now();

        for (timestamp, supported, bytes_read) in [
            (now, true, metadata.len()),
            (now + MAX_AGE / 2, true, 0),
            (now + MAX_AGE, true, metadata.len()),
            (now + MAX_AGE, false, metadata.len()),
        ] {
            cache.start_scan(timestamp);
            cache.local_devices.insert(metadata.dev(), supported);
            let mut file = File::open(&path)?;
            assert_eq!(
                cache.digest(&path, &mut file, &metadata)?,
                blake3::hash(b"contents")
            );
            assert_eq!(file.stream_position()?, bytes_read);
            cache.finish_scan();
            assert_eq!(cache.entries.len(), usize::from(supported));
        }

        cache.start_scan(now + MAX_AGE);
        cache.local_devices.insert(metadata.dev(), true);
        cache.digest(&path, &mut File::open(&path)?, &metadata)?;
        cache.finish_scan();
        assert_eq!(cache.entries.len(), 1);
        cache.start_scan(now + MAX_AGE);
        cache.finish_scan();
        assert!(cache.entries.is_empty());
        Ok(())
    }

    #[test]
    fn a_file_changed_during_read_is_not_cached() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("file");
        fs::write(&path, "old")?;
        let (mut file, metadata) = regular_file_with_metadata(&path)?;
        let mut cache = FileCache::default();
        cache.start_scan(Instant::now());
        cache.local_devices.insert(metadata.dev(), true);
        cache.inspect(
            &path,
            &mut file,
            &metadata,
            |file| {
                fs::write(&path, "new content")?;
                Ok(Contents::File(hash_contents(file, metadata.len())?))
            },
            |contents| Some(contents.digest()),
        )?;
        cache.finish_scan();
        assert!(cache.entries.is_empty());
        Ok(())
    }
}
