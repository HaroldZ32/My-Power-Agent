//! The mailbox owns all transitions. Reserving an item does not start a host,
//! and receiving advice does not itself authorize a work order.
use super::*;
use crate::store::dispatch::{Action::Manager, Binding};
mod coordinated;
pub(in crate::store::work) use coordinated::verification;

// Older workbench, chat-plan and structured API operations share this ledger.
// Join either the exact chat call or the sealed project API request. Both
// transports share the send fence, recovery, and manager receipt semantics.
const QUEUE: &str = " FROM dispatch_actions a
    JOIN dispatch_attempts t USING(action,operation,attempt)
    JOIN dispatch_items i USING(uid,source,slot)
    JOIN dispatch_sources s ON s.id=i.source
    JOIN dispatch_call_items m ON m.source_id=s.id AND m.item=i.slot+1 AND m.op_kind='root'
        AND m.operation_id=a.operation AND m.operation_id=i.evidence
    LEFT JOIN chat_calls c ON c.id=m.call_id
    LEFT JOIN secretary_requests r ON r.op=m.api_ref AND r.input=s.original
    WHERE a.action='manager' AND m.protocol=i.constraints_json->>'dispatch_protocol'
        AND ((m.protocol=2 AND (c.id IS NOT NULL OR
             (r.op=m.operation_id AND s.sealed=1 AND r.body->>'source_id'=s.id)))
          OR (m.protocol=3 AND s.sealed=1 AND s.issuer='0' AND s.device='local'
            AND m.assignment_ref=i.constraints_json->>'assignment_ref'
            AND m.call_id IS NULL AND m.api_ref IS NULL AND m.question_id IS NULL
            AND EXISTS (SELECT 1 FROM assignments x WHERE x.id=m.assignment_ref
               AND x.source_id=s.id AND x.item=m.item AND x.operation_id=m.operation_id
               AND x.bound_uid=a.uid AND x.audience=s.audience AND x.origin_turn=s.request)))";

struct Job {
    binding: Binding,
    operation: String,
    attempt: String,
    state: String,
    receipt: Option<Value>,
    parent: String,
    call: Option<String>,
    assignment: Option<String>,
    constraints: Value,
}

