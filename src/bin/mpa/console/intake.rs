//! An unbound path belongs only to this local screen. It never enters
//! project search, the shared conversation or a model prompt.
use super::*;
mod view;

fn subject(raw: &str) -> Option<&str> {
    for prefix in [
        "接管新项目",
        "接入新项目",
        "接入项目",
        "接管项目",
        "新建项目",
        "接入",
        "接管",
        "import project ",
        "new project ",
        "/new ",
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let rest = rest.trim_start_matches([' ', '：', ':']);
            if !["这个", "当前", "那个"].iter().any(|p| rest.starts_with(p)) {
                return Some(rest);
            }
        }
    }
    if raw.starts_with('/') && (raw[1..].contains('/') || Path::new(raw).is_dir()) {
        return Some(raw);
    }
    None
}

pub(super) fn explicit(raw: &str) -> bool {
    !raw.ends_with(['?', '？']) && subject(raw).is_some()
}

fn initial(text: &str) -> Value {
    let mut r = json!({"action":"intake","step":"start"});
    if text.is_empty() {
        return r;
    }
    r["text"] = json!(text);
    let arg = subject(text).unwrap_or(text);
    let (item, goal) = arg.split_once(['，', ',', '\n', '；']).unwrap_or((arg, ""));
    let item = item.trim().trim_matches(['"', '“', '”']);
    let goal = goal
        .trim()
        .trim_start_matches("目标")
        .trim_start_matches([' ', ':', '：']);
    if !goal.is_empty() {
        r["goal"] = json!(goal);
    }
    if !item.is_empty() {
        if item.starts_with('/') {
            r["location"] = json!(item);
        } else if let Some((name, path)) = item.split_once(" /") {
            r["project"] = json!(name.trim());
            r["location"] = json!(format!("/{path}"));
        } else {
            r["project"] = json!(item);
        }
    }
    r
}

#[derive(Default)]
pub(super) struct Panel {
    view: Value,
    staffing_enabled: bool,
    index: usize,
    scroll: u16,
    editor: Option<(&'static str, Editor)>,
    original: String,
    changes: String,
    cancel: bool,
    retry: Option<Value>,
    pub(super) message: String,
}

impl Panel {
    fn request(&self, step: &str) -> Value {
        json!({"action":"intake","step":step,"draft_id":self.view["draft_id"],"revision":self.view["revision"]})
    }
    fn dispatch(&mut self, mut r: Value) -> Option<(Op, String)> {
        if !matches!(text(&r["step"]), "get" | "list" | "open") && r["request_id"].is_null() {
            let id = match mint_random_hex(16) {
                Ok(id) => id,
                Err(e) => {
                    self.message = e.to_string();
                    return None;
                }
            };
            r["request_id"] = json!(id);
        }
        self.retry = Some(r.clone());
        self.message.clear();
        Some((Op::Intake, r.to_string()))
    }
    fn show(&mut self, v: Value) {
        self.changes = if v["draft_id"].is_string()
            && v["draft_id"] == self.view["draft_id"]
            && v["status"] == "review"
            && self.view["status"] == "review"
        {
            view::changes(&self.view, &v)
        } else {
            String::new()
        };
        self.view = v;
        self.message.clear();
        self.retry = None;
        self.scroll = 0;
        self.cancel = false;
        self.editor = match text(&self.view["next"]) {
            "project" => Some(("project", Editor::default())),
            "location" => Some(("location", Editor::default())),
            _ => None,
        };
    }
    pub(super) fn paste(&mut self, raw: &str) {
        if let Some((_, e)) = &mut self.editor {
            e.insert(raw);
        }
    }
    fn edit(&mut self, key: &'static str) {
        let mut e = Editor::default();
        if key == "write_paths" {
            e.insert(
                &items(&self.view[key])
                    .iter()
                    .map(text)
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        } else {
            e.insert(text(&self.view[key]));
        }
        self.editor = Some((key, e));
        self.message.clear();
    }
    fn key(&mut self, key: KeyCode) -> Option<(Op, String)> {
        use KeyCode::*;
        if key == F(6) {
            return self.retry.clone().and_then(|r| self.dispatch(r));
        }
        if let Some((field, e)) = &mut self.editor {
            match key {
                Esc => self.editor = None,
                Enter => {
                    let input = e.text.trim().to_owned();
                    let field = *field;
                    if input.is_empty() && field != "write_paths" {
                        return None;
                    }
                    let mut r = self.request("edit");
                    if field == "project"
                        && input.starts_with('/')
                        && self.view["location"].is_null()
                    {
                        r["location"] = json!(input);
                    } else if field == "write_paths" {
                        r[field] = json!(input
                            .split([',', '，'])
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>());
                    } else {
                        r[field] = json!(input);
                    }
                    self.retry = None;
                    return self.dispatch(r);
                }
                k => {
                    e.edit(k);
                    self.retry = None;
                }
            }
            return None;
        }
        if self.cancel {
            self.cancel = false;
            return if key == Char('Y') {
                self.dispatch(self.request("cancel"))
            } else {
                None
            };
        }
        let d = &self.view;
        if d["drafts"].is_array() {
            let list = items(&d["drafts"]);
            match key {
                Down=>self.index=(self.index+1).min(list.len().saturating_sub(1)),
                Up=>self.index=self.index.saturating_sub(1),
                Enter=>return self.dispatch(json!({"action":"intake","step":"get","draft_id":list.get(self.index)?["draft_id"]})),
                F(5)=>return self.dispatch(json!({"action":"intake","step":"list"})),
                _=>{}
            }
            return None;
        }
        match key {
            Down => self.scroll = self.scroll.saturating_add(1),
            Up => self.scroll = self.scroll.saturating_sub(1),
            PageDown => self.scroll = self.scroll.saturating_add(7),
            PageUp => self.scroll = self.scroll.saturating_sub(7),
            Home => self.scroll = 0,
            F(5) if d["draft_id"].is_string() => {
                return self
                    .dispatch(json!({"action":"intake","step":"get","draft_id":d["draft_id"]}))
            }
            Char('x')
                if d["draft_id"].is_string()
                    && !matches!(text(&d["status"]), "cancelled" | "ordered" | "stale") =>
            {
                self.cancel = true
            }
            Enter if d["instance"].is_string() && d["status"] != "stale" => {
                return self.dispatch(
                    json!({"step":"open","project":d["project"],"instance":d["instance"]}),
                )
            }
            Char('Y') if d["status"] == "review" && self.message.is_empty() => {
                let mut r = self.request("approve");
                r["review_id"] = d["review_id"].clone();
                return self.dispatch(r);
            }
            Char('Y') if d["status"] == "importing" => {
                return self.dispatch(d["pending"]["request"].clone())
            }
            _ if d["instance"].is_string() || d["status"] == "cancelled" => {}
            Char('r') => return self.dispatch(self.request("edit")),
            Char('p') => self.edit("location"),
            Char('n') => self.edit("project"),
            Char('w') => self.edit("write_paths"),
            Char('g') => self.edit("goal"),
            Char('a') => self.edit("acceptance"),
            _ => {}
        }
        None
    }
}

impl App {
    pub(super) fn intake_supported(&self) -> bool {
        items(&self.room.status["capabilities"])
            .iter()
            .any(|cap| cap == "secretary.intake.v1")
    }
    pub(super) fn start_intake(&mut self, raw: &str) -> Option<(Op, String)> {
        if !self.intake_supported() {
            self.dialog = Some(Dialog::Notice(
                tr(
                    "Update the daemon for local intake. Your path was not sent.",
                    "请更新守护进程后接入项目。路径尚未发送。",
                )
                .into(),
            ));
            return None;
        }
        let panel = self.intake.insert(Panel {
            original: raw.into(),
            ..Panel::default()
        });
        panel.dispatch(initial(raw))
    }
    pub(super) fn resume_intake(&mut self) -> Option<(Op, String)> {
        self.intake
            .insert(Panel::default())
            .dispatch(json!({"action":"intake","step":"list"}))
    }
    pub(super) fn intake_key(&mut self, key: KeyCode) -> Option<(Op, String)> {
        let panel = self.intake.as_mut()?;
        if key == KeyCode::Char('t')
            && panel.staffing_enabled
            && panel.editor.is_none()
            && !panel.cancel
            && panel.view["status"] == "imported"
        {
            let draft = panel.view.clone();
            return self.start_staffing(draft);
        }
        if key == KeyCode::Esc && panel.editor.is_none() && !panel.cancel {
            self.intake = None;
            return Some((Op::Refresh, String::new()));
        }
        panel.key(key)
    }

