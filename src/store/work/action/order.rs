//! Workbench controls for an observed board. The reference to a member
//! resolves against the caller's captured appointment as well as the live one.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum OrderAction {
    Create {
        project_ref: String,
        #[serde(default = "policy", skip_serializing_if = "is_policy")]
        review: Review,
        parent: String,
        parent_version: u64,
        assignee_ref: String,
        outcome: String,
        scope: String,
        acceptance: String,
        work_kind: WorkKind,
        #[serde(default)]
        write_scope: WriteScope,
    },
    Reassign {
        project_ref: String,
        #[serde(default = "policy", skip_serializing_if = "is_policy")]
        review: Review,
        order_id: String,
        revision: u64,
        assignee_ref: String,
    },
    Move {
        project_ref: String,
        #[serde(default = "policy", skip_serializing_if = "is_policy")]
        review: Review,
        order_id: String,
        revision: u64,
        board_version: u64,
        position: u64,
    },
    Priority {
        project_ref: String,
        #[serde(default = "policy", skip_serializing_if = "is_policy")]
        review: Review,
        board_version: u64,
        priority: u64,
    },
}

fn policy() -> Review {
    Review::Policy
}

fn is_policy(review: &Review) -> bool {
    *review == Review::Policy
}

pub fn decode_order(args: &Value, entry: Entry<'_>) -> Result<(i64, OrderAction)> {
    let mut input = args.clone();
    bind(&mut input, entry, false)?;
    let item = input
        .as_object_mut()
        .unwrap()
        .remove("item")
        .map_or(Some(1), |i| i.as_i64().filter(|i| *i > 0))
        .ok_or_else(bad_fields)?;
    for field in ["order_id", "assignee_ref", "parent"] {
        if let Some(v) = input.get(field) {
            check_ref(v.as_str().ok_or_else(bad_fields)?)?;
        }
    }
    for k in ["parent_version", "revision", "board_version", "position"] {
        if input
            .get(k)
            .is_some_and(|v| v.as_i64().is_none_or(|n| n < 1))
        {
            return Err(bad_fields());
        }
    }
    if input.get("work_kind").is_some_and(|v| !v.is_string())
        || input
            .get("priority")
            .is_some_and(|v| v.as_u64().is_none_or(|n| n > 100))
    {
        return Err(bad_fields());
    }
    let op: OrderAction = serde_json::from_value(input).map_err(|_| bad_fields())?;
    if let OrderAction::Create {
        work_kind,
        write_scope,
        ..
    } = &op
    {
        for k in ["outcome", "scope", "acceptance"] {
            super::super::field(args, k)?;
        }
        write_scope.validate(*work_kind)?;
        if !write_scope.exclude.is_empty()
            || (*work_kind == WorkKind::Change && write_scope.allow.is_empty())
        {
            return invalid("explicit_child_scope_required");
        }
    }
    Ok((item, op))
}
