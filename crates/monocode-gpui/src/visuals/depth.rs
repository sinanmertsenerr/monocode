//! A centroid sort cannot resolve two intersecting triangles. For opaque
//! surfaces, interpolate reciprocal camera depth at each covered pixel.
//! Reuse the result until the camera, scene, palette or viewport changes.
use super::{
    color,
    scene::{Face, Projection, dot},
};
use gpui::RenderImage;
use std::sync::Arc;

#[cfg(test)]
mod tests;

fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

const MAX_PIXELS: usize = 1_048_576;
const MAX_OVERDRAW: usize = 6_000_000;
const TILE: usize = 16;

impl Projection {
    pub(super) fn raster(&self, [w, h]: [f32; 2], scale: f32) -> Option<Arc<RenderImage>> {
        // Line drawings and translucent layers keep the vector path. Bound both
        // allocations and overdraw even when hundreds of faces fill the screen.
        if self.faces.is_empty() || !self.strokes.is_empty() || w < 1. || h < 1. {
            return None;
        }
        // Work in approximately linear RGB. Resolve theme/custom colors once
        // per model, including the existing muted and faint token behavior.
        let mut pigments = Vec::with_capacity(self.models.len());
        for model in &self.models {
            let shade = color(&model.color);
            if shade.a < 0.5 {
                return None;
            }
            let rgb = shade.to_rgb();
            pigments.push([rgb.b, rgb.g, rgb.r].map(|v| v * v));
        }
        let mut buffer = DepthBuffer::new(w, h, scale, self.studio.focal)?;
        // The output allocation holds visibility until the last pass. A
        // pixel is shaded only once, no matter how many triangles cover it.
        let mut pixels = vec![[0; 4]; buffer.depth.len()];
        buffer.draw(self, &mut pixels)?;
        buffer.shade(self, &pigments, &mut pixels);
        let img = image::RgbaImage::from_raw(
            buffer.width as u32,
            buffer.height as u32,
            pixels.into_flattened(),
        )?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
    }
}

struct DepthBuffer {
    depth: Vec<f32>,
    width: usize,
    height: usize,
    factor: f32,
    focal: f32,
    center: [f32; 2],
    radius: usize,
    range: f32,
}

impl DepthBuffer {
    fn new(w: f32, h: f32, scale: f32, focal: f32) -> Option<Self> {
        let factor = scale.min((MAX_PIXELS as f32 / (w * h)).sqrt()).min(2.);
        let mut width = (w * factor).round() as usize;
        let mut height = (h * factor).round() as usize;
        if width.checked_mul(height)? > MAX_PIXELS {
            width = (w * factor).floor() as usize;
            height = (h * factor).floor() as usize;
        }
        let count = width.checked_mul(height)?;
        if count == 0 || count > MAX_PIXELS {
            return None;
        }
        Some(Self {
            depth: vec![0.; count],
            width,
            height,
            factor,
            focal: focal * factor,
            center: [(w * factor - 1.) * 0.5, (h * factor - 1.) * 0.5],
            radius: (height / 96).clamp(1, 6),
            range: (height as f32 * 0.12).max(4.).recip(),
        })
    }

