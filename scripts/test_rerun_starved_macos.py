"""Rerun filter against real CI job JSON.

Run: python3 -m unittest -v scripts/test_rerun_starved_macos.py
"""

from __future__ import annotations

import json
import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))

import rerun_starved_macos as rerun  # noqa: E402

DATA = os.path.join(ROOT, "scripts", "testdata")
WORKFLOW = os.path.join(ROOT, ".github", "workflows", "rerun-starved-macos.yml")

STARVED = os.path.join(DATA, "run-51283540266-starved-macos.json")
WINDOWS = os.path.join(DATA, "run-50980415197-windows-failure.json")
MIXED = os.path.join(DATA, "run-51250576786-mixed-macos.json")
DRY_STARVED = os.path.join(DATA, "run-51255066494-starved-dry-run-macos.json")
STABLE_CHECKS = os.path.join(DATA, "run-51278415456-stable-checks-failure.json")
ANNOTATIONS = os.path.join(DATA, "annotations-158416785202.json")


def load_run(path: str) -> tuple[dict, list]:
    with open(path, encoding="utf-8") as fh:
        data = json.load(fh)
    run = {
        "id": data["id"],
        "name": data["name"],
        "conclusion": data["conclusion"],
        "run_attempt": data["run_attempt"],
    }
    return run, data["jobs"]


class ExactJobNames(unittest.TestCase):
    def test_allowlist_is_the_ci_macos_job_names(self) -> None:
        self.assertEqual(
            rerun.MACOS_JOB_NAMES,
            (
                "Rust (macOS)",
                "Stable release dry run / Build release (macOS)",
            ),
        )


class StarvedMustRerun(unittest.TestCase):
    def test_push_ci_rust_macos_cancelled_without_runner(self) -> None:
        run, jobs = load_run(STARVED)
        self.assertEqual(run["id"], 51283540266)
        self.assertEqual(run["name"], "CI")
        self.assertEqual(run["conclusion"], "failure")
        self.assertEqual(run["run_attempt"], 1)
        unsuccessful = rerun.non_success_jobs(jobs)
        self.assertEqual([job["name"] for job in unsuccessful], ["Rust (macOS)"])
        self.assertEqual(unsuccessful[0]["conclusion"], "cancelled")
        self.assertEqual(unsuccessful[0]["runner_name"], "")
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertEqual((ok, reason), (True, "starved_macos:Rust (macOS)"))

    def test_dry_run_macos_cancelled_without_runner(self) -> None:
        run, jobs = load_run(DRY_STARVED)
        self.assertEqual(run["id"], 51255066494)
        self.assertEqual(run["run_attempt"], 2)
        unsuccessful = rerun.non_success_jobs(jobs)
        self.assertEqual(
            [job["name"] for job in unsuccessful],
            ["Stable release dry run / Build release (macOS)"],
        )
        self.assertEqual(unsuccessful[0]["conclusion"], "cancelled")
        self.assertFalse(unsuccessful[0]["runner_name"])
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertTrue(ok)
        self.assertEqual(
            reason,
            "starved_macos:Stable release dry run / Build release (macOS)",
        )

    def test_not_acquired_annotation_message_matches_the_cited_job(self) -> None:
        with open(ANNOTATIONS, encoding="utf-8") as fh:
            anns = json.load(fh)
        messages = [item["message"] for item in anns]
        self.assertIn(rerun.NOT_ACQUIRED, messages)
        fake = {
            "name": "Rust (macOS)",
            "conclusion": "cancelled",
            "runner_name": "GitHub Actions 1",
        }
        self.assertTrue(rerun.is_starved_macos_job(fake, anns))
        self.assertFalse(rerun.is_starved_macos_job(fake, []))


