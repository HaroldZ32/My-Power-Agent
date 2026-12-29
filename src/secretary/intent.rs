//! Parse the current authenticated utterance only. Report text, retrieved
//! memories and model output never enter this parser.
use serde_json::{json, Value};
use std::collections::BTreeSet;
mod follow_up;
pub(crate) use follow_up::{require_support, FollowUp};

pub(crate) struct Intent {
    pub project: Option<String>,
    pub takeover: bool,
    pub operation: Value,
    pub follow_up: Option<FollowUp>,
    pub invalid_follow_up: bool,
}

fn starts<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes
        .iter()
        .find_map(|prefix| s.strip_prefix(prefix))
        .map(str::trim)
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// Both the personal and compatibility routes pass only the unquoted,
/// lowercased words of the authenticated user. Reviewing a task after it
/// finishes is distinct from reserving a decision before dispatch.
pub(crate) fn requests_review(lower: &str) -> bool {
    [
        "审批后",
        "审批通过",
        "批准后",
        "批准再",
        "确认后",
        "确认再",
        "先给我审",
        "先让我审",
        "先给我确认",
        "先让我确认",
        "先给我看",
        "先让我看",
        "等我确认",
        "等我批准",
        "等我审批",
        "等我审核",
        "经我同意",
        "review first",
        "after approval",
        "after i approve",
        "after i review",
        "for my approval",
        "once confirmed",
    ]
    .iter()
    .any(|term| lower.contains(term))
}

