//! Keep the original console snapshot intact, including cross-project drafts.
//! Opening a room only swaps views once the current instance has been checked.
use super::*;
use ratatui::{
    layout::{Constraint, Layout},
    style::Stylize,
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};

pub(in crate::console) struct Conference {
    origin: Box<App>,
    pub(in crate::console::conversation) filter: String,
    search: Option<Editor>,
}

impl App {
    pub(in crate::console) fn earlier_mut(&mut self) -> Option<&mut App> {
        self.nav
            .origin
            .as_deref_mut()
            .or_else(|| self.conference.as_mut().map(|room| room.origin.as_mut()))
    }

    pub(in crate::console) fn earlier(&self) -> Option<&App> {
        self.nav
            .origin
            .as_deref()
            .or_else(|| self.conference.as_ref().map(|room| room.origin.as_ref()))
    }

    pub(in crate::console) fn current_meeting(&self, requested: &str) -> Result<usize> {
        let mut id = requested;
        let rows = &self.room.meetings.cards;
        // Even a corrupt redirect cycle cannot keep the UI waiting.
        for _ in 0..rows.len() {
            let Some(index) = rows.iter().position(|m| m["meeting_id"] == id) else {
                break;
            };
            match rows[index]["redirect"].as_str() {
                Some(next) => id = next,
                None => return Ok(index),
            }
        }
        Err(tr(
            "Meeting unavailable. Refresh first.",
            "会议不可用，请刷新后重试。",
        )
        .into())
    }

    pub(super) async fn enter_conference(
        &mut self,
        client: &AdminClient,
        action: Meet,
    ) -> Result<()> {
        let mut project = self.project.clone();
        let mut instance = self.data["board"]["instance"].clone();
        let mut id = None;
        let mut order = None;
        match action {
            Meet::Locate => {
                let m = self
                    .selected_source()
                    .or_else(|| self.selected_card().ok())
                    .ok_or("missing invitation")?;
                id = Some(
                    m["body"]["meeting_id"]
                        .as_str()
                        .or_else(|| m["matter_id"].as_str())
                        .or_else(|| m["redirect"].as_str())
                        .ok_or("missing meeting")?
                        .to_owned(),
                );
                instance = m["instance"].clone();
                project = m["project"].as_str().ok_or("missing project")?.to_owned();
            }
            Meet::Goal => {
                order = Some(
                    self.rows
                        .get(self.selected)
                        .ok_or("missing goal")?
                        .id
                        .clone(),
                )
            }
            _ => {
                if let Ok(m) = self.selected_card() {
                    id = Some(text(&m["meeting_id"]).to_owned());
                }
            }
        }
        if !instance.is_string() || project.is_empty() {
            return Err("missing meeting instance".into());
        }
        let mut next = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        next.appearance.saved = self.appearance.saved;
        next.load_room(client, project, false).await?;
        if next.data["board"]["instance"] != instance || !next.room.meetings.read {
            return Err(tr(
                "Project or access changed. Reopen from this project.",
                "项目或权限已变更，请从本项目重新进入。",
            )
            .into());
        }
        if let Some(order) = order {
            let m = next
                .room
                .meetings
                .cards
                .iter()
                .find(|m| m["goal"] == order || items(&m["affected"]).iter().any(|a| a == &order))
                .ok_or("meeting unavailable")?;
            id = Some(text(&m["meeting_id"]).into());
        }
        let index = id
            .as_deref()
            .map(|key| next.current_meeting(key))
            .transpose()?
            .unwrap_or(0);
        next.set_conference(self, index);
        *self = next;
        Ok(())
    }

    pub(in crate::console) fn set_conference(&mut self, prior: &mut App, index: usize) {
        let origin = match prior.conference.take() {
            Some(active) => active.origin,
            None => Box::new(std::mem::take(prior)),
        };
        self.conference = Some(Conference {
            origin,
            filter: String::new(),
            search: None,
        });
        self.selected = index;
        self.reset();
    }

    pub(in crate::console) fn conference_paste(&mut self, value: &str) {
        if let Some(editor) = self.conference.as_mut().and_then(|c| c.search.as_mut()) {
            editor.insert(value);
        }
    }

    pub(in crate::console) fn conference_key(&mut self, code: KeyCode) -> Option<(Op, String)> {
        use KeyCode::*;
        let ask = self.capability("work.links.v1");
        let c = self.conference.as_mut()?;
        if let Some(editor) = &mut c.search {
            match code {
                Esc => c.search = None,
                Enter => {
                    let term = editor.text.trim();
                    if term.len() > 256 {
                        self.notice = tr("Search up to 256 bytes.", "检索词最多 256 字节。").into();
                        return None;
                    }
                    c.filter = term.into();
                    c.search = None;
                    return Some((Op::Refresh, String::new()));
                }
                _ => editor.edit(code),
            }
            return None;
        }
        let last = self.rows.len().saturating_sub(1);
        match code {
            Esc | Char('q' | 'Q') => {
                let status = self
                    .room
                    .meetings
                    .cards
                    .get(self.selected)
                    .map(render::return_line);
                *self = *self.conference.take()?.origin;
                if let Some(receipt) = status {
                    self.notice = receipt;
                }
                return None;
            }
            Char('/') if self.room.meetings.search => {
                let mut editor = Editor::default();
                editor.insert(&c.filter);
                c.search = Some(editor);
            }
            Char('x' | 'X') if !c.filter.is_empty() => {
                c.filter.clear();
                return Some((Op::Refresh, String::new()));
            }
            Char('r' | 'R') => return Some((Op::Refresh, String::new())),
            Char('l' | 'L') => {
                language::toggle();
                self.reset();
            }
            Up | Down | Home | End => {
                self.selected = match code {
                    Up => self.selected.saturating_sub(1),
                    Down => (self.selected + 1).min(last),
                    Home => 0,
                    _ => last,
                };
                self.scroll = 0;
            }
            PageDown => self.scroll = self.scroll.saturating_add(4),
            PageUp => self.scroll = self.scroll.saturating_sub(4),
            Enter => self.dialog = Some(Dialog::Pick(self.rows.get(self.selected)?.ops.clone(), 0)),
            Char('a' | 'A') if ask => {
                let m = self.room.meetings.cards.get(self.selected)?;
                return Some((Op::Work,json!({"view":"ask","project":self.project,"instance":self.data["board"]["instance"],"meeting_id":m["meeting_id"]}).to_string()));
            }
            Char('t' | 'T') => return self.begin(Op::Talk(Action::Meeting(Meet::Events))),
            Char('m' | 'M') => {
                if let Some(rev) = self
                    .selected_card()
                    .ok()?
                    .get("matched_minutes")
                    .and_then(Value::as_u64)
                {
                    return Some((Op::Talk(Action::Meeting(Meet::Version)), rev.to_string()));
                }
                let op = Op::Talk(Action::Meeting(Meet::Minutes));
                if self.rows.get(self.selected)?.ops.contains(&op) {
                    return self.begin(op);
                }
            }
            _ => {}
        }
        None
    }

