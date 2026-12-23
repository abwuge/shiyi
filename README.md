# Shiyi (拾遗)

Shiyi (*拾遗*) is a Rust long-term memory system for AI agents. It combines a synchronous SQLite WAL + FTS5 core engine with proactive context injection, multi-device synchronization, and reversible batch updates.

## Supported Clients

- **Antigravity**: Native plugin (`clients/antigravity/`) with lifecycle hooks (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) for proactive context injection, error diagnostics, and user-authorized tool blocking, paired with Streamable HTTP MCP tools.
- **ChatGPT**: Streamable HTTP MCP endpoint (`/mcp`) with embedded OAuth 2.1 (Dynamic Client Registration, PKCE S256, and persistent rotating refresh tokens) for ChatGPT Apps and Connectors (`clients/chatgpt/`).
- **CLI**: `shiyi` command-line client for local embedded or remote server operation.

## Quick Start

### 1. Run the Centralized Server (`shiyid`)

Generate a bearer token and an OAuth deployment key:

```bash
shiyid init
```

Start the server locally:

```bash
SHIYI_API_TOKEN="<api-token>" \
SHIYI_PUBLIC_BASE_URL="https://shiyi.example.com" \
SHIYI_OAUTH_PASSWORD="<oauth-key>" \
shiyid serve --listen 127.0.0.1:7420 --data-dir ./data
```

When binding a non-loopback interface behind a TLS reverse proxy (such as Caddy), pass `--trust-proxy` (or `SHIYI_TRUST_PROXY=true`).

To enable optional hybrid semantic recall (OpenAI-compatible `/v1/embeddings` API stored as quantized `i8` vectors in SQLite), set:

```bash
SHIYI_EMBEDDING_URL="https://generativelanguage.googleapis.com/v1beta/openai/embeddings" \
SHIYI_EMBEDDING_API_KEY="<api-key>" \
SHIYI_EMBEDDING_MODEL="gemini-embedding-2"
```

Optionally set `SHIYI_EMBEDDING_DIMENSIONS` (for example `768`) to truncate MRL vectors. Existing active claims are backfilled automatically in the background on startup. When these variables are unset, `shiyid` runs in zero-dependency lexical + conditional mode.

### 2. Connect Antigravity

1. Install `shiyi-hook` and `shiyi` onto your `PATH`.
2. Create `~/.config/shiyi/client.json` (mode `0600`):

```json
{
  "url": "https://shiyi.example.com",
  "token": "<api-token>",
  "namespace": "default"
}
```

3. Copy `clients/antigravity/` to `~/.gemini/config/plugins/shiyi/` and set the bearer token in `mcp_config.json`.

### 3. Connect ChatGPT

See [clients/chatgpt/README.md](clients/chatgpt/README.md) to register `https://shiyi.example.com/mcp` as an OAuth MCP connector.

## Core Operations

- **Proactive resolution**: `shiyi resolve --event user_message --text "deploy caddy"`
- **Propose a rule**: `shiyi propose --title "No force push" --cue "Never force push main" --source user_explicit --directive mandatory_block --tool run_command --keyword "--force"`
- **Diagnose missed recall**: `shiyi explain "force push"`
- **Revert an organization batch**: `shiyi undo-batch <batch-id>`
- **Lifecycle transitions**: `shiyi lifecycle <claim-id> archive|revoke|purge`

## Trust and Lifecycle Boundaries

- **Provenance**: `untrusted_repo < autonomous_extract < authorized_maintainer < user_explicit`.
- **Hard blocking**: Only `user_explicit` claims with `directive_level = mandatory_block` can deny a `PreToolUse` call on hook-capable hosts.
- **Organizer limits**: `actor_role = organizer` can fold duplicates, annotate relations, and archive non-explicit entries, but cannot rewrite `user_explicit` rules, widen scope, elevate directive level, or purge claims.
- **Undo protection**: `undo-batch` appends reverse changes with monotonically increasing revision numbers and preserves claims modified after the reverted batch.
- **Forgetting**: `archive` is reversible; `revoke` immediately stops distribution; `purge` permanently erases content, indexes, and historical audit snapshots.

## License

Licensed under the **MIT + NO CLAUDE License (MITNC-1.0)** (`LicenseRef-MITNC-1.0`). See [LICENSE](LICENSE).
