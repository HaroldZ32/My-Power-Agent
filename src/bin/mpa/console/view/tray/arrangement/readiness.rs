//! Only render the matching group's allowlisted diagnostics. Never infer
//! a check result or an action from a proposal.
use super::*;

fn input_status(input: &Value) -> &'static str {
    match text(&input["status"]) {
        "development_required" => tr(
            "Need directed development access for the digest",
            "缺少定向开发权限，仅需摘要",
        ),
        "recipient_required" => tr("Need a verified recipient", "待核对接收步骤"),
        "candidate_grant_required" => tr(
            "Need a scoped candidate digest grant",
            "缺少本次候选摘要的只读授权",
        ),
        "adoption_required" => tr(
            "Bind the authorized digest to this step",
            "已有授权，待将摘要绑定到本步骤",
        ),
        "candidate_unverified" => tr("Check candidate and authorship", "待核对候选版本及作者"),
        "local_scope_unverified" => tr(
            "Separate order access unverified",
            "同项目的其他根单，读取范围待核对",
        ),
        "local_check_required" => tr("Need the local candidate check", "待核对本项目候选检查"),
        "scope_unverified" => tr("Confirm which evidence applies", "待核对适用的授权范围"),
        "release_unverified" => tr("Release evidence unverified", "正式交付依据待核对"),
        "bound" => tr("Digest bound to recipient", "摘要已绑定接收步骤"),
        "local_check" => tr("Local check identified", "已定位本项目检查步骤"),
        _ => tr("Input unverified", "输入待核对"),
    }
}

pub(super) fn append(lines: &mut Vec<Line<'static>>, proposal: &Value, check: &Value) {
    let Some(group) = items(&proposal["joint_readiness"]).iter().find(|g| {
        g["verifier_ref"] == check["verifier_ref"]
            && items(&g["inputs"])
                .iter()
                .map(|i| &i["assignment_ref"])
                .eq(items(&check["inputs"]).iter())
    }) else {
        return;
    };
    let headline = match text(&group["state"]) {
        "environment_mismatch" => tr(
            "Different environments, recheck scope",
            "环境不一致，请核对授权范围",
        ),
        "preflight_only" => tr(
            "Prerequisites found, no joint result yet",
            "先决条件已核对，仍待联合验证",
        ),
        _ => tr("Pending prerequisites", "核验条件待补齐"),
    };
    lines.push(Line::from(format!("    {headline}")).fg(GOLD));
    let recipient = match text(&group["recipient"]) {
        "no_independent_member" => tr("No eligible non-author", "缺少合格非作者"),
        "ambiguous_step" => tr("Clarify the receiving step", "多个只读步骤，待指定"),
        "read_only_step_required" => tr("Need an independent read-only step", "缺少独立只读步骤"),
        "eligible_step" => tr("Read-only step located", "已定位只读步骤"),
        "verifier_unverified" => tr("Verifier item unverified", "核验分项待核对"),
        _ => tr("Independence unverified", "独立性待核对"),
    };
    let count = group["eligible_members"]
        .as_u64()
        .map(|n| format!("  ·  {} {n}", tr("Eligible non-authors", "合格非作者")))
        .unwrap_or_default();
    lines.push(Line::from(format!("    {recipient}{count}")).fg(MUTED));
    if group["reviewer"] == "unavailable" {
        lines.push(
            Line::from(tr(
                "    Lead review unavailable",
                "    负责人暂不具备复核条件",
            ))
            .fg(GOLD),
        );
    }
    for input in items(&group["inputs"]) {
        if let Some(i) = items(&proposal["members"])
            .iter()
            .position(|m| m["assignment_ref"] == input["assignment_ref"])
        {
            let expiry = if input["expires_ms"].is_i64() {
                format!(
                    "  ·  {} {}",
                    tr("Until", "有效至"),
                    at(&input["expires_ms"])
                )
            } else {
                String::new()
            };
            lines.push(
                Line::from(format!("    #{}  {}{expiry}", i + 1, input_status(input))).fg(MUTED),
            );
        }
    }
}

#[test]
fn joint_readiness_only_renders_bound_public_statuses() {
    let check = serde_json::json!({"inputs":["b","a"],"verifier_ref":"a"});
    let mut view = serde_json::json!({"members":[{"assignment_ref":"a"},{"assignment_ref":"b"}],
        "joint_readiness":[{"verifier_ref":"a","state":"preflight_only","eligible_members":2,
            "recipient":"eligible_step","inputs":[{"assignment_ref":"b","status":"bound","digest":"private"},
                {"assignment_ref":"a","status":"local_check","owner":"private"}]}]});
    let mut lines = Vec::new();
    append(&mut lines, &view, &check);
    assert_eq!(lines.len(), 4);
    assert!(lines[0].to_string().contains(tr(
        "Prerequisites found, no joint result yet",
        "先决条件已核对，仍待联合验证"
    )));
    assert!(lines[2].to_string().contains("#2"));
    assert!(lines
        .iter()
        .all(|line| !line.to_string().contains("private")));
    view["joint_readiness"][0]["verifier_ref"] = serde_json::json!("b");
    lines.clear();
    append(&mut lines, &view, &check);
    assert!(lines.is_empty());
}
