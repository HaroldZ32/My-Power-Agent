//! Only the original promotion can identify an accepted assignment's files.
//! The leader's output and today's project head can both be different snapshots.
use super::*;

#[derive(Clone, PartialEq)]
pub(super) struct Accepted {
    scope: Value,
    pin: String,
    snapshot: String,
    root: String,
    path: Option<String>,
}

impl Accepted {
    pub(super) fn focus(&self) -> (&str, bool) {
        (&self.pin, self.path.is_some())
    }

    fn request(&self) -> Result<Value> {
        let target = &self.scope["target"];
        Ok(json!({
            "action":"restore", "request_id":mint_random_hex(16).map_err(|e| e.to_string())?,
            "project":target["project"], "id":self.snapshot,
            "expected":{"instance":target["instance"],"root":self.root}
        }))
    }

    fn apply(&mut self, receipt: &Value) -> Result<()> {
        let path = receipt["path"].as_str().ok_or(STALE)?;
        let dir = std::path::Path::new(path);
        if receipt["id"] != self.snapshot
            || receipt["root"] != self.root
            || !dir.is_absolute()
            || dir.file_name().is_none()
            || dir
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || path.contains(char::is_control)
            || view::visible(path) != path
        {
            return Err(STALE.into());
        }
        self.path = Some(path.into());
        Ok(())
    }
}

impl Tray {
    pub(in crate::console) fn offers_trial(&self) -> bool {
        self.result.is_some()
            && self.detail["state"] == "accepted"
            && self.trial.as_ref().is_some_and(|t| t.path.is_none())
    }

    pub(in crate::console) fn trial_folder(&self) -> Option<&str> {
        self.trial.as_ref()?.path.as_deref()
    }

    fn trial_scope(&self, thread: &Thread) -> Option<Value> {
        let d = &self.detail;
        let target = &d["target"];
        if thread.peer["address"]["role"] != "secretary"
            || thread.identity().is_empty()
            || text(&thread.session).is_empty()
            || !thread.cursor.allows_related(d)
            || d["state"] != "accepted"
            || d["execution"]["phase"] != "accepted"
            || d["execution"]["order_version"] != target["order_version"]
            || d["execution"]["needs_reconciliation"] == true
            || !items(&d["actions"]).contains(&json!("open_order"))
            || !d["revision"].is_u64()
            || [
                &d["assignment_ref"],
                &d["operation_id"],
                &target["project"],
                &target["instance"],
                &target["order_id"],
            ]
            .iter()
            .any(|v| text(v).trim().is_empty())
        {
            return None;
        }
        Some(
            json!({"identity":thread.identity(),"session":thread.session,
                    "epoch":d["view_epoch"],"matter":self.detail_query().ok()?,"target":target}),
        )
    }

