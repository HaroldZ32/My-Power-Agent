use super::*;
use crate::orchestrator::{
    codex,
    sources::{self, Material, SourceKind},
};
use std::{fs, io::Read, os::unix::fs::OpenOptionsExt, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines, Take},
    process::{Child, ChildStdout, Command},
};

type Result<T> = std::result::Result<T, &'static str>;
const UNAVAILABLE: &str = "model_source_unavailable";
const UNSUPPORTED: &str = "discovery_unsupported";
const FAILED: &str = "discovery_failed";

fn command(bin: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("LANG", "C.UTF-8")
        .env("MPA_ISOLATED_MODEL", "1")
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

// ACP launchers may start a separate language server. Bound both output and
// lifetime, including when an HTTP client cancels its request.
struct Process {
    child: Child,
    lines: Lines<BufReader<Take<ChildStdout>>>,
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(id) = self.child.id() {
            // SAFETY: each child owns its process group until it is reaped.
            unsafe {
                libc::kill(-(id as i32), libc::SIGKILL);
            }
        }
    }
}
impl Process {
    fn start(cmd: &mut Command, max: u64) -> Result<Self> {
        let mut child = cmd.spawn().map_err(|_| "host_not_installed")?;
        let lines = BufReader::new(child.stdout.take().ok_or(FAILED)?.take(max)).lines();
        Ok(Self { child, lines })
    }
    async fn next(&mut self) -> Result<String> {
        self.lines
            .next_line()
            .await
            .map_err(|_| FAILED)?
            .ok_or(UNSUPPORTED)
    }
    async fn send(&mut self, msg: Value) -> Result<()> {
        let payload = format!("{msg}\n");
        self.child
            .stdin
            .as_mut()
            .ok_or(FAILED)?
            .write_all(payload.as_bytes())
            .await
            .map_err(|_| FAILED)
    }
    async fn rpc(&mut self, id: i64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        for _ in 0..128 {
            let Ok(msg) = serde_json::from_str::<Value>(&self.next().await?) else {
                continue;
            };
            if msg["method"].is_string() && !msg["id"].is_null() {
                // Never grant an approval or satisfy a host request.
                return Err(UNSUPPORTED);
            }
            if msg["id"] == id {
                if msg["error"]["code"] == -32601 {
                    return Err(UNSUPPORTED);
                }
                if !msg["result"].is_object() {
                    return Err(FAILED);
                }
                return Ok(msg["result"].clone());
            }
        }
        Err("discovery_truncated")
    }
}

