//! Only a provider can declare support or authorize a candidate. A knowledge
//! revision, an imported baseline and a caller-supplied sample are not sources.
use super::*;

#[derive(Serialize)]
struct Grant {
    link: String,
    provider: String,
    consumer: String,
    kind: String,
    source: String,
    revision: i64,
    fields: Value,
    step: Option<String>,
    environment: Option<String>,
    input: Option<String>,
    expires: i64,
}

fn purpose(kind: &str) -> Result<&'static str> {
    match kind {
        "supported" => Ok("receipt"),
        "candidate" => Ok("development"),
        _ => invalid(INVALID),
    }
}

fn fields(kind: &str, requested: &Value) -> Result<BTreeSet<String>> {
    let mut selected = BTreeSet::new();
    for field in requested
        .as_array()
        .ok_or_else(|| Error::Request(INVALID.into()))?
    {
        let Some(key) = field.as_str() else {
            return invalid(INVALID);
        };
        if !(key == "digest" || kind == "supported" && key == "revision")
            || !selected.insert(key.to_owned())
        {
            return invalid(INVALID);
        }
    }
    if selected.is_empty() {
        return invalid(INVALID);
    }
    Ok(selected)
}

// Both the grant and the local readiness view must inspect the very
// same current frozen inputs. The composition never leaves this module.
pub(super) fn candidate(
    db: &Connection,
    provider: &str,
    b: &Board,
    o: &Order,
) -> Result<(String, String, Value)> {
    let group = o.integration.as_ref().ok_or_else(unavailable)?;
    if o.parent.is_some()
        || !o.owner_verified
        || !b.leader(&o.owner)
        || o.planning
        || o.hold
        || o.approval
        || !matches!(
            o.state.as_str(),
            "READY" | "WAITING" | "RUNNING" | "SUBMITTED"
        )
        || b.dispatch.reason(o).is_some()
        || !o.issues.is_empty()
        || group["kind"] != "goal"
        || group["state"] != "ready"
        || o.dispatch_scope.as_ref().is_some_and(|s| s.local_only)
        || promotion::head(db, provider)?["local_only"] == true
    {
        return Err(unavailable());
    }
    composition::check_input(db, provider, b, o)?;
    let snapshot = snapshots::record(db, provider, field(group, "snapshot_id")?)?;
    if snapshot.purpose != "integration" || snapshot.source.evidence["composition"] != group["id"] {
        return Err(unavailable());
    }
    // Pin the frozen inputs and resolution choices even if two selections
    // happen to produce the same tree. Only digest is ever projected.
    let composition = composition::inspect(db, provider, field(group, "id")?)?;
    Ok((snapshot.id, snapshot.root, composition))
}

impl Grant {
    fn material(&self, db: &Connection, b: &Board) -> Result<Value> {
        if self.kind == "supported" {
            let release = delivery::handoff::supported(db, &self.provider, &self.source)?;
            if release["revision"] != self.revision {
                return Err(unavailable());
            }
            return Ok(release);
        }
        let o = &b.orders[b.index(&self.source)?];
        if o.version != self.revision as u64 {
            return Err(unavailable());
        }
        let (id, root, composition) = candidate(db, &self.provider, b, o)?;
        if self.input.as_deref() != Some(root.as_str()) {
            return Err(unavailable());
        }
        Ok(json!({"snapshot_id":id,"digest":root,
            "inputs":sha256_hex(&json!([composition["plan"],composition["resolutions"]]).to_string())}))
    }

    fn proof(&self, link: &Value, material: &Value) -> String {
        sha256_hex(&json!([self, link, material]).to_string())
    }
}

