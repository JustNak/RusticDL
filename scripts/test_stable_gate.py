"""Workflow-level test for the stable publish gate.

Checks that the `Require all OS builds to publish` step in
.github/workflows/stable-release.yml is wired to the right job results and runs
before every publish step, and replays its script over the full grid of OS
results, publish values and events.

Run: python3 -m unittest -v scripts/test_stable_gate.py
The workflow is read as text, so no YAML library is needed.
"""

import itertools
import os
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORKFLOW = os.path.join(ROOT, ".github", "workflows", "stable-release.yml")

GATE = "Require all OS builds to publish"
PUBLISH_STEPS = ("Confirm stable tag", "Write release notes", "Create GitHub Release")
EXPECTED_ENV = {
    "PUBLISH": "${{ needs.resolve.outputs.publish }}",
    "WIN_RESULT": "${{ needs.release-windows.result }}",
    "MACOS_RESULT": "${{ needs.release-macos.result }}",
    "LINUX_RESULT": "${{ needs.release-linux.result }}",
}
OS_RESULTS = ("success", "failure", "skipped", "cancelled")
PUBLISH_VALUES = ("true", "false")
EVENTS = ("push", "workflow_dispatch", "pull_request")


def indent_of(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def find_job(lines, job_id):
    """Return the lines of job `job_id` (jobs are two-space indented keys)."""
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
    """Split a job into steps; each step starts with '      - '."""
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


def block_after(step, key):
    """Lines nested under `key:` (e.g. env:, run:) inside a step."""
    for i, line in enumerate(step):
        if line.strip() in (f"{key}:", f"{key}: |"):
            base = indent_of(line)
            out = []
            for nxt in step[i + 1:]:
                if nxt.strip() and indent_of(nxt) <= base:
                    break
                out.append(nxt)
            return out
    return None


def parse_env(env_lines):
    env = {}
    for line in env_lines:
        if not line.strip():
            continue
        key, _, value = line.strip().partition(":")
        env[key.strip()] = value.strip()
    return env


class GateStep(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(WORKFLOW, encoding="utf-8") as fh:
            cls.lines = fh.read().split("\n")
        cls.steps = steps_of(find_job(cls.lines, "manifest"))
        cls.names = [step_name(s) for s in cls.steps]
        if GATE not in cls.names:
            raise AssertionError(f"step '{GATE}' not found in job manifest")
        cls.gate = cls.steps[cls.names.index(GATE)]

    def test_gate_env_bindings_are_exact(self):
        env_lines = block_after(self.gate, "env")
        self.assertIsNotNone(env_lines, "gate step has no env block")
        self.assertEqual(parse_env(env_lines), EXPECTED_ENV)
        # The event is read from the default GITHUB_EVENT_NAME, not from env.
        script = "\n".join(block_after(self.gate, "run") or [])
        self.assertIn('"$GITHUB_EVENT_NAME" = "pull_request"', script)

    def test_gate_has_no_expression_inside_run(self):
        script = "\n".join(block_after(self.gate, "run") or [])
        self.assertNotIn("${{", script)

    def test_gate_runs_before_every_publish_step(self):
        gate_at = self.names.index(GATE)
        for name in PUBLISH_STEPS:
            self.assertIn(name, self.names, f"step '{name}' not in job manifest")
            self.assertLess(gate_at, self.names.index(name), f"gate is after '{name}'")

    def test_gate_step_has_no_if_or_continue_on_error(self):
        for line in self.gate[1:]:
            key = line.strip().split(":", 1)[0]
            self.assertNotIn(key, ("if", "continue-on-error"))

    def run_gate(self, publish, event, win, mac, lin):
        script = "\n".join(
            line[10:] if line.startswith(" " * 10) else line
            for line in (block_after(self.gate, "run") or [])
        )
        env = dict(
            os.environ,
            PUBLISH=publish,
            GITHUB_EVENT_NAME=event,
            WIN_RESULT=win,
            MACOS_RESULT=mac,
            LINUX_RESULT=lin,
        )
        return subprocess.run(
            ["bash", "-c", script], env=env, capture_output=True, text=True
        )

    def test_full_grid(self):
        cases = 0
        for publish, event in itertools.product(PUBLISH_VALUES, EVENTS):
            for win, mac, lin in itertools.product(OS_RESULTS, repeat=3):
                cases += 1
                with self.subTest(publish=publish, event=event, win=win, mac=mac, lin=lin):
                    result = self.run_gate(publish, event, win, mac, lin)
                    dry_run = publish != "true" or event == "pull_request"
                    bad = [
                        f"{os_name}={value}"
                        for os_name, value in (("windows", win), ("macos", mac), ("linux", lin))
                        if value != "success"
                    ]
                    if dry_run:
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertEqual(
                            result.stdout,
                            f"ALL_OS_CHECK skipped publish={publish} event={event} (dry run)\n",
                        )
                    elif not bad:
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertEqual(
                            result.stdout,
                            "ALL_OS_CHECK ok windows=success macos=success linux=success\n",
                        )
                    else:
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertEqual(
                            result.stdout.splitlines()[0],
                            "PUBLISH_FAIL reason=os_build_failed " + " ".join(bad),
                        )
        self.assertEqual(cases, 2 * 3 * 4 ** 3)


if __name__ == "__main__":
    unittest.main()
