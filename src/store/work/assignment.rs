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
mod node;
mod outbox;
mod tools;
mod view;
pub use tools::{assignment_tools, is_assignment_tool};

pub(in crate::store) use advance::consume;
pub(super) use command::{can_intake, consumed_answer, execute, Input};
pub(in crate::store) use node::install;
pub(super) use node::origin;
pub(super) use outbox::{invalidate, Scope};
pub(super) use view::{check_evidence, page};

#[cfg(test)]
mod tests;
