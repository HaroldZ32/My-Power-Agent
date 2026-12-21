use agent_channel::cli_common::{
    parse_global_args, print_json, require_flag, split_eq_flag, GlobalCliOptions,
};
use agent_channel::control_plane::HireAgentRequest;
use agent_channel::orchestrator::HarnessKind;
use serde_json::json;
use std::io::{self, BufRead, Write};

fn print_help() {
    println!(
        "mpa_agent — Control-Plane Agent Lifecycle CLI\n\
         \n\
         USAGE:\n\
           mpa_agent [GLOBAL_OPTIONS] <SUBCOMMAND> [SUBCOMMAND_OPTIONS]\n\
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
           spawn --name NAME --id XXX\n\
           hire --harness codex|dsh|agy|pi --id XXX --project YYY [--leader] [--role ROLE] [--model MODEL] [--sub-model SUB_MODEL]\n\
           switch --id XXX [--harness HARNESS] [--model MODEL | --clear-model] [--sub-model SUB_MODEL | --clear-sub-model]\n\
           fire --id XXX [--force]\n\
           kill --id XXX [--confirm-id XXX]\n\
           list\n\
           people [NAME|#ID]\n\
           availability [PROJECT [leader|member [HARNESS]]]\n\
           rename ID NAME\n\
           status --id XXX\n\
           restart --id XXX\n\
           logs --id XXX [--tail N]"
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    match run(&raw_args).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mpa_agent: {err}");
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
        "spawn" => cmd_spawn(&global, sub_args).await,
        "hire" => cmd_hire(&global, sub_args).await,
        "switch" => cmd_switch(&global, sub_args).await,
        "fire" => cmd_fire(&global, sub_args).await,
        "kill" => cmd_kill(&global, sub_args).await,
        "people" | "rename" | "availability" => cmd_people(&global, subcmd, sub_args).await,
        "list" => cmd_list(&global, sub_args).await,
        "status" => cmd_status(&global, sub_args).await,
        "restart" => cmd_restart(&global, sub_args).await,
        "logs" => cmd_logs(&global, sub_args).await,
        other => Err(format!("unknown subcommand '{other}' (run --help)")),
    }
}

fn next_val<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, String> {
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_id_only(args: &[String], cmd: &str) -> Result<String, String> {
    let mut id: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            if flag == "--id" {
                id = Some(val.to_owned());
            } else {
                return Err(format!("unknown option for '{cmd}': {arg}"));
            }
        } else if arg == "--id" {
            id = Some(next_val(args, &mut i, "--id")?.to_owned());
        } else {
            return Err(format!("unknown argument for '{cmd}': {arg}"));
        }
        i += 1;
    }
    require_flag(id.as_deref(), "--id").map(str::to_owned)
}

async fn cmd_spawn(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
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
                other => return Err(format!("unknown argument for 'spawn': {other}")),
            }
        }
        i += 1;
    }
    let name = require_flag(name.as_deref(), "--name")?;
    let id = require_flag(id.as_deref(), "--id")?;
    if id == "0" {
        return Err("agent ID '0' is reserved for the human user (reserved_human_id)".into());
    }

    let client = global.connect_client().await?;
    let res = client.spawn_orchestrator_agent(id, name).await?;
    if global.json {
        return print_json(&json!({
            "ok": true,
            "agent": res.agent,
            "credentials_path": res.credentials_path,
        }));
    }
    println!(
        "Spawned agent {} ('{}'), credentials: {}",
        res.agent.id,
        res.agent.name,
        res.credentials_path.display()
    );
    Ok(())
}

