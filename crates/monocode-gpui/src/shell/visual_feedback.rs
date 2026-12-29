//! Annotation is a user-owned draft attachment. Pin the destination when
//! opening the image and again at completion, never fall back to another tab.
use super::*;
use crate::image_lightbox::{Closed, Feedback, ImageLightbox, Open};
use monocode_core::composer::{MAX_EMBED_BYTES, validate_attachments};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const LOST: &str = "Bu görselin açıldığı sohbet artık etkin değil.";
const STORAGE: &str = "İşaretli görsel kaydedilemedi. Yeniden dene.";
const SIZE: &str = "Ekler toplam 20 MB sınırına sığmıyor.";

pub(super) struct Preview {
    pub(super) view: Entity<ImageLightbox>,
    owner: (i64, gpui::WeakEntity<Conversation>),
    _subscriptions: [Subscription; 2],
}

impl Shell {
    pub(super) fn open_image(&mut self, open: &Open, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_lightbox.is_some() {
            return;
        }
        let Some(id) = open.session else {
            return;
        };
        if !self.focus_visual_origin(id, window, cx) {
            return;
        }
        let owner = (id, self.sessions[&id].downgrade());
        let view = cx.new(|cx| ImageLightbox::new(open.clone(), window, cx));
        let close = cx.subscribe(&view, |this, view, _: &Closed, cx| {
            if this.image_lightbox.as_ref().is_some_and(|p| p.view == view) {
                this.image_lightbox = None;
                cx.notify();
            }
        });
        let add = cx.subscribe_in(&view, window, Self::draft_feedback);
        self.image_lightbox = Some(Preview {
            view,
            owner,
            _subscriptions: [close, add],
        });
        cx.notify();
    }

    pub(super) fn validate_image_owner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(preview) = &self.image_lightbox
            && self.recipient(&preview.view).is_err()
        {
            self.image_lightbox = None;
            if !self.app_view_open() {
                self.focus_active(window, cx);
            }
            cx.notify();
        }
    }

    fn recipient(&self, view: &Entity<ImageLightbox>) -> Result<Entity<Conversation>, String> {
        let (id, origin) = self
            .image_lightbox
            .as_ref()
            .filter(|preview| preview.view == *view)
            .map(|preview| &preview.owner)
            .ok_or(LOST)?;
        self.sessions
            .get(id)
            .filter(|chat| {
                self.workspace.active == Some(*id)
                    && !self.deleting.contains(id)
                    && *origin == **chat
                    && !self.app_view_open()
            })
            .cloned()
            .ok_or_else(|| LOST.into())
    }

    fn draft_feedback(
        &mut self,
        view: &Entity<ImageLightbox>,
        feedback: &Feedback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(generation) = view.read(cx).pending_feedback() else {
            return;
        };
        let view = view.clone();
        let recipient = self.recipient(&view).and_then(|chat| {
            let chat = chat.read(cx);
            Ok((chat.summary.id, chat.visual_feedback_paths(cx)?))
        });
        let (id, paths) = match recipient {
            Ok(value) => value,
            Err(msg) => {
                view.update(cx, |v, cx| v.feedback_result(Some(msg), window, cx));
                return;
            }
        };
        let store = self.store.clone();
        let feedback = feedback.clone();
        let existing = paths.clone();
        let task = cx
            .background_executor()
            .spawn(async move { create_attachment(&store, id, &existing, &feedback.png) });
        cx.spawn_in(window, async move |this, cx| {
            let file = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.image_lightbox.as_ref().is_none_or(|p| p.view != view)
                    || view.read(cx).pending_feedback() != Some(generation)
                {
                    return;
                }
                let result = file.and_then(|mut file| {
                    let chat = this.recipient(&view)?;
                    chat.update(cx, |chat, cx| {
                        chat.add_visual_feedback(&paths, &file.path, &feedback.note, window, cx)
                    })?;
                    file.accepted = true;
                    Ok(chat)
                });
                match result {
                    Ok(chat) => {
                        view.update(cx, |v, cx| v.feedback_result(None, window, cx));
                        this.dismiss_visual_stage(window, cx);
                        window.focus(&chat.read(cx).input.focus_handle(cx), cx);
                    }
                    Err(msg) => view.update(cx, |v, cx| v.feedback_result(Some(msg), window, cx)),
                }
            });
        })
        .detach();
    }
}

