use super::*;
use gpui::TestAppContext;

fn document(source: &str) -> VisualDocument {
    VisualDocument {
        id: "native-test".into(),
        title: "Native visual".into(),
        source: source.into(),
    }
}
fn first_text(node: &Option<Node>) -> &str {
    match node.as_ref().unwrap() {
        Node::Column { children, .. } => match &children[0] {
            Node::Text { text, .. } => text,
            _ => panic!("Expected text"),
        },
        _ => panic!("Expected column"),
    }
}

#[gpui::test]
fn native_button_preserves_state_across_frames(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::new(
                    document(
                        r#"
        const state = visual.state({count: 0});
        return () => visual.column([
            visual.text(String(state.count)),
            visual.button('Increase', () => { state.count++; })
        ]);
    "#,
                    ),
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("visual-expand").is_none());
    for expected in ["1", "2"] {
        let bounds = visual
            .debug_bounds("visual-button-root/1")
            .expect("Native GPUI button must be present");
        visual.simulate_click(bounds.center(), Default::default());
        visual.run_until_parked();
        window
            .update(visual, |view, _, _| {
                assert_eq!(first_text(&view.tree), expected)
            })
            .unwrap();
    }
}

#[gpui::test]
fn native_tabs_render_and_rebind_selection_across_clicks(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::new(
                    document(
                        r#"
        const state = visual.state({tab: 0});
        return () => visual.column([
            visual.text(String(state.tab)),
            visual.tabs(['First', 'Second', 'Third'], state.tab, value => { state.tab = value; })
        ]);
    "#,
                    ),
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    for (selected, selector) in [
        (1, "visual-tab-root/1-1"),
        (2, "visual-tab-root/1-2"),
        (0, "visual-tab-root/1-0"),
    ] {
        let bounds = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(bounds.center(), Default::default());
        visual.run_until_parked();
        window
            .update(visual, |view, _, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                assert_eq!(first_text(&view.tree), selected.to_string());
                let Some(Node::Column { children, .. }) = &view.tree else {
                    panic!("Expected column")
                };
                let Node::Tabs {
                    selected: actual, ..
                } = &children[1]
                else {
                    panic!("Expected tabs")
                };
                assert_eq!(*actual, selected);
            })
            .unwrap();
    }
}

#[gpui::test]
fn slider_drag_rebinds_callbacks_after_each_native_update(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::new(
                    document(
                        r#"
        const state = visual.state({amount: 0});
        return () => visual.column([
            visual.text(String(state.amount)),
            visual.slider('Amount', state.amount, 0, 100, value => { state.amount = value; })
        ]);
    "#,
                    ),
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    let track = visual.debug_bounds("visual-slider-root/1").unwrap();
    visual.simulate_event(gpui::MouseDownEvent {
        position: point(track.left() + track.size.width * 0.25, track.center().y),
        button: MouseButton::Left,
        modifiers: Default::default(),
        click_count: 1,
        first_mouse: false,
    });
    visual.run_until_parked();
    visual.simulate_event(gpui::MouseMoveEvent {
        position: point(track.left() + track.size.width * 0.75, track.center().y),
        pressed_button: Some(MouseButton::Left),
        modifiers: Default::default(),
    });
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(first_text(&view.tree), "75");
        })
        .unwrap();
}

#[gpui::test]
fn failed_handler_is_contained(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::new(
                    document(
                        r#"
        return () => visual.column([
            visual.text('Still here'),
            visual.button('Fail', () => { throw new Error('Expected failure'); })
        ]);
    "#,
                    ),
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    let fail = visual.debug_bounds("visual-button-root/1").unwrap();
    visual.simulate_click(fail.center(), Default::default());
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            assert!(view.error.as_deref().unwrap().contains("Expected failure"));
            assert_eq!(first_text(&view.tree), "Still here");
        })
        .unwrap();
}

