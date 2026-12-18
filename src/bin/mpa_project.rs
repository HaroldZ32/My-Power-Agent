use agent_channel::cli_common::{
    parse_global_args, print_json, require_flag, split_eq_flag, GlobalCliOptions,
};
use agent_channel::store::mint_random_hex;
use serde_json::json;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn print_help() {
    println!(
        "mpa_project — Control-Plane Project Management CLI\n\
         \n\
         USAGE:\n\
           mpa_project [GLOBAL_OPTIONS] <SUBCOMMAND> [SUBCOMMAND_OPTIONS]\n\
         \n\
         GLOBAL OPTIONS:\n\
           --state-dir DIR       Daemon state directory (default: $AGENT_CHANNEL_STATE_DIR or .agent-channel)\n\
           --admin-socket PATH   Admin Unix socket path (default: <state-dir>/admin.sock)\n\
           --memory-dir DIR      Override MemOS directory when auto-launching daemon\n\
           --data-dir DIR        Override MPA managed data root when auto-launching daemon\n\
           --http, --endpoint U  Connect via HTTP Admin API instead of UDS\n\
           --token TOKEN         Bearer token for HTTP Admin API\n\
           --json                Output machine-readable JSON\n\
           --no-auto-launch      Do not auto-launch daemon if admin.sock is absent\n\
           -h, --help            Show this help message\n\
         \n\
         SUBCOMMANDS:\n\
           new --name YYY --location ZZZ [--request-id RID] [--snapshot]  (--snapshot may commit local files)\n\
           imports               List incomplete project creation requests\n\
           list\n\
           director JSON\n\
           secretary JSON\n\
           conversation JSON\n\
           snapshots JSON\n\
           work --name YYY JSON\n\
           knowledge|relation|issue --name YYY JSON\n\
           queue --name YYY\n\
           status --name YYY\n\
           set-leader --name YYY --id XXX\n\
           pause --name YYY\n\
           resume --name YYY\n\
           abort --name YYY\n\
           send --name YYY [--request-id RID] <MSG>\n\
           questions --name YYY [--status pending|answered|all]\n\
           answer --name YYY --qid ID [--grant-git-once | --grant-git-branch BRANCH] [--branch BRANCH] [--operation OP] <ANSWER>\n\
           watch --name YYY\n\
           apply --name YYY --branch BRANCH --target-ref refs/heads/NAME --request-id RID [--merge]  (review only)\n\
           apply --name YYY --in-flight\n\
           apply --name YYY --operation-id ID (--approve DIGEST | --execute | --revoke | --status)\n\
           delete --name YYY [--force]"
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    match run(&raw_args).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mpa_project: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(raw_args: &[String]) -> Result<(), String> {
    let (global, rest) = parse_global_args(raw_args)?;
    if global.help || rest.is_empty() {
        print_help();
        return Ok(());
    }
    let subcmd = rest[0].as_str();
    let sub_args = &rest[1..];
    match subcmd {
        "new" => cmd_new(&global, sub_args).await,
        "imports" if sub_args.is_empty() => {
            print_json(&global.connect_client().await?.outstanding_imports().await?)
        }
        "list" => cmd_list(&global, sub_args).await,
        "secretary" if sub_args.len() == 1 => {
            let request =
                serde_json::from_str(&sub_args[0]).map_err(|e| format!("invalid JSON: {e}"))?;
            print_json(&global.connect_client().await?.secretary(request).await?)
        }
        "snapshots" if sub_args.len() == 1 => {
            let request = serde_json::from_str(&sub_args[0]).map_err(|e| e.to_string())?;
            print_json(&global.connect_client().await?.snapshots(request).await?)
        }
        "conversation" if sub_args.len() == 1 => {
            let request: serde_json::Value =
                serde_json::from_str(&sub_args[0]).map_err(|e| e.to_string())?;
            print_json(&global.connect_client().await?.conversation(request).await?)
        }
        "director" if sub_args.len() == 1 => {
            let request =
                serde_json::from_str(&sub_args[0]).map_err(|e| format!("invalid JSON: {e}"))?;
            print_json(&global.connect_client().await?.director(request).await?)
        }
        "work" | "knowledge" | "relation" | "issue"
            if sub_args.len() == 3 && sub_args[0] == "--name" =>
        {
            let mut request: serde_json::Value =
                serde_json::from_str(&sub_args[2]).map_err(|e| format!("invalid JSON: {e}"))?;
            if subcmd != "work" {
                let action = request["action"].as_str().ok_or("action required")?;
                request["action"] = json!(format!("{subcmd}.{action}"));
            }
            print_json(
                &global
                    .connect_client()
                    .await?
                    .work(&sub_args[1], request)
                    .await?,
            )
        }
        "queue" => cmd_queue(&global, sub_args).await,
        "status" => cmd_status(&global, sub_args).await,
        "set-leader" => cmd_set_leader(&global, sub_args).await,
        "pause" => cmd_lifecycle(&global, sub_args, "pause").await,
        "resume" => cmd_lifecycle(&global, sub_args, "resume").await,
        "abort" => cmd_lifecycle(&global, sub_args, "abort").await,
        "send" => cmd_send(&global, sub_args).await,
        "questions" => cmd_questions(&global, sub_args).await,
        "answer" => cmd_answer(&global, sub_args).await,
        "watch" => cmd_watch(&global, sub_args).await,
        "apply" => cmd_apply(&global, sub_args).await,
        "delete" => cmd_delete(&global, sub_args).await,
        other => Err(format!("unknown subcommand '{other}' (run --help)")),
    }
}

fn next_val<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, String> {
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn resolve_project_location(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("project location cannot be empty".into());
    }
    let raw_path = Path::new(raw);
    let abs_path = if raw_path.is_relative() {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(raw_path)
    } else {
        raw_path.to_path_buf()
    };
    match std::fs::canonicalize(&abs_path) {
        Ok(canon) => Ok(canon),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let (Some(parent), Some(Component::Normal(file_name))) =
                (abs_path.parent(), abs_path.components().next_back())
            {
                if let Ok(canon_parent) = std::fs::canonicalize(parent) {
                    return Ok(canon_parent.join(file_name));
                }
            }
            let normalized = normalize_lexical(&abs_path);
            Err(format!(
                "project location '{}' does not exist: {err}",
                normalized.display()
            ))
        }
        Err(err) => {
            let normalized = normalize_lexical(&abs_path);
            Err(format!(
                "failed to resolve project location '{}': {err}",
                normalized.display()
            ))
        }
    }
}

async fn cmd_new(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut name: Option<String> = None;
    let mut location: Option<String> = None;
    let mut request_id: Option<String> = None;
    let mut snapshot = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--name" => name = Some(val.to_owned()),
                "--location" => location = Some(val.to_owned()),
                "--request-id" if request_id.is_none() => request_id = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--name" => name = Some(next_val(args, &mut i, "--name")?.to_owned()),
                "--location" => location = Some(next_val(args, &mut i, "--location")?.to_owned()),
                "--request-id" if request_id.is_none() => {
                    request_id = Some(next_val(args, &mut i, "--request-id")?.to_owned())
                }
                "--snapshot" => snapshot = true,
                other => return Err(format!("unknown argument for 'new': {other}")),
            }
        }
        i += 1;
    }
    let name = require_flag(name.as_deref(), "--name")?;
    let location = require_flag(location.as_deref(), "--location")?;
    let resolved_location = resolve_project_location(location)?;
    if snapshot {
        eprintln!(
            "Warning: --snapshot may stage and commit local changes in {}",
            resolved_location.display()
        );
    }

    let client = global.connect_client().await?;
    if let Some(request_id) = request_id {
        let location = resolved_location
            .to_str()
            .ok_or("invalid_project_source")?
            .to_owned();
        let result = client
            .import_project(&agent_channel::store::ImportRequest {
                name: name.to_owned(),
                location,
                snapshot,
                request_id,
            })
            .await?;
        return print_json(&result);
    }
    let project = client
        .create_project(name, &resolved_location, snapshot)
        .await?;
    if global.json {
        return print_json(&json!({ "ok": true, "project": project }));
    }
    println!(
        "Project '{}' created at {} (hub: {}, status: {})",
        project.name, project.location, project.hub_git_path, project.status
    );
    Ok(())
}

