//! A user-armed surface. Only the native preview slot owns the path and status.
//! Neither the JS visual program nor the web page gets a channel back to the app.
use block2::{DynBlock, RcBlock};
use gpui::{
    AnyElement, App, Bounds, Hitbox, HitboxBehavior, Pixels, Subscription, Task, Window, canvas,
    div, point, prelude::*, px,
};
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::{NSView, NSWindowOrderingMode};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    ffi::{CString, c_char},
    path::{Component, Path},
    rc::{Rc, Weak},
};

unsafe extern "C" {
    fn mc_chat_live(
        file: *const c_char,
        kind: u8,
        initial: bool,
        changed: &DynBlock<dyn Fn(i32, *const u8, usize)>,
    ) -> *mut NSView;
    fn mc_chat_live_close(view: *const NSView);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Loading,
    Ready,
    Failed(&'static str),
}

impl Status {
    // Only fixed codes cross the native boundary, never a URL or a system error.
    fn received(code: i32) -> Self {
        match code {
            1 => Self::Ready,
            2 => Self::Failed("Dosya okunamadı."),
            3 => Self::Failed("Bu medya oynatılamıyor."),
            4 => Self::Failed("Tasarım yüklenemedi."),
            5 => Self::Failed("HTML dosyası 2 MB'ı aşıyor."),
            6 => Self::Failed("Önizleme zaman aşımına uğradı."),
            8 => Self::Failed("GLB modeli okunamadı veya desteklenmiyor."),
            9 => Self::Failed("GLB dosyası 32 MB’ı aşıyor."),
            11 => Self::Failed("Sayfa boş görünüyor. Tasarımın tüm içeriği tek dosyada olmalı."),
            _ => Self::Failed("Önizleme açılamadı."),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    Video = 0,
    Audio = 1,
    Html = 2,
    Glb = 3,
    Interactive = 4,
}

pub(super) struct Live(Rc<Session>);

struct Session {
    path: CString,
    kind: Kind,
    autoplay: Cell<bool>,
    status: Cell<Status>,
    captured: Cell<bool>,
    snapshot: RefCell<Option<Vec<u8>>>,
    host: RefCell<Option<Hosted>>,
}

impl Live {
    /// Pass only the canonical Artifact.path returned by Scope::resolve.
    /// Construction is inert. The first visible paint consumes the play gesture.
    pub(super) fn new(path: &Path) -> Option<Self> {
        Self::arm(path, false)
    }

    /// No file, including an HTML one, opts into scripting by its name alone.
    pub(super) fn interactive(path: &Path) -> Option<Self> {
        Self::arm(path, true)
    }

    pub(super) fn scripted(&self) -> bool {
        matches!(self.0.kind, Kind::Interactive)
    }

    pub(super) fn expired(&self) -> bool {
        self.scripted()
            && !self.0.autoplay.get()
            && self.0.host.borrow().is_none()
            && !matches!(self.status(), Status::Failed(_))
    }

    fn arm(path: &Path, scripts: bool) -> Option<Self> {
        let name = path.to_str()?;
        if !path.is_absolute()
            || name.starts_with("//")
            || name.contains("://")
            || path.components().any(|c| c == Component::ParentDir)
        {
            return None;
        }
        let kind = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "html" | "htm" if scripts => Kind::Interactive,
            _ if scripts => return None,
            "mov" | "mp4" | "m4v" | "mkv" | "webm" | "avi" | "mpg" | "mpeg" => Kind::Video,
            "wav" | "aiff" | "aif" | "aac" | "caf" | "mp3" | "m4a" | "flac" => Kind::Audio,
            "html" | "htm" => Kind::Html,
            "glb" => Kind::Glb,
            _ => return None,
        };
        Some(Self(Rc::new(Session {
            path: CString::new(name).ok()?,
            kind,
            autoplay: Cell::new(true),
            status: Cell::new(Status::Loading),
            captured: Cell::new(false),
            snapshot: RefCell::default(),
            host: RefCell::default(),
        })))
    }

    pub(super) fn status(&self) -> Status {
        self.0.status.get()
    }

    /// Loading an item and mounting its native surface are separate events.
    /// A web document also needs a real WebKit snapshot before verification.
    pub(super) fn displayed(&self) -> bool {
        self.status() == Status::Ready
            && (!matches!(self.0.kind, Kind::Html | Kind::Interactive) || self.0.captured.get())
            && self.0.host.borrow().as_ref().is_some_and(|host| {
                !host.clip.isHidden()
                    && host.clip.window().is_some()
                    && host.clip.bounds().size.width > 0.
                    && host.clip.bounds().size.height > 0.
            })
    }

    /// Takes the first finished web page's PNG. A new paint is requested
    /// on arrival, independently of the earlier Ready notification.
    pub(super) fn snapshot(&self) -> Option<Vec<u8>> {
        self.0.snapshot.take()
    }

    pub(super) fn element(&self) -> AnyElement {
        let session = Rc::downgrade(&self.0);
        let message = match self.status() {
            Status::Loading => "Yükleniyor…",
            Status::Ready if self.scripted() && !self.0.captured.get() => {
                "İlk görünüm hazırlanıyor…"
            }
            Status::Ready => "",
            Status::Failed(reason) => reason,
        };
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(message)
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        let id = ("chat-live", session.as_ptr() as usize).into();
                        window.with_global_id(id, |id, window| {
                            window.with_element_state(id, |lease: Option<Rc<Lease>>, window| {
                                let lease =
                                    lease.unwrap_or_else(|| Lease::new(session, window, cx));
                                let weak = Rc::downgrade(&lease);
                                let mask = window.content_mask().bounds;
                                let view = window.current_view();
                                // Hit testing and focus must use the frame containing this
                                // hitbox, including deferred menus and the lightbox.
                                window.defer(cx, move |window, cx| {
                                    if let Some(lease) = weak.upgrade()
                                        && let Some(session) = lease.session.upgrade()
                                    {
                                        session.present(bounds, mask, &hitbox, view, window, cx);
                                    }
                                });
                                ((), lease)
                            });
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}

// GPUI retains element state across cached paints but drops it immediately
// when a row leaves the tree. A retained transcript slot must not keep playing.
struct Lease {
    session: Weak<Session>,
    _visibility: Subscription,
    _workspace: Option<Subscription>,
}

impl Lease {
    fn new(session: Weak<Session>, window: &mut Window, cx: &mut App) -> Rc<Self> {
        let view = window.current_view();
        let weak = session.clone();
        let visibility = window.observe_window_visibility(move |_, window, cx| {
            if !window.is_visible()
                && let Some(session) = weak.upgrade()
            {
                session.hide();
            }
            cx.notify_paint(view);
        });
        // A cached transcript need not repaint when the workspace puts a
        // modal over it. Invalidate this one visual on those shell changes.
        let workspace = window
            .root::<crate::shell::Shell>()
            .flatten()
            .filter(|root| root.entity_id() != view)
            .map(|root| window.observe(&root, cx, move |_, _, cx| cx.notify_paint(view)));
        Rc::new(Self {
            session,
            _visibility: visibility,
            _workspace: workspace,
        })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(session) = self.session.upgrade() {
            session.host.take();
        }
    }
}

fn covered(window: &Window, hitbox: &Hitbox, visible: Bounds<Pixels>) -> bool {
    if window.has_active_prompt()
        || window.context_stack().iter().any(|context| {
            [
                "ImageLightbox",
                "Prompt",
                "PopoverMenu",
                "QuitGuard",
                "Completion",
                "GitPicker",
                "WorktreeSwitcher",
                "SessionFolderPicker",
            ]
            .iter()
            .any(|key| context.contains(key))
        })
    {
        return true;
    }
    // AppKit subviews sit above GPUI. Check the clipped area independently
    // of the current pointer position, including keyboard-opened overlays.
    let sample = [0.01, 0.5, 0.99];
    sample.into_iter().any(|x| {
        sample.into_iter().any(|y| {
            !hitbox.is_hovered_at(
                visible.origin + point(visible.size.width * x, visible.size.height * y),
                window,
            )
        })
    })
}

fn frames(
    bounds: Bounds<Pixels>,
    mask: Bounds<Pixels>,
    zoom: f32,
    height: f64,
    flipped: bool,
) -> Option<(NSRect, NSRect)> {
    let clip = bounds.intersect(&mask).map(|v| v * zoom);
    let full = bounds.map(|v| v * zoom);
    if !(clip.size.width > px(0.) && clip.size.height > px(0.))
        || !height.is_finite()
        || ![
            clip.left(),
            clip.right(),
            clip.top(),
            clip.bottom(),
            full.left(),
            full.right(),
            full.top(),
            full.bottom(),
        ]
        .into_iter()
        .all(|v| v.as_f32().is_finite())
    {
        return None;
    }
    let y = if flipped {
        f64::from(clip.top())
    } else {
        height - f64::from(clip.bottom())
    };
    let outer = NSRect::new(
        NSPoint::new(f64::from(clip.left()), y),
        NSSize::new(f64::from(clip.size.width), f64::from(clip.size.height)),
    );
    // The inner clip is an ordinary (unflipped) NSView even if GPUI is flipped.
    let inner = NSRect::new(
        NSPoint::new(
            f64::from(full.left() - clip.left()),
            f64::from(clip.bottom() - full.bottom()),
        ),
        NSSize::new(f64::from(full.size.width), f64::from(full.size.height)),
    );
    Some((outer, inner))
}

impl Session {
    fn archive(&self, kind: Kind, bytes: Vec<u8>) {
        // The scripted surface must still be hidden when Swift seals its
        // single initial PNG. Never accept a normal web capture in that mode.
        if matches!(kind, Kind::Html | Kind::Interactive)
            && kind == self.kind
            && self.status.get() == Status::Ready
            && !self.captured.replace(true)
        {
            self.snapshot.replace(Some(bytes));
        }
    }

    fn consume_permission(&self) -> bool {
        !matches!(self.kind, Kind::Interactive) || self.autoplay.replace(false)
    }

    fn hide(&self) -> bool {
        if matches!(self.kind, Kind::Interactive) {
            // Hidden WebKit pages may still run timers. Destroy the surface;
            // a fresh, explicit click is required when the row comes back.
            return self.host.take().is_some();
        }
        if let Some(host) = self.host.borrow().as_ref() {
            host.clip.setHidden(true);
        }
        false
    }

    fn present(
        self: &Rc<Self>,
        bounds: Bounds<Pixels>,
        mask: Bounds<Pixels>,
        hitbox: &Hitbox,
        view: gpui::EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        if matches!(self.status.get(), Status::Failed(_)) {
            self.host.take();
            return;
        }
        let mask = mask.intersect(&Bounds::new(Default::default(), window.viewport_size()));
        let visible = bounds.intersect(&mask);
        if !window.is_visible()
            || visible.size.width <= px(0.)
            || visible.size.height <= px(0.)
            || covered(window, hitbox, visible)
        {
            if self.hide() {
                cx.notify_paint(view);
            }
            return;
        }
        let Some((parent, mtm)) = parent(window) else {
            self.fail(view, cx);
            return;
        };
        let Some((rect, frame)) = frames(
            bounds,
            mask,
            window.content_zoom(),
            parent.bounds().size.height,
            parent.isFlipped(),
        ) else {
            if self.hide() {
                cx.notify_paint(view);
            }
            return;
        };
        if self.host.borrow().is_none() {
            if !self.consume_permission() {
                cx.notify_paint(view);
                return;
            }
            let Some(host) = Hosted::new(self, rect, mtm, view, cx) else {
                self.fail(view, cx);
                return;
            };
            self.host.replace(Some(host));
        }
        if let Some(host) = self.host.borrow().as_ref() {
            if host.clip.frame() != rect {
                host.clip.setFrame(rect);
            }
            if host.content.frame() != frame {
                host.content.setFrame(frame);
            }
            if unsafe { host.clip.superview() }
                .as_deref()
                .is_none_or(|v| !std::ptr::eq(v, parent))
            {
                parent.addSubview_positioned_relativeTo(
                    &host.clip,
                    NSWindowOrderingMode::Above,
                    None,
                );
            }
            if host.clip.isHidden() {
                host.clip.setHidden(false);
            }
        }
    }

    fn fail(&self, view: gpui::EntityId, cx: &mut App) {
        self.host.take();
        self.status.set(Status::received(0));
        cx.notify_paint(view);
    }
}

fn parent(window: &Window) -> Option<(&NSView, MainThreadMarker)> {
    let mtm = MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // GPUI retains the NSView for the lifetime of this window borrow.
    Some((unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() }, mtm))
}

enum Event {
    Expired,
    Status(Status),
    Snapshot(Kind, Vec<u8>),
}

struct Hosted {
    clip: Retained<NSView>,
    content: Retained<NSView>,
    _events: Task<()>,
}

impl Hosted {
    fn new(
        session: &Rc<Session>,
        rect: NSRect,
        mtm: MainThreadMarker,
        view: gpui::EntityId,
        cx: &mut App,
    ) -> Option<Self> {
        // At most one ready event, one optional PNG, then a terminal error.
        let (tx, rx) = async_channel::bounded(3);
        // Never reenter a GPUI borrow from KVO or a delegate callback.
        let changed = RcBlock::new(move |code: i32, bytes: *const u8, len: usize| {
            let event = if code == 10 {
                Event::Expired
            } else if matches!(code, 7 | 12) {
                if bytes.is_null() || !(1..=8 * 1024 * 1024).contains(&len) {
                    return;
                }
                // ChatLive.swift lends Data's immutable buffer for this call only.
                let kind = if code == 12 {
                    Kind::Interactive
                } else {
                    Kind::Html
                };
                Event::Snapshot(
                    kind,
                    unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec(),
                )
            } else {
                Event::Status(Status::received(code))
            };
            let _ = tx.try_send(event);
        });
        // Swift copies the block and returns one retained NSView on the main thread.
        let content = unsafe {
            Retained::from_raw(mc_chat_live(
                session.path.as_ptr(),
                session.kind as u8,
                match session.kind {
                    Kind::Html | Kind::Interactive => !session.captured.get(),
                    Kind::Glb => false,
                    Kind::Audio | Kind::Video => session.autoplay.replace(false),
                },
                &changed,
            ))?
        };
        let clip = NSView::initWithFrame(NSView::alloc(mtm), rect);
        clip.setWantsLayer(true);
        clip.setClipsToBounds(true);
        clip.addSubview(&content);
        if session.status.replace(Status::Loading) != Status::Loading {
            cx.notify_paint(view);
        }
        let weak = Rc::downgrade(session);
        let events = cx.spawn(async move |cx| {
            while let Ok(event) = rx.recv().await {
                let Some(session) = weak.upgrade() else { break };
                match event {
                    Event::Expired => {
                        session.host.take();
                        session.status.set(Status::Loading);
                    }
                    Event::Status(status) => session.status.set(status),
                    Event::Snapshot(kind, bytes) => session.archive(kind, bytes),
                }
                cx.update(|cx| cx.notify_paint(view));
            }
        });
        Some(Self {
            clip,
            content,
            _events: events,
        })
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // Invalidate pending work before removing AppKit's retain on the view.
        unsafe { mc_chat_live_close(Retained::as_ptr(&self.content)) };
        self.clip.removeFromSuperview();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};
    use objc2_foundation::{NSPoint, NSSize};

    #[test]
    fn only_local_media_html_and_glb_can_be_armed_without_opening_a_file() {
        for file in [
            "/a/Örnek.MP4",
            "/a/play me.M4a",
            "/a/page.HTM",
            "/a/a.html",
            "/a/model.GLB",
        ] {
            assert!(Live::new(Path::new(file)).is_some(), "{file}");
        }
        for file in [
            "relative.mov",
            "remote://host/song.mp3",
            "https://example.org/cover.html",
            "//server/share/clip.mov",
            "/a/../file.html",
            "/a/movie.m3u8",
            "/a/page.html.js",
            "/a/cover.svg",
            "/a/model.gltf",
            "/a/scene.blend",
            "/a/scene.glb.js",
            "/a/bad\0.wav",
        ] {
            assert!(Live::new(Path::new(file)).is_none(), "{file:?}");
        }
    }

    #[test]
    fn archive_is_an_optional_single_delivery_after_web_readiness() {
        let web = Live::new(Path::new("/project/design.html")).unwrap();
        assert_eq!(web.status(), Status::Loading);
        assert_eq!(web.snapshot(), None);
        web.0.archive(Kind::Html, vec![1]);
        assert_eq!(web.snapshot(), None);
        web.0.status.set(Status::Ready);
        web.0.archive(Kind::Html, vec![1, 2, 3]);
        assert_eq!(web.snapshot(), Some(vec![1, 2, 3]));
        assert_eq!(web.snapshot(), None);
        web.0.archive(Kind::Html, vec![4]);
        assert_eq!(web.snapshot(), None);
        let video = Live::new(Path::new("/project/movie.mp4")).unwrap();
        video.0.status.set(Status::Ready);
        video.0.archive(Kind::Html, vec![1]);
        assert_eq!(video.snapshot(), None);
    }

    #[test]
    fn script_permission_is_local_explicit_and_expires_with_the_visible_surface() {
        for name in ["/a/page.html", "/a/App.HTM"] {
            let path = Path::new(name);
            let original = Live::new(path).unwrap();
            assert!(!original.scripted());
            let interactive = Live::interactive(path).unwrap();
            assert!(interactive.scripted());
            assert_eq!(interactive.0.kind as u8, 4);
            assert!(!interactive.displayed());
            assert!(interactive.0.consume_permission());
            assert!(!interactive.0.consume_permission());
            interactive.0.status.set(Status::Ready);
            interactive.0.archive(Kind::Html, vec![99]);
            assert!(!interactive.0.captured.get());
            interactive.0.archive(Kind::Interactive, vec![42]);
            assert!(interactive.0.captured.get());
            assert_eq!(interactive.snapshot(), Some(vec![42]));
            interactive.0.archive(Kind::Interactive, vec![77]);
            assert_eq!(interactive.snapshot(), None, "do not persist later input");
            assert!(original.0.consume_permission());
            assert!(original.0.consume_permission());
        }
        for name in [
            "/a/page.html.js",
            "/a/a.mp4",
            "/a/a.glb",
            "p.html",
            "/a/../p.htm",
            "//host/path.html",
            "https://host/p.html",
        ] {
            assert!(Live::interactive(Path::new(name)).is_none(), "{name}");
        }
    }

    fn rect(left: f32, top: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(left), px(top)), size(px(w), px(h)))
    }

    #[test]
    fn clipped_media_keeps_its_original_size_at_interface_zoom() {
        let full = rect(-10., 20., 200., 120.);
        let visible = rect(20., 40., 100., 50.);
        let (clip, child) = frames(full, visible, 1.5, 400., false).unwrap();
        assert_eq!(
            clip,
            NSRect::new(NSPoint::new(30., 265.), NSSize::new(150., 75.))
        );
        assert_eq!(
            child,
            NSRect::new(NSPoint::new(-45., -75.), NSSize::new(300., 180.))
        );
        let (flipped, inner) = frames(full, visible, 1.5, 400., true).unwrap();
        assert_eq!(flipped.origin.y, 60.);
        assert_eq!(child, inner);
        assert!(frames(full, rect(0., 140., 100., 50.), 1., 400., false).is_none());
        assert!(frames(full, visible, f32::NAN, 400., false).is_none());
    }

    #[gpui::test]
    fn live_defers_attachment_behind_deferred_overlay_and_lightbox(cx: &mut gpui::TestAppContext) {
        struct Layer {
            live: Live,
            cover: u8,
            focus: gpui::FocusHandle,
        }
        impl gpui::Render for Layer {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
                    .relative()
                    .size_full()
                    .child(div().w(px(320.)).h(px(200.)).child(self.live.element()))
                    .when(self.cover == 1, |layer| {
                        layer.child(gpui::deferred(div().absolute().inset_0().occlude()))
                    })
                    .when(self.cover == 2, |layer| {
                        layer.child(gpui::deferred(
                            div()
                                .absolute()
                                .inset_0()
                                .key_context("ImageLightbox")
                                .track_focus(&self.focus),
                        ))
                    })
            }
        }
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| {
                cx.new(|cx| Layer {
                    live: Live::new(Path::new("/project/sample.mp4")).unwrap(),
                    cover: 1,
                    focus: cx.focus_handle(),
                })
            })
            .unwrap()
        });
        let app = &mut gpui::VisualTestContext::from_window(handle.into(), cx);
        app.run_until_parked();
        handle
            .update(app, |layer, window, cx| {
                assert_eq!(layer.live.status(), Status::Loading, "behind overlay");
                layer.cover = 2;
                window.focus(&layer.focus, cx);
                cx.notify();
            })
            .unwrap();
        app.run_until_parked();
        handle
            .update(app, |layer, _, cx| {
                assert_eq!(layer.live.status(), Status::Loading, "behind lightbox");
                layer.cover = 0;
                cx.notify();
            })
            .unwrap();
        app.run_until_parked();
        handle
            .update(app, |layer, _, _| {
                // The GPUI test window has no NSView. Only the unobscured row
                // should reach that boundary and report an unavailable host.
                assert!(matches!(layer.live.status(), Status::Failed(_)));
            })
            .unwrap();
    }
}
