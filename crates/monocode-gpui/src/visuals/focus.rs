//! Move the same bounded visual from the transcript to the window stage.
//! No second interpreter, media load or copy of an input's state.
use super::*;
use crate::theme::icon;
use gpui::{Entity, FocusHandle, WeakEntity};
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = visual_stage, no_json)]
pub(crate) struct OpenFocus(pub(crate) WeakEntity<VisualView>);

/// A user gesture on a displayed still. The program cannot forge GPUI actions.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = visual_stage, no_json)]
pub(crate) struct MarkFrame {
    pub owner: WeakEntity<VisualView>,
    pub frame: std::sync::Arc<gpui::RenderImage>,
    pub alt: SharedString,
}

gpui::actions!(visual_stage, [CloseVisualFocus]);
pub(crate) struct FocusClosed;
impl EventEmitter<FocusClosed> for VisualView {}

pub(super) struct StageFocus {
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    width: f32,
    pub(super) height: f32,
    more: bool,
    exporting: Option<(String, gpui::Task<()>)>,
    export_error: Option<&'static str>,
}

impl VisualView {
    /// The answer footer uses this on demand, even if the assistant didn't
    /// publish a visual. Never run a script or synthesize speech on opening.
    pub(crate) fn readable_answer(answer: &str) -> String {
        brief::summary(
            answer,
            &Node::Column {
                children: Vec::new(),
                gap: 0.,
            },
        )
    }

    pub(crate) fn inline_element(view: Entity<Self>, cx: &gpui::App) -> AnyElement {
        let visual = view.read(cx);
        if visual.focus.is_some() {
            // Keep the list anchor stable while this entity is mounted above the shell.
            div()
                .w_full()
                .h(visual.row_height.get().max(px(1.)))
                .into_any_element()
        } else {
            view.into_any_element()
        }
    }

