//! Compare two already disclosed demands in a direct L2 lookup. No scan
//! of the operator's other projects, preflight, ticket or change of order.
use super::*;

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::store::work::personal) fn test_enabled(on: bool) -> impl Drop {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ENABLED.set(self.0);
        }
    }
    Reset(TEST_ENABLED.replace(Some(on)))
}

pub(super) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.get() {
        return on;
    }
    std::env::var("MPA_QUEUE_ADVICE").as_deref() == Ok("on")
}

fn waits(db: &Connection, refs: &[Value], owner: &str, request: &Value) -> Result<Option<usize>> {
    let Some(target) = refs
        .iter()
        .find(|p| p["project_ref"] == request["instance"] && p["project"] == request["project"])
    else {
        return Ok(None);
    };
    let Some(p) = Store::query_project(db, field(target, "project")?)? else {
        return Ok(None);
    };
    // Git inputs require a separate probe. The live scheduler must still
    // arbitrate other projects and recheck everything at the actual claim.
    if p.snapshot_id.is_none() || !request["appointment"].is_string() {
        return Ok(None);
    }
    let b = Board::load(db, &p)?;
    let Some(head) = director::coordination::priority::fresh_head(db, &p, &b, request, owner)?
    else {
        return Ok(None);
    };
    if meetings::candidate(db, &p, &b, &b.dispatch)?.is_some() {
        return Ok(None);
    }
    let count = replay::direct_waits(&p, &b, head)
        .filter(|o| visible_member(target, &o.owner))
        .count();
    Ok(Some(count))
}

fn candidate(request: &Value, waits: usize) -> Value {
    json!({"project_ref":request["instance"],"order_id":request["order"],
        "revision":request["version"],"visible_direct_waits":waits,"observed_wait_ms":null})
}

pub(super) fn compare(
    db: &Connection,
    refs: &[Value],
    owner: &str,
    requests: &[Value],
) -> Result<Option<Value>> {
    let [a, b] = requests else {
        return Ok(None);
    };
    if a["instance"] == b["instance"]
        || environment::installed_hosts(db)?.is_none()
        || crate::storage::maintenance::blocked(db)?
    {
        return Ok(None);
    }
    let Some(left) = waits(db, refs, owner, a)? else {
        return Ok(None);
    };
    let Some(right) = waits(db, refs, owner, b)? else {
        return Ok(None);
    };
    let (preferred, would_delay) = match left.cmp(&right) {
        std::cmp::Ordering::Greater => (candidate(a, left), candidate(b, right)),
        std::cmp::Ordering::Less => (candidate(b, right), candidate(a, left)),
        std::cmp::Ordering::Equal => return Ok(None),
    };
    Ok(Some(
        json!({"mode":"read_only","valid_for":"current_pair_only",
        "basis":"visible_direct_waits","preferred":preferred,"would_delay":would_delay,
        "balance":null}),
    ))
}
