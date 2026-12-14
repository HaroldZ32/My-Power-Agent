//! Local, repository-oriented front end to the same Admin API as mpa_project.
mod install;

use agent_channel::{
    admin_client::AdminClient,
    cli_common::{on_path, use_runtime, GlobalCliOptions, TOOLS},
    orchestrator::{
        ensure_harness_binary_available, inspect_git_workspace, is_host_mode_off_env, HarnessKind,
    },
    store::{mint_random_hex, sha256_hex, ProjectRecord},
};
use serde_json::{json, Value};
use std::{
    env, fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

type Result<T> = std::result::Result<T, String>;
const HARNESSES: [HarnessKind; 4] = [
    HarnessKind::Dsh,
    HarnessKind::Codex,
    HarnessKind::Agy,
    HarnessKind::Pi,
];
const EXAMPLE: &str = r#"mpa task "只读检查这个项目，列出启动命令和依据的文件，不要改代码""#;
const COST: &str = "自动执行会调用模型，可能产生费用。开启后新任务也会自动执行，直到 mpa stop。";

fn guide() {
    println!(
        r#"My-Power-Agent · 在要协作的 Git 仓库里运行

  mpa demo               在当前目录新建 mpa-demo 示例，完成组队并排入第一张任务
  mpa pi                 打开 Pi，输入 /login 登录模型服务
  mpa git status         使用 Git 查看工作区

  1  mpa doctor          检查仓库、Git 和可用的 AI 工具
  2  mpa init            创建项目和两名 Agent。也可指定 mpa init codex
  3  {EXAMPLE}
  4  mpa status          查看队列、提问和交付证据
  5  mpa start           开启自动执行。{COST}

  mpa stop               停止领取新任务，正在执行的任务可收尾
  mpa answer ID "答复"   回复提问
  mpa accept ID "意见"   验收交付，代码不会自动合并
  mpa rework ID "意见"   退回修改
  mpa retry ID           检查工作区后重试失败任务

  mpa install --help     从解压目录安装
  mpa --version          查看版本"#
    );
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .ok_or("请设置 HOME".into())
}

fn options() -> Result<GlobalCliOptions> {
    let mut opts = GlobalCliOptions::from_env();
    // The short commands always act on a local checkout. Keep the default
    // socket outside that checkout so auto-launch cannot dirty it.
    if env::var_os("AGENT_CHANNEL_STATE_DIR").is_none_or(|p| p.is_empty()) {
        opts.state_dir = home()?.join(".local/state/my-power-agent");
    }
    opts.state_dir = std::path::absolute(&opts.state_dir).map_err(|e| e.to_string())?;
    if opts.http_endpoint.is_some() {
        return Err("mpa 只管理本机仓库。请取消 MPA_ADMIN_HTTP 和 AGENT_MEMORY_ADMIN_ENDPOINT，或使用 mpa_project。".into());
    }
    Ok(opts)
}

fn repository() -> Result<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("请先安装 Git 并检查 PATH ({e})"))?;
    if !out.status.success() {
        return Err("请进入已有 Git 仓库，再运行 mpa init。可用 mpa git status 检查。".into());
    }
    let root = String::from_utf8(out.stdout).map_err(|_| "仓库路径需要使用 UTF-8")?;
    fs::canonicalize(root.trim_end_matches('\n')).map_err(|e| e.to_string())
}

fn ready(root: &Path) -> Result<()> {
    let status = inspect_git_workspace(root, None)?;
    if !status.has_head {
        return Err("仓库还没有提交。请先检查文件并创建首次提交，再运行 mpa init。".into());
    }
    if !status.dirty_files.is_empty() {
        return Err(
            "仓库有未提交的改动。请用 mpa git status 核对，提交或暂存到 stash 后再运行 mpa init。"
                .into(),
        );
    }
    Ok(())
}

fn detected() -> Vec<HarnessKind> {
    HARNESSES
        .into_iter()
        .filter(|h| ensure_harness_binary_available(*h).is_ok())
        .collect()
}

const NO_TOOL: &str =
    "未找到 AI 工具。请安装并登录 codex、dsh、agy 或 pi 中任意一个，再运行 mpa doctor。";

