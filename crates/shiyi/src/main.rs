use std::io;

use clap::{Parser, Subcommand};
#[cfg(all(unix, feature = "remote"))]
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
    /// Update this client from GitHub Releases
    Update,
    /// Print the built-in memory organization skill (SKILL.md)
    Skill,
    #[cfg(all(unix, feature = "remote"))]
    #[command(hide = true)]
    Relay,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let config = || load_client_config(&cli.overrides);
    match cli.cmd {
        Cmd::Hooks(Hooks::Check { host }) => hook::check(host, false).await,
        Cmd::Hooks(Hooks::Trust) => hook::check(Host::Codex, true).await,
        Cmd::Update => update()?,
        Cmd::Skill => print!("{ORGANIZE_SKILL}"),
        Cmd::Hook { host, event } => hook::run_hook(host, event.as_deref(), &cli.overrides).await,
        Cmd::Mcp => serve_stdio_io(&config(), io::stdin().lock(), io::stdout().lock()).await?,
        #[cfg(all(unix, feature = "remote"))]
        Cmd::Relay => serve_relay(&config(), std::time::Duration::from_secs(900)).await?,
    }
    Ok(())
}

fn update() -> io::Result<()> {
    #[cfg(unix)]
    let (shell, script) = ("sh", include_str!("../../../scripts/install.sh"));
    #[cfg(windows)]
    let (shell, script) = ("powershell", include_str!("../../../scripts/install.ps1"));
    let mut cmd = std::process::Command::new(shell);
    #[cfg(windows)]
    cmd.args(["-NoProfile", "-NonInteractive"]);
    #[cfg(target_env = "musl")]
    cmd.env("SHIYI_LIBC", "musl");
    cmd.env("SHIYI_UPDATE_EXE", std::env::current_exe()?);
    cmd.args(["-c", script.trim_start_matches('\u{feff}')]);
    std::process::exit(cmd.status()?.code().unwrap_or(1));
}