    fn promoted_order<'a>(&self, board: &'a Value) -> Option<&'a Value> {
        let target = &self.detail["target"];
        if !matches!(board["status"].as_str(), Some("active" | "paused"))
            || board["migration_paused"] == true
            || self.detail["state"] != "accepted"
            || self.result_text(board).ok()? != self.result.as_deref()?
        {
            return None;
        }
        let mut orders = items(&board["orders"])
            .iter()
            .filter(|o| o["id"] == target["order_id"]);
        let order = orders.next()?;
        let g = &order["integration"];
        let v = &g["verification"];
        let head = &board["project_version"];
        let promoted = g["promoted_revision"].as_u64()?;
        // Promotion increments the submitted order version once. It also
        // appends one project revision, preserving the original verification.
        if orders.next().is_some()
            || order["state"] != "ACCEPTED"
            || !order["run"].is_null()
            || g["kind"] != "goal"
            || g["state"] != "ready"
            || g["submission_version"].as_u64()?.checked_add(1)? != order["version"].as_u64()?
            || promoted < 2
            || g["revision"].as_u64()?.checked_add(1)? != promoted
            || head["revision"].as_u64()? < promoted
            || (head["revision"] == promoted
                && (head["snapshot_id"] != g["snapshot_id"] || head["root"] != v["root"]))
            || v["passed"] != true
            || v["snapshot_id"] != g["snapshot_id"]
            || v["order_id"] != g["check_id"]
            || v["owner"] == order["owner"]
            || !v["version"].is_u64()
            || [
                &head["snapshot_id"],
                &head["root"],
                &order["owner"],
                &order["delivery_run"],
                &order["result"],
                &order["outcome"],
                &order["acceptance"],
                &g["id"],
                &g["snapshot_id"],
                &g["check_id"],
                &v["run"],
                &v["owner"],
                &v["root"],
                &v["checks"],
                &v["evidence"],
            ]
            .iter()
            .any(|x| text(x).trim().is_empty())
        {
            return None;
        }
        let mut checks = items(&board["orders"])
            .iter()
            .filter(|o| o["id"] == g["check_id"]);
        let check = checks.next()?;
        (checks.next().is_none()
            && check["parent"] == order["id"]
            && check["state"] == "ACCEPTED"
            && check["owner"] == v["owner"]
            && check["version"] == v["version"]
            && check["delivery_run"] == v["run"]
            && check["acceptance"] == v["checks"]
            && check["result"] == v["evidence"])
            .then_some(order)
    }

    fn accepted(&self, thread: &Thread, board: &Value, receipt: &Value) -> Option<Accepted> {
        let scope = self.trial_scope(thread)?;
        let order = self.promoted_order(board)?;
        let g = &order["integration"];
        if receipt["action"] != "version.promote"
            || receipt["actor"] != "0"
            || receipt["uid"] != board["instance"]
            || receipt["version"].as_u64()? > board["version"].as_u64()?
            || receipt["revision"] != g["promoted_revision"]
            || receipt["approved_revision"] != g["promoted_revision"]
            || receipt["previous"]["revision"] != g["revision"]
            || receipt["order_id"] != order["id"]
            || receipt["order_version"] != g["submission_version"]
            || receipt["leader"] != order["owner"]
            || receipt["delivery_run"] != order["delivery_run"]
            || receipt["evidence"] != order["result"]
            || receipt["outcome"] != order["outcome"]
            || receipt["acceptance"] != order["acceptance"]
            || receipt["integration_id"] != g["id"]
            || receipt["verification"] != g["verification"]
            || receipt["snapshot_id"] != g["snapshot_id"]
            || receipt["root"] != g["verification"]["root"]
        {
            return None;
        }
        let pin = sha256_hex(
            &json!([scope, board["version"], board["project_version"], receipt]).to_string(),
        );
        Some(Accepted {
            scope,
            pin,
            snapshot: receipt["snapshot_id"].as_str()?.into(),
            root: receipt["root"].as_str()?.into(),
            path: None,
        })
    }
}

impl App {
    fn local_trial(&self, client: &AdminClient) -> bool {
        client.uses_local_socket()
            && self.personal_home()
            && self.personal.secretary()
            && self.capability("personal.matters.v1")
            && self.personal.cursor.related_ready()
    }

    // Missing proof disables only T. Text and normal order navigation stay available.
    pub(super) async fn accepted_trial(
        &self,
        client: &AdminClient,
        tray: &Tray,
        board: &Value,
    ) -> Option<Accepted> {
        if !self.local_trial(client) {
            return None;
        }
        tray.trial_scope(&self.personal)?;
        let order = tray.promoted_order(board)?;
        let approval = client
            .work(
                board["project"].as_str()?,
                json!({
                    "action":"version.get", "revision":order["integration"]["promoted_revision"]
                }),
            )
            .await
            .ok()?;
        tray.accepted(&self.personal, board, &approval)
    }

    async fn recheck_trial(
        &mut self,
        client: &AdminClient,
        tray: &Tray,
        shown: &Accepted,
    ) -> Result<()> {
        if !self.local_trial(client)
            || tray.trial_scope(&self.personal).as_ref() != Some(&shown.scope)
        {
            return Err(STALE.into());
        }
        let fresh = self.tray_read(client, tray.detail_query()?).await?;
        if !tray.matches(&fresh) {
            return Err(STALE.into());
        }
        let project = shown.scope["target"]["project"].as_str().ok_or(STALE)?;
        let board = client.work(project, json!({"action":"list"})).await?;
        if self.accepted_trial(client, tray, &board).await.as_ref() != Some(shown)
            || !self.personal.cursor.related_ready()
        {
            return Err(STALE.into());
        }
        Ok(())
    }

