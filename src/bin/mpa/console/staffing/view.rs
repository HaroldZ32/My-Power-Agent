use super::recommendations::amount;
use super::*;
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Stylize},
    widgets::{Block, List, ListState, Paragraph, Wrap},
    Frame,
};

fn prompt(k: &str) -> &'static str {
    match k {
        "filter" => tr("Find by name or @ID", "按姓名或 @ID 查找"),
        "people" => tr("People limit · 1–pool size", "人数上限 · 不超过名单"),
        "calls" => tr("Manager calls · 1–1024", "总经理调用 · 1–1024"),
        "minutes" => tr("Minutes within this term", "有效分钟数 · 任期内"),
        "id" => tr(
            "New Agent ID · blank for auto",
            "新 Agent 编号 · 留空自动生成",
        ),
        "cap" => tr("Max/call · e.g. CNY 0.25", "单次上限 · 例如 CNY 0.25"),
        "quote" => tr("Quoted cost per call", "该实例每次调用报价"),
        "target" => tr("Team members · 0–16", "执行成员总数 · 0–16"),
        "name" => tr("Display name · blank for auto", "显示姓名 · 留空自动生成"),
        "batch" => tr("New contacts · 1–16", "新建人数 · 1 至 16"),
        "outcome" => tr("Goal text", "目标描述"),
        "acceptance" => tr("How to verify", "验收方法"),
        "paths" => tr(
            "Write paths · commas · blank read-only · . whole copy",
            "写入范围 · 逗号分隔 · 空白只读 · . 整工程副本",
        ),
        "count" => tr("Members needed · 1–16", "还需成员数 · 1 至 16"),
        _ => "",
    }
}
fn role(leader: bool) -> &'static str {
    if leader {
        "Leader"
    } else {
        tr("Member", "成员")
    }
}
fn availability(v: &Value) -> &str {
    if v["on_team"] == true {
        return tr("On team", "已在队");
    }
    match text(&v["availability"]) {
        "idle" => tr("Idle", "空闲"),
        "shareable" => tr("Shared", "可兼任"),
        "scheduled" => tr("Scheduled", "已有安排"),
        "running" => tr("Running", "执行中"),
        "ineligible" => tr("Unavailable", "暂不可选"),
        other => other,
    }
}

fn reason(v: &Value) -> &str {
    match text(&v["reason"]) {
        // This flag excludes a second appointment. The roster separately
        // reports whether the current seat can run with its bound model.
        "already_on_team" if v["eligible"] == false => match text(&v["observed"]["model_state"]) {
            "mismatch" => tr("Model mismatch", "模型不匹配"),
            "unavailable" => tr("Model unavailable", "模型不可用"),
            _ => tr("Check model settings", "请核对模型设置"),
        },
        "already_on_team" | "no_assignments" => "",
        "reserved_secretary" => tr("Serving as secretary", "担任秘书"),
        "manager_appointment" => tr("Serving as manager", "担任总经理"),
        "manager_release_required" => tr("Manager release required", "需先解除总经理任职"),
        "identity_unavailable" => tr("Identity unavailable", "身份不可用"),
        "resident_assignment" => tr("Assigned to a resident project", "已在常驻工程任职"),
        "resident_project" => tr("Resident project", "常驻工程"),
        "leader_already_assigned" => tr("Leader already assigned", "已有负责人"),
        "finishing" => tr("Finishing a run", "执行收尾中"),
        "meeting_run" => tr("In a meeting", "会议中"),
        "work_run" => tr("Working on a task", "执行工单中"),
        "meeting_pending" => tr("Meeting scheduled", "有待参加的会议"),
        "orders_queued" => tr("Tasks queued", "有排队工单"),
        "orders_waiting" => tr("Tasks waiting", "有等待中的工单"),
        "orders_blocked" => tr("Tasks blocked", "有受阻工单"),
        "pending_review" => tr("Pending review", "待审核"),
        "pending_matter" => tr("Pending matter", "有待办事项"),
        "on_demand_assignment" => tr("On-demand role", "按需任职"),
        other => other,
    }
}

