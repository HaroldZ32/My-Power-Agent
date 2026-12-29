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

// The model may pick either move tool. A human instruction to preserve
// the existing order rules out both, even if phrased as an imperative.
fn keeps_queue(clause: &str) -> bool {
    const QUEUE: &[&str] = &["排期", "队列", "顺序", "次序", "先后", "原安排", "现有安排"];
    if QUEUE.iter().any(|word| {
        let Some((before, after)) = clause.split_once(word) else {
            return false;
        };
        has_any(
            before,
            &[
                "保持",
                "维持",
                "按原",
                "不调整",
                "不改变",
                "不要调整",
                "不要改变",
            ],
        ) || ["照旧", "不变", "不调整", "不改变", "保持不变", "维持不变"]
            .iter()
            .any(|suffix| after.trim_start().starts_with(suffix))
    }) {
        return true;
    }
    clause
        .split(" and ")
        .flat_map(|part| part.split(" while "))
        .any(|part| {
            let names = |words: &[&str]| words.iter().any(|word| contains_target_token(part, word));
            names(&["queue", "schedule", "ordering", "sequence"])
                && (has_any(
                    part,
                    &["unchanged", "as it is", "as they are", "as is", "intact"],
                ) || names(&["keep", "preserve", "maintain", "retain"])
                    && names(&["current", "existing", "original"]))
        })
}

// Ignore a hold only when its own clause identifies another real project
// and the requested project has been named separately by the human.
pub(in crate::store::work::personal) fn blocks_move(
    turn: &Value,
    tool: &str,
    args: &Value,
    project: Option<&str>,
    known_project: impl Fn(&str) -> bool,
) -> bool {
    if !matches!(tool, "chat_coordination" | "chat_order") || args["action"] != "move" {
        return false;
    }
    let name = project.or_else(|| args["project"].as_str());
    let original = turn["prompt"].as_str().or_else(|| turn["text"].as_str());
    let change = turn["continuation"]["change"]
        .as_str()
        .or_else(|| turn["continuation"]["text"].as_str());
    original.into_iter().chain(change).any(|message| {
        let outside = split_quoted_spans(message).0.to_lowercase();
        split_clauses(&outside).iter().any(|clause| {
            if !keeps_queue(clause) {
                return false;
            }
            let Some(target) = name else {
                return true;
            };
            if contains_target_token(clause, target) || !contains_target_token(&outside, target) {
                return true;
            }
            let other = clause
                .split_once("项目")
                .map(|(who, _)| who.trim())
                .or_else(|| {
                    clause
                        .split_once("project ")
                        .and_then(|(_, s)| s.split_whitespace().next())
                });
            !other.is_some_and(|who| !who.is_empty() && known_project(who))
        })
    })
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

// A request to stop one task can also say to leave another project alone.
// Keep the target adjacent to the affirmative request. This permits only
// presentation of a local hold review, never a release or a project stop.
fn pause_subject<'a>(clause: &'a str, name: &str) -> Option<&'a str> {
    let clause = take(clause, &["请帮我", "帮我", "请", "please "]).trim_start();
    let clause = take(clause, &["只", "先"]).trim_start();
    let subject = ["暂停", "停一下", "暂挂", "pause ", "hold "]
        .iter()
        .find_map(|v| clause.strip_prefix(v))?
        .trim();
    let subject = take(subject, &["一下", "project "]).trim_start();
    if !contains_target_token(subject, name) {
        return None;
    }
    let rest = subject.strip_prefix(name)?.trim();
    let rest = take(rest, &["项目的", "项目", "的"]).trim_start();
    let rest = take(
        rest,
        &["那张", "那个", "那项", "这张", "这个", "这项", "the "],
    );
    let rest = rest.trim_end_matches('.');
    if clause_has_target_negation(rest)
        || clause_has_turn_retraction(rest)
        || clause_has_meta_discussion(rest)
        || has_any(rest, &["不要暂停", "别暂停", "取消暂停", "暂时不", "才怪"])
    {
        return None;
    }
    let title = match rest.rsplit_once('的') {
        Some((title, "活儿" | "活" | "工单" | "任务" | "工作")) => title,
        _ => rest
            .strip_suffix(" task")
            .or_else(|| rest.strip_suffix(" order"))
            .unwrap_or(rest),
    }
    .trim();
    (!title.is_empty()).then_some(title)
}

// A protected pronoun must refer directly to another known project or
// the other tasks. An unqualified retraction still governs the whole turn.
fn unchanged_other(clause: &str) -> bool {
    let command = take(clause, &["不要", "别", "do not ", "don't "]);
    let target = take(command, &["动", "改", "修改", "change ", "touch "]);
    command != clause
        && target != command
        && matches!(
            target,
            "它" | "它的进度"
                | "它的排期"
                | "它的工单"
                | "它的任务"
                | "it"
                | "its progress"
                | "its schedule"
        )
}

