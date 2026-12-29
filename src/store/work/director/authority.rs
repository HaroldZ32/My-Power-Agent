//! Common dispatch authority for the personal and compatibility transports.
//! Callers authenticate the address and pass the unquoted human instruction.
//! Host availability is checked only *after* the dispatcher is chosen.
use serde_json::Value;

// The original JSON remains available to the read-only migration tooling.
// Active appointment views and subsequent edits use only the current fields.
const OLD_APPOINTMENT: &[&str] = &["advice_calls", "advice_used", "advice_per_matter"];
const OLD_RELATION: &[&str] = &["quota", "remaining"];

pub(crate) fn active_policy(mut policy: Value) -> Value {
    if let Some(body) = policy.as_object_mut() {
        for key in OLD_APPOINTMENT {
            body.remove(*key);
        }
        if let Some(grant) = body.get_mut("delegation").and_then(Value::as_object_mut) {
            for key in OLD_RELATION {
                grant.remove(*key);
            }
        }
    }
    policy
}

/// Legacy clients must never infer that an ignored spending field is still
/// effective. Reject them before a write or an appointment epoch change.
pub(crate) fn retired_parameters(request: &Value) -> bool {
    OLD_APPOINTMENT
        .iter()
        .chain(OLD_RELATION)
        .any(|k| request.get(*k).is_some())
        || OLD_RELATION
            .iter()
            .any(|k| request["delegation"].get(*k).is_some())
}

/// The displayed default applies only to a new office. Renewing the same
/// appointment cannot elevate an existing observer or adviser by omission.
pub(crate) fn proposed_level(
    request: &Value,
    current: &Value,
    agent: &str,
) -> Result<u64, &'static str> {
    let existing = (current["agent"] == agent)
        .then(|| current["policy"].get("level"))
        .flatten();
    match request.get("level").or(existing) {
        Some(v) => v.as_u64().filter(|n| *n <= 3).ok_or("invalid_level"),
        None => Ok(2),
    }
}

/// Keep the human's explicit end date on a scope or role edit. A new
/// appointment has no synthetic deadline. An expired term needs a fresh
/// decision and cannot be revived by simply omitting its date.
pub(crate) fn proposed_expiry(
    request: &Value,
    current: &Value,
    agent: &str,
    now: i64,
) -> Result<Option<i64>, &'static str> {
    let previous = (current["agent"] == agent)
        .then(|| current["policy"].get("expires_ms"))
        .flatten();
    request
        .get("expires_ms")
        .or(previous)
        .map(|value| value.as_i64().filter(|n| *n > now).ok_or("invalid_expiry"))
        .transpose()
}

/// The physical column is required by the preceding writer. Zero denotes
/// no end date only on a newly reviewed recommendation-only mandate.
/// Retain real existing deadlines and fail closed on conflicting records.
pub(crate) fn nomination_in_term(d: &Value, deadline: i64, now: i64) -> bool {
    if deadline == 0 {
        return d["review_required"] == true && d.get("deadline_ms").is_none();
    }
    deadline > now && d["deadline_ms"] == deadline
}

/// Preserve the legacy record in the administrator's audit table. Outside
/// that table every active mandate permits recommendations only.
pub(crate) fn recommendation(mut d: Value) -> Value {
    if let Some(body) = d.as_object_mut() {
        for key in [
            "max_people",
            "max_calls",
            "people_used",
            "calls_used",
            "may_charge",
        ] {
            body.remove(key);
        }
        body.insert("review_required".into(), Value::Bool(true));
    }
    d
}

/// Before the issue operation, the caller separately checks the live
/// relation, referenced contract revision and both current project UIDs.
pub(crate) fn permits_issue(policy: &Value, issue: &Value, provider: &str, now: i64) -> bool {
    let Some(caller) = issue["caller"].as_str() else {
        return false;
    };
    let grant = &policy["delegation"];
    policy["level"] == 3
        && in_term(policy, now)
        && grant["provider"] == provider
        && grant["relation"].is_string()
        && grant["relation"] == issue["relation"]
        && grant["category"].is_string()
        && grant["category"] == issue["category"]
        && issue["from"].is_string()
        && policy["projects"][caller] == issue["from"]
        && issue["to"].is_string()
        && policy["projects"][provider] == issue["to"]
        && matches!(issue["state"].as_str(), Some("REPORTED" | "REOPENED"))
}