fn load(v: &Value) -> String {
    format!(
        "{} · {} {} / {} {} / {} {} / {} {} / {} {}",
        availability(v),
        tr("active", "在途"),
        v["active"],
        tr("queued", "排队"),
        v["queued"],
        tr("waiting", "等待"),
        v["waiting"],
        tr("blocked", "受阻"),
        v["blocked"],
        tr("meetings", "会议"),
        v["meetings"]
    )
}
fn member(v: &Value) -> String {
    let seat = &v["runtime"];
    let source = match text(&v["source"]) {
        "global_default" => tr("Global default", "全局默认"),
        "project_default" => tr("Project default", "工程默认"),
        "profile" => tr("Profile", "模型配置"),
        "explicit" => tr("Custom", "手动指定"),
        _ if seat["source_ref"].is_object() => tr("private", "私有来源"),
        _ => tr("host", "宿主登录"),
    };
    let mut status = load(v);
    let note = reason(v);
    if !note.is_empty() {
        status.push_str(" · ");
        status.push_str(note);
    }
    format!(
        "{} @{}  {} · {} · {}\n    {}",
        role(v["role"] == "leader"),
        text(&v["id"]),
        text(&v["name"]),
        models::display(seat),
        source,
        status
    )
}

impl Panel {
    fn rows(&self) -> Vec<String> {
        match self.page {
            Page::Needs => items(&self.list["needs"])
                .iter()
                .map(|n| {
                    format!(
                        "{} · {} × {} · {}",
                        text(&n["goal"]),
                        text(&n["role"]),
                        n["remaining"],
                        text(&n["priority"])
                    )
                })
                .collect(),
            Page::Team => self
                .people()
                .iter()
                .map(|p| {
                    format!(
                        "{}@{}   {}  ·  {}",
                        if self.add.iter().any(|a| a["agent"] == p["id"]) {
                            "✓ "
                        } else {
                            ""
                        },
                        text(&p["id"]),
                        text(&p["name"]),
                        load(p)
                    )
                })
                .collect(),
            Page::Models => self
                .catalog
                .iter()
                .take(self.count())
                .map(|m| {
                    if m["customize"] == true {
                        tr(
                            "Choose harness, login, model and effort",
                            "指定宿主、来源、模型和强度",
                        )
                        .to_string()
                    } else if m["profile_id"].is_string() {
                        format!("{} · {}", text(&m["name"]), models::display(m))
                    } else {
                        format!(
                            "{} · {}",
                            text(&m["harness"]),
                            tr("Inherit role settings", "沿用职位设置")
                        )
                    }
                })
                .collect(),
            Page::History => items(&self.list["history"])
                .iter()
                .map(|r| {
                    format!(
                        "{} · {} · {}",
                        text(&r["kind"]),
                        text(&r["status"]),
                        text(&r["request_id"])
                    )
                })
                .collect(),
            _ => vec![],
        }
    }
    pub(super) fn planned_runtime(&self, row: &Value) -> String {
        if let Some(id) = row["profile_id"].as_str() {
            let matching = items(&self.list["profiles"])
                .iter()
                .chain(&self.catalog)
                .chain(
                    items(&self.view["models"])
                        .iter()
                        .map(|entry| &entry["runtime"]),
                )
                .find(|m| m["profile_id"] == id && m["revision"] == row["revision"]);
            return match matching {
                Some(profile) => models::display(profile),
                None => format!(
                    "{} · {id}@{} · {}",
                    text(&row["harness"]),
                    row["revision"],
                    tr("Check pinned revision", "请核对原实例修订")
                ),
            };
        }
        if row.get("model").is_none() && row.get("effort").is_none() {
            return format!(
                "{} · {}",
                text(&row["harness"]),
                tr("Inherit role settings", "沿用职位设置")
            );
        }
        models::display(row)
    }

