//! Local human-facing identities. Neither names nor labels authenticate callers.
use super::*;
use unicode_normalization::UnicodeNormalization;

const GIVEN: &str = include_str!("people/given.txt");
const FAMILY: &str = include_str!("people/family.txt");

pub(super) fn fold(s: &str) -> String {
    s.nfkc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

// Rotate the finite lists, exhausting unused first names before reusing any.
fn allocate(given: &str, family: &str, names: &[String], seed: usize) -> String {
    let used: BTreeSet<_> = names.iter().map(|n| fold(n)).collect();
    let first: BTreeSet<_> = used
        .iter()
        .filter_map(|n| n.split_whitespace().next())
        .collect();
    let mut given = given.split_ascii_whitespace().collect::<Vec<_>>();
    let mut family = family.split_ascii_whitespace().collect::<Vec<_>>();
    let (i, j) = (seed % given.len(), (seed / given.len()) % family.len());
    given.rotate_left(i);
    family.rotate_left(j);
    given.sort_by_key(|s| first.contains(s.to_lowercase().as_str()));
    for surname in &family {
        for name in &given {
            let full = format!("{name} {surname}");
            if !used.contains(&fold(&full)) {
                return full;
            }
        }
    }
    // A displayed ID still disambiguates a fully exhausted catalogue.
    format!("{} {}", given[0], family[0])
}

pub(super) fn suggest(names: &[String], seed: usize) -> String {
    allocate(GIVEN, FAMILY, names, seed)
}

fn system_label(id: &str, label: &str) -> bool {
    if !["-lead-", "-member-"].iter().any(|sep| {
        label
            .rsplit_once(sep)
            .is_some_and(|(project, uid)| !project.is_empty() && !uid.is_empty())
    }) {
        return false;
    }
    (u64::from_str_radix(&sha256_hex(label)[..12], 16).unwrap() + 1).to_string() == id
}

pub(super) fn insert(db: &Connection, id: &str, label: &str) -> rusqlite::Result<()> {
    let custom = label
        .chars()
        .filter(|c| !unsafe_char(*c))
        .collect::<String>();
    let (display, origin) = if custom.trim().is_empty() || system_label(id, label) {
        let names = db
            .prepare("SELECT display_name FROM person_profiles")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let seed = db.query_row("SELECT random()", [], |r| r.get::<_, i64>(0))? as usize;
        (suggest(&names, seed), "generated")
    } else {
        (custom.trim().to_string(), "custom")
    };
    db.execute("INSERT INTO person_profiles(agent,identity,display_name,origin,revision) VALUES(?1,lower(hex(randomblob(16))),?2,?3,1)",params![id,display,origin])?;
    Ok(())
}

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "person_profiles")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE person_profiles(agent TEXT PRIMARY KEY,identity TEXT UNIQUE NOT NULL,
         display_name TEXT NOT NULL,origin TEXT NOT NULL,revision INTEGER NOT NULL);
         CREATE TABLE person_receipts(request_id TEXT PRIMARY KEY,digest TEXT NOT NULL,reply TEXT NOT NULL,created_ms INTEGER NOT NULL);
         CREATE TABLE person_signatures(kind TEXT NOT NULL,seq INTEGER NOT NULL,agent TEXT NOT NULL,
             display_name TEXT NOT NULL,PRIMARY KEY(kind,seq));
         CREATE TRIGGER person_report AFTER INSERT ON submissions
             WHEN new.destination='0' AND new.project_name IS NOT NULL AND new.sender!='0' BEGIN
             INSERT INTO person_signatures SELECT 'report',new.id,agent,display_name
               FROM person_profiles WHERE agent=new.sender;
         END;
         CREATE TRIGGER person_secretary AFTER INSERT ON secretary_messages
             WHEN new.origin='secretary' BEGIN
             INSERT INTO person_signatures SELECT 'secretary',new.seq,agent,display_name
               FROM person_profiles WHERE agent=(SELECT agent FROM secretary_service WHERE slot=1);
         END;"
    )?;
    let mut rows = tx
        .prepare("SELECT id,name FROM agents ORDER BY id")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.sort_by_key(|(id, label)| system_label(id, label));
    for (id, label) in rows {
        insert(&tx, &id, &label)?;
    }
    insert(&tx, &work::secretary_id(&tx)?, "")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::PEOPLE_WRITER; 2],
    )?;
    tx.commit()
}

// The original report signature is shared with readers of that project.
// Keep the private identity and instance binding under a separate key so it
// survives both the secretary cursor and subsequent reuse of an Agent ID.
pub(super) fn sign_work_report(db: &Connection, id: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO person_signatures(kind,seq,agent,display_name)
        SELECT 'work-report:' || n.identity || ':' || i.uid,s.id,n.agent,n.display_name
        FROM submissions s JOIN project_instances i ON i.project=s.project_name
        JOIN person_profiles n ON n.agent=s.sender
        WHERE s.id=? AND s.destination='0'",
        [id],
    )?;
    Ok(())
}

// The default hire labels stay on the appointment after a leadership
// change. Only the current assignment determines who leads the project.
pub(super) fn resident_role(leader: bool, hired: &str) -> &str {
    if leader {
        "leader"
    } else {
        match hired {
            "" | "peer" | "leader" => "member",
            custom => custom,
        }
    }
}

fn profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let role = match row.get::<_, Option<String>>(5)? {
        Some(role) => role,
        None => resident_role(false, &row.get::<_, String>(6)?).to_owned(),
    };
    Ok(
        json!({"id":row.get::<_,String>(0)?,"display_name":row.get::<_,String>(1)?,
        "identity":row.get::<_,String>(2)?,"origin":row.get::<_,String>(3)?,"revision":row.get::<_,i64>(4)?,
        "role":role}),
    )
}

