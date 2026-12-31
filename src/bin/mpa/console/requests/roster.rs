//! Select exact seats in the manager's proposal. Changes are a new
//! preview, never an approval or a free-text continuation for the secretary.
use super::*;

enum Row<'a> {
    Seat(usize, &'a Value),
    Execution(ExecutionChoice),
    Change(&'a Value, &'a Value),
    Approve,
    Deny,
}
pub(super) fn execution_label(choice: ExecutionChoice) -> &'static str {
    match choice {
        ExecutionChoice::TeamOnly => tr("Team only", "仅组队"),
        ExecutionChoice::Record => tr("Record goal only", "目标仅登记"),
        ExecutionChoice::Defer => tr("Hold execution", "暂缓执行"),
        ExecutionChoice::Execute => tr("Allow work after appointment", "允许任职后按原范围开工"),
    }
}

fn rows(r: &Value) -> Vec<Row<'_>> {
    let e = &r["effect"];
    let mut out = vec![];
    for (i, p) in items(&e["people"]).iter().enumerate() {
        out.push(Row::Seat(i, p));
    }
    if e["proposal"].get("execution").is_some() {
        out.extend(
            [
                ExecutionChoice::TeamOnly,
                ExecutionChoice::Record,
                ExecutionChoice::Defer,
                ExecutionChoice::Execute,
            ]
            .map(Row::Execution),
        );
    }
    out.extend([Row::Approve, Row::Deny]);
    for p in items(&e["people"]) {
        let Some(id) = p["seat_ref"].as_str() else {
            continue;
        };
        let current = &p["runtime"]["binding"];
        for option in items(&e["seat_options"][id]) {
            if option["profile_id"] != current["profile_id"]
                || option["revision"] != current["revision"]
            {
                out.push(Row::Change(p, option));
            }
        }
    }
    out
}

impl Panel {
    pub(super) fn proposal(&self) -> bool {
        self.request["manager_proposal"] == true
    }

    pub(super) fn roster_binding(&self) -> Option<Value> {
        let r = &self.request;
        let e = &r["effect"];
        let proposal = &e["proposal"];
        let people = items(&e["people"]);
        (self.item_review()
            && r["tool"] == "chat_staffing"
            && r["reviewed_operation"] == true
            && e["kind"] == "staffing"
            && e["format"] == SEAT_FORMAT
            && r["assignment_ref"].is_string()
            && r["assignment_ref"] == proposal["assignment_ref"]
            && r["assignment_revision"].is_u64()
            && r["assignment_revision"] == proposal["assignment_revision"]
            && e["draft_ref"] == r["draft_ref"]
            && e["draft_revision"] == r["draft_revision"]
            && proposal["manager"].is_string()
            && proposal["manager_epoch"].is_u64()
            && proposal["proposal_revision"].is_u64()
            && proposal["project_ref"].is_string()
            && proposal["project_ref"] == e["target"]["instance"]
            && (proposal.get("execution").is_none()
                || appointment_decision(r, self.execution).is_some())
            && !people.is_empty()
            && people.iter().all(|p| {
                p["seat_ref"].as_str().is_some_and(|id| {
                    let b = &p["runtime"]["binding"];
                    b["profile_id"].is_string()
                        && b["revision"].is_u64()
                        && items(&e["seat_options"][id]).iter().any(|v| {
                            v["profile_id"] == b["profile_id"] && v["revision"] == b["revision"]
                        })
                })
            }))
        .then(|| json!([r["id"], r["revision"], r["review_id"], r["operation_id"], e]))
    }
    pub(super) fn roster_options(&self) -> Vec<String> {
        let label = |v: &Value| view::visible(text(v)).replace('\n', " ");
        let mut ready = 0;
        rows(&self.request)
            .into_iter()
            .map(|row| match row {
                Row::Seat(i, p) => {
                    let checked = self.picked.contains(&i);
                    ready += usize::from(checked);
                    format!(
                        "[{}] {} · {} · {}",
                        if checked { "✓" } else { " " },
                        label(&p["name"]),
                        label(&p["position"]),
                        label(&p["runtime"]["model"])
                    )
                }
                Row::Execution(choice) => format!(
                    "({}) {}",
                    if self.execution == choice { "●" } else { " " },
                    execution_label(choice)
                ),
                Row::Change(p, v) => format!(
                    "{} {} → {} · {} · {} · {} / {} v{}",
                    tr("Change", "替换"),
                    label(&p["name"]),
                    label(&v["model"]),
                    label(&v["harness"]),
                    label(&v["account"]),
                    plans::effort(v),
                    label(&v["profile_id"]),
                    v["revision"]
                ),
                Row::Approve
                    if self.request["effect"]["proposal"]
                        .get("execution")
                        .is_some() =>
                {
                    format!(
                        "{} {ready}/{} · {}",
                        tr("Approve", "批准"),
                        items(&self.request["effect"]["people"]).len(),
                        execution_label(self.execution)
                    )
                }
                Row::Approve => format!(
                    "{} ({ready}/{})",
                    tr("Approve reviewed roster", "批准已核对的整份提案"),
                    items(&self.request["effect"]["people"]).len()
                ),
                Row::Deny => tr("Decline proposal", "拒绝整份提案").into(),
            })
            .collect()
    }

