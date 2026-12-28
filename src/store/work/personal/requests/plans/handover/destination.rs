use super::*;

fn choices(question: &str, options: Vec<String>) -> Result<Option<Preview>> {
    let mut q = clarify(question, options)?;
    if let Preview::Clarify(v) = &mut q {
        v["local_choices"] = json!(true);
        v["allow_text"] = json!(false);
    }
    Ok(Some(q))
}

fn local(
    call: &Call<'_>,
    env: &Value,
    target: &Value,
    input: &mut Value,
) -> Result<Option<Preview>> {
    let paths = intake::sources(call)?;
    if paths.len() > 1 && call.args.get("output").is_none() {
        return choices("Which output? · 请选择写入位置", paths);
    }
    let path = if paths.is_empty() && call.args.get("output").is_none() {
        let baseline = promotion::get(call.db, field(target, "instance")?, 1)?;
        let original:Option<String>=call.db.query_row(
            "SELECT path FROM snapshot_mappings WHERE uid=? AND id=? AND kind IN ('git','directory')",
            params![field(target,"instance")?,field(&baseline,"snapshot_id")?],|r|r.get(0)).optional()?;
        let mut destination_parent = original
            .as_deref()
            .and_then(|s| Path::new(s).parent())
            .map(Path::to_owned);
        if destination_parent.is_none() {
            // There is no user source directory for a project built from scratch.
            // Offer the local home directory, subject to the same path and approval checks.
            let empty: bool = call.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM snapshot_mappings WHERE uid=? AND id=? AND kind='managed_empty')",
                params![field(target,"instance")?,field(&baseline,"snapshot_id")?],|r|r.get(0))?;
            if empty {
                destination_parent = env["canonical_home"]
                    .as_str()
                    .map(std::path::PathBuf::from)
                    .filter(|p| p.is_absolute());
            }
        }
        let Some(parent) = destination_parent else {
            return Ok(Some(Preview::Unavailable("supply_local_output")));
        };
        let suffix = if input["method"] == "archive" {
            ".tar"
        } else {
            ""
        };
        parent.join(format!(
            "{}-v{}{suffix}",
            field(target, "project")?,
            input["revision"]
        ))
    } else {
        let i = integer(
            call.args.get("output").or(Some(&json!(1))),
            1,
            32,
            "invalid_output_index",
        )? as usize;
        let Some(s) = paths.get(i - 1) else {
            return Ok(Some(Preview::Unavailable("supply_local_output")));
        };
        if let Some(rest) = s.strip_prefix("~/") {
            Path::new(
                &std::env::var_os("HOME")
                    .ok_or_else(|| Error::Request("absolute_output_required".into()))?,
            )
            .join(rest.trim_start_matches('/'))
        } else {
            Path::new(s).to_owned()
        }
    };
    input["destination"] = json!(path);
    Ok(None)
}

// Include the initial import and mappings established by a verified Git
// delivery. Only an earlier version of this project may be the baseline.
fn mappings(db: &Connection, uid: &str, revision: i64, method: &str) -> Result<Vec<Value>> {
    let mut stmt=db.prepare("WITH versions(rev,snap) AS (
        SELECT 1,baseline FROM snapshot_projects WHERE uid=?1
        UNION ALL SELECT revision,snapshot_id FROM snapshot_versions WHERE uid=?1 AND revision<?2)
        SELECT m.kind,m.identity,m.path,m.version,m.id,MAX(v.rev) AS rev FROM snapshot_mappings m
        JOIN versions v ON m.id=v.snap JOIN snapshots s ON s.uid=m.uid AND s.id=m.id AND s.root=m.root
        WHERE m.uid=?1 AND (m.kind='git' OR (m.kind='git_delivery' AND
          ((?3='github' AND m.path NOT LIKE '/%') OR (?3='git' AND m.path LIKE '/%'))))
        GROUP BY m.kind,m.identity,m.path,m.version,m.id
        ORDER BY rev DESC,m.kind,m.path,m.version LIMIT 9")?;
    let rows=stmt.query_map(params![uid,revision,method],|r|Ok(json!({"kind":r.get::<_,String>(0)?,
        "identity":r.get::<_,String>(1)?,"location":r.get::<_,String>(2)?,"commit":r.get::<_,String>(3)?,
        "snapshot_id":r.get::<_,String>(4)?,"revision":r.get::<_,i64>(5)?})))?;
    let mut unique = Vec::<Value>::new();
    for item in rows {
        let m = item?;
        if !unique.iter().any(|prev| {
            prev["location"] == m["location"]
                && prev["commit"] == m["commit"]
                && prev["snapshot_id"] == m["snapshot_id"]
        }) {
            unique.push(m);
        }
    }
    Ok(unique)
}

