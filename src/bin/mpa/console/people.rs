//! The workspace owns only local, read-only Admin API snapshots. Crossing
//! into a model editor passes an exact assignment, never a project name alone.
use super::*;
mod filters;
mod groups;
mod rows;
use filters::Chooser;

const SECTIONS: [&str; 5] = ["summary", "orders", "runs", "appointments", "configuration"];
fn section_label(section: &str) -> &'static str {
    match section {
        "summary" => tr("Overview", "工作概况"),
        "orders" => tr("Orders", "工单列表"),
        "runs" => tr("Runs", "执行记录"),
        "appointments" => tr("Appointments", "任职"),
        "configuration" => tr("Configuration", "配置"),
        _ => tr("Directory", "人员目录"),
    }
}

#[derive(Clone)]
pub(super) struct Panel {
    query: Value,
    data: Value,
    editor: Option<Editor>,
    chooser: Option<Chooser>,
    groups: Option<groups::Groups>,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            query: json!({"action":"people.list"}),
            data: Value::Null,
            editor: None,
            chooser: None,
            groups: None,
        }
    }
}

fn request(query: Value, push: bool) -> Option<(Op, String)> {
    Some((Op::People, json!({"query":query,"push":push}).to_string()))
}

fn clear(query: &mut Value, keys: &[&str]) {
    if let Some(o) = query.as_object_mut() {
        for k in keys {
            o.remove(*k);
        }
    }
}

fn project(query: &mut Value, source: &Value) {
    clear(query, &["cursor", "project", "instance"]);
    if !text(&source["project"]).is_empty() {
        query["project"] = source["project"].clone();
        query["instance"] = source["instance"].clone();
    }
}

fn order_link(o: &Value) -> Option<(Op, String)> {
    if !o["order_id"].is_string() {
        return None;
    }
    Some((Op::Work,json!({"view":"order","project":o["project"],"instance":o["instance"],"order_id":o["order_id"]}).to_string()))
}

impl Panel {
    fn instance(&self) -> &Value {
        self.groups
            .as_ref()
            .map_or(&self.query["instance"], groups::Groups::instance)
    }

    pub(super) fn includes(&self, instance: &Value) -> bool {
        instance.is_string()
            && (self.instance() == instance
                || items(&self.data["projects"])
                    .iter()
                    .any(|p| p["instance"] == *instance))
    }

    fn section(&self) -> &str {
        if self.query["action"] == "people.list" {
            "directory"
        } else {
            self.query["section"].as_str().unwrap_or("summary")
        }
    }

    fn switch(&self, section: &str) -> Option<(Op, String)> {
        let mut q = self.query.clone();
        clear(&mut q, &["cursor", "state", "q", "from_ms"]);
        q["section"] = json!(section);
        request(q, self.section() == "summary" && section != "summary")
    }

    fn open(&self, row: &Row, index: usize) -> Option<(Op, String)> {
        let mut q = self.query.clone();
        if row.id == "next" {
            q["cursor"] = self.data["next_cursor"].clone();
            return request(q, true);
        }
        if row.id == "empty" {
            return None;
        }
        match self.section() {
            "directory" => {
                let p = items(&self.data["items"]).get(index)?;
                let mut query = json!({"action":"people.workspace","agent_id":p["id"],"identity":p["identity"]});
                project(&mut query, &q);
                request(query, true)
            }
            "summary" if row.id == "summary" => {
                order_link(&self.data["current"]).or_else(|| self.switch("orders"))
            }
            "summary" => self.switch(&row.id),
            "orders" | "runs" => order_link(items(&self.data["items"]).get(index)?),
            "appointments" => {
                let a = items(&self.data["appointments"]).get(index)?;
                project(&mut q, a);
                q["section"] = json!(if a["mode"] == "service" {
                    "configuration"
                } else {
                    "summary"
                });
                request(q, true)
            }
            "configuration" => {
                let a = items(&self.data["appointments"]).get(index)?;
                if !matches!(text(&a["status"]), "active" | "paused") {
                    return None;
                }
                let mut target = json!({"view":"appointment"});
                for key in [
                    "project",
                    "instance",
                    "agent_id",
                    "person_id",
                    "identity",
                    "appointment",
                    "mode",
                    "role",
                    "version",
                ] {
                    target[key] = a[key].clone();
                }
                Some((Op::Models, target.to_string()))
            }
            _ => None,
        }
    }
}

