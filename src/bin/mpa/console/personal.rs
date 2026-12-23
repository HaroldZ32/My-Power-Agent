//! The default composer sends the user's own words. Project forms and the
//! shared timeline are explicit destinations with separate drafts.
use super::*;
use agent_channel::admin_client::ProjectEventStream;
use composer::{Choice, Draft, Search};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Contacts,
    Open,
    Profiles,
    Defaults,
    Review,
    Bind,
    Workspace,
    Send,
    Update,
    Interrupt,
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
    pub live: String,
    pub scroll: u16,
    pub next: Option<i64>,
    drafts: BTreeMap<String, Draft>,
    guided: BTreeSet<String>,
    binding: Option<Value>,
    hidden: BTreeMap<String, i64>,
    retry: BTreeMap<String, Value>,
}

impl Thread {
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
        self.scroll = 0;
        self.binding = None;
        self.set_page(page, false);
    }

    pub fn active(&self) -> Option<&str> {
        self.turns
            .iter()
            .find(|v| matches!(v["status"].as_str(), Some("queued" | "generating")))?["request_id"]
            .as_str()
    }

    pub fn visible(&self) -> impl Iterator<Item = &Value> {
        let floor = self
            .hidden
            .get(self.identity())
            .copied()
            .unwrap_or_default();
        self.turns
            .iter()
            .filter(move |v| v["seq"].as_i64().unwrap_or_default() > floor)
    }

    pub fn delta(&mut self, event: &Value) {
        if self.active().is_some_and(|id| event["request_id"] == id) {
            if let Some(s) = event["text"]
                .as_str()
                .filter(|s| self.live.len() + s.len() <= 32768)
            {
                self.live.push_str(s);
            }
        }
    }

    fn set_page(&mut self, page: &Value, older: bool) {
        let mut turns = items(&page["items"]).to_vec();
        if older && self.peer["address"] == page["peer"]["address"] {
            turns.append(&mut self.turns);
        } else if self.active().is_some_and(|key| {
            !turns
                .iter()
                .any(|v| v["request_id"] == key && v["status"] == "generating")
        }) {
            self.live.clear();
        }
        self.turns = turns;
        if self.active().is_none() {
            self.live.clear();
        }
        self.next = page["next"].as_i64();
        self.peer = page["peer"].clone();
        self.model = page["model"].clone();
        self.unavailable = text(&page["unavailable"]).into();
    }

    fn visibility(&mut self, restore: bool) {
        let id = self.identity().to_owned();
        if restore {
            self.hidden.remove(&id);
        } else {
            let last = self
                .turns
                .iter()
                .rev()
                .find(|v| !matches!(v["status"].as_str(), Some("queued" | "generating")))
                .and_then(|v| v["seq"].as_i64())
                .unwrap_or_default();
            self.hidden.insert(id, last);
        }
        self.scroll = 0;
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
        let page = client.secretary(req).await?;
        self.personal.set_page(&page, older);
        if self.personal_home() && self.editing() {
            self.mark_personal_seen(client).await?;
        }
        self.composer.disconnected = false;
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
                let mut label = Thread::label(c);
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
            Operation::Workspace | Operation::Clear | Operation::Restore => unreachable!(),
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
                            "New messages only. One paid turn per send. No project or run changes.",
                            "仅新消息生效，每条一轮，可能计费。任职及工程运行不变。"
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
                client.secretary(choice).await?;
                self.personal.binding = None;
                self.notice = tr(
                    "Chat model saved · draft kept",
                    "已保存对话模型 · 原稿已保留",
                )
                .into();
            }
            Operation::Update | Operation::Older => {}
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
                let req = match self.personal.retry.get(&id).filter(|v| v["text"] == value) {
                    Some(r) => r.clone(),
                    None => json!({"action":"personal.send","to":self.personal.peer["address"],
                        "request_id":mint_random_hex(16).map_err(|e|e.to_string())?,
                        "text":value,"fingerprint":self.personal.model["fingerprint"]}),
                };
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
                self.personal.scroll = 0;
            }
        }
        self.load_personal(&client, op == Operation::Older).await
    }

    pub(super) fn send_personal(&mut self, value: String) -> Option<(Op, String)> {
        if self.composer.disconnected || self.room.status.is_null() {
            self.notice = tr(
                "Offline · Ctrl+R reconnect · draft kept",
                "已离线 · Ctrl+R 重连 · 原稿已保留",
            )
            .into();
        } else if !self.capability("personal.chat.v1") {
            self.notice = tr(
                "Upgrade daemon for private chat · draft kept",
                "请升级守护进程以使用私聊 · 原稿已保留",
            )
            .into();
        } else if !self.personal.model.is_object() {
            if self.personal.unavailable == "chat_profile_not_configured"
                && self
                    .personal
                    .guided
                    .insert(self.personal.identity().to_owned())
            {
                return Some((Op::Personal(Operation::Profiles), String::new()));
            }
            self.notice = if self.personal.unavailable == "service_host_not_configured" {
                tr(
                    "Choose a secretary model in Settings · draft kept",
                    "请在配置中选择秘书模型 · 原稿已保留",
                )
                .into()
            } else {
                format!(
                    "{} · {}",
                    tr("Model offline · draft kept", "模型不可用 · 原稿已保留"),
                    self.personal.unavailable
                )
            };
        } else {
            return Some((Op::Personal(Operation::Send), value));
        }
        None
    }
}
