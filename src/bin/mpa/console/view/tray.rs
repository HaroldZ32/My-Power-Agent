use super::*;
use personal::tray::{Tray, LANES};
mod arrangement;

fn safe(value: &Value) -> String {
    visible(text(value)).replace('\n', " ")
}
fn summary(item: &Value) -> String {
    let mut brief = safe(&item["summary"]);
    if item["truncated"] == true {
        brief.push('…');
    }
    brief
}
fn at(value: &Value) -> String {
    value
        .as_i64()
        .map(conversation::time_label)
        .unwrap_or_else(|| "—".into())
}
fn label(item: &Value) -> &'static str {
    if item["execution"].is_object() {
        return matter_progress::execution(&item["execution"]);
    }
    match text(&item["reason"]) {
        "manager_expired" => tr("Manager term ended", "总经理任期已结束"),
        "manager_scope" => tr("Manager scope changed", "不在总经理任职范围内"),
        "manager_changed" => tr("Manager changed", "总经理任命已变化"),
        "manager_offline" => tr("Manager offline", "总经理离线"),
        "manager_service" => tr("Manager service unavailable", "总经理服务不可用"),
        "manager_reply_pending" => tr("Awaiting original decision", "等待原经理决定"),
        "manager_reply_unknown" | "reconcile" => tr("Check the original receipt", "原回执待核查"),
        "creation_stopped" => tr("Creation stopped", "建项已停止"),
        "project_required" => tr("Project needed", "需确认目标项目"),
        "invalid_write_scope" => tr("Confirm which files may change", "需确认文件写入范围"),
        "assignment_outcome_too_long" => tr("Shorten the brief", "需精简交办内容"),
        "missing_leader" | "leader_changed" => tr("Check project lead", "需核对负责人"),
        "decision_expired" => tr("Decision expired", "决定已过期"),
        "project_changed" => tr("Project changed", "项目已变化"),
        "pending_approval" | "review_required" => tr("Review needed", "待你审批"),
        "approval_unavailable" => tr("Approval no longer available", "原审批已失效"),
        "unanswered" => tr("Reply needed", "等你回答"),
        "paused" => tr("Paused", "已暂停"),
        _ if !items(&item["pending"]).is_empty() => tr("Decision needed", "待你决定"),
        _ => match text(&item["state"]) {
            "registered" => tr("Registered", "已登记"),
            "dispatch_queued" => tr("Queued for manager", "等待总经理受理"),
            "complete" => tr("Completed", "已完成"),
            "blocked" => tr("Waiting", "等待处理"),
            "awaiting_manager_decision" => tr("With manager", "总经理处理中"),
            _ => tr("Received", "已受理"),
        },
    }
}

fn event(kind: &str) -> &'static str {
    match kind {
        "create" => tr("Brief received", "收到交办"),
        "revise" => tr("Brief updated", "修订交办"),
        "manager_attention" | "manager_offline" => tr("Manager needs attention", "经理派工需关注"),
        "root_submitted" => tr("Submitted", "已提交"),
        "root_failed" => tr("Failure", "执行失败"),
        "root_question" => tr("Question", "团队提问"),
        "root_scope" => tr("Scope review", "需确认范围"),
        "root_reconcile" => tr("Outcome unknown", "执行结果待核查"),
        _ => tr("Update", "状态更新"),
    }
}

fn list(area: Rect, f: &mut Frame, t: &Tray) {
    let mut state = ListState::default();
    state.select(Some(t.index));
    let data = items(&t.page["items"]);
    if data.is_empty() {
        f.render_widget(
            Paragraph::new(tr("No assignments here", "此分组目前没有交办")).fg(MUTED),
            area,
        );
        return;
    }
    let rows = data.iter().map(|item| {
        let project = safe(&item["project"]);
        let prefix = if project.is_empty() {
            tr("Unbound", "未定项目")
        } else {
            &project
        };
        let mut lines = vec![Line::from(vec![
            label(item).fg(GOLD),
            format!("   {prefix}").fg(ACCENT),
            format!("   ·   {}", at(&item["created_ms"])).fg(MUTED),
        ])];
        let summary = summary(item);
        if area.height >= 7 {
            lines.push(Line::from(format!("  {summary}")).fg(INK))
        } else {
            lines[0].spans.push(format!("  {summary}").into())
        }
        ListItem::new(lines)
    });
    f.render_stateful_widget(
        List::new(rows)
            .highlight_symbol("› ")
            .highlight_style(Style::new().bg(Color::DarkGray).bold()),
        area,
        &mut state,
    );
}

