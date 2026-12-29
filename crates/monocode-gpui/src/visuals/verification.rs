//! Evidence for the current native view. Layout, parsing, placeholder text
//! and offscreen paint passes cannot acknowledge the actual output.
use super::*;
use gpui::{
    App, Element, ElementId, FrameSubmission, GlobalElementId, InspectorElementId, LayoutId,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Status {
    #[default]
    Pending,
    Drawn,
    Failed,
}

#[derive(Clone, Default)]
pub(crate) struct Probe(Rc<RefCell<Option<(FrameSubmission, Status)>>>);

impl Probe {
    fn status(&self) -> Status {
        match &*self.0.borrow() {
            Some((frame, state)) if frame.submitted() => *state,
            _ => Status::Pending,
        }
    }

    pub(super) fn record(&self, bounds: Bounds<Pixels>, painted: bool, window: &mut Window) {
        let visible = bounds
            .intersect(&window.content_mask().bounds)
            .intersect(&Bounds::new(point(px(0.), px(0.)), window.viewport_size()));
        if !window.is_visible() || visible.is_empty() || (!painted && bounds != visible) {
            return;
        }
        let state = if painted {
            Status::Drawn
        } else {
            Status::Failed
        };
        let last = self.status();
        if last == state {
            return;
        }
        self.0.replace(Some((window.frame_submission(), state)));
        if !painted || last == Status::Failed {
            // Repaint only on a failure transition. A successful output needs
            // no extra frame, and ordinary scrolling cannot schedule a loop.
            let view = window.current_view();
            window.on_next_frame(move |_, cx| cx.notify(view));
            window.request_animation_frame();
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.status() == Status::Failed
    }
    pub(crate) fn wrap(&self, child: AnyElement) -> AnyElement {
        Measured {
            child,
            probe: self.clone(),
        }
        .into_any_element()
    }
}

#[derive(Default)]
pub(super) struct Checks {
    entries: HashMap<String, Probe>,
    pub(super) inspecting: bool,
}

impl Checks {
    pub(super) fn probe(&mut self, key: &str) -> Probe {
        self.entries.entry(key.to_owned()).or_default().clone()
    }
    pub(super) fn forget(&mut self, key: &str) {
        self.entries.remove(key);
    }
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
    pub(super) fn retain(&mut self, active: &HashSet<String>) {
        self.entries.retain(|key, _| active.contains(key));
    }
    fn status(&self) -> Status {
        if self.entries.values().any(|p| p.status() == Status::Failed) {
            Status::Failed
        } else if self.entries.is_empty()
            || self.entries.values().any(|p| p.status() == Status::Pending)
        {
            Status::Pending
        } else {
            Status::Drawn
        }
    }
}

// This forwards layout exactly. There is no wrapper div, background, or extra
// focus target whose own paint could count as the content being inspected.
struct Measured {
    child: AnyElement,
    probe: Probe,
}

impl IntoElement for Measured {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}
impl Element for Measured {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let before = window.painted_primitive_count();
        self.child.paint(window, cx);
        self.probe
            .record(bounds, window.painted_primitive_count() > before, window);
    }
}

impl VisualView {
    pub(super) fn draw_status(&self) -> Status {
        if self.error.is_some() || self.previews.values().any(preview::Slot::failed) {
            return Status::Failed;
        }
        if self.previews.values().any(preview::Slot::pending) {
            return Status::Pending;
        }
        self.checks.status()
    }

    pub(super) fn inspection(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let failed = self.checks.status() == Status::Failed;
        if !failed && !self.checks.inspecting {
            return None;
        }
        let label = match self.draw_status() {
            Status::Drawn => "Görünür içerik pencereye çizildi.",
            Status::Pending => "Bazı bölümler yükleniyor veya ekranın dışında.",
            Status::Failed => "Bir bölüm görüntülenemedi.",
        };
        let mut line = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_size(px(14.))
            .text_color(if failed {
                color(&ThemeColor::Negative)
            } else {
                content(0.86)
            })
            .child(label);
        if self.checks.inspecting && self.analysis.ranked.is_some() {
            line = line.child(if self.analysis.on_device {
                "Özetin cümlelerini Apple Intelligence cihazda seçti."
            } else {
                "Özet, yanıttaki cümlelerden cihazda seçildi."
            });
        }
        if failed {
            line = line.child(self.action(
                "visual-repaint".into(),
                "Yeniden çiz",
                |this, _, cx| {
                    this.checks.clear();
                    this.clear_scenes(cx);
                    this.changed(cx);
                },
                cx,
            ));
        }
        Some(line.into_any_element())
    }
}
