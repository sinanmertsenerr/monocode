//! Keep the live view mounted while its row is virtualized. The originating
//! session owns it, so switching tabs can never leave another chat on screen.
use super::*;
use crate::visuals::{FocusClosed, OpenFocus, VisualView};

pub(super) struct Active {
    view: Entity<VisualView>,
    session: i64,
    _closed: Subscription,
}

impl Active {
    pub(super) fn overlay(&self) -> impl IntoElement + use<> {
        gpui::deferred(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(self.view.clone()),
        )
        .with_priority(90)
    }
}

impl Shell {
    /// Keyboard activation does not run the split pane's mouse handler.
    /// Only a visible child may change focus. A stale action cannot open a tab.
    pub(super) fn focus_visual_origin(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.deleting.contains(&id) || !self.sessions.contains_key(&id) || self.app_view_open() {
            return false;
        }
        if self.workspace.active != Some(id) {
            if !self.active_leaves().iter().any(|leaf| leaf.id == id) {
                return false;
            }
            self.focus_pane(id, window, cx);
        }
        self.workspace.active == Some(id)
    }
    pub(super) fn mark_visual(
        &mut self,
        request: &crate::visuals::MarkFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.image_lightbox.is_some()
            || !self.visual_stage.as_ref().is_some_and(|stage| {
                request.owner == stage.view && Some(stage.session) == self.workspace.active
            })
        {
            return;
        }
        let open = crate::image_lightbox::Open {
            session: self.visual_stage.as_ref().map(|s| s.session),
            source: crate::image_lightbox::Source::Preview(request.frame.clone()),
            alt: request.alt.clone(),
        };
        self.open_image(&open, window, cx);
        if let Some(preview) = &self.image_lightbox {
            preview.view.update(cx, |v, cx| v.start_marking(window, cx));
        }
    }

    pub(super) fn open_visual_stage(
        &mut self,
        open: &OpenFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.visual_stage.is_some() || self.image_lightbox.is_some() {
            return;
        }
        let Some(view) = open.0.upgrade() else { return };
        let Some(session) = view.read(cx).session else {
            return;
        };
        if !self
            .sessions
            .get(&session)
            .is_some_and(|chat| chat.read(cx).transcript.read(cx).contains_visual(&view))
            || !self.focus_visual_origin(session, window, cx)
        {
            return;
        }
        let closed = cx.subscribe(&view, |this, view, _: &FocusClosed, cx| {
            if this.visual_stage.as_ref().is_some_and(|s| s.view == view) {
                this.visual_stage = None;
                cx.notify();
            }
        });
        view.update(cx, |v, cx| v.enter_focus(window, cx));
        self.visual_stage = Some(Active {
            view,
            session,
            _closed: closed,
        });
        cx.notify();
    }

    pub(super) fn validate_visual_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.validate_image_owner(window, cx);
        if let Some(stage) = &self.visual_stage
            && (self.workspace.active != Some(stage.session)
                || self.deleting.contains(&stage.session)
                || !self.sessions.contains_key(&stage.session)
                || self.app_view_open())
        {
            self.dismiss_visual_stage(window, cx);
        }
    }

    pub(super) fn dismiss_visual_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(stage) = self.visual_stage.take() {
            stage
                .view
                .update(cx, |view, cx| view.leave_focus(window, cx));
            cx.notify();
        }
    }
}
