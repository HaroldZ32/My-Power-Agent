//! Explicit filesystem limits can only narrow a separately authorized goal.
//! Read them from the authenticated item, never a model's summary or plan.
use super::*;
use crate::snapshot::{includes, writable_path};

const UNCLEAR: &str = "clarify_user_write_paths";
const OUTSIDE: &str = "outside_user_write_scope";

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    Only,
    Except,
}

fn any(text: &str, markers: &[&str]) -> bool {
    markers.iter().any(|m| text.contains(m))
}

fn rule(before: &str, after: &str) -> Option<Rule> {
    let before = before.rsplit([',', '，']).next()?.trim();
    let writes = any(
        before,
        &[
            "改", "动", "写", "编辑", "变更", "路径", "文件", "新增", "edit", "modif", "chang",
            "writ", "touch", "updat", "path", "file",
        ],
    );
    // A free-standing prohibition differs from the distributive “分别”.
    let stop = before
        .match_indices('别')
        .any(|(pos, _)| !before[..pos].ends_with('分'));
    if any(before, &["排除", "except", "excluding", "exclude "])
        || stop && writes
        || (writes
            && any(
                before,
                &[
                    "不要",
                    "不许",
                    "不得",
                    "禁止",
                    "勿",
                    "不改",
                    "不动",
                    "不写",
                    "do not ",
                    "don't ",
                    "never ",
                    "must not ",
                    "without ",
                ],
            ))
        || [
            "除外",
            "保持不动",
            "保持不变",
            "不要改",
            "不要动",
            "不许改",
            "不得",
            "禁止",
            "别碰",
            "别动",
            "must not",
        ]
        .iter()
        .any(|word| after.starts_with(word))
    {
        return Some(Rule::Except);
    }
    // Limit markers only constrain the literal which follows them. Neither
    // an ordinary filename nor a quoted example is a new authorization.
    if (writes && any(before, &["只", "仅", "only", "限定在", "限制在"]))
        || [
            "仅限",
            "只限",
            "只在",
            "仅在",
            "仅允许",
            "只允许",
            "limited to",
            "restricted to",
            "only",
        ]
        .iter()
        .any(|m| before.ends_with(m))
        || before.contains("limit ") && before.ends_with("to")
        || after.starts_with("以外") && any(after, &["别", "不", "禁止"])
        || after.trim_end_matches('.') == "only"
    {
        return Some(Rule::Only);
    }
    None
}

