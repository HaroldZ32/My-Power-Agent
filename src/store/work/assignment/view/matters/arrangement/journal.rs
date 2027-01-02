//! Local proposals are append-only. The index and receipt are never proof
//! of access. Every read, including a replay, resolves all original members.
use super::*;
mod changes;
pub(in crate::store::work) mod joint;
mod readiness;

const INVALID: &str = "invalid_arrangement";

fn malformed() -> Error {
    Error::Request(INVALID.into())
}

fn description(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.trim().is_empty() && s.chars().count() <= 1024 && !s.chars().any(people::unsafe_char)
        })
        .ok_or_else(malformed)
}

struct Snapshot {
    uid: String,
    owner: Option<Value>,
    // An unavailable or stale owner is also stored as NULL. Only a
    // positively verified vacancy may later display a first appointment.
    owner_vacant: bool,
}

enum OwnerState {
    Restricted,
    Stale,
    Current { by_appointment: bool },
}

// Saving a new proposal cannot rebind the assignment to today's leader.
// A vacancy can only be filled by a verified appointment for this revision.
fn snapshot(db: &Connection, r: &Record) -> Result<(Snapshot, OwnerState)> {
    let (Some(project), Some(uid)) = (&r.project, &r.uid) else {
        return conflict("arrangement_unavailable");
    };
    let mut binding = Snapshot {
        uid: uid.clone(),
        owner: None,
        owner_vacant: false,
    };
    if r.directory_only() || !secretary::report_access(db, project, uid)? {
        return Ok((binding, OwnerState::Restricted));
    }
    let current = facts::leader(db, uid)?;
    let matches = if r.needs_appointment {
        let (blocked, details) = staffing::state(db, r)?;
        let proof = &details["appointments"];
        match &current {
            None => proof.is_null() && blocked != Some(Block::Reconcile),
            Some((agent, term)) => {
                blocked.is_none()
                    && proof["assignment_ref"] == r.id
                    && proof["assignment_revision"] == r.revision
                    && proof["project_ref"] == *uid
                    && proof["leader"]["id"] == *agent
                    && proof["leader"]["appointment"] == *term
            }
        }
    } else {
        let frozen = r.ceiling.get("project").unwrap_or(&r.authority["project"]);
        current.as_ref().is_some_and(|(agent, term)| {
            frozen["project_ref"] == *uid
                && frozen["leader"] == *agent
                && frozen["appointment"] == *term
        })
    };
    if !matches {
        return Ok((binding, OwnerState::Stale));
    }
    binding.owner_vacant = r.needs_appointment && current.is_none();
    binding.owner =
        current.map(|(agent, appointment)| json!({"agent":agent,"appointment":appointment}));
    Ok((
        binding,
        OwnerState::Current {
            by_appointment: r.needs_appointment,
        },
    ))
}

struct Proposal {
    purpose: String,
    deadline: Option<i64>,
    selection: Value,
    deliverables: Vec<String>,
    created: i64,
}

fn same_check(old: &Value, new: &Value) -> bool {
    let (Some(before), Some(after)) = (old["inputs"].as_array(), new["inputs"].as_array()) else {
        return false;
    };
    old["verifier_ref"] == new["verifier_ref"]
        && before.len() == after.len()
        && before.iter().all(|input| after.contains(input))
}

impl Proposal {
    fn parse(req: &Value) -> Result<Self> {
        let purpose = description(&req["purpose"])?.to_owned();
        let deadline = if req["deadline_ms"].is_null() {
            None
        } else {
            Some(integer(req.get("deadline_ms"), 1, i64::MAX, INVALID)?)
        };
        let items = req["members"]
            .as_array()
            .filter(|v| (2..=LIMIT).contains(&v.len()))
            .ok_or_else(malformed)?;
        let mut members = Vec::with_capacity(items.len());
        let mut deliverables = Vec::with_capacity(items.len());
        for item in items {
            deliverables.push(description(&item["deliverable"])?.to_owned());
            let mut member = item.as_object().ok_or_else(malformed)?.clone();
            member.remove("deliverable");
            members.push(member);
        }
        let checks = req
            .get("joint_checks")
            .cloned()
            .unwrap_or_else(|| json!([]));
        Ok(Self {
            purpose,
            deadline,
            selection: json!({"members":members,"joint_checks":checks}),
            deliverables,
            created: now_ms(),
        })
    }

