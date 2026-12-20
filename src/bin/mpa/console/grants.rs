//! A local goal review never synthesizes the legacy automatic action.
use super::*;
mod view;
type Dispatch = Option<(Op, String)>;

pub(super) fn supported(board: &Value) -> bool {
    board["instance"].is_string()
        && items(&board["capabilities"])
            .iter()
            .any(|c| c == "execution.grants.v1")
}

pub(super) fn explicit(s: &str) -> bool {
    matches!(
        s.trim()
            .trim_end_matches(['。', '.'])
            .to_ascii_lowercase()
            .as_str(),
        "只运行这个目标"
            | "只运行本次目标"
            | "只跑这个目标"
            | "只运行这个任务"
            | "单目标执行"
            | "run only this goal"
            | "run this goal only"
    )
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Page {
    #[default]
    Goals,
    History,
    Review,
    Stop,
    Receipt,
}
#[derive(Default)]
pub(super) struct Panel {
    project: String,
    instance: String,
    goal: String,
    page: Page,
    selected: usize,
    scroll: u16,
    list: Value,
    calls: u32,
    minutes: u32,
    children: usize,
    meetings: bool,
    editor: Option<(bool, Editor)>,
    query: Value,
    view: Value,
    retry: Option<Value>,
    message: String,
}
const RULES: [&str; 3] = ["scope", "current", "none"];

impl Panel {
    fn start(project: String, instance: String, goal: String) -> Self {
        Self {
            project,
            instance,
            goal,
            calls: 12,
            minutes: 60,
            ..Self::default()
        }
    }
    fn dispatch(&mut self, r: Value) -> Dispatch {
        self.message.clear();
        self.retry = Some(r.clone());
        Some((Op::GoalGrant, r.to_string()))
    }
    fn reload(&mut self) -> Dispatch {
        self.dispatch(json!({"action":"grant.list","expected_instance":self.instance}))
    }
    fn active(&self) -> Option<&Value> {
        items(&self.list["grants"])
            .iter()
            .find(|v| v["state"] == "active")
    }
    fn choices(&self) -> &[Value] {
        items(
            &self.list[if self.page == Page::History {
                "grants"
            } else {
                "goals"
            }],
        )
    }
    fn selected(&self) -> Option<&Value> {
        self.choices().get(self.selected)
    }
    fn select_goal(&mut self) {
        self.page = Page::Goals;
        self.scroll = 0;
        self.selected = items(&self.list["goals"])
            .iter()
            .position(|o| o["id"] == self.goal)
            .unwrap_or(0);
    }
    fn show(&mut self, op: &str, v: Value) {
        self.retry = None;
        self.scroll = 0;
        self.message.clear();
        match op {
            "grant.list" => {
                if self.list.is_object() && self.list["version"] != v["version"] {
                    self.message = format!(
                        "v{} → v{} · {}",
                        self.list["version"],
                        v["version"],
                        tr("Review again", "请重新核对")
                    );
                }
                self.list = v;
                self.select_goal();
                if self.active().is_some() {
                    self.page = Page::History;
                    self.selected = 0;
                } else if !self.goal.is_empty()
                    && self.selected().is_none_or(|o| o["id"] != self.goal)
                {
                    // A late receipt cannot silently target the next goal.
                    self.selected = self.choices().len();
                    self.message = tr(
                        "Goal unavailable · ↑↓ choose another",
                        "原目标不可用 · ↑↓ 另选",
                    )
                    .into();
                }
            }
            "grant.preview" => {
                self.page = Page::Review;
                self.view = v;
            }
            _ => {
                self.page = Page::Receipt;
                self.view = v;
            }
        }
    }
    pub(super) fn failed(&mut self, e: String) {
        self.message = format!(
            "{} · {e}",
            tr("F5 reload · F6 retry", "F5 刷新 · F6 原号重试")
        );
    }
    pub(super) fn paste(&mut self, raw: &str) {
        if let Some((_, e)) = &mut self.editor {
            e.insert(raw)
        }
    }
    fn preview(&mut self) -> Dispatch {
        self.goal = text(&self.selected()?["id"]).to_owned();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;
        self.query = json!({"action":"grant.preview","expected_instance":self.instance,"goal":self.goal,
            "deadline_ms":now+u64::from(self.minutes)*60_000,"max_calls":self.calls,
            "children":RULES[self.children],"meetings":self.meetings});
        self.dispatch(self.query.clone())
    }
    fn confirm(&mut self) -> Dispatch {
        if let Some(r) = self.retry.clone().filter(|r| r["request_id"].is_string()) {
            return self.dispatch(r);
        }
        let mut r = match self.page {
            Page::Stop => {
                json!({"action":"grant.stop","expected_instance":self.instance,"grant_id":self.view["grant_id"]})
            }
            Page::Review if self.view["review_id"].is_string() => {
                let mut r = self.query.clone();
                r["action"] = json!(match text(&self.view["step"]) {
                    "pause" => "grant.pause",
                    "authorize" => "grant.apply",
                    _ => return None,
                });
                r["review_id"] = self.view["review_id"].clone();
                r
            }
            _ => return None,
        };
        match mint_random_hex(16) {
            Ok(id) => r["request_id"] = json!(id),
            Err(e) => {
                self.message = e.to_string();
                return None;
            }
        }
        self.dispatch(r)
    }

    fn key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        if let Some((calls, e)) = &mut self.editor {
            match key {
                Esc => self.editor = None,
                Enter => {
                    let max = if *calls { 1024 } else { 525600 };
                    if let Ok(n) = e.text.trim().parse::<u32>() {
                        if (1..=max).contains(&n) {
                            if *calls {
                                self.calls = n
                            } else {
                                self.minutes = n
                            }
                            self.editor = None;
                            self.message.clear();
                            return None;
                        }
                    }
                    self.message = format!("1–{max}");
                }
                _ => e.edit(key),
            }
            return None;
        }
        self.message.clear();
        match (key, self.page) {
            (F(6), _) => return self.retry.clone().and_then(|r| self.dispatch(r)),
            (F(5), _) => return self.reload(),
            (Char('Y'), Page::Review | Page::Stop) => return self.confirm(),
            (Enter, Page::Goals) => return self.preview(),
            (Enter, Page::Receipt) => return self.reload(),
            (Char('x'), Page::History) if self.selected()?["state"] == "active" => {
                self.view = self.selected()?.clone();
                self.page = Page::Stop;
                self.scroll = 0;
                self.retry = None;
            }
            (Char('h'), Page::Goals) => {
                self.page = Page::History;
                self.selected = 0;
                self.scroll = 0;
            }
            (Char('h') | Enter, Page::History) => {
                if let Some(v) = self.selected() {
                    self.goal = text(&v["goal"]).into();
                }
                self.select_goal()
            }
            (Char('n' | 't'), Page::Goals) => {
                self.editor = Some((key == Char('n'), Editor::default()))
            }
            (Char('m'), Page::Goals) => self.meetings = !self.meetings,
            (Char('c'), Page::Goals) => self.children = (self.children + 1) % RULES.len(),
            (Down | Up, Page::Goals | Page::History) => {
                let count = self.choices().len().max(1);
                self.selected = if key == Down {
                    (self.selected + 1) % count
                } else {
                    self.selected.saturating_sub(1)
                };
                self.scroll = 0;
            }
            (PageDown, _) => self.scroll = self.scroll.saturating_add(3),
            (PageUp, _) => self.scroll = self.scroll.saturating_sub(3),
            (Down, _) => self.scroll = self.scroll.saturating_add(1),
            (Up, _) => self.scroll = self.scroll.saturating_sub(1),
            (Esc, Page::Stop) => {
                self.page = Page::History;
                self.retry = None;
                self.scroll = 0;
            }
            (Esc, _) => {
                self.retry = None;
                self.select_goal();
            }
            _ => {}
        }
        None
    }
}

