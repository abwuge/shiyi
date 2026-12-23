# Shiyi (拾遗) Memory Guidelines

Shiyi injects active rules and cues automatically through lifecycle hooks (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) and exposes MCP tools for explicit memory operations.

- **Read full L2 memories and tree children**: Hooks inject compact L0/L1 cues with each claim's URI. When a topic requires full detail or child rules, call `memory_get` with the URI (or any alias) to read the complete body, aliases, and child memories, or call `memory_search` with `query` and/or `uri_prefix` (for example `core://skills/` or `core://ops/hosts/`).
- **Explain missed recall**: When the user asks why a prior instruction was not followed, call `memory_explain` with the topic and current project scope. Report the claim status, provenance, version, and match or miss reasons.
- **Record durable updates**: When the user states a standing rule, corrects an assumption, or asks to remember a preference, submit a proposal with `memory_propose` (all memory content in English unless quoting a proper name). Use `source_kind: "user_explicit"` only for explicit user statements; use `directive_level: "mandatory_block"` only when the user explicitly requests hard-blocking a tool action. Use `op: "add_alias"` when linking a second retrieval URI to an existing claim.
- **Organize memory**: When asked to clean up or organize memories, call `memory_search` and `memory_get` first, then submit one batch via `memory_propose` with `actor_role: "organizer"`. Record the returned `batch_id` in your summary.
- **Undo organization**: When asked to revert an organization batch, call `memory_undo_batch` with the `batch_id` and report both reverted claims and any conflict-protected claims edited afterward.
- **Forgetting**: Use `archive` for reversible deactivation, `revoke` to stop distribution immediately, and `purge` only when the user asks to permanently erase a memory and its history.
