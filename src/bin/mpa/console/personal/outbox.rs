//! One immutable FIFO per authenticated local socket and recipient. Only
//! the head can be on the wire. A crash during a write leaves it Unknown.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use tokio::task::JoinSet;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Debug)]
enum State {
    #[default]
    Ready,
    Unknown,
    Rejected,
    Paused,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct Saved {
    state: State,
    messages: VecDeque<Value>,
}

struct Queue {
    _lock: fs::File,
    path: PathBuf,
    saved: Saved,
    busy: bool,
}

fn socket() -> Result<PathBuf> {
    let opts = options()?;
    std::path::absolute(
        opts.admin_socket
            .unwrap_or_else(|| opts.state_dir.join(agent_channel::admin::ADMIN_SOCK_FILE)),
    )
    .map_err(|e| e.to_string())
}

fn location(id: &str) -> Result<PathBuf> {
    let endpoint = socket()?;
    let key = sha256_hex(
        &json!([
            rustix::process::geteuid().as_raw(),
            hex::encode(endpoint.as_os_str().as_encoded_bytes()),
            id
        ])
        .to_string(),
    );
    Ok(home()?.join(".local/state/my-power-agent/outbox").join(key))
}

impl Queue {
    fn open(path: PathBuf, id: &str) -> io::Result<Self> {
        let dir = path.parent().unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
        {
            return Err(io::Error::other("unsafe outbox directory"));
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.with_extension("lock"))?;
        lock.try_lock().map_err(|_| {
            io::Error::other(tr(
                "Outbox in use by another terminal",
                "另一终端正在使用发件箱",
            ))
        })?;
        let mut saved: Saved = match fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => {
                let meta = file.metadata()?;
                if !meta.is_file()
                    || meta.uid() != rustix::process::geteuid().as_raw()
                    || meta.mode() & 0o077 != 0
                {
                    return Err(io::Error::other("unsafe outbox file"));
                }
                serde_json::from_reader(file)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e),
        };
        for m in &saved.messages {
            if id.is_empty()
                || m["to"]["identity"] != id
                || m["action"] != "personal.send"
                || m["dispatch_protocol"] != 2
                || !m["text"].is_string()
                || !m["fingerprint"].is_string()
                || !m["request_id"].is_string()
            {
                return Err(io::Error::other("invalid outbox"));
            }
        }
        // Never initiate a new transmission on restart.
        if !saved.messages.is_empty() && saved.state == State::Ready {
            saved.state = State::Paused
        }
        Ok(Self {
            path,
            _lock: lock,
            saved,
            busy: false,
        })
    }

    fn commit(&mut self, change: impl FnOnce(&mut Saved)) -> Result<()> {
        let mut next = self.saved.clone();
        change(&mut next);
        let dir = self.path.parent().unwrap();
        let save = || -> io::Result<()> {
            if next.messages.is_empty() {
                fs::remove_file(&self.path)?;
            } else {
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                serde_json::to_writer(&mut temp, &next)?;
                temp.as_file().sync_all()?;
                temp.persist(&self.path)?;
            }
            fs::File::open(dir)?.sync_all()
        };
        save().map_err(|e| format!("{} · {e}", tr("Cannot save outbox", "无法保存发件箱")))?;
        self.saved = next;
        Ok(())
    }
}

pub(in crate::console) fn verified(req: &Value, item: &Value) -> bool {
    item["ok"] != false
        && item["source"] == "local_human_composer"
        && item["seq"].as_i64().is_some_and(|v| v > 0)
        && matches!(
            item["status"].as_str(),
            Some("queued" | "generating" | "waiting" | "done" | "interrupted")
        )
        && item["resume_id"].is_null()
        && item["result_event"].is_null()
        && req["request_id"].is_string()
        && item["request_id"] == req["request_id"]
        && req["to"]["identity"].is_string()
        && req["to"] == item["to"]
        && req["dispatch_protocol"] == 2
        && item["dispatch_protocol"] == 2
        && req["text"].is_string()
        && req["text"] == item["text"]
        && req.get("local_sources") == item.get("local_sources")
}

pub(in crate::console) enum Outcome {
    Received(Value),
    Rejected,
    Unknown,
}

