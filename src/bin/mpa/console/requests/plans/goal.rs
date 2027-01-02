use super::*;

pub(super) fn independent_review() -> &'static str {
    tr(
        "Independent verification required by a team member other than the leader or any contributor",
        "需另由一名未参与产出的组员独立核验，负责人复核不能替代",
    )
}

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
            "{} #{} · {}",
            tr("Verified by", "验证人"),
            label(&proof["owner"]),
            label(&proof["run"])
        ))
    }
    if e["input"]["note"].is_string() {
        lines.push(format!(
            "{}  {}",
            tr("Review note", "审核意见"),
            label(&e["input"]["note"])
        ))
    }
    if o["last_rework"]["note"].is_string() {
        lines.push(format!(
            "{} v{} · {}",
            tr("Previous rework decision", "上次返工决定"),
            o["last_rework"]["version"],
            label(&o["last_rework"]["note"])
        ));
        lines.push(tr("Original order terms", "原单初始要求").into());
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
        lines.push(independent_review().into())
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
    if e["input"]["action"] == "version.promote" {
        lines.push(format!(
            "{}  {}",
            tr("Verification evidence", "验证证据"),
            label(&o["group"]["verification"]["evidence"])
        ));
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
        state(&v["state"])
    );
    if v["planning"] == true {
        s.push_str(tr(
            "\nLeader planning · read-only inspection",
            "\n待负责人规划 · 只读勘察",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_promotion_shows_the_reviewed_target_before_the_original_terms() {
        let mut lines = Vec::new();
        review(
            &json!({
                "action":"accept","target":{"project":"p","leader":"7"},
                "input":{"action":"version.promote","note":"human-decision"},
                "order":{"version":17, "state":"SUBMITTED","id":"root","outcome":"original-goal",
                    "last_rework":{"version":12,"note":"revision-note"},
                    "group":{"revision":4,"snapshot_id":"reviewed-snapshot",
                        "verification":{"owner":"9","run":"independent-run","evidence":"proof-ref"}}}
            }),
            &mut lines,
        );
        let body = lines.join("\n");
        let original = body.find("original-goal").unwrap();
        for marker in [
            "4 → 5",
            "reviewed-snapshot",
            "independent-run",
            "human-decision",
            "revision-note",
        ] {
            assert!(body.find(marker).unwrap() < original);
        }
        assert!(body.contains("proof-ref"));
    }
}
