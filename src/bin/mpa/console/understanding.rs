//! Approval applies only to an unresolved, locally typed request in the
//! displayed project. It never makes an action executable.
use super::*;

#[derive(Default)]
pub(super) struct Consent {
    permitted: Option<Value>,
    project: Option<Value>,
    suggestions: Option<(Value, Vec<String>)>,
    in_flight: Vec<Value>,
    request: Option<Value>,
    unknown: Vec<Value>,
}

async fn interpretation_receipt(client: &AdminClient, request: &Value) -> Result<Value> {
    let lookup = client.secretary(json!({
        "action":"draft","step":"recover_interpretation","project":request["project"],
        "request_id":request["request_id"],"expected_instance":request["expected_instance"]
    }));
    tokio::time::timeout(Duration::from_secs(5), lookup)
        .await
        .map_err(|_| "interpretation_receipt_timeout".to_owned())?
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
            .is_some_and(|key| *key == self.scope())
    }

    fn pending_request<'a>(&self, requests: &'a [Value]) -> Option<&'a Value> {
        let key = self.composer.draft.receipt_id.as_ref()?;
        requests.iter().find(|p| {
            p["request_id"] == *key
                && p["project"] == self.project
                && p["expected_instance"].is_string()
                && p["expected_instance"] == self.data["board"]["instance"]
        })
    }

    fn pending_interpretation(&self) -> Option<&Value> {
        self.pending_request(&self.composer.consent.unknown)
    }

    fn close_request(&mut self, key: &Value) {
        if self.composer.draft.receipt_id.as_ref() == Some(key) {
            self.composer.draft.receipt_id = None;
        }
    }

    pub(in crate::console) fn project_draft_options(&mut self) {
        self.clear_dialogue();
        self.begin_assist(assistant::Step::Open);
    }

    pub(super) fn local_only(&mut self) {
        self.composer.assistant = assistant::Session::default();
        self.clear_dialogue();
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
        let can_offer = self.room.status["policy"]["secretary"].is_object()
            && self.capability("secretary.interpret.v1")
            && !raw.trim().is_empty()
            && raw.len() <= 1024
            && self.data["board"]["instance"].is_string();
        // Disabling the model prevents a new turn, but the original instance
        // can still resolve its outstanding receipt without sending the text.
        if let Some(prior) = self.pending_interpretation().cloned() {
            self.clear_dialogue();
            let Ok(receipt) = interpretation_receipt(client, &prior).await else {
                self.unknown_interpretation(&prior, false);
                return Ok(());
            };
            let unreserved = receipt["status"] == "unreserved";
            self.interpreted(client, prior, receipt).await?;
            // Only a validated, permanently closed key allows a fresh offer.
            if !unreserved || !can_offer {
                return Ok(());
            }
        }
        if !can_offer {
            self.dialog=Some(Dialog::Notice(tr(
                "Draft kept locally. /staff opens team setup, /model opens settings, /chat shares a note. Use /ask to review a separate model question.",
                "原稿留在本机。/staff 手选人员，/model 设置模型，/chat 共享消息，/ask 单独核对咨询内容。").into()));
            return Ok(());
        }
        let d = &self.data["proposal"];
        let mut request = json!({"action":"draft","step":"interpret","permit":"utterance_only","text":raw,
            "expected_policy_version":self.room.status["version"],"project":self.project,
            "expected_instance":self.data["board"]["instance"]});
        if let Some(mention) = self.composer.draft.mention(&self.data["board"])? {
            request["mention"] = mention;
        }
        if self.proposal_active() {
            request["draft_id"] = d["draft_id"].clone();
            request["revision"] = d["revision"].clone();
        }
        request["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
        self.composer.consent.request = Some(request);
        if self.session_permission() && !self.composer.draft.review_transfer {
            return self.interpret_action(client, true, None).await;
        }
        self.composer.consent.permitted = None;
        self.composer.consent.project = None;
        self.composer.consent.suggestions = None;
        let mut options = vec![Op::Local, Op::Interpret(false), Op::Interpret(true)];
        if self.capability("secretary.dialogue.v1") && self.capability("secretary.team.v1") {
            options.push(Op::Dialogue);
        }
        self.dialog = Some(Dialog::Pick(options, 0));
        Ok(())
    }

    pub(super) fn consent_text(&self, session: bool) -> String {
        let scope = self.scope();
        let profile = &scope["profile"];
        let name = profile["model"]
            .as_str()
            .unwrap_or(tr("Host default", "宿主默认"));
        let policy = if session {
            tr(
                "Allow the same scope in this project until exit. /local revokes.",
                "授权本工程本次会话内同范围的直接输入。/local 撤销。",
            )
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
                "Only this text goes to the secretary model. Proposal only.",
                "仅向秘书模型发送本轮原话，只可拟办。"
            ),
            self.composer
                .consent
                .request
                .as_ref()
                .map(|r| text(&r["text"]))
                .unwrap_or_default()
        )
    }

    fn unknown_interpretation(&mut self, request: &Value, received: bool) {
        self.composer.consent.permitted = None;
        let state = if received {
            tr("Request received.", "服务已接收。")
        } else {
            tr("Delivery unconfirmed.", "尚未确认送达。")
        };
        self.dialog=Some(Dialog::Notice(format!("{state} {}\n{}",
            tr("Result unknown. No automatic retry. Enter checks the receipt. /staff works locally.",
            "结果未知，不会自动重发。回车查回执，/staff 可在本机继续。"),text(&request["request_id"]))));
    }

    async fn interpreted(
        &mut self,
        client: &AdminClient,
        request: Value,
        reply: Value,
    ) -> Result<bool> {
        if request["project"] != self.project
            || request["expected_instance"] != reply["instance"]
            || reply["instance"] != self.data["board"]["instance"]
        {
            return Err("stale_project_instance".into());
        }
        if (reply.get("request_id").is_some()
            || matches!(text(&reply["status"]), "unreserved" | "unknown"))
            && reply["request_id"] != request["request_id"]
        {
            return Err("invalid_interpretation_receipt".into());
        }
        if reply["status"] == "unknown" {
            self.unknown_interpretation(&request, true);
            return Ok(false);
        }
        let completed = if reply["status"] == "unreserved" {
            self.dialog=Some(Dialog::Notice(tr(
                "The service did not receive this request. The old key is closed. Review your draft before authorizing again.",
                "服务未收到请求，旧请求号已关闭。请核对保留的原稿后重新授权。").into()));
            false
        } else if reply["reason"] == "not_understood"
            || matches!(text(&reply["status"]), "discarded" | "interrupted")
        {
            self.local_only();
            false
        } else if reply["status"] == "answer" {
            self.data["local_answer"] = reply;
            true
        } else if reply["draft_id"].is_string() {
            self.data["local_answer"] = Value::Null;
            // A receipt describes the result of a previous step. A second
            // terminal may already have revised or cancelled that draft.
            self.data["proposal"] = client
                .secretary(json!({"action":"draft","step":"current",
                "project":self.project, "expected_instance":request["expected_instance"]}))
                .await?;
            true
        } else {
            return Err("invalid_interpretation_receipt".into());
        };
        self.composer
            .consent
            .unknown
            .retain(|p| p["request_id"] != request["request_id"]);
        self.close_request(&request["request_id"]);
        if completed {
            self.composer
                .draft
                .sent(Action::Write, text(&request["text"]));
        }
        Ok(completed)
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
        if let Err(error) = self.pointer.check_interrupt() {
            self.composer.consent.permitted = None;
            self.composer.consent.request = None;
            return Err(error);
        }
        let request = self
            .composer
            .consent
            .request
            .take()
            .ok_or("no_pending_interpretation")?;
        if request["project"] != self.project
            || request["expected_instance"] != self.data["board"]["instance"]
            || request["expected_policy_version"] != self.room.status["version"]
            || request.get("mention") != self.composer.draft.mention(&self.data["board"])?.as_ref()
            || request.get("mention").is_some()
                && request["text"] != self.composer.draft.editor.text.trim()
        {
            return Err("stale_interpretation_approval".into());
        }
        // A lost connection or a dropped future must never leave permission
        // active. Restore it only on a confirmed, uninterrupted result.
        let grant = session.then(|| self.scope());
        self.composer.consent.permitted = None;
        self.composer.draft.receipt_id = Some(request["request_id"].clone());
        self.composer.consent.unknown.push(request.clone());
        let call = client.secretary(request.clone());
        tokio::pin!(call);
        let mut interrupt = self.pointer.interrupt.clone();
        let answer = tokio::select! {
                r=&mut call=>r,
                changed=interrupt.changed()=>{
                    changed.map_err(|_|"terminal_closed".to_owned())?;
                    client.secretary(json!({"action":"draft","step":"interrupt","project":request["project"],
                        "expected_instance":request["expected_instance"],"request_id":request["request_id"]})).await
                }
        };
        let confirmed = answer.is_ok();
        let answer = match answer {
            Ok(reply) => reply,
            Err(_) => match interpretation_receipt(client, &request).await {
                Ok(receipt) => receipt,
                Err(_) => {
                    self.unknown_interpretation(&request, false);
                    return Ok(());
                }
            },
        };
        if self.interpreted(client, request, answer).await? && confirmed && !*interrupt.borrow() {
            self.composer.consent.permitted = grant;
        }
        Ok(())
    }
}

