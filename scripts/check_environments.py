#!/usr/bin/env python3
"""Check ``environments.json``: the oldest SDK version each environment accepts.

Each Polyester environment refuses SDK versions below its ``minimum`` and warns
below the latest release. The backend reads the minimums from this file on
``main``, so a change to it is a change to who can connect: it lands only by
pull request, and this check runs on every one.

The file holds exactly the environments ``devnet``, ``testnet`` and
``mainnet``, each an object with exactly one key, ``minimum``: ``null`` (no
minimum) or a version string in this SDK's own form.

    Go      a tag, SemVer with its leading v: v1.2.3, v1.2.4-devnet.<ts>
    Rust    a crate version, SemVer: 1.2.3, 1.2.4-devnet.<ts>
    Python  a PEP 440 version, normalized: 1.2.3, 1.2.4.dev<ts>

A testnet or mainnet minimum must be a stable release; a devnet minimum may
also be a devnet build. A version that is set must exist where users get it:
the Go tag on ``origin``, the crate on crates.io, the package on PyPI. That
lookup is the only network access, and runs only for a minimum that is set.

The SDK is detected from the repository root (``go.mod``, ``Cargo.toml`` or
``pyproject.toml``) unless ``--ecosystem`` names it. Exit status 0 when the
file is valid, 1 with one line per problem otherwise.

Only the Python standard library is used (Python 3.11 or later).
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tomllib
import urllib.error
import urllib.request
from collections.abc import Callable
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILE_NAME = "environments.json"
ENVIRONMENTS = ("devnet", "testnet", "mainnet")
# Environments whose minimum must be a stable release.
STABLE_ONLY = frozenset({"testnet", "mainnet"})
USER_AGENT = "polyester-sdk-environments-check"

# SemVer 2.0.0, as semver.org gives it.
_SEMVER = (
    r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-(?P<pre>(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)"
    r"(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?"
    r"(?:\+(?P<build>[0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?"
)
SEMVER = re.compile(rf"^{_SEMVER}$", re.ASCII)
GO_VERSION = re.compile(rf"^v{_SEMVER}$", re.ASCII)
# A PEP 440 public version in normalized form: the spelling PyPI lists.
PEP440 = re.compile(
    r"^(?:(0|[1-9]\d*)!)?(0|[1-9]\d*)(?:\.(0|[1-9]\d*))*"
    r"(?P<pre>(?:a|b|rc)(?:0|[1-9]\d*))?"
    r"(?:\.post(?:0|[1-9]\d*))?"
    r"(?P<dev>\.dev(?:0|[1-9]\d*))?$",
    re.ASCII,
)

FORMS = {
    "go": "a SemVer tag with its leading v, such as v1.2.3",
    "rust": "a SemVer crate version, such as 1.2.3",
    "python": "a normalized PEP 440 version, such as 1.2.3",
}

Lookup = Callable[[str], bool]


class RegistryError(Exception):
    """The registry could not say whether a version exists."""


def detect_ecosystem(root: Path) -> str:
    for marker, ecosystem in (
        ("go.mod", "go"),
        ("Cargo.toml", "rust"),
        ("pyproject.toml", "python"),
    ):
        if (root / marker).is_file():
            return ecosystem
    raise SystemExit(f"{root}: no go.mod, Cargo.toml or pyproject.toml; pass --ecosystem")


def version_problem(ecosystem: str, environment: str, version: str) -> str | None:
    """Why ``version`` cannot be ``environment``'s minimum, or None when it can."""
    pattern = {"go": GO_VERSION, "rust": SEMVER, "python": PEP440}[ecosystem]
    match = pattern.fullmatch(version)
    if match is None:
        return f"{environment}.minimum {version!r} is not {FORMS[ecosystem]}"
    groups = match.groupdict()
    if ecosystem == "go" and groups.get("build"):
        return f"{environment}.minimum {version!r}: a Go module version has no build metadata"
    unstable = any(groups.get(name) for name in ("pre", "build", "dev"))
    if environment in STABLE_ONLY and unstable:
        return f"{environment}.minimum {version!r} must be a stable release"
    return None


def _duplicate_free(pairs: list[tuple[str, object]]) -> dict[str, object]:
    seen: dict[str, object] = {}
    for key, value in pairs:
        if key in seen:
            raise ValueError(f"key {key!r} appears twice")
        seen[key] = value
    return seen