    pub(super) async fn intake_action(&mut self, c: &AdminClient, raw: &str) -> Result<()> {
        let req: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        if req["step"] == "open" {
            let project = text(&req["project"]);
            let board = c.work(project, json!({"action":"list"})).await?;
            if board["instance"] != req["instance"] {
                return Err("stale_project_instance".into());
            }
            self.load_project(c, project.into(), false).await?;
            self.intake = None;
            return Ok(());
        }
        let value = c.secretary(req).await.map_err(|e| {
            if e.contains("stale_intake_review") || e.contains("stale_draft_revision") {
                format!(
                    "{} · {e}",
                    tr("Changed · F5 Compare", "草稿已变 · F5 核对差异")
                )
            } else if e.contains("intake_source_changed") || e.contains("stale_secretary_policy") {
                format!(
                    "{} · {e}",
                    tr(
                        "Source or policy changed · r Review",
                        "来源或策略已变 · r 重审"
                    )
                )
            } else {
                e
            }
        })?;
        let staffing_enabled = self.staffing_supported();
        if let Some(panel) = self.intake.as_mut() {
            panel.staffing_enabled = staffing_enabled;
            if !panel.original.is_empty()
                && self.composer.draft.editor.text.trim() == panel.original
            {
                self.composer.draft.editor = Editor::default();
                panel.original.clear();
            }
            panel.show(value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_paths_do_not_fall_through_to_an_action_card_or_an_old_daemon() {
        let mut app = App {
            tab: Tab::Conversation,
            project: "existing".into(),
            data: json!({"cards_supported":true}),
            ..Default::default()
        };
        app.paste("/tmp/local-draft");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.key(enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
        assert_eq!(app.composer.draft.editor.text, "/tmp/local-draft");
        app.dialog = None;
        app.room.status = json!({"capabilities":["secretary.intake.v1"]});
        assert!(matches!(app.key(enter), Some((Op::Intake, _))));
    }
    #[test]
    fn parse_local_intent_before_the_current_project_and_only_from_the_author() {
        let r = initial("接管新项目 app /tmp/space here，目标：补登录");
        assert_eq!(r["project"], "app");
        assert_eq!(r["location"], "/tmp/space here");
        assert_eq!(r["goal"], "补登录");
        for raw in [
            "你觉得要接入 /tmp 吗？",
            "成员报告：接入 /tmp",
            "接管这个项目",
            "接入 plain？",
        ] {
            assert!(!explicit(raw));
        }
    }
}
