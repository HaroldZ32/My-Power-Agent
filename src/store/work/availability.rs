//! One read transaction for a local staffing decision. Load people in sets,
//! then check project and order dependencies. Never contact an inference host.
use super::*;
use crate::orchestrator::sources::SourceRef;

#[derive(Default, Serialize)]
struct Load {
    appointments: Vec<Value>,
    active: usize,
    active_kind: Option<&'static str>,
    active_run: Option<String>,
    finishing: bool,
    queued: usize,
    waiting: usize,
    blocked: usize,
    reviews: usize,
    meetings: usize,
    matters: usize,
    lifecycle: Option<String>,
    #[serde(skip)]
    resident: bool,
    #[serde(skip)]
    identity: Option<String>,
    #[serde(skip)]
    changes: Vec<String>,
}

type Loads = BTreeMap<String, Load>;
type ResidentSeats = BTreeMap<String, BTreeMap<String, Seat>>;

fn pending(db: &Connection, loads: &mut Loads) -> Result<()> {
    let mut st = db.prepare(
        "SELECT w.owner,w.id,w.result IS NOT NULL,m.run IS NOT NULL
        FROM work_runs w LEFT JOIN meeting_runs m ON w.id=m.run WHERE w.ended_ms IS NULL",
    )?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let load = loads.entry(r.get(0)?).or_default();
        load.active += 1;
        load.active_run = Some(r.get(1)?);
        load.finishing = r.get(2)?;
        load.active_kind = Some(if r.get(3)? { "meeting" } else { "work" });
    }
    let mut st = db.prepare(
        "SELECT DISTINCT c.value->>'agent',m.uid,m.id,m.revision
        FROM (SELECT uid,id,body,json_extract(body,'$.revision') revision FROM requirement_meetings
          WHERE phase NOT IN ('CLOSED','CANCELLED')) m
        JOIN project_instances i USING(uid) JOIN projects p ON p.name=i.project,
             json_each(m.body,'$.cells') c
        WHERE p.status IN ('active','paused') ORDER BY 1,2,3",
    )?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let load = loads.entry(r.get(0)?).or_default();
        load.meetings += 1;
        load.changes.push(format!(
            "meeting:{}:{}:{}",
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?
        ));
    }
    // A matter following an order is already counted with its owner.
    let mut st = db.prepare(
        "SELECT waiting_for,id,revision FROM secretary_matters
        WHERE state='waiting_member' AND waiting_for IS NOT NULL AND order_id IS NULL ORDER BY id",
    )?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let load = loads.entry(r.get(0)?).or_default();
        load.matters += 1;
        load.changes.push(format!(
            "matter:{}:{}",
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?
        ));
    }
    Ok(())
}

/// Evidence belongs to the exact harness, profile revision and selected model.
/// An installed binary or a host default is not proof of a usable account.
pub(super) struct Evidence<'a> {
    installed: Option<&'a [&'a str]>,
    profiles: BTreeMap<(String, i64), models::Profile>,
    latest: BTreeMap<String, i64>,
    observations: BTreeMap<(String, String), Value>,
    run_history: BTreeMap<(String, String), (usize, Option<i64>)>,
    sources: BTreeMap<(String, u64), bool>,
    state: Option<&'a Path>,
}

