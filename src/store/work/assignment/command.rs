//! The channel authenticates a local composer turn, never a proposed source.
//! A transport retry may use another call id. An edit has its own human turn
//! and immutable receipt, but keeps the original root operation forever.
use super::*;
use facts::Record;

pub(in crate::store::work) struct Input<'a> {
    pub turn: &'a Value,
    pub live: &'a Value,
    pub call: &'a str,
    pub source: Option<&'a str>,
}

fn reject() -> Error {
    Error::Request("invalid_assignment_arguments".into())
}
fn fields(value: &Value, keys: &[&str]) -> Result<()> {
    models::check_fields(value, keys).map_err(|_| reject())
}

fn check_limits(limits: &Value) -> Result<()> {
    fields(
        limits,
        &[
            "restrictions",
            "work_kind",
            "review",
            "route",
            "meeting_when",
            "reserve_decision",
            "delivery",
            "write_scope",
            "require_independent",
            "no_reply",
            "assignee_ref",
        ],
    )?;
    let mut check = limits.clone();
    if check
        .as_object_mut()
        .unwrap()
        .remove("restrictions")
        .is_some()
    {
        field(limits, "restrictions")?;
    }
    check["action"] = json!("create");
    check["outcome"] = json!("_");
    check["pending"] = json!("unbound");
    check
        .as_object_mut()
        .unwrap()
        .entry("work_kind")
        .or_insert(json!("read_only"));
    action::decode_create(&check, action::Entry::Directory, false)?;
    Ok(())
}

fn patch(r: &mut Record, delta: &Value) -> Result<()> {
    if delta.get("goal").is_some() {
        r.goal = field(delta, "goal")?.to_owned();
    }
    if let Some(intent) = delta.get("intent") {
        if !intent.is_string() {
            return Err(reject());
        }
        r.intent = serde_json::from_value(intent.clone()).map_err(|_| reject())?;
    }
    if let Some(v) = delta.get("paused") {
        r.paused = v.as_bool().ok_or_else(reject)?;
    }
    if let Some(limits) = delta.get("constraints") {
        check_limits(limits)?;
        for (k, v) in limits.as_object().unwrap() {
            r.constraints[k] = v.clone();
        }
        check_limits(&r.constraints)?;
    }
    Ok(())
}

