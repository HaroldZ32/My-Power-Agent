//! A project-specific choice is independent of the global secretary template.
//! Previews edit only an in-memory board. All durable effects of an approved
//! board edit (including the local receipt) share one mailbox transaction.
use super::*;
mod advice;
mod batch;
pub(in crate::store::work::secretary) mod delegate;
mod intake_link;
mod proposals;
mod recommend;
pub(super) use advice::check_dispatch;
pub(in crate::store) use proposals::initialize_proposals;

fn reject_legacy_filter(plan: &Value) -> Result<()> {
    if plan.get("budget").is_some() {
        return invalid("upgrade_client_staffing_prices_retired");
    }
    Ok(())
}

pub(in crate::store) fn initialize_staffing(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "staffing_steps")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE staffing_steps(
      uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
      request_id TEXT NOT NULL,digest TEXT NOT NULL,kind TEXT NOT NULL,state TEXT NOT NULL,
      body TEXT NOT NULL,created_ms INTEGER NOT NULL,PRIMARY KEY(uid,request_id));
      CREATE INDEX staffing_history ON staffing_steps(uid,created_ms);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::STAFFING_WRITER],
    )?;
    tx.commit()
}

pub(super) fn available(p: &ProjectRecord) -> bool {
    p.status == "active" && p.members.is_empty()
}

fn fields(v: &Value, allowed: &[&str]) -> Result<()> {
    if v.as_object()
        .is_none_or(|m| m.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return invalid("invalid_staffing_fields");
    }
    Ok(())
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

struct Review<'a> {
    tx: &'a Connection,
    p: &'a ProjectRecord,
    uid: &'a str,
    installed: &'a [&'a str],
    service: &'a Service,
    availability: Value,
}

fn person<'a>(report: &'a Value, id: &str) -> Result<&'a Value> {
    rows(&report["people"])
        .iter()
        .find(|p| p["id"] == id)
        .ok_or_else(|| Error::Conflict("staffing_identity_unavailable".into()))
}

fn candidate(row: &Value) -> Value {
    json!({"id":row["id"],"name":row["display_name"],"identity":row["identity"],
       "review":row["review"],"availability":row["availability"],"reason":row["reason"],
       "queued":row["queued"],"active":row["active"],"waiting":row["waiting"],
       "blocked":row["blocked"],"meetings":row["meetings"],"eligible":row["eligible"]})
}

fn template(service: &Service) -> Vec<Value> {
    service
        .policy
        .team
        .iter()
        .map(|m| {
            let mut row = json!(m);
            if m.inherit || m.profile_id.is_some() {
                row.as_object_mut().unwrap().remove("model");
            }
            row
        })
        .collect()
}

