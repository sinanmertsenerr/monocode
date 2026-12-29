//! A native fallback for completed turns, reconstructed from the transcript alone.
//! No file reads or script generation. Only the host can resolve a media file.
use crate::markdown_model::{self, Block, InlineRun};
use monocode_core::{
    tool::{ToolCall, ToolState, changes::diff_counts},
    visual::{Node, ShowcaseItem, TextSize, ThemeColor, validate_file_reference},
};
use serde_json::Value;

mod effects;

const MAX_FILES: usize = 64;

pub(super) fn explain(answer: &str, tools: &[&ToolCall]) -> Option<Node> {
    let tree = edits(tools)
        .or_else(|| outline(answer))
        .or_else(|| test_result(answer, tools))?;
    tree.validate().ok()?;
    Some(tree)
}

// Show the last recorded test run only when the answer discusses a test.
// Never treat a tool's exit status alone, a planned command, or arbitrary
// numbers in the conversation as a test count.
fn test_result(answer: &str, tools: &[&ToolCall]) -> Option<Node> {
    if tools.is_empty() || !answer.to_lowercase().contains("test") {
        return None;
    }
    let call = tools.iter().rev().find(|call| {
        matches!(call.state, ToolState::Completed | ToolState::Failed)
            && matches!(
                call.name.to_ascii_lowercase().as_str(),
                "bash"
                    | "shell"
                    | "exec_command"
                    | "commandexecution"
                    | "run_command"
                    | "shell_command"
            )
            && (call.input.contains("cargo test") || call.input.contains("vitest"))
    })?;
    let mut ran = 0u32;
    let mut passed = 0u32;
    let mut ignored = 0u32;
    for line in call.output.lines() {
        let line = line.trim();
        if let Some(summary) = line.strip_prefix("test result: ") {
            let (state, summary) = summary.split_once(". ")?;
            let mut parts = summary.split("; ");
            let count = |field: &str, name: &str| field.strip_suffix(name)?.parse::<u32>().ok();
            let ok = count(parts.next()?, " passed")?;
            let failed = count(parts.next()?, " failed")?;
            if !matches!((state, failed), ("ok", 0) | ("FAILED", 1..)) {
                return None;
            }
            passed = passed.checked_add(ok)?;
            ran = ran.checked_add(ok)?.checked_add(failed)?;
            ignored = ignored.checked_add(count(parts.next()?, " ignored")?)?;
        } else if line.starts_with("Tests ") && call.input.contains("vitest") {
            let fields: Vec<_> = line.split_whitespace().collect();
            let (ok, failed, total) = match fields.as_slice() {
                ["Tests", ok, "passed", total] => (*ok, "0", *total),
                ["Tests", failed, "failed", "|", ok, "passed", total] => (*ok, *failed, *total),
                _ => continue,
            };
            let ok = ok.parse::<u32>().ok()?;
            let total = total
                .strip_prefix('(')?
                .strip_suffix(')')?
                .parse::<u32>()
                .ok()?;
            if ok.checked_add(failed.parse().ok()?)? != total {
                return None;
            }
            passed = passed.checked_add(ok)?;
            ran = ran.checked_add(total)?;
        }
    }
    if ran == 0 || (ran == passed && call.state != ToolState::Completed) {
        return None;
    }
    let failed = ran - passed;
    let mut detail = format!("{passed} geçti · {failed} başarısız");
    if ignored > 0 {
        detail.push_str(&format!(" · {ignored} atlandı"));
    }
    Some(Node::Progress {
        label: "Son test çıktısı".into(),
        value: f64::from(passed),
        max: f64::from(ran),
        detail: Some(detail),
        color: if failed == 0 {
            ThemeColor::Positive
        } else {
            ThemeColor::Negative
        },
    })
}

/// Collapse only a list whose complete wording is already in the visual.
/// Links, qualifications, recommendations and follow-up paragraphs stay visible.
pub(super) fn covers_answer(answer: &str, node: &Node) -> bool {
    let Node::Showcase { items, .. } = node else {
        return false;
    };
    if answer.contains(['[', '`']) {
        return false;
    }
    let tree = markdown_model::parse_full(answer);
    let list = match tree.blocks.as_slice() {
        [list] => list,
        [heading, list] => {
            let (Block::Heading { runs, .. } | Block::Paragraph { runs }) = &heading.block else {
                return false;
            };
            let Some(title) = plain(runs) else {
                return false;
            };
            if !matches!(
                title
                    .trim_end_matches(':')
                    .replace('İ', "i")
                    .to_lowercase()
                    .as_str(),
                "seçenekler"
                    | "fikirler"
                    | "öneriler"
                    | "alternatifler"
                    | "iki seçenek"
                    | "üç seçenek"
                    | "dört seçenek"
                    | "options"
                    | "ideas"
                    | "choices"
                    | "alternatives"
            ) {
                return false;
            }
            list
        }
        _ => return false,
    };
    let Block::List { items: lines, .. } = &list.block else {
        return false;
    };
    lines.len() == items.len()
        && lines.iter().zip(items).all(|(line, card)| {
            let [Block::Paragraph { runs }] = line.as_slice() else {
                return false;
            };
            let Node::Card { children, .. } = &card.view else {
                return false;
            };
            let [Node::Text { text, .. }] = children.as_slice() else {
                return false;
            };
            let Some(line) = plain(runs) else {
                return false;
            };
            line == *text
                || line
                    .strip_prefix(&card.title)
                    .is_some_and(|body| body.trim_start_matches([' ', ':', '—', '–', '-']) == text)
        })
}