    fn team_detail(&self) -> String {
        let mut lines = vec![];
        if self.need.is_object() {
            lines.push(summary(&self.need));
        } else if !items(&self.list["needs"]).is_empty() && !self.draft["draft_id"].is_string() {
            lines.push(tr("h Review open requests", "h 查看缺员申请").into());
        }
        if self.recommendations && self.budget.is_object() {
            lines.push(format!(
                "{} {} {} · v / Delete",
                tr("Maximum per call", "单次上限"),
                text(&self.budget["currency"]),
                amount(&self.budget["max_per_call_micros"])
            ));
        }
        if self.list["ready"] == true {
            lines.push(tr("Ready for a goal", "人员齐备，可登记目标").into());
        } else {
            lines.push(
                tr(
                    "Need a Leader and a worker to queue",
                    "排队需要 Leader 和合格执行成员",
                )
                .into(),
            );
        }
        for row in &self.add {
            lines.push(format!(
                "+ {} @{} · {}",
                role(row["agent"] == self.leader),
                text(&row["agent"]),
                self.planned_runtime(row)
            ));
        }
        lines.extend(items(&self.list["team"]).iter().map(member));
        if !self.outcome.is_empty() || !self.acceptance.is_empty() {
            lines.push(format!(
                "g {} · a {}\nw {} · b {}",
                self.outcome,
                self.acceptance,
                scope::description(&json!(self.paths), &self.outcome),
                if self.meeting {
                    tr("Meeting first", "先开会")
                } else {
                    tr("No meeting", "不开会")
                }
            ));
        }
        let manager = &self.list["manager"];
        if manager["available"] == true {
            lines.push(format!(
                "r {} @{}",
                tr("Ask manager", "请总经理推荐"),
                text(&manager["agent"])
            ));
        } else if manager["extend"] == true {
            lines.push(format!(
                "o {} @{}",
                tr("Review manager scope", "核对总经理任期范围"),
                text(&manager["agent"])
            ));
        } else {
            lines.push(
                tr(
                    "Manager unavailable · choose manually",
                    "总经理不可用 · 请自行选择",
                )
                .into(),
            );
        }
        if !items(&self.list["template"]).is_empty() {
            lines.push(tr("p Review template", "p 核对模板").into());
        }
        for row in items(&self.list["people"]).iter().filter(|r| {
            r["reason"] != "already_on_team" && (r["eligible"] != true || r["active"] != 0)
        }) {
            lines.push(format!(
                "× {} @{} · {}",
                text(&row["name"]),
                text(&row["id"]),
                reason(row)
            ));
        }
        lines.join("\n")
    }

