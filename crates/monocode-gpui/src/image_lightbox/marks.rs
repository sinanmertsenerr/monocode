//! Image coordinates are fractions of the entire raster, including the part
//! outside the viewport. Only the handles and hit slop use screen pixels.
use super::*;
use gpui::{Div, FontWeight, PathBuilder, rgb};

pub(super) const LIMIT: usize = 9;
pub(super) const BLUE: u32 = 0x155aca;

pub(super) fn normalize(p: Point<Pixels>, image: Bounds<Pixels>) -> Point<f32> {
    let axis =
        |d: Pixels, length: Pixels| (d.as_f32() / length.as_f32().max(f32::EPSILON)).clamp(0., 1.);
    point(
        axis(p.x - image.left(), image.size.width),
        axis(p.y - image.top(), image.size.height),
    )
}

pub(super) fn project(p: Point<f32>, image: Bounds<Pixels>) -> Point<Pixels> {
    image.origin + point(image.size.width * p.x, image.size.height * p.y)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Mark {
    pub start: Point<f32>,
    pub end: Point<f32>,
}

impl Mark {
    pub fn at(start: Point<f32>) -> Self {
        Self { start, end: start }
    }

    fn resolved(self, image: Bounds<Pixels>) -> Self {
        let delta = project(self.end, image) - project(self.start, image);
        if delta.x.abs() < px(4.) || delta.y.abs() < px(4.) {
            return Self::at(self.start);
        }
        Self {
            start: self.start.min(&self.end),
            end: self.start.max(&self.end),
        }
    }

    pub fn bounds(self, image: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds::from_corners(project(self.start, image), project(self.end, image))
    }

    /// Keep exact positions available to assistive technology. The message
    /// already carries the numbered PNG, so it only needs a short location.
    pub fn location(self) -> &'static str {
        let center = (self.start + self.end) * 0.5;
        let cell = |v: f32| ((v * 3.) as usize).min(2);
        [
            ["Sol üst", "Üst orta", "Sağ üst"],
            ["Sol orta", "Orta", "Sağ orta"],
            ["Sol alt", "Alt orta", "Sağ alt"],
        ][cell(center.y)][cell(center.x)]
    }

    pub fn describe(self, number: usize) -> String {
        let axis = |a: f32, b: f32| {
            if a == b {
                format!("%{:.0}", a * 100.)
            } else {
                format!("%{:.0}–%{:.0}", a * 100., b * 100.)
            }
        };
        let kind = if self.start == self.end {
            ""
        } else {
            "Alan · "
        };
        format!(
            "{number}. {kind}x {}, y {}",
            axis(self.start.x, self.end.x),
            axis(self.start.y, self.end.y)
        )
    }
}

/// Keep the selected pixel visible. Prefer a badge above it, flipping at the
/// edges. Both the PNG and the live overlay use this layout.
pub(super) fn badge(
    anchor: Point<Pixels>,
    visible: Bounds<Pixels>,
    scale: f32,
    occupied: &[Point<Pixels>],
) -> Point<Pixels> {
    let radius = px(14. * scale);
    let inset = |v: Pixels, lo: Pixels, hi: Pixels| {
        if hi - lo < radius * 2. {
            (lo + hi) / 2.
        } else {
            v.clamp(lo + radius, hi - radius)
        }
    };
    let mut best = anchor;
    let mut best_gap = f64::NEG_INFINITY;
    // For nearby targets, try successively wider rings. Prefer the closest
    // clear position, or the least overlap on a tiny preview.
    for ring in 0..=occupied.len() {
        let offset = px((18. + ring as f32 * 30.) * scale);
        for (x, y) in [
            (1., -1.),
            (-1., -1.),
            (1., 1.),
            (-1., 1.),
            (1., 0.),
            (0., -1.),
            (-1., 0.),
            (0., 1.),
        ] {
            let candidate = point(
                inset(anchor.x + offset * x, visible.left(), visible.right()),
                inset(anchor.y + offset * y, visible.top(), visible.bottom()),
            );
            let gap = occupied
                .iter()
                .map(|&p| (p - candidate).magnitude() - 28. * f64::from(scale))
                .fold(
                    (anchor - candidate).magnitude() - 19. * f64::from(scale),
                    f64::min,
                );
            if gap >= 0. {
                return candidate;
            }
            if gap > best_gap {
                best = candidate;
                best_gap = gap;
            }
        }
    }
    best
}

#[derive(Default)]
pub(super) struct Markup {
    pub marks: Vec<Mark>,
    pub notes: Vec<Entity<crate::input::Input>>,
    pub selected: usize,
    // The screen-space origin distinguishes pointer movement from a change
    // in the image transform between press and release.
    pub drag: Option<(Point<Pixels>, Mark)>,
    pub keyboard: Option<Mark>,
    pub pending: Option<PendingFeedback>,
    pub error: Option<SharedString>,
}

impl Markup {
    pub fn editable(&self) -> bool {
        self.pending.is_none() && self.marks.len() < LIMIT
    }

