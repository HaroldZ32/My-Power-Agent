//! Drafts are local to this terminal and one immutable project instance.
//! Only the explicit project chooser can move a new, unscoped request.
use super::*;
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
pub(super) struct Composer {
    pub draft: Draft,
    pub workspace: bool,
    pub workspace_draft: Draft,
    saved: BTreeMap<(String, String), Draft>,
    pub browsing: bool,
    pub live: String,
    pub reading: reading::Viewport,
    pub menu: Option<Search>,
    // Filtering highlights the first match automatically. Only an actual
    // menu selection or a fully typed command may close the console.
    pub(super) selected_command: bool,
    pasted_query: bool,
    pub locating: bool,
    pub disconnected: bool,
    pub pending_proposal: Option<Value>,
    pub(super) reviewed_proposal: Option<Value>,
    pub(super) assistant: assistant::Session,
    // Ticket metadata only. A panel refresh cannot discard a cancellation.
    pub(super) assist_active: Vec<agent_channel::admin_client::assistant::Ticket>,
}

#[derive(Default)]
pub(super) struct Draft {
    pub(super) revision: u64,
    pub editor: Editor,
    mention: Option<Mention>,
    // Clipboard, history, and model suggestions require a fresh preview
    // before transfer, regardless of the words in the draft.
    pub(super) review_transfer: bool,
    // Attachments stay with this draft when changing contacts or workspace.
    pub(super) local_sources: Vec<String>,
    pub(super) assist_ticket: Option<agent_channel::admin_client::assistant::Ticket>,
    // A lost receipt can outlive every authorized display. Keep the key, never
    // the page or the previous request body, with the instance-scoped draft.
    pending_requests: BTreeMap<String, String>,
    pub(super) inquiry: Option<(String, Value)>,
    history: VecDeque<String>,
    recalled: Option<(usize, Editor)>,
    mode: Option<Action>,
}

// Only a menu gesture can produce a binding. Editing the selected span
// invalidates it, including when the user types the same bytes back.
enum Mention {
    Bound { end: usize, reference: Value },
    Expired,
}

impl Draft {
    pub(super) fn expire_mention(&mut self) {
        if self.mention.is_some() {
            self.mention = (!self.editor.text.is_empty()).then_some(Mention::Expired);
        }
    }

    fn edit(&mut self, apply: impl FnOnce(&mut Editor)) {
        let old = (self.editor.cursor, self.editor.text.len());
        apply(&mut self.editor);
        if old.1 != self.editor.text.len() {
            self.revision += 1;
        }
        if old.1 != self.editor.text.len()
            && matches!(self.mention,
            Some(Mention::Bound{end,..}) if self.editor.cursor.min(old.0) < end)
        {
            self.expire_mention();
        }
        if self.editor.text.is_empty() {
            self.mention = None;
        }
    }

    pub(super) fn mention(&self, board: &Value) -> Result<Option<Value>> {
        match &self.mention {
            None => Ok(None),
            Some(Mention::Bound { reference, .. })
                if reference["agent_id"].is_string()
                    && reference["member_ref"].is_string()
                    && board["member_refs"][text(&reference["agent_id"])] == *reference =>
            {
                Ok(Some(reference.clone()))
            }
            _ => Err(tr(
                "Select one current team member again, or clear the draft.",
                "请重新选择一位在任成员，或清空草稿。",
            )
            .into()),
        }
    }

    pub fn action(&self) -> Action {
        self.mode.unwrap_or(Action::Write)
    }

    pub(super) fn recall(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        self.expire_mention();
        self.revision += 1;
        let (index, original) = self
            .recalled
            .take()
            .unwrap_or_else(|| (0, std::mem::take(&mut self.editor)));
        let next = if older {
            (index + 1).min(self.history.len())
        } else {
            index.saturating_sub(1)
        };
        if next == 0 {
            self.editor = original;
        } else {
            let text = self.history[next - 1].clone();
            self.editor = Editor {
                cursor: text.len(),
                text,
            };
            self.review_transfer = true;
            self.recalled = Some((next, original));
        }
    }

    pub(super) fn identify_request(&mut self, request: &mut Value) -> Result<()> {
        let digest = sha256_hex(&request.to_string());
        let id = match self.pending_requests.entry(digest) {
            std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(mint_random_hex(16).map_err(|e| e.to_string())?)
            }
        };
        request["request_id"] = json!(id);
        Ok(())
    }

    pub(super) fn received(&mut self, id: &Value) {
        if let Some(id) = id.as_str() {
            self.pending_requests.retain(|_, pending| pending != id);
        }
    }

    pub fn sent(&mut self, action: Action, value: &str) {
        if action == self.action() && self.editor.text.trim() == value {
            if action != Action::Private && self.history.front().is_none_or(|t| t != value) {
                self.history.push_front(value.to_owned());
                self.history.truncate(50);
            }
            self.revision += 1;
            self.editor = Editor::default();
            self.mention = None;
            self.mode = None;
            self.review_transfer = false;
            self.local_sources.clear();
            self.recalled = None;
        }
    }
}

#[derive(Clone)]
pub(super) enum Choice {
    Contact(Value),
    Personal(personal::Operation, Value),
    Related(Op, Value),
    Suggestion(String),
    Mention(String, Value),
    Perform(Op),
    Settings,
    Help,
    Exit,
    Fold(String),
    NoFold,
}

