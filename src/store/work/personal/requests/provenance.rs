//! This policy depends only on the platform's data origin. Model prose,
//! titles and model-provided permission flags cannot affect it.
use super::*;

pub(super) fn contains_body(view: &str, result: &Value) -> bool {
    let nonempty = |field: &str| result[field].as_array().is_some_and(|a| !a.is_empty());
    match view {
        // These projections are built from the local directory and structured
        // state. None includes work descriptions or retrieved notes.
        "people" | "projects" | "team_names" | "team_leader" | "team_count" | "team_load"
        | "team_members" | "staff_config" | "models" | "candidates" | "coordination"
        | "history" | "deliveries" => false,
        "residents" => result["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["last_error"].as_str().is_some_and(|e| !e.is_empty())),
        // Queue rows only contain status. Explicit order detail includes the
        // outcome, scope and acceptance text.
        "progress" | "attention" => {
            // Older persisted pages included titles. Do not re-inject them
            // as reusable platform facts when resuming after an upgrade.
            result["order"].is_object()
                || ["orders", "lines"].iter().any(|field| {
                    result[*field]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|row| row["title"].is_string() || row["outcome"].is_string())
                })
        }
        "reports" if result["report_ref"].is_string() => {
            result["items"][0]["reconcile_required"] != true
        }
        // The local starting snapshot has no authored description. Only
        // the store's exact baseline projection is metadata. Historical
        // pages, excerpts and unknown fields still require effect review.
        "versions" => {
            nonempty("lines")
                || result["items"].as_array().into_iter().flatten().any(|row| {
                    row["revision"] != 1
                        || row["action"] != "baseline"
                        || !row["note"].is_null()
                        || !row["outcome"].is_null()
                        || row.as_object().is_none_or(|o| {
                            o.keys().any(|key| {
                                !matches!(
                                    key.as_str(),
                                    "revision"
                                        | "is_head"
                                        | "action"
                                        | "snapshot_id"
                                        | "root"
                                        | "approved_revision"
                                        | "target_revision"
                                        | "order_id"
                                        | "order_version"
                                        | "created_ms"
                                        | "note"
                                        | "outcome"
                                )
                            })
                        })
                })
        }
        "reports" | "decisions" | "issues" | "issue_history" | "project_knowledge" | "meetings"
        | "tracking" | "relations" | "git_operations" => nonempty("items") || nonempty("lines"),
        "groups" => nonempty("orders") || nonempty("collaborating"),
        "delegations" => {
            result["active"].is_object()
                || nonempty("items")
                || nonempty("decisions")
                || nonempty("needs")
        }
        // New or unclassified projections are never presumed to be metadata.
        _ => true,
    }
}

impl Call<'_> {
    pub(super) fn record_disclosure(&self, resource: &Value, result: &Value) -> Result<()> {
        if result["state"] != "verified" || result["reused"] == true {
            return Ok(());
        }
        if resource["kind"] == "manager_metadata" && v2::direct::is_direct(self.turn) {
            // The manager view emits only immutable references and live
            // scheduling fields. No meeting text or submitted body is read.
            return Ok(());
        }
        // Only the store can assign this projection to roster pages of
        // the same operation. Historical reads remain disclosures.
        if self.tool == "chat_lookup"
            && resource["kind"] == "staffing"
            && resource["view"] == "staffing_draft_metadata"
        {
            return Ok(());
        }
        let view = match self.tool {
            "chat_lookup" => resource["view"].as_str().unwrap_or("unknown"),
            "chat_follow" => resource["kind"].as_str().unwrap_or("open_matters"),
            "assignment_read" if result["assignment"]["review_required"] == true => {
                "private_assignments"
            }
            _ => return Ok(()),
        };
        if !contains_body(view, result) {
            return Ok(());
        }
        // Explicit detail lookups register at the point where the
        // object and revision are known, before projecting any prose.
        if self.tool == "chat_lookup"
            && ((view == "reports" && result["report_ref"].is_string())
                || (matches!(view, "progress" | "attention") && result["order"].is_object()))
        {
            return Ok(());
        }
        self.mark_disclosure(resource, view, result)
    }

    pub(super) fn mark_disclosure(
        &self,
        resource: &Value,
        view: &str,
        result: &Value,
    ) -> Result<()> {
        let mut source =
            json!({"view":view, "call_id":self.id, "audience":self.turn["to"]["identity"]});
        for key in ["project", "instance"] {
            if let Some(value) = resource[key].as_str() {
                source[key] = json!(value);
            }
        }
        for key in ["version", "order_id", "report_ref", "revision"] {
            if !result[key].is_null() {
                source[key] = result[key].clone();
            }
        }

        // The caller holds the mailbox transaction. Store only references,
        // before the lookup result can be handed to any host. A failed write
        // aborts the entire call, including delivery to a resumed host.
        let parent = self.turn["parent_turn"].as_str().unwrap_or(self.key());
        let updates = self.db.execute(
            "UPDATE personal_turns SET body=json_insert(
                json_set(body,'$.review_required',json('true'),
                    '$.review_sources',json(coalesce(body->'review_sources','[]'))),
                '$.review_sources[#]',json(?1))
             WHERE request_id IN (?2,?3) AND identity=?4 AND body->>'session'=?5
               AND body->>'result_event' IS NULL",
            params![
                source.to_string(),
                self.key(),
                parent,
                field(&self.turn["to"], "identity")?,
                self.session()
            ],
        )?;
        if updates != 1 + usize::from(parent != self.key()) {
            return conflict("stale_chat_decision");
        }
        Ok(())
    }
}

