//! A Run gets a fresh host. Record its initialization replies. No additional
//! process needs access to the project or its credentials.
use super::{HarnessKind, HostCapabilities, HostExecutionMode, HostStartInfo};
use serde::Serialize;
use serde_json::Value;
use std::sync::Mutex;

pub const MCP_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Clone, Debug)]
pub enum RunUpdate {
    Host(HostReport),
    Session(SessionReport),
    Mcp(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct HostReport {
    transport: &'static str,
    mode: HostExecutionMode,
    version: Option<String>,
    agent_version: Option<String>,
    protocol_version: Option<u64>,
    adapter: HostCapabilities,
    managed_process: bool,
    resume_reported: Option<bool>,
    workspace_commit: Option<String>,
    pub(crate) compatible: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SessionReport {
    model: Option<String>,
    model_version: Option<String>,
}

#[derive(Default)]
struct Sample {
    version: Option<String>,
    package: Option<String>,
    protocol_version: Option<u64>,
    incompatible: bool,
    resume_reported: Option<bool>,
    session: SessionReport,
}

#[derive(Default)]
pub struct RunProbe(Mutex<Sample>);

// Never preserve the full user agent, platform, command line, or credentials
// that may accompany a version string in a native initialization reply.
pub(super) fn version(raw: &str) -> Option<String> {
    let raw = raw.strip_prefix('v').unwrap_or(raw);
    if raw.is_empty() || raw.len() > 48 {
        return None;
    }
    if raw.len() == 10
        && raw.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Some(raw.to_owned());
    }
    let mut parts = raw.splitn(2, '-');
    let number = parts.next()?;
    if !number.contains('.')
        || !number
            .split('.')
            .all(|n| !n.is_empty() && n.len() <= 8 && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if let Some(pre) = parts.next() {
        if !["rc", "dev", "alpha", "beta", "preview", "canary", "nightly"]
            .iter()
            .any(|label| {
                pre.strip_prefix(label).is_some_and(|s| {
                    s.bytes()
                        .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-')
                })
            })
        {
            return None;
        }
    }
    Some(raw.to_owned())
}

pub(crate) fn model(value: &str) -> Option<String> {
    if !value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || value.len() > 160
        || value.contains("://")
        || value.split(['/', ':']).any(|part| {
            matches!(part, "" | "." | "..")
                || ["sk-", "ghp_", "ghs_", "github_pat_"]
                    .iter()
                    .any(|s| part.starts_with(s))
        })
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:/-+".contains(&b))
    {
        return None;
    }
    Some(value.to_owned())
}

impl RunProbe {
    pub(super) fn reset(&self) {
        *self.0.lock().unwrap() = Sample::default();
    }

    pub(super) fn initialize(&self, kind: HarnessKind, reply: &Value) {
        let mut sample = Sample::default();
        match kind {
            HarnessKind::Codex => {
                sample.version = reply["userAgent"]
                    .as_str()
                    .and_then(|s| s.split_ascii_whitespace().next())
                    .and_then(|s| s.rsplit_once('/'))
                    .and_then(|(_, v)| version(v));
            }
            HarnessKind::Agy | HarnessKind::Dsh => {
                sample.version = reply["agentInfo"]["version"].as_str().and_then(version);
                sample.protocol_version = reply["protocolVersion"].as_u64();
                sample.incompatible =
                    reply.get("protocolVersion").is_some() && sample.protocol_version != Some(1);
                sample.resume_reported = reply["agentCapabilities"]["loadSession"].as_bool();
            }
            HarnessKind::Pi => {
                sample.version = reply["sdk_version"].as_str().and_then(version);
            }
        }
        *self.0.lock().unwrap() = sample;
    }

    pub(super) fn session(&self, actual: Option<&str>, revision: Option<&str>) {
        self.0.lock().unwrap().session = SessionReport {
            model: actual.and_then(model),
            model_version: revision.and_then(version),
        };
    }

    pub(super) fn checked_model(
        &self,
        requested: Option<&str>,
        actual: Option<&str>,
        revision: Option<&str>,
    ) -> Result<(), super::host::HostError> {
        self.session(actual, revision);
        if let (Some(expected), Some(observed)) = (requested, actual) {
            if !expected.trim().is_empty() && expected.trim() != observed {
                return Err(super::host::HostError::Protocol(
                    "host_model_mismatch".into(),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn reported_model(&self) -> Option<String> {
        self.0.lock().unwrap().session.model.clone()
    }

    pub(super) fn observed(&self) -> bool {
        self.0.lock().unwrap().session.model.is_some()
    }

    pub(super) fn package(&self, installed: &str) {
        self.0.lock().unwrap().package = version(installed);
    }

    pub(super) fn host(
        &self,
        kind: HarnessKind,
        start: &HostStartInfo,
        adapter: HostCapabilities,
        workspace_commit: Option<String>,
    ) -> HostReport {
        let sample = self.0.lock().unwrap();
        let transport = match (start.mode, kind) {
            (HostExecutionMode::HeadlessFallback, _) => "headless",
            (_, HarnessKind::Codex) => "app-server",
            (_, HarnessKind::Dsh | HarnessKind::Agy) => "acp",
            (_, HarnessKind::Pi) => "pi-stdio",
        };
        HostReport {
            transport,
            mode: start.mode,
            version: sample.package.clone().or_else(|| sample.version.clone()),
            agent_version: matches!(kind, HarnessKind::Dsh | HarnessKind::Agy)
                .then(|| sample.version.clone())
                .flatten(),
            protocol_version: sample.protocol_version,
            adapter,
            managed_process: start.pid.is_some(),
            workspace_commit,
            resume_reported: sample.resume_reported,
            compatible: adapter.implemented && !sample.incompatible,
        }
    }

    pub(super) fn opened(&self) -> RunUpdate {
        RunUpdate::Session(self.0.lock().unwrap().session.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn version_labels_exclude_private_platform_data_and_treat_unknown_as_unknown() {
        for bad in [
            "",
            "unknown",
            "0.8.1 /private",
            "0.8.1-secret",
            "1.2.3?key=test",
            "99..2",
        ] {
            assert_eq!(version(bad), None);
        }
        for good in ["0.2.2-rc.5", "1.10.0", "2026-01-02"] {
            assert_eq!(version(good).as_deref(), Some(good));
        }
        for bad in [
            "sk-key",
            "/tmp/local",
            "http://example.com",
            "one two",
            "secret=x",
        ] {
            assert!(model(bad).is_none());
        }
        let p = RunProbe::default();
        p.initialize(
            HarnessKind::Agy,
            &json!({"agentInfo":{"version":"1.6.0"},"protocolVersion":1}),
        );
        p.session(Some("local/next"), None);
        p.reset();
        let sample = p.0.lock().unwrap();
        assert!(sample.version.is_none() && sample.session.model.is_none());
    }
}
