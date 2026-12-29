//! Explicit project operations use a separate editor and an immutable
//! server preview. Never seed the form from the conversation draft.
use super::*;
use agent_channel::{admin_client::ProjectAction, store::action::api::Operation};

#[derive(Clone, Copy, PartialEq)]
pub(in crate::console) enum Form {
    Query,
    Read,
    Change,
    Answer,
    Question,
    Move,
    Rework,
    Automatic(bool),
}

impl Form {
    pub(in crate::console) fn label(self) -> &'static str {
        match self {
            Self::Query => tr("Progress and versions", "查看进度和版本"),
            Self::Read => tr("Create a read-only goal", "新建只读目标"),
            Self::Change => tr("Create a change goal", "新建修改目标"),
            Self::Answer => tr("Answer an order", "答复工单"),
            Self::Question => tr("Answer a question", "答复请示"),
            Self::Move => tr("Move an order", "调整工单位置"),
            Self::Rework => tr("Request rework", "退回修改"),
            Self::Automatic(true) => tr("Resume project claims", "恢复项目领取"),
            Self::Automatic(false) => tr("Pause project claims", "暂停项目领取"),
        }
    }
}

pub(in crate::console) struct ActionForm {
    operation: Value,
    fields: Vec<(&'static str, &'static str, Editor)>,
    current: usize,
    error: &'static str,
}

impl ActionForm {
    pub(in crate::console) fn prompt(&self) -> String {
        format!(
            "{}/{}  {}\n{}",
            self.current + 1,
            self.fields.len(),
            self.fields[self.current].1,
            self.error
        )
    }
    pub(in crate::console) fn editor(&self) -> &Editor {
        &self.fields[self.current].2
    }
    pub(in crate::console) fn paste(&mut self, s: &str) {
        self.fields[self.current].2.insert(s);
    }
    pub(in crate::console) fn key(&mut self, code: KeyCode) -> Option<Value> {
        self.error = "";
        match code {
            KeyCode::Up | KeyCode::BackTab => self.current = self.current.saturating_sub(1),
            KeyCode::Enter | KeyCode::Tab => {
                let (key, _, editor) = &self.fields[self.current];
                let value = editor.text.trim();
                if value.is_empty() {
                    self.error = tr("Required field", "请填写此项");
                    return None;
                }
                self.operation[*key] = match *key {
                    "order_version" | "submission_version" | "revision" | "position" => {
                        let Some(n) = value.parse::<u64>().ok().filter(|v| *v > 0) else {
                            self.error = tr("Enter a positive integer", "请输入正整数");
                            return None;
                        };
                        json!(n)
                    }
                    "dispatch" if !matches!(value, "register" | "hold" | "execute") => {
                        self.error = tr(
                            "Enter register, hold or execute",
                            "请输入 register、hold 或 execute",
                        );
                        return None;
                    }
                    _ => json!(value),
                };
                if self.current + 1 == self.fields.len() {
                    return Some(self.operation.take());
                }
                self.current += 1;
            }
            other => self.fields[self.current].2.edit(other),
        }
        None
    }
}