impl App {
    pub(super) fn clear_dialogue(&mut self) {
        self.composer.consent.permitted = None;
        self.composer.consent.request = None;
        self.composer.consent.project = None;
        self.composer.consent.suggestions = None;
    }
    pub(super) fn dialogue_consent(&self) -> String {
        let scope = self.scope();
        let profile = &scope["profile"];
        format!("{} · {} / {} · {}\n{}\n\n{}",
            self.project,text(&profile["harness"]),profile["model"].as_str().unwrap_or(tr("Host default","宿主默认")),
            profile["profile_id"].as_str().unwrap_or(tr("Host login","宿主登录")),
            tr("For this session, send directly typed messages, shared history and project context to this model. It may read names, workload, tasks and decisions. Replies are shared in this project. Review any action separately. /local revokes.",
            "本次会话中，向该模型发送当前原话及后续直接输入、项目共享历史和上下文，可查姓名、负载、工单、待决事项。答复在本项目共享。每项操作另行核对。输入 /local 撤销。"),
            self.composer.consent.request.as_ref().map(|r|text(&r["text"])).unwrap_or_default())
    }

    pub(super) fn approve_dialogue(&mut self, approval: &str) -> Result<String> {
        if approval != self.dialogue_consent() || !self.capability("secretary.dialogue.v1") {
            return Err("stale_dialogue_permission".into());
        }
        let pending = self
            .composer
            .consent
            .request
            .take()
            .ok_or("missing_dialogue_request")?;
        if pending["expected_instance"] != self.data["board"]["instance"]
            || pending["expected_policy_version"] != self.room.status["version"]
            || pending["project"] != self.project
            || !pending["text"].is_string()
        {
            return Err("stale_dialogue_permission".into());
        }
        self.clear_dialogue();
        self.composer.consent.project = Some(self.scope());
        Ok(text(&pending["text"]).to_owned())
    }

