use crate::orchestrator::host::{
    HarnessHost, HostCapabilities, HostConfig, HostError, HostEvent, HostFuture, HostRole,
    HostStartInfo, SessionSpec, SessionStartInfo,
};
use crate::orchestrator::HarnessKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;
use tokio::sync::broadcast;

pub struct DshHost {
    role: HostRole,
    events: broadcast::Sender<HostEvent>,
    alive: AtomicBool,
    pid: RwLock<Option<u32>>,
}

impl DshHost {
    pub fn new(role: HostRole) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            role,
            events,
            alive: AtomicBool::new(false),
            pid: RwLock::new(None),
        }
    }

    pub fn role(&self) -> HostRole {
        self.role
    }
}

impl HarnessHost for DshHost {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Dsh
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            implemented: false,
            supports_multiplexing: true,
            supports_resume: true,
            supports_headless_fallback: true,
        }
    }

    fn start_host<'a>(&'a self, _config: &'a HostConfig) -> HostFuture<'a, HostStartInfo> {
        Box::pin(async move {
            Err(HostError::Unavailable(
                "DshHost adapter is a stub in M4.1 (activated in M4.3)".into(),
            ))
        })
    }

    fn start_session<'a>(&'a self, _spec: &'a SessionSpec) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            Err(HostError::Unavailable(
                "DshHost adapter is a stub in M4.1 (activated in M4.3)".into(),
            ))
        })
    }

    fn resume_session<'a>(
        &'a self,
        _session_id: &'a str,
        _external_id: Option<&'a str>,
        _prompt: &'a str,
    ) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            Err(HostError::Unavailable(
                "DshHost adapter is a stub in M4.1 (activated in M4.3)".into(),
            ))
        })
    }

    fn send_prompt<'a>(&'a self, _session_id: &'a str, _prompt: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            Err(HostError::Unavailable(
                "DshHost adapter is a stub in M4.1 (activated in M4.3)".into(),
            ))
        })
    }

    fn cancel_session<'a>(&'a self, _session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move { Ok(()) })
    }

    fn stop_host<'a>(&'a self) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.alive.store(false, Ordering::SeqCst);
            if let Ok(mut guard) = self.pid.write() {
                *guard = None;
            }
            Ok(())
        })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn pid(&self) -> Option<u32> {
        self.pid.read().ok().and_then(|g| *g)
    }
}
