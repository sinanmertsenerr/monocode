//! Decode only on the preview worker. Painting reuses one native image and
//! searches cumulative frame ends without decoding or allocating.
use gpui::RenderImage;
use image::{
    AnimationDecoder, Delay, Frame, ImageDecoder, ImageError, ImageFormat, Limits,
    codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder},
    metadata::LoopCount,
};
use std::{io::Cursor, sync::Arc, time::Duration};

const MAX_INPUT: usize = 32 * 1024 * 1024;
const MAX_RETAINED: usize = 24 * 1024 * 1024;
const MAX_FRAMES: usize = 512;
const MAX_SIDE: u32 = 4096;
const MAX_CANVAS: u64 = 4 * 1024 * 1024;
const MAX_WORK: u64 = 128 * 1024 * 1024;
const MAX_BLOCKS: usize = 262_144;
const FRAME_OVERHEAD: usize = size_of::<Frame>() + size_of::<u64>();
const INVALID: &str = "Animasyon okunamadı.";
const LARGE: &str = "Animasyon önizleme için çok büyük.";
const LONG: &str = "Animasyon 512 kareyi aşıyor.";

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Debug)]
pub(super) struct Animation {
    pub(super) image: Arc<RenderImage>,
    ends_ns: Arc<[u64]>,
    plays: Option<u32>,
}
impl Animation {
    pub(super) fn finished(&self, elapsed: Duration) -> bool {
        self.plays.is_some_and(|n| {
            let period = u128::from(self.ends_ns[self.ends_ns.len() - 1]);
            elapsed.as_nanos() >= period * u128::from(n)
        })
    }

    pub(super) fn frame(&self, elapsed: Duration) -> usize {
        let last = self.ends_ns.len() - 1;
        let period = u128::from(self.ends_ns[last]);
        let now = elapsed.as_nanos();
        if self.plays.is_some_and(|n| now >= period * u128::from(n)) {
            return last;
        }
        let phase = (now % period) as u64;
        self.ends_ns.partition_point(|&end| end <= phase)
    }

    pub(super) fn start(&self, index: usize) -> Duration {
        let index = index.min(self.ends_ns.len() - 1);
        Duration::from_nanos(index.checked_sub(1).map_or(0, |i| self.ends_ns[i]))
    }

    pub(super) fn bytes(&self) -> usize {
        // The decoder enforces the same full canvas for every stored frame.
        let pixels = self.image.as_bytes(0).map_or(0, <[u8]>::len);
        size_of::<RenderImage>() + self.ends_ns.len() * (pixels + FRAME_OVERHEAD)
    }
}

/// Accept only a real sequence from the Blender worker. GPUI expects BGRA,
/// whereas the rasterizer returns straight RGBA. Retain one copy per frame.
#[cfg(any(target_os = "macos", test))]
pub(super) fn sampled(pixels: Vec<image::RgbaImage>, times: Vec<Duration>) -> Result<Animation> {
    let count = pixels.len();
    if count < 2 || times.len() != count {
        return Err(INVALID);
    }
    let size = pixels[0].dimensions();
    let (w, h) = target(size, count)?;
    let mut frames: Vec<Frame> = Vec::with_capacity(count);
    let mut ends = Vec::with_capacity(count);
    let mut total = 0u64;
    let mut changed = false;
    for (mut buffer, time) in pixels.into_iter().zip(times) {
        if buffer.dimensions() != size || time.is_zero() {
            return Err(INVALID);
        }
        total = total
            .checked_add(u64::try_from(time.as_nanos()).map_err(|_| LARGE)?)
            .ok_or(LARGE)?;
        if size != (w, h) {
            buffer = thumbnail(buffer, w, h);
        }
        for pixel in buffer.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        changed |= frames
            .first()
            .is_some_and(|first| first.buffer() != &buffer);
        frames.push(Frame::from_parts(
            buffer,
            0,
            0,
            Delay::from_saturating_duration(time),
        ));
        ends.push(total);
    }
    if !changed {
        return Err("Örneklenen karelerde hareket bulunamadı.");
    }
    Ok(Animation {
        image: Arc::new(RenderImage::new(frames)),
        ends_ns: ends.into(),
        plays: Some(1),
    })
}