async fn cmd_hire(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut harness: Option<String> = None;
    let mut id: Option<String> = None;
    let mut project: Option<String> = None;
    let mut is_leader = false;
    let mut role: Option<String> = None;
    let mut model: Option<String> = None;
    let mut sub_model: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--harness" => harness = Some(val.to_owned()),
                "--id" => id = Some(val.to_owned()),
                "--project" | "--project-name" => project = Some(val.to_owned()),
                "--role" => role = Some(val.to_owned()),
                "--model" => model = Some(val.to_owned()),
                "--sub-model" => sub_model = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--harness" => harness = Some(next_val(args, &mut i, "--harness")?.to_owned()),
                "--id" => id = Some(next_val(args, &mut i, "--id")?.to_owned()),
                "--project" | "--project-name" => {
                    project = Some(next_val(args, &mut i, "--project")?.to_owned())
                }
                "--leader" | "--is-leader" => is_leader = true,
                "--role" => role = Some(next_val(args, &mut i, "--role")?.to_owned()),
                "--model" => model = Some(next_val(args, &mut i, "--model")?.to_owned()),
                "--sub-model" => {
                    sub_model = Some(next_val(args, &mut i, "--sub-model")?.to_owned())
                }
                other => return Err(format!("unknown argument for 'hire': {other}")),
            }
        }
        i += 1;
    }

    let harness_str = require_flag(harness.as_deref(), "--harness")?;
    let harness_kind = HarnessKind::parse(harness_str)?;
    let id = require_flag(id.as_deref(), "--id")?;
    let project = require_flag(project.as_deref(), "--project")?;
    let role = role.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| {
        if is_leader {
            "leader".to_owned()
        } else {
            "peer".to_owned()
        }
    });

    let client = global.connect_client().await?;
    let res = client
        .hire_orchestrator_agent(&HireAgentRequest {
            agent_id: id.to_owned(),
            project_name: project.to_owned(),
            harness: harness_kind,
            is_leader,
            role,
            model,
            sub_model,
        })
        .await?;
    if global.json {
        return print_json(&json!({
            "ok": true,
            "agent": res.agent,
            "session_nonce": res.session_nonce,
            "workspace_path": res.workspace_path,
            "branch_name": res.branch_name,
            "memory_context": res.memory_context,
        }));
    }
    println!(
        "Hired agent {} into project '{}' (harness={}, branch={}, workspace={})",
        res.agent.id,
        project,
        harness_kind.as_str(),
        res.branch_name,
        res.workspace_path.display()
    );
    Ok(())
}

async fn cmd_switch(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut id: Option<String> = None;
    let mut harness: Option<HarnessKind> = None;
    let mut model: Option<Option<String>> = None;
    let mut sub_model: Option<Option<String>> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--id" => id = Some(val.to_owned()),
                "--harness" => harness = Some(HarnessKind::parse(val)?),
                "--model" => {
                    model = Some(if val.trim().is_empty() {
                        None
                    } else {
                        Some(val.to_owned())
                    });
                }
                "--sub-model" => {
                    sub_model = Some(if val.trim().is_empty() {
                        None
                    } else {
                        Some(val.to_owned())
                    });
                }
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--id" => id = Some(next_val(args, &mut i, "--id")?.to_owned()),
                "--harness" => {
                    let h = next_val(args, &mut i, "--harness")?;
                    harness = Some(HarnessKind::parse(h)?);
                }
                "--model" => {
                    let v = next_val(args, &mut i, "--model")?;
                    model = Some(if v.trim().is_empty() {
                        None
                    } else {
                        Some(v.to_owned())
                    });
                }
                "--sub-model" => {
                    let v = next_val(args, &mut i, "--sub-model")?;
                    sub_model = Some(if v.trim().is_empty() {
                        None
                    } else {
                        Some(v.to_owned())
                    });
                }
                "--clear-model" => model = Some(None),
                "--clear-sub-model" => sub_model = Some(None),
                other => return Err(format!("unknown argument for 'switch': {other}")),
            }
        }
        i += 1;
    }

    let id = require_flag(id.as_deref(), "--id")?;
    if harness.is_none() && model.is_none() && sub_model.is_none() {
        return Err("specify at least one of --harness, --model, --sub-model, --clear-model, --clear-sub-model".into());
    }

    let client = global.connect_client().await?;
    let agent = client
        .switch_orchestrator_agent(id, harness, model, sub_model)
        .await?;
    if global.json {
        return print_json(&json!({ "ok": true, "agent": agent }));
    }
    println!(
        "Switched agent {} (harness={}, model={}, sub_model={})",
        agent.id,
        agent.harness.as_deref().unwrap_or("-"),
        agent.model.as_deref().unwrap_or("-"),
        agent.sub_model.as_deref().unwrap_or("-")
    );
    Ok(())
}

async fn cmd_fire(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut id: Option<String> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            if flag == "--id" {
                id = Some(val.to_owned());
            } else {
                return Err(format!("unknown option: {arg}"));
            }
        } else {
            match arg.as_str() {
                "--id" => id = Some(next_val(args, &mut i, "--id")?.to_owned()),
                "--force" => force = true,
                other => return Err(format!("unknown argument for 'fire': {other}")),
            }
        }
        i += 1;
    }
    let id = require_flag(id.as_deref(), "--id")?;
    let client = global.connect_client().await?;
    let res = client.fire_orchestrator_agent(id, force).await?;
    if global.json {
        return print_json(&json!({
            "ok": true,
            "fired": res.fired,
            "agent": res.agent,
            "project_name": res.project_name,
            "fire_summary": res.fire_summary,
        }));
    }
    println!(
        "Fired agent {} from project '{}' (memories preserved)",
        res.agent.id, res.project_name
    );
    Ok(())
}

