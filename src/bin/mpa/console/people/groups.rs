//! Group links open snapshots only. The only way to construct a write is
//! inside the local editor, after a fresh server preview and an explicit Y.
use super::*;
use std::collections::BTreeSet;
mod keys;
mod render;

#[derive(Clone, Default)]
pub(super) struct Groups {
    list: Value,
    detail: Value,
    mode: Mode,
    focus: usize,
    filter: String,
    archived: Option<bool>,
    pending: Option<Value>,
    last_receipt: Option<String>,
}

#[derive(Clone, Default)]
enum Mode {
    #[default]
    Browse,
    Filter(Editor),
    Name {
        editor: Editor,
        create: bool,
    },
    Members {
        name: Option<String>,
        selected: BTreeSet<String>,
        contact: Option<String>,
    },
    Move {
        member: Value,
    },
    Assign {
        order: Value,
        others: BTreeSet<String>,
    },
    Review {
        preview: Value,
        apply: Value,
    },
}

fn valid_link(route: &Value) -> bool {
    route["view"] == "groups"
        && route.as_object().is_some_and(|m| {
            m.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "view" | "project" | "instance" | "order_id" | "group_id" | "push"
                )
            })
        })
        && !text(&route["project"]).is_empty()
        && !text(&route["instance"]).is_empty()
        && (route.get("order_id").is_none() || route.get("group_id").is_none())
        && ["group_id", "order_id"]
            .iter()
            .all(|k| route.get(*k).is_none_or(|v| !text(v).is_empty()))
        && route.get("push").is_none_or(Value::is_boolean)
}

fn group_route(source: &Value, id: Option<&str>) -> Option<(Op, String)> {
    let mut link = json!({"view":"groups","project":source["project"],"instance":source["instance"],"push":true});
    if let Some(id) = id {
        link["group_id"] = json!(id);
    }
    Some((Op::People, link.to_string()))
}

fn reference(m: &Value) -> Value {
    json!({"agent_id":m["agent_id"],"identity":m["identity"],"appointment":m["appointment"]})
}

impl Groups {
    pub(super) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn instance(&self) -> &Value {
        &self.list["instance"]
    }

    fn id(&self) -> &str {
        text(&self.detail["group"]["group_id"])
    }

    pub(super) fn editing(&self) -> bool {
        !matches!(self.mode, Mode::Browse)
    }

    pub(super) fn paste(&mut self, value: &str) {
        if let Mode::Name { editor, .. } | Mode::Filter(editor) = &mut self.mode {
            editor.insert(value);
        }
    }

    fn editable(&self) -> bool {
        !self.id().is_empty()
            && self.id() != "ungrouped"
            && self.detail["group"]["archived"] != true
            && matches!(text(&self.list["status"]), "active" | "paused")
    }

    fn command(&mut self, request: Value) -> Option<(Op, String)> {
        self.pending = Some(request);
        Some((Op::People, json!({"view":"group_operation"}).to_string()))
    }

    fn preview(&mut self, plan: Value) -> Option<(Op, String)> {
        self.command(
            json!({"action":"groups.preview","project":self.list["project"],
            "instance":self.list["instance"],"version":self.list["version"],"plan":plan}),
        )
    }

    fn destination(&self) -> Vec<&Value> {
        let mut choices = items(&self.list["groups"])
            .iter()
            .filter(|g| g["archived"] != true)
            .filter(|g| match &self.mode {
                Mode::Move { member } => !items(&member["groups"]).contains(&g["group_id"]),
                _ => true,
            })
            .collect::<Vec<_>>();
        if matches!(self.mode, Mode::Assign { .. }) {
            choices.push(&self.list["ungrouped"]);
        }
        choices
    }

    async fn load(client: &AdminClient, route: &Value) -> Result<Self> {
        let mut query =
            json!({"action":"groups.list","project":route["project"],"instance":route["instance"]});
        if let Some(order) = route.get("order_id") {
            if route.get("group_id").is_some() || !order.is_string() {
                return Err("invalid_group_link".into());
            }
            query["order_id"] = order.clone();
        }
        let list = client.secretary(query).await?;
        if list["project"] != route["project"]
            || list["instance"] != route["instance"]
            || !list["groups"].is_array()
        {
            return Err("invalid_group_response".into());
        }
        let mut state = Self {
            list,
            ..Self::default()
        };
        let id = if route.get("order_id").is_some() {
            Some(&state.list["owner_group_id"])
        } else {
            route.get("group_id")
        };
        if let Some(id) = id {
            let detail=client.secretary(json!({"action":"groups.detail","project":route["project"],"instance":route["instance"],"group_id":id})).await?;
            if detail["instance"] != state.list["instance"]
                || detail["group"]["group_id"] != *id
                || detail["version"] != state.list["version"]
            {
                return Err(tr(
                    "The group changed. Refresh to continue.",
                    "小组已变化，请刷新后继续。",
                )
                .into());
            }
            state.detail = detail;
        }
        Ok(state)
    }
}

