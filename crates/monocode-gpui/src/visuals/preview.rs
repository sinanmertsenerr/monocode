//! Render a bounded, read-only view of real work. File data never goes back
//! into a visual program, even when the user opens a larger preview.
use super::*;
use crate::{image_lightbox, syntax::HighlightedDocument};
use gpui::{App, ClipboardItem, HighlightStyle, RenderImage, StyledText, Task, rgb};
use std::{path::PathBuf, sync::Arc};

mod animation;
#[cfg(target_os = "macos")]
mod blender;
#[cfg(target_os = "macos")]
mod live;
mod load;
mod motion;
mod playback;
mod snapshot;
pub(crate) use load::media_extension;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;

// Queue large decodes without occupying every background worker when a
// transcript reveals many high-resolution artifacts at once.
type DecodeQueue = (async_channel::Sender<()>, async_channel::Receiver<()>);
static DECODING: std::sync::LazyLock<DecodeQueue> =
    std::sync::LazyLock::new(|| async_channel::bounded(2));
pub(crate) struct DecodePermit;
impl DecodePermit {
    pub(crate) async fn acquire() -> Self {
        DECODING.0.send(()).await.expect("static receiver");
        Self
    }
}
impl Drop for DecodePermit {
    fn drop(&mut self) {
        let _ = DECODING.1.try_recv();
    }
}

const MAX_RETAINED: usize = 32 * 1024 * 1024;

impl Content {
    fn bytes(&self) -> usize {
        match self {
            Self::Picture(image) => image.as_bytes(0).map_or(0, |b| b.len()),
            Self::Code(code) => code.source.len() * 4,
            Self::Model(objects) => objects
                .iter()
                .map(|object| match &object.geometry {
                    monocode_core::visual::Geometry::Mesh { vertices, indices } => {
                        std::mem::size_of_val(vertices.as_slice())
                            + std::mem::size_of_val(indices.as_slice())
                    }
                    _ => 0,
                })
                .sum(),
            Self::Rows(rows) => rows.iter().flatten().map(String::len).sum(),
            Self::Wave(wave) => std::mem::size_of_val(wave.as_slice()),
            Self::Info(text) => text.len(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Request {
    File {
        path: String,
        poster: Option<String>,
        line: usize,
    },
    Code {
        source: String,
        language: String,
        start: usize,
    },
}

struct Code {
    diff: bool,
    source: String,
    start: usize,
    highlighted: Option<HighlightedDocument>,
    more: bool,
}
enum Content {
    Picture(Arc<RenderImage>),
    Model(Arc<[SceneObject]>),
    Code(Code),
    Rows(Vec<Vec<String>>),
    Wave(Vec<f32>),
    Info(String),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Storage {
    #[default]
    None,
    Saved,
    Restored,
    Failed,
}

struct Artifact {
    storage: Storage,
    animated: bool,
    alternate: Option<Arc<[SceneObject]>>,
    path: Option<PathBuf>,
    original: Option<PathBuf>,
    bytes: u64,
    label: String,
    pages: usize,
    content: Content,
}

/// The manifest grants just this photo. Load thumbnails and the lightbox
/// through the same immutable preview, even if its project is now missing.
pub(crate) fn stored_photo(
    path: &std::path::Path,
    archive: &monocode_core::visual::preview::Archive,
    renderer: &gpui::SvgRenderer,
) -> Option<(Arc<RenderImage>, Option<PathBuf>)> {
    if !path.is_absolute() || monocode_core::composer::image_mime(path).is_none() {
        return None;
    }
    let scope = monocode_core::visual::preview::Scope::photo(path);
    let request = Request::File {
        path: path.to_str()?.into(),
        poster: None,
        line: 1,
    };
    let item = snapshot::read(&request, Some(&scope), Some(archive), 0, true, renderer).ok()?;
    let Content::Picture(image) = item.content else {
        return None;
    };
    Some((image, item.original))
}

pub(crate) fn capture_file(
    file: monocode_core::visual::FileView,
    scope: &monocode_core::visual::preview::Scope,
    archive: &monocode_core::visual::preview::Archive,
    renderer: &gpui::SvgRenderer,
) -> bool {
    let request = Request::File {
        path: file.path,
        poster: file.poster,
        line: file.line,
    };
    snapshot::read(&request, Some(scope), Some(archive), 0, true, renderer)
        .is_ok_and(|item| matches!(item.storage, Storage::Saved | Storage::Restored))
}

impl Artifact {
    fn retained(&self) -> usize {
        self.content.bytes()
            + self
                .alternate
                .as_ref()
                .map_or(0, |m| Content::Model(m.clone()).bytes())
    }
}

pub(super) struct Slot {
    request: Request,
    result: Option<Result<Arc<Artifact>, String>>,
    page: usize,
    dark: bool,
    expanded: bool,
    using_mesh: bool,
    motion: motion::Motion,
    #[cfg(target_os = "macos")]
    live: Option<live::Live>,
    _work: Task<()>,
}

#[derive(Clone)]
pub(super) struct Selection {
    pub(super) raster: Arc<RenderImage>,
    pub(super) frame: usize,
}

impl Selection {
    pub(super) fn image(&self) -> Option<Arc<RenderImage>> {
        // Copy a single BGRA frame only on activation, never in the paint loop.
        if self.raster.frame_count() == 1 {
            return Some(self.raster.clone());
        }
        let bytes = self.raster.as_bytes(self.frame)?;
        let size = self.raster.size(self.frame);
        let frame =
            image::RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes.to_vec())?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(frame)])))
    }
}

