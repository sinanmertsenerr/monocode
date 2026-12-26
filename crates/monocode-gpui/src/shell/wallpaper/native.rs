//! Main-thread ownership of the AppKit layer. A repaint is needed only when
//! the native picture becomes available or disappears, never per video frame.
use super::super::Shell;
use gpui::{Context, Resource, Task, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::Cell,
    ffi::{CString, c_char, c_void},
    ptr::{self, NonNull},
};

unsafe extern "C" {
    fn mc_wallpaper_create(
        view: *mut c_void,
        context: *const c_void,
        changed: extern "C" fn(*const c_void, bool),
    ) -> *mut c_void;
    fn mc_wallpaper_update(owner: *mut c_void, path: *const c_char, reduced: bool);
    fn mc_wallpaper_close(owner: *mut c_void);
}

struct Signal {
    visible: Cell<bool>,
    sender: async_channel::Sender<()>,
}

extern "C" fn changed(context: *const c_void, visible: bool) {
    // SAFETY: Swift calls on the main thread and clears its callback before
    // close returns. The owning box therefore outlives every invocation.
    let signal = unsafe { &*context.cast::<Signal>() };
    signal.visible.set(visible);
    let _ = signal.sender.try_send(());
}

pub(super) struct Native {
    owner: NonNull<c_void>,
    signal: Box<Signal>,
    _repaint: Task<()>,
}

impl Native {
    pub(super) fn new(window: &Window, cx: &mut Context<Shell>) -> Option<Self> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let (sender, receiver) = async_channel::bounded(1);
        let signal = Box::new(Signal {
            visible: Cell::new(false),
            sender,
        });
        // SAFETY: AppKit supplied the live view. The Swift owner holds it weakly.
        let owner = NonNull::new(unsafe {
            mc_wallpaper_create(
                handle.ns_view.as_ptr(),
                ptr::from_ref(&*signal).cast(),
                changed,
            )
        })?;
        let repaint = cx.spawn(async move |shell, cx| {
            while receiver.recv().await.is_ok() {
                if shell.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            owner,
            signal,
            _repaint: repaint,
        })
    }

    pub(super) fn update(&self, picture: Option<&Resource>, reduced: bool) {
        let fallback = match picture {
            Some(Resource::Path(path)) => CString::new(path.as_os_str().as_encoded_bytes()).ok(),
            _ => None,
        };
        // SAFETY: The owner is live and Swift copies the path during this call.
        unsafe {
            mc_wallpaper_update(
                self.owner.as_ptr(),
                fallback.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                reduced,
            );
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.signal.visible.get()
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // SAFETY: We own the one retained reference, and the GPUI window
        // drops its shell on the main thread.
        unsafe { mc_wallpaper_close(self.owner.as_ptr()) }
    }
}
