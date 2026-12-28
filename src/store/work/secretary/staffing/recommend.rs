//! Deterministic local comparisons. No inference, account probes or activation.
//! A suggestion is input to the normal team review, never a review token.
use super::*;
use std::cmp::Reverse;

pub(super) struct Budget {
    max: i64,
    quotes: BTreeMap<(String, i64), i64>,
}

impl Budget {
    pub(super) fn parse(plan: &Value) -> Result<Option<Self>> {
        let Some(b) = plan.get("budget") else {
            return Ok(None);
        };
        fields(b, &["currency", "max_per_call_micros", "quotes"])?;
        let currency = field(b, "currency")?;
        let prices = b["quotes"]
            .as_array()
            .ok_or_else(|| Error::Request("missing_price_quotes".into()))?;
        if currency.len() != 3
            || !currency.bytes().all(|c| c.is_ascii_uppercase())
            || prices.len() > 256
        {
            return invalid("invalid_price_quotes");
        }
        let max = integer(
            b.get("max_per_call_micros"),
            0,
            i64::MAX,
            "invalid_price_cap",
        )?;
        let mut quotes = BTreeMap::new();
        for q in prices {
            fields(q, &["profile_id", "revision", "micros_per_call"])?;
            let binding = models::Binding::from_request(q)?;
            let price = integer(q.get("micros_per_call"), 0, i64::MAX, "invalid_quote")?;
            if quotes
                .insert((binding.profile_id, binding.revision), price)
                .is_some()
            {
                return invalid("duplicate_quote");
            }
        }
        Ok(Some(Self { max, quotes }))
    }

    fn quote(&self, seat: &Value) -> Option<i64> {
        self.quotes
            .get(&(
                seat["profile_id"].as_str()?.to_owned(),
                seat["revision"].as_i64()?,
            ))
            .copied()
    }

