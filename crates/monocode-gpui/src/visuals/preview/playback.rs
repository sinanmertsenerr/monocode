//! User-initiated playback. A visual program cannot press these buttons,
//! read player state, or open an arbitrary path.
use super::*;

#[cfg(all(test, target_os = "macos"))]
#[path = "playback_tests.rs"]
mod tests;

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
        let blend = file
            .path
            .as_deref()
            .is_some_and(|path| load::blender_source(path, file.bytes));
        if (file.animated && file.path.is_some()) || blend || file.alternate.is_some() {
            let mut buttons = div()
                .min_w_0()
                .max_w_full()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center();
            let motion = &slot.motion;
            if file.animated || blend {
                let own = key.to_owned();
                buttons = buttons.child(self.action(
                    format!("preview-motion-{key}"),
                    if blend
                        && !motion.loading()
                        && motion.picture.is_none()
                        && motion.error.is_none()
                    {
                        if cx.reduce_motion() {
                            "Blender karelerini hazırla"
                        } else {
                            "Blender animasyonunu oynat"
                        }
                    } else {
                        motion.label()
                    },
                    move |this, _, cx| this.toggle_animation(&own, cx),
                    cx,
                ));
                if blend && motion.loading() {
                    let description = match motion.progress {
                        Some((done, count)) => format!("Kareler hazırlanıyor · {done}/{count}"),
                        None => "Blender hazırlanıyor…".to_owned(),
                    };
                    buttons = buttons.child(div().text_size(px(14.)).child(description));
                }
                if let Some((index, count)) = motion.position() {
                    buttons = buttons.child(self.timeline(key, index, count, blend, cx));
                }
                if let Some(error) = motion.error {
                    buttons =
                        buttons.child(div().text_color(color(&ThemeColor::Negative)).child(error));
                }
            }
            if motion.picture.is_some() && blend {
                let own = key.to_owned();
                buttons = buttons.child(self.action(
                    format!("preview-still-{key}"),
                    "Sahneye dön",
                    move |this, _, cx| this.stop_motion(&own, cx),
                    cx,
                ));
            } else if file.alternate.is_some() && !motion.loading() {
                let own = key.to_owned();
                buttons = buttons.child(
                    self.action(
                        format!("preview-model-{key}"),
                        if slot.using_mesh {
                            "Görsele dön"
                        } else {
                            "3B döndür"
                        },
                        move |this, _, cx| {
                            if let Some(slot) = this.previews.get_mut(&own) {
                                slot.using_mesh = !slot.using_mesh;
                                slot.motion.error = None;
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
                    }),
                );
            }
            return (Some(buttons.into_any_element()), None);
        }
        #[cfg(target_os = "macos")]
        if let Some(path) = &file.path
            && let Some(play) = load::play_label(path, file.bytes)
        {
            let player = slot.player();
            let open = player.is_some();
            let web = load::web_source(path, file.bytes);
            let retry =
                player.is_some_and(|active| matches!(active.status(), live::Status::Failed(_)));
            let scripts = player.is_some_and(live::Live::scripted);
            let own = key.to_owned();
            let mut buttons = div()
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    self.action(
                        format!("preview-live-{key}"),
                        if open { "Kapat" } else { play },
                        move |this, _, cx| this.set_player(&own, (!open).then_some(false), cx),
                        cx,
                    )
                    .aria_expanded(open),
                );
            if web {
                let own = key.to_owned();
                buttons = buttons
                    .child(
                        self.action(
                            format!("preview-script-{key}"),
                            if scripts && !retry {
                                "JavaScript’i kapat"
                            } else {
                                "JavaScript ile çalıştır"
                            },
                            move |this, _, cx| this.set_player(&own, Some(!scripts || retry), cx),
                            cx,
                        )
                        .aria_label(if scripts && !retry {
                            "JavaScript’i kapat ve salt okunur tasarıma dön"
                        } else {
                            "Güvendiğim bu HTML dosyasını JavaScript ile çevrimdışı çalıştır"
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(content(0.87))
                            .child(if scripts {
                                "Çevrimdışı · Girdiler kaydedilmez"
                            } else {
                                "Çevrimdışı · Yalnızca güvendiğin dosyalarda çalıştır"
                            }),
                    );
            }
            let surface = player.map(|live| {
                if let Some(bytes) = live.snapshot()
                    && matches!(file.content, Content::Info(_))
                {
                    self.remember_frame(key, file.clone(), Poster::Web(bytes), cx);
                }
                let height = if play == "Sesi oynat" {
                    88.
                } else if web {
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
            return (Some(buttons.into_any_element()), surface);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = stage;
        (None, None)
    }

    #[cfg(target_os = "macos")]
    fn set_player(&mut self, key: &str, scripts: Option<bool>, cx: &mut Context<Self>) {
        // A new action revokes the previous player's permission first. Use the
        // current scoped artifact, never a path supplied by the visual program.
        self.checks.clear();
        for (id, slot) in &mut self.previews {
            slot.live = None;
            if id == key
                && let Some(scripts) = scripts
                && let Some(Ok(file)) = &slot.result
                && let Some(path) = file.path.as_deref()
                && load::play_label(path, file.bytes).is_some()
            {
                slot.live = if scripts {
                    live::Live::interactive(path)
                } else {
                    live::Live::new(path)
                };
            }
        }
        self.changed(cx);
    }

    fn timeline(
        &self,
        key: &str,
        index: usize,
        count: usize,
        sampled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let step = |name: &str, delta: isize, label: &'static str| {
            let own = key.to_owned();
            self.action(
                format!("preview-{name}-{key}"),
                label,
                move |this, _, cx| this.seek(&own, index.saturating_add_signed(delta), cx),
                cx,
            )
            .aria_label(if delta > 0 {
                "Sonraki kare"
            } else {
                "Önceki kare"
            })
        };
        let label = format!(
            "{} {} / {count}",
            if sampled { "Örnek kare" } else { "Kare" },
            index + 1
        );
        let progress = index as f32 / (count - 1) as f32;
        let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let track = bounds.clone();
        let own = key.to_owned();
        let keyboard = own.clone();
        let id = format!("preview-timeline-{key}");
        let slider = div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .role(Role::Slider)
            .aria_label(label.clone())
            .tab_stop(true)
            .focusable()
            .cursor_pointer()
            .relative()
            .flex()
            .items_center()
            .w(px(112.))
            .h(px(28.))
            .px_2()
            .rounded_md()
            .focus_visible(|s| s.bg(content(0.16)))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(5.))
                    .rounded_full()
                    .bg(content(0.16))
                    .child(
                        canvas(move |rect, _, _| track.set(Some(rect)), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .h_full()
                            .rounded_full()
                            .w(relative(progress))
                            .bg(accent_color()),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(progress))
                            .ml(px(-6.))
                            .top(px(-3.5))
                            .size(px(12.))
                            .rounded_full()
                            .bg(accent_color()),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    if let Some(bounds) = bounds.get() {
                        let position = (event.position.x - bounds.left()).as_f32()
                            / bounds.size.width.as_f32().max(1.);
                        this.seek(
                            &own,
                            (position.clamp(0., 1.) * (count - 1) as f32).round() as usize,
                            cx,
                        );
                    }
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                let target = match event.keystroke.key.as_str() {
                    "left" | "down" => index.saturating_sub(1),
                    "right" | "up" => index + 1,
                    "home" => 0,
                    "end" => count - 1,
                    _ => return,
                };
                this.seek(&keyboard, target, cx);
                cx.stop_propagation();
            }));
        div()
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(step("prev", -1, "Geri"))
            .child(slider)
            .child(step("next", 1, "İleri"))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(content(0.92))
                    .child(label),
            )
            .into_any_element()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn remember_frame(
        &self,
        key: &str,
        source: Arc<Artifact>,
        poster: Poster,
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
            let (image, label) = match poster {
                Poster::Web(png) => (load::decode(&png)?, "Web tasarımı · Kayıtlı görünüm"),
                Poster::Blender(selection) => (selection.image()?, "Blender · İlk örnek kare"),
            };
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
                label: label.into(),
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

#[cfg(target_os = "macos")]
pub(super) enum Poster {
    Web(Vec<u8>),
    Blender(Selection),
}
