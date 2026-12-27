//! M68 E4 (`O35`, `O49`): User-specified recipient outbound message plan tool
//! (`chat_message`), strictly separated from verified leader inquiry (`chat_inquiry`),
//! formal WAITING work-order answers (`O08`), project human-question answers (`O09`),
//! and meeting decisions (`O36`).
//!
//! - `audience="direct"` (default): sends a reviewed message from user `"0"` (`human:0`)
//!   to 1..=16 explicitly specified legal recipients (person, project leader role, or
//!   active general manager role; never `"0"` self or own secretary), with optional
//!   verified work-order reference and optional one-shot paid reply grant (`immediate=true`
//!   for a single runnable recipient seat without creating standing `/dm` policies).
//!   Never reads or exposes any 1-on-1 `/dm` inbox or reply text (`O49`).
//! - `audience="project"`: sends a reviewed message from user `"0"` to the shared
//!   project channel of an active/paused resident project (`Store::send_human_message_tx`).
//! - Receipts and `chat_follow(action="status")` report delivery, recipient read/reply
//!   metadata, and `business_resolved: false` separately.
use super::*;

const ALLOWED_FIELDS: &[&str] = &[
    "audience",
    "project",
    "recipient",
    "to",
    "recipient_role",
    "order",
    "text",
    "immediate",
];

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