fn timeline(t: &Tray) -> (Vec<Line<'static>>, String) {
    let item = &t.detail;
    let mut lines = vec![Line::from(summary(item)).fg(INK).bold()];
    let owner = match text(&item["handler"]) {
        "human" => tr("You", "你"),
        "manager" => tr("General manager", "总经理"),
        "team" => tr("Project team", "项目团队"),
        "intake" => tr("Intake", "受理中"),
        _ => "—",
    };
    let mut who = format!("{}  {owner}", tr("Handling", "当前处理"));
    if item["assigned_to"].is_string() {
        who.push_str(&format!("  #{}", safe(&item["assigned_to"])))
    }
    lines.push(Line::from(who));
    lines.push(
        Line::from(format!(
            "{} #{}   ·   {} v{}   ·   {}",
            tr("Item", "分项"),
            item["item"],
            tr("Brief", "交办"),
            item["revision"],
            safe(&item["project"])
        ))
        .fg(MUTED),
    );
    if item["target"].is_object() {
        lines.push(
            Line::from(format!(
                "{}  {}   ·   v{}",
                tr("Order", "根单"),
                safe(&item["target"]["order_id"]),
                item["target"]["order_version"]
            ))
            .fg(MUTED),
        );
    }
    let mut hint = if t.pending().is_object() {
        lines.push(
            Line::from(format!(
                "{} {}/{}   ·   {}",
                tr("Decision", "待办"),
                t.request_index + 1,
                items(&item["pending"]).len(),
                tr("Tab to select", "Tab 选择")
            ))
            .fg(GOLD),
        );
        tr("Enter  Review decision", "Enter  处理待办")
    } else if items(&item["actions"]).contains(&json!("inspect_run")) {
        lines.push(
            Line::from(tr(
                "The affected work cannot retry until checked.",
                "受影响的工作需先核查原结果，期间不会自动重发。",
            ))
            .fg(GOLD),
        );
        tr("Enter  Check outcome", "Enter  进入项目核查")
    } else if item["state"] == "submitted" && t.has_result() {
        tr("Enter  View project result", "Enter  查看项目交付结果")
    } else if t.has_result() {
        tr(
            "V  View result · Enter  Open order",
            "V  查看交付结果 · Enter  打开工单",
        )
    } else if item["target"].is_object() {
        tr("Enter  Open order", "Enter  打开工单")
    } else if let Some((reference, _)) = t.revisable_brief() {
        lines.push(
            Line::from(tr(
                "No order issued. Ask the secretary to revise this assignment.",
                "尚未派工。请回到秘书对话，修订原交办。",
            ))
            .fg(GOLD),
        );
        lines.push(Line::from(
            matter_progress::reason(text(&item["reason"])).to_owned(),
        ));
        lines.push(
            Line::from(format!(
                "{}  {}",
                tr("Assignment ID", "交办编号"),
                visible(reference).replace('\n', " "),
            ))
            .fg(MUTED),
        );
        tr("Enter  Return to secretary chat", "Enter  返回秘书对话")
    } else {
        tr("Enter  Back to chat", "Enter  返回原对话")
    }
    .to_owned();
    let options = items(&item["options"]);
    if !options.is_empty() {
        let advice = if options.contains(&json!("inspect")) {
            tr(
                "Wait for the original decision. No second dispatch is available.",
                "等待原决定，保留当前交办，不会另行派工。",
            )
        } else if options.contains(&json!("appointment")) {
            tr(
                "Check the appointment in Settings or wait.",
                "可在设置中检查任命，或继续等待。",
            )
        } else if options.contains(&json!("request_direct_review")) {
            tr(
                "Wait, configure the manager, or ask for a direct dispatch review in chat.",
                "可继续等待、配置经理，或在对话中申请直派审批。",
            )
        } else {
            tr("Wait or configure the manager.", "可继续等待或配置经理。")
        };
        lines.push(Line::from(advice).fg(GOLD));
        if options
            .iter()
            .any(|s| s == "appointment" || s == "configure")
        {
            hint.push_str(tr(" · S  Settings", " · S  设置"))
        }
    }
    if t.notice().is_object() {
        if t.notice()["read_ms"].is_null() {
            hint.push_str(tr(" · M  Mark read", " · M  已读"))
        }
        if t.notice_count() > 1 || item["notices"]["cursor"].is_string() {
            hint.push_str(tr(" · ← → Notices", " · ← → 提醒"))
        }
    }
    arrangement::append(&mut lines, &item["arrangement"]);
    lines.push(Line::default());
    lines.push(
        Line::from(tr("Timeline · latest first", "时间线 · 最新在前"))
            .fg(ACCENT)
            .bold(),
    );
    let history = &item["history"];
    for e in items(&history["recent_events"]) {
        lines.push(Line::from(format!(
            "{}   {}",
            at(&e["created_ms"]),
            event(text(&e["kind"]))
        )));
    }
    if item["execution"]["issued_ms"].is_number() {
        lines.push(Line::from(format!(
            "{}   {}",
            at(&item["execution"]["issued_ms"]),
            tr("Order issued", "签发工单")
        )));
    }
    for r in items(&history["revisions"]) {
        lines.push(Line::from(format!(
            "{}   {}  v{}",
            at(&r["created_ms"]),
            event(text(&r["kind"])),
            r["revision"]
        )));
    }
    if history["before"].is_number() {
        hint.push_str(tr(" · H  Older revisions", " · H  早期修订"))
    }
    (lines, hint)
}

