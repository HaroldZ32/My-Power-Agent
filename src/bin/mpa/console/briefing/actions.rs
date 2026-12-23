use super::*;

#[derive(Debug, PartialEq)]
enum Command {
    Read,
    Next,
    Track(Option<usize>),
    Set(bool),
    Item(usize, bool),
}

fn command(raw: &str) -> Option<Command> {
    let prompt = raw.trim_end_matches(['?', '？', '。']);
    match prompt {
        "简报"
        | "上线简报"
        | "看看简报"
        | "我不在的时候发生了什么"
        | "我不在时发生了什么"
        | "briefing"
        | "/briefing" => Some(Command::Read),
        "盯一下" | "帮我盯一下" | "track this" => Some(Command::Track(None)),
        "更多简报" | "下一页简报" | "more briefing" => Some(Command::Next),
        "开启上线简报" | "开启简报" | "enable briefing" => Some(Command::Set(true)),
        "关闭上线简报" | "关闭简报" | "disable briefing" => Some(Command::Set(false)),
        _ => {
            if let Some(Command::Item(index, false)) = prompt
                .strip_prefix("盯一下")
                .filter(|s| s.starts_with("简报第"))
                .and_then(command)
            {
                return Some(Command::Track(Some(index)));
            }
            for (prefix, open) in [
                ("追问简报第", false),
                ("简报第", false),
                ("办理简报第", true),
                ("办理第", true),
                ("briefing ", false),
                ("handle ", true),
            ] {
                if let Some(rest) = prompt.strip_prefix(prefix) {
                    let n = if prefix.is_ascii() {
                        rest
                    } else {
                        rest.strip_suffix('条')?
                    };
                    let index = match n {
                        "一" => 1,
                        "二" => 2,
                        "三" => 3,
                        "四" => 4,
                        "五" => 5,
                        "六" => 6,
                        "七" => 7,
                        "八" => 8,
                        "九" => 9,
                        "十" => 10,
                        _ => n.parse::<usize>().ok()?,
                    };
                    return Some(Command::Item(index.checked_sub(1)?, open));
                }
            }
            None
        }
    }
}

fn stale() -> String {
    tr(
        "The briefing changed. Open it again with Ctrl+B.",
        "简报已变化，请按 Ctrl+B 重新核对。",
    )
    .into()
}

impl App {
    pub(in crate::console) fn briefing_command(&self, raw: &str) -> bool {
        match command(raw) {
            Some(Command::Track(None)) => {
                self.briefing.page.is_object() || self.briefing.focus.is_some()
            }
            Some(Command::Item(_, _))
                if raw.starts_with("办理第") || raw.starts_with("handle ") =>
            {
                self.briefing.page.is_object()
            }
            Some(_) => true,
            None => false,
        }
    }

    pub(in crate::console) fn briefing_menu(&mut self) {
        let page = &self.briefing.page;
        let mut options = Vec::new();
        let mut add = |label: String, pick| {
            options.push((label, composer::Choice::Perform(Op::BriefingPick(pick))))
        };
        for (i, row) in items(&page["items"]).iter().enumerate() {
            let label = |verb: &str| {
                format!(
                    "{}  {verb} · {}  {}",
                    i + 1,
                    view::visible(text(&row["project"])),
                    render::summary(row)
                )
            };
            add(label(tr("Open", "办理")), Pick::Open(i));
            if row["kind"] == "order" {
                add(label(tr("Ask", "追问")), Pick::Detail(i));
                if row["category"] != "complete" && row["current"]["version"].is_number() {
                    add(label(tr("Track", "跟踪")), Pick::Track(i));
                }
            } else if row["kind"] == "report" && row["category"] == "decision" {
                add(label(tr("Report", "查看报告")), Pick::Detail(i));
            }
        }
        if page["next"].is_number() {
            add(tr("Next page", "下一页").into(), Pick::Next);
        }
        add(tr("Later", "稍后再看").into(), Pick::Later);
        self.composer.menu = Some(composer::Search {
            contacts: true,
            mention: false,
            query: String::new(),
            selected: 0,
            options,
        });
    }

