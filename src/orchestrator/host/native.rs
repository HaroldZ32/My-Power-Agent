//! A live, one-use reply channel for native host requests. Broadcast only
//! opaque routing keys. Prompt text and user answers stay with the owner.
use super::HostEvent;
use crate::store::{mint_random_hex, sha256_hex};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{broadcast, oneshot},
    time::Instant,
};

const LIMIT: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Choice(usize),
    Text(String),
    AllowOnce,
    Deny,
    Cancel,
}

#[derive(Debug, Clone)]
pub enum Prompt {
    Question {
        question: String,
        choices: Vec<String>,
        allow_text: bool,
    },
    Directory {
        view: String,
    },
    Permission {
        description: String,
    },
}

fn safe(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= limit
        && !value.chars().any(|c| c.is_control() && c != '\n')
}

impl Prompt {
    fn body(&self) -> Option<Value> {
        match self {
            Self::Question {
                question,
                choices,
                allow_text,
            } if safe(question, 1024)
                && choices.len() <= 8
                && (!choices.is_empty() || *allow_text)
                && choices.iter().all(|s| safe(s, 240) && !s.contains('\n'))
                && choices.iter().collect::<HashSet<_>>().len() == choices.len() =>
            {
                Some(
                    json!({"kind":"question","question":question,"choices":choices,"allow_text":allow_text}),
                )
            }
            Self::Directory { view } => {
                let what = match view.as_str() {
                    "people" => "人员与空闲情况 · people and workload",
                    "models" => "可用模型配置 · model profiles",
                    "projects" => "项目列表 · project directory",
                    "coordination" => "资源冲突 · resource conflicts",
                    "staff_config" => "任职与个人配置 · staff runtime config",
                    _ => return None,
                };
                let question=format!("chat_lookup · {what}\n为回答当前问题，只读本页，最多 24 项，不启动工单。继续对话可能计费。\nRead this page for the current answer (up to 24 entries). No work runs. Model fees may apply.");
                Some(
                    json!({"kind":"permission","question":question,"directory":view,"session_allowed":false}),
                )
            }
            Self::Permission { description } if safe(description, 512) => {
                Some(json!({"kind":"permission","question":description,"session_allowed":false}))
            }
            _ => None,
        }
    }
    fn answer(&self, reply: &Value) -> Option<Answer> {
        match (self, reply["decision"].as_str()?) {
            (_, "cancel") => Some(Answer::Cancel),
            (Self::Directory { .. } | Self::Permission { .. }, "once") => Some(Answer::AllowOnce),
            (Self::Directory { .. } | Self::Permission { .. }, "deny") => Some(Answer::Deny),
            (
                Self::Question {
                    choices,
                    allow_text,
                    ..
                },
                "answer",
            ) => {
                if *allow_text && reply["choices"].as_array().is_none_or(|v| v.is_empty()) {
                    let text = reply["text"].as_str()?;
                    return safe(text, 2048).then(|| Answer::Text(text.into()));
                }
                let [i] = reply["choices"].as_array()?.as_slice() else {
                    return None;
                };
                let n = usize::try_from(i.as_u64()?).ok()?.checked_sub(1)?;
                (n < choices.len() && reply["text"].is_null()).then_some(Answer::Choice(n))
            }
            _ => None,
        }
    }
}

#[derive(Default, Clone)]
pub struct Interactions(Arc<Mutex<HashMap<String, Live>>>);

struct Live {
    events: broadcast::Sender<HostEvent>,
    seen: HashSet<String>,
    requests: HashMap<String, Pending>,
    permits: HashMap<String, Permit>,
}

struct Permit {
    request: String,
    call: String,
    due: Instant,
}

struct Pending {
    prompt: Prompt,
    origin: String,
    call: String,
    due: Instant,
    send: oneshot::Sender<Answer>,
}

pub struct Binding {
    pub(crate) owner: Interactions,
    pub(crate) session: String,
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.owner.close(&self.session);
    }
}

pub enum Start {
    Waiting(Ticket),
    Duplicate,
    Refused,
}

pub struct Ticket {
    owner: Interactions,
    session: String,
    id: String,
    due: Instant,
    receiver: oneshot::Receiver<Answer>,
}

impl Ticket {
    pub async fn wait(mut self) -> Answer {
        tokio::time::timeout_at(self.due, &mut self.receiver)
            .await
            .ok()
            .and_then(|v| v.ok())
            .unwrap_or(Answer::Cancel)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Ok(mut map) = self.owner.0.lock() {
            if let Some(live) = map.get_mut(&self.session) {
                if live.requests.remove(&self.id).is_some() {
                    let _ = live.events.send(HostEvent::Interaction {
                        session_id: self.session.clone(),
                        request_id: self.id.clone(),
                        pending: false,
                    });
                }
            }
        }
    }
}

