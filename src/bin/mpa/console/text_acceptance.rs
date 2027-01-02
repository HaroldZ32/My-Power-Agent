//! Only a fresh local inbox can offer acceptance without a review note.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io::Write;
#[cfg(test)]
mod tests;

fn changed() -> String {
    tr(
        "Submission changed. Review it again.",
        "成果已变化，请重新核对。",
    )
    .into()
}

pub(super) fn printable(raw: &str) -> String {
    let mut shown = view::visible(raw);
    // Also exclude invisible formatting controls from the original-text pane.
    shown.retain(|c| {
        !matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{2029}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
    });
    shown
}

impl App {
    fn text_order<'a>(&self, board: &'a Value) -> Option<&'a Value> {
        let row = self.rows.get(self.selected)?;
        let mut matches = items(&board["orders"]).iter().filter(|o| o["id"] == row.id);
        let order = matches.next()?;
        let review = &order["text_acceptance"];
        if !row.ops.contains(&Op::Accept)
            || row.id.is_empty()
            || matches.next().is_some()
            || self.project.is_empty()
            || board["project"] != self.project
            || board["status"] != "active"
            || board["migration_paused"] == true
            || text(&board["instance"]).is_empty()
            || !board["version"].is_u64()
            || order["state"] != "SUBMITTED"
            || !order["parent"].is_null()
            || order["owner_verified"] != true
            || text(&order["owner"]).is_empty()
            || order["owner"] != board["leader"]
            || !order["integration"].is_null()
            || !order["commit"].is_null()
            || !order["artifact_id"].is_null()
            // Read-only snapshot runs still seal a distinct output ID.
            // The local inbox proof covers the unchanged tree and all runs.
            || order["require_independent"] == true
            || !order["write_paths"].is_null()
                && !order["write_paths"].as_array().is_some_and(Vec::is_empty)
            || text(&order["result"]).trim().is_empty()
            || review["order_id"] != row.id
            || !review["order_version"].is_u64()
            || review["order_version"] != order["version"]
            || text(&review["review_id"]).is_empty()
        {
            return None;
        }
        Some(order)
    }

    fn text_request(&self) -> Option<Value> {
        let board = &self.data["board"];
        let order = self.text_order(board)?;
        Some(
            json!({"action":"accept","id":order["id"],"version":board["version"],
            "expected_instance":board["instance"],"text_acceptance":order["text_acceptance"]}),
        )
    }

    // F6 has already opened the existing local decision and selected its
    // original order. Keep scope decisions and all other menus intact.
    pub(super) fn show_text_handoff(&mut self, link: &Value, local: bool) {
        if !local || !matches!(&self.dialog,Some(Dialog::Pick(ops,_)) if ops.contains(&Op::Accept))
        {
            return;
        }
        let board = &self.data["board"];
        let Some(order) = self.text_order(board) else {
            return;
        };
        if link["project"] == self.project
            && link["instance"] == board["instance"]
            && link["id"] == order["id"]
            && link["order_version"] == order["version"]
        {
            self.popup_scroll = 0;
            self.dialog = self.text_confirmation();
        }
    }

    pub(super) fn remember_text_home(&mut self) {
        let Some(home) = self.nav.origin.as_deref() else {
            return;
        };
        if matches!(self.dialog, Some(Dialog::Confirm(Op::AcceptText, _)))
            && home.personal_home()
            && home.personal.secretary()
        {
            self.nav.text_home = true;
            self.pointer.enabled = home.pointer.enabled;
            self.pointer.reset();
        }
    }

    pub(super) fn text_rework_available(&self, shown: &str) -> bool {
        self.nav.text_home
            && self
                .rows
                .get(self.selected)
                .is_some_and(|r| r.ops.contains(&Op::Rework))
            && self.reviewed_text_request(shown).is_ok()
    }

    pub(super) fn finish_text_review(&mut self, request: &Value, receipt: &Value) -> Result<bool> {
        check_receipt(request, receipt)?;
        Ok(self.return_text_home(Some(Op::AcceptText)))
    }

    // Restore the actual suspended one-to-one, including its editor, reading
    // anchor, subscriptions and outbox. Esc itself never starts a refresh.
    pub(super) fn return_text_home(&mut self, completed: Option<Op>) -> bool {
        if !self.nav.text_home {
            return false;
        }
        let Some(mut home) = self.nav.origin.take() else {
            return false;
        };
        home.appearance.saved = self.appearance.saved;
        home.pointer.enabled = self.pointer.enabled;
        home.pointer.reset();
        home.expire_personal_view();
        if let Some(op) = completed {
            home.personal.outbox.invalidate();
            home.notice = format!("✓  {}", op.label());
        }
        *self = *home;
        true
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
            .ok_or_else(changed)
    }

    pub(super) fn displayed_text_order(&self, shown: &str) -> Result<&Value> {
        self.reviewed_text_request(shown)?;
        self.text_order(&self.data["board"]).ok_or_else(changed)
    }

    fn copy_reviewed_text(&self, shown: &str, fresh: &Value, mut output: impl Write) -> Result<()> {
        if !matches!(&self.dialog, Some(Dialog::Confirm(Op::AcceptText, value)) if value == shown) {
            return Err(changed());
        }
        let source = self.displayed_text_order(shown)?;
        let current = self.text_order(fresh).ok_or_else(changed)?;
        let board = &self.data["board"];
        if board["instance"] != fresh["instance"]
            || board["version"] != fresh["version"]
            || source["text_acceptance"] != current["text_acceptance"]
            || source["snapshot_id"] != current["snapshot_id"]
            || source["snapshot_base"] != current["snapshot_base"]
            || source["delivery_run"] != current["delivery_run"]
            || source["result"] != current["result"]
        {
            return Err(changed());
        }
        let raw = text(&source["result"]);
        if printable(raw) != raw {
            return Err(tr(
                "Hidden controls. Copy blocked.",
                "原文含不可见控制字符，已阻止复制。",
            )
            .into());
        }
        // OSC 52 is write-only here. No terminal response can confirm that
        // the host clipboard accepted the request. Never interpolate raw data.
        write!(output, "\x1b]52;c;{}\x07", STANDARD.encode(raw.as_bytes()))
            .and_then(|_| output.flush())
            .map_err(|_| tr("Clipboard request failed.", "发送复制请求失败。").to_owned())
    }

    pub(super) async fn copy_text(&mut self, client: &AdminClient, shown: &str) -> Result<()> {
        if !client.uses_local_socket() || !io::stdout().is_terminal() {
            return Err(changed());
        }
        let req = self.reviewed_text_request(shown)?;
        let fresh = client
            .director(json!({"action":"inbox","project":self.project,
            "expected_instance":req["expected_instance"]}))
            .await?;
        self.copy_reviewed_text(shown, &fresh["board"], io::stdout().lock())?;
        self.notice = tr(
            "Copy requested · F8 to select manually",
            "已请求终端复制 · 未生效可按 F8 手选",
        )
        .into();
        Ok(())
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
