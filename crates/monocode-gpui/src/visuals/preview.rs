//! Render a bounded, read-only view of real work. File data never goes back
//! into a visual program, even when the user opens a larger preview.
use super::*;
use crate::{image_lightbox, syntax::HighlightedDocument};
use gpui::{App, ClipboardItem, HighlightStyle, RenderImage, StyledText, Task, rgb};
use std::{path::PathBuf, sync::Arc};

mod load;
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
struct DecodePermit;
impl DecodePermit {
    async fn acquire() -> Self {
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
struct Artifact {
    path: Option<PathBuf>,
    original: Option<PathBuf>,
    bytes: u64,
    label: String,
    pages: usize,
    content: Content,
}

pub(super) struct Slot {
    request: Request,
    result: Option<Result<Arc<Artifact>, String>>,
    page: usize,
    dark: bool,
    expanded: bool,
    _work: Task<()>,
}

impl Slot {
    fn content(&self) -> Option<&Content> {
        Some(&self.result.as_ref()?.as_ref().ok()?.content)
    }
    pub(super) fn model(&self) -> bool {
        matches!(self.content(), Some(Content::Model(_)))
    }
    pub(super) fn visual(&self) -> bool {
        matches!(
            self.content(),
            Some(Content::Model(_) | Content::Picture(_))
        )
    }
    fn release(&self, cx: &mut App) {
        if let Some(Ok(artifact)) = &self.result
            && let Content::Picture(image) = &artifact.content
        {
            // During rendering the current window is absent from the window map.
            let image = image.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }
}

fn contain(bounds: Bounds<Pixels>, width: i32, height: i32) -> Bounds<Pixels> {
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
            .filter_map(Slot::content)
            .map(Content::bytes)
            .sum()
    }
    pub(super) fn clear_previews(&mut self, cx: &mut App) {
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
        let task_key = key.clone();
        let request_for_job = request.clone();
        let executor = cx.background_executor().clone();
        // Dropping the slot cancels delivery if the row was recycled or changed.
        let work = cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let _permit = DecodePermit::acquire().await;
                    load::read(&request_for_job, scope.as_ref(), page, dark, &renderer)
                })
                .await;
            let _ = this.update(cx, move |this, cx| {
                let available = MAX_RETAINED.saturating_sub(this.retained_previews());
                if let Some(slot) = this.previews.get_mut(&task_key) {
                    slot.result = Some(result.map(|mut file| {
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
        let label = info_line(&file);
        let mut tools = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .min_w_0()
            .w_full();
        let media = match &file.content {
            Content::Picture(image) => {
                let open = image_lightbox::Open {
                    source: file
                        .original
                        .clone()
                        .map(image_lightbox::Source::Path)
                        .unwrap_or_else(|| image_lightbox::Source::Preview(image.clone())),
                    alt: label.clone().into(),
                };
                let frame_id = format!("visual-picture-{key}");
                let keyboard = open.clone();
                let height = stage.height(if self.width.get() < 360. { 200. } else { 286. });
                let raster = image.clone();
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
                                let natural = raster.size(0);
                                let fitted = contain(bounds, natural.width.0, natural.height.0);
                                let _ = window.paint_image(
                                    bounds,
                                    fitted,
                                    gpui::Corners::all(px(8.)),
                                    raster.clone(),
                                    0,
                                    false,
                                );
                            },
                        )
                        .size_full(),
                    )
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(Box::new(open.clone()), cx);
                        cx.stop_propagation()
                    })
                    .on_key_down(move |e, window, cx| {
                        if activated(e) {
                            window.dispatch_action(Box::new(keyboard.clone()), cx);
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
            Content::Rows(rows) => self.node_in(
                &Node::Table {
                    columns: rows[0].clone(),
                    rows: rows[1..].to_vec(),
                },
                format!("{key}/table"),
                stage,
                cx,
            ),
            Content::Wave(peaks) => {
                let bars = peaks
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let h = v.clamp(0.015, 1.) * 134.;
                        visual_rect(i as f32 * 4., (160. - h) / 2., 2.7, h)
                    })
                    .collect();
                drawing(peaks.len() as f32 * 4., 160., bars, stage)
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
                code_block(code, &key, expanded)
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
        };
        if matches!(stage, Stage::Pair | Stage::LinkedPair)
            && !matches!(file.content, Content::Info(_))
        {
            return area
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .min_h(px(stage.height(286.)))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .child(media),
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
            if matches!(file.content, Content::Info(_)) {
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
        color: ThemeColor::Accent,
    }
}

fn code_block(code: &Code, key: &str, expanded: bool) -> AnyElement {
    let count = if expanded { 40 } else { 8 };
    let mut lines = div().min_w_full().flex().flex_col().p_3().gap(px(2.));
    for (i, line) in code.source.lines().take(count).enumerate() {
        let styles = code
            .highlighted
            .as_ref()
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
