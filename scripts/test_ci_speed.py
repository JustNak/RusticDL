"""PR B CI speed wiring.

Run: python3 -m unittest -v scripts/test_ci_speed.py
"""

from __future__ import annotations

import os
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CI = os.path.join(ROOT, ".github", "workflows", "ci.yml")
NIGHTLY = os.path.join(ROOT, ".github", "workflows", "nightly.yml")
STABLE = os.path.join(ROOT, ".github", "workflows", "stable-release.yml")
CARGO = os.path.join(ROOT, "Cargo.toml")
PACKAGER_CMD = os.path.join(ROOT, "scripts", "packager-before-build.cmd")
PACKAGER_PS1 = os.path.join(ROOT, "scripts", "package-windows.ps1")
LOCK = os.path.join(ROOT, "apps", "extension", "package-lock.json")


def read(path: str) -> str:
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class Concurrency(unittest.TestCase):
    def test_ci_cancels_only_pull_requests_and_groups_pushes_by_sha(self) -> None:
        text = read(CI)
        self.assertIn("github.event.pull_request.number || github.sha", text)
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", text)
        self.assertNotIn("cancel-in-progress: true", text)

    def test_reusable_stable_release_has_no_concurrency(self) -> None:
        self.assertNotIn("\nconcurrency:", read(STABLE))


class PackagerSkip(unittest.TestCase):
    def test_before_packaging_command_is_the_skip_wrapper(self) -> None:
        cargo = read(CARGO)
        self.assertIn(
            'before-packaging-command = "scripts\\\\packager-before-build.cmd"',
            cargo,
        )
        cmd = read(PACKAGER_CMD)
        self.assertIn("CARGO_PACKAGER_SKIP_BUILD", cmd)
        self.assertIn(
            "cargo build --release -p rusticdl -p rusticdl-native-host -p rusticdl-updater",
            cmd,
        )
        ps1 = read(PACKAGER_PS1)
        self.assertIn('$env:CARGO_PACKAGER_SKIP_BUILD = "1"', ps1)


class Caches(unittest.TestCase):
    def test_cargo_packager_cache_key_includes_version_and_os(self) -> None:
        nightly = read(NIGHTLY)
        stable = read(STABLE)
        for text in (nightly, stable):
            self.assertIn("cargo-packager-0.11.8-${{ runner.os }}-${{ runner.arch }}", text)
            self.assertIn("~/.cargo/bin/cargo-packager", text)
        self.assertIn("scripts/ci_install_cargo_packager.sh", nightly)
        self.assertIn("${RUNNER_TEMP}/ci_install_cargo_packager.sh", stable)
        self.assertIn("PACKAGER_HOOK_SKIPPED", stable)

    def test_playwright_cache_uses_lockfile_version(self) -> None:
        text = read(CI)
        self.assertIn("node_modules/playwright", text)
        self.assertIn("~/.cache/ms-playwright", text)
        self.assertIn("npx playwright install-deps chromium", text)
        self.assertIn("npx playwright install chromium", text)
        self.assertNotIn("npx playwright install --with-deps", text)
        lock = read(LOCK)
        self.assertIn('"version": "1.64.1"', lock)


if __name__ == "__main__":
    unittest.main()
