//! A denied personnel change closes that proposal, not an independent
//! assignment to somebody who already holds a seat. Only carry forward
//! authenticated clauses and live seat identities, never the denied request.
use super::*;

fn clauses(text: &str) -> Vec<&str> {
    let delimiters = [
        "另外",
        "另请",
        "同时",
        "另有",
        "独立地",
        "separately,",
        " independently,",
        " also ",
        "；",
        ";",
        "。",
        "\n",
    ];
    let mut parts = vec![text];
    for separator in delimiters {
        parts = parts
            .into_iter()
            .flat_map(|part| part.split(separator))
            .collect();
    }
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

fn disallowed(clause: &str) -> bool {
    [
        "招聘",
        "招人",
        "调入",
        "免职",
        "任命",
        "补员",
        "增员",
        "补人",
        "换人",
        "加入",
        "辞退",
        "解雇",
        "入职",
        "之后",
        "完成后",
        "等到",
        "如果",
        "前提",
        "后再",
        "仅当",
        "聘用",
        "hire ",
        "appoint ",
        "dismiss ",
        "join ",
        "after ",
        "then ",
        "if ",
        "once ",
        "provided ",
    ]
    .iter()
    .any(|pattern| clause.contains(pattern))
}

pub(in crate::store::work::personal) fn instruction(
    db: &Connection,
    request: &Value,
) -> Result<Option<Value>> {
    let effect = &request["effect"];
    if entries(&effect["personnel_changes"]).is_empty() {
        return Ok(None);
    }
    let turn = receipt(db, field(request, "turn")?)?;
    if turn["source"] != "local_human_composer"
        || turn["model"]["origin"] != "secretary"
        || turn["session"] != request["session"]
    {
        return Ok(None);
    }
    let outside = intent::split_quoted_spans(field(&turn, "prompt")?).0;
    let split = clauses(&outside);
    if split.len() < 2 {
        return Ok(None);
    }
    let mut q = db.prepare("SELECT project,uid FROM project_instances ORDER BY project")?;
    let projects = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut residual = Vec::new();
    for clause in split {
        let lower = clause.to_lowercase();
        if disallowed(&lower) {
            continue;
        }
        let part = json!({"prompt":clause,"source":"local_human_composer"});
        if !intent::delegated_change(&part, "order") {
            continue;
        }
        for (name, uid) in &projects {
            if !intent::names_project(&part, name)
                && (effect["target"]["instance"] != *uid
                    || projects
                        .iter()
                        .any(|(other, _)| intent::names_project(&part, other)))
            {
                continue;
            }
            let Some(p) = Store::query_project(db, name)? else {
                continue;
            };
            if p.status != "active" {
                continue;
            }
            let b = Board::load(db, &p)?;
            for candidate in assignment::roster(db, Some(&b))? {
                if candidate["role"] != "member"
                    || !["id", "name"]
                        .iter()
                        .filter_map(|k| candidate[*k].as_str())
                        .any(|v| intent::contains_target_token(&lower, v))
                {
                    continue;
                }
                residual.push(json!({"denied":request["id"],"project":name,"instance":uid,"clause":clause,
                    "id":candidate["id"],"identity":candidate["identity"],"appointment":candidate["appointment"]}));
            }
        }
    }
    if residual.is_empty() {
        return Ok(None);
    }
    let instructions = residual
        .iter()
        .filter_map(|item| item["clause"].as_str())
        .collect::<Vec<_>>();
    Ok(Some(
        json!({"scope":residual,"instruction":instructions.join("\n")}),
    ))
}

pub(in crate::store::work::personal) fn permitted(call: &Call<'_>) -> Result<bool> {
    let allowed = entries(&call.turn["remaining_scope"]);
    if allowed.is_empty() {
        return Ok(true);
    }
    if !matches!(
        (call.tool, call.args["action"].as_str()),
        ("chat_order", Some("create" | "reassign")) | ("chat_goal", Some("create"))
    ) {
        return Ok(false);
    }
    let Some((name, uid)) = project(call)? else {
        return Ok(false);
    };
    let Some(p) = Store::query_project(call.db, &name)? else {
        return Ok(false);
    };
    let b = Board::load(call.db, &p)?;
    let current = assignment::roster(call.db, Some(&b))?;
    for grant in allowed {
        if grant["instance"] != uid || grant["project"] != name {
            continue;
        }
        let pending = get(call.db, field(grant, "denied")?)?;
        if pending["state"] != "denied"
            || pending["session"] != call.session()
            || pending["turn"] != call.key()
        {
            continue;
        }
        if current.iter().any(|c| {
            c["role"] == "member"
                && c["id"] == grant["id"]
                && c["identity"] == grant["identity"]
                && c["appointment"] == grant["appointment"]
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dependencies_do_not_survive_denial_as_independent_assignments() {
        assert_eq!(
            clauses("请给甲招聘测试；另外请把甲的检查交给同事。").len(),
            2
        );
        for clause in [
            "等到补员之后安排甲",
            "after the hire assign the task",
            "如果审批通过再去办",
        ] {
            assert!(disallowed(clause));
        }
    }
}