impl Slot {
    #[cfg(target_os = "macos")]
    fn player(&self) -> Option<&live::Live> {
        self.live.as_ref().filter(|live| !live.expired())
    }

    pub(super) fn suspend(&mut self) -> bool {
        let changed = self.motion.suspend();
        #[cfg(target_os = "macos")]
        let changed = self.live.take().is_some() || changed;
        changed
    }

    pub(super) fn failed(&self) -> bool {
        if self.motion.error.is_some() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if let Some(live) = self.player() {
            return matches!(live.status(), live::Status::Failed(_));
        }
        #[cfg(target_os = "macos")]
        if let Some(Ok(file)) = &self.result
            && let Some(path) = &file.path
            && (load::play_label(path, file.bytes).is_some()
                || load::blender_source(path, file.bytes))
        {
            return false;
        }
        matches!(self.result, Some(Err(_))) || matches!(self.content(), Some(Content::Info(_)))
    }
    pub(super) fn pending(&self) -> bool {
        if self.motion.loading() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if let Some(live) = self.player() {
            return !live.displayed();
        }
        self.result.is_none() || matches!(self.content(), Some(Content::Info(_)))
    }
    fn content(&self) -> Option<&Content> {
        self.motion
            .picture
            .as_ref()
            .or_else(|| Some(&self.result.as_ref()?.as_ref().ok()?.content))
    }
    pub(super) fn model(&self) -> bool {
        self.using_mesh || matches!(self.content(), Some(Content::Model(_)))
    }
    pub(super) fn visual(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.player().is_some() {
            return false;
        }
        matches!(
            self.content(),
            Some(Content::Model(_) | Content::Picture(_))
        )
    }
    pub(super) fn storage_warning(&self) -> Option<&'static str> {
        match self.result.as_ref()?.as_ref().ok()?.storage {
            Storage::Restored => Some("Sohbetteki kopya · Kaynak silinmiş veya değişmiş"),
            Storage::Failed => Some("Kopya saklanamadı"),
            _ => None,
        }
    }

    pub(super) fn still(&self, node: &Node) -> Option<Arc<RenderImage>> {
        let file = self.result.as_ref()?.as_ref().ok()?;
        // Never compare the moving frame of a clip against a still image.
        if file.animated || self.motion.picture.is_some() {
            return None;
        }
        self.markable(node).map(|selection| selection.raster)
    }

    pub(super) fn markable(&self, node: &Node) -> Option<Selection> {
        let Node::File { path, poster, line } = node else {
            return None;
        };
        let Request::File {
            path: stored,
            poster: cover,
            line: row,
        } = &self.request
        else {
            return None;
        };
        if path != stored
            || cover != poster
            || line != row
            || self.model()
            || !self.visual()
            || (load::diagram(path) && self.dark == crate::theme::is_light())
        {
            return None;
        }
        let Content::Picture(image) = self.content()? else {
            return None;
        };
        Some(Selection {
            raster: image.clone(),
            frame: self.motion.painted.get(),
        })
    }

    fn release(&self, cx: &mut App) {
        self.motion.release(cx);
        if let Some(Ok(artifact)) = &self.result
            && let Content::Picture(image) = &artifact.content
        {
            // During rendering the current window is absent from the window map.
            let image = image.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }
}

