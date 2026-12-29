//! A creation belongs to a frozen item of the authenticated human instruction.
//! Tool arguments select existing items. They never mint an additional one.
//! Keep the raw evidence local and send only the path-redacted project brief.
use super::*;
use crate::store::dispatch::{self, Action, FrozenItem, Item, Source};

mod items;
pub(super) use items::shadowed;
pub(super) use items::{chosen, clarify_alias, joint_brief};

fn write<T>(db: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    // Recovery can also be entered during startup outside the request worker.
    if !db.is_autocommit() {
        return f();
    }
    let tx = db.unchecked_transaction()?;
    let result = f()?;
    tx.commit()?;
    Ok(result)
}

fn create(call: &Call<'_>) -> bool {
    call.tool == "chat_goal" && call.args["action"] == "create"
}

fn source<'a>(call: &'a Call<'_>) -> Result<Source<'a>> {
    if call.turn["source"] != "local_human_composer" {
        return conflict("missing_authenticated_instruction");
    }
    Ok(Source {
        issuer: "0",
        device: "local",
        request: call.key(),
        audience: field(&call.turn["to"], "identity")?,
        session: call.session(),
        original: field(call.turn, "text")?,
    })
}

fn select<'a>(items: &'a [FrozenItem], uid: &str, args: &Value) -> Result<Option<&'a FrozenItem>> {
    let slot = args
        .get("item")
        .map(|value| {
            value
                .as_u64()
                .and_then(|v| v.checked_sub(1))
                .ok_or_else(|| Error::Request("invalid_dispatch_item".into()))
        })
        .transpose()?;
    Ok(items
        .iter()
        .find(|i| i.uid == uid && slot.is_none_or(|n| i.slot == n)))
}

fn frozen(call: &Call<'_>, name: &str, uid: &str) -> Result<(String, Vec<FrozenItem>)> {
    write(call.db, || {
        let origin = source(call)?;
        let id = origin.record(call.db)?;
        let mut list = dependencies::items(call.db, &id)?;
        if list.is_empty() {
            // The preview may have removed another project's question
            // from its working copy. Seal against the full authenticated
            // source, preserving every boundary for replay and recovery.
            let original = receipt(call.db, call.key())?;
            let initial = Call {
                turn: &original,
                id: call.id.clone(),
                ..*call
            };
            list = items::identify(&initial, name, uid)?;
            dependencies::pin(call.db, &original, &mut list)?;
            for i in &list {
                Item {
                    uid: &i.uid,
                    source: &id,
                    slot: i.slot,
                }
                .freeze(call.db, &i.evidence, &i.constraints)?;
            }
            dispatch::seal(call.db, &id)?;
        }
        Ok((id, list))
    })
}

