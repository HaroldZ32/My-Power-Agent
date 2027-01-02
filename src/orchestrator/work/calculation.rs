//! Integer checks on an authenticated Run. Reference numbers are local to one
//! request. Neither source data nor calculations are saved as work receipts.
use super::WorkLease;
use crate::orchestrator::environment::MAX_CALCULATION_STEPS;
use serde_json::{json, Value};

// scoped_run_call already checks the current assignment and identity. A
// Leader's empty workspace grant alone does not make a change order read-only.
pub(super) fn eligible(lease: &WorkLease) -> bool {
    let job = &lease.job;
    let order = &job["order"];
    lease.live()
        && !lease.member_submit_once
        && job["joint_member"] != true
        && order["read_only"] == true
        && order["state"] == "RUNNING"
        && job["owner"].as_str().is_some_and(|id| !id.is_empty())
        && job["run"].as_str().is_some_and(|id| !id.is_empty())
        && order["owner"] == job["owner"]
        && order["run"] == job["run"]
        && job["board"]["leader"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && job["leader"] == (job["owner"] == id))
        && order["git_check"].is_null()
        && order["integration_check"].is_null()
        && order
            .get("write_paths")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        && job
            .get("snapshot")
            .is_none_or(|s| s["write_paths"].as_array().is_some_and(Vec::is_empty))
}

enum Answer {
    Integer(i128),
    Division(i128, i128),
}

// Decimal strings survive clients that round JSON numbers to binary64.
// Parsing one bounded integer never evaluates an expression.
fn operand(v: &Value, prior: &[Answer]) -> Result<i128, &'static str> {
    let Some(fields) = v.as_object() else {
        let s = v
            .as_str()
            .filter(|s| s.len() <= 40)
            .ok_or("invalid_calculation_integer")?;
        return s
            .parse::<i128>()
            .ok()
            .filter(|n| n.to_string() == s)
            .ok_or("invalid_calculation_integer");
    };
    let invalid = "invalid_calculation_reference";
    let index = v["step"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|n| n.checked_sub(1))
        .ok_or(invalid)?;
    match (prior.get(index), fields.len(), v["part"].as_str()) {
        (Some(Answer::Integer(n)), 1, _) => Ok(*n),
        (Some(Answer::Division(q, _)), 2, Some("quotient")) => Ok(*q),
        (Some(Answer::Division(_, r)), 2, Some("remainder")) => Ok(*r),
        _ => Err(invalid),
    }
}

fn evaluate(step: &Value, prior: &[Answer]) -> Result<Answer, &'static str> {
    let invalid = "invalid_calculation_step";
    let overflow = "calculation_overflow";
    let fields = step.as_object().ok_or(invalid)?;
    if fields.len() != 3 || !fields.contains_key("left") || !fields.contains_key("right") {
        return Err(invalid);
    }
    let a = operand(&step["left"], prior)?;
    let b = operand(&step["right"], prior)?;
    match step["op"].as_str() {
        Some("add") => a.checked_add(b),
        Some("subtract") => a.checked_sub(b),
        Some("multiply") => a.checked_mul(b),
        Some("divmod") => {
            if b == 0 {
                return Err("calculation_division_by_zero");
            }
            return Ok(Answer::Division(
                a.checked_div_euclid(b).ok_or(overflow)?,
                a.checked_rem_euclid(b).ok_or(overflow)?,
            ));
        }
        _ => return Err(invalid),
    }
    .map(Answer::Integer)
    .ok_or(overflow)
}

pub(super) fn run(lease: &WorkLease, request: &Value) -> Value {
    if !eligible(lease) {
        return json!({"ok":false,"error":"run_operation_denied"});
    }
    let steps = request["steps"].as_array().filter(|items| {
        (1..=MAX_CALCULATION_STEPS).contains(&items.len())
            && request["action"] == "calculate"
            && request.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "op" | "agent_id" | "token" | "action" | "steps"))
            })
    });
    let Some(steps) = steps else {
        return json!({"ok":false,"error":"invalid_calculation"});
    };
    let mut answers = Vec::with_capacity(steps.len());
    for step in steps {
        match evaluate(step, &answers) {
            Ok(answer) => answers.push(answer),
            Err(error) => return json!({"ok":false,"error":error,"step":answers.len()+1}),
        }
    }
    let results: Vec<_> = answers
        .into_iter()
        .enumerate()
        .map(|(i, answer)| match answer {
            Answer::Integer(n) => json!({"step":i+1,"value":n.to_string()}),
            Answer::Division(q, r) => {
                json!({"step":i+1,"quotient":q.to_string(),"remainder":r.to_string()})
            }
        })
        .collect();
    json!({"results":results})
}

#[cfg(test)]
mod tests;
