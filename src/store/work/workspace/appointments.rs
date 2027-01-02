use super::*;

// Keep the appointment key identical across the People view and reviewed
// model changes. Legacy boards may have no stored appointment identifier.
pub(in crate::store::work) fn on_demand_appointment(
    project: &str,
    instance: &str,
    version: u64,
    id: &str,
    identity: &str,
    role: &str,
    appointment: Option<&str>,
) -> Value {
    let appointment = appointment
        .map(str::to_owned)
        .unwrap_or_else(|| sha256_hex(&format!("legacy:{instance}:{id}")));
    json!({"project":project,"instance":instance,"version":version,
        "agent_id":id,"person_id":id,"identity":identity,
        "mode":"on_demand","role":role,"appointment":appointment})
}

pub(super) struct Project {
    pub project: String,
    pub instance: String,
    pub status: String,
    pub board: Board,
}

pub(super) fn projects(db: &Connection, q: &Query) -> Result<Vec<Project>> {
    let mut data = Vec::new();
    let mut st = db.prepare(
        "SELECT p.name,i.uid,p.status,p.leader_id,b.body,s.head
         FROM projects p JOIN project_instances i ON i.project=p.name
         LEFT JOIN work_boards b ON b.project=p.name LEFT JOIN snapshot_projects s ON s.uid=i.uid
         WHERE p.status!='deleted' AND (?1 IS NULL OR (p.name=?1 AND i.uid=?2)) ORDER BY p.name",
    )?;
    let mut rows = st.query(params![q.project, q.instance])?;
    while let Some(r) = rows.next()? {
        let project: String = r.get(0)?;
        let mut board: Board = r
            .get::<_, Option<String>>(4)?
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        if !board.enabled {
            board.leader = r.get(3)?;
            board.seats.clear();
        }
        if !board.orders.is_empty() {
            board.hydrate_runtimes(db, &project, mailbox_state(db), None)?;
            board.hydrate_orders(db, &project, r.get::<_, Option<String>>(5)?.as_deref())?;
        }
        data.push(Project {
            project,
            instance: r.get(1)?,
            status: r.get(2)?,
            board,
        });
    }
    if q.project.is_some() && data.is_empty() {
        return conflict("stale_project_instance");
    }
    Ok(data)
}

fn runtime(seat: &Value, observation: &Value) -> Value {
    let actual = if seat["harness"].is_string()
        && observation["harness"] == seat["harness"]
        && observation["requested"] == seat["model"]
        && observation["profile_id"] == seat["profile_id"]
        && observation["profile_revision"] == seat["revision"]
        && observation["requested_effort"] == seat["effort"]
    {
        observation
    } else {
        &Value::Null
    };
    // Resident and service observations can carry a structured host report.
    // Select only verified presentation fields from either persisted format.
    let report = if actual["report"].is_object() {
        &actual["report"]
    } else {
        actual
    };
    json!({"harness":seat["harness"],"model":seat["model"],"effort":seat["effort"],
        "profile_id":seat["profile_id"],"revision":seat["revision"],
        "actual":report["model"].as_str().or_else(||actual["actual"].as_str()),
        "reported_effort":report["effort"],"sent_effort":report["sent_effort"],
        "effort_status":report["effort_status"],"observed_ms":actual["observed_ms"]})
}