fn choose(requested: Option<&str>) -> Result<HarnessKind> {
    if let Some(name) = requested {
        let kind = HarnessKind::parse(name)?;
        ensure_harness_binary_available(kind)
            .map_err(|e| format!("{e}\n请运行 mpa doctor 检查可用的 AI 工具。"))?;
        return Ok(kind);
    }
    match detected().as_slice() {
        [] => Err(NO_TOOL.into()),
        [only] => Ok(*only),
        tools => Err(format!(
            "检测到多个 AI 工具。请选一个已登录的工具运行\n{}",
            tools
                .iter()
                .map(|h| format!("  mpa init {}", h.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

fn doctor(opts: &GlobalCliOptions) -> Result<()> {
    println!("状态目录  {}", opts.state_dir.display());
    let repo = repository().and_then(|root| {
        println!("Git 仓库  {}", root.display());
        ready(&root)
    });
    for kind in HARNESSES {
        match ensure_harness_binary_available(kind) {
            Ok(path) => println!("可选  mpa init {}    ({})", kind.as_str(), path.display()),
            Err(err) if err.contains("MPA_") => println!("提示  {err}"),
            _ => {}
        }
    }
    if !on_path("node") {
        println!("提示  未找到 node。Codex、AGY 的钩子和 Pi 宿主需要 Node.js。");
    }
    if is_host_mode_off_env() {
        println!("提示  MPA_HOST_MODE 已关闭自动执行器。");
    }
    if detected().is_empty() {
        if let Err(err) = &repo {
            println!("提示  {err}");
        }
        return Err(NO_TOOL.into());
    }
    repo?;
    println!("下一步  新项目请选一个工具执行上面的 mpa init 命令。已有项目请运行 mpa status。");
    Ok(())
}

fn project_name(root: &Path, projects: &[ProjectRecord]) -> String {
    let slug: String = root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(50)
        .collect();
    let slug = slug.trim_matches('-');
    if !slug.is_empty() && !projects.iter().any(|p| p.name == slug) {
        return slug.into();
    }
    format!(
        "{}-{}",
        if slug.is_empty() { "project" } else { slug },
        &sha256_hex(&root.to_string_lossy())[..10]
    )
}

async fn read_board(client: &AdminClient, name: &str) -> Result<Value> {
    let board = client.work(name, json!({"action":"list"})).await?;
    if !board["version"].is_u64() || !board["seats"].is_object() || !board["orders"].is_array() {
        return Err("服务端未返回工单队列，请检查 agent-channel 版本。".into());
    }
    Ok(board)
}

async fn edit(
    client: &AdminClient,
    name: &str,
    board: &mut Value,
    mut req: Value,
) -> Result<Value> {
    req["request_id"] = json!(mint_random_hex(16).map_err(|e| e.to_string())?);
    req["version"] = board["version"].clone();
    let result = client
        .work(name, req)
        .await
        .map_err(|e| format!("{e}\n请运行 mpa status 核对最新状态后再操作。"))?;
    board["version"] = result["version"].clone();
    Ok(result)
}

async fn init(
    client: &AdminClient,
    name: &str,
    board: &mut Value,
    kind: HarnessKind,
) -> Result<()> {
    let harness = kind.as_str();
    let instance = board["instance"]
        .as_str()
        .ok_or("请更新 agent-channel 后重新初始化")?
        .to_owned();
    if board["enabled"] != true {
        edit(client, name, board, json!({"action":"enable"})).await?;
    }
    let agents = client.list_orchestrator_agents().await?;
    let mut ids = vec![];
    // Stable across interrupted setup. The random project instance prevents
    // reusing another daemon's low-numbered IDs in shared memory storage.
    for role in ["lead", "member"] {
        let label = format!("{name}-{role}-{instance}");
        let hash = sha256_hex(&label);
        let id = (u64::from_str_radix(&hash[..12], 16).unwrap() + 1).to_string();
        if let Some(agent) = agents.iter().find(|a| a.id == id) {
            if agent.name != label {
                return Err(format!(
                    "Agent #{id} 已被占用，请使用 mpa_agent list 核对。"
                ));
            }
        } else {
            client.spawn_orchestrator_agent(&id, &label).await?;
        }
        ids.push(id);
    }
    for id in &ids {
        if board["seats"][id]["harness"] != harness {
            edit(
                client,
                name,
                board,
                json!({"action":"join","agent":id,"harness":harness}),
            )
            .await?;
        }
    }
    edit(
        client,
        name,
        board,
        json!({"action":"leader","agent":ids[0]}),
    )
    .await?;
    println!(
        "已创建项目 {name} · {harness} · 负责人 #{} · 成员 #{}",
        ids[0], ids[1]
    );
    Ok(())
}

fn show(name: &str, board: &Value) {
    let auto = board["automatic"] == true;
    println!(
        "项目 {name} · {} · 自动执行{}",
        text(&board["status"]),
        if auto { "已开启" } else { "已关闭" }
    );
    for (id, seat) in board["seats"].as_object().unwrap() {
        println!(
            "  {} #{id}  {}",
            if board["leader"] == *id {
                "负责人"
            } else {
                "成员"
            },
            text(&seat["harness"])
        );
    }
    let orders = board["orders"].as_array().unwrap();
    for order in orders {
        let id = text(&order["id"]);
        let state = text(&order["state"]);
        println!(
            "\n{id}  {state}  #{}  {}",
            text(&order["owner"]),
            text(&order["outcome"])
        );
        for k in ["note", "result", "commit"] {
            if !text(&order[k]).is_empty() {
                println!("  {k}  {}", text(&order[k]));
            }
        }
        if order["blockers"].as_array().is_some_and(|b| !b.is_empty()) {
            println!("  等待条件  {}", order["blockers"]);
        }
        match state {
            "SUBMITTED" if order["parent"].is_null() => {
                println!("  mpa accept {id} \"验收通过\"  或  mpa rework {id} \"修改意见\"")
            }
            "WAITING" if order["parent"].is_null() => {
                println!("  如需答复  mpa answer {id} \"答复内容\"")
            }
            "FAILED" => {
                if board["seats"][text(&order["owner"])]["harness"] == "pi" {
                    println!("  用 mpa pi 检查 /login 和 /model 设置。");
                }
                println!("  检查工作区后重试  mpa retry {id}");
            }
            _ => {}
        }
    }
    if board["leader"].is_null() {
        println!("请运行 mpa init 完成组队。");
    } else if auto {
        println!("停止领取新任务  mpa stop");
    } else if orders.iter().any(|o| o["state"] == "READY") {
        if board["seats"]
            .as_object()
            .unwrap()
            .values()
            .any(|s| s["harness"] == "pi")
        {
            println!("首次使用 Pi 请运行 mpa pi，用 /login 登录并用 /model 选择模型。");
        }
        println!("{COST}\n  mpa start");
    } else if orders.is_empty()
        || orders
            .iter()
            .all(|o| matches!(text(&o["state"]), "ACCEPTED" | "CANCELLED"))
    {
        println!("下一步  {EXAMPLE}");
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

async fn project(args: &[&str], opts: &GlobalCliOptions) -> Result<()> {
    let root = repository()?;
    let client = opts.connect_client().await?;
    let projects = client.list_projects().await?;
    let mut matches = projects.iter().filter(|p| Path::new(&p.location) == root);
    let existing = matches.next();
    if matches.next().is_some() {
        return Err("这个仓库对应多个项目。请用 mpa_project list 核对并按项目名操作。".into());
    }
    let name = match existing {
        Some(p) => p.name.clone(),
        None if args[0] == "init" => {
            ready(&root)?;
            let kind = choose(args.get(1).copied())?;
            let name = project_name(&root, &projects);
            client.create_project(&name, &root, false).await?;
            return init(&client, &name, &mut read_board(&client, &name).await?, kind).await;
        }
        None => return Err("当前仓库还没有项目，请先运行 mpa init。".into()),
    };
    let mut board = read_board(&client, &name).await?;
    if board["enabled"] != true {
        return Err(format!(
            "项目 {name} 尚未启用按需工单。请用 mpa_project --state-dir '{}' status --name {name} 核对已有项目。",opts.state_dir.display()
        ));
    }
    if args[0] == "init" {
        if board["leader"].is_null() && board["orders"] == json!([]) && board["automatic"] == false
        {
            let kind = choose(args.get(1).copied())?;
            return init(&client, &name, &mut board, kind).await;
        }
        println!("项目已存在，沿用原有团队。");
    } else {
        let request = match args {
            ["status"] => {
                show(&name, &board);
                return Ok(());
            }
            ["task", outcome] => {
                json!({"action":"create","outcome":outcome,"scope":"project","acceptance":"满足任务中列出的要求，提供可复核的依据、验证结果及未解决的问题。"})
            }
            ["start" | "stop"] => json!({"action":"automatic","on":args[0]=="start"}),
            ["retry", id] => json!({"action":"retry","id":id}),
            [action, id, note] => json!({"action":action,"id":id,"note":note}),
            _ => unreachable!(),
        };
        edit(&client, &name, &mut board, request).await?;
        if args[0] == "start" {
            println!("{COST}\n查看进度  mpa status");
            if is_host_mode_off_env() {
                println!("提示  当前环境的 MPA_HOST_MODE 已关闭执行器，使用此配置启动的服务不会领取任务。");
            }
        }
        board = read_board(&client, &name).await?;
    }
    show(&name, &board);
    Ok(())
}

async fn demo() -> Result<()> {
    // Only initialise a freshly created directory. Never snapshot the user's files.
    let kind = if detected().contains(&HarnessKind::Pi) {
        HarnessKind::Pi
    } else {
        choose(None)?
    };
    if !on_path("git") {
        return Err("示例需要 Git，请使用包含运行环境的 Linux 发布包。".into());
    }
    let opts = options()?;
    if [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ]
    .iter()
    .any(|k| env::var_os(k).is_some())
    {
        return Err("请在未设置 Git 工作区变量的终端运行 mpa demo。".into());
    }
    let root = env::current_dir()
        .map_err(|e| e.to_string())?
        .join("mpa-demo");
    fs::create_dir(&root).map_err(|e| {
        format!(
            "无法新建 {} ({e})。已有示例可运行 cd mpa-demo 再执行 mpa status。",
            root.display()
        )
    })?;
    let init = Command::new("git")
        .args(["init", "-q"])
        .arg(&root)
        .status()
        .map_err(|e| e.to_string())?;
    if !init.success() {
        return Err("git init failed".into());
    }
    fs::write(
        root.join("README.md"),
        "# Hello MPA\n\nThis is a sample repository for the first work order.\n",
    )
    .map_err(|e| e.to_string())?;
    agent_channel::orchestrator::ensure_project_git_ready(&root, true)?;
    env::set_current_dir(&root).map_err(|e| e.to_string())?;
    project(&["init", kind.as_str()], &opts).await?;
    project(
        &[
            "task",
            "只读查看 README.md，引用文件中的一句原文，说明这个示例的用途。",
        ],
        &opts,
    )
    .await?;
    println!("示例已就绪，未调用模型。下一步\n  cd mpa-demo\n  mpa status");
    Ok(())
}

async fn run(args: &[&str]) -> Result<()> {
    match args {
        ["demo"] => demo().await?,
        ["pi", tail @ ..] => {
            let path = ensure_harness_binary_available(HarnessKind::Pi)?;
            let mut cmd = match env::var_os("MPA_NODE_BIN") {
                Some(node) if path == home()?.join(TOOLS).join("bin/pi") => {
                    let mut cmd = Command::new(node);
                    cmd.arg(path);
                    cmd
                }
                _ => Command::new(path),
            };
            return Err(cmd.args(tail).exec().to_string());
        }
        ["git", tail @ ..] => return Err(Command::new("git").args(tail).exec().to_string()),
        [] | ["--help" | "-h" | "help"] => guide(),
        ["--version" | "-V"] => println!("mpa {}", env!("CARGO_PKG_VERSION")),
        ["install", tail @ ..] => install::run(tail)?,
        [_, "--help" | "-h"] => guide(),
        ["doctor"] => doctor(&options()?)?,
        ["init" | "status" | "start" | "stop"]
        | ["init" | "task" | "retry", _]
        | ["answer" | "accept" | "rework", _, _]
            if args.iter().all(|s| !s.trim().is_empty()) =>
        {
            project(args, &options()?).await?;
            if args[0] == "init" {
                println!("查看队列  mpa status\n添加任务  {EXAMPLE}");
            }
        }
        _ => return Err("参数有误。任务和答复请用引号括起来。运行 mpa 查看用法。".into()),
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    if !args.is_empty() && args[0] != "install" {
        if let Err(e) = use_runtime() {
            eprintln!("mpa: {e}");
            return ExitCode::FAILURE;
        }
    }
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mpa: {e}");
            ExitCode::FAILURE
        }
    }
}