async fn cmd_list(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.first() {
        return Err(format!("unexpected argument for 'list': {arg}"));
    }
    let client = global.connect_client().await?;
    let projects = client.list_projects().await?;
    if global.json {
        return print_json(&json!({ "ok": true, "projects": projects }));
    }
    if projects.is_empty() {
        println!("No projects registered.");
        return Ok(());
    }
    println!(
        "{:<20} {:<10} {:<8} {:<8} {:<8} LOCATION",
        "NAME", "STATUS", "LEADER", "MEMBERS", "PENDING_Q"
    );
    for p in projects {
        println!(
            "{:<20} {:<10} {:<8} {:<8} {:<8} {}",
            p.name,
            p.status,
            p.leader_id.as_deref().unwrap_or("-"),
            p.members.len(),
            p.pending_questions,
            p.location
        );
    }
    Ok(())
}

fn parse_name_only(args: &[String], cmd: &str) -> Result<String, String> {
    let mut name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            if flag == "--name" {
                name = Some(val.to_owned());
            } else {
                return Err(format!("unknown option for '{cmd}': {arg}"));
            }
        } else if arg == "--name" {
            name = Some(next_val(args, &mut i, "--name")?.to_owned());
        } else {
            return Err(format!("unknown argument for '{cmd}': {arg}"));
        }
        i += 1;
    }
    require_flag(name.as_deref(), "--name").map(str::to_owned)
}