fn inspection(t: &Tray) -> (Vec<Line<'static>>, String) {
    let check = &t.checks[t.checking];
    let mut lines = vec![
        Line::from(format!(
            "{}   {} / {}",
            tr("Verify outcome", "核查执行结果"),
            t.checking + 1,
            t.checks.len()
        ))
        .fg(GOLD)
        .bold(),
        Line::from(format!(
            "{}  {}    #{}",
            safe(&check["project"]),
            safe(&check["id"]),
            safe(&check["owner"])
        )),
        Line::from(format!("Run  {}", safe(&check["run"]))).fg(ACCENT),
        Line::from(safe(&check["outcome"])),
        Line::from(tr("Order note", "工单记录")).fg(MUTED),
        Line::from(safe(&check["note"])),
    ];
    let hint = if let Some(req) = &t.confirm {
        lines.push(
            Line::from(tr(
                "Record no effect and make this order ready to run again?",
                "确认本次执行没有产生效果，并将该工单重新设为可执行？",
            ))
            .fg(GOLD)
            .bold(),
        );
        lines.push(Line::from(safe(&req["note"])));
        tr(
            "Y  Confirm no effect · Esc  Cancel",
            "Y  确认未生效 · Esc  取消",
        )
    } else if t.note.is_some() {
        tr("Enter  Preview · Esc  Cancel", "Enter  核对 · Esc  取消")
    } else if check["allowed"] == true {
        lines.push(Line::from(tr("Check the actual destination first. If the effect is possible or unclear, leave it pending.","请先检查实际操作目标。已生效或仍无法确定时，请保留待核查状态。")).fg(GOLD));
        tr(
            "N  I verified no effect · ← → Switch",
            "N  我已核实未生效 · ← → 切换",
        )
    } else {
        lines.push(
            Line::from(tr(
                "Read only. This order cannot be resumed here.",
                "此工单仅可核查，无法在这里恢复执行。",
            ))
            .fg(GOLD),
        );
        tr("← → Switch checks", "← → 切换待核查执行")
    };
    (lines, hint.to_owned())
}