    fn comparison(&self) -> String {
        let v = &self.view;
        let title = match text(&v["status"]) {
            "complete" => tr("Seats already filled", "已有人员满足人数"),
            "suggested" => tr("Ready to review", "可选入草稿"),
            "partial" => tr("Partial team", "部分满足"),
            _ => tr("Waiting for people or a model", "等待人员或模型配置"),
        };
        let mut lines = vec![format!(
            "{title} · {} {} · v{}",
            tr("Missing", "尚缺"),
            v["missing"],
            v["version"]
        )];
        if v["closing"] == true {
            lines.push(tr("Wait for current runs to finish", "等在途工作收尾").into());
        }
        if self.budget.is_object() {
            lines.push(format!(
                "{} {} {} · {}",
                tr("Max/call", "单次上限"),
                text(&self.budget["currency"]),
                amount(&self.budget["max_per_call_micros"]),
                tr("Your quotes only", "仅按用户报价筛选")
            ));
        }
        let m = &v["models"][self.selection];
        if m.is_object() {
            lines.push(format!(
                "← {} / {} → {}",
                self.selection + 1,
                self.count(),
                models::display(&m["runtime"])
            ));
            let condition = match text(&m["issue"]) {
                "price_unknown" => tr("No quote", "未报价"),
                "over_budget" => tr("Over budget", "超过预算"),
                "model_source_unavailable" => tr("Source unavailable", "来源不可用"),
                "host_unavailable" => tr("Host unavailable", "宿主不可用"),
                "profile_disabled" => tr("Disabled", "已禁用"),
                "agy_snapshot_requires_gemini" => tr("Snapshot needs Gemini", "快照需 Gemini"),
                "" => tr("Eligible", "符合配置"),
                other => other,
            };
            lines.push(format!(
                "{condition} · {} {} · {} {}",
                tr("price", "单价"),
                amount(&m["micros_per_call"]),
                tr("verified submissions", "核验提交"),
                m["verified_submissions"]
            ));
            if let Some(ms) = m["last_verified_ms"].as_i64() {
                let age = (v["observed_ms"].as_i64().unwrap_or(ms) - ms).max(0) / 86400000;
                lines.push(format!(
                    "{} {age} {}",
                    tr("Last verified", "最近核验距今"),
                    tr("days ago", "天")
                ));
            }
        } else {
            lines.push(
                tr(
                    "No runtime · M set up a model",
                    "无可用运行环境 · M 配置模型",
                )
                .into(),
            );
        }
        for p in items(&v["people"]) {
            let leader = p["role"] == "leader";
            let pick = if p["selected"] == true {
                role(leader)
            } else {
                tr("Alternate", "备选")
            };
            let choice = &p[if leader { "leader" } else { "member" }];
            lines.push(format!(
                "{pick} · {} @{} · {} {}",
                text(&p["name"]),
                text(&p["id"]),
                availability(p),
                p["load"]
            ));
            if let Some(i) = choice["model"].as_u64() {
                let model = &v["models"][i as usize];
                lines.push(format!(
                    "  {} · {} {} · {}",
                    models::display(&model["runtime"]),
                    tr("own submissions", "本人提交"),
                    choice["verified_submissions"],
                    model[if leader { "leader" } else { "member" }]
                        .as_str()
                        .unwrap_or(tr("profile", "实例"))
                ));
            }
            lines.push(format!(
                "  {} · {} {}",
                load(p),
                tr("seats", "任职"),
                p["appointments"]
            ));
        }
        for p in items(&v["excluded"]) {
            lines.push(format!(
                "− {} @{} · {}",
                text(&p["name"]),
                text(&p["id"]),
                reason(p)
            ));
        }
        lines.extend(items(&v["team"]).iter().map(member));
        lines.push(tr("Sources · local roster and work queue, model bindings and observed sessions. Up to 256 verified submissions here in 30 days. A submission is not acceptance. No estimates for expertise or duration.",
            "依据本机任职、队列、模型绑定与实测会话，统计本项目 30 天内最近 256 次核验提交。验收需另行确认。专长和工期未知。").into());
        lines.push(tr("Esc Wait at no extra cost · Shared seats queue behind current work · n New identity requires setup. New seats take effect on confirmation. M reviews changes for existing seats.",
            "Esc 等待不新增费用 · 兼任者需等待当前工作 · n 新建身份需配置。新增席位确认后生效，已有席位按 M 核对模型变更。").into());
        lines.join("\n")
    }

