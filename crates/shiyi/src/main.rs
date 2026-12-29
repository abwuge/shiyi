mod check;
use std::io;

use clap::{Parser, Subcommand};
#[cfg(all(unix, not(feature = "local")))]
use shiyi::backend::serve_relay;
use shiyi::config::{ClientConfigOverrides, load_client_config};
use shiyi::{hook::run_hook, mcp_stdio::serve_stdio_io};
use shiyi_proto::{ORGANIZE_SKILL, VERSION};

#[derive(Subcommand)]
enum Hooks {
    /// Check whether all four Shiyi hooks are enabled and trusted
    Check,
}

#[derive(Parser)]
#[command(about, version = format!("{VERSION} ({})", if cfg!(feature = "local") { "local" } else { "remote" }))]
struct Cli {
    #[command(flatten)]
    overrides: ClientConfigOverrides,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Handle an agent lifecycle hook event over stdin/stdout JSON
    Hook {
        #[arg(long, default_value = "antigravity")]
        host: String,
        event: Option<String>,
    },
    /// Inspect Codex hooks
    #[command(subcommand)]
    Hooks(Hooks),
    /// Run a stdio MCP server backed by Shiyi
    Mcp,
    /// Print the built-in memory organization skill (SKILL.md)
    Skill,
    #[cfg(all(unix, not(feature = "local")))]
    #[command(hide = true)]
    Relay,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    let cli = Cli::parse();
    let config = || load_client_config(&cli.overrides);
    match cli.cmd {
        Cmd::Hooks(Hooks::Check) => check::run().await,
        Cmd::Skill => print!("{ORGANIZE_SKILL}"),
        Cmd::Hook { host, event } => run_hook(&host, event, &cli.overrides).await,
        Cmd::Mcp => serve_stdio_io(&config(), io::stdin().lock(), io::stdout().lock()).await?,
        #[cfg(all(unix, not(feature = "local")))]
        Cmd::Relay => serve_relay(&config(), std::time::Duration::from_secs(900)).await?,
    }
    Ok(())
}
