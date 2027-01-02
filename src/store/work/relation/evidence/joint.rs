//! A readiness probe for already authorized local arrangement items. This
//! does not deliver the digest, choose a grant or approve an environment.
use super::*;
pub(in crate::store::work) mod access;
pub(in crate::store::work) mod material;

#[derive(Clone, Copy)]
pub(in crate::store::work) struct Root<'a> {
    pub uid: &'a str,
    pub board: &'a Board,
    pub order: &'a Order,
}

#[derive(Default)]
pub(in crate::store::work) struct Contributors {
    agents: BTreeSet<String>,
    identities: BTreeSet<String>,
}

impl Contributors {
    pub fn excludes(&self, agent: &str, identity: &str) -> bool {
        self.agents.contains(agent) || self.identities.contains(identity)
    }

    pub fn include(&mut self, other: &Self) {
        self.agents.extend(other.agents.iter().cloned());
        self.identities.extend(other.identities.iter().cloned());
    }
}

// A gap in one proof must not take down unrelated items on this page.
fn observed<T>(value: Result<T>) -> Result<Option<T>> {
    match value {
        Ok(v) => Ok(Some(v)),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(None),
    }
}

pub(in crate::store::work) enum Access {
    Relation,
    Recipient,
    Grant,
    Adoption { expires: i64 },
    Ambiguous,
    Bound { environment: String, expires: i64 },
}