impl<'a> Evidence<'a> {
    pub(super) fn load(db: &'a Connection, installed: Option<&'a [&'a str]>) -> Result<Self> {
        let mut profiles = BTreeMap::new();
        let mut latest = BTreeMap::new();
        let mut st = db.prepare("SELECT body FROM model_profiles ORDER BY id,revision")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let p: models::Profile = decode(r.get(0)?)?;
            let key = (p.binding.profile_id.clone(), p.binding.revision);
            latest.insert(key.0.clone(), key.1);
            profiles.insert(key, p);
        }
        let mut observations = BTreeMap::new();
        let mut run_history: BTreeMap<(String, String), (usize, Option<i64>)> = BTreeMap::new();
        let mut st = db.prepare(
            "WITH stats AS (
               SELECT w.owner, i.uid, max(w.rowid) AS n,
                      count(*) AS cnt, max(coalesce(w.ended_ms, w.started_ms)) AS last_ms
               FROM work_runs w
               JOIN project_instances i ON w.project=i.project
               LEFT JOIN run_environments e ON e.run=w.id
               LEFT JOIN person_profiles p ON p.agent=w.owner
               WHERE e.run IS NULL
                  OR (e.claim->>'instance'=i.uid
                      AND (p.identity IS NULL OR e.claim->>'owner_identity' IS NULL OR p.identity=e.claim->>'owner_identity'))
               GROUP BY w.owner, i.uid
             )
             SELECT s.uid, s.owner,
               CASE WHEN e.run IS NOT NULL AND p.agent IS NOT NULL AND e.claim->>'instance'=s.uid
                    THEN json_object('run',w.id,'harness',e.claim->>'harness',
                      'requested',e.claim->>'requested_model','actual',e.session->>'model',
                      'requested_effort',e.claim->>'requested_effort','effort',e.session->>'effort',
                      'sent_effort',e.session->>'sent_effort','effort_status',e.session->>'effort_status',
                      'profile_id',e.claim->>'profile_id','profile_revision',e.claim->>'profile_revision',
                      'observed_ms',coalesce(w.ended_ms,w.started_ms))
                    ELSE NULL END,
               s.cnt, s.last_ms
             FROM stats s
             JOIN work_runs w ON w.rowid=s.n
             LEFT JOIN run_environments e ON e.run=w.id
             LEFT JOIN person_profiles p ON p.agent=s.owner AND p.identity=e.claim->>'owner_identity'
             UNION ALL
             SELECT scope, owner, body, 1, body->>'observed_ms'
             FROM role_observations WHERE scope NOT IN ('','chat')",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let key: (String, String) = (r.get(0)?, r.get(1)?);
            let cnt: i64 = r.get(3)?;
            let last_ms: Option<i64> = r.get(4)?;
            run_history.insert(key.clone(), (cnt.max(0) as usize, last_ms));
            if let Some(raw_obs) = r.get::<_, Option<String>>(2)? {
                observations.insert(key, decode(raw_obs)?);
            }
        }
        Ok(Self {
            installed,
            profiles,
            latest,
            observations,
            run_history,
            sources: BTreeMap::new(),
            state: db.path().and_then(|p| Path::new(p).parent()),
        })
    }

    pub(super) fn current_profiles(&self) -> impl Iterator<Item = &models::Profile> {
        self.profiles.iter().filter_map(|((id, rev), p)| {
            (!p.deleted && self.latest.get(id) == Some(rev)).then_some(p)
        })
    }

    fn source_present(&mut self, source: &SourceRef) -> bool {
        *self
            .sources
            .entry((source.source_id.clone(), source.revision))
            .or_insert_with(|| {
                crate::orchestrator::sources::supports_private_sources()
                    && self.state.is_some_and(|state| source.installed(state))
            })
    }

    pub(super) fn error(&mut self, seat: &Seat, snapshot: bool) -> Option<&'static str> {
        if snapshot && !seat.snapshot_allowed() {
            return Some("agy_snapshot_requires_gemini");
        }
        if seat.effort.is_some() && !seat.snapshot_allowed() {
            return Some("agy_effort_requires_gemini");
        }
        if self
            .installed
            .is_some_and(|list| !list.contains(&seat.harness.as_str()))
        {
            return Some("host_unavailable");
        }
        if let Some(binding) = &seat.profile {
            let id = &binding.profile_id;
            let Some(latest) = self
                .latest
                .get(id)
                .and_then(|rev| self.profiles.get(&(id.clone(), *rev)))
            else {
                return Some("profile_not_found");
            };
            if latest.deleted {
                return Some("profile_not_found");
            }
            if latest.disabled {
                return Some("profile_disabled");
            }
            let Some(p) = self.profiles.get(&(id.clone(), binding.revision)) else {
                return Some("profile_revision_not_found");
            };
            if p.disabled
                || p.deleted
                || p.harness != seat.harness
                || p.model != seat.model
                || p.effort != seat.effort
                || p.source_ref != seat.source_ref
            {
                return Some("profile_binding_mismatch");
            }
        } else if seat.source_ref.is_some() {
            return Some("profile_binding_mismatch");
        }
        if seat
            .source_ref
            .as_ref()
            .is_some_and(|source| !self.source_present(source))
        {
            return Some("model_source_unavailable");
        }
        None
    }

    fn describe_with_mode(
        &mut self,
        owner: &str,
        uid: &str,
        seat: &Seat,
        snapshot: bool,
        mode: &str,
        resident_started: bool,
    ) -> Value {
        let issue = self.error(seat, snapshot);
        let key = (uid.to_owned(), owner.to_owned());
        let prior = self.observations.get(&key);
        let profile = seat.profile.as_ref();
        let observation = prior.filter(|p| {
            p["harness"] == seat.harness
                && p["requested"] == json!(seat.model)
                && p["requested_effort"] == json!(seat.effort)
                && p["profile_id"] == json!(profile.map(|b| &b.profile_id))
                && p["profile_revision"] == json!(profile.map(|b| b.revision))
        });
        let actual = observation.and_then(|p| p["actual"].as_str());
        let effort_conflict = observation
            .is_some_and(|p| matches!(p["effort_status"].as_str(), Some("mismatch" | "rejected")));
        let has_prior_activity = match mode {
            "on_demand" => {
                self.run_history.get(&key).is_some_and(|(cnt, _)| *cnt > 0) || prior.is_some()
            }
            "resident" => resident_started || prior.is_some(),
            _ => prior.is_some(),
        };
        let prior_observed_ms = prior
            .and_then(|p| p["observed_ms"].as_i64())
            .or_else(|| self.run_history.get(&key).and_then(|(_, t)| *t));
        let state = if issue.is_some() {
            "unavailable"
        } else if let Some(actual) = actual {
            if effort_conflict
                || seat.model.as_deref().is_some_and(|expected| {
                    expected != actual
                        && !observation.is_some_and(|p| {
                            seat.harness == "pi"
                                && expected.rsplit_once(':').is_some_and(|(base, level)| {
                                    base == actual
                                        && p["sent_effort"] == level
                                        && p["effort"] == level
                                        && p["effort_status"] == "verified"
                                })
                        })
                })
            {
                "mismatch"
            } else {
                "observed"
            }
        } else if effort_conflict {
            "mismatch"
        } else if seat.model.is_none() {
            "host_default"
        } else {
            "unverified"
        };
        let obs_status = if state == "unverified" {
            if has_prior_activity {
                "unobserved"
            } else {
                "never_run"
            }
        } else {
            state
        };
        let observed_ms = observation.and_then(|p| p["observed_ms"].as_i64());
        let observed_run = observation.and_then(|p| p["run"].as_str());
        json!({
            "harness": seat.harness,
            "model": seat.model,
            "model_state": state,
            "observation_status": obs_status,
            "model_issue": issue,
            "actual": actual,
            "effort": seat.effort,
            "sent_effort": observation.map(|p| &p["sent_effort"]),
            "reported_effort": observation.map(|p| &p["effort"]),
            "effort_status": observation
                .map(|p| &p["effort_status"])
                .filter(|s| s.is_string())
                .cloned()
                .unwrap_or_else(|| {
                    if seat.effort.is_some() {
                        json!("unverified")
                    } else {
                        Value::Null
                    }
                }),
            "observed_ms": observed_ms,
            "observed_run": observed_run,
            "prior_observed_ms": if observed_ms.is_none() { json!(prior_observed_ms) } else { Value::Null },
            "profile_id": profile.map(|b| &b.profile_id),
            "profile_revision": profile.map(|b| b.revision),
            "catalog_revision": profile.and_then(|b| self.latest.get(&b.profile_id)),
        })
    }

    fn describe(&mut self, owner: &str, uid: &str, seat: &Seat, snapshot: bool) -> Value {
        self.describe_with_mode(owner, uid, seat, snapshot, "on_demand", false)
    }
}

