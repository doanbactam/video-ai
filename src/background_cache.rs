use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::SystemTime,
};

use anyhow::Result;
use tempfile::{TempDir, TempPath};
use tokio::fs;
use uuid::Uuid;

use crate::{media, render::Segment};

const MAX_ENTRIES: usize = 8;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
pub const DIRECTORY_PREFIX: &str = ".background-cache-";
pub const DIRECTORY_MARKER: &str = ".opencreator-background-cache";
type SeparationLock = tokio::sync::Mutex<()>;

pub struct BackgroundCache {
    directory: TempDir,
    entries: Mutex<VecDeque<Entry>>,
    in_flight: Mutex<HashMap<Key, Weak<SeparationLock>>>,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    #[cfg(unix)]
    file: (u64, u64),
    #[cfg(not(unix))]
    file: PathBuf,
    size: u64,
    modified: SystemTime,
    segment: Option<(u64, u64)>,
}

struct Entry {
    key: Key,
    stem: Arc<TempPath>,
    size: u64,
}

impl Key {
    async fn new(input: &Path, segment: Option<Segment>) -> Option<Self> {
        let metadata = fs::metadata(input).await.ok()?;
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let file = fs::canonicalize(input).await.ok()?;
        Some(Self {
            file,
            size: metadata.len(),
            modified: metadata.modified().ok()?,
            segment: segment.map(|segment| (segment.start_ms, segment.end_ms)),
        })
    }
}

impl BackgroundCache {
    pub fn new(data: &Path) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix(DIRECTORY_PREFIX)
            .tempdir_in(data)?;
        std::fs::File::create(directory.path().join(DIRECTORY_MARKER))?;
        Ok(Self {
            directory,
            entries: Mutex::new(VecDeque::new()),
            in_flight: Mutex::new(HashMap::new()),
        })
    }

    pub async fn separate(
        &self,
        input: &Path,
        work: &Path,
        segment: Option<Segment>,
    ) -> Result<Option<PathBuf>> {
        // A configured worker may depend on inputs beyond the source audio.
        if std::env::var_os("OPENCREATOR_BACKGROUND_SEPARATOR").is_some() {
            return media::separate_background(input, work, segment).await;
        }
        let Some(key) = Key::new(input, segment).await else {
            return media::separate_background(input, work, segment).await;
        };
        let lock = self.separation_lock(&key);
        let _permit = lock.lock().await;
        if let Some(stem) = self.lookup(&key) {
            let path = work.join("cached-background.wav");
            if fs::hard_link(stem.as_ref(), &path).await.is_ok() {
                return Ok(Some(path));
            }
        }
        let background = media::separate_background(input, work, segment).await?;
        if let Some(path) = &background {
            self.remember(key, path).await;
        }
        Ok(background)
    }

    fn separation_lock(&self, key: &Key) -> Arc<SeparationLock> {
        let mut active = self.in_flight.lock().unwrap();
        active.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = active.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(SeparationLock::new(()));
        active.insert(key.clone(), Arc::downgrade(&lock));
        lock
    }

    fn lookup(&self, key: &Key) -> Option<Arc<TempPath>> {
        let mut entries = self.entries.lock().unwrap();
        let position = entries.iter().position(|entry| &entry.key == key)?;
        let entry = entries.remove(position)?;
        let stem = Arc::clone(&entry.stem);
        entries.push_back(entry);
        Some(stem)
    }

    async fn remember(&self, key: Key, source: &Path) {
        let Ok(metadata) = fs::metadata(source).await else {
            return;
        };
        let size = metadata.len();
        if size > MAX_BYTES {
            return;
        }
        let path = self
            .directory
            .path()
            .join(format!("{}.wav", Uuid::new_v4()));
        let Ok(stem) = TempPath::try_from_path(&path) else {
            return;
        };
        if fs::hard_link(source, &path).await.is_err() {
            return;
        }
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|entry| entry.key != key);
        entries.push_back(Entry {
            key,
            stem: Arc::new(stem),
            size,
        });
        while entries.len() > MAX_ENTRIES
            || entries.iter().map(|entry| entry.size).sum::<u64>() > MAX_BYTES
        {
            entries.pop_front();
        }
    }
}
