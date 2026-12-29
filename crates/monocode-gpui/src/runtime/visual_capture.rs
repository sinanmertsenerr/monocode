//! Snapshot delivered files even in a background chat. Only the preview worker
//! opens files. The provider tracks newly opened messages, never token prefixes.
use super::*;
use monocode_core::{
    accounts::Profile,
    composer::{self, MAX_ATTACHMENTS},
    transcript::attachments,
    visual::{
        FileView,
        preview::{Archive, Scope},
    },
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{LazyLock, Weak, mpsc},
};

pub(super) struct Capture {
    folder: Archive,
    owner: Arc<Owner>,
    project: PathBuf,
    account: Profile,
    attached: Arc<[PathBuf]>,
    scope: Arc<Scope>,
    // Indices are relative to the current run, including any accepted steers.
    seen: usize,
    open: Option<usize>,
    turn: usize,
    answer: Option<(u64, String)>,
    waiting: VecDeque<Batch>,
    skipped: usize,
}

struct Owner {
    store: Weak<Mutex<Store>>,
    id: i64,
    persisted: String,
}

impl Owner {
    fn active(&self) -> bool {
        self.store.upgrade().is_some_and(|store| {
            locked(&store)
                .is_ok_and(|db| db.resolve_existing_session_id(&self.persisted) == Some(self.id))
        })
    }
}

enum Access {
    Project(Arc<Scope>),
    ManifestPhotos,
}

struct Batch {
    owner: Arc<Owner>,
    folder: Archive,
    access: Access,
    files: Vec<FileView>,
    completed: mpsc::Sender<Report>,
}

#[derive(Default)]
struct Report {
    saved: usize,
    unavailable: usize,
}

/// Persistence and queuing a live update do not imply a visible GPUI paint.
pub(super) fn receipt(
    capture: Option<&mut Capture>,
    document: &monocode_core::visual::VisualDocument,
    at: Option<u64>,
    files: Vec<FileView>,
    wait: Duration,
) -> serde_json::Value {
    let mut receipt = serde_json::json!({
        "id": document.id, "title": document.title, "saved": true,
        "display": "pending_visible_paint",
    });
    if !files.is_empty()
        && let Some(capture) = capture
    {
        receipt["previews"] = capture.publication(&document.id, at, files, wait);
    }
    receipt
}

// A slow Quick Look extension must not block the provider or spawn a decoder
// per conversation. A queued batch holds paths and a revocable archive handle.
static WORKER: LazyLock<Option<mpsc::SyncSender<Batch>>> = LazyLock::new(|| {
    let (send, receive) = mpsc::sync_channel::<Batch>(16);
    std::thread::Builder::new()
        .name("chat-visuals".into())
        .spawn(move || {
            let renderer = gpui::SvgRenderer::new(Arc::new(crate::assets::Assets));
            while let Ok(batch) = receive.recv() {
                let mut report = Report::default();
                for file in batch.files {
                    // Check after queueing. Deletion during decoding invalidates
                    // the original archive handle in core. Never reopen it here.
                    if !batch.owner.active() {
                        report.unavailable += 1;
                        continue;
                    }
                    let photo;
                    let scope = match &batch.access {
                        Access::Project(scope) => scope.as_ref(),
                        Access::ManifestPhotos => {
                            photo = Scope::photo(Path::new(&file.path));
                            &photo
                        }
                    };
                    if crate::visuals::capture_file(file, scope, &batch.folder, &renderer) {
                        report.saved += 1;
                    } else {
                        report.unavailable += 1;
                    }
                }
                let _ = batch.completed.send(report);
            }
        })
        .ok()?;
    Some(send)
});

