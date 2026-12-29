//! Only a server-issued, versioned request can open this dialog. Keyboard,
//! pasted input and pointer activation have separate paths.
use super::*;
mod plans;
mod workplace;
use agent_channel::theme::{ACCENT, GOLD, INK, MUTED};
pub(super) use plans::{receipt, recorded_plan};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use std::collections::BTreeSet;
pub(super) use workplace::Subject;

pub(super) struct Panel {
    subject: Option<Subject>,
    pub request: Value,
    pub selection: Option<usize>,
    needs_selection: bool,
    pub picked: BTreeSet<usize>,
    pub custom: Option<Editor>,
    pub scroll: u16,
    pub area: Rect,
    pub choices: Rect,
    pub offset: usize,
    pub footer: Rect,
}

pub(super) fn order_line(o: &Value) -> String {
    let project = view::visible(text(&o["project"]));
    let id = view::visible(text(&o["order_id"]));
    let state = view::visible(text(&o["status"]));
    let version = &o["version"];
    let mut line = format!("{project} · {id} v{version} · {state}");
    if let Some(owner) = o["owner"].as_str().filter(|s| !s.is_empty()) {
        line.push_str(&format!(" · #{}", view::visible(owner)));
    }
    line
}

pub(super) fn order_update(o: &Value, summarized: bool) -> String {
    let title = match text(&o["status"]) {
        "unavailable" => return tr("Report unavailable", "报告已不可用").into(),
        "accepted" => tr("Accepted", "已验收"),
        "cancelled" => tr("Cancelled", "已撤销"),
        "superseded" => tr("Replaced by a newer revision", "已有新修订"),
        "current" => match text(&o["kind"]) {
            "root_submitted" => tr("Submitted · awaiting acceptance", "已提交 · 待验收"),
            "root_failed" => tr("Failed · review needed", "执行失败 · 需核对"),
            "root_reconcile" => tr("Check the original receipt", "请核对原回执"),
            "root_scope" => tr("Review the requested write scope", "请核对写入范围"),
            _ => tr("Your answer is needed", "需要你答复"),
        },
        _ => return format!("{} · {}", tr("Order update", "工单有变化"), order_line(o)),
    };
    let mut line = format!(
        "{} · {} · {} v{}",
        title,
        view::visible(text(&o["project"])),
        view::visible(text(&o["order_id"])),
        o["revision"]
    );
    if o["status"] != "current" {
        if o["status"] == "accepted" && o["kind"] == "root_submitted" {
            line.push_str(tr(
                " · See /tasks for the record",
                " · 在 /tasks 查看工单记录",
            ));
        }
        return line;
    }
    if let Some(target) = o["target"].as_str().filter(|id| *id != o["order_id"]) {
        line.push_str(&format!(" · {}", view::visible(target)));
    }
    if o["kind"] == "root_reconcile" {
        line.push_str(&format!(
            "\n{} · {}",
            tr("Original Run", "原始 Run"),
            view::visible(text(&o["object"]))
        ));
    } else if o["kind"] == "root_scope" {
        let bounds = &o["scope_change"];
        if let (Some(previous), Some(requested)) = (
            bounds["previous_count"].as_u64(),
            bounds["requested_count"].as_u64(),
        ) {
            line.push_str(&format!(
                "\n{} · {previous} → {requested}",
                tr("Writable paths", "可写路径数")
            ));
            if bounds["extends_goal"] == true {
                line.push_str(tr(" · Extends the goal scope", " · 超出原目标范围"));
            }
        }
    }
    for key in ["outcome", "question", "evidence", "failure"] {
        // A completed summary sits immediately below the receipt. Keep
        // the original evidence in the review and as the offline fallback.
        if key == "evidence" && o["kind"] == "root_submitted" && summarized {
            continue;
        }
        if let Some(value) = o[key].as_str().filter(|v| !v.is_empty()) {
            line.push('\n');
            line.push_str(&view::visible(value));
        }
    }
    if o["options"]["multiple"] == true {
        line.push_str(tr("\nMultiple selections allowed", "\n可多选"));
    }
    for (i, option) in o["options"]["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        line.push_str(&format!("\n{}. {}", i + 1, view::visible(text(option))));
        if o["options"]["recommended"].as_u64() == Some((i + 1) as u64) {
            line.push_str(tr(" · Recommended", " · 建议"));
        }
    }
    if o["kind"] == "root_question" {
        line.push_str(tr(
            "\n/answer  Reply to this order",
            "\n/answer  答复这条工单",
        ));
    }
    line
}