async fn cmd_kill(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut id: Option<String> = None;
    let mut confirm_id: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--id" => id = Some(val.to_owned()),
                "--confirm-id" => confirm_id = Some(val.to_owned()),
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--id" => id = Some(next_val(args, &mut i, "--id")?.to_owned()),
                "--confirm-id" => {
                    confirm_id = Some(next_val(args, &mut i, "--confirm-id")?.to_owned())
                }
                other => return Err(format!("unknown argument for 'kill': {other}")),
            }
        }
        i += 1;
    }
    let id = require_flag(id.as_deref(), "--id")?;
    if id == "0" {
        return Err("agent ID '0' is reserved for the human user (reserved_human_id)".into());
    }

    let client = global.connect_client().await?;
    let effective_confirm = match confirm_id {
        Some(cid) => cid,
        None => {
            let status = client.get_orchestrator_agent_status(id).await?;
            if let Some(proj) = status.agent.project_name {
                return Err(format!(
                    "agent_still_hired:{proj} (fire agent {id} before killing)"
                ));
            }
            let stdin = io::stdin();
            let mut locked = stdin.lock();

            for attempt in 1..=2 {
                eprint!(
                    "Confirm permanent deletion of agent '{id}' and all MemOS data ({attempt}/2) — enter agent ID: "
                );
                let _ = io::stderr().flush();
                let mut line = String::new();
                let n = locked
                    .read_line(&mut line)
                    .map_err(|e| format!("failed to read confirmation from stdin: {e}"))?;
                if n == 0 {
                    return Err(
                        "confirmation aborted (EOF on stdin; pass --confirm-id in non-interactive mode)"
                            .into(),
                    );
                }
                if line.trim() != id {
                    return Err("confirm_id_mismatch: entered ID does not match".into());
                }
            }
            id.to_owned()
        }
    };

    let res = client
        .kill_orchestrator_agent(id, &effective_confirm)
        .await?;
    if global.json {
        return print_json(&res);
    }
    println!("Killed agent '{id}' and purged MemOS memory");
    Ok(())
}

async fn cmd_people(global: &GlobalCliOptions, cmd: &str, args: &[String]) -> Result<(), String> {
    let client = global.connect_client().await?;
    if cmd == "rename" {
        let [id, name] = args else {
            return Err("Usage: mpa_agent rename ID NAME".into());
        };
        let preview = client
            .people(json!({"action":"preview_rename","id":id,"display_name":name}))
            .await?;
        if global.json {
            return print_json(&preview);
        }
        let mut apply = preview["apply"].clone();
        print!(
            "{} #{} → {}  [y/N] ",
            preview["current"]["display_name"], id, apply["display_name"]
        );
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut confirm = String::new();
        io::stdin()
            .read_line(&mut confirm)
            .map_err(|e| e.to_string())?;
        if !confirm.trim().eq_ignore_ascii_case("y") {
            return Ok(());
        }
        apply["request_id"] = agent_channel::store::mint_random_hex(16)
            .map_err(|e| e.to_string())?
            .into();
        let reply = client.people(apply).await?;
        println!("{} #{}", reply["person"]["display_name"], id);
        return Ok(());
    }
    let req = if cmd == "availability" {
        if args.len() > 3 {
            return Err("Usage: mpa_agent availability [PROJECT [leader|member [HARNESS]]]".into());
        }
        let mut req = json!({"action":"availability"});
        for (key, value) in ["project", "role", "harness"].into_iter().zip(args) {
            req[key] = json!(value);
        }
        req
    } else if args.is_empty() {
        json!({"action":"list"})
    } else {
        json!({"action":"resolve","query":args.join(" ")})
    };
    let result = client.people(req).await?;
    if global.json {
        return print_json(&result);
    }
    if cmd == "availability" {
        println!(
            "Observed {} ms · {}",
            result["observed_ms"],
            result["observation"].as_str().unwrap_or_default()
        );
    }
    for p in result["people"].as_array().ok_or("Invalid response")? {
        if cmd == "availability" {
            let field = |k: &str| p[k].as_str().unwrap_or("unknown");
            println!("{} #{} · {} · {} ({}) · active {} · queued {} · waiting {} · blocked {} · reviews {} · meetings {} · matters {} · model {}",
                field("display_name"),field("id"),field("role"),field("availability"),field("reason"),
                p["active"],p["queued"],p["waiting"],p["blocked"],p["reviews"],p["meetings"],p["matters"],field("model_state"));
            continue;
        }
        println!(
            "{} #{} · {}",
            p["display_name"].as_str().unwrap_or_default(),
            p["id"].as_str().unwrap_or_default(),
            p["role"].as_str().unwrap_or_default()
        );
    }
    if result["ambiguous"] == true {
        println!("Multiple matches. Select an ID.")
    }
    Ok(())
}

