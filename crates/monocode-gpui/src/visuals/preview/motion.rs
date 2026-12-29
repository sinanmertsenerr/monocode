//! A single cancellable worker per preview. Keep only one high-resolution
//! paused frame alongside a bounded clip. No file access on the paint path.
#[cfg(target_os = "macos")]
use super::playback::Poster;
use super::*;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

struct Loaded {
    clip: animation::Animation,
    #[cfg(target_os = "macos")]
    detail: Option<blender::Detail>,
}

#[derive(Default)]
pub(super) struct Motion {
    pub(super) clip: Option<animation::Animation>,
    #[cfg(target_os = "macos")]
    detail: Option<blender::Detail>,
    sharper: Option<usize>,
    pub(super) picture: Option<Content>,
    pub(super) painted: Rc<Cell<usize>>,
    pub(super) progress: Option<(usize, usize)>,
    started: Option<Instant>,
    offset: Duration,
    task: Option<Task<()>>,
    pub(super) error: Option<&'static str>,
}

impl Motion {
    pub(super) fn suspend(&mut self) -> bool {
        let mut changed = self.task.take().is_some();
        if self.started.is_some() {
            self.offset = self.elapsed();
            self.started = None;
            changed = true;
        }
        changed
    }
    pub(super) fn loading(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn bytes(&self) -> usize {
        let bytes = self.clip.as_ref().map_or(0, animation::Animation::bytes);
        #[cfg(target_os = "macos")]
        let bytes = bytes + self.detail.as_ref().map_or(0, blender::Detail::bytes);
        bytes
    }

    fn release_still(&self, cx: &mut App) {
        if self.sharper.is_some()
            && let Some(Content::Picture(image)) = &self.picture
        {
            let image = image.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }

    /// The renderer already sampled at double resolution for antialiasing.
    /// Expand one retained frame on pause or seek. A changed position evicts
    /// the old texture. Animated playback always uses the smaller atlas.
    #[cfg(target_os = "macos")]
    pub(super) fn refresh_still(&mut self, cx: &mut App) -> bool {
        let (Some(clip), Some(detail)) = (&self.clip, &self.detail) else {
            return false;
        };
        let elapsed = self.elapsed();
        let still = (self.started.is_none() || clip.finished(elapsed)).then(|| clip.frame(elapsed));
        if still == self.sharper {
            return false;
        }
        self.release_still(cx);
        let image = still
            .and_then(|index| detail.frame(index))
            .map(load::pixels);
        self.sharper = still.filter(|_| image.is_some());
        self.picture = Some(Content::Picture(
            image.unwrap_or_else(|| clip.image.clone()),
        ));
        self.painted.set(0);
        true
    }

    pub(super) fn release(&self, cx: &mut App) {
        self.release_still(cx);
        if let Some(clip) = &self.clip {
            let image = clip.image.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }
    fn elapsed(&self) -> Duration {
        self.offset + self.started.map_or(Duration::ZERO, |at| at.elapsed())
    }
    pub(super) fn position(&self) -> Option<(usize, usize)> {
        let clip = self.clip.as_ref()?;
        Some((clip.frame(self.elapsed()), clip.image.frame_count()))
    }

    fn at_end(&self, clip: &animation::Animation, elapsed: Duration) -> bool {
        clip.finished(elapsed)
            || (self.started.is_none() && clip.frame(elapsed) + 1 == clip.image.frame_count())
    }

    pub(super) fn label(&self) -> &'static str {
        match &self.clip {
            None if self.loading() => "İptal",
            None if self.error.is_some() => "Yeniden dene",
            None => "Animasyonu oynat",
            Some(c) if self.at_end(c, self.elapsed()) => "Baştan oynat",
            Some(_) if self.started.is_some() => "Duraklat",
            Some(_) if self.offset.is_zero() => "Oynat",
            Some(_) => "Devam et",
        }
    }
    pub(super) fn raster(&self, poster: &Arc<RenderImage>) -> (Arc<RenderImage>, usize, bool) {
        if self.sharper.is_some() {
            return (poster.clone(), 0, false);
        }
        if let Some(clip) = &self.clip {
            let elapsed = self.elapsed();
            (
                clip.image.clone(),
                clip.frame(elapsed),
                self.started.is_some() && !clip.finished(elapsed),
            )
        } else {
            (poster.clone(), 0, false)
        }
    }
    fn toggle(&mut self) -> bool {
        if self.task.take().is_some() {
            return true;
        }
        let Some(clip) = &self.clip else {
            return false;
        };
        let elapsed = self.elapsed();
        if self.at_end(clip, elapsed) {
            self.offset = Duration::ZERO;
            self.started = Some(Instant::now());
        } else if self.started.take().is_some() {
            self.offset = elapsed;
        } else {
            self.started = Some(Instant::now());
        }
        true
    }
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl VisualView {
    pub(super) fn seek(&mut self, key: &str, frame: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.previews.get_mut(key) else {
            return;
        };
        let motion = &mut slot.motion;
        if let Some(clip) = &motion.clip {
            motion.started = None;
            motion.offset = clip.start(frame);
            self.checks.forget(key);
            self.changed(cx);
        }
    }

    pub(super) fn stop_motion(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(slot) = self.previews.get_mut(key) {
            slot.motion.release(cx);
            slot.motion = Motion::default();
            self.checks.forget(key);
            self.changed(cx);
        }
    }

    pub(super) fn toggle_animation(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(slot) = self.previews.get_mut(key) else {
            return;
        };
        if slot.motion.toggle() {
            self.changed(cx);
            return;
        }
        let Some(Ok(file)) = &slot.result else { return };
        let Request::File { path, .. } = &slot.request else {
            return;
        };
        let Some(original) = file.path.clone() else {
            return;
        };
        let blend = load::blender_source(&original, file.bytes);
        if !blend && !file.animated {
            return;
        }
        let (name, expected, scope) = (path.clone(), file.clone(), self.scope.clone());
        let own = key.to_owned();
        let executor = cx.background_executor().clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let guard = Cancel(cancel.clone());
        slot.motion.error = None;
        slot.motion.progress = None;
        self.checks.forget(key);
        #[cfg(target_os = "macos")]
        let (updates, progress) = {
            let (tx, rx) = async_channel::bounded(4);
            let id = key.to_owned();
            let progress = cx.spawn(async move |this, cx| {
                while let Ok(current) = rx.recv().await {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(slot) = this.previews.get_mut(&id)
                            && slot.motion.loading()
                        {
                            slot.motion.progress = Some(current);
                            cx.notify();
                        }
                    });
                }
            });
            (tx, progress)
        };
        slot.motion.task = Some(cx.spawn(async move |this, cx| {
            // Dropping the slot, pressing cancel or removing this row cancels
            // the worker even when it is inside a blocking Blender subprocess.
            let _cancel = guard;
            #[cfg(target_os = "macos")]
            let _progress = progress;
            let result = executor
                .spawn(async move {
                    let path = scope.ok_or("Dosya erişimi yok.")?.resolve(&name)?;
                    if original != path {
                        return Err("Dosyanın konumu değişti.");
                    }
                    #[cfg(target_os = "macos")]
                    if blend {
                        static BLENDER: std::sync::Mutex<()> = std::sync::Mutex::new(());
                        let _busy = BLENDER
                            .try_lock()
                            .map_err(|_| "Başka bir Blender önizlemesi hazırlanıyor.")?;
                        let clip = blender::render(&path, &cancel, |done, total| {
                            let _ = updates.try_send((done, total));
                        })?;
                        if cancel.load(Ordering::Acquire) {
                            return Err("Önizleme iptal edildi.");
                        }
                        return Ok(Loaded {
                            clip: animation::sampled(clip.frames, clip.times)?,
                            detail: clip.detail,
                        });
                    }
                    let _permit = DecodePermit::acquire().await;
                    if cancel.load(Ordering::Acquire) {
                        return Err("Önizleme iptal edildi.");
                    }
                    Ok(Loaded {
                        clip: load::motion(&path)?,
                        #[cfg(target_os = "macos")]
                        detail: None,
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let available = MAX_RETAINED.saturating_sub(this.retained_previews());
                let Some(slot) = this.previews.get_mut(&own) else {
                    return;
                };
                if !matches!(&slot.result,Some(Ok(item)) if Arc::ptr_eq(item,&expected)) {
                    return;
                }
                slot.motion.task = None;
                match result {
                    Ok(loaded) if loaded.clip.bytes() <= available => {
                        let clip = loaded.clip;
                        #[cfg(target_os = "macos")]
                        {
                            slot.motion.detail = loaded.detail.filter(|detail| {
                                detail.bytes() <= available.saturating_sub(clip.bytes())
                            });
                        }
                        slot.using_mesh = false;
                        slot.motion.picture = Some(Content::Picture(clip.image.clone()));
                        slot.motion.clip = Some(clip);
                        // Sampling can take seconds after the click. If Reduce
                        // Motion is enabled, let the user review a still first.
                        slot.motion.started = (!blend || !cx.reduce_motion()).then(Instant::now);
                        this.checks.forget(&own);
                        #[cfg(target_os = "macos")]
                        if blend && matches!(expected.content, Content::Info(_)) {
                            let frame = Selection {
                                raster: slot.motion.clip.as_ref().unwrap().image.clone(),
                                frame: 0,
                            };
                            this.remember_frame(&own, expected, Poster::Blender(frame), cx);
                        }
                    }
                    Ok(_) => slot.motion.error = Some("Bellek sınırı doldu. Tekli görünümde dene."),
                    Err(error) => slot.motion.error = Some(error),
                }
                this.changed(cx);
            });
        }));
        self.changed(cx);
    }
}
