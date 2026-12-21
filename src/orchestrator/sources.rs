//! Imported login material stays in the operator's state directory, outside
//! every project, backup and wire record. A revision is a sealed, allowlisted
//! copy. A display alias never participates in selection or recovery.
use super::{
    host::{HostConfig, HostError},
    HarnessKind,
};
use crate::{memory::config::ensure_private_dir, store::mint_random_hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    Codex,
    Dsh,
    Pi,
    AgyOauth,
    AgyGemini,
}

impl SourceKind {
    pub fn harness(self) -> HarnessKind {
        match self {
            Self::Codex => HarnessKind::Codex,
            Self::Dsh => HarnessKind::Dsh,
            Self::Pi => HarnessKind::Pi,
            Self::AgyOauth | Self::AgyGemini => HarnessKind::Agy,
        }
    }

    // The first file is required. No whole-directory copies or executable
    // extensions, hooks, session metadata, local caches or MCP settings.
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["auth.json", "config.toml"],
            Self::Dsh => &[".credentials.yaml", "dsh-base-url"],
            Self::Pi => &["auth.json", "models.json", "settings.json"],
            Self::AgyOauth => &["antigravity-oauth-token", "settings.json"],
            Self::AgyGemini => &["gemini.key", "gemini-base-url"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub source_id: String,
    pub revision: u64,
    pub kind: SourceKind,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SourceInfo {
    pub source_ref: SourceRef,
    pub alias: String,
    pub harness: HarnessKind,
    pub available: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    source_ref: SourceRef,
    alias: String,
    checksum: String,
}

pub(crate) struct Material(BTreeMap<&'static str, Vec<u8>>);

type Result<T> = std::result::Result<T, HostError>;
fn unavailable() -> HostError {
    HostError::Unavailable("model_source_unavailable".into())
}
fn invalid() -> HostError {
    HostError::InvalidConfig("invalid_model_source".into())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn valid_alias(alias: &str) -> bool {
    !alias.trim().is_empty() && alias.len() <= 120 && !alias.chars().any(char::is_control)
}

fn private_dir(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if !m.is_dir() || m.mode() & 0o077 != 0 || m.uid() != unsafe { libc::geteuid() } {
        return Err(unavailable());
    }
    Ok(())
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    const MAX: u64 = 2 * 1024 * 1024;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| unavailable())?;
    let m = file.metadata().map_err(|_| unavailable())?;
    if !m.is_file()
        || m.nlink() != 1
        || m.mode() & 0o7777 != 0o600
        || m.len() > MAX
        || m.uid() != unsafe { libc::geteuid() }
    {
        return Err(unavailable());
    }
    let mut bytes = vec![];
    file.take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() as u64 > MAX {
        return Err(unavailable());
    }
    Ok(bytes)
}

fn put_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| unavailable())?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| unavailable())
}

pub(crate) fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| unavailable())?;
    tmp.write_all(bytes).map_err(|_| unavailable())?;
    tmp.persist(dir.join(name)).map_err(|_| unavailable())?;
    Ok(())
}

impl Material {
    fn read(dir: &Path, kind: SourceKind) -> Result<Self> {
        let mut files = BTreeMap::new();
        for (index, &name) in kind.files().iter().enumerate() {
            let path = dir.join(name);
            if index > 0
                && fs::symlink_metadata(&path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            let bytes = read_file(&path)?;
            if index == 0 && bytes.iter().all(u8::is_ascii_whitespace) {
                return Err(unavailable());
            }
            if name.ends_with(".json")
                && !serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|v| v.is_object())
            {
                return Err(invalid());
            }
            files.insert(name, bytes);
        }
        let material = Self(files);
        if kind == SourceKind::AgyGemini {
            material.key()?;
        }
        material.endpoint()?;
        Ok(material)
    }

    fn checksum(&self) -> String {
        let mut h = Sha256::new();
        for (name, bytes) in &self.0 {
            h.update(name.as_bytes());
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(bytes);
        }
        hex::encode(h.finalize())
    }

    pub(crate) fn get(&self, name: &str) -> Option<&[u8]> {
        self.0.get(name).map(Vec::as_slice)
    }

