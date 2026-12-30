"""Pinned nightly tags: one list for CI and nightly prune.

Run: python3 -m unittest -v scripts/test_ci_nightly_pins.py
"""

from __future__ import annotations

import os
import subprocess
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))

import ci_nightly_pins as pins  # noqa: E402

CLI = os.path.join(ROOT, "scripts", "ci_nightly_pins.py")
CI_YML = os.path.join(ROOT, ".github", "workflows", "ci.yml")
NIGHTLY_YML = os.path.join(ROOT, ".github", "workflows", "nightly.yml")


class PinSet(unittest.TestCase):
    def test_known_roles_are_in_the_keep_list(self) -> None:
        self.assertEqual(
            pins.PR_NEGATIVE_OLD_NIGHTLY_TAG,
            "v0.3.6-nightly.20261009073656",
        )
        self.assertEqual(
            pins.PR_KNOWN_GOOD_NIGHTLY_TAG,
            "v0.4.0-nightly.20261223081100",
        )
        self.assertEqual(
            pins.PINNED_NIGHTLY_TAGS,
            (
                "v0.3.6-nightly.20261009073656",
                "v0.4.0-nightly.20261223081100",
            ),
        )
        self.assertIn(pins.PR_NEGATIVE_OLD_NIGHTLY_TAG, pins.PINNED_NIGHTLY_TAGS)
        self.assertIn(pins.PR_KNOWN_GOOD_NIGHTLY_TAG, pins.PINNED_NIGHTLY_TAGS)

    def test_version_of_nightly_tag(self) -> None:
        self.assertEqual(
            pins.version_of_nightly_tag("v0.4.0-nightly.20261223081100"),
            "0.4.0",
        )
        self.assertEqual(
            pins.version_of_nightly_tag("v0.3.6-nightly.20261009073656"),
            "0.3.6",
        )

    def test_cli_round_trip(self) -> None:
        tags = subprocess.check_output([sys.executable, CLI, "tags"], text=True)
        self.assertEqual(
            tags,
            "v0.3.6-nightly.20261009073656\nv0.4.0-nightly.20261223081100\n",
        )
        good = subprocess.check_output(
            [sys.executable, CLI, "known-good-tag"], text=True
        ).strip()
        self.assertEqual(good, "v0.4.0-nightly.20261223081100")
        old = subprocess.check_output(
            [sys.executable, CLI, "negative-old-tag"], text=True
        ).strip()
        self.assertEqual(old, "v0.3.6-nightly.20261009073656")
        pinned = subprocess.check_output(
            [sys.executable, CLI, "is-pinned", old], text=True
        ).strip()
        self.assertEqual(pinned, "true")
        other = subprocess.check_output(
            [sys.executable, CLI, "is-pinned", "v0.4.0-nightly.20261223060237"],
            text=True,
        ).strip()
        self.assertEqual(other, "false")
        ver = subprocess.check_output(
            [sys.executable, CLI, "version-of", good], text=True
        ).strip()
        self.assertEqual(ver, "0.4.0")


class WorkflowReadsThePinFile(unittest.TestCase):
    def test_pr_preflight_does_not_resolve_latest(self) -> None:
        with open(CI_YML, encoding="utf-8") as fh:
            text = fh.read()
        start = text.find("  stable-release-preflight:")
        end = text.find("  stable-release-dry-run:")
        job = text[start:end]
        self.assertNotIn("resolve latest", job)
        self.assertIn("scripts/ci_nightly_pins.py known-good-tag", job)
        self.assertIn("scripts/ci_nightly_pins.py negative-old-tag", job)
        self.assertIn("resolve dispatch", job)

    def test_push_job_resolves_latest(self) -> None:
        with open(CI_YML, encoding="utf-8") as fh:
            text = fh.read()
        start = text.find("  latest-nightly:")
        self.assertNotEqual(start, -1)
        job = text[start:]
        next_job = job.find("\n  ")
        # The rest of the file may include dry-run; cut at next top-level job if any.
        self.assertIn("resolve latest", job)
        self.assertIn("LATEST_NIGHTLY", job)

    def test_unittest_step_accepts_ok_with_skips(self) -> None:
        with open(CI_YML, encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("GH_TOKEN: ${{ github.token }}", text)
        self.assertIn("OK( \\(skipped=[0-9]+\\))?", text)

    def test_nightly_prune_skips_pins(self) -> None:
        with open(NIGHTLY_YML, encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("Prune old nightly releases", text)
        self.assertIn("scripts/ci_nightly_pins.py is-pinned", text)


if __name__ == "__main__":
    unittest.main()
