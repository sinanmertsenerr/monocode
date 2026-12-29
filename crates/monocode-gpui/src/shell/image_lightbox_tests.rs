use super::*;
use base64::Engine;
use gpui::{TestAppContext, VisualTestContext, point};

#[gpui::test]
fn image_lightbox_opens_from_composer_and_sent_images_and_restores_focus(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::input::bind(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true);
    });
    let (window, _, active) = super::tests::window(cx);
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    let path = std::env::temp_dir().join(format!(
        "monocode-lightbox-{}.png",
        monocode_core::mono::new_id()
    ));
    std::fs::write(&path, base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap()).unwrap();
    let input = window
        .update(visual, |shell, window, cx| {
            let input = shell.sessions[&active].read(cx).input.clone();
            shell.sessions[&active].update(cx, |view, cx| {
                view.input
                    .update(cx, |input, cx| input.set_text("Keep this draft".into(), cx));
                cx.notify();
            });
            window.focus(&input.focus_handle(cx), cx);
            input
        })
        .unwrap();
    visual.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![path.clone()].into(),
            ))],
        })
    });
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    visual.simulate_keystrokes(&format!("{modifier}-v"));
    visual.run_until_parked();
    visual.refresh().unwrap();
    let thumbnail = visual.debug_bounds("composer-image-0").unwrap();
    visual.simulate_click(thumbnail.center(), Default::default());
    assert_eq!(
        visual.debug_bounds("image-lightbox").unwrap().size,
        window.update(visual, |_, w, _| w.viewport_size()).unwrap()
    );
    visual.simulate_keystrokes("escape");
    assert!(visual.debug_bounds("image-lightbox").is_none());
    window
        .update(visual, |shell, w, cx| {
            assert!(input.focus_handle(cx).is_focused(w));
            assert_eq!(input.read(cx).content.as_ref(), "Keep this draft");
            assert!(shell.image_lightbox.is_none());
        })
        .unwrap();

    // The remove button overlaps the thumbnail but must not open its preview.
    let thumbnail = visual.debug_bounds("composer-image-0").unwrap();
    visual.simulate_click(
        point(thumbnail.right() - px(4.), thumbnail.top() + px(4.)),
        Default::default(),
    );
    assert!(visual.debug_bounds("composer-image-0").is_none());
    assert!(visual.debug_bounds("image-lightbox").is_none());

    let data = base64::engine::general_purpose::STANDARD.encode(br##"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="480"><rect width="640" height="480" fill="#4da3f5"/></svg>"##);
    window.update(visual, |shell, _, cx| {
        shell.sessions[&active].update(cx, |view, cx| {
            view.summary.has_messages = true;
            cx.notify();
        });
        let transcript = shell.sessions[&active].read(cx).transcript.clone();
        transcript.update(cx, |view, cx| view.patch(0, vec![
            monocode_core::transcript::Row { role: "user".into(), text: "Look at this".into(), first: true, sent_at: None },
            monocode_core::transcript::Row { role: monocode_core::transcript::attachments::ROLE.into(), text: serde_json::json!([{"kind":"image", "name":"Persisted image", "mimeType":"image/svg+xml", "data":data}]).to_string(), first: true, sent_at: None },
        ], cx));
    }).unwrap();
    visual.refresh().unwrap();
    let sent = visual.debug_bounds("transcript-image-0").unwrap();
    visual.simulate_click(sent.center(), Default::default());
    assert!(visual.debug_bounds("image-lightbox").is_some());
    assert!(visual.debug_bounds("lightbox-image").is_some());
    // A press on the backdrop closes immediately, just like onMouseDown in React.
    visual.simulate_mouse_down(point(px(4.), px(4.)), MouseButton::Left, Default::default());
    visual.simulate_mouse_up(point(px(4.), px(4.)), MouseButton::Left, Default::default());
    assert!(visual.debug_bounds("image-lightbox").is_none());
    let sent = visual.debug_bounds("transcript-image-0").unwrap();
    visual.simulate_click(sent.center(), Default::default());
    let close = visual.debug_bounds("close-image-preview").unwrap();
    visual.simulate_click(close.center(), Default::default());
    assert!(visual.debug_bounds("image-lightbox").is_none());
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn delivered_image_opens_full_size_and_returns_to_the_same_pair(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true)
    });
    let (window, _, active) = super::tests::window(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.simulate_window_resize(window.into(), gpui::size(px(1280.), px(920.)));
    window
        .update(v, |shell, _, cx| {
            let transcript = shell.sessions[&active].update(cx, |session, cx| {
                session.summary.has_messages = true;
                session.summary.cwd = env!("CARGO_MANIFEST_DIR").into();
                cx.notify();
                session.transcript.clone()
            });
            transcript.update(cx, |view, cx| {
                view.file_link_base = Some(env!("CARGO_MANIFEST_DIR").into());
                let rows = vec![monocode_core::transcript::Row {
                    role: "assistant".into(),
                    first: true,
                    sent_at: None,
                    text: "![Simge](assets/monocode.png)\n![Klasör](assets/folder.svg)".into(),
                }];
                view.replace_history(rows, cx);
            });
        })
        .unwrap();
    v.run_until_parked();
    v.refresh().unwrap();
    v.run_until_parked();
    let photo = v
        .debug_bounds("visual-picture-root/0")
        .expect("saved file should be decoded");
    let other = v
        .debug_bounds("visual-picture-root/2")
        .expect("second comparison file");
    assert!(photo.right() < other.left());
    v.simulate_click(photo.center(), Default::default());
    v.run_until_parked();
    assert!(v.debug_bounds("image-lightbox").is_some());
    assert!(v.debug_bounds("lightbox-image").is_some());
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    assert!(v.debug_bounds("image-lightbox").is_none());
    assert_eq!(v.debug_bounds("visual-picture-root/0"), Some(photo));
    assert_eq!(v.debug_bounds("visual-picture-root/2"), Some(other));
}

