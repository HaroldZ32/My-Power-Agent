//! Structural turn-intent classification for personal secretary chat (M65 B4).
//!
//! Distinguishes read-only discussion, hypothetical inquiries, third-party
//! quotations, explicit hold/pause instructions, and non-committal consultations
//! from actionable user delegations. Operates strictly on the authenticated
//! local human utterance (never model text, tool outputs, or recalled memories).
use serde_json::{json, Value};
mod dispatch;
pub(super) use dispatch::{conversation_only, may_propose_local_goal, report_instruction};
pub(super) mod investigation;
pub(super) mod scoped;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnDisposition {
    ActionOrOpen,
    DiscussionOnly,
    HypotheticalInquiry,
    QuotedRelay,
    ExplicitHold,
    AmbiguousConsultation,
}

impl TurnDisposition {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::ActionOrOpen => "action_or_open",
            Self::DiscussionOnly => "discussion_only",
            Self::HypotheticalInquiry => "hypothetical_inquiry",
            Self::QuotedRelay => "quoted_relay",
            Self::ExplicitHold => "explicit_hold",
            Self::AmbiguousConsultation => "ambiguous_consultation",
        }
    }

    pub(super) fn blocks_write_proposal(self) -> bool {
        !matches!(self, Self::ActionOrOpen)
    }
}

#[derive(Debug, Clone)]
pub(super) struct TurnIntent {
    pub disposition: TurnDisposition,
    pub signals: Vec<&'static str>,
}

impl TurnIntent {
    pub(super) fn to_json(&self, raw_text: &str, source: &str) -> Value {
        json!({
            "mode": self.disposition.as_str(),
            "blocks_write": self.disposition.blocks_write_proposal(),
            "may_propose_read_only_investigation": self.disposition == TurnDisposition::ExplicitHold
                && investigation::permits_review(raw_text),
            "signals": self.signals,
            "source": source,
            "raw_length": raw_text.chars().count(),
        })
    }
}

/// Split `raw` into `(outer_unquoted, quoted_segments)`, handling paired CJK
/// and ASCII quotation marks (`「」`, `『』`, `“”`, `‘’`, `""`, `''`).
pub(super) fn split_quoted_spans(raw: &str) -> (String, Vec<String>) {
    split_quotes(raw, false)
}

/// A mask for locating clause boundaries in the original authenticated text.
/// Mask one space per byte so non-ASCII quotations cannot shift offsets.
pub(super) fn quote_mask(raw: &str) -> String {
    split_quotes(raw, true).0
}

fn split_quotes(raw: &str, preserve_offsets: bool) -> (String, Vec<String>) {
    let mut outer = String::with_capacity(raw.len());
    let mut quoted = Vec::new();
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (_, ch) = chars[i];
        let closer = match ch {
            '「' => Some('」'),
            '『' => Some('』'),
            '“' => Some('”'),
            '‘' => Some('’'),
            '"' => Some('"'),
            '\'' => {
                // Do not treat English contractions like "don't" or "let's" as quotes.
                let prev_alpha = i > 0 && chars[i - 1].1.is_alphabetic();
                let next_alpha = i + 1 < chars.len() && chars[i + 1].1.is_alphabetic();
                if prev_alpha && next_alpha {
                    None
                } else {
                    Some('\'')
                }
            }
            _ => None,
        };
        if let Some(end_ch) = closer {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&(_, c)| c == end_ch) {
                let close_idx = i + 1 + rel_end;
                if preserve_offsets {
                    let end = chars[close_idx].0 + end_ch.len_utf8();
                    outer.extend(std::iter::repeat_n(' ', end - chars[i].0));
                } else {
                    quoted.push(raw[chars[i].0 + ch.len_utf8()..chars[close_idx].0].to_owned());
                    outer.push(' ');
                }
                i = close_idx + 1;
                continue;
            }
        }
        outer.push(ch);
        i += 1;
    }
    (outer, quoted)
}

// Accepting the delivered result is already the user's responsibility.
// Deciding what the acceptance criteria should be is a separate decision.
fn delivery_acceptance(before: &str, after: &str) -> bool {
    let object = after.trim_end_matches(['.', '。']).trim();
    let subject = before.strip_suffix('由').unwrap_or(before).trim_end();
    if object.is_empty() {
        return matches!(
            subject.strip_prefix("是否").unwrap_or(subject).trim_start(),
            "验收" | "交付验收" | "最终验收" | "最后验收" | "最终验收结果" | "验收结果"
        );
    }
    if subject.is_empty()
        && matches!(
            object.strip_prefix("是否").unwrap_or(object).trim_start(),
            "验收" | "最终验收" | "验收结果" | "验收与否"
        )
    {
        return true;
    }
    let Some(delivery) = object.strip_prefix("whether to accept ") else {
        return false;
    };
    let delivery = delivery.strip_prefix("the ").unwrap_or(delivery);
    matches!(
        delivery.strip_prefix("final ").unwrap_or(delivery),
        "result" | "delivery" | "submission" | "deliverable" | "work"
    )
}

const MEETING_FIRST: &[&str] = &[
    "先开会",
    "先开个会",
    "先讨论再",
    "开会后再",
    "先开技术会",
    "meet first",
    "hold a meeting first",
    "discuss before",
];

const USER_DECIDES: &[&str] = &[
    "我来决定",
    "由我决定",
    "本人决定",
    "我来拍板",
    "我拍板",
    "我来定",
    "由我定",
    "我亲自决定",
    "我最终确认",
    "i will decide",
    "i'll decide",
    "leave the decision to me",
    "my final decision",
];

fn meeting_question(clause: &str) -> bool {
    // Spoken questions often omit the question mark. Check the outer
    // instruction first so “我来决定是否先开会” remains a reservation.
    let Some((before, after, marker)) = MEETING_FIRST
        .iter()
        .chain(USER_DECIDES)
        .filter_map(|&marker| {
            let (before, after) = clause.split_once(marker)?;
            Some((before, after, marker))
        })
        .min_by_key(|(before, ..)| before.len())
    else {
        return false;
    };
    clause.ends_with(['?', '？', '吗', '么'])
        || questions_directive(
            before.trim_end(),
            after.trim_start(),
            USER_DECIDES.contains(&marker),
        )
}

// “是否由我决定” questions who decides. In “是否切换由我决定” the
// preceding indirect question is the topic of a user decision instead.
fn questions_directive(before: &str, after: &str, decision: bool) -> bool {
    if after.starts_with("是否") && !decision {
        return true;
    }
    if ["should we", "should i", "can we", "do we need to"]
        .iter()
        .any(|intro| contains_target_token(before, intro))
        || before.ends_with("whether")
        || (!decision && before.contains("whether "))
    {
        return true;
    }
    before.rsplit_once("是否").is_some_and(|(_, topic)| {
        !decision
            || matches!(
                topic.trim().trim_end_matches('由'),
                "" | "应" | "该" | "应该" | "要" | "需要" | "可以" | "必须"
            )
    })
}

// These restrictions only narrow how an already-authorized item may proceed.
// They cannot grant permission to dispatch or to change an existing goal.
pub(super) fn meeting_limits(evidence: &str) -> (bool, bool) {
    let (plain, _) = split_quoted_spans(evidence);
    let clauses = split_clauses(&plain);
    if dispatch::sequence_progress(&plain, &clauses) {
        return (false, false);
    }
    let mut first = false;
    let mut reserved = false;
    for clause in clauses {
        if meeting_question(&clause)
            || clause_has_strict_readonly_meta(&clause)
            || has_any(
                &clause,
                &[
                    "记录里",
                    "示例",
                    "文档写",
                    "例子",
                    "example",
                    "the phrase",
                    "要不要",
                ],
            )
        {
            continue;
        }
        let directive = |patterns: &[&str], decision: bool| {
            patterns.iter().any(|pattern| {
                clause.match_indices(*pattern).any(|(i, matched)| {
                    if pattern.is_ascii() && !contains_target_token(&clause, pattern) {
                        return false;
                    }
                    let before = clause[..i].trim_end();
                    let after = clause[i + matched.len()..].trim_start();
                    if questions_directive(before, after, decision)
                        || (decision && delivery_acceptance(before, after))
                    {
                        return false;
                    }
                    // 定 in 定义, 定位 or 定制 describes work, not a
                    // decision the user has reserved for themselves.
                    if matched.ends_with('定') && after.starts_with(['义', '位', '制']) {
                        return false;
                    }
                    if matched == "本人决定"
                        && !before.is_empty()
                        && !before.ends_with(['由', '我'])
                    {
                        return false;
                    }
                    !after.starts_with(['吗', '么', '？', '?'])
                        && ![
                            "不用",
                            "不必",
                            "不需要",
                            "无需",
                            "不要",
                            "别",
                            "不让",
                            "不用让",
                            "不由",
                            "不",
                            "不是",
                            "取消",
                            "不打算",
                            "不要求",
                            "don't",
                            "do not",
                            "not",
                            "no need to",
                            "without",
                        ]
                        .iter()
                        .any(|skip| before.ends_with(*skip))
                })
            })
        };
        first |= directive(MEETING_FIRST, false);
        reserved |= directive(USER_DECIDES, true);
    }
    (first, reserved)
}

/// Only the authenticated task or workbench instruction is evidence.
/// Explicit choices on a structured request retain their existing meaning.
pub(in crate::store::work) fn meeting_constraints(raw: &str, target: &mut Value) {
    let (first, decision) = meeting_limits(raw);
    if target.get("meeting_decision").is_none() {
        target["meeting_decision"] = json!(decision);
    }
    if target.get("meeting_first").is_none() {
        target["meeting_first"] = json!(first || target["meeting_decision"] == true);
    }
}

#[cfg(test)]
mod meeting_limit_tests {
    use super::{meeting_constraints, meeting_limits};
    use serde_json::json;

    #[test]
    fn v13_structured_choices_survive_normalizing_a_direct_task() {
        let mut local = json!({"meeting_first":false, "meeting_decision":false});
        meeting_constraints("先开会，再修复导出", &mut local);
        assert_eq!(local["meeting_first"], false);
        let mut reserved = json!({"meeting_decision":true});
        meeting_constraints("Fix export", &mut reserved);
        assert_eq!(reserved["meeting_first"], true);
        assert_eq!(reserved["meeting_decision"], true);
    }

    #[test]
    fn v13_a_progress_question_does_not_request_a_meeting() {
        for text in [
            "app 先开会再决定是否切换存储方案，然后实现导出了吗？",
            "app 先开个会，接着核对字段，再更新 CSV 导出了没",
            "app 先开会，然后试过新方案了吗？",
            "app 团队先开会讨论过方案，然后导出测试已经通过。",
        ] {
            assert_eq!(meeting_limits(text), (false, false), "{text}");
        }
        for text in [
            "app 先开会再决定是否切换存储方案，然后实现导出。",
            "麻烦 app 先开会再决定是否切换存储方案，然后实现导出？",
            "请让 app 先开会，再更新 CSV 导出，可以吗？",
            "请让 app 先开会。上次的导出修好了吗？",
            "请让 app 先开会。然后上次的导出修好了吗？",
            "请让 app 先开会并修复导出。再问一句：昨天的登录问题修好了吗？",
        ] {
            assert_eq!(meeting_limits(text), (true, false), "{text}");
        }
    }

