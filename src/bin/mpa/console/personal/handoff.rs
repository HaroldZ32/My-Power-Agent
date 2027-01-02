//! A local, read-only notification on the secretary's home screen. No order
//! text is sent to the chat host. Opening a review pins the existing evidence.
use super::*;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::{sync::watch, time::timeout};
mod restore;
mod trial;
pub(in crate::console) use restore::Position;

const STALE: &str = "Review changed · 请重新核对当前版本";
pub(in crate::console) type Notices = Arc<Vec<Value>>;

async fn summaries(client: &AdminClient) -> Result<Vec<Value>> {
    let mut req =
        json!({"action":"work.overview","view":"projects","filter":"decisions","limit":64});
    let mut ready = Vec::new();
    loop {
        let page = client.secretary(req.clone()).await?;
        for p in items(&page["items"]) {
            for (kind, count) in [
                ("review", &p["counts"]["user_review"]),
                ("delivery", &p["pending_deliveries"]),
            ] {
                if count.as_u64().is_some_and(|n| n > 0) {
                    ready.push(json!({"project":p["project"],"instance":p["instance"],"count":count,"kind":kind}));
                }
            }
        }
        if !page["cursor"].is_object() {
            return Ok(ready);
        }
        req["cursor"] = page["cursor"].clone();
    }
}

async fn connected(client: &AdminClient, tx: &watch::Sender<Notices>) -> Result<()> {
    // Subscribe first, then resnapshot. A reconnect also covers missed events.
    let mut stream = timeout(Duration::from_secs(5), client.subscribe_work_updates())
        .await
        .map_err(|_| STALE)??;
    loop {
        let current = timeout(Duration::from_secs(10), summaries(client))
            .await
            .map_err(|_| STALE)??;
        tx.send_if_modified(|old| {
            if current == **old {
                return false;
            }
            *old = Arc::new(current);
            true
        });
        if stream.next_event().await?.is_none() {
            return Ok(());
        }
        // Coalesce a burst of work events without delaying a quiet connection.
        if let Ok(end) = timeout(Duration::from_millis(160), async {
            while stream.next_event().await?.is_some() {}
            Ok(())
        })
        .await
        {
            return end;
        }
    }
}

pub(in crate::console) fn listen() -> watch::Receiver<Notices> {
    let (tx, rx) = watch::channel(Notices::default());
    let Ok(opts) = options() else {
        return rx;
    };
    if opts.http_endpoint.is_some() {
        return rx;
    }
    let client = AdminClient::connect_unix(
        opts.admin_socket
            .unwrap_or_else(|| opts.state_dir.join(agent_channel::admin::ADMIN_SOCK_FILE)),
    );
    tokio::spawn(async move {
        tokio::select! {
            _=tx.closed()=>{},
            _=async {
                loop {
                    let _ = connected(&client, &tx).await;
                    tx.send_if_modified(|old| {
                        if old.is_empty() {return false;}
                        *old = Notices::default();
                        true
                    });
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
            }=>{}
        }
    });
    rx
}

pub(super) struct Review {
    project: String,
    body: String,
    request: Value,
    local: Option<Value>,
    trial_root: Option<String>,
    trial_path: Option<String>,
}

fn label(kind: &str) -> &'static str {
    if kind == "delivery" {
        tr("Delivery approval", "待批交付")
    } else {
        tr("Awaiting your review", "待你验收")
    }
}

fn version_matches(scope: &Value, goal: &Value) -> bool {
    match scope.get("order_version") {
        Some(v) => v.is_u64() && *v == goal["version"],
        None => goal.get("version").is_none_or(Value::is_u64),
    }
}

fn order_link(project: &str, scope: &Value, goal: &Value) -> Value {
    let mut link = json!({"view":"activity","kind":"order","id":goal["id"],
        "project":project,"instance":scope["instance"]});
    if let Some(version) = goal["version"].as_u64() {
        link["order_version"] = json!(version);
    }
    link
}

#[test]
fn tray_handoff_rejects_malformed_or_outdated_versions() {
    let goal = json!({"version":7});
    let old = json!({"id":mint_random_hex(12).unwrap()});
    let scope = json!({"instance":mint_random_hex(16).unwrap()});
    assert!(version_matches(&scope, &old));
    assert!(!version_matches(&json!({"order_version":7}), &old));
    assert!(order_link("p", &scope, &old).get("order_version").is_none());
    assert_eq!(order_link("p", &scope, &goal)["order_version"], 7);
    assert!(!version_matches(&scope, &json!({"version":"7"})));
    assert!(version_matches(&json!({}), &goal));
    assert!(version_matches(&json!({"order_version":7}), &goal));
    for value in [json!(null), json!("7"), json!(8), json!(-1)] {
        assert!(!version_matches(&json!({"order_version":value}), &goal));
    }
}

