//! A negative constraint can narrow a request to one project or to a local
//! archive. It never supplies consent to execute, or applies to another tool.
use super::*;

// A general hold is already in force. Accept only a complete affirmative
// instruction, never a verb found somewhere inside another predicate.
fn clear_request(clause: &str, name: &str) -> bool {
    fn take<'a>(s: &'a str, choices: &[&str]) -> &'a str {
        choices.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s)
    }
    let compact = clause.replace(' ', "");
    let prefix = take(
        &compact,
        &["请帮我把", "麻烦把", "帮我把", "请把", "把", "请"],
    );
    let Some(scope) = prefix.strip_prefix(&name.replace(' ', "")) else {
        return false;
    };
    let scope = take(scope, &["项目里", "项目", "那边", "这边", "里"]);
    let scope = take(scope, &["的"]);
    let Some(objects) = [
        "未开工",
        "还没动工",
        "没动工",
        "还没开始",
        "没开始",
        "排队",
        "未启动",
    ]
    .iter()
    .find_map(|p| scope.strip_prefix(p)) else {
        return false;
    };
    let objects = take(objects, &["的"]);
    let command = take(objects, &["工单", "单子", "单", "任务", "活儿", "活"]);
    let command = take(command, &["帮我", "给我"]);
    let Some(end) = ["全部撤", "全撤", "都撤", "统统撤"]
        .iter()
        .find_map(|p| command.strip_prefix(p))
    else {
        return false;
    };
    matches!(
        end.trim_end_matches(['啊', '呀', '吧']),
        "" | "掉" | "掉了" | "了" | "销" | "销掉"
    )
}