fn recorded(call: &Call<'_>) -> Result<Option<String>> {
    let origin = source(call)?;
    Ok(call
        .db
        .query_row(
            "SELECT id FROM dispatch_sources WHERE issuer=? AND device=? AND request=?
         AND audience=? AND session=? AND original=? AND sealed=1",
            params![
                origin.issuer,
                origin.device,
                origin.request,
                origin.audience,
                origin.session,
                origin.original
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?)
}

pub(super) enum Scope {
    Original,
    Selected(Value),
    Conversation,
}

fn apply_scope(turn: &mut Value, item: &FrozenItem, multiple: bool) -> Result<()> {
    if let Some(instruction) =
        items::instruction(turn, item)?.filter(|_| !turn["remaining_scope"].is_array())
    {
        turn["turn_intent"] =
            intent::classify_utterance(&instruction).to_json(&instruction, "local_human_composer");
        turn["prompt"] = json!(instruction);
    } else if !multiple {
        return Ok(());
    }
    turn["dispatch_constraints"] = item.constraints.clone();
    turn["dispatch_evidence"] = json!(prompt_text(&item.evidence)?);
    Ok(())
}

/// Check the same per-item restrictions at preview, launch and commit.
/// Before the first review this is a read-only projection. Only an accepted
/// plan can seal the source. Never accept the model's copy of a restriction.
pub(super) fn scoped_turn(call: &Call<'_>, target: Option<&(String, String)>) -> Result<Scope> {
    let Some((name, uid)) = target.filter(|_| create(call)) else {
        return Ok(Scope::Original);
    };
    let items = if let Some(id) = recorded(call)? {
        dispatch::items(call.db, &id)?
    } else {
        items::identify(call, name, uid)?
    };
    if items.is_empty()
        || (!items.iter().any(|item| item.uid == *uid)
            && items
                .iter()
                .any(|item| item.constraints["conversation_clauses"].is_array()))
    {
        return Ok(Scope::Conversation);
    }
    if items.len() == 1 && items[0].constraints["conversation_clauses"].is_null() {
        return Ok(Scope::Original);
    }
    let Some(selected) = select(&items, uid, call.args)? else {
        return Ok(Scope::Original);
    };
    let mut turn = call.turn.clone();
    apply_scope(&mut turn, selected, items.len() > 1)?;
    Ok(Scope::Selected(turn))
}

pub(super) fn constrain(db: &Connection, turn: &mut Value, effect: &Value) -> Result<()> {
    if !effect["dispatch_item"].is_object() {
        return Ok(());
    }
    let Some(item) = item(effect)? else {
        return Ok(());
    };
    let list = dispatch::items(db, item.source)?;
    let selected = list
        .iter()
        .find(|part| part.uid == item.uid && part.slot == item.slot)
        .ok_or_else(|| Error::Conflict("invalid_dispatch_item".into()))?;
    apply_scope(turn, selected, list.len() > 1)
}

fn details(item: &FrozenItem) -> Result<String> {
    let mut brief = prompt_text(&item.evidence)?;
    for clause in entries(&item.constraints["shared_clauses"])
        .iter()
        .filter_map(Value::as_str)
    {
        brief.push('\n');
        brief.push_str(&prompt_text(clause)?);
    }
    if item.constraints["clarify_after"] == true {
        if let Some(slot) = item.constraints["after"].as_u64() {
            brief.push_str(&format!(
                "\nThe user selected item {0} as the prerequisite. · 用户已澄清，以第 {0} 项为前置项。", slot + 1
            ));
        }
    }
    Ok(brief)
}

// A user can clarify a previously blocked proposal by referring to the
// immediately preceding message. Carry over only their matching project
// details. The current turn alone supplies authorization, timing and paths.
fn project_brief(call: &Call<'_>, selected: &FrozenItem, name: &str) -> Result<String> {
    let mut brief = details(selected)?;
    let prompt = intent::split_quoted_spans(field(call.turn, "prompt")?)
        .0
        .to_lowercase();
    if ![
        "按上一条",
        "沿用上一条",
        "同上一条",
        "as in my previous message",
        "as in the previous message",
    ]
    .iter()
    .any(|phrase| prompt.contains(phrase))
        || !manager::named_project(call.db, call.turn, name)?
    {
        return Ok(brief);
    }
    let previous: Option<String> = call.db.query_row(
        "SELECT t.request_id FROM personal_turns t
         WHERE t.seq=(SELECT max(p.seq) FROM personal_turns p WHERE
           p.seq < (SELECT seq FROM personal_turns WHERE request_id=?1)
           AND p.identity=?2 AND p.body->>'source'='local_human_composer')
         AND t.status='done' AND t.body->>'session'=?3
         AND EXISTS (SELECT 1 FROM chat_calls c WHERE c.session=?3 AND c.turn=t.request_id
           AND c.tool='chat_goal' AND c.args->>'action'='create'
           AND c.result->>'state'='blocked_by_turn_intent'
           AND c.result->>'$.source.topic_instance'=?4 AND c.result->>'$.source.topic_project'=?5)
         AND NOT EXISTS (SELECT 1 FROM chat_requests q WHERE q.turn=t.request_id AND q.kind='plan')",
        params![call.key(), field(&call.turn["to"],"identity")?, call.session(), selected.uid, name],
        |r| r.get(0)
    ).optional()?;
    let Some(key) = previous else {
        return Ok(brief);
    };
    let old = receipt(call.db, &key)?;
    if old["to"] != call.turn["to"]
        || old["model"]["fingerprint"] != call.turn["model"]["fingerprint"]
        || !manager::named_project(call.db, &old, name)?
    {
        return Ok(brief);
    }
    let prior_call = Call {
        turn: &old,
        id: call.id.clone(),
        ..*call
    };
    let mut candidates = items::identify(&prior_call, name, &selected.uid)?
        .into_iter()
        .filter(|item| item.uid == selected.uid);
    if let Some(part) = candidates.next().filter(|_| candidates.next().is_none()) {
        let context = details(&part)?;
        brief.push_str("\nPrevious user requirements · 上一条要求\n");
        brief.push_str(&context);
    }
    Ok(brief)
}

/// Recompute the binding at approval too. A new board version, a new host or
/// a different plan id cannot create another item or change its incarnation.
pub(super) fn attach(call: &Call<'_>, mut preview: Preview) -> Result<Preview> {
    let Preview::Plan(ref mut effect) = preview else {
        return Ok(preview);
    };
    if !create(call) {
        return Ok(preview);
    }
    let name = field(&effect["target"], "project")?;
    let uid = field(&effect["target"], "instance")?;
    let (origin, list) = frozen(call, name, uid)?;
    let Some(selected) = select(&list, uid, call.args)? else {
        return Ok(Preview::Unavailable("outside_dispatch_items"));
    };
    if selected.constraints["clarify_after"] == true && selected.constraints["after"].is_null() {
        let slot = selected.slot;
        if slot == 0 {
            return Ok(Preview::Clarify(json!({
                "question":"Item 1 has no earlier item in this request. Which result did you mean? · 本次第一项之前没有交办项，请说明要等哪项结果。",
                "choices":[], "allow_text":true, "multiple":false
            })));
        }
        let mut question = super::super::build_paged_question(
            &format!(
                "Which earlier item must be accepted before item {0}? · 第 {0} 项需先验收哪一项？",
                slot + 1
            ),
            (1..=slot)
                .map(|n| format!("Item {n} · 第 {n} 项"))
                .collect(),
            None,
            0,
            false,
        )?;
        super::super::attach_paged_choice_options(
            &mut question,
            (0..slot)
                .map(|_| json!({"dependency_for":slot+1}))
                .collect(),
            0,
            call.session(),
            call.key(),
        )?;
        return Ok(Preview::Clarify(question));
    }
    let brief = project_brief(call, selected, name)?;
    let mut binding = json!({"source":origin,"slot":selected.slot});
    if let Some(prev) = selected.constraints["after"].as_u64() {
        if dependencies::blocked(call.turn, selected.slot) {
            return Ok(Preview::Unavailable("dispatch_dependency_pending"));
        }
        let dependency = list
            .get(prev as usize)
            .filter(|item| item.slot == prev && prev < selected.slot)
            .ok_or_else(|| Error::Conflict("invalid_dispatch_dependency".into()))?;
        let item = Item {
            uid: &dependency.uid,
            source: &origin,
            slot: prev,
        };
        let Some(order) = item
            .lookup(call.db, Action::Root)?
            .filter(|r| r.state == "completed")
            .and_then(|r| r.receipt)
        else {
            return Ok(Preview::Unavailable("dispatch_dependency_pending"));
        };
        let goal = field(&order, "goal")?;
        if uid == dependency.uid {
            binding["depends_on"] = json!([goal]);
        } else {
            // A wake only grants another turn. Recheck the original attempt
            // and its published receipt before each consultation or write.
            if !confirmed_dependency(call.db, call.turn, item)? {
                return Ok(Preview::Unavailable("unconfirmed_dispatch_receipt"));
            }
            let project = field(&order, "project")?;
            lookup::project_ref(call.db, project, &dependency.uid)?;
            let p = Store::query_project(call.db, project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let b = Board::load(call.db, &p)?;
            let upstream = &b.orders[b.index(goal)?];
            if upstream.state != "ACCEPTED"
                || upstream.parent.is_some()
                || upstream.merged_into.is_some()
                || upstream.reconciliation.is_some()
                || p.status != "active"
                || b.dispatch.paused()
                || !dependencies::active(call.db, uid)?
            {
                return Ok(Preview::Unavailable("dispatch_dependency_pending"));
            }
            if !dependencies::authorized(call.db, call.turn, selected)? {
                return Ok(Preview::Unavailable("manager_context_changed"));
            }
        }
    }
    for key in ["meeting_first", "meeting_decision"] {
        if let Some(confirmed) = selected.constraints[key].as_bool() {
            binding[key] = json!(confirmed);
            if effect["action"] == "consult_manager" {
                effect["context"]["constraints"][key] = json!(confirmed);
            }
        }
    }
    if effect["action"] == "consult_manager" {
        effect["context"]["user"] = json!(brief);
        if list.len() > 1 {
            effect["context"]["item"] = json!(selected.slot + 1);
        }
    }
    binding["brief"] = json!(brief);
    effect["dispatch_item"] = binding;
    Ok(preview)
}

fn item(effect: &Value) -> Result<Option<Item<'_>>> {
    if effect["kind"] != "goal"
        || !matches!(
            effect["action"].as_str(),
            Some("consult_manager" | "create" | "confirm_secretary")
        )
    {
        return Ok(None);
    }
    let key = &effect["dispatch_item"];
    if !key.is_object() {
        return conflict("legacy_goal_requires_review");
    }
    Ok(Some(Item {
        uid: field(&effect["target"], "instance")?,
        source: field(key, "source")?,
        slot: key["slot"]
            .as_u64()
            .ok_or_else(|| Error::Conflict("invalid_dispatch_item".into()))?,
    }))
}

fn completed(db: &Connection, item: Item<'_>) -> Result<Option<Value>> {
    let Some(record) = item.lookup(db, Action::Root)? else {
        return Ok(None);
    };
    if record.state != "completed" {
        return conflict("root_dispatch_pending");
    }
    let request = get(db, &record.operation)?;
    if request["state"] != "done"
        || request["receipt"]["confirmed"] != true
        || record.receipt.as_ref() != Some(&request["receipt"]["result"])
    {
        return conflict("unconfirmed_dispatch_receipt");
    }
    Ok(Some(request))
}

pub(in crate::store::work::personal) fn confirmed_dependency(
    db: &Connection,
    turn: &Value,
    item: Item<'_>,
) -> Result<bool> {
    let request = match completed(db, item) {
        Ok(Some(r)) => r,
        Err(e @ Error::Storage(_)) => return Err(e),
        _ => return Ok(false),
    };
    if request["turn"] != turn["request_id"]
        || request["session"] != turn["session"]
        || request["requester"]["identity"] != turn["to"]["identity"]
        || request["receipt"]["reconcile_required"] == true
    {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_dispatch
          WHERE uid=? AND source=? AND slot=? AND order_id=? AND intent!='reconcile')",
        params![
            item.uid,
            item.source,
            item.slot as i64,
            field(&request["receipt"]["result"], "goal")?
        ],
        |r| r.get(0),
    )?)
}

