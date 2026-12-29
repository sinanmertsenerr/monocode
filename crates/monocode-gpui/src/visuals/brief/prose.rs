//! Extract whole statements. Cutting a sentence at the budget can remove
//! its condition or, especially in Turkish, the negation at the very end.
use monocode_core::{
    mono::memory::redact,
    visual::{Node, TextSize, ThemeColor},
};
use pulldown_cmark::{BlockQuoteKind, Event, Options, Parser, Tag, TagEnd};

// About 13 seconds at 155 words/minute, leaving room for pauses.
fn fits(text: &str) -> bool {
    text.len() <= 4 * 210 && text.chars().count() <= 210 && text.split_whitespace().count() <= 32
}

// Also check at the playback boundary. In particular, macOS speech commands
// use double brackets and must never be supplied by assistant text.
pub(super) fn readable(text: &str) -> bool {
    fits(text)
        && text.chars().any(char::is_alphabetic)
        && !text.contains(['[', ']'])
        && !text.chars().any(char::is_control)
        && !text.split_whitespace().any(reference)
        && !private(text)
        && redact(text) == text
}

#[derive(Default)]
pub(super) struct Picks {
    main: Option<(Cue, String)>,
    warning: Option<(Cue, String)>,
    collect: Option<Vec<String>>,
    omitted: bool,
}

/// Only these already filtered statements may cross the analysis boundary.
/// In particular there is no access to the source transcript, files or tools.
pub(super) struct Input {
    pub(super) lines: Vec<String>,
    pub(super) complete: bool,
    pub(super) can_analyze: bool,
    pub(super) preferred: Option<String>,
    pub(super) warning: Option<String>,
}

impl Input {
    pub(super) fn narration(&self, main: &str) -> String {
        Picks {
            main: Some((Cue::Prose, main.to_owned())),
            warning: self.warning.clone().map(|line| (Cue::Warning, line)),
            ..Picks::default()
        }
        .finish()
    }
}

// Within either slot the first equally ranked sentence wins.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Cue {
    Title,
    Prose,
    Key,
    Caution,
    Warning,
}

fn lower(text: &str) -> String {
    if text.contains('İ') {
        text.replace('İ', "i").to_lowercase()
    } else {
        text.to_lowercase()
    }
}

fn label(text: &str) -> Cue {
    if text.len() > 24 {
        return Cue::Prose;
    }
    match lower(text.trim().trim_end_matches([':', '!'])).as_str() {
        "özet" | "kısaca" | "sonuç" | "öneri" | "önerim" | "summary" | "takeaway"
        | "bottom line" | "result" | "recommendation" => Cue::Key,
        "uyarı" | "uyari" | "dikkat" | "risk" | "riskler" | "önemli" | "kritik" | "kısıt"
        | "sınır" | "warning" | "caution" | "important" | "risks" | "caveat" | "limitation" => {
            Cue::Warning
        }
        _ => Cue::Prose,
    }
}

fn caution(line: &str) -> bool {
    if line.len() < 4 {
        return false;
    }
    let line = lower(line);
    line.split(|c: char| !c.is_alphabetic()).any(|word| {
        matches!(
            word,
            "risk" | "riski" | "riskli" | "uyarı" | "dikkat" | "ancak"
        ) || matches!(
            word,
            "başarısız"
                | "doğrulanmadı"
                | "denenmedi"
                | "denemedim"
                | "geçmedi"
                | "yapılamadı"
                | "tamamlanmadı"
                | "durduruldu"
        ) || matches!(
            word,
            "warning" | "caution" | "however" | "untested" | "unverified"
        ) || matches!(word, "failed" | "blocked" | "irreversible")
    }) || [
        "test edilmedi",
        "test yapılmadı",
        "geri alınamaz",
        "veri kaybı",
        "not tested",
        "not verified",
        "cannot be",
        "do not ",
        "data loss",
    ]
    .iter()
    .any(|phrase| line.contains(phrase))
}

