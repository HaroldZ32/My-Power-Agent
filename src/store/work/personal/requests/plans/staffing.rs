//! Staffing uses the same versioned profiles, availability report, people
//! catalogue and transactional team writer as the manual workflow.
use super::super::lookup::models_view::{
    build_discovery_plan_for, candidate_ref, check_effort, is_installed, match_tier,
    normalize_reason, source_incomplete, source_still_available, EffortCheck,
};
use super::*;

// Group long, scrollable appointment lists for review. This is only a
// display unit. It never determines how many people the human can approve.
const REVIEW_ROWS: usize = 16;

// The chat result has one record per person. Do not allocate a Vec directly
// from an untrusted count. If even empty records cannot fit the protocol,
// preserve the rest of the request, including names, roles and exclusions.
const RECEIPT_ROW: &str =
    r#"{"id":"","name":"","created":true,"role":"","position":null,"profile":null}"#;
const RECEIPT_CAPACITY: usize = super::super::MAX_TOOL_RESULT_BYTES / RECEIPT_ROW.len();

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
    fn manager_candidate(&self) -> bool {
        // One seat can list several duties. Match a whole duty, never the
        // "总经理" substring of a different job such as "总经理助理".
        self.position.iter().chain(&self.positions).any(|role| {
            people::fold(role)
                .replace("兼任", "兼")
                .replace("并任", "兼")
                .replace("以及", "及")
                .replace(" and ", "&")
                .split([
                    '、', ',', ';', '/', '|', '+', '&', '·', '兼', '和', '及', '与', '暨', '跟',
                    '(', ')',
                ])
                .any(|part| {
                    matches!(
                        part.trim(),
                        "总经理"
                            | "总经理候选人"
                            | "总经理候选"
                            | "general manager"
                            | "general manager candidate"
                    )
                })
        })
    }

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
                return Ok(Err(clarify(
                    "Multiple profiles matched; please choose the exact profile · 匹配到多个模型实例，请明确选择",
                    choices,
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
        if source_conflict || effort_conflict {
            let choices = options
                .into_iter()
                .map(|v| {
                    format!(
                        "{} · {} · {} · {} · {}",
                        v["profile_id"].as_str().unwrap_or_default(),
                        alias(self.env, v).unwrap_or_default(),
                        v["harness"].as_str().unwrap_or_default(),
                        v["model"].as_str().unwrap_or("default"),
                        v["effort"].as_str().unwrap_or("default effort"),
                    )
                })
                .collect();
            let prompt = if source_conflict {
                "Which billing source? · 请选用哪个账号和模型实例"
            } else {
                "Which effort profile? · 请选用哪个档位的模型实例"
            };
            return Ok(Err(clarify(prompt, choices)?));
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
    input: &Input,
    rows: &[Value],
    count: usize,
) -> PlanCheck<(Vec<Value>, Vec<Value>)> {
    let recent_refs = turn["recent_references"]["people"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let saved_digests = turn["reference_name_digests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut picked = vec![];
    let mut ref_diffs = vec![];
    for name in &input.people {
        let trimmed = name.trim();
        let matches: Vec<&Value> = if let Some(ord) =
            crate::store::work::personal::parse_display_ordinal(trimmed)
        {
            if recent_refs.is_empty() {
                return Ok(Err(Preview::Unavailable("no_displayed_person_reference")));
            }
            let Some(ref_entry) = recent_refs
                .iter()
                .find(|r| r["ordinal"].as_u64() == Some(ord as u64) && r["mentioned"] == true)
            else {
                return Ok(Err(Preview::Unavailable("ordinal_not_displayed")));
            };
            if ref_entry["ambiguous_order"] == true {
                let ambig: Vec<&Value> = recent_refs
                    .iter()
                    .filter(|r| r["ambiguous_order"] == true)
                    .filter_map(|r| {
                        let ident = r["identity"].as_str()?;
                        rows.iter().find(|p| p["identity"].as_str() == Some(ident))
                    })
                    .collect();
                if ambig.len() > 1 {
                    let choices = ambig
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
                return Ok(Err(Preview::Unavailable("ambiguous_displayed_person")));
            }
            let want_ident = ref_entry["identity"].as_str().unwrap_or_default();
            let found: Vec<&Value> = rows
                .iter()
                .filter(|r| r["identity"].as_str() == Some(want_ident))
                .collect();
            if found.is_empty() {
                return Ok(Err(Preview::Unavailable("person_identity_changed")));
            }
            found
        } else {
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
            return Ok(Err(clarify("Which person? · 请选择同名人员", choices)?));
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
            .find(|r| r["identity"] == p["identity"] || r["id"] == p["id"])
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
            return Ok(Err(clarify(
                "Not enough available colleagues · 可调入的人员不足，如何处理？",
                vec![
                    "Wait · 暂不办理".into(),
                    "Propose also hiring to fill the gap · 缺额另拟新招".into(),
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
    let folded = people::fold(trimmed);
    let has_exact_live_name = all.iter().any(|v| {
        v["archived"] == false
            && v["name"]
                .as_str()
                .is_some_and(|s| people::fold(s) == folded)
    });
    let exact_id = if all.iter().any(|g| g["group_id"].as_str() == Some(trimmed)) {
        Some(trimmed)
    } else if !has_exact_live_name {
        trimmed
            .split(|c: char| {
                c.is_whitespace()
                    || matches!(c, '·' | '(' | ')' | '[' | ']' | '（' | '）' | ',' | '，')
            })
            .map(str::trim)
            .find(|tok| looks_gid(tok) && all.iter().any(|g| g["group_id"].as_str() == Some(*tok)))
    } else {
        None
    };
    if let Some(gid) = exact_id {
        let found = all
            .iter()
            .find(|g| g["group_id"].as_str() == Some(gid))
            .ok_or_else(|| Error::NotFound("group_not_found".into()))?;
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
        return Ok(Err(clarify(
            "Which group? · 存在同名小组，请选择要加入的小组",
            choices,
        )?));
    }
    Ok(Ok(json!({
        "name": rows.first().and_then(|g| g["name"].as_str()).unwrap_or(trimmed),
        "id": rows.first().map(|g| &g["group_id"]),
        "version": state["version"],
    })))
}

// When no position was supplied, a mention can contextualize a question,
// but cannot decide whom the human wants to hire or appoint.
fn mentions_manager(turn: &Value) -> bool {
    [
        &turn["prompt"],
        &turn["text"],
        &turn["continuation"]["change"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .any(|text| {
        let text = people::fold(text);
        text.contains("总经理") || text.contains("general manager")
    })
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
            Some(uid) => vec![json!({"project": cont_proj, "instance": uid})],
            None => Vec::new(),
        }
    } else {
        call.targets()?
    };
    if lookup::needs_project_clarification(&targets) {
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
        for id in b.seats.keys() {
            let contact = address::person(db, id)?;
            choices.push(format!("{} #{id} · 由现有成员负责", contact.name))
        }
        choices.push("Separate plan · 先不办理，另选负责人".into());
        let question = if input.position.is_none()
            && input.positions.is_empty()
            && mentions_manager(call.turn)
            && director::appointment(db)?["agent"].is_null()
        {
            choices.push("Hire one standalone candidate first · 先单独招聘一位总经理候选人，不入项目、不任命".into());
            "Project Leader required · 项目尚无负责人。总经理不占项目席位，新候选人须先单独入职、另行任命。请选择职责安排"
        } else {
            "Leader required · 项目尚无负责人，请选择职责安排"
        };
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
        target["group"] = match group(db, &target, name)? {
            Ok(g) => g,
            Err(stop) => return Ok(Err(stop)),
        };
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
}

struct DiscoveryScan {
    options: Vec<DiscoveredOption>,
    raw_options: Vec<DiscoveredOption>,
    any_incomplete: bool,
    first_reason: Option<&'static str>,
    effort_rejected: usize,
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
    session: &str,
    turn_id: &str,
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
        let mut label = format!("{} · {} · {}", o.selection, o.harness, o.account);
        if let Some(eff) = requested_effort {
            label.push_str(&format!(" · {eff}"));
        }
        if mentioned {
            label.push_str("（上次提及）");
        }
        if !seen_labels.insert(people::fold(&label)) {
            continue;
        }
        let ordinal = choices.len() + 1;
        all_choice_options.push(json!({
            "ordinal": ordinal,
            "candidate_ref": o.candidate_ref,
            "harness": o.harness,
            "account": o.account,
            "selection": o.selection,
            "display_name": o.display_name,
            "effort": requested_effort,
            "mentioned": mentioned,
        }));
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
    super::super::attach_paged_choice_options(&mut q, all_choice_options, 0, session, turn_id)?;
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
    let prior_id = field(prior, "id")?;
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
        if step(db, prior_id, &step_key)?.is_some() {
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

fn split_staffing_batch(raw: Input, requested_total: usize) -> (Input, usize, Option<Value>) {
    if requested_total <= RECEIPT_CAPACITY {
        return (raw, requested_total, None);
    }
    let n = RECEIPT_CAPACITY;
    let max_existing = if raw.mode == "mixed" && raw.leader.as_deref() == Some("first_hire") {
        n - 1
    } else {
        n
    };
    let take_people = raw.people.len().min(max_existing);
    let rem_people = raw.people[take_people..].to_vec();
    let hire_slots = n - take_people;
    let take_names = raw.names.len().min(hire_slots);
    let rem_names = raw.names[take_names..].to_vec();
    let (batch_positions, rem_positions) = if raw.positions.is_empty() {
        (Vec::new(), Vec::new())
    } else if raw.mode == "mixed" {
        let total_people = raw.people.len().min(raw.positions.len());
        let transfer_pos = &raw.positions[..total_people];
        let hire_pos = &raw.positions[total_people..];
        let take_hire_pos = hire_slots.min(hire_pos.len());
        let mut bp = transfer_pos[..take_people.min(transfer_pos.len())].to_vec();
        bp.extend_from_slice(&hire_pos[..take_hire_pos]);
        let mut rp = transfer_pos[take_people.min(transfer_pos.len())..].to_vec();
        rp.extend_from_slice(&hire_pos[take_hire_pos..]);
        (bp, rp)
    } else {
        (raw.positions[..n].to_vec(), raw.positions[n..].to_vec())
    };
    let batch_mode = if raw.mode == "mixed" {
        if take_people == 0 {
            "hire".to_owned()
        } else if take_people == n {
            "transfer".to_owned()
        } else {
            "mixed".to_owned()
        }
    } else {
        raw.mode.clone()
    };
    let rem_count = requested_total - n;
    let rem_mode = if raw.mode == "mixed" {
        if rem_people.is_empty() {
            "hire"
        } else if rem_people.len() == rem_count {
            "transfer"
        } else {
            "mixed"
        }
    } else {
        raw.mode.as_str()
    };
    let mut split = json!({
        "requested_total": requested_total,
        "current_batch": n,
        "remaining_count": rem_count,
        "batch_index": 1,
        "total_batches": requested_total.div_ceil(RECEIPT_CAPACITY),
        "remaining_plan": {
            "mode": rem_mode,
            "project": raw.project,
            "count": rem_count,
            "people": rem_people,
            "exclude": raw.exclude.clone(),
            "names": rem_names,
            "positions": rem_positions,
            "position": raw.position,
            "harness": raw.harness,
            "profile": raw.profile,
            "model": raw.model,
            "effort": raw.effort,
            "account": raw.account,
            "candidate_ref": raw.candidate_ref.clone(),
            "group": raw.group,
        }
    });
    if raw.choose_model {
        split["remaining_plan"]["choose_model"] = json!(true);
    }
    if let Some(version) = &raw.choice_list_version {
        split["remaining_plan"]["choice_list_version"] = json!(version);
    }
    if raw.standalone {
        split["remaining_plan"]["standalone"] = json!(true);
    }
    let batch_input = Input {
        mode: batch_mode,
        count: Some(n),
        people: raw.people[..take_people].to_vec(),
        names: raw.names[..take_names].to_vec(),
        positions: batch_positions,
        ..raw
    };
    (batch_input, n, Some(split))
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let db = call.db;
    let mut raw_input: Input = serde_json::from_value(call.args.clone())
        .map_err(|_| Error::Request("invalid_staffing_fields".into()))?;
    if !raw_input.standalone
        && raw_input.project.is_none()
        && (call.turn["continuation"]["tool"] == "chat_import"
            || (call.turn["continuation"]["tool"] == "chat_project"
                && call.turn["continuation"]["result"]["action"] == "create"))
        && call.turn["continuation"]["state"] == "done"
    {
        if let Some(imp_proj) = call.turn["continuation"]["result"]["project"].as_str() {
            raw_input.project = Some(imp_proj.to_owned());
        }
    }
    if raw_input.choice_list_version.is_some()
        && raw_input.candidate_ref.is_none()
        && !raw_input.choose_model
    {
        return invalid("candidate_ref_required_for_choice_list_version");
    }
    let requested_total = raw_input.count()?;
    if raw_input.project.is_some() && raw_input.manager_candidate() {
        return Ok(Preview::Unavailable("manager_requires_standalone_hire"));
    }
    let (input, n, mut batch_split) = split_staffing_batch(raw_input, requested_total);
    let mut target = Value::Null;
    let mut query = json!({});
    if input.project.is_some() {
        target = match project(call, &input)? {
            Ok(p) => p,
            Err(choice) => return Ok(choice),
        };
        if let Some(ref mut sp) = batch_split {
            sp["remaining_plan"]["project"] = target["project"].clone();
        }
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
    let (existing, transfer_ref_diffs) = match choose_existing(call.turn, &input, &candidates, n)? {
        Ok(v) => v,
        Err(choice) => return Ok(choice),
    };
    let mut people = existing
        .iter()
        .map(|r| {
            json!({"create":false,"id":r["id"],"name":r["display_name"],"identity":r["identity"],
        "availability":r["availability"],"observation":r["review"],"appointments":entries(&r["appointments"]).len(),"queued":r["queued"]})
        })
        .collect::<Vec<_>>();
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
                if target["leader"].is_string() {
                    "member"
                } else {
                    "leader"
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
            if scan.options.is_empty() {
                if scan.effort_rejected > 0 {
                    return Ok(Preview::Unavailable("effort_unsupported"));
                }
                return Ok(Preview::Unavailable(
                    scan.first_reason.unwrap_or("no_compatible_profile"),
                ));
            }
            return clarify_model_choices(
                call.session(),
                call.key(),
                &scan.options,
                input.model.as_deref(),
                input.effort.as_deref(),
                false,
            );
        }
        if stale_list {
            if scan.options.is_empty() {
                return Ok(Preview::Unavailable("stale_model_choice"));
            }
            return clarify_model_choices(
                call.session(),
                call.key(),
                &scan.options,
                input.model.as_deref(),
                input.effort.as_deref(),
                true,
            );
        }
        let want_ref = input.candidate_ref.as_deref().unwrap_or_default();
        let chosen = scan.options.iter().find(|o| {
            o.candidate_ref == want_ref
                || (input.effort.is_none()
                    && candidate_ref(
                        call.session(),
                        &o.harness,
                        &o.source_ref,
                        &o.selection,
                        None,
                    ) == want_ref)
        });
        let Some(opt) = chosen else {
            if !scan.options.is_empty() {
                return clarify_model_choices(
                    call.session(),
                    call.key(),
                    &scan.options,
                    input.model.as_deref(),
                    input.effort.as_deref(),
                    true,
                );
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

    for (index, person) in people.iter_mut().enumerate() {
        let role = if target["leader"] == person["id"] {
            "leader"
        } else {
            "member"
        };
        let runtime = if executing_with_new_profiles {
            entries(&prior["effect"]["people"])
                .iter()
                .find(|old| old["id"] == person["id"])
                .map(|old| old["runtime"].clone())
                .ok_or_else(|| Error::Conflict("plan_conditions_changed".into()))?
        } else if executing_with_candidate_saved {
            let old_rt = entries(&prior["effect"]["people"])
                .iter()
                .find(|old| old["id"] == person["id"])
                .map(|old| &old["runtime"])
                .ok_or_else(|| Error::Conflict("plan_conditions_changed".into()))?;
            let Some(seat) = profiles.resolve(&old_rt["binding"])? else {
                return Ok(Preview::Unavailable("no_compatible_profile"));
            };
            let mut evidence = availability::Evidence::load(db, Some(&profiles.installed))?;
            if seat.harness != old_rt["harness"].as_str().unwrap_or_default()
                || seat.model.as_deref() != old_rt["model"].as_str()
                || seat.effort.as_deref() != old_rt["effort"].as_str()
                || alias(env, &json!(seat)) != old_rt["account"].as_str()
                || evidence.error(&seat, profiles.snapshot).is_some()
            {
                return Ok(Preview::Unavailable("no_compatible_profile"));
            }
            old_rt.clone()
        } else if let Some(rt) = &discovered_runtime {
            rt.clone()
        } else {
            match profiles.find(role, person)? {
                Ok(config) => config,
                Err(Preview::Unavailable("no_compatible_profile"))
                    if input.profile.is_none() && input.model.is_some() =>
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
                    if scan.any_incomplete {
                        return Ok(Preview::Unavailable(
                            scan.first_reason.unwrap_or("discovery_failed"),
                        ));
                    }
                    let q = input.model.as_deref().unwrap_or_default();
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
                            call.session(),
                            call.key(),
                            &opts,
                            Some(q),
                            input.effort.as_deref(),
                            false,
                        );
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
                Err(choice) => return Ok(choice),
            }
        };
        person["role"] = json!(if target.is_null() { "person" } else { role });
        person["position"] = json!(input
            .positions
            .get(index)
            .or(input.position.as_ref())
            .map_or(role, String::as_str));
        if person["create"] == true {
            let mut chat = if executing_with_new_profiles {
                entries(&prior["effect"]["people"])
                    .iter()
                    .find(|old| old["id"] == person["id"])
                    .map(|old| old["chat"].clone())
                    .ok_or_else(|| Error::Conflict("plan_conditions_changed".into()))?
            } else if target.is_null() {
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
        "create":n-existing.len(),"transfer":existing.len(),"runs":0,"amount":null});
    if n > REVIEW_ROWS {
        let pages: Vec<_> = (0..n)
            .step_by(REVIEW_ROWS)
            .map(|start| json!({"first":start + 1,"last":(start+REVIEW_ROWS).min(n)}))
            .collect();
        effect["review_pages"] = json!(pages);
    }
    if let Some(split) = batch_split {
        effect["batch_split"] = split;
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
    if !e["batch_split"].is_null() {
        result["batch_split"] = e["batch_split"].clone();
    }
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

    #[test]
    fn transport_batches_keep_every_name_position_identity_and_exclusion() {
        let n = RECEIPT_CAPACITY * 2 + 3;
        let people: Vec<_> = (1..=RECEIPT_CAPACITY + 4)
            .map(|i| format!("agent{i}"))
            .collect();
        let names: Vec<_> = (people.len()..n).map(|i| format!("name{i}")).collect();
        let roles: Vec<_> = (0..n).map(|i| format!("duty{i}")).collect();
        let mut pending = Input {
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
        let mut assigned = Vec::new();
        let mut hired = Vec::new();
        let mut duties = Vec::new();
        loop {
            let total = pending.count().unwrap();
            let (batch, size, split) = split_staffing_batch(pending, total);
            assert_eq!(batch.count().unwrap(), size);
            assert_eq!(batch.exclude, ["8382"]);
            assert_eq!(batch.candidate_ref.as_deref(), Some("cand-current"));
            assert_eq!(batch.choice_list_version.as_deref(), Some("revision"));
            assigned.extend(batch.people);
            hired.extend(batch.names);
            duties.extend(batch.positions);
            let Some(split) = split else { break };
            pending = serde_json::from_value(split["remaining_plan"].clone()).unwrap();
            assert_eq!(pending.count().unwrap(), total - size);
        }
        assert_eq!(people, assigned);
        assert_eq!(names, hired);
        assert_eq!(roles, duties);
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
            let turn = json!({"text":"先招一位总经理，然后招项目团队", "continuation":{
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
            for args in [
                json!({"mode":"hire","position":"总经理"}),
                json!({"mode":"hire","leader":"first","position":"项目负责人、总经理候选人"}),
                json!({"mode":"hire","leader":"first","position":"项目负责人和总经理候选人"}),
                json!({"mode":"hire","leader":"first","position":"总经理候选人以及项目负责人"}),
                json!({"mode":"hire","leader":"first","positions":["项目经理及总经理候选人"]}),
                json!({"mode":"hire","leader":"first","positions":["总经理 与 项目经理"]}),
                json!({"mode":"hire","leader":"first","positions":["总经理候选人兼项目负责人"]}),
                json!({"mode":"hire","count":2,"positions":["Developer","General Manager"],"leader":"first"}),
                json!({"mode":"hire","position":"Project lead and General Manager candidate"}),
            ] {
                assert!(matches!(
                    check(args).unwrap(),
                    Preview::Unavailable("manager_requires_standalone_hire")
                ));
            }
            let Preview::Clarify(q) = check(json!({"mode":"hire"})).unwrap() else {
                panic!("a mention alone cannot decide a person's role");
            };
            assert!(q["choices"].to_string().contains("不入项目"));
            let Preview::Clarify(ordinary) =
                check(json!({"mode":"hire","position":"总经理助理"})).unwrap()
            else {
                panic!("the ordinary leader question must still be available");
            };
            assert!(!ordinary["choices"].to_string().contains("不入项目"));
            for title in [
                "总经理助理",
                "项目经理",
                "项目负责人和总经理助理",
                "副总经理与项目经理",
                "项目经理及总经理助理",
                "副总经理兼项目负责人",
                "项目负责人、总经理助理",
            ] {
                let Preview::Plan(team) =
                    check(json!({"mode":"hire","harness":"pi","position":title,"leader":"first"}))
                        .unwrap()
                else {
                    panic!("a requested team leader must still inherit the project");
                };
                assert_eq!(team["target"]["project"], "alpha");
                assert_eq!(team["target"]["leader"], team["people"][0]["id"]);
            }
        }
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
