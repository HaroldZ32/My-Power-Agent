//! A scope wake, even from another project, invalidates the entire view.
//! Keep a locator and a private path, never an old confirmation or action.
use super::*;

pub(in crate::console::personal) struct Position {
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
        let old = self.personal.paused_handoff.take();
        let pending = matches!(
            self.dialog,
            Some(Dialog::Confirm(Op::Personal(Operation::AcceptReady), _))
        );
        if !self.personal_home() || (!pending && old.is_none()) {
            return;
        }
        if reload {
            self.personal.paused_handoff = old.or_else(|| Position::capture(self));
        }
        self.popup_scroll = 0;
        self.dialog = Some(Dialog::Notice(
            if self.personal.paused_handoff.is_some() {
                tr(
                    "Rechecking review · Esc to close",
                    "正在重新核对验收版本 · Esc 关闭",
                )
            } else {
                tr(
                    "Review expired · Reopen with F6",
                    "验收页已失效，请按 F6 重新核对",
                )
            }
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

    async fn reopen_handoff(&mut self, pos: &Position) -> Result<Review> {
        let client = options()?.connect_client().await?;
        if !client.uses_local_socket()
            || self.personal.identity() != pos.identity
            || self.personal.session != pos.session
        {
            return Err(STALE.into());
        }
        let board = client.work(&pos.project, json!({"action":"list"})).await?;
        self.check_review_session(&client).await?;
        pos.restore(&self.personal, &board)
    }

    pub(in crate::console::personal) async fn resume_handoff(&mut self) {
        if self.personal.paused_handoff.is_none() {
            return;
        }
        if !self.personal_home() || !matches!(self.dialog, Some(Dialog::Notice(_))) {
            self.personal.paused_handoff = None;
            return;
        }
        if !self.personal.cursor.related_ready() {
            return;
        }
        let Some(pos) = self.personal.paused_handoff.take() else {
            return;
        };
        match timeout(Duration::from_secs(2), self.reopen_handoff(&pos)).await {
            Ok(Ok(review)) => {
                self.show_review(Operation::AcceptReady, review);
                self.popup_scroll = pos.scroll;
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
                assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
                for key in ['Y', 'D', 'R', 'T'] {
                    assert!(app.key(KeyCode::Char(key).into()).is_none());
                }
                let pos = app.personal.paused_handoff.as_ref().unwrap();
                assert!(pos.restore(&app.personal, &b).is_err());
            }
            assert!(app.install_page(&next, false));
            let pos = app.personal.paused_handoff.take().unwrap();
            let r = pos.restore(&app.personal, &b).unwrap();
            assert_eq!(r.display_body(), prior);
            app.show_review(Operation::AcceptReady, r);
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
        let pos = app.personal.paused_handoff.take().unwrap();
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
        let (mut app, _, _) = setup(None);
        app.reset_personal_view(true);
        assert!(app.personal.paused_handoff.is_some());
        app.key(KeyCode::Esc.into());
        app.resume_handoff().await;
        assert!(app.dialog.is_none() && app.personal.paused_handoff.is_none());

        let (mut app, _, _) = setup(None);
        app.reset_personal_view(true);
        app.disconnect_personal_view();
        assert!(app.personal.handoff.is_none() && app.personal.paused_handoff.is_none());
        assert!(!matches!(app.dialog, Some(Dialog::Confirm(..))));
    }
}