fn private(text: &str) -> bool {
    let text = lower(text);
    let compact = text.replace([' ', '_', '-', '`', '*', '~'], "");
    text.contains('\0')
        || text.contains("[[")
        || text.contains("]]")
        || [
            "«redacted",
            "privatekey",
            "accesskey",
            "apikey",
            "password",
            "passwd",
            "passphrase",
            "passcode",
            "secret",
            "token",
            "bearer",
            "authorization",
            "credential",
            "parola",
            "apianahtar",
            "gizlianahtar",
            "erişimanahtar",
            "doğrulamakodu",
            "verificationcode",
        ]
        .iter()
        .any(|s| compact.contains(s))
        || text
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .any(|word| {
                matches!(word, "pin" | "otp" | "totp" | "pwd" | "cvv")
                    || ["şifre", "sifre"].iter().any(|key| {
                        word.strip_prefix(key).is_some_and(|suffix| {
                            !suffix.starts_with("le") || suffix.starts_with("ler")
                        })
                    })
                    || ["sk-", "pk-", "rk-", "xox"]
                        .iter()
                        .any(|key| word.starts_with(key))
            })
}

// Check the whole label even when it spans several Markdown events. Only
// visible prose can be spoken. Keep byte offsets aligned at sentence ends.
#[derive(Default)]
struct Paragraph {
    full: String,
    visible: String,
}

impl Paragraph {
    fn push_str(&mut self, text: &str) {
        self.full.push_str(text);
        self.visible.push_str(text);
    }

    fn omit(&mut self, text: &str) {
        // Never turn "do not" into "do" by omitting inline code.
        if lower(text).split(|c: char| !c.is_alphabetic()).any(|word| {
            matches!(word, "not" | "never" | "no" | "cannot" | "yok" | "asla")
                || word.starts_with("değil")
                || word.starts_with("degil")
        }) {
            self.full.push('\0');
            self.visible.push(' ');
        }
        // Even a period inside code must not split a visible statement.
        self.full.push_str(text);
        self.visible.extend(std::iter::repeat_n(' ', text.len()));
    }

    fn clear(&mut self) {
        self.full.clear();
        self.visible.clear();
    }
}

// Markdown can split a single hidden region across several HTML blocks
// and paragraphs. An inner closing tag must not unhide its parent.
fn track_html<'a>(html: &'a str, hidden: &mut Vec<&'a str>) {
    const OMIT: &[&str] = &[
        "code",
        "kbd",
        "samp",
        "pre",
        "script",
        "style",
        "template",
        "noscript",
        "details",
        "del",
        "think",
        "thinking",
        "analysis",
        "reasoning",
        "hidden",
        "private",
    ];
    for part in html.split('<').skip(1) {
        let Some((tag, _)) = part.split_once('>') else {
            continue;
        };
        let tag = tag.trim();
        let name = tag.split_whitespace().next().unwrap_or("");
        if let Some(end) = name.strip_prefix('/') {
            if hidden
                .last()
                .is_some_and(|open| open.eq_ignore_ascii_case(end))
            {
                hidden.pop();
            }
            continue;
        }
        if tag.ends_with('/') || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let kind = name.to_ascii_lowercase();
        if matches!(
            kind.as_str(),
            "img" | "br" | "hr" | "input" | "meta" | "link"
        ) {
            continue;
        }
        let attrs = tag[name.len()..]
            .to_ascii_lowercase()
            .replace(char::is_whitespace, "");
        if OMIT.contains(&kind.as_str())
            || hidden
                .last()
                .is_some_and(|open| open.eq_ignore_ascii_case(name))
            || attrs.contains("hidden")
            || attrs.contains("display:none")
        {
            hidden.push(name);
        }
    }
}