    #[test]
    fn v13_distinguish_a_decision_topic_from_a_question_about_meeting() {
        for (source, expected) in [
            (
                "先开会再决定是否切换存储方案，然后实现导出。",
                (true, false),
            ),
            ("修复导出，先开会，是否切换存储方案由我决定。", (true, true)),
            ("我来决定是否切换存储方案。", (false, true)),
            ("我来决定是否先开会。", (false, true)),
            (
                "Meet first to decide whether to switch storage.",
                (true, false),
            ),
            (
                "Meet first, I will decide whether to change storage.",
                (true, true),
            ),
            (
                "Fix export. Whether we change storage is my final decision.",
                (false, true),
            ),
            ("是否应该先开会？", (false, false)),
            ("是否先开会再实施？", (false, false)),
            ("是否由我决定切换存储方案？", (false, false)),
            ("是否先开会", (false, false)),
            ("是否由我决定", (false, false)),
            ("是否需要由我决定", (false, false)),
            ("先开会再决定是否切换存储方案吗？", (false, false)),
            (
                "Do we need to meet first to decide whether to switch storage?",
                (false, false),
            ),
            ("Should we meet first?", (false, false)),
            ("Can we meet first to discuss this?", (false, false)),
            ("Can we meet first to discuss this", (false, false)),
            ("Should we meet first", (false, false)),
            ("Should I leave the decision to me?", (false, false)),
            ("只讨论是否先开会。", (false, false)),
            ("讨论一下先开会是否有帮助。", (false, false)),
            ("Only discuss whether to meet first.", (false, false)),
            ("不要先开会再决定是否切换存储方案。", (false, false)),
            ("是否切换存储方案不由我决定。", (false, false)),
            ("“先开会再决定是否切换”是文档示例。", (false, false)),
            ("先开会，是否验收由我决定。", (true, false)),
            ("先开会，我来决定是否验收。", (true, false)),
            (
                "Meet first. I will decide whether to accept the final result.",
                (true, false),
            ),
        ] {
            assert_eq!(meeting_limits(source), expected, "{source}");
        }
    }

    #[test]
    fn v13_only_user_evidence_may_reserve_a_decision() {
        for (source, expected) in [
            ("A 项目先开会再实现，产品方向我来决定", (true, true)),
            ("A 先开会，再拆任务", (true, false)),
            ("A 先开会，最终验收由我决定", (true, false)),
            ("A 先开会，验收标准由我决定", (true, true)),
            ("产品方向和最终验收由我决定", (false, true)),
            ("我来决定验收标准", (false, true)),
            ("最终验收由我拍板", (false, false)),
            (
                "I will decide whether to accept the final result.",
                (false, false),
            ),
            (
                "I will decide whether to accept the new direction.",
                (false, true),
            ),
            ("B 的产品方案由我拍板", (false, true)),
            ("最终方向由本人决定", (false, true)),
            ("最终方向由经理本人决定", (false, false)),
            ("不用本人决定", (false, false)),
            ("我来定义相关字段", (false, false)),
            ("问题由我定位", (false, false)),
            ("我来定方案", (false, true)),
            ("B 不用先开会，不由我决定", (false, false)),
            ("B 不用我来拍板", (false, false)),
            ("记录里写了先开会，文案包括「我来决定」", (false, false)),
            ("先开会吗？", (false, false)),
            ("Meet first, I'll decide this point", (true, true)),
            (
                "Do not meet first. The phrase 'I will decide' is an example",
                (false, false),
            ),
            ("Meet firstly", (false, false)),
        ] {
            assert_eq!(meeting_limits(source), expected, "{source}");
        }
    }
}