/// Structural probe only. No pixel decompression, allocation or marker
/// searches inside compressed data. A GIF needs two actual image descriptors.
pub(super) fn animated(bytes: &[u8]) -> bool {
    let bytes = &bytes[..bytes.len().min(MAX_INPUT)];
    match image::guess_format(bytes) {
        Ok(ImageFormat::Gif) => gif_info(bytes, true).is_ok_and(|(n, _)| n > 1),
        Ok(ImageFormat::Png) => png_count(bytes, true).is_ok_and(|n| n > 1),
        Ok(ImageFormat::WebP) => webp_animation(bytes),
        _ => false,
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Option<Animation>> {
    if bytes.len() > MAX_INPUT {
        return Err("Animasyon 32 MiB sınırını aşıyor.");
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    // Reusable scratch space for the decoder's current, previous and raw
    // canvases is distinct from the retained, downsampled frame budget.
    limits.max_alloc = Some(64 * 1024 * 1024);
    let reader = Cursor::new(bytes);
    let animation = match image::guess_format(bytes) {
        Ok(ImageFormat::Gif) => {
            let (count, plays) = gif_info(bytes, false)?;
            if count < 2 {
                return Ok(None);
            }
            let mut gif = GifDecoder::new(reader).map_err(error)?;
            gif.set_limits(limits).map_err(error)?;
            collect(gif.dimensions(), count, plays, gif)?
        }
        Ok(ImageFormat::Png) => {
            let count = png_count(bytes, false)?;
            if count < 2 {
                return Ok(None);
            }
            let png = PngDecoder::with_limits(reader, limits).map_err(error)?;
            if !png.is_apng().map_err(error)? {
                return Err(INVALID);
            }
            let size = png.dimensions();
            let apng = png.apng().map_err(error)?;
            collect(size, count, plays(apng.loop_count()), apng)?
        }
        Ok(ImageFormat::WebP) if webp_animation(bytes) => {
            let count = webp_count(bytes)?;
            if count < 2 {
                return Ok(None);
            }
            let mut webp = WebPDecoder::new(reader).map_err(error)?;
            webp.set_limits(limits).map_err(error)?;
            if !webp.has_animation() {
                return Err(INVALID);
            }
            collect(webp.dimensions(), count, plays(webp.loop_count()), webp)?
        }
        _ => return Ok(None),
    };
    Ok(Some(animation))
}

fn error(error: ImageError) -> &'static str {
    match error {
        ImageError::Limits(_) => LARGE,
        ImageError::Unsupported(_) => "Bu animasyon biçimi desteklenmiyor.",
        _ => INVALID,
    }
}

fn plays(count: LoopCount) -> Option<u32> {
    match count {
        LoopCount::Infinite => None,
        LoopCount::Finite(n) => Some(n.get()),
    }
}

fn target((width, height): (u32, u32), count: usize) -> Result<(u32, u32)> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || count == 0 {
        return Err(INVALID);
    }
    if count > MAX_FRAMES {
        return Err(LONG);
    }
    if width.max(height) > MAX_SIDE || pixels > MAX_CANVAS || pixels * count as u64 > MAX_WORK {
        return Err(LARGE);
    }
    let available = (MAX_RETAINED - size_of::<RenderImage>()) / count - FRAME_OVERHEAD;
    let scale = (available as f64 / (4.0 * pixels as f64))
        .sqrt()
        .min(1280.0 / f64::from(width.max(height)))
        .min(1.0);
    let scaled = |v: u32| ((f64::from(v) * scale) as u32).max(1);
    Ok((scaled(width), scaled(height)))
}

fn collect<'a>(
    size: (u32, u32),
    count: usize,
    plays: Option<u32>,
    decoder: impl AnimationDecoder<'a>,
) -> Result<Animation> {
    let (w, h) = target(size, count)?;
    let mut frames = Vec::with_capacity(count);
    let mut ends = Vec::with_capacity(count);
    let mut total = 0u64;
    // AnimationDecoder applies blend/disposal at source resolution. Keeping
    // only the resulting canvas avoids a second composition pass at paint time.
    let mut decoded = decoder.into_frames();
    for _ in 0..count {
        let frame = decoded.next().ok_or(INVALID)?.map_err(error)?;
        if frame.buffer().dimensions() != size || frame.left() != 0 || frame.top() != 0 {
            return Err(INVALID);
        }
        let mut delay = frame.delay();
        if Duration::from(delay).is_zero() {
            delay = Delay::from_numer_denom_ms(100, 1);
        }
        total = total
            .checked_add(Duration::from(delay).as_nanos() as u64)
            .ok_or(LARGE)?;
        ends.push(total);
        let mut pixels = frame.into_buffer();
        if (w, h) != size {
            pixels = thumbnail(pixels, w, h);
        }
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        frames.push(Frame::from_parts(pixels, 0, 0, delay));
    }
    if decoded.next().is_some() {
        return Err(INVALID);
    }
    Ok(Animation {
        image: Arc::new(RenderImage::new(frames)),
        ends_ns: ends.into(),
        plays,
    })
}

