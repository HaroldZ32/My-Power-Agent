//! A demand exists only when the scheduler can actually run that owner's
//! work or has already claimed it. Waiting parents are summaries, not demand.
use super::*;

struct Demand {
    facts: Value,
    alternative: Option<Value>,
}

fn classification(card: &Value) -> &'static str {
    match card["actor"].as_str() {
        Some("leader") => "leader_action",
        Some("user") => "user_action",
        Some("team" | "meeting" | "staffing") => "normal_wait",
        _ if card["next"] == "dependency" => "normal_wait",
        _ => "progress",
    }
}

fn runnable(b: &Board, p: &ProjectRecord, gate: &admission::Gate, o: &Order) -> bool {
    o.state == "READY" && gate.order(b, o) && o.run.is_none() && {
        let blockers = b.blockers(o, p);
        blockers.is_empty() || blockers == ["requires_integration"]
    }
}

fn alternative(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    ready: &[(usize, &Order)],
) -> Result<Option<Value>> {
    let Some(&(position, first)) = ready.first() else {
        return Ok(None);
    };
    for &(index, o) in &ready[1..] {
        if o.owner == first.owner || !b.blockers(o, p).is_empty() {
            continue;
        }
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE owner=?1 AND ended_ms IS NULL)
            OR EXISTS(SELECT 1 FROM personal_turns WHERE status='generating' AND body->>'$.to.id'=?1)
                        OR EXISTS(SELECT 1 FROM direct_turns WHERE status='running' AND body->>'owner'=?1)",
            [&o.owner],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(Some(
                json!({"project":p.name,"before":first.id,"order":o.id,"version":o.version,
                "owner":o.owner,"appointment":b.appointments.get(&o.owner),"from":index+1,"position":position+1}),
            ));
        }
    }
    Ok(None)
}

#[derive(Default)]
struct Scan {
    projects: Vec<Value>,
    loads: BTreeMap<String, Vec<Value>>,
    demand: BTreeMap<String, Vec<Demand>>,
    issues: Vec<Value>,
}