async fn transfer(client: AdminClient, req: &Value, probe: bool, was_unknown: bool) -> Outcome {
    let call = async |body: Value| {
        tokio::time::timeout(Duration::from_secs(15), client.personal_response(&body))
            .await
            .ok()?
            .ok()
    };
    if !probe {
        match call(req.clone()).await {
            Some((200, item)) if item["ok"] == true && verified(req, &item) => {
                return Outcome::Received(item)
            }
            Some((status, item))
                if !was_unknown
                    && item["ok"] == false
                    && item["error"].as_str().is_some_and(|code| {
                        matches!(status, 400 | 403 | 404) && code != "invalid_json"
                            || status == 409 && code == "personal_model_changed"
                    }) =>
            {
                return Outcome::Rejected
            }
            _ => {}
        }
    }
    let query = json!({"action":"personal.receipt","request_id":req["request_id"]});
    match call(query).await {
        Some((200, item)) if item["ok"] == true && verified(req, &item) => Outcome::Received(item),
        _ => Outcome::Unknown,
    }
}

pub(in crate::console) enum Event {
    Sent(String, String, Outcome),
    Page(u64, Value, Result<Value>),
    Seen,
}

#[derive(Default)]
pub(in crate::console) struct Outbox {
    queues: BTreeMap<String, Queue>,
    opened: Option<String>,
    loading: bool,
    dirty: bool,
}

impl Outbox {
    pub(in crate::console) fn invalidate(&mut self) {
        self.dirty = true;
    }
    fn get(&mut self, id: &str) -> Result<&mut Queue> {
        if !self.queues.contains_key(id) {
            let queue = Queue::open(location(id)?, id).map_err(|e| e.to_string())?;
            self.queues.insert(id.to_owned(), queue);
        }
        Ok(self.queues.get_mut(id).unwrap())
    }

    fn start(&mut self, jobs: &mut JoinSet<Event>, id: &str, probe: bool) -> Result<()> {
        let q = self.queues.get_mut(id).unwrap();
        if q.busy {
            return Ok(());
        }
        let Some(req) = q.saved.messages.front().cloned() else {
            return Ok(());
        };
        let was_unknown = q.saved.state == State::Unknown;
        let client = AdminClient::connect_unix(socket()?);
        if !was_unknown {
            q.commit(|s| s.state = State::Unknown)?
        }
        q.busy = true;
        let id = id.to_owned();
        jobs.spawn(async move {
            let result = transfer(client, &req, probe, was_unknown).await;
            Event::Sent(id, text(&req["request_id"]).into(), result)
        });
        Ok(())
    }

    pub(in crate::console) fn rows(&self, peer: &Value) -> Vec<(&Value, String)> {
        let Some(q) = self.queues.get(text(&peer["identity"])) else {
            return vec![];
        };
        let Some(first) = q.saved.messages.front() else {
            return vec![];
        };
        let head = text(&first["request_id"])
            .chars()
            .take(8)
            .collect::<String>();
        q.saved
            .messages
            .iter()
            .enumerate()
            .filter(|(_, req)| req["to"] == *peer)
            .map(|(index, req)| {
                let status = if index > 0 {
                    format!("{} #{head}", tr("Local · waiting for", "本机排队 · 等待"))
                } else {
                    let state = if q.busy {
                        tr("Checking receipt", "正在核实收件")
                    } else {
                        match q.saved.state {
                            State::Unknown => tr(
                                "Unconfirmed · F4 retry same request",
                                "结果待核实 · F4 原号重试",
                            ),
                            State::Rejected => tr(
                                "Rejected · F4 retry · F5 discard",
                                "拒收 · F4 重试 · F5 丢弃",
                            ),
                            _ => tr(
                                "Paused locally · F4 continue · F5 discard",
                                "本机暂停 · F4 继续 · F5 丢弃",
                            ),
                        }
                    };
                    format!("#{head} · {state}")
                };
                (req, status)
            })
            .collect()
    }
}

impl App {
    pub(in crate::console) fn outbox_control(&mut self, discard: bool) {
        let Some(q) = self.personal.outbox.queues.get(self.personal.identity()) else {
            return;
        };
        let Some(first) = q.saved.messages.front() else {
            return;
        };
        if q.busy
            || first["to"] != self.personal.peer["address"]
            || (discard && q.saved.state == State::Unknown)
        {
            return;
        }
        let op = if discard {
            Operation::Discard
        } else {
            Operation::RetrySend
        };
        let question = if discard {
            tr(
                "Discard this message? Later messages will remain paused.",
                "丢弃这条消息？后续消息仍将暂停。",
            )
        } else {
            tr(
                "Send this unchanged request and resume its queue?",
                "原样发送这条消息并继续队列？",
            )
        };
        let mut preview = format!(
            "{}\n{} · #{}\n{}",
            question,
            self.personal.caption(),
            text(&first["request_id"]),
            view::visible(text(&first["text"]))
        );
        for path in items(&first["local_sources"]) {
            preview.push_str(&format!("\n{}", view::visible(text(path))));
        }
        self.personal.control_id = Some(first["request_id"].clone());
        self.dialog = Some(Dialog::Confirm(Op::Personal(op), preview));
    }

