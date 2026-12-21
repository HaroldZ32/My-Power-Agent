//! Read-only discovery. Dropping the picker cancels its client wait, so a
//! response can only update the same login, scene and role that opened it.
use super::*;
use agent_channel::tui::model_picker::{MenuEvent, ModelMenu, OptionRow};
use tokio::task::JoinSet;
mod levels;
use levels::Levels;

pub(super) struct Picker {
    menu: ModelMenu,
    request: Value,
    tasks: JoinSet<Result<Value>>,
    rows: Vec<OptionRow>,
    choices: Vec<String>,
    records: Vec<Value>,
    explicit: bool,
    assigned_level: Value,
    levels: Option<Levels>,
    assigned: Option<String>,
    target: String,
    status: String,
}

fn scope(value: &Value) -> &'static str {
    match text(value) {
        "complete" => tr("Complete", "完整列表"),
        "partial" => tr("Partial", "部分候选"),
        "current_only" => tr("Current only", "仅当前值"),
        "unsupported" => tr("Unsupported", "不支持"),
        _ => tr("Unavailable", "不可用"),
    }
}

impl Picker {
    fn new(request: Value, menu: ModelMenu) -> Self {
        Self {
            request,
            menu,
            tasks: JoinSet::new(),
            rows: vec![],
            choices: vec![],
            records: vec![],
            explicit: false,
            assigned_level: Value::Null,
            levels: None,
            assigned: None,
            target: String::new(),
            status: tr("Loading… Esc Back", "加载中… Esc 返回").into(),
        }
    }
    fn complete(&mut self, response: Result<Value>) {
        let v = match response {
            Ok(v) => v,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let r = &self.request;
        if [
            "source_ref",
            "instance",
            "role",
            "scene",
            "harness",
            "selection",
        ]
        .iter()
        .any(|k| v[*k] != r[*k])
            || items(&v["models"]).iter().any(|row| {
                row["source_ref"] != r["source_ref"]
                    || row["harness"] != r["harness"]
                    || row["selection"].as_str().is_none_or(str::is_empty)
            })
        {
            self.status = tr(
                "Login or project changed. Reopen.",
                "来源或项目已变，请重新打开。",
            )
            .into();
            return;
        }
        self.status = format!(
            "{} {} {}",
            scope(&v["scope"]),
            text(&v["host_version"]),
            text(&v["reason"])
        );
        if matches!(text(&v["scope"]), "complete" | "partial" | "current_only") {
            let mut variants = BTreeSet::new();
            let focus = r["selection"].as_str();
            let exact_focus = focus
                .is_some_and(|id| items(&v["models"]).iter().any(|row| row["selection"] == id));
            for m in items(&v["models"]) {
                let cap = &m["effort"];
                let is_family = self.explicit && cap["kind"] == "variant";
                if self.explicit
                    && focus.is_some_and(|id| {
                        m["selection"] == id
                            || !exact_focus
                                && r["harness"] == "pi"
                                && id.rsplit_once(':').is_some_and(|(base, level)| {
                                    m["selection"] == base
                                        && items(&cap["levels"]).contains(&json!(level))
                                })
                    })
                {
                    self.levels = Some(Levels::from_row(
                        m,
                        self.assigned.as_deref(),
                        &self.assigned_level,
                    ));
                }
                if is_family && !variants.insert(json!([m["provider"], cap["base"]]).to_string()) {
                    continue;
                }
                let selection = text(&m["selection"]);
                self.rows.push(OptionRow {
                    key: json!([r["harness"], r["source_ref"], m["provider"], selection])
                        .to_string(),
                    label: if is_family {
                        text(&cap["base"])
                    } else {
                        m["display_name"].as_str().unwrap_or(selection)
                    }
                    .to_owned(),
                    detail: selection.to_owned(),
                    provider: text(&m["provider"]).to_owned(),
                    current: self
                        .assigned
                        .as_deref()
                        .map_or(m["current"] == true, |assigned| {
                            assigned == selection
                                || is_family
                                    && (cap["default_selection"] == assigned
                                        || cap["variants"].as_object().is_some_and(|vars| {
                                            vars.values().any(|id| id == assigned)
                                        }))
                        }),
                    recent: m["verified_ms"].as_i64().map(|v| v.to_string()),
                    compatible: Some(true),
                });
                self.choices.push(selection.to_owned());
                self.records.push(m.clone());
            }
            if focus.is_some() && self.levels.is_none() {
                self.rows.clear();
                self.choices.clear();
                self.records.clear();
                self.status = tr(
                    "Current model missing. F5 to refresh, Esc to reselect.",
                    "找不到当前型号，F5 刷新或 Esc 返回重选。",
                )
                .into();
            }
        }
    }
    pub(super) fn draw(&self, f: &mut Frame, catalog: &Value) {
        let req = &self.request;
        let source = format!(
            "{}{} {} · {}",
            self.target,
            text(&req["harness"]),
            text(&req["role"]),
            describe_source(catalog, &req["source_ref"])
        );
        if let Some(levels) = &self.levels {
            levels.menu.draw(
                f,
                &levels.rows,
                &format!(
                    "{} · {} · {source}",
                    tr("Effort", "推理强度"),
                    levels.selected
                ),
                &levels.status,
                language::CHINESE.load(std::sync::atomic::Ordering::Relaxed),
            );
            return;
        }
        self.menu.draw(
            f,
            &self.rows,
            &source,
            &self.status,
            language::CHINESE.load(std::sync::atomic::Ordering::Relaxed),
        );
    }
    pub(super) fn paste(&mut self, value: &str) {
        if let Some(l) = &mut self.levels {
            l.menu.paste(value);
        } else {
            self.menu.paste(value);
        }
    }
}

fn binding(v: &Value) -> Value {
    json!({"harness":v["harness"],"source_ref":v["source_ref"]})
}

impl Panel {
    pub(super) fn start(&mut self, client: &AdminClient, request: Value) {
        let menu = self.picker.take().map(|p| p.menu).unwrap_or_default();
        let mut picker = Picker::new(request.clone(), menu);
        picker.explicit = self.supports_effort();
        let ids = self.editing_ids();
        if self.layered() || self.audience == Audience::Service {
            let target = self.current();
            if let Some(first) = ids.first() {
                let seat = &self.board["seats"][first];
                let sub = request["role"] == "subagent";
                let chosen = |id: &str| {
                    if sub {
                        self.board["sub_models"][id].as_str()
                    } else {
                        self.board["seats"][id]["model"].as_str()
                    }
                };
                if binding(seat) == binding(&target)
                    && ids.iter().all(|k| chosen(k) == chosen(first))
                {
                    picker.assigned = chosen(first).map(str::to_owned);
                    let level = |id: &str| {
                        if sub {
                            &self.board["sub_efforts"][id]
                        } else {
                            &self.board["seats"][id]["effort"]
                        }
                    };
                    if ids.iter().all(|k| level(k) == level(first)) {
                        picker.assigned_level = level(first).clone();
                    }
                }
                picker.target = if ids.len() == 1 {
                    format!("#{first} · ")
                } else {
                    format!("{} {} · ", ids.len(), tr("selected", "已选"))
                };
            }
        }
        let client = client.clone();
        picker.tasks.spawn(async move {
            tokio::time::timeout(Duration::from_secs(25), client.models(request))
                .await
                .map_err(|_| tr("Timed out. F5 retry", "超时。F5 重试").to_owned())?
        });
        self.picker = Some(picker);
    }