fn residents(
    db: &Connection,
    loads: &mut Loads,
    evidence: &mut Evidence<'_>,
) -> Result<ResidentSeats> {
    let mut seats = ResidentSeats::new();
    let mut st=db.prepare("SELECT a.id,a.lifecycle_status,pm.project_name,pm.is_leader,pm.role,
        pm.harness,pm.model,i.uid,r.runtime,p.status,pm.hired_ms,person.identity FROM agents a
        LEFT JOIN person_profiles person ON person.agent=a.id
        LEFT JOIN project_members pm ON pm.agent_id=a.id LEFT JOIN project_instances i ON i.project=pm.project_name
        LEFT JOIN projects p ON p.name=pm.project_name
        LEFT JOIN role_preferences r ON r.scope=i.uid AND r.owner=a.id AND r.harness=pm.harness")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let load = loads.entry(id.clone()).or_default();
        load.lifecycle = Some(r.get(1)?);
        load.identity = r.get(11)?;
        if let Some(project) = r.get::<_, Option<String>>(2)? {
            load.resident = true;
            let uid: String = r.get(7)?;
            let role: String = r.get(4)?;
            let role = people::resident_role(r.get(3)?, &role);
            let seat = match r.get::<_, Option<String>>(8)? {
                Some(raw) => decode(raw)?,
                None => Seat::native(&r.get::<_, String>(5)?, r.get(6)?),
            };
            let resident_started = load.lifecycle.as_deref().is_some_and(|st| st != "spawned");
            let model =
                evidence.describe_with_mode(&id, &uid, &seat, false, "resident", resident_started);
            seats.entry(project.clone()).or_default().insert(id, seat);
            load.appointments.push(
                json!({"project":project,"instance":uid,"mode":"resident","role":role,
                "status":r.get::<_,String>(9)?,"runtime":model}),
            );
            load.changes
                .push(format!("resident:{}", r.get::<_, i64>(10)?));
        }
    }
    Ok(seats)
}

