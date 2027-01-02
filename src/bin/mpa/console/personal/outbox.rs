//! One immutable FIFO per authenticated local socket and recipient. Only
//! the head can be on the wire. A crash during a write leaves it Unknown.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::sync::Arc;
use tokio::task::JoinSet;

pub(in crate::console) type Jobs = JoinSet<Job>;

// The terminal can switch projects or enter a meeting while a request
// is pending. Route completions back to the exact suspended console.
pub(in crate::console) struct Job {
    owner: Arc<()>,
    event: Event,
}

impl Job {
    pub(in crate::console) fn finish(self, mut app: &mut App, jobs: &mut Jobs) -> Result<()> {
        let mut active = true;
        while !Arc::ptr_eq(&app.personal.outbox.owner, &self.owner) {
            let Some(previous) = app.earlier_mut() else {
                return Ok(());
            };
            app = previous;
            active = false;
        }
        if let Event::Page(revision, ..) = &self.event {
            if !active {
                if app.personal.revision == *revision {
                    app.personal.outbox.loading = false;
                    app.personal.outbox.invalidate();
                }
                return Ok(());
            }
        }
        app.outbox_event(self.event, jobs)
    }
}

// serde_json maps use sorted keys. Bind both persisted and live queues
// to every address field checked by the daemon during replay.
fn recipient(address: &Value) -> String {
    address.to_string()
}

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
    // Process-local permission to drain followers. A read-only receipt
    // lookup after reopening a queue must never restore this permission.
    resume: bool,
    frozen: bool,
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
            if text(&m["to"]["identity"]).is_empty()
                || recipient(&m["to"]) != id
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
            resume: false,
            frozen: false,
        })
    }

    fn commit(&mut self, change: impl FnOnce(&mut Saved)) -> Result<()> {
        if self.frozen {
            return Err(tr(
                "Reopen the outbox to verify storage",
                "请重新打开发件箱核实存储状态",
            )
            .into());
        }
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
            Ok(())
        };
        save().map_err(|e| format!("{} · {e}", tr("Cannot save outbox", "无法保存发件箱")))?;
        self.saved = next;
        // Rename/unlink succeeded. Never overwrite it with the pre-change
        // queue if directory synchronization fails.
        if let Err(error) = fs::File::open(dir).and_then(|d| d.sync_all()) {
            self.frozen = true;
            return Err(format!(
                "{} · {error}",
                tr("Verify outbox after restart", "请重启核实发件箱")
            ));
        }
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
    let mut rejected = false;
    if !probe {
        match call(req.clone()).await {
            Some((200, item)) if item["ok"] == true && verified(req, &item) => {
                return Outcome::Received(item)
            }
            Some((status, item))
                if item["ok"] == false
                    && item["error"].as_str().is_some_and(|code| {
                        matches!(status, 400 | 403 | 404) && code != "invalid_json"
                            || status == 409 && code == "personal_model_changed"
                    }) =>
            {
                if !was_unknown {
                    return Outcome::Rejected;
                }
                rejected = true;
            }
            _ => {}
        }
    }
    let query = json!({"action":"personal.receipt","request_id":req["request_id"]});
    reconcile(req, rejected, call(query).await)
}

