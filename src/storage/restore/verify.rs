use super::*;
use crate::orchestrator::git::local::Repo;

impl Session {
    pub(super) async fn verify(&self, manifest: &Manifest) -> Result<Value> {
        let roots = &self.record.target;
        StorageGuard::state_file(&self.dir.join("copy"))?;
        for root in Root::ALL {
            StorageGuard::state_file(root.path(roots))?;
        }
        let expected = self
            .record
            .copy_sha256
            .as_ref()
            .ok_or("restore_missing_checksum")?;
        let mut facts = Facts::default();
        if &copy::checksum(roots, &mut facts)? != expected {
            return Err("restore_copy_changed".into());
        }
        let guard = StorageGuard::acquire(
            &roots.state,
            Some(&roots.data),
            Some(&roots.memory),
            true,
            true,
        )?;
        let report = &guard.report;
        if &Roots::from(report) != roots
            || !report.missing.is_empty()
            || report.writable
            || !report
                .databases
                .iter()
                .eq(self.record.steps.iter().map(|s| &s.to))
        {
            return Err("restore_layout_mismatch".into());
        }
        report.require_format()?;
        report.require_workspaces()?;
        report
            .maintenance
            .as_ref()
            .ok_or("restore_missing_fence")?
            .require_isolated(roots, &self.record.id)?;
        let current = inventory::collect(report, roots)?;
        compare(manifest, &current, report)?;
        if manifest.facts.git_refs != facts.git_refs {
            return Err("restore_reference_mismatch".into());
        }
        let mut repos = 0;
        for key in facts.git_refs.keys() {
            let Some((base, "HEAD")) = inventory::git_path(key) else {
                continue;
            };
            let repo = Repo::open(&roots.data.join(base))?;
            repo.git(&["fsck", "--full", "--no-dangling", "--no-progress"])
                .await
                .map_err(|_| format!("restore_git_corrupt: {base}"))?;
            repos += 1;
        }
        let mailbox = roots.state.join("mailbox.sqlite3");
        let (snapshots, commits, pending) = inspect(&mailbox, |db| {
            if db.query_row(
                "WITH required(uid,id) AS (SELECT uid,id FROM snapshot_pins
                 UNION SELECT uid,snapshot_id FROM snapshot_versions
                 UNION SELECT uid,baseline FROM snapshot_projects
                 UNION SELECT uid,head FROM snapshot_projects)
                 SELECT EXISTS(SELECT 1 FROM required
                 LEFT JOIN snapshot_operations o USING(uid,id) WHERE o.state IS NOT 'available')",
                [],
                |r| r.get::<_, bool>(0),
            )? {
                return Err("restore_broken_pin".into());
            }
            let mut all = BTreeMap::new();
            for (uid, items) in &current.snapshots {
                let mut group = vec![];
                for id in items.keys() {
                    group.push(crate::store::snapshot_record(db, uid, id)?);
                }
                all.insert(uid.clone(), group);
            }
            let commits = Store::legacy_hub_commits(db)?;
            Ok((all, commits, pending(db)?))
        })?
        .ok_or("restore_database_missing")?;
        let paths = ManagedPaths {
            data_root: roots.data.clone(),
        };
        let mut checked_commits = 0;
        for (project, oids) in commits {
            let repo = Repo::open(&paths.hub_git_dir(&project)?)?;
            let ids: Vec<_> = oids.iter().map(String::as_str).collect();
            if ids
                .iter()
                .any(|oid| !valid_hex(oid, 40) && !valid_hex(oid, 64))
            {
                return Err("restore_invalid_commit".into());
            }
            // Bounded argument lists. A missing, non-commit or ambiguous
            // object cannot substitute for the exact recorded commit.
            for batch in ids.chunks(128) {
                let mut args = vec!["rev-list", "--no-walk=unsorted"];
                args.extend_from_slice(batch);
                if !repo
                    .git(&args)
                    .await
                    .is_ok_and(|out| out.lines().eq(batch.iter().copied()))
                {
                    return Err(format!("restore_missing_commit: {project}").into());
                }
                checked_commits += batch.len();
            }
        }
        for (uid, items) in &snapshots {
            crate::snapshot::verify_restore(&roots.data.join("snapshots"), uid, items).await?;
        }
        if &copy::checksum(roots, &mut Facts::default())? != expected {
            return Err("restore_copy_changed".into());
        }
        Ok(
            json!({"writable":false, "projects":current.projects, "records":current.records,
            "counts":report.counts, "checked_repositories":repos,"checked_refs":facts.git_refs.len(),
            "checked_commits":checked_commits,"pending":pending,
            "checked_snapshots":current.snapshots,"rebind":manifest.facts.rebind,
            "external":manifest.facts.external,"maintenance":report.maintenance,
            "source_pause":manifest.source["maintenance"]["id"],
            "requires_handover":true}),
        )
    }
}

