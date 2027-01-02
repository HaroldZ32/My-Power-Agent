//! A home epoch rotates on legitimate project writes as well as revocation.
//! Keep only lookup keys and a local draft until the new audience is known.
use super::*;

#[derive(Clone)]
pub(super) struct Position {
    identity: String,
    session: String,
    query: Option<Value>,
    expanded: bool,
    lane: usize,
    after: Vec<String>,
    notice: Value,
    request: Value,
    root: Value,
    run: Option<Value>,
    note: Option<Editor>,
    result: bool,
    scroll: u16,
}

fn root(target: &Value) -> Value {
    json!([
        target["instance"],
        target["order_id"],
        target["order_version"]
    ])
}

fn run(row: &Value) -> Value {
    json!([row["instance"], row["id"], row["run"]])
}

fn request(row: &Value) -> Value {
    json!([row["id"], row["revision"]])
}

impl Tray {
    fn restore_selection(&mut self, notice: &Value, pending: &Value) {
        self.notice_index = items(&self.detail["notices"]["items"])
            .iter()
            .position(|n| n["notice_id"] == *notice)
            .map(|i| i + usize::from(self.manager_alert()))
            .unwrap_or_default();
        self.request_index = items(&self.detail["pending"])
            .iter()
            .position(|r| request(r) == *pending)
            .unwrap_or_default();
    }

    pub(super) fn install_detail(&mut self, fresh: Value, command: &str) {
        let same = self.matches(&fresh);
        let selected = request(self.pending());
        let notice = self.notice()["notice_id"].clone();
        let scroll = self.scroll;
        self.reset_detail();
        self.detail = fresh;
        if same {
            self.restore_selection(&notice, &selected);
            if command == "more_notices" {
                if !items(&self.detail["notices"]["items"]).is_empty() {
                    self.notice_index = usize::from(self.manager_alert());
                }
                self.scroll = scroll;
            }
        }
    }

    // When an unrelated detail changed, keep the user's note only on
    // the same, still actionable Run. Discard the old preview either way.
    pub(super) async fn update_stale_detail(&mut self, client: &AdminClient, fresh: Value) {
        let same = ["assignment_ref", "operation_id", "revision", "target"]
            .iter()
            .all(|k| self.detail[*k] == fresh[*k]);
        let active =
            same && self.note.is_some() && items(&fresh["actions"]).contains(&json!("inspect_run"));
        let board = match fresh["target"]["project"].as_str() {
            Some(project) if active => client.work(project, json!({"action":"list"})).await.ok(),
            _ => None,
        };
        self.replace_checked_detail(fresh, board.as_ref());
    }

    fn replace_checked_detail(&mut self, fresh: Value, board: Option<&Value>) {
        // Always commit the fresh home response, even if project access
        // disappeared between the two reads. No stale evidence may survive.
        let live = board.and_then(|b| destination::checks(b, &fresh["target"]).ok());
        if live.is_some_and(|rows| self.refresh_check(&rows).is_ok()) {
            let notice = self.notice()["notice_id"].clone();
            let selected = request(self.pending());
            self.detail = fresh;
            self.restore_selection(&notice, &selected);
            self.painted = false;
        } else {
            self.install_detail(fresh, "detail");
        }
    }

    pub(super) fn refresh_check(&mut self, live: &[Value]) -> Result<()> {
        self.confirm = None;
        let old = self.checks.get(self.checking).ok_or(STALE)?;
        let index = live
            .iter()
            .position(|r| old["allowed"] == true && r["allowed"] == true && run(r) == run(old))
            .ok_or(STALE)?;
        self.checks = live.to_vec();
        self.checking = index;
        Ok(())
    }

    pub fn refreshing(&self) -> bool {
        self.paused.is_some()
    }

    pub(in crate::console::personal) fn suspend(
        self,
        identity: &str,
        session: &Value,
    ) -> Option<Self> {
        if self.refreshing() {
            return Some(self);
        }
        let session = session.as_str().filter(|s| !s.is_empty())?;
        if identity.is_empty() {
            return None;
        }
        let position = Position {
            identity: identity.into(),
            session: session.into(),
            query: self.detail_query().ok(),
            expanded: self.detail.is_object(),
            lane: self.lane,
            notice: self.notice()["notice_id"].clone(),
            request: request(self.pending()),
            root: root(&self.detail["target"]),
            run: self.checks.get(self.checking).map(run),
            note: self.note,
            after: self.after,
            result: self.result.is_some(),
            scroll: self.scroll,
        };
        Some(Tray {
            paused: Some(position),
            ..Default::default()
        })
    }
}

