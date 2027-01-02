# Contributing and Architecture

## Hard Code and Test Budgets

[scripts/architecture.json](scripts/architecture.json) defines the workspace crates, production and test budgets, and dependency allowlists. Run `cargo fmt --all` followed by `python3 scripts/check_loc.py` to see usage and limits. Each crate's test allowance depends on its production LOC budget, so simplifying code preserves test capacity. The checker also limits the size of individual tests and the total helper code per crate.

Keep the limits intact. Reduce LOC by removing duplication, simplifying designs, or sharing infrastructure. Discuss removing rarely used code with maintainers first.

### Crate Responsibilities

CI checks every declared direct dependency, including optional and platform-specific packages. Each crate lists its permitted workspace dependencies under `internal` for all dependency kinds. External packages require separate approval under `external` for production, `dev` for tests and examples, or `build` for build scripts. An omitted list grants no permissions. Use the original Cargo package name even when importing it under an alias.

The dependency checker also warns when a public `shiyi-proto` function appears to be called by just one other crate and has no calls inside the protocol crate. It scans formatted Rust source under `src/` for direct calls. Aliases, generated code, and unrelated methods with the same name can affect the result. Review ownership before moving code. These warnings do not fail CI.

| Crate | Responsibility |
|---|---|
| `crates/shiyi-proto` | Sans-I/O protocol schemas, wire constants, secret redaction, token estimation, and embedded `SKILL.md` |
| `crates/shiyi-engine` | SQLite WAL + FTS5 + `i8` embedding memory engine, hybrid retrieval, governance, audit diagnostics, invocation telemetry, runtime bootstrap, and MCP JSON-RPC dispatcher |
| `crates/shiyi` | Agent client (`shiyi`): lifecycle hooks and stdio MCP bridge in thin remote (default, zero SQLite) or standalone local SQLite builds |
| `crates/shiyid` | Centralized Streamable HTTP MCP server (`shiyid`): `/mcp`, Bearer auth, and OAuth 2.1 + PKCE + DCR |

Hook adapters in `shiyi` translate host payloads into `ResolveEvent`, including the command family and error snippet. The client ledger checks cached tool rules before a remote request. Both the client and engine use `Scope::matches` from `shiyi-proto` for scope comparisons.

### Documentation Sync Gate

CI enforces (`docs-sync`) that any push or pull request modifying source files (`crates/`, `scripts/`, `clients/`, `migrations/`, `Cargo.toml`, or `Dockerfile`, excluding `*.md`) also updates at least one Markdown (`*.md`) file so documentation stays aligned with code changes.

### PowerShell Scripts

Keep PowerShell scripts (`scripts/install.ps1` and `migrations/*/migrate.ps1`) encoded as UTF-8 without a BOM. Windows PowerShell 5.1 retains a leading UTF-8 BOM when downloading scripts with `Invoke-RestMethod` (`irm`), which causes `[scriptblock]::Create(...)` and `Invoke-Expression` (`iex`) to fail parsing `[CmdletBinding()]` and `param(...)`. CI verifies that all PowerShell scripts have no BOM and parse cleanly with `Parser::ParseInput`.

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
python3 scripts/check_dependencies.py
```

## Container Build

```bash
docker build -t shiyid:latest .
```

The container runs as UID/GID `10001`, persists SQLite and OAuth state under `/var/lib/shiyi`, and listens on `0.0.0.0:7420` behind a reverse proxy.
