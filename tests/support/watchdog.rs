use super::{HarnessKind, HostRole, MockHostController, RuntimeTestHarness};
use agent_channel::orchestrator::host::HarnessHost;
use std::time::Duration;

/// A mock becomes alive in start_host, before its listener, session and retry
/// history are ready. Crash only the registered captain after each recovery.
pub(super) async fn exhaust_leader_retries(
    h: &RuntimeTestHarness,
    ctrl: &MockHostController,
    agent_id: &str,
    kind: HarnessKind,
    timeout: Duration,
) {
    let mut events = h.cp.subscribe_events();
    let mut pid = h.hooks.registry().captain_pid(agent_id).unwrap();
    for crash in 1..=3 {
        let captain = ctrl
            .hosts
            .lock()
            .unwrap()
            .iter()
            .find(|host| host.pid() == Some(pid))
            .cloned()
            .expect("registered captain must be alive");
        assert_eq!(captain.kind(), kind);
        assert_eq!(captain.last_role(), Some(HostRole::Captain));
        captain.simulate_crash(Some(137), Some("SIGKILL"));

        let event = tokio::time::timeout(timeout, async {
            loop {
                let event = events.recv().await.unwrap();
                if event.agent_id.as_deref() == Some(agent_id)
                    && (matches!(event.kind.as_str(), "agent_degraded" | "leader_degraded")
                        || event.kind == "host_resumed" && event.payload["role"] == "captain")
                {
                    break event;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing recovery result for {agent_id} after crash #{crash}"));
        if crash == 3 {
            assert_eq!(event.kind, "leader_degraded");
        } else {
            assert_eq!(event.kind, "host_resumed");
            assert_eq!(event.payload["attempt"], crash);
            let replacement = h.hooks.registry().captain_pid(agent_id).unwrap();
            assert_ne!(replacement, pid);
            assert_eq!(event.payload["pid"], replacement);
            pid = replacement;
        }
    }
    let agent = h.cp.get_agent(agent_id).await.unwrap();
    assert_eq!(agent.lifecycle_status, "degraded");
    assert_eq!(agent.recovery_attempts, 2);
}
