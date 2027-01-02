//! Each response carries its own comparison. Never retain an older page
//! as a fallback if the previous revision is no longer visible.
use super::*;

fn previous<'a>(changes: &'a Value, member: &Value) -> Option<&'a Value> {
    if changes["state"] != "compared" {
        return None;
    }
    items(&changes["edited"])
        .iter()
        .find(|item| item["assignment_ref"] == member["assignment_ref"])
        .map(|item| &item["before"])
}

pub(super) fn tag(changes: &Value, member: &Value) -> &'static str {
    if changes["state"] == "compared"
        && items(&changes["added"]).contains(&member["assignment_ref"])
    {
        tr("  ·  Added", "  ·  新增")
    } else if previous(changes, member).is_some() {
        tr("  ·  Changed", "  ·  已调整")
    } else {
        ""
    }
}

pub(super) fn member(lines: &mut Vec<Line<'static>>, changes: &Value, member: &Value) {
    let Some(old) = previous(changes, member) else {
        return;
    };
    if old["required"].is_boolean() {
        lines.push(
            Line::from(format!(
                "    {}  {}",
                tr("Previously", "原要求"),
                requirement(old)
            ))
            .fg(GOLD),
        );
    }
    if old["deliverable"].is_string() {
        lines.push(
            Line::from(format!(
                "    {}  {}",
                tr("Previous deliverable", "原预期成果"),
                safe(&old["deliverable"])
            ))
            .fg(GOLD),
        );
    }
}

pub(super) fn append(lines: &mut Vec<Line<'static>>, members: &[Value], changes: &Value) {
    let Some(version) = changes["previous_revision"].as_u64() else {
        return;
    };
    if changes["state"] != "compared" {
        lines.push(
            Line::from(format!(
                "v{version}  ·  {}",
                tr(
                    "Prior proposal cannot be verified. Review changes separately.",
                    "无法核实上一版，请另行核对变化"
                )
            ))
            .fg(GOLD),
        );
        return;
    }
    let before = &changes["before"];
    let same = before.as_object().is_some_and(|fields| fields.is_empty())
        && [
            "added",
            "edited",
            "removed",
            "added_checks",
            "removed_checks",
        ]
        .iter()
        .all(|key| items(&changes[*key]).is_empty());
    let label = if same {
        tr("Same proposal terms as", "提案内容与上版相同")
    } else {
        tr("Compared with", "对照上版")
    };
    lines.push(Line::from(format!("{label} v{version}")).fg(ACCENT));
    if before["purpose"].is_string() {
        lines.push(
            Line::from(format!(
                "{}  {}",
                tr("Previous purpose", "原目的"),
                safe(&before["purpose"])
            ))
            .fg(GOLD),
        );
    }
    if let Some(old) = before.get("deadline_ms") {
        lines.push(
            Line::from(format!(
                "{}  {}",
                tr("Previous deadline", "原截止时间"),
                at(old)
            ))
            .fg(GOLD),
        );
    }
    for item in items(&changes["removed"]) {
        lines.push(
            Line::from(format!(
                "{} #{}  {}  ·  {}  ·  {}  ·  {}{}",
                tr("Prior", "原"),
                item["position"],
                safe(&item["project"]),
                requirement(item),
                tr("Removed from proposal only", "仅移出提案"),
                progress(item),
                versions(item)
            ))
            .fg(GOLD),
        );
        lines.push(
            Line::from(format!(
                "    {}  {}",
                tr("Previous deliverable", "原预期成果"),
                safe(&item["deliverable"])
            ))
            .fg(MUTED),
        );
    }
    for check in items(&changes["removed_checks"]) {
        lines.push(
            Line::from(format!(
                "{}  {}",
                tr("Removed joint check", "移出的共同核验"),
                check_label(members, changes, check)
            ))
            .fg(GOLD),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(proposal: &Value) -> String {
        let mut lines = Vec::new();
        super::super::append(&mut lines, proposal);
        lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn proposal_updates_are_labeled_without_reusing_old_positions_or_results() {
        let mut proposal = serde_json::json!({
            "state":"proposed","arrangement_revision":3,"purpose":"P",
            "members":[
                {"project":"same","assignment_ref":"a","required":true,"revision":2,"state":"accepted",
                   "deliverable":"file A","order_version":8},
                {"project":"same","assignment_ref":"b","required":true,"state":"submitted","deliverable":"file B"}
            ],
            "joint_checks":[{"inputs":["a","b"],"verifier_ref":"b"}],
            "changes":{"state":"compared","previous_revision":2,
                "before":{"purpose":"previous-purpose","deadline_ms":null},
                "added":["b"],"edited":[{"assignment_ref":"a","before":{"deliverable":"previous-file","required":false}}],
                "removed":[{"position":2,"assignment_ref":"c","project":"previous-project","required":true,
                   "state":"blocked","reason":"paused","needs_reconciliation":true}],
                "added_checks":[{"inputs":["a","b"],"verifier_ref":"b"}],
                "removed_checks":[{"inputs":["a","c"],"verifier_ref":"c"}]
            }
        });
        let shown = display(&proposal);
        for expected in [
            "previous-file",
            "previous-purpose",
            "previous-project",
            tr("Original order v8", "原根单 v8"),
            tr("  ·  Added", "  ·  新增"),
            tr("  ·  Changed", "  ·  已调整"),
            tr("Check original outcome", "核查原执行"),
            tr("Added joint check", "新增共同核验"),
            tr(
                "1 + Prior #2  →  Verifier item Prior #2",
                "1 + 原 #2  →  核验分项 原 #2",
            ),
        ] {
            assert!(shown.contains(expected), "{shown}");
        }
        proposal["changes"]["state"] = serde_json::json!("restricted");
        let restricted = display(&proposal);
        assert!(restricted.contains("file A") && restricted.contains("file B"));
        assert!(!restricted.contains("previous-"));
        assert!(!restricted.contains(tr("Added joint check", "新增共同核验")));
        assert!(!restricted.contains(tr("  ·  Changed", "  ·  已调整")));
    }
}
