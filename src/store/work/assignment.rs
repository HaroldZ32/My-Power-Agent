//! Private assignments are keyed by the authenticated human source, not a
//! model call. Only the transactional inbox consumer can advance an effect.
use super::*;
use database::assignments::{Locator, SourceKind, SourceRef};
use decide::{Binding, Block, Facts, InFlight, Intent, Route, Step};
use rusqlite::Transaction;
mod advance;
mod command;
mod decide;
mod facts;
pub(super) mod issuance;
mod node;
mod outbox;
mod planning;

pub(super) const CAPABILITY: &str = "manager_dispatch";
fn supported(capability: &Value) -> bool {
    matches!(
        capability.as_str(),
        Some("intake" | "manager_plan" | CAPABILITY)
    )
}
pub(super) use planning::{alerts, runtime};
mod tools;
mod view;
pub use tools::{assignment_tools, is_assignment_tool};

pub(in crate::store) use advance::consume;
pub(super) use command::{can_intake, consumed_answer, execute, Input};
pub(in crate::store) use node::install;
pub(super) use node::origin;
pub(super) use outbox::{invalidate, Scope};
pub(super) use view::{check_evidence, handoffs, page};

#[cfg(test)]
mod tests;
