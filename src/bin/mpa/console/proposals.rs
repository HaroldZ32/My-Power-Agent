//! The proposal stays in the composer. Ctrl+Y focuses one immutable review.
//! Neither pasting a confirmation nor pressing Enter commits a proposal.
use super::*;
mod drafts;
type Dispatch = Option<(Op, String)>;

fn person_label(v: &Value) -> String {
    format!("{} #{}", text(&v["name"]), text(&v["id"]))
}

fn runtime_label(v: &Value) -> String {
    let source = v["source_ref"]["source_id"]
        .as_str()
        .unwrap_or(tr("native login", "宿主登录"));
    let source = match v["source_ref"]["revision"].as_u64() {
        Some(rev) => format!("{source} r{rev}"),
        None => source.to_owned(),
    };
    let model = v["model"]
        .as_str()
        .unwrap_or(tr("host default", "宿主默认"));
    let mut s = format!("{} / {source} / {model}", text(&v["harness"]));
    if let Some(id) = v["profile_id"].as_str() {
        s.push_str(&format!(" · {id} r{}", v["revision"]));
    }
    if let Some(effort) = v["effort"].as_str() {
        s.push_str(&format!(" · {effort}"));
    }
    s
}

fn review_key(d: &Value) -> Value {
    json!({"project":d["project"],"expected_instance":d["instance"],"draft_id":d["draft_id"],
        "revision":d["revision"],"review_id":d["review_id"]})
}

fn choice_label(choice: &Value) -> String {
    if choice["need"].is_object() {
        staffing::summary(&choice["need"])
    } else if choice["identity"].is_string() {
        person_label(choice)
    } else {
        format!(
            "{} · {}",
            text(&choice["name"]),
            runtime_label(&choice["runtime"])
        )
    }
}

