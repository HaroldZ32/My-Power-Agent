//! A proposal is visible only on its anchor. Never turn its contents into
//! an approval, a dispatch or a navigation target.
use super::*;
mod changes;
mod readiness;

fn owner(member: &Value) -> String {
    match text(&member["owner_status"]) {
        "verified" if member["owner"]["agent"].is_string() => {
            format!("#{}", safe(&member["owner"]["agent"]))
        }
        "restricted" => tr("Restricted", "不可见").into(),
        "stale" => tr("Recheck appointment", "任命有变").into(),
        _ => tr("Unassigned", "未指定").into(),
    }
}

// A member carries only its public phase. It has no execution detail or
// navigation authority, so an action hint here would target the anchor.
fn progress(member: &Value) -> &'static str {
    let phase = text(&member["state"]);
    if member["needs_reconciliation"] == true {
        return match phase {
            "accepted" | "failed" | "cancelled" | "decision" => {
                matter_progress::execution(&serde_json::json!({
                    "phase":phase,"needs_reconciliation":true
                }))
            }
            _ => tr("Check original outcome", "核查原执行"),
        };
    }
    match phase {
        "submitted" => tr("Submitted", "已提交"),
        "blocked" if member["reason"].is_string() => label(member),
        "queued" | "claimed" | "running" | "meeting" | "waiting" | "decision" | "blocked"
        | "reconcile" | "rework" | "failed" | "accepted" | "cancelled" | "unverified" => {
            matter_progress::execution(&serde_json::json!({"phase":phase}))
        }
        _ => label(member),
    }
}

fn requirement(member: &Value) -> &'static str {
    if member["required"] == true {
        tr("Required", "必要")
    } else {
        tr("Optional", "可选")
    }
}

fn versions(member: &Value) -> String {
    let mut out = String::new();
    if let Some(version) = member["revision"].as_u64() {
        out.push_str(&format!("  ·  {} v{version}", tr("Brief", "交办")));
    }
    if let Some(version) = member["order_version"].as_u64() {
        out.push_str(&format!(
            "  ·  {} v{version}",
            tr("Original order", "原根单")
        ));
    }
    out
}

fn check_label(members: &[Value], changes: &Value, check: &Value) -> String {
    let position = |id: &Value| {
        if let Some(index) = members
            .iter()
            .position(|m| id.is_string() && m["assignment_ref"] == *id)
        {
            return (index + 1).to_string();
        }
        if changes["state"] == "compared" {
            if let Some(old) = items(&changes["removed"])
                .iter()
                .find(|m| id.is_string() && m["assignment_ref"] == *id && m["position"].is_u64())
            {
                return format!("{} #{}", tr("Prior", "原"), old["position"]);
            }
        }
        "—".into()
    };
    let group = items(&check["inputs"])
        .iter()
        .map(position)
        .collect::<Vec<_>>()
        .join(" + ");
    format!(
        "{group}  →  {} {}",
        tr("Verifier item", "核验分项"),
        position(&check["verifier_ref"])
    )
}

