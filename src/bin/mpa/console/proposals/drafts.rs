//! Local commands never send draft text to a provider. A number selects an
//! immutable id and revision from the last displayed page, never a new query.
use super::*;

enum Command<'a> {
    List,
    Previous,
    Next,
    Defer,
    Select(&'a str),
    New(&'a str),
}

fn parse(raw: &str) -> Option<Command<'_>> {
    let raw = raw.trim();
    Some(match raw {
        "列出草案" | "查看草案" | "暂缓草案列表" | "list drafts" => Command::List,
        "下一页草案" | "next drafts" => Command::Next,
        "上一页草案" | "previous drafts" => Command::Previous,
        "暂缓草案" | "暂存草案" | "defer draft" => Command::Defer,
        _ => {
            for prefix in ["另起草案", "新开草案", "new draft "] {
                if let Some(text) = raw.strip_prefix(prefix) {
                    return Some(Command::New(text.trim_start_matches([' ', '：', ':'])));
                }
            }
            for prefix in ["继续草案", "恢复草案", "resume draft"] {
                if let Some(n) = raw.strip_prefix(prefix) {
                    return Some(Command::Select(n.trim()));
                }
            }
            return None;
        }
    })
}

pub(super) fn matches(raw: &str) -> bool {
    parse(raw).is_some()
}

pub(super) fn request(app: &App, raw: &str, req: &mut Value) -> Result<()> {
    let Some(cmd) = parse(raw) else {
        req["step"] = json!("edit");
        req["text"] = json!(raw);
        return Ok(());
    };
    if !app.capability("secretary.drafts.multiple.v1") {
        return Err(tr(
            "Upgrade the daemon to keep multiple drafts.",
            "请升级服务以保存多份草案。",
        )
        .into());
    }
    let page = &app.data["local_answer"];
    let visible = page["status"] == "drafts"
        && page["instance"] == req["expected_instance"]
        && page["project"] == req["project"];
    let list = |offset: u64| json!({"action":"draft","step":"list","project":app.project,"expected_instance":app.data["board"]["instance"],"offset":offset});
    match cmd {
        Command::List => *req = list(0),
        Command::Next if visible && page["next"].is_u64() => {
            *req = list(page["next"].as_u64().unwrap())
        }
        Command::Previous if visible => {
            *req = list(page["offset"].as_u64().unwrap_or(0).saturating_sub(6))
        }
        Command::Next | Command::Previous => *req = list(0),
        Command::Defer if app.proposal_active() => req["step"] = json!("defer"),
        Command::Defer => *req = list(0),
        Command::New(text) => {
            if text.is_empty() {
                return Err(tr(
                    "Add a staffing request after new draft.",
                    "请在“另起草案”后写下增员要求。",
                )
                .into());
            }
            req["step"] = json!("new");
            req["text"] = json!(text);
        }
        Command::Select(n) => {
            if !visible || n.is_empty() {
                *req = list(0);
                return Ok(());
            }
            let choice = n
                .parse::<usize>()
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| items(&page["items"]).get(i))
                .ok_or_else(|| {
                    tr("Choose a draft on this page.", "请选择本页中的草案。").to_string()
                })?;
            if page["current"]["draft_id"] != req["draft_id"]
                || page["current"]["revision"] != req["revision"]
            {
                return Err(tr(
                    "Focused draft changed. List drafts again.",
                    "当前草案有变化，请重新列出草案。",
                )
                .into());
            }
            req["step"] = json!("select");
            req["selected_id"] = choice["draft_id"].clone();
            req["selected_revision"] = choice["revision"].clone();
        }
    }
    Ok(())
}

pub(super) fn display(page: &Value) -> String {
    let mut lines = vec![format!(
        "{} · {}",
        tr("Deferred drafts", "已暂缓草案"),
        page["total"]
    )];
    for (i, d) in items(&page["items"]).iter().enumerate() {
        lines.push(format!(
            "{} · {:.8} r{} · {:.48}",
            i + 1,
            text(&d["draft_id"]),
            d["revision"],
            view::visible(&text(&d["original"]).replace(['\n', '\r'], " "))
        ));
    }
    let mut commands = vec![];
    if !items(&page["items"]).is_empty() {
        commands.push(tr("resume draft 1", "继续草案 1"));
    }
    if page["next"].is_u64() {
        commands.push(tr("next drafts", "下一页草案"));
    }
    if page["offset"].as_u64().unwrap_or(0) > 0 {
        commands.push(tr("previous drafts", "上一页草案"));
    }
    if !commands.is_empty() {
        lines.push(commands.join(" · "));
    }
    if page["current"].is_object() {
        lines.push(
            tr(
                "Ctrl+Y returns to the current draft. Choosing another draft parks it.",
                "Ctrl+Y 返回当前草案。恢复其他草案时，当前草案自动暂缓。",
            )
            .into(),
        );
    }
    lines.join("\n")
}