pub(super) struct Search {
    pub contacts: bool,
    pub mention: bool,
    pub query: String,
    pub selected: usize,
    pub(super) options: Vec<(String, Choice)>,
}

impl Search {
    pub fn matches(&self) -> Vec<&(String, Choice)> {
        let filter = self.query.to_lowercase();
        let mut hits: Vec<_> = self
            .options
            .iter()
            .filter(|(label, choice)| match filter.strip_prefix("fold ") {
                Some(query) if !self.contacts && !self.mention => {
                    matches!(choice, Choice::Fold(_) | Choice::NoFold)
                        && label.to_lowercase().contains(query.trim())
                }
                _ => label.to_lowercase().contains(&filter),
            })
            .collect();
        if !filter.is_empty() {
            hits.sort_by_key(|(label, _)| !label.trim_start_matches('/').starts_with(&filter));
        }
        hits
    }

    pub fn insert(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.selected = 0;
    }
}

impl App {
    pub(super) fn exit_selected(&self, menu: &Search) -> bool {
        self.composer.selected_command || (!self.composer.pasted_query && menu.query == "exit")
    }

    pub(super) fn editing(&self) -> bool {
        self.tab == Tab::Conversation && self.conference.is_none() && !self.composer.browsing
    }

    pub(super) fn scope_changed(&mut self, project: &str, instance: &str) {
        let previous = (
            self.project.clone(),
            text(&self.data["board"]["instance"]).to_owned(),
        );
        let next = (project.to_owned(), instance.to_owned());
        self.composer.disconnected = false;
        if next == previous {
            // Do not drop the command menu under a pending Enter on refresh.
            return;
        }
        self.composer.menu = None;
        self.composer.draft.expire_mention();
        self.composer.assistant = assistant::Session::default();
        self.composer.reading = reading::Viewport::default();
        self.nav.reset_conversation();
        self.composer.pending_proposal = None;
        self.composer.reviewed_proposal = None;
        let mut current = self.composer.saved.remove(&next).unwrap_or_default();
        let mut leaving = std::mem::take(&mut self.composer.draft);
        if std::mem::take(&mut self.composer.locating)
            && previous.0.is_empty()
            && !project.is_empty()
        {
            if current.editor.text.is_empty() {
                current.editor = std::mem::take(&mut leaving.editor);
                current.review_transfer = std::mem::take(&mut leaving.review_transfer);
                current.mode = leaving.mode.take();
                leaving.recalled = None;
            } else {
                self.notice = tr("Draft retained in All projects", "原草稿仍在全部项目").into();
            }
        }
        self.composer.saved.insert(previous, leaving);
        self.composer.draft = current;
    }

