//! The legacy workbench can review several contacts at once. Preserve its
//! explicit second review for membership and keep issuance resumable if
//! a client disconnects before the final receipt is read.
use super::*;

fn key(uid: &str, plan: &Value) -> Result<String> {
    Ok(format!("manual:{uid}:{}", field(plan, "agent")?))
}

fn completed(db: &Connection, uid: &str, plan: &Value) -> Result<BTreeMap<String, Value>> {
    let mut q = db.prepare("SELECT step,body FROM chat_plan_steps WHERE request=?")?;
    let row = q.query_map([key(uid, plan)?], |r| {
        Ok((r.get(0)?, stored_json(r.get(1)?)?))
    })?;
    Ok(row.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn preview(db: &Connection, uid: &str, plan: &Value) -> Result<Value> {
    fields(plan, &["kind", "agent", "name", "count"])?;
    let first = field(plan, "agent")?;
    validate_ai_agent_id(first)?;
    let n = usize::try_from(integer(
        plan.get("count"),
        1,
        i64::MAX,
        "invalid_team_size",
    )?)
    .map_err(|_| Error::Request("invalid_team_size".into()))?;
    // Drafts travel as a single bounded message. Reject impossible messages
    // before generating names or allocating from an untrusted number.
    let empty_row = r#"{"id":"","name":"","generated":true}"#;
    if n > crate::secretary::MAX_DRAFT_BYTES / empty_row.len() {
        return invalid("draft_too_large");
    }
    let custom = plan.get("name").map(|_| field(plan, "name")).transpose()?;
    let issued = completed(db, uid, plan)?;
    let mut used = people::matches(db, "")?
        .iter()
        .filter(|p| !issued.contains_key(p["id"].as_str().unwrap_or_default()))
        .filter_map(|p| p["display_name"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let mut members = Vec::new();
    for index in 0..n {
        let seed =
            u64::from_str_radix(&sha256_hex(&format!("{uid}:{first}:{index}"))[..12], 16).unwrap();
        let id = if index == 0 {
            first.to_owned()
        } else {
            (seed + 1).to_string()
        };
        let name = if let Some(s) = custom.filter(|_| index == 0) {
            s.trim().to_owned()
        } else {
            people::suggest(&used, seed as usize)
        };
        if name.is_empty() || name.chars().any(people::unsafe_char) {
            return invalid("invalid_agent_name");
        }
        if let Some(item) = issued.get(&id) {
            let contact = address::person(db, &id)?;
            if item["identity"] != contact.address.identity
                || contact.name != name
                || &item["plan"] != plan
            {
                return conflict("issued_person_changed");
            }
        } else {
            Store::check_new_agent(db, &id, &name)?
        }
        used.push(name.clone());
        members.push(json!({"id":id,"name":name,"generated":index!=0 || custom.is_none()}))
    }
    Ok(json!({"kind":"people","people":members,"on_team":false}))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    uid: &str,
    r: &Value,
    mut effect: Value,
) -> Result<ControlOutcome> {
    let input = &r["input"];
    let plan = &input["plan"];
    let issued = completed(tx, uid, plan)?;
    let digest = sha256_hex(&input.to_string());
    let mut people = rows(&effect["people"]).to_vec();
    for p in &mut people {
        let id = field(p, "id")?;
        if let Some(item) = issued.get(id) {
            if item["digest"] != digest {
                return conflict("staffing_request_changed");
            }
            p["identity"] = item["identity"].clone();
            continue;
        }
        if r["phase"] != "issue" {
            return Ok(ControlOutcome::plain(
                json!({"issue":{"id":id,"name":p["name"]}}),
            ));
        }
        if r["issue_id"] != id {
            return conflict("unexpected_issuance");
        }
        let agent = Store::insert_agent_record(
            tx,
            id,
            field(p, "name")?,
            field(r, "token_hash")?,
            field(r, "credentials_path")?,
        )?;
        if p["name"] != agent.display_name {
            return conflict("proposed_name_changed");
        }
        if p["generated"] == true {
            tx.execute(
                "UPDATE person_profiles SET origin='generated' WHERE agent=?",
                [id],
            )?;
        }
        let step = json!({"digest":digest,"plan":plan,"identity":agent.identity});
        tx.execute(
            "INSERT INTO chat_plan_steps VALUES(?,?,?,?)",
            params![key(uid, plan)?, id, step.to_string(), now_ms()],
        )?;
        return Ok(ControlOutcome::plain(json!(agent)));
    }
    if r["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    effect["people"] = json!(people);
    record(tx, uid, input, &effect)?;
    Ok(ControlOutcome::plain(effect))
}
