//! Staffing uses the same versioned profiles, availability report, people
//! catalogue and transactional team writer as the manual workflow.
use super::super::lookup::models_view::{
    build_discovery_plan_for, candidate_ref, check_effort, is_installed, match_tier,
    normalize_reason, platform_sources, source_incomplete, source_still_available, EffortCheck,
};
use super::*;
mod picker;
pub(in crate::store::work::personal) mod seats;
use crate::orchestrator::{environment, HarnessKind};
use crate::store::work::assignment::creation::board as assignment_board;

// Group long, scrollable appointment lists for review. This is only a
// display unit. It never determines how many people the human can approve.
const REVIEW_ROWS: usize = 16;

// A review must carry every proposed identity. Check the smallest possible
// encoded record before expanding an untrusted hire count. Transfers have
// already been bounded by the live candidate list in choose_existing.
pub(super) fn hire_rows_fit(n: usize) -> bool {
    let row = r#"{"id":"","name":"","reference":"","generated":true,"create":true,"role":"","runtime":{},"chat":{}}"#;
    n <= crate::orchestrator::exec::MAX_MCP_FRAME_BYTES / row.len()
}

fn review_pages(n: usize) -> Vec<Value> {
    (0..n)
        .step_by(REVIEW_ROWS)
        .map(|start| json!({"first":start + 1,"last":(start+REVIEW_ROWS).min(n)}))
        .collect()
}

#[derive(Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Input {
    mode: String,
    standalone: bool,
    project: Option<String>,
    count: Option<usize>,
    names: Vec<String>,
    people: Vec<String>,
    exclude: Vec<String>,
    harness: Option<String>,
    profile: Option<String>,
    #[serde(skip)]
    selected_binding: Option<Value>,
    model: Option<String>,
    effort: Option<String>,
    account: Option<String>,
    choose_model: bool,
    candidate_ref: Option<String>,
    choice_list_version: Option<String>,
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
        if n == 0
            || i64::try_from(n).is_err()
            || self.names.len() + self.people.len() > n
            || !matches!(self.mode.as_str(), "hire" | "transfer" | "fill" | "mixed")
            || self.mode == "mixed" && (self.people.is_empty() || self.people.len() >= n)
            || !self.positions.is_empty() && (self.positions.len() != n || self.position.is_some())
            || self.mode == "hire" && !self.people.is_empty()
            || self.mode == "transfer" && !self.names.is_empty()
            || self.standalone && self.project.is_some()
            || self.project.is_none()
                && (self.mode != "hire" || self.leader.is_some() || self.group.is_some())
            || self
                .names
                .iter()
                .chain(&self.people)
                .chain(&self.exclude)
                .chain(self.position.iter())
                .chain(&self.positions)
                .chain(self.leader.iter())
                .chain(self.account.iter())
                .chain(self.candidate_ref.iter())
                .chain(self.choice_list_version.iter())
                .any(|s| !valid_name(s))
            || self.choose_model && self.candidate_ref.is_some()
            || self
                .candidate_ref
                .as_deref()
                .is_some_and(|r| !r.starts_with("cand-"))
            || self.group.as_ref().is_some_and(|s| {
                s.trim().is_empty()
                    || s != s.trim()
                    || s.chars().count() > 256
                    || s.chars().any(people::unsafe_char)
            })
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
    browse_hosts: bool,
    snapshot: bool,
}

pub(super) fn binding(p: &Value) -> Value {
    json!({"profile_id":p["profile_id"],"revision":p["revision"]})
}

fn same(p: &Value, b: &Value) -> bool {
    p["profile_id"] == b["profile_id"] && p["revision"] == b["revision"]
}