    pub(super) fn search(&mut self, mention: bool) {
        self.composer.selected_command = false;
        self.composer.pasted_query = false;
        let mut options = Vec::new();
        if mention {
            let mut names = BTreeMap::new();
            if let Some(p) = self.projects.iter().find(|p| p.name == self.project) {
                for member in &p.members {
                    names.insert(member.agent_id.clone(), member.agent_name.clone());
                }
            }
            if let Some(seats) = self.data["board"]["seats"].as_object() {
                for (id, seat) in seats {
                    let name = self.data["board"]["display_names"][id]
                        .as_str()
                        .unwrap_or_else(|| text(&seat["display_name"]));
                    if !name.is_empty() {
                        names.insert(id.clone(), name.to_owned());
                    } else {
                        names.entry(id.clone()).or_default();
                    }
                }
            }
            for (id, name) in names {
                options.push((
                    format!("@{id}  {name}"),
                    Choice::Mention(id.clone(), self.data["board"]["member_refs"][&id].clone()),
                ));
            }
        } else if self.direct.open() {
            use direct::Operation::*;
            for (alias, op, label) in [
                (
                    "switch",
                    Contacts,
                    tr("Ctrl+D Switch contact", "Ctrl+D 切换联系人"),
                ),
                ("read", Ack, tr("Ctrl+A Mark read", "Ctrl+A 标为已读")),
                (
                    "idle",
                    Authorize,
                    tr("Ctrl+W Idle replies", "Ctrl+W 空闲回复"),
                ),
                ("inquiry", Inquiry, tr("Ctrl+F Inquiry", "Ctrl+F 代问")),
                ("revoke", Revoke, tr("Ctrl+X Revoke", "Ctrl+X 撤销")),
                ("refresh", Update, tr("Ctrl+R Refresh", "Ctrl+R 刷新")),
            ] {
                options.push((
                    format!("/{alias}  {label}"),
                    Choice::Perform(Op::Direct(op)),
                ));
            }
        } else {
            let mut add = |alias: &str, op: Op| {
                let mut label = format!("/{alias}  {}", op.label());
                if let Op::Personal(action) = op {
                    if let Some(reason) = self.personal_block(action) {
                        label.push_str(&format!(" · {reason}"));
                    }
                }
                options.push((label, Choice::Perform(op)))
            };
            use conversation::Section;
            for (section, _) in &self.room.sections {
                let alias = match section {
                    Section::Messages => "messages",
                    Section::Meetings => "meeting",
                    Section::Matters => "matters",
                    Section::Deliveries => "delivery",
                    Section::Orders => "tasks",
                    Section::Team => "team",
                    Section::Inbox => "inbox",
                    Section::Help if self.personal_home() => continue,
                    Section::Help => "help",
                };
                add(alias, Op::Talk(Action::Jump(*section)));
            }
            if self.capability("work.overview.v1") {
                add("work", Op::Work);
                add("people", Op::People);
                for (name, section) in [
                    ("tasks", Section::Orders),
                    ("team", Section::Team),
                    ("meeting", Section::Meetings),
                ] {
                    if !self.room.sections.iter().any(|(s, _)| *s == section) {
                        add(name, Op::Talk(Action::Jump(section)));
                    }
                }
            } else if self.meeting_center_available() {
                add("meeting", Op::Talk(Action::Jump(Section::Meetings)));
            }
            add("project", Op::Talk(Action::Projects));
            if self.personal_home() {
                if self.personal.secretary() && self.capability("work.links.v1") {
                    add("links", Op::Personal(personal::Operation::Related));
                    add("suggest", Op::Personal(personal::Operation::Suggest));
                }
                use personal::Operation::*;
                if self.personal.secretary() {
                    add("source", Op::Personal(Source));
                    add("clear-sources", Op::Personal(ClearSources));
                }
                for (alias, op) in [
                    ("pending", Pending),
                    ("revoke", Revoke),
                    ("receipts", Records),
                    ("switch", Contacts),
                    ("profile", Profiles),
                    ("org-chat", Defaults),
                ] {
                    add(alias, Op::Personal(op));
                }
                if self.capability("personal.requests.v1") && self.capability("work.overview.v1") {
                    add("decisions", Op::Personal(Decisions));
                }
                add("desk", Op::Personal(personal::Operation::Workspace));
                add("clear", Op::Personal(personal::Operation::Clear));
                add("history", Op::Personal(personal::Operation::Restore));
            } else {
                add("home", Op::Talk(Action::All));
            }
            if self.intake_supported() {
                add("new", Op::Intake);
                add("drafts", Op::Drafts);
            } else {
                add("new", Op::Add);
            }
            if self.data["cards_supported"] == true || self.personal_home() {
                add("private", Op::Talk(Action::Private));
                add("status", Op::Preview);
            } else {
                add("status", Op::Refresh);
            }
            add("briefing", Op::Briefing);
            if !self.project.is_empty() {
                add("briefing-on", Op::BriefingPick(briefing::Pick::Set(true)));
                add("briefing-off", Op::BriefingPick(briefing::Pick::Set(false)));
            }
            add("coordinate", Op::Coordination);
            add("scope", Op::ScopeMenu);
            add("dm", Op::Direct(direct::Operation::Contacts));
            if self.data["action_caps"].is_object() {
                add("actions", Op::Actions);
            }
            add("write", Op::Talk(Action::Write));
            add("chat", Op::Talk(Action::Chat));
            add("ask", Op::Talk(Action::ModelChat));
            if !self.project.is_empty() && self.capability("secretary.inquiries.v1") {
                add("inquiry", Op::Inquiry(false));
            }
            if !self.project.is_empty() {
                add("assist", Op::Assist(assistant::Step::Open));
                add("assist-receipt", Op::Assist(assistant::Step::Receipt));
                add("draft-receipt", Op::DraftReceipt);
                add("assist-proposals", Op::Assist(assistant::Step::Proposals));
            }
            add("local", Op::Local);
            add("track", Op::Talk(Action::Track));
            if !self.project.is_empty() {
                for (alias, op) in [("start", Op::Start), ("stop", Op::Stop), ("task", Op::New)] {
                    let b = &self.data["board"];
                    let queue_action = b["instance"].is_string()
                        && match op {
                            Op::Start => b["stopped"] == true || b["automatic"] == false,
                            Op::Stop => b["stopped"] == false,
                            _ => false,
                        };
                    if queue_action || self.rows.iter().any(|row| row.ops.contains(&op)) {
                        add(alias, op);
                    }
                }
            }
            if self.staffing_supported() && self.data["board"]["instance"].is_string() {
                add("staff", Op::Staffing);
                if self.delegation_supported() {
                    add("delegate", Op::Delegations);
                }
            }
            add("availability", Op::Availability);
            add("model", Op::Models);
            add("theme", Op::Theme);
            if !self.personal_home() {
                options.extend(self.work_choices());
                options.extend(self.draft_choices());
            }
            options.push((
                format!("/settings  {}", tr("Settings", "配置")),
                Choice::Settings,
            ));
            if self.personal_home() {
                for turn in self.personal.order_questions() {
                    options.push((
                        format!("/answer  {}", requests::order_line(&turn["order_receipt"])),
                        Choice::Personal(
                            personal::Operation::AnswerOrder,
                            turn["request_id"].clone(),
                        ),
                    ));
                }
            }
        }
        if !mention {
            if self.personal_home() || self.direct.open() {
                options.push((
                    format!("/help  {}", tr("Keyboard help", "键盘帮助")),
                    Choice::Help,
                ));
            }
            if self.personal_home() {
                options.push((
                    format!("/exit  {}", tr("Quit console", "退出终端")),
                    Choice::Exit,
                ));
            }
            let reading = if self.direct.open() {
                &self.direct.reading
            } else if self.personal_home() {
                &self.personal.reading
            } else {
                &self.composer.reading
            };
            if reading.choices.is_empty() {
                options.push((
                    format!("/fold  {}", tr("Nothing to fold", "暂无可折叠内容")),
                    Choice::NoFold,
                ));
            }
            for (label, id) in &reading.choices {
                options.push((label.clone(), Choice::Fold(id.clone())));
            }
        }
        self.composer.menu = Some(Search {
            contacts: false,
            mention,
            query: String::new(),
            selected: 0,
            options,
        });
    }

