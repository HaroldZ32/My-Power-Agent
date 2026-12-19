//! Line-oriented prompts keep the console usable in basic terminals and over SSH.
use super::*;
use std::io::Write;

fn input(prompt: &str) -> Result<Option<String>> {
    print!("{prompt} › ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    if io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?
        == 0
    {
        return Ok(None);
    }
    Ok(Some(line.trim().to_owned()))
}

fn field(prompt: &str) -> Result<String> {
    input(&format!(
        "{prompt}  {}",
        tr("[Enter to cancel]", "[回车取消]")
    ))
    .map(Option::unwrap_or_default)
}

fn confirm(prompt: &str) -> Result<bool> {
    let answer = input(&format!("{prompt} [y/N]"))?.unwrap_or_default();
    Ok(matches!(
        answer.to_ascii_lowercase().as_str(),
        "y" | "yes" | "是"
    ))
}

fn select<'a, T>(items: &'a [T], choice: &str, first: usize) -> Result<&'a T> {
    choice
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(first))
        .and_then(|i| items.get(i))
        .ok_or_else(|| tr("Choose a number shown above.", "请输入上面列出的编号。").into())
}

fn walkthrough() -> Result<()> {
    println!("{}", tr(
        "\nPractice · Sample data only. No files, accounts or model calls.\n\n  Goal     Find the command to start the app. Cite the README.\n  Result   Run npm start.\n\nThe answer needs a source.",
        "\n模拟体验 · 使用示例数据，不读写项目文件，不调用模型。\n\n  目标    找到启动命令，并引用 README 原文。\n  交付    运行 npm start。\n\n这次交付还缺少原文依据。"));
    match field(tr(
        "1  Request evidence    2  Accept as is",
        "1  退回补充依据    2  直接验收",
    ))?
    .as_str()
    {
        "1" => {
            println!(
                "{}",
                tr(
                    "Revised result   README.md says “Start the app with npm start.”",
                    "修改后交付    README.md 原文为“使用 npm start 启动应用”。"
                )
            );
            if !confirm(tr("Accept the revised result?", "验收这次修改？"))? {
                return Ok(());
            }
        }
        "2" => {}
        "" => return Ok(()),
        _ => return Err(tr("Choose 1 or 2 to practice.", "体验时请选择 1 或 2。").into()),
    }
    println!("{}", tr("Sample accepted. Acceptance never merges code. Choose 2 below to add your own project.",
        "模拟验收完成。验收不会自动合并代码。接下来选 2 添加自己的项目。"));
    Ok(())
}

pub(super) async fn run() -> Result<()> {
    loop {
        println!("{}", tr(
            "\nMy-Power-Agent  ·  Give your team a task and review the result\n\n  1  Try a sample task       No account required\n  2  Add a project           New folder or Git repository\n  3  Open a project          Continue working or review tasks\n\n  0  Agent 0 · How to step in as the human reviewer\n  L  中文    help  Commands    q  Quit",
            "\nMy-Power-Agent  ·  给团队一个目标，查看并验收结果\n\n  1  模拟体验一次任务    无需账号\n  2  添加项目            新建文件夹或导入 Git 仓库\n  3  打开已有项目        继续工作或验收任务\n\n  0  我是 0 号 · 如何介入、答复和验收\n  L  English    帮助  查看指令    q  退出"));
        let Some(choice) = input(tr("Choose a number", "请选择编号"))? else {
            break;
        };
        let result = match choice.as_str() {
            "" => continue,
            "退出" | "quit" | "exit" | "q" | "Q" => break,
            "l" | "L" => {
                language::toggle();
                continue;
            }
            "0" => {
                desk::human_guide();
                continue;
            }
            "1" => walkthrough(),
            "2" => open(true).await,
            "3" => open(false).await,
            cmd if cmd.parse::<usize>().is_ok() => {
                Err(tr("Choose 0, 1, 2 or 3.", "请选择 0、1、2 或 3。").into())
            }
            cmd => desk::dispatch(cmd).await,
        };
        if let Err(e) = result {
            eprintln!("{}  {e}", tr("Note", "提示"));
        }
    }
    Ok(())
}