    pub(in crate::console) fn loading(&self) -> bool {
        self.picker.as_ref().is_some_and(|p| !p.tasks.is_empty())
    }
    pub(in crate::console) fn poll_discovery(&mut self) -> bool {
        let Some(picker) = self.picker.as_mut() else {
            return false;
        };
        let Some(result) = picker.tasks.try_join_next() else {
            return false;
        };
        picker.complete(result.unwrap_or_else(|_| Err("discovery_interrupted".into())));
        true
    }
    pub(super) fn sub_choice(&mut self, value: Option<String>) {
        self.sub_effort = None;
        self.clear_sub = value.is_none();
        self.sub_model = value.map(|id| (binding(&self.current()), id));
        self.message = tr(
            "Sub-model staged. Enter to review both models.",
            "子模型已暂存，回车核对主子模型。",
        )
        .into();
    }
    pub(super) fn check_sub(&self, preview: &Value) -> Result<()> {
        if let Some((source, _)) = &self.sub_model {
            if items(&preview["effects"])
                .iter()
                .any(|e| binding(&e["new"]) != *source)
            {
                return Err(tr(
                    "Login changed. Choose or clear the sub-model again.",
                    "主模型来源变更，请重新选择或清空子模型。",
                )
                .into());
            }
        }
        Ok(())
    }

