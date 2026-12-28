use super::*;
use std::fs;

struct Example(std::path::PathBuf);
impl Drop for Example {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Example {
    fn new() -> Self {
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
    assert!(matches!(
        dir.load(dir.request("flow.mmd")).unwrap().content,
        Content::Picture(_)
    ));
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
