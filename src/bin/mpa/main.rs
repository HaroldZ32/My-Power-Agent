//! Local, repository-oriented front end to the same Admin API as mpa_project.
mod console;
mod desk;
mod install;
mod language;
mod maintenance;
mod memory;
mod menu;
mod setup;
mod sources;

use language::{msg, tr};

use agent_channel::{
    admin_client::AdminClient,
    cli_common::{on_path, use_runtime, GlobalCliOptions},
    orchestrator::{
        ensure_harness_binary_available, inspect_git_workspace, is_host_mode_off_env, HarnessKind,
    },
    store::{mint_random_hex, project_name, sha256_hex, ProjectRecord},
};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, IsTerminal},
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

fn example() -> &'static str {
    tr(
        "List the startup commands and cite the files that document them. Leave files unchanged.",
        "只读检查这个项目，列出启动命令和依据的文件，不要改代码",
    )
}

fn scheduling_notice() -> &'static str {
    tr("Eligible tasks can continue after you leave. Project permissions and individual holds still apply.",
       "退出后仍可领取符合条件的任务。项目权限和单项暂缓继续有效。")
}

fn guide() {
    let goal = example();
    let warning = scheduling_notice();
    println!(
        "{}",
        msg!(
            r#"My-Power-Agent · Local projects

First steps
  mpa                    Open Conversation and Settings
  mpa --legacy           Open the classic dashboard
  mpa 0                  Open the same dashboard as Agent 0
  mpa 0 --help           How to step in as Agent 0
  mpa demo               Create a sample Git repository here without an AI account
  mpa doctor --storage   Inspect the state, workspace and memory directories offline
  mpa doctor --pause     Drain the local daemon and keep its data offline
  mpa doctor --backup DIR  Back up all offline stores to a new private directory
  mpa doctor --verify-backup DIR [--digest SHA256]  Verify an independent backup
  mpa doctor --restore DIR --into NEW --digest SHA256  Restore and audit an isolated copy
  mpa doctor --restore-status NEW  Inspect the last durable restore checkpoint
  mpa doctor --retire DIR --digest SHA256 --to RECIPIENT  Fence the source for one verified copy
  mpa doctor --activate NEW --from DIR --digest SHA256 --proof PROOF  Rebind offline
  mpa doctor --abandon NEW --proof PROOF  Permanently decline a transfer
  mpa doctor --withdraw ID --proof RETURN_PROOF  Restore the source pause
  mpa doctor --resume ID Release a completed pause without starting the daemon

From your project directory
  1  mpa doctor          Check the project and installed AI clients
  2  mpa init            Import committed files or start in an empty directory
                         Choose a client with mpa init codex or use --local for just a queue
  3  mpa task "{goal}" --read-only
  4  mpa status          Review progress and results
  5  mpa stop            Pause new claims if needed
     {warning}

Manage tasks
  mpa task "goal" [--read-only | --write src,tests] [--hold]
                         Dispatch now unless held. The Leader plans missing details
  mpa stop               Pause new claims. Current work can finish
  mpa start              Resume the project. Historical holds remain in place
  mpa hold ID            Pause new claims for this order and its subtasks
  mpa release ID         Lift only this order's hold
  mpa resume ID "note" [--reconciled]   Release a historical order after inspection
  mpa merge-history ID INTO "note"      Link a duplicate to its surviving order
  mpa answer ID "reply"  Answer a question
  mpa accept ID "note"   Accept work without merging code
                         For integrated goals, open mpa → Tasks and evidence
  mpa rework ID "note"   Request changes
  mpa retry ID           Retry after checking the workspace

More commands
  mpa projects           List projects and paths
  mpa -p app status      Select a project by name from any directory
  mpa init --local ~/app ~/api   Set up several projects
  mpa init --snapshot-store NAME PATH [--commit HASH]   Preview a read-only import
  mpa knowledge WORD     Search published project knowledge
  mpa models [JSON]      List or manage local team model profiles
  mpa memory             Configure optional memory models
  mpa git status         Check the workspace with Git
  mpa --lang en|zh       Select English or Chinese, or set MPA_LANG
  mpa install --help     Install from an unpacked archive
  mpa --version          Show version"#,
            r#"My-Power-Agent · 本机协作

第一次使用
  mpa                    打开对话与配置
  mpa --legacy           打开旧版面板
  mpa 0                  以人类管理员身份打开同一面板
  mpa 0 --help           查看 0 号如何介入、答复和验收
  mpa demo               在当前目录创建 mpa-demo 示例仓库，无需 AI 账号
  mpa doctor --storage   停服后只读检查状态、工作区和记忆目录
  mpa doctor --pause     等待在途任务完成，停服并保持停写
  mpa doctor --backup DIR  将离线数据备份到新的私有目录
  mpa doctor --verify-backup DIR [--digest SHA256]  独立核对备份
  mpa doctor --restore DIR --into NEW --digest SHA256  还原并核验隔离副本
  mpa doctor --restore-status NEW  查看已保存的迁移进度
  mpa doctor --retire DIR --digest SHA256 --to RECIPIENT  停用原机，签发单一副本的交接凭证
  mpa doctor --activate NEW --from DIR --digest SHA256 --proof PROOF  离线接手并重绑凭据
  mpa doctor --abandon NEW --proof PROOF  永久放弃该副本的接手机会
  mpa doctor --withdraw ID --proof RETURN_PROOF  将原机退回停写状态
  mpa doctor --resume ID 解除已完成的停写，保持服务离线

用自己的项目（在项目目录运行）
  1  mpa doctor          检查项目和可用的 AI 客户端
  2  mpa init            导入已提交的版本，或在空目录创建项目
                         mpa init codex 指定客户端，--local 只创建本地队列
  3  mpa task "{goal}" --read-only
  4  mpa status          查看任务进度和结果
  5  mpa stop            需要时暂停领取
     {warning}

管理任务
  mpa task "目标" [--read-only | --write src,tests] [--hold]
                         默认派发，负责人补全计划。--hold 只暂缓这一项
  mpa stop               停止领取新任务，正在执行的任务可收尾
  mpa start              恢复项目，历史暂缓继续有效
  mpa hold ID            暂停这张工单及其子单的新领取
  mpa release ID         仅解除这张工单的暂停
  mpa resume ID "说明" [--reconciled]   核实旧回执后恢复指定历史工单
  mpa merge-history ID 目标ID "说明"    归并历史重复项，保留原证据
  mpa answer ID "答复"   回复提问
  mpa accept ID "意见"   验收交付，代码不会自动合并
                         需联合验收的目标请打开 mpa → 工单和证据
  mpa rework ID "意见"   退回修改
  mpa retry ID           检查工作区后重试失败任务

更多操作
  mpa projects           列出项目和路径
  mpa -p app status      在任意目录按项目名操作
  mpa init --local ~/app ~/api   批量初始化项目
  mpa init --snapshot-store 项目名 路径 [--commit 哈希]   预览只读导入
  mpa knowledge 关键词   搜索已发布的项目知识
  mpa models [JSON]      列出或管理本机团队模型实例
  mpa memory             配置可选的记忆模型
  mpa git status         使用 Git 查看工作区
  mpa --lang en|zh       选择语言，也可以设置 MPA_LANG
  mpa install --help     从解压目录安装
  mpa --version          查看版本"#
        )
    );
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .ok_or(tr("Set HOME to your home directory.", "请设置 HOME").into())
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
        return Err(tr("mpa manages local repositories. Unset MPA_ADMIN_HTTP and AGENT_MEMORY_ADMIN_ENDPOINT or use mpa_project.", "mpa 只管理本机仓库。请取消 MPA_ADMIN_HTTP 和 AGENT_MEMORY_ADMIN_ENDPOINT，或使用 mpa_project。").into());
    }
    Ok(opts)
}

