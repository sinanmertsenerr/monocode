use super::*;
use std::fs;

pub(super) struct Example(pub(super) std::path::PathBuf);
impl Drop for Example {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Example {
    pub(super) fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("mono-visual-{}", monocode_core::mono::new_id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn request(&self, path: &str) -> Request {
        Request::File {
            path: path.into(),
            poster: None,
            line: 1,
        }
    }
    fn load(&self, request: Request) -> Result<Artifact, String> {
        let scope = monocode_core::visual::preview::Scope::new(
            &self.0,
            &Default::default(),
            Arc::default(),
        );
        load::read(
            &request,
            Some(&scope),
            0,
            true,
            &gpui::SvgRenderer::new(Arc::new(())),
        )
    }
}

#[test]
fn preview_preserves_original_and_loads_only_approved_poster_pixels() {
    let dir = Example::new();
    fs::write(dir.0.join("scene.blend"), b"no thumbnail").unwrap();
    image::RgbaImage::from_pixel(3, 2, image::Rgba([17, 35, 99, 255]))
        .save(dir.0.join("result.png"))
        .unwrap();
    let value = dir
        .load(Request::File {
            path: "scene.blend".into(),
            poster: Some("result.png".into()),
            line: 1,
        })
        .unwrap();
    assert_eq!(value.path.unwrap().file_name().unwrap(), "scene.blend");
    let Content::Picture(image) = value.content else {
        panic!("expected poster")
    };
    assert_eq!(image.size(0).width.0, 3);
    assert_eq!(&image.as_bytes(0).unwrap()[..4], &[99, 35, 17, 255]);
    assert!(
        dir.load(Request::File {
            path: "scene.blend".into(),
            poster: Some("../bad.png".into()),
            line: 1
        })
        .is_err()
    );
    assert!(dir.load(dir.request("missing.png")).is_err());
    let missing = dir
        .load(Request::File {
            path: "scene.blend".into(),
            poster: Some("missing.png".into()),
            line: 1,
        })
        .unwrap();
    assert!(matches!(missing.content, Content::Info(_)));
    assert!(missing.path.is_some());
}

#[test]
fn code_is_read_as_text_without_execution_and_binary_has_a_fallback() {
    let dir = Example::new();
    fs::write(
        dir.0.join("example.jsx"),
        "const a = 10;\nconst b = 20;\nthrow new Error();\n",
    )
    .unwrap();
    let value = dir
        .load(Request::File {
            path: "example.jsx".into(),
            poster: None,
            line: 2,
        })
        .unwrap();
    let Content::Code(code) = value.content else {
        panic!("expected code")
    };
    assert_eq!(code.start, 2);
    assert_eq!(code.source, "const b = 20;\nthrow new Error();");
    fs::write(dir.0.join("archive.zzz"), [0, 1, 2, 0xff, 0xf1]).unwrap();
    let value = dir.load(dir.request("archive.zzz")).unwrap();
    assert!(matches!(value.content, Content::Info(_)));
    assert_eq!(value.bytes, 5);
    fs::write(dir.0.join("bad.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    assert!(matches!(
        dir.load(dir.request("bad.png")).unwrap().content,
        Content::Info(_)
    ));
}

#[test]
fn a_local_obj_opens_as_real_orbit_geometry() {
    let dir = Example::new();
    fs::write(
        dir.0.join("model.obj"),
        "v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\n",
    )
    .unwrap();
    let value = dir.load(dir.request("model.obj")).unwrap();
    let Content::Model(objects) = value.content else {
        panic!("expected mesh")
    };
    assert!(
        matches!(&objects[0].geometry,monocode_core::visual::Geometry::Mesh{indices,..} if indices.len()==1)
    );
}

#[test]
fn preview_tables_respect_quotes_utf16_and_code_limits() {
    let dir = Example::new();
    fs::write(
        dir.0.join("data.csv"),
        "Ad,Detay\r\n\"Martı, bir\",\"A \"\"alıntı\"\"\"\nYıldız,\"iki\nsatır\"\n",
    )
    .unwrap();
    let data = dir.load(dir.request("data.csv")).unwrap();
    let Content::Rows(rows) = data.content else {
        panic!("table")
    };
    assert_eq!(rows[1], ["Martı, bir", "A \"alıntı\""]);
    assert_eq!(rows[2], ["Yıldız", "iki satır"]);
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend("Çalışma".encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(dir.0.join("text.txt"), bytes).unwrap();
    let data = dir.load(dir.request("text.txt")).unwrap();
    assert!(matches!(data.content,Content::Code(code) if code.source=="Çalışma"));
    let data = dir
        .load(Request::Code {
            source: "İ".repeat(2000),
            language: "".into(),
            start: 5,
        })
        .unwrap();
    assert!(matches!(data.content,Content::Code(code) if code.more && code.source.ends_with('…')));
}

#[test]
fn svg_and_mermaid_show_rendered_content() {
    let dir = Example::new();
    fs::write(dir.0.join("shape.svg"),r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="60" height="20" fill="red"/></svg>"#).unwrap();
    let Content::Picture(svg) = dir.load(dir.request("shape.svg")).unwrap().content else {
        panic!("SVG")
    };
    assert_eq!(svg.size(0).width.0, 2 * svg.size(0).height.0);
    fs::write(dir.0.join("flow.mmd"), "graph LR\n A --> B\n").unwrap();
    let archive =
        monocode_core::visual::preview::Archive::new(dir.0.join("db.threads/chat")).row(1);
    let scope =
        monocode_core::visual::preview::Scope::new(&dir.0, &Default::default(), Arc::default());
    let read = |dark| {
        snapshot::read(
            &dir.request("flow.mmd"),
            Some(&scope),
            Some(&archive),
            0,
            dark,
            &gpui::SvgRenderer::new(Arc::new(())),
        )
        .unwrap()
    };
    assert!(matches!(read(true).content, Content::Picture(_)));
    fs::remove_file(dir.0.join("flow.mmd")).unwrap();
    assert_eq!(read(false).storage, Storage::Restored);
}

#[cfg(target_os = "macos")]
#[test]
fn actual_pdf_pages_audio_samples_and_video_frames() {
    let dir = Example::new();
    let mut pdf = String::from("%PDF-1.4\n");
    let mut xref = String::from("xref\n0 5\n0000000000 65535 f \n");
    for (i, body) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << >> >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 250] /Resources << >> >>",
    ]
    .into_iter()
    .enumerate()
    {
        xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    pdf.push_str(&format!(
        "{xref}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
        pdf.len()
    ));
    fs::write(dir.0.join("pages.pdf"), pdf).unwrap();
    let first = dir.load(dir.request("pages.pdf")).unwrap();
    assert_eq!(first.pages, 2);
    let Content::Picture(page) = first.content else {
        panic!("first page")
    };
    assert!(page.size(0).height.0 > page.size(0).width.0);
    let (second, count) = macos::thumbnail(&dir.0.join("pages.pdf"), 1).unwrap();
    assert_eq!(count, 2);
    assert!(second.size(0).width.0 > second.size(0).height.0);
    assert!(macos::thumbnail(&dir.0.join("pages.pdf"), 2).is_none());
    let scope =
        monocode_core::visual::preview::Scope::new(&dir.0, &Default::default(), Arc::default());
    let archive =
        monocode_core::visual::preview::Archive::new(dir.0.join("db.threads/chat")).row(1);
    let read = |page| {
        snapshot::read(
            &dir.request("pages.pdf"),
            Some(&scope),
            Some(&archive),
            page,
            true,
            &gpui::SvgRenderer::new(Arc::new(())),
        )
    };
    assert_eq!(read(0).unwrap().storage, Storage::Saved);
    fs::write(dir.0.join("pages.pdf"), b"new revision").unwrap();
    assert!(read(1).is_err());
    assert_eq!(read(0).unwrap().storage, Storage::Restored);

    let mut wav = b"RIFF".to_vec();
    wav.extend(16036u32.to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(8000u32.to_le_bytes());
    wav.extend(16000u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(16000u32.to_le_bytes());
    for i in 0..8000 {
        wav.extend(if i < 4000 { 0i16 } else { 4000i16 }.to_le_bytes());
    }
    fs::write(dir.0.join("test.wav"), wav).unwrap();
    let (peaks, duration) = macos::audio(&dir.0.join("test.wav")).unwrap();
    assert!((duration - 1.).abs() < 0.01);
    assert!(peaks[20] < 0.01 && peaks[120] > 0.95);
    fs::write(
        dir.0.join("video.mp4"),
        include_bytes!("../../../../../tests/browser/fixtures/preview.mp4"),
    )
    .unwrap();
    assert!(matches!(
        dir.load(dir.request("video.mp4")).unwrap().content,
        Content::Picture(_)
    ));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "Requires SceneKit and a Metal device"]
fn real_glb_creates_a_nonempty_model_thumbnail() {
    let dir = Example::new();
    let mut json=br#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],"meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],"buffers":[{"byteLength":36}],"bufferViews":[{"buffer":0,"byteLength":36}],"accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[-1,-1,0],"max":[1,1,0]}]}"#.to_vec();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    let mut glb = b"glTF\x02\0\0\0".to_vec();
    glb.extend(((json.len() + 28 + 36) as u32).to_le_bytes());
    glb.extend((json.len() as u32).to_le_bytes());
    glb.extend(b"JSON");
    glb.extend(json);
    glb.extend(36u32.to_le_bytes());
    glb.extend(b"BIN\0");
    for p in [-1f32, -1., 0., 1., -1., 0., 0., 1., 0.] {
        glb.extend(p.to_le_bytes());
    }
    fs::write(dir.0.join("example.glb"), glb).unwrap();
    let result = dir.load(dir.request("example.glb")).unwrap();
    let Content::Picture(render) = result.content else {
        panic!("expected GLB picture")
    };
    let pixels = render.as_bytes(0).unwrap();
    assert!(pixels.chunks_exact(4).any(|pixel| pixel != &pixels[..4]));
}

#[test]
fn tall_and_square_previews_are_centered_and_never_cropped() {
    let bounds = Bounds::new(point(px(8.), px(16.)), size(px(380.), px(200.)));
    let square = contain(bounds, 1024, 1024);
    assert_eq!(square.origin, point(px(98.), px(16.)));
    assert_eq!(square.size, size(px(200.), px(200.)));
    let portrait = contain(bounds, 1000, 2000);
    assert_eq!(portrait.origin, point(px(148.), px(16.)));
    assert_eq!(portrait.size, size(px(100.), px(200.)));
    let banner = contain(bounds, 760, 100);
    assert_eq!(banner.origin, point(px(8.), px(91.)));
    assert_eq!(banner.size, size(px(380.), px(50.)));
}

#[test]
fn large_poster_opens_the_original_pixels_while_the_source_opens_the_model() {
    let dir = Example::new();
    fs::write(dir.0.join("design.blend"), b"model").unwrap();
    let path = dir.0.join("detail.png");
    image::RgbaImage::from_pixel(2240, 840, image::Rgba([20, 25, 55, 255]))
        .save(&path)
        .unwrap();
    for request in [
        dir.request("detail.png"),
        Request::File {
            path: "design.blend".into(),
            poster: Some("detail.png".into()),
            line: 1,
        },
    ] {
        let value = dir.load(request).unwrap();
        assert_eq!(value.original.as_ref(), Some(&path.canonicalize().unwrap()));
        let Content::Picture(image) = value.content else {
            panic!("missing preview")
        };
        assert_eq!(image.size(0).width.0, 1280);
        assert_eq!(image.size(0).height.0, 480);
    }
}

impl Example {
    fn archived(&self, request: Request, turn: &str) -> Result<Artifact, String> {
        let scope = monocode_core::visual::preview::Scope::new(
            &self.0,
            &Default::default(),
            Arc::default(),
        );
        let archive =
            monocode_core::visual::preview::Archive::new(self.0.join("db.threads/session"))
                .message(turn);
        snapshot::read(
            &request,
            Some(&scope),
            Some(&archive),
            0,
            true,
            &gpui::SvgRenderer::new(Arc::new(())),
        )
    }
}

#[test]
fn archive_restores_what_was_shown_even_after_replacement_or_deletion() {
    let dir = Example::new();
    let source = dir.0.join("v.png");
    let create = |r| {
        image::RgbaImage::from_pixel(3, 2, image::Rgba([r, 35, 99, 255]))
            .save(&source)
            .unwrap()
    };
    let value = |turn| dir.archived(dir.request("v.png"), turn).unwrap();
    let pixel = |item: Artifact| {
        let Content::Picture(image) = item.content else {
            panic!("missing pixels")
        };
        image.as_bytes(0).unwrap()[2]
    };
    create(17);
    assert_eq!(pixel(value("v1")), 17);
    create(44);
    assert_eq!(pixel(value("v1")), 17);
    assert_eq!(pixel(value("v2")), 44);
    fs::remove_file(source).unwrap();
    let restored = value("v1");
    assert!(restored.path.is_none() && restored.original.is_none());
    assert_eq!(restored.storage, Storage::Restored);
    assert_eq!(pixel(restored), 17);
    assert_eq!(pixel(value("v2")), 44);
    assert!(dir.archived(dir.request("v.png"), "different").is_err());
}

#[test]
fn archive_preserves_poster_mesh_table_and_only_the_displayed_text_excerpt() {
    let dir = Example::new();
    let read = |path| dir.archived(dir.request(path), "turn").unwrap();
    for (name, text) in [
        ("test.obj", "v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\n"),
        ("data.csv", "A,B\n1,2"),
        ("src.rs", "fn main() {}"),
    ] {
        let path = dir.0.join(name);
        fs::write(&path, text).unwrap();
        assert_eq!(read(name).storage, Storage::Saved);
        fs::remove_file(&path).unwrap();
    }
    assert!(matches!(read("test.obj").content, Content::Model(_)));
    assert!(matches!(read("data.csv").content,Content::Rows(r) if r[1][0]=="1"));
    assert!(matches!(read("src.rs").content,Content::Code(c) if c.source=="fn main() {}"));
    image::RgbaImage::from_pixel(10, 20, image::Rgba([1, 2, 3, 255]))
        .save(dir.0.join("poster.png"))
        .unwrap();
    fs::write(dir.0.join("x.blend"), b"invalid").unwrap();
    let request = Request::File {
        path: "x.blend".into(),
        poster: Some("poster.png".into()),
        line: 1,
    };
    assert_eq!(
        dir.archived(request.clone(), "turn").unwrap().storage,
        Storage::Saved
    );
    fs::remove_file(dir.0.join("poster.png")).unwrap();
    fs::remove_file(dir.0.join("x.blend")).unwrap();
    assert!(matches!(
        dir.archived(request, "turn").unwrap().content,
        Content::Picture(_)
    ));
}

#[test]
fn fully_transparent_images_and_empty_files_are_not_successful_previews() {
    let dir = Example::new();
    image::RgbaImage::new(12, 8)
        .save(dir.0.join("blank.png"))
        .unwrap();
    fs::write(dir.0.join("empty.txt"), b"").unwrap();
    for name in ["blank.png", "empty.txt"] {
        let result = dir.archived(dir.request(name), "turn").unwrap();
        assert_ne!(result.storage, Storage::Saved);
        assert!(matches!(result.content, Content::Info(_)));
    }
}

#[test]
fn user_photos_restore_for_both_tiles_and_lightbox_without_path_access() {
    let dir = Example::new();
    let photo = dir.0.join("drop.png");
    let archive =
        monocode_core::visual::preview::Archive::new(dir.0.join("store.threads/chat")).photo(111);
    let renderer = gpui::SvgRenderer::new(Arc::new(()));
    image::RgbaImage::from_pixel(48, 30, image::Rgba([12, 34, 56, 255]))
        .save(&photo)
        .unwrap();
    let (original, _) = stored_photo(&photo, &archive, &renderer).unwrap();
    fs::remove_file(&photo).unwrap();
    let (copy, path) = stored_photo(&photo, &archive, &renderer).unwrap();
    assert!(path.is_none());
    assert_eq!(original.as_bytes(0), copy.as_bytes(0));
    assert!(stored_photo(&photo, &archive.photo(112), &renderer).is_none());
}

#[test]
fn attachment_access_is_exact_and_never_follows_replacement_links() {
    let dir = Example::new();
    let photo = dir.0.join("photo.png");
    let sibling = dir.0.join("other.png");
    fs::write(&photo, b"one").unwrap();
    fs::write(&sibling, b"two").unwrap();
    let scope = monocode_core::visual::preview::Scope::photo(&photo);
    assert!(scope.resolve(photo.to_str().unwrap()).is_ok());
    assert!(scope.resolve(sibling.to_str().unwrap()).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(&photo).unwrap();
        std::os::unix::fs::symlink(sibling, &photo).unwrap();
        assert!(scope.resolve(photo.to_str().unwrap()).is_err());
    }
}

#[test]
fn a_blender_export_keeps_interactive_geometry_and_its_poster_in_history() {
    // Optional real-world regression input. The core has in-tree synthetic
    // coverage across SDNA versions, compressed data and malformed scenes.
    let Some(sample) = std::env::var_os("MONOCODE_TEST_BLEND") else {
        return;
    };
    let dir = Example::new();
    let path = dir.0.join("cube.blend");
    fs::copy(sample, &path).unwrap();
    let load = || dir.archived(dir.request("cube.blend"), "turn").unwrap();
    let first = load();
    assert!(matches!(first.content, Content::Picture(_)));
    fs::remove_file(path).unwrap();
    let copy = load();
    assert_eq!(copy.storage, Storage::Restored);
    let geometry = &copy.alternate.as_ref().unwrap()[0].geometry;
    assert!(
        matches!(geometry,monocode_core::visual::Geometry::Mesh{vertices,indices} if vertices.len()==8 && indices.len()==12)
    );
}

fn write_motion(path: &std::path::Path) {
    let mut gif = image::codecs::gif::GifEncoder::new(fs::File::create(path).unwrap());
    gif.set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    for color in [[16, 32, 64, 255], [192, 64, 32, 255]] {
        gif.encode_frame(image::Frame::from_parts(
            image::RgbaImage::from_pixel(20, 12, image::Rgba(color)),
            0,
            0,
            image::Delay::from_numer_denom_ms(250, 1),
        ))
        .unwrap();
    }
}

#[test]
fn motion_has_a_real_poster_and_a_saved_still_after_deletion() {
    let dir = Example::new();
    let path = dir.0.join("demo.gif");
    write_motion(&path);
    let file = dir.archived(dir.request("demo.gif"), "motion").unwrap();
    assert!(file.animated);
    let Content::Picture(poster) = &file.content else {
        panic!("no poster");
    };
    let clip = load::motion(&path).unwrap();
    let index = clip.frame(std::time::Duration::from_millis(260));
    assert_eq!(index, 1);
    let image = clip.image;
    assert_ne!(poster.as_bytes(0), image.as_bytes(index));
    assert_eq!(&image.as_bytes(index).unwrap()[..4], &[32, 64, 192, 255]);
    fs::remove_file(path).unwrap();
    let saved = dir.archived(dir.request("demo.gif"), "motion").unwrap();
    assert!(!saved.animated);
    assert!(matches!(saved.content, Content::Picture(_)));
}

#[gpui::test]
fn deleted_file_view_reopens_in_a_fresh_window_and_is_verified(cx: &mut gpui::TestAppContext) {
    let dir = Example::new();
    let photo = dir.0.join("first.png");
    image::RgbaImage::from_pixel(46, 30, image::Rgba([230, 47, 16, 255]))
        .save(&photo)
        .unwrap();
    for restored in [false, true] {
        if restored {
            fs::remove_file(&photo).unwrap();
        }
        let root = dir.0.clone();
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| {
                cx.new(|cx| {
                    let mut view = VisualView::media(
                        Node::File {
                            path: "first.png".into(),
                            poster: None,
                            line: 1,
                        },
                        cx,
                    );
                    view.set_root(root.to_str(), cx);
                    view.set_archive(
                        Some(
                            monocode_core::visual::preview::Archive::new(
                                root.join("db.threads/chat"),
                            )
                            .row(9),
                        ),
                        cx,
                    );
                    view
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
            .update(visual, |view, w, _| {
                let slot = &view.previews["root"];
                let file = slot.result.as_ref().unwrap().as_ref().unwrap();
                assert_eq!(
                    file.storage,
                    if restored {
                        Storage::Restored
                    } else {
                        Storage::Saved
                    }
                );
                let Content::Picture(image) = &file.content else {
                    panic!("missing visual");
                };
                assert!(w.has_image_atlas_entry(image));
                assert_eq!(view.draw_status(), verification::Status::Drawn);
                assert_eq!(&image.as_bytes(0).unwrap()[..4], &[16, 47, 230, 255]);
                w.remove_window();
            })
            .unwrap();
    }
}

#[gpui::test]
fn animated_file_only_plays_after_intent_and_stops_on_pause(cx: &mut gpui::TestAppContext) {
    let dir = Example::new();
    write_motion(&dir.0.join("demo.gif"));
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| {
                let mut view = VisualView::media(
                    Node::File {
                        path: "demo.gif".into(),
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
    let playing = |v: &mut gpui::VisualTestContext| {
        window
            .update(v, |view, _, _| {
                let slot = &view.previews["root"];
                let Content::Picture(poster) = slot.content().unwrap() else {
                    panic!("poster")
                };
                slot.motion.raster(poster).2
            })
            .unwrap()
    };
    assert!(!playing(visual));
    for expected in [true, false, true, false] {
        let bounds = visual.debug_bounds("preview-motion-root").unwrap();
        visual.simulate_click(bounds.center(), Default::default());
        visual.run_until_parked();
        assert_eq!(playing(visual), expected);
    }
    let next = visual.debug_bounds("preview-next-root").unwrap();
    visual.simulate_click(next.center(), Default::default());
    visual.run_until_parked();
    window
        .update(visual, |view, _, _| {
            let slot = &view.previews["root"];
            assert!(!slot.motion.loading());
            assert_eq!(slot.motion.position(), Some((1, 2)));
            let selection = slot.markable(view.tree.as_ref().unwrap()).unwrap();
            assert_eq!(selection.frame, 1);
            assert_eq!(
                selection.image().unwrap().as_bytes(0),
                selection.raster.as_bytes(1)
            );
            assert!(slot.still(view.tree.as_ref().unwrap()).is_none());
        })
        .unwrap();
    assert!(!playing(visual));
}

#[test]
fn sampled_motion_honours_real_timing_validates_motion_and_preserves_colours() {
    use std::time::Duration;
    let a = image::RgbaImage::from_pixel(2, 3, image::Rgba([12, 45, 90, 255]));
    let b = image::RgbaImage::from_pixel(2, 3, image::Rgba([49, 81, 1, 255]));
    let times = vec![Duration::from_millis(130), Duration::from_millis(75)];
    let clip = animation::sampled(vec![a.clone(), b.clone()], times.clone()).unwrap();
    assert_eq!(clip.frame(Duration::from_millis(129)), 0);
    assert_eq!(clip.frame(Duration::from_millis(130)), 1);
    assert!(clip.finished(Duration::from_millis(205)));
    assert_eq!(clip.start(1), times[0]);
    assert_eq!(&clip.image.as_bytes(1).unwrap()[..4], &[1, 81, 49, 255]);
    assert!(animation::sampled(vec![a.clone(), a.clone()], times.clone()).is_err());
    assert!(animation::sampled(vec![a.clone(), b.clone()], vec![]).is_err());
    assert!(animation::sampled(vec![a.clone(), b.clone()], vec![Duration::ZERO; 2]).is_err());
    assert!(animation::sampled(vec![a.clone(), b], vec![Duration::MAX; 2]).is_err());
    assert!(animation::sampled(vec![a, image::RgbaImage::new(3, 2)], times).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn only_bounded_blender_sources_offer_sampling() {
    use std::path::Path;
    for name in ["scene.blend", "SCENE.BLEND1", "s.blend2"] {
        assert!(load::blender_source(Path::new(name), 1));
        assert!(!load::blender_source(Path::new(name), 0));
        assert!(!load::blender_source(Path::new(name), 32 * 1024 * 1024 + 1));
    }
    assert!(!load::blender_source(Path::new("page.html"), 2));
}