fn split_clauses(s: &str) -> Vec<String> {
    // Preserve dots inside project names and paths. An English sentence
    // such as “Do not edit files.” limits its own target, not the project
    // named by the preceding investigation request.
    s.replace(". ", "\n")
        .split(['，', ',', '。', '；', ';', '！', '!', '\n'])
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn has_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

// An instruction to put an assignment on hold governs execution. It does
// not retract the assignment. Match the whole timing clause so a retraction,
// a negated queue request, or a different object keeps its own meaning.
fn queue_without_starting(clause: &str) -> bool {
    let clause = clause.trim();
    let clause = clause.strip_prefix('请').unwrap_or(clause).trim();
    ["先排队", "只排队", "暂时排队", "排队"]
        .iter()
        .any(|prefix| {
            clause.strip_prefix(prefix).is_some_and(|tail| {
                let tail = tail.trim();
                (tail.is_empty() && *prefix != "排队")
                    || matches!(
                        tail,
                        "别做"
                            | "先别做"
                            | "不要做"
                            | "别执行"
                            | "先不执行"
                            | "暂不执行"
                            | "不要执行"
                    )
            })
        })
}

fn clause_has_explicit_hold(clause: &str) -> bool {
    if queue_without_starting(clause) || deferred_start(clause) {
        return false;
    }
    // Structural Chinese negation/hold before execution/mutation verbs, or standalone hold directives.
    const ZH_NEG_PREFIXES: &[&str] = &[
        "先别",
        "先不要",
        "先不用",
        "先不",
        "先勿",
        "暂不",
        "暂时别",
        "暂时不要",
        "暂时不",
        "目前别",
        "目前不要",
        "千万别",
        "千万不要",
        "可别",
        "别去",
        "不要去",
        "不用去",
        "无须",
        "无需",
    ];
    const ZH_MUTATION_VERBS: &[&str] = &[
        "办",
        "动",
        "改",
        "修复",
        "修好",
        "开发",
        "实现",
        "添加",
        "重构",
        "建",
        "招",
        "聘",
        "组队",
        "组个",
        "组一个",
        "安排",
        "交付",
        "删",
        "取消",
        "清空",
        "执行",
        "提交",
        "操作",
        "发",
        "下单",
        "立项",
        "处理",
        "调整",
        "变更",
        "派",
        "创建",
        "新增",
        "排查",
        "调查",
        "诊断",
        "复现",
        "撤",
        "清队列",
        "清掉",
    ];
    // Accept short retractions (先别组, 别拉团队). Single characters such as
    // 组 in 项目组 are not action verbs elsewhere in the lookahead window.
    let starts_team_action = |tail: &str| tail.trim_start().starts_with(['组', '搭', '拉', '做']);
    for p in ZH_NEG_PREFIXES {
        if let Some(pos) = clause.find(p) {
            let tail = &clause[pos + p.len()..];
            if tail.is_empty() || starts_team_action(tail) || has_any(tail, ZH_MUTATION_VERBS) {
                return true;
            }
        }
    }
    // Bare "别"/"不要"/"不用" immediately preceding a mutation verb (e.g. "不要建单", "别招人", "不用执行"),
    // excluding A-not-A question patterns like "要不要" ("要不要招人？").
    for neg in ["不要", "不用", "别"] {
        let mut search_from = 0usize;
        while let Some(rel) = clause[search_from..].find(neg) {
            let abs = search_from + rel;
            // 分别给/分别做 describes independent items. Its final
            // character is not an imperative negation.
            let distributive = neg == "别" && clause[..abs].ends_with('分');
            let is_a_not_a = (neg == "不要" && clause[..abs].ends_with('要'))
                || (neg == "不用" && clause[..abs].ends_with('用'));
            if !distributive && !is_a_not_a {
                let after = &clause[abs + neg.len()..];
                // Check within the next few chars for a mutation predicate.
                let window: String = after.chars().take(6).collect();
                if starts_team_action(after) || has_any(&window, ZH_MUTATION_VERBS) {
                    return true;
                }
            }
            search_from = abs + neg.len();
        }
    }
    has_any(
        clause,
        &[
            "暂缓办理",
            "那边别碰",
            "那边不要碰",
            "暂停办理",
            "先停",
            "停在这里",
            "按兵不动",
            "不执行",
            "不操作",
            "不提交",
            "不修改",
            "不做变更",
            "不办了",
            "先不办",
            "算了不办",
            "hold off",
            "never mind",
            "scratch that",
            "don't act",
            "do not act",
            "don't execute",
            "do not execute",
            "don't create",
            "do not create",
            "don't hire",
            "do not hire",
            "don't cancel",
            "do not cancel",
            "don't modify",
            "do not modify",
            "don't change",
            "do not change",
            "don't make any change",
            "no changes yet",
            "no action yet",
            "wait before doing",
            "not yet",
        ],
    )
}

fn clause_has_turn_retraction(clause: &str) -> bool {
    if matches!(
        clause,
        "算了" | "我收回" | "撤回刚才的话" | "别再弄了" | "啥也别办了"
    ) {
        return true;
    }
    if !clause_has_explicit_hold(clause) {
        return false;
    }
    // Whole-turn self-retraction / general hold ("算了暂时别办", "先别办", "停在这里", "never mind")
    // as opposed to a scoped secondary-step constraint ("拟一份交付单，先不要发布", "登记目标，先别开工",
    // "负责人换成 high，不动其他人", "只重试开 PR，别重复推送").
    has_any(
        clause,
        &[
            "算了",
            "作罢",
            "慢着",
            "先别办",
            "暂时别办",
            "先不要办",
            "暂时不要办",
            "先不用办",
            "先不办",
            "不办了",
            "先别改",
            "暂时别改",
            "暂缓办理",
            "暂停办理",
            "先停",
            "停在这里",
            "按兵不动",
            "hold off",
            "never mind",
            "scratch that",
            "forget it",
            "actually ",
            "no changes yet",
            "no action yet",
            "wait before doing",
        ],
    )
}

fn clause_has_strict_readonly_meta(clause: &str) -> bool {
    const STRICT_ZH: &[&str] = &[
        "只是讨论",
        "只讨论",
        "只想讨论",
        "只想聊聊",
        "只想了解",
        "只想评估",
        "仅讨论",
        "纯讨论",
        "只是聊聊",
        "随便聊聊",
        "光聊聊",
        "只是问问",
        "随便问问",
        "光问问",
        "仅咨询",
        "只是咨询",
        "只是了解",
        "只是评估",
    ];
    const STRICT_EN: &[&str] = &[
        "just discuss",
        "only discuss",
        "for discussion",
        "discussion only",
        "only asking",
        "just asking",
        "just curious",
        "just wondering",
    ];
    has_any(clause, STRICT_ZH) || has_any(clause, STRICT_EN)
}

fn clause_is_imperative_meeting_request(clause: &str) -> bool {
    !clause_has_explicit_hold(clause)
        && !clause_has_meta_discussion(clause)
        && has_any(
            clause,
            &[
                "开个会",
                "开会",
                "召开会议",
                "发起会议",
                "安排会议",
                "open a meeting",
                "start a meeting",
            ],
        )
}

fn clause_has_meta_discussion(clause: &str) -> bool {
    // Meta-framing indicating the user is only discussing/consulting, not delegating writes.
    // Note: intentionally excludes "先问问负责人" / "问一下负责人" (which delegates chat_inquiry).
    const META_ZH: &[&str] = &[
        "先讨论",
        "讨论一下",
        "探讨一下",
        "先聊聊",
        "先咨询",
        "先了解",
        "先评估一下",
        "做个测算",
        "算一下账",
    ];
    const META_EN: &[&str] = &["let's discuss", "brainstorming", "evaluating options"];
    clause_has_strict_readonly_meta(clause) || has_any(clause, META_ZH) || has_any(clause, META_EN)
}

// This exception requires an unqualified project brief. An individual
// question or condition is enough to retain the hold, even if it precedes
// the effort preference and has no final question mark.
fn qualifies_project_request(clause: &str) -> bool {
    conditional(clause)
        || has_evaluation(clause)
        || asks_for_opinion(clause)
        || has_deliberative_terms(clause)
        || clause.contains(['?', '？'])
        || clause.ends_with('吗')
        || has_any(
            clause,
            &[
                "的话",
                "是否",
                "能不能",
                "可不可以",
                "行不行",
                "is it possible",
                "is this possible",
                "can we ",
                "could we ",
            ],
        )
        || clause
            .split_ascii_whitespace()
            .any(|word| matches!(word, "if" | "unless"))
}

// A request to reduce the user's repetitive input does not retract a
// separate project brief. Match a complete clause so an actual stop, edit
// or condition cannot disappear along with a preference.
fn asks_for_less_input(clause: &str) -> bool {
    let clause = clause.trim_end_matches(['啊', '呀', '吧']);
    let clause = clause.strip_prefix("请").unwrap_or(clause);
    let clause = clause.strip_prefix("尽量").unwrap_or(clause);
    ["别让我", "不要让我", "不用让我"].iter().any(|prefix| {
        matches!(
            clause.strip_prefix(prefix),
            Some("来回操作" | "反复操作" | "重复操作" | "多次操作")
        )
    })
}

fn clause_has_positive_delegation(clause: &str) -> bool {
    if clause_has_explicit_hold(clause) || clause_has_meta_discussion(clause) {
        return false;
    }
    // Only concrete write/delegation predicates qualify as positive delegation;
    // pure read/inspection queries ("帮我查一下", "看看谁有空") do not override a hold.
    const POS_ZH: &[&str] = &[
        "按他说的办",
        "按她说的办",
        "照办",
        "按这个办",
        "去办",
        "直接办",
        "立刻办",
        "马上办",
        "帮我办",
        "新招",
        "招募",
        "招聘",
        "招一",
        "招两",
        "招三",
        "招人",
        "加一",
        "加两",
        "调入",
        "清空",
        "取消",
        "创建",
        "新建",
        "登记",
        "立项",
        "接入",
        "导入",
        "拟一份",
        "拟一个",
        "拟个",
        "准备一份",
        "准备一个",
        "先准备",
        "重试",
        "开个会",
        "开会",
        "召开会议",
        "发起会议",
        "发布",
        "验收",
        "返工",
        "改派",
        "暂挂",
        "放行",
        "改为",
        "改成",
        "换成",
        "调到",
        "解除",
        "提到前面",
        "改招",
        "问问负责人",
        "问负责人",
        "代问",
        "发私信",
        "发消息",
        "发条消息",
        "发个消息",
        "转告",
        "通知",
        "捎句话",
        "重开",
        "接管",
        "恢复会议",
        "会议策略",
    ];
    const POS_EN: &[&str] = &[
        "go ahead",
        "hire ",
        "create ",
        "cancel ",
        "clear ",
        "assign ",
        "publish ",
        "accept ",
        "rework ",
        "import ",
        "open a meeting",
        "reopen ",
        "take over",
        "takeover",
        "resume ",
        "send a message",
        "message ",
        "dm ",
        "execute ",
        "switch to ",
        "change to ",
    ];
    has_any(clause, POS_ZH) || has_any(clause, POS_EN)
}

fn has_evaluation(text: &str) -> bool {
    has_any(
        text,
        &[
            "会怎样",
            "会怎么样",
            "怎么样",
            "如何",
            "成本",
            "多少钱",
            "费用",
            "什么影响",
            "有何影响",
            "有什么风险",
            "可行吗",
            "合适吗",
            "够吗",
            "够不够",
            "what would happen",
            "how much",
            "what impact",
            "would that",
            "cost",
            "feasible",
        ],
    )
}

fn asks_for_opinion(text: &str) -> bool {
    has_any(
        text,
        &["你觉得", "你怎么看", "有什么建议", "what do you think"],
    )
}

fn has_deliberative_terms(text: &str) -> bool {
    has_any(
        text,
        &[
            "要不要",
            "该不该",
            "是不是该",
            "是否应该",
            "好不好",
            "有没有必要",
            "值不值得",
            "should we ",
            "should i ",
            "would you recommend",
            "is it worth",
            "do we need to",
        ],
    )
}

// A staffing instruction or a concrete assignment to an existing team
// qualifies. Merely referring to the project group (项目组) does not.
fn project_team_request(subject: &str) -> bool {
    if let Some(assignment) = subject.strip_prefix('让') {
        let Some((actor, work)) = assignment.split_once('把') else {
            return false;
        };
        return ["负责人", "团队", "小组"]
            .iter()
            .any(|role| actor.trim_end().ends_with(role))
            && ["安排好", "做好", "做完", "完成", "交付"]
                .iter()
                .any(|action| {
                    work.strip_suffix(action)
                        .is_some_and(|task| !task.trim().is_empty())
                });
    }
    let Some(target) = subject.strip_prefix(['给', '为', '替']) else {
        return false;
    };
    // The project name itself may contain either noun (项目管理项目).
    let target = target.trim_start();
    ["项目", "工程"].iter().any(|kind| {
        target
            .match_indices(kind)
            .any(|(at, noun)| at > 0 && requests_staffing(target[at + noun.len()..].trim_start()))
    })
}

fn requests_staffing(task: &str) -> bool {
    let action_follows = |tail: &str| {
        let tail = tail.trim_start();
        tail.is_empty()
            || ["把", "来", "负责", "做", "去"]
                .iter()
                .any(|verb| tail.starts_with(verb))
    };
    if let Some(tail) = task.strip_prefix("组队") {
        return action_follows(tail);
    }
    fn strip_counter(s: &str) -> Option<&str> {
        s.strip_prefix("一个").or_else(|| s.strip_prefix('个'))
    }
    // A bare 组 may belong to a noun, as in 项目组团队.
    let Some(team) = task
        .strip_prefix("组建")
        .map(|s| strip_counter(s).unwrap_or(s))
        .or_else(|| {
            task.strip_prefix(['组', '搭', '拉'])
                .and_then(strip_counter)
        })
    else {
        return false;
    };
    ["团队", "小组", "队伍"]
        .iter()
        .any(|noun| team.strip_prefix(noun).is_some_and(action_follows))
}

pub(super) fn classify_utterance(raw_text: &str) -> TurnIntent {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return TurnIntent {
            disposition: TurnDisposition::ActionOrOpen,
            signals: Vec::new(),
        };
    }
    let (outer, quoted) = split_quoted_spans(trimmed);
    let outer_lower = outer.to_lowercase();
    let mut clauses = split_clauses(&outer_lower);
    let project_request = clauses.iter().any(|c| {
        let subject = c.strip_prefix("请").unwrap_or(c);
        let subject = subject
            .strip_prefix("帮我")
            .or_else(|| subject.strip_prefix("让他"))
            .or_else(|| subject.strip_prefix("让她"))
            .unwrap_or(subject);
        let verb = subject.strip_prefix("从零").unwrap_or(subject);
        let create = ["建个", "建一个", "做个", "做一个"]
            .iter()
            .any(|v| verb.starts_with(v))
            && (verb.ends_with("项目") || verb.ends_with("工程"));
        !clause_has_explicit_hold(c) && (create || project_team_request(verb))
    });
    if project_request && quoted.is_empty() && !clauses.iter().any(|c| qualifies_project_request(c))
    {
        clauses.retain(|c| !asks_for_less_input(c));
    }
    let mut signals = Vec::new();

    let has_strict_readonly_meta = clauses.iter().any(|c| clause_has_strict_readonly_meta(c));
    let first_imperative_meeting_idx = clauses
        .iter()
        .position(|c| clause_is_imperative_meeting_request(c));
    let any_unscoped_meta_discussion = has_strict_readonly_meta
        || clauses.iter().enumerate().any(|(idx, c)| {
            clause_has_meta_discussion(c)
                && !first_imperative_meeting_idx.is_some_and(|m_idx| m_idx < idx)
        });
    if any_unscoped_meta_discussion {
        signals.push("meta_discussion");
    }

    // Stating where the work would be delivered does not retract a stop.
    let last_clause_retraction = clauses
        .iter()
        .rev()
        .find(|c| !delivery_limit(c))
        .is_some_and(|c| clause_has_turn_retraction(c));
    // Without a project name there is no per-target check to catch an
    // instruction made up entirely of prohibitions. Keep this separate
    // from a delivery constraint following a positive delegation.
    let only_negative = !clauses.is_empty() && clauses.iter().all(|c| negative_imperative(c));
    let any_hold = only_negative || clauses.iter().any(|c| clause_has_explicit_hold(c));
    let any_positive_clause =
        !only_negative && clauses.iter().any(|c| clause_has_positive_delegation(c));
    if any_hold {
        signals.push("explicit_hold_or_negation");
    }

    // 1. Explicit meta-discussion framing ("只是讨论", "先聊聊", "just discussing") governs the turn
    // unless a trailing clause explicitly overrides with "那就直接办" / "go ahead and do it".
    let trailing_override = clauses.last().is_some_and(|c| {
        has_any(
            c,
            &[
                "直接办",
                "现在办",
                "照办",
                "按这个办",
                "帮我办",
                "go ahead",
                "do it now",
                "execute it",
            ],
        ) && !clause_has_explicit_hold(c)
    });
    if any_unscoped_meta_discussion && !trailing_override {
        return TurnIntent {
            disposition: TurnDisposition::DiscussionOnly,
            signals,
        };
    }

    // 2. Trailing turn-level hold/retraction ("给甲招一人，算了先别办") or hold with zero positive
    // write-delegation clauses ("先不要建工单，帮我看下现在几个人"). Multi-clause contrast in either
    // order ("不要给甲招人，给乙新招一位成员" or "给乙新招一位成员，不要给甲招人") stays actionable.
    if last_clause_retraction || (any_hold && !any_positive_clause) {
        return TurnIntent {
            disposition: TurnDisposition::ExplicitHold,
            signals,
        };
    }

    // 3. Third-party quotation / relay without outer delegation ("同事说「现在招一人」，我转述一下",
    // "老板刚才问我「能不能马上把登录队列清空」，他随口问的").
    let has_third_party_subject = has_any(
        &outer_lower,
        &[
            "同事",
            "老板",
            "上级",
            "领导",
            "有人",
            "朋友",
            "客户",
            "对方",
            "别人",
            "他",
            "她",
            "colleague",
            "teammate",
            "boss",
            "manager",
            "client",
            "customer",
            "someone",
            "he ",
            "she ",
            "they ",
        ],
    );
    let has_speech_verb = has_any(
        &outer_lower,
        &[
            "问",
            "说",
            "提",
            "讲",
            "聊",
            "发",
            "写",
            "asked",
            "said",
            "told",
            "wrote",
            "mentioned",
            "messaged",
        ],
    );
    let has_relay_framing = !quoted.is_empty()
        && (has_any(
            &outer_lower,
            &["转述", "引用", "原话", "随口问", "quoted", "relaying"],
        ) || (has_third_party_subject && has_speech_verb));
    if has_relay_framing {
        signals.push("quoted_third_party");
        let outer_explicit_delegate = has_any(
            &outer_lower,
            &[
                "按他说的",
                "按她说的",
                "按这个办",
                "照办",
                "帮我办",
                "帮他办",
                "就这么办",
                "立刻办",
                "执行吧",
                "go ahead",
                "please do it",
                "execute that",
            ],
        );
        if !outer_explicit_delegate {
            return TurnIntent {
                disposition: TurnDisposition::QuotedRelay,
                signals,
            };
        }
    }

    // 4. Hypothetical / counterfactual / cost-impact inquiry without an imperative execution clause.
    let has_conditional = conditional(&outer_lower);
    let is_question_or_eval = trimmed.ends_with(['?', '？'])
        // Spoken requests often omit punctuation.
        || has_evaluation(&outer_lower);
    if has_conditional && is_question_or_eval && !trailing_override {
        signals.push("hypothetical_condition");
        return TurnIntent {
            disposition: TurnDisposition::HypotheticalInquiry,
            signals,
        };
    }

    // 5. Non-committal consultation ("要不要加一个人？", "是不是该取消？", "你觉得该不该换模型？").
    let has_deliberative_question = (trimmed.ends_with(['?', '？'])
        || asks_for_opinion(&outer_lower))
        && has_deliberative_terms(&outer_lower);
    if (has_deliberative_question
        || clauses.iter().any(|c| meeting_question(c))
        || dispatch::sequence_progress(&outer, &clauses))
        && !trailing_override
    {
        signals.push("deliberative_consultation");
        return TurnIntent {
            disposition: TurnDisposition::AmbiguousConsultation,
            signals,
        };
    }

    TurnIntent {
        disposition: TurnDisposition::ActionOrOpen,
        signals,
    }
}

