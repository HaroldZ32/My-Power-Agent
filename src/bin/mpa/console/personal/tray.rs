//! Explicit home controls. No draft, result, project body or keyboard
//! shortcut is submitted to the conversation host by opening this view.
use super::*;
mod destination;
mod restore;
mod trial;

pub(in crate::console) const LANES: [&str; 4] = ["decision", "active", "review", "closed"];
const STALE: &str = "Assignment changed · 交办已变化，请刷新";

#[derive(Default, Clone)]
pub(in crate::console) struct Tray {
    pub page: Value,
    pub lane: usize,
    pub index: usize,
    after: Vec<String>,
    pub detail: Value,
    pub notice_index: usize,
    pub request_index: usize,
    pub scroll: u16,
    pub painted: bool,
    pub checks: Vec<Value>,
    pub checking: usize,
    pub note: Option<Editor>,
    pub confirm: Option<Value>,
    pub result: Option<String>,
    trial: Option<trial::Accepted>,
    paused: Option<restore::Position>,
}

impl Tray {
    pub fn focus(&self) -> (String, usize) {
        let mode = if self.refreshing() {
            "refresh"
        } else if self.result.is_some() {
            "result"
        } else if self.confirm.is_some() {
            "confirm"
        } else if self.note.is_some() {
            "note"
        } else if !self.checks.is_empty() {
            "inspect"
        } else if self.detail.is_object() {
            "detail"
        } else {
            "list"
        };
        // Queued keys belong to the exact target the user saw. The same
        // screen and index can refer to a different occurrence on refresh.
        let row = self.chosen();
        let check = self.checks.get(self.checking).unwrap_or(&Value::Null);
        let target = &row["target"];
        let key = json!([
            mode,
            self.lane,
            row["assignment_ref"],
            row["revision"],
            row["operation_id"],
            row["state"],
            row["reason"],
            row["actions"],
            target["project"],
            target["instance"],
            target["order_id"],
            target["order_version"],
            self.trial.as_ref().map(trial::Accepted::focus),
            self.notice()["notice_id"],
            self.pending()["id"],
            self.pending()["revision"],
            self.checking,
            check["id"],
            check["run"],
            check["version"]
        ]);
        (key.to_string(), self.index)
    }
    pub fn chosen(&self) -> &Value {
        if self.detail.is_object() {
            &self.detail
        } else {
            &self.page["items"][self.index]
        }
    }
    pub fn notice(&self) -> &Value {
        if self.manager_notice() {
            &self.detail["alert"]
        } else {
            &self.detail["notices"]["items"][self.history_index()]
        }
    }
    fn manager_notice(&self) -> bool {
        self.notice_index == 0 && self.manager_alert()
    }
    fn history_index(&self) -> usize {
        self.notice_index
            .saturating_sub(usize::from(self.manager_alert()))
    }
    pub fn notice_count(&self) -> usize {
        items(&self.detail["notices"]["items"]).len() + usize::from(self.manager_alert())
    }
    fn manager_alert(&self) -> bool {
        let alert = &self.detail["alert"];
        matches!(
            alert["kind"].as_str(),
            Some("manager_attention" | "manager_offline")
        ) && alert["notice_id"].is_string()
            && alert["revision"].is_u64()
            && alert["operation_id"].is_string()
            && alert["assignment_ref"].is_string()
            && ["assignment_ref", "operation_id", "revision"]
                .iter()
                .all(|k| alert[*k] == self.detail[*k])
    }
    fn ack_request(&self, stage: &str) -> Result<Value> {
        let id = self.notice()["notice_id"].as_str().ok_or(STALE)?;
        let mut request = json!({"action":"personal.notice_ack","notice_id":id,"stage":stage});
        if self.manager_notice() {
            for key in ["assignment_ref", "revision", "operation_id"] {
                request[key] = self.detail[key].clone();
            }
        }
        Ok(request)
    }
    fn apply_ack(&mut self, reply: &Value) -> Result<()> {
        if !reply["notice_id"].is_string()
            || reply["notice_id"] != self.notice()["notice_id"]
            || !reply["displayed_ms"].is_i64()
        {
            return Err(STALE.into());
        }
        let selected = if self.manager_notice() {
            if ["assignment_ref", "revision", "operation_id", "kind"]
                .iter()
                .any(|k| reply[*k] != self.notice()[*k])
            {
                return Err(STALE.into());
            }
            &mut self.detail["alert"]
        } else {
            let index = self.history_index();
            &mut self.detail["notices"]["items"][index]
        };
        // Never replace the selected occurrence with a different response
        // shape or roll back a read when a display reply is replayed.
        for key in ["displayed_ms", "read_ms"] {
            if selected[key].is_null() && reply[key].is_i64() {
                selected[key] = reply[key].clone();
            }
        }
        Ok(())
    }
    pub fn pending(&self) -> &Value {
        &self.detail["pending"][self.request_index]
    }
    // The server decides whether this revision can still be corrected.
    // Display its reference locally only. Opening chat never submits an edit.
    pub fn revisable_brief(&self) -> Option<(&str, u64)> {
        let row = &self.detail;
        if row["state"] != "blocked"
            || !matches!(
                row["reason"].as_str(),
                Some("invalid_write_scope" | "assignment_outcome_too_long")
            )
            || !items(&row["actions"]).iter().any(|a| a == "revise")
            || row["target"].is_object()
            || row["execution"].is_object()
            || !items(&row["pending"]).is_empty()
        {
            return None;
        }
        Some((
            row["assignment_ref"].as_str().filter(|id| !id.is_empty())?,
            row["revision"].as_u64().filter(|v| *v > 0)?,
        ))
    }
    pub fn paste(&mut self, value: &str) {
        if let Some(note) = self.note.as_mut().filter(|_| self.confirm.is_none()) {
            note.insert(value);
        }
    }
    fn detail_query(&self) -> Result<Value> {
        let row = self.chosen();
        if !row["assignment_ref"].is_string() {
            return Err(STALE.into());
        }
        Ok(
            json!({"action":"personal.matter","assignment_ref":row["assignment_ref"],
            "revision":row["revision"],"operation_id":row["operation_id"]}),
        )
    }
    fn reset_detail(&mut self) {
        self.result = None;
        self.trial = None;
        self.detail = Value::Null;
        self.notice_index = 0;
        self.request_index = 0;
        self.scroll = 0;
        self.painted = false;
        self.checks.clear();
        self.checking = 0;
        self.note = None;
        self.confirm = None;
    }
    fn move_index(index: &mut usize, len: usize, forward: bool) {
        if len > 0 {
            *index = (*index + if forward { 1 } else { len - 1 }) % len;
        }
    }
}

