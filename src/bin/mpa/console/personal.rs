//! The default composer sends the user's own words. Project forms and the
//! shared timeline are explicit destinations with separate drafts.
use super::*;
use agent_channel::admin_client::ProjectEventStream;
use composer::{Choice, Draft, Search};
mod activity;
mod evidence;
pub(super) mod handoff;
mod pending;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Related,
    Suggest,
    Pending,
    Decisions,
    AnswerOrder,
    Ready,
    AcceptReady,
    PrepareLocal,
    DeliverLocal,
    Records,
    MoreRecords,
    Evidence,
    Inspect,
    Decide,
    Revoke,
    Contacts,
    Open,
    Profiles,
    Defaults,
    Review,
    Bind,
    Workspace,
    Source,
    ClearSources,
    Send,
    Update,
    Interrupt,
    Control,
    Clear,
    Restore,
    Older,
}

#[derive(Default)]
pub(super) struct Thread {
    pub stream: Option<ProjectEventStream>,
    pub peer: Value,
    pub model: Value,
    pub unavailable: String,
    pub turns: Vec<Value>,
    activity: Vec<Value>,
    has_activity: bool,
    retry_controls: BTreeMap<String, String>,
    pub live: String,
    pub reading: reading::Viewport,
    pub next: Option<i64>,
    pub pending: Vec<Value>,
    pub ready: handoff::Notices,
    handoff: Option<handoff::Review>,
    pub other_pending: Vec<Value>,
    pub panel: Option<requests::Panel>,
    session: Value,
    shown: BTreeSet<String>,
    drafts: BTreeMap<String, Draft>,
    guided: BTreeSet<String>,
    binding: Option<Value>,
    hidden: BTreeMap<String, (i64, BTreeSet<String>)>,
    retry: BTreeMap<String, Value>,
    transfer_review: Option<Value>,
}

impl Thread {
    fn outgoing(&self, value: &str, sources: &[String]) -> Result<Value> {
        let local = (!sources.is_empty()).then(|| json!(sources));
        if let Some(old) = self
            .retry
            .get(self.identity())
            .filter(|r| r["text"] == value && r.get("local_sources") == local.as_ref())
        {
            return Ok(old.clone());
        }
        let mut req = json!({"action":"personal.send","dispatch_protocol":2,"to":self.peer["address"],
            "request_id":mint_random_hex(16).map_err(|e|e.to_string())?,
            "text":value,"fingerprint":self.model["fingerprint"]});
        if let Some(local) = local {
            req["local_sources"] = local;
        }
        Ok(req)
    }

    fn identity(&self) -> &str {
        text(&self.peer["address"]["identity"])
    }

    pub fn caption(&self) -> String {
        Self::label(&self.peer)
    }

    pub fn secretary(&self) -> bool {
        matches!(
            self.peer["address"]["role"].as_str(),
            None | Some("secretary")
        )
    }

    fn label(c: &Value) -> String {
        let addr = &c["address"];
        let name = view::visible(text(&c["name"]));
        let role = match text(&addr["role"]) {
            "leader" => format!(
                "{} {}",
                view::visible(text(&addr["project"])),
                tr("Leader", "负责人")
            ),
            "manager" => tr("Manager", "总经理").to_owned(),
            "person" => tr("Person", "本人").to_owned(),
            _ => tr("Secretary", "秘书").to_owned(),
        };
        format!("{role} · {name} #{}", text(&addr["id"]))
    }

    fn switch(&mut self, page: &Value, draft: &mut Draft) {
        let next = text(&page["peer"]["address"]["identity"]);
        if next != self.identity() {
            self.drafts
                .insert(self.identity().to_owned(), std::mem::take(draft));
            *draft = self.drafts.remove(next).unwrap_or_default();
        }
        self.live.clear();
        self.reading = reading::Viewport::default();
        self.binding = None;
        self.set_page(page, false);
    }

