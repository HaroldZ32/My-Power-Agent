//! Only a server-issued, versioned request can open this dialog. Keyboard,
//! pasted input and pointer activation have separate paths.
use super::*;
mod plans;
mod roster;
mod workplace;
use agent_channel::secretary::staffing_protocol::{appointment_decision, ExecutionChoice};
use agent_channel::secretary::{staffing_protocol::FORMAT as SEAT_FORMAT, DIRECT_REVIEW_FORMAT};
use agent_channel::theme::{ACCENT, GOLD, INK, MUTED};
pub(super) use plans::{receipt, recorded_plan};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use std::collections::BTreeSet;
pub(super) use workplace::{QuestionDraft, Subject};

#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Typed,
    Pasted,
    Review,
}

pub(super) struct Panel {
    presented: Option<Value>,
    transfer: Transfer,
    subject: Option<Subject>,
    pub request: Value,
    pub selection: Option<usize>,
    pub picked: BTreeSet<usize>,
    execution: ExecutionChoice,
    pub custom: Option<Editor>,
    pub scroll: u16,
    pub area: Rect,
    pub choices: Rect,
    pub offset: usize,
    pub footer: Rect,
}

pub(super) fn order_line(o: &Value) -> String {
    let project = view::visible(text(&o["project"]));
    let id = view::visible(text(&o["order_id"]));
    let state = view::visible(text(&o["status"]));
    let version = &o["version"];
    let mut line = format!("{project} · {id} v{version} · {state}");
    if let Some(owner) = o["owner"].as_str().filter(|s| !s.is_empty()) {
        line.push_str(&format!(" · #{}", view::visible(owner)));
    }
    line
}

pub(super) fn order_update(o: &Value) -> String {
    let title = match text(&o["status"]) {
        "unavailable" => return tr("Report unavailable", "报告已不可用").into(),
        "accepted" => tr("Accepted", "已验收"),
        "cancelled" => tr("Cancelled", "已撤销"),
        "superseded"
            if matches!(text(&o["kind"]), "root_question" | "member_question")
                && o["answer_receipt"]["status"] == "answered"
                && o["answer_receipt"]["question_id"] == o["object"]
                && o["answer_receipt"]["revision"] == o["revision"] =>
        {
            tr("Answer recorded", "答复已登记")
        }
        "superseded" if o["kind"] == "member_question" => tr("Referral closed", "这次上提已结束"),
        "superseded" => tr("Replaced by a newer revision", "已有新修订"),
        "current" => match text(&o["kind"]) {
            "root_submitted" => tr("Submitted · awaiting acceptance", "已提交 · 待验收"),
            "root_failed" => tr("Failed · review needed", "执行失败 · 需核对"),
            "root_reconcile" => tr("Check the original receipt", "请核对原回执"),
            "root_scope" => tr("Review the requested write scope", "请核对写入范围"),
            _ => tr("Your answer is needed", "需要你答复"),
        },
        _ => return format!("{} · {}", tr("Order update", "工单有变化"), order_line(o)),
    };
    let mut line = format!(
        "{} · {} · {} v{}",
        title,
        view::visible(text(&o["project"])),
        view::visible(text(&o["order_id"])),
        o["revision"]
    );
    if o["status"] != "current" {
        return line;
    }
    if o["kind"] == "member_question" {
        line.push_str(&format!(
            "\n{} #{} · {} #{} · {}",
            tr("Asked by", "提问人"),
            view::visible(text(&o["owner"])),
            tr("Referred by", "上提人"),
            view::visible(text(&o["forwarded_by"])),
            view::visible(text(&o["root_order_id"]))
        ));
    }
    if let Some(target) = o["target"].as_str().filter(|id| *id != o["order_id"]) {
        line.push_str(&format!(" · {}", view::visible(target)));
    }
    if o["kind"] == "root_reconcile" {
        line.push_str(&format!(
            "\n{} · {}",
            tr("Original Run", "原始 Run"),
            view::visible(text(&o["object"]))
        ));
    } else if o["kind"] == "root_scope" {
        let bounds = &o["scope_change"];
        if let (Some(previous), Some(requested)) = (
            bounds["previous_count"].as_u64(),
            bounds["requested_count"].as_u64(),
        ) {
            line.push_str(&format!(
                "\n{} · {previous} → {requested}",
                tr("Writable paths", "可写路径数")
            ));
            if bounds["extends_goal"] == true {
                line.push_str(tr(" · Extends the goal scope", " · 超出原目标范围"));
            }
        }
    }
    for key in ["outcome", "question", "evidence", "failure"] {
        if let Some(value) = o[key].as_str().filter(|v| !v.is_empty()) {
            line.push('\n');
            line.push_str(&view::visible(value));
        }
    }
    if o["options"]["multiple"] == true {
        line.push_str(tr("\nMultiple selections allowed", "\n可多选"));
    }
    for (i, option) in o["options"]["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        line.push_str(&format!("\n{}. {}", i + 1, view::visible(text(option))));
        if o["options"]["recommended"].as_u64() == Some((i + 1) as u64) {
            line.push_str(tr(" · Recommended", " · 建议"));
        }
    }
    if o["kind"] == "root_question"
        || (o["kind"] == "member_question" && o["answer_review"].is_object())
    {
        line.push_str(tr(
            "\n/answer  Reply to this order",
            "\n/answer  答复这条工单",
        ));
    }
    line
}

pub(super) fn topic(s: &str) -> &str {
    match s {
        "private_assignments" => tr("Private assignments", "私人交办"),
        "deliveries" => tr("Delivery IDs, revisions and states", "交付编号、版本与状态"),
        "grants" => tr(
            "Execution grants, remaining calls and in-flight runs",
            "执行授权、剩余调用数与在途运行",
        ),
        "delegations" => tr(
            "Staffing recommendations, shortages and proposed members",
            "项目补员建议、缺人请求与总经理推荐人选",
        ),
        "residents" => tr(
            "Resident agents, assigned projects and live process states",
            "常驻人员、所在工程与运行进程状态",
        ),
        "versions" => tr(
            "Formal promoted snapshot revisions and restore history",
            "正式快照版本与恢复历史",
        ),
        "git_operations" => tr(
            "Project Git branch operations and reconciliation states",
            "项目 Git 分支操作与核对状态",
        ),
        "relations" => tr("Active project links and permissions", "有效项目关系与权限"),
        "issues" => tr(
            "Visible cross-project issues and evidence",
            "本侧可见的跨项目问题与证据",
        ),
        "issue_history" => tr("Visible issue history", "本侧可见的问题历史"),
        "project_knowledge" => tr(
            "Project knowledge, review evidence and exports",
            "项目知识、审核证据与获准公开字段",
        ),
        "coordination" => tr(
            "Competing projects, names, priorities and order states",
            "跨项目争用人、项目、优先级与工单状态",
        ),
        "candidates" => tr("Available people and current load", "可调入人选和当前负载"),
        "team_names" => tr("Names and roles", "成员姓名和职位"),
        "team_leader" => tr("Leader name and role", "负责人姓名和职位"),
        "team_members" => tr("Member count", "成员人数"),
        "team_count" => tr("Team size", "团队人数"),
        "team_load" => tr("Names, roles and workload", "姓名、职位和工作负载"),
        "progress" => tr("Progress and task summaries", "项目进度和工单摘要"),
        "reports" => tr("Submitted work reports and authors", "已提交工作报告和作者"),
        "attention" => tr(
            "Blockers, failure receipts and tasks",
            "阻塞、故障回执和工单摘要",
        ),
        "decisions" => tr("Pending decisions", "待决事项"),
        "meetings" => tr(
            "Current meeting questions and options",
            "在议会议问题和候选项",
        ),
        "tracking" => tr(
            "Project briefing settings, subscriptions and shared reminders",
            "本项目简报设置、订阅及共享跟踪事项",
        ),
        "briefing" => tr(
            "Orders in the project's latest briefing",
            "本项目最近上线简报中的工单",
        ),
        "groups" => tr("Groups and task counts", "小组和任务数"),
        "projects" => tr("Project names and status", "项目名称和状态"),
        "people" => tr(
            "Directory, roles and availability",
            "人员姓名、职位与可调入情况",
        ),
        "models" => tr("Model profiles and effort levels", "可用模型实例和档位"),
        "staff_config" => tr(
            "Appointment and chat model settings",
            "任职与个人对话模型配置",
        ),
        _ => s,
    }
}

