//! A work page owns one bounded, read-only snapshot. Operations that need a
//! fresh review are handed to the original project UI in a separate scope.
use super::*;
mod activity;
mod rows;
pub(super) use rows::{label, reason};
#[cfg(test)]
mod tests;
use conversation::Section;

#[derive(Clone, Default)]
pub(super) struct Panel {
    request: Value,
    pub(super) snapshot: Value,
    open: Option<Section>,
    pub(super) search: Option<Editor>,
}

fn request(view: &str, scope: &Value) -> Value {
    let mut query = json!({"view":view});
    if view != "projects" {
        query["project"] = scope["project"].clone();
        query["instance"] = scope["instance"].clone();
    }
    query
}

fn dispatch(value: Value) -> Option<(Op, String)> {
    let op = match text(&value["view"]) {
        "groups" | "person" => Op::People,
        "" => return None,
        _ => Op::Work,
    };
    Some((op, value.to_string()))
}

impl Panel {
    fn view(&self) -> &str {
        text(&self.snapshot["view"])
    }
    fn can_staff(&self) -> bool {
        self.view() == "team"
            && self.snapshot["staffing_available"] != false
            && text(&self.request["query"]).is_empty()
            && self.request.get("goal").is_none()
    }

    fn search_query(&self) -> Value {
        if matches!(self.view(), "project" | "order") {
            request("orders", &self.snapshot)
        } else {
            self.request.clone()
        }
    }

    fn next(&self) -> Option<Value> {
        let cursor = self.snapshot.get("cursor")?;
        let mut req = self.request.clone();
        req["cursor"] = cursor.clone();
        Some(req)
    }
}

impl App {
    pub(super) fn work_shortcut(&self, section: Section) -> Option<(Op, String)> {
        let view = match section {
            Section::Team => "team",
            Section::Orders => "orders",
            Section::Meetings => "meeting",
            _ => return None,
        };
        if self.project.is_empty() {
            return dispatch(json!({"view":"projects","open":view}));
        }
        dispatch(
            json!({"view":view,"project":self.project,"instance":self.data["board"]["instance"]}),
        )
    }

    pub(super) fn work_editing(&self) -> bool {
        self.work.search.is_some()
    }

    pub(super) fn work_paste(&mut self, value: &str) {
        if let Some(input) = &mut self.work.search {
            input.insert(value);
        }
    }

