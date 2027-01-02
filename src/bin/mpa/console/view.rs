use super::*;
mod composer_view;
mod matter_progress;
mod tray;
pub(super) use composer_view::visible;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};

use agent_channel::theme::{ACCENT, EDGE, GOLD, INK, MUTED};

fn panel(title: &str, color: Color) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(format!(" {title} ").bold())
}

fn order_detail(board: &Value, order: &Value, include_result: bool) -> String {
    let mut detail = format!(
        "{}  ·  {}\n\n{}",
        text(&order["id"]),
        order_owner(board, order),
        text(&order["outcome"])
    );
    for (key, label) in [
        ("acceptance", tr("Acceptance criteria", "验收标准")),
        ("note", tr("Note", "说明")),
        ("result", tr("Result", "交付结果")),
        ("commit", tr("Commit", "提交版本")),
    ] {
        if key == "result" && !include_result {
            continue;
        }
        let value = text(&order[key]);
        if !value.is_empty() {
            detail.push_str(&format!("\n\n{label}\n{value}"));
        }
    }
    for blocker in items(&order["blockers"]) {
        detail.push_str(&format!(
            "\n{}  {}",
            tr("Blocked by", "等待条件"),
            text(blocker)
        ));
    }
    detail
}

fn order_row(board: &Value, order: &Value) -> Row {
    let state = text(&order["state"]);
    let child = !order["parent"].is_null();
    let mut detail = order_detail(board, order, true);
    let group = &order["integration"];
    if state == "ACCEPTED" && group["kind"] == "goal" {
        if let Some(version) = group["promoted_revision"].as_u64() {
            detail.push_str(&format!(
                "\n\n{} v{version}\n{}",
                tr("Approved as", "验收时的正式版本"),
                promotion::evidence(group)
            ));
        }
    }
    let mut ops = match state {
        "SUBMITTED" if !child && group["kind"] == "goal" => {
            if let Some(review) = promotion::Review::new(board, order) {
                detail = review.detail();
                vec![Op::Promote, Op::Rework]
            } else {
                detail.push_str(tr(
                    "\n\nIntegration evidence is missing or stale. Refresh or request changes.",
                    "\n\n联合验证证据缺失或已过期。请刷新或退回修改。",
                ));
                vec![Op::Rework]
            }
        }
        "SUBMITTED" if !child => vec![Op::Accept, Op::Rework],
        "WAITING" if !child => {
            detail.push_str(tr(
                "\n\nOnly reply if the leader needs your input.",
                "\n\n负责人也可能在等待成员交付。需要你决定时再答复。",
            ));
            vec![Op::Answer]
        }
        "FAILED" => vec![Op::Retry],
        _ => vec![],
    };
    if matches!(state, "READY" | "LOCKED") {
        if order["approval"] == true {
            ops.push(Op::ApproveOrder);
        }
        if order["hold"] == true {
            ops.push(Op::ReleaseOrder);
        }
    }
    Row {
        title: text(&order["outcome"]).into(),
        subtitle: format!(
            "{}{}",
            if child {
                tr("Subtask · ", "子任务 · ")
            } else {
                ""
            },
            state_label(state)
        ),
        detail,
        ops,
        id: text(&order["id"]).into(),
    }
}

