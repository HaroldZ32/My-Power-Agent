//! Closed v2 work parameters. Decoding fixes item numbers and checks the
//! request shape. The receiving transaction must still validate every reference,
//! authority and revision, and resolve each item's scope before dispatch.
use crate::store::{conflict, invalid, Error, Result};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub mod api;
mod order;
pub use order::{decode_order, OrderAction};
mod schema;
mod scope;
pub use schema::{create_schema, goal_schema, order_schema, reviewed_order_schema, ORDER_CONTROLS};
pub use scope::{EffectiveScope, Mode, WriteLimits, WriteScope};

#[cfg(test)]
mod tests;

/// Only the authenticated entry supplies a binding. The API has already
/// received its instance in the outer request, so repeating it is an error.
#[derive(Clone, Copy, Debug)]
pub enum Entry<'a> {
    Directory,
    Bound(&'a str),
    Api(&'a str),
}

macro_rules! choices {
    ($name:ident { $first:ident $(, $other:ident)* }) => {
        #[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $first, $($other),* }

        impl $name {
            fn schema() -> Value {
                json!({"type":"string","enum":[Self::$first, $(Self::$other),*]})
            }
        }
    };
}

choices!(WorkKind { ReadOnly, Change });
choices!(Review {
    Policy,
    BeforeDispatch
});
choices!(Dispatch {
    Execute,
    Register,
    Hold
});
choices!(Route { Appointed, Leader });
choices!(Delivery { Policy, LocalOnly });
choices!(MeetingWhen {
    None,
    BeforeWork,
    AfterWork
});
choices!(Receipt {
    Approved,
    Submitted,
    Accepted
});
choices!(ExistingAction {
    Publish,
    Accept,
    Rework
});

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(untagged, deny_unknown_fields)]
pub enum After {
    Operation {
        operation_id: String,
        receipt: Receipt,
    },
    Item {
        item: i64,
        receipt: Receipt,
    },
}

fn null_as_default<'de, D, T>(de: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

/// A normalized item for the operation record. Input-only defaults are
/// applied by decode_create, never by deserializing a saved operation.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Create {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    pub item: i64,
    pub outcome: String,
    pub work_kind: WorkKind,
    pub review: Review,
    pub dispatch: Dispatch,
    pub route: Route,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_manager: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee_ref: Option<String>,
    pub meeting_when: MeetingWhen,
    pub reserve_decision: bool,
    pub delivery: Delivery,
    pub write_scope: WriteScope,
    pub after: Vec<After>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
    pub require_independent: bool,
    pub no_reply: bool,
}

impl Create {
    pub const VERIFICATION_GUIDANCE: &str = concat!(
        "Omit require_independent for the project leader's own review of a member's work. ",
        "Set require_independent=true on the same item only when the human requires additional independent verification. ",
        "This requires a non-leader who contributed to none of the inputs or conflict resolutions to verify the candidate snapshot or Git commit. ",
        "Keep the requirement and report the gap if the verifier or candidate is unavailable."
    );

    pub(crate) fn require_independent_schema() -> Value {
        json!({"type":"boolean","default":false,"description":Self::VERIFICATION_GUIDANCE})
    }

    /// Do not echo even purported IDs here. The transaction may add references
    /// it has already resolved in the current audience.
    pub fn safe_args(&self) -> Value {
        json!({"action":"create","item":self.item,"work_kind":self.work_kind,
            "review":self.review,"dispatch":self.dispatch,"route":self.route,
            "meeting_when":self.meeting_when,"reserve_decision":self.reserve_decision,
            "delivery":self.delivery,"require_independent":self.require_independent,
            "no_reply":self.no_reply})
    }

