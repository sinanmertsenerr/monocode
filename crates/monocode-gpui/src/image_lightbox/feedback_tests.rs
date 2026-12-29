use super::*;
use gpui::{TestAppContext, VisualTestContext, WindowHandle};

fn preview(cx: &mut TestAppContext) -> WindowHandle<ImageLightbox> {
    cx.update(|cx| {
        bind(cx);
        cx.set_reduce_motion(true);
    });
    cx.open_window(size(px(800.), px(600.)), |window, cx| {
        let bgra = image::RgbaImage::from_pixel(1200, 800, image::Rgba([15, 47, 219, 187]));
        ImageLightbox::new(
            Open {
                session: None,
                source: Source::Preview(Arc::new(RenderImage::new(vec![image::Frame::new(bgra)]))),
                alt: "/private/project/plan.png".into(),
            },
            window,
            cx,
        )
    })
}

fn click(v: &mut VisualTestContext, id: &'static str) {
    let bounds = v.debug_bounds(id).unwrap_or_else(|| panic!("Missing {id}"));
    v.simulate_click(bounds.center(), Default::default());
}

#[gpui::test]
fn notes_stay_with_their_numbers_and_never_submit_from_the_keyboard(cx: &mut TestAppContext) {
    cx.update(crate::input::bind);
    let window = preview(cx);
    let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    let mut feedback = cx.events::<Feedback, _>(&view);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    v.simulate_keystrokes("m enter");
    let bounds = v.debug_bounds("lightbox-image").unwrap();
    click(v, "lightbox-note");
    v.simulate_input("Zarfı büyüt.");
    v.simulate_keystrokes("backspace enter");
    assert!(feedback.try_recv().is_err());
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    v.simulate_keystrokes("right right enter tab");
    v.simulate_input("Camı aç");
    assert!(v.debug_bounds("lightbox-pin-2").is_some());
    click(v, "lightbox-note-1");
    v.simulate_keystrokes("end");
    v.simulate_input(" lütfen");
    assert_eq!(v.debug_bounds("lightbox-image").unwrap(), bounds);
    click(v, "lightbox-add");
    v.run_until_parked();
    let first = feedback.try_recv().unwrap();
    assert_eq!(
        first.note,
        "İşaretli görsel · plan.png\n1. Zarfı büyüt lütfen\n2. Camı aç\n\n"
    );
    window
        .update(v, |this, w, cx| {
            this.feedback_result(Some("Hata".into()), w, cx)
        })
        .unwrap();
    v.refresh().unwrap();
    click(v, "lightbox-undo");
    v.simulate_keystrokes("enter");
    click(v, "lightbox-note");
    v.simulate_input("Farları yak");
    v.simulate_keystrokes("escape");
    assert!(v.debug_bounds("lightbox-pin-2").is_some());
    v.simulate_keystrokes("ctrl-enter");
    let second = feedback.try_recv().unwrap();
    assert!(
        second
            .note
            .contains("1. Zarfı büyüt lütfen\n2. Farları yak")
    );
    assert!(!second.note.contains("Camı aç"));
}

#[gpui::test]
fn note_shortcut_keeps_the_whole_instruction_and_targets_only_the_draft(cx: &mut TestAppContext) {
    cx.update(crate::input::bind);
    let window = preview(cx);
    let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    let mut feedback = cx.events::<Feedback, _>(&view);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    v.simulate_keystrokes("m enter n");
    let text = "Taşma olmasın. ".repeat(13) + "Rengi değiştirme.";
    v.simulate_input(&text);
    assert!(feedback.try_recv().is_err());
    v.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    let event = feedback.try_recv().expect("one draft event");
    assert!(event.note.contains(&text));
    assert!(feedback.try_recv().is_err());
}

