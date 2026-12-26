#[cfg(all(unix, not(feature = "local")))]
use std::time::Duration;
use std::{env, io};

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
#[cfg(all(unix, not(feature = "local")))]
use shiyi::{backend::serve_relay, config::load_client_config};
use shiyi::{config::ClientConfigOverrides, hook::run_hook, mcp_stdio::serve_stdio_io};
use shiyi_proto::{ORGANIZE_SKILL, VERSION};

#[derive(Parser)]
#[command(
    name = "shiyi",
    about = "Shiyi agent memory client (lifecycle hooks and stdio MCP bridge)"
)]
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
    /// Run a stdio MCP server backed by Shiyi
    Mcp,
    /// Print the built-in memory organization skill (SKILL.md)
    Skill,
    #[cfg(all(unix, not(feature = "local")))]
    #[command(hide = true)]
    Relay,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mode = if cfg!(feature = "local") {
        "local"
    } else {
        "remote"
    };
    let ver: &'static str = Box::leak(format!("{VERSION} ({mode})").into_boxed_str());
    let cli = Cli::from_arg_matches(&Cli::command().version(ver).get_matches())
        .unwrap_or_else(|e| e.exit());
    match cli.cmd {
        Cmd::Skill => print!("{ORGANIZE_SKILL}"),
        Cmd::Hook { host, event } => run_hook(&host, event, &cli.overrides).await,
        Cmd::Mcp => {
            if let Err(e) = serve_stdio_io(
                cli.overrides,
                |k| env::var(k).ok(),
                io::stdin().lock(),
                io::stdout().lock(),
            )
            .await
            {
                eprintln!("shiyi mcp error: {e}");
                std::process::exit(1);
            }
        }
        #[cfg(all(unix, not(feature = "local")))]
        Cmd::Relay => {
            let _ = serve_relay(
                &load_client_config(&cli.overrides),
                Duration::from_secs(900),
            )
            .await;
        }
    }
}
