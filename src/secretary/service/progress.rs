//! A short, per-host window covers live views and errors that cannot use
//! the store's verified-result cache. Never keep prompt or result bodies.
use super::*;
use crate::store::action::WorkKind;

const MAX_PERIOD: usize = 12;
const REPEATS: usize = 6;

#[derive(Default)]
pub(super) struct Progress {
    recent: std::collections::VecDeque<[u8; 32]>,
}

impl Progress {
    pub(super) fn observe(&mut self, tool: &Value, args: &Value, result: &mut Value) -> bool {
        let mut data = result.clone();
        if let Some(fields) = data.as_object_mut() {
            for key in [
                "call_id",
                "observed_ms",
                "repeat_count",
                "loop_warning",
                "gap",
                "next_steps",
            ] {
                fields.remove(key);
            }
            // Live discovery stamps every source, even when a probe fails.
            // Only discard observation times on the copy used for comparison.
            if let Some(sources) = fields
                .get_mut("discoverable_models")
                .and_then(Value::as_array_mut)
            {
                for source in sources.iter_mut().filter_map(Value::as_object_mut) {
                    source.remove("observed_ms");
                }
            }
        }
        let digest = sha256_bytes(&json!([tool, args, data]).to_string());
        if self.recent.len() == MAX_PERIOD * REPEATS {
            self.recent.pop_front();
        }
        self.recent.push_back(digest);

        // Compare complete adjacent cycles. A different filter, result,
        // receipt or intervening action breaks the run.
        let repeats = |period, count| {
            let n = period * count;
            let len = self.recent.len();
            len >= n && (len - n + period..len).all(|i| self.recent[i] == self.recent[i - period])
        };
        if (1..=MAX_PERIOD).any(|p| repeats(p, REPEATS)) {
            return true;
        }
        if (1..=MAX_PERIOD).any(|p| repeats(p, REPEATS - 2)) && result.is_object() {
            result["loop_warning"] = json!(true);
            result["progress_hint"] = json!("Repeated calls returned the same results. Use existing evidence, correct the request or proceed to the requested proposal now. Do not ask the user to say continue.");
        }
        false
    }
}

// A correction concerns this result only. The next call may supply a
// missing fact, read a receipt or submit a proposal.
pub(super) fn correct(signal: &Value, result: &mut Value) -> bool {
    let stage = signal["stage"].as_str();
    if matches!(stage, Some("remind" | "correct" | "rebuild")) && result.is_object() {
        result["loop_warning"] = json!(true);
        result["progress_stage"] = signal["stage"].clone();
        result["progress_hint"] = json!("No new business facts. Reuse the last verified evidence if still authorized. Check the missing requirement or receipt, correct the invalid input, propose the next authorized change, or report the exact blocker. Never ask for a 'continue' message.");
        if matches!(stage, Some("correct" | "rebuild"))
            && result["state"] == "verified"
            && result["reference_call_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        {
            // Keep a previously issued reference. Do not echo a cached body
            // or present the current (suppressed) call as an earlier result.
            let reference = result["reference_call_id"].clone();
            *result = json!({"state":"no_new_information","no_new_information":true,
                "loop_warning":true,"progress_stage":signal["stage"],"progress_hint":result["progress_hint"],
                "call_id":result["call_id"],"reference_call_id":reference});
        }
    }
    stage == Some("rebuild")
}

// Return only names from the authorized tool schema. Unknown keys or
// submitted values can contain private data and must not be echoed.
pub(super) fn order_control_fields(action: &Value) -> Option<Vec<&'static str>> {
    let (_, keys) = crate::store::action::ORDER_CONTROLS
        .iter()
        .find(|(op, _)| action == *op)?;
    let mut fields = vec!["action", "project_ref", "board_version", "item", "note"];
    fields.extend(
        keys.iter()
            .map(|&key| if key == "order" { "order_id" } else { key }),
    );
    Some(fields)
}

