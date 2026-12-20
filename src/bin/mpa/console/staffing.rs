//! Local team reviews. This panel never forwards user input to chat.
use super::*;
mod view;

type Dispatch = Option<(Op, String)>;

#[derive(Default, Clone, Copy, PartialEq)]
enum Page {
    #[default]
    Team,
    Models,
    History,
    Review,
    Receipt,
}

#[derive(Default)]
pub(super) struct Panel {
    project: String,
    instance: String,
    draft: Value,
    list: Value,
    catalog: Vec<Value>,
    page: Page,
    selection: usize,
    scroll: u16,
    editor: Option<(&'static str, Editor)>,
    filter: String,
    leader: String,
    add: Vec<Value>,
    assigning: Value,
    outcome: String,
    acceptance: String,
    paths: Vec<String>,
    meeting: bool,
    plan: Value,
    view: Value,
    retry: Option<Value>,
    message: String,
}

impl Panel {
    fn request(&self, step: &str) -> Value {
        let mut request = json!({"action":"staffing","step":step,"project":self.project,"expected_instance":self.instance});
        if self.draft["draft_id"].is_string() {
            request["draft_id"] = self.draft["draft_id"].clone();
            request["revision"] = self.draft["revision"].clone();
        }
        request
    }

    fn send(&mut self, request: Value) -> Dispatch {
        self.retry = Some(request.clone());
        self.message.clear();
        Some((Op::Staffing, request.to_string()))
    }

    fn preview(&mut self, plan: Value) -> Dispatch {
        let mut r = self.request("preview");
        self.plan = plan.clone();
        r["plan"] = plan;
        self.send(r)
    }

    fn apply(&mut self) -> Dispatch {
        if self.page != Page::Review || !self.view["review_id"].is_string() {
            return None;
        }
        if let Some(r) = self.retry.clone().filter(|r| r["step"] == "apply") {
            return self.send(r);
        }
        let id = match mint_random_hex(16) {
            Ok(v) => v,
            Err(e) => return self.error(e.to_string()),
        };
        let mut r = self.request("apply");
        r["plan"] = self.plan.clone();
        r["review_id"] = self.view["review_id"].clone();
        r["request_id"] = json!(id);
        self.send(r)
    }

    fn error(&mut self, message: impl Into<String>) -> Dispatch {
        self.message = message.into();
        None
    }

    pub(super) fn failed(&mut self, message: String) {
        self.message = if message.contains("stale_") || message.contains("changed") {
            format!(
                "{} · {message}",
                tr("Changed · F5 compare", "已变化 · F5 对比")
            )
        } else {
            format!("{message} · F6 {}", tr("Retry", "原请求重试"))
        }
    }

    fn show(&mut self, step: &str, mut value: Value) {
        self.retry = None;
        self.message.clear();
        self.scroll = 0;
        self.selection = 0;
        match step {
            "list" => {
                if self.list.is_object() && self.list["version"] != value["version"] {
                    self.message = format!(
                        "{} v{} → v{} · {}",
                        self.project,
                        self.list["version"],
                        value["version"],
                        tr("Review the updated roster", "请重新核对人选")
                    );
                }
                self.page = Page::Team;
                self.catalog = items(&value["installed"])
                    .iter()
                    .map(|h| json!({"harness":h}))
                    .collect();
                self.catalog.extend(
                    items(&value["profiles"])
                        .iter()
                        .filter(|p| {
                            p["disabled"] != true
                                && items(&value["installed"]).contains(&p["harness"])
                        })
                        .cloned(),
                );
                self.list = value;
                self.filter.clear();
                self.leader.clear();
                self.add.clear();
            }
            "preview" => {
                self.page = Page::Review;
                self.view = value;
            }
            _ => {
                if step == "apply" && value["draft_revision"].is_number() {
                    self.draft["revision"] = value["draft_revision"].take();
                }
                self.page = Page::Receipt;
                self.view = value;
            }
        }
    }

    fn people(&self) -> Vec<&Value> {
        items(&self.list["people"])
            .iter()
            .filter(|v| {
                v["eligible"] == true
                    && v["active"] == 0
                    && (text(&v["id"]).contains(self.filter.trim_start_matches('@'))
                        || text(&v["name"])
                            .to_lowercase()
                            .contains(&self.filter.to_lowercase()))
            })
            .collect()
    }

    fn count(&self) -> usize {
        match self.page {
            Page::Team => self.people().len(),
            Page::Models if self.assigning["kind"] == "advice" => {
                items(&self.list["installed"]).len()
            }
            Page::Models => self.catalog.len(),
            Page::History => items(&self.list["history"]).len(),
            _ => 0,
        }
    }