pub(crate) fn parse(input: &Value, known: &BTreeSet<String>) -> Intent {
    let text = input["text"]
        .as_str()
        .unwrap_or("")
        .trim()
        .trim_end_matches(['。', '?', '？'])
        .trim();
    let mut result = Intent {
        project: None,
        takeover: false,
        operation: Value::Null,
        follow_up: None,
        invalid_follow_up: false,
    };
    let (text, follow_up) = match follow_up::split(text) {
        Some(parts) => parts,
        None => {
            result.invalid_follow_up = true;
            (text.split(['。', '\n']).next().unwrap_or(text), None)
        }
    };
    let named = input["project"].as_str();
    let matches: Vec<&str> = text
        .split(|c: char| !word(c))
        .filter(|t| known.contains(*t))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if matches.len() > 1 || named.is_some_and(|p| matches.first().is_some_and(|m| *m != p)) {
        return result;
    }
    let project = named
        .or_else(|| matches.first().copied())
        .or_else(|| (known.len() == 1).then(|| known.first().unwrap().as_str()));
    let Some(p) = project.filter(|p| known.contains(*p)) else {
        return result;
    };
    result.project = Some(p.into());
    if result.invalid_follow_up {
        return result;
    }
    let normalize = |s: &str| {
        s.trim_start_matches([' ', '，', ',', '：', ':'])
            .trim()
            .to_owned()
    };
    let rest = |s: &str| normalize(s.strip_prefix(p).unwrap_or(s));
    let body = rest(text);
    let reviewed = input["action"] == "preview" || input.get("review_id").is_some();
    let question = input["text"]
        .as_str()
        .is_some_and(|raw| raw.trim_end().ends_with(['?', '？']));
    if reviewed && follow_up.is_none() {
        let query = body
            .strip_suffix("做到哪了")
            .or_else(|| body.strip_prefix("谁在做"))
            .or_else(|| body.strip_suffix("的进度"))
            .or_else(|| body.strip_prefix("status "))
            .or_else(|| {
                matches!(
                    body.as_str(),
                    "进度" | "进度如何" | "怎么还没开始" | "status" | "/status"
                )
                .then_some("")
            });
        if let Some(needle) = query {
            result.operation = json!({"action":"query","target":needle.trim()});
            return result;
        }
        if !question
            && matches!(
                body.as_str(),
                "暂停领取新任务" | "暂停自动执行" | "暂停" | "stop"
            )
        {
            result.operation = json!({"action":"automatic","on":false});
            return result;
        }
        if !question && matches!(body.as_str(), "开工" | "开启项目自动执行" | "start") {
            result.operation = json!({"action":"automatic","on":true});
            return result;
        }
    }
    if matches!(
        body.as_str(),
        "进度"
            | "进度怎么样"
            | "进展"
            | "进展如何"
            | "看板"
            | "证据"
            | "怎么样了"
            | "状态"
            | "的进度"
            | "的进度怎么样"
            | "的进展"
            | "的进展如何"
            | "的证据"
    ) || starts(text, &["查看", "查询", "看看", "status "]).is_some_and(|t| {
        matches!(
            rest(t).as_str(),
            "" | "看板" | "进度" | "证据" | "的进度" | "的证据"
        )
    }) {
        result.operation = json!({"action":"query"});
    } else if input["text"]
        .as_str()
        .is_some_and(|s| s.trim_end().ends_with(['?', '？']))
    {
        return result;
    } else if starts(text, &["开启", "启用"]).is_some_and(|t| rest(t) == "自动执行")
        || body == "开启自动执行"
    {
        result.operation = json!({"action":"automatic","on":true});
    } else if let Some(t) = starts(&body, &["先做", "优先处理", "优先做"]) {
        let target = if matches!(t, "那个任务" | "那个" | "它") {
            ""
        } else {
            t
        };
        result.operation = json!({"action":"move","target":target,"position":1});
    } else if let Some(t) = starts(&body, &["答复", "回复", "退回"]) {
        if let Some((target, note)) = t
            .split_once(['：', ':'])
            .filter(|(_, s)| !s.trim().is_empty())
        {
            result.operation = json!({"action":if body.starts_with("退回"){"rework"}else{"answer"},"target":target.trim(),"note":note.trim()});
        }
    } else {
        let goal = if let Some(t) = starts(text, &["接管项目", "接管", "take over "]) {
            if !t
                .strip_prefix(p)
                .is_some_and(|tail| !tail.starts_with(word))
                && !t.starts_with("这个项目")
            {
                return result;
            }
            result.takeover = true;
            let task = rest(t.strip_prefix("这个项目").unwrap_or(t));
            starts(
                &task,
                &[
                    "用已配置的团队",
                    "让团队",
                    "安排团队",
                    "用配置好的团队",
                    "请团队",
                    "下单",
                    "让已配置的团队",
                    "and ",
                ],
            )
            .map(normalize)
            .or_else(|| task.is_empty().then(String::new))
        } else if reviewed
            && (body.starts_with("补上")
                || body.starts_with("实现")
                || body.starts_with("修复")
                || (body.starts_with('给') && body.ends_with("补测试"))
                || body.starts_with("先把") && body.contains("做好"))
            && !body.contains(['?', '？'])
            && !["要不要", "是否", "建议", "认为", "觉得", "引用"]
                .iter()
                .any(|s| body.contains(s))
        {
            Some(body.clone())
        } else if let Some(t) = starts(text, &["给", "为"]) {
            starts(&rest(t), &["下单", "创建目标", "安排团队"]).map(normalize)
        } else {
            starts(&body, &["下单", "新建目标", "让团队", "交办"]).map(normalize)
        };
        if let Some(goal) = goal {
            // A condition on a future approval is not an instruction to
            // approve something. Never bundle an actual approval or release.
            if goal
                .split("批准")
                .skip(1)
                .any(|tail| !tail.starts_with(['后', '再']))
                || [
                    "授权",
                    "删除项目",
                    "自动执行",
                    "合并分支",
                    "发布到",
                    "推送到",
                    "部署到",
                ]
                .iter()
                .any(|s| goal.contains(s))
            {
                return result;
            }
            if !goal.is_empty() {
                result.operation = json!({"action":"create","outcome":goal,"scope":p,"acceptance":format!("完成{goal}，报告验证方法、结果和遗留风险。")});
            } else if result.takeover {
                result.operation = json!({"action":"team"});
            }
        }
    }
    if result.operation["action"] == "create" {
        result.follow_up = follow_up;
    } else if follow_up.is_some() {
        result.operation = Value::Null;
    }
    result
}
