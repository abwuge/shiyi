# Connecting OpenAI Codex to Shiyi

Shiyi integrates with Codex CLI and Codex sessions in ChatGPT via both **lifecycle hooks** (`~/.codex/hooks.json`) for proactive L0/L1 memory injection and **stdio MCP** (`shiyi mcp` in `~/.codex/config.toml`) for explicit `memory_*` tools. Credentials stay managed solely by Shiyi (`~/.config/shiyi/client.json` or environment variables), so no token is stored in `~/.codex/config.toml`.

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

For manual setup, use the absolute path to the binary in each command from [hooks.json](hooks.json). Merge those entries into `~/.codex/hooks.json`.

Both installers run `shiyi hooks check`. Shiyi reads `hooks.json` and `config.toml` from `CODEX_HOME` (default `~/.codex`) without launching Codex. The check compares each installed handler with the Shiyi template and its saved trust hash. It covers user configuration only. It cannot confirm runtime policy or hook execution.

The read-only check exits with `0` when all four hooks match and are enabled and trusted, `1` when a hook needs review, or `2` when Shiyi cannot read or validate the files.

Enter `y` at the installer prompt or run `shiyi hooks trust` to save the matching hashes under `hooks.state` in `config.toml`. Shiyi skips disabled or customized hooks. Review those in **Settings > Hooks**.

## 3. Configure MCP (`shiyi mcp`)

Add to `~/.codex/config.toml`:

```toml
[mcp_servers.shiyi]
command = "/Users/<you>/.local/bin/shiyi"
args = ["mcp"]
```
