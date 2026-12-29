//! Two local, already decoded stills. Swipe is a pair of content masks;
//! switching modes never samples a live surface or reruns the visual program.
use super::*;
use gpui::{BorderStyle, ContentMask, RenderImage, Task, outline};
use std::sync::Arc;

mod regions;
type Image = Arc<RenderImage>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layout {
    Pair,
    Swipe,
    Changes,
}

pub(super) struct Delta {
    ids: [usize; 2],
    result: Option<Option<regions::Changes>>,
    _task: Task<()>,
}

impl Delta {
    pub(super) fn bytes(&self) -> usize {
        self.result
            .as_ref()
            .and_then(Option::as_ref)
            .map_or(0, |d| {
                d.rects.capacity() * std::mem::size_of::<[usize; 4]>()
            })
    }
}

fn adjust(split: f32, key: &str) -> Option<f32> {
    let next = match key {
        "left" | "down" => split - 0.05,
        "right" | "up" => split + 0.05,
        "pageup" => split + 0.2,
        "pagedown" => split - 0.2,
        "home" => 0.,
        "end" => 1.,
        "0" | "space" | " " => 0.5,
        _ => return None,
    };
    Some(next.clamp(0., 1.))
}

impl VisualView {
    pub(super) fn move_divider(&mut self, key: &str, x: Pixels, cx: &mut Context<Self>) {
        let Some(track) = self.tracks.get(key).and_then(|b| b.get()) else {
            return;
        };
        let Some(state) = self.choices.get_mut(key) else {
            return;
        };
        state.split =
            ((x - track.left()).as_f32() / track.size.width.as_f32().max(1.)).clamp(0., 1.);
        cx.notify();
    }

