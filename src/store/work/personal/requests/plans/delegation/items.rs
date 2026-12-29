//! Selectors refer to the human's order of deliverables, including equal
//! titles. A test, implementation step or additional path is not a new item.
use super::*;
use crate::store::work::director::authority::direct_to_leader;
mod timing;
mod topics;
pub(super) use topics::instruction;

fn any(text: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|s| text.contains(s))
}

/// Only a platform-issued picker bound to this same input can authenticate
/// an ambiguous abbreviation. A free-form model answer is never a selection.
pub(in crate::store::work::personal::requests::plans) fn chosen(
    db: &Connection,
    turn: &Value,
    project: &str,
) -> Result<bool> {
    let (Some(key), Some(session)) = (turn["request_id"].as_str(), turn["session"].as_str()) else {
        return Ok(false);
    };
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_calls c JOIN project_instances p
           ON p.uid=c.result->>'instance' AND p.project=c.result->>'project'
         WHERE c.turn=? AND c.session=? AND c.tool='chat_goal'
           AND c.result->>'$.source.kind'='selected_project'
           AND c.result->>'state'='answered' AND p.project=?)",
        params![key, session, project],
        |r| r.get(0),
    )?)
}

/// A choice resolves only the qualified abbreviation shown by the picker.
/// It cannot convert an explicit mention of another project into that one.
pub(in crate::store::work::personal::requests::plans) fn shadowed(
    db: &Connection,
    turn: &Value,
    other: &str,
    brief: &str,
) -> Result<bool> {
    let Some(alias) = manager::initials(other) else {
        return Ok(false);
    };
    let fragment = json!({"prompt":brief});
    if intent::names_project(&fragment, other) || !manager::qualified(&fragment, &alias) {
        return Ok(false);
    }
    let mut q = db.prepare("SELECT project FROM project_instances WHERE project!=?")?;
    for row in q.query_map([other], |r| r.get::<_, String>(0))? {
        let candidate = row?;
        if manager::initials(&candidate).as_ref() == Some(&alias) && chosen(db, turn, &candidate)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::store::work::personal::requests::plans) fn clarify_alias(
    call: &Call<'_>,
) -> Result<Option<Preview>> {
    if !create(call)
        || (!call.secretary() && !manager::routing::direct_tool(call.turn, call.tool, call.args))
    {
        return Ok(None);
    }
    let mut stmt = call
        .db
        .prepare("SELECT project,uid FROM project_instances ORDER BY project")?;
    let live = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let requested = call.args["project"].as_str().unwrap_or_default();
    if !requested.is_empty()
        && intent::names_project(call.turn, requested)
        && manager::initials(requested).is_some()
    {
        return Ok(None);
    }
    for alias in live
        .iter()
        .filter_map(|(name, _)| manager::initials(name))
        .filter(|s| manager::qualified(call.turn, s))
    {
        let candidates = live
            .iter()
            .filter(|(name, _)| {
                manager::initials(name).as_ref() == Some(&alias)
                    || name.to_lowercase().contains(&alias)
            })
            .collect::<Vec<_>>();
        if candidates.len() < 2
            || (intent::names_project(call.turn, requested)
                && live.iter().any(|(name, _)| requested == name)
                && !candidates.iter().any(|(name, _)| requested == name))
        {
            continue;
        }
        if !call.secretary() {
            let office = director::appointment(call.db)?;
            // Never guess the only *visible* match. Ask for a full name
            // without disclosing any project outside the current office.
            if candidates
                .iter()
                .any(|(name, uid)| manager::routing::decide(call.turn, &office, name, uid).is_err())
            {
                return Ok(Some(Preview::Unavailable("narrow_project_reference")));
            }
        }
        for (name, _) in &candidates {
            if chosen(call.db, call.turn, name)? {
                return Ok((!requested.is_empty()
                    && requested != name
                    && !requested.eq_ignore_ascii_case(&alias))
                .then_some(Preview::Unavailable("outside_dispatch_items")));
            }
        }
        let choices = candidates.iter().map(|(name, _)| name.clone()).collect();
        let objects = candidates
            .iter()
            .map(|(name, uid)| json!({"project":name,"instance":uid}))
            .collect();
        let question = super::super::super::build_paged_question(
            "Which project? · 请选择本次指代的项目",
            choices,
            Some(objects),
            0,
            false,
        )?;
        return Ok(Some(Preview::Clarify(question)));
    }
    Ok(None)
}

/// A shared clause may reach a Manager only if the same frozen instruction
/// names both projects as deliverables and the Manager can handle both.
pub(in crate::store::work::personal::requests::plans) fn joint_brief(
    db: &Connection,
    effect: &Value,
    policy: &Value,
    other: &str,
) -> Result<bool> {
    let key = &effect["dispatch_item"];
    let (Some(source), Some(uid)) = (key["source"].as_str(), policy["projects"][other].as_str())
    else {
        return Ok(false);
    };
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_items a JOIN dispatch_items b
        ON a.source=b.source AND a.constraints_json->>'clause'=b.constraints_json->>'clause' JOIN project_instances p ON p.uid=b.uid
        WHERE a.source=? AND a.slot=? AND b.uid=? AND p.project=?)",
        params![source, key["slot"].as_i64(), uid, other],
        |r| r.get(0),
    )?)
}

