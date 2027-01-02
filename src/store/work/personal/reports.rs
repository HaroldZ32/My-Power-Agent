//! A board transaction produces immutable event references. The secretary
//! consumes those references independently of subscriptions and open clients.
//! A personal receipt can exist without a model, a running host or a live UI.
use super::*;
use crate::store::dispatch::OrderEvent;

pub(in crate::store::work) mod answers;
mod audience;
mod delivery;
pub(in crate::store::work) mod members;
pub(in crate::store::work) mod origin;
mod references;
pub(super) use references::{by_reference, references};
mod parked;
pub(super) use parked::recover_waits;

use audience::Route;
pub(in crate::store::work) use delivery::consume;

const USER: &str = "human:0";
const SUBMITTED: &str = "root_submitted";
const FAILED: &str = "root_failed";
const QUESTION: &str = "root_question";
const SCOPE: &str = "root_scope";
const RECONCILE: &str = "root_reconcile";
const FILTER: &str = "audience='human:0' AND kind IN
    ('root_submitted','root_failed','root_question','root_scope','root_reconcile','member_question')";

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Fact {
    root: String,
    kind: String,
    object: String,
    version: u64,
}

fn reference(order: &Order) -> Option<Fact> {
    if order.run.is_some() {
        return None;
    }
    let root = order.parent.as_ref().unwrap_or(&order.id).to_owned();
    let revision = order.report_version.unwrap_or(order.version);
    let fact = |kind: &str, object: String, version| Fact {
        root: root.clone(),
        kind: kind.to_owned(),
        object,
        version,
    };
    if order.state == "WAITING" {
        if let Some(run) = &order.reconciliation {
            // A child may also have an unknown external receipt. Its Leader
            // cannot assert that a provider caused no side effect.
            return Some(fact(RECONCILE, run.clone(), revision));
        }
    }
    if order.state == "WAITING" && order.scope_request["status"] == "pending" {
        // A request still inside a leader's write boundary belongs to the
        // leader, regardless of how many siblings are waiting.
        let q = &order.scope_request;
        return (q["requires_user"] == true && q["version"] == order.version)
            .then_some(())
            .and_then(|_| {
                Some(fact(
                    SCOPE,
                    q["scope_id"].as_str()?.to_owned(),
                    order.version,
                ))
            });
    }
    if order.parent.is_some() {
        return None;
    }
    match order.state.as_str() {
        "SUBMITTED" => {
            // A manual submission has no Run. Its revision, evidence and
            // artifact names still identify this exact submission.
            let id = order.delivery_run.clone().unwrap_or_else(|| {
                sha256_hex(
                    &json!([
                        order.id,
                        revision,
                        order.result,
                        order.commit,
                        order.snapshot_id,
                        order.artifact_id
                    ])
                    .to_string(),
                )
            });
            Some(fact(SUBMITTED, id, revision))
        }
        // delivery_run can still be the *previous* successful submission
        // after rework. A final failure belongs to this root and revision.
        "FAILED" => Some(fact(FAILED, order.id.clone(), revision)),
        "WAITING"
            if order.meeting_waits.is_empty()
                && order.staffing_waits.is_empty()
                && !order.issue_wait =>
        {
            let q = order.reportable_question()?;
            Some(fact(
                QUESTION,
                q["question_id"].as_str()?.to_owned(),
                q["version"].as_u64()?,
            ))
        }
        _ => None,
    }
}

/// Stable business identity shared by the local receipt, briefing and
/// review. The outbox cursor is private to the consumer.
pub(in crate::store::work) fn result_ref(o: &Order) -> Option<Value> {
    let f = reference(o)?;
    Some(json!({"order_id":f.root,"kind":f.kind,"object":f.object,"revision":f.version}))
}

fn facts(b: &Board) -> BTreeSet<Fact> {
    let closed: BTreeSet<_> = b
        .orders
        .iter()
        .filter(|o| o.parent.is_none() && matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED"))
        .map(|o| o.id.as_str())
        .collect();
    b.orders
        .iter()
        .filter_map(reference)
        .filter(|item| !closed.contains(item.root.as_str()))
        .collect()
}

pub(in crate::store::work) fn interested(db: &Connection, uid: &str, b: &Board) -> Result<bool> {
    if b.orders
        .iter()
        .any(|o| matches!(o.state.as_str(), "SUBMITTED" | "WAITING" | "FAILED"))
    {
        return Ok(true);
    }
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM order_events WHERE uid=? AND {FILTER}
        AND state IN ('pending','visible','acked'))"
        ),
        [uid],
        |r| r.get(0),
    )?)
}

