//! A foreground native tool can run without producing output. A pending call
//! is not enough: on Linux also check that its child processes are advancing.
//! No command line, environment, file path or raw process id enters the ledger.
#[cfg(target_os = "linux")]
use super::liveness::PROBE_TIMEOUT;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use tokio::time::timeout;

pub(super) type Sample = BTreeMap<(u32, u64), u64>;

#[derive(Clone, Default)]
pub(super) struct Commands {
    running: BTreeSet<String>,
    baseline: BTreeSet<(u32, u64)>,
    previous: Sample,
}

impl Commands {
    pub(super) async fn new(group: Option<u32>) -> Self {
        Self {
            baseline: sample(group, Vec::new()).await.into_keys().collect(),
            ..Self::default()
        }
    }
    pub(super) fn started(&mut self, name: &str, id: Option<String>) {
        if matches!(
            name.split_whitespace().next(),
            Some(
                "bash"
                    | "shell"
                    | "exec_command"
                    | "commandExecution"
                    | "run_command"
                    | "terminal"
                    | "test"
            )
        ) {
            self.running.insert(id.unwrap_or_else(|| name.into()));
        }
    }
    pub(super) fn update(&mut self, name: &str, id: Option<&str>, status: &str) {
        if status != "running" {
            self.running.remove(id.unwrap_or(name));
        }
    }
    pub(super) fn pending(&self) -> bool {
        !self.running.is_empty()
    }
    pub(super) fn advancing(&mut self, current: Sample) -> bool {
        let changed = advanced(&self.previous, &current);
        self.previous = current;
        changed
    }
    pub(super) async fn busy(&mut self, group: Option<u32>) -> bool {
        if !self.pending() {
            return false;
        }
        let mut current = sample(group, Vec::new()).await;
        current.retain(|id, _| !self.baseline.contains(id));
        // Exit, reparenting and an idle new process do not buy another
        // lease. A process that reused a PID starts with a fresh birth key.
        self.advancing(current)
    }
}

fn advanced(previous: &Sample, current: &Sample) -> bool {
    current
        .iter()
        .any(|(identity, ticks)| *ticks > previous.get(identity).copied().unwrap_or_default())
}

#[cfg(not(target_os = "linux"))]
pub(super) async fn sample(_: Option<u32>, _: Vec<u32>) -> Sample {
    Sample::new()
}

#[cfg(target_os = "linux")]
pub(super) async fn sample(group: Option<u32>, jobs: Vec<u32>) -> Sample {
    let group = group.filter(|g| *g > 1);
    if group.is_none() && jobs.is_empty() {
        return Sample::new();
    }
    timeout(
        PROBE_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let mut processes: Vec<_> = group.map(|g| (g, g)).into_iter().collect();
            let mut result = Sample::new();
            let start = std::time::Instant::now();
            // Resident exec jobs are children of this daemon, separate from
            // the harness. Only examine foreground groups owned by the
            // exact session, and verify the edge even for the group leader.
            for pid in jobs {
                if start.elapsed() >= PROBE_TIMEOUT {
                    break;
                }
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                    continue;
                };
                if let Some((birth, ticks, child_group)) =
                    counters(&stat, pid, std::process::id(), pid)
                {
                    if result.insert((pid, birth), ticks).is_none() {
                        processes.push((pid, child_group));
                    }
                }
            }
            while let Some((parent, parent_group)) = processes.pop() {
                if start.elapsed() >= PROBE_TIMEOUT {
                    break;
                }
                let Ok(tasks) = std::fs::read_dir(format!("/proc/{parent}/task")) else {
                    continue;
                };
                for task in tasks.flatten() {
                    let Ok(children) = std::fs::read_to_string(task.path().join("children")) else {
                        continue;
                    };
                    for pid in children
                        .split_whitespace()
                        .filter_map(|s| s.parse::<u32>().ok())
                    {
                        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                            continue;
                        };
                        if let Some((birth, ticks, child_group)) =
                            counters(&stat, pid, parent, parent_group)
                        {
                            if result.insert((pid, birth), ticks).is_none() {
                                processes.push((pid, child_group));
                            }
                        }
                    }
                }
            }
            result
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn counters(stat: &str, pid: u32, parent: u32, parent_group: u32) -> Option<(u64, u64, u32)> {
    let fields = stat
        .rsplit_once(')')?
        .1
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    let value = |index: usize| fields.get(index)?.parse::<u64>().ok();
    // Pi creates a separate process group for native shell commands. Admit
    // that child only through the verified parent edge. Never traverse all
    // members of an unrelated group or use this observation to send signals.
    let group = u32::try_from(value(2)?).ok()?;
    if matches!(*fields.first()?, "Z" | "X")
        || value(1)? != u64::from(parent)
        || (group != parent_group && group != pid)
    {
        return None;
    }
    Some((value(19)?, value(11)?.saturating_add(value(12)?), group))
}

#[cfg(all(target_os = "linux", test))]
#[test]
fn v20_checks_only_live_children_of_the_original_host() {
    let line = "90 (task) name) R 81 80 0 0 0 0 0 0 0 0 7 2 0 0 0 0 0 0 420";
    assert_eq!(counters(line, 90, 81, 80), Some((420, 9, 80)));
    assert_eq!(counters(line, 90, 81, 82), None);
    assert_eq!(counters(line, 90, 80, 80), None);
    assert_eq!(counters(&line.replace(" R ", " Z "), 90, 81, 80), None);
    let detached = line.replace("81 80", "81 90");
    assert_eq!(counters(&detached, 90, 81, 80), Some((420, 9, 90)));
    assert_eq!(counters(&detached, 90, 83, 80), None);
}

#[test]
fn v20_requires_advancing_ticks_not_just_changes_in_process_count() {
    let before = Sample::from([((12, 11), 17), ((19, 11), 1)]);
    assert!(!advanced(&before, &before));
    assert!(!advanced(&before, &Sample::from([((12, 11), 17)])));
    assert!(!advanced(&before, &Sample::from([((12, 12), 0)])));
    assert!(advanced(&before, &Sample::from([((12, 11), 18)])));
    assert!(advanced(&before, &Sample::from([((12, 12), 5)])));
}
