use std::io;

use clap::{Parser, Subcommand};
#[cfg(all(unix, not(feature = "local")))]
use shiyi::backend::serve_relay;
use shiyi::config::{ClientConfigOverrides, load_client_config};
use shiyi::hook::{self, Host};
use shiyi::mcp_stdio::serve_stdio_io;
use shiyi_proto::{ORGANIZE_SKILL, VERSION};

#[derive(Subcommand)]
enum Hooks {
    /// Check the installed hooks for this client
    Check {
        #[arg(long, value_enum, ignore_case = true, default_value = "codex")]
        host: Host,
    },
    /// Trust this binary's enabled user hooks in Codex
    Trust,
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
        #[arg(long, value_enum, ignore_case = true, default_value = "antigravity")]
        host: Host,
        event: Option<String>,
    },
    /// Inspect or trust client hooks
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
        Cmd::Hooks(Hooks::Check { host }) => hook::check(host, false).await,
        Cmd::Hooks(Hooks::Trust) => hook::check(Host::Codex, true).await,
        Cmd::Skill => print!("{ORGANIZE_SKILL}"),
        Cmd::Hook { host, event } => hook::run_hook(host, event, &cli.overrides).await,
        Cmd::Mcp => serve_stdio_io(&config(), io::stdin().lock(), io::stdout().lock()).await?,
        #[cfg(all(unix, not(feature = "local")))]
        Cmd::Relay => serve_relay(&config(), std::time::Duration::from_secs(900)).await?,
    }
    Ok(())
}