impl<'a> Review<'a> {
    fn load(
        tx: &'a Connection,
        p: &'a ProjectRecord,
        uid: &'a str,
        service: &'a Service,
        installed: &'a [&'a str],
    ) -> Result<Self> {
        Ok(Self {
            tx,
            p,
            uid,
            service,
            installed,
            availability: availability::snapshot(
                tx,
                &json!({"project":p.name,"expected_instance":uid}),
                Some(installed),
            )?,
        })
    }

    fn roster(&self, b: &Board) -> Result<Vec<Value>> {
        let mut team = vec![];
        for (id, seat) in &b.seats {
            let row = person(&self.availability, id)?;
            let here = rows(&row["appointments"])
                .iter()
                .find(|a| a["instance"] == self.uid);
            let mut entry = candidate(row);
            entry["runtime"] = json!(seat);
            entry["on_team"] = json!(true);
            entry["role"] = json!(if b.leader(id) { "leader" } else { "member" });
            let observed = here.map(|a| &a["runtime"]);
            entry["observed"] = json!(observed);
            entry["eligible"] = json!(
                row["reason"] == "already_on_team"
                    && observed.is_some_and(|v| !matches!(
                        v["model_state"].as_str(),
                        Some("unavailable" | "mismatch")
                    ))
                    && !b.pending_runtimes.contains_key(id)
            );
            team.push(entry);
        }
        Ok(team)
    }

    fn list(&self, b: &Board) -> Result<Value> {
        let team = self.roster(b)?;
        let choices: Vec<_> = rows(&self.availability["people"])
            .iter()
            .map(candidate)
            .collect();
        let mut st = self.tx.prepare("SELECT request_id,kind,state,created_ms FROM staffing_steps WHERE uid=? ORDER BY created_ms DESC,rowid DESC LIMIT 100")?;
        let history = st
            .query_map([self.uid], |r| {
                Ok(
                    json!({"request_id":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,
            "status":r.get::<_,String>(2)?,"created_ms":r.get::<_,i64>(3)?}),
                )
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(
            json!({"project":self.p.name,"instance":self.uid,"version":b.version,"enabled":b.enabled,
            "history":history,"snapshot":self.p.snapshot_id.is_some(),
            "needs":shortages::list(self.tx,self.uid)?,"closing":self.closing()?,
            "automatic":b.automatic,"leader":b.leader,"ready":ready(&team),"team":team,"people":choices,
            "candidates":self.availability["candidates"],"template":template(self.service),
            "manager":self.manager_info()?,"policy_version":self.service.version,"installed":self.installed}),
        )
    }

    fn closing(&self) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE project=? AND ended_ms IS NULL)",
            [&self.p.name],
            |r| r.get(0),
        )?)
    }

    fn team(&self, b: &mut Board, plan: &Value) -> Result<Value> {
        reject_legacy_filter(plan)?;
        fields(plan, &["kind", "leader", "add", "template", "need_id"])?;
        let mut team = self.roster(b)?;
        let original = b.leader.clone();
        let mut leader = plan
            .get("leader")
            .map(|_| field(plan, "leader").map(str::to_owned))
            .transpose()?;
        let additions = if flag(plan, "template")? {
            if plan.get("add").is_some() || leader.is_some() || self.service.policy.team.is_empty()
            {
                return invalid("ambiguous_team_template");
            }
            if original.is_none() {
                leader = Some(self.service.policy.team[0].agent.clone());
            }
            let mut add = Vec::new();
            for entry in template(self.service) {
                let id = field(&entry, "agent")?;
                if self.service.bindings["agents"][id] != team_member(self.tx, id)? {
                    return conflict("secretary_team_member_changed");
                }
                if !b.seats.contains_key(id) {
                    add.push(entry);
                }
            }
            add
        } else {
            plan["add"]
                .as_array()
                .ok_or_else(|| Error::Request("staffing_additions_required".into()))?
                .clone()
        };
        if original.is_some() && leader.is_some() && leader != original {
            return conflict("staffing_cannot_replace_leader");
        }
        let leader = leader
            .or_else(|| original.clone())
            .ok_or_else(|| Error::Request("missing_leader".into()))?;
        if additions.is_empty() && original.is_some() {
            return invalid("invalid_team_size");
        }
        if migration_pending(self.tx, &self.p.name)? {
            return conflict("migration_paused");
        }
        if self.closing()? {
            return conflict("staffing_wait_for_run");
        }
        let initialize = !b.enabled;
        if initialize {
            b.apply(self.p, "0", &json!({"action":"enable"}))?;
        }
        let mut added = vec![];
        let mut reports = BTreeMap::new();
        for mut item in additions {
            fields(
                &item,
                &[
                    "agent",
                    "harness",
                    "model",
                    "effort",
                    "profile_id",
                    "revision",
                    "inherit",
                ],
            )?;
            let id = field(&item, "agent")?.to_owned();
            if b.seats.contains_key(&id) {
                return conflict("staffing_already_on_team");
            }
            let role = if id == leader { "leader" } else { "member" };
            let mut req = json!({"project":self.p.name,"expected_instance":self.uid,"role":role});
            for key in ["harness", "model", "effort", "profile_id", "revision"] {
                if let Some(v) = item.get(key) {
                    req[key] = v.clone();
                }
            }
            let report = match reports.entry(req.to_string()) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(availability::snapshot(self.tx, &req, Some(self.installed))?)
                }
            };
            let row = person(report, &id)?;
            if row["eligible"] != true || row["active"].as_u64().unwrap_or(0) > 0 {
                return conflict("staffing_person_unavailable");
            }
            item["role"] = json!(role);
            let binding = b.join_runtime(self.tx, self.p, &item)?;
            let mut member = candidate(row);
            member["role"] = json!(role);
            member["on_team"] = json!(false);
            member["runtime"] = binding["runtime"].clone();
            member["source"] = binding["source"].clone();
            member["observed"] = report["requirement"].clone();
            team.push(member);
            added.push(id);
        }
        if original.is_none() {
            b.apply(self.p, "0", &json!({"action":"leader","agent":leader}))?;
            for row in &mut team {
                if row["id"] == leader {
                    row["role"] = json!("leader");
                }
            }
        }
        let effect = json!({"kind":"team","initialize":initialize,"leader":leader,"team":team,"ready":ready(&team),"added":added});
        Ok(effect)
    }

    fn goal(&self, b: &Board, plan: &Value) -> Result<Value> {
        fields(
            plan,
            &[
                "kind",
                "draft",
                "outcome",
                "acceptance",
                "scope",
                "write_paths",
                "meeting_first",
                "dispatch_protocol",
            ],
        )?;
        let team = self.roster(b)?;
        let draft = plan["draft"]
            .as_bool()
            .ok_or_else(|| Error::Request("staffing_choose_draft_or_queue".into()))?;
        let modern = plan.get("dispatch_protocol").is_some();
        if modern && plan["dispatch_protocol"] != protocol::DISPATCH {
            return invalid("unsupported_dispatch_protocol_upgrade_client");
        }
        if !b.enabled || (!modern && (b.leader.is_none() || (!draft && !ready(&team)))) {
            return conflict("staffing_incomplete_team");
        }
        let scope = plan
            .get("scope")
            .map(|_| field(plan, "scope"))
            .transpose()?
            .unwrap_or("project");
        let mut request = json!({"action":"create","scope":scope,"outcome":field(plan,"outcome")?,
            "acceptance":field(plan,"acceptance")?,"draft":draft,"write_paths":runs::grants(plan,None)?});
        // A missing choice lets the current protocol derive the meeting from
        // the reviewed outcome. Legacy plans keep their original parser.
        if !modern || plan.get("meeting_first").is_some() {
            request["meeting_first"] = json!(meetings::requested(plan)?);
        }
        if modern {
            request["dispatch_protocol"] = json!(protocol::DISPATCH);
            request["dispatch_intent"] = json!(if draft { "draft" } else { "execute" });
            request["work_kind"] = json!(if request["write_paths"]
                .as_array()
                .is_some_and(Vec::is_empty)
            {
                "read_only"
            } else {
                "change"
            });
            request = protocol::task(&request, b.dispatch.allowed.as_deref())?;
            planning::validate_create(&request, None, &runs::grants(&request, None)?)?;
        }
        let may_start = !draft
            && !b.dispatch.paused()
            && b.leader.is_some()
            && (if modern {
                request["dispatch_intent"] == "execute"
            } else {
                b.automatic
            });
        Ok(
            json!({"kind":"goal","team":team,"owner":b.leader,"ready":ready(&team),
            "create":request,"may_start":may_start}),
        )
    }
}

