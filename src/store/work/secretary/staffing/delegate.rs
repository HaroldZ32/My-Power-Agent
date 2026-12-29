//! A local, reviewed mandate to recommend idle workers. The manager receives
//! a closed candidate list and can only return a subset of its IDs.
use super::*;
mod dispatch;
pub(in crate::store::work) use dispatch::admit;
pub(in crate::store::work::secretary) use dispatch::{check, dispatch};

pub(in crate::store) fn initialize_delegation(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "staffing_delegations")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE staffing_delegations(
      uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
      id TEXT PRIMARY KEY,state TEXT NOT NULL,expires_ms INTEGER NOT NULL,
      body TEXT NOT NULL,created_ms INTEGER NOT NULL);
      CREATE UNIQUE INDEX one_staffing_delegation ON staffing_delegations(uid) WHERE state='active';
      CREATE INDEX staffing_terms ON staffing_delegations(uid,created_ms);
      CREATE TABLE staffing_decisions(
      uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
      need_id TEXT NOT NULL,delegation_id TEXT NOT NULL REFERENCES staffing_delegations(id) ON DELETE CASCADE,
      state TEXT NOT NULL,body TEXT NOT NULL,created_ms INTEGER NOT NULL,PRIMARY KEY(uid,need_id));
      CREATE INDEX staffing_pending ON staffing_decisions(state,created_ms);
      CREATE INDEX staffing_audit ON staffing_decisions(uid,created_ms);")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::DELEGATION_WRITER],
    )?;
    tx.commit()
}

fn save(db: &Connection, d: &Value) -> Result<()> {
    if db.execute(
        "UPDATE staffing_delegations SET state=?,body=? WHERE id=? AND uid=? AND state='active'",
        params![
            field(d, "state")?,
            d.to_string(),
            field(d, "delegation_id")?,
            field(d, "instance")?
        ],
    )? != 1
    {
        return conflict("delegation_not_active");
    }
    Ok(())
}

fn close(db: &Connection, d: &mut Value, state: &str) -> Result<()> {
    d["state"] = json!(state);
    d["closed_ms"] = json!(now_ms());
    save(db, d)?;
    db.execute(
        "UPDATE staffing_decisions SET state='manual',
        body=json_set(body,'$.state','manual','$.reason',?1,'$.closed_ms',?2)
        WHERE delegation_id=?3 AND state IN ('pending','unknown')",
        params![state, now_ms(), field(d, "delegation_id")?],
    )?;
    Ok(())
}

// The manager epoch is global. Close every live mandate in the same
// transaction, including same-agent renewals and pending replies.
pub(in crate::store::work) fn retire_delegations(db: &Connection) -> Result<()> {
    let mut q = db.prepare("SELECT body FROM staffing_delegations WHERE state='active'")?;
    let rows = q
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for raw in rows {
        close(db, &mut decode(raw)?, "appointment_changed")?;
    }
    Ok(())
}

// Check during the transfer itself. A later transfer back to the original
// seat must not revive the term or any outstanding manager request.
pub(in crate::store::work) fn reconcile_delegation(
    db: &Connection,
    uid: &str,
    b: &Board,
) -> Result<()> {
    active(db, uid, b).map(drop)
}

// Never look up a replacement by project name, model name or manager ID.
// Even a reappointment of the same person advances the epoch.
fn active(db: &Connection, uid: &str, b: &Board) -> Result<Option<Value>> {
    current_mandate(db, uid, b, true)
}