    pub(super) fn select_seat(&mut self, index: usize) -> Option<(Op, String)> {
        if self.presented.is_none() || self.presented != self.seat_binding() {
            return None;
        }
        let choices = rows(&self.request);
        match choices.get(index)? {
            Row::Seat(i, _) => {
                if !self.picked.remove(i) {
                    self.picked.insert(*i);
                }
                None
            }
            Row::Execution(choice) => {
                self.execution = *choice;
                None
            }
            Row::Approve => (self.picked.len() == items(&self.request["effect"]["people"]).len())
                .then(|| self.send("approve")),
            Row::Deny => Some(self.send("deny")),
            Row::Change(_, _) => Some(self.send("edit")),
        }
    }

    pub(super) fn roster_decision(&self, req: &mut Value) {
        let r = &self.request;
        for k in [
            "draft_ref",
            "draft_revision",
            "assignment_ref",
            "assignment_revision",
        ] {
            req[k] = r[k].clone();
        }
        req["proposal_revision"] = r["effect"]["proposal"]["proposal_revision"].clone();
        if req["decision"] == "approve" {
            if r["effect"]["proposal"].get("execution").is_some() {
                req["execution"] = if self.executing() {
                    r["decision"]["execution"].clone()
                } else {
                    appointment_decision(r, self.execution).unwrap_or_default()
                };
            }
            req["approved_seats"] = json!(items(&r["effect"]["people"])
                .iter()
                .enumerate()
                .filter(|(i, _)| self.executing() || self.picked.contains(i))
                .map(|(_, p)| &p["seat_ref"])
                .collect::<Vec<_>>());
        } else if let Some(Row::Change(p, opt)) =
            self.selection.and_then(|i| rows(r).into_iter().nth(i))
        {
            req["seat_choice"] = json!({"seat_ref":p["seat_ref"],"profile_id":opt["profile_id"],"revision":opt["revision"]});
        }
    }
}

#[cfg(test)]
fn fixture() -> Panel {
    let a =
        json!({"profile_id":"f1","revision":1,"harness":"pi","model":"x1","account":"host login"});
    Panel::new(
        json!({"kind":"plan","tool":"chat_staffing","id":"i","revision":2,"dispatch_protocol":2,"reviewed_operation":true,
        "review_id":"r","assignment_ref":"j","assignment_revision":3,"manager_proposal":true,"draft_ref":"d","draft_revision":2,"format":SEAT_FORMAT,
        "effect":{"kind":"staffing","format":SEAT_FORMAT,"draft_ref":"d","draft_revision":2,"proposal":{"assignment_ref":"j","assignment_revision":3,"proposal_revision":1,"project_ref":"u","manager":"8921","manager_epoch":9,"goal":"z16"},
        "target":{"instance":"u","project":"delta"},"seat_options":{"s1":[a],"s2":[a,{"profile_id":"f2","revision":5,"model":"y2"}]},
        "people":[{"role":"leader","name":"n1","seat_ref":"s1","runtime":{"binding":a,"model":"x1"}},{"role":"member","name":"n2","seat_ref":"s2","runtime":{"binding":a,"model":"x1"}}]}}),
    )
}

