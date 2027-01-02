use super::*;
use crate::console::snapshot::{now, Cursor, Decision};

impl App {
    pub(in crate::console) fn reset_personal_view(&mut self, reload: bool) {
        self.reset_personal(reload, reload);
    }

    pub(in crate::console) fn disconnect_personal_view(&mut self) {
        // No automatic queue restart while disconnected. A suspended
        // position cannot display data or authorize a decision.
        self.reset_personal(false, true);
    }

    fn reset_personal(&mut self, reload: bool, keep_position: bool) {
        self.suspend_handoff(reload);
        let thread = &mut self.personal;
        thread.revision += 1;
        thread.cursor = Cursor::blocked(None);
        thread.outbox.suspend(reload);
        // A board write also rotates the home epoch. Keep only an opaque
        // lookup key. The receipt and new page must both pass live checks.
        thread.receipt_lookup = thread.issuance_key();
        thread.turns.clear();
        thread.pending.clear();
        thread.other_pending.clear();
        thread.activity.clear();
        thread.assignment_alerts.clear();
        thread.notices = Value::Null;
        thread.tray = thread.tray.take().and_then(|tray| {
            if keep_position && thread.secretary() {
                tray.suspend(thread.identity(), &thread.session)
            } else {
                None
            }
        });
        thread.has_activity = false;
        thread.live.clear();
        thread.reading = reading::Viewport::default();
        thread.next = None;
        let panel = thread.panel.take();
        if !reload {
            thread.question_draft = None;
        } else if let Some(panel) = panel {
            thread.question_draft = requests::QuestionDraft::capture(panel, &thread.session);
        }
        thread.shown.clear();
        thread.session = Value::Null;
        thread.model = Value::Null;
        thread.binding = None;
        thread.transfer_review = None;
        thread.control_id = None;
        thread.handoff = None;
        thread.peer = json!({"address":thread.peer["address"]});
        thread.unavailable = "personal_view_expired".into();
        if self.personal_home() {
            self.composer.menu = None;
            if matches!(
                self.dialog,
                Some(Dialog::Confirm(Op::Personal(_), _) | Dialog::Receipt(_))
            ) {
                self.dialog = None;
            }
            self.pointer.reset();
        }
    }

    pub(in crate::console) fn personal_change(&mut self, event: &Value) {
        match self.personal.cursor.changed(event) {
            Decision::Read => self.personal.outbox.invalidate(),
            Decision::Reset => {
                self.reset_personal_view(true);
                // A hint may fence older responses, never grant display
                // access. Only the new full list unblocks the view.
                self.personal.cursor = Cursor::blocked(Some(event));
            }
            _ => {}
        }
    }

    pub(in crate::console) fn expire_personal_view(&mut self) {
        if self.personal.cursor.expired() {
            self.reset_personal_view(true);
        }
    }

    pub(in crate::console) fn personal_deadline(&self) -> Option<Duration> {
        self.personal
            .cursor
            .deadline
            .map(|end| Duration::from_millis(end.saturating_sub(now()).max(0) as u64))
    }