pub(super) fn append(lines: &mut Vec<Line<'static>>, proposal: &Value) {
    if proposal["state"] == "restricted" {
        lines.push(Line::default());
        lines.push(
            Line::from(format!(
                "{}  v{}  ·  {}",
                tr("Joint proposal", "共同安排提案"),
                proposal["arrangement_revision"],
                tr(
                    "Some items cannot be verified. Review the proposal.",
                    "部分分项无法核实，请重新核对"
                )
            ))
            .fg(GOLD),
        );
        return;
    }
    if proposal["state"] != "proposed" {
        return;
    }
    let members = items(&proposal["members"]);
    lines.push(Line::default());
    lines.push(
        Line::from(format!(
            "{}  v{}  ·  {}",
            tr("Joint proposal", "共同安排提案"),
            proposal["arrangement_revision"],
            tr(
                "No work or access granted by this proposal",
                "仅记录提案，不派工或授权"
            )
        ))
        .fg(ACCENT)
        .bold(),
    );
    lines.push(Line::from(safe(&proposal["purpose"])));
    if proposal["deadline_ms"].is_i64() {
        lines.push(
            Line::from(format!(
                "{}  {}",
                tr("Deadline", "截止时间"),
                at(&proposal["deadline_ms"])
            ))
            .fg(GOLD),
        );
    }
    let changes = &proposal["changes"];
    if changes["state"] == "compared"
        && changes["before"]["deadline_ms"].is_i64()
        && proposal["deadline_ms"].is_null()
    {
        lines.push(Line::from(tr("No deadline in this revision", "本版未设截止时间")).fg(GOLD));
    }
    changes::append(lines, members, changes);
    for (i, member) in members.iter().enumerate() {
        let progress = progress(member);
        lines.push(
            Line::from(format!(
                "{}. {}{}  ·  {}  ·  {} {}  ·  {progress}{}",
                i + 1,
                safe(&member["project"]),
                changes::tag(changes, member),
                requirement(member),
                tr("Lead", "负责人"),
                owner(member),
                versions(member),
            ))
            .fg(INK),
        );
        lines.push(
            Line::from(format!(
                "    {}  {}",
                tr("Deliverable", "预期成果"),
                safe(&member["deliverable"])
            ))
            .fg(MUTED),
        );
        changes::member(lines, changes, member);
    }
    for check in items(&proposal["joint_checks"]) {
        let label =
            if changes["state"] == "compared" && items(&changes["added_checks"]).contains(check) {
                tr("Added joint check", "新增共同核验")
            } else {
                tr("Check together", "共同核验")
            };
        lines.push(
            Line::from(format!("{label}  {}", check_label(members, changes, check))).fg(ACCENT),
        );
        readiness::append(lines, proposal, check);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_proposal_shows_only_its_revision_and_warning() {
        let mut lines = Vec::new();
        append(
            &mut lines,
            &serde_json::json!({
                "state":"restricted","arrangement_revision":3,"latest_revision":4,
                "purpose":"hidden","members":[{"project":"hidden","deliverable":"hidden"}]
            }),
        );
        assert_eq!(lines.len(), 2);
        let line = lines[1].to_string();
        assert!(line.contains("v3") && !line.contains("hidden"));
    }

    #[test]
    fn member_phase_preserves_unknown_effects_and_intake_reasons() {
        for phase in [
            "queued",
            "claimed",
            "running",
            "meeting",
            "waiting",
            "decision",
            "blocked",
            "reconcile",
            "rework",
            "failed",
            "accepted",
            "cancelled",
            "unverified",
        ] {
            let member = serde_json::json!({"state":phase});
            let status = serde_json::json!({"phase":phase});
            assert_eq!(progress(&member), matter_progress::execution(&status));
        }
        let paused = serde_json::json!({"state":"blocked","reason":"paused"});
        assert_eq!(progress(&paused), label(&paused));
        let unknown = serde_json::json!({"state":"submitted","needs_reconciliation":true});
        assert_eq!(
            progress(&unknown),
            tr("Check original outcome", "核查原执行")
        );
        let failed = serde_json::json!({"state":"failed","needs_reconciliation":true});
        assert_eq!(
            progress(&failed),
            matter_progress::execution(
                &serde_json::json!({"phase":"failed","needs_reconciliation":true})
            )
        );
    }

    #[test]
    fn joint_proposal_identifies_items_even_when_project_names_repeat() {
        let hidden = "unavailable-agent";
        let mut lines = Vec::new();
        append(&mut lines, &Value::Null);
        assert!(lines.is_empty());
        append(
            &mut lines,
            &serde_json::json!({
                "state":"proposed","arrangement_revision":2,"purpose":"P",
                "members":[
                    {"project":"same","assignment_ref":"a","required":true,"state":"failed",
                     "owner":{"agent":"123"},"owner_status":"verified","deliverable":"file A"},
                    {"project":"same","assignment_ref":"b","required":false,"state":"submitted",
                     "owner":{"agent":hidden},"owner_status":"stale","deliverable":"file B"}
                ],
                "joint_checks":[{"inputs":["b","a"],"verifier_ref":"b"}]
            }),
        );
        let output = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("1. same") && output.contains("2. same"));
        assert!(output.contains("file A") && output.contains("file B"));
        assert!(output.contains(tr("Failed · check the order", "执行失败，请查看工单")));
        assert!(output.contains(tr("Submitted", "已提交")) && !output.contains("F6"));
        assert!(output.contains("#123") && !output.contains(hidden));
        assert!(output.contains("2 + 1  →") && output.ends_with(" 2"));
    }
}