impl Input<'_> {
    fn sources(&self, delta: &Value, bulk: bool) -> Result<Vec<SourceRef>> {
        let turn = field(self.turn, "request_id")?;
        let node = field(self.turn, "origin_node")?;
        let count = self.turn["local_sources"].as_array().map_or(0, Vec::len) as u32;
        let indices = match delta.get("source_indices") {
            Some(indices) => {
                serde_json::from_value::<Vec<u32>>(indices.clone()).map_err(|_| reject())?
            }
            None if bulk && count > 0 => return invalid("select_assignment_sources"),
            None => (1..=count).collect(),
        };
        let mut used = BTreeSet::new();
        indices
            .into_iter()
            .map(|index| {
                if index == 0 || index > count || !used.insert(index) {
                    return Err(reject());
                }
                Ok(SourceRef {
                    origin_node: node.into(),
                    kind: SourceKind::Local,
                    locator: Locator {
                        turn: turn.into(),
                        version: 1,
                        index,
                    },
                    digest: None,
                })
            })
            .collect()
    }

    fn project(&self, db: &Connection, delta: &Value, r: &mut Record) -> Result<()> {
        if delta.get("new_project").is_some() {
            if delta.get("project_ref").is_some() || r.uid.is_some() || r.creation.is_some() {
                return conflict("assignment_project_bound");
            }
            let name = field(delta, "new_project")?;
            validate_project_name(name)?;
            r.project = Some(name.to_owned());
        }
        if let Some(uid) = delta.get("project_ref") {
            let id = uid.as_str().ok_or_else(reject)?;
            if r.uid.as_deref().is_some_and(|old| old != id) || r.creation.is_some() {
                return conflict("assignment_project_bound");
            }
            let frozen = self.turn["project_refs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["project_ref"] == id)
                .ok_or_else(|| Error::Conflict("assignment_project_unavailable".into()))?;
            let name = field(frozen, "project")?;
            if !self
                .live
                .as_array()
                .is_some_and(|list| list.contains(frozen))
                || !secretary::report_access(db, name, id)?
            {
                return conflict("assignment_project_unavailable");
            }
            r.authority["project"] = frozen.clone();
            r.uid = Some(id.to_owned());
            r.project = Some(name.to_owned());
        }
        Ok(())
    }

    fn create(&self, db: &Connection, item: i64, delta: &Value, bulk: bool) -> Result<Record> {
        fields(
            delta,
            &[
                "item",
                "project_ref",
                "new_project",
                "goal",
                "intent",
                "paused",
                "constraints",
                "source_indices",
            ],
        )?;
        let source = self.source.ok_or_else(reject)?;
        if db.prepare("SELECT 1 FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND (item=? OR protocol!=3)")?
            .exists(params![source,item])?{return conflict("assignment_item_reserved")}
        let mut r = Record {
            id: mint_random_hex(16)?,
            revision: 1,
            operation: mint_random_hex(16)?,
            audience: field(&self.turn["to"], "identity")?.into(),
            uid: None,
            project: None,
            creation: None,
            goal: field(delta, "goal")?.into(),
            intent: serde_json::from_value(delta["intent"].clone()).map_err(|_| reject())?,
            constraints: json!({}),
            sources: self.sources(delta, bulk)?,
            reviews: vec![],
            authority: json!({"session":self.turn["session"],"office":self.turn["assignment_office"],
                "capability":self.turn["assignment_capability"]}),
            ceiling: Value::Null,
            needs_appointment: true,
            withdrawn: false,
            paused: false,
            order: None,
            dispatch: None,
        };
        patch(&mut r, delta)?;
        self.project(db, delta, &mut r)?;
        if let Some(uid) = &r.uid {
            r.needs_appointment = facts::leader(db, uid)?.is_none();
        }
        r.ceiling = r.authority.clone();
        Ok(r)
    }

    fn store(&self, db: &Connection, r: &Record, item: i64) -> Result<()> {
        let source = self.source.ok_or_else(reject)?;
        db.execute("INSERT INTO assignments(id,source_id,item,operation_id,issuer,device,audience,origin_turn,
            needs_appointment,authority,revision,bound_uid,created_ms) VALUES(?,?,?,?,'0','local',?,?,?,?,1,?,?)",
            params![r.id,source,item,r.operation,r.audience,field(self.turn,"request_id")?,
                r.needs_appointment,r.ceiling.to_string(),r.uid,now_ms()])?;
        db.execute("INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,assignment_ref)
            VALUES(?,3,'root',?,?,?)",params![source,item,r.operation,r.id])?;
        Ok(())
    }

    fn edit(&self, db: &Connection, args: &Value, withdraw: bool) -> Result<Record> {
        let id = field(args, "assignment_ref")?;
        let rev = args["expected_revision"].as_i64().ok_or_else(reject)?;
        let mut r = facts::load(db, id)?;
        if !r.visible(db, field(&self.turn["to"], "identity")?)? {
            return not_found("assignment_not_found");
        }
        if r.revision != rev || r.withdrawn {
            return conflict("assignment_revision_changed");
        }
        if r.order.is_some() {
            return Ok(r);
        }
        if r.dispatch
            .as_deref()
            .is_some_and(|s| !matches!(s, "unsent" | "cancelled"))
        {
            return conflict("assignment_reconcile_required");
        }
        if !view::shown(db, self.turn, id, rev)? {
            return conflict("assignment_reference_required");
        }
        if withdraw {
            fields(args, &["item", "assignment_ref", "expected_revision"])?;
        } else {
            fields(
                args,
                &["item", "assignment_ref", "expected_revision", "changes"],
            )?;
            let delta = &args["changes"];
            fields(
                delta,
                &[
                    "project_ref",
                    "new_project",
                    "goal",
                    "intent",
                    "paused",
                    "constraints",
                    "source_indices",
                    "replace_sources",
                ],
            )?;
            if delta.as_object().unwrap().is_empty() {
                return Err(reject());
            }
            patch(&mut r, delta)?;
            self.project(db, delta, &mut r)?;
            if let Some(mode) = delta.get("replace_sources") {
                if mode.as_bool().ok_or_else(reject)? {
                    if delta.get("source_indices").is_none() {
                        return invalid("select_assignment_sources");
                    }
                    r.sources.clear();
                }
            }
            r.sources.extend(self.sources(delta, false)?);
            r.authority["session"] = self.turn["session"].clone();
            // Revisions cannot enable an effect on a historic intake.
        }
        r.withdrawn = withdraw;
        r.revision += 1;
        Ok(r)
    }

    fn command(&self, db: &Connection, kind: &str, args: &Value, bulk: bool) -> Result<Value> {
        let key = field(self.turn, "request_id")?;
        let item = args["item"]
            .as_i64()
            .filter(|i| *i > 0)
            .ok_or_else(reject)?;
        let digest = sha256_hex(&args.to_string());
        if let Some((id, op, revision, old)) = db
            .query_row(
                "SELECT a.id,a.operation_id,r.revision,r.digest FROM assignment_revisions r
             JOIN assignments a ON a.id=r.assignment_id WHERE r.turn=? AND r.kind=? AND r.item=?",
                params![key, kind, item],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        {
            if old != digest {
                return conflict("assignment_item_changed");
            }
            if !facts::load(db, &id)?.visible(db, field(&self.turn["to"], "identity")?)? {
                return not_found("assignment_not_found");
            }
            return Ok(receipt(&id, &op, revision, item, kind));
        }
        if self.turn["review_required"] == true {
            return conflict("review_required");
        }
        let mut r = if kind == "create" {
            self.create(db, item, args, bulk)?
        } else {
            self.edit(db, args, kind == "withdraw")?
        };
        if let Some(order) = &r.order {
            return Ok(
                json!({"state":"already_issued","assignment_ref":r.id,"revision":r.revision,
                "operation_id":r.operation,"order_id":order,"item":item}),
            );
        }
        for source in self.turn["review_sources"].as_array().into_iter().flatten() {
            if !r.reviews.contains(source) {
                r.reviews.push(source.clone());
            }
        }
        if r.sources.len() > 64 || r.constraints.to_string().len() + r.goal.len() > 8192 {
            return invalid("assignment_too_large");
        }
        if r.revision == 1 {
            self.store(db, &r, item)?;
        } else if db.execute("UPDATE assignments SET revision=revision+1,bound_uid=?,withdrawn_ms=?
            WHERE id=? AND revision=? AND withdrawn_ms IS NULL
             AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=assignments.source_id AND o.slot=assignments.item-1)",
            params![r.uid,r.withdrawn.then(now_ms),r.id,r.revision-1])? != 1 {
            return conflict("assignment_revision_changed");
        }
        db.execute("INSERT INTO assignment_revisions(assignment_id,revision,kind,turn,item,call_id,digest,
            origin_node,intent,project,project_uid,goal,constraints_json,sources,review_refs,authority,manager_epoch,paused,created_ms)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![r.id,r.revision,kind,key,item,self.call,digest,field(self.turn,"origin_node")?,
                json!(r.intent).as_str(),r.project,r.uid,r.goal,r.constraints.to_string(),json!(r.sources).to_string(),
                json!(r.reviews).to_string(),r.authority.to_string(),r.authority["office"]["epoch"].as_i64(),r.paused,now_ms()])?;
        if !outbox::register(db, &r.id)? {
            return conflict("assignment_registration_failed");
        }
        Ok(receipt(&r.id, &r.operation, r.revision, item, kind))
    }
}

