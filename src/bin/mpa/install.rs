//! The archive can install itself without a shell, language runtime or JSON helper.
use super::{detected, home, msg, tr};
use agent_channel::cli_common::{executable, TOOLS};
use agent_channel::orchestrator::HarnessKind;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

// Publish the daemon last so a failed copy can still use the old writer.
const BINS: &[&str] = &[
    "agent-memory-tui",
    "mpa_project",
    "mpa_agent",
    "mpa",
    "agent-channel",
];
macro_rules! assets {
    ($($file:literal),* $(,)?) => { &[$(($file, include_str!(concat!("../../../plugins/", $file)))),*] };
}
const ASSETS: &[(&str, &str)] = assets![
    "agy/hooks.json",
    "agy/mcp_config.json",
    "agy/mpa-hook.mjs",
    "agy/plugin.json",
    "codex/.codex-plugin/plugin.json",
    "codex/.mcp.json",
    "codex/config.toml.example",
    "codex/hooks.json",
    "codex/hooks/mpa-hook.mjs",
    "dsh/captain.patch.yml",
    "dsh/cordis.patch.yml",
    "dsh/guard-plugin.mjs",
    "dsh/member.patch.yml",
    "dsh/subagent.patch.yml",
    "pi/extensions/agent-channel.js",
    "pi/host.mjs",
    "pi/mcp.json",
    "pi/package.json",
];

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn write_file(dest: &Path, mut src: impl Read, mode: u32) -> io::Result<()> {
    let parent = dest.parent().unwrap();
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".mpa-install-{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(&tmp)?;
    let result = io::copy(&mut src, &mut file).and_then(|_| fs::rename(&tmp, dest));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dest.display())))
}

fn copy_assets(dest: &Path, prefix: &str) -> io::Result<()> {
    for (name, content) in ASSETS {
        if let Some(relative) = name.strip_prefix(prefix) {
            // AGY's server entry is merged into the existing file below.
            if prefix == "agy/" && relative == "mcp_config.json" {
                continue;
            }
            let mode = if name.ends_with(".mjs") { 0o755 } else { 0o644 };
            write_file(&dest.join(relative), content.as_bytes(), mode)?;
        }
    }
    Ok(())
}

fn existing(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

fn update_json(path: &Path, edit: impl FnOnce(&mut Value) -> io::Result<()>) -> io::Result<()> {
    let raw = existing(path)?;
    let mut data = if raw.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&raw)?
    };
    if !data.is_object() {
        return Err(io::Error::other("expected a JSON object"));
    }
    edit(&mut data)?;
    let body = format!("{data:#}\n");
    write_file(path, body.as_bytes(), 0o600)
}

