# CI reliability PR A — repro evidence

Re-checked 2026-12-30 with `gh run view` / `gh api` against `JustNak/RusticDL`. Commit assessed: `addfc77172ef704316d1c5e6df9b23c303f7d43d`.

## 1. Partial nightly became visible

**Run:** https://github.com/JustNak/RusticDL/actions/runs/51261758648

`gh run view 51261758648 --repo JustNak/RusticDL` (attempt 2):

| Job | Result | Duration |
| --- | --- | --- |
| Resolve nightly version | success | 10s |
| Build nightly (Windows) | success | 17m55s |
| Build nightly (Linux) | success | 8m6s |
| Build nightly (macOS) | **cancelled** (never acquired) | 15m1s |
| Publish nightly release | **success** | 11s |

Publish ran because `nightly.yml` used OR (`needs.release-windows.result == 'success' \|\| linux \|\| macos`). Download macOS assets was skipped; Create nightly GitHub Release still ran.

**Release:** `v0.4.0-nightly.20261223060237` — `gh release view` assets: Windows + Linux + extensions + `SHA256SUMS`. Missing `RusticDL-macos-arm64.dmg` and `RusticDL-macos-arm64.tar.gz`. Same shape: `v0.4.0-nightly.20261222155423`.

## 2. PR CI failed on that live latest nightly

**Job:** https://github.com/JustNak/RusticDL/actions/runs/51278415456/job/158399830931

`gh api repos/JustNak/RusticDL/actions/jobs/158399830931`: `Stable release checks`, conclusion `failure`, runner assigned (real check, not starvation). The step resolves `latest` and hits `RESOLVE_FAIL reason=nightly_missing_asset tag=v0.4.0-nightly.20261223060237 asset=RusticDL-macos-arm64.dmg`.

## 3. macOS job cancelled with no runner (900s queue)

**Job:** https://github.com/JustNak/RusticDL/actions/runs/51283540266/job/158416785202

`gh api repos/JustNak/RusticDL/actions/jobs/158416785202`:

- name: `Rust (macOS)`
- conclusion: `cancelled`
- `runner_name`: `""`, `runner_id`: `0`
- labels: `["macos-latest"]`
- started 2026-12-23T08:10:46Z, completed 2026-12-23T08:25:46Z (900s)

Annotations (`check-runs/158416785202/annotations`):

- `The job was not acquired by Runner of type hosted even after multiple attempts`
- `Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.`

Parent run https://github.com/JustNak/RusticDL/actions/runs/51283540266 conclusion `failure`, `run_attempt` 1. Other jobs succeeded; Stable release checks skipped (push).

## Contrast fixtures (rerun filter must not fire)

| Run | Unsuccessful jobs | Expect rerun? |
| --- | --- | --- |
| [50980415197](https://github.com/JustNak/RusticDL/actions/runs/50980415197) | `Rust (Windows)` failure with runner | no |
| [51250576786](https://github.com/JustNak/RusticDL/actions/runs/51250576786) | `Rust (macOS)` cancelled (no runner) **and** `Stable release dry run / Build release (macOS)` failure with runner | no |
| [51278415456](https://github.com/JustNak/RusticDL/actions/runs/51278415456) | `Stable release checks` failure with runner | no |
| [51255066494](https://github.com/JustNak/RusticDL/actions/runs/51255066494) attempt 2 | only `Stable release dry run / Build release (macOS)` cancelled, no runner | yes (`run_attempt` 2 &lt; 3) |

JSON copies live under `scripts/testdata/`.
