//! A prohibition on editing files is a constraint on an investigation, not
//! permission to change the project.
use super::*;

const FILE_HOLDS: &[&str] = &[
    "别写",
    "不要写",
    "禁止写",
    "不许写",
    "不得写",
    "勿写",
    "别改",
    "别动",
    "别碰",
    "别修改",
    "不要改",
    "不要动",
    "不要修改",
    "不修改",
    "不动",
    "不改",
    "禁止改",
    "禁止修改",
    "不许改",
    "do not write",
    "don't write",
    "do not edit",
    "don't edit",
    "don't change",
    "do not change",
    "don't modify",
    "do not modify",
];

// “只做本地验证并汇报” limits the whole assignment. In a sequence such as
// “修复导出并只在本地测试”, the location qualifies only the testing step.
fn verification_only(clause: &str) -> bool {
    let clause = clause.trim_end_matches(['。', '.', '!', '！']);
    clause.match_indices(['只', '仅']).any(|(at, marker)| {
        let before = clause[..at].trim_end();
        let task = clause[at + marker.len()..].trim_start();
        let coordinated = before.ends_with(['并', '且']) || before.ends_with("然后");
        if before.ends_with('不') || (coordinated && task.starts_with('在')) {
            return false;
        }
        let task = task.strip_prefix(['在', '做']).unwrap_or(task);
        let Some(tail) = ["本地验证", "本地测试", "本地跑测试"]
            .iter()
            .find_map(|check| task.strip_prefix(check))
            .map(str::trim)
        else {
            return false;
        };
        tail.is_empty()
            || ([
                "并",
                "后",
                "再",
                "和",
                "、",
                "然后",
                "之后",
                "完成后",
                "结束后",
            ]
            .iter()
            .any(|link| tail.starts_with(link))
                && has_any(tail, &["汇报", "反馈", "报告", "告诉我", "告知"]))
    })
}

pub(super) fn no_edits(clause: &str) -> bool {
    // A reference to an earlier report is not a restriction on the current goal.
    let request = clause.replace("只读报告", "").replace("只读调查报告", "");
    has_any(&request, &["只读", "read-only", "read only"])
        || verification_only(clause)
        || ((has_any(clause, &["代码", "文件", "源码", "code", "files"])
            || contains_target_token(clause, "file"))
            && (has_any(clause, FILE_HOLDS)
                || clause.trim_start_matches(['先', '请']).starts_with("不写")))
}

// A frozen item replaces the original prompt, which may include limits
// belonging to another project. Each later clause can still narrow it.
pub(in crate::store::work::personal) fn read_only(turn: &Value) -> bool {
    let scoped = turn["dispatch_constraints"]["read_only"].as_bool();
    if scoped == Some(true) {
        return true;
    }
    [
        turn["prompt"]
            .as_str()
            .or_else(|| turn["text"].as_str())
            .filter(|_| scoped.is_none()),
        turn["continuation"]["text"].as_str(),
        turn["continuation"]["change"].as_str(),
    ]
    .into_iter()
    .flatten()
    .flat_map(|s| split_clauses(&split_quoted_spans(s).0))
    .any(|clause| no_edits(&clause))
}

fn count(token: &str) -> Option<u64> {
    match token.trim() {
        "两" => Some(2),
        t => t.parse().ok().or_else(|| {
            ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十"]
                .iter()
                .position(|d| *d == t)
                .map(|i| i as u64 + 1)
        }),
    }
}

fn cap(clause: &str, unit: &str) -> Option<u64> {
    let value = clause.trim_end_matches("以内").strip_suffix(unit)?;
    let value = ["最多", "上限", "不超过", "至多", "只"]
        .iter()
        .find_map(|s| value.strip_prefix(s))
        .unwrap_or(value)
        .trim();
    count(value.strip_prefix('跑').unwrap_or(value))
}

// Only relax an existing hold for a direct request. A diagnostic verb
// anywhere in a sentence can just as easily describe a hypothetical,
// postponed work, or something somebody else requested.
fn diagnostic_request(clause: &str) -> bool {
    let mut instruction = clause;
    for prefix in [
        "麻烦", "请", "你", "先", "帮我", "替我", "给我", "先", "please ",
    ] {
        instruction = instruction
            .strip_prefix(prefix)
            .unwrap_or(instruction)
            .trim_start();
    }
    let diagnostic = ["排查", "调查", "复现", "诊断", "investigate ", "diagnose "]
        .iter()
        .any(|v| instruction.starts_with(v))
        || (instruction.starts_with('查')
            && has_any(
                instruction,
                &["哪", "为何", "怎么", "问题", "异常", "原因", "失败", "报错"],
            ));
    diagnostic
        && !clause.ends_with(['?', '？'])
        && !has_any(clause, &["算了", "停止", "要不要", "能否", "暂缓"])
        && classify_utterance(clause).disposition == TurnDisposition::ActionOrOpen
}

