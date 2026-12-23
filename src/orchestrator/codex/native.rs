//! Personal Codex sessions may ask for information. They still use a
//! read-only sandbox and approvalPolicy=never. Never elevate tool scope.
use super::*;
use crate::orchestrator::host::native::{Answer, Interactions, Prompt, Start, Ticket};

const QUESTIONS: &str = "item/tool/requestUserInput";
const ELICIT: &str = "mcpServer/elicitation/request";

#[derive(Debug)]
struct Field {
    id: String,
    prompt: Prompt,
    values: Vec<Value>,
}

fn plain(s: &Value) -> Option<&str> {
    s.as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
}

fn fields(params: &Value) -> Option<Vec<Field>> {
    // Codex 0.179.0 sets isBlocking=false even when it waits for the
    // client in default mode. Keep the reader free and honor withdrawal.
    let questions = params["questions"].as_array()?;
    if !(1..=3).contains(&questions.len()) {
        return None;
    }
    let mut keys = HashSet::new();
    let mut result = vec![];
    for q in questions {
        let id = plain(&q["id"])?;
        if !keys.insert(id) || q.get("isSecret").is_some_and(|v| v != false) {
            return None;
        }
        let header = q["header"].as_str()?;
        let question = plain(&q["question"])?;
        let mut choices = vec![];
        let mut values = vec![];
        if !q["options"].is_null() {
            for choice in q["options"].as_array()? {
                let label = plain(&choice["label"])?;
                let desc = choice["description"].as_str()?;
                if values.iter().any(|s: &Value| s == label) {
                    return None;
                }
                choices.push(if desc.trim().is_empty() {
                    label.into()
                } else {
                    format!("{label} · {desc}")
                });
                values.push(json!(label));
            }
        }
        result.push(Field {
            id: id.into(),
            prompt: Prompt::Question {
                question: if header.trim().is_empty() {
                    question.into()
                } else {
                    format!("{header} · {question}")
                },
                allow_text: choices.is_empty() || q["isOther"] == true,
                choices,
            },
            values,
        });
    }
    Some(result)
}