    fn detail(&self) -> String {
        if self.page == Page::Delegations {
            return self.ledger_detail();
        }
        if self.delegating && self.page == Page::Team {
            return self.pool_detail();
        }
        if matches!(
            self.view["kind"].as_str(),
            Some("delegate" | "delegate.stop")
        ) && matches!(self.page, Page::Receipt | Page::Review)
        {
            return self.delegation_review();
        }

        if self.page == Page::Recommend {
            return self.comparison();
        }
        if self.page == Page::Team {
            return self.team_detail();
        }
        if self.page == Page::Needs {
            let Some(n) = items(&self.list["needs"]).get(self.selection) else {
                return String::new();
            };
            return format!(
                "{}\nLeader @{} · {}\n{} {}\n{} · {}",
                summary(n),
                text(&n["requested_by"]),
                text(&n["id"]),
                tr("Affected", "影响工单"),
                n["affected"],
                tr("Revision", "需求修订"),
                text(&n["revision"])
            );
        }
        if self.waiting() {
            return format!("{}\n{}",
                tr("Waiting for active runs. The next review will recheck availability. No seats have changed.",
                "待收尾。结束后重新核对人选，尚未增补席位。"),summary(&self.view["need"]));
        }
        if self.page == Page::History {
            return tr("Enter · open the original receipt", "回车 · 查看原步骤回执").into();
        }
        if self.page == Page::Models {
            return tr(
                "Use the reviewed revision. Recheck the actual runtime when work starts.",
                "按核对过的修订选用。开始执行时再次核验实际模型。",
            )
            .into();
        }
        let v = &self.view;
        let mut lines = vec![];
        let done = self.page == Page::Receipt;
        if v["budget"].is_object() {
            lines.push(format!(
                "{} {} {} · {}",
                tr("Max/call", "单次上限"),
                text(&v["budget"]["currency"]),
                amount(&v["budget"]["max_per_call_micros"]),
                tr("User quotes · filter only", "用户报价 · 仅筛选")
            ));
        }
        if !done && v["expected_version"].is_number() && v["expected_version"] != v["version"] {
            lines.push(format!(
                "{} v{} → v{}",
                tr("Board changed", "项目状态已变"),
                v["expected_version"],
                v["version"]
            ));
        }
        if v["goal_execution"].is_object() {
            lines.push(
                tr(
                    "This may resume a goal with a budget and incur charges.",
                    "本次操作可能恢复已授权的目标并产生调用费用。",
                )
                .into(),
            );
        }
        if v["need"].is_object() {
            lines.push(summary(&v["need"]));
            if !done && v["kind"] == "team" {
                lines.push(format!(
                    "{} {}",
                    tr("Still needed after this change", "本次补员后尚缺"),
                    v["remaining_after"]
                ));
            }
        }
        match text(&v["kind"]) {
            "decline" => {
                lines.push(
                    tr(
                        "Decline and let the Leader replan. Existing restrictions stay in force.",
                        "拒绝补员，交回 Leader 调整计划。其他限制保留。",
                    )
                    .into(),
                );
                if v["may_start"] == true {
                    lines.push(
                        tr(
                            "Automatic execution may incur charges.",
                            "自动执行可能立即计费。",
                        )
                        .into(),
                    );
                }
            }
            "people" => {
                lines.push(
                    tr(
                        "New contacts and private credentials · no seats",
                        "新建人员并签发私有凭据 · 不新增席位",
                    )
                    .into(),
                );
                for p in items(&v["people"]) {
                    lines.push(format!("{} #{}", text(&p["name"]), text(&p["id"])))
                }
            }
            "person" => lines.push(format!(
                "{} @{} · {}\n{}",
                text(&v["name"]),
                text(&v["agent"]),
                tr("New identity and private credential", "新建身份与私有凭据"),
                tr(
                    "Joining needs a separate team review.",
                    "加入项目需要另行核对名单。"
                )
            )),
            "manager_scope" => {
                lines.push(format!(
                    "@{} · {} {} · {} {}",
                    text(&v["agent"]),
                    tr("Term", "任期"),
                    v["previous_epoch"],
                    tr("Level", "级别"),
                    v["policy"]["level"]
                ));
                lines.push(
                    tr(
                        "New term · invalidate previous proposals and recheck meetings",
                        "新任期 · 旧建议失效，复核相关会议",
                    )
                    .into(),
                );
                lines.push(format!(
                    "{} {} · {}",
                    tr("Expires (ms)", "截止时间（毫秒）"),
                    v["policy"]["expires_ms"],
                    v["policy"]["projects"]
                ));
            }
            "advice" => {
                lines.push(format!(
                    "{} @{} · {} · {}",
                    tr("Manager", "总经理"),
                    text(&v["agent"]),
                    models::display(&v["host"]),
                    text(&v["status"])
                ));
                if done {
                    if v["status"] == "done" {
                        lines.push(format!(
                            "{} {}\n{} {}\n{} {} · {} {}",
                            tr("Suggestion", "建议"),
                            v["suggestion"],
                            tr("Alternatives", "备选"),
                            v["alternatives"],
                            tr("Still missing", "仍缺"),
                            v["remaining"],
                            tr("Evidence", "依据"),
                            text(&v["reason"])
                        ));
                        lines.push(format!(
                            "{} {}",
                            tr("Schedule impact", "排期影响"),
                            text(&v["impact"])
                        ));
                    } else {
                        lines.push(
                            tr(
                                "No usable advice. Choose manually. No automatic retry.",
                                "无可用建议，请自行选择。不会自动重试。",
                            )
                            .into(),
                        );
                    }
                } else {
                    lines.push(tr("A model call may incur fees. Only the following project data will be sent. No seats change.",
                        "模型调用可能计费。发送以下项目资料，不变更席位。").into());
                    lines.push(v["context"].to_string());
                }
            }
            "goal" => {
                let c = &v["create"];
                for (previous, key) in [
                    ("original_goal", "outcome"),
                    ("original_acceptance", "acceptance"),
                ] {
                    if !done && v[previous].is_string() && v[previous] != c[key] {
                        lines.push(format!(
                            "{} {} → {}",
                            tr("Changed", "已改动"),
                            text(&v[previous]),
                            text(&c[key])
                        ));
                    }
                }
                lines.push(format!(
                    "{} @{} · {} {}",
                    tr("Leader", "负责人"),
                    text(&v["owner"]),
                    text(&v["id"]),
                    text(&v["state"])
                ));
                lines.push(if c["draft"]==true{
                    tr("DRAFT · cannot be claimed","DRAFT · 仅登记，不能领取")
                }else if v["may_start"]==true{
                    tr("Queue · automatic is ON · calls may start immediately and incur charges","排队 · 自动执行已开启 · 可能立即调用并计费")
                }else{
                    tr("Queue · automatic stays OFF","排队 · 保持关闭自动执行")
                }.into());
                lines.push(format!(
                    "{}\n{} {}\n{} {} · {} {}",
                    text(&c["outcome"]),
                    tr("Acceptance", "验收"),
                    text(&c["acceptance"]),
                    tr("Write scope", "写入范围"),
                    scope::description(&c["write_paths"], text(&c["outcome"])),
                    tr("Meeting first", "先开会"),
                    c["meeting_first"]
                ));
            }
            "team" => {
                if v["automatic"] == true {
                    lines.push(
                        tr(
                            "Automatic is ON. Unblocked work may incur charges.",
                            "自动执行已开启，解除阻塞的工单可能立即计费。",
                        )
                        .into(),
                    );
                }
                lines.push(format!(
                    "{} · Leader @{}",
                    if v["initialize"] == true {
                        tr("Initialize", "初始化团队")
                    } else {
                        tr("Keep existing team", "保留原团队")
                    },
                    text(&v["leader"])
                ));
                lines.push(format!(
                    "{} {} · {}",
                    if done && v["status"] == "done" {
                        tr("Added", "已加入")
                    } else {
                        tr("Add", "新增")
                    },
                    items(&v["added"])
                        .iter()
                        .map(|id| format!("@{}", text(id)))
                        .collect::<Vec<_>>()
                        .join(", "),
                    if v["ready"] == true {
                        tr("Ready for a goal", "人员齐备")
                    } else {
                        tr("Need a worker", "缺合格执行者")
                    }
                ));
            }
            _ => {}
        }
        let applied = done && v["kind"] == "team" && v["status"] == "done";
        for row in items(&v["team"]) {
            lines.push(member(row));
            if applied && row["on_team"] == false && row["runtime"].is_object() {
                lines.push(models::saved_effort(&row["runtime"]));
            }
        }
        lines.push(format!(
            "{} v{} · {}",
            self.project, v["version"], self.instance
        ));
        if done {
            lines.push(format!("#{}", text(&v["request_id"])));
        }
        lines.join("\n")
    }

