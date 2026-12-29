use super::*;
use gpui::{AnyElement, ImageSource};
use monocode_core::visual::preview::Archive;
use std::path::PathBuf;

#[derive(Clone)]
pub(crate) struct Attachment {
    name: SharedString,
    path: Option<PathBuf>,
    mime: SharedString,
    image: bool,
    data: Option<Arc<str>>,
}

impl Attachment {
    fn from_value(mut value: serde_json::Value) -> Self {
        let path = value["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let name = value["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| path.as_ref()?.file_name()?.to_str().map(str::to_owned))
            .unwrap_or_else(|| "Image".into());
        let mime = value["mimeType"].as_str().unwrap_or("").to_owned();
        let image = value["kind"] == "image"
            || mime.starts_with("image/")
            || path
                .as_ref()
                .is_some_and(|path| monocode_core::composer::image_mime(path).is_some());
        let data = match value["data"].take() {
            serde_json::Value::String(data) if !data.is_empty() => Some(Arc::from(data)),
            _ => path
                .as_ref()
                .and_then(|path| path.to_str())
                .filter(|path| monocode_core::remote::attachments::is_attachment_source(path))
                .map(Arc::from),
        };
        Self {
            name: name.into(),
            path,
            mime: mime.into(),
            image,
            data,
        }
    }

    pub(super) fn local_path(&self) -> Option<&PathBuf> {
        self.path.as_ref().filter(|path| path.is_absolute())
    }

    /// Everything a chip's size depends on. Embedded image data is skipped:
    /// it can be large, and chips have a fixed size.
    pub(super) fn hash_layout(&self, state: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        (&self.name, &self.path, &self.mime, self.image).hash(state);
    }

    pub(super) fn from_paths(paths: &[PathBuf]) -> Arc<[Self]> {
        let value = monocode_core::transcript::attachments::from_paths(paths);
        value
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .map(Self::from_value)
            .collect()
    }
}

pub(crate) fn message(rows: &[Row], end: usize, text: &str) -> (Option<String>, Arc<[Attachment]>) {
    if let Some(manifest) = rows
        .get(end)
        .filter(|row| row.role == monocode_core::transcript::attachments::ROLE)
    {
        let files: Vec<serde_json::Value> =
            serde_json::from_str(&manifest.text).unwrap_or_default();
        return (
            None,
            files.into_iter().map(Attachment::from_value).collect(),
        );
    }
    let (body, paths) = monocode_core::transcript::attachments::legacy_tail(text);
    (
        (!paths.is_empty()).then(|| body.to_owned()),
        Attachment::from_paths(&paths),
    )
}

/// Where a chip's pixels come from: the transcript's embedded copy, or a file.
#[derive(Clone)]
pub(crate) enum Origin {
    Embedded(Arc<str>),
    Path(PathBuf),
    Stored(PathBuf, Archive),
}

impl Origin {
    fn of(file: &Attachment) -> Option<Self> {
        file.data
            .clone()
            .map(Self::Embedded)
            .or_else(|| file.path.clone().map(Self::Path))
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Embedded(a), Self::Embedded(b)) => {
                Arc::ptr_eq(a, b)
                    || (monocode_core::remote::attachments::is_attachment_source(b) && a == b)
            }
            (Self::Path(a), Self::Path(b)) => a == b,
            (Self::Stored(a, x), Self::Stored(b, y)) => a == b && x == y,
            _ => false,
        }
    }

    fn read(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::Embedded(data) => monocode_core::composer::decode_image_data(data),
            Self::Path(path) => std::fs::read(path).map_err(|error| error.to_string()),
            Self::Stored(..) => Err("Sohbet görseli okunamadı.".into()),
        }
    }
}

/// A chip covers 36px at up to 3x, so it keeps a sprite this tall, never the
/// full image. Opening the lightbox decodes the original separately.
const THUMBNAIL_SIDE: u32 = 108;
/// A chat's sent photo fits a 240px square, kept at 2x.
pub(crate) const PHOTO_SIDE: f32 = 240.;
const PHOTO_PIXELS: u32 = 480;

/// Images are decoded off-thread when their chip is first built. Releasing the
/// entity frees the GPU sprite too; GPUI keeps atlas entries until told.
pub(crate) struct Photo {
    origin: Origin,
    bytes: usize,
    mime: SharedString,
    source: Option<ImageSource>,
    failed: bool,
    proof: crate::visuals::Probe,
    /// Shown whole at its own shape, like a photo in a messaging app, rather
    /// than cropped into a square chip.
    whole: bool,
    /// The decoded sprite's pixel size, which gives a whole photo its shape.
    shape: Option<(u32, u32)>,
}

impl Photo {
    pub(crate) fn new(origin: Origin, mime: SharedString, cx: &mut Context<Self>) -> Self {
        Self::build(origin, mime, false, cx)
    }