pub(in crate::store::work) fn last_update(
    db: &Connection,
    operation: &str,
) -> Result<Option<Value>> {
    // A dependency review can predate any manager or root reservation.
    let update=db.query_row("SELECT u.value FROM dispatch_call_items m
        JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1
        JOIN personal_turns p ON p.request_id=s.request AND p.identity=s.audience AND p.body->>'session'=s.session
        JOIN json_each(p.body,'$.dispatch_updates') u
        WHERE m.op_kind='root' AND ((m.protocol=2 AND m.call_id IS NOT NULL)
           OR (m.protocol=3 AND m.assignment_ref IS NOT NULL))
          AND m.operation_id=? AND u.value->>'operation_id'=m.operation_id
        ORDER BY u.key DESC LIMIT 1",[operation],|r|stored_json(r.get(0)?)).optional()?;
    if update.is_some() {
        return Ok(update);
    }
    // The initial approval can commit the reservation before the consumer
    // has written any update. Its receipt already supersedes needs_review.
    Ok(db
        .query_row(
            "SELECT q.receipt FROM dispatch_actions a
        JOIN dispatch_sources s ON s.id=a.source
        JOIN chat_requests q ON q.turn=s.request AND q.identity=s.audience AND q.session=s.session
        WHERE a.action='manager' AND a.operation=? AND q.body->>'operation_id'=a.operation
          AND q.state='done' AND q.receipt->>'state'='dispatched_to_manager'
        ORDER BY q.seq DESC LIMIT 1",
            [operation],
            |r| stored_json(r.get(0)?),
        )
        .optional()?)
}

fn pending(db: &Connection, after: i64) -> Result<Value> {
    let mut query = db.prepare(&format!(
        "SELECT t.rowid,a.operation,a.attempt,t.receipt IS NOT NULL{QUEUE}
         AND t.rowid>? AND (t.state='reserved' OR
            (t.state IN ('sent','unknown') AND t.receipt IS NOT NULL))
         AND NOT EXISTS(SELECT 1 FROM chat_requests q WHERE q.kind='plan'
            AND q.state IN ('item_pending','item_deferred') AND q.body->>'operation_id'=a.operation)
         ORDER BY t.rowid LIMIT 32"
    ))?;
    let rows = query.query_map([after], |r| {
        Ok(
            json!({"cursor":r.get::<_,i64>(0)?,"operation_id":r.get::<_,String>(1)?,
              "attempt":r.get::<_,String>(2)?,"received":r.get::<_,bool>(3)?}),
        )
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
}

// The caller has already persisted the terminal decision in this
// transaction. A prior approval cannot override a later declined review.
pub(super) fn cancel_declined(db: &Connection) -> Result<()> {
    // A disclosure may have required approval before a manager reservation
    // existed. Close that item's visible receipt without creating an attempt.
    let waiting = db.prepare(
        "SELECT s.id,s.request,m.operation_id,q.state FROM chat_requests q
         JOIN dispatch_call_items m ON m.operation_id=q.body->>'operation_id' AND m.call_id=q.call_id
         JOIN dispatch_sources s ON s.id=m.source_id AND s.request=q.turn AND s.audience=q.identity AND s.session=q.session
         WHERE q.kind='plan' AND q.state IN ('denied','cancelled','revoked','expired')
           AND q.body->>'$.effect.waiting_constraints' IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM dispatch_actions a WHERE a.operation=m.operation_id)"
    )?.query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source, parent, op, state) in waiting {
        record_dispatch_update(
            db,
            &source,
            &parent,
            &op,
            &json!({"operation_id":op,"state":state}),
        )?;
    }
    let declined = db
        .prepare(&format!(
            "SELECT a.operation,a.attempt{QUEUE} AND t.state IN ('reserved','completed')
        AND (a.operation,a.attempt) IN (
            SELECT q.body->>'operation_id',q.body->>'manager_attempt' FROM chat_requests q
            WHERE q.kind='plan' AND q.state IN ('denied','cancelled','revoked','expired')
               AND q.body->>'manager_attempt' IS NOT NULL)
        AND NOT EXISTS(SELECT 1 FROM dispatch_actions d WHERE d.action='root' AND d.operation=a.operation)"
        ))?
        .query_map([], |r| {
            Ok(json!({"operation_id":r.get::<_,String>(0)?,"attempt":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for target in declined {
        let job = Job::load(db, &target)?;
        if job.state == "reserved" {
            job.binding.item().cancel(db, Manager, &job.attempt)?;
        }
        job.update(db, "denied", None, Some("review_declined"))?;
    }
    Ok(())
}

pub(in crate::store::work) fn recover(db: &Connection) -> Result<()> {
    cancel_declined(db)?;
    let pending = db
        .prepare(&format!(
            "SELECT a.operation,a.attempt{QUEUE}
            AND t.state='sent' AND t.receipt IS NULL"
        ))?
        .query_map([], |r| {
            Ok(json!({"operation_id":r.get::<_,String>(0)?,"attempt":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for target in pending {
        let job = Job::load(db, &target)?;
        job.binding.item().unknown(db, Manager, &job.attempt)?;
        job.update(db, "reconcile", None, Some("manager_reply_unknown"))?;
    }
    assignment::recover_attention(db)
}

impl Job {
    fn load(db: &Connection, target: &Value) -> Result<Self> {
        db.query_row(
            &format!(
                "SELECT a.uid,a.source,a.slot,a.operation,a.attempt,t.state,t.receipt,
            s.request,i.constraints_json,m.call_id,m.assignment_ref{QUEUE} AND a.operation=? AND a.attempt=?"
            ),
            params![field(target, "operation_id")?, field(target, "attempt")?],
            |r| {
                Ok(Self {
                    binding: Binding {
                        uid: r.get(0)?,
                        source: r.get(1)?,
                        slot: r.get::<_, i64>(2)? as u64,
                    },
                    operation: r.get(3)?,
                    attempt: r.get(4)?,
                    state: r.get(5)?,
                    receipt: r
                        .get::<_, Option<String>>(6)?
                        .map(stored_json)
                        .transpose()?,
                    parent: r.get(7)?,
                    constraints: stored_json(r.get(8)?)?,
                    call: r.get(9)?,
                    assignment:r.get(10)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("stale_dispatch_attempt".into()))
    }

    fn update(
        &self,
        db: &Connection,
        state: &str,
        goal: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Value> {
        let change =
            json!({"operation_id":self.operation,"state":state,"goal":goal,"reason":reason});
        if self.call.is_none() && self.assignment.is_none() {
            return secretary::api_dispatch::manager_update(db, &self.operation, &change);
        }
        let changed = record_dispatch_update(
            db,
            &self.binding.source,
            &self.parent,
            &self.operation,
            &change,
        )?;
        if let Some(id) = self.assignment.as_deref() {
            assignment::refresh_attention(db, id, now_ms())?;
        }
        Ok(json!({"update":change,"changed":changed,"request_id":self.parent}))
    }

    // A paused or offline service can re-use this unsent reservation. A
    // changed issuer, appointment or approval cannot acquire a new grant.
    fn blocked(&self, db: &Transaction<'_>, err: Error) -> Result<ControlOutcome> {
        if matches!(err, Error::Storage(_)) {
            return Err(err);
        }
        let reason = err.code();
        let state = match reason {
            "manager_project_paused" | "manager_offline" => "blocked",
            "project_execution_authorization_required" | "dependency_receipt_required"
                if self.call.is_none() && self.assignment.is_none() =>
            {
                "blocked"
            }
            "manager_review_pending" => return Ok(ControlOutcome::plain(Value::Null)),
            "review_required" => {
                // A new disclosure can race the original reservation or
                // the eventual reply. Preserve the send fence in either
                // case; approval must never generate a second consultation.
                if let Some(reply) = &self.receipt {
                    self.binding
                        .item()
                        .complete(db, Manager, &self.attempt, reply)?;
                }
                let mut limits = self.constraints.clone();
                limits["reviewed"] = json!(false);
                limits["review_sources"] = receipt(db, &self.parent)?["review_sources"].clone();
                let mut out = requests::v2::manager_review(db, &self.operation, &limits)?;
                out.value = self.update(db, "needs_review", None, Some("review_required"))?;
                return Ok(out);
            }
            _ => {
                self.binding.item().cancel(db, Manager, &self.attempt)?;
                "denied"
            }
        };
        Ok(ControlOutcome::plain(self.update(
            db,
            state,
            None,
            Some(reason),
        )?))
    }

    fn check_source(&self, db: &Connection) -> Result<()> {
        let origin = receipt(db, &self.parent)?;
        if origin["dispatch_protocol"] != 2
            || origin["parent_turn"].is_string()
            || origin["source"] != "local_human_composer"
            || origin["model"]["origin"] != "secretary"
            || origin["cancelling"] == true
            || origin["reason"] == "cancelled"
            || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM dispatch_sources s
                JOIN dispatch_call_items m ON s.id=m.source_id
                JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session
                JOIN personal_turns t ON t.request_id=c.turn AND t.identity=s.audience
                WHERE s.id=?1 AND s.issuer='0' AND s.device='local' AND s.sealed=1
                  AND s.request=?2 AND s.session=?3 AND s.original=?4 AND s.audience=?5
                  AND m.operation_id=?6 AND c.tool IN ('chat_goal','chat_order')
                  AND (c.turn=s.request OR (t.body->>'parent_turn'=s.request
                    AND t.body->>'resume_id'=c.turn AND t.body->>'session'=s.session
                    AND (m.question_id IS NULL OR t.body->>'root_question_id'=m.question_id))))",
                params![
                    self.binding.source,
                    self.parent,
                    field(&origin, "session")?,
                    field(&origin, "text")?,
                    field(&origin["to"], "identity")?,
                    self.operation
                ],
                |r| r.get::<_, bool>(0),
            )?
        {
            return conflict("missing_authenticated_instruction");
        }
        current(db, &origin)?;
        Ok(())
    }

    fn inspect(&self, db: &Connection) -> Result<Value> {
        let last = db
            .query_row(
                "SELECT state FROM chat_requests WHERE kind='plan'
                AND body->>'operation_id'=? AND (? IS NULL OR body->>'manager_attempt'=?)
                ORDER BY seq DESC LIMIT 1",
                params![self.operation, self.assignment, self.attempt],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        match last.as_deref() {
            Some("item_pending" | "item_deferred") => conflict("manager_review_pending"),
            Some("denied" | "expired" | "revoked" | "cancelled") => conflict("review_declined"),
            _ => self.current_context(db),
        }
    }

    fn current_context(&self, db: &Connection) -> Result<Value> {
        if self.call.is_some() {
            self.check_source(db)?;
        }
        let limits = &self.constraints;
        let project = field(limits, "project")?;
        let uid = &self.binding.uid;
        let manager = field(limits, "manager")?;
        let active = director::appointment(db)?;
        if active["agent"] != manager
            || active["epoch"] != limits["manager_epoch"]
            || limits["manager_identity"] != address::person(db, manager)?.address.identity
            || !director::authority::permits_dispatch(&active["policy"], project, uid, now_ms())
        {
            return conflict("appointment_changed");
        }
        let create: action::Create = decode(limits["create"].to_string())?;
        if create.item != self.binding.slot as i64 + 1
            || create.route != action::Route::Appointed
            || create.project_ref.as_ref() != Some(uid)
            || limits["project_ref"] != *uid
            || knowledge::uid(db, project)? != *uid
        {
            return conflict("dispatch_item_changed");
        }
        let project_row = Store::query_project(db, project)?
            .ok_or_else(|| Error::Conflict("project_not_found".into()))?;
        if project_row.status == "paused"
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_pauses WHERE uid=?)",
                [uid],
                |r| r.get::<_, bool>(0),
            )?
        {
            return conflict("manager_project_paused");
        }
        if project_row.status != "active" {
            return conflict("project_not_active");
        }
        let board = Board::load(db, &project_row)?;
        if let Some(call) = &self.call {
            let origin = receipt(db, &self.parent)?;
            let mut live = requests::v2::constraints(db, &origin, &create)?;
            live["reviewed"] = limits["reviewed"].clone();
            live["review_sources"] = limits["review_sources"].clone();
            if live != *limits {
                return conflict("dispatch_item_changed");
            }
            if limits["reviewed"] == true {
                requests::v2::check_sources(db, &origin, call, &limits["review_sources"])?;
            } else if origin["review_required"] == true
                || create.review == action::Review::BeforeDispatch
            {
                return conflict("review_required");
            }
        } else if self.assignment.is_some() {
            assignment::issuance::validate(db, &self.operation, limits, false)?;
        } else {
            secretary::api_dispatch::check_manager(db, &self.operation)?;
        }
        let selected = &limits["resolved_assignee"];
        let owner = if selected.is_object() {
            field(selected, "agent")?
        } else {
            if create.assignee_ref.is_some() {
                return conflict("stale_appointment");
            }
            board
                .leader
                .as_deref()
                .ok_or_else(|| Error::Conflict("leader_not_appointed".into()))?
        };
        let person = address::person(db, owner)?.address;
        let term = if selected.is_object() {
            &selected["appointment"]
        } else {
            &limits["appointment"]
        };
        if term.is_null()
            || !board.seats.contains_key(owner)
            || (selected.is_object() && selected["identity"] != person.identity)
        {
            return conflict("stale_appointment");
        }
        // Personal handoffs were revalidated against the live office and
        // service revision by constraints above. Only the project API needs
        // the secretary's separate standing creation grant.
        let version = if self.assignment.is_some() {
            // Issuance checked the original ticket against this service.
            // The host itself must launch against the current revision.
            secretary::Service::load(db)?.version()
        } else if self.call.is_some() {
            limits["manager_version"]
                .as_i64()
                .ok_or_else(|| Error::Conflict("manager_service_changed".into()))?
        } else {
            secretary::dispatch_access(db, project, uid)?
                .ok_or_else(|| Error::Conflict("manager_not_authorized".into()))?
        };
        // An API manager recommends one sealed creation. A new, unrelated
        // order does not change the recipient, policy or execution grant
        // rechecked above. Older persisted replies included the board
        // revision in the reference. Reproduce only their original encoding.
        let bound_version = if self.call.is_some() {
            Some(board.version)
        } else {
            self.receipt
                .as_ref()
                .and_then(|reply| reply["ticket"]["board_version"].as_u64())
                .filter(|v| *v <= board.version)
        };
        let reference = sha256_hex(
            &match bound_version {
                Some(v) => json!([self.operation, uid, owner, person.identity, term, v]),
                None => json!([self.operation, uid, owner, person.identity, term]),
            }
            .to_string(),
        );
        let mut ticket = json!({"operation_id":self.operation,"attempt":self.attempt,
            "manager":manager,"epoch":active["epoch"],"version":limits["manager_version"],
            "assignee_ref":reference,"agent":owner,"identity":person.identity,
            "appointment":term});
        if let Some(v) = bound_version {
            ticket["board_version"] = json!(v);
        }
        if let Some(id) = &self.assignment {
            ticket["assignment_ref"] = json!(id);
            ticket["assignment_revision"] = limits["assignment_revision"].clone();
            if self.assignment_ticket(id)? != ticket {
                return conflict("manager_context_changed");
            }
        } else if self.call.is_none() {
            ticket["project_api"] = json!(true);
        }
        let assignee =
            json!({"assignee_ref":reference,"role":if board.leader(owner){"leader"}else{"member"}});
        let mut brief = create.safe_args();
        // These are the accepted item's shareable business fields. Local
        // attachments and write boundaries are deliberately absent.
        brief["outcome"] = json!(create.outcome);
        for (key, raw) in [
            ("scope", create.scope),
            ("acceptance", create.acceptance),
            ("verification", create.verification),
        ] {
            if let Some(raw) = raw {
                brief[key] = json!(raw)
            }
        }
        Ok(
            json!({"ticket":ticket,"service_version":version,"context":{"operation_id":self.operation,"author":manager,
            "epoch":active["epoch"],"project":project,"project_ref":uid,"board_version":board.version,
            "assignee":assignee,"item":brief}}),
        )
    }

    // No live reads or disclosure here. Reconstruct precisely the ticket
    // checked by the send fence from its immutable assignment proposal.
    fn assignment_ticket(&self, id: &str) -> Result<Value> {
        Self::frozen_ticket(
            id,
            &self.binding.uid,
            &self.operation,
            &self.attempt,
            &self.constraints,
        )
    }

    fn frozen_ticket(
        id: &str,
        uid: &str,
        operation: &str,
        attempt: &str,
        limits: &Value,
    ) -> Result<Value> {
        let selected = &limits["resolved_assignee"];
        let (agent, identity, term) = if selected.is_object() {
            (
                field(selected, "agent")?,
                field(selected, "identity")?,
                &selected["appointment"],
            )
        } else {
            (
                field(limits, "leader")?,
                field(limits, "leader_identity")?,
                &limits["appointment"],
            )
        };
        let reference = sha256_hex(&json!([operation, uid, agent, identity, term]).to_string());
        Ok(json!({"operation_id":operation,"attempt":attempt,
            "manager":limits["manager"],"epoch":limits["manager_epoch"],"version":limits["manager_version"],
            "assignee_ref":reference,"agent":agent,"identity":identity,"appointment":term,
            "assignment_ref":id,"assignment_revision":limits["assignment_revision"]}))
    }

    fn validate_ticket(&self, db: &Connection, ticket: &Value) -> Result<Value> {
        let fresh = self.inspect(db)?;
        if fresh["ticket"] != *ticket {
            return conflict("manager_context_changed");
        }
        Ok(fresh)
    }

    fn check_advice(ticket: &Value, args: &Value) -> Result<()> {
        models::check_fields(args, &["operation_id", "assignee_ref", "recommendation"])?;
        if args["assignee_ref"] != ticket["assignee_ref"]
            || !matches!(
                args["recommendation"].as_str(),
                Some("as_requested" | "needs_review")
            )
        {
            return invalid("invalid_manager_advice");
        }
        Ok(())
    }

    fn tool(&self, db: &Connection, req: &Value, verification: Option<&Value>) -> Result<Value> {
        let ticket = &req["ticket"];
        let args = &req["args"];
        let is_submit = req["tool"] == "manager_submit";
        if req["actor"] != ticket["manager"]
            || args["operation_id"] != self.operation
            || !crate::store::manager_tools::allows(
                crate::store::manager_tools::DELEGATED,
                req["tool"].as_str().unwrap_or_default(),
                None,
            )
        {
            return conflict("service_operation_denied");
        }
        if !is_submit {
            models::check_fields(args, &["operation_id", "view"])?;
            if self.state != "sent" || self.receipt.is_some() {
                return conflict("manager_request_expired");
            }
            let fresh = self.validate_ticket(db, ticket)?;
            let context = &fresh["context"];
            return match args["view"].as_str() {
                Some("item") => Ok(json!({"operation_id":self.operation,"item":context["item"]})),
                Some("assignee") => {
                    Ok(json!({"operation_id":self.operation,"assignee":context["assignee"]}))
                }
                _ => invalid("invalid_chat_view"),
            };
        }
        Self::check_advice(ticket, args)?;
        let mut reply = json!({"ticket":ticket,"submission":args});
        // Only the authenticated batch path can supply this metadata. The
        // ordinary recommendation and all issuance/review checks stay intact.
        if let Some(selected) = verification {
            reply["verification"] = selected.clone();
        }
        let replay = self.receipt.as_ref() == Some(&reply);
        if !replay {
            let late = self.assignment.is_some() && self.state == "unknown";
            if (self.state != "sent" && !late) || self.receipt.is_some() {
                return conflict("conflicting_dispatch_receipt");
            }
            if let Some(id) = &self.assignment {
                if self.assignment_ticket(id)? != *ticket {
                    return conflict("manager_context_changed");
                }
            }
            // Authenticate and save the reply first. The separate finish
            // transaction rechecks the live term, recipient and all grants
            // even when these changed while the manager was responding.
            self.binding
                .item()
                .record_reply(db, Manager, &self.attempt, &reply)?;
            if late {
                // The exact ticket above recovered a recommendation, not a
                // grant. Return only this attempt to the received queue.
                // A sent slot with a receipt cannot be sent or inspected
                // by a new host. Finish still rechecks the entire mandate.
                if db.execute("UPDATE dispatch_attempts SET state='sent'
                    WHERE operation=? AND action='manager' AND attempt=? AND state='unknown' AND receipt=?",
                    params![self.operation,self.attempt,reply.to_string()])?!=1{
                    return conflict("conflicting_dispatch_receipt")
                }
                if let Some(id) = self.assignment.as_deref() {
                    assignment::refresh_attention(db, id, now_ms())?;
                }
            }
        }
        Ok(json!({"operation_id":self.operation,"recorded":true,"replay":replay}))
    }

    fn finish(&self, tx: &Transaction<'_>) -> Result<ControlOutcome> {
        if matches!(self.state.as_str(), "completed" | "cancelled") {
            return Ok(ControlOutcome::plain(
                json!({"replay":true,"update":last_update(tx,&self.operation)?}),
            ));
        }
        let Some(reply) = &self.receipt else {
            let (state, reason) = match self.state.as_str() {
                "sent" => {
                    self.binding.item().unknown(tx, Manager, &self.attempt)?;
                    ("reconcile", "manager_reply_unknown")
                }
                "reserved" => {
                    if let Err(e) = self.inspect(tx) {
                        return self.blocked(tx, e);
                    }
                    ("blocked", "manager_offline")
                }
                _ => return Ok(ControlOutcome::plain(Value::Null)),
            };
            return Ok(ControlOutcome::plain(self.update(
                tx,
                state,
                None,
                Some(reason),
            )?));
        };
        let ticket = &reply["ticket"];
        if let Err(err) = self.validate_ticket(tx, ticket) {
            return self.blocked(tx, err);
        }
        // Commit the original manager attempt with exactly one local
        // effect. The root writer itself requires a completed manager
        // attempt. Rolling back this savepoint preserves only the advice.
        tx.execute_batch("SAVEPOINT manager_root")?;
        self.binding
            .item()
            .complete(tx, Manager, &self.attempt, reply)?;
        let result = match reply["submission"]["recommendation"].as_str() {
            Some("as_requested") => issuance::create(tx, &self.operation, &self.constraints),
            Some("needs_review")
                if (self.call.is_some() || self.assignment.is_some())
                    && self.constraints["reviewed"] == true =>
            {
                issuance::create(tx, &self.operation, &self.constraints)
            }
            Some("needs_review") if self.assignment.is_some() => {
                assignment_review(tx, &self.operation, &self.constraints)
            }
            Some("needs_review") if self.call.is_none() => {
                // A caller who already confirmed the same frozen effect
                // does not have to confirm it a second time.
                if self.constraints["create"]["review"] == "before_dispatch" {
                    issuance::create(tx, &self.operation, &self.constraints)
                } else {
                    Ok(ControlOutcome::plain(
                        json!({"state":"needs_review","reason":"manager_review_required"}),
                    ))
                }
            }
            Some("needs_review") => {
                requests::v2::manager_review(tx, &self.operation, &self.constraints)
            }
            _ => invalid("invalid_manager_advice"),
        };
        if result.is_err() {
            tx.execute_batch("ROLLBACK TO manager_root")?
        }
        tx.execute_batch("RELEASE manager_root")?;
        let mut outcome = match result {
            Ok(outcome) => outcome,
            Err(err) => return self.blocked(tx, err),
        };
        let value = &outcome.value;
        outcome.value = self.update(
            tx,
            field(value, "state")?,
            value["goal"].as_str(),
            value["reason"]
                .as_str()
                .or_else(|| value["blocked"].as_str()),
        )?;
        Ok(outcome)
    }
}

pub(in crate::store::work) fn validate_approval(
    tx: &Connection,
    operation: &str,
    attempt: &str,
    reply: &Value,
) -> Result<()> {
    let job = Job::load(tx, &json!({"operation_id":operation,"attempt":attempt}))?;
    if job.state != "completed"
        || job.receipt.as_ref() != Some(reply)
        || job.current_context(tx)?["ticket"] != reply["ticket"]
    {
        return conflict("manager_context_changed");
    }
    Ok(())
}

pub(super) fn approved_update(
    tx: &Transaction<'_>,
    operation: &str,
    attempt: &str,
    out: &mut ControlOutcome,
) -> Result<()> {
    let job = Job::load(tx, &json!({"operation_id":operation,"attempt":attempt}))?;
    let value = &out.value;
    let updated = job.update(
        tx,
        field(value, "state")?,
        value["goal"].as_str(),
        value["reason"]
            .as_str()
            .or_else(|| value["blocked"].as_str()),
    )?;
    if updated["changed"] == true {
        out.events
            .push(dispatch_update_event(&job.parent, &job.operation));
    }
    Ok(())
}

pub(in crate::store::work) fn handle(tx: &Transaction<'_>, req: &Value) -> Result<ControlOutcome> {
    let phase = field(req, "phase")?;
    if phase == "pending" {
        return Ok(ControlOutcome::plain(pending(
            tx,
            req["after"].as_i64().unwrap_or_default(),
        )?));
    }
    if req["ticket"].get("tickets").is_some() {
        return coordinated::handle(tx, req, phase).map(ControlOutcome::plain);
    }
    single(tx, req, phase)
}

fn single(tx: &Transaction<'_>, req: &Value, phase: &str) -> Result<ControlOutcome> {
    let job = Job::load(tx, &req["ticket"])?;
    let mut out = match phase {
        "finish" => job.finish(tx)?,
        "inspect" if job.state == "reserved" => match job.inspect(tx) {
            Ok(value) => ControlOutcome::plain(coordinated::inspect(tx, &job, value)?),
            Err(e) => job.blocked(tx, e)?,
        },
        "send" if job.state == "reserved" => {
            job.validate_ticket(tx, &req["ticket"])?;
            let (revision, _) = roles::service_seat(tx, "manager")?;
            // API tickets identify the original sealed operation. Its
            // continuous manager grant was checked by validate_ticket.
            let host_version = if job.assignment.is_some() {
                req.get("service_version")
                    .unwrap_or(&req["ticket"]["version"])
            } else {
                &req["ticket"]["version"]
            };
            if (job.call.is_some() || job.assignment.is_some()) && *host_version != revision {
                return conflict("manager_service_changed");
            }
            job.binding.item().sent(tx, Manager, &job.attempt)?;
            if let Some(id) = job.assignment.as_deref() {
                assignment::refresh_attention(tx, id, now_ms())?;
            }
            ControlOutcome::plain(json!({"sent":true}))
        }
        "live" if job.state == "sent" && job.receipt.is_none() => {
            let fresh = job.validate_ticket(tx, &req["ticket"])?;
            let mut out = json!({"valid":true});
            if job.assignment.is_some() {
                // The frozen ticket and the running seat must be checked
                // against one snapshot. A separate RoleLaunch can race a
                // grant change for an unrelated project after this commit.
                let version = fresh["service_version"]
                    .as_i64()
                    .ok_or_else(|| Error::Conflict("manager_service_changed".into()))?;
                out["service_version"] = json!(version);
                out["seat"] = roles::launch(tx, None, "manager", Some(version))?.value;
            }
            ControlOutcome::plain(out)
        }
        "tool" => ControlOutcome::plain(job.tool(tx, req, None)?),
        _ => return conflict("stale_dispatch_attempt"),
    };
    if out.value["changed"] == true {
        if job.call.is_some() || job.assignment.is_some() {
            out.events
                .push(dispatch_update_event(&job.parent, &job.operation));
        } else if out.events.is_empty() {
            out.events.push(StoreEvent {
                project_name: field(&job.constraints, "project")?.to_owned(),
                kind: "work_changed".into(),
                agent_id: None,
                payload: json!({}),
            });
        }
    }
    Ok(out)
}
