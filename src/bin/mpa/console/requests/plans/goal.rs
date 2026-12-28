use super::*;

fn action(v: &Value) -> &'static str {
    match text(&v["action"]) {
        "create" => tr("Create goal", "创建目标"),
        "run" => tr("Run one goal", "单目标开工"),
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
        "Queue only. Auto-run is off. Use /run to authorize this goal.",
        "仅排队，自动执行已关闭。可用 /run 单独授权此目标开工。",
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
        let owner = if text(&t["name"]).is_empty() {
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
            _ if e["grant"].is_object() => crate::language::msg!(
                "Authorize only this goal for up to {} calls. Work may start immediately.",
                "批准后仅授权此目标，最多调用 {} 次，可能立即开工。",
                e["grant"]["max_calls"]
            ),
            _ if t["managed"] != true => tr(
                "The resident team keeps its assignment policy.",
                "批准后按常驻团队现有规则分派。",
            )
            .into(),
            _ if t["automatic"] == true => tr(
                "Auto-run is on. Queuing may start work immediately.",
                "已开启自动执行，批准入队后可能立即开工。",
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
        lines.push(format!("{field}  {}", view::visible(text(&o[k]))))
    }
    let paths = items(&o["write_paths"]);
    lines.push(if paths.is_empty() {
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
    if e["dispatch"] == "run" || t["automatic"] == true {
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
    let grant = &e["grant"];
    if grant.is_object() {
        if e["execution_defaults"] == true {
            lines.push(
                tr(
                    "Unspecified limits use the Run form defaults",
                    "未指定的上限沿用开工表单默认值",
                )
                .into(),
            )
        }
        lines.push(format!(
            "{} {} · {} {}",
            tr(
                "Single goal · max runs and meetings",
                "单目标 · 工程运行和会议调用合计上限"
            ),
            grant["max_calls"],
            tr("until", "截至"),
            conversation::time_label(grant["deadline_ms"].as_i64().unwrap_or_default()),
        ));
        lines.push(format!(
            "{} · {}",
            match text(&grant["children"]) {
                "scope" => tr("Include future tasks within scope", "包含范围内新增子任务"),
                "current" => tr("Current tasks only", "仅包含当前子任务"),
                _ => tr("No child tasks", "不含子任务"),
            },
            if grant["meetings"] == true {
                tr("Includes meetings", "含会议")
            } else {
                tr("No meetings", "不含会议")
            }
        ));
        if let Some(orders) = grant["approved"].as_object() {
            if !orders.is_empty() {
                lines.push(format!(
                    "{} {}",
                    tr("Approved child tasks", "覆盖子任务"),
                    orders.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        lines.push(
            tr(
                "Other goals remain queued · revoke in goal grants",
                "其他目标不启动 · 可在单目标授权中撤销",
            )
            .into(),
        );
    } else if t["automatic"] == true && o["next_state"] != "DRAFT" {
        lines.push(
            tr(
                "Existing project scheduling may start work",
                "已有项目调度可能启动工作",
            )
            .into(),
        );
    } else if t["grant"].is_object() {
        lines.push(format!(
            "{} {} · {} {} · {}",
            tr("Existing grant", "已有单目标授权"),
            label(&t["grant"]["goal"]),
            tr("Remaining", "剩余次数"),
            t["grant"]["remaining"],
            tr("No new authorization", "不新增授权")
        ));
    } else if t["managed"] != true {
        lines.push(
            tr(
                "Resident team · current assignment policy remains in effect",
                "常驻团队 · 保留原分派规则",
            )
            .into(),
        );
    } else {
        lines.push(
            tr(
                "No additional engineering authorization",
                "不新增工程运行授权",
            )
            .into(),
        )
    }
    lines.push(format!(
        "{}  {}",
        tr("On approval", "批准后"),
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
        state(&v["state"])
    );
    if v["grant_id"].is_string() {
        s.push_str(&format!(
            "\n{} {} · {} {}",
            tr("Grant", "单目标授权"),
            label(&v["grant_id"]),
            tr("Remaining", "剩余次数"),
            v["remaining"]
        ));
    }
    if v["queue_only"] == true {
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
