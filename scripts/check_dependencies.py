#!/usr/bin/env python3
"""Check declared dependencies against the workspace architecture policy."""

import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main() -> int:
    crates = json.loads((ROOT / "scripts/architecture.json").read_text(encoding="utf-8"))["crates"]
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
    return int(bool(forbidden))


if __name__ == "__main__":
    raise SystemExit(main())