async fn cmd_list(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.first() {
        return Err(format!("unexpected argument for 'list': {arg}"));
    }
    let client = global.connect_client().await?;
    let agents = client.list_orchestrator_agents().await?;
    if global.json {
        return print_json(&json!({ "ok": true, "agents": agents }));
    }
    if agents.is_empty() {
        println!("No agents spawned.");
        return Ok(());
    }
    println!(
        "{:<6} {:<16} {:<10} {:<16} {:<8} {:<10} MODEL",
        "ID", "NAME", "STATUS", "PROJECT", "HARNESS", "ROLE"
    );
    for a in agents {
        let role = match (a.role.as_deref(), a.is_leader) {
            (Some(r), true) => format!("{r}*"),
            (Some(r), false) => r.to_owned(),
            (None, true) => "leader*".to_owned(),
            (None, false) => "-".to_owned(),
        };
        println!(
            "{:<6} {:<16} {:<10} {:<16} {:<8} {:<10} {}",
            a.id,
            if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            },
            a.lifecycle_status,
            a.project_name.as_deref().unwrap_or("-"),
            a.harness.as_deref().unwrap_or("-"),
            role,
            a.model.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

async fn cmd_status(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let id = parse_id_only(args, "status")?;
    let client = global.connect_client().await?;
    let detail = client.get_orchestrator_agent_status(&id).await?;
    if global.json {
        return print_json(&json!({
            "ok": true,
            "agent": detail.agent,
            "host_running": detail.host_running,
            "subagents": detail.subagents,
            "exec_jobs": detail.exec_jobs,
        }));
    }
    let a = &detail.agent;
    println!("Agent ID:    {}", a.id);
    println!(
        "Name:        {}",
        if a.display_name.is_empty() {
            &a.name
        } else {
            &a.display_name
        }
    );
    println!("Label:       {}", a.name);
    println!("Status:      {}", a.lifecycle_status);
    println!("Host Alive:  {}", detail.host_running);
    println!("Project:     {}", a.project_name.as_deref().unwrap_or("-"));
    println!("Leader:      {}", a.is_leader);
    println!("Role:        {}", a.role.as_deref().unwrap_or("-"));
    println!("Harness:     {}", a.harness.as_deref().unwrap_or("-"));
    println!("Model:       {}", a.model.as_deref().unwrap_or("-"));
    println!("Sub-Model:   {}", a.sub_model.as_deref().unwrap_or("-"));
    println!("Branch:      {}", a.branch_name.as_deref().unwrap_or("-"));
    println!(
        "Workspace:   {}",
        a.workspace_path.as_deref().unwrap_or("-")
    );
    println!("Subagents:   {}", detail.subagents.len());
    println!("Exec Jobs:   {}", detail.exec_jobs.len());
    Ok(())
}

async fn cmd_restart(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let id = parse_id_only(args, "restart")?;
    let client = global.connect_client().await?;
    let agent = client.restart_orchestrator_agent(&id).await?;
    if global.json {
        return print_json(&json!({ "ok": true, "agent": agent }));
    }
    println!(
        "Restarted agent {} (status={})",
        agent.id, agent.lifecycle_status
    );
    Ok(())
}

async fn cmd_logs(global: &GlobalCliOptions, args: &[String]) -> Result<(), String> {
    let mut id: Option<String> = None;
    let mut tail: usize = 200;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some((flag, val)) = split_eq_flag(arg) {
            match flag {
                "--id" => id = Some(val.to_owned()),
                "--tail" => {
                    tail = val
                        .parse()
                        .map_err(|_| format!("invalid --tail count '{val}'"))?
                }
                _ => return Err(format!("unknown option: {arg}")),
            }
        } else {
            match arg.as_str() {
                "--id" => id = Some(next_val(args, &mut i, "--id")?.to_owned()),
                "--tail" => {
                    let raw = next_val(args, &mut i, "--tail")?;
                    tail = raw
                        .parse()
                        .map_err(|_| format!("invalid --tail count '{raw}'"))?;
                }
                other => return Err(format!("unknown argument for 'logs': {other}")),
            }
        }
        i += 1;
    }
    let id = require_flag(id.as_deref(), "--id")?;
    let client = global.connect_client().await?;
    let lines = client.get_orchestrator_agent_logs(id, tail).await?;
    if global.json {
        return print_json(&json!({ "ok": true, "agent_id": id, "lines": lines }));
    }
    for line in lines {
        println!("{line}");
    }
    Ok(())
}
