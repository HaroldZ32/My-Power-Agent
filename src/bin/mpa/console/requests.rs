//! Only a server-issued, versioned request can open this dialog. Keyboard,
//! pasted input and pointer activation have separate paths.
use super::*;
mod plans;
use agent_channel::theme::{ACCENT, GOLD, INK, MUTED};
pub(super) use plans::receipt;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use std::collections::BTreeSet;

pub(super) struct Panel {
    pub request: Value,
    pub selection: Option<usize>,
    pub picked: BTreeSet<usize>,
    pub custom: Option<Editor>,
    pub scroll: u16,
    pub area: Rect,
    pub choices: Rect,
    pub offset: usize,
    pub footer: Rect,
}

pub(super) fn topic(s: &str) -> &str {
    match s {
        "candidates" => tr("Available people and current load", "可调入人选和当前负载"),
        "team_names" => tr("Names and roles", "成员姓名和职位"),
        "team_leader" => tr("Leader name and role", "负责人姓名和职位"),
        "team_members" => tr("Member count", "成员人数"),
        "team_count" => tr("Team size", "团队人数"),
        "team_load" => tr("Names, roles and workload", "姓名、职位和工作负载"),
        "progress" => tr("Progress and task summaries", "项目进度和工单摘要"),
        "attention" => tr("Blockers and task summaries", "阻塞情况和工单摘要"),
        "decisions" => tr("Pending decisions", "待决事项"),
        "groups" => tr("Groups and task counts", "小组和任务数"),
        "projects" => tr("Project names and status", "项目名称和状态"),
        "people" => tr(
            "Directory, roles and availability",
            "人员姓名、职位与可调入情况",
        ),
        "models" => tr("Model profiles and effort levels", "可用模型实例和档位"),
        _ => s,
    }
}

pub(super) fn title(r: &Value) -> String {
    match text(&r["kind"]) {
        "plan" => format!(
            "{} · {} · v{}",
            tr("Review", "方案核对"),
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

impl Panel {
    pub fn new(request: Value) -> Self {
        Self {
            request,
            selection: None,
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
            if self.executing() {
                return vec![
                    tr("Resume remaining steps", "续办未完成部分").into(),
                    tr("Stop remaining steps", "停止后续步骤").into(),
                ];
            }
            return vec![
                tr("Approve this revision only", "仅批准本版").into(),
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
            options.push(tr("Deny", "拒绝").into());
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
        let mut req = json!({"action":"personal.decide","id":self.request["id"],"revision":self.request["revision"],"decision":choice});
        if choice == "edit" {
            req["text"] = json!(self.custom.as_ref().map(|e| e.text.trim()))
        }
        if choice == "answer" {
            req["choices"] = json!(self.picked.iter().map(|i| i + 1).collect::<Vec<_>>());
            if let Some(editor) = &self.custom {
                req["text"] = json!(editor.text.trim())
            }
        }
        (Op::Personal(personal::Operation::Decide), req.to_string())
    }

    pub fn paste(&mut self, value: &str) {
        if let Some(editor) = &mut self.custom {
            editor.insert(value)
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if let Some(e) = &mut self.custom {
            match key.code {
                Esc => self.custom = None,
                Enter if !e.text.trim().is_empty() => {
                    return Some(self.send(if self.plan() { "edit" } else { "answer" }))
                }
                code if !key.modifiers.contains(KeyModifiers::CONTROL) => e.edit(code),
                _ => {}
            }
            return None;
        }
        let options = self.options();
        let len = options.len();
        match key.code {
            Esc => return Some(self.send("defer")),
            Char('x' | 'X') => return Some(self.send("cancel")),
            Char('n' | 'N') if self.permission() || self.plan() && !self.executing() => {
                return Some(self.send("deny"))
            }
            PageUp => self.scroll = self.scroll.saturating_sub(2),
            PageDown => self.scroll = self.scroll.saturating_add(2),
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
            Enter => {
                let index = self.selection?;
                if self.plan() {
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
                    let choice = if index == 0 {
                        "once"
                    } else if index + 1 == len {
                        "deny"
                    } else {
                        "session"
                    };
                    return Some(self.send(choice));
                }
                if self.custom_allowed() && index + 1 == len {
                    self.custom = Some(Editor::default());
                } else {
                    if self.picked.is_empty() {
                        self.picked.insert(index);
                    }
                    return Some(self.send("answer"));
                }
            }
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

    pub fn draw(&mut self, f: &mut Frame) {
        let screen = f.area();
        if screen.width < 32 || screen.height < 12 {
            return;
        }
        let width = (screen.width - 2).min(88);
        let height = (screen.height - 2).min(24);
        self.area = Rect::new(
            (screen.width - width) / 2,
            (screen.height - height) / 2,
            width,
            height,
        );
        let r = &self.request;
        let caption = if self.plan() {
            tr("Review plan", "方案核对")
        } else if self.permission() {
            tr("Read permission", "读取许可")
        } else {
            tr("Question", "提问")
        };
        let title = format!(
            " {caption} · {} #{} · v{} ",
            view::visible(text(&r["name"])),
            text(&r["requester"]["id"]),
            r["revision"]
        );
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
        self.choices = options;
        self.footer = footer;
        let cost = tr(
            "Reply resumes one model turn · charges may apply",
            "提交后续办一轮模型对话，可能计费",
        );
        let body = if self.plan() {
            plans::review(r)
        } else if self.permission() {
            format!("{}  {}\n{} · {} · {}\n{}\n{cost}",
                view::visible(text(&r["resource"]["project"])),topic(text(&r["resource"]["view"])),
                text(&r["tool"]),text(&r["model"]["harness"]),r["model"]["model"].as_str().unwrap_or(tr("default","默认")),
                tr("For this question only. Up to 24 rows per read. No writes or runs. /revoke ends session access.",
                "供回答当前问题，每次最多 24 条。无写入或工程运行。/revoke 撤销会话许可。"))
        } else {
            format!(
                "{}\n{cost} · {}",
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
        }
        let tip = if max > 0 {
            tr("PgUp/PgDn · Scroll", "PgUp/PgDn 滚动详情")
        } else if self.multiple() {
            tr("Space / number · Select several", "空格或数字选择多项")
        } else {
            tr("↑↓ / number · Select", "方向键或数字选择")
        };
        f.render_widget(Line::from(tip).fg(MUTED), hint);
        f.render_widget(
            Line::from(if self.custom.is_some() {
                tr("Enter Send   Esc Back", "Enter 提交   Esc 返回")
            } else {
                tr(
                    "Enter OK   Esc Later   X Cancel",
                    "Enter 确定  Esc 稍后  X 取消",
                )
            })
            .fg(GOLD),
            footer,
        );
    }
}