fn pause_only(lower: &str, name: &str, known_project: impl Fn(&str) -> bool) -> bool {
    let clauses = split_clauses(lower);
    let Some((first, rest)) = clauses.split_first() else {
        return false;
    };
    if pause_subject(first, name).is_none() {
        return false;
    }
    let mut other = false;
    for clause in rest {
        let clause = clause.trim_end_matches('.');
        if contains_target_token(clause, name)
            || clause_has_turn_retraction(clause)
            || clause_has_strict_readonly_meta(clause)
            || clause_has_meta_discussion(clause)
        {
            return false;
        }
        if other && unchanged_other(clause) {
            other = false;
            continue;
        }
        let subject = [
            "继续",
            "照旧",
            "照常",
            "保持不变",
            " continues",
            " as usual",
        ]
        .iter()
        .find_map(|suffix| clause.strip_suffix(suffix));
        if let Some(subject) = subject.map(str::trim) {
            if subject == name
                || !(known_project(subject)
                    || matches!(
                        subject,
                        "其他任务" | "其他工单" | "另一张" | "另一个任务" | "其余任务"
                    ))
            {
                return false;
            }
            other = true;
            continue;
        }
        other = false;
        // Only a first-person explanation can separate the two scopes.
        let reason = take(
            clause,
            &[
                "我还要",
                "我还得",
                "我需要",
                "我要",
                "我先",
                "我想先",
                "i need to ",
                "i have to ",
            ],
        );
        if reason == clause
            || clause_has_target_negation(reason)
            || has_any(
                reason,
                &[
                    "撤回", "取消", "算了", "别", "不要", "暂停", "停止", "恢复", "cancel",
                    "resume", "pause",
                ],
            )
        {
            return false;
        }
    }
    true
}

pub(in crate::store::work::personal) fn declines_pause(turn: &Value) -> bool {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    let (outer, _) = split_quoted_spans(raw);
    split_clauses(&outer).iter().any(|c| {
        has_any(
            c,
            &[
                "不要暂停",
                "别暂停",
                "不用暂停",
                "不需要暂停",
                "不要暂挂",
                "别暂挂",
                "don't pause",
                "do not pause",
                "don't hold",
                "do not hold",
            ],
        )
    })
}

pub(in crate::store::work::personal) fn pause_target(
    turn: &Value,
    project: &str,
) -> Option<String> {
    let (outer, _) = split_quoted_spans(turn["prompt"].as_str().or_else(|| turn["text"].as_str())?);
    let clauses = split_clauses(&outer);
    pause_subject(clauses.first()?, &project.to_lowercase()).map(str::to_owned)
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
            Some("answered") if answered_scope(id) => {}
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
        ("chat_order", Some("hold")) => pause_only(&lower, &name, known_project),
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
    fn v06_preserved_queues_are_not_an_order_to_move_existing_work() {
        for tool in ["chat_order", "chat_coordination"] {
            let check = |prompt: &str| {
                blocks_move(
                    &json!({"prompt":prompt,"source":"local_human_composer"}),
                    tool,
                    &json!({"project":"b","action":"move"}),
                    Some("b"),
                    |name| matches!(name, "a" | "b"),
                )
            };
            for prompt in [
                "请让 b 保持原排期。",
                "保持 b 项目的原排期。",
                "b 项目保持原排期。请把 a 项目下一项工作提前。",
                "Keep the queue in project b unchanged. Please advance the next order in project a.",
                "先让他忙完，b 的队列顺序保持不变。",
                "Please keep the current queue in project b unchanged.",
                "Leave the schedule in b as it is.",
            ] {
                assert!(check(prompt), "{tool} {prompt}");
            }
            for prompt in [
                "保持优先级不变，请让 b 现有成员先做能独立做的事。",
                "请把 b 队列中可以做的任务提前，人员不变。",
                "Please move the next ready order in b and keep its priority unchanged.",
                "Move the ready task in project b up in the queue and keep priority unchanged.",
                "请把 b 项目队列里下一项工作提前，a 项目保持原排期。",
                "Keep the queue in project a unchanged. Please move the next ready order in project b up.",
            ] {
                assert!(!check(prompt), "{tool} {prompt}");
            }
        }
    }

    #[test]
    fn v10_a_single_order_pause_is_reviewable_without_releasing_other_work() {
        for text in [
            "请暂停 north 那个换算的活，我想先确认精度。其他任务继续，别动它的进度。",
            "Please pause north rounding task. I need to verify the units. South continues, don't change its schedule.",
        ] {
            for (name, action, allowed) in [
                ("north","hold",true),("south","hold",false),("north","release",false),("north","automatic",false),
            ] {
                assert_eq!(
                    permits_review(&json!({"prompt":text}),"chat_order",
                        &json!({"project":name,"action":action}),Some(name),
                        |p| matches!(p,"north"|"south"), |_| false),
                    allowed, "{text} {name} {action}"
                );
            }
        }
    }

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