pub(super) fn topic(s: &str) -> &str {
    match s {
        "deliveries" => tr("Delivery IDs, revisions and states", "交付编号、版本与状态"),
        "grants" => tr("Legacy activity", "历史活动"),
        "delegations" => tr(
            "Staffing recommendations, shortages and proposed members",
            "项目补员建议、缺人请求与总经理推荐人选",
        ),
        "residents" => tr(
            "Resident agents, assigned projects and live process states",
            "常驻人员、所在工程与运行进程状态",
        ),
        "versions" => tr(
            "Formal promoted snapshot revisions and restore history",
            "正式快照版本与恢复历史",
        ),
        "git_operations" => tr(
            "Project Git branch operations and reconciliation states",
            "项目 Git 分支操作与核对状态",
        ),
        "relations" => tr("Active project links and permissions", "有效项目关系与权限"),
        "issues" => tr(
            "Visible cross-project issues and evidence",
            "本侧可见的跨项目问题与证据",
        ),
        "issue_history" => tr("Visible issue history", "本侧可见的问题历史"),
        "project_knowledge" => tr(
            "Project knowledge, review evidence and exports",
            "项目知识、审核证据与获准公开字段",
        ),
        "coordination" => tr(
            "Competing projects, names, priorities and order states",
            "跨项目争用人、项目、优先级与工单状态",
        ),
        "candidates" => tr("Available people and current load", "可调入人选和当前负载"),
        "team_names" => tr("Names and roles", "成员姓名和职位"),
        "team_leader" => tr("Leader name and role", "负责人姓名和职位"),
        "team_members" => tr("Member count", "成员人数"),
        "team_count" => tr("Team size", "团队人数"),
        "team_load" => tr("Names, roles and workload", "姓名、职位和工作负载"),
        "progress" => tr("Progress and task summaries", "项目进度和工单摘要"),
        "reports" => tr("Submitted work reports and authors", "已提交工作报告和作者"),
        "attention" => tr(
            "Blockers, failure receipts and tasks",
            "阻塞、故障回执和工单摘要",
        ),
        "decisions" => tr("Pending decisions", "待决事项"),
        "meetings" => tr(
            "Current meeting questions and options",
            "在议会议问题和候选项",
        ),
        "tracking" => tr(
            "Project briefing settings, subscriptions and shared reminders",
            "本项目简报设置、订阅及共享跟踪事项",
        ),
        "briefing" => tr(
            "Orders in the project's latest briefing",
            "本项目最近上线简报中的工单",
        ),
        "groups" => tr("Groups and task counts", "小组和任务数"),
        "projects" => tr("Project names and status", "项目名称和状态"),
        "people" => tr(
            "Directory, roles and availability",
            "人员姓名、职位与可调入情况",
        ),
        "models" => tr("Model profiles and effort levels", "可用模型实例和档位"),
        "staff_config" => tr(
            "Appointment and chat model settings",
            "任职与个人对话模型配置",
        ),
        _ => s,
    }
}

// The durable consultation is inspectable with Ctrl+O. It is already
// executing, so its presence in the request list is not a user decision.
pub(in crate::console) fn consulting_manager(r: &Value) -> bool {
    r["kind"] == "plan"
        && r["state"] == "executing"
        && r["decision"]["decision"] == "manager_advice"
}

pub(in crate::console) fn progress_label(r: &Value) -> Option<&str> {
    if consulting_manager(r) {
        Some(tr("In progress", "办理中"))
    } else {
        r["unified_state"].as_str().map(unified_state_label)
    }
}

