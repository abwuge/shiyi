# Connecting OpenAI Codex to Shiyi

Shiyi integrates with Codex CLI via both **lifecycle hooks** (`~/.codex/hooks.json`) for proactive L0/L1 memory injection and **stdio MCP** (`shiyi mcp` in `~/.codex/config.toml`) for explicit `memory_*` tools. Credentials stay managed solely by Shiyi (`~/.config/shiyi/client.json` or environment variables), so no token is stored in `~/.codex/config.toml`.

## 1. Install Binaries and Client Config

Place `shiyi` on `PATH` (for example `~/.local/bin/`), then create `~/.config/shiyi/client.json` (mode `0600`):

```json
{
  "url": "https://shiyi.example.com",
  "token": "<api-token>",
  "namespace": "default",
  "resolve_timeout_ms": 1500
}
```

Alternatively, export `SHIYI_TOKEN` (and optionally `SHIYI_URL`) in the environment when managing secrets with a password or secret manager. For local embedded SQLite mode, install the `shiyi-local` build (`scripts/install.sh --client codex --local`) and configure `"db_path"` instead of `"url"`.

## 2. Enable and review hooks

For manual setup, copy `clients/codex/hooks.json` to `~/.codex/hooks.json`. Use the full binary path if Codex cannot find `shiyi` on its non-interactive `PATH`.

The installers use the Codex CLI to check that all four Shiyi hooks are enabled and trusted. The shell installer uses Python 3.6 or later to query the Codex app server and parse its JSON response. Installation works without Python. If the check fails or cannot finish, an interactive install offers to open Codex. Press Enter or Y to review the hooks, or N to finish without opening Codex. Only you can approve the commands.

If Codex skips the startup review, type `/hooks` in the CLI. You can also open **Settings > Hooks** in the desktop app. Use either option after a non-interactive install or a change to the hook commands. MCP tools can work while automatic recall is still disabled.

## 3. Configure MCP (`shiyi mcp`)

Add to `~/.codex/config.toml`:

```toml
[mcp_servers.shiyi]
command = "/Users/<you>/.local/bin/shiyi"
args = ["mcp"]
```
