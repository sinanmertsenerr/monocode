//! All disk I/O, decoding and syntax work runs off the UI thread.
use super::*;
use crate::syntax::{self, HighlightRequest};
use monocode_core::visual::{Geometry, preview};
use std::{
    fs::File,
    io::{BufReader, Cursor, Read},
    path::Path,
};

const MAX_IMAGE: u64 = 32 * 1024 * 1024;
const MAX_TEXT: u64 = 2 * 1024 * 1024;
const SIDE: u32 = 1280;
const MISSING: &str = "Dosya okunamadı. Konumu değişmiş olabilir.";

/// Keep Markdown discovery and the file decoder in step. Source code links
/// stay navigable unless the author explicitly requests an image-style embed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Image,
    Blender,
    Mesh,
    Audio,
    Video,
    Document,
    Table,
    Diagram,
    Other,
}

fn format(ext: &str) -> Format {
    match ext {
        "blend" | "blend1" | "blend2" => Format::Blender,
        "obj" | "stl" => Format::Mesh,
        "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" => Format::Image,
        "wav" | "aiff" | "aif" | "aac" | "caf" | "mp3" | "m4a" | "flac" => Format::Audio,
        "mov" | "mp4" | "m4v" | "mkv" | "webm" | "avi" | "mpg" | "mpeg" => Format::Video,
        "pdf" | "glb" | "usd" | "usda" | "usdz" | "usdc" | "dae" | "gltf" | "fbx" | "3mf"
        | "ply" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "odt" | "odp" | "ods"
        | "key" | "numbers" | "pages" | "rtf" | "epub" | "heic" | "heif" | "avif" | "tif"
        | "tiff" | "psd" | "ai" | "eps" | "dng" | "exr" | "icns" | "otf" | "ttf" | "woff"
        | "woff2" => Format::Document,
        "mmd" | "mermaid" => Format::Diagram,
        "csv" | "tsv" => Format::Table,
        _ => Format::Other,
    }
}

pub(crate) fn media_extension(ext: &str) -> bool {
    ext.len() <= 7 && format(&ext.to_ascii_lowercase()) != Format::Other
}

pub(super) fn diagram(path: &str) -> bool {
    format(&extension(Path::new(path))) == Format::Diagram
}

// Open the original raster only on an explicit click. Pages, vector files,
// embedded thumbnails and rendered model views use their verified pixels.
fn large_raster(path: &Path, image: &RenderImage) -> Option<PathBuf> {
    let size = image.size(0);
    (size.width.0.max(size.height.0) >= SIDE as i32
        && matches!(extension(path).as_str(), "png" | "jpg" | "jpeg" | "webp"))
    .then(|| path.to_owned())
}

pub(super) fn open_label(path: &Path) -> &'static str {
    let ext = extension(path);
    match format(&ext) {
        Format::Video => "Videoyu aç",
        Format::Audio => "Sesi aç",
        Format::Document if ext == "glb" => "3B modeli aç",
        _ => "Dosyayı aç",
    }
}

fn open(path: &Path) -> Result<(File, u64), String> {
    let file = File::open(path).map_err(|_| MISSING)?;
    let meta = file.metadata().map_err(|_| MISSING)?;
    if !meta.is_file() {
        return Err(MISSING.into());
    }
    Ok((file, meta.len()))
}
fn sample(file: &File, limit: u64) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    file.take(limit)
        .read_to_end(&mut data)
        .map_err(|_| MISSING)?;
    Ok(data)
}