// The box filter averages all channels. Weight RGB by coverage first so
// transparent pixels cannot tint a moving edge, then restore straight alpha.
fn thumbnail(mut pixels: image::RgbaImage, w: u32, h: u32) -> image::RgbaImage {
    for pixel in pixels.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        if alpha < 255 {
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * alpha + 127) / 255) as u8;
            }
        }
    }
    let mut small = image::imageops::thumbnail(&pixels, w, h);
    for pixel in small.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        if (1..255).contains(&alpha) {
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    small
}

fn take<'a>(stream: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (value, rest) = stream.split_at_checked(n).ok_or(INVALID)?;
    *stream = rest;
    Ok(value)
}

fn gif_info(mut data: &[u8], probe: bool) -> Result<(usize, Option<u32>)> {
    let palette = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            6 << (flags & 7)
        }
    };
    let header = take(&mut data, 13)?;
    take(&mut data, palette(header[10]))?;
    let mut frames = 0;
    let mut plays = Some(1);
    let mut blocks = 0;
    loop {
        match take(&mut data, 1)?[0] {
            0x3b => return Ok((frames, plays)),
            0x21 => {
                let label = take(&mut data, 1)?[0];
                // NETSCAPE counts repetitions *after* the initial play.
                if label == 0xff
                    && data.len() >= 17
                    && (data.starts_with(b"\x0bNETSCAPE2.0")
                        || data.starts_with(b"\x0bANIMEXTS1.0"))
                    && data[12..14] == [3, 1]
                {
                    let repeats = u16::from_le_bytes([data[14], data[15]]);
                    plays = (repeats != 0).then_some(u32::from(repeats) + 1);
                }
            }
            0x2c => {
                let descriptor = take(&mut data, 9)?;
                frames += 1;
                if probe && frames == 2 {
                    return Ok((frames, plays));
                }
                if frames > MAX_FRAMES {
                    return Err(LONG);
                }
                for i in [0, 2] {
                    let read = |bytes: &[u8]| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
                    let canvas = read(&header[6..]);
                    let offset = read(descriptor);
                    let extent = read(&descriptor[4..]);
                    if extent == 0 || extent > canvas.saturating_sub(offset) {
                        return Err(INVALID);
                    }
                }
                take(&mut data, palette(descriptor[8]) + 1)?;
            }
            _ => return Err(INVALID),
        }
        loop {
            blocks += 1;
            if blocks > MAX_BLOCKS {
                return Err(LARGE);
            }
            let n = take(&mut data, 1)?[0];
            if n == 0 {
                break;
            }
            take(&mut data, n as usize)?;
        }
    }
}

fn png_count(mut data: &[u8], probe: bool) -> Result<usize> {
    take(&mut data, 8)?;
    let mut declared = None;
    let mut actual = 0;
    for _ in 0..MAX_BLOCKS {
        let size = u32::from_be_bytes(take(&mut data, 4)?.try_into().unwrap()) as usize;
        let tag = take(&mut data, 4)?;
        if tag == b"IDAT" && declared.is_none() {
            return Ok(0);
        }
        let payload = take(&mut data, size)?;
        take(&mut data, 4)?; // CRC
        match tag {
            b"acTL" => {
                if size != 8 || declared.is_some() {
                    return Err(INVALID);
                }
                let count = u32::from_be_bytes(payload[..4].try_into().unwrap()) as usize;
                if probe {
                    return Ok(count);
                }
                if count > MAX_FRAMES {
                    return Err(LONG);
                }
                declared = Some(count);
            }
            b"fcTL" => actual += 1,
            b"IEND" => return declared.filter(|&n| n == actual && n != 0).ok_or(INVALID),
            _ => {}
        }
    }
    Err(LARGE)
}

