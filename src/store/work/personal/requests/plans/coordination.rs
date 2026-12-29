//! Present one live contention for an operator decision. The model cannot
//! choose a queue index, modify priority, appoint a manager or start a run.
use super::*;
use director::coordination::owner;

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let a = call.args;
    let op = field(a, "action")?;
    if op == "staff" {
        models::check_fields(a, &["action", "person", "project", "profile"])?;
    } else {
        models::check_fields(a, &["action", "person", "project"])?;
    }
    if !matches!(op, "move" | "wait" | "staff") {
        return invalid("unknown_coordination_action");
    }
    let project = if a.get("project").is_some() {
        let name = field(a, "project")?;
        let options = call.targets()?;
        if options.len() > 1 {
            return choices::project(&options);
        }
        let Some(item) = options.first() else {
            return Ok(Preview::Unavailable("project_not_found"));
        };
        Some(item["project"].as_str().unwrap_or(name).to_owned())
    } else {
        None
    };
    let page = owner::snapshot(call.db)?;
    let conflicts = entries(&page["conflicts"])
        .iter()
        .filter(|r| {
            project
                .as_deref()
                .is_none_or(|name| entries(&r["requests"]).iter().any(|i| i["project"] == name))
        })
        .collect::<Vec<_>>();
    let row = if a.get("person").is_some() {
        let mut ident_stmt = call
            .db
            .prepare_cached("SELECT identity FROM person_profiles WHERE agent=?1")?;
        let mut people = Vec::with_capacity(conflicts.len());
        for r in &conflicts {
            let aid = r["agent"].as_str().unwrap_or_default();
            let ident: Option<String> = ident_stmt.query_row([aid], |row| row.get(0)).optional()?;
            people.push(json!({"id":r["agent"],"identity":ident,"name":r["name"],"role":"shared"}));
        }
        let (person, _) = match assignment::select_for_turn(
            call.db,
            call.turn,
            &people,
            field(a, "person")?,
            None,
        )? {
            Ok(pair) => pair,
            Err(q) => return Ok(q),
        };
        conflicts
            .iter()
            .copied()
            .find(|r| r["agent"] == person["id"])
            .ok_or_else(|| Error::Conflict("coordination_changed".into()))?
    } else {
        match conflicts.as_slice() {
            [] => return Ok(Preview::Unavailable("no_competing_demand")),
            [row] => *row,
            _ => {
                let mut options = Vec::with_capacity(conflicts.len());
                for row in &conflicts {
                    let id = field(row, "agent")?;
                    let identity = address::person(call.db, id)?.address.identity;
                    options.push(json!({"field":"person","value":id,"identity":identity}));
                }
                return choices::pick(
                    "Which shared person? · 请选择争用成员",
                    conflicts
                        .iter()
                        .map(|r| Ok(format!("{} #{}", field(r, "name")?, field(r, "agent")?)))
                        .collect::<Result<_>>()?,
                    options,
                );
            }
        }
    };
    let mut review = owner::review(call.db, row, env)?;
    let c = &review["candidate"];
    let mut target = Value::Null;
    if op == "move" {
        if review["runnable"] != true
            || project
                .as_ref()
                .is_some_and(|name| c["project"] != name.as_str())
        {
            return Ok(Preview::Unavailable(
                "no_ready_alternative_in_selected_project",
            ));
        }
        let name = field(c, "project")?;
        target = json!({"project":name,"instance":review["boards"][name]["instance"]});
    }
    if op == "staff" {
        let Some(name) = project else {
            let projects = entries(&row["options"]["staff"]["projects"])
                .iter()
                .filter_map(Value::as_str)
                .map(|name| json!({"project":name,"instance":review["boards"][name]["instance"]}))
                .collect::<Vec<_>>();
            return choices::project(&projects);
        };
        let mut args = json!({"project":name,"mode":"fill","count":1});
        if a.get("profile").is_some() {
            args["profile"] = json!(field(a, "profile")?);
        }
        let staff = Call {
            db: call.db,
            turn: call.turn,
            args: &args,
            tool: call.tool,
            id: call.id.clone(),
        };
        return match staffing::preview(&staff, env, prior)? {
            Preview::Plan(mut e) => {
                e["coordination"] = review;
                Ok(Preview::Plan(e))
            }
            other => Ok(other),
        };
    }
    if let Some(name) = target["project"].as_str() {
        let p = Store::query_project(call.db, name)?
            .ok_or_else(|| Error::Conflict("project_changed".into()))?;
        let board = Board::load(call.db, &p)?;
        let seat = board
            .seats
            .get(field(c, "owner")?)
            .ok_or_else(|| Error::Conflict("person_changed".into()))?;
        review["account"] = json!(staffing::alias(env, &json!(seat)));
    }
    Ok(Preview::Plan(
        json!({"kind":"coordination","action":op,"target":target,"review":review}),
    ))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    let e = &r["effect"];
    if e["kind"] == "staffing" {
        return staffing::apply(tx, r, req);
    }
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    let v = &e["review"];
    let c = &v["candidate"];
    let moved = e["action"] == "move";
    let mut out = if moved {
        owner::advance(tx, v, &format!("chat-{id}"))?
    } else {
        ControlOutcome::plain(json!({"status":"waiting"}))
    };
    let mut result = json!({"kind":"coordination","status":out.value["status"],"action":e["action"],"agent":v["agent"],"priority_changed":false,"new_execution_authority":false});
    if moved {
        result["project"] = c["project"].clone();
        result["order"] = c["order"].clone();
        result["before"] = c["before"].clone();
        result["version"] = out.value["version"].clone();
    }
    let mut receipt = result.clone();
    receipt["name"] = v["name"].clone();
    receipt["instance"] = e["target"]["instance"].clone();
    receipt["review_id"] = v["review_id"].clone();
    register(tx, id, "coordination", &receipt)?;
    out.value = result;
    Ok(out)
}
