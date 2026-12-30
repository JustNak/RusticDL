"""rust-cache env hashing must ignore the nightly version stamp.

Run: python3 -m unittest -v scripts/test_rust_cache_env_key.py
"""

from __future__ import annotations

import os
import subprocess
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))

import rust_cache_env_key as key  # noqa: E402

NIGHTLY = os.path.join(ROOT, ".github", "workflows", "nightly.yml")
STABLE = os.path.join(ROOT, ".github", "workflows", "stable-release.yml")
CI = os.path.join(ROOT, ".github", "workflows", "ci.yml")


class EnvDigest(unittest.TestCase):
    def setUp(self) -> None:
        self.base = {
            "CARGO_TERM_COLOR": "always",
            "RUSTFLAGS": "--cfg reqwest_unstable",
            "PATH": "/usr/bin",
        }

    def test_default_hasher_includes_rusticdl_version(self) -> None:
        a = key.with_version(self.base, "0.4.0-nightly.aaa")
        b = key.with_version(self.base, "0.4.0-nightly.bbb")
        self.assertIn("RUSTICDL_VERSION", key.considered_env(a))
        self.assertNotEqual(key.env_digest(a), key.env_digest(b))

    def test_cache_step_override_is_stable_across_versions(self) -> None:
        a = key.cache_step_env(key.with_version(self.base, "0.4.0-nightly.aaa"))
        b = key.cache_step_env(key.with_version(self.base, "0.4.0-nightly.bbb"))
        self.assertEqual(a["RUSTICDL_VERSION"], key.CACHE_STEP_VERSION)
        self.assertEqual(key.env_digest(a), key.env_digest(b))
        self.assertEqual(key.considered_env(a), key.considered_env(b))

    def test_cli_prove_prints_stable(self) -> None:
        env = os.environ.copy()
        env["CARGO_TERM_COLOR"] = "always"
        env["RUSTFLAGS"] = "--cfg reqwest_unstable"
        out = subprocess.check_output(
            [sys.executable, os.path.join(ROOT, "scripts", "rust_cache_env_key.py"), "--prove"],
            env=env,
            text=True,
        )
        self.assertIn("RUST_CACHE_ENV_KEY_STABLE", out)
        lines = dict(
            line.split("=", 1) for line in out.splitlines() if line.startswith("cache_step_key ")
        )
        self.assertEqual(len(lines), 2)
        values = set(lines.values())
        self.assertEqual(len(values), 1)


class WorkflowOverride(unittest.TestCase):
    def test_nightly_and_stable_override_version_on_rust_cache_only(self) -> None:
        for path in (NIGHTLY, STABLE, CI):
            with open(path, encoding="utf-8") as fh:
                text = fh.read()
            self.assertIn("RUSTICDL_VERSION: \"" + key.CACHE_STEP_VERSION + "\"", text, path)

    def test_stable_release_saves_only_on_master(self) -> None:
        with open(STABLE, encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("shared-key: release", text)
        self.assertIn("save-if: ${{ github.ref == 'refs/heads/master' }}", text)

    def test_ci_seeds_release_cache_on_push(self) -> None:
        with open(CI, encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("Seed release cache", text)
        self.assertIn("shared-key: release", text)
        self.assertIn("prefix-key: stable-release", text)


if __name__ == "__main__":
    unittest.main()
