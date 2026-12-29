//! Explicit, single-turn project assistant. The ordinary editor stays local.
use super::*;
use agent_channel::admin_client::assistant::{self as api, Review, Share, Ticket};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Step {
    Open,
    Preview(Share),
    Submit,
    Cancel,
    Close,
    Receipt,
    Proposals,
    Work,
}

impl Step {
    pub(super) fn label(self) -> &'static str {
        match self {
            Step::Open => tr("Project assistant · one turn", "项目助手 · 仅本次"),
            Step::Preview(Share::Message) => {
                tr("Selected message only · no tools", "仅选定原话 · 无工具")
            }
            Step::Preview(Share::Project) => {
                tr("Message and project facts", "选定原话与本项目资料")
            }
            Step::Preview(Share::History) => tr(
                "Also share this device’s project summaries",
                "另含本设备本项目的助手摘要",
            ),
            Step::Submit => tr("Allow one model call", "同意本次模型调用"),
            Step::Close | Step::Cancel => tr("Cancel assistant request", "取消本次助手请求"),
            Step::Receipt => tr("Assistant receipt", "项目助手回执"),
            Step::Proposals | Step::Work => {
                tr("Review suggested project actions", "核对助手建议的项目操作")
            }
        }
    }

    pub(super) fn prompt(self) -> Option<&'static str> {
        match self {
            Step::Preview(_) => Some(tr(
                "Enter only the text to share this time. Your other draft stays local.",
                "请只输入本次同意发送的内容。原草稿保留在本机。",
            )),
            Step::Receipt => Some(tr(
                "Original request number · never resends the message",
                "原请求号 · 仅查询，不重发正文",
            )),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Session {
    review: Option<Review>,
    proposals: Vec<Value>,
}

fn unsupported() -> String {
    tr("Project assistant unavailable. Check the service version, model and read, chat and model permissions. Your draft stays local.",
       "当前不支持项目助手。请检查服务版本、接收模型及读取、对话、模型权限。草稿留在本机。").into()
}

fn details(review: &Review) -> String {
    let preview = review.preview();
    let shared = match review.share() {
        Share::Message => tr(
            "Only the following message. No tools.",
            "仅下方原话，无工具。",
        ),
        Share::Project => tr(
            "Message and authorized project facts.",
            "下方原话和经授权的项目资料。",
        ),
        Share::History => tr(
            "Message, project facts and this device’s prior assistant summaries for this project.",
            "下方原话、项目资料和本设备在本项目实例的既往助手摘要。",
        ),
    };
    format!(
        "{} · {}\n{} / {}\n{}\n{}\n{}\n\n{}",
        text(&preview["project"]),
        text(&preview["instance"]),
        text(&preview["recipient"]["harness"]),
        text(&preview["recipient"]["model"]),
        tr(
            "One project consultation may incur charges. Review proposed actions separately.",
            "本次项目咨询可能产生费用。建议操作须另行核对。"
        ),
        shared,
        review.ticket().request_id(),
        review.text()
    )
}

impl App {
    pub(super) fn local_only(&mut self) {
        self.composer.assistant = Session::default();
        self.dialog = Some(Dialog::Notice(
            tr(
                "Draft kept locally. Use /staff for team setup or /model for settings.",
                "原稿留在本机。可用 /staff 手选人员，或用 /model 配置。",
            )
            .into(),
        ));
    }

    fn assist_caps(&self) -> Result<&Value> {
        let caps = &self.data["assist_caps"];
        if !api::supported(caps)
            || caps["project"] != self.project
            || caps["instance"] != self.data["board"]["instance"]
        {
            return Err(unsupported());
        }
        Ok(caps)
    }

    pub(super) fn begin_assist(&mut self, step: Step) -> Option<(Op, String)> {
        if self.assist_caps().is_err() {
            self.dialog = Some(Dialog::Notice(unsupported()));
            return None;
        }
        let session = &self.composer.assistant;
        match step {
            Step::Open => {
                self.dialog = Some(Dialog::Pick(
                    vec![
                        Op::Local,
                        Op::Assist(Step::Preview(Share::Message)),
                        Op::Assist(Step::Preview(Share::Project)),
                        Op::Assist(Step::Preview(Share::History)),
                    ],
                    0,
                ))
            }
            Step::Preview(_) => {
                self.dialog = Some(Dialog::Write(Op::Assist(step), Editor::default()))
            }
            Step::Receipt => {
                let mut editor = Editor::default();
                if let Some(ticket) = &self.composer.draft.assist_ticket {
                    editor.insert(ticket.request_id());
                }
                self.dialog = Some(Dialog::Write(Op::Assist(step), editor));
            }
            Step::Proposals => {
                let options: Vec<_> = session
                    .proposals
                    .iter()
                    .map(|p| {
                        let label = format!(
                            "{} · {}",
                            text(&p["operation"]["kind"]),
                            text(&p["operation_id"])
                        );
                        (
                            label,
                            composer::Choice::Related(Op::Assist(Step::Work), p.clone()),
                        )
                    })
                    .collect();
                if options.is_empty() {
                    self.dialog = Some(Dialog::Notice(
                        tr(
                            "No proposals. Check the original receipt.",
                            "暂无建议操作，可查原回执。",
                        )
                        .into(),
                    ));
                } else {
                    self.composer.menu = Some(composer::Search {
                        contacts: false,
                        mention: false,
                        query: String::new(),
                        selected: 0,
                        options,
                    });
                }
            }
            _ => {}
        }
        None
    }

    pub(super) fn discard_assist(&mut self) -> Option<(Op, String)> {
        let review = self.composer.assistant.review.take()?;
        self.composer.draft.assist_ticket = Some(review.ticket().clone());
        Some((Op::Assist(Step::Cancel), String::new()))
    }

    pub(super) fn close_assist(&mut self) -> Option<(Op, String)> {
        if let Some(review) = self.composer.assistant.review.take() {
            self.track_assist(review.ticket());
        }
        (!self.composer.assist_active.is_empty())
            .then_some((Op::Assist(Step::Close), String::new()))
    }

    fn track_assist(&mut self, ticket: &Ticket) {
        if !self.composer.assist_active.contains(ticket) {
            self.composer.assist_active.push(ticket.clone());
        }
    }

    async fn cancel_active(&mut self, client: &AdminClient) -> Result<()> {
        let mut failure = None;
        for ticket in self.composer.assist_active.clone() {
            match client.assist_cancel(&ticket).await {
                Ok(reply) if reply["status"] != "generating" => {
                    self.composer.assist_active.retain(|t| *t != ticket)
                }
                _ => {
                    failure = Some(format!(
                        "{} · {}",
                        tr(
                            "Cancellation unconfirmed. Check the receipt",
                            "取消尚未确认，请核对回执"
                        ),
                        ticket.request_id()
                    ))
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    pub(super) async fn end_assist(&mut self) {
        if self.close_assist().is_some() {
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                self.cancel_active(&options()?.connect_client().await?)
                    .await
            })
            .await;
        }
        self.composer.assistant = Session::default();
    }
    fn assist_reply(&mut self, reply: Value) {
        if reply["status"] == "generating" {
            let prompt=tr("Still generating. Cancel this request? Press N to keep it running and check the same receipt later.",
                "仍在生成。要取消这次请求吗？按 N 保留运行，稍后可按原号查询。");
            self.dialog = Some(Dialog::Confirm(
                Op::Assist(Step::Cancel),
                format!("{} · {}", prompt, text(&reply["request_id"])),
            ));
            return;
        }
        self.composer.assistant.proposals = if reply["status"] == "done" {
            items(&reply["proposals"]).to_vec()
        } else {
            vec![]
        };
        let mut lines = vec![format!(
            "{} · {}",
            text(&reply["status"]),
            text(&reply["request_id"])
        )];
        if let Some(summary) = reply["summary"].as_str() {
            lines.push(summary.into());
        }
        if let Some(reason) = reply["reason"].as_str() {
            lines.push(reason.into());
        }
        if !self.composer.assistant.proposals.is_empty() {
            lines.push(
                tr(
                    "Review proposals with /assist-proposals. No work has been submitted.",
                    "用 /assist-proposals 逐项核对建议，尚未提交工作。",
                )
                .into(),
            );
        }
        self.dialog = Some(Dialog::Receipt(lines.join("\n\n")));
    }

    pub(super) async fn assist_action(
        &mut self,
        client: &AdminClient,
        step: Step,
        value: String,
    ) -> Result<()> {
        match step {
            Step::Close => return self.cancel_active(client).await,
            Step::Preview(share) => {
                let ticket = Ticket::new(
                    self.assist_caps()?,
                    mint_random_hex(16).map_err(|e| e.to_string())?,
                )?;
                let review = client.assist_preview(ticket, value, share).await?;
                self.dialog = Some(Dialog::Confirm(Op::Assist(Step::Submit), details(&review)));
                self.composer.assistant.review = Some(review);
                return Ok(());
            }
            Step::Work => {
                let review: Value =
                    serde_json::from_str(&value).map_err(|_| "invalid_assistant_proposal")?;
                if !self.composer.assistant.proposals.contains(&review) {
                    return Err("stale_assistant_proposal".into());
                }
                let action = api::proposal(self.assist_caps()?, &review)?;
                let label = format!(
                    "{} · {} · v{}\n{}\n{:#}",
                    self.project,
                    text(&review["operation_id"]),
                    review["revision"],
                    tr(
                        "Submit this action? An authorized worker may start.",
                        "提交此项操作？获授权的执行者可能开始工作。"
                    ),
                    review["card"]
                );
                self.room.reviewed_action = Some((action, review));
                self.dialog = Some(Dialog::Confirm(Op::SubmitAction, label));
                return Ok(());
            }
            _ => {}
        }
        let ticket = match step {
            Step::Submit => {
                let review = self
                    .composer
                    .assistant
                    .review
                    .as_ref()
                    .ok_or("missing_assistant_review")?;
                if !review.ticket().current(self.assist_caps()?) || details(review) != value {
                    self.composer.assistant.review = None;
                    return Err("assistant_review_changed".into());
                }
                review.ticket().clone()
            }
            Step::Receipt => match &self.composer.draft.assist_ticket {
                Some(ticket) if ticket.request_id() == value.trim() => ticket.clone(),
                _ => Ticket::new(self.assist_caps()?, value.trim().into())?,
            },
            Step::Cancel => self
                .composer
                .draft
                .assist_ticket
                .clone()
                .ok_or("missing_assistant_ticket")?,
            _ => return Err("invalid_assistant_step".into()),
        };
        self.composer.assistant.proposals.clear();
        self.composer.draft.assist_ticket = Some(ticket.clone());
        let result = match step {
            Step::Submit => {
                let review = self
                    .composer
                    .assistant
                    .review
                    .take()
                    .ok_or("missing_assistant_review")?;
                self.pointer.check_interrupt()?;
                self.track_assist(&ticket);
                let mut interrupt = self.pointer.interrupt.clone();
                tokio::select! {
                    result=client.assist_submit(&review)=>result,
                    _=interrupt.changed()=>client.assist_cancel(&ticket).await,
                }
            }
            Step::Cancel => client.assist_cancel(&ticket).await,
            _ => client.assist_receipt(&ticket).await,
        };
        match result {
            Ok(reply) => {
                if reply["status"] == "generating" {
                    self.track_assist(&ticket);
                } else {
                    self.composer.assist_active.retain(|t| *t != ticket);
                }
                self.assist_reply(reply);
            }
            Err(error) => {
                self.dialog = Some(Dialog::Notice(
                    format!("{}\n{}\n{}",error,ticket.request_id(),tr(
                "Use /assist-receipt to check this request. Nothing is automatically resent.",
                "可用 /assist-receipt 核对该请求。不会自动重发。")),
                ))
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};

    fn room() -> App {
        App {
            tab: Tab::Conversation,
            project: "p".into(),
            data: json!({"board":{"instance":"i"},
            "assist_caps":{"capabilities":[api::CAPABILITY],"project":"p","instance":"i",
                "permissions":["read","chat","model"],"policy_version":4}}),
            ..App::default()
        }
    }
    #[test]
    fn assistant_never_inherits_the_project_draft_or_old_chat_permissions() {
        let mut app = room();
        let marker = mint_random_hex(16).unwrap();
        app.room.status = json!({"version":4,"policy":{"secretary":{"harness":"pi"}},
            "capabilities":["secretary.interpret.v1","secretary.dialogue.v1","secretary.team.v1"]});
        app.paste(&marker);
        assert!(app.composer.draft.review_transfer);
        app.begin_assist(Step::Open);
        assert!(
            matches!(app.dialog,Some(Dialog::Pick(ref options,0)) if options[0]==Op::Local
            && options.iter().skip(1).all(|op| matches!(op,Op::Assist(Step::Preview(_)))))
        );
        app.begin_assist(Step::Preview(Share::Project));
        assert!(matches!(app.dialog,Some(Dialog::Write(_,ref editor)) if editor.text.is_empty()));
        app.data["assist_caps"]["capabilities"] = json!(["conversation.v1"]);
        app.begin_assist(Step::Open);
        assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
        assert_eq!(app.composer.draft.editor.text, marker);
        app.composer.draft.sent(Action::Write, &marker);
        assert!(!app.composer.draft.review_transfer);
        app.composer.draft.recall(true);
        assert!(app.composer.draft.review_transfer);
        assert_eq!(app.composer.draft.editor.text, marker);
    }

    #[tokio::test]
    async fn a_review_sends_only_explicit_text_and_escape_cancels_without_resubmitting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("assistant.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let router=Router::new().route("/api/v1/conversation",post(move |Json(req):Json<Value>|{
            tx.send(req.clone()).unwrap();
            async move{
                let status=match text(&req["action"]){
                    "assist.receipt" if req["request_id"]=="active"=>"generating",
                    "assist.preview"=>"review","assist.cancel"=>"cancelled","assist.submit"|"assist.receipt"=>"done",_=>"error"
                };
                Json(json!({"ok":true,"request_id":req["request_id"],"policy_version":4,"instance":"i",
                    "project":"p","share":"history","recipient":{"harness":"pi","model":"fixture"},"status":status,
                    "operation_id":"o","review_id":"v","revision":1,"expires_ms":4_102_444_800_000_i64,
                    "summary":"opaque","proposals":[]}))
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = AdminClient::connect_unix(path);
        let mut app = room();
        app.composer.draft.editor.insert("unshared");
        let _sender = app.pointer.begin_operation();
        for key in [KeyCode::Esc, KeyCode::Char('y')] {
            app.assist_action(&client, Step::Preview(Share::History), " shared ".into())
                .await
                .unwrap();
            let preview = seen.try_recv().unwrap();
            assert_eq!(preview["action"], "assist.preview");
            assert_eq!(preview["text"], " shared ");
            assert!(!preview.to_string().contains("unshared"));
            assert!(
                matches!(app.dialog,Some(Dialog::Confirm(_,ref detail)) if detail.contains("fixture") && detail.contains(" shared "))
            );
            let Some((Op::Assist(step), input)) = app.key(KeyEvent::from(key)) else {
                panic!("missing decision")
            };
            app.assist_action(&client, step, input).await.unwrap();
            let reply = seen.try_recv().unwrap();
            assert_eq!(reply["request_id"], preview["request_id"]);
            if key == KeyCode::Esc {
                assert_eq!(reply["action"], "assist.cancel");
                assert!(reply.get("text").is_none());
            } else {
                assert_eq!(reply["action"], "assist.submit");
                assert_eq!(reply["text"], preview["text"]);
                assert_eq!(reply["review_id"], "v");
            }
            assert_eq!(app.composer.draft.editor.text, "unshared");
            app.local_only();
            app.assist_action(&client, Step::Receipt, text(&preview["request_id"]).into())
                .await
                .unwrap();
            let read = seen.try_recv().unwrap();
            assert_eq!(read["action"], "assist.receipt");
            assert!(read.get("text").is_none() && read.get("approve").is_none());
        }
        for local in [false, true] {
            app.assist_action(&client, Step::Receipt, "active".into())
                .await
                .unwrap();
            assert_eq!(seen.try_recv().unwrap()["action"], "assist.receipt");
            assert!(matches!(
                app.dialog,
                Some(Dialog::Confirm(Op::Assist(Step::Cancel), _))
            ));
            let action = if local {
                app.key(KeyEvent::from(KeyCode::Char('n')));
                app.begin(Op::Local)
            } else {
                app.key(KeyEvent::from(KeyCode::Char('y')))
            };
            let Some((Op::Assist(step), value)) = action else {
                panic!("missing cancellation")
            };
            app.assist_action(&client, step, value).await.unwrap();
            let req = seen.try_recv().unwrap();
            assert_eq!(req["action"], "assist.cancel");
            assert_eq!(req["request_id"], "active");
            assert!(req.get("text").is_none() && app.composer.assist_active.is_empty());
        }
        task.abort();
    }
}
