# Contributing and Architecture

## Workspace Layout and Production LOC Budgets

Production Rust source lines (`crates/*/src/*.rs`) are bounded per layer so core governance logic stays in `shiyi-core` and adapters remain thin transport layers:

| Crate | Responsibility | Budget |
|---|---|---:|
| `crates/shiyi-core` | Synchronous SQLite WAL + FTS5 + CJK bigram + `i8` embedding core, `Evidence -> Proposal -> Claim`, governance, `resolve`, `explain`, `undo_batch`, `change_seq` | <= 3,000 LOC |
| `crates/shiyid` | HTTP/2 JSON `/v1/*` API, Bearer auth, ChatGPT OAuth 2.1, SSE `/v1/events`, Streamable HTTP `/mcp` | <= 1,200 LOC |
| `crates/shiyi-client` | Dual-mode SDK, delivery ledger, `change_seq` cache invalidation, 120 ms deadline circuit breaker, pre-upload secret redaction, observation outbox | <= 750 LOC |
| `crates/shiyi-hook-gw` | Antigravity lifecycle hook binary (`shiyi-hook`) | <= 450 LOC |
| `crates/shiyi-cli` | CLI binary (`shiyi`) | <= 300 LOC |

## Building and Testing

Requires Rust 1.88 or newer.

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Check production LOC counts:

```bash
for c in shiyi-core shiyi-client shiyid shiyi-hook-gw shiyi-cli; do
  printf "%-16s %s\n" "$c" "$(cat crates/$c/src/*.rs | wc -l | tr -d ' ')"
done
```

## Container Build

```bash
docker build -t shiyid:latest .
```

The container runs as UID/GID `10001`, persists SQLite and OAuth state under `/var/lib/shiyi`, and listens on `0.0.0.0:7420` behind a reverse proxy.
