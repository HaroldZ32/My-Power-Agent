//! Full-screen human console. Selection and edits refer to one immutable inbox
//! snapshot until the user refreshes or completes an action.
mod answers;
mod appearance;
mod assistant;
mod briefing;
mod composer;
mod conversation;
mod coordination;
mod direct;
mod intake;
mod models;
mod navigation;
mod people;
mod personal;
mod pointer;
mod promotion;
mod proposals;
mod reading;
mod requests;
mod scope;
mod snapshot;
mod staffing;
mod task_draft;
mod text_acceptance;
mod view;
mod work;
use conversation::{Action, Room};

use super::*;
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Home,
    Tasks,
    Inbox,
    Team,
    Conversation,
    Work,
    People,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Coordination,
    Conflict(coordination::Pick),
    Coordinate,
    Briefing,
    BriefingPick(briefing::Pick),
    BriefingApply,
    ScopeMenu,
    Scope(usize, bool),
    Direct(direct::Operation),
    Personal(personal::Operation),
    WorkQuestion,
    Respond(requests::Subject),
    Inquiry(bool),
    OpenLink(usize),
    Work,
    People,
    Talk(Action),
    Staffing,
    StaffingNeed,
    Delegations,
    Intake,
    Drafts,
    Preview,
    Actions,
    Assist(assistant::Step),
    Availability,
    Form(conversation::Form),
    ReviewAction,
    SubmitAction,
    Proposal,
    ApplyProposal,
    DraftReceipt,
    Local,
    Add,
    Open(usize),
    Practice,
    SampleAccept,
    SampleReturn,
    Help,
    Memory,
    Theme,
    Models,
    Refresh,
    Join(HarnessKind),
    New,
    Start,
    Stop,
    Answer,
    ApproveOrder,
    ReleaseOrder,
    Accept,
    AcceptText,
    CopyText,
    Promote,
    Rework,
    Retry,
    Reply,
    Approve,
    Reject,
    Send,
    More,
}

