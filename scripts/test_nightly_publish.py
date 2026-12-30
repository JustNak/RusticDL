"""Nightly publish requires all three OS jobs and an asset check before create.

Run: python3 -m unittest -v scripts/test_nightly_publish.py
"""

from __future__ import annotations

import os
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NIGHTLY = os.path.join(ROOT, ".github", "workflows", "nightly.yml")
STABLE = os.path.join(ROOT, ".github", "workflows", "stable-release.yml")


def indent_of(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def find_job(lines, job_id):
    start = None
    for i, line in enumerate(lines):
        if line.rstrip() == f"  {job_id}:":
            start = i
            break
    if start is None:
        raise AssertionError(f"job {job_id} not found")
    end = len(lines)
    for j in range(start + 1, len(lines)):
        line = lines[j]
        if line.strip() and indent_of(line) <= 2:
            end = j
            break
    return lines[start:end]


def steps_of(job_lines):
    steps = []
    current = None
    for line in job_lines:
        if line.startswith("      - "):
            current = [line]
            steps.append(current)
        elif current is not None:
            current.append(line)
    return steps


def step_name(step):
    first = step[0][len("      - "):].strip()
    return first[len("name: "):].strip() if first.startswith("name: ") else None


class NightlyPublishIf(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(NIGHTLY, encoding="utf-8") as fh:
            cls.lines = fh.read().split("\n")
        cls.job = find_job(cls.lines, "publish")
        cls.text = "\n".join(cls.job)
        cls.names = [step_name(s) for s in steps_of(cls.job)]

    def test_job_if_requires_all_three_os_success(self) -> None:
        self.assertIn("needs.release-windows.result == 'success'", self.text)
        self.assertIn("needs.release-linux.result == 'success'", self.text)
        self.assertIn("needs.release-macos.result == 'success'", self.text)
        self.assertNotIn("needs.release-windows.result == 'success' ||", self.text)
        self.assertNotIn("needs.release-linux.result == 'success' ||", self.text)
        self.assertNotIn("needs.release-macos.result == 'success')", self.text)

    def test_asset_check_runs_before_create_release(self) -> None:
        self.assertIn("Require complete nightly assets", self.names)
        self.assertIn("Create nightly GitHub Release", self.names)
        self.assertLess(
            self.names.index("Require complete nightly assets"),
            self.names.index("Create nightly GitHub Release"),
        )
        check = steps_of(self.job)[self.names.index("Require complete nightly assets")]
        script = "\n".join(check)
        self.assertIn("stable-release.py check-assets --dir publish-assets", script)
        self.assertNotIn("${{", "\n".join(line for line in check if "run:" in line or line.startswith("          ")))


class StablePublishAssetCheck(unittest.TestCase):
    def test_check_assets_before_create(self) -> None:
        with open(STABLE, encoding="utf-8") as fh:
            lines = fh.read().split("\n")
        job = find_job(lines, "manifest")
        names = [step_name(s) for s in steps_of(job)]
        self.assertIn("Require complete release assets", names)
        self.assertIn("Create GitHub Release", names)
        self.assertLess(
            names.index("Require complete release assets"),
            names.index("Create GitHub Release"),
        )
        check = steps_of(job)[names.index("Require complete release assets")]
        script = "\n".join(check)
        self.assertIn("stable-release.py check-assets --dir publish-assets", script)
        self.assertNotIn("needs.resolve.outputs.publish == 'true'", script)
        merge = steps_of(job)[names.index("Merge SHA256SUMS")]
        self.assertIn("stable-release.py verify-sums --dist publish-assets", "\n".join(merge))
        self.assertNotIn(
            'if [ "$PUBLISH" = "true" ]',
            "\n".join(merge),
        )
        text = "\n".join(job)
        self.assertNotIn(
            "if: needs.resolve.outputs.publish == 'true' && github.event_name != 'pull_request' && needs.release-windows.result == 'success'",
            text,
        )
        with open(STABLE, encoding="utf-8") as fh:
            full = fh.read()
        self.assertIn("Upload Windows release assets", full)
        self.assertNotIn(
            "if: needs.resolve.outputs.publish == 'true' && github.event_name != 'pull_request'\n        uses: actions/upload-artifact@v4",
            full,
        )


class MacosTimeouts(unittest.TestCase):
    def test_every_macos_job_has_timeout_minutes(self) -> None:
        for path, expected in (
            (os.path.join(ROOT, ".github", "workflows", "ci.yml"), "22"),
            (NIGHTLY, "40"),
            (STABLE, "40"),
        ):
            with open(path, encoding="utf-8") as fh:
                lines = fh.read().split("\n")
            i = 0
            found = 0
            while i < len(lines):
                if lines[i].strip() == "runs-on: macos-latest":
                    found += 1
                    window = "\n".join(lines[max(0, i - 12) : i + 4])
                    job_expected = expected
                    if path.endswith("ci.yml") and "Seed release cache (macOS)" in window:
                        job_expected = "40"
                    self.assertIn(
                        "timeout-minutes:",
                        window,
                        f"{path} macos job at line {i + 1} has no timeout-minutes nearby",
                    )
                    self.assertIn(
                        f"timeout-minutes: {job_expected}",
                        window,
                        f"{path} macos job at line {i + 1} expected timeout-minutes: {job_expected}",
                    )
                i += 1
            self.assertGreaterEqual(found, 1, path)


if __name__ == "__main__":
    unittest.main()