#[gpui::test]
fn native_input_and_selection_keep_working_after_state_updates(cx: &mut TestAppContext) {
    cx.update(crate::input::bind);
    let window=cx.update(|cx|cx.open_window(Default::default(),|_,cx|cx.new(|cx|VisualView::new(document(r#"
        const state = visual.state({query:'',selected:0});
        return () => visual.column([
            visual.text(state.query + ':' + state.selected),
            visual.input('Filter',state.query,value=>{state.query=value;},{placeholder:'Type a filter'}),
            visual.select('Mode',['First','Second'],state.selected,value=>{state.selected=value;})
        ]);
    "#),cx))).unwrap());
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    let field = visual.debug_bounds("visual-input-root/1").unwrap();
    visual.simulate_click(field.center(), Default::default());
    visual.simulate_input("a");
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(first_text(&view.tree), "a:0");
        })
        .unwrap();
    visual.simulate_input("b");
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(first_text(&view.tree), "ab:0");
        })
        .unwrap();
    let option = visual.debug_bounds("visual-option-root/2-1").unwrap();
    visual.simulate_click(option.center(), Default::default());
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            assert_eq!(first_text(&view.tree), "ab:1")
        })
        .unwrap();
    let field = visual.debug_bounds("visual-input-root/1").unwrap();
    visual.simulate_click(field.center(), Default::default());
    visual.simulate_input("c");
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(first_text(&view.tree), "abc:1");
        })
        .unwrap();
}

#[gpui::test]
fn native_scene_orbits_and_reuses_static_projection(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::new(
                    document(
                        r#"
        return () => visual.scene([visual.object({kind:'box'})],{height:240});
    "#,
                    ),
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    let first = window
        .update(visual, |view, _, _| {
            view.scene_cache["root"]
                .borrow()
                .as_ref()
                .unwrap()
                .projection
                .clone()
        })
        .unwrap();
    visual.refresh().unwrap();
    visual.run_until_parked();
    let second = window
        .update(visual, |view, _, _| {
            view.scene_cache["root"]
                .borrow()
                .as_ref()
                .unwrap()
                .projection
                .clone()
        })
        .unwrap();
    assert!(
        Rc::ptr_eq(&first, &second),
        "Static repaints should reuse projected geometry"
    );
    let bounds = visual.debug_bounds("visual-scene-root").unwrap();
    visual.simulate_event(gpui::MouseDownEvent {
        position: bounds.center(),
        button: MouseButton::Left,
        modifiers: Default::default(),
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(gpui::MouseMoveEvent {
        position: bounds.center() + point(px(60.), px(25.)),
        pressed_button: Some(MouseButton::Left),
        modifiers: Default::default(),
    });
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            let orbit = view.orbits["root"];
            assert!((orbit.yaw - 0.6).abs() < 0.001);
            assert!((orbit.pitch - 0.25).abs() < 0.001);
            let after = view.scene_cache["root"]
                .borrow()
                .as_ref()
                .unwrap()
                .projection
                .clone();
            assert!(!Rc::ptr_eq(&first, &after));
        })
        .unwrap();
}

#[gpui::test]
fn tall_visual_uses_full_height_and_wheel_scrolls_the_conversation(cx: &mut TestAppContext) {
    struct Conversation {
        view: gpui::Entity<VisualView>,
        scroll: gpui::ScrollHandle,
    }
    impl Render for Conversation {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("visual-test-conversation")
                .debug_selector(|| "visual-test-conversation".into())
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(self.view.clone())
        }
    }
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            let view = cx.new(|cx| {
                VisualView::new(
                    document(
                        r#"
                return () => visual.column(Array.from({length: 40}, (_, i) =>
                    visual.button('Row ' + i, () => {})), {gap: 12});
            "#,
                    ),
                    cx,
                )
            });
            cx.new(|_| Conversation {
                view,
                scroll: gpui::ScrollHandle::new(),
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.simulate_window_resize(window.into(), size(px(800.), px(500.)));
    visual.run_until_parked();
    let content = visual.debug_bounds("visual-content").unwrap();
    assert!(
        content.size.height > px(1400.),
        "All forty rows must contribute to the visual's height: {content:?}"
    );
    window
        .update(visual, |conversation, _, _| {
            assert!(conversation.scroll.max_offset().y > px(900.));
            assert_eq!(conversation.scroll.offset().y, px(0.));
        })
        .unwrap();
    let viewport = visual.debug_bounds("visual-test-conversation").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-180.))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    visual.run_until_parked();
    window
        .update(visual, |conversation, _, _| {
            assert!(
                conversation.scroll.offset().y < px(-100.),
                "Scrolling over a tall visual must move the conversation"
            );
        })
        .unwrap();
    assert_eq!(
        visual.debug_bounds("visual-content").unwrap().size.height,
        content.size.height
    );
}