    pub(super) async fn try_accepted(
        &mut self,
        client: &AdminClient,
        tray: &mut Tray,
    ) -> Result<()> {
        if !tray.offers_trial() {
            return Err(STALE.into());
        }
        let mut shown = tray.trial.take().ok_or(STALE)?;
        // On error or cancellation the old project text and path stay hidden.
        self.personal.tray = Some(tray.project_fallback(None));
        self.recheck_trial(client, tray, &shown).await?;
        let receipt = client.snapshots(shown.request()?).await?;
        self.recheck_trial(client, tray, &shown).await?;
        shown.apply(&receipt)?;
        tray.trial = Some(shown);
        tray.scroll = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> String {
        mint_random_hex(16).unwrap()
    }

    fn fixture() -> (App, Tray, Value, Value) {
        let (project, uid, order, leader, check, member, snapshot, root, result) =
            (id(), id(), id(), id(), id(), id(), id(), id(), id());
        let detail = json!({"view_epoch":id(),"snapshot_seq":9,"state":"accepted",
            "assignment_ref":id(),"revision":3,"operation_id":id(),"actions":["history","open_order"],
            "execution":{"phase":"accepted","order_version":6},
            "target":{"project":project,"instance":uid,"order_id":order,"order_version":6}});
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.room.status = json!({"capabilities":["personal.matters.v1"]});
        app.personal.peer = json!({"address":{"role":"secretary","identity":id()}});
        app.personal.session = json!(id());
        app.personal.cursor = crate::console::snapshot::Cursor::from_page(&detail).unwrap();
        let tray = Tray {
            detail,
            result: Some(result.clone()),
            ..Default::default()
        };
        let v = json!({"passed":true,"snapshot_id":snapshot,"root":root,"order_id":check,
                      "version":4,"owner":member,"run":id(),"checks":id(),"evidence":id()});
        let g = json!({"kind":"goal","state":"ready","id":id(),"revision":1,"promoted_revision":2,
                      "submission_version":5,"snapshot_id":snapshot,"verification":v,"check_id":check});
        let o = json!({"id":order,"version":6,"state":"ACCEPTED","owner":leader,"delivery_run":id(),
                       "result":result,"integration":g,"snapshot_id":id(),"outcome":id(),"acceptance":id()});
        let b = json!({"project":project,"instance":uid,"status":"active","enabled":true,"version":23,
            "project_version":{"revision":2,"snapshot_id":snapshot,"root":root,"local_only":true},
            "orders":[o,{"id":check,"parent":order,"state":"ACCEPTED","owner":member,
            "delivery_run":v["run"],"version":4,"acceptance":v["checks"],"result":v["evidence"]}]});
        let receipt = json!({"action":"version.promote","actor":"0","uid":uid,"version":23,
            "revision":2,"previous":{"revision":1},"approved_revision":2,"order_id":order,
            "order_version":5,"leader":leader,"delivery_run":o["delivery_run"],"evidence":result,
            "outcome":o["outcome"],"acceptance":o["acceptance"],"integration_id":g["id"],
            "snapshot_id":snapshot,"verification":v,"root":root,"local_only":true});
        (app, tray, b, receipt)
    }

    #[test]
    fn tray_trial_uses_original_promotion_even_after_a_newer_head() {
        let (app, tray, mut board, receipt) = fixture();
        let first = tray.accepted(&app.personal, &board, &receipt).unwrap();
        board["project_version"] = json!({"revision":3,"snapshot_id":id(),"root":id()});
        board["version"] = json!(25);
        let later = tray.accepted(&app.personal, &board, &receipt).unwrap();
        assert!(later != first);
        let request = later.request().unwrap();
        assert_eq!(request["action"], "restore");
        assert_eq!(request["project"], board["project"]);
        assert_eq!(
            request["expected"],
            json!({"instance":board["instance"],"root":receipt["root"]})
        );
        assert_eq!(request["id"], receipt["snapshot_id"]);
        assert_ne!(request["id"], board["orders"][0]["snapshot_id"]);
        assert_ne!(request["id"], board["project_version"]["snapshot_id"]);
        assert_ne!(
            request["request_id"],
            first.request().unwrap()["request_id"]
        );
        assert_eq!(request.as_object().unwrap().len(), 5);
        let mut other = receipt.clone();
        other["snapshot_id"] = board["project_version"]["snapshot_id"].clone();
        assert!(tray.accepted(&app.personal, &board, &other).is_none());
    }

    #[test]
    fn tray_trial_requires_the_exact_result_order_and_verification() {
        let (app, mut tray, board, receipt) = fixture();
        for p in [
            "/instance",
            "/project",
            "/project_version/root",
            "/project_version/snapshot_id",
            "/orders/0/state",
            "/orders/0/id",
            "/orders/0/version",
            "/orders/0/result",
            "/orders/0/delivery_run",
            "/orders/0/integration/promoted_revision",
            "/orders/0/integration/submission_version",
            "/orders/0/integration/verification/root",
            "/orders/0/integration/verification/passed",
            "/orders/0/integration/verification/snapshot_id",
            "/orders/0/integration/snapshot_id",
            "/orders/1/state",
            "/orders/1/parent",
            "/orders/1/delivery_run",
        ] {
            let mut changed = board.clone();
            *changed.pointer_mut(p).unwrap() = Value::Null;
            assert!(
                tray.accepted(&app.personal, &changed, &receipt).is_none(),
                "{p}"
            );
        }
        for p in [
            "/action",
            "/actor",
            "/uid",
            "/order_id",
            "/order_version",
            "/approved_revision",
            "/revision",
            "/snapshot_id",
            "/root",
            "/verification/root",
            "/verification/run",
            "/delivery_run",
            "/integration_id",
            "/evidence",
        ] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(p).unwrap() = json!(id());
            assert!(
                tray.accepted(&app.personal, &board, &changed).is_none(),
                "{p}"
            );
        }
        tray.result = Some(id());
        assert!(tray.accepted(&app.personal, &board, &receipt).is_none());
        tray.result = Some(tray.result_text(&board).unwrap());
        tray.detail["actions"] = json!(["inspect_run"]);
        assert!(tray.accepted(&app.personal, &board, &receipt).is_none());
    }

