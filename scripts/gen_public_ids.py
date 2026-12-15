#!/usr/bin/env python3
"""Write or check src/public_id/registry.rs from the contract's descriptor set.

The registry is how the SDK writes and reads public IDs as REST does,
`<prefix>_<base58>`. It is written from the contract's annotations, so a new
kind or a new public ID field needs no edit by hand:
- every value of ``polyester.api.IdKind`` with its ``(polyester.api.id_prefix)``
  and the form its fields carry: a 64-bit number, a 128-bit number carried as
  decimal text, or text the API already writes with its prefix;
- every field annotated ``(polyester.api.id_kind)``, as a constant naming its
  kind, by package and message, that decoders and request builders use.

It is written from the published contract's public FileDescriptorSet
(``descriptor/public.pb`` of polyester-proto), the one ``manifest.json`` pins
by ``publicDescriptorSha256``, and names that descriptor's SHA-256. The
repository does not keep the descriptor.

Usage:
  python3 scripts/gen_public_ids.py --descriptor <polyester-proto>/descriptor/public.pb
      With a contract update, after src/gen and manifest.json: rewrites the
      registry from the descriptor manifest.json pins.
  python3 scripts/gen_public_ids.py --check
      Fails when the registry names another descriptor than manifest.json
      pins. A library test makes the same check.
  python3 scripts/gen_public_ids.py --check --descriptor <polyester-proto>/descriptor/public.pb
      Also fails when the registry differs from the one the descriptor gives.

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
REGISTRY = Path("src/public_id/registry.rs")
MANIFEST = Path("manifest.json")

# Extension numbers in polyester/api/options.proto.
ID_PREFIX_FIELD = 50001  # google.protobuf.EnumValueOptions
ID_KIND_FIELD = 50001  # google.protobuf.FieldOptions
ID_KIND_ENUM = ("polyester.api", "IdKind")

# google.protobuf.FieldDescriptorProto.Type
TYPE_UINT64 = 4
TYPE_STRING = 9
TYPE_FIXED64 = 6
NUMERIC_TYPES = {TYPE_UINT64, TYPE_FIXED64}

# The kinds whose fields carry an unsigned 128-bit number as decimal text, as
# the contract documents them. Every other kind with only string fields is
# written by the API with its prefix already, and the SDK passes it through.
DECIMAL_TEXT_KINDS = {"ID_KIND_TRANSFER", "ID_KIND_DUST_CONVERSION"}

PREFIX_PATTERN = re.compile(r"[a-z]{2,5}")
SHA_PREFIX = "// descriptor-sha256: "

KEYWORDS = {
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match",
    "mod", "move", "mut", "pub", "ref", "return", "static", "struct", "trait",
    "true", "type", "unsafe", "use", "where", "while", "abstract", "become",
    "box", "do", "final", "macro", "override", "priv", "try", "typeof",
    "unsized", "virtual", "yield", "gen",
}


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


def _option(options: bytes, number: int, wire: int):
    """The last value of extension `number` in an options message, or None."""
    found = None
    for field, kind, value in _fields(options):
        if field == number and kind == wire:
            found = value
    return found


class Contract:
    """The IdKind values and the annotated fields of a FileDescriptorSet."""

    def __init__(self) -> None:
        # enum value name -> (number, prefix)
        self.kinds: dict[str, tuple[int, str]] = {}
        # (package, message path, field name, kind number, field type)
        self.fields: list[tuple[str, tuple[str, ...], str, int, int]] = []

    def kind_name(self, number: int) -> str:
        for name, (value, _) in self.kinds.items():
            if value == number:
                return name
        raise DescriptorError(f"no IdKind value {number}")


def _read_enum(contract: Contract, enum: bytes) -> None:
    for field, _, value in _fields(enum):
        if field != 2:
            continue
        name, number, options = "", 0, b""
        for f, _, v in _fields(value):
            if f == 1:
                name = v.decode()
            elif f == 2:
                number = v
            elif f == 3:
                options = v
        if number == 0:
            continue
        prefix = _option(options, ID_PREFIX_FIELD, 2)
        if prefix is None:
            raise DescriptorError(f"IdKind.{name} has no id_prefix")
        contract.kinds[name] = (number, prefix.decode())


def _read_message(contract: Contract, package: str, parent: tuple[str, ...], message: bytes) -> None:
    name = ""
    fields: list[bytes] = []
    nested: list[bytes] = []
    for field, _, value in _fields(message):
        if field == 1:
            name = value.decode()
        elif field == 2:
            fields.append(value)
        elif field == 3:
            nested.append(value)
    path = parent + (name,)
    for field in fields:
        field_name, field_type, options = "", 0, b""
        for f, _, v in _fields(field):
            if f == 1:
                field_name = v.decode()
            elif f == 5:
                field_type = v
            elif f == 8:
                options = v
        kind = _option(options, ID_KIND_FIELD, 0) if options else None
        if kind:
            contract.fields.append((package, path, field_name, kind, field_type))
    for item in nested:
        _read_message(contract, package, path, item)


def read_contract(descriptor: bytes) -> Contract:
    contract = Contract()
    for number, _, file in _fields(descriptor):
        if number != 1:
            continue
        package = ""
        messages: list[bytes] = []
        enums: list[bytes] = []
        for field, _, value in _fields(file):
            if field == 2:
                package = value.decode()
            elif field == 4:
                messages.append(value)
            elif field == 5:
                enums.append(value)
        for enum in enums:
            enum_name = next((v.decode() for f, _, v in _fields(enum) if f == 1), "")
            if (package, enum_name) == ID_KIND_ENUM:
                _read_enum(contract, enum)
        for message in messages:
            _read_message(contract, package, (), message)
    if not contract.kinds:
        raise DescriptorError("the descriptor has no polyester.api.IdKind")
    prefixes = [prefix for _, prefix in contract.kinds.values()]
    if len(prefixes) != len(set(prefixes)):
        raise DescriptorError("two IdKind values share a prefix")
    for name, (_, prefix) in contract.kinds.items():
        if not PREFIX_PATTERN.fullmatch(prefix):
            raise DescriptorError(f"IdKind.{name}: malformed prefix {prefix!r}")
    return contract


def kind_forms(contract: Contract) -> dict[str, str]:
    """The form each kind's IDs take: `U64`, `U128` or `Text`."""
    types: dict[str, set[int]] = {name: set() for name in contract.kinds}
    for _, _, _, kind, field_type in contract.fields:
        types[contract.kind_name(kind)].add(field_type)
    forms = {}
    for name, seen in types.items():
        if name in DECIMAL_TEXT_KINDS:
            if seen - {TYPE_STRING}:
                raise DescriptorError(f"{name}: a decimal text kind on a non-string field")
            forms[name] = "U128"
        elif seen & NUMERIC_TYPES or not seen:
            forms[name] = "U64"
        else:
            forms[name] = "Text"
    return forms


