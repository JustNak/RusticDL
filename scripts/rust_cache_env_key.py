#!/usr/bin/env python3
"""Replicate Swatinem/rust-cache v2 env hashing (src/config.ts).

rust-cache always hashes non-empty env vars whose names start with
CARGO, CC, CFLAGS, CXX, CMAKE, or RUST. `env-vars` only *adds* prefixes,
so it cannot drop RUSTICDL_VERSION. CI blanks that var on the cache step
by overriding it to a constant; this script proves two version stamps
then share one env digest.
"""

from __future__ import annotations

import hashlib
import os
import sys

PREFIXES = ("CARGO", "CC", "CFLAGS", "CXX", "CMAKE", "RUST")
HASH_LENGTH = 8
CACHE_STEP_VERSION = "cache-key"


def considered_env(env: dict[str, str]) -> list[str]:
    keys = [k for k, v in env.items() if v and any(k.startswith(p) for p in PREFIXES)]
    keys.sort()
    return keys


def env_digest(env: dict[str, str]) -> str:
    hasher = hashlib.sha1()
    for key in sorted(env):
        value = env[key]
        if value and any(key.startswith(p) for p in PREFIXES):
            hasher.update(f"{key}={value}".encode())
    return hasher.hexdigest()[:HASH_LENGTH]


def with_version(env: dict[str, str], version: str) -> dict[str, str]:
    out = dict(env)
    out["RUSTICDL_VERSION"] = version
    return out


def cache_step_env(env: dict[str, str]) -> dict[str, str]:
    return with_version(env, CACHE_STEP_VERSION)


def prove(env: dict[str, str] | None = None) -> None:
    base = dict(os.environ if env is None else env)
    a = with_version(base, "0.4.0-nightly.aaa")
    b = with_version(base, "0.4.0-nightly.bbb")
    default_a = env_digest(a)
    default_b = env_digest(b)
    cache_a = env_digest(cache_step_env(a))
    cache_b = env_digest(cache_step_env(b))
    print(f"default_key version_a={default_a}")
    print(f"default_key version_b={default_b}")
    print(f"cache_step_key version_a={cache_a}")
    print(f"cache_step_key version_b={cache_b}")
    print("considered_cache_step=" + ",".join(considered_env(cache_step_env(a))))
    if default_a == default_b:
        raise SystemExit("default rust-cache env digest must change with RUSTICDL_VERSION")
    if cache_a != cache_b:
        raise SystemExit("cache-step env digest must be identical across RUSTICDL_VERSION values")
    print("RUST_CACHE_ENV_KEY_STABLE")


def main(argv: list[str]) -> int:
    if argv[1:] == ["--prove"]:
        prove()
        return 0
    if argv[1:]:
        print("usage: rust_cache_env_key.py [--prove]", file=sys.stderr)
        return 2
    digest = env_digest(dict(os.environ))
    print("digest=" + digest)
    for key in considered_env(dict(os.environ)):
        print(key)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