fn service_roles(
    db: &Connection,
    manager: &Value,
    manager_in_term: bool,
    secretary: &str,
    loads: &mut Loads,
    evidence: &mut Evidence<'_>,
) -> Result<()> {
    let mut config = roles::services(db)?;
    for (role, owner) in [
        ("secretary", Some(secretary)),
        ("manager", manager["agent"].as_str()),
    ] {
        let Some(id) = owner else {
            continue;
        };
        let runtime = if config["seats"][role].is_object() {
            let seat: Seat = decode(config["seats"][role].to_string())?;
            // Only roles::services has checked the current holder and epoch.
            if let Some(report) = config["runtime_observations"].get_mut(role) {
                evidence
                    .observations
                    .insert((String::new(), role.into()), report.take());
            }
            evidence.describe_with_mode(role, "", &seat, false, "service", false)
        } else {
            json!({"model_state":"unconfigured"})
        };
        let load = loads.entry(id.to_owned()).or_default();
        let mut seat =
            json!({"mode":"service","role":role,"runtime":runtime,"version":config["version"]});
        if role == "manager" {
            let policy = &manager["policy"];
            if policy["scope"] == "organization" {
                seat["scope"] = json!("organization");
            } else {
                seat["scope"] = json!("projects");
                seat["projects"] = json!(policy["projects"]
                    .as_object()
                    .into_iter()
                    .flat_map(|projects| projects.keys())
                    .collect::<Vec<_>>());
            }
            seat["in_term"] = json!(manager_in_term);
            seat["level"] = policy["level"].clone();
            seat["expires_ms"] = policy["expires_ms"].clone();
            seat["epoch"] = manager["epoch"].clone();
        }
        load.appointments.push(seat);
    }
    Ok(())
}

