//! A proposal is visible only on its anchor. Never turn its contents into
//! an approval, a dispatch or a navigation target.
use super::*;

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
        "queued" | "claimed" | "running" | "waiting" | "decision" | "blocked" | "reconcile"
        | "rework" | "failed" | "accepted" | "cancelled" | "unverified" => {
            matter_progress::execution(&serde_json::json!({"phase":phase}))
        }
        _ => label(member),
    }
}

fn position(members: &[Value], id: &Value) -> String {
    members
        .iter()
        .position(|m| id.is_string() && m["assignment_ref"] == *id)
        .map_or_else(|| "—".into(), |i| (i + 1).to_string())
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
    for (i, member) in members.iter().enumerate() {
        let requirement = if member["required"] == true {
            tr("Required", "必要")
        } else {
            tr("Optional", "可选")
        };
        let progress = progress(member);
        lines.push(
            Line::from(format!(
                "{}. {}  ·  {requirement}  ·  {} {}  ·  {progress}",
                i + 1,
                safe(&member["project"]),
                tr("Lead", "负责人"),
                owner(member)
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
    }
    for check in items(&proposal["joint_checks"]) {
        let group = items(&check["inputs"])
            .iter()
            .map(|id| position(members, id))
            .collect::<Vec<_>>()
            .join(" + ");
        lines.push(
            Line::from(format!(
                "{}  {group}  →  {} {}",
                tr("Check together", "共同核验"),
                tr("Verifier item", "核验分项"),
                position(members, &check["verifier_ref"])
            ))
            .fg(ACCENT),
        );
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