fn separate(text: &str) -> bool {
    any(
        text,
        &[
            "分别",
            "各自",
            "各做",
            "各一",
            "各交",
            "各出",
            "独立",
            "separately",
            " each",
            "independent ",
            "separate ",
        ],
    )
}

fn quantity(before: &str) -> Option<usize> {
    let text = before.trim_end();
    let last = text
        .rsplit_once(|c: char| !c.is_ascii_alphanumeric())
        .map_or(text, |(_, v)| v);
    let value = match last {
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "" => {
            let (_, num) = text
                .rsplit_once(|c: char| !"一二两三四五六七八九十".contains(c))
                .unwrap_or(("", text));
            let digit = |s: &str| {
                ["一", "二", "三", "四", "五", "六", "七", "八", "九"]
                    .iter()
                    .position(|&v| v == s)
                    .map(|n| n + 1)
                    .or((s == "两").then_some(2))
            };
            if text.strip_suffix(num)?.ends_with('第') {
                return None;
            }
            if let Some((tens, ones)) = num.split_once('十') {
                let t = if tens.is_empty() { 1 } else { digit(tens)? };
                let o = if ones.is_empty() { 0 } else { digit(ones)? };
                t * 10 + o
            } else {
                digit(num)?
            }
        }
        _ => {
            if text.strip_suffix(last)?.ends_with('第') {
                return None;
            }
            last.parse().ok()?
        }
    };
    (value > 1).then_some(value)
}

// Require a result unit or a distributive group ("one version each").
// A number of paths, tests, tools or hosts never multiplies the work.
fn variants(text: &str) -> usize {
    let text = intent::split_quoted_spans(text)
        .0
        .to_lowercase()
        .replace("分别", "各自");
    for clause in text.split(['，', ',', '；', ';', '。', '\n']) {
        if any(
            clause,
            &[
                "不用",
                "不需要",
                "不要",
                "别做",
                "not ",
                "instead of",
                "no need",
            ],
        ) {
            continue;
        }
        let clause = clause
            .replace("独立的", "")
            .replace("独立", "")
            .replace("同名的", "")
            .replace("同名", "")
            .replace(" separate ", " ")
            .replace(" independent ", " ")
            .replace(" identical ", " ");
        for unit in [
            "版",
            "项任务",
            "个任务",
            "个目标",
            "项成果",
            "份成果",
            "个成果",
            "张工单",
            "项需求",
            "versions",
            "variants",
            "deliverables",
            "tasks",
            "goals",
            "组",
            "个小组",
            "支团队",
            "teams",
        ] {
            for (idx, _) in clause.match_indices(unit) {
                let (before, after) = clause.split_at(idx);
                if matches!(unit, "组" | "个小组" | "支团队" | "teams")
                    && !any(
                        after,
                        &[
                            "各做一版",
                            "各出一版",
                            "各交一版",
                            "one each",
                            "one version each",
                        ],
                    )
                {
                    continue;
                }
                // Compatibility versions describe the subject of the task.
                // A number attached to an existing product or API is not
                // the number of outcomes the user asked us to deliver.
                if unit == "版" && after.starts_with("版本")
                    || matches!(unit, "versions" | "variants")
                        && (any(
                            before,
                            &[
                                "support ",
                                "supports ",
                                "supporting ",
                                "compatible ",
                                "compatibility ",
                                "with ",
                                "for ",
                                "across ",
                                "existing ",
                                "available ",
                                "target ",
                            ],
                        ) || after.starts_with("versions of the api"))
                {
                    continue;
                }
                if let Some(value) = quantity(before) {
                    return value;
                }
            }
        }
    }
    1
}

