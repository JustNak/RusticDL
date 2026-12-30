#!/usr/bin/env python3
"""Rerun a CI workflow only when every unsuccessful job is a starved macOS job.

The workflow that calls this interpolates no strings from the triggering run
into a shell: run id and attempt arrive through env. Job names below are the
exact GitHub Actions names from JustNak/RusticDL CI (reusable-workflow prefix
included).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys

# CI macOS jobs, including Seed (ci/speed, master push). GitHub names the
# reusable-workflow macOS job with the caller prefix.
MACOS_JOB_NAMES = (
    "Rust (macOS)",
    "Seed release cache (macOS)",
    "Stable release dry run / Build release (macOS)",
)
NOT_ACQUIRED = (
    "The job was not acquired by Runner of type hosted even after multiple attempts"
)
# GitHub run_attempt is 1-based. Rerun while the completed attempt is 1 or 2.
MAX_RERUN_ATTEMPT = 3
SUCCESS_OR_SKIPPED = frozenset({"success", "skipped"})
REPO = "JustNak/RusticDL"


def non_success_jobs(jobs: list[dict]) -> list[dict]:
    return [
        job
        for job in jobs
        if job.get("conclusion") not in SUCCESS_OR_SKIPPED
    ]


def job_has_runner(job: dict) -> bool:
    name = job.get("runner_name")
    return bool(name)


def annotation_says_not_acquired(annotations: list[dict] | None) -> bool:
    for item in annotations or []:
        message = item.get("message") or ""
        if NOT_ACQUIRED in message:
            return True
    return False


def is_starved_macos_job(job: dict, annotations: list[dict] | None = None) -> bool:
    if job.get("name") not in MACOS_JOB_NAMES:
        return False
    if job.get("conclusion") != "cancelled":
        return False
    if not job_has_runner(job):
        return True
    return annotation_says_not_acquired(annotations)


def should_rerun(
    run: dict,
    jobs: list[dict],
    annotations_by_job_id: dict | None = None,
) -> tuple[bool, str]:
    """Return (rerun?, reason). reason is a token for logs and tests."""
    name = run.get("name")
    if name is not None and name != "CI":
        return False, "not_ci"
    if run.get("conclusion") != "failure":
        return False, "not_failure"
    try:
        attempt = int(run.get("run_attempt") or 0)
    except (TypeError, ValueError):
        return False, "bad_attempt"
    if attempt >= MAX_RERUN_ATTEMPT:
        return False, "attempt_cap"
    unsuccessful = non_success_jobs(jobs)
    if not unsuccessful:
        return False, "no_unsuccessful"
    anns = annotations_by_job_id or {}
    for job in unsuccessful:
        job_id = job.get("id")
        if not is_starved_macos_job(job, anns.get(job_id)):
            return False, f"not_starved:{job.get('name')}"
    names = [job.get("name") for job in unsuccessful]
    return True, "starved_macos:" + ",".join(names)


def _require_digits(name: str, value: str) -> str:
    if not value.isdigit():
        raise SystemExit(f"rerun_starved_macos: {name} is not digits")
    return value


def _gh_json(args: list[str]) -> object:
    result = subprocess.run(
        ["gh", *args],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        sys.stderr.write(result.stderr)
        raise SystemExit(f"rerun_starved_macos: gh failed: {' '.join(args[:4])}")
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError:
        raise SystemExit("rerun_starved_macos: gh json parse") from None


def main() -> None:
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    if repo != REPO:
        print(f"SKIP reason=wrong_repo repo={repo}", flush=True)
        return
    run_id = _require_digits("TARGET_RUN_ID", os.environ.get("TARGET_RUN_ID", ""))
    attempt = _require_digits(
        "TARGET_RUN_ATTEMPT", os.environ.get("TARGET_RUN_ATTEMPT", "")
    )
    run = {
        "name": "CI",
        "conclusion": "failure",
        "run_attempt": int(attempt),
        "id": int(run_id),
    }
    payload = _gh_json(
        [
            "api",
            f"repos/{REPO}/actions/runs/{run_id}/jobs?per_page=100",
        ]
    )
    if not isinstance(payload, dict) or not isinstance(payload.get("jobs"), list):
        raise SystemExit("rerun_starved_macos: jobs payload")
    jobs = payload["jobs"]
    annotations_by_job_id: dict = {}
    for job in non_success_jobs(jobs):
        if is_starved_macos_job(job) or not isinstance(job.get("id"), int):
            continue
        job_id = job["id"]
        anns = _gh_json(
            ["api", f"repos/{REPO}/check-runs/{job_id}/annotations"]
        )
        if isinstance(anns, list):
            annotations_by_job_id[job_id] = anns
    ok, reason = should_rerun(run, jobs, annotations_by_job_id)
    print(f"RERUN_DECISION rerun={str(ok).lower()} reason={reason}", flush=True)
    if not ok:
        return
    rerun = subprocess.run(
        ["gh", "run", "rerun", run_id, "--failed", "--repo", REPO],
        check=False,
    )
    if rerun.returncode != 0:
        raise SystemExit("rerun_starved_macos: gh run rerun failed")
    print(f"RERUN_OK run={run_id} attempt={attempt}", flush=True)


if __name__ == "__main__":
    main()
