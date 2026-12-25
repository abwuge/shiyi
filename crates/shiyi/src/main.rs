use std::{path::PathBuf, sync::Arc};

use clap::{Parser, Subcommand};
use serde::Serialize;
use shiyi::{
    client::{RemoteConfig, ShiyiClient},
    config::{ClientConfigOverrides, load_client_config},
    hook::run_hook,
    mcp_stdio::serve_stdio,
};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, ClaimStatus, Conditions,
    DirectiveLevel, EventKind, EvidenceInput, MemoryEngine, ProposalInput, ProposalOp,
    ResolveContext, ResolveEvent, Scope, SourceKind, audit::ORGANIZE_SKILL,
};

#[derive(Parser)]
#[command(name = "shiyi", version = shiyi_core::VERSION, about = "Shiyi (拾遗) agent memory CLI")]
struct Cli {
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    token: Option<String>,
    #[arg(long)]
    db: Option<PathBuf>,
    #[arg(long)]
    namespace: Option<String>,
    #[arg(long, env = "SHIYI_PROJECT")]
    project: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Propose {
        #[arg(long)]
        title: String,
        #[arg(long)]
        cue: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long)]
        key: Option<String>,
        #[arg(long, default_value = "rule")]
        kind: String,
        #[arg(long, default_value = "user_explicit")]
        source: String,
        #[arg(long, default_value = "normal")]
        directive: String,
        #[arg(long, default_value_t = false)]
        boot: bool,
        #[arg(long)]
        tool: Option<String>,
        #[arg(long)]
        keyword: Option<String>,
        #[arg(long, default_value = "cli")]
        reason: String,
    },
    Resolve {
        #[arg(long, default_value = "user_message")]
        event: String,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        tool: Option<String>,
        #[arg(long, default_value = "cli-session")]
        session: String,
    },
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    Get {
        id_or_key: String,
    },
    Explain {
        query: String,
        #[arg(long)]
        event_id: Option<String>,
    },
    UndoBatch {
        batch_id: String,
        #[arg(long, default_value = "cli undo")]
        reason: String,
    },
    Lifecycle {
        claim_id: String,
        #[arg(value_parser = ["archive", "revoke", "purge"])]
        action: String,
        #[arg(long, default_value = "cli")]
        reason: String,
    },
    Maintain {
        #[arg(long)]
        undo_retention_days: Option<u64>,
    },
    /// Handle an agent lifecycle hook event over stdin/stdout JSON
    Hook {
        #[arg(long, default_value = "antigravity")]
        host: String,
        #[arg(long, default_value_t = false)]
        codex: bool,
        event: Option<String>,
    },
    /// Run a stdio MCP server backed by ~/.config/shiyi/client.json, .env, or local SQLite
    Mcp,
    Skill,
}