    pub(crate) fn install(&self, name: &str, dir: &Path) -> Result<()> {
        let dest = dir.join(name);
        let Some(bytes) = self.get(name) else {
            if let Err(e) = fs::remove_file(dest) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(unavailable());
                }
            }
            return Ok(());
        };
        write_private(dir, name, bytes)
    }

    pub(crate) fn endpoint(&self) -> Result<Option<String>> {
        let Some(bytes) = self
            .get("gemini-base-url")
            .or_else(|| self.get("dsh-base-url"))
        else {
            return Ok(None);
        };
        let url = reqwest::Url::parse(std::str::from_utf8(bytes).map_err(|_| invalid())?.trim())
            .map_err(|_| invalid())?;
        if !(url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.has_host()
        {
            return Err(invalid());
        }
        Ok(Some(url.as_str().trim_end_matches('/').to_owned()))
    }

    pub(crate) fn key(&self) -> Result<&str> {
        let bytes = std::str::from_utf8(self.get("gemini.key").ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let key = bytes
            .strip_suffix("\r\n")
            .or_else(|| bytes.strip_suffix('\n'))
            .unwrap_or(bytes);
        if !(1..=4096).contains(&key.len()) || !key.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(invalid());
        }
        Ok(key)
    }
}

impl SourceRef {
    pub fn validate(&self, harness: HarnessKind) -> Result<()> {
        if !valid_id(&self.source_id) || self.revision == 0 || self.kind.harness() != harness {
            return Err(invalid());
        }
        Ok(())
    }

    fn dir(&self, state: &Path) -> Result<PathBuf> {
        self.validate(self.kind.harness())?;
        let mut path = state.join("model-sources");
        private_dir(&path)?;
        path.push(&self.source_id);
        private_dir(&path)?;
        path.push(self.revision.to_string());
        private_dir(&path)?;
        Ok(path)
    }

    pub(super) fn material(&self, state: &Path) -> Result<Material> {
        let dir = self.dir(state)?;
        let m = manifest(&dir)?;
        if m.source_ref != *self {
            return Err(unavailable());
        }
        let files = Material::read(&dir, self.kind)?;
        if files.checksum() != m.checksum {
            return Err(unavailable());
        }
        Ok(files)
    }

    pub fn available(&self, state: &Path) -> bool {
        self.installed(state) && self.material(state).is_ok()
    }

    // The mailbox can check existence without opening private credentials.
    // Adapters load the sealed bytes again immediately before launch.
    pub(crate) fn installed(&self, state: &Path) -> bool {
        self.dir(state).is_ok_and(|d| {
            manifest(&d).is_ok_and(|m| m.source_ref == *self)
                && ["source.json", self.kind.files()[0]].iter().all(|name| {
                    fs::symlink_metadata(d.join(name)).is_ok_and(|m| {
                        m.is_file()
                            && m.nlink() == 1
                            && m.mode() & 0o7777 == 0o600
                            && m.uid() == unsafe { libc::geteuid() }
                    })
                })
        })
    }
}

fn manifest(dir: &Path) -> Result<Manifest> {
    let m: Manifest =
        serde_json::from_slice(&read_file(&dir.join("source.json"))?).map_err(|_| unavailable())?;
    if !valid_alias(&m.alias) {
        return Err(unavailable());
    }
    Ok(m)
}

/// Offline import is deliberately a local filesystem operation. The daemon
/// never accepts a path or credential as an HTTP/MCP/model settings argument.
pub fn import_source(
    state: &Path,
    kind: SourceKind,
    alias: &str,
    input: &Path,
    previous: Option<&SourceRef>,
) -> Result<SourceInfo> {
    if !valid_alias(alias) || !fs::symlink_metadata(input).is_ok_and(|m| m.is_dir()) {
        return Err(invalid());
    }
    let material = Material::read(input, kind)?;
    let source_ref = if let Some(prev) = previous {
        if prev.kind != kind || manifest(&prev.dir(state)?)?.source_ref != *prev {
            return Err(invalid());
        }
        SourceRef {
            source_id: prev.source_id.clone(),
            revision: prev.revision.checked_add(1).ok_or_else(invalid)?,
            kind,
        }
    } else {
        SourceRef {
            source_id: mint_random_hex(16).map_err(|_| unavailable())?,
            revision: 1,
            kind,
        }
    };
    let root = state.join("model-sources");
    let parent = root.join(&source_ref.source_id);
    for path in [state, root.as_path(), parent.as_path()] {
        ensure_private_dir(path).map_err(|_| unavailable())?;
    }
    let dest = parent.join(source_ref.revision.to_string());
    if fs::symlink_metadata(&dest).is_ok() {
        return Err(HostError::InvalidConfig("source_revision_exists".into()));
    }
    let staging = tempfile::Builder::new()
        .prefix(".import-")
        .tempdir_in(&parent)
        .map_err(|_| unavailable())?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))
        .map_err(|_| unavailable())?;
    for (name, bytes) in &material.0 {
        put_file(&staging.path().join(name), bytes)?;
    }
    let descriptor = Manifest {
        source_ref: source_ref.clone(),
        alias: alias.to_owned(),
        checksum: material.checksum(),
    };
    put_file(
        &staging.path().join("source.json"),
        &serde_json::to_vec(&descriptor).map_err(|_| invalid())?,
    )?;
    fs::rename(staging.path(), dest).map_err(|_| unavailable())?;
    let _ = staging.keep();
    fs::File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(|_| unavailable())?;
    Ok(SourceInfo {
        source_ref,
        alias: alias.to_owned(),
        harness: kind.harness(),
        available: supports_private_sources(),
    })
}

