#!/usr/bin/env python3
"""Resolve and record a RusticDL stable release.

Reads published GitHub releases and writes a local manifest. This process
never creates tags, releases, or workflow runs.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

NIGHTLY_TAG = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9A-Za-z.]+$")
STABLE_TAG = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+$")
VERSION = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
SHA = re.compile(r"^[0-9a-f]{40}$")
REPO_NAME = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
ARTIFACT_NAME = re.compile(r"^[A-Za-z0-9._-]+$")
RUSTC_PREFIX = "rustc 1.89.0 "
CARGO_PREFIX = "cargo 1.89.0 "
TOOLCHAIN = "1.89.0"

WINDOWS_ARTIFACTS = (
    "RusticDL-full-windows-x64.zip",
    "RusticDL-windows-x64-setup.exe",
    "RusticDL-windows-x64.zip",
    "extension-chromium.zip",
    "extension-firefox.zip",
)
LINUX_ARTIFACTS = (
    "RusticDL-linux-x64.tar.gz",
)
MACOS_ARTIFACTS = (
    "RusticDL-macos-arm64.dmg",
    "RusticDL-macos-arm64.tar.gz",
)
OS_ARTIFACTS = {
    "windows": WINDOWS_ARTIFACTS,
    "linux": LINUX_ARTIFACTS,
    "macos": MACOS_ARTIFACTS,
}
# Published GitHub Release names (nightly and stable). One list for the
# completeness check: per-OS upload names plus the merged SHA256SUMS file.
REQUIRED_RELEASE_ASSETS = WINDOWS_ARTIFACTS + LINUX_ARTIFACTS + MACOS_ARTIFACTS + (
    "SHA256SUMS",
)
# GNU SHA256SUMS lists these four only (zips are not hashed; docs/releases.md).
CHECKSUMMED_RELEASE_ASSETS = (
    "RusticDL-linux-x64.tar.gz",
    "RusticDL-windows-x64-setup.exe",
    "RusticDL-macos-arm64.tar.gz",
    "RusticDL-macos-arm64.dmg",
)
# GNU sha256sum text mode (two spaces) or binary mode (space + asterisk).
SHA256SUMS_LINE = re.compile(r"^([0-9a-f]{64}) [ *](.+)$")
OS_CHECKSUMMED_ASSET = {
    "windows": "RusticDL-windows-x64-setup.exe",
    "linux": "RusticDL-linux-x64.tar.gz",
    "macos": "RusticDL-macos-arm64.tar.gz",
}
OS_RUNNERS = {
    "windows": "windows-latest",
    "linux": "ubuntu-latest",
    "macos": "macos-latest",
}

API = "https://api.github.com"
TRANSIENT_STATUS = {429, 500, 502, 503, 504}


def fail(reason: str) -> None:
    print(f"RESOLVE_FAIL {reason}", flush=True)
    sys.exit(1)


def manifest_fail(reason: str) -> None:
    print(f"MANIFEST_FAIL {reason}", flush=True)
    sys.exit(1)


def repository() -> str:
    value = os.environ.get("GITHUB_REPOSITORY", "JustNak/RusticDL")
    if not REPO_NAME.fullmatch(value):
        fail("reason=bad_repository")
    return value


def token() -> str:
    return os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN") or ""


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ARG002
        return None


def github_request(path: str, accept: str) -> bytes | None:
    headers = {
        "Accept": accept,
        "User-Agent": "rusticdl-stable-release",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    secret = token()
    if secret:
        headers["Authorization"] = f"Bearer {secret}"
    opener = urllib.request.build_opener(_NoRedirect)
    last_status = 0
    for attempt in range(3):
        req = urllib.request.Request(API + path, headers=headers)
        try:
            with opener.open(req, timeout=30) as response:
                return response.read()
        except urllib.error.HTTPError as error:
            error.read()
            last_status = error.code
            if error.code == 404:
                return None
            if error.code in TRANSIENT_STATUS and attempt < 2:
                time.sleep(2 * (attempt + 1))
                continue
            fail(f"reason=github_api status={error.code}")
        except urllib.error.URLError:
            if attempt < 2:
                time.sleep(2 * (attempt + 1))
                continue
            fail("reason=github_api status=network")
    fail(f"reason=github_api status={last_status or 'network'}")


def request_json(path: str) -> Any | None:
    raw = github_request(path, "application/vnd.github+json")
    if raw is None:
        return None
    try:
        return json.loads(raw.decode("utf-8"))
    except (UnicodeError, json.JSONDecodeError):
        fail("reason=github_api status=parse")


def request_text(path: str) -> str | None:
    raw = github_request(path, "application/vnd.github.raw")
    if raw is None:
        return None
    if len(raw) > 1_000_000:
        fail("reason=cargo_toml_too_large")
    try:
        return raw.decode("utf-8")
    except UnicodeError:
        fail("reason=github_api status=parse")


def package_version(text: str) -> str:
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    match = re.search(r"(?m)^\[package\]\s*$", text)
    if not match:
        fail("reason=cargo_version_missing")
    rest = text[match.end() :]
    nxt = re.search(r"(?m)^\[", rest)
    block = rest[: nxt.start()] if nxt else rest
    version = re.search(r'(?m)^version\s*=\s*"([^"]+)"\s*$', block)
    if not version:
        fail("reason=cargo_version_missing")
    value = version.group(1)
    if not VERSION.fullmatch(value):
        fail(f"reason=cargo_version_invalid version={value}")
    return value


def write_outputs(pairs: dict[str, str]) -> None:
    path = os.environ.get("GITHUB_OUTPUT")
    if not path:
        return
    with open(path, "a", encoding="utf-8") as handle:
        for key, value in pairs.items():
            if not re.fullmatch(r"[A-Za-z0-9._-]+", key):
                fail("reason=unsafe_output")
            if not value or any(char in value for char in "\r\n"):
                fail("reason=unsafe_output")
            handle.write(f"{key}={value}\n")


def quoted_tag(tag: str) -> str:
    return urllib.parse.quote(tag, safe="")


def peel_tag(tag: str) -> tuple[str, str] | None:
    """Return (commit_sha, ref_object_sha), or None when the tag ref is absent."""
    ref = request_json(f"/repos/{repository()}/git/ref/tags/{quoted_tag(tag)}")
    if ref is None:
        return None
    if not isinstance(ref, dict):
        fail(f"reason=tag_peel_failed tag={tag}")
    obj = ref.get("object")
    if not isinstance(obj, dict):
        fail(f"reason=tag_peel_failed tag={tag}")
    obj_sha = str(obj.get("sha", "")).lower()
    obj_type = obj.get("type")
    if not SHA.fullmatch(obj_sha):
        fail(f"reason=tag_peel_failed tag={tag}")
    if obj_type == "commit":
        return obj_sha, obj_sha
    if obj_type != "tag":
        fail(f"reason=tag_peel_failed tag={tag}")
    tag_obj = request_json(f"/repos/{repository()}/git/tags/{obj_sha}")
    if not isinstance(tag_obj, dict):
        fail(f"reason=tag_peel_failed tag={tag}")
    if tag_obj.get("tag") != tag:
        fail(f"reason=tag_peel_failed tag={tag}")
    inner = tag_obj.get("object")
    if not isinstance(inner, dict) or inner.get("type") != "commit":
        fail(f"reason=tag_peel_failed tag={tag}")
    commit = str(inner.get("sha", "")).lower()
    if not SHA.fullmatch(commit):
        fail(f"reason=tag_peel_failed tag={tag}")
    return commit, obj_sha


def cargo_version_at(commit: str) -> str:
    text = request_text(
        f"/repos/{repository()}/contents/Cargo.toml?ref={commit}"
    )
    if text is None:
        fail(f"reason=cargo_version_missing sha={commit}")
    return package_version(text)


def is_published_nightly(release: Any) -> bool:
    if not isinstance(release, dict):
        return False
    if release.get("draft") is not False:
        return False
    if release.get("prerelease") is not True:
        return False
    published = release.get("published_at")
    if not isinstance(published, str) or not published:
        return False
    tag = release.get("tag_name")
    return isinstance(tag, str) and NIGHTLY_TAG.fullmatch(tag) is not None


def iter_releases() -> list[dict[str, Any]]:
    found: list[dict[str, Any]] = []
    for page in range(1, 21):
        data = request_json(
            f"/repos/{repository()}/releases?per_page=100&page={page}"
        )
        if data is None or not isinstance(data, list):
            fail("reason=github_api status=parse")
        if not data:
            return found
        for item in data:
            if isinstance(item, dict):
                found.append(item)
        if len(data) < 100:
            return found
    fail("reason=release_list_truncated")
    return found


def release_by_tag(tag: str) -> dict[str, Any] | None:
    data = request_json(f"/repos/{repository()}/releases/tags/{quoted_tag(tag)}")
    if data is None:
        return None
    if not isinstance(data, dict) or data.get("tag_name") != tag:
        fail(f"reason=nightly_not_found tag={tag}")
    return data


def require_target_commit(release: dict[str, Any], commit: str, tag: str) -> None:
    target = release.get("target_commitish")
    if isinstance(target, str) and SHA.fullmatch(target.lower()) and target.lower() != commit:
        fail(
            f"reason=nightly_target_mismatch tag={tag} target={target.lower()} sha={commit}"
        )


def git_cmd(args: list[str]) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    return subprocess.run(
        ["git", *args],
        check=False,
        capture_output=True,
        text=True,
        env=env,
    )


def _is_ancestor_of_master(sha: str) -> bool:
    """True only when git can prove sha is an ancestor of origin/master."""
    if git_cmd(["rev-parse", "--git-dir"]).returncode != 0:
        return False
    shallow = git_cmd(["rev-parse", "--is-shallow-repository"])
    if shallow.returncode != 0:
        return False
    if shallow.stdout.strip() == "true":
        fetched = git_cmd(
            [
                "fetch",
                "--no-tags",
                "--deepen=100000",
                "origin",
                "+refs/heads/master:refs/remotes/origin/master",
            ]
        )
    else:
        fetched = git_cmd(
            [
                "fetch",
                "--no-tags",
                "origin",
                "+refs/heads/master:refs/remotes/origin/master",
            ]
        )
    if fetched.returncode != 0:
        return False
    if git_cmd(["rev-parse", "--verify", "--quiet", "origin/master"]).returncode != 0:
        return False
    if git_cmd(["cat-file", "-e", f"{sha}^{{commit}}"]).returncode != 0:
        fetched_sha = git_cmd(["fetch", "--no-tags", "origin", sha])
        if fetched_sha.returncode != 0:
            return False
        if git_cmd(["cat-file", "-e", f"{sha}^{{commit}}"]).returncode != 0:
            return False
    return (
        git_cmd(["merge-base", "--is-ancestor", sha, "origin/master"]).returncode == 0
    )


def require_on_master(sha: str) -> None:
    shown = sha.lower()
    if not SHA.fullmatch(shown) or not _is_ancestor_of_master(shown):
        token_sha = shown if SHA.fullmatch(shown) else "invalid"
        fail(f"reason=sha_not_on_master sha={token_sha}")


def require_macos_assets(release: dict[str, Any], tag: str) -> None:
    """Refuse a nightly whose release lacks a macOS asset the stable build needs.

    Stable rebuilds the nightly commit, and the macOS manifest requires every
    name in MACOS_ARTIFACTS. A nightly older than the DMG would fail that job
    while the other OS jobs still publish, so refuse it here.
    """
    assets = release.get("assets")
    if not isinstance(assets, list):
        assets = []
    names = {item.get("name") for item in assets if isinstance(item, dict)}
    for name in MACOS_ARTIFACTS:
        if name not in names:
            fail(f"reason=nightly_missing_asset tag={tag} asset={name}")


def emit_ok(mode: str, sha: str, version: str, nightly_tag: str) -> None:
    require_on_master(sha)
    release_tag = f"v{version}"
    print(
        f"RESOLVE_OK sha={sha} version={version} nightly_tag={nightly_tag} release_tag={release_tag}",
        flush=True,
    )
    write_outputs(
        {
            "mode": mode,
            "sha": sha,
            "version": version,
            "nightly_tag": nightly_tag,
            "release_tag": release_tag,
        }
    )


def resolve_dispatch(nightly_tag: str, version: str) -> None:
    if not NIGHTLY_TAG.fullmatch(nightly_tag):
        fail(f"reason=nightly_not_found tag={nightly_tag}")
    if not VERSION.fullmatch(version):
        fail(f"reason=version_invalid version={version}")
    release = release_by_tag(nightly_tag)
    if release is None or not is_published_nightly(release):
        fail(f"reason=nightly_not_found tag={nightly_tag}")
    peeled = peel_tag(nightly_tag)
    if peeled is None:
        fail(f"reason=nightly_not_found tag={nightly_tag}")
    commit, _ref_sha = peeled
    require_target_commit(release, commit, nightly_tag)
    cargo_version = cargo_version_at(commit)
    prefix = f"v{cargo_version}-nightly."
    if not nightly_tag.startswith(prefix):
        fail(
            f"reason=nightly_tag_version_mismatch tag={nightly_tag} cargo_version={cargo_version}"
        )
    if cargo_version != version:
        fail(
            f"reason=version_mismatch tag={nightly_tag} cargo_version={cargo_version} input_version={version}"
        )
    require_macos_assets(release, nightly_tag)
    emit_ok("dispatch", commit, cargo_version, nightly_tag)


def resolve_tag(tag_name: str, tag_sha: str) -> None:
    if not STABLE_TAG.fullmatch(tag_name):
        fail(f"reason=tag_not_stable tag={tag_name}")
    supplied = tag_sha.lower()
    if not SHA.fullmatch(supplied):
        fail(f"reason=tag_sha_invalid tag={tag_name}")
    peeled = peel_tag(tag_name)
    if peeled is None:
        fail(f"reason=tag_not_found tag={tag_name}")
    commit, ref_sha = peeled
    if supplied not in {commit, ref_sha}:
        fail(
            f"reason=tag_sha_mismatch tag={tag_name} sha={supplied} commit={commit}"
        )
    matches: list[tuple[str, str, str, dict[str, Any]]] = []
    for release in iter_releases():
        if not is_published_nightly(release):
            continue
        tag = str(release["tag_name"])
        nightly = peel_tag(tag)
        if nightly is None:
            continue
        nightly_commit, _nightly_ref = nightly
        target = release.get("target_commitish")
        if (
            isinstance(target, str)
            and SHA.fullmatch(target.lower())
            and target.lower() != nightly_commit
        ):
            continue
        if nightly_commit == commit:
            published = str(release.get("published_at") or "")
            matches.append((published, tag, nightly_commit, release))
    if not matches:
        fail(f"reason=sha_has_no_nightly tag={tag_name} sha={commit}")
    matches.sort(key=lambda match: match[:3])
    _published, nightly_tag, _commit, nightly_release = matches[-1]
    cargo_version = cargo_version_at(commit)
    if tag_name != f"v{cargo_version}":
        fail(
            f"reason=tag_version_mismatch tag={tag_name} cargo_version={cargo_version} sha={commit}"
        )
    if not nightly_tag.startswith(f"v{cargo_version}-nightly."):
        fail(
            f"reason=nightly_tag_version_mismatch tag={nightly_tag} cargo_version={cargo_version}"
        )
    require_macos_assets(nightly_release, nightly_tag)
    emit_ok("tag", commit, cargo_version, nightly_tag)


def resolve_latest() -> None:
    candidates: list[tuple[str, str]] = []
    for release in iter_releases():
        if not is_published_nightly(release):
            continue
        tag = str(release["tag_name"])
        published = str(release.get("published_at") or "")
        candidates.append((published, tag))
    if not candidates:
        fail("reason=no_published_nightly")
    candidates.sort()
    _published, nightly_tag = candidates[-1]
    release = release_by_tag(nightly_tag)
    if release is None or not is_published_nightly(release):
        fail(f"reason=nightly_not_found tag={nightly_tag}")
    peeled = peel_tag(nightly_tag)
    if peeled is None:
        fail(f"reason=nightly_not_found tag={nightly_tag}")
    commit, _ref_sha = peeled
    require_target_commit(release, commit, nightly_tag)
    cargo_version = cargo_version_at(commit)
    if not nightly_tag.startswith(f"v{cargo_version}-nightly."):
        fail(
            f"reason=nightly_tag_version_mismatch tag={nightly_tag} cargo_version={cargo_version}"
        )
    require_macos_assets(release, nightly_tag)
    print(
        f"LATEST_NIGHTLY tag={nightly_tag} version={cargo_version} sha={commit}",
        flush=True,
    )
    emit_ok("dispatch", commit, cargo_version, nightly_tag)


def confirm_tag(tag: str, commit: str) -> None:
    if not STABLE_TAG.fullmatch(tag):
        fail(f"reason=not_stable_tag tag={tag}")
    commit = commit.lower()
    if not SHA.fullmatch(commit):
        fail(f"reason=tag_sha_invalid tag={tag}")
    peeled = peel_tag(tag)
    if peeled is None:
        print(f"TAG_ABSENT tag={tag} commit={commit}", flush=True)
        return
    tag_commit, _ref_sha = peeled
    if tag_commit != commit:
        print(
            f"PUBLISH_FAIL reason=tag_sha_mismatch tag={tag} tag_commit={tag_commit} build_commit={commit}",
            flush=True,
        )
        sys.exit(1)
    print(f"TAG_MATCH tag={tag} commit={commit}", flush=True)


def _step_summary(line: str) -> None:
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary:
        return
    with open(summary, "a", encoding="utf-8") as handle:
        handle.write(line + "\n")


def _predict_line(line: str, succeed: str) -> None:
    print(line, flush=True)
    _step_summary(line)
    write_outputs({"publish_would_succeed": succeed})


class TagLookupError(Exception):
    pass


def lookup_tag_commit(tag: str) -> str | None:
    """Peeled commit for refs/tags/<tag>, or None when the tag is absent.

    Uses git ls-remote only. Raises TagLookupError on any lookup problem.
    """
    if not STABLE_TAG.fullmatch(tag):
        raise TagLookupError("tag")
    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    try:
        result = subprocess.run(
            ["git", "ls-remote", "origin", f"refs/tags/{tag}", f"refs/tags/{tag}^{{}}"],
            check=False,
            capture_output=True,
            text=True,
            timeout=20,
            env=env,
        )
    except (subprocess.TimeoutExpired, OSError) as error:
        raise TagLookupError("ls-remote") from error
    if result.returncode != 0:
        raise TagLookupError("ls-remote")
    tag_sha = None
    peeled = None
    saw = False
    for raw in result.stdout.splitlines():
        line = raw.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) != 2:
            raise TagLookupError("parse")
        sha, ref = parts[0].lower(), parts[1]
        if not SHA.fullmatch(sha):
            raise TagLookupError("sha")
        if ref == f"refs/tags/{tag}":
            tag_sha = sha
            saw = True
        elif ref == f"refs/tags/{tag}^{{}}":
            peeled = sha
            saw = True
        else:
            raise TagLookupError("ref")
    if not saw:
        return None
    if peeled is not None:
        return peeled
    if tag_sha is not None:
        return tag_sha
    raise TagLookupError("empty")


def predict_tag(tag: str, nightly_sha: str) -> None:
    nightly_sha = nightly_sha.lower()
    if not SHA.fullmatch(nightly_sha):
        _predict_line("PUBLISH_PREDICT_FAIL reason=tag_lookup_error", "false")
        sys.exit(1)
    try:
        found = lookup_tag_commit(tag)
    except TagLookupError:
        _predict_line("PUBLISH_PREDICT_FAIL reason=tag_lookup_error", "false")
        sys.exit(1)
    if found is None or found == nightly_sha:
        _predict_line(f"PUBLISH_PREDICT_OK tag={tag}", "true")
        return
    _predict_line(
        "PUBLISH_PREDICT_FAIL reason=tag_exists_at_other_sha "
        f"tag={tag} tag_sha={found} nightly_sha={nightly_sha}",
        "false",
    )


def reject_digest_text(name: str, digest: str) -> None:
    if not re.fullmatch(r"[0-9a-f]{64}", digest) or len(set(digest)) == 1:
        manifest_fail(f"reason=invalid_digest file={name}")


def sha256_bytes(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_file(path: str) -> str:
    value = sha256_bytes(path)
    reject_digest_text(os.path.basename(path), value)
    return value


def require_file_digest(name: str, digest: str, path: str, *, require_file: bool) -> bool:
    reject_digest_text(name, digest)
    if not os.path.isfile(path):
        if require_file:
            manifest_fail(f"reason=invalid_digest file={name}")
        return False
    if sha256_bytes(path) != digest:
        manifest_fail(f"reason=invalid_digest file={name}")
    return True


def verify_sums(dist: str, sums_name: str, *, require_present: bool) -> list[str]:
    path = os.path.join(dist, sums_name)
    if not os.path.isfile(path):
        manifest_fail(f"reason=invalid_digest file={sums_name}")
    raw = open(path, encoding="utf-8").read().replace("\r\n", "\n").replace("\r", "\n")
    if raw == "" or not raw.endswith("\n"):
        manifest_fail(f"reason=invalid_digest file={sums_name}")
    checked: list[str] = []
    for line in raw.split("\n")[:-1]:
        if line == "":
            manifest_fail(f"reason=invalid_digest file={sums_name}")
        match = re.fullmatch(r"(\S+)\s+\*?(\S+)", line)
        if not match:
            manifest_fail(f"reason=invalid_digest file={sums_name}")
        digest, name = match.group(1), match.group(2)
        if name != os.path.basename(name) or not ARTIFACT_NAME.fullmatch(name):
            manifest_fail(f"reason=invalid_digest file={sums_name}")
        compared = require_file_digest(
            name,
            digest,
            os.path.join(dist, name),
            require_file=require_present,
        )
        if compared:
            checked.append(name)
    if require_present and not checked:
        manifest_fail(f"reason=invalid_digest file={sums_name}")
    return checked


def read_version_line(path: str, prefix: str, tool: str) -> str:
    text = open(path, encoding="utf-8").read().replace("\r\n", "\n").replace("\r", "\n")
    lines = [line for line in text.split("\n") if line]
    if len(lines) != 1 or not lines[0].startswith(prefix) or len(lines[0]) > 200:
        shown = lines[0] if lines else ""
        manifest_fail(f"reason=toolchain_mismatch tool={tool} value={shown}")
    return lines[0]


def head_commit() -> str:
    result = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        check=True,
        capture_output=True,
        text=True,
    )
    value = result.stdout.strip().lower()
    if not SHA.fullmatch(value):
        manifest_fail(f"reason=commit_mismatch head={value}")
    return value


def write_manifest(args: argparse.Namespace) -> None:
    os_name = args.os
    if os_name not in OS_ARTIFACTS:
        manifest_fail(f"reason=bad_os os={os_name}")
    if args.runner != OS_RUNNERS[os_name]:
        manifest_fail(f"reason=bad_runner runner={args.runner}")
    expected_commit = args.commit.lower()
    if not SHA.fullmatch(expected_commit):
        manifest_fail("reason=commit_invalid")
    if not VERSION.fullmatch(args.version):
        manifest_fail(f"reason=version_invalid version={args.version}")
    head = head_commit()
    if head != expected_commit:
        manifest_fail(f"reason=commit_mismatch head={head} expected={expected_commit}")
    cargo_text = open("Cargo.toml", encoding="utf-8").read()
    cargo_version = package_version(cargo_text)
    if cargo_version != args.version:
        manifest_fail(
            f"reason=version_mismatch cargo_version={cargo_version} expected={args.version}"
        )
    env_version = os.environ.get("RUSTICDL_VERSION", "")
    if env_version != args.version:
        manifest_fail(
            f"reason=env_version_mismatch env={env_version} expected={args.version}"
        )
    rustc_line = read_version_line(args.rustc_file, RUSTC_PREFIX, "rustc")
    cargo_line = read_version_line(args.cargo_file, CARGO_PREFIX, "cargo")
    expected = OS_ARTIFACTS[os_name]
    chosen = args.artifact if args.artifact else list(expected)
    if set(chosen) != set(expected) or len(chosen) != len(expected):
        manifest_fail("reason=artifact_set_mismatch")
    prefix = f"build.{os_name}"
    lines = [
        f"{prefix}.runner={args.runner}",
        f"{prefix}.commit={head}",
        f"{prefix}.rustc={rustc_line}",
        f"{prefix}.cargo={cargo_line}",
        f"{prefix}.rusticdl_version={env_version}",
    ]
    for name in expected:
        if not ARTIFACT_NAME.fullmatch(name):
            manifest_fail(f"reason=bad_artifact_name name={name}")
        path = os.path.join(args.dist, name)
        if not os.path.isfile(path):
            manifest_fail(f"reason=missing_artifact name={name}")
        lines.append(f"{prefix}.sha256.{name}={sha256_file(path)}")
    if os_name == "windows":
        verify_sums(args.dist, "SHA256SUMS.windows", require_present=True)
    elif os_name == "macos":
        verify_sums(args.dist, "SHA256SUMS.macos", require_present=True)
    else:
        verify_sums(args.dist, "SHA256SUMS.linux", require_present=True)
    lines.sort()
    text = "\n".join(lines) + "\n"
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)
    print(text, end="", flush=True)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write(f"## Build manifest ({os_name})\n\n```text\n{text}```\n")


def parse_fragment(path: str, os_name: str) -> dict[str, str]:
    raw = open(path, encoding="utf-8").read().replace("\r\n", "\n").replace("\r", "\n")
    if not raw.endswith("\n") or raw.endswith("\n\n"):
        manifest_fail(f"reason=fragment_format os={os_name}")
    values: dict[str, str] = {}
    prefix = f"build.{os_name}."
    for line in raw.split("\n")[:-1]:
        if not line.startswith(prefix) or line.count("=") < 1:
            manifest_fail(f"reason=fragment_format os={os_name}")
        key, value = line.split("=", 1)
        if key in values or not value or any(char in value for char in "\r\n"):
            manifest_fail(f"reason=fragment_format os={os_name}")
        values[key] = value
    return values


def parse_sums_file(path: str) -> dict[str, str]:
    sums_name = os.path.basename(path)
    if not os.path.isfile(path):
        manifest_fail(f"reason=invalid_digest file={sums_name}")
    raw = open(path, encoding="utf-8").read().replace("\r\n", "\n").replace("\r", "\n")
    if raw == "" or not raw.endswith("\n"):
        manifest_fail(f"reason=invalid_digest file={sums_name}")
    parsed: dict[str, str] = {}
    for line in raw.split("\n")[:-1]:
        if line == "":
            manifest_fail(f"reason=invalid_digest file={sums_name}")
        match = re.fullmatch(r"(\S+)\s+\*?(\S+)", line)
        if not match:
            manifest_fail(f"reason=invalid_digest file={sums_name}")
        digest, name = match.group(1), match.group(2)
        if name != os.path.basename(name) or not ARTIFACT_NAME.fullmatch(name):
            manifest_fail(f"reason=invalid_digest file={sums_name}")
        reject_digest_text(name, digest)
        if name in parsed:
            manifest_fail(f"reason=duplicate_digest file={name}")
        parsed[name] = digest
    if not parsed:
        manifest_fail(f"reason=invalid_digest file={sums_name}")
    return parsed


def merge_manifest(args: argparse.Namespace) -> None:
    dry_run = args.dry_run
    publish = args.publish
    mode = args.mode
    version = args.version
    release_tag = args.release_tag
    nightly_tag = args.nightly_tag
    commit = args.commit.lower()
    if dry_run not in {"true", "false"} or publish not in {"true", "false"}:
        manifest_fail("reason=gate_invalid")
    if dry_run == "true" and publish == "true":
        manifest_fail("reason=dry_run_conflicts_with_publish")
    if os.environ.get("GITHUB_EVENT_NAME") == "pull_request" and dry_run != "true":
        manifest_fail("reason=pull_request_must_dry_run")
    if mode not in {"dispatch", "tag"}:
        manifest_fail(f"reason=mode_invalid mode={mode}")
    if not VERSION.fullmatch(version) or release_tag != f"v{version}":
        manifest_fail("reason=version_invalid")
    if not NIGHTLY_TAG.fullmatch(nightly_tag) or not nightly_tag.startswith(
        f"v{version}-nightly."
    ):
        manifest_fail("reason=nightly_tag_invalid")
    if not SHA.fullmatch(commit):
        manifest_fail("reason=commit_invalid")

    if args.os:
        expected_oses: list[str] = []
        for os_name in args.os:
            if os_name not in OS_ARTIFACTS:
                manifest_fail(f"reason=bad_os os={os_name}")
            if os_name not in expected_oses:
                expected_oses.append(os_name)
    else:
        expected_oses = list(OS_ARTIFACTS.keys())
    if not expected_oses:
        manifest_fail("reason=missing_fragment")

    fragments: dict[str, dict[str, str]] = {}
    build_lines: list[str] = []
    for os_name in expected_oses:
        artifacts = OS_ARTIFACTS[os_name]
        path = os.path.join(args.fragments, f"fragment-{os_name}.txt")
        if not os.path.isfile(path):
            manifest_fail(f"reason=missing_fragment os={os_name}")
        values = parse_fragment(path, os_name)
        prefix = f"build.{os_name}"
        required = {
            f"{prefix}.runner": OS_RUNNERS[os_name],
            f"{prefix}.commit": commit,
            f"{prefix}.rusticdl_version": version,
        }
        for key, expected in required.items():
            if values.get(key) != expected:
                manifest_fail(f"reason=fragment_mismatch key={key}")
        rustc_line = values.get(f"{prefix}.rustc", "")
        cargo_line = values.get(f"{prefix}.cargo", "")
        if not rustc_line.startswith(RUSTC_PREFIX) or not cargo_line.startswith(CARGO_PREFIX):
            manifest_fail(f"reason=toolchain_mismatch os={os_name}")
        expected_keys = set(required) | {f"{prefix}.rustc", f"{prefix}.cargo"}
        for name in artifacts:
            key = f"{prefix}.sha256.{name}"
            digest = values.get(key, "")
            if not digest:
                manifest_fail(f"reason=missing_artifact name={name}")
            reject_digest_text(name, digest)
            expected_keys.add(key)
        if set(values) != expected_keys:
            manifest_fail(f"reason=fragment_keys os={os_name}")
        fragments[os_name] = values
        for key in sorted(values):
            build_lines.append(f"{key}={values[key]}")

    if args.sums:
        sums = parse_sums_file(args.sums)
        for os_name in expected_oses:
            asset = OS_CHECKSUMMED_ASSET[os_name]
            expected_digest = fragments[os_name][f"build.{os_name}.sha256.{asset}"]
            if sums.get(asset) != expected_digest:
                manifest_fail(f"reason=sums_mismatch file={asset}")
        build_lines.append(f"release.sha256.SHA256SUMS={sha256_file(args.sums)}")

    build_lines.sort()
    if len(fragments) != len(expected_oses):
        manifest_fail("reason=missing_fragment")
    header = [
        f"dry_run={dry_run}",
        f"publish={publish}",
        f"mode={mode}",
        f"version={version}",
        f"release_tag={release_tag}",
        f"nightly_tag={nightly_tag}",
        f"commit={commit}",
        f"toolchain={TOOLCHAIN}",
    ]
    text = "\n".join(header + build_lines) + "\n"
    with open(args.out, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)
    print("MANIFEST_BEGIN", flush=True)
    print(text, end="", flush=True)
    print("MANIFEST_END", flush=True)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write("## Stable release manifest\n\n```text\n")
            handle.write(text)
            handle.write("```\n")


def missing_release_assets(present: set[str]) -> tuple[str, ...]:
    return tuple(name for name in REQUIRED_RELEASE_ASSETS if name not in present)


def _publish_fail(reason: str) -> None:
    print(f"PUBLISH_FAIL {reason}", flush=True)
    sys.exit(1)


def _named_reasons(reason: str, names: tuple[str, ...]) -> str:
    return reason + " " + " ".join(f"name={name}" for name in names)


def parse_sha256sums_names(text: str) -> tuple[str, ...] | None:
    """Hashed filenames from a GNU SHA256SUMS file, or None if any line is invalid."""
    raw = text.replace("\r\n", "\n").replace("\r", "\n")
    lines = raw.split("\n")
    if lines and lines[-1] == "":
        lines = lines[:-1]
    names: list[str] = []
    for line in lines:
        match = SHA256SUMS_LINE.fullmatch(line)
        if not match:
            return None
        names.append(match.group(2))
    return tuple(names)


def check_release_assets(directory: str) -> None:
    """Fail closed unless publish-assets is exactly the required files plus a complete SHA256SUMS."""
    if not os.path.isdir(directory):
        _publish_fail(f"reason=assets_dir path={directory}")
    entries = tuple(sorted(os.listdir(directory)))
    extra = tuple(name for name in entries if name not in REQUIRED_RELEASE_ASSETS)
    if extra:
        _publish_fail(_named_reasons("reason=unexpected_asset", extra))
    present = {
        name
        for name in entries
        if os.path.isfile(os.path.join(directory, name))
    }
    missing = missing_release_assets(present)
    if missing:
        _publish_fail(_named_reasons("reason=missing_asset", missing))
    sums_path = os.path.join(directory, "SHA256SUMS")
    with open(sums_path, encoding="utf-8") as handle:
        parsed = parse_sha256sums_names(handle.read())
    if parsed is None:
        _publish_fail("reason=invalid_sum file=SHA256SUMS")
    counts: dict[str, int] = {}
    for name in parsed:
        counts[name] = counts.get(name, 0) + 1
    unexpected_sum = tuple(
        name for name in parsed if name not in CHECKSUMMED_RELEASE_ASSETS
    )
    if unexpected_sum:
        _publish_fail(
            _named_reasons("reason=unexpected_sum", tuple(dict.fromkeys(unexpected_sum)))
        )
    duplicate_sum = tuple(
        name for name in CHECKSUMMED_RELEASE_ASSETS if counts.get(name, 0) > 1
    )
    if duplicate_sum:
        _publish_fail(_named_reasons("reason=duplicate_sum", duplicate_sum))
    missing_sum = tuple(
        name for name in CHECKSUMMED_RELEASE_ASSETS if counts.get(name, 0) != 1
    )
    if missing_sum:
        _publish_fail(_named_reasons("reason=missing_sum", missing_sum))
    print("ASSETS_OK " + " ".join(REQUIRED_RELEASE_ASSETS), flush=True)


def publish_gate(dry_run: str, publish: str, release_tag: str, commit: str) -> None:
    result = git_cmd(["rev-parse", "HEAD"])
    head = result.stdout.strip() if result.returncode == 0 else ""
    if result.returncode != 0 or head != commit:
        manifest_fail(f"reason=commit_mismatch head={head} expected={commit}")
    version = os.environ.get("RUSTICDL_VERSION", "")
    print(f"VERSION_SOURCE rusticdl_version={version} commit={commit}", flush=True)
    if publish == "true":
        print(
            f"PUBLISH_SCHEDULED dry_run={dry_run} publish={publish} release_tag={release_tag} commit={commit}",
            flush=True,
        )
    else:
        print(
            f"PUBLISH_SKIPPED dry_run={dry_run} publish={publish} release_tag={release_tag} commit={commit}",
            flush=True,
        )
    if dry_run not in {"true", "false"}:
        print(f"REFUSING_PUBLISH dry_run={dry_run} publish={publish}", flush=True)
        sys.exit(1)
    if publish == "true" and dry_run != "false":
        print(f"REFUSING_PUBLISH dry_run={dry_run} publish={publish}", flush=True)
        sys.exit(1)
    if publish == "true" and os.environ.get("GITHUB_EVENT_NAME") == "pull_request":
        print("REFUSING_PUBLISH event=pull_request", flush=True)
        sys.exit(1)


def _tool_version(tool: str) -> str:
    result = subprocess.run([tool, "-V"], check=False, capture_output=True, text=True)
    text = result.stdout.replace("\r\n", "\n").replace("\r", "\n")
    parts = [part for part in text.split("\n") if part]
    if result.returncode != 0 or len(parts) != 1:
        shown = parts[0] if parts else ""
        manifest_fail(f"reason=toolchain_mismatch tool={tool} value={shown}")
    return parts[0]


def record_toolchain(rustc_file: str, cargo_file: str) -> None:
    rustc_line = _tool_version("rustc")
    cargo_line = _tool_version("cargo")
    for path, line in ((rustc_file, rustc_line), (cargo_file, cargo_line)):
        with open(path, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(line + "\n")
    if not rustc_line.startswith(RUSTC_PREFIX):
        manifest_fail(f"reason=toolchain_mismatch tool=rustc value={rustc_line}")
    if not cargo_line.startswith(CARGO_PREFIX):
        manifest_fail(f"reason=toolchain_mismatch tool=cargo value={cargo_line}")
    print(f"TOOLCHAIN rustc={rustc_line}", flush=True)
    print(f"TOOLCHAIN cargo={cargo_line}", flush=True)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    resolve = sub.add_parser("resolve")
    resolve_sub = resolve.add_subparsers(dest="mode", required=True)
    dispatch = resolve_sub.add_parser("dispatch")
    dispatch.add_argument("--nightly-tag", required=True)
    dispatch.add_argument("--version", required=True)
    tag = resolve_sub.add_parser("tag")
    tag.add_argument("--tag-name", required=True)
    tag.add_argument("--tag-sha", required=True)
    resolve_sub.add_parser("latest")

    confirm = sub.add_parser("confirm-tag")
    confirm.add_argument("--tag", required=True)
    confirm.add_argument("--commit", required=True)

    master = sub.add_parser("check-master")
    master.add_argument("--sha", required=True)

    predict = sub.add_parser("predict-tag")
    predict.add_argument("--tag", required=True)
    predict.add_argument("--nightly-sha", required=True)

    sums = sub.add_parser("verify-sums")
    sums.add_argument("--dist", required=True)
    sums.add_argument("--sums", default="SHA256SUMS")
    sums.add_argument("--allow-missing", action="store_true")

    gate = sub.add_parser("publish-gate")
    gate.add_argument("--dry-run", required=True)
    gate.add_argument("--publish", required=True)
    gate.add_argument("--release-tag", required=True)
    gate.add_argument("--commit", required=True)

    toolchain = sub.add_parser("record-toolchain")
    toolchain.add_argument("--rustc-file", required=True)
    toolchain.add_argument("--cargo-file", required=True)

    manifest = sub.add_parser("manifest")
    manifest.add_argument("--os", required=True, choices=("windows", "linux", "macos"))
    manifest.add_argument("--runner", required=True)
    manifest.add_argument("--commit", required=True)
    manifest.add_argument("--version", required=True)
    manifest.add_argument("--rustc-file", required=True)
    manifest.add_argument("--cargo-file", required=True)
    manifest.add_argument("--dist", required=True)
    manifest.add_argument("--out", required=True)
    manifest.add_argument("--artifact", action="append")

    merge = sub.add_parser("merge")
    merge.add_argument("--fragments", required=True)
    merge.add_argument("--out", required=True)
    merge.add_argument("--dry-run", required=True)
    merge.add_argument("--publish", required=True)
    merge.add_argument("--mode", required=True)
    merge.add_argument("--version", required=True)
    merge.add_argument("--release-tag", required=True)
    merge.add_argument("--nightly-tag", required=True)
    merge.add_argument("--commit", required=True)
    merge.add_argument("--os", action="append", choices=("windows", "linux", "macos"))
    merge.add_argument("--sums")

    assets = sub.add_parser("check-assets")
    assets.add_argument("--dir", required=True)
    return parser


def main(argv: list[str]) -> None:
    args = build_parser().parse_args(argv)
    if args.command == "resolve" and args.mode == "dispatch":
        resolve_dispatch(args.nightly_tag, args.version)
    elif args.command == "resolve" and args.mode == "latest":
        resolve_latest()
    elif args.command == "resolve" and args.mode == "tag":
        resolve_tag(args.tag_name, args.tag_sha)
    elif args.command == "confirm-tag":
        confirm_tag(args.tag, args.commit)
    elif args.command == "check-master":
        require_on_master(args.sha.lower())
    elif args.command == "predict-tag":
        predict_tag(args.tag, args.nightly_sha)
    elif args.command == "verify-sums":
        checked = verify_sums(
            args.dist,
            args.sums,
            require_present=not args.allow_missing,
        )
        if not checked:
            manifest_fail(f"reason=invalid_digest file={args.sums}")
        for name in checked:
            print(f"DIGEST_OK file={name}", flush=True)
    elif args.command == "publish-gate":
        publish_gate(args.dry_run, args.publish, args.release_tag, args.commit)
    elif args.command == "record-toolchain":
        record_toolchain(args.rustc_file, args.cargo_file)
    elif args.command == "manifest":
        write_manifest(args)
    elif args.command == "merge":
        merge_manifest(args)
    elif args.command == "check-assets":
        check_release_assets(args.dir)
    else:
        fail("reason=bad_command")


if __name__ == "__main__":
    main(sys.argv[1:])