impl Position {
    fn audience(&self, thread: &Thread) -> bool {
        thread.secretary() && self.identity == thread.identity() && self.session == thread.session
    }

    fn restore_project(&self, tray: &mut Tray, board: &Value) {
        if self.root != root(&tray.detail["target"]) {
            return;
        }
        if self.result {
            tray.result = tray.result_text(board).ok();
            if tray.result.is_some() {
                tray.scroll = self.scroll;
            }
        } else if let Some(key) = &self.run {
            if !items(&tray.detail["actions"]).contains(&json!("inspect_run")) {
                return;
            }
            let Ok(checks) = destination::checks(board, &tray.detail["target"]) else {
                return;
            };
            if let Some(i) = checks.iter().position(|r| run(r) == *key) {
                if checks[i]["allowed"] == true {
                    tray.note = self.note.clone();
                }
                tray.checks = checks;
                tray.checking = i;
                tray.scroll = self.scroll;
            }
        }
    }
}

impl App {
    async fn reopen_tray(&mut self, pos: Position) -> Result<Tray> {
        let client = options()?.connect_client().await?;
        let mut tray = Tray {
            lane: pos.lane,
            ..Default::default()
        };
        let detail = match &pos.query {
            Some(q) => self.tray_read(&client, q.clone()).await.ok().filter(|d| {
                ["assignment_ref", "operation_id", "revision"]
                    .iter()
                    .all(|k| d[*k] == q[*k])
            }),
            None => None,
        };
        if let Some(d) = &detail {
            tray.lane = LANES
                .iter()
                .position(|name| d["lane"] == *name)
                .ok_or(STALE)?;
            tray.detail = d.clone(); // selection anchor only, cleared by load_list
            if tray.lane == pos.lane {
                tray.after.clone_from(&pos.after);
            }
        }
        let mut read = async |req| self.tray_read(&client, req).await;
        if tray.load_list("reload", &mut read).await.is_err() {
            tray.load_list("first", read).await?;
        }
        if let Some(d) = detail.filter(|_| pos.expanded) {
            tray.detail = d;
            tray.restore_selection(&pos.notice, &pos.request);
            if pos.result || pos.run.is_some() {
                if let Some(project) = tray.detail["target"]["project"].as_str() {
                    if let Ok(board) = client.work(project, json!({"action":"list"})).await {
                        pos.restore_project(&mut tray, &board);
                        if tray.result.is_some() {
                            tray.trial = self.accepted_trial(&client, &tray, &board).await;
                        }
                    }
                }
            } else {
                tray.scroll = pos.scroll;
            }
        }
        Ok(tray)
    }

    pub(in crate::console) async fn resume_tray(&mut self) {
        self.resume_handoff().await;
        self.resume_tray_with(Self::reopen_tray).await;
    }

