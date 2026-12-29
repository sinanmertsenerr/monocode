//! Visuals are persistent transcript messages with lazily created native views.
use super::*;
use crate::visuals::{VisualChanged, VisualView};
use monocode_core::visual::VisualDocument;

// Each view owns a bounded script interpreter. Long conversations must not
// keep one interpreter alive for every visual that has ever been painted.
const RETAINED_VISUALS: usize = 8;
pub(super) type Publications = HashMap<(usize, String), (usize, Arc<VisualDocument>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MediaRef {
    title: String,
    path: String,
    line: usize,
}

enum Source {
    Automatic(Arc<monocode_core::visual::Node>),
    Narrative(Arc<monocode_core::visual::Node>),
    Program(Arc<VisualDocument>),
    Files(Vec<MediaRef>),
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Narrative(a), Self::Narrative(b)) | (Self::Automatic(a), Self::Automatic(b)) => {
                Arc::ptr_eq(a, b)
                    || serde_json::to_vec(a.as_ref()).ok() == serde_json::to_vec(b.as_ref()).ok()
            }
            (Self::Program(a), Self::Program(b)) => a == b,
            (Self::Files(a), Self::Files(b)) => a == b,
            _ => false,
        }
    }
}

fn media_target(run: &crate::markdown_model::InlineRun) -> bool {
    if run.style.image {
        return true;
    }
    let Some(url) = run.style.link.as_deref() else {
        return false;
    };
    // Existing prose links, including ordinary links to source files, stay links.
    let Some((_, ext)) = url.rsplit_once('.') else {
        return false;
    };
    crate::visuals::media_extension(ext)
}

pub(super) fn dynamic_row(md: &MarkdownRow) -> bool {
    match &md.part {
        Part::Visual { .. } => true,
        Part::Text { runs, heading: 0 } => runs.iter().any(media_target),
        _ => false,
    }
}

/// Group a paragraph of standalone media into a single native comparison.
/// Never fetch a web resource or erase explanatory prose or inline links.
pub(super) fn media_references(md: &MarkdownRow) -> Option<Vec<MediaRef>> {
    let Part::Text { runs, heading: 0 } = &md.part else {
        return None;
    };
    let mut files: Vec<MediaRef> = vec![];
    let mut previous = None;
    for run in runs {
        if run.style.link.is_none() && matches!(run.text.trim(), "" | "·" | "|") {
            continue;
        }
        if !media_target(run) {
            return None;
        }
        let url = run.style.link.as_deref()?;
        if previous == Some(run.style.link_id) {
            files.last_mut()?.title.push_str(&run.text);
            continue;
        }
        let local = url.strip_prefix("file://").unwrap_or(url);
        if (url.starts_with("file://") && !std::path::Path::new(local).is_absolute())
            || local.contains("://")
            || local.starts_with("//")
            || local.starts_with('#')
            || local.split(['/', '\\']).any(|p| p == "..")
            || files.len() >= 8
        {
            return None;
        }
        let (path, location) = crate::file_editor::file_location(url, "");
        monocode_core::visual::validate_file_reference(&path).ok()?;
        previous = Some(run.style.link_id);
        files.push(MediaRef {
            title: run.text.clone(),
            path,
            line: location.map_or(1, |v| v.0.max(1)),
        });
    }
    if files.is_empty()
        || files
            .iter()
            .any(|file| file.title.trim().is_empty() || file.title.len() > 256)
    {
        return None;
    }
    if files.len() > 1 && files.iter().all(|file| file.title == "Üretilen görsel") {
        for (index, file) in files.iter_mut().enumerate() {
            file.title = format!("Görsel {}", index + 1);
        }
    }
    Some(files)
}

/// Standalone files are deliverables even when tool calls follow. Keep the
/// ordinary progress commentary folded. Avoid parsing ordinary turns twice.
pub(super) fn delivered_media(text: &str) -> bool {
    let text = text.trim();
    if !text.starts_with("![") || !text.ends_with(')') || text.len() > 40 * 1024 {
        return false;
    }
    let parsed = crate::markdown_model::parse_full(text);
    !parsed.blocks.is_empty()
        && parsed.blocks.iter().all(|block| {
            let rows = markdown::rows(&block.block);
            !rows.is_empty() && rows.iter().all(|row| media_references(row).is_some())
        })
}

// Reconstruct the visual from a settled turn only. History and live chat use
// the same rules. Never replace or rewrite the provider's answer.
pub(crate) fn story(
    rows: &[Row],
    turn: usize,
    end: usize,
    answer: &str,
) -> Option<monocode_core::visual::Node> {
    let tools = story_tools(rows, turn, end, answer)?;
    automatic::explain(answer, &tools.iter().collect::<Vec<_>>())
}

