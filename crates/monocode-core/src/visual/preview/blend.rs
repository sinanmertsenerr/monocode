//! Blender stores RGBA scanlines bottom-first in a TEST block before GLOB.
//! Read only the header and thumbnail, never load scene code or linked assets.
use image::RgbaImage;
use std::io::{self, BufRead, Read};

const MAX_SIDE: u32 = 2048;
const MAX_PREFIX: u64 = 4 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Blender thumbnail")
}

pub fn blend_thumbnail(mut input: impl BufRead) -> io::Result<Option<RgbaImage>> {
    let magic = input.fill_buf()?;
    if magic.starts_with(&[0x1f, 0x8b]) {
        read_header(flate2::bufread::MultiGzDecoder::new(input))
    } else if magic.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let mut decoded = zstd::stream::read::Decoder::with_buffer(input)?;
        decoded.window_log_max(25)?;
        read_header(decoded)
    } else {
        read_header(input)
    }
}

fn read_header(mut file: impl Read) -> io::Result<Option<RgbaImage>> {
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..7] != b"BLENDER" {
        return Err(invalid());
    }
    let size = match header[7] {
        b'_' => 20,
        b'-' => 24,
        b'1' if &header[7..] == b"17-01" => {
            let mut tail = [0; 5];
            file.read_exact(&mut tail)?;
            if tail[0] != b'v' || !tail[1..].iter().all(u8::is_ascii_digit) {
                return Err(invalid());
            }
            32
        }
        _ => return Err(invalid()),
    };
    if size != 32
        && (!matches!(header[8], b'v' | b'V') || !header[9..].iter().all(u8::is_ascii_digit))
    {
        return Err(invalid());
    }
    let number = |buf: [u8; 4]| {
        if header[8] == b'V' {
            u32::from_be_bytes(buf)
        } else {
            u32::from_le_bytes(buf)
        }
    };
    let mut left = MAX_PREFIX;
    for _ in 0..256 {
        let mut block = [0; 32];
        file.read_exact(&mut block[..size])?;
        let len = if size == 32 {
            u64::from_le_bytes(block[16..24].try_into().unwrap())
        } else {
            u64::from(number(block[4..8].try_into().unwrap()))
        };
        match &block[..4] {
            b"REND" => {
                left = left.checked_sub(len).ok_or_else(invalid)?;
                if io::copy(&mut file.by_ref().take(len), &mut io::sink())? != len {
                    return Err(invalid());
                }
            }
            b"TEST" => {
                let mut dimensions = [0; 8];
                file.read_exact(&mut dimensions)?;
                let w = number(dimensions[..4].try_into().unwrap());
                let h = number(dimensions[4..].try_into().unwrap());
                if !(1..=MAX_SIDE).contains(&w)
                    || !(1..=MAX_SIDE).contains(&h)
                    || len != 8 + 4 * u64::from(w) * u64::from(h)
                {
                    return Err(invalid());
                }
                let mut image = RgbaImage::new(w, h);
                for row in image.as_mut().rchunks_exact_mut(4 * w as usize) {
                    file.read_exact(row)?;
                }
                return Ok(Some(image));
            }
            _ => return Ok(None),
        }
    }
    Err(invalid())
}
