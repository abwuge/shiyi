use std::path::PathBuf;

use clap::{Parser, Subcommand};
use shiyi::{config::ClientConfigOverrides, hook::run_hook, mcp_stdio::serve_stdio};
use shiyi_core::audit::ORGANIZE_SKILL;

#[derive(Parser)]
#[command(name = "shiyi", version = shiyi_core::VERSION, about = "Shiyi (拾遗) agent memory client")]
struct Cli {
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    token: Option<String>,
    #[arg(long)]
    db: Option<PathBuf>,
    #[arg(long)]
    namespace: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Handle an agent lifecycle hook event over stdin/stdout JSON
    Hook {
        #[arg(long, default_value = "antigravity")]
        host: String,
        #[arg(long, default_value_t = false)]
        codex: bool,
        event: Option<String>,
    },
    /// Run a stdio MCP bridge backed by ~/.config/shiyi/client.json, .env, or local SQLite
    Mcp,
    /// Print the built-in memory organization skill (SKILL.md)
    Skill,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    let overrides = ClientConfigOverrides {
        url: cli.url,
        token: cli.token,
        db_path: cli.db,
        namespace: cli.namespace,
        timeout_ms: None,
    };
    match cli.cmd {
        Cmd::Skill => print!("{ORGANIZE_SKILL}"),
        Cmd::Hook { host, codex, event } => run_hook(&host, codex, event, &overrides).await,
        Cmd::Mcp => {
            if let Err(e) = serve_stdio(overrides).await {
                eprintln!("shiyi mcp error: {e}");
                std::process::exit(1);
            }
        }
    }
}
