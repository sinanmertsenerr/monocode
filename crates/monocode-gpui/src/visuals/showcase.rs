//! Visual-first explanations and side-by-side choices. UI state lives in
//! the host so inspecting another option never calls or resets the program.
use super::*;
use monocode_core::visual::ShowcaseItem;

pub(super) const TWO_COLUMNS: f32 = 540.;

#[derive(Clone, Copy, Debug)]
pub(super) struct State {
    initial: (usize, usize, bool),
    focus: usize,
    pair: [usize; 2],
    comparing: bool,
    expanded: u8,
    pub(super) layout: comparison::Layout,
    pub(super) split: f32,
}

impl State {
    fn new(count: usize, selected: usize, compare: bool) -> Self {
        Self {
            initial: (count, selected, compare),
            focus: selected,
            pair: [selected, usize::from(selected == 0 && count > 1)],
            comparing: compare && count > 1,
            expanded: 0,
            layout: comparison::Layout::Pair,
            split: 0.5,
        }
    }

    fn select(&mut self, index: usize) {
        if self.comparing && self.pair.contains(&index) {
            self.focus = index;
            return;
        }
        if self.comparing {
            // Keep the focused item as the reference while trying alternatives.
            self.pair = [self.focus, index];
            self.layout = comparison::Layout::Pair;
            self.split = 0.5;
        } else {
            if !self.pair.contains(&index) {
                self.pair = [index, self.focus];
            }
            self.focus = index;
        }
    }
}

impl VisualView {
    /// A native action with identical pointer and keyboard behavior.
    pub(super) fn action(
        &self,
        id: String,
        label: impl Into<SharedString>,
        perform: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = label.into();
        let key = Rc::new(perform);
        let pointer = key.clone();
        button(SharedString::from(id.clone()))
            .max_w_full()
            .min_w_0()
            .debug_selector(move || id.clone())
            .aria_label(label.clone())
            .when(!label.is_empty(), |d| {
                d.child(div().min_w_0().truncate().child(label))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                pointer(this, window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                if activated(event) {
                    key(this, window, cx);
                    cx.stop_propagation();
                }
            }))
    }

    pub(super) fn choice_action(
        &self,
        key: &str,
        suffix: &str,
        label: impl Into<SharedString>,
        action: impl Fn(&mut State) + 'static,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = format!("show-{key}-{suffix}");
        let key = key.to_owned();
        self.action(
            id,
            label,
            move |this, _, cx| {
                if let Some(state) = this.choices.get_mut(&key) {
                    action(state);
                    this.changed(cx);
                }
            },
            cx,
        )
    }

