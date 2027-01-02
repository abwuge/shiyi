<div align="center">

# Shiyi

[![Release](https://img.shields.io/github/v/release/abwuge/shiyi?include_prereleases&label=release)](https://github.com/abwuge/shiyi/releases)
[![License: MITNC-1.0](https://img.shields.io/badge/license-MITNC--1.0-blue.svg)](LICENSE)

Long-term memory system for AI agents, combining a synchronous SQLite WAL + FTS5 engine with proactive hook injection, Streamable HTTP MCP, and reversible batch updates.

</div>

## Quick Start

### Option A: Agent Prompt

Paste this prompt into your AI coding agent:

> Set up Shiyi (https://github.com/abwuge/shiyi) as my long-term memory system.
> - Ask whether I want local embedded SQLite mode or a self-hosted `shiyid` server (`ghcr.io/abwuge/shiyi` or the `shiyid` binary).
> - Run `scripts/install.sh` (macOS/Linux) or `scripts/install.ps1` (Windows) to install `shiyi` (thin remote client, or standalone `--local` build with embedded SQLite, embeddings, and invocation logging) and configure my current client (`shiyi mcp` + `shiyi hook`).
> - If deploying a server, use `shiyid` on Linux (`install.sh --server`) or `ghcr.io/abwuge/shiyi` Docker image, initialize `SHIYI_API_TOKEN` with `shiyid init`, and ask before configuring optional embeddings or reverse-proxy settings.

### Option B: Install Script

Release artifacts are published as three dedicated packages on [GitHub Releases](https://github.com/abwuge/shiyi/releases):

- **`shiyi`** (thin remote client, zero SQLite): macOS arm64, Linux gnu/musl (x86_64 & arm64), Windows x86_64
- **`shiyi-local`** (full standalone local client, installed as `shiyi`, with embedded SQLite, optional embeddings, and invocation telemetry; no HTTP server or OAuth): macOS arm64, Linux gnu/musl (x86_64 & arm64), Windows x86_64
- **`shiyid`** (centralized server): Linux gnu (x86_64 & arm64) + multi-arch Docker (`ghcr.io/abwuge/shiyi`)

**Update an existing binary**

Run `shiyi update` for either client or `shiyid update` for a native Linux server. The standalone package installs as `shiyi`. If you named the executable `shiyi-local`, run `shiyi-local update`.

Each update downloads and runs the latest installer from the repository’s `main` branch. The installer checks GitHub Releases (including pre-releases), keeps the current client mode, and verifies the archive against `SHA256SUMS.txt` before replacing the running executable on disk. It requires write access to the installation directory and uses `sh`, `curl`, `tar`, and `sha256sum` or `shasum` on Unix, or Windows PowerShell on Windows. Restart long-running MCP and server processes to load the new version.

The command leaves configuration, hooks, and data untouched. Re-run the installer for older binaries without `update`, compatibility migrations, hook refreshes, and Docker deployments.

**macOS (Apple Silicon) / Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.sh | sh
```

Re-running the installer checks the installed version, replaces binaries atomically (safe while `shiyi mcp` or hooks are running), and skips downloading binaries (or re-pulling a running Docker Compose server) when already up to date (pass `--force` / `-Force` to reinstall). When `shiyi` upgrades, the installer automatically discovers already-configured hook clients on the machine (Antigravity under `~/.gemini/config/plugins/shiyi`, Codex under `~/.codex`) and updates their hooks, MCP config, or bundled `SKILL.md` only if changed.

Install and configure a hook client in one command (`--client antigravity` or `--client codex`):

```sh
# Remote server mode
curl -fsSL https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.sh | sh -s -- \
  --client antigravity \
  --url https://shiyi.example.com \
  --token "<api-token>"

# Local embedded SQLite mode (no server required)
curl -fsSL https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.sh | sh -s -- \
  --client codex \
  --local
```

Bootstrap or upgrade a self-hosted `shiyid` server (native Linux binary via `--server`, or Docker Compose under `~/.config/shiyi/compose.yaml` via `--server --docker`; subsequent upgrades auto-detect existing `compose.yaml`):

```sh
# Docker Compose server (defaults to ghcr.io/abwuge/shiyi:latest, or :x.y.z with --version)
curl -fsSL https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.sh | sh -s -- --server --docker

# Native Linux binary server (installs shiyid and generates ~/.config/shiyi/server.env)
curl -fsSL https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.sh | sh -s -- --server
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.ps1 | iex
```

Install and configure a hook client (`-Client antigravity` or `-Client codex`) or local/server mode:

```powershell
# Remote server mode
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.ps1))) `
  -Client antigravity `
  -Url https://shiyi.example.com `
  -Token "<api-token>"

# Local embedded SQLite mode (no server required)
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.ps1))) `
  -Client codex `
  -Local