impl Profiles<'_> {
    // A saved profile is a shortcut, not the inventory of installed hosts.
    // Check only local constraints here. Model discovery runs after the pick.
    fn hosts(&self) -> Vec<HarnessKind> {
        if !self.browse_hosts {
            return vec![];
        }
        self.installed
            .iter()
            .filter_map(|h| HarnessKind::parse(h).ok())
            .filter(|h| {
                self.input
                    .harness
                    .as_deref()
                    .is_none_or(|want| want == h.as_str())
            })
            .filter(|h| {
                self.input
                    .effort
                    .as_deref()
                    .is_none_or(|level| environment::valid_effort(*h, level))
            })
            .filter(|h| {
                self.input.account.as_deref().is_none_or(|want| {
                    people::fold(want) == "host login"
                        || platform_sources(self.env).iter().any(|s| {
                            s["harness"] == h.as_str()
                                && s["available"] == true
                                && s["alias"]
                                    .as_str()
                                    .is_some_and(|a| people::fold(a) == people::fold(want))
                        })
                })
            })
            .collect()
    }

    fn pick_runtime(
        &self,
        hosts: &[HarnessKind],
        saved: &[&Value],
        prompt: &str,
    ) -> Result<Preview> {
        let mut labels = Vec::new();
        let mut options = Vec::new();
        for h in hosts {
            let name = match h {
                HarnessKind::Codex => "Codex",
                HarnessKind::Dsh => "DSH",
                HarnessKind::Agy => "AGY",
                HarnessKind::Pi => "Pi",
            };
            labels.push(format!("{name} · Browse models · 查看可选模型"));
            options.push(json!({"field":"harness","value":h.as_str(),"choose_model":true}));
        }
        for p in saved {
            labels.push(format!(
                "{} · {} · {} · {} · {}",
                p["profile_id"].as_str().unwrap_or_default(),
                alias(self.env, p).unwrap_or_default(),
                p["harness"].as_str().unwrap_or_default(),
                p["model"].as_str().unwrap_or("default"),
                p["effort"].as_str().unwrap_or(
                    if p["harness"] == "agy" && p["model"].is_string() {
                        "Native model ID · 按完整型号运行"
                    } else {
                        "default effort"
                    }
                ),
            ));
            options.push(choices::staffing_profile(p));
        }
        choices::pick(prompt, labels, options)
    }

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
        if let Some(pin) = x.selected_binding.as_ref() {
            // A selection is an exact seat, including historical revisions.
            // resolve() still rechecks availability and disabled heads.
            bindings = vec![pin];
        } else if x.profile.is_none() {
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
        let mut candidates: Vec<(u8, Value)> = Vec::new();
        for b in bindings {
            let Some(seat) = self.resolve(b)? else {
                continue;
            };
            if x.harness.as_ref().is_some_and(|s| seat.harness != *s)
                || x.effort
                    .as_ref()
                    .is_some_and(|s| seat.effort.as_ref() != Some(s))
                || x.account.as_deref().is_some_and(|want| {
                    alias(self.env, &json!(seat))
                        .is_none_or(|a| people::fold(a) != people::fold(want))
                })
                || evidence.error(&seat, self.snapshot).is_some()
            {
                continue;
            }
            let tier = if let Some(want_model) = x.model.as_deref() {
                let Some(sel) = seat.model.as_deref() else {
                    continue;
                };
                if let Some(ref eff) = x.effort {
                    if models::effort(&seat.harness, Some(sel), &json!(eff)).is_err() {
                        continue;
                    }
                }
                let prov = sel.split_once('/').map(|(p, _)| p);
                let bare = sel.split_once('/').map(|(_, id)| id);
                let Some(t) = match_tier(want_model, prov, bare, None, sel) else {
                    continue;
                };
                t
            } else {
                0
            };
            candidates.push((tier, json!(seat)));
        }
        if candidates.is_empty() {
            let hosts = self.hosts();
            if hosts.len() > 1 {
                return Ok(Err(self.pick_runtime(
                    &hosts,
                    &[],
                    "Choose a harness to browse models · 请选择宿主，再选模型",
                )?));
            }
            return Ok(Err(Preview::Unavailable("no_compatible_profile")));
        }
        let best_tier = candidates.iter().map(|(t, _)| *t).min().unwrap_or(0);
        if best_tier == 4 {
            let distinct_models: BTreeSet<&str> = candidates
                .iter()
                .filter(|(t, _)| *t == 4)
                .filter_map(|(_, v)| v["model"].as_str())
                .collect();
            if distinct_models.len() > 1 {
                let choices = candidates
                    .iter()
                    .filter(|(t, _)| *t == 4)
                    .map(|(_, v)| {
                        format!(
                            "{} · {} · {} · {}",
                            v["profile_id"].as_str().unwrap_or_default(),
                            alias(self.env, v).unwrap_or_default(),
                            v["harness"].as_str().unwrap_or_default(),
                            v["model"].as_str().unwrap_or("default")
                        )
                    })
                    .collect();
                return Ok(Err(choices::pick(
                    "Multiple profiles matched; please choose the exact profile · 匹配到多个模型实例，请明确选择",
                    choices,
                candidates.iter().filter(|(t,_)| *t==4).map(|(_,p)|choices::staffing_profile(p)).collect(),
                )?));
            }
        }
        let mut candidates: Vec<Value> = candidates
            .into_iter()
            .filter(|(t, _)| *t == best_tier)
            .map(|(_, v)| v)
            .collect();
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
        let source_conflict = options.iter().any(|other| {
            other["source_ref"] != p["source_ref"] || other["harness"] != p["harness"]
        });
        let effort_conflict =
            x.effort.is_none() && options.iter().any(|other| other["effort"] != p["effort"]);
        let hosts = self.hosts();
        let offer_hosts =
            !hosts.is_empty() && rank == 4 && (x.harness.is_none() || options.len() > 1);
        if source_conflict || effort_conflict || offer_hosts {
            let prompt = if !hosts.is_empty() {
                "Choose a harness or a saved profile · 选宿主后再选模型，或直接复用已有实例"
            } else if source_conflict {
                "Which account and model profile? · 请选用哪个账号和模型实例"
            } else {
                "Which effort profile? · 请选用哪个档位的模型实例"
            };
            return Ok(Err(self.pick_runtime(&hosts, &options, prompt)?));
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
    let trimmed = value.trim();
    row["identity"].as_str() == Some(trimmed)
        || row["id"] == trimmed.trim_start_matches('#')
        || row["display_name"]
            .as_str()
            .is_some_and(|s| people::fold(s) == people::fold(trimmed))
}

fn choose_existing(
    turn: &Value,
    prior: &Value,
    input: &Input,
    rows: &[Value],
    count: usize,
) -> PlanCheck<(Vec<Value>, Vec<Value>)> {
    // Finishing a turn discards its transient reference history. At execution
    // the approved effect owns these historical disclosures, even if a
    // clarification ran on a different turn. Resolve each person from the
    // live roster below and compare the entire new effect before applying.
    let executing = prior["state"] == "executing" && prior["reviewed_operation"] == true;
    let recent_refs = if executing {
        entries(&prior["effect"]["reference_diffs"])
    } else {
        entries(&turn["recent_references"]["people"])
    };
    let saved_digests = turn["reference_name_digests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut picked = vec![];
    let mut ref_diffs = vec![];
    for name in &input.people {
        let trimmed = name.trim();
        let matches: Vec<&Value> = {
            let direct: Vec<&Value> = rows.iter().filter(|r| matches_person(r, trimmed)).collect();
            if !direct.is_empty() {
                if direct.len() == 1
                    && trimmed != direct[0]["id"].as_str().unwrap_or_default()
                    && trimmed.trim_start_matches('#')
                        != direct[0]["id"].as_str().unwrap_or_default()
                    && Some(trimmed) != direct[0]["identity"].as_str()
                {
                    let want_digest = sha256_hex(&people::fold(trimmed));
                    let rehired_collision = saved_digests.iter().any(|d| {
                        d["name_digest"].as_str() == Some(want_digest.as_str())
                            && d["identity"] != direct[0]["identity"]
                            && recent_refs.iter().any(|r| {
                                r["identity"] == d["identity"] && r["identity_replaced"] == true
                            })
                    });
                    if rehired_collision {
                        return Ok(Err(Preview::Unavailable(
                            "person_left_project_homonym_rehired",
                        )));
                    }
                }
                direct
            } else {
                let want_digest = sha256_hex(&people::fold(trimmed));
                let renamed_idents: Vec<&str> = saved_digests
                    .iter()
                    .filter(|d| d["name_digest"].as_str() == Some(want_digest.as_str()))
                    .filter_map(|d| d["identity"].as_str())
                    .collect();
                rows.iter()
                    .filter(|r| {
                        r["identity"]
                            .as_str()
                            .is_some_and(|id| renamed_idents.contains(&id))
                    })
                    .collect()
            }
        };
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
            return Ok(Err(choices::pick(
                "Which person? · 请选择同名人员",
                choices,
                matches
                    .iter()
                    .map(|p| choices::person(trimmed, p))
                    .collect(),
            )?));
        }
        let Some(p) = matches.first().copied() else {
            return Ok(Err(Preview::Unavailable("person_not_found")));
        };
        if p["reason"] == "already_on_team" {
            return Ok(Err(Preview::Unavailable("candidate_already_on_team")));
        }
        if p["active"].as_i64().unwrap_or(0) != 0 {
            return Ok(Err(Preview::Unavailable("candidate_now_busy")));
        }
        if p["eligible"] != true
            || input.exclude.iter().any(|e| matches_person(p, e))
            || picked.iter().any(|a: &Value| a["id"] == p["id"])
        {
            return Ok(Err(Preview::Unavailable("selected_person_unavailable")));
        }
        if let Some(ref_entry) = recent_refs
            .iter()
            .find(|r| r["identity"] == p["identity"] || (!executing && r["id"] == p["id"]))
        {
            if ref_entry["renamed"] == true || ref_entry["appointment_changed"] == true {
                ref_diffs.push(json!({
                    "id": p["id"],
                    "identity": p["identity"],
                    "current_name": p["display_name"],
                    "renamed": ref_entry["renamed"] == true,
                    "appointment_changed": ref_entry["appointment_changed"] == true,
                }));
            }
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
            let transfer: Vec<_> = picked.iter().map(|p| &p["identity"]).collect();
            return Ok(Err(choices::pick(
                "Not enough available colleagues · 可调入的人员不足，如何处理？",
                vec![
                    "Wait · 暂不办理".into(),
                    "Propose also hiring to fill the gap · 缺额另拟新招".into(),
                ],
                vec![
                    json!({"stop":true}),
                    json!({"field":"mode","value":if transfer.is_empty() {"hire"}else{"mixed"},"people":transfer}),
                ],
            )?));
        }
    }
    Ok(Ok((picked, ref_diffs)))
}

fn group(
    db: &Connection,
    project: &Value,
    raw_name: &str,
) -> Result<std::result::Result<Value, Preview>> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return invalid("invalid_group_name");
    }
    let state = groups::query(
        db,
        &json!({"action":"groups.list","project":project["project"],"instance":project["instance"]}),
    )?;
    let all = entries(&state["groups"]);
    let looks_gid = |s: &str| {
        s.strip_prefix("G-")
            .is_some_and(|hex| hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    if let Some(found) = all.iter().find(|g| g["group_id"].as_str() == Some(trimmed)) {
        if found["archived"] == true {
            return Ok(Err(Preview::Unavailable("inactive_group")));
        }
        return Ok(Ok(json!({
            "name": found["name"],
            "id": found["group_id"],
            "version": state["version"],
        })));
    }
    if looks_gid(trimmed) {
        return Ok(Err(Preview::Unavailable("group_not_found")));
    }
    if trimmed.chars().count() > 64 {
        return invalid("invalid_staffing_constraints");
    }
    let rows: Vec<_> = all
        .iter()
        .filter(|v| {
            v["archived"] == false
                && v["name"]
                    .as_str()
                    .is_some_and(|s| people::fold(s) == people::fold(trimmed))
        })
        .collect();
    if rows.len() > 1 {
        let choices = rows
            .iter()
            .map(|g| {
                format!(
                    "{} · {} ({} members, {} orders · {} 人 / {} 单)",
                    g["group_id"].as_str().unwrap_or_default(),
                    g["name"].as_str().unwrap_or_default(),
                    g["members"].as_u64().unwrap_or(0),
                    g["orders"].as_u64().unwrap_or(0),
                    g["members"].as_u64().unwrap_or(0),
                    g["orders"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        return Ok(Err(choices::pick(
            "Which group? · 存在同名小组，请选择要加入的小组",
            choices,
            rows.iter().map(|g| choices::group(trimmed, g)).collect(),
        )?));
    }
    Ok(Ok(json!({
        "name": rows.first().and_then(|g| g["name"].as_str()).unwrap_or(trimmed),
        "id": rows.first().map(|g| &g["group_id"]),
        "version": state["version"],
    })))
}

fn project(call: &Call<'_>, input: &Input) -> Result<std::result::Result<Value, Preview>> {
    let db = call.db;
    let mut targets = if call.args["project"]
        .as_str()
        .unwrap_or("")
        .trim()
        .is_empty()
        && input.project.is_some()
    {
        let cont_proj = input.project.as_deref().unwrap_or_default();
        match db
            .query_row(
                "SELECT uid FROM project_instances WHERE project=?1",
                [cont_proj],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            Some(uid) if assignment_board::linked(db, &uid)? => {
                return Ok(Err(Preview::Unavailable("project_reference_required")))
            }
            Some(uid) => vec![json!({"project": cont_proj, "instance": uid})],
            None => Vec::new(),
        }
    } else {
        call.targets()?
    };
    if lookup::needs_project_clarification(&targets) {
        if call.turn["dispatch_protocol"] == 2 {
            return Ok(Err(choices::project(&targets)?));
        }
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
    assignment_board::require_enabled(db, field(&target, "instance")?, b.enabled)?;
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
    target["active_dispatch"] = b.dispatch.summary(&b).unwrap_or_default();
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
        let mut options = vec![json!({"field":"leader","value":"first"})];
        for id in b.seats.keys() {
            let contact = address::person(db, id)?;
            options.push(json!({"field":"leader","value":id,"identity":contact.address.identity}));
            choices.push(format!("{} #{id} · 由现有成员负责", contact.name))
        }
        choices.push("Separate plan · 先不办理，另选负责人".into());
        let question = "Leader required · 项目尚无负责人，请选择职责安排";
        if call.turn["dispatch_protocol"] == 2 {
            options.push(json!({"stop":true}));
            return Ok(Err(choices::pick(question, choices, options)?));
        }
        return Ok(Err(clarify(question, choices)?));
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
            return Ok(Err(choices::pick(
                "Who will lead? · 请选择负责人",
                matches
                    .iter()
                    .map(|c| format!("{} #{}", c.name, c.address.id))
                    .collect(),
                matches.iter().map(|c|json!({"field":"leader","value":c.address.id,"identity":c.address.identity})).collect(),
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
        target["group"] = match group(db, &target, name)? {
            Ok(g) => g,
            Err(stop) => return Ok(Err(stop)),
        };
    }
    Ok(Ok(target))
}

fn picker_person(p: &Value) -> Value {
    json!({"name":p["name"],"role":p["role"],"position":p["position"],"create":p["create"],
        "reference":p["reference"],"generated":p["generated"],"identity":p["identity"]})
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

#[derive(Clone)]
struct DiscoveredOption {
    candidate_ref: String,
    harness: String,
    account: String,
    source_ref: Value,
    provider: Option<String>,
    id: Option<String>,
    display_name: Option<String>,
    selection: String,
    current: bool,
    cap: Value,
}

struct DiscoveryScan {
    options: Vec<DiscoveredOption>,
    raw_options: Vec<DiscoveredOption>,
    any_incomplete: bool,
    first_reason: Option<&'static str>,
    effort_rejected: usize,
}

impl DiscoveryScan {
    fn ask(&self, call: &Call<'_>, input: &Input) -> Result<Preview> {
        if self.options.is_empty() {
            return Ok(Preview::Unavailable(if self.effort_rejected > 0 {
                "effort_unsupported"
            } else {
                self.first_reason.unwrap_or("no_compatible_profile")
            }));
        }
        clarify_model_choices(
            call,
            &self.options,
            input.model.as_deref(),
            input.effort.as_deref(),
            false,
        )
    }
}

fn scan_discovery(session: &str, env: &Value, input: &Input) -> Result<DiscoveryScan> {
    let mut options = Vec::new();
    let mut raw_options = Vec::new();
    let mut any_incomplete = false;
    let mut first_reason: Option<&'static str> = None;
    let mut effort_rejected = 0usize;
    let mut note_reason = |r: &'static str| {
        if first_reason.is_none() {
            first_reason = Some(r);
        }
    };
    let discovery_data = env.get("discovery").filter(|v| !v.is_null());
    let (entries_slice, omitted_targets) = match discovery_data {
        Some(Value::Array(arr)) => (arr.as_slice(), 0u64),
        Some(Value::Object(obj)) => (
            obj.get("entries")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default(),
            obj.get("omitted_targets")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ),
        _ => (&[][..], 0u64),
    };
    if omitted_targets > 0 {
        any_incomplete = true;
        note_reason("discovery_truncated");
    }
    for entry in entries_slice {
        if let Some(err) = entry["error"].as_str() {
            if err == "stale_project_instance" {
                return conflict("stale_project_instance");
            }
            let r = normalize_reason(Some(err)).unwrap_or("discovery_failed");
            if r != "scene_unsupported" {
                any_incomplete = true;
            }
            note_reason(r);
            continue;
        }
        let h = entry["harness"].as_str().unwrap_or_default();
        let account = entry["alias"].as_str().unwrap_or("host login");
        let source_ref = &entry["source_ref"];
        if input.harness.as_deref().is_some_and(|want| want != h) {
            continue;
        }
        if input
            .account
            .as_deref()
            .is_some_and(|want| people::fold(account) != people::fold(want))
        {
            continue;
        }
        if !is_installed(env, h) {
            any_incomplete = true;
            note_reason("host_not_installed");
            continue;
        }
        if !source_still_available(env, h, source_ref) {
            any_incomplete = true;
            note_reason("model_source_unavailable");
            continue;
        }
        let resp = &entry["response"];
        let scope = resp["scope"].as_str().unwrap_or("unavailable");
        let truncated = resp["truncated"] == true;
        let reason = normalize_reason(resp["reason"].as_str());
        if let Some(r) = reason {
            note_reason(r);
        }
        if source_incomplete(scope, truncated, reason) && reason != Some("scene_unsupported") {
            any_incomplete = true;
        }
        for m in resp["models"].as_array().into_iter().flatten() {
            let selection = m["selection"].as_str().unwrap_or_default();
            if selection.is_empty() {
                continue;
            }
            let cref = candidate_ref(session, h, source_ref, selection, input.effort.as_deref());
            let raw_opt = DiscoveredOption {
                candidate_ref: cref,
                harness: h.to_owned(),
                account: account.to_owned(),
                source_ref: source_ref.clone(),
                provider: m["provider"].as_str().map(str::to_owned),
                id: m["id"].as_str().map(str::to_owned),
                display_name: m["display_name"].as_str().map(str::to_owned),
                selection: selection.to_owned(),
                current: m["current"] == true,
                cap: m["effort"].clone(),
            };
            raw_options.push(raw_opt.clone());
            let effort_cap = m["effort"].clone();
            if let Some(ref eff) = input.effort {
                if models::effort(h, Some(selection), &json!(eff)).is_err() {
                    effort_rejected += 1;
                    continue;
                }
            }
            if check_effort(h, input.effort.as_deref(), &effort_cap) == EffortCheck::Unsupported {
                effort_rejected += 1;
                continue;
            }
            options.push(raw_opt);
        }
    }
    Ok(DiscoveryScan {
        options,
        raw_options,
        any_incomplete,
        first_reason,
        effort_rejected,
    })
}

fn clarify_model_choices(
    call: &Call<'_>,
    options: &[DiscoveredOption],
    mentioned_model: Option<&str>,
    requested_effort: Option<&str>,
    refreshed: bool,
) -> Result<Preview> {
    if options.is_empty() {
        return Ok(Preview::Unavailable("no_compatible_profile"));
    }
    let mut ranked: Vec<(bool, bool, usize, &DiscoveredOption)> = options
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let mentioned = mentioned_model.is_some_and(|q| {
                match_tier(
                    q,
                    o.provider.as_deref(),
                    o.id.as_deref(),
                    o.display_name.as_deref(),
                    &o.selection,
                )
                .is_some()
            });
            (!mentioned, !o.current, i, o)
        })
        .collect();
    ranked.sort_by_key(|(not_mentioned, not_current, i, _)| (*not_mentioned, *not_current, *i));
    let mut choices = Vec::new();
    let mut all_choice_options = Vec::new();
    let mut seen_labels = BTreeSet::new();
    for (not_mentioned, _, _, o) in ranked {
        let mentioned = !not_mentioned;
        let (mut label, mut row) = picker::row(call, options, o, requested_effort, mentioned);
        if !seen_labels.insert(
            json!([
                o.harness,
                o.provider,
                o.account,
                o.source_ref,
                row["selection"]
            ])
            .to_string(),
        ) {
            continue;
        }
        if mentioned {
            label.push_str("（上次提及）");
        }
        row["ordinal"] = json!(choices.len() + 1);
        all_choice_options.push(row);
        choices.push(label);
    }
    if choices.is_empty() {
        return Ok(Preview::Unavailable("no_compatible_profile"));
    }
    let question = if refreshed {
        "Model list changed; please choose from the refreshed options · 原选项列表已变化，请从最新可选模型中选择"
    } else {
        "Choose a model before reviewing the full staffing plan · 请选择模型（确定后再核对完整招聘方案）"
    };
    let mut q = super::super::build_paged_question(question, choices, None, 0, true)?;
    q["allow_text"] = json!(true);
    super::super::attach_paged_choice_options(
        &mut q,
        all_choice_options,
        0,
        call.session(),
        call.key(),
    )?;
    Ok(Preview::Clarify(q))
}

fn find_matching_saved_profile(
    directory: &Value,
    env: &Value,
    opt: &DiscoveredOption,
    effort: Option<&str>,
) -> Option<Value> {
    entries(&directory["profiles"]).iter().find_map(|p| {
        if p["disabled"] == true {
            return None;
        }
        if p["harness"].as_str() == Some(opt.harness.as_str())
            && p["model"].as_str() == Some(opt.selection.as_str())
            && p["source_ref"] == opt.source_ref
            && p["effort"].as_str() == effort
            && alias(env, p).is_some()
        {
            Some(json!({
                "binding": binding(p),
                "harness": p["harness"],
                "model": p["model"],
                "effort": p["effort"],
                "account": alias(env, p),
                "origin": "explicit",
                "source": p["source_ref"],
            }))
        } else {
            None
        }
    })
}

fn plan_new_profile(
    call: &Call<'_>,
    db: &Connection,
    installed: &[&str],
    snapshot: bool,
    opt: &DiscoveredOption,
    effort: Option<&str>,
    create_profiles: &mut Vec<Value>,
) -> Result<std::result::Result<Value, Preview>> {
    // Reuse a profile already planned earlier in this same preview batch.
    if let Some(existing) = create_profiles.iter().find(|p| {
        p["harness"].as_str() == Some(opt.harness.as_str())
            && p["model"].as_str() == Some(opt.selection.as_str())
            && p["spec"]["source_ref"] == opt.source_ref
            && p["effort"].as_str() == effort
    }) {
        let slug = existing["profile_id"].as_str().unwrap_or_default();
        return Ok(Ok(json!({
            "binding": {"profile_id": slug, "revision": 1},
            "harness": existing["harness"],
            "model": existing["model"],
            "effort": existing["effort"],
            "account": existing["account"],
            "origin": "new_profile",
            "source": existing["spec"]["source_ref"],
        })));
    }
    let catalog_ver = models::version(db)?;
    let key = sha256_hex(
        &json!([
            call.key(),
            opt.harness,
            opt.selection,
            opt.source_ref,
            effort
        ])
        .to_string(),
    );
    let slug = format!("chat-{}", &key[..16]);
    let raw_name = format!("{} · {}", opt.harness, opt.selection);
    let profile_name: String = raw_name
        .chars()
        .filter(|c| !people::unsafe_char(*c))
        .take(64)
        .collect();
    let mut spec = json!({
        "action": "create",
        "version": catalog_ver + create_profiles.len() as i64,
        "profile_id": slug,
        "name": profile_name,
        "request_id": format!("{slug}-save"),
        "harness": opt.harness,
        "model": opt.selection,
    });
    if !opt.source_ref.is_null() {
        spec["source_ref"] = opt.source_ref.clone();
    }
    if let Some(eff) = effort {
        spec["effort"] = json!(eff);
    }
    // Validate creation AND seat compatibility strictly inside a rolled-back savepoint.
    let mut candidate_list = create_profiles.clone();
    let entry = json!({
        "profile_id": slug,
        "name": profile_name,
        "harness": opt.harness,
        "model": opt.selection,
        "effort": effort,
        "account": opt.account,
        "spec": spec,
    });
    candidate_list.push(entry.clone());
    let valid: Result<Option<&'static str>> = dry_run(db, || {
        for item in &candidate_list {
            models::write_model(db, &item["spec"])?;
        }
        let seat = models::Binding::from_request(&json!({"profile_id": slug, "revision": 1}))?
            .resolve(db)?;
        let mut evidence = availability::Evidence::load(db, Some(installed))?;
        if let Some(err) = evidence.error(&seat, snapshot) {
            return Ok(Some(if err == "agy_snapshot_requires_gemini" {
                "scene_unsupported"
            } else {
                "model_incompatible"
            }));
        }
        Ok(None)
    });
    match valid? {
        Some(reason) => Ok(Err(Preview::Unavailable(reason))),
        None => {
            create_profiles.push(entry);
            Ok(Ok(json!({
                "binding": {"profile_id": slug, "revision": 1},
                "harness": opt.harness,
                "model": opt.selection,
                "effort": effort,
                "account": opt.account,
                "origin": "new_profile",
                "source": opt.source_ref,
            })))
        }
    }
}

fn revalidate_executing_profiles(
    db: &Connection,
    env: &Value,
    installed: &[&str],
    snapshot: bool,
    prior: &Value,
) -> Result<std::result::Result<Vec<Value>, Preview>> {
    let prior_id = prior["id"].as_str();
    let planned = entries(&prior["effect"]["create_profiles"]);
    let mut verified = Vec::new();
    let mut pending_specs = Vec::new();
    let current_ver = models::version(db)?;
    for entry in planned {
        let profile_id = field(entry, "profile_id")?;
        let harness = field(entry, "harness")?;
        let spec = &entry["spec"];
        if !is_installed(env, harness) {
            return Ok(Err(Preview::Unavailable("host_not_installed")));
        }
        if !source_still_available(env, harness, &spec["source_ref"]) {
            return Ok(Err(Preview::Unavailable("model_source_unavailable")));
        }
        let step_key = format!("profile:{profile_id}");
        if prior_id
            .map(|id| step(db, id, &step_key))
            .transpose()?
            .flatten()
            .is_some()
        {
            // Already committed in an earlier execution pass: verify the saved
            // revision 1 still exists and matches the reviewed specification.
            let seat =
                models::Binding::from_request(&json!({"profile_id": profile_id, "revision": 1}))?
                    .resolve(db)?;
            let mut evidence = availability::Evidence::load(db, Some(installed))?;
            if seat.harness != harness
                || seat.model.as_deref() != entry["model"].as_str()
                || seat.effort.as_deref() != entry["effort"].as_str()
                || json!(seat.source_ref) != spec["source_ref"]
                || evidence.error(&seat, snapshot).is_some()
            {
                return conflict("created_profile_changed");
            }
            verified.push(entry.clone());
        } else {
            let mut updated = entry.clone();
            updated["spec"]["version"] = json!(current_ver + pending_specs.len() as i64);
            pending_specs.push(updated["spec"].clone());
            verified.push(updated);
        }
    }
    if !pending_specs.is_empty() {
        let check: Result<Option<&'static str>> = dry_run(db, || {
            for spec in &pending_specs {
                models::write_model(db, spec)?;
                let pid = field(spec, "profile_id")?;
                let seat =
                    models::Binding::from_request(&json!({"profile_id": pid, "revision": 1}))?
                        .resolve(db)?;
                let mut evidence = availability::Evidence::load(db, Some(installed))?;
                if evidence.error(&seat, snapshot).is_some() {
                    return Ok(Some("model_incompatible"));
                }
            }
            Ok(None)
        });
        if let Some(reason) = check? {
            return Ok(Err(Preview::Unavailable(reason)));
        }
    }
    Ok(Ok(verified))
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let db = call.db;
    if prior["format"] == seats::FORMAT {
        return seats::execute(call, env, prior);
    }
    let mut input: Input = serde_json::from_value(call.args.clone())
        .map_err(|_| Error::Request("invalid_staffing_fields".into()))?;
    if let Some(id) = input.profile.as_deref() {
        input.selected_binding = choices::staffing_pin(db, call.turn, prior, id)?;
    }
    if !input.standalone
        && input.project.is_none()
        && (call.turn["continuation"]["tool"] == "chat_import"
            || (call.turn["continuation"]["tool"] == "chat_project"
                && call.turn["continuation"]["result"]["action"] == "create"))
        && call.turn["continuation"]["state"] == "done"
    {
        if let Some(imp_proj) = call.turn["continuation"]["result"]["project"].as_str() {
            input.project = Some(imp_proj.to_owned());
        }
    }
    if call.turn["dispatch_protocol"] == 2
        && call.tool == "chat_staffing"
        && !input.standalone
        && input.project.is_none()
        && prior.is_null()
    {
        let mut stmt = db.prepare("SELECT i.project,i.uid FROM project_instances i JOIN projects p ON p.name=i.project WHERE p.status='active' ORDER BY i.project")?;
        let targets = stmt
            .query_map([], |r| {
                Ok(json!({"project":r.get::<_,String>(0)?,"instance":r.get::<_,String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if targets.len() > 1
            || (!targets.is_empty()
                && (input.mode != "hire" || input.leader.is_some() || input.group.is_some()))
        {
            return choices::project(&targets);
        }
    }
    if input.choice_list_version.is_some() && input.candidate_ref.is_none() && !input.choose_model {
        return invalid("candidate_ref_required_for_choice_list_version");
    }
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
        browse_hosts: call.tool == "chat_staffing"
            && call.turn["dispatch_protocol"] == 2
            && prior["state"] != "executing"
            && input.profile.is_none()
            && input.model.is_none(),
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
    let (existing, transfer_ref_diffs) =
        match choose_existing(call.turn, prior, &input, &candidates, n)? {
            Ok(v) => v,
            Err(choice) => return Ok(choice),
        };
    if !hire_rows_fit(n - existing.len()) {
        return Ok(Preview::Unavailable("staffing_review_too_large"));
    }
    let mut people = existing
        .iter()
        .map(|r| {
            json!({"create":false,"id":r["id"],"name":r["display_name"],"identity":r["identity"],
        "availability":r["availability"],"observation":r["review"],"appointments":entries(&r["appointments"]).len(),"queued":r["queued"]})
        })
        .collect::<Vec<_>>();
    // Reuse only the identities proposed on this operation's answered card.
    // proposed() rechecks availability and collisions on each pass.
    let pinned = &call.turn["staffing_people"];
    let previous;
    let hires = if pinned.is_array() && prior.is_null() {
        previous = json!({"effect":{"people":pinned}});
        &previous
    } else {
        prior
    };
    people.extend(proposed(db, &input, hires, &available, n - existing.len())?);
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
        person["role"] = json!(if target.is_null() { "person" } else { role });
        // Position is display text. Only the reviewed seat and a separate
        // director appointment can establish the respective authorities.
        person["position"] = json!(input
            .positions
            .get(index)
            .or(input.position.as_ref())
            .map_or(role, String::as_str));
    }
    let roster: Vec<_> = people.iter().map(picker_person).collect();
    if pinned.as_array().is_some_and(|rows| rows != &roster) {
        return Ok(Preview::Unavailable("staffing_roster_changed"));
    }
    let picker = |mut preview: Preview| {
        if let Preview::Clarify(q) = &mut preview {
            q["staffing_people"] = json!(roster);
        }
        preview
    };

    let scene = if target["snapshot"] == true {
        "snapshot"
    } else {
        "work"
    };
    let proj_name = target["project"].as_str();
    let proj_uid = target["instance"].as_str();

    // Executing re-entry for a plan that creates profiles, or selected a saved
    // profile via candidate_ref: re-verify without external discovery.
    let executing_with_new_profiles =
        prior["state"] == "executing" && !entries(&prior["effect"]["create_profiles"]).is_empty();
    let executing_with_candidate_saved = prior["state"] == "executing"
        && entries(&prior["effect"]["create_profiles"]).is_empty()
        && input.candidate_ref.is_some();
    let mut create_profiles: Vec<Value> = if executing_with_new_profiles {
        match revalidate_executing_profiles(db, env, &profiles.installed, profiles.snapshot, prior)?
        {
            Ok(list) => list,
            Err(stop) => return Ok(stop),
        }
    } else {
        Vec::new()
    };

    // Handle explicit user model selection (`choose_model=true` or `candidate_ref=...`) once for the batch.
    let mut discovered_runtime: Option<Value> = None;
    if !executing_with_new_profiles
        && !executing_with_candidate_saved
        && (input.choose_model || input.candidate_ref.is_some())
    {
        let identity = field(&call.turn["to"], "identity")?;
        let stale_list = if let Some(want_lv) = input.choice_list_version.as_deref() {
            if let Some(want_ref) = input.candidate_ref.as_deref() {
                !matters::choice_list_contains_candidate(
                    db,
                    call.session(),
                    identity,
                    "chat_staffing",
                    proj_uid,
                    want_lv,
                    want_ref,
                    input.effort.as_deref(),
                )?
            } else {
                matters::is_list_version_stale(
                    db,
                    call.session(),
                    identity,
                    "chat_staffing",
                    proj_uid,
                    want_lv,
                )?
            }
        } else {
            false
        };
        if env.get("discovery").is_none() {
            let plan = build_discovery_plan_for(
                env,
                input.harness.as_deref(),
                input.account.as_deref(),
                if people.iter().any(|p| p["id"] == target["leader"]) {
                    "leader"
                } else {
                    "member"
                },
                scene,
                proj_name,
                proj_uid,
                stale_list,
            );
            return Ok(Preview::Discover(plan));
        }
        let scan = scan_discovery(call.session(), env, &input)?;
        if input.choose_model {
            return scan.ask(call, &input).map(picker);
        }
        if stale_list {
            if scan.options.is_empty() {
                return Ok(Preview::Unavailable("stale_model_choice"));
            }
            return clarify_model_choices(
                call,
                &scan.options,
                input.model.as_deref(),
                input.effort.as_deref(),
                true,
            )
            .map(picker);
        }
        let want_ref = input.candidate_ref.as_deref().unwrap_or_default();
        let selected = &call
            .turn
            .get("staffing_answer")
            .unwrap_or(&call.turn["continuation"])["selected_option"];
        let chosen = scan.options.iter().find(|o| {
            o.candidate_ref == want_ref
                && (selected["candidate_ref"] != want_ref || picker::matches_login(o, selected))
        });
        let Some(opt) = chosen else {
            if !scan.options.is_empty() {
                return clarify_model_choices(
                    call,
                    &scan.options,
                    input.model.as_deref(),
                    input.effort.as_deref(),
                    true,
                )
                .map(picker);
            }
            return Ok(Preview::Unavailable(
                scan.first_reason.unwrap_or("stale_model_choice"),
            ));
        };
        let rt = if let Some(saved) =
            find_matching_saved_profile(&profiles.directory, env, opt, input.effort.as_deref())
        {
            saved
        } else {
            match plan_new_profile(
                call,
                db,
                &profiles.installed,
                profiles.snapshot,
                opt,
                input.effort.as_deref(),
                &mut create_profiles,
            )? {
                Ok(v) => v,
                Err(stop) => return Ok(stop),
            }
        };
        discovered_runtime = Some(rt);
    }

    for person in &mut people {
        let role = if target["leader"] == person["id"] {
            "leader"
        } else {
            "member"
        };
        let runtime = if executing_with_new_profiles || executing_with_candidate_saved {
            let old = entries(&prior["effect"]["people"])
                .iter()
                .find(|old| old["id"] == person["id"])
                .ok_or_else(|| Error::Conflict("plan_conditions_changed".into()))?;
            match seats::verify(&profiles, &old["runtime"], &create_profiles)? {
                Ok(rt) => rt,
                Err(stop) => return Ok(stop),
            }
        } else if let Some(rt) = &discovered_runtime {
            rt.clone()
        } else {
            match profiles.find(role, person)? {
                Ok(config) => config,
                Err(Preview::Unavailable("no_compatible_profile"))
                    if input.profile.is_none()
                        && (input.model.is_some() || profiles.browse_hosts) =>
                {
                    if env.get("discovery").is_none() {
                        let plan = build_discovery_plan_for(
                            env,
                            input.harness.as_deref(),
                            input.account.as_deref(),
                            role,
                            scene,
                            proj_name,
                            proj_uid,
                            false,
                        );
                        return Ok(Preview::Discover(plan));
                    }
                    let scan = scan_discovery(call.session(), env, &input)?;
                    let Some(q) = input.model.as_deref() else {
                        return scan.ask(call, &input).map(picker);
                    };
                    if scan.any_incomplete {
                        return Ok(Preview::Unavailable(
                            scan.first_reason.unwrap_or("discovery_failed"),
                        ));
                    }
                    let raw_tier4_sels: BTreeSet<&str> = scan
                        .raw_options
                        .iter()
                        .filter_map(|o| {
                            match_tier(
                                q,
                                o.provider.as_deref(),
                                o.id.as_deref(),
                                o.display_name.as_deref(),
                                &o.selection,
                            )
                            .and_then(|t| (t == 4).then_some(o.selection.as_str()))
                        })
                        .collect();
                    let mut matched: Vec<(u8, &DiscoveredOption)> = scan
                        .options
                        .iter()
                        .filter_map(|o| {
                            match_tier(
                                q,
                                o.provider.as_deref(),
                                o.id.as_deref(),
                                o.display_name.as_deref(),
                                &o.selection,
                            )
                            .map(|t| (t, o))
                        })
                        .collect();
                    let tier4_sels: BTreeSet<&str> = matched
                        .iter()
                        .filter(|(t, _)| *t == 4)
                        .map(|(_, o)| o.selection.as_str())
                        .collect();
                    let best_t = matched.iter().map(|(t, _)| *t).min();
                    matched.retain(|(t, _)| Some(*t) == best_t);
                    if matched.is_empty() {
                        if scan.effort_rejected > 0 {
                            return Ok(Preview::Unavailable("effort_unsupported"));
                        }
                        if scan.first_reason == Some("scene_unsupported") {
                            return Ok(Preview::Unavailable("scene_unsupported"));
                        }
                        return Ok(Preview::Unavailable("no_compatible_profile"));
                    }
                    let distinct_matched: BTreeSet<&str> =
                        matched.iter().map(|(_, o)| o.selection.as_str()).collect();
                    if matched.len() > 1
                        || distinct_matched.len() > 1
                        || (best_t == Some(4) && (tier4_sels.len() > 1 || raw_tier4_sels.len() > 1))
                    {
                        let opts: Vec<DiscoveredOption> =
                            matched.into_iter().map(|(_, o)| o.clone()).collect();
                        return clarify_model_choices(
                            call,
                            &opts,
                            Some(q),
                            input.effort.as_deref(),
                            false,
                        )
                        .map(picker);
                    }
                    let opt = matched[0].1;
                    let rt = match plan_new_profile(
                        call,
                        db,
                        &profiles.installed,
                        profiles.snapshot,
                        opt,
                        input.effort.as_deref(),
                        &mut create_profiles,
                    )? {
                        Ok(v) => v,
                        Err(stop) => return Ok(stop),
                    };
                    discovered_runtime = Some(rt.clone());
                    rt
                }
                Err(choice) => return Ok(picker(choice)),
            }
        };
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
    let mut effect = json!({"kind":"staffing","mode":input.mode,"target":target,"people":people,"exclude":input.exclude,
        "create":n-existing.len(),"transfer":existing.len()});
    if n > REVIEW_ROWS {
        effect["review_pages"] = json!(review_pages(n));
    }
    if !create_profiles.is_empty() {
        effect["create_profiles"] = json!(create_profiles);
    }
    if !transfer_ref_diffs.is_empty() {
        effect["reference_diffs"] = json!(transfer_ref_diffs);
    }
    Ok(Preview::Plan(effect))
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
    if target.is_object() {
        assignment_board::check_team(tx, field(target, "project")?, field(target, "instance")?)?;
    }
    let mut created_profiles = vec![];
    for entry in entries(&e["create_profiles"]) {
        let profile_id = field(entry, "profile_id")?;
        let step_key = format!("profile:{profile_id}");
        if step(tx, id, &step_key)?.is_none() {
            if req["phase"] == "issue" {
                return conflict("unexpected_issuance");
            }
            models::write_model(tx, &entry["spec"])?;
            register(
                tx,
                id,
                &step_key,
                &json!({
                    "kind": "profile",
                    "profile_id": profile_id,
                    "revision": 1,
                    "name": entry["name"],
                    "harness": entry["harness"],
                    "model": entry["model"],
                    "effort": entry["effort"],
                    "account": entry["account"],
                }),
            )?;
            publish(tx, r, json!({"state": "executing"}))?;
        }
        created_profiles.push(json!({
            "profile_id": profile_id,
            "revision": 1,
            "name": entry["name"],
            "harness": entry["harness"],
            "model": entry["model"],
            "effort": entry["effort"],
            "account": entry["account"],
        }));
    }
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
            if r["manager_proposal"] == true {
                seats::manager::appointments::confirm(tx, r, p)?;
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
    if !created_profiles.is_empty() {
        result["profiles_created"] = json!(created_profiles);
    }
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
        let mut team = json!({"kind":"joined","project":target["project"],"instance":target["instance"],"added":outcome.value["added"],"version":result["version"]});
        if r["manager_proposal"] == true {
            let proof = seats::manager::appointments::snapshot(tx, r)?;
            result["appointments"] = proof.clone();
            team["appointments"] = proof;
        }
        register(tx, id, "team", &team)?;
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

    #[test]
    fn one_review_keeps_every_name_position_identity_and_exclusion() {
        let n = 667;
        let people: Vec<_> = (1..=333).map(|i| format!("agent{i}")).collect();
        let names: Vec<_> = (people.len()..n).map(|i| format!("name{i}")).collect();
        let roles: Vec<_> = (0..n).map(|i| format!("duty{i}")).collect();
        let input = Input {
            project: Some("alpha".to_owned()),
            mode: "mixed".to_owned(),
            count: Some(n),
            people: people.clone(),
            names: names.clone(),
            positions: roles.clone(),
            exclude: vec!["8382".to_owned()],
            candidate_ref: Some("cand-current".to_owned()),
            choice_list_version: Some("revision".to_owned()),
            ..Default::default()
        };
        let n = input.count().unwrap();
        assert!(hire_rows_fit(n - people.len()));
        let mut assigned = vec![];
        let mut hired = vec![];
        let mut duties = vec![];
        for page in review_pages(n) {
            let start = page["first"].as_u64().unwrap() as usize - 1;
            let end = page["last"].as_u64().unwrap() as usize;
            for i in start..end {
                if let Some(agent) = input.people.get(i) {
                    assigned.push(agent.clone());
                } else {
                    hired.push(input.names[i - input.people.len()].clone());
                }
                duties.push(input.positions[i].clone());
            }
        }
        assert_eq!(people, assigned);
        assert_eq!(names, hired);
        assert_eq!(roles, duties);
        assert_eq!(input.exclude, ["8382"]);
        assert_eq!(input.candidate_ref.as_deref(), Some("cand-current"));
        assert_eq!(input.choice_list_version.as_deref(), Some("revision"));
        assert!(!hire_rows_fit(usize::MAX));
    }

    #[test]
    fn model_receipt_size_does_not_split_a_local_staffing_review() {
        let mut receipt = json!({"state":"done","receipt_ref":{"id":"plan1"},
            "result":{"kind":"staffing","created":1,"joined":1,"people":[{"id":"1"}]}});
        let original = receipt.clone();
        super::super::super::summarize_staffing_receipt(&mut receipt);
        assert_eq!(receipt, original);
        let people: Vec<_> = (1..=333)
            .map(|i| {
                json!({"id":i.to_string(),
            "position":format!("Role {i}"),"name":format!("Person {i}"),"created":true,
            "role":"member","profile":{"harness":"pi"}})
            })
            .collect();
        let mut receipt = json!({"state":"done","receipt_ref":{"id":"plan2"},
            "result":{"kind":"staffing","created":333,"joined":333,"people":people}});
        let original = receipt.clone();
        super::super::super::summarize_staffing_receipt(&mut receipt);
        assert_eq!(receipt["result"]["people_total"], 333);
        assert_eq!(receipt["result"]["people_in_local_receipt"], true);
        assert!(receipt["result"].get("people").is_none());
        assert_eq!(receipt["result"]["joined"], 333);
        assert_eq!(receipt["receipt_ref"], original["receipt_ref"]);
        assert_eq!(original["result"]["people"][332]["id"], "333");
    }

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
            browse_hosts: false,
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
    fn standalone_candidate_never_inherits_a_project_or_a_leader_seat() {
        let mut s = revised();
        s.execute_control(ControlCommand::CreateProject {
            name: "alpha".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        for tool in ["chat_project", "chat_import"] {
            let turn = json!({"dispatch_protocol":2, "continuation":{
                "tool":tool,"state":"done","result":{"project":"alpha","action":"create"}
            }});
            let check = |args: Value| {
                let call = Call {
                    db: &s.db,
                    turn: &turn,
                    args: &args,
                    tool: "chat_staffing",
                    id: "probe".into(),
                };
                preview(
                    &call,
                    &json!({"installed":["pi"],"sources":[]}),
                    &Value::Null,
                )
            };
            let Preview::Plan(candidate) =
                check(json!({"mode":"hire","standalone":true,"harness":"pi","position":"总经理"}))
                    .unwrap()
            else {
                panic!("standalone candidate must be reviewable");
            };
            assert!(candidate["target"].is_null());
            assert_eq!(candidate["people"][0]["role"], "person");
            assert_eq!(candidate["create"], 1);
            for added in [
                json!({"project":"alpha"}),
                json!({"group":"Support"}),
                json!({"leader":"first"}),
                json!({"mode":"transfer"}),
            ] {
                let mut args = json!({"mode":"hire","standalone":true});
                args.as_object_mut()
                    .unwrap()
                    .extend(added.as_object().unwrap().clone());
                assert!(check(args).is_err());
            }
            let Preview::Clarify(question) = check(json!({"mode":"hire"})).unwrap() else {
                panic!("missing leader must require a choice");
            };
            for title in [
                "总经理",
                "项目负责人和总经理候选人",
                "Project lead and General Manager",
                "X",
            ] {
                let Preview::Clarify(same) =
                    check(json!({"mode":"hire","position":title})).unwrap()
                else {
                    panic!("a title cannot decide leadership");
                };
                assert_eq!(same, question);
                for key in ["position", "positions"] {
                    let mut args = json!({"mode":"hire","harness":"pi","leader":"first"});
                    args[key] = if key == "position" {
                        json!(title)
                    } else {
                        json!([title])
                    };
                    let Preview::Plan(team) = check(args).unwrap() else {
                        panic!("explicit project leadership must be reviewable");
                    };
                    assert_eq!(team["target"]["project"], "alpha");
                    assert_eq!(team["target"]["leader"], team["people"][0]["id"]);
                    assert_eq!(team["people"][0]["position"], title);
                    assert_eq!(team["people"][0]["role"], "leader");
                }
            }
            assert!(director::appointment(&s.db).unwrap()["agent"].is_null());
        }
    }

    #[test]
    fn pinned_staffing_choice_rechecks_the_selected_revision_not_just_the_head() {
        let s = revised();
        let db = &s.db;
        let pin = json!({"profile_id":"work","revision":1});
        let option = choices::staffing_profile(&pin);
        let input = Input {
            profile: Some("work".to_owned()),
            selected_binding: Some(pin.clone()),
            ..Default::default()
        };
        choices::check(db, &Value::Null, &option).unwrap();
        let selected = seat(&profiles(db, &input), &Value::Null);
        assert_eq!(selected["binding"], pin);
        assert_eq!(selected["model"], "fixture/original");
        assert!(choices::check(db, &Value::Null, &choices::profile(&pin)).is_err());
        models::write_model(db,&json!({"action":"disable","profile_id":"work","revision":2,"request_id":"disable","version":models::version(db).unwrap()})).unwrap();
        assert!(choices::check(db, &Value::Null, &option).is_err());
        assert!(profiles(db, &input)
            .find("member", &Value::Null)
            .unwrap()
            .is_err());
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
