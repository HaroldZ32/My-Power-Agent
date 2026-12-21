//! Approval applies only to an unresolved, locally typed request in the
//! displayed project. It never makes an action executable.
use super::*;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Consent {
    permitted: Option<(Instant, Value)>,
    request: Option<Value>,
    unknown: Vec<Value>,
}

impl App {
    fn scope(&self) -> Value {
        json!({"instance":self.data["board"]["instance"],
            "version":self.room.status["version"],"profile":self.room.status["policy"]["secretary"]})
    }

    pub(super) fn session_permission(&self) -> bool {
        self.composer
            .consent
            .permitted
            .as_ref()
            .is_some_and(|(at, key)| {
                at.elapsed() < Duration::from_secs(900) && *key == self.scope()
            })
    }

    pub(super) fn local_only(&mut self) {
        self.composer.consent.permitted = None;
        self.composer.consent.request = None;
        self.dialog=Some(Dialog::Notice(tr(
            "Local only. Your text is intact. Use /staff to select people or /model for settings.",
            "已关闭会话授权，保留原稿。可用 /staff 手选人员，或用 /model 配置。").into()));
    }

    pub(super) async fn offer_interpretation(
        &mut self,
        client: &AdminClient,
        raw: &str,
    ) -> Result<()> {
        if !self.room.status["policy"]["secretary"].is_object()
            || !items(&self.room.status["capabilities"])
                .iter()
                .any(|v| v == "secretary.interpret.v1")
            || !agent_channel::secretary::proposal::interpret::eligible(raw, self.proposal_active())
            || !self.data["board"]["instance"].is_string()
        {
            self.dialog=Some(Dialog::Notice(tr(
                "Draft kept locally. /staff opens team setup, /model opens settings, /chat shares a note. Use /ask to review a separate model question.",
                "原稿留在本机。/staff 手选人员，/model 设置模型，/chat 共享消息，/ask 单独核对咨询内容。").into()));
            return Ok(());
        }
        let d = &self.data["proposal"];
        let mut request = json!({"action":"draft","step":"interpret","permit":"utterance_only","text":raw,
            "expected_policy_version":self.room.status["version"],"project":self.project,
            "expected_instance":self.data["board"]["instance"]});
        if self.proposal_active() {
            request["draft_id"] = d["draft_id"].clone();
            request["revision"] = d["revision"].clone();
        }
        if let Some(prior) = self
            .composer
            .consent
            .unknown
            .iter()
            .find(|p| p["text"] == raw && p["expected_instance"] == request["expected_instance"])
            .cloned()
        {
            let receipt = client
                .secretary(
                    json!({"action":"draft","step":"recover_interpretation","project":self.project,
                "request_id":prior["request_id"],"expected_instance":request["expected_instance"]}),
                )
                .await?;
            if receipt["status"] != "unreserved" {
                return self.interpreted(client, prior, receipt).await;
            }
            // Only the store can attest that no reservation exists and
            // permanently fence the old key. A transport error or an
            // unknown receipt must never grant permission to charge again.
            if receipt["instance"] != prior["expected_instance"]
                || receipt["request_id"] != prior["request_id"]
            {
                return Err("invalid_interpretation_receipt".into());
            }
            self.composer
                .consent
                .unknown
                .retain(|old| old["request_id"] != prior["request_id"]);
            self.composer.consent.permitted = None;
        }
        request["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
        self.composer.consent.request = Some(request);
        if self.session_permission() {
            return self.interpret_action(client, true, None).await;
        }
        self.composer.consent.permitted = None;
        self.dialog = Some(Dialog::Pick(
            vec![Op::Local, Op::Interpret(false), Op::Interpret(true)],
            0,
        ));
        Ok(())
    }

    pub(super) fn consent_text(&self, session: bool) -> String {
        let scope = self.scope();
        let profile = &scope["profile"];
        let name = profile["model"]
            .as_str()
            .unwrap_or(tr("Host default", "宿主默认"));
        let policy = if session {
            tr("For 15 min or until exit, allow the same scope for unresolved turns here. /local revokes.",
            "授权本工程本次会话内同范围的未识别原话，最长 15 分钟。/local 撤销。")
        } else {
            tr("Once only.", "仅本次。")
        };
        format!(
            "{} · {} · {} / {}\n{}\n{policy}\n\n{}",
            self.project,
            text(&profile["harness"]),
            profile["profile_id"]
                .as_str()
                .unwrap_or(tr("Host login", "宿主登录")),
            name,
            tr(
                "Only this text goes to the secretary model. May cost money. Proposal only.",
                "仅向秘书模型发送本轮原话。可能收费，只可拟办。"
            ),
            self.composer
                .consent
                .request
                .as_ref()
                .map(|r| text(&r["text"]))
                .unwrap_or_default()
        )
    }

    async fn interpreted(
        &mut self,
        client: &AdminClient,
        request: Value,
        reply: Value,
    ) -> Result<()> {
        if request["expected_instance"] != reply["instance"]
            || reply["instance"] != self.data["board"]["instance"]
        {
            return Err("stale_project_instance".into());
        }
        if reply["status"] == "unknown" {
            self.composer.consent.permitted = None;
            self.dialog=Some(Dialog::Notice(format!("{}\n{}",
                tr("Result unknown. No automatic retry. Enter checks the receipt. /staff works locally.",
                "结果未知，不会自动重发。回车查回执，/staff 可在本机继续。"),text(&request["request_id"]))));
            return Ok(());
        }
        self.composer
            .consent
            .unknown
            .retain(|p| p["request_id"] != request["request_id"]);
        if reply["reason"] == "not_understood"
            || matches!(text(&reply["status"]), "discarded" | "interrupted")
        {
            self.local_only();
            return Ok(());
        }
        if reply["status"] == "answer" {
            self.data["local_answer"] = reply;
        } else if reply["draft_id"].is_string() {
            self.data["local_answer"] = Value::Null;
            // A receipt describes the result of a previous step. A second
            // terminal may already have revised or cancelled that draft.
            self.data["proposal"] = client
                .secretary(json!({"action":"draft","step":"current",
                "project":self.project, "expected_instance":request["expected_instance"]}))
                .await?;
        } else {
            return Err("invalid_interpretation_receipt".into());
        }
        self.composer
            .draft
            .sent(Action::Write, text(&request["text"]));
        Ok(())
    }

    pub(super) async fn interpret_action(
        &mut self,
        client: &AdminClient,
        session: bool,
        approval: Option<&str>,
    ) -> Result<()> {
        if approval.map_or_else(
            || !self.session_permission(),
            |v| v != self.consent_text(session),
        ) {
            return Err("stale_interpretation_approval".into());
        }
        let request = self
            .composer
            .consent
            .request
            .take()
            .ok_or("no_pending_interpretation")?;
        if request["expected_instance"] != self.data["board"]["instance"]
            || request["expected_policy_version"] != self.room.status["version"]
        {
            return Err("stale_interpretation_approval".into());
        }
        if session && approval.is_some() {
            self.composer.consent.permitted = Some((Instant::now(), self.scope()));
        }
        self.composer.consent.unknown.push(request.clone());
        let call = client.secretary(request.clone());
        tokio::pin!(call);
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        let answer = loop {
            tokio::select! {
                r=&mut call=>break r?,
                _=tick.tick()=>{
                    if event::poll(Duration::ZERO).map_err(|e|e.to_string())? {
                        if let Event::Key(k)=event::read().map_err(|e|e.to_string())? {
                            if k.kind!=KeyEventKind::Release && (k.code==KeyCode::Esc ||
                                k.code==KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL)) {
                                self.composer.consent.permitted=None;
                                break client.secretary(json!({"action":"draft","step":"interrupt","project":request["project"],
                                    "expected_instance":request["expected_instance"],"request_id":request["request_id"]})).await?
                            }
                        }
                    }
                }
            }
        };
        self.interpreted(client, request, answer).await
    }
}