fn compare(manifest: &Manifest, current: &Facts, report: &Report) -> Result<()> {
    let old = &manifest.facts;
    if current.snapshots != old.snapshots || current.projects.len() != old.projects.len() {
        return Err("restore_inventory_mismatch".into());
    }
    for (name, expected) in &old.projects {
        let actual = current
            .projects
            .get(name)
            .ok_or("restore_project_missing")?;
        for key in ["uid", "status", "automatic", "enabled"] {
            if key == "uid" && expected[key].is_null() {
                continue;
            }
            if actual[key] != expected[key] {
                return Err("restore_project_changed".into());
            }
        }
    }
    let writer = report.databases.first().ok_or("restore_database_missing")?;
    if writer.kind != Kind::Mailbox {
        return Err("restore_database_order".into());
    }
    let backfill = manifest.source["databases"][0]["min_writer"]
        .as_i64()
        .is_some_and(|v| v < database::DELIVERY_REVIEW_WRITER);
    for (db, counts) in &old.records {
        let rows = current.records.get(db).ok_or("restore_database_missing")?;
        for (table, count) in counts {
            let n = rows.get(table).ok_or("restore_table_missing")?;
            // Writer 19 appends one conversation card per existing delivery.
            // Writer 59 freezes older per-order and project decisions.
            // Check the original rows exactly, accepting only tagged additions
            // to these two tables when restoring a pre-58 mailbox.
            let dispatch_backfill = db == "mailbox.sqlite3"
                && n > count
                && matches!(table.as_str(), "order_dispatch" | "project_pauses")
                && manifest.source["databases"][0]["min_writer"]
                    .as_i64()
                    .is_some_and(|v| v < database::AUTONOMY_WRITER)
                && report.counts.get(table.as_str()) == Some(count);
            if n != count
                && !dispatch_backfill
                && !(backfill && table == "secretary_messages" && n > count)
            {
                return Err(format!("restore_record_count: {table}").into());
            }
        }
    }
    for values in std::iter::once(&manifest.source["counts"])
        .chain(manifest.source.get("migration_counts"))
        .chain(manifest.source.get("migration_counts_v47"))
        .chain(manifest.source.get("migration_counts_v48"))
        .chain(manifest.source.get("migration_counts_v49"))
        .chain(manifest.source.get("migration_counts_v50"))
        .chain(manifest.source.get("migration_counts_v51"))
        .chain(manifest.source.get("migration_counts_v52"))
        .chain(manifest.source.get("migration_counts_v53"))
        .chain(manifest.source.get("migration_counts_v54"))
        .chain(manifest.source.get("migration_counts_v55"))
        .chain(manifest.source.get("migration_counts_v56"))
        .chain(manifest.source.get("migration_counts_v57"))
        .chain(manifest.source.get("migration_counts_v59"))
        .chain(manifest.source.get("migration_counts_v60"))
        .chain(manifest.source.get("migration_counts_v61"))
        .chain(manifest.source.get("migration_counts_v64"))
        .chain(manifest.source.get("migration_counts_v65"))
        .chain(manifest.source.get("migration_counts_v66"))
        .chain(manifest.source.get("migration_counts_v68"))
        .chain(manifest.source.get("optional_draft_counts"))
    {
        let before: BTreeMap<String, i64> = serde_json::from_value(values.clone())?;
        for (key, n) in before {
            if report.counts.get(key.as_str()) != Some(&n) {
                return Err(format!("restore_count_changed: {key}").into());
            }
        }
    }
    Ok(())
}

pub(super) fn git_layout(manifest: &Manifest) -> Result<()> {
    for e in &manifest.entries {
        if e.root != Root::Data {
            continue;
        }
        if let Some((base, name)) = inventory::git_path(&e.path) {
            if name.ends_with(".lock") {
                return Err(format!("restore_git_lock: {}", e.path).into());
            }
            if !manifest
                .facts
                .git_refs
                .contains_key(&format!("{base}/HEAD"))
            {
                return Err(format!("restore_missing_head: {base}").into());
            }
        }
    }
    Ok(())
}

fn pending(db: &Connection) -> Result<Vec<Value>> {
    let mut st=db.prepare("SELECT 'git' AS kind,id,state FROM git_operations WHERE state IN ('reserved','issued')
        UNION ALL SELECT 'delivery',operation_id,state FROM delivery_steps WHERE state IN ('QUEUED','PREPARING','ISSUED','UNCERTAIN')
        UNION ALL SELECT 'import',id,state FROM project_imports WHERE state!='created'
        UNION ALL SELECT 'baseline',id,state FROM snapshot_imports WHERE state='pending'
        UNION ALL SELECT 'snapshot',id,state FROM snapshot_operations WHERE state IN ('writing','quarantined','collecting')
        UNION ALL SELECT 'run',id,'unfinished' FROM work_runs WHERE ended_ms IS NULL
        UNION ALL SELECT 'workspace',run,phase FROM snapshot_runs WHERE phase NOT IN ('cleaned','finished')
        ORDER BY 1,2")?;
    let rows=st.query_map([],|r| Ok(json!({"kind":r.get::<_,String>(0)?,"id":r.get::<_,String>(1)?,"state":r.get::<_,String>(2)?})))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