    fn edit(&mut self, key: &'static str, value: String) {
        let mut e = Editor::default();
        e.insert(&value);
        self.editor = Some((key, e));
        self.message.clear();
    }
    pub(super) fn paste(&mut self, raw: &str) {
        if let Some((_, e)) = &mut self.editor {
            e.insert(raw);
        }
    }

    fn submit(&mut self) -> Dispatch {
        let (key, editor) = self.editor.take()?;
        let s = editor.text.trim().to_owned();
        if s.is_empty() && !matches!(key, "filter" | "paths") {
            return None;
        }
        match key {
            "filter" => {
                self.filter = s;
                self.selection = 0;
            }
            "id" => {
                if !s.bytes().all(|c| c.is_ascii_digit()) {
                    return self.error(tr("Numeric ID required", "请输入数字 ID"));
                }
                self.assigning = json!({"kind":"person","agent":s});
                self.edit("name", String::new());
            }
            "name" => {
                self.assigning["name"] = json!(s);
                return self.preview(self.assigning.clone());
            }
            "outcome" => self.outcome = s,
            "acceptance" => self.acceptance = s,
            "paths" => {
                self.paths = s
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            "count" => {
                let Ok(n @ 1..=16) = s.parse::<u64>() else {
                    return self.error(tr("Choose 1–16", "请输入 1 至 16"));
                };
                self.assigning = json!({"kind":"advice","count":n,"goal":self.outcome});
                self.selection = 0;
                self.page = Page::Models;
            }
            _ => {}
        }
        None
    }

    fn assign(&mut self, lead: bool) -> Dispatch {
        let row = *self.people().get(self.selection)?;
        if lead && self.list["leader"].is_string() {
            return self.error(tr("Keep the existing Leader", "保留当前 Leader"));
        }
        self.assigning = json!({"agent":row["id"],"leader":lead,"index":self.selection});
        self.selection = 0;
        self.page = Page::Models;
        None
    }

    fn choose_model(&mut self) -> Dispatch {
        let model = self.catalog.get(self.selection)?;
        self.page = Page::Team;
        self.selection = self.assigning["index"].as_u64().unwrap_or_default() as usize;
        if self.assigning["kind"] == "advice" {
            self.assigning["harness"] = model["harness"].clone();
            return self.preview(self.assigning.clone());
        }
        let agent = &self.assigning["agent"];
        let mut add = json!({"agent":agent,"harness":model["harness"]});
        if model["profile_id"].is_string() {
            for k in ["profile_id", "revision"] {
                add[k] = model[k].clone();
            }
        }
        if self.assigning["leader"] == true {
            self.leader = text(agent).to_owned();
        } else if self.leader == agent.as_str().unwrap_or_default() {
            self.leader.clear();
        }
        self.add.retain(|row| row["agent"] != *agent);
        self.add.push(add);
        None
    }

    fn team_key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        match key {
            Char('/') => self.edit("filter", self.filter.clone()),
            Char('l' | 'm') => return self.assign(key == Char('l')),
            Delete | Backspace => {
                if let Some(p) = self.people().get(self.selection) {
                    let id = text(&p["id"]).to_owned();
                    self.add.retain(|a| a["agent"] != id);
                    if self.leader == id {
                        self.leader.clear();
                    }
                }
            }
            Char('n') => self.edit("id", String::new()),
            Char('i') => {
                self.selection = 0;
                self.page = Page::History;
            }
            Char('p') if !items(&self.list["template"]).is_empty() => {
                return self.preview(json!({"kind":"team","template":true}))
            }
            Char('o') if self.list["manager"]["extend"] == true => {
                return self.preview(json!({"kind":"manager_scope"}))
            }
            Char('r') if self.list["manager"]["available"] == true => {
                if self.outcome.is_empty() {
                    return self.error(tr("g Add goal text first", "先按 g 填写目标"));
                }
                self.edit("count", String::new());
            }
            Enter => {
                if self.add.is_empty() {
                    return self.error(tr(
                        "l Choose Leader · m Choose member",
                        "l 选择 Leader · m 选择成员",
                    ));
                }
                let mut plan = json!({"kind":"team","add":self.add});
                if !self.leader.is_empty() {
                    plan["leader"] = json!(self.leader);
                }
                return self.preview(plan);
            }
            Char('g') => self.edit("outcome", self.outcome.clone()),
            Char('a') => self.edit("acceptance", self.acceptance.clone()),
            Char('w') if self.list["snapshot"] == true => self.edit("paths", self.paths.join(", ")),
            Char('b') => self.meeting = !self.meeting,
            Char('d' | 'q') => {
                if !self.add.is_empty() {
                    return self.error(tr("Enter · review your team first", "先按回车核对组队"));
                }
                if self.outcome.is_empty() || self.acceptance.is_empty() {
                    return self.error(tr(
                        "g Goal · a Acceptance required",
                        "先按 g 填目标 和 a 填验收",
                    ));
                }
                return self.preview(json!({"kind":"goal","draft":key==Char('d'),"outcome":self.outcome,"acceptance":self.acceptance,
                    "write_paths":self.paths,"meeting_first":self.meeting}));
            }
            _ => {}
        }
        None
    }