impl Capture {
    pub(super) fn new(store: &Database, id: i64, request: &Request) -> Option<Self> {
        let (persisted, folder) = {
            let db = locked(store).ok()?;
            (
                db.persisted_session_id(id).ok()?,
                db.visual_archive(id).ok()??,
            )
        };
        let project = request.cwd.clone();
        let account = request.settings.account.clone();
        Some(Self {
            folder,
            owner: Arc::new(Owner {
                store: Arc::downgrade(store),
                id,
                persisted,
            }),
            scope: Arc::new(Scope::new(&project, &account, Arc::from([]))),
            project,
            account,
            attached: Arc::from([]),
            seen: 0,
            open: None,
            turn: 0,
            answer: None,
            waiting: VecDeque::new(),
            skipped: 0,
        })
    }

    // Retry on provider heartbeats and new work. The local backlog is bounded
    // as well, and exhausted capacity is reported in the final status.
    pub(super) fn retry(&mut self) {
        if self.waiting.is_empty() {
            return;
        }
        self.skipped += dispatch(&mut self.waiting, WORKER.as_ref());
    }

    fn submit(
        &mut self,
        folder: Archive,
        access: Access,
        files: Vec<FileView>,
    ) -> Option<mpsc::Receiver<Report>> {
        if files.is_empty() {
            return None;
        }
        self.retry();
        if self.waiting.len() >= 8 {
            self.skipped += files.len();
            return None;
        }
        let (completed, rx) = mpsc::channel();
        self.waiting.push_back(Batch {
            owner: self.owner.clone(),
            folder,
            access,
            files,
            completed,
        });
        self.retry();
        Some(rx)
    }

