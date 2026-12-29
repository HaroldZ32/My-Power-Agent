//! Contextual work questions stay local. Only typed projections loaded from
//! the service supply destinations. Names, notes and replies are display text.
use super::*;

type Dispatch = Option<(Op, String)>;

pub(super) struct Link {
    pub title: String,
    pub target: Value,
}

#[cfg(test)]
mod tests;

fn required<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value[field]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
}

pub(super) fn link_error(error: String) -> String {
    if error.contains("stale_project_instance") || error.contains("project_not_found") {
        return tr(
            "Project changed. Reopen it from Work.",
            "工程已变化，请从工作看板重新打开。",
        )
        .into();
    }
    if [
        "work_identity_changed",
        "stale_person_identity",
        "agent_not_found",
        "person_not_in_project",
    ]
    .iter()
    .any(|code| error.contains(code))
    {
        return tr(
            "Membership changed. Reopen People in this project.",
            "任职已变化，请从本工程重新打开人员页。",
        )
        .into();
    }
    if ["unknown_work_order", "group_not_found", "meeting_not_found"]
        .iter()
        .any(|code| error.contains(code))
    {
        return tr(
            "Item unavailable. Return to the list and refresh.",
            "关联对象已失效，请返回列表刷新。",
        )
        .into();
    }
    error
}

fn destination(row: &Value, scope: &Value) -> Option<Link> {
    let view = required(row, "view")?;
    let mut target = json!({"view":view});
    let name = text(&row["name"]);
    if view != "projects" {
        for field in ["project", "instance"] {
            let value = required(row, field)?;
            if scope[field].is_string() && scope[field] != value {
                return None;
            }
            target[field] = json!(value);
        }
    } else if scope["instance"].is_string() {
        return None;
    }
    let extra = match view {
        "projects" | "orders" => {
            if let Some(mode @ ("all" | "attention" | "decisions")) = row["filter"].as_str() {
                target["filter"] = json!(mode);
                work::label(mode).to_owned()
            } else {
                String::new()
            }
        }
        "project" | "team" | "decisions" => String::new(),
        "person" => {
            target["identity"] = json!(required(row, "identity")?);
            let id = required(row, "agent_id")?;
            target["agent_id"] = json!(id);
            format!("{name} #{id}")
        }
        "order" => {
            let id = required(row, "order_id")?;
            target["order_id"] = json!(id);
            let relation = match text(&row["relation"]) {
                "dependency" => tr("Upstream", "上游"),
                "attention" => tr("Needs attention", "需关注"),
                "decision" => tr("Needs a decision", "待我处理"),
                "parent" => tr("Parent goal", "上级目标"),
                _ => "",
            };
            format!("{relation} {name} {id}")
        }
        "meeting" => {
            let id = required(row, "id")?;
            target["id"] = json!(id);
            id.into()
        }
        "groups" => {
            for key in ["group_id", "order_id"] {
                if let Some(id) = required(row, key) {
                    target[key] = json!(id);
                    break;
                }
            }
            if target["group_id"] == "ungrouped" {
                tr("Ungrouped", "未分组").into()
            } else {
                format!("{name} {}", text(&target["group_id"]))
            }
        }
        _ => return None,
    };
    let title = match view {
        "person" if row["relation"] == "historical_owner" => tr("Former owner", "原责任人"),
        "person" => tr("View person", "查看成员"),
        "project" => tr("View project", "查看工程"),
        "order" => tr("Open task", "打开工单"),
        "meeting" => tr("Open meeting", "打开会议"),
        _ => work::label(view),
    };
    Some(Link {
        title: view::visible(&format!("{title} {extra} · {}", text(&row["project"])))
            .replace('\n', " "),
        target,
    })
}

fn person(scope: &Value, p: &Value) -> Value {
    json!({"view":"person","project":scope["project"],"instance":scope["instance"],
        "name":p["name"],"agent_id":p["id"],"identity":p["identity"]})
}

