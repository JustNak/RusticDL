"""Tests for the macOS asset set in scripts/stable-release.py.

Run: python3 -m unittest scripts/test_stable_release.py
"""

import hashlib
import importlib.util
import io
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "stable-release.py")
TARBALL = "RusticDL-macos-arm64.tar.gz"
DMG = "RusticDL-macos-arm64.dmg"
NIGHTLY = "v0.3.8-nightly.20261211102956"


def load_module():
    spec = importlib.util.spec_from_file_location("stable_release", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class MacosManifest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        root = self.tmp.name
        self.root = root
        with open(os.path.join(root, "Cargo.toml"), "w", encoding="utf-8") as fh:
            fh.write('[package]\nname = "rusticdl"\nversion = "0.3.8"\n')
        git = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        subprocess.run(["git", "init", "-q", root], check=True)
        subprocess.run(git + ["-C", root, "add", "Cargo.toml"], check=True)
        subprocess.run(git + ["-C", root, "commit", "-q", "-m", "t"], check=True)
        self.commit = subprocess.run(
            ["git", "-C", root, "rev-parse", "HEAD"], check=True, capture_output=True, text=True
        ).stdout.strip()
        for name, line in (("rustc.txt", "rustc 1.89.0 (29483883e 2025-08-04)"),
                           ("cargo.txt", "cargo 1.89.0 (c24e10642 2025-06-23)")):
            with open(os.path.join(root, name), "w", encoding="utf-8") as fh:
                fh.write(line + "\n")
        self.dist = os.path.join(root, "dist-release")
        os.makedirs(self.dist)
        self.payload = {TARBALL: b"tarball\n", DMG: b"dmg\n"}

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write_dist(self, names) -> None:
        lines = []
        for name in names:
            with open(os.path.join(self.dist, name), "wb") as fh:
                fh.write(self.payload[name])
            lines.append(f"{sha(self.payload[name])}  {name}\n")
        with open(os.path.join(self.dist, "SHA256SUMS.macos"), "w", encoding="utf-8") as fh:
            fh.writelines(lines)

    def manifest(self, *extra):
        env = dict(os.environ, RUSTICDL_VERSION="0.3.8")
        env.pop("GITHUB_STEP_SUMMARY", None)
        return subprocess.run(
            [sys.executable, SCRIPT, "manifest", "--os", "macos", "--runner", "macos-latest",
             "--commit", self.commit, "--version", "0.3.8",
             "--rustc-file", "rustc.txt", "--cargo-file", "cargo.txt",
             "--dist", "dist-release", "--out", "fragment-macos.txt", *extra],
            cwd=self.root, env=env, capture_output=True, text=True,
        )

    def test_fragment_lists_dmg_and_tarball(self) -> None:
        self.write_dist([TARBALL, DMG])
        result = self.manifest()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"build.macos.sha256.{DMG}={sha(self.payload[DMG])}\n", result.stdout)
        self.assertIn(f"build.macos.sha256.{TARBALL}={sha(self.payload[TARBALL])}\n", result.stdout)

    def assert_manifest_fails(self, result, message: str) -> None:
        # manifest_fail() prints one line to stdout and exits 1.
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout, message + "\n")

    def test_missing_dmg_fails(self) -> None:
        self.write_dist([TARBALL])
        self.assert_manifest_fails(
            self.manifest(), f"MANIFEST_FAIL reason=missing_artifact name={DMG}"
        )

    def test_tarball_only_artifact_set_is_rejected(self) -> None:
        self.write_dist([TARBALL, DMG])
        self.assert_manifest_fails(
            self.manifest("--artifact", TARBALL),
            "MANIFEST_FAIL reason=artifact_set_mismatch",
        )

    def test_tampered_dmg_fails_the_sums_check(self) -> None:
        # Regression guard for verify_sums on the DMG line. It also passes on
        # a tree without the DMG in MACOS_ARTIFACTS (the packager writes the
        # DMG line either way), so the tests above are what pin the list.
        self.write_dist([TARBALL, DMG])
        with open(os.path.join(self.dist, DMG), "wb") as fh:
            fh.write(b"tampered\n")
        self.assert_manifest_fails(
            self.manifest(), f"MANIFEST_FAIL reason=invalid_digest file={DMG}"
        )

    def merge(self, fragment_text: str):
        frag_dir = os.path.join(self.root, "fragments")
        os.makedirs(frag_dir, exist_ok=True)
        with open(os.path.join(frag_dir, "fragment-macos.txt"), "w", encoding="utf-8") as fh:
            fh.write(fragment_text)
        env = dict(os.environ)
        env.pop("GITHUB_STEP_SUMMARY", None)
        return subprocess.run(
            [sys.executable, SCRIPT, "merge", "--fragments", "fragments",
             "--out", "stable-release-manifest.txt", "--dry-run", "true",
             "--publish", "false", "--mode", "dispatch", "--version", "0.3.8",
             "--release-tag", "v0.3.8", "--nightly-tag", NIGHTLY,
             "--commit", self.commit, "--os", "macos",
             "--sums", os.path.join("dist-release", "SHA256SUMS.macos")],
            cwd=self.root, env=env, capture_output=True, text=True,
        )

    def real_fragment(self) -> str:
        self.write_dist([TARBALL, DMG])
        result = self.manifest()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        with open(os.path.join(self.root, "fragment-macos.txt"), encoding="utf-8") as fh:
            return fh.read()

    def test_merge_accepts_a_fragment_with_the_dmg(self) -> None:
        fragment = self.real_fragment()
        dmg_line = f"build.macos.sha256.{DMG}={sha(self.payload[DMG])}\n"
        self.assertIn(dmg_line, fragment)
        result = self.merge(fragment)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(dmg_line, result.stdout)
        self.assertIn(
            f"build.macos.sha256.{TARBALL}={sha(self.payload[TARBALL])}\n", result.stdout
        )
        with open(os.path.join(self.root, "stable-release-manifest.txt"), encoding="utf-8") as fh:
            self.assertIn(dmg_line, fh.read())

    def test_merge_rejects_a_fragment_without_the_dmg(self) -> None:
        fragment = self.real_fragment()
        without = "".join(
            line + "\n" for line in fragment.splitlines() if f".sha256.{DMG}=" not in line
        )
        self.assertNotEqual(without, fragment)
        result = self.merge(without)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout, f"MANIFEST_FAIL reason=missing_artifact name={DMG}\n"
        )


