//! A plan only points into already readable sentences. New facts, file
//! references, commands and generated prose cannot cross this boundary.
use super::{
    VisualView,
    prose::{self, Input, Picks},
};
use crate::visuals::intelligence::{self, Layout, Plan};
use gpui::{Context, Task};
use monocode_core::visual::{Node, ShowcaseItem, TextSize, ThemeColor};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct Digest {
    pub(super) summary: String,
    pub(super) tree: Node,
    warning: Option<String>,
    on_device: bool,
}

fn text(value: impl Into<String>, size: TextSize, color: ThemeColor) -> Node {
    Node::Text {
        text: value.into(),
        size,
        color,
    }
}

fn statement(line: &str, warning: Option<&str>) -> Node {
    let color = if Some(line) == warning {
        ThemeColor::Warning
    } else {
        ThemeColor::Ink
    };
    text(line, TextSize::Body, color)
}

fn alternatives(lines: &[&str], warning: Option<&str>) -> Node {
    let items = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let title = ["A", "B", "C", "D"][index].to_owned();
            ShowcaseItem {
                title,
                summary: String::new(),
                view: Node::Card {
                    children: vec![statement(line, warning)],
                    gap: 8.,
                },
                details: None,
            }
        })
        .collect();
    Node::Showcase {
        items,
        selected: 0,
        compare: true,
    }
}

fn steps(lines: &[&str], warning: Option<&str>) -> Node {
    let children = lines
        .iter()
        .enumerate()
        .map(|(index, line)| Node::Card {
            children: vec![
                text(
                    format!("{:02}", index + 1),
                    TextSize::Title,
                    ThemeColor::Accent,
                ),
                statement(line, warning),
            ],
            gap: 8.,
        })
        .collect();
    Node::Grid {
        children,
        columns: lines.len(),
        gap: 10.,
    }
}

pub(super) fn digest(input: &Input, plan: &Plan) -> Option<Digest> {
    // Always validate the native selection against this exact source. No
    // omitted stage, unsupported grouping or fabricated replacement text.
    let primary = input.lines.get(plan.primary)?;
    if plan.related.len() > 4 || plan.related.windows(2).any(|pair| pair[0] >= pair[1]) {
        return None;
    }
    let selected = plan
        .related
        .iter()
        .map(|&i| input.lines.get(i).map(String::as_str))
        .collect::<Option<Vec<_>>>()?;
    let main = input.preferred.as_ref().unwrap_or(primary);
    let mut summary = input.narration(main);
    if !prose::readable(&summary) {
        return None;
    }
    let warning = input.warning.as_deref();
    let mut children = Vec::new();
    let grouped = input.complete
        && selected.len() >= 2
        && plan.layout != Layout::Summary
        && (plan.layout != Layout::Steps || plan.related.windows(2).all(|p| p[1] == p[0] + 1));
    if grouped {
        // Speak a short pair or sequence in full when it fits the same
        // attention budget. Never read the first and final steps as adjacent.
        let mut spoken = Vec::new();
        if !selected.contains(&main.as_str()) && Some(main.as_str()) != warning {
            spoken.push(main.as_str());
        }
        spoken.extend(selected.iter().copied());
        if let Some(caution) = warning
            && !spoken.contains(&caution)
        {
            spoken.push(caution);
        }
        let all = spoken.join(" ");
        if prose::readable(&all) {
            summary = all;
        } else if plan.layout == Layout::Steps
            && let Some(alert) = warning
            && selected.contains(&alert)
        {
            summary = alert.to_owned();
        }
    }
    // A warning that is itself a step belongs in its original position.
    if let Some(warning) = warning
        && (!grouped || !selected.contains(&warning))
    {
        children.push(text(warning, TextSize::Body, ThemeColor::Warning));
    }
    if Some(main.as_str()) != warning && (!grouped || !selected.contains(&main.as_str())) {
        children.push(text(main, TextSize::Subtitle, ThemeColor::Ink));
    }
    if grouped {
        children.push(if plan.layout == Layout::Options {
            alternatives(&selected, warning)
        } else {
            steps(&selected, warning)
        });
    } else if plan.layout == Layout::Summary {
        // Keep the first screen glanceable. The transcript retains all prose.
        for line in selected
            .into_iter()
            .filter(|&line| line != main && Some(line) != warning)
            .take(2)
        {
            children.push(text(line, TextSize::Body, ThemeColor::Ink));
        }
    }
    let tree = if children.len() == 1 {
        children.pop()?
    } else {
        Node::Column { children, gap: 12. }
    };
    tree.validate().ok()?;
    Some(Digest {
        summary,
        tree,
        warning: input.warning.clone(),
        on_device: plan.on_device,
    })
}