    fn review_briefing_tracking(&mut self, index: Option<usize>) -> Result<()> {
        let page = &self.briefing.page;
        let (id, row) = if let Some(i) = index {
            (&page["id"], &page["items"][i])
        } else if let Some((id, row)) = &self.briefing.focus {
            (id, row)
        } else {
            let mut orders = items(&page["items"])
                .iter()
                .filter(|v| v["kind"] == "order" && v["category"] != "complete");
            let single = orders
                .next()
                .filter(|_| orders.next().is_none())
                .ok_or_else(|| {
                    tr(
                        "Pick one open order by number.",
                        "请指定一件未结工单，例如「盯一下简报第1条」。",
                    )
                    .to_string()
                })?;
            (&page["id"], single)
        };
        if row["kind"] != "order"
            || row["category"] == "complete"
            || !row["current"]["version"].is_number()
        {
            return Err(tr("Choose an open order.", "请从简报中选择未结工单。").into());
        }
        let change = json!({"action":"briefing.track","briefing_id":id,"event_id":row["event_id"],"project":row["project"],
            "expected_instance":row["instance"],"order_id":row["object"],"version":row["current"]["version"]});
        let review = format!(
            "{}  · {}  v{}\n{}\n{}",
            text(&row["project"]),
            text(&row["object"]),
            row["current"]["version"],
            view::visible(text(&row["current"]["outcome"])),
            tr(
                "Track in this project's shared matters? Existing reminders stay in place.",
                "在该项目共享事项中跟进？沿用已有跟踪和提醒，不会修改工单。"
            )
        );
        self.briefing.change = Some((review.clone(), change));
        self.dialog = Some(Dialog::Confirm(Op::BriefingApply, review));
        Ok(())
    }

    async fn briefing_setting(&mut self, client: &AdminClient, enabled: bool) -> Result<()> {
        if self.project.is_empty() {
            return Err(tr("Choose a project first.", "请先选择一个项目。").into());
        }
        let prior = client
            .secretary(json!({"action":"briefing.settings","project":self.project}))
            .await?;
        if prior["instance"] != self.data["board"]["instance"] {
            return Err(stale());
        }
        if prior["granted"] != true && enabled {
            return Err(tr(
                "Grant this project to the secretary in Settings first.",
                "请先在设置里授权秘书访问本项目。",
            )
            .into());
        }
        if prior["enabled"] == enabled {
            self.notice = if enabled {
                tr("Already enabled", "上线简报已开启")
            } else {
                tr("Already off", "上线简报已关闭")
            }
            .into();
            return Ok(());
        }
        let preview = format!(
            "{}\n{}",
            self.project,
            if enabled {
                tr("Enable local briefings? Keep event references for 30 days and private unread counts only. No model calls.",
               "开启上线简报？本机保留 30 天事件依据，私信只提示未读，不调用模型。")
            } else {
                tr(
                    "Disable briefings and clear this project's event references?",
                    "关闭上线简报并清除本项目已保存的简报依据？",
                )
            }
        );
        let change = json!({"action":"briefing.set","project":self.project,"enabled":enabled,"expected_instance":prior["instance"],
            "policy_version":prior["policy_version"],"version":prior["version"],"request_id":mint_random_hex(16).map_err(|e|e.to_string())?});
        self.briefing.change = Some((preview.clone(), change));
        self.dialog = Some(Dialog::Confirm(Op::BriefingApply, preview));
        Ok(())
    }

