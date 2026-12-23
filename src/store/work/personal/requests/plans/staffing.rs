//! Staffing uses the same versioned profiles, availability report, people
//! catalogue and transactional team writer as the manual workflow.
use super::*;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Input {
    mode: String,
    project: Option<String>,
    count: Option<usize>,
    names: Vec<String>,
    people: Vec<String>,
    exclude: Vec<String>,
    harness: Option<String>,
    profile: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    leader: Option<String>,
    position: Option<String>,
    positions: Vec<String>,
    group: Option<String>,
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name == name.trim()
        && name.len() <= 128
        && !name.chars().any(people::unsafe_char)
}

impl Input {
    fn count(&self) -> Result<usize> {
        let n = self
            .count
            .unwrap_or_else(|| (self.names.len() + self.people.len()).max(1));
        if !(1..=8).contains(&n)
            || self.names.len() + self.people.len() > n
            || !matches!(self.mode.as_str(), "hire" | "transfer" | "fill" | "mixed")
            || self.mode == "mixed" && (self.people.is_empty() || self.people.len() >= n)
            || !self.positions.is_empty() && (self.positions.len() != n || self.position.is_some())
            || self.mode == "hire" && !self.people.is_empty()
            || self.mode == "transfer" && !self.names.is_empty()
            || self.project.is_none()
                && (self.mode != "hire" || self.leader.is_some() || self.group.is_some())
            || self.exclude.len() > 32
            || self
                .names
                .iter()
                .chain(&self.people)
                .chain(&self.exclude)
                .chain(self.position.iter())
                .chain(&self.positions)
                .chain(self.group.iter())
                .chain(self.leader.iter())
                .any(|s| !valid_name(s))
            || self.group.as_ref().is_some_and(|s| s.chars().count() > 64)
            || self
                .harness
                .as_ref()
                .is_some_and(|h| !matches!(h.as_str(), "pi" | "codex" | "dsh" | "agy"))
        {
            return invalid("invalid_staffing_constraints");
        }
        Ok(n)
    }
}

pub(super) fn alias<'a>(env: &'a Value, p: &Value) -> Option<&'a str> {
    if p["source_ref"].is_null() {
        return Some("host login");
    }
    entries(&env["sources"])
        .iter()
        .find(|s| s["source_ref"] == p["source_ref"] && s["available"] == true)?["alias"]
        .as_str()
}

struct Profiles<'a> {
    db: &'a Connection,
    env: &'a Value,
    input: &'a Input,
    uid: &'a str,
    directory: Value,
    installed: Vec<&'a str>,
    snapshot: bool,
}

pub(super) fn binding(p: &Value) -> Value {
    json!({"profile_id":p["profile_id"],"revision":p["revision"]})
}

fn same(p: &Value, b: &Value) -> bool {
    p["profile_id"] == b["profile_id"] && p["revision"] == b["revision"]
}

