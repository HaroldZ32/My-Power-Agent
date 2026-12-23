use super::*;
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Stylize},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};

fn field(k: &str) -> &'static str {
    match k {
        "project" => tr(
            "Project name (A-Z, 0-9, - or _)",
            "项目名（英文、数字、- 或 _）",
        ),
        "location" => tr("Absolute folder path", "文件夹绝对路径"),
        "write_paths" => tr(
            "Relative paths, comma separated · blank = read only · . = all",
            "相对路径以逗号分隔 · 空白只读 · . 全部",
        ),
        "goal" => tr("Goal", "目标"),
        "acceptance" => tr("Acceptance", "验收方法"),
        "paths" => tr("Included", "纳入"),
        "excluded" => tr("Excluded", "排除"),
        "working_excluded" => tr("Excluded locally", "本机排除"),
        "working_changes" => tr("Uncommitted · not included", "未提交 · 不纳入"),
        "working_issues" => tr("Working tree warnings", "工作区问题"),
        "issues" => tr("Resolve first", "先处理"),
        _ => "",
    }
}

pub(super) fn changes(old: &Value, new: &Value) -> String {
    let mut lines = vec![];
    for (key, label) in [
        ("project", tr("Project", "项目")),
        ("location", tr("Path", "路径")),
        ("write_paths", tr("Scope", "范围")),
        ("goal", field("goal")),
        ("acceptance", field("acceptance")),
        ("policy_version", tr("Policy", "策略")),
    ] {
        if old[key] != new[key] {
            lines.push(format!("{label}  {} → {}", old[key], new[key]));
        }
    }
    let before = &old["source"];
    let after = &new["source"];
    if before != after {
        for k in [
            "commit",
            "digest",
            "working_digest",
            "kind",
            "excluded",
            "paths",
            "working_changes",
        ] {
            if before[k] != after[k] {
                lines.push(format!("{k}  {} → {}", before[k], after[k]));
            }
        }
        if lines.is_empty() {
            lines.push(tr("Source identity changed", "来源标识已变").into());
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!(
            "{}\n{}\n\n",
            tr("Recheck changes", "重新核对变更"),
            lines.join("\n")
        )
    }
}

pub(in crate::console) fn describe(d: &Value) -> String {
    let s = &d["source"];
    let mut lines = vec![if d["draft_id"].is_string() {
        format!(
            "{}  ·  v{}  ·  {}",
            text(&d["project"]),
            d["revision"],
            text(&d["draft_id"])
        )
    } else {
        text(&d["project"]).to_owned()
    }];
    if d["status"] == "cancelled" {
        lines.push(
            tr(
                "Cancelled. Completed steps remain.",
                "已取消，保留已完成步骤。",
            )
            .into(),
        );
    }
    if d["created_directory"] == true {
        lines.push(tr("Created a directory", "已创建目录").into());
    }
    if d["instance"].is_string() {
        lines.push(format!(
            "{}  {}",
            tr("Imported", "已接入"),
            text(&d["instance"])
        ));
        lines.push(format!(
            "{}  {}",
            tr("Snapshot", "快照"),
            text(&d["steps"][0]["snapshot_id"])
        ));
        if d["next"] == "goal" {
            lines.push(tr("Ready to review the goal", "人员齐备，待核对目标").into());
        }
        if d["order"].is_string() {
            lines.push(format!("{}  {}", tr("Order", "工单"), text(&d["order"])));
        }
        for s in items(&d["steps"]).iter().skip(1) {
            lines.push(format!(
                "✓ {} {} {} {}",
                text(&s["action"]),
                text(&s["name"]),
                text(&s["agent"]),
                text(&s["request_id"])
            ));
        }
        if d["next"] == "team" {
            lines.push(
                tr(
                    "Next · choose a team. No order created.",
                    "下一步选人，尚未建单。",
                )
                .into(),
            );
        }
    } else if !s.is_null() {
        lines.push(
            match text(&s["kind"]) {
                "new" => tr(
                    "Create one empty folder and initial snapshot",
                    "将新建空目录并初始化快照",
                ),
                "empty" => tr("Initialize an empty snapshot", "将初始化空快照"),
                "git" => tr("Import only the reviewed commit", "仅导入下列提交"),
                _ => tr("Snapshot the files listed below", "按清单建立快照"),
            }
            .into(),
        );
        lines.push(
            tr(
                "No Git init, commit or checkout.",
                "不会初始化 Git、提交或检出。",
            )
            .into(),
        );
    }
    for k in ["location", "goal", "acceptance"] {
        if let Some(s) = d[k].as_str() {
            lines.push(format!("{}  {s}", field(k)));
        }
    }
    let writes = items(&d["write_paths"]);
    lines.push(if writes.is_empty() {
        tr("Read only", "只读").into()
    } else {
        format!(
            "{}  {}",
            tr("Writable in snapshot", "快照内可写"),
            writes.iter().map(text).collect::<Vec<_>>().join(", ")
        )
    });
    if let Some(h) = s["commit"].as_str() {
        lines.push(format!("Git  {h}"));
    }
    if let Some(h) = s["digest"].as_str() {
        lines.push(format!("{}  {h}", tr("Digest", "摘要")));
    }
    for k in [
        "issues",
        "working_issues",
        "working_changes",
        "excluded",
        "working_excluded",
        "paths",
    ] {
        let entries = items(&s[k]);
        if !entries.is_empty() {
            lines.push(format!("{}  ({})", field(k), entries.len()));
            lines.extend(entries.iter().map(|x| format!("  {}", text(x))));
        }
    }
    lines.join("\n")
}

impl Panel {
    pub(in crate::console) fn draw(&self, f: &mut Frame, notice: &str) {
        let [title, body, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(2),
            Constraint::Length(3),
        ])
        .areas(f.area());
        let d = &self.view;
        let name = if d["drafts"].is_array() {
            tr("Local drafts", "本机接入草稿")
        } else {
            tr("Local intake", "本机接入")
        };
        let state = match text(&d["status"]) {
            "stale" => tr("Instance deleted", "原实例已删除"),
            "imported" => tr("Imported", "已接入"),
            "ordered" => tr("Order saved", "已建单"),
            "importing" => tr("Interrupted", "待续办"),
            "review" => tr("Review", "待核对"),
            "cancelled" => tr("Cancelled", "已取消"),
            "blocked" => tr("Blocked", "待修复"),
            "clarify" => tr("Missing details", "待补充"),
            _ => "",
        };
        f.render_widget(
            Paragraph::new(format!(" {name}  ·  {state}"))
                .bold()
                .fg(Color::Cyan),
            title,
        );
        let (content, hint) = if let Some((k, e)) = &self.editor {
            let mut line = e.text.clone();
            line.insert(e.cursor, '│');
            (
                format!("{}\n{line}\n\n{}", field(k), describe(d)),
                tr("Enter Review · Esc Back", "Enter 核对 · Esc 返回"),
            )
        } else if d["drafts"].is_array() {
            let mut rows = vec![];
            for (i, row) in items(&d["drafts"])
                .iter()
                .enumerate()
                .skip(self.index.saturating_sub(1))
            {
                rows.push(format!(
                    "{} {}  ·  {}  ·  v{}  {}",
                    if i == self.index { "›" } else { " " },
                    text(&row["project"]),
                    text(&row["next"]),
                    row["revision"],
                    text(&row["draft_id"])
                ));
            }
            if rows.is_empty() {
                rows.push(tr("No drafts · /new to begin", "暂无草稿 · /new 接入").into());
            }
            (
                rows.join("\n"),
                tr(
                    "↑↓ Select · Enter Open · Esc Back",
                    "↑↓ 选择 · Enter 打开 · Esc 返回",
                ),
            )
        } else if self.cancel {
            (
                format!(
                    "{}\n\n{}",
                    tr(
                        "Cancel remaining steps? Created resources stay.",
                        "放弃剩余步骤？已创建的资源会保留。"
                    ),
                    describe(d)
                ),
                tr("Y Cancel steps · Esc Back", "Y 放弃后续步骤 · Esc 返回"),
            )
        } else {
            let hint=match text(&d["status"]) {
                "stale"|"cancelled"=>tr("Esc Back","Esc 返回"),
                "importing"=>tr("Y Resume · F5 Check · Esc Later","Y 续办 · F5 核对 · Esc 稍后"),
                "ordered"=>tr("Enter Open · Esc Back","Enter 打开 · Esc 返回"),
                "imported" if self.staffing_enabled=>tr("t Team · Enter Open · x Cancel next steps · Esc Later","t 组队 · Enter 打开 · x 取消后续步骤 · Esc 稍后"),
                "imported"=>tr("Enter Open · x Cancel next steps · Esc Later","Enter 打开 · x 取消后续步骤 · Esc 稍后"),
                "review"=>tr("Y Import · w Scope · g Goal · a Check · n Name · p Path · r Review · x Cancel · Esc Later","Y 接入 · w 范围 · g 目标 · a 验收 · n 名称 · p 路径 · r 重审 · x 取消 · Esc 稍后"),
                _=>tr("n Name · p Path · r Review · x Cancel · Esc Later","n 名称 · p 路径 · r 重审 · x 取消 · Esc 稍后"),
            };
            (format!("{}{}", self.changes, describe(d)), hint)
        };
        let widget = Paragraph::new(content)
            .wrap(Wrap { trim: false })
            .block(Block::bordered());
        let max = widget
            .line_count(body.width)
            .saturating_sub(body.height as usize);
        let offset = if self.editor.is_some() || self.cancel {
            0
        } else {
            self.scroll.min(max.min(u16::MAX as usize) as u16)
        };
        f.render_widget(widget.scroll((offset, 0)), body);
        let msg = if !notice.is_empty() {
            notice.to_owned()
        } else if self.message.is_empty() {
            tr(
                "↑↓ Read · F5 Reload · /drafts to resume",
                "↑↓ 阅读 · F5 重载 · /drafts 续办",
            )
            .into()
        } else if self.message.contains("409") {
            self.message.clone()
        } else {
            format!("F6 {} · {}", tr("Retry", "重试"), self.message)
        };
        f.render_widget(
            Paragraph::new(msg).wrap(Wrap { trim: false }).yellow(),
            status,
        );
        f.render_widget(Paragraph::new(hint).wrap(Wrap { trim: false }).cyan(), keys);
    }
}