fn text(text: impl Into<String>, size: TextSize, color: ThemeColor) -> Node {
    Node::Text {
        text: text.into(),
        size,
        color,
    }
}

fn showcase(items: Vec<ShowcaseItem>, compare: bool) -> Node {
    Node::Showcase {
        items,
        selected: 0,
        compare,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outline {
    Choices,
    Steps,
}

fn cue(label: &str) -> Option<Outline> {
    let label = label.replace('İ', "i").to_lowercase();
    let label = label.trim_end_matches([':', '.', ' ']);
    let label = label.strip_suffix(" var").unwrap_or(label);
    match label.split_whitespace().next_back()? {
        "seçenek" | "seçenekler" | "alternatif" | "alternatifler" | "fikirler" | "öneriler"
        | "options" | "choices" | "alternatives" | "ideas" => Some(Outline::Choices),
        "adım" | "adımlar" | "adimlar" | "aşamalar" | "akış" | "steps" | "workflow" | "flow" => {
            Some(Outline::Steps)
        }
        _ if label.contains("karar gerekli") => Some(Outline::Choices),
        _ => None,
    }
}

fn plain(runs: &[InlineRun]) -> Option<String> {
    if runs
        .iter()
        .any(|run| run.style.image || run.style.strikethrough || run.style.task.is_some())
    {
        return None;
    }
    let value: String = runs.iter().map(|r| r.text.as_str()).collect();
    Some(value.trim().to_owned())
}

// Keep a whole thought. Cutting a long sentence in the middle can lose a
// negation or a condition. In that case leave the explanation in Markdown.
fn gist(line: &str) -> Option<&str> {
    let mut value = line.trim();
    if let Some((at, _)) = value.match_indices(['.', '!', '?']).find(|(at, mark)| {
        value[at + 1..].starts_with(char::is_whitespace)
            && (*mark != "." || !value[..*at].ends_with(|c: char| c.is_ascii_digit()))
    }) {
        value = &value[..=at];
    }
    (!value.is_empty() && value.chars().count() <= 112 && value.split_whitespace().count() <= 18)
        .then_some(value)
}

fn option(line: &str, index: usize) -> Option<ShowcaseItem> {
    let named = [": ", " — ", " – ", " - "]
        .iter()
        .filter_map(|sep| line.split_once(sep))
        .min_by_key(|(title, _)| title.len());
    let (title, reason) = match named {
        Some((title, reason)) if !title.trim().is_empty() && title.chars().count() <= 40 => {
            (title.trim().to_owned(), gist(reason)?)
        }
        _ => (format!("{}. seçenek", index + 1), gist(line)?),
    };
    Some(ShowcaseItem {
        title,
        summary: String::new(),
        view: Node::Card {
            children: vec![text(reason, TextSize::Body, ThemeColor::Ink)],
            gap: 8.,
        },
        details: None,
    })
}

fn steps<'a>(lines: impl Iterator<Item = &'a str>) -> Option<Node> {
    let mut children = Vec::new();
    for (i, line) in lines.enumerate() {
        if i >= 4 {
            return None;
        }
        children.push(Node::Card {
            children: vec![
                text(
                    format!("{}. adım", i + 1),
                    TextSize::Small,
                    ThemeColor::Accent,
                ),
                text(gist(line)?, TextSize::Body, ThemeColor::Ink),
            ],
            gap: 6.,
        });
    }
    (children.len() >= 2).then_some(Node::Grid {
        columns: children.len(),
        children,
        gap: 8.,
    })
}

fn outline(answer: &str) -> Option<Node> {
    if answer.len() > 32 * 1024 || !answer.contains(['\n', '→']) {
        return None;
    }
    let tree = markdown_model::parse_full(answer);
    let mut heading = None;
    for block in &tree.blocks {
        let block = match &block.block {
            Block::BlockQuote { children }
                if matches!(children.as_slice(), [Block::Paragraph { .. }]) =>
            {
                &children[0]
            }
            block => block,
        };
        match block {
            Block::Heading { runs, .. } | Block::Paragraph { runs } => {
                let label = plain(runs);
                if let Some((title, flow)) = label.as_deref().and_then(|s| s.split_once(':'))
                    && cue(title) == Some(Outline::Steps)
                    && flow.contains('→')
                {
                    return steps(flow.split('→'));
                }
                heading = label.filter(|s| s.len() <= 180).and_then(|s| cue(&s));
            }
            Block::List {
                items,
                ordered_start,
            } if (2..=4).contains(&items.len()) => {
                let lines = items
                    .iter()
                    .map(|item| match item.as_slice() {
                        [Block::Paragraph { runs }] => {
                            let line = plain(runs)?;
                            if let Some(first) = runs.first().filter(|r| r.style.bold)
                                && let Some(body) = line.strip_prefix(first.text.trim())
                                && body.starts_with(char::is_whitespace)
                                && !body.trim().starts_with(['—', '–', '-', ':'])
                                && !first.text.ends_with(':')
                            {
                                Some(format!("{}: {}", first.text.trim(), body.trim()))
                            } else {
                                Some(line)
                            }
                        }
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()?;
                // An unordered list of work notes and an ordinary enumeration
                // are not options or a procedure by themselves.
                let labelled = lines.iter().all(|line| {
                    let lower = line.to_lowercase();
                    ["seçenek ", "alternatif ", "option ", "alternative "]
                        .iter()
                        .any(|label| lower.starts_with(label))
                });
                match heading.take().or(labelled.then_some(Outline::Choices)) {
                    Some(Outline::Choices) => {
                        let items = lines
                            .iter()
                            .enumerate()
                            .map(|(i, line)| option(line, i))
                            .collect::<Option<Vec<_>>>()?;
                        if items.iter().enumerate().any(|(i, item)| {
                            items[..i].iter().any(|other| other.title == item.title)
                        }) {
                            return None;
                        }
                        return Some(showcase(items, true));
                    }
                    Some(Outline::Steps) if ordered_start.is_none_or(|n| n == 1) => {
                        return steps(lines.iter().map(String::as_str));
                    }
                    _ => {}
                }
            }
            _ => heading = None,
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Edit,
    Write(Option<usize>),
    Create,
    Move,
    Delete,
}

impl Action {
    fn label(self) -> String {
        match self {
            Self::Edit => "Düzenlendi",
            Self::Write(Some(lines)) => return format!("{lines} satır kaydedildi"),
            Self::Write(None) => "Kaydedildi",
            Self::Create => "Eklendi",
            Self::Move => "Taşındı",
            Self::Delete => "Silindi",
        }
        .into()
    }
}

struct Edit {
    path: String,
    action: Action,
    counts: Option<(usize, usize)>,
    excerpt: Option<String>,
    repeated: bool,
}

#[derive(Default)]
struct Inventory {
    files: Vec<Edit>,
    // A filtered path or an incomplete record must not make a turn look
    // like an unambiguous single edit (or a matched pair of images).
    ambiguous: bool,
}

impl Edit {
    fn media(&self) -> bool {
        self.action != Action::Delete
            && self
                .path
                .rsplit_once('.')
                .is_some_and(|(_, ext)| crate::visuals::media_extension(ext))
    }

    fn item(&self, title: String) -> ShowcaseItem {
        let mut summary = self
            .counts
            .map_or_else(String::new, |(add, del)| format!("+{add}  −{del} satır"));
        if self.repeated {
            summary = if summary.is_empty() {
                "Son işlem".into()
            } else {
                format!("Son düzenleme · {summary}")
            };
        }
        let view = if self.action == Action::Delete {
            text(self.action.label(), TextSize::Subtitle, ThemeColor::Muted)
        } else if self.media() {
            Node::File {
                path: self.path.clone(),
                poster: None,
                line: 1,
            }
        } else if let Some(source) = &self.excerpt {
            Node::Code {
                source: source.clone(),
                language: "diff".into(),
                start_line: 1,
            }
        } else {
            text(self.action.label(), TextSize::Subtitle, ThemeColor::Accent)
        };
        ShowcaseItem {
            title,
            summary,
            view,
            details: None,
        }
    }
}

fn edits(tools: &[&ToolCall]) -> Option<Node> {
    let mut inventory = Inventory::default();
    for tool in tools {
        if tool.state != ToolState::Completed {
            continue;
        }
        if tool.input.len() > 512 * 1024 {
            inventory.ambiguous = true;
            continue;
        }
        collect(tool, &mut inventory);
        // Avoid showing a partial inventory as the complete turn.
        if inventory.files.len() > MAX_FILES {
            return None;
        }
    }
    let mut files = inventory.files;
    if files.is_empty() {
        return None;
    }
    // A pair of real outputs is comparable. Source files are separate edits,
    // not competing designs. Put the artifacts first in stable turn order.
    files.sort_by_key(|file| !file.media());
    let compare = files.get(1).is_some_and(Edit::media);
    let mut items = if inventory.ambiguous {
        Vec::new()
    } else {
        effects::leading_items(&files).unwrap_or_default()
    };
    for file in files.iter().take(4).skip(items.len()) {
        let name = file.path.rsplit(['/', '\\']).next()?;
        let duplicate = files.iter().any(|other| {
            other.path != file.path && other.path.rsplit(['/', '\\']).next() == Some(name)
        });
        let title = if duplicate { &file.path } else { name };
        items.push(file.item(title.to_owned()));
    }
    if files.len() > items.len() {
        let extra = &files[items.len()..];
        items.push(ShowcaseItem {
            title: format!("{} dosya daha", extra.len()),
            summary: String::new(),
            view: Node::Table {
                columns: vec!["Dosya".into(), "Son işlem".into()],
                rows: extra
                    .iter()
                    .map(|file| vec![file.path.clone(), file.action.label()])
                    .collect(),
            },
            details: None,
        });
    }
    Some(showcase(items, compare))
}

fn field<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| obj[*key].as_str())
}

fn collect(tool: &ToolCall, inventory: &mut Inventory) {
    let name = tool.name.to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "bash"
            | "shell"
            | "commandexecution"
            | "exec_command"
            | "run_command"
            | "shell_command"
            | "read"
            | "read_file"
    ) {
        return;
    }
    let known = matches!(
        name.as_str(),
        "filechange"
            | "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "write_file"
            | "edit_file"
            | "apply_patch"
            | "patch"
    );
    // Most tools are unrelated. Avoid parsing command payloads on history load.
    if !known
        && !tool
            .display
            .as_ref()
            .is_some_and(|d| matches!(d["kind"].as_str(), Some("edit" | "write")))
        && !tool.input.contains("\"__desktop\"")
    {
        return;
    }
    let input = serde_json::from_str::<Value>(&tool.input).unwrap_or_default();
    let display = tool.display.as_ref().unwrap_or(&input["__desktop"]);
    if matches!(
        display["kind"].as_str(),
        Some("read" | "execute" | "search")
    ) || (!known && !matches!(display["kind"].as_str(), Some("edit" | "write")))
    {
        return;
    }
    let args = input.get("rawInput").unwrap_or(&input);
    inventory.ambiguous |= matches!(name.as_str(), "multiedit" | "notebookedit")
        || args["replace_all"] == true
        || args["replaceAll"] == true
        || args["edits"].is_array();
    if name == "filechange"
        && let Some(changes) = args.as_array().or_else(|| args["changes"].as_array())
    {
        for change in changes {
            if let Some(path) = change["path"].as_str() {
                let kind = &change["kind"];
                let action = match kind["type"].as_str().or_else(|| kind.as_str()) {
                    Some("delete") => Action::Delete,
                    Some("add") => Action::Create,
                    Some("update") | None => Action::Edit,
                    Some(_) => {
                        inventory.ambiguous = true;
                        Action::Edit
                    }
                };
                inventory.ambiguous |= !kind["move_path"].is_null() || !kind["movePath"].is_null();
                record(
                    inventory,
                    path,
                    action,
                    change["diff"].as_str().unwrap_or_default(),
                    None,
                );
            } else {
                inventory.ambiguous = true;
            }
        }
        return;
    }
    let patch = field(args, &["patch", "patchText", "input"])
        .or_else(|| args.as_str())
        .unwrap_or(&tool.input);
    if !matches!(name.as_str(), "write" | "write_file")
        && patch.trim_start().starts_with("*** Begin Patch")
    {
        patch_files(patch, inventory);
        return;
    }
    let listed = args["paths"]
        .as_array()
        .or_else(|| display["paths"].as_array());
    let mut paths = listed
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    inventory.ambiguous |= listed.is_some_and(|list| list.len() != paths.len());
    if paths.is_empty() {
        if let Some(path) = field(
            args,
            &[
                "file_path",
                "filePath",
                "path",
                "TargetFile",
                "target_file",
                "notebook_path",
            ],
        ) {
            paths.push(path);
        } else if let Some(locations) = display["locations"].as_array() {
            paths.extend(locations.iter().filter_map(|loc| loc["path"].as_str()));
        }
    }
    if let [path] = paths.as_slice() {
        inventory.ambiguous |= display["locations"].as_array().is_some_and(|locations| {
            locations
                .iter()
                .any(|loc| loc["path"].as_str() != Some(*path))
        });
    }
    let action = if matches!(name.as_str(), "write" | "write_file") || display["kind"] == "write" {
        Action::Write(args["content"].as_str().map(|s| s.lines().count()))
    } else {
        Action::Edit
    };
    if name == "filechange" {
        // Codex persists "path\ndiff" sections, with paths in the same
        // order as input.paths. Never assign a combined diff to one file.
        let mut rest = paths
            .first()
            .and_then(|path| tool.output.strip_prefix(*path))
            .and_then(|s| s.strip_prefix('\n'))
            .unwrap_or(if paths.len() == 1 { &tool.output } else { "" });
        for (i, &path) in paths.iter().enumerate() {
            let diff = if let Some(next) = paths.get(i + 1) {
                let (diff, tail) = rest.split_once(&format!("\n{next}\n")).unwrap_or_default();
                rest = tail;
                diff
            } else {
                rest
            };
            record(inventory, path, action, diff, None);
        }
    } else if let [path] = paths.as_slice() {
        let counts = display["additions"]
            .as_u64()
            .zip(display["deletions"].as_u64())
            .map(|(a, d)| (a as usize, d as usize));
        inventory.ambiguous |= counts.is_none()
            && (!display["additions"].is_null() || !display["deletions"].is_null());
        let recorded = if display["detail"] == "diff" || tool.output.starts_with("@@ ") {
            Some(tool.output.as_str())
        } else {
            field(args, &["diff", "patch"])
        };
        let replacement;
        let diff = if let Some(recorded) = recorded {
            recorded
        } else {
            replacement = replacement_diff(args).unwrap_or_default();
            &replacement
        };
        record(inventory, path, action, diff, counts);
        // Providers can persist both the intended replacement and a result
        // hunk. Only reconcile them when this could still be the sole edit.
        if recorded.is_some()
            && !inventory.ambiguous
            && let [file] = inventory.files.as_slice()
            && file.counts == Some((1, 1))
            && file.excerpt.is_some()
            && let Some(expected) = replacement_diff(args)
        {
            inventory.ambiguous = file.excerpt != excerpt(&expected);
        }
    } else {
        inventory.ambiguous |= paths.is_empty();
        for path in paths {
            record(inventory, path, action, "", None);
        }
    }
}

fn replacement_diff(input: &Value) -> Option<String> {
    let old = field(input, &["old_string", "oldString", "oldText"])?;
    let new = field(input, &["new_string", "newString", "newText"])?;
    if old.len() + new.len() > 8192
        || old.lines().count() + new.lines().count() > 128
        || input["replace_all"] == true
        || input["replaceAll"] == true
    {
        return None;
    }
    let diff = similar::TextDiff::from_lines(old, new);
    Some(diff.unified_diff().context_radius(0).to_string())
}

fn patch_files(patch: &str, inventory: &mut Inventory) {
    let mut lines = patch.trim().lines();
    if lines.next() != Some("*** Begin Patch") || lines.next_back() != Some("*** End Patch") {
        inventory.ambiguous = true;
        return;
    }
    let mut file = None;
    let mut diff = String::new();
    for line in lines {
        let header = line
            .strip_prefix("*** Add File: ")
            .map(|p| (p, Action::Create))
            .or_else(|| {
                line.strip_prefix("*** Update File: ")
                    .map(|p| (p, Action::Edit))
            })
            .or_else(|| {
                line.strip_prefix("*** Delete File: ")
                    .map(|p| (p, Action::Delete))
            });
        if let Some(header) = header {
            if let Some((path, action)) = file {
                record(inventory, path, action, &diff, None);
            }
            file = Some(header);
            diff.clear();
        } else if let Some(to) = line.strip_prefix("*** Move to: ") {
            if let Some((old, Action::Edit)) = file {
                inventory.files.retain(|entry| entry.path != old);
                file = Some((to, Action::Move));
            }
        } else {
            diff.push_str(line);
            diff.push('\n');
        }
    }
    if let Some((path, action)) = file {
        record(inventory, path, action, &diff, None);
    }
}

fn record(
    inventory: &mut Inventory,
    path: &str,
    action: Action,
    diff: &str,
    counts: Option<(usize, usize)>,
) {
    let files = &mut inventory.files;
    let path = path.strip_prefix("./").unwrap_or(path);
    if files.len() > MAX_FILES
        || validate_file_reference(path).is_err()
        || path.ends_with(['/', '\\'])
        || path.split(['/', '\\']).any(|part| {
            let part = part.to_ascii_lowercase();
            let stem = part.split_once('.').map_or(part.as_str(), |(stem, _)| stem);
            part.starts_with('.') && part != "."
                || part == "auth.json"
                || matches!(
                    stem,
                    "credentials"
                        | "secrets"
                        | "passwords"
                        | "id_rsa"
                        | "id_ed25519"
                        | "id_ecdsa"
                        | "id_dsa"
                )
        })
        || path.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "pem" | "pfx" | "p12" | "key"
            )
        })
        || monocode_core::mono::memory::redact(path) != path
    {
        inventory.ambiguous = true;
        return;
    }
    let action = if diff.lines().any(|line| line == "+++ /dev/null") {
        Action::Delete
    } else {
        action
    };
    let truncated =
        diff.starts_with("… earlier output omitted") || diff.trim_end().ends_with("more lines");
    let counts = counts.or_else(|| {
        (!truncated)
            .then(|| diff_counts(diff))
            .filter(|n| *n != (0, 0))
    });
    let previous = files.iter_mut().find(|f| f.path == path);
    let mut file = Edit {
        path: path.to_owned(),
        action,
        counts,
        excerpt: None,
        repeated: previous.is_some(),
    };
    if action != Action::Delete && !file.media() {
        file.excerpt = excerpt(diff);
        if action == Action::Edit && counts == Some((1, 1)) && file.excerpt.is_some() {
            inventory.ambiguous |= truncated || !effects::single_hunk(path, diff);
        }
    }
    if let Some(previous) = previous {
        *previous = file;
    } else {
        files.push(file);
    }
}

