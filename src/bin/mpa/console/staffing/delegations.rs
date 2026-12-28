//! Local user authority is kept separate from ordinary team edits.
use super::*;
use std::collections::BTreeSet;

const ROLES: [&str; 5] = ["member", "developer", "tester", "reviewer", "documentation"];

#[derive(Default)]
pub(super) struct Recommendations {
    roles: BTreeSet<&'static str>,
}

impl App {
    pub(in crate::console) fn delegation_supported(&self) -> bool {
        self.staffing_supported()
            && items(&self.room.status["capabilities"])
                .iter()
                .any(|v| v == "staffing.delegation.v1")
            && self.data["board"]["instance"].is_string()
    }
    pub(in crate::console) fn open_delegations(&mut self) -> Dispatch {
        if !self.delegation_supported() {
            self.dialog = Some(Dialog::Notice(
                tr(
                    "Select an on-demand project with staffing delegation support.",
                    "请选择支持补员委托的按需项目。",
                )
                .into(),
            ));
            return None;
        }
        let p = self.staffing.insert(Panel {
            delegating: true,
            project: self.project.clone(),
            instance: text(&self.data["board"]["instance"]).into(),
            page: Page::Delegations,
            ..Panel::default()
        });
        p.ledger(0)
    }
}

fn role_label(r: &str) -> &str {
    match r {
        "member" => tr("Member", "成员"),
        "developer" => tr("Dev", "开发"),
        "tester" => tr("Test", "测试"),
        "reviewer" => tr("Review", "评审"),
        "documentation" => tr("Docs", "文档"),
        _ => r,
    }
}

fn roles<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let chosen = items.map(role_label).collect::<Vec<_>>().join(" · ");
    if chosen.is_empty() {
        tr("None", "未选择").into()
    } else {
        chosen
    }
}

fn term(d: &Value) -> String {
    let who = format!(
        "{} @{} · {} {}",
        tr("Manager", "总经理"),
        text(&d["agent"]),
        tr("term", "任期"),
        d["epoch"]
    );
    let mut lines = vec![
        who,
        format!(
            "{} · {} · {}",
            text(&d["delegation_id"]),
            text(&d["state"]),
            text(&d["instance"])
        ),
    ];
    if d["kind"] != "delegate.stop" {
        lines.push(models::display(&d["manager_runtime"]));
        lines.push(roles(items(&d["roles"]).iter().filter_map(Value::as_str)));
        if let Some(end) = d["deadline_ms"].as_i64() {
            lines.push(conversation::time_label(end));
        }
        for p in items(&d["pool"]) {
            lines.push(format!(
                "{} @{} · {}",
                text(&p["name"]),
                text(&p["agent"]),
                models::display(&p["runtime"])
            ));
        }
    }
    if !items(&d["added"]).is_empty() {
        lines.push(format!("{} {}", tr("Added", "已补入"), d["added"]));
    }
    lines.join("\n")
}

impl Panel {
    pub(super) fn ledger(&mut self, offset: u64) -> Dispatch {
        let mut req = self.request("delegations");
        req["offset"] = json!(offset);
        self.send(req)
    }