class MacosArtifactList(unittest.TestCase):
    def test_macos_artifacts_names_the_dmg(self) -> None:
        self.assertEqual(
            load_module().MACOS_ARTIFACTS,
            ("RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz"),
        )


SHA = "bb574e0866f6584c175f8e6e50b54991d868705f"
OLD_NIGHTLY = "v0.3.8-nightly.20261210065530"


def release(tag: str, asset_names) -> dict:
    return {
        "tag_name": tag,
        "draft": False,
        "prerelease": True,
        "published_at": "2026-12-11T10:30:00Z",
        "target_commitish": SHA,
        "assets": [{"name": name} for name in asset_names],
    }


FULL_ASSETS = ("RusticDL-linux-x64.tar.gz", TARBALL, DMG, "SHA256SUMS")
OLD_ASSETS = ("RusticDL-linux-x64.tar.gz", TARBALL, "SHA256SUMS")


class ResolverRequiresDmg(unittest.TestCase):
    """resolve refuses a nightly whose release has no macOS DMG (pre-#222)."""

    def run_resolve(self, func_name: str, rel: dict, *args):
        module = load_module()
        out = io.StringIO()
        with mock.patch.object(module, "release_by_tag", return_value=rel), \
             mock.patch.object(module, "iter_releases", return_value=[rel]), \
             mock.patch.object(module, "peel_tag", return_value=(SHA, SHA)), \
             mock.patch.object(module, "cargo_version_at", return_value="0.3.8"), \
             mock.patch.object(module, "require_on_master"), \
             mock.patch.object(module, "write_outputs"), \
             redirect_stdout(out):
            code = 0
            try:
                getattr(module, func_name)(*args)
            except SystemExit as exc:
                code = exc.code
        return code, out.getvalue()

    def refusal(self, tag: str) -> str:
        return f"RESOLVE_FAIL reason=nightly_missing_asset tag={tag} asset={DMG}\n"

    def test_dispatch_refuses_a_nightly_without_the_dmg(self) -> None:
        code, out = self.run_resolve(
            "resolve_dispatch", release(OLD_NIGHTLY, OLD_ASSETS), OLD_NIGHTLY, "0.3.8"
        )
        self.assertEqual(code, 1)
        self.assertEqual(out, self.refusal(OLD_NIGHTLY))

    def test_dispatch_accepts_a_nightly_with_the_dmg(self) -> None:
        code, out = self.run_resolve(
            "resolve_dispatch", release(NIGHTLY, FULL_ASSETS), NIGHTLY, "0.3.8"
        )
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            f"RESOLVE_OK sha={SHA} version=0.3.8 nightly_tag={NIGHTLY} release_tag=v0.3.8\n",
        )

    def test_latest_refuses_a_nightly_without_the_dmg(self) -> None:
        code, out = self.run_resolve("resolve_latest", release(OLD_NIGHTLY, OLD_ASSETS))
        self.assertEqual(code, 1)
        self.assertEqual(out, self.refusal(OLD_NIGHTLY))

    def test_tag_refuses_a_nightly_without_the_dmg(self) -> None:
        code, out = self.run_resolve(
            "resolve_tag", release(OLD_NIGHTLY, OLD_ASSETS), "v0.3.8", SHA
        )
        self.assertEqual(code, 1)
        self.assertEqual(out, self.refusal(OLD_NIGHTLY))

    def test_tag_accepts_a_nightly_with_the_dmg(self) -> None:
        code, out = self.run_resolve(
            "resolve_tag", release(NIGHTLY, FULL_ASSETS), "v0.3.8", SHA
        )
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            f"RESOLVE_OK sha={SHA} version=0.3.8 nightly_tag={NIGHTLY} release_tag=v0.3.8\n",
        )


if __name__ == "__main__":
    unittest.main()