fn excerpt(diff: &str) -> Option<String> {
    let mut added = 0;
    let mut removed = 0;
    let source = diff
        .lines()
        .filter(|s| {
            if s.starts_with('+') && !s.starts_with("+++ ") {
                added += 1;
                added <= 3
            } else if s.starts_with('-') && !s.starts_with("--- ") {
                removed += 1;
                removed <= 3
            } else {
                false
            }
        })
        .take(6)
        .collect::<Vec<_>>()
        .join("\n");
    if source.is_empty() || source.lines().any(|line| line.len() > 160) {
        return None;
    }
    // Don't promote credentials into a preview, including JSON quoted keys.
    let lower = source.replace('İ', "i").to_lowercase();
    let compact = lower.replace(['_', '-'], "");
    let sensitive = [
        "password",
        "passwd",
        "secret",
        "private key",
        "bearer ",
        "token",
        "apikey",
        "passcode",
        "passphrase",
        "privatekey",
        "accesskey",
        "authcode",
        "securitycode",
        "verificationcode",
        "pincode",
        "otpcode",
        "credential",
        "parola",
        "şifre",
        "sifre",
    ]
    .iter()
    .any(|key| compact.contains(key))
        || lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| matches!(word, "pin" | "otp" | "pwd" | "totp" | "cvv" | "cvc"))
        || source.split(|c: char| !c.is_alphanumeric()).any(|word| {
            ["Pin", "PIN", "Otp", "OTP", "Pwd", "CVV"]
                .iter()
                .any(|suffix| word.ends_with(suffix))
        });
    (!sensitive && monocode_core::mono::memory::redact(&source) == source).then_some(source)
}

