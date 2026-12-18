//! Migrate an idle on-demand Hub in two explicit steps. Import preserves the
//! old execution path. Activation checks both the live graph and the copied
//! data again, while the claim fence remains installed.
use super::*;
use crate::orchestrator::git::local::Repo;
use crate::snapshot::{source, Migration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
mod workspace;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    MigrationStatus,
    PauseMigration {
        uid: String,
        request_id: String,
    },
    PreviewMigration {
        uid: String,
        id: String,
    },
    CancelMigration {
        uid: String,
        id: String,
    },
    ImportMigration {
        uid: String,
        id: String,
        digest: String,
    },
    ActivateMigration {
        uid: String,
        id: String,
        digest: String,
    },
    PreviewRollback {
        uid: String,
        id: String,
    },
    RollbackMigration {
        uid: String,
        id: String,
        digest: String,
    },
}

fn problem(code: &str) -> Error {
    Error::Conflict(code.into())
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or_else(invalid)
}

impl SnapshotStore<'_> {
    async fn migration(&self, cmd: Migration) -> Result<Value> {
        self.op(Op::Migration(Box::new(cmd))).await
    }

    fn hub(&self, path: &str) -> Result<Repo> {
        let expected = self
            .dir
            .parent()
            .ok_or_else(invalid)?
            .join("workspaces")
            .join(&self.project)
            .join("hub.git");
        if path.is_empty() || Path::new(path).canonicalize().map_err(io_err)? != expected {
            return Err(problem("migration_hub_changed"));
        }
        source::repository(&expected).map_err(io_err)
    }

    async fn inventory(&self, id: &str) -> Result<Value> {
        let inputs = self.migration(Migration::Inputs).await?;
        let mut report = json!({"uid":self.uid,"id":id,"waiting":inputs["waiting"],"references":inputs["references"],
            "missing":[],"dirty":[],"unsynced":[],"workspaces":{},"roots":{},"excluded":{},"sources":{},
            "ledger_digest":sha256_hex(&inputs.to_string())});
        if inputs["busy"] == true {
            return Ok(report);
        }
        let hub = self.hub(string(&inputs, "hub")?)?;
        let baseline = match workspace::head(&hub).await {
            Ok(sha) => sha,
            Err(err) => {
                report["missing"] = json!([{"ref":"HEAD","error":err.to_string()}]);
                return Ok(report);
            }
        };
        let branches = workspace::branches(&hub, false).await?;
        let mut commits = branches.values().cloned().collect::<BTreeSet<_>>();
        commits.insert(baseline.clone());
        report["baseline"] = json!(baseline);
        report["branches"] = json!(branches);
        let mut external = BTreeMap::new();
        for reference in inputs["references"].as_array().ok_or_else(invalid)? {
            let sha = string(reference, "commit")?.to_owned();
            if reference["kind"] == "external" {
                external.insert(sha, reference);
            } else {
                commits.insert(sha);
            }
        }
        let mut locations = BTreeMap::new();
        for sha in commits {
            locations.insert(
                sha.clone(),
                External {
                    kind: "legacy_hub".into(),
                    identity: hub.id.clone(),
                    path: hub.path().map_err(problem)?.to_owned(),
                    version: sha,
                },
            );
        }
        for (sha, reference) in external {
            // A merge made in the external target may be absent in the Hub.
            // Never use an arbitrary path from an event or a receipt.
            let path = self.location.join(".git");
            let binding = string(reference, "repository")?;
            if path != Path::new(binding)
                || path.canonicalize().ok().as_deref() != Some(path.as_path())
            {
                report["missing"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"commit":sha,"error":"git_repository_changed"}));
                continue;
            }
            locations.entry(sha.clone()).or_insert(External {
                kind: "legacy_delivery".into(),
                identity: string(reference, "identity")?.to_owned(),
                path: binding.into(),
                version: sha,
            });
        }
        for (sha, location) in locations {
            match read_source(&location, &self.dir).await {
                Ok(scan) if scan.issues.is_empty() => {
                    report["roots"][&sha] = json!(scan.archive.root().map_err(io_err)?);
                    report["excluded"][&sha] = json!(scan.excluded);
                    report["sources"][&sha] = json!(location);
                }
                Ok(scan) => report["missing"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"commit":sha,"issues":scan.issues})),
                Err(e) => report["missing"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"commit":sha,"error":e.to_string()})),
            }
        }
        workspace::inspect(self, &hub, &mut report).await?;
        hub.still_here().map_err(problem)?;
        if workspace::head(&hub).await? != baseline
            || workspace::branches(&hub, false).await? != branches
        {
            return Err(problem("migration_changed"));
        }
        if ["dirty", "unsynced", "missing"]
            .iter()
            .all(|key| report[key] == json!([]))
        {
            report["git_digest"] = json!(sha256_hex(
                &json!([
                    report["baseline"],
                    report["branches"],
                    report["sources"],
                    report["roots"],
                    report["excluded"],
                    report["workspaces"]
                ])
                .to_string()
            ));
            report["digest"] = json!(sha256_hex(&report.to_string()));
        }
        Ok(report)
    }

    async fn migrate_commit(&self, origin: External, root: &str) -> Result<String> {
        let key = format!("legacy:{}", sha256_hex(&json!(origin).to_string()));
        let input = sha256_hex(&json!([origin, root, FORMAT]).to_string());
        let saved = self
            .op(Op::Recall {
                key: key.clone(),
                input: input.clone(),
            })
            .await?;
        let snap: Snapshot = if saved.is_null() {
            let item = Snapshot {
                id: String::new(),
                uid: self.uid.clone(),
                format: FORMAT.into(),
                root: root.into(),
                parents: vec![],
                purpose: "legacy".into(),
                created_ms: 0,
                source: Source {
                    external: Some(origin.clone()),
                    ..Source::default()
                },
            };
            parse(
                self.op(Op::Reserve {
                    key,
                    input,
                    snapshot: Box::new(item),
                })
                .await?,
            )?
        } else {
            parse(saved["snapshot"].clone())?
        };
        if snap.source.external.as_ref() != Some(&origin)
            || snap.root != root
            || snap.purpose != "legacy"
        {
            return Err(problem("migration_changed"));
        }
        if saved["state"] != "available" {
            let scan = read_source(&origin, &self.dir).await?;
            if !scan.issues.is_empty() || scan.archive.root().map_err(io_err)? != root {
                return Err(problem("migration_changed"));
            }
            self.publish(&snap, scan.archive).await?;
        }
        self.check_legacy_restore(&snap.id).await?;
        Ok(snap.id)
    }

    async fn check_legacy_restore(&self, id: &str) -> Result<()> {
        import::verify_restore(self.read(id).await?, self.dir.clone()).await
    }

    async fn check_mapping(&self, plan: &Value) -> Result<()> {
        let mut approved = plan.clone();
        let fields = approved.as_object_mut().ok_or_else(invalid)?;
        for name in ["digest", "mapping", "state"] {
            fields.remove(name);
        }
        if plan["digest"] != sha256_hex(&approved.to_string()) {
            return Err(problem("migration_changed"));
        }
        for id in plan["mapping"].as_object().ok_or_else(invalid)?.values() {
            self.check_legacy_restore(id.as_str().ok_or_else(invalid)?)
                .await?;
        }
        Ok(())
    }

    async fn prepare_migration(&self, id: String, digest: String, m: Value) -> Result<Value> {
        if m["state"] == "prepared" || m["state"] == "active" {
            if m["prepared"]["digest"] != digest {
                return Err(problem("migration_changed"));
            }
            self.check_mapping(&m["prepared"]).await?;
            return Ok(m["prepared"].clone());
        }
        require_open(&m)?;
        let mut plan = self.inventory(&id).await?;
        if plan["digest"] != digest {
            return Err(problem("migration_changed"));
        }
        let mut mapping = BTreeMap::new();
        for (sha, location) in plan["sources"].as_object().ok_or_else(invalid)? {
            let snap = self
                .migrate_commit(parse(location.clone())?, string(&plan["roots"], sha)?)
                .await?;
            mapping.insert(sha.clone(), snap);
        }
        plan["mapping"] = json!(mapping);
        plan["state"] = json!("prepared");
        self.migration(Migration::Prepare { id, plan }).await
    }
}

