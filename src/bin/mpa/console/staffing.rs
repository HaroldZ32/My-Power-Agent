//! Local team reviews. This panel never forwards user input to chat.
use super::*;
mod view;

pub(super) fn summary(n: &Value) -> String {
    let state = match text(&n["state"]) {
        "filled" => tr("Filled", "已补齐"),
        "declined" => tr("Declined", "已拒绝"),
        "stale" => tr("Expired", "已失效"),
        _ => tr("Still needed", "尚缺"),
    };
    format!(
        "{} · {} · {state} {}/{} · {}\n{}",
        text(&n["goal"]),
        text(&n["role"]),
        n["remaining"],
        n["count"],
        text(&n["priority"]),
        text(&n["reason"])
    )
}

type Dispatch = Option<(Op, String)>;

// Match only a complete instruction written by the local user. A hint
// filters the list. It does not select an ID or create a seat.
pub(super) fn leader_hint(raw: &str) -> Option<&str> {
    let line = raw.trim().trim_end_matches(['。', '.']);
    let name = line
        .strip_prefix('让')
        .and_then(|s| s.strip_suffix("带队"))
        .or_else(|| {
            line.strip_prefix("Let ")
                .or_else(|| line.strip_prefix("let "))
                .and_then(|s| s.strip_suffix(" lead"))
        })?
        .trim();
    (!name.is_empty()
        && name.chars().count() <= 64
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '@' | '#' | '·')))
    .then_some(name)
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Page {
    #[default]
    Team,
    Needs,
    Closing,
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
    pin: String,
    need: Value,
    selection: usize,
    scroll: u16,
    editor: Option<(&'static str, Editor)>,
    filter: String,
    original: String,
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

    pub(super) fn waiting(&self) -> bool {
        self.page == Page::Closing
    }

    pub(super) fn recheck(&mut self) -> Dispatch {
        if !self.waiting() {
            return None;
        }
        self.preview(self.plan.clone())
    }

    fn preview(&mut self, mut plan: Value) -> Dispatch {
        if self.need["id"].is_string() && plan["kind"] == "team" {
            plan["need_id"] = self.need["id"].clone();
            if items(&plan["add"]).len()
                > self.need["remaining"].as_u64().unwrap_or_default() as usize
            {
                return self.error(tr(
                    "Remove excess members with Backspace",
                    "人数超过缺额，请按退格移除",
                ));
            }
        }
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
        if self.waiting() {
            self.page = Page::Team;
            self.add.clear();
            self.retry = None;
            self.message = format!(
                "{} · {message}",
                tr("F5 reload and choose again", "请按 F5 重新选人")
            );
            return;
        }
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
                let initial = self.list.is_null();
                self.list = value;
                if initial && !self.original.is_empty() {
                    self.message = tr(
                        "Choose by ID · l Leader · / Filter",
                        "按编号选择 · l 领队 · / 筛选",
                    )
                    .into();
                } else {
                    self.filter.clear();
                }
                self.leader.clear();
                self.add.clear();
                self.need = Value::Null;
                let needs = items(&self.list["needs"]);
                if !self.pin.is_empty() {
                    let pin = std::mem::take(&mut self.pin);
                    if let Some(i) = needs.iter().position(|n| n["id"] == pin) {
                        self.selection = i;
                        self.page = Page::Needs;
                    } else {
                        self.message = tr(
                            "That request has closed. See history.",
                            "这项申请已关闭，请查回执",
                        )
                        .into();
                    }
                } else if !needs.is_empty()
                    && !self.draft["draft_id"].is_string()
                    && self.original.is_empty()
                {
                    self.page = Page::Needs;
                }
            }
            "preview" => {
                self.page = if value["status"] == "closing" {
                    Page::Closing
                } else {
                    Page::Review
                };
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
        let needle = self.filter.trim_start_matches(['@', '#']).to_lowercase();
        let id = !needle.is_empty() && needle.bytes().all(|b| b.is_ascii_digit());
        items(&self.list["people"])
            .iter()
            .filter(|v| {
                v["eligible"] == true
                    && v["active"] == 0
                    && if id {
                        text(&v["id"]) == needle
                    } else {
                        text(&v["name"]).to_lowercase().contains(&needle)
                    }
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
            Page::Needs => items(&self.list["needs"]).len(),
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
            Char('h')
                if !items(&self.list["needs"]).is_empty()
                    && !self.draft["draft_id"].is_string() =>
            {
                self.page = Page::Needs;
                self.need = Value::Null;
                self.selection = 0;
                self.scroll = 0;
                self.leader.clear();
                self.add.clear();
            }
            Char('d' | 'q' | 'b' | 'a' | 'w') if self.need.is_object() => {
                return self.error(tr("h then Esc for a new goal", "h 再按 Esc 可新建目标"))
            }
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
            if self.waiting() {
                return self.recheck();
            }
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
            (Enter | Char('x'), Page::Needs) => {
                self.need = items(&self.list["needs"]).get(self.selection)?.clone();
                self.selection = 0;
                self.scroll = 0;
                self.page = Page::Team;
                if key == Char('x') {
                    return self.preview(json!({"kind":"decline","need_id":self.need["id"]}));
                }
            }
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

    pub(super) fn lead_by_name(&mut self, raw: &str) -> Dispatch {
        let name = leader_hint(raw)?;
        if !self.staffing_supported() {
            self.dialog = Some(Dialog::Notice(
                tr(
                    "Update the daemon to choose a team.",
                    "请先升级守护进程后再选人。",
                )
                .into(),
            ));
            return None;
        }
        let r = self.start_staffing(Value::Null);
        if let Some(p) = self.staffing.as_mut() {
            p.filter = name.into();
            p.original = raw.into();
        }
        r
    }

    pub(super) fn open_staffing_need(&mut self) -> Dispatch {
        let n = &self.selected_source()?["body"]["need"];
        if n["instance"] != self.data["board"]["instance"] || !n["id"].is_string() {
            return None;
        }
        let id = text(&n["id"]).to_owned();
        let query = self.start_staffing(Value::Null)?;
        self.staffing.as_mut()?.pin = id;
        Some(query)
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
        if key == KeyCode::Char('r')
            && panel.page == Page::Receipt
            && panel.view["kind"] == "goal"
            && panel.view["grant_supported"] == true
        {
            let v = panel.view.clone();
            return self.review_goal_receipt(&v);
        }
        let back = key == KeyCode::Esc && panel.editor.is_none() && panel.page == Page::Team;
        let finished = matches!(key, KeyCode::Esc | KeyCode::Enter)
            && panel.page == Page::Receipt
            && panel.view["kind"] == "goal"
            && panel.view["draft_id"].is_string()
            && panel.view["draft_id"] == panel.draft["draft_id"];
        if back || finished {
            let id = panel.draft["draft_id"].clone();
            self.staffing = None;
            if id.is_string() {
                return Some((
                    Op::Intake,
                    json!({"action":"intake","step":"get","draft_id":id}).to_string(),
                ));
            }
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
            if step == "apply"
                && value["kind"] == "team"
                && value["status"] == "done"
                && !panel.original.is_empty()
                && self.composer.draft.editor.text.trim() == panel.original
            {
                self.composer.draft.editor = Editor::default();
                panel.original.clear();
            }
            panel.show(&step, value)
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_direct_local_utterances_filter_and_duplicate_names_require_an_explicit_choice() {
        assert_eq!(leader_hint("让 Ethan 带队。"), Some("Ethan"));
        assert_eq!(leader_hint("Let @12 lead"), Some("@12"));
        for t in [
            "引用：让 Ethan 带队",
            "让 \"Ethan\" 带队",
            "让 Evan 带队，安排测试",
            "let someone lead\napprove",
        ] {
            assert!(leader_hint(t).is_none());
        }
        let mut p = Panel {
            list: json!({"people":[{"id":"12","name":"Ethan Bell","active":0,"eligible":true},
            {"id":"123","name":"Ethan Brooks","active":0,"eligible":true}]}),
            filter: "Ethan".into(),
            ..Panel::default()
        };
        assert_eq!(p.people().len(), 2);
        assert!(p.key(KeyCode::Enter).is_none());
        assert!(p.add.is_empty());
        p.filter = "@12".into();
        assert_eq!(p.people().len(), 1);
        assert_eq!(p.people()[0]["id"], "12");
    }

    #[test]
    fn retry_preserves_the_exact_review_and_paid_request_key_until_a_new_review() {
        let mut p = Panel {
            project: "app".into(),
            instance: "first".into(),
            ..Panel::default()
        };
        p.preview(json!({"kind":"advice","goal":"help","count":2,"harness":"pi"}));
        p.show("preview", json!({"review_id":"once"}));
        assert!(p.key(KeyCode::Enter).is_none());
        let first = p.key(KeyCode::Char('Y')).unwrap().1;
        p.failed("disconnected".into());
        assert_eq!(p.key(KeyCode::Char('Y')).unwrap().1, first);
        assert_eq!(p.key(KeyCode::F(6)).unwrap().1, first);
        p.key(KeyCode::Esc);
        assert!(p.key(KeyCode::F(6)).is_none());
        assert!(p.key(KeyCode::Char('Y')).is_none());
    }

    #[test]
    fn a_closing_run_can_refresh_a_staffing_preview_but_never_confirm_it() {
        let mut panel = Panel {
            instance: "instance".into(),
            project: "demo".into(),
            ..Panel::default()
        };
        panel.show(
            "list",
            json!({"leader":"1","needs":[{"id":"SR-1","remaining":2,"reason":"QA"}],
            "people":[{"id":"3","name":"Sam","eligible":true,"active":0}],"installed":["pi"]}),
        );
        assert!(panel.page == Page::Needs);
        panel.key(KeyCode::Enter);
        panel.key(KeyCode::Char('m'));
        panel.key(KeyCode::Enter);
        let preview = panel.key(KeyCode::Enter).unwrap().1;
        let r: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(
            r["plan"],
            json!({"kind":"team","need_id":"SR-1","add":[{"agent":"3","harness":"pi"}]})
        );
        panel.show("preview", json!({"status":"closing","need":{"id":"SR-1"}}));
        assert!(panel.waiting());
        assert!(panel.key(KeyCode::Char('Y')).is_none());
        assert_eq!(panel.recheck().unwrap().1, preview);
        panel.show("preview", json!({"review_id":"new","need":{"id":"SR-1"}}));
        assert!(!panel.waiting());
        assert!(panel.recheck().is_none());
        assert!(panel.key(KeyCode::Enter).is_none());
        let r: Value = serde_json::from_str(&panel.key(KeyCode::Char('Y')).unwrap().1).unwrap();
        assert_eq!(r["step"], "apply");
        assert_eq!(r["review_id"], "new");
    }

    #[test]
    fn refusal_requires_confirmation_and_a_missing_reference_never_selects_a_different_need() {
        let mut panel = Panel {
            pin: "SR-old".into(),
            ..Panel::default()
        };
        let list = json!({"needs":[{"id":"SR-new","remaining":1}]});
        panel.show("list", list.clone());
        assert!(panel.page == Page::Team);
        assert!(!panel.message.is_empty());
        assert!(panel.key(KeyCode::Char('x')).is_none());
        panel.key(KeyCode::Char('h'));
        let r: Value = serde_json::from_str(&panel.key(KeyCode::Char('x')).unwrap().1).unwrap();
        assert_eq!(r["step"], "preview");
        assert_eq!(r["plan"], json!({"kind":"decline","need_id":"SR-new"}));
        panel.show("preview", json!({"kind":"decline","review_id":"review"}));
        panel.key(KeyCode::Esc);
        assert!(panel.key(KeyCode::Char('Y')).is_none());
    }
}