pub(in crate::store::work) fn changes(
    db: &Connection,
    uid: &str,
    before: &Board,
    after: &Board,
) -> Result<()> {
    let old = facts(before);
    let current = facts(after);
    let mut refresh = false;
    for prev in old.difference(&current) {
        origin::retire(db, uid, prev)?;
        let status = match after
            .orders
            .iter()
            .find(|o| o.id == prev.root)
            .map(|o| o.state.as_str())
        {
            Some("ACCEPTED") => "accepted",
            Some("CANCELLED") | None => "cancelled",
            _ => "superseded",
        };
        let previous: Option<(i64, Option<String>)> = db
            .query_row(
                "SELECT seq,visible_ref FROM order_events WHERE uid=? AND order_id=? AND kind=?
             AND object=? AND version=? AND audience=? AND state IN ('pending','visible','acked')",
                params![
                    uid,
                    prev.root,
                    prev.kind,
                    prev.object,
                    i64::try_from(prev.version)
                        .map_err(|_| Error::Conflict("invalid_order_version".into()))?,
                    USER
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((seq, key)) = previous {
            refresh |= key.is_some();
            delivery::retire(db, seq, key.as_deref(), status)?;
        }
    }
    if refresh {
        // Invalidate an open receipt even when the new state (such as
        // acceptance) deliberately has no second result to deliver.
        db.execute(
            "INSERT INTO secretary_events(uid,project,kind,body)
            SELECT uid,project,'order_result_changed','{}' FROM project_instances WHERE uid=?",
            [uid],
        )?;
    }
    for next in current.difference(&old) {
        next.enqueue(db, uid)?;
    }
    Ok(())
}

impl Fact {
    fn enqueue(&self, db: &Connection, uid: &str) -> Result<()> {
        OrderEvent {
            uid,
            order_id: &self.root,
            kind: &self.kind,
            object: &self.object,
            version: self.version,
            audience: USER,
        }
        .enqueue(db)?;
        origin::queue(db, uid, self)?;
        Ok(())
    }
}

struct Event {
    seq: i64,
    uid: String,
    fact: Fact,
    state: String,
    key: Option<String>,
}

const SELECT_EVENT: &str =
    "SELECT seq,uid,order_id,kind,object,version,state,visible_ref,created_ms FROM order_events";

fn event(r: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    Ok(Event {
        seq: r.get(0)?,
        uid: r.get(1)?,
        fact: Fact {
            root: r.get(2)?,
            kind: r.get(3)?,
            object: r.get(4)?,
            version: {
                let v: i64 = r.get(5)?;
                u64::try_from(v).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, v))?
            },
        },
        state: r.get(6)?,
        key: r.get(7)?,
    })
}

impl Event {
    fn load(db: &Connection, t: &Value) -> Result<Option<Self>> {
        let Some(seq) = t["result_event"].as_i64() else {
            return Ok(None);
        };
        Ok(db
            .query_row(
                &format!("{SELECT_EVENT} WHERE seq=?1 AND visible_ref=?2 AND {FILTER}"),
                params![seq, field(t, "request_id")?],
                event,
            )
            .optional()?)
    }

    /// Re-read facts under the current project instance and authority.
    /// Never reconstruct an instruction from the originating chat.
    fn resolve(&self, db: &Connection) -> Result<Option<Report>> {
        self.project(db, true)
    }

    fn project(&self, db: &Connection, include_body: bool) -> Result<Option<Report>> {
        self.project_view(db, include_body, false)
    }