fn project_only(board: &Value, goal: &Value) -> bool {
    board["project_version"]["local_only"] == true || goal["dispatch_scope"]["local_only"] == true
}

fn local_order(board: &Value, goal: &Value) -> Option<Value> {
    if project_only(board, goal) {
        return None;
    }
    let project = board["project"].as_str()?;
    if project.is_empty() || project.contains(['/', '\\']) || project.contains(char::is_control) {
        return None;
    }
    let revision = goal["integration"]["revision"].as_u64()?.checked_add(1)?;
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let dest = home.join(format!("{project}-v{revision}"));
    if !home.is_absolute() || dest.try_exists().ok()? {
        return None;
    }
    Some(
        json!({"action":"delivery.create","method":"directory","destination":dest.to_str()?,
        "revision":revision,"snapshot_id":goal["integration"]["snapshot_id"],
        "acceptance":goal["acceptance"],"expected_instance":board["instance"]}),
    )
}

fn delivery_ref(o: &Value, action: &str) -> Value {
    json!({"action":action,"id":o["id"],"expected_instance":o["uid"],
        "serial":o["serial"],"operation_id":o["operation_id"]})
}

fn local_receipt_matches(ready: &Value, current: &Value) -> bool {
    let same = ["id", "uid", "operation_id", "method", "destination"]
        .iter()
        .all(|k| ready[*k].is_string() && current[*k] == ready[*k])
        && ready["method"] == "directory"
        && ready["source"]["snapshot_id"].is_string()
        && ready["source"]["root"].is_string()
        && ready["source"]["revision"].is_u64()
        && ready["source"] == current["source"]
        && ready["authorization"]["id"].is_string()
        && ready["authorization"]["id"] == current["authorization"]["id"];
    same && (current["state"] != "SUCCEEDED"
        || current["attempt"].as_u64().is_some_and(|n| n > 0)
            && [
                "id",
                "uid",
                "operation_id",
                "method",
                "destination",
                "attempt",
            ]
            .iter()
            .all(|k| current["receipt"][*k] == current[*k])
            && current["receipt"]["revision"] == ready["source"]["revision"]
            && current["receipt"]["snapshot_id"] == ready["source"]["snapshot_id"]
            && current["receipt"]["root"] == ready["source"]["root"])
}

// Automatic scheduling can win the claim while the terminal is authorizing
// it. Subscribe before re-reading to cover a completion during setup. Never
// retry execute here, even if a stream breaks or delivery is still uncertain.
async fn local_receipt(
    client: &AdminClient,
    project: &str,
    ready: &Value,
    sent: Result<Value>,
) -> Result<Value> {
    let read = || {
        client.work(
            project,
            json!({"action":"delivery.get","id":ready["id"],"expected_instance":ready["uid"]}),
        )
    };
    let pending =
        |o: &Value| matches!(o["state"].as_str(), Some("PREPARING" | "ISSUED" | "QUEUED"));
    let mut current = match sent {
        Ok(o) => o,
        Err(_) => read().await?,
    };
    if pending(&current) {
        let observed = timeout(Duration::from_secs(3), async {
            let mut stream = client.subscribe_work_updates().await?;
            loop {
                current = read().await?;
                if !local_receipt_matches(ready, &current)
                    || !pending(&current)
                    || stream.next_event().await?.is_none()
                {
                    return Ok::<(), String>(());
                }
            }
        })
        .await;
        if !matches!(observed, Ok(Ok(()))) || pending(&current) {
            current = read().await?;
        }
    }
    if !local_receipt_matches(ready, &current) {
        return Err(STALE.into());
    }
    Ok(current)
}

#[test]
fn local_handoff_pins_the_original_approval_and_receipt() {
    let id = || mint_random_hex(12).unwrap();
    let ready = json!({"id":id(),"uid":id(),"operation_id":id(),"method":"directory",
        "destination":id(),"source":{"snapshot_id":id(),"root":id(),"revision":3},
        "authorization":{"id":id()},"state":"QUEUED","attempt":0});
    let mut current = ready.clone();
    current["state"] = json!("PREPARING");
    current["attempt"] = json!(1);
    assert!(local_receipt_matches(&ready, &current));
    current["state"] = json!("SUCCEEDED");
    assert!(!local_receipt_matches(&ready, &current));
    current["receipt"] = json!({"id":ready["id"],"uid":ready["uid"],"operation_id":ready["operation_id"],
        "method":"directory","destination":ready["destination"],"attempt":1,"revision":3,
        "root":ready["source"]["root"],"snapshot_id":ready["source"]["snapshot_id"]});
    assert!(local_receipt_matches(&ready, &current));
    for pointer in [
        "/id",
        "/uid",
        "/operation_id",
        "/destination",
        "/authorization/id",
        "/receipt/destination",
        "/receipt/operation_id",
        "/receipt/root",
        "/receipt/attempt",
        "/receipt/snapshot_id",
        "/receipt/revision",
    ] {
        let mut other = current.clone();
        *other.pointer_mut(pointer).unwrap() = json!(id());
        assert!(!local_receipt_matches(&ready, &other), "{pointer}");
    }
}

