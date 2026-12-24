Shiyi (拾遗) long-term memory MCP server.
- Read full L2 details with `memory_get(id_or_key)` or browse with `memory_search(query, key_prefix, project)`.
- Write via `memory_propose`: each element in `proposals` wraps a tagged operation object under `op` (nested `op.op`):
  - create:    {"op":{"op":"create","draft":{"key":"topic/slug","title":"...","cue":"...","body":"...","kind":"rule","source_kind":"user_explicit","scope":{"namespace":"default","project":"..."},"conditions":{"always_boot":false,"keywords":["..."]}}},"reason":"..."}
  - update:    {"op":{"op":"update","claim_id":"<id>","expected_rev":1,"cue":"...","body":"..."},"reason":"..."}
  - supersede: {"op":{"op":"supersede","old_claim_id":"<id>","expected_rev":1,"draft":{...}},"reason":"..."}
  - link:      {"op":{"op":"link","src_claim_id":"<id>","dst_claim_id":"<id>","relation":"related_to"},"reason":"..."}
- Valid `actor_role`: user, agent, organizer, extractor. Valid `source_kind`: user_explicit, authorized_maintainer, autonomous_extract, untrusted_repo.
- Organize or audit memory via `memory_audit` (returns health diagnostics + consolidation playbook), then apply one reversible `memory_propose(actor_role="organizer")` batch.
- Inspect server invocation telemetry and hit/error statistics with `memory_invocations(mode="stats"|"recent")`.