    fn project_view(
        &self,
        db: &Connection,
        include_body: bool,
        review: bool,
    ) -> Result<Option<Report>> {
        let Some(project) = db
            .query_row(
                "SELECT project FROM project_instances WHERE uid=?",
                [&self.uid],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let Some(p) = Store::query_project(db, &project)?
            .filter(|p| matches!(p.status.as_str(), "active" | "paused"))
        else {
            return Ok(None);
        };
        let board = Board::load(db, &p)?;
        let Some(route) = audience::access(db, &self.uid, &p, &self.fact.root, &board)? else {
            return Ok(None);
        };
        let Some(root) = board
            .orders
            .iter()
            .find(|o| o.id == self.fact.root && o.parent.is_none())
        else {
            return Ok(None);
        };
        let mut report = json!({"instance":self.uid,"project":project,"order_id":root.id,"state":root.state,"version":root.version,
            "kind":self.fact.kind,"object":self.fact.object,"revision":self.fact.version});
        let member = self.fact.kind == members::KIND;
        if member {
            let Some((child, question)) = self.fact.question_subject() else {
                return Ok(None);
            };
            report["root_order_id"] = json!(root.id);
            report["order_id"] = json!(child);
            report["object"] = json!(question);
            // A closed referral describes the original child, never the
            // current state of the leader's unrelated root work.
            let Some(order) = board
                .orders
                .iter()
                .find(|o| o.id == child && o.parent.as_ref() == Some(&root.id))
            else {
                return Ok(None);
            };
            report["state"] = json!(order.state);
            report["version"] = json!(order.version);
        }
        if matches!(self.state.as_str(), "accepted" | "cancelled" | "superseded") {
            report["status"] = json!(self.state);
            if review && (member || self.fact.kind == QUESTION) && self.state == "superseded" {
                if let Some(saved) = answers::recorded(db, self, &project)? {
                    report["answer_receipt"] = saved;
                }
            }
            return Ok(Some(Report {
                view: report,
                route: Route::LocalOnly,
            }));
        }
        if !matches!(self.state.as_str(), "pending" | "visible" | "acked")
            || matches!(root.state.as_str(), "ACCEPTED" | "CANCELLED")
            || member && !answers::enabled()
        {
            return Ok(None);
        }
        let target = if member {
            members::target(&board, &self.fact)
        } else {
            board
                .orders
                .iter()
                .find(|o| reference(o).as_ref() == Some(&self.fact))
        };
        let Some(target) = target else {
            return Ok(None);
        };
        let route = if member {
            report["forwarded_by"] = json!(root.owner);
            Route::LocalOnly
        } else {
            report["result_ref"] = json!(result_ref(target));
            route
        };
        report["status"] = json!("current");
        report["target"] = json!(target.id);
        report["owner"] = json!(target.owner);
        if !include_body {
            return Ok(Some(Report {
                view: report,
                route,
            }));
        }
        report["outcome"] = json!(report_text(&root.outcome));
        match self.fact.kind.as_str() {
            SUBMITTED => {
                report["evidence"] = json!(external_report_text(
                    target.result.as_deref().unwrap_or_default()
                ));
                report["submission"] = json!({"run":target.delivery_run,"commit":target.commit,"snapshot":target.snapshot_id});
                if let Some(link) = promotion::snapshot_link(db, &self.uid, &p, &board, target)? {
                    report["submission"]["verified_candidate"] = link;
                }
            }
            QUESTION | members::KIND => {
                let q = target.reportable_question().unwrap_or_default();
                report["question"] = json!(report_text(q["question"].as_str().unwrap_or_default()));
                let opts = &q["options"];
                if let Ok(valid) = questions::options(&opts["choices"], opts) {
                    let choices: Vec<_> = valid["choices"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(report_text)
                        .collect();
                    report["options"] = json!({"choices":choices,"multiple":valid["multiple"],"recommended":valid["recommended"]});
                }
                // Only a local display requests this proof. No model
                // summary, notification or project broadcast needs it.
                if review {
                    if let Some(pin) = answers::review(db, self, &p, &board)? {
                        report["answer_review"] = pin;
                    }
                }
            }
            SCOPE => {
                let scope = &target.scope_request;
                report["question"] =
                    json!(report_text(scope["reason"].as_str().unwrap_or_default()));
                report["scope_change"] = json!({"previous_count":scope["previous"].as_array().map_or(0, Vec::len),
                    "requested_count":scope["write_paths"].as_array().map_or(0, Vec::len),"extends_goal":scope["extend_goal"]==true});
            }
            FAILED => report["failure"] = json!(external_report_text(&target.note)),
            RECONCILE => report["reconcile_required"] = json!(true),
            _ => return Ok(None),
        }
        Ok(Some(Report {
            view: report,
            route,
        }))
    }
}

struct Report {
    view: Value,
    route: Route,
}

// Work fields already have a byte limit at admission. A second cutoff
// could sever a digest, an option, or a caveat in the middle, presenting
// different evidence to the user and the summarizer than the board has.
fn external_report_text(value: &str) -> String {
    external_text(value)
        .map(|s| report_text(&s))
        .unwrap_or_else(|_| "[withheld]".into())
}

fn report_text(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !people::unsafe_char(*c) && !c.is_control())
        .collect()
}

pub(super) fn validate(db: &Connection, turn: &Value) -> Result<Value> {
    let Some(event) = Event::load(db, turn)? else {
        return conflict("report_unavailable");
    };
    let Some(report) = event.resolve(db)?.filter(|r| r.route == Route::Secretary) else {
        return conflict("report_unavailable");
    };
    // Summaries never need the issuing instruction, the original
    // outcome or a private board path, even if the two texts coincide.
    let mut facts = report.view;
    facts.as_object_mut().unwrap().remove("outcome");
    Ok(facts)
}

/// The permission that made a report visible can be revoked while the user
/// is typing, without changing the board version. Check it in the write.
pub(in crate::store::work) fn check_answer(
    db: &Connection,
    project: &str,
    actor: &str,
    req: &Value,
) -> Result<()> {
    if actor != "0" || req.get("_device").is_some() {
        return invalid("requires_local_admin");
    }
    let turn = receipt(db, field(req, "order_report")?)?;
    peer(db, &turn)?;
    let Some(event) = Event::load(db, &turn)? else {
        return conflict("report_unavailable");
    };
    let member = event.fact.kind == members::KIND;
    let Some(report) = event.project_view(db, true, member)? else {
        return conflict("report_unavailable");
    };
    let q = report.view;
    if turn["source"] != "order_result"
        || !(q["kind"] == QUESTION || member)
        || (member
            && (!q["answer_review"].is_object() || q["answer_review"] != req["answer_review"]))
        || q["status"] != "current"
        || q["project"] != project
        || q["instance"] != req["expected_instance"]
        || q["order_id"] != req["id"]
        || q["object"] != req["question_id"]
        || q["revision"] != req["question_revision"]
    {
        return conflict("stale_child_question");
    }
    Ok(())
}

pub(super) fn display(db: &Connection, t: &mut Value) -> Result<()> {
    display_with_review(db, t, answers::enabled())
}

pub(super) fn display_with_review(db: &Connection, t: &mut Value, review: bool) -> Result<()> {
    if !t["result_event"].is_number() {
        return Ok(());
    }
    let report = match Event::load(db, t)? {
        Some(e) if e.fact.kind == members::KIND && (!review || t["source"] != "order_result") => {
            None
        }
        Some(e) => e.project_view(db, true, review && t["source"] == "order_result")?,
        None => None,
    };
    if let Some(r) = report {
        if r.view["status"] != "current" {
            t["answer"] = Value::Null;
        }
        t["order_receipt"] = r.view;
    } else {
        t["order_receipt"] = json!({"status":"unavailable"});
        t["answer"] = Value::Null;
    }
    Ok(())
}

pub(super) fn finish(db: &Connection, turn: &Value, request: &Value) -> Result<Value> {
    let key = field(turn, "request_id")?;
    let answer = if request["action"] == "personal.finish"
        && turn["cancelling"] != true
        && request["reason"].is_null()
        && current(db, turn).is_ok()
    {
        request["answer"].as_str().filter(|a| !a.trim().is_empty())
    } else {
        None
    };
    db.execute(
        "UPDATE personal_turns SET status='done',updated_ms=?1,
        body=json_set(json_remove(body,'$.progress.wake','$.progress.wait','$.cancelling'),
        '$.answer',?2,'$.progress.stage','receipt') WHERE request_id=?3",
        params![now_ms(), answer, key],
    )?;
    let mut done = receipt(db, key)?;
    display(db, &mut done)?;
    Ok(done)
}