fn reconcile(req: &Value, rejected: bool, receipt: Option<(u16, Value)>) -> Outcome {
    match receipt {
        Some((200, item)) if item["ok"] == true && verified(req, &item) => Outcome::Received(item),
        Some((404, item))
            if rejected && item["ok"] == false && item["error"] == "unknown_personal_turn" =>
        {
            Outcome::Rejected
        }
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
    owner: Arc<()>,
    queues: BTreeMap<String, Queue>,
    opened: Option<String>,
    loading: bool,
    dirty: bool,
}

impl Outbox {
    pub(in crate::console) fn invalidate(&mut self) {
        self.dirty = true;
    }
    pub(super) fn switched(&mut self) {
        self.loading = false;
        self.dirty = false;
    }

    pub(super) fn suspend(&mut self, reload: bool) {
        self.loading = false;
        self.dirty = reload;
        for queue in self.queues.values_mut() {
            queue.resume = false;
        }
    }

    fn get(&mut self, id: &str) -> Result<&mut Queue> {
        if !self.queues.contains_key(id) {
            let queue = Queue::open(location(id)?, id).map_err(|e| e.to_string())?;
            self.queues.insert(id.to_owned(), queue);
        }
        Ok(self.queues.get_mut(id).unwrap())
    }

    fn spawn(
        &self,
        jobs: &mut Jobs,
        task: impl std::future::Future<Output = Event> + Send + 'static,
    ) {
        let owner = self.owner.clone();
        jobs.spawn(async move {
            Job {
                owner,
                event: task.await,
            }
        });
    }

    fn start(&mut self, jobs: &mut Jobs, id: &str, probe: bool) -> Result<()> {
        let q = self.queues.get_mut(id).unwrap();
        if q.busy {
            return Ok(());
        }
        let Some(req) = q.saved.messages.front().cloned() else {
            return Ok(());
        };
        let was_unknown = q.saved.state == State::Unknown;
        let client = AdminClient::connect_unix(socket()?);
        if q.frozen {
            return Err("outbox_storage_uncertain".into());
        }
        if !was_unknown {
            q.commit(|s| s.state = State::Unknown)?
        }
        q.busy = true;
        q.resume = !probe;
        let id = id.to_owned();
        self.spawn(jobs, async move {
            let result = transfer(client, &req, probe, was_unknown).await;
            Event::Sent(id, text(&req["request_id"]).into(), result)
        });
        Ok(())
    }

    pub(in crate::console) fn rows(&self, peer: &Value) -> Vec<(&Value, String)> {
        let Some(q) = self.queues.get(&recipient(peer)) else {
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
        let Some(q) = self
            .personal
            .outbox
            .queues
            .get(&recipient(&self.personal.peer["address"]))
        else {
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
        jobs: &mut Jobs,
    ) -> Result<()> {
        let id = recipient(&self.personal.peer["address"]);
        if !self.personal_home() || self.personal.identity().is_empty() {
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

    pub(in crate::console) fn pump_outbox(&mut self, jobs: &mut Jobs) -> Result<()> {
        if !self.personal_home() || self.composer.disconnected {
            return Ok(());
        }
        let id = recipient(&self.personal.peer["address"]);
        if self.personal.identity().is_empty() {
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
        // A suspended review contains no approval. Its mask must allow
        // the full authorized page that can unblock or retire it.
        if out.dirty
            && !out.loading
            && (self.dialog.is_none() || self.personal.paused_handoff.is_some())
            && self.composer.menu.is_none()
        {
            let client = AdminClient::connect_unix(socket()?);
            let peer = self.personal.peer["address"].clone();
            let revision = self.personal.revision;
            let last = (!self.personal.reading.following())
                .then(|| self.personal.turns.last()?.get("seq")?.as_i64())
                .flatten();
            out.loading = true;
            out.dirty = false;
            let issue = self.personal.issuance_key();
            self.personal.outbox.spawn(jobs, async move {
                let fetch = async {
                    let mut page = Thread::latest_page(&client, &peer, issue.as_deref()).await?;
                    if let Some(last) = last.filter(|_| page["peer"]["address"] == peer) {
                        Thread::check_page(&page, &peer)?;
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

    pub(in crate::console) fn outbox_event(&mut self, event: Event, jobs: &mut Jobs) -> Result<()> {
        match event {
            Event::Seen => {}
            Event::Page(revision, peer, result) => {
                if self.personal.revision != revision || self.personal.peer["address"] != peer {
                    return Ok(());
                }
                self.personal.outbox.loading = false;
                if !self.personal_home() || self.composer.disconnected {
                    self.personal.outbox.invalidate();
                    return Ok(());
                }
                let page = match result.and_then(|page| {
                    self.personal.check_refresh(&page)?;
                    Ok(page)
                }) {
                    Ok(page) => page,
                    Err(e) => {
                        self.reset_personal_view(false);
                        return Err(e);
                    }
                };
                if (self.dialog.is_some() && self.personal.paused_handoff.is_none())
                    || self.composer.menu.is_some()
                    || (self.personal.outbox.dirty && !self.personal.cursor.ordered())
                {
                    self.personal.outbox.invalidate();
                    return Ok(());
                }
                if !self.install_page(&page, false) {
                    return Ok(());
                }
                // Buffered keys and paste still belong to the composer.
                self.sync_personal_panel(event::poll(Duration::ZERO).unwrap_or(true));
                if self.editing() {
                    if let Some(req) = self.personal_seen() {
                        let client = AdminClient::connect_unix(socket()?);
                        self.personal.outbox.spawn(jobs, async move {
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
                let current = recipient(&self.personal.peer["address"]) == id;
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
                let resume = q.resume && !self.composer.disconnected;
                q.commit(|s| {
                    s.messages.pop_front();
                    s.state = if !resume { State::Paused } else { State::Ready };
                })?;
                let next = q.saved.messages.front().map(|v| v["to"].clone());
                if next.is_none() {
                    self.personal.outbox.queues.remove(&id);
                }
                if same && self.personal_home() && !self.composer.disconnected {
                    if !self.personal.cursor.ordered() {
                        self.personal.revision += 1;
                        self.personal.outbox.loading = false;
                    }
                    self.personal.outbox.dirty = true;
                    if self.personal.cursor.receipt(&item)
                        && !self.personal.turns.iter().any(|v| v["request_id"] == key)
                    {
                        let seq = item["seq"].as_i64();
                        let at = self
                            .personal
                            .turns
                            .partition_point(|t| t["seq"].as_i64() < seq);
                        self.personal.turns.insert(at, item);
                    }
                }
                if resume && next.is_some_and(|to| to == recipient) {
                    self.personal.outbox.start(jobs, &id, false)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
