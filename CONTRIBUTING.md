# Contributing and Architecture

## Hard Code and Test Budgets

All budgets below are enforced by `python3 scripts/check_loc.py` and gated in CI. Never raise a budget threshold to bypass a failing check; refactor or consolidate instead.

### Production LOC Budgets

Production Rust source lines (`crates/<crate>/src/**/*.rs`) are hard-capped per layer so core governance logic stays in `shiyi-core` and adapters remain thin transport layers. Every crate under `crates/` must declare an explicit budget in `scripts/check_loc.py`:

| Crate | Responsibility | Hard Budget |
|---|---|---:|
| `crates/shiyi-core` | Synchronous SQLite WAL + FTS5 + CJK bigram + `i8` embedding core, `Evidence -> Proposal -> Claim`, governance, `resolve`, `explain`, `undo_batch`, `change_seq` | <= 3,000 LOC |
| `crates/shiyi-audit` | Deterministic memory health diagnostics and embedded consolidation skill (`SKILL.md`) | <= 300 LOC |
| `crates/shiyid` | HTTP/2 JSON `/v1/*` API, Bearer auth, SSE `/v1/events`, Streamable HTTP `/mcp` | <= 1,200 LOC |
| `crates/shiyi-oauth` | Self-contained OAuth 2.1 + PKCE + Dynamic Client Registration + consent UI Axum router | <= 600 LOC |
| `crates/shiyi-telemetry` | SQLite invocation log storage and retrieval statistics aggregator | <= 450 LOC |
| `crates/shiyi-embed` | OpenAI-compatible HTTP `Embedder` adapter with query cache and 429 retry | <= 300 LOC |
| `crates/shiyi-mcp` | Shared MCP JSON-RPC handler, unified client config (`.env` + `client.json`), and stdio MCP bridge (`shiyi mcp`) | <= 750 LOC |
| `crates/shiyi-client` | Dual-mode SDK, delivery ledger, `change_seq` cache invalidation, 120 ms deadline circuit breaker, pre-upload secret redaction, observation outbox | <= 750 LOC |
| `crates/shiyi-hook-gw` | Lifecycle hook binary (`shiyi-hook`) | <= 450 LOC |
| `crates/shiyi-cli` | CLI binary (`shiyi`) | <= 300 LOC |

### Test Budgets (Per-Test LOC, Dynamic Count, Helper Cap)

Tests are bounded by per-test size and dynamic per-crate count rather than a flat total, preventing both giant catch-all tests and unbounded low-value test proliferation:

- **Single test function**: every `#[test]` / `#[tokio::test]` function (across both `tests/` and `src/`) must be `<= 160` LOC.
- **Test count per crate (dynamic)**: `<= 2 + min(actual_prod_loc, prod_budget) // 300`.
  - Under current budgets, maximum counts are: `shiyi-core <= 12`, `shiyi-audit <= 3`, `shiyid <= 6`, `shiyi-oauth <= 4`, `shiyi-telemetry <= 3`, `shiyi-embed <= 3`, `shiyi-mcp <= 4`, `shiyi-client <= 4`, `shiyi-hook-gw <= 3`, `shiyi-cli <= 3`.
  - Capping the input at `prod_budget` prevents bloated production code from unlocking extra test slots.
- **Test helper/fixture code**: non-test lines in `crates/<crate>/tests/**/*.rs` must be `<= 120` LOC per crate to prevent hiding test logic outside `#[test]` bodies.

### Test Admission Policy

- Add a test only for a public contract, security/governance boundary, or concrete bug regression. Do not add standalone tests for private helpers, trivial defaults, or branches already exercised by integration flows.
- Prefer adding assertions to an existing scenario test over creating a new test function.
- When a crate reaches its test count cap, consolidate or remove redundant tests before adding a new one.

## Building and Testing

Requires Rust 1.88 or newer and Python 3.

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
python3 scripts/check_loc.py
```

## Container Build

```bash
docker build -t shiyid:latest .
```

The container runs as UID/GID `10001`, persists SQLite and OAuth state under `/var/lib/shiyi`, and listens on `0.0.0.0:7420` behind a reverse proxy.
