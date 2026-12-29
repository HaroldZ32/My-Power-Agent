//! A local conversation and settings share the same reviewed rows as the
//! classic console. Keep the snapshot unchanged for the lifetime of a dialog.
use super::*;
use agent_channel::admin_client::ProjectEventStream;
pub(super) mod cards;
mod delivery;
mod meetings;
pub(super) use meetings::{Conference, Meet, MeetingForm};
mod rows;
pub(super) use rows::timestamp as time_label;
mod targets;
pub(super) use targets::{Choice, TargetForm};
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Room {
    pub(super) status: Value,
    devices: Vec<Value>,
    pub(super) messages: Vec<Value>,
    pub(super) matters: Vec<Value>,
    cursor: u64,
    pub(super) stream: Option<ProjectEventStream>,
    pub(super) sections: Vec<(Section, usize)>,
    retry: Option<(Value, String)>,
    pub(super) action_card: Option<Value>,
    delivery: delivery::Permissions,
    meetings: meetings::Meetings,
    review: Option<delivery::Review>,
    pub(super) targets: Option<Value>,
}

impl Room {
    pub(super) fn forget_request(&mut self, key: &Value) {
        if self.retry.as_ref().is_some_and(|(_, k)| key == k.as_str()) {
            self.retry = None;
        }
    }
    pub(super) fn forget_review(&mut self) {
        self.action_card = None;
        self.review = None;
        self.meetings.proposal = None;
        self.targets = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Section {
    Messages,
    Meetings,
    Deliveries,
    Matters,
    Orders,
    Inbox,
    Team,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Access {
    Read,
    Notes,
    Approvals,
    Work,
    DeliveryView,
    DeliveryConfirm,
    MeetingRead,
    MeetingSpeak,
    MeetingDecide,
    MeetingFull,
}

impl Access {
    fn permissions(self) -> Value {
        match self {
            Self::MeetingRead => json!(["read", "meeting_read"]),
            Self::MeetingSpeak => json!(["read", "meeting_read", "meeting_speak"]),
            Self::MeetingDecide => json!(["read", "meeting_read", "meeting_decide"]),
            Self::MeetingFull => json!(["read", "meeting_read", "meeting_speak", "meeting_decide"]),
            Self::Read => json!(["read"]),
            Self::Notes => json!(["read", "chat", "track", "revise", "cancel", "finish"]),
            Self::Approvals => json!(["read", "confirm"]),
            Self::Work => json!(["read", "create", "answer", "move", "rework"]),
            Self::DeliveryView => json!(["read", "delivery_read"]),
            Self::DeliveryConfirm => json!(["read", "delivery_read", "delivery_confirm"]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Action {
    Projects,
    Meeting(Meet),
    All,
    Jump(Section),
    Write,
    Private,
    Chat,
    ModelChat,
    Follow,
    AskFollow,
    Inspect,
    Track,
    Revise,
    Finish,
    Cancel,
    Decide(bool),
    Prepare(Choice),
    CheckTargets,
    SaveTargets,
    ReviewDelivery(bool),
    DecideDelivery(bool),
    Host(&'static str, Option<HarnessKind>),
    Model(&'static str),
    DefaultModel(&'static str),
    Grant(bool),
    Pair(Access),
    Revoke,
}

impl Action {
    pub(super) fn label(self) -> &'static str {
        use Action::*;
        match self {
            Meeting(m) => m.label(),
            Jump(Section::Meetings) => tr("Requirement meetings", "需求会议"),
            Pair(Access::MeetingRead) => tr("View meetings", "查看会议"),
            Pair(Access::MeetingSpeak) => tr("View and speak in meetings", "查看会议和发言"),
            Pair(Access::MeetingDecide) => tr("View and decide in meetings", "查看会议并决定"),
            Pair(Access::MeetingFull) => {
                tr("View, speak and decide in meetings", "查看会议、发言和决定")
            }
            Projects => tr("Switch project", "切换项目"),
            All => tr("Private chat", "一对一对话"),
            Jump(Section::Messages) => tr("Messages", "近期消息"),
            Jump(Section::Deliveries) => tr("Deliveries and receipts", "交付与回执"),
            Jump(Section::Matters) => tr("Open matters", "跟踪事项"),
            Jump(Section::Orders) => tr("Tasks and evidence", "工单和证据"),
            Jump(Section::Inbox) => tr("Questions, reports and proposals", "请示、报告和提案"),
            Jump(Section::Team) => tr("Team", "团队"),
            Jump(Section::Help) => tr("Get started", "入门与示例"),
            Write => tr("Delegate or check progress", "交办或查询进度"),
            Private => tr("Local private note", "本机私聊"),
            Chat => tr("Leave a message", "只记录消息"),
            ModelChat => tr("Ask the configured model", "请配置的模型回答"),
            Follow => tr("Quote and reply", "引用并回复"),
            AskFollow => tr("Ask the model about this", "引用并请模型回答"),
            Inspect => tr("View original record", "查看原始记录"),
            Track => tr("Track a matter", "添加待办"),
            Revise => tr("Edit goal", "修改目标"),
            Finish => tr("Mark done", "办结"),
            Cancel => tr("Stop tracking", "撤销跟踪"),
            Decide(true) => tr("Confirm action", "确认办理"),
            Decide(false) => tr("Decline action", "拒绝办理"),
            Prepare(choice) => choice.label(),
            CheckTargets => tr("Check destinations", "核对交付目标"),
            SaveTargets => tr("Send to the Leader", "交给 Leader 准备"),
            ReviewDelivery(true) => tr("Review for approval", "核对后授权"),
            ReviewDelivery(false) => tr("Review to decline", "核对后拒绝"),
            DecideDelivery(true) => tr("Authorize delivery", "授权交付"),
            DecideDelivery(false) => tr("Decline delivery", "拒绝交付"),
            Host(_, Some(tool)) => tool.as_str(),
            Host(_, None) => tr("Remove selection", "取消指定宿主"),
            Model(_) => tr("Choose model", "指定模型"),
            DefaultModel(_) => tr("Use host default", "使用宿主默认模型"),
            Grant(true) => tr("Allow delegation here", "允许本项目直办"),
            Grant(false) => tr("Revoke delegation", "撤销本项目直办"),
            Pair(Access::Read) => tr("Read only", "只读"),
            Pair(Access::Notes) => tr("Messages and matters", "聊天与跟踪"),
            Pair(Access::Approvals) => tr("Review and decide", "查看与确认"),
            Pair(Access::Work) => tr("Manage tasks", "办理工单"),
            Pair(Access::DeliveryView) => tr("View deliveries", "查看交付与回执"),
            Pair(Access::DeliveryConfirm) => tr("Authorize deliveries", "查看并授权交付"),
            Revoke => tr("Revoke device", "撤销设备"),
        }
    }

    pub(super) fn prompt(self) -> Option<&'static str> {
        use Action::*;
        Some(match self {
            Meeting(m) => return m.prompt(),
            Write => tr(
                "e.g. status app, or assign a goal in Chinese",
                "例如「进度怎么样？」或「交办 补齐登录测试」",
            ),
            Private => tr("Save only in local history", "只记入本机记录"),
            Chat | Follow => tr("Shared message · no model call", "共享消息，不调用模型"),
            ModelChat | AskFollow => tr("Your question for the model", "输入要发送给模型的问题"),
            Track | Revise => tr("What do you want to follow up?", "要跟进什么？"),
            Model(_) => tr(
                "Model name supported by this host",
                "输入宿主支持的模型名称",
            ),
            Pair(_) => tr(
                "Label for this device · 24 hours",
                "设备名称，有效期 24 小时",
            ),
            _ => return None,
        })
    }

    pub(super) fn hosted(self) -> bool {
        matches!(self, Self::ModelChat | Self::AskFollow)
    }

    pub(super) fn confirm_input(self) -> bool {
        !matches!(
            self,
            Self::Chat | Self::Follow | Self::Track | Self::Meeting(Meet::Version)
        )
    }

    pub(super) fn warning(self) -> &'static str {
        use Action::*;
        match self{
            Meeting(m)=>m.warning(),
            Pair(Access::MeetingFull|Access::MeetingDecide)=>tr("Use only on your own device. This token can make project decisions as user 0 for 24 hours.","仅限本人设备。持令牌者可在 24 小时内代表用户 0 决定本项目的会议问题。"),
            Pair(Access::MeetingRead|Access::MeetingSpeak)=>tr("Share original meeting discussions and minutes for 24 hours?","允许设备在 24 小时内查看本项目的完整讨论和纪要？"),
            Write=>tr("Review the project and scope before sharing.","请核对项目及范围后再共享。"),
            Private=>tr("Save only on this machine? No model call or shared message.","仅保存到本机？不调用模型，不对外共享。"),
            Chat|Follow=>tr("Share your words with project readers? No model call.","向本项目读者共享原话？不调用模型。"),
            Track =>tr("Shared with this project. No model call.", "本项目共享，不调用模型。"),
            ModelChat|AskFollow=>tr("Send shared context and your question, and allow the model to read team names, roles and workload this turn?","发送共享上下文和问题，并允许模型本轮查阅团队姓名、角色和负载？"),
            Decide(true)=>tr("Approve the reviewed operation?","同意这项操作？"),
            Decide(false)=>tr("Decline this operation? This decision is final.","拒绝这项操作？决定后无法反向操作。"),
            SaveTargets=>tr("Queue a read-only task for the Leader? Each delivery still needs approval.","给 Leader 排一张只读准备单？每项交付仍需单独授权。"),
            DecideDelivery(true)=>tr("Authorize only the listed steps?","仅授权下列交付动作？"),
            DecideDelivery(false)=>tr("Cancel the remaining steps? Published results stay in place.","取消这张交付单的剩余步骤？已发布的内容保留。"),
            Grant(true)=>tr("Grant the displayed actions for this project? Automatic runs need confirmation.","允许本项目按下列授权办理？开启自动执行还需确认。"),
            Grant(false)=>tr("Invalidate pending delegation. Completed work stays recorded.","撤销本项目授权，已完成的操作保留回执。"),
            Host(..)|Model(..)|DefaultModel(..)=>tr("Change this service only. Pending requests using the previous settings become stale.","只修改这项服务。旧配置下尚未执行的请求将失效。"),
            Pair(Access::DeliveryConfirm)=>tr("Use only on your own device. This token can authorize writes and cancel deliveries as user 0 for 24 hours.","仅限本人设备。持令牌者可在 24 小时内代表用户 0 授权写入目标或取消交付。"),
            Pair(Access::DeliveryView)=>tr("Allow viewing delivery paths, targets and receipts for 24 hours?","允许设备在 24 小时内查看交付路径、目标和回执？"),
            Pair(_)=>tr("Issue a project token for 24 hours? Copy it privately when shown.","为当前项目生成 24 小时令牌？请在显示时私下保存。"),
            Revoke=>tr("Disconnect this device and revoke its access?","断开此设备并撤销权限？"),
            Revise|Cancel|Finish=>tr("Changing this matter invalidates pending steps. Existing tasks are kept.","更改跟踪会使未执行的步骤失效。已有工单保留。"),
            _=>""
        }
    }
}

fn role_name(role: &str) -> &'static str {
    if role == "secretary" {
        tr("Secretary", "秘书")
    } else {
        tr("Manager", "总经理")
    }
}

fn str_list(value: &Value) -> String {
    items(value)
        .iter()
        .map(text)
        .collect::<Vec<_>>()
        .join(" / ")
}

fn short(value: &str) -> String {
    value
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .filter(|c| !c.is_control())
        .collect()
}

impl App {
    pub(super) fn modern(&self) -> bool {
        matches!(
            self.tab,
            Tab::Conversation | Tab::Work | Tab::People | Tab::Settings
        )
    }

    pub(super) fn choose_project(&mut self) {
        let mut ops = vec![Op::Talk(Action::All)];
        ops.extend((0..self.projects.len()).map(Op::Open));
        ops.push(Op::Add);
        let selected = self
            .projects
            .iter()
            .position(|p| p.name == self.project)
            .map_or(0, |i| i + 1);
        self.dialog = Some(Dialog::Pick(ops, selected));
    }

    pub(super) fn pick_label(&self, op: Op) -> String {
        if let Op::OpenLink(i) = op {
            return self
                .answer_links()
                .get(i)
                .map(|v| v.title.clone())
                .unwrap_or_default();
        }
        if let Op::Talk(Action::Meeting(m)) = op {
            return self.meeting_label(m);
        }
        if let Op::Open(i) = op {
            if let Some(p) = self.projects.get(i) {
                return format!("{}  ·  {}", p.name, p.status);
            }
        }
        op.label().to_owned()
    }

    pub(super) fn meeting_center_available(&self) -> bool {
        self.room.meetings.read
            && !self
                .room
                .sections
                .iter()
                .any(|(s, _)| *s == Section::Meetings)
    }

    pub(super) fn browse(&mut self) {
        let groups = self
            .room
            .sections
            .iter()
            .map(|(g, _)| Op::Talk(Action::Jump(*g)))
            .collect::<Vec<_>>();
        if !groups.is_empty() {
            self.dialog = Some(Dialog::Pick(groups, 0));
        }
    }

    pub(super) fn jump(&mut self, group: Section) {
        if let Some((_, i)) = self.room.sections.iter().find(|(g, _)| *g == group) {
            self.composer.browsing = true;
            self.selected = *i;
            self.scroll = 0;
        }
    }

    pub(super) async fn load_room(
        &mut self,
        client: &AdminClient,
        name: String,
        more: bool,
    ) -> Result<()> {
        let projects = client.list_projects().await?;
        let same = self.project == name;
        let project = (!name.is_empty()).then_some(name.as_str());
        let status = client.secretary(json!({"action":"status"})).await?;
        let caps = client
            .conversation(json!({"action":"capabilities","project":project}))
            .await?;
        let has = |s: &str| items(&caps["capabilities"]).iter().any(|v| v == s);
        if !has("conversation.v1") {
            return Err(tr(
                "Use mpa --legacy for this daemon.",
                "当前服务请使用 mpa --legacy。",
            )
            .into());
        }
        if project.is_none()
            && items(&status["capabilities"])
                .iter()
                .any(|v| v == "personal.chat.v1")
        {
            self.load_personal(client, false).await?;
        }
        let mut devices = Vec::new();
        let mut data = Value::Null;
        let reuse = same && self.data["board"]["instance"] == caps["instance"];
        if let Some(p) = project {
            data = self.get_inbox(client, p, more && reuse).await?;
            if data["board"]["instance"] != caps["instance"] {
                return Err(tr("Project changed. Reload.", "项目已变化，请重新加载。").into());
            }
            // Work can open a decision beyond the first page. Resolve it
            // before swapping snapshots, including on an event-driven refresh.
            if reuse && !more && self.tab == Tab::Conversation && self.composer.browsing {
                if let Some(row) = self.rows.get(self.selected) {
                    if row.ops.contains(&Op::Reply) {
                        Self::focus_decision(client, p, &mut data, "question", &row.id).await?;
                    } else if row.ops.contains(&Op::Approve) {
                        Self::focus_decision(client, p, &mut data, "proposal", &row.id).await?;
                    }
                }
            }
            let d = client
                .conversation(json!({"action":"devices","project":p,
                "expected_instance":caps["instance"]}))
                .await?;
            devices = items(&d["devices"]).to_vec();
        }
        if reuse && project.is_none() && self.data["local_answer"]["reason"] == "work" {
            data["local_answer"] = self.data["local_answer"].clone();
        }
        if project.is_some()
            && items(&status["capabilities"])
                .iter()
                .any(|v| v == "secretary.drafts.read.v1")
        {
            let current = client
                .secretary(json!({"action":"draft","step":"current","project":project,
                "expected_instance":caps["instance"]}))
                .await?;
            if current.is_object() && current["instance"] == caps["instance"] {
                data["proposal"] = current;
            }
            if reuse {
                data["local_answer"] = self.data["local_answer"].clone();
            }
        }
        let mut cursor = if reuse { self.room.cursor } else { 0 };
        let mut continuation = Vec::new();
        let request = |action: &str| {
            let mut req = json!({"action":action,"project":project});
            if project.is_some() {
                req["expected_instance"] = caps["instance"].clone();
            }
            req
        };
        if project.is_some() && has("secretary.cards.v1") {
            data["cards_supported"] = json!(true);
            let current = client.conversation(request("progress")).await?;
            if current["version"] == data["board"]["version"]
                && current["instance"] == data["board"]["instance"]
            {
                data["progress"] = current;
            }
        }
        let mut reset = !reuse;
        loop {
            let mut query = request("messages");
            query["after"] = json!(cursor);
            let page = match client.conversation(query).await {
                Ok(v) => v,
                Err(e) if !reset && e.contains("cursor_expired") => {
                    reset = true;
                    cursor = 0;
                    continuation.clear();
                    continue;
                }
                Err(e) => return Err(e),
            };
            continuation.extend_from_slice(items(&page["messages"]));
            let next = page["cursor"]
                .as_u64()
                .ok_or("missing conversation cursor")?;
            if next < cursor || (page["more"] == true && next == cursor) {
                return Err("invalid conversation cursor".into());
            }
            cursor = next;
            if page["more"] != true {
                break;
            }
        }
        let mut matters = Vec::new();
        let mut query = request("matters");
        let mut offset = 0usize;
        loop {
            query["offset"] = json!(offset);
            let page = client.conversation(query.clone()).await?;
            let rows = items(&page["matters"]);
            for m in rows {
                if !matches!(text(&m["state"]), "done" | "cancelled") {
                    matters.push(m.clone());
                }
            }
            if rows.len() < 50 || matters.len() != offset + rows.len() {
                break;
            }
            offset += rows.len();
        }
        let stream = if has("meetings.events.v1") && project.is_some() {
            client.subscribe_meeting_updates(&name, cursor).await.ok()
        } else if has("conversation.sse.v1") {
            client.subscribe_conversation(project, cursor).await.ok()
        } else {
            None
        };
        if self.conference.is_some() && !reuse {
            return Err(tr(
                "Project changed. Leave the room.",
                "项目已更新，请退出会议室。",
            )
            .into());
        }
        let meetings = meetings::Meetings::load(
            client,
            &caps,
            self.conference
                .as_ref()
                .map(|c| c.filter.as_str())
                .unwrap_or_default(),
        )
        .await?;
        let preserve = self
            .rows
            .get(self.selected)
            .map(|r| (r.id.clone(), r.ops.clone()));
        let mut messages = if reset {
            Vec::new()
        } else {
            std::mem::take(&mut self.room.messages)
        };
        messages.extend(continuation);
        let retry = if reuse { self.room.retry.take() } else { None };
        let scroll = self.scroll;
        self.scope_changed(&name, text(&caps["instance"]));
        self.room = Room {
            status,
            delivery: delivery::Permissions::from_caps(&caps),
            meetings,
            review: None,
            targets: None,
            devices,
            messages,
            matters,
            cursor,
            stream,
            retry,
            action_card: None,
            sections: Vec::new(),
        };
        self.projects = projects;
        self.data = data;
        self.project = name;
        self.tools = detected();
        self.selected = 0;
        self.reset();
        if reuse {
            if let Some((id, ops)) = preserve {
                if let Some(i) = self.rows.iter().position(|r| {
                    r.id == id
                        && (r.ops == ops
                            || id.starts_with("delivery:")
                            || id.starts_with("meeting:")
                            || (self.tab == Tab::Settings && !id.is_empty()))
                }) {
                    self.selected = i;
                    self.scroll = scroll;
                }
            }
        }
        Ok(())
    }

    pub(super) fn selected_source(&self) -> Option<&Value> {
        let id = self.rows.get(self.selected)?.id.as_str();
        if let Some(op) = id.strip_prefix("delivery:") {
            self.room
                .messages
                .iter()
                .rev()
                .find(|m| m["kind"] == "delivery" && m["operation_id"] == op)
        } else if let Some(seq) = id.strip_prefix("message:") {
            let seq = seq.parse::<u64>().ok()?;
            self.room.messages.iter().find(|m| m["message_id"] == seq)
        } else {
            let item = id.strip_prefix("matter:")?;
            self.room.matters.iter().find(|m| m["matter_id"] == item)
        }
    }

    pub(super) fn review_text(&self, action: Action, value: &str) -> String {
        let row = self.rows.get(self.selected);
        let body = row.map_or("", |r| &r.detail);
        let mut out = match action {
            Action::Meeting(m) => self.meeting_review(m, value),
            Action::Revoke
                if self.room.devices.iter().any(|d| {
                    row.is_some_and(|r| d["device_id"] == r.id)
                        && items(&d["permissions"])
                            .iter()
                            .any(|v| v == "delivery_confirm")
                }) =>
            {
                format!(
                    "{}\n\n{body}",
                    tr(
                        "Outstanding delivery steps authorized by this device will stop.",
                        "此设备已授权但尚未发出的交付步骤也将停止。"
                    )
                )
            }
            Action::SaveTargets => self.target_review(),
            Action::DecideDelivery(_) => self
                .room
                .review
                .as_ref()
                .map(|v| v.description.clone())
                .unwrap_or_default(),
            Action::Pair(mode) => format!(
                "{} · {value}\n{}\n{}",
                self.project,
                str_list(&mode.permissions()),
                tr(
                    "Anyone with the token can act within these permissions.",
                    "持令牌者可以执行以上动作。"
                )
            ),
            Action::Host(role, _) | Action::Model(role) | Action::DefaultModel(role) => {
                format!("{}\n{}  {value}", role_name(role), action.label())
            }
            Action::Write if self.room.action_card.is_some() => {
                cards::detail(self.room.action_card.as_ref().unwrap())
            }
            Action::Write | Action::Chat | Action::Private | Action::Track | Action::ModelChat => {
                format!("{}\n{value}", self.project)
            }
            _ => format!("{}\n{body}\n{value}", row.map_or("", |r| &r.subtitle)),
        };
        if action.hosted() {
            let host = &self.room.status["policy"]["secretary"];
            out = format!(
                "{} · {}\n{out}",
                text(&host["harness"]),
                text(&host["model"])
            );
        }
        out
    }

    fn make_request(&mut self, action: Action, value: &str) -> Result<Value> {
        self.scoped_request(action, value, false)
    }
    fn scoped_request(&mut self, action: Action, value: &str, dialogue: bool) -> Result<Value> {
        use Action::*;
        let selected = self.selected_source();
        let mut req = match action {
            ReviewDelivery(_) => return self.delivery_preview(),
            DecideDelivery(approve) => return self.delivery_decision(approve),
            Write => json!({"action":"send","text":value}),
            Private => json!({"action":"private","text":value}),
            Chat | ModelChat => json!({"action":"chat","text":value,"use_host":action.hosted()}),
            Follow | AskFollow => {
                let message = selected
                    .filter(|m| m["kind"] != "delivery")
                    .ok_or("missing message")?;
                json!({"action":"follow_up","text":value,"use_host":action.hosted(),
                "reply_to":message["message_id"]})
            }
            Decide(approve) => {
                let m = selected.ok_or("missing decision")?;
                if m["kind"] != "confirmation" || m["body"]["status"] != "confirm" {
                    return Err("missing confirmation".into());
                }
                json!({"action":"confirm","operation_id":m["operation_id"],"version":m["body"]["version"],"approve":approve})
            }
            Track => json!({"action":"track","text":value}),
            Revise | Finish | Cancel => {
                let m = selected.ok_or("missing matter")?;
                let kind = if action == Revise {
                    "revise"
                } else if action == Cancel {
                    "cancel"
                } else {
                    "finish"
                };
                let mut r =
                    json!({"action":kind,"matter_id":m["matter_id"],"revision":m["revision"]});
                if action == Revise {
                    r["text"] = json!(value);
                }
                r
            }
            Pair(access) => {
                if !self.room.delivery.allows(access)
                    || !self.room.meetings.allows(access)
                    || self.project.is_empty()
                {
                    return Err("unsupported device permissions".into());
                }
                json!({"action":"pair","label":value,"permissions":access.permissions()})
            }
            Revoke => json!({"action":"unpair","device_id":self.rows[self.selected].id}),
            _ => return Err("not a conversation request".into()),
        };
        if (action.hosted() || action == Write) && self.room.status["version"].is_number() {
            req["expected_policy_version"] = self.room.status["version"].clone();
        }
        let source = if matches!(
            action,
            Follow | AskFollow | Decide(_) | Revise | Finish | Cancel
        ) {
            selected
        } else {
            None
        };
        if let Some(m) = source {
            req["project"] = m["project"].clone();
            if m["project"].is_string() {
                if !m["instance"].is_string() {
                    return Err(tr("Project unavailable", "项目已不可用").into());
                }
                req["expected_instance"] = m["instance"].clone();
            }
        } else if !self.project.is_empty() {
            req["project"] = json!(self.project);
            req["expected_instance"] = self.data["board"]["instance"].clone();
        }
        if action.hosted()
            && self.capability("secretary.team.v1")
            && req["expected_instance"].is_string()
        {
            req["team_read"] = json!(true);
        }
        if dialogue {
            if action != ModelChat
                || req["team_read"] != true
                || !self.capability("secretary.dialogue.v1")
            {
                return Err("project_dialogue_unavailable".into());
            }
            req["project_read"] = json!(true);
        }
        if !matches!(action, Decide(_) | Pair(_) | Revoke) {
            if !matches!(&self.room.retry,Some((prior,_)) if *prior==req) {
                self.room.retry =
                    Some((req.clone(), mint_random_hex(16).map_err(|e| e.to_string())?));
            }
            req["request_id"] = json!(self.room.retry.as_ref().unwrap().1);
        }
        Ok(req)
    }

    async fn update_service(
        &self,
        client: &AdminClient,
        action: Action,
        value: &str,
    ) -> Result<()> {
        use Action::*;
        let version = &self.room.status["version"];
        let request = match action {
            Grant(enabled) => json!({"action":"access","version":version,"project":self.project,
                "instance":self.data["board"]["instance"],"enabled":enabled}),
            Host(role, _) | Model(role) | DefaultModel(role) => {
                let mut profile = self.room.status["policy"][role].clone();
                match action {
                    Host(_, Some(h)) => profile = json!({"harness":h.as_str(),"model":null}),
                    Host(_, None) => profile = Value::Null,
                    Model(_) => profile["model"] = json!(value),
                    DefaultModel(_) => profile["model"] = Value::Null,
                    _ => unreachable!(),
                }
                json!({"action":"profile","role":role,"version":version,"profile":profile})
            }
            _ => unreachable!(),
        };
        client.secretary(request).await?;
        Ok(())
    }

    pub(super) async fn talk_action(
        &mut self,
        client: &AdminClient,
        action: Action,
        value: String,
        terminal: &mut ConsoleTerminal,
        dialogue: bool,
    ) -> Result<()> {
        use Action::*;
        let mut notice = format!("✓  {}", action.label());
        let mut secret = None;
        match action {
            Meeting(m) => return self.handle_meeting(client, m, &value).await,
            Projects => {
                // Home and another authorized session can both pause or
                // resume a project without reloading this conversation.
                self.projects = client.list_projects().await?;
                self.choose_project();
                return Ok(());
            }
            All => {
                self.load_room(client, String::new(), false).await?;
                if std::mem::take(&mut self.composer.workspace) {
                    std::mem::swap(&mut self.composer.draft, &mut self.composer.workspace_draft);
                }
                self.composer.browsing = false;
                return Ok(());
            }
            CheckTargets => return self.review_targets(client).await,
            SaveTargets => return self.save_targets(client).await,
            ReviewDelivery(_) | DecideDelivery(_) => {
                return self.handle_delivery(client, action).await
            }
            Host(..) | Model(..) | DefaultModel(..) | Grant(_) => {
                self.update_service(client, action, &value).await?;
            }
            _ => {
                let mut request = self.scoped_request(action, &value, dialogue)?;
                if action == Write {
                    if self.data["cards_supported"] != true {
                        return Err("missing_action_review".into());
                    }
                    let card = self
                        .room
                        .action_card
                        .as_ref()
                        .ok_or("missing_action_review")?;
                    if !card["review_id"].is_string()
                        || card["text"] != value
                        || card["request_id"] != request["request_id"]
                        || card["instance"] != request["expected_instance"]
                        || card["policy_version"] != request["expected_policy_version"]
                    {
                        return Err("action_review_changed".into());
                    }
                    request["review_id"] = card["review_id"].clone();
                }
                let response = if action.hosted() {
                    self.pointer.check_interrupt()?;
                    self.notice = tr("Generating…  Esc interrupt", "正在生成…  Esc 中断").into();
                    let cursor = if request["project"].as_str() == Some(&self.project) {
                        self.room.cursor
                    } else {
                        0
                    };
                    // Opening the event stream can also take time. Only reserve a
                    // turn once it is ready and the user still wants to send.
                    let stream = tokio::time::timeout(
                        Duration::from_secs(2),
                        client.subscribe_conversation(request["project"].as_str(), cursor),
                    )
                    .await
                    .ok()
                    .and_then(std::result::Result::ok);
                    if dialogue {
                        self.reserve_dialogue(&request)?;
                    } else {
                        self.pointer.check_interrupt()?;
                    }
                    let interrupt = self.pointer.interrupt.clone();
                    model_reply(client, request, stream, interrupt, |chunk| {
                        if self.composer.live.len().saturating_add(chunk.len()) <= 32768 {
                            self.composer.live.push_str(chunk);
                        }
                        terminal.draw(|f| self.draw(f)).map_err(|e| e.to_string())?;
                        Ok(())
                    })
                    .await?
                } else {
                    match client.conversation(request.clone()).await {
                        Ok(v) => v,
                        Err(e)
                            if action == Write
                                && self.room.action_card.is_some()
                                && e.contains("action_review_changed") =>
                        {
                            return self.changed_review(client, request).await;
                        }
                        Err(e) => return Err(e),
                    }
                };
                self.room.retry = None;
                if dialogue {
                    self.remember_suggestions(&response);
                    self.composer.draft.sent(Action::Write, &value);
                } else {
                    self.composer.draft.sent(action, &value);
                }
                if let Some(token) = response["token"].as_str() {
                    secret = Some(format!(
                        "{} · {value}\n{}\n\n{token}",
                        self.project,
                        tr("Shown once. Keep private.", "只显示一次，请私下保存。")
                    ));
                }
                if let Some(summary) = response["summary"].as_str() {
                    notice = short(summary);
                }
            }
        }
        // Pairing has committed. Never lose the one-time token to a failed
        // refresh, or carry it in a persistent status or replay record.
        if let Some(secret) = secret {
            self.dialog = Some(Dialog::Notice(secret));
            self.notice = tr("Refresh after saving the token.", "保存令牌后按 R 刷新。").into();
            return Ok(());
        }
        self.load_room(client, self.project.clone(), false).await?;
        self.notice = notice;
        if self.tab == Tab::Conversation {
            self.selected = 0;
            self.scroll = 0;
        }
        Ok(())
    }
}

// A failed receipt lookup is safe to retry. Never resend the turn.
// The lookup runs alongside the keyboard and the SSE reader, so it cannot
// prevent interrupting generation or accidentally display a peer's text.
async fn lookup_turn<F, Fut>(mut read: F) -> Option<String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    for delay in [0, 100, 200, 400, 800] {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if let Ok(Ok(record)) = tokio::time::timeout(Duration::from_secs(1), read()).await {
            if let Some(id) = record["operation_id"].as_str().filter(|id| !id.is_empty()) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

#[derive(Default)]
struct PendingDeltas {
    entries: std::collections::BTreeMap<String, String>,
    bytes: usize,
}

impl PendingDeltas {
    fn push(&mut self, id: &str, chunk: &str) {
        let cost = chunk.len().saturating_add(id.len());
        if !chunk.is_empty() && self.bytes.saturating_add(cost) <= 64 * 1024 {
            self.entries
                .entry(id.to_owned())
                .or_default()
                .push_str(chunk);
            self.bytes += cost;
        }
    }

    fn take(&mut self, id: &str) -> String {
        let value = self.entries.remove(id).unwrap_or_default();
        *self = Self::default();
        value
    }
}

async fn model_reply(
    client: &AdminClient,
    req: Value,
    mut stream: Option<ProjectEventStream>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    mut display: impl FnMut(&str) -> Result<()>,
) -> Result<Value> {
    // Meeting streams can omit transient conversation deltas. Use a separate
    // subscription and bind to the operation of this particular user turn.
    let mut operation = None;
    let mut pending = PendingDeltas::default();
    let mut finished = false;
    let mut interrupt =
        json!({"action":"interrupt","request_id":req["request_id"],"project":req["project"]});
    if req["expected_instance"].is_string() {
        interrupt["expected_instance"] = req["expected_instance"].clone();
    }
    let mut receipt = interrupt.clone();
    receipt["action"] = json!("receipt");
    let turn = client.conversation(req);
    let lookup = lookup_turn(|| client.conversation(receipt.clone()));
    tokio::pin!(turn, lookup);
    loop {
        tokio::select! {
            result=&mut turn=>return result,
            resolved=&mut lookup, if !finished && pending.bytes>0=>{
                finished = true;
                operation = resolved;
                if let Some(id) = operation.as_deref() {
                    let initial = pending.take(id);
                    if !initial.is_empty() {display(&initial)?;}
                } else {
                    // The persisted answer can still arrive on the original request.
                    stream = None;
                }
            }
            next = async {
                match stream.as_mut() {
                    Some(s) => s.next_event().await,
                    None => std::future::pending().await,
                }
            } => {
                let Ok(Some(e)) = next else { stream = None; continue; };
                if e.kind != "delta" { continue; }
                let Some(id) = e.payload["operation_id"].as_str() else {continue;};
                let chunk = text(&e.payload["text"]);
                if !finished {
                    pending.push(id,chunk);
                } else if operation.as_deref()==Some(id) {
                    display(chunk)?;
                }
            }
            changed=cancel.changed()=>{
                changed.map_err(|_|"terminal_closed".to_owned())?;
                client.conversation(interrupt.clone()).await?;
            }
        }
    }
}
