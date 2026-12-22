//! All order entry points use the same description of a write grant.
//! Expanding a secretary suggestion opens a fresh, user-owned team review.
use super::*;

pub(super) fn description(paths: &Value, goal: &str) -> String {
    let paths = items(paths).iter().map(text).collect::<Vec<_>>();
    if paths.contains(&".") {
        return tr("Whole project copy (.)", "整工程副本（.）").into();
    }
    if !paths.is_empty() {
        return format!("{}  {}", tr("Write paths", "可写路径"), paths.join(", "));
    }
    let goal = goal.to_lowercase();
    if [
        "修复",
        "开发",
        "实现",
        "编写",
        "增加",
        "新增",
        "补测试",
        "改动",
        "修改",
        "fix ",
        "implement ",
        "edit ",
        "add ",
        "write ",
    ]
    .iter()
    .any(|word| goal.contains(word))
    {
        return tr(
            "Read-only · implementation needs an explicit write scope.",
            "只读 · 要改代码，请先明确可写范围。",
        )
        .into();
    }
    tr("Read-only", "只读").into()
}

pub(super) fn hint() -> &'static str {
    tr(
        "W Edit scope · blank read-only · paths separated by commas · . whole copy",
        "W 修改范围 · 空白只读 · 逗号分隔路径 · . 整工程副本",
    )
}

impl App {
    pub(super) fn scope_menu(&mut self) {
        let mut options = vec![];
        for (i, o) in items(&self.data["board"]["orders"]).iter().enumerate() {
            let r = &o["scope_request"];
            if r["status"] != "pending" || o["state"] != "WAITING" {
                continue;
            }
            for decision in [true, false] {
                let label = if decision {
                    tr("Approve", "批准")
                } else {
                    tr("Decline", "拒绝")
                };
                options.push((
                    format!(
                        "{label} · #{} · {} · {}",
                        text(&o["owner"]),
                        text(&o["outcome"]),
                        description(&r["write_paths"], "")
                    ),
                    composer::Choice::Perform(Op::Scope(i, decision)),
                ));
            }
        }
        if options.is_empty() {
            self.dialog = Some(Dialog::Notice(
                tr("No pending write requests.", "当前没有待决的写入申请。").into(),
            ));
        } else {
            self.composer.menu = Some(composer::Search {
                options,
                query: String::new(),
                selected: 0,
                mention: false,
                contacts: false,
            });
        }
    }

    pub(super) fn review_scope(&mut self, index: usize, approve: bool) {
        let order = &self.data["board"]["orders"][index];
        let request = &order["scope_request"];
        let mut preview = format!(
            "{} · #{} · {}\n{}\n{} → {}\n{} {}",
            self.project,
            text(&order["owner"]),
            text(&order["outcome"]),
            view::visible(text(&request["reason"])),
            description(&request["previous"], ""),
            description(&request["write_paths"], ""),
            tr("Input", "输入基线"),
            request["baseline"]
        );
        if approve && request["extend_goal"] == true {
            preview.push_str(tr(
                "\nThis expands the goal ceiling too. Other children retain their own limits.",
                "\n同时扩大主单可转授的上限。其他子单仍保留原有范围。",
            ));
        }
        preview.push_str(if approve {
            tr(
                "\nApprove these paths? Verify any existing goal grant before resuming.",
                "\n批准以上范围？原单目标授权可能需要重新核对。",
            )
        } else {
            tr(
                "\nDecline and resume with existing permissions?",
                "\n拒绝并按原权限收窄后续工作？",
            )
        });
        preview.push_str(tr(
            "\nExisting scheduling can start paid work.",
            "\n现有调度可能启动付费工作。",
        ));
        self.dialog = Some(Dialog::Confirm(Op::Scope(index, approve), preview));
    }

    pub(super) fn scope_change(&self, i: usize, approve: bool) -> Result<Value> {
        let order = &self.data["board"]["orders"][i];
        let request = &order["scope_request"];
        if request["status"] != "pending" || request["instance"] != self.data["board"]["instance"] {
            return Err("stale_scope_request".into());
        }
        let note = if approve {
            tr("Write scope approved", "已批准写入范围")
        } else {
            tr(
                "Declined. Narrow the task to existing permissions.",
                "申请已拒绝，请按原权限收窄任务。",
            )
        };
        Ok(
            json!({"action":"scope.decide","scope_id":request["scope_id"],"id":order["id"],"note":note,
            "approve":approve,"extend_goal":approve && request["extend_goal"]==true}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_scope_review_distinguishes_read_only_subtrees_and_project_copy() {
        assert_ne!(
            description(&json!([]), "fix login"),
            description(&json!([]), "report")
        );
        assert!(description(&json!(["src", "tests"]), "fix login").contains("src, tests"));
        assert!(description(&json!(["."]), "").contains('.'));
    }
}