#[gpui::test]
fn marked_feedback_appends_a_draft_and_never_submits(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::input::bind(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true)
    });
    let (window, other, active) = super::tests::window(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.simulate_window_resize(window.into(), gpui::size(px(1200.), px(850.)));
    let input = window
        .update(v, |shell, w, cx| {
            let input = shell.sessions[&active].read(cx).input.clone();
            input.update(cx, |input, cx| input.set_text("Taslağım kalsın".into(), cx));
            w.focus(&input.focus_handle(cx), cx);
            let img = image::RgbaImage::from_pixel(512, 336, image::Rgba([36, 63, 192, 255]));
            let open = crate::image_lightbox::Open {
                session: Some(active),
                source: crate::image_lightbox::Source::Preview(std::sync::Arc::new(
                    gpui::RenderImage::new(vec![image::Frame::new(img)]),
                )),
                alt: "Kart başlığı".into(),
            };
            w.dispatch_action(Box::new(open), cx);
            input
        })
        .unwrap();
    v.run_until_parked();
    let click = |v: &mut VisualTestContext, key: &'static str| {
        let bounds = v
            .debug_bounds(key)
            .unwrap_or_else(|| panic!("missing {key}"));
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
    };
    click(v, "lightbox-mark");
    click(v, "lightbox-image");
    click(v, "lightbox-add");
    let path = window
        .update(v, |shell, w, cx| {
            assert!(shell.image_lightbox.is_none());
            assert!(input.focus_handle(cx).is_focused(w));
            assert!(input.read(cx).content.starts_with("Taslağım kalsın\n\n"));
            assert!(input.read(cx).content.contains('1'));
            let chat = shell.sessions[&active].read(cx);
            assert!(!chat.summary.has_messages);
            assert!(
                shell.sessions[&other]
                    .read(cx)
                    .input
                    .read(cx)
                    .content
                    .is_empty()
            );
            let files = chat.visual_feedback_paths(cx).unwrap();
            assert_eq!(files.len(), 1);
            files[0].clone()
        })
        .unwrap();
    let png = std::fs::read(&path).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn keyboard_open_in_another_split_keeps_its_owner_and_tab_change_closes_preview(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        crate::shell::bind_keys(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true);
    });
    let (window, neighbor, origin) = super::tests::window(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    let make = |id| crate::image_lightbox::Open {
        session: Some(id),
        source: crate::image_lightbox::Source::Preview(std::sync::Arc::new(
            gpui::RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(200, 200))]),
        )),
        alt: "Önizleme".into(),
    };
    window
        .update(v, |shell, w, cx| {
            // An action from a closed/hidden tab must do nothing.
            shell.open_image(&make(neighbor), w, cx);
            assert!(shell.image_lightbox.is_none());
            assert_eq!(shell.workspace.active, Some(origin));
            shell.workspace.split(neighbor, SplitDir::Right);
            assert_eq!(shell.workspace.active, Some(neighbor));
            shell.open_image(&make(origin), w, cx);
            assert_eq!(shell.workspace.active, Some(origin));
            assert!(shell.image_lightbox.is_some());
        })
        .unwrap();
    v.run_until_parked();
    assert!(v.debug_bounds("image-lightbox").is_some());
    window
        .update(v, |shell, w, cx| shell.focus_pane(neighbor, w, cx))
        .unwrap();
    v.run_until_parked();
    assert!(v.debug_bounds("image-lightbox").is_none());
    window
        .update(v, |shell, _, cx| {
            for id in [neighbor, origin] {
                let chat = shell.sessions[&id].read(cx);
                assert!(chat.visual_feedback_paths(cx).unwrap().is_empty());
            }
        })
        .unwrap();
}

