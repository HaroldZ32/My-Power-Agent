//! Turn constraints into existing admin operations. IDs, bindings and the
//! set of available choices always come from this transaction.
use super::*;

// The mention menu inserts an Agent ID. A numeric display name neither
// grants a match for an absent ID nor makes a present ID ambiguous.
pub(super) fn numeric_mention(raw: &str, name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|c| c.is_ascii_digit())
        && raw.split('@').skip(1).any(|tail| {
            tail.trim_start()
                .split(|c: char| !c.is_ascii_digit())
                .next()
                == Some(name)
        })
}

// Spaces can occur inside a name. Only accept a word next to a name if it
// introduces, joins or closes the list. This keeps both Jane and Doe from
// matching Jane Doe, and 黄明 from matching 黄明辉.
fn whole_name(before: &str, after: &str) -> bool {
    let identifier = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '\'' | '’');
    let left = before.trim_end();
    let right = after.trim_start();
    let start = !left.ends_with(identifier)
        || [
            "请", "让", "叫", "邀请", "叫上", "带上", "安排", "和", "与", "以及",
        ]
        .iter()
        .any(|word| left.ends_with(word))
        || (left.len() < before.len()
            && matches!(
                left.split_whitespace().next_back(),
                Some("invite" | "bring" | "add" | "hire" | "recruit" | "and")
            ));
    let end = !right.starts_with(identifier)
        || ["和", "与", "以及", "一起", "过来", "加入", "帮忙", "参与"]
            .iter()
            .any(|word| right.starts_with(word))
        || (right.len() < after.len()
            && matches!(
                right.split_whitespace().next(),
                Some("and" | "to" | "onto" | "for" | "aboard")
            ));
    start && end
}

// Keep ordinary model and leader clauses out of the name list. Chinese
// conjunctions need no whitespace and a full-width comma can join names.
pub(super) fn member_list(raw: &str, n: usize) -> (String, bool) {
    let request = raw
        .trim_end_matches(['.', '。', '!', '！', '?', '？'])
        .to_ascii_lowercase();
    let lower = proposal::member_list_text(&request);
    // Count possible names, not delimiters. A single name following the
    // count is a partial list even if the last clause is just a setting.
    // An ASCII colon inside a model ID (e.g. fixture/bench:high) stays put.
    let possible_name = |part: &str| !part.trim().is_empty() && !proposal::staffing_setting(part);
    let mut after_count = false;
    let mut preceding = 0;
    let separated = lower.split([',', '，', '：']).any(|part| {
        if proposal::count(part) == Some(n) {
            after_count = true;
            return part.split_once(':').is_some_and(|(head, tail)| {
                proposal::count(head) == Some(n)
                    && !proposal::staffing_setting(head)
                    && possible_name(tail)
            });
        }
        if !possible_name(part) {
            return false;
        }
        preceding += 1;
        after_count || preceding >= 2
    });
    let joined = separated
        || lower.contains(['&', '、', '和', '或'])
        || lower.contains("以及")
        || lower
            .match_indices('与')
            .any(|(i, _)| !lower[..i].ends_with('参'))
        || lower
            .split_whitespace()
            .any(|word| matches!(word, "and" | "or" | "plus"));
    (lower.to_owned(), joined)
}