def snake(name: str) -> str:
    out = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", name)
    out = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", out)
    return out.lower()


def ident(name: str) -> str:
    return f"r#{name}" if name in KEYWORDS else name


HEADER = """\
// @generated by scripts/gen_public_ids.py from the contract's descriptor.
// Do not edit: with a contract update, rerun it with
// `--descriptor <polyester-proto>/descriptor/public.pb`.
"""


def render(contract: Contract, sha256: str) -> str:
    forms = kind_forms(contract)
    out = [HEADER, f"{SHA_PREFIX}{sha256}\n\n"]
    out.append("use super::Form;\nuse crate::proto::polyester::api::IdKind;\n\n")
    out.append("/// The SHA-256 of the descriptor this registry is written from.\n")
    out.append("#[allow(dead_code)]\n")
    out.append(f'pub(crate) const DESCRIPTOR_SHA256: &str = "{sha256}";\n\n')
    out.append("/// Every kind with its `(polyester.api.id_prefix)` and the form its IDs take.\n")
    out.append("pub(super) const KINDS: &[(IdKind, &str, Form)] = &[\n")
    for name, (_, prefix) in contract.kinds.items():
        out.append(f'    (IdKind::{name}, "{prefix}", Form::{forms[name]}),\n')
    out.append("];\n\n")
    out.append("/// The prefix and form of `kind`; `None` for a kind with no prefix.\n")
    out.append("pub(super) const fn entry(kind: IdKind) -> Option<(&'static str, Form)> {\n")
    out.append("    match kind {\n")
    for name, (_, prefix) in contract.kinds.items():
        out.append(f'        IdKind::{name} => Some(("{prefix}", Form::{forms[name]})),\n')
    out.append("        IdKind::ID_KIND_UNSPECIFIED => None,\n    }\n}\n\n")

    # package -> nested message tree -> field constants
    tree: dict[str, dict] = {}
    for package, path, field, kind, _ in contract.fields:
        node = tree.setdefault(package.replace(".", "_"), {})
        for part in path:
            node = node.setdefault(("msg", part), {})
        consts = node.setdefault(("consts",), [])
        consts.append((field, contract.kind_name(kind), f"{package}.{'.'.join(path)}.{field}"))

    out.append("/// The kind of every public ID field of the contract: one constant per\n")
    out.append("/// field, named after it, in a module per package and message.\n")
    out.append("#[allow(dead_code)]\npub(crate) mod fields {\n")

    def emit(node: dict, depth: int) -> None:
        pad = "    " * depth
        consts = sorted(node.get(("consts",), []))
        names = [c[0].upper() for c in consts]
        if len(names) != len(set(names)):
            raise DescriptorError(f"duplicate field constant in {consts}")
        for field, kind, full in consts:
            out.append(f"{pad}/// `{full}`\n")
            out.append(f"{pad}pub(crate) const {field.upper()}: IdKind = IdKind::{kind};\n")
        modules = sorted((snake(k[1]), k[1], v) for k, v in node.items() if k[0] == "msg")
        seen = [m[0] for m in modules]
        if len(seen) != len(set(seen)):
            raise DescriptorError(f"two messages share a module name: {seen}")
        for module, _, child in modules:
            out.append(f"{pad}pub(crate) mod {ident(module)} {{\n")
            out.append(f"{pad}    use super::IdKind;\n")
            emit(child, depth + 1)
            out.append(f"{pad}}}\n")

    for package in sorted(tree):
        out.append(f"    pub(crate) mod {package} {{\n")
        out.append("        use super::IdKind;\n")
        emit(tree[package], 2)
        out.append("    }\n")
    out.append("    use super::IdKind;\n}\n")
    return "".join(out)


