//! Liveness is a local process observation. Only independent evidence or
//! a state transition clears a streak of recovery failures.
use super::{ExecManager, HashSet, HostEvent, HostHandle};
use crate::orchestrator::commands::{self, Commands, Sample};
use crate::orchestrator::liveness;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Progress {
    advanced: i64,
    probed: bool,
    evidence: Arc<HashSet<String>>,
    waiting: HashSet<String>,
    commands: Commands,
    next_sample: i64,
    busy: bool,
    reported: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum State {
    Working,
    Waiting,
    Probe,
    CommandReview,
    Stalled,
}

impl Progress {
    pub(super) fn new(now: i64) -> Self {
        Self {
            advanced: now,
            probed: false,
            evidence: Default::default(),
            waiting: Default::default(),
            commands: Commands::default(),
            next_sample: now,
            busy: false,
            reported: false,
        }
    }

    pub(super) fn advance(&mut self, now: i64) {
        self.advanced = self.advanced.max(now);
        self.probed = false;
        self.busy = false;
        self.reported = false;
    }

    pub(super) fn resume(&mut self, now: i64) {
        self.advance(now);
        self.waiting.clear();
        self.commands = Commands::default();
    }

    pub(super) fn reconnected(&self, now: i64) -> Self {
        Self {
            evidence: self.evidence.clone(),
            ..Self::new(now)
        }
    }

    pub(super) fn event(&mut self, now: i64, event: &HostEvent) -> bool {
        let changed = match event {
            HostEvent::ToolCall {
                tool_name, call_id, ..
            } => {
                self.commands.started(tool_name, call_id.clone());
                false
            }
            HostEvent::ToolUpdate {
                tool_name,
                status,
                observation,
                call_id,
                ..
            } => {
                self.commands.update(tool_name, call_id.as_deref(), status);
                liveness::evidence(tool_name, status, observation).is_some_and(|key| {
                    !self.evidence.contains(&key) && Arc::make_mut(&mut self.evidence).insert(key)
                })
            }
            HostEvent::Interaction {
                request_id,
                pending,
                ..
            } => {
                if *pending {
                    self.waiting.insert(request_id.clone());
                    false
                } else {
                    self.waiting.remove(request_id)
                }
            }
            HostEvent::Completed { .. } => true,
            _ => false,
        };
        if changed {
            self.advance(now);
        }
        changed
    }

    // One bounded process probe before recovery. The configured stale unit
    // defaults to 60s, sharing the 120s probe / 300s stall windows with Runs.
    pub(super) fn exec(&mut self, at: i64, key: Option<String>) -> bool {
        if let Some(key) = key.filter(|k| at > self.advanced && !self.evidence.contains(k)) {
            Arc::make_mut(&mut self.evidence).insert(key);
            self.advance(at);
            return true;
        }
        false
    }

    pub(super) async fn sample(
        &self,
        now: i64,
        stale: i64,
        exec: Option<Arc<ExecManager>>,
        owner: &str,
        sub: Option<&str>,
        host: Option<&Arc<HostHandle>>,
    ) -> Option<Sample> {
        let age = now.saturating_sub(self.advanced);
        if !self.waiting.is_empty()
            || age < stale.saturating_mul(2)
            || now < self.next_sample && (self.reported || age < stale.saturating_mul(5))
        {
            return None;
        }
        let jobs = exec
            .map(|m| m.active_groups(owner, sub))
            .unwrap_or_default();
        // Multiple subagents can share a harness. Never credit an arbitrary
        // sibling's native child. Its own tracked exec groups are sufficient.
        let pid = if sub.is_none() && self.commands.pending() {
            host.and_then(|h| h.pid())
        } else {
            None
        };
        Some(commands::sample(pid, jobs).await)
    }

    pub(super) fn sampled(&mut self, now: i64, stale: i64, sample: Option<Sample>) {
        if let Some(observed) = sample {
            self.busy = self.commands.advancing(observed);
            self.next_sample = now.saturating_add(stale.saturating_mul(2));
        }
    }

    pub(super) fn assess(&mut self, now: i64, stale: i64) -> State {
        if !self.waiting.is_empty() {
            return State::Waiting;
        }
        let age = now.saturating_sub(self.advanced);
        if !self.probed && age >= stale.saturating_mul(2) {
            self.probed = true;
            return State::Probe;
        }
        if age >= stale.saturating_mul(5) {
            if self.busy {
                // Keep probing. No checkpoint or recovery credits are earned.
                return if std::mem::replace(&mut self.reported, true) {
                    State::Working
                } else {
                    State::CommandReview
                };
            }
            State::Stalled
        } else {
            State::Working
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v20_cpu_activity_keeps_probing_but_never_becomes_a_checkpoint() {
        let mut p = Progress::new(0);
        let sample = |n| Some(Sample::from([((1001, 11), n)]));
        p.sampled(200, 100, sample(1));
        assert_eq!(p.assess(200, 100), State::Probe);
        p.sampled(500, 100, sample(2));
        assert_eq!(p.assess(500, 100), State::CommandReview);
        for n in 3..50 {
            let now = 100 + n * 200;
            p.sampled(now, 100, sample(n as u64));
            assert_eq!(p.assess(now, 100), State::Working);
            assert_eq!(p.advanced, 0);
        }
        p.sampled(10_100, 100, sample(49));
        assert_eq!(p.assess(10_100, 100), State::Stalled);
    }

    #[test]
    fn v20_namespaced_reader_counts_distinct_results_without_credit_for_replays() {
        let mut progress = Progress::new(0);
        let update = |name: &str, status: &str, text: &str| HostEvent::ToolUpdate {
            session_id: "reader".into(),
            call_id: None,
            tool_name: name.into(),
            status: status.into(),
            observation: text.into(),
        };
        let read = |text| update("mcp__mpa_read__read_file", "completed", text);
        assert!(progress.event(100, &read("first document")));
        assert!(progress.event(350, &read("second document")));
        assert_eq!(progress.assess(500, 100), State::Working);
        assert!(!progress.event(600, &update("read_file", "completed", "first document")));
        assert!(!progress.event(
            650,
            &update("mcp_mpa_read_read_file", "failed", "unreadable")
        ));
        assert!(!progress.event(
            700,
            &update("mcp__unknown__read_file", "completed", "other")
        ));
        assert_eq!(progress.assess(700, 100), State::Probe);
        assert_eq!(progress.assess(850, 100), State::Stalled);
        assert!(progress.event(
            900,
            &update("commandExecution", "completed", "tests passed")
        ));
    }

    #[test]
    fn connection_activity_does_not_hide_stalls_and_real_evidence_advances() {
        let mut p = Progress::new(0);
        let read = |text: &str| HostEvent::ToolUpdate {
            session_id: "s".into(),
            call_id: None,
            tool_name: "read".into(),
            status: "completed".into(),
            observation: text.into(),
        };
        assert!(p.event(1, &read("first")));
        assert!(p.event(2, &read("second")));
        let mut resumed = p.reconnected(50);
        assert!(!resumed.event(100, &read("first")));
        assert!(!resumed.event(300, &read("second")));
        assert_eq!(resumed.assess(300, 100), State::Probe);
        assert_eq!(resumed.assess(550, 100), State::Stalled);
        assert!(!p.event(150, &read(" first ")));
        assert!(!p.event(
            151,
            &HostEvent::Heartbeat {
                session_id: "s".into(),
                timestamp_ms: i64::MAX
            }
        ));
        assert_eq!(p.assess(202, 100), State::Probe);
        assert!(!p.event(
            300,
            &HostEvent::Delta {
                session_id: "s".into(),
                text: "thinking".into()
            }
        ));
        assert_eq!(p.assess(502, 100), State::Stalled);
        assert!(p.event(503, &read("third")));
        assert_eq!(p.assess(600, 100), State::Working);
        let wait = |pending| HostEvent::Interaction {
            session_id: "s".into(),
            request_id: "decision".into(),
            pending,
        };
        assert!(!p.event(700, &wait(true)));
        assert_eq!(p.assess(1_000_000, 100), State::Waiting);
        assert!(p.event(1_000_001, &wait(false)));
        assert_eq!(p.assess(1_000_002, 100), State::Working);
    }
}