// Keep byte offsets into the original instruction, including punctuation.
// A period between words can separate two explicit assignments. Dots in
// paths, project names, versions and quoted examples cannot start a new one.
fn clauses(original: &str) -> Vec<(usize, &str)> {
    let plain = intent::quote_mask(original);
    let mut start = 0;
    let mut result = Vec::new();
    for (offset, ch) in plain.char_indices() {
        let end = offset + ch.len_utf8();
        if ch == '.' {
            if !original[end..].starts_with(char::is_whitespace) {
                continue;
            }
            let word = plain[start..end]
                .split_whitespace()
                .next_back()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(
                word.as_str(),
                "e.g." | "i.e." | "mr." | "mrs." | "ms." | "dr." | "vs."
            ) {
                continue;
            }
        } else if matches!(ch, '，' | ',') {
            // A leading timing phrase travels with the second brief.
            let prefix = plain[start..offset].trim().to_ascii_lowercase();
            if timing::prefix(&prefix)
                || matches!(
                    prefix.as_str(),
                    "after acceptance"
                        | "after approval"
                        | "once accepted"
                        | "once complete"
                        | "then"
                        | "完成后"
                        | "验收后"
                        | "通过后"
                        | "然后"
                )
            {
                continue;
            }
        } else if !matches!(ch, '；' | ';' | '。' | '！' | '!' | '？' | '?' | '\n') {
            continue;
        }
        result.push((start, &original[start..end]));
        start = end;
    }
    if start < original.len() {
        result.push((start, &original[start..]));
    }
    result
}

fn dependency(text: &str) -> bool {
    any(
        text,
        &[
            "然后",
            "再给",
            "接下来",
            "完成后",
            "做完后",
            "验收后",
            "在此基础上",
            "前一项",
            "上一项",
            "once complete",
            "then ",
        ],
    )
}

// A sequence within one team's work (for example "build, then test")
// is not an instruction to wait for a different team. Look at the link
// between the two clauses or an explicit reference to the preceding item.
fn between_projects(previous: &str, instruction: &str, project: &str) -> bool {
    let previous = intent::split_quoted_spans(previous).0.to_lowercase();
    let before = find_non_overlapping(instruction, &project.to_lowercase(), &[], true)
        .map_or(instruction, |(i, _)| &instruction[..i]);
    if timing::independent(before)
        || clauses(instruction).iter().any(|(_, clause)| {
            timing::independent(clause)
                && any(
                    clause,
                    &[
                        "前一项",
                        "上一项",
                        "第一项",
                        "the first",
                        "previous",
                        "prior item",
                    ],
                )
        })
    {
        return false;
    }
    any(
        before,
        &[
            "验收后",
            "通过后",
            "完成后",
            "做完后",
            "做完再",
            "然后",
            "在此基础上",
            "after acceptance",
            "after approval",
            "once complete",
            "once accepted",
        ],
    ) || timing::reference(instruction).is_some()
        || intent::contains_target_token(before, "then")
        || (any(instruction, &["前一项", "上一项"])
            && any(instruction, &["后", "依赖", "等", "基于"]))
        || instruction.contains("after its acceptance")
        || [
            "完成后",
            "做完后",
            "验收后",
            "通过后",
            "after approval",
            "after acceptance",
            "once accepted",
            "once complete",
            "然后",
        ]
        .iter()
        .any(|ending| previous.ends_with(ending))
        || previous.split_whitespace().next_back() == Some("then")
        || (any(before, &["再给", "再让", "再请", "接下来"]) && any(&previous, &["先", "first "]))
}

