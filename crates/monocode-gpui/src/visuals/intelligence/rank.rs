//! Weighted TextRank for salience, then maximal marginal relevance (MMR)
//! for diverse supporting sentences. All scores stay local to this call.
use super::{Cue, Layout, Plan, Similarities, group, words};
use std::collections::BTreeSet;

fn terms(line: &str) -> BTreeSet<&str> {
    const STOP: &[&str] = &[
        "ve", "veya", "bir", "için", "ile", "bu", "şu", "da", "de", "daha", "çok", "gibi",
        "olarak", "sonuç", "özetle", "önerim", "the", "an", "of", "in", "is", "are", "was", "it",
        "and", "or", "for", "to", "on", "with", "this", "that", "result", "summary",
    ];
    words(line)
        .filter(|word| word.chars().nth(1).is_some() && !STOP.contains(word))
        // Share a prefix feature across inflections while retaining the full
        // word. "Yüklendi" and "yüklenmedi" must not count as duplicates.
        .flat_map(|word| {
            let prefix = word.char_indices().nth(6).map(|(end, _)| &word[..end]);
            std::iter::once(word).chain(prefix)
        })
        .collect()
}

fn similarities(lines: &[String], mut edges: Similarities) -> Similarities {
    let terms: Vec<_> = lines.iter().map(|line| terms(line)).collect();
    for (i, a) in terms.iter().enumerate() {
        for (j, b) in terms[..i].iter().enumerate() {
            let shared = a.intersection(b).count() as f32;
            let lexical = shared / ((a.len() * b.len()).max(1) as f32).sqrt();
            // Discount weak embedding matches. A missing embedding leaves
            // the lexical cosine unchanged.
            let semantic = ((edges[i][j] - 0.45) / 0.55).clamp(0., 1.);
            let weight = lexical.max(semantic);
            edges[i][j] = weight;
            edges[j][i] = weight;
        }
    }
    edges
}

fn textrank(edges: &Similarities, n: usize) -> Vec<f32> {
    let totals: Vec<f32> = edges[..n].iter().map(|row| row[..n].iter().sum()).collect();
    let mut rank = vec![1.; n];
    for _ in 0..48 {
        let mut next = vec![0.15; n];
        for (i, &weight) in totals.iter().enumerate() {
            for (j, score) in next.iter_mut().enumerate() {
                let share = if weight > 0. {
                    edges[i][j] / weight
                } else {
                    1. / n as f32
                };
                *score += 0.85 * rank[i] * share;
            }
        }
        let stable = rank.iter().zip(&next).all(|(a, b)| (a - b).abs() < 0.0001);
        rank = next;
        if stable {
            break;
        }
    }
    rank
}

pub(super) fn offline(lines: &[String], cues: &[Cue], embeddings: Similarities) -> Plan {
    let lead = cues.iter().position(|c| *c == Cue::Lead);
    if let Some((layout, related)) = group(cues) {
        return Plan {
            primary: lead.unwrap_or(related[0]),
            related,
            layout,
            on_device: false,
        };
    }

    let n = lines.len();
    let edges = similarities(lines, embeddings);
    let rank = textrank(&edges, n);
    let best = (0..n)
        .rev()
        .max_by(|&a, &b| rank[a].total_cmp(&rank[b]))
        .unwrap_or(0);
    let ambiguous = cues.iter().any(Cue::marked);
    // An incomplete sequence must not be abridged into apparently valid steps.
    let primary = lead.unwrap_or(if ambiguous { 0 } else { best });
    let mut related = Vec::new();
    if let Some(i) = cues.iter().position(|c| *c == Cue::Warning)
        && i != primary
    {
        related.push(i);
    }
    while !ambiguous && related.len() < 3 {
        let mut next = None;
        let mut threshold = 0.;
        for i in 0..n {
            let relevance = edges[primary][i];
            if i == primary || related.contains(&i) || relevance < 0.18 {
                continue;
            }
            let overlap = related.iter().fold(relevance, |v, &j| v.max(edges[i][j]));
            let score = 0.7 * (0.5 * rank[i] / rank[best] + 0.5 * relevance) - 0.3 * overlap;
            if overlap < 0.9 && score > threshold {
                next = Some(i);
                threshold = score;
            }
        }
        let Some(i) = next else { break };
        related.push(i);
    }
    related.sort_unstable();
    Plan {
        primary,
        related,
        layout: Layout::Summary,
        on_device: false,
    }
}