fn repository() -> Result<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| {
            msg!(
                "Install Git and check PATH ({e})",
                "请先安装 Git 并检查 PATH ({e})"
            )
        })?;
    if !out.status.success() {
        return Err(tr(
            "Open mpa to manage projects, or run mpa init in an empty directory.",
            "请运行 mpa 0 管理项目，或在空目录执行 mpa init。",
        )
        .into());
    }
    let root = String::from_utf8(out.stdout).map_err(|_| {
        tr(
            "The repository path must use UTF-8.",
            "仓库路径需要使用 UTF-8",
        )
    })?;
    fs::canonicalize(root.trim_end_matches('\n')).map_err(|e| e.to_string())
}

fn detected() -> Vec<HarnessKind> {
    HARNESSES
        .into_iter()
        .filter(|h| ensure_harness_binary_available(*h).is_ok())
        .collect()
}

fn no_tool() -> &'static str {
    tr(
        "No AI client found. Install and sign in to codex, dsh, agy or pi, then run mpa doctor.",
        "未找到 AI 工具。请安装并登录 codex、dsh、agy 或 pi 中任意一个，再运行 mpa doctor。",
    )
}

fn choose(requested: Option<&str>) -> Result<HarnessKind> {
    if let Some(name) = requested {
        let kind = HarnessKind::parse(name)?;
        ensure_harness_binary_available(kind).map_err(|e| {
            msg!(
                "{e}\nRun mpa doctor to check available AI clients.",
                "{e}\n请运行 mpa doctor 检查可用的 AI 工具。"
            )
        })?;
        return Ok(kind);
    }
    match detected().as_slice() {
        [] => Err(no_tool().into()),
        [only] => Ok(*only),
        tools => Err(msg!(
            "Several clients found. Choose one you have signed in to\n{}",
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
    println!(
        "{}",
        msg!(
            "State directory  {}",
            "状态目录  {}",
            opts.state_dir.display()
        )
    );
    println!(
        "{}",
        tr(
            "Menu  mpa    Memory settings  mpa memory",
            "0 号指挥台  mpa 0    记忆设置  mpa memory"
        )
    );
    let repo = setup::diagnose();
    for kind in HARNESSES {
        match ensure_harness_binary_available(kind) {
            Ok(path) => println!(
                "{}",
                msg!(
                    "Available  mpa init {}    ({})",
                    "可选  mpa init {}    ({})",
                    kind.as_str(),
                    path.display()
                )
            ),
            Err(err) if err.contains("MPA_") => println!("{}", msg!("Note  {err}", "提示  {err}")),
            _ => {}
        }
    }
    if !on_path("node") {
        println!(
            "{}",
            tr(
                "Node.js is missing. Codex and AGY hooks and the Pi host require Node.js.",
                "提示  未找到 node。Codex、AGY 的钩子和 Pi 宿主需要 Node.js。"
            )
        );
    }
    if is_host_mode_off_env() {
        println!(
            "{}",
            tr(
                "MPA_HOST_MODE has disabled automatic execution.",
                "提示  MPA_HOST_MODE 已关闭自动执行器。"
            )
        );
    }
    if detected().is_empty() {
        if let Err(err) = &repo {
            println!("{}", msg!("Note  {err}", "提示  {err}"));
        }
        println!(
            "{}  {}",
            tr(
                "Local mode · Run mpa demo to try the queue.",
                "本地模式 · 可以运行 mpa demo 试用项目和队列。"
            ),
            no_tool()
        );
        return repo;
    }
    repo?;
    println!("{}", tr("New project? Choose an mpa init command above. For an existing project run mpa status.", "下一步  新项目请选一个工具执行上面的 mpa init 命令。已有项目请运行 mpa status。"));
    Ok(())
}

async fn read_board(client: &AdminClient, name: &str) -> Result<Value> {
    let board = client.work(name, json!({"action":"list"})).await?;
    if !board["version"].is_u64() || !board["seats"].is_object() || !board["orders"].is_array() {
        return Err(tr(
            "No task queue returned. Check the agent-channel version.",
            "服务端未返回工单队列，请检查 agent-channel 版本。",
        )
        .into());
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
    if board["instance"].is_string() {
        req["expected_instance"] = board["instance"].clone();
    }
    let result = client.work(name, req).await.map_err(|e| {
        msg!(
            "{e}\nRefresh or run mpa -p {name} status before trying again.",
            "{e}\n请刷新项目或运行 mpa -p {name} status 核对最新状态后再操作。"
        )
    })?;
    board["version"] = result["version"].clone();
    Ok(result)
}

async fn init(
    client: &AdminClient,
    name: &str,
    board: &mut Value,
    kind: HarnessKind,
) -> Result<String> {
    let harness = kind.as_str();
    let instance = board["instance"]
        .as_str()
        .ok_or(tr(
            "Update agent-channel and retry setup.",
            "请更新 agent-channel 后重新初始化",
        ))?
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
                return Err(msg!(
                    "Agent #{id} is already in use. Check mpa_agent list.",
                    "Agent #{id} 已被占用，请使用 mpa_agent list 核对。"
                ));
            }
        } else {
            client.spawn_orchestrator_agent(&id, &label).await?;
        }
        ids.push(id);
    }
    for (index, id) in ids.iter().enumerate() {
        if board["seats"][id]["harness"] != harness {
            let role = if index == 0 { "leader" } else { "member" };
            let mut join = json!({"action":"join","agent":id,"harness":harness,"role":role});
            if board["runtime_defaults"][role][harness].is_object() && board["seats"][id].is_null()
            {
                join["expected_default"] = board["runtime_defaults"][role][harness].clone();
            }
            edit(client, name, board, join).await?;
        }
    }
    edit(
        client,
        name,
        board,
        json!({"action":"leader","agent":ids[0]}),
    )
    .await?;
    let updated = read_board(client, name).await?;
    Ok(msg!(
        "Team ready for {name} · {harness} · Leader {} · Member {}",
        "已为 {name} 组队 · {harness} · 负责人 {} · 成员 {}",
        person(&updated, &ids[0]),
        person(&updated, &ids[1])
    ))
}

fn person(board: &Value, id: &str) -> String {
    board["display_names"][id]
        .as_str()
        .map(|name| format!("{name} #{id}"))
        .unwrap_or_else(|| format!("#{id}"))
}

fn owner_caption(order: &Value, name: &str) -> String {
    let id = text(&order["owner"]).trim();
    if id.is_empty() {
        return tr("Unassigned", "未指派").into();
    }
    if order["owner_verified"] != true {
        return format!(
            "{} #{id} · {}",
            tr("Historical ID", "历史编号"),
            tr("Identity unverified", "身份未核实")
        );
    }
    match name {
        "" => format!("#{id}"),
        name => format!("{name} #{id}"),
    }
}

fn order_owner(board: &Value, order: &Value) -> String {
    owner_caption(order, text(&board["display_names"][text(&order["owner"])]))
}

fn state_label(state: &str) -> &str {
    match state {
        "DRAFT" => tr("Draft", "草稿"),
        "READY" => tr("Queued", "等待执行"),
        "LOCKED" => tr("Blocked", "条件未满足"),
        "RUNNING" => tr("In progress", "正在执行"),
        "WAITING" => tr("Waiting for input or work", "等待答复或成员交付"),
        "SUBMITTED" => tr("Ready for review", "等待验收"),
        "ACCEPTED" => tr("Accepted", "已验收"),
        "FAILED" => tr("Failed", "执行失败"),
        "CANCELLED" => tr("Cancelled", "已取消"),
        _ => state,
    }
}

fn details(order: &Value) {
    for (key, label) in [
        ("note", tr("Note", "说明")),
        ("result", tr("Result", "交付结果")),
        ("commit", tr("Commit", "提交版本")),
    ] {
        if !text(&order[key]).is_empty() {
            println!("  {label}  {}", text(&order[key]));
        }
    }
    if let Some(cause) = order["dispatch_blocker"].as_str().filter(|_| {
        !matches!(
            text(&order["state"]),
            "ACCEPTED" | "CANCELLED" | "SUBMITTED"
        )
    }) {
        let reason = match cause {
            "write_permission_changed" => {
                tr("Recheck the authorized project paths", "请复核项目写入范围")
            }
            "project_stopped" => tr("Project claims paused", "项目暂停领取"),
            "pending_reconciliation" => tr(
                "Check the previous attempt and its receipt",
                "请核对之前的尝试和回执",
            ),
            "historical_hold" => tr("Historical assignment on hold", "历史工单暂缓"),
            "historical_merged" => tr("Merged assignment", "已归并的工单"),
            "queued" => tr("Earlier request asked only to queue", "旧请求只排队"),
            "draft" => tr("Draft", "草稿"),
            "manual" => tr("Individual hold", "单项暂缓"),
            other => other,
        };
        println!("  {}  {reason}", tr("Scheduling", "调度"));
    }
    for blocker in order["blockers"].as_array().into_iter().flatten() {
        let reason = match text(blocker) {
            "missing_leader" => tr("No leader assigned", "尚未指定负责人"),
            "invalid_owner" => tr("Task needs an owner", "需要重新分配任务"),
            "parent_locked" => tr("Parent task is on hold", "上级任务尚未解锁"),
            "manual" => tr("Manually paused", "已手动暂停"),
            "approval" => tr("Approval required", "等待批准"),
            other => other,
        };
        println!("  {}  {reason}", tr("Blocked by", "等待条件"));
    }
}

fn needs_resume(board: &Value) -> bool {
    !claims_enabled(board)
        || (board["queued_delivery"] == true && board["automatic"] != true)
        || board["orders"].as_array().into_iter().flatten().any(|o| {
            o["dispatch_intent"] == "queued"
                && !matches!(text(&o["state"]), "ACCEPTED" | "CANCELLED" | "SUBMITTED")
        })
}

fn claims_enabled(board: &Value) -> bool {
    board["stopped"]
        .as_bool()
        .map_or(board["automatic"] == true, |stop| !stop)
}

fn automatic(board: &Value) -> &'static str {
    if claims_enabled(board) {
        tr("New assignments enabled", "可领取新交办")
    } else {
        tr("New claims paused", "已暂停领取")
    }
}

