//! A centroid sort cannot resolve two intersecting triangles. For opaque
//! surfaces, interpolate reciprocal camera depth at each covered pixel.
//! Reuse the result until the camera, scene, palette or viewport changes.
use super::{color, scene::Projection};
use gpui::RenderImage;
use std::sync::Arc;

fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

impl Projection {
    pub(super) fn raster(&self, [w, h]: [f32; 2], scale: f32) -> Option<Arc<RenderImage>> {
        // Line drawings and translucent layers keep the vector path. Bound both
        // allocations and overdraw even when hundreds of faces fill the screen.
        if self.faces.is_empty() || !self.strokes.is_empty() || w < 1. || h < 1. {
            return None;
        }
        let factor = scale.min((1_048_576. / (w * h)).sqrt()).min(2.);
        let width = (w * factor).round() as usize;
        let height = (h * factor).round() as usize;
        if width == 0 || height == 0 {
            return None;
        }
        let mut remaining = 6_000_000usize;
        let mut pixels = vec![0u8; width * height * 4];
        let mut depth = vec![0f32; width * height];
        for face in &self.faces {
            let mut shade = color(&face.color);
            if shade.a < 0.5 {
                return None;
            }
            shade.l = (shade.l * (0.26 + 0.74 * face.light)).clamp(0., 1.);
            let rgb = shade.to_rgb();
            let bytes = [rgb.b, rgb.g, rgb.r, 1.].map(|v| (v * 255.).round() as u8);
            // Clipping at the near plane may turn a triangle into a quad.
            for i in 1..face.points.len() - 1 {
                let [a, b, c] =
                    [0, i, i + 1].map(|j| [face.points[j][0] * factor, face.points[j][1] * factor]);
                let area = edge(a, b, c);
                if !area.is_finite() || area.abs() < 1e-6 {
                    continue;
                }
                let x0 = (a[0].min(b[0]).min(c[0]).floor() as usize).min(width);
                let x1 = (a[0].max(b[0]).max(c[0]).ceil() as usize).min(width);
                let y0 = (a[1].min(b[1]).min(c[1]).floor() as usize).min(height);
                let y1 = (a[1].max(b[1]).max(c[1]).ceil() as usize).min(height);
                remaining = remaining.checked_sub((x1 - x0) * (y1 - y0))?;
                let inv = area.recip();
                for y in y0..y1 {
                    for x in x0..x1 {
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let u = edge(b, c, p) * inv;
                        let v = edge(c, a, p) * inv;
                        let t = 1. - u - v;
                        if u.min(v).min(t) < -1e-6 {
                            continue;
                        }
                        let z = u * face.inv_z[0] + v * face.inv_z[i] + t * face.inv_z[i + 1];
                        let k = y * width + x;
                        if z > depth[k] {
                            depth[k] = z;
                            pixels[4 * k..4 * k + 4].copy_from_slice(&bytes);
                        }
                    }
                }
            }
        }
        let img = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
    }
}
