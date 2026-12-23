use std::{env, path::PathBuf, sync::Arc};

use clap::{Parser, Subcommand};
use serde::Serialize;
use shiyi_client::{RemoteConfig, ShiyiClient};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, ClaimStatus, Conditions,
    DEFAULT_NAMESPACE, DirectiveLevel, EventKind, EvidenceInput, MemoryEngine, ProposalInput,
    ProposalOp, ResolveContext, ResolveEvent, Scope, SourceKind,
};

#[derive(Parser)]
#[command(name = "shiyi", version = shiyi_core::VERSION, about = "Shiyi (拾遗) agent memory CLI")]
struct Cli {
    #[arg(long, env = "SHIYI_URL")]
    url: Option<String>,
    #[arg(long, env = "SHIYI_TOKEN")]
    token: Option<String>,
    #[arg(long, env = "SHIYI_DB")]
    db: Option<PathBuf>,
    #[arg(long, env = "SHIYI_NAMESPACE", default_value = DEFAULT_NAMESPACE)]
    namespace: String,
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
        uri: Option<String>,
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
        #[arg(long)]
        logical_key: Option<String>,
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
        id_or_uri: String,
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
}

fn home_shiyi(sub: &str) -> PathBuf {
    env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .map(|h| PathBuf::from(h).join(".config").join("shiyi").join(sub))
        .unwrap_or_else(|_| env::temp_dir().join("shiyi").join(sub))
}

fn print_json(val: impl Serialize) {
    println!("{}", serde_json::to_string_pretty(&val).unwrap());
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    let client = if let Some(url) = &cli.url {
        let mut cfg = RemoteConfig::new(url, cli.token.clone(), home_shiyi("state"));
        cfg.resolve_timeout_ms = 5000;
        ShiyiClient::remote(cfg).expect("init remote client")
    } else {
        let db = cli.db.clone().unwrap_or_else(|| home_shiyi("shiyi.db"));
        ShiyiClient::local(
            Arc::new(MemoryEngine::open(db).expect("open db")),
            home_shiyi("state"),
        )
    };
    let scope = Scope {
        namespace: cli.namespace.clone(),
        project: cli.project.clone(),
        ..Scope::default()
    };

    match &cli.cmd {
        Cmd::Propose {
            title,
            cue,
            body,
            uri,
            kind,
            source,
            directive,
            boot,
            tool,
            keyword,
            logical_key,
            reason,
        } => {
            let source_kind = SourceKind::parse(source);
            let mut conditions = Conditions {
                always_boot: *boot,
                ..Conditions::default()
            };
            if let Some(t) = tool {
                conditions.event_kinds.push(EventKind::ToolCall);
                conditions.tools.push(t.clone());
            }
            if let Some(k) = keyword {
                conditions.keywords.push(k.clone());
            }
            let req = BatchProposalRequest {
                namespace: cli.namespace.clone(),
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
                            uri: uri.clone(),
                            scope,
                            kind: ClaimKind::parse(kind),
                            source_kind,
                            directive_level: DirectiveLevel::parse(directive),
                            title: title.clone(),
                            cue: cue.clone(),
                            body: body.clone(),
                            conditions,
                            logical_key: logical_key.clone(),
                            priority: if *boot { 10 } else { 50 },
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: reason.clone(),
                    evidences: vec![EvidenceInput {
                        source_kind,
                        summary: format!("CLI proposal: {title}"),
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
            let kind = match event.as_str() {
                "boot" => EventKind::Boot,
                "tool_call" => EventKind::ToolCall,
                "tool_result" => EventKind::ToolResult,
                "pre_compact" => EventKind::PreCompact,
                _ => EventKind::UserMessage,
            };
            let ctx = ResolveContext {
                scope,
                ..ResolveContext::default()
            };
            let ev = ResolveEvent {
                event_id: None,
                kind,
                text: text.clone(),
                tool_name: tool.clone(),
                command_family: None,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            };
            print_json(client.resolve_and_pack(session, 0, &ctx, ev).await);
        }
        Cmd::Search {
            query,
            prefix,
            limit,
        } => {
            print_json(
                client
                    .search(
                        &cli.namespace,
                        cli.project.as_deref(),
                        prefix.as_deref(),
                        query,
                        *limit,
                    )
                    .await
                    .expect("search failed"),
            );
        }
        Cmd::Get { id_or_uri } => {
            print_json(
                client
                    .get_claim(id_or_uri, &cli.namespace)
                    .await
                    .expect("get failed"),
            );
        }
        Cmd::Explain { query, event_id } => {
            let ctx = ResolveContext {
                scope,
                ..ResolveContext::default()
            };
            print_json(
                client
                    .explain(query, &ctx, event_id.as_deref())
                    .await
                    .expect("explain failed"),
            );
        }
        Cmd::UndoBatch { batch_id, reason } => {
            print_json(
                client
                    .undo_batch(batch_id, "shiyi-cli", reason)
                    .await
                    .expect("undo failed"),
            );
        }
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
                    .transition_status(claim_id, status, ActorRole::User, "shiyi-cli", reason)
                    .await
                    .expect("lifecycle failed"),
            );
        }
        Cmd::Maintain {
            undo_retention_days,
        } => {
            print_json(
                client
                    .maintain(*undo_retention_days)
                    .await
                    .expect("maintain failed"),
            );
        }
    }
}
