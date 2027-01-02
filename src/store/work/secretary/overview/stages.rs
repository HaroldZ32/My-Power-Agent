use super::*;

pub(in crate::store::work) type People = BTreeMap<String, (String, String)>;
type Counts = BTreeMap<&'static str, usize>;

#[derive(Default)]
struct Children {
    accepted: usize,
    total: usize,
    cancelled: usize,
}

pub(super) struct Progress<'a> {
    children: BTreeMap<&'a str, Children>,
    by_id: BTreeMap<&'a str, &'a Order>,
}

impl<'a> Progress<'a> {
    pub(super) fn new(board: &'a Board) -> Self {
        let mut children = BTreeMap::<&str, Children>::new();
        let mut by_id = BTreeMap::new();
        for order in &board.orders {
            by_id.insert(order.id.as_str(), order);
            if let Some(parent) = order.parent.as_deref() {
                let row = children.entry(parent).or_default();
                if order.state == "CANCELLED" {
                    row.cancelled += 1;
                } else {
                    row.total += 1;
                    row.accepted += usize::from(order.state == "ACCEPTED");
                }
            }
        }
        Self { children, by_id }
    }

    fn root(&self, id: &str) -> Result<()> {
        if self.by_id.get(id).is_none_or(|o| o.parent.is_some()) {
            return not_found("unknown_goal");
        }
        Ok(())
    }
}

pub(super) struct Project<'a> {
    pub(super) board: &'a Board,
    pub(super) activity: &'a Activity,
    pub(super) profiles: &'a People,
    pub(super) status: &'a str,
    pub(super) updated: i64,
}

struct Stage<'a> {
    phase: &'static str,
    next: &'static str,
    actor: &'a str,
    blockers: Vec<String>,
    decision: bool,
    attention: bool,
}

impl Stage<'_> {
    fn matches(&self, filter: &str, order: &Order) -> bool {
        match filter {
            "all" => true,
            "included" => self.phase != "cancelled",
            "goals" => order.parent.is_none(),
            "attention" => self.attention,
            "decisions" => self.decision,
            "blocked" => !self.blockers.is_empty(),
            "active" => matches!(self.phase, "running" | "starting" | "finishing"),
            "open" => !matches!(self.phase, "accepted" | "cancelled"),
            phase => phase == self.phase,
        }
    }
}

