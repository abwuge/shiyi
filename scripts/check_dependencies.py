#!/usr/bin/env python3
"""Enforce direct dependency directions between workspace crates."""

import json
import subprocess
from pathlib import Path

ALLOWED_EDGES = {
    ("shiyi", "shiyi-engine"),
    ("shiyi", "shiyi-proto"),
    ("shiyid", "shiyi-engine"),
    ("shiyi-engine", "shiyi-proto"),
}


def main() -> int:
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=Path(__file__).resolve().parents[1],
    )
    packages = json.loads(metadata)["packages"]
    members = {pkg["name"] for pkg in packages}
    # Cargo reports the original package name even for renamed dependencies.
    edges = {
        (pkg["name"], dep["name"])
        for pkg in packages
        for dep in pkg["dependencies"]
        if dep["name"] in members
    }
    forbidden = edges - ALLOWED_EDGES
    for source, target in sorted(forbidden):
        print(f"Forbidden workspace dependency: {source} -> {target}")
    return int(bool(forbidden))


if __name__ == "__main__":
    raise SystemExit(main())