/// An omitted end date on a scoped appointment means the human assigned an
/// ongoing role. Malformed explicit dates and expired roles never qualify.
pub(crate) fn in_term(policy: &Value, now: i64) -> bool {
    match policy.get("expires_ms") {
        Some(expiry) => expiry.as_i64().is_some_and(|v| v > now),
        None => {
            policy["projects"]
                .as_object()
                .is_some_and(|v| !v.is_empty())
                && policy["level"].as_u64().is_some_and(|n| n <= 3)
        }
    }
}

pub(crate) fn permits_dispatch(policy: &Value, project: &str, uid: &str, now: i64) -> bool {
    // An L3 issue-handling mandate describes a specific live relation. Its
    // caller/provider project list is not a grant to allocate either team.
    policy["level"] == 2 && policy["projects"][project] == uid && in_term(policy, now)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Route {
    /// Send the human instruction to the appointed project dispatcher.
    Manager,
    /// Already in a conversation authenticated to this Manager and term.
    ManagerChat,
    /// Send to the current project lead without involving another identity.
    Leader,
}

pub(crate) fn direct_to_leader(text: &str) -> bool {
    leader_instruction(text, false)
}

/// A separate address after a work-order reference must be the entire
/// clause. A longer title or additional instructions are not an address.
pub(crate) fn direct_leader_clause(text: &str) -> bool {
    leader_instruction(text, true)
}

fn leader_instruction(text: &str, exact: bool) -> bool {
    let normalized = text.to_lowercase();
    let compact = normalized.split_whitespace().collect::<String>();
    if [
        "不要直接",
        "别直接",
        "不要绕过",
        "不要跳过",
        "别绕过",
        "别跳过",
        "donotskip",
        "don'tskip",
        "不绕过",
        "donotbypass",
        "don'tbypass",
    ]
    .iter()
    .any(|v| compact.contains(v))
    {
        return false;
    }
    [
        "直达负责人",
        "直达项目负责人",
        "直达leader",
        "直接交给负责人",
        "直接交给项目负责人",
        "直接交给leader",
        "直接找负责人",
        "直接找项目负责人",
        "直接找leader",
        "直接给leader",
        "不经过总经理",
        "不用经过总经理",
        "跳过总经理",
        "绕过总经理",
        "绕过manager",
        "直接派给负责人",
        "直接给负责人",
        "直接给项目负责人",
        "直接派给项目负责人",
        "直接派给leader",
        "直接让负责人",
        "直接让项目负责人",
        "directlytothelead",
        "directlytoleader",
        "directlytotheprojectlead",
        "totheleaderdirectly",
        "totheprojectleaddirectly",
        "skipmanager",
        "skipthemanager",
        "bypassthemanager",
    ]
    .iter()
    .any(|v| {
        if exact {
            compact == *v
        } else {
            compact.contains(v)
        }
    })
}

pub(crate) fn route(
    turn: &Value,
    appointment: &Value,
    project: &str,
    uid: &str,
    instruction: &str,
    now: i64,
) -> Result<Route, &'static str> {
    if turn["source"] != "local_human_composer" {
        return Err("missing_authenticated_instruction");
    }
    let allowed = appointment["agent"].is_string()
        && permits_dispatch(&appointment["policy"], project, uid, now);
    let to = &turn["to"];
    if turn["model"]["origin"] == "secretary" {
        let direct = turn["dispatch_constraints"]["direct_to_leader"]
            .as_bool()
            .unwrap_or_else(|| direct_to_leader(instruction));
        return Ok(if allowed && !direct {
            Route::Manager
        } else {
            Route::Leader
        });
    }
    if to["role"] == "leader" {
        return if to["project"] == project && to["instance"] == uid {
            Ok(Route::Leader)
        } else {
            Err("outside_appointment")
        };
    }
    if to["role"] != "manager" && !turn["manager_epoch"].is_number() {
        return Err("outside_appointment");
    }
    let term = appointment["epoch"].as_i64().ok_or("appointment_changed")?;
    // A role address carries a canonical decimal string. A personal chat
    // instead binds its appointment as an integer on the authenticated turn.
    let addressed_term = if to["role"] == "manager" {
        to["term"]
            .as_str()
            .filter(|s| *s == "0" || !s.starts_with(['+', '-', '0']))
            .and_then(|s| s.parse::<i64>().ok())
    } else {
        turn["manager_epoch"].as_i64()
    };
    if to["id"] != appointment["agent"] || addressed_term != Some(term) {
        return Err("appointment_changed");
    }
    if !allowed {
        return Err("manager_not_authorized_for_project");
    }
    Ok(Route::ManagerChat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn officer(level: u8) -> Value {
        json!({"agent":"1271","epoch":9,"policy":{"level":level,"projects":{"delta":"p01"}}})
    }

    #[test]
    fn legacy_appointments_keep_their_level_and_relation_only() {
        let mut old = officer(1);
        old["policy"]["advice_used"] = json!(1);
        old["policy"]["advice_calls"] = json!(1);
        old["policy"]["advice_per_matter"] = json!(false);
        assert_eq!(proposed_level(&json!({}), &old, "1271"), Ok(1));
        assert_eq!(proposed_level(&json!({}), &old, "1272"), Ok(2));
        assert_eq!(proposed_level(&json!({"level":0}), &old, "1271"), Ok(0));
        assert!(proposed_level(&json!({"level":4}), &old, "1271").is_err());
        assert!(retired_parameters(&old["policy"]));
        assert_eq!(active_policy(old["policy"].clone()), officer(1)["policy"]);
        assert!(retired_parameters(&json!({"delegation":{"quota":100}})));
        assert!(!retired_parameters(&json!({"delegation":{"relation":"r"}})));
    }

    #[test]
    fn editing_an_appointment_preserves_real_end_dates() {
        let mut current = officer(2);
        assert_eq!(proposed_expiry(&json!({}), &current, "1271", 10), Ok(None));
        current["policy"]["expires_ms"] = json!(12);
        assert_eq!(
            proposed_expiry(&json!({}), &current, "1271", 10),
            Ok(Some(12))
        );
        assert!(proposed_expiry(&json!({}), &current, "1271", 12).is_err());
        assert!(proposed_expiry(&json!({"expires_ms":null}), &current, "1271", 10).is_err());
        assert_eq!(
            proposed_expiry(&json!({"expires_ms":18}), &current, "1271", 13),
            Ok(Some(18))
        );
        assert_eq!(proposed_expiry(&json!({}), &current, "1272", 13), Ok(None));
    }

    #[test]
    fn recommendation_access_keeps_terms_but_cannot_appoint_anyone() {
        let old = json!({"deadline_ms":17,"calls_used":4,"max_calls":4,
            "people_used":2,"max_people":2,"roles":["tester"],"may_charge":true});
        assert!(!nomination_in_term(&old, 0, 12));
        assert!(nomination_in_term(&old, 17, 12));
        assert!(!nomination_in_term(&old, 17, 17));
        assert!(!nomination_in_term(&old, 19, 12));
        let proposal = recommendation(old.clone());
        assert_eq!(
            proposal,
            json!({"deadline_ms":17,"review_required":true,"roles":["tester"]})
        );
        assert_eq!(old["calls_used"], 4);
        let ongoing = json!({"review_required":true,"roles":["tester"]});
        assert!(nomination_in_term(&ongoing, 0, 100));
        assert!(!nomination_in_term(&ongoing, 12, 11));
    }

    #[test]
    fn a_relation_authorizes_only_its_actual_issues_without_counting_them() {
        let old = json!({"level":3,"projects":{"alpha":"p0","beta":"p1"},
            "delegation":{"relation":"link","category":"read","provider":"beta","remaining":0}});
        let policy = active_policy(old);
        assert!(!retired_parameters(&policy));
        let mut issue = json!({"caller":"alpha","from":"p0","to":"p1","state":"REPORTED",
            "relation":"link","category":"read"});
        for n in 0..110 {
            issue["id"] = json!(format!("I-{n}"));
            assert!(permits_issue(&policy, &issue, "beta", 1));
        }
        assert!(!permits_dispatch(&policy, "beta", "p1", 1));
        assert!(!permits_issue(&policy, &issue, "alpha", 1));
        for (key, bad) in [
            ("from", "new"),
            ("to", "new"),
            ("state", "CLOSED"),
            ("relation", "other"),
            ("category", "write"),
        ] {
            let mut invalid = issue.clone();
            invalid[key] = json!(bad);
            assert!(!permits_issue(&policy, &invalid, "beta", 1));
        }
    }

    fn human() -> Value {
        json!({"source":"local_human_composer","to":{"role":"secretary"},"model":{"origin":"secretary"}})
    }

    #[test]
    fn secretary_routes_by_appointment_and_human_direction() {
        let mut user = human();
        let mut m = officer(2);
        let choose = |u: &Value, m: &Value, text: &str| route(u, m, "delta", "p01", text, 100);
        assert_eq!(choose(&user, &Value::Null, "task"), Ok(Route::Leader));
        for level in [0, 1, 3] {
            assert_eq!(choose(&user, &officer(level), "task"), Ok(Route::Leader));
        }
        for prompt in [
            "给 delta 安排工作",
            "秘书，帮忙把这个交给 delta 看看？",
            "Schedule this with delta",
            "Don't skip the manager.",
            "不要跳过总经理。",
        ] {
            assert_eq!(choose(&user, &m, prompt), Ok(Route::Manager));
        }
        for prompt in [
            "请直接交给项目负责人",
            "直接找 Leader",
            "Send directly to the project lead.",
        ] {
            assert_eq!(choose(&user, &m, prompt), Ok(Route::Leader));
        }
        assert_eq!(
            choose(&user, &m, "不要直接交给项目负责人"),
            Ok(Route::Manager)
        );
        user["source"] = json!("meeting");
        assert_eq!(
            choose(&user, &m, "task"),
            Err("missing_authenticated_instruction")
        );
        m["policy"]["expires_ms"] = json!(100);
        assert_eq!(choose(&human(), &m, "task"), Ok(Route::Leader));
        assert_eq!(
            route(&human(), &officer(2), "delta", "p02", "task", 100),
            Ok(Route::Leader)
        );
    }

    #[test]
    fn manager_chat_never_falls_through_to_the_human_or_another_term() {
        let mut user =
            json!({"source":"local_human_composer","to":{"id":"1271","term":"9","role":"manager"}});
        let choose = |u: &Value, m: &Value| route(u, m, "delta", "p01", "task", 100);
        for level in [0, 1, 3] {
            assert_eq!(
                choose(&user, &officer(level)),
                Err("manager_not_authorized_for_project")
            );
        }
        let mut m = officer(2);
        m["policy"]["advice_calls"] = json!(1);
        m["policy"]["advice_used"] = json!(1);
        for _ in 0..65 {
            assert_eq!(choose(&user, &m), Ok(Route::ManagerChat));
        }
        assert_eq!(
            route(&user, &m, "delta", "new", "task", 100),
            Err("manager_not_authorized_for_project")
        );
        for invalid in [json!(9), json!("09"), json!("+9"), Value::Null] {
            let mut stale = user.clone();
            stale["to"]["term"] = invalid;
            assert_eq!(choose(&stale, &m), Err("appointment_changed"));
        }
        m["epoch"] = json!(10);
        assert_eq!(choose(&user, &m), Err("appointment_changed"));
        user["to"]["role"] = json!("person");
        assert_eq!(choose(&user, &m), Err("outside_appointment"));
        user["manager_epoch"] = json!(10);
        assert_eq!(choose(&user, &m), Ok(Route::ManagerChat));
        m["agent"] = json!("1272");
        assert_eq!(choose(&user, &m), Err("appointment_changed"));
    }

    #[test]
    fn scoped_leader_chat_and_explicit_dates_are_enforced() {
        let user = json!({"source":"local_human_composer","to":{"role":"leader","project":"delta","instance":"p01"}});
        let m = officer(2);
        assert_eq!(
            route(&user, &m, "delta", "p01", "task", 100),
            Ok(Route::Leader)
        );
        assert_eq!(
            route(&user, &m, "delta", "p02", "task", 100),
            Err("outside_appointment")
        );
        assert_eq!(
            route(&user, &m, "beta", "p01", "task", 100),
            Err("outside_appointment")
        );
        assert!(in_term(&m["policy"], 100));
        assert!(!in_term(&Value::Null, 100));
        for v in [
            Value::Null,
            json!(false),
            json!("100"),
            json!(99),
            json!(100),
        ] {
            assert!(!in_term(&json!({"expires_ms":v}), 100));
        }
        assert!(in_term(&json!({"expires_ms":101}), 100));
    }
}
