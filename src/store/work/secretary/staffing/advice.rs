//! Manager participation is optional. A recommendation is evidence for
//! another user review. It never becomes an administrative command.
use super::*;

fn current(db: &Connection, p: &ProjectRecord, epoch: &Value, agent: &Value) -> Result<Value> {
    let m = director::appointment(db)?;
    if &m["agent"] != agent || !agent.is_string() || &m["epoch"] != epoch {
        return conflict("appointment_changed");
    }
    director::check_scope(db, &m["policy"], p)?;
    Ok(m)
}

pub(in crate::store::work::secretary) fn check_dispatch(
    tx: &Connection,
    service: &Service,
    context: &Value,
) -> Result<Value> {
    let project = field(context, "project")?;
    let uid = knowledge::uid(tx, project)?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    current(tx, &p, &context["epoch"], &context["author"])?;
    let saved = receipt(tx, &uid, field(context, "request_id")?, None)?
        .ok_or_else(|| Error::Conflict("missing_advice".into()))?;
    if !intake_link::current(tx, &saved)?
        || saved["kind"] != "advice"
        || saved["status"] != "unknown"
        || context["instance"] != uid
        || context["policy_version"] != service.version
        || context["version"] != Board::load(tx, &p)?.version
        || p.status != "active"
    {
        return conflict("stale_staffing_advice");
    }
    Ok(json!({"eligible":true}))
}

impl Review<'_> {
    fn pool_observation(&self) -> String {
        // Service host probes are observations of the adviser, not changes
        // to the engineering candidates who were shown to that adviser.
        let people = rows(&self.availability["people"])
            .iter()
            .filter(|p| p["eligible"] == true)
            .map(|p| &p["review"])
            .collect::<Vec<_>>();
        sha256_hex(&json!(people).to_string())
    }

    pub(super) fn manager_info(&self) -> Result<Value> {
        let m = director::appointment(self.tx)?;
        let policy = &m["policy"];
        let valid = m["agent"].is_string()
            && policy["expires_ms"]
                .as_i64()
                .is_some_and(|until| until > now_ms());
        let authorized = valid && policy["projects"][&self.p.name] == self.uid;
        let host = roles::service_seat(self.tx, "manager").ok().map(|(_, s)| s);
        let configured = host
            .as_ref()
            .is_some_and(|s| self.installed.contains(&s.harness.as_str()));
        Ok(
            json!({"agent":m["agent"],"epoch":m["epoch"],"expires_ms":policy["expires_ms"],
            "level":policy["level"],"authorized":authorized,"extend":valid&&!authorized,
            "available":authorized&&configured,"host":host}),
        )
    }

    pub(super) fn extend_scope(&self, plan: &Value) -> Result<Value> {
        fields(plan, &["kind"])?;
        let info = self.manager_info()?;
        if info["extend"] != true {
            return conflict("no_manager_scope_to_extend");
        }
        let m = director::appointment(self.tx)?;
        let mut policy = m["policy"].clone();
        // This review adds a project, not paid access to a new audience.
        if let Some(fields) = policy.as_object_mut() {
            fields.remove("advice_calls");
            fields.remove("advice_per_matter");
            fields.remove("advice_used");
        }
        policy["projects"][&self.p.name] = json!(self.uid);
        Ok(
            json!({"kind":"manager_scope","agent":m["agent"],"previous_epoch":m["epoch"],
            "policy":policy,"invalidate_earlier_proposals":true,"recheck_meetings":true}),
        )
    }

    pub(super) fn advice(&self, b: &Board, plan: &Value) -> Result<Value> {
        fields(plan, &["kind", "harness", "count", "goal"])?;
        let manager = self.manager_info()?;
        if manager["available"] != true {
            return conflict("manager_unavailable_choose_manually");
        }
        current(self.tx, self.p, &manager["epoch"], &manager["agent"])?;
        let count = integer(plan.get("count"), 1, 16, "invalid_staffing_count")?;
        let h = models::harness(plan)?;
        let mut options = BTreeMap::<String, Value>::new();
        for role in ["leader", "member"] {
            if role == "leader" && b.leader.is_some() {
                continue;
            }
            let report = availability::snapshot(
                self.tx,
                &json!({"project":self.p.name,
                "expected_instance":self.uid,"harness":h,"role":role}),
                Some(self.installed),
            )?;
            for row in rows(&report["people"]) {
                if row["eligible"] != true || row["active"].as_u64().unwrap_or_default() > 0 {
                    continue;
                }
                let id = field(row, "id")?.to_owned();
                let entry = options.entry(id).or_insert_with(|| {
                    json!({
                    "id":row["id"],"name":row["display_name"],"availability":row["availability"],
                    "queued":row["queued"],"waiting":row["waiting"],"meetings":row["meetings"],
                    "blocked":row["blocked"],"leader":false,"member":false})
                });
                entry[role] = json!(true);
            }
        }
        if options.is_empty() {
            return conflict("staffing_no_candidates");
        }
        let context = json!({"project":self.p.name,"goal":field(plan,"goal")?,
            "need_leader":b.leader.is_none(),"members_needed":count,
            "candidates":options.into_values().take(64).collect::<Vec<_>>()});
        Ok(
            json!({"kind":"advice","agent":manager["agent"],"epoch":manager["epoch"],
            "expires_ms":manager["expires_ms"],"host":manager["host"],"harness":h,"context":context,
            "pool_observation":self.pool_observation(),"may_charge":true}),
        )
    }

    pub(super) fn consult(
        &self,
        tx: &Transaction<'_>,
        input: &Value,
        mut effect: Value,
    ) -> Result<ControlOutcome> {
        if effect["kind"] == "manager_scope" {
            let agent = field(&effect, "agent")?;
            if effect["policy"]["expires_ms"].as_i64().unwrap_or_default() <= now_ms()
                || Store::query_agent(tx, agent)?.is_none()
            {
                return conflict("manager_not_authorized");
            }
            let mut out = director::replace_appointment(tx, Some(agent), &effect["policy"])?;
            effect["epoch"] = out.value["epoch"].clone();
            record(tx, self.uid, input, &effect)?;
            out.value = effect;
            return Ok(out);
        }
        // Persist before leaving the transaction. Only this first return
        // carries dispatch. A reconnect may inspect but never resubmit it.
        effect["status"] = json!("unknown");
        effect["next"] = json!("choose");
        record(tx, self.uid, input, &effect)?;
        effect["dispatch"] = effect["context"].clone();
        Ok(ControlOutcome::plain(effect))
    }

    pub(super) fn adopt(&self, b: &mut Board, plan: &Value) -> Result<Value> {
        fields(plan, &["kind", "advice_id", "need_id"])?;
        let advice_id = field(plan, "advice_id")?;
        let Some(prior) = receipt(self.tx, self.uid, advice_id, None)? else {
            return conflict("missing_advice");
        };
        if !intake_link::current(self.tx, &prior)?
            || prior["kind"] != "advice"
            || prior["status"] != "done"
            || prior["version"] != b.version
            || prior["policy_version"] != self.service.version
            || prior["pool_observation"] != self.pool_observation()
        {
            return conflict("stale_staffing_advice");
        }
        current(self.tx, self.p, &prior["epoch"], &prior["agent"])?;
        let mut result = self.team(b, &prior["suggestion"])?;
        result["advice_id"] = json!(advice_id);
        result["manager"] = prior["agent"].clone();
        result["manager_epoch"] = prior["epoch"].clone();
        Ok(result)
    }
}