fn links(source: &Value) -> Vec<Value> {
    let scope = source;
    let mut out = vec![];
    if source["reason"] == "work" && source["status"] == "answer" {
        return items(&source["links"]).to_vec();
    }
    if source["reason"] == "choose_member" && source["status"] == "answer" {
        return items(&source["people"])
            .iter()
            .map(|p| person(scope, p))
            .collect();
    }
    let named = source["reason"] == "progress" && source["status"] == "answer";
    if named {
        out.extend(items(&source["people"]).iter().map(|p| person(scope, p)));
    }
    if named || source["status"] == "done" {
        let relation = if source["topic"] == "attention" {
            "attention"
        } else {
            "task"
        };
        for task in items(&source["cards"]).iter().take(24) {
            out.push(
                json!({"view":"order","project":scope["project"],"instance":scope["instance"],
                "order_id":task["id"],"name":task["outcome"],"relation":relation}),
            );
        }
    }
    let reviewed = match text(&source["status"]) {
        "review" => Some(&source["preview"]),
        "done" => Some(&source["receipt"]),
        _ => None,
    };
    if let Some(data) = reviewed {
        for p in items(&data["team"]) {
            if source["status"] == "done" || p["on_team"] == true {
                out.push(person(scope, p));
            }
        }
        for effect in items(&data["effects"]) {
            out.push(person(
                scope,
                &json!({"id":effect["agent"],"name":effect["name"],"identity":effect["identity"]}),
            ));
        }
    }
    if !named
        && !matches!(
            text(&source["status"]),
            "review" | "choose" | "created" | "cancelled" | "done"
        )
    {
        return out;
    }
    if scope["instance"].is_string() {
        out.push(json!({"view":"project","project":scope["project"],"instance":scope["instance"]}));
    }
    out
}

impl App {
    // Read only typed references from the visible thread. Freeze the exact
    // destination in the menu: a streaming reply must not retarget a click.
    pub(super) fn home_choices(&mut self, suggest: bool) {
        use composer::{Choice, Search};
        if !self.personal.secretary() || !self.capability("work.links.v1") {
            return;
        }
        let mut options = Vec::new();
        if suggest {
            for prompt in [
                tr("Who is on the team?", "团队目前有多少人，各有哪些任职？"),
                tr(
                    "Which orders are queued?",
                    "现在有哪些排队工单，为什么还在排队？",
                ),
                tr("Which matters need my decision?", "有哪些事项还等我决定？"),
            ] {
                options.push((prompt.to_owned(), Choice::Suggestion(prompt.to_owned())));
            }
        } else {
            let mut seen = std::collections::BTreeSet::new();
            let mut add = |row: Value| {
                if options.len() >= 64 {
                    return;
                }
                if let Some(link) = destination(&row, &Value::Null) {
                    if seen.insert(link.target.to_string()) {
                        let op = if link.target["view"] == "person" {
                            Op::People
                        } else {
                            Op::Work
                        };
                        options.push((link.title, Choice::Related(op, link.target)));
                    }
                }
            };
            let visible = self.personal.visible().collect::<Vec<_>>();
            for turn in visible.into_iter().rev().filter(|t| t["status"] == "done") {
                for group in items(&turn["observed_orders"]) {
                    for order in items(&group["items"]) {
                        add(
                            json!({"view":"order","project":group["project"],"instance":group["instance"],
                            "order_id":order["order_id"],"name":order["title"]}),
                        );
                    }
                }
                for p in items(&turn["references"]["people"]) {
                    // New references are authenticated lookup rows. Older records
                    // can additionally mark a link as ambiguous or unmentioned.
                    if p["mentioned"] != false && p["ambiguous_order"] != true {
                        add(person(p, p));
                    }
                }
                for call in items(&turn["calls"]) {
                    if call["tool"] == "chat_lookup" && call["state"] == "verified" {
                        let scope = &call["source"];
                        add(
                            json!({"view":"project","project":scope["project"],"instance":scope["instance"]}),
                        );
                    }
                }
            }
        }
        if options.is_empty() {
            self.notice = tr(
                "No linked work in this conversation",
                "本会话还没有关联工作",
            )
            .into();
            return;
        }
        self.composer.menu = Some(Search {
            contacts: true,
            mention: false,
            query: String::new(),
            selected: 0,
            options,
        });
    }

    pub(super) fn answer_links(&self) -> Vec<Link> {
        if !self.capability("work.links.v1") {
            return vec![];
        }
        let Some(source) = ["local_answer", "proposal", "progress"]
            .into_iter()
            .map(|k| &self.data[k])
            .find(|v| v.is_object())
        else {
            return vec![];
        };
        if source["instance"].is_string()
            && (source["instance"] != self.data["board"]["instance"]
                || source["project"] != self.project)
        {
            return vec![];
        }
        if !source["instance"].is_string()
            && (source["reason"] != "work" || self.nav.focus.is_object())
        {
            return vec![];
        }
        let mut result = vec![];
        for row in links(source).iter().take(32) {
            if let Some(link) = destination(row, source) {
                if !result.iter().any(|v: &Link| v.target == link.target) {
                    result.push(link);
                }
            }
        }
        result
    }

