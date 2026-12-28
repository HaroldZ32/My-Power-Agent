//! Single-use, side-specific projections. No raw issue records, private run
//! evidence, knowledge index contents or third-party Memory are model inputs.
use super::*;

const PAGE_SIZE: usize = 6;

pub(in crate::store::work::personal::requests) fn supports(topic: &str) -> bool {
    matches!(
        topic,
        "relations" | "issues" | "issue_history" | "project_knowledge"
    )
}

pub(super) fn validate(a: &Value, topic: &str) -> Result<()> {
    if !supports(topic) {
        if ["object_id", "knowledge_state", "relation"]
            .iter()
            .any(|k| a.get(*k).is_some())
        {
            return invalid("invalid_chat_view_filter");
        }
        return Ok(());
    }
    for key in ["object_id", "query", "relation"] {
        if let Some(v) = a.get(key) {
            if v.as_str().is_none_or(|s| {
                s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
            }) {
                return invalid("invalid_chat_view_filter");
            }
        }
    }
    if topic == "issue_history" && !a["object_id"].is_string() {
        return invalid("issue_id_required");
    }
    if (topic != "project_knowledge"
        && ["relation", "knowledge_state", "query"]
            .iter()
            .any(|k| a.get(*k).is_some()))
        || a.get("knowledge_state").is_some_and(|v| {
            a.get("object_id").is_some()
                || a.get("relation").is_some()
                || !matches!(
                    v.as_str(),
                    Some(
                        "ACTIVE" | "NEEDS_REVIEW" | "ARCHIVED" | "PENDING" | "SUPERSEDED" | "DRAFT"
                    )
                )
        })
    {
        return invalid("invalid_chat_view_filter");
    }
    Ok(())
}

// Keep the reviewed filters local to this one permission request. Adding
// them to the session scope would let a changed filter evade a prior denial.
pub(super) fn permission(args: &Value) -> Result<Value> {
    let mut filters = json!({});
    for key in ["object_id", "relation", "knowledge_state", "query"] {
        if let Some(value) = args[key].as_str() {
            filters[key] = json!(prompt_text(value)?);
        }
    }
    Ok(
        json!({"session_allowed":false,"minutes":15,"purpose":"answer_current_question","operation":"read",
        "max_items":PAGE_SIZE,"runs":0,"read_filters":filters}),
    )
}