pub(in crate::console) fn category_label(r: &Value) -> &'static str {
    match text(&r["category"]) {
        "read_permission" => tr("Read permission", "读取许可"),
        "user_choice" => tr("User choice", "自选"),
        "clarification" => tr("Clarification", "澄清"),
        "work_release" => tr("Work release", "业务放行"),
        "executed_operation" => tr("Executed operation", "已执行操作"),
        "unapproved_plan" => tr("Unapproved plan", "未批方案"),
        _ => match text(&r["kind"]) {
            "permission" => tr("Read permission", "读取许可"),
            "plan" if r["state"] == "done" => tr("Executed operation", "已执行操作"),
            "plan" => tr("Unapproved plan", "未批方案"),
            _ if r["choice_options"].is_array() || r["objects"].is_array() => {
                tr("User choice", "自选")
            }
            _ => tr("Clarification", "澄清"),
        },
    }
}

pub(in crate::console) fn unified_state_label(code: &str) -> &str {
    match code {
        "unsubmitted" => tr("Unsubmitted", "未提交"),
        "pending" => tr("Pending approval", "待批"),
        "denied" => tr("Declined", "已拒绝"),
        "withdrawn" => tr("Withdrawn", "已撤回"),
        "invalidated" => tr("Invalidated", "已失效"),
        "completed" => tr("Completed", "已完成"),
        "partially_completed" => tr("Partially completed", "部分完成"),
        "reconcile_required" => tr("Awaiting verification", "结果待核对"),
        _ => code,
    }
}

pub(super) fn title(r: &Value) -> String {
    match text(&r["kind"]) {
        "plan" => format!(
            "{} · {} · v{}",
            tr("Review", "方案核对"),
            view::visible(text(&r["original"])),
            r["revision"]
        ),
        "permission" => format!(
            "{} · {} {}",
            tr("Read permission", "读取许可"),
            view::visible(text(&r["resource"]["project"])),
            topic(text(&r["resource"]["view"]))
        ),
        _ => format!(
            "{} · {}",
            tr("Question", "提问"),
            view::visible(text(&r["question"]))
        ),
    }
}

fn read_scope(r: &Value) -> String {
    let name = text(&r["resource"]["view"]);
    let filters = &r["read_filters"];
    let mut lines = vec![topic(name).to_owned()];
    if name == "project_knowledge" && filters.is_object() {
        if let Some(link) = filters["relation"].as_str() {
            lines.push(format!(
                "{} {}",
                tr("Published fields through relation", "仅限关系已发布字段"),
                view::visible(link)
            ));
        } else if filters["object_id"].is_string() {
            lines.push(
                tr(
                    "Local revision history, including drafts",
                    "本项目全部版本历史，含草稿",
                )
                .into(),
            );
        } else {
            lines.push(format!(
                "{} {}",
                tr("Local knowledge state", "本项目知识状态"),
                view::visible(filters["knowledge_state"].as_str().unwrap_or("ACTIVE"))
            ));
        }
    }
    for (key, title) in [
        ("object_id", tr("Object", "对象")),
        ("query", tr("Search", "检索")),
    ] {
        if let Some(value) = filters[key].as_str() {
            lines.push(format!("{title}  {}", view::visible(value)));
        }
    }
    let limit = match name {
        "coordination" => tr("This read only · up to 24 orders across projects. No writes, contact or runs.",
            "仅本次 · 跨项目读取最多 24 项，不写入、不联系成员、不开工。").to_owned(),
        "reports" => tr("This read only. Up to 3 shared reports, 768 characters each. Excludes private chats. No writes or runs.",
            "仅本次 · 最多 3 份共享工单报告，每份最多 768 字。私聊不在范围内，不写入、不开工。").to_owned(),
        _ if r["session_allowed"] == false => crate::language::msg!(
            "One read only. Up to {} rows. No writes or runs.", "仅本次读取，最多 {} 条。无写入或工程运行。", r["max_items"]),
        _ if r["max_items"] == 3 => tr("For this question only. Up to 3 meetings per read. No writes or runs. /revoke ends session access.",
            "供回答当前问题，每次最多 3 场。无写入或工程运行。/revoke 撤销会话许可。").to_owned(),
        _ => tr("For this question only. Up to 24 rows per read. No writes or runs. /revoke ends session access.",
            "供回答当前问题，每次最多 24 条。无写入或工程运行。/revoke 撤销会话许可。").to_owned(),
    };
    lines.push(limit);
    lines.join("\n")
}

impl Panel {
    pub fn new(request: Value) -> Self {
        Self {
            request,
            presented: None,
            transfer: Transfer::Typed,
            subject: None,
            selection: None,
            picked: BTreeSet::new(),
            execution: ExecutionChoice::default(),
            custom: None,
            scroll: 0,
            area: Rect::default(),
            choices: Rect::default(),
            offset: 0,
            footer: Rect::default(),
        }
    }

    // Only this version has a renderer. Tie the declaration to what was
    // actually drawn, including the leaf id and the particular choice list.
    fn project_review(&self) -> bool {
        self.item_review()
            && self.request["effect"]["kind"] == "project"
            && self.request["assignment_ref"].is_string()
    }
    fn project_binding(&self) -> Option<Value> {
        let r = &self.request;
        let e = &r["effect"];
        (self.project_review()
            && self.subject.is_none()
            && r["native"] != true
            && r["reviewed_operation"] == true
            && r["review_id"].is_string()
            && r["assignment_revision"].is_i64()
            && e["assignment_ref"] == r["assignment_ref"]
            && e["assignment_revision"] == r["assignment_revision"]
            && e["action"] == "create"
            && e["project"].is_string()
            && e["assignment_goal"].is_string()
            && e["assignment_limits"].is_object()
            && e["assignment_intent"].is_string()
            && (e["manager"].is_null() || e["manager"].is_string() && e["manager_epoch"].is_i64())
            && e["project_format"] == agent_channel::secretary::ASSIGNMENT_PROJECT_FORMAT
            && matches!(
                (e["board_mode"].as_str(), e["workspace_mode"].as_str()),
                (Some("included"), Some("managed_snapshot"))
                    | (Some("optional"), Some("managed_empty" | "local_git_hub"))
            ))
        .then(|| json!([r["id"], r["revision"], r["review_id"], e]))
    }
    fn supplement_binding(&self) -> Option<Value> {
        let r = &self.request;
        let e = &r["effect"];
        (self.item_review()
            && self.subject.is_none()
            && r["native"] != true
            && r["review_id"].is_string()
            && r["original"].is_string()
            && e["kind"] == "execution_review"
            && e["assignment_format"] == agent_channel::secretary::SUPPLEMENT_REVIEW_FORMAT
            && e["assignment_ref"] == r["assignment_ref"]
            && e["assignment_revision"] == r["assignment_revision"]
            && e["operation_id"] == r["operation_id"]
            && [
                "assignment_ref",
                "operation_id",
                "project",
                "project_ref",
                "goal",
                "manager",
                "leader",
                "appointment",
                "staffing_operation",
                "staffing_review",
                "receipt_digest",
            ]
            .iter()
            .all(|k| e[*k].is_string())
            && ["assignment_revision", "manager_epoch", "draft_revision"]
                .iter()
                .all(|k| e[*k].is_i64())
            && e["limits"].is_object()
            && e["inbound"].is_array()
            && matches!(e["prior"].as_str(), Some("record" | "defer" | "team_only")))
        .then(|| json!([r["id"], r["revision"], r["review_id"], r["original"], e]))
    }
    fn assignment_binding(&self) -> Option<Value> {
        let r = &self.request;
        let effect = &r["effect"];
        (self.item_review()
            && self.subject.is_none()
            && r["native"] != true
            && r["review_id"].is_string()
            && r["assignment_ref"].is_string()
            && r["assignment_revision"].is_i64()
            && effect["assignment_format"] == agent_channel::secretary::ASSIGNMENT_REVIEW_FORMAT
            && effect["assignment_ref"] == r["assignment_ref"]
            && effect["assignment_revision"] == r["assignment_revision"]
            && effect["dispatcher"].is_string()
            && effect["manager_epoch"].is_i64()
            && effect["leader"].is_string()
            && effect["input"]["item"].is_i64()
            && effect["input"]["outcome"].is_string()
            && effect["target"]["instance"].is_string())
        .then(|| {
            json!([
                r["id"],
                r["revision"],
                r["review_id"],
                effect,
                r["review_sources"]
            ])
        })
    }