impl App {
    pub(in crate::console) fn begin_action(&mut self, kind: Option<Form>) -> Option<(Op, String)> {
        use Form::*;
        if !self.data["action_caps"].is_object() {
            self.dialog = Some(Dialog::Notice(
                tr(
                    "Project actions are unavailable. Draft kept.",
                    "当前项目不支持此表单，原稿已保留。",
                )
                .into(),
            ));
            return None;
        }
        let Some(mode) = kind else {
            self.dialog = Some(Dialog::Pick(
                [
                    Query,
                    Read,
                    Change,
                    Answer,
                    Question,
                    Move,
                    Rework,
                    Automatic(true),
                    Automatic(false),
                ]
                .into_iter()
                .map(Op::Form)
                .collect(),
                0,
            ));
            return None;
        };
        let mut fields = vec![];
        let mut add = |key, prompt| fields.push((key, prompt, Editor::default()));
        let board = &self.data["board"]["version"];
        let operation = match mode {
            Query => json!({"kind":"query"}),
            Read | Change => {
                add("outcome", tr("Goal", "目标"));
                add(
                    "dispatch",
                    tr(
                        "register · draft / hold · pause / execute · issue",
                        "register 登记草稿 / hold 暂缓 / execute 交办",
                    ),
                );
                json!({"kind":"create","work_kind":if mode==Read{"read_only"}else{"change"},"delivery":"local_only"})
            }
            Answer | Move | Rework => {
                add("order_id", tr("Order ID", "工单号"));
                if mode == Rework {
                    add("submission_version", tr("Submission version", "提交版本"));
                } else {
                    add("order_version", tr("Order version", "工单版本"));
                }
                if mode == Move {
                    add(
                        "position",
                        tr("Position (starts at 1)", "目标位置（从 1 开始）"),
                    );
                    json!({"kind":"move","board_version":board})
                } else {
                    add("note", tr("Response or rework note", "答复或返工说明"));
                    json!({"kind":if mode==Answer{"answer"}else{"rework"}})
                }
            }
            Question => {
                add("question_id", tr("Question ID", "请示编号"));
                add("revision", tr("Question revision", "请示版本"));
                add("note", tr("Response", "答复"));
                json!({"kind":"answer"})
            }
            Automatic(on) => json!({"kind":"automatic","expected_version":board,"on":on}),
        };
        if fields.is_empty() {
            return Some((Op::ReviewAction, operation.to_string()));
        }
        self.dialog = Some(Dialog::Action(ActionForm {
            operation,
            fields,
            current: 0,
            error: "",
        }));
        None
    }

    pub(in crate::console) async fn review_action(
        &mut self,
        client: &AdminClient,
        input: &str,
    ) -> Result<()> {
        let operation: Value = serde_json::from_str(input).map_err(|_| "invalid_work_operation")?;
        let caps = &self.data["action_caps"];
        if caps["project"] != self.project || caps["instance"] != self.data["board"]["instance"] {
            return Err("stale_project_instance".into());
        }
        let op =
            Operation::decode(&operation, text(&caps["instance"])).map_err(|e| e.to_string())?;
        let action = ProjectAction::from_capabilities(
            caps,
            mint_random_hex(16).map_err(|e| e.to_string())?,
            op,
        )?;
        if matches!(action.operation, Operation::Query {}) {
            let result = client.work_submit(&action, None, None).await?;
            self.dialog = Some(Dialog::Receipt(format!("{result:#}")));
            return Ok(());
        }
        let review = client.work_preview(&action).await?;
        if review["instance"] != action.expected_instance
            || review["request_id"] != action.request_id
            || !review["review_id"].is_string()
        {
            return Err("action_review_changed".into());
        }
        let detail = format!(
            "{} · v{}\n{}\n{:#}",
            self.project,
            review["board_version"],
            tr(
                "No chat model. Project workers may run under a separate authorization.",
                "本操作不调用对话模型。项目执行者可按独立授权领取任务。"
            ),
            review["card"]
        );
        self.room.reviewed_action = Some((action, review));
        self.dialog = Some(Dialog::Confirm(Op::SubmitAction, detail));
        Ok(())
    }

    pub(in crate::console) async fn submit_action(
        &mut self,
        client: &AdminClient,
        detail: String,
    ) -> Result<()> {
        let (action, review) = self
            .room
            .reviewed_action
            .as_ref()
            .ok_or("missing_action_review")?;
        let approve = action.operation.requires_confirmation().then_some(true);
        let result = match client.work_submit(action, Some(review), approve).await {
            Ok(result) => result,
            Err(e) => {
                self.dialog = Some(Dialog::Confirm(Op::SubmitAction, detail));
                return Err(e);
            }
        };
        self.room.reviewed_action = None;
        self.dialog = Some(Dialog::Receipt(format!("{result:#}")));
        self.load_room(client, self.project.clone(), false).await
    }
}