#[gpui::test]
fn answer_focus_uses_the_final_assistant_answer_and_keeps_the_draft(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::shell::bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (window, _, id) = super::tests::window(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    let transcript = window
        .update(v, |shell, _, cx| {
            let chat = &shell.sessions[&id];
            chat.update(cx, |chat, cx| {
                chat.summary.has_messages = true;
                chat.input
                    .update(cx, |i, cx| i.set_text("Kalsın".into(), cx));
                chat.transcript.clone()
            })
        })
        .unwrap();
    let row = |role: &str, text: &str| monocode_core::transcript::Row {
        role: role.into(),
        text: text.into(),
        first: true,
        sent_at: None,
    };
    transcript.update(v, |t, cx| {
        t.replace_history(
            vec![
                row("user", "Özel sorum"),
                row("assistant", "Çalışıyorum."),
                row(
                    "assistant",
                    "Kapasite arttı. Uyarı: Eski kayıtlar etkilenebilir.",
                ),
            ],
            cx,
        )
    });
    v.run_until_parked();
    v.refresh().unwrap();
    let click = v.debug_bounds("response-brief").unwrap().center();
    v.simulate_click(click, Default::default());
    v.run_until_parked();
    assert!(
        window
            .update(v, |s, _, _| s.visual_stage.is_some())
            .unwrap(),
        "focus action was not received"
    );
    assert!(v.debug_bounds("visual-focus-stage").is_some());
    assert!(v.debug_bounds("visual-reading").is_some());
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    assert!(v.debug_bounds("visual-focus-stage").is_none());
    window
        .update(v, |s, _, cx| {
            assert_eq!(
                s.sessions[&id].read(cx).input.read(cx).content.as_ref(),
                "Kalsın"
            )
        })
        .unwrap();
}

#[gpui::test]
fn focus_can_pin_a_drawing_and_return_without_revealing_its_details(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::shell::bind_keys(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true);
    });
    let (window, _, id) = super::tests::window(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.simulate_window_resize(window.into(), gpui::size(px(1260.), px(880.)));
    let row = |role: &str, text: String| monocode_core::transcript::Row {
        role: role.into(),
        text,
        first: true,
        sent_at: None,
    };
    let document=monocode_core::visual::VisualDocument{
        id:"pin-test".into(),title:"Çizim".into(),
        source:r#"return ()=>visual.column([
          visual.canvas([visual.rect(16,16,200,80,{radius:8}),visual.label(22,55,'Örnek',{size:'title'})]),
          visual.table(['Şehir','Paket'],[['İzmir','3']])
        ])"#.into()};
    window
        .update(v, |shell, _, cx| {
            let t = shell.sessions[&id].update(cx, |chat, cx| {
                chat.summary.has_messages = true;
                cx.notify();
                chat.transcript.clone()
            });
            t.update(cx, |transcript, cx| {
                transcript.replace_history(
                    vec![
                        row("user", "Durum".into()),
                        row("visual", serde_json::to_string(&document).unwrap()),
                        row(
                            "assistant",
                            "Paketler hazır.\n\n![Kapasite](visual:pin-test)".into(),
                        ),
                    ],
                    cx,
                )
            });
        })
        .unwrap();
    v.run_until_parked();
    v.refresh().unwrap();
    let click = |v: &mut VisualTestContext, name: &'static str| {
        let bounds = v
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
    };
    click(v, "visual-focus");
    assert!(v.debug_bounds("visual-focus-more").is_some());
    click(v, "visual-mark-root/0");
    assert!(v.debug_bounds("lightbox-cancel").is_some());
    click(v, "lightbox-image");
    assert!(v.debug_bounds("lightbox-pin-1").is_some());
    v.simulate_keystrokes("escape escape escape");
    v.run_until_parked();
    assert!(v.debug_bounds("visual-focus-stage").is_none());
    assert!(v.debug_bounds("image-lightbox").is_none());
    window
        .update(v, |shell, _, cx| {
            assert!(
                shell.sessions[&id]
                    .read(cx)
                    .visual_feedback_paths(cx)
                    .unwrap()
                    .is_empty()
            )
        })
        .unwrap();
}

