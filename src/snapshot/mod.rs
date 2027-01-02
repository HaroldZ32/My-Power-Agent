//! Project-local immutable snapshots. The control plane handles bytes, while
//! the mailbox actor owns intents, immutable records and all mutable bindings.
mod git;
pub(crate) mod material;
mod service;
pub(crate) mod source;
pub(crate) mod tree;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FORMAT: &str = "mpa-tree-v1-sha256";

pub(crate) fn empty_import_key(review: &str) -> String {
    format!("internal:secretary:empty:{review}")
}

pub(crate) fn import_input(
    project: &str,
    location: &std::path::Path,
    commit: Option<&str>,
    digest: &str,
) -> String {
    crate::store::sha256_hex(&serde_json::json!([project, location, commit, digest]).to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub id: String,
    pub uid: String,
    pub format: String,
    pub root: String,
    pub parents: Vec<String>,
    pub purpose: String,
    pub source: Source,
    pub created_ms: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Source {
    pub order_id: Option<String>,
    pub order_version: Option<u64>,
    pub run: Option<String>,
    pub evidence: Value,
    pub external: Option<External>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct External {
    pub kind: String,
    pub identity: String,
    pub path: String,
    pub version: String,
}

/// Internal commands are constructed exclusively by the control plane.
/// The wire protocol has no equivalent of Reserve, Publish, or Collected.
#[derive(Clone, Debug)]
pub struct Ledger {
    pub(crate) project: String,
    pub(crate) uid: String,
    pub(crate) op: Op,
}

#[derive(Clone, Debug)]
pub(crate) enum Op {
    Delivery(Box<crate::delivery::Event>),
    ReviewVersion {
        decision: Value,
        proof: Box<VersionProof>,
    },
    Version {
        request: Value,
        proof: Option<Box<VersionProof>>,
    },
    Compose {
        id: String,
        step: usize,
        result: CompositionResult,
    },
    Run(String, RunOp),
    Import(Box<Import>),
    Migration(Box<Migration>),
    Scope,
    Unfinished,
    Record(String),
    Recall {
        key: String,
        input: String,
    },
    Reserve {
        key: String,
        input: String,
        snapshot: Box<Snapshot>,
    },
    Publish(String),
    Quarantine(String),
    List {
        after: String,
    },
    Pin {
        id: String,
        retain: bool,
    },
    PreviewGc,
    Collect(String),
    Collected(Vec<String>),
}

/// Computed by the snapshot service after reading and verifying both trees.
#[derive(Clone, Debug)]
pub(crate) struct VersionProof {
    pub from: String,
    pub to: String,
    pub from_root: String,
    pub to_root: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum CompositionResult {
    Saved(String),
    Conflict { input: String, paths: Vec<String> },
    Failed(String),
}

pub(crate) fn composition_parents(left: &str, right: &str) -> Vec<String> {
    let mut parents = vec![left.to_owned()];
    if left != right {
        parents.push(right.to_owned());
    }
    parents
}

pub(crate) fn resolution(row: &Value, step: usize) -> Option<&Value> {
    row["resolutions"]
        .as_array()?
        .iter()
        .find(|r| r["step"] == step)
}

#[derive(Clone, Debug)]
pub(crate) enum RunOp {
    Inspect,
    Unavailable,
    Resume,
    Prepared {
        identity: String,
        candidate: Value,
        restored: bool,
    },
    Seal(Value),
    Attach {
        output: String,
        artifact: Option<String>,
    },
    Keep(String),
    Clean,
}

pub(crate) fn writable_path(path: &str) -> bool {
    path == "."
        || (path.len() <= tree::MAX_PATH
            && !path.chars().any(char::is_control)
            && path.split('/').all(tree::safe_name))
}

pub(crate) fn includes(paths: &[String], path: &str) -> bool {
    paths
        .iter()
        .any(|p| p == "." || p == path || path.strip_prefix(p).is_some_and(|s| s.starts_with('/')))
}

#[derive(Clone, Debug)]
pub(crate) enum Migration {
    Status,
    Pause(String),
    Inspect(String),
    Inputs,
    Cancel(String),
    Prepare {
        id: String,
        plan: Value,
    },
    Activate {
        id: String,
        digest: String,
        data: String,
    },
    PreviewRollback(String),
    Rollback {
        id: String,
        digest: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum Import {
    Lookup {
        key: String,
        input: String,
    },
    Begin {
        key: String,
        input: String,
        snapshot: Box<Snapshot>,
        data: String,
    },
    Publish {
        id: String,
    },
    Cancel {
        id: String,
    },
    Pending,
}

pub(crate) fn reserved_fields(reply: &Value) -> bool {
    [
        "commit",
        "snapshot_id",
        "_changed_paths",
        "artifact_id",
        "snapshot_base",
    ]
    .iter()
    .any(|k| reply.get(k).is_some())
}

pub(crate) async fn verify_restore(
    dir: &std::path::Path,
    uid: &str,
    snapshots: &[Snapshot],
) -> std::io::Result<()> {
    let repo = git::BareGit::open(dir, uid, false).await?;
    for snapshot in snapshots {
        // Decode every manifest, tree and blob with the normal restore path.
        repo.read(snapshot).await?;
    }
    Ok(())
}