    pub(super) fn work_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        if let Some(editor) = &mut self.work.search {
            match key.code {
                Esc => self.work.search = None,
                Enter => {
                    if editor.text.len() > 256 {
                        self.notice = tr("Search up to 256 bytes", "搜索最多 256 字节").into();
                        return None;
                    }
                    let value = editor.text.trim().to_owned();
                    self.work.search = None;
                    let mut req = self.work.search_query();
                    req.as_object_mut()?.remove("cursor");
                    req["query"] = json!(value);
                    req["replace"] = json!(true);
                    return dispatch(req);
                }
                _ => editor.edit(key.code),
            }
            return None;
        }
        let snap = &self.work.snapshot;
        match key.code {
            Char('?') => {
                self.dialog = Some(Dialog::Notice(
                    self.work.help(self.capability("work.links.v1")),
                ))
            }
            Char(c) if snap["historical"] == true && !matches!(c, 'n' | 'N') => return None,
            Char('c' | 'C') if !self.work.view().is_empty() => return self.begin(Op::Coordination),
            Char('/')
                if matches!(
                    self.work.view(),
                    "projects" | "project" | "team" | "orders" | "order"
                ) =>
            {
                let mut editor = Editor::default();
                editor.insert(text(&self.work.request["query"]));
                self.work.search = Some(editor);
            }
            Char('n' | 'N') | Right => return dispatch(self.work.next()?),
            Left => {
                self.back_page();
                return Some((Op::Refresh, String::new()));
            }
            Char('x' | 'X') => {
                return dispatch(request(
                    if self.work.view() == "projects" {
                        "projects"
                    } else {
                        "project"
                    },
                    snap,
                ))
            }
            Char('b' | 'B' | 'd' | 'D') if !self.work.view().is_empty() => {
                let attention = matches!(key.code, Char('b' | 'B'));
                let mut req = if self.work.view() == "projects" {
                    request("projects", snap)
                } else {
                    request(if attention { "orders" } else { "decisions" }, snap)
                };
                if req["view"] == self.work.view() {
                    for key in ["query", "owner", "identity", "goal", "parent"] {
                        if let Some(value) = self.work.request.get(key) {
                            req[key] = value.clone();
                        }
                    }
                }
                if attention || self.work.view() == "projects" {
                    req["filter"] = json!(if attention { "attention" } else { "decisions" });
                }
                return dispatch(req);
            }
            Char('a' | 'A') if self.capability("work.links.v1") && !self.work.view().is_empty() => {
                let owner = if self.work.view() == "projects" {
                    items(&snap["items"]).get(self.selected)?
                } else {
                    snap
                };
                let mut req = request("ask", owner);
                let row = &snap["items"][self.selected];
                if self.work.view() == "order" {
                    req["order_id"] = snap["order"]["id"].clone();
                } else if row["kind"] == "meeting" {
                    req["meeting_id"] = row["id"].clone();
                } else if row["kind"] == "order" {
                    req["order_id"] = row["id"].clone();
                } else if self.work.view() == "team" && row["identity"].is_string() {
                    req["agent_id"] = row["agent_id"].clone();
                    req["identity"] = row["identity"].clone();
                } else if let Some(id) = self.work.request["order_id"].as_str().or_else(|| {
                    row["order_id"]
                        .as_str()
                        .filter(|id| row["kind"] != "event" || id.starts_with("WO-"))
                }) {
                    req["order_id"] = json!(id);
                }
                return dispatch(req);
            }
            Char('g' | 'G')
                if self.capability("work.groups.v1") && snap["instance"].is_string() =>
            {
                let mut req = request("groups", snap);
                if self.work.view() == "order" {
                    req["order_id"] = snap["order"]["id"].clone();
                }
                return dispatch(req);
            }
            Char('+') if self.work.can_staff() => return dispatch(request("arrange", snap)),
            Char('m' | 'M') if self.work.can_staff() && self.staffing_supported() => {
                return dispatch(request("staff", snap))
            }
            Char('t' | 'T') if snap["instance"].is_string() => {
                return dispatch(request("team", snap))
            }
            Char('o' | 'O') if snap["instance"].is_string() => {
                return dispatch(request("orders", snap))
            }
            Enter => {
                let entry = self.work.entries(self).into_iter().nth(self.selected)?;
                if entry.target.is_null() {
                    self.dialog = Some(Dialog::Notice(entry.row.detail));
                } else {
                    return dispatch(entry.target);
                }
            }
            _ => (),
        }
        None
    }

    pub(super) async fn work_action(
        &mut self,
        client: &AdminClient,
        value: &str,
        crossing: bool,
    ) -> Result<()> {
        if !self.capability("work.overview.v1") {
            self.work = Panel::default();
            self.reset();
            return Ok(());
        }
        let mut req = if value.is_empty() {
            if self.work.request.is_object() {
                self.work.request.clone()
            } else {
                json!({"view":"projects"})
            }
        } else {
            serde_json::from_str(value).map_err(|_| "invalid_work_query")?
        };
        let view = text(&req["view"]).to_owned();
        let open = if view == "projects" {
            match text(&req["open"]) {
                "team" => Some(Section::Team),
                "orders" => Some(Section::Orders),
                "meeting" => Some(Section::Meetings),
                _ if value.is_empty() || req["replace"] == true || req["cursor"].is_object() => {
                    self.work.open
                }
                _ => None,
            }
        } else {
            None
        };
        let replace = crossing || req["replace"] == true && self.work.view() == view;
        let params = req.as_object_mut().ok_or("invalid_work_query")?;
        params.remove("open");
        params.remove("replace");
        req["action"] = json!("work.overview");
        let mut snapshot = client.secretary(req.clone()).await;
        if snapshot
            .as_ref()
            .is_err_and(|s| s.contains("work_cursor_expired"))
        {
            req.as_object_mut().unwrap().remove("cursor");
            snapshot = client.secretary(req.clone()).await;
            self.notice = tr("List changed · first page", "列表已变化，已回到首页").into();
        }
        let snapshot = match snapshot {
            Err(e)
                if value.is_empty()
                    && [
                        "stale_project_instance",
                        "project_not_found",
                        "unknown_goal",
                        "unknown_work_order",
                        "work_identity_changed",
                    ]
                    .iter()
                    .any(|reason| e.contains(reason)) =>
            {
                if e.contains("stale_project_instance") || e.contains("project_not_found") {
                    self.nav.drop_project(&self.work.snapshot["instance"]);
                }
                self.work = Panel::default();
                self.back_page();
                self.notice = tr(
                    "Object changed · returned to previous page · R refresh",
                    "对象已变化，已返回上一层。按 R 刷新",
                )
                .into();
                return Ok(());
            }
            other => other?,
        };
        if snapshot["view"] != view
            || !snapshot["items"].is_array()
            || (view != "projects"
                && (req["instance"] != snapshot["instance"]
                    || req["project"] != snapshot["project"]))
        {
            return Err(tr("Project changed · reopen", "工程已变化，请重新打开").into());
        }
        let current = &self.work.snapshot;
        if current["instance"].is_string()
            && current["instance"] == snapshot["instance"]
            && current["version"].as_u64() > snapshot["version"].as_u64()
        {
            return Err(tr("Stale snapshot · refresh", "数据已过期，请刷新").into());
        }
        if !value.is_empty()
            && !replace
            && self.work.request.is_object()
            && self.work.request != req
        {
            self.push_page();
        }
        self.work = Panel {
            request: req,
            snapshot,
            open,
            search: None,
        };
        self.selected = 0;
        self.reset();
        Ok(())
    }

    pub(super) fn work_rows(&self) -> Vec<Row> {
        self.work.entries(self).into_iter().map(|e| e.row).collect()
    }

    pub(super) fn work_heading(&self) -> String {
        let mut title = if self.work.open.is_some() {
            tr("Choose project", "选择工程").into()
        } else {
            rows::label(self.work.view()).to_owned()
        };
        if self.work.snapshot["historical"] == true {
            title.push_str(tr(" · Aborted · Read only", " · 已中止 · 只读"));
        }
        for key in ["filter", "query"] {
            if let Some(s) = self.work.request[key].as_str().filter(|s| !s.is_empty()) {
                title.push_str(&format!(
                    " · {}",
                    if key == "filter" { rows::label(s) } else { s }
                ));
            }
        }
        title
    }

    // Keep actions such as “Next page” and “Groups” out of task and
    // membership counts. A trailing + means there are more records.
    pub(super) fn work_count(&self) -> Option<String> {
        if matches!(self.work.view(), "" | "project" | "order") {
            return None;
        }
        let n = items(&self.work.snapshot["items"]).len();
        if n == 0 {
            return Some("0".into());
        }
        let page = if self.work.snapshot["cursor"].is_object() {
            "+"
        } else {
            ""
        };
        if self.selected >= n {
            return Some(format!("{n}{page}"));
        }
        Some(format!("{}/{n}{page}", self.selected + 1))
    }

    pub(super) fn work_hints(&self, compact: bool) -> String {
        if self.work_editing() {
            return tr("Enter Search  Esc Cancel", "Enter 搜索  Esc 取消").into();
        }
        if self.work.can_staff() {
            let add = if self.staffing_supported() {
                tr("+ Add M Pick", "+ 增员 M 手选")
            } else {
                tr("+ Add", "+ 增员")
            };
            if compact {
                let next = if self.work.next().is_some() {
                    " →"
                } else {
                    ""
                };
                return format!("{add} Enter{next} Esc ? {}", tr("Help", "帮助"));
            }
            let rest = if self.work.next().is_some() {
                tr(
                    "Enter Open  → Next  Esc Back  ?",
                    "Enter 打开  → 下页  Esc 返回  ?",
                )
            } else {
                tr(
                    "Enter Open  / Search  Esc Back  ?",
                    "Enter 打开  / 搜索  Esc 返回  ?",
                )
            };
            return format!("{add}  {rest}");
        }
        if self.work.next().is_some() {
            if compact {
                return tr(
                    "Enter Open →Next Esc Back ? Help",
                    "Enter 打开 →下页 Esc 返回 ? 帮助",
                )
                .into();
            }
            return tr(
                "Enter Open  → Next  Esc Back  ? Help",
                "Enter 打开 → 下页 Esc 返回 ? 帮助",
            )
            .into();
        }
        if self.work.snapshot["historical"] == true
            || !matches!(
                self.work.view(),
                "projects" | "project" | "team" | "order" | "orders"
            )
        {
            if compact {
                return tr(
                    "Enter Open  Esc Back  ? Help",
                    "Enter 打开  Esc 返回  ? 帮助",
                )
                .into();
            }
            return tr(
                "Enter Open  R Refresh  Esc Back  ? Help",
                "Enter 打开 R 刷新 Esc 返回 ? 帮助",
            )
            .into();
        }
        if compact {
            return tr(
                "Enter Open /Find Esc Back ? Help",
                "Enter 打开 /搜索 Esc 返回 ? 帮助",
            )
            .into();
        }
        tr(
            "Enter Open  / Search  Esc Back  ? Help",
            "Enter 打开 / 搜索 Esc 返回 ? 帮助",
        )
        .into()
    }
}

