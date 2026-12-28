//! Local forms for an accepted goal. Filling in destinations can queue a
//! read-only Leader Run. Each resulting delivery needs its own decision.
use super::*;
use agent_channel::orchestrator::git::validate_git_branch_name;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::console) enum Choice {
    Both,
    Archive,
    Github,
}

impl Choice {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Both => tr("Archive and pull request", "源码包和 PR"),
            Self::Archive => tr("Archive only", "仅源码包"),
            Self::Github => tr("Pull request only", "仅 PR"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Archive,
    Repository,
    Branch,
    Title,
    Revision,
    Commit,
}

impl Field {
    fn prompt(self) -> &'static str {
        match self {
            Self::Archive => tr("New .tar file · absolute path", "新 .tar 源码包的绝对路径"),
            Self::Repository => tr(
                "GitHub owner/repo · no token",
                "GitHub 所有者/仓库名，勿填令牌",
            ),
            Self::Branch => tr(
                "New branch, e.g. delivery/login",
                "新分支短名，例如 delivery/login",
            ),
            Self::Title => tr("Public pull request title", "公开的 PR 标题"),
            Self::Revision => tr(
                "MPA version matching the base",
                "与基线内容一致的 MPA 版本号",
            ),
            Self::Commit => tr("Base commit · 40 hex digits", "基线提交号，完整 40 位"),
        }
    }

    fn valid(self, value: &str, base: &str) -> bool {
        if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
            return false;
        }
        match self {
            Self::Archive => {
                value.starts_with('/')
                    && value.ends_with(".tar")
                    && value.len() <= 4096
                    && !value
                        .split('/')
                        .skip(1)
                        .any(|s| matches!(s, "" | "." | ".."))
            }
            Self::Repository => value.split_once('/').is_some_and(|(a, b)| {
                [a, b].iter().all(|part| {
                    !part.is_empty()
                        && part.len() <= 100
                        && !part.starts_with('.')
                        && !part.ends_with('.')
                        && !part.ends_with(".git")
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
            }),
            Self::Branch => {
                !value.starts_with("refs/")
                    && validate_git_branch_name(value).is_ok()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
                    && !format!("refs/heads/{value}").eq_ignore_ascii_case(base)
            }
            Self::Title => value.len() <= 240,
            Self::Revision => value.parse::<i64>().is_ok_and(|v| v > 0),
            Self::Commit => value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        }
    }
}

pub(in crate::console) struct TargetForm {
    fields: Vec<(Field, Editor)>,
    index: usize,
    base: String,
    invalid: bool,
    request: Value,
}

impl TargetForm {
    pub(in crate::console) fn prompt(&self) -> String {
        let field = self.fields[self.index].0;
        let mut prompt = format!(
            "{}/{}  {}",
            self.index + 1,
            self.fields.len(),
            field.prompt()
        );
        if matches!(field, Field::Revision | Field::Commit | Field::Branch) {
            prompt.push_str(&format!("\n{}  {}", tr("Base", "基线"), self.base));
        }
        if self.invalid {
            prompt.insert_str(0, tr("Invalid input\n", "请修改本项\n"));
        }
        prompt
    }

    pub(in crate::console) fn editor(&self) -> &Editor {
        &self.fields[self.index].1
    }

    pub(in crate::console) fn paste(&mut self, value: &str) {
        self.invalid = value.chars().any(char::is_control);
        if !self.invalid {
            self.fields[self.index].1.insert(value);
        }
    }

    pub(in crate::console) fn key(&mut self, code: KeyCode) -> Option<Value> {
        if self.invalid && matches!(code, KeyCode::Enter | KeyCode::Tab) {
            return None;
        }
        self.invalid = false;
        match code {
            KeyCode::Up | KeyCode::BackTab => self.index = self.index.saturating_sub(1),
            KeyCode::Enter | KeyCode::Tab => {
                let (field, editor) = &self.fields[self.index];
                if !field.valid(&editor.text, &self.base) {
                    self.invalid = true;
                } else if self.index + 1 < self.fields.len() {
                    self.index += 1;
                } else if code == KeyCode::Enter {
                    return self.build();
                }
            }
            _ => self.fields[self.index].1.edit(code),
        }
        None
    }