fn action(command: &str) -> Option<(Op, String)> {
    Some((Op::Personal(Operation::Tray), command.to_owned()))
}

impl App {
    // A terminal preference only. Keep the authorized page, its unread
    // occurrences and the explicit F6/F7 controls independent of rendering.
    pub(in crate::console) fn home_alerts(&self) -> &[Value] {
        if self.quiet_assignments || !self.personal_home() || !self.personal.secretary() {
            return &[];
        }
        &self.personal.assignment_alerts
    }

    pub(in crate::console) fn home_actions(&self) -> Option<String> {
        let tray = self.personal_home()
            && self.personal.secretary()
            && self.capability("personal.matters.v1");
        if self.quiet_assignments {
            return tray
                .then(|| tr(" F7  Assignments · alerts off", " F7  交办 · 提醒已关闭").to_owned());
        }
        let ready = self.ready_notice();
        if !tray {
            return ready;
        }
        let unread = &self.personal.notices;
        let count = items(&unread["items"]).len();
        let mut label = format!(" F7  {}", tr("Assignments", "交办"));
        if count > 0 {
            label.push_str(&format!(
                " · {}{} {}",
                count,
                if unread["cursor"].is_string() {
                    "+"
                } else {
                    ""
                },
                tr("unread", "条未读")
            ));
        }
        if !self.home_alerts().is_empty() {
            label.push_str(tr(" · Manager needs attention", " · 经理异常"));
        }
        if let Some(s) = ready {
            label.push_str("    ");
            label.push_str(&s)
        }
        Some(label)
    }

