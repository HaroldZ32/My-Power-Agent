use super::*;

fn action(v: &Value) -> &'static str {
    match text(&v["action"]) {
        "create" => tr("Create goal", "创建目标"),
        "publish" => tr("Queue draft", "草稿入队"),
        "accept" => tr("Accept result", "验收成果"),
        "rework" => tr("Return for rework", "要求返工"),
        _ => tr("Goal", "目标"),
    }
}

fn state(v: &Value) -> &'static str {
    match text(v) {
        "DRAFT" => tr("Registered draft", "已登记草稿"),
        "READY" => tr("Queued · awaiting claim", "已排队，待领取"),
        "RUNNING" => tr("Claimed · check run status", "已领取，详见运行状态"),
        "SUBMITTED" => tr("Submitted for review", "已提交，等待验收"),
        "ACCEPTED" => tr("Accepted", "已验收"),
        "WAITING" => tr("Waiting", "正在等待"),
        _ => tr("See board", "查看看板"),
    }
}

fn queue_hint() -> &'static str {
    tr(
        "Waiting for release. Check the order and project status.",
        "暂未领取，请查看工单和工程的暂停状态。",
    )
}

fn seat_line(id: &str, v: &Value) -> String {
    let p = &v["profile"];
    format!(
        "#{} · {} · {} · {} · {}",
        view::visible(id),
        label(&p["harness"]),
        v["account"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("Account unavailable", "账号不可用").into()),
        p["model"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("Default model", "默认模型").into()),
        p["profile_id"]
            .as_str()
            .map(|name| format!("{} v{}", view::visible(name), p["revision"]))
            .unwrap_or_else(|| tr("Current seat", "当前席位").into())
    )
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let o = &e["order"];
    let t = &e["target"];
    if e["action"] == "create" {
        let owner = if t["leader"].is_null() {
            tr("Awaiting a project leader", "待任命项目负责人").into()
        } else if text(&t["name"]).is_empty() {
            format!("#{}", label(&t["leader"]))
        } else {
            format!("{} #{}", label(&t["name"]), label(&t["leader"]))
        };
        lines.push(crate::language::msg!(
            "Execution plan · Create goal · {}\n{} will lead the work on {}.",
            "执行计划 · 创建目标 · {}\n由 {} 负责，目标是{}。",
            label(&t["project"]),
            owner,
            label(&o["outcome"])
        ));
        lines.push(match text(&e["dispatch"]) {
            "register" => tr(
                "Save as a draft. No work starts.",
                "批准后保存为草稿，不会开工。",
            )
            .into(),
            "hold" => tr(
                "Hold this goal until you release it.",
                "此目标暂缓，等待你解除。",
            )
            .into(),
            _ if t["stopped"] == true => {
                tr("Project stopped. No new claims.", "项目已停止，暂不领取。").into()
            }
            _ if e["input"]["planning"] == true => tr(
                "The Leader will inspect the project read-only before assigning work.",
                "负责人会先只读勘察，再分配任务。",
            )
            .into(),
            "execute" => tr(
                "Dispatch this goal. The team will claim it when ready.",
                "已派发的任务会在条件满足后领取。",
            )
            .into(),
            _ => queue_hint().into(),
        });
    } else {
        lines.push(format!(
            "{}    {} · {} {} #{}",
            action(e),
            label(&t["project"]),
            tr("Leader", "负责人"),
            label(&t["name"]),
            label(&t["leader"])
        ));

        lines.push(format!(
            "{} v{} · {}",
            label(&o["id"]),
            o["version"],
            state(&o["state"])
        ));
    }
    if e["action"] != "create" {
        lines.push(format!(
            "{}  {}",
            tr("Outcome", "预期结果"),
            label(&o["outcome"])
        ));
    }
    for (k, field) in [
        ("scope", tr("Scope", "范围")),
        ("acceptance", tr("Acceptance", "验收条件")),
    ] {
        let detail = text(&o[k]);
        if !detail.trim().is_empty() {
            lines.push(format!("{field}  {}", view::visible(detail)));
        }
    }
    let paths = items(&o["write_paths"]);
    let planning_change = e["action"] == "create"
        && e["input"]["planning"] == true
        && e["input"]["work_kind"] == "change";
    lines.push(if paths.is_empty() && planning_change {
        tr(
            "The Leader will select files within project permissions after inspection.",
            "负责人勘察后会在工程权限内确定可写文件。",
        )
        .to_owned()
    } else if paths.is_empty() {
        tr("Read only · no file writes", "只读 · 不写文件").to_owned()
    } else {
        format!(
            "{}  {}",
            tr("Write limit", "写入上限"),
            paths.iter().map(label).collect::<Vec<_>>().join(", ")
        )
    });
    if o["require_independent"] == true {
        lines.push(tr("Independent verification required", "要求独立验证").into())
    }
    if o["result"].is_string() {
        lines.push(format!(
            "{} {}",
            tr("Evidence", "成果依据"),
            view::visible(text(&o["result"]))
        ));
        for k in ["delivery_run", "snapshot_id", "commit", "artifact_id"] {
            if let Some(val) = o[k].as_str() {
                lines.push(format!("{k}  {}", view::visible(val)))
            }
        }
    }
    if e["input"]["note"].is_string() {
        lines.push(format!(
            "{}  {}",
            tr("Review note", "审核意见"),
            label(&e["input"]["note"])
        ))
    }
    if e["input"]["action"] == "version.promote" {
        let group = &o["group"];
        let proof = &group["verification"];
        lines.push(format!(
            "{} {} → {} · {}",
            tr("Project baseline", "项目基线"),
            group["revision"],
            group["revision"].as_i64().unwrap_or_default() + 1,
            label(&group["snapshot_id"])
        ));
        lines.push(format!(
            "{} #{} · {} · {}",
            tr("Verified by", "验证人"),
            label(&proof["owner"]),
            label(&proof["run"]),
            label(&proof["evidence"])
        ))
    }
    if t["baseline"]["revision"].is_number() && e["input"]["action"] != "version.promote" {
        lines.push(format!(
            "{} {} · {}",
            tr("Baseline", "基线"),
            t["baseline"]["revision"],
            label(&t["baseline"]["snapshot_id"])
        ));
    }
    if t["leader"].is_null() {
        lines.push(
            tr(
                "Appoint a Leader to enable claims.",
                "请先任命项目负责人，之后团队才能领取。",
            )
            .into(),
        );
    } else if e["dispatch"] == "execute" || t["automatic"] == true {
        lines.push(format!(
            "{}  {}",
            tr("Current assignment", "现任配置"),
            seat_line(text(&t["leader"]), t)
        ));
        if let Some(team) = t["team"].as_object() {
            for (id, seat) in team {
                lines.push(format!(
                    "{}  {}",
                    tr("Eligible seat", "可委派席位"),
                    seat_line(id, seat)
                ));
            }
        }
    }
    lines.push(format!(
        "{}  {}",
        tr("Next state", "后续状态"),
        state(&o["next_state"])
    ));
    if !items(&o["blockers"]).is_empty() {
        lines.push(format!("{} {}", tr("Blockers", "阻碍"), o["blockers"]))
    }
    lines.push(
        tr(
            "No push, merge, deployment or delivery",
            "不推送、合并、部署或交付",
        )
        .into(),
    );
}