fn reference(text: &str) -> bool {
    let s = text.trim_start();
    [
        "参考",
        "参照",
        "类似",
        "对照",
        "比如",
        "例如",
        "不涉及",
        "仿照",
        "like ",
        "based on ",
        "refer to ",
        "as in ",
        "for example ",
        "for instance ",
        "e.g. ",
        "i.e. ",
    ]
    .iter()
    .any(|prefix| s.starts_with(prefix))
}

struct Named {
    project: String,
    uid: String,
    start: usize,
}

// A pair of explicit assignments can also be joined without punctuation.
// Split only on an instruction to assign the later project. An incidental
// reference or a quoted example must not create another dispatch slot.
fn split_ordered_clause(original: &str, names: &mut [(usize, Named)]) {
    let [(_, first), (_, next)] = names else {
        return;
    };
    if first.start != next.start || first.uid == next.uid {
        return;
    }
    let Some((_, clause)) = clauses(&original[first.start..]).into_iter().next() else {
        return;
    };
    let clause = clause.to_ascii_lowercase();
    if !intent::split_quoted_spans(&clause).1.is_empty() {
        return;
    }
    let Some((_, left)) =
        find_non_overlapping(&clause, &first.project.to_ascii_lowercase(), &[], true)
    else {
        return;
    };
    let Some((right, _)) =
        find_non_overlapping(&clause, &next.project.to_ascii_lowercase(), &[], true)
    else {
        return;
    };
    let Some(link) = clause.get(left..right) else {
        return;
    };
    let Some(start) = [
        "再给",
        "再让",
        "再请",
        "然后给",
        "然后让",
        "then assign ",
        "then ask ",
    ]
    .iter()
    .filter_map(|s| link.rfind(s))
    .max() else {
        return;
    };
    let (previous, instruction) = clause.split_at(left + start);
    if between_projects(previous, instruction, &next.project) {
        next.start += previous.len();
    }
}

struct Listing<'a> {
    heading: &'a str,
    items: Vec<&'a str>,
}