async fn cmd_queue(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let name = parse_name_only(args, "queue")?;
    let queue = global.connect_client().await?.work_queue(&name).await?;
    if global.json {
        return print_json(&json!({"ok":true,"queue":queue}));
    }
    println!(
        "{} · PLAN r{} · {} work orders",
        queue.project_name,
        queue.revision,
        queue.orders.len()
    );
    if let Some(items) = queue.workflow["orders"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        println!(
            "Workflow v{} · {} orders",
            queue.workflow["version"],
            items.len()
        );
        for item in items {
            println!(
                "{} [{}] Agent {} · {}  {}",
                item["id"].as_str().unwrap_or_default(),
                item["state"].as_str().unwrap_or_default(),
                item["owner"].as_str().unwrap_or_default(),
                item["outcome"],
                item["blockers"]
            );
        }
    }
    for order in queue.orders {
        println!(
            "{}. {} [{}] {} · Agent {} · {}",
            order.position,
            order.work_order_id,
            order.status.as_str(),
            order.task_id,
            order.owner,
            order.outcome
        );
        if !order.blockers.is_empty() {
            println!("   Blocked by: {}", order.blockers.join(", "));
        }
        if !order.pending_dependencies.is_empty() {
            println!(
                "   Awaiting acceptance: {}",
                order.pending_dependencies.join(", ")
            );
        }
        if let Some(sender) = order.assigned_by {
            println!("   Assigned by: Agent {sender}");
        }
        if let Some(evidence) = order.evidence {
            println!("   Evidence: {evidence}");
        }
    }
    Ok(())
}