    pub(in crate::console) fn input(&mut self, key: KeyEvent) -> Option<Value> {
        let Some(p) = self.picker.as_mut() else {
            return self.key(key.code);
        };
        let sub = p.request["role"] == "subagent";
        if let Some(levels) = &mut p.levels {
            match levels.menu.key(key, &levels.rows) {
                MenuEvent::Pick(i) => {
                    let (model, effort) = levels.choices.get(i)?.clone();
                    self.picker = None;
                    return self.apply_selection(model, sub, Some(effort));
                }
                MenuEvent::Refresh => {
                    let mut r = p.request.clone();
                    r["selection"] = json!(levels.selected);
                    r["refresh"] = json!(true);
                    return Some(r);
                }
                MenuEvent::Cancel if p.request["selection"].is_string() => self.picker = None,
                MenuEvent::Cancel => p.levels = None,
                _ => {}
            }
            return None;
        }
        match p.menu.key(key, &p.rows) {
            MenuEvent::Stay => {}
            MenuEvent::Refresh => {
                let mut r = p.request.clone();
                r["refresh"] = json!(true);
                return Some(r);
            }
            MenuEvent::Pick(i) => {
                let selected = p.choices.get(i)?.clone();
                let row = p.records.get(i)?;
                if p.explicit {
                    if matches!(text(&row["effort"]["kind"]), "parameter" | "variant") {
                        p.levels = Some(Levels::from_row(
                            row,
                            p.assigned.as_deref(),
                            &p.assigned_level,
                        ));
                        return None;
                    }
                    if p.request["harness"] == "dsh" && row["effort"]["kind"] != "unsupported" {
                        let mut r = p.request.clone();
                        r["selection"] = json!(selected);
                        r["refresh"] = json!(true);
                        return Some(r);
                    }
                }
                self.picker = None;
                return self.apply_selection(selected, sub, None);
            }
            MenuEvent::Manual if p.request["selection"].is_null() => {
                self.picker = None;
                if let Some(f) = &mut self.form {
                    f.index = 3;
                } else {
                    self.manual_sub = sub;
                    self.manual = Some(Editor::default());
                }
            }
            MenuEvent::Manual => {}
            MenuEvent::Cancel => self.picker = None,
        }
        None
    }

