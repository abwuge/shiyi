#!/usr/bin/env python3
"""Enforce crate count, production LOC budgets, and test size/count limits across workspace crates.

Rules enforced:
- `crates/` must contain strictly EXPECTED_CRATE_COUNT (4) crates.
- Production LOC (`crates/<crate>/src/**/*.rs`, post-`cargo fmt`) must stay within per-crate budgets.
- Every crate under `crates/` must declare an explicit budget.
- Every test function (`#[test]` / `#[tokio::test]`, in `tests/` or `src/`) must be
  <= MAX_SINGLE_TEST_LOC lines.
- Test count per crate must be <= 2 + min(prod_loc, prod_budget) // 300.
- Non-test helper/fixture lines in `crates/<crate>/tests/**/*.rs` must be
  <= MAX_TEST_HELPER_LOC lines.
"""

from __future__ import annotations

import re
import sys
from dataclasses import dataclass
from pathlib import Path

EXPECTED_CRATE_COUNT = 4
PROD_LOC_BUDGETS: dict[str, int] = {
    "shiyi-proto": 600,
    "shiyi-engine": 3000,
    "shiyi": 1200,
    "shiyid": 1200,
}

MAX_SINGLE_TEST_LOC = 160
MAX_TEST_HELPER_LOC = 120
TEST_COUNT_BASE = 2
TEST_COUNT_LOC_STEP = 300

TEST_ATTR_RE = re.compile(
    r"^\s*#\s*\[\s*(?:[A-Za-z0-9_]+::)*test(?:\s*\(.*\))?\s*\]\s*$"
)
FN_NAME_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")


@dataclass(frozen=True)
class TestFunction:
    path: Path
    name: str
    start_line: int  # 1-indexed
    end_line: int  # 1-indexed, inclusive

    @property
    def loc(self) -> int:
        return self.end_line - self.start_line + 1


def strip_rust_non_code(text: str) -> str:
    """Replace comments, string literals, raw strings, and char literals with spaces.

    Preserves all newlines so 1-to-1 line numbering stays intact.
    """
    out: list[str] = []
    n = len(text)
    i = 0

    while i < n:
        ch = text[i]

        # Line comment: // ...
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue

        # Nested block comment: /* ... */
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            out.append("  ")
            i += 2
            while i < n and depth > 0:
                if text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    out.append("  ")
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    out.append("  ")
                    i += 2
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
            continue

        # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_prefix = 0
        if ch == "r":
            raw_prefix = 1
        elif ch in ("b", "c") and i + 1 < n and text[i + 1] == "r":
            raw_prefix = 2
        if raw_prefix:
            j = i + raw_prefix
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                out.append(" " * (j - i + 1))
                i = j + 1
                closing = '"' + ("#" * hashes)
                while i < n:
                    if text.startswith(closing, i):
                        out.append(" " * len(closing))
                        i += len(closing)
                        break
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
                continue

        # Byte/C string prefix: b"...", c"..."
        if ch in ("b", "c") and i + 1 < n and text[i + 1] == '"':
            out.append("  ")
            i += 2
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    out.append("\n" if text[i + 1] == "\n" else "  ")
                    i += 2
                elif text[i] == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
            continue

        # Normal string literal: "..."
        if ch == '"':
            out.append(" ")
            i += 1
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    out.append("\n" if text[i + 1] == "\n" else "  ")
                    i += 2
                elif text[i] == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
            continue

        # Char literal vs lifetime: 'x' or '\...' (not 'a / 'static)
        if ch == "'" and i + 1 < n:
            if text[i + 1] == "\\":
                out.append("  ")
                i += 2
                while i < n and text[i] != "\n":
                    if text[i] == "'":
                        out.append(" ")
                        i += 1
                        break
                    out.append(" ")
                    i += 1
                continue
            if i + 2 < n and text[i + 1] != "\n" and text[i + 2] == "'":
                out.append("   ")
                i += 3
                continue

        out.append(ch)
        i += 1

    return "".join(out)


