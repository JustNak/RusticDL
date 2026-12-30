"""Rerun filter against real CI job JSON.

Run: python3 -m unittest -v scripts/test_rerun_starved_macos.py
"""

from __future__ import annotations

import json
import os
import re
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))

import rerun_starved_macos as rerun  # noqa: E402

DATA = os.path.join(ROOT, "scripts", "testdata")
WORKFLOW = os.path.join(ROOT, ".github", "workflows", "rerun-starved-macos.yml")
CI_YML = os.path.join(ROOT, ".github", "workflows", "ci.yml")
STABLE_YML = os.path.join(ROOT, ".github", "workflows", "stable-release.yml")
MATRIX_NAME = re.compile(r"\$\{\{\s*matrix\.name\s*\}\}")
MACOS_RUNNER = re.compile(r"^macos-")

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


def _unquote(value: str) -> str:
    if len(value) >= 2 and value[0] == value[-1] and value[0] in {'"', "'"}:
        return value[1:-1]
    return value


def _job_blocks(path: str) -> dict[str, list[str]]:
    with open(path, encoding="utf-8") as fh:
        lines = fh.read().split("\n")
    jobs_at = None
    for i, line in enumerate(lines):
        if line.rstrip() == "jobs:":
            jobs_at = i
            break
    if jobs_at is None:
        raise AssertionError(f"no jobs: in {path}")
    blocks: dict[str, list[str]] = {}
    current: str | None = None
    for line in lines[jobs_at + 1 :]:
        if line.strip() and not line.startswith(" "):
            break
        match = re.fullmatch(r"  ([A-Za-z0-9_-]+):", line.rstrip())
        if match:
            current = match.group(1)
            blocks[current] = []
            continue
        if current is not None:
            blocks[current].append(line)
    return blocks


def _field(block: list[str], key: str) -> str | None:
    prefix = f"    {key}:"
    for line in block:
        if line.startswith(prefix):
            return _unquote(line[len(prefix) :].strip())
    return None


def _matrix_include(block: list[str]) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    current: dict[str, str] | None = None
    in_include = False
    for line in block:
        stripped = line.strip()
        if stripped == "include:":
            in_include = True
            continue
        if not in_include:
            continue
        if line.startswith("          - "):
            current = {}
            rows.append(current)
            rest = stripped[2:].strip()
            if ":" in rest:
                key, value = rest.split(":", 1)
                current[key.strip()] = _unquote(value.strip())
            continue
        if current is not None and line.startswith("            ") and ":" in stripped:
            key, value = stripped.split(":", 1)
            current[key.strip()] = _unquote(value.strip())
            continue
        if line.startswith("    ") and not line.startswith("     "):
            in_include = False
            current = None
    return rows


def _expand_macos_names(job_id: str, block: list[str]) -> list[str]:
    title = _field(block, "name") or job_id
    runs_on = _field(block, "runs-on") or ""
    rows = _matrix_include(block)
    names: list[str] = []
    if rows:
        for row in rows:
            runner = runs_on
            if "matrix.os" in runs_on:
                runner = row.get("os") or ""
            elif "matrix." in runs_on:
                runner = row.get("runs-on") or row.get("os") or ""
            if MACOS_RUNNER.match(runner):
                names.append(MATRIX_NAME.sub(row.get("name", ""), title))
        return names
    if MACOS_RUNNER.match(runs_on):
        names.append(title)
    return names


def macos_job_names_ci_can_produce() -> list[str]:
    """GitHub job names for every macos-* job CI can emit (matrix-expanded)."""
    ci_blocks = _job_blocks(CI_YML)
    stable_blocks = _job_blocks(STABLE_YML)
    callee_macos: list[str] = []
    for job_id, block in stable_blocks.items():
        callee_macos.extend(_expand_macos_names(job_id, block))
    found: list[str] = []
    for job_id, block in ci_blocks.items():
        uses = _field(block, "uses") or ""
        if uses.endswith("stable-release.yml"):
            prefix = _field(block, "name") or job_id
            found.extend(f"{prefix} / {name}" for name in callee_macos)
            continue
        found.extend(_expand_macos_names(job_id, block))
    return found


