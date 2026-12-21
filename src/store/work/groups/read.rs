use super::*;

impl Group {
    pub(super) fn summary(&self) -> Value {
        json!({"group_id":self.id,"name":self.name,"version":self.version,"archived":self.archived,
               "contact":self.contact,"members":self.members.len(),"orders":self.orders,
               "blocked":self.blocked,"decisions":self.decisions})
    }
}

impl View {
    pub(super) fn load(db: &Connection, p: ProjectRecord, uid: String) -> Result<Self> {
        let board = Board::load(db, &p)?;
        let mut view = Self {
            project: p.name.clone(),
            uid,
            status: p.status.clone(),
            board_version: board.version,
            version: 0,
            roster: BTreeMap::new(),
            groups: BTreeMap::new(),
            orders: vec![],
        };
        let profiles = secretary::overview_people(db)?;
        view.load_roster(&profiles, &p, &board);
        view.load_groups(db)?;
        view.load_orders(db, &board, &profiles)?;
        Ok(view)
    }

    fn load_roster(
        &mut self,
        profiles: &secretary::OverviewPeople,
        p: &ProjectRecord,
        board: &Board,
    ) {
        let assignments: BTreeMap<_, _> = p.members.iter().map(|m| (&m.agent_id, m)).collect();
        for (id, (display_name, identity)) in profiles {
            if !board.seats.contains_key(id) {
                continue;
            }
            let (mode, appointment, role) = if board.enabled {
                (
                    "on_demand",
                    board
                        .appointments
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| sha256_hex(&format!("legacy:{}:{id}", self.uid))),
                    "member",
                )
            } else if let Some(m) = assignments.get(id) {
                (
                    "resident",
                    m.hired_ms.to_string(),
                    if m.role.is_empty() {
                        "member"
                    } else {
                        m.role.as_str()
                    },
                )
            } else {
                continue;
            };
            let role = if board.leader(id) { "leader" } else { role };
            self.roster.insert(
                id.clone(),
                Member {
                    assignment: Assignment {
                        agent_id: id.clone(),
                        identity: identity.clone(),
                        appointment,
                    },
                    mode,
                    role: role.into(),
                    display_name: display_name.clone(),
                    groups: BTreeSet::new(),
                },
            );
        }
    }

    fn load_groups(&mut self, db: &Connection) -> Result<()> {
        let mut st = db.prepare(
            "SELECT group_id,name,version,contact,archived FROM work_groups WHERE uid=?",
        )?;
        let mut rows = st.query([&self.uid])?;
        while let Some(r) = rows.next()? {
            let group = Group {
                id: r.get(0)?,
                name: r.get(1)?,
                version: r.get(2)?,
                contact: r.get(3)?,
                archived: r.get(4)?,
                members: BTreeMap::new(),
                orders: 0,
                blocked: 0,
                decisions: 0,
            };
            self.version += group.version;
            self.groups.insert(group.id.clone(), group);
        }
        let mut st = db.prepare(
            "SELECT group_id,agent,identity,appointment,joined_ms FROM work_group_members
            WHERE uid=? AND ended_ms IS NULL",
        )?;
        let mut rows = st.query([&self.uid])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let agent: String = r.get(1)?;
            let Some(member) = self.roster.get_mut(&agent) else {
                continue;
            };
            if member.assignment.identity != r.get::<_, String>(2)?
                || member.assignment.appointment != r.get::<_, String>(3)?
            {
                continue;
            }
            if let Some(group) = self.groups.get_mut(&id).filter(|g| !g.archived) {
                group.members.insert(agent, r.get(4)?);
                member.groups.insert(id);
            }
        }
        for group in self.groups.values_mut() {
            group.contact = group
                .contact
                .take()
                .filter(|id| group.members.contains_key(id));
        }
        let members = self
            .roster
            .iter()
            .filter(|(_, m)| m.groups.is_empty())
            .map(|(k, _)| (k.clone(), 0))
            .collect();
        self.groups.insert(
            UNGROUPED.into(),
            Group {
                id: UNGROUPED.into(),
                name: String::new(),
                version: self.version,
                contact: None,
                archived: false,
                members,
                orders: 0,
                blocked: 0,
                decisions: 0,
            },
        );
        Ok(())
    }

    fn load_orders(
        &mut self,
        db: &Connection,
        board: &Board,
        profiles: &secretary::OverviewPeople,
    ) -> Result<()> {
        let mut st=db.prepare("SELECT order_id,group_id,collaborators FROM work_group_orders WHERE uid=? AND ended_ms IS NULL")?;
        let mut rows = st.query([&self.uid])?;
        let mut assigned: BTreeMap<String, (Option<String>, Value)> = BTreeMap::new();
        while let Some(r) = rows.next()? {
            assigned.insert(r.get(0)?, (r.get(1)?, stored_json(r.get(2)?)?));
        }
        let activity = secretary::Activity::current(db, &self.project, board)?;
        for (order, stage) in secretary::order_activity(board, &activity, &self.status, profiles) {
            let (id, collaborators) = assigned
                .remove(&order.id)
                .unwrap_or_else(|| (None, json!([])));
            let id = id.as_deref().unwrap_or(UNGROUPED);
            let group = self
                .groups
                .get_mut(id)
                .ok_or_else(|| Error::Conflict("invalid_group_ownership".into()))?;
            let closed = matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED");
            let blocked = !stage.blockers.is_empty();
            group.orders += 1;
            group.blocked += usize::from(blocked);
            group.decisions += usize::from(stage.decision);
            let owner = self.roster.get(&order.owner).filter(|member| {
                board.owner_identity(order) == Some(member.assignment.identity.as_str())
            });
            let suggestion = owner
                .filter(|m| id == UNGROUPED && !closed && m.groups.len() == 1)
                .and_then(|m| m.groups.first());
            self.orders.push(json!({"project":self.project,"instance":self.uid,"order_id":order.id,"group_id":id,
                "state":order.state,"phase":stage.phase,"next":stage.next,"closed":closed,"blockers":stage.blockers,
                "decision":stage.decision,"attention":stage.attention,"actor":stage.actor,"blocked":blocked,"created_ms":board.order_created_ms(&order.id),
                "parent":order.parent,"depends_on":order.depends_on,"outcome":order.outcome,"owner":order.owner,
                "owner_verified":owner.is_some(),"collaborators":collaborators,"suggested_group":suggestion}));
        }
        Ok(())
    }

    pub(super) fn list(&self, order: Option<&str>) -> Result<Value> {
        let focus = order
            .map(|id| self.order(id).map(|o| &o["group_id"]))
            .transpose()?;
        let groups = self
            .groups
            .values()
            .filter(|g| g.id != UNGROUPED)
            .map(Group::summary)
            .collect::<Vec<_>>();
        Ok(
            json!({"project":self.project,"instance":self.uid,"version":self.version,"status":self.status,
            "groups":groups,"ungrouped":self.group(UNGROUPED)?.summary(),"owner_group_id":focus,
            "roster":self.roster.values().collect::<Vec<_>>()}),
        )
    }

    pub(super) fn detail(&self, db: &Connection, id: &str) -> Result<Value> {
        let group = self.group(id)?;
        let members = group
            .members
            .iter()
            .map(|(agent, joined)| {
                let mut m = json!(self.roster[agent]);
                m["joined_ms"] = json!((*joined > 0).then_some(joined));
                m
            })
            .collect::<Vec<_>>();
        let orders = self
            .orders
            .iter()
            .filter(|o| o["group_id"] == id)
            .collect::<Vec<_>>();
        let collaborating = self
            .orders
            .iter()
            .filter(|o| {
                o["collaborators"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|g| g == id))
            })
            .collect::<Vec<_>>();
        let mut st=db.prepare("SELECT agent,identity,appointment,display_name,joined_ms,ended_ms
            FROM work_group_members WHERE uid=? AND group_id=? AND ended_ms IS NOT NULL ORDER BY seq DESC")?;
        let membership_history = st
            .query_map(params![self.uid, id], |r| {
                Ok(json!({
            "agent_id":r.get::<_,String>(0)?,"identity":r.get::<_,String>(1)?,
            "appointment":r.get::<_,String>(2)?,"display_name":r.get::<_,String>(3)?,
            "joined_ms":r.get::<_,i64>(4)?,"ended_ms":r.get::<_,i64>(5)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st=db.prepare("SELECT order_id,coalesce(group_id,'ungrouped'),collaborators,assigned_ms,ended_ms
            FROM work_group_orders WHERE uid=?1 AND ended_ms IS NOT NULL AND
            (coalesce(group_id,'ungrouped')=?2 OR EXISTS(SELECT 1 FROM json_each(collaborators) WHERE value=?2))
            ORDER BY seq DESC")?;
        let mut rows = st.query(params![self.uid, id])?;
        let mut order_history = vec![];
        while let Some(r) = rows.next()? {
            order_history.push(
                json!({"project":self.project,"instance":self.uid,"order_id":r.get::<_,String>(0)?,
                "group_id":r.get::<_,String>(1)?,"collaborators":stored_json(r.get(2)?)?,
                "assigned_ms":r.get::<_,Option<i64>>(3)?,"ended_ms":r.get::<_,i64>(4)?}),
            );
        }
        Ok(
            json!({"project":self.project,"instance":self.uid,"version":self.version,"group":group.summary(),
             "members":members,"orders":orders,"collaborating":collaborating,
             "membership_history":membership_history,"order_history":order_history}),
        )
    }
}
