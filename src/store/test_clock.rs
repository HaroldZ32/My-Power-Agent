//! Deterministic wall time for synchronous store tests. No daemon switch,
//! host timeouts or Tokio timers are affected.
use std::{cell::Cell, time::Duration};

thread_local! {
    static NOW: Cell<Option<i64>> = const { Cell::new(None) };
}

pub(super) fn current() -> Option<i64> {
    NOW.get()
}

/// Run a synchronous scenario on the current test thread. Nested scenarios
/// and unwinding restore the previous clock, including a live system clock.
pub(crate) fn at<T>(start_ms: i64, scenario: impl FnOnce() -> T) -> T {
    struct Reset(Option<i64>);
    impl Drop for Reset {
        fn drop(&mut self) {
            NOW.set(self.0);
        }
    }
    let _reset = Reset(NOW.replace(Some(start_ms)));
    scenario()
}

pub(crate) fn advance(by: Duration) -> i64 {
    let next = current()
        .expect("advance within test_clock::at")
        .checked_add(i64::try_from(by.as_millis()).unwrap())
        .unwrap();
    NOW.set(Some(next));
    next
}

#[test]
fn advance_store_time_without_changing_other_tests() {
    at(100, || {
        assert_eq!(super::now_ms(), 100);
        assert!(std::thread::spawn(current).join().unwrap().is_none());
        assert_eq!(advance(Duration::from_secs(72 * 3600)), 259_200_100);
        at(400, || assert_eq!(super::now_ms(), 400));
        assert_eq!(super::now_ms(), 259_200_100);
    });
    assert_eq!(current(), None);
}

#[test]
fn delayed_ack_uses_store_time_across_reopen() {
    use super::Store;
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("mailbox.sqlite3");
    let open = || Store::open(&path, 8, ["8681".into(), "8682".into()].into()).unwrap();
    at(1_800_000_000_000, || {
        let request = json!({"to":"8682","request_id":"fixture","payload":"original"});
        let (receipt, _, _) = open().send("8681", &request).unwrap();
        let now = advance(Duration::from_secs(72 * 3600));
        let mut reopened = open();
        assert_eq!(reopened.send("8681", &request).unwrap().0, receipt);
        let page = reopened.receive("8682", &json!({})).unwrap();
        assert_eq!(page["messages"][0]["created_ms"], 1_800_000_000_000_i64);
        let id = &receipt["messages"][0]["id"];
        reopened.ack("8682", &json!({"ids":[id]})).unwrap();
        let read: i64 = reopened
            .db
            .query_row("SELECT read_ms FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(read, now);
    });
}
