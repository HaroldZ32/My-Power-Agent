//! The model proposes a task from the conversation. The platform checks
//! the human's unquoted instruction for reservations, questions and scope.
//! The same checks apply to creating a goal and assigning an existing task.
use super::*;

/// Acceptance at the end of a delivery is different from an instruction
/// to wait for user approval before starting, or for a prerequisite.
fn waits_for_user(lower: &str) -> bool {
    let Some((before, after)) = lower.split_once("等我") else {
        return false;
    };
    let end =
        after.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '。' | '！' | '!' | '.'));
    end != "验收"
        || !has_any(
            before,
            &[
                "做完",
                "完成后",
                "改完",
                "跑过后",
                "交付后",
                "提交后",
                "现在开工",
                "同时开工",
            ],
        )
}

/// In a delivery instruction, an indirect question can be the object of
/// a report due after the work. It neither delegates work nor asks for a
/// decision beforehand. Keep any other evaluation in the same clause.
fn completion_report(clause: &str) -> bool {
    let Some(body) = clause
        .strip_suffix("怎么样")
        .or_else(|| clause.strip_suffix("如何"))
    else {
        return false;
    };
    if has_evaluation(body) {
        return false;
    }
    ["告诉我", "汇报", "反馈"].iter().any(|verb| {
        body.split_once(verb).is_some_and(|(when, topic)| {
            has_any(when, &["完成后", "做完", "改完", "跑完", "测完", "结束后"])
                && (topic.ends_with('得') || topic.ends_with("结果") || topic.ends_with("情况"))
        })
    })
}

