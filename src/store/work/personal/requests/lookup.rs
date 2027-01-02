//! Resolve names to concrete project incarnations. The directory never goes
//! into a prompt just because a conversation began.
use super::*;

pub(super) mod governance;
pub(in crate::store::work::personal) mod models_view;
mod scheduling;

/// Only the typed business views. Private memory stays with its authenticated owner.
impl Call<'_> {
    pub(super) fn direct_read(&self, view: &str) -> bool {
        if !self.secretary() {
            return false;
        }
        matches!(
            view,
            "people"
                | "projects"
                | "models"
                | "staff_config"
                | "residents"
                | "history"
                | "team_count"
                | "team_names"
                | "team_leader"
                | "team_members"
                | "team_load"
                | "candidates"
        ) || (self.turn["business_reads"] == true
            && matches!(
                view,
                "progress"
                    | "reports"
                    | "attention"
                    | "decisions"
                    | "groups"
                    | "meetings"
                    | "briefing"
                    | "tracking"
                    | "coordination"
                    | "deliveries"
                    | "delegations"
                    | "versions"
                    | "git_operations"
                    | "relations"
                    | "issues"
                    | "issue_history"
                    | "project_knowledge"
            ))
    }
}

pub(super) fn project_ref(db: &Connection, name: &str, uid: &str) -> Result<()> {
    let current = db
        .query_row(
            "SELECT uid FROM project_instances WHERE project=?",
            [name],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if current.as_deref() != Some(uid) {
        return conflict("stale_project_instance");
    }
    Ok(())
}

pub(super) fn needs_project_clarification(targets: &[Value]) -> bool {
    targets.len() > 1
        || targets
            .first()
            .is_some_and(|t| t["confirm_recreated"] == true)
}

impl Call<'_> {
    // A directory lookup can return a project_ref even when a paused
    // project is outside the dispatch roster. Treat that typed value only
    // as the exact name/instance pair shown to this principal in this turn.
    fn directory_target(&self, reference: &str) -> Result<Option<Value>> {
        if !self.secretary()
            || !matches!(self.tool, "chat_lookup" | "chat_project")
            || self.turn["dispatch_protocol"] != 2
        {
            return Ok(None);
        }
        let shown = self
            .db
            .query_row(
                "SELECT i.value->>'project' FROM chat_calls c
            JOIN json_each(c.result,'$.items') i
            WHERE c.turn=?1 AND c.session=?2 AND c.tool='chat_lookup' AND c.args->>'view'='projects'
            AND c.result->>'state'='verified' AND c.result->>'$.source.view'='projects'
            AND i.value->>'project_ref'=?3 ORDER BY c.seq DESC LIMIT 1",
                params![self.key(), self.session(), reference],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let Some(name) = shown else { return Ok(None) };
        project_ref(self.db, &name, reference)?;
        if self
            .db
            .prepare("SELECT 1 FROM project_instances WHERE project=?1 AND uid!=?1")?
            .exists([reference])?
        {
            return conflict("ambiguous_project_reference");
        }
        Ok(Some(json!({"project":name,"instance":reference})))
    }

    pub(super) fn targets(&self) -> Result<Vec<Value>> {
        let project = self.args["project"].as_str().unwrap_or("").trim();
        if project.is_empty() {
            let ident = if self.secretary() {
                self.turn["to"]["identity"].as_str()
            } else {
                None
            };
            return match matters::session_topic_project(self.db, self.session(), ident)? {
                matters::TopicProject::Live { instance, .. }
                    if catalog::PlanTool::parse(self.tool).is_some()
                        && assignment::creation::board::linked(self.db, &instance)? =>
                {
                    invalid("project_reference_required")
                }
                matters::TopicProject::Live {
                    project, instance, ..
                } => Ok(vec![json!({"project": project, "instance": instance})]),
                matters::TopicProject::Stale { .. } | matters::TopicProject::Unresolved
                    if self.secretary() =>
                {
                    let mut live = Vec::new();
                    let mut stmt = self
                        .db
                        .prepare("SELECT project,uid FROM project_instances ORDER BY project")?;
                    let mut rows = stmt.query([])?;
                    while let Some(r) = rows.next()? {
                        if live.len() < 9 {
                            live.push(json!({
                                "project": r.get::<_, String>(0)?,
                                "instance": r.get::<_, String>(1)?,
                                "confirm_recreated": true,
                            }));
                        }
                    }
                    if live.is_empty() {
                        invalid("project_reference_required")
                    } else if live.len() > 8 {
                        invalid("narrow_project_reference")
                    } else {
                        Ok(live)
                    }
                }
                matters::TopicProject::Stale { .. } => conflict("stale_project_instance"),
                matters::TopicProject::Unresolved | matters::TopicProject::None => {
                    invalid("project_reference_required")
                }
            };
        }
        if let Some(target) = self.directory_target(project)? {
            return Ok(vec![target]);
        }
        Ok(self.db.query_row(
            "SELECT project,uid FROM project_instances WHERE project=?",
            [project],
            |r| Ok(json!({"project": r.get::<_, String>(0)?, "instance": r.get::<_, String>(1)?})),
        ).optional()?.into_iter().collect())
    }

    pub(super) fn membership(&self, project: &str) -> Result<String> {
        let id = field(&self.turn["to"], "id")?;
        let p = Store::query_project(self.db, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(self.db, &p)?;
        if !board.seats.contains_key(id) {
            return invalid("outside_appointment");
        }
        let hired = p
            .members
            .iter()
            .find(|m| m.agent_id == id)
            .map(|m| m.hired_ms);
        Ok(sha256_hex(
            &json!([board.appointments.get(id), hired, board.leader(id)]).to_string(),
        ))
    }

    pub(super) fn can_read(&self, resource: &Value) -> Result<()> {
        if let Some(name) = resource["project"].as_str() {
            project_ref(self.db, name, field(resource, "instance")?)?;
            if !self.secretary() && resource["membership"] != self.membership(name)? {
                return conflict("stale_appointment");
            }
        } else if !self.secretary() {
            return invalid("outside_appointment");
        }
        Ok(())
    }

    /// Choosing a dispatch project does not grant read access to its
    /// board. Recheck the authenticated office on selection and resumption.
    pub(super) fn check_project_choice(&self, selected: &Value) -> Result<()> {
        if self.secretary() || self.tool != "chat_goal" {
            return self.can_read(selected);
        }
        let name = field(selected, "project")?;
        let uid = field(selected, "instance")?;
        project_ref(self.db, name, uid)?;
        let appointment = director::appointment(self.db)?;
        director::authority::Sender::from_turn(self.turn)
            .and_then(|sender| {
                director::authority::route(sender, &appointment, name, uid, now_ms())
            })
            .map_err(|why| Error::Conflict(why.into()))?;
        Ok(())
    }

    pub(super) fn lookup(&self, granted: Option<&Value>, platform: &Value) -> Result<Value> {
        models::check_fields(
            self.args,
            &[
                "view",
                "project",
                "report_ref",
                "filter",
                "order_id",
                "cursor",
                "person",
                "people",
                "role",
                "harness",
                "discover",
                "refresh",
                "query",
                "model",
                "account",
                "effort",
                "scene",
                "profile",
                "turn",
                "target_revision",
                "object_id",
                "knowledge_state",
                "relation",
                "group",
            ],
        )?;
        let topic = field(self.args, "view")?;
        governance::validate(self.args, topic)?;
        if let Some(reference) = self.args.get("report_ref").filter(|r| !r.is_null()) {
            if topic != "reports"
                || !self.secretary()
                || self.turn["business_reads"] != true
                || !self.args["project"].is_string()
                || !self.args["cursor"].is_null()
                || reference
                    .as_str()
                    .is_none_or(|s| s.is_empty() || s.len() > 128)
            {
                return invalid("invalid_chat_view_filter");
            }
        }
        let governed = governance::supports(topic);
        if governed && !self.secretary() {
            return invalid("outside_appointment");
        }
        let global = matches!(topic, "people" | "projects" | "coordination" | "history");
        let staff_config = topic == "staff_config";
        let residents_view = topic == "residents";
        let models_view = topic == "models";
        let history_view = topic == "history";
        let progress_or_attention = matches!(topic, "progress" | "attention");
        if matches!(
            topic,
            "candidates"
                | "briefing"
                | "tracking"
                | "meetings"
                | "coordination"
                | "deliveries"
                | "delegations"
                | "versions"
                | "git_operations"
                | "staff_config"
                | "residents"
                | "models"
                | "history"
        ) && !self.secretary()
        {
            return invalid("outside_appointment");
        }
        if !global
            && !governed
            && !staff_config
            && !residents_view
            && !models_view
            && !matches!(
                topic,
                "team_names"
                    | "team_leader"
                    | "team_load"
                    | "candidates"
                    | "team_count"
                    | "team_members"
                    | "progress"
                    | "attention"
                    | "reports"
                    | "meetings"
                    | "deliveries"
                    | "delegations"
                    | "versions"
                    | "git_operations"
                    | "briefing"
                    | "tracking"
                    | "decisions"
                    | "groups"
            )
        {
            return invalid("invalid_chat_view");
        }
        let has_people_filters = ["person", "people"]
            .iter()
            .any(|k| self.args.get(k).is_some_and(|v| !v.is_null()));
        if has_people_filters && !matches!(topic, "people" | "staff_config" | "residents") {
            return invalid("invalid_chat_view_filter");
        }
        let has_harness_filter = self.args.get("harness").is_some_and(|v| !v.is_null());
        if has_harness_filter && !(models_view || residents_view) {
            return invalid("invalid_chat_view_filter");
        }
        let has_model_only_filters = [
            "discover", "refresh", "model", "account", "effort", "scene", "profile",
        ]
        .iter()
        .any(|k| self.args.get(k).is_some_and(|v| !v.is_null()));
        if has_model_only_filters && !models_view {
            return invalid("invalid_chat_view_filter");
        }
        if self.args.get("query").is_some_and(|v| !v.is_null())
            && !(models_view
                || history_view
                || progress_or_attention
                || topic == "project_knowledge")
        {
            return invalid("invalid_chat_view_filter");
        }
        if self.args.get("filter").is_some_and(|v| !v.is_null()) && !progress_or_attention {
            return invalid("invalid_chat_view_filter");
        }
        if self
            .args
            .get("target_revision")
            .is_some_and(|v| !v.is_null())
            && topic != "versions"
        {
            return invalid("invalid_chat_view_filter");
        }
        if let Some(g_arg) = self.args.get("group").filter(|v| !v.is_null()) {
            if topic != "groups" {
                return invalid("invalid_chat_view_filter");
            }
            if g_arg.as_str().is_none_or(|s| {
                s.trim().is_empty() || s.chars().count() > 256 || s.chars().any(people::unsafe_char)
            }) {
                return invalid("invalid_chat_view_filter");
            }
        }
        if self.args.get("order_id").is_some_and(|v| !v.is_null()) && !progress_or_attention {
            return invalid("invalid_chat_view_filter");
        }
        if self.args.get("turn").is_some_and(|v| !v.is_null()) && !history_view {
            return invalid("invalid_chat_view_filter");
        }
        if self.args.get("role").is_some_and(|v| !v.is_null())
            && !matches!(topic, "people" | "staff_config" | "models" | "residents")
        {
            return invalid("invalid_chat_view_filter");
        }
        if residents_view {
            if let Some(h) = self.args.get("harness").filter(|v| !v.is_null()) {
                if h.as_str()
                    .is_none_or(|s| crate::orchestrator::HarnessKind::parse(s).is_err())
                {
                    return invalid("invalid_chat_view_filter");
                }
            }
        }
        if progress_or_attention {
            if let Some(q) = self.args.get("query").filter(|v| !v.is_null()) {
                if q.as_str().is_none_or(|s| {
                    s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
                }) {
                    return invalid("invalid_chat_view_filter");
                }
            }
            if let Some(f) = self.args.get("filter").filter(|v| !v.is_null()) {
                let valid = matches!(
                    (topic, f.as_str()),
                    ("attention", Some("attention"))
                        | (
                            "progress",
                            Some(
                                "all"
                                    | "queued"
                                    | "open"
                                    | "active"
                                    | "blocked"
                                    | "attention"
                                    | "decisions"
                                    | "goals"
                                    | "subtasks"
                                    | "draft"
                                    | "failed"
                                    | "waiting"
                                    | "user_review"
                                    | "leader_review"
                                    | "accepted"
                                    | "cancelled",
                            ),
                        )
                );
                if !valid {
                    return invalid("invalid_chat_view_filter");
                }
            }
            if let Some(oid) = self.args.get("order_id").filter(|v| !v.is_null()) {
                if oid.as_str().is_none_or(|s| {
                    s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
                }) {
                    return invalid("invalid_chat_view_filter");
                }
                if self.args.get("filter").is_some_and(|v| !v.is_null())
                    || self.args.get("query").is_some_and(|v| !v.is_null())
                    || !self.args["cursor"].is_null()
                {
                    return invalid("invalid_chat_view_filter");
                }
            }
        }
        if models_view {
            models_view::validate_args(self.args)?;
        } else if history_view {
            for k in ["turn", "query"] {
                if let Some(v) = self.args.get(k).filter(|v| !v.is_null()) {
                    if v.as_str().is_none_or(|s| {
                        s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
                    }) {
                        return invalid("invalid_chat_view_filter");
                    }
                }
            }
        } else {
            if let Some(p) = self.args.get("person").filter(|v| !v.is_null()) {
                if p.as_str().is_none_or(|s| {
                    s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
                }) {
                    return invalid("invalid_person_filter");
                }
            }
            if let Some(list) = self.args.get("people").filter(|v| !v.is_null()) {
                let Some(arr) = list.as_array() else {
                    return invalid("invalid_person_filter");
                };
                if arr.is_empty()
                    || arr.len() > 24
                    || arr.iter().any(|v| {
                        v.as_str().is_none_or(|s| {
                            s.trim().is_empty()
                                || s.len() > 128
                                || s.chars().any(people::unsafe_char)
                        })
                    })
                {
                    return invalid("invalid_person_filter");
                }
            }
            if let Some(role) = self.args.get("role").filter(|v| !v.is_null()) {
                if !matches!(
                    role.as_str(),
                    Some("leader" | "member" | "secretary" | "manager" | "person")
                ) {
                    return invalid("invalid_role_filter");
                }
            }
        }
        if self.args.get("project").is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.len() > 256 || s.chars().any(people::unsafe_char))
        }) {
            return invalid("invalid_project_reference");
        }
        let resource = if let Some(scope) = granted {
            scope.clone()
        } else if global
            || ((staff_config || residents_view || models_view)
                && self.args.get("project").is_none())
        {
            if global && self.args.get("project").is_some() {
                return invalid("invalid_project_reference");
            }
            json!({"view":topic})
        } else {
            let mut targets = self.targets()?;
            if !self.secretary() {
                let mut visible = Vec::new();
                for mut target in targets {
                    match self.membership(field(&target, "project")?) {
                        Ok(current) => {
                            target["membership"] = json!(current);
                            visible.push(target);
                        }
                        Err(e) if e.code() == "outside_appointment" => {}
                        Err(e) => return Err(e),
                    }
                }
                targets = visible;
            }
            if targets.is_empty() {
                let mut res = json!({"view": topic});
                if let Some(raw_p) = self.args["project"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    res["unresolved_topic_project"] = json!(raw_p);
                }
                return self.record(
                    &res,
                    json!({"state":"unavailable","reason":"no_visible_match"}),
                );
            }
            if needs_project_clarification(&targets) {
                let names = targets
                    .iter()
                    .map(|p| field(p, "project").map(str::to_owned))
                    .collect::<Result<Vec<_>>>()?;
                let q = super::build_paged_question(
                    "Which project? · 请选择本次指代的项目",
                    names,
                    Some(targets),
                    0,
                    false,
                )?;
                return self.ask("question", &json!({"kind":"project_choice"}), q);
            }
            let mut target = targets.pop().unwrap();
            target["view"] = json!(topic);
            target
        };
        self.can_read(&resource)?;
        if self.args["report_ref"].is_string() && self.args["project"] != resource["project"] {
            return conflict("report_unavailable");
        }
        if granted.is_none() {
            // Delivery and audience can change independently of a board
            // version. Always resolve an event reference against live rows.
            let allow_reuse =
                self.args["report_ref"].is_null() && !(models_view && self.args["refresh"] == true);
            let perm = self.allowed(&resource)?;
            if perm == Some(false) {
                return self.record(
                    &json!({"view":topic}),
                    json!({"state":"denied","reason":"user_denied_scope"}),
                );
            }
            if allow_reuse {
                if let Some(reused) = self.reuse_in_turn(&resource, topic, perm == Some(true))? {
                    return self.record(&resource, reused);
                }
            }
            if perm.is_none() && !self.direct_read(topic) {
                if governed {
                    return self.ask("permission", &resource, governance::permission(self.args)?);
                }
                return self.ask(
                    "permission",
                    &resource,
                    json!({"session_allowed":!matches!(topic,"coordination"|"reports"),"minutes":15,
                    "purpose":"answer_current_question","operation":"read","max_items":if matches!(topic,"meetings"|"reports") {3} else {24},"runs":0}),
                );
            }
        }
        let mut result = if staff_config {
            self.staff_config(&resource, platform)?
        } else if residents_view {
            self.residents_view(&resource, platform)?
        } else if models_view {
            let out = self.models_view(&resource, platform)?;
            if out.get("model_discovery").is_some() {
                return Ok(out);
            }
            out
        } else if history_view {
            self.chat_history()?
        } else if global {
            self.directory(topic, platform)?
        } else {
            self.project(&resource, topic, platform)?
        };
        result["state"] = json!("verified");
        self.record(&resource, result)
    }

    /// Project evidence comes from an actual submission, never the personal
    /// mailbox, handoff, reasoning or work memory. A team member can cite
    /// only their own work from their current appointment.
    fn reports(&self, resource: &Value, board: &Board) -> Result<Value> {
        let project = field(resource, "project")?;
        let instance = field(resource, "instance")?;
        if let Some(key) = self.args["report_ref"].as_str() {
            let report = reports::by_reference(self.db, self.turn, resource, key, |metadata| {
                self.mark_disclosure(
                    resource,
                    "reports",
                    &json!({
                        "report_ref":key,"version":board.version,
                        "order_id":metadata["order_id"],"revision":metadata["revision"]
                    }),
                )
            })?;
            return Ok(
                json!({"project":project,"instance":instance,"topic":"reports",
                "report_ref":key,"version":board.version,"items":[report],"total":1}),
            );
        }
        let actor = field(&self.turn["to"], "id")?;
        let secretary = self.secretary();
        let candidates: Vec<_> = board
            .orders
            .iter()
            .enumerate()
            .filter_map(|(index, o)| {
                if !matches!(o.state.as_str(), "SUBMITTED" | "ACCEPTED")
                    || !o.owner_verified
                    || o.result.is_none()
                    || (!secretary && !o.owned_by(actor))
                {
                    return None;
                }
                let run = o.delivery_run.as_deref()?;
                Some(json!({"index":index,"run":run,"order":o.id,"owner":o.owner}))
            })
            .collect();
        let mut query=self.db.prepare_cached(
            "SELECT c.value->>'index',p.display_name,w.ended_ms,w.result->>'evidence'
             FROM json_each(?1) c CROSS JOIN work_runs w ON w.id=c.value->>'run'
             JOIN run_environments e ON e.run=w.id
             JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
             JOIN work_log l ON l.project=w.project AND l.actor=w.owner AND l.request_id='internal:finish-'||w.id
             WHERE w.project=?2 AND e.claim->>'instance'=?3 AND w.owner=c.value->>'owner'
               AND w.order_id=c.value->>'order' AND w.ended_ms IS NOT NULL AND w.result->>'action'='submit'
               AND l.response->>'state'='SUBMITTED' AND l.response->>'id'=w.order_id
               AND (?4 OR e.claim->>'appointment'=?5)
             ORDER BY w.ended_ms DESC,w.rowid DESC")?;
        let mut rows = query.query(params![
            json!(candidates).to_string(),
            project,
            instance,
            secretary,
            board.appointments.get(actor)
        ])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let o = &board.orders[row.get::<_, i64>(0)? as usize];
            let evidence: String = row.get(3)?;
            if o.result.as_deref() != Some(evidence.as_str()) {
                continue;
            }
            let visible = external_text(&evidence).unwrap_or_else(|_| "[withheld]".into());
            items.push(json!({"source":"submitted_evidence","order_id":o.id,"version":o.version,"state":o.state,
                "run":o.delivery_run,"ended_ms":row.get::<_,i64>(2)?,"owner":o.owner,"name":display_excerpt(&row.get::<_,String>(1)?,128),
                "title":display_excerpt(&o.outcome,128),"evidence":visible.chars().take(768).collect::<String>(),"truncated":evidence.chars().count()>768}));
        }
        let mut result = json!({"project":project,"version":board.version,"topic":"reports","items":items,"total":items.len()});
        page_size(&mut result, "items", &self.args["cursor"], 3)?;
        result["data_version"] = json!(reports_fingerprint(
            self.db,
            project,
            field(resource, "instance")?,
            board
        )?);
        Ok(result)
    }

    fn reuse_in_turn(
        &self,
        resource: &Value,
        topic: &str,
        session_allowed: bool,
    ) -> Result<Option<Value>> {
        let scope = self.scope(resource);
        let want_args = canonical_lookup_args(self.args, resource);
        let current_round = self.turn["round"].as_u64().unwrap_or(0);
        let current_input_version = current_round + 1;
        // Stop scanning at the most recent matching payload. The turn can
        // contain many pages, and each result can be several KiB.
        let mut stmt = self.db.prepare(
            "SELECT id,args,result FROM chat_calls
             WHERE session=?1 AND turn=?2 AND tool='chat_lookup' AND scope=?3
               AND result->>'state'='verified' AND result->>'reused' IS NOT 1
             ORDER BY seq DESC",
        )?;
        let mut rows = stmt.query(params![self.session(), self.key(), &scope])?;
        let (orig_id, orig_result) = loop {
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let args = stored_json(row.get(1)?)?;
            if canonical_lookup_args(&args, resource) == want_args {
                break (row.get::<_, String>(0)?, stored_json(row.get(2)?)?);
            }
        };
        if self.turn["review_required"] != true && provenance::contains_body(topic, &orig_result) {
            // Pre-upgrade lookups lack a provenance entry. Revalidate the
            // entire read and persist its source before replaying any body.
            return Ok(None);
        }
        let orig_input_version = orig_result["input_version"].as_u64().unwrap_or(0);
        let direct_or_session = session_allowed || self.direct_read(topic);

        // Verify that this exact verified result was already delivered into the active
        // continuation or round and remains authorized under current permissions.
        let delivered_via = if let Some(dec_id) = self.turn["decision_id"]
            .as_str()
            .filter(|_| self.turn["continuation"]["call_id"].as_str() == Some(orig_id.as_str()))
        {
            match super::get(self.db, dec_id) {
                Ok(r)
                    if r["native"] != true
                        && r["turn"] == self.key()
                        && r["session"] == self.session()
                        && r["requester"] == self.turn["to"]
                        && r["kind"] == "permission"
                        && r["call_id"] == orig_id.as_str()
                        && r["scope"] == scope
                        && r["purpose"].as_str().unwrap_or("answer_current_question")
                            == "answer_current_question"
                        && r["operation"].as_str().unwrap_or("read") == "read"
                        && matches!(
                            r["state"].as_str(),
                            Some("allowed_once" | "allowed_session")
                        )
                        && r["expires_ms"].as_i64().unwrap_or(0) > now_ms() =>
                {
                    Some("continuation")
                }
                _ => None,
            }
        } else if orig_input_version == current_input_version && direct_or_session {
            Some("same_round")
        } else if orig_input_version < current_input_version && direct_or_session {
            let (ev, _) = super::turn_evidence(self.db, self.turn)?;
            let present_in_evidence = ev.iter().any(|item| {
                item["call_id"] == orig_id.as_str()
                    && item["reusable"] == true
                    && item["result"].is_object()
            });
            present_in_evidence.then_some("turn_evidence")
        } else {
            None
        };
        let Some(via) = delivered_via else {
            return Ok(None);
        };
        if !fresh_for_turn(self, resource, &orig_result, self.turn["seq"].as_i64())? {
            return Ok(None);
        }

        // Count a consecutive run, not the number of times this query
        // appeared among unrelated work on the same turn.
        let mut recent = self.db.prepare(
            "SELECT result->>'reference_call_id',result->>'input_version' FROM chat_calls
             WHERE turn=? AND session=? ORDER BY seq DESC LIMIT 4",
        )?;
        let mut calls = recent.query(params![self.key(), self.session()])?;
        let mut repeat_count = 1;
        while let Some(row) = calls.next()? {
            if row.get::<_, Option<String>>(0)?.as_deref() != Some(&orig_id)
                || row.get::<_, Option<i64>>(1)? != Some(current_input_version as i64)
            {
                break;
            }
            repeat_count += 1;
        }
        if repeat_count >= 5 && !self.secretary() {
            self.db.execute(
                "UPDATE personal_turns SET body=json_set(body,'$.loop_stop_reason','lookup_no_progress_loop') WHERE request_id=?1",
                [self.key()],
            )?;
            return Ok(Some(json!({
                "state": "loop_stopped",
                "reused": false,
                "no_new_information": true,
                "loop_stopped": true,
                "hard_stop_loop": true,
                "reason": "lookup_no_progress_loop",
                "reference_call_id": orig_id,
                "delivered_via": via,
                "repeat_count": repeat_count,
                "gap": "identical_lookup_no_progress",
                "message": "Same scope, filters, page, and data version were already delivered with no progress; stopping repeated lookup loop.",
            })));
        }

        // Never re-query business tables; for restricted views, return reference-only
        // metadata without replaying restricted body content.
        let is_restricted = !self.direct_read(topic);
        let next_steps = if repeat_count >= 4 {
            json!([
                "stop_repeating_and_answer_from_reference",
                "explain_missing_filter_page_or_scope_gap"
            ])
        } else {
            json!([
                "use_existing_verified_result",
                "ask_user_for_missing_constraint_or_change_query"
            ])
        };
        let mut reused = if is_restricted {
            let mut stub = json!({});
            for meta_key in [
                "project",
                "instance",
                "project_status",
                "topic",
                "filter",
                "sort_order",
                "version",
                "data_version",
                "activity_version",
                "people_version",
                "directory_version",
                "observation",
                "identity",
                "board_total",
                "total",
                "shown",
                "truncated",
                "truncation_reason",
                "cursor",
                "found",
                "reason",
                "query",
                "group_id",
                "members_total",
                "members_offset",
                "members_shown",
                "members_truncated",
                "members_cursor",
                "orders_total",
                "orders_offset",
                "orders_shown",
                "orders_truncated",
                "orders_cursor",
                "collaborating_total",
                "collaborating_offset",
                "collaborating_shown",
                "collaborating_truncated",
                "collaborating_cursor",
            ] {
                if !orig_result[meta_key].is_null() {
                    stub[meta_key] = orig_result[meta_key].clone();
                }
            }
            stub
        } else {
            orig_result.clone()
        };
        reused["state"] = json!("verified");
        reused["reused"] = json!(true);
        reused["no_new_information"] = json!(true);
        reused["reference_call_id"] = json!(orig_id);
        reused["delivered_via"] = json!(via);
        reused["repeat_count"] = json!(repeat_count);
        reused["next_steps"] = next_steps;
        if repeat_count >= 4 {
            reused["loop_warning"] = json!(true);
            reused["gap"] = json!("identical_lookup_already_delivered");
        }
        Ok(Some(reused))
    }

    /// Recall sanitized turns strictly from this secretary's own personal chat
    /// history beyond the rolling 12-turn / 24 KiB window. Never returns other
    /// contacts' threads, project reports, local paths, or restricted replies.
    fn chat_history(&self) -> Result<Value> {
        const PAGE_LIMIT: usize = 10;
        const BYTE_CAP: usize = 6_144;
        let identity = field(&self.turn["to"], "identity")?;
        let current_seq = self.turn["seq"].as_i64().unwrap_or(i64::MAX);
        let target_turn = self.args["turn"].as_str().map(str::trim);
        let query = self.args["query"].as_str().map(people::fold);
        let (version, total_turns) = history_version_and_count(self.db, identity, current_seq)?;
        let cursor_rev = sha256_hex(&json!([&version, identity, target_turn, &query]).to_string());
        let cursor = &self.args["cursor"];
        let seq_upper = if cursor.is_null() {
            current_seq
        } else {
            models::check_fields(cursor, &["revision", "after"])?;
            if cursor["revision"] != cursor_rev {
                return conflict("chat_page_changed");
            }
            let Some(parsed) = cursor["after"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|&n| n >= 1 && n < current_seq)
            else {
                return invalid("invalid_cursor");
            };
            parsed
        };
        let sql_limit: i64 = if target_turn.is_some() {
            1
        } else if query.is_some() {
            512
        } else {
            (PAGE_LIMIT + 1) as i64
        };
        let mut stmt = self.db.prepare(
            "SELECT seq,request_id,status,body,created_ms FROM personal_turns
             WHERE identity=?1 AND seq<?2 AND status IN ('done','interrupted') AND body->>'result_event' IS NULL AND body->>'resume_id' IS NULL
               AND (?3 IS NULL OR request_id=?3)
             ORDER BY seq DESC LIMIT ?4",
        )?;
        let mut call_stmt = self.db.prepare(super::RECENT_CALLS)?;
        let mut rows = stmt.query(params![identity, seq_upper, target_turn, sql_limit])?;
        let mut items = Vec::new();
        let mut page_bytes = 0usize;
        let mut scanned = 0i64;
        let mut window_matches = 0usize;
        let mut last_scanned_seq: Option<i64> = None;
        let mut last_shown_seq: Option<i64> = None;
        let mut stopped_by_page_cap = false;
        while let Some(r) = rows.next()? {
            scanned += 1;
            let seq: i64 = r.get(0)?;
            last_scanned_seq = Some(seq);
            let req_id: String = r.get(1)?;
            let status: String = r.get(2)?;
            let body = stored_json(r.get(3)?)?;
            let created_ms: i64 = r.get(4)?;
            let prompt = body["prompt"].as_str().unwrap_or_default();
            if let Some(q) = &query {
                if !people::fold(prompt).contains(q) {
                    continue;
                }
            }
            window_matches += 1;
            if stopped_by_page_cap {
                continue;
            }
            if items.len() >= PAGE_LIMIT {
                stopped_by_page_cap = true;
                if query.is_none() {
                    break;
                }
                continue;
            }
            let calls = call_stmt
                .query_map(params![&req_id, body["session"].as_str()], |c| {
                    Ok((
                        c.get::<_, String>(0)?,
                        c.get::<_, String>(1)?,
                        stored_json(c.get(2)?)?,
                        stored_json(c.get(3)?)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_host_records = body["host_records"]
                .as_array()
                .is_some_and(|v| !v.is_empty());
            let mut disclosed = has_host_records
                || body["restricted"] == true
                || body["review_required"] == true
                || !calls.is_empty();
            let mut refs = Vec::new();
            for (cid, tool, _, result) in &calls {
                let state = result["state"].as_str().unwrap_or_default();
                if matches!(state, "verified" | "answered" | "done") {
                    disclosed = true;
                }
                let mut ev = json!({
                    "call_id": cid,
                    "tool": tool,
                    "source": result["source"],
                    "state": state,
                });
                if result["observed_ms"].is_number() {
                    ev["observed_ms"] = result["observed_ms"].clone();
                }
                if result["reason"].is_string() {
                    ev["reason"] = result["reason"].clone();
                }
                if result["request"].is_string() {
                    ev["request"] = result["request"].clone();
                }
                refs.push(ev);
            }
            let mut entry = json!({
                "seq": seq,
                "turn": req_id,
                "created_ms": created_ms,
                "status": status,
                "same_session": body["session"] == self.turn["session"],
                "user": prompt,
                "calls": refs,
            });
            if status == "interrupted" && body["reason"].is_string() {
                entry["reason"] = body["reason"].clone();
            }
            if disclosed {
                entry["reply"] = Value::Null;
                entry["reply_withheld"] = json!("verifiable_references_only");
            } else if status == "done" {
                entry["reply"] = body["answer"].clone();
            }
            if body["business"].is_object() {
                entry["business"] = json!({
                    "state": body["business"]["state"],
                    "unified_state": body["business"]["unified_state"],
                    "request": body["business"]["id"],
                    "revision": body["business"]["revision"],
                });
            }
            let sz = entry.to_string().len() + 2;
            if !items.is_empty() && page_bytes + sz > BYTE_CAP {
                stopped_by_page_cap = true;
                if query.is_none() {
                    break;
                }
                continue;
            }
            page_bytes += sz;
            last_shown_seq = Some(seq);
            items.push(entry);
        }
        let has_older_beyond_window = target_turn.is_none()
            && scanned >= sql_limit
            && match last_scanned_seq {
                Some(lowest_seq) => self.db.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM personal_turns
                        WHERE identity=?1 AND seq<?2 AND status IN ('done','interrupted') AND body->>'result_event' IS NULL AND body->>'resume_id' IS NULL
                    )",
                    params![identity, lowest_seq],
                    |r| r.get::<_, bool>(0),
                )?,
                None => false,
            };
        let next_before_seq = if stopped_by_page_cap {
            last_shown_seq
        } else if has_older_beyond_window {
            last_scanned_seq
        } else {
            None
        };
        let total = if target_turn.is_some() {
            items.len()
        } else if query.is_some() {
            window_matches
        } else {
            total_turns
        };
        let mut result = json!({
            "version": version,
            "before_seq": current_seq,
            "identity": identity,
            "shown": items.len(),
            "items": items,
            "total": total,
        });
        if query.is_some() && (has_older_beyond_window || !cursor.is_null()) {
            result["scan_bounded"] = json!(true);
            result["scan_limit"] = json!(sql_limit);
        }
        if let Some(after_seq) = next_before_seq {
            result["cursor"] = json!({
                "revision": cursor_rev,
                "after": after_seq.to_string(),
            });
        }
        Ok(result)
    }

    fn directory(&self, topic: &str, platform: &Value) -> Result<Value> {
        match topic {
            "coordination" => {
                let snap = director::coordination::owner::snapshot(self.db)?;
                let mut demand = Vec::new();
                for c in snap["conflicts"].as_array().into_iter().flatten() {
                    for r in c["requests"].as_array().into_iter().flatten() {
                        let alt = &c["options"]["move"]["candidate"];
                        demand.push(json!({"agent":c["agent"],"name":c["name"],"project":r["project"],"order":r["order"],
                            "version":r["version"],"priority":r["priority"],"phase":r["phase"],"can_advance":alt["project"]==r["project"] && alt["before"]==r["order"]}));
                    }
                }
                let mut page = json!({"version":sha256_hex(&snap["conflicts"].to_string()),"items":demand,"total":demand.len()});
                paginate(&mut page, "items", &self.args["cursor"])?;
                Ok(page)
            }
            "projects" => {
                let (ver, items) = projects_directory(self.db)?;
                let mut result = json!({"version":ver,"items":items,"total":items.len()});
                paginate(&mut result, "items", &self.args["cursor"])?;
                Ok(result)
            }
            "people" => {
                let snap = availability::snapshot(self.db, &json!({}), None)?;
                let groups = availability::group_memberships(self.db)?;
                let ver = people_directory_version(self.db, &roster_observation(&snap), &groups)?;
                let all_people = snap["people"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let secretary = secretary_id(self.db)?;
                let mut project_staff = 0usize;
                let mut secretary_count = 0usize;
                let mut manager_count = 0usize;
                let mut idle_count = 0usize;
                for p in all_people {
                    let id = p["id"].as_str().unwrap_or_default();
                    let appts = p["appointments"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    if id == secretary {
                        secretary_count += 1;
                    }
                    if appts
                        .iter()
                        .any(|a| a["mode"] == "service" && a["role"] == "manager")
                    {
                        manager_count += 1;
                    }
                    if appts
                        .iter()
                        .any(|a| matches!(a["mode"].as_str(), Some("on_demand" | "resident")))
                    {
                        project_staff += 1;
                    } else if id != secretary && appts.is_empty() {
                        idle_count += 1;
                    }
                }
                let org_summary = json!({
                    "total_people": all_people.len(),
                    "project_staff": project_staff,
                    "secretary_count": secretary_count,
                    "manager_count": manager_count,
                    "idle_count": idle_count,
                });
                let (selected, unresolved, ref_diffs) =
                    select_people_rows(all_people, self.args, self.turn)?;
                let role_filter = self.args["role"].as_str();
                let mut items = Vec::new();
                for p in selected {
                    let id = p["id"].as_str().unwrap_or_default();
                    if let Some(rf) = role_filter {
                        let matches_role = if rf == "person" {
                            id != secretary
                                && p["appointments"].as_array().is_none_or(Vec::is_empty)
                        } else {
                            p["role"] == rf
                                || p["appointments"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .any(|a| a["role"] == rf)
                        };
                        if !matches_role {
                            continue;
                        }
                    }
                    let identity = p["identity"].as_str().unwrap_or_default();
                    let appts: Vec<Value> = p["appointments"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|a| format_appointment_brief(id, a, &groups))
                        .collect();
                    let chat_config = chat_config_brief(self.db, id, identity, platform)?;
                    items.push(json!({
                        "id": id,
                        "identity": identity,
                        "name": p["display_name"],
                        "role": p["role"],
                        "lifecycle": p["lifecycle"],
                        "available": p["availability"],
                        "eligible": p["eligible"],
                        "reason": p["reason"],
                        "active": p["active"],
                        "queued": p["queued"],
                        "appointments": appts,
                        "chat_config": chat_config,
                    }));
                }
                let mut result = json!({
                    "version": ver,
                    "org_summary": org_summary,
                    "items": items,
                    "total": items.len(),
                });
                if !unresolved.is_empty() {
                    result["unresolved"] = json!(unresolved);
                }
                if !ref_diffs.is_empty() {
                    result["reference_diffs"] = json!(ref_diffs);
                }
                page_size(&mut result, "items", &self.args["cursor"], 12)?;
                Ok(result)
            }
            _ => invalid("invalid_chat_view"),
        }
    }

    fn staff_config(&self, resource: &Value, platform: &Value) -> Result<Value> {
        let snap = availability::snapshot(self.db, &json!({}), None)?;
        let groups = availability::group_memberships(self.db)?;
        let ver = people_directory_version(
            self.db,
            snap["observation"].as_str().unwrap_or_default(),
            &groups,
        )?;
        let all_people = snap["people"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let (selected, unresolved, ref_diffs) =
            select_people_rows(all_people, self.args, self.turn)?;
        let project_uid = resource["instance"].as_str();
        let role_filter = self.args["role"].as_str();
        let mut rows = Vec::new();
        for p in selected {
            let id = p["id"].as_str().unwrap_or_default();
            let identity = p["identity"].as_str().unwrap_or_default();
            let name = p["display_name"].as_str().unwrap_or_default();
            let appts = p["appointments"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut person_matched = false;
            for a in appts {
                if let Some(uid) = project_uid {
                    if a["instance"].as_str() != Some(uid) {
                        continue;
                    }
                }
                if let Some(rf) = role_filter {
                    if a["role"].as_str() != Some(rf) {
                        continue;
                    }
                }
                person_matched = true;
                let rt = &a["runtime"];
                let mode = a["mode"].as_str().unwrap_or_default();
                let scope_kind = if mode == "service" {
                    "service_role"
                } else {
                    "project_seat"
                };
                let mut row = json!({
                    "person_id": id,
                    "identity": identity,
                    "name": name,
                    "scope_kind": scope_kind,
                    "mode": mode,
                    "role": a["role"],
                    "project": a["project"],
                    "instance": a["instance"],
                    "configured": {
                        "harness": rt["harness"],
                        "model": rt["model"],
                        "effort": rt["effort"],
                        "profile_revision": rt["profile_revision"],
                        "catalog_revision": rt["catalog_revision"],
                        "model_state": rt["model_state"],
                    },
                    "pending": a["pending_runtime"].as_object().map(|pr| json!({
                        "harness": pr.get("harness"),
                        "model": pr.get("model"),
                        "effort": pr.get("effort"),
                        "model_state": pr.get("model_state"),
                    })),
                    "observed": describe_observation(rt),
                });
                manager_brief(a, &mut row);
                if let Some(uid) = a["instance"].as_str() {
                    row["groups"] = json!(groups
                        .get(&(id.to_owned(), uid.to_owned()))
                        .cloned()
                        .unwrap_or_default());
                }
                rows.push(row);
            }
            let include_chat = match (project_uid, role_filter) {
                (Some(_), _) => person_matched,
                (None, Some("person")) => appts.is_empty(),
                (None, Some(rf)) => person_matched || p["role"] == rf,
                (None, None) => true,
            };
            if include_chat {
                let chat = chat_config_brief(self.db, id, identity, platform)?;
                let chat_obs = personal_chat_observation(self.db, id, identity, &chat)?;
                rows.push(json!({
                    "person_id": id,
                    "identity": identity,
                    "name": name,
                    "scope_kind": "personal_chat",
                    "mode": "chat",
                    "role": p["role"],
                    "project": Value::Null,
                    "instance": Value::Null,
                    "configured": {
                        "state": chat["state"],
                        "origin": chat["origin"],
                        "inherited_from": chat["inherited_from"],
                        "harness": chat["harness"],
                        "model": chat["model"],
                        "effort": chat["effort"],
                        "account": chat["account"],
                        "profile_id": chat["profile_id"],
                        "revision": chat["revision"],
                        "model_state": chat["model_state"],
                    },
                    "pending": Value::Null,
                    "observed": chat_obs,
                }));
            }
        }
        let mut result = json!({
            "version": ver,
            "project": resource["project"],
            "items": rows,
            "total": rows.len(),
        });
        if !unresolved.is_empty() {
            result["unresolved"] = json!(unresolved);
        }
        if !ref_diffs.is_empty() {
            result["reference_diffs"] = json!(ref_diffs);
        }
        page_size(&mut result, "items", &self.args["cursor"], 12)?;
        Ok(result)
    }

    fn residents_view(&self, resource: &Value, platform: &Value) -> Result<Value> {
        let project_filter = resource["project"].as_str();
        let role_filter = self.args["role"].as_str();
        let harness_filter = self.args["harness"].as_str();
        let sec_id = secretary_id(self.db)?;
        let all_agents = Store::query_all_agents(self.db)?;
        let mut dir_rows = Vec::new();
        for a in &all_agents {
            if a.id == "0" || a.id == sec_id {
                continue;
            }
            let effective_role = if a.is_leader {
                "leader"
            } else if a.project_name.is_some() {
                "member"
            } else {
                "person"
            };
            dir_rows.push(json!({
                "id": a.id,
                "identity": a.identity,
                "display_name": a.display_name,
                "role": effective_role,
            }));
        }
        let (selected_dir, unresolved, ref_diffs) =
            select_people_rows(&dir_rows, self.args, self.turn)?;
        let selected_ids: BTreeSet<&str> = selected_dir
            .iter()
            .filter_map(|r| r["id"].as_str())
            .collect();

        let mut items = Vec::new();
        let mut hired_total = 0usize;
        let mut running_hosts_total = 0usize;
        for a in &all_agents {
            if a.id == "0" || a.id == sec_id || !selected_ids.contains(a.id.as_str()) {
                continue;
            }
            if let Some(want_proj) = project_filter {
                if a.project_name.as_deref() != Some(want_proj) {
                    continue;
                }
            }
            let effective_role = if a.is_leader {
                "leader"
            } else if a.project_name.is_some() {
                "member"
            } else {
                "person"
            };
            if let Some(rf) = role_filter {
                if effective_role != rf {
                    continue;
                }
            }
            if let Some(hf) = harness_filter {
                if a.harness.as_deref() != Some(hf) {
                    continue;
                }
            }

            let guard = Store::compute_fire_guards(self.db, &a.id)?;
            let rt_live = &platform["resident_runtime"][&a.id];
            let host_running = rt_live["host_running"] == true;
            let subagent_running = rt_live["subagent_running"] == true;
            let turn_active = rt_live["turn_active"] == true;
            let wakeup_queue_len = rt_live["wakeup_queue_len"].as_u64().unwrap_or(0);
            if a.project_name.is_some() {
                hired_total += 1;
            }
            if host_running {
                running_hosts_total += 1;
            }
            let (proj_uid, proj_status) = if let Some(ref pname) = a.project_name {
                let uid: Option<String> = self
                    .db
                    .query_row(
                        "SELECT uid FROM project_instances WHERE project = ?1",
                        [pname],
                        |r| r.get(0),
                    )
                    .optional()?;
                let pst: Option<String> = self
                    .db
                    .query_row(
                        "SELECT status FROM projects WHERE name = ?1",
                        [pname],
                        |r| r.get(0),
                    )
                    .optional()?;
                (uid, pst)
            } else {
                (None, None)
            };
            let work_seats_count: i64 = self.db.query_row(
                "SELECT count(*) FROM work_boards b
                 WHERE json_extract(b.body,'$.enabled')
                   AND EXISTS(SELECT 1 FROM json_each(b.body,'$.seats') s WHERE s.key = ?1)",
                [&a.id],
                |r| r.get(0),
            )?;
            let safe_last_error = a.last_error.as_deref().map(|err| {
                external_text(err)
                    .unwrap_or_else(|_| "[withheld]".into())
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(160)
                    .collect::<String>()
            });

            items.push(json!({
                "id": a.id,
                "identity": a.identity,
                "display_name": a.display_name,
                "name_revision": a.name_revision,
                "assigned": a.project_name.is_some(),
                "project": a.project_name,
                "instance": proj_uid,
                "project_status": proj_status,
                "is_leader": a.is_leader,
                "role": effective_role,
                "resident_role": a.role,
                "harness": a.harness,
                "model": a.model,
                "sub_model": a.sub_model,
                "lifecycle_status": a.lifecycle_status,
                "host_running": host_running,
                "subagent_running": subagent_running,
                "turn_active": turn_active,
                "wakeup_queue_len": wakeup_queue_len,
                "active_subagents_count": guard.active_subagents,
                "active_exec_jobs_count": guard.active_exec_jobs,
                "busy_reasons": guard.busy_reasons,
                "work_projects_count": work_seats_count,
                "last_heartbeat_ms": a.last_heartbeat_ms,
                "last_error": safe_last_error,
            }));
        }

        let total = items.len();
        let mut result = json!({
            "topic": "residents",
            "project": resource["project"],
            "instance": resource["instance"],
            "total": total,
            "hired_total": hired_total,
            "running_hosts_total": running_hosts_total,
            "items": items,
        });
        if !unresolved.is_empty() {
            result["unresolved"] = json!(unresolved);
        }
        if !ref_diffs.is_empty() {
            result["reference_diffs"] = json!(ref_diffs);
        }
        page_size(&mut result, "items", &self.args["cursor"], 12)?;
        result["shown"] = json!(result["items"].as_array().map_or(0, Vec::len));
        result["truncated"] = json!(result["cursor"].is_object());
        Ok(result)
    }

    fn project(&self, resource: &Value, topic: &str, _platform: &Value) -> Result<Value> {
        if topic == "decisions" && self.secretary() {
            let mut page =
                secretary::answers::decision_page(self.db, resource, &self.args["cursor"])?;
            for row in page["items"].as_array_mut().into_iter().flatten() {
                let title = row["title"]
                    .as_str()
                    .or_else(|| row["outcome"].as_str())
                    .unwrap_or_default();
                *row = json!({"kind":row["kind"],"id":row["id"],"title":display_excerpt(title,160),
                        "phase":row["phase"],"next":row["next"],"updated_ms":row["updated_ms"]});
            }
            page["data_version"] = json!(decisions_fingerprint(
                self.db,
                field(resource, "project")?,
                field(resource, "instance")?
            )?);
            return Ok(page);
        }
        let project = field(resource, "project")?;
        let p = Store::query_project(self.db, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(self.db, &p)?;
        if topic == "tracking" {
            let mut page = tracking(
                self.db,
                project,
                field(resource, "instance")?,
                &self.args["cursor"],
            )?;
            page["version"] = json!(board.version);
            page["project_status"] = json!(p.status);
            return Ok(page);
        }
        if topic == "reports" {
            return self.reports(resource, &board);
        }
        if governance::supports(topic) {
            return governance::read(self, &p, &board, resource);
        }
        if topic == "delegations" {
            let uid = field(resource, "instance")?;
            let sanitize_del = |mut v: Value| -> Value {
                if let Some(obj) = v.as_object_mut() {
                    obj.remove("context");
                    obj.remove("manager_runtime");
                    if let Some(Value::Array(pool)) = obj.get_mut("pool") {
                        for item in pool {
                            if let Some(pobj) = item.as_object_mut() {
                                if let Some(Value::Object(rt)) = pobj.get_mut("runtime") {
                                    rt.remove("source_ref");
                                }
                            }
                        }
                    }
                }
                v
            };
            let mgr = director::appointment(self.db)?;
            let svc_ver: i64 = self.db.query_row(
                "SELECT version FROM secretary_service WHERE slot=1",
                [],
                |r| r.get(0),
            )?;
            let now = now_ms();
            let annotate_del = |mut d: Value, state_col: &str, deadline: i64| -> Value {
                if state_col == "active" {
                    let stale_reason =
                        if !director::authority::nomination_in_term(&d, deadline, now) {
                            Some("expired")
                        } else if mgr["agent"] != d["agent"]
                            || mgr["epoch"] != d["epoch"]
                            || mgr["policy"]["projects"][project] != json!(uid)
                            || !director::authority::in_term(&mgr["policy"], now)
                        {
                            Some("appointment_changed")
                        } else if d["policy_version"] != json!(svc_ver) {
                            Some("manager_configuration_changed")
                        } else if d["leader"] != json!(board.leader)
                            || d["leader"].as_str().is_some_and(|lid| {
                                d["leader_appointment"] != json!(board.appointments.get(lid))
                            })
                        {
                            Some("leader_changed")
                        } else {
                            None
                        };
                    if let Some(why) = stale_reason {
                        d["effective"] = json!(false);
                        d["stale_reason"] = json!(why);
                    } else {
                        d = director::authority::recommendation(d);
                        d["effective"] = json!(true);
                    }
                } else {
                    d["effective"] = json!(false);
                }
                d
            };
            let mut active = Value::Null;
            let mut history = Vec::new();
            let mut decisions = Vec::new();
            if database::has_table(self.db, "staffing_delegations")? {
                if let Some((raw, deadline)) = self
                    .db
                    .query_row(
                        "SELECT body, expires_ms FROM staffing_delegations WHERE uid=?1 AND state='active'",
                        [uid],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .optional()?
                {
                    let d = annotate_del(sanitize_del(stored_json(raw)?), "active", deadline);
                    if d["effective"] == true {
                        active = d;
                    }
                }
                let mut st = self.db.prepare(
                    "SELECT state, expires_ms, body FROM staffing_delegations WHERE uid=?1 ORDER BY created_ms DESC, rowid DESC LIMIT 48",
                )?;
                let rows = st.query_map([uid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        stored_json(r.get(2)?)?,
                    ))
                })?;
                for r in rows {
                    let (st_col, exp_ms, body) = r?;
                    history.push(annotate_del(sanitize_del(body), &st_col, exp_ms));
                }
            }
            if database::has_table(self.db, "staffing_decisions")? {
                let mut st = self.db.prepare(
                    "SELECT body FROM staffing_decisions WHERE uid=?1 ORDER BY created_ms DESC, rowid DESC LIMIT 24",
                )?;
                let rows = st.query_map([uid], |r| stored_json(r.get(0)?))?;
                for r in rows {
                    decisions.push(sanitize_del(r?));
                }
            }
            let needs = shortages::list(self.db, uid)?;
            let data_ver = delegations_fingerprint(self.db, uid, board.version)?;
            let cursor_rev =
                sha256_hex(&json!(["delegations_v1", project, uid, &data_ver]).to_string());
            let total = history.len();
            let mut result = json!({
                "project": project,
                "instance": uid,
                "project_status": p.status,
                "version": board.version,
                "policy_version": svc_ver,
                "active": active,
                "needs": needs,
                "decisions": decisions,
                "data_version": data_ver,
                "topic": "delegations",
                "total": total,
                "items": history,
            });
            page_size_with_revision(&mut result, "items", &self.args["cursor"], 12, cursor_rev)?;
            let shown = result["items"].as_array().map_or(0, Vec::len);
            result["shown"] = json!(shown);
            result["truncated"] = json!(result["cursor"].is_object());
            return Ok(result);
        }
        if topic == "deliveries" {
            let uid = field(resource, "instance")?;
            let mut s = self
                .db
                .prepare("SELECT body FROM delivery_orders WHERE uid=? ORDER BY rowid DESC")?;
            let rows = s.query_map([uid], |row| stored_json(row.get(0)?))?;
            let mut items = Vec::new();
            for order in rows {
                let o = order?;
                items.push(json!({"delivery":o["id"],"method":o["method"],"status":o["state"],
                    "revision":o["source"]["revision"],"step":o["step"],"serial":o["serial"],"updated_ms":o["updated_ms"]}));
            }
            let mut result = json!({"items":items,"version":board.version});
            paginate(&mut result, "items", &self.args["cursor"])?;
            result["data_version"] = json!(deliveries_fingerprint(self.db, uid, board.version)?);
            return Ok(result);
        }
        if topic == "versions" {
            let uid = field(resource, "instance")?;
            let clean_text = |v: &Value, max_chars: usize| -> String {
                display_excerpt(v.as_str().unwrap_or_default(), max_chars)
            };
            let data_ver =
                versions_fingerprint(self.db, uid, board.version, p.snapshot_id.is_some())?;
            if p.snapshot_id.is_none() {
                if !self.args["cursor"].is_null() {
                    return invalid("invalid_cursor");
                }
                return Ok(json!({
                    "project": project,
                    "instance": uid,
                    "project_status": p.status,
                    "project_kind": "git_hub",
                    "version": board.version,
                    "data_version": data_ver,
                    "topic": "versions",
                    "total": 0,
                    "shown": 0,
                    "truncated": false,
                    "items": [],
                    "note": "git_hub_project_has_no_formal_snapshot_versions",
                }));
            }
            let head = promotion::head(self.db, uid)?;
            let head_rev = head["revision"].as_i64().unwrap_or(1);
            let mut items = Vec::new();
            if let Some(raw_rev) = self.args.get("target_revision").filter(|v| !v.is_null()) {
                let want_rev = integer(Some(raw_rev), 1, i64::MAX, "invalid_target_revision")?;
                if !self.args["cursor"].is_null() {
                    return invalid("invalid_cursor");
                }
                match promotion::get(self.db, uid, want_rev) {
                    Ok(rec) => {
                        items.push(json!({
                            "revision": want_rev,
                            "is_head": want_rev == head_rev,
                            "action": rec["action"],
                            "snapshot_id": rec["snapshot_id"],
                            "root": rec["root"],
                            "approved_revision": rec["approved_revision"],
                            "target_revision": rec["target_revision"],
                            "order_id": rec["order_id"],
                            "order_version": rec["order_version"],
                            "outcome": rec["outcome"].as_str().map(|_| clean_text(&rec["outcome"], 160)),
                            "note": rec["note"].as_str().map(|_| clean_text(&rec["note"], 160)),
                            "created_ms": rec["created_ms"],
                        }));
                    }
                    Err(e) if e.code() == "version_not_found" => {}
                    Err(e) => return Err(e),
                }
                return Ok(json!({
                    "project": project,
                    "instance": uid,
                    "project_status": p.status,
                    "project_kind": "snapshot",
                    "version": board.version,
                    "head_revision": head_rev,
                    "head_snapshot_id": head["snapshot_id"],
                    "target_revision": want_rev,
                    "matched": !items.is_empty(),
                    "data_version": data_ver,
                    "topic": "versions",
                    "total": items.len(),
                    "shown": items.len(),
                    "truncated": false,
                    "items": items,
                }));
            }
            if database::has_table(self.db, "snapshot_versions")? {
                let mut stmt = self.db.prepare(
                    "SELECT revision, receipt FROM snapshot_versions WHERE uid=?1 ORDER BY revision DESC",
                )?;
                let rows = stmt.query_map([uid], |r| {
                    Ok((r.get::<_, i64>(0)?, stored_json(r.get(1)?)?))
                })?;
                for row in rows {
                    let (rev, rec) = row?;
                    items.push(json!({
                        "revision": rev,
                        "is_head": rev == head_rev,
                        "action": rec["action"],
                        "snapshot_id": rec["snapshot_id"],
                        "root": rec["root"],
                        "approved_revision": rec["approved_revision"],
                        "target_revision": rec["target_revision"],
                        "order_id": rec["order_id"],
                        "order_version": rec["order_version"],
                        "outcome": rec["outcome"].as_str().map(|_| clean_text(&rec["outcome"], 120)),
                        "note": rec["note"].as_str().map(|_| clean_text(&rec["note"], 120)),
                        "created_ms": rec["created_ms"],
                    }));
                }
            }
            let base = promotion::get(self.db, uid, 1)?;
            items.push(json!({
                "revision": 1,
                "is_head": head_rev == 1,
                "action": base["action"],
                "snapshot_id": base["snapshot_id"],
                "root": base["root"],
                "approved_revision": Value::Null,
                "target_revision": Value::Null,
                "created_ms": base["created_ms"],
            }));
            let total = items.len();
            let cursor_rev =
                sha256_hex(&json!(["versions_v1", project, uid, &data_ver]).to_string());
            let mut result = json!({
                "project": project,
                "instance": uid,
                "project_status": p.status,
                "project_kind": "snapshot",
                "version": board.version,
                "head_revision": head_rev,
                "head_snapshot_id": head["snapshot_id"],
                "data_version": data_ver,
                "topic": "versions",
                "total": total,
                "items": items,
            });
            page_size_with_revision(&mut result, "items", &self.args["cursor"], 12, cursor_rev)?;
            let shown = result["items"].as_array().map_or(0, Vec::len);
            result["shown"] = json!(shown);
            result["truncated"] = json!(result["cursor"].is_object());
            return Ok(result);
        }
        if topic == "git_operations" {
            let uid = field(resource, "instance")?;
            let mut items = Vec::new();
            if database::has_table(self.db, "git_operations")? {
                let mut stmt = self.db.prepare(
                    "SELECT id,state,request_id,binding,digest,created_ms,approved_ms,reserved_ms,
                            issued_ms,used_ms,revoked_ms,candidate,receipt
                     FROM git_operations WHERE uid=?1 AND actor='0'
                     ORDER BY created_ms DESC, rowid DESC",
                )?;
                let rows = stmt.query_map([uid], |r| {
                    let op_id: String = r.get(0)?;
                    let state: String = r.get(1)?;
                    let binding = stored_json(r.get(3)?)?;
                    let receipt = r
                        .get::<_, Option<String>>(12)?
                        .map(stored_json)
                        .transpose()?;
                    // Never expose `binding.repository` raw filesystem path to the model.
                    Ok(json!({
                        "operation_id": op_id,
                        "state": state,
                        "request_id": r.get::<_, String>(2)?,
                        "git_mode": binding["operation"],
                        "branch": binding["branch"],
                        "target_ref": binding["target_ref"],
                        "source_commit": binding["source_commit"],
                        "expected_old": binding["expected_old"],
                        "checkout": binding["checkout"],
                        "checkout_commit": binding["checkout_commit"],
                        "digest": r.get::<_, String>(4)?,
                        "created_ms": r.get::<_, i64>(5)?,
                        "approved_ms": r.get::<_, Option<i64>>(6)?,
                        "reserved_ms": r.get::<_, Option<i64>>(7)?,
                        "issued_ms": r.get::<_, Option<i64>>(8)?,
                        "used_ms": r.get::<_, Option<i64>>(9)?,
                        "revoked_ms": r.get::<_, Option<i64>>(10)?,
                        "candidate": r.get::<_, Option<String>>(11)?,
                        "receipt": receipt,
                        "needs_reconciliation": state == "issued",
                    }))
                })?;
                for row in rows {
                    items.push(row?);
                }
            }
            let data_ver = git_operations_fingerprint(self.db, uid, board.version)?;
            let cursor_rev =
                sha256_hex(&json!(["git_ops_v1", project, uid, &data_ver]).to_string());
            let total = items.len();
            let mut result = json!({
                "project": project,
                "instance": uid,
                "project_status": p.status,
                "project_kind": if p.snapshot_id.is_some() { "snapshot" } else { "git_hub" },
                "version": board.version,
                "data_version": data_ver,
                "topic": "git_operations",
                "total": total,
                "items": items,
            });
            page_size_with_revision(&mut result, "items", &self.args["cursor"], 12, cursor_rev)?;
            let shown = result["items"].as_array().map_or(0, Vec::len);
            result["shown"] = json!(shown);
            result["truncated"] = json!(result["cursor"].is_object());
            return Ok(result);
        }
        if topic == "meetings" {
            let uid = field(resource, "instance")?;
            let raw_items = meetings::chat::inspectable_meetings(self.db, uid)?;
            let mut items = Vec::with_capacity(raw_items.len());
            for row in &raw_items {
                let q = &row["question"];
                let safe = |s: &Value, n: usize| display_excerpt(s.as_str().unwrap_or_default(), n);
                let all_failures = row["failed_runs"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let shown_failures: Vec<Value> = all_failures.iter().take(16).cloned().collect();
                items.push(json!({
                    "id": row["id"],
                    "title": safe(&row["topic"], 96),
                    "phase": row["phase"],
                    "goal": row["goal"],
                    "meeting_revision": row["meeting_revision"],
                    "round": row["round"],
                    "question_id": q["question_id"],
                    "question": safe(&q["text"], 256),
                    "revision": q["revision"],
                    "impact": safe(&q["impact"], 160),
                    "options": q["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|o| safe(o, 96))
                        .collect::<Vec<_>>(),
                    "awaiting_answer": q["invitation"].is_number() && q["decision"].is_null(),
                    "stopped": row["stopped"],
                    "cancelled_for": row["cancelled_for"],
                    "failed_runs": shown_failures,
                    "failed_runs_total": all_failures.len(),
                    "next": row["next"],
                    "reopenable": row["reopenable"],
                    "next_responsible": row["next_responsible"],
                }));
            }
            let policy = meetings::chat::current_policy(self.db, uid)?;
            let mut result = json!({
                "project": project,
                "instance": uid,
                "project_status": p.status,
                "version": board.version,
                "topic": "meetings",
                "policy": policy,
                "items": items,
                "total": items.len(),
            });
            page_size(&mut result, "items", &self.args["cursor"], 3)?;
            let shown = result["items"].as_array().map_or(0, Vec::len);
            result["shown"] = json!(shown);
            result["truncated"] = json!(result["cursor"].is_object());
            result["data_version"] = json!(meetings_fingerprint(
                self.db,
                uid,
                board.version,
                &p.status
            )?);
            return Ok(result);
        }
        if topic == "briefing" {
            let mut page =
                secretary::briefing::chat(self.db, resource, &self.args["cursor"], board.version)?;
            for item in page["items"].as_array_mut().into_iter().flatten() {
                item["title"] = json!(display_excerpt(
                    item["title"].as_str().unwrap_or_default(),
                    128
                ));
            }
            page["topic"] = json!("briefing");
            page["acknowledgement"] = json!("No read marker changed. Ctrl+B on the local terminal marks the full briefing read after its final page.");
            return Ok(page);
        }
        // These are facts about an authorized project, not a grant to change its roster.
        let describe_team = |page: &mut Value| {
            if self.secretary() {
                page["board_enabled"] = json!(board.enabled);
                page["project_kind"] = json!(if p.snapshot_id.is_some() {
                    "snapshot"
                } else {
                    "git_hub"
                });
            }
        };
        if topic == "candidates" {
            let availability = availability::snapshot(
                self.db,
                &json!({"project":project,"expected_instance":resource["instance"]}),
                None,
            )?;
            let mut candidates = Vec::new();
            let mut already_on_team = Vec::new();
            let mut ineligible = Vec::new();
            for p in availability["people"].as_array().into_iter().flatten() {
                let eligible = p["eligible"] == true;
                let avail = p["availability"].as_str().unwrap_or_default();
                let reason = p["reason"].as_str().unwrap_or_default();
                if eligible && matches!(avail, "idle" | "shareable") {
                    candidates.push(json!({
                        "id": p["id"],
                        "identity": p["identity"],
                        "name": p["display_name"],
                        "availability": avail,
                        "reason": if avail == "shareable" { "cross_project_shareable" } else { reason },
                        "active": p["active"],
                        "queued": p["queued"],
                    }));
                } else if reason == "already_on_team" {
                    already_on_team.push(json!({
                        "id": p["id"],
                        "identity": p["identity"],
                        "name": p["display_name"],
                        "role": p["role"],
                        "availability": avail,
                        "reason": "already_on_team",
                    }));
                } else {
                    ineligible.push(json!({
                        "id": p["id"],
                        "identity": p["identity"],
                        "name": p["display_name"],
                        "role": p["role"],
                        "availability": avail,
                        "reason": reason,
                        "active": p["active"],
                        "queued": p["queued"],
                    }));
                }
            }
            candidates.sort_by_key(|p| p["availability"] != "idle");
            let cand_rev = sha256_hex(
                &json!([
                    "cand_v2",
                    project,
                    resource["instance"],
                    board.version,
                    &candidates
                ])
                .to_string(),
            );
            let team_rev = sha256_hex(
                &json!([
                    "team_v2",
                    project,
                    resource["instance"],
                    board.version,
                    &already_on_team
                ])
                .to_string(),
            );
            let inelig_rev = sha256_hex(
                &json!([
                    "inelig_v2",
                    project,
                    resource["instance"],
                    board.version,
                    &ineligible
                ])
                .to_string(),
            );
            let mut cand_offset = 0usize;
            let mut team_offset = 0usize;
            let mut inelig_offset = 0usize;
            let mut active_section = "cand";
            if !self.args["cursor"].is_null() {
                models::check_fields(&self.args["cursor"], &["revision", "offset"])?;
                let rev_tok = field(&self.args["cursor"], "revision")?;
                if let Some(rest) = rev_tok.strip_prefix("team:") {
                    if rest != team_rev {
                        return conflict("chat_page_changed");
                    }
                    if already_on_team.is_empty() {
                        return invalid("invalid_cursor");
                    }
                    team_offset = integer(
                        self.args["cursor"].get("offset"),
                        1,
                        already_on_team.len() as i64,
                        "invalid_cursor",
                    )? as usize;
                    active_section = "team";
                } else if let Some(rest) = rev_tok.strip_prefix("inelig:") {
                    if rest != inelig_rev {
                        return conflict("chat_page_changed");
                    }
                    if ineligible.is_empty() {
                        return invalid("invalid_cursor");
                    }
                    inelig_offset = integer(
                        self.args["cursor"].get("offset"),
                        1,
                        ineligible.len() as i64,
                        "invalid_cursor",
                    )? as usize;
                    active_section = "inelig";
                } else {
                    let raw_rev = rev_tok.strip_prefix("cand:").unwrap_or(rev_tok);
                    if raw_rev != cand_rev {
                        return conflict("chat_page_changed");
                    }
                    if candidates.is_empty() {
                        return invalid("invalid_cursor");
                    }
                    cand_offset = integer(
                        self.args["cursor"].get("offset"),
                        1,
                        candidates.len() as i64,
                        "invalid_cursor",
                    )? as usize;
                }
            }
            let slice_section = |rows: &[Value],
                                 off: usize,
                                 limit: usize,
                                 max_bytes: usize|
             -> (Vec<Value>, usize) {
                let max_e = (off + limit).min(rows.len());
                let mut out = Vec::new();
                let mut used = 0usize;
                let mut end = off;
                for item in &rows[off..max_e] {
                    let sz = item.to_string().len() + 2;
                    if !out.is_empty() && used + sz > max_bytes {
                        break;
                    }
                    used += sz;
                    end += 1;
                    out.push(item.clone());
                }
                (out, end)
            };
            let cand_total = candidates.len();
            let team_total = already_on_team.len();
            let inelig_total = ineligible.len();
            let (cand_page, cand_end) = slice_section(&candidates, cand_offset, 24, 8_192);
            let (team_page, team_end) = slice_section(&already_on_team, team_offset, 16, 2_048);
            let (inelig_page, inelig_end) = slice_section(&ineligible, inelig_offset, 16, 2_048);
            let mut result = json!({
                "project": project,
                "project_status": p.status,
                "version": board.version,
                "observation": availability["observation"],
                "topic": topic,
                "people": cand_page,
                "total": cand_total,
                "offset": cand_offset,
                "shown": cand_end.saturating_sub(cand_offset),
                "already_on_team": team_page,
                "already_on_team_total": team_total,
                "already_on_team_offset": team_offset,
                "already_on_team_shown": team_end.saturating_sub(team_offset),
                "ineligible": inelig_page,
                "ineligible_total": inelig_total,
                "ineligible_offset": inelig_offset,
                "ineligible_shown": inelig_end.saturating_sub(inelig_offset),
            });
            describe_team(&mut result);
            if cand_end < cand_total {
                let c = json!({"revision": format!("cand:{cand_rev}"), "offset": cand_end});
                result["candidates_cursor"] = c.clone();
                if active_section == "cand" {
                    result["cursor"] = c;
                }
            }
            if team_end < team_total {
                let c = json!({"revision": format!("team:{team_rev}"), "offset": team_end});
                result["already_on_team_cursor"] = c.clone();
                if active_section == "team" {
                    result["cursor"] = c;
                }
            }
            if inelig_end < inelig_total {
                let c = json!({"revision": format!("inelig:{inelig_rev}"), "offset": inelig_end});
                result["ineligible_cursor"] = c.clone();
                if active_section == "inelig" {
                    result["cursor"] = c;
                }
            }
            return Ok(result);
        }
        if matches!(topic, "progress" | "attention") {
            let mut page = self.progress_orders(resource, topic, &p, &board)?;
            // These share the authorized board snapshot and its version. An
            // active project can still have an explicit dispatch pause.
            page["board_enabled"] = json!(board.enabled);
            page["automatic"] = json!(board.automatic);
            page["dispatch_paused"] = json!(board.dispatch.paused());
            return Ok(page);
        }
        if topic == "groups" {
            let uid = field(resource, "instance")?;
            let page = groups::query(
                self.db,
                &json!({"action":"groups.list","project":project,"instance":uid}),
            )?;
            let clean =
                |v: &Value| -> String { display_excerpt(v.as_str().unwrap_or_default(), 96) };
            let roster_names: BTreeMap<String, String> = page["roster"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| {
                    Some((
                        m["agent_id"].as_str()?.to_owned(),
                        clean(&m["display_name"]),
                    ))
                })
                .collect();
            let all_groups = page["groups"].as_array().cloned().unwrap_or_default();
            let mut live_name_counts: BTreeMap<String, usize> = BTreeMap::new();
            for item in &all_groups {
                if item["archived"] != true {
                    if let Some(nm) = item["name"].as_str() {
                        *live_name_counts.entry(people::fold(nm)).or_insert(0) += 1;
                    }
                }
            }
            let data_ver = groups_fingerprint(self.db, project, uid, &board, &p.status)?;

            if let Some(want_raw) = self
                .args
                .get("group")
                .filter(|v| !v.is_null())
                .and_then(Value::as_str)
            {
                let want = want_raw.trim();
                let want_fold = people::fold(want);
                let looks_gid = |s: &str| {
                    s.strip_prefix("G-").is_some_and(|hex| {
                        hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                };
                let has_exact_name = all_groups.iter().any(|g| {
                    g["name"]
                        .as_str()
                        .is_some_and(|n| people::fold(n) == want_fold)
                });
                let embedded_gid = (!has_exact_name)
                    .then(|| {
                        want.split(|c: char| {
                            c.is_whitespace()
                                || matches!(
                                    c,
                                    '·' | '(' | ')' | '[' | ']' | '（' | '）' | ',' | '，'
                                )
                        })
                        .map(str::trim)
                        .find(|tok| {
                            looks_gid(tok)
                                && all_groups
                                    .iter()
                                    .any(|g| g["group_id"].as_str() == Some(*tok))
                        })
                    })
                    .flatten();
                let chosen_gid: Option<String> =
                    if matches!(want_fold.as_str(), "ungrouped" | "未分组") {
                        Some("ungrouped".to_owned())
                    } else if all_groups
                        .iter()
                        .any(|g| g["group_id"].as_str() == Some(want))
                    {
                        Some(want.to_owned())
                    } else if let Some(tok_id) = embedded_gid {
                        Some(tok_id.to_owned())
                    } else {
                        let live_hits: Vec<&Value> = all_groups
                            .iter()
                            .filter(|g| {
                                g["archived"] != true
                                    && g["name"]
                                        .as_str()
                                        .is_some_and(|n| people::fold(n) == want_fold)
                            })
                            .collect();
                        let hits: Vec<&Value> = if !live_hits.is_empty() {
                            live_hits
                        } else {
                            all_groups
                                .iter()
                                .filter(|g| {
                                    g["name"]
                                        .as_str()
                                        .is_some_and(|n| people::fold(n) == want_fold)
                                })
                                .collect()
                        };
                        match hits.as_slice() {
                            [one] => one["group_id"].as_str().map(str::to_owned),
                            [] => None,
                            many => {
                                let candidates: Vec<Value> = many
                                    .iter()
                                    .map(|g| {
                                        let cid = g["contact"].as_str();
                                        json!({
                                            "group_id": g["group_id"],
                                            "name": clean(&g["name"]),
                                            "version": g["version"],
                                            "members": g["members"],
                                            "contact": g["contact"],
                                            "contact_name": cid.and_then(|id| roster_names.get(id)),
                                            "orders": g["orders"],
                                            "blocked": g["blocked"],
                                            "decisions": g["decisions"],
                                            "archived": g["archived"],
                                        })
                                    })
                                    .collect();
                                let total_cands = candidates.len();
                                let cand_rev = sha256_hex(
                                    &json!([
                                        "group_ambig_v1",
                                        project,
                                        uid,
                                        &want_fold,
                                        &data_ver,
                                        &candidates
                                    ])
                                    .to_string(),
                                );
                                let mut ambig_res = json!({
                                    "project": project,
                                    "instance": uid,
                                    "project_status": p.status,
                                    "version": board.version,
                                    "group_version": page["version"],
                                    "data_version": data_ver,
                                    "topic": "groups",
                                    "found": false,
                                    "reason": "ambiguous_group",
                                    "query": want,
                                    "candidates": candidates,
                                    "total": total_cands,
                                });
                                page_size_with_revision(
                                    &mut ambig_res,
                                    "candidates",
                                    &self.args["cursor"],
                                    12,
                                    cand_rev,
                                )?;
                                let shown_cands =
                                    ambig_res["candidates"].as_array().map_or(0, Vec::len);
                                ambig_res["shown"] = json!(shown_cands);
                                ambig_res["truncated"] = json!(ambig_res["cursor"].is_object());
                                return Ok(ambig_res);
                            }
                        }
                    };

                let Some(gid) = chosen_gid else {
                    if !self.args["cursor"].is_null() {
                        return invalid("invalid_cursor");
                    }
                    return Ok(json!({
                        "project": project,
                        "instance": uid,
                        "project_status": p.status,
                        "version": board.version,
                        "group_version": page["version"],
                        "data_version": data_ver,
                        "topic": "groups",
                        "found": false,
                        "reason": "group_not_found",
                        "query": want,
                        "total": 0,
                        "shown": 0,
                        "truncated": false,
                    }));
                };

                let det = groups::query(
                    self.db,
                    &json!({
                        "action": "groups.detail",
                        "project": project,
                        "instance": uid,
                        "group_id": gid,
                    }),
                )?;
                let sanitize_orders = |arr: &Value| -> Vec<Value> {
                    arr.as_array()
                        .into_iter()
                        .flatten()
                        .map(|o| {
                            json!({
                                "order_id": o["order_id"],
                                "outcome": clean(&o["outcome"]),
                                "state": o["state"],
                                "phase": o["phase"],
                                "owner": if o["owner_verified"] == true { o["owner"].clone() } else { Value::Null },
                                "group_id": o["group_id"],
                                "collaborators": o["collaborators"],
                                "blocked": o["blocked"],
                                "decision": o["decision"],
                            })
                        })
                        .collect()
                };
                let all_members: Vec<Value> = det["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|m| {
                        let m_groups = m["groups"]
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let shown_m_groups: Vec<Value> = m_groups.iter().take(8).cloned().collect();
                        json!({
                            "agent_id": m["agent_id"],
                            "identity": m["identity"],
                            "name": clean(&m["display_name"]),
                            "role": m["role"],
                            "mode": m["mode"],
                            "groups": shown_m_groups,
                            "groups_total": m_groups.len(),
                            "groups_truncated": m_groups.len() > shown_m_groups.len(),
                            "joined_ms": m["joined_ms"],
                        })
                    })
                    .collect();
                let all_orders = sanitize_orders(&det["orders"]);
                let all_collab = sanitize_orders(&det["collaborating"]);
                let members_rev = sha256_hex(
                    &json!([
                        "group_members_v1",
                        project,
                        uid,
                        &gid,
                        &data_ver,
                        &all_members
                    ])
                    .to_string(),
                );
                let orders_rev = sha256_hex(
                    &json!([
                        "group_orders_v1",
                        project,
                        uid,
                        &gid,
                        &data_ver,
                        &all_orders
                    ])
                    .to_string(),
                );
                let collab_rev = sha256_hex(
                    &json!([
                        "group_collab_v1",
                        project,
                        uid,
                        &gid,
                        &data_ver,
                        &all_collab
                    ])
                    .to_string(),
                );
                let mut members_offset = 0usize;
                let mut orders_offset = 0usize;
                let mut collab_offset = 0usize;
                let mut active_section = "initial";
                if !self.args["cursor"].is_null() {
                    models::check_fields(&self.args["cursor"], &["revision", "offset"])?;
                    let rev_tok = field(&self.args["cursor"], "revision")?;
                    if let Some(rest) = rev_tok.strip_prefix("members:") {
                        if rest != members_rev {
                            return conflict("chat_page_changed");
                        }
                        if all_members.is_empty() {
                            return invalid("invalid_cursor");
                        }
                        members_offset = integer(
                            self.args["cursor"].get("offset"),
                            1,
                            all_members.len() as i64,
                            "invalid_cursor",
                        )? as usize;
                        active_section = "members";
                    } else if let Some(rest) = rev_tok.strip_prefix("collab:") {
                        if rest != collab_rev {
                            return conflict("chat_page_changed");
                        }
                        if all_collab.is_empty() {
                            return invalid("invalid_cursor");
                        }
                        collab_offset = integer(
                            self.args["cursor"].get("offset"),
                            1,
                            all_collab.len() as i64,
                            "invalid_cursor",
                        )? as usize;
                        members_offset = all_members.len();
                        orders_offset = all_orders.len();
                        active_section = "collab";
                    } else {
                        let raw_rev = rev_tok.strip_prefix("orders:").unwrap_or(rev_tok);
                        if raw_rev != orders_rev {
                            return conflict("chat_page_changed");
                        }
                        if all_orders.is_empty() {
                            return invalid("invalid_cursor");
                        }
                        orders_offset = integer(
                            self.args["cursor"].get("offset"),
                            1,
                            all_orders.len() as i64,
                            "invalid_cursor",
                        )? as usize;
                        members_offset = all_members.len();
                        active_section = "orders";
                    }
                }
                let slice_section = |rows: &[Value],
                                     off: usize,
                                     limit: usize,
                                     max_bytes: usize|
                 -> (Vec<Value>, usize) {
                    if off >= rows.len() {
                        return (Vec::new(), rows.len());
                    }
                    let max_e = (off + limit).min(rows.len());
                    let mut out = Vec::new();
                    let mut used = 0usize;
                    let mut end = off;
                    for item in &rows[off..max_e] {
                        let sz = item.to_string().len() + 2;
                        if !out.is_empty() && used + sz > max_bytes {
                            break;
                        }
                        used += sz;
                        end += 1;
                        out.push(item.clone());
                    }
                    (out, end)
                };
                let members_total = all_members.len();
                let orders_total = all_orders.len();
                let collab_total = all_collab.len();
                let (members_page, members_end, members_reported_offset) = match active_section {
                    "initial" => {
                        let (pg, end) = slice_section(&all_members, 0, 24, 4_096);
                        (pg, end, 0usize)
                    }
                    "members" => {
                        let (pg, end) = slice_section(&all_members, members_offset, 24, 6_144);
                        (pg, end, members_offset)
                    }
                    _ => (Vec::new(), members_total, members_total),
                };
                let (orders_page, orders_end, orders_reported_offset) = match active_section {
                    "initial" => {
                        let (pg, end) = slice_section(&all_orders, 0, 24, 4_096);
                        (pg, end, 0usize)
                    }
                    "members" => {
                        let (_, first_orders_end) = slice_section(&all_orders, 0, 24, 4_096);
                        (Vec::new(), first_orders_end, first_orders_end)
                    }
                    "orders" => {
                        let (pg, end) = slice_section(&all_orders, orders_offset, 24, 6_144);
                        (pg, end, orders_offset)
                    }
                    _ => (Vec::new(), orders_total, orders_total),
                };
                let (collab_page, collab_end, collab_reported_offset) = match active_section {
                    "initial" => {
                        let (pg, end) = slice_section(&all_collab, 0, 24, 4_096);
                        (pg, end, 0usize)
                    }
                    "members" | "orders" => {
                        let (_, first_collab_end) = slice_section(&all_collab, 0, 24, 4_096);
                        (Vec::new(), first_collab_end, first_collab_end)
                    }
                    _ => {
                        let (pg, end) = slice_section(&all_collab, collab_offset, 24, 6_144);
                        (pg, end, collab_offset)
                    }
                };
                let members_shown = members_page.len();
                let orders_shown = orders_page.len();
                let collab_shown = collab_page.len();
                let members_more = members_end < members_total;
                let orders_more = orders_end < orders_total;
                let collab_more = collab_end < collab_total;

                let grp_sum = &det["group"];
                let cid = grp_sum["contact"].as_str();
                let mut result = json!({
                    "project": project,
                    "instance": uid,
                    "project_status": p.status,
                    "version": board.version,
                    "group_version": det["version"],
                    "data_version": data_ver,
                    "topic": "groups",
                    "found": true,
                    "group_id": gid,
                    "group": {
                        "group_id": grp_sum["group_id"],
                        "name": clean(&grp_sum["name"]),
                        "version": grp_sum["version"],
                        "archived": grp_sum["archived"],
                        "contact": grp_sum["contact"],
                        "contact_name": cid.and_then(|id| roster_names.get(id)),
                        "members": grp_sum["members"],
                        "orders": grp_sum["orders"],
                        "blocked": grp_sum["blocked"],
                        "decisions": grp_sum["decisions"],
                    },
                    "members": members_page,
                    "members_total": members_total,
                    "members_offset": members_reported_offset,
                    "members_shown": members_shown,
                    "members_truncated": members_more,
                    "orders": orders_page,
                    "orders_total": orders_total,
                    "orders_offset": orders_reported_offset,
                    "orders_shown": orders_shown,
                    "orders_truncated": orders_more,
                    "collaborating": collab_page,
                    "collaborating_total": collab_total,
                    "collaborating_offset": collab_reported_offset,
                    "collaborating_shown": collab_shown,
                    "collaborating_truncated": collab_more,
                    "membership_history_count": det["membership_history"].as_array().map_or(0, Vec::len),
                    "order_history_count": det["order_history"].as_array().map_or(0, Vec::len),
                    "total": orders_total + collab_total,
                    "shown": orders_shown + collab_shown,
                });
                if members_more {
                    let c = json!({"revision": format!("members:{members_rev}"), "offset": members_end});
                    result["members_cursor"] = c.clone();
                    if matches!(active_section, "initial" | "members") {
                        result["cursor"] = c;
                    }
                }
                if orders_more {
                    let c =
                        json!({"revision": format!("orders:{orders_rev}"), "offset": orders_end});
                    result["orders_cursor"] = c.clone();
                    if !result["cursor"].is_object() && active_section != "collab" {
                        result["cursor"] = c;
                    }
                }
                if collab_more {
                    let c =
                        json!({"revision": format!("collab:{collab_rev}"), "offset": collab_end});
                    result["collaborating_cursor"] = c.clone();
                    if !result["cursor"].is_object() {
                        result["cursor"] = c;
                    }
                }
                result["truncated"] = json!(result["cursor"].is_object());
                return Ok(result);
            }

            let mut lines = Vec::new();
            for item in &all_groups {
                if let Some(gid) = item["group_id"].as_str() {
                    let cid = item["contact"].as_str();
                    let is_dup = item["archived"] != true
                        && item["name"].as_str().is_some_and(|n| {
                            live_name_counts.get(&people::fold(n)).copied().unwrap_or(0) > 1
                        });
                    lines.push(json!({
                        "kind": "group",
                        "group_id": gid,
                        "title": clean(&item["name"]),
                        "version": item["version"],
                        "members": item["members"],
                        "contact": item["contact"],
                        "contact_name": cid.and_then(|id| roster_names.get(id)),
                        "orders": item["orders"],
                        "blocked": item["blocked"],
                        "decisions": item["decisions"],
                        "archived": item["archived"],
                        "duplicate_name": is_dup,
                    }));
                }
            }
            if page["ungrouped"].is_object()
                && (page["ungrouped"]["orders"] != 0 || page["ungrouped"]["members"] != 0)
            {
                let u = &page["ungrouped"];
                lines.push(json!({
                    "kind": "group",
                    "group_id": "ungrouped",
                    "title": clean(&u["name"]),
                    "version": u["version"],
                    "members": u["members"],
                    "contact": Value::Null,
                    "contact_name": Value::Null,
                    "orders": u["orders"],
                    "blocked": u["blocked"],
                    "decisions": u["decisions"],
                    "archived": u["archived"],
                    "duplicate_name": false,
                }));
            }
            let cursor_rev = sha256_hex(&json!(["groups_v2", project, uid, &data_ver]).to_string());
            let total = lines.len();
            let mut result = json!({
                "project": project,
                "instance": uid,
                "project_status": p.status,
                "version": board.version,
                "group_version": page["version"],
                "data_version": data_ver,
                "topic": "groups",
                "total": total,
                "lines": lines,
            });
            page_size_with_revision(&mut result, "lines", &self.args["cursor"], 12, cursor_rev)?;
            let shown = result["lines"].as_array().map_or(0, Vec::len);
            result["shown"] = json!(shown);
            result["truncated"] = json!(result["cursor"].is_object());
            return Ok(result);
        }
        let view = secretary::answers::read(
            self.db,
            &json!({"action":"work.answer","project":project,"instance":resource["instance"],"topic":topic}),
        )?;
        let mut result = json!({"project":project,"project_status":p.status,"version":board.version,"topic":topic});
        if topic.starts_with("team_") {
            describe_team(&mut result);
            result["people_version"] = json!(team_people_fingerprint(self.db, &board)?);
        } else if topic == "decisions" {
            result["data_version"] = json!(decisions_fingerprint(
                self.db,
                project,
                field(resource, "instance")?
            )?);
        }
        for k in ["total", "leaders", "people", "lines"] {
            if let Some(v) = view.get(k) {
                result[k] = v.clone()
            }
        }
        if topic == "team_members" {
            let names = secretary::answers::read(
                self.db,
                &json!({"action":"work.answer","project":project,"instance":resource["instance"],"topic":"team_names"}),
            )?;
            let members: Vec<Value> = names["people"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["role"] != "leader")
                .cloned()
                .collect();
            result["people"] = Value::Array(members);
        }
        if self.secretary()
            && matches!(
                topic,
                "team_names" | "team_leader" | "team_members" | "team_load"
            )
            && result["people"].is_array()
        {
            let snap = availability::snapshot(self.db, &json!({}), None)?;
            let groups = availability::group_memberships(self.db)?;
            result["directory_version"] = json!(people_directory_version(
                self.db,
                snap["observation"].as_str().unwrap_or_default(),
                &groups,
            )?);
            let uid = field(resource, "instance")?;
            let by_id: BTreeMap<&str, &Value> = snap["people"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| Some((row["id"].as_str()?, row)))
                .collect();
            for row in result["people"].as_array_mut().into_iter().flatten() {
                let Some(id) = row["agent_id"].as_str().map(str::to_owned) else {
                    continue;
                };
                if let Some(full) = by_id.get(id.as_str()) {
                    row["identity"] = full["identity"].clone();
                    if let Some(appt) = full["appointments"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|a| a["instance"].as_str() == Some(uid))
                    {
                        row["runtime"] = format_appointment_brief(&id, appt, &groups);
                    }
                }
                row["groups"] = json!(groups
                    .get(&(id, uid.to_owned()))
                    .cloned()
                    .unwrap_or_default());
            }
        }
        if result["people"].is_array() {
            paginate(&mut result, "people", &self.args["cursor"])?;
        } else if !self.args["cursor"].is_null() {
            return invalid("invalid_cursor");
        }
        Ok(result)
    }

    fn progress_orders(
        &self,
        resource: &Value,
        topic: &str,
        p: &ProjectRecord,
        board: &Board,
    ) -> Result<Value> {
        const PAGE_LIMIT: usize = 12;
        const BYTE_CAP: usize = 8_192;

        let project = field(resource, "project")?;
        let uid = field(resource, "instance")?;
        let activity_ver = project_activity_fingerprint(self.db, project, uid)?;
        let summary = secretary::overview::read(
            self.db,
            &json!({"view":"project","project":project,"instance":uid}),
        )?;
        let project_header = json!({
            "kind": "project",
            "project": summary["project"],
            "total": summary["total"],
            "attention": summary["attention"],
            "decisions": summary["decisions"],
        });

        let profiles = secretary::overview_people(self.db)?;
        let activity = secretary::Activity::load(self.db, project, board)?;
        let live_run_orders: BTreeSet<String> = {
            let mut st = self.db.prepare(
                "SELECT DISTINCT order_id FROM work_runs WHERE project=?1 AND ended_ms IS NULL",
            )?;
            let rows = st.query_map([project], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
        };
        let classified: Vec<_> = secretary::order_activity(board, &activity, &p.status, &profiles)
            .enumerate()
            .map(|(idx, (o, act))| (idx, o, act))
            .collect();

        // Single-order detail lookup (`order_id` supplied).
        if let Some(target_oid) = self
            .args
            .get("order_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some(&(idx, o, ref act)) = classified.iter().find(|(_, o, _)| o.id == target_oid)
            else {
                return Ok(json!({
                    "project": project,
                    "instance": uid,
                    "project_status": p.status,
                    "version": board.version,
                    "activity_version": activity_ver,
                    "topic": topic,
                    "found": false,
                    "reason": "work_order_not_found",
                    "order_id": target_oid,
                    "order": Value::Null,
                    "board_total": board.orders.len(),
                    "total": 0,
                    "shown": 0,
                    "truncated": false,
                    "truncation_reason": Value::Null,
                    "lines": [project_header],
                }));
            };
            let owner_verified = profiles
                .get(&o.owner)
                .is_some_and(|(_, ident)| board.owner_verified(o, ident));
            let owner_name = if owner_verified {
                profiles
                    .get(&o.owner)
                    .map(|(n, _)| Value::String(display_excerpt(n, 64)))
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            const REL_CAP: usize = 24;
            const BLOCKER_CAP: usize = 16;
            let blockers_count = act.blockers.len();
            let bounded_blockers: Vec<&str> = act
                .blockers
                .iter()
                .take(BLOCKER_CAP)
                .map(String::as_str)
                .collect();
            let open_children_all: Vec<&str> = board
                .orders
                .iter()
                .filter(|c| {
                    c.parent.as_deref() == Some(o.id.as_str())
                        && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                })
                .map(|c| c.id.as_str())
                .collect();
            let dependent_orders_all: Vec<&str> = board
                .orders
                .iter()
                .filter(|d| {
                    !matches!(d.state.as_str(), "ACCEPTED" | "CANCELLED")
                        && d.depends_on.iter().any(|dep| dep == &o.id)
                })
                .map(|d| d.id.as_str())
                .collect();
            let open_children_count = open_children_all.len();
            let dependent_orders_count = dependent_orders_all.len();
            let depends_on_count = o.depends_on.len();
            let meetings_count = o.meeting_waits.len();
            let open_children: Vec<&str> = open_children_all.into_iter().take(REL_CAP).collect();
            let dependent_orders: Vec<&str> =
                dependent_orders_all.into_iter().take(REL_CAP).collect();
            let depends_on: Vec<&str> = o
                .depends_on
                .iter()
                .take(REL_CAP)
                .map(String::as_str)
                .collect();
            let meetings: Vec<&str> = o
                .meeting_waits
                .iter()
                .take(REL_CAP)
                .map(String::as_str)
                .collect();
            let rel_truncated = open_children_count > REL_CAP
                || dependent_orders_count > REL_CAP
                || depends_on_count > REL_CAP
                || meetings_count > REL_CAP;
            let cancel_blocker = super::plans::order::order_cancel_blocker(
                p,
                board,
                o,
                live_run_orders.contains(&o.id),
            );
            self.mark_disclosure(
                &json!({"project":project,"instance":uid}),
                topic,
                &json!({"version":board.version,"order_id":o.id,"revision":o.version}),
            )?;
            let mut detail = json!({
                "kind": "order",
                "order_id": o.id,
                "order_kind": if o.parent.is_some() { "subtask" } else { "goal" },
                "parent": o.parent,
                "queue_position": idx + 1,
                "version": o.version,
                "title": display_excerpt(&o.outcome, 200),
                "scope": display_excerpt(&o.scope, 512),
                "acceptance": display_excerpt(&o.acceptance, 512),
                "phase": act.phase,
                "state": o.state,
                "next": act.next,
                "owner": if owner_verified { o.owner.as_str() } else { "" },
                "owner_name": owner_name,
                "actor": act.actor,
                "hold": o.hold,
                "approval": o.approval,
                "blockers": bounded_blockers,
                "blockers_count": blockers_count,
                "blockers_truncated": blockers_count > BLOCKER_CAP,
                "depends_on": depends_on,
                "depends_on_count": depends_on_count,
                "depends_on_truncated": depends_on_count > REL_CAP,
                "open_children": open_children,
                "open_children_count": open_children_count,
                "open_children_truncated": open_children_count > REL_CAP,
                "dependent_orders": dependent_orders,
                "dependent_orders_count": dependent_orders_count,
                "dependent_orders_truncated": dependent_orders_count > REL_CAP,
                "meetings": meetings,
                "meetings_count": meetings_count,
                "meetings_truncated": meetings_count > REL_CAP,
                "updated_ms": activity.updated.get(&o.id),
                "cancellable": cancel_blocker.is_none(),
                "cancel_blocker": cancel_blocker,
            });
            if self.secretary() {
                describe_progress(self.db, uid, board, o, &mut detail)?;
            }
            if self.secretary()
                && owner_verified
                && o.run.is_none()
                && !live_run_orders.contains(&o.id)
            {
                scheduling::decisions(self.db, uid, board, o, &mut detail)?;
            }
            let mut brief_line = json!({
                "kind": "order",
                "order_id": o.id,
                "order_kind": detail["order_kind"],
                "parent": o.parent,
                "queue_position": idx + 1,
                "version": o.version,
                "title": display_excerpt(&o.outcome, 96),
                "phase": act.phase,
                "state": o.state,
                "next": act.next,
                "owner": detail["owner"],
                "owner_name": detail["owner_name"],
                "actor": act.actor,
                "blockers": bounded_blockers,
                "blockers_count": blockers_count,
                "blockers_truncated": blockers_count > BLOCKER_CAP,
                "open_children_count": open_children_count,
                "dependent_orders_count": dependent_orders_count,
                "cancellable": cancel_blocker.is_none(),
                "cancel_blocker": cancel_blocker,
            });
            for key in ["owner_role", "execution_attempt"] {
                if let Some(value) = detail.get(key) {
                    brief_line[key] = value.clone();
                }
            }
            // This exact order read has already recorded its disclosure.
            // Keep authored questions out of the progress list and brief rows.
            // The suggested next action may concern a separate parent hold.
            if self.secretary() && owner_verified && !live_run_orders.contains(&o.id) {
                if let Some(question) = order_question(o) {
                    detail["order_question"] = question;
                }
            }
            if self.secretary() && act.phase == "failed" {
                let f = failure(self.db, project, uid, o)?;
                detail["failure_receipt"] = f.clone();
                brief_line["failure_receipt"] = f;
            }
            return Ok(json!({
                "project": project,
                "instance": uid,
                "project_status": p.status,
                "version": board.version,
                "activity_version": activity_ver,
                "topic": topic,
                "found": true,
                "order_id": target_oid,
                "order": detail,
                "board_total": board.orders.len(),
                "total": 1,
                "shown": 1,
                "truncated": rel_truncated,
                "truncation_reason": if rel_truncated { json!("relationship_preview_limit") } else { Value::Null },
                "lines": [project_header, brief_line],
            }));
        }

        // Paginated queue / order list in stable 1-based `queue_position` order.
        let effective_filter = self.args["filter"]
            .as_str()
            .unwrap_or(if topic == "attention" {
                "attention"
            } else {
                "all"
            });
        let query = self.args["query"].as_str().map(people::fold);

        let mut matching = Vec::new();
        for &(idx, o, ref act) in &classified {
            let matches_stage = match effective_filter {
                "all" => true,
                "queued" => act.phase == "queued",
                "open" => !matches!(act.phase, "accepted" | "cancelled"),
                "active" => matches!(act.phase, "running" | "starting" | "finishing"),
                "blocked" => !act.blockers.is_empty(),
                "attention" => act.attention,
                "decisions" => act.decision,
                "goals" => o.parent.is_none(),
                "subtasks" => o.parent.is_some(),
                phase => act.phase == phase,
            };
            if !matches_stage {
                continue;
            }
            let owner_verified = profiles
                .get(&o.owner)
                .is_some_and(|(_, ident)| board.owner_verified(o, ident));
            let owner_raw_name = if owner_verified {
                profiles.get(&o.owner).map(|(n, _)| n.as_str())
            } else {
                None
            };
            if let Some(ref q) = query {
                let hit = people::fold(&o.id).contains(q)
                    || (owner_verified && people::fold(&o.owner).contains(q))
                    || owner_raw_name.is_some_and(|n| people::fold(n).contains(q));
                if !hit {
                    continue;
                }
            }
            let open_children_count = board
                .orders
                .iter()
                .filter(|c| {
                    c.parent.as_deref() == Some(o.id.as_str())
                        && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                })
                .count();
            let dependent_orders_count = board
                .orders
                .iter()
                .filter(|d| {
                    !matches!(d.state.as_str(), "ACCEPTED" | "CANCELLED")
                        && d.depends_on.iter().any(|dep| dep == &o.id)
                })
                .count();
            let cancel_blocker = super::plans::order::order_cancel_blocker(
                p,
                board,
                o,
                live_run_orders.contains(&o.id),
            );
            const ROW_BLOCKER_CAP: usize = 16;
            let blockers_count = act.blockers.len();
            let bounded_blockers: Vec<&str> = act
                .blockers
                .iter()
                .take(ROW_BLOCKER_CAP)
                .map(String::as_str)
                .collect();
            let mut row = json!({
                "kind": "order",
                "order_id": o.id,
                "order_kind": if o.parent.is_some() { "subtask" } else { "goal" },
                "parent": o.parent,
                "queue_position": idx + 1,
                "version": o.version,
                "phase": act.phase,
                "state": o.state,
                "next": act.next,
                "owner": if owner_verified { o.owner.as_str() } else { "" },
                "owner_name": owner_raw_name.map(|n| display_excerpt(n, 64)),
                "actor": act.actor,
                "hold": o.hold,
                "approval": o.approval,
                "blockers": bounded_blockers,
                "blockers_count": blockers_count,
                "blockers_truncated": blockers_count > ROW_BLOCKER_CAP,
                "open_children_count": open_children_count,
                "dependent_orders_count": dependent_orders_count,
                "updated_ms": activity.updated.get(&o.id),
                "cancellable": cancel_blocker.is_none(),
                "cancel_blocker": cancel_blocker,
            });
            if self.secretary() {
                describe_progress(self.db, uid, board, o, &mut row)?;
            }
            // A pre-v2, explicitly granted read includes the title the
            // operator authorized. Direct reads and v2 pages stay metadata
            // only. record_disclosure classifies legacy titles as bodies.
            if self.turn["dispatch_protocol"] != 2 && !self.direct_read(topic) {
                row["title"] = json!(display_excerpt(&o.outcome, 96));
            }
            if self.secretary() && act.phase == "failed" {
                row["failure_receipt"] = failure(self.db, project, uid, o)?;
            }
            matching.push(row);
        }

        let cursor_rev = sha256_hex(
            &json!([
                "progress_v1",
                project,
                uid,
                board.version,
                &p.status,
                &activity_ver,
                topic,
                effective_filter,
                &query,
            ])
            .to_string(),
        );
        let cursor = &self.args["cursor"];
        let offset = if cursor.is_null() {
            0
        } else {
            models::check_fields(cursor, &["revision", "offset"])?;
            if cursor["revision"] != cursor_rev {
                return conflict("chat_page_changed");
            }
            if matching.is_empty() {
                return invalid("invalid_cursor");
            }
            integer(
                cursor.get("offset"),
                1,
                matching.len() as i64,
                "invalid_cursor",
            )? as usize
        };

        let max_end = (offset + PAGE_LIMIT).min(matching.len());
        let mut end = offset;
        let mut bytes = 0usize;
        let mut hit_byte_cap = false;
        for item in &matching[offset..max_end] {
            let sz = item.to_string().len() + 2;
            if end > offset && bytes + sz > BYTE_CAP {
                hit_byte_cap = true;
                break;
            }
            bytes += sz;
            end += 1;
        }
        let more = end < matching.len();
        let mut page_orders: Vec<Value> = matching[offset..end].to_vec();
        for (idx, row) in page_orders.iter_mut().enumerate() {
            row["page_ordinal"] = json!(idx + 1);
            row["list_ordinal"] = json!(offset + idx + 1);
        }
        let truncation_reason = if !more {
            Value::Null
        } else if hit_byte_cap {
            json!("byte_budget")
        } else {
            json!("page_limit")
        };
        let mut lines = Vec::with_capacity(page_orders.len() + 1);
        lines.push(project_header);
        lines.extend(page_orders.iter().cloned());

        let mut result = json!({
            "project": project,
            "instance": uid,
            "project_status": p.status,
            "version": board.version,
            "activity_version": activity_ver,
            "topic": topic,
            "filter": effective_filter,
            "sort_order": "queue_position",
            "board_total": board.orders.len(),
            "counts": summary["counts"],
            "total": matching.len(),
            "offset": offset,
            "shown": page_orders.len(),
            "truncated": more,
            "truncation_reason": truncation_reason,
            "orders": page_orders,
            "lines": lines,
        });
        if more {
            result["cursor"] = json!({
                "revision": cursor_rev,
                "offset": end,
            });
        }
        Ok(result)
    }
}

// Use the same hydrated owner check on fresh reads and cached evidence.
fn describe_progress(
    db: &Connection,
    uid: &str,
    board: &Board,
    o: &Order,
    row: &mut Value,
) -> Result<()> {
    if o.owner_verified {
        if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") || o.merged_into.is_some() {
            row["owner_role"] = json!("historical_owner");
        } else if board.seats.contains_key(&o.owner) {
            row["owner_role"] = json!(if board.leader(&o.owner) {
                "project_leader"
            } else {
                "project_member"
            });
        }
    }
    // A migration hold can also say pending_reconciliation. Only the
    // board's exact unresolved Run establishes a launch attempt.
    if let Some(run) = &o.reconciliation {
        if o.run.is_none()
            && matches!(o.state.as_str(), "WAITING" | "CANCELLED")
            && assignment::unknown_attempt(db, uid, o, run)?
        {
            row["execution_attempt"] = json!("outcome_unknown");
        }
    }
    Ok(())
}

fn order_question(o: &Order) -> Option<Value> {
    if o.state != "WAITING"
        || o.run.is_some()
        || !o.meeting_waits.is_empty()
        || !o.staffing_waits.is_empty()
        || !o.issues.is_empty()
        || o.issue_wait
        || o.scope_request["status"] == "pending"
    {
        return None;
    }
    let q = o.reportable_question()?;
    if q["asked_by"] != o.owner {
        return None;
    }
    let raw = q["question"].as_str()?;
    let question = display_excerpt(raw, 256);
    let opts = &q["options"];
    // Preserve one-based choice positions. Omit the whole set if a legacy
    // record cannot be validated or a complete preview would be too large.
    let options = crate::store::work::questions::options(&opts["choices"], opts)
        .ok()
        .filter(|choices| choices.to_string().len() <= 3072);
    Some(json!({
        "question_id": q["question_id"], "version": q["version"], "asked_by": o.owner,
        "question": question, "question_truncated": question != raw,
        "options": options, "options_omitted": !opts.is_null() && options.is_none(),
    }))
}

// Only a matching final daemon receipt for the latest attempt can explain
// a failure. Never project arbitrary diagnostic text, notes, or older runs.
fn failure(db: &Connection, project: &str, uid: &str, o: &Order) -> Result<Value> {
    if o.state != "FAILED" || !o.owner_verified {
        return Ok(Value::Null);
    }
    let row=db.query_row(
       "SELECT w.id,w.ended_ms,w.owner,w.result->>'error',l.response->>'state',l.response->>'id',
        e.claim->>'instance',e.claim->>'owner_identity'
        FROM work_runs w LEFT JOIN work_log l ON l.project=w.project AND l.actor=w.owner
           AND l.request_id='internal:finish-'||w.id
        LEFT JOIN run_environments e ON e.run=w.id WHERE w.project=? AND w.order_id=?
        ORDER BY w.rowid DESC LIMIT 1",params![project,o.id],|r|
            Ok(json!({"id":r.get::<_,String>(0)?,"ended_ms":r.get::<_,Option<i64>>(1)?,
                "owner":r.get::<_,String>(2)?,"code":r.get::<_,Option<String>>(3)?,
                "state":r.get::<_,Option<String>>(4)?,"order":r.get::<_,Option<String>>(5)?,
                "instance":r.get::<_,Option<String>>(6)?,"identity":r.get::<_,Option<String>>(7)?}))).optional()?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    if row["owner"] != o.owner
        || row["instance"] != uid
        || row["order"] != o.id
        || row["state"] != "FAILED"
        || row["ended_ms"].is_null()
        || row["code"] != o.note
        || row["identity"] != address::person(db, &o.owner)?.address.identity
    {
        return Ok(Value::Null);
    }
    let reason = secretary::failure_category(&o.note);
    if reason == "run_failed" {
        return Ok(Value::Null);
    }
    Ok(
        json!({"source":"work_run_receipt","run":row["id"],"ended_ms":row["ended_ms"],"cause":reason}),
    )
}

fn projects_directory(db: &Connection) -> Result<(String, Vec<Value>)> {
    let mut names = db.prepare(
        "SELECT project,uid,status FROM project_instances JOIN projects ON name=project ORDER BY project",
    )?;
    let raw = names
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ver = sha256_hex(&json!(raw).to_string());
    let items = raw
        .into_iter()
        .map(|(project, uid, status)| json!({"project":project,"project_ref":uid,"status":status}))
        .collect();
    Ok((ver, items))
}

fn team_people_fingerprint(db: &Connection, board: &Board) -> Result<String> {
    let mut stmt = db.prepare_cached(
        "SELECT identity,revision,display_name FROM person_profiles WHERE agent=?",
    )?;
    let mut rows = Vec::with_capacity(board.seats.len());
    for id in board.seats.keys() {
        let profile = stmt
            .query_row([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .optional()?;
        rows.push((id.as_str(), profile));
    }
    Ok(sha256_hex(&json!(rows).to_string()))
}

fn project_activity_fingerprint(db: &Connection, project: &str, uid: &str) -> Result<String> {
    let mut m = db
        .prepare_cached("SELECT id,phase,body FROM requirement_meetings WHERE uid=? ORDER BY id")?;
    let meetings = m
        .query_map([uid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut w = db.prepare_cached(
        "SELECT w.id,w.ended_ms,w.result,e.session FROM work_runs w
         LEFT JOIN run_environments e ON e.run=w.id
         WHERE w.project=? ORDER BY w.rowid",
    )?;
    let runs = w
        .query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let questions: Vec<(String, String, Option<String>)> =
        if database::has_table(db, "human_questions")? {
            let mut q = db.prepare_cached(
            "SELECT id,status,answer_text FROM human_questions WHERE project_name=? ORDER BY rowid",
        )?;
            let mapped = q.query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
    let stops: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_pauses WHERE uid=?)",
        [uid],
        |r| r.get(0),
    )?;
    let live_runs: Vec<Value> = {
        let mut lr = db.prepare_cached(
            "SELECT w.project,w.owner,w.id,w.result IS NOT NULL,e.session IS NOT NULL
             FROM work_runs w LEFT JOIN run_environments e ON e.run=w.id
             WHERE w.ended_ms IS NULL ORDER BY w.id",
        )?;
        let mapped = lr.query_map([], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, bool>(4)?,
            ]))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let host_off = crate::orchestrator::is_host_mode_off_env();
    Ok(sha256_hex(
        &json!([meetings, runs, questions, stops, live_runs, host_off]).to_string(),
    ))
}

fn canonical_lookup_args(args: &Value, resource: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let has_resolved_project = resource["project"].is_string() && resource["instance"].is_string();
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if v.is_null() {
            continue;
        }
        if (has_resolved_project && k == "project")
            || (k == "filter"
                && ((resource["view"] == "progress" && v == "all")
                    || (resource["view"] == "attention" && v == "attention")))
        {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

fn deliveries_fingerprint(db: &Connection, uid: &str, board_ver: u64) -> Result<String> {
    let rows: Vec<String> = if database::has_table(db, "delivery_orders")? {
        let mut s =
            db.prepare_cached("SELECT body FROM delivery_orders WHERE uid=? ORDER BY rowid DESC")?;
        let mapped = s.query_map([uid], |r| r.get(0))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(sha256_hex(&json!([board_ver, rows]).to_string()))
}

fn versions_fingerprint(
    db: &Connection,
    uid: &str,
    board_ver: u64,
    is_snapshot: bool,
) -> Result<String> {
    if !is_snapshot {
        return Ok(sha256_hex(&json!(["git_hub", uid, board_ver]).to_string()));
    }
    let head = promotion::head(db, uid)?;
    Ok(sha256_hex(&json!([uid, board_ver, head]).to_string()))
}

fn delegations_fingerprint(db: &Connection, uid: &str, board_ver: u64) -> Result<String> {
    let now = now_ms();
    let mut mgr = director::appointment(db)?;
    // Include only this delegation's effective instance in a dynamic scope.
    if mgr["policy"]["scope"] == "organization" {
        if let Some(projects) = mgr["policy"]["projects"].as_object_mut() {
            projects.retain(|_, instance| *instance == uid);
        }
    }
    let mgr_live = mgr["agent"].is_string() && director::authority::in_term(&mgr["policy"], now);
    let svc_ver: i64 = db.query_row(
        "SELECT version FROM secretary_service WHERE slot=1",
        [],
        |r| r.get(0),
    )?;
    let dels: Vec<(String, String, i64, bool, String)> =
        if database::has_table(db, "staffing_delegations")? {
            let mut s = db.prepare_cached(
            "SELECT id, state, expires_ms, body FROM staffing_delegations WHERE uid=?1 ORDER BY id",
        )?;
            let mapped = s.query_map([uid], |r| {
                let exp: i64 = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, exp, exp > now, r.get(3)?))
            })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
    let decs: Vec<(String, String, String)> = if database::has_table(db, "staffing_decisions")? {
        let mut s = db.prepare_cached(
            "SELECT need_id, state, body FROM staffing_decisions WHERE uid=?1 ORDER BY need_id",
        )?;
        let mapped = s.query_map([uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let needs = shortages::list(db, uid)?;
    Ok(sha256_hex(
        &json!([
            uid,
            board_ver,
            mgr["agent"],
            mgr["epoch"],
            mgr["policy"],
            mgr_live,
            svc_ver,
            dels,
            decs,
            needs
        ])
        .to_string(),
    ))
}

fn git_operations_fingerprint(db: &Connection, uid: &str, board_ver: u64) -> Result<String> {
    let rows: Vec<Value> = if database::has_table(db, "git_operations")? {
        let mut s = db.prepare_cached(
            "SELECT id,state,digest,approved_ms,reserved_ms,issued_ms,used_ms,revoked_ms,candidate,receipt
             FROM git_operations WHERE uid=?1 AND actor='0' ORDER BY created_ms DESC, rowid DESC",
        )?;
        let mapped = s.query_map([uid], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
            ]))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(sha256_hex(&json!([uid, board_ver, rows]).to_string()))
}

fn meetings_fingerprint(
    db: &Connection,
    uid: &str,
    board_ver: u64,
    status: &str,
) -> Result<String> {
    let rows: Vec<(String, String, String)> = if database::has_table(db, "requirement_meetings")? {
        let mut s = db.prepare_cached(
            "SELECT id,phase,body FROM requirement_meetings WHERE uid=? ORDER BY id",
        )?;
        let mapped = s.query_map([uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let policy_raw: Option<String> = if database::has_table(db, "meeting_policy")? {
        db.query_row("SELECT body FROM meeting_policy WHERE uid=?1", [uid], |r| {
            r.get(0)
        })
        .optional()?
    } else {
        None
    };
    Ok(sha256_hex(
        &json!([board_ver, status, rows, policy_raw]).to_string(),
    ))
}

fn groups_fingerprint(
    db: &Connection,
    project: &str,
    uid: &str,
    board: &Board,
    status: &str,
) -> Result<String> {
    let activity = project_activity_fingerprint(db, project, uid)?;
    let people = team_people_fingerprint(db, board)?;
    if !database::has_table(db, "work_groups")? {
        return Ok(sha256_hex(
            &json!([board.version, status, activity, people]).to_string(),
        ));
    }
    let groups: Vec<Value> = {
        let mut s = db.prepare_cached(
            "SELECT group_id,version,name,archived,contact,updated_ms FROM work_groups WHERE uid=? ORDER BY group_id",
        )?;
        let mapped = s.query_map([uid], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
            ]))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let members: Vec<Value> = if database::has_table(db, "work_group_members")? {
        let mut s = db.prepare_cached(
            "SELECT seq,group_id,agent,identity,display_name,ended_ms FROM work_group_members WHERE uid=? ORDER BY seq",
        )?;
        let mapped = s.query_map([uid], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ]))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let orders: Vec<Value> = if database::has_table(db, "work_group_orders")? {
        let mut s = db.prepare_cached(
            "SELECT seq,order_id,group_id,collaborators,ended_ms FROM work_group_orders WHERE uid=? ORDER BY seq",
        )?;
        let mapped = s.query_map([uid], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ]))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(sha256_hex(
        &json!([
            board.version,
            status,
            activity,
            people,
            groups,
            members,
            orders
        ])
        .to_string(),
    ))
}

fn decisions_fingerprint(db: &Connection, project: &str, uid: &str) -> Result<String> {
    let summary = secretary::overview::read(
        db,
        &json!({"view":"project","project":project,"instance":uid}),
    )?;
    let activity = project_activity_fingerprint(db, project, uid)?;
    let deliveries = deliveries_fingerprint(db, uid, summary["version"].as_u64().unwrap_or(0))?;
    let director_rows: Vec<(i64, String, Option<String>)> =
        if database::has_table(db, "director_entries")? {
            let mut s = db.prepare_cached(
                "SELECT seq,status,reply FROM director_entries WHERE project=? ORDER BY seq",
            )?;
            let mapped = s.query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
    let shortages: Vec<(String, String, String)> = if database::has_table(db, "staffing_needs")? {
        let mut s =
            db.prepare_cached("SELECT id,state,body FROM staffing_needs WHERE uid=? ORDER BY id")?;
        let mapped = s.query_map([uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(sha256_hex(
        &json!([
            project,
            uid,
            summary["status"],
            summary["version"],
            summary["decisions"],
            summary["updated_ms"],
            activity,
            deliveries,
            director_rows,
            shortages,
        ])
        .to_string(),
    ))
}

fn reports_fingerprint(db: &Connection, project: &str, uid: &str, board: &Board) -> Result<String> {
    let activity = project_activity_fingerprint(db, project, uid)?;
    let people = team_people_fingerprint(db, board)?;
    let log_seq: i64 = if database::has_table(db, "work_log")? {
        db.query_row(
            "SELECT coalesce(max(seq),0) FROM work_log WHERE project=?1",
            [project],
            |r| r.get(0),
        )?
    } else {
        0
    };
    Ok(sha256_hex(
        &json!([board.version, activity, people, log_seq]).to_string(),
    ))
}

fn account_alias(platform: &Value, source_ref: &Value) -> Value {
    if source_ref.is_null() {
        return json!("host login");
    }
    platform["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["source_ref"] == *source_ref && s["available"] == true)
        .and_then(|s| s["alias"].as_str())
        .map(|s| json!(s))
        .unwrap_or(Value::Null)
}

fn describe_observation(rt: &Value) -> Value {
    let status = rt["observation_status"].as_str().unwrap_or_else(|| {
        match rt["model_state"].as_str().unwrap_or("unconfigured") {
            "unverified" => "never_run",
            other => other,
        }
    });
    json!({
        "status": status,
        "verified": status == "observed",
        "actual_model": rt["actual"],
        "sent_effort": rt["sent_effort"],
        "reported_effort": rt["reported_effort"],
        "effort_status": rt["effort_status"],
        "observed_ms": rt["observed_ms"],
        "observed_run": rt["observed_run"],
        "prior_observed_ms": rt["prior_observed_ms"],
        "issue": rt["model_issue"],
    })
}

fn personal_chat_observation(
    db: &Connection,
    id: &str,
    identity: &str,
    chat: &Value,
) -> Result<Value> {
    if chat["state"] == "unconfigured" {
        return Ok(json!({
            "status": "unconfigured",
            "verified": false,
            "issue": Value::Null,
        }));
    }
    if chat["state"] == "unavailable" {
        return Ok(json!({
            "status": "unavailable",
            "verified": false,
            "issue": chat["issue"],
        }));
    }
    let is_sec = id == secretary_id(db)?;
    let prior_obs: Option<Value> = if database::has_table(db, "role_observations")? {
        let (scope, owner) = if is_sec {
            ("", "secretary")
        } else {
            ("chat", identity)
        };
        db.query_row(
            "SELECT body FROM role_observations WHERE scope=?1 AND owner=?2",
            params![scope, owner],
            |r| stored_json(r.get(0)?),
        )
        .optional()?
        .filter(|obs| {
            obs["appointment"]["identity"]
                .as_str()
                .is_none_or(|i| i == identity)
                && obs["appointment"]["person_id"]
                    .as_str()
                    .is_none_or(|p| p == id)
        })
    } else {
        None
    };

    let matching = prior_obs.as_ref().filter(|obs| {
        obs["harness"] == chat["harness"]
            && obs["requested"] == chat["model"]
            && obs["requested_effort"] == chat["effort"]
            && obs["profile_id"] == chat["profile_id"]
            && obs["profile_revision"] == chat["revision"]
    });

    if let Some(obs) = matching {
        let actual = obs["actual"].as_str().filter(|s| !s.is_empty());
        let effort_conflict =
            matches!(obs["effort_status"].as_str(), Some("mismatch" | "rejected"));
        if let Some(act) = actual {
            let h = chat["harness"].as_str().unwrap_or_default();
            let mismatch = effort_conflict
                || chat["model"].as_str().is_some_and(|expected| {
                    expected != act
                        && !(h == "pi"
                            && expected.rsplit_once(':').is_some_and(|(base, lvl)| {
                                base == act
                                    && obs["sent_effort"].as_str() == Some(lvl)
                                    && obs["effort"].as_str() == Some(lvl)
                                    && obs["effort_status"].as_str() == Some("verified")
                            }))
                });
            let st = if mismatch { "mismatch" } else { "observed" };
            return Ok(json!({
                "status": st,
                "verified": st == "observed",
                "actual_model": act,
                "sent_effort": obs["sent_effort"],
                "reported_effort": obs["effort"],
                "effort_status": obs["effort_status"],
                "observed_ms": obs["observed_ms"],
                "observed_run": obs["run"],
                "issue": Value::Null,
            }));
        }
        if effort_conflict {
            return Ok(json!({
                "status": "mismatch",
                "verified": false,
                "actual_model": Value::Null,
                "sent_effort": obs["sent_effort"],
                "reported_effort": obs["effort"],
                "effort_status": obs["effort_status"],
                "observed_ms": obs["observed_ms"],
                "observed_run": obs["run"],
                "issue": Value::Null,
            }));
        }
    }

    if chat["model_state"] == "host_default" {
        return Ok(json!({
            "status": "host_default",
            "verified": false,
            "observed_ms": matching.and_then(|o| o["observed_ms"].as_i64()),
            "issue": chat["issue"],
        }));
    }

    let (launched_turns, last_turn_ms): (i64, Option<i64>) =
        if database::has_table(db, "personal_turns")? {
            db.query_row(
                "SELECT count(*), max(updated_ms) FROM personal_turns
                 WHERE identity=?1 AND coalesce(body->>'starts',0)>0",
                [identity],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        } else {
            (0, None)
        };
    let prior_ms = prior_obs
        .as_ref()
        .and_then(|o| o["observed_ms"].as_i64())
        .or(last_turn_ms);
    let has_prior_activity = launched_turns > 0 || prior_obs.is_some();
    Ok(json!({
        "status": if has_prior_activity { "unobserved" } else { "never_run" },
        "verified": false,
        "prior_observed_ms": prior_ms,
        "issue": chat["issue"],
    }))
}

fn manager_brief(appt: &Value, out: &mut Value) {
    if appt["mode"] == "service" && appt["role"] == "manager" {
        for key in ["scope", "level", "expires_ms", "epoch", "in_term"] {
            out[key] = appt[key].clone();
        }
        if appt["scope"] == "projects" {
            out["projects"] = appt["projects"].clone();
        }
    }
}

fn format_appointment_brief(
    id: &str,
    appt: &Value,
    groups: &BTreeMap<(String, String), Vec<String>>,
) -> Value {
    let rt = &appt["runtime"];
    let mut out = json!({
        "project": appt["project"],
        "instance": appt["instance"],
        "mode": appt["mode"],
        "role": appt["role"],
        "status": appt["status"],
        "harness": rt["harness"],
        "model": rt["model"],
        "effort": rt["effort"],
        "model_state": rt["model_state"],
        "observed": describe_observation(rt),
        "pending_change": appt["pending_change"] == true,
    });
    manager_brief(appt, &mut out);
    if appt["pending_runtime"].is_object() {
        out["pending_runtime"] = json!({
            "harness": appt["pending_runtime"]["harness"],
            "model": appt["pending_runtime"]["model"],
            "effort": appt["pending_runtime"]["effort"],
            "model_state": appt["pending_runtime"]["model_state"],
        });
    }
    if let Some(uid) = appt["instance"].as_str() {
        out["groups"] = json!(groups
            .get(&(id.to_owned(), uid.to_owned()))
            .cloned()
            .unwrap_or_default());
    }
    out
}

fn chat_config_brief(db: &Connection, id: &str, identity: &str, platform: &Value) -> Result<Value> {
    let addr = address::Address {
        id: id.to_owned(),
        identity: identity.to_owned(),
        role: if id == secretary_id(db)? {
            "secretary".into()
        } else {
            "person".into()
        },
        project: None,
        instance: None,
        term: None,
    };
    let mut desc = profile::describe(db, &addr)?;
    let alias = account_alias(platform, &desc["source_ref"]);
    if let Some(obj) = desc.as_object_mut() {
        obj.remove("source_ref");
        obj.insert("account".into(), alias);
    }
    Ok(desc)
}

fn select_people_rows<'a>(
    all: &'a [Value],
    args: &Value,
    turn: &Value,
) -> Result<(Vec<&'a Value>, Vec<Value>, Vec<Value>)> {
    let mut selectors: Vec<&str> = Vec::new();
    if let Some(p) = args["person"].as_str() {
        selectors.push(p);
    }
    if let Some(arr) = args["people"].as_array() {
        for v in arr {
            if let Some(s) = v.as_str() {
                selectors.push(s);
            }
        }
    }
    if selectors.is_empty() {
        return Ok((all.iter().collect(), Vec::new(), Vec::new()));
    }
    let recent_refs = turn["recent_references"]["people"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let saved_digests = turn["reference_name_digests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut selected = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut unresolved = Vec::new();
    let mut ref_diffs = Vec::new();
    let record_ref_diff =
        |ref_entry: &Value, live: &Value, selector: &str, diffs: &mut Vec<Value>| {
            if ref_entry["renamed"] == true
                || ref_entry["identity_replaced"] == true
                || ref_entry["left_project"] == true
                || ref_entry["appointment_changed"] == true
            {
                diffs.push(json!({
                    "query": selector,
                    "id": live["id"],
                    "identity": live["identity"],
                    "current_name": live["display_name"],
                    "renamed": ref_entry["renamed"] == true,
                    "identity_replaced": ref_entry["identity_replaced"] == true,
                    "left_project": ref_entry["left_project"] == true,
                    "appointment_changed": ref_entry["appointment_changed"] == true,
                }));
            }
        };
    for raw in selectors {
        let trimmed = raw.trim();
        let bare_id = trimmed.trim_start_matches('#');
        let folded = people::fold(trimmed);
        let exact_identity: Vec<&Value> = all
            .iter()
            .filter(|r| r["identity"].as_str() == Some(trimmed))
            .collect();
        let matches = if !exact_identity.is_empty() {
            exact_identity
        } else {
            let exact_id: Vec<&Value> = all
                .iter()
                .filter(|r| r["id"].as_str() == Some(bare_id))
                .collect();
            if !exact_id.is_empty() {
                exact_id
            } else {
                let by_name: Vec<&Value> = all
                    .iter()
                    .filter(|r| {
                        r["display_name"]
                            .as_str()
                            .is_some_and(|n| people::fold(n) == folded)
                    })
                    .collect();
                if !by_name.is_empty() {
                    by_name
                } else {
                    let want_digest = sha256_hex(&folded);
                    let renamed_idents: Vec<&str> = saved_digests
                        .iter()
                        .filter(|d| d["name_digest"].as_str() == Some(want_digest.as_str()))
                        .filter_map(|d| d["identity"].as_str())
                        .collect();
                    all.iter()
                        .filter(|r| {
                            r["identity"]
                                .as_str()
                                .is_some_and(|id| renamed_idents.contains(&id))
                        })
                        .collect()
                }
            }
        };
        match matches.as_slice() {
            [one] => {
                if let Some(ref_entry) = recent_refs
                    .iter()
                    .find(|r| r["identity"] == one["identity"] || r["id"] == one["id"])
                {
                    record_ref_diff(ref_entry, one, trimmed, &mut ref_diffs);
                }
                if let Some(id) = one["id"].as_str() {
                    if seen_ids.insert(id.to_owned()) {
                        selected.push(*one);
                    }
                }
            }
            [] => {
                unresolved.push(json!({
                    "query": trimmed,
                    "reason": "identity_replaced_or_not_found",
                }));
            }
            many => {
                unresolved.push(json!({
                    "query": trimmed,
                    "reason": "ambiguous_person",
                    "matches": many.iter().map(|m| json!({
                        "id": m["id"],
                        "identity": m["identity"],
                        "name": m["display_name"],
                        "role": m["role"],
                    })).collect::<Vec<_>>(),
                }));
            }
        }
    }
    Ok((selected, unresolved, ref_diffs))
}

// Resuming the same personal turn starts a fresh secretary process. Its
// run id and timestamp alone do not change who is on the team. Retain all
// configuration, availability and model observation changes, and use the full
// fingerprint for staff_config, which explicitly asks for runtime evidence.
fn roster_observation(snapshot: &Value) -> String {
    let mut people = snapshot["people"].clone();
    for person in people.as_array_mut().into_iter().flatten() {
        let mut secretary = false;
        for seat in person["appointments"].as_array_mut().into_iter().flatten() {
            if seat["mode"] == "service" && seat["role"] == "secretary" {
                secretary = true;
                if let Some(runtime) = seat["runtime"].as_object_mut() {
                    runtime.remove("observed_run");
                    runtime.remove("observed_ms");
                }
            }
        }
        if secretary {
            // This derived hash includes the two volatile fields above.
            if let Some(review) = person["review"].as_object_mut() {
                review.remove("observation");
            }
        }
    }
    sha256_hex(&people.to_string())
}

fn people_directory_version(
    db: &Connection,
    snap_obs: &str,
    groups: &BTreeMap<(String, String), Vec<String>>,
) -> Result<String> {
    let profile_seq: i64 = if database::has_table(db, "chat_profiles")? {
        db.query_row("SELECT coalesce(max(seq),0) FROM chat_profiles", [], |r| {
            r.get(0)
        })?
    } else {
        0
    };
    let catalog_ver = models::version(db)?;
    let group_entries: Vec<(&str, &str, &[String])> = groups
        .iter()
        .map(|((agent, uid), names)| (agent.as_str(), uid.as_str(), names.as_slice()))
        .collect();
    Ok(sha256_hex(
        &json!([snap_obs, profile_seq, catalog_ver, group_entries]).to_string(),
    ))
}

fn history_version(db: &Connection, identity: &str, ceiling_seq: i64) -> Result<String> {
    Ok(history_version_and_count(db, identity, ceiling_seq)?.0)
}

fn history_version_and_count(
    db: &Connection,
    identity: &str,
    ceiling_seq: i64,
) -> Result<(String, usize)> {
    let (cnt, max_seq, max_upd): (i64, i64, i64) = db.query_row(
        "SELECT count(*), coalesce(max(seq),0), coalesce(max(updated_ms),0)
         FROM personal_turns
         WHERE identity=?1 AND seq<?2 AND status IN ('done','interrupted') AND body->>'result_event' IS NULL AND body->>'resume_id' IS NULL",
        params![identity, ceiling_seq],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok((
        sha256_hex(&json!([cnt, max_seq, max_upd]).to_string()),
        cnt.max(0) as usize,
    ))
}

pub(super) fn fresh_for_turn(
    call: &Call<'_>,
    resource: &Value,
    result: &Value,
    turn_seq: Option<i64>,
) -> Result<bool> {
    let db = call.db;
    let Some(view) = resource["view"].as_str() else {
        return Ok(false);
    };
    match view {
        "people" | "staff_config" => {
            if let Some(name) = resource["project"].as_str() {
                let Some(uid) = resource["instance"].as_str() else {
                    return Ok(false);
                };
                if project_ref(db, name, uid).is_err() {
                    return Ok(false);
                }
            }
            let snap = availability::snapshot(db, &json!({}), None)?;
            let groups = availability::group_memberships(db)?;
            let ver = if view == "people" {
                people_directory_version(db, &roster_observation(&snap), &groups)?
            } else {
                people_directory_version(
                    db,
                    snap["observation"].as_str().unwrap_or_default(),
                    &groups,
                )?
            };
            Ok(result["version"] == ver)
        }
        // Models and residents combine DB records with live host/process state, so always re-read fresh across rounds.
        "models" | "residents" => Ok(false),
        "history" => {
            let Some(identity) = result["identity"].as_str() else {
                return Ok(false);
            };
            let ceiling = turn_seq
                .or_else(|| result["before_seq"].as_i64())
                .unwrap_or(i64::MAX);
            Ok(result["version"] == json!(history_version(db, identity, ceiling)?))
        }
        "projects" => Ok(result["version"] == json!(projects_directory(db)?.0)),
        "coordination" => {
            let snap = director::coordination::owner::snapshot(db)?;
            Ok(result["version"] == sha256_hex(&snap["conflicts"].to_string()))
        }
        "deliveries" | "delegations" | "versions" | "git_operations" | "meetings" | "decisions"
        | "groups" | "reports" | "tracking" | "relations" | "issues" | "issue_history"
        | "project_knowledge" => {
            let (Some(name), Some(uid)) =
                (resource["project"].as_str(), resource["instance"].as_str())
            else {
                return Ok(false);
            };
            if project_ref(db, name, uid).is_err() || !result["data_version"].is_string() {
                return Ok(false);
            }
            if view == "decisions" {
                return Ok(result["data_version"] == decisions_fingerprint(db, name, uid)?);
            }
            let Some(p) = Store::query_project(db, name)? else {
                return Ok(false);
            };
            let board = Board::load(db, &p)?;
            let current = match view {
                "tracking" => {
                    if result["version"] != board.version || result["project_status"] != p.status {
                        return Ok(false);
                    }
                    tracking_version(db, name, uid)?.0
                }
                v if governance::supports(v) => governance::fingerprint(db, uid, board.version)?,
                "deliveries" => deliveries_fingerprint(db, uid, board.version)?,
                "delegations" => delegations_fingerprint(db, uid, board.version)?,
                "versions" => {
                    versions_fingerprint(db, uid, board.version, p.snapshot_id.is_some())?
                }
                "git_operations" => git_operations_fingerprint(db, uid, board.version)?,
                "meetings" => meetings_fingerprint(db, uid, board.version, &p.status)?,
                "groups" => groups_fingerprint(db, name, uid, &board, &p.status)?,
                "reports" => reports_fingerprint(db, name, uid, &board)?,
                _ => return Ok(false),
            };
            Ok(result["data_version"] == current)
        }
        _ => {
            let (Some(name), Some(uid)) =
                (resource["project"].as_str(), resource["instance"].as_str())
            else {
                return Ok(false);
            };
            if project_ref(db, name, uid).is_err() {
                return Ok(false);
            }
            if view == "briefing" && secretary::briefing::verify_chat_scope(db, result).is_err() {
                return Ok(false);
            }
            let Some(p) = Store::query_project(db, name)? else {
                return Ok(false);
            };
            let board = Board::load(db, &p)?;
            if result["version"] != board.version {
                return Ok(false);
            }
            if view != "briefing" && result["project_status"] != p.status {
                return Ok(false);
            }
            if view == "candidates" {
                let snap = availability::snapshot(
                    db,
                    &json!({"project": name, "expected_instance": uid}),
                    None,
                )?;
                return Ok(result["observation"] == snap["observation"]);
            }
            if view.starts_with("team_") {
                if result["people_version"] != team_people_fingerprint(db, &board)? {
                    return Ok(false);
                }
                if result["directory_version"].is_string() {
                    let snap = availability::snapshot(db, &json!({}), None)?;
                    let groups = availability::group_memberships(db)?;
                    let ver = people_directory_version(
                        db,
                        snap["observation"].as_str().unwrap_or_default(),
                        &groups,
                    )?;
                    if result["directory_version"] != ver {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            if matches!(view, "progress" | "attention") {
                // A profile or original receipt can change in either direction
                // without a board write. Recheck even previously empty fields.
                let mut names =
                    db.prepare_cached("SELECT display_name FROM person_profiles WHERE agent=?")?;
                for row in result["orders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(result.get("order").filter(|v| v.is_object()))
                {
                    let Some(o) = board.orders.iter().find(|o| row["order_id"] == o.id) else {
                        return Ok(false);
                    };
                    let (owner, name) = if o.owner_verified {
                        let name: String = names.query_row([&o.owner], |r| r.get(0))?;
                        (o.owner.as_str(), json!(display_excerpt(&name, 64)))
                    } else {
                        ("", Value::Null)
                    };
                    let mut facts = json!({});
                    if call.secretary() {
                        describe_progress(db, uid, &board, o, &mut facts)?;
                    }
                    if row["owner"] != owner
                        || row["owner_name"] != name
                        || row["owner_role"] != facts["owner_role"]
                        || row["execution_attempt"] != facts["execution_attempt"]
                    {
                        return Ok(false);
                    }
                }
                return Ok(
                    result["activity_version"] == project_activity_fingerprint(db, name, uid)?
                );
            }
            Ok(true)
        }
    }
}

pub(super) fn observed_people(
    db: &Connection,
    resource: &Value,
    result: &Value,
    call_id: &str,
) -> Result<Vec<Value>> {
    let Some(view) = resource["view"].as_str() else {
        return Ok(vec![]);
    };
    if !matches!(
        view,
        "people"
            | "staff_config"
            | "residents"
            | "groups"
            | "team_names"
            | "team_members"
            | "team_load"
            | "team_leader"
            | "candidates"
    ) {
        return Ok(vec![]);
    }
    let list = if matches!(view, "people" | "staff_config" | "residents") {
        result["items"].as_array()
    } else if view == "groups" {
        result["members"].as_array()
    } else {
        result["people"].as_array()
    };
    let mut stmt =
        db.prepare_cached("SELECT identity,revision FROM person_profiles WHERE agent=?")?;
    let mut out = Vec::new();
    for row in list.into_iter().flatten() {
        let Some(id) = row["id"]
            .as_str()
            .or_else(|| row["agent_id"].as_str())
            .or_else(|| row["person_id"].as_str())
        else {
            continue;
        };
        let Some((identity, profile_rev)): Option<(String, i64)> = stmt
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        else {
            continue;
        };
        let name = row["name"]
            .as_str()
            .or_else(|| row["display_name"].as_str())
            .unwrap_or_default();
        let mut entry = json!({
            "id": id,
            "identity": identity,
            "profile_revision": profile_rev,
            "name": name,
            "role": row["role"],
            "view": view,
            "call_id": call_id,
        });
        if row["identity"] == identity && row["assignee_ref"].is_string() {
            entry["assignee_ref"] = row["assignee_ref"].clone();
        }
        if let Some(project) = resource["project"].as_str() {
            entry["project"] = json!(project);
            entry["instance"] = resource["instance"].clone();
        }
        out.push(entry);
    }
    Ok(out)
}

fn paginate(result: &mut Value, key: &str, cursor: &Value) -> Result<()> {
    page_size(result, key, cursor, 24)
}

fn page_size(result: &mut Value, key: &str, cursor: &Value, limit: usize) -> Result<()> {
    let revision = sha256_hex(&result.to_string());
    page_size_with_revision(result, key, cursor, limit, revision)
}

fn page_size_with_revision(
    result: &mut Value,
    key: &str,
    cursor: &Value,
    limit: usize,
    revision: String,
) -> Result<()> {
    let Some(values) = result[key].as_array() else {
        return Ok(());
    };
    let offset = if cursor.is_null() {
        0
    } else {
        models::check_fields(cursor, &["revision", "offset"])?;
        if cursor["revision"] != revision {
            return conflict("chat_page_changed");
        }
        integer(
            cursor.get("offset"),
            1,
            values.len() as i64,
            "invalid_cursor",
        )? as usize
    };
    let max_end = (offset + limit).min(values.len());
    // Keep serialized payloads compact so multi-page results fit inside the
    // 16 KiB turn_evidence budget and well below the 24 KiB chat_calls limit.
    let byte_cap = if limit <= 12 { 6_144 } else { 14_336 };
    let mut end = offset;
    let mut bytes = 0usize;
    for item in &values[offset..max_end] {
        let sz = item.to_string().len() + 2;
        if end > offset && bytes + sz > byte_cap {
            break;
        }
        bytes += sz;
        end += 1;
    }
    let more = end < values.len();
    result[key] = json!(&values[offset..end]);
    if more {
        result["cursor"] = json!({"revision":revision,"offset":end})
    }
    Ok(())
}

// Only shared tracking, never private chat_open_matters, inquiry texts,
// meeting decisions, pending delegated steps or a message/receipt body.
pub(super) const TRACKING_SCOPE: &str = "m.uid=?1 AND m.id NOT GLOB 'IQ-*' AND m.id NOT GLOB 'RM-*'
    AND NOT EXISTS (SELECT 1 FROM secretary_requests r WHERE r.op=m.op AND json_array_length(r.body,'$.pending')>0)";

fn tracking_version(db: &Connection, project: &str, uid: &str) -> Result<(String, Value)> {
    let settings = secretary::briefing::chat_settings(db, project)?;
    let subscriptions = secretary::briefing::chat_subscriptions(db, project)?;
    // Event handling can update state or a reminder without changing its user revision.
    let (total, signature):(i64,String) = db.query_row(
        &format!("SELECT count(*),json_group_array(json_array(id,revision,state,updated_ms,reminded,since_event) ORDER BY id) FROM secretary_matters m WHERE {TRACKING_SCOPE}"),
        [uid], |r| Ok((r.get(0)?,r.get(1)?)))?;
    let data = json!({"topic":"tracking","project":project,"instance":uid,
        "settings":settings,"subscriptions":subscriptions,"total":total,
        "scope":"project_shared","business_and_read_markers_unchanged":true});
    Ok((
        sha256_hex(&json!(["tracking", data, signature]).to_string()),
        data,
    ))
}

fn tracking(db: &Connection, project: &str, uid: &str, cursor: &Value) -> Result<Value> {
    let (revision, mut page) = tracking_version(db, project, uid)?;
    let total = page["total"].as_i64().unwrap_or_default();
    let offset = if cursor.is_null() {
        0
    } else {
        models::check_fields(cursor, &["revision", "offset"])?;
        if cursor["revision"] != revision {
            return conflict("chat_page_changed");
        }
        integer(cursor.get("offset"), 1, total - 1, "invalid_cursor")?
    };
    let mut stmt = db.prepare(&format!(
        "SELECT id,revision,goal,state,next_action,due_ms,timezone,reminded,order_id,waiting_for,updated_ms
         FROM secretary_matters m WHERE {TRACKING_SCOPE}
         ORDER BY state IN ('done','cancelled'),due_ms IS NULL,due_ms,updated_ms DESC,id LIMIT 12 OFFSET ?2"
    ))?;
    let short = |s: String| display_excerpt(&s, 96);
    let rows = stmt.query_map(params![uid,offset],|r|Ok(json!({
        "matter_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,
        "text":short(r.get(2)?),"state":r.get::<_,String>(3)?,
        "next":short(r.get(4)?),"due_ms":r.get::<_,Option<i64>>(5)?,"timezone":r.get::<_,String>(6)?,
        "reminded":r.get::<_,Option<i64>>(7)?.is_some(),"order_id":r.get::<_,Option<String>>(8)?,
        "waiting_for":r.get::<_,Option<String>>(9)?,"updated_ms":r.get::<_,i64>(10)?
    })))?;
    let mut items = Vec::new();
    let mut bytes = 0;
    for row in rows {
        let item = row?;
        bytes += item.to_string().len();
        if bytes > 11_500 && !items.is_empty() {
            break;
        }
        items.push(item);
    }
    let next = offset + items.len() as i64;
    page["shown"] = json!(items.len());
    page["items"] = json!(items);
    page["truncated"] = json!(next < total);
    page["data_version"] = json!(revision);
    if next < total {
        page["cursor"] = json!({"revision":revision,"offset":next});
    }
    Ok(page)
}
