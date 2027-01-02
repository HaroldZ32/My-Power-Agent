//! Private assignments are keyed by the authenticated human source, not a
//! model call. Only the transactional inbox consumer can advance an effect.
use super::*;
use database::assignments::{Locator, SourceKind, SourceRef};
use decide::{Binding, Block, Facts, InFlight, Intent, Route, Step};
use rusqlite::Transaction;
mod advance;
pub(super) mod approval;
mod command;
pub(super) mod coordinated;
pub(super) mod creation;
mod decide;
mod execution;
pub(super) use execution::unknown_attempt;
mod facts;
pub(super) mod inbox;
pub(super) mod issuance;
mod node;
mod outbox;
mod planning;
pub(super) mod staffing;
pub(super) mod supplement;
pub(super) mod team;

// An older consumer must leave a new entry pending when it cannot
// reconcile project receipts. Prior ceilings retain their original powers.
pub(super) const CAPABILITY: &str = "manager_projects";
const DISPATCH_V1: &str = "manager_dispatch";
fn dispatch_capable(capability: &Value) -> bool {
    matches!(capability.as_str(), Some(DISPATCH_V1 | CAPABILITY))
}
fn supported(capability: &Value) -> bool {
    matches!(
        capability.as_str(),
        Some("intake" | "manager_plan" | DISPATCH_V1 | CAPABILITY)
    )
}
pub(super) use planning::{alerts, questions, recover_attention, refresh_attention, runtime};
mod tools;
mod view;
pub use tools::{assignment_tools, configure_coordinated_tools, is_assignment_tool};

pub(in crate::store) use advance::consume;
pub(super) use command::{can_intake, consumed_answer, execute, Input};
pub(in crate::store) use node::install;
pub(super) use node::origin;
pub(super) use outbox::{invalidate, Scope};
pub(super) use view::{arrangement, check_evidence, handoffs, host_page, joint, matters, page};

#[cfg(test)]
mod tests;