impl Project<'_> {
    fn verified_owner(&self, order: &Order) -> Option<&(String, String)> {
        self.profiles
            .get(&order.owner)
            .filter(|(_, identity)| self.board.owner_verified(order, identity))
    }

    fn owner_actor<'a>(&self, order: &'a Order) -> &'a str {
        if self.verified_owner(order).is_some() {
            &order.owner
        } else {
            ""
        }
    }

    // Primary phases come from the same service as conversation progress.
    // Decisions are an overlay. A parent waiting on its children, a meeting,
    // or a staffing request is not another independent user decision.
    fn classify<'a>(&'a self, o: &'a Order, progress: &'a Progress<'_>) -> Stage<'a> {
        let mut blockers = match o.state.as_str() {
            "SUBMITTED" if self.board.input_blocked(o) => vec![relation::required::BLOCKED.into()],
            "ACCEPTED" | "CANCELLED" | "SUBMITTED" => vec![],
            _ => self.board.blockers_for_status(o, self.status),
        };
        let (phase, mut next) = self.activity.phase(self.board, o, &mut blockers);
        let child_wait = progress
            .children
            .get(o.id.as_str())
            .is_some_and(|c| c.accepted < c.total);
        let mut actor = match phase {
            "user_review" => "user",
            "leader_review" => "leader",
            "waiting" if !o.meeting_waits.is_empty() => "meeting",
            "waiting" if !o.staffing_waits.is_empty() => "staffing",
            "waiting" if !o.issues.is_empty() => "leader",
            "waiting" if o.parent.is_none() && o.reportable_question().is_some() => "user",
            "waiting" if child_wait => {
                next = "children";
                "team"
            }
            "waiting" if o.parent.is_none() => "user",
            "waiting" => "leader",
            "accepted" | "cancelled" | "unverified" => "",
            "failed" if o.parent.is_none() => "user",
            "failed" => "leader",
            _ => self.owner_actor(o),
        };
        if matches!(phase, "queued" | "waiting") {
            if o.approval {
                actor = "user";
                next = "approval";
            } else if !o.staffing_waits.is_empty() {
                actor = "staffing";
                next = "staffing";
            } else if !o.meeting_waits.is_empty() {
                actor = "meeting";
                next = "meeting";
            } else if let Some(upstream) = o.depends_on.iter().find_map(|id| {
                progress
                    .by_id
                    .get(id.as_str())
                    .filter(|dep| dep.state != "ACCEPTED")
            }) {
                actor = self.owner_actor(upstream);
                next = "dependency";
            } else if o.hold || self.status == "paused" || self.board.leader.is_none() {
                actor = "user";
                next = "resolve_blockers";
            }
        }
        if self.board.needs_transfer(o) && o.state != "SUBMITTED" {
            if self.board.seats.len() > 1 {
                actor = "leader";
                next = o.transfer_action();
            } else {
                actor = "user";
                next = "add_member";
            }
        }
        if phase == "waiting" && o.scope_request["status"] == "pending" {
            actor = if o.scope_request["requires_user"] == true {
                "user"
            } else {
                "leader"
            };
            next = "scope_review";
        }
        // A lock is an independent fact. Keep the other blockers visible
        // when selecting the first actionable recovery step.
        if matches!(phase, "queued" | "waiting") {
            let has = |key: &str| blockers.iter().any(|v| v == key);
            if o.reconciliation.is_some() || has("pending_reconciliation") {
                actor = "user";
                next = "reconcile";
                if !has("pending_reconciliation") {
                    blockers.push("pending_reconciliation".into());
                }
            } else if o.approval {
                actor = "user";
                next = "approval";
            } else if has("historical_hold") {
                actor = "user";
                next = "review_history";
            } else if has("project_stopped") || has("project_paused") {
                actor = "user";
                next = "resume_project";
            } else if has("write_permission_changed") {
                actor = "user";
                next = "check_permission";
            } else if has("manual") {
                actor = "user";
                next = "release_hold";
            } else if has("parent_locked") {
                actor = "user";
                next = "check_parent";
            } else if has("missing_leader") {
                actor = "user";
                next = "appoint_leader";
            } else if has("verification_requires_coordination") {
                actor = "leader";
                next = "reissue_verification";
            } else if next == "resolve_blockers" {
                if has("executor_off") || self.board.runtime_errors.contains_key(&o.owner) {
                    actor = "user";
                    next = "restore_executor";
                } else if has("write_conflict") || has("owner_busy") {
                    next = "wait_for_resource";
                } else if has("queued") {
                    actor = "user";
                    next = "review_queue";
                }
            }
        }
        if matches!(phase, "queued" | "failed" | "user_review")
            && blockers.iter().any(|v| v == relation::required::BLOCKED)
        {
            actor = "user";
            next = if phase == "user_review" {
                "rework_required_input"
            } else {
                relation::required::BLOCKED
            };
        }
        let decision = phase == "user_review"
            || next == relation::required::BLOCKED
            || next == "add_member"
            || (o.approval && phase == "queued")
            || (phase == "waiting" && actor == "user" && matches!(next, "answer" | "scope_review"));
        let attention = matches!(phase, "failed" | "waiting" | "unverified")
            || blockers.iter().any(|v| {
                !matches!(
                    v.as_str(),
                    "write_conflict" | "owner_busy" | "queued" | "project_stopped"
                )
            });
        Stage {
            phase,
            next,
            actor,
            blockers,
            decision,
            attention,
        }
    }

    fn person(&self, agent: &str) -> Value {
        let Some((name, identity)) = self.profiles.get(agent) else {
            return Value::Null;
        };
        json!({"agent_id":agent,"identity":identity,"display_name":name,
        "role":if self.board.leader(agent){"leader"}else{"member"}})
    }

    pub(super) fn card(&self, o: &Order, progress: &Progress<'_>, detail: bool) -> Value {
        let stage = self.classify(o, progress);
        let empty = Children::default();
        let child = progress.children.get(o.id.as_str()).unwrap_or(&empty);
        let profile = self.verified_owner(o);
        let closed = matches!(stage.phase, "accepted" | "cancelled");
        let owner = if profile.is_some() && self.board.seats.contains_key(&o.owner) && !closed {
            self.person(&o.owner)
        } else {
            Value::Null
        };
        let updated = self.activity.updated.get(&o.id).copied();
        let outcome = if detail {
            o.outcome.clone()
        } else {
            abbreviate(&o.outcome)
        };
        let mut card = json!({"id":o.id,"parent":o.parent,"kind":"order","version":o.version,"owner":o.owner,"state":o.state,
            "owner_verified":profile.is_some(),"person":owner,"display_name":owner["display_name"],"outcome":outcome,
            "phase":stage.phase,"next":stage.next,"actor":stage.actor,"blockers":stage.blockers,
            "decision":stage.decision,"attention":stage.attention,"accepted":child.accepted,
            "children":child.total,"cancelled":child.cancelled,"updated_ms":updated});
        // A closed order can link to its verified participant without
        // implying a live seat or projecting the person's current role.
        if detail && closed {
            if let Some((name, identity)) = profile {
                card["historical_owner"] = json!({"agent_id":o.owner,"identity":identity,
                    "display_name":name,"relation":"historical_owner"});
            }
        }
        card
    }

    pub(super) fn summary(&self, name: &str, uid: &str, pending: usize, latest: i64) -> Value {
        let progress = Progress::new(self.board);
        let mut counts = Counts::new();
        let (mut attention, mut decisions, mut goals) = (0, pending, 0);
        let (mut first, mut focus) = (None, None);
        for order in &self.board.orders {
            let stage = self.classify(order, &progress);
            *counts.entry(stage.phase).or_default() += 1;
            attention += usize::from(stage.attention);
            decisions += usize::from(stage.decision);
            if order.parent.is_none() {
                goals += 1;
                if focus.is_none() && stage.matches("open", order) {
                    focus = Some(order);
                }
            }
            if first.is_none() && (stage.attention || stage.decision) {
                first = Some(order);
            }
        }
        let leader = self.board.leader.as_deref().map(|id| self.person(id));
        let goal = focus.or_else(|| self.board.orders.iter().find(|o| o.parent.is_none() && o.state == "ACCEPTED")).map(|o| {
            let c = progress.children.get(o.id.as_str());
            json!({"id":o.id,"outcome":abbreviate(&o.outcome),"accepted":c.map_or(0,|c|c.accepted),
                "children":c.map_or(0,|c|c.total),"cancelled":c.map_or(0,|c|c.cancelled)})
        });
        let highlight = first.map(|o| {
            let stage = self.classify(o, &progress);
            json!({"id":o.id,"phase":stage.phase,"next":stage.next,"actor":stage.actor,
                "blocker":stage.blockers.first(),"outcome":abbreviate(&o.outcome),"attention":stage.attention})
        });
        json!({"project":name,"instance":uid,"version":self.board.version,"status":self.status,
            "mode":if self.board.enabled{"on_demand"}else{"resident"},"members":self.board.seats.len(),
            "leader":leader,"goals":goals,"goal":goal,"highlight":highlight,
            "automatic":self.board.automatic,"stopped":self.activity.execution.paused(),"active_dispatch":self.activity.execution.summary(self.board),
            "executor":!crate::orchestrator::is_host_mode_off_env(),
            "counts":counts,"total":self.board.orders.len(),"attention":attention,
            "decisions":decisions,"updated_ms":self.updated.max(latest)})
    }

    pub(super) fn team(&self, page: &mut Page<'_>) -> Result<()> {
        let progress = Progress::new(self.board);
        let goal = page.req["goal"].as_str();
        if let Some(id) = goal {
            progress.root(id)?;
        }
        let mut load = BTreeMap::<&str, (usize, u8, &Order)>::new();
        for order in &self.board.orders {
            if goal.is_some_and(|g| g != order.id && Some(g) != order.parent.as_deref())
                || self.verified_owner(order).is_none()
            {
                continue;
            }
            let rank = match order.state.as_str() {
                "RUNNING" => 0,
                "WAITING" | "FAILED" => 1,
                "READY" => 2,
                "SUBMITTED" => 3,
                "ACCEPTED" | "CANCELLED" if goal.is_none() => continue,
                _ => 4,
            };
            let item = load.entry(&order.owner).or_insert((0, rank, order));
            item.0 += 1;
            if rank < item.1 {
                item.1 = rank;
                item.2 = order;
            }
        }
        // Seat IDs are stable across leadership changes during pagination.
        for id in self.board.seats.keys() {
            let current = load.get(id.as_str());
            if goal.is_some() && current.is_none() {
                continue;
            }
            if !page.matches(id)
                && !self
                    .profiles
                    .get(id)
                    .is_some_and(|(name, _)| page.matches(name))
            {
                continue;
            }
            if !page.push(id, || {
                let mut row = self.person(id);
                row["id"] = json!(id);
                row["work"] = json!(current.map_or(0, |v| v.0));
                if let Some((_, _, order)) = current {
                    row["current"] = self.card(order, &progress, false);
                }
                row
            }) {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn orders(&self, page: &mut Page<'_>) -> Result<()> {
        let progress = Progress::new(self.board);
        let goal = page.req["goal"].as_str();
        let parent = page.req["parent"].as_str();
        let owner = page.req["owner"].as_str();
        if let Some(id) = goal {
            progress.root(id)?;
        }
        if let Some(id) = parent {
            progress.root(id)?;
        }
        if let Some(id) = owner {
            if !self.board.seats.contains_key(id)
                || self.person(id)["identity"] != page.req["identity"]
            {
                return conflict("work_identity_changed");
            }
        }
        let filter = if page.req["view"] == "decisions" {
            "decisions"
        } else {
            page.req["filter"].as_str().unwrap_or("all")
        };
        for (id, order) in &progress.by_id {
            if parent.is_some() && parent != order.parent.as_deref() {
                continue;
            }
            if goal.is_some_and(|g| g != *id && Some(g) != order.parent.as_deref()) {
                continue;
            }
            let profile = self.verified_owner(order);
            if owner.is_some_and(|a| {
                a != order.owner
                    || profile.is_none()
                    || matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED")
            }) {
                continue;
            }
            if !page.matches(id)
                && !page.matches(&order.outcome)
                && !page.matches(&order.owner)
                && !profile.is_some_and(|(name, _)| page.matches(name))
            {
                continue;
            }
            if !self.classify(order, &progress).matches(filter, order) {
                continue;
            }
            if !page.push(&format!("work:{id}"), || self.card(order, &progress, false)) {
                break;
            }
        }
        Ok(())
    }
}

fn abbreviate(s: &str) -> String {
    if s.chars().count() <= 120 {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(119).collect::<String>())
    }
}

pub(in crate::store::work) struct OrderActivity {
    pub phase: &'static str,
    pub next: &'static str,
    pub actor: String,
    pub blockers: Vec<String>,
    pub decision: bool,
    pub attention: bool,
}

// Keep workload and group projections on the same per-order classification
// as Work. Build the dependency and child indexes only once per project.
pub(in crate::store::work) fn order_activity<'a>(
    board: &'a Board,
    activity: &'a Activity,
    status: &'a str,
    profiles: &'a People,
) -> impl Iterator<Item = (&'a Order, OrderActivity)> + 'a {
    let progress = Progress::new(board);
    board.orders.iter().map(move |order| {
        let project = Project {
            board,
            activity,
            status,
            profiles,
            updated: 0,
        };
        let stage = project.classify(order, &progress);
        (
            order,
            OrderActivity {
                phase: stage.phase,
                next: stage.next,
                actor: stage.actor.into(),
                blockers: stage.blockers,
                decision: stage.decision,
                attention: stage.attention,
            },
        )
    })
}
