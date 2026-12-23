//! The default composer sends the user's own words. Project forms and the
//! shared timeline are explicit destinations with separate drafts.
use super::*;
use agent_channel::admin_client::ProjectEventStream;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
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
    hidden: BTreeMap<String, i64>,
    retry: BTreeMap<String, Value>,
}

impl Thread {
    fn identity(&self) -> &str {
        text(&self.peer["address"]["identity"])
    }

    pub fn caption(&self) -> String {
        let name = view::visible(text(&self.peer["name"]));
        format!("{} · {name}", tr("Secretary", "秘书"))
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
        self.composer.disconnected = false;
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
