//! Retain unchanged text-row heights and share probes within each frame.
use super::*;

#[derive(PartialEq)]
struct LayoutStyle {
    text: gpui::TextStyle,
    rem: Pixels,
    scale: f32,
    reduced_motion: bool,
}

#[derive(Default)]
pub(super) struct Measurements {
    diagram_generation: u64,
    style: Option<LayoutStyle>,
    viewport: gpui::Size<Pixels>,
    rows: HashMap<usize, Pixels>,
    /// Bubble widths by message start, with the content they were measured for.
    prompt_widths: HashMap<usize, (u64, Pixels)>,
    retained: HashMap<(usize, usize), RetainedHeight>,
    frame: u64,
    /// Advances on every frame that may have resized rows for reasons their
    /// own content doesn't show: anything but animation steps notified the
    /// transcript or a view inside it, or rows or panels are moving.
    layout_epoch: u64,
    #[cfg(test)]
    pub(super) fresh: usize,
    #[cfg(test)]
    fresh_prompt_widths: usize,
}
struct RetainedHeight {
    height: Pixels,
    row: UiRow,
    after_receipt: bool,
    frame: u64,
    /// The layout epoch it was measured in, for rows whose height also
    /// depends on transcript state; text rows depend on their content alone.
    epoch: Option<u64>,
}

impl Measurements {
    pub(super) fn rows_changed(&mut self) {
        // Prompt widths stay: a rebuilt message checks its fingerprint.
        self.rows.clear();
    }
    /// Heights depend on the viewport. Prompt widths are natural text widths
    /// and the bubble's `max_w` and flex shrinking handle narrow windows.
    fn viewport_changed(&mut self) {
        self.rows.clear();
        self.retained.clear();
    }
    pub(super) fn clear(&mut self) {
        self.viewport_changed();
        self.prompt_widths.clear();
    }
}

pub(super) fn prompt_fingerprint(rows: &[UiRow], attachments: &[attachments::Attachment]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut state = std::collections::hash_map::DefaultHasher::new();
    for row in rows {
        if let Body::Plain(text) = &row.body {
            text.hash(&mut state);
        }
    }
    attachments.len().hash(&mut state);
    for attachment in attachments {
        attachment.hash_layout(&mut state);
    }
    state.finish()
}