impl Panel {
    fn help(&self, ask: bool) -> String {
        if self.snapshot["historical"] == true {
            let mut help = tr(
                "Project aborted. Evidence is read-only.\n↑↓ Choose · Enter Open · Esc Back\nPgUp/PgDn Details · R Refresh",
                "工程已中止，仅可查阅历史证据。\n↑↓ 选择 · Enter 打开 · Esc 返回\nPgUp/PgDn 查看详情 · R 刷新",
            ).to_owned();
            if self.next().is_some() {
                help.push_str(tr("\n→ Next page", "\n→ 下页"));
            }
            return help;
        }
        if self.view().is_empty() {
            return tr(
                "Work needs a newer daemon. R Refresh · Esc Conversation · mpa --legacy",
                "工作看板需要更新本机服务。R 刷新 · Esc 对话 · mpa --legacy",
            )
            .into();
        }
        let mut rows = vec![
            tr(
                "↑↓ Choose · Enter Open · Esc Back",
                "↑↓ 选择 · Enter 打开 · Esc 返回",
            ),
            tr(
                "PgUp/PgDn Details · Home/End First/last",
                "PgUp/PgDn 查看详情 · Home/End 首尾",
            ),
            tr(
                "C Schedule · wait, reorder or add staff. A manager is optional.",
                "C 协调 · 等待、调序或补员，无总经理也可由你办理。",
            ),
            tr(
                "B Blockers and failures · D Your decisions",
                "B 阻塞与失败 · D 待你处理",
            ),
            tr(
                "R Refresh or reconnect · X Overview",
                "R 刷新或重连 · X 返回概况",
            ),
            tr(
                "Tab/Shift+Tab Pages · L 中文 · Q Quit",
                "Tab/Shift+Tab 切页 · L English · Q 退出",
            ),
        ];
        if matches!(
            self.view(),
            "projects" | "project" | "order" | "orders" | "team"
        ) {
            rows.push(tr(
                "/ Search · empty search clears the filter",
                "/ 搜索 · 提交空搜索清除筛选",
            ));
        }
        if self.can_staff() {
            rows.push(tr(
                "+ Draft a request · M Pick people if available",
                "+ 起草增员请求 · 支持手选时可按 M",
            ));
        }
        if self.view() == "projects" {
            rows.push(tr("◆ Your decisions · ! Issues", "◆ 待我处理 · ! 需关注"));
        }
        if self.next().is_some() {
            rows.push(tr("→ Next page · ← Back", "→ 下一页 · ← 返回"));
        }
        if self.snapshot["instance"].is_string() {
            rows.push(tr("T Team · O Tasks", "T 团队 · O 工单"));
        }
        if ask {
            rows.push(tr("A Ask the secretary locally", "A 在本机追问秘书"));
        }
        rows.push(tr(
            "Opening a page never starts a run. Review changes in the linked project.",
            "查看不会开工。修改须进入对应工程核对。",
        ));
        rows.join("\n")
    }
}
