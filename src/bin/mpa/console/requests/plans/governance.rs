//! Only the plan's bound fields are rendered. A review can never construct a
//! different work request from the translated operation title.
use super::*;

fn action(v: &Value) -> &str {
    match text(v) {
        "relation_grant" => tr("Grant project access", "授权项目关系"),
        "relation_revoke" => tr("Revoke project access", "收回项目关系"),
        "relation_publish" => tr("Publish selected fields", "对关联工程发布选定字段"),
        "issue_report" => tr("Report cross-project issue", "报告跨项目问题"),
        "issue_authorize" => tr("Authorize a new repair goal", "授权创建修复目标"),
        "issue_triage" => tr("Triage issue", "受理问题"),
        "issue_bind" => tr("Bind repair goal", "绑定修复目标"),
        "issue_deliver" => tr("Deliver repair evidence", "提交修复版本与证据"),
        "issue_verify" => tr("Bind independent verification", "绑定独立验证工单"),
        "issue_resolve" => tr("Resolve and unlock", "解决问题并解除关联阻塞"),
        "issue_reopen" => tr("Reopen issue", "重开问题"),
        "issue_dispute" => tr("Dispute issue", "提出争议"),
        "issue_cancel" => tr("Cancel issue, keep locks", "取消问题，保留关联阻塞"),
        "issue_risk" => tr("Accept risk and unlock", "接受风险并解除关联阻塞"),
        "kb_seed" => tr("Publish project knowledge", "发布项目知识"),
        "kb_reindex" => tr("Rebuild project index", "重建项目知识索引"),
        "kb_approve" => tr("Approve project knowledge", "通过项目知识审核"),
        "kb_return" => tr("Return to author", "退回作者"),
        "kb_flag" => tr("Flag for review", "标记待复核"),
        "kb_archive" => tr("Archive project knowledge", "归档项目知识"),
        _ => text(v),
    }
}

fn fields(lines: &mut Vec<String>, value: &Value) {
    for (key, field) in value.as_object().into_iter().flatten() {
        if field.is_null() || matches!(key.as_str(), "action" | "from" | "to") {
            continue;
        }
        let val = field
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| view::visible(&field.to_string()));
        lines.push(format!("  {key}  {val}"));
    }
}

fn explain_permissions(scope: &Value, lines: &mut Vec<String>) {
    for permission in scope["permissions"].as_array().into_iter().flatten() {
        let Some(key) = permission.as_str() else {
            continue;
        };
        let description = match key {
            "contract" => tr("Share selected contract fields", "共享契约的选定字段"),
            "issue" => tr(
                "Share selected issue knowledge fields",
                "共享问题类知识的选定字段",
            ),
            "development" => tr(
                "Share development knowledge and test fields",
                "共享开发类知识及测试字段",
            ),
            "report" => tr(
                "Caller can report issues to the provider",
                "调用方向提供方上报问题",
            ),
            "receipt" => tr("Caller can receive issue feedback", "调用方接收问题回执"),
            _ => continue,
        };
        lines.push(format!("    {key} · {description}"));
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    lines.push(format!(
        "{} · {}",
        action(&e["action"]),
        tr("Local user 0 only", "仅限本机 0 号确认")
    ));
    for (k, kind) in [
        ("target", tr("Acting project", "办理工程")),
        ("counterpart", tr("Other project", "关联工程")),
    ] {
        let t = &e[k];
        if t.is_object() {
            lines.push(format!(
                "{kind}  {} · v{} · {} · {}",
                label(&t["project"]),
                t["version"],
                label(&t["status"]),
                label(&t["instance"])
            ));
        }
    }
    if e["relation"].is_object() {
        lines.push(tr("Current access", "当前授权范围").into());
        fields(lines, &e["relation"]);
        explain_permissions(&e["relation"], lines);
    }
    if e["execution_impact"]["may_start_work"] == true {
        lines.push(
            tr(
                "Current scheduling may start work.",
                "已有调度可能启动工作。",
            )
            .into(),
        );
    } else {
        lines.push(tr("No new execution grant", "不新增运行授权").into());
    }
    lines.push(format!(
        "{}  {} → {}",
        tr("State", "状态"),
        label(&e["before"]["state"]),
        label(&e["expected"]["state"])
    ));
    fields(lines, &e["input"]);
    if e["action"] == "relation_grant" {
        explain_permissions(&e["input"], lines);
    }
    if let Some(changes) = e["publication_changes"].as_array() {
        lines.push(
            tr(
                "Other revisions affected by publication",
                "发布将影响以下知识版本",
            )
            .into(),
        );
        for change in changes {
            lines.push(format!(
                "  {} v{} · {} → {} · {} {}",
                label(&change["id"]),
                change["revision"],
                label(&change["from"]),
                label(&change["to"]),
                tr("Exports that become unavailable", "将失效的跨项目导出数"),
                change["exports_unavailable"]
            ));
        }
    }
    if e["review"].as_object().is_some_and(|v| !v.is_empty()) {
        lines.push(
            tr(
                "Project evidence · untrusted content",
                "工程证据 · 内容仅供核对",
            )
            .into(),
        );
        fields(lines, &e["review"]);
    }
}

pub(super) fn receipt(r: &Value) -> String {
    format!(
        "{}  {} · {} · {} · v{}",
        action(&r["action"]),
        label(&r["project"]),
        label(&r["object_id"]),
        label(&r["status"]),
        r["version"]
    )
}

#[test]
fn relation_review_distinguishes_issue_knowledge_from_reporting() {
    let mut lines = Vec::new();
    let effect = serde_json::json!({"action":"relation_grant","input":{"permissions":["contract","issue","receipt"]}});
    review(&effect, &mut lines);
    assert!(lines
        .iter()
        .any(|s| s.contains(r#"["contract","issue","receipt"]"#)));
    assert!(lines.iter().any(|s| s.trim_start().starts_with("issue · ")
        && s.contains(tr("issue knowledge", "问题类知识"))));
    assert!(!lines
        .iter()
        .any(|s| s.trim_start().starts_with("report · ")));

    lines.clear();
    review(
        &serde_json::json!({"action":"issue_report","relation":{"permissions":["report","receipt"]}}),
        &mut lines,
    );
    assert!(lines
        .iter()
        .any(|s| s.trim_start().starts_with("report · ")
            && s.contains(tr("report issues", "上报问题"))));
    assert!(!lines.iter().any(|s| s.trim_start().starts_with("issue · ")));
}
