//! Session visuals use bounded native trees. Only a host action can open an
//! isolated local file preview. Visual scripts cannot access the live surface.
use crate::theme::{accent_color, content};
use gpui::{
    AnyElement, Bounds, Context, Div, EventEmitter, FontWeight, Hsla, IntoElement, MouseButton,
    PathBuilder, Pixels, Point, Render, Role, SharedString, Stateful, Window, canvas, div, fill,
    point, prelude::*, px, relative, size,
};
use monocode_core::visual::{
    Camera, Node, SceneObject, Shape, TextSize, ThemeColor, VisualDocument, VisualRuntime,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

mod brief;
mod canvas_export;
mod charts;
mod focus;
mod intelligence;
pub(crate) use focus::{CloseVisualFocus, FocusClosed, MarkFrame, OpenFocus};
mod comparison;
mod depth;
pub(crate) mod dither;
mod preview;
mod scene;
mod showcase;
mod verification;
pub(crate) use preview::{DecodePermit, capture_file, media_extension, stored_photo};
pub(crate) use verification::Probe;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum Stage {
    Standard,
    Pair,
    LinkedPair,
    Focus,
}
impl Stage {
    fn height(self, normal: f32) -> f32 {
        match self {
            Self::Standard => normal,
            Self::Pair | Self::LinkedPair => normal.min(228.),
            Self::Focus => (normal * 1.4).clamp(288., 480.).max(normal),
        }
    }
}

/// The transcript must remeasure this row when its content changes.
pub(crate) struct VisualChanged;
pub(crate) struct VisualView {
    title: String,
    pub(crate) session: Option<i64>,
    focus: Option<focus::StageFocus>,
    row_height: Rc<Cell<Pixels>>,
    answer: String,
    summary: String,
    reading: bool,
    speech: brief::Speech,
    analysis: brief::Analysis,
    scope: Option<monocode_core::visual::preview::Scope>,
    archive: Option<monocode_core::visual::preview::Archive>,
    choices: HashMap<String, showcase::State>,
    previews: HashMap<String, preview::Slot>,
    runtime: Option<VisualRuntime>,
    tree: Option<Node>,
    error: Option<String>,
    width: Rc<Cell<f32>>,
    tracks: HashMap<String, Rc<Cell<Option<Bounds<Pixels>>>>>,
    slider_drag: Option<SliderDrag>,
    orbits: HashMap<String, scene::Orbit>,
    scene_drag: Option<(String, Point<Pixels>)>,
    compare_drag: Option<String>,
    deltas: HashMap<String, comparison::Delta>,
    inputs: HashMap<String, InputSlot>,
    active: HashSet<String>,
    revision: u64,
    checks: verification::Checks,
    scene_cache: HashMap<String, Rc<RefCell<Option<SceneCache>>>>,
    raster_count: usize,
    // Shared with transcript accounting without borrowing an entity during eviction.
    pub(crate) media_bytes: Rc<Cell<usize>>,
    /// Placed in an answer's prose: no title bar, its caption underneath.
    inline: Option<String>,
    /// When the visual first appeared, for its charts' entrances.
    motion: dither::Motion,
}
impl EventEmitter<VisualChanged> for VisualView {}
struct SliderDrag {
    key: String,
    handler: String,
    min: f64,
    max: f64,
    step: f64,
}
struct InputSlot {
    input: gpui::Entity<crate::input::Input>,
    handler: String,
    source_value: String,
    _subscription: gpui::Subscription,
}
struct SceneCache {
    image: Option<std::sync::Arc<gpui::RenderImage>>,
    palette: (Hsla, Hsla),
    scale: f32,
    revision: u64,
    dimensions: [f32; 2],
    orbit: scene::Orbit,
    projection: Rc<scene::Projection>,
}

/// Keep labels on a solid surface even when the chat uses a busy photo or glass.
fn surface() -> Hsla {
    let mut bg = crate::theme::floating_fill();
    if !crate::theme::is_light() {
        bg.l = bg.l.clamp(0.115, 0.19);
        if bg.s < 0.03 {
            // Separate a visual from neutral editor chrome, even on a photograph.
            bg.h = 214. / 360.;
            bg.s = 0.21;
            bg.l = 0.145;
        } else {
            bg.s = bg.s.min(0.22);
        }
    }
    bg.a = 1.;
    bg
}
fn color(token: &ThemeColor) -> Hsla {
    // Semantic hues need darker variants when the interface uses dark ink.
    let light_surface = content(1.).l < 0.5;
    let hue = |dark, light| gpui::rgb(if light_surface { light } else { dark }).into();
    // Series 1 is the user's accent. A later series of the same hue would be
    // indistinguishable, so it takes the first spare hue that differs.
    let series = |dark, light| {
        let accent = accent_color();
        let near = |c: Hsla| {
            let d = (c.h - accent.h).abs();
            accent.s > 0.25 && d.min(1. - d) < 30. / 360.
        };
        let own: Hsla = hue(dark, light);
        if !near(own) {
            return own;
        }
        [
            (0x2dd4bf, 0x0d7f73),
            (0xe2c541, 0x8a6d00),
            (0xfc5855, 0xd01d21),
        ]
        .into_iter()
        .map(|(dark, light)| hue(dark, light))
        .find(|c| !near(*c))
        .unwrap_or(own)
    };
    match token {
        ThemeColor::Ink => content(1.),
        ThemeColor::Muted => content(0.78),
        ThemeColor::Faint => content(0.2),
        ThemeColor::Accent | ThemeColor::Series1 => accent_color(),
        // Series hues, tuned separately for dark and light surfaces.
        // Semantic colours keep their meaning even when close to the accent.
        ThemeColor::Positive => hue(0x4fd57f, 0x0a924b),
        ThemeColor::Negative => hue(0xfc5855, 0xd01d21),
        ThemeColor::Warning => hue(0xfea247, 0xd96700),
        ThemeColor::Series2 => series(0x4fd57f, 0x0a924b),
        ThemeColor::Series3 => series(0xb77df8, 0x863ad2),
        ThemeColor::Series4 => series(0xfea247, 0xd96700),
        ThemeColor::Series5 => series(0xfa78b2, 0xd12c80),
        ThemeColor::Series6 => series(0x3faff3, 0x0077d7),
        ThemeColor::Material(tone) => {
            use monocode_core::visual::Material;
            gpui::rgb(match tone {
                Material::Graphite => 0x2b3547,
                Material::Steel => 0xa3b7c9,
                Material::Porcelain => 0xf6f3e8,
                Material::Marine => 0x215579,
                Material::Brass => 0xe8ac41,
            })
            .into()
        }
    }
}
fn control(id: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id.into())
        .role(Role::Button)
        .focusable()
        .tab_stop(true)
        .h(px(34.))
        .px(px(12.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .text_size(px(14.))
        .line_height(px(20.))
        .cursor_pointer()
}
fn button(id: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .border_1()
        .border_color(content(0.23))
        .text_color(content(0.94))
        .hover(|s| s.bg(content(0.06)).text_color(content(1.)))
        .focus(|s| s.border_color(accent_color()))
}
fn tab_button(id: impl Into<SharedString>, selected: bool) -> Stateful<Div> {
    let light = content(1.).l < 0.5;
    let selected_fill: Hsla = gpui::rgb(if light { 0x000000 } else { 0xffffff }).into();
    let selected_text: Hsla = gpui::rgb(if light { 0xffffff } else { 0x141414 }).into();
    control(id)
        .text_color(if selected {
            selected_text
        } else {
            content(0.78)
        })
        .when(selected, |d| d.bg(selected_fill))
        .hover(move |s| {
            if selected {
                s.bg(selected_fill).text_color(selected_text)
            } else {
                s.bg(content(0.06)).text_color(content(1.))
            }
        })
        .focus_visible(move |s| {
            s.bg(if selected {
                selected_fill
            } else {
                content(0.08)
            })
        })
}

fn activated(event: &gpui::KeyDownEvent) -> bool {
    matches!(event.keystroke.key.as_str(), "enter" | "space" | " ")
}

impl SceneCache {
    fn release(&mut self, cx: &mut gpui::App, window: Option<&mut Window>) {
        if let Some(image) = self.image.take() {
            if let Some(window) = window {
                cx.drop_image(image, Some(window));
            } else {
                cx.defer(move |cx| cx.drop_image(image, None));
            }
        }
    }
}

impl VisualView {
    fn clear_scenes(&mut self, cx: &mut gpui::App) {
        for (_, cell) in self.scene_cache.drain() {
            if let Some(cache) = cell.borrow_mut().as_mut() {
                cache.release(cx, None);
            }
        }
    }
    pub(crate) fn new(document: VisualDocument, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(cx);
        this.initialize(&document);
        this.title = document.title;
        this.refresh_summary();
        this
    }
    pub(crate) fn set_root(&mut self, root: Option<&str>, cx: &mut Context<Self>) {
        self.set_scope(root, std::sync::Arc::default(), cx)
    }
    pub(crate) fn set_archive(
        &mut self,
        archive: Option<monocode_core::visual::preview::Archive>,
        cx: &mut Context<Self>,
    ) {
        if self.archive != archive {
            self.archive = archive;
            self.clear_previews(cx);
            self.clear_scenes(cx);
            self.changed(cx);
        }
    }

    pub(crate) fn set_scope(
        &mut self,
        root: Option<&str>,
        attached: std::sync::Arc<[std::path::PathBuf]>,
        cx: &mut Context<Self>,
    ) {
        use monocode_core::{provider::Kind, visual::preview::Scope};
        let scope = root.map(|base| {
            let account = crate::accounts::get(cx)
                .map(|state| state.read(cx).selected(Kind::Codex, base))
                .unwrap_or_default();
            Scope::new(std::path::Path::new(base), &account, attached)
        });
        if self.scope != scope {
            self.scope = scope;
            self.clear_previews(cx);
            self.clear_scenes(cx);
            self.changed(cx);
        }
    }
    /// Markdown media already consists of data. It needs no script or interpreter.
    pub(crate) fn media(tree: Node, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(cx);
        this.inline = Some(String::new());
        match tree.validate() {
            Ok(()) => this.tree = Some(tree),
            Err(error) => this.error = Some(error),
        }
        this.refresh_summary();
        this
    }
    fn empty(cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            this.clear_previews(cx);
            this.clear_scenes(cx)
        })
        .detach();
        Self {
            title: String::new(),
            session: None,
            focus: None,
            row_height: Rc::default(),
            answer: String::new(),
            summary: String::new(),
            reading: false,
            speech: brief::Speech::default(),
            analysis: brief::Analysis::default(),
            scope: None,
            archive: None,
            choices: HashMap::new(),
            previews: HashMap::new(),
            runtime: None,
            tree: None,
            error: None,
            width: Rc::new(Cell::new(640.)),
            tracks: HashMap::new(),
            slider_drag: None,
            orbits: HashMap::new(),
            scene_drag: None,
            compare_drag: None,
            deltas: HashMap::new(),
            inputs: HashMap::new(),
            active: HashSet::new(),
            revision: 0,
            checks: verification::Checks::default(),
            scene_cache: HashMap::new(),
            raster_count: 0,
            media_bytes: Rc::default(),
            inline: None,
            motion: dither::Motion(std::time::Instant::now()),
        }
    }
    /// Draws the visual inside an answer, captioned, or back in its own row.
    pub(crate) fn set_inline(&mut self, caption: Option<String>, cx: &mut Context<Self>) {
        if self.inline != caption {
            self.inline = caption;
            self.changed(cx);
        }
    }
    fn initialize(&mut self, document: &VisualDocument) {
        self.revision = self.revision.wrapping_add(1);
        self.error = None;
        self.tree = None;
        self.runtime = None;
        match document
            .validate()
            .and_then(|()| VisualRuntime::new(&document.source))
            .and_then(|mut runtime| {
                let tree = runtime.render()?;
                Ok((runtime, tree))
            }) {
            Ok((runtime, tree)) => {
                self.runtime = Some(runtime);
                self.tree = Some(tree);
            }
            Err(error) => self.error = Some(error),
        }
    }
    fn changed(&self, cx: &mut Context<Self>) {
        cx.emit(VisualChanged);
        cx.notify();
    }
    fn dispatch(&mut self, handler: &str, value: Value, cx: &mut Context<Self>) {
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        match runtime.dispatch(handler, value) {
            Ok(tree) => {
                self.revision = self.revision.wrapping_add(1);
                self.checks.clear();
                // A render refreshes callback capabilities. A pointer drag and a
                // focused input survive that render, so refresh their bindings too.
                if let Some(drag) = self.slider_drag.as_mut() {
                    if let Some(Node::Slider {
                        handler,
                        min,
                        max,
                        step,
                        ..
                    }) = node_at(&tree, &drag.key)
                    {
                        drag.handler = handler.clone();
                        drag.min = *min;
                        drag.max = *max;
                        drag.step = *step;
                    } else {
                        self.slider_drag = None;
                    }
                }
                for (key, slot) in &mut self.inputs {
                    if let Some(Node::Input { handler, .. }) = node_at(&tree, key) {
                        slot.handler = handler.clone();
                    }
                }
                self.tree = Some(tree);
                self.error = None;
                self.refresh_summary();
            }
            Err(error) => {
                self.error = Some(error);
                self.slider_drag = None;
                self.scene_drag = None;
            }
        }
        self.changed(cx);
    }
    fn slide(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = &self.slider_drag else {
            return;
        };
        let Some(bounds) = self.tracks.get(&drag.key).and_then(|b| b.get()) else {
            return;
        };
        let fraction = ((x - bounds.left()).as_f32() / bounds.size.width.as_f32().max(1.))
            .clamp(0., 1.) as f64;
        let raw = drag.min + (drag.max - drag.min) * fraction;
        let value = (drag.min + ((raw - drag.min) / drag.step).round() * drag.step)
            .clamp(drag.min, drag.max);
        let handler = drag.handler.clone();
        self.dispatch(&handler, json!(value), cx);
    }
    fn node(&mut self, node: &Node, key: String, cx: &mut Context<Self>) -> AnyElement {
        self.node_in(node, key, Stage::Standard, cx)
    }
    fn node_in(
        &mut self,
        node: &Node,
        key: String,
        stage: Stage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.active.insert(key.clone());
        let proof = match node {
            Node::Column { .. }
            | Node::Row { .. }
            | Node::Grid { .. }
            | Node::Card { .. }
            | Node::Showcase { .. }
            | Node::Scene { .. }
            | Node::File { .. }
            | Node::Code { .. } => None,
            Node::Text { text, .. } if text.trim().is_empty() => None,
            _ => Some(self.checks.probe(&key)),
        };
        let mark_key = (self.focus.is_some()
            && matches!(stage, Stage::Standard)
            && matches!(
                node,
                Node::Scene { .. } | Node::File { .. } | Node::Canvas { .. }
            ))
        .then(|| key.clone());
        let element = match node {
            Node::Showcase {
                items,
                selected,
                compare,
            } => self.showcase(&key, items, *selected, *compare, cx),
            Node::File { .. } | Node::Code { .. } => self.preview(key, node, stage, cx),
            Node::Column { children, gap }
            | Node::Row { children, gap }
            | Node::Grid { children, gap, .. }
            | Node::Card { children, gap } => {
                let mut layout = div().w_full().min_w_0().gap(px(*gap));
                if key != "root" && matches!(node, Node::Card { .. }) {
                    layout = layout
                        .p_4()
                        .rounded_xl()
                        .bg(content(0.03))
                        .border_1()
                        .border_color(content(0.08));
                }
                if let Node::Grid { columns, .. } = node {
                    let responsive =
                        ((*columns).min((self.width.get() / 180.).floor().max(1.) as usize)).max(1);
                    layout = layout.grid().grid_cols(responsive as u16);
                } else if matches!(node, Node::Row { .. }) {
                    layout = layout.flex().flex_wrap().items_start();
                } else {
                    layout = layout.flex().flex_col();
                }
                for (i, child) in children.iter().enumerate() {
                    let element = self.node(child, format!("{key}/{i}"), cx);
                    layout = layout.child(
                        div()
                            .min_w_0()
                            .when(matches!(node, Node::Row { .. }), |d| {
                                d.flex_1().min_w(px(120.))
                            })
                            .child(element),
                    );
                }
                layout.into_any_element()
            }
            Node::Text {
                text,
                size,
                color: token,
            } => {
                let font_size = text_pixels(*size);
                div()
                    .min_w_0()
                    .text_size(px(font_size))
                    .line_height(px(font_size * 1.45))
                    .text_color(color(token))
                    .when(
                        matches!(size, TextSize::Subtitle | TextSize::Title | TextSize::Hero),
                        |d| d.font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(text.clone())
                    .into_any_element()
            }
            Node::Stat {
                label,
                value,
                detail,
                color: token,
                delta,
                trend,
                lower_is_better,
            } => {
                let (delta, detail) = match (delta, detail) {
                    (Some(delta), detail) => (Some(delta.clone()), detail.clone()),
                    (None, Some(detail)) => match charts::split_delta(detail) {
                        Some((delta, rest)) => (
                            Some(delta.to_owned()),
                            (!rest.is_empty()).then(|| rest.to_owned()),
                        ),
                        None => (None, Some(detail.clone())),
                    },
                    (None, None) => (None, None),
                };
                let tint = if matches!(
                    token,
                    ThemeColor::Ink | ThemeColor::Muted | ThemeColor::Faint
                ) {
                    accent_color()
                } else {
                    color(token)
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(15.))
                            .text_color(content(0.78))
                            .truncate()
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(30.))
                            .line_height(px(38.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_features(crate::right_panel::tabular())
                            .text_color(color(token))
                            .child(value.clone()),
                    )
                    .when(delta.is_some() || detail.is_some(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_x_2()
                                .children(
                                    delta.as_deref().map(|d| charts::delta(d, *lower_is_better)),
                                )
                                .children(detail.map(|detail| {
                                    div()
                                        .text_size(px(14.))
                                        .text_color(content(0.76))
                                        .child(detail)
                                })),
                        )
                    })
                    .when(trend.len() > 1, |d| {
                        d.child(
                            div()
                                .pt_2()
                                .child(charts::trend(trend.clone(), tint, self.motion)),
                        )
                    })
                    .into_any_element()
            }
            Node::Table { columns, rows } => {
                let mut table = div()
                    .id(SharedString::from(format!("visual-table-{key}")))
                    .w_full()
                    .overflow_x_scroll()
                    .flex()
                    .flex_col()
                    .text_size(px(14.));
                let count = columns.len().max(1);
                let available = if matches!(stage, Stage::Pair | Stage::LinkedPair)
                    && self.width.get() >= showcase::TWO_COLUMNS
                {
                    (self.width.get() - 52.) / 2.
                } else {
                    self.width.get() - 36.
                };
                let width = (available / count as f32).max(100.);
                let row = |cells: &[String], header: bool| {
                    div()
                        .flex()
                        .min_w(px(width * count as f32))
                        .border_b_1()
                        .border_color(content(0.08))
                        .when(header, |d| {
                            d.font_weight(FontWeight::SEMIBOLD)
                                .text_color(content(0.65))
                        })
                        .children(cells.iter().map(|cell| {
                            div()
                                .w(px(width))
                                .flex_shrink_0()
                                .px_2()
                                .py_2()
                                .child(cell.clone())
                        }))
                };
                table = table.child(row(columns, true));
                for cells in rows {
                    table = table.child(row(cells, false));
                }
                table.into_any_element()
            }
            Node::Button {
                label,
                handler,
                disabled,
            } => {
                let handler = handler.clone();
                let keyboard = handler.clone();
                button(SharedString::from(format!("visual-button-{key}")))
                    .debug_selector(move || format!("visual-button-{key}"))
                    .aria_label(label.clone())
                    .child(label.clone())
                    .when(*disabled, |d| d.opacity(0.4).cursor_default())
                    .when(!disabled, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.dispatch(&handler, Value::Null, cx)
                        }))
                        .on_key_down(cx.listener(
                            move |this, event, _, cx| {
                                if activated(event) {
                                    this.dispatch(&keyboard, Value::Null, cx);
                                    cx.stop_propagation();
                                }
                            },
                        ))
                    })
                    .into_any_element()
            }
            Node::Toggle {
                label,
                value,
                handler,
            } => {
                let next = !*value;
                let handler = handler.clone();
                let keyboard = handler.clone();
                div()
                    .id(SharedString::from(format!("visual-toggle-{key}")))
                    .debug_selector(move || format!("visual-toggle-{key}"))
                    .role(Role::Switch)
                    .aria_label(label.clone())
                    .aria_toggled(if *value {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .focusable()
                    .tab_stop(true)
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .cursor_pointer()
                    .child(
                        div()
                            .w(px(30.))
                            .h(px(18.))
                            .rounded_full()
                            .bg(if *value {
                                accent_color()
                            } else {
                                content(0.18)
                            })
                            .relative()
                            .child(
                                div()
                                    .absolute()
                                    .top(px(3.))
                                    .left(px(if *value { 15. } else { 3. }))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(content(1.)),
                            ),
                    )
                    .child(label.clone())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.dispatch(&handler, json!(next), cx)),
                    )
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if activated(event) {
                            this.dispatch(&keyboard, json!(next), cx);
                            cx.stop_propagation();
                        }
                    }))
                    .into_any_element()
            }
            Node::Slider {
                label,
                value,
                min,
                max,
                step,
                handler,
            } => {
                let fraction =
                    ((*value - *min) / (*max - *min).max(f64::EPSILON)).clamp(0., 1.) as f32;
                let bounds = self
                    .tracks
                    .entry(key.clone())
                    .or_insert_with(|| Rc::new(Cell::new(None)))
                    .clone();
                let min = *min;
                let max = *max;
                let step = *step;
                let current = *value;
                let handler = handler.clone();
                let keyboard = handler.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .min_w(px(120.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_3()
                            .text_size(px(14.))
                            .child(label.clone())
                            .child(format_number(*value)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("visual-slider-{key}")))
                            .debug_selector({
                                let key = key.clone();
                                move || format!("visual-slider-{key}")
                            })
                            .role(Role::Slider)
                            .aria_label(label.clone())
                            .focusable()
                            .tab_stop(true)
                            .w_full()
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .relative()
                            .cursor_pointer()
                            .child(
                                canvas(move |rect, _, _| bounds.set(Some(rect)), |_, _, _, _| {})
                                    .absolute()
                                    .size_full(),
                            )
                            .child(div().w_full().h(px(4.)).rounded_full().bg(content(0.12)))
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(8.))
                                    .h(px(4.))
                                    .w(relative(fraction))
                                    .rounded_full()
                                    .bg(accent_color()),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top(px(4.))
                                    .left(relative(fraction))
                                    .ml(px(-6.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(accent_color()),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                    this.slider_drag = Some(SliderDrag {
                                        key: key.clone(),
                                        handler: handler.clone(),
                                        min,
                                        max,
                                        step,
                                    });
                                    this.slide(event.position.x, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .on_key_down(cx.listener(
                                move |this, event: &gpui::KeyDownEvent, _, cx| {
                                    let next = match event.keystroke.key.as_str() {
                                        "left" | "down" => current - step,
                                        "right" | "up" => current + step,
                                        "home" => min,
                                        "end" => max,
                                        _ => return,
                                    };
                                    this.dispatch(&keyboard, json!(next.clamp(min, max)), cx);
                                    cx.stop_propagation();
                                },
                            )),
                    )
                    .into_any_element()
            }
            Node::Tabs {
                labels,
                selected,
                handler,
            } => {
                let mut tabs = div().flex().flex_wrap().gap_1();
                for (i, label) in labels.iter().enumerate() {
                    let handler = handler.clone();
                    let keyboard = handler.clone();
                    tabs =
                        tabs.child(
                            tab_button(
                                SharedString::from(format!("visual-tab-{key}-{i}")),
                                i == *selected,
                            )
                            .debug_selector({
                                let key = key.clone();
                                move || format!("visual-tab-{key}-{i}")
                            })
                            .aria_label(label.clone())
                            .aria_toggled(if i == *selected {
                                gpui::Toggled::True
                            } else {
                                gpui::Toggled::False
                            })
                            .child(label.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dispatch(&handler, json!(i), cx)
                            }))
                            .on_key_down(cx.listener(
                                move |this, event, _, cx| {
                                    if activated(event) {
                                        this.dispatch(&keyboard, json!(i), cx);
                                        cx.stop_propagation();
                                    }
                                },
                            )),
                        );
                }
                tabs.into_any_element()
            }
            Node::Input {
                label,
                value,
                placeholder,
                handler,
            } => {
                if !self.inputs.contains_key(&key) {
                    let input = cx.new(|cx| {
                        let mut input = crate::input::Input::field(
                            label.clone(),
                            placeholder.clone().unwrap_or_default(),
                            content(0.4),
                            cx,
                        );
                        input.set_max_chars(4096);
                        input.set_text(value.clone(), cx);
                        input
                    });
                    let changed_key = key.clone();
                    let subscription =
                        cx.subscribe(&input, move |this, input, _: &crate::input::Changed, cx| {
                            let value = input.read(cx).content.to_string();
                            let Some(slot) = this.inputs.get_mut(&changed_key) else {
                                return;
                            };
                            if value == slot.source_value {
                                return;
                            }
                            slot.source_value = value.clone();
                            let handler = slot.handler.clone();
                            this.dispatch(&handler, json!(value), cx);
                        });
                    self.inputs.insert(
                        key.clone(),
                        InputSlot {
                            input,
                            handler: handler.clone(),
                            source_value: value.clone(),
                            _subscription: subscription,
                        },
                    );
                }
                let slot = self.inputs.get_mut(&key).unwrap();
                slot.handler = handler.clone();
                slot.source_value = value.clone();
                if slot.input.read(cx).content.as_ref() != value {
                    slot.input
                        .update(cx, |input, cx| input.set_text(value.clone(), cx));
                }
                // The placeholder says what to type; the label stays for
                // assistive technology only.
                div()
                    .id(SharedString::from(format!("visual-input-{key}")))
                    .debug_selector({
                        let key = key.clone();
                        move || format!("visual-input-{key}")
                    })
                    .aria_label(label.clone())
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(content(0.14))
                    .child(slot.input.clone())
                    .into_any_element()
            }
            Node::Select {
                label,
                options,
                selected,
                handler,
            } => {
                // The options name themselves; the label stays for assistive
                // technology only.
                let mut choices = div()
                    .id(SharedString::from(format!("visual-select-{key}")))
                    .role(Role::Group)
                    .aria_label(label.clone())
                    .flex()
                    .flex_wrap()
                    .gap_1();
                for (i, option) in options.iter().enumerate() {
                    let handler = handler.clone();
                    let keyboard = handler.clone();
                    choices = choices.child(
                        button(SharedString::from(format!("visual-option-{key}-{i}")))
                            .debug_selector({
                                let key = key.clone();
                                move || format!("visual-option-{key}-{i}")
                            })
                            .aria_label(option.clone())
                            .child(option.clone())
                            .when(i == *selected, |d| {
                                d.bg(content(0.09))
                                    .border_color(accent_color())
                                    .text_color(content(1.))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dispatch(&handler, json!(i), cx)
                            }))
                            .on_key_down(cx.listener(move |this, event, _, cx| {
                                if activated(event) {
                                    this.dispatch(&keyboard, json!(i), cx);
                                    cx.stop_propagation();
                                }
                            })),
                    );
                }
                choices.into_any_element()
            }
            Node::Chart {
                chart_type,
                series,
                labels,
                height,
            } => charts::chart(
                *chart_type,
                series.clone(),
                labels.clone(),
                *height,
                self.motion,
                format!("visual-chart-{key}").into(),
            ),
            Node::Gauge {
                label,
                value,
                min,
                max,
                unit,
                color: token,
            } => charts::gauge(
                label.clone(),
                *value,
                *min,
                *max,
                unit.clone(),
                *token,
                self.motion,
            ),
            Node::Donut {
                slices,
                label,
                value,
            } => charts::donut(
                slices.clone(),
                label.clone(),
                value.clone(),
                self.motion,
                format!("visual-donut-{key}").into(),
            ),
            Node::Heatmap {
                values,
                rows,
                columns,
                color: token,
            } => charts::heatmap(
                values.clone(),
                rows.clone(),
                columns.clone(),
                *token,
                self.motion,
                format!("visual-heatmap-{key}").into(),
            ),
            Node::Progress {
                label,
                value,
                max,
                detail,
                color: token,
            } => charts::progress(
                label.clone(),
                *value,
                *max,
                detail.clone(),
                *token,
                self.motion,
            ),
            Node::Canvas {
                width,
                height,
                shapes,
            } => {
                let max_height = if self.focus.is_some() {
                    self.media_height(stage, *height).min(*height * 3.)
                } else {
                    stage.height(*height)
                };
                drawing(*width, *height, shapes.clone(), max_height)
            }
            Node::Scene {
                width: _,
                height,
                objects,
                camera,
            } => self.scene(
                key,
                *height,
                objects.clone().into(),
                camera.clone(),
                stage,
                cx,
            ),
        };
        if let Some(mark) = mark_key.and_then(|key| self.mark_button(&key, &self.title, cx)) {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .w_full()
                .child(element)
                .child(div().flex().justify_end().child(mark))
                .into_any_element();
        }
        match proof {
            Some(probe) => probe.wrap(element),
            None => element,
        }
    }
    fn scene(
        &mut self,
        key: String,
        height: f32,
        objects: std::sync::Arc<[SceneObject]>,
        camera: Camera,
        stage: Stage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let height = self.media_height(stage, height);
        let proof = self.checks.probe(&key);
        // Sibling models share only the user's orbit delta. Each keeps its
        // authored camera, projection, and texture, even when zoomed alone.
        let track = if matches!(stage, Stage::Standard) {
            key.clone()
        } else {
            key.rsplit_once('/')
                .map_or(&*key, |(parent, _)| parent)
                .to_owned()
        };
        let orbit = *self.orbits.entry(track.clone()).or_default();
        let wheel_key = track.clone();
        let keyboard_key = track.clone();
        let drag_key = track.clone();
        let cache = self.scene_cache.entry(key.clone()).or_default().clone();
        // Additional scenes retain the original vector drawing path.
        let allow_raster = self.raster_count < 8;
        if allow_raster {
            self.raster_count += 1;
        }
        let revision = self.revision;
        let in_focus = self.focus.is_some();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .child(
                div()
                    .id(SharedString::from(format!("visual-scene-{key}")))
                    .debug_selector({
                        let key = key.clone();
                        move || format!("visual-scene-{key}")
                    })
                    .w_full()
                    .focusable()
                    .tab_stop(true)
                    .aria_label(
                        "3B model. Oklarla döndür, artı ve eksiyle yakınlaştır, sıfırla ilk açıya dön.",
                    )
                    .h(px(height))
                    .overflow_hidden()
                    .rounded_lg()
                    .border_1()
                    .border_color(content(0.08))
                    .bg(gpui::linear_gradient(180.,
                        gpui::linear_color_stop(content(0.063),0.),
                        gpui::linear_color_stop(content(0.012),1.)))
                    .cursor(gpui::CursorStyle::OpenHand)
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let before = window.painted_primitive_count();
                                let scale=window.scale_factor();
                                let palette=(content(1.),accent_color());
                                let dimensions =
                                    [bounds.size.width.as_f32(), bounds.size.height.as_f32()];
                                let mut cached = cache.borrow_mut();
                                if cached.as_ref().is_none_or(|c| {
                                    c.revision != revision
                                        || c.dimensions != dimensions
                                        || c.orbit != orbit
                                        || c.palette!=palette || c.scale!=scale || (!allow_raster && c.image.is_some())
                                }) {
                                    let had_frame=cached.as_ref().is_some_and(|c|c.image.is_some() && c.revision==revision);
                                    if let Some(old)=cached.as_mut(){old.release(cx,Some(window));}
                                    let projection=Rc::new(scene::project(&objects,&camera,orbit,dimensions[0],dimensions[1]));
                                    let image=if allow_raster{projection.raster(dimensions,scale)}else{None};
                                    if in_focus && had_frame!=image.is_some(){
                                        let view=window.current_view();
                                        window.on_next_frame(move |_,cx|cx.notify(view));
                                        window.request_animation_frame();
                                    }
                                    *cached = Some(SceneCache {
                                        image, palette, scale,
                                        revision,
                                        dimensions,
                                        orbit,
                                        projection,
                                    });
                                }
                                if let Some(img)=&cached.as_ref().unwrap().image
                                    && window.paint_image(bounds,bounds,Default::default(),img.clone(),0,false).is_ok(){
                                    proof.record(bounds,!cached.as_ref().unwrap().projection.order.is_empty()
                                        && window.painted_primitive_count()>before,window);
                                    return;
                                }
                                let projection = cached.as_ref().unwrap().projection.clone();
                                drop(cached);
                                window.with_content_mask(
                                    Some(gpui::ContentMask { bounds }),
                                    |window| {
                                        for surface in &projection.order {
                                            match surface {
                                                scene::Surface::Face(index) => {
                                                    let face = &projection.faces[*index];
                                                    let mut fill = color(&face.color);
                                                    fill.l *= face.light;
                                                    paint_path(
                                                        &face.points,
                                                        bounds.origin,
                                                        1.,
                                                        0.,
                                                        true,
                                                        fill,
                                                        window,
                                                    );
                                                }
                                                scene::Surface::Stroke(index) => {
                                                    let stroke = &projection.strokes[*index];
                                                    paint_path(
                                                        &stroke.points,
                                                        bounds.origin,
                                                        1.,
                                                        stroke.width,
                                                        false,
                                                        color(&stroke.color),
                                                        window,
                                                    );
                                                }
                                            }
                                        }
                                    },
                                );
                                proof.record(bounds,window.painted_primitive_count()>before,window);
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            this.scene_drag = Some((drag_key.clone(), event.position));
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll_wheel(cx.listener(
                        move |this, event: &gpui::ScrollWheelEvent, _, cx| {
                            // Modifier zoom leaves ordinary transcript scrolling available.
                            if event.modifiers.control || event.modifiers.platform {
                                let orbit = this.orbits.entry(wheel_key.clone()).or_default();
                                orbit.zoom = (orbit.zoom
                                    * (event.delta.pixel_delta(px(16.)).y.as_f32() * 0.008).exp())
                                .clamp(0.15, 8.);
                                cx.notify();
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        let orbit = this.orbits.entry(keyboard_key.clone()).or_default();
                        if !orbit.adjust(&event.keystroke.key){return;}
                        cx.notify();
                        cx.stop_propagation();
                    })),
            )
            .when(!matches!(stage,Stage::LinkedPair),|d|d.child(self.camera_controls(&track,false,cx)))
            .into_any_element()
    }

    fn camera_controls(&self, key: &str, linked: bool, cx: &Context<Self>) -> Div {
        let track = key.to_owned();
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .w_full()
            .flex_wrap()
            .text_size(px(14.))
            .text_color(content(0.80))
            .child(div().flex_1().min_w(px(110.)).child(if linked {
                "Birini sürükle, ikisi birlikte dönsün."
            } else {
                "Sürükle ve döndür"
            }))
            .when(self.focus.is_some(), |d| {
                let mut controls = div().flex().flex_wrap().items_center().gap_1();
                for (shortcut, glyph, label) in [
                    ("left", "chevron-left", "Sola döndür"),
                    ("right", "chevron-right", "Sağa döndür"),
                    ("-", "minus-sign", "Uzaklaştır"),
                    ("+", "plus", "Yakınlaştır"),
                ] {
                    let target = key.to_owned();
                    let button = self
                        .action(
                            format!("camera-{shortcut}-{key}"),
                            "",
                            move |this, _, cx| {
                                this.orbits
                                    .entry(target.clone())
                                    .or_default()
                                    .adjust(shortcut);
                                cx.notify();
                            },
                            cx,
                        )
                        .aria_label(label)
                        .px_0()
                        .size(px(34.))
                        .child(crate::theme::icon(glyph, 16.));
                    controls = controls.child(button);
                }
                d.child(controls)
            })
            .child(
                self.action(
                    format!("visual-camera-reset-{key}"),
                    "İlk açı",
                    move |this, _, cx| {
                        this.orbits.remove(&track);
                        cx.notify();
                    },
                    cx,
                )
                .aria_label("Kamerayı ilk açıya getir"),
            )
    }
}

