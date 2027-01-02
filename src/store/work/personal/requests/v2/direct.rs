//! A direct conversation is limited to the live L2 appointment intersected
//! with the original turn. Never borrow the secretary's directory or grants.
use super::*;
use crate::store::manager_tools::{allows, manager_role, DIRECT, VIEWS};
mod advice;
mod proposals;

#[cfg(test)]
pub(in crate::store::work::personal) use advice::test_enabled as test_queue_advice;

pub(in crate::store::work::personal::requests) fn is_direct(turn: &Value) -> bool {
    manager_role(turn) == Some(DIRECT)
}

pub(in crate::store::work::personal) fn allows_call(
    turn: &Value,
    tool: &str,
    args: &Value,
) -> bool {
    if turn["dispatch_protocol"] != 2
        || !matches!(
            turn["source"].as_str(),
            Some("local_human_composer" | "decision_resume")
        )
    {
        return false;
    }
    if is_direct(turn) {
        return allows(DIRECT, tool, args["action"].as_str());
    }
    turn["dispatch_role"] == "leader"
        && matches!(
            (tool, args["action"].as_str()),
            ("chat_goal", Some("create"))
                | (
                    "chat_order",
                    Some("create" | "reassign" | "move" | "priority")
                )
        )
}

fn projects(db: &Connection, turn: &Value) -> Result<(Value, Vec<Value>)> {
    if !is_direct(turn) || turn["manager"] != true || turn["model"]["origin"] == "secretary" {
        return conflict("office_dispatch_not_authorized");
    }
    let manager = director::appointment(db)?;
    if !manager["agent"].is_string()
        || manager["agent"] != turn["to"]["id"]
        || manager["epoch"] != turn["manager_epoch"]
        || manager["policy"]["level"] != 2
        || !director::authority::in_term(&manager["policy"], now_ms())
    {
        return conflict("outside_appointment");
    }
    let original = turn["project_refs"]
        .as_array()
        .ok_or_else(|| Error::Conflict("outside_appointment".into()))?;
    let mut current = snapshot_with_office(db, turn, &manager)?;
    let mut refs = Vec::new();
    for mut p in current
        .as_array_mut()
        .into_iter()
        .flatten()
        .map(Value::take)
    {
        let Some(saved) = original.iter().find(|s| {
            s["project_ref"] == p["project_ref"]
                && s["project"] == p["project"]
                && s["leader"] == p["leader"]
                && s["appointment"] == p["appointment"]
        }) else {
            continue;
        };
        if let Some(candidates) = p["candidates"].as_array_mut() {
            candidates.retain(|c| {
                saved["candidates"]
                    .as_array()
                    .is_some_and(|a| a.contains(c))
            });
        }
        refs.push(p);
    }
    Ok((manager, refs))
}

