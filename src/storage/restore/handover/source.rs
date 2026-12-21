use super::*;

impl StorageGuard {
    /// Recheck the actual stopped source under all three leases. An offline
    /// package from an older writer has no authority to retire an instance.
    pub fn retire(roots: &Roots, bundle: &Path, digest: &str, recipient: &str) -> Result<Value> {
        keys::recipient_key(recipient, digest)?;
        let mut package = Package::open(bundle, Some(digest))?;
        package.check()?;
        let guard = leased(roots)?;
        let p = guard
            .report
            .maintenance
            .as_ref()
            .ok_or("handover_not_paused")?;
        if p.phase == "retired" {
            p.check(roots, false)?;
            let db = maintenance::mailbox(roots)?;
            let prior = Receipt::load(&db, &p.id, "retired")?;
            if prior.digest != digest || prior.recipient != recipient {
                return Err("handover_retired".into());
            }
            return Ok(prior.body);
        }
        p.require_paused(roots)?;
        if p.transfer_key.is_none() {
            return Err("handover_no_source_key".into());
        }
        if inspect(&roots.state.join("mailbox.sqlite3"), |db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM handover_receipts WHERE id=? AND kind='returned')",
                [&p.id],
                |r| r.get::<_, bool>(0),
            )?)
        })? == Some(true)
        {
            return Err("handover_repause_required".into());
        }
        let manifest = &package.manifest;
        let mut facts = inventory::collect(&guard.report, roots)?;
        // A package made before migration counts were split can contain
        // the complete preflight report. Accept only an exact match either way.
        if serde_json::to_value(&guard.report)? != manifest.source
            && facts.backup_source(&guard.report)? != manifest.source
        {
            return Err("handover_source_changed".into());
        }
        // Include late edits to dirty worktrees and new WAL frames, even if
        // row counts, project identities and the visible refs did not change.
        if files::capture(roots, &mut io::sink(), &mut facts)? != manifest.entries
            || facts != manifest.facts
        {
            return Err("handover_source_changed".into());
        }
        let mut db = maintenance::mailbox(roots)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        require_settled(&tx)?;
        transition(&tx, &p.id, "paused", "retired")?;
        let proof = keys::retire(roots, p, digest, recipient)?;
        let receipt = Receipt {
            digest: digest.into(),
            recipient: recipient.into(),
            body: json!({"id":p.id,"phase":"retired","digest":digest,"recipient":recipient,"proof":proof}),
            proof,
        };
        receipt.record(&tx, &p.id, "retired")?;
        tx.commit()?;
        Ok(receipt.body)
    }

    pub fn withdraw(roots: &Roots, id: &str, proof: &str) -> Result<Value> {
        let guard = leased(roots)?;
        let p = guard
            .report
            .maintenance
            .as_ref()
            .ok_or("handover_not_retired")?;
        if p.id != id || !matches!(p.phase.as_str(), "retired" | "paused") {
            return Err("handover_not_retired".into());
        }
        p.check(roots, false)?;
        let mut db = maintenance::mailbox(roots)?;
        let tx = db.transaction()?;
        let source = Receipt::load(&tx, id, "retired")?;
        keys::verify_return(&source, proof)?;
        if p.phase == "paused" {
            let prior = Receipt::load(&tx, id, "returned")?;
            prior.require(&source.digest, &source.recipient, proof)?;
            return Ok(prior.body);
        }
        transition(&tx, id, "retired", "paused")?;
        let receipt = Receipt {
            digest: source.digest,
            recipient: source.recipient,
            proof: proof.into(),
            body: json!({"id":id,"phase":"paused","writable":false}),
        };
        receipt.record(&tx, id, "returned")?;
        tx.commit()?;
        Ok(receipt.body)
    }
}

pub fn abandon(dest: &Path, proof: &str) -> Result<Value> {
    let mut session = Session::open(backup::destination(dest, &[])?)?;
    let r = &session.record;
    if !matches!(
        r.phase,
        Phase::Isolated | Phase::Activating | Phase::Abandoned
    ) {
        return Err("handover_started".into());
    }
    let source = &r.audit.as_ref().ok_or("handover_not_verified")?["maintenance"];
    let recipient = session.verify_transfer(source, proof)?;
    // A missing snapshot or Hub may be the very reason to withdraw. Keep
    // the same three leases, root checks and intact isolation markers.
    let guard = locked_roots(&r.target)?;
    let p = guard
        .report
        .maintenance
        .as_ref()
        .ok_or("handover_started")?;
    if p.id != r.id || !matches!(p.phase.as_str(), "isolated" | "abandoned") {
        return Err("handover_started".into());
    }
    p.check(&r.target, false)?;
    let mut db = maintenance::mailbox(&r.target)?;
    let receipt = if p.phase == "isolated" {
        let tx = db.transaction()?;
        transition(&tx, &p.id, "isolated", "abandoned")?;
        let receipt = Receipt {
            digest: r.digest.clone(),
            recipient,
            proof: proof.into(),
            body: json!({"phase":"abandoned","id":p.id}),
        };
        receipt.record(&tx, &p.id, "abandoned")?;
        tx.commit()?;
        receipt
    } else {
        let prior = Receipt::load(&db, &p.id, "abandoned")?;
        prior.require(&r.digest, &recipient, proof)?;
        prior
    };
    // The receipt cannot be disclosed until this target has permanently
    // given up the right to activate. No path removes the target markers.
    if session.record.phase != Phase::Abandoned {
        session.record.phase = Phase::Abandoned;
        session.record.activation = None;
        session.record.return_proof = Some(session.sign_return(&receipt)?);
        session.save()?;
    }
    Ok(serde_json::to_value(session.record)?)
}
