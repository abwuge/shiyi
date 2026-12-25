# Shiyi (拾遗) Repository Rules

- **Language**: Use pure English across code, comments, CLI/UI strings, and documentation (noting only the Chinese name `拾遗` for Shiyi).
- **Hard LOC and test budgets** (enforced by `python3 scripts/check_loc.py` and CI):
  - Production Rust source (`crates/<crate>/src/**/*.rs`): `shiyi-core <= 3,000`, `shiyi-audit <= 300`, `shiyid <= 1,200`, `shiyi-oauth <= 600`, `shiyi-telemetry <= 450`, `shiyi-embed <= 300`, `shiyi-mcp <= 750`, `shiyi-client <= 750`, `shiyi-hook-gw <= 450`, `shiyi-cli <= 300`. Every crate under `crates/` must have a declared budget.
  - Every `#[test]` / `#[tokio::test]` function (in `tests/` or `src/`): `<= 160` LOC.
  - Per-crate test count: `<= 2 + min(actual_prod_loc, prod_budget) // 300` (`shiyi-core <= 12`, `shiyi-audit <= 3`, `shiyid <= 6`, `shiyi-oauth <= 4`, `shiyi-telemetry <= 3`, `shiyi-embed <= 3`, `shiyi-mcp <= 4`, `shiyi-client <= 4`, `shiyi-hook-gw <= 3`, `shiyi-cli <= 3` at full budget).
  - Per-crate non-test helper/fixture code in `crates/<crate>/tests/**/*.rs`: `<= 120` LOC.
- **Test discipline**:
  - Add a test only when it protects a public contract, governance/security boundary, or real regression. Never add low-value tests for trivial defaults, private helpers, or already-covered paths.
  - Prefer extending an existing scenario test over adding a new test function.
  - Never raise LOC or test-count thresholds to make `scripts/check_loc.py` pass; refactor or consolidate instead.
- **Verification before completion**: Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `python3 scripts/check_loc.py`.
