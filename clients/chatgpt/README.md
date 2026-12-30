# ChatGPT Client Setup

## Codex in the ChatGPT desktop app

Run the [Shiyi installer](../../README.md) with `--client codex` (PowerShell `-Client codex`) to configure local hooks and stdio MCP for Codex sessions in ChatGPT. Run `shiyi hooks check` to verify them. These hooks do not run in ordinary ChatGPT conversations.

## ChatGPT conversations

Shiyi exposes a Streamable HTTP MCP endpoint with embedded OAuth 2.1 (Dynamic Client Registration, PKCE S256, and persistent rotating refresh tokens) for ChatGPT Apps and Connectors.

### Server Prerequisites

Configure `shiyid` with:

- `SHIYI_PUBLIC_BASE_URL=https://shiyi.example.com`
- `SHIYI_API_TOKEN=<token-from-shiyid-init>`
- `SHIYI_TRUST_PROXY=true` (behind Caddy/TLS termination)

### Connect in ChatGPT

1. Open **Settings > Apps & Connectors** (or **Plugins**) and add a custom MCP connector.
2. Enter the MCP URL: `https://shiyi.example.com/mcp`.
3. Select **OAuth** authentication. ChatGPT automatically discovers:
   - `/.well-known/oauth-protected-resource`
   - `/.well-known/oauth-authorization-server`
   - `/oauth/register`
   - `/oauth/authorize`
   - `/oauth/token`
4. Enter the server's `SHIYI_API_TOKEN` on the Shiyi authorization page.

### Recommended Custom Instructions for ChatGPT

Add this brief instruction in ChatGPT personalization so it uses Shiyi consistently without hook support:

> At the start of a substantive task, call `memory_resolve` with `event.kind = "boot"` and the active project scope. When I state a standing preference or correction, call `memory_propose`. When I ask why you missed a rule, call `memory_explain`. When I ask to organize memory, submit a single `memory_propose` batch with `actor_role = "organizer"` and report the `batch_id`; if I ask to undo it, call `memory_undo_batch`.
