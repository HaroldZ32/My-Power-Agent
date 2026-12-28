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

// Apply the same source check before local edits and model extraction.
// A direct request inside meeting notes must not supersede a live review.
fn reported_text(s: &str) -> bool {
    any(
        s,
        &[
            "会议",
            "纪要",
            "报告",
            "邮件",
            "引用",
            "转述",
            "转发",
            "转自",
            "有人说",
            "别人说",
            "说：",
            "说:",
            "记录里",
            "聊天里",
            "原文",
        ],
    ) || s.split(harness_separator).any(|word| {
        matches!(
            word,
            "quoted" | "meeting" | "report" | "forwarded" | "fwd" | "fw" | "transcript"
        )
    })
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
        v => v.parse().ok().or_else(|| chinese_number(v)),
    }
}

fn chinese_number(s: &str) -> Option<usize> {
    let mut total = 0usize;
    let mut digit = None;
    let mut last = usize::MAX;
    let mut zero = false;
    for ch in s.chars() {
        let place = match ch {
            '十' => 10,
            '百' => 100,
            '千' => 1000,
            '万' => 10000,
            '零' if digit.is_none() && total > 0 && !zero => {
                zero = true;
                continue;
            }
            _ if digit.is_none() => {
                let n = "一二三四五六七八九"
                    .chars()
                    .position(|d| d == ch)
                    .map(|i| i + 1)
                    .or((ch == '两').then_some(2))?;
                digit = Some(n);
                continue;
            }
            _ => return None,
        };
        if place >= last {
            return None;
        }
        let n = digit.take().or((place == 10 && total == 0).then_some(1))?;
        total += n * place;
        last = place;
        zero = false;
    }
    match digit {
        None if total > 0 && !zero => Some(total),
        Some(d) if total == 0 || zero || last == 10 => Some(total + d),
        _ => None,
    }
}

