//! A scope wake, even from another project, invalidates the entire view.
//! Keep a locator and a private path, never an old confirmation or action.
use super::*;

pub(in crate::console) struct Position {
    identity: String,
    session: String,
    project: String,
    order: String,
    fingerprint: String,
    path: Option<String>,
    scroll: u16,
}

impl Review {
    fn fingerprint(&self) -> String {
        sha256_hex(
            &json!([
                self.project,
                self.request,
                self.local,
                self.trial_root,
                self.body
            ])
            .to_string(),
        )
    }
}

impl Position {
    fn capture(app: &App) -> Option<Self> {
        let Dialog::Confirm(Op::Personal(Operation::AcceptReady), shown) = app.dialog.as_ref()?
        else {
            return None;
        };
        let t = &app.personal;
        let r = t.handoff.as_ref()?;
        if t.peer["address"]["role"] != "secretary"
            || t.identity().is_empty()
            || text(&t.session).is_empty()
            || r.trial_root.is_none()
            || r.request["action"] != "version.promote"
            || r.display_body() != *shown
        {
            return None;
        }
        Some(Self {
            identity: t.identity().into(),
            session: text(&t.session).into(),
            project: r.project.clone(),
            order: r.request["id"].as_str()?.into(),
            fingerprint: r.fingerprint(),
            path: r.trial_path.clone(),
            scroll: app.popup_scroll,
        })
    }

    fn restore(&self, thread: &Thread, board: &Value) -> Result<Review> {
        if !thread.cursor.related_ready()
            || thread.peer["address"]["role"] != "secretary"
            || self.identity != thread.identity()
            || thread.session != self.session
            || board["project"] != self.project
        {
            return Err(STALE.into());
        }
        let goal = items(&board["orders"])
            .iter()
            .find(|o| o["id"] == self.order)
            .ok_or(STALE)?;
        let mut review = Review::from_goal(board, goal, true).ok_or(STALE)?;
        if self.fingerprint != review.fingerprint() {
            return Err(STALE.into());
        }
        review.trial_path.clone_from(&self.path);
        Ok(review)
    }
}

impl App {
    pub(in crate::console::personal) fn suspend_handoff(&mut self, reload: bool) {
        // The mask owns the locator. Closing or replacing it drops the only
        // position, while a second wake can keep an open mask intact.
        match self.dialog {
            Some(Dialog::RecheckingHandoff(_)) => {
                if !self.personal_home() {
                    self.dialog = None;
                    return;
                }
                if reload {
                    return;
                }
            }
            Some(Dialog::Confirm(Op::Personal(Operation::AcceptReady), _)) => {
                let position = Position::capture(self);
                self.popup_scroll = 0;
                if !self.personal_home() {
                    self.dialog = None;
                    return;
                }
                if let Some(pos) = position.filter(|_| reload) {
                    self.dialog = Some(Dialog::RecheckingHandoff(Box::new(pos)));
                    return;
                }
            }
            _ => return,
        }
        self.dialog = Some(Dialog::Notice(
            tr(
                "Review expired · Reopen with F6",
                "验收页已失效，请按 F6 重新核对",
            )
            .into(),
        ));
    }

    // Fence the board read against a newer epoch, including a wake already
    // queued on the stream. A related read cannot unblock an old cursor.
    pub(super) async fn check_review_session(&mut self, client: &AdminClient) -> Result<()> {
        let to = &self.personal.peer["address"];
        let page = client
            .secretary(json!({"action":"personal.list","to":to}))
            .await?;
        Thread::check_page(&page, to)?;
        if to["role"] != "secretary"
            || page["session"] != self.personal.session
            || !self.personal.cursor.allows_related(&page)
            || page["view_until_ms"]
                .as_i64()
                .is_some_and(|d| d <= crate::console::snapshot::now())
        {
            self.personal_change(&page);
            return Err(STALE.into());
        }
        Ok(())
    }

    async fn reopen_handoff(&mut self) -> Result<Value> {
        let Some(Dialog::RecheckingHandoff(pos)) = &self.dialog else {
            return Err(STALE.into());
        };
        let client = options()?.connect_client().await?;
        if !client.uses_local_socket()
            || self.personal.identity() != pos.identity
            || self.personal.session != pos.session
        {
            return Err(STALE.into());
        }
        let board = client.work(&pos.project, json!({"action":"list"})).await?;
        self.check_review_session(&client).await?;
        Ok(board)
    }

    pub(in crate::console) async fn recheck_handoff(&mut self) -> Option<Result<Value>> {
        if !matches!(self.dialog, Some(Dialog::RecheckingHandoff(_))) {
            return None;
        }
        if !self.personal_home() {
            self.dialog = None;
            return None;
        }
        if !self.personal.cursor.related_ready() {
            return None;
        }
        Some(
            timeout(Duration::from_secs(2), self.reopen_handoff())
                .await
                .unwrap_or_else(|_| Err(STALE.into())),
        )
    }

