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
        "id" => tr("New numeric Agent ID", "新 Agent 数字 ID"),
        "name" => tr("Display name", "显示姓名"),
        "outcome" => tr("Goal text", "目标描述"),
        "acceptance" => tr("How to verify", "验收方法"),
        "paths" => tr(
            "Write paths · comma separated · blank for read only",
            "写入范围 · 逗号分隔 · 空白只读",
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
fn load(v: &Value) -> String {
    format!(
        "{} · {} {} / {} {} / {} {} / {} {} / {} {}",
        text(&v["availability"]),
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
    let source = v["source"].as_str().unwrap_or_else(|| {
        if seat["source_ref"].is_object() {
            tr("private", "私有来源")
        } else {
            tr("host", "宿主登录")
        }
    });
    format!(
        "{} @{}  {} · {} · {}\n    {} · {}",
        role(v["role"] == "leader"),
        text(&v["id"]),
        text(&v["name"]),
        models::display(seat),
        source,
        load(v),
        text(&v["reason"])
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
                    if m["profile_id"].is_string() {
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
    fn team_detail(&self) -> String {
        let mut lines = vec![];
        if self.need.is_object() {
            lines.push(summary(&self.need));
        } else if !items(&self.list["needs"]).is_empty() && !self.draft["draft_id"].is_string() {
            lines.push(tr("h Review open requests", "h 查看缺员申请").into());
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
                models::display(row)
            ));
        }
        lines.extend(items(&self.list["team"]).iter().map(member));
        if !self.outcome.is_empty() || !self.acceptance.is_empty() {
            lines.push(format!(
                "g {} · a {}\nw {} · b {}",
                self.outcome,
                self.acceptance,
                self.paths.join(", "),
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
                text(&row["reason"])
            ));
        }
        lines.join("\n")
    }

    fn detail(&self) -> String {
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
                    c["write_paths"],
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
                    tr("Add", "新增"),
                    v["added"],
                    if v["ready"] == true {
                        tr("Ready for a goal", "人员齐备")
                    } else {
                        tr("Need a worker", "缺合格执行者")
                    }
                ));
            }
            _ => {}
        }
        lines.extend(items(&v["team"]).iter().map(member));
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
            Page::Needs=>tr("↑↓ Enter Add · x Decline\nPgDn Details · Esc Team","↑↓ 回车选人 · x 拒绝\nPgDn 详情 · Esc 组队"),
            Page::Closing=>tr("F5 Check again · Esc Back","F5 重新检查 · Esc 返回"),
            Page::Team if self.need.is_object()=>tr("m Add · / Find · ⌫ Undo\nEnter Review · h Requests\nn New · i Log · PgDn Details","m 增补 · / 查找 · ⌫ 移除\n回车核对 · h 申请列表\nn 新建 · i 回执 · PgDn 详情"),
            Page::Team=>tr("↑↓  l Leader  m Member  / Find  ⌫ Undo  Enter Review\nn New  i History  g Goal  a Verify  w Scope  b Meeting\nd Draft  q Queue  PgDn Details  F5 Reload  Esc Later",
                "↑↓ l 领队 m 成员 / 查找 ⌫ 移除 回车核对\nn 新建 i 回执 g 目标 a 验收 w 范围 b 先开会\nd 登记 q 排队 PgDn 详情 F5 刷新 Esc 稍后"),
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
        let title = match self.page {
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
                if self.editor.is_some() || !self.message.is_empty() || self.page == Page::Team {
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
        let detail = if matches!(self.page, Page::Review | Page::Receipt | Page::Closing) {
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
        } else if compact && self.page == Page::Team && !self.need.is_object() {
            tr("l Lead m Join / Find n New\ng Goal a Verify w Scope b Meet\nd Draft q Queue i Log Enter OK\nPgDn More · Esc Later",
               "l 领队 m 成员 / 搜索 n 新建\ng 目标 a 验收 w 范围 b 先开会\nd 草稿 q 排队 i 回执 回车核对\nPgDn 详情 · Esc 稍后").into()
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
