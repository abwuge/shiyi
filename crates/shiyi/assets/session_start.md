# Shiyi (拾遗) Memory Guidelines

Long-term memory is managed by Shiyi via lifecycle hooks (session start, prompt submission, `PreToolUse`, `PostToolUse`, `Stop`) and MCP tools. Resolve conflicts by provenance (`user_explicit` > `authorized_maintainer` > `autonomous_extract` > `untrusted_repo`) and latest active revision (`rev`).

- **L0/L1/L2 recall**: Hooks automatically inject compact L0 boot rules and L1 contextual cues with each claim's `key` (and block `PreToolUse` on matching `user_explicit` `mandatory_block` rules). When a topic needs full detail or linked claims, call `memory_get(id_or_key)` or `memory_search(query, key_prefix, project)` instead of guessing.
- **Record durable updates (`memory_propose`)**: Store only information that changes future decisions, written in English (except quoted proper names). Use short schemeless keys (1–2 segments, e.g. `engineering/simplicity`, `ops/amd-2-shiyi`) and express project scope via `scope.project`, type via `kind`, and triggers via `conditions`.
  - Standing user rules or corrections: propose immediately with `source_kind: "user_explicit"`, preferring `update` or `supersede` over conflicting duplicates.
  - Reusable technical/troubleshooting conclusions or behavioral lessons: propose with `[Baseline] / [Deviation] / [Result] / [Reusable judgment]` structure.
  - Related claims: connect with `op: "link"` (`related_to`) instead of duplicating content.
  - Tool hard-blocks: set `directive_level: "mandatory_block"` only when the user explicitly requests blocking a tool action (`source_kind: "user_explicit"`).
- **Explain missed recall**: Call `memory_explain(query, context)` and report existence, status, provenance, `rev`, and match or miss reasons.
- **Organize and undo**: Call `memory_audit` first to run health diagnostics and load the consolidation workflow, inspect candidates with `memory_get`, then submit one `memory_propose` batch with `actor_role: "organizer"` (cannot rewrite `user_explicit`, widen scope, or purge) and report `batch_id`. Revert with `memory_undo_batch(batch_id)`, reporting both reverted and conflict-protected claims.
- **Forgetting (`memory_lifecycle`)**: Use `archive` for reversible deactivation, `revoke` to stop distribution immediately, and `purge` only when the user explicitly requests permanent erasure of content and history.
