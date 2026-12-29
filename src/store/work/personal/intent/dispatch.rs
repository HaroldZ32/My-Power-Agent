//! The model proposes a task from the conversation. The platform checks
//! the human's unquoted instruction for reservations, questions and scope.
//! The same checks apply to creating a goal and assigning an existing task.
use super::*;

/// Explicit review, discussion and status requests do not authorize work.
/// A question mark or an address to the secretary carries no such meaning.
fn reserved(lower: &str) -> bool {
    crate::secretary::intent::requests_review(lower)
        || has_evaluation(lower)
        || asks_for_opinion(lower)
        || has_deliberative_terms(lower)
        || has_any(
            lower,
            &[
                "先让我",
                "等我",
                "可行性",
                "只是问",
                "只看方案",
                "先讨论",
                "只讨论",
                "仅讨论",
                "举个例子",
                "假设",
                "假如",
                "例如",
                "只是转述",
                "just asking",
                "only discuss",
                "just discuss",
                "just discussing",
                "hypothetically",
                "for example",
                "only a quote",
                "not a request",
                "do not assign",
                "do not create",
            ],
        )
}

fn reads(clause: &str) -> bool {
    has_any(
        clause,
        &[
            "进度如何",
            "进展如何",
            "告诉我",
            "汇报一下",
            "说一下",
            "谁负责",
            "有哪些",
            "什么情况",
            "什么时候",
            "看看进度",
            "看看进展",
            "现在几个人",
            "查一下进度",
            "查一下状态",
            "tell me",
            "show me",
            "what is",
            "what's",
            "how is",
            "who is",
            "status of",
            "who owns",
        ],
    )
}

/// Grammatical request markers are independent of the task's vocabulary.
/// The resolved project and object are authenticated separately by the caller.
fn directive(clause: &str) -> bool {
    if clause_has_target_negation(clause)
        || clause_has_explicit_hold(clause)
        || clause_has_meta_discussion(clause)
        || reads(clause)
    {
        return false;
    }
    if has_any(
        clause,
        &[
            "给",
            "把",
            "让",
            "请",
            "帮我",
            "麻烦",
            "替我",
            "劳烦",
            "辛苦",
            "需要你",
            "着手",
            "交由",
            "please ",
            "could you ",
            "can you ",
            "would you ",
            "i want ",
            "i need you ",
            "i'd like you ",
        ],
    ) {
        return true;
    }
    // A short imperative, e.g. “Repair export for project delta”, can omit
    // the speaker and subject. A statement, report or conditional cannot.
    let mut words = clause.split_whitespace();
    if let Some(first) = words.next().filter(|first| first.is_ascii()) {
        let addressed = has_any(
            clause,
            &[
                " for project ",
                " in project ",
                " on project ",
                " to project ",
            ],
        );
        return addressed
            && words.next().is_some()
            && !matches!(
                first,
                "i" | "you"
                    | "he"
                    | "she"
                    | "we"
                    | "they"
                    | "it"
                    | "the"
                    | "there"
                    | "this"
                    | "that"
                    | "a"
                    | "an"
                    | "what"
                    | "where"
                    | "when"
                    | "why"
                    | "how"
                    | "who"
                    | "does"
                    | "did"
                    | "is"
                    | "was"
                    | "if"
                    | "whether"
                    | "any"
                    | "anything"
            );
    }
    false
}

// With a project in subject position a short registration instruction
// need not use a polite request marker. It authorizes a draft only, never
// publication, execution or a change to an existing assignment.
fn draft_instruction(clause: &str, project: &str) -> bool {
    if clause_has_target_negation(clause)
        || clause_has_explicit_hold(clause)
        || clause_has_meta_discussion(clause)
        || reads(clause)
    {
        return false;
    }
    let addressed = clause.strip_prefix('在').unwrap_or(clause).trim_start();
    let Some(rest) = addressed.strip_prefix(project) else {
        return false;
    };
    let rest = rest.trim_start();
    let rest = rest
        .strip_prefix("项目")
        .or_else(|| rest.strip_prefix("工程"))
        .unwrap_or(rest);
    let Some(what) = rest.trim_start().strip_prefix("登记") else {
        return false;
    };
    let what = what.trim();
    !what.starts_with(['了', '过', '的'])
        && ["草稿", "目标", "任务", "需求", "工单"]
            .iter()
            .any(|suffix| what.ends_with(suffix))
}