    pub(crate) fn enter_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus.is_some() {
            return;
        }
        let focus = cx.focus_handle();
        self.focus = Some(StageFocus {
            focus: focus.clone(),
            restore: window.focused(cx),
            width: self.width.get(),
            height: window.viewport_size().height.as_f32(),
            more: false,
            exporting: None,
            export_error: None,
        });
        window.focus(&focus, cx);
        self.changed(cx);
    }

    pub(crate) fn leave_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stage) = self.focus.take() else {
            return;
        };
        if self.reading {
            self.analysis.pause();
        }
        self.speech.stop();
        self.width.set(stage.width);
        if let Some(prev) = stage.restore
            && stage.focus.contains_focused(window, cx)
        {
            window.focus(&prev, cx);
        }
        cx.emit(FocusClosed);
        self.changed(cx);
    }

    pub(crate) fn suspend(&mut self, cx: &mut Context<Self>) {
        self.analysis.pause();
        let mut changed = self.speech.playing();
        if changed {
            self.speech.stop();
        }
        for (key, slot) in &mut self.previews {
            if slot.suspend() {
                self.checks.forget(key);
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn displayed_frame(&self, key: &str) -> Option<preview::Selection> {
        if let Some(slot) = self.previews.get(key)
            && !slot.model()
        {
            return slot.markable(node_at(self.tree.as_ref()?, key)?);
        }
        if let Some(cell) = self.scene_cache.get(key)
            && let Some(cache) = cell.borrow().as_ref()
            && cache.revision == self.revision
            && let Some(image) = &cache.image
        {
            return Some(preview::Selection {
                raster: image.clone(),
                frame: 0,
            });
        }
        None
    }

    /// Resolve theme colors on the UI thread. Rasterize the validated drawing
    /// on a worker, without capturing any other part of the window.
    fn mark_canvas(
        &mut self,
        key: String,
        alt: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(stage) = self.focus.as_mut() else {
            return;
        };
        if stage.exporting.is_some() {
            return;
        }
        let Some(Node::Canvas {
            width,
            height,
            shapes,
        }) = self.tree.as_ref().and_then(|tree| node_at(tree, &key))
        else {
            return;
        };
        const FAILED: &str = "Çizim işaretlemeye hazırlanamadı.";
        let Some(plan) = canvas_export::prepare(*width, *height, shapes) else {
            stage.export_error = Some(FAILED);
            cx.notify();
            return;
        };
        let renderer = cx.svg_renderer();
        let job = cx.background_executor().spawn(async move {
            let _permit = DecodePermit::acquire().await;
            plan.raster(&renderer)
        });
        let revision = self.revision;
        stage.export_error = None;
        let source = key.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let frame = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(stage) = this.focus.as_mut() else {
                    return;
                };
                stage.exporting = None;
                cx.notify();
                if this.revision != revision || !this.active.contains(&source) {
                    return;
                }
                let Some(frame) = frame else {
                    stage.export_error = Some(FAILED);
                    return;
                };
                window.dispatch_action(
                    Box::new(MarkFrame {
                        owner: cx.weak_entity(),
                        frame,
                        alt,
                    }),
                    cx,
                );
            });
        });
        stage.exporting = Some((key, task));
        cx.notify();
    }

    pub(super) fn mark_button(
        &self,
        key: &str,
        title: &str,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let stage = self.focus.as_ref()?;
        let drawing = matches!(node_at(self.tree.as_ref()?, key), Some(Node::Canvas { .. }));
        let exporting = stage
            .exporting
            .as_ref()
            .is_some_and(|(drawing, _)| drawing == key);
        if !drawing {
            self.displayed_frame(key)?;
        }
        let key = key.to_owned();
        let alt = SharedString::from(if title.is_empty() { "Görsel" } else { title }.to_owned());
        Some(
            self.action(
                format!("visual-mark-{key}"),
                "",
                move |this, window, cx| {
                    if drawing {
                        this.mark_canvas(key.clone(), alt.clone(), window, cx);
                    } else if this.focus.is_some()
                        && let Some(frame) =
                            this.displayed_frame(&key).and_then(|frame| frame.image())
                    {
                        window.dispatch_action(
                            Box::new(MarkFrame {
                                owner: cx.weak_entity(),
                                frame,
                                alt: alt.clone(),
                            }),
                            cx,
                        );
                    }
                },
                cx,
            )
            .aria_label(format!("{title} üzerinde değişiklik iste"))
            .gap_1p5()
            .px_2()
            .child(icon("pin", 15.))
            .child(if exporting {
                "Hazırlanıyor…"
            } else {
                "İşaretle"
            }),
        )
    }

    pub(super) fn media_height(&self, stage: Stage, normal: f32) -> f32 {
        let Some(focus) = &self.focus else {
            return stage.height(normal);
        };
        let pair = matches!(stage, Stage::Pair | Stage::LinkedPair)
            && self.width.get() >= showcase::TWO_COLUMNS;
        let max_width = if pair {
            (self.width.get() - 64.) * 0.5
        } else {
            self.width.get() - 48.
        };
        (focus.height - 274.)
            .min(max_width * if pair { 0.90 } else { 0.74 })
            .clamp(220., 1040.)
    }

    pub(super) fn refresh_summary(&mut self) {
        if let Some(summary) = &self.analysis.ranked {
            self.summary = summary.clone();
            return;
        }
        let next = self
            .tree
            .as_ref()
            .map(|tree| brief::summary(&self.answer, tree))
            .unwrap_or_default();
        if next != self.summary {
            self.speech.stop();
            self.summary = next;
        }
    }

    pub(super) fn visual_header(
        &self,
        heading: Option<&String>,
        showcase: bool,
        cx: &Context<Self>,
    ) -> Div {
        let focused = self.focus.is_some();
        let narrow = self.width.get() < 540.;
        let label = heading
            .filter(|s| !s.is_empty())
            .or_else(|| self.inline.as_ref().filter(|s| focused && !s.is_empty()))
            .cloned()
            .unwrap_or_else(|| {
                if focused {
                    match &self.tree {
                        Some(Node::Showcase { items, .. }) if items.len() > 1 => {
                            "Karşılaştırma".into()
                        }
                        Some(Node::Showcase { items, .. }) => {
                            items.first().map(|s| s.title.clone()).unwrap_or_default()
                        }
                        _ => self.title.clone(),
                    }
                } else {
                    String::new()
                }
            });
        let inspect = self
            .action(
                "visual-inspect".into(),
                "",
                |this, _, cx| {
                    this.checks.inspecting = !this.checks.inspecting;
                    this.changed(cx)
                },
                cx,
            )
            .aria_label("Görüntüleme durumunu göster")
            .aria_expanded(self.checks.inspecting)
            .border_color(content(0.))
            .focus_visible(|s| s.border_color(accent_color()))
            .size(px(32.))
            .px_0()
            .child(icon("eye", 16.).text_color(content(0.78)));
        let mut tools = div()
            .flex()
            .flex_wrap()
            .max_w_full()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .when(!self.reading, |d| d.child(inspect));
        if !self.summary.is_empty() && brief::Speech::available() {
            let playing = self.speech.playing();
            let listen = self
                .action(
                    "visual-listen".into(),
                    "",
                    |this, _, cx| {
                        this.speech.toggle(&this.summary, cx);
                    },
                    cx,
                )
                .aria_label(if playing {
                    "Sesli özeti durdur"
                } else {
                    "Kısa özeti dinle"
                })
                .px_2()
                .gap_1p5()
                .border_color(content(0.))
                .focus_visible(|s| s.border_color(accent_color()))
                .child(icon(if playing { "square" } else { "play" }, 14.))
                .child(if playing { "Durdur" } else { "Dinle" });
            tools = tools.child(listen);
        }
        let focus = self
            .action(
                "visual-focus".into(),
                "",
                |this, window, cx| {
                    if this.focus.is_some() {
                        this.leave_focus(window, cx)
                    } else {
                        window.dispatch_action(Box::new(OpenFocus(cx.entity().downgrade())), cx);
                    }
                },
                cx,
            )
            .aria_label(if focused {
                "Odağı kapat ve sohbete dön"
            } else {
                "Görseli tam pencerede incele"
            })
            .gap_1p5()
            .px_3()
            .bg(content(0.06))
            .border_color(content(0.16))
            .child(icon(
                if focused {
                    "arrow-left"
                } else {
                    "window-maximize"
                },
                15.,
            ))
            .child(if focused { "Sohbete dön" } else { "Odak" });
        let mut row = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .when(narrow, |d| d.flex_wrap());
        if !label.is_empty() {
            row = row.child(
                div()
                    .flex_1()
                    .min_w(px(if narrow { 132. } else { 92. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(if focused && !narrow {
                        24.
                    } else if showcase {
                        20.
                    } else {
                        18.
                    }))
                    .line_height(px(if focused && !narrow { 31. } else { 26. }))
                    .when(focused, |d| d.truncate())
                    .child(label),
            );
        }
        row.child(tools.child(focus))
    }

    pub(super) fn stage_layout(
        &self,
        header: Div,
        body: impl IntoElement,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let stage = self.focus.as_ref().unwrap();
        let inset = if self.width.get() < 540. { 12. } else { 24. };
        div()
            .id("visual-focus-stage")
            .debug_selector(|| "visual-focus-stage".into())
            .role(Role::Dialog)
            .aria_label(if self.reading {
                "Yanıt özeti"
            } else {
                "Görsel odak modu"
            })
            .key_context("VisualFocus")
            .track_focus(&stage.focus)
            .on_action(cx.listener(|this, _: &CloseVisualFocus, window, cx| {
                this.leave_focus(window, cx);
                cx.stop_propagation();
            }))
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .occlude()
            .overflow_hidden()
            .font_family(crate::fonts::UI)
            .text_size(px(15.))
            .line_height(px(22.))
            .text_color(content(1.))
            .bg(surface())
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key == "tab"
                    && !modifiers.control
                    && !modifiers.platform
                    && !modifiers.alt
                {
                    if modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    if let Some(stage) = &this.focus
                        && !stage.focus.contains_focused(window, cx)
                    {
                        window.focus(&stage.focus, cx);
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if event.keystroke.key == "escape" && modifiers.number_of_modifiers() == 0 {
                    this.leave_focus(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .w_full()
                    .pl(px(crate::theme::overlay_inset(window, inset)))
                    .pr(px(inset))
                    .py_3()
                    .border_b_1()
                    .border_color(content(0.12))
                    .flex_shrink_0()
                    .child(header),
            )
            .child(
                div()
                    .id("visual-focus-scroll")
                    .w_full()
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(1780.))
                            .mx_auto()
                            .children(stage.export_error.map(|message| {
                                div()
                                    .px(px(inset))
                                    .pt_3()
                                    .text_color(color(&ThemeColor::Negative))
                                    .child(message)
                            }))
                            .when(
                                !self.reading
                                    && !self.analysis.narrative
                                    && !self.summary.is_empty(),
                                |d| {
                                    d.child(
                                        div()
                                            .debug_selector(|| "visual-summary".into())
                                            .max_w(px(920.))
                                            .px(px(inset))
                                            .pt_4()
                                            .text_size(px(18.))
                                            .line_height(px(26.))
                                            .text_color(content(0.94))
                                            .child(self.summary.clone()),
                                    )
                                },
                            )
                            .child(body),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn focus_content(&mut self, tree: &Node, cx: &mut Context<Self>) -> AnyElement {
        if self.reading {
            let narrow = self.width.get() < 600.;
            return div()
                .debug_selector(|| "visual-reading".into())
                .w_full()
                .min_w_0()
                .max_w(px(810.))
                .mx_auto()
                .pt(px(if narrow { 36. } else { 84. }))
                .child(self.node(tree, "root".into(), cx))
                .into_any_element();
        }
        // Keep a related interactive group intact. A root column may additionally
        // carry tables and source excerpts. Only those secondary details fold.
        if let Some(stage) = self.focus.as_ref()
            && let Node::Column { children, gap } = tree
            && children.len() > 1
            && children.iter().any(|n| {
                matches!(
                    n,
                    Node::Showcase { .. }
                        | Node::Scene { .. }
                        | Node::File { .. }
                        | Node::Canvas { .. }
                        | Node::Chart { .. }
                )
            })
            && children.iter().any(secondary)
        {
            let more = stage.more;
            let mut column = div().w_full().min_w_0().flex().flex_col().gap(px(*gap));
            for (i, n) in children.iter().enumerate() {
                if !secondary(n) || more {
                    column = column.child(self.node(n, format!("root/{i}"), cx));
                }
            }
            let toggle = self
                .action(
                    "visual-focus-more".into(),
                    if more {
                        "Ayrıntıyı gizle"
                    } else {
                        "Ayrıntıyı göster"
                    },
                    |this, _, cx| {
                        if let Some(stage) = &mut this.focus {
                            stage.more = !stage.more;
                            this.changed(cx);
                        }
                    },
                    cx,
                )
                .aria_expanded(more)
                .gap_2()
                .child(icon(if more { "chevron-up" } else { "chevron-down" }, 14.));
            return column.child(div().flex().child(toggle)).into_any_element();
        }
        self.node(tree, "root".into(), cx)
    }
}

fn secondary(n: &Node) -> bool {
    matches!(n, Node::Code { .. } | Node::Table { .. })
}
