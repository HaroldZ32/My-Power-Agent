use super::*;
use crate::snapshot::{includes, writable_path};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Unrestricted,
    Restricted,
}

/// This is only a user ceiling. Missing and empty allow lists never mean
/// that a project, parent or technical plan has granted any paths.
#[derive(Clone, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WriteScope {
    pub mode: Mode,
    #[serde(default, deserialize_with = "null_as_default")]
    pub allow: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub exclude: Vec<String>,
}

/// Both grants must be supplied independently. An empty slice denies writes.
/// Use an absent plan for intake checks only, before the Leader plans.
#[derive(Clone, Copy, Debug)]
pub struct WriteLimits<'a> {
    pub inbound: &'a [String],
    pub current: &'a [String],
    pub parent: Option<&'a EffectiveScope>,
    pub plan: Option<&'a [String]>,
}

/// Keep exclusions with the positive roots through claim and final diff
/// inspection. A positive list alone cannot describe a subtree with holes.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EffectiveScope {
    pub allow: Vec<String>,
    pub exclude: Vec<String>,
}

impl EffectiveScope {
    /// Test an actual file path. Callers must use verified file entries,
    /// reject unsafe links and provide both sides of a rename.
    pub fn allows(&self, path: &str) -> bool {
        path != "."
            && writable_path(path)
            && includes(&self.allow, path)
            && !includes(&self.exclude, path)
    }

    /// Accept only fully authorized subtrees when passing a positive list
    /// to an older consumer that cannot enforce exclusions itself.
    pub fn allows_subtree(&self, path: &str) -> bool {
        writable_path(path)
            && includes(&self.allow, path)
            && !includes(&self.exclude, path)
            && !self.exclude.iter().any(|p| descendant(path, p))
    }
}

fn descendant(root: &str, path: &str) -> bool {
    root == "." || root == path || path.strip_prefix(root).is_some_and(|s| s.starts_with('/'))
}

fn check(paths: &[String]) -> Result<()> {
    if paths.iter().any(|p| !writable_path(p)) {
        return invalid("invalid_write_paths");
    }
    Ok(())
}

// Collapse redundant subtrees only after checking every input. A broader
// valid root must never conceal a malformed child.
fn canonical(paths: &mut Vec<String>) {
    if paths.iter().any(|p| p == ".") {
        *paths = vec![".".into()];
        return;
    }
    paths.sort_unstable();
    paths.dedup();
    let mut roots = Vec::new();
    for path in paths.drain(..) {
        if !includes(&roots, &path) {
            roots.push(path);
        }
    }
    *paths = roots;
}

fn intersect(a: &[String], b: &[String]) -> Vec<String> {
    let mut paths: Vec<_> = a
        .iter()
        .filter(|p| includes(b, p))
        .chain(b.iter().filter(|p| includes(a, p)))
        .cloned()
        .collect();
    canonical(&mut paths);
    paths
}

fn subtract(allow: &mut Vec<String>, exclude: &[String]) -> Result<()> {
    allow.retain(|p| !includes(exclude, p));
    if allow.is_empty() {
        return conflict("empty_write_scope");
    }
    Ok(())
}

impl WriteScope {
    pub(super) fn normalize(&mut self) {
        for paths in [&mut self.allow, &mut self.exclude] {
            if check(paths).is_ok() {
                canonical(paths);
            }
        }
    }

    /// A structurally valid array can contain an item still needing a
    /// boundary from the user. Classify it before any external reservation.
    pub fn validate(&self, kind: WorkKind) -> Result<()> {
        check(&self.allow)?;
        check(&self.exclude)?;
        let empty = self.allow.is_empty() && self.exclude.is_empty();
        match (self.mode, empty) {
            (Mode::Restricted, true) => return invalid("missing_write_scope"),
            (Mode::Unrestricted, false) => return invalid("conflicting_write_scope"),
            _ => (),
        }
        self.check_work_kind(kind)
    }

    // Only rule out intrinsically empty scopes before a team is appointed.
    // This check yields no grant. Resolve against both real grants at issue.
    pub(in crate::store::work) fn check_possible_change(&self) -> Result<()> {
        if self.allow.is_empty() {
            if includes(&self.exclude, ".") {
                return conflict("empty_write_scope");
            }
            return Ok(());
        }
        subtract(&mut self.allow.clone(), &self.exclude)
    }

    pub(in crate::store::work) fn check_work_kind(&self, kind: WorkKind) -> Result<()> {
        if kind == WorkKind::ReadOnly && !self.allow.is_empty() {
            return invalid("read_only_goal_has_writes");
        }
        Ok(())
    }

    pub fn resolve(&self, kind: WorkKind, limits: WriteLimits<'_>) -> Result<EffectiveScope> {
        self.validate(kind)?;
        let mut exclude = self.exclude.clone();
        if let Some(parent) = limits.parent {
            check(&parent.exclude)?;
            exclude.extend(parent.exclude.iter().cloned());
        }
        canonical(&mut exclude);
        if kind == WorkKind::ReadOnly {
            if limits.plan.is_some_and(|paths| !paths.is_empty()) {
                return conflict("read_only_assignment");
            }
            return Ok(EffectiveScope {
                allow: Vec::new(),
                exclude,
            });
        }
        check(limits.inbound)?;
        check(limits.current)?;
        let mut allow = intersect(limits.inbound, limits.current);
        if !self.allow.is_empty() {
            allow = intersect(&allow, &self.allow);
        }
        if let Some(parent) = limits.parent {
            check(&parent.allow)?;
            allow = intersect(&allow, &parent.allow);
        }
        if let Some(paths) = limits.plan {
            check(paths)?;
            allow = intersect(&allow, paths);
        }
        subtract(&mut allow, &exclude)?;
        Ok(EffectiveScope { allow, exclude })
    }

    /// Amend only the user layer. An omitted cap leaves the former cap
    /// intact. Never serialize a disjoint intersection as an empty allow list
    /// because it would be decoded as an exclusion-only scope on replay.
    pub fn narrow(&self, extra: &Self, kind: WorkKind) -> Result<Self> {
        extra.validate(kind)?;
        if self.mode == Mode::Restricted && self.allow.is_empty() && self.exclude.is_empty() {
            if extra.mode != Mode::Restricted {
                return invalid("missing_write_scope");
            }
            return Ok(extra.clone());
        }
        self.validate(kind)?;
        let mut merged = self.clone();
        if extra.mode == Mode::Restricted {
            merged.mode = Mode::Restricted;
            merged.exclude.extend(extra.exclude.iter().cloned());
            if !extra.allow.is_empty() {
                if merged.allow.is_empty() {
                    merged.allow.clone_from(&extra.allow);
                } else {
                    merged.allow = intersect(&merged.allow, &extra.allow);
                    if merged.allow.is_empty() {
                        return conflict("empty_write_scope");
                    }
                }
            }
        }
        merged.normalize();
        if !merged.allow.is_empty() {
            subtract(&mut merged.allow, &merged.exclude)?;
        }
        Ok(merged)
    }
}