// Revocation, expiry and provider-side changes must invalidate a continuation
// even when the local board version has not advanced. Hash only local state
// and version counters of currently linked projects.
pub(super) fn fingerprint(db: &Connection, uid: &str, version: u64) -> Result<String> {
    let mut stmt = db.prepare(
        "SELECT l.id,l.expires,p.status,b.body->>'version' FROM project_links l
         JOIN project_instances i ON i.uid=CASE WHEN l.caller=?1 THEN l.provider ELSE l.caller END
         JOIN projects p ON p.name=i.project JOIN work_boards b ON b.project=i.project
         WHERE ?1 IN (l.caller,l.provider) AND l.expires>?2 ORDER BY l.id",
    )?;
    let links = stmt
        .query_map(params![uid, now_ms()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(sha256_hex(&json!([uid, version, links]).to_string()))
}

fn project_fields(v: &Value, keys: &[&str]) -> Value {
    let mut item = json!({});
    for &key in keys {
        if let Some(value) = v.get(key).filter(|v| !v.is_null()) {
            item[key] = match value {
                Value::String(s) => {
                    let visible = prompt_text(s).unwrap_or_else(|_| "[withheld]".into());
                    let summary: String = visible
                        .chars()
                        .filter(|c| !people::unsafe_char(*c))
                        .take(320)
                        .collect();
                    if summary != visible {
                        item["truncated"] = json!(true);
                    }
                    json!(summary)
                }
                Value::Bool(_) | Value::Number(_) => value.clone(),
                _ => continue,
            };
        }
    }
    item
}

fn issue_summary(view: &Value) -> Value {
    let mut item = project_fields(
        view,
        &[
            "id",
            "serial",
            "round",
            "state",
            "relation",
            "next",
            "caller",
            "provider",
            "module",
            "contract",
            "category",
            "actual",
            "expected",
            "reproduce",
            "impact",
            "reason",
            "assessment",
            "repair",
            "verification",
            "reference_stale",
        ],
    );
    if view["release"].is_object() {
        item["release"] = project_fields(
            &view["release"],
            &["version", "digest", "tests", "method", "revision"],
        );
    }
    if let Some(ids) = view["blocked"].as_array() {
        item["blocked_count"] = json!(ids.len());
        item["blocked"] = json!(ids.iter().take(12).collect::<Vec<_>>());
    }
    item
}

fn knowledge_summary(v: &Value) -> Value {
    let mut item = project_fields(
        v,
        &[
            "id",
            "revision",
            "base",
            "state",
            "author",
            "reviewer",
            "verified_ms",
            "relation",
        ],
    );
    item["entry"] = project_fields(
        &v["entry"],
        &[
            "title",
            "kind",
            "content",
            "basis",
            "applies_to",
            "tests",
            "module",
        ],
    );
    item["origin"] = project_fields(&v["origin"], &["order", "order_version", "delivery"]);
    item
}

pub(super) fn read(
    call: &Call<'_>,
    p: &ProjectRecord,
    b: &Board,
    resource: &Value,
) -> Result<Value> {
    if !call.secretary() || !b.enabled {
        return invalid("requires_work_project");
    }
    let topic = field(resource, "view")?;
    let db = call.db;
    let uid = field(resource, "instance")?;
    let data = fingerprint(db, uid, b.version)?;
    let a = call.args;
    let key = a["object_id"].as_str();
    let revision = sha256_hex(
        &json!([
            topic,
            data,
            key,
            a["knowledge_state"],
            a["relation"],
            a["query"]
        ])
        .to_string(),
    );
    let offset = if a["cursor"].is_null() {
        0
    } else {
        let c = &a["cursor"];
        models::check_fields(c, &["revision", "offset"])?;
        if c["revision"] != revision {
            return conflict("chat_page_changed");
        }
        integer(c.get("offset"), 1, i64::MAX, "invalid_cursor")?
    };
    let mut rows = Vec::new();
    match topic {
        "project_knowledge" => {
            let mut req = json!({"action":"knowledge.search","limit":7,"offset":offset});
            if let Some(id) = key {
                req["action"] = json!("knowledge.history");
                req["id"] = json!(id);
            }
            if let Some(state) = a.get("knowledge_state") {
                req["state"] = state.clone();
            }
            for k in ["query", "relation"] {
                if let Some(v) = a.get(k) {
                    req[k] = v.clone();
                }
            }
            let page = knowledge::read(db, p, b, "0", &req)?;
            rows.extend(
                page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(knowledge_summary),
            );
        }
        "issue_history" => {
            let raw = issue::history(db, uid, &json!({"id":key,"after":offset}))?;
            for event in raw["events"].as_array().into_iter().flatten().take(7) {
                rows.push(
                    json!({"seq":event["seq"],"action":event["action"],"at_ms":event["at_ms"],
                    "issue":issue_summary(&event["issue"])}),
                );
            }
        }
        "relations" => {
            let mut stmt = db.prepare(
                "SELECT body FROM project_links WHERE ?1 IN(caller,provider)
                AND (?2 IS NULL OR id=?2) AND expires>?3 ORDER BY rowid DESC LIMIT 7 OFFSET ?4",
            )?;
            for row in stmt.query_map(params![uid, key, now_ms(), offset], |r| {
                stored_json(r.get(0)?)
            })? {
                let link = row?;
                let mut item = project_fields(
                    &link,
                    &[
                        "id",
                        "caller",
                        "provider",
                        "module",
                        "applies_to",
                        "group",
                        "expires_ms",
                    ],
                );
                item["permissions"] = json!(link["permissions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<BTreeSet<_>>());
                rows.push(item);
            }
        }
        "issues" => {
            let mut stmt = db.prepare(
                "SELECT body FROM project_issues WHERE ?1 IN(caller,provider)
                AND (?2 IS NULL OR id=?2) ORDER BY rowid DESC LIMIT 7 OFFSET ?3",
            )?;
            for row in stmt.query_map(params![uid, key, offset], |r| stored_json(r.get(0)?))? {
                rows.push(issue_summary(&issue::project_view(db, uid, row?)?));
            }
        }
        _ => return invalid("invalid_chat_view"),
    }
    let mut count = 0;
    let mut bytes = 0;
    for row in rows.iter().take(PAGE_SIZE) {
        bytes += row.to_string().len();
        if count > 0 && bytes > 12_288 {
            break;
        }
        count += 1;
    }
    let mut result = json!({"topic":topic,"project":p.name,"instance":uid,"version":b.version,
        "data_version":data,"items":&rows[..count],"untrusted_project_content":true});
    if rows.len() > count {
        let next = if topic == "issue_history" {
            rows[count - 1]["seq"].clone()
        } else {
            json!(offset + count as i64)
        };
        result["cursor"] = json!({"revision":revision,"offset":next});
    }
    Ok(result)
}
