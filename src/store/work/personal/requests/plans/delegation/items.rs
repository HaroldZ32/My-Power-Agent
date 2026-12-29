//! Selectors refer to the human's order of deliverables, including equal
//! titles. A test, implementation step or additional path is not a new item.
use super::*;
use crate::store::work::director::authority::direct_to_leader;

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
            "after the first",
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
    if any(
        instruction,
        &[
            "不用等",
            "不必等",
            "无需等",
            "别等",
            "不要等",
            "不依赖",
            "without waiting",
            "do not wait",
            "don't wait",
            "independent of",
        ],
    ) {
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
            "after the first",
            "once complete",
            "once accepted",
            "then ",
        ],
    ) || (any(instruction, &["前一项", "上一项", "第一项"])
        && any(instruction, &["后", "依赖", "等", "基于"]))
        || any(
            instruction,
            &["after the first", "once the first", "after its acceptance"],
        )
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
            "then",
        ]
        .iter()
        .any(|ending| previous.ends_with(ending))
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
    let clause = original[first.start..]
        .split(['，', ',', '；', ';', '。', '！', '!', '\n'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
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

fn parts(original: &str, named: &[Named]) -> Result<Vec<FrozenItem>> {
    let mut list = Vec::new();
    let unquoted = intent::split_quoted_spans(original).0.to_lowercase();
    let mut global_read_only = false;
    let mut global_hold = false;
    let mut global_direct = false;
    for clause in unquoted.split(['，', ',', '；', ';', '。', '！', '!', '\n']) {
        if any(
            clause,
            &[
                "所有", "都", "两项", "全部", "全程", "一律", "均", "both ", "all ", "neither ",
                "every ",
            ],
        ) || !named
            .iter()
            .any(|part| intent::contains_target_token(clause, &part.project))
            && !any(clause, &["项目", "工程", "project "])
        {
            let part = json!({"prompt":clause});
            global_read_only |= intent::investigation::read_only(&part);
            global_hold |= intent::turn_holds_execution(&part);
            global_direct |= direct_to_leader(clause);
        }
    }
    for (index, current) in named.iter().enumerate() {
        let end = named[index + 1..]
            .iter()
            .find(|p| p.start > current.start)
            .map(|p| p.start)
            .unwrap_or(original.len());
        let evidence = original[current.start..end].trim();
        let part = json!({"prompt":evidence});
        let previous =
            original[..current.start].trim_end_matches(['，', ',', '；', ';', '。', '\n', ' ']);
        let instruction = intent::split_quoted_spans(evidence).0.to_lowercase();
        let linked = dependency(&instruction)
            || ["完成后", "做完后", "验收后"]
                .iter()
                .any(|ending| previous.ends_with(ending));
        let shared = named.iter().filter(|p| p.start == current.start).count() > 1;
        let listing = (!shared).then(|| listed(evidence)).flatten();
        // A heading applies to every deliverable in this list, while a
        // reservation in one entry belongs to that item alone.
        let (first_all, decision_all) = listing
            .as_ref()
            .map(|v| intent::meeting_limits(v.heading))
            .unwrap_or_default();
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
            let slot = list.len() as u64;
            let mut constraints = json!({"project":current.project, "clause":current.start,
                "hold":intent::turn_holds_execution(&part) || global_hold,
                "direct_to_leader":global_direct || direct_to_leader(&instruction),
                "read_only":intent::investigation::read_only(&part) || global_read_only});
            let (first, decision) = intent::meeting_limits(evidence);
            let decision = decision || decision_all;
            if first || first_all || decision {
                constraints["meeting_first"] = json!(true);
                constraints["meeting_decision"] = json!(decision);
            }
            let ordered = if n == 0 && index > 0 && named[index - 1].uid != current.uid {
                between_projects(previous, &instruction, &current.project)
            } else {
                linked
            };
            if slot > 0 && ordered {
                constraints["after"] = json!(slot - 1);
            }
            if count > 1 {
                constraints["variant"] = json!(n + 1);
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
    let mut named = Vec::new();
    let mut stmt = call
        .db
        .prepare("SELECT project,uid FROM project_instances")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let project: String = row.get(0)?;
        if !manager::named_project(call.db, call.turn, &project)? {
            continue;
        }
        let picked = chosen(call.db, call.turn, &project)?
            .then(|| manager::initials(&project))
            .flatten();
        let mut seen = false;
        let mut start = 0;
        for clause in original.split_inclusive(['，', ',', '；', ';', '。', '！', '!', '\n']) {
            let plain = prompt_text(clause)?;
            let fragment = json!({"prompt":plain});
            let visible = intent::split_quoted_spans(&plain).0.to_lowercase();
            let part = visible.trim_start();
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
            let alias = picked
                .as_deref()
                .filter(|abbr| manager::qualified(&fragment, abbr));
            if (!seen || repeated)
                && !reference(part)
                && (alias.is_some() || manager::named_project(call.db, &fragment, &project)?)
            {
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
            start += clause.len();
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
    parts(original, &projects)
}

#[cfg(test)]
mod tests {
    use super::*;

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
