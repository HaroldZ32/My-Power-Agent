use super::*;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| msg!("Cannot run Git ({e})", "无法运行 Git ({e})"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

fn check_environment() -> Result<()> {
    if [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ]
    .iter()
    .any(|k| env::var_os(k).is_some())
    {
        return Err(tr(
            "Unset Git workspace variables before setting up a project.",
            "请在未设置 Git 工作区变量的终端初始化项目。",
        )
        .into());
    }
    Ok(())
}

fn empty(dir: &Path) -> Result<bool> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        if entry.map_err(|e| e.to_string())?.file_name() != ".git" {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn diagnose() -> Result<()> {
    check_environment()?;
    let cwd = env::current_dir().map_err(|e| e.to_string())?;
    match repository() {
        Ok(root) => {
            println!("{}", msg!("Git repository  {}", "Git 仓库  {}", root.display()));
            let status = inspect_git_workspace(&root, None)?;
            if status.has_head {
                if !status.dirty_files.is_empty() {
                    println!("{}", tr("Import uses HEAD. Uncommitted and untracked files stay in the original folder.", "提示  导入使用 HEAD，保留本地改动和未跟踪文件。"));
                }
            } else if status.dirty_files.is_empty() && empty(&root)? {
                println!("{}", tr("Empty repository. mpa init will make the first empty commit.", "空仓库  mpa init 会创建首次空提交。"));
            } else {
                return Err(tr("No commits yet. Commit the files you want to import first.", "仓库还没有提交，请先提交希望导入的文件。").into());
            }
        }
        Err(_) if empty(&cwd)? => println!("{}", tr("Empty folder. mpa init will set up Git and make the first empty commit.", "空目录  mpa init 会初始化 Git 并创建首次空提交。")),
        Err(_) => println!(
            "{}", tr("No repository here. Open mpa to manage projects or run mpa init PATH to create one.", "当前目录没有 Git 仓库。运行 mpa 0 管理其他项目，或用 mpa init 路径 创建新项目。")
        ),
    }
    Ok(())
}

fn resolve(path: Option<&str>, log: fn(String)) -> Result<PathBuf> {
    let dir = match path {
        Some(path) => agent_channel::memory::config::expand_tilde(path),
        None => repository().or_else(|_| env::current_dir().map_err(|e| e.to_string()))?,
    };
    if !dir.try_exists().map_err(|e| e.to_string())? {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    let root = dir.canonicalize().map_err(|e| e.to_string())?;
    if !root.join(".git").try_exists().map_err(|e| e.to_string())? {
        if !empty(&root)? {
            return Err(tr("This folder has files but no Git repository. Commit the files first or choose an empty folder.", "目录非空且没有 Git 仓库。请先提交要导入的文件，或指定空目录。").into());
        }
        git(&root, &["init", "-q"])?;
    }
    if git(&root, &["rev-parse", "--show-toplevel"])?.as_str()
        != root.to_str().ok_or(tr(
            "The project path must use UTF-8.",
            "项目路径需要使用 UTF-8",
        ))?
    {
        return Err(tr(
            "Select the root folder of the repository.",
            "请指定仓库根目录。",
        )
        .into());
    }
    if git(&root, &["rev-parse", "--verify", "HEAD^{commit}"]).is_err() {
        if !empty(&root)? || !git(&root, &["ls-files", "--cached"])?.is_empty() {
            return Err(tr(
                "No commits yet. Commit the files you want to import first.",
                "尚无提交，目录或暂存区有文件。请先提交要导入的文件。",
            )
            .into());
        }
        git(
            &root,
            &[
                "-c",
                "user.name=My-Power-Agent",
                "-c",
                "user.email=mpa@local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--only",
                "--allow-empty",
                "-m",
                "chore: initialize empty project",
            ],
        )?;
        log(msg!(
            "Created the first empty commit  {}",
            "已创建首次空提交  {}",
            root.display()
        ));
    }
    Ok(root)
}

pub(super) fn lookup<'a>(
    projects: &'a [ProjectRecord],
    root: &Path,
) -> Result<Option<&'a ProjectRecord>> {
    let mut matches = projects.iter().filter(|p| Path::new(&p.location) == root);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(tr(
            "Multiple projects use this folder. Run mpa projects, then mpa -p NAME status.",
            "这个仓库对应多个项目。请用 mpa projects 查看项目名，再用 mpa -p 项目名 status。",
        )
        .into());
    }
    Ok(first)
}