    pub(in crate::console) async fn briefing_action(
        &mut self,
        client: &AdminClient,
        op: Op,
        value: &str,
    ) -> Result<()> {
        if op == Op::BriefingApply {
            let (review, request) = self.briefing.change.as_ref().ok_or_else(stale)?;
            if request["action"] == "briefing.track" {
                if review != value {
                    return Err(stale());
                }
                client.secretary(request.clone()).await?;
                self.briefing.change = None;
                self.notice = tr("Tracking in project matters", "已纳入项目跟踪").into();
                return Ok(());
            }
            if review != value
                || request["project"] != self.project
                || request["expected_instance"] != self.data["board"]["instance"]
            {
                return Err(stale());
            }
            let saved = client.secretary(request.clone()).await?;
            self.briefing.change = None;
            self.briefing.page = Value::Null;
            self.briefing.focus = None;
            self.notice = if saved["enabled"] == true {
                tr("Briefing enabled", "上线简报已开启")
            } else {
                tr("Briefing disabled", "上线简报已关闭")
            }
            .into();
            return Ok(());
        }
        let action = if let Op::BriefingPick(pick) = op {
            match pick {
                Pick::Open(i) => Command::Item(i, true),
                Pick::Detail(i) => Command::Item(i, false),
                Pick::Track(i) => Command::Track(Some(i)),
                Pick::Next => Command::Next,
                Pick::Later => return Ok(()),
            }
        } else if value.is_empty() {
            if self.briefing.page["next"].is_number() {
                Command::Next
            } else {
                Command::Read
            }
        } else {
            command(value).ok_or_else(stale)?
        };
        match action {
            Command::Set(on) => self.briefing_setting(client, on).await?,
            Command::Track(index) => self.review_briefing_tracking(index)?,
            Command::Item(index, open) => {
                let old = &self.briefing.page["items"][index];
                if !old["event_id"].is_number() {
                    return Err(stale());
                }
                let fresh = client
                    .secretary(
                        json!({"action":"briefing.get","briefing_id":self.briefing.page["id"],
                    "event_id":old["event_id"]}),
                    )
                    .await
                    .map_err(|_| stale())?;
                let row = &fresh["items"][0];
                if row["event_id"] != old["event_id"]
                    || row["instance"] != old["instance"]
                    || row["object"] != old["object"]
                {
                    return Err(stale());
                }
                if open
                    && (row["current"]["version"] != old["current"]["version"]
                        || row["category"] != old["category"])
                {
                    return Err(stale());
                }
                self.briefing.focus = None;
                if self.open_briefing_item(client, row, open).await? {
                    if let Some(original) = self.nav.origin.as_mut() {
                        original.composer.draft.sent(Action::Write, value);
                        if !open && row["kind"] == "order" {
                            self.briefing.focus = Some((fresh["id"].clone(), row.clone()));
                        }
                    }
                    return Ok(());
                }
            }
            Command::Read | Command::Next => {
                let mut req = json!({"action":"briefing.get"});
                if action == Command::Next {
                    let last = &self.briefing.page;
                    if !last["next"].is_number() {
                        return Err(tr("No next page", "简报已到最后一页").into());
                    }
                    req["briefing_id"] = last["id"].clone();
                    req["offset"] = last["next"].clone();
                }
                let mut page = match client.secretary(req).await {
                    Ok(page) => page,
                    Err(e) => {
                        self.briefing.page = Value::Null;
                        self.briefing.focus = None;
                        return Err(e);
                    }
                };
                self.briefing.read = None;
                let message = if let Some(id) = page["id"].as_str() {
                    if page["next"].is_null() {
                        self.briefing.read = Some(id.to_owned());
                    }
                    render::page(&mut page)
                } else {
                    tr("No recent briefing", "暂无上线简报").into()
                };
                self.briefing.page = page;
                self.briefing.focus = None;
                self.dialog = Some(if self.briefing.page["id"].is_string() {
                    Dialog::Briefing(message)
                } else {
                    Dialog::Notice(message)
                });
            }
        }
        if !value.is_empty() {
            self.composer.draft.sent(Action::Write, value);
        }
        Ok(())
    }

    async fn open_briefing_item(
        &mut self,
        client: &AdminClient,
        row: &Value,
        open: bool,
    ) -> Result<bool> {
        let mut link = json!({"view":"activity","project":row["project"],"instance":row["instance"],
            "id":row["object"],"kind":row["kind"]});
        match text(&row["kind"]) {
            "unread" => {
                self.direct_action(client, direct::Operation::Contacts, "")
                    .await?;
                return Ok(false);
            }
            "order" if !open => {
                link = json!({"view":"ask","project":row["project"],"instance":row["instance"],"order_id":row["object"]});
            }
            "order" | "matter" => {}
            "report" if row["category"] == "decision" && open => {
                link["kind"] = json!("question");
                link["id"] = row["current"]["question_id"].clone();
            }
            "report" => {
                let id = row["source"]["submission_id"]
                    .as_i64()
                    .filter(|i| *i > 0)
                    .ok_or_else(stale)?;
                let inbox = client
                    .director(json!({"action":"inbox","project":row["project"],
                    "expected_instance":row["instance"],"after_report":id-1}))
                    .await?;
                let report = &inbox["reports"][0];
                if report["id"] != id || inbox["board"]["instance"] != row["instance"] {
                    return Err(stale());
                }
                self.dialog = Some(Dialog::Notice(format!(
                    "{} #{id}\n{}",
                    tr("Report", "报告"),
                    view::visible(&report["payload"].to_string())
                )));
                return Ok(false);
            }
            _ => return Err(stale()),
        }
        self.open_activity(client, &link).await?;
        if open && row["current"]["next"] == "scope_review" {
            self.scope_menu();
        } else if open && row["category"] == "decision" {
            let op = if row["kind"] == "report" {
                Op::Reply
            } else {
                Op::Answer
            };
            if self
                .rows
                .get(self.selected)
                .is_some_and(|r| r.ops.contains(&op))
            {
                self.open_question(op);
            }
        }
        Ok(true)
    }
}