fn require_open(m: &Value) -> Result<()> {
    if !matches!(m["state"].as_str(), Some("paused" | "prepared")) {
        return Err(problem("migration_closed"));
    }
    Ok(())
}

async fn read_source(external: &External, scratch: &Path) -> Result<Scan> {
    let git = source::repository(Path::new(&external.path)).map_err(io_err)?;
    if git.id != external.identity || git.path().map_err(problem)? != external.path {
        return Err(problem("migration_repository_changed"));
    }
    source::commit(&git, &external.version, scratch)
        .await
        .map_err(io_err)
}

pub(super) async fn run(store: &SnapshotStore<'_>, request: Value) -> Result<Value> {
    let action: Action = serde_json::from_value(request).map_err(|_| invalid())?;
    let (uid, id) = match &action {
        Action::MigrationStatus => return store.migration(Migration::Status).await,
        Action::PauseMigration { uid, request_id } => {
            store.authorize(uid)?;
            return store.migration(Migration::Pause(request_id.clone())).await;
        }
        Action::PreviewMigration { uid, id }
        | Action::ImportMigration { uid, id, .. }
        | Action::CancelMigration { uid, id }
        | Action::ActivateMigration { uid, id, .. }
        | Action::PreviewRollback { uid, id }
        | Action::RollbackMigration { uid, id, .. } => (uid, id),
    };
    store.authorize(uid)?;
    let id = id.clone();
    let m = store.migration(Migration::Inspect(id.clone())).await?;
    match action {
        Action::PreviewMigration { .. } => {
            require_open(&m)?;
            store.inventory(&id).await
        }
        Action::CancelMigration { .. } => store.migration(Migration::Cancel(id)).await,
        Action::ImportMigration { digest, .. } => store.prepare_migration(id, digest, m).await,
        Action::ActivateMigration { digest, .. } => {
            if !matches!(m["state"].as_str(), Some("prepared" | "active")) {
                return Err(problem("migration_closed"));
            }
            if m["prepared"]["digest"] != digest {
                return Err(problem("migration_changed"));
            }
            store.check_mapping(&m["prepared"]).await?;
            if m["state"] != "active" && store.inventory(&id).await?["digest"] != digest {
                return Err(problem("migration_changed"));
            }
            let data = store
                .dir
                .parent()
                .and_then(Path::to_str)
                .ok_or_else(invalid)?
                .to_owned();
            store
                .migration(Migration::Activate { id, digest, data })
                .await
        }
        Action::PreviewRollback { .. } | Action::RollbackMigration { .. } => {
            if let Action::RollbackMigration { digest, .. } = &action {
                if m["state"] == "rolled_back" && m["rollback"]["digest"] == *digest {
                    return Ok(m["rollback"].clone());
                }
            }
            let plan = store
                .migration(Migration::PreviewRollback(id.clone()))
                .await?;
            store.check_mapping(&m["prepared"]).await?;
            for item in plan["retain"].as_array().ok_or_else(invalid)? {
                store
                    .check_legacy_restore(item.as_str().ok_or_else(invalid)?)
                    .await?;
            }
            let preview = store.inventory(&id).await?;
            if !preview["git_digest"].is_string()
                || preview["git_digest"] != m["prepared"]["git_digest"]
            {
                return Err(problem("migration_legacy_changed"));
            }
            if let Action::RollbackMigration { digest, .. } = action {
                store.migration(Migration::Rollback { id, digest }).await
            } else {
                Ok(plan)
            }
        }
        _ => Err(invalid()),
    }
}
