//! Explain only what the edit proves. Never read files, evaluate expressions,
//! or infer a runtime result from a name, a comment, or the assistant's prose.
use super::{Action, Edit};
use monocode_core::visual::{Node, Shape, ShowcaseItem, ThemeColor};

// The inventory is stably sorted with media first. Keep the usual file cards
// for everything after the pair, including the code that produced the images.
pub(super) fn leading_items(files: &[Edit]) -> Option<Vec<ShowcaseItem>> {
    match files {
        [file] if file.action == Action::Edit && !file.repeated && file.counts == Some((1, 1)) => {
            Some(vec![literal(file)?])
        }
        [a, b, rest @ ..] if b.media() && !rest.first().is_some_and(Edit::media) => images(a, b),
        _ => None,
    }
}

// Check the unabridged record, not the bounded, header-free preview. A removal
// and an addition in separate places do not establish a replacement.
pub(super) fn single_hunk(path: &str, diff: &str) -> bool {
    let mut lines = diff.lines().peekable();
    if lines.peek().is_some_and(|line| line.starts_with("--- ")) {
        for (header, side) in [("--- ", "a/"), ("+++ ", "b/")] {
            let Some(name) = lines.next().and_then(|line| line.strip_prefix(header)) else {
                return false;
            };
            if name != path && name.strip_prefix(side) != Some(path) {
                return false;
            }
        }
    }
    let mut expected = None;
    if let Some(header) = lines.next_if(|line| line.starts_with("@@"))
        && header != "@@"
    {
        let Some(ranges) = header
            .strip_prefix("@@ -")
            .and_then(|s| s.split_once(" @@"))
        else {
            return false;
        };
        let Some((old, new)) = ranges.0.split_once(" +") else {
            return false;
        };
        let (start, count) = old.split_once(',').unwrap_or((old, "1"));
        if old != new || !matches!(start.parse::<usize>(), Ok(1..)) {
            return false;
        }
        let Ok(count) = count.parse::<usize>() else {
            return false;
        };
        expected = Some(count);
    }
    let mut context = 0;
    while lines.next_if(|line| line.starts_with(' ')).is_some() {
        context += 1;
    }
    const NO_NEWLINE: &str = "\\ No newline at end of file";
    if !lines.next().is_some_and(|line| line.starts_with('-')) {
        return false;
    }
    let missing = lines.next_if_eq(&NO_NEWLINE).is_some();
    if !lines.next().is_some_and(|line| line.starts_with('+'))
        || lines.next_if_eq(&NO_NEWLINE).is_some() != missing
    {
        return false;
    }
    for line in lines {
        if !line.starts_with(' ') {
            return false;
        }
        context += 1;
    }
    expected.is_none_or(|count| count == context + 1)
}

fn literal(file: &Edit) -> Option<ShowcaseItem> {
    // Only the two already redaction-checked lines may reach the native tree.
    let source = file.excerpt.as_deref()?;
    let (old, new) = source.split_once('\n')?;
    let filename = file.path.rsplit(['/', '\\']).next()?;
    let (_, ext) = filename.rsplit_once('.')?;
    let css = ext == "css";
    let delimiter = if css { ':' } else { '=' };
    let (lhs, old) = old
        .strip_prefix('-')?
        .trim()
        .strip_suffix(';')?
        .split_once(delimiter)?;
    let (rhs, new) = new
        .strip_prefix('+')?
        .trim()
        .strip_suffix(';')?
        .split_once(delimiter)?;
    let (old, new) = (old.trim(), new.trim());
    if lhs.trim() != rhs.trim() || old == new {
        return None;
    }
    let boolean = matches!((old, new), ("true", "false") | ("false", "true"));
    let name = target(lhs.trim(), ext, boolean)?;
    let (view, summary) = if boolean {
        (
            values(old, new, None),
            format!("{filename}  ·  Mantıksal değer"),
        )
    } else {
        let unit = if css { "px" } else { "" };
        let before = integer(old.strip_suffix(unit)?)?;
        let after = integer(new.strip_suffix(unit)?)?;
        let delta = if after > before {
            format!("+{}{unit}", after - before)
        } else {
            format!("−{}{unit}", before - after)
        };
        let view = if !css && before.max(after) <= 12 {
            count(before, after, &delta)
        } else {
            values(old, new, Some(&delta))
        };
        (view, format!("{filename}  ·  Fark {delta}"))
    };
    Some(ShowcaseItem {
        title: format!("{name}  ·  {old} → {new}"),
        summary,
        view,
        details: Some(Node::Code {
            source: source.to_owned(),
            language: "diff".into(),
            start_line: 1,
        }),
    })
}

fn integer(value: &str) -> Option<u16> {
    let number = value.parse::<u16>().ok()?;
    // Reject signs and leading zeroes, which can change the numeric base.
    (number.to_string() == value).then_some(number)
}

