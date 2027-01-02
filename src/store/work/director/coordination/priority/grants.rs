//! A user reviews a fixed pair of project instances and one shared worker.
//! This permits no assignment, execution, data transfer or manager call.
use super::*;

const STRATEGY: &str = "shared_heads_once";

pub(super) fn scope(db: &Connection, m: &Value, owner: &str, instances: &Value) -> Result<Value> {
    if m["policy"]["level"] != 2 || !authority::in_term(&m["policy"], now_ms()) {
        return conflict("manager_not_authorized");
    }
    let mut ids: Vec<String> = serde_json::from_value(instances.clone())
        .map_err(|_| Error::Request("invalid_priority_pair".into()))?;
    if ids.len() != 2 || ids[0] == ids[1] {
        return invalid("invalid_priority_pair");
    }
    ids.sort_unstable();
    let manager = address::person(db, field(m, "agent")?)?;
    let worker = address::person(db, owner)?;
    let (version, seat) = roles::service_seat(db, "manager")?;
    let mut projects = Vec::new();
    for uid in &ids {
        let name: String = db
            .query_row(
                "SELECT project FROM project_instances WHERE uid=?",
                [uid],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::Conflict("stale_project_instance".into()))?;
        let p = Store::query_project(db, &name)?
            .ok_or_else(|| Error::Conflict("stale_project_instance".into()))?;
        check_scope(db, &m["policy"], &p)?;
        let b = Board::load(db, &p)?;
        let Some(leader) = b.leader.as_ref() else {
            return conflict("missing_leader");
        };
        if p.status != "active"
            || !b.enabled
            || b.dispatch.paused()
            || migration_pending(db, &name)?
            || !b.appointments.contains_key(owner)
            || !b.appointments.contains_key(leader)
            || !b.seats.contains_key(owner)
            || !b.seats.contains_key(leader)
        {
            return conflict("priority_requires_current_seats");
        }
        projects.push(json!({"project":name,"instance":uid,
            "appointment":b.appointments[owner],"leader":leader,"leader_term":b.appointments[leader],
            "seat_stamp":sha256_hex(&json!([b.seats[owner],b.seats[leader]]).to_string())}));
    }
    Ok(
        json!({"strategy":STRATEGY,"claims":1,"epoch":m["epoch"],"manager":m["agent"],
        "manager_identity":manager.address.identity,"manager_version":version,
        "manager_seat":sha256_hex(&json!(seat).to_string()),
        "owner":owner,"identity":worker.address.identity,"instances":ids,"projects":projects}),
    )
}

pub(super) fn current(db: &Connection, m: &Value, prior: &Value) -> Result<bool> {
    Ok(
        optional(scope(db, m, field(prior, "owner")?, &prior["instances"]))?.as_ref()
            == Some(prior),
    )
}

fn fields(request: &Value, allowed: &[&str]) -> Result<()> {
    if request
        .as_object()
        .is_none_or(|v| v.len() != allowed.len() + 1 || allowed.iter().any(|k| !v.contains_key(*k)))
    {
        return invalid("invalid_priority_request");
    }
    Ok(())
}