    pub(in crate::console) fn tray_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        let tray = self.personal.tray.as_mut()?;
        if key.code == F(7) {
            self.personal.tray = None;
            return None;
        }
        if tray.refreshing() {
            if key.code == Esc {
                self.personal.tray = None;
            } else if matches!(key.code, Char('r' | 'R')) && key.kind == KeyEventKind::Press {
                return Some((Op::Refresh, String::new()));
            }
            return None;
        }
        if key.code == Esc {
            if tray.result.take().is_some() {
                tray.trial = None;
                tray.scroll = 0;
                return None;
            }
            if tray.confirm.take().is_some() || tray.note.take().is_some() {
                return None;
            }
            if !tray.checks.is_empty() {
                tray.checks.clear();
                tray.scroll = 0;
                return None;
            }
            if tray.detail.is_object() {
                return action("reload");
            }
            self.personal.tray = None;
            return None;
        }
        if tray.result.is_some() {
            match key.code {
                Up => tray.scroll = tray.scroll.saturating_sub(1),
                Down => tray.scroll = tray.scroll.saturating_add(1),
                PageUp => tray.scroll = tray.scroll.saturating_sub(6),
                PageDown => tray.scroll = tray.scroll.saturating_add(6),
                Home => tray.scroll = 0,
                End => tray.scroll = u16::MAX,
                Char('t' | 'T')
                    if tray.offers_trial()
                        && key.kind == KeyEventKind::Press
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    return action("trial");
                }
                Enter | F(6) if key.kind == KeyEventKind::Press => return action("go"),
                _ => {}
            }
            return None;
        }
        if tray.confirm.is_some() {
            match key.code {
                Up | PageUp => tray.scroll = tray.scroll.saturating_sub(1),
                Down | PageDown => tray.scroll = tray.scroll.saturating_add(1),
                _ => {}
            }
            if matches!(key.code, Char('Y' | 'y')) && key.kind == KeyEventKind::Press {
                return action("confirm");
            }
            return None;
        }
        if let Some(note) = &mut tray.note {
            if key.code == Enter {
                return action("preview");
            }
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                note.edit(key.code);
            }
            return None;
        }
        if !tray.checks.is_empty() {
            match key.code {
                Left | Right | Tab => {
                    Tray::move_index(&mut tray.checking, tray.checks.len(), key.code != Left);
                    tray.scroll = 0;
                }
                Char('n' | 'N') if tray.checks[tray.checking]["allowed"] == true => {
                    tray.note = Some(Editor::default());
                }
                Up | PageUp => tray.scroll = tray.scroll.saturating_sub(1),
                Down | PageDown => tray.scroll = tray.scroll.saturating_add(1),
                Char('r' | 'R') => return action("detail"),
                _ => {}
            }
        } else if tray.detail.is_object() {
            match key.code {
                Char('v' | 'V') if tray.has_result() => return action("result"),
                Char('r' | 'R') => return action("detail"),
                Char('m' | 'M')
                    if tray.notice()["read_ms"].is_null() && tray.notice().is_object() =>
                {
                    return action("read")
                }
                Char('h' | 'H') if tray.detail["history"]["before"].is_number() => {
                    return action("history")
                }
                Char('p' | 'P') if tray.pending().is_object() => return action("pending"),
                Char('s' | 'S')
                    if items(&tray.detail["options"])
                        .iter()
                        .any(|s| s == "appointment" || s == "configure") =>
                {
                    self.personal.tray = None;
                    self.switch(self::Tab::Settings);
                    return None;
                }
                Tab if tray.pending().is_object() => Tray::move_index(
                    &mut tray.request_index,
                    items(&tray.detail["pending"]).len(),
                    true,
                ),
                Left | Right if tray.notice().is_object() => {
                    let count = tray.notice_count();
                    if key.code == Right
                        && tray.notice_index + 1 == count
                        && tray.detail["notices"]["cursor"].is_string()
                    {
                        return action("more_notices");
                    }
                    Tray::move_index(&mut tray.notice_index, count, key.code == Right);
                    tray.painted = false;
                }
                Up => tray.scroll = tray.scroll.saturating_sub(1),
                Down => tray.scroll = tray.scroll.saturating_add(1),
                PageUp => tray.scroll = tray.scroll.saturating_sub(6),
                PageDown => tray.scroll = tray.scroll.saturating_add(6),
                Enter | F(6) => return action("go"),
                _ => {}
            }
        } else {
            match key.code {
                Left | Right | Tab | BackTab => {
                    return action(if matches!(key.code, Left | BackTab) {
                        "previous_lane"
                    } else {
                        "next_lane"
                    })
                }
                Up | Down => Tray::move_index(
                    &mut tray.index,
                    items(&tray.page["items"]).len(),
                    key.code == Down,
                ),
                PageDown if tray.page["cursor"].is_string() => return action("next"),
                PageUp if !tray.after.is_empty() => return action("previous"),
                Char('r' | 'R') => return action("first"),
                Enter if tray.chosen().is_object() => return action("detail"),
                _ => {}
            }
        }
        None
    }
}