impl App {
    pub(super) fn open_goal_grant(&mut self) -> Dispatch {
        let b = &self.data["board"];
        if !supported(b) {
            self.dialog = Some(Dialog::Notice(
                tr(
                    "Select an on-demand project with a daemon that supports goal grants.",
                    "请在支持单目标授权的守护进程中选择按需项目。",
                )
                .into(),
            ));
            return None;
        }
        let goal = self
            .rows
            .get(self.selected)
            .filter(|r| r.ops.contains(&Op::GoalGrant))
            .map(|r| r.id.clone())
            .unwrap_or_default();
        self.grant
            .insert(Panel::start(
                self.project.clone(),
                text(&b["instance"]).into(),
                goal,
            ))
            .reload()
    }
    pub(super) fn review_goal_receipt(&mut self, v: &Value) -> Dispatch {
        self.grant
            .insert(Panel::start(
                text(&v["project"]).into(),
                text(&v["instance"]).into(),
                text(&v["id"]).into(),
            ))
            .reload()
    }
    pub(super) fn grant_key(&mut self, key: KeyCode) -> Dispatch {
        let panel = self.grant.as_mut()?;
        if key == KeyCode::Esc
            && panel.editor.is_none()
            && matches!(panel.page, Page::Goals | Page::Receipt)
        {
            self.grant = None;
            if self.staffing.is_some() {
                return None;
            }
            return Some((Op::Refresh, String::new()));
        }
        panel.key(key)
    }
    pub(super) async fn grant_action(&mut self, c: &AdminClient, raw: &str) -> Result<()> {
        let r: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let Some(panel) = self.grant.as_mut() else {
            return Ok(());
        };
        let v = c.work(&panel.project, r.clone()).await?;
        if v["instance"] != panel.instance {
            return Err(tr("Project changed", "项目实例已变").into());
        }
        if r["action"] == "grant.apply" && explicit(&self.composer.draft.editor.text) {
            self.composer.draft.editor = Editor::default();
        }
        panel.show(text(&r["action"]), v);
        Ok(())
    }
}
