//! Snapshot a canvas for pinning. Only generated primitives and escaped text
//! reach the SVG renderer. No document, path or image is supplied by the script.
use super::{Shape, TextSize, color, surface, text_pixels};
use gpui::{DevicePixels, FontWeight, Hsla, RenderImage, SvgRenderer, SvgSize, size};
use std::{fmt::Write, sync::Arc};

const MAX_SIDE: f32 = 1600.;
const MAX_COORDINATE: f32 = 10_000.;

// The private macOS ".SF NS" face can resolve without usable SVG outlines.
const FONT_FAMILIES: &str =
    "'SF Pro Text', 'Helvetica Neue', 'Segoe UI', 'DejaVu Sans', 'Liberation Sans', sans-serif";

pub(super) struct Prepared {
    width: f32,
    height: f32,
    background: Hsla,
    shapes: Vec<(Shape, Hsla)>,
}

/// Theme tokens are thread-local. Capture them on the UI thread at the time
/// of the gesture, then move the bounded snapshot to the background executor.
pub(super) fn prepare(width: f32, height: f32, shapes: &[Shape]) -> Option<Prepared> {
    if !(1.0..=MAX_COORDINATE).contains(&width)
        || !(1.0..=MAX_COORDINATE).contains(&height)
        || !(1..=512).contains(&shapes.len())
    {
        return None;
    }
    // Enforce the visual model's variable-length budgets before cloning.
    let mut vertices = 32_768usize;
    let mut bytes = 128 * 1024usize;
    let mut resolved = Vec::with_capacity(shapes.len());
    for shape in shapes {
        let token = match shape {
            Shape::Rect { color, .. } | Shape::Circle { color, .. } | Shape::Line { color, .. } => {
                color
            }
            Shape::Polyline { points, color, .. } => {
                if !(2..=1024).contains(&points.len()) {
                    return None;
                }
                vertices = vertices.checked_sub(points.len())?;
                color
            }
            Shape::Label { text, color, .. } => {
                if text.len() > 1024 {
                    return None;
                }
                bytes = bytes.checked_sub(text.len())?;
                color
            }
        };
        resolved.push((shape.clone(), color(token)));
    }
    Some(Prepared {
        width,
        height,
        background: surface(),
        shapes: resolved,
    })
}

#[cfg(test)]
pub(super) fn raster(
    width: f32,
    height: f32,
    shapes: &[Shape],
    renderer: &SvgRenderer,
) -> Option<Arc<RenderImage>> {
    prepare(width, height, shapes)?.raster(renderer)
}

impl Prepared {
    pub(super) fn raster(self, renderer: &SvgRenderer) -> Option<Arc<RenderImage>> {
        let Self {
            width,
            height,
            background,
            shapes,
        } = self;
        let scale = (MAX_SIDE / width.max(height)).min(1.);
        let pixels = |v: f32| DevicePixels((v * scale).round().clamp(1., MAX_SIDE) as i32);
        let target = SvgSize::ExactSize(size(pixels(width), pixels(height)));
        // Keep the original coordinate system for every primitive, including
        // label baselines. GPUI scales the whole frame once at rasterization.
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"
                fill="none" xml:space="preserve" font-family="{FONT_FAMILIES}">
                <rect width="{width}" height="{height}" {}/>"#,
            paint("fill", background),
        );
        for (shape, ink) in shapes {
            draw(&mut svg, &shape, ink)?;
        }
        svg.push_str("</svg>");
        let parsed = renderer.parse_svg_without_images(svg.as_bytes()).ok()?;
        renderer.render_parsed(&parsed, target).ok()
    }
}