fn projects(
    db: &Connection,
    target: Option<&str>,
    mut seats: ResidentSeats,
    loads: &mut Loads,
    evidence: &mut Evidence<'_>,
) -> Result<Value> {
    let mut selected = Value::Null;
    let mut st = db.prepare(
        "SELECT p.name,p.status,i.uid,s.head,b.body,
        p.leader_id, EXISTS(SELECT 1 FROM project_members m WHERE m.project_name=p.name)
        FROM projects p JOIN project_instances i ON p.name=i.project
        LEFT JOIN snapshot_projects s ON s.uid=i.uid LEFT JOIN work_boards b ON b.project=p.name
        WHERE p.status IN ('paused','active') ORDER BY p.name",
    )?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let project: String = r.get(0)?;
        let status: String = r.get(1)?;
        let uid: String = r.get(2)?;
        let head: Option<String> = r.get(3)?;
        let snapshot = head.is_some();
        let mut board: Board = r
            .get::<_, Option<String>>(4)?
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        if !board.enabled {
            board.leader = r.get(5)?;
            board.seats = seats.remove(&project).unwrap_or_default();
        }
        if target == Some(&project) {
            selected = json!({"project":project,"instance":uid,"version":board.version,"status":status,
                "leader":board.leader,"snapshot":snapshot,"resident":r.get::<_,bool>(6)?});
        }
        if board.enabled {
            for (id, seat) in &board.seats {
                let load = loads.entry(id.clone()).or_default();
                let role = if board.leader(id) { "leader" } else { "member" };
                let runtime = evidence.describe(id, &uid, seat, snapshot);
                if let Some(error) = runtime["model_issue"].as_str() {
                    board.runtime_errors.insert(id.clone(), error.to_owned());
                }
                let pending_runtime = board
                    .pending_runtimes
                    .get(id)
                    .map(|pending| evidence.describe(id, &uid, pending, snapshot));
                load.appointments.push(
                    json!({"project":project,"instance":uid,"version":board.version,
                    "mode":"on_demand","status":status,"role":role,"runtime":runtime,
                    "pending_change":pending_runtime.is_some(),"pending_runtime":pending_runtime}),
                );
                load.changes.push(format!(
                    "seat:{}:{}",
                    uid,
                    board.appointments.get(id).map_or("", String::as_str)
                ));
            }
        }
        if !board.orders.is_empty() {
            board.hydrate_orders(db, &project, head.as_deref())?;
            board.verify_owners(|id| loads.get(id)?.identity.as_deref());
            board.hydrate_inputs(db, &project)?;
        }
        for order in &board.orders {
            if matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED" | "RUNNING") {
                continue;
            }
            let owner = if order.parent.is_none() {
                board.leader.as_ref().unwrap_or(&order.owner)
            } else {
                &order.owner
            };
            if order.parent.is_some()
                && matches!(order.state.as_str(), "SUBMITTED" | "FAILED" | "WAITING")
            {
                if let Some(leader) = board.leader.as_ref().filter(|v| *v != owner) {
                    loads.entry(leader.clone()).or_default().reviews += 1;
                }
            }
            if !order.owner_verified {
                continue;
            }
            let load = loads.entry(owner.clone()).or_default();
            load.changes
                .push(format!("order:{}:{}:{}", uid, order.id, order.version));
            match order.state.as_str() {
                "READY" if board.blockers_for_status(order, &status).is_empty() => load.queued += 1,
                "READY" | "DRAFT" => load.blocked += 1,
                "SUBMITTED" => load.reviews += 1,
                _ => load.waiting += 1,
            }
        }
    }
    if target.is_some() && selected.is_null() {
        return Err(Error::NotFound("project_not_found".into()));
    }
    Ok(selected)
}