impl Op {
    fn label(self) -> &'static str {
        match self {
            Self::Assist(step) => step.label(),
            Self::ScopeMenu => tr("Review write requests", "核对写入申请"),
            Self::Scope(_, true) => tr("Approve write scope", "批准写入范围"),
            Self::Scope(_, false) => tr("Decline write scope", "拒绝写入范围"),
            Self::Coordination | Self::Conflict(_) => tr("Cross-project scheduling", "跨项目协调"),
            Self::Coordinate => tr("Review scheduling", "核对排期决定"),
            Self::BriefingApply => tr("Confirm briefing action", "确认简报操作"),
            Self::Briefing | Self::BriefingPick(_) => tr("Briefing", "上线简报"),
            Self::Direct(_) => tr("Private messages", "私信"),
            Self::Personal(personal::Operation::Workspace) => tr("Local workbench", "本机工作台"),
            Self::Personal(personal::Operation::Source) => tr("Add local source", "添加本机来源"),
            Self::Personal(personal::Operation::ClearSources) => {
                tr("Clear local sources", "清空本机来源")
            }
            Self::Personal(personal::Operation::Clear) => tr("Hide history here", "收起本会话历史"),
            Self::Personal(personal::Operation::Restore) => tr("Restore history", "恢复会话历史"),
            Self::Personal(personal::Operation::Profiles) => {
                tr("Personal chat model", "个人对话模型")
            }
            Self::Personal(personal::Operation::Defaults) => {
                tr("Organization chat default", "组织对话默认模型")
            }
            Self::Personal(personal::Operation::Contacts) => tr("Switch contact", "切换联系人"),
            Self::Personal(personal::Operation::Revoke) => {
                tr("Revoke session access", "撤销本会话许可")
            }
            Self::Personal(personal::Operation::Records) => {
                tr("Read-only receipts", "查看原始回执")
            }
            Self::Personal(personal::Operation::Related) => tr("Related work", "关联工作"),
            Self::Personal(personal::Operation::Suggest) => tr("Follow-up suggestions", "追问建议"),
            Self::Personal(personal::Operation::Pending) => tr("Pending decisions", "待处理请求"),
            Self::Personal(personal::Operation::Decisions) => tr("Project decisions", "项目待办"),
            Self::Personal(personal::Operation::AcceptReady) => tr("Review submission", "验收成果"),
            Self::Personal(personal::Operation::TryReady) => {
                tr("Prepare trial copy", "生成试用副本")
            }
            Self::Personal(personal::Operation::DeliverLocal) => {
                tr("Review local delivery", "核对本机交付")
            }
            Self::Personal(personal::Operation::Bind) => tr("Change chat model", "更换对话模型"),
            Self::Personal(_) => tr("One-to-one chat", "一对一对话"),
            Self::Work => tr("Work", "工作看板"),
            Self::Inquiry(_) => tr("Ask the leader", "向负责人查证"),
            Self::WorkQuestion | Self::OpenLink(_) => tr("Related work", "关联工作"),
            Self::People => tr("People", "人员"),
            Self::Talk(action) => action.label(),
            Self::Delegations => tr("Staffing delegation", "补员委托"),
            Self::StaffingNeed => tr("Review request", "核对缺员"),
            Self::Staffing => tr("Project team", "项目组队"),
            Self::Intake => tr("Review a local project", "接入本机项目"),
            Self::Drafts => tr("Resume intake", "续办项目"),
            Self::Proposal => tr("Local proposal", "本机拟办"),
            Self::Local => tr("Keep local · close assistant", "保留原稿 · 关闭项目助手"),
            Self::DraftReceipt => tr("Local proposal receipt", "本机拟办回执"),
            Self::ApplyProposal => tr("Review this step", "核对本步"),
            Self::Availability => tr("People availability", "人员负载"),
            Self::Actions => tr("Project actions", "项目操作"),
            Self::Form(mode) => mode.label(),
            Self::ReviewAction => tr("Preview project action", "预览项目操作"),
            Self::SubmitAction => tr("Submit project action", "提交项目操作"),
            Self::Preview => tr("Review action", "核对操作"),
            Self::Refresh => tr("Refresh", "刷新"),
            Self::Add => tr("Add project", "添加项目"),
            Self::Open(_) => tr("Open project", "打开项目"),
            Self::Practice => tr("Try a sample", "体验示例任务"),
            Self::SampleAccept | Self::Accept | Self::AcceptText => {
                tr("Accept delivery", "验收通过")
            }
            Self::CopyText => tr("Copy submitted text", "复制交付原文"),
            Self::Promote => tr("Approve project version", "验收为正式版本"),
            Self::SampleReturn | Self::Rework => tr("Request changes", "退回修改"),
            Self::Help => tr("Your role · Agent 0", "我的角色 · 0 号"),
            Self::Models => tr("Team models", "模型与团队"),
            Self::Theme => tr("Theme", "主题"),
            Self::Memory => tr("Memory settings", "记忆设置"),
            Self::Join(tool) => tool.as_str(),
            Self::New => tr("New task", "添加任务"),
            Self::Start => tr("Resume project queue", "恢复项目队列"),
            Self::Stop => tr("Pause new claims", "暂停领取新任务"),
            Self::Answer => tr("Answer task", "答复任务"),
            Self::ApproveOrder => tr("Approve task", "批准工单"),
            Self::ReleaseOrder => tr("Release hold", "解除暂停"),
            Self::Retry => tr("Retry task", "重试任务"),
            Self::Respond(_) => tr("Answer question", "答复问题"),
            Self::Reply => tr("Reply to leader", "回复负责人"),
            Self::Approve => tr("Approve proposal", "批准提案"),
            Self::Reject => tr("Reject proposal", "拒绝提案"),
            Self::Send => tr("Message leader", "联系负责人"),
            Self::More => tr("Load more", "加载更多"),
        }
    }

    fn prompt(self) -> Option<&'static str> {
        match self {
            Self::Personal(personal::Operation::Source) => Some(tr(
                "Local source or delivery destination · absolute path",
                "本机来源或交付位置 · 填写绝对路径",
            )),
            Self::Assist(step) => step.prompt(),
            Self::DraftReceipt => Some(tr("Original draft request number", "原拟办请求号")),
            Self::Talk(action) => action.prompt(),
            Self::Add => Some(tr(
                "Folder path · use . for the current folder",
                "文件夹路径 · 当前目录可填 .",
            )),
            Self::New => Some(tr("What should the team deliver?", "希望团队交付什么？")),
            Self::Accept => Some(tr(
                "Review note required · no merge",
                "验收意见必填 · 不会自动合并代码",
            )),
            Self::Promote => Some(tr("Review note for this version", "本次正式版本验收意见")),
            Self::Rework => Some(tr("What needs changing?", "需要修改什么？")),
            Self::Answer | Self::Reply | Self::Send | Self::Inquiry(false) => {
                Some(tr("Your message", "输入消息"))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
struct Editor {
    text: String,
    // Byte offset, always on a UTF-8 character boundary.
    cursor: usize,
}

impl Editor {
    fn insert(&mut self, value: &str) {
        let clean = value
            .replace(['\n', '\r', '\t'], " ")
            .replace(char::is_control, "");
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    fn edit(&mut self, key: KeyCode) {
        use unicode_segmentation::UnicodeSegmentation;
        let prev = self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        match key {
            KeyCode::Char(c) => self.insert(&c.to_string()),
            KeyCode::Left => self.cursor = prev,
            KeyCode::Right => self.cursor = next,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Backspace => {
                self.text.drain(prev..self.cursor);
                self.cursor = prev;
            }
            KeyCode::Delete => {
                self.text.drain(self.cursor..next);
            }
            _ => {}
        }
    }
}

enum Dialog {
    Pick(Vec<Op>, usize),
    Write(Op, Editor),
    Targets(conversation::TargetForm),
    Meeting(conversation::MeetingForm),
    Action(conversation::ActionForm),
    Confirm(Op, String),
    RecheckingHandoff(Box<personal::handoff::Position>),
    Notice(String),
    Receipt(String),
    Briefing(String),
    Coordination(String),
}

struct Row {
    title: String,
    subtitle: String,
    detail: String,
    ops: Vec<Op>,
    id: String,
}

impl Row {
    fn action(op: Op, subtitle: &str, detail: &str) -> Self {
        Self {
            title: op.label().into(),
            subtitle: subtitle.into(),
            detail: detail.into(),
            ops: vec![op],
            id: String::new(),
        }
    }
}

#[derive(Default)]
struct App {
    pointer: pointer::Pointer,
    appearance: appearance::Appearance,
    quiet_assignments: bool,
    briefing: briefing::Panel,
    coordination: coordination::Panel,
    nav: navigation::Navigation,
    people: people::Panel,
    work: work::Panel,
    room: Room,
    view_signals: Option<agent_channel::admin_client::ProjectEventStream>,
    conference: Option<conversation::Conference>,
    composer: composer::Composer,
    direct: direct::Mailbox,
    personal: personal::Thread,
    models: Option<models::Panel>,
    staffing: Option<staffing::Panel>,
    intake: Option<intake::Panel>,
    imports: std::collections::BTreeMap<String, Value>,
    projects: Vec<ProjectRecord>,
    project: String,
    data: Value,
    tools: Vec<HarnessKind>,
    tab: Tab,
    selected: usize,
    scroll: u16,
    detail_step: u16,
    popup_scroll: u16,
    rows: Vec<Row>,
    dialog: Option<Dialog>,
    notice: String,
    revised: bool,
    quit: bool,
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

impl App {
    // Opening a link starts a separate authorization context. Carry only
    // terminal preferences, never the previous conversation or its alerts.
    fn new_link_view(&self) -> Self {
        let mut next = Self {
            tab: Tab::Conversation,
            quiet_assignments: self.quiet_assignments,
            ..Self::default()
        };
        next.appearance.saved = self.appearance.saved;
        next
    }

    fn reset(&mut self) {
        self.room.forget_review();
        self.rows = match self.tab {
            Tab::Conversation if self.conference.is_some() => self.meeting_rows(),
            Tab::Conversation => self.conversation_rows(),
            Tab::Work => self.work_rows(),
            Tab::People => self.people_rows(),
            Tab::Settings => self.settings_rows(),
            other => self.legacy_rows(other),
        };
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.scroll = 0;
    }

    fn home(&mut self) {
        self.project.clear();
        self.data = Value::Null;
        self.switch(Tab::Home);
    }

    async fn get_inbox(&self, client: &AdminClient, name: &str, more: bool) -> Result<Value> {
        let mut request = json!({"action":"inbox","project":name});
        if more {
            let uid = text(&self.data["board"]["instance"]);
            if name != self.project || uid.is_empty() {
                return Err(tr("Project changed. Reload.", "项目已变化，请重新加载。").into());
            }
            request["expected_instance"] = json!(uid);
            for (key, id, cursor) in [
                ("entries", "seq", "after_entry"),
                ("reports", "id", "after_report"),
            ] {
                if let Some(last) = items(&self.data[key]).last() {
                    request[cursor] = last[id].clone();
                }
            }
        }
        let mut data = client.director(request).await?;
        let board = &data["board"];
        if !board["orders"].is_array() || !board["version"].is_u64() {
            return Err(tr(
                "Invalid project data. Check the daemon version.",
                "项目数据格式错误，请检查服务版本。",
            )
            .into());
        }
        data["has_more"] =
            json!(items(&data["entries"]).len() == 50 || items(&data["reports"]).len() == 50);
        if more {
            // An older daemon may ignore expected_instance.
            if data["board"]["instance"] != self.data["board"]["instance"] {
                return Err(tr("Project changed. Reload.", "项目已变化，请重新加载。").into());
            }
            for key in ["entries", "reports"] {
                let mut records = items(&self.data[key]).to_vec();
                records.extend_from_slice(items(&data[key]));
                data[key] = Value::Array(records);
            }
        }
        Ok(data)
    }

    async fn load_project(&mut self, client: &AdminClient, name: String, more: bool) -> Result<()> {
        if self.modern() {
            return self.load_room(client, name, more).await;
        }
        let initial = self.project != name;
        let data = self.get_inbox(client, &name, more).await?;
        self.project = name;
        self.data = data;
        self.tools = detected();
        if initial {
            let board = &self.data["board"];
            self.switch(if board["enabled"] != true {
                Tab::Inbox
            } else if board["leader"].is_null() {
                Tab::Team
            } else {
                Tab::Tasks
            });
        } else {
            self.reset();
        }
        Ok(())
    }

    async fn refresh(&mut self) -> Result<()> {
        let client = options()?.connect_client().await?.ordered_views();
        if self.tab == Tab::Conversation && self.nav.focus.is_object() {
            let topic = self.data["local_answer"]["topic"]
                .as_str()
                .unwrap_or("progress");
            let mut q = self.nav.focus.clone();
            q["action"] = json!("work.answer");
            q["topic"] = json!(topic);
            return self.query_work(&client, &q.to_string()).await;
        }
        if self.tab == Tab::Work {
            self.visit(&client, Op::Work, "").await
        } else if self.tab == Tab::People {
            self.visit(&client, Op::People, "").await
        } else if self.tab == Tab::Home {
            self.projects = client.list_projects().await?;
            self.reset();
            Ok(())
        } else {
            self.load_project(&client, self.project.clone(), false)
                .await
        }
    }

    fn begin(&mut self, op: Op) -> Option<(Op, String)> {
        if let Op::Personal(action) = op {
            if let Some(reason) = self.personal_block(action) {
                self.notice = reason.into();
                return None;
            }
        }
        match op {
            Op::Talk(Action::Meeting(m)) if m.form() => self.begin_meeting_form(m),
            Op::Talk(Action::Meeting(m)) if m.read_only() && m.prompt().is_none() => {
                return Some((op, String::new()))
            }
            Op::Personal(personal::Operation::Source) => {
                if self.personal_home() && self.personal.secretary() {
                    self.dialog = Some(Dialog::Write(op, Editor::default()));
                }
            }
            Op::Personal(personal::Operation::ClearSources) => {
                self.composer.draft.local_sources.clear();
                self.notice = tr("Local sources cleared", "已清空本机来源").into();
            }
            Op::Reply | Op::Answer if self.open_question(op) => return None,
            Op::Accept => {
                self.dialog = Some(
                    self.text_confirmation()
                        .unwrap_or_else(|| Dialog::Write(Op::Accept, Editor::default())),
                );
            }
            Op::OpenLink(i) => return self.follow_link(i),
            Op::Local if self.personal_home() => {
                return self.begin(Op::Personal(personal::Operation::Workspace))
            }
            Op::Local => {
                let cancel = self.close_assist();
                self.local_only();
                return cancel;
            }
            Op::Inquiry(false)
                if self
                    .composer
                    .draft
                    .inquiry
                    .as_ref()
                    .is_some_and(|(_, prior)| prior["sent"] == true) =>
            {
                return Some((op, String::new()))
            }
            Op::Theme => self.appearance.open(),
            Op::Intake => return self.start_intake(),
            Op::Drafts => return self.resume_intake(),
            Op::Talk(Action::DefaultModel(role))
                if self.room.status["policy"][role]["profile_id"].is_string() =>
            {
                return Some((Op::Models, format!("{role}.default")))
            }
            Op::Talk(Action::Model(role)) => return Some((Op::Models, role.into())),
            Op::Talk(Action::Projects) => self.choose_project(),
            Op::Delegations => return self.open_delegations(),
            Op::ScopeMenu => self.scope_menu(),
            Op::Scope(i, approve) => self.review_scope(i, approve),
            Op::StaffingNeed => return self.open_staffing_need(),
            Op::Staffing => {
                return self.start_staffing(self.linked_intake().cloned().unwrap_or_default())
            }
            Op::Availability => return Some((op, String::new())),
            Op::Assist(step) => return self.begin_assist(step),
            Op::Actions => return self.begin_action(None),
            Op::Form(mode) => return self.begin_action(Some(mode)),
            Op::Preview => return self.begin_action(Some(conversation::Form::Query)),
            Op::Talk(Action::Inspect) => {
                if let Some(source) = self.selected_source() {
                    self.dialog = Some(Dialog::Notice(format!("{source:#}")));
                }
            }
            Op::Talk(Action::Jump(
                section @ (conversation::Section::Team
                | conversation::Section::Orders
                | conversation::Section::Meetings),
            )) if self.capability("work.overview.v1") => return self.work_shortcut(section),
            Op::Talk(Action::Jump(conversation::Section::Meetings)) => {
                return Some((
                    Op::Talk(Action::Meeting(conversation::Meet::Center)),
                    String::new(),
                ));
            }
            Op::Talk(Action::Jump(g)) => self.jump(g),
            Op::Talk(Action::Prepare(choice)) => self.begin_targets(choice),
            Op::Talk(Action::All | Action::ReviewDelivery(_)) => return Some((op, String::new())),
            Op::Talk(a) if a.hosted() && !self.room.status["policy"]["secretary"].is_object() => {
                self.dialog = Some(Dialog::Notice(
                    tr(
                        "Select a secretary host in Settings first.",
                        "请先在配置页选择秘书宿主。",
                    )
                    .into(),
                ));
            }
            Op::Practice => {
                self.dialog = Some(Dialog::Pick(vec![Op::SampleReturn, Op::SampleAccept], 0));
            }
            Op::SampleReturn => {
                self.revised = true;
                self.reset();
            }
            Op::SampleAccept => {
                self.notice = tr(
                    "Sample accepted · No files changed",
                    "模拟验收完成 · 未修改文件",
                )
                .into();
                self.revised = false;
                self.reset();
            }
            Op::Help => self.scroll = 0,
            Op::Coordination
            | Op::Conflict(_)
            | Op::Briefing
            | Op::BriefingPick(_)
            | Op::Direct(_)
            | Op::Personal(_)
            | Op::Work
            | Op::People
            | Op::Open(_)
            | Op::More
            | Op::Memory
            | Op::Models
            | Op::Refresh => return Some((op, String::new())),
            _ if op.prompt().is_some() => self.dialog = Some(Dialog::Write(op, Editor::default())),
            _ => self.dialog = Some(Dialog::Confirm(op, String::new())),
        }
        None
    }

    fn operation_failed(&mut self, message: String) {
        self.notice.clear();
        if let Some(tray) = &mut self.personal.tray {
            // The tray owns the whole frame and keyboard. Keep the error
            // with the draft and require a new preview before any retry.
            tray.confirm = None;
            self.notice = message;
        } else if let Some(panel) = &mut self.models {
            panel.message = message;
        } else if let Some(panel) = &mut self.staffing {
            panel.failed(message);
        } else if let Some(panel) = &mut self.intake {
            panel.message = message;
        } else {
            self.dialog = Some(Dialog::Notice(message));
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == Char('c') {
            self.quit = true;
            return None;
        }
        self.notice.clear();
        if self.personal.tray.is_some() {
            return self.tray_key(key);
        }
        if let Some(panel) = &mut self.personal.panel {
            let decision = panel.key(key)?;
            self.personal.panel = None;
            return Some(decision);
        }
        if self.appearance.showing() {
            self.appearance.key(key.code);
            if !self.appearance.showing() && self.tab == self::Tab::Settings {
                self.reset();
            }
            return None;
        }
        if let Some(panel) = &mut self.models {
            let action = panel.input(key)?;
            if action["action"] == "close" {
                self.models = None;
                if let Some(panel) = self.staffing.as_mut() {
                    if panel.selecting_member() {
                        return None;
                    }
                    return panel.suggest();
                }
                return Some((Op::Refresh, String::new()));
            }
            return Some((Op::Models, action.to_string()));
        }
        if self.staffing.is_some() {
            return self.staffing_key(key.code);
        }
        if self.intake.is_some() {
            return self.intake_key(key.code);
        }
        if self.composer.menu.is_some() {
            return self.menu_key(key.code);
        }
        if self.dialog.is_none() {
            self.nav.text_home = false;
            self.nav.picker = Editor::default();
            self.popup_scroll = 0;
        }
        if let Some(mut dialog) = self.dialog.take() {
            match (&mut dialog, key.code) {
                (Dialog::Coordination(_), Enter) => {
                    self.conflict_menu();
                    return None;
                }
                (Dialog::Briefing(_), Enter) => {
                    self.briefing_menu();
                    return None;
                }
                (
                    Dialog::Confirm(Op::Assist(assistant::Step::Submit), _),
                    Esc | Char('n' | 'N'),
                ) => {
                    return self.discard_assist();
                }
                (Dialog::Confirm(Op::AcceptText, _), Esc | Char('n' | 'N'))
                | (Dialog::Notice(_), Esc | Enter)
                    if self.return_text_home(None) =>
                {
                    return None;
                }
                (Dialog::Write(Op::Rework | Op::Accept, _), Esc)
                | (Dialog::Confirm(Op::Rework | Op::Accept, _), Esc | Char('n' | 'N'))
                    if self.nav.text_home =>
                {
                    self.popup_scroll = 0;
                    self.dialog = self.text_confirmation();
                    if self.dialog.is_none() {
                        self.return_text_home(None);
                    }
                    return None;
                }
                (_, Esc)
                | (Dialog::Notice(_) | Dialog::Receipt(_), Enter)
                | (Dialog::Confirm(..), Char('n' | 'N')) => {
                    self.cancel_transfer();
                    self.room.forget_review();
                    self.composer.locating = false;
                    return None;
                }
                (
                    Dialog::Notice(_)
                    | Dialog::Receipt(_)
                    | Dialog::Briefing(_)
                    | Dialog::Coordination(_)
                    | Dialog::Confirm(..),
                    PageDown | Down,
                ) => self.popup_scroll = self.popup_scroll.saturating_add(3),
                (
                    Dialog::Notice(_)
                    | Dialog::Receipt(_)
                    | Dialog::Briefing(_)
                    | Dialog::Coordination(_)
                    | Dialog::Confirm(..),
                    PageUp | Up,
                ) => self.popup_scroll = self.popup_scroll.saturating_sub(3),
                (Dialog::Pick(_, i), Up | Left) => *i = i.saturating_sub(1),
                (Dialog::Pick(ops, i), Down | Right | Tab) => {
                    *i = (*i + 1) % self.choices(ops).len().max(1)
                }
                (Dialog::Pick(_, i), code @ (Char(_) | Backspace | Delete)) => {
                    self.nav.picker.edit(code);
                    *i = 0;
                }
                (Dialog::Pick(ops, i), Enter) => {
                    if let Some(&op) = self.choices(ops).get(*i) {
                        self.nav.picker = Editor::default();
                        return self.begin(op);
                    }
                }
                (Dialog::Write(Op::Personal(personal::Operation::Source), editor), Enter) => {
                    self.add_local_source(&editor.text);
                    return None;
                }
                (Dialog::Write(Op::Accept, editor), Enter) if editor.text.trim().is_empty() => {
                    if let Some(confirm) = self.text_confirmation() {
                        self.popup_scroll = 0;
                        dialog = confirm;
                    }
                }
                (Dialog::Write(op @ (Op::Assist(_) | Op::DraftReceipt), editor), Enter)
                    if !editor.text.trim().is_empty() =>
                {
                    return Some((*op, std::mem::take(&mut editor.text)));
                }
                (Dialog::Write(op, editor), Enter) if !editor.text.trim().is_empty() => {
                    let value = editor.text.trim().to_owned();
                    if *op == Op::Talk(Action::Write) {
                        self.composer.draft.review_transfer = true;
                        self.composer.draft.expire_mention();
                        self.composer.draft.editor = std::mem::take(editor);
                        return Some((Op::Preview, value));
                    }
                    let confirm = match *op {
                        Op::Talk(action) => action.confirm_input(),
                        _ => {
                            matches!(
                                op,
                                Op::New
                                    | Op::Send
                                    | Op::Reply
                                    | Op::Accept
                                    | Op::Promote
                                    | Op::Add
                                    | Op::Answer
                                    | Op::Rework
                            ) || self.data["board"]["automatic"] == true
                        }
                    };
                    if confirm {
                        dialog = Dialog::Confirm(*op, value);
                    } else {
                        return Some((*op, value));
                    }
                }
                (Dialog::Write(_, editor), code) => editor.edit(code),
                (Dialog::Action(form), code) => {
                    if let Some(value) = form.key(code) {
                        return Some((Op::ReviewAction, value.to_string()));
                    }
                }
                (Dialog::Meeting(form), code) => {
                    if let Some((action, proposal)) = form.key(code) {
                        return self.review_meeting_form(action, proposal);
                    }
                }
                (Dialog::Targets(form), code) => {
                    if let Some(request) = form.key(code) {
                        self.room.targets = Some(request);
                        return Some((Op::Talk(Action::CheckTargets), String::new()));
                    }
                }
                (Dialog::Confirm(Op::New, value), Char('w' | 'W'))
                    if self.staffing_supported() && self.data["board"]["enabled"] == true =>
                {
                    if let Some(next) = self.edit_goal_scope(value) {
                        return Some(next);
                    }
                }
                (Dialog::Confirm(Op::Personal(personal::Operation::AcceptReady), _), Char(_))
                    if key.kind != KeyEventKind::Press => {}
                (Dialog::Confirm(Op::AcceptText, _), Char(_))
                    if key.kind != KeyEventKind::Press
                        || key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) => {}
                (Dialog::Confirm(Op::AcceptText, _), Char('e' | 'E')) => {
                    self.popup_scroll = 0;
                    dialog = Dialog::Write(Op::Accept, Editor::default());
                }
                (Dialog::Confirm(Op::AcceptText, value), Char('r' | 'R'))
                    if (key.modifiers - KeyModifiers::SHIFT).is_empty()
                        && self.text_rework_available(value) =>
                {
                    self.popup_scroll = 0;
                    dialog = Dialog::Write(Op::Rework, Editor::default());
                }
                (Dialog::Confirm(Op::AcceptText, value), Char('c' | 'C'))
                    if (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
                {
                    let shown = value.clone();
                    self.dialog = Some(dialog);
                    return Some((Op::CopyText, shown));
                }
                (
                    Dialog::Confirm(Op::Personal(personal::Operation::AcceptReady), value),
                    Char('t' | 'T'),
                ) if !key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
                    && self.trial_offer() =>
                {
                    return Some((
                        Op::Personal(personal::Operation::TryReady),
                        std::mem::take(value),
                    ));
                }
                (
                    Dialog::Confirm(Op::Personal(personal::Operation::AcceptReady), value),
                    Char('d' | 'D'),
                ) if !key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
                    && self.local_offer() =>
                {
                    return Some((
                        Op::Personal(personal::Operation::PrepareLocal),
                        std::mem::take(value),
                    ));
                }
                (
                    Dialog::Confirm(Op::Personal(personal::Operation::AcceptReady), _),
                    Char('r' | 'R'),
                ) => {
                    return self.submission_actions();
                }
                (Dialog::Confirm(Op::Personal(personal::Operation::Send), _), Char('y' | 'Y')) => {
                    return self.confirm_personal();
                }
                (Dialog::Confirm(op, value), Char('y' | 'Y')) => {
                    return Some((*op, std::mem::take(value)))
                }
                _ => {}
            }
            self.dialog = Some(dialog);
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == Char('b')
            && self.conference.is_none()
            && !self.direct.open()
        {
            return self.begin(Op::Briefing);
        }
        if self.direct.open() {
            return self.direct_key(key);
        }
        if self.conference.is_some() {
            return self.conference_key(key.code);
        }
        if self.tab == self::Tab::Conversation && key.code == Esc {
            if let Some(origin) = self.nav.origin.take() {
                let theme = self.appearance.saved;
                *self = *origin;
                self.appearance.saved = theme;
                return Some((Op::Refresh, String::new()));
            }
        }
        if self.tab == self::Tab::Conversation && self.nav.focus.is_object() {
            return self.focused_key(key);
        }
        if self.tab == self::Tab::People && self.people_editing() {
            return self.people_key(key);
        }
        if self.tab == self::Tab::Work && self.work_editing() {
            return self.work_key(key);
        }
        if self.editing() && !matches!(key.code, Tab | BackTab) {
            return self.compose_key(key);
        }
        if self.modern() && matches!(key.code, Tab | BackTab) {
            return self.next_page(key.code == BackTab);
        }
        if matches!(self.tab, self::Tab::Work | self::Tab::People) {
            match key.code {
                Esc => {
                    self.back_page();
                    return Some((Op::Refresh, String::new()));
                }
                Char('q' | 'Q' | 'l' | 'L' | 'r' | 'R')
                | Home
                | End
                | Up
                | Down
                | PageUp
                | PageDown => (),
                _ if self.tab == self::Tab::Work => return self.work_key(key),
                _ => return self.people_key(key),
            }
        }
        match key.code {
            Char('q' | 'Q') => self.quit = true,
            Char('?') if self.modern() => self.page_help(),
            Char('p' | 'P') if self.modern() => self.choose_project(),
            Char('/') if self.tab == self::Tab::Conversation => self.browse(),
            Char('i' | 'I') if self.tab == self::Tab::Conversation => {
                self.composer.browsing = false
            }
            Esc if self.tab == self::Tab::Settings => self.switch(self::Tab::Conversation),
            Esc if self.tab == self::Tab::Conversation => self.composer.browsing = false,
            Right | Left if self.modern() => return self.next_page(key.code == Left),
            Esc if self.tab != self::Tab::Home => self.home(),
            Char('l' | 'L') => {
                language::toggle();
                self.reset();
            }
            Char('r' | 'R') => return Some((Op::Refresh, String::new())),
            Tab | Right | Left | BackTab if self.tab != self::Tab::Home => {
                let tabs = [self::Tab::Tasks, self::Tab::Inbox, self::Tab::Team];
                let index = tabs.iter().position(|t| *t == self.tab).unwrap();
                self.switch(
                    tabs[(index
                        + if matches!(key.code, Left | BackTab) {
                            2
                        } else {
                            1
                        })
                        % 3],
                );
            }
            Up | Down | Home | End => {
                let last = self.rows.len().saturating_sub(1);
                self.selected = match key.code {
                    Up => self.selected.saturating_sub(1),
                    Down => (self.selected + 1).min(last),
                    Home => 0,
                    _ => last,
                };
                self.scroll = 0;
            }
            PageDown => self.scroll = self.scroll.saturating_add(self.detail_step.max(1)),
            PageUp => self.scroll = self.scroll.saturating_sub(self.detail_step.max(1)),
            Enter => {
                let row = self.rows.get(self.selected)?;
                match row.ops.as_slice() {
                    [] => {}
                    [op] => return self.begin(*op),
                    ops => self.dialog = Some(Dialog::Pick(ops.to_vec(), 0)),
                }
            }
            _ => {}
        }
        None
    }

    async fn execute(
        &mut self,
        op: Op,
        value: String,
        terminal: &mut ConsoleTerminal,
        service: watch::Sender<bool>,
    ) -> Result<()> {
        if matches!(op, Op::Coordination | Op::Coordinate | Op::Conflict(_)) {
            let client = options()?
                .connect_client()
                .await?
                .watch_service_wait(service);
            return self.coordination_action(&client, op, &value).await;
        }
        if matches!(op, Op::Briefing | Op::BriefingPick(_) | Op::BriefingApply) {
            return self
                .briefing_action(&options()?.connect_client().await?, op, &value)
                .await;
        }
        if let Op::Personal(operation) = op {
            return self.personal_action(operation, &value).await;
        }
        if let Op::Direct(operation) = op {
            let client = options()?.connect_client().await?.ordered_views();
            return self.direct_action(&client, operation, &value).await;
        }
        if op == Op::Refresh {
            self.refresh().await?;
            if self.conference.is_none() && self.notice.is_empty() {
                self.notice = tr("Refreshed", "已刷新").into();
            }
            return Ok(());
        }
        let client = options()?
            .connect_client()
            .await?
            .ordered_views()
            .watch_service_wait(service);
        let name = self.project.clone();
        let id = self
            .rows
            .get(self.selected)
            .map(|r| r.id.clone())
            .unwrap_or_default();
        if matches!(op, Op::Work | Op::People) {
            return self
                .visit(&client, op, &value)
                .await
                .map_err(answers::link_error);
        }
        // A failed reload must never pair a newer version with stale UI data.
        let board = &mut self.data["board"].clone();
        match op {
            Op::Respond(subject) => return self.respond(&client, subject, &value).await,
            Op::Inquiry(send) => return self.inquiry_action(&client, &value, send).await,
            Op::WorkQuestion => return self.query_work(&client, &value).await,
            Op::Staffing => return self.staffing_action(&client, &value).await,
            Op::Intake | Op::Drafts => return self.intake_action(&client, &value).await,
            Op::Models => return self.model_action(&client, &value).await,
            Op::Proposal | Op::ApplyProposal => {
                return self.proposal_action(&client, op, value).await
            }
            Op::DraftReceipt => return self.draft_receipt(&client, value.trim()).await,
            Op::Local => {
                self.local_only();
                return Ok(());
            }
            Op::Availability => return self.availability(&client).await,
            Op::Assist(step) => return self.assist_action(&client, step, value).await,
            Op::ReviewAction => return self.review_action(&client, &value).await,
            Op::SubmitAction => return self.submit_action(&client, value).await,
            Op::Preview => {
                // A new project draft stays local. Sharing starts in a separate editor.
                self.begin_assist(assistant::Step::Open);
                return Ok(());
            }
            Op::Talk(action) => return self.talk_action(&client, action, value, terminal).await,
            Op::Open(i) => {
                return self
                    .load_project(&client, self.projects[i].name.clone(), false)
                    .await
            }
            Op::More => return self.load_project(&client, name, true).await,
            Op::Add => {
                let project = setup::open_local(&client, &value, |_| {}).await?;
                self.projects = client.list_projects().await?;
                self.reset();
                return self.load_project(&client, project, false).await;
            }
            Op::Join(tool) => {
                init(&client, &name, board, tool).await?;
                if !self.modern() {
                    self.tab = Tab::Tasks;
                }
                self.selected = 0;
            }
            Op::Scope(i, approve) => {
                let request = self.scope_change(i, approve)?;
                edit(&client, &name, board, request).await?;
            }
            Op::New => {
                change(&client, &name, board, &["task", &value]).await?;
            }
            Op::Start | Op::Stop => {
                change(
                    &client,
                    &name,
                    board,
                    &[if op == Op::Start { "start" } else { "stop" }],
                )
                .await?;
            }
            Op::Retry => change(&client, &name, board, &["retry", &id]).await?,
            Op::ApproveOrder | Op::ReleaseOrder => {
                let action = if op == Op::ApproveOrder {
                    "approve"
                } else {
                    "release"
                };
                edit(&client, &name, board, json!({"action":action,"id":id})).await?;
            }
            Op::Promote => {
                let request = self.promotion_request(&value)?;
                // edit pins the instance and work version from this same inbox.
                let receipt = match edit(&client, &name, board, request).await {
                    Ok(receipt) => receipt,
                    Err(e) => {
                        let _ = self.load_project(&client, name, false).await;
                        return Err(e);
                    }
                };
                let version = &receipt["revision"];
                let status = if self.load_project(&client, name, false).await.is_err() {
                    tr("Press R to refresh", "请按 R 刷新")
                } else {
                    ""
                };
                self.notice = format!(
                    "✓  {} v{version}  {status}",
                    tr("Approved version", "已验收正式版本")
                );
                return Ok(());
            }
            Op::AcceptText => {
                let request = self.reviewed_text_request(&value)?;
                let receipt = edit(&client, &name, board, request.clone()).await?;
                if self.finish_text_review(&request, &receipt)? {
                    return Ok(());
                }
            }
            Op::CopyText => return self.copy_text(&client, &value).await,
            Op::Accept | Op::Rework | Op::Answer => {
                let cmd = match op {
                    Op::Accept => "accept",
                    Op::Rework => "rework",
                    _ => "answer",
                };
                change(&client, &name, board, &[cmd, &id, &value]).await?;
            }
            Op::Send => {
                let key = mint_random_hex(16).map_err(|e| e.to_string())?;
                client
                    .send_project_message(&name, Some(&key), json!({"text":value}))
                    .await?;
            }
            Op::Reply => {
                client
                    .answer_project_question_at(
                        &name,
                        &id,
                        &value,
                        None,
                        None,
                        board["instance"].as_str(),
                    )
                    .await?;
            }
            Op::Approve | Op::Reject => {
                let seq = id.parse::<u64>().map_err(|e| e.to_string())?;
                let mut request =
                    json!({"action":"decide","project":name,"seq":seq,"approve":op==Op::Approve});
                if let Some(uid) = board["instance"].as_str() {
                    request["expected_instance"] = json!(uid);
                }
                client.director(request).await?;
            }
            _ => unreachable!(),
        }
        if matches!(op, Op::Accept | Op::Rework) && self.return_text_home(Some(op)) {
            return Ok(());
        }
        self.load_project(&client, name, false).await?;
        if op == Op::New && self.modern() {
            self.jump(conversation::Section::Orders);
        } else if op == Op::New {
            self.selected = self.rows.len().saturating_sub(1);
        }
        self.notice = if op == Op::Start && is_host_mode_off_env() {
            tr(
                "MPA_HOST_MODE is off. Check the daemon settings.",
                "MPA_HOST_MODE 已关闭，请检查服务设置。",
            )
            .into()
        } else {
            format!("✓  {}", op.label())
        };
        Ok(())
    }
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
        let _ = disable_raw_mode();
    }
}

enum Input {
    Redraw,
    Personal(Value),
    View(Value, bool),
    Terminal(Event),
    Update,
    Disconnected,
}

async fn view_input(
    signals: &mut Option<agent_channel::admin_client::ProjectEventStream>,
    frozen: bool,
) -> Input {
    let Some(signals) = signals.as_mut() else {
        return std::future::pending().await;
    };
    match signals.next_event().await {
        Ok(Some(event)) => Input::View(event.payload, frozen),
        _ => Input::Disconnected,
    }
}

fn terminal_input_pending() -> io::Result<bool> {
    // The level-triggered Unix backend skips even buffered events with a zero
    // timeout. Keep this probe short inside the async loop and focus checks.
    event::poll(Duration::from_micros(250))
}

async fn terminal_input() -> io::Result<Input> {
    loop {
        if terminal_input_pending()? {
            return event::read().map(Input::Terminal);
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

// Keep stdin in the foreground. During confirmation, do not replace the
// snapshot or change the action under the cursor, even if a peer acts.
async fn read_input(app: &mut App) -> io::Result<Input> {
    if let Some(panel) = app.models.as_mut().filter(|p| p.loading()) {
        loop {
            if terminal_input_pending()? {
                return event::read().map(Input::Terminal);
            }
            if panel.poll_discovery() {
                return Ok(Input::Redraw);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
    let overview = matches!(app.tab, Tab::Work | Tab::People);
    let personal = app.personal_home() && app.personal.stream.is_some();
    let ordered = !app.personal_home() && !overview && app.view_signals.is_some();
    if !personal
        && (app.dialog.is_some()
        // A native request can expire while its host is running. Keep
        // listening for closure without replacing an active selection.
        || app.personal.panel.as_ref().is_some_and(|p|p.request["native"]!=true)
        || app.appearance.showing()
        || app.staffing.as_ref().is_some_and(|s| !s.waiting())
        || app.intake.is_some()
        || app.models.is_some()
        || app.composer.menu.is_some()
        || (app.tab == Tab::People && app.people_editing())
        || (app.tab == Tab::Work && app.work_editing()))
    {
        return tokio::select! {
            signal=view_input(&mut app.view_signals,true), if ordered=>Ok(signal),
            input=terminal_input()=>input,
        };
    }
    let expiry = app.personal_deadline();
    let expires = tokio::time::sleep(expiry.unwrap_or(Duration::ZERO));
    tokio::pin!(expires);
    // Countdown ticks redraw the current snapshot. Only events reload it.
    let ticking = personal && app.personal.panel.is_none() && app.personal.ticking();
    let redraw = tokio::time::sleep(Duration::from_secs(1));
    tokio::pin!(redraw);
    let source = if personal {
        &mut app.personal.stream
    } else if app.direct.open() {
        &mut app.direct.stream
    } else if overview {
        &mut app.nav.stream
    } else {
        &mut app.room.stream
    };
    let Some(stream) = source.as_mut() else {
        return tokio::select! {
            signal=view_input(&mut app.view_signals,false), if ordered=>Ok(signal),
            input=terminal_input()=>input,
        };
    };
    loop {
        if terminal_input_pending()? {
            return event::read().map(Input::Terminal);
        }
        tokio::select! {
            _=tokio::time::sleep(Duration::from_millis(70))=>{},
            _=&mut redraw, if ticking=>return Ok(Input::Redraw),
            _=&mut expires, if personal && expiry.is_some()=>return Ok(Input::Redraw),
            signal=view_input(&mut app.view_signals,false), if ordered=>return Ok(signal),
            next=stream.next_event()=>match next{
                Ok(Some(e)) if personal=>return Ok(Input::Personal(e.payload)),
                Ok(Some(e)) if overview=>{
                    if !navigation::accept_event(&mut app.nav.seq, e.seq) {continue;}
                    return Ok(Input::Update);
                }
                Ok(Some(e)) if e.kind=="delta"=>continue,
                Ok(Some(_))=>return Ok(Input::Update),
                _=>return Ok(Input::Disconnected),
            }
        }
    }
}

type ConsoleTerminal = Terminal<CrosstermBackend<io::Stdout>>;

async fn wait_for_action(
    action: impl std::future::Future<Output = Result<()>>,
    local_limit: Duration,
    mut service: watch::Receiver<bool>,
    mut interrupt: watch::Receiver<bool>,
) -> Result<()> {
    // Local setup and refresh are bounded separately from a monitored
    // service turn. Esc still bounds cleanup even if the socket goes quiet.
    let local_timeout = async {
        loop {
            if *service.borrow_and_update() {
                if service.changed().await.is_err() {
                    return;
                }
            } else if !matches!(
                tokio::time::timeout(local_limit, service.changed()).await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
    };
    let cancelling = async {
        let _ = interrupt.changed().await;
        tokio::time::sleep(Duration::from_secs(15)).await;
    };
    tokio::select! {
        biased;
        result = action => result,
        _ = cancelling => Err(tr("Interrupt unconfirmed. Check the original receipt.",
            "中断尚未确认，请核对原回执。").into()),
        _ = local_timeout => Err(tr("Timed out. Refresh before retrying.",
            "请求超时，请刷新后核对结果。").into()),
    }
}

fn discard_prepaint_input(
    app: &mut App,
    pending: &mut std::collections::VecDeque<(pointer::Focus, Event)>,
) -> io::Result<bool> {
    let cancelled = drain_prepaint_input(app, pending, || {
        terminal_input_pending()?.then(event::read).transpose()
    })?;
    if cancelled {
        app.finish_handoff_recheck(None, true);
    }
    Ok(cancelled)
}

fn drain_prepaint_input(
    app: &mut App,
    pending: &mut std::collections::VecDeque<(pointer::Focus, Event)>,
    mut read: impl FnMut() -> io::Result<Option<Event>>,
) -> io::Result<bool> {
    app.pointer.reset();
    let mut cancelled = false;
    // Clear both queues. Even if the old focus returns after a refresh,
    // a key entered before it completed did not acknowledge the new view.
    loop {
        // Focus changes twice between the old confirmation and its new
        // authorized page. Esc can only veto restoration in this drain.
        let event = if let Some((_, event)) = pending.pop_front() {
            event
        } else if let Some(event) = read()? {
            event
        } else {
            break;
        };
        let Event::Key(k) = event else { continue };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            app.quit = true;
            pending.clear();
            return Ok(true);
        }
        cancelled |= k.code == KeyCode::Esc;
    }
    Ok(cancelled)
}

async fn session(
    app: &mut App,
    listener: &mut briefing::Listener,
    jobs: &mut personal::outbox::Jobs,
) -> io::Result<()> {
    enable_raw_mode()?;
    let _screen = Screen;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    if app.pointer.enabled {
        execute!(io::stdout(), EnableMouseCapture)?
    }
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut reviews = personal::handoff::listen();
    let mut pending = std::collections::VecDeque::new();
    while !app.quit {
        if std::mem::take(&mut app.pointer.toggle) {
            app.pointer.enabled = !app.pointer.enabled;
            app.pointer.reset();
            if app.pointer.enabled {
                execute!(io::stdout(), EnableMouseCapture)?
            } else {
                execute!(io::stdout(), DisableMouseCapture)?
            }
            app.notice = if app.pointer.enabled {
                tr("Mouse on · F8 to select text", "已启用鼠标 · F8 切换复制")
            } else {
                tr(
                    "Use terminal selection · F8 for mouse",
                    "使用终端选择复制 · F8 恢复鼠标",
                )
            }
            .into()
        }
        // Navigation can restore a saved App without a new work event.
        // Keep the session's watch authoritative, including an empty inbox.
        app.personal.ready = reviews.borrow_and_update().clone();
        let before_resume = app.focus();
        app.expire_personal_view();
        let recheck = app.recheck_handoff().await;
        app.resume_tray().await;
        // A lease can lapse during the reads. Retire the whole view and
        // start its authorized refresh before waiting for another event.
        app.expire_personal_view();
        if let Err(error) = app.pump_outbox(jobs) {
            app.notice = error;
        }
        if recheck.is_some() || before_resume != app.focus() {
            let cancelled = discard_prepaint_input(app, &mut pending)?;
            app.finish_handoff_recheck(recheck, cancelled);
        }
        if app.quit {
            break;
        }
        listener.prepare(app);
        terminal.draw(|f| app.draw(f))?;
        app.tray_drawn().await;
        listener.drawn(app).await;
        let next = match pending.pop_front() {
            Some((_, Event::Key(k)))
                if k.code == KeyCode::Esc
                    && k.kind != KeyEventKind::Release
                    && matches!(app.dialog, Some(Dialog::RecheckingHandoff(_))) =>
            {
                app.finish_handoff_recheck(None, true);
                continue;
            }
            Some((focus, event)) if focus == app.focus() || matches!(event, Event::Resize(..)) => {
                Input::Terminal(event)
            }
            Some(_) => continue,
            None => tokio::select! {
                result=jobs.join_next(),if !jobs.is_empty()=>{
                    if let Some(result)=result{
                        if let Err(e)=result.map_err(|e|e.to_string()).and_then(|job|job.finish(app,jobs)){app.notice=e;}
                    }
                    continue
                },
                input=read_input(app)=>input?,
                _=listener.changed()=>Input::Redraw,
                Ok(())=reviews.changed()=>Input::Redraw
            },
        };
        if matches!(
            &next,
            Input::Terminal(Event::Resize(..) | Event::Key(_) | Event::Paste(_))
        ) {
            app.pointer.release()
        }
        let size = terminal.size()?;
        // The tray owns the whole screen, regardless of the tab beneath it.
        let (width, height) = if app.personal.tray.is_some() || app.modern() {
            (32, 12)
        } else {
            (44, 14)
        };
        // A key can beat the expiry timer after waiting for a display
        // receipt. Retire the tray before handling it or painting "Working".
        let expired_tray =
            app.personal.tray.is_some() && app.personal_deadline() == Some(Duration::ZERO);
        if (size.width < width || size.height < height || expired_tray)
            && matches!(next, Input::Terminal(_))
            && !matches!(next, Input::Terminal(Event::Key(k)) if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c'))
        {
            continue;
        }
        let mut task_draft = None;
        let action = match next {
            Input::Redraw => None,
            Input::Personal(event) if event["text"].is_string() => {
                app.personal.delta(&event);
                None
            }
            Input::Personal(event) => {
                app.personal_change(&event);
                None
            }
            Input::View(event, frozen) => {
                let draft = task_draft::Draft::capture(app, &event);
                let update = app.view_changed(&event, frozen);
                if matches!(update, Some((Op::Refresh, _))) && app.dialog.is_none() {
                    task_draft = draft;
                }
                update
            }
            Input::Update if app.staffing.is_some() => {
                app.staffing.as_mut().and_then(staffing::Panel::recheck)
            }
            Input::Update if app.direct.open() => {
                Some((Op::Direct(direct::Operation::Update), String::new()))
            }
            Input::Update => Some((Op::Refresh, String::new())),
            Input::Disconnected => {
                let had_tray = app.personal.tray.is_some();
                app.disconnect_views();
                if had_tray {
                    discard_prepaint_input(app, &mut pending)?;
                }
                if let Some(panel) = &mut app.staffing {
                    panel.failed(tr("Disconnected", "连接中断").into());
                }
                app.composer.disconnected = true;
                app.notice = if app.editing() {
                    tr("Disconnected · Ctrl+R reconnect", "连接中断 · Ctrl+R 重连")
                } else {
                    tr("Disconnected · R reconnect", "连接中断 · R 重连")
                }
                .into();
                None
            }
            Input::Terminal(Event::Key(k))
                if k.kind == KeyEventKind::Press && k.code == KeyCode::F(8) =>
            {
                app.pointer.toggle = true;
                None
            }
            Input::Terminal(Event::Mouse(m)) => app.mouse(m),
            Input::Terminal(Event::Key(k)) if k.kind != KeyEventKind::Release => app.key(k),
            Input::Terminal(Event::Paste(s)) => {
                app.paste(&s);
                None
            }
            _ => None,
        };
        if let Some((op, value)) = action {
            if let Op::Personal(
                action @ (personal::Operation::Send
                | personal::Operation::RetrySend
                | personal::Operation::Discard),
            ) = op
            {
                if let Err(e) = app.outbox_action(action, &value, jobs) {
                    app.notice = e;
                }
                continue;
            }
            if op == Op::Memory {
                return Ok(());
            }
            let model = matches!(op, Op::Talk(a) if a.hosted())
                || matches!(op, Op::Assist(assistant::Step::Submit));
            // Paging uses the last painted anchor. Render once the older
            // rows are present, so a loading frame cannot eat the movement.
            if !matches!(
                op,
                Op::Personal(personal::Operation::Older) | Op::Direct(direct::Operation::Older)
            ) {
                app.notice = if model {
                    tr("Generating…  Esc interrupt", "正在生成…  Esc 中断")
                } else {
                    tr("Working…  Ctrl+C quit", "处理中…  Ctrl+C 退出")
                }
                .into();
                terminal.draw(|f| app.draw(f))?;
                app.notice.clear();
            }
            let typing = matches!(
                op,
                Op::Work | Op::WorkQuestion | Op::Direct(_) | Op::Personal(_)
            ) || (op == Op::People && value.is_empty())
                || (matches!(op, Op::Refresh | Op::Proposal)
                    && (app.editing()
                        || app.conference.is_some()
                        || matches!(app.tab, Tab::Work | Tab::People)));
            let focus = app.focus();
            let had_tray = app.personal.tray.is_some();
            let closing_native = app
                .personal
                .panel
                .as_ref()
                .is_some_and(|p| p.request["native"] == true);
            let interrupt = app.pointer.begin_operation();
            let result = {
                let long = model
                    || matches!(
                        op,
                        Op::Staffing
                            | Op::Coordinate
                            | Op::Intake
                            | Op::Promote
                            | Op::Talk(Action::ReviewDelivery(_) | Action::DecideDelivery(_))
                    );
                let (service, waiting) = watch::channel(false);
                let cancel = interrupt.subscribe();
                let result = wait_for_action(
                    app.execute(op, value, &mut terminal, service.clone()),
                    Duration::from_secs(if long { 150 } else { 30 }),
                    waiting,
                    cancel,
                );
                tokio::pin!(result);
                loop {
                    tokio::select! {
                        outcome = &mut result => break outcome,
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {
                            for _ in 0..64{
                                if !terminal_input_pending()?{break}
                                let event=event::read()?;
                                let ctrl_c=matches!(event,Event::Key(k) if k.kind!=KeyEventKind::Release && k.modifiers.contains(KeyModifiers::CONTROL) && k.code==KeyCode::Char('c'));
                                if model && (ctrl_c || matches!(event,Event::Key(k) if k.kind==KeyEventKind::Press && k.code==KeyCode::Esc)){
                                    interrupt.send_replace(true);
                                    continue
                                }
                                if ctrl_c{
                                    return Err(io::Error::new(io::ErrorKind::Interrupted,tr("Exited. Check task status before retrying.", "已退出，请在重试前核对任务状态。")));
                                }
                                if (typing || model || matches!(event,Event::Resize(..))) && pending.len()<2048 &&
                                    !matches!(event,Event::Mouse(m) if m.kind==event::MouseEventKind::Moved){
                                    pending.push_back((focus.clone(),event));
                                }
                            }
                        }
                    }
                }
            };
            app.composer.live.clear();
            let failed = result.is_err();
            if let Err(e) = result {
                app.composer.locating = false;
                let e = if e == "service_unreachable_check_receipt" {
                    tr(
                        "The service is unreachable. Check the original receipt before retrying.",
                        "暂时连不上服务，请先核对原回执。",
                    )
                    .to_owned()
                } else if e.contains("review_required_after_upgrade") {
                    tr(
                        "Review the original receipt and submit a new request if needed.",
                        "请核对升级前的原始回执。如需继续，请重新提出请求。",
                    )
                    .to_owned()
                } else {
                    e
                };
                if op == Op::Refresh {
                    app.disconnect_views();
                    app.nav.stream = None;
                    app.room.stream = None;
                }
                app.operation_failed(e);
            }
            // A page can disappear and fall back to the same item. Even
            // then a queued key must not act on a page not yet painted.
            if let Some(draft) = task_draft {
                if !failed {
                    draft.resume(app);
                }
                discard_prepaint_input(app, &mut pending)?;
            }
            let tray = had_tray || app.personal.tray.is_some();
            if op == Op::Personal(personal::Operation::Tray)
                || failed && tray
                || focus != app.focus()
                    && (tray
                        || closing_native
                        || app.personal.panel.is_some()
                        || matches!(app.dialog, Some(Dialog::Confirm(..))))
            {
                discard_prepaint_input(app, &mut pending)?;
            }
        }
    }
    Ok(())
}

pub(super) enum Launch {
    Conversation,
    Legacy,
    QuietAssignments,
}

pub(super) async fn run(launch: Launch) -> Result<()> {
    let mut app = App {
        appearance: appearance::Appearance::load(),
        tab: if matches!(launch, Launch::Legacy) {
            Tab::Home
        } else {
            Tab::Conversation
        },
        quiet_assignments: matches!(launch, Launch::QuietAssignments),
        ..App::default()
    };
    app.reset();
    if options().is_ok_and(|o| o.state_dir.exists() || o.admin_socket.is_some()) {
        match tokio::time::timeout(Duration::from_secs(8), app.refresh()).await {
            Ok(Ok(())) => {}
            _ => {
                app.personal.stream = None;
                app.reset_personal_view(false);
                app.composer.disconnected = true;
                app.notice = tr(
                    "Press R to reconnect or use mpa --legacy.",
                    "按 R 重新连接，旧版可用 mpa --legacy。",
                )
                .into()
            }
        }
    }
    let mut jobs = tokio::task::JoinSet::new();
    loop {
        let mut listener = briefing::Listener::start();
        let result = session(&mut app, &mut listener, &mut jobs).await;
        app.end_assist().await;
        listener.stop().await;
        result.map_err(|e| e.to_string())?;
        if app.quit {
            language::save();
            return Ok(());
        }
        if let Err(e) = memory::run(&[]).await {
            app.dialog = Some(Dialog::Notice(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use KeyCode::{Char, Down, Enter, Esc, Right};

    fn press(app: &mut App, code: KeyCode) -> Option<(Op, String)> {
        app.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn tray_prepaint_exit_never_leaves_following_input_for_the_new_focus() {
        let mut app = App::default();
        let ctrl = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let mut pending = std::collections::VecDeque::from([
            (app.focus(), ctrl),
            (app.focus(), Event::Key(KeyCode::Enter.into())),
        ]);
        discard_prepaint_input(&mut app, &mut pending).unwrap();
        assert!(app.quit && pending.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_service_turn_can_outlive_the_local_action_deadline() {
        use tokio::time::{sleep, Instant};
        let local = Duration::from_secs(30);
        let work = Duration::from_secs(3601);
        let (active, service) = watch::channel(false);
        let (stop, cancel) = watch::channel(false);
        let action = async {
            active.send_replace(true);
            sleep(work).await;
            active.send_replace(false);
            // A stalled refresh after an otherwise healthy turn is still bounded.
            std::future::pending().await
        };
        let start = Instant::now();
        assert!(wait_for_action(action, local, service, cancel)
            .await
            .is_err());
        assert_eq!(start.elapsed(), work + local);

        active.send_replace(true);
        let start = Instant::now();
        let cancel = stop.subscribe();
        let action = async {
            stop.send_replace(true);
            std::future::pending().await
        };
        assert!(wait_for_action(action, local, active.subscribe(), cancel)
            .await
            .is_err());
        assert_eq!(start.elapsed(), Duration::from_secs(15));
    }

    fn project() -> App {
        let mut app = App {
            project: "demo".into(),
            data: json!({
                "board":{"version":4,"enabled":true,"leader":"42","automatic":false,
                    "orders":[{"id":"WO-first","outcome":"Read README","state":"READY"},
                              {"id":"WO-second","outcome":"Check build","state":"SUBMITTED","result":"Tests passed"}]},
                "questions":[{"id":"q-34","prompt":"Proceed?"}],
                "entries":[{"seq":8,"status":"pending","reply":{"summary":"Reorder","operation":{"action":"move","position":2}}}]
            }),
            ..App::default()
        };
        app.switch(Tab::Tasks);
        app
    }

    #[test]
    fn order_owner_captions_do_not_relabel_old_work_with_the_current_seat_name() {
        let mut app = project();
        app.data["board"]["display_names"] = json!({"42":"Leader","2":"Successor"});
        app.data["board"]["orders"] = json!([
            {"id":"goal","owner":"42","owner_verified":true,"state":"WAITING"},
            {"id":"old","parent":"goal","owner":"2","owner_verified":false,"state":"LOCKED"},
            {"id":"closed","parent":"goal","owner":"2","owner_verified":false,"state":"CANCELLED"},
            {"id":"legacy","parent":"goal","owner":"2","state":"ACCEPTED"},
            {"id":"reassigned","parent":"goal","owner":"2","owner_verified":true,"state":"READY"}
        ]);
        // Older services could also look up a progress card's name by number alone.
        app.data["progress"] = json!({"cards":[
            {"id":"legacy","owner":"2","display_name":"Successor","phase":"accepted"}
        ]});
        for tab in [Tab::Tasks, Tab::Conversation] {
            app.switch(tab);
            let detail = |id: &str| &app.rows.iter().find(|r| r.id == id).unwrap().detail;
            for id in ["old", "closed", "legacy"] {
                let row = detail(id);
                assert!(
                    row.contains("#2") && row.contains(tr("Identity unverified", "身份未核实")),
                    "{row}"
                );
                assert!(!row.contains("Successor"), "{row}");
            }
            assert!(detail("goal").contains("Leader #42"));
            assert!(detail("reassigned").contains("Successor #2"));
        }
    }

    #[tokio::test]
    async fn more_requires_the_original_instance_even_if_the_server_ignores_it() {
        use axum::{routing::post, Json, Router};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inbox.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let router = Router::new().route(
            "/api/v1/director",
            post(|Json(query): Json<Value>| async move {
                Json(json!({
                    "board":{"version":5,"orders":[],"instance":"second"},
                    "entries":[{"seq":12}], "reports":[{"id":20}],"query":query
                }))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = AdminClient::connect_unix(path);
        let mut app = project();
        app.data["board"]["instance"] = json!("first");
        app.data["reports"] = json!([{"id":14}]);
        assert!(app.get_inbox(&client, "demo", true).await.is_err());
        let fresh = app.get_inbox(&client, "demo", false).await.unwrap();
        assert_eq!(fresh["entries"], json!([{"seq":12}]));
        assert_eq!(fresh["reports"], json!([{"id":20}]));
        assert_eq!(fresh["query"], json!({"action":"inbox","project":"demo"}));
        app.data["board"]["instance"] = json!("second");
        let page = app.get_inbox(&client, "demo", true).await.unwrap();
        assert_eq!(
            page["query"],
            json!({"action":"inbox","project":"demo",
            "expected_instance":"second","after_entry":8,"after_report":14})
        );
        assert_eq!(page["entries"][0]["seq"], 8);
        assert_eq!(page["entries"][1]["seq"], 12);
        assert_eq!(page["reports"], json!([{"id":14},{"id":20}]));
        server.abort();
    }

    #[test]
    fn review_and_inbox_use_distinct_ids_and_explicit_confirmation() {
        let mut app = project();
        press(&mut app, KeyCode::End);
        assert_eq!(app.rows[app.selected].id, "WO-second");
        press(&mut app, Enter);
        press(&mut app, Enter);
        for c in "已验证".chars() {
            press(&mut app, Char(c));
        }
        assert!(press(&mut app, Enter).is_none());
        assert!(matches!(press(&mut app,Char('y')),Some((Op::Accept,note)) if note=="已验证"));
        press(&mut app, Right);
        assert_eq!(app.rows[app.selected].id, "q-34");
        press(&mut app, Enter);
        assert!(matches!(app.dialog, Some(Dialog::Write(Op::Reply, _))));
        press(&mut app, Esc);
        press(&mut app, Down);
        assert_eq!(app.rows[app.selected].id, "8");
        press(&mut app, Enter);
        press(&mut app, Down);
        assert!(press(&mut app, Enter).is_none());
        assert!(matches!(press(&mut app, Char('y')), Some((Op::Reject, _))));
    }

    #[test]
    fn billed_actions_cancel_and_editor_keys_are_literal() {
        let mut app = project();
        press(&mut app, Down);
        press(&mut app, Enter);
        assert!(matches!(app.dialog, Some(Dialog::Confirm(Op::Start, _))));
        assert!(press(&mut app, Enter).is_none());
        assert!(press(&mut app, Esc).is_none());
        assert!(app.dialog.is_none());
        app.data["board"]["automatic"] = json!(true);
        app.switch(Tab::Tasks);
        press(&mut app, Enter);
        for c in "ql中文".chars() {
            press(&mut app, Char(c));
        }
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, Char('原'));
        assert!(press(&mut app, Enter).is_none());
        assert!(matches!(app.dialog,Some(Dialog::Confirm(Op::New,ref s)) if s=="ql原文"));
        assert!(press(&mut app, Char('n')).is_none());
        assert!(!app.quit && app.dialog.is_none());
    }

    #[test]
    fn detail_frame_has_contrast_and_latest_reply_survives_three_goals() {
        let mut app = project();
        app.appearance.saved = agent_channel::theme::Theme::Dark;
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let frame = term.draw(|f| app.draw(f)).unwrap();
        let edge = &frame.buffer[(29, 3)];
        assert!(
            agent_channel::theme::contrast(edge.fg, edge.bg).is_some_and(|v| v >= 3.),
            "{edge:?}"
        );
        app.data["progress"] = json!({"cards":(0..3).map(|i|json!({"id":format!("WO-{i}"),"outcome":"长目标".repeat(100),"phase":"running"})).collect::<Vec<_>>()});
        let history = "前一行内容足够长，需要自动折行。\n".repeat(120);
        app.room.messages =
            vec![json!({"kind":"reply","body":{"text":format!("{history}最新答复")}})];
        app.switch(Tab::Conversation);
        for (width, height) in [(32, 12), (80, 24), (116, 32)] {
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            for (stream, tail) in [
                (String::new(), "最新答复"),
                (format!("{history}流式末行"), "流式末行"),
                (String::new(), "最新答复"),
            ] {
                app.composer.live = stream;
                let frame = term.draw(|f| app.draw(f)).unwrap();
                let text = frame
                    .buffer
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .replace(' ', "");
                assert!(text.contains(tail), "{width}x{height} {text}");
                if app.composer.live.is_empty() {
                    assert!(!text.contains("流式末行"), "{text}");
                }
            }
        }
    }

    #[test]
    fn settings_help_remains_visible_at_compact_and_full_widths() {
        let mut app = project();
        app.switch(Tab::Settings);
        for width in [32, 51, 52, 75, 76, 100] {
            let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let footer = term
                .backend()
                .buffer()
                .content()
                .rchunks(width.into())
                .next()
                .unwrap()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(footer.contains("? Help"), "{width} {footer}");
            assert!(
                footer.contains('L') && footer.contains('Q'),
                "{width} {footer}"
            );
            press(&mut app, Char('?'));
            assert!(matches!(app.dialog, Some(Dialog::Notice(..))));
            press(&mut app, Esc);
            assert!(app.dialog.is_none() && app.tab == Tab::Settings);
        }
    }

    #[test]
    fn renders_narrow_wide_and_resized_views() {
        let mut app = project();
        for (width, height) in [(36, 10), (44, 14), (57, 18), (96, 24)] {
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            app.switch(Tab::Tasks);
            press(&mut app, KeyCode::End);
            term.draw(|f| app.draw(f)).unwrap();
            if width >= 44 {
                let buffer = term.backend().buffer();
                let line = buffer
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>();
                assert!(line.contains("Check build"), "{line}");
            }
            press(&mut app, Enter);
            term.draw(|f| app.draw(f)).unwrap();
            press(&mut app, Esc);
        }
    }

    #[test]
    fn conversation_keeps_evidence_team_questions_and_proposals_on_one_page() {
        let mut app = project();
        app.data["board"]["seats"] = json!({"42":{"harness":"pi"}});
        app.switch(Tab::Conversation);
        assert!(app.rows.iter().any(|r| r.id == "42"));
        assert!(app
            .rows
            .iter()
            .any(|r| r.id == "q-34" && r.ops.contains(&Op::Reply)));
        assert!(app
            .rows
            .iter()
            .any(|r| r.id == "8" && r.ops.contains(&Op::Reject)));
        assert!(app.rows.iter().any(|r| r.id == "WO-second"
            && r.detail.contains("Tests passed")
            && r.ops.contains(&Op::Accept)));
        press(&mut app, Esc);
        press(&mut app, Right);
        assert!(app.tab == Tab::Work);
        press(&mut app, KeyCode::Tab);
        assert!(app.tab == Tab::People);
        press(&mut app, KeyCode::Tab);
        assert!(app.tab == Tab::Settings);
        assert!(app.rows.iter().any(|r| r.ops.contains(&Op::Memory)));
        press(&mut app, Right);
        assert!(app.tab == Tab::Conversation);
    }
}
