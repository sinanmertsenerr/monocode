//! Consume only bounded triangle records, never paths, images or executable data.
//! Coordinates are homogeneous clip space. Near-plane clipping happens before
//! division, so a floor extending behind the camera can still cover the view.
use super::{Clip, Detail, Job};
use image::{Rgba, RgbaImage};
use std::{io::Read, time::Duration};

const INVALID: &str = "Blender önizleme verisi okunamadı.";
pub(super) const LARGE: &str = "Sahne güvenli önizleme sınırlarını aşıyor.";
pub(super) const STILL: &str = "Örneklenen karelerde görünür hareket yok.";
const MAX_PIXELS: usize = (24 << 20) / 4;
const SIDE: f64 = 720.;
const ASPECT_LIMIT: f64 = 64.;
const BACKGROUND: Rgba<u8> = Rgba([25, 30, 42, 255]);
type Point = [f32; 4];

fn read<const N: usize>(input: &mut impl Read) -> Result<[u8; N], &'static str> {
    let mut buf = [0; N];
    input.read_exact(&mut buf).map_err(|_| INVALID)?;
    Ok(buf)
}

fn float(bytes: &[u8], i: usize) -> Result<f32, &'static str> {
    let v = f32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    v.is_finite().then_some(v).ok_or(INVALID)
}

pub(super) fn decode(
    mut input: impl Read,
    job: &Job,
    progress: impl Fn(usize, usize),
) -> Result<Clip, &'static str> {
    if read::<4>(&mut input)? != *b"MCB1" {
        return Err(INVALID);
    }
    let count = u32::from_le_bytes(read(&mut input)?) as usize;
    let nanos = u64::from_le_bytes(read(&mut input)?);
    let aspect = f64::from(f32::from_le_bytes(read(&mut input)?));
    if !(2..=60).contains(&count)
        || nanos < count as u64
        || !(ASPECT_LIMIT.recip()..=ASPECT_LIMIT).contains(&aspect)
    {
        return Err(INVALID);
    }
    progress(0, count);
    job.check()?;
    let mut center = [0.; 3];
    let mut scale = [0.; 3];
    for v in center.iter_mut().chain(&mut scale) {
        *v = float(&read::<4>(&mut input)?, 0)?;
    }
    let h = ((MAX_PIXELS / count) as f64 / aspect)
        .sqrt()
        .min(SIDE)
        .min(SIDE / aspect);
    let (w, h) = ((h * aspect) as u32, h as u32);
    let mut canvas = Canvas::new(2 * w, 2 * h);
    let mut detail = Detail::new(canvas.pixels.dimensions(), count);
    let mut remaining = 1_200_000usize;
    let mut frames = Vec::with_capacity(count);
    let mut times = Vec::with_capacity(count);
    let mut last = 0;
    for i in 1..=count {
        job.check()?;
        let triangles = u32::from_le_bytes(read(&mut input)?) as usize;
        if triangles > 200_000 {
            return Err(LARGE);
        }
        remaining = remaining.checked_sub(triangles).ok_or(LARGE)?;
        canvas.clear();
        for t in 0..triangles {
            if t % 256 == 0 {
                job.check()?;
            }
            let bytes = read::<52>(&mut input)?;
            let mut corners = [[0.; 4]; 3];
            for (j, p) in corners.iter_mut().enumerate() {
                for k in 0..3 {
                    p[k] = (float(&bytes, 16 * j + 4 * k)? - center[k]) * scale[k];
                }
                p[3] = float(&bytes, 16 * j + 12)?;
                if !p.iter().all(|v| v.is_finite()) {
                    return Err(INVALID);
                }
            }
            // Playback has always forced opaque colors. Only cache known-opaque input.
            if bytes[51] != 255 {
                detail = None;
            }
            let color = Rgba([bytes[48], bytes[49], bytes[50], 255]);
            canvas.clip(corners, color, job)?;
        }
        detail = detail.and_then(|cache| cache.with_frame(&canvas.pixels));
        frames.push(image::imageops::thumbnail(&canvas.pixels, w, h));
        // Round cumulative endpoints, not individual delays. The last endpoint
        // is the original inclusive duration even after subsampling.
        let end = (u128::from(nanos) * i as u128 / count as u128) as u64;
        times.push(Duration::from_nanos(end - last));
        last = end;
        progress(i, count);
    }
    job.check()?;
    if input.read(&mut [0]).map_err(|_| INVALID)? != 0 {
        return Err(INVALID);
    }
    if frames.iter().all(|f| f == &frames[0]) {
        return Err(STILL);
    }
    Ok(Clip {
        frames,
        times,
        detail,
    })
}

