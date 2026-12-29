//! User-initiated playback. A visual program cannot press these buttons,
//! read player state, or open an arbitrary path.
use super::*;

type Controls = (Option<AnyElement>, Option<AnyElement>);

impl VisualView {
    pub(super) fn playback(
        &self,
        key: &str,
        file: &Arc<Artifact>,
        stage: Stage,
        cx: &mut Context<Self>,
    ) -> Controls {
        let slot = &self.previews[key];
        if file.animated && file.path.is_some() {
            let own = key.to_owned();
            let action = self.action(
                format!("preview-motion-{key}"),
                slot.motion.label(),
                move |this, _, cx| {
                    this.toggle_animation(&own, cx);
                },
                cx,
            );
            let buttons = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(action)
                .children(
                    slot.motion
                        .error
                        .map(|error| div().text_color(color(&ThemeColor::Negative)).child(error)),
                );
            return (Some(buttons.into_any_element()), None);
        }
        if file.alternate.is_some() {
            let own = key.to_owned();
            let action = self
                .action(
                    format!("preview-model-{key}"),
                    if slot.using_mesh {
                        "Görsele dön"
                    } else {
                        "3B döndür"
                    },
                    move |this, _, cx| {
                        if let Some(slot) = this.previews.get_mut(&own) {
                            slot.using_mesh = !slot.using_mesh;
                            this.checks.forget(&own);
                            this.changed(cx);
                        }
                    },
                    cx,
                )
                .aria_label(if slot.using_mesh {
                    "Kayıtlı görsele dön"
                } else {
                    "Blender modelinin statik geometrisini döndür"
                });
            return (Some(action.into_any_element()), None);
        }
        #[cfg(target_os = "macos")]
        if let Some(path) = &file.path
            && let Some(play) = load::play_label(path, file.bytes)
        {
            let own = key.to_owned();
            let open = slot.live.is_some();
            let path = path.clone();
            let button = self
                .action(
                    format!("preview-live-{key}"),
                    if open { "Kapat" } else { play },
                    move |this, _, cx| {
                        // One player per visual. Dropping Live releases AppKit and
                        // stops audio even if the other card is still on screen.
                        this.checks.clear();
                        for (id, slot) in &mut this.previews {
                            slot.live = if !open && id == &own {
                                live::Live::new(&path)
                            } else {
                                None
                            };
                        }
                        this.changed(cx);
                    },
                    cx,
                )
                .aria_expanded(open)
                .into_any_element();
            let surface = slot.live.as_ref().map(|live| {
                if let Some(bytes) = live.snapshot()
                    && matches!(file.content, Content::Info(_))
                {
                    self.remember_web_frame(key, file.clone(), bytes, cx);
                }
                let height = if play == "Sesi oynat" {
                    88.
                } else if play == "Tasarımı aç" {
                    self.media_height(stage, 396.)
                } else {
                    self.media_height(stage, 310.)
                };
                let status = live.status();
                div()
                    .w_full()
                    .min_w_0()
                    .h(px(height))
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(content(0.045))
                    .debug_selector(move || {
                        match status {
                            live::Status::Loading => "live-loading",
                            live::Status::Ready => "live-ready",
                            live::Status::Failed(_) => "live-failed",
                        }
                        .into()
                    })
                    .child(live.element())
                    .into_any_element()
            });
            return (Some(button), surface);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = stage;
        (None, None)
    }

    #[cfg(target_os = "macos")]
    fn remember_web_frame(
        &self,
        key: &str,
        source: Arc<Artifact>,
        png: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let slot = &self.previews[key];
        let request = slot.request.clone();
        let archive = self.archive.clone();
        let key = key.to_owned();
        let path = source.path.clone();
        let bytes = source.bytes;
        let work = cx.background_executor().spawn(async move {
            let _permit = DecodePermit::acquire().await;
            let image = load::decode(&png)?;
            if !snapshot::valid_pixels(&image) {
                return None;
            }
            let mut item = Artifact {
                path,
                original: None,
                bytes,
                pages: 1,
                storage: Storage::None,
                animated: false,
                alternate: None,
                label: "Web tasarımı · Kayıtlı görünüm".into(),
                content: Content::Picture(image),
            };
            if let Some(archive) = archive {
                item.storage = snapshot::save(&item, &archive, &request, 0, false);
            }
            Some(item)
        });
        cx.spawn(async move |this, cx| {
            let Some(item) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if item.content.bytes() <= MAX_RETAINED.saturating_sub(this.retained_previews())
                    && let Some(slot) = this.previews.get_mut(&key)
                    && matches!(&slot.result,Some(Ok(current)) if Arc::ptr_eq(current,&source))
                {
                    slot.result = Some(Ok(Arc::new(item)));
                    this.changed(cx);
                }
            });
        })
        .detach();
    }
}

use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Motion {
    clip: Option<animation::Animation>,
    started: Option<Instant>,
    offset: Duration,
    task: Option<Task<()>>,
    pub(super) error: Option<&'static str>,
}

impl Motion {
    pub(super) fn loading(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn bytes(&self) -> usize {
        self.clip.as_ref().map_or(0, animation::Animation::bytes)
    }
    pub(super) fn release(&self, cx: &mut App) {
        if let Some(clip) = &self.clip {
            let image = clip.image.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }
    fn elapsed(&self) -> Duration {
        self.offset + self.started.map_or(Duration::ZERO, |at| at.elapsed())
    }
    fn label(&self) -> &'static str {
        match &self.clip {
            None if self.loading() => "İptal",
            None if self.error.is_some() => "Yeniden dene",
            None => "Animasyonu oynat",
            Some(c) if c.finished(self.elapsed()) => "Baştan oynat",
            Some(_) if self.started.is_some() => "Duraklat",
            Some(_) => "Devam et",
        }
    }
    pub(super) fn raster(&self, poster: &Arc<RenderImage>) -> (Arc<RenderImage>, usize, bool) {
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
        if clip.finished(elapsed) {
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

impl VisualView {
    fn toggle_animation(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(slot) = self.previews.get_mut(key) else {
            return;
        };
        if slot.motion.toggle() {
            self.changed(cx);
            return;
        }
        let Some(Ok(file)) = &slot.result else {
            return;
        };
        let Request::File { path, .. } = &slot.request else {
            return;
        };
        let (name, expected, scope) = (path.clone(), file.clone(), self.scope.clone());
        let own = key.to_owned();
        let executor = cx.background_executor().clone();
        slot.motion.error = None;
        slot.motion.task = Some(cx.spawn(async move |this, cx| {
            let original = expected.path.clone();
            let result = executor
                .spawn(async move {
                    let _permit = DecodePermit::acquire().await;
                    let path = scope.ok_or("Dosya erişimi yok.")?.resolve(&name)?;
                    if original.as_ref() != Some(&path) {
                        return Err("Dosyanın konumu değişti.");
                    }
                    load::motion(&path)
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
                    Ok(clip) if clip.bytes() <= available => {
                        slot.motion.clip = Some(clip);
                        slot.motion.started = Some(Instant::now());
                        this.checks.forget(&own);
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