impl Profiles<'_> {
    // The profile catalogue contains only heads. Resolve a configured
    // revision through the same head, source and availability checks as
    // a live appointment, including older revisions that are still valid.
    fn resolve(&self, binding: &Value) -> Result<Option<Seat>> {
        if !binding.is_object() {
            return Ok(None);
        }
        match models::Binding::from_request(binding)?.resolve(self.db) {
            Ok(seat)
                if self.installed.contains(&seat.harness.as_str())
                    && alias(self.env, &json!(seat)).is_some() =>
            {
                Ok(Some(seat))
            }
            Err(e @ Error::Storage(_)) => Err(e),
            _ => Ok(None),
        }
    }

    fn find(&self, role: &str, person: &Value) -> Result<std::result::Result<Value, Preview>> {
        let x = self.input;
        let db = self.db;
        let mut evidence = availability::Evidence::load(db, Some(&self.installed))?;
        let defaults = entries(&self.directory["defaults"]);
        let person = if let Some(identity) = person["identity"].as_str() {
            profile::record(db, identity)?["binding"].clone()
        } else {
            Value::Null
        };
        let mut bindings = entries(&self.directory["profiles"])
            .iter()
            .filter(|p| {
                p["disabled"] != true && x.profile.as_deref().is_none_or(|id| p["profile_id"] == id)
            })
            .collect::<Vec<_>>();
        if x.profile.is_none() {
            for b in defaults
                .iter()
                .filter(|b| {
                    b["instance"] == ""
                        || (!self.uid.is_empty() && b["instance"] == self.uid && b["role"] == role)
                })
                .chain(std::iter::once(&person))
            {
                if b.is_object() && !bindings.iter().any(|p| same(p, b)) {
                    bindings.push(b);
                }
            }
        }
        let mut candidates = Vec::new();
        for b in bindings {
            let Some(seat) = self.resolve(b)? else {
                continue;
            };
            if x.harness.as_ref().is_some_and(|s| seat.harness != *s)
                || x.model
                    .as_ref()
                    .is_some_and(|s| seat.model.as_ref() != Some(s))
                || x.effort
                    .as_ref()
                    .is_some_and(|s| seat.effort.as_ref() != Some(s))
                || evidence.error(&seat, self.snapshot).is_some()
            {
                continue;
            }
            candidates.push(json!(seat));
        }
        if candidates.is_empty() {
            return Ok(Err(Preview::Unavailable("no_compatible_profile")));
        }
        let preferred = |p: &Value| {
            if x.profile.is_some() {
                return (0, "explicit");
            }
            if defaults.iter().any(|b| {
                !self.uid.is_empty() && b["instance"] == self.uid && b["role"] == role && same(p, b)
            }) {
                return (1, "project_default");
            }
            if same(p, &person) {
                return (2, "person");
            }
            if defaults.iter().any(|b| b["instance"] == "" && same(p, b)) {
                return (3, "global_default");
            }
            (4, "recommendation")
        };
        candidates.sort_by_key(|p| preferred(p).0);
        let p = &candidates[0];
        let (rank, origin) = preferred(p);
        let options: Vec<_> = candidates
            .iter()
            .take_while(|other| preferred(other).0 == rank)
            .collect();
        if options
            .iter()
            .any(|other| other["source_ref"] != p["source_ref"] || other["harness"] != p["harness"])
        {
            let choices = options
                .into_iter()
                .map(|v| {
                    format!(
                        "{} · {} · {} · {}",
                        v["profile_id"].as_str().unwrap_or_default(),
                        alias(self.env, v).unwrap_or_default(),
                        v["harness"].as_str().unwrap_or_default(),
                        v["model"].as_str().unwrap_or("default")
                    )
                })
                .collect();
            return Ok(Err(clarify(
                "Which billing source? · 请选用哪个账号和模型实例",
                choices,
            )?));
        }
        Ok(Ok(
            json!({"binding":binding(p),"harness":p["harness"],"model":p["model"],"effort":p["effort"],
            "account":alias(self.env,p),"origin":origin,"source":p["source_ref"]}),
        ))
    }

    fn chat(&self, runtime: &Value) -> Result<Value> {
        let org = profile::record(self.db, "organization")?;
        let b = &org["binding"];
        if let Some(seat) = self.resolve(b)? {
            let p = json!(seat);
            return Ok(
                json!({"binding":b,"origin":"organization","account":alias(self.env,&p),"harness":p["harness"],
                "model":p["model"],"effort":p["effort"],"source":p["source_ref"]}),
            );
        }
        let mut personal = runtime.clone();
        personal["origin"] = json!("person");
        Ok(personal)
    }
}

fn matches_person(row: &Value, value: &str) -> bool {
    row["id"] == value
        || row["display_name"]
            .as_str()
            .is_some_and(|s| people::fold(s) == people::fold(value))
}