async fn open(add: bool) -> Result<()> {
    let client = options()?.connect_client().await?;
    let name = if add {
        println!("{}", tr(
            "Enter a folder path, for example ~/projects/app or . for this folder.\nNew or empty folders get an initial Git commit. Existing repositories use committed files only.",
            "输入文件夹路径，例如 ~/projects/app，当前目录可填 .\n新建或空文件夹会创建首次 Git 提交，已有仓库只导入已提交的文件。"));
        let path = field(tr("Folder", "文件夹"))?;
        if path.is_empty() {
            return Ok(());
        }
        setup::open_local(&client, &path, |s| println!("{s}")).await?
    } else {
        let projects = client.list_projects().await?;
        if projects.is_empty() {
            println!(
                "{}",
                tr(
                    "No projects yet. Choose 2 to add a folder.",
                    "还没有项目。选 2 添加文件夹。"
                )
            );
            return Ok(());
        }
        for (i, p) in projects.iter().enumerate() {
            println!("  {}  {}    {}", i + 1, p.name, p.location);
        }
        let choice = field(tr("Project number", "项目编号"))?;
        if choice.is_empty() {
            return Ok(());
        }
        select(&projects, &choice, 1)?.name.clone()
    };
    loop {
        let mut board = read_board(&client, &name).await?;
        if board["enabled"] != true || board["status"] != "active" {
            return Err(msg!("On-demand work unavailable for {name}. Check project mode and status with mpa_project.",
                "项目 {name} 当前无法执行任务，请用 mpa_project 核对项目状态和工单模式。"));
        }
        println!(
            "\n{} {name}  ·  {}",
            tr("Project", "项目"),
            automatic(&board)
        );
        let orders = board["orders"].as_array().unwrap();
        let available = board["leader"].is_null().then(detected);
        if let Some(tools) = &available {
            if tools.is_empty() {
                println!("{}", no_tool());
            } else {
                println!("{}", tr("Choose a signed-in AI client for the leader and member. This does not start tasks.",
                    "请选择已登录的 AI 客户端，组建负责人和成员两人团队。这一步不会启动任务。"));
                for (i, tool) in tools.iter().enumerate() {
                    println!("  {}  {}", i + 1, tool.as_str());
                }
            }
        } else {
            if orders.is_empty() {
                println!(
                    "{}",
                    tr(
                        "No tasks yet. Choose 1 to describe your goal.",
                        "暂无任务。选 1 说说你想做什么。"
                    )
                );
            }
            if board["automatic"] == true {
                println!(
                    "{}",
                    tr(
                        "Auto-run stays on after you quit. Choose 2 to stop it.",
                        "退出后仍会自动执行。选 2 可停止领取新任务。"
                    )
                );
            }
            for (i, order) in orders.iter().enumerate() {
                println!(
                    "  {}  {}{}  {}",
                    i + 3,
                    if order["parent"].is_null() {
                        ""
                    } else {
                        tr("Subtask · ", "子任务 · ")
                    },
                    state_label(text(&order["state"])),
                    text(&order["outcome"])
                );
            }
            println!(
                "\n  1  {}    2  {}",
                tr("Add task", "添加任务"),
                if board["automatic"] == true {
                    tr("Stop auto-run", "停止自动执行")
                } else {
                    tr("Enable auto-run", "开启自动执行")
                }
            );
            if !orders.is_empty() {
                println!(
                    "{}",
                    tr(
                        "  Choose a task number for details and review.",
                        "  输入任务编号可查看详情和验收。"
                    )
                );
            }
        }
        println!(
            "{}",
            tr(
                "  Enter  Refresh    b  Back    L  中文",
                "  回车  刷新    b  返回    L  English"
            )
        );
        let Some(choice) = input(tr("Choose", "请选择"))? else {
            return Ok(());
        };
        let result = match choice.as_str() {
            "" => continue,
            "b" | "B" | "返回" | "q" => return Ok(()),
            "l" | "L" => {
                language::toggle();
                continue;
            }
            n => match &available {
                Some(tools) => match select(tools, n, 1) {
                    Ok(tool) => init(&client, &name, &mut board, *tool)
                        .await
                        .map(|s| println!("{s}")),
                    Err(e) => Err(e),
                },
                None => action(&client, &name, &mut board, n).await,
            },
        };
        if let Err(e) = result {
            eprintln!("{}  {e}", tr("Note", "提示"));
        }
    }
}