    pub(super) fn install_page(&mut self, page: &Value, older: bool) -> bool {
        match self.personal.cursor.page(page, older) {
            Decision::Apply => {
                // A connected host changes order_attempts without rotating
                // the authorization epoch. Re-read the open list or detail
                // after a newer full page, never on history or stale replies.
                if !older
                    && self.personal.tray.as_ref().is_some_and(|tray| {
                        !tray.refreshing() && tray.checks.is_empty() && tray.result.is_none()
                    })
                {
                    let thread = &mut self.personal;
                    thread.tray = thread
                        .tray
                        .take()
                        .and_then(|tray| tray.suspend(thread.identity(), &thread.session));
                }
                if !older
                    && self.personal.peer["address"]["role"] == "leader"
                    && self.personal.peer["address"] != page["peer"]["address"]
                {
                    self.personal.outbox.suspend(false);
                    self.personal.change_contact(page, &mut self.composer.draft);
                }
                self.personal.set_page(page, older);
                true
            }
            Decision::Ignore => false,
            Decision::Read => {
                self.personal.outbox.invalidate();
                false
            }
            Decision::Reset => {
                self.reset_personal_view(true);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(epoch: &str, seq: u64) -> Value {
        json!({"ok": true,"view_epoch":epoch, "snapshot_seq":seq,
            "peer":{"address":{"identity":"p","role":"secretary","id":"7"}},
            "items":[{"seq":1,"status":"done","request_id":"r"}],
            "pending":[{"id":"q","revision":seq,"state":"pending"}]})
    }

    #[test]
    fn order_answer_refresh_only_restores_the_same_authorized_question() {
        let mut prior = page("a", 1);
        prior["pending"] = json!([]);
        prior["session"] = json!(mint_random_hex(8).unwrap());
        let opts = json!({"choices":[mint_random_hex(8).unwrap(),mint_random_hex(8).unwrap()],
            "multiple":true,"recommended":1});
        let review = json!({"instance":"i","order_id":"o","order_version":3,
            "question_id":"q","revision":3,"asked_by":"8381","review_id":mint_random_hex(8).unwrap()});
        let receipt = json!({"kind":"root_question","status":"current","project":"delta",
            "instance":"i","order_id":"o","version":3,"object":"q","revision":3,
            "owner":"8381","question":mint_random_hex(8).unwrap(),"options":opts,"answer_review":review});
        prior["items"][0]["source"] = json!("order_result");
        prior["items"][0]["to"] = prior["peer"]["address"].clone();
        prior["items"][0]["order_receipt"] = receipt.clone();
        for change in [
            "sibling",
            "identity",
            "replacement",
            "withheld",
            "session",
            "typing",
            "disconnect",
        ] {
            let mut app = App {
                tab: Tab::Conversation,
                ..Default::default()
            };
            assert!(app.install_page(&prior, false));
            let mut p =
                requests::Panel::reviewed_order(&json!("r"), &receipt, &json!("p")).unwrap();
            assert_eq!(p.request["requester"]["id"], review["asked_by"]);
            assert_eq!(p.request["choices"], opts["choices"]);
            assert_eq!(p.request["recommended"], opts["recommended"]);
            p.selection = Some(1);
            p.picked.insert(1);
            let draft = mint_random_hex(8).unwrap();
            let mut editor = Editor::default();
            editor.multiline(&draft);
            p.custom = Some(editor);
            app.personal.panel = Some(p);
            // This panel belongs to the order event, never chat.pending.
            app.sync_personal_panel(false);
            assert!(app.personal.panel.is_some());
            app.personal_change(&page("b", 1));
            assert!(app.personal.panel.is_none() && app.personal.turns.is_empty());
            let mut current = prior.clone();
            current["view_epoch"] = json!("b");
            current["snapshot_seq"] = json!(2);
            match change {
                "identity" => current["peer"]["address"]["identity"] = json!("other"),
                "replacement" => {
                    current["items"][0]["order_receipt"]["answer_review"]["review_id"] =
                        json!(mint_random_hex(8).unwrap())
                }
                "withheld" => {
                    current["items"][0]["order_receipt"] = json!({"status":"unavailable"})
                }
                "session" => current["session"] = json!(mint_random_hex(8).unwrap()),
                "disconnect" => app.disconnect_personal_view(),
                _ => {}
            }
            assert!(app.install_page(&current, false));
            app.sync_personal_panel(change == "typing");
            assert!(app.personal.question_draft.is_none());
            if change == "sibling" {
                let panel = app.personal.panel.unwrap();
                assert_eq!(panel.selection, Some(1));
                assert!(panel.picked.contains(&1));
                assert_eq!(panel.custom.unwrap().text, draft);
                assert_eq!(panel.request["review"], review);
            } else {
                assert!(app.personal.panel.is_none(), "{change}");
            }
        }
    }

    #[test]
    fn service_order_wins_over_request_order_and_history_cannot_move_the_floor() {
        let mut cursor = Cursor::default();
        assert_eq!(cursor.page(&page("a", 2), false), Decision::Apply);
        assert_eq!(cursor.page(&page("a", 1), false), Decision::Ignore);
        assert_eq!(cursor.page(&page("a", 2), false), Decision::Ignore);
        assert_eq!(cursor.page(&page("a", 10), true), Decision::Apply);
        assert_eq!(cursor.page(&page("a", 3), false), Decision::Apply);
        assert!(cursor.receipt(&page("a", 6)));
        assert_eq!(cursor.page(&page("a", 5), false), Decision::Read);
        assert_eq!(cursor.changed(&page("a", 8)), Decision::Read);
        assert_eq!(cursor.page(&page("a", 7), false), Decision::Read);
        assert_eq!(cursor.page(&page("a", 9), false), Decision::Apply);
        assert!(!cursor.receipt(&page("a", 5)));
        assert_eq!(cursor.changed(&page("a", 8)), Decision::Ignore);
        let mut conflict = page("a", 9);
        conflict["pending"] = json!([]);
        assert_eq!(cursor.page(&conflict, false), Decision::Reset);
    }

    #[test]
    fn unmarked_and_mixed_snapshots_fail_closed_until_a_fresh_list() {
        let mut c = Cursor::default();
        assert_eq!(c.page(&json!({"items":[]}), false), Decision::Apply);
        assert_eq!(c.changed(&json!({})), Decision::Reset);
        let mut c = Cursor::default();
        assert_eq!(c.page(&page("a", 1), true), Decision::Ignore);
        assert_eq!(c.page(&page("a", 2), false), Decision::Apply);
        assert_eq!(c.page(&page("b", 3), true), Decision::Reset);
        assert_eq!(c.page(&json!({"items":[]}), false), Decision::Reset);
        assert_eq!(c.page(&page("a", 0), false), Decision::Reset);
        assert_eq!(c.changed(&json!({"reset":true})), Decision::Reset);
        assert!(!c.receipt(&page("b", 90)));
    }

    #[test]
    fn changing_an_appointment_preserves_but_never_inherits_a_private_draft() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        let mut a = page("a", 1);
        a["peer"]["address"]["term"] = json!("one");
        let mut b = page("b", 1);
        b["peer"]["address"]["term"] = json!("two");
        assert!(app.install_page(&a, false));
        let draft = mint_random_hex(12).unwrap();
        app.composer.draft.editor.multiline(&draft);
        let switch = |app: &mut App, page: &Value| {
            app.personal
                .switch(page, &page["peer"]["address"], &mut app.composer.draft)
        };
        switch(&mut app, &b).unwrap();
        assert!(app.composer.draft.editor.text.is_empty());
        let other = mint_random_hex(12).unwrap();
        app.composer.draft.editor.multiline(&other);
        switch(&mut app, &a).unwrap();
        assert_eq!(app.composer.draft.editor.text, draft);
        let mut expired = b.clone();
        expired["view_until_ms"] = json!(1);
        assert!(switch(&mut app, &expired).is_err());
        assert_eq!(app.composer.draft.editor.text, draft);
        assert_eq!(app.personal.peer, a["peer"]);
        switch(&mut app, &b).unwrap();
        assert_eq!(app.composer.draft.editor.text, other);
        assert_eq!(app.personal.peer, b["peer"]);
    }

    #[tokio::test]
    async fn a_failed_or_misaddressed_refresh_erases_protected_content() {
        for key in ["ok", "peer"] {
            let mut app = App {
                tab: Tab::Conversation,
                ..Default::default()
            };
            let good = page("a", 1);
            assert!(app.install_page(&good, false));
            app.sync_personal_panel(false);
            let mut bad = page("a", 2);
            bad[key] = if key == "peer" {
                json!({"address":{"identity":"other","role":"secretary"}})
            } else {
                json!(false)
            };
            let event = outbox::Event::Page(
                app.personal.revision,
                good["peer"]["address"].clone(),
                Ok(bad),
            );
            assert!(app.outbox_event(event, &mut outbox::Jobs::new()).is_err());
            assert!(app.personal.panel.is_none() && app.personal.turns.is_empty());
            assert_eq!(app.personal.peer["address"], good["peer"]["address"]);
        }
    }

    #[tokio::test]
    async fn reauthorization_clears_old_cards_and_fences_late_replies_without_losing_the_draft() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        let mut jobs = outbox::Jobs::new();
        let prior = page("previous", 89);
        assert!(app.install_page(&prior, false));
        let revision = app.personal.revision;
        app.sync_personal_panel(false);
        assert!(app.personal.panel.is_some());
        let draft = mint_random_hex(12).unwrap();
        app.composer.draft.editor.multiline(&draft);
        app.personal_change(&page("next", 1));
        assert!(app.personal.turns.is_empty() && app.personal.pending.is_empty());
        assert!(app.personal.panel.is_none());
        assert!(app.personal.model.is_null());
        assert!(!app.personal.cursor.receipt(&prior));
        let current = page("next", 2);
        assert!(app.install_page(&current, false));
        app.outbox_event(
            outbox::Event::Page(
                revision,
                prior["peer"]["address"].clone(),
                Ok(page("previous", 90)),
            ),
            &mut jobs,
        )
        .unwrap();
        assert_eq!(app.personal.pending, items(&current["pending"]));
        assert_eq!(app.composer.draft.editor.text, draft);
        app.personal.cursor.deadline = Some(now() - 1);
        app.expire_personal_view();
        assert!(app.personal.turns.is_empty() && app.personal.pending.is_empty());
        assert_eq!(app.composer.draft.editor.text, draft);
    }
}