    fn assignment_direct_binding(&self) -> Option<Value> {
        let r = &self.request;
        let e = &r["effect"];
        let spec = &e["input"];
        let route = if e["bypassed_manager"].is_string() {
            e["direct_format"] == DIRECT_REVIEW_FORMAT
                && e["manager_epoch"].is_i64()
                && e["vacancy_epoch"].is_null()
                && spec["override_manager"] == true
                && spec["override_source"] == r["turn"]
                && r["turn"].is_string()
        } else {
            e["vacancy_epoch"].is_i64()
                && e["bypassed_manager"].is_null()
                && spec["override_manager"].is_null()
                && spec["override_source"].is_null()
        };
        (route
            && self.item_review()
            && self.subject.is_none()
            && r["native"] != true
            && r["review_id"].is_string()
            && r["assignment_ref"].is_string()
            && r["assignment_revision"].is_i64()
            && r["operation_id"].is_string()
            && e["assignment_format"] == agent_channel::secretary::ASSIGNMENT_DIRECT_FORMAT
            && e["assignment_ref"] == r["assignment_ref"]
            && e["assignment_revision"] == r["assignment_revision"]
            && e["kind"] == "goal"
            && e["action"] == "create"
            && e["secretary_direct"] == true
            && e["target"]["instance"].is_string()
            && e["target"]["project"].is_string()
            && e["leader"].is_string()
            && e["appointment"].is_string()
            && e["inbound"].is_array()
            && e["assignee"].is_string() == spec["assignee_ref"].is_string()
            && spec["item"].is_i64()
            && spec["outcome"].is_string()
            && spec["dispatch"] == "execute"
            && spec["work_kind"].is_string()
            && spec["delivery"].is_string()
            && spec["after"].is_array())
        .then(|| {
            json!([
                r["id"],
                r["revision"],
                r["review_id"],
                r["operation_id"],
                r["original"],
                e
            ])
        })
    }

    fn direct_binding(&self) -> Option<Value> {
        let r = &self.request;
        let effect = &r["effect"];
        (self.plan()
            && self.item_review()
            && self.subject.is_none()
            && r["native"] != true
            && r["review_id"].is_string()
            && effect["secretary_direct"] == true
            && r["assignment_ref"].is_null()
            && effect["direct_format"] == DIRECT_REVIEW_FORMAT
            && effect["manager_epoch"].is_i64()
            && effect["bypassed_manager"].is_string()
            && effect["leader"].is_string()
            && effect["input"]["item"].is_number()
            && effect["input"]["outcome"].is_string()
            && effect["target"]["instance"].is_string())
        .then(|| json!([r["id"], r["revision"], r["review_id"], effect]))
    }

    fn seat_binding(&self) -> Option<Value> {
        let r = &self.request;
        if self.subject.is_some()
            || r["native"] == true
            || r["format"] != SEAT_FORMAT
            || !r["draft_ref"].is_string()
            || !r["draft_revision"].is_u64()
        {
            return None;
        }
        if self.plan() {
            if !self.item_review()
                || !r["review_id"].is_string()
                || !r["effect"]["people"].is_array()
            {
                return None;
            }
            if self.proposal() {
                return self.roster_binding();
            }
        } else if r["kind"] != "question"
            || !r["seat_ref"].is_string()
            || !r["field"].is_string()
            || (!items(&r["choices"]).is_empty() && r["list_version"].is_null())
        {
            return None;
        }
        Some(json!([
            r["id"],
            r["revision"],
            r["review_id"],
            r["draft_ref"],
            r["draft_revision"],
            r["seat_ref"],
            r["field"],
            r["list_version"]
        ]))
    }

    fn plan(&self) -> bool {
        self.request["kind"] == "plan"
    }
    fn item_review(&self) -> bool {
        self.plan() && self.request["dispatch_protocol"] == 2
    }
    fn fixed_review(&self) -> bool {
        self.item_review() && self.request["reviewed_operation"] != true
    }
    fn executing(&self) -> bool {
        self.request["state"] == "executing"
    }
    fn permission(&self) -> bool {
        self.request["kind"] == "permission"
    }
    fn custom_allowed(&self) -> bool {
        !self.fixed_review()
            && !self.proposal()
            && !self.project_review()
            && !self.executing()
            && !self.permission()
            && (self.request["format"] != SEAT_FORMAT
                || self.plan()
                || items(&self.request["choices"]).is_empty())
            && self.request["allow_text"] != false
    }
    fn multiple(&self) -> bool {
        self.request["format"] != SEAT_FORMAT && self.request["multiple"] == true
    }

    fn options(&self) -> Vec<String> {
        if self.plan() {
            if self.proposal() && !self.executing() {
                return self.roster_options();
            }
            if self.project_review() && !self.executing() {
                let mut options = match self.request["effect"]["board_mode"].as_str() {
                    Some("optional") => vec![
                        tr("Create only", "仅建项").into(),
                        tr("Create and enable this board", "建项并启用该项目看板").into(),
                    ],
                    Some("included") => {
                        vec![tr("Create with included board", "建项（已含看板）").into()]
                    }
                    _ => Vec::new(),
                };
                options.push(tr("Decline", "拒绝").into());
                return options;
            }
            let approval = if self.request["effect"]["share_project"] == true {
                tr(
                    "Approve and share this text with the project",
                    "批准本版并将所列内容共享到项目",
                )
            } else {
                tr("Approve this revision only", "仅批准本版")
            };
            if self.fixed_review() && !self.executing() {
                return vec![approval.into(), tr("Decline", "拒绝").into()];
            }
            if self.executing() && self.request["decision"]["decision"] == "manager_advice" {
                return vec![
                    tr("Continue in background", "继续在后台咨询").into(),
                    tr("Stop consultation", "中断咨询").into(),
                ];
            }
            if self.executing() {
                return vec![
                    tr("Resume remaining steps", "续办未完成部分").into(),
                    tr("Stop remaining steps", "停止后续步骤").into(),
                ];
            }
            return vec![
                approval.into(),
                tr("Revise", "修改方案").into(),
                tr("Decline", "拒绝").into(),
            ];
        }
        if self.permission() {
            let mut options = vec![tr("Allow once", "允许一次").to_owned()];
            if self.request["session_allowed"] == true {
                options.push(
                    tr(
                        "Same scope this session · 15 min",
                        "本会话同范围允许 · 15 分钟",
                    )
                    .into(),
                );
            }
            let deny = if self.request["tool"] == "chat_lookup" {
                tr("Deny this scope for this session", "本会话拒绝同范围读取")
            } else {
                tr("Deny", "拒绝")
            };
            options.push(deny.into());
            options
        } else {
            let mut options: Vec<_> = items(&self.request["choices"])
                .iter()
                .map(|s| view::visible(text(s)))
                .collect();
            if self.custom_allowed() {
                options.push(tr("Enter my own answer", "自填答案").into());
            }
            options
        }
    }