struct Login {
    private: Option<Material>,
    ambient: Option<PathBuf>,
}
impl Login {
    fn data(&self, key: &str) -> Result<Option<Vec<u8>>> {
        if let Some(src) = &self.private {
            return Ok(src.get(key).map(Vec::from));
        }
        let Some(dir) = &self.ambient else {
            return Ok(None);
        };
        let mut file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(key))
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(UNAVAILABLE),
        };
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 2 * 1024 * 1024)
        {
            return Err(UNAVAILABLE);
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(UNAVAILABLE);
        }
        Ok(Some(bytes))
    }
    fn install(&self, key: &str, dir: &Path) -> Result<bool> {
        if let Some(bytes) = self.data(key)? {
            sources::write_private(dir, key, &bytes).map_err(|_| UNAVAILABLE)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn inherit(&self, cmd: &mut Command, names: &[&str]) {
        if self.private.is_none() {
            for key in names {
                if let Some(v) = std::env::var_os(key) {
                    cmd.env(key, v);
                }
            }
        }
    }
}

fn acp(cmd: &mut Command, r: &Request, root: &Path, login: &Login) -> Result<bool> {
    if r.harness == HarnessKind::Dsh {
        cmd.args(["--profile", "acp"])
            .env("DSH_HOME", root)
            .env("DSH_TELEMETRY_DISABLED", "1");
        if !login.install(".credentials.yaml", root)?
            && std::env::var_os("DEEPSEEK_API_KEY").is_none()
        {
            return Err(UNAVAILABLE);
        }
        login.inherit(cmd, &["DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL"]);
        // Arbitrary extensions could run code during discovery. Require
        // manual selection for an operator-supplied patch.
        if login.private.is_none()
            && std::env::var_os("MPA_DSH_EXTRA_PATCH").is_some_and(|p| !p.is_empty())
        {
            return Err(UNSUPPORTED);
        }
        if let Some(src) = &login.private {
            if let Some(url) = src.endpoint().map_err(|_| UNAVAILABLE)? {
                cmd.env("DEEPSEEK_BASE_URL", url);
            }
        }
        return Ok(false);
    }
    let dir = root.join(".gemini");
    cmd.args(["acp", "--gemini-dir"]).arg(&dir).args([
        "--app-data-dir",
        "antigravity-cli",
        "--disable-telemetry",
    ]);
    let key = match r.source_ref.as_ref().map(|s| s.kind) {
        Some(SourceKind::AgyGemini) => Some(
            login
                .private
                .as_ref()
                .ok_or(UNAVAILABLE)?
                .key()
                .map_err(|_| UNAVAILABLE)?
                .to_owned(),
        ),
        Some(_) => None,
        None => agy::gemini_key().map_err(|_| UNAVAILABLE)?,
    };
    if let Some(key) = key {
        cmd.env("GEMINI_API_KEY", key);
        let names = [
            "GOOGLE_GEMINI_BASE_URL",
            "GEMINI_API_BASE_URL",
            "GOOGLE_API_BASE_URL",
        ];
        login.inherit(cmd, &names);
        if let Some(src) = &login.private {
            if let Some(url) = src.endpoint().map_err(|_| UNAVAILABLE)? {
                for name in names {
                    cmd.env(name, &url);
                }
            }
        }
        Ok(true)
    } else {
        let app = dir.join("antigravity-cli");
        fs::create_dir_all(&app).map_err(|_| FAILED)?;
        if !login.install("antigravity-oauth-token", &app)? {
            return Err(UNAVAILABLE);
        }
        Ok(false)
    }
}

async fn enumerate(
    r: &Request,
    root: &Path,
    bin: &Path,
    login: Login,
    models: &mut Models,
) -> Result<&'static str> {
    let mut cmd = command(bin, root);
    match r.harness {
        HarnessKind::Pi => {
            for key in ["auth.json", "models.json", "models-store.json"] {
                if let Some(bytes) = login.data(key)? {
                    let data: Value = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
                    // Pi permits shell-backed API keys. Never evaluate those
                    // while looking at a list.
                    if contains_command(&data) {
                        return Err(UNSUPPORTED);
                    }
                    sources::write_private(root, key, &bytes).map_err(|_| UNAVAILABLE)?;
                }
            }
            let mut node = command(&PiHost::resolve_node_binary().ok_or(UNSUPPORTED)?, root);
            node.arg(PiHost::resolve_pi_host_script().ok_or(UNSUPPORTED)?)
                .arg("--discover-models")
                .env("MPA_PI_BIN", bin)
                .env("PI_CODING_AGENT_DIR", root);
            login.inherit(
                &mut node,
                &[
                    "OPENAI_API_KEY",
                    "ANTHROPIC_API_KEY",
                    "GOOGLE_API_KEY",
                    "GEMINI_API_KEY",
                    "DEEPSEEK_API_KEY",
                    "MPA_PI_SDK_PATH",
                    "PI_CODING_AGENT_SDK_PATH",
                    "PI_PACKAGE_DIR",
                ],
            );
            // Match the launcher's SDK fallback without exposing a daily
            // install root to a private source or changing the auth store.
            if let Some(source) = &login.ambient {
                node.env("MPA_PI_SOURCE_AGENT_DIR", source);
            }
            let line = Process::start(&mut node, 512 * 1024)?.next().await?;
            let data: Value = serde_json::from_str(&line).map_err(|_| UNSUPPORTED)?;
            for m in data["models"].as_array().ok_or(UNSUPPORTED)? {
                if let (Some(p), Some(id)) = (m["provider"].as_str(), m["id"].as_str()) {
                    let selection = format!("{p}/{id}");
                    models.push(Some(p), id, &selection, false);
                    models.record(&selection, effort::pi(m));
                }
            }
            if models.rows.is_empty() {
                return Err("no_available_models");
            }
            Ok("complete")
        }
        HarnessKind::Codex => {
            let bytes = login.data("config.toml")?.unwrap_or_default();
            let (provider, current) =
                codex::discovery_defaults(std::str::from_utf8(&bytes).map_err(|_| UNAVAILABLE)?);
            let provider = provider.as_deref().unwrap_or("openai");
            if let Some(id) = current.as_deref() {
                models.push(Some(provider), id, id, true);
            }
            // Built-in app-server candidates are not proof that a gateway
            // serves them. No user config, MCP, hooks or login at startup.
            cmd.arg("app-server").env("CODEX_HOME", root);
            let mut proc = Process::start(&mut cmd, 2 * 1024 * 1024)?;
            proc.rpc(
                1,
                "initialize",
                json!({"clientInfo":{"name":"mpa","version":env!("CARGO_PKG_VERSION")}}),
            )
            .await?;
            proc.send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}))
                .await?;
            let reply = proc.rpc(2, "model/list", json!({"limit":LIMIT})).await?;
            for row in reply["data"].as_array().ok_or(UNSUPPORTED)? {
                if let Some(id) = row["model"].as_str().or_else(|| row["id"].as_str()) {
                    models.push(Some(provider), id, id, current.as_deref() == Some(id));
                    models.record(id, effort::codex(row));
                }
            }
            if models.rows.is_empty() {
                return Err(UNSUPPORTED);
            }
            Ok("partial")
        }
        HarnessKind::Dsh | HarnessKind::Agy => {
            let gemini = acp(&mut cmd, r, root, &login)?;
            let mut proc = Process::start(&mut cmd, 2 * 1024 * 1024)?;
            let hello = proc
                .rpc(
                    1,
                    "initialize",
                    json!({"protocolVersion":1,"clientCapabilities":{}}),
                )
                .await?;
            if hello["protocolVersion"] != 1 {
                return Err(UNSUPPORTED);
            }
            if gemini {
                if !hello["authMethods"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|m| m["id"] == "gemini-api-key"))
                {
                    return Err(UNSUPPORTED);
                }
                let auth = proc
                    .rpc(2, "authenticate", json!({"methodId":"gemini-api-key"}))
                    .await?;
                if auth
                    .as_object()
                    .is_none_or(|m| m.iter().any(|(k, v)| k != "_meta" || !v.is_object()))
                {
                    return Err(UNAVAILABLE);
                }
            }
            let session = proc
                .rpc(3, "session/new", json!({"cwd":root,"mcpServers":[]}))
                .await?;
            let provider = if r.harness == HarnessKind::Dsh {
                None
            } else if gemini {
                Some("gemini")
            } else {
                Some("agy-oauth")
            };
            let offered = models.acp(&session, provider);
            if r.harness == HarnessKind::Dsh {
                effort::dsh(models, &session, None);
                if let Some(target) = r
                    .selection
                    .as_deref()
                    .filter(|id| models.rows.iter().any(|m| m["selection"] == *id))
                {
                    if let Some(params) = effort::switch(&session, target) {
                        // This disposable session has no prompt, plugins or
                        // persistent settings. Never reuse the previous list.
                        match proc.rpc(4, "session/set_config_option", params).await {
                            Ok(reply) => effort::dsh(models, &reply, Some(target)),
                            Err(_) => models.incomplete = true,
                        }
                    }
                }
            }
            if models.rows.is_empty() {
                return Err(UNSUPPORTED);
            }
            Ok(if offered { "complete" } else { "current_only" })
        }
    }
}

