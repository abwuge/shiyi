# Shiyi Repository Rules

- **Language**: Use pure English across code, comments, CLI/UI strings, and documentation (mention the Chinese origin only in the Name section of `README.md`; use `Shiyi` everywhere else).
- **Architecture**: [scripts/architecture.json](scripts/architecture.json) defines the crates, production and test budgets, and allowed dependencies. Keep these rules in this file only. Run both checkers after formatting.
- **LOC reduction discipline**:
  - Fix a LOC overrun only inside the over-budget crate. Do not modify another crate or move responsibilities across crate boundaries to meet the limit. Ordinary cross-crate refactoring requires no extra approval.
  - Never raise LOC or test-count thresholds to make `scripts/check_loc.py` pass.
  - Never perform readability-harming line-golfing or formatting compression to shave lines: `check_loc.py` measures post-`cargo fmt` lines, so formatting tricks are reverted by `cargo fmt` and are completely ineffective.
  - Reduce LOC only by eliminating duplicated code, choosing cleaner idioms/designs, reusing shared helpers/infrastructure, or discussing removal of cold code with the user.
- **Documentation sync** (enforced by CI `docs-sync`):
  - Any push or PR that modifies source files (`crates/`, `scripts/`, `clients/`, `migrations/`, `Cargo.toml`, `Dockerfile`, excluding `*.md`) must also review and update at least one Markdown (`*.md`) file so documentation does not go stale.
- **Test discipline**:
  - Add a test only when it protects a public contract, governance/security boundary, or real regression. Never add low-value tests for trivial defaults, private helpers, or already-covered paths.
  - Prefer extending an existing scenario test over adding a new test function.
- **Verification before completion**: Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `python3 scripts/check_loc.py`, and `python3 scripts/check_dependencies.py`.