pub(super) fn contain(bounds: Bounds<Pixels>, width: i32, height: i32) -> Bounds<Pixels> {
    let scale = (bounds.size.width.as_f32() / width.max(1) as f32)
        .min(bounds.size.height.as_f32() / height.max(1) as f32);
    let fitted = size(px(width as f32 * scale), px(height as f32 * scale));
    let offset = point(
        (bounds.size.width - fitted.width) / 2.,
        (bounds.size.height - fitted.height) / 2.,
    );
    Bounds::new(bounds.origin + offset, fitted)
}

fn info_line(file: &Artifact) -> String {
    let Some(path) = &file.path else {
        return file.label.clone();
    };
    let filename = path.file_name().unwrap_or_default().to_string_lossy();
    let size = match file.bytes {
        n if n >= 1024 * 1024 => format!("{:.1} MB", n as f64 / (1024. * 1024.)),
        n if n >= 1024 => format!("{:.1} KB", n as f64 / 1024.),
        n => format!("{n} B"),
    };
    if file.label.is_empty() {
        format!("{filename} · {size}")
    } else {
        format!("{filename} · {} · {size}", file.label)
    }
}

impl VisualView {
    pub(super) fn retained_previews(&self) -> usize {
        self.previews
            .values()
            .map(|s| {
                s.result
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map_or(0, |f| f.retained())
                    + s.motion.bytes()
            })
            .sum()
    }
    pub(super) fn clear_previews(&mut self, cx: &mut App) {
        self.checks.clear();
        self.deltas.clear();
        for (_, slot) in self.previews.drain() {
            slot.release(cx)
        }
    }
    pub(super) fn retain_previews(&mut self, cx: &mut App) {
        self.previews.retain(|key, slot| {
            let active = self.active.contains(key);
            if !active {
                slot.release(cx)
            }
            active
        });
    }