fn replay_receipt(old: &Value, args: &Value) -> Value {
    let mut changes = serde_json::Map::new();
    for k in [
        "dispatch",
        "work_kind",
        "write_paths",
        "require_independent",
        "children",
        "meetings",
        "scope",
        "goal",
        "outcome",
        "acceptance",
        "verification",
        "secretary_selection",
    ] {
        if let Some(v) = args.get(k) {
            if *v != old["input"][k] {
                changes.insert(
                    k.to_owned(),
                    json!({"original":old["input"][k],"ignored":v}),
                );
            }
        }
    }
    json!({"state":"done","confirmed":true,"replay":true,"completed_action":"create",
        "request":old["id"],"result":old["receipt"]["result"],"receipt_ref":old["receipt"]["receipt_ref"],
        "scope_changes":changes,"no_new_information":true})
}

/// A retry referring to an interrupted manager dispatch must reconcile
/// the original operation. A fresh user request has no such reference.
pub(in crate::store::work::personal) fn prior(
    call: &Call<'_>,
    previous: &Value,
) -> Result<Option<Value>> {
    if !create(call) || !previous["request"].is_string() {
        return Ok(None);
    }
    let r = get(call.db, field(previous, "request")?)?;
    if !r["effect"]["dispatch_item"].is_object() {
        return Ok(None);
    }
    let Some(i) = item(&r["effect"])? else {
        return Ok(None);
    };
    if r["session"] != call.session() || r["requester"]["identity"] != call.turn["to"]["identity"] {
        return conflict("receipt_recipient_changed");
    }
    let project = field(&r["effect"]["target"], "project")?;
    lookup::project_ref(call.db, project, i.uid)?;
    let Some(manager) = i.lookup(call.db, Action::Manager)? else {
        return Ok(None);
    };

    let reply = if let Some(old) = completed(call.db, i)? {
        replay_receipt(&old, call.args)
    } else {
        json!({"state":"unavailable","reason":"existing_manager_dispatch","request":manager.operation,
            "dispatch_state":manager.state,"replay":true})
    };
    call.record(
        &json!({"kind":"plan_guard","project":project,"instance":i.uid}),
        reply,
    )
    .map(Some)
}