impl Render for VisualView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_some();
        if let Some(stage) = &mut self.focus {
            let viewport = _window.viewport_size();
            stage.height = viewport.height.as_f32();
            self.width.set(viewport.width.as_f32());
        }
        let showcase = matches!(self.tree, Some(Node::Showcase { .. }));
        let tree = self.tree.clone();
        let width = self.width.clone();
        let entity = cx.entity().downgrade();
        self.active.clear();
        self.raster_count = 0;
        let body = if let Some(tree) = tree {
            self.focus_content(&tree, cx)
        } else {
            div().into_any_element()
        };
        self.choices.retain(|key, _| self.active.contains(key));
        self.retain_previews(cx);
        self.deltas.retain(|key, _| self.active.contains(key));
        self.checks.retain(&self.active);
        self.inputs.retain(|key, _| self.active.contains(key));
        self.tracks.retain(|key, _| self.active.contains(key));
        self.orbits.retain(|key, _| self.active.contains(key));
        self.scene_cache.retain(|key, cell| {
            let active = self.active.contains(key);
            if !active && let Some(cache) = cell.borrow_mut().as_mut() {
                cache.release(cx, Some(_window));
            }
            active
        });
        self.media_bytes.set(
            self.retained_previews()
                + self.raster_count * 4 * 1024 * 1024
                + self
                    .deltas
                    .values()
                    .map(comparison::Delta::bytes)
                    .sum::<usize>(),
        );
        let inline = self.inline.clone();
        // A showcase starts with the decision, then puts the options directly
        // under it. Other embedded visuals retain their ordinary caption.
        let heading = match &inline {
            Some(caption) if showcase => Some(caption),
            Some(_) => None,
            None => Some(&self.title),
        };
        let header = self.visual_header(heading, showcase, cx);
        let (inline_header, stage_header) = if focused {
            (None, Some(header))
        } else {
            (Some(header), None)
        };
        let row_height = self.row_height.clone();
        let status = self.draw_status();
        let content_view = div()
            .id("native-session-visual")
            .debug_selector(|| "native-session-visual".into())
            .bg(surface())
            .when(!focused, |d| {
                d.border_1().border_color(content(0.14)).rounded(px(16.))
            })
            .p(px(if self.width.get() < 360. {
                12.
            } else if focused {
                24.
            } else {
                18.
            }))
            .font_family(crate::fonts::UI)
            .line_height(px(22.))
            .relative()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_3()
            .text_size(px(15.))
            .text_color(content(1.))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        if focused {
                            return;
                        }
                        row_height.set(bounds.size.height);
                        let old = (width.get() / 180.).floor();
                        width.set(bounds.size.width.as_f32());
                        if old != (width.get() / 180.).floor() {
                            let _ = entity.update(cx, |this, cx| this.changed(cx));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(inline_header)
            .children(
                self.speech
                    .error()
                    .map(|error| div().text_color(color(&ThemeColor::Negative)).child(error)),
            )
            .children(self.error.iter().map(|error| {
                div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(color(&ThemeColor::Negative))
                    .text_size(px(14.))
                    .text_color(color(&ThemeColor::Negative))
                    .child(format!("Görsel güncellenemedi. {error}"))
            }))
            .child(
                div()
                    .id("visual-content")
                    .debug_selector(|| "visual-content".into())
                    .aria_label(match status {
                        verification::Status::Pending => "Çizim bekleniyor",
                        verification::Status::Drawn => "İçerik çizildi",
                        verification::Status::Failed => "Önizleme sorunu",
                    })
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .child(body),
            )
            .children(self.inspection(cx))
            .children(
                inline
                    .as_ref()
                    .filter(|c| !showcase && !focused && !c.is_empty())
                    .map(|caption| {
                        div()
                            .text_size(px(14.))
                            .text_color(content(0.76))
                            .child(caption.clone())
                    }),
            )
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if !event.dragging() {
                    this.slider_drag = None;
                    this.scene_drag = None;
                    this.compare_drag = None;
                    return;
                }
                if let Some(track) = this.compare_drag.clone() {
                    this.move_divider(&track, event.position.x, cx);
                    cx.stop_propagation();
                }
                if this.slider_drag.is_some() {
                    this.slide(event.position.x, cx);
                    cx.stop_propagation();
                }
                if let Some((key, last)) = &mut this.scene_drag {
                    let delta = event.position - *last;
                    *last = event.position;
                    let orbit = this.orbits.entry(key.clone()).or_default();
                    orbit.yaw += delta.x.as_f32() * 0.01;
                    orbit.pitch = (orbit.pitch + delta.y.as_f32() * 0.01).clamp(-1.45, 1.45);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.slider_drag = None;
                    this.scene_drag = None;
                    this.compare_drag = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.slider_drag = None;
                    this.scene_drag = None;
                    this.compare_drag = None;
                }),
            );
        if let Some(header) = stage_header {
            self.stage_layout(header, content_view, _window, cx)
        } else {
            content_view.into_any_element()
        }
    }
}

