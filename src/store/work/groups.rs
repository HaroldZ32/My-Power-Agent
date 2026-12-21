//! A named group describes collaboration within one existing project. No
//! group operation grants a project role or dispatches, reviews or runs work.
use super::*;
mod schema;
pub(in crate::store) use schema::initialize_groups;