fn choose_existing(
    input: &Input,
    rows: &[Value],
    count: usize,
) -> Result<std::result::Result<Vec<Value>, Preview>> {
    let mut picked = vec![];
    for name in &input.people {
        let matches: Vec<_> = rows.iter().filter(|r| matches_person(r, name)).collect();
        if matches.len() > 1 {
            let choices = matches
                .iter()
                .map(|p| {
                    format!(
                        "{} #{} · {} · {}",
                        p["display_name"].as_str().unwrap_or_default(),
                        p["id"].as_str().unwrap_or_default(),
                        p["role"].as_str().unwrap_or_default(),
                        p["availability"].as_str().unwrap_or_default()
                    )
                })
                .collect();
            return Ok(Err(clarify("Which person? · 请选择同名人员", choices)?));
        }
        let Some(p) = matches.first().copied() else {
            return Ok(Err(Preview::Unavailable("person_not_found")));
        };
        if p["eligible"] != true
            || p["active"] != 0
            || input.exclude.iter().any(|e| matches_person(p, e))
            || picked.iter().any(|a: &Value| a["id"] == p["id"])
        {
            return Ok(Err(Preview::Unavailable("selected_person_unavailable")));
        }
        picked.push(p.clone())
    }
    // A mixed request fixes both the named transfers and the exact number
    // of fresh hires. Never fill its remaining slots from spare capacity.
    if matches!(input.mode.as_str(), "fill" | "transfer") {
        let mut candidates: Vec<_> = rows
            .iter()
            .filter(|r| {
                r["eligible"] == true
                    && matches!(r["availability"].as_str(), Some("idle" | "shareable"))
                    && !input.exclude.iter().any(|e| matches_person(r, e))
                    && !picked.iter().any(|a| a["id"] == r["id"])
            })
            .collect();
        candidates.sort_by_key(|v| v["availability"] != "idle");
        picked.extend(
            candidates
                .into_iter()
                .take(count - input.names.len() - picked.len())
                .cloned(),
        );
        if input.mode == "transfer" && picked.len() < count {
            return Ok(Err(clarify(
                "Not enough available colleagues · 可调入的人员不足，如何处理？",
                vec![
                    "Wait · 暂不办理".into(),
                    "Propose also hiring to fill the gap · 缺额另拟新招".into(),
                ],
            )?));
        }
    }
    Ok(Ok(picked))
}

fn group(db: &Connection, project: &Value, name: &str) -> Result<Value> {
    let state = groups::query(
        db,
        &json!({"action":"groups.list","project":project["project"],"instance":project["instance"]}),
    )?;
    let rows: Vec<_> = entries(&state["groups"])
        .iter()
        .filter(|v| {
            v["archived"] == false
                && v["name"]
                    .as_str()
                    .is_some_and(|s| people::fold(s) == people::fold(name))
        })
        .collect();
    if rows.len() > 1 {
        return conflict("ambiguous_group");
    }
    Ok(json!({"name":name,"id":rows.first().map(|g|&g["group_id"]),"version":state["version"]}))
}

fn project(call: &Call<'_>, input: &Input) -> Result<std::result::Result<Value, Preview>> {
    let db = call.db;
    let mut targets = call.targets()?;
    if targets.len() > 1 {
        let choices = targets
            .iter()
            .map(|v| v["project"].clone())
            .collect::<Vec<_>>();
        return Ok(Err(Preview::Clarify(
            json!({"question":"Which project? · 请选择本次指代的项目","choices":choices,
            "objects":targets,"allow_text":false,"multiple":false}),
        )));
    }
    let Some(mut target) = targets.pop() else {
        return Ok(Err(Preview::Unavailable("project_not_found")));
    };
    let name = field(&target, "project")?.to_owned();
    let p = Store::query_project(db, &name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if !p.members.is_empty() || p.status != "active" || migration_pending(db, &name)? {
        return Ok(Err(Preview::Unavailable(
            "staffing_requires_active_on_demand_project",
        )));
    }
    let b = Board::load(db, &p)?;
    let closing: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs WHERE project=? AND ended_ms IS NULL)",
        [&name],
        |r| r.get(0),
    )?;
    if closing {
        return Ok(Err(Preview::Unavailable("staffing_wait_for_run")));
    }
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    target["snapshot"] = json!(p.snapshot_id.is_some());
    target["grant"] = grants::Gate::load(db, &name, &b)?
        .summary()
        .unwrap_or_default();
    if let Some(leader) = b.leader.as_ref() {
        let active = address::role(db, "0", "leader", Some(&name))?;
        if input
            .leader
            .as_ref()
            .is_some_and(|v| v != leader && v != &active.name)
        {
            return Ok(Err(Preview::Unavailable("leader_already_assigned")));
        }
        target["leader"] = json!(leader);
        target["keep"] = json!(active);
    } else if input.leader.is_none() {
        let mut choices = vec!["First addition leads · 由本批第一人兼任，不增员".to_owned()];
        for id in b.seats.keys().take(6) {
            let contact = address::person(db, id)?;
            choices.push(format!("{} #{id} · 由现有成员负责", contact.name))
        }
        choices.push("Separate plan · 先不办理，另选负责人".into());
        return Ok(Err(clarify(
            "Leader required · 项目尚无负责人，请选择职责安排",
            choices,
        )?));
    } else if let Some(leader) = input
        .leader
        .as_ref()
        .filter(|s| !matches!(s.as_str(), "first" | "first_hire"))
    {
        let mut matches = Vec::new();
        for id in b.seats.keys() {
            let c = address::person(db, id)?;
            if leader == id || people::fold(&c.name) == people::fold(leader) {
                matches.push(c)
            }
        }
        if matches.len() > 1 {
            return Ok(Err(clarify(
                "Who will lead? · 请选择负责人",
                matches
                    .iter()
                    .map(|c| format!("{} #{}", c.name, c.address.id))
                    .collect(),
            )?));
        }
        let Some(existing) = matches.pop() else {
            return Ok(Err(Preview::Unavailable(
                "choose_an_existing_seat_or_first",
            )));
        };
        target["leader"] = json!(existing.address.id);
        target["appoint"] = json!(existing);
    }
    if let Some(name) = input.group.as_deref() {
        target["group"] = group(db, &target, name)?
    }
    Ok(Ok(target))
}

