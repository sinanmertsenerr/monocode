//! Paint the display's picture inside an opaque window. No screen capture.
mod native;

use gpui::{Context, DisplayId, ImageCacheError, Img, RenderImage, Resource, Window, img};
use objc2_app_kit::NSWorkspace;
use std::{path::Path, sync::Arc};

/// The film is an AppKit sibling under GPUI. Tint only the root, leaving text,
/// chrome and inset surfaces at their normal theme values.
pub(super) fn backdrop(
    mut base: gpui::Hsla,
    glass: bool,
    native: bool,
    visibility: u32,
) -> (gpui::WindowBackgroundAppearance, gpui::Hsla) {
    if native {
        base.a = 1. - visibility.clamp(5, 40) as f32 / 100.;
        (gpui::WindowBackgroundAppearance::OpaqueWithUnderlay, base)
    } else {
        (crate::theme::window_backdrop(glass), base)
    }
}

#[derive(Default)]
pub(super) struct Wallpaper {
    display: Option<DisplayId>,
    source: Option<Resource>,
    expanded: Option<bool>,
    native: Option<native::Native>,
    reduced: bool,
    pub(super) native_visible: bool,
}

impl Wallpaper {
    pub(super) fn invalidate(&mut self) {
        self.expanded = None;
    }

    fn remember(&mut self, display: Option<DisplayId>, source: Option<Resource>, expanded: bool) {
        // A native full-screen Space may have no desktop of its own. Keep the
        // URL obtained in windowed mode, but never borrow another screen's.
        if source.is_some() || !expanded || self.display != display {
            self.source = source;
        }
        self.display = display;
        self.expanded = Some(expanded);
    }

    pub(super) fn image(
        &mut self,
        enabled: bool,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<super::Shell>,
    ) -> Option<Img> {
        self.native_visible = false;
        if !enabled || !expanded {
            self.native = None;
        }
        if !enabled {
            self.invalidate();
            return None;
        }
        let refresh = self.expanded != Some(expanded);
        if refresh {
            let display = window.display(cx).map(|d| d.id());
            let source = crate::traffic_lights::ns_window(window)
                .and_then(|w| w.screen())
                .and_then(|screen| NSWorkspace::sharedWorkspace().desktopImageURLForScreen(&screen))
                .and_then(|url| url.to_file_path())
                .map(Resource::from);
            self.remember(display, source, expanded);
        }
        // Remember the URL before entering a full-screen Space, but defer any
        // folder permission prompt until the window actually needs the image.
        if !expanded {
            return None;
        }
        if refresh && self.native.is_none() {
            self.native = native::Native::new(window, cx);
        }
        if let Some(native) = &self.native {
            if refresh || self.reduced != cx.reduce_motion() {
                self.reduced = cx.reduce_motion();
                native.update(self.source.as_ref(), self.reduced);
            }
            self.native_visible = native.visible();
            if self.native_visible {
                return None;
            }
        }
        let source = self.source.as_ref()?;
        let Resource::Path(path) = source else {
            return None;
        };
        // AppKit handles HEIC, which the raster decoder doesn't support.
        if self.native.is_some()
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif")
            })
        {
            return None;
        }
        let key = gpui::hash(&("desktop-wallpaper", source));
        let view = cx.entity_id();
        let image = crate::image_memory::images(cx)
            .update(cx, |cache, cx| {
                if refresh {
                    cache.retry_failed(key);
                }
                cache.request(key, view, |_| load(path.clone()), cx)
            })?
            .ok()?;
        Some(img(image))
    }
}