fn current_mandate(
    db: &Connection,
    uid: &str,
    b: &Board,
    retire_stale: bool,
) -> Result<Option<Value>> {
    let Some((raw, deadline)) = db
        .query_row(
            "SELECT body,expires_ms FROM staffing_delegations WHERE uid=? AND state='active'",
            [uid],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let mut d: Value = decode(raw)?;
    let appointment = director::appointment(db)?;
    let project = field(&d, "project")?;
    let version: i64 = db.query_row(
        "SELECT version FROM secretary_service WHERE slot=1",
        [],
        |r| r.get(0),
    )?;
    let reason = if !director::authority::nomination_in_term(&d, deadline, now_ms()) {
        "expired"
    } else if appointment["agent"] != d["agent"]
        || appointment["epoch"] != d["epoch"]
        || appointment["policy"]["projects"][project] != uid
        || !matches!(appointment["policy"]["level"].as_u64(), Some(1 | 2))
        || !director::authority::in_term(&appointment["policy"], now_ms())
    {
        "appointment_changed"
    } else if d["policy_version"] != version {
        "manager_configuration_changed"
    } else if d["leader"] != json!(b.leader)
        || d["leader_appointment"] != json!(b.appointments.get(field(&d, "leader")?))
    {
        "leader_changed"
    } else {
        return Ok(Some(director::authority::recommendation(d)));
    };
    if retire_stale {
        close(db, &mut d, reason)?;
    }
    Ok(None)
}

impl Review<'_> {
    pub(super) fn delegation(&self, b: &Board, plan: &Value) -> Result<Value> {
        let present = active(self.tx, self.uid, b)?;
        if plan["kind"] == "delegate.stop" {
            fields(plan, &["kind", "delegation_id"])?;
            let Some(d) = present.filter(|d| d["delegation_id"] == plan["delegation_id"]) else {
                return conflict("delegation_not_active");
            };
            return Ok(
                json!({"kind":"delegate.stop","delegation_id":d["delegation_id"],"agent":d["agent"],"epoch":d["epoch"],"review_required":true}),
            );
        }
        fields(plan, &["kind", "agent", "epoch", "roles", "pool"])?;
        if present.is_some() {
            return conflict("stop_staffing_delegation_first");
        }
        let manager = self.manager_info()?;
        if manager["available"] != true
            || manager["agent"] != plan["agent"]
            || manager["epoch"] != plan["epoch"]
        {
            return conflict("manager_not_authorized");
        }
        let Some(leader) = &b.leader else {
            return conflict("missing_leader");
        };
        let requests = rows(&plan["pool"]);
        if requests.is_empty() {
            return invalid("invalid_delegation_pool");
        }
        let mut roles = BTreeSet::new();
        for item in rows(&plan["roles"]) {
            let role = item.as_str().unwrap_or_default();
            if !matches!(
                role,
                "member" | "developer" | "reviewer" | "tester" | "documentation"
            ) || !roles.insert(role)
            {
                return invalid("invalid_delegation_role");
            }
        }
        if roles.is_empty() {
            return invalid("invalid_delegation_role");
        }
        for entry in requests {
            fields(entry, &["agent", "harness", "profile_id", "revision"])?;
            let row = person(&self.availability, field(entry, "agent")?)?;
            if row["availability"] != "idle" || row["eligible"] != true {
                return conflict("only_idle_workers_may_be_delegated");
            }
        }
        let review = self.team(&mut b.clone(), &json!({"kind":"team","add":requests}))?;
        let pool: Vec<_> = rows(&review["team"])
            .iter()
            .filter(|item| item["on_team"] == false)
            .map(|item| {
                json!({"agent":item["id"],"identity":item["identity"],"name":item["name"],
                "runtime":item["runtime"],"origin":item["source"],"observation":item["review"],
                "catalog_revision":item["observed"]["catalog_revision"]})
            })
            .collect();
        Ok(
            json!({"kind":"delegate","agent":manager["agent"],"epoch":manager["epoch"],"manager_runtime":manager["host"],
            "leader":leader,"leader_appointment":b.appointments.get(leader),"roles":roles,"pool":pool,
            "review_required":true}),
        )
    }
}

