//! End-to-end, offscreen verification using only generated fixtures. The
//! captured images are the same GPUI views and Metal pipeline used by chat.
use super::*;
use crate::image_lightbox::{ImageLightbox, Open, Source};
use gpui::{AnyWindowHandle, HeadlessAppContext, PlatformInput, RenderImage};
use std::{fs, path::PathBuf, sync::Arc};

struct Fixtures(PathBuf);
impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn draw(cx: &mut HeadlessAppContext, window: AnyWindowHandle, name: &str) -> image::RgbaImage {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(window, |_, w, cx| {
            w.refresh();
            w.draw(cx).clear(cx)
        })
        .unwrap();
    }
    let result = cx.capture_screenshot(window).unwrap();
    if let Some(dir) = std::env::var_os("MONOCODE_VISUAL_TEST_DIR") {
        result
            .save(PathBuf::from(dir).join(format!("{name}.png")))
            .unwrap();
    }
    result
}

fn mark(cx: &mut HeadlessAppContext, window: AnyWindowHandle, from: (f32, f32), to: (f32, f32)) {
    cx.update_window(window, |_, w, cx| {
        let (a, b) = (point(px(from.0), px(from.1)), point(px(to.0), px(to.1)));
        w.dispatch_event(
            PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: a,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseMove(gpui::MouseMoveEvent {
                position: b,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: b,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
}

#[test]
#[ignore = "Requires a Metal device"]
fn inspect_two_real_rasters_and_mark_the_changed_area() {
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_apple::AppleTextSystem::new()),
        Arc::new(crate::assets::Assets),
        || {
            Ok(Some(Box::new(
                gpui_apple::metal_renderer::MetalHeadlessRenderer::new(),
            )))
        },
    );
    crate::theme::configure_project(
        &crate::settings::Preferences {
            theme: "dark".into(),
            ..Default::default()
        },
        None,
        false,
        crate::theme::WindowSurface {
            photo: true,
            glass: true,
        },
        false,
    );
    cx.update(crate::image_lightbox::bind);
    cx.update(crate::input::bind);
    let dir =
        Fixtures(std::env::temp_dir().join(format!("mono-pair-{}", monocode_core::mono::new_id())));
    fs::create_dir(&dir.0).unwrap();
    let Node::Showcase { items, .. } = monocode_core::visual::check(DELIVERY).unwrap() else {
        panic!()
    };
    let render = |index: usize| -> Arc<RenderImage> {
        let Node::Scene {
            objects, camera, ..
        } = &items[index].view
        else {
            panic!()
        };
        let raster = scene::project(objects, camera, scene::Orbit::default(), 940., 570.)
            .raster([940., 570.], 1.)
            .unwrap();
        let mut pixels =
            image::RgbaImage::from_raw(940, 570, raster.as_bytes(0).unwrap().to_vec()).unwrap();
        for p in pixels.pixels_mut() {
            p.0.swap(0, 2);
        }
        let source = dir.0.join(format!("{index}.png"));
        pixels.save(&source).unwrap();
        // Keep the precise inputs next to the captured frames for replay.
        if let Some(out) = std::env::var_os("MONOCODE_VISUAL_TEST_DIR") {
            let name = ["before.png", "after.png"][index];
            fs::copy(source, PathBuf::from(out).join(name)).unwrap();
        }
        raster
    };
    let first = render(0);
    let second = render(1);
    assert_ne!(first.as_bytes(0), second.as_bytes(0));
    let window = cx
        .open_window(size(px(1050.), px(848.)), |w, cx| {
            cx.new(|cx| {
                let mut view = VisualView::new(
                    document(
                        r#"return ()=>visual.showcase([
          {title:'Önce · Kısa kasa',view:visual.file('0.png')},
          {title:'Sonra · Yüksek kasa',view:visual.file('1.png')}
        ],{compare:true})"#,
                    ),
                    cx,
                );
                view.set_root(dir.0.to_str(), cx);
                view.set_inline(Some("Teslimat aracında ne değişti?".into()), cx);
                view.set_answer("Kasa yükseldi. Kabin ve tekerlekler aynı kaldı.".into(), cx);
                view.enter_focus(w, cx);
                view
            })
        })
        .unwrap();
    let pair = draw(&mut cx, window.into(), "pair");
    let mode = |cx: &mut HeadlessAppContext, mode| {
        cx.update_window(window.into(), |root, _, cx| {
            let v = root.downcast::<VisualView>().unwrap();
            v.update(cx, |v, cx| {
                let state = v.choices.get_mut("root").unwrap();
                state.layout = mode;
                state.split = 0.43;
                v.changed(cx)
            })
        })
        .unwrap()
    };
    mode(&mut cx, comparison::Layout::Swipe);
    let wipe = draw(&mut cx, window.into(), "swipe");
    mode(&mut cx, comparison::Layout::Changes);
    let delta = draw(&mut cx, window.into(), "changes");
    assert_ne!(pair, wipe);
    assert_ne!(wipe, delta);
    let highlights = |frame: &image::RgbaImage| {
        frame
            .pixels()
            .filter(|p| p.0[..3] == [255, 196, 83])
            .count()
    };
    assert!(highlights(&delta) > highlights(&wipe) + 800);
    let marked = cx
        .open_window(size(px(1000.), px(694.)), |w, cx| {
            cx.new(|cx| {
                let mut preview = ImageLightbox::new(
                    Open {
                        session: None,
                        source: Source::Preview(second),
                        alt: "Yüksek kasa".into(),
                    },
                    w,
                    cx,
                );
                preview.start_marking(w, cx);
                preview
            })
        })
        .unwrap();
    let clean = draw(&mut cx, marked.into(), "unmarked");
    mark(&mut cx, marked.into(), (318., 286.), (432., 380.));
    mark(&mut cx, marked.into(), (601., 336.), (601., 336.));
    // Use ordinary keyboard focus and the platform input handler for the
    // example. A label overlaid directly onto the screenshot would not test editing.
    let type_note = |cx: &mut HeadlessAppContext, number: &str, note: &str| {
        cx.update_window(marked.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse(number).unwrap(), cx));
            w.draw(cx).clear(cx);
            assert!(w.dispatch_keystroke(
                gpui::Keystroke {
                    key: "text".into(),
                    key_char: Some(note.into()),
                    ..Default::default()
                },
                cx
            ));
            w.draw(cx).clear(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    type_note(&mut cx, "1", "Zarfı büyüt");
    cx.update_window(marked.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    type_note(&mut cx, "2", "Camın rengini aç");
    let pinned = draw(&mut cx, marked.into(), "feedback");
    // The leader line belongs between the target and its badge, never below
    // the image's in-flow child (absolute position must start at the origin).
    let scale = pinned.height() / 694;
    // The bottom 64 points now belong to the selected marker’s note.
    for y in 606 * scale..pinned.height() - 64 * scale {
        for x in 0..pinned.width() {
            assert_eq!(
                pinned.get_pixel(x, y),
                clean.get_pixel(x, y),
                "stray marker at {x},{y}"
            );
        }
    }
    let changed = clean
        .pixels()
        .zip(pinned.pixels())
        .take((pinned.width() * (pinned.height() - 64 * scale)) as usize)
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed > 3500,
        "missing selection rectangle and numbered pins"
    );
}