fn proposed(
    db: &Connection,
    input: &Input,
    prior: &Value,
    rows: &[Value],
    n: usize,
) -> Result<Vec<Value>> {
    let mut used = rows
        .iter()
        .filter_map(|p| p["display_name"].as_str().map(String::from))
        .collect::<Vec<_>>();
    used.extend(input.exclude.iter().cloned());
    let mut names = BTreeSet::new();
    let mut planned = Vec::new();
    let old = entries(&prior["effect"]["people"])
        .iter()
        .filter(|v| v["create"] == true)
        .collect::<Vec<_>>();
    for index in 0..n {
        let previous = old.get(index).copied().unwrap_or(&Value::Null);
        let reference = match previous["reference"].as_str() {
            Some(v) => v.to_owned(),
            None => mint_random_hex(16)?,
        };
        let seed = u64::from_str_radix(&sha256_hex(&reference)[..12], 16).unwrap();
        let id = (seed + 1).to_string();
        let custom = input.names.get(index).map(String::as_str);
        let name = custom
            .or_else(|| {
                previous["name"]
                    .as_str()
                    .filter(|_| previous["generated"] == true)
            })
            .map(str::to_owned)
            .unwrap_or_else(|| people::suggest(&used, seed as usize));
        if !valid_name(&name)
            || !names.insert(people::fold(&name))
            || input
                .exclude
                .iter()
                .any(|v| people::fold(v) == people::fold(&name) || *v == id)
        {
            return invalid("conflicting_person_name");
        }
        let saved = if let Some(original) = prior["id"].as_str() {
            step(db, original, &id)?
        } else {
            None
        };
        if let Some(saved) = saved {
            let live = address::person(db, &id)?;
            if live.address.identity != reference
                || live.name != name
                || saved["identity"] != reference
            {
                return conflict("issued_person_changed");
            }
            if rows
                .iter()
                .find(|p| p["id"] == id)
                .is_none_or(|p| p["availability"] != "idle" || p["eligible"] != true)
            {
                return conflict("issued_person_unavailable");
            }
        } else {
            Store::check_new_agent(db, &id, &name)?;
            if custom.is_none() && used.iter().any(|s| people::fold(s) == people::fold(&name)) {
                return conflict("proposed_name_taken");
            }
        }
        used.push(name.clone());
        planned.push(json!({"id":id,"reference":reference,"name":name,"generated":custom.is_none(),"create":true}));
    }
    Ok(planned)
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let db = call.db;
    let input: Input = serde_json::from_value(call.args.clone())
        .map_err(|_| Error::Request("invalid_staffing_fields".into()))?;
    let n = input.count()?;
    let mut target = Value::Null;
    let mut query = json!({});
    if input.project.is_some() {
        target = match project(call, &input)? {
            Ok(p) => p,
            Err(choice) => return Ok(choice),
        };
        if prior["state"] == "executing"
            && prior["effect"]["target"]["instance"] != target["instance"]
        {
            return conflict("stale_project_instance");
        }
        query = json!({"project":target["project"],"expected_instance":target["instance"]});
    }
    let profiles = Profiles {
        db,
        env,
        input: &input,
        uid: query["expected_instance"].as_str().unwrap_or_default(),
        directory: models::list(db, models::version(db)?)?,
        installed: entries(&env["installed"])
            .iter()
            .filter_map(Value::as_str)
            .collect(),
        snapshot: target["snapshot"] == true,
    };
    let report = availability::snapshot(db, &query, Some(&profiles.installed))?;
    let mut available = entries(&report["people"]).to_vec();
    // A partly issued batch must not become its own source of transfers.
    for p in &mut available {
        if entries(&prior["effect"]["people"])
            .iter()
            .any(|v| v["create"] == true && v["id"] == p["id"])
        {
            p["planned"] = json!(true)
        }
    }
    let candidates = available
        .iter()
        .filter(|p| p["planned"] != true)
        .cloned()
        .collect::<Vec<_>>();
    let existing = match choose_existing(&input, &candidates, n)? {
        Ok(v) => v,
        Err(choice) => return Ok(choice),
    };
    let mut people=existing.iter().map(|r|json!({"create":false,"id":r["id"],"name":r["display_name"],"identity":r["identity"],
        "availability":r["availability"],"observation":r["review"],"appointments":entries(&r["appointments"]).len(),"queued":r["queued"]})).collect::<Vec<_>>();
    people.extend(proposed(db, &input, prior, &available, n - existing.len())?);
    if target.is_object() && target["leader"].is_null() {
        let leader = if input.leader.as_deref() == Some("first_hire") {
            let Some(hire) = people.iter().find(|p| p["create"] == true) else {
                return Ok(Preview::Unavailable("no_new_leader_in_plan"));
            };
            hire
        } else {
            &people[0]
        };
        target["leader"] = leader["id"].clone();
        target["appoint"] = json!({"name":leader["name"],"id":leader["id"]})
    }
    for (index, person) in people.iter_mut().enumerate() {
        let role = if target["leader"] == person["id"] {
            "leader"
        } else {
            "member"
        };
        let runtime = match profiles.find(role, person)? {
            Ok(config) => config,
            Err(choice) => return Ok(choice),
        };
        person["role"] = json!(if target.is_null() { "person" } else { role });
        person["position"] = json!(input
            .positions
            .get(index)
            .or(input.position.as_ref())
            .map_or(role, String::as_str));
        if person["create"] == true {
            let mut chat = if target.is_null() {
                let mut c = runtime.clone();
                c["origin"] = json!("person");
                c
            } else {
                profiles.chat(&runtime)?
            };
            if let Some(id) = prior["id"].as_str() {
                if let Some(issued) = step(db, id, field(person, "id")?)? {
                    let actual =
                        profile::selected(db, &address::person(db, field(person, "id")?)?.address)?
                            .0;
                    if actual["binding"] != issued["chat"] {
                        return conflict("issued_profile_changed");
                    }
                    if let Some(old) = entries(&prior["effect"]["people"])
                        .iter()
                        .find(|p| p["id"] == person["id"])
                    {
                        chat = old["chat"].clone()
                    }
                }
            }
            person["chat"] = chat;
        }
        person["runtime"] = runtime;
    }
    Ok(Preview::Plan(
        json!({"kind":"staffing","mode":input.mode,"target":target,"people":people,"exclude":input.exclude,
        "create":n-existing.len(),"transfer":existing.len(),"runs":0,"amount":null}),
    ))
}