impl App {
    pub(super) fn open_groups(&mut self) -> Option<(Op, String)> {
        if !self.capability("work.groups.v1") {
            self.notice = tr(
                "Update the local daemon to manage groups.",
                "请更新本机服务后管理小组。",
            )
            .into();
            return None;
        }
        let panel = &self.people;
        let scope = if matches!(panel.section(), "appointments" | "configuration") {
            items(&panel.data["appointments"]).get(self.selected)?
        } else {
            &panel.query
        };
        if text(&scope["instance"]).is_empty() {
            self.notice = tr("P Select a project first.", "请先按 P 选择工程。").into();
            return None;
        }
        group_route(scope, None)
    }

    pub(super) async fn group_action(&mut self, client: &AdminClient, route: &Value) -> Result<()> {
        if route["view"] == "group_operation" {
            return self.group_operation(client).await;
        }
        if !valid_link(route) {
            return Err(tr(
                "Invalid group link. Refresh and reopen.",
                "小组链接已失效，请刷新后重新打开。",
            )
            .into());
        }
        let groups = Groups::load(client, route).await?;
        if route["push"] == true {
            self.push_page();
        }
        self.people = Panel {
            groups: Some(groups),
            ..Panel::default()
        };
        self.selected = 0;
        self.reset();
        Ok(())
    }

    pub(super) async fn group_refresh(&mut self, client: &AdminClient) -> Result<()> {
        let Some(state) = &self.people.groups else {
            return Ok(());
        };
        if state.editing() {
            return Ok(());
        }
        let mut route = json!({"view":"groups","project":state.list["project"],"instance":state.list["instance"]});
        if !state.id().is_empty() {
            route["group_id"] = json!(state.id());
        }
        let mut fresh = Groups::load(client, &route).await?;
        fresh.filter.clone_from(&state.filter);
        fresh.archived = state.archived;
        // The work event for a local save may arrive before the next frame.
        // Preserve its receipt across the matching automatic refresh.
        if fresh.list["version"] == state.list["version"] {
            fresh.last_receipt.clone_from(&state.last_receipt);
        }
        self.people.groups = Some(fresh);
        self.reset();
        Ok(())
    }

    async fn group_operation(&mut self, client: &AdminClient) -> Result<()> {
        let state = self.people.groups.as_mut().ok_or("invalid_group_route")?;
        let mut request = state.pending.take().ok_or("missing_group_review")?;
        let response = client.secretary(request.clone()).await.map_err(|error| {
            if error.contains("stale_group") {
                tr(
                    "The team or orders changed. Esc, refresh and review again.",
                    "成员或工单已变化，请按 Esc 返回，刷新后重新核对。",
                )
                .to_string()
            } else {
                error
            }
        })?;
        if response["instance"] != state.list["instance"]
            || response["project"] != state.list["project"]
        {
            return Err("stale_project_instance".into());
        }
        if request["action"] == "groups.preview" {
            if !response["review_id"].is_string() {
                return Err("missing_group_review".into());
            }
            request["action"] = json!("groups.apply");
            request["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
            request["review_id"] = response["review_id"].clone();
            state.mode = Mode::Review {
                preview: response,
                apply: request,
            };
            self.selected = 0;
        } else {
            if response["request_id"] != request["request_id"] {
                return Err("invalid_group_receipt".into());
            }
            let mut route =
                json!({"project":state.list["project"],"instance":state.list["instance"]});
            if !state.id().is_empty() {
                route["group_id"] = response["group_id"].clone();
            }
            // Retain the approved request until reload completes, so a lost
            // reply or a disconnected refresh can be retried with the same ID.
            *state = Groups::load(client, &route).await?;
            self.selected = items(&state.list["groups"])
                .iter()
                .position(|g| g["group_id"] == response["group_id"] && state.id().is_empty())
                .unwrap_or_default();
            state.last_receipt = response["request_id"].as_str().map(str::to_owned);
            self.notice = format!(
                "{} · {}",
                tr("Saved", "已保存"),
                text(&response["request_id"])
            );
        }
        self.reset();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