fn visible_member(target: &Value, id: &str) -> bool {
    target["leader"] == id
        || target["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["agent"] == id)
}

fn covering_links(links: &[Value], uid: &str, requests: &[Value]) -> Option<Vec<Value>> {
    requests
        .iter()
        .filter(|r| r["instance"] != uid)
        .map(|r| {
            links
                .iter()
                .find(|link| {
                    (link["from"] == r["instance"] || link["to"] == r["instance"])
                        && relation::enabled(link, "report")
                        && relation::enabled(link, "receipt")
                })
                .cloned()
        })
        .collect()
}

// The immutable stamp includes both instances, the shared identity and
// its appointments, each board version, authority and the active links.
// The model receives only the projected demands and an opaque reference.
fn conflicts(
    db: &Connection,
    manager: &Value,
    refs: &[Value],
    filter: Option<&str>,
    show_advice: bool,
) -> Result<Vec<Value>> {
    let page = director::coordination::scoped_snapshot(db, manager)?;
    let mut by_project = std::collections::HashMap::new();
    let mut result = Vec::new();
    for row in page["conflicts"].as_array().into_iter().flatten() {
        let requests = row["requests"]
            .as_array()
            .ok_or_else(|| Error::Conflict("coordination_changed".into()))?;
        // A restricted view may acknowledge a conflict for a visible worker,
        // but must not disclose other demands or which links are missing.
        let mut targets = Vec::new();
        let mut complete = true;
        for r in requests {
            let Some(p) = refs
                .iter()
                .find(|p| p["project_ref"] == r["instance"] && p["project"] == r["project"])
            else {
                complete = false;
                continue;
            };
            if p["leader"] != row["agent"]
                && !p["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|c| c["agent"] == row["agent"] && c["identity"] == row["identity"])
            {
                complete = false;
                continue;
            }
            if filter.is_none_or(|uid| p["project_ref"] == uid) && !targets.contains(&p) {
                targets.push(p);
            }
        }
        if targets.is_empty() {
            continue;
        }
        let mut selected = None;
        if complete {
            // Prefer a runnable alternative. Another project can still cover
            // the whole conflict for a wait decision, without granting a move.
            let candidate = &row["options"]["move"]["candidate"]["project"];
            targets.sort_by_key(|p| (p["project"] != *candidate, p["project"].as_str()));
            for target in targets {
                let uid = field(target, "project_ref")?;
                let links = match by_project.entry(uid) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(relation::list(db, uid)?)
                    }
                };
                if let Some(relations) = covering_links(links, uid, requests) {
                    selected = Some((target, uid, relations));
                    break;
                }
            }
        }
        let Some((target, uid, relations)) = selected else {
            result.push(json!({"agent":row["agent"],"blocked":true}));
            continue;
        };
        let stamp = director::coordination::scoped_observation(db, manager, row)?;
        let candidate = &stamp["candidate"];
        let token = sha256_hex(&json!([uid, row["problem"], stamp, relations]).to_string());
        let runnable = stamp["available"] == true
            && candidate["project"] == target["project"]
            && candidate["owner"]
                .as_str()
                .is_some_and(|id| visible_member(target, id));
        let mut item = json!({"agent":row["agent"],"name":row["name"],"requests":requests,
                "project_ref":uid,"conflict_ref":token,"runnable":runnable,"candidate":if runnable{candidate.clone()}else{Value::Null},
                "boards":stamp["boards"]});
        // A comparison is display-only and is never part of a move or wait.
        if show_advice && stamp["available"] == true {
            if let Some(advice) = advice::compare(db, refs, field(row, "agent")?, requests)? {
                item["queue_advice"] = advice;
            }
        }
        result.push(item);
    }
    Ok(result)
}

struct Scope {
    manager: Value,
    refs: Vec<Value>,
    target: Value,
    project: ProjectRecord,
    board: Board,
}

impl Scope {
    fn load(db: &Connection, turn: &Value, uid: &str) -> Result<Self> {
        let (manager, refs) = projects(db, turn)?;
        let target = refs
            .iter()
            .find(|p| p["project_ref"] == uid)
            .cloned()
            .ok_or_else(|| Error::Conflict("outside_appointment".into()))?;
        let name = field(&target, "project")?;
        if !director::authority::permits_dispatch(&manager["policy"], name, uid, now_ms()) {
            return conflict("outside_appointment");
        }
        let project = Store::query_project(db, name)?
            .ok_or_else(|| Error::Conflict("project_changed".into()))?;
        let board = Board::load(db, &project)?;
        if project.status != "active" || !board.enabled || migration_pending(db, name)? {
            return conflict("inactive_project");
        }
        Ok(Self {
            manager,
            refs,
            target,
            project,
            board,
        })
    }