    fn build(&self) -> Option<Value> {
        use Field::*;
        let get = |f| {
            self.fields
                .iter()
                .find(|(field, _)| *field == f)
                .map(|(_, editor)| editor.text.as_str())
        };
        let mut request = self.request.clone();
        let mut targets = Vec::new();
        if let Some(path) = get(Archive) {
            targets.push(json!({"method":"archive","destination":path}));
        }
        if let Some(repo) = get(Repository) {
            targets.push(json!({
                "method":"github","destination":{"repository":repo,"base_ref":self.base,
                    "target_ref":format!("refs/heads/{}",get(Branch)?),
                    "pull_request":{"title":get(Title)?}},
                "baseline":{"revision":get(Revision)?.parse::<i64>().ok()?,
                    "commit":get(Commit)?.to_ascii_lowercase()}
            }));
        }
        request["targets"] = Value::Array(targets);
        Some(request)
    }
}

fn stale() -> String {
    tr(
        "Goal or project changed. Refresh and check again.",
        "目标或项目已变化，请刷新后重新核对。",
    )
    .into()
}

struct Goal<'a> {
    order: &'a Value,
    matter: &'a Value,
    archive: bool,
    base: Option<&'a str>,
}

impl Goal<'_> {
    fn choices(&self) -> Vec<Choice> {
        match (self.archive, self.base.is_some()) {
            (true, true) => vec![Choice::Both, Choice::Archive, Choice::Github],
            (true, false) => vec![Choice::Archive],
            (false, true) => vec![Choice::Github],
            _ => vec![],
        }
    }
}

impl App {
    fn target_goal<'a>(&'a self, order: &'a Value) -> Option<Goal<'a>> {
        let board = &self.data["board"];
        let id = order["id"].as_str()?;
        let rev = order["integration"]["promoted_revision"].as_u64()?;
        if self.project.is_empty()
            || board["project"] != self.project
            || board["status"] != "active"
            || text(&board["instance"]).is_empty()
            || !board["version"].is_u64()
            || !board["leader"].is_string()
            || !self.room.delivery.allows(Access::DeliveryView)
            || !items(&self.room.status["capabilities"])
                .iter()
                .any(|c| c == "delivery.plan.v1")
            || id.is_empty()
            || order["state"] != "ACCEPTED"
            || rev < 2
            || text(&order["integration"]["snapshot_id"]).is_empty()
        {
            return None;
        }
        let matter = self.room.matters.iter().find(|m| {
            m["project"] == self.project
                && m["instance"] == board["instance"]
                && m["order_id"] == id
                && !matches!(text(&m["state"]), "done" | "cancelled")
        })?;
        let mut goal = Goal {
            order,
            matter,
            archive: false,
            base: None,
        };
        for request in items(&order["delivery_requests"]) {
            let planned = items(&board["orders"]).iter().any(|other| {
                let p = &other["delivery_plan"];
                p["order_id"] == id
                    && p["revision"] == rev
                    && (other["state"] != "CANCELLED" || !p["delivery_ids"].is_null())
                    && items(&p["requests"]).contains(request)
            });
            if planned {
                continue;
            }
            match text(&request["method"]) {
                "archive" => goal.archive = true,
                "github" if request["pull_request"] == true && request["merge"] == false => {
                    let base = request["base_ref"].as_str()?;
                    validate_git_branch_name(base.strip_prefix("refs/heads/")?).ok()?;
                    goal.base = Some(base);
                }
                _ => return None,
            }
        }
        (goal.archive || goal.base.is_some()).then_some(goal)
    }

