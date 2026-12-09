#!/usr/bin/env python3
"""Write or check testdata/rpc_auth.tsv from the contract's descriptor set.

The table lists every RPC the generated Connect clients send (src/gen/connect)
with how a client authenticates it, read from the contract's method options:
``(polyester.api.public)`` and ``(polyester.api.authentication_methods)``.
It is written from the published contract's public FileDescriptorSet
(``descriptor/public.pb`` of polyester-proto), the one ``manifest.json`` pins
by ``publicDescriptorSha256``, and names that descriptor's SHA-256 in its
header. The repository does not keep the descriptor.

Usage:
  python3 scripts/gen_rpc_auth.py --descriptor <polyester-proto>/descriptor/public.pb
      With a contract update, after src/gen and manifest.json: rewrites the
      table from the descriptor manifest.json pins.
  python3 scripts/gen_rpc_auth.py --check
      Fails when the table names another descriptor than manifest.json pins:
      the contract changed and the table was not rewritten. CI runs this.
  python3 scripts/gen_rpc_auth.py --check --descriptor <polyester-proto>/descriptor/public.pb
      The full check, wherever the descriptor is at hand: also fails when the
      descriptor is not the pinned one or the table differs from it.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# Paths relative to the repository root.
TABLE = Path("testdata/rpc_auth.tsv")
MANIFEST = Path("manifest.json")
CONNECT = Path("src/gen/connect")

# google.protobuf.MethodOptions extensions in polyester/api/options.proto.
PUBLIC_FIELD = 50001
AUTHENTICATION_METHODS_FIELD = 50004
# polyester.api.AuthenticationMethod values.
SESSION_TOKEN = 1
API_KEY = 2
BROKER_API_KEY = 3
ADMIN_API_KEY = 4
# An RPC that names no authentication_methods accepts a session or an API key.
DEFAULT_METHODS = frozenset({SESSION_TOKEN, API_KEY})

HEADER = """\
# Every RPC of the public contract and how a client authenticates it, from
# the contract's method options: `(polyester.api.public)` and
# `(polyester.api.authentication_methods)` (an RPC naming none accepts a
# session or an API key).
# - `public`: marked public. The SDK sends it unsigned, and a client without
#   an API key can call it.
# - `signed`: an account API key is accepted. The SDK signs the ones it wraps
#   with the API key and refuses them without one before sending.
# - `session`: a session only. The API refuses every API key, and the SDK,
#   which authenticates only with an account API key, refuses each one
#   before sending (`Error::SessionRequired`); `src/transport/session_only.rs`
#   lists them.
# - `admin`: a session, or an admin API key of the main account; the API
#   refuses every other API key. The SDK signs it with its API key.
# - `broker`: a QuickSwap broker key (some also accept a session), sent as a
#   bearer token. The API refuses every account API key.
# Every class but `public` needs credentials, and the SDK signs every one but
# `session` with its API key.
# The table is written from the contract's descriptor, named by its SHA-256
# below, which must be the one `manifest.json` pins:
# `python3 scripts/gen_rpc_auth.py --check` fails when it is not. With a
# contract update, rewrite it with
# `python3 scripts/gen_rpc_auth.py --descriptor <polyester-proto>/descriptor/public.pb`.
# Guard tests read the generated Connect clients and the service wrappers:
# they fail when the contract gains or loses an RPC not reflected here, when
# a wrapper signs a `public` RPC or sends any other one unsigned, and when a
# keyless client cannot send every public read.
"""
SHA_PREFIX = "# descriptor-sha256: "
COLUMNS = "procedure\taccess\n"


class DescriptorError(ValueError):
    pass


def _varint(data: bytes, at: int) -> tuple[int, int]:
    value = shift = 0
    while True:
        if at >= len(data):
            raise DescriptorError("truncated varint")
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, at
        shift += 7
        if shift > 63:
            raise DescriptorError("varint too long")


def _fields(data: bytes):
    """(field number, wire type, value) of each field of a message: an int
    for a varint, bytes for a length-delimited field; fixed-width fields are
    skipped."""
    at = 0
    while at < len(data):
        key, at = _varint(data, at)
        number, wire = key >> 3, key & 7
        if wire == 0:
            value, at = _varint(data, at)
            yield number, wire, value
        elif wire == 2:
            size, at = _varint(data, at)
            if at + size > len(data):
                raise DescriptorError("truncated field")
            yield number, wire, data[at : at + size]
            at += size
        elif wire == 1:
            at += 8
        elif wire == 5:
            at += 4
        else:
            raise DescriptorError(f"unsupported wire type {wire}")


def _method_auth(options: bytes) -> tuple[bool, frozenset[int] | None]:
    """Whether a method is public, and the authentication methods it names
    (None when it names none)."""
    public = False
    methods: set[int] = set()
    named = False
    for number, wire, value in _fields(options):
        if number == PUBLIC_FIELD and wire == 0:
            public = bool(value)
        elif number == AUTHENTICATION_METHODS_FIELD:
            named = True
            if wire == 0:
                methods.add(value)
            else:
                at = 0
                while at < len(value):
                    item, at = _varint(value, at)
                    methods.add(item)
    return public, frozenset(methods) if named else None


def contract_access(descriptor: bytes) -> dict[str, str]:
    """Every RPC of a FileDescriptorSet and its access class."""
    out: dict[str, str] = {}
    for number, _, file in _fields(descriptor):
        if number != 1:
            continue
        package = ""
        services: list[bytes] = []
        for field, _, value in _fields(file):
            if field == 2:
                package = value.decode()
            elif field == 6:
                services.append(value)
        for service in services:
            name = ""
            methods: list[bytes] = []
            for field, _, value in _fields(service):
                if field == 1:
                    name = value.decode()
                elif field == 2:
                    methods.append(value)
            for method in methods:
                rpc = ""
                options = b""
                for field, _, value in _fields(method):
                    if field == 1:
                        rpc = value.decode()
                    elif field == 4:
                        options = value
                prefix = f"{package}." if package else ""
                procedure = f"/{prefix}{name}/{rpc}"
                out[procedure] = access_class(procedure, *_method_auth(options))
    return out


def access_class(procedure: str, public: bool, methods: frozenset[int] | None) -> str:
    """The access class of an RPC from its method options."""
    if public:
        return "public"
    accepted = DEFAULT_METHODS if methods is None else methods
    if API_KEY in accepted:
        return "signed"
    if BROKER_API_KEY in accepted:
        return "broker"
    if ADMIN_API_KEY in accepted:
        return "admin"
    if accepted == {SESSION_TOKEN}:
        return "session"
    raise DescriptorError(f"{procedure}: no class for authentication methods {sorted(accepted)}")


def generated_procedures(root: Path) -> set[str]:
    """The procedures the generated Connect clients send."""
    out: set[str] = set()
    for path in sorted((root / CONNECT).glob("*.rs")):
        out.update(re.findall(r"Sends a request to (/[\w.]+/\w+)\.", path.read_text()))
    return out


def render(access: dict[str, str], procedures: set[str], sha256: str) -> str:
    """The table of `procedures`, written from the descriptor with SHA-256
    `sha256`."""
    missing = sorted(procedures - access.keys())
    if missing:
        raise DescriptorError(f"not in the descriptor: {missing}")
    rows = "".join(f"{p}\t{access[p]}\n" for p in sorted(procedures))
    return f"{HEADER}{SHA_PREFIX}{sha256}\n{COLUMNS}{rows}"


def table_sha256(table: str) -> str | None:
    """The SHA-256 of the descriptor a table names, if it names one."""
    for line in table.splitlines():
        if line.startswith(SHA_PREFIX):
            return line[len(SHA_PREFIX) :].strip()
    return None


def pinned_sha256(root: Path) -> str:
    """The public descriptor's SHA-256 that manifest.json pins."""
    sha = json.loads((root / MANIFEST).read_text()).get("publicDescriptorSha256")
    if not sha:
        raise DescriptorError(f"{MANIFEST} pins no publicDescriptorSha256")
    return sha


