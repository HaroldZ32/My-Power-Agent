//! Resolve visibility on the mailbox actor, read immutable bytes elsewhere,
//! then validate the same observation again before returning it to the caller.
use super::*;

fn reference(run: &str, o: &Order) -> (String, Value) {
    let input = json!({"action":"candidate.open","run":run,"id":o.id,
        "delivery":composition::reviewed(o)});
    (
        format!("inspection-{}", sha256_hex(&input.to_string())),
        input,
    )
}

fn receipt(db: &Connection, project: &str, run: &str, o: &Order) -> Result<Option<Value>> {
    let (key, input) = reference(run, o);
    // The actor namespace is internal. A user or resident request with a
    // matching id cannot create an inspection on behalf of a running Leader.
    Ok(db
        .query_row(
            "SELECT response FROM work_log WHERE project=? AND actor='inspection'
         AND request_id=? AND request=?",
            params![project, key, input.to_string()],
            |r| stored_json(r.get(0)?),
        )
        .optional()?)
}

pub(super) fn validate(
    db: &Connection,
    p: &ProjectRecord,
    run: &str,
    o: &Order,
    supplied: &Value,
) -> Result<()> {
    if !supplied.is_string()
        || receipt(db, &p.name, run, o)?.is_none_or(|r| r["review_ref"] != *supplied)
    {
        return conflict("stale_child_review");
    }
    Ok(())
}

pub(super) fn validate_joint(
    db: &Connection,
    p: &ProjectRecord,
    run: &str,
    o: &Order,
    supplied: &Value,
    digest: &str,
) -> Result<()> {
    if digest.is_empty()
        || !supplied
            .as_str()
            .is_some_and(|s| crate::snapshot::tree::is_hex(s, 32))
        || receipt(db, &p.name, run, o)?
            .is_none_or(|r| r["review_ref"] != *supplied || r["joint_digest"] != digest)
    {
        return conflict("stale_child_review");
    }
    Ok(())
}

fn record_open(
    db: &Connection,
    project: &str,
    run: &str,
    o: &Order,
    digest: Option<&str>,
) -> Result<Value> {
    if let Some(saved) = receipt(db, project, run, o)? {
        // A prior ordinary inspection cannot acquire new authority on replay.
        if saved.get("joint_digest") != digest.map(Value::from).as_ref() {
            return conflict("stale_child_review");
        }
        return Ok(saved);
    }
    let (key, input) = reference(run, o);
    let mut response = json!({"review_ref":mint_random_hex(16)?,"observed_ms":now_ms()});
    if let Some(digest) = digest {
        response["joint_digest"] = json!(digest);
    }
    log(db, project, "inspection", &key, &input, &response)?;
    Ok(response)
}

fn delivery_baseline(
    db: &Connection,
    project: &str,
    child: &Order,
    snapshot: bool,
) -> Result<Option<String>> {
    let source = child
        .delivery_run
        .as_ref()
        .ok_or_else(|| Error::Conflict("missing_delivery_proof".into()))?;
    db.query_row(
        "SELECT CASE WHEN s.uid IS NOT NULL THEN s.claim->>'base' ELSE e.host->>'workspace_commit' END
         FROM work_runs w JOIN run_environments e ON e.run=w.id
         JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles x ON x.agent=w.owner AND x.identity=e.claim->>'owner_identity'
         LEFT JOIN snapshot_runs s ON s.run=w.id AND s.uid=i.uid
         WHERE w.id=? AND w.project=? AND w.order_id=? AND w.owner=? AND w.ended_ms IS NOT NULL
         AND w.result->>'action'='submit' AND ((? AND s.output=? AND s.phase IN ('finished','cleaned'))
         OR (NOT ? AND w.result->>'commit' IS ?))",
        params![source,project,child.id,child.owner,snapshot,child.snapshot_id,snapshot,child.commit],
        |r| r.get(0)
    ).optional()?.ok_or_else(|| Error::Conflict("missing_delivery_proof".into()))
}

