//! Only the displayed, decoded frame crosses into the encoder. No source
//! file is reopened and neither file paths nor image metadata enter the PNG.
use super::marks::{BLUE, LIMIT, Mark, badge};
use super::*;
use gpui::{DevicePixels, SvgRenderer, SvgSize};
use image::{ImageBuffer, Pixel, Rgba, RgbaImage, imageops};
use std::fmt::Write;

const MAX_SIDE: u32 = 1600;

pub(super) fn label(alt: &str, source: &Source) -> String {
    fn basename(s: &str) -> Option<String> {
        if s.len() > 4096 {
            return None;
        }
        let s = s.trim();
        if s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
            return None;
        }
        let name = s
            .split(['\n', '\r', '?', '#', '·', '\u{2028}', '\u{2029}'])
            .next()?
            .rsplit(['/', '\\'])
            .next()?
            .trim();
        // The composer interprets mentions even in the middle of a line.
        let name: String = name
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')'))
            .take(48)
            .collect();
        name.chars()
            .any(char::is_alphanumeric)
            .then(|| name.trim().to_owned())
    }
    basename(alt)
        .or_else(|| match source {
            Source::Path(path) | Source::Stored { path, .. } | Source::Original { path, .. } => {
                basename(path.file_name()?.to_str()?)
            }
            _ => None,
        })
        .unwrap_or_default()
}

pub(super) fn feedback(
    image: &RenderImage,
    marks: &[Mark],
    name: &str,
    notes: &[SharedString],
    renderer: &SvgRenderer,
) -> Option<Feedback> {
    if marks.is_empty() || marks.len() > LIMIT {
        return None;
    }
    let mut note = String::from("İşaretli görsel");
    if !name.is_empty() {
        write!(note, " · {name}").ok()?;
    }
    note.push('\n');
    for (index, mark) in marks.iter().enumerate() {
        let instruction = notes
            .get(index)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| mark.location());
        writeln!(note, "{}. {instruction}", index + 1).ok()?;
    }
    note.push('\n');

    let (mut pixels, bounds) = raster(image)?;
    let (width, height) = pixels.dimensions();
    let svg = overlay(width, height, bounds, marks);
    let parsed = renderer.parse_svg_without_images(svg.as_bytes()).ok()?;
    let overlay = renderer
        .render_parsed(
            &parsed,
            SvgSize::ExactSize(size(
                DevicePixels(width as i32),
                DevicePixels(height as i32),
            )),
        )
        .ok()?;
    // Both GPUI buffers are straight-alpha BGRA. Blend in that order, then
    // swap red and blue exactly once on our private, bounded copy.
    let overlay = overlay.as_bytes(0)?;
    if overlay.len() != pixels.len() {
        return None;
    }
    for (pixel, ink) in pixels.pixels_mut().zip(overlay.as_chunks::<4>().0) {
        if ink[3] != 0 {
            pixel.blend(Rgba::from_slice(ink));
        }
        pixel.0.swap(0, 2);
    }
    let png = monocode_core::project_appearance::png_bytes(pixels).ok()?;
    (png.len() as u64 <= monocode_core::composer::MAX_EMBED_BYTES).then_some(Feedback { png, note })
}

