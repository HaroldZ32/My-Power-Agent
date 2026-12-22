//! Presence belongs to the local terminal, never to an open background stream.
use super::*;
use tokio::{sync::watch, task::JoinHandle, time::timeout};

#[derive(Default)]
pub(super) struct Panel {
    pub(super) badge: bool,
    pub(super) visible: bool,
    pub(super) read: Option<String>,
    next: Option<(String, i64)>,
}

pub(super) struct Listener {
    connection: Option<(AdminClient, String, JoinHandle<()>)>,
    changes: watch::Receiver<Option<String>>,
    delivered: Option<String>,
}

async fn connected(
    client: &AdminClient,
    token: &str,
    change: &watch::Sender<Option<String>>,
) -> Result<()> {
    let mut stream = timeout(Duration::from_secs(4), client.subscribe_briefings())
        .await
        .map_err(|_| "subscribe_timeout")??;
    let mut request = json!({"action":"presence.open","client":"terminal","session":token});
    loop {
        let receipt = timeout(Duration::from_secs(4), client.secretary(request))
            .await
            .map_err(|_| "presence_timeout")??;
        let next = receipt["latest"]
            .as_str()
            .filter(|_| receipt["notify"] == true)
            .map(str::to_owned);
        change.send_if_modified(|prev| {
            if next != *prev {
                *prev = next;
                true
            } else {
                false
            }
        });
        // A transport failure or an expired lease always resubscribes first.
        tokio::select! {
            _=tokio::time::sleep(Duration::from_secs(15))=>{},
            next=stream.next_event()=>if next?.is_none(){return Ok(());}
        }
        request = json!({"action":"presence.pulse","session":token});
    }
}

impl Listener {
    pub(super) fn start() -> Self {
        let (sender, changes) = watch::channel(None);
        let connection = options()
            .ok()
            .filter(|opts| {
                opts.http_endpoint.is_none()
                    && io::stdin().is_terminal()
                    && io::stdout().is_terminal()
            })
            .and_then(|opts| {
                let token = mint_random_hex(32).ok()?;
                let client =
                    AdminClient::connect_unix(opts.admin_socket.unwrap_or_else(|| {
                        opts.state_dir.join(agent_channel::admin::ADMIN_SOCK_FILE)
                    }));
                let (c, key) = (client.clone(), token.clone());
                let task = tokio::spawn(async move {
                    loop {
                        let _ = connected(&c, &key, &sender).await;
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                });
                Some((client, token, task))
            });
        Self {
            connection,
            changes,
            delivered: None,
        }
    }
    pub(super) async fn changed(&mut self) {
        if self.changes.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
    pub(super) fn prepare(&mut self, app: &mut App) {
        app.briefing.visible = false;
        let id = self.changes.borrow_and_update();
        app.briefing.badge = id.is_some() && *id != self.delivered;
    }
    // Sending a receipt before a successful frame would drop notifications
    // when a client disconnects between opening and its first draw.
    pub(super) async fn drawn(&mut self, app: &mut App) {
        let Some((client, token, _)) = &self.connection else {
            return;
        };
        if !app.briefing.visible {
            return;
        }
        let read = app.briefing.read.is_some();
        let id = if read {
            app.briefing.read.clone()
        } else if app.briefing.visible {
            self.changes.borrow().clone()
        } else {
            None
        };
        let Some(id) = id else {
            return;
        };
        let op = if read {
            "briefing.read"
        } else {
            "briefing.received"
        };
        if matches!(
            timeout(
                Duration::from_millis(500),
                client.secretary(json!({"action":op,"session":token,"briefing_id":id}))
            )
            .await,
            Ok(Ok(_))
        ) {
            self.delivered = Some(id);
            app.briefing.read = None;
        }
    }
    pub(super) async fn stop(self) {
        if let Some((client, token, task)) = self.connection {
            task.abort();
            let _ = task.await;
            let _ = timeout(
                Duration::from_secs(1),
                client.secretary(json!({"action":"presence.close","session":token})),
            )
            .await;
        }
    }
}

impl App {
    pub(super) async fn open_briefing(&mut self, client: &AdminClient) -> Result<()> {
        let mut request = json!({"action":"briefing.get"});
        if let Some((id, offset)) = self.briefing.next.take() {
            request["briefing_id"] = json!(id);
            request["offset"] = json!(offset);
        }
        let b = client.secretary(request).await?;
        let Some(id) = b["id"].as_str() else {
            self.dialog = Some(Dialog::Notice(
                tr("No recent briefing", "暂无上线简报").into(),
            ));
            return Ok(());
        };
        let mut lines = vec![format!("{} · {id}", tr("Briefing", "上线简报"))];
        self.briefing.read = None;
        if let Some(offset) = b["next"].as_i64() {
            self.briefing.next = Some((id.to_owned(), offset));
            lines.push(
                tr(
                    "Esc then Ctrl+B for the next page.",
                    "按 Esc 返回，再按 Ctrl+B 查看下一页。",
                )
                .into(),
            );
        } else {
            self.briefing.read = Some(id.to_owned());
        }
        for row in items(&b["items"]) {
            let time = conversation::time_label(row["created_ms"].as_i64().unwrap_or_default());
            let what = match row["kind"].as_str() {
                Some("unread") => format!(
                    "{} × {}",
                    tr("Unread private messages", "未读私信"),
                    row["pending"]
                ),
                Some("report") => tr("Report", "报告").into(),
                Some("matter") => tr("Follow-up", "跟进事项").into(),
                _ => tr("Work order", "工单").into(),
            };
            lines.push(format!(
                "{time}  {} {what} {}",
                row["project"].as_str().unwrap_or_default(),
                row["object"].as_str().unwrap_or_default()
            ));
        }
        self.dialog = Some(Dialog::Notice(lines.join("\n")));
        Ok(())
    }
}