// A ban on code changes can coexist with an expressly requested document.
// This exception needs the exact path in the user's own item, not a path
// suggested by the model or mentioned only in the other project's brief.
pub(super) fn named_document(turn: &Value, args: &Value) -> bool {
    if turn["source"] != "local_human_composer"
        || args["action"] != "create"
        || args["work_kind"] == "read_only"
        || turn["continuation"]["change"].is_string()
        || turn["continuation"]["text"].is_string()
        || turn_holds_execution(turn)
        || asks_for_explanation(turn)
    {
        return false;
    }
    let Some([value]) = args["write_paths"].as_array().map(Vec::as_slice) else {
        return false;
    };
    let Some(path) = value.as_str() else {
        return false;
    };
    let (Some((_, ext)), Some(prompt)) = (path.rsplit_once('.'), turn["prompt"].as_str()) else {
        return false;
    };
    if !matches!(ext.to_lowercase().as_str(), "md" | "rst" | "txt")
        || path.split('/').any(|p| p.is_empty() || p.starts_with('.'))
        || path.contains(['\\', ':', '*', '?'])
    {
        return false;
    }
    let item = turn["dispatch_evidence"].as_str().unwrap_or(prompt);
    let (plain, quoted) = split_quoted_spans(prompt);
    if !quoted.is_empty() || reserved(&plain.to_lowercase()) {
        return false;
    }
    let mut code_only = false;
    let mut request = Vec::new();
    let mut documents_only = false;
    for clause in split_clauses(&plain) {
        if investigation::code_restriction(&clause) {
            code_only = true;
            continue;
        }
        if clause_has_target_negation(&clause)
            || investigation::no_edits(&clause)
            || clause_has_meta_discussion(&clause)
            || reads(&clause)
            || has_any(
                &clause,
                &[
                    "只看",
                    "仅看",
                    "查看",
                    "只查",
                    "检查",
                    "只审",
                    "阅读",
                    "参考",
                    "查阅",
                    "仅供",
                    "引用",
                    "read ",
                    "inspect ",
                    "look at ",
                    "reference ",
                    "review ",
                    "wait ",
                    "not yet",
                ],
            )
        {
            return false;
        }
        documents_only |= (has_any(&clause, &["只", "仅"]) && clause.contains("文档"))
            || has_any(
                &clause,
                &["documentation only", "only documentation", "docs only"],
            );
        request.push(clause);
    }
    let mut documents = item
        .split(|c: char| c.is_whitespace() || "，。；,:：;!！、".contains(c))
        .filter(|token| {
            token
                .rsplit_once('.')
                .is_some_and(|(_, ext)| matches!(ext.to_lowercase().as_str(), "md" | "rst" | "txt"))
        });
    code_only
        && documents_only
        && request.iter().any(|clause| directive(clause))
        && classify_utterance(&request.join("，")).disposition == TurnDisposition::ActionOrOpen
        && documents.next() == Some(path)
        && documents.all(|candidate| candidate == path)
}

pub(super) fn permitted(turn: &Value, kind: &str) -> bool {
    permitted_for(turn, kind, None)
}