fn node_at<'a>(mut node: &'a Node, key: &str) -> Option<&'a Node> {
    let mut parts = key.split('/');
    if parts.next() != Some("root") {
        return None;
    }
    for part in parts {
        let index = part.parse::<usize>().ok()?;
        node = match node {
            Node::Showcase { items, .. } => {
                let item = items.get(index / 2)?;
                if index % 2 == 0 {
                    &item.view
                } else {
                    item.details.as_ref()?
                }
            }
            Node::Column { children, .. }
            | Node::Row { children, .. }
            | Node::Grid { children, .. }
            | Node::Card { children, .. } => children.get(index)?,
            _ => return None,
        };
    }
    Some(node)
}

fn format_number(value: f64) -> String {
    if value.abs() >= 1_000_000. {
        format!("{:.1}m", value / 1_000_000.)
    } else if value.abs() >= 10_000. {
        format!("{:.1}k", value / 1_000.)
    } else if value.fract().abs() < 0.00001 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}
fn paint_path(
    points: &[[f32; 2]],
    origin: Point<Pixels>,
    scale: f32,
    width: f32,
    closed: bool,
    color: Hsla,
    window: &mut Window,
) {
    if points.is_empty() {
        return;
    }
    let mut path = if closed {
        PathBuilder::fill()
    } else {
        PathBuilder::stroke(px(width))
    };
    for (i, p) in points.iter().enumerate() {
        let p = origin + point(px(p[0] * scale), px(p[1] * scale));
        if i == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
    if closed {
        path.close();
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
fn text_pixels(size: TextSize) -> f32 {
    match size {
        TextSize::Caption => 13.,
        TextSize::Small => 14.,
        TextSize::Body => 16.,
        TextSize::Subtitle => 18.,
        TextSize::Title => 22.,
        TextSize::Hero => 34.,
    }
}

fn paint_label(
    text: String,
    at: Point<Pixels>,
    token: &ThemeColor,
    scale: f32,
    size: Option<TextSize>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let font_size = size.map_or(12., text_pixels) * scale.max(0.7);
    let mut font = window.text_style().font();
    if matches!(
        size,
        Some(TextSize::Subtitle | TextSize::Title | TextSize::Hero)
    ) {
        font.weight = FontWeight::SEMIBOLD;
    }
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: color(token),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text.into(), px(font_size), &[run], None);
    // A label's y is its baseline, as in SVG text and canvas fillText. A line
    // box of ascent + descent has no padding, so its top is one ascent above
    // the baseline.
    let _ = line.paint(
        at - point(px(0.), line.ascent),
        line.ascent + line.descent,
        gpui::TextAlign::Left,
        None,
        window,
        cx,
    );
}
fn drawing(width: f32, height: f32, shapes: Vec<Shape>, max_height: f32) -> AnyElement {
    div()
        .w_full()
        .aspect_ratio(width / height)
        .max_h(px(max_height))
        .overflow_hidden()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let scale = (bounds.size.width.as_f32() / width)
                        .min(bounds.size.height.as_f32() / height);
                    let origin = bounds.origin
                        + point(
                            px((bounds.size.width.as_f32() - width * scale) / 2.),
                            px(0.),
                        );
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        for shape in &shapes {
                            match shape {
                                Shape::Rect {
                                    x,
                                    y,
                                    width,
                                    height,
                                    radius,
                                    color: token,
                                } => window.paint_quad(
                                    fill(
                                        Bounds::new(
                                            origin + point(px(x * scale), px(y * scale)),
                                            size(px(width * scale), px(height * scale)),
                                        ),
                                        color(token),
                                    )
                                    .corner_radii(px(radius.unwrap_or_default() * scale)),
                                ),
                                Shape::Circle {
                                    x,
                                    y,
                                    radius,
                                    color: token,
                                } => {
                                    let points = (0..48)
                                        .map(|i| {
                                            let a = i as f32 * std::f32::consts::TAU / 48.;
                                            [x + radius * a.cos(), y + radius * a.sin()]
                                        })
                                        .collect::<Vec<_>>();
                                    paint_path(
                                        &points,
                                        origin,
                                        scale,
                                        0.,
                                        true,
                                        color(token),
                                        window,
                                    );
                                }
                                Shape::Line {
                                    x1,
                                    y1,
                                    x2,
                                    y2,
                                    width,
                                    color: token,
                                } => paint_path(
                                    &[[*x1, *y1], [*x2, *y2]],
                                    origin,
                                    scale,
                                    width * scale,
                                    false,
                                    color(token),
                                    window,
                                ),
                                Shape::Polyline {
                                    points,
                                    width,
                                    color: token,
                                } => paint_path(
                                    points,
                                    origin,
                                    scale,
                                    width * scale,
                                    false,
                                    color(token),
                                    window,
                                ),
                                Shape::Label {
                                    x,
                                    y,
                                    text,
                                    size,
                                    color: token,
                                } => paint_label(
                                    text.clone(),
                                    origin + point(px(x * scale), px(y * scale)),
                                    token,
                                    scale,
                                    *size,
                                    window,
                                    cx,
                                ),
                            }
                        }
                    });
                },
            )
            .size_full(),
        )
        .into_any_element()
}