impl App {
    // Only the selected occurrence, after terminal.draw has succeeded.
    // This receipt never records a read or advances another inbox entry.
    pub(in crate::console) async fn tray_drawn(&mut self) {
        let Some(tray) = &mut self.personal.tray else {
            return;
        };
        if !std::mem::take(&mut tray.painted)
            || !self.personal.cursor.related_ready()
            || tray.notice()["displayed_ms"].is_number()
        {
            return;
        }
        let Ok(req) = tray.ack_request("displayed") else {
            return;
        };
        let result = tokio::time::timeout(Duration::from_millis(500), async {
            options()?.connect_client().await?.secretary(req).await
        })
        .await;
        if let Ok(Ok(reply)) = result {
            if self.personal.cursor.allows_related(&reply) {
                let _ = tray.apply_ack(&reply);
            }
        }
    }

    fn accept_tray_page(&mut self, page: Value) -> Result<Value> {
        if !self.personal.cursor.allows_related(&page) {
            // A board write can rotate the epoch before its event arrives.
            // A related response can fence the view, never authorize it.
            if crate::console::snapshot::stamp(&page).is_some() {
                self.personal_change(&page);
            }
            return Err(STALE.into());
        }
        Ok(page)
    }

    async fn tray_read(&mut self, client: &AdminClient, mut req: Value) -> Result<Value> {
        if !self.personal.cursor.related_ready() {
            return Err(STALE.into());
        }
        if req["action"] == "personal.matter" && self.room.status["arrangements"]["version"] == 1 {
            req["include_arrangement"] = json!(true);
        }
        self.accept_tray_page(client.secretary(req).await?)
    }

    pub(super) async fn tray_action(&mut self, client: &AdminClient, command: &str) -> Result<()> {
        if !self.personal.secretary() || !self.capability("personal.matters.v1") {
            return Err(STALE.into());
        }
        let mut tray = if command == "open" {
            Tray::default()
        } else {
            self.personal.tray.clone().ok_or(STALE)?
        };
        match command {
            "open" | "reload" | "first" | "next" | "previous" | "next_lane" | "previous_lane" => {
                tray.load_list(command, async |req| self.tray_read(client, req).await)
                    .await?;
            }
            "read" => {
                if !tray.notice()["displayed_ms"].is_number() {
                    return Err(tr("Refresh this notice first", "请先刷新并查看此提醒").into());
                }
                let ack = self.tray_read(client, tray.ack_request("read")?).await?;
                if !ack["read_ms"].is_number() {
                    return Err(STALE.into());
                }
                tray.apply_ack(&ack)?;
                self.personal.outbox.invalidate();
            }
            "detail" | "history" | "more_notices" => {
                tray.load_detail(command, async |req| self.tray_read(client, req).await)
                    .await?;
            }
            "trial" => self.try_accepted(client, &mut tray).await?,
            "go" | "pending" | "preview" | "confirm" | "result" => {
                let fresh = self.tray_read(client, tray.detail_query()?).await?;
                if !tray.matches(&fresh) {
                    tray.update_stale_detail(client, fresh).await;
                    self.personal.tray = Some(tray);
                    return Err(STALE.into());
                }
                if self.tray_destination(client, &mut tray, command).await? {
                    return Ok(());
                }
            }
            _ => return Err(STALE.into()),
        }
        self.personal.tray = Some(tray);
        Ok(())
    }
}