fn webp_animation(data: &[u8]) -> bool {
    data.get(12..16) == Some(b"VP8X") && data.get(20).is_some_and(|flags| flags & 2 != 0)
}

fn webp_chunk<'a>(data: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
    let tag = take(data, 4)?;
    let len = u32::from_le_bytes(take(data, 4)?.try_into().unwrap()) as usize;
    let payload = take(data, len)?;
    take(data, len & 1)?;
    Ok((tag, payload))
}

fn webp_count(mut data: &[u8]) -> Result<usize> {
    let (_, mut riff) = webp_chunk(&mut data)?;
    if !data.is_empty() {
        return Err(INVALID);
    }
    take(&mut riff, 4)?; // WEBP
    let mut count = 0;
    for _ in 0..MAX_BLOCKS {
        if riff.is_empty() {
            return if count == 0 { Err(INVALID) } else { Ok(count) };
        }
        let (tag, mut payload) = webp_chunk(&mut riff)?;
        if tag != b"ANMF" {
            continue;
        }
        count += 1;
        if count > MAX_FRAMES {
            return Err(LONG);
        }
        let header = take(&mut payload, 16)?;
        let (mut kind, mut bitstream) = webp_chunk(&mut payload)?;
        if kind == b"ALPH" {
            (kind, bitstream) = webp_chunk(&mut payload)?;
        }
        // VP8 allocates from its own dimensions before comparing to ANMF.
        // Check both sides before handing the frame to the decoder.
        if kind == b"VP8 " {
            let raw = bitstream.get(6..10).ok_or(INVALID)?;
            for (frame, coded) in header[6..12]
                .as_chunks::<3>()
                .0
                .iter()
                .zip(raw.as_chunks::<2>().0)
            {
                let declared = u32::from_le_bytes([frame[0], frame[1], frame[2], 0]) + 1;
                let encoded = u16::from_le_bytes(*coded) & 0x3fff;
                if declared != u32::from(encoded) {
                    return Err(INVALID);
                }
            }
        }
    }
    Err(LARGE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};

    // Generated locally. GIF: 3x1 red, partial blue (restore previous), partial
    // green. WebP: two lossless 1x1 frames. APNG: two 2x1 frames, two plays.
    const GIF: &str = "R0lGODlhAwABAIAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQEAwAAACwAAAAAAwABAID/AAAAAAACAoQLACH5BAwHAAAALAEAAAABAAEAgAAA/wAAAAICRAEAIfkEBAIAAAAsAgAAAAEAAQCAAP8AAAAAAgJEAQA7";
    const WEBP: &str = "UklGRoAAAABXRUJQVlA4WAoAAAACAAAAAAAAAAAAQU5JTQYAAAAAAAAAAABBTk1GJgAAAAAAAAAAAAAAAAAAACgAAAJWUDhMDgAAAC8AAAAQzVUgIgLR/4gEQU5NRiYAAAAAAAAAAAAAAAAAAAA8AAACVlA4TA4AAAAvAAAAEM1VICICEf2PBA==";
    const APNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAACXBIWXMAAAAAAAAAAQCEeRdzAAAACGFjVEwAAAACAAAAAh2D8lwAAAAaZmNUTAAAAAAAAAACAAAAAQAAAAAAAAAAAAEACgAA+Sm2eQAAAA9JREFUeJxj/M/AAEQMDAANBQIAW328ngAAABpmY1RMAAAAAQAAAAIAAAABAAAAAAAAAAAAAQAKAABiWlytAAAAE2ZkQVQAAAACeJxjZGD4/58BCAALBwIAKQ1VBwAAAABJRU5ErkJggg==";
    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    fn sample(data: &str) -> Animation {
        let bytes = STANDARD.decode(data).unwrap();
        assert!(animated(&bytes));
        decode(&bytes).unwrap().unwrap()
    }

    #[test]
    fn gif_composites_partial_frames_and_restores_previous_before_the_next() {
        let animation = sample(GIF);
        let image = &animation.image;
        assert_eq!(image.frame_count(), 3);
        assert_eq!(image.as_bytes(0).unwrap(), RED.repeat(3));
        assert_eq!(image.as_bytes(1).unwrap(), [RED, BLUE, RED].concat());
        assert_eq!(
            image.as_bytes(2).unwrap(),
            [RED, RED, [0, 255, 0, 255]].concat()
        );
        assert!(animation.bytes() >= 36);
        assert_eq!(Duration::from(image.delay(1)), Duration::from_millis(70));
        for (ms, expected) in [
            (0, 0),
            (29, 0),
            (30, 1),
            (99, 1),
            (100, 2),
            (119, 2),
            (120, 0),
            (270, 1),
        ] {
            assert_eq!(animation.frame(Duration::from_millis(ms)), expected, "{ms}");
        }
    }

    #[test]
    fn webp_preserves_per_frame_delays_and_wrapping() {
        let animation = sample(WEBP);
        assert_eq!(animation.image.frame_count(), 2);
        assert_eq!(animation.image.as_bytes(0).unwrap(), RED);
        assert_eq!(animation.image.as_bytes(1).unwrap(), BLUE);
        assert_eq!(animation.frame(Duration::from_millis(39)), 0);
        assert_eq!(animation.frame(Duration::from_millis(40)), 1);
        assert_eq!(animation.frame(Duration::from_millis(100)), 0);
        assert!(animation.frame(Duration::MAX) < 2);
    }

    #[test]
    fn lossy_webp_handles_alpha_and_checks_embedded_frame_dimensions() {
        // cwebp + webpmux: an opaque VP8 frame, then ALPH + VP8, two plays.
        let data = "UklGRtYAAABXRUJQVlA4WAoAAAASAAAAAQAAAAAAQU5JTQYAAAD/////AgBBTk1GTAAAAAAAAAAAAAEAAAAAABkAAAJWUDggNAAAADACAJ0BKgIAAQAAwBIloAJ0ugH4AfgABGgAAP76IZf/d5qw03f1rf/1o5+uif60c/9ZWABBTk1GVgAAAAAAAAAAAAEAAAAAAEsAAAJBTFBIAwAAAACAgABWUDggMgAAAPABAJ0BKgIAAQAAwBIloAJ0ugH4AARMAAD+/mah//rRz9dE/1o5/60c/+Uqi1TbigAA";
        let animation = sample(data);
        assert_eq!(animation.frame(Duration::from_millis(25)), 1);
        assert_eq!(animation.frame(Duration::from_millis(100)), 0);
        assert_eq!(animation.frame(Duration::from_millis(200)), 1);
        let pixel = animation.image.as_bytes(1).unwrap();
        assert!(pixel[0] > 240 && pixel[2] < 10 && pixel[3] == 128);
        let mut invalid = STANDARD.decode(data).unwrap();
        invalid[178..180].copy_from_slice(&4096u16.to_le_bytes());
        assert!(webp_count(&invalid).is_err());
    }

    #[test]
    fn apng_holds_the_last_frame_after_its_declared_plays() {
        let animation = sample(APNG);
        assert_eq!(animation.image.frame_count(), 2);
        assert_eq!(animation.image.as_bytes(0).unwrap(), RED.repeat(2));
        assert_eq!(animation.image.as_bytes(1).unwrap(), BLUE.repeat(2));
        assert_eq!(animation.frame(Duration::from_millis(100)), 1);
        assert_eq!(animation.frame(Duration::from_millis(200)), 0);
        assert_eq!(animation.frame(Duration::from_millis(400)), 1);
        assert_eq!(animation.frame(Duration::MAX), 1);
    }

    #[test]
    fn apng_blends_a_partial_frame_then_clears_only_its_rectangle() {
        // Three 60 Hz frames. Blue at 50% over red, then clear that pixel.
        let animation = sample(
            "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAACGFjVEwAAAADAAAAAM7tusAAAAAaZmNUTAAAAAAAAAACAAAAAQAAAAAAAAAAAAEAPAAA2c8vWwAAAA5JREFUeJxj+M/A8B+EARH3A/3jxfXvAAAAGmZjVEwAAAABAAAAAQAAAAEAAAAAAAAAAAABADwBAY/2QvEAAAARZmRBVAAAAAJ4nGNgYPjfAAACgwGAULdWegAAABpmY1RMAAAAAwAAAAEAAAABAAAAAQAAAAAAAQA8AADN8k8PAAAAEWZkQVQAAAAEeJxjYPjP8B8ABAEB/5oloioAAAAASUVORK5CYII=",
        );
        let blended = animation.image.as_bytes(1).unwrap();
        assert!((127..=129).contains(&blended[0]));
        assert!((126..=128).contains(&blended[2]));
        assert_eq!(&blended[4..], RED);
        assert_eq!(
            animation.image.as_bytes(2).unwrap(),
            [0, 0, 0, 0, 0, 255, 0, 255]
        );
        assert_eq!(animation.frame(Duration::from_micros(16_600)), 0);
        assert_eq!(animation.frame(Duration::from_micros(16_700)), 1);
    }

    #[test]
    fn gif_repetitions_exclude_the_initial_play_and_zero_delay_still_advances() {
        let mut gif = STANDARD.decode(GIF).unwrap();
        gif[35] = 1;
        gif[42] = 0;
        let animation = decode(&gif).unwrap().unwrap();
        assert_eq!(animation.frame(Duration::from_millis(99)), 0);
        assert_eq!(animation.frame(Duration::from_millis(100)), 1);
        assert_eq!(animation.frame(Duration::from_millis(190)), 0);
        assert_eq!(animation.frame(Duration::from_millis(380)), 2);
        gif.drain(19..38);
        let once = decode(&gif).unwrap().unwrap();
        assert_eq!(once.frame(Duration::from_millis(190)), 2);
    }

    #[test]
    fn downsampling_keeps_every_frame_and_does_not_darken_transparent_edges() {
        let mut gif = STANDARD.decode(GIF).unwrap();
        gif[6..8].copy_from_slice(&2560u16.to_le_bytes());
        let animation = decode(&gif).unwrap().unwrap();
        assert_eq!(animation.image.frame_count(), 3);
        assert_eq!(animation.image.size(0).width.0, 1280);
        assert_eq!(
            &animation.image.as_bytes(0).unwrap()[4..8],
            &[0, 0, 255, 128]
        );
        assert_eq!(animation.frame(Duration::from_millis(100)), 2);
    }

    #[test]
    fn the_budget_accounts_for_all_frames_and_limits_work_before_downsampling() {
        for (size, n) in [((1920, 1080), 48), ((480, 640), 260), ((1638, 1), 512)] {
            let (w, h) = target(size, n).unwrap();
            assert!(w <= size.0 && h <= size.1 && w > 0 && h > 0);
            assert!(
                size_of::<RenderImage>() + (w as usize * h as usize * 4 + FRAME_OVERHEAD) * n
                    <= 24 * 1024 * 1024
            );
        }
        assert!(target((1920, 1080), 512).is_err());
    }

    #[test]
    fn a_subframe_must_fit_its_canvas_before_decompression() {
        let mut gif = STANDARD.decode(GIF).unwrap();
        gif[80..82].copy_from_slice(&4096u16.to_le_bytes());
        assert!(gif_info(&gif, false).is_err());
    }

    #[test]
    fn static_images_and_marker_bytes_in_metadata_stay_static() {
        use image::{ExtendedColorType, ImageEncoder};
        let mut gif = STANDARD.decode(GIF).unwrap();
        gif.truncate(67);
        gif.extend_from_slice(b"\x21\xfe\x05\x2c\x2c\x2c\x2c\x2c\0\x3b");
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&RED, 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .encode(&BLUE, 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        for bytes in [gif, png, webp, b"acTL ANMF NETSCAPE2.0".to_vec()] {
            assert!(!animated(&bytes));
            assert!(decode(&bytes).unwrap().is_none());
        }
    }

    #[test]
    fn incomplete_streams_never_become_shorter_animations() {
        for data in [GIF, WEBP, APNG] {
            let original = STANDARD.decode(data).unwrap();
            for end in 0..original.len() {
                let bytes = &original[..end];
                let _ = animated(bytes);
                assert!(!matches!(decode(bytes), Ok(Some(_))), "{end}");
            }
            assert!(decode(&original[..original.len() - 1]).is_err());
        }
    }

    #[test]
    fn oversized_inputs_canvases_and_frame_counts_report_errors() {
        let mut gif = STANDARD.decode(GIF).unwrap();
        let mut many = gif[..38].to_vec();
        for _ in 0..513 {
            many.extend_from_slice(&gif[38..67]);
        }
        many.push(0x3b);
        assert!(animated(&many));
        assert!(decode(&many).unwrap_err().contains("kare"));
        gif[6..10].fill(255);
        assert!(decode(&gif).is_err());
        assert!(
            decode(&vec![0; 32 * 1024 * 1024 + 1])
                .unwrap_err()
                .contains("32")
        );
    }
}
