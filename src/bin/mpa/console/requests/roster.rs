//! Select exact seats in the manager's proposal. Changes are a new
//! preview, never an approval or a free-text continuation for the secretary.
use super::*;

enum Row<'a> {
    Seat(usize, &'a Value),
    Change(&'a Value, &'a Value),
    Approve,
    Deny,
}
fn rows(r: &Value) -> Vec<Row<'_>> {
    let e = &r["effect"];
    let mut out = vec![];
    for (i, p) in items(&e["people"]).iter().enumerate() {
        out.push(Row::Seat(i, p));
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
        .then(|| json!([r["id"], r["revision"], r["review_id"], e]))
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

#[test]
fn assignment_proposal_does_not_approve_unchecked_or_undrawn_seats() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(134, 40)).unwrap();
    let a =
        json!({"profile_id":"f1","revision":1,"harness":"pi","model":"x1","account":"host login"});
    let mut p = Panel::new(
        json!({"kind":"plan","tool":"chat_staffing","id":"i","revision":2,"dispatch_protocol":2,"reviewed_operation":true,
        "review_id":"r","assignment_ref":"j","assignment_revision":3,"manager_proposal":true,"draft_ref":"d","draft_revision":2,"format":SEAT_FORMAT,
        "effect":{"kind":"staffing","format":SEAT_FORMAT,"draft_ref":"d","draft_revision":2,"proposal":{"assignment_ref":"j","assignment_revision":3,"proposal_revision":1,"project_ref":"u","manager":"8921","manager_epoch":9,"goal":"z16"},
        "target":{"instance":"u","project":"delta"},"seat_options":{"s1":[a],"s2":[a,{"profile_id":"f2","revision":5,"model":"y2"}]},
        "people":[{"role":"leader","name":"n1","seat_ref":"s1","runtime":{"binding":a,"model":"x1"}},{"role":"member","name":"n2","seat_ref":"s2","runtime":{"binding":a,"model":"x1"}}]}}),
    );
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
