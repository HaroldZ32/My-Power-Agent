//! Common dispatch authority for the personal and compatibility transports.
//! The routing decision receives only the authenticated role and binding.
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
    let organization = policy["scope"] == "organization";
    if organization && !matches!(policy["level"].as_u64(), Some(0..=2)) {
        return false;
    }
    match policy.get("expires_ms") {
        Some(expiry) => expiry.as_i64().is_some_and(|v| v > now),
        None if organization => true,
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

pub(crate) enum Sender<'a> {
    Secretary {
        direct: bool,
    },
    Leader {
        project: Option<&'a str>,
        instance: Option<&'a str>,
    },
    Manager {
        agent: Option<&'a str>,
        term: Option<i64>,
    },
}

impl<'a> Sender<'a> {
    pub(crate) fn from_turn(turn: &'a Value) -> Result<Self, &'static str> {
        if turn["source"] != "local_human_composer" {
            return Err("missing_authenticated_instruction");
        }
        if turn["model"]["origin"] == "secretary" {
            return Ok(Self::Secretary {
                direct: turn["dispatch_constraints"]["direct_to_leader"] == true,
            });
        }
        let to = &turn["to"];
        if to["role"] == "leader" {
            return Ok(Self::Leader {
                project: to["project"].as_str(),
                instance: to["instance"].as_str(),
            });
        }
        let term = if to["role"] == "manager" {
            to["term"]
                .as_str()
                .filter(|s| *s == "0" || !s.starts_with(['+', '-', '0']))
                .and_then(|s| s.parse::<i64>().ok())
        } else if turn["manager_epoch"].is_number() {
            turn["manager_epoch"].as_i64()
        } else {
            return Err("outside_appointment");
        };
        Ok(Self::Manager {
            agent: to["id"].as_str(),
            term,
        })
    }
}

pub(crate) fn route(
    sender: Sender<'_>,
    appointment: &Value,
    project: &str,
    uid: &str,
    now: i64,
) -> Result<Route, &'static str> {
    let allowed = appointment["agent"].is_string()
        && permits_dispatch(&appointment["policy"], project, uid, now);
    match sender {
        Sender::Secretary { direct } => Ok(if allowed && !direct {
            Route::Manager
        } else {
            Route::Leader
        }),
        Sender::Leader {
            project: scope,
            instance,
        } => {
            if scope == Some(project) && instance == Some(uid) {
                Ok(Route::Leader)
            } else {
                Err("outside_appointment")
            }
        }
        Sender::Manager { agent, term } => {
            if agent.is_none()
                || agent != appointment["agent"].as_str()
                || term.is_none()
                || term != appointment["epoch"].as_i64()
            {
                return Err("appointment_changed");
            }
            if !allowed {
                return Err("manager_not_authorized_for_project");
            }
            Ok(Route::ManagerChat)
        }
    }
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

    fn choose(u: &Value, m: &Value, project: &str, uid: &str) -> Result<Route, &'static str> {
        route(Sender::from_turn(u)?, m, project, uid, 100)
    }

    #[test]
    fn secretary_routes_by_appointment_and_bound_item_only() {
        let mut user = human();
        let mut m = officer(2);
        let check = |u: &Value, m: &Value| choose(u, m, "delta", "p01");
        assert_eq!(check(&user, &Value::Null), Ok(Route::Leader));
        for level in [0, 1, 3] {
            assert_eq!(check(&user, &officer(level)), Ok(Route::Leader));
        }
        for direct in [false, true, false] {
            user["dispatch_constraints"]["direct_to_leader"] = json!(direct);
            assert_eq!(
                check(&user, &m),
                Ok(if direct {
                    Route::Leader
                } else {
                    Route::Manager
                })
            );
        }
        user["source"] = json!("meeting");
        assert_eq!(check(&user, &m), Err("missing_authenticated_instruction"));
        m["policy"]["expires_ms"] = json!(100);
        assert_eq!(check(&human(), &m), Ok(Route::Leader));
        assert_eq!(
            choose(&human(), &officer(2), "delta", "p02"),
            Ok(Route::Leader)
        );
    }

    #[test]
    fn manager_chat_never_falls_through_to_the_human_or_another_term() {
        let mut user =
            json!({"source":"local_human_composer","to":{"id":"1271","term":"9","role":"manager"}});
        let choose =
            |u: &Value, m: &Value| super::route(Sender::from_turn(u)?, m, "delta", "p01", 100);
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
            self::choose(&user, &m, "delta", "new"),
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
    fn organization_terms_allow_observation_advice_and_dispatch_only() {
        for level in 0..=4 {
            let mut policy = json!({"scope":"organization","level":level});
            assert_eq!(in_term(&policy, 100), level <= 2);
            policy["expires_ms"] = json!(101);
            assert_eq!(in_term(&policy, 100), level <= 2);
            assert!(!in_term(&policy, 101));
        }
        assert!(!in_term(
            &json!({"scope":"organization","expires_ms":101}),
            100
        ));
    }

    #[test]
    fn scoped_leader_chat_and_explicit_dates_are_enforced() {
        let user = json!({"source":"local_human_composer","to":{"role":"leader","project":"delta","instance":"p01"}});
        let m = officer(2);
        assert_eq!(choose(&user, &m, "delta", "p01"), Ok(Route::Leader));
        assert_eq!(
            choose(&user, &m, "delta", "p02"),
            Err("outside_appointment")
        );
        assert_eq!(choose(&user, &m, "beta", "p01"), Err("outside_appointment"));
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
