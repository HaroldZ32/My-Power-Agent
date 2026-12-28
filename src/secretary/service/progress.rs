//! A short, per-host window covers live views and errors that cannot use
//! the store's verified-result cache. Never keep prompt or result bodies.
use super::*;

const MAX_PERIOD: usize = 12;
const REPEATS: usize = 6;

#[derive(Default)]
pub(super) struct Progress {
    recent: std::collections::VecDeque<[u8; 32]>,
}

impl Progress {
    pub(super) fn observe(&mut self, tool: &Value, args: &Value, result: &mut Value) -> bool {
        let mut data = result.clone();
        if let Some(fields) = data.as_object_mut() {
            for key in [
                "call_id",
                "observed_ms",
                "repeat_count",
                "loop_warning",
                "gap",
                "next_steps",
            ] {
                fields.remove(key);
            }
        }
        let digest = sha256_bytes(&json!([tool, args, data]).to_string());
        if self.recent.len() == MAX_PERIOD * REPEATS {
            self.recent.pop_front();
        }
        self.recent.push_back(digest);

        // Compare complete adjacent cycles. A different filter, result,
        // receipt or intervening action breaks the run.
        let repeats = |period, count| {
            let n = period * count;
            let len = self.recent.len();
            len >= n && (len - n + period..len).all(|i| self.recent[i] == self.recent[i - period])
        };
        if (1..=MAX_PERIOD).any(|p| repeats(p, REPEATS)) {
            return true;
        }
        if (1..=MAX_PERIOD).any(|p| repeats(p, REPEATS - 2)) && result.is_object() {
            result["loop_warning"] = json!(true);
            result["progress_hint"] = json!("Repeated calls returned the same results. Use existing evidence, correct the request or proceed to the requested proposal now. Do not ask the user to say continue.");
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_live_reads_and_errors_but_not_changed_results_or_pages_stop() {
        let mut p = Progress::default();
        for i in 0..100 {
            assert!(!p.observe(
                &json!("chat_lookup"),
                &json!({"view":"residents"}),
                &mut json!({"version":i})
            ));
            assert!(!p.observe(
                &json!("chat_lookup"),
                &json!({"cursor":i}),
                &mut json!({"items":[]})
            ));
        }
        for i in 0..REPEATS {
            let mut result = json!({"call_id":i,"observed_ms":i,"items":[]});
            assert!(!p.observe(
                &json!("chat_lookup"),
                &json!({"view":"residents"}),
                &mut result
            ));
            let mut error = json!({"ok":false,"error":"invalid_goal_fields"});
            assert_eq!(
                p.observe(&json!("chat_goal"), &json!({"action":"create"}), &mut error),
                i + 1 == REPEATS
            );
            if i + 1 == REPEATS - 2 {
                assert_eq!(error["loop_warning"], true);
            }
        }
    }
}