async fn load(path: Arc<Path>) -> Result<Arc<RenderImage>, ImageCacheError> {
    // The test backend uses fixture images and must never replace a user's cache.
    let cache = if cfg!(test) {
        None
    } else {
        std::env::var_os("HOME")
            .map(|home| Path::new(&home).join("Library/Caches/dev.usemono.gpui/desktop-v1.bgra"))
    };
    let pixels = monocode_core::project_appearance::wallpaper::load_bgra(&path, cache.as_deref())
        .map_err(|error| ImageCacheError::Asset(error.into()))?;
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::WindowBackground;
    use crate::theme::{inset_chrome_wash, inset_pane_fill, pane_fill, shell_fill};

    fn fixture() -> Resource {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/monocode.png")
            .into()
    }

    #[test]
    fn a_native_picture_only_transmits_the_selected_amount_through_the_root() {
        let base = gpui::hsla(0.6, 0.8, 0.15, 1.);
        for (slider, expected) in [(0, 0.95), (24, 0.76), (100, 0.60)] {
            let (appearance, fill) = backdrop(base, false, true, slider);
            assert_eq!(
                appearance,
                gpui::WindowBackgroundAppearance::OpaqueWithUnderlay
            );
            assert!((fill.a - expected).abs() < 0.001);
            assert_eq!((fill.h, fill.s, fill.l), (base.h, base.s, base.l));
        }
        assert_eq!(
            backdrop(base, false, false, 24),
            (gpui::WindowBackgroundAppearance::Opaque, base)
        );
        let glass = gpui::hsla(0.6, 0.8, 0.15, 0.5);
        assert_eq!(
            backdrop(glass, true, false, 24),
            (gpui::WindowBackgroundAppearance::Blurred, glass)
        );
    }

    #[test]
    fn fullscreen_space_uses_only_its_own_displays_picture() {
        let mut wallpaper = Wallpaper::default();
        let display = Some(DisplayId::from(1u64));
        wallpaper.remember(display, Some(fixture()), false);
        wallpaper.invalidate();
        wallpaper.remember(display, None, true);
        assert_eq!(wallpaper.source, Some(fixture()));
        wallpaper.remember(Some(DisplayId::from(2u64)), None, true);
        assert!(wallpaper.source.is_none());
    }

    #[gpui::test]
    fn unavailable_image_never_exposes_desktop_and_restore_returns_glass(
        cx: &mut gpui::TestAppContext,
    ) {
        let (window, _, _) = super::super::tests::window(cx);
        for expanded in [true, false] {
            window
                .update(cx, |shell, window, cx| {
                    assert_eq!(
                        shell.workspace.preferences.window_background,
                        WindowBackground::Wallpaper
                    );
                    window.toggle_fullscreen();
                    cx.notify();
                })
                .unwrap();
            cx.refresh().unwrap();
            cx.run_until_parked();
            window
                .update(cx, |shell, _, _| {
                    assert_eq!(shell.window_glass, Some(!expanded));
                    assert_eq!(shell_fill().a == 1., expanded);
                    assert_eq!(crate::theme::wallpaper_active(), expanded);
                    assert_eq!(inset_chrome_wash().a == 0., expanded);
                })
                .unwrap();
        }
    }

    #[gpui::test]
    fn solid_photo_and_glass_do_not_request_the_system_wallpaper(cx: &mut gpui::TestAppContext) {
        let (window, _, _) = super::super::tests::window(cx);
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/monocode.png");
        window
            .update(cx, |shell, window, _| {
                shell.workspace.preferences.window_background = WindowBackground::Solid;
                shell.wallpaper = Wallpaper::default();
                window.toggle_fullscreen();
            })
            .unwrap();
        for mode in [
            WindowBackground::Solid,
            WindowBackground::Photo(path.to_string_lossy().into_owned()),
            WindowBackground::Glass,
        ] {
            window
                .update(cx, |shell, _, cx| {
                    shell.workspace.preferences.window_background = mode.clone();
                    cx.notify();
                })
                .unwrap();
            cx.refresh().unwrap();
            cx.run_until_parked();
            window
                .update(cx, |shell, _, _| {
                    assert!(shell.wallpaper.expanded.is_none());
                    assert_eq!(shell.window_glass, Some(mode == WindowBackground::Glass));
                })
                .unwrap();
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            assert!(visual.debug_bounds("window-wallpaper").is_none());
            assert_eq!(
                visual.debug_bounds("window-photo").is_some(),
                matches!(mode, WindowBackground::Photo(_))
            );
        }
    }

    #[gpui::test]
    fn wallpaper_covers_chrome_and_replaces_pane_artwork(cx: &mut gpui::TestAppContext) {
        let (window, _, _) = super::super::tests::window(cx);
        let size = window
            .update(cx, |shell, window, cx| {
                window.toggle_fullscreen();
                shell.wallpaper.remember(None, Some(fixture()), true);
                let p = &mut shell.workspace.preferences;
                p.chat_background = Some("ignored.png".into());
                p.sidebar_opacity = 100;
                p.body_glass = false;
                cx.notify();
                window.viewport_size()
            })
            .unwrap();
        cx.refresh().unwrap();
        cx.run_until_parked();
        window
            .update(cx, |shell, _, _| {
                assert_eq!(shell.window_glass, Some(false));
                assert!(shell.backgrounds.is_empty());
                assert_eq!(shell_fill().a, 1.);
                assert_eq!(pane_fill().a, 0.);
                assert_eq!(inset_pane_fill().a, 0.);
                assert_eq!(inset_chrome_wash().a, 0.);
            })
            .unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let bounds = visual.debug_bounds("window-wallpaper").unwrap();
        assert_eq!(bounds.origin, gpui::Point::default());
        assert_eq!(bounds.size, size);
    }
}