impl Interactions {
    pub(crate) fn bind(
        &self,
        session: &str,
        events: broadcast::Sender<HostEvent>,
    ) -> Option<Binding> {
        let mut map = self.0.lock().ok()?;
        if map.contains_key(session) {
            return None;
        }
        map.insert(
            session.into(),
            Live {
                events,
                seen: HashSet::new(),
                requests: HashMap::new(),
                permits: HashMap::new(),
            },
        );
        Some(Binding {
            owner: self.clone(),
            session: session.into(),
        })
    }

    /// End this live turn without sending a synthetic answer. The owner
    /// interrupts the waiting host before it tears the session down.
    pub(crate) fn unanswered(&self, session: &str) {
        if let Ok(mut map) = self.0.lock() {
            if let Some(live) = map.remove(session) {
                let _ = live.events.send(HostEvent::Failed {
                    session_id: session.into(),
                    error: "native_input_cancelled".into(),
                    recoverable: true,
                });
            }
        }
    }

    pub fn close(&self, session: &str) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(session);
        }
    }

    pub fn withdraw(&self, session: &str, wire: &Value) {
        let origin = sha256_hex(&json!([session, wire]).to_string());
        if let Ok(mut map) = self.0.lock() {
            if let Some(live) = map.get_mut(session) {
                if let Some(id) = live
                    .requests
                    .iter()
                    .find_map(|(id, item)| (item.origin == origin).then(|| id.clone()))
                {
                    live.requests.remove(&id);
                    let _ = live.events.send(HostEvent::Interaction {
                        session_id: session.into(),
                        request_id: id,
                        pending: false,
                    });
                }
            }
        }
    }

    pub(crate) fn bound(&self) -> bool {
        self.0.lock().is_ok_and(|map| !map.is_empty())
    }

    pub(crate) fn finish_call(&self, session: &str, call: &str) {
        let digest = sha256_hex(&json!([session, call]).to_string());
        if let Ok(mut map) = self.0.lock() {
            if let Some(live) = map.get_mut(session) {
                live.permits.retain(|_, permit| permit.call != digest);
                live.requests.retain(|id, request| {
                    if request.call == digest {
                        let _ = live.events.send(HostEvent::Interaction {
                            session_id: session.into(),
                            request_id: id.clone(),
                            pending: false,
                        });
                        false
                    } else {
                        true
                    }
                })
            }
        }
    }

    // The MCP request arrives on the authenticated service connection.
    // Consume only the one-shot decision for that host and exact arguments.
    pub(crate) fn take_lookup(&self, session: &str, args: &Value) -> Option<String> {
        let view = super::acp::directory(args)?;
        let mut map = self.0.lock().ok()?;
        let permit = map.get_mut(session)?.permits.remove(view)?;
        (permit.due > Instant::now()).then_some(permit.request)
    }

    pub fn active(&self, session: &str) -> bool {
        self.0.lock().is_ok_and(|map| map.contains_key(session))
    }

    pub fn begin(&self, session: &str, wire: &Value, call: &str, prompt: Prompt) -> Start {
        self.start(session, wire, call, prompt, TIMEOUT)
    }

    fn start(
        &self,
        session: &str,
        wire: &Value,
        call: &str,
        prompt: Prompt,
        timeout: Duration,
    ) -> Start {
        let Ok(mut map) = self.0.lock() else {
            return Start::Refused;
        };
        let Some(live) = map.get_mut(session) else {
            return Start::Refused;
        };
        if !(wire.is_i64() || wire.as_str().is_some_and(|s| safe(s, 512)))
            || !safe(call, 512)
            || prompt.body().is_none()
        {
            return Start::Refused;
        }
        let origin = sha256_hex(&json!([session, wire]).to_string());
        if live.seen.contains(&origin) {
            return Start::Duplicate;
        }
        if let Prompt::Directory { view } = &prompt {
            if live.permits.contains_key(view)
                || live
                    .requests
                    .values()
                    .any(|r| matches!(&r.prompt,Prompt::Directory{view:v} if v==view))
            {
                return Start::Refused;
            }
        }
        if live.seen.len() >= LIMIT {
            return Start::Refused;
        }
        let Ok(id) = mint_random_hex(16) else {
            return Start::Refused;
        };
        let due = Instant::now() + timeout;
        let (send, receiver) = oneshot::channel();
        live.seen.insert(origin.clone());
        live.requests.insert(
            id.clone(),
            Pending {
                prompt,
                origin,
                call: sha256_hex(&json!([session, call]).to_string()),
                due,
                send,
            },
        );
        if live
            .events
            .send(HostEvent::Interaction {
                session_id: session.into(),
                request_id: id.clone(),
                pending: true,
            })
            .is_err()
        {
            live.requests.remove(&id);
            return Start::Refused;
        }
        Start::Waiting(Ticket {
            owner: self.clone(),
            session: session.into(),
            id,
            due,
            receiver,
        })
    }

    pub(crate) fn details(&self, session: &str, id: &str) -> Option<Value> {
        let map = self.0.lock().ok()?;
        let item = map.get(session)?.requests.get(id)?;
        let left = item.due.checked_duration_since(Instant::now())?.as_millis() as u64;
        if left == 0 || item.send.is_closed() {
            return None;
        }
        Some(
            json!({"prompt":item.prompt.body()?,"origin":item.origin,"call":item.call,"ttl_ms":left}),
        )
    }

    pub(crate) fn respond(&self, session: &str, id: &str, reply: &Value) -> bool {
        let Ok(mut map) = self.0.lock() else {
            return false;
        };
        let Some(live) = map.get_mut(session) else {
            return false;
        };
        let Some(item) = live.requests.get(id) else {
            return false;
        };
        if item.due <= Instant::now() {
            return false;
        }
        let Some(answer) = item.prompt.answer(reply) else {
            return false;
        };
        let Some(request) = live.requests.remove(id) else {
            return false;
        };
        let allow = answer == Answer::AllowOnce && reply["reuse"] != true;
        if request.send.send(answer).is_err() {
            return false;
        }
        if let Prompt::Directory { view } = request.prompt {
            if allow {
                live.permits.insert(
                    view,
                    Permit {
                        request: id.into(),
                        call: request.call,
                        due: request.due,
                    },
                );
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prompt() -> Prompt {
        Prompt::Question {
            question: "Delivery channel?".into(),
            choices: vec!["Archive".into(), "Review".into()],
            allow_text: false,
        }
    }
    fn event(rx: &mut broadcast::Receiver<HostEvent>) -> String {
        let evt = rx.try_recv().unwrap();
        let serialized = serde_json::to_string(&evt).unwrap();
        assert!(!serialized.contains("Archive") && !serialized.contains("sensitive"));
        let HostEvent::Interaction { request_id, .. } = evt else {
            panic!()
        };
        request_id
    }
    #[tokio::test]
    async fn native_answers_are_bound_once_out_of_order_and_never_broadcast() {
        let broker = Interactions::default();
        let (tx, mut rx) = broadcast::channel(8);
        assert!(matches!(
            broker.begin("left", &json!(1), "tool", prompt()),
            Start::Refused
        ));
        let _left = broker.bind("left", tx.clone()).unwrap();
        let right = broker.bind("right", tx).unwrap();
        let Start::Waiting(first) = broker.begin("left", &json!(1), "sensitive", prompt()) else {
            panic!()
        };
        let a = event(&mut rx);
        assert!(matches!(
            broker.begin("left", &json!(1), "sensitive", prompt()),
            Start::Duplicate
        ));
        let Start::Waiting(second) = broker.begin("right", &json!(1), "sensitive", prompt()) else {
            panic!()
        };
        let b = event(&mut rx);
        assert!(broker.details("right", &a).is_none());
        let reply = json!({"decision":"answer","choices":[2]});
        assert!(!broker.respond("right", &a, &reply));
        assert!(!broker.respond("left", &a, &json!({"decision":"once"})));
        assert!(broker.respond("right", &b, &reply));
        assert_eq!(second.wait().await, Answer::Choice(1));
        assert!(!broker.respond("right", &b, &reply));
        assert!(broker.respond("left", &a, &json!({"decision":"cancel"})));
        assert_eq!(first.wait().await, Answer::Cancel);
        let Start::Waiting(lost) = broker.begin("right", &json!(2), "read", prompt()) else {
            panic!()
        };
        let id = event(&mut rx);
        drop(right);
        assert_eq!(lost.wait().await, Answer::Cancel);
        assert!(!broker.respond("right", &id, &reply));
    }

    #[tokio::test]
    async fn native_expiry_cannot_be_revived_or_broadened() {
        let broker = Interactions::default();
        let (tx, mut rx) = broadcast::channel(8);
        let _owner = broker.bind("s", tx).unwrap();
        let permission = Prompt::Permission {
            description: "Read public summary".into(),
        };
        let Start::Waiting(ticket) = broker.start(
            "s",
            &json!(1),
            "read",
            permission.clone(),
            Duration::from_millis(10),
        ) else {
            panic!()
        };
        let id = event(&mut rx);
        assert!(!broker.respond("s", &id, &json!({"decision":"session"})));
        assert_eq!(ticket.wait().await, Answer::Cancel);
        assert_eq!(event(&mut rx), id);
        assert!(!broker.respond("s", &id, &json!({"decision":"once"})));
        assert!(matches!(
            broker.begin("s", &json!(1), "read", permission),
            Start::Duplicate
        ));
    }
}
