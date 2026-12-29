//! Compare actual appointments in a validated preview. A task owner, a
//! candidate or a scheduling recommendation does not constitute an office.
use super::*;
use std::collections::BTreeMap;

pub(super) fn annotate(db: &Connection, effect: &mut Value) -> Result<()> {
    if !matches!(
        effect["kind"].as_str(),
        Some("staffing" | "assignment" | "person" | "order" | "goal")
    ) {
        return Ok(());
    }
    let people = if let Some(name) = effect["target"]["project"].as_str() {
        let p = Store::query_project(db, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let b = Board::load(db, &p)?;
        if b.enabled {
            assignment::roster(db, Some(&b))?
        } else {
            assignment::resident_roster(db, &p)?
        }
    } else {
        Vec::new()
    };
    let diff = changes(effect, &people);
    if !diff.is_empty() {
        effect["personnel_changes"] = json!(diff);
    }
    Ok(())
}

fn entry(person: &Value, role: &str) -> Value {
    let identity = person["identity"]
        .as_str()
        .or_else(|| person["reference"].as_str());
    json!({"id":person["id"],"identity":identity,"role":role})
}

/// The input is a server-side dry run plus the live, project-local roster.
/// The resulting identity-bearing delta participates in the review digest
/// and is recomputed immediately before a write in the same transaction.
fn changes(effect: &Value, roster: &[Value]) -> Vec<Value> {
    let mut before = BTreeMap::new();
    for p in roster {
        if let (Some(id), Some(role)) = (p["id"].as_str(), p["role"].as_str()) {
            before.insert(id, entry(p, role));
        }
    }
    let action = effect["action"].as_str();
    let current = &effect["current"];
    let proposed = &effect["person"];
    let mut after = before.clone();
    if effect["before"]["epoch"].is_number() && matches!(action, Some("appoint" | "dismiss")) {
        // A Manager's project scope, term and authority are all part of
        // their appointment, even when the same human-readable ID is kept.
        before.clear();
        after.clear();
        if let Some(id) = current["id"].as_str() {
            let mut manager = entry(current, "manager");
            manager["policy"] = effect["before"]["policy"].clone();
            before.insert(id, manager);
        }
        if let Some(id) = proposed["id"].as_str() {
            let mut manager = entry(proposed, "manager");
            manager["policy"] = effect["policy"].clone();
            after.insert(id, manager);
        }
    } else if action == Some("leader") {
        if let Some(id) = current["id"].as_str() {
            before.insert(id, entry(current, "leader"));
            after.insert(id, entry(current, "member"));
        }
        if let Some(id) = proposed["id"].as_str() {
            before
                .entry(id)
                .or_insert_with(|| entry(proposed, "member"));
            after.insert(id, entry(proposed, "leader"));
        }
    } else if let Some(id) = proposed["id"].as_str() {
        match action {
            Some("leave" | "resident_fire") => {
                before.entry(id).or_insert_with(|| {
                    entry(proposed, proposed["role"].as_str().unwrap_or("member"))
                });
                after.remove(id);
            }
            Some("resident_hire" | "resident_spawn") => {
                after.insert(
                    id,
                    entry(
                        proposed,
                        if action == Some("resident_spawn") {
                            "contact"
                        } else if effect["resident"]["is_leader"] == true {
                            "leader"
                        } else {
                            effect["resident"]["role"].as_str().unwrap_or("member")
                        },
                    ),
                );
            }
            _ => {}
        }
    }
    for person in effect["people"].as_array().into_iter().flatten() {
        if let (Some(id), Some(role)) = (person["id"].as_str(), person["role"].as_str()) {
            // Only the reviewed list of concrete additions is authoritative.
            if person["create"].is_boolean()
                && (person["create"] == true || effect["target"]["instance"].is_string())
            {
                after.insert(id, entry(person, role));
            }
        }
    }
    // The selected Leader can already be seated. In that case the list of
    // additions does not include the promotion, but it is part of this review.
    let target = &effect["target"];
    if effect["kind"] == "staffing" && target["appoint"].is_object() {
        if let Some(leader) = target["leader"].as_str().and_then(|id| after.get_mut(id)) {
            leader["role"] = json!("leader");
        }
    }
    let mut keys: Vec<_> = before.keys().chain(after.keys()).copied().collect();
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter()
        .filter(|id| before.get(id) != after.get(id))
        .map(|id| {
            json!({"project":effect["target"]["project"], "instance":effect["target"]["instance"],
                         "id":id,"before":before.get(id),"after":after.get(id)})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team() -> Vec<Value> {
        vec![
            json!({"id":"12","identity":"h1","role":"leader"}),
            json!({"id":"13","identity":"h2","role":"member"}),
        ]
    }

    #[test]
    fn assignments_only_change_orders_and_replacement_changes_both_offices() {
        let team = team();
        for action in ["create", "reassign", "move", "priority", "consult_manager"] {
            let scheduling = json!({"target":{"instance":"a01"},"action":action,
                "input":{"owner":"13"},"owner":"13","people":team,"person":team[1]});
            assert!(changes(&scheduling, &team).is_empty());
        }
        let change = json!({"target":{"instance":"a01"},"action":"leader","current":team[0],"person":team[1]});
        let diff = changes(&change, &team);
        assert_eq!(diff.len(), 2);
        assert_eq!(diff[0]["after"]["role"], "member");
        assert_eq!(diff[1]["after"]["role"], "leader");
        let mut repeated = change;
        repeated["person"] = repeated["current"].clone();
        assert!(changes(&repeated, &team).is_empty());
    }

    #[test]
    fn joining_another_project_and_hiring_have_concrete_deltas() {
        let team = team();
        let staff = json!({"target":{"project":"alpha","instance":"a01"},"people":[
            {"id":"14","role":"member","identity":"h3","create":false},
            {"id":"15","role":"member","create":true},
            {"id":"13","role":"member","identity":"h2","create":false}
        ]});
        let diff = changes(&staff, &team);
        assert_eq!(diff.len(), 2);
        assert!(diff
            .iter()
            .all(|d| d["before"].is_null() && d["instance"] == "a01"));
        for action in ["leave", "resident_fire"] {
            let leave = json!({"action":action,"person":team[1]});
            let delta = changes(&leave, &team);
            assert_eq!(delta[0]["before"]["identity"], "h2");
            assert_eq!(delta[0]["after"], Value::Null);
        }
        let spawn = json!({"action":"resident_spawn","person":{"id":"16","identity":"new"}});
        assert_eq!(changes(&spawn, &team)[0]["after"]["role"], "contact");
    }

    #[test]
    fn staffing_includes_an_existing_members_promotion_with_the_new_hires() {
        let team = vec![json!({"id":"13","identity":"h2","role":"member"})];
        let mut plan = json!({"kind":"staffing","target":{"project":"alpha","instance":"a01",
            "leader":"13","appoint":{"address":{"id":"13","identity":"h2"}}},
            "people":[{"id":"14","reference":"h3","role":"member","create":true}]});
        let diff = changes(&plan, &team);
        assert_eq!(diff.len(), 2);
        assert_eq!(diff[0]["before"]["role"], "member");
        assert_eq!(diff[0]["after"]["role"], "leader");
        assert_eq!(diff[0]["before"]["identity"], "h2");
        assert_eq!(diff[0]["after"]["identity"], "h2");
        assert_eq!(diff[1]["after"]["identity"], "h3");
        plan["target"]["appoint"] = Value::Null;
        assert_eq!(changes(&plan, &team), diff[1..]);
    }

    #[test]
    fn changed_terms_and_issuers_invalidate_a_previously_equal_review() {
        let person = json!({"id":"14","identity":"h3"});
        let mut appoint = json!({"action":"appoint","current":person,"person":person,
            "before":{"epoch":4,"policy":{"level":1}},"policy":{"level":1}});
        assert!(changes(&appoint, &[]).is_empty());
        appoint["policy"]["level"] = json!(2);
        let level = changes(&appoint, &[]);
        assert_eq!(level.len(), 1);
        appoint["person"]["identity"] = json!("reissued");
        assert_ne!(level, changes(&appoint, &[]));
        appoint["action"] = json!("dismiss");
        appoint["person"] = Value::Null;
        assert!(changes(&appoint, &[])[0]["after"].is_null());
    }
}