impl Scan {
    fn project(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        uid: &str,
        profiles: &secretary::OverviewPeople,
        installed: Option<&[&str]>,
    ) -> Result<()> {
        let b = Board::load_with_hosts(db, p, installed)?;
        let open: BTreeSet<_> = b
            .orders
            .iter()
            .filter(|o| !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
            .map(|o| o.id.clone())
            .collect();
        let cards = secretary::current_cards(db, p, &b, &open, profiles)?;
        let gate = admission::Gate::load(db, &p.name, &b)?;
        let active = b.enabled
            && p.status == "active"
            && !migration_pending(db, &p.name)?
            && (!p.hub_git_path.is_empty() || p.snapshot_id.is_some());
        let ready: Vec<_> = b
            .orders
            .iter()
            .enumerate()
            .filter(|(_, o)| active && runnable(&b, p, &gate, o))
            .collect();
        let mut shift = alternative(db, p, &b, &ready)?;
        let mut summary = BTreeMap::<&str, usize>::new();
        let mut attention = vec![];
        let mut loads = BTreeMap::<&str, BTreeMap<&str, usize>>::new();
        for o in &b.orders {
            let Some(card) = cards.get(&o.id) else {
                continue;
            };
            let kind = classification(card);
            *summary.entry(kind).or_default() += 1;
            let phase = field(card, "phase")?;
            if card["owner_verified"] == true && b.seats.contains_key(&o.owner) {
                *loads.entry(&o.owner).or_default().entry(phase).or_default() += 1;
            }
            if kind != "progress" && attention.len() < 12 {
                attention.push(json!({"order":o.id,"version":o.version,"kind":kind,"next":card["next"],"actor":card["actor"]}));
            }
            if !active || !o.owner_verified || !b.seats.contains_key(&o.owner) {
                continue;
            }
            let running = matches!(phase, "starting" | "running" | "finishing");
            if !running && !runnable(&b, p, &gate, o) {
                continue;
            }
            let alternative = if ready.first().is_some_and(|(_, first)| first.id == o.id) {
                shift.take()
            } else {
                None
            };
            let facts = json!({"project":p.name,"instance":uid,"priority":b.priority,"leader":b.leader,
                "leader_term":b.leader.as_ref().and_then(|id|b.appointments.get(id)),
                "order":o.id,"version":o.version,"phase":if running{"running"}else{"ready"},
                "appointment":b.appointments.get(&o.owner)});
            self.demand
                .entry(o.owner.clone())
                .or_default()
                .push(Demand { facts, alternative });
        }
        for id in b.seats.keys() {
            let queued = ready.iter().filter(|(_, o)| &o.owner == id).count();
            let claimed = b.orders.iter().any(|o| &o.owner == id && o.run.is_some());
            self.loads.entry(id.clone()).or_default().push(json!({"project":p.name,
                "ready":queued,"claimed":claimed,"runtime":"unknown","willingness":"unknown",
                "schedule":if p.status=="paused" || gate.paused(){"paused"}else if claimed{"running"}else if queued>0{"ready"}else{"no_ready_work"},
                "role":if b.leader(id){"leader"}else{"member"},"counts":loads.remove(id.as_str()).unwrap_or_default()}));
        }
        self.projects.push(json!({"project":p.name,"instance":uid,"version":b.version,"leader":b.leader,
            "status":p.status,"priority":b.priority,"counts":summary,"examples":attention,"open":open.len()}));
        if active {
            let pending: Vec<_> = issue::list(db, uid)?
                .into_iter()
                .filter(|v| v["next"] == "0")
                .map(|v| json!([v["id"], v["serial"]]))
                .collect();
            if !pending.is_empty() {
                self.issues
                    .push(json!({"project":p.name,"instance":uid,"pending":pending}));
            }
        }
        Ok(())
    }
}

pub(super) fn snapshot(db: &Connection, m: &Value, installed: Option<&[&str]>) -> Result<Value> {
    let policy = &m["policy"];
    if !m["agent"].is_string() || !director::authority::in_term(policy, now_ms()) {
        return Ok(
            json!({"status":"user","epoch":m["epoch"],"projects":[],"loads":[],"conflicts":[],"issues":[],"next":"user_or_leader"}),
        );
    }
    collect(db, m, &policy["projects"], installed)
}

// Called only for an explicit operator read or an owner decision. This list
// is never used to broaden an appointed manager's scope or contact policy.
pub(super) fn owner(db: &Connection, m: &Value) -> Result<Value> {
    let projects = director::organization_projects(db)?;
    let mut page = collect(db, m, &projects, None)?;
    let manager = m["agent"].is_string() && director::authority::in_term(&m["policy"], now_ms());
    if !manager {
        page["status"] = json!("user");
        page["author"] = Value::Null;
        page["contact"] = json!(false);
    }
    for item in page["conflicts"].as_array_mut().into_iter().flatten() {
        let covered = manager
            && item["requests"].as_array().into_iter().flatten().all(|r| {
                r["project"]
                    .as_str()
                    .is_some_and(|name| m["policy"]["projects"][name] == r["instance"])
            });
        item["manager_in_scope"] = json!(covered);
        if !covered {
            item["review"] = Value::Null;
        }
    }
    Ok(page)
}

fn collect(
    db: &Connection,
    m: &Value,
    projects: &Value,
    installed: Option<&[&str]>,
) -> Result<Value> {
    let policy = &m["policy"];
    let mut scan = Scan::default();
    let profiles = secretary::overview_people(db)?;
    for (project, uid) in projects.as_object().into_iter().flatten() {
        let Some(p) = Store::query_project(db, project)? else {
            continue;
        };
        if p.status == "aborted" || knowledge::uid(db, project)? != *uid {
            continue;
        }
        scan.project(db, &p, field(projects, project)?, &profiles, installed)?;
    }
    let mut conflicts = vec![];
    for (agent, demands) in &scan.demand {
        let projects: BTreeSet<_> = demands
            .iter()
            .filter_map(|d| d.facts["project"].as_str())
            .collect();
        if projects.len() < 2 {
            continue;
        }
        let Some((name, identity)) = profiles.get(agent) else {
            continue;
        };
        let mut requests: Vec<_> = demands.iter().map(|d| &d.facts).collect();
        requests.sort_by_key(|r| {
            (
                r["phase"] != "running",
                std::cmp::Reverse(r["priority"].as_i64().unwrap_or(0)),
                r["order"].to_string(),
            )
        });
        let shift = demands
            .iter()
            .filter_map(|d| d.alternative.as_ref())
            .min_by_key(|alt| {
                demands
                    .iter()
                    .find(|d| d.facts["project"] == alt["project"])
                    .and_then(|d| d.facts["priority"].as_i64())
                    .unwrap_or_default()
            });
        // Board versions guard execution separately. An unrelated edit or a
        // completed rearrangement must not bill the same person a second time.
        let problem =
            sha256_hex(&json!([m["epoch"], m["agent"], agent, identity, requests]).to_string());
        let entry = receipt(db, &problem)?;
        conflicts.push(json!({"kind":"resource_conflict","problem":problem,"agent":agent,"identity":identity,
            "name":name,"requests":requests,"options":{
              "wait":{"effect":"serialize_by_priority_and_last_turn","projects":projects.len()},
              "move":{"effect":if shift.is_some(){"advance_other_ready_owner"}else{"no_ready_alternative"},"candidate":shift},
              "staff":{"effect":"requires_separate_staffing_authority","projects":projects}},
            "review":entry}));
    }
    let loads: Vec<_> = scan
        .loads
        .into_iter()
        .map(|(id, projects)| {
            json!({"agent":id,
        "name":profiles.get(&id).map(|(name,_)|name),"assignments":projects})
        })
        .collect();
    Ok(
        json!({"status":"active","epoch":m["epoch"],"author":m["agent"],"level":policy["level"],
        "contact":policy["contact"]==true,"projects":scan.projects,"conflicts":conflicts,"loads":loads,"issues":scan.issues}),
    )
}
