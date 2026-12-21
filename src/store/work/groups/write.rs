use super::*;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Plan {
    Create {
        name: String,
        members: Vec<Assignment>,
        contact: Option<String>,
    },
    Members {
        group_id: String,
        members: Vec<Assignment>,
        contact: Option<String>,
    },
    Move {
        from: String,
        group_id: String,
        member: Assignment,
    },
    Rename {
        group_id: String,
        name: String,
    },
    Archive {
        group_id: String,
    },
    Assign {
        group_id: String,
        order_id: String,
        #[serde(default)]
        collaborators: Vec<String>,
    },
}

fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty()
        || name != name.trim()
        || name.chars().count() > 64
        || name.chars().any(people::unsafe_char)
    {
        return invalid("invalid_group_name");
    }
    Ok(())
}

// Keep the historical number on the order, but only associate a roster
// member with an assignment proven to belong to their current identity.
fn verified_owner(order: &Value) -> Option<&str> {
    order["owner"]
        .as_str()
        .filter(|_| order["owner_verified"] == true)
}

impl View {
    fn live_group(&self, id: &str) -> Result<&Group> {
        let group = self.group(id)?;
        if group.archived || id == UNGROUPED {
            return conflict("inactive_group");
        }
        Ok(group)
    }

    fn check_member(&self, reference: &Assignment) -> Result<()> {
        if self
            .roster
            .get(&reference.agent_id)
            .is_none_or(|m| m.assignment != *reference)
        {
            return conflict("stale_group_appointment");
        }
        Ok(())
    }

    fn review(&self, plan: &Plan) -> Result<Value> {
        let mut people = BTreeSet::new();
        let mut involved = BTreeSet::new();
        if let Plan::Create { name, .. } | Plan::Rename { name, .. } = plan {
            validate_name(name)?;
        }
        match plan {
            Plan::Create {
                members, contact, ..
            }
            | Plan::Members {
                members, contact, ..
            } => {
                for m in members {
                    self.check_member(m)?;
                    if !people.insert(m.agent_id.as_str()) {
                        return invalid("duplicate_group_member");
                    }
                }
                if contact
                    .as_ref()
                    .is_some_and(|id| !people.contains(id.as_str()))
                {
                    return invalid("group_contact_must_be_a_member");
                }
                if let Plan::Members { group_id, .. } = plan {
                    let group = self.live_group(group_id)?;
                    involved.insert(group_id.as_str());
                    people.extend(group.members.keys().map(String::as_str));
                }
            }
            Plan::Move {
                from,
                group_id,
                member,
            } => {
                self.check_member(member)?;
                if from == group_id
                    || !self
                        .live_group(from)?
                        .members
                        .contains_key(&member.agent_id)
                    || self
                        .live_group(group_id)?
                        .members
                        .contains_key(&member.agent_id)
                {
                    return conflict("invalid_group_move");
                }
                people.insert(member.agent_id.as_str());
                involved.extend([from.as_str(), group_id.as_str()]);
            }
            Plan::Rename { group_id, .. } | Plan::Archive { group_id } => {
                let group = self.live_group(group_id)?;
                involved.insert(group_id.as_str());
                people.extend(group.members.keys().map(String::as_str));
            }
            Plan::Assign {
                group_id,
                order_id,
                collaborators,
            } => {
                let order = self.order(order_id)?;
                if order["closed"] == true {
                    return conflict("group_order_closed");
                }
                if group_id != UNGROUPED {
                    self.live_group(group_id)?;
                }
                if order["group_id"] == *group_id && order["collaborators"] == json!(collaborators)
                {
                    return conflict("group_assignment_unchanged");
                }
                involved.insert(group_id.as_str());
                for id in collaborators {
                    self.live_group(id)?;
                    if !involved.insert(id.as_str()) {
                        return invalid("duplicate_order_group");
                    }
                }
                involved.insert(field(order, "group_id")?);
                if let Some(others) = order["collaborators"].as_array() {
                    involved.extend(others.iter().filter_map(Value::as_str));
                }
                if let Some(owner) = verified_owner(order) {
                    people.insert(owner);
                }
            }
        }
        let affected = people
            .iter()
            .filter_map(|agent| self.roster.get(*agent))
            .collect::<Vec<_>>();
        let involved_group = |group: &Value| group.as_str().is_some_and(|id| involved.contains(id));
        let unfinished = self
            .orders
            .iter()
            .filter(|o| {
                o["closed"] != true
                    && (involved_group(&o["group_id"])
                        || o["collaborators"]
                            .as_array()
                            .is_some_and(|ids| ids.iter().any(involved_group))
                        || verified_owner(o).is_some_and(|id| people.contains(id))
                        || matches!(plan,Plan::Assign{order_id,..} if o["order_id"]==*order_id))
            })
            .collect::<Vec<_>>();
        let groups = involved
            .iter()
            .map(|id| self.groups[*id].summary())
            .collect::<Vec<_>>();
        let mut result = json!({"project":self.project,"instance":self.uid,"version":self.version,
            "plan":plan,"affected":affected,"groups":groups,"unfinished":unfinished});
        // A preview never reserves a slot. The actor recomputes all inputs at
        // commit, including the board revision and current appointment keys.
        result["review_id"] = json!(sha256_hex(
            &json!([&result, self.status, self.board_version, self.roster]).to_string()
        ));
        Ok(result)
    }