async fn cmd_status(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let name = parse_name_only(args, "status")?;
    let client = global.connect_client().await?;
    let detail = client.get_project_detail(&name).await?;
    if global.json {
        return print_json(&json!({
            "ok": true,
            "project": detail.project,
            "subagents": detail.subagents,
            "exec_jobs": detail.exec_jobs,
            "git_grants": detail.git_grants,
        }));
    }
    let p = &detail.project;
    println!("Project: {}", p.name);
    println!("Status:  {}", p.status);
    println!("Leader:  {}", p.leader_id.as_deref().unwrap_or("-"));
    println!("Origin:  {}", p.location);
    if let Some(id) = &p.snapshot_id {
        println!("Snapshot: {id}");
    } else {
        println!("Hub Git: {}", p.hub_git_path);
    }
    println!("Pending Questions: {}", p.pending_questions);
    println!(
        "Active Subagents: {} | Active Exec Jobs: {} | Git Grants: {}",
        detail
            .subagents
            .iter()
            .filter(|s| matches!(s.status.as_str(), "queued" | "running"))
            .count(),
        detail
            .exec_jobs
            .iter()
            .filter(|j| j.status == "running")
            .count(),
        detail.git_grants.len()
    );
    if p.members.is_empty() {
        println!("Members: (none)");
    } else {
        println!(
            "\n{:<6} {:<16} {:<10} {:<8} {:<10} {:<18} WORKSPACE",
            "ID", "NAME", "ROLE", "HARNESS", "STATUS", "BRANCH"
        );
        for m in &p.members {
            let role = if m.is_leader {
                format!("{}*", m.role)
            } else {
                m.role.clone()
            };
            println!(
                "{:<6} {:<16} {:<10} {:<8} {:<10} {:<18} {}",
                m.agent_id,
                m.agent_name,
                role,
                m.harness,
                m.lifecycle_status,
                m.branch_name,
                m.workspace_path
            );
        }
    }
    Ok(())
}

async fn cmd_set_leader(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut name: Option<String> = None;
    let mut id: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--name" => name = Some(val.to_owned()),
                "--id" => id = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--name" => name = Some(next_val(args, &mut i, "--name")?.to_owned()),
                "--id" => id = Some(next_val(args, &mut i, "--id")?.to_owned()),
                other => return Err(format!("unknown argument for 'set-leader': {other}")),
            }
        }
        i += 1;
    }
    let name = require_flag(name.as_deref(), "--name")?;
    let id = require_flag(id.as_deref(), "--id")?;

    let client = global.connect_client().await?;
    let project = client.set_project_leader(name, id).await?;
    if global.json {
        return print_json(&json!({ "ok": true, "project": project }));
    }
    println!(
        "Project '{}' leader set to {}",
        project.name,
        project.leader_id.as_deref().unwrap_or("-")
    );
    Ok(())
}

async fn cmd_lifecycle(
    global: &GlobalCliOptions,
    args: &[String],
    action: &str,
) -> Result<(), String> {
    let name = parse_name_only(args, action)?;
    let client = global.connect_client().await?;
    let project = match action {
        "pause" => client.pause_project(&name).await?,
        "resume" => client.resume_project(&name).await?,
        "abort" => client.abort_project(&name).await?,
        _ => unreachable!(),
    };
    if global.json {
        return print_json(&json!({ "ok": true, "project": project }));
    }
    println!(
        "Project '{}' status is now '{}'",
        project.name, project.status
    );
    Ok(())
}

async fn cmd_send(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut name: Option<String> = None;
    let mut request_id: Option<String> = None;
    let mut message_flag: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut literal_only = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if literal_only {
            positional.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            literal_only = true;
            i += 1;
            continue;
        }
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--name" => name = Some(val.to_owned()),
                "--request-id" => request_id = Some(val.to_owned()),
                "--message" => message_flag = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--name" => name = Some(next_val(args, &mut i, "--name")?.to_owned()),
                "--request-id" => {
                    request_id = Some(next_val(args, &mut i, "--request-id")?.to_owned())
                }
                "--message" => message_flag = Some(next_val(args, &mut i, "--message")?.to_owned()),
                other if other.starts_with('-') => {
                    return Err(format!("unknown option for 'send': {other}"));
                }
                other => positional.push(other.to_owned()),
            }
        }
        i += 1;
    }
    let name = require_flag(name.as_deref(), "--name")?;
    let text = match (message_flag, positional.is_empty()) {
        (Some(m), true) => m,
        (None, false) => positional.join(" "),
        (Some(_), false) => {
            return Err("provide message either via --message or positional args".into())
        }
        (None, true) => return Err("missing message text".into()),
    };
    if text.trim().is_empty() {
        return Err("message text cannot be empty".into());
    }
    let req_id = match request_id {
        Some(r) => r,
        None => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let suffix = mint_random_hex(4).map_err(|e| e.to_string())?;
            format!("cli-{now}-{suffix}")
        }
    };

    let client = global.connect_client().await?;
    let res = client
        .send_project_message(name, Some(&req_id), json!({ "text": text }))
        .await?;
    if global.json {
        return print_json(&res);
    }
    println!(
        "Delivered message (submission_id={}, recipient={}) to project '{}'",
        res["submission_id"],
        res["recipient"].as_str().unwrap_or("-"),
        name
    );
    Ok(())
}