    fn draw(&mut self, projection: &Projection, pixels: &mut [[u8; 4]]) -> Option<()> {
        let (width, height, factor) = (self.width, self.height, self.factor);
        let depth = &mut self.depth;
        let mut remaining = MAX_OVERDRAW;
        // One-based face and layer IDs both fit in 16 bits under the 24k
        // triangle budget. Zero identifies the untouched background.
        for (id, face) in projection.faces.iter().enumerate() {
            let layer = if projection.models[face.model].is_convex() {
                face.model
            } else {
                projection.models.len() + id
            };
            let tag = (((layer as u32 + 1) << 16) | (id as u32 + 1)).to_ne_bytes();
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
                            pixels[k] = tag;
                        }
                    }
                }
            }
        }
        Some(())
    }

    fn shade(&self, projection: &Projection, pigments: &[[f32; 3]], pixels: &mut [[u8; 4]]) {
        let (width, focal, center) = (self.width, self.focal, self.center);
        let depth = &self.depth;
        // A single convex primitive cannot cast a contact shadow on itself.
        let contacts = !matches!(&projection.models[..], [model] if model.is_convex());
        let stride = width.div_ceil(TILE) + 2;
        let mask = self.boundaries(pixels, stride);
        let span = (self.height / 50).clamp(3, 10);
        for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
            let ry = (center[1] - y as f32) / focal;
            let mut x = 0;
            while x < width {
                let key = row[x];
                if key == [0; 4] {
                    x += 1;
                    continue;
                }
                // Interpolate only slowly changing light within a single face;
                // edges, steep gradients and occlusion retain pixel precision.
                let id = u32::from_ne_bytes(key) & 0xffff;
                let face = &projection.faces[id as usize - 1];
                let model = &projection.models[face.model];
                let pigment = pigments[face.model];
                let end = row[x..]
                    .iter()
                    .take(span)
                    .take_while(|&&id| id == key)
                    .count()
                    - 1;
                let k = y * width + x;
                let sample = |i: usize| {
                    let rx = ((x + i) as f32 - center[0]) / focal;
                    let d = depth[k + i].recip();
                    let point = [rx * d, ry * d, -d];
                    let normal = model.normal(point, face.normal);
                    let (matte, sheen) = projection.studio.light(point, normal);
                    (normal, pigment.map(|v| (v * matte + sheen).sqrt() * 255.))
                };
                let (a, start) = sample(0);
                let step: Option<[f32; 3]> =
                    if end >= 3 && (depth[k] - depth[k + end]).abs() < 0.04 * depth[k] {
                        let (b, finish) = sample(end);
                        (dot(a, b) > 0.9986)
                            .then(|| std::array::from_fn(|j| (finish[j] - start[j]) / end as f32))
                    } else {
                        None
                    };
                let j = (y / TILE + 1) * stride + 1;
                let detail = mask[j + x / TILE] || mask[j + (x + end) / TILE];
                for i in 0..=end {
                    let rgb = if let Some(step) = step {
                        std::array::from_fn(|j| start[j] + step[j] * i as f32)
                    } else if i == 0 {
                        start
                    } else {
                        sample(i).1
                    };
                    let shade = if detail && contacts {
                        let rx = ((x + i) as f32 - center[0]) / focal;
                        let [nx, ny, nz] = face.normal;
                        self.visibility(x + i, y, [nx, -ny, nz - rx * nx - ry * ny])
                    } else {
                        1.
                    };
                    let [b, g, r] = rgb.map(|v| (v * shade + 0.5) as u8);
                    let alpha = if detail {
                        self.coverage(x + i, y, face)
                    } else {
                        255
                    };
                    row[x + i] = [b, g, r, alpha];
                }
                x += end + 1;
            }
        }
    }

    // Interior tiles of a single convex body (or a single mesh triangle)
    // need neither coverage nor contact tests. Include one tile of padding
    // around each layer transition, wider than the maximum contact radius.
    fn boundaries(&self, ids: &[[u8; 4]], stride: usize) -> Vec<bool> {
        let mut mask = vec![false; stride * (self.height.div_ceil(TILE) + 2)];
        let layer = |p: [u8; 4]| u32::from_ne_bytes(p) >> 16;
        for (y, row) in ids.chunks_exact(self.width).enumerate() {
            for (column, run) in row.chunks(TILE).enumerate() {
                let x = column * TILE;
                let k = y * self.width + x;
                let owner = layer(run[0]);
                if x > 0 && layer(ids[k - 1]) != owner
                    || y > 0 && layer(ids[k - self.width]) != owner
                    || run[1..].iter().any(|&p| layer(p) != owner)
                {
                    let first = (y / TILE) * stride + column;
                    for j in [first, first + stride, first + 2 * stride] {
                        mask[j..j + 3].fill(true);
                    }
                }
            }
        }
        mask
    }

    // Soften the inside of a silhouette analytically. Never blur shared
    // edges, write into the background, or supersample the depth buffer.
    fn coverage(&self, x: usize, y: usize, face: &Face) -> u8 {
        let factor = self.factor;
        let w = self.width;
        let k = y * w + x;
        if !(x > 0 && self.depth[k - 1] == 0.
            || y > 0 && self.depth[k - w] == 0.
            || x + 1 < w && self.depth[k + 1] == 0.
            || y + 1 < self.height && self.depth[k + w] == 0.)
        {
            return 255;
        }
        let p = [(x as f32 + 0.5) / factor, (y as f32 + 0.5) / factor];
        let mut a = face.points[face.points.len() - 1];
        let mut fraction = 1f32;
        for &b in &face.points {
            let span = (b[0] - a[0]).abs().max((b[1] - a[1]).abs());
            if span > 0. {
                fraction = fraction.min(0.5 + edge(a, b, p).abs() * factor / span);
            }
            a = b;
        }
        (255. * fraction + 0.5) as u8
    }

    // Compare samples to the tangent plane at the visible point. An inclined
    // sheet cannot shadow itself, nor can the transparent background.
    fn visibility(&self, x: usize, y: usize, [nx, ny, facing]: [f32; 3]) -> f32 {
        let w = self.width;
        let k = y * w + x;
        let r = self.radius;
        let far = r * 2 + 1;
        if x < far || y < far || x + far >= w || y + far >= self.height {
            return 1.;
        }
        let z = self.depth[k];
        let scale = self.focal / z;
        let obscured = |i: usize, slope: f32, distance: f32| {
            let delta = (self.depth[i] - z) * scale;
            let rise = slope + delta * facing - 0.25;
            if rise <= 0. || self.depth[i] == 0. {
                return 0.;
            }
            let fade = (1. - (delta * self.range).powi(2)).max(0.);
            (rise / distance).min(1.) * fade * fade
        };
        let pair = |step: usize, slope: f32, distance: f32| {
            obscured(k + step, slope, distance) + obscured(k - step, -slope, distance)
        };
        let near = pair(1, nx, 1.) + pair(w, ny, 1.);
        let diagonal =
            |step, slope| pair(step, slope * r as f32, r as f32 * std::f32::consts::SQRT_2);
        let mid = diagonal(r * (w + 1), ny + nx) + diagonal(r * (w - 1), ny - nx);
        let outer =
            pair(far, nx * far as f32, far as f32) + pair(far * w, ny * far as f32, far as f32);
        1. - 0.07 * near - 0.044 * mid - 0.032 * outer
    }
}
