#!/usr/bin/env python3
"""Enforce dependency allowlists and flag protocol functions with one consumer."""

import json
import re
import subprocess
from pathlib import Path

from check_loc import POLICY, strip_rust_non_code

ROOT = Path(__file__).resolve().parents[1]


def production_code(path: Path) -> str:
    code = strip_rust_non_code(path.read_text(encoding="utf-8"))
    # Ignore formatted inline test modules and test functions. Preserve line numbers.
    return re.sub(
        r"(?ms)^([ \t]*)#\[(?:cfg\(test\)|(?:tokio::)?test)\]\s*"
        r"(?:mod|(?:async\s+)?fn)\s+\w+[^;{]*\{.*?^\1\}",
        lambda match: "\n" * match[0].count("\n"),
        code,
    )


def warn_single_consumers(members: set) -> None:
    sources = {
        name: {p: production_code(p) for p in (ROOT / "crates" / name / "src").rglob("*.rs")}
        for name in members
    }
    callers = {name: "\n".join(files.values()) for name, files in sources.items()}

    # Scan rustfmt output. Qualify associated calls so unrelated constructors
    # such as Client::new never count as calls to ResolveEvent::new.
    items = re.compile(
        r"^impl(?:<[^>]*>)?\s+(?P<owner>\w+)[^{]*\{|^\}|"
        r"^(?:    )?pub (?:async |const |unsafe )*fn (?P<name>\w+)\b",
        re.MULTILINE,
    )
    for path, code in sorted(sources["shiyi-proto"].items()):
        owner = None
        for item in items.finditer(code):
            name = item["name"]
            if not name:
                owner = item["owner"]
                continue
            symbol = f"{owner}::{name}" if owner else name
            call = rf"\b{symbol}"
            if owner:
                call = rf"(?:{call}|\.\s*{name})"
            pattern = re.compile(rf"(?<!fn ){call}\s*(?:::<[^;]*?>)?\s*\(")
            users = [crate for crate, src in callers.items() if pattern.search(src)]
            if len(users) == 1 and users[0] != "shiyi-proto":
                line = code.count("\n", 0, item.start()) + 1
                file = path.relative_to(ROOT).as_posix()
                print(
                    f"::warning file={file},line={line}::Only {users[0]} appears to call "
                    f"shiyi-proto's {symbol}. Review whether it belongs in that crate."
                )


def main() -> int:
    crates = POLICY["crates"]
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT
    )
    packages = json.loads(metadata)["packages"]
    members = {pkg["name"] for pkg in packages}
    if members != crates.keys():
        print("Workspace and policy disagree on crates:", sorted(members ^ crates.keys()))
        return 1

    forbidden = set()
    for pkg in packages:
        source = pkg["name"]
        for dep in pkg["dependencies"]:
            # Cargo preserves the original package name for renamed dependencies.
            target = dep["name"]
            group = "internal" if target in members else dep["kind"] or "external"
            if target not in crates[source].get(group, []):
                forbidden.add((source, target, group))

    for source, target, group in sorted(forbidden):
        print(f"Forbidden {group} dependency: {source} -> {target}")
    warn_single_consumers(members)
    return int(bool(forbidden))


if __name__ == "__main__":
    raise SystemExit(main())
