//! The local timeline and review cards contain more detail than the model
//! may receive. Project copies at the host boundary, keeping local receipts
//! intact for inspection and recovery.
use super::*;

fn fields(input: &Value, names: &[&str]) -> Value {
    let mut object = json!({});
    for &name in names {
        if let Some(v) = input.get(name).filter(|v| !v.is_null()) {
            object[name] = v.clone();
        }
    }
    object
}

pub(super) fn open_matters(summary: &Value) -> Value {
    let mut result = fields(
        summary,
        &[
            "active_project",
            "verified_project",
            "topic_has_verified_facts",
            "open_total",
            "open_shown",
            "open_truncated",
            "done_total",
            "multiple_open_same_kind",
            "stale_topic_project",
        ],
    );
    for section in ["open", "recent_done"] {
        result[section] = Value::Array(
            summary[section]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    fields(
                        item,
                        &[
                            "matter_id",
                            "revision",
                            "state",
                            "category",
                            "unified_state",
                            "kind",
                            "project",
                            "instance",
                            "source_turn",
                            "updated_ms",
                            "request_id",
                            "request_state",
                            "stale_project_instance",
                            "requires_fresh_review",
                            "current_state_changed",
                            "available_actions",
                            "list_version",
                        ],
                    )
                })
                .collect(),
        );
    }
    result
}

pub(super) fn failure(prior: &Value) -> Value {
    let mut result = fields(
        prior,
        &[
            "stage",
            "tool",
            "action",
            "request",
            "project_action_executed",
            "manager_sent",
        ],
    );
    if matches!(
        prior["reason"].as_str(),
        Some(
            "invalid_manager_advice"
                | "invalid_model_setting"
                | "manager_offline"
                | "manager_unavailable"
                | "manager_changed"
                | "manager_timeout"
                | "service_interrupted"
        )
    ) {
        result["reason"] = prior["reason"].clone();
    }
    result
}

pub(super) fn evidence(input: &Value) -> Value {
    Value::Array(
        input
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                let mut projected = fields(
                    item,
                    &[
                        "call_id",
                        "tool",
                        "state",
                        "observed_ms",
                        "request",
                        "reusable",
                        "confirmed",
                        "completed_action",
                        "created",
                        "joined",
                        "reference_call_id",
                        "in_continuation",
                        "in_earlier_answers",
                        "reused",
                    ],
                );
                if item["source"].is_object() {
                    projected["source"] = fields(
                        &item["source"],
                        &[
                            "view",
                            "kind",
                            "project",
                            "instance",
                            "order_id",
                            "report_ref",
                            "revision",
                            "topic_project",
                            "topic_instance",
                        ],
                    );
                }
                // The mailbox has rechecked the audience, version and the nature of
                // the data. Only reusable structured results can cross this boundary.
                if item["reusable"] == true && item["result"].is_object() {
                    projected["result"] = item["result"].clone();
                }
                projected
            })
            .collect(),
    )
}

pub(super) fn dialogue(history: &Value) -> Value {
    Value::Array(
        history
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| {
                let mut projected = fields(entry, &["turn", "user", "reply", "reply_withheld"]);
                if entry["evidence"].is_array() {
                    projected["evidence"] = evidence(&entry["evidence"]);
                }
                if entry["outcome"]["status"].is_string() {
                    projected["outcome"] = fields(&entry["outcome"], &["status"]);
                }
                projected
            })
            .collect(),
    )
}

pub(super) fn answers(earlier: &Value) -> Value {
    Value::Array(
        earlier
            .as_array()
            .into_iter()
            .flatten()
            .map(|answer| {
                let mut projected = fields(
                    answer,
                    &[
                        "request_id",
                        "revision",
                        "text",
                        "project",
                        "instance",
                        "selection",
                    ],
                );
                if answer["origin"] == "chat_question" {
                    projected["question"] = answer["question"].clone();
                    projected["choices"] = answer["choices"].clone();
                }
                projected
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disclosure_projection_keeps_references_and_ordinary_dialogue_but_excludes_external_prose() {
        let private = "external-body";
        let matter = json!({"matter_id":"m","revision":3,"instance":"i","request_id":"r",
            "goal":private, "constraints":{"content":private},"selected":private,"effect_summary":private,
            "option_order":[private],"receipt_ref":{"description":private},"last_reason":private});
        let summary = json!({"open":[matter],"recent_done":[matter]});
        assert_eq!(
            open_matters(&summary)["open"][0],
            json!({"matter_id":"m","revision":3,"instance":"i","request_id":"r"})
        );
        assert!(!open_matters(&summary).to_string().contains(private));
        assert_eq!(
            failure(&json!({"stage":"s","reason":private,"detail":private})),
            json!({"stage":"s"})
        );
        let reference = json!({"call_id":"c","state":"verified","source":{"instance":"i","text":private},
            "input":{"text":private},"result":{"evidence":private}});
        let dialogue =
            dialogue(&json!([{"user":"u","reply":"a"},{"turn":"r","evidence":[reference]}]));
        assert_eq!(dialogue[0], json!({"user":"u","reply":"a"}));
        assert_eq!(dialogue[1]["evidence"][0]["source"]["instance"], "i");
        assert!(!dialogue.to_string().contains(private));
        let clarified = answers(
            &json!([{"origin":"chat_question","question":"q","choices":["picked"],
            "request_id":"r","revision":1,"selection":[1],"input":{"choices":[private]}}]),
        );
        assert_eq!(
            clarified[0],
            json!({"request_id":"r","revision":1,"question":"q",
            "choices":["picked"],"selection":[1]})
        );
        assert_eq!(
            answers(
                &json!([{"request_id":"r","revision":1,"question":private,"choices":[private]}])
            ),
            json!([{"request_id":"r","revision":1}])
        );
    }
}