    fn join(&self, db: &Connection, id: &str, agent: &str, now: i64) -> Result<()> {
        let m = &self.roster[agent];
        db.execute("INSERT INTO work_group_members(uid,group_id,agent,identity,appointment,mode,display_name,joined_ms)
            VALUES(?,?,?,?,?,?,?,?)",
            params![self.uid,id,agent,m.assignment.identity,m.assignment.appointment,m.mode,m.display_name,now])?;
        Ok(())
    }

    fn set_members(
        &self,
        db: &Connection,
        id: &str,
        members: &[Assignment],
        now: i64,
    ) -> Result<()> {
        let next = members
            .iter()
            .map(|m| m.agent_id.as_str())
            .collect::<BTreeSet<_>>();
        if let Some(group) = self.groups.get(id) {
            for agent in group.members.keys().filter(|a| !next.contains(a.as_str())) {
                db.execute("UPDATE work_group_members SET ended_ms=max(joined_ms,?) WHERE uid=? AND group_id=? AND agent=? AND ended_ms IS NULL",
                    params![now,self.uid,id,agent])?;
            }
        }
        for m in members {
            if !self
                .groups
                .get(id)
                .is_some_and(|g| g.members.contains_key(&m.agent_id))
            {
                self.join(db, id, &m.agent_id, now)?;
            }
        }
        Ok(())
    }

    fn assign(
        &self,
        db: &Connection,
        id: &str,
        order_id: &str,
        others: &[String],
        now: i64,
    ) -> Result<()> {
        let previous = self.order(order_id)?;
        let mut changed = BTreeSet::from([id, field(previous, "group_id")?]);
        changed.extend(others.iter().map(String::as_str));
        if let Some(old) = previous["collaborators"].as_array() {
            changed.extend(old.iter().filter_map(Value::as_str));
        }
        for group in changed.into_iter().filter(|g| *g != UNGROUPED) {
            db.execute(
                "UPDATE work_groups SET updated_ms=?,version=version+1 WHERE uid=? AND group_id=?",
                params![now, self.uid, group],
            )?;
        }
        let prior=db.execute("UPDATE work_group_orders SET ended_ms=max(assigned_ms,?) WHERE uid=? AND order_id=? AND ended_ms IS NULL",
            params![now,self.uid,order_id])?;
        if prior == 0 {
            // Before its first assignment an order belongs to Ungrouped.
            // An older board may have no reliable creation time.
            db.execute("INSERT INTO work_group_orders(uid,order_id,group_id,collaborators,assigned_ms,ended_ms) VALUES(?,?,NULL,'[]',?,?)",
              params![self.uid,order_id,previous["created_ms"].as_i64(),now])?;
        }
        db.execute("INSERT INTO work_group_orders(uid,order_id,group_id,collaborators,assigned_ms) VALUES(?,?,?,?,?)",
            params![self.uid,order_id,(id!=UNGROUPED).then_some(id),json!(others).to_string(),now])?;
        Ok(())
    }