pub(super) fn publish(
    db: &Connection,
    p: &ProjectRecord,
    scope: &str,
    b: &Board,
    r: &Value,
) -> Result<String> {
    let source = &r["source"];
    let kind = field(source, "kind")?;
    let purpose = purpose(kind)?;
    let relation = field(r, "relation")?;
    let reference = live(db, relation, scope).map_err(hidden)?;
    if reference["to"] != scope || p.snapshot_id.is_none() {
        return Err(unavailable());
    }
    let consumer = field(&reference, "from")?;
    let link = adoption::authorized(db, consumer, relation, purpose)?;
    let (_, recipient) = active(db, consumer).map_err(hidden)?;
    let expires = integer(
        r.get("expires_ms"),
        now_ms() + 1,
        positive(&link, "expires_ms")?,
        INVALID,
    )?;
    let mut grant = Grant {
        link: relation.into(),
        provider: scope.into(),
        consumer: consumer.into(),
        kind: kind.into(),
        fields: json!(fields(kind, &r["fields"])?),
        expires,
        source: String::new(),
        revision: 0,
        step: None,
        environment: None,
        input: None,
    };
    if kind == "supported" {
        only(source, &["kind", "delivery_id", "revision"])?;
        grant.source = field(source, "delivery_id")?.into();
        grant.revision = positive(source, "revision")?;
    } else {
        only(
            source,
            &[
                "kind",
                "order_id",
                "order_version",
                "snapshot_id",
                "recipient",
                "environment",
                "input_digest",
            ],
        )?;
        let target = &source["recipient"];
        only(
            target,
            &[
                "expected_instance",
                "version",
                "order_id",
                "order_version",
                "owner",
            ],
        )?;
        grant.step = Some(step_digest(db, consumer, &recipient, target).map_err(hidden)?);
        grant.source = field(source, "order_id")?.into();
        grant.revision = positive(source, "order_version")?;
        grant.environment = Some(digest(source, "environment")?);
        grant.input = Some(digest(source, "input_digest")?);
    }
    let material = grant.material(db, b).map_err(hidden)?;
    if kind == "candidate" && material["snapshot_id"] != field(source, "snapshot_id")? {
        return Err(unavailable());
    }
    if kind == "supported" && material["version"] != link["applies_to"] {
        return Err(unavailable());
    }
    let id = format!("VE-{}", mint_random_hex(16)?);
    let proof = grant.proof(&link, &material);
    let now = now_ms();
    if expires <= now {
        return Err(unavailable());
    }
    db.execute(
        "INSERT INTO version_evidence(id,link,provider,consumer,kind,source,revision,fields,
            proof,step_digest,environment,input_digest,created_ms,expires_ms)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            id,
            relation,
            scope,
            consumer,
            kind,
            grant.source,
            grant.revision,
            grant.fields.to_string(),
            proof,
            grant.step,
            grant.environment,
            grant.input,
            now,
            expires
        ],
    )?;
    Ok(id)
}

pub(super) fn project(db: &Connection, scope: &str, step: &str, source: &Value) -> Result<Value> {
    let kind = field(source, "kind")?;
    let purpose = purpose(kind)?;
    let id = field(source, "id")?;
    let selected = fields(kind, &source["fields"])?;
    let (grant,proof) = db.query_row(
        "SELECT link,provider,source,revision,fields,step_digest,environment,input_digest,expires_ms,proof
         FROM version_evidence WHERE consumer=? AND id=? AND kind=? AND invalid IS NULL AND expires_ms>?",
        params![scope,id,kind,now_ms()], |row| Ok((Grant{
            link:row.get(0)?,provider:row.get(1)?,consumer:scope.into(),kind:kind.into(),
            source:row.get(2)?,revision:row.get(3)?,fields:stored_json(row.get(4)?)?,
            step:row.get(5)?,environment:row.get(6)?,input:row.get(7)?,expires:row.get(8)?,
        },row.get::<_,String>(9)?)),
    ).optional()?.ok_or_else(unavailable)?;
    if kind == "candidate" {
        only(
            source,
            &["kind", "id", "fields", "environment", "input_digest"],
        )?;
        if grant.step.as_deref() != Some(step)
            || grant.environment.as_deref() != source["environment"].as_str()
            || grant.input.as_deref() != source["input_digest"].as_str()
        {
            return Err(unavailable());
        }
    } else {
        only(source, &["kind", "id", "fields"])?;
    }
    let link = adoption::authorized(db, scope, &grant.link, purpose)?;
    if link["to"] != grant.provider || !selected.is_subset(&fields(kind, &grant.fields)?) {
        return Err(unavailable());
    }
    let (p, b) = active(db, &grant.provider).map_err(hidden)?;
    if p.snapshot_id.is_none() {
        return Err(unavailable());
    }
    let material = grant.material(db, &b).map_err(hidden)?;
    if proof != grant.proof(&link, &material) || grant.expires <= now_ms() {
        return Err(unavailable());
    }
    let mut entry = json!({});
    for key in &selected {
        entry[key] = material[key].clone();
    }
    Ok(
        json!({"entry":entry,"source":{"relation":grant.link,"provider_instance":grant.provider,
        "consumer_instance":scope,"module":link["module"],"applies_to":link["applies_to"],
        "purpose":purpose,"expires_ms":grant.expires}}),
    )
}