def registry_sha256(text: str) -> str | None:
    for line in text.splitlines():
        if line.startswith(SHA_PREFIX):
            return line[len(SHA_PREFIX) :].strip()
    return None


def pinned_sha256(root: Path) -> str:
    sha = json.loads((root / MANIFEST).read_text()).get("publicDescriptorSha256")
    if not sha:
        raise DescriptorError(f"{MANIFEST} pins no publicDescriptorSha256")
    return sha


def _pinned_descriptor(root: Path, source: Path) -> bytes:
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
    """What keeps the registry from matching the contract manifest.json
    pins; empty when it matches."""
    path = root / REGISTRY
    have = path.read_text() if path.is_file() else ""
    named = registry_sha256(have)
    pinned = pinned_sha256(root)
    if named is None:
        return [f"{REGISTRY} names no descriptor: rewrite it with --descriptor"]
    if named != pinned:
        return [
            f"{REGISTRY} was written from the descriptor with SHA-256 {named}, but "
            f"{MANIFEST} pins {pinned}: the contract changed; rerun with "
            "--descriptor <polyester-proto>/descriptor/public.pb"
        ]
    if source is None:
        return []
    try:
        data = _pinned_descriptor(root, source)
    except DescriptorError as err:
        return [str(err)]
    if have != render(read_contract(data), pinned):
        return [f"{REGISTRY} differs from the registry the descriptor gives: rewrite it"]
    return []


def write(root: Path, source: Path) -> None:
    data = _pinned_descriptor(root, source)
    sha = hashlib.sha256(data).hexdigest()
    path = root / REGISTRY
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(render(read_contract(data), sha))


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
            print(f"wrote {REGISTRY}")
            return 0
        problems = check(root, args.descriptor)
    except DescriptorError as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    if problems:
        for problem in problems:
            print(problem, file=sys.stderr)
        return 1
    what = "the contract" if args.descriptor else "the descriptor"
    print(f"ok: {REGISTRY} matches {what} {MANIFEST} pins")
    return 0


if __name__ == "__main__":
    sys.exit(main())