// A person may lead one on-demand project and be a member of another.
// Show the highest responsibility once, independent of project sort order.
const SELECT:&str="WITH appointments AS (
    SELECT seat.key AS agent, max(json_extract(b.body,'$.leader')=seat.key) AS leads
    FROM work_boards b JOIN projects project ON project.name=b.project,
        json_each(b.body,'$.seats') seat
    WHERE json_extract(b.body,'$.enabled') AND project.status='active'
    GROUP BY seat.key)
    SELECT p.agent,p.display_name,p.identity,p.origin,p.revision,
    CASE WHEN p.agent=(SELECT agent FROM secretary_service WHERE slot=1) THEN 'secretary'
    WHEN p.agent=(SELECT agent FROM director_manager WHERE slot=1 AND (json_type(policy,'$.expires_ms') IS NULL OR (json_type(policy,'$.expires_ms')='integer' AND json_extract(policy,'$.expires_ms')>CAST(unixepoch('subsec')*1000 AS INTEGER)))) THEN 'manager'
    WHEN pm.is_leader=1 OR a.leads=1 THEN 'leader'
    WHEN pm.agent_id IS NOT NULL THEN NULL
    WHEN a.agent IS NOT NULL THEN 'member' ELSE 'agent' END,pm.role
    FROM person_profiles p LEFT JOIN project_members pm ON pm.agent_id=p.agent
    LEFT JOIN appointments a ON a.agent=p.agent";

fn by_id(db: &Connection, id: &str) -> Result<Value> {
    db.query_row(&format!("{SELECT} WHERE p.agent=?"), [id], profile)
        .optional()?
        .ok_or_else(|| Error::NotFound("agent_not_found".into()))
}

pub(super) fn matches(db: &Connection, query: &str) -> Result<Vec<Value>> {
    let mut all = db
        .prepare(&format!("{SELECT} ORDER BY CAST(p.agent AS INTEGER)"))?
        .query_map([], profile)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let needle = fold(query);
    if needle.is_empty() {
        return Ok(all);
    }
    let id = needle.trim_start_matches('#');
    if id.bytes().all(|b| b.is_ascii_digit()) {
        all.retain(|row| row["id"] == id);
        return Ok(all);
    }
    let exact = all
        .iter()
        .any(|p| fold(p["display_name"].as_str().unwrap()) == needle);
    all.retain(|p| {
        let name = fold(p["display_name"].as_str().unwrap());
        if exact {
            name == needle
        } else {
            name.split_whitespace().next() == Some(&needle)
        }
    });
    Ok(all)
}

pub(super) fn execute(
    db: &mut Connection,
    req: Value,
    installed: Option<&[&str]>,
) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    let action = name(req.get("action"), "missing_action")?;
    if action == "availability" {
        return Ok(ControlOutcome::plain(work::availability::snapshot(
            &tx, &req, installed,
        )?));
    }
    if matches!(action, "list" | "resolve") {
        let query = if action == "resolve" {
            name(req.get("query"), "missing_person")?
        } else {
            ""
        };
        let people = matches(&tx, query)?;
        return Ok(ControlOutcome::plain(
            json!({"capabilities":["people.v1","people.availability.v1"],"ambiguous":people.len()>1 && action=="resolve","people":people}),
        ));
    }
    if !matches!(action, "preview_rename" | "rename") {
        return invalid("invalid_people_action");
    }
    let id = name(req.get("id"), "missing_id")?;
    let display = name(req.get("display_name"), "invalid_display_name")?;
    if display.chars().any(unsafe_char)
        || display.trim().is_empty()
        || display.trim().chars().count() > 64
    {
        return invalid("invalid_display_name");
    }
    let display = display.trim();
    let current = by_id(&tx, id)?;
    if action == "preview_rename" {
        return Ok(ControlOutcome::plain(
            json!({"current":current,"apply":{"action":"rename","id":id,"identity":current["identity"],"revision":current["revision"],"display_name":display}}),
        ));
    }
    let request = name(req.get("request_id"), "missing_request_id")?;
    validate_request_id(request)?;
    if current["identity"] != req["identity"] {
        return conflict("stale_person_identity");
    }
    let digest = sha256_hex(&json!([id, req["identity"], req["revision"], display]).to_string());
    if let Some((old, reply)) = tx
        .query_row(
            "SELECT digest,reply FROM person_receipts WHERE request_id=?",
            [request],
            |r| Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?)),
        )
        .optional()?
    {
        check_request_match(&old, &digest)?;
        return Ok(ControlOutcome::plain(reply));
    }
    if current["revision"] != req["revision"] {
        return conflict("stale_person_revision");
    }
    tx.execute("UPDATE person_profiles SET display_name=?,origin='custom',revision=revision+1 WHERE agent=?",params![display,id])?;
    let reply =
        json!({"person":by_id(&tx,id)?,"previous":current["display_name"],"request_id":request});
    tx.execute(
        "INSERT INTO person_receipts VALUES(?,?,?,?)",
        params![request, digest, reply.to_string(), now_ms()],
    )?;
    tx.commit()?;
    Ok(ControlOutcome::plain(reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allocation_is_finite_and_prefers_unused_given_names() {
        assert!(
            GIVEN.split_whitespace().count() >= 200 && FAMILY.split_whitespace().count() >= 300
        );
        let names = vec!["Ethan Fox".into(), "Ada Fox".into()];
        assert_eq!(allocate("Ethan Ada", "Fox Chen", &names[..1], 0), "Ada Fox");
        assert_eq!(allocate("Ethan Ada", "Fox", &names, 0), "Ethan Fox");
    }
}