    fn people(&self, db: &Connection) -> Result<Vec<Value>> {
        let mut people = Vec::new();
        for id in self.board.seats.keys() {
            let person = address::person(db, id)?;
            let mut row = json!({"id":id,"identity":person.address.identity,"name":person.name,
                "role":if self.board.leader(id){"leader"}else{"member"}});
            if !self.board.leader(id) {
                let Some(member) = self.target["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|c| c["agent"] == *id && c["identity"] == person.address.identity)
                else {
                    continue;
                };
                row["assignee_ref"] = member["assignee_ref"].clone();
            }
            people.push(row);
        }
        Ok(people)
    }

    fn rows(&self, db: &Connection, uid: &str, view: &str) -> Result<Vec<Value>> {
        let b = &self.board;
        match view {
            "people" => self.people(db),
            "candidates" => secretary::nomination_pool(db, uid, b, &self.manager),
            "coordination" => {
                conflicts(db, &self.manager, &self.refs, Some(uid), advice::enabled())
            }
            "meetings" => meetings::chat::manager_meetings(db, uid, &self.manager),
            "reports" | "progress" => {
                let gate = admission::Gate::load(db, &self.project.name, b)?;
                let mut rows = Vec::new();
                for o in &b.orders {
                    if !o.owner_verified || !visible_member(&self.target, &o.owner) {
                        continue;
                    }
                    if view == "reports" {
                        if matches!(o.state.as_str(), "SUBMITTED" | "ACCEPTED")
                            && o.result.is_some()
                        {
                            let report = sha256_hex(
                                &json!([
                                    uid,
                                    self.manager["epoch"],
                                    o.id,
                                    o.version,
                                    o.delivery_run
                                ])
                                .to_string(),
                            );
                            rows.push(json!({"order_id":o.id,"revision":o.version,"state":o.state,"report_ref":report}));
                        }
                    } else {
                        rows.push(json!({"order_id":o.id,"revision":o.version,"state":o.state,"owner":o.owner,
                            "parent":o.parent,"running":o.run.is_some(),"paused":gate.paused(),
                            "eligible":o.state=="READY" && gate.order(b,o) && o.run.is_none() && b.blockers(o,&self.project).is_empty()}));
                    }
                }
                Ok(rows)
            }
            _ => invalid("invalid_chat_view"),
        }
    }
}

pub(in crate::store::work::personal::requests) fn lookup(call: &Call<'_>) -> Result<Value> {
    let (resource, result) = projection(call.db, call.turn, call.args)?;
    call.record(&resource, result)
}

// Recompute the visible page without logging another call. Comparing the
// entire projection also detects changed names, pagination, and appointments.
pub(in crate::store::work::personal::requests) fn reusable(
    db: &Connection,
    turn: &Value,
    prior: &Value,
) -> bool {
    let mut args = json!({"view":prior["view"],"offset":prior["offset"]});
    if !prior["project_ref"].is_null() {
        args["project_ref"] = prior["project_ref"].clone();
    }
    projection(db, turn, &args).is_ok_and(|(source, page)| {
        source == prior["source"]
            && page
                .as_object()
                .is_some_and(|m| m.iter().all(|(k, v)| prior.get(k) == Some(v)))
    })
}

fn projection(db: &Connection, turn: &Value, a: &Value) -> Result<(Value, Value)> {
    models::check_fields(a, &["view", "project_ref", "offset"])?;
    let view = field(a, "view")?;
    if !VIEWS.contains(&view) {
        return invalid("invalid_chat_view");
    }
    let offset = match a.get("offset").filter(|v| !v.is_null()) {
        None => 0,
        Some(v) => integer(Some(v), 0, i64::MAX, "invalid_cursor")? as usize,
    };
    let mut resource =
        json!({"kind":"manager_metadata","view":view,"manager_epoch":turn["manager_epoch"]});
    let mut result = json!({"state":"verified","view":view,"offset":offset});
    let rows = if view == "projects" {
        if !a["project_ref"].is_null() {
            return invalid("invalid_tool_arguments");
        }
        let (_, refs) = projects(db, turn)?;
        refs.into_iter()
            .map(|p| json!({"name":p["project"],"project_ref":p["project_ref"]}))
            .collect()
    } else if view == "coordination" && a["project_ref"].is_null() {
        let (manager, refs) = projects(db, turn)?;
        conflicts(db, &manager, &refs, None, advice::enabled())?
    } else {
        let uid = field(a, "project_ref")?;
        let scope = Scope::load(db, turn, uid)?;
        resource["project"] = json!(scope.project.name);
        resource["instance"] = json!(uid);
        result["board_version"] = json!(scope.board.version);
        scope.rows(db, uid, view)?
    };
    let start = offset.min(rows.len());
    let end = (start + 16).min(rows.len());
    result["project_ref"] = resource["instance"].clone();
    result["items"] = json!(rows[start..end]);
    result["total"] = json!(rows.len());
    result["next_offset"] = json!((end < rows.len()).then_some(end));
    Ok((resource, result))
}

pub(super) use proposals::{approve, propose};