fn receipt(id: &str, op: &str, revision: i64, item: i64, kind: &str) -> Value {
    let state = match kind {
        "withdraw" => "withdrawn",
        "revise" => "revised",
        _ => "registered",
    };
    json!({"state":state,"assignment_ref":id,"operation_id":op,"revision":revision,"item":item})
}

pub(in crate::store::work) fn execute(
    tx: &Transaction<'_>,
    input: Input<'_>,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    if input.turn["origin_node"] != origin(tx)? {
        return conflict("assignment_source_unavailable");
    }
    let kind = match tool {
        "assignment_create" => "create",
        "assignment_revise" => "revise",
        "assignment_withdraw" => "withdraw",
        _ => return invalid("invalid_assignment_action"),
    };
    tx.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES(?,?,?,?,'',?,?,?)",
        params![input.call,field(input.turn,"session")?,field(input.turn,"request_id")?,tool,
            args.to_string(),json!({"state":"accepting"}).to_string(),now_ms()])?;
    if kind == "create" && args.get("items").is_some() {
        fields(args, &["items"])?;
        let batch = args["items"]
            .as_array()
            .filter(|b| (1..=16).contains(&b.len()))
            .ok_or_else(reject)?;
        let mut seen = BTreeSet::new();
        let mut replies = Vec::new();
        for entry in batch {
            if !seen.insert(entry["item"].as_i64()) {
                return invalid("duplicate_assignment_item");
            }
            replies.push(input.command(tx, kind, entry, batch.len() > 1)?);
        }
        Ok(json!({"state":"registered","items":replies}))
    } else {
        input.command(tx, kind, args, false)
    }
}