    pub(super) fn menu_key(&mut self, code: KeyCode) -> Option<(Op, String)> {
        use KeyCode::*;
        let mut menu = self.composer.menu.take()?;
        match code {
            Esc => return None,
            Backspace if menu.query.is_empty() => return None,
            Backspace => {
                menu.query.pop();
                menu.selected = 0;
                self.composer.selected_command = false;
                if menu.query.is_empty() {
                    self.composer.pasted_query = false;
                }
            }
            Tab if !self.exit_selected(&menu)
                && matches!(menu.matches().get(menu.selected), Some((_, Choice::Exit))) =>
            {
                self.composer.selected_command = true;
            }
            Up | Down | Tab => {
                self.composer.selected_command = true;
                menu.selected = if code == Up {
                    menu.selected.saturating_sub(1)
                } else {
                    (menu.selected + 1) % menu.matches().len().max(1)
                };
            }
            Char(c)
                if !menu.contacts
                    && menu.query.is_empty()
                    && c == (if menu.mention { '@' } else { '/' }) =>
            {
                self.composer
                    .draft
                    .edit(|editor| editor.insert(&c.to_string()));
                return None;
            }
            Char(c) => {
                self.composer.selected_command = false;
                menu.insert(&c.to_string());
            }
            Enter => {
                if !self.direct.open()
                    && !menu.contacts
                    && !menu.mention
                    && menu.query.eq_ignore_ascii_case("delegate")
                {
                    return self.begin(Op::Delegations);
                }
                if !self.direct.open()
                    && !menu.contacts
                    && !menu.mention
                    && menu.query.eq_ignore_ascii_case("run")
                {
                    self.dialog = Some(Dialog::Notice(
                        tr(
                            "This command was retired. Update the client and dispatch a goal.",
                            "此命令已退役。请升级客户端后直接交办目标。",
                        )
                        .into(),
                    ));
                    return None;
                }
                if let Some((_, choice)) = menu.matches().get(menu.selected) {
                    match choice.clone() {
                        Choice::Personal(op, v) => return Some((Op::Personal(op), v.to_string())),
                        Choice::Contact(peer) => {
                            return Some((Op::Direct(direct::Operation::Open), peer.to_string()))
                        }
                        Choice::Related(op, target) => return Some((op, target.to_string())),
                        Choice::Suggestion(value) => {
                            self.composer.draft.review_transfer = true;
                            self.composer.draft.edit(|editor| editor.insert(&value));
                        }
                        Choice::Mention(id, reference) => {
                            let draft = &mut self.composer.draft;
                            draft.editor.insert(&format!("@{id} "));
                            draft.mention = Some(
                                if matches!(draft.mention, Some(Mention::Bound { .. }))
                                    || reference["agent_id"] != id
                                    || self.data["board"]["member_refs"][&id] != reference
                                {
                                    Mention::Expired
                                } else {
                                    Mention::Bound {
                                        end: draft.editor.cursor - 1,
                                        reference,
                                    }
                                },
                            );
                        }
                        Choice::Perform(Op::Talk(
                            a @ (Action::Write
                            | Action::Chat
                            | Action::Private
                            | Action::ModelChat
                            | Action::Track),
                        )) => {
                            self.composer.draft.mode = Some(a);
                        }
                        Choice::Perform(op) => return self.begin(op),
                        Choice::Settings => self.switch(self::Tab::Settings),
                        Choice::Help => self.page_help(),
                        Choice::Exit if self.exit_selected(&menu) => self.quit = true,
                        Choice::Exit => self.composer.menu = Some(menu),
                        Choice::Fold(id) if self.direct.open() => self.direct.reading.toggle(id),
                        Choice::Fold(id) if self.personal_home() => {
                            self.personal.reading.toggle(id)
                        }
                        Choice::Fold(id) => self.composer.reading.toggle(id),
                        Choice::NoFold => {
                            self.notice = tr("Nothing to fold", "暂无可折叠内容").into()
                        }
                    }
                    return None;
                }
            }
            _ => {}
        }
        self.composer.menu = Some(menu);
        None
    }

