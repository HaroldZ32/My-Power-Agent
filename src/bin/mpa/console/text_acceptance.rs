//! Only a fresh local inbox can offer acceptance without a review note.
use super::*;

impl App {
    fn text_request(&self) -> Option<Value> {
        let row = self.rows.get(self.selected)?;
        let board = &self.data["board"];
        let order = items(&board["orders"]).iter().find(|o| o["id"] == row.id)?;
        let review = &order["text_acceptance"];
        if !row.ops.contains(&Op::Accept)
            || board["project"] != self.project
            || board["status"] != "active"
            || board["migration_paused"] == true
            || text(&board["instance"]).is_empty()
            || !board["version"].is_u64()
            || order["state"] != "SUBMITTED"
            || !order["parent"].is_null()
            || order["owner_verified"] != true
            || order["owner"] != board["leader"]
            || !order["integration"].is_null()
            || !order["commit"].is_null()
            || !order["artifact_id"].is_null()
            || order["require_independent"] == true
            || order["write_paths"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
            || text(&order["result"]).trim().is_empty()
            || review["order_id"] != row.id
            || !review["order_version"].is_u64()
            || review["order_version"] != order["version"]
            || text(&review["review_id"]).is_empty()
        {
            return None;
        }
        Some(
            json!({"action":"accept","id":row.id,"version":board["version"],
            "expected_instance":board["instance"],"text_acceptance":review}),
        )
    }

    pub(super) fn text_confirmation(&self) -> Option<Dialog> {
        Some(Dialog::Confirm(
            Op::AcceptText,
            self.text_request()?.to_string(),
        ))
    }

    pub(super) fn reviewed_text_request(&self, displayed: &str) -> Result<Value> {
        self.text_request()
            .filter(|req| serde_json::from_str::<Value>(displayed).as_ref().ok() == Some(req))
            .ok_or_else(|| {
                tr(
                    "Submission changed. Review it again.",
                    "成果已变化，请重新核对。",
                )
                .into()
            })
    }
}

pub(super) fn check_receipt(req: &Value, receipt: &Value) -> Result<()> {
    if receipt["id"] != req["id"]
        || receipt["state"] != "ACCEPTED"
        || receipt["text_acceptance"] != req["text_acceptance"]
        || !receipt["version"].is_u64()
        || req["version"].as_u64().and_then(|v| v.checked_add(1)) != receipt["version"].as_u64()
    {
        return Err(tr(
            "Acceptance unconfirmed. Refresh and check the task.",
            "无法核实验收回执，请刷新并检查原工单。",
        )
        .into());
    }
    Ok(())
}