fn raster(image: &RenderImage) -> Option<(RgbaImage, Bounds<Pixels>)> {
    let natural = image.size(0);
    let w = u32::try_from(natural.width.0).ok()?;
    let h = u32::try_from(natural.height.0).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let data = image.as_bytes(0)?;
    if data.len() as u64 != u64::from(w) * u64::from(h) * 4 {
        return None;
    }
    let src = ImageBuffer::<Rgba<u8>, _>::from_raw(w, h, data)?;
    let longest = w.max(h);
    let target = longest.clamp(480, MAX_SIDE);
    let scaled = |side: u32| ((side as f64 * target as f64 / longest as f64).round() as u32).max(1);
    let (width, height) = (scaled(w), scaled(h));
    // thumbnail reads the borrowed source directly without a full-size
    // intermediate buffer. Enlarge tiny icons before drawing the numbers.
    let mut out = if longest > target {
        imageops::thumbnail(&src, width, height)
    } else if longest < target {
        imageops::resize(&src, width, height, imageops::FilterType::Nearest)
    } else {
        RgbaImage::from_raw(w, h, data.to_vec())?
    };
    // Give extreme aspect ratios just enough transparent margin for a badge.
    let (cw, ch) = (width.max(72), height.max(72));
    let (x, y) = ((cw - width) / 2, (ch - height) / 2);
    if (cw, ch) != (width, height) {
        let mut canvas = RgbaImage::new(cw, ch);
        imageops::replace(&mut canvas, &out, i64::from(x), i64::from(y));
        out = canvas;
    }
    Some((
        out,
        Bounds::new(
            point(px(x as f32), px(y as f32)),
            size(px(width as f32), px(height as f32)),
        ),
    ))
}

// Outlined numerals avoid font discovery and missing glyphs on headless hosts.
const DIGITS: [&str; LIMIT] = [
    "M-3-3L0-5V5M-3 5H3",
    "M-3.3-2C-3.3-6 3.2-6 3.2-2Q3.2 0 1 1.5L-3.3 5H3.4",
    "M-3-3C-2-6 3-5.6 3-2.6Q3 0 0 0C5-.3 4.3 5.3 0 5Q-2 5-3.3 3",
    "M2 5V-5H1L-3.7 2H3.8",
    "M3-5H-2.6L-3-.4C4-3 5 5 0 5Q-2.2 5-3.2 3.5",
    "M2.6-4C-1-7-4-3-3.4 2C-3 6.2 3.3 6 3.3 1.8C3.3-2-2-2.5-3.3 1.5",
    "M-3.5-5H3.4L-1.4 5",
    "M0 0C-4.6 0-3.7-5 0-5S4.6 0 0 0C-4.8 0-4.7 5 0 5S4.8 0 0 0",
    "M-2.6 4C1 7 4 3 3.4-2C3-6.2-3.3-6-3.3-1.8C-3.3 2 2 2.5 3.3-1.5",
];

fn overlay(width: u32, height: u32, image: Bounds<Pixels>, marks: &[Mark]) -> String {
    let scale = (width.max(height) as f32 / 800.).max(1.);
    let visible = Bounds::new(Point::default(), size(px(width as f32), px(height as f32)));
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" fill="none">"#
    );
    let color = format!("#{BLUE:06x}");
    let mut badges = Vec::new();
    let mut numbers = String::new();
    for (mark, digit) in marks.iter().zip(DIGITS) {
        let area = mark.bounds(image);
        let anchor = area.origin;
        let center = badge(anchor, visible, scale, &badges);
        badges.push(center);
        let (x, y) = (anchor.x.as_f32(), anchor.y.as_f32());
        let (cx, cy) = (center.x.as_f32(), center.y.as_f32());
        for (stroke, weight) in [("white", 4.), (color.as_str(), 2.)] {
            let line = weight * scale;
            if !area.is_empty() {
                let (w, h) = (area.size.width.as_f32(), area.size.height.as_f32());
                write!(svg, r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" stroke="{stroke}" stroke-width="{line}"/>"#).unwrap();
            }
            write!(
                svg,
                r#"<path d="M{x} {y}L{cx} {cy}" stroke="{stroke}" stroke-width="{line}"/>"#
            )
            .unwrap();
        }
        write!(
            svg,
            r#"<circle cx="{x}" cy="{y}" r="{}" fill="{color}" stroke="white" stroke-width="{}"/>"#,
            4. * scale,
            2. * scale
        )
        .unwrap();
        write!(numbers, r#"<g transform="translate({cx} {cy}) scale({scale})" stroke="white">
            <circle r="12" fill="{color}" stroke-width="2"/>
            <path d="{digit}" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/></g>"#).unwrap();
    }
    svg.push_str(&numbers);
    svg.push_str("</svg>");
    svg
}