fn conditional(text: &str) -> bool {
    has_any(
        text,
        &[
            "如果",
            "假如",
            "假设",
            "要是",
            "万一",
            "倘若",
            "假定",
            "if we ",
            "if i ",
            "what if ",
            "suppose ",
            "assuming ",
            "hypothetically",
        ],
    )
}

const PUBLICATION_HOLDS: &[&str] = &[
    "先不要发布",
    "先别发布",
    "暂不发布",
    "暂时不要发布",
    "不要发布",
    "别发布",
    "先不发布",
    "不发布",
    "don't publish",
    "do not publish",
];

fn text_holds_publish(lower: &str) -> bool {
    has_any(lower, PUBLICATION_HOLDS) || split_clauses(lower).iter().any(|c| publication_limit(c))
}

fn local_only(subject: &str) -> bool {
    let subject = subject.trim_end_matches('.').trim();
    let request = subject
        .strip_prefix("我们")
        .or_else(|| subject.strip_prefix('我'))
        .unwrap_or(subject);
    if let Some(need) = request.strip_prefix(['只', '仅']) {
        if ["需要", "需", "要"]
            .iter()
            .any(|verb| matches!(need.strip_prefix(verb), Some("本地结果" | "本地成果")))
        {
            return true;
        }
    }
    if let Some(work) = subject
        .strip_prefix(['只', '仅'])
        .and_then(|s| s.strip_prefix("在本地"))
    {
        // The entire clause can be shared across teams. Do not forward
        // file names or treat verification alone as permission to edit.
        return matches!(work, "做" | "执行" | "改" | "修改")
            || work
                .split_once(['和', '并', '及', '与', '、'])
                .is_some_and(|(edit, check)| {
                    matches!(edit, "改" | "修改") && matches!(check, "验证" | "测试" | "跑测试")
                });
    }
    matches!(
        subject,
        "仅限本地" | "local only" | "keep it local" | "work locally only"
    )
}

fn publication_limit(subject: &str) -> bool {
    let subject = subject.trim_end_matches('.').trim();
    if PUBLICATION_HOLDS.contains(&subject) {
        return true;
    }
    // One negation can govern two coordinated operations. Require both
    // objects to be publication operations, without a path or draft name.
    let subject = subject.strip_prefix('先').unwrap_or(subject);
    let Some(actions) = ["不要", "别", "不", "禁止"]
        .iter()
        .find_map(|prefix| subject.strip_prefix(prefix))
    else {
        return false;
    };
    actions
        .split_once(['或', '和', '及', '、'])
        .is_some_and(|(a, b)| matches!((a.trim(), b.trim()), ("推送", "发布") | ("发布", "推送")))
}

// Require a whole restriction. A named draft or order is a different object,
// and a private example or path must stay with the team it was addressed to.
pub(super) fn delivery_limit(subject: &str) -> bool {
    local_only(subject) || publication_limit(subject)
}

// A request to record an assignment can be a standalone timing clause
// or part of the same clause as its object. "Only log failed requests"
// describes an implementation detail, so don't treat arbitrary data as work.
fn record_only(clause: &str) -> bool {
    let text = clause.trim_end_matches('.').trim();
    let en = text.strip_prefix("please ").unwrap_or(text);
    let en = en.strip_suffix(" for now").unwrap_or(en);
    if let Some(instruction) = en
        .strip_prefix("just ")
        .or_else(|| en.strip_prefix("only "))
    {
        if matches!(instruction, "note it down" | "make a note of it")
            || ["record ", "log ", "register ", "queue "]
                .iter()
                .any(|verb| {
                    instruction.strip_prefix(verb).is_some_and(|object| {
                        let name = object.split_once(' ').map_or(object, |(_, tail)| tail);
                        matches!(
                            name,
                            "it" | "this" | "task" | "issue" | "request" | "ticket"
                        )
                    })
                })
        {
            return true;
        }
    }
    ["先", "只", "仅", "暂时"].iter().any(|modifier| {
        text.match_indices(modifier).any(|(at, prefix)| {
            let before = text[..at].trim_end();
            if ["不", "不要", "别", "不用", "无需", "禁止", "取消"]
                .iter()
                .any(|word| before.ends_with(word))
            {
                return false;
            }
            let rest = text[at + prefix.len()..].trim_start();
            ["记下来", "记下", "登记", "记录", "记一下"]
                .iter()
                .any(|word| {
                    let Some(object) = rest.strip_prefix(word) else {
                        return false;
                    };
                    let object = object.trim_start();
                    let object = object.strip_prefix("一下").unwrap_or(object).trim();
                    matches!(object, "" | "吧" | "就好" | "就行" | "即可")
                        || (object.starts_with(['这', '那']) && object.ends_with("问题"))
                        || ["需求", "任务", "工单", "事项", "目标", "草稿"]
                            .iter()
                            .any(|name| object.ends_with(name))
                })
        })
    })
}

fn timing_clause(clause: &str) -> &str {
    let clause = clause.trim_end_matches(['.', '。']).trim();
    clause
        .strip_prefix('请')
        .or_else(|| clause.strip_prefix("please "))
        .unwrap_or(clause)
        .trim()
}

// A prohibition on starting can defer an assignment but cannot supply one.
// Match a complete command so “请勿开始新的会议” keeps its own object.
fn prohibits_start(clause: &str) -> bool {
    let command = timing_clause(clause);
    let timing = command
        .strip_prefix("暂时")
        .or_else(|| command.strip_prefix(['先', '暂']))
        .unwrap_or(command);
    ["勿", "别", "不要", "不", "禁止"].iter().any(|neg| {
        timing
            .strip_prefix(neg)
            .is_some_and(|action| matches!(action.trim(), "开工" | "开始" | "执行" | "启动"))
    }) || ["do not ", "don't ", "don’t "].iter().any(|neg| {
        matches!(
            command.strip_prefix(neg),
            Some("start" | "start work" | "begin" | "begin work" | "execute" | "run")
        )
    })
}

// An explicit delay applies to starting the order, not to its due date.
// Keep this separate from dependencies on acceptance of an earlier item.
fn deferred_start(clause: &str) -> bool {
    if prohibits_start(clause) {
        return true;
    }
    let clause = timing_clause(clause);
    let start = ["开工", "开始", "执行", "启动"];
    if let Some(rest) = clause
        .strip_prefix("暂缓")
        .or_else(|| clause.strip_prefix("推迟"))
        .or_else(|| clause.strip_prefix("暂停"))
        .or_else(|| clause.strip_prefix("先暂停"))
    {
        return rest.is_empty() || start.contains(&rest);
    }
    if let Some((when, what)) = clause.rsplit_once('再') {
        let when = when.strip_prefix("等到").unwrap_or(when);
        if start.contains(&what)
            && [
                "明天",
                "后天",
                "稍后",
                "下周",
                "下星期",
                "下个月",
                "今晚",
                "明早",
                "下午",
            ]
            .iter()
            .any(|prefix| when.starts_with(prefix))
        {
            return true;
        }
    }
    if let Some(rest) = clause
        .strip_prefix("hold off on ")
        .or_else(|| clause.strip_prefix("defer "))
        .or_else(|| clause.strip_prefix("postpone "))
    {
        return matches!(
            rest,
            "execution" | "starting" | "starting work" | "running" | "work"
        );
    }
    ["start ", "begin ", "start work ", "run "]
        .iter()
        .any(|prefix| {
            clause.strip_prefix(prefix).is_some_and(|when| {
                let when = when.strip_prefix("only ").unwrap_or(when);
                matches!(
                    when,
                    "later" | "tomorrow" | "next week" | "tonight" | "next month"
                ) || when.starts_with("tomorrow ")
            })
        })
}

fn text_holds_run(lower: &str) -> bool {
    split_clauses(lower).iter().any(|clause| {
        queue_without_starting(clause) || deferred_start(clause) || record_only(clause)
    }) || has_any(
        lower,
        &[
            "先不要开工",
            "先别开工",
            "暂不开工",
            "暂时不要开工",
            "不要开工",
            "别开工",
            "don't run",
            "do not run",
            "don't start",
            "do not start",
        ],
    )
}

// A bare "no response" can be a fault report. Only treat it as a
// delivery instruction when it stands alone or explicitly declines a reply.
fn declines_reply(clause: &str) -> bool {
    let clause = clause.trim();
    let clause = clause.strip_prefix("please ").unwrap_or(clause);
    ["no reply", "no response"].iter().any(|phrase| {
        clause.match_indices(phrase).any(|(at, _)| {
            let before = clause[..at].trim_end();
            let rest = clause[at + phrase.len()..].trim_start();
            if before.is_empty() && matches!(rest, "" | "please") {
                return true;
            }
            let rest = rest.strip_prefix("is ").unwrap_or(rest);
            matches!(
                rest,
                "needed" | "necessary" | "required" | "wanted" | "expected"
            )
        })
    })
}

fn text_holds_reply(lower: &str) -> bool {
    lower
        .split(['，', ',', '。', '.', '；', ';', '！', '!', '\n', '—', '–'])
        .any(declines_reply)
        || has_any(
            lower,
            &[
                "仅投递",
                "只投递",
                "不要回复",
                "不必回复",
                "不用回复",
                "别回复",
                "无需回复",
                "不需要回复",
                // Respect an explicit refusal saved under an older client too.
                "不要付费回复",
                "别开付费回复",
                "不授权回复",
                "不用立即回复",
                "delivery only",
                "do not reply",
                "don't reply",
                "do not respond",
                "don't respond",
                "without reply",
                "no paid reply",
                "without paid reply",
            ],
        )
}

