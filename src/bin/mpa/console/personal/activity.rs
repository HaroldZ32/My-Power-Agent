//! A menu entry carries the exact activity version the human saw. Never
//! resolve a control by looking up a new head after fetching a fresh page.
use super::*;

fn control(peer: &Value, a: &Value, kind: &str) -> Value {
    let mut command = json!({"action":"personal.control","to":peer["address"],
        "action_kind":kind,"activity_ref":a["activity_ref"],"version":a["version"]});
    if matches!(kind, "resume_draft" | "repreview") {
        command["draft_ref"] = a["draft_ref"].clone();
        command["draft_revision"] = a["draft_revision"].clone();
    }
    if kind == "repreview" {
        command["card_ref"] = a["card_ref"].clone();
    }
    command
}

fn label(a: &Value) -> String {
    let status = match text(&a["phase"]) {
        "running" if a["modifying"] == true => tr("Revising team", "正在修改配队"),
        "running" if a["runner"] == "platform" => tr("Preparing preview", "正在生成预览"),
        "running" => tr("Running", "正在处理"),
        "queued" => tr("Queued", "已排队"),
        "stopping" => tr(
            "Stopping · later messages queued",
            "正在停止，后续消息已排队",
        ),
        "reconcile" if a["teardown_pending"] == true => {
            tr("Check host exit · queue held", "宿主退出待核实，队列已暂停")
        }
        "reconcile" => tr("Check the receipt", "待核实回执"),
        "stopped" if a["reason"] == "obsolete" => tr("Preview outdated", "预览已过期"),
        "stopped" => tr("Revision unfinished", "修改未完成"),
        _ => tr("Card available", "新卡待处理"),
    };
    let reference = text(&a["activity_ref"]);
    let short = reference.chars().take(7).collect::<String>();
    let revision = a["draft_revision"]
        .as_u64()
        .map_or_else(String::new, |rev| format!(" v{rev}"));
    format!("{status}{revision} · {short}")
}

impl Thread {
    fn occupied(&self) -> Option<&Value> {
        self.activity.iter().find(|a| {
            matches!(text(&a["phase"]), "running" | "queued" | "stopping")
                || a["teardown_pending"] == true
        })
    }

    pub(in crate::console) fn escape_hint(&self) -> Option<&str> {
        if self.has_activity {
            if let Some(a) = self.occupied() {
                return (!items(&a["actions"]).is_empty())
                    .then(|| a["parent_turn"].as_str())
                    .flatten();
            }
            if self.active_turn()?["status"] != "waiting" {
                return None;
            }
        }
        self.active()
    }

    pub(in crate::console) fn interrupt_target(&self) -> Option<(Operation, String)> {
        if self.has_activity {
            if let Some(a) = self.occupied() {
                let action = items(&a["actions"])
                    .iter()
                    .find_map(|k| match k.as_str()? {
                        v @ ("stop" | "withdraw") => Some(v),
                        _ => None,
                    })?;
                return Some((
                    Operation::Control,
                    control(&self.peer, a, action).to_string(),
                ));
            }
            if self.active_turn()?["status"] != "waiting" {
                return None;
            }
        }
        Some((Operation::Interrupt, self.active()?.to_owned()))
    }

    pub(in crate::console) fn activity_header(&self) -> Option<String> {
        let head = self.activity.first()?;
        let queued = self
            .activity
            .iter()
            .filter(|a| a["phase"] == "queued")
            .count();
        let queue = if queued == 0 {
            String::new()
        } else {
            format!(" · {queued} {}", tr("queued", "条排队"))
        };
        let subject = self
            .turns
            .iter()
            .find(|v| v["request_id"] == head["parent_turn"])
            .and_then(|v| v["text"].as_str())
            .or_else(|| head["seats"][0]["name"].as_str())
            .unwrap_or_default();
        let short = view::visible(subject)
            .replace('\n', " ")
            .chars()
            .take(32)
            .collect::<String>();
        Some(format!("Ctrl+O · {}{queue} · {short}", label(head)))
    }

    pub(in crate::console) fn activities(&self, id: &str) -> Vec<(String, String)> {
        self.activity
            .iter()
            .filter(|a| a["parent_turn"] == id)
            .map(|a| {
                let mut lines = vec![format!("{} · Ctrl+O", label(a))];
                if let Some(reason) = a["reason"].as_str() {
                    lines.push(view::visible(reason));
                }
                for seat in items(&a["seats"]) {
                    let fields = [
                        "name",
                        "role",
                        "title",
                        "harness",
                        "account_alias",
                        "model",
                        "effort",
                    ];
                    lines.push(
                        fields
                            .iter()
                            .filter_map(|k| seat[*k].as_str())
                            .map(view::visible)
                            .collect::<Vec<_>>()
                            .join(" · "),
                    );
                }
                (text(&a["activity_ref"]).to_owned(), lines.join("\n"))
            })
            .collect()
    }

    pub(super) fn controls(&self) -> Vec<(String, Choice)> {
        let mut options = Vec::new();
        for a in &self.activity {
            if a["phase"] == "reconcile" {
                options.push((
                    format!(
                        "{} · {}",
                        label(a),
                        tr("Inspect saved receipts", "查看已存回执")
                    ),
                    Choice::Personal(Operation::Records, Value::Null),
                ));
            }
            for kind in items(&a["actions"]).iter().filter_map(Value::as_str) {
                let title = match kind {
                    "stop" => tr("Stop", "停止"),
                    "withdraw" => tr("Withdraw", "撤回"),
                    "resume_draft" => tr("Continue editing", "继续修改"),
                    "repreview" => tr("Refresh preview", "重新预览"),
                    _ => continue,
                };
                let parent = self
                    .turns
                    .iter()
                    .find(|t| t["request_id"] == a["parent_turn"]);
                let detail = parent
                    .and_then(|t| t["text"].as_str())
                    .or_else(|| a["seats"][0]["name"].as_str())
                    .unwrap_or_default();
                let caption = format!(
                    "{title} · {} · {}",
                    label(a),
                    view::visible(detail).replace('\n', " ")
                );
                options.push((
                    caption,
                    Choice::Personal(Operation::Control, control(&self.peer, a, kind)),
                ));
            }
        }
        options
    }
}

#[cfg(test)]
#[test]
fn escape_never_retargets_a_message_behind_teardown() {
    let mut t = Thread::default();
    let mut p = json!({"items":[],"activity":[{"phase":"stopping","teardown_pending":true,"actions":[]},
        {"phase":"queued","activity_ref":"b","version":2,"actions":["withdraw"]}]});
    t.set_page(&p, false);
    assert!(t.interrupt_target().is_none());
    p["activity"][0] = json!({"phase":"running","activity_ref":"a","version":7,"actions":["stop"]});
    t.set_page(&p, false);
    let (_, wire) = t.interrupt_target().unwrap();
    let c: Value = serde_json::from_str(&wire).unwrap();
    assert_eq!(c["activity_ref"], "a");
    assert_eq!(c["action_kind"], "stop");
    assert_eq!(c["version"], 7);
    assert_eq!(t.controls().len(), 2);
}
