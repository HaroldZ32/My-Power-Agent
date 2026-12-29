//! Presence belongs to the local terminal, never to an open background stream.
use super::*;
mod actions;
mod render;
use tokio::{sync::watch, task::JoinHandle, time::timeout};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Pick {
    Open(usize),
    Detail(usize),
    Track(usize),
    TrackFocus,
    Next,
    Set(bool),
    Later,
}

#[derive(Default)]
pub(super) struct Panel {
    page: Value,
    focus: Option<(Value, Value)>,
    change: Option<(String, Value)>,
    pub(super) badge: Option<String>,
    pub(super) visible: bool,
    pub(super) read: Option<String>,
}

pub(super) struct Listener {
    connection: Option<(AdminClient, String, JoinHandle<()>)>,
    changes: watch::Receiver<Option<String>>,
    delivered: Option<String>,
    read: Option<String>,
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
            read: None,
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
        // Delivery suppresses duplicate receipts, not subsequent frames.
        // Keep the exact ID used for this draw, even if the watch advances.
        app.briefing.badge = id
            .as_ref()
            .filter(|id| Some(*id) != self.read.as_ref())
            .cloned();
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
        let read = matches!(app.dialog, Some(Dialog::Briefing(_))) && app.briefing.read.is_some();
        let id = if read {
            app.briefing.read.clone()
        } else {
            app.briefing.badge.clone()
        };
        let Some(id) = id else {
            return;
        };
        if !read && self.delivered.as_ref() == Some(&id) {
            return;
        }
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
            if read {
                self.read = Some(id);
                app.briefing.read = None;
            } else {
                self.delivered = Some(id);
            }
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
