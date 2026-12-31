//! Pin each resolved profile before asking about another seat. Rebuild every
//! reviewed field on execution, including already-issued identities and chat.
use super::*;

pub(in crate::store::work::personal::requests::plans::staffing) fn verify(
    p: &Profiles<'_>,
    rt: &Value,
    new: &[Value],
) -> PlanCheck<Value> {
    let b = &rt["binding"];
    if let Some(plan) = new.iter().find(|v| v["profile_id"] == b["profile_id"]) {
        if b["revision"] != 1
            || plan["spec"]["source_ref"] != rt["source"]
            || ["harness", "model", "effort", "account"]
                .iter()
                .any(|k| plan[*k] != rt[*k])
            || alias(p.env, &plan["spec"]) != rt["account"].as_str()
        {
            return Ok(Err(Preview::Unavailable("planned_profile_changed")));
        }
    } else {
        let Some(seat) = p.resolve(b)? else {
            return Ok(Err(Preview::Unavailable("no_compatible_profile")));
        };
        let mut evidence = availability::Evidence::load(p.db, Some(&p.installed))?;
        if json!(seat.source_ref) != rt["source"]
            || seat.harness != rt["harness"]
            || seat.model.as_deref() != rt["model"].as_str()
            || seat.effort.as_deref() != rt["effort"].as_str()
            || alias(p.env, &json!(seat)) != rt["account"].as_str()
            || evidence.error(&seat, p.snapshot).is_some()
        {
            return Ok(Err(Preview::Unavailable("profile_changed")));
        }
    }
    Ok(Ok(rt.clone()))
}

fn runtime(
    call: &Call<'_>,
    d: &Draft,
    s: &Value,
    person: &Value,
    p: &Profiles<'_>,
    new: &mut Vec<Value>,
) -> PlanCheck<Value> {
    let pin = &d.data["pins"][field(s, "seat_ref")?];
    if pin.is_object() {
        return verify(p, &pin["runtime"], new);
    }
    let r = &s["runtime"];
    if r["policy"] == "choose" && !r["harness"].is_string() {
        let hosts = p.hosts();
        let mut saved = vec![];
        for row in entries(&p.directory["profiles"]) {
            if row["disabled"] != true && p.resolve(&binding(row))?.is_some() {
                saved.push(row);
            }
        }
        if hosts.is_empty() && saved.is_empty() {
            return Ok(Err(Preview::Unavailable("no_compatible_profile")));
        }
        return Ok(Err(p.pick_runtime(
            &hosts,
            &saved,
            "Choose a harness or profile · 请选择宿主或已有配置",
        )?));
    }
    if r["policy"] == "default" || p.input.selected_binding.is_some() {
        return p.find(field(s, "role")?, person);
    }
    discovery::resolve(call, d, s, p, new)
}

fn changes(d: &Draft, people: &[Value], prior: &Value) -> Vec<Value> {
    let mut changes = vec![];
    let baseline = entries(&d.data["baseline"]);
    for old in baseline {
        if !d.seats.iter().any(|s| s["seat_ref"] == old["seat_ref"]) {
            changes.push(json!({"seat_ref":old["seat_ref"],"name":old["name"],"op":"remove","field":"role","before":old["role"],"after":null}));
        }
    }
    for p in people {
        let Some(old) = baseline.iter().find(|s| s["seat_ref"] == p["seat_ref"]) else {
            changes.push(json!({"seat_ref":p["seat_ref"],"name":p["name"],"op":"add","field":"role","before":null,"after":p["role"]}));
            continue;
        };
        let before = entries(&prior["effect"]["people"])
            .iter()
            .find(|v| v["identity"] == old["person_ref"] || v["reference"] == old["person_ref"])
            .unwrap_or(&Value::Null);
        for (k, a, b) in [
            ("role", &old["role"], &p["role"]),
            ("title", &old["title"], &p["position"]),
            (
                "harness",
                &before["runtime"]["harness"],
                &p["runtime"]["harness"],
            ),
            ("model", &before["runtime"]["model"], &p["runtime"]["model"]),
            (
                "account",
                &before["runtime"]["account"],
                &p["runtime"]["account"],
            ),
            (
                "effort",
                &before["runtime"]["effort"],
                &p["runtime"]["effort"],
            ),
            (
                "binding",
                &before["runtime"]["binding"],
                &p["runtime"]["binding"],
            ),
        ] {
            if a != b {
                changes.push(json!({"seat_ref":p["seat_ref"],"name":p["name"],"op":"update","field":k,"before":a,"after":b}));
            }
        }
    }
    changes
}