    pub(super) fn compose_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let home = self.personal_home();
        let tray_available =
            home && self.personal.secretary() && self.capability("personal.matters.v1");
        let draft = &mut self.composer.draft;
        match key.code {
            F(7) if tray_available => {
                return Some((Op::Personal(personal::Operation::Tray), "open".into()));
            }
            F(4) | F(5) if home => self.outbox_control(key.code == F(5)),
            F(6) if home && self.personal.secretary() && !self.personal.ready.is_empty() => {
                return Some((Op::Personal(personal::Operation::Ready), String::new()));
            }
            Esc if home && self.personal.interrupt_target().is_some() => {
                let (op, value) = self.personal.interrupt_target()?;
                return Some((Op::Personal(op), value));
            }
            Char('l') if ctrl && home => {
                return Some((Op::Personal(personal::Operation::Clear), String::new()))
            }
            PageUp if home => {
                if self.personal.reading.page_up() && self.personal.next.is_some() {
                    return Some((Op::Personal(personal::Operation::Older), String::new()));
                }
            }
            PageDown if home => self.personal.reading.page_down(),
            Char('f') if ctrl => {
                self.search(false);
                self.composer.menu.as_mut()?.insert("fold ");
            }
            Esc if home && !self.personal.secretary() => {
                return Some((Op::Personal(personal::Operation::Open), "null".into()))
            }
            Esc => {
                self.composer.browsing = true;
            }
            Char('n' | 'j') if ctrl => draft.edit(|editor| editor.multiline("\n")),
            Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                draft.edit(|editor| editor.multiline("\n"))
            }
            Char('?') if !ctrl && draft.editor.text.is_empty() => self.page_help(),
            Char('o') if ctrl && home => {
                return self.begin(Op::Personal(personal::Operation::Pending))
            }
            Char('o') if ctrl => self.show_links(),
            Char('g') if ctrl => {
                let goals = items(&self.data["progress"]["cards"])
                    .iter()
                    .filter(|v| v["parent"].is_null())
                    .map(|v| {
                        format!(
                            "{}\n{}",
                            text(&v["outcome"]),
                            conversation::cards::board_progress(&self.data["board"], v)
                        )
                    })
                    .collect::<Vec<_>>();
                self.dialog = Some(Dialog::Notice(if goals.is_empty() {
                    tr("No goals. /task to start.", "暂无目标，使用 /task 开始。").into()
                } else {
                    goals.join("\n\n")
                }));
            }
            Char('y') if ctrl => return self.review_proposal(),
            Char('k') if ctrl => self.search(false),
            Char('d') if ctrl && home => {
                return self.begin(Op::Personal(personal::Operation::Contacts))
            }
            Char('d') if ctrl => return self.begin(Op::Direct(direct::Operation::Contacts)),
            Char('p') if ctrl && !home => self.choose_project(),
            Char('r') if ctrl => return Some((Op::Refresh, String::new())),
            Char(_) if ctrl => {}
            Char('@')
                if !home
                    && draft.editor.text[..draft.editor.cursor]
                        .chars()
                        .next_back()
                        .is_none_or(char::is_whitespace) =>
            {
                self.search(true)
            }
            Char('?') if draft.editor.text.is_empty() => self.page_help(),
            Char('/') if draft.editor.text.is_empty() => self.search(false),
            Up | Down => draft.recall(key.code == Up),
            PageUp => {
                self.composer.reading.page_up();
            }
            PageDown => self.composer.reading.page_down(),
            Enter => {
                let value = draft.editor.text.trim().to_owned();
                if value.is_empty() {
                    return None;
                }
                if home && value == "/exit" {
                    // Bracketed paste edits the draft, never the command menu.
                    self.notice = tr(
                        "To quit, select /exit in Ctrl+K",
                        "请按 Ctrl+K 选择 /exit 退出",
                    )
                    .into();
                    return None;
                }
                let action = draft.action();
                if home && action == Action::Write {
                    return self.send_personal(value);
                }
                if self.project.is_empty() {
                    self.composer.locating = true;
                    if self.projects.is_empty() {
                        return self.begin(Op::Add);
                    }
                    let mut projects = (0..self.projects.len()).map(Op::Open).collect::<Vec<_>>();
                    projects.push(Op::Add);
                    self.dialog = Some(Dialog::Pick(projects, 0));
                } else if action == Action::Write {
                    return Some((Op::Preview, value));
                } else if action.hosted() && !self.room.status["policy"]["secretary"].is_object() {
                    return self.begin(Op::Talk(action));
                } else {
                    self.dialog = Some(Dialog::Confirm(Op::Talk(action), value));
                }
            }
            code => draft.edit(|editor| editor.edit(code)),
        }
        None
    }

    pub(super) fn paste(&mut self, value: &str) {
        if let Some(tray) = &mut self.personal.tray {
            tray.paste(value);
            return;
        }
        if let Some(panel) = &mut self.personal.panel {
            panel.paste(value);
            return;
        }
        if self.appearance.showing() {
            return;
        }
        if let Some(panel) = &mut self.models {
            panel.paste(value);
            return;
        }
        if let Some(panel) = &mut self.staffing {
            panel.paste(value);
            return;
        }
        if let Some(panel) = &mut self.intake {
            panel.paste(value);
        } else if let Some(menu) = &mut self.composer.menu {
            self.composer.selected_command = false;
            self.composer.pasted_query = true;
            menu.insert(value);
        } else {
            let editing = self.editing();
            match &mut self.dialog {
                Some(Dialog::Pick(_, index)) => {
                    self.nav.picker.insert(value);
                    *index = 0;
                }
                Some(Dialog::Write(_, editor)) => editor.insert(value),
                Some(Dialog::Action(form)) => form.paste(value),
                Some(Dialog::Targets(form)) => form.paste(value),
                Some(Dialog::Meeting(form)) => form.paste(value),
                None if self.conference.is_some() => self.conference_paste(value),
                None if self.tab == Tab::Work => self.work_paste(value),
                None if self.tab == Tab::People => self.people_paste(value),
                None if editing => {
                    self.composer.draft.review_transfer = true;
                    self.composer.draft.edit(|editor| editor.multiline(value));
                }
                _ => {}
            }
        }
    }
}