async fn action(client: &AdminClient, name: &str, board: &mut Value, choice: &str) -> Result<()> {
    let auto = board["automatic"] == true;
    let orders = board["orders"].as_array().unwrap();
    match choice {
        "1" => {
            println!("{}  {}", tr("Example", "示例"), example());
            let goal = field(tr("What should the team do?", "希望团队做什么？"))?;
            if goal.is_empty() {
                return Ok(());
            }
            if auto {
                println!("{}", cost());
                if !confirm(tr("Add and run this task?", "添加并自动执行这项任务？"))? {
                    return Ok(());
                }
            }
            change(client, name, board, &["task", &goal]).await?;
            if !auto {
                println!(
                    "{}",
                    tr(
                        "Task queued. Check the queue, then choose 2 to start.",
                        "已加入队列。核对任务后，选 2 开始执行。"
                    )
                );
            }
        }
        "2" if auto => {
            change(client, name, board, &["stop"]).await?;
            println!(
                "{}",
                tr(
                    "No new tasks will start. Running tasks can finish.",
                    "已停止领取新任务，正在执行的任务可以收尾。"
                )
            );
        }
        "2" => {
            println!("{}", cost());
            if confirm(tr(
                "Enable auto-run for this project?",
                "为此项目开启自动执行？",
            ))? {
                change(client, name, board, &["start"]).await?;
            }
        }
        n => {
            let order = select(orders, n, 3)?;
            let id = text(&order["id"]).to_owned();
            println!(
                "\n{id}  {}  {}",
                state_label(text(&order["state"])),
                text(&order["outcome"])
            );
            details(order);
            let state = text(&order["state"]);
            if !order["parent"].is_null() && state != "FAILED" {
                println!(
                    "{}",
                    tr(
                        "The leader reviews this subtask.",
                        "这是子任务，由负责人验收。"
                    )
                );
                return Ok(());
            }
            let (op, prompt) = match state {
                "SUBMITTED" if order["integration"]["kind"] == "goal" => {
                    println!("{}", integration_review_hint());
                    match field(tr(
                        "2  Request changes    Enter  Back",
                        "2  退回修改    回车  返回",
                    ))?
                    .as_str()
                    {
                        "2" => ("rework", tr("What needs changing?", "修改意见")),
                        "" => return Ok(()),
                        _ => {
                            return Err(tr("Choose 2 or press Enter.", "请选择 2 或按回车。").into())
                        }
                    }
                }
                "SUBMITTED" => match field(tr(
                    "1  Accept without merging    2  Request changes",
                    "1  验收（不合并代码）    2  退回修改",
                ))?
                .as_str()
                {
                    "1" => ("accept", tr("Review note", "验收意见")),
                    "2" => ("rework", tr("What needs changing?", "修改意见")),
                    "" => return Ok(()),
                    _ => return Err(tr("Choose 1 or 2.", "请选择 1 或 2。").into()),
                },
                "WAITING" => ("answer", tr("Reply if needed", "如需答复，请输入内容")),
                "FAILED" => ("retry", ""),
                _ => return Ok(()),
            };
            if auto && op != "accept" {
                println!("{}", cost());
            }
            if op == "retry" {
                if confirm(tr(
                    "Retry after checking the workspace?",
                    "已检查工作区，重试这项任务？",
                ))? {
                    change(client, name, board, &[op, &id]).await?;
                }
            } else {
                let note = field(prompt)?;
                if !note.is_empty() {
                    change(client, name, board, &[op, &id, &note]).await?;
                }
            }
        }
    }
    Ok(())
}