    fn start_read(&mut self, key: String, request: Request, page: usize, cx: &mut Context<Self>) {
        self.checks.forget(&key);
        if let Some(old) = self.previews.remove(&key) {
            old.release(cx);
        }
        if let Some(old) = self.scene_cache.remove(&key)
            && let Some(c) = old.borrow_mut().as_mut()
        {
            c.release(cx, None);
        }
        self.orbits.remove(&key);
        let renderer = cx.svg_renderer();
        let dark = !crate::theme::is_light();
        let scope = self.scope.clone();
        let archive = self.archive.clone();
        let task_key = key.clone();
        let request_for_job = request.clone();
        let executor = cx.background_executor().clone();
        // Dropping the slot cancels delivery if the row was recycled or changed.
        let work = cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let _permit = DecodePermit::acquire().await;
                    snapshot::read(
                        &request_for_job,
                        scope.as_ref(),
                        archive.as_ref(),
                        page,
                        dark,
                        &renderer,
                    )
                })
                .await;
            let _ = this.update(cx, move |this, cx| {
                let available = MAX_RETAINED.saturating_sub(this.retained_previews());
                if let Some(slot) = this.previews.get_mut(&task_key) {
                    slot.result = Some(result.map(|mut file| {
                        if file.retained() > available {
                            file.alternate = None;
                        }
                        if file.content.bytes() > available {
                            file.content = Content::Info(
                                "Önizleme sınırına ulaşıldı. Dosyayı ayrı açabilirsin.".into(),
                            );
                            file.pages = 1;
                        }
                        Arc::new(file)
                    }));
                    this.changed(cx);
                }
            });
        });
        self.previews.insert(
            key,
            Slot {
                request,
                result: None,
                page,
                dark,
                expanded: false,
                using_mesh: false,
                motion: Default::default(),
                #[cfg(target_os = "macos")]
                live: None,
                _work: work,
            },
        );
    }

    pub(super) fn preview(
        &mut self,
        key: String,
        node: &Node,
        stage: Stage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let request = match node {
            Node::File { path, poster, line } => Request::File {
                path: path.clone(),
                poster: poster.clone(),
                line: *line,
            },
            Node::Code {
                source,
                language,
                start_line,
            } => Request::Code {
                source: source.clone(),
                language: language.clone(),
                start: *start_line,
            },
            _ => unreachable!(),
        };
        let diagram = matches!(&request, Request::File { path, .. } if load::diagram(path));
        if self
            .previews
            .get(&key)
            .is_none_or(|s| s.request != request || (diagram && s.dark == crate::theme::is_light()))
        {
            self.start_read(key.clone(), request, 0, cx);
        }
        #[cfg(target_os = "macos")]
        if let Some(slot) = self.previews.get_mut(&key)
            && slot.motion.refresh_still(cx)
        {
            self.checks.forget(&key);
        }
        let slot = &self.previews[&key];
        let page = slot.page;
        let expanded = slot.expanded;
        let mut area = div().w_full().min_w_0().flex().flex_col().gap_2();
        let Some(result) = slot.result.clone() else {
            return area
                .h(px(136.))
                .justify_center()
                .items_center()
                .text_color(content(0.78))
                .child("Önizleme hazırlanıyor…")
                .into_any_element();
        };
        let file = match result {
            Ok(value) => value,
            Err(reason) => {
                let retry = self.reload(&key, 0, "Yeniden dene", cx);
                return area
                    .child(reason)
                    .child(div().flex().child(retry))
                    .into_any_element();
            }
        };
        let label = match file.storage {
            Storage::Restored => "Sohbetteki kopya · Kaynak silinmiş veya değişmiş".to_owned(),
            Storage::Failed => format!("Kopya saklanamadı · {}", info_line(&file)),
            _ if self.previews[&key].motion.picture.is_some() => file
                .path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.label.clone()),
            _ => info_line(&file),
        };
        let mut tools = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .min_w_0()
            .w_full();
        let (control, live_surface) = self.playback(&key, &file, stage, cx);
        let has_control = control.is_some();
        tools = tools.children(control);
        let alternate = self.previews[&key]
            .using_mesh
            .then(|| file.alternate.clone())
            .flatten()
            .map(Content::Model);
        let proof = self.checks.probe(&key);
        let media = if let Some(live) = live_surface {
            if self.previews[&key].failed() || self.previews[&key].pending() {
                live
            } else {
                proof.wrap(live)
            }
        } else {
            match alternate
                .as_ref()
                .or(self.previews[&key].motion.picture.as_ref())
                .unwrap_or(&file.content)
            {
                Content::Picture(image) => {
                    let motion = &self.previews[&key].motion;
                    let (raster, frame, playing) = motion.raster(image);
                    let painted_frame = motion.painted.clone();
                    let selection = Selection {
                        raster: raster.clone(),
                        frame,
                    };
                    let session = self.session;
                    let original = file
                        .original
                        .clone()
                        .filter(|_| !file.animated && motion.picture.is_none());
                    let alt = SharedString::from(label.clone());
                    let open = move |window: &mut Window, cx: &mut App| {
                        let Some(image) = selection.image() else {
                            return;
                        };
                        let source = match original.clone() {
                            Some(path) => image_lightbox::Source::Original {
                                path,
                                fallback: image,
                            },
                            None => image_lightbox::Source::Preview(image),
                        };
                        window.dispatch_action(
                            Box::new(image_lightbox::Open {
                                session,
                                source,
                                alt: alt.clone(),
                            }),
                            cx,
                        );
                    };
                    let frame_id = format!("visual-picture-{key}");
                    let keyboard = open.clone();
                    let height =
                        self.media_height(stage, if self.width.get() < 360. { 200. } else { 286. });
                    div()
                        .id(SharedString::from(frame_id.clone()))
                        .debug_selector(move || frame_id.clone())
                        .role(Role::Button)
                        .focusable()
                        .tab_stop(true)
                        .aria_label(format!("Tam ekran aç: {label}"))
                        .w_full()
                        .h(px(height))
                        .min_w_0()
                        .overflow_hidden()
                        .rounded_lg()
                        .bg(content(0.045))
                        .border_1()
                        .border_color(content(0.10))
                        .focus_visible(|s| s.border_color(accent_color()))
                        .hover(|s| s.border_color(content(0.46)))
                        .cursor_pointer()
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    let natural = raster.size(frame);
                                    let fitted = contain(bounds, natural.width.0, natural.height.0);
                                    let before = window.painted_primitive_count();
                                    let painted = window
                                        .paint_image(
                                            bounds,
                                            fitted,
                                            gpui::Corners::all(px(8.)),
                                            raster.clone(),
                                            frame,
                                            false,
                                        )
                                        .is_ok();
                                    let visible =
                                        painted && window.painted_primitive_count() > before;
                                    if visible {
                                        painted_frame.set(frame);
                                    }
                                    proof.record(fitted, visible, window);
                                    if playing && visible && window.is_visible() {
                                        window.request_animation_frame();
                                    }
                                },
                            )
                            .size_full(),
                        )
                        .on_click(move |_, window, cx| {
                            open(window, cx);
                            cx.stop_propagation()
                        })
                        .on_key_down(move |e, window, cx| {
                            if activated(e) {
                                keyboard(window, cx);
                                cx.stop_propagation()
                            }
                        })
                        .into_any_element()
                }
                Content::Model(objects) => self.scene(
                    key.clone(),
                    272.,
                    objects.clone(),
                    Camera {
                        eye: [2.4, 1.8, 3.8],
                        ..Camera::default()
                    },
                    stage,
                    cx,
                ),
                Content::Rows(rows) => proof.wrap(self.node_in(
                    &Node::Table {
                        columns: rows[0].clone(),
                        rows: rows[1..].to_vec(),
                    },
                    format!("{key}/table"),
                    stage,
                    cx,
                )),
                Content::Wave(peaks) => {
                    let bars = peaks
                        .iter()
                        .enumerate()
                        .map(|(i, v)| {
                            let h = v.clamp(0.015, 1.) * 134.;
                            visual_rect(i as f32 * 4., (160. - h) / 2., 2.7, h)
                        })
                        .collect();
                    proof.wrap(drawing(
                        peaks.len() as f32 * 4.,
                        160.,
                        bars,
                        stage.height(160.),
                    ))
                }
                Content::Code(code) => {
                    if code.source.lines().count() > 8 {
                        let own = key.clone();
                        tools = tools.child(self.action(
                            format!("preview-more-{key}"),
                            if expanded { "Kısalt" } else { "Daha fazla" },
                            move |this, _, cx| {
                                if let Some(slot) = this.previews.get_mut(&own) {
                                    slot.expanded = !slot.expanded;
                                    this.changed(cx);
                                }
                            },
                            cx,
                        ));
                    }
                    let copy = code.source.clone();
                    tools = tools.child(self.action(
                        format!("preview-copy-{key}"),
                        "Kesiti kopyala",
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        },
                        cx,
                    ));
                    proof.wrap(code_block(code, &key, expanded))
                }
                Content::Info(message) => {
                    let name = file
                        .path
                        .as_deref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("");
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_3()
                        .rounded_lg()
                        .p_4()
                        .bg(content(0.05))
                        .child(crate::file_icons::file_type_icon(name, false, false, 38.))
                        .child(div().min_w_0().flex_1().child(message.clone()))
                        .into_any_element()
                }
            }
        };
        if matches!(stage, Stage::Pair | Stage::LinkedPair)
            && !matches!(file.content, Content::Info(_))
        {
            return area
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .min_h(px(self.media_height(stage, 286.)))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .child(media),
                )
                .when(has_control, |d| d.child(tools))
                .when(
                    matches!(file.storage, Storage::Restored | Storage::Failed),
                    |d| {
                        d.child(
                            div()
                                .text_size(px(13.))
                                .text_color(content(0.84))
                                .child(label),
                        )
                    },
                )
                .into_any_element();
        }
        if file.pages > 1 {
            let mut nav = div().flex().items_center().gap_2().flex_wrap();
            if page > 0 {
                nav = nav.child(self.reload(&key, page - 1, "Önceki", cx));
            }
            nav = nav.child(format!("{} / {}", page + 1, file.pages));
            if page + 1 < file.pages {
                nav = nav.child(self.reload(&key, page + 1, "Sonraki", cx));
            }
            area = area.child(media).child(nav);
        } else {
            area = area.child(media);
        }
        if let Some(path) = &file.path {
            // The editor parses URI fragments and percent escapes in links.
            let mut target = path
                .to_string_lossy()
                .replace('%', "%25")
                .replace('#', "%23");
            if let Request::File { line, .. } = &self.previews[&key].request
                && *line > 1
            {
                target.push_str(&format!(":{line}"));
            }
            let open = self.action(
                format!("preview-open-{key}"),
                load::open_label(path),
                move |_, window, cx| {
                    window.dispatch_action(
                        Box::new(crate::file_editor::OpenPath(target.clone())),
                        cx,
                    );
                },
                cx,
            );
            tools = tools.child(open);
            if !has_control && matches!(file.content, Content::Info(_)) {
                tools = tools.child(self.reload(&key, page, "Yenile", cx));
            }
        }
        area.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w(px(96.))
                        .flex_1()
                        .text_size(px(13.))
                        .text_color(content(0.78))
                        .truncate()
                        .child(label),
                )
                .child(tools.w_auto().max_w_full()),
        )
        .into_any_element()
    }

    fn reload(
        &self,
        key: &str,
        page: usize,
        label: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let own = key.to_owned();
        self.action(
            format!("preview-{key}-page-{page}"),
            label,
            move |this, _, cx| {
                if let Some(slot) = this.previews.get(&own) {
                    this.start_read(own.clone(), slot.request.clone(), page, cx);
                    this.changed(cx);
                }
            },
            cx,
        )
    }
}
fn visual_rect(x: f32, y: f32, width: f32, height: f32) -> Shape {
    Shape::Rect {
        x,
        y,
        width,
        height,
        radius: None,
        color: ThemeColor::Accent,
    }
}

