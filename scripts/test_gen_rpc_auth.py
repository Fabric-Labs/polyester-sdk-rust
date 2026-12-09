"""Tests for scripts/gen_rpc_auth.py.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("gen_rpc_auth", SCRIPTS / "gen_rpc_auth.py")
assert _spec and _spec.loader
gra = importlib.util.module_from_spec(_spec)
sys.modules["gen_rpc_auth"] = gra
_spec.loader.exec_module(gra)


def _varint(value: int) -> bytes:
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def _field(number: int, value: int | bytes | str) -> bytes:
    if isinstance(value, int):
        return _varint(number << 3) + _varint(value)
    data = value.encode() if isinstance(value, str) else value
    return _varint(number << 3 | 2) + _varint(len(data)) + data


def _method(name: str, *, public: bool = False, methods: tuple[int, ...] = (), packed: bool = False) -> bytes:
    options = b""
    if public:
        options += _field(gra.PUBLIC_FIELD, 1)
    if methods and packed:
        options += _field(gra.AUTHENTICATION_METHODS_FIELD, b"".join(_varint(m) for m in methods))
    else:
        for m in methods:
            options += _field(gra.AUTHENTICATION_METHODS_FIELD, m)
    # MethodDescriptorProto: name 1, input_type 2, output_type 3, options 4.
    return _field(1, name) + _field(2, ".x.Req") + _field(3, ".x.Res") + _field(4, options)


def _descriptor(*methods: bytes) -> bytes:
    service = _field(1, "ExampleService") + b"".join(_field(2, m) for m in methods)
    file = _field(1, "example.proto") + _field(2, "example.v1") + _field(6, service)
    return _field(1, file)


S, K, B, A = gra.SESSION_TOKEN, gra.API_KEY, gra.BROKER_API_KEY, gra.ADMIN_API_KEY
SHA = "ab" * 32


class ContractAccessTest(unittest.TestCase):
    def test_each_combination_of_methods_has_its_class(self) -> None:
        access = gra.contract_access(
            _descriptor(
                _method("Default"),
                _method("Public", public=True),
                _method("SessionAndKey", methods=(S, K)),
                _method("KeyOnly", methods=(K,)),
                _method("SessionOnly", methods=(S,)),
                _method("SessionOnlyPacked", methods=(S,), packed=True),
                _method("Admin", methods=(S, A), packed=True),
                _method("BrokerOnly", methods=(B,)),
                _method("BrokerOrSession", methods=(B, S)),
            )
        )
        self.assertEqual(
            access,
            {
                "/example.v1.ExampleService/Default": "signed",
                "/example.v1.ExampleService/Public": "public",
                "/example.v1.ExampleService/SessionAndKey": "signed",
                "/example.v1.ExampleService/KeyOnly": "signed",
                "/example.v1.ExampleService/SessionOnly": "session",
                "/example.v1.ExampleService/SessionOnlyPacked": "session",
                "/example.v1.ExampleService/Admin": "admin",
                "/example.v1.ExampleService/BrokerOnly": "broker",
                "/example.v1.ExampleService/BrokerOrSession": "broker",
            },
        )

    def test_a_combination_with_no_class_is_refused(self) -> None:
        with self.assertRaises(gra.DescriptorError):
            # A method this script does not know beside a session.
            gra.contract_access(_descriptor(_method("Unknown", methods=(S, 9))))

    def test_a_generated_rpc_missing_from_the_descriptor_is_refused(self) -> None:
        access = gra.contract_access(_descriptor(_method("Default")))
        with self.assertRaises(gra.DescriptorError):
            gra.render(access, {"/example.v1.ExampleService/Default", "/example.v1.ExampleService/Gone"}, SHA)

    def test_the_table_names_its_descriptor_and_lists_the_rpcs_sorted(self) -> None:
        access = gra.contract_access(_descriptor(_method("B", methods=(S,)), _method("A", public=True)))
        table = gra.render(access, set(access), SHA)
        self.assertEqual(
            table,
            gra.HEADER
            + f"# descriptor-sha256: {SHA}\n"
            + "procedure\taccess\n"
            + "/example.v1.ExampleService/A\tpublic\n/example.v1.ExampleService/B\tsession\n",
        )
        self.assertEqual(gra.table_sha256(table), SHA)


class RepositoryTest(unittest.TestCase):
    """--check and the write mode against a scratch copy of the repository."""

    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        (self.root / "testdata").mkdir()
        connect = self.root / "src" / "gen" / "connect"
        connect.mkdir(parents=True)
        (connect / "example.v1.rs").write_text(
            "/// Sends a request to /example.v1.ExampleService/A.\n"
            "/// Sends a request to /example.v1.ExampleService/B.\n"
        )
        self.contract = _descriptor(_method("A", public=True), _method("B", methods=(S,)))
        self.pin(self.contract)

    def pin(self, descriptor: bytes) -> None:
        """Pin `descriptor` in manifest.json, as a contract update does."""
        sha = hashlib.sha256(descriptor).hexdigest()
        (self.root / "manifest.json").write_text(json.dumps({"publicDescriptorSha256": sha}))

    def source(self, descriptor: bytes) -> Path:
        source = self.root / "public.pb"
        source.write_bytes(descriptor)
        return source

    def write(self, descriptor: bytes) -> None:
        gra.write(self.root, self.source(descriptor))

    def test_the_write_mode_writes_the_table_with_its_descriptor_and_vendors_nothing(self) -> None:
        self.write(self.contract)
        sha = hashlib.sha256(self.contract).hexdigest()
        self.assertEqual(
            (self.root / gra.TABLE).read_text(),
            gra.HEADER
            + f"# descriptor-sha256: {sha}\n"
            + "procedure\taccess\n"
            + "/example.v1.ExampleService/A\tpublic\n/example.v1.ExampleService/B\tsession\n",
        )
        self.assertEqual(sorted(p.name for p in (self.root / "testdata").iterdir()), ["rpc_auth.tsv"])
        self.assertEqual(gra.check(self.root), [])
        self.assertEqual(gra.check(self.root, self.source(self.contract)), [])

    def test_the_write_mode_refuses_a_descriptor_the_sdk_is_not_built_on(self) -> None:
        other = _descriptor(_method("A", public=True), _method("B"))
        with self.assertRaises(gra.DescriptorError):
            self.write(other)
        self.assertFalse((self.root / gra.TABLE).exists())

    def test_check_without_a_descriptor_compares_the_header_with_the_manifest(self) -> None:
        self.write(self.contract)
        changed = _descriptor(_method("A", public=True), _method("B", methods=(S, K)))
        self.pin(changed)
        problems = gra.check(self.root)
        self.assertEqual(len(problems), 1)
        self.assertIn("manifest.json", problems[0])
        self.write(changed)
        self.assertEqual(gra.check(self.root), [])
        self.assertIn("B\tsigned", (self.root / gra.TABLE).read_text())

    def test_check_fails_on_a_table_that_names_no_descriptor(self) -> None:
        self.write(self.contract)
        table = self.root / gra.TABLE
        table.write_text("".join(l for l in table.read_text().splitlines(True) if "descriptor-sha256" not in l))
        problems = gra.check(self.root)
        self.assertEqual(len(problems), 1)
        self.assertIn("descriptor-sha256", problems[0])

    def test_check_with_the_descriptor_fails_when_a_row_differs_from_the_contract(self) -> None:
        self.write(self.contract)
        table = self.root / gra.TABLE
        table.write_text(table.read_text().replace("B\tsession", "B\tsigned"))
        self.assertEqual(gra.check(self.root), [], "the header alone still matches")
        self.assertEqual(
            gra.check(self.root, self.source(self.contract)),
            ["/example.v1.ExampleService/B: listed signed, the contract says session"],
        )

    def test_check_with_another_descriptor_names_it(self) -> None:
        self.write(self.contract)
        other = _descriptor(_method("A", public=True), _method("B"))
        problems = gra.check(self.root, self.source(other))
        self.assertEqual(len(problems), 1)
        self.assertIn("public.pb", problems[0])

    def test_the_command_line_checks_and_writes(self) -> None:
        self.write(self.contract)
        source = str(self.source(self.contract))
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(gra.main(["--check"], root=self.root), 0)
            self.assertEqual(gra.main(["--check", "--descriptor", source], root=self.root), 0)
            self.pin(_descriptor(_method("A", public=True), _method("B")))
            self.assertEqual(gra.main(["--check"], root=self.root), 1)
            self.assertEqual(gra.main(["--descriptor", source], root=self.root), 1)


class RepositoryTableTest(unittest.TestCase):
    def test_the_table_names_the_descriptor_manifest_json_pins(self) -> None:
        self.assertEqual(gra.check(gra.ROOT), [])

    @unittest.skipUnless(
        os.environ.get("POLYESTER_PUBLIC_DESCRIPTOR"),
        "set POLYESTER_PUBLIC_DESCRIPTOR to the contract's descriptor/public.pb for the full check",
    )
    def test_the_table_matches_the_contract(self) -> None:
        self.assertEqual(gra.check(gra.ROOT, Path(os.environ["POLYESTER_PUBLIC_DESCRIPTOR"])), [])


if __name__ == "__main__":
    unittest.main()