// A verifier gets a clean copy of the pinned commit. Its own starting
// commit is therefore the candidate, not the base of the authored change.
// Only the bound source run supplies the latter. Never grant general
// sibling inspection, the author's evidence or a Leader review receipt.
fn verification_base(
    db: &Connection,
    project: &str,
    b: &Board,
    current: &Order,
    proof: &Value,
    head: Option<&str>,
) -> Result<String> {
    let spec = json!({"verify_order":proof["target"],"verify_run":proof["run"]});
    let expected = b
        .git_check(
            &spec,
            &current.owner,
            current.parent.as_deref(),
            &current.write_paths,
        )?
        .ok_or_else(|| Error::Conflict("invalid_verification_source".into()))?;
    if head != Some(field(&expected, "commit")?)
        || expected
            .as_object()
            .unwrap()
            .iter()
            .any(|(k, v)| proof[k] != *v)
    {
        return conflict("invalid_verification_source");
    }
    let source = &b.orders[b.index(field(&expected, "target")?)?];
    delivery_baseline(db, project, source, false)?
        .ok_or_else(|| Error::Conflict("missing_delivery_proof".into()))
}

pub(super) fn inspect(
    db: &mut Connection,
    run: &str,
    actor: &str,
    order: Option<&str>,
    direct: bool,
    opened: Option<&Value>,
) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    let (project, root, claim, head): (String, String, Value, Option<String>) = tx
        .query_row(
            "SELECT w.project,w.order_id,e.claim,e.host->>'workspace_commit'
         FROM work_runs w JOIN run_environments e ON e.run=w.id
         JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles x ON x.agent=w.owner AND x.identity=e.claim->>'owner_identity'
         WHERE w.id=? AND w.owner=? AND w.result IS NULL AND w.ended_ms IS NULL
         AND e.claim->>'meeting' IS NULL",
            params![run, actor],
            |r| Ok((r.get(0)?, r.get(1)?, stored_json(r.get(2)?)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("stale_run".into()))?;
    let p =
        Store::query_project(&tx, &project)?.ok_or_else(|| Error::Conflict("stale_run".into()))?;
    let b = Board::load(&tx, &p)?;
    let current = &b.orders[b.index(&root)?];
    if !b.enabled
        || !matches!(p.status.as_str(), "active" | "paused")
        || !b.seats.contains_key(actor)
        || !current.owned_by(actor)
        || current.state != "RUNNING"
        || current.run.as_deref() != Some(run)
    {
        return conflict("stale_run");
    }
    b.require_input(current)?;
    let snapshot = p.snapshot_id.is_some();
    let mut view = json!({"instance":claim["instance"],"mode":if snapshot{"snapshot"}else{"git"}});
    let mut joint_digest = None;
    let child = match order {
        None => {
            view["order"] = json!(root);
            view["version"] = claim["order_version"].clone();
            view["candidate"] = if snapshot {
                claim["input"].clone()
            } else {
                json!(head)
            };
            view["baseline"] = if snapshot {
                claim["baseline"].clone()
            } else if let Some(proof) = &current.git_check {
                json!(verification_base(
                    &tx,
                    &project,
                    &b,
                    current,
                    proof,
                    head.as_deref()
                )?)
            } else {
                json!(head)
            };
            None
        }
        Some(id) => {
            let child = b
                .orders
                .iter()
                .find(|c| {
                    c.id == id
                        && c.parent.as_deref() == Some(&root)
                        && b.leader(actor)
                        && current.parent.is_none()
                        && matches!(c.state.as_str(), "SUBMITTED" | "ACCEPTED")
                        && c.owner != actor
                        && c.owner_verified
                })
                .ok_or_else(|| Error::Request("candidate_not_in_run".into()))?;
            let baseline = delivery_baseline(&tx, &project, child, snapshot)?;
            view["order"] = json!(id);
            view["version"] = json!(child.version);
            view["delivery"] = composition::reviewed(child);
            view["evidence"] = json!(child.result);
            view["baseline"] = json!(baseline);
            view["candidate"] = if snapshot {
                json!(child.snapshot_id)
            } else if let Some(check) = &child.git_check {
                // The verifier cannot publish a commit. Inspect exactly the
                // read-only input recorded at the start of that delivery.
                let sha = field(check, "commit")?;
                if baseline.as_deref() != Some(sha) {
                    return conflict("missing_delivery_proof");
                }
                json!(sha)
            } else {
                json!(child.commit)
            };
            view["verification"] = json!(child
                .integration_check
                .as_ref()
                .or(child.git_check.as_ref()));
            if let Some((projection, digest)) =
                joint_member::review::open(&tx, &p, run, child, direct)?
            {
                if !direct || digest.is_empty() {
                    return conflict("stale_child_review");
                }
                view["joint_review"] = projection;
                // The two mailbox calls must also agree on facts omitted from
                // the public projection. Only this internal round trip sees the pin.
                view["_joint_open"] = json!(sha256_hex(
                    &json!(["joint-open-v1", run, child.id, digest]).to_string()
                ));
                joint_digest = Some(digest);
            }
            Some(child)
        }
    };
    if let Some(prior) = opened {
        if prior != &view {
            return conflict("stale_child_review");
        }
        // A reader's excerpt never proves the Leader opened a delivery.
        if let Some(o) = child.filter(|_| direct) {
            let receipt = record_open(&tx, &project, run, o, joint_digest.as_deref())?;
            view.as_object_mut().unwrap().remove("_joint_open");
            view["review_ref"] = receipt["review_ref"].clone();
            view["observed_ms"] = receipt["observed_ms"].clone();
        }
    }
    tx.commit()?;
    Ok(ControlOutcome::plain(view))
}

pub(super) fn authors<'a>(plan: &'a Value, resolutions: &'a Value) -> BTreeSet<&'a str> {
    ["members", "inherited"]
        .into_iter()
        .flat_map(|k| plan[k].as_array().into_iter().flatten())
        .chain(resolutions.as_array().into_iter().flatten())
        .flat_map(|m| {
            m["owner"].as_str().into_iter().chain(
                m["prior_authors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
        })
        .chain(plan["resolver"].as_str())
        .collect()
}

pub(super) fn independent(plan: &Value, authors: &BTreeSet<&str>, verifier: &str) -> bool {
    !authors.is_empty()
        && !authors.contains(verifier)
        && plan["members"].as_array().is_some_and(|m| {
            m.iter()
                .all(|v| v["owner"].is_string() || v["external"].is_object())
        })
}

impl Board {
    // A verified commit may incorporate transitive dependencies. Walk the
    // accepted graph iteratively, deduplicating shared ancestors. Recompute
    // this proof when submitting the goal so revision drift invalidates it.
    fn git_contributors<'a>(&'a self, source: &'a Order) -> Result<(BTreeSet<&'a str>, String)> {
        let mut contributors = BTreeSet::new();
        let mut inputs = BTreeMap::new();
        let mut pending = vec![source];
        while let Some(item) = pending.pop() {
            if inputs.contains_key(&item.id) {
                continue;
            }
            if item.parent != source.parent
                || item.state != "ACCEPTED"
                || !item.owner_verified
                || item.delivery_run.is_none()
            {
                return conflict("invalid_verification_source");
            }
            contributors.insert(item.owner.as_str());
            contributors.extend(item.prior_authors.iter().map(String::as_str));
            inputs.insert(
                &item.id,
                json!([
                    item.version,
                    item.delivery_run,
                    item.commit,
                    self.owner_identity(item),
                    item.depends_on,
                    item.prior_authors
                ]),
            );
            for dep in &item.depends_on {
                pending.push(&self.orders[self.index(dep)?]);
            }
        }
        Ok((contributors, sha256_hex(&json!(inputs).to_string())))
    }

    pub(super) fn git_check(
        &self,
        r: &Value,
        verifier: &str,
        parent: Option<&str>,
        paths: &[String],
    ) -> Result<Option<Value>> {
        if r.get("verify_order").is_none() {
            return Ok(None);
        }
        let source = &self.orders[self.index(field(r, "verify_order")?)?];
        if !self.enabled
            || parent.is_none()
            || source.parent.as_deref() != parent
            || source.state != "ACCEPTED"
            || source.snapshot_id.is_some()
            || source.commit.is_none()
            || source.delivery_run.is_none()
            || r["verify_run"] != json!(source.delivery_run)
            || !source.owner_verified
            || !paths.is_empty()
        {
            return conflict("invalid_verification_source");
        }
        let (authors, inputs) = self.git_contributors(source)?;
        let independent = !authors.contains(verifier);
        if !independent
            && (flag(r, "independent")?
                || self.orders[self.index(parent.unwrap_or_default())?].require_independent)
        {
            return conflict("independent_verification_required");
        }
        Ok(Some(
            json!({"target":source.id,"version":source.version,"author":source.owner,
            "author_identity":self.owner_identity(source),"run":source.delivery_run,"commit":source.commit,
            "verifier":verifier,"independent":independent,"authors":authors,"inputs":inputs}),
        ))
    }

    pub(super) fn has_git_check(&self, root: &str, reply: &Value) -> bool {
        let Some(sha) = reply["commit"].as_str() else {
            return false;
        };
        self.orders.iter().any(|check| {
            let Some(proof) = check.git_check.as_ref() else {
                return false;
            };
            check.parent.as_deref() == Some(root)
                && check.state == "ACCEPTED"
                && check.owner_verified
                && check.delivery_run.is_some()
                && proof["verifier"] == check.owner
                && proof["passed"] == true
                && proof["independent"] == true
                && proof["commit"] == sha
                && self.orders.iter().any(|source| {
                    source.parent.as_deref() == Some(root)
                        && source.state == "ACCEPTED"
                        && source.owner_verified
                        && source.owner != check.owner
                        && !source.prior_authors.contains(&check.owner)
                        && proof["target"] == source.id
                        && proof["version"] == source.version
                        && proof["run"] == json!(source.delivery_run)
                        && source.commit.as_deref() == Some(sha)
                        && self
                            .git_contributors(source)
                            .is_ok_and(|(authors, inputs)| {
                                !authors.contains(check.owner.as_str())
                                    && proof["inputs"] == inputs
                                    && proof["authors"] == json!(authors)
                            })
                })
        })
    }
}

// Revalidate a refreshed review when promoting a goal, including when the
// Leader accepted the check in the same reply and incremented its version.
pub(super) fn reopened(
    db: &Connection,
    run: &str,
    check: &Order,
    preflight: Option<&Value>,
) -> Result<bool> {
    // The interactive preview and confirmation run before staging. During
    // completion and promotion only the persisted result is authoritative.
    let Some((project, staged)) = db
        .query_row(
            "SELECT project,result FROM work_runs WHERE id=?",
            [run],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let stored = staged.map(stored_json).transpose()?;
    let Some(reply) = stored.as_ref().or(preflight) else {
        return Ok(false);
    };
    let accepted = reply["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["action"] == "accept" && a["id"] == check.id);
    let Some(supplied) = accepted
        .and_then(|a| a.get("review_ref"))
        .or_else(|| reply["review_refs"].get(&check.id))
    else {
        return Ok(false);
    };
    let mut observed = check.clone();
    if accepted.is_some() {
        observed.state = "SUBMITTED".into();
        observed.version = observed.version.saturating_sub(1);
    }
    Ok(supplied.is_string()
        && receipt(db, &project, run, &observed)?.is_some_and(|v| v["review_ref"] == *supplied))
}

#[test]
fn joint_inspection_binds_the_delivery_and_rejects_ordinary_receipts() -> Result<()> {
    let mut store = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let (_, context, _manager) = assignment::joint::tests::managed_fixture(&mut store)?;
    let tx = store.db.transaction()?;
    let p = Store::query_project(&tx, "review")?.unwrap();
    let b = Board::load(&tx, &p)?;
    let mut child = b.orders[b.index(&context.step_id)?].clone();
    child.state = "SUBMITTED".into();
    child.delivery_run = Some(mint_random_hex(16)?);
    let old = mint_random_hex(16)?;
    let run = mint_random_hex(16)?;
    let digest = mint_random_hex(32)?;
    let changed = mint_random_hex(32)?;

    let ordinary = record_open(&tx, &p.name, &old, &child, None)?;
    let prior = &ordinary["review_ref"];
    validate(&tx, &p, &old, &child, prior)?;
    assert!(validate_joint(&tx, &p, &old, &child, prior, &digest).is_err());
    assert!(record_open(&tx, &p.name, &old, &child, Some(&digest)).is_err());

    let opened = record_open(&tx, &p.name, &run, &child, Some(&digest))?;
    let reference = &opened["review_ref"];
    validate(&tx, &p, &run, &child, reference)?;
    validate_joint(&tx, &p, &run, &child, reference, &digest)?;
    assert_eq!(
        record_open(&tx, &p.name, &run, &child, Some(&digest))?,
        opened
    );
    assert!(record_open(&tx, &p.name, &run, &child, Some(&changed)).is_err());
    assert!(record_open(&tx, &p.name, &run, &child, None).is_err());
    assert!(validate_joint(&tx, &p, &run, &child, prior, &digest).is_err());
    assert!(validate_joint(&tx, &p, &old, &child, reference, &digest).is_err());
    assert!(validate_joint(&tx, &p, &run, &child, reference, &changed).is_err());
    child.version += 1;
    assert!(validate_joint(&tx, &p, &run, &child, reference, &digest).is_err());
    Ok(())
}
