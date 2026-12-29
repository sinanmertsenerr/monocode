//! Each number owns one local field. Switching pins never copies a draft
//! through the clipboard or changes the picture's fit.
use super::*;
use crate::input::{AlternateSubmitted, Input, Submitted};
use crate::theme::{background_base, content};
use gpui::{AnyElement, Focusable, FontWeight};

impl ImageLightbox {
    pub(super) fn note_height(&self) -> Pixels {
        if self.markup.is_none() {
            px(0.)
        } else if self.viewport.width < px(620.) {
            px(96.)
        } else {
            px(64.)
        }
    }

    pub(super) fn note_focus(&self, cx: &App) -> Option<FocusHandle> {
        let editor = self.markup.as_ref()?;
        if editor.pending.is_some() {
            return None;
        }
        Some(editor.notes.get(editor.selected)?.focus_handle(cx))
    }

    pub(super) fn note_active(&self, window: &Window, cx: &App) -> bool {
        self.note_focus(cx)
            .is_some_and(|field| field.is_focused(window))
    }

    pub(super) fn select_note(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = &mut self.markup
            && editor.pending.is_none()
            && editor.preview().is_none()
            && let Some(note) = editor.notes.get(index)
        {
            editor.selected = index;
            editor.keyboard = None;
            window.focus(&note.focus_handle(cx), cx);
            cx.notify();
        }
        cx.stop_propagation();
    }

    // The window can be resized before, during and after drawing. Allocate
    // lazily once per placed marker, never on hover or during a drag.
    pub(super) fn note_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let compact = self.viewport.width < px(620.);
        let tight = self.viewport.width < px(320.);
        let reserved = self.note_height();
        let editor = self.markup.as_mut()?;
        if editor.marks.is_empty() || editor.pending.is_some() {
            return None;
        }
        while editor.notes.len() < editor.marks.len() {
            let number = editor.notes.len() + 1;
            let field = cx.new(|cx| {
                let mut input = Input::field(
                    format!("{number}. işaretin notu"),
                    "Ne değişsin? (isteğe bağlı)",
                    content(0.72),
                    cx,
                );
                input.set_font_size(15.);
                input.set_alternate_submit(true);
                input
            });
            cx.subscribe_in(&field, window, |this, _, _: &Submitted, window, cx| {
                window.focus(&this.controls.canvas, cx);
                cx.notify();
            })
            .detach();
            cx.subscribe_in(
                &field,
                window,
                |this, _, _: &AlternateSubmitted, window, cx| {
                    window.focus(&this.controls.canvas, cx);
                    this.confirm_feedback(cx);
                    cx.notify();
                },
            )
            .detach();
            editor.notes.push(field);
        }
        let selected = editor.selected;
        let input = editor.notes.get(selected)?.clone();
        let focus = input.focus_handle(cx);
        let mut tabs = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(if tight { 2. } else { 4. }))
            .flex_shrink_0();
        for i in 0..editor.notes.len() {
            let n = i + 1;
            let on = i == selected;
            let written = !editor.notes[i].read(cx).content.trim().is_empty();
            let width = if tight {
                ((self.viewport.width.as_f32() - 40.) / editor.notes.len() as f32).min(30.)
            } else if compact {
                28.
            } else {
                32.
            };
            let button = div()
                .id(("lightbox-note-index", i))
                .debug_selector(move || format!("lightbox-note-{n}"))
                .role(Role::Button)
                .aria_label(format!("{n}. işaretin notunu düzenle"))
                .aria_keyshortcuts(n.to_string())
                .aria_toggled(if on {
                    gpui::Toggled::True
                } else {
                    gpui::Toggled::False
                })
                .size(px(width.max(18.)))
                .rounded_full()
                .border_1()
                .border_color(if on { white(1.) } else { white(0.36) })
                .text_color(white(1.))
                .bg(if on {
                    gpui::rgb(marks::BLUE).into()
                } else {
                    white(0.10)
                })
                .text_size(px(14.))
                .line_height(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.border_color(white(1.)))
                .on_click(cx.listener(move |this, _, w, cx| this.select_note(i, w, cx)))
                .child(n.to_string())
                .when(!on && !tight && written, |d| {
                    d.aria_description("Not yazıldı").child(
                        div()
                            .absolute()
                            .top(px(-3.))
                            .right(px(-3.))
                            .size(px(12.))
                            .rounded_full()
                            .bg(gpui::rgb(0x82e5bd))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("check", 10.).text_color(black(1.))),
                    )
                });
            tabs = tabs.child(button);
        }
        let field = div()
            .id("lightbox-note")
            .debug_selector(|| "lightbox-note".into())
            .min_w_0()
            .h(px(40.))
            .px_3()
            .flex()
            .items_center()
            .rounded_lg()
            .when(compact, |d| d.w_full())
            .when(!compact, |d| d.flex_1())
            .bg(background_base())
            .text_color(content(1.))
            .border_1()
            .border_color(if focus.is_focused(window) {
                gpui::rgb(0x70b7ff).into()
            } else {
                white(0.33)
            })
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                w.focus(&focus, cx);
                cx.stop_propagation();
            })
            .child(input);
        Some(
            div()
                .id("lightbox-notes")
                .role(Role::Group)
                .aria_label("İşaret notları")
                .absolute()
                .bottom_0()
                .left_0()
                .w_full()
                .h(reserved)
                .flex()
                .items_center()
                .justify_center()
                .px_3()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .w_full()
                        .max_w(px(740.))
                        .flex()
                        .items_center()
                        .when(compact, |d| d.flex_col().gap_2())
                        .when(!compact, |d| d.gap_3())
                        .child(tabs)
                        .child(field),
                )
                .into_any_element(),
        )
    }
}