async fn cmd_questions(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut name: Option<String> = None;
    let mut status: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--name" => name = Some(val.to_owned()),
                "--status" => status = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--name" => name = Some(next_val(args, &mut i, "--name")?.to_owned()),
                "--status" => status = Some(next_val(args, &mut i, "--status")?.to_owned()),
                other => return Err(format!("unknown argument for 'questions': {other}")),
            }
        }
        i += 1;
    }
    let name = require_flag(name.as_deref(), "--name")?;
    let client = global.connect_client().await?;
    let questions = client
        .list_project_questions(name, status.as_deref())
        .await?;
    if global.json {
        return print_json(&json!({ "ok": true, "project_name": name, "questions": questions }));
    }
    if questions.is_empty() {
        println!("No questions for project '{name}'.");
        return Ok(());
    }
    for q in questions {
        println!(
            "[{}] {} (by={}, status={}): {}",
            q.id, q.kind, q.asked_by, q.status, q.prompt
        );
        if let Some(ans) = q.answer_text {
            println!("  answer: {ans}");
        }
    }
    Ok(())
}

async fn cmd_answer(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut name: Option<String> = None;
    let mut qid: Option<String> = None;
    let mut grant_git_once = false;
    let mut grant_git_branch: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut operation = "merge_to_origin".to_owned();
    let mut answer_flag: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut literal_only = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if literal_only {
            positional.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            literal_only = true;
            i += 1;
            continue;
        }
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--name" => name = Some(val.to_owned()),
                "--qid" => qid = Some(val.to_owned()),
                "--grant-git-branch" => grant_git_branch = Some(val.to_owned()),
                "--branch" => branch = Some(val.to_owned()),
                "--operation" => operation = val.to_owned(),
                "--answer" => answer_flag = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--name" => name = Some(next_val(args, &mut i, "--name")?.to_owned()),
                "--qid" => qid = Some(next_val(args, &mut i, "--qid")?.to_owned()),
                // Strictly boolean so `--grant-git-once "Approved"` never swallows <ANSWER>.
                "--grant-git-once" => grant_git_once = true,
                "--grant-git-branch" => {
                    grant_git_branch =
                        Some(next_val(args, &mut i, "--grant-git-branch")?.to_owned())
                }
                "--branch" => branch = Some(next_val(args, &mut i, "--branch")?.to_owned()),
                "--operation" => operation = next_val(args, &mut i, "--operation")?.to_owned(),
                "--answer" => answer_flag = Some(next_val(args, &mut i, "--answer")?.to_owned()),
                other if other.starts_with('-') => {
                    return Err(format!("unknown option for 'answer': {other}"));
                }
                other => positional.push(other.to_owned()),
            }
        }
        i += 1;
    }

    let name = require_flag(name.as_deref(), "--name")?;
    let qid = require_flag(qid.as_deref(), "--qid")?;
    if grant_git_once && grant_git_branch.is_some() {
        return Err("cannot specify both --grant-git-once and --grant-git-branch".into());
    }
    let answer_text = match (answer_flag, positional.is_empty()) {
        (Some(a), true) => a,
        (None, false) => positional.join(" "),
        (Some(_), false) => {
            return Err("provide answer either via --answer or positional args".into());
        }
        (None, true) => return Err("missing answer text".into()),
    };
    if answer_text.trim().is_empty() {
        return Err("answer text cannot be empty".into());
    }

    let once_spec = if grant_git_once {
        Some((operation.clone(), branch))
    } else {
        None
    };
    let branch_spec = grant_git_branch.map(|b| (operation, b));

    let client = global.connect_client().await?;
    let res = client
        .answer_project_question(name, qid, &answer_text, once_spec, branch_spec)
        .await?;
    if global.json {
        return print_json(&res);
    }
    println!(
        "Answered question '{}' (delivered_to={})",
        qid,
        res["delivered_to"].as_str().unwrap_or("-")
    );
    Ok(())
}