pub(in crate::console) fn category_label(r: &Value) -> &'static str {
    if consulting_manager(r) {
        return tr("Manager consultation", "总经理咨询");
    }
    match text(&r["category"]) {
        "read_permission" => tr("Read permission", "读取许可"),
        "user_choice" => tr("User choice", "自选"),
        "clarification" => tr("Clarification", "澄清"),
        "work_release" => tr("Work release", "业务放行"),
        "executed_operation" => tr("Executed operation", "已执行操作"),
        "unapproved_plan" => tr("Unapproved plan", "未批方案"),
        _ => match text(&r["kind"]) {
            "permission" => tr("Read permission", "读取许可"),
            "plan" if r["state"] == "done" => tr("Executed operation", "已执行操作"),
            "plan" => tr("Unapproved plan", "未批方案"),
            _ if r["choice_options"].is_array() || r["objects"].is_array() => {
                tr("User choice", "自选")
            }
            _ => tr("Clarification", "澄清"),
        },
    }
}

pub(in crate::console) fn unified_state_label(code: &str) -> &str {
    match code {
        "unsubmitted" => tr("Unsubmitted", "未提交"),
        "pending" => tr("Pending approval", "待批"),
        "denied" => tr("Declined", "已拒绝"),
        "withdrawn" => tr("Withdrawn", "已撤回"),
        "invalidated" => tr("Invalidated", "已失效"),
        "completed" => tr("Completed", "已完成"),
        "partially_completed" => tr("Partially completed", "部分完成"),
        "reconcile_required" => tr("Awaiting verification", "结果待核对"),
        _ => code,
    }
}

pub(super) fn title(r: &Value) -> String {
    match text(&r["kind"]) {
        "plan" => format!(
            "{} · {} · {} · v{}",
            if consulting_manager(r) {
                tr("Consulting manager", "总经理拟案中")
            } else {
                tr("Review", "方案核对")
            },
            plans::proposer(r),
            view::visible(text(&r["original"])),
            r["revision"]
        ),
        "permission" => format!(
            "{} · {} {}",
            tr("Read permission", "读取许可"),
            view::visible(text(&r["resource"]["project"])),
            topic(text(&r["resource"]["view"]))
        ),
        _ => format!(
            "{} · {}",
            tr("Question", "提问"),
            view::visible(text(&r["question"]))
        ),
    }
}

fn read_scope(r: &Value) -> String {
    let name = text(&r["resource"]["view"]);
    let filters = &r["read_filters"];
    let mut lines = vec![topic(name).to_owned()];
    if name == "project_knowledge" && filters.is_object() {
        if let Some(link) = filters["relation"].as_str() {
            lines.push(format!(
                "{} {}",
                tr("Published fields through relation", "仅限关系已发布字段"),
                view::visible(link)
            ));
        } else if filters["object_id"].is_string() {
            lines.push(
                tr(
                    "Local revision history, including drafts",
                    "本项目全部版本历史，含草稿",
                )
                .into(),
            );
        } else {
            lines.push(format!(
                "{} {}",
                tr("Local knowledge state", "本项目知识状态"),
                view::visible(filters["knowledge_state"].as_str().unwrap_or("ACTIVE"))
            ));
        }
    }
    for (key, title) in [
        ("object_id", tr("Object", "对象")),
        ("query", tr("Search", "检索")),
    ] {
        if let Some(value) = filters[key].as_str() {
            lines.push(format!("{title}  {}", view::visible(value)));
        }
    }
    let limit = match name {
        "coordination" => tr("This read only · up to 24 orders across projects. No writes, contact or runs.",
            "仅本次 · 跨项目读取最多 24 项，不写入、不联系成员、不开工。").to_owned(),
        "reports" => tr("This read only. Up to 3 shared reports, 768 characters each. Excludes private chats. No writes or runs.",
            "仅本次 · 最多 3 份共享工单报告，每份最多 768 字。私聊不在范围内，不写入、不开工。").to_owned(),
        _ if r["session_allowed"] == false => crate::language::msg!(
            "One read only. Up to {} rows. No writes or runs.", "仅本次读取，最多 {} 条。无写入或工程运行。", r["max_items"]),
        _ if r["max_items"] == 3 => tr("For this question only. Up to 3 meetings per read. No writes or runs. /revoke ends session access.",
            "供回答当前问题，每次最多 3 场。无写入或工程运行。/revoke 撤销会话许可。").to_owned(),
        _ => tr("For this question only. Up to 24 rows per read. No writes or runs. /revoke ends session access.",
            "供回答当前问题，每次最多 24 条。无写入或工程运行。/revoke 撤销会话许可。").to_owned(),
    };
    lines.push(limit);
    lines.join("\n")
}

