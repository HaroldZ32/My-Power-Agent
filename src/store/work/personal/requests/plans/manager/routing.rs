//! Persist the dispatcher separately from the proposing speaker and the
//! project's Leader. Every later phase revalidates the same binding.
use super::*;
use crate::store::work::director::authority::{self, Route};

pub(in crate::store::work::personal) fn direct_tool(
    turn: &Value,
    tool: &str,
    args: &Value,
) -> bool {
    turn["source"] == "local_human_composer"
        && matches!(turn["dispatch_role"].as_str(), Some("manager" | "leader"))
        && matches!(
            (tool, args["action"].as_str()),
            ("chat_goal", Some("create"))
                | (
                    "chat_order",
                    Some("create" | "reassign" | "move" | "priority")
                )
        )
}

pub(in crate::store::work::personal) fn decide(
    turn: &Value,
    appointment: &Value,
    name: &str,
    uid: &str,
) -> Result<Route> {
    let instruction = intent::split_quoted_spans(field(turn, "prompt")?).0;
    authority::route(turn, appointment, name, uid, &instruction, now_ms())
        .map_err(|why| Error::Conflict(why.into()))
}

pub(in crate::store::work::personal) fn binding(
    db: &Connection,
    route: Route,
    target: &Value,
    b: &Board,
    appointment: &Value,
) -> Result<Value> {
    let leader = b.leader.as_deref();
    let mut choice = match route {
        Route::Manager | Route::ManagerChat => {
            let agent = field(appointment, "agent")?;
            let identity = address::person(db, agent)?.address.identity;
            json!({"source":if route==Route::Manager{"manager"}else{"manager_chat"},
                "manager":{"agent":agent,"identity":identity,"epoch":appointment["epoch"]},
                "dispatcher":agent})
        }
        Route::Leader => json!({"source":"leader","dispatcher":leader}),
    };
    choice["target"] = target.clone();
    if let Some(id) = leader {
        choice["leader"] = json!({"agent":id,"appointment":b.appointments.get(id),
            "identity":address::person(db,id)?.address.identity});
    }
    Ok(choice)
}

// Only trust a picker label if both its ID and the displayed fields
// match the current roster. Bare selectors still use select_for_turn.
fn owner_selector<'a>(roster: &[Value], value: &'a str) -> Option<&'a str> {
    let value = value.trim();
    let Some((prefix, tag)) = value.rsplit_once('#') else {
        return Some(value);
    };
    let (id, suffix) = tag
        .split_once(" · ")
        .map_or((tag, None), |(id, label)| (id, Some(label)));
    if id.is_empty()
        || !id.bytes().all(|c| c.is_ascii_digit())
        || (prefix.is_empty() && suffix.is_none())
    {
        return Some(value);
    }
    let live = roster.iter().find(|p| p["id"] == id)?;
    let matches = if prefix.is_empty() {
        suffix.is_some_and(|name| live["name"] == name)
    } else {
        live["name"] == prefix.trim_end() && suffix.is_none_or(|role| live["role"] == role)
    };
    matches.then_some(id)
}

/// Resolve both the human name and the proposed selector against the same
/// authenticated project roster. A manager may choose a member only when
/// the user has not already selected one.
pub(super) fn owner(
    call: &Call<'_>,
    name: &str,
    uid: &str,
    b: &Board,
    previous: Option<&str>,
) -> PlanCheck<Option<Value>> {
    let roster = assignment::roster(call.db, Some(b))?;
    let text = intent::split_quoted_spans(field(call.turn, "prompt")?)
        .0
        .to_lowercase();
    let names = roster
        .iter()
        .filter(|v| v["role"] == "member" && v["id"].as_str() != previous)
        .filter(|v| {
            ["id", "name"]
                .iter()
                .filter_map(|k| v[*k].as_str())
                .any(|token| {
                    !token.trim().is_empty() && intent::contains_target_token(&text, token)
                })
        })
        .collect::<Vec<_>>();
    let requested = if let Some(value) = call.args["owner"].as_str() {
        // The picker may supply “Name #id”. Verify the immutable identity
        // against the full roster before checking subtask eligibility.
        let Some(selector) = owner_selector(&roster, value) else {
            return Ok(Err(Preview::Unavailable("assignment_changed")));
        };
        match assignment::select_for_turn(call.db, call.turn, &roster, selector, Some((name, uid)))?
        {
            Ok((selected, None)) if selected["role"] == "leader" => {
                return Ok(Err(Preview::Unavailable("subtask_owner_cannot_be_leader")))
            }
            Ok((selected, None)) if selected["id"].as_str() == previous => {
                return Ok(Err(Preview::Unavailable("already_assigned_to_owner")))
            }
            Ok((selected, None)) => Some(selected),
            Ok(_) => return Ok(Err(Preview::Unavailable("assignment_changed"))),
            Err(clarify) => return Ok(Err(clarify)),
        }
    } else {
        None
    };
    match names.as_slice() {
        [] => Ok(Ok(requested)),
        [person]
            if requested
                .as_ref()
                .is_none_or(|v| v["identity"] == person["identity"]) =>
        {
            Ok(Ok(Some((*person).clone())))
        }
        [_] => Ok(Err(Preview::Unavailable("owner_outside_user_instruction"))),
        _ => Ok(Err(clarify(
            "Which team member? · 请选择项目成员",
            names
                .iter()
                .map(|p| {
                    format!(
                        "#{} · {}",
                        p["id"].as_str().unwrap_or_default(),
                        p["name"].as_str().unwrap_or_default()
                    )
                })
                .collect(),
        )?)),
    }
}