/// Re-read the original authority on every use. In particular, a queued
/// continuation cannot keep a less restrictive copy of an earlier turn.
pub(in crate::store::work::personal) fn inherit(db: &Connection, turn: &mut Value) -> Result<()> {
    let Some(parent) = turn["parent_turn"].as_str() else {
        return Ok(());
    };
    let (review, sources) = db
        .query_row(
            "SELECT coalesce(body->>'review_required',0),body->'review_sources'
         FROM personal_turns WHERE request_id=? AND identity=? AND body->>'session'=?
           AND body->>'parent_turn' IS NULL AND body->>'result_event' IS NULL",
            params![
                parent,
                field(&turn["to"], "identity")?,
                field(turn, "session")?
            ],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("stale_chat_decision".into()))?;
    if review {
        turn["review_required"] = json!(true);
        turn["review_sources"] = sources.map(stored_json).transpose()?.unwrap_or_default();
    }
    Ok(())
}

/// A sibling can read a report while a plan is awaiting a decision. Only
/// disclosures made *after* this exact plan was recorded can be outside the
/// frozen envelope. Never remove those disclosures from the parent turn.
pub(super) fn check_review(
    db: &Connection,
    turn: &Value,
    request: &Value,
    decision: &Value,
) -> Result<()> {
    let saved = &request["envelope"];
    if turn["review_required"] != true {
        return if saved["review"] == "before_dispatch" {
            conflict("review_required")
        } else {
            Ok(())
        };
    }
    if decision["decision"] != "approve" {
        return conflict("review_required");
    }
    let Some(current) = turn["review_sources"].as_array().filter(|v| !v.is_empty()) else {
        return conflict("review_required");
    };
    let prior = match saved["review_sources"].as_array() {
        Some(v) if saved["review"] == "before_dispatch" && !v.is_empty() => v.as_slice(),
        None if saved.get("review_sources").is_none() && saved.get("review").is_none() => &[],
        _ => return conflict("review_required"),
    };
    if !current.starts_with(prior) {
        return conflict("review_required");
    }
    if current.len() == prior.len() {
        return Ok(());
    }
    if turn["dispatch_protocol"] != 2
        || saved["identity"] != turn["to"]["identity"]
        || saved["session"] != turn["session"]
        || saved["source_turn"] != turn["request_id"]
    {
        return conflict("review_required");
    }
    let mut later=db.prepare("SELECT EXISTS(
        SELECT 1 FROM chat_calls plan JOIN chat_calls body ON body.session=plan.session AND body.seq>plan.seq
        JOIN personal_turns t ON t.request_id=body.turn AND t.body->>'session'=body.session
        JOIN personal_turns pt ON pt.request_id=plan.turn AND pt.identity=t.identity AND pt.body->>'session'=plan.session
        WHERE plan.id=? AND coalesce(pt.body->>'parent_turn',pt.request_id)=? AND plan.session=? AND body.id=?
        AND t.identity=? AND coalesce(t.body->>'parent_turn',t.request_id)=?)")?;
    for source in &current[prior.len()..] {
        if source["audience"] != saved["identity"]
            || !later.query_row(
                params![
                    field(request, "call_id")?,
                    field(turn, "request_id")?,
                    field(turn, "session")?,
                    field(source, "call_id")?,
                    field(&turn["to"], "identity")?,
                    items::parent(turn)?
                ],
                |row| row.get::<_, bool>(0),
            )?
        {
            return conflict("review_required");
        }
    }
    Ok(())
}

#[test]
fn residents_only_register_external_errors_and_progress_omits_body_text() {
    assert!(!contains_body(
        "residents",
        &json!({"items":[{"last_error":null},{"last_error":""}]})
    ));
    assert!(contains_body(
        "residents",
        &json!({"items":[{"last_error":"e"}]})
    ));
    assert!(!contains_body(
        "progress",
        &json!({"orders":[{"order_id":"w","version":2}]})
    ));
    assert!(contains_body(
        "progress",
        &json!({"orders":[{"title":"t"}]})
    ));
}

#[test]
fn assignment_only_unauthored_version_metadata_avoids_disclosure() {
    let item = json!({"revision":1,"action":"baseline","is_head":true,"root":mint_random_hex(32).unwrap(),
        "snapshot_id":mint_random_hex(16).unwrap(),"created_ms":now_ms(),"note":null,"outcome":null});
    assert!(!contains_body("versions", &json!({"items":[item]})));
    for key in ["note", "outcome", "unknown", "action", "revision"] {
        let mut row = item.clone();
        row[key] = json!(mint_random_hex(12).unwrap());
        assert!(
            contains_body("versions", &json!({"items":[item,row]})),
            "{key}"
        );
    }
    assert!(contains_body(
        "versions",
        &json!({"items":[item],"lines":[{"body":mint_random_hex(7).unwrap()}]})
    ));
}