pub(super) fn read(
    request: &Request,
    scope: Option<&preview::Scope>,
    page: usize,
    dark: bool,
    renderer: &gpui::SvgRenderer,
) -> Result<Artifact, String> {
    let (name, poster, line) = match request {
        Request::Code {
            source,
            language,
            start,
        } => {
            return Ok(Artifact {
                path: None,
                original: None,
                bytes: source.len() as u64,
                label: if language.is_empty() {
                    "Kod".into()
                } else {
                    language.clone()
                },
                pages: 1,
                content: code(source, language, *start, false),
            });
        }
        Request::File { path, poster, line } => (path, poster, *line),
    };
    let scope = scope.ok_or("Önizleme için yerel bir proje gerekli.")?;
    let path = scope.resolve(name)?;
    let (input, bytes) = open(&path)?;
    let ext = extension(&path);
    let mut item = Artifact {
        path: Some(path.clone()),
        original: None,
        bytes,
        label: String::new(),
        pages: 1,
        content: Content::Info(
            "Bu biçimin önizlemesi yok. Dosyayı açarak inceleyebilirsin.".into(),
        ),
    };
    if let Some(name) = poster {
        monocode_core::visual::validate_file_reference(name)?;
        // Losing a separately saved render must not make the source vanish.
        if let Ok(poster) = scope.resolve(name)
            && let Ok((file, len)) = open(&poster)
            && let Some(image) = picture(&file, len, &extension(&poster), renderer)
        {
            item.original = large_raster(&poster, &image);
            item.content = Content::Picture(image);
            item.label = "Kapak görseli".into();
            return Ok(item);
        }
        item.label = "Kapak bulunamadı".into();
    }
    if bytes == 0 {
        item.content = Content::Info("Dosya boş.".into());
        return Ok(item);
    }
    let kind = format(&ext);
    match kind {
        Format::Blender => match preview::blend_thumbnail(BufReader::new(input.take(MAX_IMAGE))) {
            Ok(Some(img)) => {
                item.content = Content::Picture(pixels(img));
                item.label = "Blender · Kayıtlı görünüm".into();
            }
            Ok(None) => {
                item.content = Content::Info(
                    "Bu .blend dosyasında önizleme yok. Bir render veya GLB ekleyebilirsin.".into(),
                );
            }
            Err(_) => {
                item.content = Content::Info(
                    "Blender önizlemesi okunamadı. Render görselini kullanabilirsin.".into(),
                );
            }
        },
        Format::Mesh => {
            if bytes <= 8 * 1024 * 1024
                && let Some((vertices, indices)) =
                    preview::mesh(&sample(&input, 8 * 1024 * 1024)?, &ext)
            {
                item.label = format!("3B geometri · {} üçgen", indices.len());
                item.content = Content::Model(Arc::from([SceneObject {
                    geometry: Geometry::Mesh { vertices, indices },
                    position: [0.; 3],
                    rotation: [0.; 3],
                    scale: [1.; 3],
                    color: ThemeColor::Series6,
                }]));
            } else {
                item.content = Content::Info(
                    "Model çok büyük veya geometrisi okunamadı. Render görselini kullanabilirsin."
                        .into(),
                );
            }
        }
        Format::Image => {
            if let Some(image) = picture(&input, bytes, &ext, renderer) {
                item.original = large_raster(&path, &image);
                item.content = Content::Picture(image);
                if ext == "gif" {
                    item.label = "İlk kare".into();
                }
            } else {
                item.content = Content::Info("Görsel çok büyük veya okunamıyor.".into());
            }
        }
        Format::Audio =>
        {
            #[cfg(target_os = "macos")]
            if let Some((peaks, duration)) = super::macos::audio(&path) {
                item.label = format!("{:.1} sn", duration);
                item.content = Content::Wave(peaks);
            }
        }
        Format::Video | Format::Document => {
            #[cfg(target_os = "macos")]
            if let Some((image, pages)) = super::macos::thumbnail(&path, page) {
                item.pages = pages;
                item.content = Content::Picture(image);
                item.label = match ext.as_str() {
                    "glb" => "3B önizleme",
                    _ if kind == Format::Video => "Video karesi",
                    "pdf" => "PDF",
                    _ => "Önizleme",
                }
                .into();
            }
        }
        Format::Table | Format::Diagram | Format::Other => {
            let bytes_read = sample(&input, MAX_TEXT)?;
            if let Some(text) = as_text(&bytes_read, bytes > MAX_TEXT) {
                if kind == Format::Diagram
                    && bytes <= 32 * 1024
                    && let Ok(img) = crate::markdown::mermaid::rasterize(&text, dark, renderer)
                {
                    item.content = Content::Picture(img);
                } else if kind == Format::Table
                    && let Some(rows) = table(&text, if ext == "tsv" { '\t' } else { ',' })
                {
                    item.content = Content::Rows(rows);
                    item.label = "Tablo kesiti".into();
                } else if let Some((offset, _)) = text
                    .split_inclusive('\n')
                    .enumerate()
                    .scan(0, |offset, (i, l)| {
                        let p = *offset;
                        *offset += l.len();
                        Some((p, i + 1))
                    })
                    .find(|&(_, n)| n == line)
                {
                    item.content = code(&text[offset..], &ext, line, bytes > MAX_TEXT);
                    item.label = if line > 1 {
                        format!("{line}. satırdan itibaren")
                    } else {
                        String::new()
                    };
                } else {
                    item.content = Content::Info("İstenen satır önizleme aralığında değil.".into())
                }
            } else {
                // Preserve a real preview even when a file has no usable extension.
                if bytes <= MAX_IMAGE
                    && image::guess_format(&bytes_read).is_ok()
                    && let Some(image) = picture(&open(&path)?.0, bytes, &ext, renderer)
                {
                    item.content = Content::Picture(image);
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = page;
    Ok(item)
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn as_text(bytes: &[u8], cut: bool) -> Option<String> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let convert = if bytes[0] == 0xff {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let (words, tail) = bytes[2..].as_chunks::<2>();
        if !cut && !tail.is_empty() {
            return None;
        }
        let words = words.iter().copied().map(convert).collect::<Vec<_>>();
        return String::from_utf16(&words).ok();
    }
    let content = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if content.iter().any(|&b| b < 9 || matches!(b, 14..=31)) {
        return None;
    }
    match std::str::from_utf8(content) {
        Ok(text) => Some(text.to_owned()),
        Err(e) if cut && e.error_len().is_none() => {
            std::str::from_utf8(&content[..e.valid_up_to()])
                .ok()
                .map(str::to_owned)
        }
        _ => None,
    }
}

fn code(text: &str, language: &str, start: usize, mut more: bool) -> Content {
    let mut lines = Vec::new();
    let mut bytes = 0;
    for line in text.lines() {
        if lines.len() == 40 || bytes >= 24 * 1024 {
            more = true;
            break;
        }
        let mut short = line.chars().take(400).collect::<String>();
        if short.len() < line.len() {
            short.push('…');
            more = true;
        }
        bytes += short.len();
        lines.push(short);
    }
    let source = lines.join("\n");
    let highlighted = syntax::highlight(HighlightRequest {
        source: &source,
        path: None,
        fence_tag: Some(language),
    })
    .ok();
    Content::Code(Code {
        source,
        start,
        highlighted,
        more,
    })
}

/// A small sample parsed as records, including escaped quotes and embedded
/// line breaks. Malformed inputs fall back to an ordinary text excerpt.
fn table(text: &str, sep: char) -> Option<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().chain(std::iter::once('\n')).peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if quoted && chars.peek() == Some(&'"') {
                chars.next();
                field.push('"');
            } else {
                quoted = !quoted;
            }
        } else if !quoted && (c == sep || c == '\n') {
            if row.len() < 8 {
                row.push(std::mem::take(&mut field));
            } else {
                field.clear();
            }
            if c == '\n' {
                if !row.iter().all(String::is_empty) {
                    rows.push(std::mem::take(&mut row));
                }
                row.clear();
                if rows.len() == 7 {
                    break;
                }
            }
        } else if c != '\r' && field.len() < 128 {
            field.push(if c == '\n' { ' ' } else { c });
        }
    }
    let cols = rows.first()?.len();
    if quoted || cols < 2 || rows.iter().any(|r| r.len() != cols) {
        return None;
    }
    Some(rows)
}

fn picture(
    file: &File,
    len: u64,
    ext: &str,
    renderer: &gpui::SvgRenderer,
) -> Option<Arc<RenderImage>> {
    if len > MAX_IMAGE {
        return None;
    }
    let data = sample(file, MAX_IMAGE + 1).ok()?;
    if data.len() as u64 > MAX_IMAGE {
        return None;
    }
    if ext == "svg" {
        if len > MAX_TEXT || !data.is_ascii() && std::str::from_utf8(&data).is_err() {
            return None;
        }
        let parsed = renderer.parse_svg_without_images(&data).ok()?;
        return renderer
            .render_parsed(
                &parsed,
                gpui::SvgSize::Size(size(gpui::DevicePixels(960), gpui::DevicePixels(960))),
            )
            .ok();
    }
    decode(&data)
}

pub(super) fn decode(data: &[u8]) -> Option<Arc<RenderImage>> {
    let reader = || {
        image::ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .ok()
    };
    let (w, h) = reader()?.into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 24_000_000 {
        return None;
    }
    let mut reader = reader()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    reader.limits(limits);
    use image::ImageDecoder;
    let mut decoder = reader.into_decoder().ok()?;
    let rotation = decoder.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = rotation {
        img.apply_orientation(orientation);
    }
    let img = if w.max(h) > SIDE {
        img.thumbnail(SIDE, SIDE)
    } else {
        img
    };
    Some(pixels(img.into_rgba8()))
}

fn pixels(mut image: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2)
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(image)]))
}