/// Narrative summaries never reference files and have no archive work. Keep
/// the capture path free of semantic processing and share opt-out checks.
pub(super) fn display_story(
    rows: &[Row],
    turn: usize,
    end: usize,
    answer: &str,
) -> Option<(monocode_core::visual::Node, bool)> {
    let tools = story_tools(rows, turn, end, answer)?;
    automatic::explain(answer, &tools.iter().collect::<Vec<_>>())
        .map(|node| (node, false))
        .or_else(|| VisualView::narrative(answer).map(|node| (node, true)))
}

fn story_tools(rows: &[Row], turn: usize, end: usize, answer: &str) -> Option<Vec<ToolCall>> {
    if turn == 0
        || turn >= end
        || end > rows.len()
        || answer.len() > 64 * 1024
        || answer.trim().is_empty()
        || answer.trim_start().starts_with("```")
        || answer.contains("![")
        || answer.contains("](visual:")
    {
        return None;
    }
    let prompt = rows[..turn]
        .iter()
        .rposition(|row| row.first && row.is_prompt())?;
    if rows[prompt].role != "user" {
        return None;
    }
    let prompt: String = rows[prompt..turn].iter().map(|r| r.text.as_str()).collect();
    let prompt = prompt.trim().replace('İ', "i").to_lowercase();
    if prompt.starts_with('/')
        || [
            "sadece metin",
            "yalnızca metin",
            "salt metin",
            "görsel istemiyorum",
            "görsel kullanma",
            "sadece kod",
            "text only",
            "text-only",
            "no visuals",
            "code only",
        ]
        .iter()
        .any(|term| prompt.contains(term))
    {
        return None;
    }
    let mut tools = Vec::new();
    let mut budget = 2 * 1024 * 1024usize;
    let mut at = turn;
    while at < end {
        let mut next = at + 1;
        while next < end && !rows[next].first {
            next += 1;
        }
        match rows[at].role.as_str() {
            "visual" | "error" => return None,
            "assistant" => {
                if rows[at..next].iter().any(|r| r.text.contains("![")) {
                    return None;
                }
            }
            "tool" => {
                // Tool payloads can be huge. Never scan unrestricted output or
                // infer changes from arbitrary terminal text.
                if tools.len() >= 128 {
                    return None;
                }
                for row in &rows[at..next] {
                    budget = budget.checked_sub(row.text.len())?;
                }
                let json: String = rows[at..next].iter().map(|r| r.text.as_str()).collect();
                if let Ok(call) = serde_json::from_str::<ToolCall>(&json) {
                    if matches!(call.state, ToolState::Running | ToolState::Cancelled) {
                        return None;
                    }
                    tools.push(call);
                }
            }
            _ => {}
        }
        at = next;
    }
    if answer.contains("](") && !file_views(answer).is_empty() {
        return None;
    }
    Some(tools)
}

/// Standalone Markdown deliverables, including images supplied by a provider.
pub(crate) fn file_views(answer: &str) -> Vec<monocode_core::visual::FileView> {
    if answer.len() > 256 * 1024 || !answer.contains("](") {
        return vec![];
    }
    crate::markdown_model::parse_full(answer)
        .blocks
        .iter()
        .flat_map(|b| markdown::rows(&b.block))
        .filter_map(|row| media_references(&row))
        .flatten()
        .take(16)
        .map(|m| monocode_core::visual::FileView {
            path: m.path,
            poster: None,
            line: m.line,
        })
        .collect()
}

impl Source {
    fn view(&self, cx: &mut Context<VisualView>) -> VisualView {
        use monocode_core::visual::{Node, ShowcaseItem};
        match self {
            Self::Program(document) => VisualView::new((**document).clone(), cx),
            Self::Narrative(tree) => {
                let mut view = VisualView::media((**tree).clone(), cx);
                view.set_narrative();
                view
            }
            Self::Automatic(tree) => {
                let mut view = VisualView::media((**tree).clone(), cx);
                if let Node::Showcase { items, .. } = tree.as_ref() {
                    let heading = if items
                        .iter()
                        .all(|item| matches!(item.view, Node::Card { .. }))
                    {
                        "Seçenekler"
                    } else {
                        "Dosya değişiklikleri"
                    };
                    view.set_inline(Some(heading.into()), cx);
                }
                view
            }
            Self::Files(files) => {
                let items = files
                    .iter()
                    .map(|file| ShowcaseItem {
                        title: file.title.clone(),
                        summary: String::new(),
                        view: Node::File {
                            path: file.path.clone(),
                            poster: None,
                            line: file.line,
                        },
                        details: None,
                    })
                    .collect();
                VisualView::media(
                    Node::Showcase {
                        items,
                        selected: 0,
                        compare: files.len() > 1,
                    },
                    cx,
                )
            }
        }
    }
}