    pub fn preview(&self) -> Option<Mark> {
        self.drag
            .map(|(_, mark)| mark)
            .or(self.keyboard.filter(|m| m.start != m.end))
    }

    pub fn can_confirm(&self) -> bool {
        self.pending.is_none() && self.preview().is_none() && !self.marks.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        self.pending.is_none() && (self.preview().is_some() || !self.marks.is_empty())
    }

    pub fn undo(&mut self) {
        if self.preview().is_some() {
            self.drag = None;
            self.keyboard = self.keyboard.map(|cursor| Mark::at(cursor.end));
        } else {
            self.marks.pop();
            self.notes.truncate(self.marks.len());
            self.selected = self.selected.min(self.marks.len().saturating_sub(1));
        }
        self.error = None;
    }

    pub fn update_drag(&mut self, p: Point<Pixels>, image: Bounds<Pixels>) {
        if let Some((down, drag)) = &mut self.drag {
            drag.end = if (p - *down).magnitude() < 4. {
                drag.start
            } else {
                normalize(p, image)
            };
        }
    }

    pub fn finish_drag(&mut self, p: Point<Pixels>, image: Bounds<Pixels>) {
        self.update_drag(p, image);
        if let Some((_, drag)) = self.drag.take() {
            self.place(drag, image);
        }
    }

    pub fn place(&mut self, mark: Mark, image: Bounds<Pixels>) {
        if self.editable() && !image.is_empty() {
            self.selected = self.marks.len();
            self.marks.push(mark.resolved(image));
            self.error = None;
        }
    }

    pub fn overlay(
        &self,
        image: Bounds<Pixels>,
        stage: Bounds<Pixels>,
        cx: &Context<ImageLightbox>,
    ) -> Vec<gpui::AnyElement> {
        let visible = image.intersect(&stage);
        let mut layers = Vec::new();
        let mut badges = Vec::new();
        let mut numbers = Vec::new();
        for (index, mark) in self
            .marks
            .iter()
            .copied()
            .chain(self.preview().map(|m| m.resolved(image)))
            .enumerate()
        {
            let number = index + 1;
            let area = mark.bounds(image);
            let origin = area.origin - image.origin;
            if !area.is_empty() {
                layers.push(
                    div()
                        .absolute()
                        .left(origin.x)
                        .top(origin.y)
                        .w(area.size.width)
                        .h(area.size.height)
                        .debug_selector(move || format!("lightbox-area-{number}"))
                        .border_2()
                        .border_color(rgb(BLUE))
                        .child(div().size_full().border_1().border_color(white(0.95)))
                        .into_any_element(),
                );
            }
            if !visible.dilate(px(0.5)).contains(&area.origin) {
                continue;
            }
            let center = badge(area.origin, visible, 1., &badges);
            badges.push(center);
            let local = center - image.origin;
            layers.push(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (width, color) in [(4., white(1.)), (2., rgb(BLUE).into())] {
                            let mut line = PathBuilder::stroke(px(width));
                            line.move_to(bounds.origin + origin);
                            line.line_to(bounds.origin + local);
                            if let Ok(path) = line.build() {
                                window.paint_path(path, color);
                            }
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .into_any_element(),
            );
            layers.push(
                dot(origin, 10.)
                    .debug_selector(move || format!("lightbox-target-{number}"))
                    .into_any_element(),
            );
            numbers.push(
                dot(local, 26.)
                    .id(("lightbox-pin", number))
                    .debug_selector(move || format!("lightbox-pin-{number}"))
                    .role(Role::Image)
                    .aria_label(mark.describe(number))
                    .when(self.pending.is_none() && index < self.marks.len(), |d| {
                        d.role(Role::Button)
                            .aria_label(format!("{} · Notu düzenle", mark.describe(number)))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.select_note(index, w, cx)),
                            )
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(white(1.))
                    .text_size(px(14.))
                    .line_height(px(18.))
                    .font_weight(FontWeight::BOLD)
                    .child(number.to_string())
                    .into_any_element(),
            );
        }
        layers.extend(numbers);
        if let Some(cursor) = self.keyboard
            && self.editable()
        {
            let p = project(cursor.end, image) - image.origin;
            layers.push(
                div()
                    .absolute()
                    .left(p.x - px(8.))
                    .top(p.y - px(8.))
                    .size(px(16.))
                    .debug_selector(|| "lightbox-cursor".into())
                    .rounded_full()
                    .border_2()
                    .border_color(white(1.))
                    .shadow_md()
                    .child(
                        div()
                            .size_full()
                            .rounded_full()
                            .border_2()
                            .border_color(black(0.95)),
                    )
                    .into_any_element(),
            );
        }
        layers
    }
}

fn dot(center: Point<Pixels>, side: f32) -> Div {
    div()
        .absolute()
        .left(center.x - px(side / 2.))
        .top(center.y - px(side / 2.))
        .size(px(side))
        .rounded_full()
        .border_2()
        .border_color(white(1.))
        .bg(rgb(BLUE))
        .shadow_md()
}
