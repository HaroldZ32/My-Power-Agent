//! Local operator delegation. The configured source and policy version pin
//! the project even before import. No text field selects an operation.
use super::*;
use crate::store::action::{Review, Route, WorkKind};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Query {},
    Team {},
    Create {
        work_kind: WorkKind,
        #[serde(default)]
        takeover: bool,
        #[serde(default)]
        held: bool,
        review: Option<Review>,
        route: Option<Route>,
        follow_up: Option<FollowUp>,
    },
    Move {
        board_version: u64,
        order_id: Option<String>,
        order_version: Option<u64>,
        position: u64,
    },
    Answer {
        board_version: u64,
        order_id: String,
        order_version: u64,
    },
    Rework {
        board_version: u64,
        order_id: String,
        order_version: u64,
    },
    AnswerQuestion {
        question_id: String,
        revision: i64,
    },
    Automatic {
        on: bool,
        expected_version: u64,
    },
}

// Registration describes requested results. It cannot supply a destination,
// grant a delivery or turn on merge.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FollowUp {
    archive: bool,
    pull_request_base: Option<String>,
    next_morning: bool,
}

impl FollowUp {
    fn targets(self, service: &Service) -> Result<Value> {
        let mut deliveries = Vec::new();
        if self.archive {
            deliveries.push(json!({"method":"archive"}));
        }
        if let Some(base) = self.pull_request_base {
            if base == "HEAD"
                || base.starts_with("refs/")
                || !base
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
                || crate::orchestrator::git::validate_git_branch_name(&base).is_err()
            {
                return invalid("invalid_follow_up_branch");
            }
            deliveries.push(json!({"method":"github","base_ref":format!("refs/heads/{base}"),"pull_request":true,"merge":false}));
        }
        if !self.next_morning && deliveries.is_empty() {
            return invalid("empty_follow_up");
        }
        let mut result = json!({"deliveries":deliveries});
        if self.next_morning {
            result["timezone"] = json!(service.policy.timezone.as_deref().unwrap_or("UTC"));
        }
        Ok(result)
    }
}

impl Service {
    pub(super) fn resume_plan(&self, tx: &Transaction<'_>, mut plan: Value) -> Result<Value> {
        if plan["status"] == "waiting"
            && plan["reason"] != "manager_service"
            && plan["reason"] != "manager_reply_unknown"
        {
            self.authorize(&plan)?;
            plan["status"] = json!("running");
            plan.as_object_mut().unwrap().remove("reason");
            plan.as_object_mut().unwrap().remove("summary");
            save_plan(tx, &plan)?;
        }
        Ok(plan)
    }