fn ready(team: &[Value]) -> bool {
    ["leader", "member"].iter().all(|role| {
        team.iter()
            .any(|r| r["role"] == *role && r["eligible"] == true)
    })
}

fn receipt(tx: &Connection, uid: &str, key: &str, input: Option<&Value>) -> Result<Option<Value>> {
    validate_request_id(key)?;
    let prior: Option<(String, String)> = tx
        .query_row(
            "SELECT digest,body FROM staffing_steps WHERE uid=? AND request_id=?",
            params![uid, key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((digest, raw)) = prior else {
        return Ok(None);
    };
    if let Some(input) = input {
        check_request_match(&digest, &sha256_hex(&input.to_string()))?;
    }
    Ok(Some(decode(raw)?))
}

fn record(tx: &Transaction<'_>, uid: &str, input: &Value, body: &Value) -> Result<()> {
    intake_link::advance(tx, input, body)?;
    tx.execute(
        "INSERT INTO staffing_steps VALUES(?,?,?,?,?,?,?)",
        params![
            uid,
            field(input, "request_id")?,
            sha256_hex(&input.to_string()),
            field(body, "kind")?,
            field(body, "status")?,
            body.to_string(),
            now_ms()
        ],
    )?;
    Ok(())
}

pub(in crate::store::work) fn preview_or_query_conn(db: &Connection, r: &Value) -> Result<Value> {
    let service = Service::load(db)?;
    preview_or_query_with_service(db, &service, r)
}

pub(in crate::store::work::secretary) fn preview_or_query_with_service(
    db: &Connection,
    service: &Service,
    r: &Value,
) -> Result<Value> {
    let input = &r["input"];
    fields(
        input,
        &[
            "action",
            "step",
            "project",
            "expected_instance",
            "request_id",
            "review_id",
            "plan",
            "draft_id",
            "revision",
            "offset",
        ],
    )?;
    let step = field(input, "step")?;
    if !matches!(step, "preview" | "delegations" | "list" | "recommend") {
        return invalid("invalid_staffing_step");
    }
    let project = field(input, "project")?;
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = knowledge::uid(db, project)?;
    if input["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    if step != "delegations" && input.get("offset").is_some() {
        return invalid("invalid_staffing_fields");
    }
    if step == "delegations" {
        return delegate::ledger(db, &p, &uid, service, input);
    }
    let stopping = step == "preview" && input["plan"]["kind"] == "delegate.stop";
    if !stopping && !available(&p) {
        return conflict("staffing_requires_active_on_demand_project");
    }
    let mut b = Board::load(db, &p)?;
    let installed = rows(&r["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let review = Review::load(db, &p, &uid, service, &installed)?;
    let linked = intake_link::read(db, input, &p, &uid, service)?;
    if step == "recommend" {
        if linked.is_some() && input["plan"].get("need_id").is_some() {
            return invalid("invalid_staffing_need_plan");
        }
        return review.recommend(&b, &input["plan"]);
    }
    if step == "list" {
        let mut list = review.list(&b)?;
        if let Some(d) = &linked {
            list["expected_version"] = d["expected_version"].clone();
        }
        return Ok(list);
    }
    let plan = &input["plan"];
    let kind = field(plan, "kind")?;
    let need = if plan.get("need_id").is_some() {
        if !matches!(kind, "team" | "decline") || linked.is_some() || plan.get("leader").is_some() {
            return invalid("invalid_staffing_need_plan");
        }
        let current = shortages::review(db, &b, &uid, field(plan, "need_id")?)?;
        if kind == "team" && review.closing()? {
            return Ok(
                json!({"status":"closing","kind":"team","need":current,"instance":uid,"version":b.version}),
            );
        }
        Some(current)
    } else {
        None
    };
    let mut effect = match kind {
        "decline" if need.is_some() => {
            fields(plan, &["kind", "need_id"])?;
            json!({"kind":"decline","leader":b.leader,"may_start":b.automatic})
        }
        "people" => batch::preview(db, &uid, plan)?,
        "person" => {
            fields(plan, &["kind", "agent", "name"])?;
            let id = field(plan, "agent")?;
            let name = field(plan, "name")?.trim();
            Store::check_new_agent(db, id, name)?;
            if name.chars().any(char::is_control) {
                return invalid("invalid_agent_name");
            }
            json!({"kind":"person","agent":id,"name":name,"on_team":false})
        }
        "delegate" | "delegate.stop" if linked.is_none() => review.delegation(&b, plan)?,
        "manager_scope" => review.extend_scope(plan)?,
        "advice" => review.advice(&b, plan)?,
        "team" if plan.get("advice_id").is_some() => review.adopt(&mut b, plan)?,
        "team" => review.team(&mut b, plan)?,
        "goal" => review.goal(&b, plan)?,
        _ => return invalid("unknown_staffing_plan"),
    };
    if let Some(need) = need {
        let remaining = need["remaining"].as_u64().unwrap_or_default() as usize;
        let added = rows(&effect["added"]).len();
        if added > remaining {
            return invalid("too_many_staffing_additions");
        }
        effect["remaining_after"] = json!(remaining - added);
        if let Some(active) = b.dispatch.impact(|id| id == need["goal"]) {
            effect["active_dispatch"] = active;
            effect["may_start"] = json!(true);
        }
        effect["need"] = need;
    }
    effect["project"] = json!(project);
    effect["instance"] = json!(uid);
    effect["version"] = json!(b.version);
    effect["automatic"] = json!(b.automatic);
    effect["snapshot_id"] = json!(p.snapshot_id);
    effect["policy_version"] = json!(service.version);
    if let Some(d) = linked {
        intake_link::bind(&d, plan, &mut effect)?;
    }
    let digest = sha256_hex(&json!([plan, effect]).to_string());
    effect["review_id"] = json!(digest);
    Ok(effect)
}

pub(super) fn handle(tx: &Transaction<'_>, service: &Service, r: &Value) -> Result<ControlOutcome> {
    let input = &r["input"];
    if input["action"] == "draft" {
        return proposals::handle(tx, service, r);
    }
    fields(
        input,
        &[
            "action",
            "step",
            "project",
            "expected_instance",
            "request_id",
            "review_id",
            "plan",
            "draft_id",
            "revision",
            "offset",
        ],
    )?;
    let project = field(input, "project")?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = knowledge::uid(tx, project)?;
    if input["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let step = field(input, "step")?;
    if step != "delegations" && input.get("offset").is_some() {
        return invalid("invalid_staffing_fields");
    }
    if matches!(step, "apply" | "receipt") {
        if let Some(reply) = receipt(
            tx,
            &uid,
            field(input, "request_id")?,
            (step == "apply").then_some(input),
        )? {
            if r["phase"] == "finish" && reply["kind"] == "advice" && reply["status"] == "unknown" {
                return advice::finish(tx, &p, service, input, reply, &r["answer"]);
            }
            return Ok(ControlOutcome::plain(reply));
        }
        if step == "receipt" {
            return Err(Error::NotFound("staffing_receipt_not_found".into()));
        }
    }
    if step == "delegations" {
        return Ok(ControlOutcome::plain(delegate::ledger(
            tx, &p, &uid, service, input,
        )?));
    }
    if !matches!(step, "preview" | "apply" | "list" | "recommend") {
        return invalid("invalid_staffing_step");
    }
    let stopping = matches!(step, "preview" | "apply") && input["plan"]["kind"] == "delegate.stop";
    if !stopping && !available(&p) {
        return conflict("staffing_requires_active_on_demand_project");
    }
    let mut b = Board::load(tx, &p)?;
    let installed = rows(&r["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let review = Review::load(tx, &p, &uid, service, &installed)?;
    let linked = intake_link::read(tx, input, &p, &uid, service)?;
    if step == "recommend" {
        if linked.is_some() && input["plan"].get("need_id").is_some() {
            return invalid("invalid_staffing_need_plan");
        }
        return Ok(ControlOutcome::plain(review.recommend(&b, &input["plan"])?));
    }
    if step == "list" {
        let mut list = review.list(&b)?;
        if let Some(d) = &linked {
            list["expected_version"] = d["expected_version"].clone();
        }
        return Ok(ControlOutcome::plain(list));
    }
    let before = b.resident_targets(&p);
    let plan = &input["plan"];
    let kind = field(plan, "kind")?;
    let need = if plan.get("need_id").is_some() {
        if !matches!(kind, "team" | "decline") || linked.is_some() || plan.get("leader").is_some() {
            return invalid("invalid_staffing_need_plan");
        }
        let current = shortages::review(tx, &b, &uid, field(plan, "need_id")?)?;
        if kind == "team" && review.closing()? {
            if step == "apply" {
                return conflict("staffing_wait_for_run");
            }
            return Ok(ControlOutcome::plain(
                json!({"status":"closing","kind":"team",
                "need":current,"instance":uid,"version":b.version}),
            ));
        }
        Some(current)
    } else {
        None
    };
    let mut effect = match kind {
        "decline" if need.is_some() => {
            fields(plan, &["kind", "need_id"])?;
            json!({"kind":"decline","leader":b.leader,"may_start":b.automatic})
        }
        "people" => batch::preview(tx, &uid, plan)?,
        "person" => {
            fields(plan, &["kind", "agent", "name"])?;
            let id = field(plan, "agent")?;
            let name = field(plan, "name")?.trim();
            Store::check_new_agent(tx, id, name)?;
            if name.chars().any(char::is_control) {
                return invalid("invalid_agent_name");
            }
            json!({"kind":"person","agent":id,"name":name,"on_team":false})
        }
        "delegate" | "delegate.stop" if linked.is_none() => review.delegation(&b, plan)?,
        "manager_scope" => review.extend_scope(plan)?,
        "advice" => review.advice(&b, plan)?,
        "team" if plan.get("advice_id").is_some() => review.adopt(&mut b, plan)?,
        "team" => review.team(&mut b, plan)?,
        "goal" => review.goal(&b, plan)?,
        _ => return invalid("unknown_staffing_plan"),
    };
    if let Some(need) = need {
        let remaining = need["remaining"].as_u64().unwrap_or_default() as usize;
        let added = rows(&effect["added"]).len();
        if added > remaining {
            return invalid("too_many_staffing_additions");
        }
        effect["remaining_after"] = json!(remaining - added);
        if let Some(active) = b.dispatch.impact(|id| id == need["goal"]) {
            effect["active_dispatch"] = active;
            effect["may_start"] = json!(true);
        }
        effect["need"] = need;
    }
    effect["project"] = json!(project);
    effect["instance"] = json!(uid);
    effect["version"] = json!(b.version);
    effect["automatic"] = json!(b.automatic);
    effect["snapshot_id"] = json!(p.snapshot_id);
    effect["policy_version"] = json!(service.version);
    if let Some(d) = linked {
        intake_link::bind(&d, plan, &mut effect)?;
    }
    let digest = sha256_hex(&json!([plan, effect]).to_string());
    if step == "preview" {
        effect["review_id"] = json!(digest);
        return Ok(ControlOutcome::plain(effect));
    }
    if input["review_id"] != digest {
        return conflict("stale_staffing_review");
    }
    effect["request_id"] = input["request_id"].clone();
    effect["status"] = json!("done");
    if matches!(kind, "delegate" | "delegate.stop") {
        return delegate::commit(tx, input, effect);
    }
    if kind == "people" {
        return batch::apply(tx, &uid, r, effect);
    }
    if kind == "person" {
        // The control plane stages a private credential outside this
        // transaction. Only its trusted wrapper may supply a token digest.
        if r["phase"] != "issue" {
            return Ok(ControlOutcome::plain(
                json!({"issue":{"id":effect["agent"],"name":effect["name"]}}),
            ));
        }
        let agent = Store::insert_agent_record(
            tx,
            field(&effect, "agent")?,
            field(&effect, "name")?,
            field(r, "token_hash")?,
            field(r, "credentials_path")?,
        )?;
        effect["identity"] = json!(agent.identity);
        effect["name"] = json!(agent.display_name);
        record(tx, &uid, input, &effect)?;
        return Ok(ControlOutcome::plain(json!(agent)));
    }
    if matches!(kind, "manager_scope" | "advice") {
        return review.consult(tx, input, effect);
    }
    if effect["need"].is_object() {
        shortages::settle(tx, project, &mut b, &mut effect)?;
    }
    if kind == "goal" && effect["create"]["dispatch_protocol"] == protocol::DISPATCH {
        let mut request = effect["create"].clone();
        request["request_id"] = input["request_id"].clone();
        request["expected_instance"] = json!(uid);
        request["version"] = json!(b.version);
        let mut out = protocol::direct(tx, project, "0", &request, None)?;
        let id = field(&out.value, "id")?;
        let board = Board::load(tx, &p)?;
        let order = &board.orders[board.index(id)?];
        effect["state"] = json!(order.state);
        effect["id"] = json!(id);
        effect["version"] = json!(board.version);
        effect["dispatch_intent"] = json!(board.dispatch.intent(order));
        record(tx, &uid, input, &effect)?;
        out.value = effect;
        return Ok(out);
    }
    if kind == "goal" {
        let create = &effect["create"];
        let created = b.apply(&p, "0", create)?;
        b.after_action(tx, &p, "0", create)?;
        let id = field(&created, "id")?;
        effect["state"] = json!(b.orders[b.index(id)?].state);
        effect["id"] = json!(id);
    }
    b.version += 1;
    effect["version"] = json!(b.version);
    b.save(tx, project)?;
    record(tx, &uid, input, &effect)?;
    let audit = json!({"action":format!("staffing.{kind}"),"request_id":input["request_id"],"review_id":digest});
    log(
        tx,
        project,
        "0",
        &format!("internal:staffing:{digest}"),
        &audit,
        &json!({"leader":b.leader,"added":effect["added"],"id":effect["id"],"version":b.version}),
    )?;
    Ok(b.notify(&p, before, effect))
}