async fn cmd_watch(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let name = parse_name_only(args, "watch")?;
    let client = global.connect_client().await?;
    let mut stream = client.subscribe_project_events(&name).await?;

    use tokio::signal::unix::{signal, SignalKind};
    let mut sigterm = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let mut sigint = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;

    loop {
        tokio::select! {
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
            ev = stream.next_event() => match ev? {
                Some(ev) => {
                    if global.json {
                        let line = serde_json::to_string(&ev).map_err(|e| e.to_string())?;
                        println!("{line}");
                    } else {
                        println!(
                            "[{}] {} agent={} {}",
                            ev.timestamp_ms,
                            ev.kind,
                            ev.agent_id.as_deref().unwrap_or("-"),
                            ev.payload
                        );
                    }
                    let _ = io::stdout().flush();
                }
                None => break,
            }
        }
    }
    Ok(())
}

fn parse_apply(args: &[String]) -> Result<(&str, agent_channel::control_plane::GitAction), String> {
    use agent_channel::control_plane::GitAction;
    use agent_channel::orchestrator::git::delivery::Operation;
    let mut flags = std::collections::BTreeMap::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_eq_flag(arg).map_or((arg.as_str(), None), |(f, v)| (f, Some(v)));
        let val = match flag {
            "--in-flight" | "--execute" | "--revoke" | "--status" | "--merge"
                if inline.is_none() =>
            {
                ""
            }
            "--name" | "--branch" | "--target-ref" | "--request-id" | "--operation-id"
            | "--approve" => {
                let val = match inline {
                    Some(v) => v,
                    None => next_val(args, &mut i, flag)?,
                };
                require_flag(Some(val), flag)?
            }
            _ => return Err(format!("unknown argument for 'apply': {arg}")),
        };
        if flags.insert(flag, val).is_some() {
            return Err(format!("duplicate option {flag}"));
        }
        i += 1;
    }
    let name = require_flag(flags.remove("--name"), "--name")?;
    let action = if flags.remove("--in-flight").is_some() {
        GitAction::InFlight
    } else if let Some(id) = flags.remove("--operation-id") {
        let operation_id = id.to_owned();
        if let Some(digest) = flags.remove("--approve") {
            GitAction::Approve {
                operation_id,
                digest: digest.into(),
            }
        } else if flags.remove("--execute").is_some() {
            GitAction::Execute { operation_id }
        } else if flags.remove("--revoke").is_some() {
            GitAction::Revoke { operation_id }
        } else if flags.remove("--status").is_some() {
            GitAction::Status { operation_id }
        } else {
            return Err("choose --approve DIGEST, --execute, --revoke or --status".into());
        }
    } else {
        let branch = require_flag(flags.remove("--branch"), "--branch")?;
        agent_channel::orchestrator::validate_git_branch_name(branch)?;
        let target_ref = flags
            .remove("--target-ref")
            .ok_or(agent_channel::orchestrator::GIT_APPLY_GUIDANCE)?;
        let request_id = require_flag(flags.remove("--request-id"), "--request-id")?;
        let operation = if flags.remove("--merge").is_some() {
            Operation::Merge
        } else {
            Operation::CreateBranch
        };
        GitAction::Prepare {
            branch: branch.into(),
            target_ref: target_ref.into(),
            request_id: request_id.into(),
            operation,
        }
    };
    if let Some(flag) = flags.keys().next() {
        return Err(format!("incompatible option {flag}"));
    }
    Ok((name, action))
}

async fn cmd_apply(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let (name, action) = parse_apply(args)?;
    let res = global
        .connect_client()
        .await?
        .git_operation(name, &action)
        .await?;
    print_json(&res)?;
    if matches!(
        action,
        agent_channel::control_plane::GitAction::Execute { .. }
    ) && res["state"] != "applied"
    {
        return Err("git_delivery_incomplete. Review the receipt with --status before taking further action.".into());
    }
    Ok(())
}