    fn send(&self, choice: &str) -> (Op, String) {
        let mut req = json!({"action":"personal.decide","id":self.request["id"],"revision":self.request["revision"],"decision":choice});
        if (choice == "approve" && (self.request["envelope"].is_object() || self.item_review()))
            || (choice == "edit" && self.item_review())
        {
            req["review_id"] = self.request["review_id"].clone();
        }
        if choice == "approve"
            && self.presented.is_some()
            && self.presented == self.assignment_direct_binding()
        {
            req["presented_format"] = json!(agent_channel::secretary::ASSIGNMENT_DIRECT_FORMAT);
        }
        if choice == "approve"
            && self.presented.is_some()
            && self.presented == self.direct_binding()
        {
            req["presented_format"] = json!(DIRECT_REVIEW_FORMAT);
        }
        if choice == "approve"
            && self.presented.is_some()
            && self.presented == self.supplement_binding()
        {
            req["presented_format"] = json!(agent_channel::secretary::SUPPLEMENT_REVIEW_FORMAT);
        }
        if choice == "approve"
            && self.presented.is_some()
            && self.presented == self.assignment_binding()
        {
            req["presented_format"] = json!(agent_channel::secretary::ASSIGNMENT_REVIEW_FORMAT);
        }
        if choice == "approve"
            && self.presented.is_some()
            && self.presented == self.project_binding()
        {
            req["presented_format"] = json!(agent_channel::secretary::ASSIGNMENT_PROJECT_FORMAT);
            if self.request["effect"]["board_mode"] == "optional" {
                if self.executing() {
                    req["enable_board"] = self.request["decision"]["enable_board"].clone();
                } else if let Some(index @ (0 | 1)) = self.selection {
                    req["enable_board"] = json!(index == 1);
                }
            }
        }
        if choice == "approve" && self.request["effect"]["share_project"] == true {
            req["share_project"] = json!(true);
        }
        if choice == "edit" && !self.proposal() {
            req["text"] = json!(self.custom.as_ref().map(|e| e.text.trim()))
        }
        if choice == "answer" {
            req["choices"] = json!(self.picked.iter().map(|i| i + 1).collect::<Vec<_>>());
            if let Some(editor) = &self.custom {
                req["text"] = json!(editor.text.trim())
            }
        }
        if matches!(choice, "approve" | "edit" | "answer")
            && self.presented.is_some()
            && self.presented == self.seat_binding()
        {
            req["presented_format"] = json!(SEAT_FORMAT);
            if self.proposal() {
                self.roster_decision(&mut req);
            }
            if choice == "answer" {
                req["seat_ref"] = self.request["seat_ref"].clone();
                req["field"] = self.request["field"].clone();
                if self.custom.is_some() {
                    req.as_object_mut().unwrap().remove("choices");
                } else {
                    req["list_version"] = self.request["list_version"].clone();
                }
            }
        }
        if let Some(subject) = self.subject {
            if subject == Subject::ReviewedOrder {
                req["review"] = self.request["review"].clone();
                req["recipient"] = self.request["recipient"].clone();
            }
            return (Op::Respond(subject), req.to_string());
        }
        (Op::Personal(personal::Operation::Decide), req.to_string())
    }

    pub fn paste(&mut self, value: &str) {
        if let Some(editor) = &mut self.custom {
            if self.subject.is_none() {
                self.transfer = Transfer::Pasted;
            }
            editor.insert(value)
        }
    }

    pub fn activate(&mut self, target: pointer::Target) -> Option<(Op, String)> {
        use pointer::Target;
        match target {
            Target::Choice(index) if self.custom.is_none() && index < self.options().len() => {
                self.selection = Some(index);
                if self.multiple() {
                    self.toggle()
                }
                if self.plan()
                    && !self.fixed_review()
                    && !self.proposal()
                    && !self.project_review()
                    && !self.executing()
                    && index == 1
                    || !self.plan()
                        && self.custom_allowed()
                        && index == items(&self.request["choices"]).len()
                {
                    self.custom = Some(Editor::default())
                }
                None
            }
            Target::Submit => self.commit_choice(),
            Target::Later if self.custom.is_some() => {
                self.back_to_edit();
                None
            }
            Target::Later => Some(self.send("defer")),
            Target::Cancel => Some(self.send("cancel")),
            _ => None,
        }
    }

    fn back_to_edit(&mut self) {
        if self.transfer == Transfer::Review {
            self.transfer = Transfer::Pasted;
        } else {
            self.custom = None;
            self.transfer = Transfer::Typed;
        }
    }

    fn commit_choice(&mut self) -> Option<(Op, String)> {
        if let Some(e) = &self.custom {
            if self.transfer == Transfer::Pasted {
                self.transfer = Transfer::Review;
                self.scroll = 0;
                return None;
            }
            return (!e.text.trim().is_empty())
                .then(|| self.send(if self.plan() { "edit" } else { "answer" }));
        }
        let index = self.selection?;
        if self.proposal() && !self.executing() {
            return self.select_seat(index);
        }
        let len = self.options().len();
        if self.plan() {
            if self.project_review() && !self.executing() {
                if index >= len {
                    return None;
                }
                if index + 1 == len {
                    return Some(self.send("deny"));
                }
                return (self.presented.is_some() && self.presented == self.project_binding())
                    .then(|| self.send("approve"));
            }
            if index == 0
                && self.executing()
                && self.request["decision"]["decision"] == "manager_advice"
            {
                return Some(self.send("defer"));
            }
            if index == 0 {
                return Some(self.send("approve"));
            }
            if self.executing() {
                return Some(self.send("cancel"));
            }
            if index == 1 && !self.fixed_review() {
                self.custom = Some(Editor::default());
                return None;
            }
            return Some(self.send("deny"));
        }
        if self.permission() {
            return Some(self.send(if index == 0 {
                "once"
            } else if index + 1 == len {
                "deny"
            } else {
                "session"
            }));
        }
        if self.custom_allowed() && index + 1 == len {
            self.custom = Some(Editor::default());
            return None;
        }
        if self.picked.is_empty() {
            if self.multiple() {
                return None;
            }
            self.picked.insert(index);
        }
        Some(self.send("answer"))
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if let Some(e) = &mut self.custom {
            match key.code {
                Esc => self.back_to_edit(),
                Enter => return self.commit_choice(),
                PageUp if self.transfer == Transfer::Review => {
                    self.scroll = self.scroll.saturating_sub(2)
                }
                PageDown if self.transfer == Transfer::Review => {
                    self.scroll = self.scroll.saturating_add(2)
                }
                _ if self.transfer == Transfer::Review => {}
                code if !key.modifiers.contains(KeyModifiers::CONTROL) => e.edit(code),
                _ => {}
            }
            return None;
        }
        let options = self.options();
        let len = options.len();
        match key.code {
            Esc => return Some(self.send("defer")),
            Char('x' | 'X') if self.subject.is_none() => return Some(self.send("cancel")),
            Char('n' | 'N')
                if self.permission()
                    || self.plan() && !self.executing()
                    || self.request["manager_question"] == "manager_clarification_v1" =>
            {
                return Some(self.send("deny"))
            }
            PageUp => self.scroll = self.scroll.saturating_sub(2),
            PageDown => self.scroll = self.scroll.saturating_add(2),
            Home => self.scroll = 0,
            End => self.scroll = u16::MAX,
            Up | Left => self.selection = Some(self.selection.unwrap_or(len).saturating_sub(1)),
            Down | Right | Tab => {
                self.selection = Some(self.selection.map_or(0, |i| (i + 1) % len.max(1)))
            }
            Char('e' | 'E') if self.custom_allowed() => self.custom = Some(Editor::default()),
            Char(c @ '1'..='9') if c as usize - '0' as usize <= len => {
                self.selection = Some(c as usize - '1' as usize);
                if self.multiple() {
                    self.toggle()
                }
            }
            Char(' ') if self.multiple() => self.toggle(),
            Enter => return self.commit_choice(),
            _ => {}
        }
        None
    }