    fn key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        if let Some((_, e)) = &mut self.editor {
            match key {
                Esc => self.editor = None,
                Enter => return self.submit(),
                _ => e.edit(key),
            }
            return None;
        }
        if key == F(6) {
            return self.retry.clone().and_then(|r| self.send(r));
        }
        if key == F(5) {
            return self.send(self.request("list"));
        }
        self.message.clear();
        match (key, self.page) {
            (PageUp, _) => self.scroll = self.scroll.saturating_sub(4),
            (PageDown, _) => self.scroll = self.scroll.saturating_add(4),
            (Home, _) => {
                self.scroll = 0;
                self.selection = 0;
            }
            (Down, Page::Review | Page::Receipt) => self.scroll = self.scroll.saturating_add(1),
            (Up, Page::Review | Page::Receipt) => self.scroll = self.scroll.saturating_sub(1),
            (Down, _) => self.selection = (self.selection + 1) % self.count().max(1),
            (Up, _) => self.selection = self.selection.saturating_sub(1),
            (Char('Y'), Page::Review) => return self.apply(),
            (Char('t'), Page::Receipt)
                if self.view["kind"] == "advice" && self.view["status"] == "done" =>
            {
                return self.preview(json!({"kind":"team","advice_id":self.view["request_id"]}))
            }
            (Enter | Esc, Page::Receipt) => return self.send(self.request("list")),
            (Esc, _) => {
                self.page = Page::Team;
                self.retry = None;
                self.scroll = 0;
                self.selection = 0;
            }
            (Enter, Page::History) => {
                let mut r = self.request("receipt");
                r["request_id"] =
                    items(&self.list["history"]).get(self.selection)?["request_id"].clone();
                return self.send(r);
            }
            (Enter, Page::Models) => return self.choose_model(),
            (_, Page::Team) => return self.team_key(key),
            _ => {}
        }
        None
    }
}

impl App {
    pub(super) fn staffing_supported(&self) -> bool {
        items(&self.room.status["capabilities"])
            .iter()
            .any(|cap| cap == "secretary.staffing.v1")
    }

    pub(super) fn start_staffing(&mut self, draft: Value) -> Dispatch {
        if !self.staffing_supported() {
            return None;
        }
        let project = draft["project"]
            .as_str()
            .unwrap_or(&self.project)
            .to_owned();
        let instance = draft["instance"]
            .as_str()
            .unwrap_or_else(|| text(&self.data["board"]["instance"]))
            .to_owned();
        if instance.is_empty() {
            return None;
        }
        let panel = self.staffing.insert(Panel {
            project,
            instance,
            outcome: text(&draft["goal"]).into(),
            acceptance: text(&draft["acceptance"]).into(),
            paths: items(&draft["write_paths"])
                .iter()
                .map(|v| text(v).into())
                .collect(),
            draft,
            ..Panel::default()
        });
        panel.send(panel.request("list"))
    }

    pub(super) fn staffing_key(&mut self, key: KeyCode) -> Dispatch {
        let panel = self.staffing.as_mut()?;
        if key == KeyCode::Esc && panel.editor.is_none() && panel.page == Page::Team {
            self.staffing = None;
            return Some((Op::Refresh, String::new()));
        }
        panel.key(key)
    }

    pub(super) async fn staffing_action(&mut self, c: &AdminClient, raw: &str) -> Result<()> {
        let request: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let step = text(&request["step"]).to_owned();
        let mut value = c.secretary(request).await?;
        if step == "list" {
            value["profiles"] = c.models(json!({"action":"list"})).await?["profiles"].take();
        }
        if let Some(panel) = self.staffing.as_mut() {
            panel.show(&step, value)
        }
        Ok(())
    }
}