    pub(super) fn dialogue_permitted(&self) -> bool {
        self.capability("secretary.dialogue.v1")
            && self
                .composer
                .consent
                .project
                .as_ref()
                .is_some_and(|scope| *scope == self.scope())
    }

    pub(super) fn suggestion_choices(&self) -> Vec<(String, composer::Choice)> {
        let Some((scope, choices)) = &self.composer.consent.suggestions else {
            return vec![];
        };
        if !self.dialogue_permitted() || *scope != self.scope() {
            return vec![];
        }
        choices
            .iter()
            .map(|choice| {
                (
                    format!(
                        "{} · {}",
                        tr("Insert suggestion", "插入建议"),
                        view::visible(choice)
                    ),
                    composer::Choice::Suggestion(choice.clone()),
                )
            })
            .collect()
    }

    pub(super) fn remember_suggestions(&mut self, reply: &Value) {
        self.composer
            .consent
            .in_flight
            .retain(|v| v["request_id"] != reply["request_id"]);
        self.close_request(&reply["request_id"]);
        let choices = items(&reply["suggestions"])
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .take(4)
            .collect::<Vec<_>>();
        self.composer.consent.suggestions = (!choices.is_empty()
            && reply["status"] == "done"
            && reply["instance"] == self.data["board"]["instance"]
            && reply["authority_version"] == self.room.status["version"])
            .then(|| (self.scope(), choices));
    }

