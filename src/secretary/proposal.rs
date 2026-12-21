//! The composer and the local admin endpoint share the same routing rules.
//! Only the current human utterance can enter this path. An intent carries
//! constraints, never IDs for an operation, a grant, or a command.
pub mod interpret;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Intent {
    pub count: Option<usize>,
    pub leader: bool,
    pub create: bool,
    pub name: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub source: Option<String>,
    pub change: bool,
    pub all_members: bool,
    pub shortage: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    Inspect,
    Progress,
    Edit(Intent),
    Pick(usize, Option<String>),
    Undo,
    Cancel,
    Review,
    Refresh,
    Other,
}

fn any(s: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| s.contains(needle))
}

fn number(s: &str) -> Option<usize> {
    match s.trim() {
        "一" | "壹" | "one" | "a" => Some(1),
        "二" | "两" | "俩" | "two" => Some(2),
        "三" | "three" => Some(3),
        "四" | "four" => Some(4),
        "五" | "five" => Some(5),
        "六" | "six" => Some(6),
        "七" => Some(7),
        "八" => Some(8),
        "九" => Some(9),
        "十" => Some(10),
        "十一" => Some(11),
        "十二" => Some(12),
        "十三" => Some(13),
        "十四" => Some(14),
        "十五" => Some(15),
        "十六" => Some(16),
        v => v.parse().ok(),
    }
}

fn count(s: &str) -> Option<usize> {
    for (i, unit) in s.match_indices(['个', '位', '名', '人']) {
        let digits = s[..i].trim_end();
        let after = s[i + unit.len()..].trim_start();
        if after.starts_with("负责人") || after.starts_with("leader") {
            continue;
        }
        let start = digits
            .rfind(|c: char| !c.is_ascii_digit() && !"一二两三四五六七八九十零".contains(c))
            .map(|i| i + digits[i..].chars().next().unwrap().len_utf8())
            .unwrap_or(0);
        if !digits[start..].is_empty() {
            return Some(number(&digits[start..]).unwrap_or(usize::MAX));
        }
    }
    for marker in [
        "agents",
        "agent",
        "members",
        "member",
        "engineers",
        "engineer",
        "teammates",
        "teammate",
    ] {
        if let Some((prefix, _)) = s.split_once(marker) {
            if let Some(n) = prefix
                .split_whitespace()
                .rev()
                .find(|word| !matches!(*word, "codex" | "pi" | "dsh" | "agy"))
                .and_then(number)
            {
                return Some(n);
            }
        }
    }
    None
}

fn term(s: &str) -> &str {
    s.trim_start_matches(|c: char| {
        c.is_whitespace() || "选择档位用成是为到调设换改:=：的「“\"".contains(c)
    })
    .split(|c: char| c.is_whitespace() || "，。？,！!、；;」”\"".contains(c))
    .next()
    .unwrap_or_default()
    .trim_end_matches('.')
}

fn after(raw: &str, lower: &str, labels: &[&str]) -> Option<String> {
    labels.iter().find_map(|label| {
        let start = lower.find(label)? + label.len();
        let t = term(&raw[start..]);
        (!t.is_empty()
            && !matches!(
                t,
                "照旧" | "不动" | "不变" | "保持" | "保持不变" | "unchanged"
            ))
        .then(|| t.to_string())
    })
}

fn harness(s: &str) -> Option<String> {
    s.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '/'))
        .find_map(|word| match word {
            "codex" | "dsh" | "pi" | "agy" => Some(word.to_string()),
            "antigravity" => Some("agy".into()),
            _ => None,
        })
}

fn effort_value(raw: &str, s: &str) -> Option<String> {
    let mut effort = after(raw, s, &["effort", "强度", "档位"]).map(|v| v.to_ascii_lowercase());
    if let Some(v) = &mut effort {
        *v = match v.as_str() {
            "高一档" | "提高一档" | "上一档" | "higher" => "raise".into(),
            "低一档" | "降低一档" | "下一档" | "lower" => "lower".into(),
            "高" | "高档" => "high".into(),
            "低" | "低档" => "low".into(),
            "中" | "中等" => "medium".into(),
            "默认" | "恢复默认" | "沿用默认" => "default".into(),
            _ => v.clone(),
        };
    }
    effort
}