fn print_json(val: impl Serialize) {
    println!("{}", serde_json::to_string_pretty(&val).unwrap());
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Skill => {
            print!("{ORGANIZE_SKILL}");
            return;
        }
        Cmd::Hook { host, codex, event } => {
            run_hook(&host, codex, event).await;
            return;
        }
        _ => {}
    }
    let overrides = ClientConfigOverrides {
        url: cli.url,
        token: cli.token,
        db_path: cli.db,
        namespace: cli.namespace,
        timeout_ms: None,
    };
    if matches!(cli.cmd, Cmd::Mcp) {
        if let Err(e) = serve_stdio(overrides).await {
            eprintln!("shiyi mcp error: {e}");
            std::process::exit(1);
        }
        return;
    }
    let resolved = load_client_config(&overrides);
    let client = if let Some(url) = resolved.url {
        let mut cfg = RemoteConfig::new(url, resolved.token, resolved.state_dir);
        cfg.resolve_timeout_ms = resolved.resolve_timeout_ms.unwrap_or(5000);
        ShiyiClient::remote(cfg).expect("init remote client")
    } else {
        ShiyiClient::local(
            Arc::new(MemoryEngine::open(&resolved.db_path).expect("open db")),
            resolved.state_dir,
        )
    };
    let ns = resolved.namespace;
    let scope = Scope {
        namespace: ns.clone(),
        project: cli.project.clone(),
        ..Scope::default()
    };

    match cli.cmd {
        Cmd::Propose {
            title,
            cue,
            body,
            key,
            kind,
            source,
            directive,
            boot,
            tool,
            keyword,
            reason,
        } => {
            let source_kind = SourceKind::parse(&source);
            let mut conditions = Conditions {
                always_boot: boot,
                ..Conditions::default()
            };
            if let Some(t) = tool {
                conditions.event_kinds.push(EventKind::ToolCall);
                conditions.tools.push(t);
            }
            if let Some(k) = keyword {
                conditions.keywords.push(k);
            }
            let summary = format!("CLI proposal: {title}");
            let req = BatchProposalRequest {
                namespace: ns,
                actor_role: if source_kind == SourceKind::UserExplicit {
                    ActorRole::User
                } else {
                    ActorRole::Agent
                },
                actor_id: "shiyi-cli".into(),
                idempotency_key: None,
                proposals: vec![ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            key,
                            scope,
                            kind: ClaimKind::parse(&kind),
                            source_kind,
                            directive_level: DirectiveLevel::parse(&directive),
                            title,
                            cue,
                            body,
                            conditions,
                            priority: if boot { 10 } else { 50 },
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason,
                    evidences: vec![EvidenceInput {
                        source_kind,
                        summary,
                        origin_id: None,
                        derived_from_id: None,
                        observed_at_ms: None,
                    }],
                    expires_at_ms: None,
                }],
            };
            print_json(client.propose_batch(req).await.expect("propose failed"));
        }
        Cmd::Resolve {
            event,
            text,
            tool,
            session,
        } => {
            let ctx = ResolveContext {
                scope,
                ..ResolveContext::default()
            };
            let ev = ResolveEvent {
                kind: EventKind::parse(&event),
                text,
                tool_name: tool,
                ..ResolveEvent::default()
            };
            print_json(client.resolve_and_pack(&session, 0, &ctx, ev).await);
        }
        Cmd::Search {
            query,
            prefix,
            limit,
        } => print_json(
            client
                .search(
                    &ns,
                    cli.project.as_deref(),
                    prefix.as_deref(),
                    &query,
                    limit,
                )
                .await
                .expect("search failed"),
        ),
        Cmd::Get { id_or_key } => {
            print_json(client.get_claim(&id_or_key, &ns).await.expect("get failed"))
        }
        Cmd::Explain { query, event_id } => {
            let ctx = ResolveContext {
                scope,
                ..ResolveContext::default()
            };
            print_json(
                client
                    .explain(&query, &ctx, event_id.as_deref())
                    .await
                    .expect("explain failed"),
            );
        }
        Cmd::UndoBatch { batch_id, reason } => print_json(
            client
                .undo_batch(&batch_id, "shiyi-cli", &reason)
                .await
                .expect("undo failed"),
        ),
        Cmd::Lifecycle {
            claim_id,
            action,
            reason,
        } => {
            let status = match action.as_str() {
                "archive" => ClaimStatus::Archived,
                "revoke" => ClaimStatus::Revoked,
                _ => ClaimStatus::Purged,
            };
            print_json(
                client
                    .transition_status(&claim_id, status, ActorRole::User, "shiyi-cli", &reason)
                    .await
                    .expect("lifecycle failed"),
            );
        }
        Cmd::Maintain {
            undo_retention_days,
        } => print_json(
            client
                .maintain(undo_retention_days)
                .await
                .expect("maintain failed"),
        ),
        Cmd::Hook { .. } | Cmd::Mcp | Cmd::Skill => unreachable!(),
    }
}