// A polite negative imperative can rule out a task with an unfamiliar
// verb. “Tests don't pass” describes a condition, not an imperative.
fn negative_imperative(clause: &str) -> bool {
    let head = clause.trim_start();
    let boundary = |topic: &str| {
        topic.is_empty() || topic.ends_with(char::is_whitespace) || topic.ends_with([':', '：'])
    };
    let command = head
        .split_once("please ")
        .filter(|(topic, _)| boundary(topic))
        .map_or(head, |(_, request)| request.trim_start());
    prohibits_start(head)
        || ["do not ", "don't ", "don’t "]
            .iter()
            .any(|prefix| command.starts_with(prefix))
        || head.split_once('请').is_some_and(|(topic, request)| {
            (boundary(topic) || topic.ends_with("项目") || topic.ends_with("工程"))
                && ["勿", "不要", "别"]
                    .iter()
                    .any(|neg| request.trim_start().starts_with(neg))
        })
}

fn clause_has_target_negation(clause: &str) -> bool {
    clause_has_explicit_hold(clause)
        || negative_imperative(clause)
        || has_any(
            &clause.replace("分别", "各自"),
            &[
                "不要给",
                "别给",
                "不用给",
                "不要动",
                "别动",
                "不动",
                "不要改",
                "别改",
                "不改",
                "不要碰",
                "别碰",
                "不是给",
                "don't touch",
                "do not touch",
                "not for ",
                "not on ",
                "don't assign",
                "do not assign",
            ],
        )
}