// Legacy store requests can still contain an authenticated UID. At the
// model boundary choose by name only, including nested batch and edit fields.
pub(super) fn opaque_assignment_target(req: &Value) -> bool {
    let opaque = |item: &Value| item.get("project_ref").is_some();
    match req["op"].as_str() {
        Some("assignment_create") => {
            opaque(req)
                || req["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(opaque))
        }
        Some("assignment_revise") => opaque(&req["changes"]),
        _ => false,
    }
}

// Validation failures are structured. Never echo submitted fields or alter
// a goal, grant or assignment to repair a request on the model's behalf.
pub(super) fn intake_hint(tool: &str, code: &str) -> Option<String> {
    if !matches!(
        tool,
        "assignment_create" | "assignment_revise" | "assignment_withdraw"
    ) {
        return None;
    }
    let hint = match code {
        "assignment_project_name_required" if tool != "assignment_withdraw" => "No changes were made. For each existing project use project_name, the exact name from its project_refs entry. Omit project_ref. Keep the same items and goals. Ask only if the intended project is unclear.",
        "assignment_route_requires_override" if tool=="assignment_create" => "No item was registered by this call. route selects dispatch authority. For manager dispatch to the project leader, omit constraints.route and keep leadership requirements in goal. If the human explicitly requested bypass, preserve that request and report missing authority. Never infer bypass from the recipient.",
        "invalid_assignment_assignee_ref" if tool=="assignment_create" => "No item was registered by this call. The current leader receives the root order without constraints.assignee_ref. For another specified member, use only their verified assignee_ref from this project's team_names. If unavailable, report the blocker. Never drop a requested member.",
        "assignment_work_kind_required" if tool=="assignment_create" => return Some(format!("No item was registered by this call. Supply constraints.work_kind for each execution item. {} Preserve the requested scope, route and item numbers.", WorkKind::GUIDANCE)),
        "missing_write_scope" | "invalid_write_scope" | "conflicting_write_scope" | "read_only_goal_has_writes" | "invalid_write_paths" | "empty_write_scope" if tool != "assignment_withdraw" =>
            return Some(format!("This call made no change. Check constraints.work_kind against the authorized outcome. {} Omit an empty write_scope on creation. When revising an old empty restriction for confirmed work without writes, set both work_kind=read_only and write_scope=null. Preserve explicit write limits with mode=restricted and at least one authorized project-relative path in allow or exclude. Never invent a path, remove a restriction, or change the requested effect. Correct only a clear field error using the same item numbers and references. Ask for a genuinely missing boundary.", WorkKind::GUIDANCE)),
        "assignment_outcome_too_long" if tool != "assignment_withdraw" =>
            "This call made no change. The goal and restrictions together, including their newline separator, must fit 4096 UTF-8 bytes. Remove duplication without losing any requirements or changing item references.",
        "review_required" => "This operation could not open a safe review. Report the blocker without assuming an outage. Do not substitute a message, change the requested authority or retry unchanged.",
        "invalid_assignment_intent" if tool != "assignment_withdraw" => "Use intent=staff for a mandate ending at team planning or formation, create for project creation alone, record for a private reminder, execute only for delegated project work including its staffing prerequisites. Preserve the scope the human delegated.",
        "invalid_assignment_constraints" if tool != "assignment_withdraw" => "constraints is an object. Preserve staffing limits and other hard requirements in constraints.restrictions as a single string. Use only declared constraint fields. Omit optional fields with no value.",
        "invalid_assignment_item" | "duplicate_assignment_item" => "Use a distinct positive integer item per independent goal. Keep the same item for the same goal across retries.",
        "invalid_assignment_batch" if tool == "assignment_create" => "Supply 1 to 16 complete items, each with item, intent and goal. Use only the top-level fields advertised for this batch.",
        "invalid_arrangement" if tool == "assignment_create" => "No item was registered by this call. An arrangement selects distinct execution items from this batch by their item numbers. Include a required anchor. Use only selected items for joint checks and their verifier. Do not drop a joint requirement.",
        "assignment_source_sealed" if tool == "assignment_create" => "This coordinated intake cannot be expanded or relabeled. Use the original receipts. Never resend that work or silently split a joint request.",
        "invalid_assignment_fields" if tool=="assignment_create" => "Give each new goal item, intent and goal. Use project_name for an existing project, new_project only for a new one. Optional fields are constraints, paused and source_indices. Keep planning details in goal and constraints.restrictions. Do not change scope or retry unchanged.",
        "invalid_assignment_fields" if tool=="assignment_revise" => "Use item, assignment_ref, expected_revision and changes. Provide only changed fields inside changes. Preserve all other requirements.",
        "invalid_assignment_fields" => "Withdrawal takes only item, assignment_ref and expected_revision.",
        _ => return None,
    };
    Some(hint.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_target_rejects_opaque_references_only_on_model_writes() {
        let uid = json!({"project_ref":"a"});
        let named = json!({"project_name":"one"});
        for request in [
            json!({"op":"assignment_create","project_ref":"a"}),
            json!({"op":"assignment_create","items":[named,uid]}),
            json!({"op":"assignment_revise","changes":uid}),
            json!({"op":"assignment_revise","changes":{"project_name":"one","project_ref":"a"}}),
        ] {
            assert!(opaque_assignment_target(&request));
            assert!(intake_hint(
                request["op"].as_str().unwrap(),
                "assignment_project_name_required"
            )
            .is_some());
        }
        for request in [
            json!({"op":"assignment_create","items":[named,{"new_project":"two"}]}),
            json!({"op":"assignment_revise","changes":named}),
            json!({"op":"assignment_read","project_ref":"a"}),
            json!({"op":"chat_lookup","project_ref":"a"}),
        ] {
            assert!(!opaque_assignment_target(&request));
        }
    }

    #[test]
    fn reviewed_order_recovery_only_lists_the_selected_control_fields() {
        assert_eq!(
            order_control_fields(&json!("revise")).unwrap(),
            [
                "action",
                "project_ref",
                "board_version",
                "item",
                "note",
                "order_id",
                "outcome",
                "acceptance",
                "input_baseline"
            ]
        );
        assert!(order_control_fields(&json!("move")).is_none());
        assert!(order_control_fields(&Value::Null).is_none());
        assert!(!order_control_fields(&json!("automatic"))
            .unwrap()
            .contains(&"order_id"));
    }

    #[test]
    fn work_kind_corrections_keep_the_same_field_semantics() {
        for (tool, code) in [
            ("assignment_create", "assignment_work_kind_required"),
            ("assignment_create", "read_only_goal_has_writes"),
            ("assignment_revise", "missing_write_scope"),
        ] {
            assert!(intake_hint(tool, code)
                .unwrap()
                .contains(WorkKind::GUIDANCE));
        }
    }

    #[test]
    fn intake_hint_only_describes_correctable_fields_for_this_operation() {
        for tool in [
            "assignment_create",
            "assignment_revise",
            "assignment_withdraw",
        ] {
            assert!(intake_hint(tool, "invalid_assignment_item").is_some());
            assert!(intake_hint(tool, "assignment_reference_required").is_none());
            assert!(intake_hint(tool, "assignment_revision_changed").is_none());
            assert!(intake_hint(tool, "assignment_project_unavailable").is_none());
        }
        assert!(intake_hint("assignment_revise", "invalid_assignment_batch").is_none());
        for code in [
            "assignment_route_requires_override",
            "invalid_assignment_assignee_ref",
            "assignment_work_kind_required",
        ] {
            assert!(intake_hint("assignment_create", code).is_some());
            assert!(intake_hint("assignment_revise", code).is_none());
            assert!(intake_hint("chat_message", code).is_none());
        }
        for code in [
            "missing_write_scope",
            "invalid_write_scope",
            "conflicting_write_scope",
            "read_only_goal_has_writes",
            "invalid_write_paths",
            "empty_write_scope",
            "assignment_outcome_too_long",
        ] {
            assert!(intake_hint("assignment_create", code).is_some());
            assert!(intake_hint("assignment_revise", code).is_some());
            assert!(intake_hint("assignment_withdraw", code).is_none());
            assert!(intake_hint("chat_message", code).is_none());
        }
        assert!(intake_hint("assignment_withdraw", "invalid_assignment_intent").is_none());
        assert!(intake_hint("assignment_read", "invalid_assignment_fields").is_none());
        assert!(intake_hint("chat_order", "invalid_assignment_intent").is_none());
        assert!(
            intake_hint("assignment_create", "invalid_assignment_intent")
                .unwrap()
                .contains("intent=staff")
        );
        assert!(
            intake_hint("assignment_revise", "invalid_assignment_constraints")
                .unwrap()
                .contains("constraints.restrictions")
        );
    }

    #[test]
    fn correction_withholds_duplicates_and_leaves_new_work_available() {
        let mut repeated =
            json!({"state":"verified","orders":["private"],"reference_call_id":"read"});
        assert!(!correct(&json!({"stage":"remind"}), &mut repeated));
        assert_eq!(repeated["loop_warning"], true);
        assert!(!correct(&json!({"stage":"correct"}), &mut repeated));
        assert_eq!(repeated["reference_call_id"], "read");
        assert!(repeated["orders"].is_null());
        let mut live = json!({"state":"verified","discoverable_models":["current"]});
        assert!(!correct(&json!({"stage":"correct"}), &mut live));
        assert_eq!(live["loop_warning"], true);
        assert_eq!(live["discoverable_models"][0], "current");
        assert!(live.get("reference_call_id").is_none());
        let mut error = json!({"error":"invalid_goal_fields"});
        assert!(!correct(&json!({"stage":"correct"}), &mut error));
        assert_eq!(error["error"], "invalid_goal_fields");
        assert!(correct(&json!({"stage":"rebuild"}), &mut error));
        let mut done = json!({"state":"waiting"});
        assert!(!correct(&json!({"stage":"observing"}), &mut done));
        assert_eq!(done, json!({"state":"waiting"}));
    }

    #[test]
    fn model_refresh_ignores_probe_times_but_keeps_changes_and_failures() {
        let mut progress = Progress::default();
        let args = json!({"view":"models","refresh":true});
        let response = |i: usize, version: usize, model: &str, reason: &str| {
            json!({
                "topic":"models","state":"verified","observed_ms":i,"version":version,
                "discoverable_models":[
                    {"alias":"desk","harness":"pi","available":true,"observed_ms":i,"models":[{"id":model}]},
                    {"alias":"other","harness":"dsh","available":false,"observed_ms":i+1,"reason":reason,"models":[]}
                ]
            })
        };
        for i in 0..REPEATS {
            assert!(!progress.observe(
                &json!("chat_lookup"),
                &args,
                &mut response(i, i, "first", "timeout")
            ));
        }
        for (model, reason) in [
            ("first", "timeout"),
            ("second", "timeout"),
            ("second", "unavailable"),
        ] {
            for i in 0..REPEATS - 1 {
                let mut r = response(i, REPEATS, model, reason);
                assert!(!progress.observe(&json!("chat_lookup"), &args, &mut r));
                assert_eq!(r["discoverable_models"][1]["observed_ms"], i + 1);
            }
        }
        assert!(progress.observe(
            &json!("chat_lookup"),
            &args,
            &mut response(REPEATS, REPEATS, "second", "unavailable")
        ));
    }

    #[test]
    fn repeated_live_reads_and_errors_but_not_changed_results_or_pages_stop() {
        let mut p = Progress::default();
        for i in 0..100 {
            assert!(!p.observe(
                &json!("chat_lookup"),
                &json!({"view":"residents"}),
                &mut json!({"version":i})
            ));
            assert!(!p.observe(
                &json!("chat_lookup"),
                &json!({"cursor":i}),
                &mut json!({"items":[]})
            ));
        }
        for i in 0..REPEATS {
            let mut result = json!({"call_id":i,"observed_ms":i,"items":[]});
            assert!(!p.observe(
                &json!("chat_lookup"),
                &json!({"view":"residents"}),
                &mut result
            ));
            let mut error = json!({"ok":false,"error":"invalid_goal_fields"});
            assert_eq!(
                p.observe(&json!("chat_goal"), &json!({"action":"create"}), &mut error),
                i + 1 == REPEATS
            );
            if i + 1 == REPEATS - 2 {
                assert_eq!(error["loop_warning"], true);
            }
        }
    }
}