impl App {
    pub(super) fn legacy_rows(&self, tab: Tab) -> Vec<Row> {
        let board = &self.data["board"];
        let mut rows = Vec::new();
        match tab {
            Tab::Conversation | Tab::Work | Tab::People | Tab::Settings => unreachable!(),
            Tab::Home => {
                for (i, p) in self.projects.iter().enumerate() {
                    rows.push(Row {
                        title: p.name.clone(),
                        subtitle: format!(
                            "{}  ·  {} {}",
                            p.status,
                            p.pending_questions,
                            tr("questions", "条请示")
                        ),
                        detail: format!(
                            "{}\n\n{}",
                            p.location,
                            tr(
                                "Open to review tasks, check your inbox and see the team.",
                                "打开项目，查看任务、收件箱和团队。"
                            )
                        ),
                        ops: vec![Op::Open(i)],
                        id: p.name.clone(),
                    });
                }
                let sample = if self.revised {
                    tr("Revised delivery\n\nREADME.md says “Start the app with npm start.”\n\nThe evidence is here. Accept when ready.",
                        "修改后交付\n\nREADME.md 原文为“使用 npm start 启动应用”。\n\n现在有了依据，可以验收。")
                } else {
                    tr("You are Agent 0, the human reviewer.\n\nGoal\nFind the startup command. Cite the README.\n\nDelivery\nRun npm start.\n\nThe quote is missing. Press Enter to request changes or accept.",
                        "你是 0 号，负责决定是否验收。\n\n任务目标\n找出启动命令，引用 README 原文。\n\n团队交付\n运行 npm start。\n\n还缺少引用。按回车选择退回或验收。")
                };
                rows.push(Row::action(
                    Op::Practice,
                    tr("Offline · No account", "离线模拟 · 无需账号"),
                    sample,
                ));
                rows.push(Row::action(Op::Add,tr("New folder or Git repository","新文件夹或 Git 仓库"),tr("Use a folder such as ~/projects/app.\n\nEmpty folders get an initial Git commit. Only committed files and history are imported. Your local changes stay in place.\n\nChoose an AI client after setup.","输入文件夹路径，例如 ~/projects/app。\n\n空文件夹会创建首次 Git 提交。已有仓库只导入已提交的文件和历史，本地改动保留在原目录。\n\n添加后可选择 AI 客户端。")));
                rows.push(Row::action(Op::Help,tr("How to step in","如何介入"),tr("You set goals and review deliveries.\n\nTasks\nStart or stop auto-run. Select a task to reply, retry or review. Stopping allows current work to finish.\n\nInbox\nRead reports, reply to questions and decide proposals.\n\nTeam\nChoose an installed client or inspect members.","你负责设定目标、做决定和验收交付。\n\n任务\n开启或停止自动执行。选中任务后可以答复、重试或验收。停止后当前任务仍会收尾。\n\n收件箱\n查看报告、回复请示、决定是否批准提案。\n\n团队\n选择客户端或查看成员。")));
                rows.push(Row::action(
                    Op::Memory,
                    tr("Optional · Advanced", "可选 · 高级设置"),
                    tr(
                        "Configure memory and search models. Press q in settings to return.",
                        "配置记忆与检索模型。在设置中按 q 返回。",
                    ),
                ));
            }
            Tab::Tasks if board["enabled"] == true && !board["leader"].is_null() => {
                rows.push(Row::action(
                    Op::New,
                    tr("Describe your goal", "描述目标"),
                    example(),
                ));
                if board["automatic"] == true || dispatched(board) {
                    rows.push(Row::action(
                        Op::Stop,
                        tr("Running tasks can finish", "进行中的任务可收尾"),
                        tr(
                            "Pause new claims for this project. Running tasks can finish.",
                            "暂停该项目的新领取，进行中的任务可收尾。",
                        ),
                    ));
                }
                if board["automatic"] == false {
                    rows.push(Row::action(
                        Op::Start,
                        tr("Resume eligible queued tasks", "恢复可执行的排队任务"),
                        tr(
                            "Held, draft and historical items keep their own locks.",
                            "暂缓、草稿和历史工单仍保留原有限制。",
                        ),
                    ));
                }
                rows.extend(items(&board["orders"]).iter().map(|o| order_row(board, o)));
            }
            Tab::Tasks => rows.extend(items(&board["orders"]).iter().map(|o| order_row(board, o))),
            Tab::Team if board["enabled"] == true && board["leader"].is_null() => {
                for tool in &self.tools {
                    rows.push(Row::action(Op::Join(*tool),tr("Set up team","组建团队"),tr("Choose an AI client you have signed in to. Creates a leader and a member. Tasks will not start yet.","请选择已登录的 AI 客户端。将创建一名负责人和一名成员，暂不启动任务。")));
                }
            }
            Tab::Team => {
                if let Some(seats) = board["seats"].as_object() {
                    for (id, seat) in seats {
                        let leader = board["leader"] == *id;
                        rows.push(Row {
                            title: if leader {
                                tr("Leader", "负责人")
                            } else {
                                tr("Member", "成员")
                            }
                            .into(),
                            subtitle: format!("{} · {}", person(board, id), text(&seat["harness"])),
                            detail: models::seat_detail(board, id),
                            ops: vec![Op::Models],
                            id: id.clone(),
                        });
                    }
                }
                if let Some(p) = self
                    .projects
                    .iter()
                    .find(|p| p.name == self.project && p.leader_id.is_some())
                {
                    rows.push(Row::action(
                        Op::Send,
                        tr("Resident team", "常驻团队"),
                        &format!(
                            "#{}\n\n{}",
                            p.leader_id.as_deref().unwrap_or_default(),
                            tr(
                                "Send a message to the resident leader.",
                                "向常驻负责人发消息。"
                            )
                        ),
                    ));
                }
            }
            Tab::Inbox => {
                for q in items(&self.data["questions"]) {
                    rows.push(Row {
                        title: text(&q["prompt"]).into(),
                        subtitle: tr("Question · Reply needed", "请示 · 等待答复").into(),
                        detail: format!(
                            "#{}  ·  {}\n\n{}\n\n{}",
                            text(&q["agent"]),
                            text(&q["kind"]),
                            text(&q["prompt"]),
                            tr(
                                "Text replies grant no Git permissions.",
                                "文字回复不会授予 Git 权限。"
                            )
                        ),
                        ops: vec![Op::Reply],
                        id: text(&q["id"]).into(),
                    });
                }
                for entry in items(&self.data["entries"]).iter().rev() {
                    let pending = entry["status"] == "pending";
                    let mut detail = text(&entry["reply"]["summary"]).to_owned();
                    if let Some(operation) = entry["reply"]["operation"].as_object() {
                        detail.push_str(&format!(
                            "\n\n{}\n{:#}",
                            tr("Proposed operation", "拟执行操作"),
                            json!(operation)
                        ));
                    }
                    rows.push(Row {
                        title: text(&entry["reply"]["summary"]).into(),
                        subtitle: format!("#{}  ·  {}", entry["seq"], text(&entry["status"])),
                        detail,
                        ops: if pending {
                            vec![Op::Approve, Op::Reject]
                        } else {
                            vec![]
                        },
                        id: entry["seq"].to_string(),
                    });
                }
                for report in items(&self.data["reports"]).iter().rev() {
                    rows.push(Row {
                        title: format!("{} #{}", tr("Report", "报告"), report["id"]),
                        subtitle: format!("{} #{}", tr("From", "来自"), text(&report["sender"])),
                        detail: format!("{:#}", report["payload"]),
                        ops: vec![],
                        id: report["id"].to_string(),
                    });
                }
                if self.data["has_more"] == true {
                    rows.push(Row::action(
                        Op::More,
                        tr("Inbox", "收件箱"),
                        tr("Fetch the next page.", "获取下一页记录。"),
                    ));
                }
            }
        }
        rows
    }
}

// Filtering still uses the full label. Give clipped destinations a separate
// identifier line, so long names cannot hide which task or person will open.
fn related_row(link: &answers::Link, width: u16) -> ListItem<'_> {
    let title = Line::from(link.title.as_str());
    let width = usize::from(width).max(1);
    if title.width() <= width {
        return ListItem::new(title);
    }
    let key = if let Some(id) = link.target["agent_id"].as_str() {
        format!("#{id}")
    } else if let Some(id) = ["order_id", "group_id", "id"]
        .into_iter()
        .find_map(|key| link.target[key].as_str())
        .filter(|id| *id != "ungrouped")
    {
        id.to_owned()
    } else {
        return ListItem::new(title);
    };
    let mut lines = vec![title];
    // Native identifiers are ASCII. A full meeting ID can span two rows.
    if key.is_ascii() {
        for chunk in key.as_bytes().chunks(width) {
            lines.push(Line::from(String::from_utf8_lossy(chunk).into_owned()));
        }
    }
    ListItem::new(lines)
}

fn key_hint<'a>(key: &'a str, label: &'a str) -> [Span<'a>; 2] {
    [
        format!(" {key} ").fg(ACCENT).bold(),
        format!("{label} ").fg(MUTED),
    ]
}