struct Canvas {
    pixels: RgbaImage,
    depth: Vec<f32>,
    // Subpixel geometry and full-screen overdraw have very different costs.
    work: usize,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            pixels: RgbaImage::new(w, h),
            depth: vec![0.; (w * h) as usize],
            work: 300_000_000,
        }
    }

    fn clear(&mut self) {
        self.depth.fill(f32::INFINITY);
        for pixel in self.pixels.pixels_mut() {
            *pixel = BACKGROUND;
        }
    }

    fn clip(&mut self, tri: [Point; 3], color: Rgba<u8>, job: &Job) -> Result<(), &'static str> {
        let mut poly = [[0.; 4]; 4];
        let mut len = 0;
        let mut a = tri[2];
        for b in tri {
            let da = a[2] + a[3];
            let db = b[2] + b[3];
            if (da >= 0.) != (db >= 0.) {
                let t = da / (da - db);
                poly[len] = std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t);
                len += 1;
            }
            if db >= 0. {
                poly[len] = b;
                len += 1;
            }
            a = b;
        }
        for p in &mut poly[..len] {
            if p[3] <= 0. {
                return Ok(());
            }
            p[0] = (1. + p[0] / p[3]) * 0.5 * self.pixels.width() as f32;
            p[1] = (1. - p[1] / p[3]) * 0.5 * self.pixels.height() as f32;
            p[2] /= p[3];
            if !p.iter().all(|v| v.is_finite()) {
                return Err(INVALID);
            }
        }
        for i in 2..len {
            self.draw([poly[0], poly[i - 1], poly[i]], color, job)?;
        }
        Ok(())
    }

    fn draw(
        &mut self,
        [a, b, c]: [Point; 3],
        color: Rgba<u8>,
        job: &Job,
    ) -> Result<(), &'static str> {
        let det = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
        if det.abs() < 1e-6 || !det.is_finite() {
            return Ok(());
        }
        let (w, h) = self.pixels.dimensions();
        let range = |k: usize, max: u32| {
            let lo = a[k].min(b[k]).min(c[k]).floor() as u32;
            let hi = a[k].max(b[k]).max(c[k]).ceil() as u32;
            lo.min(max)..hi.min(max)
        };
        let xs = range(0, w);
        let ys = range(1, h);
        if xs.is_empty() || ys.is_empty() || a[2].min(b[2]).min(c[2]) > 1. {
            return Ok(());
        }
        // A road edge may have a screen-sized bounding box but cover only
        // a few pixels per row. Charge the scanline setup as well as every
        // visited pixel, including off-screen spans and failed depth tests.
        self.work = self.work.checked_sub(ys.len() * 4).ok_or(LARGE)?;
        let edges = [(a, b), (b, c), (c, a)];
        for y in ys {
            if y % 64 == 0 {
                job.check()?;
            }
            let row = y as f32 + 0.5;
            let dy = row - c[1];
            let mut span = xs.clone();
            if xs.len() > 8 {
                let mut left = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                for (p, q) in edges {
                    if row < p[1].min(q[1]) || row > p[1].max(q[1]) || p[1] == q[1] {
                        continue;
                    }
                    let t = (row - p[1]) / (q[1] - p[1]);
                    let x = (q[0] - p[0]).mul_add(t, p[0]);
                    left = left.min(x);
                    right = right.max(x);
                }
                // Retain edge pixels. Barycentric coverage remains the final
                // authority, including shared edges and reversed winding.
                span.start = span.start.max((left - 1.) as u32);
                span.end = span.end.min((right + 1.5) as u32);
            }
            self.work = self.work.checked_sub(span.len()).ok_or(LARGE)?;
            for x in span {
                let dx = x as f32 + 0.5 - c[0];
                let u = ((b[1] - c[1]) * dx + (c[0] - b[0]) * dy) / det;
                let v = ((c[1] - a[1]) * dx + (a[0] - c[0]) * dy) / det;
                let t = 1. - u - v;
                if u >= -1e-6 && v >= -1e-6 && t >= -1e-6 {
                    let z = u * a[2] + v * b[2] + t * c[2];
                    let depth = &mut self.depth[(y * w + x) as usize];
                    if z <= 1. && z < *depth {
                        *depth = z;
                        self.pixels.put_pixel(x, y, color);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    fn stream() -> Vec<u8> {
        // Three held/changed frames. Draw far green over near red to exercise depth.
        let mut out = b"MCB1".to_vec();
        out.extend(3u32.to_le_bytes());
        out.extend(100_000_001u64.to_le_bytes());
        for f in [1f32, 0., 0., 0., 1., 1., 1.] {
            out.extend(f.to_le_bytes());
        }
        for count in [2u32, 2, 1] {
            out.extend(count.to_le_bytes());
            for j in (2 - count)..2 {
                let z = j as f32 - 0.5;
                for p in [[-1f32, -1., z, 1.], [1., -1., z, 1.], [0., 1., z, 1.]] {
                    for v in p {
                        out.extend(v.to_le_bytes());
                    }
                }
                out.extend(if j == 0 {
                    [242, 5, 5, 255]
                } else {
                    [2, 185, 12, 255]
                });
            }
        }
        out
    }

    fn read(data: &[u8]) -> Result<Clip, &'static str> {
        decode(
            data,
            &Job {
                cancel: &AtomicBool::new(false),
                start: Instant::now(),
            },
            |_, _| {},
        )
    }

    #[test]
    fn raw_rgba_depth_and_held_frames_keep_fractional_timing() {
        let clip = read(&stream()).unwrap();
        assert_eq!(clip.frames.len(), 3);
        let n = clip.frames[0].width() / 2;
        assert_eq!(clip.frames[0].get_pixel(n, n).0, [242, 5, 5, 255]);
        assert_eq!(clip.frames[0], clip.frames[1]);
        assert_eq!(clip.frames[2].get_pixel(n, n).0, [2, 185, 12, 255]);
        assert_eq!(
            clip.times.iter().sum::<Duration>(),
            Duration::from_nanos(100_000_001)
        );
        assert!(
            clip.times
                .iter()
                .all(|t| (33_333_333..=33_333_334).contains(&t.as_nanos()))
        );
    }

    #[test]
    fn corrupt_header_truncation_and_nonfinite_points_are_rejected() {
        let original = stream();
        for i in [0, 4, 12, 40, 44, 48, 97, original.len() - 1] {
            assert!(read(&original[..i]).is_err());
        }
        for offset in [0, 4, 16, 24, 44, 48] {
            let mut data = original.clone();
            data[offset..offset + 4].fill(255);
            assert!(read(&data).is_err(), "offset {offset}");
        }
        let mut extra = original;
        extra.push(1);
        assert!(read(&extra).is_err());
    }

    #[test]
    fn clip_a_triangle_crossing_the_camera_plane_before_dividing() {
        let job = Job {
            cancel: &AtomicBool::new(false),
            start: Instant::now(),
        };
        let mut canvas = Canvas::new(8, 8);
        canvas.clear();
        let color = Rgba([128, 32, 32, 255]);
        let tri = [[-1., -1., 0., 1.], [1., -1., 0., 1.], [0., 1., -2., 1.]];
        canvas.clip(tri, color, &job).unwrap();
        assert_eq!(*canvas.pixels.get_pixel(4, 2), BACKGROUND);
        assert_eq!(*canvas.pixels.get_pixel(4, 6), color);
        canvas.work = 1;
        assert_eq!(canvas.clip(tri, color, &job), Err(LARGE));
    }

    #[test]
    fn a_thin_diagonal_does_not_pay_for_the_whole_screen() {
        let job = Job {
            cancel: &AtomicBool::new(false),
            start: Instant::now(),
        };
        let mut canvas = Canvas::new(300, 300);
        let color = Rgba([90, 170, 36, 255]);
        for (a, b) in [(-100., 400.), (400., -100.)] {
            canvas.clear();
            canvas.work = 4_800;
            let tri = [[a, a, 0., 1.], [b, b, 0., 1.], [a + 4., a, 0., 1.]];
            canvas.draw(tri, color, &job).unwrap();
            assert_eq!(*canvas.pixels.get_pixel(150, 150), color);
            assert_eq!(*canvas.pixels.get_pixel(50, 225), BACKGROUND);
            assert_eq!(*canvas.pixels.get_pixel(280, 60), BACKGROUND);
        }
    }

    #[test]
    fn cancelling_during_rasterization_discards_partial_frames() {
        let cancel = AtomicBool::new(false);
        let job = Job {
            cancel: &cancel,
            start: Instant::now(),
        };
        let result = decode(stream().as_slice(), &job, |i, _| {
            assert!(i <= 1);
            if i == 1 {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        assert!(result.err().unwrap().contains("iptal"));
    }

    #[test]
    fn detail_preserves_subpixels_and_frame_order_before_thumbnailing() {
        let mut data = stream();
        data[16..20].copy_from_slice(&2f32.to_le_bytes());
        let clip = read(&data).unwrap();
        let detail = clip.detail.as_ref().expect("2x raster fits the budget");
        for (index, expected) in [[242, 5, 5, 255], [242, 5, 5, 255], [2, 185, 12, 255]]
            .into_iter()
            .enumerate()
        {
            let frame = detail.frame(index).unwrap();
            assert_eq!(frame.dimensions(), (1440, 720));
            // Two samples of the same playback pixel straddle the top edge.
            assert_eq!(*frame.get_pixel(718, 0), BACKGROUND);
            assert_eq!(frame.get_pixel(719, 0).0, expected);
            assert_eq!(
                image::imageops::thumbnail(&frame, 720, 360),
                clip.frames[index]
            );
        }
        assert!(detail.frame(3).is_none());
        assert!(detail.frame(usize::MAX).is_none());
        assert!((1440 * 720 * 4 + 1..=1440 * 720 * 4 + (2 << 20)).contains(&detail.bytes()));
    }

    #[test]
    fn oversized_detail_keeps_playback() {
        let clip = read(&stream()).unwrap();
        assert!(clip.detail.is_none());
        assert_eq!(clip.frames.len(), 3);
        assert_eq!(clip.times.len(), 3);
    }

    #[test]
    fn unexpected_alpha_in_the_last_triangle_only_discards_detail() {
        let mut data = stream();
        data[16..20].copy_from_slice(&2f32.to_le_bytes());
        *data.last_mut().unwrap() = 0;
        let clip = read(&data).unwrap();
        assert!(clip.detail.is_none());
        assert_eq!(clip.frames.len(), 3);
        assert_eq!(clip.frames[2].get_pixel(360, 180).0, [2, 185, 12, 255]);
    }
}
