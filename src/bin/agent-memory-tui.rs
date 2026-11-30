use agent_channel::tui::{run_tui, TuiOptions};
use std::path::PathBuf;

fn print_help() {
    println!(
        "agent-memory-tui — Independent TUI for MemOS Memory & LLM API Configuration\n\
         \n\
         USAGE:\n\
           agent-memory-tui [--state-dir DIR] [--memory-dir DIR] [--endpoint http://127.0.0.1:PORT] [--token TOKEN] [--check]\n\
         \n\
         OPTIONS:\n\
           --state-dir DIR     State directory containing admin.sock / memory-config.json (default: $AGENT_CHANNEL_STATE_DIR or .agent-channel)\n\
           --memory-dir DIR    Override persistent memory data directory (default: $AGENT_MEMORY_DIR, config storage.data_dir, or ~/.local/share/my-power-agent/memory)\n\
           --endpoint URL      Connect to a remote/local Admin HTTP API (e.g. http://127.0.0.1:7788)\n\
           --token TOKEN       Bearer token for HTTP Admin API (default: $AGENT_MEMORY_ADMIN_TOKEN or <state-dir>/admin.token)\n\
           --check             Non-interactive health/config/stats check via the universal Admin API\n\
           -h, --help          Show this help message"
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    let mut args = std::env::args().skip(1);
    let mut state_dir = std::env::var_os("AGENT_CHANNEL_STATE_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".agent-channel"));
    let mut memory_dir = None;
    let mut endpoint = std::env::var("AGENT_MEMORY_ADMIN_ENDPOINT")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut token = std::env::var("AGENT_MEMORY_ADMIN_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut check_only = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state-dir" => match args.next() {
                Some(v) => state_dir = PathBuf::from(v),
                None => {
                    eprintln!("agent-memory-tui: missing --state-dir value");
                    return std::process::ExitCode::FAILURE;
                }
            },
            "--memory-dir" => match args.next() {
                Some(v) => memory_dir = Some(PathBuf::from(v)),
                None => {
                    eprintln!("agent-memory-tui: missing --memory-dir value");
                    return std::process::ExitCode::FAILURE;
                }
            },
            "--endpoint" => match args.next() {
                Some(v) => endpoint = Some(v),
                None => {
                    eprintln!("agent-memory-tui: missing --endpoint value");
                    return std::process::ExitCode::FAILURE;
                }
            },
            "--token" => match args.next() {
                Some(v) => token = Some(v),
                None => {
                    eprintln!("agent-memory-tui: missing --token value");
                    return std::process::ExitCode::FAILURE;
                }
            },
            "--check" => check_only = true,
            "-h" | "--help" => {
                print_help();
                return std::process::ExitCode::SUCCESS;
            }
            other => {
                eprintln!("agent-memory-tui: unknown option: {other}");
                return std::process::ExitCode::FAILURE;
            }
        }
    }

    match run_tui(TuiOptions {
        state_dir,
        memory_dir,
        endpoint,
        token,
        check_only,
    })
    .await
    {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("agent-memory-tui: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}
