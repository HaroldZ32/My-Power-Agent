//! Recompute actionability from live state, keeping the original event references.
use super::*;

fn matter(db: &Connection, row: &Value) -> Result<Value> {
    Ok(db.query_row("SELECT revision,state,waiting_for,goal,next_action,order_id,updated_ms
        FROM secretary_matters WHERE uid=? AND id=? AND id NOT GLOB 'IQ-*'",
        params![row["instance"].as_str(),row["object"].as_str()],
        |r|Ok(json!({"version":r.get::<_,i64>(0)?,"phase":r.get::<_,String>(1)?,
        "actor":r.get::<_,Option<String>>(2)?,"outcome":r.get::<_,String>(3)?.chars().take(200).collect::<String>(),
        "next":r.get::<_,String>(4)?.chars().take(160).collect::<String>(),
        "order_id":r.get::<_,Option<String>>(5)?,"updated_ms":r.get::<_,i64>(6)?})))
        .optional()?.unwrap_or_else(||json!({"phase":"unavailable"})))
}

fn annotate_order(row: &mut Value, card: Option<&Value>) {
    let Some(card) = card else {
        row["current"] = json!({"phase":"unavailable"});
        return;
    };
    let closed = matches!(card["phase"].as_str(), Some("cancelled" | "accepted"));
    row["category"] = json!(if closed {
        "complete"
    } else if card["decision"] == true {
        "decision"
    } else {
        "progress"
    });
    // The source version remains the latest change *during the window*.
    row["changed_since"] = json!(card["version"] != row["version"]);
    row["current"] = card.clone();
}

pub(super) fn annotate(db: &Connection, rows: &mut [Value]) -> Result<()> {
    let mut projects = BTreeMap::<(String, String), BTreeSet<String>>::new();
    for row in rows.iter_mut() {
        row["category"] = json!("progress");
        match field(row, "kind")? {
            "order" => {
                let key = (
                    field(row, "project")?.to_owned(),
                    field(row, "instance")?.to_owned(),
                );
                projects
                    .entry(key)
                    .or_default()
                    .insert(field(row, "object")?.to_owned());
            }
            "matter" => {
                let mut current = matter(db, row)?;
                let closed = matches!(current["phase"].as_str(), Some("done" | "cancelled"));
                if closed {
                    current["actor"] = Value::Null;
                    row["category"] = json!("complete");
                } else if current["phase"] == "waiting_user" {
                    row["category"] = json!("decision");
                    current["actor"] = json!("user");
                }
                row["changed_since"] = json!(
                    current["version"] != row["version"]
                        || current["updated_ms"].as_i64() > row["created_ms"].as_i64()
                );
                if !closed {
                    if let Some(id) = current["order_id"].as_str() {
                        projects
                            .entry((
                                field(row, "project")?.to_owned(),
                                field(row, "instance")?.to_owned(),
                            ))
                            .or_default()
                            .insert(id.to_owned());
                    }
                }
                row["current"] = current;
            }
            "report" => {
                // Do not copy the payload into the briefing, even for a report
                // later marked as read or moved out of the inbox.
                let q:Option<(String,String)>=db.query_row(
                    "SELECT id,status FROM human_questions WHERE submission_id=? AND project_name=?",
                    params![row["source"]["submission_id"].as_i64(),row["project"].as_str()],
                    |r|Ok((r.get(0)?,r.get(1)?))).optional()?;
                if let Some((id, status)) = q {
                    row["category"] = json!(if status == "pending" {
                        "decision"
                    } else {
                        "complete"
                    });
                    row["current"] = json!({"phase":if status=="pending"{"waiting_user"}else{"done"},
                        "question_id":id,"actor":if status=="pending"{"user"}else{""}});
                } else {
                    row["current"] = json!({"phase":"reported"});
                }
            }
            "unread" => row["category"] = json!("unread"),
            _ => return invalid("invalid_briefing_source"),
        }
    }
    if projects.is_empty() {
        return Ok(());
    }
    let people = overview::people(db)?;
    for ((name, uid), orders) in projects {
        let cards = overview::briefing_cards(db, &name, &uid, &orders, &people)?;
        for row in rows.iter_mut().filter(|row| row["instance"] == uid) {
            if row["kind"] == "order" {
                let card = cards.get(field(row, "object")?);
                annotate_order(row, card);
            } else if row["kind"] == "matter" && row["category"] != "complete" {
                let Some(card) = row["current"]["order_id"]
                    .as_str()
                    .and_then(|id| cards.get(id))
                else {
                    continue;
                };
                // The event consumer may still be catching up with a change to
                // a tracked order. Only the live order can require a decision.
                row["category"] = json!(if matches!(
                    card["phase"].as_str(),
                    Some("accepted" | "cancelled")
                ) {
                    "complete"
                } else {
                    "progress"
                });
                for key in ["actor", "actor_name", "phase", "next"] {
                    row["current"][key] = card[key].clone();
                }
            }
        }
    }
    Ok(())
}

// The command can only adopt the exact order from the displayed briefing.
// Keep reminders, activity and subsequent completion on the same matter.
pub(super) fn track(tx: &Transaction<'_>, service: &Service, r: &Value) -> Result<Value> {
    let id = field(r, "briefing_id")?;
    let event = integer(r.get("event_id"), 1, i64::MAX, "invalid_event_id")?;
    let uid = field(r, "expected_instance")?;
    let order = field(r, "order_id")?;
    let project = field(r, "project")?;
    let view = presence::view(tx, &json!({"briefing_id":id,"event_id":event}), None)?;
    let row = &view["items"][0];
    if row["instance"] != uid
        || row["project"] != project
        || row["kind"] != "order"
        || row["object"] != order
        || row["current"]["version"] != r["version"]
        || !r["version"].is_u64()
        || row["category"] == "complete"
    {
        return conflict("stale_briefing_item");
    }
    let key = sha256_hex(&json!(["briefing.track", id, event, uid, order]).to_string());
    let existing:Option<String>=tx.query_row(
        "SELECT id FROM secretary_matters WHERE uid=? AND order_id=? AND state NOT IN ('done','cancelled')
        ORDER BY updated_ms DESC,id LIMIT 1",params![uid,order],|r|r.get(0)).optional()?;
    let matter_id = if let Some(matter) = existing {
        matter
    } else {
        let response = continuity::request(
            tx,
            &json!({"action":"track","project":project,"request_id":key,
            "text":format!("跟进工单 {}",field(&row["current"],"outcome")?),"order_id":order}),
            &service.id,
        )?;
        field(&response, "matter_id")?.to_owned()
    };
    let current = continuity::recorded(tx, &matter_id)?;
    if matches!(current["state"].as_str(), Some("done" | "cancelled"))
        || current["instance"] != uid
        || current["order_id"] != order
    {
        return conflict("tracking_closed");
    }
    Ok(
        json!({"order_id":order,"matter_id":matter_id,"instance":uid,"project":project,"state":current["state"]}),
    )
}
