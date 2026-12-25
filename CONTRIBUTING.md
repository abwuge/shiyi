# Contributing and Architecture

## Hard Code and Test Budgets

All budgets below are enforced by `python3 scripts/check_loc.py` and gated in CI. Never raise a budget threshold to bypass a failing check, and never perform readability-harming line-golfing or formatting compression (`check_loc.py` counts post-`cargo fmt` lines, so formatting compression is reverted and ineffective). Reduce LOC only by removing duplicate code, adopting cleaner implementations, reusing shared infrastructure, or discussing cold-code removal with maintainers.

### Crate Count and Production LOC Budgets

The workspace must contain strictly 4 crates under `crates/`. Production Rust source lines (`crates/<crate>/src/**/*.rs`, after `cargo fmt`) are hard-capped per layer so core governance logic stays in `shiyi-engine` and adapters remain thin transport layers. Every crate under `crates/` must declare an explicit budget in `scripts/check_loc.py`:

| Crate | Responsibility | Hard Budget |
|---|---|---:|
| `crates/shiyi-proto` | Sans-I/O protocol schemas, wire constants, secret redaction, token estimation, and embedded `SKILL.md` | <= 600 LOC |
| `crates/shiyi-engine` | SQLite WAL + FTS5 + `i8` embedding memory engine, hybrid retrieval, governance, audit diagnostics, invocation telemetry, runtime bootstrap, and MCP JSON-RPC dispatcher | <= 3,000 LOC |
| `crates/shiyi` | Agent client (`shiyi`): lifecycle hooks and stdio MCP bridge in thin remote (default, zero SQLite) or standalone local SQLite builds | <= 1,200 LOC |
| `crates/shiyid` | Centralized Streamable HTTP MCP server (`shiyid`): `/mcp`, Bearer auth, and OAuth 2.1 + PKCE + DCR | <= 1,200 LOC |

### Documentation Sync Gate

CI enforces (`docs-sync`) that any push or pull request modifying source files (`crates/`, `scripts/`, `clients/`, `migrations/`, `Cargo.toml`, or `Dockerfile`, excluding `*.md`) also updates at least one Markdown (`*.md`) file so documentation stays aligned with code changes.

### Test Budgets (Per-Test LOC, Dynamic Count, Helper Cap)

Tests are bounded by per-test size and dynamic per-crate count rather than a flat total, preventing both giant catch-all tests and unbounded low-value test proliferation:

- **Single test function**: every `#[test]` / `#[tokio::test]` function (across both `tests/` and `src/`) must be `<= 160` LOC.
- **Test count per crate (dynamic)**: `<= 2 + min(actual_prod_loc, prod_budget) // 300`.
  - Under current budgets, maximum counts are: `shiyi-proto <= 4`, `shiyi-engine <= 12`, `shiyi <= 6`, `shiyid <= 6`.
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