pub(crate) fn supports_private_sources() -> bool {
    !std::env::var("MPA_FORCE_HEADLESS")
        .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub fn sources(state: &Path) -> Result<Vec<SourceInfo>> {
    let root = state.join("model-sources");
    if fs::symlink_metadata(&root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(vec![]);
    }
    private_dir(&root)?;
    let mut entries = vec![];
    for id in fs::read_dir(root).map_err(|_| unavailable())?.flatten() {
        let name = id.file_name().to_string_lossy().to_string();
        if !valid_id(&name) || private_dir(&id.path()).is_err() {
            continue;
        }
        for revision in fs::read_dir(id.path())
            .map_err(|_| unavailable())?
            .flatten()
        {
            if private_dir(&revision.path()).is_err() {
                continue;
            }
            let Ok(m) = manifest(&revision.path()) else {
                continue;
            };
            let source_ref = m.source_ref;
            if source_ref.source_id != name
                || revision.file_name() != std::ffi::OsStr::new(&source_ref.revision.to_string())
            {
                continue;
            }
            entries.push(SourceInfo {
                available: supports_private_sources() && source_ref.available(state),
                harness: source_ref.kind.harness(),
                source_ref,
                alias: m.alias,
            });
        }
    }
    entries.sort_by(|a, b| {
        a.source_ref
            .source_id
            .cmp(&b.source_ref.source_id)
            .then(a.source_ref.revision.cmp(&b.source_ref.revision))
    });
    Ok(entries)
}

impl HostConfig {
    /// Host errors may include a login path or raw provider response. Keep
    /// actionable states, never include the private session's diagnostics.
    pub(crate) fn launch_error(&self, error: &impl std::fmt::Display) -> String {
        let text = error.to_string();
        if self.source_ref.is_none() {
            return text;
        }
        for status in [
            "model_source_unavailable",
            "invalid_model_source",
            "model_source_requires_managed_session",
            "host_model_mismatch",
            "host_effort_mismatch",
            "invalid_host_effort",
            "host_effort_not_offered",
            "host_effort_rejected",
            "host_effort_requires_model",
            "host_effort_requires_managed_session",
            "pi_effort_conflict",
            "pi_model_mismatch",
            "DSH did not select the requested model",
            "requested model not offered by DSH",
            "DSH has no model selector",
            "AGY did not select the requested model",
        ] {
            if text.contains(status) {
                return status.into();
            }
        }
        "private_model_session_failed".into()
    }

    pub(crate) fn material(&self) -> Result<Option<Material>> {
        self.source_ref
            .as_ref()
            .map(|s| {
                s.validate(self.harness)?;
                s.material(&self.state_dir).map_err(|_| unavailable())
            })
            .transpose()
    }
    pub(crate) fn runtime_root(&self) -> PathBuf {
        if let Some(s) = &self.source_ref {
            self.data_dir
                .join("model-sources")
                .join(&s.source_id)
                .join(s.revision.to_string())
        } else {
            self.data_dir.clone()
        }
    }
    /// Keep only process basics. Each adapter adds its own fresh identity,
    /// private directories and explicit credentials after this call.
    pub(crate) fn isolate_login(&self, cmd: &mut Command, home: &Path) {
        if self.source_ref.is_none() {
            return;
        }
        cmd.env_clear().env("MPA_ISOLATED_MODEL", "1");
        for key in ["LANG", "LC_ALL", "LC_CTYPE", "PATH", "TERM", "TZ"] {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        cmd.env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"));
    }

    pub(crate) fn check_fallback(&self) -> Result<()> {
        if self.source_ref.is_some() {
            return Err(HostError::Unavailable(
                "model_source_requires_managed_session".into(),
            ));
        }
        Ok(())
    }
}
