//! Use only the authenticated speaker and the reviewed routing record.
//! A task owner is not automatically the person who made a proposal.
use super::*;

fn role(code: &str) -> &str {
    match code {
        "manager" | "manager_chat" => tr("Manager", "总经理"),
        "leader" => tr("Leader", "负责人"),
        "secretary" => tr("Secretary", "秘书"),
        "contact" => tr("Contact", "联系人"),
        "member" => tr("Member", "成员"),
        "" => tr("No appointment", "未任职"),
        other => other,
    }
}

fn speaker(r: &Value) -> String {
    let name = label(&r["name"]);
    let title = match r["requester"]["role"].as_str() {
        Some("manager" | "leader" | "secretary") => role(text(&r["requester"]["role"])),
        _ => name.as_str(),
    };
    let id = label(&r["requester"]["id"]);
    if id.is_empty() {
        title.to_owned()
    } else {
        format!("{title} #{id}")
    }
}

pub(in super::super) fn proposer(r: &Value) -> String {
    let route = &r["effect"]["coordination"];
    if route["source"] == "manager" {
        if let Some(id) = route["binding"]["manager"]["agent"].as_str() {
            return format!("{} #{}", role("manager"), view::visible(id));
        }
    }
    speaker(r)
}

pub(super) fn describe(r: &Value, actionable: bool, lines: &mut Vec<String>) {
    let from = speaker(r);
    let author = proposer(r);
    let mut attribution = format!("{}  {author}", tr("Proposed by", "提案人"));
    if from != author && !from.is_empty() {
        attribution.push_str(&format!(" · {}  {from}", tr("Via", "转交人")));
    }
    let route = &r["effect"]["coordination"];
    if let Some(id) = route["binding"]["dispatcher"].as_str() {
        attribution.push_str(&format!(
            " · {} #{}",
            tr("Dispatcher", "调度人"),
            view::visible(id)
        ));
    }
    lines.push(attribution);
    if actionable {
        lines.push(if r["requester"]["role"] == "secretary" {
            tr(
                "Return this operation’s result to the secretary",
                "本次操作的结果将告知秘书",
            )
            .into()
        } else {
            format!(
                "{} {from}",
                tr("Return this result to", "本次操作的结果将告知")
            )
        });
    }
    let changes = items(&r["effect"]["personnel_changes"]);
    if !changes.is_empty() {
        lines.push(format!(
            "{}  {}",
            tr("Appointments affected", "涉及任职"),
            changes.len()
        ));
        for change in changes {
            // The staffing review already groups each named candidate with
            // its role change on the corresponding page.
            if r["effect"]["kind"] == "staffing"
                && change["id"].is_string()
                && items(&r["effect"]["people"])
                    .iter()
                    .any(|person| person["id"] == change["id"])
            {
                continue;
            }
            let before = &change["before"];
            let after = &change["after"];
            let detail = if before["role"] == "manager" && after["role"] == "manager" {
                tr("Manager term or authority changed", "总经理任期或权限变更").to_owned()
            } else {
                format!(
                    "{} → {}",
                    role(text(&before["role"])),
                    role(text(&after["role"]))
                )
            };
            lines.push(format!("#{}  {detail}", label(&change["id"])));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_proposal_is_distinct_from_forwarder_and_appointee() {
        let mut request = json!({
            "requester":{"role":"secretary","id":"91"},"name":"Desk",
            "effect":{"coordination":{"source":"manager",
                "binding":{"manager":{"agent":"92"},"dispatcher":"92"}},
                "personnel_changes":[{"id":"93","before":{"role":"member","identity":"private"},
                    "after":{"role":"leader"}}]}
        });
        let mut lines = Vec::new();
        describe(&request, true, &mut lines);
        assert!(proposer(&request).ends_with("#92"));
        assert!(lines[0].contains("#91") && lines[0].contains("#92"));
        assert!(lines.last().unwrap().starts_with("#93"));
        assert!(!lines.join(" ").contains("private"));

        request["effect"]["kind"] = json!("staffing");
        request["effect"]["people"] = json!([{"id":"93"}]);
        lines.clear();
        describe(&request, true, &mut lines);
        assert!(!lines.join(" ").contains("#93"));
        request["requester"] = json!({"role":"leader","id":"94"});
        request["effect"] = json!({"owner":"93"});
        assert!(proposer(&request).ends_with("#94"));
        lines.clear();
        describe(&request, true, &mut lines);
        assert!(lines.iter().all(|line| line.contains("#94")));
        assert!(!lines.join(" ").contains("#93"));
    }
}