#[test]
fn assignment_proposal_does_not_approve_unchecked_or_undrawn_seats() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(134, 40)).unwrap();
    let mut p = fixture();
    assert!(!p.custom_allowed());
    assert_eq!(p.options().len(), 5);
    p.selection = Some(0);
    assert!(p.commit_choice().is_none() && p.picked.is_empty());
    terminal
        .draw(|f| p.draw(f, &pointer::Pointer::default()))
        .unwrap();
    assert!(p.commit_choice().is_none());
    p.selection = Some(2);
    assert!(p.commit_choice().is_none());
    p.activate(pointer::Target::Choice(1));
    assert!(p.custom.is_none() && p.commit_choice().is_none());
    p.selection = Some(2);
    let approved: Value = serde_json::from_str(&p.commit_choice().unwrap().1).unwrap();
    assert_eq!(approved["approved_seats"], json!(["s1", "s2"]));
    assert_eq!(approved["proposal_revision"], 1);
    p.selection = Some(4);
    let edit: Value = serde_json::from_str(&p.commit_choice().unwrap().1).unwrap();
    assert_eq!(
        edit["seat_choice"],
        json!({"seat_ref":"s2","profile_id":"f2","revision":5})
    );
    assert!(edit.get("text").is_none());
    p.request["effect"]["seat_options"]["s2"][1]["revision"] = json!(6);
    assert!(p.commit_choice().is_none());
}

#[test]
fn assignment_proposal_execution_choice_is_visible_separate_and_bound_to_this_draw() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut p = fixture();
    p.request["operation_id"] = json!("op1");
    let e = &mut p.request["effect"];
    e["people"][0]["id"] = json!("8123");
    e["target"]["leader"] = json!("8123");
    e["proposal"]["execution"] = json!({"format":agent_channel::secretary::APPOINTMENT_CONSENT_FORMAT,
        "operation_id":"op2","origin_turn":"origin987","source":"local_human_composer","inbound":["."],"goal_only":false});
    e["proposal"]["turn"] = json!("t");
    e["proposal"]["limits"] = json!({"work_kind":"read_only","delivery":"local_only"});
    let draw = |p: &mut Panel, w, h| {
        Terminal::new(TestBackend::new(w, h))
            .unwrap()
            .draw(|f| p.draw(f, &pointer::Pointer::default()))
            .unwrap();
    };
    let click = |p: &mut Panel, i| {
        p.selection = Some(i);
        p.commit_choice()
            .map(|(_, req)| serde_json::from_str::<Value>(&req).unwrap())
    };
    draw(&mut p, 34, 12);
    assert!(p.presented.is_none());
    assert!(click(&mut p, 0).is_none() && p.picked.is_empty());
    draw(&mut p, 134, 42);
    assert!(p.presented.is_some());
    let body = plans::review(&p.request);
    for field in [
        "op1",
        "op2",
        "s1",
        "origin987",
        "8123",
        "read_only",
        "local_only",
    ] {
        assert!(body.contains(field), "{field}: {body}");
    }
    for i in [0, 1] {
        assert!(click(&mut p, i).is_none());
    }
    assert_eq!(
        click(&mut p, 6).unwrap()["execution"]["choice"],
        "team_only"
    );
    for (i, choice) in [
        (5, "execute"),
        (3, "record"),
        (4, "defer"),
        (2, "team_only"),
        (5, "execute"),
    ] {
        assert!(click(&mut p, i).is_none());
        let req = click(&mut p, 6).unwrap();
        assert_eq!(req["execution"]["choice"], choice);
        assert_eq!(req["execution"]["review_id"], "r");
        assert_eq!(req["execution"]["staffing_operation"], "op1");
    }
    assert!(click(&mut p, 8).unwrap().get("execution").is_none());
    p.request["review_id"] = json!("other");
    assert!(click(&mut p, 6).is_none());
    draw(&mut p, 134, 42);
    assert!(p.picked.is_empty());
    assert_eq!(p.execution, ExecutionChoice::TeamOnly);
    p.request["effect"]["proposal"]["execution"]["source"] = json!("unknown");
    draw(&mut p, 134, 42);
    assert!(p.presented.is_none());
}