// Accept only an unambiguous, plain, single-field form from our own MCP
// server. URL, auth, formatted and externally scoped requests are declined.
fn form(p: &Value) -> Option<Vec<Field>> {
    if p["serverName"] != "agent_channel"
        || p["mode"] != "form"
        || !p["environmentId"].is_null()
        || !p["url"].is_null()
        || !p["_meta"].is_null()
    {
        return None;
    }
    let schema = &p["requestedSchema"];
    let props = schema["properties"].as_object()?;
    let (id, field) = props.iter().next()?;
    if props.len() != 1
        || schema["type"] != "object"
        || schema["required"] != json!([id])
        || !matches!(id.as_str(), "answer" | "choice" | "selection" | "response")
        || !field
            .as_object()?
            .keys()
            .all(|k| matches!(k.as_str(), "title" | "type" | "enum" | "description"))
    {
        return None;
    }
    let mut question = format!("agent_channel · {} · {id}", plain(&p["message"])?);
    for key in ["title", "description"] {
        if let Some(s) = field.get(key).filter(|s| !s.is_null()) {
            question.push_str(&format!(" · {}", plain(s)?));
        }
    }
    let (choices, values, allow_text) = match field["type"].as_str()? {
        "boolean" if field.get("enum").is_none() => (
            vec!["Yes".into(), "No".into()],
            vec![json!(true), json!(false)],
            false,
        ),
        "string" if field.get("enum").is_none() => (vec![], vec![], true),
        "string" => {
            let values = field["enum"].as_array()?;
            let choices = values
                .iter()
                .map(|v| plain(v).map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            (choices, values.clone(), false)
        }
        _ => return None,
    };
    Some(vec![Field {
        id: id.clone(),
        prompt: Prompt::Question {
            question,
            choices,
            allow_text,
        },
        values,
    }])
}

type Inflight = HashMap<(String, String), oneshot::Sender<()>>;

#[derive(Clone)]
pub(super) struct Route {
    pub(super) broker: Interactions,
    sessions: Arc<AsyncMutex<HashMap<String, CodexSessionState>>>,
    replies: mpsc::Sender<String>,
    inflight: Arc<AsyncMutex<Inflight>>,
}

impl Route {
    pub(super) fn new(
        broker: Interactions,
        sessions: Arc<AsyncMutex<HashMap<String, CodexSessionState>>>,
        replies: mpsc::Sender<String>,
    ) -> Self {
        Self {
            broker,
            sessions,
            replies,
            inflight: Default::default(),
        }
    }

    async fn current(&self, session: &str, thread: &str, turn: &str) -> bool {
        self.broker.active(session)
            && self.sessions.lock().await.get(session).is_some_and(|st| {
                st.ready_for_prompts
                    && st.turn_active
                    && !st.cancelled_by_host
                    && st.meta.external_session_id.as_deref() == Some(thread)
                    && st.active_turn_id.as_deref() == Some(turn)
            })
    }

    pub(super) async fn resolved(&self, session: &str, id: &Value) {
        if let Some(tx) = self
            .inflight
            .lock()
            .await
            .remove(&(session.into(), id.to_string()))
        {
            let _ = tx.send(());
        }
    }

    // Do not await human input on the app-server reader.
    pub(super) async fn dispatch(
        &self,
        session: &str,
        id: &Value,
        method: &str,
        p: &Value,
    ) -> Option<()> {
        if !matches!(method, QUESTIONS | ELICIT) || (!id.is_i64() && plain(id).is_none()) {
            return None;
        }
        let thread = plain(&p["threadId"])?;
        let turn = plain(&p["turnId"])?;
        if !self.current(session, thread, turn).await {
            return None;
        }
        // A JSON-RPC error is converted to {"answers":{}} by Codex 0.179.0.
        // Interrupt this turn on cancellation instead of resuming the model.
        let decline = || {
            if method == QUESTIONS {
                self.broker.unanswered(session);
                Some(())
            } else {
                None
            }
        };
        let (call, fields) = if method == QUESTIONS {
            let Some((call, questions)) = plain(&p["itemId"]).zip(fields(p)) else {
                return decline();
            };
            (call.to_owned(), questions)
        } else {
            (format!("agent_channel-{id}"), form(p)?)
        };
        let ttl =
            Duration::from_millis(p["autoResolutionMs"].as_u64().unwrap_or(75_000).min(75_000));
        if ttl.is_zero() {
            return decline();
        }
        let key = (session.to_owned(), id.to_string());
        let (tx, mut cancel) = oneshot::channel();
        let mut opened = self.inflight.lock().await;
        let first = match self.broker.begin(
            session,
            &json!(format!("{id}#0")),
            &call,
            fields[0].prompt.clone(),
        ) {
            Start::Waiting(first) => first,
            Start::Duplicate => return Some(()),
            Start::Refused => return decline(),
        };
        opened.insert(key.clone(), tx);
        drop(opened);
        let route = self.clone();
        let (thread, turn, id, method) = (
            thread.to_owned(),
            turn.to_owned(),
            id.clone(),
            method.to_owned(),
        );
        tokio::spawn(async move {
            let session = &key.0;
            let result = tokio::select! {
                biased;
                _=&mut cancel=>return,
                result=tokio::time::timeout(ttl,route.collect(session,&id,&call,fields,first,method==ELICIT))=>result.ok().flatten(),
            };
            if route.inflight.lock().await.remove(&key).is_none()
                || !route.current(session, &thread, &turn).await
            {
                return;
            }
            let reply = match result {
                Some(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                None if method == ELICIT => {
                    json!({"jsonrpc":"2.0","id":id,"result":{"action":"cancel","content":null,"_meta":null}})
                }
                None => {
                    route.broker.unanswered(session);
                    return;
                }
            };
            let _ = route.replies.send(reply.to_string()).await;
        });
        Some(())
    }

    async fn collect(
        &self,
        session: &str,
        id: &Value,
        call: &str,
        fields: Vec<Field>,
        first: Ticket,
        form: bool,
    ) -> Option<Value> {
        let mut answers = json!({});
        let mut ticket = Some(first);
        for (index, field) in fields.into_iter().enumerate() {
            let next = if let Some(t) = ticket.take() {
                t
            } else {
                let Start::Waiting(t) =
                    self.broker
                        .begin(session, &json!(format!("{id}#{index}")), call, field.prompt)
                else {
                    return None;
                };
                t
            };
            let value = match next.wait().await {
                Answer::Choice(n) => field.values.get(n)?.clone(),
                Answer::Text(text) => json!(text),
                _ => return None,
            };
            answers[field.id] = if form {
                value
            } else {
                json!({"answers":[value]})
            };
        }
        Some(if form {
            json!({"action":"accept","content":answers,"_meta":null})
        } else {
            json!({"answers":answers})
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (
        Route,
        crate::orchestrator::host::native::Binding,
        broadcast::Receiver<HostEvent>,
        mpsc::Receiver<String>,
    ) {
        let broker = Interactions::default();
        let (tx, events) = broadcast::channel(8);
        let binding = broker.bind("private", tx).unwrap();
        let session = CodexSessionState {
            ready_for_prompts: true,
            turn_buffer: Default::default(),
            turn_active: true,
            cancelled_by_host: false,
            active_turn_id: Some("live".into()),
            cancelled_turn_ids: Default::default(),
            completed_turn_ids: Default::default(),
            headless_capture_done: None,
            headless_capture_task: None,
            meta: CodexSessionMeta {
                session_id: "private".into(),
                role: HostRole::Captain,
                subagent_role: None,
                model: None,
                effort: None,
                system_prompt: String::new(),
                working_dir: PathBuf::new(),
                external_session_id: Some("t".into()),
            },
        };
        let (tx, replies) = mpsc::channel(8);
        let route = Route::new(
            broker,
            Arc::new(AsyncMutex::new(HashMap::from([(
                "private".into(),
                session,
            )]))),
            tx,
        );
        (route, binding, events, replies)
    }

    async fn event(rx: &mut broadcast::Receiver<HostEvent>, open: bool) -> String {
        let HostEvent::Interaction {
            pending,
            request_id,
            ..
        } = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(pending, open);
        request_id
    }

    async fn reply(rx: &mut mpsc::Receiver<String>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn native_codex_mcp_form_only_accepts_a_bound_local_field() {
        let (route, _owner, mut events, mut replies) = fixture();
        let mut p = json!({"threadId":"t","turnId":"live","mode":"form","serverName":"agent_channel","message":"Show appendix?",
            "requestedSchema":{"type":"object","required":["answer"],"properties":{"answer":{"type":"boolean"}}}});
        for (key, bad) in [
            ("serverName", "other"),
            ("turnId", "old"),
            ("threadId", "elsewhere"),
            ("mode", "url"),
        ] {
            let mut copy = p.clone();
            copy[key] = json!(bad);
            assert!(route
                .dispatch("private", &json!(1), ELICIT, &copy)
                .await
                .is_none());
        }
        route
            .dispatch("private", &json!(1), ELICIT, &p)
            .await
            .unwrap();
        let id = event(&mut events, true).await;
        assert!(route
            .broker
            .respond("private", &id, &json!({"decision":"answer","choices":[2]})));
        let r = reply(&mut replies).await;
        assert_eq!(
            r["result"],
            json!({"action":"accept","content":{"answer":false},"_meta":null})
        );
        p["requestedSchema"]["properties"]["answer"] = json!({"type":"string","enum":["x","y"]});
        route
            .dispatch("private", &json!("two"), ELICIT, &p)
            .await
            .unwrap();
        let id = event(&mut events, true).await;
        assert!(route
            .broker
            .respond("private", &id, &json!({"decision":"cancel"})));
        assert_eq!(reply(&mut replies).await["result"]["action"], "cancel");
        p["requestedSchema"]["properties"]["answer"] = json!({"type":"string","format":"uri"});
        assert!(form(&p).is_none());
    }

    #[tokio::test]
    async fn native_codex_correlates_real_options_and_rejects_duplicate_stale_and_withdrawn_replies(
    ) {
        let (route, _owner, mut events, mut replies) = fixture();
        let mut p = json!({"threadId":"t","turnId":"live","itemId":"call-1","isBlocking":true,"questions":[
            {"id":"a","header":"Part 1","question":"Which?","options":[{"label":"One","description":"brief"},{"label":"Two","description":"long"}]},
            {"id":"b","header":"Part 2","question":"Title?"}]});
        route
            .dispatch("private", &json!(4), QUESTIONS, &p)
            .await
            .unwrap();
        route
            .dispatch("private", &json!(4), QUESTIONS, &p)
            .await
            .unwrap();
        let id = event(&mut events, true).await;
        assert!(events.try_recv().is_err());
        assert!(route
            .broker
            .respond("private", &id, &json!({"decision":"answer","choices":[2]})));
        let id = event(&mut events, true).await;
        assert!(route.broker.respond(
            "private",
            &id,
            &json!({"decision":"answer","text":"Report"})
        ));
        let r = reply(&mut replies).await;
        assert_eq!(
            r["result"]["answers"],
            json!({"a":{"answers":["Two"]},"b":{"answers":["Report"]}})
        );
        route
            .dispatch("private", &json!(5), QUESTIONS, &p)
            .await
            .unwrap();
        let gone = event(&mut events, true).await;
        route.resolved("private", &json!(5)).await;
        assert_eq!(gone, event(&mut events, false).await);
        assert!(!route.broker.respond(
            "private",
            &gone,
            &json!({"decision":"answer","choices":[1]})
        ));
        assert!(replies.try_recv().is_err());
        p["autoResolutionMs"] = json!(30);
        route
            .dispatch("private", &json!(6), QUESTIONS, &p)
            .await
            .unwrap();
        let expired = event(&mut events, true).await;
        assert_eq!(expired, event(&mut events, false).await);
        assert!(
            matches!(events.recv().await.unwrap(),HostEvent::Failed{error,..} if error=="native_input_cancelled")
        );
        assert!(replies.try_recv().is_err() && !route.broker.active("private"));
        p["questions"][0]["isSecret"] = json!(true);
        assert!(fields(&p).is_none());
        p["questions"][0]["isSecret"] = json!(false);
        p["questions"][1]["id"] = json!("a");
        assert!(fields(&p).is_none());
    }

    #[test]
    fn native_codex_private_questions_never_authorize_operations() {
        for method in [
            "item/commandExecution/requestApproval",
            "item/fileChange/requestApproval",
            "item/permissions/requestApproval",
            "item/tool/requestUserInput",
            "mcpServer/elicitation/request",
        ] {
            let msg =
                CodexHost::build_server_request_reply(HostRole::Captain, None, &json!(42), method);
            let r = &msg["result"];
            match method {
                "item/permissions/requestApproval" => {
                    assert_eq!(r, &json!({"permissions":{},"scope":"turn"}))
                }
                QUESTIONS => assert!(r.is_null() && msg["error"]["message"].is_string()),
                ELICIT => assert_eq!(r["action"], "decline"),
                _ => assert_eq!(r["decision"], "decline"),
            }
        }
    }
}