impl Tray {
    async fn load_list(
        &mut self,
        command: &str,
        mut read: impl AsyncFnMut(Value) -> Result<Value>,
    ) -> Result<()> {
        let mut anchor = self.chosen()["assignment_ref"].clone();
        match command {
            "next" => {
                self.after
                    .push(self.page["cursor"].as_str().ok_or(STALE)?.to_owned());
                anchor = Value::Null;
            }
            "previous" => {
                self.after.pop();
                anchor = Value::Null;
            }
            "next_lane" | "previous_lane" => {
                Tray::move_index(&mut self.lane, LANES.len(), command == "next_lane");
                self.after.clear();
                anchor = Value::Null;
            }
            "open" | "first" => {
                self.after.clear();
            }
            _ => {}
        }
        let mut req = json!({"action":"personal.matters","lane":LANES[self.lane]});
        if let Some(id) = self.after.last() {
            req["after"] = json!(id);
        }
        let mut page = read(req).await?;
        if !self.after.is_empty() && items(&page["items"]).is_empty() {
            self.after.clear();
            page = read(json!({"action":"personal.matters","lane":LANES[self.lane]})).await?;
        }
        if command == "open" && items(&page["items"]).is_empty() {
            if let Some(i) = [2, 1, 3]
                .into_iter()
                .find(|&i| page["counts"][LANES[i]].as_u64().unwrap_or(0) > 0)
            {
                self.lane = i;
                page = read(json!({"action":"personal.matters","lane":LANES[i]})).await?;
            }
        }
        self.index = items(&page["items"])
            .iter()
            .position(|r| r["assignment_ref"] == anchor)
            .unwrap_or(0);
        self.page = page;
        self.reset_detail();
        Ok(())
    }

    async fn load_detail(
        &mut self,
        command: &str,
        mut read: impl AsyncFnMut(Value) -> Result<Value>,
    ) -> Result<()> {
        let mut req = self.detail_query()?;
        if command == "history" {
            req["before"] = self.detail["history"]["before"].clone()
        }
        if command == "more_notices" {
            req["notice_after"] = self.detail["notices"]["cursor"].clone()
        }
        let mut detail = read(req).await?;
        // A cursor can expire as notices are withdrawn. Return to
        // a freshly authorized page, never resurrect cached notices.
        if command == "more_notices" && items(&detail["notices"]["items"]).is_empty() {
            detail = read(self.detail_query()?).await?;
        }
        self.install_detail(detail, command);
        Ok(())
    }

    pub fn has_result(&self) -> bool {
        self.detail["target"].is_object()
            && matches!(
                self.detail["state"].as_str(),
                Some("submitted" | "accepted")
            )
            && !items(&self.detail["actions"]).contains(&json!("inspect_run"))
    }

    fn matches(&self, fresh: &Value) -> bool {
        let alert = |row: &Value| {
            let mut a = row["alert"].clone();
            if let Some(obj) = a.as_object_mut() {
                obj.remove("displayed_ms");
                obj.remove("read_ms");
            }
            a
        };
        if alert(fresh) != alert(&self.detail) {
            return false;
        }
        [
            "assignment_ref",
            "revision",
            "operation_id",
            "target",
            "state",
            "reason",
            "actions",
            "pending",
            "execution",
            "arrangement",
        ]
        .iter()
        .all(|k| fresh[*k] == self.detail[*k])
    }
}
