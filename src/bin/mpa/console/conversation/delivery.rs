//! A delivery is an operation with a series of receipts. Only the current
//! card can start a review, and only that review can create an answer.
use super::*;
use rows::{shared, timestamp};
use std::{cmp::Reverse, collections::BTreeMap};

#[derive(Default)]
pub(super) struct Permissions {
    read: bool,
    confirm: bool,
}

impl Permissions {
    pub(super) fn from_caps(caps: &Value) -> Self {
        let has = |kind: &str, name: &str| items(&caps[kind]).iter().any(|c| c == name);
        let read = has("capabilities", "delivery.cards.v1") && has("permissions", "delivery_read");
        let confirm = read
            && caps["delivery_confirmation"] == true
            && has("capabilities", "delivery.confirm.v1")
            && has("permissions", "delivery_confirm");
        Self { read, confirm }
    }

    pub(super) fn allows(&self, mode: Access) -> bool {
        match mode {
            Access::DeliveryView => self.read,
            Access::DeliveryConfirm => self.confirm,
            _ => true,
        }
    }
}

pub(super) struct Review {
    request: Value,
    pub(super) description: String,
}

fn state(b: &Value) -> &str {
    match text(&b["state"]) {
        "WAITING_APPROVAL" => tr("Needs approval", "待授权"),
        "QUEUED" => tr("Queued", "已排队"),
        "PREPARING" => tr("Preparing", "正在准备"),
        "ISSUED" => tr("Awaiting receipt", "已发出，等待回执"),
        "SUCCEEDED" => tr("Delivered", "交付完成"),
        "FAILED" => tr("Failed", "执行失败"),
        "REVOKED" => tr("Revoked", "已撤权"),
        "CANCELLED" => tr("Cancelled", "已取消"),
        "UNCERTAIN" => tr("Check result", "结果待核对"),
        "DRIFTED" => tr("Base changed", "基线已变化"),
        other => other,
    }
}

fn method(b: &Value) -> &str {
    match text(&b["method"]) {
        "archive" => tr("Archive", "源码包"),
        "directory" => tr("Directory", "还原目录"),
        "git" => tr("Local Git", "本机 Git"),
        "github" => "GitHub",
        other => other,
    }
}

fn reviewable(m: &Value) -> bool {
    let b = &m["body"];
    m["kind"] == "delivery"
        && ["operation_id", "instance", "project"]
            .iter()
            .all(|k| !text(&m[k]).is_empty())
        && b["version"].is_u64()
        && b["revision"].is_u64()
        && matches!(
            text(&b["method"]),
            "archive" | "directory" | "git" | "github"
        )
        && matches!(text(&b["state"]), "WAITING_APPROVAL" | "REVOKED" | "FAILED")
        && !items(&b["actions"]).is_empty()
        && items(&b["actions"]).iter().all(|a| {
            matches!(
                text(a),
                "restore" | "archive" | "create_branch" | "push" | "open_pr"
            )
        })
}

// The server enforces the decision. Don't offer to sign off if the
// information we need to display is missing or differs from the card.
fn complete_plan(v: &Value) -> bool {
    let p = &v["plan"];
    let d = &v["destination"];
    if p["method"] != v["method"]
        || p["destination"] != *d
        || !v["automatic"].is_boolean()
        || !v["expires_ms"].is_i64()
        || !p["entry_count"].is_u64()
        || !p["bytes"].is_u64()
        || [
            &p["digest"],
            &v["source"]["snapshot_id"],
            &v["digest"],
            &v["review_id"],
        ]
        .iter()
        .any(|s| text(s).is_empty())
    {
        return false;
    }
    match text(&v["method"]) {
        "archive" | "directory" => !text(d).is_empty() && p["baseline"] == "absent",
        "git" | "github" => {
            !text(&d["repository"]).is_empty()
                && ["base_ref", "target_ref"]
                    .iter()
                    .all(|k| !text(&p[k]).is_empty() && p[k] == d[k])
                && !text(&p["base_commit"]).is_empty()
                && !text(&p["commit"]).is_empty()
                && p["pull_request"]["title"] == d["pull_request"]["title"]
        }
        _ => false,
    }
}