    pub(in crate::console) fn finish_handoff_recheck(
        &mut self,
        board: Option<Result<Value>>,
        cancelled: bool,
    ) {
        let Some(Dialog::RecheckingHandoff(pos)) = &self.dialog else {
            return;
        };
        if cancelled || !self.personal_home() {
            self.dialog = None;
            return;
        }
        // A newer epoch seen by check_review_session blocks the cursor.
        // Leave the mask open for the next authorized full page.
        let Some(board) = board.filter(|_| self.personal.cursor.related_ready()) else {
            return;
        };
        let scroll = pos.scroll;
        match board.and_then(|board| pos.restore(&self.personal, &board)) {
            Ok(review) => {
                self.show_review(Operation::AcceptReady, review);
                self.popup_scroll = scroll;
            }
            _ => {
                self.dialog = Some(Dialog::Notice(
                    tr(
                        "Review changed · Reopen with F6",
                        "验收条件已变化，请按 F6 重新核对",
                    )
                    .into(),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::snapshot::Cursor;

    fn position(app: &App) -> &Position {
        let Some(Dialog::RecheckingHandoff(pos)) = &app.dialog else {
            panic!("expected pending recheck");
        };
        pos
    }

    fn setup(path: Option<String>) -> (App, Value, Value) {
        let (_, b) = trial::tests::pending();
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        let page = json!({"view_epoch":nonce().unwrap(),"snapshot_seq":3,"peer":{"address":{"role":"secretary","identity":nonce().unwrap()}},"session":nonce().unwrap()});
        app.personal.session = page["session"].clone();
        app.personal.peer = page["peer"].clone();
        app.personal.cursor = Cursor::from_page(&page).unwrap();
        let mut r = Review::from_goal(&b, &b["orders"][0], true).unwrap();
        r.trial_path = path;
        app.show_review(Operation::AcceptReady, r);
        (app, b, page)
    }

    #[test]
    fn handoff_resume_rebuilds_the_same_candidate_and_masks_the_local_path() {
        for path in [None, Some(format!("/{}", nonce().unwrap()))] {
            let (mut app, b, mut next) = setup(path.clone());
            let prior = app.personal.handoff.as_ref().unwrap().display_body();
            let focus = app.focus();
            for _ in 0..2 {
                next["view_epoch"] = json!(nonce().unwrap());
                app.personal_change(&next);
                assert!(app.personal.handoff.is_none());
                assert!(app.focus() != focus);
                assert!(matches!(app.dialog, Some(Dialog::RecheckingHandoff(_))));
                for key in ['Y', 'D', 'R', 'T'] {
                    assert!(app.key(KeyCode::Char(key).into()).is_none());
                }
                assert!(position(&app).restore(&app.personal, &b).is_err());
            }
            assert!(app.install_page(&next, false));
            app.finish_handoff_recheck(Some(Ok(b)), false);
            assert_eq!(app.personal.handoff.as_ref().unwrap().display_body(), prior);
            assert_eq!(app.trial_offer(), path.is_none());
            assert!(app.focus() == focus);
        }
    }

    #[test]
    fn handoff_resume_refuses_another_scope_session_or_receipt() {
        let (mut app, b, mut next) = setup(None);
        next["view_epoch"] = json!(nonce().unwrap());
        app.personal_change(&next);
        assert!(app.install_page(&next, false));
        let Some(Dialog::RecheckingHandoff(pos)) = app.dialog.take() else {
            unreachable!()
        };
        for field in [
            "/project",
            "/instance",
            "/version",
            "/orders/0/id",
            "/orders/0/version",
            "/orders/0/delivery_run",
            "/orders/0/result",
            "/orders/0/integration/id",
            "/orders/0/integration/snapshot_id",
            "/orders/0/integration/verification/root",
            "/orders/1/delivery_run",
            "/project_version/snapshot_id",
        ] {
            let mut altered = b.clone();
            *altered.pointer_mut(field).unwrap() = json!(nonce().unwrap());
            assert!(pos.restore(&app.personal, &altered).is_err(), "{field}");
        }
        app.personal.session = json!(nonce().unwrap());
        assert!(pos.restore(&app.personal, &b).is_err());
        app.personal.session = next["session"].clone();
        app.personal.peer["address"]["identity"] = json!(nonce().unwrap());
        assert!(pos.restore(&app.personal, &b).is_err());
        app.personal.peer = next["peer"].clone();
        app.personal.peer["address"]["role"] = json!("manager");
        assert!(pos.restore(&app.personal, &b).is_err());
    }

    #[tokio::test]
    async fn handoff_resume_respects_cancel_and_disconnect() {
        let (mut app, b, _) = setup(None);
        app.reset_personal_view(true);
        assert!(matches!(app.dialog, Some(Dialog::RecheckingHandoff(_))));
        app.key(KeyCode::Esc.into());
        app.reset_personal_view(true);
        assert!(app.recheck_handoff().await.is_none());
        app.finish_handoff_recheck(Some(Ok(b)), false);
        assert!(app.dialog.is_none() && app.personal.handoff.is_none());

        let (mut app, _, _) = setup(None);
        app.reset_personal_view(true);
        app.disconnect_personal_view();
        assert!(app.personal.handoff.is_none());
        assert!(matches!(app.dialog, Some(Dialog::Notice(_))));

        let (mut app, _, _) = setup(None);
        app.reset_personal_view(true);
        app.tab = Tab::Home;
        assert!(app.recheck_handoff().await.is_none());
        assert!(app.dialog.is_none());

        let (mut app, _, _) = setup(None);
        app.reset_personal_view(true);
        let note = nonce().unwrap();
        app.dialog = Some(Dialog::Notice(note.clone()));
        app.reset_personal_view(true);
        assert!(app.recheck_handoff().await.is_none());
        assert!(matches!(app.dialog, Some(Dialog::Notice(ref s)) if s == &note));
    }

    #[test]
    fn handoff_resume_keeps_mask_across_a_new_epoch_mid_read() {
        let path = Some(format!("/{}", nonce().unwrap()));
        let (mut app, board, mut next) = setup(path.clone());
        app.popup_scroll = 12;
        next["view_epoch"] = json!(nonce().unwrap());
        app.personal_change(&next);
        assert!(app.install_page(&next, false));
        next["view_epoch"] = json!(nonce().unwrap());
        app.personal_change(&next);
        app.finish_handoff_recheck(Some(Err(STALE.into())), false);
        assert!(!app.personal.cursor.related_ready());
        assert_eq!(position(&app).path, path);
        assert!(app.install_page(&next, false));
        app.finish_handoff_recheck(Some(Ok(board)), false);
        assert_eq!(app.personal.handoff.as_ref().unwrap().trial_path, path);
        assert_eq!(app.popup_scroll, 12);
    }

    #[test]
    fn handoff_resume_honors_esc_queued_before_a_focus_change() {
        for before_mask in [true, false] {
            let (mut app, board, mut next) = setup(None);
            let confirmation = app.focus();
            next["view_epoch"] = json!(nonce().unwrap());
            app.personal_change(&next);
            let mask = app.focus();
            assert!(confirmation != mask);
            assert!(app.install_page(&next, false));
            // A new page can restore a different panel or tray before
            // prepaint input is drained. Use a distinct focus in both cases.
            let previous = if before_mask {
                confirmation
            } else {
                app.personal.peer["address"]["identity"] = json!(nonce().unwrap());
                mask
            };
            assert!(previous != app.focus());
            let mut pending = std::collections::VecDeque::from([
                (previous.clone(), Event::Key(KeyCode::Esc.into())),
                (previous, Event::Key(KeyCode::Char('Y').into())),
            ]);
            let cancel = drain_prepaint_input(&mut app, &mut pending, || Ok(None)).unwrap();
            assert!(cancel && pending.is_empty());
            app.personal.peer = next["peer"].clone();
            app.finish_handoff_recheck(Some(Ok(board)), cancel);
            assert!(app.personal.handoff.is_none() && app.dialog.is_none());
        }
    }

    #[test]
    fn handoff_resume_drains_both_queues_before_restoring_a_confirmation() {
        let key = |c| Event::Key(KeyEvent::from(c));
        let escape = key(KeyCode::Esc);
        let yes = key(KeyCode::Char('Y'));
        let quit = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        for (queued, raw, cancel, exit) in [
            (yes.clone(), escape.clone(), true, false),
            (escape, yes.clone(), true, false),
            (yes.clone(), quit, true, true),
            (yes.clone(), yes.clone(), false, false),
        ] {
            let (mut app, board, mut next) = setup(None);
            next["view_epoch"] = json!(nonce().unwrap());
            app.personal_change(&next);
            assert!(app.install_page(&next, false));
            let mut pending = std::collections::VecDeque::from([(app.focus(), queued)]);
            let mut raw = [raw].into_iter();
            let cancelled =
                drain_prepaint_input(&mut app, &mut pending, || Ok(raw.next())).unwrap();
            assert_eq!(cancelled, cancel);
            assert_eq!(app.quit, exit);
            assert!(pending.is_empty() && raw.next().is_none());
            app.finish_handoff_recheck(Some(Ok(board)), cancelled);
            if cancel {
                assert!(app.dialog.is_none() && app.personal.handoff.is_none());
            } else {
                let mut repeat = KeyEvent::from(KeyCode::Char('Y'));
                repeat.kind = KeyEventKind::Repeat;
                assert!(app.key(repeat).is_none());
                assert!(matches!(
                    app.key(KeyCode::Char('Y').into()),
                    Some((Op::Personal(Operation::AcceptReady), _))
                ));
            }
        }
    }
}