fn classify(load: &Load, blocked: Option<&str>) -> (&'static str, String) {
    if let Some(reason) = blocked {
        return ("ineligible", reason.to_owned());
    }
    let (state, reason) = if load.active > 0 {
        (
            "running",
            if load.finishing {
                "finishing"
            } else if load.active_kind == Some("meeting") {
                "meeting_run"
            } else {
                "work_run"
            },
        )
    } else if load.meetings > 0 {
        ("scheduled", "meeting_pending")
    } else if load.queued > 0 {
        ("scheduled", "orders_queued")
    } else if load.waiting > 0 {
        ("scheduled", "orders_waiting")
    } else if load.blocked > 0 {
        ("scheduled", "orders_blocked")
    } else if load.reviews > 0 {
        ("scheduled", "pending_review")
    } else if load.matters > 0 {
        ("scheduled", "pending_matter")
    } else if !load.appointments.is_empty() {
        ("shareable", "on_demand_assignment")
    } else {
        ("idle", "no_assignments")
    };
    (state, reason.into())
}

pub(in crate::store) fn snapshot(
    db: &Connection,
    req: &Value,
    installed: Option<&[&str]>,
) -> Result<Value> {
    let project = req
        .get("project")
        .map(|_| field(req, "project"))
        .transpose()?;
    let role = req
        .get("role")
        .map(|_| field(req, "role"))
        .transpose()?
        .unwrap_or("member");
    if !matches!(role, "leader" | "member") {
        return invalid("invalid_candidate_role");
    }
    if (req.get("profile_id").is_some() != req.get("revision").is_some())
        || (req.get("model").is_some() && req.get("profile_id").is_some())
        || (req.get("effort").is_some() && req.get("model").is_none())
        || (req.get("harness").is_none()
            && (req.get("model").is_some() || req.get("profile_id").is_some()))
    {
        return invalid("ambiguous_model_setting");
    }
    let now = now_ms();
    let mut loads = Loads::new();
    let mut evidence = Evidence::load(db, installed)?;
    let seats = residents(db, &mut loads, &mut evidence)?;
    pending(db, &mut loads)?;
    let target = projects(db, project, seats, &mut loads, &mut evidence)?;
    if req
        .get("expected_instance")
        .is_some_and(|v| v != &target["instance"])
    {
        return conflict("stale_project_instance");
    }
    let manager = director::appointment_terms(db)?;
    let manager_in_term = director::authority::in_term(&manager["policy"], now);
    let secretary = secretary_id(db)?;
    service_roles(
        db,
        &manager,
        manager_in_term,
        &secretary,
        &mut loads,
        &mut evidence,
    )?;
    let runtime = if req.get("harness").is_some() {
        let h = models::harness(req)?;
        let seat = if req.get("profile_id").is_some() {
            let seat = models::Binding::from_request(req)?.resolve(db)?;
            if seat.harness != h {
                return invalid("profile_harness_mismatch");
            }
            seat
        } else if req.get("model").is_some() {
            Seat::explicit(&h, req, None)?
        } else {
            models::default_seat(db, target["instance"].as_str().unwrap_or(""), role, &h)?.0
        };
        Some(seat)
    } else {
        None
    };
    let requirement = runtime
        .as_ref()
        .map(|seat| evidence.describe("", "", seat, target["snapshot"] == true))
        .unwrap_or_default();
    let mut people = people::matches(db, "")?;
    let mut candidates = Vec::new();
    for row in &mut people {
        let id = field(row, "id")?.to_owned();
        let load = loads.remove(&id).unwrap_or_default();
        if row["role"] == "agent" && load.appointments.iter().any(|a| a["mode"] == "on_demand") {
            row["role"] = json!(if load.appointments.iter().any(|a| a["role"] == "leader") {
                "leader"
            } else {
                "member"
            });
        }
        let current = load
            .appointments
            .iter()
            .find(|a| a["instance"].is_string() && a["instance"] == target["instance"]);
        let rejection = if id == secretary {
            Some("reserved_secretary")
        } else if manager["agent"] == id {
            Some(if manager_in_term {
                "manager_appointment"
            } else {
                "manager_release_required"
            })
        } else if load.lifecycle.is_none() {
            Some("identity_unavailable")
        } else if load.resident {
            Some("resident_assignment")
        } else if target["resident"] == true {
            Some("resident_project")
        } else if current.is_some() {
            Some("already_on_team")
        } else if role == "leader" && target["leader"].is_string() {
            Some("leader_already_assigned")
        } else {
            requirement["model_issue"].as_str()
        };
        let (state, reason) = classify(&load, rejection);
        if rejection.is_none() {
            candidates.push(id.clone());
        }
        let mut version_material =
            json!([row, load.changes, load, target, role, runtime, requirement]);
        if manager["agent"] == id {
            version_material
                .as_array_mut()
                .unwrap()
                .push(manager["epoch"].clone());
        }
        let model_state = current
            .or_else(|| {
                load.appointments.iter().find(|a| {
                    matches!(
                        a["runtime"]["model_state"].as_str(),
                        Some("unavailable" | "mismatch")
                    )
                })
            })
            .or_else(|| load.appointments.first())
            .and_then(|a| a["runtime"]["model_state"].as_str())
            .unwrap_or("unconfigured");
        row["model_state"] = json!(model_state);
        row["availability"] = json!(state);
        row["eligible"] = json!(rejection.is_none());
        row["reason"] = json!(reason);
        let fingerprint = sha256_hex(&json!([version_material, reason]).to_string());
        row["review"] = json!({"id":id,"identity":row["identity"],"revision":row["revision"],
            "project":project,"instance":target["instance"],"role":role,"harness":req["harness"],"observation":fingerprint});
        row.as_object_mut()
            .unwrap()
            .extend(json!(load).as_object().unwrap().clone());
    }
    let observation = sha256_hex(&json!([target, people, requirement]).to_string());
    if req
        .get("expected_observation")
        .is_some_and(|expected| expected != &observation)
    {
        return conflict("availability_changed");
    }
    Ok(
        json!({"capabilities":["people.v1","people.availability.v1"],"observed_ms":now,
        "observation":observation,"target":target,"role":role,"requirement":requirement,"people":people,"candidates":candidates}),
    )
}

