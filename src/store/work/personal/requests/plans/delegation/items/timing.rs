//! References count human deliverables, never calls, completions or a team's
//! local steps. Resolve them against the frozen order of the source.
use super::*;
use crate::store::work::personal::parse_display_ordinal;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Reference {
    Previous,
    Number(u64),
    Ambiguous,
}

pub(super) fn independent(text: &str) -> bool {
    any(
        text,
        &[
            "不用等",
            "不必等",
            "无需等",
            "别等",
            "不要等",
            "不依赖",
            "without waiting",
            "do not wait",
            "don't wait",
            "independent of",
        ],
    )
}

fn chinese(before: &str, rest: &str) -> Option<Reference> {
    let (raw, tail) = rest.split_once('项')?;
    if raw.contains('第') {
        return None;
    }
    let tail = tail.trim_start();
    if ![
        "验收后",
        "验收通过",
        "通过后",
        "完成后",
        "做完后",
        "完成再",
        "验收再",
    ]
    .iter()
    .any(|s| tail.starts_with(s))
        && !["等", "等待", "依赖", "基于", "验收"]
            .iter()
            .any(|s| before.ends_with(s))
    {
        return None;
    }
    if before.ends_with(['和', '、', '或', '及', '与']) && before.contains('第') {
        return Some(Reference::Ambiguous);
    }
    let raw = raw.trim();
    let number = if raw.chars().all(|c| c.is_ascii_digit()) {
        raw.parse().ok()
    } else if raw.chars().all(|c| "一二两三四五六七八九十".contains(c)) {
        parse_display_ordinal(&format!("第{raw}项"))
            .or_else(|| quantity(raw))
            .map(|n| n as u64)
    } else {
        None
    };
    Some(number.map_or(Reference::Ambiguous, Reference::Number))
}

fn english(clause: &str) -> Option<Reference> {
    let object = [
        "after i accept ",
        "once i accept ",
        "after i have accepted ",
        "once i've accepted ",
        "after i've accepted ",
        "once i have accepted ",
        "after the ",
        "once the ",
    ]
    .iter()
    .find_map(|s| clause.split_once(s).map(|(_, rest)| rest.trim()))?;
    let object = object.strip_prefix("the ").unwrap_or(object);
    let object = object.strip_prefix("item ").unwrap_or(object);
    let (word, tail) = object.split_once(' ').unwrap_or((object, ""));
    if matches!(word, "it" | "previous" | "prior") {
        return Some(Reference::Previous);
    }
    let raw = word.trim_start_matches('#');
    let number = raw
        .parse()
        .ok()
        .or_else(|| parse_display_ordinal(raw).map(|n| n as u64));
    if number.is_none() && !raw.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let tail = tail.trim_start();
    let (noun, rest) = tail.split_once(' ').unwrap_or((tail, ""));
    let tail = match noun {
        "one" | "item" | "order" | "assignment" | "result" | "task" | "delivery"
        | "deliverable" => rest.trim_start(),
        _ => tail,
    };
    if tail.starts_with("and ") || tail.starts_with("or ") {
        return Some(Reference::Ambiguous);
    }
    if !tail.is_empty()
        && !["is ", "has ", "please ", "then ", "assign ", "ask "]
            .iter()
            .any(|p| tail.starts_with(p))
    {
        return None;
    }
    Some(number.map_or(Reference::Ambiguous, Reference::Number))
}

pub(super) fn reference(text: &str) -> Option<Reference> {
    text.split([',', '，', '。', '.', ';', '；', '\n'])
        .filter(|s| !independent(s))
        .flat_map(|s| {
            s.match_indices('第')
                .filter_map(move |(i, m)| chinese(&s[..i], &s[i + m.len()..]))
                .chain(english(s))
        })
        .reduce(|a, b| if a == b { a } else { Reference::Ambiguous })
}

pub(super) fn prefix(text: &str) -> bool {
    ["第", "等第", "等待第", "在第", "after ", "once "]
        .iter()
        .any(|s| text.starts_with(s))
        && reference(text).is_some()
}

pub(super) fn listed(entry: &str, heading: &str, index: usize) -> bool {
    if independent(entry) {
        return false;
    }
    (index > 0
        && !independent(heading)
        && (dependency(heading)
            || any(
                heading,
                &[
                    "按顺序",
                    "依次",
                    "按序",
                    "逐项",
                    "in order",
                    "in sequence",
                    "one after another",
                ],
            )))
        || any(
            entry,
            &["前一项", "上一项", "previous item", "previous task"],
        )
        || [
            "然后",
            "接下来",
            "完成后",
            "验收后",
            "通过后",
            "再给",
            "then ",
            "then,",
            "after acceptance",
            "once accepted",
        ]
        .iter()
        .any(|s| entry.trim_start().starts_with(s))
}

pub(super) fn bind(
    constraints: &mut Value,
    slot: u64,
    reference: Option<Reference>,
    ordered: bool,
) {
    match reference {
        Some(Reference::Number(n)) if n > 0 && n <= slot => constraints["after"] = json!(n - 1),
        Some(Reference::Number(_) | Reference::Ambiguous) => {
            constraints["clarify_after"] = json!(true)
        }
        _ if slot > 0 && (ordered || reference == Some(Reference::Previous)) => {
            constraints["after"] = json!(slot - 1)
        }
        _ => {}
    }
}