pub(super) fn build(
    call: &Call<'_>,
    env: &Value,
    d: &mut Draft,
    prior: &Value,
    executing: bool,
) -> Result<Preview> {
    let db = call.db;
    let n = d.seats.len();
    if n == 0 || !hire_rows_fit(n) {
        return Ok(Preview::Unavailable("invalid_staffing_size"));
    }
    let leaders = d.seats.iter().filter(|s| s["role"] == "leader").count();
    if leaders > 1 || leaders == 1 && d.data["leader"].is_string() {
        return Ok(Preview::Unavailable("duplicate_project_leader"));
    }
    let input = Input {
        project: Some(field(&d.data, "project")?.to_owned()),
        group: d.data["group"].as_str().map(str::to_owned),
        leader: if leaders == 1 {
            Some("first".into())
        } else {
            d.data["leader"].as_str().map(str::to_owned)
        },
        exclude: entries(&d.data["exclude"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        ..Input::default()
    };
    let mut target = match project(call, &input)? {
        Ok(t) => t,
        Err(Preview::Clarify(_)) => {
            return Ok(Preview::Unavailable("explicit_leader_or_group_required"))
        }
        Err(stop) => return Ok(stop),
    };
    if target["instance"] != d.uid {
        return conflict("stale_project_instance");
    }
    target["manager_version"] = d.data["manager_version"].clone();
    let snapshot = target["snapshot"] == true;
    let installed = installed(env);
    let report = availability::snapshot(
        db,
        &json!({"project":target["project"],"expected_instance":d.uid}),
        Some(&installed),
    )?;
    let rows = entries(&report["people"]);
    let mut people = Vec::new();
    let mut specs: Vec<Value> = vec![];
    for s in &d.seats {
        let id = field(s, "seat_ref")?;
        let spec = &d.data["pins"][id]["spec"];
        if spec.is_object() && !specs.iter().any(|v| v["profile_id"] == spec["profile_id"]) {
            specs.push(spec.clone())
        }
        let mut p = if s["source"] == "transfer" {
            let r = draft::transfer(rows, field(s, "person_ref")?, &d.data)?;
            json!({"create":false,"id":r["id"],"name":r["display_name"],"identity":r["identity"],
                "availability":r["availability"],"observation":r["review"],"appointments":entries(&r["appointments"]).len(),"queued":r["queued"]})
        } else {
            let mut hire = input.clone();
            if s["generated"] != true {
                hire.names.push(field(s, "name")?.into());
            }
            let old = json!({"id":prior["id"],"effect":{"people":[{"create":true,"reference":s["person_ref"],"name":s["name"],"generated":s["generated"]}]}});
            proposed(db, &hire, &old, rows, 1)?.remove(0)
        };
        p["role"] = s["role"].clone();
        p["position"] = s["title"]
            .as_str()
            .map_or_else(|| s["role"].clone(), |v| json!(v));
        p["seat_ref"] = json!(id);
        if p["role"] == "leader" {
            target["leader"] = p["id"].clone();
            target["appoint"] = json!({"name":p["name"],"id":p["id"]});
        }
        people.push(p);
    }
    if !executing {
        if let Some(stop) = discovery::collect(db, d, env, snapshot)? {
            return Ok(stop);
        }
    }
    let review = json!({"id":prior["id"],"effect":{"create_profiles":specs}});
    let mut new = match revalidate_executing_profiles(db, env, &installed, snapshot, &review)? {
        Ok(plan) => plan,
        Err(stop) => return Ok(stop),
    };
    let directory = models::list(db, models::version(db)?)?;
    let mut missing = vec![];
    let mut first = None;
    for (s, p) in d.seats.iter().zip(people.iter_mut()) {
        let id = field(s, "seat_ref")?;
        let r = &s["runtime"];
        let constraint = Input {
            selected_binding: if s["binding"].is_object() {
                Some(s["binding"].clone())
            } else {
                r["profile_id"].as_str().map(|_| binding(r))
            },
            harness: r["harness"].as_str().map(str::to_owned),
            model: r["model"].as_str().map(str::to_owned),
            effort: r["effort"].as_str().map(str::to_owned),
            account: r["account"].as_str().map(str::to_owned),
            choose_model: r["policy"] == "choose",
            candidate_ref: r["candidate_ref"].as_str().map(str::to_owned),
            ..input.clone()
        };
        let profiles = Profiles {
            db,
            env,
            input: &constraint,
            uid: &d.uid,
            directory: directory.clone(),
            installed: installed.clone(),
            browse_hosts: r["policy"] == "choose",
            snapshot,
        };
        let rt = match runtime(call, d, s, p, &profiles, &mut new)? {
            Ok(rt) => rt,
            Err(stop) => {
                let (field, reason, options) = match &stop {
                    Preview::Clarify(q) if q["office_options"].is_array() => {
                        ("runtime", "select_runtime", q["office_options"].clone())
                    }
                    Preview::Clarify(q) => (
                        "model",
                        "select_model",
                        json!(entries(
                            q.get("paged_all_choice_options")
                                .unwrap_or(&q["choice_options"])
                        )
                        .iter()
                        .flat_map(|row| row["effort_options"]
                            .as_array()
                            .map_or_else(|| std::slice::from_ref(row), Vec::as_slice))
                        .collect::<Vec<_>>()),
                    ),
                    Preview::Unavailable(reason) => ("runtime", *reason, json!([])),
                    _ => return Ok(stop),
                };
                missing.push(json!({"seat_ref":id,"name":s["name"],"field":field,"reason":reason,"options":options}));
                if first.is_none() {
                    first = Some(stop)
                }
                continue;
            }
        };
        if p["create"] == true {
            let mut chat = profiles.chat(&rt)?;
            if let Some(plan_id) = prior["id"].as_str() {
                let pid = field(p, "id")?;
                if let Some(issued) = step(db, plan_id, pid)? {
                    let live = profile::selected(db, &address::person(db, pid)?.address)?.0;
                    let pinned = &d.data["pins"][id]["chat"];
                    if live["binding"] != issued["chat"] || live["binding"] != pinned["binding"] {
                        return conflict("issued_profile_changed");
                    }
                    chat = match verify(&profiles, pinned, &new)? {
                        Ok(chat) => chat,
                        Err(stop) => return Ok(stop),
                    };
                }
            }
            p["chat"] = chat;
        }
        p["runtime"] = rt;
        d.data["pins"][id] = pin(p, &json!({"create_profiles":new}));
    }
    d.missing = json!(missing);
    if let Some(mut stop) = first {
        if let Preview::Clarify(q) = &mut stop {
            bind(d, q);
            q["format"] = json!(FORMAT);
            q["seat_ref"] = missing[0]["seat_ref"].clone();
            q["seat_name"] = missing[0]["name"].clone();
            q["staffing_people"] = json!(people
                .iter()
                .filter(|p| p["seat_ref"] == missing[0]["seat_ref"])
                .map(picker_person)
                .collect::<Vec<_>>());
            q["field"] = missing[0]["field"].clone();
            q["remaining"] = json!(missing.len() - 1);
            q["allow_text"] = json!(false);
        }
        return Ok(stop);
    }
    let hires = people.iter().filter(|p| p["create"] == true).count();
    let diff = if executing {
        prior["effect"]["seat_changes"].clone()
    } else {
        json!(changes(d, &people, prior))
    };
    let mut e = json!({"kind":"staffing","mode":"seats","format":FORMAT,"draft_ref":d.id,"draft_revision":d.rev,
        "target":target,"people":people,"exclude":input.exclude,"create":hires,"transfer":n-hires,"seat_changes":diff});
    if d.data["proposal"].is_object() {
        e["proposal"] = d.data["proposal"].clone();
        e["seat_options"] = d.data["options"].clone();
    }
    if n > REVIEW_ROWS {
        e["review_pages"] = json!(review_pages(n));
    }
    if !new.is_empty() {
        e["create_profiles"] = json!(new);
    }
    Ok(Preview::Plan(e))
}