fn nonce() -> Result<String> {
    mint_random_hex(16).map_err(|e| e.to_string())
}

impl App {
    pub(in crate::console) fn ready_notice(&self) -> Option<String> {
        if !self.personal_home() || !self.personal.secretary() {
            return None;
        }
        let first = self.personal.ready.first()?;
        let mut parts = Vec::new();
        for kind in ["review", "delivery"] {
            let count: u64 = self
                .personal
                .ready
                .iter()
                .filter(|p| p["kind"] == kind)
                .filter_map(|p| p["count"].as_u64())
                .sum();
            if count > 0 {
                parts.push(format!("{} {count}", label(kind)));
            }
        }
        if self
            .personal
            .ready
            .iter()
            .all(|p| p["instance"] == first["instance"])
        {
            parts.push(view::visible(text(&first["project"])).replace('\n', " "));
        }
        parts.push(tr("Review evidence or delivery", "核对证据或交付单").into());
        Some(format!(" F6  {}", parts.join(" · ")))
    }

    pub(in crate::console) fn submission_actions(&mut self) -> Option<(Op, String)> {
        let review = self.personal.handoff.take()?;
        let r = review.request;
        let req = json!({"view":"activity","kind":"order","id":r["id"],"project":review.project,
            "instance":r["expected_instance"],"order_version":r["order_version"]});
        Some((Op::Personal(Operation::Decisions), req.to_string()))
    }

    pub(in crate::console) fn local_offer(&self) -> bool {
        self.personal
            .handoff
            .as_ref()
            .is_some_and(|r| r.local.is_some())
    }

    fn choose_review(&mut self, choices: Vec<(String, Choice)>) {
        self.composer.menu = Some(Search {
            contacts: true,
            mention: false,
            selected: 0,
            query: String::new(),
            options: choices,
        });
    }

    pub(super) async fn review_ready(&mut self, client: &AdminClient, value: &str) -> Result<()> {
        self.personal.handoff = None;
        let scope: Value = if !value.is_empty() {
            serde_json::from_str(value).map_err(|_| STALE)?
        } else if let [only] = self.personal.ready.as_slice() {
            only.clone()
        } else {
            let choices = self
                .personal
                .ready
                .iter()
                .map(|p| {
                    (
                        format!(
                            "{} · {} {}",
                            view::visible(text(&p["project"])),
                            label(text(&p["kind"])),
                            p["count"]
                        ),
                        Choice::Personal(Operation::Ready, p.clone()),
                    )
                })
                .collect();
            self.choose_review(choices);
            return Ok(());
        };
        let project = text(&scope["project"]);
        let decisions = json!({"view":"decisions","project":project,"instance":scope["instance"]});
        if scope["kind"] == "delivery" {
            // Resume only a single pending local order. Other methods use their
            // existing review UI, including the separate remote permissions.
            if scope["count"] == 1 {
                let mut req = decisions.clone();
                req["action"] = json!("work.overview");
                let page = client.secretary(req).await?;
                if let Some(item) = items(&page["items"])
                    .iter()
                    .find(|d| d["kind"] == "delivery" && d["title"] == "directory")
                {
                    let order=client.work(project,json!({"action":"delivery.get","id":item["id"],"expected_instance":scope["instance"]})).await?;
                    if order["state"] != "WAITING_APPROVAL" || order["method"] != "directory" {
                        return Err(STALE.into());
                    }
                    let review = preview_directory(client, project, &order).await?;
                    self.show_review(Operation::DeliverLocal, review);
                    return Ok(());
                }
            }
            return self.project_decisions(client, &decisions.to_string()).await;
        }
        let board = client.work(project, json!({"action":"list"})).await?;
        if board["instance"] != scope["instance"] || board["project"] != project {
            return Err(STALE.into());
        }
        let mut goals = items(&board["orders"])
            .iter()
            .filter(|o| {
                o["parent"].is_null()
                    && o["state"] == "SUBMITTED"
                    && (scope["id"].is_null() || o["id"] == scope["id"])
            })
            .collect::<Vec<_>>();
        if scope["id"].is_null() && scope["count"].as_u64() != Some(goals.len() as u64) {
            // A child transferred to the user can also be awaiting review.
            return self.project_decisions(client, &decisions.to_string()).await;
        }
        let goal = match goals.as_slice() {
            [] => return Err(STALE.into()),
            [o] => *o,
            _ => {
                self.choose_review(
                    goals
                        .drain(..)
                        .map(|o| {
                            let mut choice = scope.clone();
                            choice["id"] = o["id"].clone();
                            if let Some(version) = o["version"].as_u64() {
                                choice["order_version"] = json!(version);
                            }
                            (
                                format!(
                                    "{} · {}",
                                    view::visible(text(&o["outcome"])).replace('\n', " "),
                                    text(&o["id"])
                                ),
                                Choice::Personal(Operation::Ready, choice),
                            )
                        })
                        .collect(),
                );
                return Ok(());
            }
        };
        if !version_matches(&scope, goal) {
            return Err(STALE.into());
        }
        let Some(review) = Review::from_goal(&board, goal, client.uses_local_socket()) else {
            // Non-versioned goals and other decision types use the normal inbox.
            let req = order_link(project, &scope, goal);
            self.project_decisions(client, &req.to_string()).await?;
            self.show_text_handoff(&req, client.uses_local_socket());
            return Ok(());
        };
        self.show_review(Operation::AcceptReady, review);
        Ok(())
    }
}

