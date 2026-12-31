//! One editor, separate drafts by immutable recipient and appointment.
//! Private text never enters secretary history or the intent interpreter.
use super::*;
use agent_channel::admin_client::ProjectEventStream;
use composer::{Choice, Draft, Search};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Contacts,
    Open,
    Update,
    Older,
    Send,
    Ack,
    Authorize,
    Inquiry,
    Revoke,
    Confirm,
}

#[derive(Default)]
pub(super) struct Mailbox {
    pub stream: Option<ProjectEventStream>,
    pub(super) view: snapshot::Cursor,
    peer: Value,
    pub messages: Vec<Value>,
    pub reading: reading::Viewport,
    drafts: BTreeMap<String, Draft>,
    retry: BTreeMap<String, Value>,
    policy: Option<Value>,
    before: Option<i64>,
}

impl Mailbox {
    pub fn open(&self) -> bool {
        self.peer.is_object()
    }
    pub fn caption(&self) -> String {
        format!(
            "{} #{} · {}",
            tr("Private", "私信"),
            text(&self.peer["address"]["id"]),
            view::visible(text(&self.peer["name"]))
        )
    }
    fn key(&self) -> String {
        if self.open() {
            self.peer["address"].to_string()
        } else {
            String::new()
        }
    }
    fn switch(&mut self, draft: &mut Draft, peer: Value) {
        self.drafts.insert(self.key(), std::mem::take(draft));
        self.peer = peer;
        *draft = self.drafts.remove(&self.key()).unwrap_or_default();
        self.clear_page();
    }

    pub(super) fn invalidate(&mut self, hint: Option<&Value>) {
        self.clear_page();
        self.view = snapshot::Cursor::blocked(hint);
        self.stream = None;
        if self.open() {
            self.peer = json!({"address":self.peer["address"]});
        }
    }

    fn clear_page(&mut self) {
        self.view = snapshot::Cursor::default();
        self.messages.clear();
        self.before = None;
        self.reading = reading::Viewport::default();
        self.policy = None;
    }
}

