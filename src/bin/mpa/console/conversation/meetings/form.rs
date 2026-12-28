use super::*;
use Meet::*;

struct Field {
    name: &'static str,
    prompt: &'static str,
    optional: bool,
    editor: Editor,
}

pub(in crate::console) struct MeetingForm {
    mode: Meet,
    request: Value,
    fields: Vec<Field>,
    at: usize,
    error: &'static str,
}

impl MeetingForm {
    pub(in crate::console) fn prompt(&self) -> String {
        format!(
            "{}/{}  {}\n{}",
            self.at + 1,
            self.fields.len(),
            self.fields[self.at].prompt,
            self.error
        )
    }
    pub(in crate::console) fn editor(&self) -> &Editor {
        &self.fields[self.at].editor
    }
    pub(in crate::console) fn paste(&mut self, s: &str) {
        self.fields[self.at].editor.insert(s)
    }
    pub(in crate::console) fn key(&mut self, code: KeyCode) -> Option<(Meet, Value)> {
        self.error = "";
        match code {
            KeyCode::Up | KeyCode::BackTab => self.at = self.at.saturating_sub(1),
            KeyCode::Enter | KeyCode::Tab => {
                let field = &self.fields[self.at];
                let s = field.editor.text.trim();
                if !field.optional && s.is_empty() {
                    self.error = tr("A value is required", "请先填写这一项");
                    return None;
                }
                let key = field.name;
                self.request.as_object_mut().unwrap().remove(key);
                if !s.is_empty() {
                    self.request[key] = match key {
                        "participants" | "affected" => json!(s
                            .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()),
                        "options" => json!(s.split(['|', '｜']).map(str::trim).collect::<Vec<_>>()),
                        "kind" => match s {
                            "technical" | "技术" => json!("technical"),
                            "reserved" | "我决定" => json!("reserved"),
                            "coordination" | "协调" => json!("coordination"),
                            _ => {
                                self.error = tr(
                                    "Enter technical, coordination, reserved or leave blank",
                                    "输入「技术」「协调」「我决定」或留空",
                                );
                                return None;
                            }
                        },
                        _ => json!(s),
                    };
                }
                if self.at + 1 == self.fields.len() {
                    return Some((
                        if self.mode == Start {
                            Preview
                        } else {
                            self.mode
                        },
                        json!({"request":self.request}),
                    ));
                }
                self.at += 1;
            }
            k => self.fields[self.at].editor.edit(k),
        }
        None
    }
}

impl App {
    pub(in crate::console) fn begin_meeting_form(&mut self, mode: Meet) {
        let mut request = json!({"expected_instance":self.data["board"]["instance"]});
        let mut fields = Vec::new();
        let mut add = |name, prompt, optional, initial: &str| {
            let mut editor = Editor::default();
            editor.insert(initial);
            fields.push(Field {
                name,
                prompt,
                optional,
                editor,
            });
        };
        if mode == Start {
            request["goal"] = json!(self.rows[self.selected].id);
            request["action"] = json!("meeting.preview");
            add("topic", tr("Topic", "议题"), false, "");
        } else {
            let Ok(m) = self.selected_card() else { return };
            request["meeting_id"] = m["meeting_id"].clone();
            request["action"] = json!(match mode {
                Reopen => "meeting.reopen",
                Amend => "meeting.amend",
                _ => "meeting.takeover",
            });
            if mode == Amend {
                request["question_id"] = m["question"]["question_id"].clone();
                request["revision"] = m["question"]["revision"].clone();
            } else {
                request["meeting_revision"] = m["revision"].clone();
            }
        }
        match mode {
            Start | Amend => {
                add(
                    "question",
                    tr(
                        "Which answer will change the plan?",
                        "哪个问题的答案会改变方案？",
                    ),
                    false,
                    "",
                );
                add(
                    "impact",
                    tr(
                        "How does this affect the plan or tests?",
                        "影响哪些实现或验收条件？",
                    ),
                    false,
                    "",
                );
                add(
                    "options",
                    tr(
                        "Options separated by | (optional)",
                        "可选方案用 | 分隔，可留空",
                    ),
                    true,
                    "",
                );
                if mode == Start {
                    add(
                        "affected",
                        tr(
                            "Related subtask IDs (optional)",
                            "相关子单编号，用空格分隔，可留空",
                        ),
                        true,
                        "",
                    );
                    add(
                        "participants",
                        tr(
                            "Seat IDs · blank for all. Leader included.",
                            "成员编号用空格分隔，留空选全部。含 Leader",
                        ),
                        true,
                        "",
                    );
                    add("kind",tr("Blank for team review. Enter reserved to decide personally or coordination for Manager review.","留空由团队处理。输入「我决定」保留决定权，或输入「协调」请经理处理资源问题。"),true,"");
                }
            }
            Reopen => add(
                "participants",
                tr(
                    "Seat IDs · blank keeps eligible members",
                    "参会成员编号，留空保留仍在任的成员",
                ),
                true,
                "",
            ),
            Takeover => {
                add("conclusion", tr("Conclusion", "结论"), false, "");
                add(
                    "basis",
                    tr("Evidence for this conclusion", "结论依据"),
                    false,
                    "",
                );
                add(
                    "conditions",
                    tr("Implementation conditions", "实施条件"),
                    false,
                    "",
                );
            }
            _ => return,
        }
        self.dialog = Some(Dialog::Meeting(MeetingForm {
            mode,
            request,
            fields,
            at: 0,
            error: "",
        }));
    }

    pub(in crate::console) fn review_meeting_form(
        &mut self,
        action: Meet,
        proposal: Value,
    ) -> Option<(Op, String)> {
        self.room.meetings.proposal = Some(proposal);
        let op = Op::Talk(Action::Meeting(action));
        if action == Preview {
            return Some((op, String::new()));
        }
        self.dialog = Some(Dialog::Confirm(op, String::new()));
        None
    }
}