fn reference(word: &str) -> bool {
    let word = word.trim_matches(['(', ')', '[', ']', ',', '"', '\'', ':', ';', '!', '?']);
    let word = word.trim_end_matches('.');
    word.contains(['\\', '@', '=', '_', '{', '}', '<', '>', '|', '`'])
        || (word.contains('/')
            && !word
                .split('/')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
        || (word.contains('.')
            && (word.chars().any(char::is_alphabetic) || word.matches('.').count() > 1))
        || ["www.", "mailto:", "data:", "visual:", "sandbox:"]
            .iter()
            .any(|prefix| word.starts_with(prefix))
        || word.len() > 48
        || (word.len() >= 16
            && word.is_ascii()
            && (word.bytes().all(|b| b.is_ascii_hexdigit())
                || (word.bytes().any(|b| b.is_ascii_digit())
                    && word.bytes().any(|b| b.is_ascii_alphabetic()))))
}

fn clean(line: &str) -> Option<String> {
    // A local path can include spaces. Never keep the loose words in it.
    if private(line)
        || redact(line) != line
        || line.contains('\\')
        || line
            .split_whitespace()
            .any(|word| word.starts_with('/') && word.len() > 1 || word.contains("~/"))
    {
        return None;
    }
    let mut out = String::new();
    for word in line.split_whitespace().filter(|word| !reference(word)) {
        let word = word.trim_matches(['[', ']', '*', '~', '#', '(', ')']);
        if !word.chars().any(char::is_alphanumeric) && !matches!(word, "—" | "–" | "-" | "·") {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if !out.chars().any(char::is_alphabetic)
        || out.contains(['[', ']', '*'])
        || out.chars().any(char::is_control)
        || out.ends_with([':', '—', '–', '-'])
        || matches!(
            lower(out.trim_end_matches(['.', '!'])).as_str(),
            "tabii"
                | "elbette"
                | "tabii, işte kısa özet"
                | "iki seçenek"
                | "üç seçenek"
                | "seçenekler"
                | "detaylar"
                | "kaynak"
                | "sure"
                | "here's the summary"
                | "details"
        )
    {
        return None;
    }
    if !out.ends_with(['.', '?', '!', '…']) {
        out.push('.');
    }
    fits(&out).then_some(out)
}

// Split before numeric follow-ups too ("Bitti. 5 test geçti."), but not
// inside a decimal or after a Turkish ordinal ("2. adım").
fn sentences(paragraph: &Paragraph) -> impl Iterator<Item = (&str, &str)> {
    let mut text = paragraph.visible.as_str();
    let mut full = paragraph.full.as_str();
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let end = text
            .match_indices(['.', '?', '!'])
            .find_map(|(i, mark)| {
                let rest = &text[i + 1..];
                if !rest.starts_with(char::is_whitespace)
                    || (mark == "."
                        && text[..i].ends_with(|c: char| c.is_ascii_digit())
                        && rest.trim_start().starts_with(char::is_lowercase))
                {
                    return None;
                }
                Some(i + 1)
            })
            .unwrap_or(text.len());
        let (statement, rest) = text.split_at(end);
        let (original, remaining) = full.split_at(end);
        text = rest;
        full = remaining;
        Some((statement.trim(), original.trim()))
    })
}

impl Picks {
    pub(super) fn for_ranking(answer: &str) -> Option<Input> {
        let mut picks = Self {
            collect: Some(Vec::new()),
            ..Self::default()
        };
        picks.answer(answer);
        let lines = picks.collect?;
        if lines.len() < 2 {
            return None;
        }
        // An independently embedded image is omitted by the parser. Its
        // presence must not disable ranking of the surrounding safe prose,
        // but never infer a complete workflow from an incomplete projection.
        let can_analyze = answer.len() <= super::VisualView::ANSWER_BYTES
            && !answer.contains(['<', '`', '~', '|'])
            && !private(answer)
            && redact(answer) == answer;
        let complete = can_analyze && !picks.omitted && !answer.contains("](");
        // A failure in the very first sentence is the outcome even when
        // the rest of the answer repeats a different, successful operation.
        let preferred = picks
            .main
            .and_then(|(cue, line)| (cue == Cue::Key || caution(&line)).then_some(line));
        let warning = picks.warning.map(|(_, line)| line);
        Some(Input {
            lines,
            complete,
            can_analyze,
            preferred,
            warning,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.main.is_none() && self.warning.is_none()
    }

    pub(super) fn answer(&mut self, answer: &str) {
        let limit = super::VisualView::ANSWER_BYTES;
        if answer.len() <= limit {
            return self.markdown(answer, Cue::Prose);
        }
        // A soft line break can still be followed by "değil". Only leave
        // complete statements, and don't cut through inline Markdown.
        let head = &answer[..answer.floor_char_boundary(limit)];
        let block = head.rfind("\n\n").map_or(0, |at| at + 2);
        let tail = head[block..].split(['`', '<']).next().unwrap_or_default();
        let mut end = block;
        for (i, mark) in tail.rmatch_indices(['.', '?', '!']) {
            if answer[block + i + 1..].starts_with(char::is_whitespace)
                && !(mark == "." && tail[..i].ends_with(|c: char| c.is_ascii_digit()))
            {
                end = block + i + 1;
                break;
            }
        }
        self.markdown(&head[..end], Cue::Prose);
    }

    fn markdown(&mut self, text: &str, default: Cue) {
        if text.trim().is_empty() {
            return;
        }
        // Multi-line keys must be masked as a unit. Check other credentials
        // per sentence so redaction cannot swallow a period or a closing tag.
        let masked;
        let text = if text.contains("-----BEGIN ") {
            masked = redact(text);
            &masked
        } else {
            text
        };
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_GFM
            | Options::ENABLE_FOOTNOTES;
        let mut paragraph = Paragraph::default();
        let mut skip = 0;
        let mut hidden_html = Vec::new();
        let mut private_section = false;
        let mut private_value = false;
        let mut cue = default;
        for (event, span) in Parser::new_ext(text, options).into_offset_iter() {
            match event {
                Event::Start(_) if skip > 0 => skip += 1,
                Event::End(_) if skip > 0 => skip -= 1,
                _ if skip > 0 => {}
                Event::InlineHtml(_) | Event::Html(_) => {
                    track_html(&text[span], &mut hidden_html);
                }
                Event::Text(value) if !hidden_html.is_empty() => paragraph.omit(&value),
                Event::Code(value) => paragraph.omit(&value),
                Event::Start(Tag::Strikethrough | Tag::Image { .. }) => {
                    paragraph.omit(&text[span]);
                    skip = 1;
                }
                Event::Start(Tag::CodeBlock(_) | Tag::Table(_) | Tag::FootnoteDefinition(_)) => {
                    paragraph.push_str(" ");
                    skip = 1;
                }
                Event::Start(Tag::BlockQuote(Some(
                    BlockQuoteKind::Warning | BlockQuoteKind::Caution | BlockQuoteKind::Important,
                ))) => {
                    cue = Cue::Warning;
                }
                // Markdown also treats a leading Turkish ordinal as a list marker.
                Event::Start(Tag::Item) => {
                    if let Some((number, body)) = text[span].split_once(". ")
                        && number.parse::<u32>().is_ok()
                        && body.starts_with(char::is_lowercase)
                    {
                        paragraph.push_str(number);
                        paragraph.push_str(". ");
                    }
                }
                Event::Text(text) => paragraph.push_str(&text),
                Event::SoftBreak => paragraph.push_str(" "),
                Event::End(TagEnd::Heading(_)) => {
                    let sensitive = private(&paragraph.full);
                    if sensitive || !paragraph.visible.trim().is_empty() {
                        private_section = sensitive;
                        private_value = false;
                        cue = label(&paragraph.visible);
                    }
                    paragraph.clear();
                }
                Event::HardBreak | Event::End(TagEnd::Paragraph | TagEnd::Item)
                    if !paragraph.full.trim().is_empty() =>
                {
                    if !private_section && !private_value {
                        self.paragraph(&paragraph, cue);
                    }
                    // A label covers the next visible value. An image or
                    // hidden block in between must not consume it.
                    private_value = (private_value && paragraph.visible.trim().is_empty())
                        || (paragraph.full.trim_end().ends_with(':')
                            && sentences(&paragraph)
                                .last()
                                .is_some_and(|(_, raw)| private(raw)));
                    cue = default;
                    paragraph.clear();
                }
                _ => {}
            }
        }
    }

    fn paragraph(&mut self, text: &Paragraph, mut cue: Cue) {
        for (mut line, original) in sentences(text) {
            let intact = line == original;
            // A fully visible, explicitly labelled statement after a hidden
            // prefix is independent. A partly hidden label must never qualify.
            if line != original
                && private(original)
                && !(original.ends_with(line)
                    && line
                        .split_once(':')
                        .is_some_and(|(name, _)| matches!(label(name), Cue::Key | Cue::Warning)))
            {
                cue = Cue::Prose;
                continue;
            }
            if label(line) == Cue::Warning {
                cue = Cue::Warning;
                continue;
            }
            if line.starts_with('⚠') {
                cue = Cue::Warning;
            }
            if let Some((name, body)) = line.split_once(':') {
                if name.starts_with('[') && name.ends_with(']') {
                    if private(name) {
                        continue;
                    }
                    cue = if caution(name) {
                        Cue::Warning
                    } else {
                        Cue::Key
                    };
                    line = body.trim();
                } else if label(name) == Cue::Key {
                    cue = Cue::Key;
                    line = body.trim();
                }
            }
            let first = line
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .split_whitespace()
                .next()
                .unwrap_or("");
            if line.len() <= 12
                && matches!(
                    lower(line.trim_end_matches('.')).as_str(),
                    "risk yok" | "no risk"
                )
            {
                cue = Cue::Prose;
            } else if label(first) == Cue::Warning {
                cue = Cue::Warning;
            } else if self.main.is_some() && cue < Cue::Key && caution(line) {
                cue = Cue::Caution;
            }
            let slot = match cue {
                Cue::Warning | Cue::Caution => &mut self.warning,
                _ => &mut self.main,
            };
            let replace = slot.as_ref().is_none_or(|(old, _)| *old < cue);
            if replace || self.collect.is_some() {
                let sentence = clean(line);
                if let Some(lines) = &mut self.collect {
                    if intact
                        && lines.len() < 16
                        && !line.split_whitespace().any(reference)
                        && let Some(text) = &sentence
                        && readable(text)
                    {
                        lines.push(text.clone());
                    } else {
                        self.omitted = true;
                    }
                }
                if replace && let Some(sentence) = sentence {
                    *slot = Some((cue, sentence));
                }
            }
            cue = Cue::Prose;
        }
    }

    pub(super) fn visual(&mut self, tree: &Node) {
        match tree {
            Node::Column { children, .. }
            | Node::Row { children, .. }
            | Node::Grid { children, .. }
            | Node::Card { children, .. } => {
                for child in children {
                    self.visual(child);
                }
            }
            Node::Showcase {
                items, selected, ..
            } => {
                if let Some(item) = items.get(*selected) {
                    self.markdown(&item.summary, Cue::Key);
                    self.visual(&item.view);
                    if self.is_empty() {
                        self.markdown(&item.title, Cue::Title);
                    }
                }
            }
            Node::Text { text, color, size } => {
                let cue = match (color, size) {
                    (ThemeColor::Warning | ThemeColor::Negative, _) => Cue::Warning,
                    (_, TextSize::Hero | TextSize::Title | TextSize::Caption) => Cue::Title,
                    _ => Cue::Prose,
                };
                self.markdown(text, cue);
            }
            Node::Stat { label, value, .. }
            | Node::Donut {
                label: Some(label),
                value: Some(value),
                ..
            } => {
                self.markdown(&format!("{label}: {value}"), Cue::Prose);
            }
            Node::Progress {
                label,
                detail: Some(detail),
                ..
            } => {
                self.markdown(&format!("{label}: {detail}"), Cue::Prose);
            }
            Node::Progress {
                label, value, max, ..
            } => {
                self.markdown(&format!("{label}: {value}/{max}"), Cue::Prose);
            }
            Node::Gauge {
                label, value, unit, ..
            } => {
                let unit = unit.as_deref().unwrap_or("");
                self.markdown(&format!("{label}: {value} {unit}"), Cue::Prose);
            }
            // Never read code, file references, input values, tables or controls.
            _ => {}
        }
    }

    pub(super) fn warning(&self) -> Option<&str> {
        self.warning.as_ref().map(|(_, line)| line.as_str())
    }

    pub(super) fn finish(self) -> String {
        match (self.main, self.warning) {
            (Some((_, main)), Some((_, warning))) => {
                let both = format!("{main} {warning}");
                if main != warning && fits(&both) {
                    both
                } else {
                    warning
                }
            }
            (Some((_, text)), _) | (_, Some((_, text))) => text,
            _ => String::new(),
        }
    }
}