#[gpui::test]
fn all_nine_notes_fit_and_selecting_a_badge_does_not_place_a_new_pin(cx: &mut TestAppContext) {
    cx.update(crate::input::bind);
    let window = preview(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    v.simulate_keystrokes("m enter");
    click(v, "lightbox-pin-1");
    v.simulate_input("Not");
    assert!(v.debug_bounds("lightbox-pin-2").is_none());
    v.simulate_keystrokes("escape");
    for _ in 1..9 {
        v.simulate_keystrokes("right enter");
    }
    for width in [240., 320., 580., 700., 1100.] {
        v.simulate_resize(size(px(width), px(520.)));
        v.refresh().unwrap();
        let note = v.debug_bounds("lightbox-note").unwrap();
        let last = v.debug_bounds("lightbox-note-9").unwrap();
        assert!(
            !note.intersects(&last),
            "note overlaps last number at {width}"
        );
        assert!(note.size.width >= px(148.) && note.right() <= px(width));
        assert!(last.right() <= px(width));
        assert!(!v.debug_bounds("lightbox-image").unwrap().intersects(&note));
    }
}

#[gpui::test]
fn explicit_frame_action_enters_marking_before_first_paint(cx: &mut TestAppContext) {
    cx.update(bind);
    let window = cx.open_window(size(px(800.), px(600.)), |window, cx| {
        let frame = image::Frame::new(image::RgbaImage::new(512, 336));
        let mut view = ImageLightbox::new(
            Open {
                session: None,
                source: Source::Preview(Arc::new(RenderImage::new(vec![frame]))),
                alt: "Sahne".into(),
            },
            window,
            cx,
        );
        view.start_marking(window, cx);
        view
    });
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    assert!(v.debug_bounds("lightbox-mark").is_none());
    assert!(v.debug_bounds("lightbox-cancel").is_some());
    v.simulate_keystrokes("right space");
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    click(v, "lightbox-image");
    assert!(v.debug_bounds("lightbox-pin-2").is_some());
    window
        .update(v, |view, w, cx| {
            view.start_marking(w, cx);
            assert_eq!(view.pending_feedback(), None);
        })
        .unwrap();
    v.refresh().unwrap();
    assert!(v.debug_bounds("lightbox-pin-2").is_some());
}

#[gpui::test]
fn undo_removes_only_the_last_mark_and_escape_returns_to_preview(cx: &mut TestAppContext) {
    let window = preview(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    click(v, "lightbox-mark");
    let bounds = v.debug_bounds("lightbox-image").unwrap();
    v.simulate_click(bounds.center(), Default::default());
    v.simulate_mouse_down(bounds.center(), MouseButton::Left, Default::default());
    v.simulate_mouse_up(bounds.origin, MouseButton::Left, Default::default());
    assert!(v.debug_bounds("lightbox-area-2").is_some());
    click(v, "lightbox-undo");
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    assert!(v.debug_bounds("lightbox-pin-2").is_none());
    assert!(v.debug_bounds("lightbox-area-2").is_none());
    v.simulate_keystrokes("escape");
    assert!(v.debug_bounds("lightbox-pin-1").is_none());
    assert!(v.debug_bounds("lightbox-mark").is_some());
    click(v, "lightbox-mark");
    assert!(v.debug_bounds("lightbox-pin-1").is_none());
    click(v, "lightbox-cancel");
    assert!(v.debug_bounds("lightbox-mark").is_some());
}

#[gpui::test]
fn confirm_exports_the_displayed_pixels_once_and_waits_for_the_shell(cx: &mut TestAppContext) {
    let window = preview(cx);
    let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    let mut feedback = cx.events::<Feedback, _>(&view);
    let mut closed = cx.events::<Closed, _>(&view);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    v.simulate_keystrokes("tab enter");
    click(v, "lightbox-add");
    v.simulate_keystrokes("space");
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    assert!(feedback.try_recv().is_err());
    click(v, "lightbox-add");
    v.run_until_parked();
    let event = feedback.try_recv().expect("confirmed mark");
    assert!(event.note.contains("plan.png"));
    assert!(!event.note.contains('/'));
    assert!(event.note.contains("1. Orta") && !event.note.contains('%'));
    let rgba = image::load_from_memory_with_format(&event.png, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8();
    assert_eq!(rgba.dimensions(), (1200, 800));
    assert_eq!(rgba[(0, 0)].0, [219, 47, 15, 187]);
    assert_ne!(rgba[(600, 400)], rgba[(0, 0)]);
    v.simulate_keystrokes("ctrl-enter");
    assert!(feedback.try_recv().is_err());
    assert!(closed.try_recv().is_err());
    window
        .update(v, |this, window, cx| {
            let image = this.image.as_ref().unwrap().as_bytes(0).unwrap();
            assert!(
                image
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == [15, 47, 219, 187])
            );
            this.feedback_result(Some("Ek sınırına ulaştın".into()), window, cx);
        })
        .unwrap();
    v.refresh().unwrap();
    assert!(v.debug_bounds("lightbox-error").is_some());
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    v.simulate_keystrokes("ctrl-enter");
    assert_eq!(feedback.try_recv().unwrap().note, event.note);
    assert!(closed.try_recv().is_err());
    window
        .update(v, |this, window, cx| this.feedback_result(None, window, cx))
        .unwrap();
    assert!(closed.try_recv().is_ok());
}

#[gpui::test]
fn untrusted_alt_cannot_start_commands_or_mention_files(cx: &mut TestAppContext) {
    let window = preview(cx);
    let view = window
        .update(cx, |this, _, cx| {
            this.alt = "/clear @private.txt\n/compact @another".into();
            cx.entity()
        })
        .unwrap();
    let mut feedback = cx.events::<Feedback, _>(&view);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    v.simulate_keystrokes("m enter ctrl-enter");
    let note = feedback.try_recv().unwrap().note;
    assert!(note.starts_with("İşaretli görsel"));
    assert!(!note.contains(['/', '\\', '@']));
    assert!(!note.contains("another"));
    assert_eq!(note.lines().filter(|s| !s.is_empty()).count(), 2);
}

#[gpui::test]
fn pending_id_expires_on_cancel_failure_and_success_even_for_identical_marks(
    cx: &mut TestAppContext,
) {
    let window = preview(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    let pending = |v: &mut VisualTestContext| {
        window
            .update(v, |view, _, _| view.pending_feedback())
            .unwrap()
    };
    v.refresh().unwrap();
    v.simulate_keystrokes("m enter");
    assert_eq!(pending(v), None);
    v.simulate_keystrokes("ctrl-enter");
    let cancelled = pending(v).unwrap();
    v.simulate_keystrokes("ctrl-enter");
    assert_eq!(pending(v), Some(cancelled));
    click(v, "lightbox-cancel");
    assert_eq!(pending(v), None);
    v.simulate_keystrokes("m enter ctrl-enter");
    let failed = pending(v).unwrap();
    assert_ne!(failed, cancelled);
    window
        .update(v, |view, w, cx| {
            view.feedback_result(Some("Eklenemedi".into()), w, cx)
        })
        .unwrap();
    assert_eq!(pending(v), None);
    v.simulate_keystrokes("ctrl-enter");
    let retry = pending(v).unwrap();
    assert_ne!(retry, cancelled);
    assert_ne!(retry, failed);
    window
        .update(v, |view, w, cx| view.feedback_result(None, w, cx))
        .unwrap();
    assert_eq!(pending(v), None);
}

#[gpui::test]
fn toolbar_hit_targets_stay_clear_of_each_other_and_the_image(cx: &mut TestAppContext) {
    let window = preview(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    click(v, "lightbox-mark");
    v.simulate_keystrokes("space");
    for width in [240., 320., 400., 680., 1100.] {
        v.simulate_resize(size(px(width), px(520.)));
        v.refresh().unwrap();
        let mut seen = vec![
            v.debug_bounds("lightbox-image").unwrap(),
            v.debug_bounds("lightbox-hint").unwrap(),
        ];
        for id in [
            "lightbox-cancel",
            "lightbox-undo",
            "lightbox-add",
            "close-image-preview",
        ] {
            let b = v.debug_bounds(id).unwrap();
            assert!(
                b.left() >= px(0.) && b.right() <= px(width),
                "{id} clipped at {width}"
            );
            assert!(b.size.height >= px(32.));
            assert!(
                seen.iter().all(|other| !b.intersects(other)),
                "{id} overlaps at {width}"
            );
            seen.push(b);
        }
    }
}

#[gpui::test]
fn reversed_box_and_point_follow_the_image_across_pan_zoom_and_resize(cx: &mut TestAppContext) {
    let window = preview(cx);
    let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    let mut feedback = cx.events::<Feedback, _>(&view);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    click(v, "lightbox-mark");
    let center = v.debug_bounds("lightbox-image").unwrap().center();
    v.simulate_mouse_move(center, None, Default::default());
    v.simulate_event(gpui::PinchEvent {
        position: center,
        delta: 1.,
        modifiers: Default::default(),
        phase: gpui::TouchPhase::Moved,
    });
    v.simulate_event(gpui::ScrollWheelEvent {
        position: center,
        delta: gpui::ScrollDelta::Pixels(point(px(35.), px(-24.))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    let zoomed = v.debug_bounds("lightbox-image").unwrap();
    assert_eq!(zoomed.center(), center + point(px(35.), px(-24.)));
    let at =
        |b: Bounds<Pixels>, x: f32, y: f32| b.origin + point(b.size.width * x, b.size.height * y);
    v.simulate_click(at(zoomed, 0.40, 0.60), Default::default());
    v.simulate_mouse_down(
        at(zoomed, 0.65, 0.55),
        MouseButton::Left,
        Default::default(),
    );
    v.simulate_mouse_move(
        at(zoomed, 0.35, 0.40),
        Some(MouseButton::Left),
        Default::default(),
    );
    assert!(v.debug_bounds("lightbox-area-2").is_some());
    v.simulate_mouse_up(
        at(zoomed, 0.35, 0.40),
        MouseButton::Left,
        Default::default(),
    );
    v.simulate_resize(size(px(1020.), px(820.)));
    v.simulate_keystrokes("ctrl-0");
    v.refresh().unwrap();
    let fitted = v.debug_bounds("lightbox-image").unwrap();
    let target = v.debug_bounds("lightbox-target-1").unwrap();
    let area = v.debug_bounds("lightbox-area-2").unwrap();
    assert!((target.center() - at(fitted, 0.40, 0.60)).magnitude() < 1.5);
    assert!((area.origin - at(fitted, 0.35, 0.40)).magnitude() < 1.5);
    assert!((area.bottom_right() - at(fitted, 0.65, 0.55)).magnitude() < 1.5);
    click(v, "lightbox-add");
    let event = feedback.try_recv().unwrap();
    let marks: Vec<_> = event.note.lines().collect();
    assert_eq!(marks[1], "1. Orta");
    assert_eq!(marks[2], "2. Orta");
    window
        .update(v, |this, _, _| {
            let marks = &this.markup.as_ref().unwrap().marks;
            let first = marks[0].describe(1);
            assert!(first.contains("%40") && first.contains("%60"));
            for value in ["%35", "%40", "%65", "%55"] {
                assert!(marks[1].describe(2).contains(value));
            }
        })
        .unwrap();
    let png = image::load_from_memory(&event.png).unwrap().to_rgba8();
    assert_ne!(png[(480, 480)], png[(0, 0)]);
    assert_ne!(png[(780, 380)], png[(0, 0)]);
    assert_eq!(png[(600, 380)], png[(0, 0)]);
}

#[gpui::test]
fn taps_and_touch_drags_mark_once_and_a_cancelled_touch_does_not_commit(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    let window = preview(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    click(v, "lightbox-mark");
    let b = v.debug_bounds("lightbox-image").unwrap();
    let touch = |v: &mut VisualTestContext, phase, position| {
        v.simulate_event(gpui::TouchEvent {
            id: gpui::TouchId(1),
            phase,
            position,
            predicted_position: None,
            force: None,
        });
    };
    touch(v, Started, b.center());
    touch(v, Ended, b.center());
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    touch(v, Started, b.center());
    touch(v, Moved, b.origin);
    touch(v, Cancelled, b.origin);
    assert!(v.debug_bounds("lightbox-pin-2").is_none());
    touch(v, Started, b.center());
    touch(v, Moved, b.origin);
    touch(v, Ended, b.origin);
    assert!(v.debug_bounds("lightbox-area-2").is_some());
    assert!(v.debug_bounds("lightbox-pin-3").is_none());
}

#[gpui::test]
fn keyboard_draws_an_area_and_undo_never_publishes_a_cancelled_render(cx: &mut TestAppContext) {
    let window = preview(cx);
    let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    let mut feedback = cx.events::<Feedback, _>(&view);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    v.simulate_keystrokes("m right shift-right shift-down enter");
    assert!(v.debug_bounds("lightbox-area-1").is_some());
    v.simulate_keystrokes("ctrl-z");
    assert!(v.debug_bounds("lightbox-area-1").is_none());
    v.simulate_keystrokes("space");
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    // A keyboard area that is still being adjusted must not be silently
    // omitted from the PNG, or cause undo to remove the previous pin.
    v.simulate_keystrokes("shift-left shift-up ctrl-enter");
    assert!(feedback.try_recv().is_err());
    v.simulate_keystrokes("ctrl-z");
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    assert!(v.debug_bounds("lightbox-area-2").is_none());
    // Cancel synchronously, before the queued encoder can publish the PNG.
    window
        .update(v, |view, w, cx| {
            view.confirm_feedback(cx);
            assert!(view.pending_feedback().is_some());
            view.escape(w, cx);
        })
        .unwrap();
    v.run_until_parked();
    assert!(feedback.try_recv().is_err());
    assert!(v.debug_bounds("lightbox-mark").is_some());
}

#[gpui::test]
fn export_bounds_large_images_and_draws_nine_distinct_high_contrast_digits(
    cx: &mut TestAppContext,
) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let image = RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(3200, 800))]);
    let marks: Vec<_> = (0..9)
        .map(|i| marks::Mark::at(point((80. + i as f32 * 180.) / 1600., 0.5)))
        .collect();
    let event = export::feedback(&image, &marks, "", &[], &renderer).unwrap();
    let png = image::load_from_memory(&event.png).unwrap().to_rgba8();
    assert_eq!(png.dimensions(), (1600, 400));
    assert_eq!(png[(0, 0)][3], 0);
    let mut distinct = std::collections::HashSet::new();
    for i in 0..9 {
        let x = 80 + i * 180;
        assert_eq!(png[(x, 200)][3], 255, "missing anchor {}", i + 1);
        // Mask just the numeral in each badge, excluding the white outer ring.
        let mut ink = Vec::new();
        for y in 151..177 {
            for column in x + 26..x + 46 {
                let pixel = png[(column, y)].0;
                ink.push(pixel[0] > 200 && pixel[3] == 255);
            }
        }
        assert!(
            ink.iter().filter(|p| **p).count() > 35,
            "missing digit {}",
            i + 1
        );
        assert!(distinct.insert(ink), "duplicate digit {}", i + 1);
    }
}

#[test]
fn crowded_corner_keeps_each_number_readable_inside_the_frame() {
    let frame = Bounds::new(point(px(0.), px(0.)), size(px(640.), px(480.)));
    let mut labels = Vec::new();
    for i in 0..marks::LIMIT {
        let anchor = point(px(i as f32), px(1.));
        let center = marks::badge(anchor, frame, 1., &labels);
        assert!(frame.dilate(px(-13.)).contains(&center));
        assert!(
            labels.iter().all(|p| (center - *p).magnitude() >= 26.),
            "overlap on mark {}",
            i + 1
        );
        labels.push(center);
    }
}

#[gpui::test]
fn stationary_press_during_resize_stays_a_point_on_the_original_pixel(cx: &mut TestAppContext) {
    let window = preview(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.refresh().unwrap();
    click(v, "lightbox-mark");
    let p = v.debug_bounds("lightbox-image").unwrap().center();
    v.simulate_mouse_down(p, MouseButton::Left, Default::default());
    v.simulate_resize(size(px(980.), px(760.)));
    v.refresh().unwrap();
    v.simulate_mouse_up(p, MouseButton::Left, Default::default());
    let target = v.debug_bounds("lightbox-target-1").unwrap();
    let image = v.debug_bounds("lightbox-image").unwrap();
    assert!(v.debug_bounds("lightbox-area-1").is_none());
    assert!((target.center() - image.center()).magnitude() < 1.);
}
