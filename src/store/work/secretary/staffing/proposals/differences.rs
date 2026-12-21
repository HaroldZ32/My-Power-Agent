//! Compare the last local review with a fresh observation. Only include
//! fields already visible to this operator, never raw appointments, grant
//! tokens, model credentials or orders from other projects.
use super::*;

fn changed(out: &mut Vec<Value>, field: &str, id: Option<&str>, old: &Value, new: &Value) {
    if old != new {
        let mut item = json!({"field":field,"old":old,"new":new});
        if let Some(id) = id {
            item["agent"] = json!(id);
        }
        out.push(item);
    }
}

impl Review<'_> {
    pub(super) fn explain_changes(&self, old: &Value, draft: &mut Value) {
        let mut changes = Vec::new();
        for k in ["version", "policy_version", "automatic", "may_start"] {
            if !old[k].is_null() && !draft[k].is_null() {
                changed(&mut changes, k, None, &old[k], &draft[k]);
            }
        }
        if old["need"].is_object() {
            changed(
                &mut changes,
                "remaining",
                None,
                &old["need"]["remaining"],
                &draft["need"]["remaining"],
            );
        }
        for person in rows(&old["selected"]) {
            let id = person["id"].as_str();
            let current = rows(&self.availability["people"])
                .iter()
                .find(|p| p["id"] == person["id"] && p["identity"] == person["identity"]);
            let Some(current) = current else {
                changed(&mut changes, "identity", id, &json!(true), &json!(false));
                continue;
            };
            for k in [
                "availability",
                "queued",
                "active",
                "waiting",
                "blocked",
                "meetings",
            ] {
                changed(&mut changes, k, id, &person[k], &current[k]);
            }
            if person["name"].is_string() {
                changed(
                    &mut changes,
                    "name",
                    id,
                    &person["name"],
                    &current["display_name"],
                );
            }
        }
        let preview = &draft["preview"];
        let previous = &old["preview"];
        if old["status"] == "review" && draft["status"] != "review" {
            changed(&mut changes, "valid", None, &json!(true), &json!(false));
        }
        if old["status"] == "review" && draft["status"] == "review" {
            for old_effect in rows(&previous["effects"]) {
                let id = &old_effect["agent"];
                if let Some(effect) = rows(&preview["effects"])
                    .iter()
                    .find(|row| row["agent"] == *id)
                {
                    for field in ["old", "pending", "new"] {
                        changed(
                            &mut changes,
                            field,
                            id.as_str(),
                            &old_effect[field],
                            &effect[field],
                        );
                    }
                }
            }
            for member in rows(&previous["team"])
                .iter()
                .filter(|m| m["on_team"] == false)
            {
                if let Some(next) = rows(&preview["team"])
                    .iter()
                    .find(|m| m["id"] == member["id"])
                {
                    changed(
                        &mut changes,
                        "new",
                        member["id"].as_str(),
                        &member["runtime"],
                        &next["runtime"],
                    );
                }
            }
        }
        if !changes.is_empty() {
            draft["changes"] = json!(changes);
        }
    }
}
