#[cfg(feature = "local")]
use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use shiyi::{config::ClientConfigOverrides, hook::run_hook, mcp_stdio::serve_stdio};
use shiyi_core::ORGANIZE_SKILL;

const MODE_TAG: &str = if cfg!(feature = "local") {
    "local"
} else {
    "remote"
};

#[derive(Parser)]
#[command(name = "shiyi", about = "Shiyi (拾遗) agent memory client")]
struct Cli {
    #[cfg(not(feature = "local"))]
    #[arg(long)]
    url: Option<String>,
    #[cfg(not(feature = "local"))]
    #[arg(long)]
    token: Option<String>,
    #[cfg(feature = "local")]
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
    /// Run a stdio MCP server backed by Shiyi
    Mcp,
    /// Print the built-in memory organization skill (SKILL.md)
    Skill,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let ver: &'static str =
        Box::leak(format!("{} ({MODE_TAG})", shiyi_core::VERSION).into_boxed_str());
    let matches = Cli::command().version(ver).get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let overrides = ClientConfigOverrides {
        #[cfg(not(feature = "local"))]
        url: cli.url,
        #[cfg(not(feature = "local"))]
        token: cli.token,
        #[cfg(feature = "local")]
        db_path: cli.db,
        namespace: cli.namespace,
        #[cfg(not(feature = "local"))]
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