/// The cheap, bounded path for a completed reply. Never invoke a model during
/// list layout or fold the original answer based on a lossy summary.
pub(super) fn story(answer: &str) -> Option<Node> {
    if !(32..=VisualView::ANSWER_BYTES).contains(&answer.len())
        || answer.matches(['.', '!', '?']).take(2).count() < 2
        || answer.contains(['<', '`', '|', '~'])
        || answer.contains("](")
    {
        return None;
    }
    let input = Picks::for_ranking(answer)?;
    if !input.complete {
        return None;
    }
    let plan = intelligence::quick(&input.lines)?;
    if plan.layout == Layout::Summary
        && (input.lines.len() < 4 || answer.split_whitespace().count() < 25)
    {
        return None;
    }
    Some(digest(&input, &plan)?.tree)
}

#[derive(Default)]
pub(crate) struct Analysis {
    pub(crate) narrative: bool,
    pub(crate) ranked: Option<String>,
    pub(crate) on_device: bool,
    work: Option<Task<()>>,
    paused: bool,
}

impl Analysis {
    pub(crate) fn pause(&mut self) {
        if self.work.take().is_some() {
            self.paused = true;
        }
    }
}

struct Cancellation(Arc<AtomicBool>);
impl Drop for Cancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl VisualView {
    pub(crate) fn narrative(answer: &str) -> Option<Node> {
        story(answer)
    }

    pub(crate) fn set_narrative(&mut self) {
        self.analysis.narrative = true;
        self.title = "Kısa bakış".into();
        self.inline = None;
    }

    pub(crate) fn reading_preview(answer: &str) -> Node {
        let mut picks = Picks::default();
        picks.answer(answer);
        let warning = picks.warning().map(str::to_owned);
        reading_tree(&picks.finish(), warning.as_deref())
    }

    pub(crate) fn set_reading(&mut self, mut answer: String, cx: &mut Context<Self>) {
        self.title = "Kısa özet".into();
        self.inline = None;
        self.reading = true;
        answer.truncate(answer.ceil_char_boundary((Self::ANSWER_BYTES + 1).min(answer.len())));
        self.set_answer(answer, cx);
    }

    pub(crate) fn set_answer(&mut self, answer: String, cx: &mut Context<Self>) {
        if self.answer == answer && !self.analysis.paused {
            return;
        }
        self.analysis.paused = false;
        self.analysis.work = None;
        self.analysis.ranked = None;
        self.analysis.on_device = false;
        self.speech.stop();
        self.answer = answer;
        if self.reading {
            self.summary = Self::readable_answer(&self.answer);
            self.tree = Some(Self::reading_preview(&self.answer));
        } else {
            self.refresh_summary();
        }
        cx.notify();
        let Some(input) = Picks::for_ranking(&self.answer) else {
            return;
        };
        let Some(plan) = intelligence::quick(&input.lines) else {
            return;
        };
        if let Some(instant) = digest(&input, &plan) {
            self.apply_digest(instant);
        }
        // The optional system model can only see complete, screened prose.
        // Sensitive, partially hidden or truncated answers stay on the fast path.
        if !input.can_analyze || !cfg!(target_os = "macos") {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let revoke = Cancellation(cancel.clone());
        let executor = cx.background_executor().clone();
        self.analysis.work = Some(cx.spawn(async move |this, cx| {
            let _revoke = revoke;
            let Some(result) = executor
                .spawn(async move {
                    let plan = intelligence::infer(&input.lines, &cancel)?;
                    digest(&input, &plan)
                })
                .await
            else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.analysis.work = None;
                // Do not move a comparison under the cursor or interrupt speech.
                if !view.speech.playing() && (!view.analysis.narrative || view.choices.is_empty()) {
                    view.apply_digest(result);
                    view.changed(cx);
                }
            });
        }));
    }

    fn apply_digest(&mut self, result: Digest) {
        self.analysis.on_device = result.on_device;
        self.analysis.ranked = Some(result.summary.clone());
        self.summary = result.summary;
        if self.reading || self.analysis.narrative {
            self.tree = Some(if self.reading {
                reading_tree(&self.summary, result.warning.as_deref())
            } else {
                result.tree
            });
            self.checks.clear();
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

fn reading_tree(summary: &str, warning: Option<&str>) -> Node {
    if let Some(warning) = warning
        && let Some(lead) = summary.strip_suffix(warning)
    {
        let alert = text(warning, TextSize::Subtitle, ThemeColor::Warning);
        if lead.trim().is_empty() {
            return alert;
        }
        return Node::Column {
            children: vec![text(lead.trim(), TextSize::Title, ThemeColor::Ink), alert],
            gap: 20.,
        };
    }
    text(
        if summary.is_empty() {
            "Bu yanıt için güvenilir bir kısa özet çıkarılamadı."
        } else {
            summary
        },
        TextSize::Title,
        ThemeColor::Ink,
    )
}
