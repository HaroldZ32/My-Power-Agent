//! Local user authority is kept separate from ordinary team edits.
use super::*;
use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

const ROLES: [&str; 5] = ["member", "developer", "tester", "reviewer", "documentation"];

#[derive(Default)]
pub(super) struct Limits {
    roles: BTreeSet<&'static str>,
    people: u64,
    calls: u64,
    minutes: u64,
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
        lines.push(format!(
            "{} · {}",
            roles(items(&d["roles"]).iter().filter_map(Value::as_str)),
            conversation::time_label(d["deadline_ms"].as_i64().unwrap_or_default())
        ));
        lines.push(format!(
            "{} {}/{} · {} {}/{}",
            tr("People", "已补"),
            d["people_used"],
            d["max_people"],
            tr("Manager calls", "总经理调用"),
            d["calls_used"],
            d["max_calls"]
        ));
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
                self.limits = Limits::default();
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

    pub(super) fn limit(&mut self, k: &str, s: &str) -> Dispatch {
        let max = match k {
            "people" => 64,
            "calls" => 1024,
            _ => 525600,
        };
        let Ok(n) = s.parse::<u64>() else {
            return self.error(tr("Enter a positive integer", "请填写正整数"));
        };
        if !(1..=max).contains(&n) {
            return self.error(format!("1–{max}"));
        }
        match k {
            "people" => self.limits.people = n,
            "calls" => self.limits.calls = n,
            _ => self.limits.minutes = n,
        }
        None
    }

    pub(super) fn delegation_key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        match key {
            Char(c @ '1'..='5') => {
                let r = ROLES[c as usize - '1' as usize];
                if !self.limits.roles.remove(r) {
                    self.limits.roles.insert(r);
                }
            }
            Char('p') => self.edit("people", String::new()),
            Char('c') => self.edit("calls", String::new()),
            Char('t') => self.edit("minutes", String::new()),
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
                let l = &self.limits;
                if l.roles.is_empty()
                    || l.people == 0
                    || l.people > self.add.len() as u64
                    || l.calls == 0
                    || l.minutes == 0
                {
                    return self.error(tr(
                        "m Pool · 1–5 Roles · p People · c Calls · t Minutes",
                        "m 选人 · 1–5 职位 · p 人数 · c 次数 · t 分钟",
                    ));
                }
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                return self.preview(
                    json!({"kind":"delegate","epoch":manager["epoch"],"agent":manager["agent"],
                    "pool":self.add,"roles":l.roles,"max_people":l.people,"max_calls":l.calls,
                    "deadline_ms":now+l.minutes*60000}),
                );
            }
            _ => {}
        }
        None
    }

    pub(super) fn pool_detail(&self) -> String {
        let m = &self.list["manager"];
        let l = &self.limits;
        let mut v = vec![format!(
            "{} @{} · {} {} · {}",
            tr("Manager", "总经理"),
            text(&m["agent"]),
            tr("term", "任期"),
            m["epoch"],
            conversation::time_label(m["expires_ms"].as_i64().unwrap_or_default())
        )];
        v.push(format!(
            "p {} · c {} · t {} · {}",
            l.people,
            l.calls,
            l.minutes,
            roles(l.roles.iter().copied())
        ));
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
                "Choose idle workers only. Only new requests may use this budget.",
                "仅可选择空闲人员。仅新申请可使用此额度。",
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
            if d["charged_ms"].is_number() {
                lines.push(format!(
                    "{} #{}",
                    tr("Manager call", "总经理调用"),
                    d["call_number"]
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
            lines.push(tr("No new additions. In-flight advice cannot change seats. Existing members keep their seats.",
                "停止增补，在途建议不能改变席位。已加入的成员继续留任。").into());
        } else {
            lines.push(tr("Each eligible new request may charge one manager turn. Only listed idle people can be added as members, with these exact model bindings. No moves, model changes, write grants or delivery rights.",
                "每项合格的新申请可能产生一次总经理调用费用。仅可按所列模型增补清单中的空闲成员。不能调走人员、改模型、扩大写入或交付授权。").into());
            lines.push(
                if v["automatic"] == true || v["goal_execution"].is_object() {
                    tr(
                        "Filling a request may resume already authorized work and incur charges.",
                        "补齐后可能恢复已授权的工作并产生费用。",
                    )
                } else {
                    tr("Scheduling stays off.", "项目调度保持关闭。")
                }
                .into(),
            );
        }
        if v["request_id"].is_string() {
            lines.push(text(&v["request_id"]).into());
        }
        lines.join("\n")
    }
}
