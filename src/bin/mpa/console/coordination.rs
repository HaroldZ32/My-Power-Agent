//! The organisation view is deliberately local. Only the selected conflict
//! goes to an appointed adviser after a separate cost and contact preview.
use super::*;

#[derive(Default)]
pub(super) struct Panel {
    view: Value,
    pending: Option<(String, Value)>,
}

fn index(raw: &str) -> Option<usize> {
    let n = raw
        .strip_prefix("请总经理核对第")
        .and_then(|v| v.strip_suffix('项'))
        .or_else(|| raw.strip_prefix("review conflict "))?;
    n.parse::<usize>().ok()?.checked_sub(1)
}

fn decision(raw: &str) -> Option<(usize, bool)> {
    for (zh, en, approve) in [
        ("确认调序第", "apply reorder ", true),
        ("撤回调序第", "withdraw reorder ", false),
    ] {
        if let Some(n) = raw
            .strip_prefix(zh)
            .and_then(|s| s.strip_suffix('项'))
            .or_else(|| raw.strip_prefix(en))
        {
            return Some((n.parse::<usize>().ok()?.checked_sub(1)?, approve));
        }
    }
    None
}

pub(super) fn command(raw: &str) -> bool {
    matches!(
        raw.trim_end_matches(['?', '？', '。']),
        "跨项目协调" | "谁在争用" | "看看跨项目排期" | "coordination" | "/coordinate"
    ) || index(raw).is_some()
        || decision(raw).is_some()
}

fn count(v: &Value) -> u64 {
    v.as_u64().unwrap_or_default()
}

fn describe(row: &Value) -> String {
    let mut lines = vec![format!(
        "{} #{} · {}",
        view::visible(text(&row["name"])),
        text(&row["agent"]),
        tr("shared resource conflict", "跨项目争用")
    )];
    for request in items(&row["requests"]) {
        lines.push(format!(
            "  {} · {} v{} · {} {} · {}",
            view::visible(text(&request["project"])),
            text(&request["order"]),
            request["version"],
            tr("priority", "优先级"),
            request["priority"],
            if request["phase"] == "running" {
                tr("running", "执行中")
            } else {
                tr("ready", "已就绪")
            }
        ));
    }
    lines.push(
        tr(
            "Wait · Current work finishes first. Priority and the last turn decide the queue.",
            "等待 · 先完成在途工作，再按项目优先级和上次轮转时间排队。",
        )
        .into(),
    );
    let c = &row["options"]["move"]["candidate"];
    lines.push(if c.is_object() {
        format!(
            "{} · {} · #{} {} → {} {} · {}",
            tr("Reorder", "调序"),
            view::visible(text(&c["project"])),
            text(&c["owner"]),
            text(&c["order"]),
            tr("before", "提前至"),
            text(&c["before"]),
            tr(
                "another owner can start first",
                "另一人可先开工，项目优先级不变"
            )
        )
    } else {
        tr(
            "Reorder · No other ready owner can move ahead.",
            "调序 · 暂无可提前的其他人选。",
        )
        .into()
    });
    lines.push(
        tr(
            "Staff · Request another seat. Requires separate permission and budget.",
            "补员 · 可向负责人提出增援，另核对委托池和额度。",
        )
        .into(),
    );
    let review = &row["review"];
    if review.is_object() {
        let choice = match text(&review["choice"]) {
            "wait" => tr("wait", "等待"),
            "move" => tr("reorder", "调序"),
            "staff" => tr("staffing", "补员"),
            _ => "",
        };
        let status = match text(&review["status"]) {
            "reviewing" => tr("Checking", "核对中"),
            "applied" if review["mode"] == "automatic" => {
                tr("Applied by manager", "总经理已自动执行")
            }
            "applied" => tr("Confirmed and applied", "已确认并执行"),
            "pending" => tr("Awaiting your decision", "等待你确认"),
            "withdrawn" => tr("Withdrawn", "已撤回"),
            "unavailable" => tr(
                "Manager unavailable. You or a leader can continue.",
                "总经理不可用，0 号或负责人可继续处理。",
            ),
            "stale" => tr("Changed. Check current work.", "排期已变，请核对当前工单。"),
            "observation" => tr("Observation only", "仅观察"),
            _ => tr("Suggestion", "建议"),
        };
        lines.push(format!("{status} · {choice}"));
        if review["contact"].is_object() {
            lines.push(
                match text(&review["contact"]["availability"]) {
                    "available" => tr("Member reported available", "成员回复空闲"),
                    "busy" => tr("Member reported busy", "成员回复忙碌"),
                    _ if review["contact"]["status"] == "mailbox_full" => {
                        tr("Member inbox full", "成员收件箱已满")
                    }
                    _ => tr(
                        "Asked the member. Waiting for a reply.",
                        "已询问成员，等待答复。",
                    ),
                }
                .into(),
            );
        }
    }
    lines.join("\n")
}