fn change_line(change: &Value) -> String {
    let field = match text(&change["field"]) {
        "version" => tr("Board revision", "看板版本"),
        "policy_version" => tr("Policy revision", "策略版本"),
        "automatic" => tr("Auto-run", "自动执行"),
        "may_start" => tr("May start work", "可能启动工作"),
        "remaining" => tr("Vacancies", "剩余缺口"),
        "identity" => tr("Same identity", "身份一致"),
        "availability" => tr("Availability", "可用性"),
        "queued" => tr("Queued", "排队"),
        "active" => tr("Running", "在跑"),
        "waiting" => tr("Waiting", "等待"),
        "blocked" => tr("Blocked", "阻塞"),
        "meetings" => tr("Meetings", "会议"),
        "name" => tr("Name", "姓名"),
        "valid" => tr("Valid review", "核对单有效"),
        "old" => tr("Current settings", "当前配置"),
        "pending" => tr("Pending settings", "待生效配置"),
        _ => tr("Proposed settings", "拟用配置"),
    };
    let label = |v: &Value| match v {
        Value::Object(_) => runtime_label(v),
        Value::Bool(true) => tr("Yes", "是").to_owned(),
        Value::Bool(false) => tr("No", "否").to_owned(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => "—".into(),
    };
    let who = change["agent"]
        .as_str()
        .map(|id| format!("#{id} "))
        .unwrap_or_default();
    format!(
        "{who}{field}  {} → {}",
        label(&change["old"]),
        label(&change["new"])
    )
}

fn reason(v: &Value) -> &str {
    match text(&v["reason"]) {
        "missing_leader" => tr(
            "Use /staff to select a leader.",
            "还没有负责人。请用 /staff 选人。",
        ),
        "no_staffing_need" | "unknown_staffing_need" | "stale_staffing_need" => tr(
            "No matching live staffing request. Refresh or cancel and open /staff.",
            "缺员申请不存在或已变化。请刷新，或取消后用 /staff 查看。",
        ),
        "choose_staffing_need" => tr("Select a staffing request.", "请选择要处理的缺员申请。"),
        "too_many_staffing_additions" => tr(
            "Choose fewer members than the remaining vacancies or fill them exactly.",
            "增补人数超过剩余缺口，请减少人数。",
        ),
        "choose_source" => tr("Select a login.", "请选择登录来源。"),
        "model_source_unavailable" => tr("Check this login and refresh.", "请核对登录来源后刷新。"),
        "name_required" => tr("Name the new person.", "请说明新成员叫什么。"),
        "insufficient_people" => tr(
            "Not enough available people. Wait or create a new person.",
            "空闲人选不足，可稍后刷新或指定新建一人。",
        ),
        "candidate_changed" => tr(
            "Availability changed. Refresh or choose again.",
            "人选或负载变化，请刷新或重新选人。",
        ),
        "unverified_member_list" => tr(
            "I could not verify every name. Use /staff to select the exact team.",
            "未能核实全部人选。请用 /staff 逐人选择。",
        ),
        "pi_effort_conflict" => tr(
            "The Pi model suffix and effort differ. Choose the base model and one level.",
            "Pi 模型后缀与强度不一致。请改选不带后缀的型号，再选一个强度。",
        ),
        "choose_member" => tr("Select a person.", "请选择人选。"),
        "runtime_changed" | "model_unavailable" | "no_compatible_runtime" => tr(
            "No matching configuration. Select another or open /model.",
            "没有匹配的配置，可另选或按 /model 管理。",
        ),
        "unknown_member" => tr(
            "No match. Check the name or use @.",
            "没有匹配人员，请核对姓名或使用 @。",
        ),
        "staffing_wait_for_run" => tr(
            "Wait for the current run to finish and refresh.",
            "当前执行还未收尾，请结束后刷新。",
        ),
        "effort_current_unknown" => tr(
            "Current level unknown. Choose an explicit level.",
            "当前档位未知，请明确指定档位。",
        ),
        "effort_limit" => tr(
            "No next level. Select a level or cancel.",
            "已到可用档位边界，请指定档位或取消。",
        ),
        "effort_unavailable" => tr(
            "Level unavailable. Choose an offered level or reset.",
            "此档位不可用，请改选可用档位或恢复默认。",
        ),
        "effort_unverified" => tr(
            "Cannot verify this effort. Choose another configuration.",
            "无法核实指定档位，请重新选择配置。",
        ),
        "read_only" => tr("Available people · read only", "可用人选 · 仅查询"),
        "progress" => tr(
            "Latest work · no activity means unknown",
            "工作进展 · 暂无记录时状态未知",
        ),
        "not_understood" => tr(
            "Try /staff or /model. Your text is intact.",
            "未理解，请用 /staff 或 /model，原话仍保留。",
        ),
        other => other,
    }
}

impl App {
    pub(super) fn proposal_active(&self) -> bool {
        matches!(
            text(&self.data["proposal"]["status"]),
            "choose" | "review" | "created"
        )
    }

    pub(super) fn review_proposal(&mut self) -> Dispatch {
        if self.data["local_answer"]["status"] == "drafts" {
            // The visible rows are choices, never an approval of a hidden draft.
            self.data["local_answer"] = Value::Null;
            return None;
        }
        let d = &self.data["proposal"];
        if d["status"] == "review" && d["review_id"].is_string() {
            self.composer.reviewed_proposal = Some(review_key(d));
            self.dialog = Some(Dialog::Confirm(Op::ApplyProposal, self.proposal_text(d)));
        } else if d["status"] == "created" {
            return Some((Op::Proposal, json!({"step":"refresh","project":self.project,"expected_instance":self.data["board"]["instance"],"draft_id":d["draft_id"],"revision":d["revision"]}).to_string()));
        } else if d.is_object() {
            self.dialog = Some(Dialog::Notice(self.proposal_text(d)));
        }
        None
    }

    fn proposal_text(&self, d: &Value) -> String {
        let view = &d["preview"];
        let mut lines = vec![format!(
            "{} · {} · r{}",
            self.project,
            text(&d["original"]),
            d["revision"]
        )];
        if !items(&d["changes"]).is_empty() {
            lines.push(tr("Changed since last review", "与上次核对相比").into());
            lines.extend(items(&d["changes"]).iter().map(change_line));
        }
        if d["created"].is_object() {
            lines.push(format!(
                "{} {}",
                tr("Identity created", "已建人"),
                person_label(&d["created"])
            ));
        }
        if d["status"] == "created" && d["receipt"]["kind"] == "profile" {
            lines.push(format!(
                "{} · {}",
                tr(
                    "Saved profile only · Ctrl+Y review next step",
                    "已单独保存实例，任职未变 · Ctrl+Y 核对下一步"
                ),
                runtime_label(&d["receipt"])
            ));
        } else if d["status"] == "created" {
            lines.push(
                tr(
                    "Not on team · Ctrl+Y review joining",
                    "未入组 · Ctrl+Y 核对入组",
                )
                .into(),
            );
        }
        if d["status"] == "cancelled" {
            lines.push(
                tr(
                    "Cancelled · completed steps retained",
                    "已取消 · 已办步骤保留",
                )
                .into(),
            );
        }
        let done = d["status"] == "done";
        if done {
            if let Some(id) = d["receipt_id"].as_str() {
                lines.push(format!(
                    "{} · {id}",
                    tr("Completed · receipt", "已完成 · 回执")
                ));
            } else if let Some(id) = items(&d["steps"])
                .last()
                .and_then(|s| s["request_id"].as_str())
            {
                lines.push(format!(
                    "{} · {id}",
                    tr("Completed · step", "已完成 · 步骤")
                ));
            } else {
                lines.push(tr("Completed", "已完成").into());
            }
        }
        if d["status"] == "choose" {
            lines.push(format!(
                "{} · {}",
                reason(d),
                tr("Ctrl+K · Choose or refresh", "Ctrl+K · 选择或复核")
            ));
            for (i, choice) in items(&d["choices"]).iter().enumerate() {
                lines.push(format!("{}. {}", i + 1, choice_label(choice)));
            }
        }
        if d["status"] == "choose" && !items(&d["available_levels"]).is_empty() {
            lines.push(format!(
                "{}  {}",
                tr("Available levels", "可选档位"),
                items(&d["available_levels"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" · ")
            ));
        }
        let view = if done { &d["receipt"] } else { view };
        if view["need"].is_object() {
            lines.push(staffing::summary(&view["need"]));
            if view["remaining_after"] == 0 {
                lines.push(
                    tr(
                        "Clears this staffing wait only. Other holds remain.",
                        "本次补齐，只解除这条缺员等待，其余阻塞保留。",
                    )
                    .into(),
                );
            } else if let Some(n) = view["remaining_after"].as_u64() {
                lines.push(format!(
                    "{} {n}",
                    tr("Still waiting after this change", "本次后仍需等待，尚缺")
                ));
            }
        } else if d["need"].is_object() {
            lines.push(staffing::summary(&d["need"]));
        } else if d["other_needs"].as_u64().is_some_and(|n| n > 0) && view["kind"] == "team" {
            lines.push(
                tr(
                    "Open staffing requests stay pending. Use /staff to address one.",
                    "已有缺员申请仍将等待。要补申请可用 /staff。",
                )
                .into(),
            );
        }
        if view["kind"] == "profile" {
            lines.push(format!(
                "{} · {}\n{}",
                tr("Save a separate profile", "单独保存新实例"),
                runtime_label(&view["runtime"]),
                tr(
                    "Assignments need separate approval. No work starts.",
                    "分配需另行确认，此步不启动工作。"
                )
            ));
        }
        if view["kind"] == "people" {
            lines.push(tr("New contacts · join separately", "新建人员 · 另行核对入组").into());
            for person in items(&view["people"]) {
                lines.push(person_label(person))
            }
        }
        if view["kind"] == "person" {
            lines.push(format!(
                "1. {} {} #{}\n2. {} · {}",
                tr("Create identity", "创建身份"),
                text(&view["name"]),
                text(&view["agent"]),
                tr("Join separately", "另行核对入组"),
                runtime_label(&d["runtime"])
            ));
        }
        if view["kind"] == "team" {
            lines.push(format!(
                "{} #{} · {}",
                tr("Leader", "负责人"),
                text(&view["leader"]),
                tr("Other seats unchanged", "其余任职保持不变")
            ));
            for row in items(&view["team"])
                .iter()
                .filter(|p| p["on_team"] == false)
            {
                lines.push(format!(
                    "+ {} · {} · {}",
                    person_label(row),
                    text(&row["availability"]),
                    runtime_label(&row["runtime"])
                ));
                if done && row["runtime"].is_object() {
                    lines.push(models::saved_effort(&row["runtime"]));
                }
            }
        }
        for effect in items(&view["effects"]) {
            if effect["pending"].is_object() {
                lines.push(format!(
                    "#{} · {} · {}",
                    text(&effect["agent"]),
                    tr("Replaces pending change", "将替换待生效设置"),
                    runtime_label(&effect["pending"])
                ));
            }
            lines.push(format!(
                "#{}  {} → {} · {} · {}",
                text(&effect["agent"]),
                runtime_label(&effect["old"]),
                runtime_label(&effect["new"]),
                match text(&effect["source"]) {
                    "preference" => tr("Personal preference", "个人偏好"),
                    "project_default" => tr("Project role default", "职位默认"),
                    "global_default" => tr("Global default", "全局默认"),
                    "host_default" => tr("Host default", "宿主默认"),
                    "profile" => tr("Profile", "模型实例"),
                    _ => tr("Explicit", "本次选择"),
                },
                if effect["after_run"].is_string() {
                    tr("after this run", "在途结束后")
                } else {
                    tr("next run", "下次启动")
                }
            ));
            if done && view["kind"] == "runtime" && effect["new"].is_object() {
                lines.push(models::saved_effort(&effect["new"]));
            }
        }
        if d["status"] == "review" {
            for evidence in items(&d["evidence"]) {
                lines.push(format!(
                    "{} · {} {} · {}",
                    tr("Level support", "档位依据"),
                    text(&evidence["harness"]),
                    text(&evidence["host_version"]),
                    text(&evidence["method"])
                ));
            }
            if let Some(verified) = d["basis"]["verified_submissions"]
                .as_u64()
                .filter(|_| items(&view["added"]).len() == 1)
            {
                lines.push(format!(
                    "{} · {} {verified}",
                    match text(&d["basis"]["default"]) {
                        "project_default" => tr("Project role default", "职位默认"),
                        "global_default" => tr("Global default", "全局默认"),
                        "host_default" => tr("Host default", "宿主默认"),
                        _ => tr("Suggested profile", "建议实例"),
                    },
                    tr("verified submissions on this profile", "此配置已核实提交数")
                ));
            }
        }
        if d["status"] == "review" && matches!(text(&view["kind"]), "team" | "runtime") {
            lines.push(
                if d["may_start"] == true {
                    tr(
                        "Existing authorization may start paid work immediately.",
                        "现有授权可能立即启动工作并计费。",
                    )
                } else {
                    tr(
                        "Auto-run off · no new goal or grant",
                        "自动执行关闭 · 不新增工单或授权",
                    )
                }
                .into(),
            );
        }
        lines.join("\n")
    }

    pub(super) fn proposal_summary(&self) -> Option<String> {
        let answer = &self.data["local_answer"];
        if answer["status"] == "drafts" {
            return Some(drafts::display(answer));
        }
        if answer["reason"] == "work" {
            return Some(answers::summary(answer));
        }
        if answer.is_object() {
            let choose = answer["reason"] == "choose_member" && self.capability("work.links.v1");
            let heading = if choose {
                tr("Open the member from related work.", "从关联工作打开成员。")
            } else {
                reason(answer)
            };
            let mut out = vec![heading.to_owned()];
            for row in items(&answer["people"]).iter().take(6) {
                out.push(format!(
                    "{} · {}",
                    person_label(row),
                    text(&row["availability"])
                ));
            }
            if answer["topic"] == "attention" {
                out.push(
                    if items(&answer["cards"]).is_empty() {
                        tr("No tasks currently need attention.", "暂无需关注的工单。")
                    } else {
                        tr("Tasks needing attention", "需关注的工单")
                    }
                    .into(),
                );
            }
            for card in items(&answer["cards"]).iter().take(3) {
                out.push(conversation::cards::progress(card));
            }
            if choose || (answer["reason"] == "progress" && self.capability("work.links.v1")) {
                out.push(tr("Ctrl+O Open related work", "Ctrl+O 打开关联工作").into());
            }
            return Some(out.join("\n"));
        }
        let d = &self.data["proposal"];
        if !d.is_object() {
            return None;
        }
        let mut summary = self.proposal_text(d);
        if d["status"] == "review" {
            summary.push_str(tr(
                "\nCtrl+Y Review · Ctrl+K Draft controls",
                "\nCtrl+Y 核对 · Ctrl+K 草案操作",
            ));
        }
        if d["status"] == "choose" {
            summary.push_str(tr(
                "\nCtrl+Y Details · /staff Manual",
                "\nCtrl+Y 详情 · /staff 手选",
            ));
        }
        if self.capability("work.links.v1") && d["instance"].is_string() {
            summary.push_str(tr("\nCtrl+O Open related work", "\nCtrl+O 打开关联工作"));
        }
        if self.capability("secretary.drafts.multiple.v1") && self.proposal_active() {
            summary.push_str(tr(
                "\nCtrl+K · Defer or resume a draft",
                "\nCtrl+K · 暂缓或恢复草案",
            ));
        }
        Some(summary)
    }

    /// A previous result is evidence only. Never install it as the current
    /// editable draft, a selected candidate, or authority to apply a change.
    pub(super) async fn draft_receipt(&mut self, client: &AdminClient, key: &str) -> Result<()> {
        let instance = self.data["board"]["instance"]
            .as_str()
            .ok_or("stale_project_instance")?;
        let reply = client
            .secretary(json!({"action":"draft","step":"receipt",
            "request_id":key,"project":self.project,"expected_instance":instance}))
            .await?;
        // Old records omit the key in the body. Lookup is restricted to
        // (instance, owner, key) and any embedded scope must also agree.
        if reply["instance"] != instance
            || reply.get("project").is_some_and(|v| v != &self.project)
            || reply.get("request_id").is_some_and(|v| v != key)
        {
            return Err("stale_draft_receipt".into());
        }
        self.dialog = Some(Dialog::Receipt(format!(
            "{}\n{reply:#}",
            view::visible(key)
        )));
        Ok(())
    }

    pub(super) async fn proposal_action(
        &mut self,
        client: &AdminClient,
        op: Op,
        raw: String,
    ) -> Result<()> {
        let current = &self.data["proposal"];
        let mut request = json!({"action":"draft","project":self.project,"expected_instance":self.data["board"]["instance"]});
        let recovering = self.composer.pending_proposal.is_some();
        if let Some(prior) = &self.composer.pending_proposal {
            request["step"] = json!("receipt");
            request["request_id"] = prior["request_id"].clone();
        } else {
            request["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
            if self.proposal_active() {
                request["draft_id"] = current["draft_id"].clone();
                request["revision"] = current["revision"].clone();
            }
            if op == Op::ApplyProposal {
                if current["status"] != "review"
                    || self.composer.reviewed_proposal.take() != Some(review_key(current))
                    || current["instance"] != request["expected_instance"]
                    || current["project"] != request["project"]
                {
                    return Err("stale_draft_revision".into());
                }
                request["step"] = json!("apply");
                request["review_id"] = current["review_id"].clone();
            } else {
                let pick: Value =
                    serde_json::from_str(&raw).map_err(|_| "invalid_draft_selection")?;
                if pick["project"] != request["project"]
                    || pick["expected_instance"] != request["expected_instance"]
                {
                    return Err("stale_project_instance".into());
                }
                if pick["step"] == "list" {
                    request = json!({"action":"draft","step":"list","project":self.project,"expected_instance":request["expected_instance"],"offset":pick["offset"]});
                } else {
                    if pick["draft_id"] != request["draft_id"]
                        || pick["revision"] != request["revision"]
                        || !matches!(
                            text(&pick["step"]),
                            "defer" | "refresh" | "select" | "cancel" | "undo" | "pick"
                        )
                    {
                        return Err("stale_draft_revision".into());
                    }
                    request["step"] = pick["step"].clone();
                    if pick["step"] == "pick" {
                        if current["status"] != "choose"
                            || !pick["candidate_ref"].is_string()
                            || !items(&current["choices"])
                                .iter()
                                .any(|v| v["candidate_ref"] == pick["candidate_ref"])
                        {
                            return Err("stale_draft_candidate".into());
                        }
                        request["candidate_ref"] = pick["candidate_ref"].clone();
                    } else if pick["step"] == "select" {
                        request["selected_id"] = pick["selected_id"].clone();
                        request["selected_revision"] = pick["selected_revision"].clone();
                    }
                }
            }
            if request["step"] != "list" {
                self.composer.pending_proposal = Some(request.clone());
            }
        }
        let response = client.secretary(request.clone()).await;
        let d = match response {
            Ok(d) => d,
            Err(e) => {
                if e.contains("identity_already_created") {
                    self.composer.pending_proposal = None;
                    return Err(tr(
                        "This person already exists. Continue with them, or cancel this draft before changing the headcount.",
                        "成员已建，请通过 Ctrl+Y 核对这位成员。要修改人数，请先取消本次办理。",
                    ).into());
                }
                if recovering
                    || e.contains("resume_partial_staffing_first")
                    || e.contains("conflicting_request")
                    || e.contains("no_previous_edit")
                    || e.contains("choose_current_candidate")
                    || e.contains("stale_")
                    || e.contains("invalid_")
                    || e.contains("changed")
                {
                    self.composer.pending_proposal = None;
                }
                if e.contains("stale_") || e.contains("changed") {
                    self.load_room(client, self.project.clone(), false).await?;
                    return Err(format!(
                        "{e} · {}",
                        tr(
                            "Recheck with refresh. Draft kept.",
                            "请刷新后重新核对，原稿已保留。"
                        )
                    ));
                }
                return Err(e);
            }
        };
        self.composer.pending_proposal = None;
        if d["instance"] != request["expected_instance"] {
            return Err("stale_project_instance".into());
        }
        if d["status"] == "deferred" {
            self.data["proposal"] = Value::Null;
            self.data["local_answer"] = Value::Null;
            self.data["local_answer"] = client
                .secretary(json!({"action":"draft","step":"list",
                "expected_instance":request["expected_instance"],"project":self.project}))
                .await?;
        } else if d["status"] == "answer" || d["status"] == "drafts" {
            self.data["local_answer"] = d;
        } else {
            self.data["local_answer"] = Value::Null;
            let committed = matches!(text(&d["status"]), "done" | "created");
            self.data["proposal"] = d;
            if committed {
                self.load_room(client, self.project.clone(), false).await?;
            }
        }
        Ok(())
    }
}

#[test]
fn draft_receipt_number_from_the_console_recovers_the_applied_turn_after_reopen() {
    use agent_channel::store::{ControlCommand as C, Store, WorkCommand as W};

    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(&dir.path().join("queue.db"), 16, Default::default()).unwrap();
    let mut store = open();
    let app = App {
        project: "demo".into(),
        ..App::default()
    };
    store
        .execute_control(C::CreateProject {
            name: app.project.clone(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
    for id in ["71", "72"] {
        store
            .execute_control(C::SpawnAgent {
                id: id.into(),
                name: format!("Agent {id}"),
                token_hash: sha256_hex(id),
                credentials_path: "/unused".into(),
            })
            .unwrap();
    }
    let board = store
        .execute_control(C::Work(W::User {
            project: app.project.clone(),
            request: json!({"action":"list"}),
        }))
        .unwrap()
        .value;
    let draft = |store: &mut Store, mut input: Value| {
        input["action"] = json!("draft");
        input["project"] = json!(app.project);
        input["expected_instance"] = board["instance"].clone();
        store
            .execute_control(C::Work(W::Secretary {
                request: json!({"action":"staffing","input":input,"installed":["codex","pi"]}),
            }))
            .unwrap()
            .value
    };
    for (kind, intent) in [
        ("team", json!({"leader":true,"count":1,"harness":"codex"})),
        (
            "runtime",
            json!({"change":true,"all_members":true,"harness":"pi"}),
        ),
    ] {
        let review = draft(
            &mut store,
            json!({"step":"edit","request_id":format!("edit-{kind}"),"text":"opaque","intent":intent}),
        );
        assert_eq!(review["preview"]["kind"], kind, "{}", review["reason"]);
        let apply = json!({"step":"apply","request_id":format!("apply-{kind}"),
            "draft_id":review["draft_id"],"revision":review["revision"],"review_id":review["review_id"]});
        let done = draft(&mut store, apply.clone());
        let step = format!("draft-{}-{}", text(&review["draft_id"]), review["revision"]);
        assert_eq!(done["steps"][0]["request_id"], step);
        if kind == "team" {
            assert_eq!(done["receipt"]["request_id"], step);
        }
        drop(store);
        store = open();
        let current = draft(&mut store, json!({"step":"current"}));
        assert_eq!(current, done);
        let body = app.proposal_text(&current);
        let prefix = format!("{} · ", tr("Completed · receipt", "已完成 · 回执"));
        let number = body.lines().find_map(|l| l.strip_prefix(&prefix)).unwrap();
        assert_eq!(number, text(&apply["request_id"]));
        assert_eq!(
            draft(&mut store, json!({"step":"receipt","request_id":number})),
            done
        );
        assert_eq!(draft(&mut store, apply), done);
    }
}

#[test]
fn draft_receipt_number_on_legacy_records_is_labeled_as_a_step() {
    let body = App::default().proposal_text(&json!({
        "status":"done","steps":[{"kind":"runtime","request_id":"draft-old-4"}],
        "receipt":{"kind":"runtime","batch_id":"internal:proposal:old"}
    }));
    assert!(body.contains(tr("Completed · step", "已完成 · 步骤")));
    assert!(body.contains("draft-old-4"));
    assert!(!body.contains(tr("Completed · receipt", "已完成 · 回执")));
}

#[test]
fn team_effort_proposals_only_report_applied_assignments() {
    let app = App::default();
    let team = json!({"kind":"team","leader":"11","added":["22"],"team":[
        {"id":"11","on_team":true,"runtime":{"harness":"pi","effort":"low"}},
        {"id":"22","on_team":false,"runtime":{"harness":"pi","effort":"high"},
         "observed":{"sent_effort":"high","effort":"high","effort_status":"verified"}}
    ]});
    let runtime = json!({"kind":"runtime","effects":[
        {"agent":"22","old":{"harness":"pi","effort":"low"},
         "pending":{"harness":"pi","effort":"medium"},"after_run":"in-flight",
         "new":{"harness":"pi","effort":"high"}},
        {"agent":"33","new":{"harness":"pi"}}
    ]});
    let label = tr("requested → sent → reported", "选择 → 下发 → 报告");
    let unverified = tr("unverified", "未核实");
    for (view, count) in [(team, 1), (runtime, 2)] {
        let mut draft = json!({"status":"review","preview":view,"receipt":view});
        for state in ["review", "created", "cancelled"] {
            draft["status"] = json!(state);
            assert!(!app.proposal_text(&draft).contains(label));
        }
        draft["status"] = json!("done");
        let body = app.proposal_text(&draft);
        assert_eq!(body.matches(label).count(), count, "{body}");
        assert!(
            body.contains(&format!("high → — → — · {unverified}")),
            "{body}"
        );
        if count == 2 {
            assert!(
                body.contains(&format!("— → — → — · {unverified}")),
                "{body}"
            );
            assert!(body.contains(tr("after this run", "在途结束后")));
        }
    }
}

#[tokio::test]
async fn draft_lookup_sends_only_the_scoped_number_and_cannot_replace_a_current_review() {
    use axum::{routing::post, Json, Router};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let router = Router::new().route(
        "/api/v1/secretary",
        post(move |Json(req): Json<Value>| {
            tx.send(req.clone()).unwrap();
            async move {
                let mut reply = json!({"ok":true,"status":"review","project":"p","instance":"i",
                "request_id":req["request_id"],"draft_id":"past","review_id":"prior"});
                if let Some(field @ ("request_id" | "instance" | "project")) =
                    req["request_id"].as_str()
                {
                    reply[field] = json!("other");
                } else if req["request_id"] == "legacy" {
                    reply.as_object_mut().unwrap().remove("request_id");
                }
                Json(reply)
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = AdminClient::connect_unix(path);
    let mut app = App {
        project: "p".into(),
        data: json!({"board":{"instance":"i"},"proposal":{"draft_id":"current"}}),
        ..App::default()
    };
    let local = mint_random_hex(16).unwrap();
    app.composer.draft.editor.insert(&local);
    for key in ["legacy", "original", "request_id", "instance", "project"] {
        app.dialog = None;
        app.begin(Op::DraftReceipt);
        app.paste(key);
        let Some((Op::DraftReceipt, value)) = app.key(KeyEvent::from(KeyCode::Enter)) else {
            panic!("draft number required");
        };
        let outcome = app.draft_receipt(&client, &value).await;
        assert_eq!(
            seen.try_recv().unwrap(),
            json!({"action":"draft","step":"receipt",
            "project":"p","expected_instance":"i","request_id":key})
        );
        if matches!(key, "legacy" | "original") {
            outcome.unwrap();
            assert!(matches!(app.dialog,Some(Dialog::Receipt(ref text)) if text.contains("past")));
        } else {
            assert_eq!(outcome.unwrap_err(), "stale_draft_receipt");
            assert!(app.dialog.is_none());
        }
        assert_eq!(app.data["proposal"]["draft_id"], "current");
        assert_eq!(app.composer.draft.editor.text, local);
        assert!(
            app.composer.pending_proposal.is_none() && app.composer.reviewed_proposal.is_none()
        );
    }
    assert!(seen.try_recv().is_err());
    task.abort();
}