/// Only remove a file that this operation successfully created and the
/// composer has not accepted. Also covers tab closure during the write.
struct Pending {
    path: PathBuf,
    accepted: bool,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.accepted {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn directory(path: &Path) -> Result<(), String> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && path
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_dir()) =>
        {
            Ok(())
        }
        _ => Err(STORAGE.into()),
    }
}

fn create_attachment(
    store: &Database,
    id: i64,
    original: &[PathBuf],
    png: &[u8],
) -> Result<Pending, String> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(STORAGE.into());
    }
    if png.len() as u64 > MAX_EMBED_BYTES
        || original.len() >= monocode_core::composer::MAX_ATTACHMENTS
    {
        return Err(SIZE.into());
    }
    validate_attachments(original).map_err(|_| "Mevcut eklerden biri okunamadı.")?;
    // Serialise creation with deletion. A late export must not recreate a deleted conversation.
    let db = locked(store).map_err(|_| STORAGE)?;
    let sid = db.persisted_session_id(id).map_err(|_| LOST)?;
    if db.resolve_existing_session_id(&sid) != Some(id) {
        return Err(LOST.into());
    }
    let root = if let Some(root) = db.thread_attachments_dir(id).map_err(|_| STORAGE)? {
        let parent = root.parent().ok_or(STORAGE)?;
        directory(parent.parent().ok_or(STORAGE)?)?;
        directory(parent)?;
        directory(&root)?;
        root
    } else {
        // Ephemeral in-memory windows have no database-owned directory.
        std::env::temp_dir()
    };
    let path = root.join(format!("feedback-{}.png", monocode_core::mono::new_id()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|_| STORAGE)?;
    let pending = Pending {
        path,
        accepted: false,
    };
    drop(db);
    file.write_all(png).map_err(|_| STORAGE)?;
    drop(file);
    let mut all = original.to_vec();
    all.push(pending.path.clone());
    validate_attachments(&all).map_err(|_| SIZE)?;
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use monocode_core::store::Store;

    const PNG: &[u8] = include_bytes!("../../assets/monocode.png");

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn session() -> (Fixture, Database, i64, PathBuf) {
        let dir = Fixture(std::env::temp_dir().join(format!(
            "mono-feedback-test-{}",
            monocode_core::mono::new_id()
        )));
        fs::create_dir(&dir.0).unwrap();
        let db = Store::open(&dir.0.join("test.db")).unwrap();
        let chat = db.create("codex", "/work").unwrap().id;
        let attachments = db.thread_attachments_dir(chat).unwrap().unwrap();
        (
            dir,
            std::sync::Arc::new(std::sync::Mutex::new(db)),
            chat,
            attachments,
        )
    }

    #[test]
    fn late_or_cancelled_exports_never_resurrect_a_conversation() {
        let (_dir, db, id, root) = session();
        let draft = create_attachment(&db, id, &[], PNG).unwrap();
        assert_eq!(draft.path.parent(), Some(root.as_path()));
        assert_eq!(fs::read(&draft.path).unwrap(), PNG);
        let path = draft.path.clone();
        drop(draft);
        assert!(!path.exists());
        let mut committed = create_attachment(&db, id, &[], PNG).unwrap();
        committed.accepted = true;
        drop(committed);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        locked(&db).unwrap().delete(id).unwrap();
        assert!(create_attachment(&db, id, &[], PNG).is_err());
        assert!(!root.exists());
    }

    #[test]
    fn limits_fail_without_a_partial_attachment() {
        let (dir, db, id, root) = session();
        let full = dir.0.join("prior.png");
        fs::File::create(&full)
            .unwrap()
            .set_len(MAX_EMBED_BYTES)
            .unwrap();
        assert!(create_attachment(&db, id, &[full], PNG).is_err());
        assert!(create_attachment(&db, id, &[], b"not an image").is_err());
        assert!(create_attachment(&db, id, &vec![dir.0.join("missing"); 20], PNG).is_err());
        assert!(!root.exists() || fs::read_dir(root).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn private_copy_never_follows_a_symlinked_attachments_directory() {
        let (dir, db, id, root) = session();
        let elsewhere = dir.0.join("outside");
        fs::create_dir(&elsewhere).unwrap();
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &root).unwrap();
        assert!(create_attachment(&db, id, &[], PNG).is_err());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
