//! Keep all service roots fenced while rebinding. The mailbox transaction
//! commits the new credentials and revocations together before any file is
//! made available. Retries use the same private batch and the same receipt.
use super::*;
use crate::store::{sha256_hex, validate_ai_agent_id};

type Agents = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    agent_id: String,
    token: String,
}

fn agents(db: &Connection) -> Result<Agents> {
    let mut st = db.prepare("SELECT id,token_hash FROM agents ORDER BY id")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let map = rows.collect::<rusqlite::Result<Agents>>()?;
    for id in map.keys() {
        validate_ai_agent_id(id)?;
    }
    Ok(map)
}

fn credentials(dir: &Path, ids: &Agents, expected: &str) -> Result<Agents> {
    let lease = StorageGuard::state_file(dir)?;
    if fs::read_dir(dir)?.count() != ids.len() {
        return Err("handover_credentials_changed".into());
    }
    let mut tokens = Agents::new();
    for id in ids.keys() {
        let name = format!("agent-{id}.json");
        let file = backup::private_file(&lease, &name, 1024)?;
        let record: Credential =
            serde_json::from_reader(file).map_err(|_| "handover_credentials_changed")?;
        if !valid_hex(&record.token, 64) || record.agent_id != *id {
            return Err("handover_credentials_changed".into());
        }
        tokens.insert(id.clone(), sha256_hex(&record.token));
    }
    if hash(&tokens)? != expected {
        return Err("handover_credentials_changed".into());
    }
    Ok(tokens)
}