impl App {
    pub(super) fn draw(&mut self, f: &mut Frame) {
        self.pointer.frame();
        if let Some(tray) = &mut self.personal.tray {
            tray.draw(f, &self.notice);
            self.appearance.paint(f);
            return;
        }
        self.draw_page(f);
        if let Some(panel) = &mut self.personal.panel {
            self.pointer.frame();
            panel.draw(f, &self.pointer);
            self.appearance.paint(f);
            return;
        }
        let area = f.area();
        if area.width >= if self.modern() { 32 } else { 44 }
            && area.height >= if self.modern() { 12 } else { 14 }
            && !self.appearance.showing()
            && self.staffing.is_none()
            && self.models.is_none()
            && self.intake.is_none()
            && self.conference.is_none()
            && !self.direct.open()
            && self.composer.menu.is_none()
        {
            if self.dialog.is_some() {
                self.briefing.visible = matches!(self.dialog, Some(Dialog::Briefing(_)))
                    && self.briefing.read.is_some();
            } else if self.briefing.badge.is_some() && self.notice.is_empty() {
                let hint = Rect::new(area.x, area.bottom() - 2, area.width, 1);
                f.render_widget(Block::new().bg(INK), hint);
                f.render_widget(
                    Line::from(tr(" Ctrl+B · New briefing", " Ctrl+B · 查看上线简报"))
                        .fg(GOLD)
                        .bold(),
                    hint,
                );
                self.briefing.visible = true;
            }
        }
        self.appearance.draw(f);
        self.appearance.paint(f);
    }