    pub(super) fn reserve_dialogue(&mut self, request: &Value) -> Result<()> {
        self.pointer.check_interrupt()?;
        if !self.dialogue_permitted() {
            return Err("project_dialogue_expired".into());
        }
        self.composer.draft.receipt_id = Some(request["request_id"].clone());
        self.composer.consent.in_flight.push(request.clone());
        Ok(())
    }

    pub(super) fn pending_dialogue(&self) -> Option<&Value> {
        self.pending_request(&self.composer.consent.in_flight)
    }

    pub(super) async fn dialogue_turn(
        &mut self,
        client: &AdminClient,
        raw: String,
        terminal: &mut ConsoleTerminal,
    ) -> Result<()> {
        // A receipt lookup never authorizes a new invocation, even after revocation.
        if let Some(key) = self.pending_dialogue().cloned() {
            let receipt = client
                .conversation(
                    json!({"action":"recover_dialogue","request_id":key["request_id"],
                "project":key["project"],"expected_instance":key["expected_instance"]}),
                )
                .await?;
            if matches!(text(&receipt["status"]), "done" | "interrupted")
                && receipt["request_id"] == key["request_id"]
            {
                if receipt["instance"] != key["expected_instance"] {
                    return Err("stale_dialogue_receipt".into());
                }
                self.remember_suggestions(&receipt);
                self.room.forget_request(&key["request_id"]);
                if receipt["status"] == "interrupted"
                    && receipt["reason"] == "dialogue_not_reserved"
                {
                    // Keep the draft editable. A fresh Enter is required to
                    // start another turn under the current scope.
                    self.dialog=Some(Dialog::Notice(tr(
                        "The request never arrived. Its old key is closed. Review your draft and press Enter to resend.",
                        "请求尚未送达，旧请求号已关闭。请核对保留的原稿，按回车重新发送。").into()));
                    return Ok(());
                }
                self.composer.draft.sent(Action::Write, text(&key["text"]));
                return self.load_room(client, self.project.clone(), false).await;
            }
            return Err(tr(
                "Pending receipt. Request not resent.",
                "正在核对回执，未再次发送。",
            )
            .into());
        }
        // A later dialogue grant covers different messages. It cannot
        // reissue an unresolved single-utterance proposal as a chat turn.
        if self.pending_interpretation().is_some() {
            return self.offer_interpretation(client, &raw).await;
        }
        if !self.dialogue_permitted() {
            return Err("project_dialogue_expired".into());
        }
        self.talk_action(client, Action::ModelChat, raw, terminal, true)
            .await
    }

    pub(super) async fn inquiry_action(
        &mut self,
        client: &AdminClient,
        value: &str,
        send: bool,
    ) -> Result<()> {
        if !send {
            if let Some((_, prior)) = &self.composer.draft.inquiry {
                if prior["sent"] == true {
                    if prior["project"] != self.project
                        || prior["expected_instance"] != self.data["board"]["instance"]
                    {
                        return Err("inquiry_review_changed".into());
                    }
                    let receipt = client
                        .secretary(json!({"action":"inquiry.recover",
                        "request_id":prior["request_id"],"project":prior["project"],
                        "expected_instance":prior["expected_instance"]}))
                        .await?;
                    if receipt["request_id"] != prior["request_id"]
                        || receipt["project"] != prior["project"]
                        || receipt["instance"] != prior["expected_instance"]
                    {
                        return Err("inquiry_review_changed".into());
                    }
                    if receipt["status"] == "interrupted"
                        && receipt["reason"] == "inquiry_not_reserved"
                    {
                        self.composer.draft.inquiry = None;
                        return Err(tr(
                            "The original key is closed. Review a new inquiry before sending.",
                            "原代问未送达，请求号已关闭。请重新核对后再发送。",
                        )
                        .into());
                    }
                    if !receipt["matter_id"].is_string() || !receipt["summary"].is_string() {
                        return Err("inquiry_review_changed".into());
                    }
                    self.composer.draft.inquiry = None;
                    self.notice = text(&receipt["summary"]).into();
                    return Ok(());
                }
            }
            let mut request = json!({"action":"inquiry.preview","project":self.project,"expected_instance":self.data["board"]["instance"],
                "request_id":mint_random_hex(16).map_err(|e|e.to_string())?,"text":value});
            let view = client.secretary(request.clone()).await.map_err(|e| {
                if e.contains("secretary_authority_changed") {
                    tr(
                        "Allow this project in secretary settings first.",
                        "请先在秘书设置中授权本项目。",
                    )
                    .to_owned()
                } else {
                    e
                }
            })?;
            let target = &view["source"]["leader"];
            let id = text(&target["address"]["id"]);
            if view["status"] != "review"
                || view["source"]["instance"] != request["expected_instance"]
                || !view["review_id"].is_string()
                || id.is_empty()
            {
                return Err("inquiry_review_changed".into());
            }
            let preview = format!(
                "{} · {} #{}\n{}\n\n{}",
                self.project,
                view::visible(text(&target["name"])),
                id,
                view::visible(text(&view["question"])),
                tr(
                    "Send only this question? The leader may reply if authorized.",
                    "仅发送这条问题？获授权的负责人可在空闲时回复。"
                )
            );
            request["action"] = json!("inquiry.send");
            request["confirm"] = json!(true);
            request["review_id"] = view["review_id"].clone();
            self.composer.draft.inquiry = Some((preview.clone(), request));
            self.dialog = Some(Dialog::Confirm(Op::Inquiry(true), preview));
            return Ok(());
        }
        let (old, request) = self
            .composer
            .draft
            .inquiry
            .as_mut()
            .ok_or("inquiry_review_changed")?;
        if value != *old
            || request["project"] != self.project
            || request["expected_instance"] != self.data["board"]["instance"]
        {
            return Err("inquiry_review_changed".into());
        }
        let outbound = request.clone();
        request["sent"] = json!(true);
        let result = client.secretary(outbound).await?;
        self.composer.draft.inquiry = None;
        self.refresh().await?;
        self.notice = text(&result["summary"]).into();
        Ok(())
    }
}