impl Root<'_> {
    // Reuse the publication gate, then check the actual participants of the
    // selected children, including inherited conflict resolutions. A seat
    // number alone is insufficient when a previous owner was replaced.
    pub fn contributors(&self, db: &Connection) -> Result<Option<Contributors>> {
        let Some((_, _, row)) = observed(version::candidate(db, self.uid, self.board, self.order))?
        else {
            return Ok(None);
        };
        let plan = &row["plan"];
        let resolutions = &row["resolutions"];
        let authors = inspection::authors(plan, resolutions);
        if authors.is_empty() {
            return Ok(None);
        }
        let mut proof = Contributors::default();
        proof.agents.extend(authors.into_iter().map(str::to_owned));
        let mut selected = BTreeSet::new();
        for item in plan["members"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(resolutions.as_array().into_iter().flatten())
        {
            let Some(id) = item["order_id"].as_str() else {
                // External material has no verified local author set.
                return Ok(None);
            };
            let Some(child) = self.board.orders.iter().find(|o| o.id == id) else {
                return Ok(None);
            };
            if !child.owner_verified
                || child.parent.as_ref() != Some(&self.order.id)
                || self.board.owner_identity(child).is_none()
                || child.delivery_run.is_none()
                || observed(composition::member(db, self.uid, child))?.is_none()
            {
                return Ok(None);
            }
            selected.insert(id);
            proof.agents.extend(child.prior_authors.iter().cloned());
            if let Some(trace) = self.board.assignments.get(id) {
                proof
                    .identities
                    .extend(trace.contributors().iter().cloned());
            }
        }
        if selected.is_empty() {
            return Ok(None);
        }
        let mut stmt = db.prepare_cached(
            "SELECT w.owner,e.claim->>'owner_identity',w.id,w.order_id,w.ended_ms IS NOT NULL
             FROM work_runs w JOIN project_instances i ON i.project=w.project
             LEFT JOIN run_environments e ON e.run=w.id AND e.claim->>'instance'=i.uid
             WHERE i.uid=? AND w.order_id IN (SELECT value FROM json_each(?))",
        )?;
        let mut runs = stmt.query(params![self.uid, json!(selected).to_string()])?;
        while let Some(run) = runs.next()? {
            let Some(identity) = run.get::<_, Option<String>>(1)? else {
                return Ok(None);
            };
            let owner: String = run.get(0)?;
            let id: String = run.get(3)?;
            let child = &self.board.orders[self.board.index(&id)?];
            if child.delivery_run.as_ref() == Some(&run.get::<_, String>(2)?)
                && run.get::<_, bool>(4)?
                && child.owner == owner
                && self.board.owner_identity(child) == Some(identity.as_str())
            {
                selected.remove(id.as_str());
            }
            proof.agents.insert(owner);
            proof.identities.insert(identity);
        }
        Ok(selected.is_empty().then_some(proof))
    }

    pub fn recipient(&self, db: &Connection, child: &Order) -> Result<Option<String>> {
        if child.parent.as_ref() != Some(&self.order.id)
            || !child.write_paths.is_empty()
            || child.resolution.is_some()
            || child.git_check.is_some()
            || child.verifying.is_some()
            || !self.board.blockers_for_status(child, "active").is_empty()
            || (!child.read_only && child.integration_check.is_none())
        {
            return Ok(None);
        }
        observed(step_digest(
            db,
            self.uid,
            self.board,
            &json!({
            "expected_instance":self.uid,"version":self.board.version,
            "order_id":child.id,"order_version":child.version,"owner":child.owner}),
        ))
    }

    // Candidate grants bind a *specific* provider root/version to the
    // consumer step. Neither a knowledge entry nor a project-level release
    // can be substituted for a candidate simply by matching project names.
    pub fn access(&self, db: &Connection, input: Self, step: Option<&str>) -> Result<Access> {
        let Ok(version) = i64::try_from(input.order.version) else {
            return Ok(Access::Ambiguous);
        };
        let mut stmt = db.prepare_cached(
            "SELECT l.id,g.id,g.environment,g.input_digest,a.id
             FROM project_links l LEFT JOIN version_evidence g
               ON g.link=l.id AND g.consumer=l.caller AND g.provider=l.provider
               AND g.kind='candidate' AND g.source=?3 AND g.revision=?4
               AND g.step_digest=?5 AND g.invalid IS NULL AND g.expires_ms>?6
             LEFT JOIN publication_adoptions a ON a.grant_id=g.id AND a.step_digest=g.step_digest
               AND a.invalid IS NULL AND a.expires_ms>?6
             WHERE l.caller=?1 AND l.provider=?2 AND l.expires>?6 LIMIT 33",
        )?;
        let mut rows = stmt.query(params![
            self.uid,
            input.uid,
            input.order.id,
            version,
            step,
            now_ms()
        ])?;
        let mut access = Access::Relation;
        let mut chosen = None;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            if count > 32 {
                return Ok(Access::Ambiguous);
            }
            let link: String = row.get(0)?;
            if observed(adoption::authorized(db, self.uid, &link, "development"))?.is_none() {
                continue;
            }
            let Some(step) = step else {
                return Ok(Access::Recipient);
            };
            if matches!(access, Access::Relation) {
                access = Access::Grant;
            }
            let Some(grant) = row.get::<_, Option<String>>(1)? else {
                continue;
            };
            let environment: String = row.get(2)?;
            let input_digest: String = row.get(3)?;
            let observed_binding = if let Some(id) = row.get::<_, Option<String>>(4)? {
                let request =
                    json!({"id":id,"environment":environment,"input_digest":input_digest});
                observed(binding::check(db, self.uid, self.board, &request))?
            } else {
                None
            };
            let Some(view) = observed_binding else {
                // A missing or stale adoption is not evidence that its
                // provider needs to issue the same valid permission again.
                let source = json!({"kind":"candidate","id":grant,"fields":["digest"],
                    "environment":environment,"input_digest":input_digest});
                if let Some(publication) = observed(version::project(db, self.uid, step, &source))?
                {
                    access = match access {
                        Access::Adoption { .. } | Access::Ambiguous => Access::Ambiguous,
                        _ => Access::Adoption {
                            expires: positive(&publication["source"], "expires_ms")?,
                        },
                    };
                }
                continue;
            };
            if view["kind"] != "candidate" || view["entry"]["digest"] != input_digest {
                continue;
            }
            let expires = positive(&view, "expires_ms")?;
            if chosen.as_ref().is_some_and(|(prior, _)| prior != &grant) {
                return Ok(Access::Ambiguous);
            }
            chosen = Some((
                grant,
                Access::Bound {
                    environment,
                    expires,
                },
            ));
        }
        Ok(chosen.map_or(access, |(_, proof)| proof))
    }
}
