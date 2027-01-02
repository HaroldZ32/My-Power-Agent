//! External adapters have no ambient authority. Only the control plane can
//! send an issue fence with a staged artifact to the mailbox ledger.
mod archive;
mod chat;
mod git;
mod local;
pub(crate) use git::GitLocks;

use crate::control_plane::{ControlError as Error, ControlPlaneHandle};
use crate::snapshot::{tree::Archive, Ledger, Op};
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub(crate) enum Report {
    Confirmed(Value),
    Drifted(String),
    Failed(String),
    Unknown(String),
}

#[derive(Clone, Debug)]
pub(crate) enum Event {
    Drift {
        request: Value,
        automatic: bool,
        snapshot: Option<String>,
    },
    Inspect {
        request: Value,
        plan: Option<Value>,
    },
    Claim(Value),
    CheckLocal {
        reference: Value,
        observed: Option<Value>,
    },
    Fence {
        order: Value,
        seal: Option<Value>,
    },
    Finish {
        order: Value,
        report: Report,
        reconciled: bool,
    },
}

pub(crate) fn handled(r: &Value) -> bool {
    matches!(
        r["action"].as_str(),
        Some(
            "delivery.preview"
                | "delivery.drift"
                | "delivery.capture"
                | "delivery.authorize"
                | "delivery.execute"
                | "delivery.verify"
                | "delivery.reconcile"
                | "delivery.manifest"
                | "delivery.changes"
        )
    )
}

pub(crate) fn supported(method: &str) -> bool {
    matches!(method, "directory" | "archive" | "git" | "github")
}

/// Mutations are retained in the work log. Fail closed on unsupported
/// permissions and never accept inline credentials or adapter options.
pub(crate) fn validate_fields(r: &Value) -> std::result::Result<(), String> {
    let Some(fields) = r.as_object() else {
        return Err("invalid_delivery_request".into());
    };
    let specific: &[&str] = match r["action"].as_str() {
        Some("delivery.create" | "delivery.revise") => &[
            "revision",
            "snapshot_id",
            "method",
            "destination",
            "executor",
            "actions",
            "baseline",
            "acceptance",
        ],
        Some("delivery.authorize") => &["digest", "actions", "expires_ms"],
        Some("delivery.drift") => &["offset"],
        Some("delivery.capture") => &["digest"],
        Some("delivery.integrate") => &[
            "external_id",
            "revision",
            "snapshot_id",
            "resolver",
            "verifier",
            "checks",
            "acceptance",
            "write_paths",
        ],
        Some("delivery.reassign") => &["executor"],
        Some("delivery.adapter") => &["method", "enabled"],
        Some("delivery.manifest" | "delivery.changes") => &["offset"],
        _ => &[],
    };
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "action"
                | "expected_instance"
                | "request_id"
                | "version"
                | "id"
                | "operation_id"
                | "serial"
        ) && !specific.contains(&key.as_str())
    }) {
        return Err("unsupported_delivery_field".into());
    }
    Ok(())
}

pub(crate) fn spec(r: &Value) -> std::result::Result<(Value, Value, Value), String> {
    let method = r["method"].as_str().unwrap_or_default();
    if !supported(method) {
        return Err("unsupported_delivery_method".into());
    }
    if matches!(method, "git" | "github") {
        return git::spec(r);
    }
    if !r["destination"]
        .as_str()
        .is_some_and(|path| local::destination(path, method))
    {
        return Err("invalid_delivery_destination".into());
    }
    Ok((
        r["destination"].clone(),
        json!([if method == "directory" {
            "restore"
        } else {
            "archive"
        }]),
        json!({"kind":"absent"}),
    ))
}

fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Invalid(format!("invalid_{k}")))
}
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| Error::Internal("delivery_worker".into()))?
        .map_err(|e| Error::Conflict(e.to_string()))
}

impl ControlPlaneHandle {
    async fn delivery_event(&self, project: &str, uid: &str, event: Event) -> Result<Value> {
        self.snapshot_ledger(Ledger {
            project: project.into(),
            uid: uid.into(),
            op: Op::Delivery(Box::new(event)),
        })
        .await
    }