impl Panel {
    pub fn new(request: Value) -> Self {
        Self {
            request,
            subject: None,
            selection: None,
            needs_selection: false,
            picked: BTreeSet::new(),
            custom: None,
            scroll: 0,
            area: Rect::default(),
            choices: Rect::default(),
            offset: 0,
            footer: Rect::default(),
        }
    }

    fn plan(&self) -> bool {
        self.request["kind"] == "plan"
    }
    fn executing(&self) -> bool {
        self.request["state"] == "executing"
    }
    fn permission(&self) -> bool {
        self.request["kind"] == "permission"
    }
    fn custom_allowed(&self) -> bool {
        !self.executing() && !self.permission() && self.request["allow_text"] != false
    }
    fn multiple(&self) -> bool {
        self.request["multiple"] == true
    }

    fn options(&self) -> Vec<String> {
        if self.plan() {
            if consulting_manager(&self.request) {
                return vec![
                    tr("Continue in background", "继续在后台咨询").into(),
                    tr("Stop consultation", "中断咨询").into(),
                ];
            }
            if self.executing() {
                return vec![
                    tr("Resume remaining steps", "续办未完成部分").into(),
                    tr("Stop remaining steps", "停止后续步骤").into(),
                ];
            }
            return vec![
                if self.request["effect"]["share_project"] == true {
                    tr(
                        "Approve and share this text with the project",
                        "批准本版并将所列内容共享到项目",
                    )
                } else {
                    tr("Approve this revision only", "仅批准本版")
                }
                .into(),
                tr("Revise", "修改方案").into(),
                tr("Decline", "拒绝").into(),
            ];
        }
        if self.permission() {
            let mut options = vec![tr("Allow once", "允许一次").to_owned()];
            if self.request["session_allowed"] == true {
                options.push(
                    tr(
                        "Same scope this session · 15 min",
                        "本会话同范围允许 · 15 分钟",
                    )
                    .into(),
                );
            }
            let deny = if self.request["tool"] == "chat_lookup" {
                tr("Deny this scope for this session", "本会话拒绝同范围读取")
            } else {
                tr("Deny", "拒绝")
            };
            options.push(deny.into());
            options
        } else {
            let mut options: Vec<_> = items(&self.request["choices"])
                .iter()
                .map(|s| view::visible(text(s)))
                .collect();
            if self.custom_allowed() {
                options.push(tr("Enter my own answer", "自填答案").into());
            }
            options
        }
    }

    fn send(&self, choice: &str) -> (Op, String) {
        if choice == "defer" && self.subject.is_none() && consulting_manager(&self.request) {
            return (
                Op::Personal(personal::Operation::CloseProgress),
                String::new(),
            );
        }
        let mut req = json!({"action":"personal.decide","id":self.request["id"],"revision":self.request["revision"],"decision":choice});
        if choice == "approve" && self.request["envelope"].is_object() {
            req["review_id"] = self.request["review_id"].clone();
        }
        if choice == "approve" && self.request["effect"]["share_project"] == true {
            req["share_project"] = json!(true);
        }
        if choice == "edit" {
            req["text"] = json!(self.custom.as_ref().map(|e| e.text.trim()))
        }
        if choice == "answer" {
            req["choices"] = json!(self.picked.iter().map(|i| i + 1).collect::<Vec<_>>());
            if let Some(editor) = &self.custom {
                req["text"] = json!(editor.text.trim())
            }
        }
        if let Some(subject) = self.subject {
            return (Op::Respond(subject), req.to_string());
        }
        (Op::Personal(personal::Operation::Decide), req.to_string())
    }

