# Releases

## Continuous integration

GitHub Actions workflows live in `.github/workflows/`:

| Workflow | When it runs | What it does |
| --- | --- | --- |
| **CI** (`ci.yml`) | Push / PR to `master` | `cargo fmt` check, `clippy`, `test`, extension typecheck + build. Pull requests dry-run the stable release build against a pinned known-good nightly tag (`scripts/ci_nightly_pins.py`). Push to `master` resolves the live latest published nightly. |
| **Release** (`release.yml`) | Tag `v*` except `v*-nightly.*`, or **Run workflow** | Rebuild a commit that already has a published nightly, on Windows, macOS (arm64), and Linux, with Rust **1.89.0** and that commit's `Cargo.toml` version on all three. **Run workflow** takes `nightly_tag`, `version` (for example `0.4.0`), and `dry_run` (default **true**). A dry run uploads a manifest (commit, toolchain, and sha256 of each build) and leaves tags and releases unchanged. With `dry_run` off, the workflow tags `v<version>` on that nightly's commit and publishes a Stable release (`make_latest`). A pushed `vX.Y.Z` tag runs the workflow in that commit, which publishes only when that commit has a published nightly pre-release. |
| **Nightly** (`nightly.yml`) | Manual **Run workflow** only | Same unsigned Windows publish as Stable, plus the macOS arm64 bundle tarball (`RusticDL-macos-arm64.tar.gz`), the full Linux tarball (app + native host + updater + `install-linux.sh`), and **`SHA256SUMS`** (Linux + Windows + macOS), stamped `X.Y.Z-nightly.YYYYMMDDHHMMSS`, published as a GitHub **pre-release** (`make_latest: false`) for testing before a Stable cut. Skips when that commit already has a nightly. Publishes only when Windows, macOS, and Linux all succeed and every required asset is present. Keeps the last 14 nightlies except tags listed in `scripts/ci_nightly_pins.py`. |

To cut a new **stable** release from a published nightly:

1. Actions → **Release** → **Run workflow**
2. Set `nightly_tag` to an existing `vX.Y.Z-nightly.*` pre-release
3. Set `version` to the `Cargo.toml` version on that commit (for example `0.4.0`)
4. Leave `dry_run` on to build and upload the manifest only. Turn it off to tag `v<version>` on that commit and publish the Stable release.

Cut stable from a nightly at or after `bb574e0` (the merge of #222, which added the macOS drag-to-install DMG). Stable rebuilds that nightly's commit and its macOS manifest requires both `RusticDL-macos-arm64.tar.gz` and `RusticDL-macos-arm64.dmg`. The resolver step (`stable-release.py resolve`) therefore refuses a nightly whose release has no `RusticDL-macos-arm64.dmg` asset, before anything is built, with `RESOLVE_FAIL reason=nightly_missing_asset tag=<tag> asset=RusticDL-macos-arm64.dmg`. Pick a newer nightly in that case.

A nightly is published only when the Windows, macOS and Linux builds all succeed and `scripts/stable-release.py check-assets` finds every required asset (the per-OS upload names plus `SHA256SUMS`). A partial nightly is never created.

A stable release is published only when all three OS build jobs (Windows, macOS and Linux) succeed. If any of them fails, is cancelled or is skipped after the resolver passed, the publish job fails with `PUBLISH_FAIL reason=os_build_failed` naming each OS that did not succeed, and no release is created. If all three OS jobs fail, are cancelled or are skipped, the publish job is skipped entirely and no `PUBLISH_FAIL` line is printed; nothing is published in that case either. Dry runs are not affected and still write the manifest for the OS builds that succeeded.

Pushing a `vX.Y.Z` tag runs the release workflow stored in that commit. The run publishes when that commit has a published nightly pre-release, and stops when it does not.

When the workflow publishes, it builds the assets and attaches them to the GitHub Release.

To publish a **nightly** (when you want testers to try new work):

1. Actions → **Nightly** → **Run workflow**
2. Optionally check **Publish even if this commit already has a nightly**

The in-app updater on the Nightly channel follows tags matching `vX.Y.Z-nightly.*`. Stable still uses `/releases/latest`. Switching channels installs that stream’s current build even when its version number is lower.

GitHub Windows installers (`RusticDL-windows-x64-setup.exe` and the PE binaries inside) are **unsigned**. First run and in-app update may show SmartScreen (“Windows protected your PC”) and/or UAC. The updater still runs NSIS silently (`/S`); if Windows requires elevation it prompts via UAC instead of rejecting the file for lack of a signature. Local `scripts/package-windows.ps1` builds are likewise unsigned. Linux and macOS in-app updates **require** their archive line in **`SHA256SUMS`**. Windows in-app updates **verify** setup.exe when that file has a matching line, and still update if `SHA256SUMS` is missing or tarball-only (all current GitHub releases). ZIP hashes are not an in-app gate.

## Contributing / attribution

Issues and pull requests are welcome.

If you **fork, modify, redistribute, or ship** RusticDL (including commercial products), keep the MIT copyright notice and license text intact, and credit the original project:

- Project: **RusticDL**
- Author / maintainer: **[JustNak](https://github.com/JustNak)**
- Upstream: https://github.com/JustNak/RusticDL

That attribution requirement is part of the MIT license terms for this repository.