pub(in crate::store::work::personal) fn permits_review(
    turn: &Value,
    tool: &str,
    args: &Value,
    project: Option<&str>,
    known_project: impl Fn(&str) -> bool,
) -> bool {
    let Some(name) = project else { return false };
    if args["project"] != name
        || (turn["decision_id"].is_string() && turn["continuation"]["state"] != "verified")
    {
        return false;
    }
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    let (outer, quoted) = split_quoted_spans(raw);
    if !quoted.is_empty() || classify_utterance(raw).disposition != TurnDisposition::ExplicitHold {
        return false;
    }
    let lower = outer.to_lowercase();
    let name = name.to_lowercase();
    let clauses = split_clauses(&lower);
    // Do not turn a partial constraint into permission to act on a quoted,
    // conditional, consultative or subsequently withdrawn request.
    let remaining = clauses
        .iter()
        .filter(|s| !clause_has_target_negation(s))
        .cloned()
        .collect::<Vec<_>>()
        .join("，");
    if classify_utterance(&remaining)
        .disposition
        .blocks_write_proposal()
    {
        return false;
    }
    if clauses.iter().any(|s| {
        clause_has_turn_retraction(s)
            || clause_has_meta_discussion(s)
            || has_any(
                s,
                &[
                    "如果",
                    "假如",
                    "要是",
                    "不想",
                    "不用",
                    "先不",
                    "算了",
                    "不撤",
                    "不要撤",
                    "不全撤",
                    "别全撤",
                    "不要全撤",
                    "不能",
                    "不许",
                    "暂停",
                    "不需要",
                    "是否",
                    "能否",
                    "别撤",
                    "不打包",
                    "不要打",
                    "别打",
                    "？",
                    "?",
                ],
            )
    }) {
        return false;
    }
    match (tool, args["action"].as_str()) {
        ("chat_order", Some("clear_queue")) => {
            let mut requested = false;
            let mut excluded = false;
            for sentence in lower.split(['。', '；', ';', '！', '!', '\n']) {
                let parts = split_clauses(sentence);
                if parts.iter().any(|s| clause_has_target_negation(s)) {
                    // Resolve a detached "那边" only inside the same sentence
                    // and only after an independently verified project name.
                    let Some(other) = sentence.split_whitespace().next() else {
                        return false;
                    };
                    if other == name
                        || !known_project(other)
                        || contains_target_token(sentence, &name)
                        || !matches!(parts.as_slice(), [_, hold] if matches!(
                            hold.trim_end_matches(['啊','呀','了','吧']),
                            "那边别动" | "那边不要动" | "那边别碰" | "那边不要碰"
                        ))
                        || clause_has_target_negation(&parts[0])
                    {
                        return false;
                    }
                    excluded = true;
                } else if parts.iter().any(|s| clear_request(s, &name)) {
                    requested = true;
                }
            }
            requested && excluded
        }
        ("chat_delivery", Some("publish"))
            if args["method"] == "archive" && args.get("output").is_none() =>
        {
            contains_target_token(&remaining, &name)
                && has_any(&remaining, &["本地", "本机", "这台机器"])
                && has_any(&remaining, &["打个 tar", "打成 tar", "打包", "归档"])
                && clauses
                    .iter()
                    .filter(|s| clause_has_target_negation(s))
                    .all(|s| {
                        matches!(
                            s.trim_start_matches('也')
                                .trim_end_matches(['啊', '呀', '了', '吧']),
                            "别动服务器"
                                | "不要动服务器"
                                | "别动远端"
                                | "不要动远端"
                                | "远端别碰"
                                | "别碰远端"
                                | "不要碰远端"
                        )
                    })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_queue_can_be_reviewed_after_a_project_specific_hold() {
        let prompt = "north 还没动工的单子全撤了吧，已开工的照旧。south 有同名的，那边别动啊。";
        let check = |text: &str, project: &str, action: &str| {
            let turn =
                json!({"prompt": text,"decision_id":"read","continuation":{"state":"verified"}});
            permits_review(
                &turn,
                "chat_order",
                &json!({"project":project,"action":action}),
                Some(project),
                |n| matches!(n, "north" | "south"),
            )
        };
        assert!(check(prompt, "north", "clear_queue"));
        assert!(check(
            "把 north 项目里的未开工工单全部撤销。south 有同名的，那边别动。",
            "north",
            "clear_queue"
        ));
        for text in [
            "north 排队的不要全部撤",
            "north 排队的千万别都撤了",
            "north 排队的没必要统统撤",
            "north 排队的全撤了才怪",
            "north 排队的别全撤",
            "north 排队的不要全撤",
            "只是讨论 north 排队的全撤",
            "north 排队的全撤？",
        ] {
            assert!(!check(
                &format!("{text}。south 有同名的，那边别动。"),
                "north",
                "clear_queue"
            ));
        }
        assert!(!check(prompt, "south", "clear_queue"));
        assert!(!check(prompt, "north", "cancel"));
        for phrase in [
            "south 那边同名，那边别动。先别办",
            "north 也有，那边别动",
            "闹不清，那边别动",
            "先别动",
            "south 有几单，先别撤",
            "south 没排队。那边别动",
        ] {
            assert!(
                !check(
                    &format!("north 排队的全撤了。{phrase}"),
                    "north",
                    "clear_queue"
                ),
                "{phrase}"
            );
        }
    }

    #[test]
    fn keep_remote_actions_and_unscoped_holds_blocked() {
        let check = |text: &str, method: &str| {
            permits_review(
                &json!({"prompt":text}),
                "chat_delivery",
                &json!({"project":"demo","action":"publish","method":method}),
                Some("demo"),
                |_| false,
            )
        };
        let text = "demo 打个 tar 包放在本机，别动服务器";
        assert!(check(text, "archive"));
        for method in ["git", "github", "directory"] {
            assert!(!check(text, method));
        }
        for prompt in [
            "demo 本机打包，算了先别动",
            "如果 demo 本机打包，先别动服务器",
            "demo 本机打包，别动 demo",
        ] {
            assert!(!check(prompt, "archive"));
        }
    }
}