pub(super) fn current(projects: &[ProjectRecord]) -> Result<PathBuf> {
    let dir = env::current_dir()
        .and_then(|p| p.canonicalize())
        .map_err(|e| e.to_string())?;
    for root in dir.ancestors() {
        if projects
            .iter()
            .any(|p| p.snapshot_id.is_some() && Path::new(&p.location) == root)
        {
            return Ok(root.to_owned());
        }
        if root.join(".git").exists() {
            break;
        }
    }
    repository()
}

async fn import(
    client: &AdminClient,
    path: Option<&str>,
    log: fn(String),
) -> Result<(String, bool)> {
    let projects = client.list_projects().await?;
    // Consult the registry before the legacy empty-folder initializer can
    // create a Git repository in an already imported ordinary directory.
    let target = match path {
        Some(p) => agent_channel::memory::config::expand_tilde(p)
            .canonicalize()
            .ok(),
        None => current(&projects).ok(),
    };
    if let Some(target) = target {
        if let Some(p) = lookup(&projects, &target)?.filter(|p| p.snapshot_id.is_some()) {
            return Ok((p.name.clone(), true));
        }
    }
    let root = resolve(path, log)?;
    let existing = lookup(&projects, &root)?;
    let name = if let Some(p) = existing {
        p.name.clone()
    } else {
        let name = project_name(&root, &projects);
        let p = client.import_head(&name, &root).await?;
        let head = git(Path::new(&p.hub_git_path), &["rev-parse", "HEAD"])?;
        log(msg!(
            "Imported {name}  {}\n  HEAD {head}  Uncommitted changes stay in the original folder.",
            "已导入 {name}  {}\n  HEAD {head}  未提交的内容保留在原目录",
            root.display()
        ));
        name
    };
    Ok((name, existing.is_some()))
}

pub(super) async fn open_local(
    client: &AdminClient,
    path: &str,
    log: fn(String),
) -> Result<String> {
    check_environment()?;
    check_version(client).await?;
    let (name, existing) = import(client, Some(path), log).await?;
    if !existing {
        let mut board = read_board(client, &name).await?;
        edit(client, &name, &mut board, json!({"action":"enable"})).await?;
    }
    Ok(name)
}

async fn one(client: &AdminClient, path: Option<&str>, requested: Option<&str>) -> Result<()> {
    let (name, existing) = import(client, path, |s| println!("{s}")).await?;
    configure(
        client,
        &name,
        requested,
        existing,
        path.is_some() || !existing,
    )
    .await
}

async fn configure(
    client: &AdminClient,
    name: &str,
    requested: Option<&str>,
    existing: bool,
    allow_local: bool,
) -> Result<()> {
    let mut board = read_board(client, name).await?;
    if existing && board["enabled"] != true {
        return Err(msg!(
            "On-demand tasks are disabled for existing project {name}. Check its project mode.",
            "项目 {name} 已存在且未启用工单，请核对原有项目模式。"
        ));
    }
    let team_ready = if !board["leader"].is_null()
        || board["seats"]
            .as_object()
            .is_some_and(|seats| !seats.is_empty())
    {
        println!(
            "{}",
            msg!(
                "Keeping the existing team and tasks for {name}.",
                "项目 {name} 已存在，沿用原有团队和工单。"
            )
        );
        !board["leader"].is_null()
    } else if requested == Some("--local")
        || (requested.is_none() && detected().len() != 1 && allow_local)
    {
        if board["enabled"] != true {
            edit(client, name, &mut board, json!({"action":"enable"})).await?;
        }
        println!("{}", msg!("Local queue ready for {name}. Choose an installed client, for example mpa -p {name} init codex.", "项目 {name} 本地队列已就绪，尚未组队。可运行 mpa -p {name} init codex 等命令指定客户端。"));
        false
    } else {
        println!(
            "{}",
            init(client, name, &mut board, choose(requested)?).await?
        );
        true
    };
    println!(
        "{}",
        msg!(
            "View tasks  mpa -p {name} status",
            "查看队列  mpa -p {name} status"
        )
    );
    if team_ready {
        println!(
            "{}",
            msg!(
                "Add a task  mpa -p {name} task \"Goal\"",
                "添加任务  mpa -p {name} task \"目标\""
            )
        );
    }
    Ok(())
}