    pub fn paste(&mut self, value: &str) {
        if let Some(editor) = &mut self.custom {
            editor.insert(value)
        }
    }

    pub fn activate(&mut self, target: pointer::Target) -> Option<(Op, String)> {
        use pointer::Target;
        match target {
            Target::Choice(index) if self.custom.is_none() && index < self.options().len() => {
                self.selection = Some(index);
                if self.multiple() {
                    self.toggle()
                }
                if self.plan() && !self.executing() && index == 1
                    || !self.plan()
                        && self.custom_allowed()
                        && index == items(&self.request["choices"]).len()
                {
                    self.custom = Some(Editor::default())
                }
                None
            }
            Target::Submit => self.commit_choice(),
            Target::Later if self.custom.is_some() => {
                self.custom = None;
                None
            }
            Target::Later => Some(self.send("defer")),
            Target::Cancel => Some(self.send("cancel")),
            _ => None,
        }
    }

    fn commit_choice(&mut self) -> Option<(Op, String)> {
        if let Some(e) = &self.custom {
            return (!e.text.trim().is_empty())
                .then(|| self.send(if self.plan() { "edit" } else { "answer" }));
        }
        let Some(index) = self.selection else {
            self.needs_selection = true;
            return None;
        };
        let len = self.options().len();
        if self.plan() {
            if index == 0 && consulting_manager(&self.request) {
                return Some(self.send("defer"));
            }
            if index == 0 {
                return Some(self.send("approve"));
            }
            if self.executing() {
                return Some(self.send("cancel"));
            }
            if index == 1 {
                self.custom = Some(Editor::default());
                return None;
            }
            return Some(self.send("deny"));
        }
        if self.permission() {
            return Some(self.send(if index == 0 {
                "once"
            } else if index + 1 == len {
                "deny"
            } else {
                "session"
            }));
        }
        if self.custom_allowed() && index + 1 == len {
            self.custom = Some(Editor::default());
            return None;
        }
        if self.picked.is_empty() {
            if self.multiple() {
                return None;
            }
            self.picked.insert(index);
        }
        Some(self.send("answer"))
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if let Some(e) = &mut self.custom {
            match key.code {
                Esc => self.custom = None,
                Enter => return self.commit_choice(),
                code if !key.modifiers.contains(KeyModifiers::CONTROL) => e.edit(code),
                _ => {}
            }
            return None;
        }
        let options = self.options();
        let len = options.len();
        match key.code {
            Esc => return Some(self.send("defer")),
            Char('x' | 'X') if self.subject.is_none() => return Some(self.send("cancel")),
            Char('n' | 'N') if self.permission() || self.plan() && !self.executing() => {
                return Some(self.send("deny"))
            }
            PageUp => self.scroll = self.scroll.saturating_sub(2),
            PageDown => self.scroll = self.scroll.saturating_add(2),
            Home => self.scroll = 0,
            End => self.scroll = u16::MAX,
            Up | Left => self.selection = Some(self.selection.unwrap_or(len).saturating_sub(1)),
            Down | Right | Tab => {
                self.selection = Some(self.selection.map_or(0, |i| (i + 1) % len.max(1)))
            }
            Char('e' | 'E') if self.custom_allowed() => self.custom = Some(Editor::default()),
            Char(c @ '1'..='9') if c as usize - '0' as usize <= len => {
                self.selection = Some(c as usize - '1' as usize);
                if self.multiple() {
                    self.toggle()
                }
            }
            Char(' ') if self.multiple() => self.toggle(),
            Enter => return self.commit_choice(),
            _ => {}
        }
        None
    }

    fn toggle(&mut self) {
        if let Some(i) = self
            .selection
            .filter(|&n| n < items(&self.request["choices"]).len())
        {
            if !self.picked.insert(i) {
                self.picked.remove(&i);
            }
        }
    }