    pub(super) fn show_links(&mut self) {
        let count = self.answer_links().len();
        if count == 0 {
            self.notice = if self.nav.focus.is_object() {
                tr(
                    "No linked work. Esc to return.",
                    "暂无关联工作，按 Esc 返回。",
                )
            } else {
                tr(
                    "No linked work. Try /work.",
                    "暂无关联工作，请用 /work 查看。",
                )
            }
            .into();
            return;
        }
        self.nav.picker = Editor::default();
        self.dialog = Some(Dialog::Pick((0..count).map(Op::OpenLink).collect(), 0));
    }

    pub(super) fn follow_link(&self, index: usize) -> Dispatch {
        let links = self.answer_links();
        let target = &links.get(index)?.target;
        let op = if matches!(text(&target["view"]), "person" | "groups") {
            Op::People
        } else {
            Op::Work
        };
        Some((op, target.to_string()))
    }

    pub(super) fn work_choices(&self) -> Vec<(String, composer::Choice)> {
        let mut choices = Vec::new();
        if !self.capability("work.links.v1") {
            return choices;
        }
        let focused = self.nav.focus.is_object();
        let mut add = |topic: &str, label: &str, global: bool| {
            let mut q = if focused {
                self.nav.focus.clone()
            } else if global || self.project.is_empty() {
                json!({})
            } else {
                json!({"project":self.project,"instance":self.data["board"]["instance"]})
            };
            q["action"] = json!("work.answer");
            q["topic"] = json!(topic);
            choices.push((
                label.to_owned(),
                composer::Choice::Related(Op::WorkQuestion, q),
            ));
        };
        add("progress", tr("Progress", "进度"), false);
        add("attention", tr("Blockers", "阻塞"), false);
        add("decisions", tr("My decisions", "待我处理"), false);
        if focused && self.can_track_focus() {
            choices.push((
                tr("Track this order", "跟踪本工单").into(),
                composer::Choice::Perform(Op::BriefingPick(briefing::Pick::TrackFocus)),
            ));
        } else if !focused && !self.project.is_empty() {
            add(
                "progress",
                tr("All projects · Progress", "全部项目 · 进展"),
                true,
            );
            add(
                "attention",
                tr("All projects · Blockers", "全部项目 · 阻塞"),
                true,
            );
            add("groups", tr("Group progress", "各组进展"), false);
            if self.capability("secretary.team.v1") {
                add("team_count", tr("Team size", "团队人数"), false);
                add("team_names", tr("Team names", "团队名单"), false);
                add("team_load", tr("Team load", "团队负载"), false);
                add("team_leader", tr("Team leader", "负责人"), false);
                add("team_members", tr("Team members", "工程成员"), false);
            }
        }
        choices
    }

    pub(super) fn focused_key(&mut self, key: KeyEvent) -> Dispatch {
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            Char('o') if ctrl => self.show_links(),
            Char('r') if ctrl => return Some((Op::Refresh, String::new())),
            Char('k') if ctrl => {
                self.composer.menu = Some(composer::Search {
                    contacts: false,
                    mention: false,
                    query: String::new(),
                    selected: 0,
                    options: self.work_choices(),
                });
            }
            Char('n' | 'j') if ctrl || matches!(key.modifiers, KeyModifiers::ALT) => {
                self.composer.draft.editor.multiline("\n")
            }
            Char(_) if ctrl => (),
            Enter => {
                self.notice = tr(
                    "Ctrl+K · Local work details. Draft kept.",
                    "Ctrl+K 选择本机工作详情，原稿已保留。",
                )
                .into()
            }
            Up | Down => self.composer.draft.recall(key.code == Up),
            _ => self.composer.draft.editor.edit(key.code),
        }
        None
    }

    pub(super) async fn query_work(&mut self, client: &AdminClient, value: &str) -> Result<()> {
        let req: Value = serde_json::from_str(value).map_err(|_| "invalid_work_question")?;
        if req["action"] != "work.answer" {
            return Err("invalid_work_question".into());
        }
        let answer = client.secretary(req.clone()).await.map_err(link_error)?;
        if answer["instance"] != req["instance"]
            || answer["project"] != req["project"]
            || answer["status"] != "answer"
            || answer["reason"] != "work"
        {
            return Err(tr(
                "Work changed. Reopen in Work.",
                "工作已变化，请从看板重新打开。",
            )
            .into());
        }
        self.data["local_answer"] = answer;
        Ok(())
    }

    pub(super) async fn ask_about(&mut self, client: &AdminClient, scope: &Value) -> Result<()> {
        let project = required(scope, "project").ok_or("invalid_work_question")?;
        let mut focus = scope.clone();
        focus
            .as_object_mut()
            .ok_or("invalid_work_question")?
            .remove("view");
        let mut next = App {
            tab: Tab::Conversation,
            project: project.into(),
            data: json!({"board":{"instance":focus["instance"]}}),
            ..Default::default()
        };
        next.appearance.saved = self.appearance.saved;
        next.room.status = self.room.status.clone();
        next.nav.focus = focus;
        if !next.capability("work.links.v1") {
            return Err("work_links_unavailable".into());
        }
        let mut req = next.nav.focus.clone();
        req["action"] = json!("work.answer");
        req["topic"] = json!("progress");
        next.query_work(client, &req.to_string()).await?;
        next.nav.origin = Some(Box::new(std::mem::take(self)));
        *self = next;
        Ok(())
    }
}