    fn preview<'a>(&'a self, req: &Value) -> Result<Preview<'a>> {
        let preview = Preview::validate(req, &self.selection).ok_or_else(malformed)?;
        // A stored joint check must name a specific, validated project.
        if preview
            .checks
            .iter()
            .any(|c| !c["verifier_ref"].is_string())
        {
            return invalid(INVALID);
        }
        Ok(preview)
    }

    fn project(
        &self,
        db: &Connection,
        audience: &str,
        req: &Value,
        anchor: &Matter,
        cache: &mut execution::Page,
        saved: Option<&[Snapshot]>,
    ) -> Result<(Value, Vec<Snapshot>)> {
        let preview =
            self.preview(req)
                .map_err(|e| if saved.is_some() { unavailable(e) } else { e })?;
        let mut live = Vec::new();
        let mut view = preview.resolve_with(db, audience, anchor, cache, |matter| {
            // Only the local projection of a verified root has a target.
            // Do not attach a destination, order ID or action to a proposal.
            live.push((
                snapshot(db, &matter.record)?,
                matter.item["target"]["order_version"].as_u64(),
            ));
            Ok(())
        })?;
        let mut bindings = Vec::with_capacity(live.len());
        for (i, ((current, owner_state), order_version)) in live.into_iter().enumerate() {
            let original = saved.map_or(&current, |values| &values[i]);
            if original.uid != current.uid {
                return conflict("arrangement_unavailable");
            }
            let item = &mut view["members"][i];
            if let Some(version) = order_version {
                item["order_version"] = json!(version);
            }
            item["deliverable"] = json!(self.deliverables[i]);
            item["owner"] = Value::Null;
            let status = match owner_state {
                OwnerState::Restricted => "restricted",
                OwnerState::Stale => "stale",
                OwnerState::Current { by_appointment } => match &current.owner {
                    Some(owner)
                        if original.owner.as_ref() == Some(owner)
                            || original.owner_vacant && by_appointment =>
                    {
                        item["owner"] = json!({"role":"leader","agent":owner["agent"]});
                        "verified"
                    }
                    None if original.owner_vacant => "unassigned",
                    _ => "stale",
                },
            };
            item["owner_status"] = json!(status);
            bindings.push(current);
        }
        Ok((view, bindings))
    }

    // An explicitly referenced, newer assignment can restore visibility.
    // Before exposing that revision, require every old participant on the
    // same operation and instance, with all mandatory checks intact.
    fn refreshes(&self, bindings: &[Snapshot], prior: &Self, saved: &[Snapshot]) -> bool {
        let Some(items) = self.selection["members"].as_array() else {
            return false;
        };
        let mut revised = false;
        for (i, previous) in saved.iter().enumerate() {
            let old = &prior.selection["members"][i];
            let Some((index, item)) = items
                .iter()
                .enumerate()
                .find(|(_, member)| member["assignment_ref"] == old["assignment_ref"])
            else {
                return false;
            };
            if previous.uid != bindings[index].uid
                || item["operation_id"] != old["operation_id"]
                || (old["required"] == true && item["required"] != true)
                || item["revision"].as_i64() < old["revision"].as_i64()
            {
                return false;
            }
            revised |= item["revision"] != old["revision"];
        }
        let (Some(previous), Some(checks)) = (
            prior.selection["joint_checks"].as_array(),
            self.selection["joint_checks"].as_array(),
        ) else {
            return false;
        };
        revised
            && previous
                .iter()
                .all(|old| checks.iter().any(|check| same_check(old, check)))
    }

    fn insert(
        &self,
        tx: &Transaction<'_>,
        audience: &str,
        req: &Value,
        revision: i64,
        digest: &str,
        snapshots: &[Snapshot],
    ) -> Result<()> {
        let id = req["assignment_ref"].as_str();
        tx.execute(
            "INSERT INTO arrangement_revisions
             (anchor_id,revision,issuer,device,audience,request_id,digest,purpose,deadline_ms,joint_checks,created_ms)
             VALUES(?,?,'0','local',?,?,?,?,?,?,?)",
            params![id,revision,audience,req["request_id"].as_str(),digest,self.purpose,self.deadline,
                self.selection["joint_checks"].to_string(),self.created])?;
        let mut insert = tx.prepare(
            "INSERT INTO arrangement_members
             (anchor_id,revision,position,assignment_id,assignment_revision,operation_id,uid,required,deliverable,owner,owner_vacant)
             VALUES(?,?,?,?,?,?,?,?,?,?,?)")?;
        for (i, binding) in snapshots.iter().enumerate() {
            let member = &self.selection["members"][i];
            insert.execute(params![
                id,
                revision,
                i64::try_from(i + 1).map_err(|_| malformed())?,
                member["assignment_ref"].as_str(),
                member["revision"].as_i64(),
                member["operation_id"].as_str(),
                binding.uid,
                member["required"].as_bool(),
                self.deliverables[i],
                binding.owner.as_ref().map(Value::to_string),
                binding.owner_vacant
            ])?;
        }
        Ok(())
    }

    fn read(
        db: &Connection,
        audience: &str,
        id: &str,
        revision: i64,
    ) -> Result<(Self, Vec<Snapshot>)> {
        let mut proposal = db
            .query_row(
                "SELECT purpose,deadline_ms,joint_checks,created_ms FROM arrangement_revisions
             WHERE anchor_id=? AND revision=? AND issuer='0' AND device='local' AND audience=?",
                params![id, revision, audience],
                |row| {
                    Ok(Self {
                        purpose: row.get(0)?,
                        deadline: row.get(1)?,
                        created: row.get(3)?,
                        selection: json!({"members":[], "joint_checks":stored_json(row.get(2)?)?}),
                        deliverables: Vec::new(),
                    })
                },
            )
            .optional()?
            .ok_or_else(|| Error::NotFound("arrangement_not_found".into()))?;
        let mut query = db.prepare(
            "SELECT assignment_id,assignment_revision,operation_id,required,deliverable,uid,owner,owner_vacant
             FROM arrangement_members WHERE anchor_id=? AND revision=? ORDER BY position",
        )?;
        let mut rows = query.query(params![id, revision])?;
        let mut snapshots = Vec::new();
        let mut members = Vec::new();
        while let Some(row) = rows.next()? {
            members.push(json!({"assignment_ref":row.get::<_,String>(0)?,
                "revision":row.get::<_,i64>(1)?, "operation_id":row.get::<_,String>(2)?,
                "required":row.get::<_,bool>(3)?}));
            proposal.deliverables.push(row.get(4)?);
            snapshots.push(Snapshot {
                uid: row.get(5)?,
                owner: row
                    .get::<_, Option<String>>(6)?
                    .map(stored_json)
                    .transpose()?,
                owner_vacant: row.get(7)?,
            });
        }
        proposal.selection["members"] = Value::Array(members);
        Ok((proposal, snapshots))
    }
}

