//! A seat edit keeps a captured set of appointments. Changes to the model
//! are scoped to an exact login. Only an explicit switch can change it.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Edit,
    Groups,
    Hosts,
    Logins(bool),
    Bound,
    Sub,
}

struct Layer {
    page: Page,
    target: Value,
    ids: Vec<String>,
    query: String,
    index: usize,
}

enum Action {
    Discover,
    Effort,
    Manual,
    Native,
    Inherit,
    Sub,
    SubDefault,
    Clear,
    CancelPending,
    Saved,
    Hosts,
    Logins,
    Host(Value),
    Login(Value),
    Group(Vec<String>),
    Review,
    Catalog,
}
struct Item {
    label: String,
    action: Action,
}

#[derive(Default)]
pub(super) struct Flow {
    stack: Vec<Layer>,
    prior: BTreeSet<String>,
    staged: BTreeMap<String, Value>,
    by_model: bool,
    primary: Option<Value>,
    pub(super) saved: Option<Value>,
}

fn group_key(seat: &Value) -> Value {
    json!([seat["harness"], seat["source_ref"]])
}

impl Panel {
    pub(super) fn layered(&self) -> bool {
        self.layer().is_some()
    }

    fn layer(&self) -> Option<&Layer> {
        self.flow.stack.last()
    }

    pub(super) fn focus(&self) -> Option<Value> {
        self.layer().map(|layer| layer.target.clone())
    }

    pub(super) fn editing_ids(&self) -> Vec<String> {
        self.layer().map_or_else(
            || self.selected.iter().cloned().collect(),
            |p| p.ids.clone(),
        )
    }

    pub(super) fn edit_people(&mut self, prior: BTreeSet<String>) {
        self.flow = Flow {
            prior,
            ..Default::default()
        };
        let ids = self.editing_ids();
        let Some(first) = ids.first() else { return };
        let target = self.board["seats"][first].clone();
        let page = if !target["harness"].is_string() {
            Page::Hosts
        } else {
            Page::Edit
        };
        self.open_layer(page, target, ids);
    }

    fn open_layer(&mut self, page: Page, target: Value, ids: Vec<String>) {
        self.scroll = 0;
        self.flow.stack.push(Layer {
            page,
            target,
            ids,
            query: String::new(),
            index: 0,
        });
    }

    fn back(&mut self) {
        self.scroll = 0;
        self.flow.saved = None;
        if self.layer().is_some_and(|l| l.page == Page::Groups) {
            self.flow.staged.clear();
            self.flow.by_model = false;
        }
        if self.layer().is_some_and(|l| l.page == Page::Sub) {
            self.flow.primary = None;
            self.sub_model = None;
            self.sub_effort = None;
            self.clear_sub = false;
        }
        self.flow.stack.pop();
        if self.flow.stack.is_empty() {
            self.selected = std::mem::take(&mut self.flow.prior);
            self.flow = Flow::default();
            self.sub_model = None;
            self.clear_sub = false;
            self.sub_effort = None;
        }
    }

    fn groups(&self) -> Vec<Vec<String>> {
        self.scoped_groups(self.flow.by_model)
    }
    fn scoped_groups(&self, by_model: bool) -> Vec<Vec<String>> {
        let mut groups: Vec<Vec<String>> = vec![];
        for id in &self.selected {
            let seat = &self.board["seats"][id];
            if let Some(group) = groups.iter_mut().find(|g| {
                let first = &g[0];
                group_key(&self.board["seats"][first]) == group_key(seat)
                    && (!by_model || self.board["seats"][first]["model"] == seat["model"])
                    && (self.board["leader"] == *id) == (self.board["leader"] == *first)
            }) {
                group.push(id.clone());
            } else {
                groups.push(vec![id.clone()]);
            }
        }
        groups
    }

    fn mixed(&self) -> bool {
        self.layer().is_some_and(|p| p.page == Page::Edit) && self.groups().len() > 1
    }

