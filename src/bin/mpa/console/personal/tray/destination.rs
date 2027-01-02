//! Project evidence is read only after the user opens a verified project
//! destination. The home lookup supplies no permission for a project action.
use super::*;

pub(super) fn checks(board: &Value, target: &Value) -> Result<Vec<Value>> {
    if !target["instance"].is_string()
        || !target["order_id"].is_string()
        || !target["order_version"].is_u64()
        || board["project"] != target["project"]
        || board["instance"] != target["instance"]
        || !board["version"].is_u64()
    {
        return Err(STALE.into());
    }
    let root = &target["order_id"];
    let orders = items(&board["orders"]);
    if !orders.iter().any(|o| {
        o["id"] == *root && o["parent"].is_null() && o["version"] == target["order_version"]
    }) {
        return Err(STALE.into());
    }
    let mut rows = Vec::new();
    for o in orders
        .iter()
        .filter(|o| (o["id"] == *root || o["parent"] == *root) && o["reconciliation"].is_string())
    {
        if !o["id"].is_string()
            || !o["run"].is_null()
            || !matches!(o["state"].as_str(), Some("WAITING" | "CANCELLED"))
        {
            return Err(STALE.into());
        }
        rows.push(json!({"project":board["project"],"instance":board["instance"],"version":board["version"],
            "id":o["id"],"owner":o["owner"],"run":o["reconciliation"],"outcome":o["outcome"],"note":o["note"],
            "state":o["state"],"allowed":o["state"]=="WAITING" && board["status"]=="active" && board["enabled"]==true}));
    }
    Ok(rows)
}

impl Tray {
    // The home receipt alone does not keep an expanded project view
    // authorized. Leave only the receipt on a failed/aborted second read.
    pub(super) fn project_fallback(&self, live: Option<&[Value]>) -> Self {
        let mut next = self.clone();
        if self.note.is_some() && live.is_some_and(|rows| next.refresh_check(rows).is_ok()) {
            return next;
        }
        next.install_detail(self.detail.clone(), "detail");
        next
    }

    pub(super) fn result_text(&self, board: &Value) -> Result<String> {
        let target = &self.detail["target"];
        if !self.has_result() || !checks(board, target)?.is_empty() {
            return Err(STALE.into());
        }
        let state = if self.detail["state"] == "submitted" {
            "SUBMITTED"
        } else {
            "ACCEPTED"
        };
        let order = items(&board["orders"])
            .iter()
            .find(|o| {
                o["id"] == target["order_id"]
                    && o["parent"].is_null()
                    && o["version"] == target["order_version"]
                    && o["state"] == state
            })
            .ok_or(STALE)?;
        Ok(order["result"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(STALE)?
            .to_owned())
    }

    fn prepare_check(&mut self, live: &[Value]) -> Result<()> {
        self.refresh_check(live)?;
        let pinned = self.checks.get(self.checking).ok_or(STALE)?;
        let note = self.note.as_ref().ok_or(STALE)?.text.trim();
        if note.is_empty() || note.len() > 2048 {
            return Err(tr(
                "Explain the check in 1–2048 bytes",
                "请填写核查依据，最多 2048 字节",
            )
            .into());
        }
        self.confirm = Some(
            json!({"action":"run.reconcile","request_id":mint_random_hex(16).map_err(|e|e.to_string())?,
           "version":pinned["version"],"expected_instance":pinned["instance"],"id":pinned["id"],
           "run":pinned["run"],"no_effect":true,"note":note}),
        );
        Ok(())
    }
}

impl App {
    fn back_to_secretary(&mut self, tray: &Tray) {
        self.personal.tray = None;
        // personal.send has no assignment selector. Keep the reference out
        // of the user's draft and any message sent to a model.
        self.notice = if let Some((reference, revision)) = tray.revisable_brief() {
            format!(
                "{} {} v{} · {}",
                tr("Assignment", "交办"),
                view::visible(reference).replace('\n', " "),
                revision,
                tr("No changes made", "尚未修订"),
            )
        } else {
            tr("Returned to chat · no change", "已返回对话，交办未变更").into()
        };
    }

