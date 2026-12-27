//! A negative constraint can narrow a request to one project or to a local
//! archive. It never supplies consent to execute, or applies to another tool.
use super::*;

// A general hold is already in force. Accept only a complete affirmative
// instruction, never a verb found somewhere inside another predicate.
fn take<'a>(s: &'a str, choices: &[&str]) -> &'a str {
    choices.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s)
}

fn clear_request(clause: &str, name: &str) -> bool {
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

// Parse one local archive request. A subject, its command and the optional
// following location must be adjacent. No intervening project or predicate
// can lend its target, locality or authorization to the operation.
fn local_archive(clauses: &[String], name: &str) -> bool {
    let mut parts = clauses.iter().map(|s| s.replace(' ', ""));
    let Some(subject) = parts.next() else {
        return false;
    };
    let subject = take(
        &subject,
        &["请帮我把", "请把", "帮我把", "把", "请给", "给", "请"],
    );
    let Some(scope) = subject.strip_prefix(&name.replace(' ', "")) else {
        return false;
    };
    let scope = take(scope, &["项目的", "项目", "的"]);
    let scope = take(scope, &["眼下", "现在", "当前", "最新"]);
    let scope = take(
        scope,
        &["已验收通过", "验收通过", "已验收", "验收过", "验收"],
    );
    let scope = take(scope, &["的那一版", "的那版", "的版本", "版"]);
    let command = if scope.is_empty() {
        parts.next().unwrap_or_default()
    } else {
        scope.to_owned()
    };
    let command = take(&command, &["请帮我", "帮我", "麻烦", "请", "给我"]);
    let command = take(command, &["在"]);
    let verb = take(command, &["这台机器上", "本地", "本机"]);
    let mut local = verb != command;
    let Some(suffix) = [
        "打个tar包",
        "打成tar包",
        "打成tar",
        "打个tar",
        "打包",
        "归档",
    ]
    .iter()
    .find_map(|p| verb.strip_prefix(p)) else {
        return false;
    };
    let suffix = suffix.trim_end_matches(['啊', '呀', '吧']);
    if !suffix.is_empty() {
        if !local_place(suffix) {
            return false;
        }
        local = true;
    }
    let mut remote_hold = false;
    for part in parts {
        if !remote_hold && local_place(&part) {
            local = true;
            continue;
        }
        let hold = part
            .trim_start_matches('也')
            .trim_end_matches(['啊', '呀', '了', '吧']);
        if !matches!(
            hold,
            "别动服务器"
                | "不要动服务器"
                | "别动远端"
                | "不要动远端"
                | "远端别碰"
                | "别碰远端"
                | "不要碰远端"
                | "别往远端传"
                | "不要上传"
                | "别上传"
        ) {
            return false;
        }
        remote_hold = true;
    }
    local && remote_hold
}

fn local_place(s: &str) -> bool {
    let place = take(s, &["就放在", "就放", "放在", "放", "存在", "存到"]);
    let rest = take(place, &["本机", "本地", "这台机器上"]);
    if rest == place || rest.is_empty() {
        return rest != place;
    }
    let Some(location) = take(rest, &["平时", "通常"]).strip_prefix("默认") else {
        return false;
    };
    matches!(
        take(location, &["存放的", "保存的", "存的"]),
        "位置" | "目录" | "地方"
    )
}

fn unchanged(clause: &str) -> bool {
    let subject = take(clause, &["已经", "已"]);
    let scope = take(subject, &["开工的", "动工的", "开始的", "干起来的", "其他"]);
    scope != subject && matches!(scope, "照旧" | "不变" | "保持不变")
}

fn excluded_project(parts: &[String]) -> Option<&str> {
    let (subject, hold) = match parts {
        [subject, hold] => (subject.as_str(), hold.strip_prefix("那边")?),
        [single] => single.split_once("那边")?,
        _ => return None,
    };
    let hold = hold.trim().trim_end_matches(['啊', '呀', '了', '吧']);
    if !matches!(hold, "别动" | "不要动" | "别碰" | "不要碰") {
        return None;
    }
    // Only a reference to duplicate names can separate the project from
    // its hold. Never ignore a free-form clause that might retract consent.
    let subject = subject.trim();
    let Some((other, detail)) = subject.split_once(char::is_whitespace) else {
        return Some(subject);
    };
    let detail = take(detail.trim(), &["那边"]);
    let detail = take(detail, &["也"]).strip_prefix('有')?;
    let detail = take(detail, &["一些", "些", "几张", "几条"]);
    let detail = detail.strip_prefix("同名")?;
    matches!(
        detail,
        "的" | "工单" | "的工单" | "的单子" | "任务" | "的任务"
    )
    .then_some(other)
}

fn queue_only(lower: &str, name: &str, known_project: impl Fn(&str) -> bool) -> bool {
    let mut requested = false;
    let mut excluded = false;
    for sentence in lower
        .split(['。', '；', ';', '！', '!', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parts = split_clauses(sentence);
        if !requested && parts.first().is_some_and(|s| clear_request(s, name)) {
            if !parts.iter().skip(1).all(|s| unchanged(s)) {
                return false;
            }
            requested = true;
            continue;
        }
        // Detached "那边" must follow a verified, different project in the
        // same sentence. A blanket stop or another command is not a scope.
        let Some(other) = excluded_project(&parts) else {
            return false;
        };
        if other == name || !known_project(other) || contains_target_token(sentence, name) {
            return false;
        }
        excluded = true;
    }
    requested && excluded
}

pub(in crate::store::work::personal) fn permits_review(
    turn: &Value,
    tool: &str,
    args: &Value,
    project: Option<&str>,
    known_project: impl Fn(&str) -> bool,
    answered_scope: impl Fn(&str) -> bool,
) -> bool {
    let Some(name) = project else { return false };
    if args["project"] != name {
        return false;
    }
    if let Some(id) = turn["decision_id"].as_str() {
        match turn["continuation"]["state"].as_str() {
            Some("verified") => {}
            Some("answered")
                if tool == "chat_order"
                    && args["action"] == "clear_queue"
                    && answered_scope(id) => {}
            _ => return false,
        }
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
    if conditional(&lower) || lower.contains(['？', '?']) {
        return false;
    }
    match (tool, args["action"].as_str()) {
        ("chat_order", Some("clear_queue")) => queue_only(&lower, &name, known_project),
        ("chat_delivery", Some("publish"))
            if args["method"] == "archive" && args.get("output").is_none() =>
        {
            local_archive(&split_clauses(&lower), &name)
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
                |_| false,
            )
        };
        assert!(check(prompt, "north", "clear_queue"));
        for exclusion in [
            "south 那边别动",
            "south 那边也有几张同名的工单，那边不要碰",
            "south 有同名任务，那边别动",
        ] {
            let prompt = format!("north 没开始的任务都撤掉，已经动工的保持不变。{exclusion}。");
            assert!(check(&prompt, "north", "clear_queue"), "{prompt}");
            assert!(!check(&prompt, "south", "clear_queue"));
        }
        assert!(check(
            "把 north 项目里的未开工工单全部撤销。south 有同名的，那边别动。",
            "north",
            "clear_queue"
        ));
        for text in [
            "假设把 north 排队的全撤",
            "north 排队的全撤了吗",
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
        for prompt in ["north 排队的别全撤", "不要清队列", "那边别碰"] {
            assert_eq!(
                check_turn_allows_tool_proposal(
                    &json!({"prompt":prompt}),
                    "chat_order",
                    &json!({"project":"north","action":"clear_queue"}),
                    Some("north")
                ),
                Some(TurnDisposition::ExplicitHold)
            );
        }
        for phrase in [
            "south 那边同名，那边别动。先别办",
            "north 也有，那边别动",
            "闹不清，那边别动",
            "先别动",
            "south 有几单，先别撤",
            "south 没排队。那边别动",
            "south 有同名的，north 那边别动",
            "south 有同名的也先别办，那边别动",
            "unknown 那边别动",
            "north 那边别动",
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
                |_| false,
            )
        };
        let text = "demo 打个 tar 包放在本机，别动服务器";
        assert!(check(text, "archive"));
        let accepted = "demo 眼下验收过的那版，帮我打个 tar 包吧。就放这台机器上平时默认存的地方，别往远端传，也别动服务器。";
        assert!(local_archive(&split_clauses(accepted), "demo"));
        for method in ["archive", "git", "github"] {
            let decision = check_turn_allows_tool_proposal(
                &json!({"prompt":accepted}),
                "chat_delivery",
                &json!({"project":"demo","action":"publish","method":method}),
                Some("demo"),
            );
            assert_eq!(decision.is_none(), method == "archive");
        }
        for phrase in [
            "demo 本机别归档，别动服务器",
            "demo 在本机。给 alpha 打包，别动服务器",
            "假设 demo 本地打包，别动服务器",
            "demo 本地打包了吗，别动服务器",
        ] {
            assert!(!check(phrase, "archive"), "{phrase}");
        }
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