    // Esc has a single target. A parked consultation must never capture the key
    // or streaming text from a newer running turn.
    fn active_turn(&self) -> Option<&Value> {
        self.turns
            .iter()
            .filter_map(|v| {
                let rank = match v["status"].as_str()? {
                    "generating" => 3,
                    "queued" => 2,
                    "waiting"
                        if v["manager_consulting"] == true
                            || matches!(
                                v["progress"]["wait"]["kind"].as_str(),
                                Some("manager")
                            ) =>
                    {
                        1
                    }
                    _ => return None,
                };
                Some((rank, v))
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, v)| v)
    }

    pub fn active(&self) -> Option<&str> {
        self.active_turn()?["request_id"].as_str()
    }

    pub fn ticking(&self) -> bool {
        self.visible().any(|v| {
            v["progress"].is_object()
                && matches!(
                    v["status"].as_str(),
                    Some("queued" | "generating" | "waiting")
                )
        })
    }

    pub fn visible(&self) -> impl Iterator<Item = &Value> {
        let hidden = self.hidden.get(self.identity());
        self.turns.iter().filter(move |v| {
            hidden.is_none_or(|(floor, pending)| {
                v["seq"].as_i64().unwrap_or_default() > *floor
                    || pending.contains(text(&v["request_id"]))
            })
        })
    }

    pub fn order_questions(&self) -> impl Iterator<Item = &Value> {
        self.visible().filter(|t| {
            self.secretary()
                && t["source"] == "order_result"
                && t["request_id"].is_string()
                && t["order_receipt"]["kind"] == "root_question"
                && t["order_receipt"]["status"] == "current"
        })
    }

    pub fn delta(&mut self, event: &Value) {
        if self.active_turn().is_some_and(|turn| {
            turn["status"] == "generating"
                && event["request_id"] == turn["request_id"]
                && (event["attempt"].is_null() || event["attempt"] == turn["starts"])
        }) {
            if let Some(s) = event["text"]
                .as_str()
                .filter(|s| self.live.len() + s.len() <= 32768)
            {
                self.live.push_str(s);
            }
        }
    }

    fn set_page(&mut self, page: &Value, older: bool) {
        let same_peer = self.peer["address"] == page["peer"]["address"];
        if !same_peer {
            self.reading = reading::Viewport::default();
            self.live.clear();
        }
        if !older
            && self.active_turn().is_some_and(|previous| {
                !items(&page["items"]).iter().any(|v| {
                    v["request_id"] == previous["request_id"]
                        && v["starts"] == previous["starts"]
                        && v["status"] == "generating"
                })
            })
        {
            self.live.clear();
        }
        self.reading
            .merge_page(&mut self.turns, &mut self.next, page, older && same_peer);
        if self.active().is_none() {
            self.live.clear();
        }
        self.peer = page["peer"].clone();
        self.model = page["model"].clone();
        self.unavailable = text(&page["unavailable"]).into();
        self.pending = items(&page["pending"]).to_vec();
        self.has_activity = page["activity"].is_array();
        self.activity = items(&page["activity"]).to_vec();
        self.other_pending = items(&page["other_pending"]).to_vec();
        self.session = page["session"].clone();
    }

    fn visibility(&mut self, restore: bool) {
        let id = self.identity().to_owned();
        if restore {
            self.hidden.remove(&id);
        } else {
            // A deferred decision resumes the original row. Its next response
            // remains visible even if the user clears newer finished turns.
            let last = self
                .turns
                .last()
                .and_then(|v| v["seq"].as_i64())
                .unwrap_or_default();
            let pending = self
                .turns
                .iter()
                .filter(|v| {
                    matches!(
                        v["status"].as_str(),
                        Some("queued" | "generating" | "waiting")
                    )
                })
                .map(|v| text(&v["request_id"]).to_owned())
                .chain(self.pending.iter().map(|r| text(&r["turn"]).to_owned()))
                .collect();
            self.hidden.insert(id, (last, pending));
        }
        self.reading.follow();
    }
}

impl App {
    pub(super) fn personal_home(&self) -> bool {
        self.tab == Tab::Conversation
            && !self.direct.open()
            && self.project.is_empty()
            && !self.composer.workspace
            && !self.nav.focus.is_object()
            && self.conference.is_none()
    }