pub(in crate::store::work) fn request(
    tx: &Transaction<'_>,
    audience: &str,
    req: &Value,
    enabled: bool,
) -> Result<Value> {
    let save = match req["action"].as_str() {
        Some("personal.arrangement.save") => true,
        Some("personal.arrangement.get") => false,
        _ => return invalid(INVALID),
    };
    let fields: &[&str] = if save {
        &[
            "action",
            "assignment_ref",
            "operation_id",
            "revision",
            "expected_revision",
            "request_id",
            "purpose",
            "members",
            "joint_checks",
            "deadline_ms",
        ]
    } else {
        &[
            "action",
            "assignment_ref",
            "operation_id",
            "revision",
            "arrangement_revision",
        ]
    };
    models::check_fields(req, fields).map_err(|_| malformed())?;
    let id = reference(&req["assignment_ref"]).ok_or_else(malformed)?;
    reference(&req["operation_id"]).ok_or_else(malformed)?;
    integer(req.get("revision"), 1, i64::MAX, INVALID)?;
    let mut cache = execution::Page::default();
    let anchor = one(tx, audience, id, &mut cache).map_err(unavailable)?;
    if anchor.item["revision"] != req["revision"]
        || anchor.item["operation_id"] != req["operation_id"]
    {
        return conflict("arrangement_unavailable");
    }
    check_binding(tx, &anchor.record)?;
    let latest: i64 = tx.query_row(
        "SELECT coalesce(max(revision),0) FROM arrangement_revisions
         WHERE anchor_id=? AND issuer='0' AND device='local' AND audience=?",
        params![id, audience],
        |row| row.get(0),
    )?;

    let mut new_digest = None;
    let revision = if save {
        let request_id = req["request_id"].as_str().ok_or_else(malformed)?;
        validate_request_id(request_id)?;
        let expected = integer(req.get("expected_revision"), 0, i64::MAX - 1, INVALID)?;
        let digest = sha256_hex(&req.to_string());
        let prior = tx.query_row(
            "SELECT digest,revision FROM arrangement_revisions WHERE issuer='0' AND device='local'
             AND audience=? AND request_id=?",
            params![audience,request_id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?))).optional()?;
        if let Some((saved, number)) = prior {
            check_request_match(&saved, &digest)?;
            number
        } else {
            if !enabled {
                return conflict("arrangements_disabled");
            }
            if expected != latest {
                return conflict("stale_arrangement");
            }
            new_digest = Some(digest);
            expected + 1
        }
    } else if req.get("arrangement_revision").is_some() {
        integer(req.get("arrangement_revision"), 1, i64::MAX, INVALID)?
    } else {
        latest
    };
    let (proposal, saved) = if new_digest.is_some() {
        (Proposal::parse(req)?, None)
    } else {
        let (proposal, bindings) = Proposal::read(tx, audience, id, revision)?;
        (proposal, Some(bindings))
    };
    let project = |proposal: &Proposal, saved: Option<&[Snapshot]>, cache: &mut execution::Page| {
        proposal.project(tx, audience, req, &anchor, cache, saved)
    };
    let (view, bindings) = match project(&proposal, saved.as_deref(), &mut cache) {
        Ok(resolved) => resolved,
        // Only a verified local anchor may learn that a stored revision
        // exists. Never include hidden references, counts or free text.
        Err(Error::Conflict(code)) if !save && code == "arrangement_unavailable" => {
            return Ok(json!({"state":"restricted","arrangement_revision":revision,
                "latest_revision":latest}));
        }
        Err(err) => return Err(err),
    };
    let mut result = json!({"state":"proposed","assignment_ref":id,"operation_id":req["operation_id"],
        "revision":req["revision"],"arrangement_revision":revision,"latest_revision":latest.max(revision),
        "purpose":proposal.purpose,"deadline_ms":proposal.deadline,"created_ms":proposal.created,
        "members":view["members"],"joint_checks":view["joint_checks"]});
    if revision > 1 {
        // Always compare with the immediate predecessor of the requested
        // revision. Reads and request replays must reauthorize both sides.
        let previous = revision - 1;
        let (prior, frozen) = Proposal::read(tx, audience, id, previous)?;
        result["changes"] = match project(&prior, Some(&frozen), &mut cache) {
            Ok((old, _)) => changes::compare(previous, &prior, &old, &result),
            Err(Error::Conflict(code)) if code == "arrangement_unavailable" => {
                if new_digest.is_some() && !proposal.refreshes(&bindings, &prior, &frozen) {
                    return conflict("arrangement_unavailable");
                }
                json!({"state":"restricted","previous_revision":previous})
            }
            Err(err) => return Err(err),
        };
    }
    if let Some(digest) = new_digest {
        proposal.insert(tx, audience, req, revision, &digest, &bindings)?;
    }
    if !save && enabled && revision == latest && result["joint_checks"][0].is_object() {
        result["joint_readiness"] = readiness::project(tx, &cache, &result)?;
    }
    Ok(result)
}