fn show(db: &Connection, m: &Value, id: &str) -> Result<Value> {
    let Some((scope, created, expires, active)) = db
        .query_row(
            "SELECT scope,created_ms,expires_ms,active FROM temp.claim_permissions WHERE id=?",
            [id],
            |r| {
                Ok((
                    stored_json(r.get(0)?)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return not_found("unknown_claim_permission");
    };
    let now = now_ms();
    let status = if now >= expires || now < created {
        "expired"
    } else if !current(db, m, &scope)? {
        "stale"
    } else if active {
        "active"
    } else {
        "preview"
    };
    Ok(
        json!({"status":status,"review_id":id,"scope":scope,"expires_ms":expires,
        "effect":"manager_may_prefer_either_new_head_once","restart":"expires",
        "revoke":{"action":"coordination.priority.revoke","review_id":id}}),
    )
}

pub(in crate::store::work::director::coordination) fn handle(
    tx: &Transaction<'_>,
    m: &Value,
    r: &Value,
) -> Result<ControlOutcome> {
    let response = match field(r, "action")? {
        "coordination.priority.preview" => {
            fields(
                r,
                &["owner", "epoch", "instances", "strategy", "expires_ms"],
            )?;
            if r["epoch"] != m["epoch"] || r["strategy"] != STRATEGY {
                return invalid("invalid_priority_scope");
            }
            let owner = field(r, "owner")?;
            let scope = scope(tx, m, owner, &r["instances"])?;
            let now = now_ms();
            let until = m["policy"]["expires_ms"].as_i64().unwrap_or(i64::MAX);
            let expires = integer(
                r.get("expires_ms"),
                now.saturating_add(1),
                until,
                "invalid_expiry",
            )?;
            let id = mint_random_hex(16)?;
            // A preview cannot evict a live grant. Replacing a preview
            // invalidates the prior confirmation, including on retry.
            if tx.execute(
                "INSERT INTO temp.claim_permissions VALUES(?,?,?,?,?,0)
                ON CONFLICT(owner) DO UPDATE SET id=excluded.id,scope=excluded.scope,
                    created_ms=excluded.created_ms,expires_ms=excluded.expires_ms WHERE active=0",
                params![owner, id, scope.to_string(), now, expires],
            )? != 1
            {
                return conflict("revoke_previous_priority_first");
            }
            show(tx, m, &id)?
        }
        "coordination.priority.list" => {
            fields(r, &[])?;
            let mut st =
                tx.prepare("SELECT id,active FROM temp.claim_permissions ORDER BY owner")?;
            let mut rows = Vec::new();
            let mut entries = st.query([])?;
            while let Some(row) = entries.next()? {
                let review = show(tx, m, &row.get::<_, String>(0)?)?;
                // Keep confirmed grants revocable even after expiry. An
                // abandoned preview is useful only while still confirmable.
                if row.get::<_, bool>(1)? || review["status"] == "preview" {
                    rows.push(review);
                }
            }
            let until = m["policy"]["expires_ms"].as_i64().unwrap_or(i64::MAX);
            json!({"items":rows,"offer_until_ms":until.min(now_ms().saturating_add(15 * 60_000))})
        }
        "coordination.priority.grant" => {
            fields(r, &["review_id"])?;
            let id = field(r, "review_id")?;
            let mut review = show(tx, m, id)?;
            if review["status"] == "active" {
                return Ok(ControlOutcome::plain(review));
            }
            if review["status"] != "preview"
                || tx.execute(
                    "UPDATE temp.claim_permissions SET active=1 WHERE id=?1 AND active=0
                   AND created_ms<=?2 AND ?2<expires_ms",
                    params![id, now_ms()],
                )? != 1
            {
                return conflict("stale_claim_permission");
            }
            // The manager may have reserved or submitted the review first.
            tx.execute(
                "UPDATE temp.claim_preferences SET permission_id=?1
                 WHERE permission_id IS NULL AND (owner,scope)=(
                   SELECT owner,scope FROM temp.claim_permissions WHERE id=?1)",
                [id],
            )?;
            review["status"] = json!("active");
            // Wake scheduling without publishing the pair on either project.
            return Ok(changed(
                field(&review["scope"]["projects"][0], "project")?,
                review.clone(),
            ));
        }
        "coordination.priority.revoke" => {
            fields(r, &["review_id"])?;
            let id = field(r, "review_id")?;
            // The foreign key retires only tickets bound to this grant,
            // even if the manager or projects are gone.
            let removed = tx.execute("DELETE FROM temp.claim_permissions WHERE id=?", [id])?;
            json!({"status":if removed==1 {"revoked"} else {"inactive"},"review_id":id})
        }
        _ => return invalid("invalid_priority_request"),
    };
    Ok(ControlOutcome::plain(response))
}

pub(in crate::store::work::director::coordination) fn consume(
    db: &Connection,
    id: &str,
) -> Result<bool> {
    Ok(db.execute(
        "DELETE FROM temp.claim_permissions WHERE id=?1 AND active=1
           AND created_ms<=?2 AND ?2<expires_ms",
        params![id, now_ms()],
    )? == 1)
}