fn path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-./*?~\\".contains(c)
}

fn path_like(token: &str, policy: Option<&[String]>) -> bool {
    token.contains(['/', '\\', '*', '?'])
        || token
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.bytes().any(|b| b.is_ascii_alphabetic()))
        || policy.is_some_and(|p| {
            p.iter().any(|v| {
                v == token
                    || v.strip_prefix(token)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        })
}

fn connector(raw: &str) -> bool {
    let gap = raw.trim_matches(|c: char| c.is_whitespace() || "、,，'\"“”\x60".contains(c));
    matches!(gap, "" | "和" | "与" | "及" | "以及" | "and" | "&")
}

fn quoted_name(raw: &str, start: usize) -> Option<&str> {
    let mut prefix = raw[..start].chars().rev();
    let closing = match prefix.next()? {
        '“' => '”',
        '‘' => '’',
        '「' => '」',
        '『' => '』',
        '\'' if prefix.next().is_some_and(char::is_alphabetic) => return None,
        mark @ ('\'' | '"' | '\x60') => mark,
        _ => return None,
    };
    Some(raw[start..].split_once(closing)?.0)
}

// A preamble can limit several projects. Never forward a quoted instruction
// or an example as a common clause. A literal quoted path can be shared.
pub(super) fn shared_limit(raw: &str, quoted: &[String]) -> bool {
    quoted.iter().all(|path| {
        path.split('/')
            .next()
            .is_some_and(|root| !root.chars().any(char::is_whitespace))
            && path_like(path, None)
            && writable_path(path)
    }) && !matches!(resolve([raw], None, &[]), Ok(None))
}

#[derive(Default)]
struct Limits {
    only: Option<Vec<String>>,
    except: Vec<String>,
}

impl Limits {
    fn clause(
        &mut self,
        raw: &str,
        plain: &str,
        policy: Option<&[String]>,
    ) -> std::result::Result<(), &'static str> {
        let mut paths = Vec::new();
        let mut end = 0;
        let mut previous = None;
        let mut offset = 0;
        for part in raw.split_inclusive(|c| !path_char(c)) {
            let index = offset;
            offset += part.len();
            if index < end {
                continue;
            }
            let token = part.trim_end_matches(|c| !path_char(c));
            // Quotes bind a complete filename. Never authorize the first
            // word as a directory if the actual path contains whitespace.
            let token =
                quoted_name(raw, index).unwrap_or_else(|| token.strip_suffix('.').unwrap_or(token));
            if token.is_empty() {
                continue;
            }
            let before = &plain[end..index];
            let after = plain[index + token.len()..].trim_start();
            if !path_like(token, policy) {
                // A bare name outside the known directories may be a feature
                // rather than a file. Never silently replace it with all grants.
                if raw[index + token.len()..]
                    .trim()
                    .trim_matches(['。', '；', ';', '!', '！', '.'])
                    .is_empty()
                    && rule(before, "") == Some(Rule::Only)
                    && [
                        "改", "写", "编辑", "仅限", "only", "edit", "modify", "touch", "write",
                    ]
                    .iter()
                    .any(|marker| before.trim_end().ends_with(marker))
                {
                    return Err(UNCLEAR);
                }
                continue;
            }
            if previous.is_some() && matches!(before.trim(), "" | "or" | "或" | "或者") {
                return Err(UNCLEAR);
            }
            let current = rule(before, after).or_else(|| previous.filter(|_| connector(before)));
            previous = current;
            end = index + token.len();
            let Some(current) = current else { continue };
            let path = token.strip_prefix("./").unwrap_or(token);
            let path = path.strip_suffix('/').unwrap_or(path);
            // A token cut at a special character or a non-ASCII component
            // must not accidentally turn a file into its parent directory.
            let tail = &raw[end..];
            if path == "."
                || !writable_path(path)
                || tail.starts_with(['[', '{', '@', '#', '$', '%', '+', '|'])
                || token.ends_with('/') && tail.starts_with(char::is_alphanumeric)
                || raw[..index].ends_with(':') && token.starts_with('/')
            {
                return Err(UNCLEAR);
            }
            match current {
                Rule::Only => paths.push(path.to_owned()),
                Rule::Except => self.except.push(path.to_owned()),
            }
        }
        if !paths.is_empty() {
            self.only = Some(match &self.only {
                Some(prior) => planning::intersect(prior, &paths),
                None => paths,
            });
        } else if rule(plain, "") == Some(Rule::Only)
            && any(
                plain,
                &[
                    "文件",
                    "路径",
                    "目录",
                    "files",
                    "paths",
                    "directories",
                    "[local source]",
                ],
            )
        {
            return Err(UNCLEAR);
        }
        Ok(())
    }
}

// None preserves the existing model/technical planning behavior. A recognized
// restriction must never become an empty selection: empty means "plan later".
pub(in crate::store::work) fn resolve<'a>(
    instructions: impl IntoIterator<Item = &'a str>,
    policy: Option<&[String]>,
    proposed: &[String],
) -> std::result::Result<Option<Vec<String>>, &'static str> {
    let mut limits = Limits::default();
    for text in instructions {
        // Keep byte offsets into the exact spelling, including case. Mask
        // quotations before separating sentences so examples stay inert.
        let plain = intent::quote_mask(text)
            .to_ascii_lowercase()
            .replace(". ", ".\n");
        let mut cursor = 0;
        for clause in plain.split_inclusive(['。', '；', ';', '！', '!', '\n']) {
            let end = cursor + clause.len();
            limits.clause(&text[cursor..end], clause, policy)?;
            cursor = end;
        }
    }
    if limits.only.is_none() && limits.except.is_empty() {
        return Ok(None);
    }
    if limits.only.is_none() && proposed.is_empty() {
        return Err(UNCLEAR);
    }
    let mut selected = limits.only;
    for ceiling in [policy, (!proposed.is_empty()).then_some(proposed)]
        .into_iter()
        .flatten()
    {
        selected = Some(match selected {
            Some(prior) => planning::intersect(&prior, ceiling),
            None => ceiling.to_vec(),
        });
    }
    let mut selected = selected.ok_or(UNCLEAR)?;
    selected.retain(|path| {
        !includes(&limits.except, path)
            && !limits
                .except
                .iter()
                .any(|p| includes(std::slice::from_ref(path), p))
    });
    if selected.is_empty() {
        return Err(OUTSIDE);
    }
    Ok(Some(selected))
}