    async fn open_tray_request(&mut self, client: &AdminClient, tray: &Tray) -> Result<()> {
        let selected = tray.pending();
        let id = selected["id"].as_str().ok_or(STALE)?;
        let r = self
            .tray_read(client, json!({"action":"personal.request","id":id}))
            .await?;
        if r["id"] != id
            || r["requester"]["identity"] != self.personal.identity()
            || r["revision"] != selected["revision"]
            || r["assignment_ref"] != tray.detail["assignment_ref"]
            || r["assignment_revision"] != tray.detail["revision"]
            || !matches!(r["state"].as_str(), Some("pending" | "deferred"))
        {
            return Err(STALE.into());
        }
        self.personal.tray = None;
        self.personal.shown.insert(id.to_owned());
        self.personal.panel = Some(requests::Panel::new(r));
        Ok(())
    }

    pub(super) async fn tray_destination(
        &mut self,
        client: &AdminClient,
        tray: &mut Tray,
        command: &str,
    ) -> Result<bool> {
        if command == "pending"
            || command == "go" && tray.result.is_none() && tray.pending().is_object()
        {
            self.open_tray_request(client, tray).await?;
            return Ok(true);
        }
        let target = &tray.detail["target"];
        if !target.is_object() {
            self.back_to_secretary(tray);
            return Ok(true);
        }
        if tray.result.is_some() || !tray.checks.is_empty() {
            self.personal.tray = Some(tray.project_fallback(None));
        }
        let project = target["project"].as_str().ok_or(STALE)?;
        let board = client.work(project, json!({"action":"list"})).await?;
        if command == "result"
            || (command == "go"
                && tray.has_result()
                && tray.result.is_none()
                && tray.detail["state"] == "submitted")
        {
            tray.result = Some(tray.result_text(&board)?);
            tray.trial = self.accepted_trial(client, tray, &board).await;
            if !self.personal.cursor.related_ready() {
                return Err(STALE.into());
            }
            tray.scroll = 0;
            return Ok(false);
        }
        if let Some(prior) = &tray.result {
            if &tray.result_text(&board)? != prior {
                return Err(STALE.into());
            }
        }
        let live = checks(&board, target)?;
        if tray.note.is_some() {
            self.personal.tray = Some(tray.project_fallback(Some(&live)));
        }
        if command == "preview" {
            tray.prepare_check(&live)?;
            return Ok(false);
        }
        if command == "confirm" {
            let picked = tray.checks.get(tray.checking).ok_or(STALE)?;
            let req = tray.confirm.as_ref().ok_or(STALE)?;
            if !live.contains(picked)
                || picked["allowed"] != true
                || req["id"] != picked["id"]
                || req["run"] != picked["run"]
                || req["version"] != picked["version"]
                || req["expected_instance"] != picked["instance"]
            {
                return Err(STALE.into());
            }
            let reply = client.work(project, req.clone()).await?;
            if reply["state"] != "READY" || reply["id"] != req["id"] || reply["run"] != req["run"] {
                return Err(STALE.into());
            }
            self.personal.tray = None;
            self.personal.outbox.invalidate();
            self.notice = tr("Check saved · order ready", "核查已记录，工单已就绪").into();
            return Ok(true);
        }
        if items(&tray.detail["actions"]).contains(&json!("inspect_run")) {
            if live.is_empty() {
                return Err(STALE.into());
            }
            tray.checks = live;
            tray.checking = 0;
            tray.scroll = 0;
            return Ok(false);
        }
        if !live.is_empty() {
            return Err(STALE.into());
        }
        self.personal.tray = None;
        if tray.detail["state"] == "submitted" {
            let mut scope = target.clone();
            scope["kind"] = json!("review");
            scope["id"] = target["order_id"].clone();
            self.review_ready(client, &scope.to_string()).await?;
        } else {
            let req = json!({"view":"activity","project":project,"instance":target["instance"],
                "kind":"order","id":target["order_id"],"order_version":target["order_version"]});
            self.project_decisions(client, &req.to_string()).await?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn opaque() -> String {
        mint_random_hex(12).unwrap()
    }
    fn target() -> Value {
        json!({"project":"delta","instance":opaque(),"order_id":opaque(),"order_version":5})
    }
    fn detail(target: &Value) -> Value {
        json!({"assignment_ref":opaque(),"revision":3,"operation_id":opaque(),"summary":opaque(),
            "item":1,"project":"delta","execution":{"phase":"reconcile","order_version":5},"state":"reconcile",
            "lane":"decision","handler":"human","actions":["history","inspect_run"],"target":target,"pending":[],
            "notices":{"items":[{"notice_id":opaque(),"kind":"root_reconcile","created_ms":42}]},
            "history":{"revisions":[{"revision":3,"kind":"revise","created_ms":33}]}})
    }

    fn scope_issue() -> Value {
        json!({"assignment_ref":opaque(),"revision":3,"operation_id":opaque(),"summary":opaque(),
            "item":1,"project":"delta","state":"blocked","reason":"invalid_write_scope",
            "lane":"decision","handler":"human","actions":["history","revise"],"pending":[]})
    }

    #[test]
    fn tray_revise_brief_explains_recovery_and_preserves_the_draft() {
        fn compact(s: &str) -> String {
            s.chars().filter(|c| !c.is_whitespace()).collect()
        }
        let render = |t: &mut Tray| {
            let mut term = Terminal::new(TestBackend::new(156, 24)).unwrap();
            term.draw(|f| t.draw(f, "")).unwrap();
            compact(
                &term
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>(),
            )
        };
        let row = scope_issue();
        let mut tray = Tray {
            page: json!({"items":[row],"counts":{"decision":1,"active":0,"review":0,"closed":0}}),
            ..Default::default()
        };
        let list = render(&mut tray);
        assert!(list.contains(&compact(tr(
            "Confirm which files may change",
            "需确认文件写入范围"
        ))));
        assert!(!list.contains(&compact(tr("Queued for manager", "等待总经理受理"))));
        tray.detail = row.clone();
        let details = render(&mut tray);
        for phrase in [
            tr("No order issued", "尚未派工"),
            tr("revise this assignment", "修订原交办"),
            tr(
                "A text reply needs no file changes",
                "只需文字答复时，无需写文件",
            ),
            tr("which project files", "项目内允许改动"),
            tr("Return to secretary chat", "返回秘书对话"),
            text(&row["assignment_ref"]),
        ] {
            assert!(details.contains(&compact(phrase)), "{phrase}");
        }
        assert!(!details.contains("invalid_write_scope"));
        let mut long = tray.clone();
        long.detail["reason"] = json!("assignment_outcome_too_long");
        assert!(long.revisable_brief().is_some());
        let details = render(&mut long);
        for phrase in [
            tr("Shorten the brief", "需精简交办内容"),
            tr("goal and constraints", "目标和约束"),
            "4096",
            tr("keeping every requirement", "保留全部要求和限制"),
            tr("Return to secretary chat", "返回秘书对话"),
        ] {
            assert!(details.contains(&compact(phrase)), "{phrase}");
        }
        assert!(!details.contains(&compact(tr("file changes", "写文件"))));
        let mut app = home();
        let draft = opaque();
        app.composer.draft.editor.insert(&draft);
        app.personal.tray = Some(tray.clone());
        let (op, command) = app.key(KeyCode::Enter.into()).unwrap();
        assert!(op == Op::Personal(Operation::Tray));
        assert_eq!(command, "go");
        app.back_to_secretary(&tray);
        assert!(app.personal.tray.is_none());
        assert!(app.notice.contains(text(&row["assignment_ref"])));
        assert!(app.notice.contains("v3"));
        assert_eq!(app.composer.draft.editor.text, draft);
        let request = app.personal.outgoing(&draft, &[]).unwrap();
        assert_eq!(request["text"], draft);
        assert!(!request.to_string().contains(text(&row["assignment_ref"])));
    }

    #[test]
    fn tray_revise_brief_rechecks_changes_and_excludes_issued_work() {
        let tray = Tray {
            detail: scope_issue(),
            ..Default::default()
        };
        assert!(tray.revisable_brief().is_some());
        for (key, value) in [
            ("actions", json!(["history"])),
            ("reason", json!("manager_offline")),
            ("pending", json!([{"id":opaque(),"revision":1}])),
            ("state", json!("issued")),
            ("target", target()),
            ("execution", json!({"phase":"running"})),
            ("revision", Value::Null),
            ("assignment_ref", Value::Null),
        ] {
            let mut stale = tray.clone();
            stale.detail[key] = value;
            assert!(!tray.matches(&stale.detail), "{key}");
            assert!(stale.revisable_brief().is_none(), "{key}");
        }
    }

    #[test]
    fn tray_focus_changes_when_a_notice_request_or_version_is_replaced_in_place() {
        let t = target();
        let mut tray = Tray {
            detail: detail(&t),
            ..Default::default()
        };
        tray.detail["pending"] = json!([{"id":opaque(),"revision":1}]);
        tray.detail["notices"] = json!({"items":[{"notice_id":opaque()}]});
        let initial = tray.focus();
        for pointer in [
            "/revision",
            "/operation_id",
            "/target/order_version",
            "/target/instance",
            "/target/order_id",
            "/pending/0/id",
            "/pending/0/revision",
            "/notices/items/0/notice_id",
        ] {
            let mut fresh = tray.clone();
            *fresh.detail.pointer_mut(pointer).unwrap() = json!(opaque());
            assert_ne!(initial, fresh.focus(), "{pointer}");
        }
    }

    #[test]
    fn tray_errors_are_visible_in_place_and_never_leave_a_hidden_dialog() {
        let mut app = home();
        app.personal.tray = Some(Tray {
            detail: detail(&target()),
            note: Some(Editor::default()),
            confirm: Some(json!({"run":opaque()})),
            ..Default::default()
        });
        let error = opaque();
        app.operation_failed(error.clone());
        let tray = app.personal.tray.as_ref().unwrap();
        assert!(tray.confirm.is_none() && tray.note.is_some() && app.dialog.is_none());
        let mut terminal = ratatui::Terminal::new(TestBackend::new(90, 26)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let symbols = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(symbols.contains(&error));
        app.key(KeyCode::F(7).into());
        assert!(app.personal.tray.is_none() && app.dialog.is_none());
    }

    #[test]
    fn tray_never_uses_a_different_instance_root_or_run_for_a_check() {
        let t = target();
        let child = opaque();
        let run = opaque();
        let mut board = json!({"project":"delta","instance":t["instance"],"version":42,"enabled":true,
            "status":"active","orders":[{"id":t["order_id"],"version":5,"state":"WAITING"},
            {"id":child,"parent":t["order_id"],"state":"WAITING","reconciliation":run},
            {"id":opaque(),"parent":opaque(),"state":"WAITING","reconciliation":opaque()}]});
        let live = checks(&board, &t).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0]["id"], child);
        let mut tray = Tray {
            detail: detail(&t),
            checks: live.clone(),
            note: Some(Editor::default()),
            ..Tray::default()
        };
        assert!(tray.prepare_check(&live).is_err());
        tray.paste(&opaque());
        let mut wrong = t.clone();
        wrong["instance"] = json!(opaque());
        assert!(checks(&board, &wrong).is_err());
        wrong = t.clone();
        wrong["order_version"] = json!(6);
        assert!(checks(&board, &wrong).is_err());
        let mut changed = board.clone();
        changed["orders"][1]["reconciliation"] = json!(opaque());
        assert!(tray.prepare_check(&checks(&changed, &t).unwrap()).is_err());
        changed = board.clone();
        changed["version"] = json!(43);
        assert!(tray.confirm.is_none());
        tray.prepare_check(&live).unwrap();
        assert_eq!(tray.confirm.as_ref().unwrap()["version"], 42);
        let prior = tray.confirm.take().unwrap();
        let allowed = tray.project_fallback(Some(&live));
        assert!(allowed.note.is_some() && allowed.confirm.is_none());
        for fallback in [
            tray.project_fallback(None),
            tray.project_fallback(Some(&[])),
        ] {
            assert!(fallback.note.is_none() && fallback.checks.is_empty());
            assert_eq!(fallback.detail, tray.detail);
        }
        tray.prepare_check(&checks(&changed, &t).unwrap()).unwrap();
        let req = tray.confirm.unwrap();
        assert_ne!(req["request_id"], prior["request_id"]);
        assert_eq!(req["note"], prior["note"]);
        assert_eq!(req["id"], child);
        assert_eq!(req["run"], run);
        assert_eq!(req["version"], 43);
        assert_eq!(req["expected_instance"], t["instance"]);
        assert_eq!(req["no_effect"], true);
        board["orders"][1]["state"] = json!("CANCELLED");
        assert_eq!(checks(&board, &t).unwrap()[0]["allowed"], false);
    }

    fn home() -> App {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.room.status = json!({"capabilities":["personal.chat.v1","personal.dispatch.v2","personal.matters.v1"]});
        app.personal.model = json!({"harness":"pi","model":"fixture"});
        app.personal.cursor = crate::console::snapshot::Cursor::from_page(
            &json!({"view_epoch":"e","snapshot_seq":8}),
        )
        .unwrap();
        app
    }

    #[test]
    fn tray_requires_an_advertised_home_interface() {
        let mut app = home();
        app.room.status = json!({"capabilities":["personal.chat.v1","personal.dispatch.v2"]});
        assert!(app.home_actions().is_none());
        assert!(app.key(KeyCode::F(7).into()).is_none());
        assert!(app.personal.tray.is_none());
    }

    #[test]
    fn tray_quiet_assignments_keeps_unread_and_manual_review_without_home_alerts() {
        let render = |app: &mut App| {
            let mut term = Terminal::new(TestBackend::new(168, 28)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            term.backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let mut app = home();
        let manager = opaque();
        let project = opaque();
        let notices = json!({"items":[{"notice_id":opaque(),"kind":"root_reconcile"}]});
        let page = json!({"view_epoch":"e","snapshot_seq":9,"session":opaque(),"items":[],
            "peer":{"address":{"role":"secretary","identity":opaque()}},
            "assignment_alerts":[{"manager":manager,"notice_id":opaque(),"reason":"manager_offline"}],
            "assignment_notices":notices});
        assert!(app.install_page(&page, false));
        app.personal.ready = std::sync::Arc::new(vec![json!({
            "kind":"review","count":1,"project":project,"instance":opaque()})]);
        let active = app.home_actions().unwrap();
        assert!(active.contains(&project) && active.contains(tr("unread", "条未读")));
        assert!(render(&mut app).contains(&manager));

        app.quiet_assignments = true;
        let muted = app.home_actions().unwrap();
        assert!(muted.contains("F7") && !muted.contains(&project));
        assert!(!muted.contains(tr("unread", "条未读")));
        assert!(!render(&mut app).contains(&manager));
        assert!(matches!(
            app.key(KeyCode::F(7).into()),
            Some((Op::Personal(Operation::Tray), _))
        ));
        assert!(matches!(
            app.key(KeyCode::F(6).into()),
            Some((Op::Personal(Operation::Ready), _))
        ));
        assert_eq!(app.personal.notices, notices);
        let linked = app.new_link_view();
        assert!(linked.quiet_assignments && linked.personal.notices.is_null());
        assert!(linked.personal.assignment_alerts.is_empty() && linked.personal.ready.is_empty());

        app.quiet_assignments = false;
        assert_eq!(app.home_actions().unwrap(), active);
        assert_eq!(app.personal.notices, notices);
        assert!(render(&mut app).contains(&manager));
        app.quiet_assignments = true;
        app.reset_personal_view(false);
        app.quiet_assignments = false;
        assert!(app.home_alerts().is_empty() && app.personal.notices.is_null());
        assert!(!render(&mut app).contains(&manager));
    }

    #[test]
    fn tray_back_keeps_the_detail_and_anchor_until_the_list_arrives() {
        let mut app = home();
        let row = detail(&target());
        app.personal.tray = Some(Tray {
            page: json!({"items":[detail(&target())]}),
            detail: row.clone(),
            ..Default::default()
        });
        let focus = app.focus();
        let (_, command) = app.key(KeyCode::Esc.into()).unwrap();
        assert_eq!(command, "reload");
        assert!(focus == app.focus());
        let t = app.personal.tray.as_mut().unwrap();
        assert_eq!(t.chosen(), &row);
        t.page = json!({"items":[row]});
        t.reset_detail();
        assert!(focus != app.focus());
    }

    #[tokio::test]
    async fn tray_empty_list_tail_reloads_first_page_even_if_focus_returns_to_the_same_row() {
        let mut app = home();
        let row = detail(&target());
        let cursor = opaque();
        app.personal.tray = Some(Tray {
            page: json!({"items":[row],"cursor":cursor}),
            ..Default::default()
        });
        let before = app.focus();
        let (op, command) = app.key(KeyCode::PageDown.into()).unwrap();
        assert!(op == Op::Personal(Operation::Tray));
        assert_eq!(command, "next");
        let tray = app.personal.tray.as_mut().unwrap();
        let mut queries = Vec::new();
        let mut replies = [json!({"items":[]}), json!({"items":[row]})].into_iter();
        tray.load_list(&command, async |req| {
            queries.push(req);
            Ok(replies.next().unwrap())
        })
        .await
        .unwrap();
        assert_eq!(
            queries,
            [
                json!({"action":"personal.matters","lane":"decision","after":cursor}),
                json!({"action":"personal.matters","lane":"decision"})
            ]
        );
        assert!(tray.after.is_empty() && tray.page["cursor"].is_null());
        assert_eq!(tray.chosen(), &row);
        assert!(before == app.focus());
    }

    #[tokio::test]
    async fn tray_empty_notice_tail_reloads_first_page_even_when_assignment_changed() {
        for changed in [false, true] {
            let mut app = home();
            let cursor = opaque();
            let mut first = detail(&target());
            let mut current = first.clone();
            current["notices"]["cursor"] = json!(cursor);
            app.personal.tray = Some(Tray {
                detail: current,
                painted: true,
                ..Default::default()
            });
            let before = app.focus();
            let (op, command) = app.key(KeyCode::Right.into()).unwrap();
            assert!(op == Op::Personal(Operation::Tray));
            assert_eq!(command, "more_notices");
            let tray = app.personal.tray.as_mut().unwrap();
            if changed {
                first["execution"]["phase"] = json!(opaque());
                first["notices"]["items"][0]["notice_id"] = json!(opaque());
            }
            let mut empty = first.clone();
            empty["notices"]["items"] = json!([]);
            assert_eq!(tray.matches(&empty), !changed);
            let query = tray.detail_query().unwrap();
            let mut tail = query.clone();
            tail["notice_after"] = json!(cursor);
            let mut queries = Vec::new();
            let mut replies = [empty, first.clone()].into_iter();
            tray.load_detail(&command, async |req| {
                queries.push(req);
                Ok(replies.next().unwrap())
            })
            .await
            .unwrap();
            assert_eq!(queries, [tail, query]);
            assert_eq!(tray.notice(), &first["notices"]["items"][0]);
            assert!(!tray.painted && tray.notice()["read_ms"].is_null());
            assert_eq!(before == app.focus(), !changed);
        }
    }

    #[test]
    fn tray_lease_expiry_changes_the_input_focus_before_the_next_draw() {
        let mut app = home();
        app.personal.tray = Some(Tray {
            detail: detail(&target()),
            ..Default::default()
        });
        let focus = app.focus();
        app.personal.cursor.deadline = Some(1);
        app.expire_personal_view();
        assert!(app.focus() != focus);
        assert!(app
            .personal
            .tray
            .as_ref()
            .is_none_or(|t| t.detail.is_null()));
    }

    #[test]
    fn tray_is_explicit_preserves_the_editor_and_never_acks_unpainted_content() {
        let mut app = home();
        let draft = opaque();
        app.composer.draft.editor.insert(&draft);
        assert!(matches!(
            app.key(KeyCode::F(7).into()),
            Some((Op::Personal(Operation::Tray), _))
        ));
        let row = detail(&target());
        app.personal.tray = Some(Tray {
            page: json!({"items":[row],"counts":{"decision":1,"active":0,"review":0,"closed":0}}),
            ..Tray::default()
        });
        let tray = app.personal.tray.as_mut().unwrap();
        assert!(tray.detail_query().is_ok());
        tray.detail = row.clone();
        let mut changed = row.clone();
        changed["target"]["order_version"] = json!(6);
        assert!(!tray.matches(&changed));
        assert!(tray.matches(&row));
        for (w, h, visible) in [
            (22, 9, false),
            (32, 12, true),
            (116, 38, true),
            (17, 8, false),
        ] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let tray = app.personal.tray.as_ref().unwrap();
            assert_eq!(tray.painted, visible);
            assert!(tray.notice()["read_ms"].is_null());
        }
        app.paste(&opaque());
        assert!(app.key(KeyCode::F(7).into()).is_none());
        assert!(app.personal.tray.is_none());
        assert_eq!(app.composer.draft.editor.text, draft);
    }

    #[test]
    fn tray_follows_same_epoch_updates_without_rolling_back_or_interrupting_a_note() {
        let mut app = home();
        let peer = json!({"address":{"role":"secretary","identity":opaque()}});
        let session = opaque();
        let page = |seq: u64| json!({"view_epoch":"e","snapshot_seq":seq,"peer":peer,"session":session,"items":[]});
        assert!(app.install_page(&page(9), false));
        let d = detail(&target());
        app.personal.tray = Some(Tray {
            detail: d.clone(),
            ..Default::default()
        });
        app.personal_change(&page(12));
        assert!(!app.install_page(&page(11), false));
        assert!(app.install_page(&page(15), true));
        assert_eq!(app.personal.tray.as_ref().unwrap().detail, d);
        assert!(app.install_page(&page(12), false));
        let stale = app.personal.tray.as_ref().unwrap();
        assert!(stale.refreshing() && stale.detail.is_null());
        app.personal.tray = Some(Tray {
            detail: d,
            checks: vec![json!({"run":opaque()})],
            note: Some(Editor::default()),
            ..Default::default()
        });
        assert!(app.install_page(&page(13), false));
        assert!(app.personal.tray.as_ref().unwrap().note.is_some());
    }

    #[test]
    fn tray_selects_the_current_manager_alert_then_distinct_older_notices() {
        let mut d = detail(&target());
        d["target"] = Value::Null;
        let old = opaque();
        d["notices"] = json!({"items":[{"notice_id":old}]});
        d["alert"] = json!({"kind":"manager_attention","notice_id":opaque(),
            "assignment_ref":d["assignment_ref"],"operation_id":d["operation_id"],"revision":d["revision"]});
        let mut app = home();
        app.personal.tray = Some(Tray {
            detail: d.clone(),
            ..Tray::default()
        });
        let t = app.personal.tray.as_mut().unwrap();
        assert_eq!(t.notice_count(), 2);
        assert_eq!(t.notice(), &d["alert"]);
        let mut ack = d["alert"].clone();
        ack["displayed_ms"] = json!(12);
        t.apply_ack(&ack).unwrap();
        app.key(KeyCode::Right.into());
        let t = app.personal.tray.as_mut().unwrap();
        assert_eq!(t.notice()["notice_id"], old);
        assert!(t
            .ack_request("displayed")
            .unwrap()
            .get("operation_id")
            .is_none());
        t.apply_ack(&json!({"notice_id":old,"displayed_ms":24}))
            .unwrap();
        assert_eq!(t.notice()["displayed_ms"], 24);
        app.key(KeyCode::Left.into());
        assert_eq!(app.personal.tray.unwrap().notice()["displayed_ms"], 12);
    }

    #[test]
    fn tray_acknowledges_only_the_visible_manager_occurrence_and_revision() {
        let mut row = detail(&target());
        row["notices"] = json!({"items":[]});
        row["target"] = Value::Null;
        row["alert"] = json!({"assignment_ref":row["assignment_ref"],"revision":row["revision"],
            "operation_id":row["operation_id"],"kind":"manager_offline","notice_id":opaque(),
            "created_ms":123,"reason":"manager_offline"});
        let mut app = home();
        app.personal.tray = Some(Tray {
            detail: row.clone(),
            ..Tray::default()
        });
        let mut term = Terminal::new(TestBackend::new(96, 29)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let tray = app.personal.tray.as_mut().unwrap();
        assert!(tray.painted);
        let ack = tray.ack_request("displayed").unwrap();
        for k in ["assignment_ref", "operation_id", "revision", "notice_id"] {
            assert_eq!(ack[k], row["alert"][k]);
        }
        let mut reply = row["alert"].clone();
        reply["displayed_ms"] = json!(210);
        let mut stale = reply.clone();
        stale["revision"] = json!(2);
        assert!(tray.apply_ack(&stale).is_err());
        assert!(tray.notice()["displayed_ms"].is_null());
        tray.apply_ack(&reply).unwrap();
        assert!(tray.matches(&row));
        assert_eq!(tray.notice()["displayed_ms"], 210);
        assert!(tray.notice()["read_ms"].is_null());
        let mut read = reply.clone();
        read["read_ms"] = json!(240);
        tray.apply_ack(&read).unwrap();
        tray.apply_ack(&reply).unwrap();
        assert_eq!(tray.notice()["read_ms"], 240);
        row["alert"]["notice_id"] = json!(opaque());
        assert!(!tray.matches(&row));
        tray.detail["revision"] = json!(4);
        assert!(tray.ack_request("displayed").is_err());
    }

    #[test]
    fn tray_related_reads_never_roll_back_the_conversation_or_survive_scope_loss() {
        let mut app = home();
        let doc = |e: &str, n: u64| json!({"view_epoch":e,"snapshot_seq":n});
        assert!(!app.personal.cursor.allows_related(&doc("e", 7)));
        assert!(app.personal.cursor.allows_related(&doc("e", 13)));
        assert!(app.personal.cursor.allows_related(&doc("e", 9)));
        assert!(!app.personal.cursor.allows_related(&doc("other", 88)));
        app.personal.tray = Some(Tray {
            detail: detail(&target()),
            ..Tray::default()
        });
        app.personal.notices = json!({"items":[opaque()]});
        app.personal_change(&doc("other", 1));
        assert!(app.personal.tray.is_none() && app.personal.notices.is_null());
        assert!(!app.personal.cursor.allows_related(&doc("other", 2)));
    }
}