pub(super) fn receipt(v: &Value) -> String {
    let mut s = format!(
        "{} {} · {} v{} · {}",
        action(v),
        label(&v["project"]),
        label(&v["id"]),
        v["version"],
        if v["action"] == "create" && v["state"] == "READY" {
            tr(
                "Queued at dispatch · see Work for current status",
                "派发时已排队，当前状态见工作看板",
            )
        } else {
            state(&v["state"])
        }
    );
    if let Some(owner) = v["owner"].as_str().filter(|id| !id.is_empty()) {
        s.push_str(&format!(
            " · {} #{}",
            tr("Leader", "负责人"),
            view::visible(owner)
        ));
    }
    if v["planning"] == true
        && v["owner"] != ""
        && !items(&v["blockers"]).iter().any(|b| b == "missing_leader")
    {
        s.push_str(tr(
            "\nLeader planning · read-only inspection",
            "\n待负责人规划 · 只读勘察",
        ));
    }
    let blockers = items(&v["blockers"]);
    if !blockers.is_empty() {
        use crate::console::work;
        let reasons = blockers
            .iter()
            .map(|b| work::reason(&label(b)))
            .collect::<Vec<_>>();
        s.push_str(&format!(
            "\n{} · {}",
            tr("Blocked", "暂未领取"),
            reasons.join(" · ")
        ));
        let actor = text(&v["actor"]);
        let next = text(&v["next"]);
        if !actor.is_empty() && !next.is_empty() {
            let who = if actor.bytes().all(|c| c.is_ascii_digit()) {
                format!("#{actor}")
            } else {
                view::visible(work::label(actor))
            };
            s.push_str(&format!(" · {who} · {}", view::visible(work::label(next))));
        }
    } else if v["queue_only"] == true {
        s.push('\n');
        s.push_str(queue_hint());
    }
    if v["read_only"] == true && v["action"] == "create" {
        s.push_str(tr("\nRead only · no file writes", "\n只读 · 不写文件"));
    }
    if v["revision"].is_number() {
        s.push_str(&format!(
            " · {} {}",
            tr("Approved revision", "已验收版本"),
            v["revision"]
        ));
    }
    s
}

#[test]
fn v05_goal_paths_distinguish_planned_changes_from_read_only_work() {
    let render = |kind: &str, paths: Value| {
        let mut lines = Vec::new();
        review(
            &serde_json::json!({"action":"create","dispatch":"execute",
                "input":{"planning":true,"work_kind":kind},
                "target":{"leader":"9415","project":"Notebook"},
                "order":{"outcome":"Adjust the parser and add tests","scope":"",
                    "acceptance":"","write_paths":paths}}),
            &mut lines,
        );
        lines
    };
    let pending = render("change", serde_json::json!([]));
    let read_only = tr("Read only · no file writes", "只读 · 不写文件");
    assert!(!pending.iter().any(|line| line == read_only), "{pending:?}");
    assert!(pending
        .iter()
        .any(|line| line.contains(tr("within project permissions", "在工程权限内"))));
    for label in [tr("Scope", "范围"), tr("Acceptance", "验收条件")] {
        assert!(!pending.iter().any(|line| line.trim() == label));
    }
    let limited = render("change", serde_json::json!(["parser.py"]));
    assert!(limited.iter().any(|line| line.contains("parser.py")));
    assert!(!limited.iter().any(|line| line == read_only));
    assert!(render("read_only", serde_json::json!([]))
        .iter()
        .any(|line| line == read_only));
}

#[test]
fn v05_goal_paths_receipt_is_a_snapshot_at_dispatch() {
    let receipt = receipt(&serde_json::json!({"action":"create","project":"Archive",
        "owner":"9202","id":"WO-sample","version":1,"state":"READY","planning":true}));
    assert!(receipt.contains(tr("at dispatch", "派发时")), "{receipt}");
    assert!(receipt.contains(tr("Work", "工作看板")), "{receipt}");
    assert!(receipt.contains("WO-sample") && receipt.contains("9202"));
}