    pub(super) fn showcase(
        &mut self,
        key: &str,
        items: &[ShowcaseItem],
        selected: usize,
        compare: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self
            .choices
            .entry(key.to_owned())
            .or_insert_with(|| State::new(items.len(), selected, compare));
        if state.initial != (items.len(), selected, compare) {
            *state = State::new(items.len(), selected, compare);
        }
        let state = *state;
        let wide = state.comparing && self.width.get() >= TWO_COLUMNS;
        let mut columns = div()
            .w_full()
            .min_w_0()
            .gap(px(16.))
            .flex()
            .flex_wrap()
            .items_start();
        let visible = if state.comparing {
            &state.pair[..]
        } else {
            std::slice::from_ref(&state.focus)
        };
        let linked = state.comparing
            && visible.iter().all(|&i| {
                matches!(items[i].view, Node::Scene { .. })
                    || self
                        .previews
                        .get(&format!("{key}/{}", i * 2))
                        .is_some_and(preview::Slot::model)
            });
        let stage = if linked {
            Stage::LinkedPair
        } else if state.comparing {
            Stage::Pair
        } else if items.len() > 1 {
            Stage::Focus
        } else {
            Stage::Standard
        };
        let (switcher, combined) = if state.comparing {
            let [a, b] = state.pair.map(|i| {
                self.previews
                    .get(&format!("{key}/{}", i * 2))
                    .and_then(|slot| slot.still(&items[i].view))
            });
            if let (Some(a), Some(b)) = (a, b) {
                let titles = state.pair.map(|i| items[i].title.as_str());
                self.comparison(key, [a, b], titles, state, cx)
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        for &i in visible {
            let item = &items[i];
            let label = item.title.clone();
            let id = format!("show-{key}-item-{i}");
            let expanded = state.expanded & (1 << i) != 0;
            let view_key = format!("{key}/{}", 2 * i);
            let overlay = matches!(item.view, Node::Scene { .. })
                || self
                    .previews
                    .get(&view_key)
                    .is_some_and(preview::Slot::visual);
            let mut frame = div().relative().w_full().min_w_0();
            if combined.is_some() {
                self.checks.forget(&view_key);
                self.active.insert(view_key);
            } else {
                frame = frame.child(self.node_in(&item.view, view_key, stage, cx));
            }
            let mark = if combined.is_none() && !matches!(stage, Stage::Standard) {
                self.mark_button(&format!("{key}/{}", 2 * i), &label, cx)
            } else {
                None
            };
            let mut title = div()
                .min_w_0()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .when(state.comparing, |d| d.min_h(px(34.)))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_size(px(if wide { 19. } else { 20. }))
                        .line_height(px(26.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label.clone()),
                );
            title = title.children(mark);
            if state.comparing {
                let zoom = self
                    .choice_action(
                        key,
                        &format!("zoom-{i}"),
                        "",
                        move |state| {
                            state.comparing = false;
                            state.focus = i;
                        },
                        cx,
                    )
                    .aria_label(format!("{label} seçeneğini büyüt"))
                    .flex_shrink_0()
                    .size(px(34.))
                    .px_0()
                    .rounded_lg()
                    .child(crate::theme::icon("external-link", 18.).text_color(content(1.)));
                if overlay && combined.is_none() && self.focus.is_none() {
                    frame = frame.child(
                        div()
                            .absolute()
                            .top_2()
                            .right_2()
                            .rounded_lg()
                            .bg(surface().opacity(0.88))
                            .child(zoom),
                    );
                } else {
                    title = title.child(zoom);
                }
            }
            // For a short idea, name the option before its explanation.
            // For artifacts keep the work itself above the caption.
            let text_first = matches!(item.view, Node::Text { .. })
                || matches!(&item.view,Node::Card{children,..} if children.iter().all(|c|matches!(c,Node::Text{..})));
            let mut item_body = div()
                .min_w_0()
                .flex_basis(px(240.))
                .flex_grow(1.)
                .flex()
                .flex_col()
                .gap(px(10.))
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone());
            let caption = div().min_w_0().flex().flex_col().gap_1().child(title).when(
                !item.summary.is_empty(),
                |d| {
                    d.child(
                        div()
                            .text_size(px(16.))
                            .line_height(px(23.))
                            .text_color(content(0.9))
                            .child(item.summary.clone()),
                    )
                },
            );
            item_body = if combined.is_some() {
                let warning = self
                    .previews
                    .get(&format!("{key}/{}", 2 * i))
                    .and_then(preview::Slot::storage_warning);
                item_body.child(caption).children(warning.map(|warning| {
                    div()
                        .debug_selector(|| "compare-storage-warning".into())
                        .text_size(px(14.))
                        .text_color(content(0.88))
                        .child(warning)
                }))
            } else if text_first {
                item_body.child(caption).child(frame)
            } else {
                item_body.child(frame).child(caption)
            };
            if let Some(details) = &item.details {
                let show = self
                    .choice_action(
                        key,
                        &format!("details-{i}"),
                        if expanded {
                            "Ayrıntıyı gizle"
                        } else {
                            "Ayrıntıyı göster"
                        },
                        move |state| state.expanded ^= 1 << i,
                        cx,
                    )
                    .aria_label(format!("{label} ayrıntıları"))
                    .aria_expanded(expanded)
                    .gap_2()
                    .child(
                        crate::theme::icon(
                            if expanded {
                                "chevron-up"
                            } else {
                                "chevron-down"
                            },
                            14.,
                        )
                        .text_color(content(0.80)),
                    );
                item_body = item_body.child(div().flex().child(show));
                if expanded {
                    item_body = item_body.child(
                        div()
                            .border_t_1()
                            .border_color(content(0.13))
                            .pt_3()
                            .min_w_0()
                            .child(self.node(details, format!("{key}/{}", 2 * i + 1), cx)),
                    );
                }
            }
            columns = columns.child(item_body);
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .w_full()
            .children(switcher)
            .children(combined)
            .child(columns);
        if linked {
            body = body.child(self.camera_controls(key, true, cx));
        }
        if items.len() > 1 && (!state.comparing || items.len() > 2) {
            let mut choices = div().flex().flex_wrap().items_center().gap_2().w_full();
            for (i, item) in items.iter().enumerate() {
                let active = visible.contains(&i);
                let action = self
                    .choice_action(
                        key,
                        &format!("select-{i}"),
                        item.title.clone(),
                        move |state| state.select(i),
                        cx,
                    )
                    .aria_label(format!("{} seçeneğini göster", item.title))
                    .aria_toggled(if active {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .when(active, |d| {
                        d.bg(content(0.11))
                            .border_color(content(0.45))
                            .font_weight(FontWeight::SEMIBOLD)
                    });
                choices = choices.child(action);
            }
            let compare = self
                .choice_action(
                    key,
                    "compare",
                    if state.comparing {
                        "Tek göster"
                    } else if self.width.get() < TWO_COLUMNS {
                        "Karşılaştır"
                    } else {
                        "Yan yana karşılaştır"
                    },
                    |state| state.comparing = !state.comparing,
                    cx,
                )
                .bg(content(0.09))
                .text_color(content(1.))
                .font_weight(FontWeight::MEDIUM);
            body = body.child(choices.child(compare));
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::State;

    #[test]
    fn comparing_three_options_keeps_the_selected_reference_and_never_duplicates_it() {
        let mut state = State::new(3, 2, true);
        assert_eq!(state.pair, [2, 0]);
        state.select(1);
        assert_eq!(state.pair, [2, 1]);
        state.select(1);
        state.select(0);
        assert_eq!(state.pair, [1, 0]);
        state.comparing = false;
        state.select(2);
        assert_eq!(state.pair, [2, 1]);
        assert_eq!(state.focus, 2);
        assert!(!State::new(1, 0, true).comparing);
    }
}