pub(super) fn load(
    db: &Connection,
    q: &Query,
    projects: &mut [Project],
    people: &mut BTreeMap<String, Person>,
) -> Result<()> {
    let version = models::version(db)?;
    let mut resident = db.prepare(
        "SELECT m.project_name,m.agent_id,m.harness,m.model,m.sub_model,m.role,m.hired_ms,
                r.runtime,o.body,a.lifecycle_status,sub.effort
         FROM project_members m JOIN agents a ON a.id=m.agent_id
         JOIN project_instances i ON m.project_name=i.project
         LEFT JOIN role_preferences r ON r.scope=i.uid AND r.owner=m.agent_id AND r.harness=m.harness
         LEFT JOIN role_observations o ON o.scope=i.uid AND o.owner=m.agent_id
         LEFT JOIN resident_sub_preferences sub ON sub.scope=i.uid AND sub.owner=m.agent_id AND sub.harness=m.harness
         WHERE ?1 IS NULL OR i.uid=?1 ORDER BY m.agent_id")?;
    let mut rows = resident.query([&q.instance])?;
    let mut by_name: BTreeMap<_, _> = projects
        .iter_mut()
        .map(|p| (p.project.clone(), p))
        .collect();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let Some(p) = by_name.get_mut(&name) else {
            continue;
        };
        if p.board.enabled {
            continue;
        }
        let id: String = row.get(1)?;
        let seat = match row.get::<_, Option<String>>(7)? {
            Some(raw) => decode(raw)?,
            None => Seat::native(&row.get::<_, String>(2)?, row.get(3)?),
        };
        p.board.seats.insert(id.clone(), seat.clone());
        let Some(person) = people.get_mut(&id) else {
            continue;
        };
        let observation = row
            .get::<_, Option<String>>(8)?
            .map(stored_json)
            .transpose()?
            .unwrap_or_default();
        let role: String = row.get(5)?;
        let role = people::resident_role(p.board.leader(&id), &role);
        person.appointments.push(json!({"project":name,"instance":p.instance,
            "agent_id":id,"person_id":id,"identity":person.identity,"status":p.status,
            "mode":"resident","role":role,"version":version,"appointment":row.get::<_,i64>(6)?.to_string(),
            "runtime":runtime(&json!(seat),&observation),"sub_model":row.get::<_,Option<String>>(4)?,
            "lifecycle":row.get::<_,String>(9)?,"sub_effort":row.get::<_,Option<String>>(10)?}));
    }
    let mut latest = BTreeMap::new();
    let mut st=db.prepare(
        "WITH latest AS (SELECT w.project,w.owner,max(w.rowid) seq
           FROM work_runs w JOIN project_instances i ON i.project=w.project
           JOIN run_environments e ON e.run=w.id AND e.claim->>'instance'=i.uid
           JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
           WHERE (?1 IS NULL OR i.uid=?1) AND (?2 IS NULL OR p.agent=?2)
           GROUP BY w.project,w.owner)
        SELECT l.project,l.owner,json_object('harness',e.claim->>'harness','requested',e.claim->>'requested_model',
          'profile_id',e.claim->>'profile_id','profile_revision',e.claim->>'profile_revision',
          'requested_effort',e.claim->>'requested_effort','effort',e.session->>'effort','actual',e.session->>'model',
          'sent_effort',e.session->>'sent_effort','effort_status',e.session->>'effort_status',
          'observed_ms',w.started_ms)
        FROM latest l JOIN work_runs w ON l.seq=w.rowid JOIN run_environments e ON e.run=w.id")?;
    let mut rows = st.query(params![q.instance, q.agent_id])?;
    while let Some(r) = rows.next()? {
        latest.insert(
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            stored_json(r.get(2)?)?,
        );
    }
    for p in projects.iter().filter(|p| p.board.enabled) {
        for (id, seat) in &p.board.seats {
            let Some(person) = people.get_mut(id) else {
                continue;
            };
            let observation = latest
                .remove(&(p.project.clone(), id.clone()))
                .unwrap_or_default();
            let pending = p
                .board
                .pending_runtimes
                .get(id)
                .map(|seat| runtime(&json!(seat), &Value::Null));
            let mut appointment = on_demand_appointment(
                &p.project,
                &p.instance,
                p.board.version,
                id,
                &person.identity,
                if p.board.leader(id) {
                    "leader"
                } else {
                    "member"
                },
                p.board.appointments.get(id).map(String::as_str),
            );
            appointment["status"] = json!(p.status);
            appointment["runtime"] = runtime(&json!(seat), &observation);
            appointment["pending"] = json!(pending);
            appointment["after_run"] = json!(p.board.pending_after.get(id));
            person.appointments.push(appointment);
        }
    }
    if q.instance.is_none() {
        services(db, people)?;
    }
    add_groups(db, q, people)
}

pub(super) fn services(db: &Connection, people: &mut BTreeMap<String, Person>) -> Result<()> {
    let config = roles::services(db)?;
    let secretary = secretary_id(db)?;
    let manager = director::appointment(db)?;
    for (role, agent) in [
        ("secretary", Some(secretary.as_str())),
        ("manager", manager["agent"].as_str()),
    ] {
        let Some(person) = agent.and_then(|id| people.get_mut(id)) else {
            continue;
        };
        let expired =
            role == "manager" && !director::authority::in_term(&manager["policy"], now_ms());
        person.appointments.push(json!({"agent_id":role,"person_id":person.id,"identity":person.identity,
                "project":"","instance":"","mode":"service","role":role,"status":if expired{"expired"}else{"active"},
                "appointment":if role=="manager"{manager["epoch"].to_string()}else{person.identity.clone()},
                "version":config["version"],"runtime":runtime(&config["seats"][role],&config["runtime_observations"][role])}));
    }
    Ok(())
}

// The group list follows the same project and person filters as the
// appointment itself, including the original hire or on-demand seat key.
fn add_groups(db: &Connection, q: &Query, people: &mut BTreeMap<String, Person>) -> Result<()> {
    let mut st = db.prepare(
        "SELECT m.uid,m.agent,m.identity,m.appointment,g.group_id,g.name,g.contact
           FROM work_group_members m JOIN work_groups g USING(uid,group_id)
          WHERE m.ended_ms IS NULL AND g.archived=0
            AND (?1 IS NULL OR m.uid=?1) AND (?2 IS NULL OR m.agent=?2)
          ORDER BY g.name,g.group_id",
    )?;
    let mut rows = st.query(params![q.instance, q.agent_id])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        let Some(person) = people.get_mut(&id) else {
            continue;
        };
        if person.identity != row.get::<_, String>(2)? {
            continue;
        }
        let uid: String = row.get(0)?;
        let key: String = row.get(3)?;
        if let Some(a) = person
            .appointments
            .iter_mut()
            .find(|a| a["instance"] == uid && a["appointment"] == key)
        {
            if !a["groups"].is_array() {
                a["groups"] = json!([]);
            }
            if let Some(groups) = a["groups"].as_array_mut() {
                groups.push(
                    json!({"group_id":row.get::<_,String>(4)?,"name":row.get::<_,String>(5)?,
                    "contact":row.get::<_,Option<String>>(6)?.as_deref()==Some(id.as_str())}),
                );
            }
        }
    }
    Ok(())
}
