#!/usr/bin/env python3
"""Generate GitHub Release notes following PrideVer (PROUD.DEFAULT.SHAME) rules.

Rules:
- Start with the current annotated tag message (if present).
- SHAME release (SHAME > 0, or pre-release): collect all commits since the previous tag.
- DEFAULT release (SHAME == 0, DEFAULT > 0): collect all shame tag messages since the
  previous default/proud tag; if none exist, fall back to commits since that tag.
- PROUD release (DEFAULT == 0, SHAME == 0, PROUD > 0): collect all default tag messages
  since the previous proud tag (falling back to commits if none exist).
"""

from __future__ import annotations

import re
import subprocess
import sys
from dataclasses import dataclass

TAG_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$")


@dataclass(frozen=True)
class VersionTag:
    name: str
    proud: int
    default: int
    shame: int
    pre: str | None

    @property
    def sort_key(self) -> tuple[int, int, int, int, str]:
        return (
            self.proud,
            self.default,
            self.shame,
            0 if self.pre is not None else 1,
            self.pre or "",
        )

    @property
    def kind(self) -> str:
        if self.pre is not None:
            return "pre"
        if self.shame > 0:
            return "shame"
        if self.default > 0:
            return "default"
        if self.proud > 0:
            return "proud"
        return "shame"


def run_git(*args: str) -> str:
    return subprocess.check_output(["git", *args], text=True).strip()


def parse_tag(name: str) -> VersionTag | None:
    m = TAG_RE.match(name)
    if not m:
        return None
    return VersionTag(
        name=name,
        proud=int(m.group(1)),
        default=int(m.group(2)),
        shame=int(m.group(3)),
        pre=m.group(4),
    )


def tag_message(tag: str) -> str:
    return run_git("for-each-ref", "--format=%(contents)", f"refs/tags/{tag}").strip()


def commit_bullets(prev_tag: str | None, current_tag: str) -> list[str]:
    rev_range = f"{prev_tag}..{current_tag}" if prev_tag else current_tag
    out = run_git("log", "--no-merges", "--format=- %s (%h)", rev_range)
    return [line for line in out.splitlines() if line.strip()]


def tag_bullets(tags: list[VersionTag]) -> list[str]:
    lines: list[str] = []
    for tag in reversed(tags):
        msg = tag_message(tag.name)
        if not msg:
            msg = run_git("log", "-1", "--format=%s", tag.name)
        msg_lines = msg.splitlines()
        first = msg_lines[0].strip() if msg_lines else ""
        if len(msg_lines) <= 1:
            lines.append(f"- **{tag.name}**: {first}" if first else f"- **{tag.name}**")
        else:
            lines.append(f"- **{tag.name}**: {first}")
            for extra in msg_lines[1:]:
                if extra.strip():
                    lines.append(f"  {extra}")
    return lines


def generate_notes(current_name: str) -> str:
    current = parse_tag(current_name)
    raw_tags = run_git("tag", "--merged", current_name).splitlines()
    parsed = [t for name in raw_tags if (t := parse_tag(name)) is not None]
    parsed.sort(key=lambda t: t.sort_key)

    header = tag_message(current_name)
    sections: list[str] = []
    if header:
        sections.append(header)

    if current is None:
        commits = commit_bullets(None, current_name)
        if commits:
            sections.append("### Commits\n\n" + "\n".join(commits))
        return "\n\n".join(sections).strip() + "\n"

    prior = [t for t in parsed if t.name != current.name and t.sort_key < current.sort_key]

    if current.kind in ("shame", "pre"):
        prev = prior[-1].name if prior else None
        commits = commit_bullets(prev, current.name)
        if commits:
            heading = f"### Commits since {prev}" if prev else "### Commits"
            sections.append(f"{heading}\n\n" + "\n".join(commits))
    elif current.kind == "default":
        prev_defaults = [t for t in prior if t.pre is None and t.shame == 0]
        prev_default = prev_defaults[-1] if prev_defaults else None
        shames = [
            t
            for t in prior
            if t.kind == "shame"
            and (prev_default is None or t.sort_key > prev_default.sort_key)
        ]
        if shames:
            heading = (
                f"### Shame Releases since {prev_default.name}"
                if prev_default
                else "### Shame Releases"
            )
            sections.append(f"{heading}\n\n" + "\n".join(tag_bullets(shames)))
        else:
            prev_ref = prev_default.name if prev_default else (prior[-1].name if prior else None)
            commits = commit_bullets(prev_ref, current.name)
            if commits:
                heading = f"### Commits since {prev_ref}" if prev_ref else "### Commits"
                sections.append(f"{heading}\n\n" + "\n".join(commits))
    elif current.kind == "proud":
        prev_prouds = [t for t in prior if t.kind == "proud"]
        prev_proud = prev_prouds[-1] if prev_prouds else None
        defaults = [
            t
            for t in prior
            if t.kind == "default"
            and (prev_proud is None or t.sort_key > prev_proud.sort_key)
        ]
        if defaults:
            heading = (
                f"### Default Releases since {prev_proud.name}"
                if prev_proud
                else "### Default Releases"
            )
            sections.append(f"{heading}\n\n" + "\n".join(tag_bullets(defaults)))
        else:
            prev_ref = prev_proud.name if prev_proud else None
            commits = commit_bullets(prev_ref, current.name)
            if commits:
                heading = f"### Commits since {prev_ref}" if prev_ref else "### Commits"
                sections.append(f"{heading}\n\n" + "\n".join(commits))

    return "\n\n".join(sections).strip() + "\n"


def main() -> int:
    if len(sys.argv) != 2:
        print(f"Usage: {sys.argv[0]} <tag>", file=sys.stderr)
        return 2
    sys.stdout.write(generate_notes(sys.argv[1]))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