// Debug quoting makes control characters, line breaks and bidi overrides
// visible without interpreting them in the terminal.
fn quoted(v: &Value) -> String {
    format!("{:?}", text(v))
}

fn when(v: &Value) -> String {
    v.as_i64()
        .map(|ms| {
            format!(
                "{}:{:02}",
                timestamp(ms),
                ms.div_euclid(1000).rem_euclid(60)
            )
        })
        .unwrap_or_default()
}

pub(super) fn target(v: &Value) -> String {
    let d = &v["destination"];
    if d.is_string() {
        return format!("{}  {}", tr("New path", "新路径"), quoted(d));
    }
    let mut lines = vec![
        format!("{}  {}", tr("Repository", "仓库"), quoted(&d["repository"])),
        format!("{}  {}", tr("Base", "基线"), quoted(&d["base_ref"])),
        format!("{}  {}", tr("Branch", "分支"), quoted(&d["target_ref"])),
    ];
    if d["pull_request"].is_object() {
        lines.push(format!(
            "{}  {}",
            tr("PR title", "PR 标题"),
            quoted(&d["pull_request"]["title"])
        ));
    }
    lines.join("\n")
}

fn actions(v: &Value) -> String {
    items(v)
        .iter()
        .map(|a| {
            let name = match text(a) {
                "archive" => tr("Export archive", "导出源码包"),
                "restore" => tr("Restore to a new directory", "还原到新目录"),
                "create_branch" => tr("Create a new branch", "创建新分支"),
                "push" => tr("Push branch", "推送分支"),
                "open_pr" => tr("Open PR", "创建 PR"),
                _ => tr("Unknown", "未知动作"),
            };
            format!("{name} ({})", text(a))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn description(project: &str, v: &Value) -> String {
    let p = &v["plan"];
    let s = &v["source"];
    let mut lines = vec![
        format!("{} · V{} · {}", project, s["revision"], method(v)),
        actions(&v["actions"]),
        target(v),
    ];
    if p["commit"].is_string() {
        lines.push(format!(
            "{}  {}\n{}  {}",
            tr("Base commit", "原提交"),
            text(&p["base_commit"]),
            tr("Delivery commit", "交付提交"),
            text(&p["commit"])
        ));
        lines.push(
            if v["step"] == "open_pr" {
                tr("Already pushed. Only open the PR.", "已推送，仅创建 PR。")
            } else {
                tr(
                    "The target branch must be absent.",
                    "目标分支必须尚不存在。",
                )
            }
            .into(),
        );
        lines.push(tr("No merge or deployment.", "不包含合并或部署。").into());
    }
    lines.push(
        if v["automatic"] == true {
            tr(
                "Automatic scheduling can run it immediately.",
                "已开启自动调度，授权后可能立即执行。",
            )
        } else {
            tr(
                "Manual scheduling. Approval queues this order.",
                "手动调度，授权后此单进入队列。",
            )
        }
        .into(),
    );
    lines.extend([
        format!(
            "{}  {}",
            tr("Expires (local)", "授权截止（本地）"),
            when(&v["expires_ms"])
        ),
        format!(
            "{}  {} / {}",
            tr("Leader / executor", "负责人 / 执行人"),
            text(&v["leader"]),
            text(&v["executor"])
        ),
        format!(
            "{}  {}",
            tr("Requirement", "交付要求"),
            quoted(&v["acceptance"])
        ),
        format!(
            "{}  {} · {} {} · {} {}",
            tr("Snapshot", "快照"),
            text(&s["snapshot_id"]),
            p["entry_count"],
            tr("entries", "项"),
            p["bytes"],
            tr("bytes", "字节")
        ),
        format!("SHA-256  {}", text(&p["digest"])),
    ]);
    if p["changed_count"].is_number() {
        lines.push(format!(
            "{}  {}",
            tr("Changed paths", "变更路径"),
            p["changed_count"]
        ));
        if p["truncated"] == true {
            lines.push(
                tr(
                    "Partial list. Check delivery.changes for the complete list.",
                    "仅显示部分路径，可用 delivery.changes 核对全部。",
                )
                .into(),
            );
        }
        lines.extend(items(&p["changed_paths"]).iter().map(quoted));
    }
    lines.push(format!(
        "{}  {}",
        tr("Review digest", "计划摘要"),
        text(&v["digest"])
    ));
    lines.join("\n")
}

fn details(events: &[&Value]) -> String {
    let b = &events[0]["body"];
    let mut lines = vec![target(b)];
    match text(&b["state"]) {
        "UNCERTAIN" => lines.push(
            tr(
                "Check the target before taking further action.",
                "请先核对目标结果，禁止盲目重发。",
            )
            .into(),
        ),
        "DRIFTED" => lines.push(
            tr(
                "Reintegration and verification required.",
                "等待重新集成、验证和授权。",
            )
            .into(),
        ),
        _ => {}
    }
    if b["step"] == "open_pr" && !b["receipt"]["pull_request"].is_string() {
        lines.push(
            tr(
                "Branch pushed. No PR receipt yet.",
                "分支已推送，PR 尚无回执。",
            )
            .into(),
        );
    }
    if reviewable(events[0]) {
        lines.push(actions(&b["actions"]));
    }
    let r = &b["receipt"];
    if r.is_object() {
        lines.push(format!(
            "\n{}  {}",
            if r["reconciled"] == true {
                tr("Reconciled", "已补记回执")
            } else {
                tr("Receipt", "交付回执")
            },
            when(&r["confirmed_ms"])
        ));
        if let Some(url) = r["pull_request"].as_str() {
            lines.push(format!("PR #{}  {url}", r["number"]));
        }
        if let Some(commit) = r["commit"].as_str() {
            lines.push(format!("{}  {commit}", tr("Commit", "提交")));
        }
        lines.push(format!("SHA-256  {}", text(&r["digest"])));
    }
    let grant = &b["grant"];
    if grant.is_object() {
        let actor = if grant["via_device"] == true {
            tr("Paired device", "配对设备")
        } else {
            tr("Admin", "管理端")
        };
        lines.push(format!(
            "\n{} · {actor}  {}\n{}\n{}  {}",
            tr("Approved", "授权记录"),
            when(&grant["approved_ms"]),
            actions(&grant["actions"]),
            tr("Expires", "截止"),
            when(&grant["expires_ms"])
        ));
    }
    for key in ["reason", "revoked"] {
        if b[key].is_string() {
            lines.push(quoted(&b[key]));
        }
    }
    lines.push(format!(
        "\n{} · {}",
        tr("History", "交付记录"),
        text(&b["id"])
    ));
    for m in events {
        lines.push(format!(
            "{}  {} · {}",
            when(&m["created_ms"]),
            state(&m["body"]),
            text(&m["body"]["event"])
        ));
    }
    lines.join("\n")
}

fn stale() -> String {
    tr(
        "Delivery changed. Refresh and review again.",
        "交付记录已变化，请刷新并重新核对。",
    )
    .into()
}

impl App {
    pub(super) fn delivery_rows(&self) -> Vec<Row> {
        if !self.room.delivery.read {
            return Vec::new();
        }
        let mut groups = BTreeMap::<&str, Vec<&Value>>::new();
        for m in self
            .room
            .messages
            .iter()
            .rev()
            .filter(|m| m["kind"] == "delivery")
        {
            groups.entry(text(&m["operation_id"])).or_default().push(m);
        }
        let can_review = |m: &Value| self.room.delivery.confirm && reviewable(m);
        let mut grouped = groups.into_values().collect::<Vec<_>>();
        grouped.sort_by_key(|g| (!can_review(g[0]), Reverse(g[0]["message_id"].as_u64())));
        grouped
            .into_iter()
            .map(|events| {
                let m = events[0];
                let b = &m["body"];
                let mut ops = Vec::new();
                if can_review(m) {
                    ops.extend([Action::ReviewDelivery(true), Action::ReviewDelivery(false)]);
                }
                ops.push(Action::Inspect);
                shared(
                    &format!("{} · V{} · {}", method(b), b["revision"], state(b)),
                    &format!(
                        "{} · {} #{}",
                        text(&m["project"]),
                        tr("Delivery", "交付"),
                        m["message_id"]
                    ),
                    details(&events),
                    format!("delivery:{}", text(&m["operation_id"])),
                    ops,
                )
            })
            .collect()
    }

    pub(super) fn delivery_preview(&self) -> Result<Value> {
        let m = self
            .selected_source()
            .filter(|m| self.room.delivery.confirm && reviewable(m))
            .ok_or_else(stale)?;
        if !self.project.is_empty()
            && (m["project"] != self.project || m["instance"] != self.data["board"]["instance"])
        {
            return Err(stale());
        }
        Ok(
            json!({"action":"delivery_preview","project":m["project"],"expected_instance":m["instance"],
            "operation_id":m["operation_id"],"version":m["body"]["version"]}),
        )
    }

    pub(super) fn show_delivery_review(&mut self, approve: bool, v: &Value) -> Result<()> {
        self.room.forget_review();
        let mut request = self.delivery_preview()?;
        let b = &self.selected_source().ok_or_else(stale)?["body"];
        if request["version"] != v["version"]
            || request["expected_instance"] != v["instance"]
            || request["operation_id"] != v["operation_id"]
            || !complete_plan(v)
            || [
                "id",
                "destination",
                "method",
                "actions",
                "leader",
                "executor",
                "step",
            ]
            .iter()
            .any(|k| v[k] != b[k])
            || v["source"]["revision"] != b["revision"]
        {
            return Err(stale());
        }
        let description = description(text(&request["project"]), v);
        request["action"] = json!("delivery_decide");
        request["approve"] = json!(approve);
        request["review_id"] = v["review_id"].clone();
        self.room.review = Some(Review {
            request,
            description,
        });
        self.popup_scroll = 0;
        self.dialog = Some(Dialog::Confirm(
            Op::Talk(Action::DecideDelivery(approve)),
            String::new(),
        ));
        Ok(())
    }

    pub(super) fn delivery_decision(&mut self, approve: bool) -> Result<Value> {
        let reviewed = self.room.review.take().ok_or_else(stale)?.request;
        let scope = self.delivery_preview()?;
        if reviewed["approve"] != approve
            || ["project", "expected_instance", "operation_id", "version"]
                .iter()
                .any(|k| scope[k] != reviewed[k])
        {
            return Err(stale());
        }
        Ok(reviewed)
    }

    pub(super) async fn handle_delivery(
        &mut self,
        client: &AdminClient,
        action: Action,
    ) -> Result<()> {
        let request = self.make_request(action, "")?;
        let response = match client.conversation(request).await {
            Ok(v) => v,
            Err(e) if e.starts_with("HTTP 409:") => {
                self.load_room(client, self.project.clone(), false).await?;
                if e.contains("delivery_decision_conflict") {
                    return Err(format!(
                        "{}\n{e}",
                        tr(
                            "Another decision was already recorded. Check the current card.",
                            "另一端已做出不同决定，请查看当前交付记录。"
                        )
                    ));
                }
                return Err(format!("{}\n{e}", stale()));
            }
            Err(e) => return Err(e),
        };
        if let Action::ReviewDelivery(approve) = action {
            return self.show_delivery_review(approve, &response);
        }
        self.load_room(client, self.project.clone(), false).await?;
        self.notice = if response["approved"] == true {
            tr(
                "Approval recorded. Check delivery status.",
                "已记录授权，请查看交付状态。",
            )
        } else {
            tr("Delivery declined.", "已拒绝交付。")
        }
        .into();
        Ok(())
    }
}
