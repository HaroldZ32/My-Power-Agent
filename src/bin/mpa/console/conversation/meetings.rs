//! Current meeting cards are independent of chat history. Messages can only
//! navigate to a card. Only a reviewed question revision can be answered.
use super::*;
use rows::{shared, timestamp};

mod form;
mod room;
pub(in crate::console) use room::Conference;
pub(super) mod render;
pub(in crate::console) use form::MeetingForm;

#[derive(Default)]
pub(super) struct Meetings {
    pub(super) read: bool,
    pub(super) search: bool,
    pub(super) speak: bool,
    pub(super) decide: bool,
    pub(super) manage: bool,
    pub(super) cards: Vec<Value>,
    pub(super) proposal: Option<Value>,
}

impl Meetings {
    pub(super) fn allows(&self, mode: Access) -> bool {
        match mode {
            Access::MeetingRead => self.read,
            Access::MeetingSpeak => self.speak,
            Access::MeetingDecide => self.decide,
            Access::MeetingFull => self.speak && self.decide,
            _ => true,
        }
    }

    pub(super) async fn load(client: &AdminClient, caps: &Value, filter: &str) -> Result<Self> {
        let has = |key: &str, p: &str| items(&caps[key]).iter().any(|x| x == p);
        if !has("capabilities", "meetings.v1")
            || !has("permissions", "meeting_read")
            || !caps["project"].is_string()
            || !caps["instance"].is_string()
        {
            return Ok(Self::default());
        }
        let mut meeting = Self {
            read: true,
            search: has("capabilities", "meetings.search.v1"),
            manage: caps["device"] == false,
            speak: has("permissions", "meeting_speak"),
            decide: has("permissions", "meeting_decide"),
            ..Self::default()
        };
        let mut request = json!({"action":"meeting.list","project":caps["project"],"expected_instance":caps["instance"]});
        if !filter.is_empty() {
            if !meeting.search {
                return Err(tr(
                    "Update daemon to search minutes.",
                    "更新守护进程后可检索纪要。",
                )
                .into());
            }
            request["search"] = json!(filter);
        }
        meeting.cards = pages(client, request, 16).await?;
        meeting.cards.reverse();
        meeting.cards.sort_by_key(|m| {
            if can_decide(m) {
                0
            } else if ended(m) {
                if m["phase"] == "CLOSED" {
                    4
                } else {
                    3
                }
            } else if m["stopped"].is_string() || !items(&m["failures"]).is_empty() {
                1
            } else {
                2
            }
        });
        Ok(meeting)
    }
}

fn ended(m: &Value) -> bool {
    matches!(text(&m["phase"]), "CLOSED" | "CANCELLED")
}
fn can_decide(m: &Value) -> bool {
    let q = &m["question"];
    !ended(m) && q["required"] == true && q["invitation"].is_u64() && q["decision"].is_null()
}

