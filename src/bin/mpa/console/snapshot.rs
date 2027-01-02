//! One cursor for the currently authorized local conversation. Switching
//! addresses drops the old view. An epoch is opaque, never a sortable ID.
use super::*;

#[derive(Clone, Default)]
pub(super) struct Cursor {
    epoch: Option<String>,
    floor: u64,
    displayed: Option<(u64, String)>,
    legacy: bool,
    blocked: bool,
    pub(super) deadline: Option<i64>,
}

#[derive(PartialEq, Debug)]
pub(super) enum Decision {
    Apply,
    Ignore,
    Read,
    Reset,
}

pub(super) fn stamp(value: &Value) -> Option<(&str, u64)> {
    let epoch = value["view_epoch"].as_str().filter(|v| !v.is_empty())?;
    let seq = value["snapshot_seq"].as_u64().filter(|v| *v > 0)?;
    Some((epoch, seq))
}

fn unmarked(value: &Value) -> bool {
    value.get("view_epoch").is_none() && value.get("snapshot_seq").is_none()
}

pub(super) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Cursor {
    pub(super) fn blocked(event: Option<&Value>) -> Self {
        let mut cursor = Self {
            blocked: true,
            ..Self::default()
        };
        if let Some((epoch, seq)) = event.and_then(stamp) {
            cursor.epoch = Some(epoch.to_owned());
            cursor.floor = seq;
        }
        cursor
    }

    // Synchronous readers stage a fresh projection before replacing the screen.
    // A receipt never seeds a new scope. An epoch mismatch invalidates all
    // staged parts, including contacts, board links and history pagination.
    pub(super) fn advance(&mut self, page: &Value) -> Result<()> {
        match self.page(page, false) {
            Decision::Apply | Decision::Ignore if self.current(page) => Ok(()),
            _ => Err("local_view_expired".into()),
        }
    }

    fn current(&self, value: &Value) -> bool {
        if self.legacy {
            return unmarked(value);
        }
        stamp(value).is_some_and(|(e, n)| self.epoch.as_deref() == Some(e) && n == self.floor)
    }

    pub(super) fn from_page(page: &Value) -> Result<Self> {
        let mut cursor = Self::default();
        if cursor.page(page, false) != Decision::Apply {
            return Err("personal_view_expired".into());
        }
        Ok(cursor)
    }

    pub(super) fn page(&mut self, value: &Value, older: bool) -> Decision {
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

    pub(super) fn changed(&mut self, event: &Value) -> Decision {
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

    pub(super) fn related_ready(&self) -> bool {
        !self.blocked && self.ordered() && !self.expired()
    }

    // A related read cannot establish an identity, roll back a page
    // or advance the floor for the full conversation.
    pub(super) fn allows_related(&self, value: &Value) -> bool {
        !self.blocked
            && !self.expired()
            && stamp(value).is_some_and(|(epoch, seq)| {
                self.epoch.as_deref() == Some(epoch) && seq >= self.floor
            })
    }

    pub(super) fn expired(&self) -> bool {
        self.deadline.is_some_and(|d| d <= now())
    }
}

// The local workbench and mail share only a wake-up channel. Pages and
// receipts always advance the cursor of the audience which received them.
impl App {
    pub(super) async fn watch_views(&mut self, client: &AdminClient) {
        if self.view_signals.is_none() {
            // Legacy daemons have no watermarks. Ordered reads below require
            // a live subscription before installing any response.
            self.view_signals = client.subscribe_views().await.ok();
        }
    }

    pub(super) fn clear_room(&mut self, hint: Option<&Value>) {
        // The draft key prevents restoring a user's draft to a different
        // instance of a recreated project. It confers no read authority.
        let instance = self.data["board"]["instance"].clone();
        self.room = Room::default();
        self.room.view = Cursor::blocked(hint);
        self.data = if instance.is_string() {
            json!({"board":{"instance":instance}})
        } else {
            Value::Null
        };
        self.projects.clear();
        self.conference = None;
        self.selected = 0;
        self.scroll = 0;
        self.rows.clear();
        self.composer.menu = None;
        self.composer.live.clear();
        self.composer.pending_proposal = None;
        self.composer.reviewed_proposal = None;
        self.composer.assistant = assistant::Session::default();
        self.composer.reading = reading::Viewport::default();
        self.composer.draft.expire_mention();
        self.nav.reset_conversation();
        self.nav.focus = Value::Null;
        self.dialog = None;
        self.pointer.reset();
    }

    pub(super) fn invalidate_views(&mut self, hint: Option<&Value>) {
        self.reset_personal_view(false);
        self.invalidate_project_views(hint);
    }

    fn invalidate_project_views(&mut self, hint: Option<&Value>) {
        self.direct.invalidate(hint);
        self.clear_room(hint);
        self.nav.invalidate();
        self.people = people::Panel::default();
        self.work = work::Panel::default();
    }

    pub(super) fn disconnect_views(&mut self) {
        self.view_signals = None;
        self.personal.stream = None;
        self.disconnect_personal_view();
        self.invalidate_project_views(None);
        self.composer.disconnected = true;
    }

    // A committed pairing rotates the epoch. Consume its watermark before
    // showing the one-time secret so its own wake cannot dismiss the dialog.
    pub(super) fn paired(&mut self, receipt: &Value, secret: String) {
        if stamp(receipt).is_some() && self.room.view.changed(receipt) == Decision::Reset {
            self.invalidate_views(Some(receipt));
        }
        self.dialog = Some(Dialog::Notice(secret));
    }

    pub(super) fn view_changed(&mut self, event: &Value, frozen: bool) -> Option<(Op, String)> {
        let direct = self.direct.open();
        let cursor = if direct {
            &mut self.direct.view
        } else {
            &mut self.room.view
        };
        match cursor.changed(event) {
            Decision::Reset => self.invalidate_views(Some(event)),
            Decision::Read if !frozen => (),
            _ => return None,
        }
        let op = if direct {
            Op::Direct(direct::Operation::Update)
        } else {
            Op::Refresh
        };
        Some((op, String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(epoch: &str, n: u64) -> Value {
        json!({"view_epoch":epoch,"snapshot_seq":n,"pending":["item"]})
    }

    #[test]
    fn local_readers_use_service_order_and_never_restore_a_signed_card() {
        let mut app = App::default();
        for cursor in [&mut app.room.view, &mut app.direct.view] {
            // The second client request reached the store first.
            let earlier_request = page("a", 4);
            let later_request = page("a", 3);
            assert_eq!(cursor.page(&earlier_request, false), Decision::Apply);
            assert_eq!(cursor.page(&later_request, false), Decision::Ignore);
            assert!(cursor.receipt(&page("a", 7)));
            assert_eq!(cursor.page(&page("a", 6), false), Decision::Read);
            assert_eq!(cursor.page(&page("a", 5), true), Decision::Ignore);
            let mut fresh = page("a", 8);
            fresh["pending"] = json!([]);
            assert_eq!(cursor.page(&fresh, false), Decision::Apply);
            assert_eq!(cursor.page(&fresh, false), Decision::Ignore);
            assert_eq!(cursor.page(&page("a", 8), false), Decision::Reset);
            assert!(cursor.advance(&page("a", 6)).is_err());
            assert!(cursor.advance(&page("b", 100)).is_err());
        }
    }

    #[test]
    fn pairing_consumes_its_own_scope_change_but_later_revocation_clears_it() {
        let mut app = App::default();
        app.room.view = Cursor::from_page(&page("old", 4)).unwrap();
        app.room.messages.push(json!({"message_id":51}));
        let receipt = page("paired", 1);
        app.paired(&receipt, "once".into());
        assert!(app.room.messages.is_empty());
        assert!(app.view_changed(&receipt, true).is_none());
        assert!(matches!(&app.dialog, Some(Dialog::Notice(s)) if s == "once"));
        assert!(app.view_changed(&page("revoked", 1), true).is_some());
        assert!(app.dialog.is_none());
    }

    #[test]
    fn workbench_view_expiry_clears_indices_and_ignores_old_replies_after_restart() {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.composer.workspace = true;
        app.room.view = Cursor::from_page(&page("old", 700)).unwrap();
        app.room.messages.push(json!({"message_id":51}));
        app.room.matters.push(json!({"matter_id":"private"}));
        app.rows.push(Row::action(Op::Refresh, "", "private"));
        app.data = json!({"progress":{"cards":["private"]}});
        app.dialog = Some(Dialog::Confirm(Op::Refresh, "private".into()));
        assert!(app.view_changed(&page("new", 1), true).is_some());
        assert!(app.room.messages.is_empty() && app.room.matters.is_empty());
        assert!(app.rows.is_empty() && app.data.is_null() && app.dialog.is_none());
        assert!(!app.room.view.receipt(&page("old", 900)));
        assert!(app.room.view.advance(&page("old", 901)).is_err());
        app.room.view.advance(&page("new", 2)).unwrap();
        app.room.messages.push(json!({"message_id":52}));
        app.disconnect_views();
        assert!(app.room.messages.is_empty() && app.view_signals.is_none());
        assert!(app.composer.disconnected);
        app.room.view.advance(&page("restarted", 1)).unwrap();
        assert!(app.room.view.advance(&page("new", 999)).is_err());
    }
}