    pub fn draw(&mut self, f: &mut Frame, pointer: &pointer::Pointer) {
        let screen = f.area();
        if screen.width < 32 || screen.height < 12 {
            return;
        }
        let width = (screen.width - 2).min(88);
        let height = (screen.height - 2).min(if self.plan() { 42 } else { 24 });
        self.area = Rect::new(
            (screen.width - width) / 2,
            (screen.height - height) / 2,
            width,
            height,
        );
        let r = &self.request;
        let caption = if r["native"] == true && self.permission() {
            tr("Host permission", "宿主许可")
        } else if r["native"] == true {
            tr("Host question", "宿主提问")
        } else if consulting_manager(r) {
            tr("Consulting manager", "总经理拟案中")
        } else if self.plan() {
            tr("Review plan", "方案核对")
        } else if self.permission() {
            tr("Read permission", "读取许可")
        } else {
            tr("Question", "提问")
        };
        let proposer = if self.plan() {
            plans::proposer(r)
        } else {
            format!(
                "{} #{}",
                view::visible(text(&r["name"])),
                text(&r["requester"]["id"])
            )
        };
        let mut title = format!(" {caption} · {proposer} · v{} ", r["revision"]);
        // Keep the reviewed revision visible even when the full proposer
        // needs to wrap in the scrollable attribution below.
        if Line::from(title.as_str()).width() > usize::from(width - 2) {
            title = format!(" {caption} v{} · {proposer} ", r["revision"]);
        }
        let border = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(title.bold())
            .border_style(Style::new().fg(ACCENT))
            .bg(INK)
            .fg(ratatui::style::Color::White);
        let inner = border.inner(self.area);
        f.render_widget(Clear, self.area);
        f.render_widget(border, self.area);
        let choices = self.options();
        let n = if self.custom.is_some() {
            2
        } else {
            (choices.len() as u16)
                .min(inner.height.saturating_sub(4))
                .min(9)
        };
        let [content, options, hint, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(n),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        pointer.add(self.area, pointer::Target::Question);
        self.choices = options;
        self.footer = footer;
        let follow_up = tr("Reply to continue this conversation", "提交后继续本次对话");
        let body = if let Some(subject) = self.subject {
            format!(
                "{}\n{}",
                view::visible(text(&r["question"])),
                subject.impact()
            )
        } else if r["native"] == true {
            format!(
                "{} · {}\n{}\n{} {}",
                text(&r["model"]["harness"]),
                tr("This live session only", "仅当前在线会话"),
                view::visible(text(&r["question"])),
                if self.permission() {
                    tr(
                        "One call only. No standing permission.",
                        "只限本次调用，不授予长期权限。",
                    )
                } else {
                    tr("An answer grants no authority.", "回答不代表授权。")
                },
                tr(
                    "Expires on timeout or disconnect. No new model turn.",
                    "超时或宿主退出后失效，不另开模型会话。"
                )
            )
        } else if self.plan() {
            plans::review(r)
        } else if self.permission() {
            format!(
                "{}  {}\n{} · {} · {}\n{follow_up}",
                view::visible(text(&r["resource"]["project"])),
                read_scope(r),
                text(&r["tool"]),
                text(&r["model"]["harness"]),
                r["model"]["model"]
                    .as_str()
                    .unwrap_or(tr("default", "默认")),
            )
        } else {
            format!(
                "{} · {}\n{}\n{follow_up} · {}",
                category_label(r),
                unified_state_label(r["unified_state"].as_str().unwrap_or("pending")),
                view::visible(text(&r["question"])),
                tr("An answer grants no authority.", "回答不代表授权。")
            )
        };
        let paragraph = Paragraph::new(body).wrap(Wrap { trim: false });
        let max = paragraph
            .line_count(content.width)
            .saturating_sub(content.height as usize)
            .min(u16::MAX as usize) as u16;
        self.scroll = self.scroll.min(max);
        f.render_widget(paragraph.scroll((self.scroll, 0)), content);
        if let Some(editor) = &self.custom {
            f.render_widget(
                Paragraph::new(format!(
                    "{} › {}",
                    if self.plan() {
                        tr("Change", "修改")
                    } else {
                        tr("Answer", "自填")
                    },
                    view::visible(&editor.text)
                ))
                .fg(ACCENT)
                .wrap(Wrap { trim: false }),
                options,
            );
        } else {
            let rows = choices.iter().enumerate().map(|(i, choice)| {
                let mark = if self.multiple() {
                    if self.picked.contains(&i) {
                        "[✓] "
                    } else {
                        "[ ] "
                    }
                } else if self.selection == Some(i) {
                    "✓ "
                } else {
                    ""
                };
                let recommended = if r["recommended"] == i + 1 {
                    tr("★ ", "推荐 ")
                } else {
                    ""
                };
                ListItem::new(format!("{}  {mark}{recommended}{choice}", i + 1))
            });
            let mut state = ListState::default().with_selected(self.selection);
            f.render_stateful_widget(
                List::new(rows).highlight_style(Style::new().fg(INK).bg(ACCENT).bold()),
                options,
                &mut state,
            );
            self.offset = state.offset();
            for (pos, index) in (state.offset()..choices.len())
                .take(options.height as usize)
                .enumerate()
            {
                pointer.add(
                    Rect::new(options.x, options.y + pos as u16, options.width, 1),
                    pointer::Target::Choice(index),
                );
            }
        }
        let tip = if self.needs_selection && self.selection.is_none() && self.custom.is_none() {
            tr(
                "Select an option with ↑↓ or a number, then press Enter",
                "请先用方向键或数字选择，再按回车",
            )
        } else if max > 0 {
            tr("PgUp/PgDn · Scroll", "PgUp/PgDn 滚动详情")
        } else if self.multiple() {
            tr("Space / number · Select several", "空格或数字选择多项")
        } else {
            tr("↑↓ / number · Select", "方向键或数字选择")
        };
        f.render_widget(Line::from(tip).fg(MUTED), hint);
        let (confirm, later, cancel) = if self.custom.is_some() {
            (
                tr("Enter Send", "Enter 提交"),
                tr("Esc Back", "Esc 返回"),
                "",
            )
        } else if footer.width < 34 {
            (tr("OK", "确定"), tr("Later", "稍后"), tr("Cancel", "取消"))
        } else {
            (
                tr("Enter OK", "Enter 确定"),
                tr("Esc Later", "Esc 稍后"),
                tr("X Cancel", "X 取消"),
            )
        };
        let cancel = if self.subject.is_some() { "" } else { cancel };
        let label = format!("{confirm}   {later}   {cancel}");
        pointer.button(footer, &label, confirm, pointer::Target::Submit);
        pointer.button(footer, &label, later, pointer::Target::Later);
        if !cancel.is_empty() {
            pointer.button(footer, &label, cancel, pointer::Target::Cancel)
        }
        f.render_widget(Line::from(label).fg(GOLD), footer);
    }
}

#[test]
fn manager_progress_keeps_real_reviews_actionable() {
    let mut request = json!({"kind":"plan","state":"executing","unified_state":"pending",
        "decision":{"decision":"manager_advice"},"effect":{"action":"consult_manager","kind":"goal"}});
    assert!(consulting_manager(&request));
    assert_eq!(progress_label(&request), Some(tr("In progress", "办理中")));
    assert!(title(&request).contains(tr("Consulting manager", "总经理拟案中")));
    let mut panel = Panel::new(request.clone());
    assert!(panel.commit_choice().is_none());
    assert!(panel.needs_selection);
    panel.selection = Some(0);
    // Closing the read-only status surface can race the final callback.
    // It is not a new decision about an already completed request.
    for dismissal in [
        panel.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        panel.activate(pointer::Target::Later),
        panel.commit_choice(),
    ] {
        assert!(matches!(
            dismissal,
            Some((Op::Personal(personal::Operation::CloseProgress), _))
        ));
    }
    assert_eq!(
        panel.options()[0],
        tr("Continue in background", "继续在后台咨询")
    );
    panel.selection = Some(1);
    let Some((Op::Personal(personal::Operation::Decide), req)) = panel.commit_choice() else {
        panic!("an explicit cancellation must reach the manager");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&req).unwrap()["decision"],
        "cancel"
    );
    request["effect"]["manager"] = json!({"agent":"8730"});
    request["effect"]["target"] = json!({"project":"alpha"});
    let display = plans::review(&request);
    assert!(display.contains("#8730") && display.contains("alpha"));
    assert!(!display.contains(" /  ·"), "{display}");
    request["state"] = json!("pending");
    request["decision"] = Value::Null;
    assert!(!consulting_manager(&request));
    assert_eq!(
        progress_label(&request),
        Some(tr("Pending approval", "待批"))
    );
    assert_eq!(
        Panel::new(request).options()[0],
        tr("Approve this revision only", "仅批准本版")
    );
}

