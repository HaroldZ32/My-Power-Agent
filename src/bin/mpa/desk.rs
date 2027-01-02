//! Local human console. Only the human's explicit commands can select paths.
//! Scripted proposals remain on the director proposal/decision path.
use super::*;

const HUMAN_EN: &str = r#"Agent 0 is you · Local console · Reviewing tasks needs no AI account

Use P to choose a project. Tab switches between Conversation and Settings.
Press / for tasks, reports and team members. I writes to the secretary.
Use ↑↓ and Enter to act. R refreshes, L changes language and Q quits.
Use mpa --legacy to open the classic dashboard.
For shell commands use mpa 0 "status app". Replace app and IDs below.
  status app       Check tasks. Select a task in the dashboard to review it.
  stop app         Stop new claims. Running tasks can finish.
  inbox app        Check reports, resident leader questions and proposals.

Use the full WO-… task ID when running shell commands.
  WAITING     answer app WO-… Use the existing layout
              Only reply if the leader needs your input.
  SUBMITTED   accept app WO-… Tests verified
              or rework app WO-… Include mobile test results
  FAILED      retry app WO-…    Check the cause first.

For integrated goals, open mpa and choose Tasks and evidence to review.
Acceptance does not merge code. Replies, rework and retries can run again
while auto-run is on. Check status before start app. Charges may apply.

For a pending proposal #7, review the operation before approve app 7 or
reject app 7. For a resident leader's question use mpa_project answer
in your shell with its question ID. See README → Agent 0."#;

const HUMAN_ZH: &str = r#"0 号指挥台 · 0 号就是你 · 查看和验收无需创建 Agent、申请令牌或配置 AI

面板中按 P 选择项目，Tab 切换对话与配置，I 写给秘书。
按 / 跳到工单、请示、报告和团队，用 ↑↓ 选择，回车操作。
R 刷新，Esc 返回，L 切换语言，Q 退出。mpa --legacy 打开旧版面板。
命令行示例  mpa 0 "status app"。以下 app 和编号请换成实际值。
  状态 app      查看任务。在面板中选中任务后按回车操作。
  停止 app      停止领取新任务，已开始的任务可以收尾。
  收件箱 app    查看报告、常驻负责人请示和提案。

使用命令时请填写状态中完整的 WO-… 工单号。
  WAITING     答复 app WO-… 沿用现有布局
              负责人也可能在等成员交付，只在需要你决定时答复。
  SUBMITTED   验收 app WO-… 已核对测试结果
              或 退回 app WO-… 请补充移动端测试结果
  FAILED      重试 app WO-…    先排查失败原因。

需联合验收的目标请打开 mpa，在「工单和证据」中核对并验收。
验收不会合并代码。开启自动执行时，答复、退回和重试后可能立即执行。
重新启动前先核对队列，启动 app 会开启自动执行，可能产生费用。

遇到 pending 提案 #7，核对操作后输入 批准 app 7 或 拒绝 app 7。
常驻负责人的请示需在终端用 mpa_project answer 和请示号回复。
详见 README.zh-CN.md 的 Agent 0 章节。"#;

pub(super) fn human_guide() {
    println!("{}", tr(HUMAN_EN, HUMAN_ZH));
}

const GUIDE_EN: &str = r#"MPA · Local console

  mpa 0 "status app"          Example shell invocation

  init ~/app                  Create an empty project or import committed files
  projects                    List projects
  team app codex              Choose a client you have signed in to
  task app Add a search box   Add a task
  status app                  Review tasks and results
  knowledge app WORD          Search published project knowledge
  start app / stop app        Toggle auto-run. Model calls may incur charges
  answer app ID TEXT          Reply to a WAITING task. Also accept, rework or retry
  Open the project assistant in the dashboard to review sharing before sending.
  inbox app                   Read reports, questions and proposals
  approve app NUMBER          Approve a proposal, or use reject
  memory / memory-status      Configure models or check usage
  help / quit"#;

const GUIDE_ZH: &str = r#"MPA · 0 号指挥台    本机管理员

  mpa 0 "status app"          在系统终端执行单条指令的示例
  初始化项目 ~/app、~/api     创建空项目或导入已有 HEAD，可用顿号分隔多个路径
  项目列表                    查看全部项目
  组队 app codex              选择已登录的客户端
  下单 app 给首页添加搜索框   添加工单
  状态 app                    查看队列和交付
  知识 app 关键词             查已发布的项目知识
  启动 app / 停止 app         开关自动执行，开启后会调用模型，可能产生费用
  答复 app 工单号 答复内容    也可使用 验收、退回、重试
  请在面板中打开项目助手，核对分享范围后再发送。
  收件箱 app                  查看报告、请示和提案
  批准 app 提案号             或使用 拒绝
  记忆设置 / 记忆状态         配置模型或查看实际调用
  帮助 / 退出"#;

pub(super) async fn projects() -> Result<()> {
    let projects = options()?.connect_client().await?.list_projects().await?;
    if projects.is_empty() {
        println!(
            "{}",
            tr(
                "No projects yet. Open mpa and select Add project.",
                "尚无项目。试试  mpa 0 \"初始化项目 ~/app\""
            )
        );
    }
    for p in projects {
        println!("  {}  {}  {}", p.name, p.status, p.location);
    }
    Ok(())
}

fn split(s: &str) -> (&str, &str) {
    let (head, tail) = s
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((s.trim(), ""));
    (head, tail.trim())
}

fn entry(name: &str, item: &Value) {
    println!(
        "#{}  {}  {}",
        item["seq"],
        text(&item["status"]),
        text(&item["reply"]["summary"])
    );
    if item["reply"]["operation"].is_object() {
        println!("  {}", item["reply"]["operation"]);
        if item["status"] == "pending" {
            let seq = &item["seq"];
            println!(
                "  {}",
                msg!(
                    "Review first, then approve {name} {seq} or reject {name} {seq}",
                    "核对操作后选择  批准 {name} {seq}  或  拒绝 {name} {seq}"
                )
            );
        }
    }
}