pub(super) struct CachedVisual {
    document: Source,
    view: gpui::Entity<VisualView>,
    attached: Arc<[std::path::PathBuf]>,
    media_bytes: std::rc::Rc<std::cell::Cell<usize>>,
    touched: Instant,
    _changes: gpui::Subscription,
}

impl CachedVisual {
    pub(super) fn weight(&self) -> usize {
        let interpreter = if matches!(self.document, Source::Program(_)) {
            monocode_core::visual::MEMORY_LIMIT_BYTES
        } else {
            0
        };
        interpreter.saturating_add(self.media_bytes.get())
    }
}

/// Collects the visual ids an answer places with `![caption](visual:id)`.
pub(crate) fn placements(text: &str, out: &mut HashSet<String>) {
    for (at, _) in text.match_indices("](visual:") {
        let id: String = text[at + 9..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect();
        if !id.is_empty() && text[at + 9 + id.len()..].starts_with(')') {
            out.insert(id);
        }
    }
}

impl TranscriptView {
    pub(crate) fn bind_visual_archive(
        &mut self,
        store: crate::runtime::Database,
        id: i64,
        cx: &mut Context<Self>,
    ) {
        self.visual_session = Some(id);
        let directory = cx.background_executor().spawn(async move {
            let store = crate::runtime::locked(&store).ok()?;
            store.visual_archive(id).ok().flatten()
        });
        cx.spawn(async move |this, cx| {
            let Some(archive) = directory.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.visual_archive = Some(archive);
                this.remeasure_visual_rows();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn suspend_visuals(&self, cx: &mut Context<Self>) {
        for visual in self.visuals.values() {
            visual.view.update(cx, |view, cx| view.suspend(cx));
        }
    }

    pub(crate) fn contains_visual(&self, view: &gpui::Entity<VisualView>) -> bool {
        self.visuals.values().any(|cached| cached.view == *view)
    }

    /// Stops do not necessarily add an error row. Follow a steered turn
    /// back to its root receipt, including after history has been reopened.
    pub(super) fn can_explain(&self, turn: usize) -> bool {
        let Some(rows) = self.source.get(turn..) else {
            return false;
        };
        let end = rows.iter().position(Row::is_prompt);
        if rows.is_empty()
            || (self.streaming && end.is_none())
            || rows[..end.unwrap_or(rows.len())]
                .iter()
                .any(|row| row.role == "error")
        {
            return false;
        }
        let Some(info) = self.turns.get(&turn) else {
            return true;
        };
        let info = info
            .joined_turn
            .and_then(|root| self.turns.get(&root))
            .unwrap_or(info);
        !info.stopped && (info.started_at.is_none() || info.has_duration())
    }

    /// Only the immediate assistant answer may supply narration. Never read
    /// user input, another turn, a tool payload, or arbitrary file contents.
    fn visual_answer(&self, start: usize) -> String {
        let Some(row) = self.source.get(start) else {
            return String::new();
        };
        if !row.first
            || row.role != "assistant"
            || self.reveals.get(&start).is_some_and(PacedText::behind)
            || !self.can_explain(
                self.source[..start]
                    .iter()
                    .rposition(Row::is_prompt)
                    .map_or(0, |i| i + 1),
            )
        {
            return String::new();
        }
        let mut answer = String::new();
        for (i, row) in self.source[start..].iter().enumerate() {
            if i > 0 && (row.first || row.role != "assistant") {
                break;
            }
            // One character of lookahead distinguishes a complete answer from
            // an unfinished sentence, even when the cap falls between rows.
            let left = VisualView::ANSWER_BYTES + 1 - answer.len();
            let take = row.text.ceil_char_boundary(left.min(row.text.len()));
            answer.push_str(&row.text[..take]);
            if answer.len() > VisualView::ANSWER_BYTES {
                break;
            }
        }
        answer
    }

    fn visual_view(
        &mut self,
        message: (usize, usize),
        document: Source,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<VisualView> {
        let unchanged = self
            .visuals
            .get(&message)
            .is_some_and(|cached| cached.document == document);
        if !unchanged {
            self.visuals.remove(&message);
            if self.visuals.len() >= RETAINED_VISUALS
                && let Some(oldest) = self
                    .visuals
                    .iter()
                    .min_by_key(|(_, cached)| cached.touched)
                    .map(|(&key, _)| key)
            {
                self.visuals.remove(&oldest);
            }
            // Use only real manifests preceding this result, never a path
            // written into prompt prose or a message from a future turn.
            let attached = self
                .messages
                .iter()
                .rev()
                .filter(|msg| {
                    msg.start < message.0 && msg.role == "user" && !msg.attachments.is_empty()
                })
                .filter(|msg| {
                    self.source[msg.start + 1..]
                        .iter()
                        .find(|row| row.first)
                        .is_some_and(|row| row.role == monocode_core::transcript::attachments::ROLE)
                })
                .flat_map(|msg| {
                    msg.attachments
                        .iter()
                        .filter_map(attachments::Attachment::local_path)
                })
                .take(128)
                .cloned()
                .collect();
            let view = cx.new(|cx| {
                let mut view = document.view(cx);
                view.session = self.visual_session;
                view
            });
            let changes = cx.subscribe(&view, |this, _, _: &VisualChanged, cx| {
                this.remeasure_visual_rows();
                this.list
                    .remeasure_items(this.footer_ix()..this.footer_ix() + 1);
                cx.notify();
            });
            self.visuals.insert(
                message,
                CachedVisual {
                    document,
                    media_bytes: view.read(cx).media_bytes.clone(),
                    view,
                    attached,
                    touched: Instant::now(),
                    _changes: changes,
                },
            );
        }
        let cached = self.visuals.get_mut(&message).unwrap();
        cached.touched = Instant::now();
        let view = cached.view.clone();
        let base = self.file_link_base.as_deref();
        let archive = self
            .visual_archive
            .as_ref()
            .and_then(|archive| match &cached.document {
                Source::Program(doc) => {
                    Some(archive.visual(&doc.id, self.source.get(message.0)?.sent_at))
                }
                _ => self
                    .source
                    .get(message.0)?
                    .sent_at
                    .map(|at| archive.row(at)),
            });
        view.update(cx, |view, cx| {
            view.set_archive(archive, cx);
            view.set_scope(base, cached.attached.clone(), cx)
        });
        view
    }

    /// A single on-demand slot keeps long prose readable without eagerly
    /// parsing every answer or allocating a new interpreter for a summary.
    pub(super) fn brief_button(
        &self,
        turn: usize,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(("response-brief", turn))
            .debug_selector(|| "response-brief".into())
            .role(Role::Button)
            .aria_label("Kısa özeti odak modunda aç")
            .tab_stop(true)
            .focusable()
            .cursor_pointer()
            .h(px(24.))
            .w(px(46.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_size(px(13.))
            .text_color(content(0.8))
            .focus_visible(|s| s.bg(content(0.16)))
            .hover(|s| s.bg(content(0.09)).text_color(content(1.)))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child("Özet")
            .on_click(cx.listener(move |this, _, window, cx| this.open_brief(turn, window, cx)))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                        this.open_brief(turn, window, cx);
                    }
                }),
            )
    }

    fn open_brief(&mut self, turn: usize, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.visual_session.is_none() || !self.can_explain(turn) {
            return;
        }
        let (rows, _) = self.response_rows(turn);
        let answer = monocode_core::response::final_prose(&rows);
        let tree = Arc::new(VisualView::reading_preview(&answer));
        let view = self.visual_view((turn, usize::MAX), Source::Automatic(tree), cx);
        view.update(cx, |v, cx| v.set_reading(answer, cx));
        // The footer suppresses mouse-down to protect the selection. There
        // may be no focused element yet, so route from this transcript once
        // it is released and the shell can check ownership of the new view.
        if let Some(origin) = self.selection_focus.clone() {
            window.defer(cx, move |window, cx| {
                origin.dispatch_action(&crate::visuals::OpenFocus(view.downgrade()), window, cx);
            });
        }
        cx.stop_propagation();
    }

    fn inline_story(
        &mut self,
        key: (usize, usize),
        source: Source,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let view = self.visual_view(key, source, cx);
        let answer = self.visual_answer(key.0);
        view.update(cx, |view, cx| view.set_answer(answer, cx));
        VisualView::inline_element(view, cx)
    }

    pub(super) fn automatic_row(
        &mut self,
        key: (usize, usize),
        tree: Arc<monocode_core::visual::Node>,
        folds: bool,
        narrative: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let source = if narrative {
            Source::Narrative(tree)
        } else {
            Source::Automatic(tree)
        };
        let expanded = self.expanded.contains(&key.0);
        let toggle = folds.then(|| {
            let label = if expanded {
                "Metni gizle"
            } else {
                "Özgün metni göster"
            };
            div().flex().pt_1().child(
                div()
                    .id(("story-source", key.0))
                    .debug_selector(|| "story-source".into())
                    .role(Role::Button)
                    .aria_label(label)
                    .focusable()
                    .tab_stop(true)
                    .aria_expanded(expanded)
                    .text_size(px(14.))
                    .text_color(content(0.86))
                    .py_1()
                    .px_2()
                    .rounded_md()
                    .focus_visible(|s| s.bg(content(0.12)))
                    .hover(|s| s.bg(content(0.09)))
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle(key.0, cx);
                        cx.stop_propagation();
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            this.toggle(key.0, cx);
                            cx.stop_propagation();
                        }
                    })),
            )
        });
        div()
            .debug_selector(|| "automatic-visual".into())
            .w_full()
            .min_w_0()
            .py_2()
            .child(self.inline_story(key, source, cx))
            .children(toggle)
            .into_any_element()
    }

    pub(super) fn media_row(
        &mut self,
        key: (usize, usize),
        files: Vec<MediaRef>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .w_full()
            .min_w_0()
            .py_2()
            .child(self.inline_story(key, Source::Files(files), cx))
            .into_any_element()
    }

    /// A visual's own row, for one no answer placed in its prose.
    pub(super) fn visual_row(
        &mut self,
        message: usize,
        document: Arc<VisualDocument>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let view = self.visual_view((message, 0), Source::Program(document), cx);
        view.update(cx, |view, cx| {
            view.set_answer(String::new(), cx);
            view.set_inline(None, cx)
        });
        div()
            .w_full()
            .min_w_0()
            .py_3()
            .child(VisualView::inline_element(view, cx))
            .into_any_element()
    }

    /// A placement belongs to the most recent publication *preceding* the
    /// answer. Join storage chunks as an embed can straddle a row boundary.
    pub(super) fn index_placements(&mut self, start: usize) -> bool {
        let start = self
            .source
            .get(start)
            .filter(|r| !r.first)
            .and_then(|_| self.source[..start].iter().rposition(|r| r.first))
            .unwrap_or(start);
        if start == 0 {
            self.published.clear();
        } else {
            self.published.retain(|(answer, _), _| *answer < start);
        }
        let mut at = start;
        while at < self.source.len() {
            if !self.source[at].first || self.source[at].role != "assistant" {
                at += 1;
                continue;
            }
            let mut end = at + 1;
            while end < self.source.len() && !self.source[end].first {
                end += 1;
            }
            if self.source[at..end]
                .iter()
                .any(|row| row.text.contains(']'))
            {
                let text: String = self.source[at..end]
                    .iter()
                    .map(|row| row.text.as_str())
                    .collect();
                let mut ids = HashSet::new();
                placements(&text, &mut ids);
                for id in ids {
                    self.published(&id, at);
                }
            }
            at = end;
        }
        let next = self.published.values().map(|(at, _)| *at).collect();
        let changed = self.placed != next;
        self.placed = next;
        changed
    }

    fn published(&mut self, id: &str, before: usize) -> Option<(usize, Arc<VisualDocument>)> {
        let key = (before, id.to_owned());
        if let Some(found) = self.published.get(&key) {
            return Some(found.clone());
        }
        let mut at = before.min(self.source.len());
        while at > 0 {
            at -= 1;
            if self.source[at].role != "visual" || !self.source[at].first {
                continue;
            }
            let end = (at + 1..self.source.len())
                .find(|&i| self.source[i].first)
                .unwrap_or(self.source.len());
            let text: String = self.source[at..end]
                .iter()
                .map(|r| r.text.as_str())
                .collect();
            if !text.contains(id) {
                continue;
            }
            let Some(document) = serde_json::from_str::<VisualDocument>(&text)
                .ok()
                .filter(|d| d.id == id && d.validate().is_ok())
            else {
                continue;
            };
            let found = (at, Arc::new(document));
            self.published.insert(key, found.clone());
            return Some(found);
        }
        None
    }

    /// `![caption](visual:id)` in an answer: the published visual, in place.
    pub(super) fn placed_visual(
        &mut self,
        id: &str,
        caption: &str,
        before: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some((message, document)) = self.published(id, before) else {
            return div()
                .text_size(px(13.))
                .text_color(content(0.5))
                .child(
                    if caption.is_empty() {
                        "Visual"
                    } else {
                        caption
                    }
                    .to_owned(),
                )
                .into_any_element();
        };
        let view = self.visual_view((message, 0), Source::Program(document), cx);
        let caption = caption.to_owned();
        let answer = self.visual_answer(before);
        view.update(cx, |view, cx| {
            view.set_answer(answer, cx);
            view.set_inline(Some(caption), cx)
        });
        div()
            .w_full()
            .min_w_0()
            .py_2()
            .child(VisualView::inline_element(view, cx))
            .into_any_element()
    }

    /// Rows holding a visual, in its own row or placed in prose, change size
    /// when it does, when an answer places it and when the turn ends.
    pub(super) fn remeasure_visual_rows(&mut self) {
        for ix in 0..self.rows.len() {
            let visual = match &self.rows[ix].body {
                Body::Visual(_) | Body::Automatic { .. } => true,
                Body::Markdown(md) => dynamic_row(md),
                _ => false,
            };
            if visual {
                self.list.remeasure_items(ix..ix + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn row(role: &str, text: String) -> Row {
        Row {
            role: role.into(),
            text,
            first: true,
            sent_at: None,
        }
    }

    fn document(id: &str) -> VisualDocument {
        VisualDocument {
            id: id.into(),
            title: "Interactive result".into(),
            source: "return () => visual.text('Ready');".into(),
        }
    }

    #[gpui::test]
    fn repeated_ids_and_split_placements_do_not_rewrite_old_answers(cx: &mut TestAppContext) {
        let view = cx.new(|_| TranscriptView::new());
        view.update(cx, |view, cx| {
            let doc = |title: &str| {
                let mut doc = document("same");
                doc.title = title.into();
                row("visual", serde_json::to_string(&doc).unwrap())
            };
            let mut tail = row("assistant", "al:same)".into());
            tail.first = false;
            view.replace_history(
                vec![
                    row("user", "1".into()),
                    doc("old"),
                    row("assistant", "![one](visu".into()),
                    tail,
                    row("user", "2".into()),
                    doc("new"),
                    row("assistant", "![two](visual:same)".into()),
                    doc("unplaced"),
                ],
                cx,
            );
            assert_eq!(view.placed, HashSet::from([1, 5]));
            assert_eq!(view.published("same", 6).unwrap().1.title, "new");
            assert_eq!(view.published("same", 2).unwrap().1.title, "old");
            assert!(view.published("same", 1).is_none());
            assert!(
                view.rows
                    .iter()
                    .any(|r| matches!(&r.body,Body::Visual(d) if d.title=="unplaced"))
            );
        });
    }

    #[gpui::test]
    fn automatic_summary_appears_once_at_settle_and_keeps_the_answer(cx: &mut TestAppContext) {
        let view = cx.new(|_| TranscriptView::new());
        let answer = "Seçenekler\n\n- A — Daha sade.\n- B — Daha ayrıntılı.";
        let rows = vec![
            row("user", "Bir fikir ver".into()),
            row("assistant", answer.into()),
        ];
        let count = |v: &TranscriptView| {
            v.rows
                .iter()
                .filter(|r| matches!(r.body, Body::Automatic { .. }))
                .count()
        };
        view.update(cx, |view, cx| {
            view.streaming(true, cx);
            view.patch(0, rows.clone(), cx);
            assert_eq!(count(view), 0);
            view.streaming(false, cx);
            for reveal in view.reveals.values_mut() {
                reveal.settle(Instant::now());
            }
            view.rebuild(0, cx);
            assert_eq!(count(view), 1);
            assert_eq!(view.source[1].text, answer);
            assert!(
                !view
                    .rows
                    .iter()
                    .any(|r| matches!(r.body, Body::Markdown(_)) && r.key == (1, 16))
            );
            view.toggle(1, cx);
            assert!(
                view.rows
                    .iter()
                    .any(|r| matches!(r.body, Body::Markdown(_)) && r.key == (1, 16))
            );
            view.toggle(1, cx);
            view.replace_history(rows.clone(), cx);
            assert_eq!(count(view), 1);
            let mut explicit = rows.clone();
            explicit.insert(
                1,
                row(
                    "visual",
                    serde_json::to_string(&document("manual")).unwrap(),
                ),
            );
            view.replace_history(explicit, cx);
            assert_eq!(count(view), 0);
            let mut only_text = rows;
            only_text[0].text = "SADECE METİN".into();
            view.replace_history(only_text, cx);
            assert_eq!(count(view), 0);
        });
    }

    #[gpui::test]
    fn stopped_or_interrupted_text_never_becomes_a_completed_summary(cx: &mut TestAppContext) {
        let view = cx.new(|_| TranscriptView::new());
        view.update(cx, |view, cx| {
            let rows = vec![
                row("user", "Sonuç ne?".into()),
                row("assistant", "Yayın güvenli".into()),
            ];
            view.streaming(true, cx);
            view.patch(0, rows, cx);
            assert!(view.visual_answer(1).is_empty());
            view.stop_streaming(cx);
            assert!(view.visual_answer(1).is_empty());
            assert!(!view.can_explain(1));
            let receipt = view.turns.get_mut(&1).unwrap();
            receipt.stopped = false;
            receipt.started_at = Some(123);
            receipt.duration_ms = 0;
            receipt.duration_known = false;
            assert!(!view.can_explain(1));
            view.turns.get_mut(&1).unwrap().duration_known = true;
            assert!(view.can_explain(1));
            view.turns.get_mut(&1).unwrap().stopped = true;
            view.source.extend([
                row("user", "Devam et".into()),
                row("assistant", "Yayın güvenli değil.".into()),
            ]);
            view.turns.entry(3).or_default().joined_turn = Some(1);
            assert!(!view.can_explain(3));
            view.turns.remove(&3);
            assert!(view.can_explain(3));
            view.source.push(row("error", "Stopped".into()));
            assert!(!view.can_explain(3));
        });
    }

    #[test]
    fn narrative_comparisons_skip_opt_outs_without_touching_capture() {
        let answer = "İlk seçenek yerel aramayı kullanır. İkinci seçenek uzak dizini tarar.";
        let mut rows = vec![
            row("user", "Arama nerede çalışacak?".into()),
            row("assistant", answer.into()),
        ];
        assert!(story(&rows, 1, 2, answer).is_none());
        assert!(matches!(
            display_story(&rows, 1, 2, answer),
            Some((
                monocode_core::visual::Node::Showcase { compare: true, .. },
                true
            ))
        ));
        for opt_out in ["yalnızca metin", "görsel kullanma", "Code only", "/komut"] {
            rows[0].text = opt_out.into();
            assert!(display_story(&rows, 1, 2, answer).is_none(), "{opt_out}");
        }
        rows[0].text = "Arama".into();
        rows.push(row("visual", "other".into()));
        assert!(display_story(&rows, 1, rows.len(), answer).is_none());
    }

    #[test]
    fn delivered_images_suppress_inferred_duplicates_and_keep_local_paths() {
        let answer = "Seçenekler\n\n- A — Daha sade.\n- B — Daha ayrıntılı.\n\n![A](first.png) ![B](second.png)";
        let rows = vec![
            row("user", "Bir fikir ver".into()),
            row("assistant", answer.into()),
        ];
        assert!(story(&rows, 1, rows.len(), answer).is_none());
        assert_eq!(file_views(answer).len(), 2);
        assert!(file_views("![A](https://example.org/first.png)").is_empty());
    }

    #[gpui::test]
    fn visuals_remain_visible_when_work_is_folded_and_history_is_reloaded(cx: &mut TestAppContext) {
        let view = cx.new(|_| TranscriptView::new());
        let doc = document("plot-1");
        let mut rows = vec![row("user", "Show the results".into())];
        let tool = ToolCall::new("read", "Read");
        rows.push(row("tool", serde_json::to_string(&tool).unwrap()));
        let mut visual = monocode_core::transcript::Transcript::default();
        visual.begin("visual");
        visual.append(&serde_json::to_string(&doc).unwrap());
        rows.extend(visual.rows);
        rows.push(row("assistant", "The results are ready.".into()));
        view.update(cx, |view, cx| {
            view.patch(0, rows.clone(), cx);
            for reveal in view.reveals.values_mut() {
                reveal.settle(Instant::now());
            }
            view.rebuild(0, cx);
            assert!(view.rows.iter().any(|row| {
                matches!(&row.body, Body::Visual(value) if value.id == doc.id) && !row.work
            }));
            view.replace_history(rows, cx);
            assert_eq!(
                view.rows
                    .iter()
                    .filter(|row| matches!(row.body, Body::Visual(_)))
                    .count(),
                1
            );
        });
    }

    #[gpui::test]
    fn malformed_visuals_show_a_readable_error_without_exposing_the_payload(
        cx: &mut TestAppContext,
    ) {
        let view = cx.new(|_| TranscriptView::new());
        view.update(cx, |view, cx| {
            view.patch(0, vec![row("visual", "{malformed".into())], cx);
            assert!(view.rows.iter().any(|row| {
                matches!(&row.body, Body::Plain(text) if text.as_ref() == "This visual could not be loaded.")
            }));
        });
    }

    #[gpui::test]
    fn retained_script_heaps_are_bounded_and_charged_to_history_cache(cx: &mut TestAppContext) {
        let view = cx.new(|_| TranscriptView::new());
        view.update(cx, |view, cx| {
            let initial = view.history_weight();
            for index in 0..RETAINED_VISUALS + 2 {
                let document = Arc::new(document(&format!("visual-{index}")));
                let _ = view.visual_row(index, document, cx);
                assert!(view.visuals.len() <= RETAINED_VISUALS);
            }
            assert_eq!(view.visuals.len(), RETAINED_VISUALS);
            assert!(!view.visuals.contains_key(&(0, 0)));
            assert_eq!(
                view.history_weight() - initial,
                RETAINED_VISUALS * monocode_core::visual::MEMORY_LIMIT_BYTES,
            );
            view.replace_history(Vec::new(), cx);
            assert!(view.visuals.is_empty());
        });
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;
    fn parse(text: &str) -> Option<Vec<MediaRef>> {
        let parsed = crate::markdown_model::parse_full(text);
        let rows = markdown::rows(&parsed.blocks[0].block);
        media_references(&rows[0])
    }

    #[test]
    fn standalone_local_images_become_comparable_without_swallowing_text_or_remote_links() {
        let refs = parse("![Martı](<art/Martı (1) %233.png>)\n![Yıldız](art/star.png)").unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].title, "Martı");
        assert_eq!(refs[0].path, "art/Martı (1) #3.png");
        assert_eq!(refs[1].path, "art/star.png");
        assert_eq!(parse("![](hero.png)").unwrap()[0].title, "hero.png");
        assert_eq!(parse("![Kaynak](src/Main.rs#L42)").unwrap()[0].line, 42);
        assert_eq!(parse("[Bir](a.png) · [İki](b.webp)").unwrap().len(), 2);
        let generated = parse("![Üretilen görsel](<a.png>)\n![Üretilen görsel](<b.png>)").unwrap();
        assert_eq!(generated[1].title, "Görsel 2");
        for ext in [
            "blend", "STL", "gltf", "pages", "heif", "mmd", "CSV", "psd", "tif", "aiff", "mp4",
        ] {
            assert!(parse(&format!("[İncele](demo.{ext})")).is_some(), "{ext}");
        }
        for message in [
            "![URL](https://example.com/demo.png)",
            "![Visual](visual:demo)",
            "[code](src/main.rs)",
            "[file](a.png) ardından açıklama",
            "![remote](remote://host/file.png)",
            "![host](file://host/image.jpg)",
            "![](<../secret.txt>)",
            "![image](data:image/png,AA)",
            "![bad](streamdown:incomplete-link)",
        ] {
            assert!(parse(message).is_none(), "{message}");
        }
    }
}

#[cfg(test)]
mod delivered_files {
    use super::*;
    use gpui::TestAppContext;

    fn row(role: &str, text: &str) -> Row {
        Row {
            role: role.into(),
            text: text.into(),
            first: true,
            sent_at: None,
        }
    }

    #[gpui::test]
    fn a_generated_artifact_remains_visible_when_later_work_folds(cx: &mut TestAppContext) {
        let entity = cx.new(|_| TranscriptView::new());
        let tool = serde_json::to_string(&ToolCall::new("build", "Build")).unwrap();
        let rows = vec![
            row("user", "Bir görsel hazırla."),
            row("assistant", "Dosyaları inceliyorum."),
            row("tool", &tool),
            row("assistant", "![Üretilen görsel](<art/hero.png>)"),
            row("tool", &tool),
            row("assistant", "Sahildeki iz daha belirgin."),
        ];
        entity.update(cx,|view,cx|{
            view.file_link_base=Some(env!("CARGO_MANIFEST_DIR").into());
            view.replace_history(rows,cx);
            for reveal in view.reveals.values_mut(){reveal.settle(Instant::now());}
            view.rebuild(0,cx);
            assert!(view.rows.iter().any(|r|!r.work && matches!(&r.body,Body::Markdown(md) if media_references(md).is_some())));
            assert!(!view.rows.iter().any(|r|matches!(&r.body,Body::Markdown(md) if markdown::row_text(md)=="Dosyaları inceliyorum.")));
        });
    }
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn example_story(name: &str) -> monocode_core::visual::Node {
    let mut call = ToolCall::new("edit-1", "Edit");
    call.state = ToolState::Completed;
    call.input=serde_json::json!({
        "file_path":"src/teslimat.ts","old_string":"const kapasite = 3;","new_string":"const kapasite = 5;"
    }).to_string();
    match name {
        "ideas"=>automatic::explain("İki seçenek\n\n- **Kısa kasa** — Alçak geçitlere sığar.\n- **Yüksek kasa** — Daha büyük paketler taşır.",&[]),
        "results"=>automatic::explain("Kapasite değişti.",&[&call]),
        _=>None,
    }.unwrap()
}
