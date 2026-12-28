use super::*;

fn place(d: &Value) -> String {
    if d.is_object() {
        format!(
            "{} · {} → {}",
            label(&d["repository"]),
            label(&d["base_ref"]),
            label(&d["target_ref"])
        )
    } else {
        label(d)
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let o = &e["order"];
    let s = &o["source"];
    let d = &o["destination"];
    let v = &e["review"];
    let step = match text(&e["action"]) {
        "inspect" => tr(
            "Register and inspect the base and target once. Publishing needs separate approval.",
            "登记并核实一次来源和目标。实际发布需要另行确认。",
        ),
        "prepare" => tr(
            "Register only. No external write.",
            "仅登记交付单，不写入目标。",
        ),
        "revise" => tr(
            "Replace the delivery order. Its earlier approval expires.",
            "修订交付单，旧单授权失效。",
        ),
        "cancel" => tr(
            "Cancel unissued steps. Already issued work cannot be undone.",
            "取消尚未发出的步骤。已发出的操作不可撤回。",
        ),
        "revoke" => tr(
            "Revoke the grant for unissued steps. Issued work still needs reconciliation.",
            "撤销未发出步骤的授权。已发出的操作仍需核对。",
        ),
        "reassign" => tr(
            "Change executor and clear the previous grant. Publishing requires new approval.",
            "改派执行人并清除原授权。再次发布需重新批准。",
        ),
        "retry" => tr(
            "Retry the failed step now under its existing grant. No extension.",
            "立即重试已确认失败的步骤。沿用原授权，不延期。",
        ),
        "reconcile" => tr(
            "Check the missing receipt once. No retry or new write.",
            "只核验一次未知结果，不重新发出。",
        ),
        _ => tr(
            "Publish now · exact target and version · approval expires after 15 min",
            "立即交付 · 仅此目标和版本 · 授权 15 分钟有效",
        ),
    };
    lines.push(format!(
        "{} · {} · v{} · {}",
        label(&e["target"]["project"]),
        label(&o["method"]),
        s["revision"],
        step
    ));
    lines.push(format!("{}  {}", tr("Destination", "目标"), place(d)));
    if d["pull_request"].is_object() {
        lines.push(format!("PR  {}", label(&d["pull_request"]["title"])));
    }
    if o["baseline"]["commit"].is_string() {
        lines.push(format!(
            "{} v{} · {} · {}",
            tr("Baseline", "来源基线"),
            o["baseline"]["revision"],
            label(&o["baseline"]["snapshot_id"]),
            label(&o["baseline"]["commit"])
        ));
    }
    if e["action"] == "reassign" {
        lines.push(format!(
            "{}  #{} → {} #{} · {} #{}",
            tr("Executor", "执行人"),
            label(&o["executor"]),
            label(&e["person"]["name"]),
            label(&e["after"]["executor"]),
            tr("Leader", "负责人"),
            label(&e["after"]["leader"]),
        ));
        if e["reference_diff"].is_object() {
            lines.push(
                tr(
                    "Check changed name or appointment.",
                    "姓名或任职有变化，请重新核对。",
                )
                .into(),
            );
        }
    }
    if e["action"] == "retry" {
        lines.push(format!(
            "{} {} · {} {} · {} {}",
            tr("Attempt", "已尝试"),
            o["attempt"],
            tr("Previous failure", "上次失败"),
            label(&o["reason"]),
            tr("Grant expires", "授权截止"),
            o["expires_ms"]
                .as_i64()
                .map(conversation::time_label)
                .unwrap_or_default()
        ));
    }
    if matches!(text(&e["action"]), "publish" | "retry") {
        lines.push(format!(
            "{}  {}",
            tr("Approved actions", "本次动作"),
            items(&v["actions"])
                .iter()
                .map(label)
                .collect::<Vec<_>>()
                .join(" + ")
        ));
    }
    if o["method"] == "github"
        && matches!(
            text(&e["action"]),
            "inspect" | "publish" | "retry" | "reconcile"
        )
    {
        lines.push(
            tr(
                "GitHub · access this repository with the configured adapter.",
                "GitHub · 使用已配置账号核实此仓库。",
            )
            .into(),
        );
    }
    let plan = &v["plan"];
    if plan["bytes"].is_number() {
        lines.push(format!(
            "{} · {} B · {}  {}",
            tr("New path only", "仅写入不存在的路径"),
            plan["bytes"],
            tr("Entries", "条目"),
            plan["entry_count"]
        ));
    }
    if o["pushed"] == true {
        lines.push(
            tr(
                "Branch already pushed. Never push it again.",
                "分支已推送，不会再次推送。",
            )
            .into(),
        );
        if o["pushed_commit"].is_string() {
            lines.push(format!(
                "{}  {}",
                tr("Push receipt", "推送回执"),
                label(&o["pushed_commit"])
            ));
        }
    }
    if matches!(text(&o["state"]), "ISSUED" | "UNCERTAIN") {
        lines.push(
            tr(
                "Already issued. Reconcile this delivery ID at the destination before retrying.",
                "已发出，结果待核对。请用此交付单号核对目标回执，禁止重发。",
            )
            .into(),
        );
    } else if e["after"].is_object() {
        lines.push(format!(
            "{} → {} · {}",
            label(&o["state"]),
            label(&e["after"]["state"]),
            if o["issued"] == true {
                tr("Previous step issued", "当前步骤曾发出")
            } else {
                tr("Current step not issued", "当前步骤尚未发出")
            }
        ));
    }
    lines.push(
        tr(
            "No merge or deployment · no engineering Run",
            "不合并、不部署 · 不启动工程任务",
        )
        .into(),
    );
    lines.push(format!(
        "{}  {} · {}  {}",
        tr("Leader", "负责人"),
        label(&o["leader"]),
        tr("Executor", "执行人"),
        label(&o["executor"])
    ));
    lines.push(format!(
        "{}  {} · {}  {}",
        tr("Snapshot", "已验收快照"),
        label(&s["snapshot_id"]),
        tr("Verification", "验证"),
        label(&s["verification_run"])
    ));
    lines.push(format!(
        "{}  {}",
        tr("Acceptance", "验收依据"),
        label(&o["acceptance"])
    ));
    if o["id"].is_string() {
        lines.push(format!(
            "{} · {} · v{} · {}",
            label(&o["id"]),
            label(&o["state"]),
            o["serial"],
            label(&o["operation_id"])
        ));
    }
    if e["action"] == "revise" {
        lines.push(format!(
            "{} · v{}",
            label(&e["input"]["id"]),
            e["input"]["serial"]
        ));
    }
    for k in ["digest", "repository_id", "commit", "tree"] {
        if plan[k].is_string() {
            lines.push(format!("{k}  {}", label(&plan[k])));
        }
    }
}

pub(super) fn receipt(item: &Value) -> String {
    let status = text(&item["status"]);
    let message = match status {
        "UNCERTAIN" | "ISSUED" => tr(
            "Outcome unknown. Check the receipt before any retry.",
            "执行结果未知，请先核验回执。",
        ),
        "DRIFTED" => tr(
            "Baseline changed. Review a new version.",
            "基线已变化，需重新核对。",
        ),
        "FAILED" => tr(
            "Confirmed failure. Review before retrying.",
            "已确认失败，重试前请核对。",
        ),
        "SUCCEEDED" => tr("Delivery confirmed", "交付已确认"),
        "REVOKED" => tr(
            "Grant revoked. Issued work remains.",
            "已撤权，保留已发出的操作。",
        ),
        "WAITING_APPROVAL" if item["action"] == "reassign" => {
            tr("Reassigned. Awaiting new approval.", "已改派，待重新批准。")
        }
        "WAITING_APPROVAL" => tr("Registered. Awaiting approval.", "仅登记，待批准。"),
        "CANCELLED" => tr("Cancelled", "已取消"),
        "NOT_ISSUED" => tr(
            "No write issued. Check the destination again.",
            "未发出写入，请重新核实目标。",
        ),
        _ => tr("Delivery status", "交付状态"),
    };
    let mut summary = format!("{message} · {status}");
    if item["delivery"].is_string() {
        summary.push_str(&format!(
            " · {} v{} · {}",
            label(&item["delivery"]),
            item["revision"],
            place(&item["destination"])
        ));
    }
    if item["action"] == "reassign" && item["executor"].is_string() {
        summary.push_str(&format!(
            " · {} #{}",
            tr("Executor", "执行人"),
            label(&item["executor"])
        ));
    }
    for v in [
        &item["reason"],
        &item["pull_request"]["url"],
        &item["commit"],
    ] {
        if v.is_string() {
            summary.push_str(&format!(" · {}", label(v)));
        }
    }
    summary
}