fn branch(a: &Value, key: &str) -> Result<Option<String>> {
    if !a[key].is_null() {
        let value = field(a, key)?;
        let name = value.strip_prefix("refs/heads/").unwrap_or(value);
        crate::orchestrator::git::validate_git_branch_name(name)
            .map_err(|_| Error::Request("invalid_branch".into()))?;
        return Ok(Some(name.to_owned()));
    }
    Ok(None)
}

fn mapped_remote(db: &Connection, uid: &str, m: &Value, base: Option<&str>) -> Result<Value> {
    // A receipt is tied to the reviewed base or to a branch actually
    // pushed. Never infer a branch from an untrusted repository string.
    let mut stmt=db.prepare("SELECT body FROM delivery_orders WHERE uid=? AND method='github'
        AND body->>'$.destination.repository'=? AND body->>'$.authorization.plan.repository_id'=? ORDER BY rowid DESC")?;
    let rows = stmt.query_map(
        params![uid, field(m, "location")?, field(m, "identity")?],
        |r| stored_json(r.get(0)?),
    )?;
    let mut refs = BTreeSet::new();
    for row in rows {
        let o = row?;
        let plan = &o["authorization"]["plan"];
        for (key, hash) in [("base_ref", "base_commit"), ("target_ref", "commit")] {
            if plan[hash] == m["commit"]
                && (key == "base_ref" || o["pushed"].is_object() || o["state"] == "SUCCEEDED")
            {
                let name = field(&o["destination"], key)?;
                if base.is_none_or(|s| format!("refs/heads/{s}") == name) {
                    refs.insert(name.to_owned());
                }
            }
        }
    }
    if refs.len() != 1 {
        return conflict("choose_verified_branch");
    }
    Ok(json!({"repository":m["location"],"base_ref":refs.first()}))
}

pub(super) fn derive(
    call: &Call<'_>,
    env: &Value,
    target: &Value,
    input: &mut Value,
    v: &Value,
    o: &Order,
    git: bool,
) -> Result<Option<Preview>> {
    if !git {
        return local(call, env, target, input);
    }
    let uid = field(target, "instance")?;
    let method = field(input, "method")?;
    let revision = integer(v.get("revision"), 2, i64::MAX, "invalid_revision")?;
    let candidates = mappings(call.db, uid, revision, method)?;
    let a = call.args;
    if candidates.is_empty() {
        return Ok(Some(Preview::Unavailable("no_approved_source_mapping")));
    }
    if candidates.len() > 1 && a.get("source").is_none() {
        return choices(
            "Which Git baseline? · 请选择来源与基线",
            candidates
                .iter()
                .map(|m| {
                    format!(
                        "{} · v{} · {}",
                        m["location"].as_str().unwrap_or_default(),
                        m["revision"],
                        m["commit"].as_str().unwrap_or_default()
                    )
                })
                .collect(),
        );
    }
    let index = integer(
        a.get("source").or(Some(&json!(1))),
        1,
        8,
        "invalid_source_index",
    )? as usize;
    let m = candidates
        .get(index - 1)
        .ok_or_else(|| Error::Request("invalid_source_index".into()))?;
    let base = branch(a, "base")?;
    let mut dest = if m["kind"] == "git_delivery" && method == "github" {
        mapped_remote(call.db, uid, m, base.as_deref())?
    } else {
        let request = json!({"operation":"delivery_mapping","project":target["project"],"instance":uid,"mapping":m,
            "base":base,"method":method});
        let inspected = &env["inspection"];
        if !inspected.is_object() {
            return Ok(Some(Preview::Inspect(request)));
        }
        if inspected["request"] != request {
            return conflict("delivery_mapping_changed");
        }
        let result = &inspected["result"];
        if !result["target"].is_object() {
            return Ok(Some(unavailable(result)));
        }
        result["target"].clone()
    };
    let name = branch(a, "branch")?.unwrap_or_else(|| {
        format!(
            "mpa/v{revision}-{}",
            v["snapshot_id"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(8)
                .collect::<String>()
        )
    });
    dest["target_ref"] = json!(format!("refs/heads/{name}"));
    if method == "github" && flag(a, "pull_request")? {
        let title = match a.get("title") {
            Some(_) => field(a, "title")?.to_owned(),
            None => format!(
                "v{revision} · {}",
                o.outcome
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(52)
                    .collect::<String>()
            ),
        };
        dest["pull_request"] = json!({"title":title});
    }
    input["destination"] = dest;
    input["baseline"] =
        json!({"revision":m["revision"],"snapshot_id":m["snapshot_id"],"commit":m["commit"]});
    Ok(None)
}