    pub(super) fn comparison(
        &mut self,
        key: &str,
        images: [Image; 2],
        titles: [&str; 2],
        state: showcase::State,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let same = images[0].size(0) == images[1].size(0);
        let layout = if !same && state.layout == Layout::Changes {
            Layout::Pair
        } else {
            state.layout
        };
        let mut controls = div()
            .id(SharedString::from(format!("comparison-mode-{key}")))
            .flex()
            .flex_wrap()
            .gap_1()
            .items_center()
            .min_w_0()
            .max_w_full()
            .role(Role::Group)
            .aria_label("Karşılaştırma biçimi");
        for (mode, id, label) in [
            (Layout::Pair, "pair", "Yan yana"),
            (Layout::Swipe, "swipe", "Kaydır"),
            (Layout::Changes, "changes", "Farklar"),
        ] {
            if mode == Layout::Changes && !same {
                continue;
            }
            let active = mode == layout;
            let label = if mode == Layout::Pair && self.width.get() < showcase::TWO_COLUMNS {
                "Alt alta"
            } else {
                label
            };
            controls = controls.child(
                self.choice_action(key, id, label, move |s| s.layout = mode, cx)
                    .px_3()
                    .border_color(content(0.))
                    .focus_visible(|s| s.border_color(accent_color()))
                    .aria_toggled(if active {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .when(active, |d| {
                        d.bg(content(0.13)).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |d| d.text_color(content(0.81))),
            );
        }
        if layout == Layout::Swipe {
            // Use the option captions below for the names. Keep the controls
            // and drag-free actions in one row when there is space.
            let mut positions = div().flex().items_center().gap_1().max_w_full().ml_auto();
            for (i, at) in [1., 0.5, 0.].into_iter().enumerate() {
                let center = i == 1;
                let label = if center {
                    format!("Ortala · %{:.0}", state.split * 100.)
                } else {
                    String::new()
                };
                let action = self
                    .choice_action(key, &format!("edge-{i}"), label, move |s| s.split = at, cx)
                    .aria_label(if center {
                        "Ayırıcıyı ortala".into()
                    } else {
                        format!("Yalnız {}", titles[i / 2])
                    })
                    .px_2()
                    .when(!center, |d| {
                        d.size(px(34.)).child(crate::theme::icon(
                            if i == 0 {
                                "chevron-left"
                            } else {
                                "chevron-right"
                            },
                            16.,
                        ))
                    });
                positions = positions.child(action);
            }
            controls = controls.child(positions);
        }
        // A transcript anchored to its last row moves the toolbar out of reach
        // if switching layouts makes this frame taller. Enlarge only in focus.
        let height = if self.focus.is_some() {
            self.media_height(Stage::Focus, 302.)
        } else {
            Stage::Pair.height(286.) - 2.
        };
        let combined = match layout {
            Layout::Pair => None,
            Layout::Swipe => Some(self.swipe(key, images, titles, state.split, height, cx)),
            Layout::Changes => Some(self.difference(key, images, titles[1], height, cx)),
        };
        (Some(controls.into_any_element()), combined)
    }

    fn swipe(
        &mut self,
        key: &str,
        images: [Image; 2],
        titles: [&str; 2],
        fraction: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bounds = self
            .tracks
            .entry(key.to_owned())
            .or_insert_with(|| Rc::new(Cell::new(None)))
            .clone();
        let drag = key.to_owned();
        let keyboard = key.to_owned();
        let id = format!("visual-compare-{key}");
        let probe_id = format!("{key}/wipe");
        self.active.insert(probe_id.clone());
        let proof = self.checks.probe(&probe_id);
        let handle = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(fraction))
            .ml(px(-1.))
            .w(px(3.))
            .border_x_1()
            .border_color(gpui::black().opacity(0.65))
            .bg(gpui::white())
            .flex()
            .justify_center()
            .items_center()
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .size(px(38.))
                    .bg(gpui::white())
                    .border_1()
                    .border_color(gpui::rgb(0x343946))
                    .child(crate::theme::icon("chevron-left", 15.).text_color(gpui::black()))
                    .child(crate::theme::icon("chevron-right", 15.).text_color(gpui::black())),
            );
        let title = format!(
            "Solda {}, sağda {}. Ayırıcı yüzde {:.0}. Oklarla taşı, sıfırla ortala.",
            titles[0],
            titles[1],
            100. * fraction
        );
        let swipe = div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .role(Role::Slider)
            .aria_label(title)
            .focusable()
            .tab_stop(true)
            .w_full()
            .h(px(height))
            .min_w_0()
            .relative()
            .bg(content(0.04))
            .rounded_lg()
            .border_1()
            .border_color(content(0.14))
            .overflow_hidden()
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .focus_visible(|s| s.border_color(accent_color()))
            .child(
                canvas(
                    move |rect, _, _| bounds.set(Some(rect)),
                    move |rect, _, window, _| {
                        let split = rect.left() + rect.size.width * fraction;
                        let mut success = true;
                        let mut attempted = false;
                        for (index, image) in images.into_iter().enumerate() {
                            let (left, right) = if index == 0 {
                                (rect.left(), split)
                            } else {
                                (split, rect.right())
                            };
                            if right <= left {
                                continue;
                            }
                            let mask = Bounds::new(
                                point(left, rect.top()),
                                size(right - left, rect.size.height),
                            );
                            let natural = image.size(0);
                            let fitted = preview::contain(rect, natural.width.0, natural.height.0);
                            if mask
                                .intersect(&fitted)
                                .intersect(&window.content_mask().bounds)
                                .is_empty()
                            {
                                continue;
                            }
                            attempted = true;
                            window.with_content_mask(
                                Some(ContentMask { bounds: mask }),
                                |window| {
                                    let before = window.painted_primitive_count();
                                    success &= window
                                        .paint_image(
                                            rect,
                                            fitted,
                                            Default::default(),
                                            image,
                                            0,
                                            false,
                                        )
                                        .is_ok()
                                        && window.painted_primitive_count() > before;
                                },
                            );
                        }
                        if attempted {
                            proof.record(rect, success, window);
                        }
                    },
                )
                .size_full(),
            )
            .child(handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    this.compare_drag = Some(drag.clone());
                    this.move_divider(&drag, e.position.x, cx);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
                if let Some(s) = this.choices.get_mut(&keyboard)
                    && let Some(next) = adjust(s.split, &e.keystroke.key)
                {
                    s.split = next;
                    cx.notify();
                    cx.stop_propagation();
                }
            }));
        swipe.into_any_element()
    }

    fn difference(
        &mut self,
        key: &str,
        images: [Image; 2],
        title: &str,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let token = format!("{key}/delta");
        self.active.insert(token.clone());
        let ids = images.each_ref().map(|p| p.id.0);
        let dim = images[1].size(0);
        let w = dim.width.0 as usize;
        let h = dim.height.0 as usize;
        if self.deltas.get(&token).is_none_or(|d| d.ids != ids) {
            self.checks.forget(&token);
            let pair = images.clone();
            let task_key = token.clone();
            let compute = cx.background_executor().spawn(async move {
                let _permit = DecodePermit::acquire().await;
                regions::analyze([pair[0].as_bytes(0)?, pair[1].as_bytes(0)?], w, h)
            });
            let task = cx.spawn(async move |this, cx| {
                let result = compute.await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(d) = this.deltas.get_mut(&task_key)
                        && d.ids == ids
                    {
                        d.result = Some(result);
                        this.changed(cx);
                    }
                });
            });
            self.deltas.insert(
                token.clone(),
                Delta {
                    ids,
                    result: None,
                    _task: task,
                },
            );
        }
        let proof = self.checks.probe(&token);
        let delta = self.deltas[&token].result.clone();
        let Some(Some(diff)) = delta else {
            let status = if delta.is_some() {
                "Bu iki önizleme karşılaştırılamadı."
            } else {
                "Farklar aranıyor…"
            };
            return div()
                .h(px(height))
                .flex()
                .items_center()
                .justify_center()
                .text_color(content(0.84))
                .child(status)
                .into_any_element();
        };
        let ratio = 100. * diff.changed as f64 / (w * h) as f64;
        let percent = if ratio < 0.1 {
            "%0,1’den az".to_owned()
        } else {
            format!("%{ratio:.1}").replace('.', ",")
        };
        let explanation = if diff.changed == 0 {
            "Önizlemelerde piksel farkı yok.".to_owned()
        } else if self.focus.is_some() {
            format!("Değişen piksel oranı {percent} · Çerçeveler ikinci görselde")
        } else {
            format!("Değişen pikseller · {percent}")
        };
        let after = images[1].clone();
        let session = self.session;
        let caption = title.to_owned();
        let button = self
            .action(
                format!("compare-open-{key}"),
                "İncele",
                move |_, window, cx| {
                    window.dispatch_action(
                        Box::new(crate::image_lightbox::Open {
                            session,
                            source: crate::image_lightbox::Source::Preview(after.clone()),
                            alt: caption.clone().into(),
                        }),
                        cx,
                    );
                },
                cx,
            )
            .aria_label("İkinci görseli büyüt ve işaretle");
        // Keep the 34px inspect row and its 8px gap within that budget too.
        let height = if self.focus.is_none() {
            height - 42.
        } else {
            height
        };
        let frame = div()
            .debug_selector(|| "visual-changes".into())
            .w_full()
            .h(px(height))
            .rounded_lg()
            .bg(content(0.04))
            .border_1()
            .border_color(content(0.14))
            .overflow_hidden()
            .child(
                canvas(
                    |_, _, _| {},
                    move |rect, _, window, _| {
                        let inset = rect.inset(px(5.));
                        let fitted = preview::contain(inset, w as i32, h as i32);
                        let before = window.painted_primitive_count();
                        let drawn = window
                            .paint_image(
                                rect,
                                fitted,
                                Default::default(),
                                images[1].clone(),
                                0,
                                false,
                            )
                            .is_ok()
                            && window.painted_primitive_count() > before;
                        proof.record(fitted, drawn, window);
                        if !drawn {
                            return;
                        }
                        for [l, t, r, b] in diff.rects {
                            let origin = fitted.origin
                                + point(
                                    fitted.size.width * (l as f32 / w as f32),
                                    fitted.size.height * (t as f32 / h as f32),
                                );
                            let extent = size(
                                fitted.size.width * ((r - l) as f32 / w as f32),
                                fitted.size.height * ((b - t) as f32 / h as f32),
                            );
                            let bounds = Bounds::new(origin, extent).dilate(px(3.));
                            window.paint_quad(
                                outline(
                                    bounds.dilate(px(1.)),
                                    gpui::rgb(0x151820),
                                    BorderStyle::Solid,
                                )
                                .border_widths(px(4.))
                                .corner_radii(px(5.)),
                            );
                            window.paint_quad(
                                outline(bounds, gpui::rgb(0xffc453), BorderStyle::Solid)
                                    .border_widths(px(2.))
                                    .corner_radii(px(4.)),
                            );
                        }
                    },
                )
                .size_full(),
            );
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .w_full()
            .gap_2()
            .child(frame)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(14.))
                    .child(div().flex_1().min_w_0().child(explanation))
                    .child(button),
            )
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use super::adjust;
    #[test]
    fn divider_clamps_and_has_drag_free_alternatives() {
        assert_eq!(adjust(0.98, "right"), Some(1.));
        assert_eq!(adjust(0.02, "left"), Some(0.));
        assert_eq!(adjust(0.7, "home"), Some(0.));
        assert_eq!(adjust(0.2, "end"), Some(1.));
        assert_eq!(adjust(1., "space"), Some(0.5));
        assert_eq!(adjust(0.4, "a"), None);
    }
}