    fn toggle(&mut self) {
        if let Some(i) = self
            .selection
            .filter(|&n| n < items(&self.request["choices"]).len())
        {
            if !self.picked.insert(i) {
                self.picked.remove(&i);
            }
        }
    }

    pub fn draw(&mut self, f: &mut Frame, pointer: &pointer::Pointer) {
        let prior = self.presented.take();
        let screen = f.area();
        if screen.width < 32 || screen.height < 12 {
            return;
        }
        let width = (screen.width - 2).min(88);
        let height = (screen.height - 2).min(if self.plan() { 42 } else { 24 });
        self.area = Rect::new(
            (screen.width - width) / 2,
            (screen.height - height) / 2,
            width,
            height,
        );
        let r = &self.request;
        let caption = if r["native"] == true && self.permission() {
            tr("Host permission", "宿主许可")
        } else if r["native"] == true {
            tr("Host question", "宿主提问")
        } else if self.plan() {
            tr("Review plan", "方案核对")
        } else if self.permission() {
            tr("Read permission", "读取许可")
        } else {
            tr("Question", "提问")
        };
        let title = format!(
            " {caption} · {} #{} · v{} ",
            view::visible(text(&r["name"])),
            text(&r["requester"]["id"]),
            r["revision"]
        );
        let border = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(title.bold())
            .border_style(Style::new().fg(ACCENT))
            .bg(INK)
            .fg(ratatui::style::Color::White);
        let inner = border.inner(self.area);
        f.render_widget(Clear, self.area);
        f.render_widget(border, self.area);
        if self.proposal() && (prior.is_none() || prior != self.roster_binding()) {
            self.execution = ExecutionChoice::default();
            self.picked.clear();
        }
        let choices = self.options();
        let n = if self.transfer == Transfer::Review {
            0
        } else if self.custom.is_some() {
            2
        } else {
            (choices.len() as u16)
                .min(inner.height.saturating_sub(4))
                .min(9)
        };
        let [content, options, hint, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(n),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        pointer.add(self.area, pointer::Target::Question);
        self.choices = options;
        self.footer = footer;
        let follow_up = tr("Reply to continue this conversation", "提交后继续本次对话");
        let body = if self.transfer == Transfer::Review {
            let msg = self
                .custom
                .as_ref()
                .map(|e| e.text.trim())
                .unwrap_or_default();
            format!("{} / {}\n{}\n\n{}",
                view::visible(text(&r["model"]["harness"])),
                view::visible(r["model"]["model"].as_str().unwrap_or(tr("host default", "宿主默认模型"))),
                tr("The text below goes to the model. Remove local paths or credentials before sending. Esc to edit.",
                   "以下原话将发送给模型。请先移除本机路径或凭据，Esc 返回编辑。"),
                view::visible(msg))
        } else if let Some(subject) = self.subject {
            format!(
                "{}\n{}",
                view::visible(text(&r["question"])),
                subject.impact()
            )
        } else if r["native"] == true {
            format!(
                "{} · {}\n{}\n{} {}",
                text(&r["model"]["harness"]),
                tr("This live session only", "仅当前在线会话"),
                view::visible(text(&r["question"])),
                if self.permission() {
                    tr(
                        "One call only. No standing permission.",
                        "只限本次调用，不授予长期权限。",
                    )
                } else {
                    tr("An answer grants no authority.", "回答不代表授权。")
                },
                tr(
                    "Expires on timeout or disconnect. No new model turn.",
                    "超时或宿主退出后失效，不另开模型会话。"
                )
            )
        } else if r["manager_question"] == "manager_clarification_v1" {
            format!("{} · {} #{} · {} {}\n{} {} v{} · {} {}\n{}\n{}",
                view::visible(text(&r["project"])),tr("Manager","总经理"),text(&r["manager"]),
                tr("Term","任期"),r["manager_epoch"],tr("Assignment","交办"),text(&r["assignment_ref"]),
                r["assignment_revision"],tr("Proposal","提案"),r["proposal_revision"],view::visible(text(&r["question"])),
                tr("Reply to the manager only. No approvals. Change hard constraints from Home. N decline, X cancel.",
                   "仅答复总经理，不授权。需变更硬约束请从首页说明。N 拒绝，X 取消。"))
        } else if self.plan() {
            plans::review(r)
        } else if self.permission() {
            format!(
                "{}  {}\n{} · {} · {}\n{follow_up}",
                view::visible(text(&r["resource"]["project"])),
                read_scope(r),
                text(&r["tool"]),
                text(&r["model"]["harness"]),
                r["model"]["model"]
                    .as_str()
                    .unwrap_or(tr("default", "默认")),
            )
        } else {
            format!(
                "{} · {}\n{}\n{follow_up} · {}",
                category_label(r),
                unified_state_label(r["unified_state"].as_str().unwrap_or("pending")),
                view::visible(text(&r["question"])),
                tr("An answer grants no authority.", "回答不代表授权。")
            )
        };
        let binding = self
            .seat_binding()
            .or_else(|| self.assignment_direct_binding())
            .or_else(|| self.direct_binding())
            .or_else(|| self.supplement_binding())
            .or_else(|| self.assignment_binding())
            .or_else(|| self.project_binding());
        let body = if self.transfer == Transfer::Review {
            body
        } else if binding.is_some() && !self.plan() {
            let mut summary = format!(
                "{} · {} · {} {}",
                view::visible(
                    r["seat_name"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| text(&r["seat_ref"]))
                ),
                view::visible(text(&r["field"])),
                tr("Remaining", "剩余缺项"),
                r["remaining"]
            );
            if !r["list_version"].is_null() {
                summary.push_str(&format!(
                    " · {} {}",
                    tr("Options", "选项版本"),
                    view::visible(&r["list_version"].to_string())
                ));
            }
            format!("{summary}\n{body}")
        } else if !r["format"].is_null() && binding.is_none() && r["draft_ref"].is_string() {
            format!(
                "{}\n{body}",
                tr("Upgrade to review this version", "请升级客户端核对本版")
            )
        } else {
            body
        };
        let roster = items(&r["staffing_people"]);
        let body = if !roster.is_empty() && self.transfer != Transfer::Review {
            format!("{body}\n{}", plans::picker_roster(roster))
        } else {
            body
        };
        let paragraph = Paragraph::new(body).wrap(Wrap { trim: false });
        let max = paragraph
            .line_count(content.width)
            .saturating_sub(content.height as usize)
            .min(u16::MAX as usize) as u16;
        self.scroll = self.scroll.min(max);
        f.render_widget(paragraph.scroll((self.scroll, 0)), content);
        let can_review = !self.proposal()
            || r["effect"]["proposal"].get("execution").is_none()
            || (content.width >= 44 && content.height >= 4 && options.height > 0);
        if can_review
            && content.width > 0
            && content.height > 0
            && (self.transfer != Transfer::Review || prior == binding)
        {
            self.presented = binding;
        }
        if let Some(editor) = &self.custom {
            f.render_widget(
                Paragraph::new(format!(
                    "{} › {}",
                    if self.plan() {
                        tr("Change", "修改")
                    } else {
                        tr("Answer", "自填")
                    },
                    view::visible(&editor.text)
                ))
                .fg(ACCENT)
                .wrap(Wrap { trim: false }),
                options,
            );
        } else {
            let rows = choices.iter().enumerate().map(|(i, choice)| {
                let mark = if self.multiple() {
                    if self.picked.contains(&i) {
                        "[✓] "
                    } else {
                        "[ ] "
                    }
                } else if self.selection == Some(i) {
                    "✓ "
                } else {
                    ""
                };
                let recommended = if r["recommended"] == i + 1 {
                    tr("★ ", "推荐 ")
                } else {
                    ""
                };
                ListItem::new(format!("{}  {mark}{recommended}{choice}", i + 1))
            });
            let mut state = ListState::default().with_selected(self.selection);
            f.render_stateful_widget(
                List::new(rows).highlight_style(Style::new().fg(INK).bg(ACCENT).bold()),
                options,
                &mut state,
            );
            self.offset = state.offset();
            for (pos, index) in (state.offset()..choices.len())
                .take(options.height as usize)
                .enumerate()
            {
                pointer.add(
                    Rect::new(options.x, options.y + pos as u16, options.width, 1),
                    pointer::Target::Choice(index),
                );
            }
        }
        let tip = if max > 0 {
            tr("PgUp/PgDn · Scroll", "PgUp/PgDn 滚动详情")
        } else if self.multiple() {
            tr("Space / number · Select several", "空格或数字选择多项")
        } else {
            tr("↑↓ / number · Select", "方向键或数字选择")
        };
        f.render_widget(Line::from(tip).fg(MUTED), hint);
        let (confirm, later, cancel) = if self.custom.is_some() {
            (
                if self.transfer == Transfer::Pasted {
                    tr("Enter Preview", "Enter 预览")
                } else {
                    tr("Enter Send", "Enter 提交")
                },
                tr("Esc Back", "Esc 返回"),
                "",
            )
        } else if footer.width < 34 {
            (tr("OK", "确定"), tr("Later", "稍后"), tr("Cancel", "取消"))
        } else {
            (
                tr("Enter OK", "Enter 确定"),
                tr("Esc Later", "Esc 稍后"),
                tr("X Cancel", "X 取消"),
            )
        };
        let cancel = if self.subject.is_some() { "" } else { cancel };
        let label = format!("{confirm}   {later}   {cancel}");
        pointer.button(footer, &label, confirm, pointer::Target::Submit);
        pointer.button(footer, &label, later, pointer::Target::Later);
        if !cancel.is_empty() {
            pointer.button(footer, &label, cancel, pointer::Target::Cancel)
        }
        f.render_widget(Line::from(label).fg(GOLD), footer);
    }
}

#[test]
fn show_only_current_decision_details_and_the_original_run() {
    let mut receipt = json!({"status":"current","kind":"root_reconcile","object":"original-24",
        "order_id":"WO-1","revision":2,"project":"alpha"});
    assert!(order_update(&receipt).contains("original-24"));
    receipt["kind"] = json!("root_scope");
    receipt["scope_change"] = json!({"previous_count":1,"requested_count":3,"extends_goal":true});
    let scope = order_update(&receipt);
    assert!(
        scope.contains("1 → 3") && scope.contains(tr("Extends the goal scope", "超出原目标范围"))
    );
    receipt["kind"] = json!("root_question");
    receipt["options"] = json!({"multiple":true,"choices":["A","B"],"recommended":2});
    let choices = order_update(&receipt);
    assert!(choices.contains("/answer"));
    assert!(choices.contains(tr("Multiple selections allowed", "可多选")));
    assert!(choices.contains(tr("2. B · Recommended", "2. B · 建议")));
    receipt["status"] = json!("superseded");
    assert!(!order_update(&receipt).contains("2. B"));
    assert!(!order_update(&receipt).contains("/answer"));
    receipt["status"] = json!("unavailable");
    assert!(!order_update(&receipt).contains("alpha"));
    assert!(!order_update(&receipt).contains("/answer"));
}

#[test]
fn governance_permission_discloses_one_read_and_exact_knowledge_scope() {
    let mut req = json!({"resource":{"view":"project_knowledge"},"max_items":6,
        "session_allowed":false,"read_filters":{"relation":"R-link","object_id":"K-id","query":"gate"}});
    let export = read_scope(&req);
    for part in ["6", "R-link", "K-id", "gate"] {
        assert!(export.contains(part));
    }
    assert!(!export.contains("/revoke"));
    assert!(!export.contains("24"));
    req["read_filters"] = json!({"object_id":"K-id"});
    let history = read_scope(&req);
    assert!(history.contains("drafts") || history.contains("草稿"));
    req["read_filters"] = json!({"knowledge_state":"PENDING"});
    assert!(read_scope(&req).contains("PENDING"));
    req["read_filters"] = json!({});
    assert!(read_scope(&req).contains("ACTIVE"));
}

#[test]
fn dispatch_v2_console_returns_only_the_presented_review_id() {
    let mut panel = Panel::new(
        json!({"id":"Q","kind":"plan","dispatch_protocol":2,"revision":3,"review_id":"V"}),
    );
    assert!(!panel.custom_allowed());
    panel.selection = Some(0);
    let (_, raw) = panel.commit_choice().unwrap();
    let decision: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        decision,
        json!({"action":"personal.decide","id":"Q","revision":3,"decision":"approve","review_id":"V"})
    );
    panel.activate(pointer::Target::Choice(1));
    let (_, raw) = panel.commit_choice().unwrap();
    let decision: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(decision["decision"], "deny");
    assert!(decision.get("review_id").is_none());
    panel.request["reviewed_operation"] = json!(true);
    assert!(panel.custom_allowed());
    panel.activate(pointer::Target::Choice(1));
    assert!(panel.custom.is_some());
    let (_, raw) = panel.send("edit");
    let edited: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(edited["decision"], "edit");
    assert_eq!(edited["review_id"], "V");
}

