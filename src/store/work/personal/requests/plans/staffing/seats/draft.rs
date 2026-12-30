//! Each segment appends at most one immutable roster revision. Discovery,
//! pinned resolutions and segment receipts belong to that exact revision.
use super::*;

pub(super) struct Draft {
    pub id: String,
    pub rev: i64,
    pub source: String,
    pub kind: String,
    pub item: i64,
    pub identity: String,
    pub session: String,
    pub parent: String,
    pub uid: String,
    pub op: String,
    pub root: Option<String>,
    pub seats: Vec<Value>,
    pub phase: String,
    pub data: Value,
    pub discovery: Value,
    pub missing: Value,
    pub digest: String,
}

impl Draft {
    pub fn load(db: &Connection, source: &str, kind: &str, item: i64) -> Result<Option<Self>> {
        Ok(db.query_row("SELECT draft_ref,draft_revision,identity,session,parent_turn,instance,
            operation_id,root_question_id,seats,phase,selections,discovery,coalesce(missing,'null'),patch_digest
            FROM staffing_drafts WHERE source_id=? AND op_kind=? AND item=? ORDER BY draft_revision DESC LIMIT 1",
            params![source,kind,item], |row| Ok(Self {
                id:row.get(0)?,rev:row.get(1)?,source:source.into(),kind:kind.into(),item,
                identity:row.get(2)?,session:row.get(3)?,parent:row.get(4)?,uid:row.get(5)?,
                op:row.get(6)?,root:row.get(7)?,seats:entries(&stored_json(row.get(8)?)?).to_vec(),
                phase:row.get(9)?,data:stored_json(row.get(10)?)?,discovery:stored_json(row.get(11)?)?,
                missing:stored_json(row.get(12)?)?,digest:row.get(13)?
            })).optional()?)
    }

    pub fn for_card(db: &Connection, q: &Value) -> Result<Self> {
        let (source, kind, item) = mapping(db, q)?;
        Self::load(db, &source, &kind, item)?
            .filter(|d| {
                q["draft_ref"] == d.id
                    && q["draft_revision"] == d.rev
                    && q["operation_id"] == d.op
                    && q["effect"]["target"]["instance"]
                        .as_str()
                        .is_none_or(|id| id == d.uid)
                    && d.root.as_deref() == q["root_question_id"].as_str()
            })
            .ok_or_else(|| Error::Conflict("stale_staffing_draft".into()))
    }

