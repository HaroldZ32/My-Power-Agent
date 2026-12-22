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

pub(super) fn command(raw: &str) -> bool {
    matches!(
        raw.trim_end_matches(['?', '？', '。']),
        "跨项目协调" | "谁在争用" | "看看跨项目排期" | "coordination" | "/coordinate"
    ) || index(raw).is_some()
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

impl App {
    pub(super) async fn coordination_action(
        &mut self,
        client: &AdminClient,
        op: Op,
        value: &str,
    ) -> Result<()> {
        let stale = || tr("Open coordination again.", "请重新查看跨项目协调。").to_owned();
        if op == Op::Coordinate {
            let (preview, request) = self.coordination.pending.take().ok_or_else(stale)?;
            if preview != value {
                return Err(stale());
            }
            client.director(request).await?;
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
                "{} {}\n{}",
                tr(
                    "Run the appointed manager once? This may cost credits.",
                    "调用一次已任命的总经理核对？可能消耗额度。"
                ),
                contact,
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
        self.dialog = Some(Dialog::Notice(render(&v)));
        self.coordination.view = v;
        if op == Op::Coordination && !value.is_empty() {
            self.composer.draft.sent(Action::Write, value)
        }
        Ok(())
    }
}