async fn snapshot_import(args: &[&str]) -> Result<()> {
    let usage=tr("Usage  mpa init --snapshot-store NAME PATH [--commit FULL_HASH] [--confirm DIGEST] [--request-id ID]",
        "用法  mpa init --snapshot-store 项目名 路径 [--commit 完整哈希] [--confirm 预览摘要] [--request-id 请求ID]");
    let [name, path, flags @ ..] = args else {
        return Err(usage.into());
    };
    let location = std::path::absolute(agent_channel::memory::config::expand_tilde(path))
        .map_err(|e| e.to_string())?;
    let mut req = json!({"project":name,"action":"preview_import","location":location});
    let mut request_id = None;
    for pair in flags.chunks(2) {
        match pair {
            ["--commit", id] if req.get("commit").is_none() => req["commit"] = json!(id),
            ["--confirm", digest] if req.get("digest").is_none() => {
                req["digest"] = json!(digest);
                req["action"] = json!("import");
            }
            ["--request-id", id] if request_id.is_none() => request_id = Some(*id),
            _ => return Err(usage.into()),
        }
    }
    if let Some(digest) = req["digest"].as_str() {
        req["request_id"] = json!(request_id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("baseline-{digest}")));
    } else if request_id.is_some() {
        return Err(usage.into());
    }
    let response = options()?.connect_client().await?.snapshots(req).await?;
    agent_channel::cli_common::print_json(&response)?;
    if let Some(digest) = response["digest"].as_str() {
        eprintln!(
            "{}",
            msg!(
                "Check the paths and exclusions, then repeat with --confirm {digest}",
                "请核对纳入和排除路径，确认后在原命令末尾加 --confirm {digest}"
            )
        );
    }
    Ok(())
}

pub(super) async fn initialize(args: &[&str], named: Option<&str>) -> Result<()> {
    if let (None, ["--snapshot-store", rest @ ..]) = (named, args) {
        return snapshot_import(rest).await;
    }
    let (requested, paths) = match args {
        [tool @ ("--local" | "codex" | "dsh" | "agy" | "pi"), rest @ ..] => (Some(*tool), rest),
        _ => (None, args),
    };
    initialize_paths(paths, named, requested).await
}

pub(super) async fn initialize_paths(
    paths: &[&str],
    named: Option<&str>,
    requested: Option<&str>,
) -> Result<()> {
    if paths
        .iter()
        .any(|s| s.trim().is_empty() || s.starts_with('-'))
        || (named.is_some() && !paths.is_empty())
    {
        return Err(tr(
            "Usage  mpa init [codex|dsh|agy|pi|--local] [PATH ...]",
            "用法  mpa init [codex|dsh|agy|pi|--local] [路径 ...]",
        )
        .into());
    }
    if requested.is_some() && requested != Some("--local") {
        choose(requested)?;
    }
    if named.is_none() {
        check_environment()?;
    }
    let client = options()?.connect_client().await?;
    if let Some(name) = named {
        return configure(&client, name, requested, true, false).await;
    }
    check_version(&client).await?;
    if paths.is_empty() {
        return one(&client, None, requested).await;
    }
    let mut errors = Vec::new();
    for path in paths {
        if let Err(e) = one(&client, Some(path), requested).await {
            errors.push(format!("{path}  {e}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

async fn check_version(client: &AdminClient) -> Result<()> {
    if !client.health().await?.head_only_import {
        return Err(tr(
            "Restart the outdated agent-channel service before importing.",
            "守护进程仍为旧版本，请先重启 agent-channel 服务再导入。",
        )
        .into());
    }
    Ok(())
}