/// Explicit review and discussion apply to the entire unquoted message,
/// including the user's requested reporting instructions.
fn reserved(lower: &str, requests: &[String]) -> bool {
    crate::secretary::intent::requests_review(lower)
        || waits_for_user(lower)
        || requests.iter().any(|clause| has_evaluation(clause))
        || asks_for_opinion(lower)
        || has_deliberative_terms(lower)
        || has_any(
            lower,
            &[
                "先让我",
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

/// A separate project question, suggestion or quotation is not another
/// assignment. Reuse the turn classifier on this clause before applying
/// the delegation grammar to the remaining instruction.
pub(in crate::store::work::personal) fn conversation_only(turn: &Value, project: &str) -> bool {
    let raw = turn["prompt"].as_str().unwrap_or_default();
    let (outside, quoted) = split_quoted_spans(raw);
    let lower = outside.to_lowercase();
    let clause = lower.trim_matches(|c: char| c.is_whitespace() || "，,。；;！!.？?".contains(c));
    // The name can separate a lookup from its object ("看看 omega 的进度").
    // Keep the object exact so an assignment involving a progress bar or
    // a status page is not mistaken for a project lookup.
    let name = project.to_lowercase();
    let status = clause.rsplit_once(&name).is_some_and(|(prefix, object)| {
        let object = object.trim();
        let object = object
            .strip_prefix("项目")
            .or_else(|| object.strip_prefix("工程"))
            .unwrap_or(object)
            .trim_start();
        matches!(
            object.trim_start_matches('的').trim_start(),
            "状态" | "进度" | "进展" | "'s status" | "'s progress"
        ) && has_any(
            prefix,
            &[
                "看看",
                "看下",
                "看一下",
                "查一下",
                "查查",
                "只查",
                "只看",
                "check ",
                "look up ",
            ],
        )
    });
    let advice = has_any(
        clause,
        &[
            "有何建议",
            "只给建议",
            "只提建议",
            "仅给建议",
            "给点建议",
            "给些建议",
            "提点建议",
            "any suggestions",
            "any advice",
            "your advice",
            "give me advice",
            "give me suggestions",
        ],
    );
    // An unanswered topic such as "omega 呢？" supplies no action.
    // A polite request can itself be a question, so check its grammar.
    let topic_question = !directive(clause, Some(project))
        && (clause.ends_with('呢')
            || (lower.trim().ends_with(['?', '？'])
                && (clause == name
                    || has_evaluation(clause)
                    || ["what ", "how ", "when ", "who ", "where ", "why "]
                        .iter()
                        .any(|word| clause.starts_with(word)))));
    matches!(
        classify_utterance(raw).disposition,
        TurnDisposition::DiscussionOnly
            | TurnDisposition::QuotedRelay
            | TurnDisposition::AmbiguousConsultation
            | TurnDisposition::HypotheticalInquiry
    ) || (clause.is_empty() && !quoted.is_empty())
        || asks_for_explanation(turn)
        || asks_for_opinion(clause)
        || has_deliberative_terms(clause)
        || reads(clause)
        || topic_question
        || (contains_target_token(clause, project)
            && clause_has_target_negation(clause)
            && !investigation::no_edits(clause))
        || status
        || advice
}

/// Grammatical request markers are independent of the task's vocabulary.
/// The resolved project and object are authenticated separately by the caller.
fn directive(clause: &str, project: Option<&str>) -> bool {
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
    let Some(first) = clause.split_whitespace().next() else {
        return false;
    };
    if !first.is_ascii() {
        return project.is_some_and(|name| possessive_task(clause, name));
    }
    let subjects = [
        "i",
        "you",
        "he",
        "she",
        "we",
        "they",
        "it",
        "the",
        "there",
        "this",
        "that",
        "a",
        "an",
        "what",
        "where",
        "when",
        "why",
        "how",
        "who",
        "does",
        "did",
        "is",
        "was",
        "if",
        "whether",
        "which",
        "whose",
        "any",
        "anything",
        "are",
        "do",
        "were",
        "has",
        "have",
        "can",
        "could",
        "would",
        "will",
        "should",
        "about",
        "regarding",
    ];
    if !first.bytes().all(|b| b.is_ascii_alphabetic())
        || subjects.contains(&first)
        || first.ends_with("ed")
        || first.ends_with("ing")
        || (first.ends_with('s') && !first.ends_with("ss"))
        || has_any(
            clause,
            &[" not ", "never ", "already ", "suggest ", "discuss "],
        )
    {
        return false;
    }
    [" for ", " in ", " on ", " to "].iter().any(|prep| {
        clause.match_indices(prep).any(|(at, _)| {
            let target = &clause[at + prep.len()..];
            let target = target.strip_prefix("the ").unwrap_or(target);
            // "Project" qualifies the target, not the intent. Both forms
            // need the same imperative and the same resolved project.
            let qualified = target.strip_prefix("project ");
            if let Some(name) = project {
                let Some(rest) = qualified.unwrap_or(target).strip_prefix(name) else {
                    return false;
                };
                if !(rest.is_empty() || rest.starts_with([' ', '.', '!', '?'])) {
                    return false;
                }
            } else if qualified.is_none_or(|name| name.trim().is_empty()) {
                return false;
            }
            let mut words = clause[..at].split_whitespace().skip(1);
            let Some(object) = words.next() else {
                return false;
            };
            // A bare object may be plural ("Add tests for alpha"). Exclude
            // reports by the predicate, not by a noun's plural suffix.
            if matches!(object, "the" | "a" | "an" | "all" | "its") {
                return words.next().is_some();
            }
            if subjects.contains(&object) || object.ends_with("ing") {
                return false;
            }
            // The subject of a status report can span more than one word
            // ("Unit tests failed"). Only inspect the governing phrase,
            // leaving a coordinated instruction to its own clause.
            let states = [
                "is", "was", "are", "were", "has", "have", "had", "still", "now", "found", "broke",
                "broken", "went", "ran", "works", "fails", "passes", "runs", "crashes", "hangs",
                "breaks", "stalls", "succeeds", "remains", "returns",
            ];
            !std::iter::once(object)
                .chain(words)
                .take_while(|w| !matches!(*w, "and" | "then"))
                .any(|w| w.ends_with("ed") || states.contains(&w) || matches!(w, "pass" | "fail"))
        })
    })
}

fn possessive_task(clause: &str, project: &str) -> bool {
    let Some((prefix, suffix)) = clause.split_once(project) else {
        return false;
    };
    let prefix = prefix.trim();
    // In Chinese the verb precedes the possessive project phrase. Exclude
    // reports, observations, conditionals, negation and indirect questions.
    let suffix = suffix.trim_start();
    let Some(object) = suffix
        .strip_prefix("项目的")
        .or_else(|| suffix.strip_prefix("工程的"))
        .or_else(|| suffix.strip_prefix('的'))
    else {
        return false;
    };
    !object.trim().is_empty()
        && subjectless_verb(prefix)
        && !has_any(
            object,
            &["吗", "呢", "有何", "怎样", "什么", "为什么", "如何"],
        )
}

fn subjectless_verb(prefix: &str) -> bool {
    (1..=3).contains(&prefix.chars().count())
        && prefix
            .chars()
            .all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        && !prefix.contains([
            '我', '你', '他', '她', '谁', '不', '别', '未', '无', '没', '若', '已', '正', '了',
            '过', '能', '想', '的', '是',
        ])
        && !has_any(
            prefix,
            &[
                "昨天", "今天", "刚才", "关于", "对于", "发现", "看到", "有关", "听说", "来自",
                "有人", "目前", "最近", "讨论", "假如", "如果", "是否", "建议", "查看", "看看",
                "了解", "咨询", "担心", "报告", "听到", "记录", "说明",
            ],
        )
}

// A project name can also be the subject of a description of the software
// (“app 先加载缓存，再连接网络”). Infer an address to people only when the
// user names the team or tells them to convene, and gives them a separate
// sequenced task. A meeting or a topic on its own grants no write authority.
fn addressed_sequence(clauses: &[String], project: &str) -> bool {
    let Some((opening, following)) = clauses.split_first() else {
        return false;
    };
    let Some(rest) = opening.strip_prefix(project) else {
        return false;
    };
    let rest = rest.trim_start();
    let rest = rest
        .strip_prefix("项目")
        .or_else(|| rest.strip_prefix("工程"))
        .unwrap_or(rest)
        .trim_start();
    let team = rest
        .strip_prefix("团队")
        .or_else(|| rest.strip_prefix("小组"));
    let instruction = team.unwrap_or(rest).trim_start();
    let Some(first) = instruction.strip_prefix('先') else {
        return false;
    };
    if meeting_question(instruction) {
        return false;
    }
    if team.is_none() {
        let Some(topic) = MEETING_FIRST
            .iter()
            .find_map(|m| instruction.strip_prefix(m))
        else {
            return false;
        };
        // A second action in the opening clause must also be coordinated.
        // An account of what was discussed does not address the team.
        if !topic.is_empty() && !topic.starts_with('再') {
            return false;
        }
    }
    if !sequence_step(first, false) || following.is_empty() {
        return false;
    }
    following.iter().enumerate().all(|(i, clause)| {
        next_step(clause).is_some_and(|step| sequence_step(step, i + 1 == following.len()))
    })
}

fn next_step(clause: &str) -> Option<&str> {
    clause
        .strip_prefix("然后")
        .or_else(|| clause.strip_prefix("接着"))
        .or_else(|| clause.strip_prefix('再'))
        .map(str::trim_start)
}

// An inquiry or report about completed work can govern the whole sequence
// across commas. A separate sentence cannot retract a preceding assignment.
pub(super) fn sequence_progress(plain: &str, clauses: &[String]) -> bool {
    let [first, middle @ .., last] = clauses else {
        return false;
    };
    let breaks = ['。', '！', '!', '；', ';', '\n'];
    let sentence = plain.trim().trim_end_matches(breaks);
    let team = ["团队", "小组"].iter().any(|label| {
        first
            .split_once(label)
            .is_some_and(|(_, step)| step.trim_start().starts_with('先'))
    });
    (team || has_any(first, MEETING_FIRST))
        && !sentence.contains(breaks)
        && !sentence.contains(". ")
        && middle.iter().all(|c| next_step(c).is_some())
        && next_step(last).is_some_and(step_progress)
}

fn step_progress(step: &str) -> bool {
    let body = step.trim_end_matches(['?', '？']);
    ["了吗", "了么", "了没", "了没有", "过吗", "过么"]
        .iter()
        .any(|suffix| body.ends_with(suffix))
        || ["已经", "早已", "现已", "曾经"].iter().any(|marker| {
            // A completed action can describe the object of a new request.
            body.split_once(marker)
                .is_some_and(|(_, rest)| !rest.contains('的'))
        })
}

// Only the governing phrase has to look like a subjectless imperative.
// Its object may include an identifier, a path or a description of a fault.
fn sequence_step(body: &str, final_step: bool) -> bool {
    let stem = body.char_indices().nth(2).map_or(body.len(), |(i, _)| i);
    let (verb, object) = body.split_at(stem);
    if !subjectless_verb(verb)
        || clause_has_target_negation(body)
        || clause_has_meta_discussion(body)
        || conditional(body)
        || reads(body)
        || step_progress(body)
        || body.ends_with(['吗', '呢', '么', '了', '？', '?'])
        || object.starts_with('了')
        || matches!(
            verb,
            "出现"
                | "发生"
                | "变成"
                | "大家"
                | "只看"
                | "大概"
                | "考虑"
                | "可能"
                | "似乎"
                | "曾经"
        )
    {
        return false;
    }
    // A bare predicate, indirect question or reported state supplies
    // no separate task to perform after the preparation.
    !final_step
        || (!object.trim().is_empty()
            && !body.contains("是否")
            && !report_inquiry(body)
            && body != "就这样"
            && !matches!(
                object.trim(),
                "成功" | "失败" | "正常" | "良好" | "报错" | "异常" | "崩溃"
            ))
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
    let clauses = split_clauses(&plain);
    if !quoted.is_empty() || reserved(&plain.to_lowercase(), &clauses) {
        return false;
    }
    let mut restricted = false;
    let mut request = Vec::new();
    let mut documents_only = false;
    for clause in clauses {
        if investigation::code_restriction(&clause)
            || investigation::other_files_restriction(&clause)
        {
            restricted = true;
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
    // "Only add X.md" can be local to the item while a shared clause
    // describes the type of deliverable for the two projects.
    let local_only = split_clauses(item).iter().any(|clause| {
        clause
            .split_once(&path.to_lowercase())
            .is_some_and(|(prefix, _)| has_any(prefix, &["只", "仅", "only "]))
    });
    restricted
        && (documents_only
            || (local_only && has_any(&plain.to_lowercase(), &["文档", "documentation", "docs"])))
        && request.iter().any(|clause| directive(clause, None))
        && classify_utterance(&request.join("，")).disposition == TurnDisposition::ActionOrOpen
        && documents.next() == Some(path)
        && documents.all(|candidate| candidate == path)
}

pub(super) fn permitted(turn: &Value, kind: &str) -> bool {
    permitted_for(turn, kind, None)
}

pub(super) fn after_report_reference(lower: &str) -> Option<&str> {
    let instruction = lower.trim();
    let instruction = ["请你", "请", "麻烦", "帮我"]
        .iter()
        .find_map(|p| instruction.strip_prefix(p))
        .unwrap_or(instruction)
        .trim_start();
    ["按照", "按", "根据", "依据", "照着", "基于"]
        .iter()
        .find_map(|p| instruction.strip_prefix(p))
        .and_then(|r| {
            ["刚才", "刚刚", "上一份", "刚验收", "这份", "那份"]
                .iter()
                .find_map(|p| r.trim_start().strip_prefix(p))
        })
        .and_then(|r| {
            ["报告", "调查报告", "排查报告", "结论"]
                .iter()
                .find_map(|p| r.trim_start_matches('的').strip_prefix(p))
        })
        .or_else(|| {
            [
                "based on the last report",
                "using the accepted report",
                "based on that report",
            ]
            .iter()
            .find_map(|p| instruction.strip_prefix(p))
        })
}

/// Requests for a summary, enumeration or estimate ask about existing
/// information. Check the lead phrase so a task about an overview page or
/// an estimation algorithm can still be dispatched.
pub(super) fn report_inquiry(mut body: &str) -> bool {
    while let Some(rest) = [
        "先", "再", "简单", "简要", "大致", "快速", "给我", "briefly ", "quickly ", "just ",
    ]
    .iter()
    .find_map(|p| body.strip_prefix(p))
    {
        body = rest.trim_start();
    }
    let summary = [
        "概括", "归纳", "梳理", "整理", "总结", "复述", "解读", "汇总", "提炼", "列出", "列举",
    ];
    let assessment = [
        "分析",
        "评估",
        "估算",
        "估计",
        "测算",
        "算一下",
        "审阅",
        "确认",
        "对比",
        "判断",
    ];
    if summary
        .iter()
        .chain(&assessment)
        .any(|p| body.starts_with(p))
    {
        return true;
    }
    let mut words = body.split_ascii_whitespace();
    let Some(verb) = words.next() else {
        return false;
    };
    let summary = [
        "read",
        "review",
        "check",
        "tell",
        "recap",
        "list",
        "enumerate",
        "outline",
        "explain",
        "describe",
        "summarize",
        "summarise",
    ];
    let assessment = [
        "advise", "estimate", "assess", "evaluate", "compare", "analyse", "analyze",
    ];
    if summary.contains(&verb) || assessment.contains(&verb) {
        return true;
    }
    let information = [
        "overview",
        "summary",
        "breakdown",
        "estimate",
        "assessment",
        "advice",
        "explanation",
        "list",
        "status",
        "recap",
        "digest",
        "description",
        "analysis",
        "details",
        "insights",
    ];
    matches!(verb, "give" | "share" | "provide" | "show" | "send")
        && words.any(|word| information.contains(&word.trim_end_matches(['.', ',', '?', '!'])))
}

/// Recognize an instruction referring back to a specific recent report.
/// This only establishes the syntax of the request. The caller must bind the
/// report to an accepted goal and a fresh, authorized read in this turn.
pub(in crate::store::work::personal) fn report_instruction(turn: &Value) -> bool {
    if turn["source"] != "local_human_composer"
        || turn["dispatch_evidence"].is_string()
        || turn["continuation"]["text"].is_string()
        || turn["continuation"]["change"].is_string()
    {
        return false;
    }
    let (outer, quoted) = split_quoted_spans(turn["prompt"].as_str().unwrap_or_default());
    let lower = outer.to_lowercase();
    let Some(what) = after_report_reference(&lower) else {
        return false;
    };
    let clauses = split_clauses(&lower);
    if !quoted.is_empty()
        || turn_holds_execution(turn)
        || investigation::read_only(turn)
        || check_turn_allows_write_proposal(turn).is_some()
        || reserved(&lower, &clauses)
        || clauses
            .iter()
            .any(|c| clause_has_target_negation(c) || clause_has_meta_discussion(c) || reads(c))
        || has_any(
            &lower,
            &[
                "项目",
                "工程",
                "仓库",
                "project",
                "workspace",
                "repo ",
                "repository",
            ],
        )
    {
        return false;
    }
    let what = what.trim_start_matches([' ', '，', ',']);
    let Some(first) = split_clauses(what).into_iter().next() else {
        return false;
    };
    if asks_for_explanation(turn)
        || classify_utterance(what).disposition != TurnDisposition::ActionOrOpen
        || has_any(
            what,
            &[
                "建议", "讨论", "思路", "意见", "方案", "什么", "是否", "怎么", "等我", "suggest",
                "discuss", "do not ", "don't ", "never ", "only ",
            ],
        )
        || conditional(what)
        || what
            .trim_end_matches(['?', '？', '。'])
            .ends_with(['呢', '吗'])
    {
        return false;
    }
    // Require an actual imperative following the reference. A politeness
    // marker alone, or the report's own text, is never a command.
    if let Some(action) = first.strip_prefix("please ") {
        let mut words = action.split_ascii_whitespace();
        return words
            .next()
            .is_some_and(|verb| verb.bytes().all(|c| c.is_ascii_alphabetic()))
            && words.next().is_some();
    }
    let verb = first.strip_prefix('请').unwrap_or(&first);
    verb.strip_suffix("一下").is_some_and(|verb| {
        subjectless_verb(verb)
            && !verb.contains(['问', '查', '看', '读', '聊', '说', '听', '勿', '需', '应'])
    })
}

// A request to preserve a specific existing call is a compatibility
// constraint. A file, project or unqualified stop must retain its hold.
fn preserves_call(clause: &str) -> bool {
    let Some(subject) = ["不要动", "别动", "不要改", "别改"]
        .iter()
        .find_map(|end| clause.strip_suffix(end))
    else {
        return false;
    };
    let Some(call) = ["已有", "现有", "原有", "原来", "既有"]
        .iter()
        .find_map(|prefix| subject.strip_prefix(prefix))
    else {
        return false;
    };
    let call = call.strip_prefix('的').unwrap_or(call).trim();
    let Some((name, args)) = call.strip_suffix(')').and_then(|s| s.split_once('(')) else {
        return false;
    };
    let identifier = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    name.split('.').all(identifier) && (args.trim().is_empty() || identifier(args.trim()))
}

fn paired_delivery(clauses: &[String]) -> bool {
    // Each prohibition needs its own adjacent local instruction. One
    // complete pair cannot explain away a separate, unqualified hold.
    let mut paired = false;
    for (i, clause) in clauses.iter().enumerate() {
        if !publication_limit(clause) {
            continue;
        }
        let before = i > 0 && local_only(&clauses[i - 1]);
        let after = clauses.get(i + 1).is_some_and(|c| local_only(c));
        if !before && !after {
            return false;
        }
        paired = true;
    }
    paired
}

/// Before the model proposes a project, describe the scope of the hold.
/// This hint never grants authority or carries over to a human correction.
pub(in crate::store::work::personal) fn may_propose_local_goal(turn: &Value) -> bool {
    turn["turn_intent"]["mode"] == "explicit_hold"
        && !turn["decision_id"].is_string()
        && !investigation::read_only(turn)
        && !asks_for_explanation(turn)
        && assignment_with_limits(turn, None)
}

pub(super) fn proposal_block(turn: &Value, goal_project: Option<&str>) -> Option<TurnDisposition> {
    let block = check_turn_allows_write_proposal(turn)?;
    let local_goal = block == TurnDisposition::ExplicitHold
        && goal_project.is_some()
        && assignment_with_limits(turn, goal_project);
    (!local_goal).then_some(block)
}

/// Distinguish local delivery and compatibility constraints from a stop.
/// The team still receives the unmodified evidence and all its constraints.
fn assignment_with_limits(turn: &Value, project: Option<&str>) -> bool {
    if turn["source"] != "local_human_composer"
        || (turn["decision_id"].is_string() && turn["continuation"]["state"] != "done")
        || turn["continuation"]["change"].is_string()
        || turn["continuation"]["text"].is_string()
        || turn_holds_execution(turn)
    {
        return false;
    }
    // A single unmasked assignment uses the authenticated prompt directly.
    // Never take its project or delivery instructions from the proposal.
    let item = turn["dispatch_evidence"].as_str();
    if item.is_none() && project.is_some_and(|p| !names_project(turn, p)) {
        return false;
    }
    let prompt = turn["prompt"].as_str().unwrap_or_default();
    // A separate reservation, a discussion, or a quote must still be honored.
    let (outside, quoted) = split_quoted_spans(prompt);
    let mut clauses = split_clauses(&outside);
    let original = clauses.len();
    if clauses.iter().any(|c| publication_limit(c)) {
        if !paired_delivery(&clauses) {
            return false;
        }
        // Another team's private delivery limit cannot stop this item's
        // independent instruction or supply a missing half of its own limit.
        if let Some(item) = item {
            let mut context = split_clauses(item);
            context.extend(
                turn["dispatch_constraints"]["shared_clauses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_lowercase),
            );
            let independent = !context.iter().any(|c| publication_limit(c))
                && context.iter().any(|c| directive(c, project));
            if !independent && !paired_delivery(&context) {
                return false;
            }
        }
        clauses.retain(|c| !publication_limit(c));
    }
    if item.is_some() {
        clauses.retain(|c| !preserves_call(c));
    }
    clauses.len() < original
        && quoted.is_empty()
        && !text_holds_run(&outside.to_lowercase())
        && !clauses.iter().any(|c| clause_has_explicit_hold(c))
        && clauses
            .iter()
            .any(|c| !completion_report(c) && directive(c, None))
        && classify_utterance(&clauses.join("，")).disposition == TurnDisposition::ActionOrOpen
}

// A request to assess feasibility can itself be imperative. Its embedded
// verb describes an option, not permission to move or reassign the order.
fn explores_option(clause: &str) -> bool {
    let mut question = clause;
    for prefix in [
        "could you ",
        "would you ",
        "can you ",
        "please ",
        "麻烦",
        "请你",
        "请",
        "帮我",
        "先",
    ] {
        question = question
            .strip_prefix(prefix)
            .unwrap_or(question)
            .trim_start();
    }
    ["看看", "看一下", "看下", "评估一下", "评估", "确认一下"]
        .iter()
        .filter_map(|verb| question.strip_prefix(verb))
        .any(|rest| {
            ["能不能", "能否", "可不可以", "是否"]
                .iter()
                .any(|probe| rest.trim_start().starts_with(probe))
        })
        || [
            "see if ",
            "see whether ",
            "check whether ",
            "check if ",
            "is it possible to ",
        ]
        .iter()
        .any(|probe| question.starts_with(probe))
}

pub(super) fn permitted_for(turn: &Value, kind: &str, creation: Option<(&str, bool)>) -> bool {
    if turn["source"] != "local_human_composer" || !matches!(kind, "goal" | "order") {
        return false;
    }
    let raw = turn["prompt"].as_str().unwrap_or_default();
    let (outside, quoted) = split_quoted_spans(raw);
    let lower = outside.to_lowercase();
    let mut requests = split_clauses(&lower);
    let goal_project = creation
        .filter(|_| kind == "goal")
        .map(|(project, _)| project);
    if goal_project.is_some()
        && (turn["dispatch_evidence"].is_string() || paired_delivery(&requests))
    {
        requests.retain(|c| !completion_report(c));
    }
    if outside.trim().is_empty()
        || reserved(&lower, &requests)
        || kind == "order" && requests.iter().any(|s| explores_option(s))
    {
        return false;
    }
    let investigation =
        kind == "goal" && investigation::read_only(turn) && investigation::permits_review(raw);
    if proposal_block(turn, goal_project).is_some() && !investigation {
        return false;
    }
    let project = creation
        .filter(|(name, _)| kind == "goal" && !name.is_empty())
        .map(|(name, draft)| (name.to_lowercase(), draft));
    investigation
        || requests.iter().any(|c| {
            directive(c, project.as_ref().map(|(name, _)| name.as_str()))
                || project
                    .as_ref()
                    .is_some_and(|(name, draft)| *draft && draft_instruction(c, name))
        })
        || project.as_ref().is_some_and(|(name, draft)| {
            let end = ['。', '！', '!', '；', ';'];
            !draft
                && quoted.is_empty()
                && turn["dispatch_evidence"].as_str().is_none_or(|item| {
                    item.trim().trim_end_matches(end) == raw.trim().trim_end_matches(end)
                })
                && !turn["continuation"]["change"].is_string()
                && !turn["continuation"]["text"].is_string()
                && !turn_holds_execution(turn)
                && !investigation::read_only(turn)
                && addressed_sequence(&requests, name)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checking_a_scheduling_option_does_not_delegate_the_move() {
        let local = |text: &str| json!({"source":"local_human_composer","prompt":text});
        for text in [
            "看看能不能把 b 里不用等他的工作提到前面。",
            "帮我看看能否让乙项目另一个人先做。",
            "请先看一下可不可以把 b 的独立任务提前。",
            "Please see if we can move the independent work in b up.",
            "Check whether b can go first.",
            "Could you check if we can advance the next b order?",
        ] {
            assert!(!permitted(&local(text), "order"), "{text}");
        }
        for text in [
            "现在让 b 里另一个人先做能做的。",
            "请把 b 里不依赖他的下一项提前。",
            "Please move the ready task in project b first.",
            "Can you move the ready task in b up?",
        ] {
            assert!(permitted(&local(text), "order"), "{text}");
        }
    }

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
            "请给 alpha 只新增 GUIDE.md 文档，不要改代码、测试或任何文件。",
            "请给 alpha 准备 GUIDE.md 文档，不要改 GUIDE.md 和其他文件。",
            "请给 alpha 只新增 GUIDE.md 文档，不要改代码、测试或其他文件。先别派工。",
            "Please only add GUIDE.md as documentation. Do not edit any files.",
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
            assert!(permitted_for(&turn, "goal", Some((name, true))), "{prompt}");
            assert!(!permitted(&turn, "goal"));
            assert!(!permitted_for(&turn, "goal", Some(("other", true))));
            assert!(!permitted_for(&turn, "order", Some((name, true))));
        }
        for prompt in [
            "给 a 工程登记一个目标，让 Agent 能看到当前日期，以后好做计划任务。先给我审核，批准后再办。",
            "a 登记了一个草稿。", "a 登记的是什么目标？", "a 登记过的目标",
            "仅讨论：在 a 登记登录排查草稿", "不要在 a 登记登录目标。",
            "同事写了“a 登记登录排查目标”。", "Please create a draft for my approval.",
        ] {
            assert!(!permitted_for(&local(prompt), "goal", Some(("a", true))), "{prompt}");
        }
    }

    #[test]
    fn an_addressed_task_may_omit_the_polite_prefix() {
        let plan = json!({"kind":"goal","action":"create","target":{"project":"alpha"}});
        for text in [
            "修复 alpha 项目的登录问题并补齐测试。",
            "重构 alpha 工程的依赖解析器。",
            "Fix the login bug in alpha.",
            "修复 alpha 的登录问题。",
            "Fix login in alpha.",
            "Add tests for alpha.",
            "Add tests for project alpha.",
            "Add regression tests for project alpha.",
            "Consolidate endpoints in the alpha project.",
            "Harden checks on project alpha.",
            "Port fixtures to alpha.",
            "Compress logs in the project alpha.",
            "Fix the sign-in countdown in the alpha project. Keep the existing format working and add regression tests.",
            "Stabilize the flaky tests for alpha.",
            "Port the export module to alpha and run its tests.",
        ] {
            let turn = json!({"source":"local_human_composer","prompt":text});
            assert!(delegated_plan(&turn, &plan), "{text}");
            let mut other = plan.clone();
            other["target"]["project"] = json!("beta");
            assert!(!delegated_plan(&turn, &other), "{text}");
            let remote = json!({"source":"order_result","prompt":text});
            assert!(!delegated_plan(&remote, &plan), "{text}");
        }
    }

    #[test]
    fn v05_a_question_about_completion_after_a_meeting_stays_in_chat() {
        let local = |prompt: &str| json!({"source":"local_human_composer","prompt":prompt});
        let plan = json!({"kind":"goal","action":"create","target":{"project":"app"}});
        for prompt in [
            "app 先开会再决定是否切换存储方案，然后实现导出了吗？",
            "app 先开个会，接着核对字段，再更新 CSV 导出了没",
            "app 先开会，然后试过新方案了吗？",
            "app 团队先核对缓存条目，再合并重复记录了没",
            "app 小组先核验字段，接着更新 CSV 导出了没有",
            "app 团队先开会讨论过方案，然后导出测试已经通过。",
        ] {
            let turn = local(prompt);
            assert_eq!(
                proposal_block(&turn, Some("app")),
                Some(TurnDisposition::AmbiguousConsultation),
                "{prompt}"
            );
            assert!(!delegated_plan(&turn, &plan));
        }
        for prompt in [
            "麻烦 app 先开会再决定是否切换存储方案，然后实现导出？",
            "请让 app 先开会，再更新 CSV 导出，可以吗？",
            "请让 app 先开会并修复导出。再问一句：昨天的登录问题修好了吗？",
        ] {
            let turn = local(prompt);
            assert_eq!(proposal_block(&turn, Some("app")), None, "{prompt}");
            assert!(delegated_plan(&turn, &plan));
        }
        let unclear = local("先开会，然后实现导出。");
        assert_eq!(proposal_block(&unclear, Some("app")), None);
        assert!(!delegated_plan(&unclear, &plan));
    }

    #[test]
    fn v05_a_named_team_can_receive_a_sequence_without_a_polite_prefix() {
        let local = |prompt: &str| json!({"source":"local_human_composer","prompt":prompt});
        let plan = json!({"kind":"goal","action":"create","target":{"project":"app"}});
        for prompt in [
            "app 先开会再决定是否切换存储方案，然后实现导出。",
            "APP 项目先开个会，接着统一校验规则。",
            "app 工程先开会，再梳理依赖，然后压缩日志。",
            "app 团队先核对缓存条目，再合并重复记录。",
            "app 小组先核验字段，接着更新 CSV 导出。",
            "app 团队先核对缓存条目，再清理已经失效的记录。",
            "app 先开会，再更新 CSV 导出。",
            "app 先开会，再修复过滤器。",
            "app 先开会，再修复导出失败。",
            "app 先开会，再更新未完成任务列表。",
        ] {
            let turn = local(prompt);
            assert!(delegated_plan(&turn, &plan), "{prompt}");
            assert!(!permitted(&turn, "goal"));
            assert!(!permitted_for(&turn, "order", Some(("app", false))));
            assert!(!permitted_for(&turn, "goal", Some(("app-old", false))));
            assert!(!permitted_for(&turn, "goal", Some(("ap", false))));
            assert!(!permitted_for(&turn, "goal", Some(("app", true))));
            let mut different = turn.clone();
            different["dispatch_evidence"] = json!("app 的另一项工作");
            assert!(!delegated_plan(&different, &plan));
            let mut item = turn.clone();
            item["dispatch_evidence"] = json!(prompt.trim_end_matches('。'));
            assert!(delegated_plan(&item, &plan));
            let mut remote = turn.clone();
            remote["source"] = json!("order_result");
            assert!(!delegated_plan(&remote, &plan));
        }
        for prompt in [
            "app 先开会再决定是否切换存储方案，然后实现导出了吗？",
            "app 已经先开会再决定是否切换存储方案，然后实现导出。",
            "app 是否先开会再决定是否切换存储方案，然后实现导出？",
            "app 先开会再决定是否切换存储方案，然后实现导出吗",
            "app 先开会，再实现了导出。",
            "app 先开会讨论过方案，然后实现导出。",
            "昨天 app 先开会，然后实现导出。",
            "同事说，app 先开会，然后实现导出。",
            "“app 先开会，然后实现导出。”",
            "app 先开会，然后“实现导出”。",
            "只讨论 app 先开会，然后实现导出。",
            "不要给 app 先开会，然后实现导出。",
            "app 先开会，然后不要实现导出。",
            "app 先开会，然后只看进度。",
            "app 先开会，然后看看进度。",
            "app 先开会，然后讨论一下。",
            "app 先开会，然后就这样。",
            "app 先开会，然后出现错误。",
            "app 先开会，然后导出失败。",
            "app 先开会，然后 beta 实现导出。",
            "app 或 beta 先开会，然后实现导出。",
            "app-old 先开会，然后实现导出。",
            "app 先开会。",
            "app 先开会，再决定是否切换存储方案。",
            "先开会再决定是否切换存储方案，然后实现导出。",
            "app 先读取配置，然后显示首页。",
            "app 先加载缓存，再连接网络。",
            "app 先显示开会通知，然后弹出对话框。",
            "app 先开会，然后结果正常。",
            "app 先开会，然后进度正常。",
            "app 先开会，然后状态良好。",
            "app 先开会，然后大概实现导出。",
            "app 先开会，然后考虑实现导出。",
            "app 先开会，然后是否实现导出。",
        ] {
            assert!(!delegated_plan(&local(prompt), &plan), "{prompt}");
        }
    }

    #[test]
    fn project_mentions_and_reports_do_not_delegate_a_task() {
        let plan = json!({"kind":"goal","action":"create","target":{"project":"alpha"}});
        for text in [
            "我看到 alpha 项目的登录问题。",
            "昨天 alpha 项目的状态很好。",
            "昨天修复了 alpha 项目的登录问题。",
            "请问你怎么看 alpha 项目的登录问题？",
            "关于 alpha 项目的登录问题。",
            "正在修复 alpha 工程的登录问题。",
            "修复了 alpha 项目的登录问题。",
            "同事说，‘修复 alpha 工程的登录问题。’",
            "讨论 alpha 项目的登录方案，先别派工。",
            "修复 alpha 项目的问题可行吗？",
            "有没有人能修复 alpha 项目的登录问题？",
            "I saw a login bug in alpha.",
            "Login is broken in alpha.",
            "Tests failed in alpha.",
            "Tests failed in project alpha.",
            "Unit tests failed in project alpha.",
            "Regression tests are failing in alpha.",
            "Unit tests pass in project alpha.",
            "Tests failed in the project alpha.",
            "Tests are failing in project alpha.",
            "Regression found in project alpha.",
            "Export works in project alpha.",
            "Deployment succeeded for project alpha.",
            "Build broke on project alpha.",
            "Tests pass in project alpha.",
            "The tests failed in project alpha.",
            "Add tests for project alpha-old.",
            "Do not add tests for project alpha.",
            "The maintainer wrote 'Add tests for project alpha.'",
            "Tests are failing in alpha.",
            "Regression found in alpha.",
            "Updated login for alpha.",
            "Export works in alpha.",
            "Which test runs in alpha?",
            "关于 alpha 的登录问题。",
            "发现 alpha 的登录问题。",
            "修复了 alpha 的登录问题。",
            "Any suggestions for alpha?",
            "Have we fixed the bug in alpha?",
            "We could fix a bug in alpha.",
            "Do not fix export for alpha.",
            "Fix the login bug in alpha-old.",
            "Fix the login bug in the alpha-old project.",
            "There is a bug in the alpha project.",
            "They wrote: ‘Fix the login bug in alpha.’",
            "Only discuss how to fix export for alpha.",
        ] {
            let turn = json!({"source":"local_human_composer","prompt":text});
            assert!(!delegated_plan(&turn, &plan), "{text}");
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
    fn final_acceptance_never_releases_a_prior_review_or_a_dependency() {
        let local = |prompt: &str| json!({"source":"local_human_composer","prompt":prompt});
        for user in [
            "请给 delta 改一下接口，做完跑测试，等我验收。",
            "请安排 delta 现在开工，提交后等我验收！",
        ] {
            assert!(permitted(&local(user), "goal"), "{user}");
        }
        for user in [
            "请给 delta 改接口，做完先等我确认，最后等我验收。",
            "请等我验收上一个改动以后，再给 delta 安排开工。",
            "请给 delta 做方案，完成后等我审批。",
            "请给 delta 改一下接口，等我验收后再提交。",
            "只讨论一下，假如让 delta 现在开工，等我验收。",
            "先给我审核，给 delta 做接口，完成后等我验收。",
            "请暂停 delta，等我验收。",
        ] {
            assert!(!permitted(&local(user), "goal"), "{user}");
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
