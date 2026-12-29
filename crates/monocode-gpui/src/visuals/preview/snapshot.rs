//! Freeze what the user saw, never a project's original document, executable
//! content, absolute path, or a decoder handle. All work is off the UI thread.
use super::*;
use monocode_core::visual::{
    Geometry,
    preview::{Archive, Scope},
};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::UNIX_EPOCH};

#[derive(Serialize, Deserialize)]
struct Saved {
    label: String,
    #[serde(default)]
    animated: bool,
    bytes: u64,
    modified: Option<u128>,
    pages: usize,
    view: View,
    alternate: Option<Geometry>,
}

#[derive(Serialize, Deserialize)]
enum View {
    // Raw BGRA after the JSON header. The archive compresses the entire entry.
    Picture(u32, u32),
    Model(Geometry),
    Rows(Vec<Vec<String>>),
    Code(String, usize, bool),
    Wave(Vec<f32>),
}

fn timestamp(path: &Path) -> Option<u128> {
    path.metadata()
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

pub(super) fn valid_pixels(image: &RenderImage) -> bool {
    let size = image.size(0);
    let (w, h) = (size.width.0, size.height.0);
    w > 0
        && h > 0
        && w <= 4096
        && h <= 4096
        && image.as_bytes(0).is_some_and(|pixels| {
            pixels.len() == w as usize * h as usize * 4
                && pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
        })
}

fn encode(item: &Artifact) -> Option<Vec<u8>> {
    let mut pixels = None;
    let view = match &item.content {
        Content::Picture(image) => {
            let size = image.size(0);
            pixels = Some(image.as_bytes(0)?);
            View::Picture(size.width.0 as u32, size.height.0 as u32)
        }
        Content::Code(code) => View::Code(code.source.clone(), code.start, code.more),
        Content::Rows(rows) => View::Rows(rows.clone()),
        Content::Wave(points) => View::Wave(points.clone()),
        Content::Model(objects) => View::Model(objects.first()?.geometry.clone()),
        Content::Info(_) => return None,
    };
    let saved = Saved {
        label: item.label.clone(),
        animated: item.animated,
        bytes: item.bytes,
        modified: item.path.as_deref().and_then(timestamp),
        pages: item.pages,
        view,
        alternate: item
            .alternate
            .as_ref()
            .and_then(|objects| objects.first())
            .map(|s| s.geometry.clone()),
    };
    let mut data = serde_json::to_vec(&saved).ok()?;
    data.push(b'\n');
    if let Some(pixels) = pixels {
        data.extend_from_slice(pixels);
    }
    Some(data)
}

fn mesh(geometry: Geometry) -> Option<Arc<[SceneObject]>> {
    let Geometry::Mesh { vertices, indices } = geometry else {
        return None;
    };
    if !(3..=36_000).contains(&vertices.len())
        || !(1..=12_000).contains(&indices.len())
        || vertices
            .iter()
            .flatten()
            .any(|n| !n.is_finite() || n.abs() > 1.01)
        || indices.iter().flatten().any(|i| *i >= vertices.len())
    {
        return None;
    }
    Some(load::model(vertices, indices))
}

fn restore(data: &[u8], path: Option<PathBuf>, name: &str, page: usize) -> Option<Artifact> {
    let end = data.iter().position(|&b| b == b'\n')?;
    if end > 3 * 1024 * 1024 {
        return None;
    }
    let saved: Saved = serde_json::from_slice(&data[..end]).ok()?;
    if saved.pages > 1_000_000 || saved.pages <= page || saved.label.len() > 256 {
        return None;
    }
    let ext = load::extension(Path::new(name));
    let content = match saved.view {
        View::Picture(w, h) if (1..=4096).contains(&w) && (1..=4096).contains(&h) => {
            let raw = &data[end + 1..];
            if raw.len() != w as usize * h as usize * 4 {
                return None;
            }
            let rgba = image::RgbaImage::from_raw(w, h, raw.to_vec())?;
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
            if !valid_pixels(&image) {
                return None;
            }
            Content::Picture(image)
        }
        View::Model(g) => Content::Model(mesh(g)?),
        View::Code(s, start, more)
            if !s.trim().is_empty() && s.len() <= 32_768 && (1..=10_000_000).contains(&start) =>
        {
            load::code(&s, &ext, start, more)
        }
        View::Wave(points)
            if (1..=512).contains(&points.len()) && points.iter().all(|p| p.is_finite()) =>
        {
            Content::Wave(points)
        }
        View::Rows(rows)
            if (1..=7).contains(&rows.len())
                && (2..=8).contains(&rows[0].len())
                && rows
                    .iter()
                    .all(|r| r.len() == rows[0].len() && r.iter().all(|v| v.len() <= 132)) =>
        {
            Content::Rows(rows)
        }
        _ => return None,
    };
    let alternate = match saved.alternate {
        Some(g) => Some(mesh(g)?),
        None => None,
    };
    // The archived frame belongs to the old revision. Opening a completely
    // different file at the same name would be misleading.
    let path = path.filter(|p| {
        saved.modified.is_some()
            && timestamp(p) == saved.modified
            && p.metadata().is_ok_and(|m| m.len() == saved.bytes)
    });
    let original = match &content {
        Content::Picture(image) if !saved.animated => {
            path.as_ref().and_then(|p| load::large_raster(p, image))
        }
        _ => None,
    };
    Some(Artifact {
        storage: if path.is_some() {
            Storage::Saved
        } else {
            Storage::Restored
        },
        animated: saved.animated && path.is_some(),
        path,
        original,
        label: saved.label,
        pages: saved.pages,
        bytes: saved.bytes,
        content,
        alternate,
    })
}

fn with_key<T>(
    request: &Request,
    page: usize,
    dark: bool,
    f: impl FnOnce(&[&str]) -> T,
) -> Option<T> {
    let Request::File { path, poster, line } = request else {
        return None;
    };
    let theme = if load::diagram(path) && !dark {
        "light"
    } else {
        ""
    };
    Some(f(&[
        path,
        poster.as_deref().unwrap_or_default(),
        &line.to_string(),
        &page.to_string(),
        theme,
    ]))
}

pub(super) fn save(
    item: &Artifact,
    archive: &Archive,
    request: &Request,
    page: usize,
    dark: bool,
) -> Storage {
    let Some(bytes) = encode(item) else {
        return Storage::None;
    };
    match with_key(request, page, dark, |key| archive.save(key, &bytes)) {
        Some(Ok(())) => Storage::Saved,
        _ => Storage::Failed,
    }
}

pub(super) fn read(
    request: &Request,
    scope: Option<&Scope>,
    archive: Option<&Archive>,
    page: usize,
    dark: bool,
    renderer: &gpui::SvgRenderer,
) -> Result<Artifact, String> {
    let mut damaged = false;
    if let (Some(archive), Request::File { path, poster, .. }) = (archive, request) {
        monocode_core::visual::validate_file_reference(path)?;
        // An exact page beats a newer file at the same path.
        match with_key(request, page, dark, |key| archive.read(key)) {
            Some(Ok(Some(bytes))) => {
                let original = scope.and_then(|s| s.resolve(path).ok());
                if let Some(mut saved) = restore(&bytes, original, path, page) {
                    if poster.is_some() {
                        saved.original = None;
                    }
                    return Ok(saved);
                }
                damaged = true;
            }
            Some(Err(_)) => damaged = true,
            _ => {}
        }
        if page > 0 || load::diagram(path) {
            // A missing page may only be fetched from the original revision.
            // A saved diagram remains readable after a theme switch offline.
            let alternate_theme = if page == 0 { !dark } else { dark };
            if let Some(Ok(Some(bytes))) =
                with_key(request, 0, alternate_theme, |key| archive.read(key))
            {
                let original = scope.and_then(|s| s.resolve(path).ok());
                if let Some(saved) = restore(&bytes, original, path, 0)
                    && saved.storage == Storage::Restored
                {
                    if page == 0 {
                        return Ok(saved);
                    }
                    return Err("Bu sayfa kaydedilmedi. Kaynak dosya değişti veya silindi.".into());
                }
            }
        }
    }
    let mut file = load::read(request, scope, page, dark, renderer).map_err(|error| {
        if damaged {
            format!("Sohbet kopyası okunamadı. {error}")
        } else {
            error
        }
    })?;
    match &file.content {
        Content::Picture(image) if !valid_pixels(image) => {
            file.content = Content::Info("Görselde görünür piksel yok. Dosyayı kontrol et.".into())
        }
        Content::Code(code) if code.source.trim().is_empty() => {
            file.content = Content::Info("Kesitte görünür metin yok.".into())
        }
        _ => {}
    }
    if let (Some(archive), Request::File { .. }) = (archive, request) {
        file.storage = if damaged {
            Storage::Failed
        } else {
            save(&file, archive, request, page, dark)
        };
    }
    Ok(file)
}