    pub(in crate::console) fn outbox_action(
        &mut self,
        op: Operation,
        value: &str,
        jobs: &mut JoinSet<Event>,
    ) -> Result<()> {
        let id = self.personal.identity().to_owned();
        if !self.personal_home() || id.is_empty() {
            return Err("personal_recipient_changed".into());
        }
        if op != Operation::Discard {
            if let Some(reason) = self.send_block() {
                return Err(reason);
            }
        }
        if op == Operation::Send {
            let req = self
                .personal
                .outgoing(value, &self.composer.draft.local_sources)?;
            let q = self.personal.outbox.get(&id)?;
            if q.saved
                .messages
                .front()
                .is_some_and(|first| first["to"] != req["to"])
            {
                return Err("personal_recipient_changed".into());
            }
            q.commit(|s| s.messages.push_back(req))?;
            self.composer.draft.sent(Action::Write, value);
            self.personal.reading.follow();
            if q.saved.state != State::Ready {
                return Ok(());
            }
        } else {
            let q = self
                .personal
                .outbox
                .queues
                .get_mut(&id)
                .ok_or("outbox_changed")?;
            let req = q.saved.messages.front().ok_or("outbox_changed")?;
            if q.busy
                || req["to"] != self.personal.peer["address"]
                || Some(&req["request_id"]) != self.personal.control_id.take().as_ref()
            {
                return Err("outbox_changed".into());
            }
            if op == Operation::Discard {
                if q.saved.state == State::Unknown {
                    return Err("receipt_unconfirmed".into());
                }
                q.commit(|s| {
                    s.messages.pop_front();
                    s.state = State::Paused;
                })?;
                if q.saved.messages.is_empty() {
                    self.personal.outbox.queues.remove(&id);
                }
                return Ok(());
            }
        }
        self.personal.outbox.start(jobs, &id, false)
    }

    pub(in crate::console) fn pump_outbox(&mut self, jobs: &mut JoinSet<Event>) -> Result<()> {
        if !self.personal_home() || self.composer.disconnected {
            return Ok(());
        }
        let id = self.personal.identity().to_owned();
        if id.is_empty() {
            return Ok(());
        }
        let out = &mut self.personal.outbox;
        if out.opened.as_ref() != Some(&id) {
            out.opened = Some(id.clone());
            if !out.queues.contains_key(&id)
                && location(&id)?.try_exists().map_err(|e| e.to_string())?
            {
                let q = out.get(&id)?;
                if q.saved.state == State::Unknown
                    && q.saved
                        .messages
                        .front()
                        .is_some_and(|v| v["to"] == self.personal.peer["address"])
                {
                    out.start(jobs, &id, true)?;
                }
            }
        }
        // A list or explicit refresh can prove delivery even when the
        // original socket is still waiting for the write response.
        if let Some(q) = out.queues.get(&id) {
            if let Some(req) = q
                .saved
                .messages
                .front()
                .filter(|_| q.saved.state == State::Unknown)
            {
                if let Some(item) = self.personal.turns.iter().find(|t| verified(req, t)) {
                    let event = Event::Sent(
                        id,
                        text(&req["request_id"]).into(),
                        Outcome::Received(item.clone()),
                    );
                    return self.outbox_event(event, jobs);
                }
            }
        }
        if out.dirty && !out.loading && self.dialog.is_none() && self.composer.menu.is_none() {
            let client = AdminClient::connect_unix(socket()?);
            let peer = self.personal.peer["address"].clone();
            let revision = self.personal.revision;
            let last = (!self.personal.reading.following())
                .then(|| self.personal.turns.last()?.get("seq")?.as_i64())
                .flatten();
            out.loading = true;
            out.dirty = false;
            jobs.spawn(async move {
                let fetch = async {
                    let mut page = client
                        .secretary(json!({"action":"personal.list","to":peer}))
                        .await?;
                    if page["ok"] != true || page["peer"]["address"] != peer {
                        return Err("personal_recipient_changed".into());
                    }
                    if let Some(last) = last {
                        reading::fill_interval(last, &mut page, |before| {
                            client.secretary(
                                json!({"action":"personal.list","to":peer,"before":before}),
                            )
                        })
                        .await?;
                    }
                    Ok(page)
                };
                let page = tokio::time::timeout(Duration::from_secs(30), fetch)
                    .await
                    .unwrap_or_else(|_| Err("personal_list_timeout".into()));
                Event::Page(revision, peer, page)
            });
        }
        Ok(())
    }