#[test]
fn only_a_completed_submission_summary_can_replace_inline_evidence() {
    let receipt = json!({"status":"current","kind":"root_submitted","revision":4,
        "order_id":"WO-1","project":"alpha","outcome":"Check the README","evidence":"tests passed"});
    assert!(order_update(&receipt, false).contains("tests passed"));
    let summary = order_update(&receipt, true);
    assert!(summary.contains("WO-1 v4") && summary.contains("Check the README"));
    assert!(!summary.contains("tests passed"));

    let mut accepted = receipt;
    accepted["status"] = json!("accepted");
    let archived = order_update(&accepted, false);
    assert!(archived.contains("WO-1 v4") && archived.contains("/tasks"));
    assert!(!archived.contains("tests passed") && !archived.contains("Check the README"));
    assert!(!archived.contains(tr("Submitted · awaiting acceptance", "已提交 · 待验收")));
}

#[test]
fn show_only_current_decision_details_and_the_original_run() {
    let mut receipt = json!({"status":"current","kind":"root_reconcile","object":"original-24",
        "order_id":"WO-1","revision":2,"project":"alpha"});
    assert!(order_update(&receipt, false).contains("original-24"));
    assert!(!order_update(&receipt, false).contains("/answer"));
    receipt["kind"] = json!("root_scope");
    receipt["scope_change"] = json!({"previous_count":1,"requested_count":3,"extends_goal":true});
    let scope = order_update(&receipt, false);
    assert!(!scope.contains("/answer"));
    assert!(
        scope.contains("1 → 3") && scope.contains(tr("Extends the goal scope", "超出原目标范围"))
    );
    receipt["kind"] = json!("root_question");
    receipt["options"] = json!({"multiple":true,"choices":["A","B"],"recommended":2});
    let choices = order_update(&receipt, true);
    assert!(choices.contains("/answer"));
    assert!(choices.contains(tr("Multiple selections allowed", "可多选")));
    assert!(choices.contains(tr("2. B · Recommended", "2. B · 建议")));
    receipt["status"] = json!("superseded");
    assert!(!order_update(&receipt, false).contains("2. B"));
    assert!(!order_update(&receipt, false).contains("/answer"));
    receipt["status"] = json!("unavailable");
    assert!(!order_update(&receipt, false).contains("alpha"));
    assert!(!order_update(&receipt, false).contains("/answer"));
}

#[test]
fn governance_permission_discloses_one_read_and_exact_knowledge_scope() {
    let mut req = json!({"resource":{"view":"project_knowledge"},"max_items":6,
        "session_allowed":false,"read_filters":{"relation":"R-link","object_id":"K-id","query":"gate"}});
    let export = read_scope(&req);
    for part in ["6", "R-link", "K-id", "gate"] {
        assert!(export.contains(part));
    }
    assert!(!export.contains("/revoke"));
    assert!(!export.contains("24"));
    req["read_filters"] = json!({"object_id":"K-id"});
    let history = read_scope(&req);
    assert!(history.contains("drafts") || history.contains("草稿"));
    req["read_filters"] = json!({"knowledge_state":"PENDING"});
    assert!(read_scope(&req).contains("PENDING"));
    req["read_filters"] = json!({});
    assert!(read_scope(&req).contains("ACTIVE"));
}