async fn director(action: &str, name: &str, content: &str) -> Result<()> {
    let mut req = match action {
        "秘书" => {
            return Err(tr(
                "Open the project assistant in the dashboard. No message was sent.",
                "请在面板中打开项目助手。消息尚未发送。",
            )
            .into())
        }
        "收件箱" if content.is_empty() => json!({"action":"inbox"}),
        "批准" | "拒绝" => {
            json!({"action":"decide","seq":content.parse::<u64>().map_err(|_|tr("Enter the proposal number.", "请填提案号"))?,"approve":action=="批准"})
        }
        _ => {
            return Err(tr(
                "Enter help for inbox commands.",
                "请用 帮助 查看收件箱用法。",
            )
            .into())
        }
    };
    req["project"] = json!(name);
    let response = options()?.connect_client().await?.director(req).await?;
    if action == "收件箱" {
        for q in response["questions"].as_array().into_iter().flatten() {
            println!(
                "{}",
                msg!(
                    "Question {}  #{}  {}",
                    "请示 {}  #{}  {}",
                    text(&q["id"]),
                    text(&q["agent"]),
                    text(&q["prompt"])
                )
            );
        }
        if response["questions"]
            .as_array()
            .is_some_and(|qs| !qs.is_empty())
        {
            println!("{}", tr("Reply to resident questions in your shell with mpa_project answer --name PROJECT --qid ID \"REPLY\". Use the same state directory. See Agent 0 in README.",
                "请示要在终端用 mpa_project answer --name 项目名 --qid 请示号 \"答复内容\" 回复。请使用相同状态目录，详见 README.zh-CN.md 的 Agent 0 章节。"));
        }
        for r in response["reports"].as_array().into_iter().flatten() {
            println!(
                "{}",
                msg!(
                    "Report {}  #{}  {}",
                    "报告 {}  #{}  {}",
                    r["id"],
                    text(&r["sender"]),
                    r["payload"]
                )
            );
        }
        for item in response["entries"].as_array().into_iter().flatten() {
            entry(name, item);
        }
        println!(
            "{}",
            msg!(
                "Inbox for {name}. Showing up to 50 reports and 50 proposals.",
                "以上为 {name} 收件箱首页，每类报告和提案最多显示 50 条。"
            )
        );
    } else {
        let decision = if action == "批准" {
            tr("Approved", "已批准")
        } else {
            tr("Rejected", "已拒绝")
        };
        println!("{decision} {} #{content}", tr("proposal", "提案"));
    }
    Ok(())
}

pub(super) async fn dispatch(line: &str) -> Result<()> {
    let (cmd, rest) = split(line);
    let cmd = match cmd {
        "ask" => "秘书",
        "inbox" => "收件箱",
        "approve" => "批准",
        "reject" => "拒绝",
        other => other,
    };
    match cmd {
        "帮助" | "help" | "--help" | "-h" => {
            if matches!(cmd, "--help" | "-h") || rest == "0" {
                human_guide();
            }
            if rest != "0" {
                println!("{}", tr(GUIDE_EN, GUIDE_ZH));
            }
            return Ok(());
        }
        "项目列表" | "projects" => return projects().await,
        "记忆设置" | "memory" => return memory::run(&[]).await,
        "记忆状态" | "memory-status" => return memory::run(&["status"]).await,
        "初始化项目" | "初始化" | "导入项目" | "init" => {
            let paths: Vec<_> = rest.split('、').map(str::trim).collect();
            if paths.iter().any(|p| p.is_empty()) {
                return Err(tr(
                    "Enter a project path, for example init ~/app",
                    "请指定工程路径，例如 初始化项目 ~/app、~/api",
                )
                .into());
            }
            return setup::initialize_paths(&paths, None, None).await;
        }
        _ => {}
    }
    let (name, body) = split(rest);
    if name.is_empty() {
        return Err(tr(
            "Enter a project name. Type help for examples.",
            "请指定项目名。输入 帮助 查看用法。",
        )
        .into());
    }
    let (id, note) = split(body);
    let args = match cmd {
        "状态" | "status" if body.is_empty() => vec!["status"],
        "下单" | "task" => vec!["task", body],
        "知识" | "knowledge" if body.is_empty() => vec!["knowledge"],
        "知识" | "knowledge" => vec!["knowledge", body],
        "组队" | "team" if HarnessKind::parse(body).is_ok() => vec!["init", body],
        "启动" | "start" if body.is_empty() => vec!["start"],
        "停止" | "stop" if body.is_empty() => vec!["stop"],
        "答复" | "answer" => vec!["answer", id, note],
        "验收" | "accept" => vec!["accept", id, note],
        "退回" | "rework" => vec!["rework", id, note],
        "重试" | "retry" if note.is_empty() => vec!["retry", id],
        "收件箱" | "秘书" | "批准" | "拒绝" => return director(cmd, name, body).await,
        _ => {
            return Err(tr(
                "Unknown command. Enter help for examples.",
                "无法识别指令。输入 帮助 查看用法。",
            )
            .into())
        }
    };
    project_command(&args, Some(name)).await
}

pub(super) async fn run(args: &[&str]) -> Result<()> {
    let launch = match args {
        [] => console::Launch::Conversation,
        ["--legacy"] => console::Launch::Legacy,
        ["--quiet-assignments"] => console::Launch::QuietAssignments,
        _ => return dispatch(&args.join(" ")).await,
    };
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return console::run(launch).await;
    }
    menu::run().await
}