    pub(super) async fn load_personal(&mut self, client: &AdminClient, older: bool) -> Result<()> {
        // Subscribe before reading so a quick reply cannot get lost.
        if self.personal.stream.is_none() {
            self.personal.stream = Some(client.subscribe_personal().await?);
        }
        let mut req = json!({"action":"personal.list","to":self.personal.peer["address"]});
        if older {
            let Some(before) = self.personal.next else {
                return Ok(());
            };
            req["before"] = json!(before);
        }
        let mut page = client.secretary(req).await?;
        if !older && page["peer"]["address"] == self.personal.peer["address"] {
            self.personal.reading.fill_gap(&self.personal.turns, &mut page, |before| {
                client.secretary(json!({"action":"personal.list","to":self.personal.peer["address"],"before":before}))
            }).await?;
        }
        self.personal.set_page(&page, older);
        if self.personal.panel.as_ref().is_some_and(|panel| {
            (panel.request["native"] == true
                || panel.request["decision"]["decision"] == "manager_advice")
                && !self
                    .personal
                    .pending
                    .iter()
                    .any(|item| item["id"] == panel.request["id"])
        }) {
            self.personal.panel = None;
            self.notice = tr("Host request closed", "宿主请求已结束").into();
        }
        if self.personal_home() && self.editing() {
            self.mark_personal_seen(client).await?;
        }
        self.composer.disconnected = false;
        if self.personal_home()
            && self.editing()
            && self.composer.draft.editor.text.is_empty()
            && self.dialog.is_none()
            && self.composer.menu.is_none()
            && self.personal.panel.is_none()
            && !older
        {
            if let Some(r) =
                self.personal.pending.iter().find(|r| {
                    r["state"] == "pending" && !self.personal.shown.contains(text(&r["id"]))
                })
            {
                self.personal.shown.insert(text(&r["id"]).to_owned());
                self.personal.panel = Some(requests::Panel::new(r.clone()))
            }
        }
        Ok(())
    }

    async fn mark_personal_seen(&self, client: &AdminClient) -> Result<()> {
        if let Some(t) = self
            .personal
            .visible()
            .filter(|v| {
                v["seen_ms"].is_null()
                    && matches!(v["status"].as_str(), Some("done" | "interrupted"))
            })
            .last()
        {
            client.secretary(json!({"action":"personal.seen","to":self.personal.peer["address"],"through":t["seq"]})).await?;
        }
        Ok(())
    }

    async fn personal_contacts(&mut self, client: &AdminClient) -> Result<()> {
        let mut options = Vec::new();
        let mut query = json!({"action":"personal.contacts"});
        loop {
            let page = client.secretary(query.clone()).await?;
            for c in items(&page["contacts"]) {
                let state = match text(&c["activity"]) {
                    "working" => tr("Working", "工作中"),
                    "replying" => tr("Replying", "回复中"),
                    _ => tr("Idle", "空闲"),
                };
                let mut label = format!("{} · {state}", Thread::label(c));
                if let Some(n) = c["pending"].as_u64().filter(|n| *n > 0) {
                    label.push_str(&format!(" · {n} {}", tr("pending", "待办")));
                }
                if let Some(unread) = c["unread"].as_u64().filter(|n| *n > 0) {
                    label = format!("● {unread} {label}");
                }
                options.push((
                    label,
                    Choice::Personal(Operation::Open, c["address"].clone()),
                ));
            }
            let Some(cursor) = page["next"].as_str() else {
                break;
            };
            query["cursor"] = json!(cursor);
        }
        self.composer.menu = Some(Search {
            contacts: true,
            mention: false,
            selected: 0,
            query: String::new(),
            options,
        });
        Ok(())
    }