#[test]
fn pasted_personal_decisions_require_preview_and_keep_the_edit_on_escape() {
    for kind in ["plan", "question"] {
        let mut p = Panel::new(json!({"kind":kind,"id":"r","revision":2}));
        let k = |code| KeyEvent::from(code);
        p.key(k(KeyCode::Char('e')));
        p.paste("/api/v1/path");
        assert!(p.key(k(KeyCode::Enter)).is_none());
        assert!(p.key(k(KeyCode::Esc)).is_none());
        assert_eq!(p.custom.as_ref().unwrap().text, "/api/v1/path");
        assert!(p.activate(pointer::Target::Submit).is_none());
        let (_, payload) = p.activate(pointer::Target::Submit).unwrap();
        let data: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(data["text"], "/api/v1/path");
    }
}

#[test]
fn project_publication_is_separately_labeled_and_only_an_approval_may_share() {
    for version in [1, 2] {
        let p = Panel::new(
            json!({"kind":"plan","id":"q","revision":1,"dispatch_protocol":version,
            "effect":{"share_project":true}}),
        );
        assert_eq!(
            p.options()[0],
            tr(
                "Approve and share this text with the project",
                "批准本版并将所列内容共享到项目"
            )
        );
        for decision in ["approve", "edit", "answer", "deny"] {
            let data: Value = serde_json::from_str(&p.send(decision).1).unwrap();
            assert_eq!(data["share_project"] == true, decision == "approve");
        }
    }
}

#[test]
fn active_item_offers_resume_and_stop_instead_of_a_second_decision() {
    let mut p = Panel::new(json!({"kind":"plan","state":"executing","dispatch_protocol":2}));
    assert_eq!(
        p.options(),
        [
            tr("Resume remaining steps", "续办未完成部分"),
            tr("Stop remaining steps", "停止后续步骤")
        ]
    );
    p.selection = Some(1);
    let (_, data) = p.commit_choice().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap()["decision"],
        "cancel"
    );
}