    pub(super) fn prepare(&self, tx: &Transaction<'_>, input: &Value) -> Result<Value> {
        models::check_fields(
            input,
            &[
                "action",
                "request_id",
                "project",
                "expected_policy_version",
                "operation",
                "text",
                "use_host",
            ],
        )?;
        let request_id = field(input, "request_id")?;
        validate_request_id(request_id)?;
        if let Some((saved, plan)) = lookup(tx, request_id)? {
            check_request_match(&saved, input)?;
            return self.resume_plan(tx, plan);
        }
        let project = field(input, "project")?;
        if input["expected_policy_version"] != self.version {
            return conflict("secretary_policy_changed");
        }
        let task: Operation = serde_json::from_value(input["operation"].clone())
            .map_err(|_| Error::Request("invalid_secretary_operation".into()))?;
        let takeover = matches!(
            task,
            Operation::Team {} | Operation::Create { takeover: true, .. }
        );
        let mut pending = Vec::new();
        let mut push = |mut step: Value| -> Result<()> {
            step["idempotency_key"] = json!(mint_random_hex(16)?);
            pending.push(step);
            Ok(())
        };
        let mut uid = Value::Null;
        let mut expected = 0;
        let mut needs_team = true;
        let mut snapshot = self.policy.snapshots.contains_key(project);
        if let Some(p) = Store::query_project(tx, project)? {
            uid = json!(knowledge::uid(tx, project)?);
            let b = Board::load(tx, &p)?;
            expected = b.version;
            snapshot = p.snapshot_id.is_some();
            if matches!(task, Operation::Query {}) {
                let active = b
                    .orders
                    .iter()
                    .filter(|o| !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED"))
                    .count();
                return Ok(
                    json!({"status":"done","project":project,"instance":uid,"board":b.shared_view(tx,&p)?,
                    "summary":format!("{project} 共 {} 张工单，{active} 张尚未结束。",b.orders.len())}),
                );
            }
            if p.status != "active" || migration_pending(tx, project)? {
                return conflict("project_not_active");
            }
            needs_team = b.leader.is_none();
            if needs_team && takeover && !b.seats.is_empty() {
                return conflict("existing_team_needs_review");
            }
            match &task {
                Operation::Automatic {
                    expected_version, ..
                } if *expected_version != b.version => return conflict("stale_work_version"),
                Operation::Move {
                    board_version,
                    order_id,
                    order_version,
                    position,
                } => {
                    if *board_version != b.version {
                        return conflict("stale_work_version");
                    }
                    let Some(id) = order_id else {
                        let choices: Vec<_> = b
                            .orders
                            .iter()
                            .filter(|o| o.state == "READY")
                            .map(|o| json!({"id":o.id,"outcome":o.outcome,"version":o.version}))
                            .collect();
                        return Ok(
                            json!({"project":project,"instance":uid,"status":"clarify","choices":choices,
                            "summary":"请指定一张符合条件的工单。"}),
                        );
                    };
                    let o = &b.orders[b.index(id)?];
                    if o.state != "READY" || *order_version != Some(o.version) {
                        return conflict("stale_work_order");
                    }
                    if *position == 0 || *position > b.orders.len() as u64 {
                        return invalid("invalid_position");
                    }
                }
                Operation::Answer {
                    board_version,
                    order_id,
                    order_version,
                }
                | Operation::Rework {
                    board_version,
                    order_id,
                    order_version,
                } => {
                    if *board_version != b.version {
                        return conflict("stale_work_version");
                    }
                    let expected_state = if matches!(task, Operation::Answer { .. }) {
                        "WAITING"
                    } else {
                        "SUBMITTED"
                    };
                    let order = &b.orders[b.index(order_id)?];
                    if order.state != expected_state || *order_version != order.version {
                        return conflict("stale_work_order");
                    }
                }
                Operation::AnswerQuestion {
                    question_id,
                    revision,
                } => {
                    let q = Store::query_question(tx, project, question_id)?
                        .ok_or_else(|| Error::Request("invalid_question".into()))?;
                    if b.enabled
                        || q.status != "pending"
                        || q.kind == "alert"
                        || q.submission_id != Some(*revision)
                    {
                        return conflict("stale_question");
                    }
                }
                _ => (),
            }
        } else if takeover {
            push(json!({"action":"import"}))?;
        } else {
            return invalid("project_not_found");
        }
        if needs_team && takeover {
            if self.policy.team.is_empty() {
                return invalid("secretary_team_required");
            }
            push(json!({"action":"team"}))?;
        }
        let mut constraints = Value::Null;
        let mut follow_up = Value::Null;
        let automatic = matches!(task, Operation::Automatic { .. });
        match task {
            Operation::Create {
                work_kind,
                held,
                review,
                route,
                follow_up: requested,
                ..
            } => {
                let goal = field(input, "text")?;
                let mut step = json!({"action":"create","outcome":goal,"scope":project,
                    "acceptance":format!("完成{goal}，报告验证方法、结果和遗留风险。")});
                if let Some(grant) = self.policy.snapshots.get(project) {
                    step["write_paths"] = json!(grant.write_paths);
                }
                constraints = personal::dispatch_brief::constraints(
                    &step,
                    work_kind == WorkKind::ReadOnly,
                    held,
                );
                constraints["review"] = json!(review == Some(Review::BeforeDispatch));
                constraints["direct_to_leader"] = json!(route == Some(Route::Leader));
                if let Some(request) = requested {
                    follow_up = request.targets(self)?;
                    if !snapshot
                        && follow_up["deliveries"]
                            .as_array()
                            .is_some_and(|v| !v.is_empty())
                    {
                        return invalid("snapshot_delivery_required");
                    }
                }
                push(step)?;
            }
            Operation::Move {
                order_id,
                order_version,
                position,
                ..
            } => push(
                json!({"action":"move","id":order_id,"order_version":order_version,"position":position}),
            )?,
            Operation::Automatic { on, .. } => push(json!({"action":"automatic","on":on}))?,
            Operation::Answer {
                order_id,
                order_version,
                ..
            } => push(
                json!({"action":"answer","id":order_id,"order_version":order_version,"note":field(input,"text")?}),
            )?,
            Operation::Rework {
                order_id,
                order_version,
                ..
            } => push(
                json!({"action":"rework","id":order_id,"order_version":order_version,"note":field(input,"text")?}),
            )?,
            Operation::AnswerQuestion {
                question_id,
                revision,
            } => push(
                json!({"action":"answer","question_id":question_id,"revision":revision,"note":field(input,"text")?}),
            )?,
            Operation::Team {} => (),
            Operation::Query {} => return invalid("project_not_found"),
        }
        let appoint = pending.iter().any(|s| s["action"] == "team");
        let review = constraints["review"] == true;
        let mut plan = json!({
            "project":project,"instance":uid,"version":self.version,"expected_version":expected,
            "status":if automatic||appoint||review{"confirm"}else{"running"},"pending":pending,"steps":[],"_constraints":constraints});
        self.authorize(&plan)?;
        if follow_up.is_object() {
            plan["follow_up"] = follow_up;
        }
        if appoint {
            let changes = self.appointments(tx, project)?;
            let names = changes
                .iter()
                .map(|c| {
                    format!(
                        "{} @{}",
                        if c["to"] == "leader" {
                            "负责人"
                        } else {
                            "成员"
                        },
                        c["agent"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join("，");
            plan["summary"] = json!(format!("请核对 {project} 的新增任职。{names}。"));
            plan["personnel_changes"] = json!(changes);
        } else if automatic {
            plan["summary"] = json!(if pending.last().is_some_and(|step| step["on"] == false) {
                format!("只暂停 {project} 领取新任务，已开始的工作会继续。")
            } else {
                format!("只恢复 {project} 的自动执行，保留单项暂缓，不授予额外的外部写入权限。")
            });
        } else if review {
            let goal = field(pending.last().unwrap(), "outcome")?;
            plan["summary"] = json!(format!(
                "请审核 {project} 的目标「{goal}」。确认后才会交办。"
            ));
        } else if pending.is_empty() {
            plan["status"] = json!("done");
            plan["summary"] = json!("项目已有团队。");
        }
        Ok(plan)
    }
}