impl Review {
    fn from_goal(board: &Value, goal: &Value, local_socket: bool) -> Option<Self> {
        let review = promotion::Review::new(board, goal)?;
        let mut request = review.request(tr("Accepted after review", "已核对并验收"));
        request["version"] = board["version"].clone();
        request["expected_instance"] = board["instance"].clone();
        let local = local_order(board, goal);
        let mut body = tr(
            "Y  Accept only · R  More actions or rework · Esc  Later",
            "Y  仅验收 · R  退回等操作 · Esc  稍后",
        )
        .to_owned();
        if project_only(board, goal) {
            body.push('\n');
            body.push_str(tr(
                "Project only. Acceptance keeps the files in the project. Directory export is disabled.",
                "成果仅限项目内使用。验收后文件保留在项目中，不能导出到其他目录。",
            ));
        } else if let Some(order) = &local {
            body.push_str(&format!(
                "\n{}  {:?}\n{}",
                tr(
                    "D  Accept and prepare a directory delivery",
                    "D  验收并创建待批目录交付单"
                ),
                text(&order["destination"]),
                tr(
                    "Writing requires separate approval.",
                    "实际写入前还需单独确认。"
                )
            ));
        }
        body.push_str("\n\n");
        body.push_str(&review.detail());
        Some(Review {
            project: text(&board["project"]).to_owned(),
            body,
            request,
            local,
            trial_root: local_socket
                .then(|| text(&goal["integration"]["verification"]["root"]).to_owned()),
            trial_path: None,
        })
    }
}

impl App {
    fn show_review(&mut self, op: Operation, review: Review) {
        self.popup_scroll = 0;
        self.dialog = Some(Dialog::Confirm(Op::Personal(op), review.display_body()));
        self.personal.handoff = Some(review);
    }

    pub(super) async fn confirm_handoff(
        &mut self,
        client: &AdminClient,
        op: Operation,
        shown: &str,
    ) -> Result<()> {
        let review = self.personal.handoff.take().ok_or(STALE)?;
        if review.display_body() != shown || !self.personal_home() || !self.personal.secretary() {
            return Err(STALE.into());
        }
        let Review {
            project,
            mut request,
            local,
            ..
        } = review;
        request["request_id"] = json!(nonce()?);
        if op == Operation::DeliverLocal {
            if request["action"] != "delivery.authorize" {
                return Err(STALE.into());
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| STALE)?
                .as_millis();
            request["expires_ms"] = json!(now + 900_000);
            let ready = client.work(&project, request).await?;
            let dest = text(&ready["destination"]);
            let sent = client
                .work(&project, delivery_ref(&ready, "delivery.execute"))
                .await;
            let receipt = local_receipt(client, &project, &ready, sent).await?;
            self.notice = if receipt["state"] == "SUCCEEDED" {
                format!("{}  {dest:?}", tr("Delivered", "本机交付完成"))
            } else {
                format!(
                    "{}  {} · {}",
                    tr("Check delivery", "请核对交付状态"),
                    text(&ready["id"]),
                    text(&receipt["state"])
                )
            };
            return Ok(());
        }
        if request["action"] != "version.promote"
            || (op == Operation::PrepareLocal && local.is_none())
        {
            return Err(STALE.into());
        }
        let accepted = client.work(&project, request).await?;
        self.notice = format!(
            "{} · {} v{}",
            tr("Accepted", "验收通过"),
            project,
            accepted["revision"]
        );
        if client.uses_local_socket() && accepted["snapshot_id"].is_string() {
            self.notice.push_str(tr(
                " · For linked assignments only, retrieve via F7 → Completed → Original request → V → T",
                " · 仅关联个人交办时可从 F7 → 已结束 → 原交办 → V → T 取回文件",
            ));
        }
        if op == Operation::PrepareLocal {
            let r = self
                .prepare_delivery_review(client, &project, &accepted, local.ok_or(STALE)?)
                .await
                .map_err(|e| {
                    format!(
                        "{} · {} · {e}",
                        self.notice,
                        tr("Delivery not authorized", "交付尚未授权")
                    )
                })?;
            self.show_review(Operation::DeliverLocal, r);
        }
        Ok(())
    }