    fn publication(
        &mut self,
        id: &str,
        at: Option<u64>,
        files: Vec<FileView>,
        wait: Duration,
    ) -> serde_json::Value {
        let count = files.len();
        let unavailable =
            || serde_json::json!({"files":count,"unavailable":count,"state":"on_view"});
        let Some(rx) = self.submit(
            self.folder.visual(id, at),
            Access::Project(self.scope.clone()),
            files,
        ) else {
            return unavailable();
        };
        // A locally queued publication cannot complete until the next retry.
        if !self.waiting.is_empty() {
            return serde_json::json!({"files":count,"state":"pending"});
        }
        match rx.recv_timeout(wait) {
            Ok(report) => {
                serde_json::json!({"files":count,"saved":report.saved,"unavailable":report.unavailable})
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                serde_json::json!({"files":count,"state":"pending"})
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => unavailable(),
        }
    }

    /// Only committed prompt rows can contribute attachments. In particular,
    /// neither a path mentioned in prose nor planned/failed steers grant access.
    fn manifest(&mut self, sent_at: Option<u64>, row: &Row) {
        if !row.first || row.role != attachments::ROLE || row.text.len() > 256 * 1024 {
            return;
        }
        let Ok(entries) = serde_json::from_str::<Vec<serde_json::Value>>(&row.text) else {
            return;
        };
        let mut attached = Vec::new();
        let mut photos = Vec::new();
        for entry in entries.iter().take(MAX_ATTACHMENTS) {
            let Some(path) = entry["path"].as_str() else {
                continue;
            };
            if !Path::new(path).is_absolute()
                || monocode_core::visual::validate_file_reference(path).is_err()
            {
                continue;
            }
            attached.push(PathBuf::from(path));
            if entry["kind"] == "image"
                && entry["mimeType"]
                    .as_str()
                    .is_some_and(|mime| mime.starts_with("image/"))
                && composer::image_mime(Path::new(path)).is_some()
            {
                photos.push(FileView {
                    path: path.to_owned(),
                    poster: None,
                    line: 1,
                });
            }
        }
        if !attached.is_empty() {
            // Match the transcript's most recent 128 real attachment grants.
            attached.extend(self.attached.iter().take(128 - attached.len()).cloned());
            self.attached = attached.into();
            self.scope = Arc::new(Scope::new(
                &self.project,
                &self.account,
                self.attached.clone(),
            ));
        }
        if let Some(at) = sent_at {
            self.submit(self.folder.photo(at), Access::ManifestPhotos, photos);
        }
    }

    /// The transcript only appends rows, except for in-place tool updates.
    /// Closing the old message before granting the next prompt's attachments
    /// also prevents later files from expanding an earlier message's scope.
    pub(super) fn advance(&mut self, rows: &[Row]) {
        for at in self.seen..rows.len() {
            if rows[at].first
                && let Some(start) = self.open.replace(at)
            {
                self.close(rows, start, at);
            }
        }
        self.seen = rows.len();
    }

    fn close(&mut self, rows: &[Row], start: usize, end: usize) {
        let row = &rows[start];
        if row.is_prompt() {
            self.turn = end;
            self.answer = None;
            if row.role == "user"
                && let Some(next) = rows.get(end)
            {
                self.manifest(row.sent_at, next);
            }
            return;
        }
        if row.role != "assistant" {
            return;
        }
        let chunks = &rows[start..end];
        if chunks.iter().all(|r| r.text.trim().is_empty()) {
            return;
        }
        self.answer = None;
        let Some(at) = row.sent_at else {
            return;
        };
        // Match file_views' input bound before joining a large streamed answer.
        let mut text = String::new();
        for chunk in chunks {
            if text.len() + chunk.text.len() > 256 * 1024 {
                return;
            }
            text.push_str(&chunk.text);
        }
        let files = crate::transcript::visuals::file_views(&text);
        if !files.is_empty() {
            self.submit(
                self.folder.row(at),
                Access::Project(self.scope.clone()),
                files,
            );
        } else if text.len() <= 64 * 1024 {
            self.answer = Some((at, text));
        }
    }

    /// Consuming the tracker makes the automatic-story pass one-shot. Always
    /// finish already delivered Markdown, but never infer an interrupted result.
    pub(super) fn finish(mut self, rows: &[Row], settled: bool) -> usize {
        let rows = &rows[..self.seen.min(rows.len())];
        if let Some(start) = self.open.take() {
            self.close(rows, start, rows.len());
        }
        if settled
            && let Some((at, text)) = self.answer.take()
            && rows[self.turn..].iter().any(|r| r.role == "tool")
            && let Some(tree) =
                crate::transcript::visuals::story(rows, self.turn, rows.len(), &text)
        {
            let mut files = Vec::new();
            tree.collect_files(&mut files);
            self.submit(
                self.folder.row(at),
                Access::Project(self.scope.clone()),
                files,
            );
        }
        self.retry();
        self.skipped + dispatch(&mut self.waiting, None)
    }
}

fn dispatch(waiting: &mut VecDeque<Batch>, worker: Option<&mpsc::SyncSender<Batch>>) -> usize {
    if let Some(worker) = worker {
        while let Some(batch) = waiting.pop_front() {
            match worker.try_send(batch) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(batch)) => {
                    waiting.push_front(batch);
                    return 0;
                }
                Err(mpsc::TrySendError::Disconnected(batch)) => {
                    waiting.push_front(batch);
                    break;
                }
            }
        }
    }
    waiting.drain(..).map(|batch| batch.files.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_retries_in_order_and_counts_unavailable_files() {
        let (tx, rx) = mpsc::sync_channel(1);
        let batch = |n| Batch {
            owner: Arc::new(Owner {
                store: Weak::new(),
                id: 1,
                persisted: "1".into(),
            }),
            folder: Archive::new(std::env::temp_dir().join("queue-test-unused")),
            access: Access::ManifestPhotos,
            files: vec![
                FileView {
                    path: "a.png".into(),
                    poster: None,
                    line: 1
                };
                n
            ],
            completed: mpsc::channel().0,
        };
        let mut waiting = VecDeque::from([batch(1), batch(2), batch(3)]);
        assert_eq!(dispatch(&mut waiting, Some(&tx)), 0);
        assert_eq!(waiting.len(), 2);
        assert_eq!(rx.try_recv().unwrap().files.len(), 1);
        assert_eq!(dispatch(&mut waiting, Some(&tx)), 0);
        assert_eq!(rx.try_recv().unwrap().files.len(), 2);
        drop(rx);
        assert_eq!(dispatch(&mut waiting, Some(&tx)), 3);
        assert!(waiting.is_empty());
    }
}