#[cfg(test)]
#[test]
fn seat_format_acknowledges_only_a_drawn_card_and_current_option_list() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(88, 32)).unwrap();
    let decision = |p: &Panel, kind: &str| serde_json::from_str::<Value>(&p.send(kind).1).unwrap();
    let mut panel = Panel::new(
        json!({"id":"P","kind":"plan","dispatch_protocol":2,"revision":3,"review_id":"V",
        "reviewed_operation":true,"format":SEAT_FORMAT,"draft_ref":"D","draft_revision":4,
        "effect":{"people":[],"seat_changes":[{"seat_ref":"S","name":"N","field":"model","op":"set","before":"M1","after":"M2"}]}}),
    );
    assert!(decision(&panel, "approve")["presented_format"].is_null());
    assert!(plans::review(&panel.request).contains("M1 → M2"));
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    for kind in ["approve", "edit"] {
        let sent = decision(&panel, kind);
        assert_eq!(sent["presented_format"], SEAT_FORMAT);
        assert_eq!(sent["review_id"], "V");
    }
    panel.request["format"] = json!("unknown");
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert!(decision(&panel, "approve")["presented_format"].is_null());
    let mut question = Panel::new(
        json!({"id":"Q","revision":3,"kind":"question","format":SEAT_FORMAT,"draft_ref":"D","draft_revision":4,
        "seat_ref":"S","seat_name":"N","field":"model","remaining":1,"list_version":"L","choices":["A","B"]}),
    );
    terminal
        .draw(|frame| question.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    question.selection = Some(1);
    let sent: Value = serde_json::from_str(&question.commit_choice().unwrap().1).unwrap();
    assert_eq!(
        sent,
        json!({"action":"personal.decide","decision":"answer","id":"Q","revision":3,"presented_format":SEAT_FORMAT,
        "seat_ref":"S","field":"model","list_version":"L","choices":[2]})
    );
    question.request["list_version"] = json!("other");
    assert!(decision(&question, "answer")["presented_format"].is_null());
    question.request["choices"] = json!([]);
    question.request["list_version"] = Value::Null;
    question.custom = Some(Editor::default());
    question.custom.as_mut().unwrap().insert("X");
    terminal
        .draw(|frame| question.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    let sent = decision(&question, "answer");
    assert_eq!(sent["text"], "X");
    assert!(sent.get("choices").is_none() && sent.get("list_version").is_none());
    let mut small = Terminal::new(TestBackend::new(31, 11)).unwrap();
    small
        .draw(|frame| question.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert!(decision(&question, "answer")["presented_format"].is_null());
}

#[test]
fn staffing_picker_shows_assignments_before_the_first_selection() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut panel = Panel::new(
        json!({"kind":"question","tool":"chat_staffing","question":"Q","choices":["AGY","Pi"],
        "staffing_people":[{"name":"Lin","role":"leader","position":"P1","create":true},
                           {"name":"Sam","role":"member","position":"P2","create":true}]}),
    );
    terminal
        .draw(|f| panel.draw(f, &pointer::Pointer::default()))
        .unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    for label in [
        "Lin",
        "Sam",
        "P1",
        "P2",
        "AGY",
        tr("Leader", "负责人"),
        tr("Member", "成员"),
        tr("Shared settings", "共用本次选择"),
    ] {
        assert!(screen.contains(label), "{label} {screen}");
    }
    assert!(panel.selection.is_none());
}

#[test]
fn staffing_effort_question_precedes_scrollable_roster() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let people = (0..16)
        .map(|i| json!({"name":format!("Hire{i:02}"),"role":"member","create":true}))
        .collect::<Vec<_>>();
    let mut panel = Panel::new(json!({"kind":"question","tool":"chat_staffing",
        "question":"Choose effort · 选择推理强度 · fixture-model · codex · work",
        "choices":["low","high"],"staffing_people":people}));
    let mut draw = |panel: &mut Panel| {
        terminal
            .draw(|f| panel.draw(f, &pointer::Pointer::default()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    let screen = draw(&mut panel);
    assert!(screen.find("fixture-model").unwrap() < screen.find("Hire00").unwrap());
    assert!(!screen.contains("Hire15"));
    panel.scroll = u16::MAX;
    assert!(draw(&mut panel).contains("Hire15"));
}

#[cfg(test)]
#[test]
fn secretary_direct_format_binds_displayed_manager_term_and_effect() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(96, 36)).unwrap();
    let mut panel = Panel::new(
        json!({"kind":"plan","id":"q","dispatch_protocol":2,"revision":1,"review_id":"v",
        "effect":{"kind":"goal","action":"create","secretary_direct":true,"direct_format":DIRECT_REVIEW_FORMAT,
        "bypassed_manager":"8390","manager_epoch":18,"leader":"8391","target":{"project":"a","instance":"p"},
        "input":{"item":1,"outcome":"x","dispatch":"execute"}}}),
    );
    let sent = |p: &Panel| serde_json::from_str::<Value>(&p.send("approve").1).unwrap();
    assert!(sent(&panel)["presented_format"].is_null());
    assert!(plans::review(&panel.request)
        .lines()
        .next()
        .unwrap()
        .contains("8390"));
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert_eq!(sent(&panel)["presented_format"], DIRECT_REVIEW_FORMAT);
    panel.request["effect"]["manager_epoch"] = json!(19);
    assert!(sent(&panel)["presented_format"].is_null());
}

#[cfg(test)]
#[test]
fn assignment_review_requires_the_displayed_recipient_and_revision() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(96, 36)).unwrap();
    let mut panel = Panel::new(
        json!({"kind":"plan","id":"q","dispatch_protocol":2,"revision":1,"review_id":"v",
        "assignment_ref":"a","assignment_revision":2,
        "effect":{"kind":"goal","action":"create","assignment_format":agent_channel::secretary::ASSIGNMENT_REVIEW_FORMAT,
        "dispatcher":"8390","manager_epoch":18,"manager_state":"reserved","leader":"8391","assignee":"8392","assignment_ref":"a",
        "assignment_revision":2,"target":{"project":"a","instance":"p"},
        "input":{"item":1,"outcome":"x","dispatch":"execute"}}}),
    );
    let sent = |p: &Panel| serde_json::from_str::<Value>(&p.send("approve").1).unwrap();
    assert!(sent(&panel)["presented_format"].is_null());
    let review = plans::review(&panel.request);
    let heading = review.lines().next().unwrap();
    assert!(heading.contains("8392") && heading.contains("8390"));
    assert!(heading.contains(tr("Send to manager for decision", "转交总经理决定")));
    let mut after = panel.request.clone();
    after["effect"]["manager_state"] = json!("completed");
    assert!(plans::review(&after).starts_with(tr("Manager requested review", "总经理提请复核")));
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert_eq!(
        sent(&panel)["presented_format"],
        agent_channel::secretary::ASSIGNMENT_REVIEW_FORMAT
    );
    panel.request["review_sources"] = json!([{"view":"reports"}]);
    assert!(sent(&panel)["presented_format"].is_null());
    panel
        .request
        .as_object_mut()
        .unwrap()
        .remove("review_sources");
    panel.request["effect"]["assignee"] = json!("8393");
    assert!(sent(&panel)["presented_format"].is_null());
    panel.request["effect"]["assignment_revision"] = json!(3);
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert!(sent(&panel)["presented_format"].is_null());
}

