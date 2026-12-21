//! Edits opened from People follow the selected appointment. Ordinary project
//! and service settings remain seat-based and omit expected_appointment.
use super::*;

const FIELDS: &[&str] = &[
    "project",
    "instance",
    "mode",
    "role",
    "agent_id",
    "person_id",
    "identity",
    "appointment",
    "version",
];

// Run inside the caller's transaction, after receipt lookup on a retry.
// A profile save has no seat request of its own, but still needs a live
// appointment. For a seat edit the guard must cover the entire selection.
pub(in crate::store::work) fn check_appointment(
    db: &Connection,
    req: &Value,
    target: Option<(&str, &str)>,
) -> Result<()> {
    let Some(expected) = req.get("expected_appointment") else {
        return Ok(());
    };
    models::check_fields(expected, FIELDS)?;
    let id = field(expected, "person_id")?;
    let mode = field(expected, "mode")?;
    if let Some((kind, instance)) = target {
        let agent = match req.get("changes") {
            Some(Value::Array(changes)) if changes.len() == 1 => &changes[0]["agent"],
            None => &req["agent"],
            _ => return conflict("appointment_changed_refresh_people"),
        };
        if kind != mode
            || expected["instance"] != instance
            || expected["agent_id"] != *agent
            || expected["version"] != req["version"]
        {
            return conflict("appointment_changed_refresh_people");
        }
    }
    let mut query =
        json!({"action":"people.workspace","agent_id":id,"identity":expected["identity"]});
    if mode != "service" {
        query["project"] = expected["project"].clone();
        query["instance"] = expected["instance"].clone();
    }
    let q = Query::parse(&query)?;
    let mut people = match profiles(db, &q) {
        Err(Error::Conflict(_)) => return conflict("appointment_changed_refresh_people"),
        other => other?,
    };
    // Use the same keys as the page, including legacy on-demand seats,
    // resident hire times and the manager's epoch and expiry.
    if mode == "service" {
        appointments::services(db, &mut people)?;
    } else {
        let mut projects = appointments::projects(db, &q)?;
        appointments::load(db, &q, &mut projects, &mut people)?;
    }
    if !people.get(id).is_some_and(|person| {
        person.appointments.iter().any(|a| {
            matches!(a["status"].as_str(), Some("active" | "paused"))
                && FIELDS.iter().all(|key| a[*key] == expected[*key])
        })
    }) {
        return conflict("appointment_changed_refresh_people");
    }
    Ok(())
}