    async fn personal_profiles(&mut self, client: &AdminClient, default: bool) -> Result<()> {
        let page = client
            .secretary(json!({"action":"personal.profiles","to":self.personal.peer["address"]}))
            .await?;
        if !default && page["secretary"] == true {
            return self.model_action(client, "secretary").await;
        }
        let (scope, title) = if default {
            (
                "default",
                tr(
                    "All without a personal model · excludes secretary",
                    "未单独配置的所有人 · 不含秘书",
                )
                .to_owned(),
            )
        } else {
            ("person", self.personal.caption())
        };
        let key = mint_random_hex(16).map_err(|e| e.to_string())?;
        let mut options = Vec::new();
        let mut add = |label: String, binding: Value| {
            let req = json!({"action":"personal.bind","scope":scope,"to":page["peer"]["address"],"request_id":key,
                "version":page[scope]["version"],"binding":binding,"label":format!("{title}\n{label}")});
            options.push((label, Choice::Personal(Operation::Review, req)));
        };
        let catalog = client.models(json!({"action":"list"})).await?;
        for profile in items(&page["profiles"])
            .iter()
            .filter(|p| p["disabled"] != true)
        {
            let label = format!(
                "{} · {} {} {} · {} @{}",
                view::visible(text(&profile["name"])),
                text(&profile["harness"]),
                profile["model"].as_str().unwrap_or(tr("default", "默认")),
                text(&profile["effort"]),
                models::describe_source(&catalog, &profile["source_ref"]),
                profile["revision"]
            );
            add(
                label,
                json!({"profile_id":profile["profile_id"],"revision":profile["revision"]}),
            );
        }
        if page[scope]["binding"].is_object() {
            add(
                if default {
                    tr("Remove organization default", "清除组织默认")
                } else {
                    tr("Follow organization default", "跟随组织默认")
                }
                .into(),
                Value::Null,
            );
        }
        if options.is_empty() {
            self.notice = tr(
                "Create a profile in Settings · draft kept",
                "请在配置中新建模型实例 · 原稿已保留",
            )
            .into();
        } else {
            self.composer.menu = Some(Search {
                contacts: true,
                mention: false,
                selected: 0,
                query: String::new(),
                options,
            });
        }
        Ok(())
    }