fn contains_command(v: &Value) -> bool {
    match v {
        Value::String(s) => s.trim_start().starts_with('!'),
        Value::Array(a) => a.iter().any(contains_command),
        Value::Object(o) => o.values().any(contains_command),
        _ => false,
    }
}

pub(super) async fn run(r: &Request, bin: PathBuf, material: Option<Material>) -> Value {
    let Ok(tmp) = tempfile::Builder::new().prefix("mpa-discover-").tempdir() else {
        return r.unavailable(FAILED);
    };
    let root = tmp.path();
    let version = match Process::start(command(&bin, root).arg("--version"), 4096) {
        Ok(mut process) => process
            .next()
            .await
            .ok()
            .and_then(|s| s.split_whitespace().find_map(environment::version)),
        Err(_) => None,
    };
    let ambient = if material.is_some() {
        None
    } else {
        match r.harness {
            HarnessKind::Agy => AgyHost::source_agy_app_dir(root),
            HarnessKind::Dsh => DshHost::source_dsh_home(),
            HarnessKind::Pi => PiHost::source_agent_dir(),
            HarnessKind::Codex => CodexHost::source_codex_home(root),
        }
    };
    let login = Login {
        private: material,
        ambient,
    };
    let mut models = Models::default();
    let (scope, reason) = match enumerate(r, root, &bin, login, &mut models).await {
        Ok(_) if models.incomplete => ("partial", Some("discovery_filtered")),
        Ok("partial") => ("partial", Some("host_catalog_only")),
        Ok(scope) => (scope, None),
        Err(e) if !models.rows.is_empty() => ("current_only", Some(e)),
        Err(UNSUPPORTED) => ("unsupported", Some(UNSUPPORTED)),
        Err(e) => ("unavailable", Some(e)),
    };
    response(r, version.as_deref(), scope, reason, models.rows)
}