#[gpui::test]
fn width_changes_emit_row_remeasure_events(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| VisualView::new(document("return () => visual.text('Ready');"), cx))
        })
        .unwrap()
    });
    let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    let count = Rc::new(Cell::new(0));
    let event_count = count.clone();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&view, move |_, _: &VisualChanged, _| {
            event_count.set(event_count.get() + 1)
        })
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    count.set(0);
    visual.simulate_window_resize(window.into(), size(px(300.), px(700.)));
    visual.refresh().unwrap();
    visual.run_until_parked();
    assert!(
        count.get() > 0,
        "Responsive width changes must also remeasure the transcript row"
    );
}

#[gpui::test]
fn showcase_focus_compare_resize_and_disclose_keep_the_selected_option(cx: &mut TestAppContext) {
    let window=cx.update(|cx|cx.open_window(Default::default(),|_,cx|cx.new(|cx|VisualView::new(document(r#"
        const s=visual.state({count:0});
        return ()=>visual.showcase([
            {title:'Martı', summary:'Sahile uyuyor.',view:visual.text('M')},
            {title:'Yıldız',view:visual.text('Y'),details:visual.button('More '+s.count,()=>{s.count++})}
        ],{compare:false});"#),cx))).unwrap());
    let v = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    v.simulate_window_resize(window.into(), size(px(780.), px(720.)));
    v.run_until_parked();
    let click = |v: &mut gpui::VisualTestContext, id: &'static str| {
        let center = v
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("Missing {id}"))
            .center();
        v.simulate_click(center, Default::default());
        v.run_until_parked();
    };
    assert!(v.debug_bounds("show-root-item-0").is_some());
    assert!(v.debug_bounds("show-root-item-1").is_none());
    click(v, "show-root-compare");
    let a = v.debug_bounds("show-root-item-0").unwrap();
    let b = v.debug_bounds("show-root-item-1").unwrap();
    assert_eq!(a.top(), b.top());
    assert!(a.right() < b.left());
    assert!((a.size.width - b.size.width).abs() <= px(1.));
    click(v, "show-root-zoom-1");
    assert!(v.debug_bounds("show-root-item-0").is_none());
    assert!(v.debug_bounds("visual-button-root/3").is_none());
    click(v, "show-root-details-1");
    click(v, "visual-button-root/3");
    window.update(v,|view,_,_|{
        assert!(view.error.is_none());
        assert!(matches!(node_at(view.tree.as_ref().unwrap(),"root/3"),Some(Node::Button{label,..}) if label=="More 1"));
    }).unwrap();
    click(v, "show-root-compare");
    v.simulate_window_resize(window.into(), size(px(340.), px(760.)));
    v.refresh().unwrap();
    v.run_until_parked();
    let a = v.debug_bounds("show-root-item-0").unwrap();
    let b = v.debug_bounds("show-root-item-1").unwrap();
    assert!(a.bottom() < b.top(), "{a:?} {b:?}");
    assert!(a.right() <= px(340.) && b.right() <= px(340.));
    click(v, "show-root-zoom-1");
    assert!(v.debug_bounds("visual-button-root/3").is_some());
}

#[cfg(target_os = "macos")]
// Pin the same camera and scale. Only the delivery box changes.
const DELIVERY: &str = r#"
        // Use physical tones on surfaces that must read the same under both themes.
        function cart(tall) {
            const parts=[], orange='warning', ivory='porcelain', dark='graphite';
            const paint=tall?'positive':'series3', roof=tall?1.10:.69;
            const add=(position,scale,color,rotation=[0,0,0],kind='box')=>
                parts.push(visual.object({kind},{position,scale,color,rotation}));
            add([0,-.43,0],[2.81,.21,1.22],dark);
            add([0,-.29,0],[2.85,.22,1.26],orange);
            add([.85,.007,0],[.98,.45,1.2],orange);
            add([.827,.302,0],[.87,.43,1.15],'marine');
            add([.832,.566,0],[.99,.107,1.235],ivory);
            add([1.291,.016,0],[.305,.227,1.18],orange);
            add([1.412,-.141,0],[.077,.235,1.17],orange);
            add([1.44,-.345,0],[.16,.124,1.3],'steel');
            add([1.475,-.136,0],[.072,.17,.557],dark);
            for(const y of [-.18,-.13,-.08]) add([1.515,y,0],[.012,.012,.50],'steel');
            add([1.528,-.324,0],[.02,.086,.282],ivory);
            add([-.54,(roof-.16)/2,0],[1.665,roof+.16,1.194],paint);
            add([-.54,roof,0],[1.737,.073,1.252],paint);
            add([-.54,-.144,0],[1.74,.063,1.252],'steel');
            for(const s of [-1,1]){
                const side=(x,y,z,w,h,d,c,r=0)=>add([x,y,z*s],[w,h,d],c,[0,0,r]);
                for(const x of [-1.358,.269]) side(x,(roof-.15)/2,.603,.045,roof+.15,.026,'steel');
                side(-.54,.204,.617,.684,.397,.031,ivory);
                for(const dir of [-1,1]) side(-.54+.157*dir,.281,.638,.378,.042,.018,paint,.54*dir);
                side(-.54,-.039,.609,1.53,.028,.013,ivory);
                for(const x of [.429,1.228])side(x,.334,.572,.076,.425,.061,orange);
                side(.808,.321,.587,.042,.42,.05,dark);
                side(.845,.102,.606,.96,.047,.03,ivory);
                side(.586,-.009,.614,.159,.042,.04,dark);
                side(1.209,.194,.659,.051,.048,.182,dark);
                side(1.188,.25,.742,.071,.148,.103,'steel');
                side(1.458,-.13,.438,.08,.171,.221,dark);
                side(1.504,-.112,.433,.056,.11,.164,ivory);
                side(1.495,-.205,.458,.054,.052,.124,'brass');
                side(-1.418,-.244,.51,.073,.147,.155,'negative');
                for(const x of [-.907,.89]) {
                    for(const [offset,diameter,depth,color] of [[.592,.639,.228,dark],[.714,.423,.046,'steel'],[.744,.291,.034,ivory],[.773,.146,.037,'brass']]){
                        add([x,-.509,offset*s],[diameter,depth,diameter],color,[Math.PI/2,0,0],'cylinder');
                    }
                }
            }
            return visual.scene(parts,{height:252,camera:{eye:[3.12,1.65,5.32],target:[0,.08,0],fov:30}});
        }
        return ()=>visual.showcase([
          {title:'Kısa kasa',summary:'Alçak geçitlere sığar.',view:cart(false),details:visual.code('const height = 0.85;', {language:'js'})},
          {title:'Yüksek kasa',summary:'Daha büyük paketler sığar.',view:cart(true),details:visual.code('const height = 1.26;', {language:'js'})}
        ],{compare:true});
    "#;

#[cfg(target_os = "macos")]
mod stage;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "Requires a Metal device"]
fn showcase_headless_native_frames() {
    use std::sync::Arc;
    struct Frame(gpui::Entity<VisualView>);
    impl Render for Frame {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p_3()
                .bg(gpui::rgb(0x131820))
                .child(self.0.clone())
        }
    }
    let example = DELIVERY;
    let files = r#"return ()=>visual.showcase([
      {title:"Uygulama simgesi", summary:"PNG dosyası kırpılmadan görünür.", view:visual.file("assets/monocode.png")},
      {title:"Kaydırıcının kodu",summary:"Sınırlar ve adım boyu burada.",view:visual.file("src/visuals.rs",{line:LINE})}
    ],{compare:true});"#;
    let line = include_str!("../visuals.rs")
        .lines()
        .position(|s| s.starts_with("struct SliderDrag"))
        .unwrap()
        + 1;
    let files = files.replace("line:LINE", &format!("line:{line}"));
    // Match the example's baseline and distinguish it from its one-letter bonus.
    let budget = r#"
        return ()=>visual.showcase([{
          title:"Dört efekt 1.600 altın tutuyor.",
          summary:"Efektleri çıkarırsan elinde 4.225 altın kalır.",
          view:visual.column([
            visual.stat("Dört efektten sonra kalan","2.625 altın",{color:"positive"}),
            visual.progress("Harcanan pay",2760,{max:5385,detail:"5.385 altının 2.760’ı harcandı."})
          ]),
          details:visual.table(["Kalem","Altın"],[["Temel gelir","5.360"],["Acele bonusu","25"],["Diğer harcamalar","1.160"],["Efektler","1.600"]])
        }]);"#;
    for (name, width, height, source, light) in [
        ("wide", 820., 500., example, false),
        ("stage", 1160., 820., example, false),
        ("narrow", 352., 986., example, false),
        ("light", 820., 500., example, true),
        ("files", 840., 486., files.as_str(), false),
        ("budget", 620., 370., budget, false),
        ("ideas", 750., 244., example, false),
        ("results", 710., 360., example, false),
    ] {
        let mut cx = gpui::HeadlessAppContext::with_platform(
            Arc::new(gpui_apple::AppleTextSystem::new()),
            Arc::new(crate::assets::Assets),
            || {
                Ok(Some(Box::new(
                    gpui_apple::metal_renderer::MetalHeadlessRenderer::new(),
                )))
            },
        );
        let window = cx
            .open_window(size(px(width), px(height)), |window, cx| {
                let prefs = crate::settings::Preferences {
                    theme: if light { "light".into() } else { "dark".into() },
                    ..Default::default()
                };
                crate::theme::configure_project(
                    &prefs,
                    None,
                    light,
                    crate::theme::WindowSurface {
                        photo: true,
                        glass: true,
                    },
                    false,
                );
                assert_eq!(surface().a, 1.);
                let view = cx.new(|cx| {
                    let mut view = if matches!(name, "ideas" | "results") {
                        VisualView::media(crate::transcript::visuals::example_story(name), cx)
                    } else {
                        VisualView::new(document(source), cx)
                    };
                    assert!(view.error.is_none(), "{:?}", view.error);
                    view.set_root(Some(env!("CARGO_MANIFEST_DIR")), cx);
                    view.set_inline(
                        Some(
                            match name {
                                "ideas" => "Seçenekler",
                                "results" => "Dosya değişiklikleri",
                                "files" => "Dosyalar sohbette nasıl görünüyor?",
                                "budget" => "Dört efekti de alırsam ne kalır?",
                                _ => "Hangi kasa teslimat için daha uygun?",
                            }
                            .into(),
                        ),
                        cx,
                    );
                    if name == "stage" {
                        view.set_answer(
                            "Yüksek kasa büyük paketleri taşır, kısa kasa alçak geçitlerden geçer."
                                .into(),
                            cx,
                        );
                        view.enter_focus(window, cx);
                    }
                    view
                });
                cx.new(|_| Frame(view))
            })
            .unwrap();
        cx.run_until_parked();
        for _ in 0..3 {
            cx.update_window(window.into(), |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx)
            })
            .unwrap();
            cx.run_until_parked();
        }
        let frame = cx.capture_screenshot(window.into()).unwrap();
        let scale = cx
            .update_window(window.into(), |_, w, _| w.scale_factor())
            .unwrap();
        assert_eq!(
            frame.dimensions(),
            ((width * scale) as u32, (height * scale) as u32)
        );
        if let Some(folder) = std::env::var_os("MONOCODE_VISUAL_TEST_DIR") {
            frame
                .save(std::path::PathBuf::from(folder).join(format!("{name}.png")))
                .unwrap();
        }
        assert!(
            frame
                .pixels()
                .filter(|p| p.0[0] > 172 && p.0[1] > 172 && p.0[2] > 172)
                .count()
                > 100,
            "{name} must include legible content"
        );
        assert!(
            matches!(name, "ideas" | "results")
                || frame
                    .pixels()
                    .filter(|p| p.0[0].abs_diff(p.0[1]) > 50)
                    .count()
                    > 100,
            "{name} must contain the preview"
        );
    }
}