def check(text: str, ecosystem: str, exists: Lookup) -> list[str]:
    """Every problem with the file ``text``; empty when it is valid."""
    try:
        data = json.loads(text, object_pairs_hook=_duplicate_free)
    except ValueError as error:
        return [f"{FILE_NAME} is not valid JSON: {error}"]
    if not isinstance(data, dict):
        return [f"{FILE_NAME} must be an object of environments"]
    problems: list[str] = []
    missing = [name for name in ENVIRONMENTS if name not in data]
    extra = sorted(name for name in data if name not in ENVIRONMENTS)
    if missing:
        problems.append(f"missing environment(s): {', '.join(missing)}")
    if extra:
        problems.append(f"unknown environment(s): {', '.join(extra)}")
    for environment in ENVIRONMENTS:
        entry = data.get(environment)
        if environment not in data:
            continue
        if not isinstance(entry, dict):
            problems.append(f"{environment} must be an object with one key, minimum")
            continue
        if set(entry) != {"minimum"}:
            keys = ", ".join(sorted(entry)) or "none"
            problems.append(f"{environment} must have exactly one key, minimum (has: {keys})")
            if "minimum" not in entry:
                continue
        minimum = entry["minimum"]
        if minimum is None:
            continue
        if not isinstance(minimum, str):
            problems.append(f"{environment}.minimum must be null or a version string")
            continue
        problem = version_problem(ecosystem, environment, minimum)
        if problem is not None:
            problems.append(problem)
            continue
        try:
            if not exists(minimum):
                problems.append(
                    f"{environment}.minimum {minimum!r} is not released ({where(ecosystem)})"
                )
        except RegistryError as error:
            problems.append(f"{environment}.minimum {minimum!r}: {error}")
    return problems


def where(ecosystem: str) -> str:
    return {"go": "no such tag on origin", "rust": "not on crates.io", "python": "not on PyPI"}[
        ecosystem
    ]


# --------------------------------------------------------------------------- registry


def _http_status(url: str) -> tuple[int, bytes]:
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, b""
    except OSError as error:
        raise RegistryError(f"cannot reach {url}: {error}") from error


def registry_lookup(ecosystem: str, root: Path) -> Lookup:
    """Whether a version is released, as the SDK's users would install it."""
    if ecosystem == "python":
        name = tomllib.loads((root / "pyproject.toml").read_text())["project"]["name"]

        def on_pypi(version: str) -> bool:
            status, _ = _http_status(f"https://pypi.org/pypi/{name}/{version}/json")
            if status not in (200, 404):
                raise RegistryError(f"PyPI answered {status}")
            return status == 200

        return on_pypi
    if ecosystem == "rust":
        name = tomllib.loads((root / "Cargo.toml").read_text())["package"]["name"].lower()

        def on_crates_io(version: str) -> bool:
            if len(name) <= 2:
                path = f"{len(name)}/{name}"
            elif len(name) == 3:
                path = f"3/{name[0]}/{name}"
            else:
                path = f"{name[:2]}/{name[2:4]}/{name}"
            status, body = _http_status(f"https://index.crates.io/{path}")
            if status == 404:
                return False
            if status != 200:
                raise RegistryError(f"the crates.io index answered {status}")
            return any(
                json.loads(line).get("vers") == version
                for line in body.decode().splitlines()
                if line.strip()
            )

        return on_crates_io

    def tag_on_origin(version: str) -> bool:
        result = subprocess.run(
            ["git", "ls-remote", "--tags", "origin", f"refs/tags/{version}"],
            cwd=root,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise RegistryError(f"git ls-remote failed: {result.stderr.strip()}")
        return bool(result.stdout.strip())

    return tag_on_origin


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT, help="repository root")
    parser.add_argument("--file", type=Path, help=f"default: <root>/{FILE_NAME}")
    parser.add_argument(
        "--ecosystem", choices=sorted(FORMS), help="default: detected from the root"
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    path = args.file or root / FILE_NAME
    ecosystem = args.ecosystem or detect_ecosystem(root)
    try:
        text = path.read_text()
    except OSError as error:
        print(f"{path}: {error}", file=sys.stderr)
        return 1
    problems = check(text, ecosystem, registry_lookup(ecosystem, root))
    for problem in problems:
        print(f"{path.name}: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"ok: {path.name} is valid for the {ecosystem} SDK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
