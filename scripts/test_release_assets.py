"""Exact published asset names for nightly/stable completeness.

Run: python3 -m unittest -v scripts/test_release_assets.py
"""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "scripts", "stable-release.py")


def load_stable_release():
    spec = importlib.util.spec_from_file_location("stable_release", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


stable_release = load_stable_release()

DATA = os.path.join(ROOT, "scripts", "testdata")
COMPLETE = os.path.join(DATA, "release-complete-v0.4.0-nightly.20261223081100.json")
INCOMPLETE = os.path.join(DATA, "release-incomplete-v0.4.0-nightly.20261223060237.json")
NIGHTLY_YML = os.path.join(ROOT, ".github", "workflows", "nightly.yml")
STABLE_YML = os.path.join(ROOT, ".github", "workflows", "stable-release.yml")

EXPECTED_NAMES = (
    "RusticDL-full-windows-x64.zip",
    "RusticDL-windows-x64-setup.exe",
    "RusticDL-windows-x64.zip",
    "extension-chromium.zip",
    "extension-firefox.zip",
    "RusticDL-linux-x64.tar.gz",
    "RusticDL-macos-arm64.dmg",
    "RusticDL-macos-arm64.tar.gz",
    "SHA256SUMS",
)
CHECKSUMMED_NAMES = (
    "RusticDL-linux-x64.tar.gz",
    "RusticDL-windows-x64-setup.exe",
    "RusticDL-macos-arm64.tar.gz",
    "RusticDL-macos-arm64.dmg",
)
DUMMY_DIGEST = "a" * 64
PIN_SUMS = os.path.join(DATA, "SHA256SUMS-v0.4.0-nightly.20261223081100")


def write_required_files(directory: str, names=EXPECTED_NAMES) -> None:
    for name in names:
        with open(os.path.join(directory, name), "w", encoding="utf-8") as fh:
            fh.write("x\n")


def write_sha256sums(directory: str, names=CHECKSUMMED_NAMES) -> None:
    lines = [f"{DUMMY_DIGEST}  {name}" for name in names]
    with open(os.path.join(directory, "SHA256SUMS"), "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")


def asset_names(path: str) -> set[str]:
    with open(path, encoding="utf-8") as fh:
        data = json.load(fh)
    return {item["name"] for item in data["assets"]}


class RequiredAssetList(unittest.TestCase):
    def test_tuple_is_os_artifacts_plus_sha256sums(self) -> None:
        self.assertEqual(stable_release.REQUIRED_RELEASE_ASSETS, EXPECTED_NAMES)
        self.assertEqual(
            stable_release.REQUIRED_RELEASE_ASSETS,
            stable_release.WINDOWS_ARTIFACTS
            + stable_release.LINUX_ARTIFACTS
            + stable_release.MACOS_ARTIFACTS
            + ("SHA256SUMS",),
        )
        self.assertEqual(stable_release.CHECKSUMMED_RELEASE_ASSETS, CHECKSUMMED_NAMES)

    def test_nightly_upload_steps_name_each_os_asset(self) -> None:
        with open(NIGHTLY_YML, encoding="utf-8") as fh:
            text = fh.read()
        for name in EXPECTED_NAMES:
            if name == "SHA256SUMS":
                self.assertIn("publish-assets/SHA256SUMS", text)
                continue
            self.assertIn(f"dist-release/{name}", text, name)

    def test_stable_upload_steps_name_each_os_asset(self) -> None:
        with open(STABLE_YML, encoding="utf-8") as fh:
            text = fh.read()
        for name in EXPECTED_NAMES:
            if name == "SHA256SUMS":
                self.assertIn("publish-assets/SHA256SUMS", text)
                continue
            self.assertIn(f"dist-release/{name}", text, name)


class MissingFromReleaseJson(unittest.TestCase):
    def test_complete_nightly_fixture_has_exact_required_names(self) -> None:
        present = asset_names(COMPLETE)
        self.assertEqual(stable_release.missing_release_assets(present), ())
        self.assertTrue(EXPECTED_NAMES)
        for name in EXPECTED_NAMES:
            self.assertIn(name, present)
        # Wrong input: the incomplete JSON must not pass this test.
        self.assertNotEqual(present, asset_names(INCOMPLETE))

    def test_incomplete_nightly_fixture_missing_exactly_macos_assets(self) -> None:
        present = asset_names(INCOMPLETE)
        self.assertEqual(
            stable_release.missing_release_assets(present),
            ("RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz"),
        )
        self.assertNotIn("RusticDL-macos-arm64.dmg", present)
        self.assertNotIn("RusticDL-macos-arm64.tar.gz", present)
        for name in EXPECTED_NAMES:
            if name in ("RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz"):
                continue
            self.assertIn(name, present)

    def test_swapping_fixtures_fails_the_other_assertion(self) -> None:
        # A test that only checked "some names exist" would pass on both.
        complete = asset_names(COMPLETE)
        incomplete = asset_names(INCOMPLETE)
        self.assertEqual(stable_release.missing_release_assets(complete), ())
        self.assertNotEqual(stable_release.missing_release_assets(incomplete), ())
        self.assertEqual(
            set(EXPECTED_NAMES) - incomplete,
            {"RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz"},
        )


def run_check_assets(directory: str):
    return subprocess.run(
        [sys.executable, os.path.join(ROOT, "scripts", "stable-release.py"),
         "check-assets", "--dir", directory],
        capture_output=True,
        text=True,
    )


class CheckAssetsCli(unittest.TestCase):
    def run_cli(self, directory: str):
        return run_check_assets(directory)

    def test_complete_directory_prints_exact_ok_line(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(tmp)
            write_sha256sums(tmp)
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "ASSETS_OK " + " ".join(EXPECTED_NAMES) + "\n")

    def test_incomplete_directory_prints_exact_macos_names(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(
                tmp,
                tuple(
                    name
                    for name in EXPECTED_NAMES
                    if name
                    not in ("RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz")
                ),
            )
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout,
            "PUBLISH_FAIL reason=missing_asset "
            "name=RusticDL-macos-arm64.dmg name=RusticDL-macos-arm64.tar.gz\n",
        )

    def test_dummy_sha256sums_prints_exact_invalid_sum(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(tmp)
            with open(os.path.join(tmp, "SHA256SUMS"), "w", encoding="utf-8") as fh:
                fh.write("dummy\n")
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "PUBLISH_FAIL reason=invalid_sum file=SHA256SUMS\n")

    def test_missing_dmg_line_prints_exact_missing_sum(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(tmp)
            write_sha256sums(
                tmp,
                tuple(
                    name
                    for name in CHECKSUMMED_NAMES
                    if name != "RusticDL-macos-arm64.dmg"
                ),
            )
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout,
            "PUBLISH_FAIL reason=missing_sum name=RusticDL-macos-arm64.dmg\n",
        )

    def test_extra_file_prints_exact_unexpected_asset(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(tmp)
            write_sha256sums(tmp)
            with open(os.path.join(tmp, "extra.bin"), "w", encoding="utf-8") as fh:
                fh.write("y\n")
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout,
            "PUBLISH_FAIL reason=unexpected_asset name=extra.bin\n",
        )

    def test_pinned_sha256sums_fixture_prints_exact_ok_line(self) -> None:
        with open(PIN_SUMS, "rb") as fh:
            sums = fh.read()
        self.assertGreater(len(sums), 0)
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(tmp)
            with open(os.path.join(tmp, "SHA256SUMS"), "wb") as fh:
                fh.write(sums)
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "ASSETS_OK " + " ".join(EXPECTED_NAMES) + "\n")

    def test_zip_sum_line_prints_exact_unexpected_sum(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            write_required_files(tmp)
            write_sha256sums(tmp)
            with open(os.path.join(tmp, "SHA256SUMS"), "a", encoding="utf-8") as fh:
                fh.write(f"{DUMMY_DIGEST}  RusticDL-windows-x64.zip\n")
            result = self.run_cli(tmp)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout,
            "PUBLISH_FAIL reason=unexpected_sum name=RusticDL-windows-x64.zip\n",
        )