fn parse(effect: &Value, v: &Value) -> Result<Value> {
    fields(
        v,
        &["reason", "impact", "leader", "members", "alternatives"],
    )?;
    let context = &effect["context"];
    let mut seen = BTreeSet::new();
    let mut allowed = |id: &Value, role: &str| -> Result<()> {
        if !id.is_string()
            || !seen.insert(id.clone().to_string())
            || !rows(&context["candidates"])
                .iter()
                .any(|c| &c["id"] == id && (role == "either" || c[role] == true))
        {
            return invalid("invalid_manager_candidate");
        }
        Ok(())
    };
    let mut team = json!({"kind":"team"});
    let mut add = vec![];
    if context["need_leader"] == true {
        allowed(&v["leader"], "leader")?;
        team["leader"] = v["leader"].clone();
        add.push(json!({"agent":v["leader"],"harness":effect["harness"]}));
    } else if !v["leader"].is_null() {
        return invalid("manager_cannot_replace_leader");
    }
    let members = v["members"]
        .as_array()
        .ok_or_else(|| Error::Request("invalid_suggestion".into()))?;
    let needed = context["members_needed"].as_u64().unwrap_or_default() as usize;
    if members.len() > needed
        || !v["alternatives"].is_array()
        || rows(&v["alternatives"]).len() > 16
    {
        return invalid("invalid_suggestion_size");
    }
    for id in members {
        allowed(id, "member")?;
        add.push(json!({"agent":id,"harness":effect["harness"]}));
    }
    for id in rows(&v["alternatives"]) {
        allowed(id, "either")?;
    }
    team["add"] = json!(add);
    Ok(
        json!({"suggestion":team,"reason":field(v,"reason")?,"impact":field(v,"impact")?,
        "alternatives":v["alternatives"],"remaining":needed-members.len()}),
    )
}

pub(super) fn finish(
    tx: &Connection,
    p: &ProjectRecord,
    service: &Service,
    input: &Value,
    mut effect: Value,
    answer: &Value,
) -> Result<ControlOutcome> {
    let fresh = intake_link::current(tx, &effect)?
        && effect["policy_version"] == service.version
        && current(tx, p, &effect["epoch"], &effect["agent"]).is_ok()
        && Board::load(tx, p)?.version == effect["version"];
    if !fresh {
        effect["status"] = json!("stale");
    } else if answer.is_null() {
        effect["status"] = json!("unknown");
    } else if let Ok(result) = parse(&effect, answer) {
        effect
            .as_object_mut()
            .unwrap()
            .extend(result.as_object().unwrap().clone());
        effect["status"] = json!("done");
        effect["next"] = json!("review");
    } else {
        effect["status"] = json!("invalid");
    }
    tx.execute(
        "UPDATE staffing_steps SET state=?,body=? WHERE uid=? AND request_id=? AND state='unknown'",
        params![
            field(&effect, "status")?,
            effect.to_string(),
            field(&effect, "instance")?,
            field(input, "request_id")?
        ],
    )?;
    Ok(ControlOutcome::plain(effect))
}
