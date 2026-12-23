//! Public contact details are deliberately independent of workspaces and
//! authority. A role resolves to a person at a particular appointment.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Address {
    pub id: String,
    pub identity: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Contact {
    pub name: String,
    pub address: Address,
}

fn human() -> Contact {
    Contact {
        name: "0 号".into(),
        address: Address {
            id: "0".into(),
            identity: "human:0".into(),
            role: "human".into(),
            project: None,
            instance: None,
            term: None,
        },
    }
}

fn profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<Contact> {
    Ok(Contact {
        name: row.get(2)?,
        address: Address {
            id: row.get(0)?,
            identity: row.get(1)?,
            role: "person".into(),
            project: None,
            instance: None,
            term: None,
        },
    })
}

pub(super) fn person(db: &Connection, id: &str) -> Result<Contact> {
    if id == "0" {
        return Ok(human());
    }
    validate_ai_agent_id(id)?;
    db.query_row(
        "SELECT agent,identity,display_name FROM contact_directory WHERE agent=?",
        [id],
        profile,
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("contact_not_found".into()))
}

pub(super) fn role(
    db: &Connection,
    actor: &str,
    name: &str,
    project: Option<&str>,
) -> Result<Contact> {
    let mut contact = match name {
        "human" if project.is_none() => return Ok(human()),
        "secretary" if project.is_none() => {
            let mut c = person(db, &secretary_id(db)?)?;
            c.address.term = Some(c.address.identity.clone());
            c
        }
        "manager" if project.is_none() => {
            let m = director::appointment(db)?;
            let Some(id) = m["agent"]
                .as_str()
                .filter(|_| m["policy"]["expires_ms"].as_i64().unwrap_or_default() > now_ms())
            else {
                return not_found("manager_not_appointed");
            };
            let mut c = person(db, id)?;
            c.address.term = Some(m["epoch"].to_string());
            c
        }
        "leader" => {
            let project = project.ok_or_else(|| Error::Request("missing_project".into()))?;
            validate_project_name(project)?;
            let denied = || Error::NotFound("leader_not_available".into());
            let p = Store::query_project(db, project)?
                .filter(|p| matches!(p.status.as_str(), "active" | "paused"))
                .ok_or_else(denied)?;
            let board = Board::load(db, &p)?;
            if actor != "0" && !board.seats.contains_key(actor) {
                let m = director::appointment(db)?;
                if m["agent"] != actor || director::check_scope(db, &m["policy"], &p).is_err() {
                    return Err(denied());
                }
            }
            let id = board
                .leader
                .as_deref()
                .filter(|id| board.seats.contains_key(*id))
                .ok_or_else(denied)?;
            let mut c = person(db, id)?;
            c.address.project = Some(project.into());
            c.address.instance = Some(knowledge::uid(db, project)?);
            // The observed roster must still be current when addressing a
            // role. A personal address survives unrelated changes of office.
            let basis = if board.enabled {
                json!(["seat", board.appointments.get(id), board.version])
            } else {
                let seat = p
                    .members
                    .iter()
                    .find(|m| m.agent_id == id)
                    .ok_or_else(denied)?;
                json!(["resident", seat.hired_ms, p.updated_ms])
            };
            c.address.term = Some(sha256_hex(&basis.to_string()));
            c
        }
        _ => return invalid("invalid_contact_role"),
    };
    contact.address.role = name.into();
    Ok(contact)
}

pub(super) fn check(db: &Connection, actor: &str, address: &Address) -> Result<Contact> {
    let current = if address.role == "person" {
        person(db, &address.id)?
    } else {
        role(db, actor, &address.role, address.project.as_deref())?
    };
    if current.address != *address {
        return conflict("contact_changed");
    }
    Ok(current)
}

pub(in crate::store) fn directory(db: &Connection, actor: &str, r: &Value) -> Result<Value> {
    let me = person(db, actor)?;
    let keys = r
        .as_object()
        .ok_or_else(|| Error::Request("invalid_contact_query".into()))?;
    if keys.keys().any(|k| {
        !matches!(
            k.as_str(),
            "id" | "name" | "role" | "project" | "address" | "cursor" | "limit"
        )
    }) || ["id", "name", "role", "address"]
        .iter()
        .filter(|k| keys.contains_key(**k))
        .count()
        > 1
        || (r.get("project").is_some() && r["role"] != "leader")
    {
        return invalid("invalid_contact_query");
    }
    let limit = match r.get("limit") {
        None => 25,
        value => integer(value, 1, 50, "invalid_limit")? as usize,
    };
    let cursor = r.get("cursor").map(|_| field(r, "cursor")).transpose()?;
    if let Some(id) = cursor {
        if id != "0" {
            validate_ai_agent_id(id)?;
        }
    }
    let mut contacts = Vec::new();
    let mut more = false;
    let mut ambiguous = false;
    if r.get("address").is_some() {
        let address = serde_json::from_value(r["address"].clone())
            .map_err(|_| Error::Request("invalid_address".into()))?;
        contacts.push(check(db, actor, &address)?);
    } else if r.get("role").is_some() {
        contacts.push(role(
            db,
            actor,
            field(r, "role")?,
            r.get("project").map(|_| field(r, "project")).transpose()?,
        )?);
    } else if r.get("id").is_some() {
        contacts.push(person(db, field(r, "id")?)?);
    } else {
        let target = r
            .get("name")
            .map(|_| field(r, "name").map(people::fold))
            .transpose()?;
        let mut st = db.prepare(
            "SELECT agent,identity,display_name FROM contact_directory
            ORDER BY length(agent),agent",
        )?;
        let rows = st.query_map([], profile)?;
        let mut matches = 0;
        for c in std::iter::once(Ok(human())).chain(rows) {
            let c = c?;
            if target.as_ref().is_some_and(|q| people::fold(&c.name) != *q) {
                continue;
            }
            matches += 1;
            let id = c.address.id.as_str();
            if cursor.is_some_and(|a| (a.len(), a) >= (id.len(), id)) {
                continue;
            }
            if contacts.len() == limit {
                more = true;
                break;
            }
            contacts.push(c);
        }
        ambiguous = target.is_some() && matches > 1;
    }
    let next = if more {
        contacts.last().map(|c| &c.address.id)
    } else {
        None
    };
    let status = if ambiguous {
        "ambiguous"
    } else if contacts.is_empty() {
        "not_found"
    } else if ["name", "id", "role", "address"]
        .iter()
        .any(|k| keys.contains_key(*k))
    {
        "resolved"
    } else {
        "list"
    };
    Ok(
        json!({"contract":"contacts.v1","me":me,"observed_ms":now_ms(),"status":status,
        "contacts":contacts,"next":next,"kinds":["direct","project","report"]}),
    )
}