fn integration_review_hint() -> &'static str {
    tr(
        "Open mpa and press / → Tasks and evidence to review the integration",
        "打开 mpa，按 / 选择「工单和证据」核对联合验证结果并验收",
    )
}

fn order_hold_action(board: &Value, order: &Value) -> Option<&'static str> {
    // A partial or older board without this flag cannot tell us which
    // transition the user would confirm.
    let held = order["hold"].as_bool()?;
    if matches!(board["status"].as_str(), Some(status) if status != "active")
        || !order["merged_into"].is_null()
    {
        return None;
    }
    let state = text(&order["state"]);
    if matches!(state, "READY" | "LOCKED")
        || (order["parent"].is_null()
            && matches!(state, "RUNNING" | "WAITING" | "FAILED" | "SUBMITTED"))
    {
        Some(if held { "release" } else { "hold" })
    } else {
        None
    }
}

fn order_hold_notice() -> &'static str {
    tr(
        "New claims paused for this order and its subtasks. Work already claimed can finish.",
        "已暂停这张工单及其子单的新领取。已领取的工作仍可收尾。",
    )
}

fn show(name: &str, board: &Value, named: bool) {
    let cli = if named {
        format!("mpa -p {name}")
    } else {
        "mpa".to_owned()
    };
    let orders = board["orders"].as_array().unwrap();
    println!(
        "{} {name} · {} · {} · {} {}",
        tr("Project", "项目"),
        text(&board["status"]),
        automatic(board),
        orders.len(),
        tr(if orders.len() == 1 { "task" } else { "tasks" }, "项任务")
    );
    for (id, seat) in board["seats"].as_object().unwrap() {
        let role = if board["leader"] == *id {
            tr("Leader", "负责人")
        } else {
            tr("Member", "成员")
        };
        println!("  {role} {}  {}", person(board, id), text(&seat["harness"]));
    }
    for order in orders {
        let id = text(&order["id"]);
        let state = text(&order["state"]);
        println!(
            "\n{id}  {state} · {}  {}  {}",
            state_label(state),
            order_owner(board, order),
            text(&order["outcome"])
        );
        details(order);
        if let Some(into) = order["merged_into"].as_str() {
            println!("  {}  {into}", tr("Merged into", "已归并到"));
            continue;
        }
        if order["parent"].is_null() && !matches!(state, "ACCEPTED" | "CANCELLED") {
            let note = tr("Prior receipts checked", "已核对原回执");
            match order["dispatch_intent"].as_str() {
                Some("historical") => println!(
                    "  {}  {cli} resume {id} \"{note}\" · {cli} merge-history {id} INTO \"{note}\"",
                    tr("Historical hold", "历史暂缓")
                ),
                Some("reconcile") => println!(
                    "  {}  {cli} resume {id} \"{note}\" --reconciled",
                    tr(
                        "Check prior effects before resuming",
                        "恢复前请核实旧操作的实际结果"
                    )
                ),
                Some("queued") => println!(
                    "  {}  {cli} start",
                    tr("Earlier queue request", "旧协议排队项")
                ),
                _ => {}
            }
        }
        if let Some(action) = order_hold_action(board, order) {
            let label = if action == "release" {
                tr("Individual hold", "单项暂缓")
            } else {
                tr("Pause new claims", "暂停新领取")
            };
            println!("  {label}  {cli} {action} {id}");
        }
        match state {
            "SUBMITTED" if order["parent"].is_null() => {
                let review = if order["integration"]["kind"] == "goal" {
                    integration_review_hint().to_owned()
                } else {
                    format!("{cli} accept {id} \"{}\"", tr("Approved", "验收通过"))
                };
                println!(
                    "  {review}  {}  {cli} rework {id} \"{}\"",
                    tr("or", "或"),
                    tr("Changes requested", "修改意见")
                )
            }
            "WAITING" if order["parent"].is_null() => {
                println!(
                    "  {}  {cli} answer {id} \"{}\"",
                    tr("If asked", "如需答复"),
                    tr("Your reply", "答复内容")
                )
            }
            "FAILED" => println!(
                "  {}  {cli} retry {id}",
                tr("Check the workspace, then retry", "检查工作区后重试")
            ),
            _ => {}
        }
    }
    if board["leader"].is_null() {
        println!(
            "{}  mpa doctor → {cli} init",
            tr(
                "Local queue ready. Check available clients, then set up a team.",
                "本地队列已就绪，尚未组队。检查可用客户端，然后组队。"
            )
        );
    } else if claims_enabled(board) {
        println!(
            "{}  {cli} stop",
            tr("Stop picking up tasks", "停止领取新任务")
        );
    } else if board["stopped"] == true {
        println!("{}  {cli} start", tr("Resume new claims", "恢复领取"));
    } else if orders
        .iter()
        .all(|o| matches!(text(&o["state"]), "ACCEPTED" | "CANCELLED"))
    {
        println!("{}  {cli} task \"{}\"", tr("Next", "下一步"), example());
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

async fn project(args: &[&str], named: Option<&str>) -> Result<()> {
    let opts = options()?;
    let client = opts.connect_client().await?;
    let name = match named {
        Some(name) => name.to_owned(),
        None => {
            let projects = client.list_projects().await?;
            setup::lookup(&projects, &setup::current(&projects)?)?
                .ok_or(tr(
                    "Run mpa init first to set up this repository.",
                    "当前仓库还没有项目，请先运行 mpa init。",
                ))?
                .name
                .clone()
        }
    };
    let mut board = read_board(&client, &name).await?;
    if board["enabled"] != true {
        return Err(msg!(
            "On-demand tasks are disabled for {name}. Check mpa_project --state-dir '{}' status --name {name}", "项目 {name} 尚未启用按需工单。请用 mpa_project --state-dir '{}' status --name {name} 核对已有项目。",opts.state_dir.display()
        ));
    }
    if args[0] == "knowledge" {
        let result = client
            .work(
                &name,
                json!({"action":"knowledge.search","query":args.get(1).unwrap_or(&"")}),
            )
            .await?;
        let items = result["items"].as_array().ok_or(tr(
            "Invalid project knowledge response.",
            "项目知识返回格式错误",
        ))?;
        if items.is_empty() {
            println!(
                "{}",
                msg!(
                    "No matching published knowledge in {name}.",
                    "项目 {name} 暂无匹配的已发布知识。"
                )
            );
        }
        for doc in items {
            println!(
                "{}  {}\n{}",
                text(&doc["id"]),
                text(&doc["entry"]["title"]),
                text(&doc["entry"]["content"])
            );
        }
        return Ok(());
    }
    if args[0] == "status" {
        show(&name, &board, named.is_some());
        return Ok(());
    }
    change(&client, &name, &mut board, args).await?;
    if args[0] == "hold" {
        println!("{}", order_hold_notice());
    } else if args[0] == "start" {
        println!(
            "{}\n{}  mpa -p {name} status",
            scheduling_notice(),
            tr("Check progress", "查看进度")
        );
    }
    if matches!(args[0], "start" | "task" | "resume" | "release") && is_host_mode_off_env() {
        println!(
            "{}",
            tr(
                "MPA_HOST_MODE is off. Services started with this setting will not pick up tasks.",
                "提示  当前环境的 MPA_HOST_MODE 已关闭执行器，使用此配置启动的服务不会领取任务。"
            )
        );
    }
    board = read_board(&client, &name).await?;
    show(&name, &board, named.is_some());
    Ok(())
}

// Use the same board version that the user reviewed, including after a prompt.
fn default_acceptance() -> &'static str {
    tr("Meet the stated requirements. Provide evidence, verification results and unresolved issues.","满足任务中列出的要求，提供可复核的依据、验证结果及未解决的问题。")
}

fn task_request(board: &Value, outcome: &str, mut options: &[&str]) -> Result<Value> {
    if board["dispatch_protocol"] != "order.dispatch.v1" || !board["instance"].is_string() {
        return Err(tr(
            "Update agent-channel before dispatching a new task.",
            "请先更新 agent-channel，再派发新任务。",
        )
        .into());
    }
    let mut paths: Option<Vec<&str>> = None;
    let (mut hold, mut read_only) = (false, false);
    let bad = tr(
        "Use --read-only or --write PATHS and optionally --hold.",
        "请选择 --read-only 或 --write 路径，可另加 --hold。",
    );
    while !options.is_empty() {
        match options {
            ["--hold", rest @ ..] if !hold => {
                hold = true;
                options = rest;
            }
            ["--read-only", rest @ ..] if !read_only && paths.is_none() => {
                read_only = true;
                options = rest;
            }
            ["--write", value, rest @ ..] if !read_only && paths.is_none() => {
                let list: Vec<_> = value.split(',').map(str::trim).collect();
                if list.iter().any(|p| p.is_empty() || p.starts_with("--")) {
                    return Err(bad.into());
                }
                paths = Some(list);
                options = rest;
            }
            _ => return Err(bad.into()),
        }
    }
    Ok(
        json!({"action":"create","dispatch_protocol":board["dispatch_protocol"],
        "outcome":outcome,"planning":true,"work_kind":if read_only{"read_only"}else{"change"},
        "write_paths":paths.unwrap_or_default(),"hold":hold}),
    )
}

async fn change(client: &AdminClient, name: &str, board: &mut Value, args: &[&str]) -> Result<()> {
    let request = match args {
        ["task", outcome, flags @ ..] => task_request(board, outcome, flags)?,
        [action @ ("hold" | "release"), id] => json!({"action":action,"id":id}),
        ["resume", id, note, "--reconciled"] => {
            json!({"action":"resume","id":id,"note":note,"reconciled":true})
        }
        ["merge-history", id, into, note] => {
            json!({"action":"merge_history","id":id,"into":into,"note":note})
        }
        ["start" | "stop"] => json!({"action":"automatic","on":args[0]=="start"}),
        ["retry", id] => json!({"action":"retry","id":id}),
        [action, id, note] => json!({"action":action,"id":id,"note":note}),
        _ => unreachable!(),
    };
    edit(client, name, board, request).await?;
    Ok(())
}

async fn demo() -> Result<()> {
    // Only initialise a freshly created directory. Never snapshot the user's files.
    if !on_path("git") {
        return Err(tr(
            "This sample needs Git. Install Git or use the bundled Linux release.",
            "示例需要 Git，请使用包含运行环境的 Linux 发布包。",
        )
        .into());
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
        return Err(tr(
            "Unset Git workspace variables before running mpa demo.",
            "请在未设置 Git 工作区变量的终端运行 mpa demo。",
        )
        .into());
    }
    let root = env::current_dir()
        .map_err(|e| e.to_string())?
        .join("mpa-demo");
    fs::create_dir(&root).map_err(|e| {
        msg!(
            "Cannot create {} ({e}). For an existing sample, run cd mpa-demo then mpa status.",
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
    let client = opts.connect_client().await?;
    let name = project_name(&root, &client.list_projects().await?);
    client.create_project(&name, &root, false).await?;
    let mut board = read_board(&client, &name).await?;
    edit(&client, &name, &mut board, json!({"action":"enable"})).await?;
    println!("{}", msg!("Created {name} with an empty local queue and no AI client.\n  cd mpa-demo\n  mpa status\n  mpa doctor", "本地项目 {name} 和工单队列已创建。未绑定 AI 工具。下一步\n  cd mpa-demo\n  mpa status\n  mpa doctor"));
    Ok(())
}

async fn project_command(args: &[&str], named: Option<&str>) -> Result<()> {
    match args {
        ["init", rest @ ..] => setup::initialize(rest, named).await,
        ["status" | "start" | "stop" | "knowledge"]
        | ["hold" | "release" | "retry" | "knowledge", _]
        | ["task", _, ..]
        | ["merge-history", _, _, _]
        | ["resume", _, _, "--reconciled"]
        | ["answer" | "accept" | "rework" | "resume", _, _]
            if args.iter().all(|s| !s.trim().is_empty()) =>
        {
            project(args, named).await
        }
        _ => Err(tr(
            "Invalid arguments. Quote tasks and replies. Run mpa --help for examples.",
            "参数有误。任务和答复请用引号括起来。运行 mpa --help 查看用法。",
        )
        .into()),
    }
}

async fn run(args: &[&str]) -> Result<()> {
    match args {
        ["demo"] => demo().await,
        ["models", "source", rest @ ..] => sources::run(rest),
        ["git", tail @ ..] => Err(Command::new("git").args(tail).exec().to_string()),
        ["--version" | "-V"] => {
            println!("mpa {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["install", tail @ ..] => install::run(tail).await,
        ["models", "-h" | "--help"] => {
            println!("{}",tr("mpa models [JSON]   Local profiles and defaults. Run mpa models to read the version before editing. See docs/workflows.md.","mpa models [JSON]   本机模型实例和默认值。修改前用 mpa models 查询目录版本，详见 docs/workflows.md。"));
            Ok(())
        }
        ["models"] | ["models", _] => {
            let request = match args.get(1) {
                Some(raw) => {
                    serde_json::from_str(raw).map_err(|_| "Invalid model settings request.")?
                }
                None => json!({"action":"list"}),
            };
            let result = options()?.connect_client().await?.models(request).await?;
            println!("{result:#}");
            Ok(())
        }
        ["memory", tail @ ..] => memory::run(tail).await,
        ["--legacy"] => desk::run(args).await,
        ["0" | "desk", tail @ ..] => desk::run(tail).await,
        ["projects"] => desk::projects().await,
        [] if io::stdin().is_terminal() && io::stdout().is_terminal() => desk::run(&[]).await,
        [] | ["--help" | "-h" | "help"] | [_, "--help" | "-h"] => {
            guide();
            Ok(())
        }
        ["doctor"] => doctor(&options()?),
        ["doctor", "--pause"] => maintenance::pause(options()?).await,
        ["doctor", "--backup", dest] => maintenance::backup(options()?, dest),
        ["doctor", "--restore", dir, "--into", dest, "--digest", digest] => {
            maintenance::restore(dir, dest, digest).await
        }
        ["doctor", "--restore-status", dest] => maintenance::status(dest),
        ["doctor", "--retire", dir, "--digest", digest, "--to", recipient] => {
            maintenance::retire(options()?, dir, digest, recipient)
        }
        ["doctor", "--activate", dest, "--from", dir, "--digest", digest, "--proof", proof] => {
            maintenance::activate(dest, dir, digest, proof).await
        }
        ["doctor", "--abandon", dest, "--proof", proof] => maintenance::abandon(dest, proof),
        ["doctor", "--withdraw", id, "--proof", proof] => {
            maintenance::withdraw(options()?, id, proof)
        }
        ["doctor", "--verify-backup", dir] => maintenance::verify(dir, None),
        ["doctor", "--verify-backup", dir, "--digest", digest] => {
            maintenance::verify(dir, Some(digest))
        }
        ["doctor", flag @ ("--resume" | "--abort-pause"), id] => {
            maintenance::resume(options()?, id, *flag == "--abort-pause")
        }
        ["doctor", "--storage"] => {
            let opts = options()?;
            let report = agent_channel::storage::StorageGuard::offline(
                &opts.state_dir,
                opts.data_dir.as_deref(),
                opts.memory_dir.as_deref(),
                false,
            )
            .map_err(|e| e.to_string())?;
            agent_channel::cli_common::print_json(&report)
        }
        ["-p" | "--project", name, tail @ ..] => project_command(tail, Some(name)).await,
        _ => project_command(args, None).await,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args: Vec<_> = env::args().skip(1).collect();
    if let Err(e) = language::init(&mut args) {
        eprintln!("mpa: {e}");
        return ExitCode::FAILURE;
    }
    if args.first().is_none_or(|arg| arg != "install") {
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