fn render(v: &Value) -> String {
    if v["status"] != "active" {
        return tr(
            "No current manager. Open Work to decide or ask the project leader.",
            "当前没有有效的总经理任命。可在工作台处理工单，或直接联系项目负责人。",
        )
        .into();
    }
    let mut lines = vec![format!(
        "{} #{} · {} {} · {} {}",
        tr("Manager", "总经理"),
        text(&v["author"]),
        tr("term", "任期"),
        v["epoch"],
        tr("level", "授权级别"),
        v["level"]
    )];
    let conflicts = items(&v["conflicts"]);
    if conflicts.is_empty() {
        lines.push(
            tr(
                "No competing demand in scope.",
                "委托范围内暂无跨项目争用。",
            )
            .into(),
        )
    }
    for (i, row) in conflicts.iter().enumerate() {
        lines.push(format!("{}. {}", i + 1, describe(row)));
        if row["review"]["status"] == "pending" {
            let n = i + 1;
            lines.push(if tr("en", "zh") == "zh" {
                format!("Esc 返回，输入「确认调序第{n}项」或「撤回调序第{n}项」核对。")
            } else {
                format!("Esc · Type “apply reorder {n}” or “withdraw reorder {n}” to review.")
            });
        }
        if row["review"].is_null() {
            lines.push(if tr("en", "zh") == "zh" {
                format!("Esc 返回，输入「请总经理核对第{}项」预览。", i + 1)
            } else {
                format!("Esc · Type “review conflict {}” for a preview.", i + 1)
            });
        }
    }
    for p in items(&v["projects"]) {
        let counts = &p["counts"];
        lines.push(format!(
            "{} v{} · {} {} · {} {} · {} {} · {} {}",
            view::visible(text(&p["project"])),
            p["version"],
            tr("Open", "未结"),
            p["open"],
            tr("Normal wait", "正常等待"),
            count(&counts["normal_wait"]),
            tr("For leader", "待负责人"),
            count(&counts["leader_action"]),
            tr("For you", "待你决定"),
            count(&counts["user_action"])
        ));
        for item in items(&p["examples"])
            .iter()
            .filter(|v| v["kind"] == "leader_action")
        {
            lines.push(format!(
                "  {} · #{} · {}",
                text(&item["order"]),
                text(&p["leader"]),
                work::label(text(&item["next"]))
            ));
        }
    }
    for person in items(&v["loads"]) {
        let load = items(&person["assignments"])
            .iter()
            .map(|a| {
                let n: u64 = a["counts"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .map(count)
                    .sum();
                format!("{} × {n}", view::visible(text(&a["project"])))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(format!(
            "{} #{} · {load}",
            view::visible(text(&person["name"])),
            text(&person["agent"])
        ));
    }
    lines.join("\n")
}

fn change_label(code: &str) -> &str {
    match code {
        "epoch" => tr("term", "任期"),
        "authority" => tr("authorization", "授权"),
        "manager" => tr("manager configuration", "总经理配置"),
        "available" => tr("runtime availability", "宿主可用性"),
        "boards" => tr("board version", "看板版本"),
        "instance" => tr("project instance", "项目实例"),
        "leaders" => tr("leadership", "负责人"),
        "people" => tr("people or workload", "人员或负载"),
        "budgets" => tr("budget or staffing pool", "额度或委托池"),
        "candidate" => tr("alternative", "候选工单"),
        "expired" => tr("expired", "提案过期"),
        "demand" => tr("competing work", "争用状态"),
        _ => tr("work state", "工作状态"),
    }
}

fn receipt(v: &Value) -> String {
    match text(&v["status"]) {
        "stale" => {
            let changes = items(&v["changed"])
                .iter()
                .map(|c| change_label(text(c)))
                .collect::<Vec<_>>()
                .join(" · ");
            let next = if v["replacement"].is_object() {
                tr(
                    "A new proposal needs a separate confirmation.",
                    "已按当前排期生成新提案，请重新确认。",
                )
            } else {
                tr(
                    "You or a leader can continue from Work.",
                    "0 号或负责人可在工作台继续处理。",
                )
            };
            format!(
                "{} {changes}\n{next}\n",
                tr("Not applied. Changed", "未执行，已变化的内容包括")
            )
        }
        "withdrawn" => tr(
            "Proposal withdrawn. Queue unchanged.\n",
            "提案已撤回，排期未变。\n",
        )
        .into(),
        "applied" => format!(
            "{} {} · {} v{}\n",
            if v["mode"] == "automatic" {
                tr("Manager reordered", "总经理已自动调序")
            } else {
                tr("Reordered", "已确认调序")
            },
            view::visible(text(&v["candidate"]["project"])),
            text(&v["candidate"]["order"]),
            v["version"]
        ),
        "unavailable" => tr(
            "Manager unavailable. You or a leader can continue.\n",
            "总经理不可用，0 号或负责人可继续处理。\n",
        )
        .into(),
        _ => String::new(),
    }
}

impl App {
    pub(super) async fn coordination_action(
        &mut self,
        client: &AdminClient,
        op: Op,
        value: &str,
    ) -> Result<()> {
        let stale = || tr("Open coordination again.", "请重新查看跨项目协调。").to_owned();
        let mut status = String::new();
        if op == Op::Coordinate {
            let (preview, request) = self.coordination.pending.take().ok_or_else(stale)?;
            if preview != value {
                return Err(stale());
            }
            let result = client.director(request).await?;
            status = receipt(&result);
        } else if let Some((idx, approve)) = decision(value) {
            let v = &self.coordination.view;
            let row = &v["conflicts"][idx];
            let plan = &row["review"];
            if plan["status"] != "pending"
                || !plan["proposal_id"].is_string()
                || plan["epoch"] != v["epoch"]
            {
                return Err(stale());
            }
            let candidate = &plan["candidate"];
            let project = text(&candidate["project"]);
            let preview = format!(
                "{}\n{} v{} · {} #{}\n{} → {} {}\n{} {} · {} #{}",
                if approve {
                    tr(
                        "Move one ready order forward? The existing run grant may incur charges.",
                        "确认提前一项就绪工单？已有运行授权可能产生费用。",
                    )
                } else {
                    tr(
                        "Withdraw the proposal without changing the queue?",
                        "确认撤回提案并保持原排期？",
                    )
                },
                view::visible(project),
                plan["boards"][project]["version"],
                tr("Owner", "执行人"),
                text(&candidate["owner"]),
                text(&candidate["order"]),
                tr("before", "排到以下工单之前"),
                text(&candidate["before"]),
                tr("Term", "任期"),
                v["epoch"],
                tr("Manager", "总经理"),
                text(&v["author"])
            );
            let req = json!({"action":"coordination.decide","epoch":v["epoch"],"problem":row["problem"],
                "proposal_id":plan["proposal_id"],"approve":approve});
            self.coordination.pending = Some((preview.clone(), req));
            self.dialog = Some(Dialog::Confirm(Op::Coordinate, preview));
            self.composer.draft.sent(Action::Write, value);
            return Ok(());
        } else if let Some(index) = index(value) {
            let v = &self.coordination.view;
            let row = &v["conflicts"][index];
            if !row["problem"].is_string() || !row["review"].is_null() {
                return Err(stale());
            }
            let contact = if v["contact"] == true {
                tr(
                    "May send one availability question.",
                    "可能向该成员发送一次排期询问。",
                )
            } else {
                ""
            };
            let preview = format!(
                "{} {} {}\n{}",
                tr(
                    "Run the appointed manager once? This may cost credits.",
                    "调用一次已任命的总经理核对？可能消耗额度。"
                ),
                contact,
                if v["level"] == 2 {
                    tr(
                        "One verified reorder may run automatically.",
                        "二级授权可能自动执行一次已核对的调序。",
                    )
                } else {
                    ""
                },
                describe(row)
            );
            let req =
                json!({"action":"coordination.review","problem":row["problem"],"epoch":v["epoch"]});
            self.coordination.pending = Some((preview.clone(), req));
            self.dialog = Some(Dialog::Confirm(Op::Coordinate, preview));
            self.composer.draft.sent(Action::Write, value);
            return Ok(());
        }
        let v = client
            .director(json!({"action":"coordination.list"}))
            .await?;
        self.dialog = Some(Dialog::Notice(format!("{status}{}", render(&v))));
        self.coordination.view = v;
        if op == Op::Coordination && !value.is_empty() {
            self.composer.draft.sent(Action::Write, value)
        }
        Ok(())
    }
}
