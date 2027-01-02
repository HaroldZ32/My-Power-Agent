//! The organisation view is deliberately local. Only the selected conflict
//! asks the appointed adviser within the reviewed project relationship.
use super::*;

#[derive(Default)]
pub(super) struct Panel {
    view: Value,
    pending: Option<(String, Value)>,
}

fn count(v: &Value) -> u64 {
    v.as_u64().unwrap_or_default()
}

fn shared_pair(scope: &Value) -> String {
    let projects = items(&scope["projects"])
        .iter()
        .map(|p| view::visible(text(&p["project"])))
        .collect::<Vec<_>>()
        .join(" ↔ ");
    format!(
        "{} · #{} · {} #{} · {} {}",
        projects,
        text(&scope["owner"]),
        tr("manager", "总经理"),
        text(&scope["manager"]),
        tr("term", "任期"),
        scope["epoch"]
    )
}

fn delegation_details(scope: &Value) -> String {
    let mut detail = shared_pair(scope);
    for project in items(&scope["projects"]) {
        detail.push_str(&format!(
            "\n{} · {}",
            view::visible(text(&project["project"])),
            view::visible(text(&project["instance"]))
        ));
    }
    detail
}

fn priority_option(page: &Value, row: &Value) -> Option<Value> {
    let requests = items(&row["requests"]);
    let expires = page["priority"]["offer_until_ms"].as_i64()?;
    if page["level"] != 2
        || row["manager_in_scope"] != true
        || requests.len() != 2
        || requests[0]["instance"] == requests[1]["instance"]
        || items(&page["priority"]["items"])
            .iter()
            .any(|p| p["status"] != "preview" && p["scope"]["owner"] == row["agent"])
    {
        return None;
    }
    Some(
        json!({"action":"coordination.priority.preview","owner":row["agent"],
        "epoch":page["epoch"],"instances":[requests[0]["instance"],requests[1]["instance"]],
        "strategy":"shared_heads_once","expires_ms":expires}),
    )
}