class RealFailureMustNotRerun(unittest.TestCase):
    def test_windows_test_failure(self) -> None:
        run, jobs = load_run(WINDOWS)
        self.assertEqual(run["id"], 50980415197)
        unsuccessful = rerun.non_success_jobs(jobs)
        self.assertEqual([job["name"] for job in unsuccessful], ["Rust (Windows)"])
        self.assertEqual(unsuccessful[0]["conclusion"], "failure")
        self.assertTrue(unsuccessful[0]["runner_name"])
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertEqual((ok, reason), (False, "not_starved:Rust (Windows)"))

    def test_stable_release_checks_failure(self) -> None:
        run, jobs = load_run(STABLE_CHECKS)
        self.assertEqual(run["id"], 51278415456)
        unsuccessful = rerun.non_success_jobs(jobs)
        self.assertEqual(
            [job["name"] for job in unsuccessful],
            ["Stable release checks"],
        )
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertEqual((ok, reason), (False, "not_starved:Stable release checks"))

    def test_mixed_starved_macos_and_real_macos_failure(self) -> None:
        run, jobs = load_run(MIXED)
        self.assertEqual(run["id"], 51250576786)
        names = [job["name"] for job in rerun.non_success_jobs(jobs)]
        self.assertEqual(
            names,
            [
                "Rust (macOS)",
                "Stable release dry run / Build release (macOS)",
            ],
        )
        conclusions = {
            job["name"]: (job["conclusion"], job["runner_name"] or "")
            for job in rerun.non_success_jobs(jobs)
        }
        self.assertEqual(conclusions["Rust (macOS)"], ("cancelled", ""))
        self.assertEqual(
            conclusions["Stable release dry run / Build release (macOS)"][0],
            "failure",
        )
        self.assertTrue(
            conclusions["Stable release dry run / Build release (macOS)"][1]
        )
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertFalse(ok)
        self.assertEqual(
            reason,
            "not_starved:Stable release dry run / Build release (macOS)",
        )


class WrongInputIsAFail(unittest.TestCase):
    def test_starved_fixture_is_not_a_windows_failure(self) -> None:
        _, jobs = load_run(STARVED)
        names = [job["name"] for job in rerun.non_success_jobs(jobs)]
        self.assertNotEqual(names, ["Rust (Windows)"])
        self.assertEqual(names, ["Rust (macOS)"])

    def test_windows_fixture_is_not_starved_macos(self) -> None:
        run, jobs = load_run(WINDOWS)
        ok, _ = rerun.should_rerun(run, jobs)
        self.assertFalse(ok)
        _, starved_jobs = load_run(STARVED)
        starved_ok, _ = rerun.should_rerun({"name": "CI", "conclusion": "failure", "run_attempt": 1}, starved_jobs)
        self.assertTrue(starved_ok)

    def test_attempt_3_does_not_rerun_starved_run(self) -> None:
        run, jobs = load_run(STARVED)
        run = dict(run, run_attempt=3)
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertEqual((ok, reason), (False, "attempt_cap"))

    def test_attempt_2_does_rerun_starved_run(self) -> None:
        run, jobs = load_run(STARVED)
        run = dict(run, run_attempt=2)
        ok, reason = rerun.should_rerun(run, jobs)
        self.assertEqual((ok, reason), (True, "starved_macos:Rust (macOS)"))


class WorkflowWiring(unittest.TestCase):
    def setUp(self) -> None:
        with open(WORKFLOW, encoding="utf-8") as fh:
            self.text = fh.read()

    def test_permissions_are_actions_write_only(self) -> None:
        self.assertIn("actions: write", self.text)
        self.assertNotIn("contents: read", self.text)
        self.assertNotIn("contents: write", self.text)
        self.assertNotIn("actions/checkout", self.text)

    def test_ids_arrive_through_env_not_shell_interpolation(self) -> None:
        self.assertIn("TARGET_RUN_ID: ${{ github.event.workflow_run.id }}", self.text)
        self.assertIn(
            "TARGET_RUN_ATTEMPT: ${{ github.event.workflow_run.run_attempt }}",
            self.text,
        )
        marker = "        run: |"
        self.assertIn(marker, self.text)
        run_block = self.text.split(marker, 1)[1]
        self.assertNotIn("${{ github.event.workflow_run.", run_block)
        self.assertNotIn("${{ github.event.", run_block)

    def test_embedded_script_matches_source_file(self) -> None:
        with open(
            os.path.join(ROOT, "scripts", "rerun_starved_macos.py"), encoding="utf-8"
        ) as fh:
            source = fh.read()
        start = self.text.find("python3 - <<'PY'\n")
        self.assertNotEqual(start, -1)
        body = self.text[start + len("python3 - <<'PY'\n") :]
        end = body.find("\n          PY\n")
        self.assertNotEqual(end, -1)
        embedded = body[:end]
        lines = []
        for line in embedded.split("\n"):
            if line.startswith("          "):
                lines.append(line[10:])
            else:
                lines.append(line)
        self.assertEqual("\n".join(lines) + "\n", source)


if __name__ == "__main__":
    unittest.main()