    pub(crate) fn whole(origin: Origin, mime: SharedString, cx: &mut Context<Self>) -> Self {
        Self::build(origin, mime, true, cx)
    }

    fn build(origin: Origin, mime: SharedString, whole: bool, cx: &mut Context<Self>) -> Self {
        let format = match mime.as_ref() {
            "image/jpeg" | "image/jpg" => gpui::ImageFormat::Jpeg,
            "image/gif" => gpui::ImageFormat::Gif,
            "image/webp" => gpui::ImageFormat::Webp,
            "image/svg+xml" => gpui::ImageFormat::Svg,
            "image/bmp" => gpui::ImageFormat::Bmp,
            "image/tiff" => gpui::ImageFormat::Tiff,
            _ => gpui::ImageFormat::Png,
        };
        let read = origin.clone();
        let renderer = cx.svg_renderer();
        let work = cx.background_executor().spawn(async move {
            let _permit = crate::visuals::DecodePermit::acquire().await;
            if let Origin::Stored(path, archive) = &read
                && let Some((image, _)) = crate::visuals::stored_photo(path, archive, &renderer)
            {
                let size = image.size(0);
                let (w, h) = (size.width.0 as u32, size.height.0 as u32);
                if let Some(raw) = image.as_bytes(0)
                    && let Some(buffer) =
                        image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w, h, raw)
                {
                    let side = if whole { PHOTO_PIXELS } else { THUMBNAIL_SIDE };
                    if w.max(h) <= side {
                        return Ok(Ok(((w, h), image)));
                    }
                    let scale = side as f32 / w.max(h) as f32;
                    let small = image::imageops::thumbnail(
                        &buffer,
                        ((w as f32 * scale) as u32).max(1),
                        ((h as f32 * scale) as u32).max(1),
                    );
                    return Ok(Ok((
                        small.dimensions(),
                        Arc::new(gpui::RenderImage::new(vec![image::Frame::new(small)])),
                    )));
                }
            }
            let bytes = read.read()?;
            let decoded = if whole {
                monocode_core::composer::fit_bgra(&bytes, PHOTO_PIXELS)
            } else {
                monocode_core::composer::thumbnail_bgra(&bytes, THUMBNAIL_SIDE)
            };
            Ok::<_, String>(match decoded {
                Ok(pixels) => Ok((
                    pixels.dimensions(),
                    Arc::new(gpui::RenderImage::new(vec![image::Frame::new(pixels)])),
                )),
                // SVG and formats the decoder lacks still go through GPUI.
                Err(_) => Err(Arc::new(gpui::Image::from_bytes(format, bytes))),
            })
        });
        cx.spawn(async move |this, cx| {
            let (shape, source) = match work.await {
                Ok(Ok((shape, sprite))) => (Some(shape), Some(ImageSource::Render(sprite))),
                Ok(Err(encoded)) => (None, Some(ImageSource::from(encoded))),
                Err(_) => (None, None),
            };
            let _ = this.update(cx, |this, cx| {
                this.shape = shape;
                this.failed = source.is_none();
                this.source = source;
                cx.notify();
            });
        })
        .detach();
        cx.on_release(|this, cx| {
            if let Some(source) = this.source.take() {
                source.evict(cx);
            }
        })
        .detach();
        Self {
            bytes: match &origin {
                Origin::Embedded(data) => {
                    monocode_core::remote::attachments::attachment_source_size(data)
                        .unwrap_or(data.len())
                }
                Origin::Path(_) | Origin::Stored(_, _) => 0,
            },
            origin,
            mime,
            source: None,
            failed: false,
            proof: Default::default(),
            whole,
            shape: None,
        }
    }

    pub(crate) fn matches(&self, origin: &Origin, mime: &SharedString) -> bool {
        self.origin.same(origin) && &self.mime == mime
    }
}

/// A whole photo's size: its own shape inside the photo square. Formats
/// decoded by GPUI, such as SVG, fill the square.
fn photo_size(shape: Option<(u32, u32)>) -> (f32, f32) {
    match shape {
        Some((w, h)) if w > 0 && h > 0 => {
            let scale = PHOTO_SIDE / w.max(h) as f32;
            ((w as f32 * scale).round(), (h as f32 * scale).round())
        }
        _ => (PHOTO_SIDE, PHOTO_SIDE),
    }
}