    #[test]
    fn tray_trial_fences_private_audience_device_and_assignment() {
        let (mut app, mut tray, board, receipt) = fixture();
        let shown = tray.accepted(&app.personal, &board, &receipt).unwrap();
        let local = AdminClient::connect_unix(id().into());
        let remote = AdminClient::connect_http("http://127.0.0.1", None).unwrap();
        assert!(app.local_trial(&local));
        assert!(!app.local_trial(&remote));
        for p in [
            "/target/instance",
            "/target/order_id",
            "/revision",
            "/assignment_ref",
            "/operation_id",
            "/execution/phase",
            "/view_epoch",
        ] {
            let mut other = tray.clone();
            *other.detail.pointer_mut(p).unwrap() = json!(id());
            assert!(other.accepted(&app.personal, &board, &receipt).as_ref() != Some(&shown));
        }
        app.personal.session = json!(id());
        assert!(tray.accepted(&app.personal, &board, &receipt).as_ref() != Some(&shown));
        app.personal.peer["address"]["identity"] = Value::Null;
        assert!(tray.accepted(&app.personal, &board, &receipt).is_none());
        app.personal.peer["address"]["identity"] = json!(id());
        app.personal.cursor.deadline = Some(1);
        assert!(!app.local_trial(&local));
        assert!(tray.accepted(&app.personal, &board, &receipt).is_none());
        tray.detail["state"] = json!("submitted");
        assert!(tray.promoted_order(&board).is_none());
    }

    #[test]
    fn tray_trial_key_shows_only_a_verified_local_path_and_esc_clears_it() {
        let (mut app, mut tray, board, receipt) = fixture();
        let mut offer = tray.accepted(&app.personal, &board, &receipt).unwrap();
        let path = format!("/{} {}/{}", id(), id(), id());
        let view = json!({"path":path,"id":offer.snapshot,"root":offer.root});
        for (key, bad) in [
            ("root", id()),
            ("id", id()),
            ("path", id()),
            ("path", format!("/{}\n{}", id(), id())),
            ("path", format!("/../{}", id())),
        ] {
            let mut changed = view.clone();
            changed[key] = json!(bad);
            assert!(offer.apply(&changed).is_err());
        }
        assert!(!tray.offers_trial());
        tray.trial = Some(offer);
        let before = tray.focus();
        app.personal.tray = Some(tray);
        let (op, command) = app.tray_key(KeyCode::Char('t').into()).unwrap();
        assert!(op == Op::Personal(Operation::Tray));
        assert_eq!(command, "trial");
        let t = app.personal.tray.as_mut().unwrap();
        t.trial.as_mut().unwrap().apply(&view).unwrap();
        assert_ne!(before, t.focus());
        assert_eq!(t.trial_folder(), Some(path.as_str()));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(128, 22)).unwrap();
        term.draw(|f| t.draw(f, "")).unwrap();
        let screen = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(screen.contains(&path));
        assert!(app.tray_key(KeyCode::Char('T').into()).is_none());
        app.tray_key(KeyCode::Esc.into());
        let t = app.personal.tray.unwrap();
        assert!(t.trial.is_none() && t.result.is_none());
    }
}