/// A human may edit the uncommitted child of a completed consultation.
/// This never authorizes a new dispatch. The replacement must pass through
/// the original office binding and a new concrete review.
pub(super) fn revising(call: &Call<'_>, prior: &Value) -> bool {
    create(call)
        && prior["kind"] == "plan"
        && prior["state"] == "superseded"
        && prior["decision"]["decision"] == "edit"
        && prior["effect"]["kind"] == "goal"
        && prior["effect"]["action"] == "create"
        && prior["effect"]["coordination"]["source"] == "manager"
        && prior["effect"]["coordination"]["request"].is_string()
}

/// Check before constructing any new plan, even if its current manager,
/// host, or scope would now fail preflight. Only current turn owners enter.
pub(super) fn replay(
    call: &Call<'_>,
    project: Option<&(String, String)>,
    prior: &Value,
) -> Result<Option<Value>> {
    if !create(call) {
        return Ok(None);
    }
    let resolved;
    let (name, uid) = if let Some(target) = project {
        target
    } else {
        let refs = call.targets()?;
        if refs.len() != 1 || lookup::needs_project_clarification(&refs) {
            return Ok(None);
        }
        resolved = (
            field(&refs[0], "project")?.to_owned(),
            field(&refs[0], "instance")?.to_owned(),
        );
        &resolved
    };
    let id = recorded(call)?;
    let Some(id) = id else {
        return Ok(None);
    };
    let list = dispatch::items(call.db, &id)?;
    let resource = json!({"kind":"plan_guard","project":name,"instance":uid});
    let Some(selected) = select(&list, uid, call.args)? else {
        return call
            .record(
                &resource,
                json!({"state":"unavailable","reason":"outside_dispatch_items"}),
            )
            .map(Some);
    };
    let i = Item {
        uid,
        source: &id,
        slot: selected.slot,
    };
    if i.lookup(call.db, Action::Root)?
        .is_some_and(|record| record.state == "cancelled")
    {
        return call
            .record(
                &resource,
                json!({"state":"unavailable","reason":"declined_dispatch_item","replay":true}),
            )
            .map(Some);
    }
    if let Some(old) = completed(call.db, i)? {
        return call
            .record(&resource, replay_receipt(&old, call.args))
            .map(Some);
    }
    let manager = i.lookup(call.db, Action::Manager)?;
    if revising(call, prior) {
        let e = &prior["effect"];
        if prior["turn"] != call.key()
            || prior["session"] != call.session()
            || prior["requester"]["identity"] != call.turn["to"]["identity"]
            || prior["expires_ms"].as_i64().unwrap_or_default() <= now_ms()
            || e["target"]["instance"] != uid.as_str()
            || e["dispatch_item"]["source"] != id
            || e["dispatch_item"]["slot"] != selected.slot
            || !manager.as_ref().is_some_and(|r| {
                r.state == "completed"
                    && e["coordination"]["request"] == r.operation
                    && r.receipt.is_some()
            })
        {
            return conflict("stale_manager_revision");
        }
        return Ok(None);
    }
    if let Some(manager) = manager {
        // Approval, refusal and reconciliation all stay with the same
        // consultation. A changed route cannot skip a pending decision.
        return call
            .record(
                &resource,
                json!({"state":"unavailable","reason":"existing_manager_dispatch",
            "request":manager.operation,"dispatch_state":manager.state,"replay":true}),
            )
            .map(Some);
    }
    Ok(None)
}

