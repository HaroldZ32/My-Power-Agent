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
            // Live discovery stamps every source, even when a probe fails.
            // Only discard observation times on the copy used for comparison.
            if let Some(sources) = fields
                .get_mut("discoverable_models")
                .and_then(Value::as_array_mut)
            {
                for source in sources.iter_mut().filter_map(Value::as_object_mut) {
                    source.remove("observed_ms");
                }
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

// A correction concerns this result only. The next call may supply a
// missing fact, read a receipt or submit a proposal.
pub(super) fn correct(signal: &Value, result: &mut Value) -> bool {
    let stage = signal["stage"].as_str();
    if matches!(stage, Some("remind" | "correct" | "rebuild")) && result.is_object() {
        result["loop_warning"] = json!(true);
        result["progress_stage"] = signal["stage"].clone();
        result["progress_hint"] = json!("No new business facts. Reuse the last verified evidence if still authorized. Check the missing requirement or receipt, correct the invalid input, propose the next authorized change, or report the exact blocker. Never ask for a 'continue' message.");
        if matches!(stage, Some("correct" | "rebuild"))
            && result["state"] == "verified"
            && result["reference_call_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        {
            // Keep a previously issued reference. Do not echo a cached body
            // or present the current (suppressed) call as an earlier result.
            let reference = result["reference_call_id"].clone();
            *result = json!({"state":"no_new_information","no_new_information":true,
                "loop_warning":true,"progress_stage":signal["stage"],"progress_hint":result["progress_hint"],
                "call_id":result["call_id"],"reference_call_id":reference});
        }
    }
    stage == Some("rebuild")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correction_withholds_duplicates_and_leaves_new_work_available() {
        let mut repeated =
            json!({"state":"verified","orders":["private"],"reference_call_id":"read"});
        assert!(!correct(&json!({"stage":"remind"}), &mut repeated));
        assert_eq!(repeated["loop_warning"], true);
        assert!(!correct(&json!({"stage":"correct"}), &mut repeated));
        assert_eq!(repeated["reference_call_id"], "read");
        assert!(repeated["orders"].is_null());
        let mut live = json!({"state":"verified","discoverable_models":["current"]});
        assert!(!correct(&json!({"stage":"correct"}), &mut live));
        assert_eq!(live["loop_warning"], true);
        assert_eq!(live["discoverable_models"][0], "current");
        assert!(live.get("reference_call_id").is_none());
        let mut error = json!({"error":"invalid_goal_fields"});
        assert!(!correct(&json!({"stage":"correct"}), &mut error));
        assert_eq!(error["error"], "invalid_goal_fields");
        assert!(correct(&json!({"stage":"rebuild"}), &mut error));
        let mut done = json!({"state":"waiting"});
        assert!(!correct(&json!({"stage":"observing"}), &mut done));
        assert_eq!(done, json!({"state":"waiting"}));
    }

    #[test]
    fn model_refresh_ignores_probe_times_but_keeps_changes_and_failures() {
        let mut progress = Progress::default();
        let args = json!({"view":"models","refresh":true});
        let response = |i: usize, version: usize, model: &str, reason: &str| {
            json!({
                "topic":"models","state":"verified","observed_ms":i,"version":version,
                "discoverable_models":[
                    {"alias":"desk","harness":"pi","available":true,"observed_ms":i,"models":[{"id":model}]},
                    {"alias":"other","harness":"dsh","available":false,"observed_ms":i+1,"reason":reason,"models":[]}
                ]
            })
        };
        for i in 0..REPEATS {
            assert!(!progress.observe(
                &json!("chat_lookup"),
                &args,
                &mut response(i, i, "first", "timeout")
            ));
        }
        for (model, reason) in [
            ("first", "timeout"),
            ("second", "timeout"),
            ("second", "unavailable"),
        ] {
            for i in 0..REPEATS - 1 {
                let mut r = response(i, REPEATS, model, reason);
                assert!(!progress.observe(&json!("chat_lookup"), &args, &mut r));
                assert_eq!(r["discoverable_models"][1]["observed_ms"], i + 1);
            }
        }
        assert!(progress.observe(
            &json!("chat_lookup"),
            &args,
            &mut response(REPEATS, REPEATS, "second", "unavailable")
        ));
    }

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