pub(super) fn permitted_for(turn: &Value, kind: &str, draft_project: Option<&str>) -> bool {
    if turn["source"] != "local_human_composer" || !matches!(kind, "goal" | "order") {
        return false;
    }
    let raw = turn["prompt"].as_str().unwrap_or_default();
    let (outside, _) = split_quoted_spans(raw);
    let lower = outside.to_lowercase();
    if outside.trim().is_empty() || reserved(&lower) {
        return false;
    }
    let investigation =
        kind == "goal" && investigation::read_only(turn) && investigation::permits_review(raw);
    if check_turn_allows_write_proposal(turn).is_some() && !investigation {
        return false;
    }
    let draft = draft_project
        .filter(|name| kind == "goal" && !name.is_empty())
        .map(str::to_lowercase);
    investigation
        || split_clauses(&lower).iter().any(|c| {
            directive(c)
                || draft
                    .as_deref()
                    .is_some_and(|project| draft_instruction(c, project))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn document_grant_cannot_turn_a_reference_or_a_hold_into_a_write() {
        let args = json!({"action":"create","work_kind":"change","write_paths":["GUIDE.md"]});
        let local = |prompt: &str| json!({"source":"local_human_composer","prompt":prompt});
        let clear = local("请给 alpha 项目准备一份 GUIDE.md，只交付文档，别改代码。");
        assert!(named_document(&clear, &args));
        for text in [
            "请查看 alpha 项目的 GUIDE.md，只看文档，别改代码。",
            "请让 alpha 项目准备一份 GUIDE.md，只交付文档，先别派工，别改代码。",
            "请给 alpha 项目准备一份 GUIDE.md，先别办，只交付文档，别改代码。",
            "请给 alpha 项目准备一份 GUIDE.md，只交付文档，别改文件。",
            "只讨论，给 alpha 项目准备一份 GUIDE.md，只交付文档，别改代码。",
            "同事说『请给 alpha 准备一份 GUIDE.md』，只交付文档，别改代码。",
            "请给 alpha 和 beta 各写一份 GUIDE.md 和 NOTES.md，只交付文档，别改代码。",
            "请只读调查 alpha 的 GUIDE.md，只总结文档，别改代码。",
            "Please read GUIDE.md, documentation only, do not edit code.",
        ] {
            assert!(!named_document(&local(text), &args), "{text}");
        }
        for paths in [
            json!([]),
            json!(["GUIDE.md", "lib.py"]),
            json!(["../GUIDE.md"]),
            json!(["guide.md"]),
        ] {
            let mut other = args.clone();
            other["write_paths"] = paths;
            assert!(!named_document(&clear, &other));
        }
    }

    #[test]
    fn an_addressed_registration_cannot_start_work_or_bypass_reserved_review() {
        let local = |prompt: &str| json!({"source":"local_human_composer","prompt":prompt});
        for (prompt, name) in [
            ("a 登记登录排查目标，先别开工。", "a"),
            ("在 alpha 登记登录排查草稿，先别开工", "alpha"),
        ] {
            let turn = local(prompt);
            assert!(permitted_for(&turn, "goal", Some(name)), "{prompt}");
            assert!(!permitted(&turn, "goal"));
            assert!(!permitted_for(&turn, "goal", Some("other")));
            assert!(!permitted_for(&turn, "order", Some(name)));
        }
        for prompt in [
            "给 a 工程登记一个目标，让 Agent 能看到当前日期，以后好做计划任务。先给我审核，批准后再办。",
            "a 登记了一个草稿。", "a 登记的是什么目标？", "a 登记过的目标",
            "仅讨论：在 a 登记登录排查草稿", "不要在 a 登记登录目标。",
            "同事写了“a 登记登录排查目标”。", "Please create a draft for my approval.",
        ] {
            assert!(!permitted_for(&local(prompt), "goal", Some("a")), "{prompt}");
        }
    }

    #[test]
    fn dispatch_applies_to_existing_members_and_goals_across_languages() {
        for user in [
            "秘书，给 MPA 项目捎句话，导出问题请团队解决一下？",
            "请把 delta 的校验交给 Alex。",
            "Could you get the team on project delta to take care of export and test it?",
            "Repair export for project delta.",
            "请给 delta 修复审批页面。",
            "请给 delta 调查文案“先给我审核，批准后再办”为什么错行。",
            "麻烦把 delta 的任务改派给 Taylor，周四前完成。",
        ] {
            let turn = json!({"source":"local_human_composer","prompt":user});
            for kind in ["goal", "order"] {
                assert!(permitted(&turn, kind), "{user}");
            }
            assert!(!permitted(&turn, "staffing"), "{user}");
        }
    }

    #[test]
    fn a_read_only_brief_can_request_an_investigation_without_granting_a_write() {
        for user in [
            "请调查 a 工程导出失败的原因，只读，不要改文件。",
            "Please investigate export for project a. Do not edit files.",
        ] {
            let turn = json!({"source":"local_human_composer","prompt":user});
            assert!(investigation::read_only(&turn), "{user}");
            assert!(permitted(&turn, "goal"), "{user}");
            let mut args = json!({"action":"create","project":"a","outcome":"Export analysis"});
            let check =
                |args: &Value| check_turn_allows_tool_proposal(&turn, "chat_goal", args, Some("a"));
            assert_eq!(check(&args), None, "{user}");
            args["work_kind"] = json!("change");
            assert_eq!(check(&args), Some(TurnDisposition::ExplicitHold));
            args["work_kind"] = json!("read_only");
            args["write_paths"] = json!(["src"]);
            assert_eq!(check(&args), Some(TurnDisposition::ExplicitHold));
        }
    }

    #[test]
    fn a_quoted_utterance_or_a_request_for_opinion_cannot_authorize_work() {
        for user in [
            "同事说“请把 delta 工程交给 Alex”",
            "请不要给 delta 下单。",
            "只讨论一下：如果请 delta 的 Leader 来做会怎样？",
            "请给 delta 出方案，等我审批后再开工。",
            "给 delta 交办导出任务。先给我审核，批准后再办。",
            "请把 delta 的测试改派给 Alex，先给我确认。",
            "请给 delta 安排工作，经我同意再执行。",
            "Please assign the export in project delta for my approval.",
            "Please get Alex on project delta only after I review.",
            "Can you tell me the status of project delta?",
            "Please just discuss export for project delta.",
            "Should we ask Alex to take over for project delta?",
            "I saw an export issue in project delta.",
        ] {
            let turn = json!({"source":"local_human_composer","prompt":user});
            for kind in ["goal", "order"] {
                assert!(!permitted(&turn, kind), "{user}");
            }
        }
        let forged = json!({"source":"model","prompt":"请给 delta 安排工作"});
        assert!(!permitted(&forged, "goal"));
    }
}