async fn pages(client: &AdminClient, mut r: Value, limit: usize) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut after = 0;
    loop {
        r["after"] = json!(after);
        let page = client.conversation(r.clone()).await?;
        let rows = items(&page["items"]);
        if page["instance"] != r["expected_instance"] || rows.len() > limit {
            return Err("invalid meeting page".into());
        }
        out.extend_from_slice(rows);
        if rows.len() < limit {
            return Ok(out);
        }
        after = page["after"]
            .as_u64()
            .filter(|n| *n > after)
            .ok_or("invalid meeting cursor")?;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::console) enum Meet {
    Center,
    Goal,
    Locate,
    Inspect,
    Events,
    Minutes,
    Version,
    Start,
    Preview,
    Open,
    Amend,
    Reopen,
    Takeover,
    Speak(&'static str),
    Choose(u8),
    Custom,
    Retry(Option<usize>),
    RestoreRuntime,
    Cancel,
}
impl Meet {
    pub(in crate::console) fn label(self) -> &'static str {
        use Meet::*;
        match self {
            Center => tr("Meeting room", "会议室"),
            Goal => tr("Meetings for this task", "此工单的会议"),
            Locate => tr("Open current meeting", "转到当前会议"),
            Inspect => tr("Progress and summary", "进度与汇总"),
            Events => tr("Read original discussion", "查看讨论原文"),
            Minutes => tr("Read latest minutes", "最新纪要"),
            Version => tr("Find minutes by revision", "查阅往期纪要"),
            Start => tr("Discuss this goal", "为此目标开会"),
            Preview => tr("Preview meeting", "预览会议"),
            Open => tr("Open meeting", "确认开会"),
            Amend => tr("Replace the question", "修订问题"),
            Reopen => tr("Reopen with a new roster", "重开关联会议"),
            Takeover => tr("Record a manual conclusion", "人工接手并归档"),
            Speak("defer") => tr("Decide later", "暂缓决定"),
            Speak("clarify") => tr("Ask for clarification", "追问依据"),
            Speak("round") => tr("Request another round", "要求再议"),
            Speak(_) => tr("Add a comment", "补充意见"),
            Choose(_) => tr("Decide as user 0", "代表 0 号决定"),
            Custom => tr("Decide with your own answer", "决定采用自定方案"),
            RestoreRuntime => tr("Recheck participants and resume", "复查参会服务并恢复"),
            Retry(Some(_)) => tr("Retry a failed attempt", "重试失败的任务"),
            Retry(None) => tr("Resume this round", "继续本轮"),
            Cancel => tr("Cancel and keep the hold", "取消并保留未决事项"),
        }
    }

    pub(in crate::console) fn prompt(self) -> Option<&'static str> {
        use Meet::*;
        Some(match self {
            Speak("defer") => tr("When should this be revisited?", "何时再决定？"),
            Speak("clarify") => tr("What should the team explain?", "希望团队解释哪些依据？"),
            Speak("round") => tr(
                "What should change in the next round?",
                "下一轮需要讨论什么？",
            ),
            Speak(_) => tr("Add context for the team", "补充交给团队的材料"),
            Custom => tr("Your decision in full", "填写完整的决定原文"),
            Version => tr("Minutes revision number", "输入纪要版本号"),
            _ => return None,
        })
    }
    pub(super) fn warning(self) -> &'static str {
        use Meet::*;
        match self {
            Choose(_) | Custom => tr(
                "Decide for this revision as user 0? This may resume work.",
                "以 0 号身份决定当前问题修订？决定后可能恢复执行。",
            ),
            Cancel => tr(
                "Cancel this meeting? Related tasks will keep waiting.",
                "取消会议？相关工单将继续等待。",
            ),
            Amend => tr(
                "Replace the question? This invalidates previous answers and buttons.",
                "修订将使旧问题的答案与按钮失效。",
            ),
            Reopen => tr(
                "Create a linked meeting with a new roster and a new question?",
                "确认按新名单重开关联会议？问题需重新确认。",
            ),
            Takeover => tr(
                "Archive this conclusion as user 0? The meeting hold will be removed.",
                "由 0 号接手并归档结论？本次会议等待将解除。",
            ),
            Speak("defer") => tr(
                "Keep the question open and invalidate the old buttons?",
                "暂缓决定并更新问题版本？旧按钮将失效。",
            ),
            _ => tr(
                "Apply this action to the current project meeting?",
                "确认对当前项目的会议执行此操作？",
            ),
        }
    }
    pub(in crate::console) fn form(self) -> bool {
        matches!(
            self,
            Self::Start | Self::Reopen | Self::Takeover | Self::Amend
        )
    }
    pub(in crate::console) fn read_only(self) -> bool {
        matches!(
            self,
            Self::Center
                | Self::Goal
                | Self::Inspect
                | Self::Events
                | Self::Minutes
                | Self::Locate
                | Self::Version
        )
    }
}

impl App {
    fn selected_card(&self) -> Result<&Value> {
        let id = self
            .rows
            .get(self.selected)
            .and_then(|r| r.id.strip_prefix("meeting:"))
            .ok_or("missing meeting")?;
        self.room
            .meetings
            .cards
            .iter()
            .find(|m| {
                m["meeting_id"] == id
                    && m["project"] == self.project
                    && m["instance"] == self.data["board"]["instance"]
            })
            .ok_or_else(|| "stale meeting".into())
    }

