use super::*;
use gpui::{AnyWindowHandle, HeadlessAppContext};

fn native() -> HeadlessAppContext {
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
    cx
}

fn frame(cx: &mut HeadlessAppContext, window: AnyWindowHandle, name: &str) -> image::RgbaImage {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update_window(window, |_, w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
            w.present_if_needed();
        })
        .unwrap();
    }
    let frame = cx.capture_screenshot(window).unwrap();
    if let Some(dir) = std::env::var_os("MONOCODE_VISUAL_TEST_DIR") {
        frame
            .save(PathBuf::from(dir).join(format!("{name}.png")))
            .unwrap();
    }
    frame
}

#[test]
#[ignore = "Requires Metal, signed Blender and MONOCODE_ANIMATED_BLEND"]
fn real_blender_sampling_seek_feedback_and_return_to_scene() {
    let Some(scene) = std::env::var_os("MONOCODE_ANIMATED_BLEND").map(PathBuf::from) else {
        eprintln!("Set MONOCODE_ANIMATED_BLEND to a moving local scene");
        return;
    };
    let original = std::fs::read(&scene).unwrap();
    let mut cx = native();
    let window = cx.open_window(size(px(930.), px(796.)), |w,cx| {
        cx.new(|cx| {
            let mut view = VisualView::media(Node::File {
                path: scene.file_name().unwrap().to_str().unwrap().into(), poster: None, line: 1,
            }, cx);
            view.set_root(scene.parent().unwrap().to_str(), cx);
            view.set_inline(Some("Blender · Hareketi incele".into()),cx);
            view.set_answer("Kare seçip istediğin noktayı işaretleyebilirsin. Önizleme sahnenin geometrisini gösterir.".into(),cx);
            view.enter_focus(w,cx);
            view
        })
    }).unwrap();
    cx.run_until_parked();
    window
        .update(&mut cx, |view, _, cx| {
            assert!(view.previews["root"].motion.clip.is_none());
            view.toggle_animation("root", cx);
            assert!(view.previews["root"].pending());
            view.toggle_animation("root", cx);
            assert!(!view.previews["root"].motion.loading());
            view.toggle_animation("root", cx);
        })
        .unwrap();
    cx.run_until_parked();
    let count = window
        .update(&mut cx, |view, _, cx| {
            let motion = &view.previews["root"].motion;
            assert_eq!(motion.error, None);
            let (_, n) = motion.position().unwrap();
            assert!((2..=60).contains(&n));
            assert!(view.retained_previews() <= MAX_RETAINED);
            view.seek("root", 0, cx);
            n
        })
        .unwrap();
    let first = frame(&mut cx, window.into(), "blend-first");
    let last_index = window
        .update(&mut cx, |view, _, cx| {
            let motion = &view.previews["root"].motion;
            let clip = motion.clip.as_ref().unwrap();
            let last_index = (1..count)
                .rev()
                .find(|&i| clip.image.as_bytes(0) != clip.image.as_bytes(i))
                .unwrap();
            view.seek("root", last_index, cx);
            last_index
        })
        .unwrap();
    let last = frame(&mut cx, window.into(), "blend-later");
    assert_ne!(first, last);
    window
        .update(&mut cx, |view, _, cx| {
            let slot = &view.previews["root"];
            let selection = slot.markable(view.tree.as_ref().unwrap()).unwrap();
            assert_eq!(slot.motion.position().unwrap().0, last_index);
            let selected = selection.image().unwrap();
            let clip = &slot.motion.clip.as_ref().unwrap().image;
            let normal = clip.size(last_index);
            let size = selected.size(0);
            if size != normal {
                assert!(size.width.0 >= 2 * normal.width.0 && size.height.0 >= 2 * normal.height.0);
                let raw = image::RgbaImage::from_raw(
                    size.width.0 as u32,
                    size.height.0 as u32,
                    selected.as_bytes(0).unwrap().to_vec(),
                )
                .unwrap();
                // The pinned still must match the selected frame, even when
                // the displayed texture is the higher resolution version.
                let scaled =
                    image::imageops::thumbnail(&raw, normal.width.0 as u32, normal.height.0 as u32);
                assert_eq!(
                    scaled.as_raw().as_slice(),
                    clip.as_bytes(last_index).unwrap()
                );
            } else {
                assert!(
                    std::env::var_os("MONOCODE_EXPECT_FRAME_DETAIL").is_none(),
                    "Missing high-resolution still"
                );
                assert_eq!(selected.as_bytes(0), clip.as_bytes(last_index));
            }
            assert!(view.retained_previews() <= MAX_RETAINED);
            assert_eq!(view.draw_status(), verification::Status::Drawn);
            view.stop_motion("root", cx);
            assert!(view.previews["root"].motion.clip.is_none());
        })
        .unwrap();
    assert_eq!(std::fs::read(scene).unwrap(), original);
}