    pub(super) async fn personal_action(&mut self, op: Operation, value: &str) -> Result<()> {
        if !self.personal_home() {
            return Err("personal_recipient_changed".into());
        }
        let client = match op {
            Operation::Workspace => {
                self.composer.workspace = true;
                std::mem::swap(&mut self.composer.draft, &mut self.composer.workspace_draft);
                self.composer.browsing = false;
                return Ok(());
            }
            Operation::Clear | Operation::Restore => {
                self.personal.visibility(op == Operation::Restore);
                self.notice = if op == Operation::Clear {
                    tr(
                        "Hidden here · /history to restore",
                        "仅收起本会话 · /history 恢复",
                    )
                } else {
                    tr("History restored", "已恢复会话历史")
                }
                .into();
                return Ok(());
            }
            _ => options()?.connect_client().await?,
        };
        match op {
            Operation::Workspace
            | Operation::Clear
            | Operation::Restore
            | Operation::Source
            | Operation::ClearSources => unreachable!(),
            Operation::Related | Operation::Suggest => {
                self.home_choices(op == Operation::Suggest);
                return Ok(());
            }
            Operation::Records | Operation::MoreRecords => {
                if op == Operation::MoreRecords {
                    self.load_personal(&client, true).await?;
                }
                self.receipt_menu();
                return Ok(());
            }
            Operation::Evidence => return self.view_evidence(&client, value).await,
            Operation::Decisions => return self.project_decisions(&client, value).await,
            Operation::AnswerOrder => return self.open_order_answer(&client, value).await,
            Operation::Ready => return self.review_ready(&client, value).await,
            Operation::AcceptReady | Operation::PrepareLocal | Operation::DeliverLocal => {
                return self.confirm_handoff(&client, op, value).await;
            }
            Operation::Pending => {
                self.load_personal(&client, false).await?;
                if self.personal.panel.is_some() {
                    return Ok(());
                }
                let controls = self.personal.controls();
                if !controls.is_empty() {
                    let mut options = self
                        .personal
                        .pending
                        .iter()
                        .map(|r| {
                            (
                                requests::title(r),
                                Choice::Personal(Operation::Inspect, r["id"].clone()),
                            )
                        })
                        .collect::<Vec<_>>();
                    options.extend(controls);
                    options.extend(self.personal.other_pending.iter().map(|v| {
                        (
                            format!(
                                "{} · {} {}",
                                Thread::label(&v["peer"]),
                                v["count"],
                                tr("pending", "待办")
                            ),
                            Choice::Personal(Operation::Open, v["peer"]["address"].clone()),
                        )
                    }));
                    self.composer.menu = Some(Search {
                        contacts: true,
                        mention: false,
                        selected: 0,
                        query: String::new(),
                        options,
                    });
                    return Ok(());
                }
                if self.personal.pending.is_empty() && !self.personal.other_pending.is_empty() {
                    self.composer.menu = Some(Search {
                        contacts: true,
                        mention: false,
                        selected: 0,
                        query: String::new(),
                        options: self
                            .personal
                            .other_pending
                            .iter()
                            .map(|v| {
                                (
                                    format!(
                                        "{} · {} {}",
                                        Thread::label(&v["peer"]),
                                        v["count"],
                                        tr("pending", "待办")
                                    ),
                                    Choice::Personal(Operation::Open, v["peer"]["address"].clone()),
                                )
                            })
                            .collect(),
                    });
                    return Ok(());
                }
                match self.personal.pending.as_slice() {
                    [] if self.capability("work.overview.v1") => {
                        return self.project_decisions(&client, "").await
                    }
                    [] => self.notice = tr("No pending requests", "暂无待处理请求").into(),
                    [one] => self.personal.panel = Some(requests::Panel::new(one.clone())),
                    many => {
                        let options = many
                            .iter()
                            .map(|r| {
                                (
                                    requests::title(r),
                                    Choice::Personal(Operation::Inspect, r["id"].clone()),
                                )
                            })
                            .collect();
                        self.composer.menu = Some(Search {
                            contacts: true,
                            mention: false,
                            selected: 0,
                            query: String::new(),
                            options,
                        })
                    }
                }
                return Ok(());
            }
            Operation::Inspect => {
                let id: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
                let r = client
                    .secretary(json!({"action":"personal.request","id":id}))
                    .await?;
                if r["requester"]["identity"] != self.personal.identity()
                    || !matches!(
                        r["state"].as_str(),
                        Some("pending" | "deferred" | "executing")
                    )
                {
                    return Err("inactive_chat_request".into());
                }
                self.personal.panel = Some(requests::Panel::new(r));
                return Ok(());
            }
            Operation::Decide => {
                let req: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
                let reply = client.secretary(req).await?;
                if reply["state"] == "paged" && reply["next_request"].is_object() {
                    let next_req = reply["next_request"].clone();
                    self.personal.shown.insert(text(&next_req["id"]).to_owned());
                    self.personal.panel = Some(requests::Panel::new(next_req));
                    self.notice = tr("Page updated", "已切换候选页").into();
                    return Ok(());
                }
                self.notice = match text(&reply["state"]) {
                    "deferred" => tr("Deferred · Ctrl+O to return", "已暂缓 · Ctrl+O 找回"),
                    "denied" => tr("Declined · no action", "已拒绝 · 未执行"),
                    "done" if reply["next_review"].is_string() => tr(
                        "Target verified · review publication",
                        "已核实目标 · 请核对发布",
                    ),
                    "done" if reply["result"]["kind"] == "delivery" => tr(
                        "Delivery receipt saved · check status",
                        "交付回执已保存 · 请核对状态",
                    ),
                    "done" => tr("Completed · receipt saved", "已办妥 · 回执已保存"),
                    "obsolete" if reply["result"]["kind"] == "order" => tr(
                        "Orders changed · 0 cancelled · verify again",
                        "工单已变化 · 0 张取消，请重新核实",
                    ),
                    "obsolete" => tr(
                        "Project changed · nothing sent · verify again",
                        "项目已变化 · 未投递，请重新核实",
                    ),
                    "replaced" => tr("Review changed details", "前提已变 · 请核对新版"),
                    "executing" => tr("Paused · Ctrl+O for steps", "办理暂停 · Ctrl+O 查看步骤"),
                    "cancelled" => tr("Cancelled", "已取消"),
                    "expired" => tr("Expired", "已过期"),
                    _ => tr("Recorded · resuming", "已登记 · 正在续办"),
                }
                .into();
            }
            Operation::Revoke => {
                if !self.personal.session.is_string() {
                    self.notice = tr("No active session access", "没有有效会话许可").into();
                    return Ok(());
                }
                client.secretary(json!({"action":"personal.revoke","to":self.personal.peer["address"],"session":self.personal.session})).await?;
                self.notice = tr(
                    "Access revoked · old decisions disabled",
                    "已撤权 · 旧决定失效",
                )
                .into();
            }
            Operation::Contacts => return self.personal_contacts(&client).await,
            Operation::Open => {
                let to: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
                let page = client
                    .secretary(json!({"action":"personal.list","to":to}))
                    .await?;
                self.personal.switch(&page, &mut self.composer.draft);
                self.mark_personal_seen(&client).await?;
                self.composer.disconnected = false;
                self.notice.clear();
                return Ok(());
            }
            Operation::Profiles | Operation::Defaults => {
                return self
                    .personal_profiles(&client, op == Operation::Defaults)
                    .await
            }
            Operation::Review => {
                let mut selection: Value =
                    serde_json::from_str(value).map_err(|e| e.to_string())?;
                let title = selection["label"].take();
                selection
                    .as_object_mut()
                    .ok_or("invalid_profile")?
                    .remove("label");
                self.personal.binding = Some(selection);
                self.dialog = Some(Dialog::Confirm(
                    Op::Personal(Operation::Bind),
                    format!(
                        "{}\n{}",
                        text(&title),
                        tr(
                            "Applies to new messages only. No project or run changes.",
                            "仅对新消息生效。任职及工程运行不变。"
                        )
                    ),
                ));
                return Ok(());
            }
            Operation::Bind => {
                let choice = self.personal.binding.clone().ok_or("invalid_profile")?;
                if choice["to"] != self.personal.peer["address"] {
                    return Err("personal_recipient_changed".into());
                }
                if choice["action"] != "personal.bind" {
                    return Err("invalid_chat_setting".into());
                }
                client.secretary(choice).await?;
                self.personal.binding = None;
                self.notice = tr(
                    "Chat model saved · draft kept",
                    "已保存对话模型 · 原稿已保留",
                )
                .into();
            }
            Operation::Update | Operation::Older => {}
            Operation::Control => {
                let mut req: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
                if req["to"] != self.personal.peer["address"] {
                    return Err("personal_recipient_changed".into());
                }
                let id = self
                    .personal
                    .retry_controls
                    .entry(value.to_owned())
                    .or_insert(mint_random_hex(16).map_err(|e| e.to_string())?);
                req["request_id"] = json!(id);
                let reply = client.secretary(req).await?;
                self.personal.retry_controls.remove(value);
                self.notice = match text(&reply["state"]) {
                    "withdrawn" => tr("Withdrawn", "已撤回"),
                    "stopping" => tr(
                        "Stopping · later messages queued",
                        "正在停止，后续消息已排队",
                    ),
                    "stopped" => tr("Stopped", "已停止"),
                    "queued" => tr("Queued", "已排队"),
                    _ => tr(
                        "Activity changed · check current status",
                        "活动已变化，请核对当前状态",
                    ),
                }
                .into();
            }
            Operation::Interrupt => {
                if self.personal.active() != Some(value) {
                    return Ok(());
                }
                client
                    .secretary(json!({"action":"personal.interrupt","request_id":value}))
                    .await?;
            }
            Operation::Send => {
                let id = self.personal.identity().to_owned();
                let req = self
                    .personal
                    .outgoing(value, &self.composer.draft.local_sources)?;
                self.personal.retry.insert(id.clone(), req.clone());
                let result = match client.secretary(req).await {
                    Ok(result) => result,
                    Err(e) => {
                        // A confirmed rejection made no reservation. A lost response
                        // must keep the original id until we can reconcile it.
                        if e.starts_with("HTTP 4") {
                            self.personal.retry.remove(&id);
                        }
                        return Err(e);
                    }
                };
                if result["to"]["identity"] != id {
                    return Err("personal_recipient_changed".into());
                }
                self.personal.retry.remove(&id);
                self.composer.draft.sent(Action::Write, value);
                self.personal.reading.follow();
            }
        }
        self.load_personal(&client, op == Operation::Older).await
    }