    pub(in crate::console) fn draw_conference(&mut self, f: &mut Frame) {
        let c = self.conference.as_ref().unwrap();
        let area = f.area();
        let accent = agent_channel::theme::ACCENT;
        let gold = agent_channel::theme::GOLD;
        let compact = area.width < 72;
        let [title, progress, question, body, search, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let count = self.rows.len();
        let m = self.room.meetings.cards.get(self.selected);
        let goal = m.map(|m| text(&m["goal"])).unwrap_or_default();
        f.render_widget(
            Line::from(format!(
                " {} · {} · {goal}",
                Meet::Center.label(),
                self.project
            ))
            .bold()
            .fg(accent),
            title,
        );
        if let Some(m) = m {
            f.render_widget(
                Line::from(format!(
                    " {}/{} · {} · R{} · {}/{}",
                    self.selected + 1,
                    count,
                    render::stage(m),
                    m["round"],
                    m["ready"],
                    m["participants"]
                ))
                .fg(gold),
                progress,
            );
            f.render_widget(
                Line::from(format!(
                    " v{} · {}",
                    m["question"]["revision"],
                    text(&m["question"]["text"])
                ))
                .bold(),
                question,
            );
            let right = if compact {
                body
            } else {
                let [left, right] =
                    Layout::horizontal([Constraint::Percentage(34), Constraint::Percentage(66)])
                        .areas(body);
                let list = List::new(self.rows.iter().map(|row| {
                    ListItem::new(vec![
                        Line::from(row.title.as_str()),
                        Line::from(row.subtitle.as_str()).dark_gray(),
                    ])
                }))
                .highlight_symbol("› ")
                .highlight_style(ratatui::style::Style::new().fg(accent).bold());
                f.render_stateful_widget(
                    list,
                    left,
                    &mut ListState::default().with_selected(Some(self.selected)),
                );
                right
            };
            let row = &self.rows[self.selected];
            let mut details = format!(
                "{}\n{} · {}\n{}",
                row.title,
                goal,
                text(&m["goal_outcome"]),
                row.detail
            );
            if let Some(rev) = m["matched_minutes"].as_u64() {
                details = format!(
                    "M · {} v{rev}\n{details}",
                    tr("Matching minutes", "命中纪要")
                );
            }
            if !self.room.meetings.decide && can_decide(m) {
                details = format!(
                    "{}\n{details}",
                    tr("Decision permission required", "需要会议决定权限")
                );
            }
            let paragraph = Paragraph::new(details).wrap(Wrap { trim: false });
            let max = paragraph
                .line_count(right.width)
                .saturating_sub(right.height as usize)
                .min(u16::MAX as usize);
            self.scroll = self.scroll.min(max as u16);
            f.render_widget(paragraph.scroll((self.scroll, 0)), right);
        } else {
            f.render_widget(
                Paragraph::new(tr("No matching meetings", "暂无匹配会议")),
                body,
            );
        }
        let status = if !self.notice.is_empty() {
            self.notice.clone()
        } else if let Some(editor) = &c.search {
            format!(
                "/ {}▏{}",
                &editor.text[..editor.cursor],
                &editor.text[editor.cursor..]
            )
        } else if !c.filter.is_empty() {
            format!("/ {}  ·  X {}", c.filter, tr("Clear", "清空"))
        } else if self.room.meetings.search && self.capability("work.links.v1") {
            tr(
                "A Ask · / Find · T Log · M Notes",
                "A 追问 · / 搜索 · T 原文 · M 纪要",
            )
            .into()
        } else if self.room.meetings.search {
            tr(
                "/ Search · T Timeline · M Minutes",
                "/ 搜索 · T 原文 · M 纪要",
            )
            .into()
        } else {
            tr("T Timeline · M Minutes", "T 原文 · M 纪要").into()
        };
        f.render_widget(Line::from(status).fg(accent), search);
        let hint = if c.search.is_some() {
            tr("Enter Search · Esc Cancel", "回车 检索 · Esc 取消")
        } else if compact {
            tr("↑↓ Enter Actions · Esc Back", "↑↓ 回车 操作 · Esc 返回")
        } else {
            tr(
                "↑↓ Meetings · PgUp/PgDn Scroll · Enter Actions · R Refresh · Esc Back",
                "↑↓ 会议 · PgUp/PgDn 翻页 · 回车 操作 · R 刷新 · Esc 返回",
            )
        };
        f.render_widget(Line::from(hint), footer);
    }
}
