//! Approval applies only to an unresolved, locally typed request in the
//! displayed project. It never makes an action executable.
use super::*;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Consent {
    permitted: Option<(Instant, Value)>,
    project: Option<(Instant, Value, u8)>,
    suggestions: Option<(Value, Vec<String>)>,
    in_flight: Vec<Value>,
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
        let mut interrupt = self.pointer.interrupt.clone();
        let answer = tokio::select! {
                r=&mut call=>r?,
                changed=interrupt.changed()=>{
                    changed.map_err(|_|"terminal_closed".to_owned())?;
                    self.composer.consent.permitted=None;
                    client.secretary(json!({"action":"draft","step":"interrupt","project":request["project"],
                        "expected_instance":request["expected_instance"],"request_id":request["request_id"]})).await?
                }
        };
        self.interpreted(client, request, answer).await
    }
}

type Routed = Option<(Op, String)>;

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
            tr("For 15 minutes or 20 questions, send unresolved messages, shared history and project context to this model. It may read names, workload, tasks and decisions. Charges may apply. Replies are shared in this project. Review any action separately. /local revokes.",
            "最多 15 分钟、20 轮。向该模型发送当前及后续未识别原话、项目共享历史和上下文，可查姓名、负载、工单、待决事项。可能产生费用，答复在本项目共享。每项操作另行核对。输入 /local 撤销。"),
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
        self.composer.consent.project = Some((Instant::now(), self.scope(), 20));
        Ok(text(&pending["text"]).to_owned())
    }

    pub(super) fn dialogue_permitted(&self) -> bool {
        self.capability("secretary.dialogue.v1")
            && self
                .composer
                .consent
                .project
                .as_ref()
                .is_some_and(|(start, scope, left)| {
                    *left > 0
                        && start.elapsed() < Duration::from_secs(900)
                        && *scope == self.scope()
                })
    }

    pub(super) fn remember_suggestions(&mut self, reply: &Value) {
        self.composer
            .consent
            .in_flight
            .retain(|v| v["request_id"] != reply["request_id"]);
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
        let consent = &mut self.composer.consent;
        if let Some((_, _, left)) = &mut consent.project {
            *left -= 1;
        }
        consent.in_flight.push(request.clone());
        Ok(())
    }

    pub(super) fn pending_dialogue(&self, raw: &str) -> Option<&Value> {
        self.composer.consent.in_flight.iter().find(|v| {
            v["text"] == raw
                && v["project"] == self.project
                && v["expected_instance"].is_string()
                && v["expected_instance"] == self.data["board"]["instance"]
        })
    }

    pub(super) async fn dialogue_turn(
        &mut self,
        client: &AdminClient,
        raw: String,
        terminal: &mut ConsoleTerminal,
    ) -> Result<()> {
        // A paid turn may have used the last allowed call. A receipt lookup
        // authorizes no new model use, even after expiry or local revocation.
        if let Some(key) = self.pending_dialogue(&raw).cloned() {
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
                    // start another turn under the current scope and budget.
                    self.dialog=Some(Dialog::Notice(tr(
                        "The request never arrived. Its old key is closed. Review your draft and press Enter to resend.",
                        "请求尚未送达，旧请求号已关闭。请核对保留的原稿，按回车重新发送。").into()));
                    return Ok(());
                }
                self.composer.draft.sent(Action::Write, &raw);
                return self.load_room(client, self.project.clone(), false).await;
            }
            return Err(tr(
                "Pending receipt. No repeat charge.",
                "正在核对回执，未再次发送。",
            )
            .into());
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
        let raw = self.composer.draft.editor.text.trim().to_owned();
        if !send {
            let mut request = json!({"action":"inquiry.preview","project":self.project,"expected_instance":self.data["board"]["instance"],
                "request_id":mint_random_hex(16).map_err(|e|e.to_string())?,"text":value});
            if let Some((old, req)) = &self.inquiry {
                if *old == raw
                    && req["project"] == self.project
                    && req["expected_instance"] == request["expected_instance"]
                {
                    // The previous response may have been lost. Reuse the exact
                    // reviewed request, without reissuing an uncertain send.
                    if req["sent"] == true {
                        let receipt = client
                            .secretary(json!({"action":"receipt","request_id":req["request_id"]}))
                            .await;
                        if let Ok(done) = receipt {
                            self.inquiry = None;
                            self.composer.draft.sent(Action::Write, &raw);
                            self.refresh().await?;
                            self.notice = text(&done["summary"]).into();
                            return Ok(());
                        }
                        request["request_id"] = req["request_id"].clone();
                    }
                }
            }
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
                    "Send only this question? An authorized idle reply may incur a charge.",
                    "仅发送这条问题？已授权的空闲回复可能产生费用。"
                )
            );
            request["action"] = json!("inquiry.send");
            request["confirm"] = json!(true);
            request["review_id"] = view["review_id"].clone();
            self.inquiry = Some((raw, request));
            self.dialog = Some(Dialog::Confirm(Op::Inquiry(true), preview));
            return Ok(());
        }
        let (old, request) = self.inquiry.as_mut().ok_or("inquiry_review_changed")?;
        if raw != *old
            || request["project"] != self.project
            || request["expected_instance"] != self.data["board"]["instance"]
        {
            return Err("inquiry_review_changed".into());
        }
        let outbound = request.clone();
        request["sent"] = json!(true);
        let result = client.secretary(outbound).await?;
        self.inquiry = None;
        self.composer.draft.sent(Action::Write, &raw);
        self.refresh().await?;
        self.notice = text(&result["summary"]).into();
        Ok(())
    }

    pub(super) fn dialogue_control(&mut self, raw: &str) -> Option<Routed> {
        let key = raw.trim().trim_end_matches(['。', '？', '?', '.']);
        if self.capability("secretary.inquiries.v1") {
            let question = match key {
                "问他卡在哪儿了"
                | "问她卡在哪儿了"
                | "问他卡在哪了"
                | "问他卡在哪里了"
                | "问负责人卡在哪儿了"
                | "ask the lead what's blocked" => {
                    Some("目前卡在哪儿了？请说一下原因和需要的协助。")
                }
                _ => key
                    .strip_prefix("问负责人 ")
                    .or_else(|| key.strip_prefix("ask the lead "))
                    .map(str::trim)
                    .filter(|v| !v.is_empty()),
            };
            if let Some(text) = question {
                let last = &self.data["local_answer"];
                let implicit = key.starts_with("问他") || key.starts_with("问她");
                if self.project.is_empty()
                    || (implicit
                        && (last["project"] != self.project
                            || last["instance"] != self.data["board"]["instance"]
                            || last["topic"] != "team_leader"))
                {
                    self.dialog = Some(Dialog::Notice(
                        tr(
                            "Which project's leader? Select a project and ask who leads it first.",
                            "要问哪个项目的负责人？请选中项目，先查「谁在管」。",
                        )
                        .into(),
                    ));
                    return Some(None);
                }
                return Some(Some((Op::Inquiry(false), text.to_owned())));
            }
        }
        let index = match key {
            "只办第一件" | "只办第一个" | "only the first" => Some(0),
            "只办第二件" | "只办第二个" | "only the second" => Some(1),
            "只办第三件" | "只办第三个" | "only the third" => Some(2),
            "只办第四件" | "只办第四个" | "only the fourth" => Some(3),
            _ => None,
        };
        if let Some(i) = index {
            let next = self
                .composer
                .consent
                .suggestions
                .as_ref()
                .filter(|(k, _)| *k == self.scope())
                .and_then(|(_, v)| v.get(i))
                .cloned();
            let Some(choice) = next else {
                self.dialog = Some(Dialog::Notice(
                    tr(
                        "Which proposal do you mean? No action taken.",
                        "指的是哪一项？还没有办理。",
                    )
                    .into(),
                ));
                return Some(None);
            };
            self.composer.consent.suggestions = None;
            self.composer.draft.sent(Action::Write, raw);
            // Copy the selected line to the editable composer only. The user
            // can revise it before previewing through the usual local route.
            let line = if self.proposal_route(&choice) || choice.starts_with("交办 ") {
                choice
            } else {
                format!("交办 {choice}")
            };
            self.composer.draft.editor.insert(&line);
            self.notice = tr(
                "Selected draft only. Edit or press Enter to review.",
                "只保留所选草稿。可修改，回车核对。",
            )
            .into();
            return Some(None);
        }
        match key {
            "先不做" | "先别办" | "先不要调人" | "not now" => {
                self.composer.consent.suggestions = None;
                self.room.forget_review();
                if self.proposal_active() && key != "先不要调人" {
                    self.composer.draft.sent(Action::Write, raw);
                    return Some(self.start_proposal("取消草案".into()));
                }
                self.composer.draft.sent(Action::Write, raw);
                self.dialog = Some(Dialog::Notice(
                    tr(
                        "No new action. Earlier receipts are unchanged.",
                        "没有办理新操作，已办回执不变。",
                    )
                    .into(),
                ));
            }
            "刚才说的是另一个项目" | "说的是另一个工程" | "another project" => {
                self.composer.draft.sent(Action::Write, raw);
                self.clear_dialogue();
                self.room.forget_review();
                self.choose_project();
            }
            "那给他加个测试" | "给他加个测试" | "加一个测试" => {
                self.dialog = Some(Dialog::Notice(
                    tr(
                        "Add a test case or a tester?",
                        "要加一个测试用例，还是加一名测试人员？",
                    )
                    .into(),
                ));
                self.composer.draft.sent(Action::Write, raw);
            }
            "只在本机" | "撤销会话授权" | "关闭会话授权" => {
                self.composer.draft.sent(Action::Write, raw);
                self.local_only();
            }
            _ => return None,
        }
        Some(None)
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
        app.composer.consent.request = Some(
            json!({"text":"hello","project":"demo","expected_instance":"v","expected_policy_version":5}),
        );
        app
    }

    #[tokio::test]
    async fn early_interrupt_leaves_no_interpretation_to_recover() {
        let mut app = configured();
        app.composer.consent.permitted = Some((Instant::now(), app.scope()));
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
    fn early_interrupt_spends_no_dialogue_turn() {
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        let sender = app.pointer.begin_operation();
        sender.send_replace(true);
        let req = json!({"request_id":"not-sent"});
        assert!(app.reserve_dialogue(&req).is_err());
        assert!(app.composer.consent.in_flight.is_empty());
        assert_eq!(app.composer.consent.project.as_ref().unwrap().2, 20);
        let _next = app.pointer.begin_operation();
        sender.send_replace(true);
        app.reserve_dialogue(&req).unwrap();
        assert_eq!(app.composer.consent.project.as_ref().unwrap().2, 19);
    }

    #[test]
    fn project_grant_is_distinct_bounded_and_revoked_on_instance_or_policy_change() {
        let mut app = configured();
        assert!(!app.dialogue_permitted());
        let preview = app.dialogue_consent();
        app.room.status["version"] = json!(6);
        assert!(app.approve_dialogue(&preview).is_err());
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        assert!(!app.session_permission());
        for n in 0..20 {
            app.reserve_dialogue(&json!({"request_id":n})).unwrap();
        }
        assert!(app.reserve_dialogue(&json!({})).is_err());
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        assert!(app.dialogue_permitted());
        app.composer.consent.project.as_mut().unwrap().0 -= Duration::from_secs(902);
        assert!(!app.dialogue_permitted());
        let mut app = configured();
        app.approve_dialogue(&app.dialogue_consent()).unwrap();
        app.scope_changed("demo", "v2");
        assert!(!app.dialogue_permitted());
        assert!(app.composer.consent.project.is_none());
    }

    #[test]
    fn exhausted_or_expired_dialogue_can_recover_only_its_existing_request() {
        for calls in [1, 20] {
            let mut app = configured();
            app.approve_dialogue(&app.dialogue_consent()).unwrap();
            for n in 1..=calls {
                app.reserve_dialogue(&json!({"request_id":n,"text":format!("turn {n}"),
                    "project":"demo","expected_instance":"v"}))
                    .unwrap();
            }
            let text = format!("turn {calls}");
            if calls == 1 {
                app.composer.consent.project.as_mut().unwrap().0 -= Duration::from_secs(901);
            }
            assert!(!app.dialogue_permitted());
            assert_eq!(app.pending_dialogue(&text).unwrap()["request_id"], calls);
            assert!(app.pending_dialogue("different").is_none());
            assert!(app.reserve_dialogue(&json!({})).is_err());
            app.local_only();
            assert!(app.pending_dialogue(&text).is_some());
            app.data["board"]["instance"] = json!("other");
            assert!(app.pending_dialogue(&text).is_none());
            app.data["board"]["instance"] = json!("v");
            app.remember_suggestions(&json!({"request_id":calls}));
            assert!(app.pending_dialogue(&text).is_none());
        }
    }

    #[test]
    fn selecting_an_alternative_only_populates_the_local_editor() {
        let mut app = configured();
        let reply = json!({"status":"done","authority_version":5,"instance":"v","suggestions":["增加两个人","交办 面板回归"]});
        app.remember_suggestions(&reply);
        assert!(matches!(app.dialogue_control("只办第二件"), Some(None)));
        assert_eq!(app.composer.draft.editor.text, "交办 面板回归");
        assert!(app.composer.consent.suggestions.is_none());
        app.remember_suggestions(&reply);
        app.dialogue_control("刚才说的是另一个项目");
        assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
        assert!(app.composer.consent.suggestions.is_none());
        app.remember_suggestions(&reply);
        app.local_only();
        assert!(app.composer.consent.suggestions.is_none());
    }
}