    pub fn effective_scope(&self, limits: WriteLimits<'_>) -> Result<EffectiveScope> {
        self.write_scope.resolve(self.work_kind, limits)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExistingGoal {
    pub action: ExistingAction,
    pub project_ref: String,
    pub order_id: String,
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Goal {
    Create(Vec<Create>),
    Existing(ExistingGoal),
}

fn bad_fields() -> Error {
    Error::Request("invalid_goal_fields".into())
}

fn check_ref(reference: &str) -> Result<()> {
    if reference.trim().is_empty()
        || reference.len() > 256
        || reference.chars().any(char::is_control)
    {
        return invalid("invalid_action_reference");
    }
    Ok(())
}

fn bind(args: &mut Value, entry: Entry<'_>, allow_pending: bool) -> Result<()> {
    let obj = args.as_object_mut().ok_or_else(bad_fields)?;
    let pending = obj.get("pending");
    match entry {
        Entry::Directory => {
            if allow_pending && pending.is_some() && !obj.contains_key("project_ref") {
                return check_ref(pending.and_then(Value::as_str).ok_or_else(bad_fields)?);
            }
            if pending.is_some() {
                return invalid("invalid_goal_target");
            }
            check_ref(
                obj.get("project_ref")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Request("project_reference_required".into()))?,
            )
        }
        Entry::Bound(instance) | Entry::Api(instance) => {
            check_ref(instance)?;
            if pending.is_some()
                || matches!(entry, Entry::Api(_)) && obj.contains_key("project_ref")
            {
                return invalid("invalid_goal_target");
            }
            if obj.get("project_ref").is_some_and(|v| v != instance) {
                return conflict("stale_project_instance");
            }
            obj.insert("project_ref".into(), json!(instance));
            Ok(())
        }
    }
}

pub fn decode_goal(args: &Value, entry: Entry<'_>, technical: bool) -> Result<Goal> {
    if matches!(entry, Entry::Api(_)) || args["action"] == "create" {
        return decode_create(args, entry, technical).map(Goal::Create);
    }
    if !args["action"].is_string() {
        return invalid("invalid_goal_action");
    }
    let mut input = args.clone();
    bind(&mut input, entry, false)?;
    let existing: ExistingGoal = serde_json::from_value(input).map_err(|_| bad_fields())?;
    check_ref(&existing.order_id)?;
    if existing.revision < 1 {
        return invalid("invalid_order_revision");
    }
    if existing.action == ExistingAction::Publish {
        if args.get("note").is_some() {
            return Err(bad_fields());
        }
    } else {
        super::field(args, "note")?;
    }
    Ok(Goal::Existing(existing))
}

fn decode_item(mut input: Value, index: i64, entry: Entry<'_>, technical: bool) -> Result<Create> {
    bind(&mut input, entry, true)?;
    super::field(&input, "outcome")?;
    for name in ["scope", "acceptance", "verification"] {
        if input.get(name).is_some() {
            if !technical {
                return invalid("technical_fields_unavailable");
            }
            super::field(&input, name)?;
        }
    }
    if input.get("override_manager").is_some() || input.get("override_source").is_some() {
        if !matches!(entry, Entry::Directory)
            || input["route"] != "leader"
            || input["override_manager"] != true
        {
            return invalid("invalid_dispatch_override");
        }
        if let Some(reference) = input.get("override_source") {
            check_ref(reference.as_str().ok_or_else(bad_fields)?)?;
        }
    }
    if let Some(value) = input.get("assignee_ref") {
        check_ref(value.as_str().ok_or_else(bad_fields)?)?;
    }
    // Serde's externally tagged unit variants also accept {"variant":null}.
    // Tool enums have a single wire spelling: a JSON string.
    for name in [
        "work_kind",
        "review",
        "dispatch",
        "route",
        "meeting_when",
        "delivery",
    ] {
        if input.get(name).is_some_and(|v| !v.is_string()) {
            return Err(bad_fields());
        }
    }
    if !input["write_scope"].is_null() && !input["write_scope"]["mode"].is_string() {
        return invalid("invalid_write_scope");
    }
    if input["after"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| !v["receipt"].is_string()))
    {
        return invalid("invalid_dispatch_dependency");
    }

    let obj = input.as_object_mut().ok_or_else(bad_fields)?;
    obj.entry("item").or_insert(json!(index));
    obj.entry("review").or_insert(json!(Review::Policy));
    obj.entry("dispatch").or_insert(json!(Dispatch::Execute));
    obj.entry("route").or_insert(json!(Route::Appointed));
    obj.entry("meeting_when")
        .or_insert(json!(MeetingWhen::None));
    obj.entry("delivery").or_insert(json!(Delivery::Policy));
    for name in ["no_reply", "reserve_decision", "require_independent"] {
        obj.entry(name).or_insert(json!(false));
    }
    if input["write_scope"].is_null() {
        input["write_scope"] = json!(WriteScope::default());
    }
    if input["after"].is_null() {
        input["after"] = json!([]);
    }
    let mut item: Create = serde_json::from_value(input).map_err(|_| bad_fields())?;
    if item.item < 1 {
        return invalid("invalid_dispatch_item");
    }
    item.write_scope.normalize();
    item.after.sort_unstable();
    item.after.dedup();
    Ok(item)
}

/// Assignment dependencies bind to the durable source. They can span multiple
/// tool calls on the same turn, so the assignment intake checks that graph.
pub(super) fn assignment_item(mut input: Value) -> Result<Create> {
    input
        .as_object_mut()
        .ok_or_else(bad_fields)?
        .remove("action");
    decode_item(input, 1, Entry::Directory, false)
}

/// Preserve receipt order. Only item references in this batch are checked
/// here. The transaction resolves registered operation IDs and their audience.
pub fn decode_create(args: &Value, entry: Entry<'_>, technical: bool) -> Result<Vec<Create>> {
    let mut input = args.clone();
    let obj = input.as_object_mut().ok_or_else(bad_fields)?;
    let api = matches!(entry, Entry::Api(_));
    if obj.remove(if api { "kind" } else { "action" }).as_ref() != Some(&json!("create")) {
        return invalid("invalid_goal_action");
    }
    let items = if let Some(values) = obj.remove("items") {
        if api || !obj.is_empty() {
            return Err(bad_fields());
        }
        let Value::Array(values) = values else {
            return Err(bad_fields());
        };
        if values.is_empty() {
            return invalid("empty_dispatch_items");
        }
        values
            .into_iter()
            .enumerate()
            .map(|(index, value)| decode_item(value, index as i64 + 1, entry, technical))
            .collect::<Result<Vec<_>>>()?
    } else {
        vec![decode_item(input, 1, entry, technical)?]
    };
    check_dependencies(&items)?;
    Ok(items)
}

/// A project answer narrows one previously admitted item. Its edges were
/// checked with the entire batch, so they must not be treated as the graph
/// of a new singleton. No answer can add, remove or redirect an edge.
pub(super) fn decode_answer(
    args: &Value,
    entry: Entry<'_>,
    technical: bool,
    saved: &Create,
) -> Result<Create> {
    let mut input = args.clone();
    let obj = input.as_object_mut().ok_or_else(bad_fields)?;
    if obj.remove("action").as_ref() != Some(&json!("create"))
        || obj.contains_key("item")
        || obj.contains_key("items")
    {
        return conflict("resume_requires_bound_item");
    }
    obj.entry("after").or_insert_with(|| json!(saved.after));
    let next = decode_item(input, saved.item, entry, technical)?;
    if next.after != saved.after {
        return conflict("dispatch_item_changed");
    }
    Ok(next)
}

fn check_dependencies(items: &[Create]) -> Result<()> {
    check_graph(
        &items
            .iter()
            .map(|v| (v.item, v.after.as_slice()))
            .collect::<Vec<_>>(),
    )
}
pub(super) fn check_graph(items: &[(i64, &[After])]) -> Result<()> {
    let mut remaining = BTreeMap::new();
    let mut dependents = BTreeMap::<i64, Vec<i64>>::new();
    for &(number, _) in items {
        if remaining.insert(number, 0usize).is_some() {
            return invalid("duplicate_dispatch_item");
        }
    }
    for &(number, deps) in items {
        for dep in deps {
            match dep {
                After::Operation { operation_id, .. } => check_ref(operation_id)?,
                After::Item { item: parent, .. } => {
                    if !remaining.contains_key(parent) {
                        return invalid("unknown_dispatch_item");
                    }
                    *remaining.get_mut(&number).unwrap() += 1;
                    dependents.entry(*parent).or_default().push(number);
                }
            }
        }
    }
    let mut ready: Vec<_> = remaining
        .iter()
        .filter_map(|(&n, &count)| (count == 0).then_some(n))
        .collect();
    let mut visited = 0;
    while let Some(next) = ready.pop() {
        visited += 1;
        for key in dependents.get(&next).into_iter().flatten() {
            let count = remaining.get_mut(key).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.push(*key);
            }
        }
    }
    if visited != items.len() {
        return invalid("cyclic_dispatch_dependency");
    }
    Ok(())
}
