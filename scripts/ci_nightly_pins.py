#!/usr/bin/env python3
"""Nightly tags CI pins, and that nightly prune must keep.

Single source of truth for both `.github/workflows/ci.yml` and the prune
step in `.github/workflows/nightly.yml`.
"""

from __future__ import annotations

import sys

# Negative check: published nightly with no macOS DMG (ci.yml).
PR_NEGATIVE_OLD_NIGHTLY_TAG = "v0.3.6-nightly.20261009073656"
# Known-good complete nightly for PR dry-run / resolve (not `resolve latest`).
PR_KNOWN_GOOD_NIGHTLY_TAG = "v0.4.0-nightly.20261223081100"

PINNED_NIGHTLY_TAGS = (
    PR_NEGATIVE_OLD_NIGHTLY_TAG,
    PR_KNOWN_GOOD_NIGHTLY_TAG,
)


def version_of_nightly_tag(tag: str) -> str:
    if not tag.startswith("v") or "-nightly." not in tag:
        raise SystemExit(f"ci_nightly_pins: not a nightly tag: {tag}")
    return tag[1:].split("-nightly.", 1)[0]


def is_pinned(tag: str) -> bool:
    return tag in PINNED_NIGHTLY_TAGS


def main(argv: list[str]) -> None:
    if not argv:
        raise SystemExit(
            "usage: ci_nightly_pins.py "
            "tags|known-good-tag|negative-old-tag|version-of TAG|is-pinned TAG"
        )
    cmd = argv[0]
    if cmd == "tags":
        sys.stdout.write("".join(f"{tag}\n" for tag in PINNED_NIGHTLY_TAGS))
        return
    if cmd == "known-good-tag":
        sys.stdout.write(PR_KNOWN_GOOD_NIGHTLY_TAG + "\n")
        return
    if cmd == "negative-old-tag":
        sys.stdout.write(PR_NEGATIVE_OLD_NIGHTLY_TAG + "\n")
        return
    if cmd == "version-of":
        if len(argv) != 2:
            raise SystemExit("usage: ci_nightly_pins.py version-of TAG")
        sys.stdout.write(version_of_nightly_tag(argv[1]) + "\n")
        return
    if cmd == "is-pinned":
        if len(argv) != 2:
            raise SystemExit("usage: ci_nightly_pins.py is-pinned TAG")
        sys.stdout.write("true\n" if is_pinned(argv[1]) else "false\n")
        return
    raise SystemExit(f"ci_nightly_pins: unknown command {cmd}")


if __name__ == "__main__":
    main(sys.argv[1:])