    fn draw_page(&mut self, f: &mut Frame) {
        let area = f.area();
        f.render_widget(Block::new().bg(INK).fg(Color::White), area);
        let modern = self.modern();
        let (width, height) = if modern { (32, 12) } else { (44, 14) };
        if area.width < width || area.height < height {
            f.render_widget(
                Paragraph::new(if modern {
                    tr("32 × 12 · Ctrl+C quit", "请放大至 32 × 12 · Ctrl+C 退出")
                } else {
                    tr(
                        "Expand to 44 × 14 · Ctrl+C quit",
                        "请放大至 44 × 14 · Ctrl+C 退出",
                    )
                }),
                area,
            );
            return;
        }
        if let Some(panel) = &self.models {
            panel.draw(f);
            return;
        }
        if let Some(panel) = &self.staffing {
            panel.draw(f);
            return;
        }
        if let Some(panel) = &self.intake {
            panel.draw(f, &self.notice);
            return;
        }
        if self.conference.is_some() {
            self.draw_conference(f);
            if let Some(dialog) = &self.dialog {
                self.popup_scroll = self.popup(f, dialog);
            }
            return;
        }
        let compact = area.width < 76;
        let overview = matches!(self.tab, Tab::Work | Tab::People);
        let followup = self.tab == Tab::Conversation && self.nav.focus.is_object();
        let [header, nav, body, hint, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Min(6),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        // The tabs occupy the second row of nav. Use the first for context
        // when a full timestamp or scoped list title won't fit on one line.
        let context = Rect { height: 1, ..nav };
        let mut detail_context = None;
        let mut title = vec![" MPA ".bg(ACCENT).fg(INK).bold()];
        if overview {
            title.push(if self.nav.stream.is_some() {
                "  ● ".fg(ACCENT)
            } else {
                "  ○ ".fg(GOLD)
            });
            let project = if self.tab == Tab::Work {
                self.work.snapshot["project"]
                    .as_str()
                    .unwrap_or(tr("All projects", "全部工程"))
            } else {
                tr("People", "人员")
            };
            title.push(project.bold());
            let title_width = title.iter().map(Span::width).sum::<usize>();
            if title_width > usize::from(header.width) {
                detail_context = Some(project);
            }
            if let Some(ms) = self.work.snapshot["observed_ms"]
                .as_i64()
                .filter(|_| self.tab == Tab::Work)
            {
                let time = conversation::time_label(ms);
                let inline = format!("  ·  {time}").fg(MUTED);
                if title_width + inline.width() <= usize::from(header.width) {
                    title.push(inline);
                } else {
                    let label = tr("Observed", "观察时间");
                    f.render_widget(Line::from(format!(" {label}  {time}")).fg(MUTED), context);
                }
            }
        } else if self.personal_home() && self.editing() {
            title.push(
                if self.personal.stream.is_some() && !self.composer.disconnected {
                    " ● ".fg(ACCENT)
                } else {
                    " ○ ".fg(GOLD)
                },
            );
            title.push(self.personal.caption().bold());
            title.push(tr(" ▾  One-to-one", " ▾  一对一").fg(ACCENT));
            let mut labels = Vec::new();
            let mut start = context.x;
            use pointer::Target;
            self.pointer.add(header, Target::Contact);
            for (target, full, short) in [
                (
                    Target::Contact,
                    tr(" Contacts ", " 切换 "),
                    tr("Who ", "切换 "),
                ),
                (
                    Target::Pending,
                    tr(" Pending ", " 待办 "),
                    tr("Ask ", "待办 "),
                ),
                (
                    Target::Clear,
                    tr(" Clear ", " 清屏 "),
                    tr("Clear ", "清屏 "),
                ),
                (
                    Target::History,
                    tr(" History ", " 历史 "),
                    tr("Past ", "历史 "),
                ),
                (Target::Send, tr(" Send ", " 发送 "), tr("Send ", "发送 ")),
                (
                    Target::Records,
                    tr(" Receipts ", " 回执 "),
                    tr("Log ", "回执 "),
                ),
                (
                    Target::Toggle,
                    if self.pointer.enabled {
                        tr(" F8 Copy ", " F8 复制 ")
                    } else {
                        tr(" F8 Mouse ", " F8 鼠标 ")
                    },
                    "F8",
                ),
            ] {
                if target == Target::Records && !self.capability("personal.evidence.v1") {
                    continue;
                }
                let label = if area.width < 62 { short } else { full };
                let n = Line::from(label).width() as u16;
                if start + n > context.right() {
                    break;
                }
                let send = target == Target::Send;
                let blocked = match target {
                    Target::Contact => self.personal_block(personal::Operation::Contacts).is_some(),
                    Target::Pending => self.personal_block(personal::Operation::Pending).is_some(),
                    Target::Records => self.personal_block(personal::Operation::Records).is_some(),
                    Target::Send if self.composer.draft.action() == Action::Write => {
                        self.send_block().is_some()
                    }
                    _ => false,
                };
                self.pointer.add(Rect::new(start, context.y, n, 1), target);
                start += n;
                labels.push(if blocked {
                    label.fg(MUTED)
                } else if send {
                    label.fg(INK).bg(ACCENT).bold()
                } else {
                    label.fg(ACCENT)
                })
            }
            f.render_widget(Line::from(labels), context);
        } else if followup {
            // A local follow-up has an instance and an answer, without a
            // queue snapshot or a conversation stream.
            title.push(format!(" {} ", self.project).bold());
        } else if modern {
            title.push(
                if self.room.stream.is_some() && !self.composer.disconnected {
                    "  ● ".fg(ACCENT)
                } else {
                    "  ○ ".fg(GOLD)
                },
            );
            title.push(if self.project.is_empty() {
                tr("All projects", "全部项目").bold()
            } else {
                self.project.as_str().bold()
            });
            if !self.project.is_empty() && !compact {
                title.push(format!("  ·  {}", automatic(&self.data["board"])).fg(GOLD));
            }
        } else if self.tab != Tab::Home {
            title.push("  Agent 0  ".bold());
            title.push(format!(" {} ", automatic(&self.data["board"])).fg(GOLD));
            title.push(format!("  /  {}", self.project).bold());
        } else {
            title.push(tr(" /  Project dashboard", " /  项目面板").fg(MUTED));
        }
        f.render_widget(Line::from(title), header);
        let mut bar = vec![];
        if followup {
            let keys = if compact {
                tr(
                    "^O Open  ^R Refresh  Esc Back",
                    "^O 打开  ^R 刷新  Esc 返回",
                )
            } else {
                tr(
                    " Ctrl+O Open   Ctrl+R Refresh   ? Help   Esc Return",
                    " Ctrl+O 打开   Ctrl+R 刷新   ? 帮助   Esc 返回",
                )
            };
            bar.push(keys.fg(ACCENT));
        } else if modern {
            for (t, label) in [
                (
                    Tab::Conversation,
                    if area.width < 43 {
                        tr("Chat", "对话")
                    } else {
                        if self.personal_home() && !self.personal.secretary() {
                            tr("Conversation", "个人对话")
                        } else {
                            tr("Conversation", "秘书对话")
                        }
                    },
                ),
                (Tab::Work, tr("Work", "工作看板")),
                (Tab::People, tr("People", "人员")),
                (Tab::Settings, tr("Settings", "配置")),
            ] {
                let tag = format!(" {label} ");
                let left = bar.iter().map(Span::width).sum::<usize>() as u16;
                self.pointer.text(
                    Rect::new(nav.x + left, nav.y + 1, nav.width.saturating_sub(left), 1),
                    "",
                    &tag,
                    pointer::Target::Tab(t),
                );
                bar.push(if self.tab == t {
                    tag.bg(ACCENT).fg(INK).bold()
                } else {
                    tag.fg(MUTED)
                });
            }
            if area.width >= 43 {
                bar.push("  Tab".fg(MUTED));
            }
            if !compact {
                let help = if overview {
                    tr(
                        "   ↑↓ Choose   PgUp/PgDn Read",
                        "   ↑↓ 选择   PgUp/PgDn 阅读",
                    )
                } else if self.personal_home() && self.editing() {
                    tr("   ? Help    Ctrl+F Fold", "   ? 帮助    Ctrl+F 折叠")
                } else if self.editing() {
                    tr(
                        "   Ctrl+P Projects   / Commands   @ Member",
                        "   Ctrl+P 项目   / 命令   @ 选人",
                    )
                } else {
                    tr("   P Projects   / Browse", "   P 项目   / 快捷操作")
                };
                bar.push(help.fg(MUTED));
            }
        } else if self.tab == Tab::Home {
            bar.push(
                format!(" {}  {} ", tr("Projects", "本机项目"), self.projects.len())
                    .fg(ACCENT)
                    .bold(),
            );
            bar.push(
                tr(
                    "  Choose a project or get started below",
                    "  选择项目或从下方开始",
                )
                .fg(MUTED),
            );
        } else {
            for (tab, label) in [
                (Tab::Tasks, tr("Tasks", "任务")),
                (Tab::Inbox, tr("Inbox", "收件箱")),
                (Tab::Team, tr("Team", "团队")),
            ] {
                let tab_title = format!(" {label} ");
                bar.push(if tab == self.tab {
                    tab_title.bg(ACCENT).fg(INK).bold()
                } else {
                    tab_title.fg(MUTED)
                });
            }
            bar.push(tr("  ← → Switch", "  ← → 切换").fg(MUTED));
        }
        f.render_widget(
            Line::from(bar),
            Rect {
                y: nav.y + 1,
                height: 1,
                ..nav
            },
        );
        if self.editing() || !self.composer.live.is_empty() {
            self.draw_composer(f, body, hint, footer);
            if let Some(dialog) = &self.dialog {
                self.popup_scroll = self.popup(f, dialog);
            }
            return;
        }
        let [list, detail] = if compact && overview {
            Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(body)
        } else if compact {
            Layout::vertical([Constraint::Percentage(44), Constraint::Fill(1)]).areas(body)
        } else {
            Layout::horizontal([Constraint::Percentage(36), Constraint::Fill(1)]).areas(body)
        };
        let label = match self.tab {
            Tab::Home => tr("Workspace", "工作区"),
            Tab::Tasks => tr("Task queue", "任务队列"),
            Tab::Inbox => tr("Inbox", "收件箱"),
            Tab::Team => tr("Team", "团队"),
            Tab::Work => &self.work_heading(),
            Tab::People => &self.people_heading(),
            Tab::Conversation => tr("Activity", "对话记录"),
            Tab::Settings => tr("Preferences", "配置项"),
        };
        let count = if self.tab == Tab::Work {
            self.work_count()
        } else {
            None
        }
        .unwrap_or_else(|| {
            format!(
                "{}/{}",
                (self.selected + 1).min(self.rows.len()),
                self.rows.len()
            )
        });
        let mut heading = format!("{label}  {count}");
        if self.tab == Tab::People
            && Line::from(heading.as_str()).width() + 4 > usize::from(list.width)
        {
            if let Some((section, identity)) = self.people_context() {
                heading = format!("{section}  {count}");
                let subject = if Line::from(label).width() <= usize::from(context.width) {
                    label
                } else {
                    detail_context = Some(label);
                    &identity
                };
                f.render_widget(Line::from(subject).fg(MUTED), context);
            }
        }
        let entries = self.rows.iter().map(|row| {
            let mut lines = vec![Line::from(row.title.replace(['\r', '\n'], " ")).bold()];
            if compact && modern && row.id.starts_with("message:") {
                let tag = row.subtitle.split('·').next().unwrap_or_default().trim();
                lines[0].spans.insert(0, format!("{tag}  ").fg(GOLD));
            } else if compact && matches!(self.tab, Tab::Tasks | Tab::Inbox) && !row.id.is_empty() {
                lines[0]
                    .spans
                    .insert(0, format!("{} · ", row.subtitle).fg(GOLD));
            } else if !compact && list.height >= 10 {
                lines.push(Line::from(row.subtitle.clone()).fg(MUTED));
            }
            ListItem::new(lines)
        });
        let mut state = ListState::default().with_selected(Some(self.selected));
        f.render_stateful_widget(
            List::new(entries)
                .block(panel(&heading, ACCENT))
                .highlight_symbol(" ▸ ")
                .highlight_style(Style::new().bg(ACCENT).fg(INK).bold()),
            list,
            &mut state,
        );
        let h = if !compact && list.height >= 10 { 2 } else { 1 };
        for (pos, r) in self
            .rows
            .iter()
            .enumerate()
            .skip(state.offset())
            .take((list.height.saturating_sub(2) / h) as usize)
        {
            let y = list.y + 1 + ((pos - state.offset()) as u16) * h;
            self.pointer.add(
                Rect::new(list.x + 1, y, list.width.saturating_sub(2), h),
                pointer::Target::Row(pos, r.id.clone()),
            );
        }
        self.pointer.add(detail, pointer::Target::Read);
        let selected = self.rows.get(self.selected);
        let mut lines = Vec::new();
        if let Some(row) = selected {
            lines.push(Line::from(row.subtitle.clone()).fg(GOLD).bold());
            if !overview || !compact {
                lines.push(Line::default());
            }
            lines.extend(Text::from(row.detail.as_str()).lines);
            if let Some(subject) = detail_context {
                lines.push(Line::from(subject).fg(MUTED));
            }
        } else {
            let empty = if self.tab == Tab::Team {
                no_tool()
            } else {
                tr(
                    "Go to Team to set up a client, or Inbox for resident teams.",
                    "请到团队页选择客户端，常驻团队请查看收件箱。",
                )
            };
            lines.push(Line::from(empty));
        }
        let mut paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let max = paragraph
            .line_count(detail.width.saturating_sub(2))
            .saturating_sub(detail.height.saturating_sub(2) as usize);
        // Keep one visible line as an anchor where possible. A narrow
        // details pane can have only one or two rows inside its borders.
        self.detail_step = detail.height.saturating_sub(3).clamp(1, 5);
        self.scroll = self.scroll.min(max.min(u16::MAX as usize) as u16);
        let read = if max > 0 {
            tr("Details · PgUp/PgDn", "详情 · PgUp/PgDn")
        } else {
            tr("Details", "详情")
        };
        paragraph = paragraph.block(panel(read, EDGE)).scroll((self.scroll, 0));
        f.render_widget(paragraph, detail);
        let action = match selected.map(|r| r.ops.as_slice()) {
            Some([Op::Help]) | Some([]) | None => "",
            Some([op]) => op.label(),
            _ => tr("Choose action", "选择操作"),
        };
        if !self.notice.is_empty() {
            f.render_widget(Line::from(format!(" {}", self.notice)).fg(GOLD), hint);
        } else if self.tab == Tab::Work && self.work.search.is_some() {
            search_line(f, hint, self.work.search.as_ref().unwrap());
        } else if overview && self.nav.stream.is_none() {
            f.render_widget(
                Line::from(tr("Offline · R reconnect", "未连接 · R 重连")).fg(GOLD),
                hint,
            );
        } else if self.tab == Tab::Work && self.work.snapshot["historical"] == true {
            f.render_widget(
                Line::from(tr("Aborted · Read only", "工程已中止 · 只读")).fg(GOLD),
                hint,
            );
        } else if self.tab == Tab::Work && self.work.snapshot["view"] == "projects" {
            f.render_widget(
                Line::from(tr(
                    "B Issues  D Decisions  X All",
                    "B 异常 D 待我处理 X 全部",
                ))
                .fg(GOLD),
                hint,
            );
        } else if self.tab == Tab::Work && self.work.snapshot["instance"].is_string() {
            let msg = if self.capability("work.links.v1") {
                tr(
                    "T Team  G Groups  O Tasks  A Ask",
                    "T 团队 G 小组 O 工单 A 追问",
                )
            } else if self.capability("work.groups.v1") {
                tr("T Team  G Groups  O Tasks", "T 团队  G 小组  O 工单")
            } else {
                tr("T Team  O Tasks  R Refresh", "T 团队  O 工单  R 刷新")
            };
            f.render_widget(Line::from(msg).fg(GOLD), hint);
        } else if self.tab == Tab::People {
            if let Some(keys) = self.people_navigation() {
                f.render_widget(Line::from(keys).fg(GOLD), hint);
            }
        } else if !action.is_empty() {
            f.render_widget(Line::from(Vec::from(key_hint("Enter", action))), hint);
        }
        let mut hints = vec![];
        if modern && compact {
            hints.extend(key_hint("P", tr("Project", "项目")));
            if self.tab == Tab::Conversation {
                hints.extend(key_hint("/", tr("Browse", "跳转")));
            }
        }
        if self.tab == Tab::Conversation {
            hints.extend(key_hint("I", tr("Write", "输入")));
        }
        if !compact {
            hints.extend(key_hint("↑↓", tr("Select", "选择")));
        }
        if modern {
            hints.extend(key_hint("?", tr("Help", "帮助")));
        }
        hints.extend(key_hint("R", tr("Refresh", "刷新")));
        hints.extend(key_hint("L", tr("中文", "English")));
        if self.tab != Tab::Home && !modern {
            hints.extend(key_hint("Esc", tr("Projects", "项目")));
        }
        hints.extend(key_hint("Q", tr("Quit", "退出")));
        if matches!(self.tab, Tab::Work | Tab::People) {
            let keys = if self.tab == Tab::Work {
                let mut keys = self.work_hints(area.width < 44);
                if self.work.search.is_none()
                    && self.work.snapshot["historical"] != true
                    && self.work.snapshot["view"].is_string()
                {
                    let action = tr("C Schedule", "C 协调");
                    let extended = format!("{keys}  {action}");
                    if Line::from(extended.as_str()).width() <= usize::from(footer.width) {
                        keys = extended;
                        self.pointer
                            .button(footer, &keys, action, pointer::Target::Conflicts);
                    }
                }
                keys
            } else {
                self.people_hints(footer.width)
            };
            f.render_widget(Line::from(keys).fg(ACCENT), footer);
        } else if modern && area.width < 52 {
            let hint = if self.tab == Tab::Conversation {
                tr(
                    "I Write / Go ? Help R ↻ L 中 Q",
                    "I 输入 / 跳转 ? 帮助 R ↻ L EN Q",
                )
            } else {
                tr(
                    "P Pick R ↻ L 中 Q Exit ? Help",
                    "P 项目 R ↻ L EN Q 退出 ? 帮助",
                )
            };
            f.render_widget(Line::from(hint).fg(ACCENT), footer);
        } else {
            f.render_widget(Line::from(hints), footer);
        }
        self.draw_choices(f, body);
        if let Some(dialog) = &self.dialog {
            self.popup_scroll = self.popup(f, dialog);
        }
    }

    fn popup(&self, f: &mut Frame, dialog: &Dialog) -> u16 {
        let area = f.area();
        let width = area.width.saturating_sub(4).min(
            if matches!(
                dialog,
                Dialog::Receipt(_)
                    | Dialog::Confirm(Op::Personal(personal::Operation::AcceptReady), _)
            ) {
                108
            } else {
                76
            },
        );
        let extended = matches!(
            dialog,
            Dialog::Receipt(_)
                | Dialog::Confirm(
                    Op::Promote
                        | Op::AcceptText
                        | Op::Personal(
                            personal::Operation::AcceptReady | personal::Operation::DeliverLocal
                        )
                        | Op::Coordinate
                        | Op::Talk(
                            Action::Write
                                | Action::DecideDelivery(_)
                                | Action::SaveTargets
                                | Action::Meeting(_)
                        ),
                    _
                )
        );
        let related =
            matches!(dialog, Dialog::Pick(ops, _) if matches!(ops.first(), Some(Op::OpenLink(_))));
        let height = match dialog {
            Dialog::Pick(ops, _) if related => (ops.len().min(5) as u16 * 2 + 4).max(7),
            Dialog::Pick(ops, _) => (ops.len().min(10) as u16 + 4).max(7),
            Dialog::Write(..) => 8,
            Dialog::Action(_) | Dialog::Targets(_) | Dialog::Meeting(_) => 10,
            Dialog::Receipt(_)
            | Dialog::Confirm(Op::Personal(personal::Operation::AcceptReady), _) => 42,
            _ if extended => 30,
            _ => 14,
        }
        .min(area.height - 2);
        let rect = Rect::new(
            (area.width - width) / 2,
            (area.height - height) / 2,
            width,
            height,
        );
        // A double-width glyph starting just outside the popup would occupy
        // its border cell. Clear a one-column gutter on each side.
        f.render_widget(
            Clear,
            Rect::new(rect.x - 1, rect.y, rect.width + 2, rect.height),
        );
        let title = match dialog {
            Dialog::Write(op, _) | Dialog::Confirm(op, _) => op.label(),
            Dialog::Action(_) => tr("Project action", "项目操作"),
            Dialog::Meeting(_) => tr("Requirement meeting", "需求会议"),
            Dialog::Targets(_) => tr("Set destinations", "补充交付目标"),
            Dialog::Pick(..) => tr("Choose action", "选择操作"),
            Dialog::Briefing(_) => Op::Briefing.label(),
            Dialog::Coordination(_) => Op::Coordination.label(),
            Dialog::Receipt(_) => tr("Read-only receipt", "只读回执"),
            Dialog::Notice(_) | Dialog::RecheckingHandoff(_) => tr("Notice", "提示"),
        };
        self.pointer.frame();
        let block = panel(title, ACCENT).bg(INK).fg(Color::White);
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let [content, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
        let mut scroll = 0;
        let mut message = |f: &mut Frame, body: String| {
            let trim = !extended;
            let para = Paragraph::new(body).wrap(Wrap { trim });
            let extra = para
                .line_count(content.width)
                .saturating_sub(content.height as usize);
            scroll = self.popup_scroll.min(extra.min(u16::MAX as usize) as u16);
            f.render_widget(para.scroll((scroll, 0)), content);
            extra > 0
        };
        let hint = match dialog {
            Dialog::Pick(ops, index) => {
                let choices = self.choices(ops);
                let [filter, content] =
                    Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(content);
                if self.nav.picker.text.is_empty() {
                    f.render_widget(
                        Line::from(tr(" Type to filter", " 输入文字筛选")).fg(MUTED),
                        filter,
                    );
                } else {
                    search_line(f, filter, &self.nav.picker);
                }
                let links = if related { self.answer_links() } else { vec![] };
                let options = choices.iter().map(|&op| {
                    if let Op::OpenLink(i) = op {
                        if let Some(link) = links.get(i) {
                            return related_row(link, content.width.saturating_sub(3));
                        }
                    }
                    ListItem::new(self.pick_label(op))
                });
                let options = options.collect::<Vec<_>>();
                let heights = options
                    .iter()
                    .map(|i| i.height() as u16)
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(Some(*index));
                f.render_stateful_widget(
                    List::new(options)
                        .highlight_symbol(" ▸ ")
                        .highlight_style(Style::new().fg(INK).bg(ACCENT).bold()),
                    content,
                    &mut state,
                );
                let mut y = content.y;
                for (index, h) in heights.iter().enumerate().skip(state.offset()) {
                    if y + *h > content.bottom() {
                        break;
                    }
                    self.pointer.add(
                        Rect::new(content.x, y, content.width, *h),
                        pointer::Target::Pick(index),
                    );
                    y += *h
                }
                if choices.is_empty() {
                    f.render_widget(Line::from(tr("No matches", "无匹配项")).fg(GOLD), content);
                }
                tr(
                    "↑↓ Select   Enter Next   Esc Cancel",
                    "↑↓ 选择   Enter 下一步   Esc 取消",
                )
            }
            Dialog::Write(..) | Dialog::Action(_) | Dialog::Targets(_) | Dialog::Meeting(_) => {
                let (label, editor, lines, hint) = match dialog {
                    Dialog::Action(form) => (
                        form.prompt(),
                        form.editor(),
                        5,
                        tr("Enter Next ↑ Back Esc Quit", "Enter 继续 ↑ 返回 Esc 取消"),
                    ),
                    Dialog::Meeting(form) => (
                        form.prompt(),
                        form.editor(),
                        5,
                        tr("Enter Next ↑ Back Esc Quit", "Enter 继续 ↑ 返回 Esc 取消"),
                    ),
                    Dialog::Targets(form) => (
                        form.prompt(),
                        form.editor(),
                        5,
                        tr(
                            "Enter Next  ↑ Back  Esc Quit",
                            "Enter 继续  ↑ 上一项  Esc 取消",
                        ),
                    ),
                    Dialog::Write(Op::Accept, editor) if self.text_confirmation().is_some() => (
                        tr("Review note (optional)", "验收意见（选填）").to_owned(),
                        editor,
                        2,
                        tr("Enter Review   Esc Cancel", "Enter 核对   Esc 取消"),
                    ),
                    Dialog::Write(Op::Accept, editor) if editor.text.trim().is_empty() => (
                        Op::Accept.prompt().unwrap_or_default().to_owned(),
                        editor,
                        2,
                        tr("Enter a note   Esc Cancel", "请填写意见   Esc 取消"),
                    ),
                    Dialog::Write(op, editor) => (
                        op.prompt().unwrap_or_default().to_owned(),
                        editor,
                        2,
                        tr("Enter Continue   Esc Cancel", "Enter 继续   Esc 取消"),
                    ),
                    _ => unreachable!(),
                };
                let [prompt, field] =
                    Layout::vertical([Constraint::Length(lines), Constraint::Length(1)])
                        .areas(content);
                f.render_widget(Paragraph::new(label).wrap(Wrap { trim: true }), prompt);
                let prefix = &editor.text[..editor.cursor];
                let mut x = 0;
                let mut start = editor.cursor;
                for (i, c) in prefix.char_indices().rev() {
                    let w = Line::from(c.to_string()).width() as u16;
                    if x + w >= field.width {
                        break;
                    }
                    x += w;
                    start = i;
                }
                f.render_widget(
                    Paragraph::new(&editor.text[start..])
                        .bg(EDGE)
                        .fg(Color::White),
                    field,
                );
                f.set_cursor_position((field.x + x, field.y));
                hint
            }
            Dialog::Confirm(op, value) => {
                let warning = match op {
                    Op::Talk(a)=>a.warning(),
                    Op::Start => cost(),
                    Op::ApproveOrder | Op::ReleaseOrder => tr("Remove this task lock? Existing scheduling can start paid work.","解除此工单的限制？现有调度授权可能启动付费任务。"),
                    Op::Answer | Op::Rework => tr("Send this response? Work may resume and incur charges.","发送这条答复？可能恢复执行并计费。"),
                    Op::Stop => tr("Current tasks can finish.","当前任务仍会收尾。"),
                    Op::Join(_) => tr("Use this signed-in client to set up a leader and a member?","使用此已登录的客户端组建团队？"),
                    Op::Add => tr("New or empty folders get an initial Git commit. Only committed files are imported.","新建或空目录会创建首次 Git 提交。已有仓库只导入已提交的文件。"),
                    Op::Approve => tr("Apply the reviewed operation? This can start billable work.","确认应用已核对的提案？可能触发付费执行。"),
                    Op::Reject => tr("Reject this proposal? This decision is final.","拒绝此提案？决定后无法反向操作。"),
                    Op::Send | Op::Reply => tr("Send to the resident leader? This may wake the AI client.","发送给常驻负责人？可能唤醒 AI 客户端。"),
                    Op::Promote => tr("Accept this goal and advance the MPA project version? No external delivery or merge is authorized.", "确认验收目标并推进 MPA 正式版本？本次不授权对外交付或合并。"),
                    Op::Accept => tr("Accept this delivery without merging code?","确认验收本次交付？不会合并代码。"),
                    Op::AcceptText => tr("Accept this text result? No merge or release. Authorized follow-up tasks may run and incur charges.","确认验收这份文字成果？不会合并或发布。已授权的后续任务可能启动并计费。"),
                    _ if self.data["board"]["automatic"]==true => cost(),
                    _ => tr("Check the workspace before retrying.","重试前请检查工作区。"),
                };
                let preview = if matches!(
                    op,
                    Op::Approve | Op::Reject | Op::ApproveOrder | Op::ReleaseOrder
                ) {
                    &self.rows[self.selected].detail
                } else {
                    value
                };
                let preview = if *op == Op::New {
                    let hint = if self.staffing_supported() && self.data["board"]["enabled"] == true
                    {
                        scope::hint()
                    } else {
                        ""
                    };
                    let charge = if self.data["board"]["automatic"] == true {
                        cost()
                    } else {
                        ""
                    };
                    format!(
                        "{} · {value}\n{}\n{hint}\n{charge}",
                        self.project,
                        scope::description(&json!([]), value)
                    )
                } else if matches!(
                    op,
                    Op::SubmitAction
                        | Op::Assist(_)
                        | Op::ApplyProposal
                        | Op::Coordinate
                        | Op::BriefingApply
                        | Op::Scope(..)
                        | Op::Direct(_)
                        | Op::Personal(_)
                        | Op::Inquiry(_)
                ) {
                    value.clone()
                } else if let Op::Talk(a) = op {
                    format!("{warning}\n\n{}", self.review_text(*a, value))
                } else if *op == Op::Start {
                    let queued = items(&self.data["board"]["orders"])
                        .iter()
                        .filter(|o| o["state"] == "READY")
                        .count();
                    format!(
                        "{warning}\n{} · {queued} {}",
                        self.project,
                        tr(
                            "ready. Applies to the entire project queue.",
                            "张已就绪。影响整个项目队列。"
                        )
                    )
                } else if let Op::Join(h) = op {
                    format!(
                        "{warning}\n\n{}",
                        models::team_preview(&self.data["board"], h.as_str())
                    )
                } else if *op == Op::AcceptText {
                    match self.displayed_text_order(value) {
                        Ok(order) => {
                            let raw = text(&order["result"]);
                            let shown = text_acceptance::printable(raw);
                            let heading = if shown == raw {
                                tr("Submitted text · C Copy text", "交付原文 · 按 C 复制原文")
                            } else {
                                tr(
                                    "Submitted text · Hidden controls omitted · Copy blocked",
                                    "交付内容 · 已隐藏控制字符，无法复制原文",
                                )
                            };
                            let context = order_detail(&self.data["board"], order, false);
                            format!(
                                "{warning}\n{} · {}\n\n{heading}\n{shown}\n\n── {} ──\n{}",
                                visible(&self.project),
                                visible(text(&order["id"])),
                                tr("Review details", "验收依据"),
                                visible(&context)
                            )
                        }
                        Err(message) => message,
                    }
                } else if *op == Op::Promote {
                    let auto = if self.data["board"]["automatic"] == true {
                        tr(
                            "\nAuto-run is on. Follow-up tasks may incur charges.",
                            "\n自动执行已开启，后续任务可能产生费用。",
                        )
                    } else {
                        ""
                    };
                    format!(
                        "{warning}{auto}\n\n{} {value:?}\n\n{}",
                        tr("Review note", "验收意见"),
                        self.rows[self.selected].detail
                    )
                } else {
                    format!(
                        "{}  {}\n\n{warning}\n\n{preview}",
                        self.project, self.rows[self.selected].id
                    )
                };
                let long = message(f, preview);
                if *op == Op::AcceptText {
                    if self.text_rework_available(value) {
                        tr(
                            "Y Accept  E Note  R Rework  Esc Chat",
                            "Y 验收  E 写意见  R 退回修改  Esc 回对话",
                        )
                    } else if long {
                        tr("Y Accept  E Note  ↑↓  Esc", "Y 验收 E 写意见 ↑↓ Esc")
                    } else {
                        tr("Y Accept  E Note  Esc", "Y 验收  E 写意见  Esc 取消")
                    }
                } else if long {
                    tr(
                        "↑↓ Scroll   Y Confirm   Esc Cancel",
                        "↑↓ 滚动   Y 确认   Esc 取消",
                    )
                } else {
                    tr("Y Confirm   N / Esc Cancel", "Y 确认   N / Esc 取消")
                }
            }
            Dialog::Briefing(body) | Dialog::Coordination(body) => {
                message(f, body.clone());
                tr(
                    "Enter Actions  ↑↓ Read  Esc Later",
                    "Enter 办理  ↑↓ 阅读  Esc 稍后",
                )
            }
            Dialog::RecheckingHandoff(_) => {
                message(f, tr("Rechecking review", "正在重新核对验收版本").into());
                tr("Esc Close", "Esc 关闭")
            }
            Dialog::Notice(body) | Dialog::Receipt(body) => {
                if message(f, body.clone()) {
                    tr("↑↓ Scroll   Esc Close", "↑↓ 滚动   Esc 关闭")
                } else {
                    tr("Enter / Esc Close", "Enter / Esc 关闭")
                }
            }
        };
        let hint = if self.modern() && footer.width < 40 {
            match dialog {
                Dialog::Confirm(Op::AcceptText, value) if self.text_rework_available(value) => {
                    tr("Y Accept E Note R Fix Esc", "Y 验收 E 写意见 R 退回 Esc")
                }
                Dialog::Confirm(Op::AcceptText, _) => {
                    tr("Y Accept E Note Esc", "Y 验收 E 写意见 Esc")
                }
                Dialog::Confirm(..) => tr("↑↓ Read  Y Yes  Esc No", "↑↓ 阅读 Y 确认 Esc 取消"),
                Dialog::Pick(..) => tr("↑↓ Pick  Enter  Esc Back", "↑↓ 选择 Enter Esc 取消"),
                Dialog::Action(..) | Dialog::Meeting(..) | Dialog::Targets(..) => {
                    tr("Enter Next ↑ Back Esc", "Enter 继续 ↑ 返回 Esc")
                }
                Dialog::Write(..) => tr("Enter Next  Esc Cancel", "Enter 下一步 Esc 取消"),
                Dialog::Briefing(..) | Dialog::Coordination(..) => {
                    tr("Enter Act ↑↓ Esc Later", "Enter 办理 ↑↓ Esc 稍后")
                }
                Dialog::RecheckingHandoff(_) => hint,
                Dialog::Notice(..) | Dialog::Receipt(..) => {
                    tr("↑↓ Read  Esc Close", "↑↓ 阅读 Esc 关闭")
                }
            }
        } else {
            hint
        };
        if let Dialog::Confirm(op, value) = dialog {
            if *op == Op::AcceptText {
                self.pointer.button(
                    footer,
                    hint,
                    tr("E Note", "E 写意见"),
                    pointer::Target::ReviewNote(value.clone()),
                );
                self.pointer.button(
                    footer,
                    hint,
                    if footer.width < 40 {
                        tr("R Fix", "R 退回")
                    } else {
                        tr("R Rework", "R 退回修改")
                    },
                    pointer::Target::ReviewChanges(value.clone()),
                );
            }
            for label in [
                tr("Y Confirm", "Y 确认"),
                tr("Y Yes", "Y 确认"),
                tr("Y Accept", "Y 验收"),
            ] {
                self.pointer.button(
                    footer,
                    hint,
                    label,
                    pointer::Target::Confirm(*op, value.clone()),
                );
            }
        } else {
            self.pointer
                .button(footer, hint, "Enter", pointer::Target::Next)
        }
        if let Some((prefix, _)) = hint.split_once("Esc") {
            self.pointer.add(
                Rect::new(
                    footer.x + Line::from(prefix).width() as u16,
                    footer.y,
                    footer
                        .width
                        .saturating_sub(Line::from(prefix).width() as u16),
                    1,
                ),
                pointer::Target::Close,
            )
        }
        f.render_widget(Line::from(hint).fg(ACCENT), footer);
        scroll
    }
}

fn search_line(f: &mut Frame, area: Rect, editor: &Editor) {
    use unicode_segmentation::UnicodeSegmentation;
    let mut x = 2;
    let mut start = editor.cursor;
    for (i, g) in editor.text[..editor.cursor].grapheme_indices(true).rev() {
        let w = Line::from(g).width() as u16;
        if x + w >= area.width {
            break;
        }
        x += w;
        start = i;
    }
    f.render_widget(
        Line::from(format!("/ {}", &editor.text[start..]))
            .fg(ACCENT)
            .bold(),
        area,
    );
    f.set_cursor_position((area.x + x, area.y));
}