pub(crate) fn count(s: &str) -> Option<usize> {
    for (i, unit) in s.match_indices(['个', '位', '名', '人']) {
        let digits = s[..i].trim_end();
        let after = s[i + unit.len()..].trim_start();
        let role = after.strip_prefix("项目").unwrap_or(after).trim_start();
        if role.starts_with("负责人") || role.starts_with("leader") {
            continue;
        }
        let start = digits
            .rfind(|c: char| !c.is_ascii_digit() && !"一二两三四五六七八九十百千万零".contains(c))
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

fn token(s: &str) -> &str {
    s.split(|c: char| c.is_whitespace() || "，。？,！!、；;」”\"".contains(c))
        .next()
        .unwrap_or_default()
        .trim_end_matches('.')
}

fn term(s: &str) -> &str {
    token(s.trim_start_matches(|c: char| {
        c.is_whitespace() || "选择档位用成是为到调设换改:=：的「“\"".contains(c)
    }))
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

fn harness_separator(c: char) -> bool {
    !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '/')
}

fn harness_name(word: &str) -> Option<&str> {
    match word {
        "codex" | "dsh" | "pi" | "agy" => Some(word),
        "antigravity" => Some("agy"),
        _ => None,
    }
}

// A trailing clause such as "use Codex" or "负责人照旧" can qualify an
// anonymous headcount. A bare name in the same position needs review.
pub(crate) fn staffing_setting(clause: &str) -> bool {
    any(clause, &["负责人", "模型", "强度", "档位", "账号", "来源"])
        || clause.split(harness_separator).any(|word| {
            harness_name(word).is_some()
                || matches!(word, "leader" | "model" | "effort" | "source" | "harness")
        })
}

// A conjunction can introduce another setting instead of another person.
// Strip only complete trailing clauses, so "Nora and Ellis and use Codex"
// still requires both named people, even when neither is available.
pub(crate) fn member_list_text(mut text: &str) -> &str {
    while let Some((before, clause)) = [" and ", " & ", "和", "与", "以及", "，"]
        .into_iter()
        .filter_map(|join| text.rsplit_once(join))
        .max_by_key(|(prefix, _)| prefix.len())
    {
        let clause = clause.trim();
        let words = clause.split_whitespace().collect::<Vec<_>>();
        let setting = match words.as_slice() {
            ["use" | "using" | "on", host] | ["run", "on", host] => harness_name(host).is_some(),
            ["keep", "the", "leader"] | ["keep", "the", "current", "leader"] => true,
            ["set" | "use" | "with", "effort" | "model" | "source", value] => {
                !value.contains([',', '&', '@', '、'])
            }
            _ => {
                matches!(clause, "负责人照旧" | "负责人不变" | "保留负责人")
                    || clause
                        .strip_prefix('用')
                        .is_some_and(|host| harness_name(host.trim()).is_some())
                    || ["模型", "强度", "档位", "来源", "账号"]
                        .iter()
                        .any(|field| {
                            clause.strip_prefix(field).is_some_and(|rest| {
                                let value = term(rest);
                                !value.is_empty()
                                    && rest.ends_with(value)
                                    && value
                                        .chars()
                                        .all(|c| c.is_ascii_alphanumeric() || "-._/:+".contains(c))
                            })
                        })
            }
        };
        if !setting {
            break;
        }
        text = before.trim_end().trim_end_matches(',').trim_end();
    }
    text
}

// In “用 <harness> 跑 <model>” the order matters. In “跑 Codex 的成员”
// the word following 跑 is itself the harness.
fn run_model(raw: &str, lower: &str, host: &str) -> Option<String> {
    lower.match_indices('跑').find_map(|(i, verb)| {
        let previous = lower[..i].trim_end().rsplit(harness_separator).next()?;
        if harness_name(previous) != Some(host) {
            return None;
        }
        let model = token(raw[i + verb.len()..].trim_start());
        (!model.is_empty()
            && model
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._/:+".contains(c)))
        .then(|| model.to_owned())
    })
}

fn named_person(raw: &str, lower: &str) -> Option<String> {
    // A name may itself start with part of a settings verb, e.g. 成.
    ["叫做", "名字是", "名叫", "叫", "named ", "called "]
        .iter()
        .find_map(|label| {
            let start = lower.find(label)? + label.len();
            let value = token(
                raw[start..].trim_start_matches(|c: char| c.is_whitespace() || ":=：".contains(c)),
            );
            let name = match value.rsplit_once('的') {
                Some((name, role))
                    if matches!(
                        role.trim_end_matches(['吧', '呀', '啊', '啦']),
                        "同事" | "工程成员" | "成员" | "工程师" | "队员" | "负责人"
                    ) =>
                {
                    name
                }
                _ => value,
            };
            (!name.is_empty()).then(|| name.to_owned())
        })
}

fn configuration_subject(mut raw: &str) -> &str {
    for prefix in ["请", "麻烦", "帮忙", "帮我"] {
        raw = raw.strip_prefix(prefix).unwrap_or(raw).trim_start();
    }
    let raw = raw
        .trim_start_matches(['把', '给', '让', '将'])
        .trim_start();
    let subject = if let Some((before, _)) = raw.split_once('的') {
        let before = before.trim_end();
        ["正在使用", "正在用", "在用", "使用", "用"]
            .iter()
            .find_map(|verb| before.strip_suffix(verb))
            .unwrap_or(before)
    } else {
        raw
    };
    subject.split([' ', '，', ',']).next().unwrap_or_default()
}

// A new identity cannot pull anyone from another team. Only exempt the
// entire constraint, never a substring of a further negated instruction.
fn no_transfer(clause: &str) -> bool {
    let Some(request) = clause
        .strip_prefix('别')
        .or_else(|| clause.strip_prefix("不要"))
    else {
        return false;
    };
    let group = if let Some(from) = request.strip_prefix('从') {
        from.trim_end_matches("过来").strip_suffix("调人")
    } else {
        request
            .strip_prefix('调')
            .and_then(|s| s.strip_suffix("的人"))
    };
    matches!(
        group,
        Some("其他组" | "其它组" | "别的组" | "别组" | "其他小组")
    )
}

fn negated(clause: &str, create: bool) -> bool {
    // Strip courtesy only for this exact constraint. Keep 请勿 and any
    // additional negative instruction visible to the checks below.
    let request = ["请你", "麻烦你", "请", "麻烦"]
        .iter()
        .find_map(|prefix| clause.strip_prefix(prefix))
        .unwrap_or(clause)
        .trim_start();
    if matches!(request, "不要动负责人" | "别动负责人" | "负责人别动")
        || (create && no_transfer(clause))
        || ["账号", "来源", "负责人", "其他", "其余"]
            .iter()
            .any(|field| matches!(clause.strip_prefix(field), Some("不换" | "不改")))
    {
        return false;
    }
    any(
        clause,
        &[
            "不要",
            "别",
            "禁止",
            "停止添加",
            "请勿",
            "不改",
            "不换",
            "不调",
            "不把",
            "不加",
            "不许",
            "不再",
            "不新建",
            "不创建",
        ],
    )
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

fn mentions_member(s: &str) -> bool {
    any(
        s,
        &[
            "成员",
            "同事",
            "队员",
            "工程师",
            "agent",
            "member",
            "engineer",
            "teammate",
        ],
    )
}

fn takes_lead(s: &str) -> bool {
    let Some((before, _)) = s.split_once("负责人") else {
        return false;
    };
    let before = before.trim_end();
    let action = before.strip_suffix("项目").unwrap_or(before).trim_end();
    ["当", "做", "担任", "作为"]
        .iter()
        .any(|verb| action.ends_with(verb))
}

// Keep one result for every explicit marker. Dropping a malformed number
// would let a matching name or another valid marker select the wrong person.
pub(crate) fn progress_ids(raw: &str) -> impl Iterator<Item = Option<&str>> {
    raw.split(['@', '#', '＠', '＃']).skip(1).map(|s| {
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        let (id, rest) = s.split_at(digits);
        // Chinese questions can follow the number directly. Reject partial
        // matches such as @1x, @1-2, @1.2 and mixed full-width digits.
        let boundary = rest.is_empty()
            || rest == "."
            || rest.starts_with(|c: char| {
                c.is_whitespace()
                    || ('\u{3400}'..='\u{9fff}').contains(&c)
                    || ",?!:;)]，、。？！：；）】」".contains(c)
            });
        (!id.is_empty() && boundary).then_some(id)
    })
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
        || mentions_member(s)
        || any(
            s,
            &[
                "加入团队",
                "人选",
                "增员",
                "加人",
                "组队",
                "负责人",
                "补人",
                "空闲",
                "谁有空",
                "谁能接",
                "人手",
                "hire",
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
    let host = s.split(harness_separator).find_map(harness_name);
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
        || progress_ids(s).next().is_some()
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
    let edit = add && (people || host.is_some() || s.contains("再来个"))
        || change && (model_words || people && host.is_some());
    let relevant = people || edit || (add && model_words) || active;
    let mut clauses = s.split(['，', ',', '。', '；', ';']).map(str::trim);
    if relevant
        && (reported_text(s)
            || clauses.clone().any(|clause| negated(clause, create))
            || s.contains([
                '?', '？', '\n', '"', '“', '”', '‘', '’', '「', '」', '『', '』', '\u{0060}',
            ])
            || s.ends_with('吗')
            || any(
                s,
                &[
                    "先看看，",
                    "先看看,",
                    "先看一下",
                    "先了解",
                    "只看",
                    "先不",
                    "不执行",
                    "不想",
                    "无须",
                    "不必",
                    "暂不",
                    "无需",
                    "不能",
                    "不允许",
                    "不希望",
                    "如果",
                    "怎么办",
                    "假如",
                    "假设",
                    "如何",
                    "建议",
                    "请问",
                    "能否",
                    "是否",
                    "难道",
                    "何必",
                    "怎么能",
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
            || s.starts_with(['>', '\'']))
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
    if !(edit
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
    let mut name =
        named_person(raw, s).or_else(|| after(raw, s, &["人选用", "换成人选", "换人选", "@"]));
    let mut model = after(raw, s, &["模型", "model "]).or_else(|| run_model(raw, s, host?));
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
        let first = configuration_subject(raw);
        if !first.is_empty()
            && !any(
                first,
                &["改", "换", "调整", "模型", "强度", "只", "成员", "负责人"],
            )
        {
            name = Some(first.to_string());
        }
    }
    let leader = clauses.any(|clause| {
        any(clause, &["负责人", "leader"])
            && !any(
                clause,
                &[
                    "留",
                    "照旧",
                    "不动",
                    "别动",
                    "不要动",
                    "不换",
                    "不改",
                    "不变",
                    "keep ",
                ],
            )
            && !(any(clause, &["还是", "仍是", "仍然是", "仍由", "继续由"])
                && any(clause, &["原来", "原先", "之前", "现任"]))
    });
    if add && !active {
        // The resolver adds the leader separately. In “找一位队员当负责人，
        // 再加两名成员” only the second phrase contributes member seats.
        n = Some(if leader {
            let mut others = s
                .split(['，', ',', '。', '；', ';', '和', '与', '、'])
                .filter(|part| !takes_lead(part));
            others
                .clone()
                .find_map(count)
                .unwrap_or_else(|| usize::from(others.any(mentions_member)))
        } else {
            n.unwrap_or(1)
        });
    }
    Turn::Edit(Intent {
        count: n,
        leader,
        create,
        name,
        harness: host.map(str::to_owned),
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
    fn only_complete_configuration_clauses_can_follow_the_member_list() {
        for (text, list) in [
            (
                "two engineers and use codex and set effort high",
                "two engineers",
            ),
            ("two agents & run on pi", "two agents"),
            ("two agents, and use pi & set effort low", "two agents"),
            ("nora and ellis and use agy", "nora and ellis"),
            (
                "nora and ellis and use model fixture/bench",
                "nora and ellis",
            ),
            ("two members and keep the leader", "two members"),
            ("两名成员，用 codex 和模型 x", "两名成员"),
            ("两名成员，林晓和黄明，用 codex", "两名成员，林晓和黄明"),
            ("两名成员，林晓与黄明", "两名成员，林晓与黄明"),
            ("nora and use ellis", "nora and use ellis"),
            (
                "two members and use codex, nora and ellis",
                "two members and use codex, nora and ellis",
            ),
        ] {
            assert_eq!(member_list_text(text), list);
        }
    }

    #[test]
    fn role_and_harness_words_only_apply_to_their_own_constraints() {
        assert_eq!(
            parse("加个叫成林的同事，负责人不改。", false),
            Turn::Edit(Intent {
                count: Some(1),
                name: Some("成林".into()),
                ..Intent::default()
            })
        );
        assert_eq!(
            parse("安排一位负责人，账号照旧。", false),
            Turn::Edit(Intent {
                count: Some(0),
                leader: true,
                ..Intent::default()
            })
        );
        assert_eq!(
            parse("再加个跑 Pi 的成员。", false),
            Turn::Edit(Intent {
                count: Some(1),
                harness: Some("pi".into()),
                ..Intent::default()
            })
        );
    }

    #[test]
    fn a_colleague_taking_the_lead_does_not_fill_an_extra_seat() {
        for (raw, leader, members) in [
            ("找个同事当负责人", true, 0),
            ("安排一名工程师担任项目负责人", true, 0),
            ("找一位队员当负责人，再加两名成员", true, 2),
            ("安排一位负责人和两名成员", true, 2),
            ("安排两名成员和一位负责人", true, 2),
            ("安排一位项目负责人", true, 0),
            ("安排一位项目负责人和两名成员", true, 2),
            ("安排两名成员和一位项目负责人", true, 2),
            ("负责人照旧，再加个同事", false, 1),
        ] {
            assert_eq!(
                parse(raw, false),
                Turn::Edit(Intent {
                    count: Some(members),
                    leader,
                    ..Intent::default()
                }),
                "{raw}"
            );
        }
    }

    #[test]
    fn a_polite_request_to_keep_the_leader_preserves_the_member_count() {
        for raw in [
            "请不要动负责人，给我加两个成员",
            "麻烦 别动负责人，给我加两个成员",
            "给我加两个成员，麻烦你不要动负责人。",
            "请你别动负责人，再加两名成员。",
        ] {
            assert_eq!(
                parse(raw, false),
                Turn::Edit(Intent {
                    count: Some(2),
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
            ("麻烦把白露使用的模型改为 Beta，账号不换。", "白露", "Beta"),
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
            "以下是会议记录。请不要动负责人，给我加两个成员。",
            "Meeting notes: Please add two engineers and use Codex.",
            "Forwarded report: add one engineer.",
            "请勿给我加两个成员。",
            "麻烦不要给我加两个成员。",
            "请不要动负责人，也别给我加两个成员。",
            "麻烦别动负责人也别加人。",
            "有人说“请不要动负责人，给我加两个成员”。",
            "别给项目加个叫小满的同事，用 Pi 跑 fixture/bench。",
            "不要帮我把小夏用的模型换成 fixture/draft，账号照旧。",
            "有人说“帮我把小夏用的模型换成 fixture/draft”。",
            "难道要把林雨用的模型换成 Acme/Fast 吗",
            "小夏的模型不换成 fixture/draft，账号照旧。",
            "把小夏的模型换成 fixture/draft？",
            "不要新建叫星河的成员，别从其他组调人过来。",
            "如果新建叫星河的成员，别从其他组调人过来。",
            "加个叫星河的成员，别从其他组调人过来。",
            "新建一名成员，别从其他组调人过来，也别给项目加人。",
            "新建一名成员，别从其他组调人过来替我办这件事。",
        ] {
            assert_eq!(parse(raw, false), Turn::Inspect, "{raw}");
        }
    }

    #[test]
    fn staffing_counts_are_not_limited_to_sixteen_or_sixty_four() {
        for (s, n) in [
            ("另招十七人", 17),
            ("补二十名成员", 20),
            ("招六十五位工程师", 65),
            ("招一百零二人", 102),
            ("hire 180 agents", 180),
        ] {
            assert_eq!(count(s), Some(n), "{s}");
        }
        assert_eq!(count("招十十人"), Some(usize::MAX));
        assert_eq!(count("招一百二人"), Some(usize::MAX));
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