    fn issue(&self, seat: &Value) -> Option<&'static str> {
        match self.quote(seat) {
            Some(n) if n <= self.max => None,
            Some(_) => Some("over_budget"),
            None => Some("price_unknown"),
        }
    }

    pub(super) fn check(&self, seat: &Value) -> Result<()> {
        if let Some(reason) = self.issue(seat) {
            return conflict(reason);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Track {
    total: usize,
    last_ms: Option<i64>,
    owners: BTreeMap<String, usize>,
}

impl Review<'_> {
    // A model's name or a successful HTTP call alone is insufficient.
    // Use the immutable admission, independently observed model, and the
    // committed finish response. Never return prompt, task or evidence text.
    fn track(&self) -> Result<BTreeMap<String, Track>> {
        let mut q=self.tx.prepare(
            "SELECT e.claim, r.ended_ms FROM work_runs r
             JOIN run_environments e ON e.run=r.id
             JOIN work_log l ON l.project=r.project AND l.actor=r.owner AND l.request_id='internal:finish-'||r.id
             WHERE r.project=?1 AND e.claim->>'instance'=?2 AND r.ended_ms>=?3
               AND (e.claim->>'requested_model'=e.session->>'model'
                 OR (e.claim->>'harness'='pi' AND e.session->>'effort_status'='verified'
                     AND e.session->>'sent_effort'=e.session->>'effort'
                     AND e.claim->>'requested_model'=(e.session->>'model')||':'||(e.session->>'effort')))
               AND (e.claim->>'requested_effort' IS NULL OR
                    (e.session->>'effort_status'='verified'
                     AND (e.session->>'sent_effort'=e.session->>'effort'
                          OR (e.claim->>'harness' IN ('agy','dsh') AND e.session->>'sent_effort' IS NULL))
                     AND e.claim->>'requested_effort'=e.session->>'effort'))
               AND l.response->>'state'='SUBMITTED' AND l.response->>'error' IS NULL
             ORDER BY r.ended_ms DESC,r.id LIMIT 256"
        )?;
        let mut rows = q.query(params![self.p.name, self.uid, now_ms() - 30_i64 * 86400000])?;
        let mut counts = BTreeMap::<String, Track>::new();
        while let Some(row) = rows.next()? {
            let c: Value = decode(row.get(0)?)?;
            let key = json!([
                c["harness"],
                c["requested_model"],
                c["requested_effort"],
                c["profile_id"],
                c["profile_revision"],
                c["source_ref"]
            ]);
            let track = counts.entry(key.to_string()).or_default();
            track.total += 1;
            track.last_ms.get_or_insert(row.get(1)?);
            // Legacy claims identify a model but cannot prove who owns
            // a reused number. Only credit a matching person.
            if let Some(identity) = c["owner_identity"].as_str() {
                *track.owners.entry(identity.to_owned()).or_default() += 1;
            }
        }
        Ok(counts)
    }

    fn runtimes(&self, plan: &Value, budget: Option<&Budget>) -> Result<(Vec<Value>, Vec<Track>)> {
        let only = plan
            .get("harness")
            .map(|_| models::harness(plan))
            .transpose()?;
        let mut evidence = availability::Evidence::load(self.tx, Some(self.installed))?;
        let mut options: Vec<(Seat, String)> = evidence
            .current_profiles()
            .filter(|p| only.as_ref().is_none_or(|h| h == &p.harness))
            .map(|p| {
                (
                    Seat {
                        harness: p.harness.clone(),
                        model: p.model.clone(),
                        effort: p.effort.clone(),
                        profile: Some(p.binding.clone()),
                        source_ref: p.source_ref.clone(),
                    },
                    p.name.clone(),
                )
            })
            .collect();
        // A role may explicitly pin an older revision. Include that seat in
        // addition to the current version. Never substitute a native account
        // when an existing configuration is disabled or its source is gone.
        let mut defaults = BTreeMap::new();
        let harnesses: Vec<&str> = match &only {
            Some(h) => vec![h],
            None => self.installed.to_vec(),
        };
        let native = options.is_empty();
        for h in harnesses {
            for role in ["leader", "member"] {
                let (seat, source) = match models::default_seat(self.tx, self.uid, role, h) {
                    Ok(s) => s,
                    Err(Error::Conflict(_) | Error::NotFound(_)) => continue,
                    Err(e) => return Err(e),
                };
                if !native && seat.profile.is_none() {
                    continue;
                }
                if !options.iter().any(|(s, _)| s == &seat) {
                    options.push((seat.clone(), String::new()));
                }
                defaults.insert((h, role), (seat, source));
            }
        }
        let mut history = self.track()?;
        let mut models = vec![];
        let mut tracks = vec![];
        for (seat, name) in options {
            let runtime = json!(seat);
            let issue = evidence
                .error(&seat, self.p.snapshot_id.is_some())
                .or_else(|| budget.and_then(|b| b.issue(&runtime)));
            let key = json!([
                seat.harness,
                seat.model,
                seat.effort,
                runtime["profile_id"],
                runtime["revision"],
                seat.source_ref
            ]);
            let track = history.remove(&key.to_string()).unwrap_or_default();
            let origin = |role| {
                defaults
                    .get(&(seat.harness.as_str(), role))
                    .filter(|(s, _)| s == &seat)
                    .map(|(_, src)| *src)
            };
            models.push(json!({"runtime":runtime,"name":name,"issue":issue,
             "leader":origin("leader"),"member":origin("member"),"snapshot_capable":seat.snapshot_allowed(),
             "installed":self.installed.contains(&seat.harness.as_str()),
             "micros_per_call":budget.and_then(|b|b.quote(&runtime)),
             "verified_submissions":track.total,"last_verified_ms":track.last_ms}));
            tracks.push(track);
        }
        Ok((models, tracks))
    }

    pub(super) fn recommend(&self, b: &Board, plan: &Value) -> Result<Value> {
        fields(
            plan,
            &[
                "kind", "members", "harness", "budget", "reserved", "leader", "need_id",
            ],
        )?;
        if plan["kind"] != "recommend" {
            return invalid("invalid_recommendation");
        }
        let mut reserved = BTreeSet::new();
        if let Some(ids) = plan.get("reserved") {
            let ids = ids
                .as_array()
                .ok_or_else(|| Error::Request("invalid_reserved_seats".into()))?;
            for id in ids {
                let id = id
                    .as_str()
                    .ok_or_else(|| Error::Request("invalid_reserved_seats".into()))?;
                let person = person(&self.availability, id)?;
                if !reserved.insert(id) || person["eligible"] != true || person["active"] != 0 {
                    return conflict("reserved_person_changed");
                }
            }
        }
        let staged = plan
            .get("leader")
            .map(|_| field(plan, "leader"))
            .transpose()?;
        if staged.is_some_and(|id| b.leader.is_some() || !reserved.contains(id)) {
            return invalid("invalid_reserved_leader");
        }
        let existing = self.roster(b)?;
        let leader_needed = b.leader.is_none() && staged.is_none();
        let members = if plan.get("need_id").is_some() {
            if plan.get("members").is_some() || staged.is_some() {
                return invalid("invalid_staffing_need_plan");
            }
            let need = shortages::review(self.tx, b, self.uid, field(plan, "need_id")?)?;
            need["remaining"].as_u64().unwrap_or(0) as usize
        } else {
            let count = usize::try_from(integer(
                plan.get("members"),
                0,
                i64::MAX,
                "invalid_member_count",
            )?)
            .map_err(|_| Error::Request("invalid_member_count".into()))?;
            count.saturating_sub(
                existing
                    .iter()
                    .filter(|p| p["role"] == "member" && p["eligible"] == true)
                    .count(),
            )
        };
        let members = members.saturating_sub(reserved.len() - usize::from(staged.is_some()));
        let wanted = members
            .checked_add(usize::from(leader_needed))
            .ok_or_else(|| Error::Request("invalid_member_count".into()))?;
        let budget = Budget::parse(plan)?;
        let (models, tracks) = self.runtimes(plan, budget.as_ref())?;
        let mut excluded = vec![];
        let mut people = vec![];
        for row in rows(&self.availability["people"]) {
            let id = field(row, "id")?;
            if b.seats.contains_key(id) || reserved.contains(id) {
                continue;
            }
            let mut item = candidate(row);
            if row["eligible"] != true || row["active"] != 0 {
                excluded.push(item);
                continue;
            }
            let load: u64 = [
                "meetings", "queued", "waiting", "blocked", "reviews", "matters",
            ]
            .iter()
            .filter_map(|k| row[*k].as_u64())
            .sum();
            let rank = match row["availability"].as_str() {
                Some("idle") => 0,
                Some("shareable") => 1,
                _ => 2,
            };
            let identity = field(row, "identity")?;
            let mut best_score = 0;
            for role in ["leader", "member"] {
                let selected = models
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| m["issue"].is_null())
                    .min_by_key(|(i, m)| {
                        let count = tracks[*i].owners.get(identity).copied().unwrap_or(0);
                        let default = match m[role].as_str() {
                            Some("project_default") => 0,
                            Some("global_default") => 1,
                            _ => 2,
                        };
                        (
                            default,
                            Reverse(count),
                            Reverse(tracks[*i].total),
                            Reverse(tracks[*i].last_ms),
                            *i,
                        )
                    });
                if let Some((i, _)) = selected {
                    let count = tracks[i].owners.get(identity).copied().unwrap_or(0);
                    best_score = best_score.max(count);
                    item[role] = json!({"model":i,"verified_submissions":count});
                }
            }
            item["load"] = json!(load);
            item["appointments"] = json!(rows(&row["appointments"]).len());
            people.push((
                (
                    rank,
                    load,
                    rows(&row["appointments"]).len(),
                    Reverse(best_score),
                    id.len(),
                    id,
                ),
                item,
            ));
        }
        people.sort_by_key(|(score, _)| *score);
        let mut suggestion = json!({"kind":"team"});
        let mut add = vec![];
        let mut comparison = vec![];
        for (_, mut p) in people {
            let role = if leader_needed && add.is_empty() {
                "leader"
            } else {
                "member"
            };
            p["selected"] = json!(false);
            if add.len() < wanted {
                if let Some(i) = p[role]["model"].as_u64() {
                    let runtime = &models[i as usize]["runtime"];
                    let mut entry = json!({"agent":p["id"],"harness":runtime["harness"]});
                    if runtime["profile_id"].is_string() {
                        entry["profile_id"] = runtime["profile_id"].clone();
                        entry["revision"] = runtime["revision"].clone();
                    } else {
                        // Pin native selection even if a default changes before review.
                        entry["model"] = Value::Null;
                    }
                    if role == "leader" {
                        suggestion["leader"] = p["id"].clone();
                    }
                    add.push(entry);
                    p["selected"] = json!(true);
                    p["role"] = json!(role);
                }
            }
            comparison.push(p);
        }
        let missing = wanted - add.len();
        if add.is_empty() {
            suggestion = Value::Null;
        } else {
            suggestion["add"] = json!(add);
            for k in ["budget", "need_id"] {
                if let Some(v) = plan.get(k) {
                    suggestion[k] = v.clone();
                }
            }
        }
        let status = if wanted == 0 {
            "complete"
        } else if add.is_empty() {
            "waiting"
        } else if missing > 0 {
            "partial"
        } else {
            "suggested"
        };
        Ok(
            json!({"status":status,"project":self.p.name,"instance":self.uid,"version":b.version,
            "snapshot":self.p.snapshot_id.is_some(),"closing":self.closing()?,"automatic":b.automatic,
            "request":plan,"missing":missing,"team":existing,"people":comparison,"excluded":excluded,
            "models":models,"suggestion":suggestion,"observed_ms":self.availability["observed_ms"],
            "evidence":{"workload":"people.availability.v1","scope":"project_instance","days":30,"limit":256,
            "price":budget.as_ref().map(|_|"user_quotes"),"expertise":null,"eta":null}}),
        )
    }
}