/// A delayed approval or perform callback may arrive after the manager and
/// the root have both committed. Resolve the original receipt without granting
/// a new authorization or waking the secretary a second time.
pub(in crate::store::work::personal) fn saved(db: &Connection, r: &Value) -> Result<Option<Value>> {
    if !r["effect"]["dispatch_item"].is_object() || r["state"] != "done" {
        return Ok(None);
    }
    let e = &r["effect"];
    let Some(i) = item(e)? else {
        return Ok(None);
    };
    let Some(old) = completed(db, i)? else {
        return Ok(None);
    };
    let turn = receipt(db, field(&old, "turn")?)?;
    if r["turn"] != old["turn"]
        || r["requester"]["identity"] != old["requester"]["identity"]
        || old["requester"]["identity"] != peer(db, &turn)?.address.identity
    {
        return conflict("receipt_recipient_changed");
    }
    lookup::project_ref(db, field(&e["target"], "project")?, i.uid)?;
    Ok(Some(old["receipt"].clone()))
}

pub(super) fn reserve_manager(db: &Connection, r: &Value) -> Result<String> {
    let id = field(r, "id")?;
    let Some(i) = item(&r["effect"])? else {
        return Ok(id.into());
    };
    if i.lookup(db, Action::Root)?.is_some() {
        return conflict("root_already_created");
    }
    match i.reserve(db, Action::Manager, id, id)? {
        None => Ok(id.into()),
        Some(prev) if prev.operation == id && prev.state == "unsent" => {
            let attempt = mint_random_hex(16)?;
            i.retry(db, Action::Manager, &prev.attempt, &attempt)?;
            Ok(attempt)
        }
        Some(_) => conflict("manager_already_started"),
    }
}