fn target<'a>(lhs: &'a str, ext: &str, boolean: bool) -> Option<&'a str> {
    if ext == "css" {
        return (!boolean
            && matches!(
                lhs,
                "gap"
                    | "row-gap"
                    | "column-gap"
                    | "padding"
                    | "margin"
                    | "width"
                    | "height"
                    | "max-width"
                    | "max-height"
                    | "min-width"
                    | "min-height"
                    | "font-size"
                    | "line-height"
                    | "border-width"
                    | "border-radius"
            ))
        .then_some(lhs);
    }
    let declaration = match ext {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => {
            let lhs = lhs.strip_prefix("export ").unwrap_or(lhs);
            let (keyword, name) = lhs.split_once(' ')?;
            if !matches!(keyword, "const" | "let" | "var") {
                return None;
            }
            name
        }
        "rs" => lhs
            .strip_prefix("let ")
            .or_else(|| lhs.strip_prefix("const "))?,
        _ => return None,
    };
    let name = if let Some((name, ty)) = declaration.split_once(':') {
        match (ext, boolean, ty.trim()) {
            ("ts" | "tsx" | "mts" | "cts", true, "boolean")
            | ("ts" | "tsx" | "mts" | "cts", false, "number")
            | ("rs", true, "bool")
            | ("rs", false, "usize" | "isize" | "i32" | "u32" | "i64" | "u64") => {}
            _ => return None,
        }
        name.trim()
    } else {
        declaration.trim()
    };
    (name.len() <= 48
        && name.starts_with(|c: char| c == '_' || c.is_alphabetic())
        && name.chars().all(|c| c == '_' || c.is_alphanumeric()))
    .then_some(name)
}

// Both rows share an origin and pitch. The common units stay neutral. An
// increase highlights the added units, a decrease the units that disappeared.
fn count(before: u16, after: u16, delta: &str) -> Node {
    use ThemeColor::{Accent, Ink, Muted};
    let largest = before.max(after);
    let pitch = (278. / f32::from(largest)).min(48.);
    let end = 92. + pitch * f32::from(largest);
    let mut shapes = Vec::new();
    for (label, n, y) in [("Önce", before, 32.), ("Sonra", after, 88.)] {
        shapes.push(Shape::Label {
            x: 8.,
            y: y + 4.,
            text: label.into(),
            size: Some(monocode_core::visual::TextSize::Small),
            color: Muted,
        });
        shapes.push(Shape::Label {
            x: 62.,
            y: y + 4.,
            text: n.to_string(),
            size: Some(monocode_core::visual::TextSize::Subtitle),
            color: Ink,
        });
        for index in 0..n {
            shapes.push(Shape::Circle {
                x: 92. + pitch * (f32::from(index) + 0.5),
                y,
                radius: pitch * 0.35,
                color: if index >= before.min(after) {
                    Accent
                } else {
                    Muted
                },
            });
        }
    }
    shapes.push(Shape::Label {
        x: end + 12.,
        y: 92.,
        text: delta.into(),
        size: Some(monocode_core::visual::TextSize::Subtitle),
        color: Accent,
    });
    Node::Canvas {
        width: end + 64.,
        height: 120.,
        shapes,
    }
}

fn values(old: &str, new: &str, delta: Option<&str>) -> Node {
    let stat = |label: &str, value: &str, color| Node::Stat {
        label: label.into(),
        value: value.into(),
        color,
        detail: None,
        delta: None,
        trend: vec![],
        lower_is_better: false,
    };
    let mut children = vec![
        stat("Önce", old, ThemeColor::Muted),
        stat("Sonra", new, ThemeColor::Ink),
    ];
    if let Some(delta) = delta {
        children.push(stat("Fark", delta, ThemeColor::Accent));
    }
    Node::Grid {
        columns: children.len(),
        children,
        gap: 16.,
    }
}

fn images(a: &Edit, b: &Edit) -> Option<Vec<ShowcaseItem>> {
    if a.repeated || b.repeated || a.action == Action::Move || b.action == Action::Move {
        return None;
    }
    let (base_a, ext_a) = a.path.rsplit_once('.')?;
    let (base_b, ext_b) = b.path.rsplit_once('.')?;
    if !ext_a.eq_ignore_ascii_case(ext_b)
        || !matches!(
            ext_a.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "svg" | "gif" | "webp" | "bmp" | "ico" | "apng"
        )
    {
        return None;
    }
    fn split(path: &str) -> (&str, &str) {
        path.split_at(path.rfind(['/', '\\']).map_or(0, |i| i + 1))
    }
    let (dir_a, name_a) = split(base_a);
    let (dir_b, name_b) = split(base_b);
    if dir_a != dir_b {
        return None;
    }
    let name_a = name_a.replace('İ', "i").to_lowercase();
    let name_b = name_b.replace('İ', "i").to_lowercase();
    let separators = ['-', '_', '.', ' '];
    let mut right = name_b.split(separators);
    let markers = [
        ("old", "new"),
        ("before", "after"),
        ("eski", "yeni"),
        ("önce", "sonra"),
        ("once", "sonra"),
    ];
    let mut pair = None;
    for x in name_a.split(separators) {
        let y = right.next()?;
        if x == y && !markers.iter().any(|&(old, new)| x == old || x == new) {
            continue;
        }
        if pair.is_some() {
            return None;
        }
        pair = if markers.contains(&(x, y)) {
            Some((a, b))
        } else if markers.contains(&(y, x)) {
            Some((b, a))
        } else {
            return None;
        };
    }
    if right.next().is_some() {
        return None;
    }
    let (before, after) = pair?;
    let item = |file: &Edit, label: &str| {
        let mut item = file.item(label.into());
        let name = file.path.rsplit(['/', '\\']).next().unwrap_or(&file.path);
        if item.summary.is_empty() {
            item.summary = name.to_owned();
        } else {
            item.summary = format!("{name}  ·  {}", item.summary);
        }
        item
    };
    Some(vec![item(before, "Önce"), item(after, "Sonra")])
}