    pub(super) fn target_rows(&self) -> Vec<Row> {
        items(&self.data["board"]["orders"])
            .iter()
            .filter_map(|order| self.target_goal(order))
            .map(|goal| {
                let id = text(&goal.order["id"]);
                let rev = &goal.order["integration"]["promoted_revision"];
                let outcome = text(&goal.order["outcome"]);
                let hint = tr(
                    "Enter private destinations here. Each delivery needs separate approval.",
                    "在此填写私有目标。Leader 提案后，各项交付还需单独授权。",
                );
                let mut detail = format!("{outcome}\n\n{id}\n{hint}");
                if goal.archive {
                    detail.push_str(tr("\nSource archive (.tar)", "\n源码包 (.tar)"));
                }
                if let Some(base) = goal.base {
                    let limit = tr("PR only, no merge", "只提 PR，不合并");
                    detail.push_str(&format!("\nGitHub → {base} · {limit}"));
                }
                let title = tr("Set destinations", "补充交付目标");
                rows::shared(
                    &format!("{title} · V{rev}"),
                    outcome,
                    detail,
                    format!("targets:{id}"),
                    goal.choices().into_iter().map(Action::Prepare).collect(),
                )
            })
            .collect()
    }

    fn selected_goal(&self) -> Option<Goal<'_>> {
        let id = self.rows.get(self.selected)?.id.strip_prefix("targets:")?;
        let order = items(&self.data["board"]["orders"])
            .iter()
            .find(|o| o["id"] == id)?;
        self.target_goal(order)
    }

    pub(in crate::console) fn begin_targets(&mut self, choice: Choice) {
        use Field::*;
        let Some(g) = self
            .selected_goal()
            .filter(|g| g.choices().contains(&choice))
        else {
            self.dialog = Some(Dialog::Notice(stale()));
            return;
        };
        let board = &self.data["board"];
        let mut fields = Vec::new();
        if choice != Choice::Github {
            fields.push((Archive, Editor::default()));
        }
        if choice != Choice::Archive {
            fields.extend(
                [Repository, Branch, Title, Revision, Commit].map(|f| (f, Editor::default())),
            );
            // Suggest only the recorded intake version. The user can replace it.
            if let Some(n) = items(&g.matter["receipt"]["steps"])
                .iter()
                .find_map(|s| s["receipt"]["intake"]["revision"].as_u64())
            {
                if let Some((_, editor)) = fields.iter_mut().find(|(field, _)| *field == Revision) {
                    editor.insert(&n.to_string());
                }
            }
        }
        let integration = &g.order["integration"];
        self.dialog = Some(Dialog::Targets(TargetForm {
            fields,
            index: 0,
            invalid: false,
            base: g.base.unwrap_or_default().into(),
            request: json!({"action":"delivery.plan","version":board["version"],"expected_instance":board["instance"],
               "order_id":g.order["id"],"revision":integration["promoted_revision"],"snapshot_id":integration["snapshot_id"]}),
        }));
    }

    fn check_scope(&self, req: &Value) -> Result<()> {
        let g = self.selected_goal().ok_or_else(stale)?;
        let b = &self.data["board"];
        if req["expected_instance"] != b["instance"]
            || req["version"] != b["version"]
            || req["order_id"] != g.order["id"]
            || req["revision"] != g.order["integration"]["promoted_revision"]
            || req["snapshot_id"] != g.order["integration"]["snapshot_id"]
            || items(&req["targets"]).is_empty()
            || items(&req["targets"])
                .iter()
                .any(|t| match text(&t["method"]) {
                    "archive" => !g.archive,
                    "github" => g.base.is_none() || t["destination"]["base_ref"].as_str() != g.base,
                    _ => true,
                })
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) async fn review_targets(&mut self, client: &AdminClient) -> Result<()> {
        let req = self.room.targets.take().ok_or_else(stale)?;
        self.check_scope(&req)?;
        let version = |revision: &Value| json!({"action":"version.get","revision":revision});
        let source = client
            .work(&self.project, version(&req["revision"]))
            .await?;
        let base = if let Some(t) = items(&req["targets"])
            .iter()
            .find(|t| t["method"] == "github")
        {
            client
                .work(&self.project, version(&t["baseline"]["revision"]))
                .await?
        } else {
            Value::Null
        };
        self.show_targets(req, &source, &base)
    }

    pub(super) fn show_targets(
        &mut self,
        mut req: Value,
        source: &Value,
        base: &Value,
    ) -> Result<()> {
        self.check_scope(&req)?;
        if source["uid"] != req["expected_instance"]
            || source["action"] != "version.promote"
            || source["order_id"] != req["order_id"]
            || source["revision"] != req["revision"]
            || source["snapshot_id"] != req["snapshot_id"]
            || source["verification"]["passed"] != true
            || source["verification"]["snapshot_id"] != req["snapshot_id"]
        {
            return Err(stale());
        }
        for t in req["targets"].as_array_mut().unwrap() {
            if t["method"] == "github" {
                if base["uid"] != source["uid"]
                    || base["revision"] != t["baseline"]["revision"]
                    || text(&base["snapshot_id"]).is_empty()
                {
                    return Err(stale());
                }
                t["baseline"]["snapshot_id"] = base["snapshot_id"].clone();
            }
        }
        req["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
        self.room.targets = Some(req);
        self.popup_scroll = 0;
        self.dialog = Some(Dialog::Confirm(
            Op::Talk(Action::SaveTargets),
            String::new(),
        ));
        Ok(())
    }

    pub(super) fn target_review(&self) -> String {
        let Some(req) = &self.room.targets else {
            return stale();
        };
        let board = &self.data["board"];
        let scheduling = if board["automatic"] == true {
            tr("Approved deliveries can run", "已授权的交付可执行")
        } else {
            tr("Waiting for delivery scheduling", "等待启动交付调度")
        };
        let mut lines = vec![
            format!(
                "{} · V{} · {}\n{}",
                self.project,
                req["revision"],
                text(&req["order_id"]),
                scheduling
            ),
            format!(
                "{}  {}\n{}  {}",
                tr("Project instance", "项目实例"),
                text(&req["expected_instance"]),
                tr("Verified snapshot", "验收快照"),
                text(&req["snapshot_id"])
            ),
        ];
        for t in items(&req["targets"]) {
            lines.push(delivery::target(t));
            if t["method"] == "github" {
                let b = &t["baseline"];
                lines.push(format!(
                    "{} V{}\n{}  {}\n{}  {}\n{}",
                    tr("Baseline", "基线"),
                    b["revision"],
                    tr("Snapshot", "快照"),
                    text(&b["snapshot_id"]),
                    tr("Commit", "提交"),
                    text(&b["commit"]),
                    tr("PR only, no merge", "只提 PR，不合并")
                ));
            }
        }
        lines.join("\n\n")
    }

    pub(super) fn take_targets(&mut self) -> Result<Value> {
        let req = self
            .room
            .targets
            .take()
            .filter(|r| r["request_id"].is_string())
            .ok_or_else(stale)?;
        self.check_scope(&req)?;
        Ok(req)
    }

    pub(super) async fn save_targets(&mut self, client: &AdminClient) -> Result<()> {
        let req = self.take_targets()?;
        if let Err(e) = client.work(&self.project, req).await {
            let _ = self.load_room(client, self.project.clone(), false).await;
            return Err(format!(
                "{}\n{e}",
                tr(
                    "Check the current tasks before retrying.",
                    "重试前请先检查当前工单。"
                )
            ));
        }
        if self
            .load_room(client, self.project.clone(), false)
            .await
            .is_err()
        {
            self.notice = tr(
                "Task queued. Press R to reload.",
                "准备单已登记，请按 R 刷新。",
            )
            .into();
            return Ok(());
        }
        self.notice = tr(
            "Queued for the Leader. Review each delivery separately.",
            "已交给 Leader 准备，各项交付仍需单独核对。",
        )
        .into();
        Ok(())
    }
}