fn issue(db: &Connection, r: &Value, req: &Value, p: &Value) -> Result<ControlOutcome> {
    let id = field(p, "id")?;
    let name = field(p, "name")?;
    if req["issue_id"] != id {
        return conflict("unexpected_issuance");
    }
    let agent = Store::insert_agent_record(
        db,
        id,
        name,
        field(req, "token_hash")?,
        field(req, "credentials_path")?,
    )?;
    if agent.display_name != name {
        return conflict("proposed_name_changed");
    }
    // Freeze the exact opaque identity reviewed by the operator before
    // exposing the new contact to any other transaction.
    let identity = field(p, "reference")?;
    db.execute(
        "UPDATE person_profiles SET identity=?,origin=? WHERE agent=? AND identity=?",
        params![
            identity,
            if p["generated"] == true {
                "generated"
            } else {
                "custom"
            },
            id,
            agent.identity
        ],
    )?;
    let contact = address::person(db, id)?;
    if contact.address.identity != identity {
        return conflict("proposed_identity_changed");
    }
    let request = field(r, "id")?;
    if p["chat"]["origin"] == "person" {
        profile::inherit(
            db,
            &json!({"action":"personal.bind","to":contact.address,"scope":"person",
            "version":0,"binding":p["chat"]["binding"],"request_id":format!("chat-{request}-{id}")}),
        )?;
    }
    register(
        db,
        request,
        id,
        &json!({"kind":"created","id":id,"name":name,"identity":identity,"chat":p["chat"]["binding"]}),
    )?;
    publish(db, r, json!({"state":"executing"}))?;
    let record =
        Store::query_agent(db, id)?.ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
    Ok(ControlOutcome::plain(json!(record)))
}