/// Shapes a user bubble's text as render lays it out.
pub(super) fn shape_prompt(
    text: SharedString,
    wrap_width: Option<Pixels>,
    window: &Window,
) -> impl Iterator<Item = gpui::WrappedLine> {
    // The transcript inherits the shell's UI font; the bubble sets it too.
    let run = gpui::TextRun {
        len: text.len(),
        font: gpui::font(crate::fonts::UI),
        color: Default::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_text(text, PROMPT_TEXT_SIZE, &[run], wrap_width, None)
        .unwrap_or_default()
        .into_iter()
}

fn prompt_bubble_width(widths: impl Iterator<Item = Pixels>) -> Pixels {
    // Match StyledText's intrinsic measurement. Without rounding up, adding
    // then subtracting the padding can leave less room than the widest line.
    // The minimum also leaves room for the disclosure on a blank last chunk.
    // Text at least as wide as the cap renders exactly as the cap does, so
    // stop shaping there: pasted logs and code usually reach it at once.
    let cap = PROMPT_BUBBLE_MAX - PROMPT_PAD_X;
    let mut widest = PROMPT_DISCLOSURE_MIN;
    for width in widths {
        widest = widest.max(width);
        if widest >= cap {
            return PROMPT_BUBBLE_MAX;
        }
    }
    (widest.ceil() + PROMPT_PAD_X).min(PROMPT_BUBBLE_MAX)
}

impl TranscriptView {
    /// Virtualized chunks share one bubble width, even when only a narrow
    /// continuation is on screen. Single-row prompts keep their natural layout.
    pub(super) fn split_prompt_width(&mut self, ix: usize, window: &Window) -> Option<Pixels> {
        let row = &self.rows[ix];
        let message = &self.messages[row.message];
        if !self.chat_layout || message.role != "user" || (row.first && row.last) {
            return None;
        }
        let fingerprint = message.prompt_fingerprint;
        if let Some((cached, width)) = self.measurements.prompt_widths.get(&message.start)
            && *cached == fingerprint
        {
            return Some(*width);
        }
        let width = if message.attachments.is_empty() {
            prompt_bubble_width(
                self.rows[message.display_start..]
                    .iter()
                    .take_while(|other| other.message == row.message)
                    .filter_map(|other| match &other.body {
                        Body::Plain(text) => Some(text.clone()),
                        _ => None,
                    })
                    .flat_map(|text| shape_prompt(text, None, window))
                    .map(|line| line.width()),
            )
        } else {
            // Attachment chips wrap inside the same column as every text chunk.
            PROMPT_BUBBLE_MAX
        };
        if self.measurements.prompt_widths.len() >= 256 {
            self.measurements.prompt_widths.clear();
        }
        #[cfg(test)]
        {
            self.measurements.fresh_prompt_widths += 1;
        }
        self.measurements
            .prompt_widths
            .insert(message.start, (fingerprint, width));
        Some(width)
    }

    pub(super) fn begin_measurements(&mut self, window: &Window, cx: &Context<Self>) {
        let generation = markdown::mermaid::generation(cx);
        if self.measurements.diagram_generation != generation {
            self.measurements.diagram_generation = generation;
            self.measurements.retained.retain(|_, entry| {
                !matches!(&entry.row.body, Body::Markdown(md) if matches!(md.part, markdown::Part::Mermaid { .. }))
            });
            for (ix, row) in self.rows.iter().enumerate() {
                if matches!(&row.body, Body::Markdown(md) if matches!(md.part, markdown::Part::Mermaid { .. }))
                {
                    self.list.remeasure_items(ix..ix + 1);
                }
            }
        }
        let style = LayoutStyle {
            text: window.text_style(),
            rem: window.rem_size(),
            scale: window.scale_factor(),
            reduced_motion: cx.reduce_motion(),
        };
        if self.measurements.style.as_ref() != Some(&style) {
            // GPUI retains measured item heights independently of text styling.
            self.list.remeasure_items(0..self.list.item_count());
            self.phase_layouts.clear();
            self.measurements.style = Some(style);
            self.measurements.clear();
        }
        if self.measurements.viewport != self.viewport.size {
            self.measurements.viewport_changed();
            self.measurements.viewport = self.viewport.size;
        }
        self.measurements.rows.clear();
        if window.view_layout_dirty(cx.entity_id())
            || !self.motions.is_empty()
            || self.agent_panels.animating()
        {
            self.measurements.layout_epoch = self.measurements.layout_epoch.wrapping_add(1);
        }
        let motions = &self.motions;
        let previous = self.measurements.frame;
        self.measurements.frame = previous.wrapping_add(1);
        self.measurements
            .retained
            .retain(|key, entry| entry.frame == previous && !motions.contains_key(key));
    }

    pub(super) fn measure_row_height(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pixels {
        // The viewport probe can discover a resize after render's follow pass.
        if self.measurements.viewport != self.viewport.size {
            self.measurements.viewport_changed();
            self.measurements.viewport = self.viewport.size;
        }
        if let Some(height) = self.measurements.rows.get(&ix) {
            return *height;
        }
        let key = self.rows[ix].key;
        let retention = retention(
            &self.rows[ix],
            &self.messages,
            &self.motions,
            &self.windowed_phases,
        );
        let stable = retention.is_some();
        let epoch = self.measurements.layout_epoch;
        let after_receipt = after_receipt(&self.rows, &self.messages, ix);
        if stable
            && let Some(retained) = self.measurements.retained.get_mut(&key)
            && same_row(&retained.row, &self.rows[ix])
            && retained.after_receipt == after_receipt
            && retained.epoch.is_none_or(|at| at == epoch)
        {
            retained.frame = self.measurements.frame;
            let height = retained.height;
            self.measurements.rows.insert(ix, height);
            if verify_heights() {
                self.verify_height(ix, height, window, cx);
            }
            return height;
        }
        let started = Instant::now();
        let kind = match (&self.rows[ix].body, retention) {
            (_, None) if self.motions.contains_key(&key) => "measure:moving",
            (Body::Markdown(_), _) => "measure:markdown",
            (Body::Tool { .. }, _) => "measure:tool",
            (Body::Phase { .. }, _) => "measure:phase",
            (Body::Plain(_), _) => "measure:plain",
            (Body::Actions { .. }, _) => "measure:actions",
            (Body::WorkLine { .. }, _) => "measure:workline",
            (Body::Reasoning, _) => "measure:reasoning",
            _ => "measure:other",
        };
        let mut row = self.row(ix, window, cx);
        let height = row
            .layout_as_root(
                size(
                    AvailableSpace::Definite(self.viewport.size.width),
                    AvailableSpace::MinContent,
                ),
                window,
                cx,
            )
            .height;
        gpui::frame_stats::add(kind, started.elapsed().as_micros() as u32);
        #[cfg(test)]
        {
            self.measurements.fresh += 1;
        }
        self.measurements.rows.insert(ix, height);
        if stable {
            if self.measurements.retained.len() >= 256
                && !self.measurements.retained.contains_key(&key)
            {
                // This is a viewport/follow working set, never a history cache.
                self.measurements.retained.clear();
            }
            self.measurements.retained.insert(
                key,
                RetainedHeight {
                    height,
                    row: self.rows[ix].clone(),
                    after_receipt,
                    frame: self.measurements.frame,
                    epoch: (retention == Some(Retention::Epoch)).then_some(epoch),
                },
            );
        }
        height
    }
}

/// How long a row's measured height can be reused.
#[derive(Clone, Copy, PartialEq)]
enum Retention {
    /// While its content is unchanged.
    Content,
    /// While its content is unchanged, within one layout epoch.
    Epoch,
}

/// How a row's measured height can be reused, if at all.
fn retention(
    row: &UiRow,
    messages: &[Message],
    motions: &HashMap<(usize, usize), Motion>,
    windowed: &HashSet<usize>,
) -> Option<Retention> {
    // Attachments and moving rows resize without a source patch. Drafts and
    // queued messages have no message.
    let message = messages.get(row.message)?;
    if motions.contains_key(&row.key) || !message.attachments.is_empty() {
        return None;
    }
    // A live phase's window draws its rows, so their heights follow the window.
    if row
        .phase_group()
        .is_some_and(|group| windowed.contains(&group))
    {
        return None;
    }
    match &row.body {
        // Media and visual controls change height without a Markdown edit.
        Body::Markdown(md) if visuals::dynamic_row(md) => None,
        Body::Markdown(_) if !row.in_phase() => Some(Retention::Content),
        // Prompt link chips read a process-wide GitHub metadata cache that can
        // resolve from another session without notifying this transcript.
        Body::Plain(_) if message.user_link.is_none() => Some(Retention::Epoch),
        // Disclosures, panels and child views resize these without a source
        // patch, and every such change notifies the transcript.
        Body::Markdown(_) | Body::Tool { .. } | Body::Reasoning => Some(Retention::Epoch),
        Body::Phase { group, .. } if !windowed.contains(group) => Some(Retention::Epoch),
        _ => None,
    }
}

/// `same_layout`, extended to the rows `retention` keeps within an epoch.
fn same_row(a: &UiRow, b: &UiRow) -> bool {
    if same_layout(a, b) {
        return true;
    }
    a.key == b.key
        && a.first == b.first
        && a.last == b.last
        && a.work == b.work
        && a.work_tail == b.work_tail
        && a.thought_phase == b.thought_phase
        && match (&a.body, &b.body) {
            (
                Body::Tool {
                    call,
                    group,
                    tail,
                    live,
                },
                Body::Tool {
                    call: other_call,
                    group: other_group,
                    tail: other_tail,
                    live: other_live,
                },
            ) => {
                call == other_call
                    && group == other_group
                    && tail == other_tail
                    && live == other_live
            }
            (Body::Plain(text), Body::Plain(other)) => text == other,
            (Body::Reasoning, Body::Reasoning) => true,
            (
                Body::Phase {
                    title,
                    group,
                    icon,
                    active,
                },
                Body::Phase {
                    title: other_title,
                    group: other_group,
                    icon: other_icon,
                    active: other_active,
                },
            ) => {
                title == other_title
                    && group == other_group
                    && icon == other_icon
                    && active == other_active
            }
            _ => false,
        }
}

/// `MONOCODE_VERIFY_ROW_HEIGHTS=1` re-measures every reused row height and
/// reports any that changed, to check that nothing resizes rows unnoticed.
fn verify_heights() -> bool {
    static VERIFY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VERIFY.get_or_init(|| std::env::var_os("MONOCODE_VERIFY_ROW_HEIGHTS").is_some())
}

impl TranscriptView {
    fn verify_height(
        &mut self,
        ix: usize,
        retained: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut row = self.row(ix, window, cx);
        let fresh = row
            .layout_as_root(
                size(
                    AvailableSpace::Definite(self.viewport.size.width),
                    AvailableSpace::MinContent,
                ),
                window,
                cx,
            )
            .height;
        if (fresh - retained).abs() > px(0.5) {
            eprintln!(
                "monocode: row {:?} reused height {retained:?} but measures {fresh:?}",
                self.rows[ix].key
            );
        }
    }
}

pub(super) fn after_receipt(rows: &[UiRow], messages: &[Message], ix: usize) -> bool {
    messages
        .get(rows[ix].message)
        .is_some_and(|message| message.under_line)
        || (ix > 0 && matches!(rows[ix - 1].body, Body::WorkLine { .. }))
}

pub(super) fn same_layout(a: &UiRow, b: &UiRow) -> bool {
    a.key == b.key
        && a.first == b.first
        && a.last == b.last
        && a.work == b.work
        && a.work_tail == b.work_tail
        && a.thought_phase == b.thought_phase
        && match (&a.body, &b.body) {
            (Body::Markdown(a), Body::Markdown(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, Render, TestAppContext, WindowBounds, WindowOptions, point};
    use std::{cell::RefCell, rc::Rc, time::Duration};

    type Probe = Box<dyn FnOnce(&mut TranscriptView, &mut Window, &mut Context<TranscriptView>)>;

    struct Fixture {
        transcript: Entity<TranscriptView>,
        probe: Option<Probe>,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let transcript = self.transcript.clone();
            let probe = self.probe.take();
            div()
                .relative()
                .size_full()
                .child(self.transcript.clone())
                .child(
                    canvas(
                        move |_, window, cx| {
                            if let Some(probe) = probe {
                                transcript.update(cx, |view, cx| probe(view, window, cx));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
        }
    }

    fn row(role: &str, text: &str) -> Row {
        Row {
            role: role.into(),
            text: text.into(),
            first: true,
            sent_at: None,
        }
    }

    fn chat(cx: &mut TestAppContext) -> gpui::WindowHandle<Fixture> {
        fixture(cx, false)
    }

    fn fixture(cx: &mut TestAppContext, mono: bool) -> gpui::WindowHandle<Fixture> {
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(900.), px(600.)),
                    ))),
                    ..Default::default()
                },
                |_, cx| {
                    let transcript = cx.new(|cx| {
                        let mut view = TranscriptView::new();
                        if mono {
                            view.mono_mode("cat", 0xe86b5f, "MonoCat");
                        }
                        view.visible = false;
                        view.streaming = true;
                        view.smooth_reveal = false;
                        view.patch(
                            0,
                            vec![row("user", "Question"), row("assistant", "A short answer.")],
                            cx,
                        );
                        view.visible = true;
                        view
                    });
                    cx.new(|_| Fixture {
                        transcript,
                        probe: None,
                    })
                },
            )
            .unwrap()
        });
        render(window, cx);
        render(window, cx);
        window
    }

    fn render(window: gpui::WindowHandle<Fixture>, cx: &mut TestAppContext) {
        window.update(cx, |_, _, cx| cx.notify()).unwrap();
        cx.refresh().unwrap();
        cx.run_until_parked();
    }

    // GPUI layout must run in a real draw phase, rather than an update handler.
    fn probe<R: 'static>(
        window: gpui::WindowHandle<Fixture>,
        cx: &mut TestAppContext,
        inspect: impl FnOnce(&mut TranscriptView, &mut Window, &mut Context<TranscriptView>) -> R
        + 'static,
    ) -> R {
        let result = Rc::new(RefCell::new(None));
        let output = result.clone();
        window
            .update(cx, |fixture, _, cx| {
                fixture.probe = Some(Box::new(move |view, window, cx| {
                    *output.borrow_mut() = Some(inspect(view, window, cx));
                }));
                cx.notify();
            })
            .unwrap();
        render(window, cx);

        result.borrow_mut().take().expect("the layout probe ran")
    }

    fn answer(view: &TranscriptView) -> usize {
        view.rows
            .iter()
            .position(|row| matches!(row.body, Body::Markdown(_)))
            .unwrap()
    }

    #[test]
    fn prompt_padding_does_not_shorten_fractional_text_widths() {
        // These advances straddle an f32 precision boundary after padding is
        // added. The old calculation makes the available text width smaller.
        for base in [104_f32, 232., 488.] {
            let text = px(f32::from_bits(base.to_bits() + 1));
            assert!((text + px(24.)) - px(24.) < text);
            let bubble = prompt_bubble_width([px(40.), text, px(60.)].into_iter());
            assert!(bubble - px(24.) >= text, "the widest line must still fit");
        }
    }

    #[test]
    fn prompt_width_stops_measuring_at_the_bubble_cap() {
        let past_cap = std::iter::from_fn(|| -> Option<Pixels> { panic!("measured past the cap") });
        let lines = [px(100.), PROMPT_BUBBLE_MAX - PROMPT_PAD_X].into_iter();
        assert_eq!(
            prompt_bubble_width(lines.chain(past_cap)),
            PROMPT_BUBBLE_MAX
        );
        assert_eq!(
            prompt_bubble_width([px(551.5)].into_iter()),
            PROMPT_BUBBLE_MAX
        );
        assert_eq!(prompt_bubble_width([px(400.2)].into_iter()), px(425.));
        assert_eq!(
            prompt_bubble_width([px(10.)].into_iter()),
            PROMPT_DISCLOSURE_MIN + PROMPT_PAD_X
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shared_prompt_width_keeps_real_font_lines_unwrapped() {
        let system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(Arc::new(
            gpui_apple::AppleTextSystem::new(),
        ))));
        for family in [".AppleSystemUIFont", "Helvetica", "Times New Roman"] {
            let (mut fitted, mut capped) = (0, 0);
            for count in 1..40 {
                let text: SharedString = format!("{} final word", "iW ".repeat(count)).into();
                let run = gpui::TextRun {
                    len: text.len(),
                    font: gpui::font(family),
                    color: Default::default(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let natural = system
                    .shape_text(
                        text.clone(),
                        PROMPT_TEXT_SIZE,
                        std::slice::from_ref(&run),
                        None,
                        None,
                    )
                    .unwrap();
                let widest = natural
                    .iter()
                    .map(|line| line.width())
                    .fold(px(0.), Pixels::max);
                let width = prompt_bubble_width(natural.iter().map(|line| line.width()));
                if widest >= PROMPT_BUBBLE_MAX - PROMPT_PAD_X {
                    // A capped bubble wraps its widest line, as render does.
                    assert_eq!(width, PROMPT_BUBBLE_MAX, "{family}, {count}");
                    capped += 1;
                    continue;
                }
                let wrapped = system
                    .shape_text(
                        text,
                        PROMPT_TEXT_SIZE,
                        &[run],
                        Some(width - PROMPT_PAD_X),
                        None,
                    )
                    .unwrap();
                assert!(
                    wrapped.iter().all(|line| line.wrap_boundaries.is_empty()),
                    "the widest line must not acquire another line: {family}, {count}"
                );
                fitted += 1;
            }
            assert!(fitted > 0 && capped > 0, "both paths ran for {family}");
        }
    }

    #[gpui::test]
    fn prompt_widths_survive_streaming_suffix_updates_and_refresh_after_edits(
        cx: &mut TestAppContext,
    ) {
        let window = chat(cx);
        probe(window, cx, |view, window, cx| {
            view.visible = false;
            let mut transcript = monocode_core::transcript::Transcript::default();
            transcript.begin("user");
            transcript.append(&"An earlier prompt\n".repeat(13));
            transcript.begin("assistant");
            transcript.append("An earlier answer");
            let prompt = transcript.begin("user");
            transcript.append(&format!(
                "A wide prompt line for measurement\n{}",
                "x\n".repeat(512)
            ));
            let assistant = transcript.begin("assistant");
            transcript.append("Answer");
            view.expanded_prompts.insert(0);
            view.expanded_prompts.insert(prompt);
            view.patch(0, transcript.rows, cx);
            view.begin_measurements(window, cx);
            let prefix_width = view.split_prompt_width(0, window).unwrap();
            let tail = view
                .rows
                .iter()
                .position(|row| view.messages[row.message].start == prompt && row.last)
                .unwrap();
            let width = view.split_prompt_width(tail, window).unwrap();
            let fresh = view.measurements.fresh_prompt_widths;
            for i in 0..10 {
                // More than one draw may separate streaming source patches.
                for _ in 0..3 {
                    view.begin_measurements(window, cx);
                }
                view.patch(
                    assistant,
                    vec![row("assistant", &format!("Answer {i}"))],
                    cx,
                );
                assert_eq!(view.split_prompt_width(tail, window), Some(width));
                assert_eq!(
                    view.measurements.fresh_prompt_widths, fresh,
                    "an unchanged, expanded prompt must not be measured again"
                );
            }
            // A continuation edit must invalidate the opening message's key,
            // even though the supplied source row is not its first row.
            let mut edited = view.source[prompt + 1].clone();
            assert!(!edited.first);
            edited.text = "A longer replacement line ".repeat(20);
            view.patch(prompt + 1, vec![edited], cx);
            assert!(view.split_prompt_width(tail, window).unwrap() > width);
            assert_eq!(view.split_prompt_width(0, window), Some(prefix_width));
            assert_eq!(view.measurements.fresh_prompt_widths, fresh + 1);

            window.set_rem_size(window.rem_size() + px(1.));
            view.begin_measurements(window, cx);
            assert!(
                view.measurements.prompt_widths.is_empty(),
                "style changes must still invalidate all prompt widths"
            );
            view.split_prompt_width(tail, window).unwrap();
            assert_eq!(view.measurements.fresh_prompt_widths, fresh + 2);
        });
    }

    fn prompt_tail(view: &TranscriptView, prompt: usize) -> usize {
        view.rows
            .iter()
            .position(|row| view.messages[row.message].start == prompt && row.last)
            .unwrap()
    }

    #[gpui::test]
    fn mono_prompt_widths_survive_streaming_replies_and_refresh_with_attachments(
        cx: &mut TestAppContext,
    ) {
        let window = fixture(cx, true);
        probe(window, cx, |view, window, cx| {
            assert!(view.mono && view.chat_layout);
            view.visible = false;
            let mut transcript = monocode_core::transcript::Transcript::default();
            let prompt = transcript.begin("user");
            transcript.append(&format!(
                "A wide prompt line for measurement\n{}",
                "x\n".repeat(64)
            ));
            let assistant = transcript.begin("assistant");
            transcript.append("Answer");
            view.expanded_prompts.insert(prompt);
            view.patch(0, transcript.rows, cx);
            view.begin_measurements(window, cx);
            let width = view
                .split_prompt_width(prompt_tail(view, prompt), window)
                .unwrap();
            let fresh = view.measurements.fresh_prompt_widths;
            for i in 0..10 {
                for _ in 0..3 {
                    view.begin_measurements(window, cx);
                }
                // Mono rebuilds the whole group, from the prompt that opens it.
                view.patch(
                    assistant,
                    vec![row("assistant", &format!("Answer {i}"))],
                    cx,
                );
                let tail = prompt_tail(view, prompt);
                assert_eq!(view.split_prompt_width(tail, window), Some(width));
                assert_eq!(
                    view.measurements.fresh_prompt_widths, fresh,
                    "a streaming reply must not measure its prompt again"
                );
            }
            // The manifest after a prompt changes its attachments, not its text.
            let manifest = Row {
                role: monocode_core::transcript::attachments::ROLE.into(),
                text: monocode_core::transcript::attachments::from_paths(&[
                    std::path::PathBuf::from("/tmp/notes.txt"),
                ])
                .to_string(),
                first: true,
                sent_at: None,
            };
            view.patch(assistant, vec![manifest, row("assistant", "Answer")], cx);
            assert!(
                !view.messages[view.rows[prompt_tail(view, prompt)].message]
                    .attachments
                    .is_empty()
            );
            let tail = prompt_tail(view, prompt);
            assert_eq!(
                view.split_prompt_width(tail, window),
                Some(PROMPT_BUBBLE_MAX)
            );
            assert_eq!(view.measurements.fresh_prompt_widths, fresh + 1);
        });
    }

    #[gpui::test]
    fn prompt_widths_survive_viewport_resizes(cx: &mut TestAppContext) {
        let window = chat(cx);
        let (prompt, width, viewport, fresh) = probe(window, cx, |view, window, cx| {
            let mut transcript = monocode_core::transcript::Transcript::default();
            let prompt = transcript.begin("user");
            transcript.append(&format!("A wide prompt line\n{}", "x\n".repeat(24)));
            transcript.begin("assistant");
            transcript.append("Answer");
            view.expanded_prompts.insert(prompt);
            view.patch(0, transcript.rows, cx);
            view.begin_measurements(window, cx);
            let width = view
                .split_prompt_width(prompt_tail(view, prompt), window)
                .unwrap();
            (
                prompt,
                width,
                view.viewport.size,
                view.measurements.fresh_prompt_widths,
            )
        });
        for width in [600., 400., 900.] {
            cx.simulate_window_resize(window.into(), size(px(width), px(600.)));
            render(window, cx);
            render(window, cx);
        }
        cx.simulate_window_resize(window.into(), size(px(500.), px(600.)));
        render(window, cx);
        probe(window, cx, move |view, window, cx| {
            view.begin_measurements(window, cx);
            assert_ne!(view.viewport.size, viewport, "the viewport resized");
            assert_eq!(view.measurements.viewport, view.viewport.size);
            let tail = prompt_tail(view, prompt);
            assert_eq!(view.split_prompt_width(tail, window), Some(width));
            assert_eq!(
                view.measurements.fresh_prompt_widths, fresh,
                "a resize must not measure prompt widths again"
            );
        });
    }

    #[gpui::test]
    fn retained_row_measurements_skip_unchanged_layout_and_match_fresh_heights(
        cx: &mut TestAppContext,
    ) {
        let window = chat(cx);
        probe(window, cx, |view, window, cx| {
            let ix = answer(view);
            let scroll = view.list.logical_scroll_top();
            view.begin_measurements(window, cx);
            let before = view.measurements.fresh;
            let retained = view.measure_row_height(ix, window, cx);
            assert_eq!(view.measurements.fresh, before);
            view.measurements.clear();
            let fresh = view.measure_row_height(ix, window, cx);
            assert!((retained - fresh).abs() < px(0.01));
            assert_eq!(view.measurements.fresh, before + 1);
            assert_eq!(view.list.logical_scroll_top().item_ix, scroll.item_ix);
            assert_eq!(
                view.list.logical_scroll_top().offset_in_item,
                scroll.offset_in_item
            );
            view.begin_measurements(window, cx);
            view.update_follow(window, cx);
            let after_follow = view.measurements.fresh;
            let first_footer = view.footer_height(window, cx);
            assert_eq!(view.footer_height(window, cx), first_footer);
            assert_eq!(view.measurements.fresh, after_follow);
        });
    }

    #[gpui::test]
    fn retained_row_measurements_refresh_after_text_resize_and_font_changes(
        cx: &mut TestAppContext,
    ) {
        let window = chat(cx);
        let short = probe(window, cx, |view, window, cx| {
            let short = view.measure_row_height(answer(view), window, cx);
            view.patch(
                1,
                vec![row("assistant", &"More words in the answer. ".repeat(40))],
                cx,
            );
            view.motions.clear();
            let ix = answer(view);
            view.begin_measurements(window, cx);
            let before = view.measurements.fresh;
            let grown = view.measure_row_height(ix, window, cx);
            assert!(grown > short);
            assert_eq!(view.measurements.fresh, before + 1);
            short
        });
        let wide = probe(window, cx, |view, window, cx| {
            view.measure_row_height(answer(view), window, cx)
        });
        cx.simulate_window_resize(window.into(), size(px(400.), px(600.)));
        render(window, cx);
        render(window, cx);
        probe(window, cx, move |view, window, cx| {
            let ix = answer(view);
            let narrow = view.measure_row_height(ix, window, cx);
            assert!(narrow > wide);
            assert!(wide > short);
            window.set_rem_size(px(22.));
            view.begin_measurements(window, cx);
            let before = view.measurements.fresh;
            let _ = view.measure_row_height(ix, window, cx);
            assert_eq!(view.measurements.fresh, before + 1);
        });
    }

    #[gpui::test]
    fn retained_row_measurements_keep_height_animation_live(cx: &mut TestAppContext) {
        let window = chat(cx);
        probe(window, cx, |view, window, cx| {
            let ix = answer(view);
            let full = view.measure_row_height(ix, window, cx);
            let now = Instant::now();
            view.motions
                .insert(view.rows[ix].key, Motion::new(true, false, now));
            view.frame_now = now + Duration::from_millis(30);
            view.begin_measurements(window, cx);
            let opening = view.measure_row_height(ix, window, cx);
            view.frame_now = now + Duration::from_millis(150);
            view.begin_measurements(window, cx);
            let later = view.measure_row_height(ix, window, cx);
            assert!(opening < later);
            assert!(later < full);
        });
    }

    #[gpui::test]
    fn retained_row_measurements_refresh_when_closing_rows_leave(cx: &mut TestAppContext) {
        let window = chat(cx);
        probe(window, cx, |view, window, cx| {
            view.patch(
                1,
                vec![row(
                    "assistant",
                    &format!("Short.\n\n{}", "A wrapped second paragraph. ".repeat(25)),
                )],
                cx,
            );
            view.motions.clear();
            view.begin_measurements(window, cx);
            let indices: Vec<_> = view
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| matches!(row.body, Body::Markdown(_)))
                .map(|(ix, _)| ix)
                .collect();
            assert_eq!(indices.len(), 2);
            let short = view.measure_row_height(indices[0], window, cx);
            let long = view.measure_row_height(indices[1], window, cx);
            assert!(long > short);
            view.motions.insert(
                view.rows[indices[0]].key,
                Motion::new(false, false, Instant::now() - Duration::from_secs(2)),
            );
            view.animate_frame(cx);
            view.begin_measurements(window, cx);
            let before = view.measurements.fresh;
            assert_eq!(view.measure_row_height(indices[0], window, cx), long);
            assert_eq!(view.measurements.fresh, before + 1);
        });
    }

    #[gpui::test]
    fn streaming_tail_changes_reuse_prefix_rows_and_measurements(cx: &mut TestAppContext) {
        let window = chat(cx);
        probe(window, cx, |view, window, cx| {
            let mut text =
                "First paragraph.\n\nSecond paragraph.\n\nThird paragraph.\n\nTail".to_owned();
            view.patch(1, vec![row("assistant", &text)], cx);
            view.motions.clear();
            view.begin_measurements(window, cx);
            let first = answer(view);
            let key = view.rows[first].key;
            let Body::Markdown(original) = view.rows[first].body.clone() else {
                unreachable!()
            };
            let height = view.measure_row_height(first, window, cx);
            text.push_str(" grows while the prefix stays unchanged.");
            view.patch(1, vec![row("assistant", &text)], cx);
            view.motions.clear();
            view.begin_measurements(window, cx);
            let first = view.rows.iter().position(|row| row.key == key).unwrap();
            let Body::Markdown(current) = &view.rows[first].body else {
                unreachable!()
            };
            assert!(Arc::ptr_eq(&original, current));
            let before = view.measurements.fresh;
            assert_eq!(view.measure_row_height(first, window, cx), height);
            assert_eq!(
                view.measurements.fresh, before,
                "the stable prefix must not be laid out again"
            );
            assert!(
                view.reveals.is_empty(),
                "unanimated history must not retain reveal text or word timings"
            );
        });
    }

    #[gpui::test]
    fn notify_paint_through_cached_parent_retains_plain_prompt_and_tool_heights(
        cx: &mut TestAppContext,
    ) {
        struct CachedParent {
            transcript: Entity<TranscriptView>,
        }
        impl Render for CachedParent {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    self.transcript
                        .clone()
                        .cached(gpui::StyleRefinement::default().size_full()),
                )
            }
        }

        struct CachedRoot {
            parent: Entity<CachedParent>,
        }
        impl Render for CachedRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    self.parent
                        .clone()
                        .cached(gpui::StyleRefinement::default().size_full()),
                )
            }
        }

        let transcript = cx.new(|cx| {
            let mut view = TranscriptView::new();
            view.visible = false;
            view.smooth_reveal = false;
            view.fold_work = false;
            view.phases.insert(1, true);
            let mut tool = ToolCall::new("read-1", "Read");
            tool.state = ToolState::Completed;
            tool.input = r#"{"file_path":"src/main.rs"}"#.into();
            let prompt = "A long prompt line that wraps cleanly across lines.\n".repeat(10);
            view.patch(
                0,
                vec![
                    row("user", &prompt),
                    row("tool", &serde_json::to_string(&tool).unwrap()),
                    row("assistant", "Completed response."),
                ],
                cx,
            );
            view.streaming = true;
            view.visible = true;
            view
        });
        let parent = cx.new(|_| CachedParent {
            transcript: transcript.clone(),
        });
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(900.), px(600.)),
                    ))),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| CachedRoot { parent }),
            )
            .unwrap()
        });

        // Two initial frames settle viewport bounds and populate retained heights.
        for _ in 0..2 {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
        let (plain_key, tool_key, unretained_count) = transcript.read_with(cx, |view, _| {
            let plain = view
                .rows
                .iter()
                .find(|r| matches!(r.body, Body::Plain(_)))
                .expect("prompt row exists")
                .key;
            let tool = view
                .rows
                .iter()
                .find(|r| matches!(r.body, Body::Tool { .. }))
                .expect("tool row exists")
                .key;
            let unretained = view
                .rows
                .iter()
                .filter(|r| {
                    retention(r, &view.messages, &view.motions, &view.windowed_phases).is_none()
                })
                .count();
            (plain, tool, unretained)
        });
        assert!(
            transcript.read_with(cx, |view, _| {
                view.measurements.retained.contains_key(&plain_key)
                    && view.measurements.retained.contains_key(&tool_key)
            }),
            "Body::Plain prompt and Body::Tool rows must be retained after initial draw"
        );

        let before = transcript.read_with(cx, |view, _| {
            (
                view.render_passes,
                view.measurements.layout_epoch,
                view.measurements.fresh,
                view.measurements.frame,
            )
        });

        // Paint-only animation ticks through the cached parent must NOT advance
        // layout_epoch or freshly re-measure retained Body::Plain / Body::Tool rows.
        transcript.update(cx, |_, cx| cx.notify_paint());
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.run_until_parked();

        let after_paint = transcript.read_with(cx, |view, _| {
            (
                view.render_passes,
                view.measurements.layout_epoch,
                view.measurements.fresh,
                view.measurements.frame,
                view.measurements.retained[&plain_key].frame,
                view.measurements.retained[&tool_key].frame,
            )
        });
        assert_eq!(after_paint.0, before.0 + 1, "TranscriptView must redraw");
        assert_eq!(
            after_paint.1, before.1,
            "notify_paint through a cached parent must keep layout_epoch unchanged"
        );
        assert_eq!(
            after_paint.2,
            before.2 + unretained_count,
            "notify_paint must reuse all retained Body::Plain, Body::Tool, and Body::Markdown heights"
        );
        assert_eq!(
            after_paint.4, after_paint.3,
            "Body::Plain retained entry must be touched and reused on the notify_paint frame"
        );
        assert_eq!(
            after_paint.5, after_paint.3,
            "Body::Tool retained entry must be touched and reused on the notify_paint frame"
        );

        let collapsed_height = transcript.read_with(cx, |view, _| {
            view.measurements.retained[&plain_key].height
        });

        // Expanding the prompt calls notify(), advancing layout_epoch and
        // re-measuring the expanded Body::Plain row on the next follow pass.
        transcript.update(cx, |view, cx| {
            view.toggle_prompt(0, cx);
            view.list.set_follow_mode(FollowMode::Tail);
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let after_toggle = transcript.read_with(cx, |view, _| {
            (
                view.measurements.layout_epoch,
                view.measurements.fresh,
                view.measurements.retained[&plain_key].height,
            )
        });
        assert!(
            after_toggle.0 > before.1,
            "toggling prompt must advance layout_epoch"
        );
        assert!(
            after_toggle.1 > after_paint.2,
            "toggling prompt must re-measure the expanded Body::Plain row"
        );
        assert!(
            after_toggle.2 > collapsed_height,
            "expanded Body::Plain row must measure taller than its collapsed height"
        );
    }
}