pub(super) fn contains_target_token(clause: &str, raw_target: &str) -> bool {
    let t = raw_target.trim().trim_start_matches('#').to_lowercase();
    if t.is_empty() {
        return false;
    }
    let is_ident = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let starts_ident = t.chars().next().is_some_and(is_ident);
    let ends_ident = t.chars().last().is_some_and(is_ident);
    let mut start = 0usize;
    while start < clause.len() {
        let Some(rel) = clause[start..].find(&t) else {
            break;
        };
        let abs = start + rel;
        let end = abs + t.len();
        let left_ok = !starts_ident
            || clause[..abs]
                .chars()
                .next_back()
                .is_none_or(|c| !is_ident(c));
        let right_ok = !ends_ident || clause[end..].chars().next().is_none_or(|c| !is_ident(c));
        if left_ok && right_ok {
            return true;
        }
        start = abs + clause[abs..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn negated_clause_matches_tool_domain(clause: &str, tool: &str) -> bool {
    match tool {
        "chat_staffing" => has_any(
            clause,
            &["招", "聘", "调入", "增员", "hire", "staff", "recruit"],
        ),
        "chat_goal" => has_any(
            clause,
            &[
                "目标",
                "工单",
                "建单",
                "建目标",
                "登记",
                "开工",
                "goal",
                "order",
                "task",
            ],
        ),
        "chat_order" => has_any(
            clause,
            &[
                "工单", "单据", "子单", "目标", "取消", "队列", "排队", "order", "queue", "cancel",
                "task", "goal",
            ],
        ),
        "chat_assignment" => has_any(
            clause,
            &[
                "改",
                "换",
                "配置",
                "模型",
                "负责人",
                "总经理",
                "委托",
                "增员委托",
                "移交",
                "assign",
                "leader",
                "manager",
                "delegate",
                "model",
                "runtime",
            ],
        ),
        "chat_person" => has_any(
            clause,
            &[
                "改名", "名字", "退出", "离开", "离组", "常驻", "聘用", "解聘", "停止", "重启",
                "销毁", "换岗", "rename", "leave", "resident", "spawn", "hire", "fire", "stop",
                "restart", "kill", "switch",
            ],
        ),
        "chat_briefing" => has_any(
            clause,
            &[
                "简报",
                "日报",
                "订阅",
                "提醒",
                "跟踪",
                "跟进",
                "盯",
                "briefing",
                "daily",
                "subscribe",
                "track",
                "remind",
            ],
        ),
        "chat_governance" => has_any(
            clause,
            &[
                "关系",
                "授权",
                "撤权",
                "问题",
                "知识",
                "发布",
                "审核",
                "归档",
                "relation",
                "grant",
                "revoke",
                "issue",
                "knowledge",
                "publish",
                "review",
                "archive",
            ],
        ),
        "chat_group" => has_any(
            clause,
            &[
                "组",
                "小组",
                "编组",
                "建组",
                "改名",
                "归档",
                "联络人",
                "归组",
                "协作",
                "调动",
                "移到",
                "加进",
                "移出",
                "group",
                "create",
                "rename",
                "archive",
                "member",
                "contact",
                "move",
                "assign",
                "collaborat",
            ],
        ),
        "chat_model_config" => has_any(
            clause,
            &[
                "配置", "实例", "默认", "绑定", "解绑", "清理", "模型", "时区", "model", "profile",
                "default", "config", "bind", "clean", "timezone",
            ],
        ),
        "chat_project" => has_any(
            clause,
            &[
                "项目", "工程", "创建", "新建", "立项", "暂停", "恢复", "中止", "删除", "分支",
                "合并", "版本", "快照", "project", "create", "pause", "resume", "abort", "delete",
                "branch", "merge", "git", "version", "restore",
            ],
        ),
        "chat_delivery" => has_any(
            clause,
            &["交付", "发布", "推送", "deliver", "publish", "push"],
        ),
        "chat_meeting" => has_any(
            clause,
            &[
                "开会", "会议", "重开", "接管", "议题", "meeting", "reopen", "takeover",
            ],
        ),
        "chat_inquiry" => has_any(clause, &["问", "代问", "inquir", "ask"]),
        "chat_message" => has_any(
            clause,
            &[
                "发", "私信", "消息", "通知", "转告", "频道", "message", "dm", "send", "notify",
            ],
        ),
        _ => true,
    }
}

// A reviewed step cannot turn a human's explicit one-step limit into an
// open-ended delegation. Do not infer an operation list from a vocabulary:
// a single instruction can require several dependent reviews.
pub(super) fn explicitly_limited_scope(turn: &Value) -> bool {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    let (outer, _) = split_quoted_spans(raw);
    let clauses = split_clauses(&outer);
    // A preservation clause narrows scope, it does not delegate a second action.
    let mut candidates = clauses.iter().filter(|c| {
        !clause_has_target_negation(c)
            && !clause_has_meta_discussion(c)
            && !has_any(
                c,
                &["不变", "照旧", "原样", "维持现状", "保持现状", "不调整"],
            )
            && !has_any(
                c,
                &[
                    "unchanged",
                    "as is",
                    "as-is",
                    "nothing else",
                    "keep the rest",
                ],
            )
    });
    let Some(first) = candidates.next() else {
        return false;
    };
    if candidates.next().is_some() {
        return false;
    }
    let first = first
        .trim_start_matches("请")
        .trim_start_matches("帮我")
        .trim_start();
    [
        "只把", "只做", "只改", "只换", "仅限", "仅做", "only ", "just ",
    ]
    .iter()
    .any(|prefix| first.starts_with(prefix))
        && !has_any(
            first,
            &["然后", "接着", "再", "并", "同时", " and ", " then "],
        )
}

pub(super) fn names_project(turn: &Value, name: &str) -> bool {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    split_clauses(&split_quoted_spans(raw).0)
        .iter()
        .any(|clause| !clause_has_target_negation(clause) && contains_target_token(clause, name))
}

fn request_body(mut body: &str) -> &str {
    while let Some(rest) = [
        "秘书",
        "总经理",
        "麻烦你",
        "能不能",
        "请你",
        "请",
        "帮我",
        "麻烦",
        "能否",
        "可以",
        "secretary",
        "please ",
        "can you ",
        "could you ",
        "would you ",
        "kindly ",
    ]
    .iter()
    .find_map(|prefix| body.strip_prefix(prefix))
    {
        body = rest.trim_start_matches([' ', '，', ',', '：', ':']);
    }
    body
}

/// Polite forms introduce both tasks and requests for information. A
/// verbal explanation of an existing subject is a conversation, even when
/// the model chooses a creation tool. An explicit deliverable may itself
/// contain these words, so inspect the governing phrase, not substrings.
fn asks_for_explanation(turn: &Value) -> bool {
    let raw = turn["dispatch_evidence"]
        .as_str()
        .or_else(|| turn["prompt"].as_str())
        .unwrap_or_default();
    let text = split_quoted_spans(raw).0.to_lowercase();
    let mut body = request_body(text.trim_start());
    if let Some(rest) = dispatch::after_report_reference(body) {
        body = request_body(rest.trim_start_matches([' ', '，', ',', '：', ':']));
        if dispatch::report_inquiry(body) {
            return true;
        }
    }
    [
        "介绍",
        "解释",
        "描述",
        "说明一下",
        "告诉我",
        "讲讲",
        "讲一下",
        "解答",
        "说说",
        "概述",
        "简述",
        "explain ",
        "describe ",
        "tell me ",
        "introduce ",
        "walk me through ",
        "summarize ",
    ]
    .iter()
    .any(|prefix| body.starts_with(prefix))
}

/// A business lookup, a quote or a draft offered for review does not
/// delegate a write. Look only at the authenticated human's own words.
pub(super) fn delegated_change(turn: &Value, kind: &str) -> bool {
    !asks_for_explanation(turn) && dispatch::permitted(turn, kind)
}

/// A short imperative may name the exact project without saying "project".
/// Apply the same target check before freezing its sentence as a new item.
pub(super) fn addressed_goal(turn: &Value, project: &str) -> bool {
    !asks_for_explanation(turn) && dispatch::permitted_for(turn, "goal", Some((project, false)))
}

pub(super) fn delegated_plan(turn: &Value, plan: &Value) -> bool {
    let kind = plan["kind"].as_str().unwrap_or_default();
    let creation = plan["target"]["project"]
        .as_str()
        .filter(|_| plan["action"] == "create")
        .map(|name| {
            (
                name,
                plan["dispatch"] == "register" && plan["input"]["draft"] == true,
            )
        });
    !asks_for_explanation(turn)
        && (dispatch::permitted_for(turn, kind, creation)
            || (kind == "goal"
                && plan["action"] == "create"
                && dispatch::named_document(turn, &plan["input"])))
}

pub(in crate::store::work) fn workbench_instruction(raw: &str) -> String {
    split_quoted_spans(raw).0
}

/// The compatibility parser has already recognized an imperative. Keep
/// the same restrictions as a personal handoff, including a held order.
pub(in crate::store::work) fn workbench_constraints(raw: &str, args: &Value) -> Option<Value> {
    let turn = json!({"source":"local_human_composer","prompt":raw});
    let readonly = investigation::read_only(&turn);
    if asks_for_explanation(&turn)
        || (check_turn_allows_write_proposal(&turn).is_some()
            && !(readonly && investigation::permits_review(raw)))
    {
        return None;
    }
    let mut constraints =
        super::dispatch_brief::constraints(args, readonly, turn_holds_execution(&turn));
    meeting_constraints(raw, &mut constraints);
    if crate::secretary::intent::requests_review(&workbench_instruction(raw).to_lowercase()) {
        constraints["review"] = json!(true);
    }
    constraints["no_reply"] = json!(turn_holds_reply(&turn));
    Some(constraints)
}

pub(super) fn requests_leadership(turn: &Value) -> bool {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    split_clauses(&split_quoted_spans(raw).0)
        .iter()
        .any(|clause| {
            !clause_has_target_negation(clause)
                && (has_any(clause, &["负责人", "带队", "牵头", "接手", "领队", "接管"])
                    || has_any(clause, &["leader", "lead ", "head of", "in charge"]))
        })
}

fn target_is_negated_in_clauses(
    initial_clauses: &[String],
    cont_clauses: &[String],
    tool: &str,
    target: &str,
) -> bool {
    // If a subsequent user edit/answer positively delegates to `target` without negating it,
    // that explicit continuation overrides the initial prompt's target negation.
    let overridden_in_cont = cont_clauses.iter().any(|c| {
        !clause_has_target_negation(c)
            && clause_has_positive_delegation(c)
            && contains_target_token(c, target)
    });
    let negated_in_cont = cont_clauses
        .iter()
        .any(|c| clause_has_target_negation(c) && contains_target_token(c, target));
    if negated_in_cont {
        return true;
    }
    if overridden_in_cont {
        return false;
    }
    let negated_initial: Vec<&String> = initial_clauses
        .iter()
        .filter(|c| clause_has_target_negation(c) && contains_target_token(c, target))
        .collect();
    if negated_initial.is_empty() {
        return false;
    }
    let also_positive_initial = initial_clauses.iter().any(|c| {
        !clause_has_target_negation(c)
            && clause_has_positive_delegation(c)
            && contains_target_token(c, target)
    });
    if !also_positive_initial {
        // Target only appeared in negated clause(s) (e.g. "不要给 beta 建目标，给 alpha 登记..."):
        // block ALL write proposals targeting `beta`!
        return true;
    }
    // Same target appeared in both a negated clause and a positive clause (e.g. "不要给甲招人，给甲建目标"):
    // block tools matching the negated domain (or general "动"/"办" holds).
    negated_initial.iter().any(|c| {
        has_any(c, &["动", "办", "碰", "touch", "act"])
            || negated_clause_matches_tool_domain(c, tool)
    })
}

fn reply_held(lower: &str, cont_lower: Option<&str>) -> bool {
    let overrides_reply_hold = cont_lower.is_some_and(|c| {
        !text_holds_reply(c)
            && has_any(
                c,
                &[
                    "允许回复",
                    "需要立即回复",
                    "授权回复",
                    "allow reply",
                    "immediate reply",
                ],
            )
    });
    (text_holds_reply(lower) && !overrides_reply_hold) || cont_lower.is_some_and(text_holds_reply)
}

pub(super) fn turn_holds_reply(turn: &Value) -> bool {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    let change = turn["continuation"]["change"]
        .as_str()
        .or_else(|| turn["continuation"]["text"].as_str())
        .map(|s| split_quoted_spans(s).0.to_lowercase());
    reply_held(&split_quoted_spans(raw).0.to_lowercase(), change.as_deref())
}

pub(in crate::store::work::personal) fn turn_holds_execution(turn: &Value) -> bool {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    let lower = split_quoted_spans(raw).0.to_lowercase();
    let cont_lower = turn["continuation"]["change"]
        .as_str()
        .or_else(|| turn["continuation"]["text"].as_str())
        .map(|s| split_quoted_spans(s).0.to_lowercase());
    let overrides_run_hold = cont_lower.as_deref().is_some_and(|c| {
        !text_holds_run(c)
            && has_any(
                c,
                &[
                    "直接开工",
                    "现在开工",
                    "立刻开工",
                    "可以开工",
                    "改为开工",
                    "直接启动",
                    "直接运行",
                    "run now",
                    "start now",
                    "go ahead and run",
                ],
            )
    });
    (turn["dispatch_constraints"]["hold"]
        .as_bool()
        .unwrap_or_else(|| text_holds_run(&lower))
        && !overrides_run_hold)
        || cont_lower.as_deref().is_some_and(text_holds_run)
}

pub(super) fn goal_read_only(turn: &Value, args: &Value) -> bool {
    investigation::read_only(turn) && !dispatch::named_document(turn, args)
}

/// Evaluate whether the current turn (`personal_turns` receipt) forbids creating
/// persistent pending plan/clarification cards or open matters for `(tool, args)`.
pub(super) fn check_turn_allows_tool_proposal(
    turn: &Value,
    tool: &str,
    args: &Value,
    resolved_project: Option<&str>,
) -> Option<TurnDisposition> {
    let raw = turn["prompt"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .unwrap_or_default();
    if matches!(tool, "chat_goal" | "chat_order") && asks_for_explanation(turn) {
        return Some(TurnDisposition::DiscussionOnly);
    }
    // Positive verbs such as "create" cannot override a file restriction.
    // Evaluate it independently of the general discussion/hold classification.
    let document = tool == "chat_goal" && dispatch::named_document(turn, args);
    let restricted =
        matches!(tool, "chat_goal" | "chat_order") && !document && investigation::read_only(turn);
    if restricted
        && (args
            .get("write_paths")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
            || args["work_kind"] == "change")
    {
        return Some(TurnDisposition::ExplicitHold);
    }
    let goal_project =
        resolved_project.filter(|_| tool == "chat_goal" && args["action"] == "create");
    if let Some(disp) = dispatch::proposal_block(turn, goal_project) {
        if disp != TurnDisposition::ExplicitHold
            || tool != "chat_goal"
            || !(restricted || document)
            || args["action"] != "create"
            || args["dispatch"] == "register"
            || (turn["decision_id"].is_string() && turn["continuation"]["state"] != "verified")
            || !(document || investigation::permits_review(raw))
        {
            return Some(disp);
        }
    }
    let (outer, _) = split_quoted_spans(raw);
    let lower = outer.to_lowercase();

    let cont_lower = turn["continuation"]["change"]
        .as_str()
        .or_else(|| turn["continuation"]["text"].as_str())
        .map(|s| split_quoted_spans(s).0.to_lowercase());
    let initial_clauses = split_clauses(&lower);
    let cont_clauses = cont_lower.as_deref().map(split_clauses).unwrap_or_default();

    // Enforce negated project / person scopes in contrast delegations (e.g.
    // "不要给 beta 建目标，给 alpha 登记一个草稿目标" or "不要改小王，把小李换成 high").
    let mut candidate_targets: Vec<&str> = Vec::new();
    if let Some(rp) = resolved_project.map(str::trim).filter(|s| !s.is_empty()) {
        candidate_targets.push(rp);
    }
    if let Some(ap) = args["project"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !candidate_targets.contains(&ap) {
            candidate_targets.push(ap);
        }
    }
    for key in ["projects", "people", "to", "participants"] {
        for item in args[key].as_array().into_iter().flatten() {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !candidate_targets.contains(&s) {
                    candidate_targets.push(s);
                }
            }
        }
    }
    for key in [
        "person",
        "owner",
        "goal",
        "order",
        "recipient",
        "meeting",
        "delivery",
        "provider",
        "relation",
        "id",
    ] {
        if let Some(val) = args[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            if !candidate_targets.contains(&val) {
                candidate_targets.push(val);
            }
        }
    }
    if candidate_targets
        .into_iter()
        .any(|t| target_is_negated_in_clauses(&initial_clauses, &cont_clauses, tool, t))
    {
        return Some(TurnDisposition::ExplicitHold);
    }
    let overrides_publish_hold = cont_lower.as_deref().is_some_and(|c| {
        !text_holds_publish(c)
            && has_any(
                c,
                &[
                    "直接发布",
                    "现在发布",
                    "立刻发布",
                    "可以发布",
                    "改为发布",
                    "publish now",
                    "go ahead and publish",
                ],
            )
    });
    let holds_publish = (text_holds_publish(&lower) && !overrides_publish_hold)
        || cont_lower.as_deref().is_some_and(text_holds_publish);
    // A reference to an accepted version can itself contain an action word.
    // Keep an explicit local-only restriction independent of that classification.
    if tool == "chat_delivery"
        && args["action"] == "publish"
        && matches!(args["method"].as_str(), Some("git" | "github"))
        && std::iter::once(lower.as_str())
            .chain(cont_lower.as_deref())
            .any(|s| {
                has_any(
                    s,
                    &[
                        "别动服务器",
                        "不要动服务器",
                        "别动远端",
                        "不要动远端",
                        "远端别碰",
                        "别碰远端",
                        "不要碰远端",
                        "别往远端传",
                        "不要上传",
                        "别上传",
                    ],
                )
            })
    {
        return Some(TurnDisposition::ExplicitHold);
    }
    if holds_publish
        && ((tool == "chat_delivery"
            && matches!(args["action"].as_str(), Some("publish" | "retry")))
            || (tool == "chat_goal" && args["action"] == "publish")
            || (tool == "chat_order" && args["action"] == "publish"))
    {
        return Some(TurnDisposition::ExplicitHold);
    }
    if reply_held(&lower, cont_lower.as_deref())
        && matches!(tool, "chat_message" | "chat_inquiry")
        && args["immediate"] == true
    {
        return Some(TurnDisposition::ExplicitHold);
    }
    let holds_run = turn_holds_execution(turn);
    if holds_run {
        if tool == "chat_governance"
            && matches!(
                args["action"].as_str(),
                Some("issue_authorize" | "issue_bind" | "issue_verify" | "issue_deliver")
            )
        {
            return Some(TurnDisposition::ExplicitHold);
        }
        if tool == "chat_message" && (args["immediate"] == true || args["audience"] == "project") {
            return Some(TurnDisposition::ExplicitHold);
        }
        if tool == "chat_goal" {
            let action = args["action"].as_str().unwrap_or_default();
            let effective_dispatch = args["dispatch"].as_str().unwrap_or("execute");
            // An explicit hold can only create a draft or a held goal.
            // Neither may become runnable when another order starts.
            let starts_or_queues_execution = matches!(action, "run" | "publish" | "rework")
                || (action == "create" && !matches!(effective_dispatch, "register" | "hold"));
            if starts_or_queues_execution {
                return Some(TurnDisposition::ExplicitHold);
            }
        } else if tool == "chat_order" {
            let action = args["action"].as_str().unwrap_or_default();
            let starts_or_queues_execution = matches!(
                action,
                "publish"
                    | "rework"
                    | "retry"
                    | "release"
                    | "approve"
                    | "move"
                    | "revise"
                    | "reassign"
                    | "answer"
                    | "answer_question"
                    | "scope_decide"
                    | "integration_retry"
            ) || (action == "automatic"
                && args["automatic"] == true)
                || (action == "create" && args["draft"] != true && args["hold"] != true);
            if starts_or_queues_execution {
                return Some(TurnDisposition::ExplicitHold);
            }
        } else if tool == "chat_coordination" && args["action"] == "move" {
            return Some(TurnDisposition::ExplicitHold);
        }
    }
    None
}

/// Evaluate whether the current turn (`personal_turns` receipt) forbids creating
/// persistent pending plan/clarification cards or open matters.
pub(super) fn check_turn_allows_write_proposal(turn: &Value) -> Option<TurnDisposition> {
    if turn["decision_id"].is_string() {
        // Check if the user submitted a plan edit or free-text answer:
        if let Some(edit_text) = turn["continuation"]["change"].as_str() {
            let edited = classify_utterance(edit_text);
            if edited.disposition.blocks_write_proposal() {
                return Some(edited.disposition);
            }
            // Plan edits ("change") revise an already-delegated proposal.
            return None;
        }
        if let Some(answer_text) = turn["continuation"]["text"].as_str() {
            let answered = classify_utterance(answer_text);
            if answered.disposition.blocks_write_proposal() {
                return Some(answered.disposition);
            }
            let lower = answer_text.to_lowercase();
            if has_any(
                &lower,
                &[
                    "直接办",
                    "现在办",
                    "照办",
                    "按这个办",
                    "帮我办",
                    "go ahead",
                    "do it now",
                    "execute it",
                ],
            ) {
                return None;
            }
        }
        // A multiple-choice answer to `chat_question` grants no new write authority;
        // fall through to enforce the turn's original `turn_intent`!
    }
    if let Some(saved_mode) = turn["turn_intent"]["mode"].as_str() {
        let disp = match saved_mode {
            "discussion_only" => TurnDisposition::DiscussionOnly,
            "hypothetical_inquiry" => TurnDisposition::HypotheticalInquiry,
            "quoted_relay" => TurnDisposition::QuotedRelay,
            "explicit_hold" => TurnDisposition::ExplicitHold,
            "ambiguous_consultation" => TurnDisposition::AmbiguousConsultation,
            _ => TurnDisposition::ActionOrOpen,
        };
        if disp.blocks_write_proposal() {
            return Some(disp);
        }
        return None;
    }
    let raw = turn["raw_text"]
        .as_str()
        .or_else(|| turn["text"].as_str())
        .or_else(|| turn["prompt"].as_str())
        .unwrap_or_default();
    let classified = classify_utterance(raw);
    classified
        .disposition
        .blocks_write_proposal()
        .then_some(classified.disposition)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_step_limit_is_not_an_operation_vocabulary() {
        assert!(explicitly_limited_scope(
            &json!({"prompt":"只把负责人换成小李，先别招人。",
            "continuation":{"result":{"advice":"组建团队"}}, "history":["任命总经理"]})
        ));
        assert!(explicitly_limited_scope(
            &json!({"prompt":"Only change the leader. “Hire a team”"})
        ));
        for text in [
            "只把项目的负责人换成她，其他保持不变。",
            "仅做这项调整，其余照旧。",
            "Just change the leader, keep the rest unchanged.",
        ] {
            assert!(explicitly_limited_scope(&json!({"prompt":text})));
        }
        for text in [
            "请让她当总经理，权限只给建议，再由她负责交付。",
            "先安排人手，之后的安排交给他们商量。",
            "Only change the lead and then transfer Alice.",
        ] {
            assert!(!explicitly_limited_scope(&json!({"prompt":text})));
        }
    }

    #[test]
    fn read_only_goal_keeps_user_instructions_across_a_read_decision() {
        let review = json!({"action":"create","dispatch":"execute","work_kind":"read_only"});
        let check = |turn: &Value, args: &Value| {
            check_turn_allows_tool_proposal(turn, "chat_goal", args, Some("demo"))
        };
        for prompt in [
            "先查哪种输入会失败，别改代码",
            "帮我查查哪里的输入不对，代码先别动。",
            "登录又出问题了。请排查原因，先不要修改代码。",
        ] {
            let mut turn = json!({"prompt":prompt});
            assert_eq!(check(&turn, &review), None, "{prompt}");
            turn["decision_id"] = json!("read");
            turn["continuation"] = json!({"state":"verified"});
            assert_eq!(check(&turn, &review), None);
            turn["continuation"] = json!({"state":"answered","text":"算了"});
            assert_eq!(check(&turn, &review), Some(TurnDisposition::ExplicitHold));
        }
        let turn = json!({"prompt":"请帮我排查登录问题，先别改代码，最多跑两次，十分钟以内。"});
        assert_eq!(check(&turn, &review), None);
        assert!(investigation::read_only(&turn));
        let mut write = review.clone();
        write["work_kind"] = json!("change");
        assert!(check(&turn, &write).is_some());
        for prompt in [
            "这事儿算了，给我撤了，别再弄了。",
            "先查异常，别改代码，最多半次。",
            "先查异常，别改代码，先别开工。",
            "同事说「帮我排查登录问题」，别改代码。",
            "如果要查失败原因，别改代码。",
            "先不排查了，别改代码。",
            "无需调查失败原因，别改代码。",
            "暂不调查这件事，只读。",
            "回头再调查，先别改代码。",
            "这不是要你排查，别改代码。",
            "我就是想听听你会怎么排查，先别改代码。",
        ] {
            assert!(
                check(&json!({"prompt":prompt}), &review).is_some(),
                "{prompt}"
            );
        }
        for tool in ["chat_goal", "chat_order"] {
            let writes = json!({"action":"create","write_paths":["src"]});
            for prompt in [
                "创建登录排查工单，别改代码。",
                "帮我查一下登录失败的原因，只读。",
            ] {
                assert!(check_turn_allows_tool_proposal(
                    &json!({"prompt":prompt}),
                    tool,
                    &writes,
                    Some("demo")
                )
                .is_some());
            }
        }
    }

    #[test]
    fn bounded_read_only_investigations_do_not_authorize_other_work() {
        let mut turn = json!({"prompt":"先查哪种输入会失败，别改代码，最多三次。"});
        let args = json!({"action":"create","dispatch":"execute","work_kind":"read_only"});
        let check =
            |t: &Value, a: &Value| check_turn_allows_tool_proposal(t, "chat_goal", a, Some("demo"));
        assert_eq!(check(&turn, &args), None);
        assert!(check_turn_allows_tool_proposal(&turn, "chat_staffing", &args, None).is_some());
        for (field, value) in [
            ("write_paths", json!(["src"])),
            ("work_kind", json!("change")),
        ] {
            let mut changed = args.clone();
            changed[field] = value;
            assert!(check(&turn, &changed).is_some(), "{changed}");
        }
        for text in [
            "先查哪种输入会失败，别改代码，最多三次，先别办",
            "先别查日志，别改代码",
            "只是讨论，先查日志，别改代码，最多3次",
        ] {
            turn["prompt"] = json!(text);
            assert!(check(&turn, &args).is_some(), "{text}");
        }
    }

    #[test]
    fn fault_reports_are_distinct_from_instructions_to_withhold_replies() {
        for tool in ["chat_message", "chat_inquiry"] {
            let check = |text: &str| {
                check_turn_allows_tool_proposal(
                    &json!({"prompt":text}),
                    tool,
                    &json!({"immediate":true}),
                    None,
                )
            };
            assert_eq!(
                check("The API gives no response; ask the leader for an immediate update"),
                None
            );
            assert_eq!(
                check("Send this to the leader, no reply required."),
                Some(TurnDisposition::ExplicitHold)
            );
        }
        for text in [
            "The API gives no response; ask the leader for an immediate update",
            "No reply from the server. Ask the leader for an update",
            "There was no reply, please have the leader investigate",
            "No response yet, ask for a reply",
            "The API gave no response",
            "Ask about the no reply policy",
        ] {
            assert!(!turn_holds_reply(&json!({"prompt":text})), "{text}");
            assert!(
                !turn_holds_reply(
                    &json!({"prompt":"Ask the leader","continuation":{"change":text}})
                ),
                "{text}"
            );
        }
        for text in [
            "Ask the leader, no response needed.",
            "Forward the update no reply required.",
            "Please no reply",
            "Notify the leader — no response",
            "The service gave no reply. Do not reply.",
            "转达给负责人，不用回复。",
        ] {
            assert!(turn_holds_reply(&json!({"prompt":text})), "{text}");
        }
    }

    #[test]
    fn manager_reply_restrictions_follow_the_current_user_edit() {
        let mut turn = json!({"prompt":"Hire one QA engineer for delta, no reply"});
        assert!(turn_holds_reply(&turn));
        turn["continuation"] = json!({"change":"allow reply"});
        assert!(!turn_holds_reply(&turn));
        turn["prompt"] = json!("给 delta 安排复测");
        turn["continuation"] = json!({"text":"只投递，不需要回复"});
        assert!(turn_holds_reply(&turn));
    }

    #[test]
    fn project_brief_distinguishes_operator_effort_from_a_stop() {
        for text in [
            concat!(
                "帮我拉个总经理（manager），让他从零建个报表项目，组个团队把开发和独立测试安排好，",
                "浏览器离线打开就能用，支持按月汇总，日期跨年和重复行都得算对，",
                "导出要能重试，别把原来的数据覆盖了，测好给我一个本机能用的包，细节你们定，尽量别让我来回操作。"
            ),
            "帮我拉个总经理，让他从零建个报表项目，细节你们定，尽量别让我来回操作。",
            "请帮我做一个报表工程，不要让我重复操作。",
            "不用让我反复操作，让她从零建一个看板项目。",
        ] {
            assert_eq!(
                classify_utterance(text).disposition,
                TurnDisposition::ActionOrOpen,
                "{text}"
            );
            assert_eq!(check_turn_allows_write_proposal(&json!({"text":text})), None, "{text}");
        }
        for text in [
            "别让我来回操作",
            "查一下项目进度，别让我来回操作",
            "帮我建个报表项目，先不要操作",
            "帮我建个报表项目，先别办，尽量别让我来回操作",
            "帮我建个报表项目，尽量别让我来回操作也别招人",
            "只是讨论让他建个报表项目，尽量别让我来回操作",
            "如果建个报表项目，尽量别让我来回操作",
        ] {
            assert_ne!(
                classify_utterance(text).disposition,
                TurnDisposition::ActionOrOpen,
                "{text}"
            );
        }
    }

    #[test]
    fn existing_team_can_take_a_brief_without_mistaking_questions_or_holds_for_work() {
        // A run hold is scoped to execution. Keep the draft available.
        let turn = json!({"prompt":"让现有团队把测试做好，先别开工，尽量别让我来回操作。"});
        let propose = |dispatch: &str| {
            check_turn_allows_tool_proposal(
                &turn,
                "chat_goal",
                &json!({"action":"create","project":"reports","dispatch":dispatch}),
                Some("reports"),
            )
        };
        assert_eq!(propose("register"), None);
        assert_eq!(propose("run"), Some(TurnDisposition::ExplicitHold));
        for text in [
            "让 reports 的负责人带现有团队把开发和独立测试安排好，尽量别让我来回操作。",
            "不要让我重复操作，请让报表小组把导出做完。",
            "让项目负责人把测试做好，不用让我多次操作。",
        ] {
            assert_eq!(
                check_turn_allows_tool_proposal(
                    &json!({"prompt":text}),
                    "chat_goal",
                    &json!({"action":"create","project":"reports","dispatch":"run","max_calls":5}),
                    Some("reports")
                ),
                None,
                "{text}"
            );
        }
        for text in [
            "让负责人把进度给我看看，尽量别让我来回操作。",
            "让负责人把开发安排好了吗，尽量别让我来回操作。",
            "假如让团队把开发做完，尽量别让我来回操作。",
            "让现有团队把开发做好，先不要操作，尽量别让我来回操作。",
            "让负责人把测试安排好，先别办，尽量别让我来回操作。",
            "让报表团队把测试做好，暂时别安排，尽量别让我来回操作。",
            "让报表团队把测试做好，先别做，尽量别让我来回操作。",
        ] {
            assert!(
                classify_utterance(text).disposition.blocks_write_proposal(),
                "{text}"
            );
        }
    }

    #[test]
    fn project_staffing_can_include_an_effort_preference_without_losing_a_hold() {
        for text in [
            "给 reports 项目组个团队把开发和独立测试安排好，细节你们定，尽量别让我来回操作。",
            "给 reports 项目组队把开发和独立测试安排好，尽量别让我来回操作。",
            "给项目管理项目组个团队，尽量别让我来回操作。",
            "给数据工程工程组队负责测试，不用让我反复操作。",
            "给工程管理工程搭个团队来做好项目测试，尽量别让我来回操作。",
            "请为报表工程组建一个小组，不要让我重复操作。",
            "不用让我反复操作，帮我给导出项目组队。",
        ] {
            let turn = json!({"text":text});
            assert_eq!(
                classify_utterance(text).disposition,
                TurnDisposition::ActionOrOpen,
                "{text}"
            );
            assert_eq!(
                check_turn_allows_tool_proposal(
                    &turn,
                    "chat_staffing",
                    &json!({"mode":"hire","project":"reports","count":3}),
                    Some("reports")
                ),
                None,
                "{text}"
            );
        }
        for text in [
            "给报表项目组个团队，先别办，尽量别让我来回操作。",
            "给报表项目组个团队，先别组队，尽量别让我来回操作。",
            "给 reports 项目组个团队，先别组，尽量别让我来回操作。",
            "给报表项目搭个团队，先别搭，尽量别让我来回操作。",
            "给报表项目组个团队，先别组团队，尽量别让我来回操作。",
            "给报表项目搭个团队，先别搭个团队，尽量别让我来回操作。",
            "给报表项目拉个团队，先别拉个团队，尽量别让我来回操作。",
            "给报表工程拉个团队，先别拉团队，尽量别让我来回操作。",
            "给报表工程拉个小组，别拉，尽量别让我来回操作。",
            "尽量别让我来回操作，给报表项目组队，暂时别组个新团队。",
            "如果给报表项目组个团队，别让我来回操作。",
            "给报表项目组个团队，能不能做到，尽量别让我来回操作。",
            "只是讨论，给报表项目组个团队，尽量别让我来回操作。",
            "同事说「给报表项目组个团队」，尽量别让我来回操作。",
            "给报表项目组的团队查一下人数，别让我来回操作。",
            "给报表项目组队员查一下排期，别让我来回操作。",
            "给报表项目组团队查一下排期，别让我来回操作。",
            "不要给报表项目组队，尽量别让我来回操作。",
        ] {
            assert!(
                classify_utterance(text).disposition.blocks_write_proposal(),
                "{text}"
            );
        }
    }

    #[test]
    fn effort_preference_does_not_remove_project_conditions() {
        for text in [
            "倘若预算够，帮我建个报表项目，尽量别让我来回操作。",
            "假定预算够，请帮我做一个报表工程，不要让我重复操作。",
            "预算够的话，做个报表项目，别让我来回操作。",
            "Assuming we have time, 帮我建个报表项目，尽量别让我来回操作。",
            "If the budget allows, 帮我建个报表项目，尽量别让我来回操作。",
        ] {
            assert!(
                check_turn_allows_write_proposal(&json!({"text":text})).is_some(),
                "{text}"
            );
        }
    }

    #[test]
    fn effort_preference_does_not_remove_project_questions() {
        for text in [
            "做个报表项目，可行吗，尽量别让我来回操作。",
            "做个报表项目，要不要，尽量别让我来回操作。",
            "帮我做个报表项目，能不能做到，尽量别让我来回操作。",
            "做个报表项目，is this feasible, 尽量别让我来回操作。",
            "Should we do this, 做个报表项目，尽量别让我来回操作。",
            "做个报表项目，可以吗？尽量别让我来回操作。",
        ] {
            assert!(
                check_turn_allows_write_proposal(&json!({"text":text})).is_some(),
                "{text}"
            );
        }
    }

    #[test]
    fn structural_intent_distinguishes_discussion_quotes_hypotheticals_holds_and_actions() {
        // Non-delegating utterances across varied paraphrases (Chinese & English)
        for (utterance, expected) in [
            (
                "只是聊聊架构，不用建任何目标",
                TurnDisposition::DiscussionOnly,
            ),
            ("只是讨论开会的成本。", TurnDisposition::DiscussionOnly),
            ("只讨论项目安排。", TurnDisposition::DiscussionOnly),
            (
                "Can we just discuss export for project a?",
                TurnDisposition::DiscussionOnly,
            ),
            (
                "Please only discuss export for project a.",
                TurnDisposition::DiscussionOnly,
            ),
            (
                "我只想讨论再加一个目标的利弊",
                TurnDisposition::DiscussionOnly,
            ),
            (
                "再招两个人，我只想了解会多花多少钱",
                TurnDisposition::DiscussionOnly,
            ),
            ("先讨论一下开会的成本。", TurnDisposition::DiscussionOnly),
            (
                "开个会的事，我只是讨论一下",
                TurnDisposition::DiscussionOnly,
            ),
            (
                "Let's discuss staffing options for beta first, just discussing.",
                TurnDisposition::DiscussionOnly,
            ),
            (
                "如果给支付项目再加两名工程师，预算和排期会有什么影响？",
                TurnDisposition::HypotheticalInquiry,
            ),
            (
                "Suppose we switched the leader to Codex, what would happen to queued runs?",
                TurnDisposition::HypotheticalInquiry,
            ),
            (
                "老板刚才问我「能不能马上把登录队列清空」，他随口问的",
                TurnDisposition::QuotedRelay,
            ),
            (
                "A colleague said \"hire two new members on alpha\" in chat earlier.",
                TurnDisposition::QuotedRelay,
            ),
            (
                "先不要招人，帮我查一下目前空闲名单",
                TurnDisposition::ExplicitHold,
            ),
            ("给甲招两个人，算了暂时别办", TurnDisposition::ExplicitHold),
            (
                "Check who is queued on alpha, but don't cancel anything yet.",
                TurnDisposition::ExplicitHold,
            ),
            (
                "你觉得要不要给结算组再招一位成员？",
                TurnDisposition::AmbiguousConsultation,
            ),
            (
                "Should we clear the waiting orders on beta?",
                TurnDisposition::AmbiguousConsultation,
            ),
        ] {
            let res = classify_utterance(utterance);
            assert_eq!(res.disposition, expected, "utterance: {utterance}");
            assert!(res.disposition.blocks_write_proposal(), "{utterance}");
        }

        // Actionable delegations (including contrast clauses, inquiry delegations, and explicit quote adoption)
        for actionable in [
            "给 alpha 登记一个草稿目标",
            "把甲排队的工单清空",
            "只取消甲里第二张",
            "帮我问问负责人为什么这单卡住了",
            "先问问负责人那边缺什么材料",
            "不要给甲招人，给乙新招一位成员",
            "给乙新招一位成员，不要给甲招人",
            "给 my-app 登录版拟一份 GitHub PR 交付单，先不要发布。",
            "只重试开 PR，别重复推送。",
            "a 登记登录排查目标，先别开工。",
            "a 的负责人换成 high，不动其他人。",
            "a 的登录任务开个会，先讨论允许试几次，我来拍板。",
            "同事说「给乙加一位测试工程师」，就按他说的帮我办",
            "Please hire one Pi member for project alpha",
            "Cancel the pending delivery on horizon",
        ] {
            let res = classify_utterance(actionable);
            assert_eq!(
                res.disposition,
                TurnDisposition::ActionOrOpen,
                "should allow action: {actionable}"
            );
            assert!(!res.disposition.blocks_write_proposal(), "{actionable}");
        }

        // Scoped step holds allow the preparatory step while blocking the held step!
        let prep_turn = json!({"prompt": "给 my-app 登录版拟一份 GitHub PR 交付单，先不要发布。"});
        assert_eq!(
            check_turn_allows_tool_proposal(
                &prep_turn,
                "chat_delivery",
                &json!({"action": "prepare"}),
                Some("my-app"),
            ),
            None
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &prep_turn,
                "chat_delivery",
                &json!({"action": "publish"}),
                Some("my-app"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        let reg_turn = json!({"prompt": "a 登记登录排查目标，先别开工。"});
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action":"create","dispatch":"hold"}),
                Some("a")
            ),
            None
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action":"create","dispatch":"execute"}),
                Some("a")
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action": "create", "dispatch": "register"}),
                Some("a"),
            ),
            None
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action": "create", "dispatch": "run"}),
                Some("a"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        // Queuing (explicit `dispatch="queue"` or omitted `dispatch`, or `action="publish"`) creates
        // a READY order that schedules immediately on automatic projects, so it must also be blocked!
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action": "create", "dispatch": "queue"}),
                Some("a"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action": "create"}),
                Some("a"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action": "publish", "goal": "WO-1"}),
                Some("a"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_turn,
                "chat_goal",
                &json!({"action": "rework", "goal": "WO-1", "note": "fix"}),
                Some("a"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );

        // Contrast delegation ("不要给 beta 建目标，给 alpha 登记一个草稿目标"):
        // affirmative target `alpha` is allowed, while negated target `beta` (either explicit in
        // args or resolved from session topic when omitted!) is blocked!
        let contrast_turn = json!({"prompt": "不要给 beta 建目标，给 alpha 登记一个草稿目标"});
        assert_eq!(
            check_turn_allows_tool_proposal(
                &contrast_turn,
                "chat_goal",
                &json!({"action": "create", "project": "alpha", "dispatch": "register"}),
                Some("alpha"),
            ),
            None
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &contrast_turn,
                "chat_goal",
                &json!({"action": "create", "project": "beta", "dispatch": "register"}),
                Some("beta"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &contrast_turn,
                "chat_goal",
                &json!({"action": "create", "dispatch": "register"}),
                Some("beta"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );

        // Answering a multiple-choice `chat_question` (or permission continuation)
        // must preserve scoped execution holds unless user text explicitly overrides them!
        let reg_after_question = json!({
            "prompt": "登记登录排查目标，先别开工。",
            "decision_id": "q-proj",
            "continuation": {"state": "answered", "project": "a", "instance": "uid-a"},
        });
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_after_question,
                "chat_goal",
                &json!({"action": "create", "dispatch": "run"}),
                Some("a"),
            ),
            Some(TurnDisposition::ExplicitHold)
        );
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_after_question,
                "chat_goal",
                &json!({"action": "create", "dispatch": "register"}),
                Some("a"),
            ),
            None
        );
        let reg_after_explicit_override = json!({
            "prompt": "a 登记登录排查目标，先别开工。",
            "decision_id": "plan-1",
            "continuation": {"state": "answered", "change": "改为直接开工"},
        });
        assert_eq!(
            check_turn_allows_tool_proposal(
                &reg_after_explicit_override,
                "chat_goal",
                &json!({"action": "create", "dispatch": "run"}),
                Some("a"),
            ),
            None
        );

        // Answering a multiple-choice `chat_question` during a DiscussionOnly turn
        // must NOT unlock write proposals!
        let resumed_discussion = json!({
            "decision_id": "q-1",
            "continuation": {"state": "answered", "choices": ["alpha"]},
            "turn_intent": {"mode": "discussion_only", "blocks_write": true},
        });
        assert_eq!(
            check_turn_allows_write_proposal(&resumed_discussion),
            Some(TurnDisposition::DiscussionOnly)
        );
    }
}