fn join_group(
    tx: &Transaction<'_>,
    target: &Value,
    added: &Value,
    id: &str,
) -> Result<ControlOutcome> {
    let g = &target["group"];
    let mut req =
        json!({"action":"groups.list","project":target["project"],"instance":target["instance"]});
    let list = groups::query(tx, &req)?;
    if list["version"] != g["version"] {
        return conflict("stale_group_version");
    }
    let mut members = vec![];
    for v in entries(&list["roster"]) {
        if entries(added).contains(&v["agent_id"])
            || (g["id"].is_string() && entries(&v["groups"]).contains(&g["id"]))
        {
            members.push(json!({"agent_id":v["agent_id"],"identity":v["identity"],"appointment":v["appointment"]}))
        }
    }
    let plan = if g["id"].is_string() {
        let current = entries(&list["groups"])
            .iter()
            .find(|v| v["group_id"] == g["id"])
            .ok_or_else(|| Error::NotFound("group_not_found".into()))?;
        json!({"kind":"members","group_id":g["id"],"members":members,"contact":current["contact"]})
    } else {
        json!({"kind":"create","name":g["name"],"members":members})
    };
    req["version"] = list["version"].clone();
    req["plan"] = plan;
    req["action"] = json!("groups.preview");
    let checked = groups::handle(tx, &req)?;
    req["action"] = json!("groups.apply");
    req["request_id"] = json!(format!("chat-{id}-group"));
    req["review_id"] = checked.value["review_id"].clone();
    groups::handle(tx, &req)
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    let id = field(r, "id")?;
    let e = &r["effect"];
    let target = &e["target"];
    let mut add = vec![];
    let mut people = vec![];
    for p in entries(&e["people"]) {
        let person = field(p, "id")?;
        if p["create"] == true {
            if step(tx, id, person)?.is_none() {
                if req["phase"] == "issue" {
                    return issue(tx, r, req, p);
                }
                return Ok(ControlOutcome::plain(
                    json!({"issue":{"id":person,"name":p["name"]}}),
                ));
            }
            if !entries(&req["confirmed"]).contains(&p["id"]) {
                if req["phase"] == "issue" {
                    return conflict("unexpected_issuance");
                }
                return Ok(ControlOutcome::plain(json!({"confirm":person})));
            }
        }
        let runtime = &p["runtime"];
        let mut item = runtime["binding"].clone();
        item["agent"] = json!(person);
        item["harness"] = runtime["harness"].clone();
        add.push(item);
        people.push(json!({"id":person,"name":p["name"],"created":p["create"],"role":p["role"],"position":p["position"],"profile":runtime["binding"]}));
    }
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let mut result = json!({"kind":"staffing","people":people,"created":e["create"],"transferred":e["transfer"],"joined":0});
    let mut outcome = ControlOutcome::plain(Value::Null);
    if target.is_object() {
        let mut input = json!({"action":"staffing","step":"preview","project":target["project"],
            "expected_instance":target["instance"],"plan":{"kind":"team","add":add,"leader":target["leader"]}});
        let review = Store::secretary_tx(
            tx,
            &json!({"action":"staffing","input":input,"installed":req["platform"]["installed"]}),
        )?;
        input["step"] = json!("apply");
        input["review_id"] = review.value["review_id"].clone();
        input["request_id"] = json!(format!("chat-{id}-team"));
        outcome = Store::secretary_tx(
            tx,
            &json!({"action":"staffing","input":input,"installed":req["platform"]["installed"]}),
        )?;
        if outcome.value["status"] != "done" || entries(&outcome.value["added"]).len() != add.len()
        {
            return conflict("team_not_applied");
        }
        result["joined"] = json!(add.len());
        result["version"] = outcome.value["version"].clone();
        result["project"] = target["project"].clone();
        result["leader"] = target["leader"].clone();
        register(
            tx,
            id,
            "team",
            &json!({"kind":"joined","project":target["project"],"instance":target["instance"],"added":outcome.value["added"],"version":result["version"]}),
        )?;
        if target["group"].is_object() {
            let group = join_group(tx, target, &outcome.value["added"], id)?;
            result["group"] = target["group"]["name"].clone();
            register(
                tx,
                id,
                "group",
                &json!({"kind":"group","group_id":group.value["group_id"],"version":group.value["version"]}),
            )?;
            outcome.events.extend(group.events)
        }
    }
    outcome.value = result;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revised() -> Store {
        let store = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
        let db = &store.db;
        for mut change in [
            json!({"action":"create","name":"Engineering","harness":"pi","model":"fixture/original"}),
            json!({"action":"default.set","harness":"pi","revision":1}),
            json!({"action":"edit","name":"Engineering","harness":"pi","model":"fixture/edited","revision":1}),
        ] {
            change["profile_id"] = json!("work");
            change["request_id"] = change["action"].clone();
            change["version"] = json!(models::version(db).unwrap());
            if change["action"] == "edit" {
                let pin = json!({"profile_id":"work","revision":1});
                people::insert(db, "8101", "Test One").unwrap();
                let person = address::person(db, "8101").unwrap().address;
                profile::bind(db,&json!({"action":"personal.bind","to":person,"scope":"person","version":0,"binding":pin,"request_id":"person"})).unwrap();
                profile::bind(db,&json!({"action":"personal.bind","scope":"default","version":0,"binding":pin,"request_id":"org"})).unwrap();
            }
            models::write_model(db, &change).unwrap();
        }
        store
    }

    fn profiles<'a>(db: &'a Connection, input: &'a Input) -> Profiles<'a> {
        Profiles {
            db,
            env: &Value::Null,
            input,
            uid: "project-a",
            directory: models::list(db, models::version(db).unwrap()).unwrap(),
            installed: vec!["pi"],
            snapshot: false,
        }
    }

    fn seat(profiles: &Profiles<'_>, person: &Value) -> Value {
        let Ok(found) = profiles.find("member", person).unwrap() else {
            panic!("expected one usable seat")
        };
        found
    }

    #[test]
    fn pinned_staffing_defaults_survive_a_new_catalog_revision() {
        let s = revised();
        let db = &s.db;
        let standard = Input::default();
        let p = profiles(db, &standard);
        assert_eq!(p.directory["profiles"][0]["revision"], 2);
        let global = seat(&p, &Value::Null);
        assert_eq!(global["model"], "fixture/original");
        assert_eq!(global["origin"], "global_default");
        let mut project = profiles(db, &standard);
        project.directory["defaults"][0]["instance"] = json!("project-a");
        project.directory["defaults"][0]["role"] = json!("member");
        let assigned = seat(&project, &Value::Null);
        assert_eq!(assigned["binding"]["revision"], 1);
        assert_eq!(assigned["origin"], "project_default");
        let latest = Input {
            profile: Some("work".into()),
            ..Default::default()
        };
        assert_eq!(
            seat(&profiles(db, &latest), &Value::Null)["model"],
            "fixture/edited"
        );
        models::write_model(db,&json!({"action":"disable","profile_id":"work","revision":2,"request_id":"disable","version":models::version(db).unwrap()})).unwrap();
        assert!(profiles(db, &standard)
            .find("member", &Value::Null)
            .unwrap()
            .is_err());
    }

    #[test]
    fn pinned_staffing_person_and_organization_are_independent_of_the_latest_revision() {
        let s = revised();
        let db = &s.db;
        let pin = json!({"profile_id":"work","revision":1});
        let person = address::person(db, "8101").unwrap().address;
        let ordinary = Input::default();
        let mut p = profiles(db, &ordinary);
        p.directory["defaults"] = json!([]);
        let runtime = seat(&p, &json!({"identity":person.identity}));
        assert_eq!(runtime["origin"], "person");
        assert_eq!(runtime["binding"], pin);
        let fallback = seat(&p, &Value::Null);
        assert_eq!(fallback["binding"]["revision"], 2);
        let chat = p.chat(&fallback).unwrap();
        assert_eq!(chat["origin"], "organization");
        assert_eq!(chat["binding"], pin);
        assert_eq!(chat["model"], "fixture/original");
    }
}
