"""Tests for the macOS asset set in scripts/stable-release.py.

Run: python3 -m unittest scripts/test_stable_release.py
"""

import hashlib
import os
import subprocess
import sys
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "stable-release.py")
TARBALL = "RusticDL-macos-arm64.tar.gz"
DMG = "RusticDL-macos-arm64.dmg"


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

    def test_missing_dmg_fails(self) -> None:
        self.write_dist([TARBALL])
        result = self.manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"MANIFEST_FAIL reason=missing_artifact name={DMG}", result.stdout)

    def test_tarball_only_artifact_set_is_rejected(self) -> None:
        self.write_dist([TARBALL, DMG])
        result = self.manifest("--artifact", TARBALL)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("MANIFEST_FAIL reason=artifact_set_mismatch", result.stdout)

    def test_dmg_digest_must_match_sums(self) -> None:
        self.write_dist([TARBALL, DMG])
        with open(os.path.join(self.dist, DMG), "wb") as fh:
            fh.write(b"tampered\n")
        result = self.manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"MANIFEST_FAIL reason=invalid_digest file={DMG}", result.stdout)


class MacosArtifactList(unittest.TestCase):
    def test_macos_artifacts_names_the_dmg(self) -> None:
        import importlib.util

        spec = importlib.util.spec_from_file_location("stable_release", SCRIPT)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        self.assertEqual(
            module.MACOS_ARTIFACTS,
            ("RusticDL-macos-arm64.dmg", "RusticDL-macos-arm64.tar.gz"),
        )


if __name__ == "__main__":
    unittest.main()
