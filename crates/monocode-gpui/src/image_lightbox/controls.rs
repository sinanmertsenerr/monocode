use super::marks::{LIMIT, Mark, normalize};
use super::*;
use gpui::{Div, FontWeight, KeyDownEvent, Stateful, TouchDragEvent, TouchPhase};

pub(super) struct Controls {
    mode: FocusHandle,
    pub(super) canvas: FocusHandle,
    undo: FocusHandle,
    add: FocusHandle,
}

impl Controls {
    pub fn new(cx: &mut App) -> Self {
        Self {
            mode: cx.focus_handle(),
            canvas: cx.focus_handle(),
            undo: cx.focus_handle(),
            add: cx.focus_handle(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Mark,
    Cancel,
    Undo,
    Add,
}

impl ImageLightbox {
    /// Enter the same editor from an explicit action on a decoded preview.
    pub(crate) fn start_marking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(Tool::Mark, window, cx);
    }

    /// While marking, reserve the controls' row even when the zoomed image
    /// fills the window. No source pixels should be unreachable under a button.
    pub(super) fn stage(&self) -> Bounds<Pixels> {
        let top = if self.markup.is_none() {
            0.
        } else if self.viewport.width < px(320.) {
            126.
        } else if self.viewport.width < px(680.) {
            86.
        } else {
            60.
        };
        Bounds::new(
            point(px(0.), px(top)),
            size(
                self.viewport.width,
                (self.viewport.height - px(top) - self.note_height()).max(px(0.)),
            ),
        )
    }

    pub(super) fn begin_mark(
        &mut self,
        p: Point<Pixels>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.markup else {
            return;
        };
        if editor.editable() {
            window.focus(&self.controls.canvas, cx);
            editor.keyboard = None;
            editor.drag = Some((p, Mark::at(normalize(p, bounds))));
            cx.notify();
        }
    }

    pub(super) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.note_active(window, cx) {
            window.focus(&self.controls.canvas, cx);
            cx.stop_propagation();
            cx.notify();
        } else if self.markup.is_some() {
            self.activate(Tool::Cancel, window, cx);
        } else {
            self.close(window, cx);
        }
    }

    fn activate(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        match tool {
            Tool::Mark if self.image.is_some() && self.markup.is_none() => {
                self.drag = None;
                self.markup = Some(Markup::default());
                window.focus(&self.controls.canvas, cx);
            }
            Tool::Cancel => {
                self.drag = None;
                self.markup = None;
                window.focus(&self.controls.mode, cx);
            }
            Tool::Undo => {
                if let Some(editor) = &mut self.markup
                    && editor.can_undo()
                {
                    editor.undo();
                    window.focus(&self.controls.canvas, cx);
                }
            }
            Tool::Add => {
                window.focus(&self.controls.canvas, cx);
                self.confirm_feedback(cx);
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn cycle(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.note_focus(cx);
        let mut handles = vec![&self.focus];
        if let Some(editor) = &self.markup {
            handles.push(&self.controls.canvas);
            handles.extend(note.as_ref());
            handles.push(&self.controls.mode);
            if editor.can_undo() {
                handles.push(&self.controls.undo);
            }
            if editor.can_confirm() {
                handles.push(&self.controls.add);
            }
        } else if self.image.is_some() {
            handles.push(&self.controls.mode);
        }
        let index = handles
            .iter()
            .position(|h| h.is_focused(window))
            .unwrap_or(0);
        let step = if reverse { handles.len() - 1 } else { 1 };
        window.focus(handles[(index + step) % handles.len()], cx);
        cx.stop_propagation();
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if mods.alt || mods.function {
            return;
        }
        let command = mods.platform || mods.control;
        if self.note_active(window, cx) {
            // Text editing owns spaces, deletion, navigation and undo. The
            // explicit shortcut goes to the draft, never to a provider.
            if command && key == "enter" && !mods.shift && !event.is_held {
                self.activate(Tool::Add, window, cx);
                window.prevent_default();
            }
            return;
        }
        if !command
            && !mods.shift
            && self.controls.canvas.is_focused(window)
            && let Some(editor) = &self.markup
        {
            let index = if key == "n" {
                Some(editor.selected)
            } else {
                key.parse::<usize>().ok().and_then(|n| n.checked_sub(1))
            };
            if let Some(index) = index
                && index < editor.notes.len()
            {
                self.select_note(index, window, cx);
                window.prevent_default();
                return;
            }
        }
        let activate = matches!(key, "enter" | "space" | " ");
        if activate && event.is_held {
            cx.stop_propagation();
            return;
        }
        if command && !mods.shift && self.markup.is_some() {
            match key {
                "z" => self.activate(Tool::Undo, window, cx),
                "enter" => self.activate(Tool::Add, window, cx),
                _ => return,
            }
        } else if command {
            return;
        } else if key == "m" && self.markup.is_none() {
            self.start_marking(window, cx);
        } else if key == "backspace" && self.markup.is_some() {
            self.activate(Tool::Undo, window, cx);
        } else if activate && !self.controls.canvas.is_focused(window) {
            if self.focus.is_focused(window) {
                self.close(window, cx);
            } else if self.controls.mode.is_focused(window) {
                self.activate(
                    if self.markup.is_some() {
                        Tool::Cancel
                    } else {
                        Tool::Mark
                    },
                    window,
                    cx,
                );
            } else if self.controls.undo.is_focused(window) {
                self.activate(Tool::Undo, window, cx);
            } else if self.controls.add.is_focused(window) {
                self.activate(Tool::Add, window, cx);
            }
        } else if self.controls.canvas.is_focused(window) {
            let visible = self.stage().intersect(&bounds);
            let Some(editor) = &mut self.markup else {
                return;
            };
            if !editor.editable() || editor.drag.is_some() || visible.is_empty() {
                return;
            }
            let center = normalize(visible.center(), bounds);
            let mut cursor = editor.keyboard.unwrap_or(Mark::at(center));
            if activate {
                editor.place(cursor, bounds);
                editor.keyboard = Some(Mark::at(cursor.end));
            } else {
                let (dx, dy) = match key {
                    "left" => (-1., 0.),
                    "right" => (1., 0.),
                    "up" => (0., -1.),
                    "down" => (0., 1.),
                    _ => return,
                };
                let min = normalize(visible.origin, bounds);
                let max = normalize(visible.bottom_right(), bounds);
                let step = |length: Pixels| (8. / length.as_f32()).min(0.1);
                cursor.end.x = (cursor.end.x + dx * step(bounds.size.width)).clamp(min.x, max.x);
                cursor.end.y = (cursor.end.y + dy * step(bounds.size.height)).clamp(min.y, max.y);
                if !mods.shift {
                    cursor.start = cursor.end;
                }
                editor.keyboard = Some(cursor);
            }
            cx.notify();
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn align_cursor(&mut self, image: Bounds<Pixels>, window: &Window) {
        let visible = self.stage().intersect(&image);
        if let Some(editor) = &mut self.markup
            && self.controls.canvas.is_focused(window)
            && window.last_input_was_keyboard()
            && editor.editable()
            && editor.drag.is_none()
            && !visible.is_empty()
            && editor.keyboard.is_none_or(|cursor| {
                !visible
                    .dilate(px(0.5))
                    .contains(&marks::project(cursor.end, image))
            })
        {
            editor.keyboard = Some(Mark::at(normalize(visible.center(), image)));
        }
    }

    pub(super) fn canvas_focus(
        &self,
        stage: Stateful<Div>,
        image: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // Claim touch only over the image. Elsewhere GPUI should keep turning
        // a tap into a regular button click and a drag into a pan.
        let touch = cx.listener(move |this, event: &TouchDragEvent, window, cx| {
            if event.phase == TouchPhase::Started {
                if !image.contains(&event.position)
                    || !this.stage().contains(&event.position)
                    || !this.markup.as_ref().is_some_and(Markup::editable)
                {
                    return;
                }
                window.prevent_default();
                this.begin_mark(event.position, image, window, cx);
            } else if let Some(editor) = &mut this.markup
                && editor.drag.is_some()
            {
                match event.phase {
                    TouchPhase::Moved => editor.update_drag(event.position, image),
                    TouchPhase::Ended => editor.finish_drag(event.position, image),
                    TouchPhase::Cancelled => editor.drag = None,
                    TouchPhase::Started => unreachable!(),
                }
                cx.notify();
            }
            cx.stop_propagation();
        });
        stage
            .track_focus(&self.controls.canvas)
            .role(Role::Canvas)
            .aria_label("İşaretleme alanı")
            .aria_description("Oklarla taşı. Shift ve oklarla alan seç. Enter ile işaretle. N veya işaret numarasıyla not yaz.")
            .aria_keyshortcuts("ArrowLeft ArrowRight ArrowUp ArrowDown Enter Space")
            .when_some(
                self.markup.as_ref().and_then(|editor| editor.keyboard),
                |d, cursor| {
                    d.aria_value(format!(
                        "x %{:.1}, y %{:.1}",
                        cursor.end.x * 100.,
                        cursor.end.y * 100.
                    ))
                },
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                            if phase.bubble() {
                                touch(event, window, cx);
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
    }

    fn tool(&self, tool: Tool, enabled: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let (id, label, shortcut, focus) = match tool {
            Tool::Mark => ("lightbox-mark", "İşaretle", "M", &self.controls.mode),
            Tool::Cancel => ("lightbox-cancel", "Vazgeç", "Escape", &self.controls.mode),
            Tool::Undo => (
                "lightbox-undo",
                "Geri al",
                "Control+Z Meta+Z",
                &self.controls.undo,
            ),
            Tool::Add => (
                "lightbox-add",
                "Taslağa ekle",
                "Control+Enter Meta+Enter",
                &self.controls.add,
            ),
        };
        let small = self.viewport.width < px(400.);
        let primary = tool == Tool::Add && enabled;
        let (fill, ink) = if primary {
            crate::theme::primary_action(true).unwrap_or((white(1.), black(1.)))
        } else {
            (black(0.62), white(if enabled { 0.94 } else { 0.52 }))
        };
        div()
            .id(id)
            .debug_selector(move || id.into())
            .accessibility_id(id)
            .role(Role::Button)
            .aria_label(label)
            .aria_keyshortcuts(shortcut)
            .h(px(36.))
            .px(px(if small { 7. } else { 13. }))
            .rounded_full()
            .border_1()
            .border_color(white(0.18))
            .bg(fill)
            .flex()
            .flex_shrink_0()
            .gap(px(6.))
            .items_center()
            .justify_center()
            .text_size(px(if small { 12. } else { 13. }))
            .line_height(px(18.))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .text_color(ink)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(enabled, |button| {
                button
                    .track_focus(focus)
                    .cursor_pointer()
                    .focus_visible(|s| s.border_2().border_color(gpui::rgb(0x61b2ff)))
                    .hover(move |s| {
                        s.bg(if primary {
                            fill.blend(ink.opacity(0.08))
                        } else {
                            black(0.84)
                        })
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.activate(tool, window, cx)),
                    )
            })
            .when(!enabled, |button| {
                button.aria_description("Şu anda kullanılamıyor")
            })
            .when(tool == Tool::Mark, |d| {
                d.child(icon("pencil-edit-02", 15.).text_color(ink))
            })
            .when(tool == Tool::Undo && !small, |d| {
                d.child(icon("undo", 15.).text_color(ink))
            })
            .child(label)
    }

    pub(super) fn toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let actions = div()
            .id("lightbox-tools")
            .role(Role::Toolbar)
            .aria_label("Görsel işaretleri")
            .absolute()
            .top(px(16.))
            .right(px(60.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let Some(editor) = &self.markup else {
            return div().child(actions.child(self.tool(Tool::Mark, true, cx)));
        };
        let compact = self.viewport.width < px(680.);
        let hint: SharedString = if let Some(error) = &editor.error {
            error.clone()
        } else if editor.pending.is_some() {
            "Görsel ekleniyor…".into()
        } else if editor.marks.len() == LIMIT {
            "9 işaret · Yeni bir işaret için geri al".into()
        } else if editor.keyboard.is_some() && editor.preview().is_some() {
            "Seçimi Enter ile tamamla".into()
        } else if editor.keyboard.is_some() {
            "Oklarla taşı · Shift ile seç · Enter".into()
        } else if editor.marks.is_empty() {
            "Nokta için tıkla, alan için sürükle".into()
        } else {
            format!("{} / {LIMIT} işaret · Alt ile kaydır", editor.marks.len()).into()
        };
        let error = editor.error.is_some();
        div()
            .child(
                actions
                    .when(self.viewport.width < px(320.), |d| {
                        d.left(px(6.)).flex_wrap()
                    })
                    .child(self.tool(Tool::Cancel, true, cx))
                    .child(self.tool(Tool::Undo, editor.can_undo(), cx))
                    .child(self.tool(Tool::Add, editor.can_confirm(), cx)),
            )
            .child(
                div()
                    .id("lightbox-status")
                    .debug_selector(move || {
                        if error {
                            "lightbox-error"
                        } else {
                            "lightbox-hint"
                        }
                        .into()
                    })
                    .role(if error { Role::Alert } else { Role::Status })
                    .aria_label(hint.clone())
                    .absolute()
                    .top(if compact {
                        self.stage().top() - px(28.)
                    } else {
                        px(25.)
                    })
                    .left(px(if compact {
                        16.
                    } else {
                        crate::theme::overlay_inset(window, 16.)
                    }))
                    .right(px(if compact { 16. } else { 394. }))
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .truncate()
                    .text_color(if error {
                        gpui::rgb(0xffabaa).into()
                    } else {
                        white(0.88)
                    })
                    .child(hint),
            )
    }
}