impl App {
    pub(super) fn people_rows(&self) -> Vec<Row> {
        self.people.rows()
    }

    pub(super) fn people_editing(&self) -> bool {
        self.people.editor.is_some()
            || self.people.chooser.is_some()
            || self
                .people
                .groups
                .as_ref()
                .is_some_and(groups::Groups::editing)
    }

    pub(super) fn people_paste(&mut self, value: &str) {
        if let Some(groups) = &mut self.people.groups {
            groups.paste(value);
            self.reset();
            return;
        }
        if let Some(editor) = &mut self.people.editor {
            editor.insert(value);
            self.reset();
        }
    }

    pub(super) fn people_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        if self.people.groups.is_some() {
            return self.group_key(key);
        }
        if let Some(mut editor) = self.people.editor.take() {
            match key.code {
                Esc => self.back_page(),
                Enter => {
                    let mut query = self.people.query.clone();
                    clear(&mut query, &["q", "cursor"]);
                    if !editor.text.trim().is_empty() {
                        query["q"] = json!(editor.text.trim());
                    }
                    self.back_page();
                    return request(query, false);
                }
                code => {
                    editor.edit(code);
                    self.people.editor = Some(editor);
                    self.reset();
                }
            }
            return None;
        }
        if let Some(chooser) = &self.people.chooser {
            match key.code {
                Esc => self.back_page(),
                Down => {
                    self.selected = (self.selected + 1).min(chooser.options.len().saturating_sub(1))
                }
                Up => self.selected = self.selected.saturating_sub(1),
                Home => self.selected = 0,
                End => self.selected = chooser.options.len().saturating_sub(1),
                Enter => {
                    let query = chooser.options.get(self.selected)?.1.clone();
                    self.back_page();
                    return request(query, false);
                }
                _ => (),
            }
            return None;
        }
        let section = self.people.section();
        let directory = section == "directory";
        let history = matches!(section, "runs" | "orders");
        let filter = match key.code {
            Char('p' | 'P') => Some("project"),
            Char('f' | 'F') if directory => Some("role"),
            Char('b' | 'B') if directory => Some("load"),
            Char('f' | 'F') if history => Some("state"),
            Char('t' | 'T') if history => Some("from_ms"),
            _ => None,
        };
        if let Some(key) = filter {
            self.push_page();
            self.people.chooser = Some(self.people.filter(key));
            self.selected = 0;
            self.reset();
            return None;
        }
        match key.code {
            Char('/') if directory || history => {
                self.push_page();
                let mut editor = Editor::default();
                editor.insert(text(&self.people.query["q"]));
                self.people.editor = Some(editor);
                self.selected = 0;
                self.reset();
            }
            Char('?') => {
                let help = if directory {
                    tr(
                        "Enter Open person · / Name or #ID\nP Project · F Role · B Workload · G Project groups",
                        "Enter 打开个人页 · / 姓名或编号\nP 工程 · F 职位 · B 负载 · G 工程小组",
                    )
                } else {
                    tr("← → Sections · 1 Overview · 2 Orders · 3 Runs · 4 Appointments · 5 Configuration\nP Project · G Groups · D Directory\nOrders and Runs · / Search · F State · T Time\nEnter opens an order or the selected appointment. Model edits require a preview.",
                        "← → 切换分区 · 1 工作概况 · 2 工单 · 3 执行记录 · 4 任职 · 5 配置\nP 工程 · G 小组 · D 人员目录\n工单与执行记录 · / 搜索 · F 状态 · T 时间\nEnter 打开工单或选中任职。模型变更需另行核对。")
                };
                let ask = if !directory && self.capability("work.links.v1") {
                    tr("\nA Ask in a project", "\nA 在工程中询问秘书")
                } else {
                    ""
                };
                self.dialog=Some(Dialog::Notice(format!("{help}{ask}\n{}",tr("X Clear filters · R Refresh · L 中文\nPgUp/PgDn Details · Esc Back · Tab Pages\nAdd someone in Conversation with /staff.","X 清除筛选 · R 刷新 · L English\nPgUp/PgDn 详情 · Esc 返回 · Tab 切页\n增员请到秘书对话输入 /staff。"))));
            }
            Char('x' | 'X') => {
                let mut q = self.people.query.clone();
                clear(&mut q, &["cursor", "q", "from_ms", "state", "load", "role"]);
                return request(q, false);
            }
            Char('d' | 'D') if !directory => return request(Panel::default().query, true),
            Char('g' | 'G') => return self.open_groups(),
            Char('a' | 'A') if !directory && self.capability("work.links.v1") => {
                let q = &self.people.query;
                if q["instance"].is_string() {
                    return Some((
                        Op::Work,
                        json!({"view":"ask","project":q["project"],"instance":q["instance"],
                    "agent_id":q["agent_id"],"identity":q["identity"]})
                        .to_string(),
                    ));
                }
                self.notice = tr("P Select a project first.", "请先按 P 选择工程。").into();
            }
            Left | Right if !directory => {
                let index = SECTIONS.iter().position(|s| *s == section)?;
                let delta = if key.code == Left {
                    SECTIONS.len() - 1
                } else {
                    1
                };
                return self
                    .people
                    .switch(SECTIONS[(index + delta) % SECTIONS.len()]);
            }
            Char(c @ '1'..='5') if !directory => {
                return self.people.switch(SECTIONS[c as usize - '1' as usize])
            }
            Enter => {
                return self
                    .people
                    .open(self.rows.get(self.selected)?, self.selected)
            }
            _ => (),
        }
        None
    }

    pub(super) async fn people_action(&mut self, client: &AdminClient, value: &str) -> Result<()> {
        let current = value.is_empty()
            || self
                .people
                .groups
                .as_ref()
                .is_some_and(groups::Groups::has_pending);
        let Err(error) = self.load_people(client, value).await else {
            return Ok(());
        };
        let removed =
            error.contains("stale_project_instance") || error.contains("project_not_found");
        let expired = removed
            || [
                "agent_not_found",
                "stale_person_identity",
                "person_not_in_project",
                "group_not_found",
                "unknown_work_order",
            ]
            .iter()
            .any(|key| error.contains(key));
        if !expired {
            return Err(error);
        }
        if current {
            if removed {
                self.nav.drop_project(self.people.instance());
            }
            self.people = Panel::default();
            self.back_page();
            self.notice = tr(
                "Object changed · back to a safe page · R refresh",
                "对象已变化，已返回上一层。按 R 刷新",
            )
            .into();
            return Ok(());
        }
        Err(tr(
            "The original person, project or group is unavailable. Refresh and reopen.",
            "原人员、工程或小组已失效，请刷新后重新打开。",
        )
        .into())
    }

    async fn load_people(&mut self, client: &AdminClient, value: &str) -> Result<()> {
        if value.is_empty() && self.people.groups.is_some() {
            return self.group_refresh(client).await;
        }
        let mut push = false;
        let query = if value.is_empty() {
            self.people.query.clone()
        } else {
            let route: Value = serde_json::from_str(value).map_err(|_| "invalid_people_link")?;
            match route["view"].as_str() {
                Some("groups" | "group_operation") => {
                    return self.group_action(client, &route).await
                }
                Some("person")
                    if route.as_object().is_some_and(|o| {
                        o.keys().all(|k| {
                            matches!(
                                k.as_str(),
                                "view" | "project" | "instance" | "agent_id" | "identity"
                            )
                        })
                    }) =>
                {
                    json!({"action":"people.workspace","project":route["project"],"instance":route["instance"],"agent_id":route["agent_id"],"identity":route["identity"]})
                }
                None if matches!(
                    text(&route["query"]["action"]),
                    "people.list" | "people.workspace"
                ) =>
                {
                    push = route["push"] == true;
                    route["query"].clone()
                }
                _ => {
                    return Err(tr(
                        "Invalid person link. Refresh and reopen.",
                        "人员链接已失效，请刷新后重新打开。",
                    )
                    .into())
                }
            }
        };
        let mut query = query;
        let mut result = client.secretary(query.clone()).await;
        if result
            .as_ref()
            .is_err_and(|e| e.contains("stale_people_cursor"))
            && query["cursor"].is_string()
        {
            clear(&mut query, &["cursor"]);
            result = client.secretary(query.clone()).await;
            self.notice = tr(
                "The list changed. Back at the first page.",
                "列表已变化，已回到首页。",
            )
            .into();
        }
        let data = result.map_err(|e| {
            if e.contains("invalid_secretary_request") {
                tr(
                    "Update the local daemon to use People.",
                    "请更新本机服务后再打开人员目录。",
                )
                .to_string()
            } else {
                e
            }
        })?;
        if !data["items"].is_array()
            || !items(&data["capabilities"])
                .iter()
                .any(|v| v == "people.workspace.v1")
        {
            return Err("people_workspace_unavailable".into());
        }
        if push {
            self.push_page();
        }
        self.people = Panel {
            query,
            data,
            ..Panel::default()
        };
        self.selected = 0;
        self.reset();
        Ok(())
    }

    pub(super) fn people_heading(&self) -> String {
        let panel = &self.people;
        if let Some(groups) = &panel.groups {
            return groups.heading();
        }
        if panel.editor.is_some() {
            return tr("Search", "搜索").into();
        }
        if let Some(chooser) = &panel.chooser {
            return chooser.title.clone();
        }
        let mut parts = vec![section_label(panel.section()).to_owned()];
        if panel.section() != "directory" {
            parts.push(rows::name(&panel.data["person"]));
        }
        parts.push(
            panel.query["project"]
                .as_str()
                .unwrap_or(tr("All", "全部"))
                .into(),
        );
        for key in ["q", "role", "load", "state"] {
            if let Some(s) = panel.query[key].as_str() {
                parts.push(rows::role(s).to_owned());
            }
        }
        parts.join(" · ")
    }

    // A long display name can otherwise push both the ID and the page
    // position out of the list border. Put the ID first in the fallback.
    pub(super) fn people_context(&self) -> Option<(&'static str, String)> {
        let panel = &self.people;
        if !panel.data.is_object() || self.people_editing() {
            return None;
        }
        let section = section_label(panel.section());
        let scope = panel.query["project"].as_str().unwrap_or(tr("All", "全部"));
        let identity = if panel.section() == "directory" {
            scope.to_owned()
        } else {
            format!("#{} · {scope}", text(&panel.data["person"]["id"]))
        };
        Some((section, identity))
    }

    pub(super) fn people_navigation(&self) -> Option<&'static str> {
        if !self.people.data.is_object() || self.people_editing() {
            return None;
        }
        Some(if self.people.section() == "directory" {
            tr("↑↓ Select  / Search  P Scope", "↑↓ 选择  / 搜索  P 工程")
        } else {
            tr("↑↓ Select  ←→ Views  P Scope", "↑↓ 选择  ←→ 分区  P 工程")
        })
    }

    pub(super) fn people_hints(&self, width: u16) -> String {
        if let Some(groups) = &self.people.groups {
            return groups.hints(self.capability("work.links.v1"), width);
        }
        if self.people_editing() {
            return tr("Enter Select  Esc Cancel", "Enter 选择  Esc 取消").into();
        }
        if self
            .rows
            .get(self.selected)
            .is_some_and(|row| row.id == "empty")
        {
            tr("X Clear  Esc Back  ? Help", "X 清筛选  Esc 返回  ? 帮助")
        } else {
            tr(
                "Enter Open  Esc Back  ? Help",
                "Enter 打开  Esc 返回  ? 帮助",
            )
        }
        .into()
    }
}

#[cfg(test)]
mod tests;