fn listed(evidence: &str) -> Option<Listing<'_>> {
    let (original, body) = evidence.split_once([':', '：'])?;
    let heading = intent::split_quoted_spans(original).0.to_lowercase();
    if !separate(&heading)
        || !any(
            &heading,
            &[
                "成果",
                "目标",
                "任务",
                "需求",
                "deliverables",
                "goals",
                "tasks",
            ],
        )
    {
        return None;
    }
    let items = body
        .split([';', '；', '\n'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>();
    (items.len() > 1
        && items
            .iter()
            .all(|v| !intent::split_quoted_spans(v).0.trim().is_empty()))
    .then_some(Listing {
        heading: original,
        items,
    })
}

// A shared instruction may end with several short delivery limits. Match
// the whole restriction so an example or private path cannot travel with it.
fn delivery_limit(subject: &str) -> bool {
    let text = subject.trim_end_matches('.').trim();
    matches!(
        text,
        "只在本地做"
            | "只在本地执行"
            | "只在本地修改"
            | "仅限本地"
            | "local only"
            | "keep it local"
            | "work locally only"
            | "do not publish"
            | "don't publish"
    ) || text.strip_suffix("发布").is_some_and(|negation| {
        matches!(
            negation.trim_end(),
            "别" | "先别" | "不要" | "先不要" | "不" | "先不" | "暂不" | "暂时不要"
        )
    })
}

fn parts(original: &str, named: &[Named]) -> Result<Vec<FrozenItem>> {
    let mut list = Vec::new();
    // A qualifier following a named item belongs to that item, including
    // after a comma. Only a preamble or an explicitly shared instruction
    // applies to the other projects. Do not copy named clauses into a peer's
    // brief, even when they happen to contain words such as “all”.
    let mut preamble = true;
    let mut universal = false;
    let mut after_shared = false;
    let mut common = Vec::new();
    let mut limits = Vec::new();
    for (_, segment) in clauses(original) {
        let clause = segment
            .trim_matches(['，', ',', '；', ';', '。', '！', '!', '\n'])
            .trim();
        let (outer, quoted) = intent::split_quoted_spans(clause);
        let plain = outer.to_lowercase();
        let refers_to_project = named.iter().any(|part| {
            intent::contains_target_token(&plain, &part.project)
                || manager::initials(&part.project)
                    .is_some_and(|abbr| intent::contains_target_token(&plain, &abbr))
        });
        if refers_to_project {
            preamble = false;
            universal = false;
        }
        // Once a project has been named, a quantifier in the middle of
        // that project's example ("show both inputs", "两项都选时") is
        // not an instruction to forward the example to the other project.
        let scope = [
            "两边",
            "两项都",
            "两项均",
            "每一项",
            "每个项目",
            "两个团队",
            "所有项目",
            "所有工程",
            "全部",
            "一律",
            "各自",
            "双方",
            "两个项目都",
            "所有任务",
            "both ",
            "all projects",
            "all tasks",
            "each team",
            "each project",
            "neither ",
        ];
        let subject = [
            "请让",
            "我希望",
            "希望",
            "麻烦",
            "请",
            "please ",
            "for ",
            "i want ",
            "i need ",
        ]
        .iter()
        .find_map(|lead| plain.strip_prefix(lead))
        .unwrap_or(&plain)
        .trim_start();
        let shared =
            (preamble && any(&plain, &scope)) || scope.iter().any(|word| subject.starts_with(word));
        if shared && !refers_to_project {
            universal = true;
        }
        // A comma continues this chain of limits without turning the
        // remainder of the sentence into a shared instruction.
        after_shared =
            after_shared && !refers_to_project && quoted.is_empty() && delivery_limit(subject);
        if preamble || universal || after_shared {
            limits.push(plain);
            if (universal || after_shared) && quoted.is_empty() && !clause.is_empty() {
                common.push(clause);
            }
        }
        if segment.ends_with(['；', ';', '。', '！', '!', '.', '\n']) {
            after_shared |= universal;
            universal = false;
        }
    }
    let shared_instructions = limits.join("，");
    let (meet_first, user_decides) = intent::meeting_limits(&shared_instructions);
    let global = json!({"prompt":shared_instructions});
    let global_hold = intent::turn_holds_execution(&global);
    let global_read_only = intent::investigation::read_only(&global);
    let global_direct = limits.iter().any(|c| direct_to_leader(c));
    for (index, current) in named.iter().enumerate() {
        let end = named[index + 1..]
            .iter()
            .find(|p| p.start > current.start)
            .map(|p| p.start)
            .unwrap_or(original.len());
        let evidence = original[current.start..end].trim();
        let previous =
            original[..current.start].trim_end_matches(['，', ',', '；', ';', '。', '\n', ' ']);
        let shared = named.iter().filter(|p| p.start == current.start).count() > 1;
        let listing = (!shared).then(|| listed(evidence)).flatten();
        // A heading applies to every deliverable in this list, while a
        // reservation in one entry belongs to that item alone.
        let (first_all, decision_all) = listing
            .as_ref()
            .map(|v| intent::meeting_limits(v.heading))
            .unwrap_or_default();
        let heading = listing.as_ref().map(|v| v.heading).unwrap_or_default();
        let plain_heading = intent::split_quoted_spans(heading).0.to_lowercase();
        let heading_ref = timing::reference(&plain_heading);
        let entries = listing.map(|v| v.items);
        let count = if shared {
            1
        } else {
            entries
                .as_ref()
                .map_or_else(|| variants(evidence), Vec::len)
        };
        list.try_reserve(count)
            .map_err(|_| Error::Request("dispatch_items_too_large".into()))?;
        for n in 0..count {
            let evidence = entries.as_ref().map_or(evidence, |v| v[n]);
            let local = if heading.is_empty() {
                evidence.to_string()
            } else {
                format!("{heading}：{evidence}")
            };
            let part = json!({"prompt":local});
            let slot = list.len() as u64;
            let mut constraints = json!({"project":current.project, "clause":current.start,
                "hold":intent::turn_holds_execution(&part) || global_hold,
                "direct_to_leader":global_direct || direct_to_leader(&intent::split_quoted_spans(&local).0.to_lowercase()),
                "read_only":intent::investigation::read_only(&part) || global_read_only});
            let (first, decision) = intent::meeting_limits(evidence);
            let decision = decision || decision_all || user_decides;
            if first || first_all || meet_first || decision {
                constraints["meeting_first"] = json!(true);
                constraints["meeting_decision"] = json!(decision);
            }
            // Each list entry is a separate instruction. A workflow inside
            // an entry never establishes a link to its sibling.
            let instruction = intent::split_quoted_spans(evidence).0.to_lowercase();
            let numbered =
                timing::reference(&instruction).or(if slot > 0 { heading_ref } else { None });
            let ordered = if entries.is_some() {
                timing::listed(&instruction, &plain_heading, n)
                    || (n == 0
                        && index > 0
                        && between_projects(previous, &plain_heading, &current.project))
            } else if n == 0 && index > 0 && named[index - 1].uid != current.uid {
                between_projects(previous, &instruction, &current.project)
            } else {
                !timing::independent(&instruction)
                    && (dependency(&instruction)
                        || ["完成后", "做完后", "验收后"]
                            .iter()
                            .any(|ending| previous.ends_with(ending)))
            };
            // A shared description of several variants can specify how the
            // later ones follow each other, never a self-link on the first.
            if entries.is_some() || count == 1 || n > 0 || index > 0 {
                timing::bind(&mut constraints, slot, numbered, ordered);
            }
            if count > 1 {
                constraints["variant"] = json!(n + 1);
            }
            let mut extra: Vec<_> = common
                .iter()
                .copied()
                .filter(|s| !local.contains(s))
                .collect();
            if !heading.is_empty() {
                extra.insert(0, heading);
            }
            if !extra.is_empty() {
                constraints["shared_clauses"] = json!(extra);
            }
            list.push(FrozenItem {
                uid: current.uid.clone(),
                slot,
                evidence: evidence.into(),
                constraints,
            });
        }
    }
    Ok(list)
}

/// Resolve all named, independent projects up front. A single project with
/// an ambiguous abbreviation is resolved by the existing project picker.
/// Never turn a quoted or negated project mention into an extra slot.
pub(super) fn identify(call: &Call<'_>, name: &str, uid: &str) -> Result<Vec<FrozenItem>> {
    let original = field(call.turn, "text")?;
    let prompt = field(call.turn, "prompt")?;
    let (outer, _) = intent::split_quoted_spans(prompt);
    let lower = outer.to_lowercase();
    let distributive = separate(&lower);
    let segments = clauses(original);
    let mut named = Vec::new();
    let mut topics = topics::Topics::default();
    let full = prompt.to_lowercase();
    let mut stmt = call
        .db
        .prepare("SELECT project,uid FROM project_instances")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let project: String = row.get(0)?;
        let addressed = manager::named_project(call.db, call.turn, &project)?;
        if !addressed && !intent::contains_target_token(&full, &project) {
            continue;
        }
        let picked = chosen(call.db, call.turn, &project)?
            .then(|| manager::initials(&project))
            .flatten();
        let mut seen = false;
        for &(start, clause) in &segments {
            let plain = prompt_text(clause)?;
            let fragment = json!({"prompt":plain,"source":call.turn["source"]});
            let visible = intent::split_quoted_spans(&plain).0.to_lowercase();
            let part = visible.trim_start();
            let alias = picked
                .as_deref()
                .filter(|abbr| manager::qualified(&fragment, abbr));
            let mentioned = alias.is_some()
                || (addressed && manager::named_project(call.db, &fragment, &project)?);
            if !mentioned && !intent::contains_target_token(&plain.to_lowercase(), &project) {
                continue;
            }
            // A neighboring English sentence can describe another project
            // without asking its team to do anything. Require its own action.
            let sentence = original[..start].ends_with('.')
                || (clause.ends_with('.') && start + clause.len() < original.trim_end().len());
            if intent::conversation_only(&fragment, &project)
                || (sentence
                    && !distributive
                    && part.starts_with(|c: char| c.is_ascii_alphabetic())
                    && !intent::addressed_goal(&fragment, &project))
            {
                topics.note(&project, start, clause);
                continue;
            }
            // A repeated target is an additional item only under an explicit
            // distributive instruction. References, negations and verification
            // of the first result are not additional independent assignments.
            let repeated = distributive
                && !any(
                    part,
                    &["do not ", "don't ", "not for ", "不要", "不用", "别给"],
                )
                && ![
                    "并验证",
                    "并测试",
                    "以及测试",
                    "and verify ",
                    "and test ",
                    "verify it ",
                ]
                .iter()
                .any(|word| part.starts_with(word));
            if mentioned && (!seen || repeated) && !reference(part) {
                let offset = visible
                    .find(&project.to_lowercase())
                    .or_else(|| alias.and_then(|abbr| visible.find(abbr)))
                    .unwrap_or(0);
                named.push((
                    offset,
                    Named {
                        project: project.clone(),
                        uid: row.get(1)?,
                        start,
                    },
                ));
                seen = true;
            }
        }
    }
    named.sort_by_key(|(order, n)| (n.start, *order));
    split_ordered_clause(original, &mut named);
    // Two project names in one undivided clause are not evidence of two
    // deliveries by themselves. Pick only the resolved reference.
    if !distributive
        && named
            .windows(2)
            .any(|pair| pair[0].1.start == pair[1].1.start)
    {
        named.retain(|(_, n)| n.uid == uid);
    }
    if named.is_empty() {
        if !topics.is_empty() {
            return Ok(Vec::new());
        }
        named.push((
            0,
            Named {
                project: name.into(),
                uid: uid.into(),
                start: 0,
            },
        ));
    }
    let first = named[0].1.start;
    for (_, item) in named.iter_mut().take_while(|(_, n)| n.start == first) {
        item.start = 0;
    }
    let projects = named.into_iter().map(|(_, p)| p).collect::<Vec<_>>();
    topics.items(original, &projects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_source_offsets_for_english_sentences_and_quoted_examples() {
        let text = "Check API.v2.md for project delta, e.g. “第一句。Please ask project omega. No changes.”. After acceptance, please assign import to project omega.";
        let parts = clauses(text);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].1, "Check API.v2.md for project delta,");
        assert_eq!(
            parts[1].1,
            " e.g. “第一句。Please ask project omega. No changes.”."
        );
        assert_eq!(
            parts[2].1,
            " After acceptance, please assign import to project omega."
        );
        for (start, clause) in parts {
            assert_eq!(&text[start..start + clause.len()], clause);
        }
        let quoted =
            "Don't split 'please assign project omega. Then test.' or v1.2.3 here. Next sentence.";
        assert_eq!(clauses(quoted).len(), 2);
    }

    #[test]
    fn timing_and_file_restrictions_follow_the_addressed_item() {
        for (text, hold, readonly) in [
            (
                "请给 delta 做登录修复，先别开工；另给 omega 直接安排导出修复。",
                [true, false],
                [false, false],
            ),
            (
                "请给 delta 直接安排导出修复。另给 omega 做登录修复，先别开工。",
                [false, true],
                [false, false],
            ),
            (
                "请给 delta 调查问题，别改代码。另给 omega 修复导出。",
                [false, false],
                [true, false],
            ),
            (
                "请给 delta 修复导出。另给 omega 调查问题，别改代码。",
                [false, false],
                [false, true],
            ),
            (
                "先别开工，请给 delta 调查导出。另给 omega 调查导入。",
                [true, true],
                [false, false],
            ),
            (
                "请给 delta 调查导出。另给 omega 调查导入。两项都先别开工，全程只读。",
                [true, true],
                [true, true],
            ),
        ] {
            let named = [
                Named {
                    project: "delta".into(),
                    uid: "a".into(),
                    start: 0,
                },
                Named {
                    project: "omega".into(),
                    uid: "b".into(),
                    start: text.find("另给").unwrap(),
                },
            ];
            let list = parts(text, &named).unwrap();
            assert_eq!(list.len(), 2);
            for (i, item) in list.iter().enumerate() {
                assert_eq!(item.constraints["hold"], hold[i], "{text} {i}");
                assert_eq!(item.constraints["read_only"], readonly[i], "{text} {i}");
            }
        }
        let text = "请给 delta 分别完成两项任务：调查登录，全程只读；修复导出，先别开工。";
        let list = parts(
            text,
            &[Named {
                project: "delta".into(),
                uid: "a".into(),
                start: 0,
            }],
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        for (i, item) in list.iter().enumerate() {
            assert_eq!(item.constraints["read_only"], i == 0, "{text} {i}");
            assert_eq!(item.constraints["hold"], i == 1, "{text} {i}");
        }
    }

    #[test]
    fn an_example_with_two_inputs_is_private_but_the_following_constraint_is_shared() {
        for (text, local, shared) in [
            ("请给 delta 准备清单，记录全部内部样例。另给 omega 准备指南。请两边都只读。", "内部样例", "只读"),
            ("Prepare a report for delta, compare both internal modes. Prepare instructions for omega. Both teams must wait.", "internal modes", "must wait"),
        ] {
            let entries = parts(text, &[
                Named { project:"delta".into(), uid:"a".into(), start:0 },
                Named { project:"omega".into(), uid:"b".into(), start:text.find("omega").unwrap() },
            ]).unwrap();
            assert_eq!(entries.len(), 2);
            assert!(!entries[1].constraints["shared_clauses"].to_string().contains(local));
            assert!(entries[0].constraints["shared_clauses"].to_string().contains(shared));
        }
    }

    #[test]
    fn only_the_selected_project_bypasses_the_manager_unless_directed_globally() {
        for (text, expected) in [
            (
                "请把 delta 项目直接交给负责人。另给 omega 项目登记导出任务。",
                [true, false],
            ),
            (
                "请把 delta 项目交给总经理。另给 omega 项目直接交给负责人。",
                [false, true],
            ),
            (
                "全部直接交给负责人，请给 delta 项目登记任务。另给 omega 项目登记导出任务。",
                [true, true],
            ),
            (
                "示例“直接交给负责人”，请给 delta 项目登记任务。另给 omega 项目登记导出任务。",
                [false, false],
            ),
        ] {
            let named = [
                Named {
                    project: "delta".into(),
                    uid: "a".into(),
                    start: 0,
                },
                Named {
                    project: "omega".into(),
                    uid: "b".into(),
                    start: text.find("另给").unwrap(),
                },
            ];
            let list = parts(text, &named).unwrap();
            assert_eq!(list.len(), expected.len());
            for (item, direct) in list.iter().zip(expected) {
                assert_eq!(item.constraints["direct_to_leader"], direct, "{text}");
            }
        }
    }

    #[test]
    fn v13_meeting_constraints_stay_on_the_original_dispatch_item() {
        let text = "A 先开会，产品方向由我决定；B 不用先开会";
        let items = parts(
            text,
            &[
                Named {
                    project: "a".into(),
                    uid: "a-id".into(),
                    start: 0,
                },
                Named {
                    project: "b".into(),
                    uid: "b-id".into(),
                    start: text.find('B').unwrap(),
                },
            ],
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].constraints["meeting_first"], true);
        assert_eq!(items[0].constraints["meeting_decision"], true);
        assert!(items[1].constraints["meeting_first"].is_null());
        assert!(items[1].constraints["meeting_decision"].is_null());
    }

    #[test]
    fn v13_meeting_instruction_in_a_heading_is_shared_but_entry_reservations_are_local() {
        let items = parts(
            "请给 a 项目派单，先开会再分别完成这两项任务：调查登录失败原因，最终方向由本人决定；排查输入校验问题",
            &[Named {
                project: "a".into(),
                uid: "a-id".into(),
                start: 0,
            }],
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.constraints["meeting_first"] == true));
        assert_eq!(items[0].constraints["meeting_decision"], true);
        assert_eq!(items[1].constraints["meeting_decision"], false);
    }

    #[test]
    fn acceptance_steps_do_not_multiply_deliverables() {
        for text in [
            "请实现并测试这个功能",
            "开发一版并补两项测试",
            "Implement and test the feature",
            "别做两版",
            "做第二版",
            "不要参考“给团队做两版”",
        ] {
            assert_eq!(variants(text), 1, "{text}");
        }
        assert_eq!(
            listed("请分别做这些目标：导出；导入").unwrap().items,
            ["导出", "导入"]
        );
        assert!(listed("验收条件：开发；测试").is_none());
        assert_eq!(variants("请交付 12 份独立成果"), 12);
        assert_eq!(variants("请交付十一份成果"), 11);
        for text in [
            "分别交给甲乙两组各做一版",
            "同名的两项独立成果",
            "Two independent versions please",
            "2 versions",
        ] {
            assert_eq!(variants(text), 2, "{text}");
        }
    }
}