fn rotate(db: &Connection, new: &Agents) -> Result<usize> {
    for (id, token_hash) in new {
        if db.execute(
            "UPDATE agents SET token_hash=?,pid=NULL,host_session_id=NULL,
                lifecycle_status=CASE WHEN lifecycle_status IN ('starting','running') THEN 'stopped'
                ELSE lifecycle_status END WHERE id=?",
            params![token_hash, id],
        )? != 1
        {
            return Err("handover_agent_changed".into());
        }
    }
    db.execute_batch("UPDATE session_nonces SET revoked=1;
        DELETE FROM director_devices;
        DELETE FROM conversation_devices;
        UPDATE git_grants SET revoked=1;
        UPDATE human_questions SET status='cancelled' WHERE kind IN ('git_merge','git_push') AND status='pending';
        UPDATE director_manager SET epoch=epoch+1,agent=NULL,policy='{}';
        UPDATE secretary_service SET version=version+1,policy='{}',bindings='{}';")?;
    db.execute_batch(
        "UPDATE staffing_delegations SET state='transferred',
        body=json_set(body,'$.state','transferred') WHERE state='active';
        UPDATE staffing_decisions SET state='manual',
        body=json_set(body,'$.state','manual','$.reason','transferred')
        WHERE state IN ('pending','unknown');",
    )?;
    // Retain the grant ledger for audit. A transferred backup must not
    // replay the former machine's authority or remaining model budget.
    db.execute(
        "UPDATE goal_grants SET state='transferred',
        body=json_set(body,'$.state','transferred','$.closed_ms',?) WHERE state='active'",
        [now_ms()],
    )?;
    db.execute("UPDATE git_operations SET state='revoked',revoked_ms=? WHERE state IN ('pending','approved')",[now_ms()])?;
    Ok(Store::fence_deliveries(db)?)
}

impl Session {
    fn prepare(&mut self, pause: &Pause) -> Result<()> {
        let mailbox = self.record.target.state.join("mailbox.sqlite3");
        let mut ids = inspect(&mailbox, agents)?.ok_or("restore_database_missing")?;
        let stage = private_stage(&self.dir, ".mpa-bind-")?;
        for (id, digest) in &mut ids {
            let token = mint_random_hex(32)?;
            *digest = sha256_hex(&token);
            backup::write_private(
                &stage.path().join(format!("agent-{id}.json")),
                &serde_json::to_vec(&json!({"agent_id":id,"token":token}))?,
            )?;
        }
        let batch = mint_random_hex(16)?;
        backup::publish(stage.path(), &self.dir.join(format!("bindings-{batch}")))?;
        self.record.activation = Some(json!({"agents":ids.len(),"credentials_sha256":hash(&ids)?,
            "protected_sha256":copy::unchanged(&self.record.target)?,
            "batch":batch,"host_mode_off":pause.host_mode_off,"static_roster":false,
            "delivery_adapters":false,"reauthorize":["devices","git","delivery","secretary","director","providers"]}));
        self.record.phase = Phase::Activating;
        self.save()
    }

    fn install(&self, p: &Pause, recipient: &str, proof: &str) -> Result<Value> {
        let r = &self.record;
        let roots = &r.target;
        let mut body = r.activation.clone().ok_or("handover_missing_preparation")?;
        let batch = body["batch"]
            .as_str()
            .filter(|id| valid_hex(id, 32))
            .ok_or("handover_invalid_batch")?;
        let stage = self.dir.join(format!("bindings-{batch}"));
        let dest = roots.state.join("credentials");
        let expected = body["credentials_sha256"]
            .as_str()
            .ok_or("handover_missing_credentials")?
            .to_owned();
        let mut db = maintenance::mailbox(roots)?;
        let ids = agents(&db)?;
        let receipt = match p.phase.as_str() {
            "isolated" => {
                p.require_isolated(roots, &r.id)?;
                let tokens = credentials(&stage, &ids, &expected)?;
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                require_settled(&tx)?;
                let revoked = rotate(&tx, &tokens)?;
                body["deliveries_requiring_review"] = json!(revoked);
                transition(&tx, &p.id, "isolated", "installing")?;
                let receipt = Receipt {
                    digest: r.digest.clone(),
                    recipient: recipient.into(),
                    proof: proof.into(),
                    body,
                };
                receipt.record(&tx, &p.id, "activated")?;
                tx.commit()?;
                receipt
            }
            "installing" if p.id == r.id => {
                p.check(roots, true)?;
                let receipt = Receipt::load(&db, &r.id, "activated")?;
                receipt.require(&r.digest, recipient, proof)?;
                receipt
            }
            _ => return Err("handover_phase_changed".into()),
        };
        let current = agents(&db)?;
        if hash(&current)? != expected {
            return Err("handover_credentials_changed".into());
        }
        if !directory(&dest)? {
            credentials(&stage, &current, &expected)?;
            backup::publish(&stage, &dest)?;
            self.lease.sync_all()?;
        }
        credentials(&dest, &current, &expected)?;
        if receipt.body["protected_sha256"] != copy::unchanged(roots)? {
            return Err("restore_copy_changed".into());
        }
        require_settled(&db)?;
        maintenance::remove_markers(roots)?;
        transition(&db, &r.id, "installing", "released")?;
        Ok(receipt.body)
    }
}

pub async fn activate(dest: &Path, bundle: &Path, digest: &str, proof: &str) -> Result<Value> {
    let mut package = Package::open(bundle, Some(digest))?;
    package.check()?;
    let mut session = Session::open(backup::destination(dest, &[&bundle.canonicalize()?])?)?;
    if session.record.digest != digest {
        return Err("handover_digest_mismatch".into());
    }
    if session.record.phase == Phase::Abandoned {
        return Err("handover_abandoned".into());
    }
    let pause = &package.manifest.source["maintenance"];
    if pause["phase"] != "paused" {
        return Err("handover_not_paused".into());
    }
    let recipient = session.verify_transfer(pause, proof)?;
    match session.record.phase {
        Phase::Isolated => {
            session.run(&mut package).await?;
        }
        Phase::Activating => {}
        Phase::Active => return Ok(serde_json::to_value(session.record)?),
        _ => return Err("handover_not_verified".into()),
    }
    let roots = session.record.target.clone();
    let guard = leased(&roots)?;
    let receipt = if let Some(p) = &guard.report.maintenance {
        if p.phase == "isolated" {
            p.require_isolated(&roots, &session.record.id)?;
            let checksum = copy::checksum(&roots, &mut Facts::default())?;
            if Some(&checksum) != session.record.copy_sha256.as_ref() {
                return Err("restore_copy_changed".into());
            }
            if session.record.phase == Phase::Isolated {
                session.prepare(p)?;
            }
        }
        session.install(p, &recipient, proof)?
    } else {
        // A process may have exited after the final database commit and
        // before the journal rename. Do not rotate credentials twice.
        if session.record.phase != Phase::Activating {
            return Err("handover_phase_changed".into());
        }
        inspect(&roots.state.join("mailbox.sqlite3"), |db| {
            let receipt = Receipt::load(db, &session.record.id, "activated")?;
            receipt.require(digest, &recipient, proof)?;
            Ok(receipt.body)
        })?
        .ok_or("restore_database_missing")?
    };
    session.record.phase = Phase::Active;
    session.record.activation = Some(receipt);
    session.save()?;
    Ok(serde_json::to_value(session.record)?)
}