impl Render for Photo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.whole {
            // AttachmentChip's `photo`: max-h-60 max-w-60 rounded-2xl.
            let (width, height) = photo_size(self.shape);
            let frame = div()
                .w(px(width))
                .h(px(height))
                .flex_shrink_0()
                .rounded(px(16.))
                .overflow_hidden();
            if self.failed || self.proof.failed() {
                return frame
                    .bg(content(0.06))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(content(0.86))
                    .text_size(px(14.))
                    .child("Görsel açılamadı.")
                    .into_any_element();
            }
            return match &self.source {
                Some(source) => {
                    let element = frame
                        .child(
                            gpui::img(source.clone())
                                .size_full()
                                .rounded(px(16.))
                                .object_fit(gpui::ObjectFit::Contain),
                        )
                        .into_any_element();
                    // Encoded fallbacks load asynchronously inside gpui::img.
                    // Empty placeholders are not a failed decoded frame.
                    if matches!(source, ImageSource::Render(_)) {
                        self.proof.wrap(element)
                    } else {
                        element
                    }
                }
                // Until it decodes, a quiet square holds the photo's place.
                None => frame.bg(content(0.06)).into_any_element(),
            };
        }
        if let Some(source) = &self.source {
            attachment_thumbnail(source.clone())
        } else {
            div()
                .size(px(36.))
                .flex_shrink_0()
                .rounded_lg()
                .bg(content(0.04))
                .flex()
                .items_center()
                .justify_center()
                .child(icon("file", 14.))
                .into_any_element()
        }
    }
}

impl TranscriptView {
    pub(super) fn attachment_row(
        &mut self,
        files: &[Attachment],
        key: &str,
        sent_at: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .gap_1p5()
            .children(files.iter().enumerate().map(|(ix, file)| {
                if file.image {
                    self.image_tile(file, key, ix, false, sent_at, cx)
                        .size(px(36.))
                        .into_any_element()
                } else {
                    let path = file
                        .local_path()
                        .and_then(|p| p.to_str())
                        .map(|path| path.replace('%', "%25").replace('#', "%23"));
                    div()
                        .id(SharedString::from(format!("attached-file-{key}-{ix}")))
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .when_some(path, |d, path| {
                            let keyboard = path.clone();
                            d.role(Role::Button)
                                .focusable()
                                .tab_stop(true)
                                .cursor_pointer()
                                .aria_label(format!("{} dosyasını aç", file.name))
                                .hover(|s| s.bg(content(0.12)))
                                .focus_visible(|s| s.bg(content(0.14)))
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .on_click(move |_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::file_editor::OpenPath(path.clone())),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                })
                                .on_key_down(move |event, window, cx| {
                                    if matches!(
                                        event.keystroke.key.as_str(),
                                        "enter" | "space" | " "
                                    ) {
                                        window.dispatch_action(
                                            Box::new(crate::file_editor::OpenPath(
                                                keyboard.clone(),
                                            )),
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }
                                })
                        })
                        .px_1()
                        .py_1()
                        .rounded_md()
                        .bg(content(0.06))
                        .child(crate::file_icons::file_type_icon(
                            &file.name, false, false, 16.,
                        ))
                        .child(
                            div()
                                .max_w(px(170.))
                                .truncate()
                                .text_size(px(13.))
                                .child(file.name.clone()),
                        )
                        .into_any_element()
                }
            }))
            .into_any_element()
    }

    /// A chat's sent images, shown whole above the bubble like photos
    /// in a messaging app.
    pub(super) fn photo_row(
        &mut self,
        files: &[Attachment],
        key: &str,
        sent_at: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .max_w_full()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap_1p5()
            .children(files.iter().enumerate().map(|(ix, file)| {
                self.image_tile(file, &format!("photo-{key}"), ix, true, sent_at, cx)
                    .rounded(px(16.))
                    .into_any_element()
            }))
            .into_any_element()
    }

    /// An image that opens full screen. Its decoded sprite is cached by `key`
    /// and position, within a bound on how many and how large.
    fn image_tile(
        &mut self,
        file: &Attachment,
        key: &str,
        ix: usize,
        whole: bool,
        sent_at: Option<u64>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let archive = sent_at
            .zip(self.visual_archive.as_ref())
            .filter(|_| {
                file.local_path()
                    .is_some_and(|p| monocode_core::composer::image_mime(p).is_some())
            })
            .map(|(at, dir)| dir.photo(at));
        let photo = if let Some(mut origin) = Origin::of(file) {
            if let (Origin::Path(path), Some(archive)) = (&origin, &archive) {
                origin = Origin::Stored(path.clone(), archive.clone());
            }
            let key = format!("{key}-{ix}");
            let cached = self
                .attachment_images
                .get(&key)
                .filter(|photo| photo.read(cx).matches(&origin, &file.mime))
                .cloned();
            let photo = cached.unwrap_or_else(|| {
                let mime = file.mime.clone();
                let photo = cx.new(|cx| {
                    if whole {
                        Photo::whole(origin, mime, cx)
                    } else {
                        Photo::new(origin, mime, cx)
                    }
                });
                self.attachment_images.insert(key.clone(), photo.clone());
                // Bound decoded image ownership while scrolling long histories.
                while self.attachment_images.len() > 32
                    || self
                        .attachment_images
                        .values()
                        .map(|photo| photo.read(cx).bytes)
                        .sum::<usize>()
                        > 64 * 1024 * 1024
                {
                    let Some(old) = self
                        .attachment_images
                        .keys()
                        .find(|old| **old != key)
                        .cloned()
                    else {
                        break;
                    };
                    self.attachment_images.remove(&old);
                }
                photo
            });
            photo.into_any_element()
        } else {
            icon("file", 16.).into_any_element()
        };
        let source = file
            .data
            .as_ref()
            .map(|data| crate::image_lightbox::Source::Embedded {
                data: data.clone(),
                mime: file.mime.clone(),
            })
            .or_else(|| {
                file.path.clone().map(|path| match archive {
                    Some(archive) => crate::image_lightbox::Source::Stored { path, archive },
                    None => crate::image_lightbox::Source::Path(path),
                })
            });
        let alt = file.name.clone();
        let session = self.visual_session;
        div()
            .id(SharedString::from(format!("attachment-{key}-{ix}")))
            .flex_shrink_0()
            .role(Role::Button)
            .focusable()
            .debug_selector(move || format!("transcript-image-{ix}"))
            .aria_label(format!("{} görselini tam ekran aç", file.name))
            .when_some(source, |d, source| {
                let keyboard = crate::image_lightbox::Open {
                    session,
                    source: source.clone(),
                    alt: alt.clone(),
                };
                d.cursor(gpui::CursorStyle::PointingHand)
                    .tab_stop(true)
                    .focus_visible(|s| s.bg(content(0.14)))
                    .on_key_down(move |event, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            window.dispatch_action(Box::new(keyboard.clone()), cx);
                            cx.stop_propagation();
                        }
                    })
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.dispatch_action(
                            Box::new(crate::image_lightbox::Open {
                                session,
                                source: source.clone(),
                                alt: alt.clone(),
                            }),
                            cx,
                        );
                    })
            })
            .child(photo)
    }
}