// Recognize a separate scope restriction, never discard a whole clause just
// because it contains 'code' (it could also contain a stop or a cost limit).
fn restriction_only(clause: &str) -> bool {
    let en = clause.strip_prefix("please ").unwrap_or(clause);
    if matches!(en, "read only" | "read-only")
        || FILE_HOLDS.iter().filter(|v| v.is_ascii()).any(|verb| {
            en.strip_prefix(verb).is_some_and(|object| {
                let object = object.trim().strip_prefix("to ").unwrap_or(object);
                matches!(
                    object.trim(),
                    "code"
                        | "files"
                        | "the code"
                        | "the files"
                        | "any code"
                        | "any files"
                        | "a file"
                        | "any file"
                        | "the file"
                        | "source code"
                )
            })
        })
    {
        return true;
    }
    let compact = clause.replace(' ', "");
    let rest = [
        "暂时",
        "先",
        "请",
        "任何",
        "一行都",
        "一个都",
        "都",
        "代码",
        "文件",
        "源码",
    ]
    .iter()
    .fold(compact, |s, word| s.replace(word, ""));
    let rest = rest
        .strip_suffix("入")
        .filter(|s| s.ends_with('写'))
        .unwrap_or(&rest);
    no_edits(clause) && (matches!(rest, "只读" | "不写") || FILE_HOLDS.contains(&rest))
}

// A ban on *other* files explicitly excludes the named deliverable.
// Only accept an entire constraint, never a substring of a broader ban
// ("do not change any files") or a prohibition on the document itself.
pub(super) fn other_files_restriction(clause: &str) -> bool {
    let clause = clause.trim_end_matches('.').trim();
    let clause = clause.strip_prefix("please ").unwrap_or(clause);
    let clause = clause.trim_start_matches(['请', '都']);
    FILE_HOLDS.iter().any(|verb| {
        let Some(rest) = clause.strip_prefix(verb) else {
            return false;
        };
        if verb.is_ascii() {
            return matches!(
                rest.trim(),
                "other files"
                    | "any other files"
                    | "code or any other files"
                    | "tests or any other files"
            );
        }
        let mut other = false;
        for item in rest.split(['、', '或', '和', '及', '与']) {
            let item = item.trim();
            let item = item.strip_prefix("任何").unwrap_or(item);
            match item {
                "其他文件" | "其它文件" => other = true,
                "代码" | "测试" | "测试文件" | "源码" | "源代码" => (),
                _ => return false,
            }
        }
        other
    })
}

pub(super) fn code_restriction(clause: &str) -> bool {
    restriction_only(clause)
        && has_any(clause, &["代码", "源码", "code"])
        && !has_any(clause, &["只读", "文件", "files", "read only", "read-only"])
}

pub(in crate::store::work::personal) fn permits_review(text: &str) -> bool {
    let (outer, quoted) = split_quoted_spans(text);
    if !quoted.is_empty() {
        return false;
    }
    let mut investigation = false;
    let mut context = false;
    let mut restricted = false;
    for clause in split_clauses(outer.trim_end_matches('.')) {
        if restriction_only(&clause) {
            restricted = true;
        } else if cap(&clause, "次").is_some() || cap(&clause, "分钟").is_some() {
            // The numeric limits are enforced independently of disposition.
        } else if !investigation && diagnostic_request(&clause) {
            // A description of the problem may precede the request. In
            // that case require a separate, direct instruction.
            if context && !has_any(&clause, &["帮我", "麻烦", "请", "先查", "先排查"]) {
                return false;
            }
            investigation = true;
        } else if !investigation
            && !restricted
            && !clause_has_positive_delegation(&clause)
            && !clause_has_turn_retraction(&clause)
            && !has_any(
                &clause,
                &[
                    "假如", "如果", "转述", "算了", "暂停", "不必", "不用", "不要", "先别",
                ],
            )
            && classify_utterance(&clause).disposition == TurnDisposition::ActionOrOpen
        {
            context = true;
        } else {
            return false;
        }
    }
    investigation && restricted
}
