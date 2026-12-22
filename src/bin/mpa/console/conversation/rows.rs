//! Read-only projections of shared messages, project operations and settings.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn shared(
    title: &str,
    subtitle: &str,
    detail: String,
    id: String,
    actions: Vec<Action>,
) -> Row {
    Row {
        title: title.into(),
        subtitle: subtitle.into(),
        detail,
        id,
        ops: actions.into_iter().map(Op::Talk).collect(),
    }
}
pub(in crate::console) fn timestamp(ms: i64) -> String {
    let seconds = ms.div_euclid(1000) as libc::time_t;
    let mut time = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes a complete tm on success. No static
    // storage is borrowed, and both pointers live for the entire call.
    let time = unsafe {
        if libc::localtime_r(&seconds, time.as_mut_ptr()).is_null() {
            return format!("{ms} ms");
        }
        time.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min
    )
}

fn action_label<'a>(body: &'a Value, default: &'a str) -> &'a str {
    let action = body["action"]
        .as_str()
        .or_else(|| body["next"]["action"].as_str());
    match action.unwrap_or_default() {
        "confirm" if body["approve"] == true => tr("Approved", "已同意"),
        "confirm" => tr("Declined", "已拒绝"),
        "team" => tr("Setting up the team", "正在安排团队"),
        "import" => tr("Importing the project", "正在导入项目"),
        "create" => tr("Creating a task", "正在创建工单"),
        "automatic" => tr("Enabling automatic execution", "正在开启自动执行"),
        "move" => tr("Updating priority", "正在调整优先级"),
        "rework" => tr("Requesting changes", "正在退回修改"),
        "answer" => tr("Sending your reply", "正在发送答复"),
        "finish" => tr("Matter closed", "已办结"),
        "cancel" => tr("Tracking stopped", "已撤销跟踪"),
        "subscribe" => tr("Subscription changed", "已更新订阅"),
        _ => default,
    }
}

