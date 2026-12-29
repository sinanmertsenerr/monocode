//! Lossless, independently decodable copies of the supersampled rasters.
use image::RgbaImage;

const MAX_COMPRESSED: usize = 2 << 20;
const MAX_FRAME: usize = 4 << 20;

#[derive(Debug)]
pub(in crate::visuals::preview) struct Detail {
    size: (u32, u32),
    frame_bytes: usize,
    frames: Vec<Box<[u8]>>,
}

impl Detail {
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn new(size: (u32, u32), count: usize) -> Option<Self> {
        let frame_bytes = (size.0 as usize)
            .checked_mul(size.1 as usize)?
            .checked_mul(4)?;
        if !(1..=MAX_FRAME).contains(&frame_bytes) || !(2..=60).contains(&count) {
            return None;
        }
        let mut frames = Vec::new();
        frames.try_reserve_exact(count).ok()?;
        Some(Self {
            size,
            frame_bytes,
            frames,
        })
    }

    fn compressed_bytes(&self) -> usize {
        size_of::<Self>()
            + self.frames.capacity() * size_of::<Box<[u8]>>()
            + self.frames.iter().map(|frame| frame.len()).sum::<usize>()
    }

    /// Charge all retained storage plus one open RGBA frame.
    pub(in crate::visuals::preview) fn bytes(&self) -> usize {
        self.compressed_bytes() + self.frame_bytes
    }

    // [length, slot] or [length, 0, r, g, b]. Literals replace slots 1..=255
    // cyclically, so a frame never depends on earlier frames or a growing palette.
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn with_frame(mut self, frame: &RgbaImage) -> Option<Self> {
        if frame.dimensions() != self.size
            || frame.as_raw().len() != self.frame_bytes
            || self.frames.len() == self.frames.capacity()
        {
            return None;
        }
        let limit = MAX_COMPRESSED.checked_sub(self.compressed_bytes())?;
        let mut data = Vec::new();
        let mut palette = [[0; 4]; 256];
        let mut slots = [0u8; 4096];
        let mut next = (1..=u8::MAX).cycle();
        let pixels = frame.as_raw().as_chunks::<4>().0;
        for run in pixels.chunk_by(|a, b| a == b) {
            let color @ [r, g, b, 255] = run[0] else {
                return None;
            };
            // A collision only costs a literal. Always compare the full color.
            let hash = u32::from_le_bytes(color).wrapping_mul(0x9e37_79b1) >> 20;
            let slot = &mut slots[hash as usize];
            for chunk in run.chunks(255) {
                let len = chunk.len() as u8;
                let literal = [len, 0, r, g, b];
                let cached = [len, *slot];
                let record: &[u8] = if palette[*slot as usize] == color {
                    &cached
                } else {
                    *slot = next.next()?;
                    palette[*slot as usize] = color;
                    &literal
                };
                let needed = data.len() + record.len();
                if needed > limit {
                    return None;
                }
                if needed > data.capacity() {
                    let growth = data.capacity().max(4096).min(limit - data.len());
                    data.try_reserve_exact(growth).ok()?;
                    if data.capacity() > limit {
                        return None;
                    }
                }
                data.extend_from_slice(record);
            }
        }
        self.frames.push(data.into_boxed_slice());
        Some(self)
    }

    /// Decode one requested frame directly to straight RGBA, in raster order.
    pub(in crate::visuals::preview) fn frame(&self, index: usize) -> Option<RgbaImage> {
        let mut data = self.frames.get(index)?.as_ref();
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(self.frame_bytes).ok()?;
        pixels.resize(self.frame_bytes, 0);
        let mut output = pixels.as_chunks_mut::<4>().0;
        let mut palette = [[0; 4]; 256];
        let mut next = (1..=u8::MAX).cycle();
        while !data.is_empty() {
            let (&[len, slot], rest) = data.split_first_chunk::<2>()?;
            data = rest;
            let color = if slot == 0 {
                let (&[r, g, b], rest) = data.split_first_chunk::<3>()?;
                data = rest;
                let color = [r, g, b, 255];
                palette[next.next()? as usize] = color;
                color
            } else {
                palette[slot as usize]
            };
            if len == 0 || color[3] != 255 {
                return None;
            }
            let (run, rest) = output.split_at_mut_checked(len as usize)?;
            run.fill(color);
            output = rest;
        }
        if !output.is_empty() {
            return None;
        }
        RgbaImage::from_raw(self.size.0, self.size.1, pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn long_runs_palette_reuse_and_random_access_are_lossless() {
        let solid = RgbaImage::from_pixel(1024, 1, Rgba([3, 8, 19, 255]));
        let colors = RgbaImage::from_fn(1024, 1, |x, _| {
            let [r, g, ..] = (x % 400).to_le_bytes();
            Rgba([r, g, 224, 255])
        });
        let detail = Detail::new(solid.dimensions(), 2)
            .unwrap()
            .with_frame(&solid)
            .unwrap()
            .with_frame(&colors)
            .unwrap();
        assert_eq!(detail.frame(1).unwrap(), colors);
        assert_eq!(detail.frame(0).unwrap(), solid);
        assert_eq!(detail.frame(1).unwrap(), colors);
    }

    #[test]
    fn invalid_or_excessive_frames_disable_the_entire_cache() {
        assert!(Detail::new((0, 1), 2).is_none());
        assert!(Detail::new((u32::MAX, u32::MAX), 2).is_none());
        assert!(Detail::new((1024, 1025), 2).is_none());
        let frame = RgbaImage::from_pixel(1024, 1024, Rgba([1, 2, 3, 255]));
        let cache = || {
            Detail::new(frame.dimensions(), 2)
                .unwrap()
                .with_frame(&frame)
                .unwrap()
        };
        assert_eq!(cache().frame(0).unwrap(), frame);
        assert!(cache().with_frame(&RgbaImage::new(1, 1)).is_none());
        let mut transparent = frame.clone();
        transparent.put_pixel(1023, 1023, Rgba([1, 2, 3, 254]));
        assert!(cache().with_frame(&transparent).is_none());
        let noisy = RgbaImage::from_fn(1024, 1024, |x, y| Rgba([x as u8, y as u8, 0, 255]));
        assert!(cache().with_frame(&noisy).is_none());
    }

    #[test]
    fn compressed_limit_is_shared_and_only_one_open_frame_is_charged() {
        // Every pixel is a different color. Two frames fit, three do not.
        let frame = RgbaImage::from_fn(512, 384, |x, y| {
            let [r, g, b, _] = (y * 512 + x).to_le_bytes();
            Rgba([r, g, b, 255])
        });
        let detail = Detail::new(frame.dimensions(), 3)
            .unwrap()
            .with_frame(&frame)
            .unwrap()
            .with_frame(&frame)
            .unwrap();
        let retained = detail.bytes() - frame.as_raw().len();
        assert!((2 * 512 * 384 * 5..=2 << 20).contains(&retained));
        assert!(detail.with_frame(&frame).is_none());
    }

    #[test]
    fn corrupt_runs_never_return_a_partial_image() {
        for record in [
            &[1, 0, 10, 20][..],    // truncated literal
            &[2, 1],                // unknown slot
            &[0, 0, 10, 20, 30],    // empty run
            &[1, 0, 10, 20, 30],    // short frame
            &[3, 0, 10, 20, 30],    // overrun
            &[2, 0, 10, 20, 30, 1], // trailing byte
        ] {
            let mut detail = Detail::new((2, 1), 2).unwrap();
            detail.frames.push(record.into());
            assert!(detail.frame(0).is_none());
        }
    }
}
