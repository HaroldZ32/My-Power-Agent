//! M68 E3 (`O29`–`O30`): Narrow typed domain tool `chat_group` wrapping all six
//! project group plans (`create`, `rename`, `archive`, `members`, `move`, `assign`)
//! in `src/store/work/groups/write.rs`.
//!
//! Disambiguates duplicate group names by `(instance, group_id)`, previews member
//! movements (including destination `ungrouped` vs remaining groups), contact
//! eligibility (`group_contact_must_be_a_member`), duplicate collaborator /
//! unchanged assignment conflicts, and linked unfinished orders, and re-verifies
//! project instance, group version, and member appointment tokens on approval.
use super::*;

const ALLOWED_FIELDS: &[&str] = &[
    "action",
    "project",
    "group",
    "from_group",
    "name",
    "members",
    "add_members",
    "remove_members",
    "member",
    "contact",
    "clear_contact",
    "order",
    "collaborators",
];

type PlanCheck<T> = Result<std::result::Result<T, Preview>>;

fn opt_trimmed<'a>(a: &'a Value, key: &str, err: &'static str) -> Result<Option<&'a str>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() || s.chars().any(people::unsafe_char) {
                return invalid(err);
            }
            Ok(Some(t))
        }
        Some(_) => invalid(err),
    }
}

fn opt_bool(a: &Value, key: &str, err: &'static str) -> Result<Option<bool>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => invalid(err),
    }
}

fn only_fields(a: &Value, allowed: &[&str], err: &'static str) -> Result<()> {
    let Some(obj) = a.as_object() else {
        return invalid(err);
    };
    for (k, v) in obj {
        if !v.is_null() && !allowed.contains(&k.as_str()) {
            return invalid(err);
        }
    }
    Ok(())
}