    pub fn append(&mut self, db: &Connection, digest: &str) -> Result<()> {
        self.rev += 1;
        self.digest = digest.to_owned();
        self.discovery = json!({});
        self.missing = json!([]);
        self.data["receipts"] = json!({});
        if db.execute("INSERT INTO staffing_drafts(draft_ref,draft_revision,source_id,op_kind,item,
            identity,session,audience,parent_turn,instance,operation_id,root_question_id,format,phase,
            seats,missing,selections,discovery,patch_digest,created_ms)
            SELECT ?1,?2,?3,?4,?5,?6,?7,'human:0',?8,?9,?10,?11,?12,?13,?14,NULL,?15,'{}',?16,?17
            WHERE ?2=1+coalesce((SELECT max(draft_revision) FROM staffing_drafts WHERE draft_ref=?1),0)",
            params![self.id,self.rev,self.source,self.kind,self.item,self.identity,self.session,self.parent,
                self.uid,self.op,self.root,FORMAT,self.phase,json!(self.seats).to_string(),self.data.to_string(),self.digest,now_ms()])?!=1 {
            return conflict("stale_staffing_draft")
        }
        Ok(())
    }

    pub fn save(&self, db: &Connection) -> Result<()> {
        if db.execute("UPDATE staffing_drafts SET phase=?,root_question_id=?,missing=?,selections=?,discovery=?
            WHERE draft_ref=? AND draft_revision=? AND patch_digest=?",
            params![self.phase,self.root,self.missing.as_array().map(|_|self.missing.to_string()),self.data.to_string(),self.discovery.to_string(),self.id,self.rev,self.digest])?!=1 {
            return conflict("stale_staffing_draft")
        }
        Ok(())
    }

    pub fn patch(&mut self, call: &Call<'_>, platform: &Value) -> Result<Vec<Value>> {
        let mut touched = BTreeSet::new();
        let mut added = vec![];
        let mut used = self
            .seats
            .iter()
            .filter_map(|s| s["name"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        used.extend(
            entries(&self.data["exclude"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        let report = availability::snapshot(
            call.db,
            &json!({"project":self.data["project"],"expected_instance":self.uid}),
            Some(&installed(platform)),
        )?;
        let rows = entries(&report["people"]);
        used.extend(
            rows.iter()
                .filter_map(|s| s["display_name"].as_str().map(str::to_owned)),
        );
        for p in entries(&call.args["seats"]) {
            let op = field(p, "op")?;
            match op {
                "keep" | "remove" => strict(p, &["op", "seat_ref"])?,
                "update" => strict(p, &["op", "seat_ref", "role", "title", "runtime"])?,
                "add" => strict(
                    p,
                    &[
                        "op",
                        "source",
                        "person_ref",
                        "name",
                        "role",
                        "title",
                        "runtime",
                    ],
                )?,
                _ => return invalid("invalid_seat_operation"),
            }
            if (op == "add" || p.get("role").is_some())
                && !matches!(p["role"].as_str(), Some("leader" | "member"))
            {
                return invalid("invalid_seat_role");
            }
            if p.get("title").is_some() && !valid_name(field(p, "title")?) {
                return invalid("invalid_seat_title");
            }
            if op == "add" || p.get("runtime").is_some() {
                validate_runtime(&p["runtime"])?;
                if p["runtime"]["candidate_ref"].is_string() {
                    // The only reusable candidate is the exact answer on the
                    // same immutable seat. A lookup or sibling list is not authority.
                    let prev = self.seats.iter().find(|s| s["seat_ref"] == p["seat_ref"]);
                    if prev.is_none_or(|s| {
                        !s["runtime"]["selected_card"].is_string()
                            || ["candidate_ref", "choice_list_version"]
                                .iter()
                                .any(|k| s["runtime"][*k] != p["runtime"][*k])
                    }) {
                        return conflict("choice_conflict");
                    }
                }
            }
            if op == "add" {
                let id = mint_random_hex(16)?;
                let mut s = json!({"seat_ref":id,"role":p["role"],"title":p["title"],"source":p["source"],"runtime":p["runtime"]});
                match field(p, "source")? {
                    "hire" if p.get("person_ref").is_none() && p["runtime"]["policy"] != "keep" => {
                        let identity = mint_random_hex(16)?;
                        let seed = u64::from_str_radix(&sha256_hex(&identity)[..12], 16).unwrap();
                        let name = if p.get("name").is_some() {
                            field(p, "name")?.to_owned()
                        } else {
                            people::suggest(&used, seed as usize)
                        };
                        if !valid_name(&name)
                            || used.iter().any(|n| people::fold(n) == people::fold(&name))
                        {
                            return invalid("conflicting_person_name");
                        }
                        s["person_ref"] = json!(identity);
                        s["generated"] = json!(p.get("name").is_none());
                        s["name"] = json!(name);
                        used.push(name);
                    }
                    "transfer" if p.get("name").is_none() => {
                        let person = transfer(rows, field(p, "person_ref")?, &self.data)?;
                        s["name"] = person["display_name"].clone();
                        s["person_ref"] = person["identity"].clone();
                        if p["runtime"]["policy"] == "keep" {
                            let pin = profile::record(call.db, field(person, "identity")?)?
                                ["binding"]
                                .clone();
                            if !pin.is_object() {
                                return invalid("missing_person_binding");
                            }
                            s["binding"] = pin;
                        }
                    }
                    _ => return invalid("invalid_seat_source"),
                }
                added.push(json!({"seat_ref":id,"person_ref":s["person_ref"],"name":s["name"]}));
                self.seats.push(s);
                continue;
            }
            let id = field(p, "seat_ref")?;
            if !touched.insert(id) {
                return invalid("duplicate_seat_ref");
            }
            let Some(i) = self.seats.iter().position(|s| s["seat_ref"] == id) else {
                return invalid("unknown_seat_ref");
            };
            if op == "remove" {
                self.seats.remove(i);
                self.data["pins"].as_object_mut().unwrap().remove(id);
            } else if op == "update" {
                for k in ["role", "title"] {
                    if let Some(v) = p.get(k) {
                        self.seats[i][k] = v.clone();
                    }
                }
                if let Some(runtime) = p.get("runtime") {
                    if runtime["candidate_ref"].is_string() {
                        continue;
                    }
                    if runtime["policy"] == "keep" {
                        if !self.data["pins"][id].is_object()
                            && !self.seats[i]["binding"].is_object()
                        {
                            return invalid("missing_seat_binding");
                        }
                    } else {
                        self.seats[i]["runtime"] = runtime.clone();
                        self.seats[i].as_object_mut().unwrap().remove("binding");
                        self.data["pins"].as_object_mut().unwrap().remove(id);
                    }
                }
            }
        }
        let mut distinct = BTreeSet::new();
        for s in &self.seats {
            if !distinct.insert(field(s, "person_ref")?) {
                return invalid("duplicate_seat_person");
            }
        }
        Ok(added)
    }
}

fn validate_runtime(r: &Value) -> Result<()> {
    match field(r, "policy")? {
        "default" | "keep" | "choose" => strict(r, &["policy"]),
        "set" if r.get("profile_id").is_some() => {
            strict(r, &["policy", "profile_id", "revision"])?;
            if !valid_name(field(r, "profile_id")?) || r["revision"].as_i64().is_none_or(|n| n < 1)
            {
                return invalid("invalid_seat_profile");
            }
            Ok(())
        }
        "set" if r.get("candidate_ref").is_some() => {
            strict(r, &["policy", "candidate_ref", "choice_list_version"])?;
            if !field(r, "candidate_ref")?.starts_with("cand-")
                || !valid_name(field(r, "choice_list_version")?)
            {
                return invalid("invalid_seat_candidate");
            }
            Ok(())
        }
        "set" => {
            strict(r, &["policy", "harness", "model", "account", "effort"])?;
            if r["model"].is_null() && r["harness"].is_null() {
                return invalid("missing_seat_constraints");
            }
            for k in ["harness", "model", "account", "effort"] {
                if r.get(k).is_some() && !valid_name(field(r, k)?) {
                    return invalid("invalid_seat_constraints");
                }
            }
            if let Some(h) = r["harness"].as_str() {
                HarnessKind::parse(h).map_err(|_| Error::Request("invalid_seat_harness".into()))?;
            }
            Ok(())
        }
        _ => invalid("invalid_seat_policy"),
    }
}

pub(super) fn transfer<'a>(rows: &'a [Value], identity: &str, data: &Value) -> Result<&'a Value> {
    rows.iter()
        .find(|p| {
            p["identity"] == identity
                && p["eligible"] == true
                && p["reason"] != "already_on_team"
                && p["active"].as_i64().unwrap_or(0) == 0
                && !entries(&data["exclude"])
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|e| matches_person(p, e))
        })
        .ok_or_else(|| Error::Conflict("selected_person_unavailable".into()))
}

pub(super) fn mapping(db: &Connection, q: &Value) -> Result<(String, String, i64)> {
    db.query_row("SELECT s.id,m.op_kind,m.item FROM dispatch_call_items m JOIN dispatch_sources s ON m.source_id=s.id
        JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session AND c.tool='chat_staffing'
        WHERE s.issuer='0' AND s.device='local' AND s.sealed=1 AND s.request=? AND s.audience=? AND s.session=?
        AND m.operation_id=? AND (m.question_id IS NULL OR m.question_id=?) AND m.protocol=2
        AND m.op_kind IN ('chat_staffing:seats','chat_staffing:hire','chat_staffing:transfer','chat_staffing:fill','chat_staffing:mixed')",
        params![field(q,"turn")?,field(&q["requester"],"identity")?,field(q,"session")?,field(q,"operation_id")?,field(q,"root_question_id")?],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or_else(||Error::Conflict("unbound_staffing_draft".into()))
}