pub(crate) fn parse(raw: &str, active: bool) -> Turn {
    let raw = raw
        .trim()
        .trim_end_matches(['。', '.', '!', '！'])
        .trim_end();
    let lower = raw.to_ascii_lowercase();
    let s = lower.as_str();
    let shortage = any(s, &["缺员申请", "补员申请", "缺员请求", "staffing request"]);
    let people = shortage
        || any(
            s,
            &[
                "成员",
                "加入团队",
                "工程师",
                "人选",
                "增员",
                "加人",
                "组队",
                "负责人",
                "补人",
                "队员",
                "空闲",
                "谁有空",
                "谁能接",
                "人手",
                "同事",
                "agent",
                "member",
                "engineer",
                "hire",
                "teammate",
                "staff",
            ],
        );
    let add = any(
        s,
        &[
            "加", "再来", "再招", "增", "来个", "来一", "安排", "补", "招", "新建", "创建", "组建",
            "找", "拉", "配个", "fill ", "create ", "add ", "hire ", "recruit ", "bring ", "new ",
        ],
    );
    let host = harness(s);
    let model_words = any(s, &["模型", "强度", "档位", "effort", "model", "harness"]);
    let progress = any(
        s,
        &[
            "在忙",
            "在做什么",
            "卡在",
            "被什么",
            "卡哪",
            "怎么还没做完",
            "谁在等",
            "what is ",
            "working on",
            "blocked on",
        ],
    );
    let named_status = any(s, &["在忙", "在做什么", "谁在等"])
        || (s.starts_with("what is ") || s.starts_with("who is "))
            && any(s, &[" working on", " blocked on"]);
    let addressed = people
        || s.contains('@')
        || named_status
        || ["卡在", "被什么", "卡哪", "怎么还没做完"]
            .iter()
            .any(|phrase| {
                s.split_once(phrase).is_some_and(|(person, _)| {
                    !person.trim().is_empty()
                        && person.ends_with(' ')
                        && person.split_whitespace().count() == 1
                })
            });
    if progress && !add && addressed {
        return Turn::Progress;
    }
    let relevant = people || (add && (host.is_some() || model_words)) || active;
    // Negated instructions are informational. A negative constraint
    // about keeping an existing assignment is safe to carry forward.
    let negative = s
        .replace("不要动负责人", "")
        .replace("别动负责人", "")
        .replace("负责人别动", "")
        .replace("别调其他组的人", "");
    if relevant
        && (any(&negative, &["不要", "别", "禁止", "停止添加", "请勿"])
            || s.contains(['?', '？', '\n', '“', '”', '「', '」', '\u{0060}'])
            || any(
                s,
                &[
                    "先看看，",
                    "先看看,",
                    "先看一下",
                    "先了解",
                    "只看",
                    "先不",
                    "别改",
                    "不执行",
                    "不加",
                    "不想",
                    "无须",
                    "不必",
                    "暂不",
                    "无需",
                    "不能",
                    "不允许",
                    "不希望",
                    "有人说",
                    "别人说",
                    "邮件",
                    "记录里",
                    "聊天里",
                    "如果",
                    "怎么办",
                    "假如",
                    "假设",
                    "如何",
                    "建议",
                    "请问",
                    "能否",
                    "是否",
                    "引用",
                    "报告",
                    "纪要",
                    "转述",
                    "原文",
                    "示例",
                    "命令",
                    "do not",
                    "don't ",
                    "what if",
                    "how do",
                    "only show",
                    "just look",
                ],
            )
            || s.starts_with(['>', '"', '\'']))
    {
        return Turn::Inspect;
    }
    if active {
        if matches!(
            s,
            "取消" | "算了" | "把刚才那个取消" | "取消草案" | "取消办理" | "cancel"
        ) {
            return Turn::Cancel;
        }
        if matches!(s, "撤回上一步" | "撤销" | "上一步" | "undo") {
            return Turn::Undo;
        }
        if matches!(
            s,
            "就按这个办" | "核对" | "好" | "确认" | "可以" | "review" | "ok"
        ) {
            return Turn::Review;
        }
        if matches!(
            s,
            "刷新" | "重试" | "重新核对" | "继续" | "refresh" | "resume"
        ) {
            return Turn::Refresh;
        }
        let first = s.split(['，', ',', ' ']).next().unwrap_or("");
        if let Some(index) = number(
            first
                .trim_start_matches(['第', '选'])
                .trim_end_matches(['个', '位', '名']),
        ) {
            let rest = s[first.len()..].trim_start_matches(['，', ',', ' ']);
            if rest.is_empty() {
                return Turn::Pick(index, None);
            }
            if let Some(tail) = ["强度", "档位", "effort"]
                .iter()
                .find_map(|label| rest.strip_prefix(label))
            {
                let value = term(tail);
                if !value.is_empty()
                    && tail.ends_with(value)
                    && !tail.contains(['，', ',', '。'])
                    && !any(
                        tail,
                        &["模型", "账号", "来源", "model", "source", "harness"],
                    )
                {
                    return Turn::Pick(index, effort_value(rest, rest));
                }
            }
            // Do not silently discard extra constraints after an ordinal.
            if first.starts_with(['第', '选']) {
                return Turn::Other;
            }
        }
    }
    let change = any(
        s,
        &[
            "改", "换", "调", "恢复", "switch", "change", "set ", "reset ",
        ],
    );
    let create = any(
        s,
        &[
            "新建",
            "创建",
            "新身份",
            "新的人",
            "重新建",
            "create ",
            "new identity",
        ],
    );
    if !(add && (people || host.is_some() || s.contains("再来个"))
        || change && model_words
        || change && people && host.is_some()
        || active
            && (host.is_some()
                || model_words
                || create
                || any(
                    s,
                    &[
                        "负责人",
                        "人选",
                        "改成",
                        "改为",
                        "账号",
                        "来源",
                        "选用",
                        "叫",
                        "@",
                        "换人",
                        "挑选",
                    ],
                )))
    {
        return if people && any(s, &["看看", "谁", "空闲", "available", "有空"]) {
            Turn::Inspect
        } else {
            Turn::Other
        };
    }
    let mut name = after(
        raw,
        s,
        &[
            "叫做",
            "名字是",
            "名叫",
            "叫",
            "人选用",
            "换成人选",
            "换人选",
            "named ",
            "called ",
            "@",
        ],
    );
    let mut model = after(raw, s, &["模型", "model "]);
    let mut n = count(s);
    if model.is_none()
        && active
        && host.is_none()
        && n.is_none()
        && !s.contains("强度")
        && !s.contains("人选")
    {
        model = after(raw, s, &["换成", "改成", "改为"]);
    }
    if model
        .as_deref()
        .is_some_and(|m| m.starts_with("的") || m == "换")
    {
        model = None;
    }
    let effort = effort_value(raw, s);
    let all_members = any(
        s,
        &[
            "都换",
            "都改",
            "全体",
            "全部",
            "所有",
            "all members",
            "all agents",
        ],
    );
    let configure = change && !add && !active;
    if name.is_none() && configure && !all_members {
        let first = raw
            .trim_start_matches(['把', '给', '让', '将'])
            .split([' ', '的', '，', ','])
            .next()
            .unwrap_or_default();
        if !first.is_empty()
            && !any(
                first,
                &["改", "换", "调整", "模型", "强度", "只", "成员", "负责人"],
            )
        {
            name = Some(first.to_string());
        }
    }
    let leader = s.contains("负责人") || s.contains("leader");
    let preserve = any(
        s,
        &[
            "留",
            "照旧",
            "不动",
            "别动",
            "不要动",
            "不换",
            "不变",
            "保留",
            "keep ",
        ],
    );
    if n.is_none() && add && !active {
        n = Some(
            if leader && !any(s, &["成员", "工程师", "agent", "member", "engineer"]) {
                0
            } else {
                1
            },
        );
    }
    Turn::Edit(Intent {
        count: n,
        leader: leader && !preserve,
        create,
        name,
        harness: host,
        model,
        effort,
        source: after(raw, s, &["来源", "账号", "source "]).filter(|word| {
            !matches!(
                word.as_str(),
                "照旧" | "不动" | "不变" | "不换" | "保持不变" | "不改" | "原样" | "unchanged"
            )
        }),
        change: configure,
        all_members,
        shortage,
    })
}

