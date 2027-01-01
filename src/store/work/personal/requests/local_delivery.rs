//! Only the human receipt reader joins a completed delivery to its private
//! destination. Keep the model-facing result and later lookups redacted.
use super::*;

pub(super) fn destination(
    db: &Connection,
    turn: &Value,
    event: &Value,
    result: &Value,
) -> Result<Option<String>> {
    if event["tool"] != "chat_delivery"
        || event["state"] != "needs_review"
        || result["state"] != "done"
        || result["confirmed"] != true
        || event["request"] != result["request"]
    {
        return Ok(None);
    }
    let Some(id) = event["request"].as_str() else {
        return Ok(None);
    };
    // A follow-up can refer to a different turn's plan. Only the original
    // review call, within its own session and identity, owns this path.
    let plan = db
        .query_row(
            &format!("{REQUEST} WHERE id=? AND turn=? AND session=? AND call_id=? AND identity=?"),
            params![
                id,
                field(turn, "request_id")?,
                field(turn, "session")?,
                field(event, "call_id")?,
                field(&turn["to"], "identity")?
            ],
            read,
        )
        .optional()?;
    let Some(plan) = plan else {
        return Ok(None);
    };
    if plan["requester"] != turn["to"]
        || plan["reviewed_operation"] != true
        || plan["native"] == true
    {
        return Ok(None);
    }
    Ok(saved(&plan, &result["result"]).map(str::to_owned))
}

fn saved<'a>(plan: &'a Value, result: &Value) -> Option<&'a str> {
    let receipt = &plan["receipt"];
    if plan["kind"] != "plan"
        || plan["tool"] != "chat_delivery"
        || plan["state"] != "done"
        || plan["decision"]["decision"] != "approve"
        || plan["decision"]["id"] != plan["id"]
        || plan["decision"]["revision"] != plan["revision"]
        || !plan["review_id"].is_string()
        || receipt["review_id"] != plan["review_id"]
        || receipt["id"] != plan["id"]
        || receipt["turn"] != plan["turn"]
        || receipt["revision"] != plan["revision"]
        || receipt["state"] != "done"
        || receipt["confirmed"] != true
        || receipt["result"] != *result
    {
        return None;
    }
    let step = receipt["completed"].as_array()?.last()?;
    completed(&plan["effect"], step, result)
}

fn completed<'a>(effect: &Value, step: &'a Value, result: &Value) -> Option<&'a str> {
    let reviewed = &effect["order"];
    if result["kind"] != "delivery"
        || result["status"] != "SUCCEEDED"
        || result["confirmed"] != true
        || !matches!(result["method"].as_str(), Some("directory" | "archive"))
        || !matches!(
            result["action"].as_str(),
            Some("publish" | "retry" | "reconcile")
        )
        || effect["action"] != result["action"]
        || !result["delivery"].is_string()
        || !result["serial"].is_u64()
        || !result["revision"].is_u64()
        || !step["instance"].is_string()
        || step["instance"] != effect["target"]["instance"]
        || step["project"] != effect["target"]["project"]
        || step["method"] != reviewed["method"]
        || step["revision"] != reviewed["source"]["revision"]
        || step["destination"] != reviewed["destination"]
        || (reviewed["id"].is_string() && reviewed["id"] != step["delivery"])
        || (reviewed["operation_id"].is_string()
            && reviewed["operation_id"] != step["operation_id"])
        || [
            "kind",
            "project",
            "delivery",
            "serial",
            "attempt",
            "revision",
            "action",
            "method",
            "status",
            "confirmed",
        ]
        .iter()
        .any(|k| step[*k] != result[*k])
    {
        return None;
    }
    step["destination"].as_str().filter(|path| !path.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(action: &str, method: &str) -> (Value, Value) {
        let result = json!({"kind":"delivery","project":"p","delivery":"d","serial":5,
            "revision":7,"attempt":1,"action":action,"method":method,"status":"SUCCEEDED","confirmed":true});
        let mut step = result.clone();
        step["destination"] = json!("/private/output");
        step["instance"] = json!("instance");
        step["operation_id"] = json!("operation");
        let mut order =
            json!({"method":method,"source":{"revision":7},"destination":step["destination"]});
        if action != "publish" {
            order["id"] = json!("d");
            order["operation_id"] = json!("operation");
        }
        let plan = json!({"kind":"plan","tool":"chat_delivery","id":"r","turn":"turn","state":"done",
            "review_id":"review","revision":1,"reviewed_operation":true,"requester":{"identity":"a"},
            "decision":{"decision":"approve","id":"r","revision":1},
            "effect":{"action":action,"target":{"instance":"instance","project":"p"},"order":order},
            "receipt":{"id":"r","revision":1,"turn":"turn","state":"done","review_id":"review",
                "confirmed":true,"result":result,"completed":[step]}});
        (plan, result)
    }

    #[test]
    fn local_delivery_only_matches_the_approved_destination_and_final_step() {
        for action in ["publish", "retry", "reconcile"] {
            for method in ["archive", "directory"] {
                let (plan, result) = fixture(action, method);
                assert_eq!(saved(&plan, &result), Some("/private/output"));
                assert!(!result.to_string().contains("/private"));
                for pointer in [
                    "/review_id",
                    "/decision/decision",
                    "/decision/revision",
                    "/receipt/turn",
                    "/receipt/confirmed",
                    "/receipt/result/attempt",
                    "/effect/target/instance",
                    "/effect/order/source/revision",
                    "/effect/order/destination",
                    "/receipt/completed/0/delivery",
                    "/receipt/completed/0/serial",
                    "/receipt/completed/0/status",
                    "/receipt/completed/0/confirmed",
                ] {
                    let mut changed = plan.clone();
                    *changed.pointer_mut(pointer).unwrap() = Value::Null;
                    assert_eq!(saved(&changed, &result), None, "{pointer}");
                }
            }
        }
        for (action, method) in [("publish", "github"), ("inspect", "archive")] {
            let (plan, result) = fixture(action, method);
            assert!(saved(&plan, &result).is_none());
        }
    }

    #[test]
    fn local_delivery_never_follows_a_reference_from_another_chat_or_call() {
        let store = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
        let db = &store.db;
        let (mut plan, result) = fixture("retry", "archive");
        let receipt = plan.as_object_mut().unwrap().remove("receipt").unwrap();
        let decision = plan.as_object_mut().unwrap().remove("decision").unwrap();
        db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body,decision,receipt)
              VALUES('r','a','s','turn','c','plan',1,'scope','done',1,2,?,?,?)",
            params![plan.to_string(),decision.to_string(),receipt.to_string()]).unwrap();
        let turn = json!({"session":"s","request_id":"turn","to":{"identity":"a"}});
        let event =
            json!({"tool":"chat_delivery","call_id":"c","state":"needs_review","request":"r"});
        let outcome = json!({"state":"done","request":"r","confirmed":true,"result":result});
        let read = |t: &Value, e: &Value| destination(db, t, e, &outcome).unwrap();
        let before = db.total_changes();
        assert_eq!(read(&turn, &event).as_deref(), Some("/private/output"));
        for path in ["/session", "/request_id", "/to/identity"] {
            let mut other = turn.clone();
            *other.pointer_mut(path).unwrap() = json!("different");
            assert!(read(&other, &event).is_none());
        }
        for field in ["tool", "call_id", "state", "request"] {
            let mut other = event.clone();
            other[field] = json!("different");
            assert!(read(&turn, &other).is_none());
        }
        assert_eq!(before, db.total_changes());
    }
}