fn sanitize_short(raw: &str) -> String {
    prompt_text(raw)
        .unwrap_or_else(|_| "[withheld]".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

fn valid_group_name(raw: &str) -> bool {
    !raw.trim().is_empty()
        && raw == raw.trim()
        && raw.chars().count() <= 64
        && !raw.chars().any(people::unsafe_char)
}

fn resolve_target_project(call: &Call<'_>) -> PlanCheck<Value> {
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        let names = refs
            .iter()
            .map(|r| field(r, "project").map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        return Ok(Err(clarify("Which project? · 请选择项目", names)?));
    }
    let Some(target) = refs.pop() else {
        return Ok(Err(Preview::Unavailable("project_not_found")));
    };
    Ok(Ok(target))
}

fn looks_like_group_id(raw: &str) -> bool {
    raw.strip_prefix("G-")
        .is_some_and(|hex| hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn extract_group_id_token<'a>(raw: &'a str, all_groups: &[Value]) -> Option<&'a str> {
    let trimmed = raw.trim();
    if all_groups
        .iter()
        .any(|g| g["group_id"].as_str() == Some(trimmed))
    {
        return Some(trimmed);
    }
    let folded = people::fold(trimmed);
    if all_groups.iter().any(|g| {
        g["archived"] != true
            && g["name"]
                .as_str()
                .is_some_and(|n| people::fold(n) == folded)
    }) {
        return None;
    }
    for tok in trimmed.split(|c: char| {
        c.is_whitespace() || matches!(c, '·' | '(' | ')' | '[' | ']' | '（' | '）' | ',' | '，')
    }) {
        let t = tok.trim();
        if looks_like_group_id(t) && all_groups.iter().any(|g| g["group_id"].as_str() == Some(t)) {
            return Some(t);
        }
    }
    None
}

fn resolve_live_group(
    all_groups: &[Value],
    ungrouped: &Value,
    raw_sel: &str,
    allow_ungrouped: bool,
    question: &str,
) -> PlanCheck<Value> {
    let trimmed = raw_sel.trim();
    if trimmed.is_empty() {
        return invalid("missing_group");
    }
    let folded = people::fold(trimmed);
    if allow_ungrouped && matches!(folded.as_str(), "ungrouped" | "未分组") {
        let mut ug = ungrouped.clone();
        if !ug.is_object() {
            ug = json!({
                "group_id": "ungrouped",
                "name": "",
                "archived": false,
                "members": 0,
                "orders": 0,
            });
        }
        return Ok(Ok(ug));
    }
    if let Some(exact_gid) = extract_group_id_token(trimmed, all_groups) {
        if let Some(found) = all_groups
            .iter()
            .find(|g| g["group_id"].as_str() == Some(exact_gid))
        {
            if found["archived"] == true {
                return Ok(Err(Preview::Unavailable("inactive_group")));
            }
            return Ok(Ok(found.clone()));
        }
    }
    if looks_like_group_id(trimmed) {
        return Ok(Err(Preview::Unavailable("group_not_found")));
    }

    let live_matches: Vec<&Value> = all_groups
        .iter()
        .filter(|g| {
            g["archived"] != true
                && g["name"]
                    .as_str()
                    .is_some_and(|n| people::fold(n) == folded)
        })
        .collect();
    match live_matches.as_slice() {
        [one] => Ok(Ok((*one).clone())),
        [] => {
            let has_archived = all_groups.iter().any(|g| {
                g["archived"] == true
                    && g["name"]
                        .as_str()
                        .is_some_and(|n| people::fold(n) == folded)
            });
            if has_archived {
                Ok(Err(Preview::Unavailable("inactive_group")))
            } else {
                Ok(Err(Preview::Unavailable("group_not_found")))
            }
        }
        many => {
            let choices = many
                .iter()
                .map(|g| {
                    format!(
                        "{} · {} ({} members, {} orders · {} 人 / {} 单)",
                        g["group_id"].as_str().unwrap_or_default(),
                        sanitize_short(g["name"].as_str().unwrap_or_default()),
                        g["members"].as_u64().unwrap_or(0),
                        g["orders"].as_u64().unwrap_or(0),
                        g["members"].as_u64().unwrap_or(0),
                        g["orders"].as_u64().unwrap_or(0),
                    )
                })
                .collect();
            Ok(Err(clarify(question, choices)?))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_seated_member(
    call: &Call<'_>,
    proj_name: &str,
    uid: &str,
    org_dir: &[Value],
    proj_dir: &[Value],
    group_roster: &BTreeMap<String, Value>,
    raw_sel: &str,
    ref_diffs: &mut Vec<Value>,
) -> PlanCheck<Value> {
    let trimmed = raw_sel.trim();
    if trimmed.is_empty() {
        return invalid("invalid_person_reference");
    }
    match assignment::select_for_turn(
        call.db,
        call.turn,
        proj_dir,
        trimmed,
        Some((proj_name, uid)),
    )? {
        Ok((person, diff)) => {
            let pid = field(&person, "id")?;
            let Some(roster_row) = group_roster.get(pid) else {
                return Ok(Err(Preview::Unavailable("person_not_in_project")));
            };
            if let Some(d) = diff {
                if !ref_diffs.iter().any(|x| x["id"] == d["id"]) {
                    ref_diffs.push(d);
                }
            }
            Ok(Ok(roster_row.clone()))
        }
        Err(Preview::Unavailable("person_not_found")) => {
            if let Ok((_org_p, _)) =
                assignment::select_for_turn(call.db, call.turn, org_dir, trimmed, None)?
            {
                return Ok(Err(Preview::Unavailable("person_not_in_project")));
            }
            Ok(Err(Preview::Unavailable("person_not_found")))
        }
        Err(stop) => Ok(Err(stop)),
    }
}

fn assignment_obj(member: &Value) -> Value {
    json!({
        "agent_id": member["agent_id"],
        "identity": member["identity"],
        "appointment": member["appointment"],
    })
}

fn member_brief(member: &Value) -> Value {
    json!({
        "id": member["agent_id"],
        "identity": member["identity"],
        "appointment": member["appointment"],
        "name": sanitize_short(member["display_name"].as_str().unwrap_or_default()),
        "role": member["role"],
        "mode": member["mode"],
    })
}

fn movement_for_leaving_member(
    member: &Value,
    leaving_gid: &str,
    group_names: &BTreeMap<String, String>,
) -> Value {
    let remaining: Vec<Value> = entries(&member["groups"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|g| *g != leaving_gid)
        .map(|g| {
            json!({
                "group_id": g,
                "name": group_names.get(g).cloned().unwrap_or_default(),
            })
        })
        .collect();
    let mut b = member_brief(member);
    if remaining.is_empty() {
        b["destination"] = json!("ungrouped");
    } else {
        b["destination"] = json!("other_groups");
        b["remaining_groups"] = json!(remaining);
    }
    b
}

fn movement_for_joining_member(
    member: &Value,
    joining_gid: Option<&str>,
    group_names: &BTreeMap<String, String>,
) -> Value {
    let prior: Vec<Value> = entries(&member["groups"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|g| Some(*g) != joining_gid)
        .map(|g| {
            json!({
                "group_id": g,
                "name": group_names.get(g).cloned().unwrap_or_default(),
            })
        })
        .collect();
    let mut b = member_brief(member);
    if prior.is_empty() {
        b["from"] = json!("ungrouped");
    } else {
        b["from"] = json!("existing_groups");
        b["existing_groups"] = json!(prior);
    }
    b
}

fn sanitize_linked_orders(
    raw_orders: &[Value],
    group_names: &BTreeMap<String, String>,
) -> Vec<Value> {
    raw_orders
        .iter()
        .take(32)
        .map(|o| {
            let gid = o["group_id"].as_str().unwrap_or("ungrouped");
            let gname = if gid == "ungrouped" {
                "ungrouped".to_owned()
            } else {
                group_names.get(gid).cloned().unwrap_or_default()
            };
            let collabs: Vec<Value> = entries(&o["collaborators"])
                .iter()
                .filter_map(Value::as_str)
                .map(|cg| {
                    json!({
                        "group_id": cg,
                        "name": group_names.get(cg).cloned().unwrap_or_default(),
                    })
                })
                .collect();
            json!({
                "id": o["order_id"],
                "outcome": sanitize_short(o["outcome"].as_str().unwrap_or_default()),
                "state": o["state"],
                "phase": o["phase"],
                "owner": if o["owner_verified"] == true { o["owner"].clone() } else { Value::Null },
                "group_id": gid,
                "group_name": gname,
                "collaborators": collabs,
            })
        })
        .collect()
}

fn resolve_target_order<'a>(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    b: &'a Board,
    raw_sel: &str,
) -> PlanCheck<&'a Order> {
    let trimmed = raw_sel.trim();
    if trimmed.is_empty() {
        return invalid("missing_order");
    }
    let bare = trimmed.trim_start_matches('#');
    if let Ok(idx) = b.index(trimmed).or_else(|_| b.index(bare)) {
        return Ok(Ok(&b.orders[idx]));
    }
    if let Some(ord) = order::parse_order_ordinal(trimmed) {
        let open_orders: Vec<&Order> = b
            .orders
            .iter()
            .filter(|o| !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
            .collect();
        if let Some(obs) = order::load_recent_observed_orders(call.db, call.turn, project, uid)? {
            if obs["ordinal_ambiguous"] == true {
                if open_orders.is_empty() {
                    return Ok(Err(Preview::Unavailable("order_not_found")));
                }
                let choices = open_orders
                    .iter()
                    .map(|o| format!("{} · {} ({})", o.id, sanitize_short(&o.outcome), o.state))
                    .collect();
                return Ok(Err(clarify(
                    "Order list was paged or multi-section; please confirm the exact work order · 工单列表曾翻页或含多个分段，请确认具体工单",
                    choices,
                )?));
            }
            let items = entries(&obs["items"]);
            let Some(item) = items
                .iter()
                .find(|row| row["ordinal"].as_u64() == Some(ord as u64))
            else {
                return Ok(Err(Preview::Unavailable("order_ordinal_out_of_range")));
            };
            let Some(oid) = item["order_id"].as_str() else {
                return Ok(Err(Preview::Unavailable("order_not_found")));
            };
            if let Ok(live_idx) = b.index(oid) {
                return Ok(Ok(&b.orders[live_idx]));
            }
            return Ok(Err(Preview::Unavailable("order_not_found")));
        }
        if open_orders.is_empty() {
            return Ok(Err(Preview::Unavailable("order_not_found")));
        }
        let choices = open_orders
            .iter()
            .map(|o| format!("{} · {} ({})", o.id, sanitize_short(&o.outcome), o.state))
            .collect();
        return Ok(Err(clarify(
            "Order list has not been shown yet; please confirm the exact work order · 尚未展示工单列表，请确认要归组的具体工单",
            choices,
        )?));
    }
    let needle = people::fold(trimmed);
    let exact_open: Vec<&Order> = b
        .orders
        .iter()
        .filter(|o| {
            !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                && people::fold(&o.outcome) == needle
        })
        .collect();
    let exact_all: Vec<&Order> = if !exact_open.is_empty() {
        exact_open
    } else {
        b.orders
            .iter()
            .filter(|o| people::fold(&o.outcome) == needle)
            .collect()
    };
    match exact_all.as_slice() {
        [one] => return Ok(Ok(*one)),
        many if many.len() > 1 => {
            let choices = many
                .iter()
                .map(|o| format!("{} · {} ({})", o.id, sanitize_short(&o.outcome), o.state))
                .collect();
            return Ok(Err(clarify(
                "Which work order? · 请选择要归组的工单",
                choices,
            )?));
        }
        _ => {}
    }
    for tok in trimmed.split(|c: char| {
        c.is_whitespace() || matches!(c, '·' | '(' | ')' | '[' | ']' | '（' | '）' | ',' | '，')
    }) {
        let t = tok.trim().trim_start_matches('#');
        if !t.is_empty() {
            if let Ok(idx) = b.index(t) {
                return Ok(Ok(&b.orders[idx]));
            }
        }
    }
    let matches: Vec<&Order> = b
        .orders
        .iter()
        .filter(|o| {
            !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                && (people::fold(&o.outcome).contains(&needle)
                    || people::fold(&o.id).contains(&needle))
        })
        .collect();
    match matches.as_slice() {
        [one] => Ok(Ok(*one)),
        [] => Ok(Err(Preview::Unavailable("order_not_found"))),
        many => {
            let choices = many
                .iter()
                .map(|o| format!("{} · {} ({})", o.id, sanitize_short(&o.outcome), o.state))
                .collect();
            Ok(Err(clarify(
                "Which work order? · 请选择要归组的工单",
                choices,
            )?))
        }
    }
}

pub(super) fn preview(call: &Call<'_>, _env: &Value, prior: &Value) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    models::check_fields(a, ALLOWED_FIELDS)?;
    let action = field(a, "action")?;
    let is_executing = prior["state"] == "executing" && prior["decision"]["decision"] == "approve";
    let prior_effect = prior["id"]
        .as_str()
        .map(|_| &prior["effect"])
        .filter(|e| e["kind"] == "group_plan");
    let prior_input = &prior["input"];
    let same_arg = |key: &str| -> bool { is_executing || a.get(key) == prior_input.get(key) };
    let lookup_pinned_list_entry =
        |input_key: &str, pin_key: &str, raw_item: &str| -> Option<String> {
            let pe = prior_effect?;
            let old_inputs = prior_input[input_key].as_array()?;
            let old_pins = pe["pinned"][pin_key].as_array()?;
            old_inputs.iter().zip(old_pins.iter()).find_map(|(oi, op)| {
                (oi.as_str() == Some(raw_item))
                    .then(|| op.as_str().map(str::to_owned))
                    .flatten()
            })
        };

    let target = if let Some(pe) = prior_effect.filter(|_| same_arg("project")) {
        let p_proj = field(&pe["target"], "project")?;
        let p_uid = field(&pe["target"], "instance")?;
        if lookup::project_ref(db, p_proj, p_uid).is_err() {
            return Ok(Preview::Unavailable("stale_project_instance"));
        }
        json!({"project": p_proj, "instance": p_uid})
    } else {
        match resolve_target_project(call)? {
            Ok(t) => t,
            Err(stop) => return Ok(stop),
        }
    };
    let proj_name = field(&target, "project")?.to_owned();
    let uid = field(&target, "instance")?.to_owned();
    let p = Store::query_project(db, &proj_name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if !matches!(p.status.as_str(), "active" | "paused") {
        return Ok(Preview::Unavailable("project_not_active"));
    }
    if migration_pending(db, &proj_name)? {
        return Ok(Preview::Unavailable("migration_paused"));
    }
    let b = Board::load(db, &p)?;
    let list = groups::query(
        db,
        &json!({
            "action": "groups.list",
            "project": proj_name,
            "instance": uid,
        }),
    )?;
    let all_groups = entries(&list["groups"]).to_vec();
    let ungrouped_summary = list["ungrouped"].clone();
    let group_names: BTreeMap<String, String> = all_groups
        .iter()
        .filter_map(|g| {
            Some((
                g["group_id"].as_str()?.to_owned(),
                sanitize_short(g["name"].as_str().unwrap_or_default()),
            ))
        })
        .collect();
    let group_roster: BTreeMap<String, Value> = entries(&list["roster"])
        .iter()
        .filter_map(|m| Some((m["agent_id"].as_str()?.to_owned(), m.clone())))
        .collect();
    let proj_dir = if b.enabled {
        assignment::roster(db, Some(&b))?
    } else {
        assignment::resident_roster(db, &p)?
    };
    let org_dir = assignment::roster(db, None)?;
    let mut ref_diffs = Vec::new();

    let contact_brief = |cid: Option<&str>| -> Value {
        match cid.and_then(|id| group_roster.get(id)) {
            Some(m) => member_brief(m),
            None => Value::Null,
        }
    };

    let (raw_plan, mut plan_meta) = match action {
        "create" => {
            only_fields(
                a,
                &["action", "project", "name", "members", "contact"],
                "unexpected_group_create_field",
            )?;
            let raw_name = a
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Request("missing_group_name".into()))?;
            let clean_name = raw_name.trim();
            if !valid_group_name(clean_name) {
                return Ok(Preview::Unavailable("invalid_group_name"));
            }
            let mut resolved_members = Vec::new();
            let mut pinned_member_idents = Vec::new();
            let mut seen = BTreeSet::new();
            if let Some(m_val) = a.get("members").filter(|v| !v.is_null()) {
                let arr = m_val
                    .as_array()
                    .filter(|l| l.len() <= 64)
                    .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                for item in arr {
                    let raw_item = item
                        .as_str()
                        .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                    let pinned_ident = lookup_pinned_list_entry("members", "members", raw_item);
                    let sel = pinned_ident.as_deref().unwrap_or(raw_item);
                    let m = match resolve_seated_member(
                        call,
                        &proj_name,
                        &uid,
                        &org_dir,
                        &proj_dir,
                        &group_roster,
                        sel,
                        &mut ref_diffs,
                    )? {
                        Ok(v) => v,
                        Err(stop) => return Ok(stop),
                    };
                    let aid = field(&m, "agent_id")?.to_owned();
                    if !seen.insert(aid) {
                        return Ok(Preview::Unavailable("duplicate_group_member"));
                    }
                    pinned_member_idents.push(field(&m, "identity")?.to_owned());
                    resolved_members.push(m);
                }
            }
            let mut pinned_contact_ident: Option<String> = None;
            let contact_id = if let Some(c_sel) = opt_trimmed(a, "contact", "invalid_contact")? {
                if matches!(people::fold(c_sel).as_str(), "none" | "clear" | "无") {
                    None
                } else {
                    let eff_c_sel = prior_effect
                        .filter(|_| same_arg("contact"))
                        .and_then(|pe| pe["pinned"]["contact"].as_str())
                        .unwrap_or(c_sel);
                    let cm = match resolve_seated_member(
                        call,
                        &proj_name,
                        &uid,
                        &org_dir,
                        &proj_dir,
                        &group_roster,
                        eff_c_sel,
                        &mut ref_diffs,
                    )? {
                        Ok(v) => v,
                        Err(stop) => return Ok(stop),
                    };
                    let cid = field(&cm, "agent_id")?.to_owned();
                    if !seen.contains(&cid) {
                        return Ok(Preview::Unavailable("group_contact_must_be_a_member"));
                    }
                    pinned_contact_ident = Some(field(&cm, "identity")?.to_owned());
                    Some(cid)
                }
            } else {
                None
            };
            let same_name_live = all_groups
                .iter()
                .filter(|g| {
                    g["archived"] != true
                        && g["name"]
                            .as_str()
                            .is_some_and(|n| people::fold(n) == people::fold(clean_name))
                })
                .count();
            let assignments: Vec<Value> = resolved_members.iter().map(assignment_obj).collect();
            let added_movements: Vec<Value> = resolved_members
                .iter()
                .map(|m| movement_for_joining_member(m, None, &group_names))
                .collect();
            let raw = json!({
                "kind": "create",
                "name": clean_name,
                "members": assignments,
                "contact": contact_id,
            });
            let meta = json!({
                "group": {
                    "group_id": Value::Null,
                    "name": sanitize_short(clean_name),
                    "name_digest": sha256_hex(clean_name),
                    "create": true,
                    "same_name_existing_count": same_name_live,
                },
                "pinned": {
                    "members": pinned_member_idents,
                    "contact": pinned_contact_ident,
                },
                "member_movements": {
                    "added": added_movements,
                    "removed": [],
                    "final_count": resolved_members.len(),
                },
                "contact_summary": {
                    "before": Value::Null,
                    "after": contact_brief(contact_id.as_deref()),
                    "eligible": true,
                },
            });
            (raw, meta)
        }

        "rename" => {
            only_fields(
                a,
                &["action", "project", "group", "name"],
                "unexpected_group_rename_field",
            )?;
            let g_sel = opt_trimmed(a, "group", "missing_group")?
                .ok_or_else(|| Error::Request("missing_group".into()))?;
            let raw_name = a
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Request("missing_group_name".into()))?;
            let clean_name = raw_name.trim();
            if !valid_group_name(clean_name) {
                return Ok(Preview::Unavailable("invalid_group_name"));
            }
            let eff_g_sel = prior_effect
                .filter(|_| same_arg("group") && same_arg("action"))
                .and_then(|pe| pe["group"]["group_id"].as_str())
                .unwrap_or(g_sel);
            let grp = match resolve_live_group(
                &all_groups,
                &ungrouped_summary,
                eff_g_sel,
                false,
                "Which group to rename? · 存在同名小组，请选择要改名的小组",
            )? {
                Ok(g) => g,
                Err(stop) => return Ok(stop),
            };
            let gid = field(&grp, "group_id")?.to_owned();
            let old_name = grp["name"].as_str().unwrap_or_default().to_owned();
            if old_name == clean_name {
                return Ok(Preview::Unavailable("group_name_unchanged"));
            }
            let same_name_live = all_groups
                .iter()
                .filter(|g| {
                    g["archived"] != true
                        && g["group_id"].as_str() != Some(gid.as_str())
                        && g["name"]
                            .as_str()
                            .is_some_and(|n| people::fold(n) == people::fold(clean_name))
                })
                .count();
            let safe_new_name = sanitize_short(clean_name);
            let raw = json!({
                "kind": "rename",
                "group_id": gid,
                "name": clean_name,
            });
            let meta = json!({
                "group": {
                    "group_id": gid,
                    "before_name": sanitize_short(&old_name),
                    "name": safe_new_name,
                    "name_digest": sha256_hex(clean_name),
                    "version": grp["version"],
                    "members_count": grp["members"],
                    "orders_count": grp["orders"],
                    "same_name_existing_count": same_name_live,
                },
                "after_name": safe_new_name,
                "contact_summary": {
                    "before": contact_brief(grp["contact"].as_str()),
                    "after": contact_brief(grp["contact"].as_str()),
                    "eligible": true,
                },
            });
            (raw, meta)
        }

        "archive" => {
            only_fields(
                a,
                &["action", "project", "group"],
                "unexpected_group_archive_field",
            )?;
            let g_sel = opt_trimmed(a, "group", "missing_group")?
                .ok_or_else(|| Error::Request("missing_group".into()))?;
            let eff_g_sel = prior_effect
                .filter(|_| same_arg("group") && same_arg("action"))
                .and_then(|pe| pe["group"]["group_id"].as_str())
                .unwrap_or(g_sel);
            let grp = match resolve_live_group(
                &all_groups,
                &ungrouped_summary,
                eff_g_sel,
                false,
                "Which group to archive? · 存在同名小组，请选择要归档的小组",
            )? {
                Ok(g) => g,
                Err(stop) => return Ok(stop),
            };
            let gid = field(&grp, "group_id")?.to_owned();
            let detail = groups::query(
                db,
                &json!({
                    "action": "groups.detail",
                    "project": proj_name,
                    "instance": uid,
                    "group_id": gid,
                }),
            )?;
            let removed_movements: Vec<Value> = entries(&detail["members"])
                .iter()
                .filter_map(|m| m["agent_id"].as_str())
                .filter_map(|aid| group_roster.get(aid))
                .map(|m| movement_for_leaving_member(m, &gid, &group_names))
                .collect();
            let raw_gname = grp["name"].as_str().unwrap_or_default();
            let raw = json!({
                "kind": "archive",
                "group_id": gid,
            });
            let meta = json!({
                "group": {
                    "group_id": gid,
                    "name": sanitize_short(raw_gname),
                    "name_digest": sha256_hex(raw_gname),
                    "version": grp["version"],
                    "members_count": grp["members"],
                    "orders_count": grp["orders"],
                },
                "member_movements": {
                    "added": [],
                    "removed": removed_movements,
                    "final_count": 0,
                },
                "contact_summary": {
                    "before": contact_brief(grp["contact"].as_str()),
                    "after": Value::Null,
                    "cleared_on_archive": grp["contact"].is_string(),
                },
            });
            (raw, meta)
        }

        "members" => {
            only_fields(
                a,
                &[
                    "action",
                    "project",
                    "group",
                    "members",
                    "add_members",
                    "remove_members",
                    "contact",
                    "clear_contact",
                ],
                "unexpected_group_members_field",
            )?;
            let has_full = a.get("members").is_some_and(|v| !v.is_null());
            let has_add = a.get("add_members").is_some_and(|v| !v.is_null());
            let has_rem = a.get("remove_members").is_some_and(|v| !v.is_null());
            let clear_c = opt_bool(a, "clear_contact", "invalid_flag")?.unwrap_or(false);
            let has_contact = a.get("contact").is_some_and(|v| !v.is_null());
            if has_full && (has_add || has_rem) {
                return invalid("conflicting_group_members_mode");
            }
            if clear_c && has_contact {
                return invalid("conflicting_group_contact_mode");
            }
            if !has_full && !has_add && !has_rem && !clear_c && !has_contact {
                return invalid("members_or_contact_required");
            }
            let g_sel = opt_trimmed(a, "group", "missing_group")?
                .ok_or_else(|| Error::Request("missing_group".into()))?;
            let eff_g_sel = prior_effect
                .filter(|_| same_arg("group") && same_arg("action"))
                .and_then(|pe| pe["group"]["group_id"].as_str())
                .unwrap_or(g_sel);
            let grp = match resolve_live_group(
                &all_groups,
                &ungrouped_summary,
                eff_g_sel,
                false,
                "Which group to update? · 存在同名小组，请选择要调整成员的小组",
            )? {
                Ok(g) => g,
                Err(stop) => return Ok(stop),
            };
            let gid = field(&grp, "group_id")?.to_owned();
            let detail = groups::query(
                db,
                &json!({
                    "action": "groups.detail",
                    "project": proj_name,
                    "instance": uid,
                    "group_id": gid,
                }),
            )?;
            let current_ids: BTreeSet<String> = entries(&detail["members"])
                .iter()
                .filter_map(|m| m["agent_id"].as_str().map(str::to_owned))
                .collect();

            let mut final_ids: Vec<String> = Vec::new();
            let mut final_set: BTreeSet<String> = BTreeSet::new();
            let mut pinned_full = Vec::new();
            let mut pinned_rem = Vec::new();
            let mut pinned_add = Vec::new();
            if has_full {
                let arr = a["members"]
                    .as_array()
                    .filter(|l| l.len() <= 64)
                    .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                for item in arr {
                    let raw_item = item
                        .as_str()
                        .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                    let pinned_ident = lookup_pinned_list_entry("members", "members", raw_item);
                    let sel = pinned_ident.as_deref().unwrap_or(raw_item);
                    let m = match resolve_seated_member(
                        call,
                        &proj_name,
                        &uid,
                        &org_dir,
                        &proj_dir,
                        &group_roster,
                        sel,
                        &mut ref_diffs,
                    )? {
                        Ok(v) => v,
                        Err(stop) => return Ok(stop),
                    };
                    let aid = field(&m, "agent_id")?.to_owned();
                    if !final_set.insert(aid.clone()) {
                        return Ok(Preview::Unavailable("duplicate_group_member"));
                    }
                    pinned_full.push(field(&m, "identity")?.to_owned());
                    final_ids.push(aid);
                }
            } else {
                for aid in &current_ids {
                    final_set.insert(aid.clone());
                    final_ids.push(aid.clone());
                }
                if has_rem {
                    let arr = a["remove_members"]
                        .as_array()
                        .filter(|l| !l.is_empty() && l.len() <= 64)
                        .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                    let mut rem_set = BTreeSet::new();
                    for item in arr {
                        let raw_item = item
                            .as_str()
                            .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                        let pinned_ident =
                            lookup_pinned_list_entry("remove_members", "remove_members", raw_item);
                        let sel = pinned_ident.as_deref().unwrap_or(raw_item);
                        let m = match resolve_seated_member(
                            call,
                            &proj_name,
                            &uid,
                            &org_dir,
                            &proj_dir,
                            &group_roster,
                            sel,
                            &mut ref_diffs,
                        )? {
                            Ok(v) => v,
                            Err(stop) => return Ok(stop),
                        };
                        let aid = field(&m, "agent_id")?.to_owned();
                        if !current_ids.contains(&aid) {
                            return Ok(Preview::Unavailable("member_not_in_group"));
                        }
                        pinned_rem.push(field(&m, "identity")?.to_owned());
                        rem_set.insert(aid);
                    }
                    final_ids.retain(|id| !rem_set.contains(id));
                    final_set.retain(|id| !rem_set.contains(id));
                }
                if has_add {
                    let arr = a["add_members"]
                        .as_array()
                        .filter(|l| !l.is_empty() && l.len() <= 64)
                        .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                    for item in arr {
                        let raw_item = item
                            .as_str()
                            .ok_or_else(|| Error::Request("invalid_group_members".into()))?;
                        let pinned_ident =
                            lookup_pinned_list_entry("add_members", "add_members", raw_item);
                        let sel = pinned_ident.as_deref().unwrap_or(raw_item);
                        let m = match resolve_seated_member(
                            call,
                            &proj_name,
                            &uid,
                            &org_dir,
                            &proj_dir,
                            &group_roster,
                            sel,
                            &mut ref_diffs,
                        )? {
                            Ok(v) => v,
                            Err(stop) => return Ok(stop),
                        };
                        let aid = field(&m, "agent_id")?.to_owned();
                        pinned_add.push(field(&m, "identity")?.to_owned());
                        if final_set.insert(aid.clone()) {
                            final_ids.push(aid);
                        }
                    }
                }
            }

            let old_contact = grp["contact"].as_str().map(str::to_owned);
            let mut cleared_because_removed = false;
            let mut pinned_contact_ident: Option<String> = None;
            let next_contact = if clear_c {
                None
            } else if let Some(c_sel) = opt_trimmed(a, "contact", "invalid_contact")? {
                if matches!(people::fold(c_sel).as_str(), "none" | "clear" | "无") {
                    None
                } else {
                    let eff_c_sel = prior_effect
                        .filter(|_| same_arg("contact"))
                        .and_then(|pe| pe["pinned"]["contact"].as_str())
                        .unwrap_or(c_sel);
                    let cm = match resolve_seated_member(
                        call,
                        &proj_name,
                        &uid,
                        &org_dir,
                        &proj_dir,
                        &group_roster,
                        eff_c_sel,
                        &mut ref_diffs,
                    )? {
                        Ok(v) => v,
                        Err(stop) => return Ok(stop),
                    };
                    let cid = field(&cm, "agent_id")?.to_owned();
                    if !final_set.contains(&cid) {
                        return Ok(Preview::Unavailable("group_contact_must_be_a_member"));
                    }
                    pinned_contact_ident = Some(field(&cm, "identity")?.to_owned());
                    Some(cid)
                }
            } else if let Some(ref prev_c) = old_contact {
                if final_set.contains(prev_c) {
                    Some(prev_c.clone())
                } else {
                    cleared_because_removed = true;
                    None
                }
            } else {
                None
            };

            if final_set == current_ids && next_contact == old_contact {
                return Ok(Preview::Unavailable("group_members_unchanged"));
            }

            let assignments: Vec<Value> = final_ids
                .iter()
                .filter_map(|id| group_roster.get(id))
                .map(assignment_obj)
                .collect();
            let added_movements: Vec<Value> = final_ids
                .iter()
                .filter(|id| !current_ids.contains(*id))
                .filter_map(|id| group_roster.get(id))
                .map(|m| movement_for_joining_member(m, Some(&gid), &group_names))
                .collect();
            let removed_movements: Vec<Value> = current_ids
                .iter()
                .filter(|id| !final_set.contains(*id))
                .filter_map(|id| group_roster.get(id))
                .map(|m| movement_for_leaving_member(m, &gid, &group_names))
                .collect();

            let raw_gname = grp["name"].as_str().unwrap_or_default();
            let raw = json!({
                "kind": "members",
                "group_id": gid,
                "members": assignments,
                "contact": next_contact,
            });
            let meta = json!({
                "group": {
                    "group_id": gid,
                    "name": sanitize_short(raw_gname),
                    "name_digest": sha256_hex(raw_gname),
                    "version": grp["version"],
                    "before_members_count": current_ids.len(),
                    "after_members_count": final_ids.len(),
                },
                "pinned": {
                    "members": pinned_full,
                    "remove_members": pinned_rem,
                    "add_members": pinned_add,
                    "contact": pinned_contact_ident,
                },
                "member_movements": {
                    "added": added_movements,
                    "removed": removed_movements,
                    "final_count": final_ids.len(),
                },
                "contact_summary": {
                    "before": contact_brief(old_contact.as_deref()),
                    "after": contact_brief(next_contact.as_deref()),
                    "eligible": true,
                    "cleared_because_removed": cleared_because_removed,
                },
            });
            (raw, meta)
        }

        "move" => {
            only_fields(
                a,
                &["action", "project", "from_group", "group", "member"],
                "unexpected_group_move_field",
            )?;
            let from_sel = opt_trimmed(a, "from_group", "missing_from_group")?
                .ok_or_else(|| Error::Request("missing_from_group".into()))?;
            let to_sel = opt_trimmed(a, "group", "missing_group")?
                .ok_or_else(|| Error::Request("missing_group".into()))?;
            let mem_sel = opt_trimmed(a, "member", "missing_member")?
                .ok_or_else(|| Error::Request("missing_member".into()))?;
            let eff_from_sel = prior_effect
                .filter(|_| same_arg("from_group") && same_arg("action"))
                .and_then(|pe| pe["from_group"]["group_id"].as_str())
                .unwrap_or(from_sel);
            let eff_to_sel = prior_effect
                .filter(|_| same_arg("group") && same_arg("action"))
                .and_then(|pe| pe["group"]["group_id"].as_str())
                .unwrap_or(to_sel);
            let eff_mem_sel = prior_effect
                .filter(|_| same_arg("member") && same_arg("action"))
                .and_then(|pe| pe["moved_member"]["identity"].as_str())
                .unwrap_or(mem_sel);
            let from_grp = match resolve_live_group(
                &all_groups,
                &ungrouped_summary,
                eff_from_sel,
                false,
                "Move from which group? · 存在同名来源小组，请选择转出小组",
            )? {
                Ok(g) => g,
                Err(stop) => return Ok(stop),
            };
            let to_grp = match resolve_live_group(
                &all_groups,
                &ungrouped_summary,
                eff_to_sel,
                false,
                "Move into which group? · 存在同名目标小组，请选择转入小组",
            )? {
                Ok(g) => g,
                Err(stop) => return Ok(stop),
            };
            let from_gid = field(&from_grp, "group_id")?.to_owned();
            let to_gid = field(&to_grp, "group_id")?.to_owned();
            if from_gid == to_gid {
                return Ok(Preview::Unavailable("group_move_same_group"));
            }
            let m = match resolve_seated_member(
                call,
                &proj_name,
                &uid,
                &org_dir,
                &proj_dir,
                &group_roster,
                eff_mem_sel,
                &mut ref_diffs,
            )? {
                Ok(v) => v,
                Err(stop) => return Ok(stop),
            };
            let aid = field(&m, "agent_id")?.to_owned();
            let member_groups: BTreeSet<&str> = entries(&m["groups"])
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if !member_groups.contains(from_gid.as_str()) {
                return Ok(Preview::Unavailable("member_not_in_source_group"));
            }
            if member_groups.contains(to_gid.as_str()) {
                return Ok(Preview::Unavailable("member_already_in_target_group"));
            }
            let was_source_contact = from_grp["contact"].as_str() == Some(aid.as_str());
            let raw_to_name = to_grp["name"].as_str().unwrap_or_default();
            let raw = json!({
                "kind": "move",
                "from": from_gid,
                "group_id": to_gid,
                "member": assignment_obj(&m),
            });
            let meta = json!({
                "from_group": {
                    "group_id": from_gid,
                    "name": sanitize_short(from_grp["name"].as_str().unwrap_or_default()),
                    "version": from_grp["version"],
                    "was_contact": was_source_contact,
                },
                "group": {
                    "group_id": to_gid,
                    "name": sanitize_short(raw_to_name),
                    "name_digest": sha256_hex(raw_to_name),
                    "version": to_grp["version"],
                },
                "moved_member": member_brief(&m),
                "contact_summary": {
                    "source_contact_cleared": was_source_contact,
                    "target_contact": contact_brief(to_grp["contact"].as_str()),
                },
            });
            (raw, meta)
        }

        "assign" => {
            only_fields(
                a,
                &["action", "project", "group", "order", "collaborators"],
                "unexpected_group_assign_field",
            )?;
            let ord_sel = opt_trimmed(a, "order", "missing_order")?
                .ok_or_else(|| Error::Request("missing_order".into()))?;
            let g_sel = opt_trimmed(a, "group", "missing_group")?
                .ok_or_else(|| Error::Request("missing_group".into()))?;
            let eff_ord_sel = prior_effect
                .filter(|_| same_arg("order") && same_arg("action"))
                .and_then(|pe| pe["work_order"]["id"].as_str())
                .unwrap_or(ord_sel);
            let eff_g_sel = prior_effect
                .filter(|_| same_arg("group") && same_arg("action"))
                .and_then(|pe| pe["group"]["group_id"].as_str())
                .unwrap_or(g_sel);
            let ord = match resolve_target_order(call, &proj_name, &uid, &b, eff_ord_sel)? {
                Ok(o) => o,
                Err(stop) => return Ok(stop),
            };
            if matches!(ord.state.as_str(), "ACCEPTED" | "CANCELLED") {
                return Ok(Preview::Unavailable("group_order_closed"));
            }
            let primary_grp = match resolve_live_group(
                &all_groups,
                &ungrouped_summary,
                eff_g_sel,
                true,
                "Assign to which primary group? · 存在同名小组，请选择主归属小组",
            )? {
                Ok(g) => g,
                Err(stop) => return Ok(stop),
            };
            let primary_gid = field(&primary_grp, "group_id")?.to_owned();
            let mut collab_gids: Vec<String> = Vec::new();
            let mut collab_meta: Vec<Value> = Vec::new();
            let mut seen_groups: BTreeSet<String> = BTreeSet::from([primary_gid.clone()]);
            let prior_collab_pairs: Option<Vec<(&str, &str)>> =
                prior_effect.filter(|_| same_arg("action")).and_then(|pe| {
                    let old_in = prior_input["collaborators"].as_array()?;
                    let old_gids = pe["raw_plan"]["collaborators"].as_array()?;
                    Some(
                        old_in
                            .iter()
                            .zip(old_gids.iter())
                            .filter_map(|(oi, og)| Some((oi.as_str()?, og.as_str()?)))
                            .collect(),
                    )
                });
            if let Some(c_val) = a.get("collaborators").filter(|v| !v.is_null()) {
                let arr = c_val
                    .as_array()
                    .filter(|l| l.len() <= 32)
                    .ok_or_else(|| Error::Request("invalid_collaborators".into()))?;
                for item in arr {
                    let raw_c_sel = item
                        .as_str()
                        .ok_or_else(|| Error::Request("invalid_collaborators".into()))?;
                    let c_sel = prior_collab_pairs
                        .as_ref()
                        .and_then(|pairs| {
                            pairs
                                .iter()
                                .find_map(|(oi, og)| (*oi == raw_c_sel).then_some(*og))
                        })
                        .unwrap_or(raw_c_sel);
                    let cg = match resolve_live_group(
                        &all_groups,
                        &ungrouped_summary,
                        c_sel,
                        false,
                        "Which collaborating group? · 存在同名协作小组，请选择",
                    )? {
                        Ok(g) => g,
                        Err(stop) => return Ok(stop),
                    };
                    let cgid = field(&cg, "group_id")?.to_owned();
                    if !seen_groups.insert(cgid.clone()) {
                        return Ok(Preview::Unavailable("duplicate_order_group"));
                    }
                    collab_gids.push(cgid.clone());
                    collab_meta.push(json!({
                        "group_id": cgid,
                        "name": sanitize_short(cg["name"].as_str().unwrap_or_default()),
                        "version": cg["version"],
                    }));
                }
            }
            let list_with_order = groups::query(
                db,
                &json!({
                    "action": "groups.list",
                    "project": proj_name,
                    "instance": uid,
                    "order_id": ord.id,
                }),
            )?;
            let before_gid = list_with_order["owner_group_id"]
                .as_str()
                .unwrap_or("ungrouped")
                .to_owned();
            let before_collabs: Vec<String> = if before_gid == "ungrouped" {
                db.query_row(
                    "SELECT collaborators FROM work_group_orders WHERE uid=?1 AND order_id=?2 AND ended_ms IS NULL",
                    params![uid, ord.id],
                    |r| stored_json(r.get(0)?),
                )
                .optional()?
                .and_then(|v| {
                    v.as_array().map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                })
                .unwrap_or_default()
            } else {
                let det = groups::query(
                    db,
                    &json!({
                        "action": "groups.detail",
                        "project": proj_name,
                        "instance": uid,
                        "group_id": before_gid,
                    }),
                )?;
                entries(&det["orders"])
                    .iter()
                    .find(|o| o["order_id"].as_str() == Some(ord.id.as_str()))
                    .map(|o| {
                        entries(&o["collaborators"])
                            .iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            if before_gid == primary_gid && before_collabs == collab_gids {
                return Ok(Preview::Unavailable("group_assignment_unchanged"));
            }
            let before_gname = if before_gid == "ungrouped" {
                "ungrouped".to_owned()
            } else {
                group_names.get(&before_gid).cloned().unwrap_or_default()
            };
            let (after_gname, after_gname_digest) = if primary_gid == "ungrouped" {
                ("ungrouped".to_owned(), sha256_hex("ungrouped"))
            } else {
                let raw_p_name = primary_grp["name"].as_str().unwrap_or_default();
                (sanitize_short(raw_p_name), sha256_hex(raw_p_name))
            };
            let before_collab_meta: Vec<Value> = before_collabs
                .iter()
                .map(|cg| {
                    json!({
                        "group_id": cg,
                        "name": group_names.get(cg).cloned().unwrap_or_default(),
                    })
                })
                .collect();
            let raw = json!({
                "kind": "assign",
                "group_id": primary_gid,
                "order_id": ord.id,
                "collaborators": collab_gids,
            });
            let meta = json!({
                "group": {
                    "group_id": primary_gid,
                    "name": after_gname,
                    "name_digest": after_gname_digest,
                    "version": primary_grp["version"],
                },
                "work_order": {
                    "id": ord.id,
                    "version": ord.version,
                    "state": ord.state,
                    "outcome": sanitize_short(&ord.outcome),
                    "before_group_id": before_gid,
                    "before_group_name": before_gname,
                    "before_collaborators": before_collab_meta,
                },
                "collaborators": collab_meta,
            });
            (raw, meta)
        }

        _ => return invalid("invalid_group_action"),
    };

    let preview_out = match groups::preview(
        db,
        &json!({
            "action": "groups.preview",
            "project": proj_name,
            "instance": uid,
            "version": list["version"],
            "plan": raw_plan,
        }),
    ) {
        Ok(out) => out,
        Err(e) => {
            return match e.code() {
                "invalid_group_name" => Ok(Preview::Unavailable("invalid_group_name")),
                "duplicate_group_member" => Ok(Preview::Unavailable("duplicate_group_member")),
                "group_contact_must_be_a_member" => {
                    Ok(Preview::Unavailable("group_contact_must_be_a_member"))
                }
                "inactive_group" => Ok(Preview::Unavailable("inactive_group")),
                "group_not_found" => Ok(Preview::Unavailable("group_not_found")),
                "stale_group_appointment" => Ok(Preview::Unavailable("stale_group_appointment")),
                "invalid_group_move" => Ok(Preview::Unavailable("invalid_group_move")),
                "group_order_closed" => Ok(Preview::Unavailable("group_order_closed")),
                "group_assignment_unchanged" => {
                    Ok(Preview::Unavailable("group_assignment_unchanged"))
                }
                "duplicate_order_group" => Ok(Preview::Unavailable("duplicate_order_group")),
                "project_not_active" => Ok(Preview::Unavailable("project_not_active")),
                _ => Err(e),
            }
        }
    };

    let linked_orders = sanitize_linked_orders(entries(&preview_out["unfinished"]), &group_names);
    let affected_people: Vec<Value> = entries(&preview_out["affected"])
        .iter()
        .map(member_brief)
        .collect();

    plan_meta["kind"] = json!("group_plan");
    plan_meta["action"] = json!(action);
    plan_meta["target"] = json!({
        "project": proj_name,
        "instance": uid,
        "status": p.status,
        "version": b.version,
    });
    plan_meta["group_version"] = list["version"].clone();
    plan_meta["group_review_id"] = preview_out["review_id"].clone();
    plan_meta["raw_plan"] = raw_plan;
    plan_meta["affected_people"] = json!(affected_people);
    plan_meta["involved_groups"] = preview_out["groups"].clone();
    plan_meta["linked_orders"] = json!(linked_orders);
    plan_meta["linked_orders_total"] = json!(entries(&preview_out["unfinished"]).len());
    plan_meta["execution_impact"] = json!({
        "may_trigger_paid_runs": false,
    });
    if !ref_diffs.is_empty() {
        plan_meta["reference_diffs"] = json!(ref_diffs);
    }

    Ok(Preview::Plan(plan_meta))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, _req: &Value) -> Result<ControlOutcome> {
    let id = field(r, "id")?;
    if let Some(saved) = step(tx, id, "group_plan")? {
        return Ok(ControlOutcome::plain(saved));
    }
    let e = &r["effect"];
    let action = field(e, "action")?;
    let proj = field(&e["target"], "project")?;
    let uid = field(&e["target"], "instance")?;
    let req_key = format!("chat-{id}-group");
    let apply_req = json!({
        "action": "groups.apply",
        "project": proj,
        "instance": uid,
        "version": e["group_version"],
        "plan": e["raw_plan"],
        "review_id": e["group_review_id"],
        "request_id": req_key,
    });
    let mut outcome = groups::handle(tx, &apply_req)?;
    let gid = field(&outcome.value, "group_id")?.to_owned();
    let new_group_ver = outcome.value["version"].clone();
    let group_name = e["group"]["name"].clone();
    let mut step_val = json!({
        "kind": "group_plan",
        "action": action,
        "project": proj,
        "instance": uid,
        "group_id": gid,
        "group_name": group_name,
        "group_name_digest": e["group"]["name_digest"],
        "before_group_version": e["group_version"],
        "group_version": new_group_ver,
        "board_version": e["target"]["version"],
        "request_id": req_key,
        "review_id": e["group_review_id"],
    });
    if e["from_group"].is_object() {
        step_val["from_group_id"] = e["from_group"]["group_id"].clone();
        step_val["from_group_name"] = e["from_group"]["name"].clone();
    }
    if e["moved_member"].is_object() {
        step_val["member"] = e["moved_member"]["id"].clone();
        step_val["member_name"] = e["moved_member"]["name"].clone();
    }
    if e["work_order"].is_object() {
        step_val["order_id"] = e["work_order"]["id"].clone();
        step_val["collaborators"] = e["raw_plan"]["collaborators"].clone();
    }
    if e["member_movements"].is_object() {
        step_val["final_members_count"] = e["member_movements"]["final_count"].clone();
    }
    if e["contact_summary"]["after"].is_object() {
        step_val["contact"] = e["contact_summary"]["after"]["id"].clone();
    } else {
        step_val["contact"] = Value::Null;
    }
    register(tx, id, "group_plan", &step_val)?;
    outcome.value = step_val;
    Ok(outcome)
}