fn validate_message_text(a: &Value) -> Result<String> {
    let raw = a
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Request("missing_message_text".into()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 2048
        || raw
            .chars()
            .any(|c| !matches!(c, '\n' | '\r' | '\t') && (people::unsafe_char(c) || c.is_control()))
    {
        return invalid("invalid_message_text");
    }
    Ok(trimmed.to_owned())
}

fn sanitize_short(raw: &str, cap: usize) -> String {
    prompt_text(raw)
        .unwrap_or_else(|_| "[withheld]".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(cap)
        .collect()
}

fn resolve_explicit_project(call: &Call<'_>) -> PlanCheck<Value> {
    let mut targets = call.targets()?;
    if lookup::needs_project_clarification(&targets) {
        let choices = targets
            .iter()
            .map(|t| field(t, "project").map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        return Ok(Err(clarify("Which project? · 请选择项目", choices)?));
    }
    let Some(target) = targets.pop() else {
        return Ok(Err(Preview::Unavailable("project_not_found")));
    };
    Ok(Ok(target))
}

fn resolve_order_for_reference<'a>(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    b: &'a Board,
    raw_sel: &str,
) -> PlanCheck<&'a Order> {
    let trimmed = raw_sel.trim();
    if trimmed.is_empty() {
        return invalid("invalid_order_reference");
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
                    .map(|o| {
                        format!(
                            "{} · {} ({})",
                            o.id,
                            sanitize_short(&o.outcome, 96),
                            o.state
                        )
                    })
                    .collect();
                return Ok(Err(clarify(
                    "Order list was paged or multi-section; please confirm the exact work order · 工单列表曾翻页或含多个分段，请确认要引用的工单",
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
            if let Some(oid) = item["order_id"].as_str() {
                if let Ok(idx) = b.index(oid) {
                    return Ok(Ok(&b.orders[idx]));
                }
            }
            return Ok(Err(Preview::Unavailable("order_not_found")));
        }
        if open_orders.is_empty() {
            return Ok(Err(Preview::Unavailable("order_not_found")));
        }
        let choices = open_orders
            .iter()
            .map(|o| {
                format!(
                    "{} · {} ({})",
                    o.id,
                    sanitize_short(&o.outcome, 96),
                    o.state
                )
            })
            .collect();
        return Ok(Err(clarify(
            "Order list has not been shown yet; please confirm the exact work order · 尚未展示工单列表，请确认要引用的工单",
            choices,
        )?));
    }
    let needle = people::fold(trimmed);
    let exact: Vec<&Order> = b
        .orders
        .iter()
        .filter(|o| people::fold(&o.outcome) == needle)
        .collect();
    match exact.as_slice() {
        [one] => return Ok(Ok(*one)),
        many if many.len() > 1 => {
            let choices = many
                .iter()
                .map(|o| {
                    format!(
                        "{} · {} ({})",
                        o.id,
                        sanitize_short(&o.outcome, 96),
                        o.state
                    )
                })
                .collect();
            return Ok(Err(clarify(
                "Which work order to reference? · 多张工单标题相同，请选择要引用的工单",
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
                .map(|o| {
                    format!(
                        "{} · {} ({})",
                        o.id,
                        sanitize_short(&o.outcome, 96),
                        o.state
                    )
                })
                .collect();
            Ok(Err(clarify(
                "Which work order to reference? · 请选择要引用的工单",
                choices,
            )?))
        }
    }
}

pub(super) fn preview(
    call: &Call<'_>,
    env: &Value,
    prior: &Value,
    capacity: i64,
) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    let cap = capacity.max(1);
    models::check_fields(a, ALLOWED_FIELDS)?;
    let text = validate_message_text(a)?;
    let audience = opt_trimmed(a, "audience", "invalid_message_audience")?.unwrap_or("direct");
    if !matches!(audience, "direct" | "project") {
        return invalid("invalid_message_audience");
    }

    let is_executing = prior["state"] == "executing" && prior["decision"]["decision"] == "approve";
    let prior_effect = prior["id"]
        .as_str()
        .map(|_| &prior["effect"])
        .filter(|e| e["kind"] == "message");
    let prior_input = &prior["input"];
    let same_arg = |key: &str| -> bool { is_executing || a.get(key) == prior_input.get(key) };

    let sec_id = secretary_id(db)?;
    let sender = address::person(db, "0")?;

    if audience == "project" {
        for forbidden in ["recipient", "to", "recipient_role", "order", "immediate"] {
            if a.get(forbidden).is_some_and(|v| !v.is_null()) {
                return invalid("unexpected_project_message_field");
            }
        }
        let target = if let Some(pe) =
            prior_effect.filter(|_| same_arg("project") && same_arg("audience"))
        {
            let p_proj = field(&pe["target"], "project")?;
            let p_uid = field(&pe["target"], "instance")?;
            if lookup::project_ref(db, p_proj, p_uid).is_err() {
                return Ok(Preview::Unavailable("stale_project_instance"));
            }
            json!({"project": p_proj, "instance": p_uid})
        } else {
            match resolve_explicit_project(call)? {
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
        let b = Board::load(db, &p)?;
        if b.enabled || p.leader_id.is_none() {
            return Ok(Preview::Unavailable(
                "project_channel_requires_resident_leader",
            ));
        }
        let leader_id = p.leader_id.as_deref().unwrap_or_default();
        let leader_contact = address::person(db, leader_id)?;
        let full: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE recipient=?1 AND read_ms IS NULL LIMIT 1 OFFSET ?2)",
            params![leader_id, cap - 1],
            |r| r.get(0),
        )?;
        if full {
            return Ok(Preview::Unavailable("project_leader_inbox_full"));
        }
        let host_live = p
            .members
            .iter()
            .find(|m| m.agent_id == leader_id)
            .map(|m| m.lifecycle_status.as_str())
            .unwrap_or("idle");
        let may_run = p.status == "active";
        return Ok(Preview::Plan(json!({
            "kind": "message",
            "audience": "project",
            "target": {
                "project": proj_name,
                "instance": uid,
                "status": p.status,
                "version": b.version,
            },
            "sender": sender,
            "recipients": [{
                "id": leader_contact.address.id,
                "identity": leader_contact.address.identity,
                "name": sanitize_short(&leader_contact.name, 96),
                "role": "leader",
                "lifecycle_status": host_live,
                "address": leader_contact.address,
            }],
            "text": text,
            "text_digest": sha256_hex(&text),
            "immediate": false,
            "shared_channel": true,
            "execution_impact": {
                "may_trigger_paid_runs": may_run,
            },
            "runs": i32::from(may_run),
        })));
    }

    // `audience == "direct"`
    let has_single = a.get("recipient").is_some_and(|v| !v.is_null());
    let has_list = a.get("to").is_some_and(|v| !v.is_null());
    if has_single && has_list {
        return invalid("conflicting_recipient_fields");
    }
    let role_kind = opt_trimmed(a, "recipient_role", "invalid_recipient_role")?;
    if let Some(rk) = role_kind {
        if !matches!(rk, "person" | "leader" | "manager") {
            return invalid("invalid_recipient_role");
        }
        if matches!(rk, "leader" | "manager") && has_list {
            return invalid("role_recipient_forbids_list");
        }
        if rk == "manager"
            && a.get("project").is_some_and(|v| !v.is_null())
            && a.get("order").is_none_or(Value::is_null)
        {
            return invalid("manager_role_forbids_project");
        }
    }
    let immediate = flag(a, "immediate")?;

    let explicit_project_arg = a
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let need_project = explicit_project_arg.is_some()
        || role_kind == Some("leader")
        || a.get("order").is_some_and(|v| !v.is_null());

    let resolved_target: Option<Value> = if need_project {
        if let Some(pe) =
            prior_effect.filter(|_| same_arg("project") && pe_has_target(prior_effect))
        {
            let p_proj = field(&pe["target"], "project")?;
            let p_uid = field(&pe["target"], "instance")?;
            if lookup::project_ref(db, p_proj, p_uid).is_err() {
                return Ok(Preview::Unavailable("stale_project_instance"));
            }
            Some(json!({"project": p_proj, "instance": p_uid}))
        } else {
            match resolve_explicit_project(call)? {
                Ok(t) => Some(t),
                Err(stop) => return Ok(stop),
            }
        }
    } else {
        None
    };

    let mut target_meta = Value::Null;
    let mut loaded_project: Option<(String, String, ProjectRecord, Board)> = None;
    if let Some(ref t) = resolved_target {
        let p_name = field(t, "project")?.to_owned();
        let p_uid = field(t, "instance")?.to_owned();
        let p = Store::query_project(db, &p_name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if !matches!(p.status.as_str(), "active" | "paused") {
            return Ok(Preview::Unavailable("project_not_active"));
        }
        let b = Board::load(db, &p)?;
        target_meta = json!({
            "project": p_name,
            "instance": p_uid,
            "status": p.status,
            "version": b.version,
        });
        loaded_project = Some((p_name, p_uid, p, b));
    }

    let org_dir = assignment::roster(db, None)?;
    let proj_dir = match loaded_project.as_ref() {
        Some((_, _, p, b)) => Some(if b.enabled {
            assignment::roster(db, Some(b))?
        } else {
            assignment::resident_roster(db, p)?
        }),
        None => None,
    };

    let mut contacts: Vec<address::Contact> = Vec::new();
    let mut pinned_idents: Vec<String> = Vec::new();
    let mut ref_diffs: Vec<Value> = Vec::new();
    let mut seen_identities: BTreeSet<String> = BTreeSet::from([sender.address.identity.clone()]);

    match role_kind {
        Some("manager") => {
            let mgr = match address::role(db, "0", "manager", None) {
                Ok(c) => c,
                Err(_) => return Ok(Preview::Unavailable("manager_not_appointed")),
            };
            if let Some(explicit_r) = opt_trimmed(a, "recipient", "invalid_recipient")? {
                let f = people::fold(explicit_r);
                let matches_mgr = mgr.address.id == explicit_r.trim_start_matches('#')
                    || mgr.address.identity == explicit_r
                    || people::fold(&mgr.name) == f;
                if !matches_mgr {
                    return Ok(Preview::Unavailable("recipient_does_not_match_manager"));
                }
            }
            if mgr.address.id == sec_id {
                return Ok(Preview::Unavailable("cannot_message_own_secretary"));
            }
            seen_identities.insert(mgr.address.identity.clone());
            pinned_idents.push(mgr.address.identity.clone());
            contacts.push(mgr);
        }
        Some("leader") => {
            let Some((ref p_name, ref p_uid, _, _)) = loaded_project else {
                return Ok(Preview::Unavailable("project_not_found"));
            };
            let lead = match address::role(db, "0", "leader", Some(p_name)) {
                Ok(c) => c,
                Err(_) => return Ok(Preview::Unavailable("leader_not_available")),
            };
            if let Some(explicit_r) = opt_trimmed(a, "recipient", "invalid_recipient")? {
                let dir = proj_dir.as_deref().unwrap_or(&org_dir);
                let (picked, diff) = match assignment::select_for_turn(
                    db,
                    call.turn,
                    dir,
                    explicit_r,
                    Some((p_name.as_str(), p_uid.as_str())),
                )? {
                    Ok(v) => v,
                    Err(stop) => return Ok(stop),
                };
                if picked["id"].as_str() != Some(lead.address.id.as_str()) {
                    return Ok(Preview::Unavailable("recipient_does_not_match_leader"));
                }
                if let Some(d) = diff {
                    ref_diffs.push(d);
                }
            }
            if lead.address.id == sec_id {
                return Ok(Preview::Unavailable("cannot_message_own_secretary"));
            }
            seen_identities.insert(lead.address.identity.clone());
            pinned_idents.push(lead.address.identity.clone());
            contacts.push(lead);
        }
        _ => {
            let raw_selectors: Vec<String> = if has_single {
                vec![opt_trimmed(a, "recipient", "invalid_recipient")?
                    .ok_or_else(|| Error::Request("missing_recipient".into()))?
                    .to_owned()]
            } else if has_list {
                let arr = a["to"]
                    .as_array()
                    .filter(|l| (1..=16).contains(&l.len()))
                    .ok_or_else(|| Error::Request("invalid_direct_recipients".into()))?;
                let mut v = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.chars().any(people::unsafe_char))
                        .ok_or_else(|| Error::Request("invalid_direct_recipients".into()))?;
                    v.push(s.to_owned());
                }
                v
            } else {
                return invalid("missing_recipient");
            };

            let prior_pairs: Option<Vec<(&str, &str)>> = prior_effect.and_then(|pe| {
                let old_pins = pe["pinned"]["recipients"].as_array()?;
                if has_single && same_arg("recipient") {
                    let old_r = prior_input["recipient"].as_str()?.trim();
                    let pin = old_pins.first()?.as_str()?;
                    Some(vec![(old_r, pin)])
                } else if has_list {
                    let old_to = prior_input["to"].as_array()?;
                    Some(
                        old_to
                            .iter()
                            .zip(old_pins.iter())
                            .filter_map(|(oi, op)| Some((oi.as_str()?.trim(), op.as_str()?)))
                            .collect(),
                    )
                } else {
                    None
                }
            });

            let sec_contact = address::person(db, &sec_id).ok();
            for raw_sel in &raw_selectors {
                let bare_sel = raw_sel.trim_start_matches('#');
                if matches!(bare_sel, "0" | "human:0") {
                    return Ok(Preview::Unavailable("duplicate_or_self_recipient"));
                }
                let folded_sel = people::fold(raw_sel);
                let is_own_sec = bare_sel == sec_id
                    || matches!(folded_sel.as_str(), "secretary" | "秘书")
                    || sec_contact.as_ref().is_some_and(|sc| {
                        sc.address.identity == raw_sel.as_str()
                            || (!org_dir.iter().any(|p| {
                                p["name"]
                                    .as_str()
                                    .is_some_and(|n| people::fold(n) == folded_sel)
                            }) && people::fold(&sc.name) == folded_sel)
                    });
                if is_own_sec {
                    return Ok(Preview::Unavailable("cannot_message_own_secretary"));
                }
                let eff_sel = prior_pairs
                    .as_ref()
                    .and_then(|pairs| {
                        pairs
                            .iter()
                            .find_map(|(oi, op)| (*oi == raw_sel.as_str()).then_some(*op))
                    })
                    .unwrap_or(raw_sel.as_str());
                let (picked, diff) = if let Some((ref p_name, ref p_uid, _, _)) = loaded_project {
                    let pdir = proj_dir.as_deref().unwrap_or(&org_dir);
                    match assignment::select_for_turn(
                        db,
                        call.turn,
                        pdir,
                        eff_sel,
                        Some((p_name.as_str(), p_uid.as_str())),
                    )? {
                        Ok(v) => v,
                        Err(Preview::Unavailable("person_not_found")) => {
                            if assignment::select_for_turn(db, call.turn, &org_dir, eff_sel, None)?
                                .is_ok()
                            {
                                return Ok(Preview::Unavailable("person_not_in_project"));
                            }
                            return Ok(Preview::Unavailable("person_not_found"));
                        }
                        Err(stop) => return Ok(stop),
                    }
                } else {
                    match assignment::select_for_turn(db, call.turn, &org_dir, eff_sel, None)? {
                        Ok(v) => v,
                        Err(stop) => return Ok(stop),
                    }
                };
                if let Some(d) = diff {
                    if !ref_diffs.iter().any(|x| x["id"] == d["id"]) {
                        ref_diffs.push(d);
                    }
                }
                let pid = field(&picked, "id")?;
                if pid == "0" {
                    return Ok(Preview::Unavailable("duplicate_or_self_recipient"));
                }
                if pid == sec_id {
                    return Ok(Preview::Unavailable("cannot_message_own_secretary"));
                }
                let c = address::person(db, pid)?;
                if !seen_identities.insert(c.address.identity.clone()) {
                    return Ok(Preview::Unavailable("duplicate_or_self_recipient"));
                }
                pinned_idents.push(c.address.identity.clone());
                contacts.push(c);
            }
        }
    }

    for c in &contacts {
        if direct::unread_count(db, &c.address.identity)? >= cap {
            return Ok(Preview::Unavailable("direct_mailbox_full"));
        }
    }

    let mut order_ref = Value::Null;
    let mut order_brief = Value::Null;
    if let Some(ord_sel) = opt_trimmed(a, "order", "invalid_order_reference")? {
        let Some((ref p_name, ref p_uid, _, ref b)) = loaded_project else {
            return invalid("order_reference_requires_project");
        };
        let eff_ord_sel = prior_effect
            .filter(|_| same_arg("order") && same_arg("project"))
            .and_then(|pe| pe["order_reference"]["order_id"].as_str())
            .unwrap_or(ord_sel);
        let ord = match resolve_order_for_reference(call, p_name, p_uid, b, eff_ord_sel)? {
            Ok(o) => o,
            Err(stop) => return Ok(stop),
        };
        let candidate_ref = json!({
            "project": p_name,
            "instance": p_uid,
            "order_id": ord.id,
            "version": ord.version,
        });
        if direct::check_reference(db, "0", &candidate_ref)?.is_none() {
            return Ok(Preview::Unavailable("direct_reference_unavailable"));
        }
        order_ref = candidate_ref;
        order_brief = json!({
            "order_id": ord.id,
            "version": ord.version,
            "state": ord.state,
            "outcome": sanitize_short(&ord.outcome, 120),
        });
    }

    let reply_scope;
    let mut account = Value::Null;
    let mut deadline = 0i64;
    if immediate {
        if contacts.len() != 1 {
            return Ok(Preview::Unavailable("immediate_requires_single_recipient"));
        }
        let dest = &contacts[0];
        let scope_project: Value = if dest.address.role == "manager" {
            Value::Null
        } else if let Some((ref p_name, _, _, _)) = loaded_project {
            json!(p_name)
        } else {
            // Find active work-board projects where this person currently holds a seat.
            let mut active_projects: Vec<(String, String)> = Vec::new();
            let mut stmt =
                db.prepare("SELECT project, uid FROM project_instances ORDER BY project")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (p_name, p_uid) in rows {
                if let Some(p) = Store::query_project(db, &p_name)? {
                    if p.status == "active" {
                        let b = Board::load(db, &p)?;
                        if b.seats.contains_key(&dest.address.id) {
                            active_projects.push((p_name, p_uid));
                        }
                    }
                }
            }
            match active_projects.as_slice() {
                [(only_p, only_uid)] => {
                    if target_meta.is_null() {
                        target_meta = json!({"project": only_p, "instance": only_uid});
                    }
                    json!(only_p)
                }
                [] => return Ok(Preview::Unavailable("dialogue_seat_unavailable")),
                many => {
                    let choices = many.iter().map(|(p, _)| p.clone()).collect();
                    return clarify(
                        "Which project seat should fund the single reply? · 该收件人在多个活跃工程任职，请选择使用哪个工程席位授权单次回复",
                        choices,
                    );
                }
            }
        };
        let raw_scope = json!({
            "to": dest.address,
            "from": sender.address,
            "project": scope_project,
        });
        reply_scope = match direct::dialogue::message_reply_scope(db, &raw_scope) {
            Ok(s) => s,
            Err(e)
                if matches!(
                    e.code(),
                    "dialogue_seat_unavailable" | "stale_leader" | "manager_not_appointed"
                ) =>
            {
                return Ok(Preview::Unavailable("dialogue_seat_unavailable"));
            }
            Err(e) => return Err(e),
        };
        let seat_harness = field(&reply_scope["seat"], "harness")?;
        let installed = entries(&env["installed"]);
        if !installed.iter().any(|h| h.as_str() == Some(seat_harness)) {
            return Ok(Preview::Unavailable("recipient_harness_unavailable"));
        }
        account = json!(staffing::alias(env, &reply_scope["seat"]));
        if account.is_null() {
            return Ok(Preview::Unavailable("recipient_account_unavailable"));
        }
        deadline = call.turn["created_ms"]
            .as_i64()
            .ok_or_else(|| Error::Request("missing_start_time".into()))?
            + 15 * 60_000;
        if deadline <= now_ms() {
            return Ok(Preview::Unavailable("reply_window_expired"));
        }
    } else {
        reply_scope = json!({
            "from": sender.address,
            "recipients": contacts
                .iter()
                .map(|c| c.address.identity.clone())
                .collect::<Vec<_>>(),
        });
    }

    let recipients_meta: Vec<Value> = contacts
        .iter()
        .map(|c| {
            json!({
                "id": c.address.id,
                "identity": c.address.identity,
                "name": sanitize_short(&c.name, 96),
                "role": c.address.role,
                "project": c.address.project,
                "address": c.address,
            })
        })
        .collect();

    let mut effect = json!({
        "kind": "message",
        "audience": "direct",
        "target": target_meta,
        "sender": sender,
        "recipients": recipients_meta,
        "pinned": {
            "recipients": pinned_idents,
        },
        "text": text,
        "text_digest": sha256_hex(&text),
        "order_reference": order_ref,
        "order_brief": order_brief,
        "immediate": immediate,
        "scope": reply_scope,
        "account": account,
        "deadline_ms": deadline,
        "shared_channel": false,
        "execution_impact": {
            "may_trigger_paid_runs": immediate,
        },
        "runs": i32::from(immediate),
    });
    if !ref_diffs.is_empty() {
        effect["reference_diffs"] = json!(ref_diffs);
    }
    Ok(Preview::Plan(effect))
}

fn pe_has_target(prior_effect: Option<&Value>) -> bool {
    prior_effect.is_some_and(|pe| {
        pe["target"]["project"].is_string() && pe["target"]["instance"].is_string()
    })
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
    capacity: i64,
) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    if let Some(saved) = step(tx, id, "message")? {
        return Ok(ControlOutcome::plain(saved));
    }
    let e = &r["effect"];
    let audience = field(e, "audience")?;
    let req_key = format!("chat-{id}-msg");

    if audience == "project" {
        let proj = field(&e["target"], "project")?;
        let uid = field(&e["target"], "instance")?;
        let payload = json!({
            "type": "human_message",
            "text": e["text"],
        });
        let mut out =
            Store::send_human_message_tx(tx, capacity, proj, Some(uid), &req_key, &payload)?;
        let rec_id = e["recipients"][0]["id"].clone();
        let rec_name = e["recipients"][0]["name"].clone();
        let step_val = json!({
            "kind": "message",
            "audience": "project",
            "project": proj,
            "instance": uid,
            "recipient": rec_id,
            "recipient_name": rec_name,
            "recipients_count": 1,
            "submission_id": out.value["submission_id"],
            "message_id": out.value["message_id"],
            "shared_channel": true,
            "immediate": false,
            "delivery_state": "delivered",
            "reply_received": false,
            "business_resolved": false,
            "board_version": e["target"]["version"],
        });
        register(tx, id, "message", &step_val)?;
        out.value = step_val;
        return Ok(out);
    }

    let from = address::person(tx, "0")?;
    let to_addrs: Vec<Value> = entries(&e["recipients"])
        .iter()
        .map(|rec| rec["address"].clone())
        .collect();
    let mut send_req = json!({
        "action": "send",
        "to": to_addrs,
        "text": e["text"],
        "request_id": req_key,
    });
    if e["order_reference"].is_object() {
        send_req["reference"] = e["order_reference"].clone();
    }
    let mut delivery = direct::exchange(tx, &from, capacity, &send_req)?;
    let v = &delivery.value;
    // Register both immediate (`deadline > 0`) and delivery-only (`deadline == 0`)
    // envelopes in `chat_inquiries` so delivery-only messages never consume or
    // trigger a standing `/dm` auto-reply policy (`direct_permissions`).
    let inquiry_deadline = if e["immediate"] == true {
        e["deadline_ms"].as_i64().unwrap_or(0)
    } else {
        0
    };
    tx.execute(
        "INSERT INTO chat_inquiries(seq,request,session,message,scope,deadline)
         VALUES(?,?,?,?,?,?)",
        params![
            v["seq"].as_i64(),
            id,
            field(r, "session")?,
            field(v, "message_id")?,
            e["scope"].to_string(),
            inquiry_deadline,
        ],
    )?;
    let first_rec = &e["recipients"][0];
    let step_val = json!({
        "kind": "message",
        "audience": "direct",
        "project": e["target"]["project"],
        "instance": e["target"]["instance"],
        "recipient": first_rec["id"],
        "recipient_name": first_rec["name"],
        "recipients": entries(&e["recipients"]).iter().map(|c| json!({
            "id": c["id"],
            "identity": c["identity"],
            "name": c["name"],
            "role": c["role"],
        })).collect::<Vec<_>>(),
        "recipients_count": entries(&e["recipients"]).len(),
        "seq": v["seq"],
        "message_id": v["message_id"],
        "thread_id": v["thread_id"],
        "delivered_ms": v["created_ms"],
        "order_reference": e["order_reference"],
        "shared_channel": false,
        "immediate": e["immediate"] == true,
        "deadline_ms": e["deadline_ms"],
        "delivery_state": "delivered",
        "reply_received": false,
        "business_resolved": false,
    });
    register(tx, id, "message", &step_val)?;
    delivery.value = step_val;
    Ok(delivery)
}

pub(in crate::store::work) fn note_direct_reply(
    db: &Connection,
    reply_to_msg_id: &str,
    body: &Value,
    delivery: &Value,
    at_ms: i64,
) -> Result<()> {
    if !database::has_table(db, "chat_inquiries")? {
        return Ok(());
    }
    let row = db
        .query_row(
            "SELECT i.scope, d.thread_id
             FROM chat_inquiries i
             JOIN chat_requests q ON q.id = i.request
             JOIN direct_envelopes d ON d.seq = i.seq
             WHERE i.message = ?1 AND i.answered_ms IS NULL AND q.body->>'tool' = 'chat_message'",
            [reply_to_msg_id],
            |r| Ok((stored_json(r.get(0)?)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((scope, thread_id)) = row else {
        return Ok(());
    };
    let sender_ident = body["from"]["address"]["identity"]
        .as_str()
        .unwrap_or_default();
    let orig_from_ident = scope["from"]["identity"].as_str().unwrap_or_default();
    if sender_ident.is_empty() || sender_ident == orig_from_ident {
        return Ok(());
    }
    let author_matches = if let Some(single_to) = scope["to"]["identity"].as_str() {
        sender_ident == single_to
    } else {
        entries(&scope["recipients"])
            .iter()
            .any(|v| v.as_str() == Some(sender_ident))
    };
    let to_matches = body["to"].as_array().is_some_and(|arr| {
        !arr.is_empty()
            && arr
                .iter()
                .any(|item| item["address"]["identity"].as_str() == Some(orig_from_ident))
    });
    if delivery["thread_id"].as_str() != Some(thread_id.as_str()) || !author_matches || !to_matches
    {
        return Ok(());
    }
    db.execute(
        "UPDATE chat_inquiries SET answered_ms=?2 WHERE message=?1 AND answered_ms IS NULL",
        params![reply_to_msg_id, at_ms],
    )?;
    Ok(())
}