impl Editor {
    pub(super) fn multiline(&mut self, value: &str) {
        let value = value
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', " ");
        let clean: String = value
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyCode::{Char, Down, Enter, Esc, Tab as Next, Up};

    fn app() -> App {
        let mut app = App {
            tab: Tab::Conversation,
            project: "demo".into(),
            data: json!({"board":{"instance":"first","seats":{"42":{"display_name":"李英"},"53":{"display_name":"李英"}}}}),
            ..App::default()
        };
        app.room.status = json!({"version":1});
        app.reset();
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        assert!(app.key(KeyEvent::new(code, KeyModifiers::NONE)).is_none());
    }

    fn home() -> App {
        let mut app = App {
            tab: Tab::Conversation,
            ..App::default()
        };
        app.room.status = json!({"capabilities":["personal.chat.v1","personal.dispatch.v2"]});
        app.personal.model = json!({"harness":"pi","model":"fixture"});
        app
    }

    #[test]
    fn dispatch_v2_requires_capability_before_sending_to_an_older_daemon() {
        let mut app = home();
        assert!(app.personal_block(personal::Operation::Send).is_none());
        app.room.status = json!({"capabilities":["personal.chat.v1"]});
        assert!(app.personal_block(personal::Operation::Send).is_some());
    }

    #[test]
    fn exit_requires_an_explicit_command_or_selection_in_the_home_menu() {
        for disconnected in [false, true] {
            let mut app = home();
            app.composer.disconnected = disconnected;
            for c in "/exit".chars() {
                press(&mut app, Char(c));
                assert!(!app.quit);
            }
            press(&mut app, Enter);
            assert!(app.quit && app.dialog.is_none() && app.composer.menu.is_none());
        }
        for partial in ["/exi", "/xit", "/EXIT"] {
            let mut app = home();
            for c in partial.chars() {
                press(&mut app, Char(c));
            }
            press(&mut app, Enter);
            assert!(!app.quit && app.composer.menu.is_some(), "{partial}");
            press(&mut app, Next);
            press(&mut app, Enter);
            assert!(app.quit, "{partial}");
        }
    }

    #[test]
    fn paste_and_draft_text_cannot_quit_or_invoke_an_exit_command() {
        let mut app = home();
        app.paste("/exit\n");
        press(&mut app, Enter);
        assert!(!app.quit && app.composer.draft.editor.text == "/exit\n");
        app.paste("explain this command");
        press(&mut app, Enter);
        assert!(matches!(app.key(KeyEvent::from(Char('y'))),
            Some((Op::Personal(personal::Operation::Send), v)) if v == "/exit\nexplain this command"));

        let mut app = home();
        press(&mut app, Char('/'));
        app.paste("exi");
        press(&mut app, Char('t'));
        press(&mut app, Enter);
        assert!(!app.quit);
        press(&mut app, Down);
        app.paste("\n");
        press(&mut app, Enter);
        assert!(!app.quit);
        press(&mut app, Esc);
        app.paste("keep draft");
        assert!(app
            .key(KeyEvent::new(Char('k'), KeyModifiers::CONTROL))
            .is_none());
        app.paste("exit");
        press(&mut app, Enter);
        assert!(!app.quit);
        press(&mut app, Next);
        press(&mut app, Enter);
        assert!(app.quit && app.composer.draft.editor.text == "keep draft");
    }

    #[test]
    fn freeform_draft_never_selects_an_operation() {
        for raw in ["opaque-input", "/delegate", "3", "/tmp/local-draft"] {
            let mut app = app();
            app.room.status["capabilities"] = json!([
                "secretary.staffing.v1",
                "staffing.recommend.v1",
                "secretary.drafts.v1",
                "secretary.intake.v1"
            ]);
            app.paste(raw);
            assert!(matches!(app.key(KeyEvent::from(Enter)), Some((Op::Preview, v)) if v==raw));
            assert_eq!(app.composer.draft.editor.text, raw);
            assert!(app.dialog.is_none() && app.staffing.is_none() && app.intake.is_none());
        }
    }

    #[test]
    fn legacy_default_input_cannot_dispatch_an_unreviewed_send() {
        for raw in ["还差位搭档，想来一位搭把手", "换模型"] {
            let mut app = app();
            app.paste(raw);
            let (op, value) = app.key(KeyEvent::from(Enter)).expect(raw);
            assert!(op == Op::Preview);
            assert_eq!(value, raw);
            assert_eq!(app.composer.draft.editor.text, raw);
            assert!(app.dialog.is_none());
            app.dialog = Some(Dialog::Write(
                Op::Talk(Action::Write),
                std::mem::take(&mut app.composer.draft.editor),
            ));
            assert!(matches!(
                app.key(KeyEvent::from(Enter)),
                Some((Op::Preview, _))
            ));
        }
    }

    #[test]
    fn menus_paint_both_colors_after_clear_including_empty_results() {
        use agent_channel::theme::Theme;
        use ratatui::{
            backend::TestBackend,
            style::{Color, Modifier},
        };
        for theme in [Theme::Dark, Theme::Light, Theme::High] {
            for sign in ['/', '@'] {
                let mut app = app();
                app.appearance.saved = theme;
                press(&mut app, Char(sign));
                for empty in [false, true] {
                    if empty {
                        app.paste("nonexistent");
                    }
                    let mut term = Terminal::new(TestBackend::new(32, 12)).unwrap();
                    let frame = term.draw(|f| app.draw(f)).unwrap();
                    let mut focus = false;
                    let mut plain = false;
                    for y in 4..10 {
                        for x in 1..31 {
                            let cell = &frame.buffer[(x, y)];
                            if cell.symbol().trim().is_empty() {
                                continue;
                            }
                            assert_ne!(cell.fg, Color::Reset, "missing fg for {sign} at {x},{y}");
                            assert_ne!(cell.bg, Color::Reset, "missing bg for {sign} at {x},{y}");
                            assert_ne!(cell.fg, cell.bg);
                            focus |= cell.symbol() == "›" && cell.modifier.contains(Modifier::BOLD);
                            plain |= !cell.modifier.contains(Modifier::BOLD);
                        }
                    }
                    assert!(plain);
                    assert_eq!(focus, !empty);
                }
            }
        }
    }

    #[test]
    fn reviewed_write_goes_to_the_server_and_display_names_are_from_the_board() {
        let mut app = app();
        app.data["cards_supported"] = json!(true);
        app.data["board"]["display_names"] = json!({"42":"New Name","53":"Other Name"});
        press(&mut app, Char('@'));
        app.paste("New Name");
        assert_eq!(app.composer.menu.as_ref().unwrap().matches().len(), 1);
        press(&mut app, Esc);
        app.paste("补上登录测试");
        let pending = app.key(KeyEvent::new(Enter, KeyModifiers::NONE));
        assert!(pending.is_some() && app.dialog.is_none());
        assert_eq!(app.composer.draft.editor.text, "补上登录测试");
    }

    #[test]
    fn retired_turn_settings_are_absent_and_cannot_dispatch_commands() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.room.status = json!({"capabilities":["personal.chat.v1","personal.dispatch.v2","personal.budget.v1"]});
        app.personal.model = json!({"harness":"pi","model":"fixture"});
        press(&mut app, Char('/'));
        app.paste("budget");
        assert!(app.composer.menu.as_ref().unwrap().matches().is_empty());
        assert!(app.key(KeyEvent::from(Enter)).is_none());
        assert!(app.dialog.is_none() && app.composer.draft.editor.text.is_empty());
    }