#[cfg(test)]
mod effects_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn completed(name: &str, input: serde_json::Value) -> ToolCall {
        let mut tool = ToolCall::new("edit", name);
        tool.input = input.to_string();
        tool.state = ToolState::Completed;
        tool
    }

    pub(super) fn showcase(answer: &str, tools: &[&ToolCall]) -> (Vec<ShowcaseItem>, bool) {
        let tree = explain(answer, tools).expect("expected a native explanation");
        tree.validate().unwrap();
        let Node::Showcase { items, compare, .. } = tree else {
            panic!("expected a showcase");
        };
        (items, compare)
    }

    #[test]
    fn result_progress_uses_observed_counts_and_never_claims_incomplete_success() {
        let mut run = completed("exec_command", json!({"cmd":"cargo test --lib"}));
        run.output = "test result: ok. 9 passed; 0 failed; 2 ignored; 4 filtered out\n".into();
        assert!(matches!(
            explain("Testler bitti.", &[&run]),
            Some(Node::Progress {
                value: 9.,
                max: 9.,
                ..
            })
        ));
        run.state = ToolState::Failed;
        assert!(explain("Testler bitti.", &[&run]).is_none());
        run.output
            .push_str("test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured");
        assert!(matches!(
            explain("Bir test kaldı.", &[&run]),
            Some(Node::Progress {
                value: 12.,
                max: 13.,
                color: ThemeColor::Negative,
                ..
            })
        ));
        run.input = "vitest run".into();
        run.output = "Tests  2 failed | 4 passed (6)".into();
        assert!(matches!(
            explain("Test sonucu", &[&run]),
            Some(Node::Progress {
                value: 4.,
                max: 6.,
                ..
            })
        ));
        assert!(explain("Bitti.", &[&run]).is_none());
    }

    #[test]
    fn alternatives_keep_the_original_distinction_and_only_one_visible_sentence() {
        let (items, compare) = showcase(
            "## İki seçenek\n\n- **Yerel** — Çevrimdışı çalışır. Ek ayrıntı burada.\n- **Bulut** — Cihazlar arasında eşitler.",
            &[],
        );
        assert!(compare);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Yerel");
        assert_eq!(items[1].title, "Bulut");
        let visible = format!("{:?} {}", items[0].view, items[0].summary);
        assert!(visible.contains("Çevrimdışı çalışır."));
        assert!(!visible.contains("Ek ayrıntı"));
        assert!(!visible.contains("**"));
        assert!(!visible.contains("eşitler"));
    }

    #[test]
    fn steps_are_one_ordered_flow_instead_of_competing_options() {
        let tree = explain(
            "Adımlar:\n1. Dosyayı aç.\n2. Adı değiştir.\n3. Kaydet.",
            &[],
        )
        .unwrap();
        tree.validate().unwrap();
        assert!(!matches!(tree, Node::Showcase { compare: true, .. }));
        let flow = format!("{tree:?}");
        assert!(flow.find("Dosyayı aç").unwrap() < flow.find("Adı değiştir").unwrap());
        assert!(flow.find("Adı değiştir").unwrap() < flow.find("Kaydet").unwrap());
    }

    #[test]
    fn self_labelled_options_need_no_heading_and_links_only_supply_their_label() {
        let (items, compare) = showcase(
            "- **Option A**: Open [the guide](https://example.org) first.\n- **Option B**: Start offline.",
            &[],
        );
        assert!(compare);
        assert_eq!(items[0].title, "Option A");
        assert!(format!("{items:?}").contains("the guide"));
        assert!(!format!("{items:?}").contains("example.org"));
    }

    #[test]
    fn a_decision_in_the_chat_heading_keeps_bold_option_names() {
        let (items, _) = showcase(
            "> **[Kayıt / Karar gerekli]** İki seçenek var.\n\n- **Yerel** İnternetsiz çalışır.\n- **Bulut** Telefondan da erişirsin.",
            &[],
        );
        assert_eq!(items[0].title, "Yerel");
        assert_eq!(items[1].title, "Bulut");
    }

    #[test]
    fn an_explicit_flow_keeps_every_stage_including_turkish_ordinals() {
        let tree = explain("Akış: İstek → Kuyruk → Sonuç", &[]).unwrap();
        tree.validate().unwrap();
        let flow = format!("{tree:?}");
        assert!(flow.find("İstek").unwrap() < flow.find("Kuyruk").unwrap());
        assert!(flow.find("Kuyruk").unwrap() < flow.find("Sonuç").unwrap());
        let numbered =
            explain("ADIMLAR:\n1. Tarayıcıda 2. sekmeyi aç.\n2. Devam et.", &[]).unwrap();
        assert!(format!("{numbered:?}").contains("2. sekmeyi aç."));
    }

    #[test]
    fn ordinary_lists_quotes_code_and_ambiguous_choices_stay_in_prose() {
        for answer in [
            "Tamam.",
            "Sonuçlar:\n- **Kod** derlendi.\n- **Test** geçti.",
            "1. Elma\n2. Armut",
            "> Seçenekler:\n> - A\n> - B",
            "~~~md\nAdımlar:\n1. Başla\n2. Bitir\n~~~",
            "Seçenekler:\n- [x] Hazır\n- [ ] Eksik",
            "Options:\n- One",
            "Adımlar:\n1. Kur\n   - Alt adım\n2. Başlat",
            "Başka seçenek yok.\n- Sunucu kapalı.\n- Ağ yok.",
            "Bu adım bitti.\n- Arayüz hazır.\n- Kod güncel.",
            "Seçenekler:\n- **Aynı**: Birinci.\n- **Aynı**: İkinci.",
            "Dosya → Klasör",
        ] {
            assert!(explain(answer, &[]).is_none(), "{answer}");
        }
    }

    #[test]
    fn codex_diffs_stay_with_their_paths_and_never_load_source_files() {
        let mut call = completed(
            "fileChange",
            json!({"path":"src/a.rs","paths":["src/a.rs","src/b.rs"]}),
        );
        call.output = "src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -8 +8 @@\n-old()\n+new()\nsrc/b.rs\n@@ -1 +1,2 @@\n same\n+extra()".into();
        let (items, _) = showcase("İki dosya güncellendi.", &[&call]);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "a.rs");
        assert_eq!(items[1].title, "b.rs");
        let Node::Code { source, .. } = &items[0].view else {
            panic!()
        };
        assert!(source.contains("-old()") && source.contains("+new()"));
        assert!(!source.contains("extra"));
        assert!(items[0].summary.contains("+1") && items[0].summary.contains("−1"));
        let Node::Code { source, .. } = &items[1].view else {
            panic!()
        };
        assert!(source.contains("+extra()") && !source.contains("new()"));
    }

    #[test]
    fn real_artifacts_lead_and_deleted_files_have_no_preview() {
        let mut patch = completed("apply_patch", json!(null));
        patch.input = "*** Begin Patch\n*** Update File: main.rs\n@@\n-old\n+new\n*** Add File: art/new.svg\n+<svg/>\n*** Delete File: old.png\n*** End Patch".into();
        let (items, _) = showcase("Düzenledim.", &[&patch]);
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0].view, Node::File { path, .. } if path == "art/new.svg"));
        assert!(
            items
                .iter()
                .any(|item| item.title == "old.png" && !matches!(item.view, Node::File { .. }))
        );
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(i.view, Node::File { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn hermes_counts_survive_truncation_and_sensitive_text_stays_out() {
        let mut call = completed("Edit", json!({"file_path":"src/main.rs"}));
        call.display = Some(json!({"detail":"diff","additions":51,"deletions":4}));
        call.output = "-old\n+token = private_value\n… 50 more lines".into();
        let (items, _) = showcase("Düzenledim.", &[&call]);
        assert!(items[0].summary.contains("+51") && items[0].summary.contains("−4"));
        assert!(!format!("{items:?}").contains("private_value"));
    }

    #[test]
    fn only_completed_explicit_edits_can_create_an_artifact() {
        let input = json!({"file_path":"art/mock.png"});
        for name in [
            "Read",
            "Bash",
            "commandExecution",
            "Search",
            "Edit art/mock.png",
        ] {
            let mut call = completed(name, input.clone());
            call.output = "*** Add File: mock.svg\n+file".into();
            assert!(explain("Hazır.", &[&call]).is_none(), "{name}");
        }
        let mut call = completed("Write", input);
        for state in [ToolState::Cancelled, ToolState::Failed, ToolState::Running] {
            call.state = state;
            assert!(explain("Hazır.", &[&call]).is_none());
        }
        for path in [
            "../secret.svg",
            "https://site/x.png",
            ".env",
            ".ssh/secret.png",
            "a\0.svg",
        ] {
            let bad = completed("Write", json!({"file_path":path}));
            assert!(explain("Hazır.", &[&bad]).is_none(), "{path}");
        }
    }

    #[test]
    fn repeated_edits_use_the_latest_replacement_and_never_claim_a_net_diff() {
        let a = completed(
            "Edit",
            json!({"file_path":"src/main.rs","old_string":"a","new_string":"b"}),
        );
        let b = completed(
            "Edit",
            json!({"file_path":"src/main.rs","old_string":"b","new_string":"c"}),
        );
        let (items, compare) = showcase("Güncelledim.", &[&a, &b]);
        assert!(!compare);
        assert_eq!(items.len(), 1);
        let Node::Code { source, .. } = &items[0].view else {
            panic!()
        };
        assert!(source.contains("-b") && source.contains("+c") && !source.contains("-a"));
        assert!(items[0].summary.contains("Son"));
    }

    #[test]
    fn two_acp_artifacts_can_be_compared_without_accessing_disk() {
        let mut call = completed("Yeni çizimler", json!({}));
        call.display = Some(json!({"kind":"edit","locations":[{"path":"a.svg"},{"path":"b.svg"}]}));
        let (items, compare) = showcase("Çizimler hazır.", &[&call]);
        assert!(compare);
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[1].view, Node::File { path, .. } if path == "b.svg"));
    }

    #[test]
    fn historic_desktop_rows_and_file_change_arrays_use_recorded_metadata() {
        let old = completed(
            "Görsel",
            json!({"__desktop":{"kind":"edit"}, "rawInput":{"filePath":"art/out.svg"}}),
        );
        let codex = completed(
            "fileChange",
            json!([
                {"path":"old.svg","kind":{"type":"delete"},"diff":"-old"},
                {"path":"new.rs","kind":{"type":"update"},"diff":"-before\n+after"}
            ]),
        );
        let (items, compare) = showcase("Tamam.", &[&old, &codex]);
        assert!(!compare);
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0].view, Node::File { path, .. } if path == "art/out.svg"));
        assert!(matches!(&items[1].view, Node::Text { text, .. } if text == "Silindi"));
        assert!(matches!(&items[2].view, Node::Code { source, .. } if source == "-before\n+after"));
    }

    #[test]
    fn write_counts_the_result_without_pretending_every_line_is_new() {
        let file = completed(
            "Write",
            json!({"file_path":"README.md","content":"başlık\n\nmetin\n"}),
        );
        let (items, _) = showcase("Kaydettim.", &[&file]);
        assert!(format!("{items:?}").contains("3 satır"));
        assert!(!format!("{items:?}").contains("+3"));
    }

    #[test]
    fn a_move_invalidates_the_old_artifact_and_large_patches_show_both_sides() {
        let old = completed("Write", json!({"file_path":"cover.png"}));
        let edit = completed(
            "apply_patch",
            json!({"patch":"*** Begin Patch\n*** Update File: cover.png\n*** Move to: yeni.png\n*** Update File: main.rs\n@@\n-a\n-b\n-c\n-d\n-e\n-f\n-g\n+new()\n*** End Patch"}),
        );
        let (items, _) = showcase("Taşındı.", &[&old, &edit]);
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0].view, Node::File { path, .. } if path == "yeni.png"));
        assert!(
            matches!(&items[1].view, Node::Code { source, .. } if source.contains("-a") && source.contains("+new()") && source.lines().count() <= 6)
        );
    }

    #[test]
    fn credentials_and_non_edit_payloads_do_not_turn_into_previews() {
        let private = completed("Write", json!({"file_path":"exports/credentials.csv"}));
        let mut wrong = completed("Bash", json!({"path":"art/false.svg"}));
        wrong.display = Some(json!({"kind":"edit"}));
        let secret = completed(
            "Edit",
            json!({"file_path":"config.json","old_string":"{}", "new_string":r#"{"password":"private_value"}"#}),
        );
        let (items, _) = showcase("Güncellendi.", &[&private, &wrong, &secret]);
        assert_eq!(items.len(), 1);
        assert!(!format!("{items:?}").contains("private_value"));
        let source = completed(
            "Edit",
            json!({"file_path":"src/auth.rs","old_string":"a()","new_string":"b()"}),
        );
        let (items, _) = showcase("Kod güncellendi.", &[&source]);
        assert_eq!(items[0].title, "auth.rs");
    }

    #[test]
    fn a_large_turn_has_four_previews_with_distinct_titles_and_an_overflow_list() {
        let many = completed(
            "fileChange",
            json!({"paths":[
                "a/view.svg", "b/view.svg", "c.svg", "d.svg", "e.svg", "f.svg"
            ]}),
        );
        let (items, _) = showcase("Kaydedildi.", &[&many]);
        assert_eq!(items.len(), 5);
        assert_ne!(items[0].title, items[1].title);
        assert!(matches!(&items[4].view, Node::Table { rows, .. } if rows.len() == 2));
        let huge = completed(
            "fileChange",
            json!({"paths":(0..100).map(|n|format!("{n}.svg")).collect::<Vec<_>>()}),
        );
        assert!(explain("Kaydedildi.", &[&huge]).is_none());
    }
}