fn code_block(code: &Code, key: &str, expanded: bool) -> AnyElement {
    let count = if expanded { 40 } else { 8 };
    let mut lines = div().min_w_full().flex().flex_col().p_3().gap(px(2.));
    for (i, line) in code.source.lines().take(count).enumerate() {
        let ink = if code.diff && line.starts_with('+') {
            Some(0x82edb3)
        } else if code.diff && line.starts_with('-') {
            Some(0xffaaa7)
        } else {
            None
        };
        let styles = code
            .highlighted
            .as_ref()
            .filter(|_| ink.is_none())
            .and_then(|h| h.lines.get(i))
            .into_iter()
            .flatten()
            .map(|span| {
                (
                    span.range.clone(),
                    HighlightStyle {
                        color: Some(rgb(span.color).into()),
                        ..Default::default()
                    },
                )
            });
        let text = StyledText::new(if line.is_empty() {
            " ".to_string()
        } else {
            line.to_string()
        })
        .with_highlights(styles);
        lines = lines.child(
            div()
                .flex()
                .gap_3()
                .min_w_full()
                .flex_shrink_0()
                .when_some(ink, |d, c| d.text_color(rgb(c)))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(0xaab3c1))
                        .child((code.start + i).to_string()),
                )
                .child(text),
        );
    }
    if code.more || code.source.lines().count() > count {
        lines = lines.child("…");
    }
    div()
        .id(SharedString::from(format!("visual-code-{key}")))
        .w_full()
        .min_w_0()
        .rounded_lg()
        .bg(rgb(0x16191f))
        .text_color(rgb(0xf4f6fa))
        .font_family(crate::fonts::mono())
        .text_size(px(14.))
        .line_height(px(21.))
        .whitespace_nowrap()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .child(lines)
        .into_any_element()
}