class LiveGhReleaseView(unittest.TestCase):
    """Re-check GitHub when `gh` can see JustNak/RusticDL. Skip if it cannot."""

    def gh_names(self, tag: str):
        result = subprocess.run(
            ["gh", "release", "view", tag, "--repo", "JustNak/RusticDL",
             "--json", "assets,tagName"],
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            self.skipTest(result.stderr.strip() or "gh release view failed")
        data = json.loads(result.stdout)
        self.assertEqual(data["tagName"], tag)
        return {item["name"] for item in data["assets"]}

    def test_complete_pin_still_has_every_required_name(self) -> None:
        present = self.gh_names("v0.4.0-nightly.20261223081100")
        self.assertEqual(stable_release.missing_release_assets(present), ())
        for name in EXPECTED_NAMES:
            self.assertIn(name, present)

    def test_complete_pin_sha256sums_check_assets(self) -> None:
        tag = "v0.4.0-nightly.20261223081100"
        with tempfile.TemporaryDirectory() as tmp:
            dl = subprocess.run(
                [
                    "gh",
                    "release",
                    "download",
                    tag,
                    "--repo",
                    "JustNak/RusticDL",
                    "--pattern",
                    "SHA256SUMS",
                    "--dir",
                    tmp,
                ],
                capture_output=True,
                text=True,
            )
            if dl.returncode != 0:
                self.skipTest(dl.stderr.strip() or "gh release download failed")
            write_required_files(
                tmp, tuple(name for name in EXPECTED_NAMES if name != "SHA256SUMS")
            )
            with open(os.path.join(tmp, "SHA256SUMS"), "rb") as fh:
                downloaded = fh.read()
            with open(PIN_SUMS, "rb") as fh:
                self.assertEqual(downloaded, fh.read())
            result = run_check_assets(tmp)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "ASSETS_OK " + " ".join(EXPECTED_NAMES) + "\n")

    def test_incomplete_nightly_still_missing_exactly_macos_names(self) -> None:
        present = self.gh_names("v0.4.0-nightly.20261223060237")
        self.assertEqual(
            stable_release.missing_release_assets(present),
            ("RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz"),
        )


if __name__ == "__main__":
    unittest.main()