    pub(super) fn ledger_key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        let offset = self.view["offset"].as_u64().unwrap_or_default();
        let current = &self.view["active"];
        match key {
            Char('n') if current.is_null() => {
                self.nomination = Recommendations::default();
                self.send(self.request("list"))
            }
            Char('x') if current.is_object() => self
                .preview(json!({"kind":"delegate.stop","delegation_id":current["delegation_id"]})),
            Left => self.ledger(offset.saturating_sub(20)),
            Right
                if items(&self.view["history"])
                    .len()
                    .max(items(&self.view["decisions"]).len())
                    == 20 =>
            {
                self.ledger(offset + 20)
            }
            _ => None,
        }
    }

    pub(super) fn delegation_key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        match key {
            Char(c @ '1'..='5') => {
                let r = ROLES[c as usize - '1' as usize];
                if !self.nomination.roles.remove(r) {
                    self.nomination.roles.insert(r);
                }
            }
            Char('m' | '/') | Delete | Backspace => return self.team_key(key),
            Enter => {
                let manager = &self.list["manager"];
                if manager["available"] != true
                    || manager["level"] == 0
                    || !self.list["leader"].is_string()
                {
                    return self.error(tr(
                        "Check the Leader, manager term, project and model.",
                        "请核对 Leader、总经理任期、项目和模型。",
                    ));
                }
                if self.nomination.roles.is_empty() || self.add.is_empty() {
                    return self.error(tr(
                        "m Choose candidates · 1–5 Roles",
                        "m 选候选人 · 1–5 选择岗位",
                    ));
                }
                return self.preview(
                    json!({"kind":"delegate","epoch":manager["epoch"],"agent":manager["agent"],
                    "pool":self.add,"roles":self.nomination.roles}),
                );
            }
            _ => {}
        }
        None
    }

    pub(super) fn pool_detail(&self) -> String {
        let m = &self.list["manager"];
        let l = &self.nomination;
        let mut v = vec![format!(
            "{} @{} · {} {} · {}",
            tr("Manager", "总经理"),
            text(&m["agent"]),
            tr("term", "任期"),
            m["epoch"],
            m["expires_ms"]
                .as_i64()
                .map(conversation::time_label)
                .unwrap_or_else(|| tr("Ongoing", "长期").to_owned())
        )];
        v.push(roles(l.roles.iter().copied()));
        v.push(
            ROLES
                .iter()
                .enumerate()
                .map(|(i, r)| format!("{} {}", i + 1, role_label(r)))
                .collect::<Vec<_>>()
                .join(" · "),
        );
        if m["available"] != true || m["level"] == 0 || !self.list["leader"].is_string() {
            v.push(tr("Requires a Leader and an appointed adviser with an active project term and model.",
                "请先设置 Leader，并核对总经理的本项目任期、顾问权限及模型。").into());
        }
        for p in &self.add {
            v.push(format!(
                "+ @{} · {}",
                text(&p["agent"]),
                self.planned_runtime(p)
            ));
        }
        v.push(
            tr(
                "The manager may recommend available candidates for new requests. You decide who joins.",
                "总经理可为新申请推荐空闲候选人。由你决定谁加入项目。",
            )
            .into(),
        );
        v.join("\n")
    }

    pub(super) fn ledger_detail(&self) -> String {
        let v = &self.view;
        let mut lines = vec![];
        if v["active"].is_object() {
            lines.push(tr("Active · x Review revocation", "已启用 · x 核对撤销").into());
            lines.push(term(&v["active"]));
        } else {
            lines.push(tr("Off · reviewed by you", "未启用 · 由你核对补员").into());
        }
        for d in items(&v["decisions"]) {
            lines.push(format!(
                "{} · {} · {} × {} · {}\n{} · {} · {}",
                conversation::time_label(d["created_ms"].as_i64().unwrap_or_default()),
                text(&d["goal"]),
                role_label(text(&d["role"])),
                d["count"],
                text(&d["state"]),
                text(&d["need_id"]),
                text(&d["delegation_id"]),
                text(&d["reason"])
            ));
            if d["state"] == "proposed" {
                lines.push(format!(
                    "{} {} · @{}",
                    tr("Recommended", "推荐人选"),
                    d["members"],
                    text(&d["agent"])
                ));
            }
            if !items(&d["added"]).is_empty() {
                lines.push(format!("{} {}", tr("Added", "已补入"), d["added"]));
            }
        }
        for d in items(&v["history"]) {
            if d["state"] != "active" {
                lines.push(term(d));
            }
        }
        lines.join("\n")
    }

    pub(super) fn delegation_review(&self) -> String {
        let v = &self.view;
        let mut lines = vec![];
        let stop = v["kind"] == "delegate.stop";
        lines.push(
            match (stop, self.page == Page::Receipt) {
                (true, true) => tr("Revoked", "已撤销"),
                (true, false) => tr("Revoke delegation", "撤销补员委托"),
                (false, true) => tr("Delegation approved", "已批准补员委托"),
                _ => tr("Approve staffing delegation", "核对补员委托"),
            }
            .into(),
        );
        lines.push(term(v));
        if stop {
            lines.push(
                tr(
                    "Pending recommendations end. Current members keep their seats.",
                    "停止推荐，现有成员继续留任。",
                )
                .into(),
            );
        } else {
            lines.push(tr("The manager may only recommend people from this pool. Review the people and roles before anyone joins.",
                "总经理只能从这些候选人中推荐人选。每次加入项目前都需要你核对人员和职务。").into());
        }
        if v["request_id"].is_string() {
            lines.push(text(&v["request_id"]).into());
        }
        lines.join("\n")
    }
}