    pub(super) fn meeting_label(&self, action: Meet) -> String {
        if let Ok(m) = self.selected_card() {
            if let Meet::Choose(i) = action {
                return format!(
                    "{} {} · {}",
                    tr("Choose", "选择"),
                    (b'A' + i) as char,
                    short(text(&m["question"]["options"][i as usize]))
                );
            }
            if let Meet::Retry(Some(i)) = action {
                if items(&m["reconciliation"]).contains(&m["failures"][i]["run"]) {
                    return format!(
                        "{} · {}",
                        tr("Verify no effect and retry", "核实未生效后重试"),
                        text(&m["failures"][i]["agent"])
                    );
                }
                if let Some(a) = m["failures"][i]["agent"].as_str() {
                    return format!("{} · #{}", action.label(), a);
                }
            }
        }
        action.label().into()
    }
    pub(super) fn meeting_review(&self, action: Meet, value: &str) -> String {
        use Meet::*;
        let mut out = format!("{} · {}\n", self.project, action.label());
        if matches!(action, Open | Amend | Takeover | Reopen) {
            if let Some(form) = self.room.meetings.proposal.as_ref() {
                out.push_str(&render::proposal(form));
            }
        } else if let Ok(m) = self.selected_card() {
            if let Choose(i) = action {
                out.push_str(&format!(
                    "{} {} · {}\n",
                    tr("Choice", "选择"),
                    (b'A' + i) as char,
                    text(&m["question"]["options"][i as usize])
                ));
            }
            if !value.is_empty() {
                out.push_str(&format!("{value}\n"));
            }
            if let Retry(Some(i)) = action {
                if items(&m["reconciliation"]).contains(&m["failures"][i]["run"]) {
                    out.push_str(tr(
                        "Confirm only if you checked the original receipt and it had no effect.\n",
                        "确认即表示你已核对原回执并证实请求未生效。无法核实时请取消。\n",
                    ));
                }
                out.push_str(&format!("{}\n", m["failures"][i]));
            }
            out.push_str(&render::card(m));
        }
        out
    }

    pub(super) fn meeting_request(&self, action: Meet, value: &str) -> Result<Value> {
        use Meet::*;
        let book = &self.room.meetings;
        if !book.read
            || self.project.is_empty()
            || (!book.manage
                && !action.read_only()
                && !matches!(action, Speak(_) | Choose(_) | Custom))
        {
            return Err("meeting access unavailable".into());
        }
        let proposal = || book.proposal.as_ref().ok_or("missing meeting review");
        let instance = &self.data["board"]["instance"];
        if matches!(action, Preview | Open | Amend | Reopen | Takeover) {
            let v = proposal()?;
            let r = &v["request"];
            let expected = match action {
                Preview => "meeting.preview",
                Open => "meeting.open",
                Amend => "meeting.amend",
                Reopen => "meeting.reopen",
                _ => "meeting.takeover",
            };
            if r["action"] != expected
                || r["expected_instance"] != *instance
                || (matches!(action, Open | Preview)
                    && self.rows[self.selected].id != text(&r["goal"]))
                || (!matches!(action, Open | Preview)
                    && r["meeting_id"] != self.selected_card()?["meeting_id"])
            {
                return Err("stale meeting review".into());
            }
            return Ok(r.clone());
        }
        let m = self.selected_card()?;
        let q = &m["question"];
        let mut r = json!({"meeting_id":m["meeting_id"],"expected_instance":instance});
        if matches!(action, Cancel | Retry(_) | RestoreRuntime) {
            r["action"] = json!(if action == Cancel {
                "meeting.cancel"
            } else if action == RestoreRuntime {
                "meeting.resume"
            } else {
                "meeting.retry"
            });
            r["meeting_revision"] = m["revision"].clone();
            if let Retry(Some(i)) = action {
                r["run"] = json!(m["failures"][i]["run"]
                    .as_str()
                    .ok_or("stale meeting attempt")?);
                if items(&m["reconciliation"]).contains(&r["run"]) {
                    r["no_effect"] = json!(true);
                    r["note"] =
                        json!("User verified no prior effect in the meeting recovery review");
                }
            }
            return Ok(r);
        }
        r["project"] = json!(self.project);
        if !action.read_only() {
            r["question_id"] = q["question_id"].clone();
            r["revision"] = q["revision"].clone();
        }
        r["action"] = json!(match action {
            Inspect => "meeting.get",
            Events => "meeting.events",
            Minutes => "meeting.minutes",
            Version => {
                r["revision"] = json!(value
                    .parse::<u64>()
                    .ok()
                    .filter(|v| *v > 0)
                    .ok_or("invalid minutes revision")?);
                "meeting.minutes"
            }
            Speak(kind) if book.speak && !ended(m) => {
                r["kind"] = json!(kind);
                r["text"] = json!(value);
                "meeting.speak"
            }
            Choose(i) if book.decide && can_decide(m) && q["options"][i as usize].is_string() => {
                r["choice"] = json!(((b'A' + i) as char).to_string());
                "meeting.decide"
            }
            Custom if book.decide && can_decide(m) => {
                r["choice"] = json!("custom");
                r["text"] = json!(value);
                "meeting.decide"
            }
            _ => return Err("meeting action unavailable".into()),
        });
        Ok(r)
    }