impl Tray {
    pub(in crate::console) fn draw(&mut self, f: &mut Frame, message: &str) {
        self.painted = false;
        let area = f.area();
        f.render_widget(Clear, area);
        if area.width < 32 || area.height < 12 {
            f.render_widget(Paragraph::new(tr("Enlarge terminal", "请放大终端")), area);
            return;
        }
        let checking = !self.checks.is_empty();
        let detail = self.detail.is_object();
        let writing = self.note.is_some() && self.confirm.is_none();
        if self.refreshing() {
            f.render_widget(
                Paragraph::new(format!(
                    "{}\n{}",
                    tr(
                        "Refreshing assignments · R reconnect · Esc to close",
                        "正在重新核对交办 · R 重连 · Esc 返回",
                    ),
                    visible(message)
                ))
                .wrap(Wrap { trim: true }),
                area,
            );
            return;
        }
        let title = if self.result.is_some() {
            tr("Project · Delivery", "项目 · 交付结果")
        } else if checking {
            tr("Project · Check outcome", "项目 · 执行核查")
        } else if detail {
            tr("Assignment history", "交办详情")
        } else {
            tr("Assignments", "我的交办")
        };
        let block = panel(title, ACCENT);
        let inside = block.inner(area);
        f.render_widget(block, area);
        let [heading, badge, content, input, hints, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(
                detail && !checking && self.result.is_none() && self.notice().is_object(),
            )),
            Constraint::Fill(1),
            Constraint::Length(if writing { 3 } else { 0 }),
            Constraint::Length(2),
            Constraint::Length(1),
        ])
        .areas(inside);
        if !detail {
            let names = [
                tr("Decide", "待我决定"),
                tr("Active", "团队在办"),
                tr("Review", "待验收"),
                tr("Closed", "已结束"),
            ];
            let mut tabs = Vec::new();
            for i in 0..LANES.len() {
                if heading.width < 56 && self.lane != i {
                    continue;
                }
                let badge = format!(" {} {} ", names[i], self.page["counts"][LANES[i]]);
                tabs.push(if self.lane == i {
                    badge.fg(Color::Black).bg(ACCENT).bold()
                } else {
                    badge.fg(MUTED)
                });
            }
            f.render_widget(Paragraph::new(Line::from(tabs)), heading);
            list(content, f, self);
            f.render_widget(
                Paragraph::new(tr(
                    "← → Groups   ↑ ↓ Select   Enter Open\nPgUp/PgDn Pages · R Refresh",
                    "← → 分组   ↑ ↓ 选择   Enter 展开\nPgUp/PgDn 翻页 · R 刷新",
                ))
                .fg(ACCENT),
                hints,
            );
        } else {
            let heading_text = if self.confirm.is_some() {
                tr("No effect · makes order runnable", "确认未生效后可重新执行")
            } else if self.result.is_some() && self.detail["state"] == "accepted" {
                tr("Accepted delivery", "已验收的交付结果")
            } else if self.result.is_some() {
                tr(
                    "Team submission · check before accepting",
                    "项目团队提交的内容，请核对后再决定",
                )
            } else {
                label(&self.detail)
            };
            f.render_widget(Paragraph::new(heading_text).fg(GOLD).bold(), heading);
            if badge.height > 0 {
                let n = self.notice();
                let status = if n["read_ms"].is_number() {
                    tr("Read", "已读")
                } else {
                    tr("Unread", "未读")
                };
                let title = format!(
                    "{} · {}   {}",
                    status,
                    event(text(&n["kind"])),
                    at(&n["created_ms"])
                );
                f.render_widget(Paragraph::new(title).fg(ACCENT), badge);
                self.painted = true;
            }
            let (lines, hint) = if let Some(result) = &self.result {
                let target = &self.detail["target"];
                let mut lines = Vec::new();
                if let Some(path) = self.trial_folder() {
                    lines.push(Line::from(tr("Private trial folder", "本机试用副本目录")).fg(GOLD));
                    lines.push(Line::from(path.to_owned()).fg(ACCENT).bold());
                    lines.push(Line::from(tr(
                        "Inspect the files before running them. Changes here leave the accepted version intact.",
                        "运行前请先检查文件。修改此副本不会改变已验收版本。",
                    )));
                    lines.push(Line::default());
                }
                lines.push(
                    Line::from(format!(
                        "{}   {}   v{}",
                        safe(&target["project"]),
                        safe(&target["order_id"]),
                        target["order_version"]
                    ))
                    .fg(ACCENT),
                );
                lines.extend(
                    visible(result)
                        .lines()
                        .map(|line| Line::from(line.to_owned())),
                );
                let action = if self.offers_trial() {
                    tr(
                        "T  Get trial files here · Enter  Open order",
                        "T  取回本机试用副本 · Enter  打开工单",
                    )
                } else if self.detail["state"] == "submitted" && self.has_result() {
                    tr("Enter  Accept or return", "Enter  验收或退回")
                } else {
                    tr("Enter  Open order", "Enter  打开工单")
                };
                (
                    lines,
                    format!(
                        "{}    {}",
                        action,
                        tr("↑↓ PgUp/PgDn  Scroll", "↑↓ PgUp/PgDn 翻阅")
                    ),
                )
            } else if checking {
                inspection(self)
            } else {
                timeline(self)
            };
            let body = Paragraph::new(lines).wrap(Wrap { trim: false });
            let max = body
                .line_count(content.width)
                .saturating_sub(content.height as usize);
            self.scroll = self.scroll.min(max.min(u16::MAX as usize) as u16);
            f.render_widget(body.scroll((self.scroll, 0)), content);
            if let Some(note) = self.note.as_ref().filter(|_| writing) {
                let field = panel(tr("How did you check?", "请填写核查依据"), GOLD);
                let inner = field.inner(input);
                f.render_widget(field, input);
                let (lines, x, y) = composer_view::wrapped(note, inner.width.max(1) as usize);
                if let Some(line) = lines.get(y) {
                    f.render_widget(Paragraph::new(line.as_str()), inner);
                    f.set_cursor_position((inner.x + x as u16, inner.y));
                }
            }
            f.render_widget(
                Paragraph::new(hint).fg(ACCENT).wrap(Wrap { trim: true }),
                hints,
            );
        }
        let footer_text = if message.is_empty() {
            tr("Esc  Back · F7  Chat", "Esc  返回 · F7  回到对话").into()
        } else {
            visible(message)
        };
        f.render_widget(
            Paragraph::new(footer_text).fg(if message.is_empty() { MUTED } else { GOLD }),
            footer,
        );
    }
}
