//! A verified plan may involve many contacts. Another pass must be
//! justified by a distinct local job or fresh verification, never a counter.
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Steps(BTreeSet<(&'static str, String)>);

impl Steps {
    /// Jobs here are control-plane requests for already approved operations.
    /// Never derive progress from model prose, UI updates or wall time.
    pub(super) fn observe(&mut self, result: &Value) -> Result<(), &'static str> {
        for field in [
            "model_discovery",
            "manager_job",
            "project_job",
            "person_job",
            "delivery_job",
            "promote",
            "local_inspection",
            "import_approval",
            "confirm",
            "issue",
        ] {
            let step = &result[field];
            if !step.is_object() && !(field == "confirm" && step.is_string()) {
                continue;
            }
            let key = match field {
                "manager_job" if step["attempt"].is_string() => &step["attempt"],
                "delivery_job" if step["request"]["request_id"].is_string() => {
                    &step["request"]["request_id"]
                }
                "issue" if step["id"].is_string() => &step["id"],
                _ => step,
            };
            if !self.0.insert((field, key.to_string())) {
                return Err("plan_made_no_progress");
            }
            break;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_new_verified_contact_can_continue_without_a_step_limit() {
        let mut plan = Steps::default();
        for id in 1..=100 {
            plan.observe(&json!({"issue":{"id":id.to_string(),"name":"Contact"}}))
                .unwrap();
            plan.observe(&json!({"confirm":id.to_string()})).unwrap();
        }
        assert!(plan.observe(&json!({"state":"done"})).is_ok());
        assert_eq!(
            plan.observe(&json!({"issue":{"id":"1","name":"Another label"}})),
            Err("plan_made_no_progress")
        );
    }

    #[test]
    fn repeating_an_operation_with_a_new_description_does_not_repeat_the_effect() {
        let mut plan = Steps::default();
        plan.observe(&json!({"manager_job":{"attempt":"a","context":"first"}}))
            .unwrap();
        plan.observe(&json!({"local_inspection":{"operation":"check","id":"x"}}))
            .unwrap();
        assert!(plan
            .observe(&json!({"manager_job":{"attempt":"a","context":"second"}}))
            .is_err());
        plan.observe(&json!({"manager_job":{"attempt":"b","context":"first"}}))
            .unwrap();
        plan.observe(&json!({"delivery_job":{"request":{"request_id":"d"}}}))
            .unwrap();
        assert!(plan
            .observe(&json!({"delivery_job":{"request":{"request_id":"d","text":"new"}}}))
            .is_err());
    }
}