    pub(in crate::console) fn outbox_event(
        &mut self,
        event: Event,
        jobs: &mut JoinSet<Event>,
    ) -> Result<()> {
        match event {
            Event::Seen => {}
            Event::Page(revision, peer, result) => {
                self.personal.outbox.loading = false;
                if self.personal.revision != revision
                    || self.personal.peer["address"] != peer
                    || !self.personal_home()
                    || self.composer.disconnected
                {
                    return Ok(());
                }
                if self.dialog.is_some()
                    || self.composer.menu.is_some()
                    || self.personal.outbox.dirty
                {
                    self.personal.outbox.dirty = true;
                    return Ok(());
                }
                let page = result?;
                self.personal.set_page(&page, false);
                // Buffered keys and paste still belong to the composer.
                self.sync_personal_panel(event::poll(Duration::ZERO).unwrap_or(true));
                if self.editing() {
                    if let Some(req) = self.personal_seen() {
                        let client = AdminClient::connect_unix(socket()?);
                        jobs.spawn(async move {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(10),
                                client.secretary(req),
                            )
                            .await;
                            Event::Seen
                        });
                    }
                }
            }
            Event::Sent(id, key, outcome) => {
                let current = self.personal.identity() == id;
                let Some(q) = self.personal.outbox.queues.get_mut(&id) else {
                    return Ok(());
                };
                let Some(head) = q.saved.messages.front() else {
                    return Ok(());
                };
                if head["request_id"] != key {
                    return Ok(());
                }
                q.busy = false;
                let recipient = head["to"].clone();
                let same = current && self.personal.peer["address"] == head["to"];
                let item = match outcome {
                    Outcome::Received(item) if verified(head, &item) => item,
                    Outcome::Received(_) => return Err("receipt_mismatch".into()),
                    Outcome::Rejected => return q.commit(|s| s.state = State::Rejected),
                    Outcome::Unknown => {
                        if !same {
                            return Ok(());
                        }
                        let Some(item) = self.personal.turns.iter().find(|v| verified(head, v))
                        else {
                            return Ok(());
                        };
                        item.clone()
                    }
                };
                q.commit(|s| {
                    s.messages.pop_front();
                    s.state = if self.composer.disconnected {
                        State::Paused
                    } else {
                        State::Ready
                    };
                })?;
                let next = q.saved.messages.front().map(|v| v["to"].clone());
                if next.is_none() {
                    self.personal.outbox.queues.remove(&id);
                }
                if same && self.personal_home() && !self.composer.disconnected {
                    self.personal.revision += 1;
                    self.personal.outbox.dirty = true;
                    if !self.personal.turns.iter().any(|v| v["request_id"] == key) {
                        let seq = item["seq"].as_i64();
                        let at = self
                            .personal
                            .turns
                            .partition_point(|t| t["seq"].as_i64() < seq);
                        self.personal.turns.insert(at, item);
                    }
                }
                if next.is_some_and(|to| to == recipient) && !self.composer.disconnected {
                    self.personal.outbox.start(jobs, &id, false)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_at(dir: &Path) -> App {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.personal.peer = json!({"address":{"identity":"p","role":"secretary","id":"7"}});
        app.personal.model = json!({"fingerprint":"f"});
        app.room.status = json!({"capabilities":["personal.dispatch.v2"]});
        let q = Queue::open(dir.join("outbox/queue"), "p").unwrap();
        app.personal.outbox.queues.insert("p".into(), q);
        app
    }

    fn received(req: &Value) -> Value {
        let mut t = req.clone();
        t["ok"] = json!(true);
        t["seq"] = json!(1);
        t["status"] = json!("queued");
        t["source"] = json!("local_human_composer");
        t
    }

    #[test]
    fn receipt_requires_exact_human_envelope_and_real_sequence() {
        let root = tempfile::tempdir().unwrap();
        let app = app_at(root.path());
        let r = app
            .personal
            .outgoing(&mint_random_hex(8).unwrap(), &["/a".into(), "/b".into()])
            .unwrap();
        let good = received(&r);
        assert!(verified(&r, &good));
        for (field, bad) in [
            ("seq", json!(0)),
            ("seq", json!(-1)),
            ("request_id", json!("other")),
            ("text", json!("other")),
            ("local_sources", json!(["/b", "/a"])),
            ("dispatch_protocol", Value::Null),
            ("resume_id", json!("resume")),
            ("result_event", json!(1)),
            ("source", json!("order_result")),
            ("to", json!({"identity":"p","role":"leader","id":"7"})),
            ("ok", json!(false)),
            ("status", json!("unknown")),
        ] {
            let mut wrong = good.clone();
            wrong[field] = bad;
            assert!(!verified(&r, &wrong), "{field}");
        }
    }

    fn enqueue(app: &mut App, jobs: &mut JoinSet<Event>, raw: &str) {
        app.composer.draft.editor.multiline(raw);
        app.outbox_action(Operation::Send, raw, jobs).unwrap();
        assert!(app.composer.draft.editor.text.is_empty());
    }

    #[tokio::test]
    async fn one_in_flight_and_unknown_head_survives_restart() {
        let root = tempfile::tempdir().unwrap();
        let mut app = app_at(root.path());
        let mut jobs = JoinSet::new();
        let raw = mint_random_hex(12).unwrap();
        // Do not yield the current-thread executor. No request can leave
        // this test, and no response can possibly enable the second item.
        for _ in 0..3 {
            enqueue(&mut app, &mut jobs, &raw);
        }
        let queue = &app.personal.outbox.queues["p"];
        assert_eq!(jobs.len(), 1);
        assert!(Queue::open(queue.path.clone(), "p").is_err());
        assert_eq!(fs::metadata(&queue.path).unwrap().mode() & 0o777, 0o600);
        let saved = queue.saved.messages.clone();
        assert_eq!(
            saved
                .iter()
                .map(|m| text(&m["request_id"]))
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        let key = text(&saved[0]["request_id"]).to_owned();
        drop(jobs);
        drop(app);
        assert!(Queue::open(root.path().join("outbox/queue"), "another").is_err());
        let mut app = app_at(root.path());
        let mut jobs = JoinSet::new();
        let q = &app.personal.outbox.queues["p"];
        assert_eq!(q.saved.messages, saved);
        assert_eq!(q.saved.state, State::Unknown);
        app.outbox_control(true);
        assert!(app.dialog.is_none());
        app.outbox_event(
            Event::Sent("p".into(), key.clone(), Outcome::Unknown),
            &mut jobs,
        )
        .unwrap();
        assert!(jobs.is_empty());
        app.composer.draft.editor.multiline(&raw);
        app.outbox_event(
            Event::Sent("p".into(), key, Outcome::Received(received(&saved[0]))),
            &mut jobs,
        )
        .unwrap();
        assert_eq!(app.composer.draft.editor.text, raw);
        assert_eq!(jobs.len(), 1);
        let q = &app.personal.outbox.queues["p"];
        assert_eq!(q.saved.messages[0], saved[1]);
        assert_eq!(q.saved.messages.len(), 2);
    }

    #[tokio::test]
    async fn rejected_head_requires_explicit_continue_after_discard() {
        let root = tempfile::tempdir().unwrap();
        let mut app = app_at(root.path());
        let mut jobs = JoinSet::new();
        for _ in 0..3 {
            enqueue(&mut app, &mut jobs, &mint_random_hex(12).unwrap());
        }
        let first = app.personal.outbox.queues["p"].saved.messages[0].clone();
        drop(jobs);
        let mut jobs = JoinSet::new();
        app.outbox_event(
            Event::Sent(
                "p".into(),
                text(&first["request_id"]).into(),
                Outcome::Rejected,
            ),
            &mut jobs,
        )
        .unwrap();
        app.outbox_control(true);
        app.outbox_action(Operation::Discard, "", &mut jobs)
            .unwrap();
        let queue = &app.personal.outbox.queues["p"];
        assert_eq!(queue.saved.state, State::Paused);
        assert_eq!(queue.saved.messages.len(), 2);
        assert!(jobs.is_empty());
        app.outbox_control(false);
        app.outbox_action(Operation::RetrySend, "", &mut jobs)
            .unwrap();
        assert_eq!(jobs.len(), 1);
    }

    #[tokio::test]
    async fn late_page_and_history_cannot_replace_current_decisions() {
        let root = tempfile::tempdir().unwrap();
        let mut app = app_at(root.path());
        let mut jobs = JoinSet::new();
        let peer = app.personal.peer.clone();
        let stale = json!({"peer":peer,"items":[],"pending":[{"id":"stale"}]});
        let fresh = json!({"peer":peer,"items":[],"pending":[{"id":"current"}]});
        let previous = app.personal.revision;
        app.personal.set_page(&fresh, false);
        app.outbox_event(
            Event::Page(previous, peer["address"].clone(), Ok(stale.clone())),
            &mut jobs,
        )
        .unwrap();
        app.personal.set_page(&stale, true);
        assert_eq!(app.personal.pending[0]["id"], "current");
    }
}