fn configure(kind: HarnessKind, home: &Path, bin: &Path) -> io::Result<()> {
    let command = json!(bin);
    match kind {
        HarnessKind::Pi => {
            let dir = env_path("PI_CODING_AGENT_DIR").unwrap_or_else(|| home.join(".pi/agent"));
            let package = dir.join("packages/my-power-agent-pi");
            copy_assets(&package, "pi/")?;
            update_json(&dir.join("settings.json"), |data| {
                if data["packages"].is_null() {
                    data["packages"] = json!([]);
                }
                let packages = data["packages"]
                    .as_array_mut()
                    .ok_or_else(|| io::Error::other("expected packages array"))?;
                packages.retain(|p| {
                    !p.as_str()
                        .is_some_and(|s| Path::new(s).ends_with("my-power-agent-pi"))
                });
                packages.push(json!(package));
                Ok(())
            })
        }
        HarnessKind::Agy => {
            let dir = home.join(".gemini/config/plugins/agent-channel");
            copy_assets(&dir, "agy/")?;
            update_json(&dir.join("mcp_config.json"), |data| {
                if data["mcpServers"].is_null() {
                    data["mcpServers"] = json!({});
                }
                let servers = data["mcpServers"]
                    .as_object_mut()
                    .ok_or_else(|| io::Error::other("expected mcpServers object"))?;
                servers.insert(
                    "agent_channel".into(),
                    json!({"command":command,"args":["mcp"],"timeoutSeconds":75}),
                );
                Ok(())
            })
        }
        HarnessKind::Codex => {
            let dir = env_path("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
            copy_assets(&dir.join("plugins/agent-channel"), "codex/")?;
            let path = dir.join("config.toml");
            let mut raw = existing(&path)?;
            if raw
                .lines()
                .any(|s| s.split('#').next().unwrap().trim() == "[mcp_servers.agent_channel]")
            {
                return Ok(());
            }
            let template = include_str!("../../../plugins/codex/config.toml.example");
            raw.push('\n');
            raw.push_str(&template.replace("\"agent-channel\"", &command.to_string()));
            write_file(&path, raw.as_bytes(), 0o600)
        }
        HarnessKind::Dsh => {
            let dir = env_path("DSH_HOME").unwrap_or_else(|| home.join(".dsh"));
            let path = dir.join("cordis.patch.yml");
            let mut raw = existing(&path)?;
            if raw.lines().any(|s| {
                s.trim()
                    .trim_start_matches('-')
                    .trim()
                    .strip_prefix("id:")
                    .is_some_and(|v| v.trim().trim_matches(['\'', '"']) == "mcp-agent-channel")
            }) {
                return Ok(());
            }
            if raw.trim() == "[]" {
                raw.clear();
            }
            let template = include_str!("../../../plugins/dsh/cordis.patch.yml");
            raw.push('\n');
            raw.push_str(&template.replace(
                "\"agent-channel\"",
                &command.to_string().replace('\'', "''"),
            ));
            write_file(&path, raw.as_bytes(), 0o600)
        }
    }
}

fn select(
    tools: &[HarnessKind],
    choice: &str,
    interactive: bool,
) -> super::Result<Vec<HarnessKind>> {
    let choice = choice.trim().to_ascii_lowercase();
    if choice == "all" || (interactive && choice == "a") {
        return Ok(tools.to_vec());
    }
    if choice == "none" || (interactive && matches!(choice.as_str(), "" | "0" | "n")) {
        return Ok(vec![]);
    }
    let mut selected = vec![];
    for part in choice.split(',') {
        let part = part.trim();
        let kind = match part.parse::<usize>() {
            Ok(index) if interactive => *index
                .checked_sub(1)
                .and_then(|i| tools.get(i))
                .ok_or("index out of range")?,
            _ => HarnessKind::parse(part)?,
        };
        if tools.contains(&kind) {
            if !selected.contains(&kind) {
                selected.push(kind);
            }
        } else if interactive {
            return Err(format!("{part} not detected"));
        } else {
            eprintln!(
                "{}",
                msg!(
                    "Skipping the {part} plugin because the client was not found.",
                    "未检测到 {part}，跳过日常插件。"
                )
            );
        }
    }
    Ok(selected)
}

fn prompt(tools: &[HarnessKind]) -> super::Result<Vec<HarnessKind>> {
    if tools.is_empty() {
        return Ok(vec![]);
    }
    println!(
        "{}", tr("Optional plugins change your personal client settings. Press Enter to skip for project use.", "可选 · 在日常会话中启用通道插件，会修改所选工具的个人配置。只用 mpa 管理项目请直接回车。")
    );
    for (i, h) in tools.iter().enumerate() {
        println!("  {}) {}", i + 1, h.as_str());
    }
    for attempt in 0..3 {
        print!(
            "{}",
            tr(
                "Choose by number or name (1,2 / all / none) [none] ",
                "选择编号或名称 (1,2 / all / none) [none] "
            )
        );
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut line = String::new();
        let bytes = io::stdin()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        if bytes == 0 && attempt > 0 {
            return Err("Invalid selection followed by EOF".into());
        }
        let choices = line
            .split([',', ' ', '\t'])
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        match select(tools, &choices, true) {
            Ok(v) => return Ok(v),
            Err(e) => eprintln!("Invalid selection: {e}"),
        }
    }
    Err("Invalid selection".into())
}

// Only copy the packaged runtime. Keep third-party programs out of ~/.local/bin.
fn copy_tree(src: &Path, dest: &Path) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dest = dest.join(entry.file_name());
        if ty.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else if ty.is_file() {
            let mode = if executable(&entry.path()) {
                0o755
            } else {
                0o644
            };
            write_file(&dest, fs::File::open(entry.path())?, mode)?;
        } else {
            return Err(io::Error::other(format!(
                "unexpected link or special file {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

fn runtime(src: &Path, home: &Path) -> io::Result<()> {
    let dir = home.join(TOOLS);
    let bin = dir.join("bin");
    for name in ["git", "node"] {
        let path = src.join("bin").join(name);
        if !executable(&path) {
            return Err(io::Error::other(format!("missing runtime/bin/{name}")));
        }
        write_file(&bin.join(name), fs::File::open(path)?, 0o755)?;
    }
    let certs = "ca-certificates.crt";
    write_file(&dir.join(certs), fs::File::open(src.join(certs))?, 0o644)?;
    for path in ["licenses", "templates"] {
        copy_tree(&src.join(path), &dir.join(path))?;
    }
    for name in ["git-upload-pack", "git-receive-pack"] {
        let target = "git";
        let link = bin.join(name);
        if fs::read_link(&link).as_deref().ok() != Some(Path::new(target)) {
            std::os::unix::fs::symlink(target, &link)?;
        }
    }
    Ok(())
}

fn install(prefix: &Path, bin: &Path, home: &Path) -> io::Result<()> {
    let exe = env::current_exe()?;
    let src = exe.parent().unwrap();
    for name in BINS {
        if !executable(&src.join(name)) {
            return Err(io::Error::other(msg!(
                "Missing executable {}. Extract the full release or run cargo build --locked --release.", "缺少可执行文件 {}。请解压完整发布包或运行 cargo build --locked --release。",
                src.join(name).display()
            )));
        }
    }
    let runtime_dir = src.join("runtime");
    if runtime_dir.join("bin/git").is_file() {
        runtime(&runtime_dir, home)?;
    }
    let shared = home.join(".local/share/my-power-agent/plugins");
    copy_assets(&shared, "")?;
    let extra = prefix.join("share/my-power-agent/plugins");
    if extra != shared && bin.starts_with(prefix) {
        copy_assets(&extra, "")?;
    }
    for name in BINS {
        write_file(&bin.join(name), fs::File::open(src.join(name))?, 0o755)?;
    }
    Ok(())
}

pub async fn run(mut args: &[&str]) -> super::Result<()> {
    let home = home()?;
    let mut prefix = env_path("PREFIX").unwrap_or_else(|| home.join(".local"));
    let mut bin = env_path("BIN_DIR");
    let mut choice = None;
    let mut restart = true;
    let mut all = false;
    let mut interactive = false;
    while let Some((&arg, rest)) = args.split_first() {
        args = rest;
        match arg {
            "-h" | "--help" => {
                println!("{}", tr("mpa install [--no-restart] [--prefix DIR] [--bin-dir DIR] [--harnesses all|none|dsh,codex,agy,pi]\nInstalls into ~/.local/bin by default. Use --interactive to choose plugins or --yes for all detected clients. --no-restart leaves the running daemon alone.", "mpa install [--no-restart] [--prefix DIR] [--bin-dir DIR] [--harnesses all|none|dsh,codex,agy,pi]\n默认安装到 ~/.local/bin，保留日常工具配置。--interactive 可选择插件，--yes 配置全部已检测的插件。--no-restart 保留运行中的服务。"));
                return Ok(());
            }
            "--interactive" => interactive = true,
            "--no-restart" => restart = false,
            "--no-plugins" | "--skip-plugins" => choice = Some("none"),
            "-y" | "--yes" | "--non-interactive" => all = true,
            "--skip-build" | "--from-source" => (),
            _ => {
                let (key, val) = if let Some(kv) = arg.split_once('=') {
                    kv
                } else {
                    let (&val, rest) = args
                        .split_first()
                        .ok_or_else(|| format!("missing value for {arg}"))?;
                    args = rest;
                    (arg, val)
                };
                if val.is_empty() {
                    return Err(format!("missing value for {key}"));
                }
                match key {
                    "--prefix" => prefix = val.into(),
                    "--bin-dir" => bin = Some(val.into()),
                    "--harnesses" | "--plugins" | "--plugin" => choice = Some(val),
                    _ => return Err(format!("unknown option {key}")),
                }
            }
        }
    }
    let prefix = std::path::absolute(prefix).map_err(|e| e.to_string())?;
    let bin = std::path::absolute(bin.unwrap_or_else(|| prefix.join("bin")))
        .map_err(|e| e.to_string())?;
    let tools = detected();
    let selected = match choice {
        Some(input) => select(&tools, input, false)?,
        None if all => tools.clone(),
        None if interactive => prompt(&tools)?,
        None => vec![],
    };
    let copy = || {
        install(&prefix, &bin, &home)
            .map_err(|e| format!("cannot create installation in {}: {e}", bin.display()))
    };
    #[cfg(target_os = "linux")]
    if let Some(opts) = super::options().ok().filter(|opts| {
        restart
            && bin.join("agent-channel").is_file()
            && opts.admin_socket.is_none()
            && opts
                .state_dir
                .join(agent_channel::admin::ADMIN_SOCK_FILE)
                .exists()
    }) {
        eprintln!(
            "{}",
            tr(
                "Checking local daemon. A changed managed daemon will drain, back up and restart.",
                "正在检查本机服务。若托管程序已更新，将等待工单收尾，备份后重启。"
            )
        );
        let src = env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("agent-channel");
        if let Some(path) = agent_channel::admin_client::AdminClient::install_with_upgrade(
            &opts.launch_options(),
            &bin.join("agent-channel"),
            &src,
            copy,
        )
        .await
        .map_err(|e| msg!("Service update incomplete. {e}", "服务更新未完成。{e}"))?
        {
            println!(
                "{}",
                msg!(
                    "Daemon updated to {}. Verified backup at {}",
                    "守护进程已更新至 {}，备份已验证并保存到 {}",
                    env!("CARGO_PKG_VERSION"),
                    path.display()
                )
            );
        }
    } else {
        copy()?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        copy()?;
        if restart {
            eprintln!(
                "{}",
                tr(
                    "Restart any running service separately.",
                    "请单独重启运行中的服务。"
                )
            );
        }
    }
    println!(
        "{}",
        msg!(
            "Installed My-Power-Agent in {}",
            "已安装 My-Power-Agent 到 {}",
            bin.display()
        )
    );
    if !env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|p| p == bin) {
        println!("{}", msg!(
            "Run this in your terminal. Add it to your shell profile to keep it.\n  export PATH='{}':\"$PATH\"", "当前终端请先运行（长期使用可写入 shell 配置）\n  export PATH='{}':\"$PATH\"",
            bin.display().to_string().replace('\'', "'\\''")
        ));
    }
    for tool in selected {
        configure(tool, &home, &bin.join("agent-channel")).map_err(|e| {
            msg!(
                "Could not configure the {} plugin ({e}). Project management is still available. Run mpa for the menu.", "{} 插件配置失败 ({e})，请检查原配置。项目管理仍可用，运行 mpa 查看用法。",
                tool.as_str()
            )
        })?;
        println!(
            "{}",
            msg!(
                "Configured the {} plugin",
                "已配置 {} 日常插件",
                tool.as_str()
            )
        );
    }
    println!("{}", tr(
        "Next, run mpa and select Try a sample with ↑↓ and Enter. No account required.\nRun mpa --help for commands or mpa --lang zh for Chinese.",
        "下一步  运行 mpa，用 ↑↓ 选择“体验示例任务”，按回车开始，无需账号。\n运行 mpa --help 查看命令，或用 mpa --lang en 切换到英文。"));
    Ok(())
}
