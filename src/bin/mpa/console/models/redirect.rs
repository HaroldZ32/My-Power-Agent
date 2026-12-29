//! Route explicit model requests to a foreground selection. Only the existing
//! batch preview and its confirmation can change a model.
use super::*;

pub(super) async fn validate_appointment(client: &AdminClient, raw: &str) -> Result<Value> {
    let mut a: Value = serde_json::from_str(raw).map_err(|_| "invalid_appointment")?;
    if a["view"] != "appointment"
        || !matches!(text(&a["mode"]), "on_demand" | "resident" | "service")
        || ["person_id", "agent_id", "identity", "appointment"]
            .iter()
            .any(|k| text(&a[*k]).is_empty())
    {
        return Err("invalid_appointment".into());
    }
    a.as_object_mut().unwrap().remove("view");
    recheck(client, &a).await?;
    Ok(a)
}

pub(super) async fn recheck(client: &AdminClient, a: &Value) -> Result<()> {
    let mut query =
        json!({"action":"people.workspace","agent_id":a["person_id"],"identity":a["identity"]});
    if a["mode"] != "service" {
        query["project"] = a["project"].clone();
        query["instance"] = a["instance"].clone();
    }
    let scoped = client.secretary(query).await?;
    if !items(&scoped["appointments"]).iter().any(|r| {
        matches!(text(&r["status"]), "active" | "paused")
            && [
                "agent_id",
                "person_id",
                "identity",
                "appointment",
                "mode",
                "project",
                "instance",
                "role",
                "version",
            ]
            .iter()
            .all(|key| r[*key] == a[*key])
    }) {
        return Err("appointment_changed_refresh_people".into());
    }
    Ok(())
}

impl Panel {
    pub(super) fn edit_appointment(&mut self, target: Value) {
        let id = text(&target["agent_id"]);
        self.index = self
            .members()
            .iter()
            .position(|v| *v == id)
            .unwrap_or_default();
        self.profiles = false;
        self.selected.insert(id.to_owned());
        self.appointment = Some(target);
        self.edit_people(BTreeSet::new());
    }

    pub(super) fn bind_appointment(&self, request: &mut Value) {
        if let Some(expected) = &self.appointment {
            request["expected_appointment"] = expected.clone();
        }
    }

    // Saving a new profile increments the resident catalog version. Other
    // appointment keys must still refer to the selection made in People.
    pub(super) fn profile_saved(&mut self, created: &Value) -> Result<()> {
        if self.audience == Audience::Resident {
            if self.board["version"].as_i64().map(|v| v + 1) != created["version"].as_i64() {
                return Err("profile_saved_reload_resident_seats".into());
            }
            self.board["version"] = created["version"].clone();
            if let Some(target) = self.appointment.as_mut() {
                target["version"] = created["version"].clone();
            }
        }
        Ok(())
    }
}
