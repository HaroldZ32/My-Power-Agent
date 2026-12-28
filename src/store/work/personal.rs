//! Human-to-agent conversations have a distinct audience. No row from the
//! secretary timeline, a shared project, or a legacy DM is model context.
use super::*;
use rusqlite::Transaction;
mod budget;
const DEFAULT_GOAL_CALLS: u64 = 12;
const DEFAULT_GOAL_MINUTES: u64 = 60;
pub(in crate::store) mod catalog;
mod intent;
mod matters;
mod orders;
pub(super) mod profile;
mod progress;
mod recovery;
pub(super) use recovery::recover_pending;
mod requests;
pub(super) use intent::{workbench_constraints, workbench_instruction};
pub(in crate::store) use requests::plans::project::{
    delete_chat_plan_step, invalidate_deleted_project_records, read_chat_plan_step,
    record_chat_plan_step, record_project_plan_step, verify_executing_chat_plan,
};
pub(super) use requests::plans::{inquiry, manager::brief as dispatch_brief, message, perform};
pub(super) use requests::tool_with_capacity;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "personal_turns")? {
        profile::initialize(db)?;
        requests::initialize(db)?;
        budget::initialize(db)?;
        matters::initialize(db)?;
        return progress::initialize(db);
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE personal_turns(
            seq INTEGER PRIMARY KEY AUTOINCREMENT, identity TEXT NOT NULL,
            request_id TEXT NOT NULL UNIQUE, digest TEXT NOT NULL,
            status TEXT NOT NULL, body TEXT NOT NULL,
            created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, seen_ms INTEGER);
         CREATE INDEX personal_history ON personal_turns(identity,seq);
         CREATE UNIQUE INDEX personal_active ON personal_turns(identity)
            WHERE status='generating';
         CREATE INDEX personal_queue ON personal_turns(identity,seq)
            WHERE status IN ('queued','generating');",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::PERSONAL_WRITER],
    )?;
    tx.commit()?;
    profile::initialize(db)?;
    requests::initialize(db)?;
    budget::initialize(db)?;
    matters::initialize(db)?;
    progress::initialize(db)
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    requests::recover(db, false)?;
    db.execute(
        "UPDATE personal_turns SET status='interrupted',updated_ms=?,
        body=json_set(json_remove(body,'$.progress.wake'),'$.reason','order_wait_disabled')
        WHERE status='waiting' AND body->>'$.progress.wake'='order'",
        [now_ms()],
    )?;
    // With recovery disabled, manual review must remain reachable.
    db.execute(
        "UPDATE personal_turns SET body=json_remove(body,'$.progress.wake')
        WHERE status='waiting' AND body->>'$.progress.wake' IS NOT NULL",
        [],
    )?;
    // An interrupted provider call may already have been billed. Recovery
    // publishes a receipt and never re-submits the prompt.
    db.execute(
        "UPDATE personal_turns SET status='interrupted', updated_ms=?,
            body=json_set(body,'$.reason','service_restarted')
         WHERE status IN ('queued','generating')",
        [now_ms()],
    )?;
    Ok(())
}

fn peer(db: &Connection, req: &Value) -> Result<address::Contact> {
    if let Some(to) = req.get("to").filter(|v| !v.is_null()) {
        let target: address::Address = serde_json::from_value(to.clone())
            .map_err(|_| Error::Request("invalid_address".into()))?;
        if target.id == "0" {
            return invalid("invalid_personal_recipient");
        }
        let contact = address::check(db, "0", &target)?;
        if contact.address.id != secretary_id(db)? {
            return Ok(contact);
        }
    }
    address::role(db, "0", "secretary", None)
}

fn contacts(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "cursor"])?;
    let mut query = json!({"limit":50});
    if let Some(cursor) = req.get("cursor") {
        query["cursor"] = cursor.clone()
    }
    let page = address::directory(db, "0", &query)?;
    let secretary = address::role(db, "0", "secretary", None)?;
    let mut contacts = Vec::new();
    if req.get("cursor").is_none() {
        contacts.push(json!(secretary));
        if let Ok(manager) = address::role(db, "0", "manager", None) {
            contacts.push(json!(manager))
        }
        let mut names = db.prepare("SELECT project FROM project_instances ORDER BY project")?;
        for name in names.query_map([], |r| r.get::<_, String>(0))? {
            if let Ok(leader) = address::role(db, "0", "leader", Some(&name?)) {
                contacts.push(json!(leader))
            }
        }
    }
    let people = page["contacts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["address"]["id"] != "0" && c["address"]["id"] != secretary.address.id);
    contacts.extend(people.cloned());
    let mut counts=db.prepare("SELECT count(*) FILTER (WHERE seen_ms IS NULL AND status IN ('done','interrupted')),
         count(*) FILTER (WHERE status='waiting'),count(*) FILTER (WHERE status IN ('queued','generating'))
         FROM personal_turns WHERE identity=?")?;
    let mut active =
        db.prepare("SELECT EXISTS(SELECT 1 FROM work_runs WHERE owner=? AND ended_ms IS NULL)")?;
    for c in &mut contacts {
        let (unread, pending, talking) =
            counts.query_row([field(&c["address"], "identity")?], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
        let busy = active.query_row([field(&c["address"], "id")?], |r| r.get::<_, bool>(0))?;
        c["unread"] = json!(unread);
        c["pending"] = json!(pending);
        c["activity"] = json!(if busy {
            "working"
        } else if talking > 0 {
            "replying"
        } else {
            "idle"
        });
    }
    Ok(json!({"contacts":contacts,"next":page["next"]}))
}

fn seen(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to", "through"])?;
    let who = peer(db, req)?;
    let through = integer(req.get("through"), 1, i64::MAX, "invalid_cursor")?;
    let n=db.execute("UPDATE personal_turns SET seen_ms=? WHERE identity=? AND seq<=? AND seen_ms IS NULL AND status IN ('done','interrupted')",
        params![now_ms(),who.address.identity,through])?;
    Ok(json!({"seen":n}))
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut body = stored_json(r.get(3)?)?;
    body["seq"] = json!(r.get::<_, i64>(0)?);
    body["request_id"] = json!(r.get::<_, String>(1)?);
    body["status"] = json!(r.get::<_, String>(2)?);
    body["created_ms"] = json!(r.get::<_, i64>(4)?);
    body["updated_ms"] = json!(r.get::<_, i64>(5)?);
    body["seen_ms"] = json!(r.get::<_, Option<i64>>(6)?);
    if body["progress"].is_object()
        && matches!(body["status"].as_str(), Some("done" | "interrupted"))
    {
        body["progress"]["wait"] = Value::Null;
    }
    Ok(body)
}

const SELECT: &str =
    "SELECT seq,request_id,status,body,created_ms,updated_ms,seen_ms,digest FROM personal_turns";

fn receipt(db: &Connection, key: &str) -> Result<Value> {
    db.query_row(&format!("{SELECT} WHERE request_id=?"), [key], row)
        .optional()?
        .ok_or_else(|| Error::NotFound("unknown_personal_turn".into()))
}

fn list(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to", "before"])?;
    requests::expire(db)?;
    let contact = peer(db, req)?;
    let before = match req.get("before") {
        Some(v) => integer(Some(v), 1, i64::MAX, "invalid_cursor")?,
        None => i64::MAX,
    };
    let mut stmt = db.prepare(&format!(
        "{SELECT} WHERE identity=? AND seq<? ORDER BY seq DESC LIMIT 26"
    ))?;
    let mut turns = stmt
        .query_map(params![&contact.address.identity, before], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = if turns.len() > 25 {
        turns.pop();
        turns.last().map(|t| t["seq"].clone())
    } else {
        None
    };
    turns.reverse();
    let mut view = json!({"peer":contact, "items":turns, "next":next});
    match profile::selected(db, &contact.address) {
        Ok((m, _)) => view["model"] = m,
        Err(e) => view["unavailable"] = json!(e.code()),
    }
    view["budget"] = budget::view(db, &contact.address.identity)?;
    requests::page(db, &mut view)?;
    Ok(view)
}

// A source path stays on the local side of the provider boundary. A model
// can refer to the attachment, never supply a path in its place.
fn prompt_text(raw: &str) -> Result<String> {
    local_sources(raw).map(|r| r.0)
}

// Only the placeholder string is model input. Source selection is re-derived from
// the immutable user message at review time. Never accept a path from a tool.
fn local_sources(raw: &str) -> Result<(String, Vec<String>)> {
    let lower = raw.to_ascii_lowercase();
    if [
        "-----begin private key",
        "-----begin openssh private key",
        "authorization: bearer ",
        "api_key=",
        "api-key:",
        "password=",
        "agent_channel_token=",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || lower
            .split_whitespace()
            .any(|v| v.len() > 18 && v.starts_with("sk-"))
    {
        return invalid("remove_private_credentials");
    }
    // A bare, pasted directory may contain spaces. Treat the whole line
    // as one private source, including any spaces or punctuation.
    let stripped = raw.trim();
    if (stripped.starts_with('/') || stripped.starts_with("~/")) && !stripped.contains('\n') {
        return Ok(("[local source]".to_string(), vec![stripped.to_owned()]));
    }
    let mut paths = Vec::new();
    let mut prompt = String::new();
    let mut start = 0;
    for (i, c) in raw.char_indices() {
        if i < start || c != '/' {
            continue;
        }
        let prior = raw[..i].chars().next_back();
        let prefix = &raw[..i];
        let head = prefix.split_whitespace().next_back().unwrap_or_default();
        if (head.contains("://") && !head.contains("file://"))
            || prefix.ends_with(':') && raw[i..].starts_with("//") && !prefix.ends_with("file:")
            || prefix.ends_with(":/")
            || prior.is_some_and(|p| p.is_ascii_alphanumeric() || matches!(p, '-' | '_'))
        {
            continue;
        }
        let mut path_start = i;
        if prefix.ends_with("..") {
            path_start -= 2;
        } else if matches!(prior, Some('~' | '.')) {
            path_start -= 1;
        }
        let close = match raw[..path_start].chars().next_back() {
            Some('“') => Some('”'),
            Some(c @ ('"' | '\'' | '\x60')) => Some(c),
            _ => None,
        };
        let end = raw[i..]
            .find(|ch: char| {
                ch == '\n'
                    || close.map_or_else(
                        || ch.is_whitespace() || "，。；！？、）)]}\"”'\x60,;".contains(ch),
                        |quote| ch == quote,
                    )
            })
            .map_or(raw.len(), |n| i + n);
        if end == i + 1 && path_start == i {
            continue; // A standalone slash can separate alternatives or mark division.
        }
        prompt.push_str(&raw[start..path_start]);
        paths.push(raw[path_start..end].to_owned());
        prompt.push_str("[local source]");
        start = end;
    }
    prompt.push_str(&raw[start..]);
    Ok((prompt, paths))
}

fn begin(db: &Connection, req: &Value) -> Result<Value> {
    let business_reads = std::env::var("MPA_SECRETARY_REVIEW_READS").as_deref() != Ok("1");
    begin_with_read_policy(db, req, business_reads)
}

// Bind read policy once. Pending turns from earlier releases retain their
// original permission checks, including after a daemon restart.
fn begin_with_read_policy(db: &Connection, req: &Value, business_reads: bool) -> Result<Value> {
    models::check_fields(req, &["action", "to", "request_id", "text", "fingerprint"])?;
    let key = field(req, "request_id")?;
    validate_request_id(key)?;
    let digest = sha256_hex(&req.to_string());
    if let Some(mut reply) = db
        .query_row(&format!("{SELECT} WHERE request_id=?"), [key], row)
        .optional()?
    {
        // A reused request id must not reveal the previous recipient's
        // private turn after reassignment. A changed host is not a new task.
        field(req, "fingerprint")?;
        let current = peer(db, req)?;
        if reply["to"]["identity"] != current.address.identity {
            return conflict("receipt_recipient_changed");
        }
        if reply["text"] != req["text"] || reply["to"] != json!(current.address) {
            return conflict("request_id_conflict");
        }
        reply["replay"] = json!(true);
        return Ok(reply);
    }
    let contact = peer(db, req)?;
    let text = field(req, "text")?;
    let prompt = prompt_text(text)?;
    let (selected, seat) = profile::selected(db, &contact.address)?;
    if !profile::fingerprint_matches(&selected, &seat, field(req, "fingerprint")?) {
        return conflict("personal_model_changed");
    }
    budget::require(db, &contact.address.identity)?;
    let pending:i64=db.query_row("SELECT count(*) FROM personal_turns WHERE identity=? AND status IN ('queued','generating')", [&contact.address.identity], |r|r.get(0))?;
    if pending >= 4 {
        return conflict("personal_queue_full");
    }
    let office = director::appointment(db)?;
    let manager = office["agent"] == contact.address.id;
    let session = requests::session_with_seat(db, &contact.address.identity, &selected, &seat)?;
    let classified = intent::classify_utterance(&prompt);
    let turn_intent = classified.to_json(&prompt, "local_human_composer");
    let mut body = json!({
        "session": session,
        "manager": manager,
        "business_reads": business_reads && selected["origin"] == "secretary",
        "to": contact.address,
        "name": contact.name,
        "model": selected,
        "source": "local_human_composer",
        "text": text,
        "prompt": prompt,
        "turn_intent": turn_intent,
    });
    let time = now_ms();
    if manager {
        body["manager_epoch"] = office["epoch"].clone();
        if office["policy"]["level"] == 2 && director::authority::in_term(&office["policy"], time) {
            body["dispatch_role"] = json!("manager");
        }
    } else if contact.address.role == "leader" {
        let name = field(&body["to"], "project")?;
        let p = Store::query_project(db, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(db, &p)?;
        body["leader_appointment"] = json!(board.appointments.get(&contact.address.id));
        body["dispatch_role"] = json!("leader");
    }
    if selected["origin"] == "secretary" {
        body["progress"] = progress::initial(time);
    }
    if db.execute(
        "INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms)
         VALUES(?,?,?,'queued',?,?,?) ON CONFLICT DO NOTHING",
        params![
            contact.address.identity,
            key,
            digest,
            body.to_string(),
            time,
            time
        ],
    )? != 1
    {
        return conflict("personal_turn_in_progress");
    }
    receipt(db, key)
}

fn current(db: &Connection, turn: &Value) -> Result<()> {
    let contact = peer(db, turn)?;
    requests::check_session(db, turn)?;
    requests::check_continuation(db, turn)?;
    if let Some(o) = turn.get("order_receipt") {
        if turn["business_reads"] != true {
            return conflict("order_wait_unavailable");
        }
        requests::project_ref(db, field(o, "project")?, field(o, "instance")?)?;
    }
    let office = director::appointment(db)?;
    if (office["agent"] == contact.address.id) != (turn["manager"] == true)
        || turn
            .get("manager_epoch")
            .is_some_and(|epoch| *epoch != office["epoch"])
        || (turn["dispatch_role"] == "manager"
            && (office["policy"]["level"] != 2
                || !director::authority::in_term(&office["policy"], now_ms())))
    {
        return conflict("contact_changed");
    }
    let (selected, seat) = profile::selected(db, &contact.address)?;
    let turn_fp = turn["model"]["fingerprint"].as_str().unwrap_or_default();
    if !profile::fingerprint_matches(&selected, &seat, turn_fp)
        && !requests::turn_approved_own_secretary_switch(db, turn)?
    {
        return conflict("personal_model_changed");
    }
    Ok(())
}

#[cfg(test)]
fn ready(db: &Connection, key: &str) -> Result<bool> {
    ready_round(db, key, None)
}

fn ready_round(db: &Connection, key: &str, expected_round: Option<u64>) -> Result<bool> {
    let turn = receipt(db, key)?;
    if turn["status"] != "queued"
        || turn["progress"]["wake"].is_string()
        || expected_round.is_some_and(|r| turn["round"].as_u64().unwrap_or(0) != r)
    {
        return conflict("personal_turn_inactive");
    }
    db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM personal_turns
        WHERE identity=?1 AND ((seq<?2 AND status='queued') OR status='generating'))
        AND NOT EXISTS(SELECT 1 FROM work_runs WHERE owner=?3 AND ended_ms IS NULL)
        AND NOT EXISTS(SELECT 1 FROM direct_turns WHERE status='running' AND body->>'owner'=?3)
        AND NOT EXISTS(SELECT 1 FROM project_members m JOIN work_boards b ON b.project=m.project_name
            JOIN json_each(b.body,'$.orders') o
            WHERE m.agent_id=?3 AND o.value->>'owner'=?3 AND o.value->>'state'='RUNNING')",
        params![turn["to"]["identity"].as_str(), turn["seq"].as_i64(),turn["to"]["id"].as_str()],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn find_non_overlapping(
    haystack: &str,
    needle: &str,
    claimed: &[(usize, usize)],
    word_boundary: bool,
) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let starts_alnum = needle
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    let ends_alnum = needle
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    let mut start = 0;
    while start < haystack.len() {
        let rel = haystack[start..].find(needle)?;
        let abs_start = start + rel;
        let abs_end = abs_start + needle.len();
        let overlaps = claimed.iter().any(|&(s, e)| abs_start < e && abs_end > s);
        let boundary_ok = !word_boundary
            || ((!starts_alnum
                || haystack[..abs_start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphanumeric()))
                && (!ends_alnum
                    || haystack[abs_end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_ascii_alphanumeric())));
        if !overlaps && boundary_ok {
            return Some((abs_start, abs_end));
        }
        start = abs_start
            + haystack[abs_start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
    }
    None
}

pub(super) fn parse_display_ordinal(raw: &str) -> Option<usize> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('@') {
        return rest
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=64).contains(&n));
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("ordinal:") {
        return rest
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=64).contains(&n));
    }
    match lower
        .trim_start_matches("the ")
        .trim_end_matches(" one")
        .trim_end_matches(" person")
        .trim_end_matches(" work order")
        .trim_end_matches(" order")
        .trim_end_matches(" task")
        .trim_end_matches(" item")
    {
        "first" | "1st" => return Some(1),
        "second" | "2nd" => return Some(2),
        "third" | "3rd" => return Some(3),
        "fourth" | "4th" => return Some(4),
        "fifth" | "5th" => return Some(5),
        "sixth" | "6th" => return Some(6),
        "seventh" | "7th" => return Some(7),
        "eighth" | "8th" => return Some(8),
        "ninth" | "9th" => return Some(9),
        "tenth" | "10th" => return Some(10),
        _ => {}
    }
    for prefix in ["前面", "刚才", "上面", "上次", "其中", "里面", "里头", "里"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    let rest = s.strip_prefix('第')?;
    let num_part = [
        "张工单",
        "张单",
        "个人",
        "张",
        "单",
        "条",
        "项",
        "个",
        "位",
        "名",
        "人",
    ]
    .into_iter()
    .find_map(|suf| rest.strip_suffix(suf))?;
    if let Ok(n) = num_part.parse::<usize>() {
        return (1..=64).contains(&n).then_some(n);
    }
    let zh = match num_part {
        "一" => 1,
        "二" | "两" => 2,
        "三" => 3,
        "四" => 4,
        "五" => 5,
        "六" => 6,
        "七" => 7,
        "八" => 8,
        "九" => 9,
        "十" => 10,
        "十一" => 11,
        "十二" => 12,
        "十三" => 13,
        "十四" => 14,
        "十五" => 15,
        "十六" => 16,
        "十七" => 17,
        "十八" => 18,
        "十九" => 19,
        "二十" => 20,
        _ => return None,
    };
    Some(zh)
}

fn mask_cited_quotes(folded: &str) -> String {
    const CITE_VERBS: &[&str] = &[
        "问",
        "说",
        "提到",
        "转述",
        "引用",
        "原话",
        "asked",
        "said",
        "quoted",
        "wrote",
        "mentioned",
    ];
    let chars: Vec<(usize, char)> = folded.char_indices().collect();
    let mut out = String::with_capacity(folded.len());
    let mut i = 0usize;
    while i < chars.len() {
        let (byte_pos, ch) = chars[i];
        let closer = match ch {
            '「' => Some('」'),
            '『' => Some('』'),
            '“' => Some('”'),
            '‘' => Some('’'),
            '"' => Some('"'),
            _ => None,
        };
        if let Some(end_ch) = closer {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&(_, c)| c == end_ch) {
                let prefix_window: String = folded[..byte_pos]
                    .chars()
                    .rev()
                    .take(14)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let trimmed_prefix = prefix_window.trim_end_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，')
                });
                let is_citation = CITE_VERBS.iter().any(|v| trimmed_prefix.ends_with(v));
                if is_citation {
                    out.push(ch);
                    for _ in 0..rel_end {
                        out.push('\u{FFFD}');
                    }
                    out.push(end_ch);
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn candidate_person_names(entry: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(n) = entry["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let f = people::fold(n);
        if !f.is_empty() {
            out.push(f);
        }
    }
    for alias in entry["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let f = people::fold(alias.trim());
        if !f.is_empty() && !out.contains(&f) {
            out.push(f);
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.len()));
    out
}

fn is_id_name_sep(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】' | '·' | '-' | ':' | '：' | '/'
        )
}

fn claim_adjacent_name(
    searchable: &str,
    id_s: usize,
    id_e: usize,
    names: &[String],
    claimed: &mut Vec<(usize, usize)>,
) -> usize {
    let before_trimmed = searchable[..id_s].trim_end_matches(is_id_name_sep);
    let before_end = before_trimmed.len();
    for name in names {
        if before_trimmed.ends_with(name.as_str()) {
            let name_s = before_end - name.len();
            let starts_alnum = name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
            let boundary_ok = !starts_alnum
                || searchable[..name_s]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphanumeric());
            let overlaps = claimed.iter().any(|&(s, e)| name_s < e && before_end > s);
            if boundary_ok && !overlaps {
                claimed.push((name_s, id_s));
                return name_s;
            }
        }
    }
    let after_slice = &searchable[id_e..];
    let after_trimmed = after_slice.trim_start_matches(is_id_name_sep);
    let after_start = searchable.len() - after_trimmed.len();
    for name in names {
        if after_trimmed.starts_with(name.as_str()) {
            let name_e = after_start + name.len();
            let ends_alnum = name
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric());
            let boundary_ok = !ends_alnum
                || searchable[name_e..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric());
            let overlaps = claimed.iter().any(|&(s, e)| id_e < e && name_e > s);
            if boundary_ok && !overlaps {
                claimed.push((id_e, name_e));
                return id_s;
            }
        }
    }
    id_s
}

fn align_displayed_people(observed: &[Value], answer: &str) -> Vec<Value> {
    let per_person_names: Vec<Vec<String>> = observed.iter().map(candidate_person_names).collect();
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    for names in &per_person_names {
        for n in names {
            *name_counts.entry(n.clone()).or_default() += 1;
        }
    }
    let searchable = mask_cited_quotes(&people::fold(answer));
    let mut offsets: Vec<Option<usize>> = vec![None; observed.len()];
    let mut matched_by_id: Vec<bool> = vec![false; observed.len()];
    let mut ambiguous_flags: Vec<bool> = vec![false; observed.len()];
    let mut claimed: Vec<(usize, usize)> = Vec::new();

    // Pass 1: exact #id (or immutable identity) mentions, longest first, simultaneously
    // claiming adjacent display-name spans ("小王子 #990003" or "Alex #8386").
    let mut id_order: Vec<usize> = (0..observed.len()).collect();
    id_order.sort_by(|&a, &b| {
        let la = observed[a]["id"].as_str().map_or(0, str::len);
        let lb = observed[b]["id"].as_str().map_or(0, str::len);
        lb.cmp(&la).then(a.cmp(&b))
    });
    for idx in id_order {
        let id = observed[idx]["id"].as_str().unwrap_or_default();
        if !id.is_empty() {
            let id_tag = people::fold(&format!("#{id}"));
            while let Some((s, e)) = find_non_overlapping(&searchable, &id_tag, &claimed, true) {
                claimed.push((s, e));
                let earliest =
                    claim_adjacent_name(&searchable, s, e, &per_person_names[idx], &mut claimed);
                matched_by_id[idx] = true;
                offsets[idx] = Some(offsets[idx].map_or(earliest, |old| old.min(earliest)));
            }
        }
        let ident = observed[idx]["identity"].as_str().unwrap_or_default();
        if !ident.is_empty() {
            let ident_tag = people::fold(ident);
            while let Some((s, e)) = find_non_overlapping(&searchable, &ident_tag, &claimed, true) {
                claimed.push((s, e));
                let earliest =
                    claim_adjacent_name(&searchable, s, e, &per_person_names[idx], &mut claimed);
                matched_by_id[idx] = true;
                offsets[idx] = Some(offsets[idx].map_or(earliest, |old| old.min(earliest)));
            }
        }
    }

    // Pass 2: folded names & aliases across ALL observed people (including those already
    // matched by #id when non-homonym, so prefixes like "小王" can never match inside any
    // occurrence of "小王子").
    let mut name_order: Vec<(usize, String)> = Vec::new();
    for (idx, names) in per_person_names.iter().enumerate() {
        for n in names {
            name_order.push((idx, n.clone()));
        }
    }
    name_order.sort_by(|(ia, na), (ib, nb)| nb.len().cmp(&na.len()).then(ia.cmp(ib)));
    let mut shared_homonym_pos: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, folded) in name_order {
        let homonym = name_counts.get(&folded).copied().unwrap_or(0) > 1;
        if matched_by_id[idx] {
            if !homonym {
                while let Some((s, e)) = find_non_overlapping(&searchable, &folded, &claimed, true)
                {
                    claimed.push((s, e));
                    offsets[idx] = Some(offsets[idx].map_or(s, |old| old.min(s)));
                }
            }
            continue;
        }
        if !homonym {
            while let Some((s, e)) = find_non_overlapping(&searchable, &folded, &claimed, true) {
                claimed.push((s, e));
                offsets[idx] = Some(offsets[idx].map_or(s, |old| old.min(s)));
            }
        } else if let Some((s, e)) = find_non_overlapping(&searchable, &folded, &claimed, true) {
            claimed.push((s, e));
            shared_homonym_pos.entry(folded).or_insert(s);
            offsets[idx] = Some(offsets[idx].map_or(s, |old| old.min(s)));
            ambiguous_flags[idx] = true;
        } else if offsets[idx].is_none() {
            if let Some(&pos) = shared_homonym_pos.get(&folded) {
                offsets[idx] = Some(pos);
                ambiguous_flags[idx] = true;
            }
        }
    }

    let mut ranked: Vec<(bool, usize, usize, Value)> = Vec::new();
    for (idx, entry) in observed.iter().enumerate() {
        let offset = offsets[idx];
        let ambiguous = ambiguous_flags[idx];
        let mentioned = offset.is_some();
        let raw_name = entry["name"].as_str().unwrap_or_default().trim();
        let mut clean = json!({
            "id": entry["id"],
            "identity": entry["identity"],
            "role": entry["role"],
            "view": entry["view"],
            "call_id": entry["call_id"],
            "mentioned": mentioned,
        });
        if !raw_name.is_empty() {
            clean["name_digest"] = json!(sha256_hex(&people::fold(raw_name)));
        }
        if entry["profile_revision"].is_number() {
            clean["profile_revision"] = entry["profile_revision"].clone();
        }
        if entry["project"].is_string() {
            clean["project"] = entry["project"].clone();
            clean["instance"] = entry["instance"].clone();
        }
        if ambiguous {
            clean["ambiguous_order"] = json!(true);
        }
        ranked.push((!mentioned, offset.unwrap_or(usize::MAX), idx, clean));
    }
    ranked.sort_by_key(|(unmentioned, offset, idx, _)| (*unmentioned, *offset, *idx));
    let mut shown_ordinal = 0usize;
    ranked
        .into_iter()
        .map(|(unmentioned, _, _, mut item)| {
            if unmentioned {
                item["ordinal"] = Value::Null;
            } else {
                shown_ordinal += 1;
                item["ordinal"] = json!(shown_ordinal);
            }
            item
        })
        .collect()
}

fn inspect_person_reference_drift(db: &Connection, p: &Value) -> Result<(Value, Option<Value>)> {
    let saved_id = p["id"].as_str().unwrap_or_default();
    let saved_identity = p["identity"].as_str().unwrap_or_default();
    let saved_digest = p["name_digest"].as_str();
    let live_by_ident: Option<(String, i64, String)> = if !saved_identity.is_empty() {
        db.query_row(
            "SELECT agent,revision,display_name FROM person_profiles WHERE identity=?1",
            [saved_identity],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    } else {
        None
    };
    let current_ident_for_id: Option<String> = if !saved_id.is_empty() {
        db.query_row(
            "SELECT identity FROM person_profiles WHERE agent=?1",
            [saved_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let identity_replaced =
        !saved_identity.is_empty() && current_ident_for_id.as_deref() != Some(saved_identity);
    let renamed = match (&live_by_ident, saved_digest) {
        (Some((_, _, live_name)), Some(d)) => sha256_hex(&people::fold(live_name)) != d,
        _ => false,
    };
    let mut left_project = false;
    let mut appointment_changed = false;
    if let (Some(proj), Some(uid)) = (p["project"].as_str(), p["instance"].as_str()) {
        if requests::project_ref(db, proj, uid).is_err() {
            left_project = true;
            appointment_changed = true;
        } else if let Some((ref live_agent, _, _)) = live_by_ident {
            if let Some(pr) = Store::query_project(db, proj)? {
                let board = Board::load(db, &pr)?;
                if !board.seats.contains_key(live_agent) {
                    left_project = true;
                    appointment_changed = true;
                } else {
                    let live_role = if board.leader(live_agent) {
                        "leader"
                    } else {
                        "member"
                    };
                    if p["role"].as_str().is_some_and(|old_r| {
                        matches!(old_r, "leader" | "member") && old_r != live_role
                    }) {
                        appointment_changed = true;
                    }
                }
            }
        } else {
            left_project = true;
            appointment_changed = true;
        }
    }
    let mut clean = p.clone();
    let digest_entry = saved_digest.map(|d| {
        json!({
            "id": p["id"],
            "identity": p["identity"],
            "ordinal": p["ordinal"],
            "name_digest": d,
        })
    });
    if let Some(obj) = clean.as_object_mut() {
        obj.remove("name_digest");
        obj.remove("profile_revision");
        if renamed {
            obj.insert("renamed".into(), json!(true));
        }
        if identity_replaced {
            obj.insert("identity_replaced".into(), json!(true));
        }
        if left_project {
            obj.insert("left_project".into(), json!(true));
        }
        if appointment_changed {
            obj.insert("appointment_changed".into(), json!(true));
        }
    }
    Ok((clean, digest_entry))
}

fn secretary_history(db: &Connection, turn: &Value) -> Result<(Vec<Value>, Value, Vec<Value>)> {
    let mut stmt = db.prepare(
        "SELECT request_id,status,body FROM personal_turns
         WHERE identity=? AND seq<? AND status IN ('done','interrupted')
         ORDER BY seq DESC LIMIT 24",
    )?;
    let mut rows = stmt.query(params![
        turn["to"]["identity"].as_str(),
        turn["seq"].as_i64()
    ])?;
    let mut call_stmt = db.prepare(requests::RECENT_CALLS)?;
    let session = field(turn, "session")?;
    let mut history = Vec::new();
    let mut bytes = 0usize;
    let mut recent_people: Option<Value> = None;
    let mut name_digests: Vec<Value> = Vec::new();
    while let Some(r) = rows.next()? {
        if history.len() >= 12 {
            break;
        }
        let prev_key: String = r.get(0)?;
        let status: String = r.get(1)?;
        let body = stored_json(r.get(2)?)?;
        if body["model"]["fingerprint"] != turn["model"]["fingerprint"]
            || body["session"] != turn["session"]
        {
            break;
        }
        let calls = call_stmt
            .query_map(params![&prev_key, session], |c| {
                Ok((
                    c.get::<_, String>(0)?,
                    c.get::<_, String>(1)?,
                    stored_json(c.get(2)?)?,
                    stored_json(c.get(3)?)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let reason = body["reason"].as_str();
        let has_host_records = body["host_records"]
            .as_array()
            .is_some_and(|v| !v.is_empty());
        if status == "interrupted"
            && calls.is_empty()
            && !has_host_records
            && !matches!(reason, Some("denied" | "cancelled" | "expired"))
        {
            continue;
        }
        let entry = if calls.is_empty()
            && !has_host_records
            && body["restricted"] != true
            && status == "done"
        {
            json!({"user": body["prompt"], "reply": body["answer"]})
        } else {
            // Omitted evidence may contain a prior disclosure.
            let mut disclosed = has_host_records
                || (body["restricted"] == true
                    && (calls.is_empty()
                        || body["calls"].as_array().map_or(0, Vec::len) > calls.len()));
            let mut evidence = Vec::new();
            for (cid, tool, args, result) in &calls {
                let state = result["state"].as_str().unwrap_or_default();
                if matches!(state, "verified" | "answered" | "done") {
                    disclosed = true;
                }
                let mut ev = json!({
                    "call_id": cid,
                    "tool": tool,
                    "source": result["source"],
                    "state": state,
                });
                if result["observed_ms"].is_number() {
                    ev["observed_ms"] = result["observed_ms"].clone();
                }
                if result["reason"].is_string() {
                    ev["reason"] = result["reason"].clone();
                }
                if result["request"].is_string() {
                    ev["request"] = result["request"].clone();
                }
                if tool == "chat_lookup" && state == "verified" {
                    ev["reusable"] = json!(requests::lookup_reusable(db, turn, result)?);
                } else if matches!(state, "unavailable" | "denied" | "blocked_by_turn_intent") {
                    if let Some(input) = requests::safe_args(tool, args) {
                        ev["input"] = input;
                    }
                }
                evidence.push(ev);
            }
            if recent_people.is_none() {
                if let Some(people) = body["references"]["people"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                {
                    let mut filtered = Vec::new();
                    let mut unshown_count = 0usize;
                    let mut digests = Vec::new();
                    for p in people {
                        let mut src = json!({"view": p["view"]});
                        if p["project"].is_string() {
                            src["project"] = p["project"].clone();
                            src["instance"] = p["instance"].clone();
                        }
                        if requests::scope_denied(db, turn, &src)? {
                            continue;
                        }
                        if p["mentioned"] != true {
                            unshown_count += 1;
                            continue;
                        }
                        let (clean, digest_opt) = inspect_person_reference_drift(db, p)?;
                        if let Some(d) = digest_opt {
                            digests.push(d);
                        }
                        filtered.push(clean);
                    }
                    if !filtered.is_empty() {
                        let mut ref_obj = json!({
                            "turn": prev_key,
                            "people": filtered,
                        });
                        if unshown_count > 0 {
                            ref_obj["unshown_count"] = json!(unshown_count);
                        }
                        name_digests = digests;
                        recent_people = Some(ref_obj);
                    }
                }
            }
            let mut item = json!({
                "turn": prev_key,
                "user": body["prompt"],
                "evidence": evidence,
            });
            if status == "interrupted" {
                item["outcome"] = json!({"status": status, "reason": body["reason"]});
            }
            if disclosed {
                item["reply"] = Value::Null;
                item["reply_withheld"] = json!("verifiable_references_only");
            } else if status == "done" {
                item["reply"] = body["answer"].clone();
            }
            item
        };
        bytes += entry.to_string().len();
        if bytes > 24576 {
            break;
        }
        history.push(entry);
    }
    history.reverse();
    let refs = match recent_people {
        Some(v) => v,
        None => json!({}),
    };
    Ok((history, refs, name_digests))
}

#[cfg(test)]
fn launch(db: &Connection, key: &str) -> Result<Value> {
    launch_round(db, key, None)
}

fn launch_round(db: &Connection, key: &str, expected_round: Option<u64>) -> Result<Value> {
    if !ready_round(db, key, expected_round)? {
        return conflict("personal_turn_waiting");
    }
    let mut turn = receipt(db, key)?;
    current(db, &turn)?;
    if progress::queue_expired(&turn["progress"]["wait"], now_ms()) {
        return conflict("personal_queue_timeout");
    }
    budget::acquire(db, field(&turn["to"], "identity")?)?;
    if db.execute("UPDATE personal_turns SET status='generating',body=json_set(body,'$.read_ms',?1,'$.starts',coalesce(body->>'starts',0)+1),updated_ms=?1 WHERE request_id=?2 AND status='queued'",
        params![now_ms(),key])?!=1{
        return conflict("personal_turn_inactive");
    }
    turn["starts"] = json!(turn["starts"].as_u64().unwrap_or(0) + 1);
    turn["status"] = json!("generating");
    if turn["model"]["origin"] == "secretary" {
        progress::launched(db, &mut turn)?;
        let (history, recent_references, name_digests) = secretary_history(db, &turn)?;
        if turn["starts"] == 1 {
            turn["prior_failure"] = requests::prior_failure(db, &turn, &history)?;
        }
        turn["history"] = json!(history);
        turn["recent_references"] = recent_references.clone();
        db.execute(
            "UPDATE personal_turns SET body=json_set(body,'$.recent_references',json(?1),'$.reference_name_digests',json(?2),'$.prior_failure',json(?4)) WHERE request_id=?3",
            params![
                recent_references.to_string(),
                json!(name_digests).to_string(),
                key,
                turn["prior_failure"].to_string()
            ],
        )?;
        turn["reference_name_digests"] = json!(name_digests);
        turn["open_matters"] = matters::summary_for_turn(db, &turn)?;
    } else {
        // Keep a bounded sequence of successful exchanges from this immutable
        // thread. Explicit local notes and unsubmitted drafts cannot enter it.
        let mut stmt = db.prepare("SELECT body FROM personal_turns WHERE identity=? AND seq<? AND status='done' ORDER BY seq DESC LIMIT 12")?;
        let mut rows = stmt.query(params![
            turn["to"]["identity"].as_str(),
            turn["seq"].as_i64()
        ])?;
        let mut history = Vec::new();
        let mut bytes = 0;
        while let Some(r) = rows.next()? {
            let body = stored_json(r.get(0)?)?;
            if body["model"]["fingerprint"] != turn["model"]["fingerprint"]
                || body["session"] != turn["session"]
            {
                break;
            }
            // An answer derived from a tool may contain facts that are no longer
            // authorized. Re-query the reference, never replay a private projection.
            if body["restricted"] == true {
                continue;
            }
            let pair = json!({"user":body["prompt"],"reply":body["answer"]});
            bytes += pair.to_string().len();
            if bytes > 24576 {
                break;
            }
            history.push(pair);
        }
        history.reverse();
        turn["history"] = json!(history);
        turn["recent_references"] = json!({});
    }
    let (turn_evidence, checked_scopes) = requests::turn_evidence(db, &turn)?;
    turn["turn_evidence"] = json!(turn_evidence);
    turn["checked_scopes"] = json!(checked_scopes);
    turn["earlier_answers"] = json!(requests::earlier_answers(db, &turn)?);
    turn["has_project_reference"] = json!(requests::references(db, &turn)?);
    Ok(turn)
}

fn finish(db: &Connection, req: &Value) -> Result<Value> {
    let key = field(req, "request_id")?;
    let turn = receipt(db, key)?;
    if req["action"] == "personal.interrupt" && turn["status"] == "waiting" {
        if turn["progress"]["wait"]["kind"] == "order" {
            return recovery::report(db, key, "cancelled");
        }
        let id = field(&turn, "waiting")?;
        let request = requests::get(db, id)?;
        if request["state"] == "executing" && request["effect"]["action"] == "consult_manager" {
            requests::decide(
                db,
                &json!({"action":"personal.decide","id":id,
                "revision":request["revision"],"decision":"cancel"}),
            )?;
            let mut stopped = receipt(db, key)?;
            stopped["stop_manager"] = json!(id);
            return Ok(stopped);
        }
    }
    if !matches!(turn["status"].as_str(), Some("queued" | "generating")) {
        return Ok(turn);
    }
    // Ignore stale or duplicate callbacks from an earlier launch attempt or round.
    if let Some(attempt) = req.get("attempt").and_then(Value::as_u64) {
        if turn["starts"].as_u64() != Some(attempt) || turn["status"] != "generating" {
            return Ok(turn);
        }
    } else if let Some(round) = req.get("round").and_then(Value::as_u64) {
        if turn["round"].as_u64().unwrap_or(0) != round || turn["status"] != "queued" {
            return Ok(turn);
        }
    }
    requests::native::close(db, key)?;
    let mut reason = req["reason"].clone();
    if req["action"] == "personal.interrupt" && turn["status"] == "generating" {
        // The reservation stays held until host teardown has completed.
        db.execute("UPDATE personal_turns SET body=json_set(body,'$.cancelling',json('true')) WHERE request_id=?",[key])?;
        return receipt(db, key);
    }
    if req["action"] == "personal.finish"
        && req["recovery"] == true
        && turn["cancelling"] != true
        && turn["progress"]["wait"]["kind"] == "order"
    {
        return orders::park(db, &turn);
    }
    if let Some(id) = turn["waiting"].as_str() {
        let pending:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests WHERE id=? AND state IN ('pending','deferred'))",[id],|r|r.get(0))?;
        if pending && turn["cancelling"] != true && current(db, &turn).is_ok() {
            db.execute(
                "UPDATE personal_turns SET status='waiting',updated_ms=? WHERE request_id=?",
                params![now_ms(), key],
            )?;
            let mut waiting = receipt(db, key)?;
            if req["action"] == "personal.finish"
                && requests::plans::manager::reserve(db, &waiting, id)?
            {
                // A one-shot instruction for the controller, never persisted in
                // the turn returned to a model or on a duplicate finish.
                waiting = receipt(db, key)?;
                waiting["manager_consultation"] = json!(id);
            }
            return Ok(waiting);
        }
        db.execute("UPDATE chat_requests SET state='cancelled' WHERE id=? AND state IN ('pending','deferred')",[id])?;
        reason = json!("inactive_chat_request");
    }
    if req["action"] == "personal.interrupt" || turn["cancelling"] == true {
        reason = json!("service_interrupted");
    } else if turn["loop_stop_reason"].is_string()
        && matches!(
            reason.as_str(),
            Some("service_interrupted" | "empty_service_reply") | None
        )
        && req["answer"].as_str().is_none_or(|s| s.trim().is_empty())
    {
        reason = turn["loop_stop_reason"].clone();
    } else if reason.is_null() {
        if let Err(e) = current(db, &turn) {
            reason = json!(e.code());
        } else if req["answer"].as_str().is_none_or(|s| s.trim().is_empty()) {
            reason = json!("empty_service_reply");
        }
    }
    if req["recovery"] == true
        && req["action"] == "personal.finish"
        && turn["status"] == "generating"
        && turn["progress"]["protocol"] == 1
        && turn["cancelling"] != true
        && turn["waiting"].is_null()
    {
        if let Some(code) = reason.as_str() {
            if let Some(done) = recovery::failed(db, &turn, code)? {
                return Ok(done);
            }
        }
    }
    let status = if reason.is_null() {
        "done"
    } else {
        "interrupted"
    };
    let answer = if status == "done" {
        req["answer"].as_str()
    } else {
        None
    };
    let references = if status == "done" && turn["model"]["origin"] == "secretary" {
        turn["observed_people"]
            .as_array()
            .filter(|v| !v.is_empty())
            .and_then(|observed| {
                answer.map(|text| json!({"people": align_displayed_people(observed, text)}))
            })
    } else {
        None
    };
    if let Some(refs) = references {
        db.execute(
            "UPDATE personal_turns SET status=?,body=json_remove(json_set(body,'$.answer',?,'$.reason',?,'$.references',json(?)),'$.observed_people','$.recent_references','$.reference_name_digests'),updated_ms=? WHERE request_id=?",
            params![status, answer, reason.as_str(), refs.to_string(), now_ms(), key],
        )?;
    } else {
        db.execute(
            "UPDATE personal_turns SET status=?,body=json_remove(json_set(body,'$.answer',?,'$.reason',?),'$.observed_people','$.recent_references','$.reference_name_digests'),updated_ms=? WHERE request_id=?",
            params![status, answer, reason.as_str(), now_ms(), key],
        )?;
    }
    receipt(db, key)
}

pub(super) fn handle(tx: &Transaction<'_>, req: &Value) -> Result<Value> {
    match field(req, "action")? {
        "personal.native.open" | "personal.native.expire" | "personal.native.sent" => {
            requests::native::handle(tx, req)
        }
        "personal.tool" => requests::tool(tx, req),
        "personal.pause" => recovery::plan_failed(tx, req),
        "personal.manager_receipt" => requests::plans::manager::receive(tx, req),
        "personal.request" => requests::inspect(tx, req),
        "personal.evidence" => requests::evidence(tx, req),
        "personal.decide" => {
            if req["decision"] == "cancel" {
                if let Some(result) = requests::plans::cancel_pending(tx, req)? {
                    return Ok(result);
                }
            }
            requests::decide(tx, req)
        }
        "personal.revoke" => requests::revoke(tx, req),
        "personal.contacts" => contacts(tx, req),
        "personal.profiles" => profile::options(tx, req),
        "personal.bind" => profile::bind(tx, req),
        "personal.budget" => budget::set(tx, req),
        "personal.seen" => seen(tx, req),
        "personal.list" => list(tx, req),
        "personal.send" => begin(tx, req),
        "personal.ready" => ready_round(
            tx,
            field(req, "request_id")?,
            req.get("round").and_then(Value::as_u64),
        )
        .map(Value::Bool),
        "personal.acquire" => {
            let key = field(req, "request_id")?;
            let expected = req.get("round").and_then(Value::as_u64);
            if ready_round(tx, key, expected)? {
                launch_round(tx, key, expected)
            } else {
                Ok(Value::Null)
            }
        }
        "personal.live" => {
            let turn = receipt(tx, field(req, "request_id")?)?;
            current(tx, &turn)?;
            if turn["status"] != "generating"
                || turn["cancelling"] == true
                || req.get("attempt").is_some_and(|a| turn["starts"] != *a)
            {
                return conflict("personal_turn_inactive");
            }
            let contact = peer(tx, &turn)?;
            let seat = if requests::turn_approved_own_secretary_switch(tx, &turn)? {
                let orig_seat = if turn["model"]["binding"].is_object() {
                    models::Binding::from_request(&turn["model"]["binding"])?.resolve(tx)?
                } else {
                    Seat {
                        harness: field(&turn["model"], "harness")?.to_owned(),
                        model: turn["model"]["model"].as_str().map(str::to_owned),
                        effort: turn["model"]["effort"].as_str().map(str::to_owned),
                        profile: None,
                        source_ref: None,
                    }
                };
                orig_seat.available(tx)?;
                orig_seat
            } else {
                profile::selected(tx, &contact.address)?.1
            };
            let mut launch = json!(seat);
            launch["appointment"] = json!({"person_id":contact.address.id,"identity":contact.address.identity,
                "fingerprint":turn["model"]["fingerprint"]});
            Ok(launch)
        }
        "personal.interrupt" => {
            models::check_fields(req, &["action", "request_id"])?;
            finish(tx, req)
        }
        "personal.activity" => progress::activity(tx, req),
        "personal.dispatch" => recovery::dispatch(tx, req),
        "personal.reconcile" => recovery::tick(tx, now_ms()),
        "personal.finish" => finish(tx, req),
        "personal.receipt" => {
            models::check_fields(req, &["action", "request_id"])?;
            let turn = receipt(tx, field(req, "request_id")?)?;
            peer(tx, &turn)?;
            Ok(turn)
        }
        _ => invalid("invalid_personal_request"),
    }
}

#[cfg(test)]
mod tests {
    mod governance;
    use super::*;
    mod action_matrix;
    mod briefing_tests;
    mod secretary_progress;

    fn store() -> Store {
        let mut db = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
        let empty = list(&db.db, &json!({})).unwrap();
        assert!(empty["model"].is_null());
        db.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
        db
    }

    // Exercise the opt-in scoped-review policy and pre-upgrade resumption.
    fn reviewed_begin(db: &Connection, req: &Value) -> Result<Value> {
        begin_with_read_policy(db, req, false)
    }

    fn message(db: &Connection, id: &str) -> Value {
        let page = list(db, &json!({})).unwrap();
        json!({"action":"personal.send","text":"first","request_id":id,
            "to":page["peer"]["address"],"fingerprint":page["model"]["fingerprint"]})
    }

    fn set_turn_limit(store: &mut Store, id: &str, limit: Value) -> Value {
        let page = list(&store.db, &json!({})).unwrap();
        let request = json!({"action":"personal.budget","request_id":id,"to":page["peer"]["address"],
            "expected":page["budget"],"turns":limit});
        store.secretary(&request).unwrap();
        request
    }

    #[test]
    fn chat_budget_is_durable_and_counts_each_actual_start_at_most_once() {
        let mut s = store();
        let limit = set_turn_limit(&mut s, "limit", json!(1));
        let req = message(&s.db, "first");
        let first = begin(&s.db, &req).unwrap();
        assert_eq!(begin(&s.db, &req).unwrap()["replay"], true);
        let budget = || list(&s.db, &json!({})).unwrap()["budget"].clone();
        assert_eq!(budget()["remaining"], 0);
        assert_eq!(budget()["started"], 0);
        assert_eq!(
            begin(&s.db, &message(&s.db, "another")).unwrap_err().code(),
            "chat_budget_exhausted"
        );
        finish(
            &s.db,
            &json!({"action":"personal.interrupt","request_id":"first"}),
        )
        .unwrap();
        assert_eq!(budget()["remaining"], 1);
        let second = message(&s.db, "second");
        begin(&s.db, &second).unwrap();
        launch(&s.db, "second").unwrap();
        assert!(launch(&s.db, "second").is_err());
        assert_eq!(budget()["started"], 1);
        recover(&s.db).unwrap();
        assert_eq!(budget()["remaining"], 0);
        assert_eq!(receipt(&s.db, "second").unwrap()["status"], "interrupted");
        requests::revoke(
            &s.db,
            &json!({"action":"personal.revoke","session":first["session"],"to":first["to"]}),
        )
        .unwrap();
        s.secretary(&limit).unwrap();
        assert_eq!(
            begin(&s.db, &message(&s.db, "after")).unwrap_err().code(),
            "chat_budget_exhausted"
        );
        let mut stale = limit.clone();
        stale["request_id"] = json!("another");
        assert!(s.secretary(&stale).is_err());
        stale["request_id"] = limit["request_id"].clone();
        stale["turns"] = json!(20);
        assert!(s.secretary(&stale).is_err());
        people::insert(&s.db, "8141", "Alex").unwrap();
        let page = list(
            &s.db,
            &json!({"to":address::person(&s.db,"8141").unwrap().address}),
        )
        .unwrap();
        assert!(page["budget"]["turns"].is_null());
        set_turn_limit(&mut s, "reset", Value::Null);
        assert!(begin(&s.db, &message(&s.db, "after")).is_ok());
    }

    #[test]
    fn chat_budget_holds_the_original_read_without_granting_or_losing_it() {
        let mut s = store();
        team(&mut s, "delta");
        set_turn_limit(&mut s, "one", json!(1));
        let waiting = tool_request(
            &s.db,
            "lookup-budget",
            "chat_lookup",
            &json!({"view":"progress","project":"delta"}),
        );
        let req = json!({"action":"personal.decide","id":waiting["request"],"revision":1,"decision":"session"});
        assert_eq!(
            requests::decide(&s.db, &req).unwrap_err().code(),
            "chat_budget_exhausted"
        );
        let page = list(&s.db, &json!({})).unwrap();
        assert_eq!(page["pending"][0]["id"], waiting["request"]);
        assert_eq!(page["pending"][0]["state"], "pending");
        assert!(page["pending"][0]["decision"].is_null());
        set_turn_limit(&mut s, "another", json!(1));
        let resumed = requests::decide(&s.db, &req).unwrap();
        assert_eq!(resumed["state"], "allowed_session");
        assert_eq!(requests::decide(&s.db, &req).unwrap()["replay"], true);
        launch(&s.db, "lookup-budget").unwrap();
        let budget = &list(&s.db, &json!({})).unwrap()["budget"];
        assert_eq!(budget["remaining"], 0);
        assert_eq!(budget["started"], 1);
    }

    #[test]
    fn chat_budget_keeps_a_business_receipt_without_an_unfunded_followup() {
        let mut s = store();
        set_turn_limit(&mut s, "one", json!(1));
        people::insert(&s.db, "8141", "Alex").unwrap();
        director::replace_appointment(&s.db, Some("8141"), &json!({"level":1})).unwrap();
        let r = tool_request(
            &s.db,
            "last",
            "chat_assignment",
            &json!({"action":"dismiss"}),
        );
        let id = &r["request"];
        s.secretary(&json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"}))
            .unwrap();
        let run = json!({"action":"personal.perform","id":id,"resume":true});
        let done = s.secretary(&run).unwrap().value;
        assert_eq!(done["state"], "done");
        assert_eq!(done["resume_skipped"], "chat_budget_exhausted");
        assert!(done["resume"].is_null());
        assert_eq!(s.secretary(&run).unwrap().value, done);
        let turn = receipt(&s.db, "last").unwrap();
        assert_eq!(turn["business"], done);
        assert_eq!(turn["status"], "done");
    }

    #[test]
    fn personal_evidence_is_read_only_and_scoped_to_the_original_recipient_and_call() {
        let mut s = store();
        team(&mut s, "delta");
        people::insert(&s.db, "8141", "ReceiptFixture8141").unwrap();
        let actor = json!(address::person(&s.db, "8141").unwrap().address);
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "delta").unwrap().unwrap();
            let v = Board::load(&tx, &p).unwrap().version;
            Store::work_tx(
                &tx,
                "delta",
                "0",
                &json!({"action":"create","version":v,"request_id":"e-task","outcome":"ReceiptFixtureTask","scope":"s","acceptance":"a"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let pending = tool_request(
            &s.db,
            "proof",
            "chat_lookup",
            &json!({"view":"progress","project":"delta"}),
        );
        let page = list(&s.db, &json!({})).unwrap();
        let turn = &page["items"][0];
        let query = json!({"action":"personal.evidence","request_id":"proof","to":turn["to"],"call_id":turn["calls"][0]["call_id"]});
        let before = s.secretary(&query).unwrap().value;
        assert_eq!(before["request"]["state"], "pending");
        assert!(before["result"].is_null() && !before.to_string().contains("ReceiptFixtureTask"));
        let decision = json!({"id":pending["request"],"revision":1,"decision":"once"});
        requests::decide(&s.db, &decision).unwrap();
        launch(&s.db, "proof").unwrap();
        finish(&s.db, &json!({"request_id":"proof","answer":"One record"})).unwrap();
        let proof = s.secretary(&query).unwrap().value;
        assert_eq!(proof["request"]["state"], "allowed_once");
        assert_eq!(proof["result"]["state"], "verified");
        assert!(proof["result"].to_string().contains("ReceiptFixtureTask"));
        assert!(proof["request"].get("host_session").is_none());
        assert!(proof["request"].get("scope").is_none());
        let mut wrong = query.clone();
        wrong["to"] = actor;
        assert!(s.secretary(&wrong).is_err());
        wrong = query.clone();
        wrong["call_id"] = json!("other");
        assert!(s.secretary(&wrong).is_err());
        let other = tool_request(
            &s.db,
            "refusal",
            "chat_lookup",
            &json!({"view":"progress","project":"delta"}),
        );
        requests::decide(
            &s.db,
            &json!({"id":other["request"],"revision":1,"decision":"deny"}),
        )
        .unwrap();
        wrong = query.clone();
        wrong["request_id"] = json!("refusal");
        assert!(s.secretary(&wrong).is_err());
        wrong["call_id"] = receipt(&s.db, "refusal").unwrap()["calls"][0]["call_id"].clone();
        let denied = s.secretary(&wrong).unwrap().value;
        assert_eq!(denied["request"]["state"], "denied");
        assert!(!denied.to_string().contains("ReceiptFixtureTask"));
        requests::revoke(
            &s.db,
            &json!({"action":"personal.revoke","session":turn["session"],"to":turn["to"]}),
        )
        .unwrap();
        let old = list(&s.db, &json!({})).unwrap();
        assert_eq!(s.secretary(&query).unwrap().value, proof);
        assert_eq!(list(&s.db, &json!({})).unwrap(), old);
    }

    #[test]
    fn personal_evidence_separates_a_status_check_from_the_original_plan() {
        let mut s = store();
        people::insert(&s.db, "8141", "Fixture8141").unwrap();
        director::replace_appointment(&s.db, Some("8141"), &json!({"level":1})).unwrap();
        let plan = tool_request(
            &s.db,
            "proposal",
            "chat_assignment",
            &json!({"action":"dismiss"}),
        );
        let id = &plan["request"];
        s.secretary(&json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"}))
            .unwrap();
        let run = json!({"action":"personal.perform","id":id});
        let done = s.secretary(&run).unwrap().value;
        let original = receipt(&s.db, "proposal").unwrap();
        let query = json!({"action":"personal.evidence","request_id":"proposal","to":original["to"],"call_id":plan["call_id"]});
        let evidence = s.secretary(&query).unwrap().value;
        assert_eq!(evidence["request"]["state"], "done");
        assert_eq!(evidence["request"]["receipt"], done);
        assert_eq!(evidence["request"]["kind"], "plan");
        assert!(evidence["request"]["effect"].is_object());
        let check = tool_request(
            &s.db,
            "status",
            "chat_follow",
            &json!({"action":"status","request":id}),
        );
        finish(&s.db, &json!({"request_id":"status","answer":"Done"})).unwrap();
        let followup = json!({"action":"personal.evidence","request_id":"status","to":original["to"],"call_id":check["call_id"]});
        let report = s.secretary(&followup).unwrap().value;
        assert_eq!(report["result"], check);
        assert!(report["request"].is_null());
        assert_eq!(s.secretary(&query).unwrap().value, evidence);
    }

    #[test]
    fn personal_evidence_does_not_reopen_or_redispatch_a_host_question() {
        let mut s = store();
        let db = &s.db;
        let msg = message(db, "native-history");
        begin(db, &msg).unwrap();
        let turn = launch(db, "native-history").unwrap();
        let id = mint_random_hex(16).unwrap();
        let request = json!({"action":"personal.native.open","request_id":"native-history","id":id,"actor":secretary_id(db).unwrap(),
            "harness":"pi","host_session":"original-private-session","details":{"origin":"not-an-operator-handle","call":"two","ttl_ms":60000,
            "prompt":{"kind":"question","question":"How many?","choices":["One","Two"]}}});
        requests::native::handle(db, &request).unwrap();
        let reply = json!({"id":id,"revision":1,"decision":"answer","choices":[2]});
        requests::decide(db, &reply).unwrap();
        requests::native::handle(db,&json!({"action":"personal.native.sent","id":id,"sent":true,"host_session":"original-private-session"})).unwrap();
        finish(db, &json!({"request_id":"native-history","answer":"Two"})).unwrap();
        let query = json!({"action":"personal.evidence","to":turn["to"],"request_id":"native-history","call_id":id});
        let view = s.secretary(&query).unwrap().value;
        assert_eq!(view["request"]["state"], "answered");
        assert_eq!(view["request"]["decision"], reply);
        assert_eq!(view["request"]["choices"][1], "Two");
        assert!(!view.to_string().contains("original-private-session"));
        assert!(!view.to_string().contains("not-an-operator-handle"));
        assert!(view.get("native_dispatch").is_none());
        assert_eq!(list(&s.db, &json!({})).unwrap()["pending"], json!([]));
    }

    #[test]
    fn profiles_are_explicit_revisioned_and_bound_to_one_identity() {
        let store = store();
        let db = &store.db;
        for (id, model) in [("local", "fixture/chat"), ("work", "fixture/costly")] {
            models::write_model(db,&json!({"action":"create","request_id":id,"profile_id":id,"name":id,"version":models::version(db).unwrap(),"harness":"pi","model":model})).unwrap();
        }
        people::insert(db, "8131", "Alex").unwrap();
        people::insert(db, "8132", "Alex").unwrap();
        let alice = json!(address::person(db, "8131").unwrap().address);
        let bob = json!(address::person(db, "8132").unwrap().address);
        let query = json!({"to":alice});
        assert_eq!(
            list(db, &query).unwrap()["unavailable"],
            "chat_profile_not_configured"
        );
        let org = json!({"action":"personal.bind","request_id":"org","scope":"default","version":0,"binding":{"profile_id":"local","revision":1}});
        let applied = profile::bind(db, &org).unwrap();
        assert_eq!(profile::bind(db, &org).unwrap(), applied);
        let mut other = org.clone();
        other["binding"]["profile_id"] = json!("work");
        assert_eq!(
            profile::bind(db, &other).unwrap_err().code(),
            "request_id_conflict"
        );
        other["request_id"] = json!("other");
        assert_eq!(
            profile::bind(db, &other).unwrap_err().code(),
            "chat_profile_changed"
        );
        let default = list(db, &query).unwrap();
        assert_eq!(default["model"]["model"], "fixture/chat");
        assert_eq!(
            list(db, &json!({})).unwrap()["model"]["origin"],
            "secretary"
        );
        let mut req = message(db, "hello");
        req["to"] = alice.clone();
        req["fingerprint"] = default["model"]["fingerprint"].clone();
        begin(db, &req).unwrap();
        other["scope"] = json!("person");
        other["to"] = alice.clone();
        profile::bind(db, &other).unwrap();
        assert_eq!(
            launch(db, "hello").unwrap_err().code(),
            "personal_model_changed"
        );
        finish(
            db,
            &json!({"request_id":"hello","reason":"personal_model_changed"}),
        )
        .unwrap();
        let own = list(db, &query).unwrap();
        assert_eq!(own["model"]["model"], "fixture/costly");
        assert_eq!(
            list(db, &json!({"to":bob})).unwrap()["model"]["model"],
            "fixture/chat"
        );
        let directory = contacts(db, &json!({})).unwrap();
        assert_eq!(directory["contacts"][0]["address"]["role"], "secretary");
        assert_eq!(directory["contacts"].as_array().unwrap().len(), 3);
        let visible = seen(db, &json!({"to":alice,"through":own["items"][0]["seq"]})).unwrap();
        assert_eq!(visible["seen"], 1);
        db.execute("DELETE FROM person_profiles WHERE agent='8131'", [])
            .unwrap();
        people::insert(db, "8131", "Alex").unwrap();
        assert!(list(db, &query).is_err());
        let fresh = list(
            db,
            &json!({"to":address::person(db,"8131").unwrap().address}),
        )
        .unwrap();
        assert_eq!(fresh["model"]["origin"], "default");
        assert_eq!(fresh["items"], json!([]));
    }

    fn tool_request(db: &Connection, key: &str, op: &str, args: &Value) -> Value {
        begin_with_read_policy(db, &message(db, key), op != "chat_lookup").unwrap();
        launch(db, key).unwrap();
        let req = json!({"action":"personal.tool","request_id":key,"actor":secretary_id(db).unwrap(),"tool":op,"args":args});
        let mut forged = req.clone();
        forged["actor"] = json!("0");
        assert!(requests::tool(db, &forged).is_err());
        let pending = requests::tool(db, &req).unwrap();
        if pending["state"] == "waiting" {
            assert!(requests::tool(db, &req).is_err());
            let stopped = finish(
                db,
                &json!({"request_id":key,"reason":"service_interrupted"}),
            )
            .unwrap();
            assert_eq!(stopped["status"], "waiting");
        }
        pending
    }

    fn team(store: &mut Store, project: &str) {
        store
            .execute_control(ControlCommand::CreateProject {
                name: project.into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        for id in ["8381", "8382"] {
            store
                .execute_control(ControlCommand::SpawnAgent {
                    id: id.into(),
                    name: id.into(),
                    token_hash: sha256_hex(id),
                    credentials_path: "/unused".into(),
                })
                .unwrap();
        }
        let tx = store.db.transaction().unwrap();
        for mut r in [
            json!({"action":"enable"}),
            json!({"action":"join","agent":"8381","harness":"codex"}),
            json!({"action":"join","agent":"8382","harness":"codex"}),
            json!({"action":"leader","agent":"8381"}),
        ] {
            let p = Store::query_project(&tx, project).unwrap().unwrap();
            r["version"] = json!(Board::load(&tx, &p).unwrap().version);
            r["request_id"] = json!(mint_random_hex(8).unwrap());
            Store::work_tx(&tx, project, "0", &r, None).unwrap();
        }
        tx.commit().unwrap();
    }

    #[test]
    fn inquiry_needs_a_current_read_and_cannot_spend_the_standing_mail_budget() {
        for immediate in [false, true] {
            let mut store = store();
            team(&mut store, "delta");
            let uid = knowledge::uid(&store.db, "delta").unwrap();
            let v = store.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
            store.secretary(&json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true})).unwrap();
            let from = address::role(&store.db, "0", "secretary", None)
                .unwrap()
                .address;
            let to = address::person(&store.db, "8381").unwrap().address;
            let pre = store
                .direct_messages(
                    "0",
                    &json!({"action":"policy.preview","to":to,"from":from,"project":"delta"}),
                )
                .unwrap()
                .value;
            store.direct_messages("0",&json!({"action":"policy.set","scope":pre["scope"],"version":pre["version"],
                "to":to,"from":from,"project":"delta","budget":1,"seconds":300,"request_id":"mail-policy"})).unwrap();
            let db = &store.db;
            let key = "investigate";
            reviewed_begin(db, &message(db, key)).unwrap();
            launch(db, key).unwrap();
            let ask = json!({"request_id":key,"actor":from.id,"tool":"chat_inquiry",
                "args":{"project":"delta","question":"What happened?","immediate":immediate}});
            assert_eq!(
                requests::tool(db, &ask).unwrap()["reason"],
                "verify_attention_or_progress_first"
            );
            let lookup = requests::tool(
                db,
                &json!({"request_id":key,"actor":from.id,"tool":"chat_lookup",
                "args":{"project":"delta","view":"attention"}}),
            )
            .unwrap();
            finish(
                db,
                &json!({"request_id":key,"reason":"service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                db,
                &json!({"id":lookup["request"],"revision":1,"decision":"once"}),
            )
            .unwrap();
            launch(db, key).unwrap();
            let question = requests::tool(db, &ask).unwrap();
            finish(
                db,
                &json!({"request_id":key,"reason":"service_interrupted"}),
            )
            .unwrap();
            let id = &question["request"];
            assert!(id.is_string(), "{question}");
            store
                .secretary(
                    &json!({"action":"personal.decide","id":id,"revision":2,"decision":"approve"}),
                )
                .unwrap();
            let perform = json!({"action":"personal.perform","id":id});
            let sent = store.secretary(&perform).unwrap().value;
            assert_eq!(store.secretary(&perform).unwrap().value, sent);
            let db = &store.db;
            assert_eq!(
                db.query_row("SELECT count(*) FROM direct_envelopes", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
            let run = direct::dialogue::next(db, None).unwrap();
            assert_eq!(run.is_object(), immediate);
            if immediate {
                let run = field(&run, "run").unwrap();
                assert!(direct::dialogue::active(db, run).unwrap().is_some());
                db.execute("UPDATE chat_inquiries SET deadline=0", [])
                    .unwrap();
                assert!(direct::dialogue::active(db, run).unwrap().is_none());
                direct::dialogue::interrupt(db).unwrap();
                assert!(direct::dialogue::next(db, None).unwrap().is_null());
            }
            assert_eq!(
                db.query_row("SELECT budget FROM direct_permissions", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        }
    }

    #[test]
    fn meeting_preview_rolls_back_and_cannot_answer_the_revised_question() {
        let mut store = store();
        team(&mut store, "delta");
        let p = Store::query_project(&store.db, "delta").unwrap().unwrap();
        let uid = knowledge::uid(&store.db, "delta").unwrap();
        let work = |store: &mut Store, mut r: Value| {
            let tx = store.db.transaction().unwrap();
            r["request_id"] = json!(mint_random_hex(16).unwrap());
            r["version"] = json!(Board::load(&tx, &p).unwrap().version);
            r["expected_instance"] = json!(uid);
            let answer = Store::work_tx(&tx, "delta", "0", &r, None).unwrap().value;
            tx.commit().unwrap();
            answer
        };
        let goal = work(
            &mut store,
            json!({"action":"create","scope":"client","acceptance":"two trials","outcome":"Choose cache policy"}),
        );
        let mut spec = json!({"action":"meeting.preview","topic":"Cache","goal":goal["id"],"impact":"Response time","question":"Days?","options":["One","Two"]});
        let pre = work(&mut store, spec.clone());
        spec["preview"] = pre["preview"].clone();
        spec["action"] = json!("meeting.open");
        let a = work(&mut store, spec);
        let read = |db: &Connection| meetings::chat::active_questions(db, &uid).unwrap();
        let events = |db: &Connection| {
            db.query_row("SELECT count(*) FROM meeting_events", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        let before = (read(&store.db), events(&store.db));
        let request = tool_request(
            &store.db,
            "answer",
            "chat_meeting",
            &json!({"project":"delta","action":"decide","choice":1}),
        );
        assert_eq!(request["state"], "waiting");
        assert_eq!((read(&store.db), events(&store.db)), before);
        let id = &request["request"];
        let approved =
            json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"});
        store.secretary(&approved).unwrap();
        work(
            &mut store,
            json!({"action":"meeting.amend","meeting_id":a["meeting_id"],"question_id":a["question"]["question_id"],"revision":1,
            "question":"Scope?","impact":"Visibility","options":["Local","Shared"]}),
        );
        let changed = (read(&store.db), events(&store.db));
        assert_eq!(changed.0[0]["question"]["revision"], 2);
        let run = json!({"action":"personal.perform","id":id});
        let stale = store.secretary(&run).unwrap().value;
        assert_eq!(stale["state"], "replaced");
        assert!(store.secretary(&run).is_err());
        assert_eq!((read(&store.db), events(&store.db)), changed);
        let next = store
            .secretary(&json!({"action":"personal.request","id":stale["replacement"]}))
            .unwrap()
            .value;
        assert_eq!(next["effect"]["review"]["selection"], "Local");
        assert_eq!(next["previous_effect"]["review"]["selection"], "One");
    }

    #[test]
    fn goal_and_single_grant_commit_or_roll_back_together() {
        let mut store = store();
        team(&mut store, "delta");
        let args = json!({"project":"delta","action":"create","dispatch":"run","outcome":"Check form",
            "scope":"login","acceptance":"no regressions","verification":"repeat the old input","max_calls":2});
        let r = tool_request(&store.db, "register", "chat_goal", &args);
        let p = Store::query_project(&store.db, "delta").unwrap().unwrap();
        let run = json!({"action":"personal.perform","id":r["request"]});
        assert!(store.secretary(&run).is_err());
        let decision =
            json!({"action":"personal.decide","id":r["request"],"revision":1,"decision":"approve"});
        assert_eq!(
            store.secretary(&decision).unwrap().value["state"],
            "executing"
        );
        store
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER reject_grant BEFORE INSERT ON goal_grants
            BEGIN SELECT RAISE(ABORT,'grant_unavailable'); END;",
            )
            .unwrap();
        let failure = store.secretary(&run).err().unwrap();
        assert!(
            failure.to_string().contains("grant_unavailable"),
            "{failure}"
        );
        assert!(Board::load(&store.db, &p).unwrap().orders.is_empty());
        store.db.execute_batch("DROP TRIGGER reject_grant").unwrap();
        let done = store.secretary(&run).unwrap().value;
        assert_eq!(done["result"]["remaining"], 2);
        assert_eq!(store.secretary(&run).unwrap().value, done);
        let b = Board::load(&store.db, &p).unwrap();
        assert_eq!(b.orders.len(), 1);
        assert!(b.orders[0].write_paths.is_empty() && !b.automatic);
        assert_eq!(done["result"]["goal"], b.orders[0].id);
    }

    #[test]
    fn goal_scope_is_resolved_before_advice_and_the_title_is_not_a_selector() {
        let mut s = store();
        team(&mut s, "delta");
        s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
        people::insert(&s.db, "8921", "Alex").unwrap();
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        director::replace_appointment(
            &s.db,
            Some("8921"),
            &json!({
                "level":2,"projects":{"delta":uid},"expires_ms":now_ms()+60000
            }),
        )
        .unwrap();
        let start = |key: &str, text: &str| {
            let mut msg = message(&s.db, key);
            msg["text"] = json!(text);
            begin(&s.db, &msg).unwrap();
            launch(&s.db, key).unwrap()
        };
        let tool = |key: &str, tool: &str, args: &Value| {
            requests::tool(
                &s.db,
                &json!({"actor":secretary_id(&s.db).unwrap(),"tool":tool,
                "request_id":key,"args":args,"platform":{"installed":["pi"]}}),
            )
        };
        start("first", "让 delta 里的助手随时知道今天是哪天");
        let mut a =
            json!({"action":"create","project":"delta","dispatch":"queue","goal":"日期与时区"});
        // Scope and verification are the Leader's work. Omitting paths
        // leaves the task in planning and never authorizes wider writes.
        a["work_kind"] = json!("read_only");
        a["write_paths"] = json!(["src"]);
        assert_eq!(
            tool("first", "chat_goal", &a).unwrap()["reason"],
            "read_only_goal_has_writes"
        );
        a["work_kind"] = json!("change");
        a.as_object_mut().unwrap().remove("write_paths");
        let mut bad_run = a.clone();
        bad_run["dispatch"] = json!("run");
        bad_run["max_calls"] = json!(0);
        assert_eq!(
            tool("first", "chat_goal", &bad_run).unwrap_err().code(),
            "invalid_grant_budget"
        );
        a["unexpected"] = json!(true);
        assert_eq!(
            tool("first", "chat_goal", &a).unwrap_err().code(),
            "invalid_goal_fields"
        );
        a.as_object_mut().unwrap().remove("unexpected");
        assert!(list(&s.db, &json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .is_empty());
        let ask = tool("first", "chat_goal", &a).unwrap();
        let id = &ask["request"];
        let done = finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":"first","attempt":1}),
        )
        .unwrap();
        assert_eq!(done["manager_consultation"], *id);
        requests::plans::pause(&s.db, &json!({"id":id,"reason":"invalid_model_setting"})).unwrap();
        let turn = start("second", "¿Qué ocurrió con lo de antes?");
        assert_eq!(
            turn["prior_failure"]["detail"],
            "legacy_create_goal_title_rejected"
        );
        assert_eq!(turn["prior_failure"]["project_action_executed"], false);
        for (name, args) in [
            (
                "chat_model_config",
                json!({"action":"service_set","service_role":"manager"}),
            ),
            ("chat_goal", a.clone()),
            ("chat_follow", json!({"action":"dismiss","request":id})),
        ] {
            assert_eq!(
                tool("second", name, &args).unwrap()["blocked_by_intent"],
                true
            );
        }
        assert!(tool(
            "second",
            "chat_follow",
            &json!({"action":"status","request":id})
        )
        .is_ok());
        assert!(director::appointment(&s.db).unwrap()["policy"]["advice_used"].is_null());
        assert!(list(&s.db, &json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .is_empty());
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        assert!(Board::load(&s.db, &p).unwrap().orders.is_empty());
    }

    #[test]
    fn manager_advice_reserves_once_without_authorizing_the_project() {
        let mut s = store();
        team(&mut s, "delta");
        s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
        people::insert(&s.db, "8921", "Alex").unwrap();
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        director::replace_appointment(
            &s.db,
            Some("8921"),
            &json!({
                "level":2,"projects":{"delta":uid},"expires_ms":now_ms()+60000
            }),
        )
        .unwrap();
        let request = |db: &Connection, key: &str, read: bool| {
            let mut input = message(db, key);
            input["text"] = if read {
                json!("先查一下这个项目进度，安排导出任务。")
            } else {
                json!("给 delta 安排报表导出，参考 /private/input.csv")
            };
            reviewed_begin(db, &input).unwrap();
            let turn = launch(db, key).unwrap();
            if read {
                let lookup = requests::tool(
                    db,
                    &json!({"request_id":key,"actor":secretary_id(db).unwrap(),
                    "tool":"chat_lookup","args":{"project":"delta","view":"progress"}}),
                )
                .unwrap();
                finish(
                    db,
                    &json!({"request_id":key,"attempt":1,"reason":"service_interrupted"}),
                )
                .unwrap();
                let read = requests::decide(
                    db,
                    &json!({"id":lookup["request"],"revision":1,"decision":"once"}),
                )
                .unwrap();
                assert_eq!(read["state"], "allowed_once");
                launch_round(db, key, Some(1)).unwrap();
            }
            let mut args = json!({"action":"create","project":"delta","dispatch":"register"});
            if key == "beta" {
                assert_eq!(turn["prior_failure"]["manager_sent"], true);
                args["after_failure"] = json!("retry");
            }
            let ask = requests::tool(
                db,
                &json!({
                    "action":"personal.tool","actor":secretary_id(db).unwrap(),"tool":"chat_goal",
                    "request_id":key,"args":args,
                    "platform":{"installed":["pi"]}
                }),
            )
            .unwrap();
            if key == "beta" {
                assert_eq!(ask["state"], "unavailable", "{ask}");
                assert_eq!(ask["reason"], "existing_manager_dispatch");
                assert_eq!(ask["dispatch_state"], "unknown");
            } else {
                assert_eq!(ask["state"], "waiting", "{ask}");
            }
            let done = json!({"action":"personal.finish","request_id":key,"attempt":if read {2} else {1},"reason":"service_interrupted"});
            let r = finish(db, &done).unwrap();
            assert!(finish(db, &done).unwrap()["manager_consultation"].is_null());
            (ask["request"].clone(), r)
        };
        let (read_id, read_turn) = request(&s.db, "lookup", true);
        assert_eq!(read_turn["manager_consultation"], read_id);
        let page = list(&s.db, &json!({})).unwrap();
        assert_eq!(page["items"][0]["manager_consulting"], true);
        assert_eq!(page["pending"][0]["state"], "executing");
        let stopped = finish(
            &s.db,
            &json!({"action":"personal.interrupt","request_id":"lookup"}),
        )
        .unwrap();
        assert_eq!(stopped["stop_manager"], read_id);
        assert!(s
            .secretary(&json!({"action":"personal.perform","id":read_id}))
            .is_err());
        let (id, first) = request(&s.db, "alpha", false);
        assert_eq!(first["manager_consultation"], id);
        assert!(director::appointment(&s.db).unwrap()["policy"]["advice_used"].is_null());
        let run = json!({"action":"personal.perform","id":id,"platform":{"installed":["pi"]}});
        let job = s.secretary(&run).unwrap().value;
        assert!(job["manager_job"].is_object(), "{job}");
        assert!(!job.to_string().contains("/private/"));
        assert!(s.secretary(&run).unwrap().value["manager_job"].is_null());
        assert!(director::appointment(&s.db).unwrap()["policy"]["advice_used"].is_null());
        let check = json!({"action":"personal.perform","id":id,"platform":{"installed":["pi"]},"phase":"manager_check"});
        assert_eq!(s.secretary(&check).unwrap().value["valid"], true);
        assert!(s.secretary(&check).is_err());
        assert!(director::appointment(&s.db).unwrap()["policy"]
            .get("advice_used")
            .is_none());
        recover(&s.db).unwrap();
        assert_eq!(receipt(&s.db, "alpha").unwrap()["status"], "interrupted");
        assert!(s.secretary(&run).is_err());
        let (prior, next) = request(&s.db, "beta", false);
        assert_eq!(prior, id);
        assert!(next["manager_consultation"].is_null());
        let page = list(&s.db, &json!({})).unwrap();
        assert!(page["pending"].as_array().unwrap().is_empty());
        let sent: i64 =
            s.db.query_row(
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='unknown'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sent, 1);
    }

    #[test]
    fn manager_review_cannot_be_used_to_dismiss_a_replacement() {
        let mut store = store();
        let db = &store.db;
        for id in ["8921", "8922"] {
            people::insert(db, id, "Alex").unwrap();
        }
        director::replace_appointment(db, Some("8921"), &json!({"level":1})).unwrap();
        let r = tool_request(
            db,
            "dismiss",
            "chat_assignment",
            &json!({"action":"dismiss"}),
        );
        assert_eq!(r["state"], "waiting");
        let id = &r["request"];
        let decision =
            json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"});
        let execute = json!({"action":"personal.perform","id":id});
        director::replace_appointment(db, Some("8922"), &json!({"level":1})).unwrap();
        store.secretary(&decision).unwrap();
        let replaced = store.secretary(&execute).unwrap().value;
        assert_eq!(replaced["state"], "replaced");
        assert!(store.secretary(&execute).is_err());
        assert_eq!(director::appointment(&store.db).unwrap()["agent"], "8922");
        let new_id = &replaced["replacement"];
        let next = store
            .secretary(&json!({"action":"personal.request","id":new_id}))
            .unwrap()
            .value;
        assert_eq!(next["previous_effect"]["current"]["id"], "8921");
        assert_eq!(next["effect"]["current"]["id"], "8922");
        assert_eq!(next["revision"], 2);
    }

    #[test]
    fn mixed_staffing_preserves_the_new_leader_and_rejects_implicit_substitution() {
        let mut store = store();
        store
            .execute_control(ControlCommand::CreateProject {
                name: "portal".into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        for id in ["8301", "8302", "8303"] {
            store
                .execute_control(ControlCommand::SpawnAgent {
                    id: id.into(),
                    name: id.into(),
                    token_hash: sha256_hex(id),
                    credentials_path: "/unused".into(),
                })
                .unwrap();
        }
        {
            let tx = store.db.transaction().unwrap();
            let p = Store::query_project(&tx, "portal").unwrap().unwrap();
            let r = json!({"action":"enable","version":Board::load(&tx,&p).unwrap().version,"request_id":"setup"});
            Store::work_tx(&tx, "portal", "0", &r, None).unwrap();
            tx.commit().unwrap();
        }
        let db = &store.db;
        models::write_model(
            db,
            &json!({"action":"create","request_id":"sample","profile_id":"sample","name":"sample",
            "version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"}),
        )
        .unwrap();
        let key = "mixed";
        begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        let mut tool = json!({"action":"personal.tool","request_id":key,"actor":secretary_id(db).unwrap(),
            "platform":{"installed":["pi"],"sources":[]},"tool":"chat_staffing",
            "args":{"mode":"mixed","harness":"pi","count":3,"people":["8301"],"leader":"first_hire","project":"portal","positions":["test"]}});
        assert!(requests::tool(db, &tool).is_err());
        tool["args"]["positions"] = json!(["test", "lead", "developer"]);
        let r = requests::tool(db, &tool).unwrap();
        let plan =
            requests::inspect(db, &json!({"action":"personal.request","id":r["request"]})).unwrap();
        let e = &plan["effect"];
        assert_eq!(e["create"], 2);
        assert_eq!(e["transfer"], 1);
        assert_eq!(e["people"][0]["id"], "8301");
        assert_eq!(e["people"][0]["role"], "member");
        assert_eq!(e["people"][1]["role"], "leader");
        assert_eq!(e["target"]["leader"], e["people"][1]["id"]);
        assert_eq!(e["people"][2]["position"], "developer");
        assert!(e["people"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["id"] != "8302" && v["id"] != "8303"));
    }

    #[test]
    fn approved_batch_survives_a_lost_response_and_never_reissues_an_identity() {
        let mut store = store();
        let db = &store.db;
        models::write_model(
            db,
            &json!({"action":"create","request_id":"sample","profile_id":"sample","name":"sample",
            "version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"}),
        )
        .unwrap();
        let platform = json!({"installed":["pi"],"sources":[]});
        begin(db, &message(db, "first-batch")).unwrap();
        launch(db, "first-batch").unwrap();
        let mut tool = json!({"action":"personal.tool","request_id":"first-batch","actor":secretary_id(db).unwrap(),
          "platform":platform,"tool":"chat_staffing","args":{"mode":"hire","harness":"pi","count":18,"approve":true}});
        assert!(requests::tool(db, &tool).is_err());
        tool["args"].as_object_mut().unwrap().remove("approve");
        let r = requests::tool(db, &tool).unwrap();
        assert_eq!(r["state"], "waiting");
        assert!(r.get("effect").is_none());
        finish(
            db,
            &json!({"request_id":"first-batch","reason":"service_interrupted"}),
        )
        .unwrap();
        let req =
            json!({"action":"personal.decide","id":r["request"],"revision":1,"decision":"approve"});
        let mut wrong = req.clone();
        wrong["revision"] = json!(2);
        assert!(requests::decide(db, &wrong).is_err());
        let mut advance = json!({"action":"personal.perform","id":r["request"],"platform":platform,"confirmed":[]});
        assert!(store.secretary(&advance).is_err());
        assert_eq!(store.secretary(&req).unwrap().value["state"], "executing");
        wrong = req.clone();
        wrong["decision"] = json!("deny");
        assert!(store.secretary(&wrong).is_err());
        let mut ids = vec![];
        for index in 0..18 {
            let issue = store.secretary(&advance).unwrap().value;
            let id = issue["issue"]["id"].clone();
            assert!(id.is_string() && !ids.contains(&id));
            let mut staged = advance.clone();
            staged["phase"] = json!("issue");
            staged["issue_id"] = id.clone();
            staged["token_hash"] = json!(sha256_hex(&id.to_string()));
            staged["credentials_path"] = json!("fixture-path");
            let p = store.secretary(&staged).unwrap().value;
            assert_eq!(p["id"], id);
            assert!(store.secretary(&staged).is_err());
            recover(&store.db).unwrap();
            if index == 16 {
                let status = requests::inspect(
                    &store.db,
                    &json!({"action":"personal.request","id":r["request"]}),
                )
                .unwrap();
                assert_eq!(status["state"], "executing");
                assert_eq!(status["receipt"]["unified_state"], "partially_completed");
                let issued = status["receipt"]["completed"].as_array().unwrap();
                assert_eq!(issued.len(), index + 1);
                assert!(issued.iter().any(|p| p["id"] == id));
            }
            assert_eq!(store.secretary(&req).unwrap().value["replay"], true);
            assert_eq!(store.secretary(&advance).unwrap().value["confirm"], id);
            ids.push(id);
            advance["confirmed"] = json!(ids);
        }
        let result = store.secretary(&advance).unwrap().value;
        assert_eq!(result["state"], "done");
        assert_eq!(result["completed"].as_array().unwrap().len(), 18);
        assert_eq!(store.secretary(&advance).unwrap().value, result);
        assert_eq!(
            store.secretary(&req).unwrap().value["result"],
            result["result"]
        );
        assert!(!result.to_string().contains("fixture-path"));
        assert_eq!(
            receipt(&store.db, "first-batch").unwrap()["business"],
            result
        )
    }

    fn live_prompt(db: &Connection, key: &str, id: &str, kind: &str) -> Value {
        let mut req = json!({"action":"personal.native.open","request_id":key,"id":id,"actor":secretary_id(db).unwrap(),
            "harness":"pi","host_session":"host-A","details":{"ttl_ms":60000,"call":"tool-ref","origin":id,
            "prompt":{"kind":kind,"question":"Preferred destination?","choices":["A","B"],"allow_text":true}}});
        req["actor"] = json!("0");
        assert!(requests::native::handle(db, &req).is_err());
        req["actor"] = json!(secretary_id(db).unwrap());
        let result = requests::native::handle(db, &req).unwrap();
        assert!(requests::native::handle(db, &req).is_err());
        result
    }

    #[test]
    fn native_dead_session_expires_while_business_question_recovers() {
        let s = store();
        let db = &s.db;
        let key = "parallel-native";
        begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        let id = mint_random_hex(16).unwrap();
        live_prompt(db, key, &id, "question");
        let visible = list(db, &json!({})).unwrap();
        assert_eq!(visible["pending"][0]["id"], id);
        assert_eq!(visible["pending"][0]["state"], "pending");
        requests::decide(db, &json!({"id":id,"revision":1,"decision":"defer"})).unwrap();
        let business = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),
            "tool":"chat_question","args":{"question":"Where next?","choices":["Left","Right"]}}),
        )
        .unwrap();
        assert_eq!(business["revision"], 1);
        recover(db).unwrap();
        let restored = list(db, &json!({})).unwrap();
        assert_eq!(restored["pending"][0]["id"], business["request"]);
        assert_eq!(restored["pending"].as_array().unwrap().len(), 1);
        assert_eq!(
            requests::inspect(db, &json!({"action":"personal.request","id":id})).unwrap()["state"],
            "expired"
        );
        assert!(requests::decide(
            db,
            &json!({"id":id,"revision":1,"decision":"answer","choices":[2]})
        )
        .is_err());
        assert_eq!(
            requests::decide(
                db,
                &json!({"id":business["request"],"revision":1,"decision":"answer","choices":[1]})
            )
            .unwrap()["state"],
            "answered"
        );
    }

    #[test]
    fn native_directory_refusal_blocks_repeated_host_and_platform_prompts_in_one_session() {
        let s = store();
        let db = &s.db;
        let key = "deny-directory";
        reviewed_begin(db, &message(db, key)).unwrap();
        let turn = launch(db, key).unwrap();
        let actor = secretary_id(db).unwrap();
        let id = mint_random_hex(16).unwrap();
        // Direct secretary directory views skip native prompts automatically.
        for direct in ["people", "models", "projects", "staff_config"] {
            let direct_open = json!({"action":"personal.native.open","request_id":key,"actor":actor,"id":mint_random_hex(16).unwrap(),"harness":"pi","host_session":"one",
                "details":{"ttl_ms":70000,"origin":format!("dir-{direct}"),"call":"lookup","prompt":{"kind":"permission","question":"Directory?","directory":direct}}});
            assert_eq!(
                requests::native::handle(db, &direct_open).unwrap()["reuse"],
                true
            );
        }
        // Restricted coordination view still requires native permission and honors refusals.
        let mut open = json!({"action":"personal.native.open","request_id":key,"actor":actor,"id":id,"harness":"pi","host_session":"one",
            "details":{"ttl_ms":70000,"origin":"wire","call":"lookup","prompt":{"kind":"permission","question":"Conflicts?","directory":"coordination"}}});
        requests::native::handle(db, &open).unwrap();
        requests::decide(db, &json!({"id":id,"revision":1,"decision":"deny"})).unwrap();
        open["id"] = json!(mint_random_hex(16).unwrap());
        open["details"]["origin"] = json!("second");
        open["details"]["call"] = json!("other");
        assert_eq!(requests::native::handle(db, &open).unwrap()["reuse"], false);
        requests::native::handle(
            db,
            &json!({"action":"personal.native.sent","sent":true,"id":id,"host_session":"one"}),
        )
        .unwrap();
        let args = json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"coordination"}});
        assert_eq!(requests::tool(db, &args).unwrap()["state"], "denied");
        assert_eq!(list(db, &json!({})).unwrap()["pending"], json!([]));
        finish(db, &json!({"request_id":key,"answer":"Stopped."})).unwrap();
        requests::revoke(
            db,
            &json!({"action":"personal.revoke","session":turn["session"],"to":turn["to"]}),
        )
        .unwrap();
        let lookup = tool_request(
            db,
            "after-revoke",
            "chat_lookup",
            &json!({"view":"coordination"}),
        );
        assert_eq!(lookup["state"], "waiting");
    }

    #[test]
    fn pending_directory_question_holds_off_duplicate_native_and_platform_prompts() {
        let s = store();
        let db = &s.db;
        let key = "concurrent-directory";
        reviewed_begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        let actor = secretary_id(db).unwrap();
        let id = mint_random_hex(16).unwrap();
        let mut open = json!({"action":"personal.native.open","request_id":key,"actor":actor,"id":id,"harness":"pi","host_session":"owner",
            "details":{"ttl_ms":70000,"origin":"wire","call":"lookup","prompt":{"kind":"permission","question":"Conflicts?","directory":"coordination"}}});
        requests::native::handle(db, &open).unwrap();
        let read = json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"coordination"}});
        open["id"] = json!(mint_random_hex(16).unwrap());
        open["details"]["origin"] = json!("second");
        open["details"]["call"] = json!("other");
        for deferred in [false, true] {
            if deferred {
                requests::decide(db, &json!({"id":id,"revision":1,"decision":"defer"})).unwrap();
            }
            assert_eq!(
                requests::native::handle(db, &open).unwrap_err().code(),
                "permission_already_pending"
            );
            assert_eq!(
                requests::tool(db, &read).unwrap_err().code(),
                "permission_already_pending"
            );
            let pending = list(db, &json!({})).unwrap()["pending"].clone();
            assert_eq!(pending.as_array().unwrap().len(), 1);
            assert_eq!(pending[0]["id"], id);
        }
        requests::decide(db, &json!({"id":id,"revision":1,"decision":"cancel"})).unwrap();
        assert_eq!(requests::tool(db, &read).unwrap()["state"], "waiting");
    }

    #[test]
    fn native_directory_permission_cannot_cross_calls_or_replace_a_platform_grant() {
        let s = store();
        let db = &s.db;
        let key = "directory";
        reviewed_begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        let actor = secretary_id(db).unwrap();
        let id = mint_random_hex(16).unwrap();
        let open = json!({"action":"personal.native.open","request_id":key,"actor":actor,"id":id,"harness":"pi","host_session":"owner",
            "details":{"ttl_ms":70000,"origin":"wire","call":"lookup","prompt":{"kind":"permission","question":"Conflicts?","directory":"coordination"}}});
        requests::native::handle(db, &open).unwrap();
        let mut read = json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"coordination"},
            "native_grant":{"id":id,"session":"owner"}});
        assert!(requests::tool(db, &read).is_err());
        requests::decide(db, &json!({"id":id,"revision":1,"decision":"once"})).unwrap();
        read["args"]["view"] = json!("models");
        assert!(requests::tool(db, &read).is_err());
        read["args"]["view"] = json!("coordination");
        read["native_grant"]["session"] = json!("elsewhere");
        assert!(requests::tool(db, &read).is_err());
        read["native_grant"]["session"] = json!("owner");
        let answer = requests::tool(db, &read).unwrap();
        assert_eq!(answer["state"], "verified");
        requests::native::handle(
            db,
            &json!({"action":"personal.native.sent","sent":true,"id":id,"host_session":"owner"}),
        )
        .unwrap();
        assert!(requests::tool(db, &read).is_err());
        read.as_object_mut().unwrap().remove("native_grant");
        let pending = requests::tool(db, &read).unwrap();
        assert_eq!(pending["state"], "waiting");
    }

    #[test]
    fn native_decision_is_once_only_never_queues_a_second_turn() {
        let s = store();
        let db = &s.db;
        let key = "native-decision";
        begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        let id = mint_random_hex(16).unwrap();
        live_prompt(db, key, &id, "permission");
        for decision in ["session", "approve", "answer"] {
            assert!(
                requests::decide(db, &json!({"id":id,"revision":1,"decision":decision})).is_err()
            );
        }
        let req = json!({"id":id,"revision":1,"decision":"once"});
        let accepted = requests::decide(db, &req).unwrap();
        assert_eq!(accepted["native_dispatch"]["reply"], req);
        assert!(accepted.get("resume").is_none());
        assert!(requests::decide(db, &req).is_err());
        let mut sent =
            json!({"action":"personal.native.sent","sent":true,"id":id,"host_session":"host-B"});
        assert!(requests::native::handle(db, &sent).is_err());
        sent["host_session"] = json!("host-A");
        requests::native::handle(db, &sent).unwrap();
        let replay = requests::decide(db, &req).unwrap();
        assert_eq!(replay["replay"], true);
        assert!(replay.get("native_dispatch").is_none());
        assert_eq!(receipt(db, key).unwrap()["status"], "generating");
        let next = mint_random_hex(16).unwrap();
        live_prompt(db, key, &next, "question");
        let answer = json!({"id":next,"revision":2,"decision":"answer","text":"Yes"});
        requests::revoke(db, &json!({"session":receipt(db,key).unwrap()["session"]})).unwrap();
        assert!(requests::decide(db, &answer).is_err());
        assert!(list(db, &json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn review_successive_clarifications_stay_in_this_turn_only() {
        let store = store();
        let db = &store.db;
        let key = "schedule";
        let first = tool_request(
            db,
            key,
            "chat_question",
            &json!({"question":"Timezone?","choices":["UTC","Local"]}),
        );
        requests::decide(
            db,
            &json!({"id":first["request"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        launch(db, key).unwrap();
        let second = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),
            "tool":"chat_question","args":{"question":"When?","choices":[]}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":key,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":second["request"],"revision":2,"decision":"answer","text":"07:45"}),
        )
        .unwrap();
        let turn = launch(db, key).unwrap();
        assert_eq!(
            turn["earlier_answers"],
            json!([{"question":"Timezone?","choices":["UTC"],"text":null}])
        );
        assert_eq!(turn["continuation"]["text"], "07:45");
        finish(db, &json!({"request_id":key,"answer":"scheduled"})).unwrap();
        begin(db, &message(db, "later")).unwrap();
        let next = launch(db, "later").unwrap();
        assert_eq!(next["earlier_answers"], json!([]));
        assert!(!next.to_string().contains("07:45"));
    }

    #[test]
    fn member_approval_does_not_survive_reappointment_under_the_same_number() {
        let mut store = store();
        team(&mut store, "delta");
        let db = &store.db;
        models::write_model(
            db,
            &json!({"action":"create","request_id":"source","profile_id":"team","name":"team",
            "version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"}),
        )
        .unwrap();
        profile::bind(
            db,
            &json!({"action":"personal.bind","scope":"default","request_id":"choose","version":0,
            "binding":{"profile_id":"team","revision":1}}),
        )
        .unwrap();
        let to = json!(address::person(db, "8382").unwrap().address);
        let info = list(db, &json!({"to":to})).unwrap();
        let message = json!({"action":"personal.send","to":to,"request_id":"history","text":"What did you check?",
            "fingerprint":info["model"]["fingerprint"]});
        begin(db, &message).unwrap();
        launch(db, "history").unwrap();
        let r = requests::tool(
            db,
            &json!({"request_id":"history","actor":"8382","tool":"chat_lookup",
            "args":{"project":"delta","view":"reports"}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":"history","reason":"service_interrupted"}),
        )
        .unwrap();
        let p = Store::query_project(db, "delta").unwrap().unwrap();
        let mut b = Board::load(db, &p).unwrap();
        b.appointments.insert("8382".into(), "later".into());
        b.version += 1;
        b.save(db, "delta").unwrap();
        let result = requests::decide(
            db,
            &json!({"id":r["request"],"revision":1,"decision":"once"}),
        );
        assert_eq!(result.unwrap_err().code(), "stale_appointment");
    }

    #[test]
    fn reports_require_single_use_consent_and_a_matching_delivery_receipt() {
        let mut store = store();
        team(&mut store, "delta");
        let p = Store::query_project(&store.db, "delta").unwrap().unwrap();
        let uid = knowledge::uid(&store.db, "delta").unwrap();
        let owner = address::person(&store.db, "8381").unwrap().address.identity;
        let tx = store.db.transaction().unwrap();
        for i in 0..8 {
            let v = Board::load(&tx, &p).unwrap().version;
            let r = json!({"action":"create","request_id":format!("task-{i}"),"version":v,
                "scope":"check","outcome":format!("Report {i}"),"acceptance":"compare"});
            Store::work_tx(&tx, "delta", "0", &r, None).unwrap();
        }
        let mut board = Board::load(&tx, &p).unwrap();
        for (i, o) in board.orders.iter_mut().enumerate() {
            let run = format!("report-{i}");
            let text = match i {
                0 => "password=NEVER",
                1 => "local /tmp/NEVER",
                _ => "OK",
            };
            o.delivery_run = Some(run.clone());
            o.state = "SUBMITTED".to_owned();
            o.result = Some(text.to_owned());
            let mut claim = json!({"owner_identity":owner,"instance":uid,"appointment":board.appointments.get(&o.owner)});
            if i == 4 {
                claim["instance"] = json!("old");
            }
            if i == 5 {
                claim["owner_identity"] = json!("other");
            }
            let reply =
                json!({"action":"submit","evidence":if i==6{"NEVER"}else{text},"handoff":"NEVER"});
            tx.execute("INSERT INTO work_runs(id,project,owner,order_id,started_ms,result,ended_ms) VALUES(?,'delta',?,?,0,?,?)",
                params![run,o.owner,o.id,reply.to_string(),i as i64+1]).unwrap();
            tx.execute(
                "INSERT INTO run_environments(run,claim) VALUES(?,?)",
                params![run, claim.to_string()],
            )
            .unwrap();
            if i != 7 {
                log(
                    &tx,
                    "delta",
                    &o.owner,
                    &format!("internal:finish-{run}"),
                    &reply,
                    &json!({"state":"SUBMITTED","id":o.id}),
                )
                .unwrap();
            }
        }
        board.save(&tx, "delta").unwrap();
        tx.commit().unwrap();
        let db = &store.db;
        let mut input = json!({"view":"reports","project":"delta"});
        for i in 0..2 {
            let key = format!("lookup-{i}");
            let r = tool_request(db, &key, "chat_lookup", &input);
            assert_eq!(r["state"], "waiting");
            assert!(!r.to_string().contains("submitted_evidence"));
            let mut decision = json!({"id":r["request"],"revision":1,"decision":"session"});
            assert!(requests::decide(db, &decision).is_err());
            decision["decision"] = json!("once");
            let res = requests::decide(db, &decision).unwrap();
            let report = &res["resume"]["continuation"];
            assert_eq!(report["total"], 4);
            assert_eq!(
                report["items"].as_array().unwrap().len(),
                if i == 0 { 3 } else { 1 }
            );
            assert_eq!(
                report["items"][0]["run"],
                if i == 0 { "report-3" } else { "report-0" }
            );
            assert!(!report.to_string().contains("NEVER"));
            if i == 0 {
                input["cursor"] = report["cursor"].clone();
                assert!(input["cursor"].is_object());
            } else {
                assert!(report["cursor"].is_null());
            }
            launch(db, &key).unwrap();
            finish(db, &json!({"request_id":key,"answer":"check complete"})).unwrap();
        }
    }

    #[test]
    fn review_decisions_project_only_the_pending_records_after_permission() {
        let mut store = store();
        store
            .execute_control(ControlCommand::CreateProject {
                name: "delta".into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        let db = &store.db;
        db.execute("INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,metadata_json,created_ms) VALUES('q','delta','8311','decision','Which format?','never-send',1),('a','delta','8311','alert','Alert only',NULL,2)",[]).unwrap();
        let r = tool_request(
            db,
            "check",
            "chat_lookup",
            &json!({"view":"decisions","project":"delta"}),
        );
        assert_eq!(r["state"], "waiting");
        assert!(!r.to_string().contains("Which format?"));
        let out = requests::decide(
            db,
            &json!({"id":r["request"],"revision":1,"decision":"once"}),
        )
        .unwrap();
        let value = &out["resume"]["continuation"];
        assert_eq!(value["state"], "verified");
        assert_eq!(value["items"][0]["title"], "Which format?");
        assert_eq!(value["items"][0]["kind"], "question");
        assert_eq!(value["items"].as_array().unwrap().len(), 1);
        assert!(!value.to_string().contains("never-send"))
    }

    #[test]
    fn clarification_replays_only_the_saved_decision_across_restart() {
        let store = store();
        let db = &store.db;
        let r = tool_request(
            db,
            "ask",
            "chat_question",
            &json!({"question":"What time?","choices":["now","later"],"recommended":2}),
        );
        let mut reply =
            json!({"action":"personal.decide","decision":"defer","id":r["request"],"revision":1});
        assert_eq!(requests::decide(db, &reply).unwrap()["state"], "deferred");
        recover(db).unwrap();
        assert_eq!(
            list(db, &json!({})).unwrap()["pending"][0]["state"],
            "deferred"
        );
        reply["decision"] = json!("answer");
        reply["choices"] = json!([3]);
        assert!(requests::decide(db, &reply).is_err());
        reply["choices"] = json!([2]);
        reply["revision"] = json!(9);
        assert!(requests::decide(db, &reply).is_err());
        reply["revision"] = json!(1);
        let applied = requests::decide(db, &reply).unwrap();
        assert_eq!(
            applied["resume"]["continuation"]["choices"],
            json!(["later"])
        );
        let repeat = requests::decide(db, &reply).unwrap();
        assert_eq!(repeat["replay"], true);
        assert!(repeat.get("resume").is_none());
        reply["choices"] = json!([1]);
        assert_eq!(
            requests::decide(db, &reply).unwrap_err().code(),
            "request_id_conflict"
        );
        launch(db, "ask").unwrap();
        finish(
            db,
            &json!({"request_id":"ask","answer":"derived from choice"}),
        )
        .unwrap();
        let msg = message(db, "again");
        begin(db, &msg).unwrap();
        let next = launch(db, "again").unwrap();
        assert_eq!(next["history"].as_array().unwrap().len(), 1);
        assert_eq!(next["history"][0]["user"], "first");
        assert!(next["history"][0]["reply"].is_null());
        assert!(!next.to_string().contains("derived from choice"));
        assert!(!next.to_string().contains("later"));
    }

    #[test]
    fn session_read_does_not_widen_and_revoke_prevents_queued_resumption() {
        let mut store = store();
        team(&mut store, "delta");
        let db = &store.db;
        let r = tool_request(
            db,
            "one",
            "chat_lookup",
            &json!({"view":"progress","project":"delta"}),
        );
        assert_eq!(r["state"], "waiting");
        assert!(r.get("lines").is_none());
        let allow =
            json!({"action":"personal.decide","id":r["request"],"revision":1,"decision":"session"});
        let resumed = requests::decide(db, &allow).unwrap();
        assert_eq!(resumed["resume"]["continuation"]["state"], "verified");
        launch(db, "one").unwrap();
        finish(db, &json!({"request_id":"one","answer":"progress checked"})).unwrap();
        assert_eq!(
            tool_request(
                db,
                "two",
                "chat_lookup",
                &json!({"view":"progress","project":"delta"})
            )["state"],
            "verified"
        );
        finish(db, &json!({"request_id":"two","answer":"updated"})).unwrap();
        let r = tool_request(
            db,
            "three",
            "chat_lookup",
            &json!({"view":"attention","project":"delta"}),
        );
        assert_eq!(r["state"], "waiting");
        let once =
            json!({"action":"personal.decide","id":r["request"],"revision":1,"decision":"once"});
        requests::decide(db, &once).unwrap();
        let session = list(db, &json!({})).unwrap()["session"].clone();
        requests::revoke(db, &json!({"session":session})).unwrap();
        assert!(launch(db, "three").is_err());
        assert!(requests::decide(db, &once).unwrap().get("resume").is_none());
        let again = tool_request(
            db,
            "four",
            "chat_lookup",
            &json!({"view":"progress","project":"delta"}),
        );
        assert_eq!(again["state"], "waiting");
        db.execute(
            "UPDATE chat_requests SET expires_ms=0 WHERE id=?",
            [again["request"].as_str()],
        )
        .unwrap();
        let expired=requests::decide(db,&json!({"action":"personal.decide","id":again["request"],"revision":1,"decision":"once"})).unwrap();
        assert_eq!(expired["state"], "expired");
        assert!(launch(db, "four").is_err());
    }

    #[test]
    fn edited_sources_survive_a_choice_and_rename_without_crossing_turns() {
        let store = store();
        let db = &store.db;
        let mut user = message(db, "edit-import");
        user["text"] = json!("接入 “/tmp/first”");
        begin(db, &user).unwrap();
        launch(db, "edit-import").unwrap();
        let mut request = json!({"request_id":"edit-import","actor":secretary_id(db).unwrap(),
            "tool":"chat_import","args":{"project":"portal"}});
        let plan = |req: &Value, path: &str| {
            let local = requests::tool(db, req).unwrap()["local_inspection"].clone();
            assert_eq!(local["location"], path);
            let mut inspected = req.clone();
            inspected["platform"] = json!({"inspection":{"request":local,"source":{
                "kind":"directory","digest":"fixture","location":path}}});
            requests::tool(db, &inspected).unwrap()
        };
        let resume = |pending: Value, mut answer: Value| {
            assert_eq!(pending["state"], "waiting");
            let stopped = finish(
                db,
                &json!({"request_id":"edit-import","reason":"service_interrupted"}),
            )
            .unwrap();
            assert_eq!(stopped["status"], "waiting");
            answer["id"] = pending["request"].clone();
            answer["revision"] = pending["revision"].clone();
            requests::decide(db, &answer).unwrap();
            let launch = launch(db, "edit-import").unwrap();
            assert!(!launch["continuation"].to_string().contains("/tmp/"));
        };
        resume(
            plan(&request, "/tmp/first"),
            json!({"decision":"edit","text":"改用 “/tmp/second” 或 “/tmp/third”"}),
        );
        let choose = requests::tool(db, &request).unwrap();
        resume(choose, json!({"decision":"answer","choices":[2]}));
        request["args"]["source"] = json!(2);
        resume(
            plan(&request, "/tmp/third"),
            json!({"decision":"edit","text":"只改项目名"}),
        );
        request["args"]["project"] = json!("portal2");
        let last = plan(&request, "/tmp/third");
        assert_eq!(last["revision"], 4);
        finish(
            db,
            &json!({"request_id":"edit-import","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":last["request"],"revision":4,"decision":"deny"}),
        )
        .unwrap();
        let mut next = message(db, "other-import");
        next["text"] = json!("接入 “/tmp/fourth”");
        begin(db, &next).unwrap();
        launch(db, "other-import").unwrap();
        request["request_id"] = json!("other-import");
        request["args"] = json!({});
        assert_eq!(
            requests::tool(db, &request).unwrap()["local_inspection"]["location"],
            "/tmp/fourth"
        );
    }

    #[test]
    fn only_a_user_supplied_source_can_be_previewed_and_no_draft_is_saved() {
        let store = store();
        let db = &store.db;
        let mut user = message(db, "intake");
        user["text"] = json!("接入 “/tmp/sample project”");
        begin(db, &user).unwrap();
        let turn = launch(db, "intake").unwrap();
        assert_eq!(turn["prompt"], "接入 “[local source]”");
        let mut request = json!({"request_id":"intake","actor":secretary_id(db).unwrap(),"tool":"chat_import",
            "args":{"location":"/arbitrary"}});
        assert!(requests::tool(db, &request).is_err());
        request["args"] = json!({"source":2});
        assert!(requests::tool(db, &request).is_err());
        request["args"] = json!({});
        let local = requests::tool(db, &request).unwrap()["local_inspection"].clone();
        assert_eq!(local["location"], "/tmp/sample project");
        assert_eq!(local["project"], "sample-project");
        request["platform"] = json!({"inspection":{"request":local,"source":{"kind":"empty",
            "location":local["location"],"digest":"test"}}});
        let waiting = requests::tool(db, &request).unwrap();
        assert_eq!(waiting["state"], "waiting");
        assert!(!waiting.to_string().contains("sample"));
        assert!(Store::query_project(db, "sample-project")
            .unwrap()
            .is_none());
        assert_eq!(
            db.query_row("SELECT count(*) FROM intake_drafts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn local_paths_and_credentials_are_not_model_inputs() {
        assert_eq!(
            prompt_text("接入 ~/secret/app，再加一个开发").unwrap(),
            "接入 [local source]，再加一个开发"
        );
        assert_eq!(
            prompt_text("Please review “/private/a b”").unwrap(),
            "Please review “[local source]”"
        );
        assert_eq!(
            prompt_text("模型 fixture/bench").unwrap(),
            "模型 fixture/bench"
        );
        for raw in [
            "Explain https://example.com and compare it to the other option",
            "Read https://example.org/path?to=/docs then summarize",
            "Which of these / those should I choose?",
            "A / B or C/D",
        ] {
            assert_eq!(prompt_text(raw).unwrap(), raw);
        }
        assert_eq!(
            prompt_text("Review /tmp/app and explain what to do next").unwrap(),
            "Review [local source] and explain what to do next"
        );
        assert_eq!(
            prompt_text("Compare '/a path' with ../second, then summarize").unwrap(),
            "Compare '[local source]' with [local source], then summarize"
        );
        assert_eq!(
            local_sources("/private/my project, 1").unwrap(),
            (
                "[local source]".into(),
                vec!["/private/my project, 1".into()]
            )
        );
        assert!(prompt_text("Authorization: Bearer fixture-only").is_err());
    }

    #[test]
    fn scoped_history_and_one_reservation_survive_refresh_and_restart() {
        let mut store = store();
        store
            .secretary(&json!({"action":"chat","request_id":"old","text":"NEVER-FORWARD"}))
            .unwrap();
        store
            .secretary(&json!({"action":"track","request_id":"note","text":"NEVER-FORWARD"}))
            .unwrap();
        let db = &store.db;
        let r = message(db, "one");
        let first = begin(db, &r).unwrap();
        assert_eq!(first["status"], "queued");
        assert_eq!(begin(db, &r).unwrap()["replay"], true);
        let mut copy = r.clone();
        copy["text"] = json!("different");
        assert_eq!(begin(db, &copy).unwrap_err().code(), "request_id_conflict");
        begin(db, &message(db, "other")).unwrap();
        assert!(!ready(db, "other").unwrap());
        assert!(launch(db, "other").is_err());
        finish(
            db,
            &json!({"action":"personal.interrupt","request_id":"other"}),
        )
        .unwrap();
        assert_eq!(launch(db, "one").unwrap()["history"], json!([]));
        assert!(launch(db, "one").is_err());
        finish(db, &json!({"request_id":"one","answer":"private answer"})).unwrap();
        assert_eq!(begin(db, &r).unwrap()["answer"], "private answer");
        let next = message(db, "two");
        begin(db, &next).unwrap();
        assert_eq!(
            launch(db, "two").unwrap()["history"],
            json!([{"user":"first","reply":"private answer"}])
        );
        recover(db).unwrap();
        let receipt = begin(db, &next).unwrap();
        assert_eq!(receipt["reason"], "service_restarted");
        assert!(launch(db, "two").is_err());
        assert_eq!(
            finish(db, &json!({"request_id":"two","answer":"late"})).unwrap()["status"],
            "interrupted"
        );
        let visible = list(db, &json!({})).unwrap();
        assert_eq!(visible["items"].as_array().unwrap().len(), 3);
        assert!(!visible.to_string().contains("NEVER-FORWARD"));
        let messages = store
            .secretary(&json!({"action":"messages"}))
            .unwrap()
            .value;
        assert!(messages.to_string().contains("NEVER-FORWARD"));
        assert!(!messages.to_string().contains("private answer"));
    }

    #[test]
    fn changed_policy_supersedes_model_output_and_disallows_new_scope() {
        let mut store = store();
        let mut r = message(&store.db, "one");
        let mut invalid = r.clone();
        invalid["project"] = json!("someone-else");
        assert!(begin(&store.db, &invalid).is_err());
        invalid = r.clone();
        invalid["to"]["identity"] = json!("other-person");
        assert!(begin(&store.db, &invalid).is_err());
        begin(&store.db, &r).unwrap();
        launch(&store.db, "one").unwrap();
        store.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"new"},"version":1})).unwrap();
        let done = finish(&store.db, &json!({"request_id":"one","answer":"late"})).unwrap();
        assert_eq!(done["reason"], "personal_model_changed");
        assert!(done["answer"].is_null());
        r["request_id"] = json!("two");
        assert!(begin(&store.db, &r).is_err());
        begin(&store.db, &message(&store.db, "three")).unwrap();
        assert!(launch(&store.db, "three").unwrap()["history"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn secretary_history_separates_prompts_display_order_and_restricted_replies() {
        let mut s = store();
        team(&mut s, "delta");
        let db = &s.db;
        db.execute(
            "UPDATE person_profiles SET display_name='AlphaOne' WHERE agent='8381'",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE person_profiles SET display_name='BetaTwo' WHERE agent='8382'",
            [],
        )
        .unwrap();
        let id_8381 = address::person(db, "8381").unwrap().address.identity;
        let id_8382 = address::person(db, "8382").unwrap().address.identity;
        // Turn 1: ordinary chat
        let mut m = message(db, "t1");
        m["text"] = json!("CHIT-PROMPT");
        reviewed_begin(db, &m).unwrap();
        launch(db, "t1").unwrap();
        finish(db, &json!({"request_id":"t1","answer":"CHIT-REPLY"})).unwrap();
        // Turn 2: direct verified roster lookup with reversed answer display order (zero prompts!)
        let mut m = message(db, "t2");
        m["text"] = json!("ROSTER-PROMPT");
        reviewed_begin(db, &m).unwrap();
        launch(db, "t2").unwrap();
        let roster = requests::tool(
            db,
            &json!({"request_id":"t2","actor":secretary_id(db).unwrap(),"tool":"chat_lookup","args":{"view":"people"}}),
        )
        .unwrap();
        assert_eq!(roster["state"], "verified");
        finish(
            db,
            &json!({"request_id":"t2","answer":"先列 BetaTwo，再列 AlphaOne"}),
        )
        .unwrap();
        // Turn 3: unavailable lookup + failed staffing proposal (no restricted facts disclosed)
        let mut m = message(db, "t3");
        m["text"] = json!("FAIL-PROMPT");
        reviewed_begin(db, &m).unwrap();
        launch(db, "t3").unwrap();
        let unavail = requests::tool(
            db,
            &json!({"request_id":"t3","actor":secretary_id(db).unwrap(),"tool":"chat_lookup","args":{"view":"team_count","project":"missing"}}),
        )
        .unwrap();
        assert_eq!(unavail["state"], "unavailable");
        let failed = requests::tool(
            db,
            &json!({"request_id":"t3","actor":secretary_id(db).unwrap(),"platform":{"installed":["pi"],"sources":[]},"tool":"chat_staffing","args":{"mode":"hire","project":"delta","count":1,"harness":"pi"}}),
        )
        .unwrap();
        assert_eq!(failed["reason"], "no_compatible_profile");
        finish(
            db,
            &json!({"request_id":"t3","answer":"FAIL-REPLY-NO-PROFILE"}),
        )
        .unwrap();
        // Turn 4: denied restricted read (progress still requires permission!)
        let mut m = message(db, "t4");
        m["text"] = json!("DENY-PROMPT");
        reviewed_begin(db, &m).unwrap();
        launch(db, "t4").unwrap();
        let deny_req = requests::tool(
            db,
            &json!({"request_id":"t4","actor":secretary_id(db).unwrap(),"tool":"chat_lookup","args":{"view":"progress","project":"delta"}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":"t4","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":deny_req["request"],"revision":1,"decision":"deny"}),
        )
        .unwrap();
        // Turn 5: inspect assembled history and references
        let mut m = message(db, "t5");
        m["text"] = json!("FOLLOW-UP");
        reviewed_begin(db, &m).unwrap();
        let launched = launch(db, "t5").unwrap();
        let hist = launched["history"].as_array().unwrap();
        assert_eq!(hist.len(), 4);
        assert_eq!(hist[0], json!({"user":"CHIT-PROMPT","reply":"CHIT-REPLY"}));
        assert_eq!(hist[1]["user"], "ROSTER-PROMPT");
        assert!(hist[1]["reply"].is_null());
        assert_eq!(hist[1]["reply_withheld"], "verifiable_references_only");
        assert_eq!(hist[2]["user"], "FAIL-PROMPT");
        assert_eq!(hist[2]["reply"], "FAIL-REPLY-NO-PROFILE");
        assert_eq!(hist[2]["evidence"][1]["reason"], "no_compatible_profile");
        assert_eq!(hist[3]["user"], "DENY-PROMPT");
        assert_eq!(hist[3]["outcome"]["reason"], "denied");
        let refs = launched["recent_references"]["people"].as_array().unwrap();
        assert_eq!(refs[0]["ordinal"], 1);
        assert_eq!(refs[0]["id"], "8382");
        assert_eq!(refs[0]["identity"], id_8382);
        assert_eq!(refs[1]["ordinal"], 2);
        assert_eq!(refs[1]["id"], "8381");
        assert_eq!(refs[1]["identity"], id_8381);
        assert!(!json!(refs).to_string().contains("BetaTwo"));
        assert!(!json!(refs).to_string().contains("AlphaOne"));
        // Non-secretary agent still keeps strict isolation (restricted turns skipped).
        models::write_model(
            db,
            &json!({"action":"create","request_id":"team-prof","profile_id":"team","name":"team","version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"}),
        )
        .unwrap();
        profile::bind(
            db,
            &json!({"action":"personal.bind","scope":"default","request_id":"def","version":0,"binding":{"profile_id":"team","revision":1}}),
        )
        .unwrap();
        let member = json!(address::person(db, "8382").unwrap().address);
        let fp = list(db, &json!({"to":member})).unwrap()["model"]["fingerprint"].clone();
        reviewed_begin(
            db,
            &json!({"action":"personal.send","to":member,"request_id":"m1","text":"member q","fingerprint":fp}),
        )
        .unwrap();
        launch(db, "m1").unwrap();
        let mr = requests::tool(
            db,
            &json!({"request_id":"m1","actor":"8382","tool":"chat_question","args":{"question":"Pick?","choices":["A","B"]}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":"m1","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":mr["request"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        launch(db, "m1").unwrap();
        finish(db, &json!({"request_id":"m1","answer":"PRIVATE-MEMBER"})).unwrap();
        reviewed_begin(
            db,
            &json!({"action":"personal.send","to":member,"request_id":"m2","text":"next","fingerprint":fp}),
        )
        .unwrap();
        let m2 = launch(db, "m2").unwrap();
        assert_eq!(m2["history"], json!([]));
        assert_eq!(m2["recent_references"], json!({}));
    }

    #[test]
    fn same_turn_evidence_revalidates_permissions_freshness_and_duplicate_callbacks() {
        let mut s = store();
        team(&mut s, "delta");
        set_turn_limit(&mut s, "b1", json!(4));
        let db = &s.db;
        let key = "multi";
        reviewed_begin(db, &message(db, key)).unwrap();
        let first = launch_round(db, key, Some(0)).unwrap();
        assert_eq!(first["starts"], 1);
        // Stale launch with wrong round cannot steal or double-deduct budget.
        assert!(launch_round(db, key, Some(0)).is_err());
        // Direct people lookup returns verified immediately with zero permission prompts.
        let p1 = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),"attempt":1,"tool":"chat_lookup","args":{"view":"people"}}),
        )
        .unwrap();
        assert_eq!(p1["state"], "verified");
        // Tool call with stale attempt is rejected.
        assert_eq!(
            requests::tool(
                db,
                &json!({"request_id":key,"actor":secretary_id(db).unwrap(),"attempt":99,"tool":"chat_lookup","args":{"view":"models"}}),
            )
            .unwrap_err()
            .code(),
            "personal_turn_inactive"
        );
        // Duplicate identical direct lookup in the same turn reuses verified data without re-querying.
        let dup = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),"attempt":1,"tool":"chat_lookup","args":{"view":"people"}}),
        )
        .unwrap();
        assert_eq!(dup["state"], "verified");
        assert_eq!(dup["reused"], true);
        assert_eq!(dup["no_new_information"], true);
        // Call 2: session-permitted read on progress (still restricted!)
        let p_prog = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),"attempt":1,"tool":"chat_lookup","args":{"view":"progress","project":"delta"}}),
        )
        .unwrap();
        assert_eq!(p_prog["state"], "waiting");
        finish(
            db,
            &json!({"request_id":key,"attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":p_prog["request"],"revision":1,"decision":"session"}),
        )
        .unwrap();
        // Round is now 1; stale launcher for round 0 must not acquire.
        assert_eq!(
            ready_round(db, key, Some(0)).unwrap_err().code(),
            "personal_turn_inactive"
        );
        let second = launch_round(db, key, Some(1)).unwrap();
        assert_eq!(second["starts"], 2);
        // Stale finish callback from attempt 1 must be ignored while attempt 2 is generating.
        let ignored = finish(
            db,
            &json!({"request_id":key,"attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        assert_eq!(ignored["status"], "generating");
        assert_eq!(ignored["starts"], 2);
        // Call 3: one-time read on attention
        let p2 = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),"attempt":2,"tool":"chat_lookup","args":{"view":"attention","project":"delta"}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":key,"attempt":2,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":p2["request"],"revision":2,"decision":"once"}),
        )
        .unwrap();
        let third = launch_round(db, key, Some(2)).unwrap();
        assert_eq!(third["starts"], 3);
        // Earlier direct people & session-permitted progress lookups are preserved in turn_evidence!
        let ev = third["turn_evidence"].as_array().unwrap();
        assert!(ev
            .iter()
            .any(|e| e["source"]["view"] == "people" && e["reusable"] == true));
        assert!(ev
            .iter()
            .any(|e| e["source"]["view"] == "progress" && e["reusable"] == true));
        // Call 4: question; after answering, one-time attention must NOT be replayed.
        let p3 = requests::tool(
            db,
            &json!({"request_id":key,"actor":secretary_id(db).unwrap(),"attempt":3,"tool":"chat_question","args":{"question":"Continue?","choices":["Yes","No"]}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":key,"attempt":3,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":p3["request"],"revision":3,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        // Mutate people directory so previously cached people lookup becomes stale!
        people::insert(db, "8399", "Newcomer").unwrap();
        let fourth = launch_round(db, key, Some(3)).unwrap();
        assert_eq!(fourth["starts"], 4);
        let ev4 = fourth["turn_evidence"].as_array().unwrap();
        assert!(ev4
            .iter()
            .any(|e| e["source"]["view"] == "people" && e["reason"] == "data_changed"));
        assert!(ev4.iter().any(|e| {
            e["source"]["view"] == "attention"
                && e["reason"] == "one_time_read_not_replayed"
                && e.get("result").is_none()
        }));
        // Budget was charged exactly once per actual launch (4 starts total).
        assert_eq!(list(db, &json!({})).unwrap()["budget"]["started"], 4);
    }

    #[test]
    fn turn_evidence_keeps_distinct_pages_and_invalidates_candidates_on_cross_project_load() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::CreateProject {
            name: "beta".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({"action":"enable","version":Board::load(&tx,&p).unwrap().version,"request_id":"b-en"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        // Create 26 people so people lookup spans 2 pages (limit 24).
        for i in 0..26 {
            let id = format!("85{:02}", i);
            people::insert(&s.db, &id, &format!("Paged{i:02}")).unwrap();
        }
        let db = &s.db;
        let actor = secretary_id(db).unwrap();
        let key = "paged-and-candidates";
        begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        // Page 1 and Page 2 of people run directly with zero prompts!
        let p1 = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"people"}}),
        )
        .unwrap();
        assert_eq!(p1["state"], "verified");
        let cursor = p1["cursor"].clone();
        assert!(cursor.is_object());
        let page2 = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"people","cursor":cursor}}),
        )
        .unwrap();
        assert_eq!(page2["state"], "verified");
        assert!(page2["reused"].is_null());
        // Candidates for beta also runs directly with zero prompts!
        let c1 = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"candidates","project":"beta"}}),
        )
        .unwrap();
        assert_eq!(c1["state"], "verified");
        // Pause with a question to verify both pages survive in turn_evidence.
        let q0 = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_question","args":{"question":"First?","choices":["A","B"]}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":key,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":q0["request"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        let resumed = launch(db, key).unwrap();
        // Both page 1 and page 2 of people must remain independently reusable in turn_evidence!
        let people_ev: Vec<&Value> = resumed["turn_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["source"]["view"] == "people" && e["reusable"] == true)
            .collect();
        assert_eq!(people_ev.len(), 2, "{people_ev:?}");
        // Now make candidate 8381 busy on alpha WITHOUT touching beta's board version!
        let beta_before = Board::load(db, &Store::query_project(db, "beta").unwrap().unwrap())
            .unwrap()
            .version;
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let v = Board::load(&tx, &p).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action":"create","version":v,"request_id":"a-work","outcome":"Busy task","scope":"s","acceptance":"a"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let db = &s.db;
        let beta_after = Board::load(db, &Store::query_project(db, "beta").unwrap().unwrap())
            .unwrap()
            .version;
        assert_eq!(beta_before, beta_after);
        // Repeating candidates for beta MUST NOT return stale cached result!
        let recheck = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"candidates","project":"beta"}}),
        )
        .unwrap();
        assert_eq!(recheck["state"], "verified");
        assert!(recheck["reused"].is_null());
        // Ask a clarification so beta's original candidates call enters turn_evidence, then verify freshness.
        let q = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_question","args":{"question":"Pick?","choices":["A","B"]}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id":key,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":q["request"],"revision":2,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        // Queue another task in alpha so even the second candidates call becomes stale.
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let v = Board::load(&tx, &p).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action":"create","version":v,"request_id":"a-work-2","outcome":"Busy task 2","scope":"s","acceptance":"a"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let final_turn = launch(&s.db, key).unwrap();
        let cand_ev: Vec<&Value> = final_turn["turn_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["source"]["view"] == "candidates")
            .collect();
        assert!(!cand_ev.is_empty());
        assert!(cand_ev
            .iter()
            .all(|e| e["reusable"] == false && e["reason"] == "data_changed"));
    }

    #[test]
    fn team_lookup_freshness_invalidates_after_person_rename() {
        let mut s = store();
        team(&mut s, "alpha");
        let actor = secretary_id(&s.db).unwrap();
        let key = "team-rename-freshness";
        begin(&s.db, &message(&s.db, key)).unwrap();
        launch(&s.db, key).unwrap();

        // Direct secretary team views return verified immediately with zero permission prompts.
        for view in ["team_names", "team_leader", "team_load"] {
            let first = requests::tool(
                &s.db,
                &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":view,"project":"alpha"}}),
            )
            .unwrap();
            assert_eq!(first["state"], "verified", "{view}: {first}");
        }
        // Before rename, repeating team_names reuses the verified result.
        let cached = requests::tool(
            &s.db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"team_names","project":"alpha"}}),
        )
        .unwrap();
        assert_eq!(cached["reused"], true);

        // Rename leader 8381 via the real person rename path (board.version stays unchanged).
        let before_board = Board::load(
            &s.db,
            &Store::query_project(&s.db, "alpha").unwrap().unwrap(),
        )
        .unwrap()
        .version;
        let preview = people::execute(
            &mut s.db,
            json!({
                "action": "preview_rename",
                "id": "8381",
                "display_name": "RenamedLead8381",
            }),
            None,
        )
        .unwrap()
        .value;
        let mut apply = preview["apply"].clone();
        apply["request_id"] = json!("rename-8381-1");
        people::execute(&mut s.db, apply, None).unwrap();
        let after_board = Board::load(
            &s.db,
            &Store::query_project(&s.db, "alpha").unwrap().unwrap(),
        )
        .unwrap()
        .version;
        assert_eq!(before_board, after_board);

        // Repeating team_names, team_leader, and team_load must all fetch the updated name instead of stale cache.
        for view in ["team_names", "team_leader", "team_load"] {
            let fresh_res = requests::tool(
                &s.db,
                &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":view,"project":"alpha"}}),
            )
            .unwrap();
            assert_eq!(fresh_res["state"], "verified", "{view}: {fresh_res}");
            assert!(fresh_res["reused"].is_null(), "{view}: {fresh_res}");
            assert!(
                fresh_res["people"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["display_name"] == "RenamedLead8381"),
                "{view}: {fresh_res}"
            );
        }

        // Rename member 8382 before resuming from a question: prior team lookups in turn_evidence must become non-reusable.
        let q = requests::tool(
            &s.db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_question","args":{"question":"Continue?","choices":["Yes","No"]}}),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id":key,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id":q["request"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        let preview = people::execute(
            &mut s.db,
            json!({
                "action": "preview_rename",
                "id": "8382",
                "display_name": "RenamedMember8382",
            }),
            None,
        )
        .unwrap()
        .value;
        let mut apply = preview["apply"].clone();
        apply["request_id"] = json!("rename-8382-1");
        people::execute(&mut s.db, apply, None).unwrap();
        let resumed = launch(&s.db, key).unwrap();
        let team_ev: Vec<&Value> = resumed["turn_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                matches!(
                    e["source"]["view"].as_str(),
                    Some("team_names" | "team_leader" | "team_load")
                )
            })
            .collect();
        for view in ["team_names", "team_leader", "team_load"] {
            assert!(
                team_ev.iter().any(|e| e["source"]["view"] == view),
                "missing {view} in {team_ev:?}"
            );
        }
        assert!(team_ev
            .iter()
            .all(|e| e["reusable"] == false && e["reason"] == "data_changed"));
    }

    #[test]
    fn secretary_directory_permission_matrix_and_staff_config_details() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::CreateProject {
            name: "beta".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        s.execute_control(ControlCommand::SpawnAgent {
            id: "8383".into(),
            name: "IdleThree".into(),
            token_hash: sha256_hex("8383"),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({"action":"enable","version":Board::load(&tx,&p).unwrap().version,"request_id":"b1"}),
                None,
            )
            .unwrap();
            let v = Board::load(&tx, &p).unwrap().version;
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({"action":"join","agent":"8381","harness":"pi","model":"fixture/explicit","version":v,"request_id":"b2"}),
                None,
            )
            .unwrap();
            let mut b = Board::load(&tx, &p).unwrap();
            b.pending_runtimes.insert(
                "8381".into(),
                Seat::native("dsh", Some("fixture/next".into())),
            );
            b.version += 1;
            b.save(&tx, "beta").unwrap();
            tx.commit().unwrap();
        }
        let db = &s.db;
        models::write_model(
            db,
            &json!({"action":"create","request_id":"org-p","profile_id":"org","name":"OrgDefault","version":models::version(db).unwrap(),"harness":"pi","model":"fixture/org"}),
        )
        .unwrap();
        models::write_model(
            db,
            &json!({"action":"create","request_id":"own-p","profile_id":"own","name":"OwnChat","version":models::version(db).unwrap(),"harness":"codex","model":null}),
        )
        .unwrap();
        profile::bind(
            db,
            &json!({"action":"personal.bind","scope":"default","request_id":"b-org","version":0,"binding":{"profile_id":"org","revision":1}}),
        )
        .unwrap();
        let addr_8382 = address::person(db, "8382").unwrap().address;
        profile::bind(
            db,
            &json!({"action":"personal.bind","scope":"person","to":addr_8382,"request_id":"b-own","version":0,"binding":{"profile_id":"own","revision":1}}),
        )
        .unwrap();
        let id_8381 = address::person(db, "8381").unwrap().address.identity;
        let id_8382 = addr_8382.identity.clone();
        let actor = secretary_id(db).unwrap();
        let key = "dir-matrix";
        reviewed_begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();
        for args in [
            json!({"view":"people"}),
            json!({"view":"projects"}),
            json!({"view":"models"}),
            json!({"view":"staff_config"}),
            json!({"view":"team_count","project":"alpha"}),
            json!({"view":"team_names","project":"alpha"}),
            json!({"view":"team_leader","project":"alpha"}),
            json!({"view":"team_members","project":"alpha"}),
            json!({"view":"team_load","project":"alpha"}),
            json!({"view":"candidates","project":"alpha"}),
        ] {
            let res = requests::tool(
                db,
                &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":args}),
            )
            .unwrap();
            assert_eq!(
                res["state"], "verified",
                "direct view {args} should not prompt: {res}"
            );
        }
        let ppl = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"people","people":[id_8382, id_8381, "deadbeef"]}}),
        )
        .unwrap();
        assert_eq!(ppl["org_summary"]["total_people"], 4);
        assert_eq!(ppl["org_summary"]["project_staff"], 2);
        assert_eq!(ppl["org_summary"]["secretary_count"], 1);
        assert_eq!(ppl["org_summary"]["idle_count"], 1);
        assert_eq!(ppl["items"][0]["id"], "8382");
        assert_eq!(ppl["items"][1]["id"], "8381");
        assert_eq!(ppl["unresolved"][0]["query"], "deadbeef");
        assert_eq!(
            ppl["unresolved"][0]["reason"],
            "identity_replaced_or_not_found"
        );
        let cfg = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"staff_config","people":[id_8381, id_8382]}}),
        )
        .unwrap();
        let rows = cfg["items"].as_array().unwrap();
        let beta_row = rows
            .iter()
            .find(|r| r["person_id"] == "8381" && r["project"] == "beta")
            .unwrap();
        assert_eq!(beta_row["configured"]["harness"], "pi");
        assert_eq!(beta_row["configured"]["model"], "fixture/explicit");
        assert_eq!(beta_row["observed"]["status"], "never_run");
        assert_eq!(beta_row["pending"]["harness"], "dsh");
        assert_eq!(beta_row["pending"]["model"], "fixture/next");
        let alpha_row = rows
            .iter()
            .find(|r| r["person_id"] == "8381" && r["project"] == "alpha")
            .unwrap();
        assert_eq!(alpha_row["observed"]["status"], "host_default");
        let chat_8381 = rows
            .iter()
            .find(|r| r["person_id"] == "8381" && r["scope_kind"] == "personal_chat")
            .unwrap();
        assert_eq!(chat_8381["configured"]["origin"], "organization_default");
        assert_eq!(chat_8381["configured"]["inherited_from"], "organization");
        let chat_8382 = rows
            .iter()
            .find(|r| r["person_id"] == "8382" && r["scope_kind"] == "personal_chat")
            .unwrap();
        assert_eq!(chat_8382["configured"]["origin"], "person");
        assert_eq!(chat_8382["observed"]["status"], "host_default");
        let members = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"team_members","project":"alpha"}}),
        )
        .unwrap();
        assert_eq!(members["total"], 1);
        assert_eq!(members["people"][0]["agent_id"], "8382");
        let cands = requests::tool(
            db,
            &json!({"request_id":key,"actor":actor,"tool":"chat_lookup","args":{"view":"candidates","project":"alpha"}}),
        )
        .unwrap();
        assert_eq!(cands["people"].as_array().unwrap().len(), 1);
        assert_eq!(cands["people"][0]["id"], "8383");
        let on_team: Vec<&str> = cands["already_on_team"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_str())
            .collect();
        assert!(on_team.contains(&"8381") && on_team.contains(&"8382"));
        assert!(cands["ineligible"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["reason"] == "reserved_secretary"));
        finish(db, &json!({"request_id":key,"answer":"done"})).unwrap();
        for (i, args) in [
            json!({"view":"progress","project":"alpha"}),
            json!({"view":"attention","project":"alpha"}),
            json!({"view":"decisions","project":"alpha"}),
            json!({"view":"reports","project":"alpha"}),
            json!({"view":"meetings","project":"alpha"}),
            json!({"view":"deliveries","project":"alpha"}),
            json!({"view":"briefing","project":"alpha"}),
            json!({"view":"groups","project":"alpha"}),
            json!({"view":"coordination"}),
        ]
        .into_iter()
        .enumerate()
        {
            let k = format!("gated-{i}");
            let r = tool_request(db, &k, "chat_lookup", &args);
            assert_eq!(
                r["state"], "waiting",
                "gated view {args} must require permission"
            );
        }
        let to = json!(addr_8382);
        let fp = list(db, &json!({"to":to})).unwrap()["model"]["fingerprint"].clone();
        reviewed_begin(
            db,
            &json!({"action":"personal.send","to":to,"request_id":"nonsec","text":"check","fingerprint":fp}),
        )
        .unwrap();
        launch(db, "nonsec").unwrap();
        for forbidden in [
            json!({"view":"people"}),
            json!({"view":"models"}),
            json!({"view":"projects"}),
            json!({"view":"staff_config"}),
            json!({"view":"candidates","project":"alpha"}),
            json!({"view":"coordination"}),
        ] {
            assert_eq!(
                requests::tool(
                    db,
                    &json!({"request_id":"nonsec","actor":"8382","tool":"chat_lookup","args":forbidden}),
                )
                .unwrap_err()
                .code(),
                "outside_appointment"
            );
        }
        let member_team = requests::tool(
            db,
            &json!({"request_id":"nonsec","actor":"8382","tool":"chat_lookup","args":{"view":"team_names","project":"alpha"}}),
        )
        .unwrap();
        assert_eq!(member_team["state"], "waiting");

        // Regression for PR #216 P1 & P2: non-empty group_memberships must hash cleanly
        // without tuple-key JSON panic, and people(role="person") must return idle unappointed staff.
        let alpha_uid = knowledge::uid(db, "alpha").unwrap();
        let list_g = groups::query(
            db,
            &json!({"action":"groups.list","project":"alpha","instance":alpha_uid}),
        )
        .unwrap();
        let roster_8381 = list_g["roster"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent_id"] == "8381")
            .unwrap()
            .clone();
        let g_plan = json!({"kind":"create","name":"Core","members":[{"agent_id":roster_8381["agent_id"],"identity":roster_8381["identity"],"appointment":roster_8381["appointment"]}]});
        {
            let tx = s.db.transaction().unwrap();
            let pre = groups::handle(
                &tx,
                &json!({"action":"groups.preview","project":"alpha","instance":alpha_uid,"version":list_g["version"],"plan":g_plan}),
            )
            .unwrap();
            groups::handle(
                &tx,
                &json!({"action":"groups.apply","project":"alpha","instance":alpha_uid,"version":list_g["version"],"plan":g_plan,"review_id":pre.value["review_id"],"request_id":"g-core-1"}),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let db = &s.db;
        let gkey = "dir-matrix-group";
        reviewed_begin(db, &message(db, gkey)).unwrap();
        launch(db, gkey).unwrap();
        let with_group = requests::tool(
            db,
            &json!({"request_id":gkey,"actor":actor,"tool":"chat_lookup","args":{"view":"staff_config","person":"8381"}}),
        )
        .unwrap();
        assert_eq!(with_group["state"], "verified");
        assert!(with_group["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["groups"] == json!(["Core"])));
        let unappointed = requests::tool(
            db,
            &json!({"request_id":gkey,"actor":actor,"tool":"chat_lookup","args":{"view":"people","role":"person"}}),
        )
        .unwrap();
        assert_eq!(unappointed["state"], "verified");
        assert!(unappointed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "8383"));
    }

    #[test]
    fn align_displayed_people_disambiguates_overlapping_names_and_homonyms() {
        let observed = vec![
            json!({"id":"8381","identity":"id-ann","name":"Ann","role":"member","view":"people","call_id":"c1"}),
            json!({"id":"8382","identity":"id-anna","name":"Anna","role":"leader","view":"people","call_id":"c1"}),
        ];
        let both = align_displayed_people(&observed, "1. Anna leads; 2. Ann assists.");
        assert_eq!(both[0]["id"], "8382");
        assert_eq!(both[0]["ordinal"], 1);
        assert_eq!(both[0]["mentioned"], true);
        assert_eq!(both[1]["id"], "8381");
        assert_eq!(both[1]["ordinal"], 2);
        assert_eq!(both[1]["mentioned"], true);

        let only_anna = align_displayed_people(&observed, "Anna is the only one active.");
        assert_eq!(only_anna[0]["id"], "8382");
        assert_eq!(only_anna[0]["mentioned"], true);
        assert_eq!(only_anna[1]["id"], "8381");
        assert_eq!(only_anna[1]["mentioned"], false);

        let cjk = vec![
            json!({"id":"8383","identity":"id-w1","name":"小王","role":"member","view":"people","call_id":"c2"}),
            json!({"id":"8384","identity":"id-w2","name":"小王子","role":"leader","view":"people","call_id":"c2"}),
        ];
        let cjk_order = align_displayed_people(&cjk, "依次是小王子、小王");
        assert_eq!(cjk_order[0]["id"], "8384");
        assert_eq!(cjk_order[1]["id"], "8383");

        let homonyms = vec![
            json!({"id":"8385","identity":"id-h1","name":"Alex","role":"member","view":"people","call_id":"c3"}),
            json!({"id":"8386","identity":"id-h2","name":"Alex","role":"member","view":"people","call_id":"c3"}),
        ];
        let dup = align_displayed_people(&homonyms, "Alex 和 Alex 都在");
        assert!(dup.iter().all(|r| r["ambiguous_order"] == true));
    }

    #[test]
    fn secretary_models_discovery_matching_and_uncertainty() {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();
        let key = "m59-discovery";
        begin(db, &message(db, key)).unwrap();
        launch(db, key).unwrap();

        let src_a = json!({"kind":"pi","source_id":"src-a","revision":1});
        let src_b = json!({"kind":"pi","source_id":"src-b","revision":1});
        let platform_one = json!({
            "installed": ["pi"],
            "sources": [
                {"alias": "pi-primary", "harness": "pi", "available": true, "source_ref": src_a}
            ]
        });

        // 1. Empty catalog: pass 1 asks for async discovery without recording a call yet.
        let plan = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash"},
                "platform": platform_one,
            }),
        )
        .unwrap();
        assert!(plan["model_discovery"]["targets"].is_array());
        assert_eq!(plan["model_discovery"]["targets"][0]["alias"], "pi-primary");

        // Pass 2 with complete discovery containing 3 Pi models including fixture/glm-5.3-flash.
        let pi_models = json!([
            {"provider":"fixture","id":"glm-5.3-flash","display_name":"glm-5.3-flash","selection":"fixture/glm-5.3-flash","current":false,"effort":{"kind":"parameter","levels":["low","medium"]}},
            {"provider":"fixture","id":"glm-5.3","display_name":"glm-5.3","selection":"fixture/glm-5.3","current":false,"effort":{"kind":"parameter","levels":["low","high"]}},
            {"provider":"fixture","id":"glm-5.4","display_name":"glm-5.4","selection":"fixture/glm-5.4","current":true,"effort":{"kind":"parameter","levels":["low","high"]}}
        ]);
        let mut p_discovered = platform_one.clone();
        p_discovered["discovery"] = json!([{
            "alias": "pi-primary",
            "harness": "pi",
            "source_ref": src_a,
            "response": {
                "harness": "pi",
                "host_version": "1.10.0",
                "scope": "complete",
                "truncated": false,
                "reason": null,
                "observed_ms": now_ms(),
                "verified_ms": null,
                "models": pi_models,
            }
        }]);
        for q in [
            "GLM5.3 Flash",
            "GLM-5.3-Flash",
            "glm-5.3-flash",
            "fixture/glm-5.3-flash",
        ] {
            let res = requests::tool(
                db,
                &json!({
                    "request_id": key,
                    "actor": actor,
                    "tool": "chat_lookup",
                    "args": {"view": "models", "harness": "pi", "query": q},
                    "platform": p_discovered,
                }),
            )
            .unwrap();
            assert_eq!(res["state"], "verified", "{q}: {res}");
            assert_eq!(res["empty_catalog"], true);
            assert!(res["verified_ms"].is_null());
            assert_eq!(
                res["match_result"]["match_state"], "unique_match",
                "{q}: {res}"
            );
            assert_eq!(
                res["match_result"]["unique"]["selection"],
                "fixture/glm-5.3-flash"
            );
            assert!(res["match_result"]["unique"]["candidate_ref"]
                .as_str()
                .is_some_and(|s| s.starts_with("cand-")));
            assert!(res["appointments_in_use"]
                .as_array()
                .is_some_and(|a| !a.is_empty()));
        }

        // Counter-examples: glm-5.3 matches ONLY glm-5.3; glm-5.4 matches ONLY glm-5.4; missing effort rejected.
        let m53 = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "glm-5.3"},
                "platform": p_discovered,
            }),
        )
        .unwrap();
        assert_eq!(m53["match_result"]["match_state"], "unique_match");
        assert_eq!(
            m53["match_result"]["unique"]["selection"],
            "fixture/glm-5.3"
        );

        let bad_effort = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash", "effort": "high"},
                "platform": p_discovered,
            }),
        )
        .unwrap();
        assert_eq!(
            bad_effort["match_result"]["match_state"],
            "effort_unsupported"
        );
        assert!(bad_effort["match_result"]["unique"].is_null());

        // 2. Truncated or timed-out discovery MUST NEVER claim unique_match or no_match!
        let mut p_trunc = platform_one.clone();
        p_trunc["discovery"] = json!([{
            "alias": "pi-primary",
            "harness": "pi",
            "source_ref": src_a,
            "response": {
                "harness": "pi",
                "scope": "partial",
                "truncated": true,
                "reason": "discovery_truncated",
                "observed_ms": now_ms(),
                "verified_ms": null,
                "models": pi_models,
            }
        }]);
        let trunc_res = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash", "refresh": true},
                "platform": p_trunc,
            }),
        )
        .unwrap();
        assert_eq!(trunc_res["incomplete"], true);
        assert_eq!(
            trunc_res["match_result"]["match_state"],
            "uncertain_incomplete_discovery"
        );
        assert!(trunc_res["match_result"]["unique"].is_null());

        // 3. Multi-source ambiguity when two available Pi sources both offer the same model.
        let p_two = json!({
            "installed": ["pi"],
            "sources": [
                {"alias": "pi-a", "harness": "pi", "available": true, "source_ref": src_a},
                {"alias": "pi-b", "harness": "pi", "available": true, "source_ref": src_b},
            ],
            "discovery": [
                {"alias": "pi-a", "harness": "pi", "source_ref": src_a, "response": {"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":pi_models}},
                {"alias": "pi-b", "harness": "pi", "source_ref": src_b, "response": {"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":pi_models}},
            ]
        });
        let ambig = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash", "refresh": true},
                "platform": p_two,
            }),
        )
        .unwrap();
        assert_eq!(
            ambig["match_result"]["match_state"],
            "ambiguous_multiple_sources"
        );
        assert!(ambig["match_result"]["unique"].is_null());

        // Explicit missing account never silently falls back to another source!
        let missing_acc_plan = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "account": "no-such-acct", "query": "GLM5.3 Flash"},
                "platform": platform_one,
            }),
        )
        .unwrap();
        assert_eq!(
            missing_acc_plan["model_discovery"]["targets"][0]["unavailable"],
            "model_source_unavailable"
        );

        // 4. Stale/disappeared source on pass 2 is rejected as model_source_unavailable.
        let p_gone = json!({
            "installed": ["pi"],
            "sources": [],
            "discovery": [{
                "alias": "pi-primary",
                "harness": "pi",
                "source_ref": src_a,
                "response": {"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":pi_models}
            }]
        });
        let gone_res = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash", "refresh": true},
                "platform": p_gone,
            }),
        )
        .unwrap();
        assert_eq!(gone_res["incomplete"], true);
        assert_eq!(
            gone_res["match_result"]["match_state"],
            "uncertain_incomplete_discovery"
        );

        // 5. Scene unsupported (agy_snapshot_requires_gemini).
        let p_scene = json!({
            "installed": ["agy"],
            "sources": [],
            "discovery": [{
                "alias": "host login",
                "harness": "agy",
                "source_ref": Value::Null,
                "response": {"harness":"agy","scope":"unsupported","truncated":false,"reason":"agy_snapshot_requires_gemini","observed_ms":now_ms(),"verified_ms":null,"models":[]}
            }]
        });
        let scene_res = requests::tool(
            db,
            &json!({
                "request_id": key,
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "agy", "scene": "snapshot", "query": "gemini-3.1-pro"},
                "platform": p_scene,
            }),
        )
        .unwrap();
        assert_eq!(
            scene_res["match_result"]["match_state"],
            "scene_unsupported"
        );

        // 6. Ordinary team member cannot use models discovery.
        let model_v = models::version(db).unwrap();
        models::write_model(db,&json!({"action":"create","version":model_v,"profile_id":"chat","name":"Chat","harness":"pi","model":"fixture/bench","request_id":"m59-chat"})).unwrap();
        profile::bind(db,&json!({"action":"personal.bind","scope":"default","version":0,"binding":{"profile_id":"chat","revision":1},"request_id":"m59-org"})).unwrap();
        let to = json!(address::person(db, "8382").unwrap().address);
        let fp = list(db, &json!({"to": to})).unwrap()["model"]["fingerprint"].clone();
        let member_req = json!({"action":"personal.send","to":to,"text":"models","request_id":"nonsec-models","fingerprint":fp});
        begin(db, &member_req).unwrap();
        launch(db, "nonsec-models").unwrap();
        assert_eq!(
            requests::tool(
                db,
                &json!({"request_id":"nonsec-models","actor":"8382","tool":"chat_lookup","args":{"view":"models","discover":true}})
            )
            .unwrap_err()
            .code(),
            "outside_appointment"
        );
    }

    #[test]
    fn models_view_marks_incomplete_when_sources_exceed_target_limit_and_budgets_large_responses() {
        let s = store();
        let db = &s.db;
        let actor = secretary_id(db).unwrap();

        // 1. 10 available Pi sources (> MAX_TARGETS=8): pass 1 reports omitted_targets=2,
        // pass 2 marks incomplete=true and refuses to claim unique_match.
        let sources: Vec<Value> = (0..10)
            .map(|i| {
                json!({
                    "alias": format!("pi-src-{i}"),
                    "harness": "pi",
                    "available": true,
                    "source_ref": {"kind": "private", "source_id": format!("src-{i}"), "revision": 1},
                })
            })
            .collect();
        let platform_many = json!({"installed": ["pi"], "sources": sources});
        let req = message(db, "m60-trunc-targets");
        begin(db, &req).unwrap();
        launch(db, "m60-trunc-targets").unwrap();

        let plan = requests::tool(
            db,
            &json!({
                "request_id": "m60-trunc-targets",
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash"},
                "platform": platform_many,
            }),
        )
        .unwrap();
        assert_eq!(
            plan["model_discovery"]["targets"].as_array().unwrap().len(),
            8
        );
        assert_eq!(plan["model_discovery"]["omitted_targets"], 2);

        let entries: Vec<Value> = (0..8)
            .map(|i| {
                let models = if i == 0 {
                    json!([{"provider":"fixture","id":"glm-5.3-flash","display_name":"glm-5.3-flash","selection":"fixture/glm-5.3-flash","current":true,"effort":{"kind":"parameter","levels":["low","medium","high"]}}])
                } else {
                    json!([])
                };
                json!({
                    "alias": format!("pi-src-{i}"),
                    "harness": "pi",
                    "source_ref": {"kind": "private", "source_id": format!("src-{i}"), "revision": 1},
                    "response": {"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":models}
                })
            })
            .collect();
        let pass2 = requests::tool(
            db,
            &json!({
                "request_id": "m60-trunc-targets",
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "GLM5.3 Flash"},
                "platform": {
                    "installed": ["pi"],
                    "sources": platform_many["sources"],
                    "discovery": {"entries": entries, "omitted_targets": 2},
                },
            }),
        )
        .unwrap();
        assert_eq!(pass2["incomplete"], true);
        assert_eq!(pass2["omitted_targets"], 2);
        assert_eq!(
            pass2["match_result"]["match_state"],
            "uncertain_incomplete_discovery"
        );
        assert!(pass2["match_result"]["unique"].is_null());

        // 2. Large saved catalog (30 profiles) + 8 sources x 24 models stays under 24 KiB.
        for i in 0..30 {
            let v = models::version(db).unwrap();
            models::write_model(
                db,
                &json!({
                    "action": "create",
                    "version": v,
                    "profile_id": format!("large-prof-{i:02}"),
                    "name": format!("Large Profile Display Name Number {i:02}"),
                    "harness": "pi",
                    "model": format!("fixture/large-model-variant-{i:02}"),
                    "request_id": format!("m60-large-{i}"),
                }),
            )
            .unwrap();
        }
        let big_models: Vec<Value> = (0..24)
            .map(|j| {
                json!({
                    "provider": "fixture-provider",
                    "id": format!("long-discovered-model-identifier-{j:02}"),
                    "display_name": format!("Long Discovered Model Display Name {j:02}"),
                    "selection": format!("fixture-provider/long-discovered-model-identifier-{j:02}"),
                    "current": j == 0,
                    "effort": {"kind":"parameter","levels":["low","medium","high"]},
                })
            })
            .collect();
        let big_entries: Vec<Value> = (0..8)
            .map(|i| {
                json!({
                    "alias": format!("pi-src-{i}"),
                    "harness": "pi",
                    "source_ref": {"kind": "private", "source_id": format!("src-{i}"), "revision": 1},
                    "response": {"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":big_models}
                })
            })
            .collect();
        let big_res = requests::tool(
            db,
            &json!({
                "request_id": "m60-trunc-targets",
                "actor": actor,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "discover": true, "refresh": true},
                "platform": {
                    "installed": ["pi"],
                    "sources": platform_many["sources"],
                    "discovery": {"entries": big_entries, "omitted_targets": 0},
                },
            }),
        )
        .unwrap();
        assert_eq!(big_res["state"], "verified");
        assert!(big_res.to_string().len() <= 24576);
        assert_eq!(big_res["total"], 30);
        assert!(big_res["saved_profiles_omitted"].as_u64().unwrap_or(0) > 0);
    }

    #[test]
    fn open_matters_track_failures_prefer_over_old_plan_and_survive_model_switch() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::CreateProject {
            name: "beta".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            for mut r in [
                json!({"action":"enable"}),
                json!({"action":"join","agent":"8381","harness":"codex"}),
                json!({"action":"leader","agent":"8381"}),
            ] {
                let p = Store::query_project(&tx, "beta").unwrap().unwrap();
                r["version"] = json!(Board::load(&tx, &p).unwrap().version);
                r["request_id"] = json!(mint_random_hex(8).unwrap());
                Store::work_tx(&tx, "beta", "0", &r, None).unwrap();
            }
            tx.commit().unwrap();
        }
        let db = &s.db;
        let actor = secretary_id(db).unwrap();

        // 1. Small talk creates zero open matters.
        let small = message(db, "m60-smalltalk");
        begin(db, &small).unwrap();
        launch(db, "m60-smalltalk").unwrap();
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"m60-smalltalk","attempt":1,"answer":"你好！"}),
        )
        .unwrap();
        let count: i64 = db
            .query_row("SELECT count(*) FROM chat_open_matters", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        // 2. Create & approve an older staffing plan on alpha with an available saved profile.
        let v = models::version(db).unwrap();
        models::write_model(
            db,
            &json!({
                "action":"create","version":v,"profile_id":"pi-ok","name":"Pi Ok",
                "harness":"pi","model":"fixture/glm-5.3","request_id":"m60-prof-ok"
            }),
        )
        .unwrap();
        let platform = json!({"installed":["pi"],"sources":[]});
        let p1_req = message(db, "m60-plan-alpha");
        begin(db, &p1_req).unwrap();
        launch(db, "m60-plan-alpha").unwrap();
        let waiting = requests::tool(
            db,
            &json!({
                "request_id":"m60-plan-alpha","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","model":"fixture/glm-5.3"},
                "platform":platform
            }),
        )
        .unwrap();
        assert_eq!(waiting["state"], "waiting");
        let plan_req_id = waiting["request"].as_str().unwrap().to_owned();
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"m60-plan-alpha","attempt":1,"answer":"请确认"}),
        )
        .unwrap();
        // Approve & complete via a mock done state on the open matter by cancelling or marking done.
        let auth = requests::decide(
            db,
            &json!({"action":"personal.decide","id":plan_req_id,"revision":1,"decision":"approve"}),
        )
        .unwrap();
        assert_eq!(auth["state"], "executing");
        // Mark request done via perform path? Simpler: check open matter recorded as waiting_decision, then cancel -> cancelled, OR simulate a completed older plan!
        db.execute(
            "UPDATE chat_requests SET state='done', receipt=?1 WHERE id=?2",
            params![
                json!({"state":"done","id":plan_req_id,"revision":1,"result":{"kind":"staffing","added":1}}).to_string(),
                plan_req_id
            ],
        )
        .unwrap();
        db.execute(
            "UPDATE chat_open_matters SET state='done', updated_ms=updated_ms-5000 WHERE request_id=?",
            [&plan_req_id],
        )
        .unwrap();
        db.execute(
            "UPDATE personal_turns SET status='done', body=json_remove(body,'$.waiting') WHERE request_id='m60-plan-alpha'",
            [],
        )
        .unwrap();

        let fail_platform = json!({"installed":["pi"],"sources":[],"discovery":[]});
        // 3. First failed proposal (standalone projectless, no compatible profile) records open matter.
        let mut f1 = message(db, "m60-fail-standalone");
        f1["text"] = json!("先单招一个用 Pi GLM5.3 Flash 的人");
        begin(db, &f1).unwrap();
        launch(db, "m60-fail-standalone").unwrap();
        let fail1 = requests::tool(
            db,
            &json!({
                "request_id":"m60-fail-standalone","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","count":1,"harness":"pi","model":"fixture/glm-5.3-flash"},
                "platform":fail_platform
            }),
        )
        .unwrap();
        assert_eq!(fail1["state"], "unavailable");
        assert_eq!(fail1["reason"], "no_compatible_profile");
        let matter1_id = fail1["matter_id"].as_str().unwrap().to_owned();

        // 4. Second failed proposal on project beta coexists alongside standalone matter.
        let fail2 = requests::tool(
            db,
            &json!({
                "request_id":"m60-fail-standalone","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"beta","count":1,"harness":"pi","model":"fixture/glm-5.3-flash"},
                "platform":fail_platform
            }),
        )
        .unwrap();
        assert_eq!(fail2["state"], "unavailable");
        let matter2_id = fail2["matter_id"].as_str().unwrap().to_owned();
        assert_ne!(matter1_id, matter2_id);

        // 5. chat_follow(action="status") without request prefers the newer unapproved open matter
        // over the older approved plan!
        let status = requests::tool(
            db,
            &json!({
                "request_id":"m60-fail-standalone","actor":actor,"tool":"chat_follow",
                "args":{"action":"status"}
            }),
        )
        .unwrap();
        assert_eq!(status["state"], "verified");
        assert_eq!(status["kind"], "open_matter");
        assert_eq!(status["matter"]["matter_id"], matter2_id);
        assert_eq!(status["matter"]["last_reason"], "no_compatible_profile");

        finish(
            db,
            &json!({"action":"personal.finish","request_id":"m60-fail-standalone","attempt":1,"answer":"缺少匹配实例"}),
        )
        .unwrap();

        // 6. Switch secretary's model (creates brand new session) and verify open_matters survives,
        // reports multiple_open_same_kind, flags stale_project_instance after beta is recreated,
        // and cross-session chat_follow(action="status", request=old_plan) still works.
        db.execute(
            "UPDATE project_instances SET uid='beta-recreated-uid' WHERE project='beta'",
            [],
        )
        .unwrap();
        s.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/other-model"},"version":1}))
            .unwrap();
        let db = &s.db;
        let after_switch = message(db, "m60-after-switch");
        begin(db, &after_switch).unwrap();
        let launched = launch(db, "m60-after-switch").unwrap();
        let om = &launched["open_matters"];
        assert_eq!(om["open"].as_array().unwrap().len(), 2);
        assert_eq!(om["multiple_open_same_kind"], json!(["staffing"]));
        let beta_matter = om["open"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["matter_id"] == matter2_id)
            .unwrap();
        assert_eq!(beta_matter["stale_project_instance"], true);

        // Cross-session status of older completed plan still succeeds.
        let old_status = requests::tool(
            db,
            &json!({
                "request_id":"m60-after-switch","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","request":plan_req_id}
            }),
        )
        .unwrap();
        assert_eq!(old_status["state"], "verified");
        assert_eq!(old_status["status"], "done");
        assert_eq!(old_status["result"]["added"], 1);

        // Dismiss standalone open matter with optimistic revision check.
        assert_eq!(
            requests::tool(
                db,
                &json!({
                    "request_id":"m60-after-switch","actor":actor,"tool":"chat_follow",
                    "args":{"action":"dismiss","matter_id":matter1_id,"revision":99}
                }),
            )
            .unwrap_err()
            .code(),
            "stale_matter_revision"
        );
        let dismissed = requests::tool(
            db,
            &json!({
                "request_id":"m60-after-switch","actor":actor,"tool":"chat_follow",
                "args":{"action":"dismiss","matter_id":matter1_id,"revision":1}
            }),
        )
        .unwrap();
        assert_eq!(dismissed["status"], "cancelled");

        // PR #218 P2: dismissed/cancelled matters are returned by status=cancelled & explicit matter_id status.
        let cancelled_list = requests::tool(
            db,
            &json!({
                "request_id":"m60-after-switch","actor":actor,"tool":"chat_follow",
                "args":{"action":"matters","status":"cancelled"}
            }),
        )
        .unwrap();
        assert_eq!(cancelled_list["closed"].as_array().unwrap().len(), 1);
        assert_eq!(cancelled_list["closed"][0]["matter_id"], matter1_id);
        let dismissed_status = requests::tool(
            db,
            &json!({
                "request_id":"m60-after-switch","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","matter_id":matter1_id}
            }),
        )
        .unwrap();
        assert_eq!(dismissed_status["state"], "verified");
        assert_eq!(dismissed_status["closed"][0]["matter_id"], matter1_id);

        let listed = requests::tool(
            db,
            &json!({
                "request_id":"m60-after-switch","actor":actor,"tool":"chat_follow",
                "args":{"action":"matters","project":"beta"}
            }),
        )
        .unwrap();
        assert_eq!(listed["open"].as_array().unwrap().len(), 1);
        assert_eq!(listed["open"][0]["matter_id"], matter2_id);
    }

    #[test]
    fn history_lookup_recalls_older_turns_without_leaking_restricted_replies_or_other_contacts() {
        let mut s = store();
        team(&mut s, "gamma");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();

        // Turn 1: restricted turn (made a lookup call) with a sensitive reply string.
        let mut t1 = message(db, "hist-t1");
        t1["text"] = json!("帮我查一下早期关键词 ALPHA-EARLY 的情况");
        begin(db, &t1).unwrap();
        launch(db, "hist-t1").unwrap();
        let l1 = requests::tool(
            db,
            &json!({"request_id":"hist-t1","actor":actor,"tool":"chat_lookup","args":{"view":"projects"}}),
        )
        .unwrap();
        assert_eq!(l1["state"], "verified");
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"hist-t1","attempt":1,"answer":"SECRET-RESTRICTED-REPLY-XYZ"}),
        )
        .unwrap();

        // Add 14 more plain turns so turn 1 falls outside the 12-turn rolling window.
        for i in 2..=15 {
            let key = format!("hist-t{i}");
            let mut req = message(db, &key);
            req["text"] = json!(format!("普通闲聊第 {i} 轮"));
            begin(db, &req).unwrap();
            launch(db, &key).unwrap();
            finish(
                db,
                &json!({"action":"personal.finish","request_id":key,"attempt":1,"answer":format!("回复 {i}")}),
            )
            .unwrap();
        }

        // Add a turn for another contact (8382, already created by team()) so we can prove strict thread isolation.
        let v = models::version(db).unwrap();
        models::write_model(
            db,
            &json!({"action":"create","version":v,"profile_id":"chat","name":"Chat","harness":"pi","model":"fixture/bench","request_id":"hist-chat"}),
        )
        .unwrap();
        profile::bind(
            db,
            &json!({"action":"personal.bind","scope":"default","version":0,"binding":{"profile_id":"chat","revision":1},"request_id":"hist-bind"}),
        )
        .unwrap();
        let to_member = json!(address::person(db, "8382").unwrap().address);
        let mfp = list(db, &json!({"to": to_member})).unwrap()["model"]["fingerprint"].clone();
        let mreq = json!({"action":"personal.send","to":to_member,"text":"OTHER-CONTACT-PRIVATE-MSG","request_id":"member-t1","fingerprint":mfp});
        begin(db, &mreq).unwrap();
        launch(db, "member-t1").unwrap();
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"member-t1","attempt":1,"answer":"MEMBER-PRIVATE-REPLY"}),
        )
        .unwrap();

        // Turn 16: rolling history has only 12 entries (missing hist-t1),
        // while chat_lookup(view="history") retrieves hist-t1 directly with zero prompt.
        let mut t16 = message(db, "hist-t16");
        t16["text"] = json!("回顾一下最早那轮");
        begin(db, &t16).unwrap();
        let launched = launch(db, "hist-t16").unwrap();
        assert_eq!(launched["history"].as_array().unwrap().len(), 12);
        assert!(!launched["history"].to_string().contains("ALPHA-EARLY"));

        let by_turn = requests::tool(
            db,
            &json!({"request_id":"hist-t16","actor":actor,"tool":"chat_lookup","args":{"view":"history","turn":"hist-t1"}}),
        )
        .unwrap();
        assert_eq!(by_turn["state"], "verified");
        assert_eq!(by_turn["total"], 1);
        assert_eq!(by_turn["items"][0]["turn"], "hist-t1");
        assert!(by_turn["items"][0]["reply"].is_null());
        assert_eq!(
            by_turn["items"][0]["reply_withheld"],
            "verifiable_references_only"
        );
        assert!(!by_turn.to_string().contains("SECRET-RESTRICTED-REPLY-XYZ"));

        // Searching by restricted reply text returns 0 matches (no search oracle leak!).
        let oracle = requests::tool(
            db,
            &json!({"request_id":"hist-t16","actor":actor,"tool":"chat_lookup","args":{"view":"history","query":"SECRET-RESTRICTED-REPLY-XYZ"}}),
        )
        .unwrap();
        assert_eq!(oracle["total"], 0);

        // Searching by sanitized user prompt finds hist-t1, and never finds member-t1.
        let by_query = requests::tool(
            db,
            &json!({"request_id":"hist-t16","actor":actor,"tool":"chat_lookup","args":{"view":"history","query":"ALPHA-EARLY"}}),
        )
        .unwrap();
        assert_eq!(by_query["total"], 1);
        assert_eq!(by_query["items"][0]["turn"], "hist-t1");

        let cross_contact = requests::tool(
            db,
            &json!({"request_id":"hist-t16","actor":actor,"tool":"chat_lookup","args":{"view":"history","query":"OTHER-CONTACT-PRIVATE-MSG"}}),
        )
        .unwrap();
        assert_eq!(cross_contact["total"], 0);

        // Non-secretary cannot access history view.
        let mreq2 = json!({"action":"personal.send","to":to_member,"text":"check","request_id":"member-t2","fingerprint":mfp});
        begin(db, &mreq2).unwrap();
        launch(db, "member-t2").unwrap();
        assert_eq!(
            requests::tool(
                db,
                &json!({"request_id":"member-t2","actor":"8382","tool":"chat_lookup","args":{"view":"history"}})
            )
            .unwrap_err()
            .code(),
            "outside_appointment"
        );
    }

    #[test]
    fn empty_catalog_staffing_supports_colloquial_discovery_explicit_choice_list_and_idempotent_profile_apply(
    ) {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();
        assert_eq!(models::version(db).unwrap(), 0);
        let src_ref = Value::Null;
        let pi_models = json!([
            {"provider":"fixture","id":"glm-5.3-flash","display_name":"glm-5.3-flash","selection":"fixture/glm-5.3-flash","current":false,"effort":{"kind":"parameter","levels":["low","medium","high"]}},
            {"provider":"fixture","id":"glm-5.3","display_name":"glm-5.3","selection":"fixture/glm-5.3","current":true,"effort":{"kind":"parameter","levels":["low","medium","high"]}},
            {"provider":"fixture","id":"glm-5.4","display_name":"glm-5.4","selection":"fixture/glm-5.4","current":false,"effort":{"kind":"parameter","levels":["low","high"]}}
        ]);
        let platform_base = json!({
            "installed": ["pi"],
            "sources": [],
        });
        let platform_disc = json!({
            "installed": ["pi"],
            "sources": [],
            "discovery": {"entries": [{
                "alias":"host login","harness":"pi","source_ref":src_ref,
                "response":{"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":pi_models}
            }], "omitted_targets": 0}
        });

        // 1. Empty catalog + colloquial "GLM5.3 Flash": pass 1 requests discovery, pass 2 proposes consolidated plan with 0 DB writes.
        let mut req1 = message(db, "m61-t1");
        req1["text"] = json!("给 alpha 新招一个用 Pi、GLM5.3 Flash 的人");
        begin(db, &req1).unwrap();
        launch(db, "m61-t1").unwrap();
        let pass1 = requests::tool(
            db,
            &json!({
                "request_id":"m61-t1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","model":"GLM5.3 Flash"},
                "platform":platform_base
            }),
        )
        .unwrap();
        assert!(pass1["model_discovery"]["targets"].is_array());
        let pass2 = requests::tool(
            db,
            &json!({
                "request_id":"m61-t1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","model":"GLM5.3 Flash"},
                "platform":platform_disc
            }),
        )
        .unwrap();
        assert_eq!(pass2["state"], "waiting");
        // Preview MUST NOT write any profile or agent!
        assert_eq!(models::version(db).unwrap(), 0);
        let draft1_id = pass2["request"].as_str().unwrap().to_owned();
        let draft1 =
            requests::inspect(db, &json!({"action":"personal.request","id":draft1_id})).unwrap();
        assert_eq!(
            draft1["effect"]["create_profiles"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            draft1["effect"]["create_profiles"][0]["model"],
            "fixture/glm-5.3-flash"
        );
        assert_eq!(
            draft1["effect"]["create_profiles"][0]["account"],
            "host login"
        );
        finish(db, &json!({"action":"personal.finish","request_id":"m61-t1","attempt":1,"answer":"请核对"})).unwrap();

        // 2. Human edits draft1 with "先新建，我选吧" -> choose_model=true ALWAYS returns versioned choice list annotating Flash.
        let edited = requests::decide(
            db,
            &json!({"action":"personal.decide","id":draft1_id,"revision":1,"decision":"edit","text":"先新建，我选吧"}),
        )
        .unwrap();
        assert_eq!(edited["state"], "superseded");
        launch_round(db, "m61-t1", Some(1)).unwrap();
        let choose = requests::tool(
            db,
            &json!({
                "request_id":"m61-t1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","model":"GLM5.3 Flash","choose_model":true},
                "platform":platform_disc
            }),
        )
        .unwrap();
        assert_eq!(choose["state"], "waiting");
        let q_id = choose["request"].as_str().unwrap().to_owned();
        let q = requests::inspect(db, &json!({"action":"personal.request","id":q_id})).unwrap();
        assert_eq!(q["kind"], "question");
        let list_version = q["list_version"].as_str().unwrap().to_owned();
        assert!(list_version.starts_with("ml-"));
        let opts = q["choice_options"].as_array().unwrap();
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0]["selection"], "fixture/glm-5.3-flash");
        assert_eq!(opts[0]["mentioned"], true);
        assert!(q["choices"][0].as_str().unwrap().contains("上次提及"));
        let second_ref = opts[1]["candidate_ref"].as_str().unwrap().to_owned();
        let second_sel = opts[1]["selection"].as_str().unwrap().to_owned();
        assert_ne!(second_sel, "fixture/glm-5.3-flash");
        finish(db, &json!({"action":"personal.finish","request_id":"m61-t1","attempt":2,"answer":"请选模型"})).unwrap();

        // 3. Human picks option #2 -> records selected_option & list_version, ZERO DB writes!
        let ans = requests::decide(
            db,
            &json!({"action":"personal.decide","id":q_id,"revision":2,"decision":"answer","choices":[2]}),
        )
        .unwrap();
        assert_eq!(ans["state"], "answered");
        assert_eq!(models::version(db).unwrap(), 0);
        let resumed = launch_round(db, "m61-t1", Some(2)).unwrap();
        assert_eq!(
            resumed["continuation"]["selected_option"]["candidate_ref"],
            second_ref
        );
        assert_eq!(resumed["continuation"]["list_version"], list_version);

        // Stale choice_list_version triggers a refreshed choice list instead of silently applying.
        let stale = requests::tool(
            db,
            &json!({
                "request_id":"m61-t1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","candidate_ref":second_ref,"choice_list_version":"ml-stale000000"},
                "platform":platform_disc
            }),
        )
        .unwrap();
        assert_eq!(stale["state"], "waiting");
        let stale_q = requests::inspect(
            db,
            &json!({"action":"personal.request","id":stale["request"]}),
        )
        .unwrap();
        assert_eq!(stale_q["kind"], "question");
        assert!(stale_q["question"].as_str().unwrap().contains("refreshed"));
        // Cancel stale question cleanly so we can submit the valid versioned choice.
        finish(db, &json!({"action":"personal.finish","request_id":"m61-t1","attempt":3,"answer":"已刷新"})).unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":stale["request"],"revision":3,"decision":"cancel"}),
        )
        .unwrap();

        // 4. Fresh turn submitting valid candidate_ref + choice_list_version produces consolidated review,
        // and approving executes multi-pass profile creation + agent issuance + team join idempotently!
        let mut req2 = message(db, "m61-t2");
        req2["text"] = json!("就第二个");
        begin(db, &req2).unwrap();
        launch(db, "m61-t2").unwrap();
        let draft2_wait = requests::tool(
            db,
            &json!({
                "request_id":"m61-t2","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","candidate_ref":second_ref,"choice_list_version":list_version},
                "platform":platform_disc
            }),
        )
        .unwrap();
        assert_eq!(draft2_wait["state"], "waiting");
        assert_eq!(models::version(db).unwrap(), 0);
        let draft2_id = draft2_wait["request"].as_str().unwrap().to_owned();
        let draft2 =
            requests::inspect(db, &json!({"action":"personal.request","id":draft2_id})).unwrap();
        assert_eq!(draft2["effect"]["create_profiles"][0]["model"], second_sel);
        let new_agent_id = draft2["effect"]["people"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let new_profile_id = draft2["effect"]["create_profiles"][0]["profile_id"]
            .as_str()
            .unwrap()
            .to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"m61-t2","attempt":1,"answer":"请确认"})).unwrap();

        // Approve draft2 -> Pass 1 saves profile & asks to issue agent; Pass 2 issues agent; Pass 3 joins team!
        let auth = requests::decide(
            db,
            &json!({"action":"personal.decide","id":draft2_id,"revision":1,"decision":"approve"}),
        )
        .unwrap();
        assert_eq!(auth["state"], "executing");
        // Pass 1 (without platform["discovery"] — executing re-entry must not require external discovery!).
        let p1 = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":draft2_id,"platform":platform_base,"confirmed":[],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p1["issue"]["id"], new_agent_id);
        // Profile is now saved ONCE!
        assert_eq!(models::version(&s.db).unwrap(), 1);
        assert_eq!(
            models::list(&s.db, 1).unwrap()["profiles"][0]["profile_id"],
            new_profile_id
        );
        // Simulate crash & retry of Pass 1 (still before issue): MUST NOT duplicate profile or fail on catalog version!
        let p1_retry = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":draft2_id,"platform":platform_base,"confirmed":[],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p1_retry["issue"]["id"], new_agent_id);
        assert_eq!(models::version(&s.db).unwrap(), 1);

        // Pass 2: issue agent!
        let p2 = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":draft2_id,"phase":"issue","issue_id":new_agent_id,
                    "token_hash":sha256_hex("tok"),"credentials_path":"/unused/cred.json",
                    "platform":platform_base,"confirmed":[],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p2["id"], new_agent_id);

        // Pass 3: confirm & join team!
        let p3 = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":draft2_id,"platform":platform_base,"confirmed":[new_agent_id],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p3["state"], "done");
        assert_eq!(p3["result"]["created"], 1);
        assert_eq!(p3["result"]["joined"], 1);
        assert_eq!(
            p3["result"]["profiles_created"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            p3["result"]["profiles_created"][0]["profile_id"],
            new_profile_id
        );
        assert_eq!(models::version(&s.db).unwrap(), 1);
        assert_eq!(
            models::list(&s.db, 1).unwrap()["profiles"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // Replay after done returns exact same receipt without re-executing!
        let replay = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":draft2_id,"platform":platform_base,"confirmed":[new_agent_id],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(replay["state"], "done");
        assert_eq!(models::version(&s.db).unwrap(), 1);
    }

    #[test]
    fn candidate_ref_reusing_saved_profile_approves_without_discovery_and_independent_drafts_do_not_supersede(
    ) {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();
        // Pre-save a profile matching fixture/glm-5.3-flash.
        models::write_model(
            db,
            &json!({
                "action":"create","version":0,"profile_id":"saved-flash","name":"Saved Flash",
                "harness":"pi","model":"fixture/glm-5.3-flash","request_id":"m61-saved-flash"
            }),
        )
        .unwrap();
        let pi_models = json!([
            {"provider":"fixture","id":"glm-5.3-flash","display_name":"glm-5.3-flash","selection":"fixture/glm-5.3-flash","current":true,"effort":{"kind":"parameter","levels":["low","high"]}}
        ]);
        let platform_base = json!({"installed":["pi"],"sources":[]});
        let platform_disc = json!({
            "installed":["pi"],"sources":[],
            "discovery":{"entries":[{
                "alias":"host login","harness":"pi","source_ref":Value::Null,
                "response":{"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":pi_models}
            }],"omitted_targets":0}
        });

        // 1. User runs choose_model=true even though saved-flash exists -> picks option 1 -> plan reuses saved-flash (no create_profiles).
        let req1 = message(db, "m61-saved-t1");
        begin(db, &req1).unwrap();
        launch(db, "m61-saved-t1").unwrap();
        let q_wait = requests::tool(
            db,
            &json!({
                "request_id":"m61-saved-t1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","choose_model":true},
                "platform":platform_disc
            }),
        )
        .unwrap();
        let q = requests::inspect(
            db,
            &json!({"action":"personal.request","id":q_wait["request"]}),
        )
        .unwrap();
        let cref = q["choice_options"][0]["candidate_ref"]
            .as_str()
            .unwrap()
            .to_owned();
        let lv = q["list_version"].as_str().unwrap().to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"m61-saved-t1","attempt":1,"answer":"请选"})).unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":q["id"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        launch_round(db, "m61-saved-t1", Some(1)).unwrap();
        let plan_wait = requests::tool(
            db,
            &json!({
                "request_id":"m61-saved-t1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","candidate_ref":cref,"choice_list_version":lv},
                "platform":platform_disc
            }),
        )
        .unwrap();
        let plan_id = plan_wait["request"].as_str().unwrap().to_owned();
        let plan =
            requests::inspect(db, &json!({"action":"personal.request","id":plan_id})).unwrap();
        assert!(plan["effect"].get("create_profiles").is_none());
        assert_eq!(
            plan["effect"]["people"][0]["runtime"]["binding"]["profile_id"],
            "saved-flash"
        );
        let new_id = plan["effect"]["people"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"m61-saved-t1","attempt":2,"answer":"请确认"})).unwrap();

        // Approve & execute WITHOUT platform["discovery"] -> MUST succeed cleanly (no plan_conditions_changed)!
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":plan_id,"revision":2,"decision":"approve"}),
        )
        .unwrap();
        let p1 = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":plan_id,"platform":platform_base,"confirmed":[],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p1["issue"]["id"], new_id);
        let p2 = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":plan_id,"phase":"issue","issue_id":new_id,
                    "token_hash":sha256_hex("tok2"),"credentials_path":"/unused/cred2.json",
                    "platform":platform_base,"confirmed":[],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p2["id"], new_id);
        let p3 = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action":"personal.perform","id":plan_id,"platform":platform_base,"confirmed":[new_id],"resume":false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(p3["state"], "done");
        assert_eq!(p3["result"]["created"], 1);
        assert_eq!(p3["result"]["joined"], 1);
        assert_eq!(models::version(&s.db).unwrap(), 1);

        // 2. Two independent standalone hiring drafts in separate turns MUST NOT supersede each other.
        let db = &s.db;
        let r_a = message(db, "m61-indep-a");
        begin(db, &r_a).unwrap();
        launch(db, "m61-indep-a").unwrap();
        let w_a = requests::tool(
            db,
            &json!({
                "request_id":"m61-indep-a","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","count":1,"harness":"pi","model":"fixture/glm-5.3-flash"},
                "platform":platform_base
            }),
        )
        .unwrap();
        let id_a = w_a["request"].as_str().unwrap().to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"m61-indep-a","attempt":1,"answer":"方案A"})).unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":id_a,"revision":1,"decision":"defer"}),
        )
        .unwrap();

        let r_b = message(db, "m61-indep-b");
        begin(db, &r_b).unwrap();
        launch(db, "m61-indep-b").unwrap();
        let w_b = requests::tool(
            db,
            &json!({
                "request_id":"m61-indep-b","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","count":1,"harness":"pi","model":"fixture/glm-5.3-flash"},
                "platform":platform_base
            }),
        )
        .unwrap();
        let id_b = w_b["request"].as_str().unwrap().to_owned();
        assert_ne!(id_a, id_b);
        let req_a_after =
            requests::inspect(db, &json!({"action":"personal.request","id":id_a})).unwrap();
        assert_eq!(req_a_after["state"], "deferred");
        let req_b_after =
            requests::inspect(db, &json!({"action":"personal.request","id":id_b})).unwrap();
        assert!(req_b_after.get("replaces").is_none());
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"m61-indep-b","attempt":1,"answer":"方案B"}),
        )
        .unwrap();

        // 3. PR #220 P2 regression: a profile named "GLM5.3 Flash" whose actual model is
        // "fixture/glm-5.4" MUST NOT match a model query for "GLM5.3 Flash".
        let ver = models::version(db).unwrap();
        models::write_model(
            db,
            &json!({
                "action":"create","version":ver,"profile_id":"misleading-name","name":"GLM5.3 Flash",
                "harness":"pi","model":"fixture/glm-5.4","request_id":"m63-misleading"
            }),
        )
        .unwrap();
        let req_c = message(db, "m63-misleading-check");
        begin(db, &req_c).unwrap();
        launch(db, "m63-misleading-check").unwrap();
        let lookup_res = requests::tool(
            db,
            &json!({
                "request_id":"m63-misleading-check","actor":actor,"tool":"chat_lookup",
                "args":{"view":"models","harness":"pi","query":"GLM5.3 Flash","discover":false},
                "platform":platform_base
            }),
        )
        .unwrap();
        let matched_ids: Vec<&str> = lookup_res["match_result"]["saved_matches"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["profile"].as_str())
            .collect();
        assert_eq!(matched_ids, vec!["saved-flash"]);
    }

    #[test]
    fn open_matters_never_exposes_local_paths_from_choices_or_completed_steps() {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;

        let req1 = message(db, "m63-path-1");
        begin(db, &req1).unwrap();
        let turn1 = launch(db, "m63-path-1").unwrap();
        matters::record_proposal_outcome(
            db,
            &turn1,
            "chat_import",
            &json!({"project": "alpha"}),
            matters::ProposalOutcome::Clarifying {
                request_id: "CR-LOCAL-CHOICE".into(),
                question: json!({
                    "question": "请选择本机来源",
                    "local_choices": true,
                    "choices": ["/home/alice/secret-repo-a", "/home/alice/secret-repo-b"]
                }),
                project: None,
            },
        )
        .unwrap();
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"m63-path-1","attempt":1,"answer":"请选择来源"}),
        )
        .unwrap();

        let req2 = message(db, "m63-path-2");
        begin(db, &req2).unwrap();
        let turn2 = launch(db, "m63-path-2").unwrap();
        matters::record_proposal_outcome(
            db,
            &turn2,
            "chat_delivery",
            &json!({"project": "alpha"}),
            matters::ProposalOutcome::Planned {
                request_id: "CR-DELIVERY-DONE".into(),
                review_id: "RV-DELIVERY-1".into(),
                effect: json!({"kind": "delivery", "target": {"project": "alpha"}}),
                project: None,
                replaces: None,
            },
        )
        .unwrap();
        matters::sync_decision(
            db,
            &json!({"id": "CR-DELIVERY-DONE", "revision": 1}),
            "done",
            &json!({
                "completed": [{"kind": "delivery", "destination": "/home/alice/private-output.tar"}],
                "result": {"delivery": "DLV-1", "status": "SUCCEEDED", "method": "archive"}
            }),
        )
        .unwrap();
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"m63-path-2","attempt":1,"answer":"交付完成"}),
        )
        .unwrap();

        let req3 = message(db, "m63-path-3");
        begin(db, &req3).unwrap();
        let turn3 = launch(db, "m63-path-3").unwrap();
        let wire = turn3["open_matters"].to_string();
        assert!(!wire.contains("/home/alice"), "local path leaked: {wire}");
        assert!(!wire.contains("secret-repo"), "local repo leaked: {wire}");
        assert!(
            !wire.contains("private-output.tar"),
            "delivery path leaked: {wire}"
        );
        assert_eq!(
            turn3["open_matters"]["open"][0]["option_order"],
            json!([
                {"ordinal": 1, "local_choice": true},
                {"ordinal": 2, "local_choice": true}
            ])
        );
        assert_eq!(
            turn3["open_matters"]["recent_done"][0]["receipt_ref"]["completed_steps"],
            1
        );
        assert!(turn3["open_matters"]["recent_done"][0]["receipt_ref"]
            .get("completed")
            .is_none());
    }

    #[test]
    fn independent_choose_model_requests_do_not_supersede_prior_deferred_draft_and_models_pagination_ignores_discovery_timestamps(
    ) {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();

        let pi_models = json!([
            {"provider":"fixture","id":"glm-5.3-flash","display_name":"glm-5.3-flash","selection":"fixture/glm-5.3-flash","current":false,"effort":{"kind":"parameter","levels":["low","high"]}},
            {"provider":"fixture","id":"glm-5.3","display_name":"glm-5.3","selection":"fixture/glm-5.3","current":true,"effort":{"kind":"parameter","levels":["low","high"]}}
        ]);
        let disc_at = |ts: i64| {
            json!({
                "installed": ["pi"],
                "sources": [],
                "discovery": {"entries": [{
                    "alias":"host login","harness":"pi","source_ref":Value::Null,
                    "response":{"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":ts,"verified_ms":null,"models":pi_models}
                }], "omitted_targets": 0}
            })
        };

        // 1. Two independent choose_model requests in the same session + project with identical options:
        //    completing the second choice MUST NOT supersede the first deferred draft.
        let r1 = message(db, "p2-choose-1");
        begin(db, &r1).unwrap();
        launch(db, "p2-choose-1").unwrap();
        let q1_w = requests::tool(
            db,
            &json!({
                "request_id":"p2-choose-1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","choose_model":true},
                "platform":disc_at(1000)
            }),
        )
        .unwrap();
        let q1 = requests::inspect(
            db,
            &json!({"action":"personal.request","id":q1_w["request"]}),
        )
        .unwrap();
        let lv1 = q1["list_version"].as_str().unwrap().to_owned();
        let ref1 = q1["choice_options"][0]["candidate_ref"]
            .as_str()
            .unwrap()
            .to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"p2-choose-1","attempt":1,"answer":"选1"})).unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":q1["id"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        launch_round(db, "p2-choose-1", Some(1)).unwrap();
        let d1_w = requests::tool(
            db,
            &json!({
                "request_id":"p2-choose-1","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","candidate_ref":ref1,"choice_list_version":lv1},
                "platform":disc_at(1001)
            }),
        )
        .unwrap();
        let d1_id = d1_w["request"].as_str().unwrap().to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"p2-choose-1","attempt":2,"answer":"草案1"})).unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":d1_id,"revision":2,"decision":"defer"}),
        )
        .unwrap();

        let r2 = message(db, "p2-choose-2");
        begin(db, &r2).unwrap();
        launch(db, "p2-choose-2").unwrap();
        let q2_w = requests::tool(
            db,
            &json!({
                "request_id":"p2-choose-2","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","choose_model":true},
                "platform":disc_at(1002)
            }),
        )
        .unwrap();
        let q2 = requests::inspect(
            db,
            &json!({"action":"personal.request","id":q2_w["request"]}),
        )
        .unwrap();
        let lv2 = q2["list_version"].as_str().unwrap().to_owned();
        assert_ne!(
            lv1, lv2,
            "independent choice lists must not share a version token"
        );
        let ref2 = q2["choice_options"][0]["candidate_ref"]
            .as_str()
            .unwrap()
            .to_owned();
        finish(db, &json!({"action":"personal.finish","request_id":"p2-choose-2","attempt":1,"answer":"选2"})).unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":q2["id"],"revision":1,"decision":"answer","choices":[1]}),
        )
        .unwrap();
        launch_round(db, "p2-choose-2", Some(1)).unwrap();
        let d2_w = requests::tool(
            db,
            &json!({
                "request_id":"p2-choose-2","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","candidate_ref":ref2,"choice_list_version":lv2},
                "platform":disc_at(1003)
            }),
        )
        .unwrap();
        let d2_id = d2_w["request"].as_str().unwrap().to_owned();
        assert_ne!(d1_id, d2_id);
        let d1_after =
            requests::inspect(db, &json!({"action":"personal.request","id":d1_id})).unwrap();
        assert_eq!(
            d1_after["state"], "deferred",
            "independent second hiring request must not supersede deferred draft 1"
        );
        let d2_after =
            requests::inspect(db, &json!({"action":"personal.request","id":d2_id})).unwrap();
        assert!(d2_after.get("replaces").is_none());
        finish(db, &json!({"action":"personal.finish","request_id":"p2-choose-2","attempt":2,"answer":"草案2"})).unwrap();

        // 2. Multi-page view='models' with discover=true MUST keep pagination cursor valid
        //    even when discovery returns a fresher observed_ms on page 2.
        for i in 0..14 {
            let v = models::version(db).unwrap();
            models::write_model(
                db,
                &json!({
                    "action":"create","version":v,
                    "profile_id":format!("pi-page-{i:02}"),
                    "name":format!("Pi Page {i:02}"),
                    "harness":"pi","model":format!("fixture/m-{i:02}"),
                    "request_id":format!("p2-page-prof-{i:02}")
                }),
            )
            .unwrap();
        }
        let r3 = message(db, "p2-models-page");
        begin(db, &r3).unwrap();
        launch(db, "p2-models-page").unwrap();
        let page1 = requests::tool(
            db,
            &json!({
                "request_id":"p2-models-page","actor":actor,"tool":"chat_lookup",
                "args":{"view":"models","harness":"pi","discover":true},
                "platform":disc_at(2000)
            }),
        )
        .unwrap();
        assert_eq!(page1["state"], "verified");
        let cursor = page1["cursor"].clone();
        assert!(
            cursor.is_object(),
            "expected cursor for 14 saved profiles: {page1}"
        );
        let page2 = requests::tool(
            db,
            &json!({
                "request_id":"p2-models-page","actor":actor,"tool":"chat_lookup",
                "args":{"view":"models","harness":"pi","discover":true,"cursor":cursor},
                "platform":disc_at(9999)
            }),
        )
        .unwrap();
        assert_eq!(page2["state"], "verified");
        assert_eq!(page1["items"].as_array().unwrap().len(), 12);
        assert_eq!(page2["items"].as_array().unwrap().len(), 2);
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"p2-models-page","attempt":1,"answer":"分页完成"}),
        )
        .unwrap();

        // 3. Expired or revoked plan matters can be dismissed cleanly while active drafts cannot.
        let r4 = message(db, "p2-expire-dismiss");
        begin(db, &r4).unwrap();
        launch(db, "p2-expire-dismiss").unwrap();
        let w4 = requests::tool(
            db,
            &json!({
                "request_id":"p2-expire-dismiss","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","model":"fixture/m-00"},
                "platform":json!({"installed":["pi"],"sources":[]})
            }),
        )
        .unwrap();
        let req4_id = w4["request"].as_str().unwrap().to_owned();
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"p2-expire-dismiss","attempt":1,"answer":"请核对"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"action":"personal.decide","id":req4_id,"revision":1,"decision":"defer"}),
        )
        .unwrap();
        let matter4_id: String = db
            .query_row(
                "SELECT id FROM chat_open_matters WHERE request_id=?",
                [&req4_id],
                |r| r.get(0),
            )
            .unwrap();
        let r5 = message(db, "p2-expire-check");
        begin(db, &r5).unwrap();
        launch(db, "p2-expire-check").unwrap();
        // Still active -> dismiss MUST fail with use_withdraw_for_active_request.
        assert_eq!(
            requests::tool(
                db,
                &json!({
                    "request_id":"p2-expire-check","actor":actor,"tool":"chat_follow",
                    "args":{"action":"dismiss","matter_id":matter4_id}
                }),
            )
            .unwrap_err()
            .code(),
            "use_withdraw_for_active_request"
        );
        // Expire the pending request -> syncs matter to open and allows dismissal.
        db.execute(
            "UPDATE chat_requests SET expires_ms=1 WHERE id=?",
            [&req4_id],
        )
        .unwrap();
        requests::expire(db).unwrap();
        let after_exp: (String, i64) = db
            .query_row(
                "SELECT state, revision FROM chat_open_matters WHERE id=?",
                [&matter4_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(after_exp.0, "open");
        let dismissed = requests::tool(
            db,
            &json!({
                "request_id":"p2-expire-check","actor":actor,"tool":"chat_follow",
                "args":{"action":"dismiss","matter_id":matter4_id,"revision":after_exp.1}
            }),
        )
        .unwrap();
        assert_eq!(dismissed["status"], "cancelled");

        // Even if a waiting_decision matter's request became revoked without expire(), dismiss succeeds.
        db.execute(
            "UPDATE chat_requests SET state='revoked' WHERE id=?",
            [&d1_id],
        )
        .unwrap();
        let d1_matter_id: String = db
            .query_row(
                "SELECT id FROM chat_open_matters WHERE request_id=?",
                [&d1_id],
                |r| r.get(0),
            )
            .unwrap();
        let dismissed_revoked = requests::tool(
            db,
            &json!({
                "request_id":"p2-expire-check","actor":actor,"tool":"chat_follow",
                "args":{"action":"dismiss","matter_id":d1_matter_id}
            }),
        )
        .unwrap();
        assert_eq!(dismissed_revoked["status"], "cancelled");
    }

    #[test]
    fn b1_b2_follow_scope_intersection_recreation_and_provenanced_shared_links() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::CreateProject {
            name: "beta".into(),
            location: "/unused-beta".into(),
            hub_git_path: "/unused-beta".into(),
        })
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            for mut r in [
                json!({"action":"enable"}),
                json!({"action":"join","agent":"8381","harness":"codex"}),
                json!({"action":"leader","agent":"8381"}),
            ] {
                let p = Store::query_project(&tx, "beta").unwrap().unwrap();
                let b = Board::load(&tx, &p).unwrap();
                r["version"] = json!(b.version);
                r["expected_instance"] = json!(knowledge::uid(&tx, "beta").unwrap());
                r["request_id"] = json!(mint_random_hex(8).unwrap());
                Store::work_tx(&tx, "beta", "0", &r, None).unwrap();
            }
            tx.commit().unwrap();
        }
        // Seed unrelated shared tracking matters ("差旅", "发票") on alpha.
        s.secretary(
            &json!({"action":"track","project":"alpha","request_id":"tr-travel","text":"跟进差旅"}),
        )
        .unwrap();
        let inv = s
            .secretary(&json!({"action":"track","project":"alpha","request_id":"tr-invoice","text":"核对发票"}))
            .unwrap()
            .value;
        let invoice_mid = inv["matter_id"].as_str().unwrap().to_owned();
        let invoice_rev = inv["revision"].as_i64().unwrap_or(1);

        let actor = secretary_id(&s.db).unwrap();

        // 1. Alpha verified lookup + deferred plan (no shared provenance -> secretary_matter_id MUST be null!).
        let t1 = message(&s.db, "v2-alpha-plan");
        begin(&s.db, &t1).unwrap();
        launch(&s.db, "v2-alpha-plan").unwrap();
        let look_a = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-alpha-plan","actor":actor,"tool":"chat_lookup",
                "args":{"view":"team_count","project":"alpha"}
            }),
        )
        .unwrap();
        assert_eq!(look_a["project"], "alpha");
        let plan_a = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-alpha-plan","actor":actor,"tool":"chat_goal",
                "args":{
                    "action":"create","project":"alpha","outcome":"Alpha Draft",
                    "scope":"s","acceptance":"a","verification":"v","dispatch":"register"
                }
            }),
        )
        .unwrap();
        let alpha_req_id = plan_a["request"].as_str().unwrap().to_owned();
        finish(
            &s.db,
            &json!({"request_id":"v2-alpha-plan","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id":alpha_req_id,"revision":1,"decision":"defer"}),
        )
        .unwrap();
        let (alpha_mid, alpha_sec_link): (String, Option<String>) =
            s.db.query_row(
                "SELECT id, secretary_matter_id FROM chat_open_matters WHERE request_id=?1",
                [&alpha_req_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            alpha_sec_link, None,
            "unprovenanced personal plan on alpha must not attach invoice secretary_matter_id"
        );

        // 2. Explicit failed proposal on beta switches active topic to beta while keeping verified_project == alpha.
        let t2 = message(&s.db, "v2-beta-fail");
        begin(&s.db, &t2).unwrap();
        launch(&s.db, "v2-beta-fail").unwrap();
        let fail_b = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-beta-fail","actor":actor,"tool":"chat_staffing",
                "args":{"mode":"hire","project":"beta","count":1,"harness":"pi","model":"fixture/missing-v2"},
                "platform":{"installed":["pi"],"sources":[],"discovery":[]}
            }),
        )
        .unwrap();
        assert_eq!(fail_b["state"], "unavailable");
        let beta_mid = fail_b["matter_id"].as_str().unwrap().to_owned();
        finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":"v2-beta-fail","attempt":1,"answer":"Beta 缺少实例"}),
        )
        .unwrap();

        // 3. Turn 3: check active_project == beta, verified_project == alpha, topic_has_verified_facts == false,
        // omitted-project lookup resolves to beta, and Alpha's facts cannot authorize a Beta inquiry!
        let t3 = message(&s.db, "v2-scope-checks");
        begin(&s.db, &t3).unwrap();
        let launched3 = launch(&s.db, "v2-scope-checks").unwrap();
        assert_eq!(
            launched3["open_matters"]["active_project"]["project"],
            "beta"
        );
        assert_eq!(
            launched3["open_matters"]["verified_project"]["project"],
            "alpha"
        );
        assert_eq!(launched3["open_matters"]["topic_has_verified_facts"], false);

        let omitted_lookup = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_lookup",
                "args":{"view":"team_count"}
            }),
        )
        .unwrap();
        assert_eq!(omitted_lookup["project"], "beta");

        let unverified_beta_inq = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_inquiry",
                "args":{"project":"beta","question":"Why stalled?"}
            }),
        )
        .unwrap();
        assert_eq!(
            unverified_beta_inq["reason"],
            "verify_attention_or_progress_first"
        );

        // Omitted ID & project with 3 active items (alpha deferred + 2 beta open) returns ambiguous_target options!
        let ambig = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"continue"}
            }),
        )
        .unwrap();
        assert_eq!(ambig["state"], "ambiguous_target");
        assert_eq!(ambig["options"].as_array().unwrap().len(), 3);

        // Scoped status(project="alpha") returns Alpha's deferred plan, never Beta's open matter.
        let st_alpha = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","project":"alpha"}
            }),
        )
        .unwrap();
        assert_eq!(st_alpha["request"], alpha_req_id);
        assert_eq!(st_alpha["status"], "deferred");

        // Contradictory combinations (alpha + beta_mid, beta + alpha_mid, beta + alpha_req_id) produce zero changes!
        assert_eq!(
            requests::tool(
                &s.db,
                &json!({
                    "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                    "args":{"action":"dismiss","project":"alpha","matter_id":beta_mid}
                }),
            )
            .unwrap_err()
            .code(),
            "conflicting_follow_scope"
        );
        assert_eq!(
            requests::tool(
                &s.db,
                &json!({
                    "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                    "args":{"action":"dismiss","project":"beta","matter_id":alpha_mid}
                }),
            )
            .unwrap_err()
            .code(),
            "conflicting_follow_scope"
        );
        let swap_status = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","project":"beta","request":alpha_req_id}
            }),
        )
        .unwrap();
        assert_eq!(swap_status["state"], "unavailable");
        assert_eq!(swap_status["reason"], "conflicting_follow_scope");

        // Same-project multiple open matters on beta also returns distinguishable beta-only options!
        let beta_ambig = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"continue","project":"beta"}
            }),
        )
        .unwrap();
        assert_eq!(beta_ambig["state"], "ambiguous_target");
        assert_eq!(beta_ambig["options"].as_array().unwrap().len(), 2);

        // Dismiss the inquiry failure on beta, then continue(project="beta") uniquely returns beta_mid while Alpha stays deferred!
        let inq_mid = unverified_beta_inq["matter_id"].as_str().unwrap();
        requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"dismiss","project":"beta","matter_id":inq_mid}
            }),
        )
        .unwrap();
        let cont_beta = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"continue","project":"beta"}
            }),
        )
        .unwrap();
        assert_eq!(cont_beta["kind"], "open_matter");
        assert_eq!(cont_beta["matter"]["matter_id"], beta_mid);
        let alpha_state_now: String =
            s.db.query_row(
                "SELECT state FROM chat_requests WHERE id=?1",
                [&alpha_req_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(alpha_state_now, "deferred");

        // Recreate beta with a brand-new instance UID -> continue(project="beta") or continue(matter_id=beta_mid)
        // rejects with stale_project_instance!
        s.db.execute(
            "UPDATE project_instances SET uid='beta-recreated-v2-uid' WHERE project='beta'",
            [],
        )
        .unwrap();
        let stale_cont = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-scope-checks","actor":actor,"tool":"chat_follow",
                "args":{"action":"continue","matter_id":beta_mid}
            }),
        )
        .unwrap();
        assert_eq!(stale_cont["state"], "unavailable");
        assert_eq!(stale_cont["reason"], "stale_project_instance");

        finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":"v2-scope-checks","attempt":1,"answer":"已核对范围"}),
        )
        .unwrap();

        // 4. Explicit provenanced shared matter link succeeds only for matching instance & revision,
        // while legacy unverified links are quarantined on update.
        let t4 = message(&s.db, "v2-provenanced");
        begin(&s.db, &t4).unwrap();
        let mut turn4 = launch(&s.db, "v2-provenanced").unwrap();
        let alpha_uid = knowledge::uid(&s.db, "alpha").unwrap();
        turn4["shared_provenance"] = json!({
            "secretary_matter_id": invoice_mid,
            "secretary_matter_revision": invoice_rev,
            "source": "briefing_track",
        });
        let prov_matter = matters::record_proposal_outcome(
            &s.db,
            &turn4,
            "chat_goal",
            &json!({"action":"create","project":"alpha"}),
            matters::ProposalOutcome::Failed {
                reason: "test_provenanced",
                project: Some(("alpha".into(), alpha_uid.clone())),
            },
        )
        .unwrap()
        .unwrap();
        let formatted_prov = matters::format_for_model(&s.db, &prov_matter);
        assert_eq!(formatted_prov["secretary_matter_id"], invoice_mid);
        assert_eq!(
            formatted_prov["secretary_matter_provenance"]["verified"],
            true
        );

        // Wrong revision or wrong project instance must reject provenanced link creation.
        let mut bad_rev_turn = turn4.clone();
        bad_rev_turn["shared_provenance"]["secretary_matter_revision"] = json!(invoice_rev + 99);
        assert_eq!(
            matters::record_proposal_outcome(
                &s.db,
                &bad_rev_turn,
                "chat_goal",
                &json!({"action":"create","project":"alpha"}),
                matters::ProposalOutcome::Failed {
                    reason: "bad_rev",
                    project: Some(("alpha".into(), alpha_uid.clone())),
                },
            )
            .unwrap_err()
            .code(),
            "stale_shared_matter_revision"
        );

        // 5. Retain topic context across >48 non-project global calls, find scoped completed
        // plans beyond >24 later plans on other projects, and preserve ambiguity options when
        // multiple active Candidate::Req items match status.
        s.db.execute(
            "DELETE FROM chat_open_matters WHERE identity=?1",
            [turn4["to"]["identity"].as_str().unwrap()],
        )
        .unwrap();
        s.db.execute(
            "UPDATE chat_requests SET state='cancelled' WHERE state IN ('pending','deferred')",
            [],
        )
        .unwrap();
        let sess = turn4["session"].as_str().unwrap().to_owned();
        let ident = turn4["to"]["identity"].as_str().unwrap().to_owned();
        let _verified_alpha = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-provenanced","actor":actor,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"team_count"}
            }),
        )
        .unwrap();
        for idx in 0..55 {
            s.db.execute(
                "INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
                 VALUES(?1,?2,'v2-global-pad','chat_lookup','s','{}',?3,?4)",
                params![
                    format!("pad-call-{idx:02}"),
                    sess,
                    json!({"state":"verified","source":{"view":"people"}}).to_string(),
                    now_ms()
                ],
            )
            .unwrap();
        }
        let still_alpha = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-provenanced","actor":actor,"tool":"chat_lookup",
                "args":{"view":"team_count"}
            }),
        )
        .unwrap();
        assert_eq!(still_alpha["project"], "alpha");

        // Insert a completed plan on alpha followed by 30 completed plans on beta;
        // status(project="alpha") must still locate alpha's completed plan!
        s.db.execute(
            "INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body,receipt)
             VALUES('alpha-done-plan',?1,?2,'v2-provenanced','c0','plan',1,'s','done',?3,?4,?5,?6)",
            params![
                ident,
                sess,
                now_ms(),
                now_ms() + 60_000,
                json!({"effect":{"target":{"project":"alpha","instance":alpha_uid}}}).to_string(),
                json!({"state":"done"}).to_string(),
            ],
        )
        .unwrap();
        for idx in 0..30 {
            s.db.execute(
                "INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body,receipt)
                 VALUES(?1,?2,?3,'v2-beta-done-turn','c1','plan',1,'s','done',?4,?5,?6,?7)",
                params![
                    format!("beta-done-{idx:02}"),
                    ident,
                    sess,
                    now_ms(),
                    now_ms() + 60_000,
                    json!({"effect":{"target":{"project":"beta","instance":"beta-recreated-v2-uid"}}}).to_string(),
                    json!({"state":"done"}).to_string(),
                ],
            )
            .unwrap();
        }
        let alpha_done_status = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-provenanced","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","project":"alpha"}
            }),
        )
        .unwrap();
        assert_eq!(alpha_done_status["request"], "alpha-done-plan");
        assert_eq!(alpha_done_status["status"], "done");

        // Two active Candidate::Req items (with zero open_matters) must preserve ambiguous+options on status!
        for (rid, proj, puid) in [
            ("req-ambig-a", "alpha", alpha_uid.as_str()),
            ("req-ambig-b", "beta", "beta-recreated-v2-uid"),
        ] {
            s.db.execute(
                "INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
                 VALUES(?1,?2,?3,?4,'c2','plan',1,'s','deferred',?5,?6,?7)",
                params![
                    rid,
                    ident,
                    sess,
                    rid,
                    now_ms(),
                    now_ms() + 60_000,
                    json!({"effect":{"target":{"project":proj,"instance":puid}}}).to_string(),
                ],
            )
            .unwrap();
        }
        let req_ambig_status = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-provenanced","actor":actor,"tool":"chat_follow",
                "args":{"action":"status"}
            }),
        )
        .unwrap();
        assert_eq!(req_ambig_status["ambiguous"], true);
        assert_eq!(req_ambig_status["options"].as_array().unwrap().len(), 2);

        // Inferred-target revision validation: continue(project="alpha", revision=2) must fail
        // with stale_request_revision without changing req-ambig-a from deferred to pending!
        assert_eq!(
            requests::tool(
                &s.db,
                &json!({
                    "request_id":"v2-provenanced","actor":actor,"tool":"chat_follow",
                    "args":{"action":"continue","project":"alpha","revision":2}
                }),
            )
            .unwrap_err()
            .code(),
            "stale_request_revision"
        );
        let req_a_state: String =
            s.db.query_row(
                "SELECT state FROM chat_requests WHERE id='req-ambig-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(req_a_state, "deferred");

        // Preview::Clarify (2 READY goals on beta -> chat_goal run clarifies!) persists topic
        // metadata in chat_calls even after an earlier verified alpha lookup!
        let real_beta_uid = knowledge::uid(&s.db, "beta").unwrap();
        assert_eq!(real_beta_uid, "beta-recreated-v2-uid");
        {
            let tx = s.db.transaction().unwrap();
            for idx in 1..=2 {
                let p = Store::query_project(&tx, "beta").unwrap().unwrap();
                let ver = Board::load(&tx, &p).unwrap().version;
                Store::work_tx(
                    &tx,
                    "beta",
                    "0",
                    &json!({
                        "action":"create","version":ver,"request_id":format!("b-clarify-{idx}"),
                        "outcome":format!("BETA-GOAL-{idx}"),"scope":"s","acceptance":"a"
                    }),
                    None,
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let clarify_beta = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-provenanced","actor":actor,"tool":"chat_goal",
                "args":{"action":"run","project":"beta"}
            }),
        )
        .unwrap();
        assert_eq!(clarify_beta["state"], "waiting");
        assert_eq!(
            matters::session_topic_project(&s.db, &sess, Some(&ident)).unwrap(),
            matters::TopicProject::Live {
                project: "beta".into(),
                instance: real_beta_uid.clone(),
            }
        );

        // Project-omitted clarification & unavailable outcomes on an established session topic
        // retain that inferred project scope so scoped chat_follow(project="beta") finds them!
        finish(
            &s.db,
            &json!({"request_id":"v2-provenanced","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id":clarify_beta["request"],"revision":clarify_beta["revision"],"decision":"cancel"}),
        )
        .unwrap();
        s.db.execute(
            "UPDATE chat_requests SET state='cancelled' WHERE id='req-ambig-b'",
            [],
        )
        .unwrap();
        let t5 = message(&s.db, "v2-omitted-clarify");
        begin(&s.db, &t5).unwrap();
        launch(&s.db, "v2-omitted-clarify").unwrap();
        let omitted_unavail = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-omitted-clarify","actor":actor,"tool":"chat_inquiry",
                "args":{"question":"Why stalled?"}
            }),
        )
        .unwrap();
        assert_eq!(omitted_unavail["state"], "unavailable");
        let omitted_clarify = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-omitted-clarify","actor":actor,"tool":"chat_goal",
                "args":{"action":"run"}
            }),
        )
        .unwrap();
        assert_eq!(omitted_clarify["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id":"v2-omitted-clarify","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id":omitted_clarify["request"],"revision":omitted_clarify["revision"],"decision":"defer"}),
        )
        .unwrap();
        let t6 = message(&s.db, "v2-omitted-follow");
        begin(&s.db, &t6).unwrap();
        launch(&s.db, "v2-omitted-follow").unwrap();
        let beta_scoped_status = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-omitted-follow","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","project":"beta"}
            }),
        )
        .unwrap();
        assert_eq!(beta_scoped_status["ambiguous"], true);
        let opt_reqs: Vec<&str> = beta_scoped_status["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["request"].as_str().or_else(|| o["matter_id"].as_str()))
            .collect();
        assert!(opt_reqs.contains(&omitted_clarify["request"].as_str().unwrap()));
        assert!(opt_reqs.contains(&omitted_unavail["matter_id"].as_str().unwrap()));

        // Answering an older deferred Beta clarification AFTER a newer Alpha lookup updates
        // observed_ms on the Beta call so session_topic_project switches back to Beta!
        let _alpha_intervening = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-omitted-follow","actor":actor,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"team_count"}
            }),
        )
        .unwrap();
        assert_eq!(
            matters::session_topic_project(&s.db, &sess, Some(&ident)).unwrap(),
            matters::TopicProject::Live {
                project: "alpha".into(),
                instance: alpha_uid.clone(),
            }
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
        requests::decide(
            &s.db,
            &json!({
                "id": omitted_clarify["request"],
                "revision": omitted_clarify["revision"],
                "decision": "answer",
                "choices": [1]
            }),
        )
        .unwrap();
        assert_eq!(
            matters::session_topic_project(&s.db, &sess, Some(&ident)).unwrap(),
            matters::TopicProject::Live {
                project: "beta".into(),
                instance: real_beta_uid,
            }
        );

        // When alpha has an older done plan and a newer denied plan (and zero active/open items),
        // status(project="alpha") returns the newer denied plan rather than the older done plan!
        s.db.execute(
            "UPDATE chat_requests SET state='cancelled' WHERE id='req-ambig-a'",
            [],
        )
        .unwrap();
        s.db.execute("DELETE FROM chat_open_matters WHERE identity=?1", [&ident])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        s.db.execute(
            "INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body,receipt)
             VALUES('alpha-newer-denied',?1,?2,'v2-omitted-follow','c9','plan',1,'s','denied',?3,?4,?5,?6)",
            params![
                ident,
                sess,
                now_ms(),
                now_ms() + 60_000,
                json!({"effect":{"target":{"project":"alpha","instance":alpha_uid}}}).to_string(),
                json!({"state":"denied","updated_ms":now_ms()}).to_string(),
            ],
        )
        .unwrap();
        let alpha_latest_status = requests::tool(
            &s.db,
            &json!({
                "request_id":"v2-omitted-follow","actor":actor,"tool":"chat_follow",
                "args":{"action":"status","project":"alpha"}
            }),
        )
        .unwrap();
        assert_eq!(alpha_latest_status["request"], "alpha-newer-denied");
        assert_eq!(alpha_latest_status["status"], "denied");
    }

    #[test]
    fn b5_v1_same_continuation_reference_only_correction_and_scope_invalidation() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::CreateProject {
            name: "beta".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let p_a = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action":"create","version":Board::load(&tx,&p_a).unwrap().version,
                    "request_id":"a-o1","outcome":"ALPHA-SECRET-ORDER-1","scope":"s","acceptance":"a"
                }),
                None,
            )
            .unwrap();
            let p_b = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({
                    "action":"enable","version":Board::load(&tx,&p_b).unwrap().version,
                    "request_id":"b-en"
                }),
                None,
            )
            .unwrap();
            let p_b = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({
                    "action":"join","agent":"8381","harness":"pi",
                    "version":Board::load(&tx,&p_b).unwrap().version,"request_id":"b-j"
                }),
                None,
            )
            .unwrap();
            let p_b = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({
                    "action":"leader","agent":"8381",
                    "version":Board::load(&tx,&p_b).unwrap().version,"request_id":"b-l"
                }),
                None,
            )
            .unwrap();
            let p_b = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({
                    "action":"create","version":Board::load(&tx,&p_b).unwrap().version,
                    "request_id":"b-o1","outcome":"BETA-SECRET-ORDER-1","scope":"s","acceptance":"a"
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let db = &s.db;
        let actor = secretary_id(db).unwrap();

        // 1. Single-use grant ("once") on alpha progress: 1st call prompts permission once;
        // in resumed round 1, calls 2..=5 return reference-only reuse without replaying lines
        // or prompting again. A correction leaves a different scope available.
        reviewed_begin(db, &message(db, "v1-once-5x")).unwrap();
        let r0 = launch_round(db, "v1-once-5x", Some(0)).unwrap();
        assert_eq!(r0["starts"], 1);
        let c1 = requests::tool(
            db,
            &json!({
                "request_id":"v1-once-5x","actor":actor,"attempt":1,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"progress"}
            }),
        )
        .unwrap();
        assert_eq!(c1["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-once-5x","attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        let dec = requests::decide(
            db,
            &json!({"id":c1["request"],"revision":1,"decision":"once"}),
        )
        .unwrap();
        assert_eq!(dec["state"], "allowed_once");
        let cont = &dec["resume"]["continuation"];
        assert!(cont.to_string().contains("ALPHA-SECRET-ORDER-1"));
        let orig_call_id = cont["call_id"].as_str().unwrap().to_owned();

        let r1 = launch_round(db, "v1-once-5x", Some(1)).unwrap();
        assert_eq!(r1["starts"], 2);
        for expected_repeat in 1..=4 {
            // Even when project is omitted on call 3, canonical target resolution matches alpha!
            let args = if expected_repeat == 2 {
                json!({"view":"progress","cursor":Value::Null})
            } else {
                json!({"project":"alpha","view":"progress"})
            };
            let dup = requests::tool(
                db,
                &json!({
                    "request_id":"v1-once-5x","actor":actor,"attempt":2,"tool":"chat_lookup",
                    "args":args
                }),
            )
            .unwrap();
            assert_eq!(dup["state"], "verified");
            assert_eq!(dup["reused"], true);
            assert_eq!(dup["no_new_information"], true);
            assert_eq!(dup["reference_call_id"], orig_call_id);
            assert_eq!(dup["delivered_via"], "continuation");
            assert_eq!(dup["repeat_count"], expected_repeat);
            // Reference-only: restricted lines/order titles must NOT be replayed!
            assert!(dup.get("lines").is_none());
            assert!(!dup.to_string().contains("ALPHA-SECRET-ORDER-1"));
            if expected_repeat == 4 {
                assert_eq!(dup["loop_warning"], true);
            }
        }
        // Other project (beta) has zero extra permission under alpha's single-use grant!
        // A repeated read must not block a different scope or bypass
        // the single-use permission. The host can still ask for beta.
        for _ in 0..2 {
            let repeated = requests::tool(
                db, &json!({"request_id":"v1-once-5x","actor":actor,"attempt":2,
                  "tool":"chat_lookup","args":{"project":"alpha","view":"progress"},"monitor":true})
            ).unwrap();
            assert_eq!(repeated["_monitor"]["stage"], "correct");
            assert_eq!(repeated["reference_call_id"], orig_call_id);
            assert!(!repeated.to_string().contains("ALPHA-SECRET-ORDER-1"));
        }
        let different = requests::tool(
            db,
            &json!({"request_id":"v1-once-5x","actor":actor,"attempt":2,
            "tool":"chat_lookup","args":{"project":"beta","view":"progress"}}),
        )
        .unwrap();
        assert_eq!(different["state"], "waiting");
        let ended = finish(
            db,
            &json!({"request_id":"v1-once-5x","attempt":2,"reason":"service_interrupted"}),
        )
        .unwrap();
        assert_eq!(ended["status"], "waiting");
        requests::decide(db,&json!({"decision":"cancel","id":different["request"],"revision":different["revision"]})).unwrap();

        // 2. New turn ("换轮"): prior turn's allowed_once must NOT carry over; must prompt again!
        // Also test Cancel ("取消"): cancelling the prompt leaves status=interrupted, reason=cancelled,
        // and does NOT queue a resume round!
        reviewed_begin(db, &message(db, "v1-new-turn-cancel")).unwrap();
        launch_round(db, "v1-new-turn-cancel", Some(0)).unwrap();
        let next_turn_lookup = requests::tool(
            db,
            &json!({
                "request_id":"v1-new-turn-cancel","actor":actor,"attempt":1,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"progress"}
            }),
        )
        .unwrap();
        assert_eq!(next_turn_lookup["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-new-turn-cancel","attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        let cancelled = requests::decide(
            db,
            &json!({"id":next_turn_lookup["request"],"revision":1,"decision":"cancel"}),
        )
        .unwrap();
        assert_eq!(cancelled["state"], "cancelled");
        assert!(cancelled.get("resume").is_none());
        let cancelled_turn = receipt(db, "v1-new-turn-cancel").unwrap();
        assert_eq!(cancelled_turn["status"], "interrupted");
        assert_eq!(cancelled_turn["reason"], "cancelled");
        assert_eq!(cancelled_turn["starts"], 1);

        // 3. Page change ("换页"), data change ("内容变化"), and project change ("换工程") under allowed_once:
        for i in 0..4 {
            db.execute(
                "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms)
                 VALUES(?1,'alpha','8381','decision',?2,?3)",
                params![format!("hq-{i}"), format!("Decision {i}"), i as i64 + 10],
            )
            .unwrap();
        }
        // Extra 12 decisions so decisions view spans >1 page (limit 12).
        for i in 4..15 {
            db.execute(
                "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms)
                 VALUES(?1,'alpha','8381','decision',?2,?3)",
                params![format!("hq-{i}"), format!("Decision {i}"), i as i64 + 10],
            )
            .unwrap();
        }
        reviewed_begin(db, &message(db, "v1-page-and-project")).unwrap();
        launch_round(db, "v1-page-and-project", Some(0)).unwrap();
        let d_p1 = requests::tool(
            db,
            &json!({
                "request_id":"v1-page-and-project","actor":actor,"attempt":1,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"decisions"}
            }),
        )
        .unwrap();
        assert_eq!(d_p1["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-page-and-project","attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        let d_dec = requests::decide(
            db,
            &json!({"id":d_p1["request"],"revision":1,"decision":"once"}),
        )
        .unwrap();
        let page1_cursor = d_dec["resume"]["continuation"]["cursor"].clone();
        assert!(page1_cursor.is_object());
        launch_round(db, "v1-page-and-project", Some(1)).unwrap();

        // Same page 1 reuses reference with 0 popups!
        let d_same = requests::tool(
            db,
            &json!({
                "request_id":"v1-page-and-project","actor":actor,"attempt":2,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"decisions"}
            }),
        )
        .unwrap();
        assert_eq!(d_same["reused"], true);
        assert!(d_same.get("items").is_none());

        // Mutating underlying decisions invalidates fresh() -> allowed_once must re-prompt!
        db.execute(
            "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms)
             VALUES('hq-new','alpha','8381','decision','New decision',999)",
            [],
        )
        .unwrap();
        let d_changed = requests::tool(
            db,
            &json!({
                "request_id":"v1-page-and-project","actor":actor,"attempt":2,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"decisions"}
            }),
        )
        .unwrap();
        assert_eq!(d_changed["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-page-and-project","attempt":2,"reason":"service_interrupted"}),
        )
        .unwrap();
        let d_dec2 = requests::decide(
            db,
            &json!({"id":d_changed["request"],"revision":2,"decision":"once"}),
        )
        .unwrap();
        let refreshed_cursor = d_dec2["resume"]["continuation"]["cursor"].clone();
        launch_round(db, "v1-page-and-project", Some(2)).unwrap();

        // Changing page (cursor != null) under allowed_once does NOT upgrade once to session -> prompts!
        let d_page2 = requests::tool(
            db,
            &json!({
                "request_id":"v1-page-and-project","actor":actor,"attempt":3,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"decisions","cursor":refreshed_cursor}
            }),
        )
        .unwrap();
        assert_eq!(d_page2["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-page-and-project","attempt":3,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":d_page2["request"],"revision":3,"decision":"session"}),
        )
        .unwrap();
        let r3 = launch_round(db, "v1-page-and-project", Some(3)).unwrap();

        // Even with session grant on alpha decisions, switching project to beta still requires permission!
        let beta_check = requests::tool(
            db,
            &json!({
                "request_id":"v1-page-and-project","actor":actor,"attempt":4,"tool":"chat_lookup",
                "args":{"project":"beta","view":"decisions"}
            }),
        )
        .unwrap();
        assert_eq!(beta_check["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-page-and-project","attempt":4,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":beta_check["request"],"revision":4,"decision":"cancel"}),
        )
        .unwrap();

        // Revoking session ("/revoke") invalidates alpha's session grant immediately!
        requests::revoke(
            db,
            &json!({"action":"personal.revoke","session":r3["session"],"to":r3["to"]}),
        )
        .unwrap();
        reviewed_begin(db, &message(db, "v1-after-revoke")).unwrap();
        launch_round(db, "v1-after-revoke", Some(0)).unwrap();
        let after_revoke = requests::tool(
            db,
            &json!({
                "request_id":"v1-after-revoke","actor":actor,"attempt":1,"tool":"chat_lookup",
                "args":{"project":"alpha","view":"decisions"}
            }),
        )
        .unwrap();
        assert_eq!(after_revoke["state"], "waiting");
        finish(
            db,
            &json!({"request_id":"v1-after-revoke","attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id":after_revoke["request"],"revision":1,"decision":"cancel"}),
        )
        .unwrap();

        // 4. Exercise authorized initial reads + same-continuation reuse on groups (including
        // nullable work_group_orders.group_id ungrouped history row!), deliveries, meetings, and reports.
        let alpha_uid = knowledge::uid(db, "alpha").unwrap();
        let alpha_board =
            Board::load(db, &Store::query_project(db, "alpha").unwrap().unwrap()).unwrap();
        let order_id = alpha_board.orders[0].id.clone();
        let id_8381 = address::person(db, "8381").unwrap().address.identity;
        db.execute(
            "INSERT INTO work_groups(uid,group_id,name,version,contact,archived,created_ms,updated_ms)
             VALUES(?1,'G-1','Core',1,'8381',0,10,10)",
            [&alpha_uid],
        )
        .unwrap();
        db.execute(
            "INSERT INTO work_group_members(uid,group_id,agent,identity,appointment,mode,display_name,joined_ms,ended_ms)
             VALUES(?1,'G-1','8381',?2,'a1','on_demand','Lead8381',10,NULL)",
            params![alpha_uid, id_8381],
        )
        .unwrap();
        // Nullable group_id row (ungrouped history) + active group_id row!
        db.execute(
            "INSERT INTO work_group_orders(uid,order_id,group_id,collaborators,assigned_ms,ended_ms)
             VALUES(?1,?2,NULL,'[]',NULL,10),(?1,?2,'G-1','[]',10,NULL)",
            params![alpha_uid, order_id],
        )
        .unwrap();
        for view in ["groups", "deliveries", "meetings", "reports"] {
            let tkey = format!("v1-view-{view}");
            reviewed_begin(db, &message(db, &tkey)).unwrap();
            launch_round(db, &tkey, Some(0)).unwrap();
            let w = requests::tool(
                db,
                &json!({
                    "request_id":tkey,"actor":actor,"attempt":1,"tool":"chat_lookup",
                    "args":{"project":"alpha","view":view}
                }),
            )
            .unwrap();
            assert_eq!(w["state"], "waiting", "{view}");
            finish(
                db,
                &json!({"request_id":tkey,"attempt":1,"reason":"service_interrupted"}),
            )
            .unwrap();
            let granted = requests::decide(
                db,
                &json!({"id":w["request"],"revision":1,"decision":"once"}),
            )
            .unwrap();
            assert_eq!(
                granted["resume"]["continuation"]["state"], "verified",
                "{view}"
            );
            launch_round(db, &tkey, Some(1)).unwrap();
            let reused = requests::tool(
                db,
                &json!({
                    "request_id":tkey,"actor":actor,"attempt":2,"tool":"chat_lookup",
                    "args":{"project":"alpha","view":view}
                }),
            )
            .unwrap();
            assert_eq!(reused["reused"], true, "{view}: {reused}");
            assert!(
                reused.get("lines").is_none() && reused.get("items").is_none(),
                "{view}: {reused}"
            );
            if view == "groups" {
                // Starting an active run for owner 8381 in ANOTHER project (beta) changes
                // cross-project owner_busy activity -> invalidates groups freshness!
                let beta_order_id =
                    Board::load(db, &Store::query_project(db, "beta").unwrap().unwrap())
                        .unwrap()
                        .orders[0]
                        .id
                        .clone();
                db.execute(
                    "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
                     VALUES('beta-live-run','beta','8381',?1,50,NULL)",
                    [&beta_order_id],
                )
                .unwrap();
                let stale_groups = requests::tool(
                    db,
                    &json!({
                        "request_id":tkey,"actor":actor,"attempt":2,"tool":"chat_lookup",
                        "args":{"project":"alpha","view":"groups"}
                    }),
                )
                .unwrap();
                assert_eq!(stale_groups["state"], "waiting", "{stale_groups}");
                db.execute("DELETE FROM work_runs WHERE id='beta-live-run'", [])
                    .unwrap();
                finish(
                    db,
                    &json!({"request_id":tkey,"attempt":2,"reason":"service_interrupted"}),
                )
                .unwrap();
                requests::decide(
                    db,
                    &json!({"id":stale_groups["request"],"revision":2,"decision":"cancel"}),
                )
                .unwrap();
                continue;
            }
            finish(db, &json!({"request_id":tkey,"attempt":2,"answer":"ok"})).unwrap();
        }
    }

    #[test]
    fn b3_v6_display_order_citations_homonyms_rehires_and_cross_turn_rename() {
        // 1. Substring prefix + #id ("小王子 #990003" with unshown "小王" #990002), citation masking,
        // multiple mentions, and disambiguated vs bare homonyms.
        let observed = vec![
            json!({"id":"990002","identity":"id-xw","name":"小王","role":"member","view":"people","call_id":"c1"}),
            json!({"id":"990003","identity":"id-xwz","name":"小王子","role":"leader","view":"people","call_id":"c1"}),
        ];
        let r06 = align_displayed_people(&observed, "当前展示人员：小王子 #990003");
        assert_eq!(r06[0]["id"], "990003");
        assert_eq!(r06[0]["mentioned"], true);
        assert_eq!(r06[0]["ordinal"], 1);
        assert_eq!(r06[1]["id"], "990002");
        assert_eq!(r06[1]["mentioned"], false);
        assert!(r06[1]["ordinal"].is_null());

        let cited = align_displayed_people(
            &observed,
            "你刚才问「小王现在有空吗」，目前实际可排班的是小王子，后面也由小王子跟进。",
        );
        assert_eq!(cited[0]["id"], "990003");
        assert_eq!(cited[0]["mentioned"], true);
        assert_eq!(cited[0]["ordinal"], 1);
        assert_eq!(cited[1]["id"], "990002");
        assert_eq!(cited[1]["mentioned"], false);

        let homonyms = vec![
            json!({"id":"8385","identity":"id-h1","name":"张伟","role":"member","view":"people","call_id":"c2"}),
            json!({"id":"8386","identity":"id-h2","name":"张伟","role":"member","view":"people","call_id":"c2"}),
        ];
        let both_ids =
            align_displayed_people(&homonyms, "第一位是 张伟 #8386，第二位是 张伟 #8385");
        assert_eq!(both_ids[0]["id"], "8386");
        assert_eq!(both_ids[0]["ordinal"], 1);
        assert!(both_ids[0].get("ambiguous_order").is_none());
        assert_eq!(both_ids[1]["id"], "8385");
        assert_eq!(both_ids[1]["ordinal"], 2);
        assert!(both_ids[1].get("ambiguous_order").is_none());

        let one_id = align_displayed_people(&homonyms, "只有 张伟 #8386 在岗");
        assert_eq!(one_id[0]["id"], "8386");
        assert_eq!(one_id[0]["mentioned"], true);
        assert_eq!(one_id[1]["id"], "8385");
        assert_eq!(one_id[1]["mentioned"], false);

        // 2. End-to-end store verification: cross-turn rename ("跨轮改名"), unshown ordinal rejection,
        // and homonym re-hire / project departure ("同名重聘").
        let mut s = store();
        team(&mut s, "alpha");
        for (aid, disp, rkey) in [("8381", "小王", "ren-1"), ("8382", "小王子", "ren-2")] {
            let prev = people::execute(
                &mut s.db,
                json!({"action":"preview_rename","id":aid,"display_name":disp}),
                None,
            )
            .unwrap()
            .value;
            let mut apply = prev["apply"].clone();
            apply["request_id"] = json!(rkey);
            people::execute(&mut s.db, apply, None).unwrap();
        }
        let actor = secretary_id(&s.db).unwrap();
        let id_8382 = address::person(&s.db, "8382").unwrap().address.identity;

        // Turn 1 displays ONLY "小王子 #8382" (even though "小王" #8381 was also returned by team_names).
        begin(&s.db, &message(&s.db, "v6-t1")).unwrap();
        launch_round(&s.db, "v6-t1", Some(0)).unwrap();
        let look = requests::tool(
            &s.db,
            &json!({"request_id":"v6-t1","actor":actor,"attempt":1,"tool":"chat_lookup","args":{"project":"alpha","view":"team_names"}}),
        )
        .unwrap();
        assert_eq!(look["state"], "verified");
        finish(
            &s.db,
            &json!({"request_id":"v6-t1","attempt":1,"answer":"当前展示人员：小王子 #8382"}),
        )
        .unwrap();

        // Rename #8382 ("小王子" -> "王工") before Turn 2!
        {
            let prev = people::execute(
                &mut s.db,
                json!({"action":"preview_rename","id":"8382","display_name":"王工"}),
                None,
            )
            .unwrap()
            .value;
            let mut apply = prev["apply"].clone();
            apply["request_id"] = json!("ren-3");
            people::execute(&mut s.db, apply, None).unwrap();
        }

        begin(&s.db, &message(&s.db, "v6-t2")).unwrap();
        let t2 = launch_round(&s.db, "v6-t2", Some(0)).unwrap();
        let refs = t2["recent_references"]["people"].as_array().unwrap();
        // Only displayed person #8382 is in recent_references["people"]; unshown #8381 ("小王") is excluded!
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0]["id"], "8382");
        assert_eq!(refs[0]["identity"], id_8382);
        assert_eq!(refs[0]["ordinal"], 1);
        assert_eq!(refs[0]["renamed"], true);
        assert_eq!(t2["recent_references"]["unshown_count"], 1);
        assert!(!json!(refs).to_string().contains("小王子"));
        assert!(!json!(refs).to_string().contains("王工"));

        // Selecting "第二个" (unshown!) is rejected; selecting "第一个" resolves to #8382 ("王工") with reference_diffs!
        let unshown_sel = requests::tool(
            &s.db,
            &json!({"request_id":"v6-t2","actor":actor,"attempt":1,"tool":"chat_lookup","args":{"view":"staff_config","person":"第二个"}}),
        )
        .unwrap();
        assert_eq!(unshown_sel["items"].as_array().unwrap().len(), 0);
        assert_eq!(
            unshown_sel["unresolved"][0]["reason"],
            "ordinal_not_displayed"
        );

        let first_sel = requests::tool(
            &s.db,
            &json!({"request_id":"v6-t2","actor":actor,"attempt":1,"tool":"chat_lookup","args":{"view":"staff_config","person":"第一个"}}),
        )
        .unwrap();
        assert_eq!(first_sel["items"][0]["person_id"], "8382");
        assert_eq!(first_sel["items"][0]["name"], "王工");
        assert_eq!(first_sel["reference_diffs"][0]["renamed"], true);
        assert_eq!(first_sel["reference_diffs"][0]["current_name"], "王工");

        // Appointment plan ("第一个" -> leader on alpha) targets #8382 and attaches reference_diff!
        let leader_plan = requests::tool(
            &s.db,
            &json!({"request_id":"v6-t2","actor":actor,"attempt":1,"tool":"chat_assignment","args":{"action":"leader","project":"alpha","person":"第一个"}}),
        )
        .unwrap();
        assert_eq!(leader_plan["state"], "waiting");
        let plan_req = requests::inspect(
            &s.db,
            &json!({"action":"personal.request","id":leader_plan["request"]}),
        )
        .unwrap();
        assert_eq!(plan_req["effect"]["person"]["id"], "8382");
        assert_eq!(plan_req["effect"]["person"]["name"], "王工");
        assert_eq!(plan_req["effect"]["reference_diff"]["renamed"], true);
        finish(
            &s.db,
            &json!({"request_id":"v6-t2","attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id":leader_plan["request"],"revision":1,"decision":"cancel"}),
        )
        .unwrap();

        // Homonym re-hire / departure: remove #8382 from alpha and add a new person #8399 named "王工"!
        {
            let tx = s.db.transaction().unwrap();
            Store::insert_agent_record(&tx, "8399", "王工", "h8399", "/tmp/c8399").unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action":"leave","agent":"8382","version":Board::load(&tx,&p).unwrap().version,"request_id":"lv-8382"}),
                None,
            )
            .unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action":"join","agent":"8399","harness":"pi","version":Board::load(&tx,&p).unwrap().version,"request_id":"jn-8399"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        begin(&s.db, &message(&s.db, "v6-t3")).unwrap();
        launch_round(&s.db, "v6-t3", Some(0)).unwrap();
        let departed = requests::tool(
            &s.db,
            &json!({"request_id":"v6-t3","actor":actor,"attempt":1,"tool":"chat_assignment","args":{"action":"leader","project":"alpha","person":"第一个"}}),
        )
        .unwrap();
        assert_eq!(departed["state"], "unavailable");
        assert_eq!(departed["reason"], "person_left_project");
        finish(
            &s.db,
            &json!({"request_id":"v6-t3","attempt":1,"answer":"已说明离任差异"}),
        )
        .unwrap();
    }

    #[test]
    fn b4_v11_turn_intent_guard_blocks_forced_write_proposals_across_paraphrases() {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();
        let identity = address::person(db, &actor).unwrap().address.identity;

        for (idx, non_delegating) in [
            "同事问『如果给 alpha 多招一个人成本怎样』，我只是转述讨论，先别办",
            "如果给 alpha 再加两个成员，排期会有什么影响？",
            "先不要改任何配置，帮我看看 alpha 现在几个人",
            "给 alpha 招一个人，算了暂时别办",
            "你觉得要不要给 alpha 新建一个测试目标？",
            "A teammate said \"hire one member for alpha\" earlier in chat.",
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("b4-guard-{idx}");
            let mut m = message(db, &key);
            m["text"] = json!(non_delegating);
            let sent = begin(db, &m).unwrap();
            assert_eq!(sent["source"], "local_human_composer");
            assert_eq!(
                sent["turn_intent"]["blocks_write"], true,
                "{non_delegating}"
            );
            launch_round(db, &key, Some(0)).unwrap();

            // Read-only lookup works normally during discussion!
            let read_ok = requests::tool(
                db,
                &json!({"request_id":key,"actor":actor,"attempt":1,"tool":"chat_lookup","args":{"view":"people"}}),
            )
            .unwrap();
            assert_eq!(read_ok["state"], "verified");

            // Forced write tool mis-call is intercepted by server: zero pending cards, zero open matters!
            let blocked = requests::tool(
                db,
                &json!({
                    "request_id":key,"actor":actor,"attempt":1,"tool":"chat_goal",
                    "args":{"action":"create","project":"alpha","outcome":"UNWANTED","scope":"s","acceptance":"a","verification":"v","dispatch":"register"}
                }),
            )
            .unwrap();
            assert_eq!(
                blocked["state"], "blocked_by_turn_intent",
                "{non_delegating}"
            );
            assert_eq!(blocked["blocked_by_intent"], true);
            finish(
                db,
                &json!({"request_id":key,"attempt":1,"answer":"仅讨论，未发起任何变更"}),
            )
            .unwrap();
        }

        let req_cnt: i64 = db
            .query_row(
                "SELECT count(*) FROM chat_requests WHERE identity=?1 AND kind='plan'",
                [&identity],
                |r| r.get(0),
            )
            .unwrap();
        let matter_cnt: i64 = db
            .query_row(
                "SELECT count(*) FROM chat_open_matters WHERE identity=?1",
                [&identity],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(req_cnt, 0);
        assert_eq!(matter_cnt, 0);

        // Contrast delegation ("不要给 beta 建目标，给 alpha 登记一个草稿目标"):
        // mis-calling `project="beta"` is blocked by negated target scope, while `project="alpha"` succeeds!
        let mut act = message(db, "b4-action");
        act["text"] = json!("不要给 beta 建目标，给 alpha 登记一个草稿目标");
        let sent_act = begin(db, &act).unwrap();
        assert_eq!(sent_act["turn_intent"]["blocks_write"], false);
        launch_round(db, "b4-action", Some(0)).unwrap();
        let blocked_beta = requests::tool(
            db,
            &json!({
                "request_id":"b4-action","actor":actor,"attempt":1,"tool":"chat_goal",
                "args":{"action":"create","project":"beta","outcome":"WRONG-TARGET","scope":"s","acceptance":"a","verification":"v","dispatch":"register"}
            }),
        )
        .unwrap();
        assert_eq!(blocked_beta["state"], "blocked_by_turn_intent");
        let planned = requests::tool(
            db,
            &json!({
                "request_id":"b4-action","actor":actor,"attempt":1,"tool":"chat_goal",
                "args":{"action":"create","project":"alpha","outcome":"WANTED","scope":"s","acceptance":"a","verification":"v","dispatch":"register"}
            }),
        )
        .unwrap();
        assert_eq!(planned["state"], "waiting");
    }

    #[test]
    fn b6_v10_open_matters_pagination_search_stale_cursor_and_history_version_boundary() {
        let mut s = store();
        team(&mut s, "alpha");
        let db = &s.db;
        let actor = secretary_id(db).unwrap();

        // Seed 21 distinct failed proposals across 21 turns.
        for idx in 1..=21 {
            let key = format!("v10-seed-{idx:02}");
            let mut m = message(db, &key);
            let tag = if idx == 1 {
                "FIRST-SEMANTIC-MATTER-01".to_owned()
            } else {
                format!("LATER-MATTER-{idx:02}")
            };
            m["text"] = json!(format!("给 alpha 办理 {tag}"));
            begin(db, &m).unwrap();
            launch_round(db, &key, Some(0)).unwrap();
            let res = requests::tool(
                db,
                &json!({
                    "request_id":key,"actor":actor,"attempt":1,"tool":"chat_staffing",
                    "args":{"mode":"hire","project":"alpha","count":1,"harness":"pi","model":format!("fixture/missing-{idx:02}")},
                    "platform":{"installed":["pi"],"sources":[],"discovery":[]}
                }),
            )
            .unwrap();
            assert_eq!(res["state"], "unavailable");
            finish(
                db,
                &json!({"request_id":key,"attempt":1,"answer":format!("记录 {tag}")}),
            )
            .unwrap();
        }

        // Turn 22: summary_for_turn stays <= 4096 bytes and advertises open_total=21 & truncation_hint!
        begin(db, &message(db, "v10-recall")).unwrap();
        let t22 = launch_round(db, "v10-recall", Some(0)).unwrap();
        let om = &t22["open_matters"];
        assert!(om.to_string().len() <= 4096);
        assert_eq!(om["open_total"], 21);
        assert_eq!(om["open_truncated"], true);
        assert!(om["truncation_hint"].is_string());

        // 1) Paginate all 21 matters via cursor without pre-knowing CM-... ID!
        let p1 = requests::tool(
            db,
            &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_follow","args":{"action":"matters","project":"alpha"}}),
        )
        .unwrap();
        assert_eq!(p1["total"], 21);
        assert_eq!(p1["shown"], 20);
        assert_eq!(p1["truncated"], true);
        assert!(!p1.to_string().contains("FIRST-SEMANTIC-MATTER-01"));
        let cursor1 = p1["cursor"].clone();
        assert!(cursor1.is_object());

        let p2 = requests::tool(
            db,
            &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_follow","args":{"action":"matters","project":"alpha","cursor":cursor1}}),
        )
        .unwrap();
        assert_eq!(p2["shown"], 1);
        assert!(p2.to_string().contains("FIRST-SEMANTIC-MATTER-01"));
        let first_mid = p2["open"][0]["matter_id"].as_str().unwrap().to_owned();

        // 2) Semantic/keyword query finds FIRST-SEMANTIC-MATTER-01 in 1 call!
        let searched = requests::tool(
            db,
            &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_follow","args":{"action":"matters","project":"alpha","query":"FIRST-SEMANTIC-MATTER-01"}}),
        )
        .unwrap();
        assert_eq!(searched["total"], 1);
        assert_eq!(searched["open"][0]["matter_id"], first_mid);

        // 3) Same-turn repeated history, people, and staff_config lookups reuse cleanly (R10 & V10)!
        let h1 = requests::tool(
            db,
            &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_lookup","args":{"view":"history"}}),
        )
        .unwrap();
        let h1_ver = h1["version"].as_str().unwrap().to_owned();
        assert_ne!(h1["reused"], json!(true));
        let h2 = requests::tool(
            db,
            &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_lookup","args":{"view":"history"}}),
        )
        .unwrap();
        assert_eq!(h2["reused"], true);
        assert_eq!(h2["version"], h1_ver);

        // Dismissing one matter invalidates cursor1 with chat_page_changed!
        requests::tool(
            db,
            &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_follow","args":{"action":"dismiss","matter_id":first_mid}}),
        )
        .unwrap();
        assert_eq!(
            requests::tool(
                db,
                &json!({"request_id":"v10-recall","actor":actor,"attempt":1,"tool":"chat_follow","args":{"action":"matters","project":"alpha","cursor":cursor1}}),
            )
            .unwrap_err()
            .code(),
            "chat_page_changed"
        );
        finish(
            db,
            &json!({"request_id":"v10-recall","attempt":1,"answer":"回找完成"}),
        )
        .unwrap();

        // Next turn: finishing v10-recall advances the history version!
        begin(db, &message(db, "v10-next")).unwrap();
        launch_round(db, "v10-next", Some(0)).unwrap();
        let h_next = requests::tool(
            db,
            &json!({"request_id":"v10-next","actor":actor,"attempt":1,"tool":"chat_lookup","args":{"view":"history"}}),
        )
        .unwrap();
        assert_ne!(h_next["version"], json!(h1_ver));
        finish(
            db,
            &json!({"request_id":"v10-next","attempt":1,"answer":"ok"}),
        )
        .unwrap();
    }

    #[test]
    fn a3_a4_envelope_invalidation_categories_unified_states_and_live_receipt_drift() {
        let mut s = store();
        team(&mut s, "alpha");
        let actor = secretary_id(&s.db).unwrap();

        // 1. Propose a goal creation -> check envelope, category="unapproved_plan", unified_state="pending".
        begin(&s.db, &message(&s.db, "a3-t1")).unwrap();
        launch_round(&s.db, "a3-t1", Some(0)).unwrap();
        let prop = requests::tool(
            &s.db,
            &json!({
                "request_id":"a3-t1","actor":actor,"attempt":1,"tool":"chat_goal",
                "args":{"action":"create","project":"alpha","outcome":"A3-GOAL","scope":"s","acceptance":"a","verification":"v","dispatch":"register"}
            }),
        )
        .unwrap();
        assert_eq!(prop["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id":"a3-t1","attempt":1,"reason":"service_interrupted"}),
        )
        .unwrap();
        let card1 = requests::inspect(
            &s.db,
            &json!({"action":"personal.request","id":prop["request"]}),
        )
        .unwrap();
        assert_eq!(card1["category"], "unapproved_plan");
        assert_eq!(card1["unified_state"], "pending");
        assert_eq!(card1["envelope"]["project"], "alpha");
        assert_eq!(card1["envelope"]["audience"], "project_shared");
        assert!(card1["envelope"]["pre_versions"]["board_version"].is_number());

        // Approve card1, and verify duplicate concurrent decide("approve") replays idempotently!
        let auth1 = requests::decide(
            &s.db,
            &json!({"id":card1["id"],"revision":1,"decision":"approve"}),
        )
        .unwrap();
        let auth_replay = requests::decide(
            &s.db,
            &json!({"id":card1["id"],"revision":1,"decision":"approve"}),
        )
        .unwrap();
        assert_eq!(auth_replay["replay"], true);
        assert_eq!(auth_replay["id"], auth1["id"]);

        // Before perform runs, advance alpha's board version externally -> perform must invalidate
        // old approval ("replaced" / unified_state="invalidated") and issue a fresh review card!
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action":"create","version":Board::load(&tx,&p).unwrap().version,"request_id":"ext-1","outcome":"OTHER","scope":"s","acceptance":"a"}),
                None,
            )
            .unwrap();
            let replaced = perform(
                &tx,
                &json!({"id":card1["id"],"resume":true,"platform":{}}),
                16,
            )
            .unwrap()
            .value;
            assert_eq!(replaced["state"], "replaced");
            assert_eq!(replaced["unified_state"], "invalidated");
            let repl_id = replaced["replacement"].as_str().unwrap().to_owned();
            let fresh = requests::get(&tx, &repl_id).unwrap();
            let live = Board::load(&tx, &p).unwrap();
            assert_eq!(live.orders.len(), 1);
            assert_eq!(fresh["state"], "pending");
            assert_ne!(fresh["review_id"], card1["review_id"]);
            let binding = &fresh["effect"]["coordination"]["binding"];
            assert_eq!(binding["target"]["version"], live.version);
            assert_eq!(
                binding["leader"],
                card1["effect"]["coordination"]["binding"]["leader"]
            );
            tx.commit().unwrap();

            // Approve and execute the fresh replacement card!
            requests::decide(
                &s.db,
                &json!({"id":repl_id,"revision":2,"decision":"approve"}),
            )
            .unwrap();
            let tx2 = s.db.transaction().unwrap();
            let done = perform(
                &tx2,
                &json!({"id":repl_id,"resume":false,"platform":{}}),
                16,
            )
            .unwrap()
            .value;
            assert_eq!(done["state"], "done");
            assert_eq!(done["unified_state"], "completed");
            assert_eq!(done["confirmed"], true);
            assert!(done["receipt_ref"]["request_id"] == repl_id);
            assert!(
                done["receipt_summary"]["before"]["version"]
                    .as_u64()
                    .unwrap()
                    < done["receipt_summary"]["after"]["version"]
                        .as_u64()
                        .unwrap()
            );
            tx2.commit().unwrap();

            // Verify live_status in personal.evidence starts unchanged, then flips to changed=true after board advances!
            let turn_rec = receipt(&s.db, "a3-t1").unwrap();
            let repl_card =
                requests::inspect(&s.db, &json!({"action":"personal.request","id":repl_id}))
                    .unwrap();
            assert_eq!(repl_card["category"], "executed_operation");
            let ev_before = requests::evidence(
                &s.db,
                &json!({"action":"personal.evidence","to":turn_rec["to"],"request_id":"a3-t1","call_id":repl_card["call_id"]}),
            )
            .unwrap();
            assert_eq!(ev_before["request"]["live_status"]["changed"], false);

            let tx3 = s.db.transaction().unwrap();
            let p = Store::query_project(&tx3, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx3,
                "alpha",
                "0",
                &json!({"action":"create","version":Board::load(&tx3,&p).unwrap().version,"request_id":"ext-2","outcome":"LATER","scope":"s","acceptance":"a"}),
                None,
            )
            .unwrap();
            tx3.commit().unwrap();

            let ev_after = requests::evidence(
                &s.db,
                &json!({"action":"personal.evidence","to":turn_rec["to"],"request_id":"a3-t1","call_id":repl_card["call_id"]}),
            )
            .unwrap();
            assert_eq!(ev_after["request"]["live_status"]["changed"], true);
            assert!(ev_after["request"]["live_status"]["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("board_version_advanced")));

            // Negative confirmation preserved when an operation finishes in FAILED / NOT_ISSUED
            // or uncertain (ISSUED / UNCERTAIN):
            for (rid_neg, status_neg, want_reconcile, want_unified) in [
                ("neg-failed", "FAILED", false, "completed"),
                ("neg-not-issued", "NOT_ISSUED", false, "completed"),
                ("neg-uncertain", "UNCERTAIN", true, "reconcile_required"),
            ] {
                let fake_req = json!({
                    "id": rid_neg,
                    "revision": 1,
                    "turn": "a3-t1",
                    "call_id": "c-neg",
                    "review_id": "rev-neg",
                    "tool": "chat_delivery",
                    "requester": turn_rec["to"],
                    "effect": {"kind": "delivery", "action": "publish", "target": {"project": "alpha", "instance": knowledge::uid(&s.db, "alpha").unwrap()}},
                });
                s.db.execute(
                    "INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
                     VALUES(?1,?2,?3,'a3-t1','c-neg','plan',1,'s','executing',10,999999,?4)",
                    params![
                        rid_neg,
                        turn_rec["to"]["identity"].as_str(),
                        turn_rec["session"].as_str(),
                        fake_req.to_string()
                    ],
                )
                .unwrap();
                let mut res_val =
                    json!({"kind": "delivery", "status": status_neg, "confirmed": false});
                if want_reconcile {
                    res_val["reconcile_required"] = json!(true);
                }
                let published = requests::plans::test_publish_receipt(
                    &s.db,
                    &fake_req,
                    json!({"state": "done", "result": res_val}),
                )
                .unwrap();
                assert_eq!(published["confirmed"], false, "{status_neg}");
                assert_eq!(
                    published["receipt_summary"]["after"]["confirmed"], false,
                    "{status_neg}"
                );
                assert_eq!(published["unified_state"], want_unified, "{status_neg}");
                assert_eq!(
                    published["reconcile_required"] == true,
                    want_reconcile,
                    "{status_neg}"
                );
                // Even when effect.target.version was an older pre-operation board version (e.g. 1),
                // publish records the true post-operation board version so immediate drift check is unchanged!
                assert!(published["post_board_version"].is_number());
                let saved_req =
                    requests::inspect(&s.db, &json!({"action": "personal.request", "id": rid_neg}))
                        .unwrap();
                let drift_now = requests::plans::live_receipt_drift(&s.db, &saved_req).unwrap();
                assert_eq!(drift_now["changed"], false, "{status_neg}: {drift_now}");
            }
        }
    }

    #[test]
    fn history_lookup_cursor_advances_past_256_and_512_turn_scan_windows() {
        let s = store();
        let db = &s.db;
        let actor = secretary_id(db).unwrap();
        let base_msg = message(db, "hist-seed");
        let to = base_msg["to"].clone();
        let identity = to["identity"].as_str().unwrap().to_owned();

        // Seed 600 completed turns directly in personal_turns (seq 1..=600).
        {
            let tx = s.db.unchecked_transaction().unwrap();
            let mut ins = tx
                .prepare(
                    "INSERT INTO personal_turns(seq,identity,request_id,digest,status,body,created_ms,updated_ms)
                     VALUES(?1,?2,?3,?2,'done',?4,?5,?5)",
                )
                .unwrap();
            for i in 1..=600i64 {
                let req_id = format!("hist-600-{i:04}");
                let prompt = if i == 1 {
                    "ANCIENT-TURN-001 earliest note".to_owned()
                } else if (41..=50).contains(&i) || (581..=595).contains(&i) {
                    format!("RECURRING-MILESTONE note #{i}")
                } else {
                    format!("ordinary turn #{i}")
                };
                let body = json!({
                    "to": to,
                    "session": "sess-600",
                    "prompt": prompt,
                    "answer": format!("reply #{i}"),
                });
                ins.execute(params![i, identity, req_id, body.to_string(), 10_000 + i])
                    .unwrap();
            }
            drop(ins);
            tx.commit().unwrap();
        }

        // Start turn 601 and exercise both >256 pagination and >512 keyword scan windows.
        let mut active = message(db, "hist-active-601");
        active["text"] = json!("回查最早的历史对话");
        begin(db, &active).unwrap();
        launch_round(db, "hist-active-601", Some(0)).unwrap();

        // 1. Ordinary pagination walks all 600 turns across 60 pages (past the old 256 limit).
        let mut seen_seqs = Vec::new();
        let mut cursor = Value::Null;
        let mut first_page_cursor = Value::Null;
        for page_idx in 0..65 {
            if page_idx > 0 && page_idx % 12 == 0 {
                // Reset the per-turn 16-call safety counter so we can verify the unbroken
                // 60-page keyset cursor chain all the way from seq 600 down to seq 1.
                db.execute("DELETE FROM chat_calls WHERE turn='hist-active-601'", [])
                    .unwrap();
            }
            let mut args = json!({"view": "history"});
            if !cursor.is_null() {
                args["cursor"] = cursor.clone();
            }
            let page = requests::tool(
                db,
                &json!({"request_id": "hist-active-601", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": args}),
            )
            .unwrap();
            assert_eq!(page["total"], 600, "page {page_idx}");
            let arr = page["items"].as_array().unwrap();
            assert_eq!(arr.len(), 10, "page {page_idx}");
            for item in arr {
                seen_seqs.push(item["seq"].as_i64().unwrap());
            }
            if page_idx == 0 {
                first_page_cursor = page["cursor"].clone();
            }
            cursor = page["cursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        assert!(
            cursor.is_null(),
            "expected pagination to terminate at seq 1"
        );
        assert_eq!(seen_seqs.len(), 600);
        assert_eq!(*seen_seqs.first().unwrap(), 600);
        assert_eq!(*seen_seqs.last().unwrap(), 1);
        for pair in seen_seqs.windows(2) {
            assert_eq!(pair[0] - 1, pair[1]);
        }
        db.execute("DELETE FROM chat_calls WHERE turn='hist-active-601'", [])
            .unwrap();

        // 2. Keyword search for ANCIENT-TURN-001 (at seq 1, >512 turns older than seq 601):
        // window 1 scans 512 rows (600..=89), finds 0 matches, and returns a continuation cursor;
        // window 2 scans 88..=1 and finds seq 1!
        let q1 = requests::tool(
            db,
            &json!({
                "request_id": "hist-active-601",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "history", "query": "ANCIENT-TURN-001"}
            }),
        )
        .unwrap();
        assert_eq!(q1["items"].as_array().unwrap().len(), 0);
        assert_eq!(q1["scan_bounded"], true);
        assert!(q1["cursor"]["after"].is_string(), "q1: {q1}");

        let q2 = requests::tool(
            db,
            &json!({
                "request_id": "hist-active-601",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "history", "query": "ANCIENT-TURN-001", "cursor": q1["cursor"]}
            }),
        )
        .unwrap();
        assert_eq!(q2["items"].as_array().unwrap().len(), 1);
        assert_eq!(q2["items"][0]["seq"], 1);
        assert_eq!(q2["items"][0]["turn"], "hist-600-0001");
        assert!(q2["cursor"].is_null(), "q2: {q2}");

        // 3. Keyword search with matches spanning page cap AND multiple 512-row windows (25 total: 595..=581 and 50..=41).
        let mut matched_seqs = Vec::new();
        let mut q_cursor = Value::Null;
        for step in 0..5 {
            let mut args = json!({"view": "history", "query": "RECURRING-MILESTONE"});
            if !q_cursor.is_null() {
                args["cursor"] = q_cursor.clone();
            }
            let res = requests::tool(
                db,
                &json!({"request_id": "hist-active-601", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": args}),
            )
            .unwrap();
            for item in res["items"].as_array().unwrap() {
                matched_seqs.push(item["seq"].as_i64().unwrap());
            }
            q_cursor = res["cursor"].clone();
            if q_cursor.is_null() {
                break;
            }
            assert!(step < 4, "query pagination did not terminate");
        }
        let mut expected_matches: Vec<i64> = (581..=595).rev().collect();
        expected_matches.extend((41..=50).rev());
        assert_eq!(matched_seqs, expected_matches);

        // 4. Cross-query cursor reuse or malformed after is rejected.
        assert_eq!(
            requests::tool(
                db,
                &json!({
                    "request_id": "hist-active-601",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_lookup",
                    "args": {"view": "history", "query": "DIFFERENT", "cursor": first_page_cursor}
                }),
            )
            .unwrap_err()
            .code(),
            "chat_page_changed"
        );
        let mut bad_after = first_page_cursor.clone();
        bad_after["after"] = json!("0");
        assert_eq!(
            requests::tool(
                db,
                &json!({
                    "request_id": "hist-active-601",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_lookup",
                    "args": {"view": "history", "cursor": bad_after}
                }),
            )
            .unwrap_err()
            .code(),
            "invalid_cursor"
        );
    }

    #[test]
    fn c1_c2_v3_v4_progress_pagination_order_detail_and_single_order_cancel() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::CreateProject {
            name: "beta".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            for mut r in [
                json!({"action": "enable"}),
                json!({"action": "join", "agent": "8381", "harness": "codex"}),
                json!({"action": "leader", "agent": "8381"}),
            ] {
                let pb = Store::query_project(&tx, "beta").unwrap().unwrap();
                r["version"] = json!(Board::load(&tx, &pb).unwrap().version);
                r["request_id"] = json!(mint_random_hex(8).unwrap());
                Store::work_tx(&tx, "beta", "0", &r, None).unwrap();
            }
            tx.commit().unwrap();
        }
        let actor = secretary_id(&s.db).unwrap();

        // Grant session read permission on alpha & beta progress so we can inspect 0, 1, 12, 13, 19 orders cleanly.
        let mut t0 = message(&s.db, "c1-perm");
        t0["text"] = json!("查看 alpha 进度");
        reviewed_begin(&s.db, &t0).unwrap();
        launch_round(&s.db, "c1-perm", Some(0)).unwrap();
        let ask_alpha = requests::tool(
            &s.db,
            &json!({"request_id": "c1-perm", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress"}}),
        )
        .unwrap();
        assert_eq!(ask_alpha["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "c1-perm", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let dec_alpha = requests::decide(
            &s.db,
            &json!({"id": ask_alpha["request"], "revision": ask_alpha["revision"], "decision": "session"}),
        )
        .unwrap();
        // Verify 0-order board projection right from the permission continuation!
        let p0 = launch_round(&s.db, "c1-perm", Some(1)).unwrap()["continuation"].clone();
        assert_eq!(p0["total"], 0);
        assert_eq!(p0["shown"], 0);
        assert_eq!(p0["truncated"], false);
        assert!(p0["cursor"].is_null());
        assert_eq!(dec_alpha["unified_state"], "completed");
        finish(
            &s.db,
            &json!({"request_id": "c1-perm", "attempt": 2, "answer": "alpha empty"}),
        )
        .unwrap();

        // Seed beta with a same-titled order to verify cross-project isolation.
        {
            let tx = s.db.transaction().unwrap();
            let pb = Store::query_project(&tx, "beta").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "beta",
                "0",
                &json!({"action": "create", "version": Board::load(&tx, &pb).unwrap().version, "request_id": "beta-same-1", "outcome": "SHARED-TITLE-01", "scope": "beta-s", "acceptance": "beta-a"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }

        // Helper to append root orders on alpha and verify 1, 12, 13, 19 counts via pagination.
        let add_alpha_order =
            |db: &mut Connection, idx: usize, title: &str, draft: bool| -> String {
                let tx = db.transaction().unwrap();
                let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
                let out = Store::work_tx(
                    &tx,
                    "alpha",
                    "0",
                    &json!({
                        "action": "create",
                        "version": Board::load(&tx, &p).unwrap().version,
                        "request_id": format!("alpha-create-{idx}"),
                        "draft": draft,
                        "outcome": title,
                        "scope": format!("scope-{idx}"),
                        "acceptance": format!("accept-{idx}"),
                    }),
                    None,
                )
                .unwrap();
                tx.commit().unwrap();
                out.value["id"].as_str().unwrap().to_owned()
            };

        let mut expected_ids = Vec::new();
        for target_count in [1usize, 12, 13, 19] {
            while expected_ids.len() < target_count {
                let n = expected_ids.len() + 1;
                let title = if n == 1 {
                    "SHARED-TITLE-01".to_owned()
                } else {
                    format!("ALPHA-QUEUE-{n:02}")
                };
                let is_draft = n == 19;
                expected_ids.push(add_alpha_order(&mut s.db, n, &title, is_draft));
            }
            let tid = format!("c1-count-{target_count}");
            let mut m = message(&s.db, &tid);
            m["text"] = json!(format!("核对 alpha {target_count} 张工单"));
            reviewed_begin(&s.db, &m).unwrap();
            launch_round(&s.db, &tid, Some(0)).unwrap();

            let mut collected = Vec::new();
            let mut cur = Value::Null;
            let mut pages = 0usize;
            loop {
                pages += 1;
                let mut args = json!({"project": "alpha", "view": "progress"});
                if !cur.is_null() {
                    args["cursor"] = cur.clone();
                }
                let res = requests::tool(
                    &s.db,
                    &json!({"request_id": tid, "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": args}),
                )
                .unwrap();
                assert_eq!(res["total"], target_count);
                assert_eq!(res["sort_order"], "queue_position");
                for row in res["orders"].as_array().unwrap() {
                    collected.push(row["order_id"].as_str().unwrap().to_owned());
                }
                if target_count <= 12 {
                    assert_eq!(res["truncated"], false);
                    assert!(res["truncation_reason"].is_null());
                    assert!(res["cursor"].is_null());
                } else if pages == 1 {
                    assert_eq!(res["shown"], 12);
                    assert_eq!(res["truncated"], true);
                    assert_eq!(res["truncation_reason"], "page_limit");
                    assert!(res["cursor"].is_object());
                }
                cur = res["cursor"].clone();
                if cur.is_null() {
                    break;
                }
            }
            assert_eq!(collected, expected_ids, "count={target_count}");
            finish(
                &s.db,
                &json!({"request_id": tid, "attempt": 1, "answer": "ok"}),
            )
            .unwrap();
        }

        // Verify filter="queued" (18 READY vs 1 DRAFT), order_id detail lookup, and stale cursor invalidation!
        let mut tf = message(&s.db, "c1-filter-detail");
        tf["text"] = json!("按状态过滤与按单补读 alpha 工单");
        reviewed_begin(&s.db, &tf).unwrap();
        launch_round(&s.db, "c1-filter-detail", Some(0)).unwrap();

        let queued_p1 = requests::tool(
            &s.db,
            &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "filter": "queued"}}),
        )
        .unwrap();
        assert_eq!(queued_p1["total"], 18);
        assert_eq!(queued_p1["board_total"], 19);
        assert_eq!(queued_p1["shown"], 12);
        let stale_cur = queued_p1["cursor"].clone();
        assert!(stale_cur.is_object());

        // Switching filter with page-1 cursor from filter="queued" is rejected with chat_page_changed!
        assert_eq!(
            requests::tool(
                &s.db,
                &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "filter": "draft", "cursor": stale_cur}}),
            )
            .unwrap_err()
            .code(),
            "chat_page_changed"
        );

        let draft_only = requests::tool(
            &s.db,
            &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "filter": "draft"}}),
        )
        .unwrap();
        assert_eq!(draft_only["total"], 1);
        assert_eq!(draft_only["orders"][0]["order_id"], expected_ids[18]);

        // Single-order detail lookup (`order_id`) returns full sanitized scope/acceptance & cancellable status.
        let detail = requests::tool(
            &s.db,
            &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "order_id": expected_ids[1]}}),
        )
        .unwrap();
        assert_eq!(detail["found"], true);
        assert_eq!(detail["order"]["queue_position"], 2);
        assert_eq!(detail["order"]["scope"], "scope-2");
        assert_eq!(detail["order"]["acceptance"], "accept-2");
        assert_eq!(detail["order"]["cancellable"], true);

        let missing_detail = requests::tool(
            &s.db,
            &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "order_id": "WO-NONEXISTENT"}}),
        )
        .unwrap();
        assert_eq!(missing_detail["found"], false);
        assert_eq!(missing_detail["reason"], "work_order_not_found");

        // Concurrent board modification (hold order #1) invalidates `stale_cur` with chat_page_changed!
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action": "hold", "id": expected_ids[0], "version": Board::load(&tx, &p).unwrap().version, "request_id": "hold-1"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            requests::tool(
                &s.db,
                &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "filter": "queued", "cursor": stale_cur}}),
            )
            .unwrap_err()
            .code(),
            "chat_page_changed"
        );

        // Because this turn switched filters ("queued" -> "draft"), observed_orders marks ordinal_ambiguous=true,
        // so ordinal "第二张" refuses to guess and opens a paged 19-candidate clarification card (`paged_total == 19`)!
        let ambig_try = requests::tool(
            &s.db,
            &json!({"request_id": "c1-filter-detail", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": "第二张"}}),
        )
        .unwrap();
        assert_eq!(ambig_try["state"], "waiting");
        let ambig_req = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": ambig_try["request"]}),
        )
        .unwrap();
        assert_eq!(ambig_req["kind"], "question");
        assert_eq!(ambig_req["paged_total"], 19);
        assert_eq!(ambig_req["choices"].as_array().unwrap().len(), 8);
        assert_eq!(ambig_req["allow_text"], true);
        finish(
            &s.db,
            &json!({"request_id": "c1-filter-detail", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": ambig_try["request"], "revision": ambig_try["revision"], "decision": "cancel"}),
        )
        .unwrap();

        // C2: Single-page display ordinal ("第二张") + pre-approval zero writes + concurrent drift replacement + approval & receipt drift!
        let mut tc2 = message(&s.db, "c2-ordinal-cancel");
        tc2["text"] = json!("只取消 alpha 里第二张工单");
        reviewed_begin(&s.db, &tc2).unwrap();
        launch_round(&s.db, "c2-ordinal-cancel", Some(0)).unwrap();
        let page1 = requests::tool(
            &s.db,
            &json!({"request_id": "c2-ordinal-cancel", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress"}}),
        )
        .unwrap();
        assert_eq!(page1["orders"][1]["order_id"], expected_ids[1]);

        let b_ver_before = {
            let p = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            Board::load(&s.db, &p).unwrap().version
        };
        let prop = requests::tool(
            &s.db,
            &json!({"request_id": "c2-ordinal-cancel", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": "第二张"}}),
        )
        .unwrap();
        assert_eq!(prop["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "c2-ordinal-cancel", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let plan_id = prop["request"].as_str().unwrap().to_owned();
        let card = requests::inspect(&s.db, &json!({"action": "personal.request", "id": plan_id}))
            .unwrap();
        assert_eq!(card["effect"]["kind"], "order");
        assert_eq!(card["effect"]["action"], "cancel");
        assert_eq!(card["effect"]["work_order"]["id"], expected_ids[1]);
        assert_eq!(card["effect"]["work_order"]["queue_position"], 2);

        // Pre-approval: board version & order state are completely unchanged!
        {
            let p = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let b = Board::load(&s.db, &p).unwrap();
            assert_eq!(b.version, b_ver_before);
            assert_eq!(b.orders[1].state, "READY");
        }

        // Inject concurrent board change before executing approval -> old approval is invalidated ("replaced"), 0 orders cancelled!
        requests::decide(
            &s.db,
            &json!({"id": plan_id, "revision": prop["revision"], "decision": "approve"}),
        )
        .unwrap();
        let extra_id = add_alpha_order(&mut s.db, 20, "ALPHA-CONCURRENT-NEW", false);
        let repl_id = {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"id": plan_id, "resume": true, "platform": {}}),
                16,
            )
            .unwrap()
            .value;
            assert_eq!(out["state"], "replaced");
            assert_eq!(out["unified_state"], "invalidated");
            let rid = out["replacement"].as_str().unwrap().to_owned();
            tx.commit().unwrap();
            rid
        };
        {
            let p = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let b = Board::load(&s.db, &p).unwrap();
            assert_eq!(b.orders[1].state, "READY");
            assert_eq!(b.orders[b.index(&extra_id).unwrap()].state, "READY");
        }

        // Approve the refreshed replacement plan -> cancels ONLY expected_ids[1], leaving extra_id & beta untouched!
        let repl_card =
            requests::inspect(&s.db, &json!({"action": "personal.request", "id": repl_id}))
                .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": repl_id, "revision": repl_card["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let done = perform(
                &tx,
                &json!({"id": repl_id, "resume": false, "platform": {}}),
                16,
            )
            .unwrap()
            .value;
            assert_eq!(done["state"], "done");
            assert_eq!(done["unified_state"], "completed");
            assert_eq!(done["confirmed"], true);
            assert_eq!(done["result"]["order_id"], expected_ids[1]);
            assert_eq!(done["result"]["state"], "CANCELLED");
            assert_eq!(
                done["receipt_summary"]["target"]["order_id"],
                expected_ids[1]
            );
            assert_eq!(done["receipt_summary"]["before"]["order_state"], "READY");
            assert_eq!(done["receipt_summary"]["after"]["status"], "CANCELLED");
            tx.commit().unwrap();
        }
        {
            let pa = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let ba = Board::load(&s.db, &pa).unwrap();
            assert_eq!(ba.orders[1].state, "CANCELLED");
            assert_eq!(ba.orders[0].state, "READY");
            assert_eq!(ba.orders[ba.index(&extra_id).unwrap()].state, "READY");
            let pb = Store::query_project(&s.db, "beta").unwrap().unwrap();
            let bb = Board::load(&s.db, &pb).unwrap();
            assert_eq!(bb.orders[0].state, "READY");
        }
        let saved_done =
            requests::inspect(&s.db, &json!({"action": "personal.request", "id": repl_id}))
                .unwrap();
        assert_eq!(
            requests::plans::live_receipt_drift(&s.db, &saved_done).unwrap()["changed"],
            false
        );

        // Already-cancelled order, active running order, and parent with open child subtask are all blocked cleanly!
        let mut t_guards = message(&s.db, "c2-guards");
        t_guards["text"] = json!("校验取消拦截规则");
        reviewed_begin(&s.db, &t_guards).unwrap();
        launch_round(&s.db, "c2-guards", Some(0)).unwrap();

        let already = requests::tool(
            &s.db,
            &json!({"request_id": "c2-guards", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": expected_ids[1]}}),
        )
        .unwrap();
        assert_eq!(already["state"], "unavailable");
        assert_eq!(already["reason"], "order_already_cancelled");

        // Create a child subtask under expected_ids[2] by leader ("8382") and verify unfinished_children blocks parent cancel,
        // while cancelling the child subtask succeeds!
        let leader_id = {
            let p = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            Board::load(&s.db, &p).unwrap().leader.unwrap()
        };
        let child_id = {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            // Release hold on expected_ids[0] is unrelated; expected_ids[2] is unlocked READY root goal.
            let b = Board::load(&tx, &p).unwrap();
            let member_id = b.seats.keys().find(|k| *k != &leader_id).unwrap().clone();
            let out = Store::work_tx(
                &tx,
                "alpha",
                &leader_id,
                &json!({
                    "action": "create",
                    "version": b.version,
                    "request_id": "leader-sub-1",
                    "parent": expected_ids[2],
                    "owner": member_id,
                    "outcome": "ALPHA-CHILD-SUBTASK",
                    "scope": "sub-s",
                    "acceptance": "sub-a",
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value["id"].as_str().unwrap().to_owned()
        };

        let parent_blocked = requests::tool(
            &s.db,
            &json!({"request_id": "c2-guards", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": expected_ids[2]}}),
        )
        .unwrap();
        assert_eq!(parent_blocked["state"], "unavailable");
        assert_eq!(parent_blocked["reason"], "unfinished_children");

        // Simulate active run on expected_ids[3] -> blocked with active_work_run!
        s.db.execute(
            "INSERT INTO work_runs(id,project,order_id,owner,started_ms) VALUES('run-live-3','alpha',?1,?2,12345)",
            params![expected_ids[3], leader_id],
        )
        .unwrap();
        let active_blocked = requests::tool(
            &s.db,
            &json!({"request_id": "c2-guards", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": expected_ids[3]}}),
        )
        .unwrap();
        assert_eq!(active_blocked["state"], "unavailable");
        assert_eq!(active_blocked["reason"], "active_work_run");
        s.db.execute(
            "UPDATE work_runs SET ended_ms=12399 WHERE id='run-live-3'",
            [],
        )
        .unwrap();

        // Propose cancelling child subtask -> succeeds and shows parent_order impact!
        let child_prop = requests::tool(
            &s.db,
            &json!({"request_id": "c2-guards", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": child_id}}),
        )
        .unwrap();
        assert_eq!(child_prop["state"], "waiting");
        let child_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": child_prop["request"]}),
        )
        .unwrap();
        assert_eq!(child_card["effect"]["work_order"]["kind"], "subtask");
        assert_eq!(
            child_card["effect"]["impact"]["parent_order"]["id"],
            expected_ids[2]
        );
        assert_eq!(child_card["effect"]["impact"]["wakes_parent"], true);
        finish(
            &s.db,
            &json!({"request_id": "c2-guards", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": child_prop["request"], "revision": child_prop["revision"], "decision": "cancel"}),
        )
        .unwrap();

        // Add two more orders on beta first so beta has 3 open orders (1 SHARED-TITLE-01, 2 BETA-KW-*)
        {
            let tx = s.db.transaction().unwrap();
            for k in 2..=3 {
                let pb = Store::query_project(&tx, "beta").unwrap().unwrap();
                Store::work_tx(
                    &tx,
                    "beta",
                    "0",
                    &json!({"action": "create", "version": Board::load(&tx, &pb).unwrap().version, "request_id": format!("beta-extra-{k}"), "outcome": format!("BETA-KW-{k}"), "scope": "s", "acceptance": "a"}),
                    None,
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }

        // Same-turn keyword `query` switch marks ordinal_ambiguous=true (refusing blind ordinal cancellation),
        // and single-order detail with 300 open children stays well within the 24 KiB record cap!
        let mut t_rel = message(&s.db, "c1-query-and-300-children");
        t_rel["text"] = json!("校验同轮关键词切换与多子单详情体积上限");
        reviewed_begin(&s.db, &t_rel).unwrap();
        launch_round(&s.db, "c1-query-and-300-children", Some(0)).unwrap();

        // First progress lookup on beta (`query: "SHARED"`) prompts for session read permission
        let ask_beta = requests::tool(
            &s.db,
            &json!({"request_id": "c1-query-and-300-children", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "beta", "view": "progress", "query": "SHARED"}}),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "c1-query-and-300-children", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": ask_beta["request"], "revision": ask_beta["revision"], "decision": "session"}),
        )
        .unwrap();
        launch_round(&s.db, "c1-query-and-300-children", Some(1)).unwrap();

        // Second progress lookup on beta in the same turn with a DIFFERENT `query` ("BETA-KW"):
        requests::tool(
            &s.db,
            &json!({"request_id": "c1-query-and-300-children", "actor": actor, "attempt": 2, "tool": "chat_lookup", "args": {"project": "beta", "view": "progress", "query": "BETA-KW"}}),
        )
        .unwrap();
        // Now ordinal "第二张" on beta MUST clarify (`kind == "question"`) rather than proposing a plan card (`kind == "plan"`)!
        let kw_ambig = requests::tool(
            &s.db,
            &json!({"request_id": "c1-query-and-300-children", "actor": actor, "attempt": 2, "tool": "chat_order", "args": {"action": "cancel", "project": "beta", "order": "第二张"}}),
        )
        .unwrap();
        assert_eq!(kw_ambig["state"], "waiting");
        let kw_req = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": kw_ambig["request"]}),
        )
        .unwrap();
        assert_eq!(
            kw_req["kind"], "question",
            "changing query must trigger clarification rather than silent ordinal plan: {kw_req}"
        );
        finish(
            &s.db,
            &json!({"request_id": "c1-query-and-300-children", "attempt": 2, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": kw_ambig["request"], "revision": kw_ambig["revision"], "decision": "cancel"}),
        )
        .unwrap();

        // Seed 300 open child subtasks on alpha under expected_ids[2] and inspect `order_id` detail!
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let b = Board::load(&tx, &p).unwrap();
            let member_id = b.seats.keys().find(|k| *k != &leader_id).unwrap().clone();
            for c_idx in 0..299 {
                let p_cur = Store::query_project(&tx, "alpha").unwrap().unwrap();
                let v_cur = Board::load(&tx, &p_cur).unwrap().version;
                Store::work_tx(
                    &tx,
                    "alpha",
                    &leader_id,
                    &json!({
                        "action": "create",
                        "version": v_cur,
                        "request_id": format!("bulk-sub-{c_idx}"),
                        "parent": expected_ids[2],
                        "owner": member_id,
                        "outcome": format!("SUB-{c_idx:03}"),
                        "scope": format!("sub-scope-{c_idx}"),
                        "acceptance": "a",
                    }),
                    None,
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let mut t_big = message(&s.db, "c1-300-children-detail");
        t_big["text"] = json!("查看有 300 张子单的根目标详情");
        reviewed_begin(&s.db, &t_big).unwrap();
        launch_round(&s.db, "c1-300-children-detail", Some(0)).unwrap();
        let big_detail = requests::tool(
            &s.db,
            &json!({"request_id": "c1-300-children-detail", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "order_id": expected_ids[2]}}),
        )
        .unwrap();
        assert_eq!(big_detail["found"], true);
        assert_eq!(big_detail["order"]["open_children_count"], 300);
        assert_eq!(big_detail["order"]["open_children_truncated"], true);
        assert_eq!(
            big_detail["order"]["open_children"]
                .as_array()
                .unwrap()
                .len(),
            24
        );
        assert_eq!(big_detail["truncated"], true);
        assert_eq!(
            big_detail["truncation_reason"],
            "relationship_preview_limit"
        );
        assert!(big_detail.to_string().len() < 12_288);
    }

    #[test]
    fn c4_v5_paged_clarification_0_1_8_9_10_candidates_and_oversized_blocker_bounds() {
        let mut s = store();
        team(&mut s, "alpha");
        let actor = secretary_id(&s.db).unwrap();

        let add_goal = |db: &mut Connection, idx: usize| -> String {
            let tx = db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let out = Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": Board::load(&tx, &p).unwrap().version,
                    "request_id": format!("c4-g-{idx}"),
                    "outcome": format!("C4-GOAL-{idx:02}"),
                    "scope": format!("c4-scope-{idx}"),
                    "acceptance": "a",
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value["id"].as_str().unwrap().to_owned()
        };

        // 0 candidates -> Unavailable("no_matching_goal") / Unavailable("no_open_orders")
        let mut t0 = message(&s.db, "c4-0");
        t0["text"] = json!("运行或取消一个目标");
        reviewed_begin(&s.db, &t0).unwrap();
        launch_round(&s.db, "c4-0", Some(0)).unwrap();
        let g0 = requests::tool(
            &s.db,
            &json!({"request_id": "c4-0", "actor": actor, "attempt": 1, "tool": "chat_goal", "args": {"action": "run", "project": "alpha"}}),
        )
        .unwrap();
        assert_eq!(g0["state"], "unavailable");
        assert_eq!(g0["reason"], "no_matching_goal");
        let o0 = requests::tool(
            &s.db,
            &json!({"request_id": "c4-0", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha"}}),
        )
        .unwrap();
        assert_eq!(o0["state"], "unavailable");
        assert_eq!(o0["reason"], "no_open_orders");
        finish(
            &s.db,
            &json!({"request_id": "c4-0", "attempt": 1, "answer": "0"}),
        )
        .unwrap();

        // 1, 8, 9, 10 candidates
        let mut ids = Vec::new();
        for count in [1usize, 8, 9, 10] {
            while ids.len() < count {
                let n = ids.len() + 1;
                ids.push(add_goal(&mut s.db, n));
            }
            let tid = format!("c4-n-{count}");
            let mut m = message(&s.db, &tid);
            m["text"] = json!(format!("在 {count} 个目标里挑一个开工"));
            reviewed_begin(&s.db, &m).unwrap();
            launch_round(&s.db, &tid, Some(0)).unwrap();
            let res = requests::tool(
                &s.db,
                &json!({"request_id": tid, "actor": actor, "attempt": 1, "tool": "chat_goal", "args": {"action": "run", "project": "alpha"}}),
            )
            .unwrap();
            assert_eq!(res["state"], "waiting", "count={count}: {res}");
            finish(
                &s.db,
                &json!({"request_id": tid, "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            let card = requests::inspect(
                &s.db,
                &json!({"action": "personal.request", "id": res["request"]}),
            )
            .unwrap();
            if count == 1 {
                // Sole candidate directly proposes the reviewable plan card!
                assert_eq!(card["kind"], "plan");
                requests::decide(
                    &s.db,
                    &json!({"id": res["request"], "revision": res["revision"], "decision": "deny"}),
                )
                .unwrap();
            } else if count == 8 {
                assert_eq!(card["kind"], "question");
                assert_eq!(card["choices"].as_array().unwrap().len(), 8);
                assert!(card["choices"][0].as_str().unwrap().contains("[目标]"));
                requests::decide(
                    &s.db,
                    &json!({"id": res["request"], "revision": res["revision"], "decision": "cancel"}),
                )
                .unwrap();
            } else if count == 9 {
                // Page 1 has 7 items + Next (8 choices total); Next flips to Page 2 (items 8..=9 + Previous = 3 choices)!
                assert_eq!(card["kind"], "question");
                assert_eq!(card["paged_total"], 9);
                assert_eq!(card["choices"].as_array().unwrap().len(), 8);
                let flip = requests::decide(
                    &s.db,
                    &json!({"id": res["request"], "revision": res["revision"], "decision": "answer", "choices": [8]}),
                )
                .unwrap();
                assert_eq!(flip["state"], "paged");
                let page2 = &flip["next_request"];
                assert_eq!(page2["paged_offset"], 7);
                assert_eq!(page2["choices"].as_array().unwrap().len(), 3);
                // Flip back to Page 1 via Previous (#3)
                let back = requests::decide(
                    &s.db,
                    &json!({"id": page2["id"], "revision": page2["revision"], "decision": "answer", "choices": [3]}),
                )
                .unwrap();
                assert_eq!(back["state"], "paged");
                assert_eq!(back["next_request"]["paged_offset"], 0);
                requests::decide(
                    &s.db,
                    &json!({"id": back["next_id"], "revision": back["revision"], "decision": "cancel"}),
                )
                .unwrap();
            } else {
                // count == 10: flip to Page 2, pick item #3 on Page 2 (global candidate #10!), verify continuation!
                assert_eq!(card["paged_total"], 10);
                let flip = requests::decide(
                    &s.db,
                    &json!({"id": res["request"], "revision": res["revision"], "decision": "answer", "choices": [8]}),
                )
                .unwrap();
                let page2 = &flip["next_request"];
                assert_eq!(page2["choices"].as_array().unwrap().len(), 4); // items 8, 9, 10 + Previous
                let picked = requests::decide(
                    &s.db,
                    &json!({"id": page2["id"], "revision": page2["revision"], "decision": "answer", "choices": [3]}),
                )
                .unwrap();
                assert_eq!(picked["state"], "answered");
                let resumed = launch_round(&s.db, &tid, Some(1)).unwrap();
                assert_eq!(resumed["continuation"]["selected_index"], 10);
                let chosen_label = resumed["continuation"]["choices"][0]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert!(chosen_label.contains("C4-GOAL-10"), "{chosen_label}");
                // Feeding chosen_label directly back to chat_goal resolves goal #10 cleanly!
                let prop10 = requests::tool(
                    &s.db,
                    &json!({"request_id": tid, "actor": actor, "attempt": 2, "tool": "chat_goal", "args": {"action": "run", "project": "alpha", "goal": chosen_label}}),
                )
                .unwrap();
                assert_eq!(prop10["state"], "waiting");
                let plan10 = requests::inspect(
                    &s.db,
                    &json!({"action": "personal.request", "id": prop10["request"]}),
                )
                .unwrap();
                assert_eq!(plan10["kind"], "plan");
                assert_eq!(plan10["effect"]["order"]["id"], ids[9]);
                finish(
                    &s.db,
                    &json!({"request_id": tid, "attempt": 2, "reason": "service_interrupted"}),
                )
                .unwrap();
                requests::decide(
                    &s.db,
                    &json!({"id": prop10["request"], "revision": prop10["revision"], "decision": "deny"}),
                )
                .unwrap();
            }
        }

        // Oversized blocker row check (PRRT_kwDOV9jTzs7I3w3e):
        // Create 440 additional open orders and 1 order depending on all 450 open orders (`450` `dependency:<id>` blockers!).
        while ids.len() < 450 {
            let n = ids.len() + 1;
            ids.push(add_goal(&mut s.db, n));
        }
        let heavy_id = {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let mut b = Board::load(&tx, &p).unwrap();
            let out = Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": b.version,
                    "request_id": "c4-heavy-dep",
                    "outcome": "HEAVY-450-DEPS",
                    "scope": "heavy-scope",
                    "acceptance": "a",
                }),
                None,
            )
            .unwrap();
            let hid = out.value["id"].as_str().unwrap().to_owned();
            b = Board::load(&tx, &p).unwrap();
            let hidx = b.index(&hid).unwrap();
            b.orders[hidx].depends_on = ids.clone();
            b.version += 1;
            b.save(&tx, "alpha").unwrap();
            tx.commit().unwrap();
            hid
        };

        // Grant session read permission and read both progress list (query="HEAVY-450-DEPS") and order_id detail!
        let mut th = message(&s.db, "c4-heavy-read");
        th["text"] = json!("读取 450 项依赖阻塞的工单");
        reviewed_begin(&s.db, &th).unwrap();
        launch_round(&s.db, "c4-heavy-read", Some(0)).unwrap();
        let ask_h = requests::tool(
            &s.db,
            &json!({"request_id": "c4-heavy-read", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "query": "HEAVY-450-DEPS"}}),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "c4-heavy-read", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": ask_h["request"], "revision": ask_h["revision"], "decision": "session"}),
        )
        .unwrap();
        let list_heavy =
            launch_round(&s.db, "c4-heavy-read", Some(1)).unwrap()["continuation"].clone();
        assert_eq!(list_heavy["total"], 1);
        assert_eq!(list_heavy["orders"][0]["order_id"], heavy_id);
        assert_eq!(
            list_heavy["orders"][0]["blockers"]
                .as_array()
                .unwrap()
                .len(),
            16
        );
        assert!(list_heavy["orders"][0]["blockers_count"].as_u64().unwrap() >= 450);
        assert_eq!(list_heavy["orders"][0]["blockers_truncated"], true);
        assert!(list_heavy.to_string().len() < 12_288);

        let det_heavy = requests::tool(
            &s.db,
            &json!({"request_id": "c4-heavy-read", "actor": actor, "attempt": 2, "tool": "chat_lookup", "args": {"project": "alpha", "view": "progress", "order_id": heavy_id}}),
        )
        .unwrap();
        assert_eq!(det_heavy["found"], true);
        assert_eq!(det_heavy["order"]["blockers"].as_array().unwrap().len(), 16);
        assert_eq!(det_heavy["order"]["blockers_truncated"], true);
        assert_eq!(det_heavy["order"]["depends_on_count"], 450);
        assert_eq!(det_heavy["order"]["depends_on_truncated"], true);
        assert!(det_heavy.to_string().len() < 12_288);
    }

    #[test]
    fn cancel_batch_is_atomic_rolls_back_mid_batch_error_and_replays_idempotently() {
        let mut s = store();
        team(&mut s, "alpha");
        let uid = knowledge::uid(&s.db, "alpha").unwrap();
        let mut order_ids = Vec::new();
        for idx in 1..=3 {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let b = Board::load(&tx, &p).unwrap();
            let out = Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": b.version,
                    "request_id": format!("cb-seed-{idx}"),
                    "outcome": format!("CB-ORD-{idx}"),
                    "scope": format!("cb-scope-{idx}"),
                    "acceptance": "a",
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
            order_ids.push(out.value["id"].as_str().unwrap().to_owned());
        }

        // Inject an active delivery_plans row referencing order #3 on a snapshot project record
        // so `after_action` (`delivery::plan::guard`) fails with `immutable_delivery_plan`
        // AFTER orders #1 and #2 have already executed inside `SAVEPOINT cancel_batch`!
        s.db.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        s.db.execute(
            "INSERT INTO delivery_plans(uid,goal,order_id,revision,snapshot_id,requests,targets,delivery_ids)
             VALUES(?1,?2,?2,1,'snap-1','[]','[]','[\"d-1\"]')",
            params![uid, order_ids[2]],
        )
        .unwrap();
        s.db.execute_batch("PRAGMA foreign_keys = ON").unwrap();

        let p0 = Store::query_project(&s.db, "alpha").unwrap().unwrap();
        let mut p_snap = p0.clone();
        p_snap.snapshot_id = Some("snap-1".into());
        let b_before = Board::load(&s.db, &p0).unwrap();
        let mut b_mem = b_before.clone();
        let err = b_mem
            .cancel_batch(
                &s.db,
                &p_snap,
                "0",
                &json!({
                    "action": "cancel.batch",
                    "version": b_before.version,
                    "expected_instance": uid,
                    "request_id": "cb-mid-fail",
                    "orders": [
                        {"id": order_ids[0], "version": 1},
                        {"id": order_ids[1], "version": 1},
                        {"id": order_ids[2], "version": 1},
                    ],
                }),
            )
            .unwrap_err();
        assert_eq!(err.code(), "immutable_delivery_plan");
        // In-memory board AND SQLite state were rolled back completely (order #1 and #2 still READY v1!).
        for (i, o) in b_mem.orders.iter().enumerate() {
            assert_eq!(o.state, "READY", "order {i} mutated despite rollback");
            assert_eq!(o.version, 1);
        }

        // Remove the active delivery guard and run via `Store::work_tx`, then replay identical `request_id`.
        s.db.execute("DELETE FROM delivery_plans WHERE uid=?1", [&uid])
            .unwrap();
        let req = json!({
            "action": "cancel.batch",
            "version": b_before.version,
            "expected_instance": uid,
            "request_id": "cb-atomic-ok",
            "orders": [
                {"id": order_ids[0], "version": 1},
                {"id": order_ids[1], "version": 1},
                {"id": order_ids[2], "version": 1},
            ],
        });
        let first = {
            let tx = s.db.transaction().unwrap();
            let out = Store::work_tx(&tx, "alpha", "0", &req, None).unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(first["cancelled_count"], 3);
        let b_after = Board::load(&s.db, &p0).unwrap();
        assert_eq!(b_after.version, b_before.version + 1);
        assert!(b_after
            .orders
            .iter()
            .all(|o| o.state == "CANCELLED" && o.version == 2));

        let replayed = {
            let tx = s.db.transaction().unwrap();
            let out = Store::work_tx(&tx, "alpha", "0", &req, None).unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(replayed, first);
        assert_eq!(Board::load(&s.db, &p0).unwrap().version, b_after.version);
    }

    #[test]
    fn clear_queue_handles_drift_replacement_obsolete_invalidation_and_64_batch_split() {
        let mut s = store();
        team(&mut s, "alpha");
        let actor = secretary_id(&s.db).unwrap();
        let add_order = |db: &mut Connection, idx: usize, hold: bool| -> String {
            let tx = db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let b = Board::load(&tx, &p).unwrap();
            let out = Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": b.version,
                    "request_id": format!("cq-ord-{idx}-{hold}"),
                    "outcome": format!("CQ-ORD-{idx:02}"),
                    "scope": format!("cq-scope-{idx}-{hold}"),
                    "acceptance": "a",
                    "hold": hold,
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value["id"].as_str().unwrap().to_owned()
        };

        let id1 = add_order(&mut s.db, 1, false);
        let id2 = add_order(&mut s.db, 2, false);
        let id_held = add_order(&mut s.db, 3, true);

        // 1. Omitting `include_held` when a held READY order exists asks a scope clarification question!
        let mut t1 = message(&s.db, "cq-turn-1");
        t1["text"] = json!("把 alpha 排队的工单清空");
        begin(&s.db, &t1).unwrap();
        launch_round(&s.db, "cq-turn-1", Some(0)).unwrap();
        let ask_scope = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-1", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "clear_queue", "project": "alpha"}}),
        )
        .unwrap();
        assert_eq!(ask_scope["state"], "waiting");
        let q_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": ask_scope["request"]}),
        )
        .unwrap();
        assert_eq!(q_card["kind"], "question");
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-1", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": ask_scope["request"], "revision": ask_scope["revision"], "decision": "answer", "choices": [1]}),
        )
        .unwrap();
        launch_round(&s.db, "cq-turn-1", Some(1)).unwrap();

        // Propose with `include_held: false` -> plans id1 & id2, skips id_held.
        let prop1 = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-1", "actor": actor, "attempt": 2, "tool": "chat_order", "args": {"action": "clear_queue", "project": "alpha", "include_held": false}}),
        )
        .unwrap();
        assert_eq!(prop1["state"], "waiting");
        let r1 = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": prop1["request"]}),
        )
        .unwrap();
        assert_eq!(r1["effect"]["scope"]["planned_count"], 2);
        assert_eq!(
            r1["effect"]["skipped"]["by_reason"]["held_excluded_from_scope"],
            1
        );
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-1", "attempt": 2, "reason": "service_interrupted"}),
        )
        .unwrap();

        // 1b. Editing a `clear_queue` plan card with `"只取消第二张"` resolves ordinal #2 (`id2`) from the superseded plan card!
        let mut t_edit = message(&s.db, "cq-turn-edit");
        t_edit["text"] = json!("先拟办清空再改口只取消第二张");
        begin(&s.db, &t_edit).unwrap();
        launch_round(&s.db, "cq-turn-edit", Some(0)).unwrap();
        let prop_ed = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-edit", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "clear_queue", "project": "alpha", "include_held": false}}),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-edit", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": prop_ed["request"], "revision": prop_ed["revision"], "decision": "edit", "text": "只取消第二张"}),
        )
        .unwrap();
        launch_round(&s.db, "cq-turn-edit", Some(1)).unwrap();
        let prop_only2 = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-edit", "actor": actor, "attempt": 2, "tool": "chat_order", "args": {"action": "cancel", "project": "alpha", "order": "第二张"}}),
        )
        .unwrap();
        let r_only2 = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": prop_only2["request"]}),
        )
        .unwrap();
        assert_eq!(r_only2["effect"]["work_order"]["id"], id2);
        assert_eq!(r_only2["replaces"], prop_ed["request"]);
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-edit", "attempt": 2, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": prop_only2["request"], "revision": prop_only2["revision"], "decision": "deny"}),
        )
        .unwrap();

        // 2. Concurrent drift BEFORE approval: another client claims id1 (live work_runs row) AND adds id4!
        let id4 = add_order(&mut s.db, 4, false);
        s.db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES('run-claim-1','alpha','8381',?1,100)",
            [&id1],
        )
        .unwrap();

        requests::decide(
            &s.db,
            &json!({"id": prop1["request"], "revision": prop1["revision"], "decision": "approve"}),
        )
        .unwrap();
        let replaced = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": prop1["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(replaced["state"], "replaced");
        assert_eq!(replaced["unified_state"], "invalidated");
        // ZERO cancellations occurred, especially NOT cancelling newly added id4!
        let p_live = Store::query_project(&s.db, "alpha").unwrap().unwrap();
        let b_live = Board::load(&s.db, &p_live).unwrap();
        assert!(b_live.orders.iter().all(|o| o.state == "READY"));

        // Replacement card r2 highlights added=[id4] and removed=[id1], and approving r2 succeeds without false re-drift!
        let r2_id = replaced["replacement"].as_str().unwrap().to_owned();
        let r2 =
            requests::inspect(&s.db, &json!({"action": "personal.request", "id": r2_id})).unwrap();
        assert_eq!(r2["drift_diff"]["added_total"], 1);
        assert_eq!(r2["drift_diff"]["added"][0]["id"], id4);
        assert_eq!(r2["drift_diff"]["removed_total"], 1);
        assert_eq!(r2["drift_diff"]["removed"][0]["id"], id1);

        requests::decide(
            &s.db,
            &json!({"id": r2_id, "revision": r2["revision"], "decision": "approve"}),
        )
        .unwrap();
        let done_r2 = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": r2_id, "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(done_r2["state"], "done");
        assert_eq!(done_r2["result"]["cancelled_count"], 2); // id2 and id4 cancelled; id1 (running) and id_held untouched!
        let b_after_r2 = Board::load(&s.db, &p_live).unwrap();
        assert_eq!(
            b_after_r2.orders[b_after_r2.index(&id1).unwrap()].state,
            "READY"
        );
        assert_eq!(
            b_after_r2.orders[b_after_r2.index(&id2).unwrap()].state,
            "CANCELLED"
        );
        assert_eq!(
            b_after_r2.orders[b_after_r2.index(&id_held).unwrap()].state,
            "READY"
        );
        assert_eq!(
            b_after_r2.orders[b_after_r2.index(&id4).unwrap()].state,
            "CANCELLED"
        );

        // 3. Obsolete invalidation: propose clearing id_held (`include_held: true`), then claim id_held before approval -> `obsolete`, 0 changes!
        let mut t2 = message(&s.db, "cq-turn-2");
        t2["text"] = json!("把 alpha 暂挂排队工单也清空");
        begin(&s.db, &t2).unwrap();
        launch_round(&s.db, "cq-turn-2", Some(0)).unwrap();
        let prop_obs = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-2", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "clear_queue", "project": "alpha", "include_held": true}}),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-2", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        s.db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES('run-claim-2','alpha','8382',?1,200)",
            [&id_held],
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": prop_obs["request"], "revision": prop_obs["revision"], "decision": "approve"}),
        )
        .unwrap();
        let obs_out = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": prop_obs["request"], "platform": {}, "resume": true}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(obs_out["state"], "obsolete");
        assert_eq!(obs_out["unified_state"], "invalidated");
        assert_eq!(obs_out["confirmed"], false);
        assert!(obs_out["resume"].is_object());
        // Verify `check_continuation` & `launch_round` accept `obsolete` when `resume: true`!
        let resumed_obs = launch_round(&s.db, "cq-turn-2", Some(1)).unwrap();
        assert_eq!(resumed_obs["continuation"]["state"], "obsolete");
        assert_eq!(resumed_obs["continuation"]["unified_state"], "invalidated");
        assert_eq!(resumed_obs["continuation"]["confirmed"], false);
        assert_eq!(
            resumed_obs["continuation"]["drift_diff"]["removed_total"],
            1
        );
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-2", "attempt": 2, "text": "Target order was claimed concurrently; 0 orders cancelled."}),
        )
        .unwrap();
        assert_eq!(
            Board::load(&s.db, &p_live).unwrap().orders[b_after_r2.index(&id_held).unwrap()].state,
            "READY"
        );

        // 4. >64 batch split: add 70 new queued orders -> batch 1 clears 64 (`unexecuted_count: 6`), batch 2 clears 6!
        for idx in 10..80 {
            add_order(&mut s.db, idx, false);
        }
        let mut t3 = message(&s.db, "cq-turn-70");
        t3["text"] = json!("分批清空 70 张排队工单");
        begin(&s.db, &t3).unwrap();
        launch_round(&s.db, "cq-turn-70", Some(0)).unwrap();
        let prop70 = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-70", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "clear_queue", "project": "alpha", "include_held": false}}),
        )
        .unwrap();
        let card70 = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": prop70["request"]}),
        )
        .unwrap();
        assert_eq!(card70["effect"]["scope"]["eligible_total"], 70);
        assert_eq!(card70["effect"]["scope"]["planned_count"], 64);
        assert_eq!(card70["effect"]["scope"]["batch_truncated"], true);
        assert_eq!(card70["effect"]["scope"]["unexecuted_next_batch_count"], 6);
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-70", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": prop70["request"], "revision": prop70["revision"], "decision": "approve"}),
        )
        .unwrap();
        let batch1_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": prop70["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(batch1_done["result"]["cancelled_count"], 64);
        assert_eq!(batch1_done["result"]["unexecuted_count"], 6);
        assert_eq!(batch1_done["result"]["next_batch_required"], true);

        let mut t4 = message(&s.db, "cq-turn-70-part2");
        t4["text"] = json!("继续清空剩余 6 张排队工单");
        begin(&s.db, &t4).unwrap();
        launch_round(&s.db, "cq-turn-70-part2", Some(0)).unwrap();
        let prop6 = requests::tool(
            &s.db,
            &json!({"request_id": "cq-turn-70-part2", "actor": actor, "attempt": 1, "tool": "chat_order", "args": {"action": "clear_queue", "project": "alpha", "include_held": false}}),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "cq-turn-70-part2", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"id": prop6["request"], "revision": prop6["revision"], "decision": "approve"}),
        )
        .unwrap();
        let batch2_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": prop6["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(batch2_done["result"]["cancelled_count"], 6);
        assert_eq!(batch2_done["result"]["unexecuted_count"], 0);
        assert_eq!(batch2_done["result"]["next_batch_required"], false);
    }

    #[test]
    fn c5_order_lifecycle_controls_parity_and_invariants() {
        let mut s = store();
        team(&mut s, "alpha");
        s.execute_control(ControlCommand::SpawnAgent {
            id: "8383".into(),
            name: "Bob".into(),
            token_hash: sha256_hex("8383"),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        let db = &mut s.db;
        let actor = secretary_id(db).unwrap();
        {
            let tx = db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "join",
                    "agent": "8383",
                    "harness": "pi",
                    "version": Board::load(&tx, &p).unwrap().version,
                    "request_id": "join-8383"
                }),
                None,
            )
            .unwrap();
            // Create root goal with restricted write_paths = ["src"] and a second held root goal.
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": Board::load(&tx, &p).unwrap().version,
                    "request_id": "root-1",
                    "outcome": "ROOT-MAIN",
                    "scope": "src",
                    "acceptance": "tests pass",
                    "write_paths": ["src"]
                }),
                None,
            )
            .unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": Board::load(&tx, &p).unwrap().version,
                    "request_id": "root-locked",
                    "outcome": "ROOT-LOCKED",
                    "scope": "docs",
                    "acceptance": "ok",
                    "hold": true
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let p_alpha = Store::query_project(db, "alpha").unwrap().unwrap();
        let b0 = Board::load(db, &p_alpha).unwrap();
        let root_id = b0.orders[0].id.clone();
        let locked_root_id = b0.orders[1].id.clone();

        let run_order_plan = |db: &mut Connection,
                              turn_id: &str,
                              text: &str,
                              args: Value|
         -> Value {
            let mut t = message(db, turn_id);
            t["text"] = json!(text);
            begin(db, &t).unwrap();
            launch_round(db, turn_id, Some(0)).unwrap();
            let prop = requests::tool(
                db,
                &json!({"request_id": turn_id, "actor": actor, "attempt": 1, "tool": "chat_order", "args": args}),
            )
            .unwrap();
            if prop["state"] != "waiting" {
                finish(
                    db,
                    &json!({"request_id": turn_id, "attempt": 1, "text": "done"}),
                )
                .unwrap();
                return prop;
            }
            finish(
                db,
                &json!({"request_id": turn_id, "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                db,
                &json!({"id": prop["request"], "revision": prop["revision"], "decision": "approve"}),
            )
            .unwrap();
            let tx = db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": prop["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };

        // O01 `create` negative cases: leader cannot own subtask, locked parent rejected, out-of-scope write_paths rejected.
        let bad_leader = run_order_plan(
            db,
            "c5-create-leader",
            "在 ROOT-MAIN 下给负责人建子单",
            json!({
                "action": "create", "project": "alpha", "parent": root_id, "owner": "8381",
                "outcome": "SUB-BAD", "scope": "src/a.rs", "acceptance": "ok"
            }),
        );
        assert_eq!(bad_leader["state"], "unavailable");
        assert_eq!(bad_leader["reason"], "subtask_owner_cannot_be_leader");

        let bad_locked = run_order_plan(
            db,
            "c5-create-locked",
            "在 ROOT-LOCKED 下建子单",
            json!({
                "action": "create", "project": "alpha", "parent": locked_root_id, "owner": "8382",
                "outcome": "SUB-LOCKED", "scope": "docs/a.md", "acceptance": "ok"
            }),
        );
        assert_eq!(bad_locked["state"], "unavailable");
        assert_eq!(bad_locked["reason"], "parent_order_locked");

        let mut t_wp = message(db, "c5-create-wp");
        t_wp["text"] = json!("在 ROOT-MAIN 下建越界写入路径子单");
        begin(db, &t_wp).unwrap();
        launch_round(db, "c5-create-wp", Some(0)).unwrap();
        assert!(requests::tool(
            db,
            &json!({
                "request_id": "c5-create-wp", "actor": actor, "attempt": 1, "tool": "chat_order",
                "args": {
                    "action": "create", "project": "alpha", "parent": root_id, "owner": "8382",
                    "outcome": "SUB-WP", "scope": "tests", "acceptance": "ok", "write_paths": ["tests"]
                }
            }),
        )
        .is_err());
        finish(
            db,
            &json!({"request_id": "c5-create-wp", "attempt": 1, "text": "rejected"}),
        )
        .unwrap();

        // O01 `create` valid child subtask with draft=true, hold=true, approval=true.
        let created_sub = run_order_plan(
            db,
            "c5-create-ok",
            "在 ROOT-MAIN 下给 8382 创建草稿子单",
            json!({
                "action": "create", "project": "alpha", "parent": root_id, "owner": "8382",
                "outcome": "SUB-ONE", "scope": "src/one.rs", "acceptance": "unit tests pass",
                "write_paths": ["src/one.rs"], "draft": true, "hold": true, "approval": true
            }),
        );
        assert_eq!(created_sub["state"], "done");
        let sub1_id = created_sub["result"]["order_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let b1 = Board::load(db, &p_alpha).unwrap();
        let sub1 = &b1.orders[b1.index(&sub1_id).unwrap()];
        assert_eq!(sub1.parent.as_deref(), Some(root_id.as_str()));
        assert_eq!(sub1.owner, "8382");
        assert_eq!(sub1.state, "DRAFT");
        assert!(sub1.hold);
        assert!(sub1.approval);

        // Intent guardrail (`holds_publish`): "先别发布" blocks `chat_order(action="publish")`!
        let blocked_pub = run_order_plan(
            db,
            "c5-pub-guard",
            "这张草稿先别发布",
            json!({"action": "publish", "project": "alpha", "order": sub1_id}),
        );
        assert_eq!(blocked_pub["blocked_by_intent"], true);
        assert_eq!(
            Board::load(db, &p_alpha).unwrap().orders[b1.index(&sub1_id).unwrap()].state,
            "DRAFT"
        );

        // O02 `publish`: DRAFT -> READY, and second publish returns `order_not_draft`.
        let pub_done = run_order_plan(
            db,
            "c5-pub-ok",
            "把 SUB-ONE 草稿发布进队列",
            json!({"action": "publish", "project": "alpha", "order": sub1_id}),
        );
        assert_eq!(pub_done["state"], "done");
        assert_eq!(pub_done["result"]["state"], "READY");
        let pub_dup = run_order_plan(
            db,
            "c5-pub-dup",
            "再次发布 SUB-ONE",
            json!({"action": "publish", "project": "alpha", "order": sub1_id}),
        );
        assert_eq!(pub_dup["state"], "unavailable");
        assert_eq!(pub_dup["reason"], "order_not_draft");

        // O06 `hold`, O07 `release`, O10 `approve`:
        // `release` clears only `hold`, keeping `approval=true` and `automatic=false`.
        let rel_done = run_order_plan(
            db,
            "c5-rel-ok",
            "解除 SUB-ONE 的暂挂",
            json!({"action": "release", "project": "alpha", "order": sub1_id}),
        );
        assert_eq!(rel_done["state"], "done");
        let b_rel = Board::load(db, &p_alpha).unwrap();
        let s_rel = &b_rel.orders[b_rel.index(&sub1_id).unwrap()];
        assert!(!s_rel.hold);
        assert!(s_rel.approval);
        assert!(!b_rel.automatic);

        // `hold` on `root_id` sets `hold=true` and reports `child_subtasks_total == 1`.
        let hold_root = run_order_plan(
            db,
            "c5-hold-root",
            "暂挂 ROOT-MAIN",
            json!({"action": "hold", "project": "alpha", "order": root_id}),
        );
        assert_eq!(hold_root["state"], "done");
        assert!(Board::load(db, &p_alpha).unwrap().orders[0].hold);
        let unhold_root = run_order_plan(
            db,
            "c5-unhold-root",
            "解除 ROOT-MAIN 暂挂",
            json!({"action": "release", "project": "alpha", "order": root_id}),
        );
        assert_eq!(unhold_root["state"], "done");

        // `approve` clears `approval=false` without changing `hold` or `automatic`.
        let appr_done = run_order_plan(
            db,
            "c5-appr-ok",
            "放行 SUB-ONE 工单",
            json!({"action": "approve", "project": "alpha", "order": sub1_id}),
        );
        assert_eq!(appr_done["state"], "done");
        let b_appr = Board::load(db, &p_alpha).unwrap();
        let s_appr = &b_appr.orders[b_appr.index(&sub1_id).unwrap()];
        assert!(!s_appr.approval);
        assert!(!s_appr.hold);
        assert!(!b_appr.automatic);

        // O05 `move`: queue order drift before approval invalidates old plan (`replaced`), replacement succeeds!
        let mut t_mv = message(db, "c5-move-drift");
        t_mv["text"] = json!("把 SUB-ONE 调到队列第 1 位");
        begin(db, &t_mv).unwrap();
        launch_round(db, "c5-move-drift", Some(0)).unwrap();
        let mv_prop = requests::tool(
            db,
            &json!({
                "request_id": "c5-move-drift", "actor": actor, "attempt": 1, "tool": "chat_order",
                "args": {"action": "move", "project": "alpha", "order": sub1_id, "position": 1}
            }),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id": "c5-move-drift", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        // Concurrent queue shift: move locked_root_id to position 1 out-of-band!
        {
            let tx = db.transaction().unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action": "move", "id": locked_root_id, "position": 1, "version": ver, "request_id": "oob-mv"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        requests::decide(
            db,
            &json!({"id": mv_prop["request"], "revision": mv_prop["revision"], "decision": "approve"}),
        )
        .unwrap();
        let mv_replaced = {
            let tx = db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": mv_prop["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(mv_replaced["state"], "replaced");
        let mv_r2_id = mv_replaced["replacement"].as_str().unwrap().to_owned();
        let mv_r2 =
            requests::inspect(db, &json!({"action": "personal.request", "id": mv_r2_id})).unwrap();
        requests::decide(
            db,
            &json!({"id": mv_r2_id, "revision": mv_r2["revision"], "decision": "approve"}),
        )
        .unwrap();
        let mv_done = {
            let tx = db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": mv_r2_id, "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(mv_done["state"], "done");
        assert_eq!(Board::load(db, &p_alpha).unwrap().orders[0].id, sub1_id);

        // O08 `answer`: start sub1 as 8382, transition to WAITING with structured question, reject stale question_id, then answer!
        {
            let tx = db.transaction().unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({"action": "start", "id": sub1_id, "version": ver, "request_id": "sub1-start"}),
                None,
            )
            .unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({
                    "action": "wait", "id": sub1_id, "version": ver, "request_id": "sub1-wait",
                    "note": "Which format?", "options": ["JSON", "TOML"], "multiple": false
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let stale_ans = run_order_plan(
            db,
            "c5-ans-stale",
            "答复旧问题编号",
            json!({
                "action": "answer", "project": "alpha", "order": sub1_id,
                "question_id": "WQ-stale", "answer": "JSON"
            }),
        );
        assert_eq!(stale_ans["state"], "unavailable");
        assert_eq!(stale_ans["reason"], "stale_child_question");

        let ans_done = run_order_plan(
            db,
            "c5-ans-ok",
            "答复 SUB-ONE 选择第一项 JSON",
            json!({"action": "answer", "project": "alpha", "order": sub1_id, "choices": [1]}),
        );
        assert_eq!(ans_done["state"], "done");
        assert_eq!(ans_done["result"]["state"], "READY");

        // O09 `answer_question`: pending project human_question -> formal reply delivered once, replay/re-answer blocked!
        db.execute(
            "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms)
             VALUES('HQ-C5-1','alpha','8382','decision','Approve schema freeze?',500)",
            [],
        )
        .unwrap();
        let hq_done = run_order_plan(
            db,
            "c5-hq-ok",
            "正式答复项目请示 HQ-C5-1：同意冻结",
            json!({"action": "answer_question", "project": "alpha", "question_id": "HQ-C5-1", "answer": "同意冻结"}),
        );
        assert_eq!(hq_done["state"], "done");
        assert_eq!(hq_done["result"]["delivered_to"], "8382");
        assert_eq!(
            Store::query_question(db, "alpha", "HQ-C5-1")
                .unwrap()
                .unwrap()
                .status,
            "answered"
        );
        let hq_dup = run_order_plan(
            db,
            "c5-hq-dup",
            "重复答复 HQ-C5-1",
            json!({"action": "answer_question", "project": "alpha", "question_id": "HQ-C5-1", "answer": "再次答复"}),
        );
        assert_eq!(hq_dup["state"], "unavailable");
        assert_eq!(hq_dup["reason"], "question_already_answered");

        // O03 `accept` & O04 `rework`: submit sub1, replace submission before old rework approval -> `replaced` with `version_changed`!
        {
            let tx = db.transaction().unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({"action": "start", "id": sub1_id, "version": ver, "request_id": "sub1-start-2"}),
                None,
            )
            .unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({"action": "submit", "id": sub1_id, "version": ver, "request_id": "sub1-sub-1", "evidence": "draft-v1"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let mut t_rw = message(db, "c5-rw-stale");
        t_rw["text"] = json!("把 SUB-ONE 退回返工补充边界测试");
        begin(db, &t_rw).unwrap();
        launch_round(db, "c5-rw-stale", Some(0)).unwrap();
        let rw_prop = requests::tool(
            db,
            &json!({
                "request_id": "c5-rw-stale", "actor": actor, "attempt": 1, "tool": "chat_order",
                "args": {"action": "rework", "project": "alpha", "order": sub1_id, "note": "补充边界测试"}
            }),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id": "c5-rw-stale", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        // Replace submitted artifact out-of-band (leader reworks and 8382 submits draft-v2)!
        {
            let tx = db.transaction().unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8381",
                &json!({"action": "rework", "id": sub1_id, "version": ver, "request_id": "oob-rw", "note": "re-run"}),
                None,
            )
            .unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({"action": "start", "id": sub1_id, "version": ver, "request_id": "sub1-start-3"}),
                None,
            )
            .unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({"action": "submit", "id": sub1_id, "version": ver, "request_id": "sub1-sub-2", "evidence": "draft-v2"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        requests::decide(
            db,
            &json!({"id": rw_prop["request"], "revision": rw_prop["revision"], "decision": "approve"}),
        )
        .unwrap();
        let rw_replaced = {
            let tx = db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": rw_prop["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        // Old review decision rejected (`replaced`) when submitted content was replaced!
        assert_eq!(rw_replaced["state"], "replaced");
        assert_eq!(rw_replaced["drift_diff"]["version_changed_total"], 1);
        assert_eq!(
            Board::load(db, &p_alpha).unwrap().orders[0].state,
            "SUBMITTED"
        );
        // Deny the replacement rework and instead accept the v2 submission!
        let rw_r2_id = rw_replaced["replacement"].as_str().unwrap().to_owned();
        let rw_r2 =
            requests::inspect(db, &json!({"action": "personal.request", "id": rw_r2_id})).unwrap();
        requests::decide(
            db,
            &json!({"id": rw_r2_id, "revision": rw_r2["revision"], "decision": "deny"}),
        )
        .unwrap();

        let acc_done = run_order_plan(
            db,
            "c5-acc-ok",
            "验收通过 SUB-ONE",
            json!({"action": "accept", "project": "alpha", "order": sub1_id, "note": "v2 verified"}),
        );
        assert_eq!(acc_done["state"], "done");
        assert_eq!(acc_done["result"]["state"], "ACCEPTED");

        // O18 `revise` & `reassign`: create dependent sub2 (`ACCEPTED`), then revise sub1 -> reopens BOTH sub1 and dependent sub2 to READY!
        let created_sub2 = run_order_plan(
            db,
            "c5-create-sub2",
            "在 ROOT-MAIN 下给 8383 创建依赖 SUB-ONE 的子单",
            json!({
                "action": "create", "project": "alpha", "parent": root_id, "owner": "8383",
                "outcome": "SUB-TWO", "scope": "src/two.rs", "acceptance": "ok",
                "write_paths": ["src/two.rs"], "depends_on": [sub1_id]
            }),
        );
        let sub2_id = created_sub2["result"]["order_id"]
            .as_str()
            .unwrap()
            .to_owned();
        {
            let tx = db.transaction().unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8383",
                &json!({"action": "start", "id": sub2_id, "version": ver, "request_id": "sub2-st"}),
                None,
            )
            .unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8383",
                &json!({"action": "submit", "id": sub2_id, "version": ver, "request_id": "sub2-sub", "evidence": "done"}),
                None,
            )
            .unwrap();
            let ver = Board::load(&tx, &p_alpha).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action": "accept", "id": sub2_id, "version": ver, "request_id": "sub2-acc", "note": "ok"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let rev_done = run_order_plan(
            db,
            "c5-rev-ok",
            "修改 SUB-ONE 的验收条件",
            json!({
                "action": "revise", "project": "alpha", "order": sub1_id,
                "acceptance": "unit + integration tests pass"
            }),
        );
        assert_eq!(rev_done["state"], "done");
        let b_rev = Board::load(db, &p_alpha).unwrap();
        assert_eq!(b_rev.orders[b_rev.index(&sub1_id).unwrap()].state, "READY");
        assert_eq!(b_rev.orders[b_rev.index(&sub2_id).unwrap()].state, "READY");

        // Standalone `technical_meeting` revision on root goal applies `technical_meeting = true`!
        assert!(!b_rev.orders[b_rev.index(&root_id).unwrap()].technical_meeting);
        let rev_tm = run_order_plan(
            db,
            "c5-rev-tm-only",
            "开启 ROOT-MAIN 的技术会议委托标志",
            json!({
                "action": "revise",
                "project": "alpha",
                "order": root_id,
                "technical_meeting": true
            }),
        );
        assert_eq!(rev_tm["state"], "done");
        let b_tm = Board::load(db, &p_alpha).unwrap();
        assert!(b_tm.orders[b_tm.index(&root_id).unwrap()].technical_meeting);
        // Repeating the identical `technical_meeting: true` revision now fails with `no_order_fields_changed`.
        let mut t_tm_dup = message(db, "c5-rev-tm-dup");
        t_tm_dup["text"] = json!("再次设置相同的 technical_meeting");
        begin(db, &t_tm_dup).unwrap();
        launch_round(db, "c5-rev-tm-dup", Some(0)).unwrap();
        assert_eq!(
            requests::tool(
                db,
                &json!({
                    "request_id": "c5-rev-tm-dup",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_order",
                    "args": {"action": "revise", "project": "alpha", "order": root_id, "technical_meeting": true}
                }),
            )
            .unwrap_err()
            .code(),
            "no_order_fields_changed"
        );
        finish(
            db,
            &json!({"request_id": "c5-rev-tm-dup", "attempt": 1, "text": "unchanged"}),
        )
        .unwrap();

        let unchanged = run_order_plan(
            db,
            "c5-reassign-same",
            "子单仍交给原成员",
            json!({"action": "reassign", "project": "alpha", "order": sub1_id, "owner": "#8382"}),
        );
        assert_eq!(unchanged["state"], "unavailable");
        assert_eq!(unchanged["reason"], "already_assigned_to_owner");
        // Reassign sub1 from 8382 to 8383, and verify bound verifier subtask cannot be reassigned (`reissue_verification_required`)!
        let reas_done = run_order_plan(
            db,
            "c5-reas-ok",
            "把 SUB-ONE 改派给 Bob #8383",
            json!({"action": "reassign", "project": "alpha", "order": sub1_id, "owner": "Bob #8383"}),
        );
        assert_eq!(reas_done["state"], "done");
        assert_eq!(reas_done["result"]["owner"], "8383");

        // Attach a bound `git_check` to sub2 and verify `reissue_verification_required`, plus O11 `retry` on FAILED order!
        {
            let mut b_edit = Board::load(db, &p_alpha).unwrap();
            let s2_idx = b_edit.index(&sub2_id).unwrap();
            b_edit.orders[s2_idx].git_check = Some(json!({"verifier": "8383"}));
            let s1_idx = b_edit.index(&sub1_id).unwrap();
            b_edit.orders[s1_idx].state = "FAILED".into();
            b_edit.orders[s1_idx].note = "runner timeout".into();
            b_edit.version += 1;
            b_edit.save(db, "alpha").unwrap();
        }
        let reas_verifier = run_order_plan(
            db,
            "c5-reas-verifier",
            "把验证子单 SUB-TWO 改派给 8382",
            json!({"action": "reassign", "project": "alpha", "order": sub2_id, "owner": "8382"}),
        );
        assert_eq!(reas_verifier["state"], "unavailable");
        assert_eq!(reas_verifier["reason"], "reissue_verification_required");

        let retry_non_failed = run_order_plan(
            db,
            "c5-retry-bad",
            "重试未失败的 SUB-TWO",
            json!({"action": "retry", "project": "alpha", "order": sub2_id}),
        );
        assert_eq!(retry_non_failed["state"], "unavailable");
        assert_eq!(retry_non_failed["reason"], "order_not_failed");

        let retry_done = run_order_plan(
            db,
            "c5-retry-ok",
            "重试失败的 SUB-ONE",
            json!({"action": "retry", "project": "alpha", "order": sub1_id}),
        );
        assert_eq!(retry_done["state"], "done");
        assert_eq!(retry_done["result"]["state"], "READY");
        let b_retried = Board::load(db, &p_alpha).unwrap();
        assert_eq!(
            b_retried.orders[b_retried.index(&sub1_id).unwrap()].note,
            "runner timeout"
        );
    }

    #[test]
    fn c6_scheduling_grants_scope_and_integration_retry() {
        let mut s = store();
        team(&mut s, "alpha");
        // Create idle unmanaged project `idle_proj` and resident project `res_proj`.
        for name in ["idle_proj", "res_proj"] {
            s.execute_control(ControlCommand::CreateProject {
                name: name.into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        }
        s.execute_control(ControlCommand::SpawnAgent {
            id: "8389".into(),
            name: "ResidentLead".into(),
            token_hash: sha256_hex("8389"),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        s.execute_control(ControlCommand::HireAgent {
            agent_id: "8389".into(),
            project_name: "res_proj".into(),
            harness: "codex".into(),
            is_leader: true,
            role: String::new(),
            model: None,
            sub_model: None,
            workspace_path: "/unused".into(),
            branch_name: "agent-8389".into(),
        })
        .unwrap();

        let db = &mut s.db;
        let actor = secretary_id(db).unwrap();
        let run_order_plan = |db: &mut Connection,
                              turn_id: &str,
                              text: &str,
                              args: Value|
         -> Value {
            let mut t = message(db, turn_id);
            t["text"] = json!(text);
            reviewed_begin(db, &t).unwrap();
            launch_round(db, turn_id, Some(0)).unwrap();
            let prop = requests::tool(
                db,
                &json!({"request_id": turn_id, "actor": actor, "attempt": 1, "tool": "chat_order", "args": args}),
            )
            .unwrap();
            if prop["state"] != "waiting" {
                finish(
                    db,
                    &json!({"request_id": turn_id, "attempt": 1, "text": "done"}),
                )
                .unwrap();
                return prop;
            }
            finish(
                db,
                &json!({"request_id": turn_id, "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                db,
                &json!({"id": prop["request"], "revision": prop["revision"], "decision": "approve"}),
            )
            .unwrap();
            let tx = db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": prop["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };

        // O16 `enable`: rejects resident project (`requires_idle_project_without_residents`), enables idle project!
        let en_res = run_order_plan(
            db,
            "c6-en-res",
            "启用 res_proj 工作队列",
            json!({"action": "enable", "project": "res_proj"}),
        );
        assert_eq!(en_res["state"], "unavailable");
        assert_eq!(en_res["reason"], "requires_idle_project_without_residents");

        let en_ok = run_order_plan(
            db,
            "c6-en-ok",
            "启用 idle_proj 工作队列",
            json!({"action": "enable", "project": "idle_proj"}),
        );
        assert_eq!(en_ok["state"], "done");
        assert_eq!(en_ok["result"]["enabled"], true);
        assert_eq!(en_ok["result"]["automatic"], false);

        // Create a root goal + child subtask on alpha for priority, automatic, grants, and scope_decide.
        let (root_id, sub_id) = {
            let tx = db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let r = Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "version": Board::load(&tx, &p).unwrap().version,
                    "request_id": "c6-root",
                    "outcome": "C6-ROOT",
                    "scope": "src",
                    "acceptance": "ok",
                    "write_paths": ["src"]
                }),
                None,
            )
            .unwrap()
            .value["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let c = Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "create",
                    "parent": r,
                    "owner": "8382",
                    "version": Board::load(&tx, &p).unwrap().version,
                    "request_id": "c6-sub",
                    "outcome": "C6-SUB",
                    "scope": "src/lib.rs",
                    "acceptance": "ok",
                    "write_paths": ["src/lib.rs"]
                }),
                None,
            )
            .unwrap()
            .value["id"]
                .as_str()
                .unwrap()
                .to_owned();
            tx.commit().unwrap();
            (r, c)
        };

        // O17 `priority` & `automatic`:
        let prio_done = run_order_plan(
            db,
            "c6-prio",
            "把 alpha 优先级调到 80",
            json!({"action": "priority", "project": "alpha", "priority": 80}),
        );
        assert_eq!(prio_done["state"], "done");
        assert_eq!(prio_done["result"]["priority"], 80);

        let mut t_auto = message(db, "c6-auto-on");
        t_auto["text"] = json!("开启 alpha 自动执行");
        reviewed_begin(db, &t_auto).unwrap();
        launch_round(db, "c6-auto-on", Some(0)).unwrap();
        let auto_prop = requests::tool(
            db,
            &json!({
                "request_id": "c6-auto-on", "actor": actor, "attempt": 1, "tool": "chat_order",
                "args": {"action": "automatic", "project": "alpha", "automatic": true}
            }),
        )
        .unwrap();
        let auto_card = requests::inspect(
            db,
            &json!({"action": "personal.request", "id": auto_prop["request"]}),
        )
        .unwrap();
        assert_eq!(auto_card["envelope"]["cost_bound"]["paid_runs"], true);
        assert_eq!(auto_card["effect"]["claimable_orders_total"], 2);
        finish(
            db,
            &json!({"request_id": "c6-auto-on", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id": auto_prop["request"], "revision": auto_prop["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let tx = db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": auto_prop["request"], "platform": {}, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            assert_eq!(out.value["result"]["automatic"], true);
        }

        // O15 `grant_pause` pauses automatic queue via `grant.pause` (`paused_queue`, `automatic=false`).
        let pause_done = run_order_plan(
            db,
            "c6-grant-pause",
            "暂停 alpha 的自动调度",
            json!({"action": "grant_pause", "project": "alpha", "order": root_id}),
        );
        assert_eq!(pause_done["state"], "done");
        assert_eq!(pause_done["result"]["automatic"], false);
        assert_eq!(pause_done["result"]["grant_state"], "paused_queue");

        // Issue a single-goal grant on `root_id`, inspect via `chat_lookup(view="grants")`, verify `automatic(true)` blocked, then `grant_stop`!
        let alpha_uid = knowledge::uid(db, "alpha").unwrap();
        let grant_id = {
            let tx = db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let mut b = Board::load(&tx, &p).unwrap();
            let prev = grants::request(
                &tx,
                &p,
                &mut b,
                &json!({
                    "action": "grant.preview",
                    "expected_instance": alpha_uid,
                    "goal": root_id,
                    "max_calls": 6,
                    "deadline_ms": now_ms() + 600_000,
                    "children": "scope",
                    "meetings": false
                }),
            )
            .unwrap()
            .value;
            let applied = grants::request(
                &tx,
                &p,
                &mut b,
                &json!({
                    "action": "grant.apply",
                    "expected_instance": alpha_uid,
                    "goal": root_id,
                    "max_calls": 6,
                    "deadline_ms": prev["deadline_ms"],
                    "children": "scope",
                    "meetings": false,
                    "review_id": prev["review_id"],
                    "request_id": "c6-grant-apply"
                }),
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            applied["grant_id"].as_str().unwrap().to_owned()
        };

        // `chat_lookup(view="grants")` prompts scoped permission once and returns grant details.
        reviewed_begin(db, &message(db, "c6-lookup-grants")).unwrap();
        launch_round(db, "c6-lookup-grants", Some(0)).unwrap();
        let gl1 = requests::tool(
            db,
            &json!({"request_id": "c6-lookup-grants", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "grants"}}),
        )
        .unwrap();
        assert_eq!(gl1["state"], "waiting");
        finish(
            db,
            &json!({"request_id": "c6-lookup-grants", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let gl_dec = requests::decide(
            db,
            &json!({"id": gl1["request"], "revision": 1, "decision": "once"}),
        )
        .unwrap();
        let gl_cont = &gl_dec["resume"]["continuation"];
        assert_eq!(gl_cont["topic"], "grants");
        assert_eq!(gl_cont["total"], 1);
        assert_eq!(gl_cont["items"][0]["grant_id"], grant_id);
        assert_eq!(gl_cont["items"][0]["remaining"], 6);
        launch_round(db, "c6-lookup-grants", Some(1)).unwrap();
        let gl_dup = requests::tool(
            db,
            &json!({"request_id": "c6-lookup-grants", "actor": actor, "attempt": 2, "tool": "chat_lookup", "args": {"project": "alpha", "view": "grants"}}),
        )
        .unwrap();
        assert_eq!(gl_dup["reused"], true);
        finish(
            db,
            &json!({"request_id": "c6-lookup-grants", "attempt": 2, "text": "grants checked"}),
        )
        .unwrap();

        let auto_blocked = run_order_plan(
            db,
            "c6-auto-blocked",
            "在单目标授权有效时开启自动执行",
            json!({"action": "automatic", "project": "alpha", "automatic": true}),
        );
        assert_eq!(auto_blocked["state"], "unavailable");
        assert_eq!(auto_blocked["reason"], "active_goal_grant_stop_first");

        let stop_done = run_order_plan(
            db,
            "c6-grant-stop",
            "停止当前单目标运行授权",
            json!({"action": "grant_stop", "project": "alpha", "grant_id": grant_id}),
        );
        assert_eq!(stop_done["state"], "done");
        assert_eq!(stop_done["result"]["grant_state"], "revoked");

        let stop_again = run_order_plan(
            db,
            "c6-grant-stop-again",
            "再次停止已撤销的授权",
            json!({"action": "grant_stop", "project": "alpha", "grant_id": grant_id}),
        );
        assert_eq!(stop_again["state"], "unavailable");
        assert_eq!(stop_again["reason"], "inactive_goal_grant");

        // O19 `scope_decide`: start `sub_id`, record a pending `scope.request` expanding write_paths to `tests/c6.rs` (extends root goal).
        let scope_id = {
            let tx = db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let ver = Board::load(&tx, &p).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "8382",
                &json!({"action": "start", "id": sub_id, "version": ver, "request_id": "c6-sub-st"}),
                None,
            )
            .unwrap();
            tx.execute(
                "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms) VALUES('run-c6-1','alpha','8382',?1,100,200)",
                [&sub_id],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO run_environments(run,claim,host) VALUES('run-c6-1','{}','{}')",
                [],
            )
            .unwrap();
            let mut b = Board::load(&tx, &p).unwrap();
            scope::request(
                &tx,
                &p,
                &mut b,
                "8382",
                &sub_id,
                "run-c6-1",
                &json!({"write_paths": ["tests/c6.rs"], "reason": "add integration test"}),
            )
            .unwrap();
            let sid = b.orders[b.index(&sub_id).unwrap()].scope_request["scope_id"]
                .as_str()
                .unwrap()
                .to_owned();
            b.version += 1;
            b.save(&tx, "alpha").unwrap();
            tx.commit().unwrap();
            sid
        };

        let stale_sc = run_order_plan(
            db,
            "c6-scope-stale",
            "裁决过期范围请求",
            json!({"action": "scope_decide", "project": "alpha", "order": sub_id, "scope_id": "wrong-sid", "approve": true}),
        );
        assert_eq!(stale_sc["state"], "unavailable");
        assert_eq!(stale_sc["reason"], "stale_scope_request");

        let sc_done = run_order_plan(
            db,
            "c6-scope-ok",
            "批准 C6-SUB 的写入范围扩权并扩展根目标",
            json!({
                "action": "scope_decide", "project": "alpha", "order": sub_id,
                "scope_id": scope_id, "approve": true, "extend_goal": true, "note": "approved for tests"
            }),
        );
        assert_eq!(sc_done["state"], "done");
        assert_eq!(sc_done["result"]["approved"], true);
        let b_sc = Board::load(db, &Store::query_project(db, "alpha").unwrap().unwrap()).unwrap();
        assert_eq!(b_sc.orders[b_sc.index(&sub_id).unwrap()].state, "READY");
        assert!(b_sc.orders[b_sc.index(&sub_id).unwrap()]
            .write_paths
            .contains(&"tests/c6.rs".to_owned()));
        assert!(b_sc.orders[b_sc.index(&root_id).unwrap()]
            .write_paths
            .contains(&"tests/c6.rs".to_owned()));

        // O19 `integration_retry`: convert alpha into a snapshot project with a failed composition on `root_id`, retry -> `queued`, second retry -> `integration_not_failed`!
        {
            let snap_obj = crate::snapshot::Snapshot {
                id: "snap-base".into(),
                uid: alpha_uid.clone(),
                format: crate::snapshot::FORMAT.into(),
                root: "root-tree".into(),
                parents: vec![],
                purpose: "baseline".into(),
                source: Default::default(),
                created_ms: 10,
            };
            let snap_intent = serde_json::to_string(&snap_obj).unwrap();
            let snap_source = serde_json::to_string(&snap_obj.source).unwrap();
            db.execute(
                "INSERT INTO snapshot_operations(id,uid,request_id,input,intent,state,updated_ms)
                 VALUES('snap-base',?1,'req-snap-base','{}',?2,'available',10)",
                params![alpha_uid, snap_intent],
            )
            .unwrap();
            db.execute(
                "INSERT INTO snapshots(id,uid,format,root,parents,purpose,source,created_ms)
                 VALUES('snap-base',?1,?2,'root-tree',json('[]'),'baseline',json(?3),10)",
                params![alpha_uid, crate::snapshot::FORMAT, snap_source],
            )
            .unwrap();
            db.execute(
                "INSERT INTO snapshot_projects(uid,baseline,head,revision,data)
                 VALUES(?1,'snap-base','snap-base',1,'{}')",
                [&alpha_uid],
            )
            .unwrap();
            let p_snap = Store::query_project(db, "alpha").unwrap().unwrap();
            let mut b = Board::load(db, &p_snap).unwrap();
            let r_idx = b.index(&root_id).unwrap();
            let r_ver = b.orders[r_idx].version;
            let r_owner = b.orders[r_idx].owner.clone();
            b.orders[r_idx].integration = Some(json!({
                "id": "COMP-C6-1",
                "kind": "goal",
                "state": "failed"
            }));
            b.version += 1;
            b.save(db, "alpha").unwrap();
            let plan_json = json!({
                "kind": "goal",
                "target": root_id,
                "version": r_ver,
                "leader": b.leader,
                "owner": r_owner,
                "baseline": "snap-base",
                "revision": 1,
                "members": []
            });
            db.execute(
                "INSERT INTO snapshot_compositions(id,uid,plan,state,step,output,detail,created_ms)
                 VALUES('COMP-C6-1',?1,?2,'failed',0,'snap-base','{\"reason\":\"worker_interrupted\"}',50)",
                params![alpha_uid, plan_json.to_string()],
            )
            .unwrap();
        }

        let int_done = run_order_plan(
            db,
            "c6-int-retry",
            "重试失败的快照集成任务 COMP-C6-1",
            json!({"action": "integration_retry", "project": "alpha", "integration_id": "COMP-C6-1"}),
        );
        assert_eq!(int_done["state"], "done");
        assert_eq!(int_done["result"]["integration_state"], "queued");

        let int_dup = run_order_plan(
            db,
            "c6-int-retry-dup",
            "再次重试已排队的 COMP-C6-1",
            json!({"action": "integration_retry", "project": "alpha", "integration_id": "COMP-C6-1"}),
        );
        assert_eq!(int_dup["state"], "unavailable");
        assert_eq!(int_dup["reason"], "integration_not_failed");

        // Regression 1 (Codex P2): accepting a submitted child subtask while `automatic == true`
        // (or while an active single-goal grant covers the parent goal) sets `paid_runs == true`
        // and records `active_goal_grant` because `Board::apply` calls `wake_parent`.
        {
            let p_cur = Store::query_project(db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(db, &p_cur).unwrap();
            let s_idx = b_cur.index(&sub_id).unwrap();
            b_cur.orders[s_idx].state = "SUBMITTED".into();
            b_cur.orders[s_idx].result = Some("verified child".into());
            b_cur.automatic = true;
            b_cur.version += 1;
            b_cur.save(db, "alpha").unwrap();
        }
        let mut t_acc_cost = message(db, "c6-accept-cost");
        t_acc_cost["text"] = json!("验收子单 C6-SUB");
        reviewed_begin(db, &t_acc_cost).unwrap();
        launch_round(db, "c6-accept-cost", Some(0)).unwrap();
        let acc_prop = requests::tool(
            db,
            &json!({
                "request_id": "c6-accept-cost",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_order",
                "args": {"action": "accept", "project": "alpha", "order": sub_id, "note": "looks good"}
            }),
        )
        .unwrap();
        assert_eq!(acc_prop["state"], "waiting");
        let acc_card = requests::inspect(
            db,
            &json!({"action": "personal.request", "id": acc_prop["request"]}),
        )
        .unwrap();
        assert_eq!(acc_card["effect"]["impact"]["wakes_parent"], true);
        assert_eq!(acc_card["envelope"]["cost_bound"]["paid_runs"], true);
        finish(
            db,
            &json!({"request_id": "c6-accept-cost", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id": acc_prop["request"], "revision": acc_prop["revision"], "decision": "deny"}),
        )
        .unwrap();

        // Regression 2 (Codex P2): `chat_lookup(view="grants")` preserves upstream pagination
        // beyond 20 historical grants (e.g. 25 grants -> 12 + 12 + 1 = 25 across 3 chat pages).
        {
            let p_cur = Store::query_project(db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(db, &p_cur).unwrap();
            b_cur.automatic = false;
            b_cur.version += 1;
            b_cur.save(db, "alpha").unwrap();

            for idx in 1..=24 {
                let tx = db.transaction().unwrap();
                let p_tx = Store::query_project(&tx, "alpha").unwrap().unwrap();
                let mut b_tx = Board::load(&tx, &p_tx).unwrap();
                let dl = now_ms() + 600_000 + idx;
                let prev = grants::request(
                    &tx,
                    &p_tx,
                    &mut b_tx,
                    &json!({
                        "action": "grant.preview",
                        "expected_instance": alpha_uid,
                        "goal": root_id,
                        "max_calls": 2,
                        "deadline_ms": dl,
                        "children": "none",
                        "meetings": false
                    }),
                )
                .unwrap()
                .value;
                let applied = grants::request(
                    &tx,
                    &p_tx,
                    &mut b_tx,
                    &json!({
                        "action": "grant.apply",
                        "expected_instance": alpha_uid,
                        "goal": root_id,
                        "max_calls": 2,
                        "deadline_ms": dl,
                        "children": "none",
                        "meetings": false,
                        "review_id": prev["review_id"],
                        "request_id": format!("c6-hist-grant-{idx}")
                    }),
                )
                .unwrap()
                .value;
                grants::request(
                    &tx,
                    &p_tx,
                    &mut b_tx,
                    &json!({
                        "action": "grant.stop",
                        "expected_instance": alpha_uid,
                        "grant_id": applied["grant_id"],
                        "request_id": format!("c6-hist-stop-{idx}")
                    }),
                )
                .unwrap();
                tx.commit().unwrap();
            }
        }

        reviewed_begin(db, &message(db, "c6-grants-25")).unwrap();
        launch_round(db, "c6-grants-25", Some(0)).unwrap();
        let gp1_wait = requests::tool(
            db,
            &json!({"request_id": "c6-grants-25", "actor": actor, "attempt": 1, "tool": "chat_lookup", "args": {"project": "alpha", "view": "grants"}}),
        )
        .unwrap();
        finish(
            db,
            &json!({"request_id": "c6-grants-25", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let gp1_dec = requests::decide(
            db,
            &json!({"id": gp1_wait["request"], "revision": 1, "decision": "session"}),
        )
        .unwrap();
        let gp1 = &gp1_dec["resume"]["continuation"];
        assert_eq!(gp1["total"], 25);
        assert_eq!(gp1["shown"], 12);
        assert!(gp1["cursor"].is_object());

        launch_round(db, "c6-grants-25", Some(1)).unwrap();
        let gp2 = requests::tool(
            db,
            &json!({
                "request_id": "c6-grants-25",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_lookup",
                "args": {"project": "alpha", "view": "grants", "cursor": gp1["cursor"]}
            }),
        )
        .unwrap();
        assert_eq!(gp2["total"], 25);
        assert_eq!(gp2["shown"], 12);
        assert!(gp2["cursor"].is_object());

        let gp3 = requests::tool(
            db,
            &json!({
                "request_id": "c6-grants-25",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_lookup",
                "args": {"project": "alpha", "view": "grants", "cursor": gp2["cursor"]}
            }),
        )
        .unwrap();
        assert_eq!(gp3["total"], 25);
        assert_eq!(gp3["shown"], 1);
        assert!(gp3["cursor"].is_null());
        assert_eq!(gp3["items"][0]["grant_id"], grant_id);
        finish(
            db,
            &json!({"request_id": "c6-grants-25", "attempt": 2, "text": "all 25 grants paged"}),
        )
        .unwrap();

        // Regression 3 (Codex P2): execution hold ("先别开工") blocks requeueing actions
        // (`revise`, `reassign`, `answer`, `scope_decide`, `integration_retry`) AND child `accept`
        // (both explicit `order` and omitted `order`, because accepting a child calls `wake_parent`).
        for (idx, blocked_args) in [
            json!({"action": "revise", "project": "alpha", "order": root_id, "acceptance": "held"}),
            json!({"action": "reassign", "project": "alpha", "order": sub_id, "owner": "8382"}),
            json!({"action": "answer", "project": "alpha", "order": sub_id, "answer": "JSON"}),
            json!({"action": "scope_decide", "project": "alpha", "order": sub_id, "approve": true}),
            json!({"action": "integration_retry", "project": "alpha", "integration_id": "COMP-C6-1"}),
            json!({"action": "accept", "project": "alpha", "order": sub_id, "note": "accept child"}),
            json!({"action": "accept", "project": "alpha", "note": "accept omitted child"}),
        ]
        .into_iter()
        .enumerate()
        {
            let tid = format!("c6-hold-run-guard-{idx}");
            let out = run_order_plan(
                db,
                &tid,
                "把这张子单验收掉，但先别开工",
                blocked_args,
            );
            assert_eq!(out["blocked_by_intent"], true, "case {idx}: {out}");
        }

        // Regression 4 (Codex P2): `integration_retry` includes `impact.active_goal_grant` and
        // sets `cost_bound.paid_runs == true` when `automatic == false` and a single-goal grant is active!
        {
            db.execute(
                "UPDATE snapshot_compositions SET state='failed', detail='{\"reason\":\"worker_interrupted\"}' WHERE id='COMP-C6-1'",
                [],
            )
            .unwrap();
            let p_cur = Store::query_project(db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(db, &p_cur).unwrap();
            let r_idx = b_cur.index(&root_id).unwrap();
            let r_ver = b_cur.orders[r_idx].version;
            b_cur.orders[r_idx].integration = Some(json!({
                "id": "COMP-C6-1",
                "kind": "goal",
                "state": "failed"
            }));
            b_cur.automatic = false;
            b_cur.version += 1;
            b_cur.save(db, "alpha").unwrap();
            db.execute(
                "UPDATE snapshot_compositions SET plan=json_set(plan,'$.version',?1) WHERE id='COMP-C6-1'",
                [r_ver as i64],
            )
            .unwrap();

            let tx = db.transaction().unwrap();
            let p_tx = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let mut b_tx = Board::load(&tx, &p_tx).unwrap();
            let dl = now_ms() + 900_000;
            let prev = grants::request(
                &tx,
                &p_tx,
                &mut b_tx,
                &json!({
                    "action": "grant.preview",
                    "expected_instance": alpha_uid,
                    "goal": root_id,
                    "max_calls": 3,
                    "deadline_ms": dl,
                    "children": "scope",
                    "meetings": false
                }),
            )
            .unwrap()
            .value;
            grants::request(
                &tx,
                &p_tx,
                &mut b_tx,
                &json!({
                    "action": "grant.apply",
                    "expected_instance": alpha_uid,
                    "goal": root_id,
                    "max_calls": 3,
                    "deadline_ms": dl,
                    "children": "scope",
                    "meetings": false,
                    "review_id": prev["review_id"],
                    "request_id": "c6-int-grant-active"
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let mut t_int_cost = message(db, "c6-int-cost");
        t_int_cost["text"] = json!("重试失败集成 COMP-C6-1");
        reviewed_begin(db, &t_int_cost).unwrap();
        launch_round(db, "c6-int-cost", Some(0)).unwrap();
        let int_prop = requests::tool(
            db,
            &json!({
                "request_id": "c6-int-cost",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_order",
                "args": {"action": "integration_retry", "project": "alpha", "integration_id": "COMP-C6-1"}
            }),
        )
        .unwrap();
        assert_eq!(int_prop["state"], "waiting");
        let int_card = requests::inspect(
            db,
            &json!({"action": "personal.request", "id": int_prop["request"]}),
        )
        .unwrap();
        assert!(int_card["effect"]["impact"]["active_goal_grant"].is_object());
        assert_eq!(int_card["envelope"]["cost_bound"]["paid_runs"], true);
        finish(
            db,
            &json!({"request_id": "c6-int-cost", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            db,
            &json!({"id": int_prop["request"], "revision": int_prop["revision"], "decision": "deny"}),
        )
        .unwrap();

        // Regression 5 (Codex P2): multi-choice (`multiple=true`) project question answer joined with `\n` succeeds!
        db.execute(
            "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,options_json,metadata_json,created_ms)
             VALUES('HQ-MULTI-1','alpha','8382','decision','Select platforms','[\"Linux\",\"macOS\",\"Windows\"]','{\"multiple\":true}',600)",
            [],
        )
        .unwrap();
        let multi_hq_done = run_order_plan(
            db,
            "c6-hq-multi",
            "答复多选项目请示 HQ-MULTI-1 选择前两项",
            json!({"action": "answer_question", "project": "alpha", "question_id": "HQ-MULTI-1", "choices": [1, 2]}),
        );
        assert_eq!(multi_hq_done["state"], "done");
        assert_eq!(
            Store::query_question(db, "alpha", "HQ-MULTI-1")
                .unwrap()
                .unwrap()
                .answer_text
                .as_deref(),
            Some("Linux\nmacOS")
        );

        // Regression 6 (Codex P2): `cancel` and `clear_queue` on a child subtask whose parent
        // survives under an active goal grant (or `automatic == true`) account for `paid_runs == true`!
        {
            let p_cur = Store::query_project(db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(db, &p_cur).unwrap();
            let s_idx = b_cur.index(&sub_id).unwrap();
            b_cur.orders[s_idx].state = "READY".into();
            b_cur.version += 1;
            b_cur.save(db, "alpha").unwrap();
        }
        for (idx, cancel_args) in [
            json!({"action": "cancel", "project": "alpha", "order": sub_id}),
            json!({"action": "clear_queue", "project": "alpha", "orders": [sub_id]}),
        ]
        .into_iter()
        .enumerate()
        {
            let tid = format!("c6-cancel-wake-cost-{idx}");
            let mut t_c = message(db, &tid);
            t_c["text"] = json!("取消子单 C6-SUB");
            reviewed_begin(db, &t_c).unwrap();
            launch_round(db, &tid, Some(0)).unwrap();
            let c_prop = requests::tool(
                db,
                &json!({"request_id": tid, "actor": actor, "attempt": 1, "tool": "chat_order", "args": cancel_args}),
            )
            .unwrap();
            assert_eq!(c_prop["state"], "waiting");
            let c_card = requests::inspect(
                db,
                &json!({"action": "personal.request", "id": c_prop["request"]}),
            )
            .unwrap();
            assert_eq!(
                c_card["envelope"]["cost_bound"]["paid_runs"], true,
                "case {idx}"
            );
            finish(
                db,
                &json!({"request_id": tid, "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                db,
                &json!({"id": c_prop["request"], "revision": c_prop["revision"], "decision": "deny"}),
            )
            .unwrap();
        }

        // Regression 7 (Codex P2): creating a `draft=true` child subtask (or registering a `dispatch="register"`
        // draft goal) on an automatically scheduled / goal-granted project has `paid_runs == false`
        // and is permitted under an explicit execution hold ("先别开工")!
        {
            let p_cur = Store::query_project(db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(db, &p_cur).unwrap();
            let r_idx = b_cur.index(&root_id).unwrap();
            b_cur.orders[r_idx].integration = None;
            b_cur.version += 1;
            b_cur.save(db, "alpha").unwrap();

            let mut t_draft_sub = message(db, "c6-draft-sub-under-hold");
            t_draft_sub["text"] = json!("在 ROOT-MAIN 下先建一张草稿子单，先别开工");
            reviewed_begin(db, &t_draft_sub).unwrap();
            launch_round(db, "c6-draft-sub-under-hold", Some(0)).unwrap();
            let draft_prop = requests::tool(
                db,
                &json!({
                    "request_id": "c6-draft-sub-under-hold",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_order",
                    "args": {
                        "action": "create",
                        "project": "alpha",
                        "parent": root_id,
                        "owner": "8382",
                        "outcome": "C6-DRAFT-HELD",
                        "scope": "src/draft_only.rs",
                        "acceptance": "draft ok",
                        "write_paths": ["src/draft_only.rs"],
                        "draft": true
                    }
                }),
            )
            .unwrap();
            assert_eq!(draft_prop["state"], "waiting", "{draft_prop}");
            let draft_card = requests::inspect(
                db,
                &json!({"action": "personal.request", "id": draft_prop["request"]}),
            )
            .unwrap();
            assert_eq!(draft_card["envelope"]["cost_bound"]["paid_runs"], false);
            finish(
                db,
                &json!({"request_id": "c6-draft-sub-under-hold", "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                db,
                &json!({"id": draft_prop["request"], "revision": draft_prop["revision"], "decision": "deny"}),
            )
            .unwrap();
        }

        // Regression 8 (Codex P2): when `clear_queue` wakes >16 surviving parents (`PREVIEW_IMPACT_CAP = 16`)
        // and the actively granted goal sorts beyond the first 16 entries in `woken_parents`,
        // `wakes_granted_parent` and `cost_bound.paid_runs` are still `true`!
        {
            let mut batch_children = vec![sub_id.clone()];
            let mut extra_root_ids = Vec::new();
            for idx in 1..=18 {
                let tx = db.transaction().unwrap();
                let p_tx = Store::query_project(&tx, "alpha").unwrap().unwrap();
                let r_extra = Store::work_tx(
                    &tx,
                    "alpha",
                    "0",
                    &json!({
                        "action": "create",
                        "version": Board::load(&tx, &p_tx).unwrap().version,
                        "request_id": format!("c6-extra-root-{idx}"),
                        "outcome": format!("EXTRA-ROOT-{idx}"),
                        "scope": format!("extra/r{idx}"),
                        "acceptance": "ok"
                    }),
                    None,
                )
                .unwrap()
                .value["id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let c_extra = Store::work_tx(
                    &tx,
                    "alpha",
                    "0",
                    &json!({
                        "action": "create",
                        "parent": r_extra,
                        "owner": "8382",
                        "version": Board::load(&tx, &p_tx).unwrap().version,
                        "request_id": format!("c6-extra-child-{idx}"),
                        "outcome": format!("EXTRA-CHILD-{idx}"),
                        "scope": format!("extra/r{idx}/c.rs"),
                        "acceptance": "ok"
                    }),
                    None,
                )
                .unwrap()
                .value["id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                tx.commit().unwrap();
                extra_root_ids.push(r_extra);
                batch_children.push(c_extra);
            }
            // Pick the lexicographically LAST root goal so it is guaranteed to fall outside
            // the first 16 `BTreeSet` entries (`woken_parents` preview)!
            let mut all_woken_roots = extra_root_ids;
            all_woken_roots.push(root_id.clone());
            all_woken_roots.sort();
            let tail_granted_root = all_woken_roots.last().unwrap().clone();

            {
                let tx = db.transaction().unwrap();
                let p_tx = Store::query_project(&tx, "alpha").unwrap().unwrap();
                let mut b_tx = Board::load(&tx, &p_tx).unwrap();
                if let Some(open_id) = tx
                    .query_row(
                        "SELECT id FROM goal_grants WHERE uid=?1 AND state='active'",
                        [&alpha_uid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .unwrap()
                {
                    grants::request(
                        &tx,
                        &p_tx,
                        &mut b_tx,
                        &json!({
                            "action": "grant.stop",
                            "expected_instance": alpha_uid,
                            "grant_id": open_id,
                            "request_id": "c6-stop-before-tail"
                        }),
                    )
                    .unwrap();
                }
                let dl = now_ms() + 900_000;
                let prev = grants::request(
                    &tx,
                    &p_tx,
                    &mut b_tx,
                    &json!({
                        "action": "grant.preview",
                        "expected_instance": alpha_uid,
                        "goal": tail_granted_root,
                        "max_calls": 3,
                        "deadline_ms": dl,
                        "children": "scope",
                        "meetings": false
                    }),
                )
                .unwrap()
                .value;
                grants::request(
                    &tx,
                    &p_tx,
                    &mut b_tx,
                    &json!({
                        "action": "grant.apply",
                        "expected_instance": alpha_uid,
                        "goal": tail_granted_root,
                        "max_calls": 3,
                        "deadline_ms": dl,
                        "children": "scope",
                        "meetings": false,
                        "review_id": prev["review_id"],
                        "request_id": "c6-tail-grant-apply"
                    }),
                )
                .unwrap();
                tx.commit().unwrap();
            }

            let mut t_tail = message(db, "c6-clear-19-woken");
            t_tail["text"] = json!("批量取消这 19 张子单");
            reviewed_begin(db, &t_tail).unwrap();
            launch_round(db, "c6-clear-19-woken", Some(0)).unwrap();
            let tail_prop = requests::tool(
                db,
                &json!({
                    "request_id": "c6-clear-19-woken",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_order",
                    "args": {"action": "clear_queue", "project": "alpha", "orders": batch_children}
                }),
            )
            .unwrap();
            assert_eq!(tail_prop["state"], "waiting");
            let tail_card = requests::inspect(
                db,
                &json!({"action": "personal.request", "id": tail_prop["request"]}),
            )
            .unwrap();
            assert_eq!(tail_card["effect"]["impact"]["woken_parents_total"], 19);
            assert_eq!(
                tail_card["effect"]["impact"]["woken_parents_truncated"],
                true
            );
            assert!(!tail_card["effect"]["impact"]["woken_parents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["id"] == tail_granted_root));
            assert_eq!(tail_card["effect"]["impact"]["wakes_granted_parent"], true);
            assert_eq!(tail_card["envelope"]["cost_bound"]["paid_runs"], true);
            finish(
                db,
                &json!({"request_id": "c6-clear-19-woken", "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                db,
                &json!({"id": tail_prop["request"], "revision": tail_prop["revision"], "decision": "deny"}),
            )
            .unwrap();
        }
    }

    #[test]
    fn m67_d1_d6_runtime_matching_choice_observations_and_model_config_edge_cases() {
        let mut s = store();
        team(&mut s, "alpha");
        let alpha_uid = knowledge::uid(&s.db, "alpha").unwrap();
        let actor = secretary_id(&s.db).unwrap();
        let platform_disc = json!({
            "installed": ["pi", "codex"],
            "sources": [],
            "discovery": [{
                "harness": "pi",
                "source_ref": null,
                "alias": "host login",
                "available": true,
                "response": {
                    "scope": "account",
                    "host_version": "0.52.12",
                    "truncated": false,
                    "observed_ms": 1700000500000i64,
                    "models": [
                        {"provider": "fixture", "id": "glm-5.3", "display_name": "GLM 5.3", "selection": "fixture/glm-5.3", "current": true, "effort": {"kind": "fixed", "levels": ["low", "medium", "high"]}},
                        {"provider": "fixture", "id": "glm-5.3-flash", "display_name": "GLM 5.3 Flash", "selection": "fixture/glm-5.3-flash", "current": false, "effort": {"kind": "fixed", "levels": ["low", "medium", "high"]}},
                        {"provider": "fixture", "id": "glm-5.4", "display_name": "GLM 5.4", "selection": "fixture/glm-5.4", "current": false, "effort": {"kind": "fixed", "levels": ["low", "medium", "high"]}},
                        {"provider": "fixture", "id": "dup-model", "display_name": "Dup A", "selection": "fixture/dup-model", "current": false, "effort": {"kind": "none"}},
                        {"provider": "fixture", "id": "dup_model", "display_name": "Dup B", "selection": "fixture/dup_model", "current": false, "effort": {"kind": "none"}}
                    ]
                }
            }]
        });

        // 1. D1 + D2: Direct 0-profile seat with explicit effort="high" keeps effort & host login
        //    when switching model with explicit same harness="pi", and reset_effort clears effort.
        {
            let tx = s.db.transaction().unwrap();
            let p_tx = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let v = Board::load(&tx, &p_tx).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "runtime.set",
                    "agent": "8381",
                    "harness": "pi",
                    "model": "fixture/glm-5.3",
                    "effort": "high",
                    "expected_instance": alpha_uid,
                    "version": v,
                    "request_id": "m67-seed-rt"
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(models::version(&s.db).unwrap(), 0);

        let run_tool =
            |store: &mut Store, tid: &str, text: &str, tool: &str, args: Value| -> Value {
                let mut m = message(&store.db, tid);
                m["text"] = json!(text);
                begin(&store.db, &m).unwrap();
                launch_round(&store.db, tid, Some(0)).unwrap();
                let prop = requests::tool(
                    &store.db,
                    &json!({
                        "request_id": tid,
                        "actor": actor,
                        "attempt": 1,
                        "tool": tool,
                        "args": args,
                        "platform": platform_disc
                    }),
                )
                .unwrap();
                finish(
                    &store.db,
                    &json!({"request_id": tid, "attempt": 1, "reason": "service_interrupted"}),
                )
                .unwrap();
                prop
            };

        let rt_prop = run_tool(
            &mut s,
            "m67-direct-rt",
            "只把 8381 的模型换成 GLM5.3 Flash",
            "chat_assignment",
            json!({"action": "runtime", "project": "alpha", "people": ["8381"], "harness": "pi", "model": "GLM5.3 Flash"}),
        );
        assert_eq!(rt_prop["state"], "waiting");
        requests::decide(
            &s.db,
            &json!({"id": rt_prop["request"], "revision": rt_prop["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let platform_no_disc = json!({"installed": ["pi", "codex"], "sources": []});
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action": "personal.perform", "id": rt_prop["request"], "platform": platform_no_disc}),
                16,
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            assert_eq!(out["state"], "done");
        }
        assert_eq!(models::version(&s.db).unwrap(), 0);
        let b_after_rt = Board::load(
            &s.db,
            &Store::query_project(&s.db, "alpha").unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(
            b_after_rt.seats["8381"].model.as_deref(),
            Some("fixture/glm-5.3-flash")
        );
        assert_eq!(b_after_rt.seats["8381"].effort.as_deref(), Some("high"));
        assert!(b_after_rt.seats["8381"].profile.is_none());

        // Folded-key collision (`dup-model` vs `dup_model`) refuses unique match; `+` variant rejects.
        let col_lookup = run_tool(
            &mut s,
            "m67-folded-col",
            "查看 dup model 型号",
            "chat_lookup",
            json!({"view": "models", "harness": "pi", "query": "dup model", "discover": true}),
        );
        assert_eq!(
            col_lookup["match_result"]["match_state"],
            "ambiguous_folded_collision"
        );
        assert!(col_lookup["match_result"]["unique"].is_null());
        assert!(col_lookup["field_boundaries"].is_object());

        let plus_rej = run_tool(
            &mut s,
            "m67-plus-rej",
            "把 8381 换成 fixture/glm-5.4+",
            "chat_assignment",
            json!({"action": "runtime", "project": "alpha", "people": ["8381"], "harness": "pi", "model": "fixture/glm-5.4+"}),
        );
        assert_eq!(plus_rej["state"], "unavailable");
        assert_eq!(plus_rej["reason"], "model_not_found");

        // 2. D4: Distinguish `unobserved` (prior run exists under older config) vs `never_run` (0 runs).
        let id_8381 = address::person(&s.db, "8381").unwrap().address.identity;
        s.db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
             VALUES('RUN-M67-OLD','alpha','8381','ORD-1',1700000100000,1700000200000)",
            [],
        )
        .unwrap();
        s.db.execute(
            "INSERT INTO run_environments(run,claim,session)
             VALUES('RUN-M67-OLD',?1,?2)",
            params![
                json!({
                    "instance": alpha_uid,
                    "owner_identity": id_8381,
                    "harness": "pi",
                    "requested_model": "fixture/glm-5.3",
                    "requested_effort": "high"
                })
                .to_string(),
                json!({
                    "model": "fixture/glm-5.3",
                    "effort": "high",
                    "sent_effort": "high",
                    "effort_status": "verified"
                })
                .to_string()
            ],
        )
        .unwrap();
        let sc = run_tool(
            &mut s,
            "m67-obs-distinction",
            "核对 8381 与 8382 的实测状态",
            "chat_lookup",
            json!({"view": "staff_config", "project": "alpha", "people": ["8381", "8382"]}),
        );
        let sc_map: BTreeMap<(String, String), Value> = sc["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    (
                        r["person_id"].as_str().unwrap().to_owned(),
                        r["scope_kind"].as_str().unwrap().to_owned(),
                    ),
                    r.clone(),
                )
            })
            .collect();
        assert_eq!(
            sc_map[&("8381".into(), "project_seat".into())]["observed"]["status"],
            "unobserved"
        );
        assert_eq!(
            sc_map[&("8381".into(), "project_seat".into())]["observed"]["prior_observed_ms"],
            1700000200000i64
        );
        assert_eq!(
            sc_map[&("8382".into(), "project_seat".into())]["observed"]["status"],
            "host_default"
        );

        // 3. D6 (O32): `runtime_clean` `cancel_pending` clears a queued runtime switch on a running seat!
        {
            s.db.execute(
                "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
                 VALUES('RUN-M67-LIVE','alpha','8381','ORD-LIVE',1700000300000,NULL)",
                [],
            )
            .unwrap();
            let p_cur = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(&s.db, &p_cur).unwrap();
            b_cur.pending_runtimes.insert(
                "8381".into(),
                Seat::native("pi", Some("fixture/glm-5.4".into())),
            );
            b_cur
                .pending_after
                .insert("8381".into(), "RUN-M67-LIVE".into());
            b_cur.version += 1;
            b_cur.save(&s.db, "alpha").unwrap();
        }
        let clean_pend = run_tool(
            &mut s,
            "m67-cancel-pending",
            "撤销 8381 排队中的待生效运行配置",
            "chat_model_config",
            json!({
                "action": "runtime_clean",
                "project": "alpha",
                "person": "8381",
                "clean_mode": "cancel_pending"
            }),
        );
        assert_eq!(clean_pend["state"], "waiting");
        requests::decide(
            &s.db,
            &json!({"id": clean_pend["request"], "revision": clean_pend["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action": "personal.perform", "id": clean_pend["request"], "platform": platform_disc}),
                16,
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            assert_eq!(out["state"], "done");
        }
        let b_after_clean = Board::load(
            &s.db,
            &Store::query_project(&s.db, "alpha").unwrap().unwrap(),
        )
        .unwrap();
        assert!(!b_after_clean.pending_runtimes.contains_key("8381"));
        assert_eq!(
            b_after_clean.seats["8381"].model.as_deref(),
            Some("fixture/glm-5.3-flash")
        );
        s.db.execute(
            "UPDATE work_runs SET ended_ms=1700000400000 WHERE id='RUN-M67-LIVE'",
            [],
        )
        .unwrap();

        // 4. D6 (O33): `profile_create` Save-As via `base_profile` inherits base settings cleanly.
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "base-p1",
                "name": "BaseP1",
                "harness": "pi",
                "model": "fixture/glm-5.3",
                "effort": "medium",
                "request_id": "m67-seed-base"
            }),
        )
        .unwrap();
        let save_as = run_tool(
            &mut s,
            "m67-save-as",
            "基于 BaseP1 另存为新实例 DerivedP2，强度改为 high",
            "chat_model_config",
            json!({
                "action": "profile_create",
                "base_profile": "base-p1",
                "profile_id": "derived-p2",
                "name": "DerivedP2",
                "effort": "high"
            }),
        );
        assert_eq!(save_as["state"], "waiting");
        requests::decide(
            &s.db,
            &json!({"id": save_as["request"], "revision": save_as["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action": "personal.perform", "id": save_as["request"], "platform": platform_disc}),
                16,
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            assert_eq!(out["state"], "done");
        }
        let derived = models::lookup_profile(&s.db, "derived-p2", None)
            .unwrap()
            .unwrap();
        assert_eq!(derived.harness, "pi");
        assert_eq!(derived.model.as_deref(), Some("fixture/glm-5.3"));
        assert_eq!(derived.effort.as_deref(), Some("high"));

        // 5. D6 (O34): `service_set` executes cleanly without `platform["discovery"]` on perform!
        let svc_set = run_tool(
            &mut s,
            "m67-svc-set",
            "将总经理模型设为 GLM5.3 Flash，时区设为 UTC+08:00",
            "chat_model_config",
            json!({
                "action": "service_set",
                "service_role": "manager",
                "harness": "pi",
                "model": "GLM5.3 Flash",
                "timezone": "UTC+08:00"
            }),
        );
        assert_eq!(svc_set["state"], "waiting");
        requests::decide(
            &s.db,
            &json!({"id": svc_set["request"], "revision": svc_set["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let platform_no_disc = json!({"installed": ["pi", "codex"], "sources": []});
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action": "personal.perform", "id": svc_set["request"], "platform": platform_no_disc}),
                16,
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            assert_eq!(out["state"], "done");
        }

        // 6. Codex PR #233 P2 regressions:
        //    (a) Selecting an explicit cross-harness profile (`codex-prof` on `codex`) WITHOUT passing
        //        `harness` derives `target_harness == "codex"` and binds `codex-prof` with 0 new profiles.
        //    (b) Switching a seat from a private-source profile with an effort override back to
        //        `account: "host login"` together with `reset_effort: true` sets `host_login: true`
        //        alongside `effort: null` and produces a valid reviewable plan.
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "codex-prof",
                "name": "CodexProf",
                "harness": "codex",
                "model": "gpt-5.4",
                "request_id": "m67-seed-codex-prof"
            }),
        )
        .unwrap();
        let cross_prof = run_tool(
            &mut s,
            "m67-cross-harness-profile",
            "把 8381 切换到 CodexProf 实例",
            "chat_assignment",
            json!({"action": "runtime", "project": "alpha", "people": ["8381"], "profile": "codex-prof"}),
        );
        assert_eq!(cross_prof["state"], "waiting", "{cross_prof}");
        let cross_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": cross_prof["request"]}),
        )
        .unwrap();
        assert_eq!(cross_card["effect"]["create"].as_array().unwrap().len(), 0);
        assert_eq!(cross_card["effect"]["seats"][0]["new"]["harness"], "codex");
        assert_eq!(
            cross_card["effect"]["seats"][0]["new"]["profile_id"],
            "codex-prof"
        );
        requests::decide(
            &s.db,
            &json!({"id": cross_prof["request"], "revision": cross_prof["revision"], "decision": "deny"}),
        )
        .unwrap();

        let src_ref: crate::orchestrator::sources::SourceRef = serde_json::from_value(json!({
            "kind": "pi",
            "source_id": "11111111111111111111111111111111",
            "revision": 1
        }))
        .unwrap();
        {
            let p_cur = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(&s.db, &p_cur).unwrap();
            b_cur.activate(
                "8381",
                Seat {
                    harness: "pi".into(),
                    model: Some("fixture/glm-5.3".into()),
                    effort: Some("high".into()),
                    profile: Some(models::Binding {
                        profile_id: "priv-effort-prof".into(),
                        revision: 1,
                    }),
                    source_ref: Some(src_ref),
                },
            );
            b_cur.version += 1;
            b_cur.save(&s.db, "alpha").unwrap();
        }
        let host_reset = run_tool(
            &mut s,
            "m67-host-login-reset-eff",
            "把 8381 切回 host login 并恢复默认档位",
            "chat_assignment",
            json!({
                "action": "runtime",
                "project": "alpha",
                "people": ["8381"],
                "account": "host login",
                "reset_effort": true
            }),
        );
        assert_eq!(host_reset["state"], "waiting", "{host_reset}");
        let host_reset_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": host_reset["request"]}),
        )
        .unwrap();
        assert_eq!(
            host_reset_card["effect"]["seats"][0]["account"],
            "host login"
        );
        assert!(host_reset_card["effect"]["seats"][0]["new"]["effort"].is_null());
        assert!(host_reset_card["effect"]["seats"][0]["new"]["profile_id"].is_null());
        requests::decide(
            &s.db,
            &json!({"id": host_reset["request"], "revision": host_reset["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let platform_no_disc = json!({"installed": ["pi", "codex"], "sources": []});
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action": "personal.perform", "id": host_reset["request"], "platform": platform_no_disc}),
                16,
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            assert_eq!(out["state"], "done");
        }

        // 7. Codex PR #233 round-2 P2 regressions:
        //    (a) `chat_staffing` with `model: "GLM5.3 Flash"` ignores a saved profile whose display
        //        name is `"GLM5.3 Flash"` when its underlying `model` is `"fixture/glm-5.4"`,
        //        falling through to discovery and matching `"fixture/glm-5.3-flash"`.
        //    (b) `chat_lookup(view="models", profile="BaseP1")` resolves display names across
        //        `appointments_in_use` and `profile_references`, not just `saved_profiles`.
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "misleading-staff-prof",
                "name": "GLM5.3 Flash",
                "harness": "pi",
                "model": "fixture/glm-5.4",
                "request_id": "m67-seed-misleading-staff"
            }),
        )
        .unwrap();
        let staff_flash = run_tool(
            &mut s,
            "m67-staff-ignore-misleading-name",
            "给 alpha 招一人用 GLM5.3 Flash",
            "chat_staffing",
            json!({"mode": "hire", "project": "alpha", "count": 1, "harness": "pi", "model": "GLM5.3 Flash"}),
        );
        assert_eq!(staff_flash["state"], "waiting", "{staff_flash}");
        let staff_flash_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": staff_flash["request"]}),
        )
        .unwrap();
        assert_eq!(
            staff_flash_card["effect"]["create_profiles"][0]["model"],
            "fixture/glm-5.3-flash"
        );
        requests::decide(
            &s.db,
            &json!({"id": staff_flash["request"], "revision": staff_flash["revision"], "decision": "deny"}),
        )
        .unwrap();

        {
            let tx = s.db.transaction().unwrap();
            let p_tx = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let v = Board::load(&tx, &p_tx).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({
                    "action": "join",
                    "agent": "8382",
                    "harness": "pi",
                    "profile_id": "base-p1",
                    "revision": 1,
                    "expected_instance": alpha_uid,
                    "version": v,
                    "request_id": "m67-bind-8382-basep1"
                }),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let by_name = run_tool(
            &mut s,
            "m67-models-filter-by-display-name",
            "按名称 BaseP1 查询模型使用情况",
            "chat_lookup",
            json!({"view": "models", "profile": "BaseP1", "discover": false}),
        );
        assert_eq!(by_name["appointments_total"], 1, "{by_name}");
        assert_eq!(by_name["appointments_in_use"][0]["person_id"], "8382");
        assert_eq!(by_name["appointments_in_use"][0]["profile_id"], "base-p1");

        // 8. Round-3 Codex & Copilot regressions:
        //    (a) `service_set` checks discovered effort capability (`effort.kind == "none"` rejects `effort: "high"`).
        //    (b) Long staffing reviews retain every person and exclusion in one decision.
        //    (c) Legacy `[version, seat]` secretary fingerprint upgrades without `personal_model_changed` or session revocation.
        let svc_eff_rej = run_tool(
            &mut s,
            "m67-svc-effort-cap-check",
            "把总经理模型设为 dup-model 且强度设为 high",
            "chat_model_config",
            json!({
                "action": "service_set",
                "service_role": "manager",
                "harness": "pi",
                "model": "fixture/dup-model",
                "effort": "high"
            }),
        );
        assert_eq!(svc_eff_rej["state"], "unavailable", "{svc_eff_rej}");
        assert_eq!(svc_eff_rej["reason"], "effort_unsupported");

        let split_excl = run_tool(
            &mut s,
            "m67-split-keep-exclude",
            "给 alpha 补足 20 人但排除 8382",
            "chat_staffing",
            json!({
                "mode": "fill",
                "project": "alpha",
                "count": 20,
                "exclude": ["8382"],
                "harness": "pi",
                "model": "fixture/glm-5.3",
                "effort": "medium"
            }),
        );
        assert_eq!(split_excl["state"], "waiting", "{split_excl}");
        let split_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": split_excl["request"]}),
        )
        .unwrap();
        let effect = &split_card["effect"];
        assert_eq!(effect["exclude"], json!(["8382"]));
        assert_eq!(effect["people"].as_array().unwrap().len(), 20);
        assert!(effect["people"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != "8382"));
        assert!(effect["batch_split"].is_null());
        assert_eq!(
            effect["review_pages"],
            json!([{"first":1,"last":16},{"first":17,"last":20}])
        );
        requests::decide(
            &s.db,
            &json!({"id": split_excl["request"], "revision": split_excl["revision"], "decision": "deny"}),
        )
        .unwrap();

        let sec_contact = address::person(&s.db, &actor).unwrap().address;
        let (sec_view, sec_seat) = profile::selected(&s.db, &sec_contact).unwrap();
        let legacy_fp = profile::legacy_secretary_fingerprint(&sec_view, &sec_seat).unwrap();
        let mut legacy_msg = message(&s.db, "m67-legacy-sec-fp");
        legacy_msg["fingerprint"] = json!(legacy_fp);
        begin(&s.db, &legacy_msg).unwrap();
        launch_round(&s.db, "m67-legacy-sec-fp", Some(0)).unwrap();
        finish(
            &s.db,
            &json!({"request_id": "m67-legacy-sec-fp", "attempt": 1, "answer": "legacy ok"}),
        )
        .unwrap();

        // 9. Round-4 Codex P2 regression:
        //    `profile_edit` (and `profile_create` via `base_profile`) checks discovered model
        //    capabilities on effort-only edits or when repeating the existing model.
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "no-effort-prof",
                "name": "NoEffortProf",
                "harness": "pi",
                "model": "fixture/dup-model",
                "request_id": "m67-seed-no-effort-prof"
            }),
        )
        .unwrap();
        let pedit_eff_only = run_tool(
            &mut s,
            "m67-pedit-effort-only-cap",
            "把 NoEffortProf 的强度改为 high",
            "chat_model_config",
            json!({
                "action": "profile_edit",
                "profile": "no-effort-prof",
                "effort": "high"
            }),
        );
        assert_eq!(pedit_eff_only["state"], "unavailable", "{pedit_eff_only}");
        assert_eq!(pedit_eff_only["reason"], "effort_unsupported");

        let pedit_repeat_m = run_tool(
            &mut s,
            "m67-pedit-repeat-model-cap",
            "把 NoEffortProf 保持 dup-model 但强度改为 high",
            "chat_model_config",
            json!({
                "action": "profile_edit",
                "profile": "no-effort-prof",
                "model": "fixture/dup-model",
                "effort": "high"
            }),
        );
        assert_eq!(pedit_repeat_m["state"], "unavailable", "{pedit_repeat_m}");
        assert_eq!(pedit_repeat_m["reason"], "effort_unsupported");

        let pcreate_base_eff = run_tool(
            &mut s,
            "m67-pcreate-base-effort-cap",
            "基于 NoEffortProf 另存为新实例并把强度改为 high",
            "chat_model_config",
            json!({
                "action": "profile_create",
                "base_profile": "no-effort-prof",
                "profile_id": "derived-no-eff",
                "effort": "high"
            }),
        );
        assert_eq!(
            pcreate_base_eff["state"], "unavailable",
            "{pcreate_base_eff}"
        );
        assert_eq!(pcreate_base_eff["reason"], "effort_unsupported");

        // 10. Round-5 Codex P2 regression:
        //     `profile_edit` (and `profile_create` via `base_profile`) changing ONLY `account`
        //     without an effort override verifies that the target account offers the inherited model.
        let src_ref_other = json!({
            "kind": "pi",
            "source_id": "22222222222222222222222222222222",
            "revision": 1
        });
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "host-only-prof",
                "name": "HostOnlyProf",
                "harness": "pi",
                "model": "fixture/private-exclusive-model",
                "request_id": "m67-seed-host-only-prof"
            }),
        )
        .unwrap();
        let platform_with_priv = json!({
            "installed": ["pi", "codex"],
            "sources": [{
                "harness": "pi",
                "alias": "priv-acc",
                "available": true,
                "source_ref": src_ref_other
            }],
            "discovery": [{
                "harness": "pi",
                "source_ref": src_ref_other,
                "alias": "priv-acc",
                "available": true,
                "response": {
                    "scope": "account",
                    "host_version": "0.52.12",
                    "truncated": false,
                    "observed_ms": 1700000500000i64,
                    "models": [
                        {"provider": "fixture", "id": "glm-5.3", "display_name": "GLM 5.3", "selection": "fixture/glm-5.3", "current": true, "effort": {"kind": "fixed", "levels": ["low", "medium", "high"]}}
                    ]
                }
            }]
        });
        let mut m_acc = message(&s.db, "m67-pedit-account-only-missing-model");
        m_acc["text"] = json!("把 HostOnlyProf 切换到 priv-acc 账号");
        begin(&s.db, &m_acc).unwrap();
        launch_round(&s.db, "m67-pedit-account-only-missing-model", Some(0)).unwrap();
        let pedit_acc_only = requests::tool(
            &s.db,
            &json!({
                "request_id": "m67-pedit-account-only-missing-model",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_model_config",
                "args": {
                    "action": "profile_edit",
                    "profile": "host-only-prof",
                    "account": "priv-acc"
                },
                "platform": platform_with_priv
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "m67-pedit-account-only-missing-model", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        assert_eq!(pedit_acc_only["state"], "unavailable", "{pedit_acc_only}");
        assert_eq!(pedit_acc_only["reason"], "model_not_found");

        // 11. Round-6 Copilot regressions:
        //     (a) Effort-only `chat_assignment(action="runtime")` checks discovered model capability.
        //     (b) Multi-account batch `chat_assignment(action="runtime")` collects discovery targets
        //         for every seat's account in a single discovery request.
        //     (c) `chat_staffing` clarifies when two equally ranked profiles on the same account/model
        //         differ in `effort` and `effort` was omitted, and detects raw folded-name collisions
        //         (`dup-model` vs `dup_model`) even when only one supports the requested effort.
        {
            let p_cur = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let mut b_cur = Board::load(&s.db, &p_cur).unwrap();
            b_cur.activate("8381", Seat::native("pi", Some("fixture/dup-model".into())));
            b_cur.activate(
                "8382",
                Seat {
                    harness: "pi".into(),
                    model: Some("fixture/glm-5.3".into()),
                    effort: None,
                    profile: None,
                    source_ref: Some(serde_json::from_value(src_ref_other.clone()).unwrap()),
                },
            );
            b_cur.version += 1;
            b_cur.save(&s.db, "alpha").unwrap();
        }
        let rt_eff_only_rej = run_tool(
            &mut s,
            "m67-rt-effort-only-cap",
            "把 8381 的强度改为 high",
            "chat_assignment",
            json!({
                "action": "runtime",
                "project": "alpha",
                "people": ["8381"],
                "effort": "high"
            }),
        );
        assert_eq!(rt_eff_only_rej["state"], "unavailable", "{rt_eff_only_rej}");
        assert_eq!(rt_eff_only_rej["reason"], "effort_unsupported");

        let platform_no_disc_two_accs = json!({
            "installed": ["pi", "codex"],
            "sources": [{
                "harness": "pi",
                "alias": "priv-acc",
                "available": true,
                "source_ref": src_ref_other
            }]
        });
        let mut m_batch = message(&s.db, "m67-rt-multi-account-disc");
        m_batch["text"] = json!("把 alpha 全员模型换成 GLM5.3 Flash");
        begin(&s.db, &m_batch).unwrap();
        launch_round(&s.db, "m67-rt-multi-account-disc", Some(0)).unwrap();
        let batch_disc = requests::tool(
            &s.db,
            &json!({
                "request_id": "m67-rt-multi-account-disc",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {
                    "action": "runtime",
                    "project": "alpha",
                    "role": "all",
                    "model": "GLM5.3 Flash"
                },
                "platform": platform_no_disc_two_accs
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "m67-rt-multi-account-disc", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        assert_eq!(
            batch_disc["model_discovery"]["targets"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "{batch_disc}"
        );

        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "eff-low-p",
                "name": "EffLowP",
                "harness": "pi",
                "model": "fixture/unique-eff-model",
                "effort": "low",
                "request_id": "m67-seed-eff-low"
            }),
        )
        .unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "eff-high-p",
                "name": "EffHighP",
                "harness": "pi",
                "model": "fixture/unique-eff-model",
                "effort": "high",
                "request_id": "m67-seed-eff-high"
            }),
        )
        .unwrap();
        let staff_eff_conflict = run_tool(
            &mut s,
            "m67-staff-same-source-effort-conflict",
            "新招一人用 fixture/unique-eff-model",
            "chat_staffing",
            json!({"mode": "hire", "count": 1, "harness": "pi", "model": "fixture/unique-eff-model"}),
        );
        assert_eq!(
            staff_eff_conflict["state"], "waiting",
            "{staff_eff_conflict}"
        );
        let eff_q = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": staff_eff_conflict["request"]}),
        )
        .unwrap();
        assert_eq!(eff_q["kind"], "question", "{eff_q}");

        let platform_mixed_dup = json!({
            "installed": ["pi"],
            "sources": [],
            "discovery": [{
                "harness": "pi",
                "source_ref": null,
                "alias": "host login",
                "available": true,
                "response": {
                    "scope": "account",
                    "host_version": "0.52.12",
                    "truncated": false,
                    "observed_ms": 1700000500000i64,
                    "models": [
                        {"provider": "fixture", "id": "col-a", "display_name": "Col A", "selection": "fixture/col-model", "current": false, "effort": {"kind": "fixed", "levels": ["high"]}},
                        {"provider": "fixture", "id": "col_a", "display_name": "Col B", "selection": "fixture/col_model", "current": false, "effort": {"kind": "none"}}
                    ]
                }
            }]
        });
        let mut m_col = message(&s.db, "m67-staff-raw-collision-before-effort");
        m_col["text"] = json!("新招一人用 col model 强度 high");
        begin(&s.db, &m_col).unwrap();
        launch_round(&s.db, "m67-staff-raw-collision-before-effort", Some(0)).unwrap();
        let col_staff = requests::tool(
            &s.db,
            &json!({
                "request_id": "m67-staff-raw-collision-before-effort",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_staffing",
                "args": {"mode": "hire", "count": 1, "harness": "pi", "model": "col model", "effort": "high"},
                "platform": platform_mixed_dup
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "m67-staff-raw-collision-before-effort", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let col_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": col_staff["request"]}),
        )
        .unwrap();
        assert_eq!(col_card["kind"], "question", "{col_card}");

        // 12. Round-7 Codex P1 regression:
        //     `profile_enable` on a disabled profile referenced by a project with `automatic == false`
        //     but an active goal grant blocks under `turn_holds_execution` ("先别开工") and reports
        //     `cost_bound.paid_runs == true` in its approval envelope when proposed normally.
        {
            let p_tx = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let mut b_tx = Board::load(&s.db, &p_tx).unwrap();
            b_tx.automatic = false;
            b_tx.activate(
                "8382",
                Seat {
                    harness: "pi".into(),
                    model: Some("fixture/glm-5.3".into()),
                    effort: Some("medium".into()),
                    profile: Some(models::Binding {
                        profile_id: "base-p1".into(),
                        revision: 1,
                    }),
                    source_ref: None,
                },
            );
            b_tx.leader = Some("8382".into());
            b_tx.version += 1;
            b_tx.save(&s.db, "alpha").unwrap();
        }
        let goal_prop = run_tool(
            &mut s,
            "m67-seed-granted-goal",
            "给 alpha 建目标并授权运行：核对单目标授权守卫",
            "chat_goal",
            json!({
                "action": "create",
                "project": "alpha",
                "outcome": "Verify goal grant guard",
                "scope": "grant-hold-goal",
                "acceptance": "checked",
                "verification": "unit test",
                "dispatch": "run",
                "max_calls": 4,
                "minutes": 30
            }),
        );
        assert_eq!(goal_prop["state"], "waiting", "{goal_prop}");
        requests::decide(
            &s.db,
            &json!({"id": goal_prop["request"], "revision": goal_prop["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            let out = perform(
                &tx,
                &json!({"action": "personal.perform", "id": goal_prop["request"], "platform": platform_disc}),
                16,
            )
            .unwrap()
            .value;
            tx.commit().unwrap();
            assert_eq!(out["state"], "done", "{out}");
        }
        models::write_model(
            &s.db,
            &json!({
                "action": "disable",
                "version": models::version(&s.db).unwrap(),
                "profile_id": "base-p1",
                "revision": 1,
                "request_id": "m67-disable-base-p1"
            }),
        )
        .unwrap();
        let enable_held = run_tool(
            &mut s,
            "m67-enable-blocked-by-goal-grant-hold",
            "把 BaseP1 重新启用，但先别开工",
            "chat_model_config",
            json!({
                "action": "profile_enable",
                "profile": "base-p1"
            }),
        );
        assert_eq!(
            enable_held["state"], "blocked_by_turn_intent",
            "{enable_held}"
        );
        assert_eq!(enable_held["disposition"], "explicit_hold", "{enable_held}");

        let enable_ok = run_tool(
            &mut s,
            "m67-enable-with-goal-grant-envelope",
            "现在把 BaseP1 重新启用",
            "chat_model_config",
            json!({
                "action": "profile_enable",
                "profile": "base-p1"
            }),
        );
        assert_eq!(enable_ok["state"], "waiting", "{enable_ok}");
        let enable_card = requests::inspect(
            &s.db,
            &json!({"action": "personal.request", "id": enable_ok["request"]}),
        )
        .unwrap();
        assert_eq!(
            enable_card["envelope"]["cost_bound"]["paid_runs"],
            json!(true),
            "{enable_card}"
        );
        assert_eq!(
            enable_card["effect"]["execution_impact"]["may_trigger_paid_runs"],
            json!(true)
        );
        requests::decide(
            &s.db,
            &json!({"id": enable_ok["request"], "revision": enable_ok["revision"], "decision": "approve"}),
        )
        .unwrap();
        {
            let tx = s.db.transaction().unwrap();
            perform(
                &tx,
                &json!({"action": "personal.perform", "id": enable_ok["request"], "platform": platform_disc}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
        }

        // 13. Round-8 Copilot regressions:
        //     (a) `service_set` with `profile` rejects conflicting explicit `account`/`harness`/`effort`.
        //     (b) `chat_lookup(view="models", query=...)` treats two distinct sources sharing an alias
        //         as `ambiguous_multiple_sources` (never collapsing by display alias).
        //     (c) `assignment/runtime.rs` returns `discovery_truncated` (not `model_not_found`) when
        //         `omitted_targets > 0` omitted the seat's account target.
        let mut m_svc_conf = message(&s.db, "m67-svc-profile-effort-conflict");
        m_svc_conf["text"] = json!("把总经理设为 BaseP1 实例但强度设为 high");
        begin(&s.db, &m_svc_conf).unwrap();
        launch_round(&s.db, "m67-svc-profile-effort-conflict", Some(0)).unwrap();
        let svc_prof_err = requests::tool(
            &s.db,
            &json!({
                "request_id": "m67-svc-profile-effort-conflict",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_model_config",
                "args": {
                    "action": "service_set",
                    "service_role": "manager",
                    "profile": "base-p1",
                    "effort": "high"
                },
                "platform": platform_disc
            }),
        )
        .unwrap_err();
        assert_eq!(svc_prof_err.code(), "conflicting_profile_constraints");
        finish(
            &s.db,
            &json!({"request_id": "m67-svc-profile-effort-conflict", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        let src_a =
            json!({"kind": "pi", "source_id": "33333333333333333333333333333333", "revision": 1});
        let src_b =
            json!({"kind": "pi", "source_id": "44444444444444444444444444444444", "revision": 1});
        let platform_same_alias = json!({
            "installed": ["pi"],
            "sources": [
                {"harness": "pi", "alias": "shared-alias", "available": true, "source_ref": src_a},
                {"harness": "pi", "alias": "shared-alias", "available": true, "source_ref": src_b}
            ],
            "discovery": [
                {
                    "harness": "pi",
                    "source_ref": src_a,
                    "alias": "shared-alias",
                    "available": true,
                    "response": {
                        "scope": "account",
                        "host_version": "0.52.12",
                        "truncated": false,
                        "observed_ms": 1700000500000i64,
                        "models": [{"provider": "fixture", "id": "same-m", "display_name": "Same M", "selection": "fixture/same-m", "current": false, "effort": {"kind": "none"}}]
                    }
                },
                {
                    "harness": "pi",
                    "source_ref": src_b,
                    "alias": "shared-alias",
                    "available": true,
                    "response": {
                        "scope": "account",
                        "host_version": "0.52.12",
                        "truncated": false,
                        "observed_ms": 1700000500000i64,
                        "models": [{"provider": "fixture", "id": "same-m", "display_name": "Same M", "selection": "fixture/same-m", "current": false, "effort": {"kind": "none"}}]
                    }
                }
            ]
        });
        let mut m_alias = message(&s.db, "m67-lookup-same-alias-two-sources");
        m_alias["text"] = json!("查 same-m 模型");
        begin(&s.db, &m_alias).unwrap();
        launch_round(&s.db, "m67-lookup-same-alias-two-sources", Some(0)).unwrap();
        let alias_lookup = requests::tool(
            &s.db,
            &json!({
                "request_id": "m67-lookup-same-alias-two-sources",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "models", "harness": "pi", "query": "fixture/same-m", "discover": true},
                "platform": platform_same_alias
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "m67-lookup-same-alias-two-sources", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        assert_eq!(
            alias_lookup["match_result"]["match_state"], "ambiguous_multiple_sources",
            "{alias_lookup}"
        );
        assert!(alias_lookup["match_result"]["unique"].is_null());

        let platform_omitted = json!({
            "installed": ["pi"],
            "sources": [],
            "discovery": {
                "entries": [],
                "omitted_targets": 1
            }
        });
        let mut m_omit = message(&s.db, "m67-rt-omitted-targets");
        m_omit["text"] = json!("把 8381 换成 GLM5.3 Flash");
        begin(&s.db, &m_omit).unwrap();
        launch_round(&s.db, "m67-rt-omitted-targets", Some(0)).unwrap();
        let omit_rt = requests::tool(
            &s.db,
            &json!({
                "request_id": "m67-rt-omitted-targets",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {"action": "runtime", "project": "alpha", "people": ["8381"], "harness": "pi", "model": "GLM5.3 Flash"},
                "platform": platform_omitted
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "m67-rt-omitted-targets", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        assert_eq!(omit_rt["state"], "unavailable", "{omit_rt}");
        assert_eq!(omit_rt["reason"], "discovery_truncated");
    }

    #[test]
    fn m68_e1_project_lifecycle_git_versions_and_uid_cascade() {
        let mut s = store();
        team(&mut s, "alpha");
        let alpha_uid: String =
            s.db.query_row(
                "SELECT uid FROM project_instances WHERE project='alpha'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let actor = secretary_id(&s.db).unwrap();
        let platform = json!({"installed": ["pi"], "sources": []});

        // 1. Local-source clarification on chat_project(action="create") sets local_choices=true
        //    and never leaks raw local paths into chat_open_matters or continuation.
        let mut m_loc = message(&s.db, "m68-e1-local-choice");
        m_loc["text"] = json!("把 “/tmp/secret-repo-a” 或 “/tmp/secret-repo-b” 建成项目");
        reviewed_begin(&s.db, &m_loc).unwrap();
        launch_round(&s.db, "m68-e1-local-choice", Some(0)).unwrap();
        let ask_loc = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-local-choice",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "create"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(ask_loc["state"], "waiting", "{ask_loc}");
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-local-choice", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let matters_dump =
            matters::summary_for_turn(&s.db, &receipt(&s.db, "m68-e1-local-choice").unwrap())
                .unwrap()
                .to_string();
        assert!(
            !matters_dump.contains("secret-repo-a") && !matters_dump.contains("secret-repo-b"),
            "raw local path leaked into open_matters: {matters_dump}"
        );
        let answered = requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": ask_loc["request"], "revision": 1, "decision": "answer", "choices": [2]}),
        )
        .unwrap();
        assert_eq!(answered["state"], "answered");
        let resumed_loc = launch_round(&s.db, "m68-e1-local-choice", Some(1)).unwrap();
        assert_eq!(resumed_loc["continuation"]["source_index"], 2);
        let model_visible = json!({
            "user": resumed_loc["prompt"],
            "continuation": resumed_loc["continuation"],
            "open_matters": resumed_loc["open_matters"],
            "turn_evidence": resumed_loc["turn_evidence"],
            "history": resumed_loc["history"],
        })
        .to_string();
        assert!(
            !model_visible.contains("secret-repo"),
            "raw local path leaked into model-visible payload: {model_visible}"
        );
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-local-choice", "attempt": 2, "answer": "ok"}),
        )
        .unwrap();

        // 2. Managed empty project create preview requires project_create_check inspection first.
        let mut m_create = message(&s.db, "m68-e1-empty-create");
        m_create["text"] = json!("新建空白项目 gamma");
        reviewed_begin(&s.db, &m_create).unwrap();
        launch_round(&s.db, "m68-e1-empty-create", Some(0)).unwrap();
        let need_insp = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-empty-create",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "create", "project": "gamma"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(
            need_insp["local_inspection"]["operation"],
            "project_create_check"
        );
        let mut plat_checked = platform.clone();
        plat_checked["inspection"] = json!({
            "request": need_insp["local_inspection"],
            "workspace_clear": true
        });
        let create_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-empty-create",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "create", "project": "gamma"},
                "platform": plat_checked
            }),
        )
        .unwrap();
        assert_eq!(create_plan["state"], "waiting", "{create_plan}");
        let create_req = requests::get(&s.db, create_plan["request"].as_str().unwrap()).unwrap();
        assert_eq!(create_req["effect"]["workspace_mode"], "managed_empty");
        assert_eq!(create_req["envelope"]["cost_bound"]["paid_runs"], false);
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-empty-create", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": create_plan["request"], "revision": 1, "decision": "deny"}),
        )
        .unwrap();
        assert!(Store::query_project(&s.db, "gamma").unwrap().is_none());

        // 3. Pause / resume + execution-hold guard when automatic=true.
        {
            let tx = s.db.transaction().unwrap();
            let p = Store::query_project(&tx, "alpha").unwrap().unwrap();
            let bv = Board::load(&tx, &p).unwrap().version;
            Store::work_tx(
                &tx,
                "alpha",
                "0",
                &json!({"action": "automatic", "on": true, "version": bv, "request_id": "auto-on"}),
                None,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        s.execute_control(ControlCommand::SetProjectStatusChecked {
            project_name: "alpha".into(),
            status: "paused".into(),
            expected_instance: Some(alpha_uid.clone()),
            expected_status: Some("active".into()),
            expected_board_version: None,
            expected_residents: None,
            expected_active_runs: None,
            chat_request_id: None,
        })
        .unwrap();
        assert_eq!(
            s.execute_control(ControlCommand::SetProjectStatusChecked {
                project_name: "alpha".into(),
                status: "paused".into(),
                expected_instance: Some("wrong-uid".into()),
                expected_status: Some("paused".into()),
                expected_board_version: None,
                expected_residents: None,
                expected_active_runs: None,
                chat_request_id: None,
            })
            .unwrap_err()
            .code(),
            "stale_project_instance"
        );
        assert_eq!(
            s.execute_control(ControlCommand::SetProjectStatusChecked {
                project_name: "alpha".into(),
                status: "active".into(),
                expected_instance: Some(alpha_uid.clone()),
                expected_status: Some("active".into()),
                expected_board_version: None,
                expected_residents: None,
                expected_active_runs: None,
                chat_request_id: None,
            })
            .unwrap_err()
            .code(),
            "project_status_changed"
        );

        let mut m_hold = message(&s.db, "m68-e1-resume-hold");
        m_hold["text"] = json!("恢复项目 alpha，但先别开工");
        reviewed_begin(&s.db, &m_hold).unwrap();
        launch_round(&s.db, "m68-e1-resume-hold", Some(0)).unwrap();
        let blocked_resume = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-resume-hold",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "resume", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(blocked_resume["state"], "blocked_by_turn_intent");
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-resume-hold", "attempt": 1, "answer": "held"}),
        )
        .unwrap();

        // Restore active status for git_operations & delete cascade tests.
        s.execute_control(ControlCommand::SetProjectStatusChecked {
            project_name: "alpha".into(),
            status: "active".into(),
            expected_instance: Some(alpha_uid.clone()),
            expected_status: Some("paused".into()),
            expected_board_version: None,
            expected_residents: None,
            expected_active_runs: None,
            chat_request_id: None,
        })
        .unwrap();

        // 4. git_operations & versions lookups strip raw repository paths and return clean git_hub versions note.
        crate::store::git_operations::initialize(&mut s.db).unwrap();
        let raw_secret_repo = "/private/host/checkout/alpha-secret";
        let binding = json!({
            "project_uid": alpha_uid,
            "repository": raw_secret_repo,
            "repository_id": "repo-id-1",
            "hub_id": "hub-id-1",
            "intent": {"operation": "create_branch", "branch": "work/1", "target_ref": "refs/heads/feat-1"},
            "source_commit": "1111111111111111111111111111111111111111",
            "expected_old": Value::Null,
            "checkout": "refs/heads/main",
            "checkout_commit": "0000000000000000000000000000000000000000"
        });
        let digest = sha256_hex(&binding.to_string());
        s.db.execute(
            "INSERT INTO git_operations(id,uid,actor,request_id,request_hash,repository,target_ref,binding,digest,state,created_ms)
             VALUES('gop-1',?1,'0','req-gop-1','rh-1',?2,'refs/heads/feat-1',?3,?4,'pending',1700000000000)",
            params![alpha_uid, raw_secret_repo, binding.to_string(), digest],
        )
        .unwrap();

        let mut m_gops = message(&s.db, "m68-e1-lookups");
        m_gops["text"] = json!("查看 alpha 的 Git 操作和正式版本");
        reviewed_begin(&s.db, &m_gops).unwrap();
        launch_round(&s.db, "m68-e1-lookups", Some(0)).unwrap();
        let ask_gops = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-lookups",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "git_operations", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(ask_gops["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-lookups", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let gops_res = requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": ask_gops["request"], "revision": 1, "decision": "session"}),
        )
        .unwrap();
        assert_eq!(gops_res["state"], "allowed_session");
        let resumed_gops = launch_round(&s.db, "m68-e1-lookups", Some(1)).unwrap();
        let cont_str = resumed_gops["continuation"].to_string();
        assert!(cont_str.contains("gop-1"));
        assert!(
            !cont_str.contains(raw_secret_repo),
            "raw repository path leaked in git_operations lookup: {cont_str}"
        );
        // Same-turn reuse works cleanly via git_operations_fingerprint.
        let reused_gops = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-lookups",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_lookup",
                "args": {"view": "git_operations", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(reused_gops["reused"], true);

        let ask_vers = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-lookups",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_lookup",
                "args": {"view": "versions", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(ask_vers["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-lookups", "attempt": 2, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": ask_vers["request"], "revision": 2, "decision": "once"}),
        )
        .unwrap();
        let resumed_vers = launch_round(&s.db, "m68-e1-lookups", Some(2)).unwrap();
        assert_eq!(resumed_vers["continuation"]["project_kind"], "git_hub");
        assert_eq!(resumed_vers["continuation"]["total"], 0);
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-lookups", "attempt": 3, "answer": "checked"}),
        )
        .unwrap();

        // 5. Delete without force blocked on enabled board; forced delete cascades obsolete/revoked/cancelled
        //    onto pending plans, session read grants, and open matters, allows continuation launch,
        //    and flags drift on same-name project recreation.
        let mut m_stale_plan = message(&s.db, "m68-e1-pending-pause");
        m_stale_plan["text"] = json!("暂停 alpha");
        reviewed_begin(&s.db, &m_stale_plan).unwrap();
        launch_round(&s.db, "m68-e1-pending-pause", Some(0)).unwrap();
        let stale_pause = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-pending-pause",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "pause", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(stale_pause["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-pending-pause", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        let mut m_del = message(&s.db, "m68-e1-delete");
        m_del["text"] = json!("强制删除项目 alpha");
        reviewed_begin(&s.db, &m_del).unwrap();
        launch_round(&s.db, "m68-e1-delete", Some(0)).unwrap();
        let unforced = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-delete",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "delete", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(unforced["state"], "unavailable");
        assert_eq!(unforced["reason"], "project_has_work_board_requires_force");

        let del_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "m68-e1-delete",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_project",
                "args": {"action": "delete", "project": "alpha", "force": true},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(del_plan["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-delete", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let del_id = del_plan["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": del_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let step1 = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": del_id, "platform": platform, "resume": true}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(step1["project_job"]["action"], "delete");
        assert_eq!(step1["project_job"]["expected_instance"], alpha_uid);

        // Also verify crash-recovery: committing DeleteProjectChecked with `chat_request_id`
        // persists the durable `project` step AND cascades UID invalidation atomically inside
        // the delete transaction, so `plans::perform` with NO `project_done` completes cleanly!
        s.execute_control(ControlCommand::DeleteProjectChecked {
            project_name: "alpha".into(),
            force: true,
            expected_instance: Some(alpha_uid.clone()),
            expected_status: Some("active".into()),
            expected_board_version: step1["project_job"]["expected_board_version"].as_u64(),
            expected_residents: Some(0),
            chat_request_id: Some(del_id.clone()),
        })
        .unwrap();

        let done_del = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({
                    "id": del_id,
                    "platform": platform,
                    "resume": true
                }),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(done_del["state"], "done", "{done_del}");
        assert_eq!(done_del["confirmed"], true);

        // Prior pending pause plan is now obsolete, session read permit is revoked,
        // and continuation turn launches cleanly without failing check_continuation!
        assert_eq!(
            requests::get(&s.db, stale_pause["request"].as_str().unwrap()).unwrap()["state"],
            "obsolete"
        );
        assert_eq!(
            requests::get(&s.db, ask_gops["request"].as_str().unwrap()).unwrap()["state"],
            "revoked"
        );
        let resumed_after_del = launch_round(&s.db, "m68-e1-delete", Some(1)).unwrap();
        assert_eq!(
            resumed_after_del["continuation"]["result"]["status"],
            "deleted"
        );

        let drift_before_recreate =
            requests::plans::live_receipt_drift_by_id(&s.db, &del_id).unwrap();
        assert_eq!(drift_before_recreate["changed"], false);
        assert_eq!(drift_before_recreate["project_deleted"], true);

        // Recreate same-name project "alpha" -> fresh uid, delete receipt reports recreation drift,
        // and old obsolete pause plan cannot be approved!
        s.execute_control(ControlCommand::CreateProject {
            name: "alpha".into(),
            location: "/unused-new".into(),
            hub_git_path: "/unused-new".into(),
        })
        .unwrap();
        let new_alpha_uid: String =
            s.db.query_row(
                "SELECT uid FROM project_instances WHERE project='alpha'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(new_alpha_uid, alpha_uid);
        let drift_after_recreate =
            requests::plans::live_receipt_drift_by_id(&s.db, &del_id).unwrap();
        assert_eq!(drift_after_recreate["changed"], true);
        assert_eq!(
            drift_after_recreate["recreated_instance"],
            json!(new_alpha_uid)
        );
        assert_eq!(
            requests::decide(
                &s.db,
                &json!({"action": "personal.decide", "id": stale_pause["request"], "revision": 1, "decision": "approve"}),
            )
            .unwrap_err()
            .code(),
            "inactive_chat_request"
        );
        finish(
            &s.db,
            &json!({"request_id": "m68-e1-delete", "attempt": 2, "answer": "deleted"}),
        )
        .unwrap();
    }

    #[test]
    fn m68_e2_person_rename_leave_leader_transfers_delegation_and_residents() {
        let mut s = store();
        let page = list(&s.db, &json!({})).unwrap();
        let to = page["peer"]["address"].clone();
        let fp = page["model"]["fingerprint"].clone();
        let actor = to["id"].clone();
        let platform = json!({
            "installed": ["pi", "codex"],
            "sources": [],
            "resident_runtime": {
                "7101": {"host_running": true, "subagent_running": false, "turn_active": false, "wakeup_queue_len": 0}
            }
        });

        let open_turn = |db: &Connection, tid: &str, text: &str| {
            begin(
                db,
                &json!({
                    "action": "personal.send",
                    "text": text,
                    "request_id": tid,
                    "to": to,
                    "fingerprint": fp
                }),
            )
            .unwrap();
            launch(db, tid).unwrap();
        };

        // Set up shared Pi profile + manager service profile + two on-demand projects (alpha, beta)
        // and one resident Git-hub project (resproj).
        let ver0 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": ver0,
                "request_id": "e2-prof",
                "profile_id": "pi-eng",
                "name": "Pi Eng",
                "harness": "pi",
                "model": "fixture/eng"
            }),
        )
        .unwrap();
        s.secretary(&json!({
            "action": "profile",
            "role": "manager",
            "profile": {"harness": "pi", "model": "fixture/eng", "profile_id": "pi-eng", "revision": 1},
            "version": 1
        }))
        .unwrap();

        for (id, nm) in [
            ("7001", "Lead One"),
            ("7002", "Dev Two"),
            ("7003", "Dev Three"),
            ("7004", "Mgr Four"),
            ("7005", "Idle Pool"),
            ("7101", "Res Alpha"),
            ("7102", "Res Beta"),
        ] {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: nm.into(),
                token_hash: sha256_hex(&format!("tok-{id}")),
                credentials_path: format!("/private/secret/creds-{id}.json"),
            })
            .unwrap();
        }

        for pname in ["alpha", "beta", "resproj"] {
            s.execute_control(ControlCommand::CreateProject {
                name: pname.into(),
                location: format!("/private/repo/{pname}"),
                hub_git_path: format!("/private/hub/{pname}.git"),
            })
            .unwrap();
        }
        let work_write = |st: &mut Store, proj: &str, mut r: Value| -> Value {
            let p = Store::query_project(&st.db, proj).unwrap().unwrap();
            r["version"] = json!(Board::load(&st.db, &p).unwrap().version);
            r["request_id"] = json!(mint_random_hex(8).unwrap());
            st.work_control(WorkCommand::User {
                project: proj.into(),
                request: r,
            })
            .unwrap()
            .value
        };
        work_write(&mut s, "alpha", json!({"action": "enable"}));
        work_write(&mut s, "beta", json!({"action": "enable"}));
        for id in ["7001", "7002", "7003"] {
            work_write(
                &mut s,
                "alpha",
                json!({"action": "join", "agent": id, "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
            );
        }
        work_write(
            &mut s,
            "alpha",
            json!({"action": "leader", "agent": "7001"}),
        );
        for id in ["7002", "7001"] {
            work_write(
                &mut s,
                "beta",
                json!({"action": "join", "agent": id, "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
            );
        }
        work_write(&mut s, "beta", json!({"action": "leader", "agent": "7001"}));

        // Hire 7101 and 7102 into resident project `resproj`.
        s.execute_control(ControlCommand::HireAgent {
            agent_id: "7101".into(),
            project_name: "resproj".into(),
            harness: "pi".into(),
            is_leader: true,
            role: "leader".into(),
            model: Some("fixture/res-v1".into()),
            sub_model: None,
            workspace_path: "/private/ws/resproj/7101".into(),
            branch_name: "mpa/agent-7101".into(),
        })
        .unwrap();
        s.execute_control(ControlCommand::UpdateAgentRuntime {
            id: "7101".into(),
            lifecycle_status: Some("idle".into()),
            pid: Some(Some(4242)),
            host_session_id: Some(Some("secret-host-sess".into())),
            last_error: None,
        })
        .unwrap();
        s.execute_control(ControlCommand::HireAgent {
            agent_id: "7102".into(),
            project_name: "resproj".into(),
            harness: "pi".into(),
            is_leader: false,
            role: "developer".into(),
            model: Some("fixture/res-v1".into()),
            sub_model: None,
            workspace_path: "/private/ws/resproj/7102".into(),
            branch_name: "mpa/agent-7102".into(),
        })
        .unwrap();
        s.execute_control(ControlCommand::UpdateAgentRuntime {
            id: "7102".into(),
            lifecycle_status: Some("idle".into()),
            pid: None,
            host_session_id: None,
            last_error: None,
        })
        .unwrap();

        // 1. `chat_lookup(view="residents")` is direct (no permission popup) and leaks zero secrets/paths.
        open_turn(&s.db, "e2-res-lookup", "查看所有常驻人员状态");
        let res_view = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-res-lookup",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "residents", "project": "resproj"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(res_view["state"], "verified");
        assert_eq!(res_view["total"], 2);
        let res_raw = res_view.to_string();
        assert!(!res_raw.contains("/private/"));
        assert!(!res_raw.contains("secret-host-sess"));
        assert!(!res_raw.contains("credentials_path"));
        assert!(!res_raw.contains("token_hash"));
        assert_eq!(res_view["items"][0]["host_running"], true);
        finish(
            &s.db,
            &json!({"request_id": "e2-res-lookup", "attempt": 1, "answer": "7101 and 7102"}),
        )
        .unwrap();

        // 2. `chat_person(action="rename")`: blocks reserved secretary, pins identity & revision,
        //    commits idempotently, and flags drift if renamed again.
        let sec_id = secretary_id(&s.db).unwrap();
        open_turn(&s.db, "e2-rename-sec", "把秘书改名为小秘");
        let sec_ren = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-rename-sec",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "rename", "person": sec_id, "name": "小秘"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(sec_ren["state"], "unavailable");
        assert_eq!(sec_ren["reason"], "reserved_identity_not_editable");
        finish(
            &s.db,
            &json!({"request_id": "e2-rename-sec", "attempt": 1, "answer": "reserved"}),
        )
        .unwrap();

        open_turn(&s.db, "e2-rename", "把 Dev Two 改名为 赵工");
        let ren_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-rename",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "rename", "person": "Dev Two", "name": "赵工"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(ren_plan["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e2-rename", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let ren_id = ren_plan["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": ren_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let ren_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": ren_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(ren_done["state"], "done");
        assert_eq!(ren_done["result"]["name"], "赵工");
        assert_eq!(ren_done["result"]["revision"], 2);
        assert_eq!(
            requests::plans::live_receipt_drift_by_id(&s.db, &ren_id).unwrap()["changed"],
            false
        );

        // 3. `chat_assignment(action="leader", transfers=...)` (O26):
        //    Create root goal + 2 child subtasks owned by 7002 (one READY, one SUBMITTED).
        let root_goal = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "outcome": "Ship O26", "scope": "src", "acceptance": "ok"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let sub_ready = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "parent": root_goal, "owner": "7002", "outcome": "Implement parser", "scope": "src/parser", "acceptance": "ok"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let sub_submitted = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "parent": root_goal, "owner": "7002", "outcome": "Submitted subtask", "scope": "src/review", "acceptance": "ok"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        // Transition `sub_submitted` into SUBMITTED directly on board so we test the no-self-review invariant.
        {
            let p_rec = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let mut b = Board::load(&s.db, &p_rec).unwrap();
            let idx = b.index(&sub_submitted).unwrap();
            b.orders[idx].state = "SUBMITTED".into();
            b.orders[idx].result = Some("done".into());
            b.version += 1;
            let tx = s.db.transaction().unwrap();
            b.save(&tx, "alpha").unwrap();
            tx.commit().unwrap();
        }

        // 3a. Attempting to transfer a SUBMITTED subtask is blocked (`submitted_subtask_requires_user_review`).
        open_turn(
            &s.db,
            "e2-lead-selfrev",
            "让赵工当 alpha 负责人并把已提交子单转给 Dev Three",
        );
        let self_rev = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-lead-selfrev",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {
                    "action": "leader",
                    "project": "alpha",
                    "person": "赵工",
                    "transfers": [{"order": sub_submitted, "owner": "Dev Three"}]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(self_rev["state"], "unavailable");
        assert_eq!(self_rev["reason"], "submitted_subtask_requires_user_review");
        finish(
            &s.db,
            &json!({"request_id": "e2-lead-selfrev", "attempt": 1, "answer": "user review required"}),
        )
        .unwrap();

        // 3b. Transferring the READY subtask to Dev Three while keeping SUBMITTED for user_review succeeds atomically!
        open_turn(
            &s.db,
            "e2-lead-ok",
            "让赵工接任 alpha 负责人，把 Implement parser 转给 Dev Three",
        );
        let lead_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-lead-ok",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {
                    "action": "leader",
                    "project": "alpha",
                    "person": "赵工",
                    "transfers": [{"order": sub_ready, "owner": "Dev Three"}]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(lead_plan["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e2-lead-ok", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let lead_req_id = lead_plan["request"].as_str().unwrap().to_owned();
        let lead_card = requests::get(&s.db, &lead_req_id).unwrap();
        assert_eq!(
            lead_card["effect"]["planned_transfers"][0]["to"]["id"],
            "7003"
        );
        assert_eq!(
            lead_card["effect"]["remaining_handover"][0]["action"],
            "user_review"
        );
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": lead_req_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let lead_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": lead_req_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(lead_done["state"], "done");
        assert_eq!(lead_done["result"]["transferred_subtasks"], 1);
        let alpha_b = Board::load(
            &s.db,
            &Store::query_project(&s.db, "alpha").unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(alpha_b.leader.as_deref(), Some("7002"));
        assert_eq!(
            alpha_b.orders[alpha_b.index(&sub_ready).unwrap()].owner,
            "7003"
        );
        assert_eq!(
            alpha_b.orders[alpha_b.index(&sub_submitted).unwrap()].owner,
            "7002"
        );

        // 4. `chat_person(action="leave")` (O27):
        //    - Active leader 7002 cannot leave active `alpha` (`transfer_leadership_first`).
        //    - Non-leader 7002 CAN leave `beta` while preserving `alpha` seat!
        open_turn(&s.db, "e2-leave-lead", "让赵工退出 alpha");
        let leave_lead = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-leave-lead",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "leave", "project": "alpha", "person": "赵工"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(leave_lead["state"], "unavailable");
        assert_eq!(leave_lead["reason"], "transfer_leadership_first");
        finish(
            &s.db,
            &json!({"request_id": "e2-leave-lead", "attempt": 1, "answer": "transfer first"}),
        )
        .unwrap();

        open_turn(&s.db, "e2-leave-beta", "让赵工退出 beta 工程");
        let leave_beta = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-leave-beta",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "leave", "project": "beta", "person": "赵工"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(leave_beta["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e2-leave-beta", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let leave_id = leave_beta["request"].as_str().unwrap().to_owned();
        assert_eq!(
            requests::get(&s.db, &leave_id).unwrap()["effect"]["impact"]["other_projects_count"],
            1
        );
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": leave_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let leave_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": leave_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(leave_done["state"], "done");
        let beta_b = Board::load(
            &s.db,
            &Store::query_project(&s.db, "beta").unwrap().unwrap(),
        )
        .unwrap();
        assert!(!beta_b.seats.contains_key("7002"));
        let alpha_b2 = Board::load(
            &s.db,
            &Store::query_project(&s.db, "alpha").unwrap().unwrap(),
        )
        .unwrap();
        assert!(alpha_b2.seats.contains_key("7002"));

        // 5. `O48`: `staffing_delegate` rejected without manager, then granted after manager appointed,
        //    inspected via `chat_lookup(view="delegations")`, and revoked via `staffing_delegate_stop`.
        open_turn(
            &s.db,
            "e2-del-nomgr",
            "给 alpha 设常设增员委托，候选人 Idle Pool",
        );
        let no_mgr = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-del-nomgr",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {"action": "staffing_delegate", "project": "alpha", "people": ["Idle Pool"], "roles": ["tester"]},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(no_mgr["state"], "unavailable");
        assert_eq!(no_mgr["reason"], "manager_not_authorized");
        finish(
            &s.db,
            &json!({"request_id": "e2-del-nomgr", "attempt": 1, "answer": "no mgr"}),
        )
        .unwrap();

        s.work_control(WorkCommand::Director {
            device: None,
            generated: None,
            request: json!({
                "action": "appoint",
                "agent": "7004",
                "epoch": 0,
                "level": 1,
                "projects": ["alpha"],
                "expires_ms": 4_102_444_800_000_i64
            }),
        })
        .unwrap();

        open_turn(
            &s.db,
            "e2-del-grant",
            "给 alpha 授予常设增员委托，候选 Idle Pool",
        );
        let del_grant = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-del-grant",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {
                    "action": "staffing_delegate",
                    "project": "alpha",
                    "people": ["Idle Pool"],
                    "roles": ["tester"]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(del_grant["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e2-del-grant", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let dg_id = del_grant["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": dg_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let dg_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": dg_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(dg_done["state"], "done");
        let sd_id = dg_done["result"]["delegation_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(sd_id.starts_with("SD-"));

        open_turn(&s.db, "e2-del-stop", "停止 alpha 的增员委托");
        let del_stop = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-del-stop",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {"action": "staffing_delegate_stop", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(del_stop["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e2-del-stop", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let ds_id = del_stop["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": ds_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let ds_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": ds_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(ds_done["state"], "done");
        assert_eq!(ds_done["result"]["delegation_state"], "revoked");
        assert_eq!(
            requests::plans::live_receipt_drift_by_id(&s.db, &dg_id).unwrap()["changed"],
            true
        );

        // 6. Resident stop (crash-safe `StopAgentChecked` keeps project assignment) vs
        //    dirty workspace fire guard vs `resident_kill` safety guards!
        open_turn(&s.db, "e2-res-stop", "停止 Res Alpha 的常驻进程");
        let stop_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-res-stop",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_stop", "person": "Res Alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(stop_plan["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e2-res-stop", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let stop_id = stop_plan["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": stop_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let stop_step1 = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": stop_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(stop_step1["person_job"]["action"], "resident_stop");
        let res_uid = stop_step1["person_job"]["expected_instance"]
            .as_str()
            .unwrap()
            .to_owned();
        s.execute_control(ControlCommand::StopAgentChecked {
            id: "7101".into(),
            expected_project: Some("resproj".into()),
            expected_instance: Some(res_uid.clone()),
            chat_request_id: Some(stop_id.clone()),
        })
        .unwrap();
        let stop_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": stop_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(stop_done["state"], "done");
        assert_eq!(stop_done["result"]["status"], "stopped");
        assert_eq!(stop_done["result"]["keeps_project_assignment"], true);
        let after_stop = Store::query_agent(&s.db, "7101").unwrap().unwrap();
        assert_eq!(after_stop.lifecycle_status, "stopped");
        assert_eq!(after_stop.project_name.as_deref(), Some("resproj"));

        // `resident_fire` without `force` blocks when `resident_fire_check` reports dirty Git workspace.
        open_turn(&s.db, "e2-res-fire-dirty", "解聘 Res Beta");
        let mut dirty_plat = platform.clone();
        dirty_plat["inspection"] = json!({
            "request": {"operation": "resident_fire_check", "agent_id": "7102", "project": "resproj"},
            "busy": false,
            "clean": false,
            "git_issue": "resident_workspace_dirty"
        });
        let dirty_fire = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-res-fire-dirty",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_fire", "person": "Res Beta"},
                "platform": dirty_plat
            }),
        )
        .unwrap();
        assert_eq!(dirty_fire["state"], "unavailable");
        assert_eq!(
            dirty_fire["reason"],
            "resident_workspace_dirty_requires_force"
        );
        finish(
            &s.db,
            &json!({"request_id": "e2-res-fire-dirty", "attempt": 1, "answer": "dirty"}),
        )
        .unwrap();

        // `resident_kill` blocks hired residents AND blocks unassigned people without `confirm_delete_history=true`.
        open_turn(&s.db, "e2-kill-hired", "销毁 Res Beta");
        let kill_hired = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-kill-hired",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_kill", "person": "Res Beta", "confirm_delete_history": true},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(kill_hired["state"], "unavailable");
        assert_eq!(kill_hired["reason"], "unassign_resident_before_kill");
        finish(
            &s.db,
            &json!({"request_id": "e2-kill-hired", "attempt": 1, "answer": "hired"}),
        )
        .unwrap();

        open_turn(&s.db, "e2-kill-unconf", "销毁 Idle Pool");
        let kill_unconf = requests::tool(
            &s.db,
            &json!({
                "request_id": "e2-kill-unconf",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_kill", "person": "Idle Pool"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(kill_unconf["state"], "unavailable");
        assert_eq!(kill_unconf["reason"], "confirm_delete_history_required");
        finish(
            &s.db,
            &json!({"request_id": "e2-kill-unconf", "attempt": 1, "answer": "confirm required"}),
        )
        .unwrap();
    }

    #[test]
    fn m68_e2_resident_hire_and_delegation_honor_global_and_pinned_defaults() {
        let mut s = store();
        let page = list(&s.db, &json!({})).unwrap();
        let to = page["peer"]["address"].clone();
        let fp = page["model"]["fingerprint"].clone();
        let actor = to["id"].clone();
        let platform = json!({
            "installed": ["pi"],
            "sources": [],
            "discovered": [],
            "resident_runtime": {}
        });
        let open_turn = |db: &Connection, tid: &str, text: &str| {
            begin(
                db,
                &json!({
                    "action": "personal.send",
                    "text": text,
                    "request_id": tid,
                    "to": to,
                    "fingerprint": fp
                }),
            )
            .unwrap();
            launch(db, tid).unwrap();
        };

        // Create profile rev 1 (`fixture/eng-v1`, `effort: low`), pin global default (`scope=""`) to rev 1,
        // then edit profile to rev 2 (`fixture/eng-v2`, `effort: high`).
        let v0 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": v0,
                "request_id": "def-c1",
                "profile_id": "pi-eng",
                "name": "Pi Eng",
                "harness": "pi",
                "model": "fixture/eng-v1",
                "effort": "low"
            }),
        )
        .unwrap();
        let v1 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "default.set",
                "version": v1,
                "request_id": "def-g1",
                "harness": "pi",
                "profile_id": "pi-eng",
                "revision": 1
            }),
        )
        .unwrap();
        let v2 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "edit",
                "version": v2,
                "request_id": "def-e2",
                "profile_id": "pi-eng",
                "revision": 1,
                "name": "Pi Eng",
                "harness": "pi",
                "model": "fixture/eng-v2",
                "effort": "high"
            }),
        )
        .unwrap();
        s.secretary(&json!({
            "action": "profile",
            "role": "manager",
            "profile": {"harness": "pi", "model": "fixture/eng-v2", "effort": "high", "profile_id": "pi-eng", "revision": 2},
            "version": 1
        }))
        .unwrap();

        for (id, nm) in [
            ("7301", "Res Worker"),
            ("7302", "Alpha Lead"),
            ("7303", "AlphaMgr"),
            ("7304", "Pool Worker"),
        ] {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: nm.into(),
                token_hash: sha256_hex(&format!("tok-{id}")),
                credentials_path: format!("/private/secret/creds-{id}.json"),
            })
            .unwrap();
        }
        for pname in ["resproj", "alpha"] {
            s.execute_control(ControlCommand::CreateProject {
                name: pname.into(),
                location: format!("/private/repo/{pname}"),
                hub_git_path: format!("/private/hub/{pname}.git"),
            })
            .unwrap();
        }

        // 1. `resident_hire` without explicit runtime recognizes empty-string global default
        //    AND resolves pinned revision 1 (`fixture/eng-v1`, `low`), NOT head revision 2!
        open_turn(&s.db, "def-hire-global", "聘用 Res Worker 进入 resproj");
        let hire_g = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-hire-global",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_hire", "person": "Res Worker", "project": "resproj"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(hire_g["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-hire-global", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let hg_req = requests::get(&s.db, hire_g["request"].as_str().unwrap()).unwrap();
        assert_eq!(hg_req["effect"]["resident"]["model"], "fixture/eng-v1");
        assert_eq!(hg_req["effect"]["resident"]["profile_revision"], 1);
        assert_eq!(hg_req["effect"]["resident"]["effort"], "low");
        let seat_from_pref: crate::store::work::Seat =
            serde_json::from_value(hg_req["effect"]["seat_preference"].clone()).unwrap();
        seat_from_pref.available(&s.db).unwrap();

        // 2. Setting a project-specific default (`revision: 2`) on `resproj` takes precedence over global default (`revision: 1`).
        let res_uid = knowledge::uid(&s.db, "resproj").unwrap();
        let v3 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "default.set",
                "version": v3,
                "request_id": "def-p2",
                "project": "resproj",
                "expected_instance": res_uid,
                "role": "member",
                "harness": "pi",
                "profile_id": "pi-eng",
                "revision": 2
            }),
        )
        .unwrap();
        open_turn(
            &s.db,
            "def-hire-proj",
            "按项目默认聘用 Res Worker 进入 resproj",
        );
        let hire_p = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-hire-proj",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_hire", "person": "Res Worker", "project": "resproj", "is_leader": false},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(hire_p["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-hire-proj", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let hp_req = requests::get(&s.db, hire_p["request"].as_str().unwrap()).unwrap();
        assert_eq!(hp_req["effect"]["resident"]["model"], "fixture/eng-v2");
        assert_eq!(hp_req["effect"]["resident"]["profile_revision"], 2);
        assert_eq!(hp_req["effect"]["resident"]["effort"], "high");

        // 3. `staffing_delegate` without `profile` also honors global default (`revision: 1`) first,
        //    and gives precedence to `alpha` project member default (`revision: 2`) when configured.
        let work_write = |st: &mut Store, proj: &str, mut r: Value| -> Value {
            let p = Store::query_project(&st.db, proj).unwrap().unwrap();
            r["version"] = json!(Board::load(&st.db, &p).unwrap().version);
            r["request_id"] = json!(mint_random_hex(8).unwrap());
            st.work_control(WorkCommand::User {
                project: proj.into(),
                request: r,
            })
            .unwrap()
            .value
        };
        work_write(&mut s, "alpha", json!({"action": "enable"}));
        work_write(
            &mut s,
            "alpha",
            json!({"action": "join", "agent": "7302", "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
        );
        work_write(
            &mut s,
            "alpha",
            json!({"action": "leader", "agent": "7302"}),
        );
        s.work_control(WorkCommand::Director {
            device: None,
            generated: None,
            request: json!({
                "action": "appoint",
                "agent": "7303",
                "epoch": 0,
                "level": 1,
                "projects": ["alpha"],
                "expires_ms": 4_102_444_800_000_i64
            }),
        })
        .unwrap();

        open_turn(&s.db, "def-del-global", "给 alpha 设默认增员委托");
        let del_g = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-del-global",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {"action": "staffing_delegate", "project": "alpha", "people": ["Pool Worker"]},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(del_g["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-del-global", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let dg_req = requests::get(&s.db, del_g["request"].as_str().unwrap()).unwrap();
        assert_eq!(
            dg_req["effect"]["delegation_plan"]["pool"][0]["revision"],
            1
        );

        let alpha_uid = knowledge::uid(&s.db, "alpha").unwrap();
        let v4 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "default.set",
                "version": v4,
                "request_id": "def-alpha-p2",
                "project": "alpha",
                "expected_instance": alpha_uid,
                "role": "member",
                "harness": "pi",
                "profile_id": "pi-eng",
                "revision": 2
            }),
        )
        .unwrap();
        open_turn(&s.db, "def-del-proj", "按项目默认给 alpha 设增员委托");
        let del_p = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-del-proj",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_assignment",
                "args": {"action": "staffing_delegate", "project": "alpha", "people": ["Pool Worker"]},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(del_p["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-del-proj", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let dp_req = requests::get(&s.db, del_p["request"].as_str().unwrap()).unwrap();
        assert_eq!(
            dp_req["effect"]["delegation_plan"]["pool"][0]["revision"],
            2
        );

        // 4. Leaderless enabled board (`nolead`): `rename` & `leave` decode leader comparison cleanly (`coalesce(..., 0)`).
        s.execute_control(ControlCommand::CreateProject {
            name: "nolead".into(),
            location: "/private/repo/nolead".into(),
            hub_git_path: "/private/hub/nolead.git".into(),
        })
        .unwrap();
        work_write(&mut s, "nolead", json!({"action": "enable"}));
        work_write(
            &mut s,
            "nolead",
            json!({"action": "join", "agent": "7304", "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
        );
        open_turn(&s.db, "def-nolead-leave", "让 Pool Worker 退出 nolead");
        let nl_lv = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-nolead-leave",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "leave", "project": "nolead", "person": "Pool Worker"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(nl_lv["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-nolead-leave", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let nl_id = nl_lv["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": nl_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let nl_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": nl_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(nl_done["state"], "done");

        // 5. `resident_hire` crash recovery (`person_hire_db`) + subagent-only `resident_switch`
        //    preserving pinned rev 1 binding + `sub_model` receipt drift!
        let hg_id = hire_g["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": hg_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let hg_step1 = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": hg_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(hg_step1["person_job"]["action"], "resident_hire");
        // Simulate crash AFTER `HireAgentChecked` committed `person_hire_db` and agent reached `idle`, BEFORE `person_done`:
        s.execute_control(ControlCommand::HireAgentChecked(Box::new(
            crate::store::HireAgentCheckedArgs {
                agent_id: "7301".into(),
                project_name: "resproj".into(),
                harness: "pi".into(),
                is_leader: true,
                role: "leader".into(),
                model: Some("fixture/eng-v1".into()),
                sub_model: None,
                seat_preference: Some(hg_req["effect"]["seat_preference"].clone()),
                workspace_path: "/private/ws/resproj/7301".into(),
                branch_name: "mpa/agent-7301".into(),
                expected_instance: Some(res_uid.clone()),
                expected_status: Some("active".into()),
                expected_members_count: Some(0),
                chat_request_id: Some(hg_id.clone()),
            },
        )))
        .unwrap();
        s.execute_control(ControlCommand::UpdateAgentRuntime {
            id: "7301".into(),
            lifecycle_status: Some("idle".into()),
            pid: None,
            host_session_id: None,
            last_error: None,
        })
        .unwrap();
        // Recovery `perform` (without `person_done`) reconciles cleanly without `agent_already_hired`!
        let hg_recovered = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": hg_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(hg_recovered["state"], "done");
        assert_eq!(hg_recovered["result"]["model"], "fixture/eng-v1");

        // Subagent-only `resident_switch` on `7301` (pinned to `pi-eng` rev 1 while head is rev 2)
        // preserves `profile_revision: 1`!
        open_turn(
            &s.db,
            "def-sub-sw",
            "把 Res Worker 子模型切成 fixture/sub-x",
        );
        let sub_sw = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-sub-sw",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_switch", "person": "Res Worker", "sub_model": "fixture/sub-x"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(sub_sw["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-sub-sw", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let sw_req = requests::get(&s.db, sub_sw["request"].as_str().unwrap()).unwrap();
        assert_eq!(sw_req["effect"]["new_runtime"]["profile_id"], "pi-eng");
        assert_eq!(sw_req["effect"]["new_runtime"]["revision"], 1);
        assert_eq!(sw_req["effect"]["new_runtime"]["model"], "fixture/eng-v1");

        // Mutating `7301`'s `sub_model` marks `hg_id` receipt (`sub_model: null`) drifted!
        s.execute_control(ControlCommand::SwitchAgent {
            agent_id: "7301".into(),
            harness: None,
            model: None,
            sub_model: Some(Some("fixture/sub-y".into())),
        })
        .unwrap();
        assert_eq!(
            requests::plans::live_receipt_drift_by_id(&s.db, &hg_id).unwrap()["changed"],
            true
        );

        // 6. Two-phase `resident_kill` recovery (`person_kill_db` without `person` returns `person_job`
        //    and `KillAgentChecked` replay succeeds idempotently instead of `agent_not_found`).
        open_turn(&s.db, "def-kill-rec", "销毁 Pool Worker");
        let kr_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-kill-rec",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {"action": "resident_kill", "person": "Pool Worker", "confirm_delete_history": true},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(kr_plan["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-kill-rec", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let kr_id = kr_plan["request"].as_str().unwrap().to_owned();
        let kr_req = requests::get(&s.db, &kr_id).unwrap();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": kr_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        let _ = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": kr_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        s.execute_control(ControlCommand::KillAgentChecked {
            id: "7304".into(),
            confirm_id: "7304".into(),
            expected_identity: kr_req["effect"]["person"]["identity"]
                .as_str()
                .map(str::to_owned),
            expected_revision: kr_req["effect"]["person_revision"].as_i64(),
            chat_request_id: Some(kr_id.clone()),
        })
        .unwrap();
        // Before `person` step is recorded, `perform` MUST NOT claim done — it returns `person_job` for cleanup retry!
        let kr_retry = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": kr_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(kr_retry["person_job"]["action"], "resident_kill");
        // And replaying `KillAgentChecked` succeeds idempotently with saved `credentials_path`!
        let kr_replay = s
            .execute_control(ControlCommand::KillAgentChecked {
                id: "7304".into(),
                confirm_id: "7304".into(),
                expected_identity: kr_req["effect"]["person"]["identity"]
                    .as_str()
                    .map(str::to_owned),
                expected_revision: kr_req["effect"]["person_revision"].as_i64(),
                chat_request_id: Some(kr_id.clone()),
            })
            .unwrap()
            .value;
        assert_eq!(kr_replay["killed"], true);
        assert_eq!(
            kr_replay["credentials_path"],
            "/private/secret/creds-7304.json"
        );

        // 7. Explicit `account: "host login"` never falls through to an account-backed default,
        //    and explicit `account` + incompatible `effort` rejects instead of silently dropping effort.
        s.execute_control(ControlCommand::SpawnAgent {
            id: "7305".into(),
            name: "Host Login Worker".into(),
            token_hash: sha256_hex("tok-7305"),
            credentials_path: "/private/secret/creds-7305.json".into(),
        })
        .unwrap();
        let src_acc =
            json!({"kind": "pi", "source_id": "33333333333333333333333333333333", "revision": 1});
        s.db.execute(
            "INSERT INTO model_profiles(id, revision, body) VALUES (?1, 1, ?2)",
            params![
                "pi-acc",
                json!({
                    "profile_id": "pi-acc",
                    "revision": 1,
                    "name": "Pi Account Low",
                    "harness": "pi",
                    "model": "fixture/acc-m1",
                    "effort": "low",
                    "source_ref": src_acc,
                    "disabled": false,
                    "deleted": false
                })
                .to_string()
            ],
        )
        .unwrap();
        s.db.execute(
            "INSERT OR REPLACE INTO model_defaults(scope, role, harness, profile_id, revision)
             VALUES (?1, 'member', 'pi', 'pi-acc', 1)",
            [&res_uid],
        )
        .unwrap();
        let mut plat_acc = platform.clone();
        plat_acc["sources"] = json!([
            {"harness": "pi", "alias": "team-acc", "available": true, "source_ref": src_acc}
        ]);

        // 7a. `account: "host login"` resolves host login directly (never `pi-acc` / `team-acc`)!
        open_turn(
            &s.db,
            "def-host-login",
            "按本机登录聘用 Host Login Worker 进入 resproj",
        );
        let hl_hire = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-host-login",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {
                    "action": "resident_hire",
                    "person": "Host Login Worker",
                    "project": "resproj",
                    "is_leader": false,
                    "account": "host login"
                },
                "platform": plat_acc
            }),
        )
        .unwrap();
        assert_eq!(hl_hire["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-host-login", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let hl_req = requests::get(&s.db, hl_hire["request"].as_str().unwrap()).unwrap();
        assert_eq!(hl_req["effect"]["resident"]["account"], "host login");
        assert!(hl_req["effect"]["resident"]["profile_id"].is_null());
        assert!(hl_req["effect"]["seat_preference"].is_object());
        assert!(hl_req["effect"]["seat_preference"]["source_ref"].is_null());

        // 7b. `account: "team-acc"` + `effort: "high"` (mismatch against `pi-acc`'s `effort: "low"`)
        //     blocks with `profile_override_requires_profile_edit`, while `effort: "low"` succeeds!
        open_turn(
            &s.db,
            "def-acc-eff-bad",
            "按 team-acc 高强度聘用 Host Login Worker",
        );
        let bad_eff = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-acc-eff-bad",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {
                    "action": "resident_hire",
                    "person": "Host Login Worker",
                    "project": "resproj",
                    "is_leader": false,
                    "account": "team-acc",
                    "effort": "high"
                },
                "platform": plat_acc
            }),
        )
        .unwrap();
        assert_eq!(bad_eff["state"], "unavailable");
        assert_eq!(bad_eff["reason"], "profile_override_requires_profile_edit");
        finish(
            &s.db,
            &json!({"request_id": "def-acc-eff-bad", "attempt": 1, "answer": "mismatch"}),
        )
        .unwrap();

        open_turn(
            &s.db,
            "def-acc-eff-ok",
            "按 team-acc 低强度聘用 Host Login Worker",
        );
        let ok_eff = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-acc-eff-ok",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {
                    "action": "resident_hire",
                    "person": "Host Login Worker",
                    "project": "resproj",
                    "is_leader": false,
                    "account": "team-acc",
                    "effort": "low"
                },
                "platform": plat_acc
            }),
        )
        .unwrap();
        assert_eq!(ok_eff["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-acc-eff-ok", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let ok_req = requests::get(&s.db, ok_eff["request"].as_str().unwrap()).unwrap();
        assert_eq!(ok_req["effect"]["resident"]["account"], "team-acc");
        assert_eq!(ok_req["effect"]["resident"]["effort"], "low");
        assert_eq!(ok_req["effect"]["resident"]["profile_id"], "pi-acc");

        // 8. `resident_switch` with `profile` + mismatched `effort`/`model`/`account` blocks explicitly
        //    instead of silently discarding the requested override, while matching overrides succeed!
        open_turn(
            &s.db,
            "def-sw-prof-bad",
            "把 Res Worker 切到 pi-eng 但要求低强度",
        );
        let sw_prof_bad = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-sw-prof-bad",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {
                    "action": "resident_switch",
                    "person": "Res Worker",
                    "profile": "pi-eng",
                    "effort": "low"
                },
                "platform": plat_acc
            }),
        )
        .unwrap();
        assert_eq!(sw_prof_bad["state"], "unavailable");
        assert_eq!(
            sw_prof_bad["reason"],
            "profile_override_requires_profile_edit"
        );
        finish(
            &s.db,
            &json!({"request_id": "def-sw-prof-bad", "attempt": 1, "answer": "mismatch"}),
        )
        .unwrap();

        open_turn(&s.db, "def-sw-prof-ok", "把 Res Worker 切到 pi-eng 高强度");
        let sw_prof_ok = requests::tool(
            &s.db,
            &json!({
                "request_id": "def-sw-prof-ok",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_person",
                "args": {
                    "action": "resident_switch",
                    "person": "Res Worker",
                    "profile": "pi-eng",
                    "effort": "high"
                },
                "platform": plat_acc
            }),
        )
        .unwrap();
        assert_eq!(sw_prof_ok["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "def-sw-prof-ok", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
    }

    #[test]
    fn m68_e3_group_plans_duplicate_names_appointments_and_drift() {
        let mut s = store();
        let page = list(&s.db, &json!({})).unwrap();
        let to = page["peer"]["address"].clone();
        let fp = page["model"]["fingerprint"].clone();
        let actor = to["id"].clone();
        let platform = json!({
            "installed": ["pi"],
            "sources": [],
            "discovered": [],
            "resident_runtime": {}
        });
        let open_turn = |db: &Connection, tid: &str, text: &str| {
            reviewed_begin(
                db,
                &json!({
                    "action": "personal.send",
                    "text": text,
                    "request_id": tid,
                    "to": to,
                    "fingerprint": fp
                }),
            )
            .unwrap();
            launch(db, tid).unwrap();
        };

        let v0 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": v0,
                "request_id": "e3-prof",
                "profile_id": "pi-eng",
                "name": "Pi Eng",
                "harness": "pi",
                "model": "fixture/eng"
            }),
        )
        .unwrap();

        for (id, nm) in [
            ("7401", "Lead Lin"),
            ("7402", "Dev Zhou"),
            ("7403", "Dev Chen"),
            ("7404", "Outside Wu"),
            ("7405", "Staff Sun"),
        ] {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: nm.into(),
                token_hash: sha256_hex(&format!("tok-{id}")),
                credentials_path: format!("/private/secret/creds-{id}.json"),
            })
            .unwrap();
        }
        s.execute_control(ControlCommand::CreateProject {
            name: "alpha".into(),
            location: "/private/repo/alpha".into(),
            hub_git_path: "/private/hub/alpha.git".into(),
        })
        .unwrap();
        let work_write = |st: &mut Store, proj: &str, mut r: Value| -> Value {
            let p = Store::query_project(&st.db, proj).unwrap().unwrap();
            r["version"] = json!(Board::load(&st.db, &p).unwrap().version);
            r["request_id"] = json!(mint_random_hex(8).unwrap());
            st.work_control(WorkCommand::User {
                project: proj.into(),
                request: r,
            })
            .unwrap()
            .value
        };
        work_write(&mut s, "alpha", json!({"action": "enable"}));
        for id in ["7401", "7402", "7403"] {
            work_write(
                &mut s,
                "alpha",
                json!({"action": "join", "agent": id, "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
            );
        }
        work_write(
            &mut s,
            "alpha",
            json!({"action": "leader", "agent": "7401"}),
        );
        let ord1 = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "outcome": "Gateway Parser", "scope": "src", "acceptance": "tests"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let approve_and_perform = |st: &mut Store, turn_id: &str, req_id: &str| -> Value {
            finish(
                &st.db,
                &json!({"request_id": turn_id, "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                &st.db,
                &json!({"action": "personal.decide", "id": req_id, "revision": 1, "decision": "approve"}),
            )
            .unwrap();
            let tx = st.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": req_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };

        // 1. Negative checks on `create`: non-member contact & non-seated person!
        open_turn(
            &s.db,
            "e3-bad-contact",
            "建组 Backend，成员 Dev Zhou，联络人 Dev Chen",
        );
        let bad_c = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-bad-contact",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "create",
                    "project": "alpha",
                    "name": "Backend",
                    "members": ["Dev Zhou"],
                    "contact": "Dev Chen"
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(bad_c["state"], "unavailable");
        assert_eq!(bad_c["reason"], "group_contact_must_be_a_member");
        finish(
            &s.db,
            &json!({"request_id": "e3-bad-contact", "attempt": 1, "answer": "bad contact"}),
        )
        .unwrap();

        open_turn(&s.db, "e3-outside", "建组 Backend，成员 Outside Wu");
        let out_p = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-outside",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "create",
                    "project": "alpha",
                    "name": "Backend",
                    "members": ["Outside Wu"]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(out_p["state"], "unavailable");
        assert_eq!(out_p["reason"], "person_not_in_project");
        finish(
            &s.db,
            &json!({"request_id": "e3-outside", "attempt": 1, "answer": "not seated"}),
        )
        .unwrap();

        // 2. Create TWO groups sharing the name `"Review"` (`g1_id` and `g2_id`) to test duplicate-name disambiguation!
        open_turn(
            &s.db,
            "e3-c1",
            "在 alpha 新建小组 Review，成员 Lead Lin 和 Dev Zhou，联络人 Dev Zhou",
        );
        let c1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-c1",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "create",
                    "project": "alpha",
                    "name": "Review",
                    "members": ["Lead Lin", "Dev Zhou"],
                    "contact": "Dev Zhou"
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(c1["state"], "waiting");
        let c1_req_id = c1["request"].as_str().unwrap().to_owned();
        let c1_done = approve_and_perform(&mut s, "e3-c1", &c1_req_id);
        assert_eq!(c1_done["state"], "done");
        let g1_id = c1_done["result"]["group_id"].as_str().unwrap().to_owned();
        assert!(g1_id.starts_with("G-"));
        assert_eq!(
            requests::plans::live_receipt_drift_by_id(&s.db, &c1_req_id).unwrap()["changed"],
            false
        );

        open_turn(
            &s.db,
            "e3-c2",
            "在 alpha 再建一个小组也叫 Review，成员 Dev Chen",
        );
        let c2 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-c2",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "create",
                    "project": "alpha",
                    "name": "Review",
                    "members": ["Dev Chen"]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(c2["state"], "waiting");
        let c2_req_id = c2["request"].as_str().unwrap().to_owned();
        let c2_done = approve_and_perform(&mut s, "e3-c2", &c2_req_id);
        assert_eq!(c2_done["state"], "done");
        let g2_id = c2_done["result"]["group_id"].as_str().unwrap().to_owned();
        assert_ne!(g1_id, g2_id);

        // Creating `g2_id` advanced `group_version`, so `c1_req_id` receipt reports `group_version_advanced`!
        assert_eq!(
            requests::plans::live_receipt_drift_by_id(&s.db, &c1_req_id).unwrap()["changed"],
            true
        );

        // 3. Duplicate-name disambiguation in `chat_group`, `chat_staffing`, and `chat_lookup(view="groups", group="Review")`!
        open_turn(&s.db, "e3-ambig-ren", "把 Review 组改名为 Review Core");
        let amb_ren = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-ambig-ren",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {"action": "rename", "project": "alpha", "group": "Review", "name": "Review Core"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(amb_ren["state"], "waiting");
        let amb_q = requests::get(&s.db, amb_ren["request"].as_str().unwrap()).unwrap();
        assert_eq!(amb_q["kind"], "question");
        assert!(amb_q["choices"].to_string().contains(&g1_id));
        assert!(amb_q["choices"].to_string().contains(&g2_id));
        finish(
            &s.db,
            &json!({"request_id": "e3-ambig-ren", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        open_turn(
            &s.db,
            "e3-ambig-staff",
            "把 Staff Sun 调进 alpha 的 Review 组",
        );
        let amb_st = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-ambig-staff",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_staffing",
                "args": {"mode": "transfer", "project": "alpha", "people": ["Staff Sun"], "group": "Review"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(amb_st["state"], "waiting");
        let amb_st_q = requests::get(&s.db, amb_st["request"].as_str().unwrap()).unwrap();
        assert_eq!(amb_st_q["kind"], "question");
        assert!(amb_st_q["choices"].to_string().contains(&g1_id));
        finish(
            &s.db,
            &json!({"request_id": "e3-ambig-staff", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        // Grant session read permission on `groups` for `alpha`, then verify `group="Review"` returns `ambiguous_group`
        // while `group=g1_id` returns exact `groups.detail`!
        open_turn(&s.db, "e3-g-read", "查看 alpha 的 Review 组详情");
        let gr_wait = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-g-read",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "groups", "project": "alpha", "group": "Review"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(gr_wait["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e3-g-read", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let gr_ans = requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": gr_wait["request"], "revision": 1, "decision": "session"}),
        )
        .unwrap();
        assert_eq!(gr_ans["resume"]["continuation"]["found"], false);
        assert_eq!(
            gr_ans["resume"]["continuation"]["reason"],
            "ambiguous_group"
        );
        assert_eq!(
            gr_ans["resume"]["continuation"]["candidates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        launch(&s.db, "e3-g-read").unwrap();
        let gr_exact = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-g-read",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_lookup",
                "args": {"view": "groups", "project": "alpha", "group": g1_id},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(gr_exact["found"], true);
        assert_eq!(gr_exact["group"]["contact"], "7402");
        finish(
            &s.db,
            &json!({"request_id": "e3-g-read", "attempt": 2, "answer": "found g1"}),
        )
        .unwrap();

        // 4. `rename` by exact `g1_id`, `move` Dev Zhou (who is `g1_id`'s contact!) from `g1_id` -> `g2_id`,
        //    `members` incremental update on `g1_id`, `assign` order `ord1` to `g1_id` + collaborator `g2_id`
        //    (blocking duplicate collaborator), and `archive` `g2_id`!
        open_turn(&s.db, "e3-ren1", "把第一个 Review 组改名为 Core Engine");
        let ren1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-ren1",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {"action": "rename", "project": "alpha", "group": g1_id, "name": "Core Engine"},
                "platform": platform
            }),
        )
        .unwrap();
        let ren1_done = approve_and_perform(&mut s, "e3-ren1", ren1["request"].as_str().unwrap());
        assert_eq!(ren1_done["state"], "done");
        assert_eq!(ren1_done["result"]["group_name"], "Core Engine");

        open_turn(
            &s.db,
            "e3-move1",
            "把 Dev Zhou 从 Core Engine 调到 Review 组",
        );
        let mv1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-move1",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "move",
                    "project": "alpha",
                    "from_group": g1_id,
                    "group": g2_id,
                    "member": "Dev Zhou"
                },
                "platform": platform
            }),
        )
        .unwrap();
        let mv1_req = requests::get(&s.db, mv1["request"].as_str().unwrap()).unwrap();
        assert_eq!(
            mv1_req["effect"]["contact_summary"]["source_contact_cleared"],
            true
        );
        let mv1_done = approve_and_perform(&mut s, "e3-move1", mv1["request"].as_str().unwrap());
        assert_eq!(mv1_done["state"], "done");

        // Duplicate group in `assign` (`collaborators` containing primary group) is blocked!
        open_turn(
            &s.db,
            "e3-dup-assign",
            "把工单归给 Core Engine 并把 Core Engine 也列为协作组",
        );
        let dup_asg = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-dup-assign",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "assign",
                    "project": "alpha",
                    "order": ord1,
                    "group": g1_id,
                    "collaborators": [g1_id]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(dup_asg["state"], "unavailable");
        assert_eq!(dup_asg["reason"], "duplicate_order_group");
        finish(
            &s.db,
            &json!({"request_id": "e3-dup-assign", "attempt": 1, "answer": "dup"}),
        )
        .unwrap();

        open_turn(
            &s.db,
            "e3-assign1",
            "把 Gateway Parser 归给 Core Engine，协作组 Review",
        );
        let asg1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-assign1",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "assign",
                    "project": "alpha",
                    "order": "Gateway Parser",
                    "group": "Core Engine",
                    "collaborators": [g2_id]
                },
                "platform": platform
            }),
        )
        .unwrap();
        let asg1_done =
            approve_and_perform(&mut s, "e3-assign1", asg1["request"].as_str().unwrap());
        assert_eq!(asg1_done["state"], "done");
        assert_eq!(asg1_done["result"]["order_id"], ord1);

        // Seat appointment drift: propose `members` adding Dev Zhou back to `Core Engine`,
        // then make Dev Zhou leave & rejoin `alpha` externally (new appointment token!) -> `perform` replaces with v2!
        open_turn(
            &s.db,
            "e3-mem-drift",
            "把 Dev Zhou 加回 Core Engine 并设为联络人",
        );
        let mem1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-mem-drift",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "members",
                    "project": "alpha",
                    "group": "Core Engine",
                    "add_members": ["Dev Zhou"],
                    "contact": "Dev Zhou"
                },
                "platform": platform
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "e3-mem-drift", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let mem1_id = mem1["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": mem1_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        work_write(&mut s, "alpha", json!({"action": "leave", "agent": "7402"}));
        work_write(
            &mut s,
            "alpha",
            json!({"action": "join", "agent": "7402", "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
        );
        let mem_replaced = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": mem1_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(mem_replaced["state"], "replaced");
        let mem2_id = mem_replaced["replacement"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": mem2_id, "revision": 2, "decision": "approve"}),
        )
        .unwrap();
        let mem2_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": mem2_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(mem2_done["state"], "done");
        assert_eq!(mem2_done["result"]["contact"], "7402");

        // Archive `g2_id` and verify archiving an already-archived group returns `inactive_group`!
        open_turn(&s.db, "e3-arch", "归档 Review 小组");
        let arch1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-arch",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {"action": "archive", "project": "alpha", "group": g2_id},
                "platform": platform
            }),
        )
        .unwrap();
        let arch1_done = approve_and_perform(&mut s, "e3-arch", arch1["request"].as_str().unwrap());
        assert_eq!(arch1_done["state"], "done");

        open_turn(&s.db, "e3-arch-again", "再次归档 Review 小组");
        let arch2 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-arch-again",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {"action": "archive", "project": "alpha", "group": g2_id},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(arch2["state"], "unavailable");
        assert_eq!(arch2["reason"], "inactive_group");
        finish(
            &s.db,
            &json!({"request_id": "e3-arch-again", "attempt": 1, "answer": "archived"}),
        )
        .unwrap();

        // 5. Group-detail order pagination (>48 owned & 80 collaborating orders):
        //    create a collaborator host group `g3_id`, assign 59 extra owned orders to `g1_id`
        //    (total 60 owned) and 80 orders to `g3_id` with `g1_id` as collaborator (total 80 collaborating),
        //    then drain `chat_lookup(view="groups", project="alpha", group=g1_id, cursor=...)` across all pages!
        let alpha_uid = knowledge::uid(&s.db, "alpha").unwrap();
        let g3_prev = groups::query(
            &s.db,
            &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
        )
        .unwrap();
        let g3_plan =
            json!({"kind": "create", "name": "Host Squad", "members": [], "contact": Value::Null});
        let g3_rev = groups::preview(
            &s.db,
            &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": g3_prev["version"], "plan": g3_plan}),
        )
        .unwrap()["review_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let g3_id = {
            let tx = s.db.transaction().unwrap();
            let out = groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": g3_prev["version"],
                    "plan": g3_plan,
                    "review_id": g3_rev,
                    "request_id": "e3-seed-g3"
                }),
            )
            .unwrap();
            tx.commit().unwrap();
            out.value["group_id"].as_str().unwrap().to_owned()
        };

        let mut expected_owned = BTreeSet::from([ord1.clone()]);
        for idx in 1..60 {
            let oid = work_write(
                &mut s,
                "alpha",
                json!({
                    "action": "create",
                    "outcome": format!("Owned Order {idx:02}"),
                    "scope": "src/core",
                    "acceptance": "pass"
                }),
            )["id"]
                .as_str()
                .unwrap()
                .to_owned();
            expected_owned.insert(oid.clone());
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan =
                json!({"kind": "assign", "group_id": g1_id, "order_id": oid, "collaborators": []});
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": format!("e3-own-{idx}")
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }

        let mut expected_collab = BTreeSet::new();
        for idx in 0..80 {
            let oid = work_write(
                &mut s,
                "alpha",
                json!({
                    "action": "create",
                    "outcome": format!("Collab Order {idx:02}"),
                    "scope": "src/collab",
                    "acceptance": "pass"
                }),
            )["id"]
                .as_str()
                .unwrap()
                .to_owned();
            expected_collab.insert(oid.clone());
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({"kind": "assign", "group_id": g3_id, "order_id": oid, "collaborators": [g1_id]});
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": format!("e3-col-{idx}")
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }

        open_turn(
            &s.db,
            "e3-detail-pages",
            "分页读取 Core Engine 组全部主责与协作工单",
        );
        let mut seen_owned = Vec::new();
        let mut seen_collab = Vec::new();
        let mut cur: Option<Value> = None;
        let mut saved_first_cursor: Option<Value> = None;
        let mut pages_read = 0usize;
        loop {
            let mut args = json!({"view": "groups", "project": "alpha", "group": g1_id});
            if let Some(c) = &cur {
                args["cursor"] = c.clone();
            }
            let pg = requests::tool(
                &s.db,
                &json!({
                    "request_id": "e3-detail-pages",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_lookup",
                    "args": args,
                    "platform": platform
                }),
            )
            .unwrap();
            pages_read += 1;
            assert_eq!(pg["found"], true);
            assert_eq!(pg["orders_total"], 60);
            assert_eq!(pg["collaborating_total"], 80);
            assert_eq!(pg["total"], 140);
            if pages_read == 1 {
                assert_eq!(pg["truncated"], true);
                assert_eq!(pg["orders_truncated"], true);
                assert_eq!(pg["collaborating_truncated"], true);
                saved_first_cursor = pg.get("cursor").cloned();
            }
            for o in pg["orders"].as_array().unwrap() {
                seen_owned.push(o["order_id"].as_str().unwrap().to_owned());
            }
            for o in pg["collaborating"].as_array().unwrap() {
                seen_collab.push(o["order_id"].as_str().unwrap().to_owned());
            }
            if pg["cursor"].is_object() {
                cur = Some(pg["cursor"].clone());
            } else {
                assert_eq!(pg["truncated"], false);
                assert_eq!(pg["orders_truncated"], false);
                assert_eq!(pg["collaborating_truncated"], false);
                break;
            }
        }
        assert!(pages_read >= 5);
        assert_eq!(seen_owned.len(), 60);
        assert_eq!(seen_collab.len(), 80);
        assert_eq!(
            seen_owned.into_iter().collect::<BTreeSet<_>>(),
            expected_owned
        );
        assert_eq!(
            seen_collab.into_iter().collect::<BTreeSet<_>>(),
            expected_collab
        );

        // Mutating an order invalidates the saved group-detail cursor (`chat_page_changed`)!
        work_write(&mut s, "alpha", json!({"action": "hold", "id": ord1}));
        let stale_err = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-detail-pages",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {
                    "view": "groups",
                    "project": "alpha",
                    "group": g1_id,
                    "cursor": saved_first_cursor.unwrap()
                },
                "platform": platform
            }),
        )
        .unwrap_err();
        assert_eq!(stale_err.code(), "chat_page_changed");
        finish(
            &s.db,
            &json!({"request_id": "e3-detail-pages", "attempt": 1, "answer": "all 140 paged"}),
        )
        .unwrap();

        // 6. Regression for Copilot review findings:
        //    (a) Exact order title referencing another order ID (`"Follow up <ord1>"`) selects that exact order
        //        rather than `<ord1>`, and >24 matching orders paginate via `clarify` instead of truncating at 24.
        //    (b) Approval revalidation pins target `group_id` even if the group is renamed and another group takes its old name.
        //    (c) Valid path-like group name `"/core"` does not trigger false-positive `group_name_changed` on immediate receipt recheck.
        let follow_ord = work_write(
            &mut s,
            "alpha",
            json!({
                "action": "create",
                "outcome": format!("Follow up {ord1}"),
                "scope": "src/follow",
                "acceptance": "pass"
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        open_turn(&s.db, "e3-exact-title", "把 Follow up 工单归给 Host Squad");
        let ex_asg = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-exact-title",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "assign",
                    "project": "alpha",
                    "order": format!("Follow up {ord1}"),
                    "group": "Host Squad"
                },
                "platform": platform
            }),
        )
        .unwrap();
        let ex_req = requests::get(&s.db, ex_asg["request"].as_str().unwrap()).unwrap();
        assert_eq!(ex_req["effect"]["work_order"]["id"], follow_ord);
        finish(
            &s.db,
            &json!({"request_id": "e3-exact-title", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        // >24 substring matches ("Collab Order" matches 80 orders!) -> paginated clarification card with >24 total candidates!
        open_turn(&s.db, "e3-many-orders", "把 Collab Order 归给 Core Engine");
        let many_ord = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-many-orders",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "assign",
                    "project": "alpha",
                    "order": "Collab Order",
                    "group": "Core Engine"
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(many_ord["state"], "waiting");
        let many_q = requests::get(&s.db, many_ord["request"].as_str().unwrap()).unwrap();
        assert_eq!(many_q["kind"], "question");
        assert_eq!(many_q["paged_total"], 80);
        finish(
            &s.db,
            &json!({"request_id": "e3-many-orders", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        // Pinned group_id across external rename swap + `/core` receipt recheck:
        open_turn(&s.db, "e3-pin-swap", "把 Host Squad 加进 Lead Lin");
        let pin1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-pin-swap",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "members",
                    "project": "alpha",
                    "group": "Host Squad",
                    "add_members": ["Lead Lin"]
                },
                "platform": platform
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "e3-pin-swap", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let pin1_id = pin1["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": pin1_id, "revision": 1, "decision": "approve"}),
        )
        .unwrap();
        // Externally rename `g3_id` ("Host Squad") -> "/core", and rename `g1_id` ("Core Engine") -> "Host Squad"!
        for (target_gid, new_nm, rkey) in [
            (g3_id.as_str(), "/core", "e3-ext-ren-g3"),
            (g1_id.as_str(), "Host Squad", "e3-ext-ren-g1"),
        ] {
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({"kind": "rename", "group_id": target_gid, "name": new_nm});
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": rkey
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let pin_replaced = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": pin1_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(pin_replaced["state"], "replaced");
        let pin2_id = pin_replaced["replacement"].as_str().unwrap().to_owned();
        let pin2_req = requests::get(&s.db, &pin2_id).unwrap();
        // MUST still target `g3_id` (now named `/core`), NEVER `g1_id` ("Host Squad")!
        assert_eq!(pin2_req["effect"]["group"]["group_id"], g3_id);
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": pin2_id, "revision": 2, "decision": "approve"}),
        )
        .unwrap();
        let pin2_done = {
            let tx = s.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": pin2_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };
        assert_eq!(pin2_done["state"], "done");
        assert_eq!(pin2_done["result"]["group_id"], g3_id);

        // Immediate receipt recheck on `/core` must report `changed == false` (no false `group_name_changed`)!
        open_turn(&s.db, "e3-slash-recheck", "核对刚才 /core 组的回执");
        let slash_st = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-slash-recheck",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_follow",
                "args": {"action": "status", "request": pin2_id},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(slash_st["live_status"]["changed"], false);
        finish(
            &s.db,
            &json!({"request_id": "e3-slash-recheck", "attempt": 1, "answer": "clean"}),
        )
        .unwrap();

        // 7. Regression for follow-up Codex review findings:
        //    (a) Editing a pending `chat_group` plan to replace `members` / `contact` / `group` resolves the
        //        revised arguments rather than reusing old pinned identities/IDs from the superseded card.
        //    (b) `chat_lookup(view="groups", group=...)` on a group with 64 members across 32 overlapping
        //        groups + 140 orders stays strictly under the 24 KiB `tool_result_too_large` limit and
        //        paginates `members`, `orders`, and `collaborating` cleanly via `cursor`.
        open_turn(&s.db, "e3-edit-members", "新建 EditSquad 组，成员 Dev Zhou");
        let ed1 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-edit-members",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "create",
                    "project": "alpha",
                    "name": "EditSquad",
                    "members": ["Dev Zhou"],
                    "contact": "Dev Zhou"
                },
                "platform": platform
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "e3-edit-members", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let ed1_id = ed1["request"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({
                "action": "personal.decide",
                "id": ed1_id,
                "revision": 1,
                "decision": "edit",
                "text": "成员和联络人改成 Dev Chen"
            }),
        )
        .unwrap();
        launch(&s.db, "e3-edit-members").unwrap();
        let ed2 = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-edit-members",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_group",
                "args": {
                    "action": "create",
                    "project": "alpha",
                    "name": "EditSquad",
                    "members": ["Dev Chen"],
                    "contact": "Dev Chen"
                },
                "platform": platform
            }),
        )
        .unwrap();
        let ed2_req = requests::get(&s.db, ed2["request"].as_str().unwrap()).unwrap();
        assert_eq!(ed2_req["revision"], 2);
        assert_eq!(ed2_req["effect"]["raw_plan"]["contact"], "7403");
        assert_eq!(
            ed2_req["effect"]["raw_plan"]["members"][0]["agent_id"],
            "7403"
        );
        finish(
            &s.db,
            &json!({"request_id": "e3-edit-members", "attempt": 2, "reason": "service_interrupted"}),
        )
        .unwrap();

        // Seed 64 members across 32 groups (including `g1_id`, which also has 60 owned + 80 collaborating orders!)
        let mut all_64_ids = vec!["7401".to_owned(), "7402".to_owned(), "7403".to_owned()];
        for idx in 0..61 {
            let aid = format!("76{idx:02}");
            s.execute_control(ControlCommand::SpawnAgent {
                id: aid.clone(),
                name: format!("ScaleMember{idx:02}"),
                token_hash: sha256_hex(&format!("tok-{aid}")),
                credentials_path: format!("/private/secret/creds-{aid}.json"),
            })
            .unwrap();
            work_write(
                &mut s,
                "alpha",
                json!({"action": "join", "agent": aid, "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
            );
            all_64_ids.push(aid);
        }
        assert_eq!(all_64_ids.len(), 64);

        let build_assigns = |db: &Connection| -> Vec<Value> {
            let gl = groups::query(
                db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let rmap: BTreeMap<String, Value> = gl["roster"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| (m["agent_id"].as_str().unwrap().to_owned(), m.clone()))
                .collect();
            all_64_ids
                .iter()
                .map(|aid| {
                    let m = &rmap[aid];
                    json!({
                        "agent_id": m["agent_id"],
                        "identity": m["identity"],
                        "appointment": m["appointment"],
                    })
                })
                .collect()
        };
        let assigns_64 = build_assigns(&s.db);

        // Put all 64 members in `g1_id` AND in 31 extra groups (32 overlapping groups total per member!)
        {
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({"kind": "members", "group_id": g1_id, "members": assigns_64, "contact": "7401"});
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": "e3-scale-g1-64"
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        for g_idx in 0..31 {
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({
                "kind": "create",
                "name": format!("Overlap-Group-{g_idx:02}-LongLabel"),
                "members": assigns_64,
                "contact": "7401"
            });
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": format!("e3-scale-ov-{g_idx}")
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }

        open_turn(
            &s.db,
            "e3-scale-64x32",
            "读取 64 人 × 32 组 × 140 单的小组详情",
        );
        let mut seen_64_members = Vec::new();
        let mut seen_60_orders = Vec::new();
        let mut seen_80_collab = Vec::new();
        let mut cur_scale: Option<Value> = None;
        loop {
            let mut args = json!({"view": "groups", "project": "alpha", "group": g1_id});
            if let Some(c) = &cur_scale {
                args["cursor"] = c.clone();
            }
            let pg = requests::tool(
                &s.db,
                &json!({
                    "request_id": "e3-scale-64x32",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_lookup",
                    "args": args,
                    "platform": platform
                }),
            )
            .unwrap();
            assert!(pg.to_string().len() < 24_576);
            assert_eq!(pg["members_total"], 64);
            assert_eq!(pg["orders_total"], 60);
            assert_eq!(pg["collaborating_total"], 80);
            for m in pg["members"].as_array().unwrap() {
                assert!(m["groups_total"].as_u64().unwrap() >= 32);
                assert_eq!(m["groups_truncated"], true);
                seen_64_members.push(m["agent_id"].as_str().unwrap().to_owned());
            }
            for o in pg["orders"].as_array().unwrap() {
                seen_60_orders.push(o["order_id"].as_str().unwrap().to_owned());
            }
            for o in pg["collaborating"].as_array().unwrap() {
                seen_80_collab.push(o["order_id"].as_str().unwrap().to_owned());
            }
            if pg["cursor"].is_object() {
                cur_scale = Some(pg["cursor"].clone());
            } else {
                assert_eq!(pg["truncated"], false);
                assert_eq!(pg["members_truncated"], false);
                assert_eq!(pg["orders_truncated"], false);
                assert_eq!(pg["collaborating_truncated"], false);
                break;
            }
        }
        assert_eq!(seen_64_members.len(), 64);
        assert_eq!(
            seen_64_members.into_iter().collect::<BTreeSet<_>>(),
            all_64_ids.into_iter().collect::<BTreeSet<_>>()
        );
        assert_eq!(seen_60_orders.len(), 60);
        assert_eq!(seen_80_collab.len(), 80);
        finish(
            &s.db,
            &json!({"request_id": "e3-scale-64x32", "attempt": 1, "answer": "64x32x140 paged"}),
        )
        .unwrap();

        // 8. 128 same-name groups sharing a 64-character name: `chat_lookup(view="groups", group=...)`
        //    paginates `ambiguous_group` `candidates` cleanly within the 24 KiB budget!
        let dup_64_name = "D".repeat(64);
        let mut expected_dup_128 = BTreeSet::new();
        for d_idx in 0..128 {
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({
                "kind": "create",
                "name": dup_64_name,
                "members": [],
                "contact": Value::Null
            });
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            let out = groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": format!("e3-dup128-{d_idx}")
                }),
            )
            .unwrap();
            tx.commit().unwrap();
            expected_dup_128.insert(out.value["group_id"].as_str().unwrap().to_owned());
        }

        open_turn(&s.db, "e3-ambig-128", "查看 128 个同名小组候选");
        let mut seen_dup_128 = Vec::new();
        let mut cur_dup: Option<Value> = None;
        let mut ambig_pages = 0usize;
        loop {
            let mut args = json!({"view": "groups", "project": "alpha", "group": dup_64_name});
            if let Some(c) = &cur_dup {
                args["cursor"] = c.clone();
            }
            let pg = requests::tool(
                &s.db,
                &json!({
                    "request_id": "e3-ambig-128",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_lookup",
                    "args": args,
                    "platform": platform
                }),
            )
            .unwrap();
            ambig_pages += 1;
            assert!(pg.to_string().len() < 24_576);
            assert_eq!(pg["found"], false);
            assert_eq!(pg["reason"], "ambiguous_group");
            assert_eq!(pg["total"], 128);
            for c in pg["candidates"].as_array().unwrap() {
                seen_dup_128.push(c["group_id"].as_str().unwrap().to_owned());
            }
            if pg["cursor"].is_object() {
                assert_eq!(pg["truncated"], true);
                cur_dup = Some(pg["cursor"].clone());
            } else {
                assert_eq!(pg["truncated"], false);
                break;
            }
        }
        assert!(ambig_pages >= 11);
        assert_eq!(seen_dup_128.len(), 128);
        assert_eq!(
            seen_dup_128.into_iter().collect::<BTreeSet<_>>(),
            expected_dup_128
        );
        finish(
            &s.db,
            &json!({"request_id": "e3-ambig-128", "attempt": 1, "answer": "128 candidates paged"}),
        )
        .unwrap();

        // 9. Displayed-person reference tracking from `chat_lookup(view="groups", group=...)`:
        //    Seed an older `people` lookup turn displaying `Lead Lin` first and `Dev Zhou` second,
        //    then run a `groups` detail lookup displaying `Dev Chen #7403` first and `ScaleMember00 #7600` second,
        //    and verify `"第二个人"` in a follow-up `chat_group` call resolves to `ScaleMember00` (`7600`)!
        open_turn(&s.db, "e3-old-people", "先看一下人员目录");
        requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-old-people",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "people", "people": ["7401", "7402"]},
                "platform": platform
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({
                "request_id": "e3-old-people",
                "attempt": 1,
                "answer": "1. Lead Lin #7401\n2. Dev Zhou #7402"
            }),
        )
        .unwrap();

        open_turn(&s.db, "e3-grp-members-disp", "查看 Host Squad 组现在的成员");
        let gd_disp = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-grp-members-disp",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "groups", "project": "alpha", "group": g1_id},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(gd_disp["found"], true);
        finish(
            &s.db,
            &json!({
                "request_id": "e3-grp-members-disp",
                "attempt": 1,
                "answer": "该组当前展示的前两位成员：\n1. Dev Chen #7403\n2. ScaleMember00 #7600"
            }),
        )
        .unwrap();

        open_turn(&s.db, "e3-ord-follow", "把刚才第二个人设为该组联络人");
        let ord_follow = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-ord-follow",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_group",
                "args": {
                    "action": "members",
                    "project": "alpha",
                    "group": g1_id,
                    "contact": "第二个人"
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(ord_follow["state"], "waiting");
        let ord_follow_req = requests::get(&s.db, ord_follow["request"].as_str().unwrap()).unwrap();
        assert_eq!(ord_follow_req["effect"]["raw_plan"]["contact"], "7600");
        finish(
            &s.db,
            &json!({"request_id": "e3-ord-follow", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        // 10. Displayed group-detail orders enter `observed_orders`:
        //     - Grant session read permission on `progress` and display a single-page filtered progress result (`ord1`).
        //     - Then inspect `g1_id` (which has BOTH owned & collaborating orders + pagination -> `ordinal_ambiguous == true`)
        //       and verify a follow-up `chat_order(action="hold", order="second")` clarifies rather than falling back to an older list!
        //     - Then create a clean group `g_clean` with exactly 2 owned orders (`ord_x1`, `ord_x2`) and 0 collaborating orders,
        //       inspect `g_clean` via `chat_lookup(view="groups", group=g_clean)`, and verify `chat_order(action="release"|"hold", order="second")`
        //       targets the exact second order shown in `g_clean`!
        let ord_x1 = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "outcome": "UniqueProgressAlpha", "scope": "src", "acceptance": "pass"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let ord_x2 = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "outcome": "UniqueProgressBeta", "scope": "src", "acceptance": "pass"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();

        open_turn(&s.db, "e3-prog-seed", "先看 UniqueProgress 工单列表");
        let prog_wait = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-prog-seed",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "progress", "project": "alpha", "query": "UniqueProgress"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(prog_wait["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e3-prog-seed", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": prog_wait["request"], "revision": 1, "decision": "session"}),
        )
        .unwrap();
        launch(&s.db, "e3-prog-seed").unwrap();
        finish(
            &s.db,
            &json!({"request_id": "e3-prog-seed", "attempt": 2, "answer": "shown UniqueProgress 2 orders"}),
        )
        .unwrap();

        // Multi-section / paginated group detail (`g1_id`) marks `ordinal_ambiguous == true`,
        // preventing `chat_order(order="second")` from silently targeting `ord_x2` from `e3-prog-seed`!
        open_turn(&s.db, "e3-grp-ambig-ord", "查看 Host Squad 组的工单");
        requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-grp-ambig-ord",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "groups", "project": "alpha", "group": g1_id},
                "platform": platform
            }),
        )
        .unwrap();
        finish(
            &s.db,
            &json!({"request_id": "e3-grp-ambig-ord", "attempt": 1, "answer": "shown g1 multi-section orders"}),
        )
        .unwrap();

        open_turn(&s.db, "e3-hold-after-ambig", "暂挂刚才第二张工单");
        let hold_ambig = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-hold-after-ambig",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_order",
                "args": {"action": "hold", "project": "alpha", "order": "second"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(hold_ambig["state"], "waiting");
        let hold_ambig_q = requests::get(&s.db, hold_ambig["request"].as_str().unwrap()).unwrap();
        assert_eq!(hold_ambig_q["kind"], "question");
        finish(
            &s.db,
            &json!({"request_id": "e3-hold-after-ambig", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();

        // Single-section, single-page group detail (`g_clean` owning `[follow_ord, ord_x1]` in reverse vs `[ord_x1, ord_x2]`):
        let g_clean = {
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({"kind": "create", "name": "CleanOrdinalGroup", "members": [], "contact": Value::Null});
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            let out = groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": "e3-create-clean-ord-grp"
                }),
            )
            .unwrap();
            tx.commit().unwrap();
            out.value["group_id"].as_str().unwrap().to_owned()
        };
        for (idx, oid) in [&follow_ord, &ord_x1].iter().enumerate() {
            let gl = groups::query(
                &s.db,
                &json!({"action": "groups.list", "project": "alpha", "instance": alpha_uid}),
            )
            .unwrap();
            let plan = json!({"kind": "assign", "group_id": g_clean, "order_id": oid, "collaborators": []});
            let rvid = groups::preview(
                &s.db,
                &json!({"action": "groups.preview", "project": "alpha", "instance": alpha_uid, "version": gl["version"], "plan": plan}),
            )
            .unwrap()["review_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let tx = s.db.transaction().unwrap();
            groups::handle(
                &tx,
                &json!({
                    "action": "groups.apply",
                    "project": "alpha",
                    "instance": alpha_uid,
                    "version": gl["version"],
                    "plan": plan,
                    "review_id": rvid,
                    "request_id": format!("e3-clean-asg-{idx}")
                }),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        open_turn(
            &s.db,
            "e3-clean-grp-read",
            "查看 CleanOrdinalGroup 组的工单",
        );
        let cg_res = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-clean-grp-read",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "groups", "project": "alpha", "group": g_clean},
                "platform": platform
            }),
        )
        .unwrap();
        let expected_second_in_clean = cg_res["orders"][1]["order_id"].as_str().unwrap().to_owned();
        assert_ne!(expected_second_in_clean, ord_x2);
        finish(
            &s.db,
            &json!({"request_id": "e3-clean-grp-read", "attempt": 1, "answer": "shown 2 clean group orders"}),
        )
        .unwrap();

        open_turn(&s.db, "e3-hold-clean-second", "暂挂刚才小组里的第二张工单");
        let hold_clean = requests::tool(
            &s.db,
            &json!({
                "request_id": "e3-hold-clean-second",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_order",
                "args": {"action": "hold", "project": "alpha", "order": "second"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(hold_clean["state"], "waiting");
        let hold_clean_req = requests::get(&s.db, hold_clean["request"].as_str().unwrap()).unwrap();
        assert_eq!(hold_clean_req["kind"], "plan");
        assert_eq!(
            hold_clean_req["effect"]["work_order"]["id"],
            expected_second_in_clean
        );
        finish(
            &s.db,
            &json!({"request_id": "e3-hold-clean-second", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
    }

    #[test]
    fn m68_e4_messages_order_questions_and_meeting_recovery() {
        let mut s = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
        s.secretary(&json!({
            "action": "profile",
            "role": "secretary",
            "profile": {"harness": "pi", "model": "fixture/sec"},
            "version": 0
        }))
        .unwrap();
        let page = list(&s.db, &json!({})).unwrap();
        let actor = page["peer"]["address"]["id"].as_str().unwrap().to_owned();
        let to = page["peer"]["address"].clone();
        let fp = page["model"]["fingerprint"].clone();
        let platform = json!({
            "installed": ["pi"],
            "sources": [{"harness": "pi", "kind": "host_login", "available": true}]
        });

        let open_turn = |db: &Connection, tid: &str, text: &str| {
            reviewed_begin(
                db,
                &json!({
                    "action": "personal.send",
                    "text": text,
                    "request_id": tid,
                    "to": to,
                    "fingerprint": fp
                }),
            )
            .unwrap();
            launch(db, tid).unwrap();
        };

        let v0 = models::version(&s.db).unwrap();
        models::write_model(
            &s.db,
            &json!({
                "action": "create",
                "version": v0,
                "request_id": "e4-prof",
                "profile_id": "pi-eng",
                "name": "Pi Eng",
                "harness": "pi",
                "model": "fixture/eng"
            }),
        )
        .unwrap();

        for (id, nm) in [
            ("7501", "Lead Lin"),
            ("7502", "Dev Zhou"),
            ("7503", "Dev Chen"),
            ("7504", "Res Captain"),
        ] {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: nm.into(),
                token_hash: sha256_hex(&format!("tok-{id}")),
                credentials_path: format!("/private/secret/creds-{id}.json"),
            })
            .unwrap();
        }
        s.execute_control(ControlCommand::CreateProject {
            name: "alpha".into(),
            location: "/private/repo/alpha".into(),
            hub_git_path: "/private/hub/alpha.git".into(),
        })
        .unwrap();
        s.execute_control(ControlCommand::CreateProject {
            name: "resproj".into(),
            location: "/private/repo/resproj".into(),
            hub_git_path: "/private/hub/resproj.git".into(),
        })
        .unwrap();
        s.execute_control(ControlCommand::HireAgent {
            agent_id: "7504".into(),
            project_name: "resproj".into(),
            harness: "pi".into(),
            is_leader: true,
            role: "developer".into(),
            model: Some("fixture/eng".into()),
            sub_model: None,
            workspace_path: "/private/repo/resproj".into(),
            branch_name: "develop".into(),
        })
        .unwrap();

        let work_write = |st: &mut Store, proj: &str, mut r: Value| -> Value {
            let p = Store::query_project(&st.db, proj).unwrap().unwrap();
            r["version"] = json!(Board::load(&st.db, &p).unwrap().version);
            r["request_id"] = json!(mint_random_hex(8).unwrap());
            st.work_control(WorkCommand::User {
                project: proj.into(),
                request: r,
            })
            .unwrap()
            .value
        };
        work_write(&mut s, "alpha", json!({"action": "enable"}));
        for id in ["7501", "7502", "7503"] {
            work_write(
                &mut s,
                "alpha",
                json!({"action": "join", "agent": id, "harness": "pi", "profile_id": "pi-eng", "revision": 1}),
            );
        }
        work_write(
            &mut s,
            "alpha",
            json!({"action": "leader", "agent": "7501"}),
        );
        let root_goal = work_write(
            &mut s,
            "alpha",
            json!({"action": "create", "outcome": "Auth Contract", "scope": "src", "acceptance": "tests", "write_paths": ["src/auth.rs"]}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let sub_ord = work_write(
            &mut s,
            "alpha",
            json!({
                "action": "create",
                "parent": root_goal,
                "owner": "7502",
                "outcome": "Token Verifier",
                "scope": "src",
                "acceptance": "unit",
                "write_paths": ["src/auth.rs"]
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let alpha_uid: String =
            s.db.query_row(
                "SELECT uid FROM project_instances WHERE project='alpha'",
                [],
                |r| r.get(0),
            )
            .unwrap();

        let approve_and_perform = |st: &mut Store,
                                   turn_id: &str,
                                   req_id: &str,
                                   rev: i64|
         -> Value {
            let att = receipt(&st.db, turn_id).unwrap()["starts"]
                .as_i64()
                .unwrap_or(1);
            finish(
                &st.db,
                &json!({"request_id": turn_id, "attempt": att, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                &st.db,
                &json!({"action": "personal.decide", "id": req_id, "revision": rev, "decision": "approve"}),
            )
            .unwrap();
            let tx = st.db.transaction().unwrap();
            let out = requests::plans::perform(
                &tx,
                &json!({"id": req_id, "platform": platform, "resume": false}),
                16,
            )
            .unwrap();
            tx.commit().unwrap();
            out.value
        };

        // 1. `chat_message` negative guards: self, own secretary, paid-reply hold, contrast negation!
        open_turn(&s.db, "e4-msg-self", "发私信给 0 号");
        let self_res = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-self",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {"recipient": "0", "text": "hello"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(self_res["state"], "unavailable");
        assert_eq!(self_res["reason"], "duplicate_or_self_recipient");
        finish(
            &s.db,
            &json!({"request_id": "e4-msg-self", "attempt": 1, "answer": "blocked self"}),
        )
        .unwrap();

        open_turn(&s.db, "e4-msg-sec", "发私信给秘书");
        let sec_res = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-sec",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {"recipient": actor, "text": "hello"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(sec_res["state"], "unavailable");
        assert_eq!(sec_res["reason"], "cannot_message_own_secretary");
        finish(
            &s.db,
            &json!({"request_id": "e4-msg-sec", "attempt": 1, "answer": "blocked own secretary"}),
        )
        .unwrap();

        open_turn(
            &s.db,
            "e4-msg-hold-paid",
            "给 Dev Zhou 发私信提醒看单，仅投递，不要付费回复",
        );
        let paid_blocked = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-hold-paid",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {"project": "alpha", "recipient": "Dev Zhou", "text": "请留意工单", "immediate": true},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(paid_blocked["state"], "blocked_by_turn_intent");
        let delivery_only_ok = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-hold-paid",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {"project": "alpha", "recipient": "Dev Zhou", "text": "请留意工单", "immediate": false},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(delivery_only_ok["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e4-msg-hold-paid", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": delivery_only_ok["request"], "revision": 1, "decision": "deny"}),
        )
        .unwrap();

        open_turn(
            &s.db,
            "e4-msg-contrast",
            "不要发给 Dev Zhou，发私信给 Dev Chen 说今晚冻结合约",
        );
        let neg_zhou = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-contrast",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {"project": "alpha", "recipient": "Dev Zhou", "text": "今晚冻结合约"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(neg_zhou["state"], "blocked_by_turn_intent");

        // Propose for Dev Chen, then test user `edit` changing recipient to `Lead Lin` (verifying conditional pinning)!
        let plan_chen = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-contrast",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {
                    "project": "alpha",
                    "recipient": "Dev Chen",
                    "order": sub_ord,
                    "text": "请确认 Token Verifier 进度",
                    "immediate": true
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(plan_chen["state"], "waiting");
        let plan_chen_id = plan_chen["request"].as_str().unwrap().to_owned();
        let chen_req = requests::get(&s.db, &plan_chen_id).unwrap();
        assert_eq!(chen_req["effect"]["recipients"][0]["id"], "7503");

        finish(
            &s.db,
            &json!({"request_id": "e4-msg-contrast", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({
                "action": "personal.decide",
                "id": plan_chen_id,
                "revision": 1,
                "decision": "edit",
                "text": "改发给 Lead Lin"
            }),
        )
        .unwrap();
        launch(&s.db, "e4-msg-contrast").unwrap();
        let plan_lin = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-msg-contrast",
                "actor": actor,
                "attempt": 2,
                "tool": "chat_message",
                "args": {
                    "project": "alpha",
                    "recipient": "Lead Lin",
                    "order": sub_ord,
                    "text": "请确认 Token Verifier 进度",
                    "immediate": true
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(plan_lin["state"], "waiting");
        let plan_lin_id = plan_lin["request"].as_str().unwrap().to_owned();
        let lin_req = requests::get(&s.db, &plan_lin_id).unwrap();
        assert_eq!(lin_req["effect"]["recipients"][0]["id"], "7501");
        assert_eq!(lin_req["replaces"], plan_chen_id);

        // Put `sub_ord` into `WAITING` and insert a pending `human_questions` row BEFORE delivering the DM,
        // proving DM delivery + DM reply NEVER marks WAITING orders or project questions answered!
        {
            let p = Store::query_project(&s.db, "alpha").unwrap().unwrap();
            let mut b = Board::load(&s.db, &p).unwrap();
            let idx = b.index(&sub_ord).unwrap();
            b.orders[idx].state = "WAITING".into();
            b.orders[idx].note = "Use Ed25519 or HMAC?".into();
            b.orders[idx].question_id = None;
            b.orders[idx].version += 1;
            b.orders[idx]
                .attach_options(&json!({"options": ["Ed25519", "HMAC"], "multiple": false}))
                .unwrap();
            b.version += 1;
            b.save(&s.db, "alpha").unwrap();
            s.db.execute(
                "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms)
                 VALUES('HQ-E4-1','alpha','7501','decision','Release v1 schema?',1000)",
                [],
            )
            .unwrap();
        }

        let stale_dm = approve_and_perform(&mut s, "e4-msg-contrast", &plan_lin_id, 2);
        assert_eq!(stale_dm["state"], "replaced");
        let plan_lin_fresh = stale_dm["replacement"].as_str().unwrap().to_owned();
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": plan_lin_fresh, "revision": 3, "decision": "approve"}),
        )
        .unwrap();
        let tx = s.db.transaction().unwrap();
        let dm_receipt = requests::plans::perform(
            &tx,
            &json!({"id": plan_lin_fresh, "platform": platform, "resume": false}),
            16,
        )
        .unwrap()
        .value;
        tx.commit().unwrap();
        assert_eq!(dm_receipt["state"], "done");
        let dm_msg_id = dm_receipt["completed"][0]["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        // Zero standing `direct_permissions` rows created (`O49`)!
        let standing_policies: i64 =
            s.db.query_row("SELECT count(*) FROM direct_permissions", [], |r| r.get(0))
                .unwrap();
        assert_eq!(standing_policies, 0);

        // User `"0"` sending a follow-up DM with `reply_to` MUST NOT consume or stamp `answered_ms`
        // on the recipient's one-shot reply grant before `7501` actually replies!
        let lead_addr = address::person(&s.db, "7501").unwrap().address;
        s.direct_messages(
            "0",
            &json!({
                "action": "send",
                "to": [lead_addr],
                "reply_to": dm_msg_id,
                "text": "补充说明：重点看过期逻辑",
                "request_id": "followup-user0"
            }),
        )
        .unwrap();
        let ans_after_self_followup: Option<i64> =
            s.db.query_row(
                "SELECT answered_ms FROM chat_inquiries WHERE message=?1",
                [&dm_msg_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            ans_after_self_followup, None,
            "user-0 follow-up DM must not prematurely complete recipient reply grant"
        );

        // Configured mailbox capacity regression: `s` has `capacity = 16`, so 16 unread DMs on `7503`
        // must reject preview via `s.secretary("personal.tool")`, whereas a Store with `capacity = 80`
        // must accept previews above 64 unread DMs!
        {
            let chen_addr = address::person(&s.db, "7503").unwrap().address;
            for idx in 0..16 {
                s.direct_messages(
                    "0",
                    &json!({
                        "action": "send",
                        "to": [chen_addr],
                        "text": format!("fill-{idx}"),
                        "request_id": format!("fill-chen-{idx}")
                    }),
                )
                .unwrap();
            }
            open_turn(&s.db, "e4-cap-16", "给 Dev Chen 发私信");
            let cap16_res = s
                .secretary(&json!({
                    "action": "personal.tool",
                    "request_id": "e4-cap-16",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_message",
                    "args": {"project": "alpha", "recipient": "Dev Chen", "text": "over-16"},
                    "platform": platform
                }))
                .unwrap()
                .value;
            assert_eq!(cap16_res["state"], "unavailable");
            assert_eq!(cap16_res["reason"], "direct_mailbox_full");
            let cap80_res = requests::tool_with_capacity(
                &s.db,
                &json!({
                    "action": "personal.tool",
                    "request_id": "e4-cap-16",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_message",
                    "args": {"project": "alpha", "recipient": "Dev Chen", "text": "under-80"},
                    "platform": platform
                }),
                80,
            )
            .unwrap();
            assert_eq!(cap80_res["state"], "waiting");
            finish(
                &s.db,
                &json!({"request_id": "e4-cap-16", "attempt": 1, "reason": "service_interrupted"}),
            )
            .unwrap();
            requests::decide(
                &s.db,
                &json!({"action": "personal.decide", "id": cap80_res["request"], "revision": 1, "decision": "deny"}),
            )
            .unwrap();
        }

        // Multiline message text (`\n`, `\t`), uninstalled recipient harness guard on `immediate=true`,
        // delivery-only (`immediate=false`) blocking standing `/dm` auto-reply policies, and `direct_turns`
        // attempt consumption tracking in `live_receipt_drift`:
        {
            open_turn(
                &s.db,
                "e4-no-harness",
                "给 Dev Zhou 发多行私信并允许一次回复",
            );
            let no_h = requests::tool(
                &s.db,
                &json!({
                    "request_id": "e4-no-harness",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_message",
                    "args": {
                        "project": "alpha",
                        "recipient": "Dev Zhou",
                        "text": "第一行说明\n第二行检查项\tOK",
                        "immediate": true
                    },
                    "platform": {"installed": [], "sources": []}
                }),
            )
            .unwrap();
            assert_eq!(no_h["state"], "unavailable");
            assert_eq!(no_h["reason"], "recipient_harness_unavailable");

            // Delivery-only multiline message (`immediate: false`) succeeds and inserts `chat_inquiries(deadline=0)`
            // so even an active standing `direct_permissions` policy cannot schedule a paid reply!
            let zhou_contact = address::person(&s.db, "7502").unwrap();
            let pol_prev = s
                .direct_messages(
                    "0",
                    &json!({
                        "action": "policy.preview",
                        "to": zhou_contact.address,
                        "from": address::person(&s.db, "0").unwrap().address,
                        "project": "alpha"
                    }),
                )
                .unwrap()
                .value;
            s.direct_messages(
                "0",
                &json!({
                    "action": "policy.set",
                    "to": zhou_contact.address,
                    "from": address::person(&s.db, "0").unwrap().address,
                    "project": "alpha",
                    "scope": pol_prev["scope"],
                    "version": pol_prev["version"],
                    "budget": 3,
                    "seconds": 600,
                    "request_id": "e4-zhou-standing-pol"
                }),
            )
            .unwrap();

            // Claim `7501`'s authorized one-shot reply run in `direct_turns` BEFORE `7501` sends any reply:
            // `live_receipt_drift` must report `reply_grant_used == true` and `reply_attempt_recorded == true`
            // while `reply_received == false`!
            let claimed_7501 = direct::dialogue::next(&s.db, None).unwrap();
            assert_eq!(claimed_7501["owner"], "7501");
            let pre_reply_drift =
                requests::plans::live_receipt_drift_by_id(&s.db, &plan_lin_fresh).unwrap();
            assert_eq!(pre_reply_drift["reply_grant_used"], true);
            assert_eq!(pre_reply_drift["reply_attempt_recorded"], true);
            assert_eq!(pre_reply_drift["reply_received"], false);
            s.db.execute(
                "UPDATE direct_turns SET status='done' WHERE id=?1",
                [claimed_7501["run"].as_str().unwrap()],
            )
            .unwrap();

            let deliv_only_plan = requests::tool(
                &s.db,
                &json!({
                    "request_id": "e4-no-harness",
                    "actor": actor,
                    "attempt": 1,
                    "tool": "chat_message",
                    "args": {
                        "project": "alpha",
                        "recipient": "Dev Zhou",
                        "text": "第一行说明\n第二行检查项\tOK",
                        "immediate": false
                    },
                    "platform": platform
                }),
            )
            .unwrap();
            assert_eq!(deliv_only_plan["state"], "waiting");
            let deliv_only_id = deliv_only_plan["request"].as_str().unwrap().to_owned();
            let deliv_only_rec = approve_and_perform(&mut s, "e4-no-harness", &deliv_only_id, 1);
            assert_eq!(deliv_only_rec["state"], "done");
            // Scheduler MUST NOT claim this delivery-only message under the standing policy!
            let scheduled = direct::dialogue::next(&s.db, None).unwrap();
            assert!(
                scheduled.is_null(),
                "delivery-only chat_message must never consume standing direct_permissions: {scheduled}"
            );
            let cur_pol_ver = pol_prev["version"].as_i64().unwrap() + 1;
            s.direct_messages(
                "0",
                &json!({
                    "action": "policy.revoke",
                    "to": zhou_contact.address,
                    "version": cur_pol_ver,
                    "request_id": "e4-zhou-standing-revoke"
                }),
            )
            .unwrap();
        }

        // Recipient `7501` reads & replies with private DM text `"PRIVATE-DM-SECRET-7501"`:
        s.direct_messages(
            "7501",
            &json!({"action": "ack", "message_id": dm_msg_id, "request_id": "ack-7501"}),
        )
        .unwrap();
        let human0_addr = address::person(&s.db, "0").unwrap().address;
        s.direct_messages(
            "7501",
            &json!({
                "action": "send",
                "to": [human0_addr],
                "reply_to": dm_msg_id,
                "text": "PRIVATE-DM-SECRET-7501",
                "request_id": "reply-7501"
            }),
        )
        .unwrap();

        // Privacy invariant (`O49`): private 1-on-1 DM reply body NEVER enters `personal_turns`,
        // user `"0"`'s unread count in `/dm` is 1, and `chat_follow(action="status")` reports
        // `delivery_state`, `recipients_read`, `reply_received`, and `business_resolved: false` separately!
        let turns_dump: Vec<String> = {
            let mut st = s.db.prepare("SELECT body FROM personal_turns").unwrap();
            let rows = st.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.map(std::result::Result::unwrap).collect()
        };
        assert!(
            turns_dump
                .iter()
                .all(|b| !b.contains("PRIVATE-DM-SECRET-7501")),
            "private 1-on-1 /dm reply body leaked into personal_turns"
        );
        let human0_unread = direct::unread_count(&s.db, &human0_addr.identity).unwrap();
        assert_eq!(human0_unread, 1);

        open_turn(&s.db, "e4-follow-dm", "查看刚才那条私信的状态");
        let dm_status = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-follow-dm",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_follow",
                "args": {"action": "status", "request": plan_lin_fresh},
                "platform": platform
            }),
        )
        .unwrap();
        assert!(!dm_status.to_string().contains("PRIVATE-DM-SECRET-7501"));
        assert_eq!(dm_status["live_status"]["delivery_state"], "delivered");
        assert_eq!(dm_status["live_status"]["recipients_read"], 1);
        assert_eq!(dm_status["live_status"]["reply_received"], true);
        assert_eq!(dm_status["live_status"]["reply_count"], 1);
        assert_eq!(dm_status["live_status"]["reply_grant_used"], true);
        assert_eq!(dm_status["live_status"]["business_resolved"], false);
        assert_eq!(
            dm_status["live_status"]["referenced_order_state"],
            "WAITING"
        );
        finish(
            &s.db,
            &json!({"request_id": "e4-follow-dm", "attempt": 1, "answer": "delivered & replied, order still waiting"}),
        )
        .unwrap();

        // Verify `sub_ord` is STILL `WAITING` and `HQ-E4-1` is STILL `pending`!
        let p_check = Store::query_project(&s.db, "alpha").unwrap().unwrap();
        let b_check = Board::load(&s.db, &p_check).unwrap();
        assert_eq!(
            b_check.orders[b_check.index(&sub_ord).unwrap()].state,
            "WAITING"
        );
        let hq_st: String =
            s.db.query_row(
                "SELECT status FROM human_questions WHERE id='HQ-E4-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hq_st, "pending");

        // 2. Shared resident project channel message (`audience="project"`):
        open_turn(
            &s.db,
            "e4-proj-msg",
            "往 resproj 工程频道发条通知：今晚维护窗口",
        );
        let proj_msg_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-proj-msg",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_message",
                "args": {"audience": "project", "project": "resproj", "text": "今晚维护窗口"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(proj_msg_plan["state"], "waiting");
        let proj_msg_id = proj_msg_plan["request"].as_str().unwrap().to_owned();
        let proj_msg_rec = approve_and_perform(&mut s, "e4-proj-msg", &proj_msg_id, 1);
        assert_eq!(proj_msg_rec["state"], "done");
        assert_eq!(proj_msg_rec["completed"][0]["audience"], "project");
        assert_eq!(proj_msg_rec["completed"][0]["recipient"], "7504");

        // 3. `chat_meeting` (`O36` & `O37`): policy, open, retry, resume, cancel -> seat leave -> reopen, stale takeover after amend, takeover!
        open_turn(
            &s.db,
            "e4-mtg-policy",
            "把 alpha 的会议策略改成最多 4 轮、上限 40 次调用",
        );
        let pol_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-policy",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {"action": "policy", "project": "alpha", "max_rounds": 4, "max_calls": 40},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(pol_plan["state"], "waiting");
        let pol_req_id = pol_plan["request"].as_str().unwrap().to_owned();
        let pol_rec = approve_and_perform(&mut s, "e4-mtg-policy", &pol_req_id, 1);
        assert_eq!(pol_rec["result"]["policy"]["max_rounds"], 4);
        assert_eq!(pol_rec["result"]["policy"]["max_calls"], 40);

        // Unchanged policy returns `meeting_policy_unchanged`:
        open_turn(&s.db, "e4-mtg-pol-same", "把 alpha 会议轮数设为 4");
        let pol_same = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-pol-same",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {"action": "policy", "project": "alpha", "max_rounds": 4},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(pol_same["state"], "unavailable");
        assert_eq!(pol_same["reason"], "meeting_policy_unchanged");
        finish(
            &s.db,
            &json!({"request_id": "e4-mtg-pol-same", "attempt": 1, "answer": "policy unchanged"}),
        )
        .unwrap();

        // Open requirement meeting with frozen participants `[Lead Lin, Dev Zhou]`:
        open_turn(
            &s.db,
            "e4-mtg-open",
            "为 Auth Contract 发起会议讨论签名算法",
        );
        let open_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-open",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {
                    "action": "open",
                    "project": "alpha",
                    "goal": "Auth Contract",
                    "topic": "Signing Scheme",
                    "question": "Ed25519 or ECDSA?",
                    "impact": "Affects token wire format",
                    "options": ["Ed25519", "ECDSA"],
                    "participants": ["Lead Lin", "Dev Zhou"]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(open_plan["state"], "waiting");
        let open_req_id = open_plan["request"].as_str().unwrap().to_owned();
        let open_rec = approve_and_perform(&mut s, "e4-mtg-open", &open_req_id, 1);
        let mtg_1 = open_rec["result"]["meeting"].as_str().unwrap().to_owned();
        assert_eq!(open_rec["result"]["phase"], "PREPARING");
        assert_eq!(
            open_rec["result"]["next_responsible"]["role"],
            "participants"
        );

        // `resume` when installed hosts lack `"pi"` -> `meeting_participant_unavailable`; when `"pi"` present -> succeeds!
        open_turn(&s.db, "e4-mtg-resume", "恢复 alpha 的 Signing Scheme 会议");
        let resume_no_host = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-resume",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {"action": "resume", "project": "alpha", "meeting": "Signing Scheme"},
                "platform": {"installed": [], "sources": []}
            }),
        )
        .unwrap();
        assert_eq!(resume_no_host["state"], "unavailable");
        assert_eq!(resume_no_host["reason"], "meeting_participant_unavailable");

        let resume_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-resume",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {"action": "resume", "project": "alpha", "meeting": "Signing Scheme"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(resume_plan["state"], "waiting");
        let resume_req_id = resume_plan["request"].as_str().unwrap().to_owned();
        let resume_rec = approve_and_perform(&mut s, "e4-mtg-resume", &resume_req_id, 1);
        assert_eq!(resume_rec["result"]["phase"], "PREPARING");

        // Simulate a failed participant cell run `MR-FAIL-7502` on `mtg_1`, verify `chat_lookup(view="meetings")`
        // exposes `failed_runs` & `policy` (without `"display_names"` or `"invitation"`), and test `retry` auto-selection!
        {
            let raw_m: String =
                s.db.query_row(
                    "SELECT body FROM requirement_meetings WHERE uid=?1 AND id=?2",
                    params![alpha_uid, mtg_1],
                    |r| r.get(0),
                )
                .unwrap();
            let mut m_val: Value = serde_json::from_str(&raw_m).unwrap();
            for cell in m_val["cells"].as_array_mut().unwrap() {
                if cell["agent"] == "7502" {
                    cell["failed"] = json!("MR-FAIL-7502");
                }
            }
            s.db.execute(
                "UPDATE requirement_meetings SET body=?1 WHERE uid=?2 AND id=?3",
                params![m_val.to_string(), alpha_uid, mtg_1],
            )
            .unwrap();
        }

        open_turn(&s.db, "e4-mtg-lookup", "查看 alpha 的会议情况");
        let look_wait = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-lookup",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_lookup",
                "args": {"view": "meetings", "project": "alpha"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(look_wait["state"], "waiting");
        finish(
            &s.db,
            &json!({"request_id": "e4-mtg-lookup", "attempt": 1, "reason": "service_interrupted"}),
        )
        .unwrap();
        let look_dec = requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": look_wait["request"], "revision": 1, "decision": "once"}),
        )
        .unwrap();
        let look_cont = &look_dec["resume"]["continuation"];
        let look_str = look_cont.to_string();
        assert!(!look_str.contains("display_names") && !look_str.contains("invitation"));
        assert_eq!(look_cont["policy"]["max_rounds"], 4);
        assert_eq!(
            look_cont["items"][0]["failed_runs"][0]["run"],
            "MR-FAIL-7502"
        );
        launch(&s.db, "e4-mtg-lookup").unwrap();
        finish(
            &s.db,
            &json!({"request_id": "e4-mtg-lookup", "attempt": 2, "answer": "inspected failed run"}),
        )
        .unwrap();

        open_turn(
            &s.db,
            "e4-mtg-retry",
            "重试 Signing Scheme 会议里失败的参会运行",
        );
        let retry_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-retry",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {"action": "retry", "project": "alpha", "meeting": "Signing Scheme"},
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(retry_plan["state"], "waiting");
        let retry_req_id = retry_plan["request"].as_str().unwrap().to_owned();
        let retry_req = requests::get(&s.db, &retry_req_id).unwrap();
        assert_eq!(retry_req["effect"]["input"]["run"], "MR-FAIL-7502");
        let retry_rec = approve_and_perform(&mut s, "e4-mtg-retry", &retry_req_id, 1);
        assert_eq!(retry_rec["result"]["phase"], "PREPARING");

        // Cancel `sub_ord` first so `7502` has no open subtask, then have `7502` leave `alpha` (`appointment_changed` cancels `mtg_1` unresolved!),
        // verifying `reopen` does NOT panic when `7502` is absent from `b.seats` and creates replacement `mtg_2` with `[7501, 7503]`!
        work_write(&mut s, "alpha", json!({"action": "cancel", "id": sub_ord}));
        work_write(&mut s, "alpha", json!({"action": "leave", "agent": "7502"}));
        let mtg_1_after_leave = meetings::chat::meeting_summary(&s.db, &alpha_uid, &mtg_1)
            .unwrap()
            .unwrap();
        assert_eq!(mtg_1_after_leave["phase"], "CANCELLED");

        open_turn(
            &s.db,
            "e4-mtg-reopen",
            "重开 Signing Scheme 会议，参会人改为 Lead Lin 和 Dev Chen",
        );
        let reopen_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-reopen",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {
                    "action": "reopen",
                    "project": "alpha",
                    "meeting": "Signing Scheme",
                    "participants": ["Lead Lin", "Dev Chen"]
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(reopen_plan["state"], "waiting");
        let reopen_req_id = reopen_plan["request"].as_str().unwrap().to_owned();
        let reopen_rec = approve_and_perform(&mut s, "e4-mtg-reopen", &reopen_req_id, 1);
        let mtg_2 = reopen_rec["result"]["meeting"].as_str().unwrap().to_owned();
        assert_ne!(mtg_2, mtg_1);
        assert_eq!(reopen_rec["result"]["previous_meeting"], mtg_1);
        assert_eq!(reopen_rec["result"]["phase"], "PREPARING");
        let mtg_1_redirected = meetings::chat::meeting_summary(&s.db, &alpha_uid, &mtg_1)
            .unwrap()
            .unwrap();
        assert_eq!(mtg_1_redirected["redirect"], mtg_2);

        // `speak` in `mtg_2`:
        open_turn(
            &s.db,
            "e4-mtg-speak",
            "在 Signing Scheme 会议补充发言：优先考虑硬件密钥兼容",
        );
        let speak_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-speak",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {
                    "action": "speak",
                    "project": "alpha",
                    "meeting": mtg_2,
                    "text": "优先考虑硬件密钥兼容",
                    "speak_kind": "comment"
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(speak_plan["state"], "waiting");
        let speak_req_id = speak_plan["request"].as_str().unwrap().to_owned();
        let speak_rec = approve_and_perform(&mut s, "e4-mtg-speak", &speak_req_id, 1);
        assert_eq!(speak_rec["result"]["meeting"], mtg_2);

        // Propose `takeover` on `mtg_2` while `automatic` is temporarily enabled so releasing `root_goal`
        // reports `eligible == true` and `cost_bound.paid_runs == true`, then concurrently `amend` `mtg_2`'s
        // question before approval so the stale `takeover` is replaced (`state == "replaced"`):
        work_write(&mut s, "alpha", json!({"action": "automatic", "on": true}));
        open_turn(
            &s.db,
            "e4-mtg-takeover",
            "直接接管并裁定 Signing Scheme 会议采用 Ed25519",
        );
        let take_plan = requests::tool(
            &s.db,
            &json!({
                "request_id": "e4-mtg-takeover",
                "actor": actor,
                "attempt": 1,
                "tool": "chat_meeting",
                "args": {
                    "action": "takeover",
                    "project": "alpha",
                    "meeting": mtg_2,
                    "conclusion": "Adopt Ed25519",
                    "basis": "Deterministic signatures and compact keys",
                    "conditions": "Pin RFC 8032 test vectors"
                },
                "platform": platform
            }),
        )
        .unwrap();
        assert_eq!(take_plan["state"], "waiting");
        let take_req_1 = take_plan["request"].as_str().unwrap().to_owned();
        let take_req_1_doc = requests::get(&s.db, &take_req_1).unwrap();
        assert_eq!(take_req_1_doc["effect"]["review"]["eligible"], true);
        assert_eq!(take_req_1_doc["envelope"]["cost_bound"]["paid_runs"], true);
        work_write(&mut s, "alpha", json!({"action": "automatic", "on": false}));

        // Concurrently amend `mtg_2`'s question via user-0 work API:
        let mtg_2_before = meetings::chat::inspectable_meetings(&s.db, &alpha_uid)
            .unwrap()
            .into_iter()
            .find(|m| m["id"] == mtg_2)
            .unwrap();
        work_write(
            &mut s,
            "alpha",
            json!({
                "action": "meeting.amend",
                "expected_instance": alpha_uid,
                "meeting_id": mtg_2,
                "question_id": mtg_2_before["question"]["question_id"],
                "revision": mtg_2_before["question"]["revision"],
                "question": "Ed25519 or Passkey WebAuthn?",
                "impact": "Hardware token compatibility",
                "options": ["Ed25519", "WebAuthn"]
            }),
        );

        let stale_take_out = approve_and_perform(&mut s, "e4-mtg-takeover", &take_req_1, 1);
        assert_eq!(stale_take_out["state"], "replaced");
        let take_req_2 = stale_take_out["replacement"].as_str().unwrap().to_owned();
        // Meeting `mtg_2` was NOT closed by the stale approval!
        let mtg_2_mid = meetings::chat::meeting_summary(&s.db, &alpha_uid, &mtg_2)
            .unwrap()
            .unwrap();
        assert_ne!(mtg_2_mid["phase"], "CLOSED");
        assert_eq!(mtg_2_mid["question_revision"], 2);

        // Approve the refreshed replacement `takeover` (revision 2):
        requests::decide(
            &s.db,
            &json!({"action": "personal.decide", "id": take_req_2, "revision": 2, "decision": "approve"}),
        )
        .unwrap();
        let tx = s.db.transaction().unwrap();
        let final_take = requests::plans::perform(
            &tx,
            &json!({"id": take_req_2, "platform": platform, "resume": false}),
            16,
        )
        .unwrap()
        .value;
        tx.commit().unwrap();
        assert_eq!(final_take["state"], "done");
        assert_eq!(final_take["result"]["phase"], "CLOSED");
        assert_eq!(final_take["result"]["next_responsible"]["role"], "leader");
        let p_end = Store::query_project(&s.db, "alpha").unwrap().unwrap();
        let b_end = Board::load(&s.db, &p_end).unwrap();
        let root_end = &b_end.orders[b_end.index(&root_goal).unwrap()];
        assert!(root_end.meeting_waits.is_empty());
        assert_eq!(root_end.decisions.len(), 1);
        assert_eq!(root_end.decisions[0]["conclusion"], "Adopt Ed25519");
    }
}