#[cfg(test)]
mod dialogue_tests {
    use super::*;
    fn configured() -> App {
        let mut app = App {
            project: "demo".into(),
            data: json!({"board":{"instance":"v"}}),
            ..App::default()
        };
        app.room.status = json!({"version":5,"policy":{"secretary":{"harness":"pi","model":"example"}},
            "capabilities":["secretary.dialogue.v1","secretary.team.v1"]});
        app.composer.consent.request = Some(json!({
            "action":"draft","step":"interpret","permit":"utterance_only",
            "text":"hello","project":"demo","expected_instance":"v","expected_policy_version":5
        }));
        app
    }

    #[test]
    fn workbench_keeps_drafts_local_even_with_an_old_session_permission() {
        let mut app = configured();
        let instance = app.data["board"]["instance"].clone();
        app.data["assist_caps"] = json!({"capabilities":["conversation.assist.v2"],"project":app.project,"instance":instance,
            "permissions":["read","chat","model"],"policy_version":4});
        app.composer.consent.permitted = Some(app.scope());
        app.composer.consent.project = Some(app.scope());
        let draft = mint_random_hex(16).unwrap();
        app.composer.draft.editor.insert(&draft);
        app.project_draft_options();
        assert!(!app.session_permission());
        assert!(app.composer.consent.request.is_none());
        assert!(
            matches!(&app.dialog, Some(Dialog::Pick(options,0)) if options.first()==Some(&Op::Local)
            && options.iter().skip(1).all(|op| matches!(op,Op::Assist(_))))
        );
        assert_eq!(app.composer.draft.editor.text, draft);
    }