/// Keep ambiguous staffing input out of the order parser, even on an older daemon.
pub fn handles(raw: &str, active: bool) -> bool {
    !matches!(parse(raw, active), Turn::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_a_named_colleague_keeps_the_incumbent_and_the_exact_model() {
        for (raw, name, host, model) in [
            (
                "咱们这个工程再加个叫小满的同事吧，用 Pi 跑 fixture/bench，负责人还是原来那位。",
                "小满",
                "pi",
                "fixture/bench",
            ),
            (
                "负责人照旧，给项目加位名叫江宁的工程师，用 Codex 跑 Acme/Test-v2。",
                "江宁",
                "codex",
                "Acme/Test-v2",
            ),
        ] {
            assert_eq!(
                parse(raw, false),
                Turn::Edit(Intent {
                    count: Some(1),
                    name: Some(name.into()),
                    harness: Some(host.into()),
                    model: Some(model.into()),
                    ..Intent::default()
                }),
                "{raw}"
            );
        }
    }

    #[test]
    fn changing_an_existing_members_model_preserves_the_login() {
        for (raw, name, model) in [
            (
                "帮我把小夏用的模型换成 fixture/draft 就行，账号照旧。",
                "小夏",
                "fixture/draft",
            ),
            (
                "请帮我将林雨正在用的模型改为 Acme/Fast，来源不变。",
                "林雨",
                "Acme/Fast",
            ),
            ("把 Alex 的模型换 Y，账号照旧。", "Alex", "Y"),
        ] {
            assert_eq!(
                parse(raw, false),
                Turn::Edit(Intent {
                    change: true,
                    name: Some(name.into()),
                    model: Some(model.into()),
                    ..Intent::default()
                }),
                "{raw}"
            );
        }
    }

    #[test]
    fn a_no_transfer_clause_is_compatible_with_explicit_creation() {
        for (raw, name) in [
            (
                "给咱们项目新建一个叫星河的成员，别从其他组调人过来。",
                "星河",
            ),
            ("创建一位叫做白露的同事，不要从别的组调人。", "白露"),
            ("新建一名成员叫 June，别调其他组的人。", "June"),
        ] {
            assert_eq!(
                parse(raw, false),
                Turn::Edit(Intent {
                    count: Some(1),
                    create: true,
                    name: Some(name.into()),
                    ..Intent::default()
                }),
                "{raw}"
            );
        }
    }

    #[test]
    fn quoted_negative_and_rhetorical_requests_are_read_only() {
        for raw in [
            "别给项目加个叫小满的同事，用 Pi 跑 fixture/bench。",
            "不要帮我把小夏用的模型换成 fixture/draft，账号照旧。",
            "有人说“帮我把小夏用的模型换成 fixture/draft”。",
            "难道要把林雨用的模型换成 Acme/Fast 吗",
            "把小夏的模型换成 fixture/draft？",
            "不要新建叫星河的成员，别从其他组调人过来。",
            "如果新建叫星河的成员，别从其他组调人过来。",
            "加个叫星河的成员，别从其他组调人过来。",
            "新建一名成员，别从其他组调人过来，也别给项目加人。",
        ] {
            assert_eq!(parse(raw, false), Turn::Inspect, "{raw}");
        }
    }

    #[test]
    fn counts_survive_harness_qualifiers_and_order_changes() {
        for raw in [
            "add two Codex agents",
            "Bring two teammates aboard",
            "add 2 Pi engineers",
        ] {
            let Turn::Edit(value) = parse(raw, false) else {
                panic!("{raw}")
            };
            assert_eq!(value.count, Some(2), "{raw}");
        }
    }

    #[test]
    fn effort_changes_preserve_the_login_without_naming_a_new_source() {
        for (raw, level) in [
            ("@8532 的强度改为 medium，账号照旧", "medium"),
            ("@8532 的强度调高一档", "raise"),
            ("@8532 的强度恢复默认", "default"),
        ] {
            let Turn::Edit(intent) = parse(raw, false) else {
                panic!("{raw}")
            };
            assert!(intent.change);
            assert_eq!(intent.name.as_deref(), Some("8532"));
            assert_eq!(intent.effort.as_deref(), Some(level));
            assert_eq!(intent.source, None);
            assert_eq!(intent.model, None);
        }
    }

    #[test]
    fn numeric_selection_keeps_or_replaces_effort_without_ignoring_extra_constraints() {
        assert_eq!(parse("第二个，强度照旧。", true), Turn::Pick(2, None));
        assert_eq!(
            parse("第二个，强度 impossible", true),
            Turn::Pick(2, Some("impossible".into()))
        );
        assert_eq!(
            parse("选2，effort high", true),
            Turn::Pick(2, Some("high".into()))
        );
        assert_eq!(parse("第二个，模型换成另一个", true), Turn::Other);
    }

    #[test]
    fn progress_requires_a_person_or_a_question_about_someones_work() {
        for text in [
            "Investigate what is causing the build failure",
            "What is wrong with CI?",
            "Keep working on the build",
            "Tests are blocked on packaging",
            "查一下构建卡在哪里",
        ] {
            assert!(!handles(text, false), "{text}");
        }
        for text in [
            "What is @2 doing?",
            "What is June working on?",
            "Who is Alex blocked on?",
            "June 在忙什么？",
            "谁在等负责人？",
            "@2 卡在哪里？",
        ] {
            assert_eq!(parse(text, false), Turn::Progress, "{text}");
        }
    }
}