#[gpui::test]
fn full_draft_rejects_the_entire_annotation_without_truncation(cx: &mut TestAppContext) {
    let (window, _, id) = super::tests::window(cx);
    window
        .update(cx, |shell, w, cx| {
            shell.sessions[&id].update(cx, |chat, cx| {
                let draft = "ş".repeat(32 * 1024 - 1);
                chat.input
                    .update(cx, |input, cx| input.set_text(draft.clone(), cx));
                let result = chat.add_visual_feedback(
                    &[],
                    std::path::Path::new("test-mark.png"),
                    "İşaretli görsel",
                    w,
                    cx,
                );
                assert!(result.is_err());
                assert_eq!(chat.input.read(cx).content.as_ref(), draft.as_str());
                assert!(chat.visual_feedback_paths(cx).unwrap().is_empty());
            });
        })
        .unwrap();
}

#[gpui::test]
fn focus_stage_preserves_the_row_and_returns_to_the_pair_after_esc(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::shell::bind_keys(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true);
    });
    let (window, _, active) = super::tests::window(cx);
    let v = &mut VisualTestContext::from_window(window.into(), cx);
    v.simulate_window_resize(window.into(), gpui::size(px(1280.), px(920.)));
    window
        .update(v, |shell, _, cx| {
            let t = shell.sessions[&active].update(cx, |chat, cx| {
                chat.summary.has_messages = true;
                chat.summary.cwd = env!("CARGO_MANIFEST_DIR").into();
                cx.notify();
                chat.transcript.clone()
            });
            t.update(cx, |t, cx| {
                t.file_link_base = Some(env!("CARGO_MANIFEST_DIR").into());
                t.replace_history(
                    vec![monocode_core::transcript::Row {
                        role: "assistant".into(),
                        first: true,
                        sent_at: None,
                        text: "![Önce](assets/monocode.png)\n![Sonra](assets/folder.svg)".into(),
                    }],
                    cx,
                );
            });
        })
        .unwrap();
    v.run_until_parked();
    v.refresh().unwrap();
    v.run_until_parked();
    let click = |v: &mut VisualTestContext, name: &'static str| {
        let hit = v
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        v.simulate_click(hit.center(), Default::default());
        v.run_until_parked();
    };
    let original = v.debug_bounds("native-session-visual").unwrap();
    let a = v.debug_bounds("visual-picture-root/0").unwrap();
    let toolbar = v.debug_bounds("show-root-pair").unwrap();
    click(v, "show-root-swipe");
    assert_eq!(
        v.debug_bounds("show-root-pair"),
        Some(toolbar),
        "Switching inline should leave the toolbar at the same scroll position"
    );
    let swipe = v.debug_bounds("visual-compare-root").unwrap();
    assert!((swipe.size.height - a.size.height).abs() <= px(2.));
    click(v, "show-root-pair");
    click(v, "visual-focus");
    let panel = v
        .debug_bounds("visual-focus-stage")
        .expect("window-sized stage");
    assert_eq!(
        panel.size,
        window.update(v, |_, w, _| w.viewport_size()).unwrap()
    );
    let enlarged = v.debug_bounds("visual-picture-root/0").unwrap();
    assert!(enlarged.size.width > a.size.width);
    assert!(enlarged.size.height > a.size.height);
    click(v, "visual-mark-root/0");
    assert!(v.debug_bounds("lightbox-cancel").is_some());
    v.simulate_keystrokes("escape escape");
    v.run_until_parked();
    assert!(v.debug_bounds("image-lightbox").is_none());
    assert!(v.debug_bounds("visual-focus-stage").is_some());
    click(v, "show-root-swipe");
    assert!(v.debug_bounds("visual-compare-root").is_some());
    click(v, "visual-compare-root");
    v.simulate_keystrokes("right");
    click(v, "show-root-pair");
    click(v, "visual-picture-root/2");
    assert!(v.debug_bounds("image-lightbox").is_some());
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    assert!(v.debug_bounds("image-lightbox").is_none());
    assert!(v.debug_bounds("visual-focus-stage").is_some());
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    assert!(v.debug_bounds("visual-focus-stage").is_none());
    assert_eq!(v.debug_bounds("native-session-visual"), Some(original));
    assert_eq!(v.debug_bounds("visual-picture-root/0"), Some(a));
}
