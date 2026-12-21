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

fn matching(board: &Value, who: &str) -> Vec<String> {
    let needle = who.trim().trim_start_matches(['@', '#']).to_lowercase();
    let seats = board["seats"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    if who == "工程成员" {
        return seats
            .into_iter()
            .filter(|id| board["leader"] != *id)
            .collect();
    }
    if seats.contains(&needle) {
        return vec![needle];
    }
    let exact = seats
        .iter()
        .filter(|id| text(&board["display_names"][*id]).to_lowercase() == needle)
        .cloned()
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    seats
        .into_iter()
        .filter(|id| {
            text(&board["display_names"][id])
                .split_whitespace()
                .next()
                .is_some_and(|s| s.to_lowercase() == needle)
        })
        .collect()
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

    fn focus_request(&mut self, who: &str, desired: &str) -> Result<()> {
        let ids = matching(&self.board, who);
        if ids.is_empty() {
            return Err(tr("Choose a member first.", "没有找到成员，请先选择人员。").into());
        }
        if ids.len() > 1 && who != "工程成员" {
            return Err(format!(
                "{}\n{}",
                tr("Choose a unique agent number", "同名，请指定编号"),
                ids.iter()
                    .map(|id| person(&self.board, id))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        self.selected = ids.into_iter().collect();
        self.profiles = true;
        self.role = if who == "工程成员" { 2 } else { 0 };
        if desired.is_empty() {
            self.profiles = false;
            self.index = self
                .members()
                .iter()
                .position(|id| self.selected.contains(*id))
                .unwrap_or(0);
            self.edit_people(BTreeSet::new());
            return Ok(());
        }
        let desired = desired.trim_end_matches("，负责人不动").trim();
        let (harness, name) = desired.split_once('的').unwrap_or(("", desired));
        let name = name.trim().to_lowercase();
        let hits = items(&self.catalog["profiles"])
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (harness.is_empty() || text(&r["harness"]).eq_ignore_ascii_case(harness.trim()))
                    && ["model", "name"]
                        .into_iter()
                        .any(|key| text(&r[key]).to_lowercase().contains(&name))
            })
            .collect::<Vec<_>>();
        self.message = if let [(i, _)] = hits.as_slice() {
            self.index = *i;
            tr(
                "Check model, login and selected IDs. Enter previews changes.",
                "请核对型号、来源与人员编号。回车预览改动。",
            )
            .into()
        } else {
            format!(
                "{} {desired}",
                tr("Choose the model and login for", "请指定模型和登录来源")
            )
        };
        Ok(())
    }
}

impl App {
    pub(in crate::console) async fn requested_models(
        &mut self,
        client: &AdminClient,
        who: &str,
        model: &str,
    ) -> Result<()> {
        self.model_action(client, "").await?;
        let p = self.models.as_mut().ok_or("model_settings_unavailable")?;
        if p.board["instance"] != self.data["board"]["instance"]
            || p.board["version"] != self.data["board"]["version"]
            || p.board["display_names"] != self.data["board"]["display_names"]
        {
            self.models = None;
            return Err(tr(
                "The team changed. Refresh and select again.",
                "团队发生变化，请刷新后重选。",
            )
            .into());
        }
        if let Err(e) = p.focus_request(who, model) {
            self.models = None;
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_words_expand_to_exact_members_and_same_names_require_an_id() {
        let mut panel = Panel {
            board: json!({"leader":"3","seats":{"1":{},"2":{},"3":{}},
            "display_names":{"1":"June Ray","2":"June Yang","3":"June Doe"}}),
            catalog: json!({"profiles":[{"model":"other"},{"model":"provider/flash","harness":"pi"}]}),
            ..Panel::default()
        };
        assert!(panel.focus_request("June", "").is_err());
        assert!(panel.selected.is_empty());
        panel
            .focus_request("工程成员", "Pi 的 Flash，负责人不动")
            .unwrap();
        assert_eq!(
            panel.selected,
            BTreeSet::from(["1".to_string(), "2".to_string()])
        );
        assert_eq!(panel.index, 1);
        assert!(panel.review.is_none());
        panel.focus_request("@3", "").unwrap();
        assert_eq!(panel.selected, BTreeSet::from(["3".to_string()]));
    }
}