impl App {
    pub(super) fn direct_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let draft = &mut self.composer.draft;
        let op = match key.code {
            Esc => {
                self.direct.switch(draft, Value::Null);
                self.direct.stream = None;
                return Some((Op::Refresh, String::new()));
            }
            Char('d') if ctrl => Operation::Contacts,
            Char('r') if ctrl => Operation::Update,
            Char('k') if ctrl => {
                self.search(false);
                return None;
            }
            Char('a') if ctrl => Operation::Ack,
            Char('f') if ctrl => Operation::Inquiry,
            Char('w') if ctrl => Operation::Authorize,
            Char('x') if ctrl => Operation::Revoke,
            Char('n' | 'j') if ctrl => {
                draft.editor.multiline("\n");
                return None;
            }
            Char(_) if ctrl => return None,
            Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                draft.editor.multiline("\n");
                return None;
            }
            PageUp => {
                if self.direct.reading.page_up() && self.direct.before.is_some() {
                    Operation::Older
                } else {
                    return None;
                }
            }
            PageDown => {
                self.direct.reading.page_down();
                return None;
            }
            Up | Down => {
                draft.recall(key.code == Up);
                return None;
            }
            Enter => {
                let value = draft.editor.text.trim();
                if value.is_empty() {
                    return None;
                }
                self.dialog=Some(Dialog::Confirm(Op::Direct(Operation::Send),format!("{}\n{}\n\n{}",
                    self.direct.caption(),tr("Only this person. Their authorized model may reply. No project actions.",
                    "仅此人可收取。已授权的模型可能回复。不会派单。"),view::visible(value))));
                return None;
            }
            c => {
                draft.editor.edit(c);
                return None;
            }
        };
        Some((Op::Direct(op), String::new()))
    }

    async fn contact_menu(&mut self, client: &AdminClient) -> Result<()> {
        let mut options = Vec::new();
        let mut query = json!({"limit":50});
        let mut pages = snapshot::Cursor::default();
        loop {
            let page = client.contacts(query.clone()).await?;
            pages.advance(&page)?;
            for peer in items(&page["contacts"]) {
                let id = text(&peer["address"]["id"]);
                if id != "0" {
                    options.push((
                        format!("#{id}  {}", view::visible(text(&peer["name"]))),
                        Choice::Contact(peer.clone()),
                    ));
                }
            }
            let Some(next) = page["next"].as_str() else {
                break;
            };
            query["cursor"] = json!(next);
        }
        if options.is_empty() {
            return Err(tr("No contacts", "尚无联系人").into());
        }
        self.composer.menu = Some(Search {
            contacts: true,
            mention: false,
            query: String::new(),
            selected: 0,
            options,
        });
        Ok(())
    }

    async fn authorize_dialogue(
        &mut self,
        client: &AdminClient,
        operation: Operation,
    ) -> Result<()> {
        if operation != Operation::Revoke && !self.capability("direct.reply_scope.v1") {
            return Err(tr(
                "Upgrade the daemon before granting reply access.",
                "请先升级守护进程，再授权私信回复。",
            )
            .into());
        }
        let peer = &self.direct.peer["address"];
        let mut req = json!({"action":"policy.preview","to":peer,"from":{"id":"0","identity":"human:0","role":"human"},"project":self.project});
        let revoke = operation == Operation::Revoke;
        let inquiry = operation == Operation::Inquiry;
        if inquiry {
            req["from"] = client.contacts(json!({"role":"secretary"})).await?["contacts"][0]
                ["address"]
                .clone();
        }
        let current = client
            .direct_messages(if revoke {
                json!({"action":"policy.get","to":peer})
            } else {
                req.clone()
            })
            .await?;
        let warning = if revoke {
            req = json!({"action":"policy.revoke","to":peer,"version":current["version"]});
            tr(
                "Revoke idle replies immediately. Previous receipts remain.",
                "立即撤销空闲回复。已发生的回执保留。",
            )
            .to_owned()
        } else {
            req["action"] = json!("policy.set");
            req["version"] = current["version"].clone();
            req["scope"] = current["scope"].clone();
            format!(
                "{} · {} · {}\n{}",
                self.project,
                text(&current["harness"]),
                current["model"].as_str().unwrap_or("default"),
                if inquiry {
                    tr("Replace the current permission. Allow replies to new, confirmed inquiries from the secretary until revoked. No file access. Ctrl+X revokes.",
                       "替换当前许可。允许回复秘书新发的经确认的代问，直至撤销。无文件权限。Ctrl+X 撤销。")
                } else {
                    tr("Replace the current permission. Allow replies to new one-to-one messages from you until revoked. Only the message text is shared. No files or jobs. Ctrl+X revokes.",
                       "替换当前许可。允许回复你新发的单人私信，直至撤销。仅分享该条原话，无文件或工单权限。Ctrl+X 撤销。")
                }
            )
        };
        req["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
        self.direct.policy = Some(req);
        self.dialog = Some(Dialog::Confirm(
            Op::Direct(Operation::Confirm),
            format!("{}\n{warning}", self.direct.caption()),
        ));
        Ok(())
    }

    pub(super) async fn direct_action(
        &mut self,
        client: &AdminClient,
        op: Operation,
        value: &str,
    ) -> Result<()> {
        match op {
            Operation::Contacts => return self.contact_menu(client).await,
            Operation::Open => {
                let peer: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
                let stream = client.subscribe_direct().await?;
                self.direct.switch(&mut self.composer.draft, peer);
                self.direct.stream = Some(stream);
            }
            _ if !self.direct.open() => return Err(tr("Select a contact", "请先选择联系人").into()),
            Operation::Update | Operation::Older => {}
            Operation::Authorize | Operation::Inquiry | Operation::Revoke => {
                return self.authorize_dialogue(client, op).await
            }
            Operation::Confirm => {
                let req = self
                    .direct
                    .policy
                    .clone()
                    .ok_or(tr("Review again", "请重新核对"))?;
                let receipt = client.direct_messages(req).await?;
                if snapshot::stamp(&receipt).is_some()
                    && self.direct.view.changed(&receipt) == snapshot::Decision::Reset
                {
                    self.invalidate_views(Some(&receipt));
                } else {
                    self.direct.view.receipt(&receipt);
                }
                self.direct.policy = None;
                self.notice = format!(
                    "{} · {}",
                    tr("Idle replies", "空闲回复"),
                    if receipt["status"] == "enabled" {
                        tr("enabled", "已允许")
                    } else {
                        tr("revoked", "已撤销")
                    }
                );
            }
            Operation::Ack => {
                let Some(mail) = self
                    .direct
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m["recipient"] == true && m["read_ms"].is_null())
                else {
                    self.notice = tr("No unread mail on this page", "本页无未读消息").into();
                    return Ok(());
                };
                let receipt = client.direct_messages(json!({"action":"ack","request_id":format!("read-{}",text(&mail["message_id"])),"message_id":mail["message_id"]})).await?;
                self.direct.view.receipt(&receipt);
            }
            Operation::Send => {
                let body = self.composer.draft.editor.text.trim().to_owned();
                let key = self.direct.key();
                let prior = self
                    .direct
                    .retry
                    .get(&key)
                    .filter(|r| r["text"] == body)
                    .cloned();
                let request = match prior {
                    Some(v) => v,
                    None => {
                        json!({"action":"send","to":[self.direct.peer["address"]],"text":body,"request_id":mint_random_hex(16).map_err(|e|e.to_string())?})
                    }
                };
                self.direct.retry.insert(key.clone(), request.clone());
                let result = client.direct_messages(request).await?;
                if result["status"] != "delivered" {
                    return Err(tr("Delivery unknown", "投递结果未知").into());
                }
                self.direct.view.receipt(&result);
                self.direct.retry.remove(&key);
                self.composer.draft.sent(Action::Write, &body);
                self.direct.reading.follow();
                self.notice = tr("Delivered", "已投递").into();
            }
        }
        if let Err(error) = self.read_mail(client, op == Operation::Older).await {
            self.invalidate_views(None);
            if error == "local_view_expired" {
                return self.read_mail(client, false).await;
            }
            return Err(error);
        }
        Ok(())
    }

    async fn read_mail(&mut self, client: &AdminClient, older: bool) -> Result<()> {
        if self.direct.stream.is_none() {
            self.direct.stream = Some(client.subscribe_direct().await?);
        }
        self.watch_views(client).await;
        let status = if self.room.status.is_null() {
            Some(client.secretary(json!({"action":"status"})).await?)
        } else {
            None
        };
        let address = &self.direct.peer["address"];
        let contacts = client.contacts(json!({"address":address})).await?;
        let peer = contacts["contacts"][0].clone();
        if peer["address"] != *address {
            return Err("contact_changed".into());
        }
        let before = if older {
            let Some(before) = self.direct.before else {
                return Ok(());
            };
            before
        } else {
            i64::MAX
        };
        let fetch = |before| {
            client.direct_messages(
                json!({"action":"list","with":address["identity"],"before":before,"limit":25}),
            )
        };
        let mut page = fetch(before).await?;
        let mut span = snapshot::Cursor::from_page(&contacts)?;
        span.advance(&page)?;
        if span.ordered() && self.view_signals.is_none() {
            return Err("local_view_disconnected".into());
        }
        if !older {
            self.direct
                .reading
                .fill_gap(&self.direct.messages, &mut page, fetch)
                .await?;
        }
        match self.direct.view.page(&page, older) {
            snapshot::Decision::Apply => (),
            snapshot::Decision::Ignore => return Ok(()),
            _ => return Err("local_view_expired".into()),
        }
        self.composer.disconnected = false;
        if let Some(status) = status {
            self.room.status = status;
        }
        self.direct.peer = peer;
        self.direct.reading.merge_page(
            &mut self.direct.messages,
            &mut self.direct.before,
            &page,
            older,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_view_disconnect_retains_only_the_address_and_user_draft() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        let address = json!({"id":"7","identity":"original"});
        app.direct.switch(
            &mut app.composer.draft,
            json!({"name":"private","address":address}),
        );
        app.composer.draft.editor.insert("unsent");
        app.direct
            .messages
            .push(json!({"reference":{"state":"READY"}}));
        app.direct.policy = Some(json!({"approval":true}));
        app.direct.before = Some(21);
        let stamp = |epoch, n| json!({"view_epoch":epoch,"snapshot_seq":n});
        app.direct.view.advance(&stamp("old", 500)).unwrap();
        assert!(app.view_changed(&stamp("current", 1), true).is_some());
        assert_eq!(app.direct.peer, json!({"address":address}));
        assert!(app.direct.policy.is_none() && app.direct.before.is_none());
        assert!(app.direct.messages.is_empty());
        assert!(app.direct.view.advance(&stamp("old", 600)).is_err());
        app.direct.view.advance(&stamp("current", 2)).unwrap();
        app.direct
            .messages
            .push(json!({"reference":{"state":"RUNNING"}}));
        app.disconnect_views();
        assert!(app.direct.messages.is_empty());
        assert_eq!(app.composer.draft.editor.text, "unsent");
        app.direct.view.advance(&stamp("restart", 1)).unwrap();
        assert!(app.direct.view.advance(&stamp("current", 700)).is_err());
    }

    #[test]
    fn private_composer_keeps_personal_drafts_out_of_secretary_actions_and_reused_ids() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.composer.draft.editor.insert("secretary");
        let peer = |identity: &str| json!({"name":"Kim","address":{"id":"3","identity":identity}});
        app.direct.switch(&mut app.composer.draft, peer("a"));
        app.paste("/staff private");
        assert!(app
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_none());
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm(Op::Direct(Operation::Send), _))
        ));
        app.dialog = None;
        app.direct.switch(&mut app.composer.draft, peer("b"));
        assert!(app.composer.draft.editor.text.is_empty());
        app.direct.switch(&mut app.composer.draft, peer("a"));
        assert_eq!(app.composer.draft.editor.text, "/staff private");
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.composer.draft.editor.text, "secretary");
    }
}