    #[tokio::test]
    async fn verified_mention_follows_only_the_unchanged_selection_in_this_panel() {
        let client = AdminClient::connect_unix("/no-mpa-test-socket".into());
        use composer::Draft;
        use KeyCode::{Char, Enter};
        let press = |app: &mut App, code| assert!(app.key(KeyEvent::from(code)).is_none());
        let mut app = configured();
        app.tab = Tab::Conversation;
        app.data["board"]["seats"]["42"] = json!({"display_name":"person"});
        app.reset();
        app.room.status = json!({"version":1,"policy":{"secretary":{"harness":"pi","model":"fixture"}},"capabilities":["secretary.interpret.v1"]});
        let reference = json!({"agent_id":"42","member_ref":"ref-a"});
        app.data["board"]["member_refs"]["42"] = reference.clone();
        press(&mut app, Char('@'));
        press(&mut app, Enter);
        press(&mut app, Char('x'));
        let original = app.composer.draft.editor.text.clone();
        app.offer_interpretation(&client, &original).await.unwrap();
        assert_eq!(
            app.composer.consent.request.as_ref().unwrap()["mention"],
            reference
        );
        assert!(!app.consent_text(false).contains("ref-a"));
        app.dialog = None;
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        app.paste("@");
        assert_eq!(app.composer.draft.editor.text, original);
        assert!(app.offer_interpretation(&client, &original).await.is_err());
        app.composer.draft = Draft::default();
        app.paste(&original);
        app.offer_interpretation(&client, &original).await.unwrap();
        assert!(app
            .composer
            .consent
            .request
            .as_ref()
            .unwrap()
            .get("mention")
            .is_none());
        app.dialog = None;
        app.composer.draft = Draft::default();
        press(&mut app, Char('@'));
        app.data["board"]["member_refs"]["42"]["member_ref"] = json!("ref-b");
        press(&mut app, Enter);
        assert!(app.composer.draft.mention(&app.data["board"]).is_err());
        app.composer.draft = Draft::default();
        press(&mut app, Char('@'));
        press(&mut app, Enter);
        app.switch(Tab::Work);
        app.switch(Tab::Conversation);
        assert!(app.composer.draft.mention(&app.data["board"]).is_err());
    }

    #[tokio::test]
    async fn lost_interpretation_preserves_the_original_key_and_revokes_consent() {
        let mut app = configured();
        let _sender = app.pointer.begin_operation();
        app.composer.consent.request.as_mut().unwrap()["request_id"] = json!("review-lost");
        let request = app.composer.consent.request.clone().unwrap();
        app.composer.draft.editor.insert("hello");
        let client = AdminClient::connect_unix("/no-mpa-test-socket".into());
        let approval = app.consent_text(true);
        let result = app.interpret_action(&client, true, Some(&approval)).await;
        assert!(!app.session_permission());
        assert_eq!(app.composer.consent.unknown, [request]);
        assert_eq!(app.composer.draft.editor.text, "hello");
        assert!(result.is_ok());
        assert!(
            matches!(&app.dialog, Some(Dialog::Notice(note)) if note.contains("review-lost")
            && note.contains(tr("Delivery unconfirmed.", "尚未确认送达。")))
        );
    }

