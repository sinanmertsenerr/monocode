//! Immutable, per-message visual snapshots. Only trusted native code gets a
//! handle. The key never becomes a path and no bytes are returned to QuickJS.
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex, Weak,
    },
};

const FOLDER: &str = "visuals-v1";
const MAX_BYTES: usize = 12 * 1024 * 1024;
const MAX_FILES: usize = 2048;
const MAX_THREAD: u64 = 256 * 1024 * 1024;
const HEADER: usize = 32;

// Background capture, transcript and lightbox may independently acquire the
// same conversation. Only live handles hold a strong reference. Deletion
// detaches the entire generation, even before its first write.
static LIVE: LazyLock<Mutex<HashMap<PathBuf, Weak<Lease>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Default)]
struct Lease {
    writer: Mutex<()>,
    deleted: AtomicBool,
    initialized: AtomicBool,
    // A rollback only needs to revoke work that still holds a message handle.
    messages: Mutex<HashMap<u64, Weak<AtomicBool>>>,
}

#[derive(Clone, Debug)]
pub struct Archive {
    directory: Arc<PathBuf>,
    lease: Arc<Lease>,
    stamp: Option<(u64, Arc<AtomicBool>)>,
    namespace: [u8; 32],
}

impl PartialEq for Archive {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.lease, &other.lease) && self.namespace == other.namespace
    }
}
impl Eq for Archive {}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