fn paint(property: &str, ink: Hsla) -> String {
    let gpui::Rgba { r, g, b, a } = ink.to_rgb();
    let [r, g, b] = [r, g, b].map(|c| (c * 255.).round() as u8);
    format!(r#"{property}="rgb({r},{g},{b})" {property}-opacity="{a}""#)
}

fn check_point(x: f32, y: f32) -> Option<()> {
    (x.abs() <= MAX_COORDINATE && y.abs() <= MAX_COORDINATE).then_some(())
}

fn draw(svg: &mut String, shape: &Shape, ink: Hsla) -> Option<()> {
    match shape {
        Shape::Rect {
            x,
            y,
            width,
            height,
            radius,
            ..
        } => {
            check_point(*x, *y)?;
            let r = radius.unwrap_or_default();
            if !(0.0..=MAX_COORDINATE).contains(width)
                || !(0.0..=MAX_COORDINATE).contains(height)
                || !(0.0..=width.min(*height) / 2.).contains(&r)
            {
                return None;
            }
            write!(
                svg,
                r#"<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="{r}" {}/>"#,
                paint("fill", ink)
            )
            .ok()?;
        }
        Shape::Circle { x, y, radius, .. } => {
            check_point(*x, *y)?;
            if !(0.0..=MAX_COORDINATE).contains(radius) {
                return None;
            }
            // Match drawing()'s 48-sided path, including its edge on large disks.
            write!(svg, r#"<polygon {} points=""#, paint("fill", ink)).ok()?;
            for i in 0..48 {
                let a = i as f32 * std::f32::consts::TAU / 48.;
                write!(svg, "{},{} ", x + radius * a.cos(), y + radius * a.sin()).ok()?;
            }
            svg.push_str("\"/>");
        }
        Shape::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            ..
        } => {
            stroke(svg, &[[*x1, *y1], [*x2, *y2]], *width, ink)?;
        }
        Shape::Polyline { points, width, .. } => stroke(svg, points, *width, ink)?,
        Shape::Label {
            x, y, text, size, ..
        } => {
            check_point(*x, *y)?;
            let px = size.map_or(12., text_pixels);
            let weight = if matches!(
                size,
                Some(TextSize::Subtitle | TextSize::Title | TextSize::Hero)
            ) {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            };
            write!(
                svg,
                r#"<text x="{x}" y="{y}" font-size="{px}" font-weight="{}" {}>"#,
                weight.0,
                paint("fill", ink)
            )
            .ok()?;
            for ch in text.chars() {
                match ch {
                    '&' => svg.push_str("&amp;"),
                    '<' => svg.push_str("&lt;"),
                    '>' => svg.push_str("&gt;"),
                    '"' => svg.push_str("&quot;"),
                    '\'' => svg.push_str("&apos;"),
                    '\t' | '\n' | '\r' => svg.push(' '),
                    '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => svg.push('\u{fffd}'),
                    _ => svg.push(ch),
                }
            }
            svg.push_str("</text>");
        }
    }
    Some(())
}

fn stroke(svg: &mut String, points: &[[f32; 2]], width: f32, ink: Hsla) -> Option<()> {
    if !(0.1..=12.).contains(&width) {
        return None;
    }
    write!(
        svg,
        r#"<polyline {} stroke-width="{width}" points=""#,
        paint("stroke", ink)
    )
    .ok()?;
    for &[x, y] in points {
        check_point(x, y)?;
        write!(svg, "{x},{y} ").ok()?;
    }
    svg.push_str("\"/>");
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use monocode_core::visual::ThemeColor;

    fn pixels(image: &RenderImage) -> &[[u8; 4]] {
        image.as_bytes(0).unwrap().as_chunks::<4>().0
    }

    fn pixel(image: &RenderImage, x: usize, y: usize) -> [u8; 4] {
        pixels(image)[y * image.size(0).width.0 as usize + x]
    }

    fn label(y: f32, text: &str, size: Option<TextSize>) -> Shape {
        Shape::Label {
            x: 12.,
            y,
            text: text.into(),
            color: ThemeColor::Ink,
            size,
        }
    }

    #[test]
    fn worker_keeps_ui_surface_rounded_corners_and_translucent_layers() {
        let plan = std::thread::spawn(|| {
            let preferences = crate::settings::Preferences {
                theme: "light".into(),
                accent_color: Some("#123456".into()),
                ..Default::default()
            };
            crate::theme::configure(&preferences, false);
            prepare(
                240.,
                120.,
                &[
                    Shape::Rect {
                        x: 20.,
                        y: 10.,
                        width: 80.,
                        height: 60.,
                        radius: Some(16.),
                        color: ThemeColor::Accent,
                    },
                    Shape::Circle {
                        x: 60.,
                        y: 40.,
                        radius: 10.,
                        color: ThemeColor::Faint,
                    },
                ],
            )
            .unwrap()
        })
        .join()
        .unwrap();
        let image = plan.raster(&SvgRenderer::new(Arc::new(()))).unwrap();
        assert_eq!(image.size(0), size(DevicePixels(240), DevicePixels(120)));
        assert_eq!(pixel(&image, 20, 10), [255; 4]);
        // RenderImage stores BGRA. A 20% layer of light-theme ink (#2e2e2e)
        // blends with the rectangle, not directly with the white surface.
        assert_eq!(pixel(&image, 40, 30), [0x56, 0x34, 0x12, 255]);
        let center = pixel(&image, 60, 40);
        assert!(
            center
                .iter()
                .zip([78, 51, 24, 255])
                .all(|(&a, b)| a.abs_diff(b) <= 1)
        );
        assert!(pixels(&image).iter().all(|p| p[3] == 255));
    }

    #[test]
    fn bounded_frame_preserves_pin_coordinates_stroke_width_and_open_paths() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let image = raster(
            3200.,
            2000.,
            &[
                Shape::Line {
                    x1: 800.,
                    y1: 1000.,
                    x2: 2400.,
                    y2: 1000.,
                    width: 8.,
                    color: ThemeColor::Ink,
                },
                Shape::Polyline {
                    points: vec![[200., 200.], [600., 200.], [600., 600.]],
                    width: 12.,
                    color: ThemeColor::Ink,
                },
            ],
            &renderer,
        )
        .unwrap();
        assert_eq!(image.size(0), size(DevicePixels(1600), DevicePixels(1000)));
        let bg = pixel(&image, 0, 0);
        let ink = pixel(&image, 800, 500);
        assert_ne!(bg, ink);
        assert_eq!(pixel(&image, 400, 501), ink);
        assert_eq!(pixel(&image, 399, 500), bg);
        assert_eq!(pixel(&image, 800, 502), bg);
        assert_eq!(pixel(&image, 200, 100), ink);
        assert_eq!(pixel(&image, 300, 200), ink);
        assert_eq!(pixel(&image, 250, 150), bg);
    }

    #[test]
    fn portrait_frame_caps_height_and_keeps_fractional_coordinates() {
        let image = raster(
            1200.5,
            3200.75,
            &[Shape::Circle {
                x: 300.125,
                y: 2400.5625,
                radius: 20.,
                color: ThemeColor::Ink,
            }],
            &SvgRenderer::new(Arc::new(())),
        )
        .unwrap();
        assert_eq!(image.size(0), size(DevicePixels(600), DevicePixels(1600)));
        let bg = pixel(&image, 0, 0);
        assert_ne!(pixel(&image, 150, 1200), bg);
        assert_eq!(pixel(&image, 150, 1189), bg);
        assert_eq!(pixel(&image, 599, 1599), bg);
    }

    #[test]
    fn turkish_text_has_ink_above_its_baseline_at_both_sizes() {
        let image = raster(
            240.,
            120.,
            &[
                label(30., "İĞÜÖ", None),
                label(96., "İĞÜÖ", Some(TextSize::Hero)),
            ],
            &SvgRenderer::new(Arc::new(())),
        )
        .unwrap();
        let bg = pixel(&image, 0, 0);
        let ink = |start: usize, end: usize| {
            pixels(&image)[start * 240..end * 240]
                .iter()
                .filter(|&&p| p != bg)
                .count()
        };
        assert!(ink(26, 30) > 0 && ink(92, 96) > 0);
        assert!(ink(48, 96) > 3 * ink(0, 30));
        assert_eq!(ink(34, 48) + ink(100, 120), 0);
    }

    #[test]
    fn markup_and_invalid_xml_characters_stay_in_a_single_literal_label() {
        let renderer = SvgRenderer::new(Arc::new(()));
        for text in [
            r#"</text><rect width="240" height="120" fill="red"/><text>"#,
            "İşaret & 'ş' < > \" ]]> \0\u{1}\u{b}\u{fffe}\u{ffff}",
        ] {
            let image = raster(240., 120., &[label(30., text, None)], &renderer).unwrap();
            let bg = pixel(&image, 0, 0);
            let (top, bottom) = pixels(&image).split_at(240 * 48);
            assert!(top.iter().any(|&p| p != bg));
            assert!(bottom.iter().all(|&p| p == bg));
        }
    }

    #[test]
    fn invalid_geometry_and_excess_input_are_rejected() {
        let line = |n| Shape::Polyline {
            points: vec![[1., 2.]; n],
            width: 1.,
            color: ThemeColor::Ink,
        };
        let lines = vec![line(1024); 33];
        let labels = vec![label(30., &"ş".repeat(512), None); 129];
        for side in [0., -1., f32::NAN, f32::INFINITY] {
            assert!(prepare(side, 120., &lines[..1]).is_none());
            assert!(prepare(240., side, &labels[..1]).is_none());
        }
        assert!(prepare(240., 120., &vec![label(30., "x", None); 513]).is_none());
        assert!(prepare(240., 120., &[line(1)]).is_none());
        assert!(prepare(240., 120., &[line(1025)]).is_none());
        assert!(prepare(240., 120., &[label(30., &"ş".repeat(513), None)]).is_none());
        assert!(prepare(240., 120., &lines[..32]).is_some());
        assert!(prepare(240., 120., &lines).is_none());
        assert!(prepare(240., 120., &labels[..128]).is_some());
        assert!(prepare(240., 120., &labels).is_none());
        let renderer = SvgRenderer::new(Arc::new(()));
        assert!(raster(240., 120., &[label(f32::NAN, "x", None)], &renderer).is_none());
    }
}
