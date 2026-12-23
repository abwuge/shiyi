# Connecting OpenAI Codex to Shiyi (拾遗)

Shiyi integrates with Codex CLI via both **lifecycle hooks** (`~/.codex/hooks.json`) for proactive L0/L1 memory injection and **Streamable HTTP MCP** (`~/.codex/config.toml`) for explicit `memory_*` tools.

## 1. Install Binaries and Client Config

Place `shiyi` and `shiyi-hook` on `PATH` (for example `~/.local/bin/`), then create `~/.config/shiyi/client.json` (mode `0600`):

```json
{
  "url": "https://shiyi.example.com",
  "token": "<api-token>",
  "namespace": "default",
  "resolve_timeout_ms": 1500
}
```

## 2. Enable Hooks

Copy `clients/codex/hooks.json` to `~/.codex/hooks.json` (using full binary path such as `~/.local/bin/shiyi-hook` if `~/.local/bin` is not in Codex's non-interactive `PATH`).

## 3. Configure Streamable HTTP MCP

Add to `~/.codex/config.toml`:

```toml
[mcp_servers.shiyi]
url = "https://shiyi.example.com/mcp"

[mcp_servers.shiyi.http_headers]
Authorization = "Bearer <api-token>"
```
