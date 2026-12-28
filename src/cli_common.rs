use crate::admin::ADMIN_TOKEN_FILE;
use crate::admin_client::{AdminClient, DaemonLaunchOptions};
use serde::Serialize;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::{env, fs, os::unix::fs::PermissionsExt};

/// Interactive preferences belong to the user, never to the current project.
pub fn preference_dir() -> Option<PathBuf> {
    let root = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(|p| PathBuf::from(p).join(".config"))
                .filter(|p| p.is_absolute())
        })?;
    Some(root.join("mpa"))
}

/// Concurrent terminals see either complete preference, even during a save.
pub fn write_preference(path: &Path, value: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing configuration directory"))?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(tmp, "{value}")?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct GlobalCliOptions {
    pub state_dir: PathBuf,
    pub admin_socket: Option<PathBuf>,
    pub memory_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub http_endpoint: Option<String>,
    pub token: Option<String>,
    pub json: bool,
    pub no_auto_launch: bool,
    pub help: bool,
}

impl GlobalCliOptions {
    pub fn from_env() -> Self {
        Self {
            state_dir: non_empty_env_path("AGENT_CHANNEL_STATE_DIR")
                .unwrap_or_else(|| PathBuf::from(".agent-channel")),
            admin_socket: non_empty_env_path("MPA_ADMIN_SOCKET"),
            memory_dir: non_empty_env_path("AGENT_MEMORY_DIR"),
            data_dir: non_empty_env_path("MPA_DATA_DIR"),
            http_endpoint: non_empty_env("MPA_ADMIN_HTTP")
                .or_else(|| non_empty_env("AGENT_MEMORY_ADMIN_ENDPOINT")),
            token: non_empty_env("MPA_ADMIN_TOKEN")
                .or_else(|| non_empty_env("AGENT_MEMORY_ADMIN_TOKEN")),
            json: false,
            no_auto_launch: false,
            help: false,
        }
    }

    pub async fn connect_client(&self) -> Result<AdminClient, String> {
        if let Some(ref endpoint) = self.http_endpoint {
            let token = self
                .token
                .clone()
                .or_else(|| read_token_file(&self.state_dir));
            return AdminClient::connect_http(endpoint, token);
        }
        AdminClient::connect_or_launch(&self.launch_options()).await
    }

    pub fn launch_options(&self) -> DaemonLaunchOptions {
        DaemonLaunchOptions {
            state_dir: self.state_dir.clone(),
            admin_socket: self.admin_socket.clone(),
            memory_dir: self.memory_dir.clone(),
            data_dir: self.data_dir.clone(),
            auto_launch: !self.no_auto_launch,
        }
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.trim().is_empty())
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn read_token_file(state_dir: &Path) -> Option<String> {
    fs::read_to_string(state_dir.join(ADMIN_TOKEN_FILE))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub fn parse_global_args(raw: &[String]) -> Result<(GlobalCliOptions, Vec<String>), String> {
    let mut opts = GlobalCliOptions::from_env();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        if arg == "--" {
            rest.extend(raw[i..].iter().cloned());
            break;
        }
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--state-dir" => opts.state_dir = PathBuf::from(val),
                "--admin-socket" => opts.admin_socket = Some(PathBuf::from(val)),
                "--memory-dir" => opts.memory_dir = Some(PathBuf::from(val)),
                "--data-dir" => opts.data_dir = Some(PathBuf::from(val)),
                "--http" | "--endpoint" => opts.http_endpoint = Some(val.to_owned()),
                "--token" => opts.token = Some(val.to_owned()),
                _ => rest.push(arg.clone()),
            }
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--state-dir" => {
                i += 1;
                let v = raw.get(i).ok_or("missing value for --state-dir")?;
                opts.state_dir = PathBuf::from(v);
            }
            "--admin-socket" => {
                i += 1;
                let v = raw.get(i).ok_or("missing value for --admin-socket")?;
                opts.admin_socket = Some(PathBuf::from(v));
            }
            "--memory-dir" => {
                i += 1;
                let v = raw.get(i).ok_or("missing value for --memory-dir")?;
                opts.memory_dir = Some(PathBuf::from(v));
            }
            "--data-dir" => {
                i += 1;
                let v = raw.get(i).ok_or("missing value for --data-dir")?;
                opts.data_dir = Some(PathBuf::from(v));
            }
            "--http" | "--endpoint" => {
                i += 1;
                let v = raw
                    .get(i)
                    .ok_or_else(|| format!("missing value for {arg}"))?;
                opts.http_endpoint = Some(v.clone());
            }
            "--token" => {
                i += 1;
                let v = raw.get(i).ok_or("missing value for --token")?;
                opts.token = Some(v.clone());
            }
            "--json" => opts.json = true,
            "--no-auto-launch" => opts.no_auto_launch = true,
            "-h" | "--help" => opts.help = true,
            _ => rest.push(arg.clone()),
        }
        i += 1;
    }
    Ok((opts, rest))
}

pub fn split_eq_flag(arg: &str) -> Option<(&str, &str)> {
    if !arg.starts_with("--") {
        return None;
    }
    arg.split_once('=')
}

pub fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    let out = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{out}");
    Ok(())
}

pub fn require_flag<'a>(val: Option<&'a str>, flag: &str) -> Result<&'a str, String> {
    val.filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing required option {flag}"))
}

pub const TOOLS: &str = ".local/share/my-power-agent/tools/base";
pub fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn on_path(name: &str) -> bool {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .any(|dir| executable(&dir.join(name)))
}

/// Resolve the optional Linux bundle before launching children. The caller
/// must run this once at process startup, before creating worker threads.
pub fn use_runtime() -> Result<(), String> {
    let Some(home) = non_empty_env_path("HOME") else {
        return Ok(());
    };
    let runtime = home.join(TOOLS);
    let bin = runtime.join("bin");
    if !bin.is_dir() || env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|p| p == bin)
    {
        return Ok(());
    }
    if env::var_os("SSL_CERT_FILE").is_none()
        && env::var_os("SSL_CERT_DIR").is_none()
        && !Path::new("/etc/ssl/certs/ca-certificates.crt").exists()
        && !Path::new("/etc/pki/tls/certs/ca-bundle.crt").exists()
    {
        env::set_var("SSL_CERT_FILE", runtime.join("ca-certificates.crt"));
    }
    if !on_path("git") {
        env::set_var("GIT_TEMPLATE_DIR", runtime.join("templates"));
    }
    let old = env::var_os("PATH").unwrap_or_default();
    let paths = env::split_paths(&old).chain([bin]);
    env::set_var("PATH", env::join_paths(paths).map_err(|e| e.to_string())?);
    Ok(())
}