    async fn prepare_delivery_review(
        &mut self,
        client: &AdminClient,
        project: &str,
        accepted: &Value,
        input: Value,
    ) -> Result<Review> {
        let recipient = self.personal.peer["address"].clone();
        let session = self.personal.session.clone();
        let order = prepare(client, project, accepted, input).await?;
        // Both promotion and creating the pending delivery can rotate the
        // home epoch. Subscribe after those writes and read the new home
        // page before showing the independently authorized preview. An old
        // stream's queued resets cannot dismiss the new confirmation.
        self.reset_personal_view(true);
        self.personal.stream = None;
        let page = self.read_personal_page(client, false).await?.ok_or(STALE)?;
        if !self.install_page(&page, false)
            || self.personal.peer["address"] != recipient
            || !self.personal.secretary()
            || self.personal.session != session
            || !self.personal.cursor.related_ready()
        {
            return Err(STALE.into());
        }
        preview_directory(client, project, &order).await
    }
}

async fn prepare(
    client: &AdminClient,
    project: &str,
    accepted: &Value,
    mut input: Value,
) -> Result<Value> {
    if input["expected_instance"] != accepted["uid"]
        || input["revision"] != accepted["revision"]
        || input["snapshot_id"] != accepted["snapshot_id"]
    {
        return Err(STALE.into());
    }
    input["request_id"] = json!(nonce()?);
    input["version"] = accepted["version"].clone();
    let order = client.work(project, input.clone()).await?;
    if order["destination"] != input["destination"]
        || order["source"]["snapshot_id"] != input["snapshot_id"]
        || order["source"]["revision"] != input["revision"]
    {
        return Err(STALE.into());
    }
    Ok(order)
}

async fn preview_directory(client: &AdminClient, project: &str, order: &Value) -> Result<Review> {
    let preview = client
        .work(project, delivery_ref(order, "delivery.preview"))
        .await?;
    let plan = &preview["plan"];
    if preview["actions"] != json!(["restore"])
        || plan["method"] != "directory"
        || plan["baseline"] != "absent"
        || plan["destination"] != order["destination"]
        || preview["source"] != order["source"]
        || preview["operation_id"] != order["operation_id"]
        || preview["serial"] != order["serial"]
        || preview["id"] != order["id"]
    {
        return Err(STALE.into());
    }
    let mut request = delivery_ref(order, "delivery.authorize");
    for k in ["actions", "version", "digest"] {
        request[k] = preview[k].clone();
    }
    let body = [
        format!("{}  {project:?} v{}", tr("Approved version","已验收版本"),preview["source"]["revision"]),
        format!("{}  {:?}", tr("New directory","本机新目录"),text(&plan["destination"])),
        format!("{}  {} · {} bytes", tr("Entries","文件及目录"),plan["entry_count"],plan["bytes"]),
        format!("{}  {:?}",tr("Snapshot","快照"),text(&preview["source"]["snapshot_id"])),
        format!("{}  {:?} · {}  {:?}",tr("Executor","执行人"),text(&preview["executor"]),tr("Delivery","交付单"),text(&preview["id"])),
        tr("Y  Authorize for 15 minutes and deliver now. Esc  Keep pending. No overwrite, merge or deployment.",
           "Y  授权 15 分钟并立即交付。Esc  保留待批。不会覆盖、合并或部署。").to_owned(),
    ].join("\n");
    Ok(Review {
        project: project.to_owned(),
        body,
        request,
        local: None,
        trial_root: None,
        trial_path: None,
    })
}