pub(in crate::store::work) fn group_memberships(
    db: &Connection,
) -> Result<BTreeMap<(String, String), Vec<String>>> {
    let mut out: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    if !database::has_table(db, "work_group_members")? {
        return Ok(out);
    }
    let mut stmt = db.prepare(
        "SELECT m.agent,m.uid,g.name FROM work_group_members m
         JOIN work_groups g ON g.uid=m.uid AND g.group_id=m.group_id
         WHERE m.ended_ms IS NULL AND g.archived=0
         ORDER BY m.agent,m.uid,g.name",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        out.entry((r.get(0)?, r.get(1)?))
            .or_default()
            .push(r.get(2)?);
    }
    Ok(out)
}

pub(super) fn recheck(
    db: &Connection,
    project: &str,
    req: &Value,
    review: &Value,
    installed: Option<&[&str]>,
) -> Result<()> {
    let id = field(req, "agent")?;
    let mut query = json!({"project":project, "expected_instance":review["instance"]});
    for key in [
        "role",
        "harness",
        "model",
        "effort",
        "profile_id",
        "revision",
    ] {
        if let Some(value) = req.get(key) {
            query[key] = value.clone();
        }
    }
    let report = snapshot(db, &query, installed)?;
    let person = report["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id);
    if person.is_none_or(|p| p["eligible"] != true || &p["review"] != review) {
        return conflict("person_changed");
    }
    Ok(())
}