```

Prebuilt release binaries are currently unsigned (no code-signing certificate has been obtained yet); archive integrity is verified against `SHA256SUMS.txt`. On Windows 11, Smart App Control blocks unsigned executables (`An Application Control policy has blocked this file`) and does not support per-app or Microsoft Defender exclusions. Turn off Smart App Control in Windows Security -> App & browser control -> Smart App Control settings, ask IT to allowlist `shiyi.exe` on managed devices, build from source, or run the Linux client in WSL, then re-run the installer to finish setup. On macOS, if Gatekeeper blocks a manually downloaded binary, clear quarantine with `xattr -d com.apple.quarantine ~/.local/bin/shiyi`.

<details>
<summary>Server environment options (Docker, reverse proxy, and optional embeddings)</summary>

- Container image: `ghcr.io/abwuge/shiyi` (multi-arch `linux/amd64` and `linux/arm64`, listens on `0.0.0.0:7420`, persists data under `/var/lib/shiyi`).
- Reverse proxy: pass `--trust-proxy` (or `SHIYI_TRUST_PROXY=true`) when binding a non-loopback address behind TLS termination; enable response compression (`zstd`, `gzip`) at the proxy if desired (`shiyi` automatically negotiates and decompresses both).
- `shiyid serve` requires a non-empty `SHIYI_API_TOKEN` even on localhost. Generate one with `shiyid init`. For standalone use without a server, install `shiyi-local`.
- Set `SHIYI_PUBLIC_BASE_URL` to enable OAuth 2.1. Use the same API token for direct Bearer access and on the Shiyi authorization page.
- Optional hybrid semantic recall (OpenAI-compatible `/v1/embeddings` stored as quantized `i8` vectors in SQLite): set `SHIYI_EMBEDDING_URL`, `SHIYI_EMBEDDING_API_KEY`, `SHIYI_EMBEDDING_MODEL`, and optionally `SHIYI_EMBEDDING_DIMENSIONS`. Existing active claims backfill automatically in the background on startup; when unset, `shiyid` runs in lexical + conditional mode.
- Server-side invocation logging: `shiyid` persists redacted MCP call telemetry in `invocations.db` inside `SHIYI_DATA_DIR` (queryable via MCP `memory_invocations`). Configure retention with `SHIYI_INVOCATION_LOG_RETENTION_DAYS` (default `30`; set `0` to disable).

</details>

## Supported Clients

### 1. MCP-Compatible Clients

- **Local stdio MCP bridge (`shiyi mcp`)**: Recommended for local coding agents (Antigravity, Codex, Claude Code, Cursor, etc.). Agent configs invoke `shiyi mcp` with no embedded secrets; `shiyi` reads configuration centrally from `~/.config/shiyi/client.json` or environment variables (`SHIYI_URL`/`SHIYI_TOKEN` for the thin remote `shiyi` build, or `SHIYI_DB` for the standalone `shiyi-local` build).
- **Streamable HTTP MCP (`/mcp`)**: Any remote or hosted client can connect directly to `/mcp` using either Bearer authentication (`Authorization: Bearer <api-token>`) or **OAuth 2.1** (embedded Dynamic Client Registration, PKCE S256, and persistent rotating refresh tokens for clients such as ChatGPT Apps and Connectors, see [clients/chatgpt/README.md](clients/chatgpt/README.md)).
- Exposes `memory_resolve`, `memory_search`, `memory_get`, `memory_propose`, `memory_explain`, `memory_undo_batch`, `memory_lifecycle`, `memory_maintain`, `memory_audit`, and `memory_invocations`.

### 2. Hook-Protocol-Compatible Clients

Clients with command-based lifecycle hooks (`SessionStart`, `PreInvocation` / `UserPromptSubmit`, `PreToolUse`, `PostToolUse`) pair `shiyi hook` with `shiyi mcp` for automatic startup memory guidelines and L0/L1 context injection, tool-error diagnostics, and `user_explicit` hard-blocking on `PreToolUse`:

- **Antigravity** (`clients/antigravity/`): Native plugin bundling lifecycle hooks, `shiyi mcp` stdio config, and the built-in `shiyi-memory-organize` skill.
- **Codex** (`clients/codex/`): `shiyi hook --host codex` with `~/.codex/hooks.json`, built-in `shiyi-memory-organize` skill, and `shiyi mcp` stdio config ([clients/codex/README.md](clients/codex/README.md)).

Run `shiyi hooks check --host antigravity` to verify the installed plugin commands. For Codex, run `shiyi hooks check` to inspect trust and `shiyi hooks trust` to approve matching user hooks.

Both `shiyi hook` and `shiyi mcp` share the same Shiyi client config (`client.json` / env vars) and work against either a remote `shiyid` server or a local embedded SQLite database. In remote mode, `SessionStart` uses at least a 4 s timeout budget and surfaces any client/server version mismatch directly to the agent. Active `tool_call` rule triggers are synced to `state/ledger.json` on resolve/write events and periodically (`tool_sync_secs` / `SHIYI_TOOL_SYNC_SECS`, default `300`) by the short-idle local Unix-socket relay (`state/relay.sock`, which also reuses HTTP/2 connections), so `PreToolUse` pre-filters locally and only hits the origin when a trigger matches or the cache needs refresh.

### Checking recall

For rules with both `always_boot` and `keywords`, startup ignores the keyword requirement and honors scope and other conditions. By default, Shiyi includes every matching L0 rule. Set `context.l0_token_budget` to limit estimated startup tokens in priority order. The engine and client apply `total_token_budget` and `max_items` only to dynamic recall. If startup skips the rule, a matching prompt can still retrieve it. The client suppresses repeat delivery of the same revision within a session and resets that session cache on `SessionStart` so restarted or retried sessions still receive boot rules.

`memory_audit` reports estimated L0 usage in `boot_tokens_used`. The default `boot_token_budget` is `null`.

If startup context is missing, check hook trust and call `memory_resolve` with a `boot` event in the original scope. For a prompt, `memory_explain` reports whether the server selected each candidate before client deduplication and truncation.

## Trust and Lifecycle Boundaries

- **Provenance**: `untrusted_repo < autonomous_extract < authorized_maintainer < user_explicit`.
- **Hard blocking**: Only `user_explicit` claims with `directive_level = mandatory_block` can deny a `PreToolUse` call on hook-capable hosts.
- **Organizer limits**: `actor_role = organizer` can fold duplicates, annotate relations, and archive non-explicit entries, but cannot rewrite `user_explicit` rules, widen scope, elevate directive level, or purge claims.
- **Undo protection**: `undo-batch` appends reverse changes with monotonically increasing revision numbers and preserves claims modified after the reverted batch.
- **Forgetting**: `archive` is reversible; `revoke` immediately stops distribution; `purge` permanently erases content, indexes, and historical audit snapshots.

## Name

Shiyi takes its name from the Chinese term 拾遗 (*shíyí*), a Tang Dynasty court office tasked with remonstrance, notably held by the poet Du Fu. The office existed to catch oversights and remind the ruler of neglected principles before mistakes took hold. In the same spirit, Shiyi pairs lifecycle hooks with persistent memory to surface standing rules, prior lessons, and explicit guardrails while an agent works.

<sub>Versioned with <a href="https://pridever.org">PrideVer</a>.</sub>