#[cfg(test)]
#[test]
fn assignment_creation_draws_and_commits_distinct_board_choices() {
    use ratatui::{backend::TestBackend, Terminal};
    for included in [false, true] {
        let mut terminal = Terminal::new(TestBackend::new(106, 38)).unwrap();
        let mut panel = Panel::new(
            json!({"kind":"plan","id":"w","dispatch_protocol":2,"reviewed_operation":true,"revision":1,"review_id":"v",
            "assignment_ref":"receipt-765","assignment_revision":4,"tool":"chat_project",
            "effect":{"kind":"project","action":"create","project":"cloud","assignment_ref":"receipt-765","assignment_revision":4,
                "workspace_mode":if included {"managed_snapshot"}else{"managed_empty"},
                "board_mode":if included {"included"}else{"optional"},
                "project_format":agent_channel::secretary::ASSIGNMENT_PROJECT_FORMAT,
                "assignment_goal":"milestone-11","assignment_limits":{"restrictions":"scope-12"},"assignment_intent":"staff",
                "manager":"8921","manager_epoch":23}}),
        );
        assert!(panel.selection.is_none());
        assert_eq!(panel.options().len(), if included { 2 } else { 3 });
        assert!(!panel.custom_allowed());
        assert!(panel.commit_choice().is_none());
        panel.activate(pointer::Target::Choice(0));
        assert!(panel.commit_choice().is_none());
        terminal
            .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(
            !screen.contains(tr("Dispatch assignment", "交办派发")),
            "{screen}"
        );
        assert!(!screen.contains(tr("Recipient", "经办人")), "{screen}");
        for shown in [
            "receipt-765",
            "milestone-11",
            "scope-12",
            "8921",
            "cloud",
            tr("Team planning", "团队规划"),
        ] {
            assert!(screen.contains(shown), "{screen}");
        }
        for i in 0..panel.options().len() {
            panel.activate(pointer::Target::Choice(i));
            assert!(panel.custom.is_none());
            let req: Value = serde_json::from_str(&panel.commit_choice().unwrap().1).unwrap();
            if i + 1 == panel.options().len() {
                assert_eq!(req["decision"], "deny");
            } else {
                assert_eq!(req["decision"], "approve");
                assert_eq!(
                    req["presented_format"],
                    agent_channel::secretary::ASSIGNMENT_PROJECT_FORMAT
                );
                if included {
                    assert!(req.get("enable_board").is_none());
                } else {
                    assert_eq!(req["enable_board"], i == 1);
                }
            }
        }
        panel.activate(pointer::Target::Choice(0));
        panel.request["effect"]["project"] = json!("another");
        assert!(panel.commit_choice().is_none());
    }
}

#[cfg(test)]
#[test]
fn assignment_questions_display_manager_and_bind_all_decisions() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(102, 34)).unwrap();
    let mut panel = Panel::new(
        json!({"id":"q-67","kind":"question","tool":"manager_submit","revision":7,
        "manager_question":"manager_clarification_v1","manager":"8921","manager_epoch":22,"project":"delta",
        "assignment_ref":"rcpt-718","assignment_revision":3,"proposal_revision":7,"question":"qq-72",
        "choices":["opt-1","opt-2"],"allow_text":true}),
    );
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    for feature in [
        "8921",
        "delta",
        "rcpt-718",
        "qq-72",
        "v3",
        tr("Proposal", "提案"),
        tr("No approvals", "不授权"),
    ] {
        assert!(screen.contains(feature), "{screen}");
    }
    for (key, action) in [('n', "deny"), ('x', "cancel")] {
        let (_, raw) = panel.key(KeyEvent::from(KeyCode::Char(key))).unwrap();
        let req: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(req["decision"], action);
        assert_eq!(req["revision"], 7);
        assert_eq!(req["id"], "q-67");
    }
    panel.activate(pointer::Target::Choice(1));
    let req: Value = serde_json::from_str(&panel.commit_choice().unwrap().1).unwrap();
    assert_eq!(req["decision"], "answer");
    assert_eq!(req["choices"], json!([2]));
}

#[cfg(test)]
#[test]
fn assignment_supplement_requires_the_entire_displayed_effect() {
    use agent_channel::secretary::SUPPLEMENT_REVIEW_FORMAT as FORMAT;
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(100, 36)).unwrap();
    let mut panel = Panel::new(
        json!({"kind":"plan","id":"q","dispatch_protocol":2,"revision":1,"review_id":"v",
        "assignment_ref":"a","assignment_revision":2,"operation_id":"o","original":"human",
        "effect":{"kind":"execution_review","assignment_format":FORMAT,"assignment_ref":"a","assignment_revision":2,
        "operation_id":"o","project":"alpha","project_ref":"uid","goal":"opaque","manager":"8911","leader":"8922",
        "manager_epoch":7,"appointment":"term","staffing_operation":"hire","staffing_review":"checked",
        "draft_revision":2,"receipt_digest":"d","limits":{"work_kind":"read_only"},"inbound":["."],"prior":"defer"}}),
    );
    let sent = |p: &Panel| serde_json::from_str::<Value>(&p.send("approve").1).unwrap();
    assert!(sent(&panel)["presented_format"].is_null());
    let message = plans::review(&panel.request);
    for label in [
        "human",
        "8911",
        "8922",
        "opaque",
        "uid",
        "term",
        "hire",
        "checked",
        "read_only",
    ] {
        assert!(message.contains(label), "{message}");
    }
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert_eq!(sent(&panel)["presented_format"], FORMAT);
    panel.request["effect"]["appointment"] = json!("drift");
    assert!(sent(&panel)["presented_format"].is_null());
    panel.request["effect"]["inbound"] = Value::Null;
    terminal
        .draw(|frame| panel.draw(frame, &pointer::Pointer::default()))
        .unwrap();
    assert!(sent(&panel)["presented_format"].is_null());
}

#[cfg(test)]
#[test]
fn assignment_direct_requires_displayed_route_recipient_dependencies_and_revision() {
    use agent_channel::secretary::ASSIGNMENT_DIRECT_FORMAT as FORMAT;
    use ratatui::{backend::TestBackend, Terminal};
    for occupied in [true, false] {
        let mut terminal = Terminal::new(TestBackend::new(108, 42)).unwrap();
        let mut q = json!({"kind":"plan","id":"q","turn":"human","dispatch_protocol":2,"revision":2,"review_id":"v",
            "assignment_ref":"a","assignment_revision":2,"operation_id":"op",
            "effect":{"kind":"goal","action":"create","secretary_direct":true,"leader":"8801","appointment":"seat",
                "assignment_format":FORMAT,"assignment_ref":"a","assignment_revision":2,"assignee":"8802",
                "inbound":["src"],"target":{"project":"sample","instance":"uid"},
                "input":{"item":2,"outcome":"opaque","assignee_ref":"member","delivery":"local_only","dispatch":"execute",
                    "work_kind":"read_only","after":[{"item":1,"receipt":"accepted"}]}}});
        if occupied {
            q["effect"]["manager_epoch"] = json!(13);
            q["effect"]["bypassed_manager"] = json!("8911");
            q["effect"]["direct_format"] = json!(DIRECT_REVIEW_FORMAT);
            q["effect"]["input"]["override_manager"] = json!(true);
            q["effect"]["input"]["override_source"] = q["turn"].clone();
        } else {
            q["effect"]["vacancy_epoch"] = json!(1)
        }
        let mut panel = Panel::new(q);
        let sent = |p: &Panel| serde_json::from_str::<Value>(&p.send("approve").1).unwrap();
        let view = plans::review(&panel.request);
        let top = view.lines().next().unwrap();
        assert!(
            top.contains("8801") && top.contains("8802") && top.contains("8911") == occupied,
            "{view}"
        );
        for fact in ["seat", "opaque", "local_only", "accepted", "uid", "src"] {
            assert!(view.contains(fact), "{view}")
        }
        assert!(sent(&panel)["presented_format"].is_null());
        terminal
            .draw(|f| panel.draw(f, &pointer::Pointer::default()))
            .unwrap();
        assert_eq!(sent(&panel)["presented_format"], FORMAT);
        panel.request["effect"]["leader"] = json!("8803");
        assert!(sent(&panel)["presented_format"].is_null());
        panel.request["effect"]["assignee"] = Value::Null;
        terminal
            .draw(|f| panel.draw(f, &pointer::Pointer::default()))
            .unwrap();
        assert!(sent(&panel)["presented_format"].is_null());
    }
}