#[test]
fn cross_once_console_proposes_only_the_visible_pair_and_offered_expiry() {
    let mut page = json!({"level":2,"epoch":7});
    let mut row = json!({"manager_in_scope":true,"agent":"42","requests":[
        {"instance":"uid-a","project":"A"},{"instance":"uid-b","project":"B"}]});
    assert!(priority_option(&page, &row).is_none());
    page["priority"] = json!({"items":[],"offer_until_ms":1000});
    assert_eq!(
        priority_option(&page, &row),
        Some(json!({
        "action":"coordination.priority.preview","owner":"42","epoch":7,
        "instances":["uid-a","uid-b"],"strategy":"shared_heads_once","expires_ms":1000}))
    );
    page["priority"]["items"] = json!([{"status":"active","scope":{"owner":"42"}}]);
    assert!(priority_option(&page, &row).is_none());
    page["priority"]["items"] = json!([]);
    row["manager_in_scope"] = json!(false);
    assert!(priority_option(&page, &row).is_none());
    row["manager_in_scope"] = json!(true);
    row["requests"]
        .as_array_mut()
        .unwrap()
        .push(json!({"instance":"uid-c"}));
    assert!(priority_option(&page, &row).is_none());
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
            "Staff · Review a new appointment. No automatic reassignment.",
            "补员 · 核对新增任职，不自动转交任务。",
        )
        .into(),
    );
    let review = &row["review"];
    if review.is_object() {
        let choice = match text(&review["choice"]) {
            "wait" => tr("wait", "等待"),
            "move" => tr("reorder", "调序"),
            "move_once" => tr("one claim", "同项目一次领取"),
            "cross_once" => tr("one cross-project claim", "跨项目一次领取"),
            "staff" => tr("staffing", "补员"),
            _ => "",
        };
        let status = match text(&review["status"]) {
            "reviewing" => tr("Checking", "核对中"),
            "applied"
                if matches!(
                    text(&review["mode"]),
                    "automatic" | "automatic_once" | "automatic_cross_once"
                ) =>
            {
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
        if review["choice"] == "cross_once" {
            let pair = &review["candidate"];
            lines.push(format!(
                "{} {} · {} {}",
                tr("Prefer", "优先"),
                view::visible(text(&pair["preferred"]["project"])),
                tr("May delay", "可能推迟"),
                view::visible(text(&pair["deferred"]["project"]))
            ));
            if review["status"] == "suggestion" {
                lines.push(
                    if review["next"] == "next_claim" {
                        tr("Rechecked at claim time.", "领取时将再次核对。")
                    } else {
                        tr("No matching local delegation.", "暂无匹配的本机委托。")
                    }
                    .into(),
                );
            }
        }
        if review["contact"].is_object() {
            lines.push(
                match text(&review["contact"]["availability"]) {
                    "available" => tr("Member reported available", "成员回复空闲"),
                    "busy" => tr("Member reported busy", "成员回复忙碌"),
                    _ if review["contact"]["status"] == "unknown" => {
                        tr("Willingness unknown", "本人意愿未知")
                    }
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
    let mut lines = if v["status"] != "active" {
        vec![tr(
            "No current manager. You can decide here.",
            "无有效总经理任命，你可以在此决定。",
        )
        .into()]
    } else {
        vec![format!(
            "{} #{} · {} {} · {} {}",
            tr("Manager", "总经理"),
            text(&v["author"]),
            tr("term", "任期"),
            v["epoch"],
            tr("level", "授权级别"),
            v["level"]
        )]
    };
    lines.push(
        tr(
            "Scheduling uses board and claim records. Private messages stay private.",
            "排期依据看板和领取记录，私信内容不会转达。",
        )
        .into(),
    );
    for permission in items(&v["priority"]["items"])
        .iter()
        .filter(|p| p["status"] != "preview")
    {
        lines.push(format!(
            "{} · {} · {}",
            if permission["status"] == "active" {
                tr("One delegated exchange", "已委托一次调序")
            } else {
                tr("Inactive delegation", "委托已失效")
            },
            shared_pair(&permission["scope"]),
            conversation::time_label(permission["expires_ms"].as_i64().unwrap_or_default())
        ));
    }
    let conflicts = items(&v["conflicts"]);
    if conflicts.is_empty() {
        lines.push(tr("No competing demand.", "暂无跨项目争用。").into())
    }
    for (i, row) in conflicts.iter().enumerate() {
        lines.push(format!("{}. {}", i + 1, describe(row)));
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
                let state = match text(&a["schedule"]) {
                    "paused" => tr("paused", "已暂停"),
                    "running" => tr("claimed", "已领取"),
                    "ready" => tr("ready", "可排队"),
                    _ => tr("no ready work", "无就绪工单"),
                };
                format!("{} × {n} · {state}", view::visible(text(&a["project"])))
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
        "mandates" => tr("authority or staffing pool", "职责范围或补员候选池"),
        "candidate" => tr("alternative", "候选工单"),
        "cross_once" => tr("one-time project order", "跨项目单次调序"),
        "revoked" => tr("delegation revoked", "调序委托已撤销"),
        "expired" => tr("expired", "提案过期"),
        "demand" => tr("competing work", "争用状态"),
        _ => tr("work state", "工作状态"),
    }
}

fn receipt(v: &Value) -> String {
    match text(&v["status"]) {
        "active" if v["scope"]["strategy"] == "shared_heads_once" => tr(
            "One exchange permitted. No work has been claimed by this permission.\n",
            "已授权一次调序，授权本身不会领取工作。\n",
        )
        .into(),
        "revoked" => tr(
            "Delegation revoked. Existing claims are unchanged.\n",
            "已撤销委托，已领取的工作不变。\n",
        )
        .into(),
        "inactive" => tr(
            "No active delegation remains for this receipt.\n",
            "这份回执对应的委托已失效。\n",
        )
        .into(),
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

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Pick {
    Wait(usize),
    Move(usize),
    Add(usize, usize),
    Ask(usize),
    Decide(usize, bool),
    Priority(usize),
    Revoke(usize),
}

pub(super) fn impact(summary: &Value, action: &str) -> Vec<String> {
    let mut lines = vec![format!(
        "{} #{} · {}",
        view::visible(text(&summary["name"])),
        text(&summary["agent"]),
        tr("Cross-project scheduling", "跨项目协调")
    )];
    for req in items(&summary["requests"]) {
        lines.push(format!(
            "{} · {} v{} · {} {} · {}",
            view::visible(text(&req["project"])),
            text(&req["order"]),
            req["version"],
            tr("priority", "优先级"),
            req["priority"],
            if req["phase"] == "running" {
                tr("running", "执行中")
            } else {
                tr("ready", "已就绪")
            }
        ));
    }
    match action {
        "move" => {
            let c = &summary["candidate"];
            let project = text(&c["project"]);
            lines.push(format!(
                "{} {} v{} · {} → {}",
                tr("Reorder", "调序"),
                view::visible(project),
                summary["boards"][project]["version"],
                c["from"],
                c["position"]
            ));
            lines.push(format!(
                "{} #{} · {} {}",
                view::visible(text(&summary["owner_name"])),
                text(&c["owner"]),
                view::visible(text(&summary["outcome"])),
                text(&c["order"])
            ));
            lines.push(format!(
                "{} {} {}",
                tr("before", "排到以下工单之前"),
                view::visible(text(&summary["before_outcome"])),
                text(&c["before"])
            ));
            lines.push(format!(
                "{} · {} · {}",
                text(&summary["runtime"]["harness"]),
                summary["runtime"]["model"]
                    .as_str()
                    .map(view::visible)
                    .unwrap_or_else(|| tr("default model", "默认模型").into()),
                summary["account"]
                    .as_str()
                    .map(view::visible)
                    .unwrap_or_else(|| tr("current account", "当前账号").into())
            ));
            lines.push(
                tr(
                    "Project priority and active runs stay unchanged.",
                    "项目优先级和在途任务不变。",
                )
                .into(),
            );
        }
        "wait" => lines.push(
            tr(
                "Wait by priority and last turn. Existing queues stay unchanged.",
                "等待 · 按优先级与上次轮转排队，不更改现有队列。",
            )
            .into(),
        ),
        _ => lines.push(
            tr(
                "Add one member. No reassignment or priority change.",
                "增援一人，不转交原任务，不改优先级。",
            )
            .into(),
        ),
    }
    lines
}

pub(super) fn result(item: &Value) -> String {
    if item["action"] == "move" {
        format!(
            "{} {} · {} → {} · v{}",
            tr("Reordered", "已确认调序"),
            view::visible(text(&item["project"])),
            text(&item["order"]),
            text(&item["before"]),
            item["version"]
        )
    } else {
        format!(
            "{} #{} · {}",
            view::visible(text(&item["name"])),
            text(&item["agent"]),
            tr("Waiting · schedule unchanged", "等待 · 排期未变")
        )
    }
}

impl App {
    pub(super) fn conflict_menu(&mut self) {
        let mut options = vec![];
        for (index, permission) in items(&self.coordination.view["priority"]["items"])
            .iter()
            .enumerate()
        {
            if permission["status"] != "preview" {
                options.push((
                    format!(
                        "{} · {}",
                        tr("Revoke delegation", "撤销调序委托"),
                        shared_pair(&permission["scope"])
                    ),
                    composer::Choice::Perform(Op::Conflict(Pick::Revoke(index))),
                ));
            }
        }
        for (i, row) in items(&self.coordination.view["conflicts"])
            .iter()
            .enumerate()
        {
            let mut add = |title: String, pick: Pick| {
                options.push((
                    format!(
                        "{}  {title} · {} #{}",
                        i + 1,
                        view::visible(text(&row["name"])),
                        text(&row["agent"])
                    ),
                    composer::Choice::Perform(Op::Conflict(pick)),
                ))
            };
            add(
                tr("Wait · keep current queue", "等待 · 维持原排期").into(),
                Pick::Wait(i),
            );
            let c = &row["options"]["move"]["candidate"];
            if row["review"]["status"] == "pending" && row["manager_in_scope"] == true {
                add(
                    tr("Reorder · review proposal", "调序 · 核对经理提案").into(),
                    Pick::Decide(i, true),
                );
                add(
                    tr("Withdraw · no reorder", "撤回 · 不执行调序").into(),
                    Pick::Decide(i, false),
                );
            } else if c.is_object() {
                add(
                    format!(
                        "{} {} · #{} {}",
                        tr("Reorder", "调序"),
                        view::visible(text(&c["project"])),
                        text(&c["owner"]),
                        text(&c["order"])
                    ),
                    Pick::Move(i),
                );
            }
            for (j, name) in items(&row["options"]["staff"]["projects"])
                .iter()
                .enumerate()
            {
                add(
                    format!(
                        "{} {} · {}",
                        tr("Staff", "补员"),
                        view::visible(text(name)),
                        tr("review seats first", "先核对人选")
                    ),
                    Pick::Add(i, j),
                );
            }
            if row["manager_in_scope"] == true && row["review"].is_null() {
                add(tr("Ask manager", "请总经理核对").into(), Pick::Ask(i));
            }
            if priority_option(&self.coordination.view, row).is_some() {
                add(
                    tr(
                        "Delegate one exchange · up to 15 min",
                        "委托一次跨项目调序 · 最长 15 分钟",
                    )
                    .into(),
                    Pick::Priority(i),
                );
            }
        }
        self.composer.menu = Some(composer::Search {
            contacts: true,
            mention: false,
            query: String::new(),
            selected: 0,
            options,
        });
    }

    async fn conflict_pick(&mut self, client: &AdminClient, pick: Pick) -> Result<()> {
        let stale = || {
            tr(
                "Scheduling changed. Review it again.",
                "排期已变，请重新核对。",
            )
            .to_string()
        };
        let idx = match pick {
            Pick::Wait(n) | Pick::Move(n) | Pick::Add(n, _) => n,
            _ => return Err(stale()),
        };
        let row = &self.coordination.view["conflicts"][idx];
        let summary = client
            .director(json!({"action":"coordination.preview","problem":row["problem"]}))
            .await?;
        if summary["problem"] != row["problem"] {
            return Err(stale());
        }
        match pick {
            Pick::Wait(_) => {
                self.dialog = Some(Dialog::Notice(impact(&summary, "wait").join("\n")));
            }
            Pick::Move(_) => {
                if summary["candidate"] != row["options"]["move"]["candidate"]
                    || summary["runnable"] != true
                {
                    return Err(stale());
                }
                let preview = impact(&summary, "move").join("\n");
                let req = json!({"action":"coordination.move","problem":row["problem"],"review_id":summary["review_id"],
                    "request_id":mint_random_hex(16).map_err(|e|e.to_string())?});
                self.coordination.pending = Some((preview.clone(), req));
                self.dialog = Some(Dialog::Confirm(Op::Coordinate, preview));
            }
            Pick::Add(_, which) => {
                let name = row["options"]["staff"]["projects"][which]
                    .as_str()
                    .ok_or_else(stale)?;
                let link = json!({"view":"staff","project":name,"instance":summary["boards"][name]["instance"]});
                self.open_activity(client, &link).await?;
            }
            _ => return Err(stale()),
        }
        Ok(())
    }

    pub(super) async fn coordination_action(
        &mut self,
        client: &AdminClient,
        op: Op,
        value: &str,
    ) -> Result<()> {
        let stale = || tr("Open coordination again.", "请重新查看跨项目协调。").to_owned();
        if let Op::Conflict(pick @ (Pick::Priority(_) | Pick::Revoke(_))) = op {
            let page = &self.coordination.view;
            let (preview, request) = match pick {
                Pick::Priority(i) => {
                    let req = priority_option(page, &page["conflicts"][i]).ok_or_else(stale)?;
                    let review = client.director(req).await?;
                    if review["status"] != "preview" || !review["review_id"].is_string() {
                        return Err(stale());
                    }
                    let until =
                        conversation::time_label(review["expires_ms"].as_i64().ok_or_else(stale)?);
                    let detail = format!("{}\n{}\n{} {until}\n{}",
                        tr("Delegate one exchange of new work?", "允许总经理跨项目调整一次新工作领取顺序？"),
                        delegation_details(&review["scope"]),tr("Expires","到期"),
                        tr("Either project may go first and delay the other. Current claims and priorities stay unchanged. Revoke here or restart to end the delegation.",
                            "两个项目都可能先领，另一项可能推迟。已领取工作和长期优先级不变。可在此撤销，重启后自动失效。"));
                    (
                        detail,
                        json!({"action":"coordination.priority.grant","review_id":review["review_id"]}),
                    )
                }
                Pick::Revoke(i) => {
                    let permission = &page["priority"]["items"][i];
                    if !permission["review_id"].is_string() {
                        return Err(stale());
                    }
                    (
                        format!(
                            "{}\n{}",
                            tr("Revoke this delegation?", "撤销这项调序委托？"),
                            delegation_details(&permission["scope"])
                        ),
                        json!({"action":"coordination.priority.revoke","review_id":permission["review_id"]}),
                    )
                }
                _ => unreachable!(),
            };
            self.coordination.pending = Some((preview.clone(), request));
            self.dialog = Some(Dialog::Confirm(Op::Coordinate, preview));
            return Ok(());
        }
        let mut status = String::new();
        let approve = match op {
            Op::Conflict(Pick::Decide(i, approved)) => Some((i, approved)),
            _ => None,
        };
        let ask = match op {
            Op::Conflict(Pick::Ask(i)) => Some(i),
            _ => None,
        };
        if let Op::Conflict(pick @ (Pick::Wait(_) | Pick::Add(..) | Pick::Move(_))) = op {
            return self.conflict_pick(client, pick).await;
        }
        if op == Op::Coordinate {
            let (preview, request) = self.coordination.pending.take().ok_or_else(stale)?;
            if preview != value {
                return Err(stale());
            }
            let result = client.director(request).await?;
            status = receipt(&result);
        } else if let Some((idx, approve)) = approve {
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
                    tr("Move this ready order forward?", "确认提前这项就绪工单？")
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
            return Ok(());
        } else if let Some(index) = ask {
            let v = &self.coordination.view;
            let row = &v["conflicts"][index];
            if row["manager_in_scope"] != true
                || !row["problem"].is_string()
                || !row["review"].is_null()
            {
                return Err(stale());
            }
            let response=client.director(json!({"action":"coordination.review","problem":row["problem"],"epoch":v["epoch"]})).await?;
            status = receipt(&response);
        }
        let mut v = client
            .director(json!({"action":"coordination.owner"}))
            .await?;
        if v["cross_priority"] == true && client.uses_local_socket() {
            v["priority"] = client
                .director(json!({"action":"coordination.priority.list"}))
                .await?;
        }
        let page = format!("{status}{}", render(&v));
        self.dialog = Some(
            if items(&v["conflicts"]).is_empty()
                && items(&v["priority"]["items"])
                    .iter()
                    .all(|p| p["status"] == "preview")
            {
                Dialog::Notice(page)
            } else {
                Dialog::Coordination(page)
            },
        );
        self.coordination.view = v;
        Ok(())
    }
}