pub(super) fn sent(db: &Connection, r: &Value, attempt: &str) -> Result<()> {
    if let Some(i) = item(&r["effect"])? {
        if i.lookup(db, Action::Root)?.is_some() {
            return conflict("root_already_created");
        }
        i.sent(db, Action::Manager, attempt)?;
    }
    Ok(())
}

pub(super) fn received(db: &Connection, r: &Value, attempt: &str, result: &Value) -> Result<()> {
    if let Some(i) = item(&r["effect"])? {
        i.record_reply(db, Action::Manager, attempt, result)?;
    }
    Ok(())
}

pub(super) fn finish_manager(db: &Connection, r: &Value, result: &Value) -> Result<()> {
    if let Some(i) = item(&r["effect"])? {
        if i.lookup(db, Action::Root)?.is_some() {
            return conflict("root_already_created");
        }
        i.complete(db, Action::Manager, field(result, "attempt")?, result)?;
    }
    Ok(())
}

pub(in crate::store::work::personal) enum Interruption {
    BeforeSend,
    Unknown,
    Cancelled,
}

pub(in crate::store::work::personal) fn interrupt(
    db: &Connection,
    r: &Value,
    why: Interruption,
) -> Result<()> {
    let e = &r["effect"];
    if e["action"] != "consult_manager" || !e["dispatch_item"].is_object() {
        return Ok(());
    }
    let Some(i) = item(e)? else {
        return Ok(());
    };
    let Some(record) = i.lookup(db, Action::Manager)? else {
        return Ok(());
    };
    if r["id"] != record.operation {
        return conflict("stale_dispatch_attempt");
    }
    write(db, || match why {
        Interruption::BeforeSend => i.unsent(db, Action::Manager, &record.attempt),
        Interruption::Unknown if record.state == "sent" => {
            i.unknown(db, Action::Manager, &record.attempt)
        }
        Interruption::Cancelled if !matches!(record.state.as_str(), "cancelled" | "completed") => {
            i.cancel(db, Action::Manager, &record.attempt)
        }
        _ => Ok(()),
    })
}

pub(super) fn reserve_root(db: &Connection, r: &Value) -> Result<()> {
    if let Some(i) = item(&r["effect"])? {
        if let Some(manager) = i.lookup(db, Action::Manager)? {
            if manager.state != "completed"
                || r["effect"]["coordination"]["request"] != manager.operation
            {
                return conflict("unconfirmed_manager_dispatch");
            }
        }
        let id = field(r, "id")?;
        if i.reserve(db, Action::Root, id, id)?.is_some() {
            return conflict("root_already_created");
        }
    }
    Ok(())
}

pub(super) fn finish_root(db: &Connection, r: &Value, result: &mut Value) -> Result<()> {
    if r["effect"]["kind"] != "goal" || r["effect"]["action"] != "create" {
        return Ok(());
    }
    let Some(i) = item(&r["effect"])? else {
        return conflict("missing_dispatch_item");
    };
    let all = dispatch::items(db, i.source)?;
    if all.len() > 1 {
        result["item"] = json!(i.slot + 1);
        result["items"] = json!(all.len());
    }
    i.complete(db, Action::Root, field(r, "id")?, result)
}

/// Rejecting one of several explicitly independent items cannot authorize the
/// refused item under a different tool proposal. Keep the other items visible.
pub(in crate::store::work::personal) fn decline(db: &Connection, r: &Value) -> Result<Vec<u64>> {
    if !r["effect"]["dispatch_item"].is_object() {
        return Ok(vec![]);
    }
    let Some(i) = item(&r["effect"])? else {
        return Ok(vec![]);
    };
    let id = field(r, "id")?;
    write(db, || {
        if i.reserve(db, Action::Root, id, id)?.is_some() {
            return conflict("root_already_created");
        }
        i.cancel(db, Action::Root, id)?;
        let mut pending = Vec::new();
        for part in dependencies::items(db, i.source)? {
            let item = Item {
                source: i.source,
                uid: &part.uid,
                slot: part.slot,
            };
            if part.constraints["after"].is_null()
                && item.lookup(db, Action::Root)?.is_none()
                && item.lookup(db, Action::Manager)?.is_none()
            {
                pending.push(part.slot + 1);
            }
        }
        Ok(pending)
    })
}