    pub(super) fn personal_block(&self, op: Operation) -> Option<&'static str> {
        let capability = match op {
            Operation::Send => "personal.dispatch.v2",
            Operation::Contacts | Operation::Profiles | Operation::Defaults => {
                "personal.contacts.v1"
            }
            Operation::Pending | Operation::Revoke => "personal.requests.v1",
            Operation::Records => "personal.evidence.v1",
            _ => return None,
        };
        if self.composer.disconnected || self.room.status.is_null() {
            Some(tr(
                "Offline · Ctrl+R reconnect · draft kept",
                "已离线 · Ctrl+R 重连 · 原稿已保留",
            ))
        } else if !self.capability(capability) {
            Some(tr(
                "Upgrade daemon for private chat · draft kept",
                "请升级守护进程以使用私聊 · 原稿已保留",
            ))
        } else {
            None
        }
    }

    pub(super) fn send_block(&self) -> Option<String> {
        if let Some(reason) = self.personal_block(Operation::Send) {
            return Some(reason.into());
        }
        if !self.personal.model.is_object() {
            return Some(match self.personal.unavailable.as_str() {
                "service_host_not_configured" => tr(
                    "Choose a secretary model in Settings · draft kept",
                    "请在配置中选择秘书模型 · 原稿已保留",
                )
                .into(),
                "chat_profile_not_configured" => tr(
                    "/profile Choose a chat model · draft kept",
                    "/profile 选择个人对话模型 · 原稿已保留",
                )
                .into(),
                reason => format!(
                    "{} · {}",
                    tr("Model offline · draft kept", "模型不可用 · 原稿已保留"),
                    reason
                ),
            });
        }
        None
    }

    pub(super) fn add_local_source(&mut self, path: &str) {
        let sources = &mut self.composer.draft.local_sources;
        if !self.personal.secretary()
            || sources.len() >= 32
            || !(std::path::Path::new(path).is_absolute() || path.starts_with("~/"))
            || path.len() > 4096
            || path.chars().any(char::is_control)
        {
            self.notice = tr(
                "Use an absolute path · up to 32 local sources",
                "请填写绝对路径 · 最多 32 个本机来源",
            )
            .into();
            return;
        }
        sources.push(path.into());
        self.notice = format!(
            "{} {} · /clear-sources",
            tr("Local sources", "本机来源"),
            sources.len()
        );
    }

    fn current_transfer(&self) -> Value {
        json!([
            self.personal.peer["address"],
            self.personal.model,
            self.composer.draft.editor.text,
            self.composer.draft.local_sources
        ])
    }

    pub(super) fn confirm_personal(&mut self) -> Option<(Op, String)> {
        if !self.personal_home()
            || self.send_block().is_some()
            || self.personal.transfer_review.take().as_ref() != Some(&self.current_transfer())
        {
            self.notice = tr(
                "Recipient or draft changed · review again",
                "接收方或草稿已变更，请重新核对",
            )
            .into();
            return None;
        }
        Some((
            Op::Personal(Operation::Send),
            self.composer.draft.editor.text.trim().to_owned(),
        ))
    }

    pub(super) fn send_personal(&mut self, value: String) -> Option<(Op, String)> {
        if let Some(reason) = self.send_block() {
            if !self.personal.model.is_object()
                && self.personal.unavailable == "chat_profile_not_configured"
                && self.personal_block(Operation::Send).is_none()
                && self.personal_block(Operation::Profiles).is_none()
                && self
                    .personal
                    .guided
                    .insert(self.personal.identity().to_owned())
            {
                return Some((Op::Personal(Operation::Profiles), String::new()));
            }
            self.notice = reason;
            return None;
        }
        let draft = &self.composer.draft;
        if draft.review_transfer || !draft.local_sources.is_empty() {
            let model = &self.personal.model;
            let account = model["source"]
                .as_str()
                .unwrap_or(tr("default account", "默认账号"));
            let selected = model["model"]
                .as_str()
                .unwrap_or(tr("host default", "宿主默认模型"));
            let mut preview = format!("{} · {} · {} / {} · {}\n{}\n",
                tr("Private chat", "个人对话"), self.personal.caption(),
                view::visible(text(&model["harness"])), view::visible(selected), view::visible(account),
                tr("The message below will be shared with the selected model and authorized chat context. Remove private data first. Esc to edit.",
                   "以下原话与已授权的对话上下文将发送给所选模型。请先移除隐私内容，Esc 返回编辑。"));
            if !draft.local_sources.is_empty() {
                preview.push_str(tr(
                    "Local only · /clear-sources",
                    "仅本机使用 · /clear-sources",
                ));
                for (i, path) in draft.local_sources.iter().enumerate() {
                    preview.push_str(&format!("\n{} · {}", i + 1, view::visible(path)));
                }
            }
            preview.push_str(&format!(
                "\n\n{}\n{value}",
                tr("Message to share", "本次发送的原话")
            ));
            self.personal.transfer_review = Some(self.current_transfer());
            self.dialog = Some(Dialog::Confirm(Op::Personal(Operation::Send), preview));
            return None;
        }
        Some((Op::Personal(Operation::Send), value))
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    #[test]
    fn dispatch_v2_retry_retains_the_same_protocol_and_request_id() {
        let mut thread = Thread {
            peer: json!({"address":{"identity":"p","role":"secretary"}}),
            ..Thread::default()
        };
        let raw = mint_random_hex(16).unwrap();
        let req = thread.outgoing(&raw, &[]).unwrap();
        assert_eq!(req["dispatch_protocol"], 2);
        thread.retry.insert("p".into(), req.clone());
        assert_eq!(thread.outgoing(&raw, &[]).unwrap(), req);
        // A lost reply belongs to the request originally sent. Resending
        // with a new protocol could create work the user never approved.
        let mut legacy = req.clone();
        legacy.as_object_mut().unwrap().remove("dispatch_protocol");
        thread.retry.insert("p".into(), legacy.clone());
        assert_eq!(thread.outgoing(&raw, &[]).unwrap(), legacy);
        let source = thread.outgoing(&raw, &["/private/path".into()]).unwrap();
        assert_eq!(source["text"], raw);
        assert_eq!(source["local_sources"], json!(["/private/path"]));
        assert_ne!(source["request_id"], req["request_id"]);
        let new = thread.outgoing(&mint_random_hex(16).unwrap(), &[]).unwrap();
        assert_eq!(new["dispatch_protocol"], 2);
        assert_ne!(new["request_id"], req["request_id"]);
    }

    #[test]
    fn esc_and_live_text_ignore_legacy_order_waits() {
        let mut thread = Thread::default();
        let parked = json!({"seq":1,"request_id":"one","status":"waiting",
            "progress":{"wait":{"kind":"order"}}});
        let later = json!({"seq":2,"request_id":"two","status":"waiting",
            "progress":{"wait":{"kind":"manager"}}});
        let mut active = json!({"seq":3,"request_id":"three","status":"generating","starts":1});
        thread.turns = vec![parked.clone(), later.clone(), active.clone()];
        assert!(thread.ticking());
        assert_eq!(thread.active(), Some("three"));
        thread.delta(&json!({"request_id":"one","text":"not live"}));
        thread.delta(&json!({"request_id":"three","text":"first","attempt":1}));
        assert_eq!(thread.live, "first");
        active["starts"] = json!(2);
        thread.set_page(&json!({"items":[parked,later,active]}), false);
        assert!(thread.live.is_empty());
        thread.delta(&json!({"request_id":"three","text":"late","attempt":1}));
        thread.delta(&json!({"request_id":"three","text":"new","attempt":2}));
        assert_eq!(thread.live, "new");
        thread.set_page(&json!({"items":[parked,later]}), false);
        assert_eq!(thread.active(), Some("two"));
        assert!(thread.live.is_empty());
        thread.set_page(&json!({"items":[parked]}), false);
        assert_eq!(thread.active(), None);
        thread.set_page(
            &json!({"items":[{"status":"done","progress":{"attempt":1}}]}),
            false,
        );
        assert!(!thread.ticking() && thread.active().is_none());
    }
}