impl App {
    pub(in crate::console) fn conversation_rows(&mut self) -> Vec<Row> {
        use Action::*;
        self.room.sections.clear();
        let (mut rows, history) = self.message_rows();
        let meetings = self.meeting_rows();
        if !meetings.is_empty() {
            self.room.sections.push((Section::Meetings, rows.len()));
            rows.extend(meetings);
        }
        let mut deliveries = self.delivery_rows();
        let review = Op::Talk(ReviewDelivery(true));
        let actionable = deliveries.partition_point(|r| r.ops.contains(&review));
        let targets = self.target_rows();
        let needs_review = actionable > 0 || !targets.is_empty();
        deliveries.splice(actionable..actionable, targets);
        let mut sections = [
            (Section::Messages, history),
            (Section::Deliveries, deliveries),
        ];
        if needs_review {
            sections.swap(0, 1);
        }
        for (section, entries) in sections {
            if !entries.is_empty() {
                self.room.sections.push((section, rows.len()));
                rows.extend(entries);
            }
        }
        let matters = self
            .room
            .matters
            .iter()
            .map(|m| {
                let project = text(&m["project"]);
                if text(&m["matter_id"]).starts_with("RM-") {
                    return shared(
                        &short(text(&m["goal"])),
                        &format!("{} · {project}", tr("Meeting", "需求会议")),
                        text(&m["next"]).into(),
                        format!("matter:{}", text(&m["matter_id"])),
                        vec![Meeting(Meet::Locate)],
                    );
                }
                let state = match text(&m["state"]) {
                    "waiting_user" => tr("Waiting for you", "等你答复"),
                    "waiting_member" => tr("Waiting for member", "等成员"),
                    _ => tr("Follow-up", "待跟进"),
                };
                let label = format!("{state} · {project}");
                let mut detail = format!("{}\n\n{}", text(&m["goal"]), text(&m["next"]));
                if let Some(ms) = m["due_ms"].as_i64() {
                    detail.push_str(&format!(
                        "\n{} · {}",
                        tr("Due (local)", "到期时间（本地）"),
                        timestamp(ms)
                    ));
                }
                shared(
                    &short(text(&m["goal"])),
                    &label,
                    detail,
                    format!("matter:{}", text(&m["matter_id"])),
                    if text(&m["matter_id"]).starts_with("IQ-") {
                        vec![Cancel]
                    } else {
                        vec![Revise, Finish, Cancel]
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut groups = vec![(Section::Matters, matters)];
        if !self.project.is_empty() {
            let mut team = self.legacy_rows(Tab::Team);
            if team.is_empty() {
                team.push(Row::action(
                    Op::Talk(Projects),
                    tr("Team", "团队"),
                    no_tool(),
                ));
            }
            groups.extend([
                (Section::Orders, self.meeting_order_rows()),
                (Section::Inbox, self.legacy_rows(Tab::Inbox)),
                (Section::Team, team),
            ]);
        }
        let mut help = vec![Row::action(
            Op::Talk(Projects),
            tr("P · Projects", "P · 项目"),
            tr(
                "Open a project to check its orders, people and decisions.",
                "选择项目后可查看对应的工单、成员和审批。",
            ),
        )];
        help.extend(
            self.legacy_rows(Tab::Home)
                .into_iter()
                .filter(|row| matches!(row.ops.first(), Some(Op::Practice | Op::Add))),
        );
        help.push(Row::action(Op::Help,tr("Operating the console","操作说明"),tr(
            "Use ↑↓ to select. Enter opens actions. Press / for tasks and reports, P for projects, Tab to switch pages. Review before accepting. Changes never trigger a Git merge.","上下键选择，回车操作。按 / 查看工单和报告，P 选择项目，Tab 切页。核对证据后再验收，验收不会合并 Git 分支。")));
        groups.push((Section::Help, help));
        for (group, mut entries) in groups {
            if entries.is_empty() {
                continue;
            }
            self.room.sections.push((group, rows.len()));
            rows.append(&mut entries);
        }
        rows
    }

    fn message_rows(&self) -> (Vec<Row>, Vec<Row>) {
        let mut history = Vec::new();
        let mut pending = Vec::new();
        let mut seen = BTreeSet::new();
        let revisions = self
            .room
            .matters
            .iter()
            .map(|m| (text(&m["matter_id"]), &m["revision"]))
            .collect::<BTreeMap<_, _>>();
        for m in self.room.messages.iter().rev() {
            let kind = text(&m["kind"]);
            if kind == "staffing" {
                let n = &m["body"]["need"];
                let mut ops = vec![Op::Talk(Action::Inspect)];
                if self.staffing_supported()
                    && n["instance"].is_string()
                    && n["instance"] == self.data["board"]["instance"]
                    && matches!(text(&n["state"]), "open" | "partial")
                {
                    ops.insert(0, Op::StaffingNeed);
                }
                history.push(Row {
                    title: format!(
                        "{} · {} · {}",
                        tr("Staffing", "补员"),
                        text(&m["project"]),
                        text(&n["goal"])
                    ),
                    subtitle: text(&n["reason"]).into(),
                    detail: staffing::summary(n),
                    ops,
                    id: format!("message:{}", m["message_id"]),
                });
                continue;
            }
            if kind == "meeting" {
                history.push(meetings::render::message(m));
                continue;
            }
            if kind == "delivery" {
                continue;
            }
            let b = &m["body"];
            let label = match kind {
                "inquiry" => tr("Your question", "代问"),
                "inquiry_answer" => tr("Leader's reply", "负责人答复"),
                "user" => tr("You", "你的消息"),
                "reply" => tr("Secretary", "秘书回复"),
                "confirmation" => tr("Review", "等待确认"),
                "decision" => tr("Decision", "决定"),
                "receipt" => tr("Receipt", "办理回执"),
                "waiting" => tr("Paused", "暂停"),
                "progress" => tr("In progress", "办理中"),
                "clarification" => tr("Clarify", "需说明"),
                "reminder" => tr("Reminder", "到期提醒"),
                "report" => tr("Report", "成员报告"),
                "blocked" => tr("Blocked", "阻塞"),
                "accepted" => tr("Accepted", "验收通过"),
                "daily" => tr("Daily", "简报"),
                "failed" => tr("Failed", "失败"),
                _ => kind,
            };
            let project = text(&m["project"]);
            let title = ["text", "summary", "goal"]
                .into_iter()
                .find_map(|k| b[k].as_str())
                .unwrap_or_else(|| action_label(b, label));
            let mut detail = title.to_owned();
            if let Some(name) = m["signature"]["display_name"].as_str() {
                detail = format!(
                    "{label} · {name} #{}\n\n{detail}",
                    text(&m["signature"]["agent"])
                );
            }
            if let Some(orders) = b["board"]["orders"].as_array() {
                for o in orders {
                    detail.push_str(&format!(
                        "\n\n{} · {}\n{}",
                        state_label(text(&o["state"])),
                        text(&o["outcome"]),
                        text(&o["result"])
                    ));
                }
            }
            for (key, name) in [
                ("reason", tr("Reason", "原因")),
                ("order_id", tr("Task", "工单")),
                ("reply_to", tr("In reply to", "引用消息")),
                ("version", tr("Version", "版本")),
            ] {
                if !b[key].is_null() {
                    detail.push_str(&format!(
                        "\n{name}  {}",
                        b[key]
                            .as_str()
                            .map(String::from)
                            .unwrap_or_else(|| b[key].to_string())
                    ));
                }
            }
            if let Some(ms) = m["created_ms"].as_i64() {
                detail.push_str(&format!("\n\n{}", timestamp(ms)));
            }
            let op = text(&m["operation_id"]);
            let can_decide = !op.is_empty()
                && seen.insert(op)
                && kind == "confirmation"
                && b["status"] == "confirm"
                && b["version"].is_u64()
                && (m["matter_id"].is_null()
                    || revisions.get(text(&m["matter_id"])).copied() == Some(&m["revision"]));
            let mut ops = Vec::new();
            if can_decide {
                ops.extend([Action::Decide(true), Action::Decide(false)]);
            }
            if !text(&m["matter_id"]).starts_with("IQ-") {
                ops.extend([Action::Follow, Action::AskFollow]);
            }
            ops.push(Action::Inspect);
            let row = shared(
                &short(title),
                &format!("{label} · {project} #{}", m["message_id"]),
                detail,
                format!("message:{}", m["message_id"]),
                ops,
            );
            if can_decide {
                pending.push(row);
            } else {
                history.push(row);
            }
        }
        (pending, history)
    }

    pub(in crate::console) fn settings_rows(&self) -> Vec<Row> {
        use Action::*;
        let mut rows = Vec::new();
        let policy = &self.room.status["policy"];
        let available = self.room.status["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.contains(&json!("secretary.settings.v1")));
        if !available {
            rows.push(Row::action(
                Op::Refresh,
                tr("Connect to the daemon", "连接守护进程"),
                tr(
                    "Connect to configure a host. Use mpa --legacy for older services.",
                    "连接后可配置宿主。旧版服务请使用 mpa --legacy。",
                ),
            ));
        }
        for role in ["secretary", "manager"] {
            let current = &policy[role];
            let title = role_name(role);
            let mut choices = Vec::new();
            let mut summary = tr("No host selected", "未指定宿主").to_owned();
            if available {
                choices.extend(HARNESSES.iter().map(|h| Host(role, Some(*h))));
                if let Some(h) = current["harness"].as_str() {
                    let model = current["model"]
                        .as_str()
                        .unwrap_or(tr("Default model", "默认模型"));
                    summary = format!("{h} · {model}");
                    choices.extend([Model(role), DefaultModel(role), Host(role, None)]);
                }
            }
            let installed = self
                .tools
                .iter()
                .map(|h| h.as_str())
                .collect::<Vec<_>>()
                .join(" / ");
            let installed = if installed.is_empty() {
                tr("None detected", "未检测到").to_owned()
            } else {
                installed
            };
            let detail=format!("{title}\n{summary}\n\n{}\n{installed}\n\n{}",tr("Installed locally","本机已安装"),tr(
                "Choose a host first, then a model. Saving does not call the model. Switching host resets the model selection. Old proposals may use Codex by default.",
                "先选宿主，再指定模型。保存时不会调用模型。更换宿主会重置所选模型。旧提案在未指定宿主时可能调用 Codex。"));
            rows.push(shared(title, &summary, detail, role.into(), choices));
        }
        rows.push(Row::action(
            Op::Memory,
            tr("Memory and search", "记忆与检索"),
            tr(
                "LLM · Embedding · Rerank. d lists models, T tests one, t tests enabled drafts. q returns.",
                "LLM、Embedding、Rerank。按 d 查模型，T 单测，t 测已启用草稿，q 返回。",
            ),
        ));
        rows.push(Row::action(
            Op::Models,
            tr("Profiles and batch changes", "实例与批量配置"),
            tr(
                "Pick a project with P. Enter manages profiles, defaults and team selections.",
                "按 P 选择项目。Enter 管理实例、默认值和团队多选。",
            ),
        ));
        rows.push(Row::action(
            Op::Talk(Projects),
            if self.project.is_empty() {
                All.label()
            } else {
                &self.project
            },
            tr(
                "Select a project to manage delegation and devices.",
                "先选择项目，再管理项目直办权限和设备。",
            ),
        ));
        if self.project.is_empty() {
            return rows;
        }
        let project = self.project.as_str();
        if available {
            let bound = &self.room.status["bound_instances"][project];
            let enabled = bound.is_string() && *bound == self.data["board"]["instance"];
            let mut allow = str_list(&policy["allow"]);
            if allow.is_empty() && policy["roots"].as_object().is_some_and(|m| m.is_empty()) {
                allow = "create / answer / move / rework / automatic".into();
            }
            let details=format!("{project}\n\n{}\n{allow}\n\n{}",tr("Permitted actions","允许动作"),tr(
                "Enable explicit task requests for this project. Automatic execution needs a separate decision. This does not start a model.","允许本项目按原话直办。开启自动执行需另行确认。此操作不会启动模型。"));
            rows.push(shared(
                Grant(!enabled).label(),
                project,
                details,
                "access".into(),
                vec![Grant(!enabled)],
            ));
        }
        rows.push(shared(
            tr("Pair a device", "配对设备"),
            project,
            tr(
                "Grant only the rights needed. Confirmation can enable billable auto-run.",
                "按需授权。确认权限可同意可能收费的自动执行。",
            )
            .into(),
            "pair".into(),
            [
                Access::Read,
                Access::Notes,
                Access::Approvals,
                Access::Work,
                Access::DeliveryView,
                Access::DeliveryConfirm,
                Access::MeetingRead,
                Access::MeetingSpeak,
                Access::MeetingDecide,
                Access::MeetingFull,
            ]
            .into_iter()
            .filter(|mode| self.room.delivery.allows(*mode) && self.room.meetings.allows(*mode))
            .map(Pair)
            .collect(),
        ));
        for d in &self.room.devices {
            let grants = str_list(&d["permissions"]);
            let label = text(&d["label"]);
            rows.push(shared(
                label,
                &grants,
                format!(
                    "{project} · {label}\n\n{grants}\n\n{}  {}",
                    tr("Expires", "到期时间"),
                    timestamp(d["expires_ms"].as_i64().unwrap_or_default())
                ),
                text(&d["device_id"]).into(),
                vec![Revoke],
            ));
        }
        rows.push(Row::action(
            Op::Theme,
            self.appearance.name(),
            tr(
                "Preview with ↑↓. Save with Y or cancel with Esc. /theme also opens this menu.",
                "↑↓ 预览，Y 保存，Esc 取消。也可以在输入框用 /theme 打开。",
            ),
        ));
        rows
    }
}