    fn keys(&self) -> &'static str {
        match self.page{
            Page::Delegations=>tr("n New · x Revoke · F5 Reload\n↑↓ Details · ←→ Pages · Esc","n 新委托 · x 撤销 · F5 刷新\n↑↓ 详情 · ←→ 翻页 · Esc"),
            Page::Team if self.delegating=>tr("m Add · ⌫ Undo · 1–5 Roles\np People · c Calls · t Minutes\nEnter Review · PgDn More · Esc","m 选人 · ⌫ 移除 · 1–5 职位\np 人数 · c 调用 · t 分钟\n回车核对 · PgDn 详情 · Esc"),
            Page::Receipt if self.delegating=>tr("Enter Audit · ↑↓ Details","回车查看记录 · ↑↓ 详情"),
            Page::Recommend=>tr("↑↓ Details  ←→ Models  c Count  Enter Pick  Esc Back\nb Cap  p Quote  Del Clear  M Models  n New  F5 Refresh","↑↓ 详情 ←→ 模型 c 人数 回车选用 Esc 返回\nb 上限 p 报价 Del 清除 M 配置 n 新建 F5 刷新"),
            Page::Models if self.selecting_member()=>tr("Enter Inherit or customize · d Choose model\nEsc Return to people","回车沿用或自选 · d 指定模型\nEsc 返回人员"),
            Page::Needs=>tr("↑↓ Enter Add · x Decline\nPgDn Details · Esc Team","↑↓ 回车选人 · x 拒绝\nPgDn 详情 · Esc 组队"),
            Page::Closing=>tr("F5 Check again · Esc Back","F5 重新检查 · Esc 返回"),
            Page::Team if self.need.is_object()=>tr("m Add · / Find · ⌫ Undo\nEnter Review · h Requests\nv Suggest · n New · i Log · PgDn Details","m 增补 · / 查找 · ⌫ 移除\n回车核对 · h 申请列表\nv 推荐 · n 新建 · i 回执 · PgDn 详情"),
            Page::Team=>tr("↑↓  l Leader  m Member  / Find  ⌫ Undo  Enter Review\nn New  N Batch  i History  g Goal  a Verify  w Scope  b Meeting\nv Suggest  d Draft  q Queue  PgDn Details  F5 Reload  Esc Later",
                "↑↓ l 领队 m 成员 / 查找 ⌫ 移除 回车核对\nn 新建 N 批量 i 回执 g 目标 a 验收 w 范围 b 先开会\nv 推荐 d 登记 q 排队 PgDn 详情 F5 刷新 Esc 稍后"),
            Page::Review=>tr("Y Apply · ↑↓ Details · Esc Back","Y 确认 · ↑↓ 详情 · Esc 返回"),
            Page::Receipt if self.view["kind"]=="goal" && self.view["grant_supported"]==true=>tr("r Run one goal · Esc Later","r 单目标执行 · Esc 稍后"),
            Page::Receipt if self.view["kind"]=="advice" && self.view["status"]=="done"=>tr("t Review team · Esc Manual","t 核对建议名单 · Esc 自选"),
            Page::Receipt=>tr("Enter Team · ↑↓ Details","回车返回组队 · ↑↓ 详情"),
            _=>tr("↑↓ Select · Enter · Esc Back","↑↓ 选择 · 回车 · Esc 返回"),
        }
    }

    pub(in crate::console) fn draw(&self, f: &mut Frame) {
        let area = f.area();
        let compact = area.width < 57;
        if let Some(scroll) = self.help {
            let help=Paragraph::new(format!("{}\n\n{}\n\n{}",self.keys(),
                tr("↑↓ Select or read · PgUp/PgDn Details · Enter Continue · Y confirms a reviewed change.", "↑↓ 选择或阅读 · PgUp/PgDn 查看详情 · 回车继续 · 核对后按 Y 提交。"),
                tr("Esc Back","Esc 返回"))).wrap(Wrap{trim:false}).block(Block::bordered().title(tr(" Team help "," 组队帮助 ")));
            let last = help
                .line_count(area.width)
                .saturating_sub(area.height as usize) as u16;
            f.render_widget(help.scroll((scroll.min(last), 0)), area);
            return;
        }
        let title = match self.page {
            Page::Delegations => tr("Staffing delegation", "补员委托"),
            Page::Team if self.delegating => tr("Select idle workers", "选择空闲人员"),
            Page::Recommend => tr("Team suggestions", "人选与模型建议"),
            Page::Needs => tr("Staffing requests", "缺员申请"),
            Page::Closing => tr("Finishing runs", "待收尾"),
            Page::Team if self.need.is_object() => tr("Add members", "增补成员"),
            Page::Team => tr("Project team", "项目组队"),
            Page::Models => tr("Choose a model", "选择模型"),
            Page::History => tr("Step history", "步骤回执"),
            Page::Review => tr("Review", "核对"),
            Page::Receipt => tr("Receipt", "执行回执"),
        };
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(
                if self.editor.is_some()
                    || !self.message.is_empty()
                    || matches!(self.page, Page::Team | Page::Recommend)
                {
                    if compact {
                        4
                    } else {
                        3
                    }
                } else {
                    2
                },
            ),
        ])
        .areas(area);
        f.render_widget(
            Paragraph::new(format!(" {title} · {}  {}", self.project, self.filter))
                .fg(Color::Cyan)
                .bold(),
            header,
        );
        let detail = if matches!(
            self.page,
            Page::Review | Page::Receipt | Page::Closing | Page::Recommend | Page::Delegations
        ) {
            body
        } else {
            let [choices, rest] = Layout::vertical([
                Constraint::Length((body.height / 2).clamp(3, 11)),
                Constraint::Min(1),
            ])
            .areas(body);
            let mut list = self.rows();
            if list.is_empty() {
                list.push(tr("No matches", "无匹配项").into());
            }
            let mut selection = ListState::default().with_selected(Some(self.selection));
            f.render_stateful_widget(
                List::new(list)
                    .highlight_symbol("› ")
                    .highlight_style(ratatui::style::Style::new().black().on_cyan())
                    .block(Block::bordered()),
                choices,
                &mut selection,
            );
            rest
        };
        let p = Paragraph::new(self.detail()).wrap(Wrap { trim: false });
        let end = p
            .line_count(detail.width)
            .saturating_sub(detail.height as usize);
        f.render_widget(p.scroll((self.scroll.min(end as u16), 0)), detail);
        let hint = if let Some((field, editor)) = &self.editor {
            format!(
                "{} · Enter / Esc\n{}▏{}",
                prompt(field),
                &editor.text[..editor.cursor],
                &editor.text[editor.cursor..]
            )
        } else if !self.message.is_empty() {
            self.message.clone()
        } else if self.page == Page::Team && compact && end > 0 {
            tr(
                "l Leader  m Member  ? Help\nEnter Review  Esc Back\nPgUp/PgDn Details",
                "l 负责人  m 成员  ? 帮助\nEnter 核对  Esc 返回\nPgUp/PgDn 翻阅详情",
            )
            .into()
        } else if self.page == Page::Team {
            tr(
                "l Leader  m Member  Enter Review  ? Help",
                "l 负责人  m 成员  Enter 核对  ? 帮助",
            )
            .into()
        } else if self.page == Page::Recommend {
            tr(
                "←→ Model  Enter Pick  Esc Back  ? Help",
                "←→ 模型  Enter 选用  Esc 返回  ? 帮助",
            )
            .into()
        } else {
            self.keys().into()
        };
        f.render_widget(
            Paragraph::new(hint)
                .wrap(Wrap { trim: false })
                .fg(Color::Yellow),
            footer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_effort_manual_receipt_reports_new_seats_only_on_a_narrow_screen() {
        let mut panel = Panel::default();
        let mut view = json!({"kind":"team","leader":"11","added":["22"],"team":[
            {"id":"11","on_team":true,"runtime":{"harness":"pi","effort":"low"}},
            {"id":"22","on_team":false,"runtime":{"harness":"pi","effort":"high"}}
        ]});
        let label = tr("requested → sent → reported", "选择 → 下发 → 报告");
        panel.show("preview", view.clone());
        assert!(!panel.detail().contains(label));
        view["status"] = json!("done");
        view["request_id"] = json!("test-request");
        panel.show("receipt", view.clone());
        let body = panel.detail();
        let unverified = tr("unverified", "未核实");
        assert_eq!(body.matches(label).count(), 1, "{body}");
        assert!(
            body.contains(&format!("high → — → — · {unverified}")),
            "{body}"
        );
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(32, 12)).unwrap();
        panel.scroll = u16::MAX;
        let frame = term.draw(|f| panel.draw(f)).unwrap();
        let screen: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(screen.replace(' ', "").contains(unverified), "{screen}");
        view["kind"] = json!("goal");
        panel.show("receipt", view);
        assert!(!panel.detail().contains(label));
    }

    #[test]
    fn team_staffing_feedback_separates_membership_from_runtime_problems() {
        let mut person = json!({"id":"12","on_team":true,"eligible":true,
            "availability":"ineligible","reason":"already_on_team"});
        let mut panel = Panel::default();
        panel.show("list", json!({"team":[person]}));
        let roster = panel.detail();
        assert!(roster.contains(tr("On team", "已在队")), "{roster}");
        assert!(!roster.contains("ineligible") && !roster.contains("already_on_team"));
        person["eligible"] = json!(false);
        person["observed"] = json!({"model_state":"mismatch"});
        panel.show("preview", json!({"team":[person],"kind":"team"}));
        let preview = panel.detail();
        assert!(
            preview.contains(tr("Model mismatch", "模型不匹配")),
            "{preview}"
        );
        assert!(preview.contains(tr("On team", "已在队")), "{preview}");
    }
}