fn team_summary(answer: &Value) -> String {
    if answer["topic"] == "team_unchanged" {
        return tr("No changes made to the team.", "好的，团队未变更。").into();
    }
    let n = &answer["total"];
    let leaders = &answer["leaders"];
    let count = if answer["topic"] == "team_leader" {
        if leaders == 0 {
            tr("No leader assigned", "尚未任命负责人").to_owned()
        } else {
            tr("Current leader", "现任负责人").to_owned()
        }
    } else if answer["topic"] == "team_members" {
        format!(
            "{n} {}",
            tr("people, excluding the leader", "人，不含负责人")
        )
    } else {
        format!(
            "{n} {} {leaders} {}",
            tr("people, including", "人，含"),
            tr("leader(s)", "位负责人")
        )
    };
    let when = conversation::time_label(answer["observed_ms"].as_i64().unwrap_or_default());
    let mut lines = vec![format!("{count} · {when}")];
    let people = items(&answer["people"]);
    if !people.is_empty() {
        lines.push(
            people
                .iter()
                .take(12)
                .map(|p| {
                    let role = if p["role"] == "leader" {
                        tr("Leader", "负责人")
                    } else {
                        tr("Member", "成员")
                    };
                    let work = if p["work"].is_number() {
                        format!(" · {} {}", tr("open", "未结"), p["work"])
                    } else {
                        String::new()
                    };
                    format!(
                        "{} #{} ({role}{work})",
                        text(&p["display_name"]),
                        text(&p["agent_id"])
                    )
                })
                .collect::<Vec<_>>()
                .join("  "),
        );
    }
    if people.len() > 12 {
        lines.push(tr("First 12 shown", "仅显示前 12 人").into());
    }
    lines.push(tr("Ctrl+O Open team", "Ctrl+O 打开团队").into());
    lines.join("\n")
}

pub(super) fn summary(answer: &Value) -> String {
    if text(&answer["topic"]).starts_with("team_") {
        return team_summary(answer);
    }
    let mut lines = vec![];
    for row in items(&answer["lines"]).iter().take(5) {
        let title = if row["group_id"] == "ungrouped" {
            tr("Ungrouped", "未分组")
        } else {
            text(&row["title"])
        };
        let line = match text(&row["kind"]) {
            "order" => {
                let phase = work::label(row["phase"].as_str().unwrap_or(text(&row["state"])));
                let next = row["next"].as_str().map(work::label).unwrap_or_default();
                let state = text(&row["actor"]);
                let actor = if state.is_empty() {
                    String::new()
                } else if state.chars().all(|c| c.is_ascii_digit()) {
                    format!("#{state}")
                } else {
                    work::label(state).to_owned()
                };
                let why = items(&row["blockers"])
                    .first()
                    .map(|v| work::reason(text(v)))
                    .unwrap_or_default();
                format!(
                    "{} · {phase} · {next} {actor} {why} · {title}",
                    text(&row["order_id"])
                )
            }
            "project" => format!(
                "{} · {} {} · {} {}",
                text(&row["project"]),
                work::label("attention"),
                row["attention"],
                work::label("decisions"),
                row["decisions"]
            ),
            "meeting" => format!("{title} · {}", work::label(text(&row["state"]))),
            "group" => format!(
                "{title} · {} {} · {} {} · {} {}",
                work::label("orders"),
                row["orders"],
                tr("Blocked", "阻塞"),
                row["blocked"],
                work::label("decisions"),
                row["decisions"]
            ),
            "person" => format!(
                "{title} #{} · {} {} · {} {}",
                text(&row["agent_id"]),
                work::label("queued"),
                row["counts"]["queued"],
                work::label("waiting"),
                row["counts"]["waiting"]
            ),
            _ => continue,
        };
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(tr("No results", "暂无记录").into());
    } else if items(&answer["lines"]).len() > 5 {
        lines.push(tr("Showing the first five entries", "显示前五条").into());
    }
    lines.push(tr("Ctrl+O Open related work", "Ctrl+O 打开关联工作").into());
    lines.join("\n")
}