    #[tokio::test]
    async fn failed_send_checks_only_the_original_interpretation_even_after_a_dialogue_grant() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        use ratatui::{layout::Rect, TerminalOptions, Viewport};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().route(
            "/api/v1/secretary",
            post(move |Json(req): Json<Value>| {
                tx.send(req.clone()).unwrap();
                async move {
                    if req["step"] == "recover_interpretation" {
                        return (
                            StatusCode::OK,
                            Json(json!({"instance":"v","request_id":req["request_id"],
                        "status":req["request_id"],"kind":"interpret"})),
                        );
                    }
                    (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({"error":"connection_lost"})),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = AdminClient::connect_unix(path);
        let raw = "opaque-request-data";
        for status in ["unreserved", "unknown", "answer"] {
            let mut app = configured();
            let _control = app.pointer.begin_operation();
            app.room.status["capabilities"]
                .as_array_mut()
                .unwrap()
                .push(json!("secretary.interpret.v1"));
            let pending = app.composer.consent.request.as_mut().unwrap();
            pending["text"] = json!(raw);
            pending["request_id"] = json!(status);
            app.composer.draft.editor.insert(raw);
            let approval = app.consent_text(true);
            app.interpret_action(&client, true, Some(&approval))
                .await
                .unwrap();
            let lookup = json!({"action":"draft","step":"recover_interpretation","project":"demo",
                "expected_instance":"v","request_id":status});
            assert_eq!(seen.try_recv().unwrap()["step"], "interpret");
            assert_eq!(seen.try_recv().unwrap(), lookup);
            assert!(!app.session_permission());
            assert_eq!(app.pending_interpretation().is_some(), status == "unknown");
            assert_eq!(
                app.composer.draft.editor.text.is_empty(),
                status == "answer"
            );
            if status == "unknown" {
                let draft = std::mem::take(&mut app.composer.draft);
                app.composer.draft.editor.insert(raw);
                assert!(app.pending_interpretation().is_none());
                app.composer.draft = draft;
                app.data["board"]["instance"] = json!("new");
                assert!(app.pending_interpretation().is_none());
                app.data["board"]["instance"] = json!("v");
                app.composer.consent.request = configured().composer.consent.request;
                app.approve_dialogue(&app.dialogue_consent()).unwrap();
                let mut terminal = Terminal::with_options(
                    CrosstermBackend::new(io::stdout()),
                    TerminalOptions {
                        viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
                    },
                )
                .unwrap();
                app.dialogue_turn(&client, raw.into(), &mut terminal)
                    .await
                    .unwrap();
                assert_eq!(seen.try_recv().unwrap(), lookup);
                assert!(!app.dialogue_permitted());
                assert!(app.pending_interpretation().is_some());
            }
            assert!(seen.try_recv().is_err());
        }
        server.abort();
    }

    #[tokio::test]
    async fn disabled_model_recovers_only_the_original_key_and_instance() {
        use axum::{routing::post, Json, Router};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disabled.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().route(
            "/api/v1/secretary",
            post(move |Json(req): Json<Value>| {
                tx.send(req.clone()).unwrap();
                async move {
                    Json(json!({"instance":"v","request_id":req["request_id"],
                        "status":req["request_id"],"kind":"interpret"}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = AdminClient::connect_unix(path);
        for status in ["answer", "unknown", "unreserved"] {
            let mut app = configured();
            let mut prior = app.composer.consent.request.take().unwrap();
            prior["request_id"] = json!(status);
            app.composer.consent.unknown.push(prior.clone());
            app.composer.draft.editor.insert("hello");
            app.room.status["capabilities"] = json!(["secretary.interpret.v1"]);
            app.room.status["version"] = json!(6);
            app.room.status["policy"]["secretary"] = Value::Null;

            app.offer_interpretation(&client, "hello").await.unwrap();
            app.composer.draft.receipt_id = Some(prior["request_id"].clone());
            app.data["board"]["instance"] = json!("replacement");
            app.offer_interpretation(&client, "hello").await.unwrap();
            assert!(seen.try_recv().is_err());
            assert_eq!(app.composer.consent.unknown, [prior]);
            assert!(app.composer.consent.request.is_none());
            assert_eq!(app.composer.draft.editor.text, "hello");

            app.data["board"]["instance"] = json!("v");
            app.offer_interpretation(&client, "hello").await.unwrap();
            assert_eq!(
                seen.try_recv().expect("same-instance receipt lookup"),
                json!({"action":"draft","step":"recover_interpretation","project":"demo",
                    "expected_instance":"v","request_id":status})
            );
            assert!(seen.try_recv().is_err());
            assert!(app.composer.consent.request.is_none());
            assert!(!app.session_permission());
            assert_eq!(app.pending_interpretation().is_some(), status == "unknown");
            assert_eq!(
                app.composer.draft.editor.text.is_empty(),
                status == "answer"
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn early_interrupt_leaves_no_interpretation_to_recover() {
        let mut app = configured();
        app.composer.consent.permitted = Some(app.scope());
        // Esc was consumed during the preceding preview await. The local
        // ledger must remain empty even when no server can be contacted.
        let sender = app.pointer.begin_operation();
        sender.send_replace(true);
        let client = AdminClient::connect_unix("/no-mpa-test-socket".into());
        assert!(app.interpret_action(&client, true, None).await.is_err());
        assert!(app.composer.consent.unknown.is_empty());
        assert!(!app.session_permission());
    }

    #[test]
    fn early_interrupt_does_not_register_an_unsent_turn() {
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        let sender = app.pointer.begin_operation();
        sender.send_replace(true);
        let req = json!({"request_id":"not-sent"});
        assert!(app.reserve_dialogue(&req).is_err());
        assert!(app.composer.consent.in_flight.is_empty());
        assert!(app.dialogue_permitted());
        let _next = app.pointer.begin_operation();
        sender.send_replace(true);
        app.reserve_dialogue(&req).unwrap();
        assert_eq!(app.composer.consent.in_flight, [req]);
    }

    #[test]
    fn project_grant_is_scoped_and_revoked_on_instance_or_policy_change() {
        let mut app = configured();
        assert!(!app.dialogue_permitted());
        let preview = app.dialogue_consent();
        app.room.status["version"] = json!(6);
        assert!(app.approve_dialogue(&preview).is_err());
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        assert!(!app.session_permission());
        for n in 0..30 {
            app.reserve_dialogue(&json!({"request_id":n})).unwrap();
            app.remember_suggestions(&json!({"request_id":n}));
        }
        assert!(app.dialogue_permitted());
        app.room.status["version"] = json!(6);
        assert!(!app.dialogue_permitted());
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        app.room.status["policy"]["secretary"]["model"] = json!("other");
        assert!(!app.dialogue_permitted());
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        app.scope_changed("demo", "v2");
        assert!(!app.dialogue_permitted());
        assert!(app.composer.consent.project.is_none());
    }

    #[test]
    fn revoked_dialogue_can_recover_only_its_existing_request() {
        for calls in [1, 25] {
            let mut app = configured();
            app.approve_dialogue(&app.dialogue_consent()).unwrap();
            for n in 1..=calls {
                app.reserve_dialogue(&json!({"request_id":n,"text":format!("turn {n}"),
                    "project":"demo","expected_instance":"v"}))
                    .unwrap();
            }
            app.composer.draft.editor.insert("edited");
            app.local_only();
            assert!(!app.dialogue_permitted());
            assert_eq!(app.pending_dialogue().unwrap()["request_id"], calls);
            let draft = std::mem::take(&mut app.composer.draft);
            assert!(app.pending_dialogue().is_none());
            app.composer.draft = draft;
            assert!(app.reserve_dialogue(&json!({})).is_err());
            assert!(app.pending_dialogue().is_some());
            app.data["board"]["instance"] = json!("other");
            assert!(app.pending_dialogue().is_none());
            app.data["board"]["instance"] = json!("v");
            app.remember_suggestions(&json!({"request_id":calls}));
            assert!(app.pending_dialogue().is_none());
        }
    }

    #[test]
    fn only_a_scoped_menu_pick_can_insert_a_suggestion() {
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        app.remember_suggestions(&json!({"status":"done","authority_version":5,"instance":"v","suggestions":["opaque-a","opaque-b"]}));
        assert!(app.composer.draft.editor.text.is_empty());
        let options = app.suggestion_choices();
        assert_eq!(options.len(), 2);
        app.composer.menu = Some(composer::Search {
            contacts: false,
            mention: false,
            query: String::new(),
            selected: 1,
            options,
        });
        assert!(app.menu_key(KeyCode::Enter).is_none());
        assert_eq!(app.composer.draft.editor.text, "opaque-b");
        assert!(app.composer.draft.review_transfer);
        app.room.status["version"] = json!(6);
        assert!(app.suggestion_choices().is_empty());
        app.local_only();
        assert!(app.suggestion_choices().is_empty());
    }

    #[tokio::test]
    async fn pasted_drafts_require_preview_even_with_session_consent() {
        let mut app = configured();
        app.tab = Tab::Conversation;
        app.room.status["capabilities"] = json!([
            "secretary.interpret.v1",
            "secretary.dialogue.v1",
            "secretary.team.v1"
        ]);
        app.composer.consent.permitted = Some(app.scope());
        app.paste("opaque");
        assert!(app.composer.draft.review_transfer);
        let client = AdminClient::connect_unix("/no-mpa-test-socket".into());
        app.offer_interpretation(&client, "opaque").await.unwrap();
        assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
        assert!(!app.session_permission());
        assert!(app.composer.consent.unknown.is_empty());
        app.composer.draft.sent(Action::Write, "opaque");
        assert!(!app.composer.draft.review_transfer);
        app.composer.draft.recall(true);
        assert!(app.composer.draft.review_transfer);
    }

    #[tokio::test]
    async fn unanswered_drafts_stay_local_without_model_permission() {
        let mut app = configured();
        app.composer.consent.request = None;
        app.composer.draft.editor.insert("opaque-payload");
        app.room.status["policy"]["secretary"] = Value::Null;
        let client = AdminClient::connect_unix("/no-mpa-test-socket".into());
        app.offer_interpretation(&client, "opaque-payload")
            .await
            .unwrap();
        assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
        assert!(app.composer.consent.request.is_none());
        assert_eq!(app.composer.draft.editor.text, "opaque-payload");
    }
}