    fn apply(&self, db: &Connection, plan: &Plan, now: i64) -> Result<String> {
        let id = match plan {
            Plan::Create {
                name,
                members,
                contact,
            } => {
                let id = format!("G-{}", mint_random_hex(8)?);
                db.execute("INSERT INTO work_groups(uid,group_id,name,version,contact,created_ms,updated_ms) VALUES(?,?,?,1,?,?,?)",
                    params![self.uid,id,name,contact,now,now])?;
                self.set_members(db, &id, members, now)?;
                id
            }
            Plan::Members {
                group_id,
                members,
                contact,
            } => {
                self.set_members(db, group_id, members, now)?;
                db.execute("UPDATE work_groups SET contact=?,updated_ms=?,version=version+1 WHERE uid=? AND group_id=?",
                   params![contact,now,self.uid,group_id])?;
                group_id.clone()
            }
            Plan::Move {
                from,
                group_id,
                member,
            } => {
                db.execute("UPDATE work_group_members SET ended_ms=max(joined_ms,?) WHERE uid=? AND group_id=? AND agent=? AND ended_ms IS NULL",
                    params![now,self.uid,from,member.agent_id])?;
                self.join(db, group_id, &member.agent_id, now)?;
                db.execute("UPDATE work_groups SET updated_ms=?,version=version+1 WHERE uid=? AND group_id=?",
                   params![now,self.uid,group_id])?;
                group_id.clone()
            }
            Plan::Rename { group_id, name } => {
                db.execute("UPDATE work_groups SET name=?,updated_ms=?,version=version+1 WHERE uid=? AND group_id=?",
                   params![name,now,self.uid,group_id])?;
                group_id.clone()
            }
            Plan::Archive { group_id } => {
                self.set_members(db, group_id, &[], now)?;
                db.execute("UPDATE work_groups SET archived=1,contact=NULL,updated_ms=?,version=version+1 WHERE uid=? AND group_id=?",
                   params![now,self.uid,group_id])?;
                group_id.clone()
            }
            Plan::Assign {
                group_id,
                order_id,
                collaborators,
            } => {
                self.assign(db, group_id, order_id, collaborators, now)?;
                group_id.clone()
            }
        };
        Ok(id)
    }

    pub(super) fn change(&self, db: &Connection, req: &Value) -> Result<ControlOutcome> {
        if !matches!(self.status.as_str(), "active" | "paused") {
            return conflict("project_not_active");
        }
        if req["version"].as_i64() != Some(self.version) {
            return conflict("stale_group_version");
        }
        let plan: Plan = serde_json::from_value(req["plan"].clone())
            .map_err(|_| Error::Request("invalid_group_plan".into()))?;
        let preview = self.review(&plan)?;
        if req["action"] == "groups.preview" {
            return Ok(ControlOutcome::plain(preview));
        }
        if req["review_id"] != preview["review_id"] {
            return conflict("stale_group_review");
        }
        let now = now_ms();
        let id = self.apply(db, &plan, now)?;
        let version: i64 = db.query_row(
            "SELECT coalesce(sum(version),0) FROM work_groups WHERE uid=?",
            [&self.uid],
            |r| r.get(0),
        )?;
        let reply = json!({"project":self.project,"instance":self.uid,"version":version,"group_id":id,
              "request_id":req["request_id"],"review_id":preview["review_id"],"recorded_ms":now,"plan":plan});
        db.execute("INSERT INTO work_group_receipts(uid,request_id,digest,reply,created_ms) VALUES(?,?,?,?,?)",
            params![self.uid,field(req,"request_id")?,sha256_hex(&req.to_string()),reply.to_string(),now])?;
        Ok(changed(&self.project, reply))
    }
}
