//! Reordering changes a specific queue. Unlike a new goal, it cannot be
//! rebased over another write, even when the selected order is unchanged.
use super::*;

pub(super) fn limits(plan: &Value) -> Value {
    let step = &plan["pending"][0];
    json!({"action":"move","order":step["id"],"order_version":step["order_version"],
        "version":plan["expected_version"],"position":step["position"],
        "direct_to_leader":step["direct_to_leader"]})
}

pub(super) fn check(plan: &Value, b: &Board) -> Result<()> {
    let step = &plan["pending"][0];
    if !plan["_dispatch_source"].is_string() || plan["_constraints"] != limits(plan) {
        return conflict("dispatch_context_changed");
    }
    if plan["expected_version"] != b.version {
        return conflict("stale_work_version");
    }
    let index = b.index(field(step, "id")?)?;
    let order = &b.orders[index];
    if order.version != step["order_version"] || order.state != "READY" || order.run.is_some() {
        return conflict("stale_work_order");
    }
    if order.scope_request["status"] == "pending" {
        return conflict("scope_decision_required");
    }
    if step["position"] == index + 1 {
        return conflict("order_already_at_position");
    }
    Ok(())
}

pub(in crate::store::work::secretary) fn check_direct_move(
    tx: &Transaction<'_>,
    plan: &Value,
    b: &Board,
) -> Result<()> {
    check(plan, b)?;
    let (_, original) = delegation::frozen(tx, plan)?;
    // A new appointment cannot silently take over a plan already prepared
    // for direct delivery. The human's explicit address remains decisive.
    if route(&director::appointment(tx)?, plan, &original)? != Route::Leader {
        return conflict("dispatch_context_changed");
    }
    Ok(())
}

pub(super) fn describe(context: &mut Value, step: &Value, b: &Board) -> Result<()> {
    let index = b.index(field(step, "id")?)?;
    let order = &b.orders[index];
    context["task"] = json!("order");
    context["position"] = step["position"].clone();
    context["selected_order"] = json!({"id":order.id,"version":order.version,
        "outcome":order.outcome,"position":index + 1});
    Ok(())
}

pub(super) fn reply(context: &Value, advice: &Value) -> std::result::Result<Value, &'static str> {
    let target = &context["constraints"];
    let selected = json!({"selected_order":{"id":target["order"]}});
    let input = json!({"action":"move","position":target["position"]});
    let mut receipt = dispatch_brief::order(&selected, &input, advice)?;
    receipt["recipient"] = context["leader"].clone();
    receipt["constraints"] = target.clone();
    if let Some(schedule) = advice.get("schedule") {
        receipt["schedule"] = schedule.clone();
    }
    Ok(receipt)
}