#[gpui::test]
fn side_by_side_orbit_and_reset_survive_focus(cx: &mut TestAppContext) {
    let window=cx.update(|cx|cx.open_window(Default::default(),|_,cx|cx.new(|cx|VisualView::new(document(r#"
        const model=kind=>visual.scene([visual.object({kind})],{height:200});
        return ()=>visual.showcase([{title:'Küp',view:model('box')},{title:'Küre',view:model('sphere')}],{compare:true});"#),cx))).unwrap());
    let v = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    v.simulate_window_resize(window.into(), size(px(820.), px(720.)));
    v.run_until_parked();
    let first = v.debug_bounds("visual-scene-root/0").unwrap();
    v.simulate_event(gpui::MouseDownEvent {
        position: first.center(),
        button: MouseButton::Left,
        modifiers: Default::default(),
        click_count: 1,
        first_mouse: false,
    });
    v.simulate_event(gpui::MouseMoveEvent {
        position: first.center() + point(px(50.), px(12.)),
        pressed_button: Some(MouseButton::Left),
        modifiers: Default::default(),
    });
    v.simulate_event(gpui::MouseUpEvent {
        position: first.center(),
        button: MouseButton::Left,
        click_count: 1,
        modifiers: Default::default(),
    });
    v.run_until_parked();
    let yaw = |v: &mut gpui::VisualTestContext, key: &str| {
        window
            .update(v, |view, _, _| {
                view.scene_cache[key].borrow().as_ref().unwrap().orbit.yaw
            })
            .unwrap()
    };
    assert!((yaw(v, "root/0") - 0.5).abs() < 0.001);
    assert_eq!(yaw(v, "root/0"), yaw(v, "root/2"));
    let click = |v: &mut gpui::VisualTestContext, id: &'static str| {
        let center = v
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("Missing {id}"))
            .center();
        v.simulate_click(center, Default::default());
        v.run_until_parked();
    };
    click(v, "show-root-zoom-1");
    assert!(v.debug_bounds("visual-scene-root/2").unwrap().size.height > first.size.height);
    assert!((yaw(v, "root/2") - 0.5).abs() < 0.001);
    click(v, "show-root-compare");
    assert_eq!(yaw(v, "root/0"), yaw(v, "root/2"));
    click(v, "visual-camera-reset-root");
    assert_eq!(yaw(v, "root/0"), 0.);
    assert_eq!(yaw(v, "root/2"), 0.);
}

#[gpui::test]
fn verification_needs_a_visible_frame_and_resets_for_new_content(cx: &mut TestAppContext) {
    use verification::Status;
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::new(
                    document("return ()=>visual.scene([visual.object({kind:'box'})]);"),
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.present_if_needed();
    });
    window
        .update(visual, |view, _, _| {
            assert_eq!(view.draw_status(), Status::Drawn);
            view.checks.clear();
            assert_eq!(view.draw_status(), Status::Pending);
        })
        .unwrap();
    visual.simulate_visibility_change(gpui::WindowVisibility::Hidden);
    visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.present_if_needed();
    });
    window
        .update(visual, |view, _, _| {
            assert_eq!(view.draw_status(), Status::Pending)
        })
        .unwrap();
    visual.simulate_visibility_change(gpui::WindowVisibility::Visible);
    visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.present_if_needed();
    });
    window
        .update(visual, |view, _, _| {
            assert_eq!(view.draw_status(), Status::Drawn)
        })
        .unwrap();
}

#[gpui::test]
fn a_blank_canvas_cannot_use_its_heading_or_card_as_paint_evidence(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                VisualView::media(
                    Node::Canvas {
                        width: 240.,
                        height: 80.,
                        shapes: vec![Shape::Rect {
                            x: 400.,
                            y: 400.,
                            width: 20.,
                            height: 20.,
                            radius: None,
                            color: ThemeColor::Ink,
                        }],
                    },
                    cx,
                )
            })
        })
        .unwrap()
    });
    let visual = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.present_if_needed();
    });
    window
        .update(visual, |view, _, _| {
            assert_eq!(view.draw_status(), verification::Status::Failed)
        })
        .unwrap();
}
