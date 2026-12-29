//! Rank prefiltered, complete sentences on a background worker.
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "intelligence/rank.rs"]
mod rank;

const LIMIT: usize = 16;
type Similarities = [[f32; LIMIT]; LIMIT];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layout {
    Summary,
    Options,
    Steps,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) primary: usize,
    pub(crate) related: Vec<usize>,
    pub(crate) layout: Layout,
    pub(crate) on_device: bool,
}

pub(super) fn quick(sentences: &[String]) -> Option<Plan> {
    select(sentences, &AtomicBool::new(false), false)
}

pub(crate) fn infer(sentences: &[String], cancel: &AtomicBool) -> Option<Plan> {
    select(sentences, cancel, !cfg!(test))
}

fn select(sentences: &[String], cancel: &AtomicBool, use_model: bool) -> Option<Plan> {
    // Reject the whole batch. Truncating or skipping entries could change a
    // negation or point a valid index at the wrong original sentence.
    if cancel.load(Ordering::Relaxed)
        || !(1..=LIMIT).contains(&sentences.len())
        || sentences.iter().any(|s| {
            s.len() > 4 * 210
                || s.chars().count() > 210
                || s.trim().is_empty()
                || s.chars().any(char::is_control)
        })
    {
        return None;
    }
    let lower: Vec<_> = sentences
        .iter()
        .map(|s| s.replace('İ', "i").to_lowercase())
        .collect();
    let cues: Vec<_> = lower.iter().map(|s| cue(s)).collect();
    let mut native = Native::default();
    if use_model && sentences.len() > 1 {
        native.analyze(sentences, cancel);
    }
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let plan = model_plan(native.selection, &cues)
        .unwrap_or_else(|| rank::offline(&lower, &cues, native.similarities));
    (!cancel.load(Ordering::Relaxed)).then_some(plan)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cue {
    Plain,
    Lead,
    Warning,
    Number(Layout, usize),
    Next(Layout),
    Last,
}

impl Cue {
    fn marked(&self) -> bool {
        matches!(self, Cue::Number(..) | Cue::Next(_) | Cue::Last)
    }
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

// Only explicit markers can justify a structured layout without a language
// model. Bare list numbers and words like "ilk" also occur in ordinary prose.
fn cue(line: &str) -> Cue {
    use Layout::{Options, Steps};
    let mut tokens = words(line);
    let first = tokens.next().unwrap_or_default();
    let second = tokens.next().unwrap_or_default();
    let ordinal = |word: &str| match word {
        "ilk" | "birinci" | "first" | "one" | "a" => Some(1),
        "ikinci" | "second" | "two" | "b" => Some(2),
        "üçüncü" | "third" | "three" | "c" => Some(3),
        "dördüncü" | "fourth" | "four" | "d" => Some(4),
        "beşinci" | "fifth" | "five" | "e" => Some(5),
        _ => word.parse::<usize>().ok(),
    };
    let kind = |word: &str| match word {
        "seçenek" | "seçeneği" | "alternatif" | "option" | "alternative" => Some(Options),
        "adım" | "adim" | "aşama" | "step" | "stage" => Some(Steps),
        _ => None,
    };
    if let Some((layout, index)) = kind(first)
        .zip(ordinal(second))
        .or_else(|| kind(second).zip(ordinal(first)))
    {
        return Cue::Number(layout, index);
    }
    match (first, second) {
        (
            "özetle" | "kısaca" | "önerim" | "sonuç" | "özet" | "öneri" | "result" | "summary"
            | "recommendation" | "takeaway",
            _,
        )
        | ("bottom", "line")
        | ("i", "recommend") => Cue::Lead,
        ("uyarı" | "dikkat" | "warning" | "caution" | "caveat", _) => Cue::Warning,
        ("önce" | "öncelikle" | "first" | "firstly", _) | ("ilk", "olarak") => {
            Cue::Number(Steps, 1)
        }
        ("bir", "seçenek" | "alternatif") => Cue::Number(Options, 1),
        ("diğer" | "başka" | "another" | "other", noun) if kind(noun) == Some(Options) => {
            Cue::Next(Options)
        }
        ("sonra" | "ardından" | "then", _) | ("daha", "sonra") => Cue::Next(Steps),
        ("next", _) if line.starts_with("next,") => Cue::Next(Steps),
        ("son", "olarak") | ("en", "son") | ("finally" | "lastly", _) => Cue::Last,
        _ => Cue::Plain,
    }
}

fn group(cues: &[Cue]) -> Option<(Layout, Vec<usize>)> {
    let indices: Vec<_> = (0..cues.len()).filter(|&i| cues[i].marked()).collect();
    let Cue::Number(layout, 1) = cues[*indices.first()?] else {
        return None;
    };
    if !(2..=4).contains(&indices.len())
        || !indices.iter().enumerate().all(|(position, &i)| {
            i == indices[0] + position
                && match cues[i] {
                    Cue::Number(kind, n) => kind == layout && n == position + 1,
                    Cue::Next(kind) => layout == kind,
                    Cue::Last => layout == Layout::Steps && position + 1 == indices.len(),
                    _ => false,
                }
        })
    {
        return None;
    }
    Some((layout, indices))
}

// ChatIntelligence.swift returns [layout, primary, count, up to four indices].
// All zeros means no model selection. Embeddings never set on_device.
#[derive(Default)]
struct Native {
    selection: [u8; 7],
    similarities: Similarities,
}

impl Native {
    #[cfg(target_os = "macos")]
    fn analyze(&mut self, sentences: &[String], cancel: &AtomicBool) {
        use std::ffi::c_void;
        unsafe extern "C" {
            fn mc_chat_intelligence(
                text: *const u8,
                length: usize,
                flag: *const c_void,
                cancelled: unsafe extern "C" fn(*const c_void) -> bool,
                selection: *mut u8,
                similarities: *mut f32,
            );
        }

        unsafe extern "C" fn cancelled(flag: *const c_void) -> bool {
            // SAFETY: Only called synchronously with the live flag below.
            unsafe { &*flag.cast::<AtomicBool>() }.load(Ordering::Relaxed)
        }

        let text = sentences.join("\n");
        // SAFETY: No control characters in a sentence. The bridge copies UTF-8
        // before launching a task, borrows the flag only on this worker, and
        // writes at most 7 bytes and 16x16 floats before returning.
        unsafe {
            mc_chat_intelligence(
                text.as_ptr(),
                text.len(),
                std::ptr::from_ref(cancel).cast(),
                cancelled,
                self.selection.as_mut_ptr(),
                self.similarities.as_mut_ptr().cast(),
            );
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn analyze(&mut self, _sentences: &[String], _cancel: &AtomicBool) {}
}

fn model_plan(raw: [u8; 7], cues: &[Cue]) -> Option<Plan> {
    let layout = match raw[0] {
        1 => Layout::Summary,
        2 => Layout::Options,
        3 => Layout::Steps,
        _ => return None,
    };
    let primary = usize::from(raw[1]);
    let related: Vec<_> = raw[3..]
        .get(..usize::from(raw[2]))?
        .iter()
        .copied()
        .map(usize::from)
        .collect();
    if primary >= cues.len()
        || related.iter().any(|&i| i >= cues.len())
        || related.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return None;
    }
    if matches!(
        cues[primary],
        Cue::Next(Layout::Steps) | Cue::Last | Cue::Number(Layout::Steps, 2..)
    ) {
        return None;
    }
    if layout == Layout::Summary {
        if related.len() > 3 || related.contains(&primary) {
            return None;
        }
    } else {
        if related.len() < 2 || (layout == Layout::Steps && related[1..].contains(&primary)) {
            return None;
        }
        // Let the model recognize implicit alternatives, but never contradict
        // explicit numbering, skip a marked stage or reorder a sequence.
        if cues.iter().any(Cue::marked) {
            let (kind, indices) = group(cues)?;
            if kind != layout || indices != related {
                return None;
            }
        }
    }
    Some(Plan {
        primary,
        related,
        layout,
        on_device: true,
    })
}

#[cfg(test)]
#[path = "intelligence/tests.rs"]
mod tests;
