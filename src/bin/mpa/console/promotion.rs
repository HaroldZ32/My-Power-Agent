//! Approve only the integration and verification shown in this inbox snapshot.
use super::*;

// Quote untrusted strings so embedded controls cannot imitate UI labels.
fn q(v: &Value) -> String {
    format!("{:?}", text(v))
}

// Only prose may span lines. Quote every line (even empty ones) so a
// reported test result cannot insert a new label or terminal command.
fn quoted_lines(v: &Value) -> String {
    text(v)
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| format!("{line:?}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn evidence(g: &Value) -> String {
    let p = &g["verification"];
    [
        format!(
            "{} {}\n{} {}\n{} {}",
            tr("Integration", "集成"),
            q(&g["id"]),
            tr("Candidate", "候选快照"),
            q(&g["snapshot_id"]),
            tr("Root", "内容根"),
            q(&p["root"])
        ),
        format!(
            "{} {} · {} · {}",
            tr("Verifier", "验证人"),
            q(&p["owner"]),
            q(&p["order_id"]),
            q(&p["run"])
        ),
        format!(
            "{} {}\n{} {}",
            tr("Checks", "验证要求"),
            quoted_lines(&p["checks"]),
            tr("Evidence", "验证证据"),
            quoted_lines(&p["evidence"])
        ),
    ]
    .join("\n\n")
}

pub(super) struct Review<'a> {
    board: &'a Value,
    goal: &'a Value,
    group: &'a Value,
    next: i64,
}

impl<'a> Review<'a> {
    pub(super) fn new(board: &'a Value, goal: &'a Value) -> Option<Self> {
        let group = &goal["integration"];
        let proof = &group["verification"];
        let revision = group["revision"].as_i64()?;
        if board["enabled"] != true
            || board["status"] != "active"
            || board["migration_paused"] == true
            || !board["version"].is_u64()
            || board["leader"] != goal["owner"]
            || !goal["parent"].is_null()
            || goal["state"] != "SUBMITTED"
            || !goal["version"].is_u64()
            || group["kind"] != "goal"
            || group["state"] != "ready"
            || group["submission_version"] != goal["version"]
            || revision < 1
            || group["revision"] != board["project_version"]["revision"]
            || !proof["version"].is_u64()
            || proof["passed"] != true
            || proof["snapshot_id"] != group["snapshot_id"]
            || proof["order_id"] != group["check_id"]
            || proof["owner"] == goal["owner"]
            || [
                &board["project"],
                &board["instance"],
                &board["project_version"]["snapshot_id"],
                &goal["id"],
                &goal["owner"],
                &goal["outcome"],
                &goal["acceptance"],
                &goal["delivery_run"],
                &goal["result"],
                &group["id"],
                &group["snapshot_id"],
                &group["check_id"],
                &proof["run"],
                &proof["owner"],
                &proof["root"],
                &proof["checks"],
                &proof["evidence"],
            ]
            .iter()
            .any(|v| text(v).trim().is_empty())
        {
            return None;
        }
        let check = items(&board["orders"])
            .iter()
            .find(|c| c["id"] == group["check_id"])?;
        if check["parent"] != goal["id"]
            || check["state"] != "ACCEPTED"
            || check["owner"] != proof["owner"]
            || check["delivery_run"] != proof["run"]
            || check["version"] != proof["version"]
            || check["result"] != proof["evidence"]
            || check["acceptance"] != proof["checks"]
        {
            return None;
        }
        Some(Self {
            board,
            goal,
            group,
            next: revision.checked_add(1)?,
        })
    }

    pub(super) fn detail(&self) -> String {
        let Self {
            board: b,
            goal: o,
            group: g,
            next,
        } = *self;
        let mut lines = vec![
            format!(
                "{} {} · {} · {} v{}",
                tr("Project", "项目"),
                q(&b["project"]),
                q(&b["instance"]),
                tr("Queue", "队列"),
                b["version"]
            ),
            format!(
                "{} v{} → v{}",
                tr("Project version", "正式版本"),
                g["revision"],
                next
            ),
            format!(
                "{} {}",
                tr("Base", "基线"),
                q(&b["project_version"]["snapshot_id"])
            ),
            format!(
                "{} {} · v{}\n{}",
                tr("Goal", "目标"),
                q(&o["id"]),
                o["version"],
                quoted_lines(&o["outcome"])
            ),
            format!(
                "{} {}",
                tr("Acceptance criteria", "验收标准"),
                quoted_lines(&o["acceptance"])
            ),
            format!(
                "{} {} · {}\n{}",
                tr("Leader", "负责人"),
                q(&o["owner"]),
                q(&o["delivery_run"]),
                quoted_lines(&o["result"])
            ),
            format!(
                "{}\n{}",
                tr("Joint verification passed", "联合验证通过"),
                evidence(g)
            ),
        ];
        for child in items(&b["orders"]).iter().filter(|c| {
            c["parent"] == o["id"] && c["state"] == "ACCEPTED" && c["id"] != g["check_id"]
        }) {
            lines.push(format!(
                "{} {} · {}\n{}\n{}",
                tr("Accepted subtask", "已验收子任务"),
                q(&child["id"]),
                q(&child["owner"]),
                quoted_lines(&child["outcome"]),
                quoted_lines(&child["result"])
            ));
        }
        lines.join("\n\n")
    }

    pub(super) fn request(&self, note: &str) -> Value {
        json!({"action":"version.promote","id":self.goal["id"],"order_version":self.goal["version"],
            "revision":self.group["revision"],"integration_id":self.group["id"],
            "snapshot_id":self.group["snapshot_id"],"verification_run":self.group["verification"]["run"],"note":note})
    }
}

impl App {
    pub(super) fn promotion_request(&self, note: &str) -> Result<Value> {
        let board = &self.data["board"];
        let review = self
            .rows
            .get(self.selected)
            .filter(|row| {
                row.ops.contains(&Op::Promote)
                    && board["project"] == self.project
                    && !note.trim().is_empty()
            })
            .and_then(|row| items(&board["orders"]).iter().find(|o| o["id"] == row.id))
            .and_then(|goal| Review::new(board, goal))
            .ok_or_else(|| {
                tr(
                    "Refresh and review the integration again.",
                    "请刷新后重新核对集成结果。",
                )
                .to_owned()
            })?;
        Ok(review.request(note))
    }
}