def find_tests(path: Path) -> tuple[int, list[TestFunction]]:
    text = path.read_text(encoding="utf-8")
    raw_lines = text.splitlines()
    code_lines = strip_rust_non_code(text).splitlines()
    if len(code_lines) < len(raw_lines):
        code_lines.extend([""] * (len(raw_lines) - len(code_lines)))

    tests: list[TestFunction] = []
    i = 0
    n = len(raw_lines)

    while i < n:
        if not TEST_ATTR_RE.match(code_lines[i]):
            i += 1
            continue

        start_idx = i
        j = i + 1
        fn_name: str | None = None
        while j < n:
            m = FN_NAME_RE.search(code_lines[j])
            if m:
                fn_name = m.group(1)
                break
            j += 1

        if fn_name is None:
            i += 1
            continue

        # Scan past parameter list (...) before matching the function body braces.
        paren_depth = 0
        seen_paren = False
        brace_depth = 0
        started_body = False
        k = j
        while k < n:
            for ch in code_lines[k]:
                if not started_body:
                    if ch == "(":
                        paren_depth += 1
                        seen_paren = True
                    elif ch == ")" and paren_depth > 0:
                        paren_depth -= 1
                    elif ch == "{" and seen_paren and paren_depth == 0:
                        brace_depth = 1
                        started_body = True
                else:
                    if ch == "{":
                        brace_depth += 1
                    elif ch == "}":
                        brace_depth -= 1
                        if brace_depth == 0:
                            break
            if started_body and brace_depth == 0:
                break
            k += 1

        if started_body and brace_depth == 0:
            tests.append(
                TestFunction(
                    path=path,
                    name=fn_name,
                    start_line=start_idx + 1,
                    end_line=k + 1,
                )
            )
            i = k + 1
        else:
            i = j + 1

    return len(raw_lines), tests


def dynamic_test_limit(prod_loc: int, prod_budget: int) -> int:
    effective_loc = min(prod_loc, prod_budget)
    return TEST_COUNT_BASE + (effective_loc // TEST_COUNT_LOC_STEP)


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    crates_dir = repo_root / "crates"
    if not crates_dir.is_dir():
        print(f"ERROR: crates directory not found at {crates_dir}", file=sys.stderr)
        return 2

    discovered = sorted(p.name for p in crates_dir.iterdir() if p.is_dir())
    violations: list[str] = []

    if len(discovered) != EXPECTED_CRATE_COUNT:
        violations.append(
            f"workspace must contain strictly {EXPECTED_CRATE_COUNT} crates under crates/, "
            f"found {len(discovered)}: {', '.join(discovered)}"
        )

    for crate in discovered:
        if crate not in PROD_LOC_BUDGETS:
            violations.append(
                f"{crate}: missing production LOC budget in scripts/check_loc.py"
            )

    print(
        f"{'Crate':<16} {'Prod LOC':>14} {'Tests':>10} {'Max Test LOC':>14} {'Helper LOC':>12}"
    )
    print("-" * 70)

    for crate, prod_budget in PROD_LOC_BUDGETS.items():
        crate_dir = crates_dir / crate
        if not crate_dir.is_dir():
            violations.append(f"{crate}: configured crate directory does not exist")
            continue

        src_files = sorted((crate_dir / "src").rglob("*.rs"))
        test_files = (
            sorted((crate_dir / "tests").rglob("*.rs"))
            if (crate_dir / "tests").is_dir()
            else []
        )

        prod_loc = 0
        tests: list[TestFunction] = []
        for sf in src_files:
            line_count, found = find_tests(sf)
            prod_loc += line_count
            tests.extend(found)

        helper_loc = 0
        for tf in test_files:
            line_count, found = find_tests(tf)
            test_lines = sum(t.loc for t in found)
            helper_loc += line_count - test_lines
            tests.extend(found)

        max_tests = dynamic_test_limit(prod_loc, prod_budget)
        max_single = max((t.loc for t in tests), default=0)

        print(
            f"{crate:<16} {f'{prod_loc}/{prod_budget}':>14} "
            f"{f'{len(tests)}/{max_tests}':>10} "
            f"{f'{max_single}/{MAX_SINGLE_TEST_LOC}':>14} "
            f"{f'{helper_loc}/{MAX_TEST_HELPER_LOC}':>12}"
        )

        if prod_loc > prod_budget:
            violations.append(
                f"{crate}: production LOC {prod_loc} exceeds budget {prod_budget} (+{prod_loc - prod_budget})"
            )

        if len(tests) > max_tests:
            violations.append(
                f"{crate}: test count {len(tests)} exceeds dynamic limit {max_tests} "
                f"(formula: {TEST_COUNT_BASE} + min({prod_loc}, {prod_budget}) // {TEST_COUNT_LOC_STEP})"
            )

        if helper_loc > MAX_TEST_HELPER_LOC:
            violations.append(
                f"{crate}: test helper/fixture LOC {helper_loc} exceeds limit {MAX_TEST_HELPER_LOC} "
                f"(+{helper_loc - MAX_TEST_HELPER_LOC})"
            )

        for t in tests:
            if t.loc > MAX_SINGLE_TEST_LOC:
                rel = t.path.relative_to(repo_root)
                violations.append(
                    f"{crate}: test `{t.name}` ({rel}:L{t.start_line}-L{t.end_line}) is "
                    f"{t.loc} LOC, exceeding per-test limit {MAX_SINGLE_TEST_LOC} (+{t.loc - MAX_SINGLE_TEST_LOC})"
                )

    print()
    if violations:
        print(f"FAILED: {len(violations)} budget violation(s):", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1

    print("OK: all production LOC and test budgets passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
