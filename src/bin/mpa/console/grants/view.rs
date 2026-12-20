use super::*;
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Style, Stylize},
    widgets::{Block, List, ListState, Paragraph, Wrap},
    Frame,
};

fn children(rule: &str) -> &'static str {
    match rule {
        "scope" => tr("Current + future within scope", "现有和后续同范围子单"),
        "current" => tr("Only current revisions", "仅现有子单的当前修订"),
        _ => tr("Root only", "仅根单"),
    }
}
fn yes(v: bool) -> &'static str {
    if v {
        tr("Yes", "是")
    } else {
        tr("No", "否")
    }
}
fn status(v: &Value) -> &'static str {
    match text(&v["state"]) {
        "active" => tr("Active", "生效中"),
        "expired" => tr("Expired", "已到期"),
        "exhausted" => tr("Budget spent", "额度耗尽"),
        "submitted" => tr("Awaiting acceptance", "待验收"),
        "failed" => tr("Failed", "失败"),
        "revised" | "baseline_changed" => tr("Requirements or input changed", "需求或输入已变"),
        "reassigned" => tr("Leader changed", "负责人已变"),
        "revoked" => tr("Revoked", "已停止"),
        "paused_queue" => tr("Project auto-run paused", "项目自动执行已关闭"),
        "transferred" => tr("Transferred", "已换机"),
        _ => tr("Closed", "已关闭"),
    }
}
fn summary(v: &Value) -> String {
    format!(
        "{} · {} @{}\n{} {} / {} · {} {}\n{} · {} {}\n{} {}\n{} {}",
        text(&v["goal"]),
        tr("Leader", "负责人"),
        text(&v["leader"]),
        tr("Remaining", "剩余调用"),
        v["remaining"],
        v["max_calls"],
        tr("Until", "截止"),
        conversation::time_label(v["deadline_ms"].as_i64().unwrap_or_default()),
        children(text(&v["children"])),
        tr("Meetings", "含会议"),
        yes(v["meetings"] == true),
        tr("Write scope", "写入范围"),
        v["write_paths"],
        tr("Finishing", "在途收尾"),
        items(&v["in_flight"]).len()
    )
}
impl Panel {
    fn label(&self) -> &'static str {
        match self.page {
            Page::Goals => tr("Run one goal", "单目标执行"),
            Page::History => tr("Grant history", "授权记录"),
            Page::Stop => tr("Review stop", "核对停止"),
            Page::Review => match text(&self.view["step"]) {
                "pause" => tr("Pause project auto-run", "关闭项目自动执行"),
                "closing" => tr("Finishing runs", "待收尾"),
                "stop" => tr("Active grant", "已有授权"),
                _ => tr("Review goal grant", "核对目标授权"),
            },
            Page::Receipt => tr("Grant receipt", "授权回执"),
        }
    }
    fn detail(&self) -> String {
        let v = &self.view;
        let mut lines = vec![];
        match self.page {
            Page::Goals => {
                lines.push(format!(
                    "n {} {} · t {} {} · m {} {}\nc {}",
                    self.calls,
                    tr("calls", "次"),
                    self.minutes,
                    tr("min", "分钟"),
                    tr("Meetings", "含会议"),
                    yes(self.meetings),
                    children(RULES[self.children])
                ));
                if let Some(o) = self.selected() {
                    lines.push(format!(
                        "{}\n{} · @{} · {}",
                        text(&o["outcome"]),
                        text(&o["id"]),
                        text(&o["owner"]),
                        text(&o["state"])
                    ));
                    if !items(&o["blockers"]).is_empty() {
                        lines.push(o["blockers"].to_string());
                    }
                }
                if self.list["automatic"] == true {
                    lines.push(
                        tr(
                            "Auto-run is ON. Review pausing the project first.",
                            "自动执行已开启，请先核对关闭项目调度。",
                        )
                        .into(),
                    )
                }
            }
            Page::History => {
                if let Some(g) = self.selected() {
                    lines.push(summary(g));
                    lines.push(format!(
                        "{} · @{}\n{} {}",
                        text(&g["grant_id"]),
                        text(&g["grantor"]),
                        tr("Request", "请求"),
                        text(&g["request_id"])
                    ));
                    for c in items(&g["claims"]) {
                        lines.push(format!(
                            "{} · {}\n{}",
                            text(&c["kind"]),
                            text(&c["target"]),
                            text(&c["id"])
                        ));
                    }
                }
            }
            Page::Review => {
                match text(&v["step"]){
                    "pause"=>lines.push(tr("Turn off project scheduling first. Active runs can finish. This does not start the selected goal.",
                        "先关闭项目自动执行，已领取工作可收尾。本次确认不会启动所选目标。").into()),
                    "closing"=>lines.push(tr("Wait for running work, then use F5 and review again.","请等当前工作收尾，再按 F5 重新核对。").into()),
                    "stop"=>lines.push(tr("Use h then x to stop the current grant first.","请用 h 查看当前授权并按 x 停止。").into()),
                    _=>{
                        lines.push(format!("{} · @{}\n{}",text(&v["goal"]),text(&v["leader"]),text(&v["scope"]["outcome"])));
                        if v["publish"]==true{lines.push(tr("Publish draft and authorize together","同时发布草稿并授权").into())}
                        lines.push(format!("{} {} · {} {}\n{} · {} {}\n{} {}",
                            tr("Max calls","调用上限"),v["max_calls"],tr("Until","截止"),
                            conversation::time_label(v["deadline_ms"].as_i64().unwrap_or_default()),
                            children(text(&v["children"])),tr("Meetings","含会议"),yes(v["meetings"]==true),
                            tr("Write scope","写入范围"),if v["mode"]=="snapshot"{v["scope"]["write_paths"].to_string()}else{tr("Managed Git workspace","托管 Git 工作区").into()}));
                        lines.push(tr("Calls may incur charges. Auto-run stays OFF. No promotion, export or push.",
                            "调用可能计费。项目调度保持关闭。不含晋升、对外交付或推送。").into());
                        lines.push(format!("{} {}\n{} {}\n{} {}",
                            tr("Acceptance","验收"),text(&v["scope"]["acceptance"]),tr("Requirements","需求修订"),text(&v["revision"]),tr("Approved children","已列子单"),v["approved"]));
                        if v["baseline"].is_number(){lines.push(format!("{} v{}",tr("Baseline","正式版本"),v["baseline"]))}
                        if !items(&v["blockers"]).is_empty(){lines.push(format!("{} {}",tr("Waits","等待"),v["blockers"]));}
                    }
                }
                lines.push(format!(
                    "{} {} · {} {}",
                    tr("Other goals", "其他目标"),
                    items(&v["other_goals"]).len(),
                    tr("In flight", "在途"),
                    items(&v["in_flight"]).len()
                ));
                for other in items(&v["other_goals"]) {
                    lines.push(format!(
                        "{} · {} · {}",
                        text(&other["id"]),
                        text(&other["outcome"]),
                        text(&other["state"])
                    ))
                }
                lines.push(format!("{} v{}", self.instance, v["version"]));
            }
            Page::Stop => {
                lines.push(
                    tr(
                        "Stop new claims. In-flight runs can finish and may incur charges.",
                        "停止新领取。已有工作继续收尾，仍可能计费。",
                    )
                    .into(),
                );
                lines.push(summary(v));
                lines.push(text(&v["grant_id"]).into());
            }
            Page::Receipt => {
                lines.push(status(v).into());
                if v["state"] == "paused_queue" {
                    lines.push(
                        tr(
                            "Enter to review a separate goal grant.",
                            "按回车重新选择，单独核对目标授权。",
                        )
                        .into(),
                    );
                } else {
                    lines.push(summary(v));
                    if v["state"] == "active" {
                        lines.push(
                            tr(
                                "Authorization saved. Check progress for actual execution.",
                                "已保存授权，实际领取请查进度。",
                            )
                            .into(),
                        );
                    }
                    lines.push(text(&v["grant_id"]).into());
                }
                lines.push(format!("#{}", text(&v["receipt_id"])));
            }
        }
        lines.join("\n")
    }
    fn keys(&self) -> &'static str {
        match self.page{
            Page::Goals=>tr("↑↓ Enter Review · h History\nn Calls · t Time · m Meetings\nc Children · F5 Reload · Esc","↑↓ 回车核对 · h 授权记录\nn 调用 · t 时限 · m 会议\nc 子单 · F5 刷新 · Esc 退出"),
            Page::History=>tr("x Stop · Enter Goals · F5\n↑↓ Select · PgDn Details","x 停止 · 回车目标 · F5 刷新\n↑↓ 选择 · PgDn 详情"),
            Page::Review if !self.view["review_id"].is_string()=>tr("F5 Reload · Esc Back","F5 刷新 · Esc 返回"),
            Page::Review|Page::Stop=>tr("Y Confirm · ↑↓ Details · Esc","Y 确认 · ↑↓ 详情 · Esc 返回"),
            Page::Receipt=>tr("Enter Reload · ↑↓ · Esc Back","回车刷新 · ↑↓ · Esc 返回"),
        }
    }
    pub(in crate::console) fn draw(&self, f: &mut Frame) {
        let [header, body, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .areas(f.area());
        f.render_widget(
            Paragraph::new(format!(" {} · {}", self.label(), self.project))
                .fg(Color::Cyan)
                .bold(),
            header,
        );
        let detail = if matches!(self.page, Page::History | Page::Goals) {
            let [list, detail] = Layout::vertical([
                Constraint::Length((body.height / 2).clamp(3, 10)),
                Constraint::Min(1),
            ])
            .areas(body);
            let mut entries = self
                .choices()
                .iter()
                .map(|v| {
                    if self.page == Page::History {
                        format!("{} · {}", status(v), text(&v["goal"]))
                    } else {
                        format!("{} · {}", text(&v["outcome"]), text(&v["state"]))
                    }
                })
                .collect::<Vec<_>>();
            if entries.is_empty() {
                entries.push(tr("No entries", "暂无记录").into())
            }
            let mut state =
                ListState::default().with_selected(self.selected().map(|_| self.selected));
            f.render_stateful_widget(
                List::new(entries)
                    .block(Block::bordered())
                    .highlight_symbol("› ")
                    .highlight_style(Style::new().black().on_cyan()),
                list,
                &mut state,
            );
            detail
        } else {
            body
        };
        let paragraph = Paragraph::new(self.detail()).wrap(Wrap { trim: false });
        let end = paragraph
            .line_count(detail.width)
            .saturating_sub(detail.height as usize) as u16;
        f.render_widget(paragraph.scroll((self.scroll.min(end), 0)), detail);
        let footer = if let Some((calls, e)) = &self.editor {
            format!(
                "{} · {}\n{}▏",
                if *calls {
                    tr("Max calls", "调用上限")
                } else {
                    tr("Minutes", "有效分钟")
                },
                self.message,
                e.text
            )
        } else if self.message.is_empty() {
            self.keys().into()
        } else {
            self.message.clone()
        };
        f.render_widget(
            Paragraph::new(footer)
                .fg(Color::Yellow)
                .wrap(Wrap { trim: false }),
            keys,
        )
    }
}