    async fn delivery_roots(&self, order: &Value) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for path in [
            self.orchestrator().paths.data_root.clone(),
            self.state_dir().to_owned(),
            self.memory().resolved_memory_dir().await,
        ] {
            paths.push(
                crate::storage::resolve(&path)
                    .map_err(|_| Error::Conflict("invalid_delivery_roots".into()))?,
            );
        }
        for p in self.list_projects().await? {
            // Only the Git adapter can explicitly address its own bare import
            // repository. A checkout, its .git, and other projects stay off limits.
            if order["method"] == "git"
                && order["project"] == p.name
                && order["destination"]["repository"] == p.location
            {
                continue;
            }
            // A temporarily missing checkout is still reserved for this
            // project. Resolve its existing ancestors before comparing.
            paths.push(
                crate::storage::resolve(std::path::Path::new(&p.location))
                    .map_err(|_| Error::Conflict("invalid_delivery_roots".into()))?,
            );
        }
        Ok(paths)
    }

    pub(crate) async fn delivery_request(&self, project: &str, r: &Value) -> Result<Value> {
        validate_fields(r).map_err(Error::Invalid)?;
        let uid = field(r, "expected_instance")?;
        if matches!(
            r["action"].as_str(),
            Some("delivery.drift" | "delivery.capture")
        ) {
            return self.read_drift(project, uid, r, false).await;
        }
        if r["action"] == "delivery.execute" {
            // A disconnected client must not strand the claim after the
            // worker has durably recorded it.
            let cp = self.clone();
            let (name, uid, args) = (project.to_owned(), uid.to_owned(), r.clone());
            return tokio::spawn(async move {
                let claimed = cp.delivery_event(&name, &uid, Event::Claim(args)).await?;
                if let Some(order) = claimed.get("delivery") {
                    return cp.dispatch_delivery(order).await;
                }
                Ok(claimed)
            })
            .await
            .map_err(|_| Error::Internal("delivery_worker".into()))?;
        }
        let inspect = |plan| Event::Inspect {
            request: r.clone(),
            plan,
        };
        let before = self.delivery_event(project, uid, inspect(None)).await?;
        if let Some(replay) = before.get("replay") {
            return Ok(replay.clone());
        }
        let o = &before["order"];
        match field(r, "action")? {
            "delivery.verify" | "delivery.reconcile" => {
                let reconcile = r["action"] == "delivery.reconcile";
                if reconcile
                    && (o["state"] == "SUCCEEDED"
                        || (o["step"] == "open_pr"
                            && o["pushed"].is_object()
                            && !matches!(o["state"].as_str(), Some("ISSUED" | "UNCERTAIN"))))
                {
                    // A concurrent push reconciliation may already have
                    // moved the order to the next step. Never reissue it.
                    return Ok(o.clone());
                }
                if !matches!(
                    o["state"].as_str(),
                    Some("ISSUED" | "UNCERTAIN" | "SUCCEEDED")
                ) {
                    return Err(Error::Conflict("delivery_not_issued".into()));
                }
                let protected = self.delivery_roots(o).await?;
                let scratch = self.orchestrator().paths.data_root.join("snapshots");
                let order = o.clone();
                let observed = if order["method"] == "github" {
                    git::github::observe(&order, self.state_dir())
                        .await
                        .map_err(|e| Error::Conflict(e.reason()))
                } else if order["method"] == "git" {
                    let seal = &order["issued"]["seal"];
                    git::observe(&order, seal, &protected, &scratch)
                        .await
                        .map(|()| seal.clone())
                        .map_err(|e| Error::Conflict(e.reason()))
                } else {
                    blocking(move || local::observe(&order, &scratch, &protected)).await
                };
                if !reconcile {
                    return Ok(
                        json!({"matches":observed.is_ok(),"id":o["id"],"operation_id":o["operation_id"],
                    "reason":observed.err().map(|e|e.to_string())}),
                    );
                }
                let Ok(seal) = observed else {
                    return Ok(o.clone());
                };
                self.delivery_event(
                    project,
                    uid,
                    Event::Finish {
                        order: o.clone(),
                        report: Report::Confirmed(seal),
                        reconciled: true,
                    },
                )
                .await
            }
            "delivery.changes" if matches!(o["method"].as_str(), Some("git" | "github")) => {
                self.delivery_changes(o, r).await
            }
            "delivery.manifest" => {
                let (source, _) = self
                    .delivery_snapshot(project, uid, field(&o["source"], "snapshot_id")?)
                    .await?;
                let offset = r["offset"].as_u64().unwrap_or(0) as usize;
                let items = source
                    .tree
                    .iter()
                    .skip(offset)
                    .take(128)
                    .map(|(name, e)| {
                        let mut item = json!({"path":name,"kind":e.0});
                        match e.0 {
                            'x' | 'f' => {
                                item["sha256"] = json!(e.1);
                                item["size"] = json!(source.blobs[&e.1].size);
                            }
                            'l' => item["link"] = json!(e.1),
                            _ => {}
                        }
                        item
                    })
                    .collect::<Vec<_>>();
                let end = offset + items.len();
                Ok(
                    json!({"source":o["source"],"items":items,"next":(end<source.tree.len()).then_some(end)}),
                )
            }
            "delivery.preview" | "delivery.authorize" => {
                let (source, scratch) = self
                    .delivery_snapshot(project, uid, field(&o["source"], "snapshot_id")?)
                    .await?;
                let order = o.clone();
                let protected = self.delivery_roots(o).await?;
                let plan = if order["method"] == "github" {
                    git::github::preview(&order, source, &scratch, self.state_dir())
                        .await
                        .map_err(|e| Error::Conflict(e.reason()))?
                } else if order["method"] == "git" {
                    let _permit = self.snapshot_lock.read().await;
                    let staged = git::prepare(&order, source, &scratch, &protected)
                        .await
                        .map_err(|e| Error::Conflict(e.reason()))?;
                    staged.seal["plan"].clone()
                } else {
                    blocking(move || local::plan(&order, &source, &protected)).await?
                };
                let result = self
                    .delivery_event(project, uid, inspect(Some(plan)))
                    .await?;
                Ok(result
                    .get("replay")
                    .or_else(|| result.get("authorized"))
                    .cloned()
                    .unwrap_or(result))
            }
            _ => Err(Error::Invalid("invalid_delivery_request".into())),
        }
    }

    // This path cannot prepare, issue, overwrite, or contact a remote.
    // Only the original seal can turn an uncertain publication into a
    // receipt. Finish rechecks the attempt and matches the entire seal.
    pub(crate) async fn check_local_delivery(&self, reference: &Value) -> Result<()> {
        let project = field(reference, "project")?;
        let uid = field(reference, "uid")?;
        let _reader = self.snapshot_lock.read().await;
        let protected = self.delivery_roots(reference).await?;
        let scratch = self.orchestrator().paths.data_root.join("snapshots");
        let order = self
            .delivery_event(
                project,
                uid,
                Event::CheckLocal {
                    reference: reference.clone(),
                    observed: None,
                },
            )
            .await?;
        if !matches!(order["method"].as_str(), Some("directory" | "archive")) {
            return Ok(());
        }
        let seal = blocking(move || local::observe(&order, &scratch, &protected)).await?;
        self.delivery_event(
            project,
            uid,
            Event::CheckLocal {
                reference: reference.clone(),
                observed: Some(seal),
            },
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn dispatch_delivery(&self, o: &Value) -> Result<Value> {
        if matches!(o["method"].as_str(), Some("git" | "github")) {
            return self.dispatch_git(o).await;
        }
        let project = field(o, "project")?;
        let uid = field(o, "uid")?;
        let report = |report| Event::Finish {
            order: o.clone(),
            report,
            reconciled: false,
        };
        let fence = |seal| Event::Fence {
            order: o.clone(),
            seal,
        };
        let preparation = async {
            let (source, scratch) = self
                .delivery_snapshot(project, uid, field(&o["source"], "snapshot_id")?)
                .await?;
            let protected = self.delivery_roots(o).await?;
            let order = o.clone();
            let (plan, source) =
                blocking(move || Ok((local::plan(&order, &source, &protected)?, source))).await?;
            // Share the restore concurrency limit with snapshot readers.
            let _permit = self.snapshot_lock.read().await;
            // Reading and hashing the snapshot can take time. Re-check the
            // current grant before creating anything outside our store.
            let protected = self.delivery_roots(o).await?;
            let checked = self.delivery_event(project, uid, fence(None)).await?;
            if checked.get("stopped").is_some() {
                // Finish re-reads the attempt and returns the current state
                // for stopped or superseded claims.
                return Err(Error::Conflict("delivery_stopped".into()));
            }
            let order = o.clone();
            let (staged, scratch) = blocking(move || {
                Ok((
                    local::stage(&order, &source, &scratch, &protected, plan)?,
                    scratch,
                ))
            })
            .await?;
            let roots = self.delivery_roots(o).await?;
            staged
                .check_parent(o, &roots)
                .map_err(|e| Error::Conflict(e.to_string()))?;
            Ok((staged, scratch))
        }
        .await;
        let (staged, scratch) = match preparation {
            Ok(result) => result,
            Err(err) => {
                return self
                    .delivery_event(project, uid, report(Report::Failed(err.to_string())))
                    .await
            }
        };
        let issued = self
            .delivery_event(project, uid, fence(Some(staged.seal.clone())))
            .await?;
        if let Some(stopped) = issued.get("stopped") {
            return Ok(stopped.clone());
        }
        let outcome = blocking(move || Ok(staged.publish(&scratch)))
            .await
            .unwrap_or_else(|e| Report::Unknown(e.to_string()));
        self.delivery_event(project, uid, report(outcome)).await
    }
}