class ExactJobNames(unittest.TestCase):
    def test_every_ci_macos_job_is_in_the_allowlist(self) -> None:
        produced = macos_job_names_ci_can_produce()
        self.assertIn("Rust (macOS)", produced)
        self.assertIn("Stable release dry run / Build release (macOS)", produced)
        # Seed is a ci/speed job. When that job exists in ci.yml, produced
        # must list it so a parser that skips seed-* cannot stay green.
        if any(job_id.startswith("seed-release-cache") for job_id in _job_blocks(CI_YML)):
            self.assertIn("Seed release cache (macOS)", produced)
        for name in produced:
            self.assertIn(name, rerun.MACOS_JOB_NAMES, name)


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


class DualStarvation(unittest.TestCase):
    """Seed macOS starves the same way as Rust (macOS) on a master push."""

    RUN = {"name": "CI", "conclusion": "failure", "run_attempt": 1}

    def test_rust_and_seed_macos_both_starved_reruns(self) -> None:
        jobs = [
            {"name": "Rust (Windows)", "conclusion": "success", "runner_name": "x"},
            {"name": "Rust (Ubuntu)", "conclusion": "success", "runner_name": "x"},
            {
                "name": "Rust (macOS)",
                "conclusion": "cancelled",
                "runner_name": "",
                "id": 11,
            },
            {
                "name": "Seed release cache (Windows)",
                "conclusion": "success",
                "runner_name": "x",
            },
            {
                "name": "Seed release cache (Linux)",
                "conclusion": "success",
                "runner_name": "x",
            },
            {
                "name": "Seed release cache (macOS)",
                "conclusion": "cancelled",
                "runner_name": "",
                "id": 12,
            },
            {"name": "Extension", "conclusion": "success", "runner_name": "x"},
            {"name": "Extension e2e", "conclusion": "success", "runner_name": "x"},
            {
                "name": "Latest nightly resolve",
                "conclusion": "success",
                "runner_name": "x",
            },
        ]
        ok, reason = rerun.should_rerun(self.RUN, jobs)
        self.assertEqual(
            (ok, reason),
            (
                True,
                "starved_macos:Rust (macOS),Seed release cache (macOS)",
            ),
        )
        seed_only = rerun.should_rerun(
            self.RUN,
            [
                {
                    "name": "Seed release cache (macOS)",
                    "conclusion": "cancelled",
                    "runner_name": "",
                    "id": 1,
                }
            ],
        )
        self.assertEqual(
            seed_only,
            (True, "starved_macos:Seed release cache (macOS)"),
        )
        rust_only = rerun.should_rerun(
            self.RUN,
            [
                {
                    "name": "Rust (macOS)",
                    "conclusion": "cancelled",
                    "runner_name": "",
                    "id": 1,
                }
            ],
        )
        self.assertEqual(rust_only, (True, "starved_macos:Rust (macOS)"))

    def test_genuine_macos_failure_does_not_rerun(self) -> None:
        jobs = [
            {
                "name": "Rust (macOS)",
                "conclusion": "failure",
                "runner_name": "GitHub Actions 1",
                "id": 1,
            }
        ]
        ok, reason = rerun.should_rerun(self.RUN, jobs)
        self.assertEqual((ok, reason), (False, "not_starved:Rust (macOS)"))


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

    def test_checks_out_default_branch_not_the_triggering_run(self) -> None:
        self.assertIn("uses: actions/checkout@v4", self.text)
        self.assertIn("ref: ${{ github.event.repository.default_branch }}", self.text)
        self.assertIn("persist-credentials: false", self.text)
        self.assertIn("python3 scripts/rerun_starved_macos.py", self.text)
        self.assertNotIn("python3 - <<'PY'", self.text)

    def test_ids_arrive_through_env_not_shell_interpolation(self) -> None:
        self.assertIn("TARGET_RUN_ID: ${{ github.event.workflow_run.id }}", self.text)
        self.assertIn(
            "TARGET_RUN_ATTEMPT: ${{ github.event.workflow_run.run_attempt }}",
            self.text,
        )
        run_line = [
            line
            for line in self.text.splitlines()
            if line.strip().startswith("run:") and "rerun_starved_macos.py" in line
        ]
        self.assertEqual(len(run_line), 1, self.text)
        self.assertNotIn("github.event.workflow_run.", run_line[0])


if __name__ == "__main__":
    unittest.main()