pub(in crate::store::work::personal::requests::plans) fn annotate(
    db: &Connection,
    effect: &mut Value,
) -> Result<()> {
    if !matches!(
        effect["kind"].as_str(),
        Some("staffing" | "assignment" | "person" | "order" | "goal")
    ) || gate(effect)
    {
        return Ok(());
    }
    let people = if let Some(name) = effect["target"]["project"].as_str() {
        let p = Store::query_project(db, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let b = Board::load(db, &p)?;
        if b.enabled {
            assignment::roster(db, Some(&b))?
        } else {
            assignment::resident_roster(db, &p)?
        }
    } else {
        Vec::new()
    };
    let diff = personnel::changes(effect, &people);
    if !diff.is_empty() {
        effect["personnel_changes"] = json!(diff);
    }
    Ok(())
}

/// These plans issue only the authenticated human's routine instruction.
/// Other operations and every change to the roster require their own review.
pub(super) fn routine(db: &Connection, turn: &Value, plan: &Value) -> Result<bool> {
    if !plan["personnel_changes"].is_null()
        || !plan["grant"].is_null()
        || plan["reference_diff"].is_object()
        || plan["reference_diffs"].is_array()
    {
        return Ok(false);
    }
    let ordinary = match plan["kind"].as_str() {
        Some("goal") => {
            plan["action"] == "create" && !matches!(plan["dispatch"].as_str(), Some("run"))
        }
        Some("coordination") => plan["action"] == "move" && plan["review"]["runnable"] == true,
        Some("order") => matches!(
            plan["action"].as_str(),
            Some("create" | "reassign" | "move" | "priority")
        ),
        _ => false,
    };
    if !ordinary {
        return Ok(false);
    }
    if let Some(authorized) = report::authority(db, turn, plan)? {
        return Ok(authorized);
    }
    let name = field(&plan["target"], "project")?;
    let uid = field(&plan["target"], "instance")?;
    let goal = plan["kind"] == "goal";
    let delegated = if plan["kind"] == "coordination" {
        intent::delegated_change(turn, "order")
    } else {
        intent::delegated_plan(turn, plan)
    };
    Ok(delegated
        && ((turn["to"]["role"] == "leader"
            && turn["to"]["instance"] == uid
            && plan["coordination"]["binding"]["source"] == "leader")
            || named_project(db, turn, name)?
            || goal && only_investigation(db, turn, name)?))
}

/// A direct hand-off can be claimed by this server-side decision only.
/// Model arguments never provide an office, permission or dispatcher.
pub(in crate::store::work::personal) fn direct_decision(
    db: &Connection,
    turn: &Value,
    r: &Value,
) -> Result<Option<Value>> {
    let effect = &r["effect"];
    let binding = &effect["coordination"]["binding"];
    let Some(source) = binding["source"]
        .as_str()
        .filter(|s| matches!(*s, "leader" | "manager_chat"))
    else {
        return Ok(None);
    };
    if r["session"] != turn["session"]
        || r["turn"] != turn["request_id"]
        || !routine(db, turn, effect)?
    {
        return Ok(None);
    }
    let name = field(&effect["target"], "project")?;
    let uid = field(&effect["target"], "instance")?;
    let m = director::appointment(db)?;
    let route = decide(turn, &m, name, uid)?;
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(db, &p)?;
    let target = json!({"project":name,"instance":knowledge::uid(db,name)?,"version":b.version});
    if self::binding(db, route, &target, &b, &m)? != *binding || p.status != "active" {
        return conflict("dispatch_context_changed");
    }
    Ok(Some(
        json!({"decision":"dispatch","source":source,"agent":binding["dispatcher"],
        "instance":uid,"issuer":"0","epoch":binding["manager"]["epoch"]}),
    ))
}

/// A board mutation changes the volatile targeting token of a Leader role.
/// Rebind only the turn that just committed it, after checking the same
/// directory identity and appointment on the same project instance.
pub(in crate::store::work::personal::requests::plans) fn refresh_leader(
    db: &Connection,
    r: &Value,
) -> Result<()> {
    if r["decision"]["source"] != "leader" {
        return Ok(());
    }
    let key = field(r, "turn")?;
    let turn = receipt(db, key)?;
    if turn["to"]["role"] != "leader" {
        return Ok(());
    }
    let target = &r["effect"]["target"];
    let name = field(target, "project")?;
    let leader = &r["effect"]["coordination"]["binding"]["leader"];
    let fresh = address::role(db, "0", "leader", Some(name))?.address;
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(db, &p)?;
    if turn["to"]["identity"] != fresh.identity
        || leader["identity"] != fresh.identity
        || turn["to"]["instance"] != target["instance"]
        || target["instance"] != knowledge::uid(db, name)?
        || leader["appointment"] != json!(b.appointments.get(&fresh.id))
    {
        return conflict("contact_changed");
    }
    db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.to',json(?)) WHERE request_id=?",
        params![json!(fresh).to_string(), key],
    )?;
    Ok(())
}
