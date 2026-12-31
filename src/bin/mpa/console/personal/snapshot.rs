//! One cursor for the currently authorized local conversation. Switching
//! addresses drops the old view. An epoch is opaque, never a sortable ID.
use super::*;

#[derive(Default)]
pub(super) struct Cursor {
    epoch: Option<String>,
    floor: u64,
    displayed: Option<(u64, String)>,
    legacy: bool,
    blocked: bool,
    deadline: Option<i64>,
}

#[derive(PartialEq, Debug)]
enum Decision {
    Apply,
    Ignore,
    Read,
    Reset,
}

fn stamp(value: &Value) -> Option<(&str, u64)> {
    let epoch = value["view_epoch"].as_str().filter(|v| !v.is_empty())?;
    let seq = value["snapshot_seq"].as_u64().filter(|v| *v > 0)?;
    Some((epoch, seq))
}

fn unmarked(value: &Value) -> bool {
    value.get("view_epoch").is_none() && value.get("snapshot_seq").is_none()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Cursor {
    pub(super) fn from_page(page: &Value) -> Result<Self> {
        let mut cursor = Self::default();
        if cursor.page(page, false) != Decision::Apply {
            return Err("personal_view_expired".into());
        }
        Ok(cursor)
    }

    fn page(&mut self, value: &Value, older: bool) -> Decision {
        let deadline = value["view_until_ms"].as_i64();
        if deadline.is_some_and(|end| end <= now()) {
            return Decision::Reset;
        }
        let Some((epoch, seq)) = stamp(value) else {
            if !unmarked(value) || self.epoch.is_some() || (older && !self.legacy) {
                return Decision::Reset;
            }
            self.legacy = true;
            self.blocked = false;
            return Decision::Apply;
        };
        if self.legacy || self.epoch.as_deref().is_some_and(|e| e != epoch) {
            return Decision::Reset;
        }
        if older {
            // A history fetch cannot establish a session, move the
            // current cursor, or provide a replacement approval list.
            return if self.displayed.is_some() && seq >= self.floor {
                Decision::Apply
            } else {
                Decision::Ignore
            };
        }
        if let Some((shown, digest)) = &self.displayed {
            if *shown == seq {
                return if sha256_hex(&value.to_string()) == *digest {
                    Decision::Ignore
                } else {
                    Decision::Reset
                };
            }
        }
        if seq < self.floor {
            return if self
                .displayed
                .as_ref()
                .is_some_and(|(seen, _)| *seen >= self.floor)
            {
                Decision::Ignore
            } else {
                Decision::Read
            };
        }
        self.epoch = Some(epoch.into());
        self.displayed = Some((seq, sha256_hex(&value.to_string())));
        self.floor = seq;
        self.blocked = false;
        self.deadline = deadline;
        Decision::Apply
    }

    fn changed(&mut self, event: &Value) -> Decision {
        if event["reset"] == true {
            return Decision::Reset;
        }
        let Some((epoch, seq)) = stamp(event) else {
            return if self.legacy || !unmarked(event) {
                Decision::Reset
            } else {
                Decision::Read
            };
        };
        if self.epoch.as_deref() != Some(epoch) {
            return Decision::Reset;
        }
        if seq <= self.floor && event["refresh"] != true {
            return Decision::Ignore;
        }
        self.floor = self.floor.max(seq);
        Decision::Read
    }

    // A receipt can settle a durable outbox entry even after navigation.
    // Only a full authorized read may establish a new display context.
    pub(super) fn receipt(&mut self, item: &Value) -> bool {
        if self.blocked || self.expired() {
            return false;
        }
        let Some((epoch, seq)) = stamp(item) else {
            return self.epoch.is_none() && unmarked(item);
        };
        if self.epoch.as_deref() != Some(epoch) {
            return false;
        }
        self.floor = self.floor.max(seq);
        self.displayed.as_ref().is_some_and(|(n, _)| seq > *n)
    }

    pub(super) fn ordered(&self) -> bool {
        self.epoch.is_some()
    }

    pub(super) fn expired(&self) -> bool {
        self.deadline.is_some_and(|d| d <= now())
    }
}

impl App {
    pub(in crate::console) fn reset_personal_view(&mut self, reload: bool) {
        let thread = &mut self.personal;
        thread.revision += 1;
        thread.cursor = Cursor {
            blocked: true,
            ..Default::default()
        };
        thread.outbox.suspend(reload);
        // A board write also rotates the home epoch. Keep only an opaque
        // lookup key. The receipt and new page must both pass live checks.
        thread.receipt_lookup = thread.issuance_key();
        thread.turns.clear();
        thread.pending.clear();
        thread.other_pending.clear();
        thread.activity.clear();
        thread.assignment_alerts.clear();
        thread.has_activity = false;
        thread.live.clear();
        thread.reading = reading::Viewport::default();
        thread.next = None;
        thread.panel = None;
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
                if let Some((epoch, seq)) = stamp(event) {
                    self.personal.cursor.epoch = Some(epoch.to_owned());
                    self.personal.cursor.floor = seq;
                }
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