    fn host_status(&self, h: &str) -> &'static str {
        if !self.installed.iter().any(|v| v.as_str() == h) {
            tr("not installed", "未安装")
        } else if h == "agy"
            && self.audience == Audience::Work
            && self.board["project_version"].is_object()
        {
            tr("snapshot needs Gemini", "快照限 Gemini")
        } else {
            tr("installed", "已安装")
        }
    }

    fn logins(&self, target: &Value) -> Vec<Value> {
        let h = &target["harness"];
        let mut choices = vec![json!({"harness":h})];
        choices.extend(
            items(&self.catalog["sources"])
                .iter()
                .filter(|s| s["harness"] == *h)
                .map(|s| json!({"harness":h,"source_ref":s["source_ref"]})),
        );
        if target["source_ref"].is_object()
            && !choices
                .iter()
                .any(|v| v["source_ref"] == target["source_ref"])
        {
            choices.push(target.clone());
        }
        choices
    }

    fn entries(&self, layer: &Layer) -> Vec<Item> {
        let mut rows = vec![];
        let mut add = |action: Action, label: &str| {
            rows.push(Item {
                action,
                label: label.to_owned(),
            })
        };
        let h = text(&layer.target["harness"]);
        match layer.page {
            Page::Edit | Page::Bound => {
                add(
                    Action::Discover,
                    if self.mixed() {
                        tr("Change model · keep each login", "修改模型 · 保留各自登录")
                    } else {
                        tr("Change model", "修改模型")
                    },
                );
                if layer.page == Page::Edit {
                    if !self.mixed() {
                        add(Action::Logins, tr("Switch login", "切换登录来源"));
                    }
                    add(Action::Hosts, tr("Switch harness", "切换 Harness"));
                    if self.supports_effort() {
                        add(Action::Effort, tr("Change effort", "修改推理强度"));
                    }
                }
                if !self.mixed() {
                    add(Action::Manual, tr("Enter model ID", "手填模型 ID"));
                    add(
                        Action::Native,
                        tr("Host default · keep login", "宿主默认 · 保留登录"),
                    );
                    if layer.page == Page::Edit {
                        add(
                            Action::Inherit,
                            tr("Inherit role defaults", "重新继承职位默认"),
                        );
                        if self.audience == Audience::Resident {
                            add(Action::Sub, tr("Change sub-model", "修改子模型"));
                            add(Action::SubDefault, tr("Clear sub-model", "清除子模型"));
                        }
                    }
                }
                if layer.page == Page::Edit {
                    if self.audience == Audience::Service {
                        add(Action::Clear, tr("Remove service model", "解除服务模型"));
                    }
                    if self.audience == Audience::Work
                        && layer
                            .ids
                            .iter()
                            .any(|id| self.board["pending_runtimes"][id].is_object())
                    {
                        add(
                            Action::CancelPending,
                            tr("Withdraw pending changes", "撤回待生效项"),
                        );
                    }
                    add(
                        Action::Catalog,
                        if self.appointment.is_some() {
                            tr("Choose a saved profile", "选择已有模型实例")
                        } else {
                            tr("Manage shared profiles", "管理共享实例")
                        },
                    );
                }
            }
            Page::Sub => {
                add(
                    Action::Sub,
                    tr("Choose a sub-model on this login", "使用此登录选择子模型"),
                );
                add(Action::SubDefault, tr("Clear sub-model", "清除子模型"));
            }
            Page::Groups => {
                for ids in self.groups() {
                    let s = &self.board["seats"][&ids[0]];
                    let marker = if ids.iter().all(|v| self.flow.staged.contains_key(v)) {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    let label = format!(
                        "{marker} {} · {} · {}#{}",
                        text(&s["harness"]),
                        describe_source(&self.catalog, &s["source_ref"]),
                        if self.flow.by_model {
                            format!(
                                "{} · ",
                                s["model"]
                                    .as_str()
                                    .unwrap_or(tr("Host default", "宿主默认"))
                            )
                        } else {
                            String::new()
                        },
                        ids.join(", #")
                    );
                    add(Action::Group(ids), &label);
                }
                add(
                    Action::Review,
                    tr("Review all selected seats", "核对全部已选人员"),
                );
            }
            Page::Hosts => {
                for host in HARNESSES {
                    let h = host.as_str();
                    add(
                        Action::Host(json!({"harness":h})),
                        &format!(
                            "{} {h} · {}",
                            if layer.target["harness"] == h {
                                "[x]"
                            } else {
                                "[ ]"
                            },
                            self.host_status(h)
                        ),
                    );
                }
            }
            Page::Logins(switching) => {
                if switching {
                    let first = &layer.ids[0];
                    let saved = &self.board["preferences"][first][h];
                    let label = if layer.ids.len() > 1 {
                        tr(
                            "Review individual preferences and defaults",
                            "核对各人偏好与默认值",
                        )
                        .to_owned()
                    } else if saved.is_object() {
                        format!("{} · {}", tr("Last choice", "上次选择"), display(saved))
                    } else {
                        let role = if self.board["leader"] == *first {
                            "leader"
                        } else {
                            "member"
                        };
                        let d = &self.board["runtime_defaults"][role][h];
                        if d["runtime"].is_object() {
                            format!("{} · {}", source(&d["source"]), display(&d["runtime"]))
                        } else {
                            tr("Review inherited defaults", "核对继承的默认值").to_owned()
                        }
                    };
                    add(Action::Saved, &label);
                }
                for login in self.logins(&layer.target) {
                    let same = layer
                        .ids
                        .iter()
                        .all(|id| group_key(&self.board["seats"][id]) == group_key(&login));
                    let note = if self.audience == Audience::Work
                        && self.board["project_version"].is_object()
                        && login["source_ref"]["kind"] == "agy-oauth"
                    {
                        tr(" · snapshot needs Gemini", " · 快照限 Gemini")
                    } else {
                        ""
                    };
                    let label = format!(
                        "{} {}{note}",
                        if same { "[x]" } else { "[ ]" },
                        describe_source(&self.catalog, &login["source_ref"])
                    );
                    add(Action::Login(login), &label);
                }
            }
        }
        let q = layer.query.to_lowercase();
        rows.retain(|v| v.label.to_lowercase().contains(&q));
        rows
    }

    pub(super) fn layer_paste(&mut self, s: &str) {
        if let Some(p) = self.flow.stack.last_mut() {
            p.query.extend(
                s.chars()
                    .filter(|c| !c.is_control())
                    .take(128usize.saturating_sub(p.query.chars().count())),
            );
            p.index = 0;
        }
    }

    fn usable(&mut self, target: &Value) -> bool {
        if !self.allowed(target) {
            return false;
        }
        if unavailable(&self.catalog, target) || target["disabled"] == true {
            self.message = tr(
                "Original login unavailable. Restore it or switch login.",
                "原登录不可用，请恢复来源或明确切换登录。",
            )
            .into();
            return false;
        }
        if !self
            .installed
            .iter()
            .any(|v| v.as_str() == text(&target["harness"]))
        {
            self.message = tr(
                "Host not detected. Install it or choose another.",
                "宿主未安装，请安装或另选。",
            )
            .into();
            return false;
        }
        true
    }

    fn candidates(&mut self, sub: bool) -> Option<Value> {
        if !self.usable(&self.current()) {
            return None;
        }
        if !self.supports_discovery() {
            self.manual_sub = sub;
            self.manual = Some(Editor::default());
            return None;
        }
        self.discover(sub, false)
    }

    fn current_effort(&mut self, seat: &Value) -> Option<Value> {
        if !self.usable(seat) {
            return None;
        }
        let Some(model) = seat["model"].as_str() else {
            self.message = tr(
                "Choose a model before setting effort.",
                "请先指定型号，再选推理强度。",
            )
            .into();
            return None;
        };
        let mut r = self.discover(false, false)?;
        r["selection"] = json!(model);
        Some(r)
    }

    fn choose_login(&mut self, login: Value, ids: Vec<String>) -> Option<Value> {
        if !self.usable(&login) {
            return None;
        }
        self.open_layer(Page::Bound, login, ids);
        self.candidates(false)
    }

    pub(super) fn layer_key(&mut self, key: KeyCode) -> Option<Value> {
        use KeyCode::*;
        let layer = self.layer()?;
        let items = self.entries(layer);
        let ids = layer.ids.clone();
        let target = layer.target.clone();
        let p = self.flow.stack.last_mut()?;
        match key {
            Esc => {
                self.back();
                if (self.joining.is_some() || self.appointment.is_some()) && !self.layered() {
                    return Some(json!({"action":"close"}));
                }
                return None;
            }
            Up | BackTab => {
                p.index = p.index.saturating_sub(1);
                return None;
            }
            Down | Tab => {
                p.index = (p.index + 1).min(items.len().saturating_sub(1));
                return None;
            }
            Home => {
                p.index = 0;
                return None;
            }
            End => {
                p.index = items.len().saturating_sub(1);
                return None;
            }
            PageDown => {
                self.scroll = self.scroll.saturating_add(2);
                return None;
            }
            PageUp => {
                self.scroll = self.scroll.saturating_sub(2);
                return None;
            }
            Backspace => {
                p.query.pop();
                p.index = 0;
                return None;
            }
            Char('?') => {
                self.inspect(help().into(), Value::Null);
                return None;
            }
            Char(c) => {
                self.layer_paste(&c.to_string());
                return None;
            }
            Enter => {}
            _ => return None,
        }
        let action = items.into_iter().nth(p.index)?.action;
        match action {
            Action::Effort if self.scoped_groups(true).len() > 1 => {
                self.flow.by_model = true;
                self.flow.staged.clear();
                self.open_layer(Page::Groups, target, ids)
            }
            Action::Effort => return self.current_effort(&target),
            Action::Discover if self.mixed() => {
                self.flow.by_model = false;
                self.flow.staged.clear();
                self.open_layer(Page::Groups, target, ids)
            }
            Action::Discover => return self.candidates(false),
            Action::Manual => {
                if self.usable(&target) {
                    self.manual = Some(Editor::default())
                }
            }
            Action::Native => {
                if self.usable(&target) {
                    return self.choose_model(None);
                }
            }
            Action::Sub => return self.candidates(true),
            Action::SubDefault => {
                self.sub_choice(None);
                return self.review_sub();
            }
            Action::Hosts => self.open_layer(Page::Hosts, target, ids),
            Action::Logins => self.open_layer(Page::Logins(false), target, ids),
            Action::Host(host) => {
                if !self.usable(&host) {
                    return None;
                }
                let h = text(&host["harness"]);
                let preferred = self.board["preferences"][&ids[0]][h].clone();
                let binding = if ids.len() == 1 && preferred.is_object() {
                    preferred
                } else {
                    host
                };
                self.open_layer(
                    Page::Logins(self.joining.is_some() || target["harness"].is_string()),
                    binding,
                    ids,
                );
            }
            Action::Login(row) => return self.choose_login(row, ids),
            Action::Group(subset) => {
                let seat = self.board["seats"][&subset[0]].clone();
                if self.flow.by_model {
                    self.open_layer(Page::Bound, seat.clone(), subset);
                    return self.current_effort(&seat);
                }
                return self.choose_login(seat, subset);
            }
            Action::Saved => return self.preview(json!({"harness":target["harness"]})),
            Action::Inherit => {
                return self.preview(json!({"harness":target["harness"],"inherit":true}))
            }
            Action::Clear => return self.preview(json!({"clear":true})),
            Action::CancelPending => return self.preview(json!({"cancel_pending":true})),
            Action::Review => {
                if !self
                    .selected
                    .iter()
                    .all(|id| self.flow.staged.contains_key(id))
                {
                    self.message = tr(
                        "Choose a model for every login first.",
                        "请先为每个来源选择型号。",
                    )
                    .into();
                    return None;
                }
                let changes: Vec<_> = self.flow.staged.values().collect();
                return Some(self.scoped("preview", json!({"changes":changes})));
            }
            Action::Catalog => {
                self.flow = Flow::default();
                self.profiles = true;
                self.index = 0;
            }
        }
        None
    }

    /// A different resident login must not inherit the previous account's
    /// secondary model. Keep the primary selection while reviewing both.
    pub(super) fn confirm_sub_login(&mut self, choice: &Value) -> bool {
        if self.audience != Audience::Resident
            || self.clear_sub
            || self.sub_model.is_some()
            || !self.layered()
            || self.flow.primary.is_some()
            || !self.supports_effort()
        {
            return false;
        }
        let explicit = if choice["profile_id"].is_string() {
            let Some(profile) = items(&self.catalog["profiles"]).iter().find(|p| {
                p["profile_id"] == choice["profile_id"] && p["revision"] == choice["revision"]
            }) else {
                self.message = tr("Profile changed. Refresh first.", "实例已变，请刷新。").into();
                return true;
            };
            Some(profile)
        } else if choice.get("model").is_some() {
            Some(choice)
        } else if choice["inherit"] == true || choice["harness"].is_string() {
            None
        } else {
            return false;
        };
        let ids = self.editing_ids();
        let h = text(&choice["harness"]);
        let mut next: Option<&Value> = None;
        let mut mixed = false;
        let mut review = false;
        for id in &ids {
            let pref = &self.board["preferences"][id][h];
            let saved = explicit.is_none() && choice["inherit"] != true && pref.is_object();
            let login = if let Some(primary) = explicit {
                primary
            } else if saved {
                pref
            } else {
                let role = if self.board["leader"] == *id {
                    "leader"
                } else {
                    "member"
                };
                let default = &self.board["runtime_defaults"][role][h];
                if let Some(error) = default["error"].as_str() {
                    self.message = error.into();
                    return true;
                }
                default
                    .get("runtime")
                    .filter(|v| v.is_object())
                    .unwrap_or(choice)
            };
            mixed |= next.is_some_and(|p| group_key(p) != group_key(login));
            let restoring = saved && self.board["sub_preferences"][id][h].is_object();
            review |= !restoring
                && self.board["sub_models"][id].is_string()
                && group_key(&self.board["seats"][id]) != group_key(login);
            next = Some(login);
        }
        if !review {
            return false;
        }
        if mixed {
            self.message = tr(
                "Select one login group at a time.",
                "请分别核对不同登录的成员。",
            )
            .into();
            return true;
        }
        let next = next.unwrap_or(choice).clone();
        self.flow.primary = Some(choice.clone());
        self.open_layer(Page::Sub, next, ids);
        true
    }

    pub(super) fn review_sub(&mut self) -> Option<Value> {
        self.layer()?;
        if let Some(primary) = self.flow.primary.clone() {
            return self.preview(primary);
        }
        let rows = self
            .editing_ids()
            .into_iter()
            .map(|id| {
                let s = &self.board["seats"][&id];
                let mut row = if s["profile_id"].is_string() {
                    json!({"agent":id,"profile_id":s["profile_id"],"revision":s["revision"]})
                } else {
                    json!({"agent":id,"harness":s["harness"],"model":s["model"]})
                };
                row["sub_model"] = json!(self.sub_model.as_ref().map(|(_, v)| v));
                if self.supports_effort() {
                    row["sub_effort"] = self.sub_effort.clone().unwrap_or(Value::Null);
                }
                row
            })
            .collect::<Vec<_>>();
        Some(self.scoped("preview", json!({"changes":rows})))
    }

    pub(super) fn stage_changes(&mut self, changes: Vec<Value>) -> Option<Value> {
        if let Some(target) = &self.joining {
            let mut row = changes.first()?.clone();
            if changes.len() != 1 || row["agent"] != target["agent"] {
                self.message = "stale_team_selection".into();
                return None;
            }
            if row["profile_id"].is_string() {
                row["harness"] = items(&self.catalog["profiles"]).iter().find(|p| {
                    p["profile_id"] == row["profile_id"] && p["revision"] == row["revision"]
                })?["harness"]
                    .clone();
            }
            return Some(json!({"action":"staffing.selection","choice":row}));
        }
        if changes.len() == self.selected.len() {
            return Some(self.scoped("preview", json!({"changes":changes})));
        }
        for row in changes {
            self.flow.staged.insert(text(&row["agent"]).to_owned(), row);
        }
        if self.layer().is_some_and(|p| p.page == Page::Sub) {
            self.back();
        }
        self.back();
        let groups = self.groups();
        let next = groups
            .iter()
            .position(|g| !self.flow.staged.contains_key(&g[0]))
            .unwrap_or(groups.len());
        if let Some(p) = self.flow.stack.last_mut() {
            p.query.clear();
            p.index = next;
        }
        None
    }

    pub(super) fn draw_layer(&self, f: &mut Frame, body: ratatui::layout::Rect) {
        let Some(p) = self.layer() else { return };
        let title = match p.page {
            Page::Edit | Page::Bound => tr("Change settings", "修改配置"),
            Page::Groups => tr("Keep each login", "保留各自登录"),
            Page::Hosts => tr("Choose harness", "选择宿主"),
            Page::Sub => tr("Review sub-model", "复核子模型"),
            Page::Logins(_) => tr("Choose login", "选择登录"),
        };
        let rows = self.entries(p);
        let label = format!("{title}  /{}", p.query);
        let [list, detail] = if body.width < 82 {
            Layout::vertical([Constraint::Percentage(58), Constraint::Percentage(42)]).areas(body)
        } else {
            Layout::horizontal([Constraint::Percentage(47), Constraint::Percentage(53)]).areas(body)
        };
        if rows.is_empty() {
            f.render_widget(
                Paragraph::new(tr("No match · Backspace", "无匹配 · 退格修改"))
                    .block(Block::bordered().title(label)),
                list,
            )
        } else {
            f.render_stateful_widget(
                List::new(rows.iter().map(|r| r.label.as_str()))
                    .block(Block::bordered().title(label))
                    .highlight_symbol("› ")
                    .highlight_style(Style::new().black().on_cyan().bold()),
                list,
                &mut ListState::default().with_selected(Some(p.index)),
            );
        }
        let mut lines = vec![];
        if let Some(chosen) = rows.get(p.index) {
            lines.push(chosen.label.clone());
        }
        if !self.mixed() && p.page != Page::Groups {
            lines.push(format!(
                "{} · {}",
                text(&p.target["harness"]),
                describe_source(&self.catalog, &p.target["source_ref"])
            ));
        }
        for id in &p.ids {
            lines.push(format!(
                "{}  {}",
                person(&self.board, id),
                display(&self.board["seats"][id])
            ));
            if let Some(message) = self.board["runtime_errors"][id].as_str() {
                lines.push(message.to_owned())
            }
            if let Some(row) = self.flow.staged.get(id) {
                lines.push(format!("→ {row}"));
            }
        }
        f.render_widget(
            Paragraph::new(lines.join("\n"))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(tr("Selection", "已选范围")))
                .scroll((self.scroll, 0)),
            detail,
        );
    }
}