def _rows(table: str) -> dict[str, str]:
    return dict(line.split("\t", 1) for line in table.splitlines() if line.startswith("/"))


def _pinned_descriptor(root: Path, source: Path) -> bytes:
    """The bytes of `source`, refused unless manifest.json pins them."""
    data = source.read_bytes()
    pinned = pinned_sha256(root)
    actual = hashlib.sha256(data).hexdigest()
    if actual != pinned:
        raise DescriptorError(
            f"{source} has SHA-256 {actual}, but {MANIFEST} pins {pinned}: "
            "pass the descriptor this SDK is generated from"
        )
    return data


def check(root: Path, source: Path | None = None) -> list[str]:
    """What keeps the table from matching the contract manifest.json pins;
    empty when it matches. Without `source`, the descriptor, only the SHA-256
    the table names is compared."""
    have = (root / TABLE).read_text() if (root / TABLE).is_file() else ""
    named = table_sha256(have)
    pinned = pinned_sha256(root)
    if named is None:
        return [f"{TABLE} names no descriptor (`{SHA_PREFIX.strip()}`): rewrite it with --descriptor"]
    if named != pinned:
        return [
            f"{TABLE} was written from the descriptor with SHA-256 {named}, but {MANIFEST} "
            f"pins {pinned}: the contract changed; rerun with "
            "--descriptor <polyester-proto>/descriptor/public.pb"
        ]
    if source is None:
        return []
    try:
        data = _pinned_descriptor(root, source)
    except DescriptorError as err:
        return [str(err)]
    want = render(contract_access(data), generated_procedures(root), pinned)
    if have == want:
        return []
    listed, contract = _rows(have), _rows(want)
    problems = []
    for procedure in sorted(listed.keys() | contract.keys()):
        old, new = listed.get(procedure), contract.get(procedure)
        if old == new:
            continue
        if old is None:
            problems.append(f"{procedure}: not listed, the contract says {new}")
        elif new is None:
            problems.append(f"{procedure}: listed {old}, not in the generated clients")
        else:
            problems.append(f"{procedure}: listed {old}, the contract says {new}")
    return problems or [f"{TABLE} differs from the generated table outside its rows (header)"]


def write(root: Path, source: Path) -> None:
    """Rewrite the table from `source`, the contract's descriptor. Refuses a
    descriptor manifest.json does not pin."""
    data = _pinned_descriptor(root, source)
    sha = hashlib.sha256(data).hexdigest()
    (root / TABLE).write_text(render(contract_access(data), generated_procedures(root), sha))


def main(argv: list[str] | None = None, root: Path = ROOT) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="compare instead of writing")
    parser.add_argument("--descriptor", type=Path, help="the contract's descriptor/public.pb")
    args = parser.parse_args(argv)
    if not args.check and args.descriptor is None:
        parser.error("pass --check, --descriptor, or both")
    try:
        if not args.check:
            write(root, args.descriptor)
            print(f"wrote {TABLE}")
            return 0
        problems = check(root, args.descriptor)
    except DescriptorError as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    if problems:
        for problem in problems:
            print(problem, file=sys.stderr)
        print(f"{TABLE} does not match the contract ({len(problems)} differences)", file=sys.stderr)
        return 1
    what = "the contract" if args.descriptor else "the descriptor"
    print(f"ok: {TABLE} matches {what} {MANIFEST} pins")
    return 0


if __name__ == "__main__":
    sys.exit(main())