#[test]
#[ignore = "Requires Metal"]
fn narrative_steps_comparison_and_reading_are_visible_on_metal() {
    let mut cx = native();
    for (name, answer, width, height, reading) in [
        (
            "sirasiyla",
            "Önce sahneyi aç. Sonra bir kare seç. Son olarak değiştirmek istediğin yeri işaretle.",
            780.,
            207.,
            false,
        ),
        (
            "secenekler",
            "İlk seçenek tüm sahneyi oynatır. İkinci seçenek tek bir kareyi büyütür.",
            804.,
            190.,
            false,
        ),
        (
            "dar-adimlar",
            "Önce sahneyi aç. Sonra bir kare seç. Son olarak değiştirmek istediğin yeri işaretle.",
            356.,
            480.,
            false,
        ),
        (
            "kisa-ozet",
            "Karşılaştırma ekranı hazır. Sonuç: İki tasarımı yan yana inceleyebilirsin. Uyarı: Kaynak dosyayı silersen yalnız kayıtlı kare kalır.",
            810.,
            356.,
            true,
        ),
    ] {
        let window = cx
            .open_window(size(px(width), px(height)), |w, cx| {
                cx.new(|cx| {
                    if reading {
                        let mut v = VisualView::media(VisualView::reading_preview(answer), cx);
                        v.set_reading(answer.to_owned(), cx);
                        v.enter_focus(w, cx);
                        v
                    } else {
                        let mut v = VisualView::media(VisualView::narrative(answer).unwrap(), cx);
                        v.set_narrative();
                        v.set_answer(answer.to_owned(), cx);
                        v
                    }
                })
            })
            .unwrap();
        let screenshot = frame(&mut cx, window.into(), name);
        assert!(
            screenshot
                .pixels()
                .filter(|p| p[0] > 185 && p[1] > 185 && p[2] > 185)
                .count()
                > 150
        );
        window
            .update(&mut cx, |v, w, _| {
                assert_eq!(v.draw_status(), verification::Status::Drawn, "{name}");
                if reading {
                    assert!(v.summary.contains("Kaynak dosyayı"));
                }
                w.remove_window();
            })
            .unwrap();
    }
}

#[gpui::test]
fn javascript_is_only_armed_by_the_separate_action(cx: &mut gpui::TestAppContext) {
    let dir = super::super::tests::Example::new();
    std::fs::write(dir.0.join("ui.html"), b"<button>Demo</button>").unwrap();
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                let mut view = VisualView::media(
                    Node::File {
                        path: "ui.html".into(),
                        poster: None,
                        line: 1,
                    },
                    cx,
                );
                view.set_root(dir.0.to_str(), cx);
                view
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    let state = |visual: &mut gpui::VisualTestContext| {
        window
            .update(visual, |v, _, _| {
                v.previews["root"].live.as_ref().map(live::Live::scripted)
            })
            .unwrap()
    };
    assert_eq!(state(visual), None);
    for (button, expected) in [
        ("preview-live-root", Some(false)),
        ("preview-script-root", Some(true)),
        ("preview-live-root", None),
    ] {
        let bounds = visual.debug_bounds(button).unwrap();
        visual.simulate_click(bounds.center(), Default::default());
        visual.run_until_parked();
        assert_eq!(state(visual), expected, "{button}");
    }
    window
        .update(visual, |v, _, cx| {
            v.set_player("root", Some(true), cx);
            assert!(v.previews["root"].live.as_ref().unwrap().scripted());
            v.suspend(cx);
            assert!(v.previews["root"].live.is_none());
        })
        .unwrap();
}

#[gpui::test]
fn the_initial_web_frame_restores_without_a_live_document(cx: &mut gpui::TestAppContext) {
    use monocode_core::visual::preview::{Archive, Scope};
    let dir = super::super::tests::Example::new();
    let path = dir.0.join("example.htm");
    std::fs::write(&path, b"<main>Example</main>").unwrap();
    let request = Request::File {
        path: "example.htm".into(),
        poster: None,
        line: 1,
    };
    let archive = Archive::new(dir.0.join("db.threads/local")).row(8);
    let scope = Scope::new(&dir.0, &Default::default(), Arc::default());
    let mut png = std::io::Cursor::new(Vec::new());
    let source = image::RgbaImage::from_pixel(120, 65, image::Rgba([61, 112, 152, 255]));
    source.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                let mut view = VisualView::media(
                    Node::File {
                        path: "example.htm".into(),
                        poster: None,
                        line: 1,
                    },
                    cx,
                );
                view.set_root(dir.0.to_str(), cx);
                view.set_archive(Some(archive.clone()), cx);
                view
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    window
        .update(visual, |v, _, cx| {
            let file = v.previews["root"]
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .clone();
            assert!(matches!(file.content, Content::Info(_)));
            v.remember_frame("root", file, Poster::Web(png.into_inner()), cx);
        })
        .unwrap();
    visual.run_until_parked();
    std::fs::remove_file(path).unwrap();
    let restored = snapshot::read(
        &request,
        Some(&scope),
        Some(&archive),
        0,
        false,
        &gpui::SvgRenderer::new(Arc::new(())),
    )
    .unwrap();
    assert_eq!(restored.storage, Storage::Restored);
    assert!(restored.path.is_none());
    let Content::Picture(frame) = restored.content else {
        panic!("poster lost")
    };
    assert_eq!(&frame.as_bytes(0).unwrap()[..4], &[152, 112, 61, 255]);
}