    async fn resume_tray_with(
        &mut self,
        reopen: impl AsyncFnOnce(&mut Self, Position) -> Result<Tray>,
    ) {
        let Some(pos) = self.personal.tray.as_ref().and_then(|t| t.paused.as_ref()) else {
            return;
        };
        if !self.personal.cursor.related_ready() {
            return;
        }
        if !self.personal_home()
            || !self.capability("personal.matters.v1")
            || !pos.audience(&self.personal)
        {
            self.personal.tray = None;
            return;
        }
        // Leave the mask and local draft in place until all reads finish.
        let pos = pos.clone();
        let restored = tokio::time::timeout(Duration::from_secs(2), reopen(self, pos)).await;
        if !self.personal.cursor.related_ready() {
            return;
        }
        match restored {
            Ok(Ok(t)) => self.personal.tray = Some(t),
            _ => {
                self.personal.tray = None;
                self.notice = tr("Reopen assignments with F7", "请用 F7 重新查看交办").into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque() -> String {
        mint_random_hex(12).unwrap()
    }

    #[test]
    fn tray_suspension_hides_contents_and_requires_same_human_session() {
        let id = opaque();
        let mut t = Thread {
            peer: json!({"address":{"role":"secretary","identity":id}}),
            session: json!(opaque()),
            ..Default::default()
        };
        let tray = Tray {
            detail: json!({"assignment_ref":opaque(), "revision":3, "operation_id":opaque(),"summary":opaque()}),
            result: Some(opaque()),
            painted: true,
            confirm: Some(json!({"id":opaque()})),
            ..Default::default()
        };
        let query = tray.detail_query().unwrap();
        let hidden = tray
            .suspend(t.identity(), &t.session)
            .unwrap()
            .suspend(t.identity(), &Value::Null)
            .unwrap();
        assert!(!hidden.painted && hidden.result.is_none() && hidden.confirm.is_none());
        assert!(hidden.detail.is_null() && hidden.page.is_null());
        let pos = hidden.paused.unwrap();
        assert_eq!(pos.query.as_ref(), Some(&query));
        assert!(pos.audience(&t));
        t.peer["address"]["identity"] = json!(opaque());
        assert!(!pos.audience(&t));
        t.peer["address"]["identity"] = json!(id);
        t.session = json!(opaque());
        assert!(!pos.audience(&t));
    }

    #[tokio::test]
    async fn tray_resume_keeps_the_mask_and_draft_across_expiry_or_epoch_rotation() {
        for rotated in [false, true] {
            let mut app = App {
                tab: Tab::Conversation,
                ..Default::default()
            };
            app.room.status = json!({"capabilities":["personal.matters.v1"]});
            let id = opaque();
            let session = opaque();
            let mut page = json!({"view_epoch":opaque(),"snapshot_seq":1,"session":session,
                "peer":{"address":{"role":"secretary","identity":id}},
                "items":[{"seq":1,"request_id":opaque()}]});
            assert!(app.install_page(&page, false));
            assert!(!app.personal.turns.is_empty());
            let draft = opaque();
            let mut note = Editor::default();
            note.insert(&draft);
            app.personal.tray = Tray {
                detail: json!({"assignment_ref":opaque(),"revision":1,"operation_id":opaque()}),
                note: Some(note),
                confirm: Some(json!({"run":opaque()})),
                ..Default::default()
            }
            .suspend(&id, &page["session"]);
            let epoch = opaque();
            app.resume_tray_with(async |app, _| {
                if rotated {
                    let changed = json!({"view_epoch":epoch,"snapshot_seq":1});
                    assert!(app.accept_tray_page(changed).is_err());
                    return Err(STALE.into());
                }
                app.personal.cursor.deadline = Some(1);
                Ok(Tray {
                    result: Some(opaque()),
                    ..Default::default()
                })
            })
            .await;
            app.expire_personal_view();
            assert!(app.personal.turns.is_empty() && app.notice.is_empty());
            let hidden = app.personal.tray.as_ref().unwrap();
            assert!(hidden.detail.is_null() && hidden.confirm.is_none() && hidden.result.is_none());
            let pos = hidden.paused.as_ref().unwrap();
            assert_eq!(pos.note.as_ref().unwrap().text, draft);
            assert!(pos.query.is_some());
            assert!(!app.personal.cursor.related_ready());

            page["view_epoch"] = json!(epoch);
            page["snapshot_seq"] = json!(2);
            if rotated {
                page["session"] = json!(opaque());
            }
            assert!(app.install_page(&page, false));
            app.resume_tray_with(async |_, pos| {
                assert!(!rotated);
                assert_eq!(pos.note.unwrap().text, draft);
                Ok(Tray::default())
            })
            .await;
            assert_eq!(app.personal.tray.is_none(), rotated);
            assert!(!app.personal.tray.as_ref().is_some_and(Tray::refreshing));
        }
    }

    #[test]
    fn tray_disconnect_keeps_only_lookup_and_draft_until_authorized_reconnect() {
        let mut app = App::default();
        app.personal.peer = json!({"address":{"role":"secretary","identity":opaque()}});
        app.personal.session = json!(opaque());
        let draft = opaque();
        let mut note = Editor::default();
        note.insert(&draft);
        app.personal.tray = Some(Tray {
            detail: json!({"assignment_ref":opaque(),"revision":1,"operation_id":opaque()}),
            result: Some(opaque()),
            note: Some(note),
            confirm: Some(json!({"run":opaque()})),
            ..Default::default()
        });
        app.disconnect_views();
        app.disconnect_views();
        let hidden = app.personal.tray.as_ref().unwrap();
        assert!(hidden.confirm.is_none() && hidden.result.is_none() && hidden.detail.is_null());
        let pos = hidden.paused.as_ref().unwrap();
        assert!(pos.query.is_some());
        assert_eq!(pos.note.as_ref().unwrap().text, draft);
        assert!(matches!(
            app.key(KeyCode::Char('r').into()),
            Some((Op::Refresh, _))
        ));
        app.invalidate_views(None);
        assert!(app.personal.tray.is_none());
    }

    #[test]
    fn tray_stale_check_reselects_the_notice_and_erases_project_data_on_read_failure() {
        let target =
            json!({"project":opaque(),"instance":opaque(),"order_id":opaque(),"order_version":4});
        let board = json!({"project":target["project"],"instance":target["instance"],"enabled":true,
            "status":"active","version":8,"orders":[{"id":target["order_id"],"version":4,
            "state":"WAITING","reconciliation":opaque()}]});
        let history = opaque();
        let notice = json!({"kind":"manager_attention","notice_id":opaque(),
            "assignment_ref":opaque(),"operation_id":opaque(),"revision":3});
        let mut detail = json!({"assignment_ref":notice["assignment_ref"],"operation_id":notice["operation_id"],
            "revision":3,"target":target,"alert":notice,"actions":["inspect_run"],
            "notices":{"items":[{"notice_id":history}]}});
        let mut t = Tray {
            detail: detail.clone(),
            notice_index: 1,
            painted: true,
            checks: destination::checks(&board, &target).unwrap(),
            note: Some(Editor::default()),
            confirm: Some(json!({})),
            ..Default::default()
        };
        detail["alert"] = Value::Null;
        t.replace_checked_detail(detail.clone(), Some(&board));
        assert_eq!(t.notice()["notice_id"], history);
        assert!(t.note.is_some() && t.confirm.is_none() && !t.painted);
        t.confirm = Some(json!({}));
        detail["execution"] = json!({"phase":opaque()});
        t.replace_checked_detail(detail.clone(), None);
        assert_eq!(t.detail, detail);
        assert!(t.checks.is_empty() && t.confirm.is_none() && t.note.is_none());
    }

    #[test]
    fn tray_restores_draft_only_for_the_same_unknown_run_never_the_confirm() {
        let run = opaque();
        let target =
            json!({"instance":opaque(),"project":opaque(),"order_id":opaque(),"order_version":4});
        let mut board = json!({"instance":target["instance"],"project":target["project"],"enabled":true,"status":"active",
            "version":10,"orders":[{"id":target["order_id"],"version":4,"state":"WAITING","reconciliation":run}]});
        let detail = json!({"target":target, "state":"reconcile", "actions":["inspect_run"]});
        let tray = Tray {
            detail: detail.clone(),
            checks: destination::checks(&board, &target).unwrap(),
            note: Some(Editor::default()),
            confirm: Some(json!({"run":run})),
            ..Default::default()
        };
        let pos = tray
            .suspend(&opaque(), &json!(opaque()))
            .unwrap()
            .paused
            .unwrap();
        let read = |b: &Value| {
            let mut fresh = Tray {
                detail: detail.clone(),
                ..Default::default()
            };
            pos.restore_project(&mut fresh, b);
            assert!(fresh.confirm.is_none());
            fresh
        };
        board["version"] = json!(11);
        assert!(read(&board).note.is_some());
        board["enabled"] = json!(false);
        assert!(read(&board).note.is_none());
        board["enabled"] = json!(true);
        board["orders"][0]["reconciliation"] = json!(opaque());
        assert!(read(&board).checks.is_empty());
    }

    #[test]
    fn tray_delivery_requires_current_project_instance_result_state_and_version() {
        let target =
            json!({"instance":opaque(),"project":opaque(),"order_id":opaque(),"order_version":5});
        let result = opaque();
        let mut board = json!({"project":target["project"],"instance":target["instance"],"version":8,
            "orders":[{"id":target["order_id"],"state":"SUBMITTED","version":5,"result":result}]});
        let mut tray = Tray {
            detail: json!({"target":target,"state":"submitted","actions":[]}),
            ..Default::default()
        };
        assert_eq!(tray.result_text(&board).unwrap(), result);
        for (key, value) in [
            ("version", json!(6)),
            ("parent", json!(opaque())),
            ("state", json!("CANCELLED")),
            ("reconciliation", json!(opaque())),
            ("result", Value::Null),
        ] {
            let mut stale = board.clone();
            stale["orders"][0][key] = value;
            assert!(tray.result_text(&stale).is_err());
        }
        tray.detail["state"] = json!("accepted");
        assert!(tray.result_text(&board).is_err());
        board["orders"][0]["state"] = json!("ACCEPTED");
        assert_eq!(tray.result_text(&board).unwrap(), result);
        board["instance"] = json!(opaque());
        assert!(tray.result_text(&board).is_err());
    }
}