// Both local parsing and model extraction can preserve a count but lose
// the names. Check the requested list against eligible identities here.
fn named_members<'a>(
    raw: &str,
    pool: &'a [Value],
    n: usize,
    interpreted: bool,
) -> Result<Vec<&'a Value>> {
    let (list, joined) = member_list(raw, n);
    let lower = list.as_str();
    // A local headcount without a list can include model or role details.
    if !interpreted && !joined {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    for row in pool {
        let Some(name) = row["name"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        for (start, _) in lower.match_indices(&name) {
            let end = start + name.len();
            if !whole_name(&lower[..start], &lower[end..]) {
                continue;
            }
            hits.push((start, end, row));
            if hits.len() > n {
                return conflict("unverified_member_list");
            }
        }
    }
    // The count in "two engineers, Nora and Ellis" is still a named
    // request, even if neither person is available.
    if hits.is_empty()
        && proposal::count(lower) == Some(n)
        && !lower.contains([',', '，', '、', '&', '@', '和', '与', '及', '或', ':', '：'])
        && !joined
        && !lower.split_whitespace().any(|word| word == "named")
        && [
            "agents",
            "members",
            "engineers",
            "teammates",
            "人",
            "名",
            "位",
            "个",
            "工程师",
            "同事",
            "队员",
            "成员",
            "搭档",
        ]
        .iter()
        .any(|unit| lower.ends_with(unit))
    {
        return Ok(Vec::new());
    }
    hits.sort_by_key(|hit| hit.0);
    if hits.len() != n
        || hits.windows(2).any(|pair| {
            let separator = lower.get(pair[0].1..pair[1].0).map(str::trim);
            !matches!(
                separator,
                Some("and" | "&" | "," | ", and" | "，" | "、" | "和" | "与" | "以及")
            )
        })
    {
        return conflict("unverified_member_list");
    }
    let mut selected = Vec::new();
    for (_, _, row) in hits {
        if selected.contains(&row) {
            return conflict("unverified_member_list");
        }
        selected.push(row);
    }
    Ok(selected)
}

fn candidate_key(row: &Value) -> Value {
    json!({"id":row["id"],"identity":row["identity"],"name":row["name"],"review":row["review"]})
}

fn config(runtime: &Value, id: &Value, change: bool) -> Value {
    let mut item = json!({"agent":id});
    if !change || !runtime["profile_id"].is_string() {
        item["harness"] = runtime["harness"].clone();
    }
    if runtime["profile_id"].is_string() {
        item["profile_id"] = runtime["profile_id"].clone();
        item["revision"] = runtime["revision"].clone();
    } else {
        item["model"] = runtime["model"].clone();
        if let Some(level) = runtime.get("effort") {
            item["effort"] = level.clone();
        }
    }
    item
}

fn choose_runtime(
    d: &mut Value,
    intent: &Intent,
    options: &[Value],
    role: &str,
    current: Option<&Value>,
    preferred: Option<usize>,
    r: &Value,
) -> Result<Value> {
    let harness = intent
        .harness
        .as_deref()
        .or_else(|| current.and_then(|v| v["harness"].as_str()));
    // A directory of saved profiles need not cover every imported login.
    // A native model ID alone must not pick a private account by accident.
    let lookup_login = r["probes"].is_array()
        && intent.model.is_some()
        && harness.is_some()
        && !d["frozen"].is_object()
        && current.is_none_or(|old| old["harness"].as_str() != harness);
    let specified = if intent.source.is_some() || d["pinned_source"].is_object() || lookup_login {
        settings::login(d, r, intent, harness, current)?
    } else {
        None
    };
    let same = current.filter(|v| {
        v["harness"] == json!(harness)
            && specified
                .as_ref()
                .is_none_or(|source| source["source_ref"] == v["source_ref"])
            && !d["frozen"].is_object()
    });
    let compatible: Vec<_> = options
        .iter()
        .filter(|v| {
            let rt = &v["runtime"];
            v["issue"].is_null()
                && harness.is_none_or(|h| rt["harness"] == h)
                && specified
                    .as_ref()
                    .or(same)
                    .is_none_or(|old| old["source_ref"] == rt["source_ref"])
        })
        .collect();
    let mut hits: Vec<_> = compatible
        .iter()
        .copied()
        .filter(|v| {
            let runtime = &v["runtime"];
            intent.model.as_ref().is_none_or(|m| runtime["model"] == *m)
        })
        .collect();
    if d["frozen"].is_object() {
        hits.retain(|v| v["runtime"] == d["frozen"]);
        if hits.is_empty()
            && d["frozen"]["profile_id"].is_null()
            && d["frozen"]["source_ref"].is_null()
            && d["frozen"]["model"].is_string()
        {
            let frozen = d["frozen"].clone();
            let runtime = settings::resolve(d, r, role, &frozen, intent, options, current)?;
            d["runtime"] = runtime.clone();
            return Ok(runtime);
        }
        if hits.is_empty() {
            d["choices"] = json!(compatible);
            return conflict("runtime_changed");
        }
    }
    if let Some(old) = same
        .filter(|_| !d["frozen"].is_object() && intent.model.is_none() && intent.effort.is_some())
    {
        let rt = settings::resolve(d, r, role, old, intent, options, current)?;
        d["runtime"] = rt.clone();
        return Ok(rt);
    }
    if intent.model.is_none() {
        if let Some(base) = specified
            .as_ref()
            .filter(|v| v["model"].is_string() || hits.is_empty())
        {
            let rt = settings::resolve(d, r, role, base, intent, options, current)?;
            d["runtime"] = rt.clone();
            return Ok(rt);
        }
    }
    if let Some(model) = intent
        .model
        .as_ref()
        .filter(|_| hits.is_empty() && r["probes"].is_array())
    {
        // A model need not already have a saved profile. Verify its exact
        // native ID at the current (or only unambiguous) login.
        let discovered;
        let base = if let Some(old) = same.or(specified.as_ref()) {
            Some(old)
        } else {
            let first = compatible.first().map(|v| &v["runtime"]);
            if first.is_some_and(|first| {
                compatible.iter().any(|v| {
                    v["runtime"]["source_ref"] != first["source_ref"]
                        || v["runtime"]["harness"] != first["harness"]
                })
            }) {
                d["choices"] = json!(compatible);
                return conflict("choose_source");
            }
            if harness.is_some() && first.is_none_or(|v| v["source_ref"].is_null()) {
                discovered = settings::login(d, r, intent, harness, current)?;
                discovered.as_ref().or(first)
            } else {
                first
            }
        };
        if let Some(base) = base {
            let target =
                json!({"harness":base["harness"],"source_ref":base["source_ref"],"model":model});
            let rt = settings::resolve(d, r, role, &target, intent, options, current)?;
            d["runtime"] = rt.clone();
            return Ok(rt);
        }
    }
    if hits.is_empty() {
        d["choices"] = json!(compatible);
        return conflict(if intent.model.is_some() {
            "model_unavailable"
        } else {
            "no_compatible_runtime"
        });
    }
    if (intent.model.is_some() || intent.source.is_some())
        && hits.iter().any(|v| {
            v["runtime"]["source_ref"] != hits[0]["runtime"]["source_ref"]
                || v["runtime"]["harness"] != hits[0]["runtime"]["harness"]
        })
    {
        d["choices"] = json!(hits);
        return conflict("choose_source");
    }
    let recommended = preferred
        .and_then(|i| options.get(i))
        .filter(|v| hits.contains(v));
    let selected = recommended
        .or_else(|| hits.iter().find(|v| v[role] == "project_default").copied())
        .or_else(|| hits.iter().find(|v| v[role] == "global_default").copied())
        .unwrap_or(hits[0]);
    let mut runtime = selected["runtime"].clone();
    if intent.effort.is_some()
        || current.is_some_and(|old| {
            old["effort"].is_string()
                && old["harness"] == runtime["harness"]
                && old["source_ref"] == runtime["source_ref"]
                && old["effort"] != runtime["effort"]
                && intent
                    .model
                    .as_ref()
                    .is_some_and(|m| runtime["model"] == *m)
                && !d["frozen"].is_object()
        })
    {
        runtime = settings::resolve(d, r, role, &runtime, intent, options, current)?;
    }
    if let Some(actual) = options
        .iter()
        .find(|v| v["runtime"] == runtime && v["issue"].is_null())
    {
        d["basis"] = json!({"default":actual[role],"verified_submissions":actual["verified_submissions"],"profile":actual["name"]});
    }
    d["runtime"] = runtime.clone();
    Ok(runtime)
}

impl Review<'_> {
    pub(super) fn answer(&self, b: &Board, raw: &str, turn: Turn) -> Result<Value> {
        let mut result = json!({"status":"answer","project":self.p.name,"instance":self.uid,"version":b.version});
        match turn {
            Turn::Progress => {
                let members = self.roster(b)?;
                let question = raw.to_lowercase();
                let explicit: BTreeSet<_> = proposal::progress_ids(raw).collect();
                let mut ids: Vec<_> = members
                    .iter()
                    .filter(|p| {
                        if !explicit.is_empty() {
                            return p["id"]
                                .as_str()
                                .is_some_and(|id| explicit.contains(&Some(id)));
                        }
                        p["name"].as_str().is_some_and(|name| {
                            !name.is_empty() && question.contains(&name.to_lowercase())
                        })
                    })
                    .map(candidate_key)
                    .collect();
                // Do not silently ignore an out-of-project or malformed ID
                // when another member happens to match the rest of the text.
                if !explicit.is_empty() && explicit.len() != ids.len() {
                    ids.clear();
                }
                if ids.len() != 1 {
                    result["reason"] = json!(if ids.is_empty() {
                        "unknown_member"
                    } else {
                        "choose_member"
                    });
                    result["people"] = json!(ids);
                    result["cards"] = json!([]);
                    return Ok(result);
                }
                let person = &ids[0];
                let progress = cards::progress(self.tx, &self.p.name, "")?;
                let blockers = ["卡在", "卡哪", "被什么", "blocked on"]
                    .iter()
                    .any(|word| question.contains(word));
                // Select by the same owner proof and attention filter as Work
                // before applying the generic progress card limit.
                let filtered = if blockers {
                    result["topic"] = json!("attention");
                    Some(overview::read(
                        self.tx,
                        &json!({"project":self.p.name,
                            "instance":self.uid,"view":"orders","filter":"attention",
                            "owner":person["id"],"identity":person["identity"]}),
                    )?)
                } else {
                    None
                };
                let mut owned = BTreeSet::new();
                if let Some(page) = &filtered {
                    owned.extend(
                        rows(&page["items"])
                            .iter()
                            .filter_map(|item| item["id"].as_str()),
                    );
                } else if let Some(identity) = person["identity"].as_str() {
                    for order in &b.orders {
                        if person["id"] == order.owner && b.owner_verified(order, identity) {
                            owned.insert(order.id.as_str());
                        }
                    }
                }
                result["people"] = json!(ids);
                result["cards"] = json!(rows(&progress["cards"])
                    .iter()
                    .filter(|card| card["id"].as_str().is_some_and(|id| owned.contains(id)))
                    .take(32)
                    .collect::<Vec<_>>());
                result["reason"] = json!("progress");
            }
            Turn::Inspect => {
                result["people"] = json!(rows(&self.availability["people"])
                    .iter()
                    .filter(|p| p["eligible"] == true)
                    .take(32)
                    .map(candidate)
                    .collect::<Vec<_>>());
                result["reason"] = json!("read_only");
            }
            _ => result["reason"] = json!("not_understood"),
        }
        Ok(result)
    }

    fn people<'a>(
        &self,
        d: &mut Value,
        intent: &Intent,
        pool: &'a [Value],
        n: usize,
        refresh: bool,
    ) -> Result<Vec<&'a Value>> {
        let selection = d["selection_text"]
            .as_str()
            .unwrap_or(field(d, "original")?);
        let by_id = intent
            .name
            .as_deref()
            .filter(|name| numeric_mention(selection, name));
        let mut selected = vec![];
        for old in rows(&d["binding"]) {
            let row = pool
                .iter()
                .find(|v| v["identity"] == old["identity"] && v["id"] == old["id"])
                .ok_or_else(|| Error::Conflict("candidate_changed".into()))?;
            if by_id.is_some_and(|id| row["id"] != id)
                || old["review"].is_object() && row["review"] != old["review"] && !refresh
            {
                return conflict("candidate_changed");
            }
            selected.push(row);
        }
        if selected.is_empty()
            && !intent.change
            && !intent.create
            && !intent.leader
            && intent.name.is_none()
            && n > 1
        {
            selected = named_members(selection, pool, n, d["origin"] == "interpreted")?;
        }
        if selected.is_empty() {
            let candidates: Vec<_> = pool
                .iter()
                .filter(|row| {
                    if intent.all_members {
                        return row["role"] == "member";
                    }
                    if let Some(name) = &intent.name {
                        return row["id"] == *name
                            || (by_id.is_none()
                                && row["name"]
                                    .as_str()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(name)));
                    }
                    !intent.change || intent.leader && row["role"] == "leader"
                })
                .collect();
            if intent.change && !intent.all_members && intent.name.is_none() && !intent.leader {
                d["choices"] = json!(pool.iter().map(candidate_key).collect::<Vec<_>>());
                return conflict("choose_member");
            }
            if intent.name.is_some() && candidates.len() != 1 {
                d["choices"] = json!(candidates
                    .iter()
                    .map(|v| candidate_key(v))
                    .collect::<Vec<_>>());
                return conflict(if candidates.is_empty() {
                    "unknown_member"
                } else {
                    "choose_member"
                });
            }
            selected.extend(candidates.into_iter().take(n));
        }
        if intent.all_members
            && (selected.iter().any(|row| row["role"] != "member")
                || selected.len() != pool.iter().filter(|row| row["role"] == "member").count())
        {
            return conflict("candidate_changed");
        }
        if d["created_people"].is_array() {
            if rows(&d["created_people"]).len() != selected.len()
                || rows(&d["created_people"])
                    .iter()
                    .zip(&selected)
                    .any(|(old, row)| row["id"] != old["id"] || row["identity"] != old["identity"])
            {
                return conflict("identity_already_created");
            }
        } else if d["created"].is_object()
            && (selected.len() != 1
                || selected[0]["id"] != d["created"]["id"]
                || selected[0]["identity"] != d["created"]["identity"])
        {
            return conflict("identity_already_created");
        }
        if selected.is_empty() || (!intent.all_members && selected.len() != n) {
            d["choices"] = json!(pool.iter().take(32).map(candidate_key).collect::<Vec<_>>());
            return conflict("insufficient_people");
        }
        d["binding"] = json!(selected
            .iter()
            .map(|row| candidate_key(row))
            .collect::<Vec<_>>());
        d["selected"] = json!(selected
            .iter()
            .map(|row| {
                // Both the roster and the ranked list already use candidate().
                let mut item = candidate(row);
                item["name"] = row["name"].clone();
                item
            })
            .collect::<Vec<_>>());
        Ok(selected)
    }

    pub(super) fn prepare(&self, b: &Board, r: &Value, d: &mut Value, refresh: bool) -> Result<()> {
        match self.prepare_step(b, r, d, refresh) {
            Err(_) if d["_profile"].is_object() => settings::profile_review(self.tx, d),
            other => other,
        }
    }

    fn prepare_step(&self, b: &Board, r: &Value, d: &mut Value, refresh: bool) -> Result<()> {
        let intent: Intent = decode(d["intent"].to_string())?;
        let mut request = json!({"kind":"recommend","members":1});
        // Ordinary team additions never settle a request. An explicit link
        // is pinned to one version in this project, including across steps.
        if intent.shortage {
            if intent.change {
                return invalid("conflicting_request");
            }
            let needs = shortages::list(self.tx, self.uid)?;
            let need = if d["pinned_need"].is_object() {
                let pin = &d["pinned_need"];
                let current = shortages::review(self.tx, b, self.uid, field(pin, "id")?)?;
                if current["version"] != pin["version"] && !refresh {
                    return conflict("stale_staffing_need");
                }
                current
            } else if needs.len() == 1 {
                needs[0].clone()
            } else {
                d["choices"] = json!(needs
                    .iter()
                    .take(32)
                    .map(|n| json!({"need":n}))
                    .collect::<Vec<_>>());
                return conflict(if needs.is_empty() {
                    "no_staffing_need"
                } else {
                    "choose_staffing_need"
                });
            };
            if intent.count.unwrap_or(1) > need["remaining"].as_u64().unwrap_or(0) as usize {
                return invalid("too_many_staffing_additions");
            }
            request = json!({"kind":"recommend","need_id":need["id"]});
            d["pinned_need"] = json!({"id":need["id"],"version":need["version"]});
            d["need"] = need;
        } else if !intent.change {
            d["other_needs"] = json!(shortages::list(self.tx, self.uid)?.len());
        }
        if let Some(h) = &intent.harness {
            request["harness"] = json!(h);
        }
        let report = self.recommend(b, &request)?;
        let options = rows(&report["models"]);
        let grant = grants::Gate::load(self.tx, &self.p.name, b)?.summary();
        d["may_start"] = json!(b.automatic || grant.is_some());
        d["goal_execution"] = json!(grant);
        d["automatic"] = json!(b.automatic);
        let (operation, preview) = if intent.change {
            if intent.create {
                return invalid("conflicting_request");
            }
            let team = self.roster(b)?;
            let selected = self.people(
                d,
                &intent,
                &team,
                if intent.all_members { team.len() } else { 1 },
                refresh,
            )?;
            let mut changes = vec![];
            for row in selected {
                let pending = row["id"]
                    .as_str()
                    .and_then(|id| b.pending_runtimes.get(id))
                    .map(|setting| json!(setting));
                let old = pending.as_ref().unwrap_or(&row["runtime"]);
                if intent.harness.is_some()
                    && intent.source.is_none()
                    && !d["pinned_source"].is_object()
                    && intent.model.is_none()
                    && intent.effort.is_none()
                    && !d["frozen"].is_object()
                {
                    // Keep the form and the secretary on the same preference
                    // path. The batch resolver verifies saved bindings before
                    // consulting role defaults and then the host login.
                    changes.push(json!({"agent":row["id"],"harness":intent.harness}));
                    continue;
                }
                let rt =
                    choose_runtime(d, &intent, options, field(row, "role")?, Some(old), None, r)?;
                changes.push(config(&rt, &row["id"], true));
            }
            let mut req = json!({"action":"runtime.preview","changes":changes,"expected_instance":self.uid,"version":b.version});
            let mut view =
                b.clone()
                    .runtime_batch(self.tx, self.p, &req, false, Some(self.installed))?;
            view["kind"] = json!("runtime");
            req["preview"] = view["preview"].clone();
            (json!({"action":"runtime","request":req}), view)
        } else {
            if self.closing()? {
                return conflict("staffing_wait_for_run");
            }
            if migration_pending(self.tx, &self.p.name)? {
                return conflict("migration_paused");
            }
            let needs_leader = b.leader.is_none();
            if needs_leader && !intent.leader {
                return conflict("missing_leader");
            }
            let count = intent
                .count
                .unwrap_or(1)
                .checked_add(usize::from(needs_leader))
                .filter(|n| i64::try_from(*n).is_ok())
                .ok_or_else(|| Error::Request("invalid_member_count".into()))?;
            if count == 0 {
                return conflict("leader_already_assigned");
            }
            let plan = if intent.create && d["created"].is_null() {
                let rt = choose_runtime(
                    d,
                    &intent,
                    options,
                    if needs_leader { "leader" } else { "member" },
                    None,
                    None,
                    r,
                )?;
                d["frozen"] = rt;
                let id = match d["new_id"].as_str() {
                    Some(id) => id.to_owned(),
                    None => {
                        (u64::from_str_radix(&mint_random_hex(6)?, 16).unwrap() + 1).to_string()
                    }
                };
                d["new_id"] = json!(id);
                if let Some(name) = intent.name.as_deref().filter(|_| count == 1) {
                    json!({"kind":"person","agent":id,"name":name})
                } else {
                    let mut plan = json!({"kind":"people","agent":id,"count":count});
                    if let Some(name) = &intent.name {
                        plan["name"] = json!(name)
                    }
                    plan
                }
            } else {
                let pool = rows(&report["people"]);
                let selected = self.people(d, &intent, pool, count, refresh)?;
                let mut add = vec![];
                let mut team = json!({"kind":"team"});
                for (i, row) in selected.into_iter().enumerate() {
                    let role = if needs_leader && i == 0 {
                        team["leader"] = row["id"].clone();
                        "leader"
                    } else {
                        "member"
                    };
                    let rt = choose_runtime(
                        d,
                        &intent,
                        options,
                        role,
                        None,
                        row[role]["model"].as_u64().map(|i| i as usize),
                        r,
                    )?;
                    add.push(config(&rt, &row["id"], false));
                }
                if intent.shortage {
                    team["need_id"] = d["need"]["id"].clone();
                }
                team["add"] = json!(add);
                team
            };
            let mut request = r.clone();
            request["input"] = json!({"action":"staffing","project":self.p.name,"expected_instance":self.uid,"step":"preview","plan":plan});
            let view =
                super::super::preview_or_query_with_service(self.tx, self.service, &request)?;
            let mut op = request["input"].take();
            op["review_id"] = view["review_id"].clone();
            (op, view)
        };
        d["operation"] = operation;
        d["preview"] = preview;
        d["review_id"] = json!(sha256_hex(
            &json!([
                d["draft_id"],
                d["revision"],
                d["operation"],
                d["binding"],
                d["runtime"],
                d["evidence"],
                d["policy_version"],
                d["goal_execution"],
                d["need"]
            ])
            .to_string()
        ));
        d["status"] = json!("review");
        Ok(())
    }
}

pub(super) fn apply_runtime(
    tx: &Transaction<'_>,
    service: &Service,
    r: &Value,
    d: &Value,
) -> Result<ControlOutcome> {
    let project = field(d, "project")?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if d["policy_version"] != service.version || migration_pending(tx, project)? {
        return conflict("stale_runtime_review");
    }
    let installed: Vec<_> = rows(&r["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut b = Board::load(tx, &p)?;
    let before = b.resident_targets(&p);
    let mut req = d["operation"]["request"].clone();
    req["action"] = json!("runtime.batch");
    req["request_id"] = json!(format!("internal:proposal:{}", field(d, "review_id")?));
    let mut effect = b.runtime_batch(tx, &p, &req, true, Some(&installed))?;
    b.version += 1;
    b.save(tx, project)?;
    effect["version"] = json!(b.version);
    effect["kind"] = json!("runtime");
    log(tx, project, "0", field(&req, "request_id")?, &req, &effect)?;
    Ok(b.notify(&p, before, effect))
}