async fn cmd_delete(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut name: Option<String> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            if flag == "--name" {
                name = Some(val.to_owned());
            } else {
                return Err(format!("unknown option: {arg}"));
            }
        } else {
            match arg.as_str() {
                "--name" => name = Some(next_val(args, &mut i, "--name")?.to_owned()),
                "--force" => force = true,
                other => return Err(format!("unknown argument for 'delete': {other}")),
            }
        }
        i += 1;
    }
    let name = require_flag(name.as_deref(), "--name")?;
    let client = global.connect_client().await?;
    let res = client.delete_project(name, force).await?;
    if global.json {
        return print_json(&res);
    }
    println!("Deleted project '{name}'");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;

    static CWD_LOCK: Mutex<()> = Mutex::new(());
    static SEQ: AtomicU32 = AtomicU32::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mpa-project-unit-{label}-{}-{nanos:x}-{seq:x}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct CwdRestore {
        prev: PathBuf,
    }

    impl Drop for CwdRestore {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.prev);
        }
    }

    #[test]
    fn normalize_lexical_collapses_dot_and_parent_segments() {
        assert_eq!(
            normalize_lexical(Path::new("/a/b/./c/../d")),
            PathBuf::from("/a/b/d")
        );
        assert_eq!(
            normalize_lexical(Path::new("/../../x/y/.")),
            PathBuf::from("/x/y")
        );
    }

    #[test]
    fn resolve_project_location_handles_relative_symlink_leaf_and_missing_parent() {
        let _guard = CWD_LOCK.lock().unwrap();
        let prev = std::env::current_dir().unwrap();
        let _restore = CwdRestore { prev };

        let tmp = TempDir::new("resolve");
        let base = fs::canonicalize(&tmp.path).unwrap();
        let repo = base.join("repo");
        let sub = base.join("sub");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&repo, base.join("repo-link")).unwrap();

        std::env::set_current_dir(&base).unwrap();

        assert_eq!(resolve_project_location(".").unwrap(), base);
        assert_eq!(resolve_project_location("./sub/../repo").unwrap(), repo);
        assert_eq!(resolve_project_location("repo-link").unwrap(), repo);

        // Non-existent leaf under existing parent resolves to canonical parent + leaf.
        assert_eq!(
            resolve_project_location("./missing-leaf").unwrap(),
            base.join("missing-leaf")
        );

        // Missing parent fails cleanly with a descriptive error.
        let err = resolve_project_location("./no-such-parent/leaf").unwrap_err();
        assert!(err.contains("does not exist"), "unexpected error: {err}");

        let empty_err = resolve_project_location("   ").unwrap_err();
        assert!(empty_err.contains("empty"), "unexpected error: {empty_err}");
    }

    #[test]
    fn resolve_project_location_preserves_symlink_semantics_across_parent_dir() {
        let _guard = CWD_LOCK.lock().unwrap();
        let prev = std::env::current_dir().unwrap();
        let _restore = CwdRestore { prev };

        let tmp = TempDir::new("resolve-sym-mid");
        let base = fs::canonicalize(&tmp.path).unwrap();
        let sub_cwd = base.join("sub_cwd");
        let nested = base.join("other_parent").join("nested");
        let bar2 = base.join("other_parent").join("bar2");
        fs::create_dir_all(&sub_cwd).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&bar2).unwrap();
        std::os::unix::fs::symlink(&nested, base.join("sym_foo")).unwrap();

        std::env::set_current_dir(&sub_cwd).unwrap();

        // Must follow sym_foo -> other_parent/nested before applying '..'
        assert_eq!(
            resolve_project_location("../sym_foo/../bar2").unwrap(),
            bar2
        );
        // Missing leaf under symlinked intermediate parent also resolves through sym_foo
        assert_eq!(
            resolve_project_location("../sym_foo/../missing_leaf").unwrap(),
            base.join("other_parent").join("missing_leaf")
        );
    }
}