/// Splits a chat message's files into the images shown whole above its
/// bubble and the files that stay inside it.
pub(super) fn split_photos(files: &[Attachment]) -> (Vec<Attachment>, Vec<Attachment>) {
    files
        .iter()
        .cloned()
        .partition(|file| file.image && Origin::of(file).is_some())
}

#[cfg(test)]
mod tests {
    #[test]
    fn photos_keep_their_shape_inside_the_photo_square() {
        assert_eq!(super::photo_size(Some((1920, 1080))), (240., 135.));
        assert_eq!(super::photo_size(Some((300, 900))), (80., 240.));
        assert_eq!(super::photo_size(None), (240., 240.));
    }

    #[test]
    fn only_images_with_pixels_leave_the_bubble() {
        let files = [
            serde_json::json!({"kind": "image", "name": "shot.png", "path": "/tmp/shot.png"}),
            serde_json::json!({"kind": "image", "name": "lost.png"}),
            serde_json::json!({"name": "notes.txt", "path": "/tmp/notes.txt"}),
        ]
        .map(super::Attachment::from_value);
        let (photos, rest) = super::split_photos(&files);
        let names = |files: &[super::Attachment]| {
            files.iter().map(|f| f.name.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(names(&photos), ["shot.png"]);
        assert_eq!(names(&rest), ["lost.png", "notes.txt"]);
    }

    use gpui::{
        Context, ImageSource, ImgResourceLoader, IntoElement, Render, Resource, Styled,
        TestAppContext, Window, img, px,
    };

    struct Viewer(ImageSource);

    impl Render for Viewer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            img(self.0.clone()).size(px(2.))
        }
    }

    #[gpui::test]
    fn evicting_a_decoded_source_frees_its_sprite(cx: &mut TestAppContext) {
        let path = std::env::temp_dir().join(format!("photo-evict-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .unwrap();
        let resource = Resource::Path(path.clone().into());
        let source = ImageSource::Resource(resource.clone());
        let (_view, cx) = cx.add_window_view(|_, _| Viewer(source.clone()));
        cx.run_until_parked();
        let image = cx
            .update(|_, cx| cx.fetch_asset::<ImgResourceLoader>(&resource))
            .and_then(Result::ok)
            .expect("the image should have decoded");
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&image)));

        // Views release their images from outside any window update.
        let app: &TestAppContext = cx;
        app.update(|cx| source.evict(cx));
        assert!(!cx.update(|window, _| window.has_image_atlas_entry(&image)));
        assert!(!cx.update(|_, cx| source.is_asset_cached(cx)));
        let _ = std::fs::remove_file(path);
    }
}