    fn apply_selection(
        &mut self,
        selected: String,
        sub: bool,
        effort: Option<Value>,
    ) -> Option<Value> {
        if let Some(f) = &mut self.form {
            f.fields[3] = Editor::default();
            f.fields[3].insert(&selected);
            f.index = 3;
            f.picked = true;
            if let Some(level) = effort {
                f.level = Some((selected, level));
            } else if f.level.as_ref().is_some_and(|(old, _)| old != &selected) {
                f.level = None;
            }
            None
        } else if sub {
            self.sub_choice(Some(selected));
            self.sub_effort = effort;
            self.review_sub()
        } else {
            self.choose_setting(Some(selected), effort)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyCode::*;
    fn panel() -> Panel {
        let source = json!({"kind":"pi","source_id":"one","revision":3});
        let mut p = Panel {
            profiles: true,
            board: json!({"instance":"uid","version":2,"project_version":{"revision":1}}),
            catalog: json!({"version":2,"capabilities":["models.discover.v1","model.sources.v1"],"profiles":[],
            "sources":[{"harness":"pi","available":true,"alias":"same","source_ref":source}]}),
            installed: vec![HarnessKind::Pi],
            project: "app".into(),
            index: HARNESSES.len(),
            ..Default::default()
        };
        p.selected.insert("2".into());
        p
    }
    fn picker(p: &mut Panel, sub: bool) -> Picker {
        let r = p.discover(sub, false).unwrap();
        let mut picker = Picker::new(r.clone(), ModelMenu::default());
        let mut v = r;
        v["scope"] = json!("partial");
        v["models"] =
            json!(["alpha","beta"].into_iter().map(|id|json!({
            "provider":id,"id":"small","display_name":"Small","selection":format!("{id}/small"),
            "harness":v["harness"],"source_ref":v["source_ref"]
        })).collect::<Vec<_>>());
        picker.complete(Ok(v));
        picker
    }
    #[test]
    fn duplicate_labels_keep_the_native_provider_and_private_revision() {
        let mut p = panel();
        p.picker = Some(picker(&mut p, false));
        assert_eq!(p.picker.as_ref().unwrap().request["scene"], "snapshot");
        p.paste("beta");
        assert!(p.input(KeyEvent::from(Enter)).is_none());
        let r = p.key(Char('Y')).unwrap();
        assert_eq!(r["action"], "create");
        assert_eq!(r["model"], "beta/small");
        assert_eq!(r["source_ref"], p.catalog["sources"][0]["source_ref"]);
    }

    #[test]
    fn changed_discovery_scope_is_discarded_and_escape_keeps_the_draft() {
        let mut p = panel();
        let r = p.discover(false, false).unwrap();
        for k in ["role", "scene", "source_ref", "harness", "instance"] {
            let mut v = r.clone();
            v[k] = json!("other");
            v["scope"] = json!("complete");
            let mut picker = Picker::new(r.clone(), ModelMenu::default());
            picker.complete(Ok(v));
            assert!(picker.rows.is_empty());
            assert!(picker.status.contains("changed") || picker.status.contains("已变"));
        }
        let mut f = Form::new(
            json!({"harness":"pi","model":"original","source_ref":p.current()["source_ref"]}),
        );
        f.index = 3;
        p.form = Some(f);
        p.picker = Some(picker(&mut p, false));
        p.input(KeyEvent::from(Esc));
        assert_eq!(p.form.as_ref().unwrap().fields[3].text, "original");
        p.picker = Some(picker(&mut p, false));
        p.input(KeyEvent::from(Enter));
        assert_eq!(p.form.as_ref().unwrap().fields[3].text, "alpha/small");
        p.key(Enter);
        p.key(Right);
        assert!(p.form.as_ref().unwrap().fields[3].text.is_empty());
        assert!(p.form.as_ref().unwrap().binding.is_null());
    }

    #[test]
    fn sub_model_only_follows_the_exact_resident_login() {
        let mut p = panel();
        assert!(p.key(Char('b')).is_none());
        p.audience = Audience::Resident;
        p.board = json!({"instance":"uid","version":2});
        let picker = picker(&mut p, true);
        assert_eq!(picker.request["role"], "subagent");
        assert_eq!(picker.request["scene"], "resident");
        p.picker = Some(picker);
        p.input(KeyEvent::from(Down));
        p.input(KeyEvent::from(Enter));
        let r = p.preview(json!({"harness":"pi","model":"native"})).unwrap();
        assert_eq!(r["changes"][0]["sub_model"], "beta/small");
        let mut preview = json!({"effects":[{"new":p.current()}]});
        p.check_sub(&preview).unwrap();
        preview["effects"][0]["new"]["source_ref"]["revision"] = json!(4);
        assert!(p.check_sub(&preview).is_err());
        p.key(Char('s'));
        assert!(p.clear_sub);
        p.check_sub(&preview).unwrap();
        p.audience = Audience::Service;
        assert!(p.key(Char('b')).is_none());
    }

    #[test]
    fn service_picker_cannot_fall_back_to_a_different_login_and_agy_snapshot_blocks_oauth() {
        let mut p = panel();
        p.audience = Audience::Service;
        p.selected.clear();
        p.board = json!({"seats":{"manager":{"harness":"pi","source_ref":{"kind":"pi","source_id":"lost","revision":1}}}});
        p.select_service("manager");
        assert!(
            p.current().is_null(),
            "missing login must not focus another profile"
        );
        p.board = json!({"seats":{"manager":{"harness":"pi","source_ref":p.catalog["sources"][0]["source_ref"]}}});
        p.select_service("manager");
        let req = p.discover(false, false).unwrap();
        assert_eq!(req["role"], "manager");
        assert_eq!(req["scene"], "service");
        assert!(req["instance"].is_null());
        p.audience = Audience::Work;
        p.board = json!({"project_version":{}});
        p.catalog["sources"][0]["harness"] = json!("agy");
        p.catalog["sources"][0]["source_ref"]["kind"] = json!("agy-oauth");
        p.installed.push(HarnessKind::Agy);
        assert!(p.discover(false, false).is_none());
        p.key(Char('m'));
        assert!(p.manual.is_none());
    }
}