    pub(super) async fn handle_meeting(
        &mut self,
        client: &AdminClient,
        action: Meet,
        value: &str,
    ) -> Result<()> {
        use Meet::*;
        if matches!(action, Center | Goal | Locate) {
            return self.enter_conference(client, action).await;
        }
        let mut r = self.meeting_request(action, value)?;
        if action == Preview {
            let preview = client.work(&self.project, r.clone()).await?;
            if preview["expected_instance"] != r["expected_instance"]
                || preview["goal"] != r["goal"]
                || !preview["preview"].is_string()
                || !preview["version"].is_u64()
            {
                return Err("invalid meeting preview".into());
            }
            r["action"] = json!("meeting.open");
            if preview["can_open"] == false {
                self.room.meetings.proposal = None;
                let body = render::proposal(&json!({"request":r,"preview":preview}));
                self.dialog=Some(Dialog::Notice(format!("{}\n{body}",tr(
                    "Configure unavailable participant models and review again. Work remains unlocked.",
                    "请先配置缺少的参会模型，再重新预览。本次未加会议锁。"))));
                return Ok(());
            }
            r["preview"] = preview["preview"].clone();
            r["version"] = preview["version"].clone();
            self.room.meetings.proposal = Some(json!({"request":r,"preview":preview}));
            self.dialog = Some(Dialog::Confirm(
                Op::Talk(Action::Meeting(Open)),
                String::new(),
            ));
            return Ok(());
        }
        if action.read_only() {
            let body = if action == Events {
                render::events(&pages(client, r, 32).await?)
            } else {
                let v = client.conversation(r).await?;
                render::detail(&v)
            };
            self.dialog = Some(Dialog::Notice(body));
            return Ok(());
        }
        if !matches!(&self.room.retry,Some((prior,_)) if *prior==r) {
            self.room.retry = Some((r.clone(), mint_random_hex(16).map_err(|e| e.to_string())?));
        }
        r["request_id"] = json!(self.room.retry.as_ref().unwrap().1);
        let result = if r["project"].is_string() {
            client.conversation(r).await?
        } else {
            client.work(&self.project, r).await?
        };
        self.room.retry = None;
        self.room.meetings.proposal = None;
        if let Some(c) = &mut self.conference {
            c.filter.clear();
        }
        let key = format!("meeting:{}", text(&result["meeting_id"]));
        let receipt = if let Some(seq) = result["message_id"].as_u64() {
            format!(
                "{} #{} · {}",
                tr("Receipt", "回执"),
                seq,
                text(&result["selection"])
            )
        } else {
            format!("✓ {}", action.label())
        };
        if let Err(e) = self.load_room(client, self.project.clone(), false).await {
            return Err(format!(
                "{receipt}\n{} · {e}",
                tr("Saved. Refresh with R", "已保存，按 R 刷新")
            ));
        }
        if let Some(index) = self.rows.iter().position(|r| r.id == key) {
            self.selected = index;
            self.scroll = 0;
        }
        self.notice = receipt;
        Ok(())
    }
}