    #[test]
    fn search_and_mention_keep_exact_ids_and_never_dispatch_paste() {
        let mut app = app();
        press(&mut app, Char('/'));
        app.paste("chat\n");
        assert!(app.composer.menu.is_some());
        press(&mut app, Enter);
        assert_eq!(app.composer.draft.action(), Action::Chat);
        press(&mut app, Char('@'));
        app.paste("李英");
        assert_eq!(app.composer.menu.as_ref().unwrap().matches().len(), 2);
        press(&mut app, Down);
        press(&mut app, Enter);
        app.paste("/start\r\nq\tY\u{1b}");
        app.key(KeyEvent::new(Char('n'), KeyModifiers::CONTROL));
        app.paste("👨‍👩‍👧");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.composer.draft.editor.text, "@53 /start\nq Y\n");
        assert!(!app.quit && app.dialog.is_none());
        press(&mut app, Enter);
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm(Op::Talk(Action::Chat), _))
        ));
        press(&mut app, Esc);
        assert_eq!(app.composer.draft.editor.text, "@53 /start\nq Y\n");
        assert!(!app.quit);
    }

    #[test]
    fn drafts_history_and_position_follow_the_instance_and_survive_disconnect() {
        let mut app = app();
        app.paste("private");
        app.composer.draft.sent(Action::Write, "private");
        app.paste("draft");
        press(&mut app, Up);
        assert_eq!(app.composer.draft.editor.text, "private");
        press(&mut app, Down);
        app.composer.disconnected = true;
        app.reset();
        assert_eq!(app.composer.draft.editor.text, "draft");
        press(&mut app, Esc);
        app.selected = 1;
        app.scroll = 12;
        app.key(KeyEvent::from(Next));
        app.key(KeyEvent::from(KeyCode::BackTab));
        assert_eq!((app.selected, app.scroll), (1, 12));
        press(&mut app, Esc);
        app.scope_changed("demo", "replacement");
        app.data["board"]["instance"] = json!("replacement");
        press(&mut app, Up);
        assert_eq!(app.composer.draft.editor.text, "");
        app.paste("new");
        app.scope_changed("demo", "first");
        assert_eq!(app.composer.draft.editor.text, "draft");
        press(&mut app, Up);
        assert_eq!(app.composer.draft.editor.text, "private");
    }

    #[test]
    fn intake_precedes_active_project_without_reinterpreting_quoted_text() {
        for raw in [
            "/tmp/example",
            "接入 /tmp/example，补登录",
            "接管新项目 plain",
            "import project plain",
        ] {
            let mut app = app();
            app.room.status = json!({"capabilities":["secretary.intake.v1"]});
            app.paste(raw);
            let result = app.key(KeyEvent::from(Enter));
            assert!(result.is_some() && app.dialog.is_none(), "{raw}");
            assert!(!matches!(result, Some((Op::Talk(_), _))));
        }
    }

    #[test]
    fn home_sends_verbatim_only_to_a_capable_private_service() {
        for value in [
            "给登录项目招两个开发",
            "你好，秘书",
            "先别动",
            "/start",
            "他说‘开工’",
            "谁有空？",
            "确认调序第 1 项",
        ] {
            let mut app = App {
                tab: Tab::Conversation,
                ..Default::default()
            };
            app.paste(value);
            press(&mut app, Enter);
            assert!(app.dialog.is_none() && !app.notice.is_empty());
            app.room.status = json!({"capabilities":["conversation.v1"]});
            press(&mut app, Enter);
            assert!(app.dialog.is_none() && !app.notice.is_empty());
            app.room.status = json!({"capabilities":["personal.chat.v1","personal.dispatch.v2"]});
            press(&mut app, Enter);
            assert_eq!(app.composer.draft.editor.text, value);
            assert!(app.dialog.is_none() && !app.notice.is_empty());
            app.personal.model = json!({"harness":"pi","model":"fixture"});
            press(&mut app, Enter);
            assert!(
                matches!(app.key(KeyEvent::from(Char('y'))), Some((Op::Personal(personal::Operation::Send),raw)) if raw==value)
            );
            assert!(app.dialog.is_none());
            assert!(app
                .key(KeyEvent::new(Char('p'), KeyModifiers::CONTROL))
                .is_none());
            assert!(app.dialog.is_none());
        }
    }

    #[test]
    fn private_preview_pins_the_recipient_and_keeps_local_paths_separate() {
        let mut app = home();
        let op = Op::Personal(personal::Operation::Source);
        assert!(app.begin(op).is_none());
        app.paste("/tmp/local source");
        press(&mut app, Enter);
        assert!(app.composer.draft.editor.text.is_empty());
        assert_eq!(app.composer.draft.local_sources, ["/tmp/local source"]);
        let input = mint_random_hex(12).unwrap();
        app.paste(&input);
        press(&mut app, Enter);
        assert!(
            matches!(&app.dialog,Some(Dialog::Confirm(_,value)) if value.contains(&input) && value.contains("fixture"))
        );
        press(&mut app, Esc);
        assert_eq!(app.composer.draft.editor.text, input);
        press(&mut app, Enter);
        app.personal.model["fingerprint"] = json!("changed");
        press(&mut app, Char('y'));
        assert_eq!(app.composer.draft.editor.text, input);
        press(&mut app, Enter);
        assert!(
            matches!(app.key(KeyEvent::from(Char('y'))), Some((Op::Personal(personal::Operation::Send),raw)) if raw==input)
        );
        app.composer.draft.sent(Action::Write, &input);
        assert!(app.composer.draft.local_sources.is_empty());
    }

    #[test]
    fn explicit_shared_chat_requires_a_destination_without_sending() {
        let mut app = App {
            tab: Tab::Conversation,
            ..App::default()
        };
        app.reset();
        app.composer.draft.mode = Some(Action::Chat);
        app.paste("design the new flow");
        press(&mut app, Enter);
        assert!(matches!(app.dialog, Some(Dialog::Write(Op::Add, _))));
        press(&mut app, Esc);
        app.scope_changed("x", "other");
        assert!(app.composer.draft.editor.text.is_empty());
        app.project = "x".into();
        app.data = json!({"board":{"instance":"other"}});
        app.scope_changed("", "");
        app.project.clear();
        app.data = Value::Null;
        app.projects=serde_json::from_value(json!(["x","y"].map(|n|json!({"name":n,"location":"local","hub_git_path":"","status":"active","members":[],"pending_questions":0,"created_ms":0,"updated_ms":0})))).unwrap();
        press(&mut app, Enter);
        assert!(matches!(app.dialog, Some(Dialog::Pick(_, 0))));
        press(&mut app, Down);
        assert!(matches!(
            app.key(KeyEvent::new(Enter, KeyModifiers::NONE)),
            Some((Op::Open(1), _))
        ));
        app.scope_changed("y", "selected");
        assert_eq!(app.composer.draft.editor.text, "design the new flow");
        assert!(app.dialog.is_none());
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn overview_navigation_preserves_multiline_input_and_question_marks() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.reset();
        for (w, h) in [(32, 12), (80, 24), (144, 40)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            let frame = term.draw(|f| app.draw(f)).unwrap();
            let screen = frame
                .buffer
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(
                screen.contains("Work") && screen.contains("People"),
                "{screen}"
            );
        }
        app.key(KeyEvent::from(KeyCode::Char('?')));
        assert!(app.dialog.is_some());
        app.key(KeyEvent::from(KeyCode::Esc));
        app.paste("进度\nteam");
        app.key(KeyEvent::from(KeyCode::Char('?')));
        for _ in 0..4 {
            app.key(KeyEvent::from(KeyCode::Tab));
        }
        assert!(app.editing());
        assert_eq!(app.composer.draft.editor.text, "进度\nteam?");
    }
}