impl Archive {
    /// Use Store::visual_archive for a session. This lower-level constructor
    /// takes only a trusted thread directory, never a path from a document.
    pub fn new(thread: PathBuf) -> Self {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let lease = live
            .get(&thread)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                live.retain(|_, entry| entry.strong_count() > 0);
                let lease = Arc::new(Lease::default());
                live.insert(thread.clone(), Arc::downgrade(&lease));
                lease
            });
        Self {
            directory: Arc::new(thread.join(FOLDER)),
            lease,
            stamp: None,
            namespace: [0; 32],
        }
    }

    /// Both committed deletion and startup orphan cleanup use the same
    /// write barrier. No archive or database lock is needed by the decoder.
    pub(crate) fn remove_thread(thread: &Path) -> io::Result<()> {
        let current = Self::new(thread.to_owned());
        let _writer = current
            .lease
            .writer
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if current.lease.deleted.swap(true, Ordering::AcqRel) {
            return Err(io::ErrorKind::NotFound.into());
        }
        // Do not follow a substituted .threads root into unrelated storage.
        let root = thread.parent().ok_or_else(invalid)?;
        let result = match root.symlink_metadata() {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(thread),
            Ok(_) => Err(invalid()),
            Err(error) => Err(error),
        };
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(thread);
        result
    }

    fn active(&self) -> bool {
        !self.lease.deleted.load(Ordering::Acquire)
            && !self
                .stamp
                .as_ref()
                .is_some_and(|(_, flag)| flag.load(Ordering::Acquire))
    }

    pub fn message(&self, id: &str) -> Self {
        let stamp = match id.rsplit_once('/') {
            Some((name, at))
                if matches!(name, "answer" | "photo") || name.starts_with("visual/") =>
            {
                at.parse::<u64>().ok()
            }
            _ => None,
        };
        let stamp = stamp.map(|at| {
            let mut live = self
                .lease
                .messages
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let flag = live.get(&at).and_then(Weak::upgrade).unwrap_or_else(|| {
                if live.len() >= MAX_FILES {
                    live.retain(|_, entry| entry.strong_count() > 0);
                }
                let flag = Arc::new(AtomicBool::new(false));
                live.insert(at, Arc::downgrade(&flag));
                flag
            });
            (at, flag)
        });
        Self {
            namespace: Sha256::digest(id.as_bytes()).into(),
            stamp,
            ..self.clone()
        }
    }

    pub fn visual(&self, id: &str, sent_at: Option<u64>) -> Self {
        self.message(&format!("visual/{id}/{}", sent_at.unwrap_or_default()))
    }

    pub fn row(&self, sent_at: u64) -> Self {
        self.message(&format!("answer/{sent_at}"))
    }

    pub fn photo(&self, sent_at: u64) -> Self {
        self.message(&format!("photo/{sent_at}"))
    }

    // One opaque prefix groups all pages, themes and views of a message.
    // The old digest remains the full key, including its original namespace.
    fn prefix(at: u64) -> String {
        format!("{:x}", Sha256::digest(at.to_le_bytes()))[..32].to_owned()
    }

    fn file(&self, parts: &[&str]) -> PathBuf {
        let mut hash = Sha256::new();
        hash.update(self.namespace);
        for part in parts {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        let name = format!("{:x}.view", hash.finalize());
        if let Some((at, _)) = &self.stamp {
            return self.directory.join(format!("{}-{name}", Self::prefix(*at)));
        }
        self.directory.join(name)
    }

    // Older v1 entries have only the key digest. Keep them immutable and
    // readable, but never guess which turn they belong to during cleanup.
    fn locate(&self, key: &[&str]) -> io::Result<(PathBuf, Option<fs::Metadata>)> {
        let path = self.file(key);
        let metadata = |path: &Path| match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => Ok(Some(meta)),
            Ok(_) => Err(invalid()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        };
        if let Some(meta) = metadata(&path)? {
            return Ok((path, Some(meta)));
        }
        if let Some((_, name)) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once('-'))
        {
            let legacy = self.directory.join(name);
            if let Some(meta) = metadata(&legacy)? {
                return Ok((legacy, Some(meta)));
            }
        }
        Ok((path, None))
    }

    /// After a committed edit only. Preserve every ambiguous timestamp and
    /// avoid reading file bodies or parsing program source under the store lock.
    pub(crate) fn discard(
        &self,
        retained: impl IntoIterator<Item = u64>,
        removed: impl IntoIterator<Item = u64>,
    ) -> io::Result<()> {
        let mut times: HashSet<_> = removed.into_iter().take(MAX_FILES).collect();
        for at in retained {
            times.remove(&at);
            if times.is_empty() {
                return Ok(());
            }
        }
        if times.is_empty() {
            return Ok(());
        }
        let prefixes: HashSet<_> = times.iter().copied().map(Self::prefix).collect();
        let _writer = self.lease.writer.lock().unwrap_or_else(|e| e.into_inner());
        {
            let live = self
                .lease
                .messages
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for at in times {
                if let Some(flag) = live.get(&at).and_then(Weak::upgrade) {
                    flag.store(true, Ordering::Release);
                }
            }
        }
        if !self.active() || !self.check_directory(false)? {
            return Ok(());
        }
        for entry in fs::read_dir(self.directory.as_path())?.take(MAX_FILES) {
            let entry = entry?;
            let name = entry.file_name();
            let Some((prefix, digest)) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".view"))
                .and_then(|s| s.split_once('-'))
            else {
                continue;
            };
            if prefixes.contains(prefix)
                && digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_hexdigit())
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    // The database directory is trusted. Its .threads, session and snapshot
    // subdirectories must be real directories, including on a cold reopen.
    fn check_directory(&self, create: bool) -> io::Result<bool> {
        let thread = self.directory.parent().ok_or_else(invalid)?;
        let root = thread.parent().ok_or_else(invalid)?;
        for path in [root, thread, self.directory.as_path()] {
            if create {
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                if let Err(error) = builder.create(path) {
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                }
            }
            match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                _ => return Err(invalid()),
            }
        }
        self.lease.initialized.store(true, Ordering::Release);
        Ok(true)
    }

    pub fn read(&self, key: &[&str]) -> io::Result<Option<Vec<u8>>> {
        if !self.active() || !self.check_directory(false)? {
            return Ok(None);
        }
        let (path, Some(meta)) = self.locate(key)? else {
            return Ok(None);
        };
        if meta.len() > MAX_BYTES as u64 {
            return Err(invalid());
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut stored = Vec::new();
        options
            .open(&path)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut stored)?;
        if stored.len() <= HEADER || stored.len() > MAX_BYTES {
            return Err(invalid());
        }
        let (sum, data) = stored.split_at(HEADER);
        if Sha256::digest(data)[..] != *sum {
            return Err(invalid());
        }
        let decoded = zstd::bulk::decompress(data, MAX_BYTES)?;
        if decoded.is_empty() {
            return Err(invalid());
        }
        Ok(self.active().then_some(decoded))
    }

    /// Keep the first display for each version, even if a build reuses a
    /// filename. Never evict older messages to accommodate a new one.
    pub fn save(&self, key: &[&str], bytes: &[u8]) -> io::Result<()> {
        if !self.active() || bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(invalid());
        }
        let data = zstd::bulk::compress(bytes, 2)?;
        let size = data.len() + HEADER;
        if size > MAX_BYTES {
            return Err(invalid());
        }
        let _guard = self.lease.writer.lock().unwrap_or_else(|e| e.into_inner());
        // Another process may have removed the session since our last read.
        // A live lease can initialize the archive only once.
        let create = !self.lease.initialized.load(Ordering::Acquire);
        if !self.active() || !self.check_directory(create)? {
            return Err(invalid());
        }
        let (path, existing) = self.locate(key)?;
        if existing.is_some() {
            return Ok(());
        }
        let mut total = size as u64;
        for (i, entry) in fs::read_dir(self.directory.as_path())?.enumerate() {
            total = total.saturating_add(entry?.metadata()?.len());
            if i + 1 >= MAX_FILES || total > MAX_THREAD {
                return Err(io::Error::other("Visual archive full"));
            }
        }
        let mut temp = tempfile::NamedTempFile::new_in(self.directory.as_path())?;
        temp.write_all(&Sha256::digest(&data))?;
        temp.write_all(&data)?;
        temp.as_file().sync_data()?;
        match temp.persist_noclobber(path) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error.error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(root: &Path) -> PathBuf {
        root.join("app.db.threads").join("session")
    }

    #[test]
    fn deletion_before_first_save_revokes_independent_and_derived_handles() {
        let dir = tempfile::tempdir().unwrap();
        let thread = folder(dir.path());
        let ui = Archive::new(thread.clone());
        let queued = Archive::new(thread.clone()).visual("scene", Some(42));
        let key = ["render.png"];
        assert_eq!(
            Archive::remove_thread(&thread).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(queued.save(&key, b"stale").is_err());
        assert!(ui.photo(23).save(&key, b"stale").is_err());
        assert!(!thread.exists());

        // An ID can be allocated again. An old grant must not see the new session.
        let fresh = Archive::new(thread).visual("scene", Some(42));
        fresh.save(&key, b"new").unwrap();
        assert_eq!(queued.read(&key).unwrap(), None);
        assert!(ui.row(77).save(&key, b"stale").is_err());
        assert_eq!(fresh.read(&key).unwrap().unwrap(), b"new");
    }

    #[test]
    fn concurrent_delete_wins_against_pending_snapshot_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let thread = folder(dir.path());
        let root = Archive::new(thread.clone());
        root.row(1).save(&["first"], b"saved").unwrap();
        let start = std::sync::Barrier::new(5);
        std::thread::scope(|s| {
            for i in 0..4 {
                let queued = Archive::new(thread.clone()).photo(i);
                let start = &start;
                s.spawn(move || {
                    start.wait();
                    let _ = queued.save(&["pending"], &[55; 4096]);
                });
            }
            start.wait();
            Archive::remove_thread(&thread).unwrap();
        });
        assert!(!thread.exists());
        assert!(root.message("retry").save(&["late"], b"stale").is_err());
        assert!(!thread.exists());
    }

    #[test]
    fn rollback_removes_all_variants_and_cancels_queued_writes_only_for_discarded_times() {
        let dir = tempfile::tempdir().unwrap();
        let thread = folder(dir.path());
        let ui = Archive::new(thread.clone());
        let worker = Archive::new(thread.clone());
        let key = ["preview"];
        let kept = worker.row(100);
        let queued = worker.visual("same", Some(201));
        kept.save(&key, b"kept").unwrap();
        ui.visual("same", Some(100))
            .save(&key, b"previous")
            .unwrap();
        ui.photo(200).save(&key, b"photo").unwrap();
        ui.row(201).save(&["page 1"], b"first page").unwrap();
        ui.row(201).save(&["page 2"], b"second page").unwrap();
        queued.save(&key, b"replaced").unwrap();
        // The prefix contains 100 too. It is not safe to delete a shared timestamp.
        ui.discard([100], [100, 200, 201]).unwrap();
        assert!(queued.save(&["late"], b"stale").is_err());
        assert_eq!(kept.read(&key).unwrap().unwrap(), b"kept");
        let reopened = Archive::new(thread.clone());
        assert_eq!(
            reopened
                .visual("same", Some(100))
                .read(&key)
                .unwrap()
                .unwrap(),
            b"previous"
        );
        assert_eq!(fs::read_dir(thread.join(FOLDER)).unwrap().count(), 2);
        reopened.row(202).save(&key, b"next turn").unwrap();
    }

    #[test]
    fn external_removal_does_not_revive_an_initialized_folder() {
        let dir = tempfile::tempdir().unwrap();
        let thread = folder(dir.path());
        let archive = Archive::new(thread.clone());
        archive.photo(12).save(&["one"], b"original").unwrap();
        fs::remove_dir_all(&thread).unwrap();
        assert!(archive.row(13).save(&["two"], b"late").is_err());
        assert!(!thread.exists());
    }

    #[test]
    fn untagged_v1_entries_stay_immutable_and_readable() {
        let dir = tempfile::tempdir().unwrap();
        let archive = Archive::new(folder(dir.path())).row(123);
        let key = ["a.png"];
        let mut old = archive.clone();
        old.stamp = None;
        old.save(&key, b"v1").unwrap();
        archive.save(&key, b"v2").unwrap();
        assert_eq!(archive.read(&key).unwrap().unwrap(), b"v1");
        assert_eq!(
            fs::read_dir(archive.directory.as_path()).unwrap().count(),
            1
        );
    }

    #[test]
    fn reopen_after_source_removal_preserves_first_view_and_distinct_turns() {
        let dir = tempfile::tempdir().unwrap();
        let name = dir.path().join("image.png");
        std::fs::write(&name, b"pixels").unwrap();
        let key = ["image.png", "1", "0"];
        let first = Archive::new(folder(dir.path())).message("first");
        assert_eq!(first.read(&key).unwrap(), None);
        first.save(&key, &std::fs::read(&name).unwrap()).unwrap();
        first.save(&key, b"changed").unwrap();
        std::fs::remove_file(name).unwrap();
        let reopened = Archive::new(folder(dir.path()));
        assert_eq!(
            reopened.message("first").read(&key).unwrap().unwrap(),
            b"pixels"
        );
        assert_eq!(reopened.message("second").read(&key).unwrap(), None);
        assert_eq!(first.read(&["image.png", "10"]).unwrap(), None);
        assert_eq!(
            std::fs::read_dir(folder(dir.path()).join(FOLDER))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn immutable_concurrent_writes_and_invalid_archive_data() {
        let dir = tempfile::tempdir().unwrap();
        let a = Archive::new(folder(dir.path())).message("test");
        let key = ["../../outside"];
        std::thread::scope(|s| {
            for byte in 1..=4 {
                let a = a.clone();
                s.spawn(move || a.save(&key, &vec![byte; 4096]).unwrap());
            }
        });
        let data = a.read(&key).unwrap().unwrap();
        assert!(data.len() == 4096 && data.iter().all(|b| *b == data[0]));
        assert!(a.save(&["empty"], &[]).is_err());
        assert!(a.save(&["huge"], &vec![0; MAX_BYTES + 1]).is_err());
        std::fs::write(a.file(&key), b"truncated").unwrap();
        assert!(a.read(&key).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn delete_never_follows_a_replaced_threads_root() {
        let dir = tempfile::tempdir().unwrap();
        let thread = folder(dir.path());
        let other = dir.path().join("other");
        fs::create_dir_all(other.join("session")).unwrap();
        std::os::unix::fs::symlink(&other, thread.parent().unwrap()).unwrap();
        let stale = Archive::new(thread.clone());
        assert!(Archive::remove_thread(&thread).is_err());
        assert!(other.join("session").exists());
        assert!(stale.row(4).save(&["test"], b"stale").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn never_follow_a_symlink_in_archive() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("other");
        std::fs::create_dir(&target).unwrap();
        let path = folder(dir.path());
        std::fs::create_dir_all(&path).unwrap();
        symlink(&target, path.join(FOLDER)).unwrap();
        let a = Archive::new(path).message("id");
        assert!(a.save(&["secret"], b"sample").is_err());
        assert!(a.read(&["secret"]).is_err());
        assert!(std::fs::read_dir(&target).unwrap().next().is_none());
    }
}
