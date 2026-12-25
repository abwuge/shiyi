# Shiyi Repository Rules

- **Language**: Use pure English across code, comments, CLI/UI strings, and documentation (mention the Chinese origin only in the Name section of `README.md`; use `Shiyi` everywhere else).
- **Hard LOC and test budgets** (enforced by `python3 scripts/check_loc.py` and CI):
  - Production Rust source (`crates/<crate>/src/**/*.rs`): `shiyi-proto <= 600`, `shiyi-engine <= 3,000`, `shiyi <= 1,200`, `shiyid <= 1,200`. Every crate under `crates/` must have a declared budget.
  - Every `#[test]` / `#[tokio::test]` function (in `tests/` or `src/`): `<= 160` LOC.
  - Per-crate test count: `<= 2 + min(actual_prod_loc, prod_budget) // 300` (`shiyi-proto <= 4`, `shiyi-engine <= 12`, `shiyi <= 6`, `shiyid <= 6` at full budget).
  - Per-crate non-test helper/fixture code in `crates/<crate>/tests/**/*.rs`: `<= 120` LOC.
- **Test discipline**:
  - Add a test only when it protects a public contract, governance/security boundary, or real regression. Never add low-value tests for trivial defaults, private helpers, or already-covered paths.
  - Prefer extending an existing scenario test over adding a new test function.
  - Never raise LOC or test-count thresholds to make `scripts/check_loc.py` pass; refactor or consolidate instead.
- **Verification before completion**: Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `python3 scripts/check_loc.py`.