pub(super) fn commit(
    tx: &Transaction<'_>,
    input: &Value,
    mut effect: Value,
) -> Result<ControlOutcome> {
    let uid = field(input, "expected_instance")?;
    if effect["kind"] == "delegate" {
        effect["delegation_id"] = json!(format!("SD-{}", mint_random_hex(12)?));
        effect["state"] = json!("active");
        effect["approved_by"] = json!("0");
        effect["created_ms"] = json!(now_ms());
        tx.execute(
            "INSERT INTO staffing_delegations VALUES(?,?,'active',?,?,?)",
            params![
                uid,
                field(&effect, "delegation_id")?,
                0, // Previous writers require a non-null column. See nomination_in_term.
                effect.to_string(),
                effect["created_ms"].as_i64()
            ],
        )?;
    } else {
        let id = field(&effect, "delegation_id")?;
        let mut d: Value = decode(tx.query_row(
            "SELECT body FROM staffing_delegations WHERE uid=? AND id=? AND state='active'",
            params![uid, id],
            |r| r.get(0),
        )?)?;
        d["stopped_by"] = json!("0");
        d["stop_request_id"] = input["request_id"].clone();
        close(tx, &mut d, "revoked")?;
        effect["state"] = json!("revoked");
    }
    record(tx, uid, input, &effect)?;
    let mut outcome = ControlOutcome::plain(effect);
    outcome.events.push(StoreEvent {
        kind: "secretary_changed".into(),
        project_name: field(input, "project")?.into(),
        agent_id: None,
        payload: json!({}),
    });
    Ok(outcome)
}

pub(super) fn ledger(
    tx: &Connection,
    p: &ProjectRecord,
    uid: &str,
    service: &Service,
    input: &Value,
) -> Result<Value> {
    let board = Board::load(tx, p)?;
    let current = active(tx, uid, &board)?;
    let page = match input.get("offset") {
        Some(n) => integer(Some(n), 0, i64::MAX, "invalid_offset")?,
        None => 0,
    };
    let query = |sql: &str| -> Result<Vec<Value>> {
        let mut stmt = tx.prepare(sql)?;
        let mut recs = stmt.query(params![uid, page])?;
        let mut out = vec![];
        while let Some(row) = recs.next()? {
            let mut v = decode::<Value>(row.get(0)?)?;
            if let Some(item) = v.as_object_mut() {
                item.remove("context");
            }
            if v["state"] == "active" {
                v = director::authority::recommendation(v);
            }
            out.push(v);
        }
        Ok(out)
    };
    let history=query("SELECT body FROM staffing_delegations WHERE uid=? ORDER BY created_ms DESC,rowid DESC LIMIT 20 OFFSET ?")?;
    let decisions=query("SELECT body FROM staffing_decisions WHERE uid=? ORDER BY created_ms DESC,rowid DESC LIMIT 20 OFFSET ?")?;
    Ok(
        json!({"instance":uid,"policy_version":service.version,"project":p.name,"active":current,"offset":page,"history":history,"decisions":decisions}),
    )
}

/// Restrict nominations to the current delegation, the exact approved
/// identities and an idle, still valid seat. No other profiles are exported.
pub(in crate::store::work) fn nomination_pool(
    db: &Connection,
    uid: &str,
    board: &Board,
    manager: &Value,
) -> Result<Vec<Value>> {
    let Some(d) = current_mandate(db, uid, board, false)? else {
        return Ok(Vec::new());
    };
    if d["agent"] != manager["agent"] || d["epoch"] != manager["epoch"] {
        return conflict("outside_delegation");
    }
    let report = availability::snapshot(
        db,
        &json!({"project":d["project"],"expected_instance":uid}),
        None,
    )?;
    let mut people = dispatch::candidates(db, &d, None, &report)?;
    for person in &mut people {
        let approved = rows(&d["pool"])
            .iter()
            .find(|a| a["agent"] == person["id"])
            .ok_or_else(|| Error::Conflict("outside_delegation".into()))?;
        person["identity"] = approved["identity"].clone();
        person["candidate_ref"] = json!(sha256_hex(
            &json!([uid, d["delegation_id"], manager["epoch"], approved]).to_string()
        ));
    }
    Ok(people)
}
